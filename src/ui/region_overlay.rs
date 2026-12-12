use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::thread;

use crossbeam_channel::{Receiver, Sender};
use eframe::egui;

use crate::capture::{CropRect, MonitorInfo};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AspectPreset {
    Freeform,
    Ratio16x9,
    Ratio9x16,
    Ratio1x1,
}

impl AspectPreset {
    pub fn label(self) -> &'static str {
        match self {
            AspectPreset::Freeform => "Freeform",
            AspectPreset::Ratio16x9 => "16:9",
            AspectPreset::Ratio9x16 => "9:16",
            AspectPreset::Ratio1x1 => "1:1",
        }
    }

    pub fn ratio(self) -> Option<f32> {
        match self {
            AspectPreset::Freeform => None,
            AspectPreset::Ratio16x9 => Some(16.0 / 9.0),
            AspectPreset::Ratio9x16 => Some(9.0 / 16.0),
            AspectPreset::Ratio1x1 => Some(1.0),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegionOverlayResult {
    None,
    Confirmed(CropRect),
    Cancelled,
}

/// Manages a live, transparent, non-dimmed native Win32 region-selection overlay
/// using per-pixel alpha (`UpdateLayeredWindow` with `AC_SRC_ALPHA`).
///
/// - Background pixels use `alpha = 1` (visually 100% clear with live moving
///   desktop underneath and zero grey-out, yet still hit-testable everywhere so
///   every mouse click is captured reliably).
/// - Dragging draws a crisp Windows/Paint-style translucent cyan fill + opaque
///   white/cyan 3px border + opaque live `W x H px` badge.
/// - Releasing the mouse confirms immediately; Esc / Right-Click cancels.
pub struct RegionOverlayState {
    pub open: bool,
    result_rx: Option<Receiver<RegionOverlayResult>>,
    active_hwnd: Arc<AtomicIsize>,
    cancel_flag: Arc<AtomicBool>,
}

impl RegionOverlayState {
    pub fn new() -> Self {
        Self {
            open: false,
            result_rx: None,
            active_hwnd: Arc::new(AtomicIsize::new(0)),
            cancel_flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn open_for_monitor(
        &mut self,
        monitor: &MonitorInfo,
        main_hwnd: Option<isize>,
        egui_ctx: egui::Context,
    ) {
        if self.open {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.result_rx = Some(rx);
        self.open = true;
        self.cancel_flag.store(false, Ordering::Release);
        self.active_hwnd.store(0, Ordering::Release);

        let mon = monitor.clone();
        let hwnd_slot = Arc::clone(&self.active_hwnd);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let paint_counter = Arc::new(AtomicU32::new(0));

        let _ = thread::Builder::new()
            .name("capstan-region-overlay".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    if let Some(h) = main_hwnd {
                        win32_overlay::minimize_window(h);
                    }

                    win32_overlay::run_overlay_window(
                        mon,
                        tx,
                        hwnd_slot,
                        cancel_flag,
                        paint_counter,
                    );

                    if let Some(h) = main_hwnd {
                        win32_overlay::restore_window(h);
                    }
                    egui_ctx.request_repaint();
                }
                #[cfg(not(windows))]
                {
                    let _ = (mon, main_hwnd, hwnd_slot, cancel_flag, paint_counter);
                    let _ = tx.send(RegionOverlayResult::Cancelled);
                    egui_ctx.request_repaint();
                }
            });
    }

    pub fn cancel(&mut self) {
        self.cancel_flag.store(true, Ordering::Release);
        #[cfg(windows)]
        {
            let raw = self.active_hwnd.load(Ordering::Acquire);
            if raw != 0 {
                unsafe {
                    use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
                    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};
                    let _ = PostMessageW(Some(HWND(raw as *mut _)), WM_CLOSE, WPARAM(0), LPARAM(0));
                }
            }
        }
        self.open = false;
        self.result_rx = None;
    }

    pub fn poll(&mut self) -> RegionOverlayResult {
        if !self.open {
            return RegionOverlayResult::None;
        }
        if let Some(rx) = &self.result_rx {
            match rx.try_recv() {
                Ok(res) => {
                    self.open = false;
                    self.result_rx = None;
                    return res;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.open = false;
                    self.result_rx = None;
                    return RegionOverlayResult::Cancelled;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => {}
            }
        }
        RegionOverlayResult::None
    }
}

#[cfg(windows)]
mod win32_overlay {
    use super::*;
    use std::ffi::{c_void, OsStr};
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::OnceLock;

    use tracing::{debug, warn};
    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        GetDC, ReleaseDC, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER,
        BITMAPINFO, BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CALCRECT,
        DT_CENTER, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, FW_SEMIBOLD, HBITMAP, HDC, HFONT,
        TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetWindowLongPtrW, ShowWindow, TranslateMessage, UpdateLayeredWindow, CS_HREDRAW,
        CS_VREDRAW, GWLP_USERDATA, HMENU, IDC_CROSS, MSG, SW_MINIMIZE, SW_RESTORE, SW_SHOW,
        ULW_ALPHA, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN, WM_LBUTTONDOWN,
        WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSW, WS_EX_LAYERED, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_POPUP,
    };

    const WHITE: u32 = 0x00FF_FFFF;

    static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();

    pub fn minimize_window(hwnd_raw: isize) {
        unsafe {
            let _ = ShowWindow(HWND(hwnd_raw as *mut _), SW_MINIMIZE);
        }
    }

    pub fn restore_window(hwnd_raw: isize) {
        unsafe {
            let hwnd = HWND(hwnd_raw as *mut _);
            let _ = ShowWindow(hwnd, SW_RESTORE);
            let _ = SetForegroundWindow(hwnd);
        }
    }

    struct LayeredCanvas {
        dc: HDC,
        bmp: HBITMAP,
        bits: *mut u8,
        width: i32,
        height: i32,
        banner_font: HFONT,
        badge_font: HFONT,
    }

    impl LayeredCanvas {
        unsafe fn new(width: i32, height: i32) -> Option<Self> {
            let screen_dc = GetDC(None);
            if screen_dc.is_invalid() {
                return None;
            }

            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height, // top-down BGRA DIB
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };

            let mut raw_bits: *mut c_void = std::ptr::null_mut();
            let bmp = CreateDIBSection(
                Some(screen_dc),
                &bmi,
                DIB_RGB_COLORS,
                &mut raw_bits,
                None,
                0,
            )
            .ok()?;

            let dc = CreateCompatibleDC(Some(screen_dc));
            let _ = ReleaseDC(None, screen_dc);
            if dc.is_invalid() || raw_bits.is_null() {
                let _ = DeleteObject(bmp.into());
                return None;
            }
            SelectObject(dc, bmp.into());

            let font_name: Vec<u16> = OsStr::new("Segoe UI")
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();

            let banner_font = CreateFontW(
                18,
                0,
                0,
                0,
                FW_SEMIBOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                PCWSTR(font_name.as_ptr()),
            );
            let badge_font = CreateFontW(
                19,
                0,
                0,
                0,
                FW_BOLD.0 as i32,
                0,
                0,
                0,
                FONT_CHARSET(0),
                FONT_OUTPUT_PRECISION(0),
                FONT_CLIP_PRECISION(0),
                FONT_QUALITY(5),
                0,
                PCWSTR(font_name.as_ptr()),
            );

            Some(Self {
                dc,
                bmp,
                bits: raw_bits as *mut u8,
                width,
                height,
                banner_font,
                badge_font,
            })
        }

        #[inline]
        unsafe fn pixels_mut(&mut self) -> &mut [u32] {
            let count = (self.width as usize) * (self.height as usize);
            std::slice::from_raw_parts_mut(self.bits as *mut u32, count)
        }

        /// Clears the entire canvas to `BGRA(0, 0, 0, 1)`:
        /// - Alpha = 1/255 (0.4%) is completely invisible (live desktop shines through with zero grey-out).
        /// - Non-zero alpha ensures Windows hit-testing delivers 100% of mouse clicks to this window!
        unsafe fn clear_live_hit_layer(&mut self) {
            self.pixels_mut().fill(0x0100_0000);
        }

        /// Fills a clamped rectangle with a premultiplied `0xAARRGGBB` pixel value.
        unsafe fn fill_rect_argb(&mut self, r: RECT, argb: u32) {
            let x0 = r.left.clamp(0, self.width);
            let x1 = r.right.clamp(0, self.width);
            let y0 = r.top.clamp(0, self.height);
            let y1 = r.bottom.clamp(0, self.height);
            if x0 >= x1 || y0 >= y1 {
                return;
            }
            let w = self.width as usize;
            let px = self.pixels_mut();
            for y in y0..y1 {
                let row = (y as usize) * w;
                px[row + (x0 as usize)..row + (x1 as usize)].fill(argb);
            }
        }

        /// Draws a 1px border around `r` with premultiplied `0xAARRGGBB`.
        unsafe fn stroke_rect_argb(&mut self, r: RECT, argb: u32) {
            self.fill_rect_argb(
                RECT {
                    left: r.left,
                    top: r.top,
                    right: r.right,
                    bottom: r.top + 1,
                },
                argb,
            );
            self.fill_rect_argb(
                RECT {
                    left: r.left,
                    top: r.bottom - 1,
                    right: r.right,
                    bottom: r.bottom,
                },
                argb,
            );
            self.fill_rect_argb(
                RECT {
                    left: r.left,
                    top: r.top,
                    right: r.left + 1,
                    bottom: r.bottom,
                },
                argb,
            );
            self.fill_rect_argb(
                RECT {
                    left: r.right - 1,
                    top: r.top,
                    right: r.right,
                    bottom: r.bottom,
                },
                argb,
            );
        }

        /// Draws crisp opaque GDI text inside an opaque pill rectangle and restores
        /// the alpha channel to `0xFF` (since GDI `DrawTextW` zeroes alpha bytes).
        unsafe fn draw_opaque_pill(&mut self, rect: RECT, bg_argb: u32, border_argb: u32, text: &str, font: HFONT) {
            self.fill_rect_argb(rect, bg_argb);

            let old_font = SelectObject(self.dc, font.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, COLORREF(WHITE));
            let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
            let mut text_rect = rect;
            let _ = DrawTextW(
                self.dc,
                &mut wide,
                &mut text_rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, old_font);

            // GDI DrawTextW clears alpha bytes on pixels it touches; restore 0xFF inside the opaque pill.
            let x0 = rect.left.clamp(0, self.width);
            let x1 = rect.right.clamp(0, self.width);
            let y0 = rect.top.clamp(0, self.height);
            let y1 = rect.bottom.clamp(0, self.height);
            let w = self.width as usize;
            let px = self.pixels_mut();
            for y in y0..y1 {
                let row = (y as usize) * w;
                for p in &mut px[row + (x0 as usize)..row + (x1 as usize)] {
                    *p |= 0xFF00_0000;
                }
            }

            self.stroke_rect_argb(rect, border_argb);
        }

        unsafe fn measure_text_width(&self, text: &str, font: HFONT) -> i32 {
            let old_font = SelectObject(self.dc, font.into());
            let mut wide: Vec<u16> = OsStr::new(text).encode_wide().collect();
            let mut rc = RECT::default();
            let _ = DrawTextW(
                self.dc,
                &mut wide,
                &mut rc,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, old_font);
            (rc.right - rc.left).max(40)
        }
    }

    impl Drop for LayeredCanvas {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteObject(self.banner_font.into());
                let _ = DeleteObject(self.badge_font.into());
                let _ = DeleteDC(self.dc);
                let _ = DeleteObject(self.bmp.into());
            }
        }
    }

    struct OverlayData {
        mon_x: i32,
        mon_y: i32,
        mon_w: i32,
        mon_h: i32,
        canvas: LayeredCanvas,
        dragging: bool,
        anchor_x: i32,
        anchor_y: i32,
        cursor_x: i32,
        cursor_y: i32,
        sel: Option<RECT>,
        preset: AspectPreset,
        confirmed: Option<CropRect>,
        paint_counter: Arc<AtomicU32>,
    }

    impl OverlayData {
        fn rect_to_crop(&self, r: RECT) -> CropRect {
            let raw = CropRect {
                x: r.left.max(0) as u32,
                y: r.top.max(0) as u32,
                width: (r.right - r.left).max(2) as u32,
                height: (r.bottom - r.top).max(2) as u32,
            };
            raw.clamp_even(self.mon_w as u32, self.mon_h as u32)
        }

        unsafe fn redraw(&mut self, hwnd: HWND) {
            self.paint_counter.fetch_add(1, Ordering::Relaxed);

            // 1. Live transparent hit-catching layer (no frozen snapshot, no grey-out!)
            self.canvas.clear_live_hit_layer();

            // Premultiplied ARGB colors (0xAARRGGBB)
            const BORDER_CYAN: u32 = 0xFF41_C8FF;
            const BORDER_WHITE: u32 = 0xFFFF_FFFF;
            const PILL_BG: u32 = 0xFF18_1C2E; // Matches Capstan midnight-indigo dock!
            // Translucent sky-cyan fill inside the dragged box (alpha = 46 / 255 ≈ 18%, premultiplied)
            // R=65*46/255=12, G=200*46/255=36, B=255*46/255=46
            const SEL_FILL_PREMUL: u32 = 0x2E0C_242E;

            // 2. If dragging, draw Paint-style translucent cyan fill + crisp 3px border + live size pill
            if let Some(sel) = self.sel {
                let w = (sel.right - sel.left).max(0);
                let h = (sel.bottom - sel.top).max(0);
                if w > 1 && h > 1 {
                    self.canvas.fill_rect_argb(sel, SEL_FILL_PREMUL);

                    for offset in 0..3 {
                        let r = RECT {
                            left: (sel.left - offset).max(0),
                            top: (sel.top - offset).max(0),
                            right: (sel.right + offset).min(self.mon_w),
                            bottom: (sel.bottom + offset).min(self.mon_h),
                        };
                        self.canvas.stroke_rect_argb(
                            r,
                            if offset == 0 {
                                BORDER_WHITE
                            } else {
                                BORDER_CYAN
                            },
                        );
                    }

                    // Crisp corner markers
                    for (cx, cy) in [
                        (sel.left, sel.top),
                        (sel.right, sel.top),
                        (sel.left, sel.bottom),
                        (sel.right, sel.bottom),
                    ] {
                        let handle = RECT {
                            left: (cx - 4).max(0),
                            top: (cy - 4).max(0),
                            right: (cx + 4).min(self.mon_w),
                            bottom: (cy + 4).min(self.mon_h),
                        };
                        self.canvas.fill_rect_argb(handle, BORDER_WHITE);
                        self.canvas.stroke_rect_argb(handle, BORDER_CYAN);
                    }

                    // Live pixel dimensions pill dynamically sized so text is NEVER cut off
                    let crop = self.rect_to_crop(sel);
                    let pill_text =
                        format!("{} x {} px ({})", crop.width, crop.height, self.preset.label());
                    let pill_w = (self
                        .canvas
                        .measure_text_width(&pill_text, self.canvas.badge_font)
                        + 28)
                        .min(self.mon_w - 16);
                    let pill_h = 32;
                    let pill_x = sel.left.clamp(8, (self.mon_w - pill_w - 8).max(8));
                    let pill_y = if sel.bottom + pill_h + 10 < self.mon_h {
                        sel.bottom + 8
                    } else {
                        (sel.top - pill_h - 8).max(60)
                    };
                    let pill_rect = RECT {
                        left: pill_x,
                        top: pill_y,
                        right: pill_x + pill_w,
                        bottom: pill_y + pill_h,
                    };
                    self.canvas.draw_opaque_pill(
                        pill_rect,
                        PILL_BG,
                        BORDER_CYAN,
                        &pill_text,
                        self.canvas.badge_font,
                    );
                }
            }

            // 3. Top instruction pill dynamically measured so ZERO characters clip!
            let banner_text = format!(
                "Drag to select area  |  Mode: {} ([1] Free  [2] 16:9  [3] 9:16  [4] 1:1)  |  Esc / Right-Click: Cancel",
                self.preset.label()
            );
            let measured = self
                .canvas
                .measure_text_width(&banner_text, self.canvas.banner_font);
            let banner_w = (measured + 40).min(self.mon_w - 24);
            let banner_left = (self.mon_w - banner_w) / 2;
            let banner_rect = RECT {
                left: banner_left,
                top: 16,
                right: banner_left + banner_w,
                bottom: 52,
            };
            self.canvas.draw_opaque_pill(
                banner_rect,
                PILL_BG,
                BORDER_CYAN,
                &banner_text,
                self.canvas.banner_font,
            );

            // 4. Push premultiplied ARGB surface atomically to DWM via UpdateLayeredWindow
            let dst_pt = POINT {
                x: self.mon_x,
                y: self.mon_y,
            };
            let size = SIZE {
                cx: self.mon_w,
                cy: self.mon_h,
            };
            let src_pt = POINT { x: 0, y: 0 };
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };

            let screen_dc = GetDC(None);
            let res = UpdateLayeredWindow(
                hwnd,
                Some(screen_dc),
                Some(&dst_pt),
                Some(&size),
                Some(self.canvas.dc),
                Some(&src_pt),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            );
            let _ = ReleaseDC(None, screen_dc);
            if let Err(e) = res {
                warn!("UpdateLayeredWindow failed: {e}");
            }
        }
    }

    pub fn run_overlay_window(
        mon: MonitorInfo,
        tx: Sender<RegionOverlayResult>,
        hwnd_slot: Arc<AtomicIsize>,
        cancel_flag: Arc<AtomicBool>,
        paint_counter: Arc<AtomicU32>,
    ) {
        let class_name: Vec<u16> = OsStr::new("CapstanLiveRegionOverlay")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()).unwrap_or_default() };

        CLASS_REGISTERED.get_or_init(|| unsafe {
            let cursor = LoadCursorW(None, IDC_CROSS).unwrap_or_default();
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: cursor,
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let atom = RegisterClassW(&wc);
            debug!(atom, "Registered CapstanLiveRegionOverlay class");
        });

        let mon_w = mon.width.max(320) as i32;
        let mon_h = mon.height.max(240) as i32;

        let Some(canvas) = (unsafe { LayeredCanvas::new(mon_w, mon_h) }) else {
            warn!("Failed to allocate LayeredCanvas for region overlay");
            let _ = tx.send(RegionOverlayResult::Cancelled);
            return;
        };

        let data = Box::new(OverlayData {
            mon_x: mon.x,
            mon_y: mon.y,
            mon_w,
            mon_h,
            canvas,
            dragging: false,
            anchor_x: 0,
            anchor_y: 0,
            cursor_x: 0,
            cursor_y: 0,
            sel: None,
            preset: AspectPreset::Freeform,
            confirmed: None,
            paint_counter,
        });
        let data_ptr = Box::into_raw(data);

        let title: Vec<u16> = OsStr::new("Capstan Region Select")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        // Create WITHOUT WS_VISIBLE so GWLP_USERDATA + initial UpdateLayeredWindow run cleanly first.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_LAYERED,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                mon.x,
                mon.y,
                mon_w,
                mon_h,
                None,
                Some(HMENU::default()),
                Some(hinstance.into()),
                None,
            )
        };

        let Ok(hwnd) = hwnd else {
            warn!("CreateWindowExW failed for live region overlay");
            unsafe { drop(Box::from_raw(data_ptr)) };
            let _ = tx.send(RegionOverlayResult::Cancelled);
            return;
        };

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, data_ptr as isize);
            (*data_ptr).redraw(hwnd);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
        }

        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        if cancel_flag.load(Ordering::Acquire) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }

        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        hwnd_slot.store(0, Ordering::Release);

        let boxed = unsafe { Box::from_raw(data_ptr) };
        let result = match boxed.confirmed {
            Some(crop) => RegionOverlayResult::Confirmed(crop),
            None => RegionOverlayResult::Cancelled,
        };
        let _ = tx.send(result);
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut OverlayData;
        if ptr.is_null() {
            return DefWindowProcW(hwnd, msg, wparam, lparam);
        }
        let data = &mut *ptr;

        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_KEYDOWN => {
                if (wparam.0 as u16) == VK_ESCAPE.0 {
                    data.confirmed = None;
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                DefWindowProcW(hwnd, msg, wparam, lparam)
            }
            WM_CHAR => {
                let ch = (wparam.0 as u32) as u8 as char;
                let changed = match ch {
                    '1' => {
                        data.preset = AspectPreset::Freeform;
                        true
                    }
                    '2' => {
                        data.preset = AspectPreset::Ratio16x9;
                        true
                    }
                    '3' => {
                        data.preset = AspectPreset::Ratio9x16;
                        true
                    }
                    '4' => {
                        data.preset = AspectPreset::Ratio1x1;
                        true
                    }
                    _ => false,
                };
                if changed {
                    if data.dragging {
                        data.sel = Some(build_rect_aspect(
                            data.anchor_x,
                            data.anchor_y,
                            data.cursor_x,
                            data.cursor_y,
                            data.preset.ratio(),
                            data.mon_w,
                            data.mon_h,
                        ));
                    }
                    data.redraw(hwnd);
                }
                LRESULT(0)
            }
            WM_RBUTTONUP => {
                data.confirmed = None;
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = unpack_lparam_xy(lparam);
                data.dragging = true;
                data.anchor_x = x;
                data.anchor_y = y;
                data.cursor_x = x;
                data.cursor_y = y;
                data.sel = Some(RECT {
                    left: x,
                    top: y,
                    right: x,
                    bottom: y,
                });
                SetCapture(hwnd);
                data.redraw(hwnd);
                LRESULT(0)
            }
            WM_MOUSEMOVE => {
                if data.dragging {
                    let (x, y) = unpack_lparam_xy(lparam);
                    data.cursor_x = x;
                    data.cursor_y = y;
                    data.sel = Some(build_rect_aspect(
                        data.anchor_x,
                        data.anchor_y,
                        x,
                        y,
                        data.preset.ratio(),
                        data.mon_w,
                        data.mon_h,
                    ));
                    data.redraw(hwnd);
                }
                LRESULT(0)
            }
            WM_LBUTTONUP => {
                if data.dragging {
                    data.dragging = false;
                    let _ = ReleaseCapture();
                    let (x, y) = unpack_lparam_xy(lparam);
                    let r = build_rect_aspect(
                        data.anchor_x,
                        data.anchor_y,
                        x,
                        y,
                        data.preset.ratio(),
                        data.mon_w,
                        data.mon_h,
                    );
                    let w = r.right - r.left;
                    let h = r.bottom - r.top;
                    if w >= 24 && h >= 24 {
                        data.confirmed = Some(data.rect_to_crop(r));
                        let _ = DestroyWindow(hwnd);
                    } else {
                        data.sel = None;
                        data.redraw(hwnd);
                    }
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            WM_DESTROY => {
                let _ = ReleaseCapture();
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    fn unpack_lparam_xy(lparam: LPARAM) -> (i32, i32) {
        let raw = lparam.0 as u32;
        let x = (raw & 0xFFFF) as i16 as i32;
        let y = ((raw >> 16) & 0xFFFF) as i16 as i32;
        (x, y)
    }

    fn build_rect_aspect(
        ax: i32,
        ay: i32,
        cx: i32,
        cy: i32,
        aspect: Option<f32>,
        max_w: i32,
        max_h: i32,
    ) -> RECT {
        let cx = cx.clamp(0, max_w);
        let cy = cy.clamp(0, max_h);
        let dx = cx - ax;
        let dy = cy - ay;
        let (w, h) = if let Some(ratio) = aspect {
            let abs_x = dx.abs().max(2) as f32;
            let abs_y = dy.abs().max(2) as f32;
            if abs_x / ratio >= abs_y {
                (abs_x, abs_x / ratio)
            } else {
                (abs_y * ratio, abs_y)
            }
        } else {
            (dx.abs() as f32, dy.abs() as f32)
        };
        let x2 = ax + if dx >= 0 { w as i32 } else { -(w as i32) };
        let y2 = ay + if dy >= 0 { h as i32 } else { -(h as i32) };
        RECT {
            left: ax.min(x2).clamp(0, max_w),
            top: ay.min(y2).clamp(0, max_h),
            right: ax.max(x2).clamp(0, max_w),
            bottom: ay.max(y2).clamp(0, max_h),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::time::{Duration, Instant};
        use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

        fn pack_xy(x: i32, y: i32) -> LPARAM {
            let low = (x as u16) as usize;
            let high = ((y as u16) as usize) << 16;
            LPARAM((low | high) as isize)
        }

        fn wait_for_hwnd(slot: &AtomicIsize) -> HWND {
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline {
                let raw = slot.load(Ordering::Acquire);
                if raw != 0 {
                    return HWND(raw as *mut _);
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("overlay window did not publish HWND within 3s");
        }

        #[test]
        fn overlay_drag_and_release_confirms_exact_crop() {
            let mon = MonitorInfo {
                index: 0,
                name: "Test".into(),
                x: 0,
                y: 0,
                width: 800,
                height: 600,
                is_primary: true,
            };
            let (tx, rx) = crossbeam_channel::bounded(1);
            let hwnd_slot = Arc::new(AtomicIsize::new(0));
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let paints = Arc::new(AtomicU32::new(0));

            let slot_c = Arc::clone(&hwnd_slot);
            let cancel_c = Arc::clone(&cancel_flag);
            let paints_c = Arc::clone(&paints);
            let handle = thread::spawn(move || {
                run_overlay_window(mon, tx, slot_c, cancel_c, paints_c);
            });

            let hwnd = wait_for_hwnd(&hwnd_slot);
            unsafe {
                let _ = PostMessageW(Some(hwnd), WM_LBUTTONDOWN, WPARAM(1), pack_xy(100, 120));
                let _ = PostMessageW(Some(hwnd), WM_MOUSEMOVE, WPARAM(1), pack_xy(500, 420));
                let _ = PostMessageW(Some(hwnd), WM_LBUTTONUP, WPARAM(0), pack_xy(500, 420));
            }

            let res = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("overlay did not emit Confirmed result");
            handle.join().expect("overlay thread panicked");

            assert!(paints.load(Ordering::Relaxed) >= 2, "redraw did not execute");
            assert_eq!(
                res,
                RegionOverlayResult::Confirmed(CropRect {
                    x: 100,
                    y: 120,
                    width: 400,
                    height: 300,
                })
            );
        }

        #[test]
        fn overlay_escape_cancels_cleanly() {
            let mon = MonitorInfo {
                index: 0,
                name: "Test".into(),
                x: 0,
                y: 0,
                width: 640,
                height: 480,
                is_primary: true,
            };
            let (tx, rx) = crossbeam_channel::bounded(1);
            let hwnd_slot = Arc::new(AtomicIsize::new(0));
            let cancel_flag = Arc::new(AtomicBool::new(false));
            let paints = Arc::new(AtomicU32::new(0));

            let slot_c = Arc::clone(&hwnd_slot);
            let cancel_c = Arc::clone(&cancel_flag);
            let paints_c = Arc::clone(&paints);
            let handle = thread::spawn(move || {
                run_overlay_window(mon, tx, slot_c, cancel_c, paints_c);
            });

            let hwnd = wait_for_hwnd(&hwnd_slot);
            unsafe {
                let _ = PostMessageW(
                    Some(hwnd),
                    WM_KEYDOWN,
                    WPARAM(VK_ESCAPE.0 as usize),
                    LPARAM(0),
                );
            }

            let res = rx
                .recv_timeout(Duration::from_secs(3))
                .expect("overlay did not cancel on Escape");
            handle.join().expect("overlay thread panicked");
            assert_eq!(res, RegionOverlayResult::Cancelled);
        }
    }
}
