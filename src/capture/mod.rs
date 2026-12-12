use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::Sender;
use serde::{Deserialize, Serialize};

use crate::clock::RecordingClock;

pub mod cursor_fx;
#[cfg(windows)]
pub mod windows;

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
    pub bgra: Vec<u8>,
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
