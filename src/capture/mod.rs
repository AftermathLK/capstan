use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::{Receiver, Sender};
use serde::{Deserialize, Serialize};

use crate::clock::RecordingClock;

pub mod cursor_fx;
#[cfg(windows)]
pub mod windows;

/// Lock-free bounded pool of reusable BGRA frame buffers to eliminate
/// per-frame heap allocations at high resolutions (1080p/1440p/4K @ 60 FPS).
#[derive(Clone, Debug)]
pub struct FrameBufferPool {
    tx: Sender<Vec<u8>>,
    rx: Receiver<Vec<u8>>,
}

impl FrameBufferPool {
    pub fn new(capacity: usize) -> Self {
        let (tx, rx) = crossbeam_channel::bounded(capacity.max(2));
        Self { tx, rx }
    }

    /// Returns a pooled buffer sized to `byte_len`, or allocates a fresh one if the pool is empty.
    pub fn acquire(&self, byte_len: usize) -> Vec<u8> {
        if let Ok(mut buf) = self.rx.try_recv() {
            if buf.len() != byte_len {
                buf.resize(byte_len, 0);
            }
            buf
        } else {
            vec![0u8; byte_len]
        }
    }

    /// Returns a buffer to the pool if this `Arc` is the sole remaining owner.
    pub fn recycle(&self, buf: Arc<Vec<u8>>) {
        if let Ok(vec) = Arc::try_unwrap(buf) {
            let _ = self.tx.try_send(vec);
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub index: usize,
    pub name: String,
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub is_primary: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowInfo {
    pub hwnd: isize,
    pub title: String,
    pub process_name: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct CropRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

impl CropRect {
    /// Clamps this crop rectangle to the source dimensions and rounds width/height
    /// down to even numbers so YUV420p hardware/software encoders accept it.
    pub fn clamp_even(self, src_w: u32, src_h: u32) -> Self {
        let x = self.x.min(src_w.saturating_sub(2));
        let y = self.y.min(src_h.saturating_sub(2));
        let max_w = src_w.saturating_sub(x);
        let max_h = src_h.saturating_sub(y);
        let width = self.width.min(max_w).max(2) & !1;
        let height = self.height.min(max_h).max(2) & !1;
        Self {
            x,
            y,
            width,
            height,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaptureTarget {
    Monitor {
        index: usize,
        crop: Option<CropRect>,
    },
    Window {
        hwnd: isize,
    },
}

#[derive(Debug, Clone)]
pub struct CaptureRequest {
    pub target: CaptureTarget,
    pub capture_cursor: bool,
    pub cursor_halo: bool,
    pub click_ripples: bool,
    pub draw_border: bool,
}

#[derive(Debug)]
#[allow(dead_code)]
pub struct RawVideoFrame {
    pub width: u32,
    pub height: u32,
    pub pts: Duration,
    pub bgra: Arc<Vec<u8>>,
}

#[derive(Debug, Default)]
pub struct CaptureStats {
    pub frames_captured: AtomicU64,
    pub frames_dropped: AtomicU64,
}

impl CaptureStats {
    pub fn captured(&self) -> u64 {
        self.frames_captured.load(Ordering::Relaxed)
    }

    pub fn dropped(&self) -> u64 {
        self.frames_dropped.load(Ordering::Relaxed)
    }
}

pub trait CaptureSession: Send {
    fn stop(self: Box<Self>) -> Result<()>;
}

pub trait CaptureBackend: Send + Sync {
    fn list_monitors(&self) -> Result<Vec<MonitorInfo>>;
    fn list_windows(&self) -> Result<Vec<WindowInfo>>;
    fn resolve_output_dimensions(&self, target: &CaptureTarget) -> Result<(u32, u32)>;
    fn start_capture(
        &self,
        request: CaptureRequest,
        frame_tx: Sender<RawVideoFrame>,
        frame_pool: FrameBufferPool,
        clock: Arc<RecordingClock>,
        stats: Arc<CaptureStats>,
    ) -> Result<Box<dyn CaptureSession>>;
}

pub fn default_backend() -> Box<dyn CaptureBackend> {
    #[cfg(windows)]
    {
        Box::new(windows::WindowsCaptureBackend)
    }
    #[cfg(not(windows))]
    {
        compile_error!("Only Windows capture backend is implemented in Milestone 1")
    }
}

/// Toggles OS-level capture exclusion (`WDA_EXCLUDEFROMCAPTURE` vs `WDA_NONE`) on a native window handle.
pub fn set_window_capture_exclusion(hwnd: isize, exclude: bool) -> Result<()> {
    #[cfg(windows)]
    {
        windows::set_hwnd_capture_exclusion(hwnd, exclude)
    }
    #[cfg(not(windows))]
    {
        let _ = (hwnd, exclude);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_buffer_pool_reuses_allocations() {
        let pool = FrameBufferPool::new(4);
        let buf = pool.acquire(1024);
        let original_ptr = buf.as_ptr();
        let shared = Arc::new(buf);

        // While a second Arc reference exists, recycle is a safe no-op.
        let second_ref = Arc::clone(&shared);
        pool.recycle(shared);
        drop(second_ref);

        // Allocate + recycle with refcount == 1 -> next acquire reuses the same allocation.
        let buf2 = pool.acquire(1024);
        let recycled_ptr = buf2.as_ptr();
        pool.recycle(Arc::new(buf2));
        let buf3 = pool.acquire(1024);
        assert_eq!(buf3.as_ptr(), recycled_ptr);
        assert_ne!(original_ptr, std::ptr::null());
    }

    #[test]
    fn frame_buffer_pool_stabilizes_under_sustained_backpressure() {
        use std::collections::HashSet;

        let pool = FrameBufferPool::new(8);
        let (tx, rx) = crossbeam_channel::bounded::<Arc<Vec<u8>>>(4);

        let consumer_pool = pool.clone();
        let consumer = std::thread::spawn(move || {
            let mut consumed = 0usize;
            while let Ok(frame) = rx.recv() {
                // Simulate slower downstream encoder write
                if consumed.is_multiple_of(8) {
                    std::thread::sleep(Duration::from_millis(1));
                }
                consumed += 1;
                consumer_pool.recycle(frame);
            }
            consumed
        });

        let mut unique_ptrs = HashSet::new();
        let mut dropped = 0usize;
        for _ in 0..400 {
            let buf = pool.acquire(16 * 1024);
            unique_ptrs.insert(buf.as_ptr() as usize);
            let shared = Arc::new(buf);
            if let Err(crossbeam_channel::TrySendError::Full(rejected)) = tx.try_send(shared) {
                dropped += 1;
                pool.recycle(rejected);
            }
        }
        drop(tx);

        let consumed = consumer.join().expect("consumer panicked");
        assert!(consumed > 0, "consumer should process frames");
        assert!(
            unique_ptrs.len() <= 16,
            "buffer pool should stabilize allocations under backpressure (saw {} unique buffers across 400 frames, {} dropped)",
            unique_ptrs.len(),
            dropped
        );
    }
}
