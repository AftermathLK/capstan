use std::sync::atomic::Ordering;
use std::sync::Arc;

use anyhow::{anyhow, Context, Result};
use crossbeam_channel::Sender;
use tracing::{debug, info, warn};
use windows::Win32::Foundation::{HWND, POINT, RECT};
use windows::Win32::Graphics::Gdi::{ClientToScreen, GetMonitorInfoW, HMONITOR, MONITORINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClientRect, SetWindowDisplayAffinity, WDA_EXCLUDEFROMCAPTURE, WDA_NONE,
};
use windows_capture::capture::{
    CaptureControl, Context as CaptureContext, GraphicsCaptureApiHandler,
};
use windows_capture::frame::Frame;
use windows_capture::graphics_capture_api::InternalCaptureControl;
use windows_capture::monitor::Monitor;
use windows_capture::settings::{
    ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
    MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
};
use windows_capture::window::Window;

use crate::capture::cursor_fx::{CursorFxCompositor, CursorFxConfig};
use crate::capture::{
    CaptureBackend, CaptureRequest, CaptureSession, CaptureStats, CaptureTarget, CropRect,
    FrameBufferPool, MonitorInfo, RawVideoFrame, WindowInfo,
};
use crate::clock::RecordingClock;

pub struct WindowsCaptureBackend;

impl CaptureBackend for WindowsCaptureBackend {
    fn list_monitors(&self) -> Result<Vec<MonitorInfo>> {
        let monitors = Monitor::enumerate().map_err(|e| anyhow!("enumerate monitors failed: {e}"))?;
        let primary = Monitor::primary().ok();
        let primary_raw = primary.map(|m| m.as_raw_hmonitor());

        let mut list = Vec::with_capacity(monitors.len());
        for (index, m) in monitors.into_iter().enumerate() {
            let name = m
                .device_string()
                .or_else(|_| m.name())
                .unwrap_or_else(|_| format!("Display {}", index + 1));
            let (x, y, width, height) = monitor_bounds(m.as_raw_hmonitor()).unwrap_or_else(|| {
                (0, 0, m.width().unwrap_or(1920), m.height().unwrap_or(1080))
            });
            let is_primary = primary_raw == Some(m.as_raw_hmonitor());
            list.push(MonitorInfo {
                index,
                name,
                x,
                y,
                width,
                height,
                is_primary,
            });
        }
        Ok(list)
    }

    fn list_windows(&self) -> Result<Vec<WindowInfo>> {
        let windows = Window::enumerate().map_err(|e| anyhow!("enumerate windows failed: {e}"))?;
        let mut list = Vec::new();
        for w in windows {
            if !w.is_valid() {
                continue;
            }
            let title = match w.title() {
                Ok(t) if !t.trim().is_empty() => t,
                _ => continue,
            };
            let process_name = w.process_name().unwrap_or_default();
            let hwnd = w.as_raw_hwnd() as isize;
            list.push(WindowInfo {
                hwnd,
                title,
                process_name,
            });
        }
        Ok(list)
    }

    fn resolve_output_dimensions(&self, target: &CaptureTarget) -> Result<(u32, u32)> {
        match target {
            CaptureTarget::Monitor { index, crop } => {
                let monitors =
                    Monitor::enumerate().map_err(|e| anyhow!("enumerate monitors failed: {e}"))?;
                let monitor = monitors
                    .get(*index)
                    .ok_or_else(|| anyhow!("monitor index {index} out of range"))?;
                let w = monitor
                    .width()
                    .map_err(|e| anyhow!("monitor width failed: {e}"))?;
                let h = monitor
                    .height()
                    .map_err(|e| anyhow!("monitor height failed: {e}"))?;
                if let Some(c) = crop {
                    let clamped = c.clamp_even(w, h);
                    Ok((clamped.width, clamped.height))
                } else {
                    Ok((w & !1, h & !1))
                }
            }
            CaptureTarget::Window { hwnd } => {
                let mut rect = RECT::default();
                unsafe {
                    GetClientRect(HWND(*hwnd as *mut _), &mut rect)
                        .context("GetClientRect failed for target window")?;
                }
                let w = (rect.right - rect.left).max(2) as u32 & !1;
                let h = (rect.bottom - rect.top).max(2) as u32 & !1;
                Ok((w, h))
            }
        }
    }

    fn start_capture(
        &self,
        request: CaptureRequest,
        frame_tx: Sender<RawVideoFrame>,
        frame_pool: FrameBufferPool,
        clock: Arc<RecordingClock>,
        stats: Arc<CaptureStats>,
    ) -> Result<Box<dyn CaptureSession>> {
        let cursor = if request.capture_cursor {
            CursorCaptureSettings::WithCursor
        } else {
            CursorCaptureSettings::WithoutCursor
        };
        let border = if request.draw_border {
            DrawBorderSettings::WithBorder
        } else {
            DrawBorderSettings::WithoutBorder
        };

        let (expected_w, expected_h) = self.resolve_output_dimensions(&request.target)?;

        let cursor_fx_cfg = CursorFxConfig {
            halo_enabled: request.cursor_halo,
            click_ripples_enabled: request.click_ripples,
        };

        match request.target {
            CaptureTarget::Monitor { index, crop } => {
                let monitors =
                    Monitor::enumerate().map_err(|e| anyhow!("enumerate monitors failed: {e}"))?;
                let monitor = monitors
                    .into_iter()
                    .nth(index)
                    .ok_or_else(|| anyhow!("monitor index {index} not found"))?;
                let (mon_x, mon_y, _, _) =
                    monitor_bounds(monitor.as_raw_hmonitor()).unwrap_or((0, 0, expected_w, expected_h));
                let origin_x = mon_x + crop.map(|c| c.x as i32).unwrap_or(0);
                let origin_y = mon_y + crop.map(|c| c.y as i32).unwrap_or(0);

                let flags = HandlerFlags {
                    frame_tx,
                    frame_pool,
                    clock,
                    stats,
                    crop,
                    expected_w,
                    expected_h,
                    origin_x,
                    origin_y,
                    window_hwnd: None,
                    cursor_fx: cursor_fx_cfg,
                };

                let settings = Settings::new(
                    monitor,
                    cursor,
                    border,
                    SecondaryWindowSettings::Default,
                    MinimumUpdateIntervalSettings::Default,
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    flags,
                );

                let control = WgcHandler::start_free_threaded(settings)
                    .map_err(|e| anyhow!("failed to start monitor WGC capture: {e}"))?;
                info!(
                    monitor = index,
                    width = expected_w,
                    height = expected_h,
                    "WGC monitor capture started"
                );
                Ok(Box::new(WgcSession { control }))
            }
            CaptureTarget::Window { hwnd } => {
                let window = Window::from_raw_hwnd(hwnd as *mut _);
                let (origin_x, origin_y) = window_client_origin(hwnd).unwrap_or((0, 0));
                let flags = HandlerFlags {
                    frame_tx,
                    frame_pool,
                    clock,
                    stats,
                    crop: None,
                    expected_w,
                    expected_h,
                    origin_x,
                    origin_y,
                    window_hwnd: Some(hwnd),
                    cursor_fx: cursor_fx_cfg,
                };

                let settings = Settings::new(
                    window,
                    cursor,
                    border,
                    SecondaryWindowSettings::Default,
                    MinimumUpdateIntervalSettings::Default,
                    DirtyRegionSettings::Default,
                    ColorFormat::Bgra8,
                    flags,
                );

                let control = WgcHandler::start_free_threaded(settings)
                    .map_err(|e| anyhow!("failed to start window WGC capture: {e}"))?;
                info!(
                    hwnd,
                    width = expected_w,
                    height = expected_h,
                    "WGC window capture started"
                );
                Ok(Box::new(WgcSession { control }))
            }
        }
    }
}

pub fn set_hwnd_capture_exclusion(hwnd: isize, exclude: bool) -> Result<()> {
    let affinity = if exclude {
        WDA_EXCLUDEFROMCAPTURE
    } else {
        WDA_NONE
    };
    unsafe {
        SetWindowDisplayAffinity(HWND(hwnd as *mut _), affinity)
            .context("SetWindowDisplayAffinity failed")?;
    }
    debug!(hwnd, exclude, "Updated window capture display affinity");
    Ok(())
}

fn monitor_bounds(raw_hmonitor: *mut std::ffi::c_void) -> Option<(i32, i32, u32, u32)> {
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let ok = unsafe { GetMonitorInfoW(HMONITOR(raw_hmonitor), &mut info).as_bool() };
    if !ok {
        return None;
    }
    let rc = info.rcMonitor;
    Some((
        rc.left,
        rc.top,
        (rc.right - rc.left).max(2) as u32,
        (rc.bottom - rc.top).max(2) as u32,
    ))
}

fn window_client_origin(hwnd: isize) -> Option<(i32, i32)> {
    let mut pt = POINT { x: 0, y: 0 };
    let ok = unsafe { ClientToScreen(HWND(hwnd as *mut _), &mut pt).as_bool() };
    ok.then_some((pt.x, pt.y))
}

struct HandlerFlags {
    frame_tx: Sender<RawVideoFrame>,
    frame_pool: FrameBufferPool,
    clock: Arc<RecordingClock>,
    stats: Arc<CaptureStats>,
    crop: Option<CropRect>,
    expected_w: u32,
    expected_h: u32,
    origin_x: i32,
    origin_y: i32,
    window_hwnd: Option<isize>,
    cursor_fx: CursorFxConfig,
}

struct WgcHandler {
    flags: HandlerFlags,
    compositor: CursorFxCompositor,
}

impl GraphicsCaptureApiHandler for WgcHandler {
    type Flags = HandlerFlags;
    type Error = anyhow::Error;

    fn new(ctx: CaptureContext<Self::Flags>) -> std::result::Result<Self, Self::Error> {
        let compositor = CursorFxCompositor::new(ctx.flags.cursor_fx);
        Ok(Self {
            flags: ctx.flags,
            compositor,
        })
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        _capture_control: InternalCaptureControl,
    ) -> std::result::Result<(), Self::Error> {
        if self.flags.clock.is_paused() {
            return Ok(());
        }

        let pts = self.flags.clock.elapsed_active();
        let src_w = frame.width();
        let src_h = frame.height();

        let mut frame_buf = frame
            .buffer()
            .map_err(|e| anyhow!("WGC frame buffer map failed: {e}"))?;
        let raw_bytes = frame_buf
            .as_nopadding_buffer()
            .map_err(|e| anyhow!("WGC frame nopadding buffer failed: {e}"))?;

        let dst_bytes = (self.flags.expected_w as usize) * (self.flags.expected_h as usize) * 4;
        let mut bgra = self.flags.frame_pool.acquire(dst_bytes);
        let (out_w, out_h) = if let Some(crop) = self.flags.crop {
            let clamped = crop.clamp_even(src_w, src_h);
            let copy_w = clamped.width.min(self.flags.expected_w);
            let copy_h = clamped.height.min(self.flags.expected_h);
            copy_region_bgra_into(
                raw_bytes,
                src_w,
                src_h,
                clamped.x,
                clamped.y,
                copy_w,
                copy_h,
                self.flags.expected_w,
                self.flags.expected_h,
                &mut bgra,
            );
            (self.flags.expected_w, self.flags.expected_h)
        } else if src_w == self.flags.expected_w
            && src_h == self.flags.expected_h
            && raw_bytes.len() == bgra.len()
        {
            bgra.copy_from_slice(raw_bytes);
            (src_w, src_h)
        } else {
            let copy_w = src_w.min(self.flags.expected_w);
            let copy_h = src_h.min(self.flags.expected_h);
            copy_region_bgra_into(
                raw_bytes,
                src_w,
                src_h,
                0,
                0,
                copy_w,
                copy_h,
                self.flags.expected_w,
                self.flags.expected_h,
                &mut bgra,
            );
            (self.flags.expected_w, self.flags.expected_h)
        };

        if self.compositor.is_active() {
            let (ox, oy) = self
                .flags
                .window_hwnd
                .and_then(window_client_origin)
                .unwrap_or((self.flags.origin_x, self.flags.origin_y));
            self.compositor.apply(&mut bgra, out_w, out_h, ox, oy);
        }

        let video_frame = RawVideoFrame {
            width: out_w,
            height: out_h,
            pts,
            bgra: Arc::new(bgra),
        };

        match self.flags.frame_tx.try_send(video_frame) {
            Ok(()) => {
                self.flags
                    .stats
                    .frames_captured
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(crossbeam_channel::TrySendError::Full(dropped)) => {
                self.flags.frame_pool.recycle(dropped.bgra);
                self.flags
                    .stats
                    .frames_dropped
                    .fetch_add(1, Ordering::Relaxed);
            }
            Err(crossbeam_channel::TrySendError::Disconnected(dropped)) => {
                self.flags.frame_pool.recycle(dropped.bgra);
                warn!("Video frame channel disconnected; stopping WGC handler");
            }
        }

        Ok(())
    }

    fn on_closed(&mut self) -> std::result::Result<(), Self::Error> {
        info!("WGC capture target closed");
        Ok(())
    }
}

struct WgcSession {
    control: CaptureControl<WgcHandler, anyhow::Error>,
}

impl CaptureSession for WgcSession {
    fn stop(self: Box<Self>) -> Result<()> {
        self.control
            .stop()
            .map_err(|e| anyhow!("failed to stop WGC capture: {e}"))?;
        Ok(())
    }
}

/// Copies a sub-rectangle from a tightly packed BGRA source buffer into an existing
/// destination buffer of size `dst_w x dst_h` (zero-padding any uncovered pixels).
#[allow(clippy::too_many_arguments)]
fn copy_region_bgra_into(
    src: &[u8],
    src_w: u32,
    src_h: u32,
    crop_x: u32,
    crop_y: u32,
    copy_w: u32,
    copy_h: u32,
    dst_w: u32,
    dst_h: u32,
    dst: &mut [u8],
) {
    let dst_stride = (dst_w as usize) * 4;
    let src_stride = (src_w as usize) * 4;

    let safe_h = copy_h.min(src_h.saturating_sub(crop_y)).min(dst_h) as usize;
    let safe_w_bytes = (copy_w.min(src_w.saturating_sub(crop_x)).min(dst_w) as usize) * 4;
    let x_offset_bytes = (crop_x as usize) * 4;

    // Only zero-fill if the copied region doesn't completely cover dst.
    if safe_h < dst_h as usize || safe_w_bytes < dst_stride {
        dst.fill(0);
    }

    for row in 0..safe_h {
        let src_start = (crop_y as usize + row) * src_stride + x_offset_bytes;
        let dst_start = row * dst_stride;
        if src_start + safe_w_bytes <= src.len() && dst_start + safe_w_bytes <= dst.len() {
            dst[dst_start..dst_start + safe_w_bytes]
                .copy_from_slice(&src[src_start..src_start + safe_w_bytes]);
        }
    }
}
