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

/// Handles pointer input on a transparent Windows popup. Only the controls
/// and narrow selection edges allocate drawing surfaces.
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

    pub fn open_for_monitor(&mut self, monitor: &MonitorInfo, egui_ctx: egui::Context) {
        if self.open {
            return;
        }
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.result_rx = Some(rx);
        self.open = true;
        // A cancelled worker may still be closing when the next picker opens.
        self.cancel_flag = Arc::new(AtomicBool::new(false));
        self.active_hwnd = Arc::new(AtomicIsize::new(0));

        let mon = monitor.clone();
        let hwnd_slot = Arc::clone(&self.active_hwnd);
        let cancel_flag = Arc::clone(&self.cancel_flag);
        let paint_counter = Arc::new(AtomicU32::new(0));

        let _ = thread::Builder::new()
            .name("capstan-region-overlay".into())
            .spawn(move || {
                #[cfg(windows)]
                {
                    win32_overlay::run_overlay_window(
                        mon,
                        tx,
                        hwnd_slot,
                        cancel_flag,
                        paint_counter,
                    );

                    egui_ctx.request_repaint();
                }
                #[cfg(not(windows))]
                {
                    let _ = (mon, hwnd_slot, cancel_flag, paint_counter);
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
    use std::mem::size_of;
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};

    use tracing::{debug, warn};
    use windows::core::w;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        CreateCompatibleDC, CreateDIBSection, CreateFontW, DeleteDC, DeleteObject, DrawTextW,
        GdiFlush, SelectObject, SetBkMode, SetTextColor, AC_SRC_ALPHA, AC_SRC_OVER, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, BLENDFUNCTION, DIB_RGB_COLORS, DT_CALCRECT, DT_CENTER,
        DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_SEMIBOLD, HBITMAP, HDC, HFONT, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetWindowLongPtrW, KillTimer, LoadCursorW, PostQuitMessage, RegisterClassW,
        SetForegroundWindow, SetTimer, SetWindowLongPtrW, ShowWindow, TranslateMessage,
        UpdateLayeredWindow, GWLP_USERDATA, IDC_CROSS, MSG, SW_HIDE, SW_SHOW, SW_SHOWNOACTIVATE,
        ULW_ALPHA, WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND,
        WM_KEYDOWN, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
        WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const FRAME_INTERVAL: Duration = Duration::from_millis(16);
    const PREVIEW_TIMER: usize = 1;
    const INK: u32 = 0xFF1C_2127;
    const MINT: u32 = 0xFF7C_E4D0;
    const WHITE: u32 = 0xFFFF_FFFF;
    const EDGE: i32 = 8;
    const LABEL_HEIGHT: i32 = 34;
    static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();

    // The owner handles all input. Its owned popups pass input through, never
    // activate and are destroyed by Windows when the owner is destroyed.
    struct Surface {
        hwnd: HWND,
        dc: HDC,
        bmp: HBITMAP,
        bits: *mut u32,
        width: i32,
        height: i32,
        visible: bool,
    }

    impl Surface {
        unsafe fn new(owner: HWND, width: i32, height: i32) -> Option<Self> {
            let hwnd = CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TRANSPARENT,
                w!("STATIC"),
                None,
                WS_POPUP,
                0,
                0,
                1,
                1,
                Some(owner),
                None,
                None,
                None,
            )
            .ok()?;
            let bmi = BITMAPINFO {
                bmiHeader: BITMAPINFOHEADER {
                    biSize: size_of::<BITMAPINFOHEADER>() as u32,
                    biWidth: width,
                    biHeight: -height,
                    biPlanes: 1,
                    biBitCount: 32,
                    biCompression: BI_RGB.0,
                    ..Default::default()
                },
                ..Default::default()
            };
            let mut bits = std::ptr::null_mut();
            let bmp = CreateDIBSection(None, &bmi, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() || bits.is_null() {
                let _ = DeleteObject(bmp.into());
                if !dc.is_invalid() {
                    let _ = DeleteDC(dc);
                }
                return None;
            }
            SelectObject(dc, bmp.into());
            Some(Self {
                hwnd,
                dc,
                bmp,
                bits: bits.cast(),
                width,
                height,
                visible: false,
            })
        }

        fn pixels(&mut self) -> &mut [u32] {
            // The top-down, 32-bit DIB has no row padding. It lives as long as this DC.
            unsafe {
                std::slice::from_raw_parts_mut(
                    self.bits,
                    self.width as usize * self.height as usize,
                )
            }
        }

        unsafe fn show(&mut self, x: i32, y: i32, width: i32, height: i32) {
            debug_assert!(width > 0 && width <= self.width && height > 0 && height <= self.height);
            let blend = BLENDFUNCTION {
                BlendOp: AC_SRC_OVER as u8,
                BlendFlags: 0,
                SourceConstantAlpha: 255,
                AlphaFormat: AC_SRC_ALPHA as u8,
            };
            if let Err(err) = UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x, y }),
                Some(&SIZE {
                    cx: width,
                    cy: height,
                }),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            ) {
                warn!("Could not display selection: {err}");
                return;
            }
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNOACTIVATE);
                self.visible = true;
            }
        }

        unsafe fn hide(&mut self) {
            if self.visible {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
                self.visible = false;
            }
        }

        // A dark outer line stays visible on white pages. The white inner line
        // and mint corners mark the exact boundaries on dark backgrounds.
        unsafe fn edge(
            &mut self,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            horizontal: bool,
            flip: bool,
        ) {
            let stride = self.width as usize;
            let pixels = self.pixels();
            for row in 0..height {
                let start = row as usize * stride;
                for (col, pixel) in pixels[start..start + width as usize].iter_mut().enumerate() {
                    let (across, along, len) = if horizontal {
                        (row, col as i32, width)
                    } else {
                        (col as i32, row, height)
                    };
                    let offset = if flip { EDGE - 1 - across } else { across };
                    *pixel = match offset {
                        0 => INK,
                        1 | 2 => MINT,
                        3 => WHITE,
                        _ if along < 7 || along >= len - 7 => MINT,
                        _ => 0,
                    };
                }
            }
            self.show(x, y, width, height);
        }

        unsafe fn label(&mut self, text: &str, font: HFONT) -> i32 {
            let old_font = SelectObject(self.dc, font.into());
            SetBkMode(self.dc, TRANSPARENT);
            SetTextColor(self.dc, COLORREF(0x00FF_FFFF));
            let mut text: Vec<u16> = text.encode_utf16().collect();
            let mut rect = RECT::default();
            let _ = DrawTextW(
                self.dc,
                &mut text,
                &mut rect,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            let width = (rect.right + 28).min(self.width);
            rect.right = width;
            rect.bottom = self.height;
            self.pixels().fill(INK);
            let _ = DrawTextW(
                self.dc,
                &mut text,
                &mut rect,
                DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(self.dc, old_font);
            // Finish GDI writes before restoring alpha on the text pixels.
            let _ = GdiFlush();
            let stride = self.width as usize;
            for row in self.pixels().chunks_exact_mut(stride) {
                for p in &mut row[..width as usize] {
                    *p |= 0xFF00_0000;
                }
                row[..3].fill(MINT);
            }
            width
        }
    }

    impl Drop for Surface {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteDC(self.dc);
                let _ = DeleteObject(self.bmp.into());
            }
        }
    }

    struct Preview {
        banner: Surface,
        badge: Surface,
        edges: [Surface; 4],
        font: HFONT,
    }

    impl Preview {
        unsafe fn new(hwnd: HWND, width: i32, height: i32) -> Option<Self> {
            // Allocate two narrow rows, two narrow columns and two short
            // labels. No display-sized bitmap, even for a full-monitor drag.
            Some(Self {
                banner: Surface::new(hwnd, (width - 16).min(960), LABEL_HEIGHT)?,
                badge: Surface::new(hwnd, (width - 16).min(320), LABEL_HEIGHT)?,
                edges: [
                    Surface::new(hwnd, width, EDGE)?,
                    Surface::new(hwnd, width, EDGE)?,
                    Surface::new(hwnd, EDGE, height)?,
                    Surface::new(hwnd, EDGE, height)?,
                ],
                font: CreateFontW(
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
                    FONT_QUALITY(4),
                    0,
                    w!("Segoe UI"),
                ),
            })
        }

        unsafe fn hide_selection(&mut self) {
            for edge in &mut self.edges {
                edge.hide();
            }
            self.badge.hide();
        }
    }

    impl Drop for Preview {
        fn drop(&mut self) {
            unsafe {
                let _ = DeleteObject(self.font.into());
            }
        }
    }

    struct OverlayData {
        mon_x: i32,
        mon_y: i32,
        mon_w: i32,
        mon_h: i32,
        preview: Preview,
        anchor: Option<(i32, i32)>,
        cursor: (i32, i32),
        preset: AspectPreset,
        confirmed: Option<CropRect>,
        last_paint: Option<Instant>,
        scheduled: bool,
        paint_counter: Arc<AtomicU32>,
    }

    impl OverlayData {
        fn selection(&self) -> Option<RECT> {
            let (ax, ay) = self.anchor?;
            Some(build_rect_aspect(
                ax,
                ay,
                self.cursor.0,
                self.cursor.1,
                self.preset.ratio(),
                self.mon_w,
                self.mon_h,
            ))
        }

        fn rect_to_crop(&self, r: RECT) -> CropRect {
            CropRect {
                x: r.left.max(0) as u32,
                y: r.top.max(0) as u32,
                width: (r.right - r.left).max(2) as u32,
                height: (r.bottom - r.top).max(2) as u32,
            }
            .clamp_even(self.mon_w as u32, self.mon_h as u32)
        }

        unsafe fn show_instructions(&mut self) {
            let mode = self.preset.label();
            let text = if self.mon_w >= 760 {
                format!("Drag to select   •   {mode}      [1] Free   [2] 16:9   [3] 9:16   [4] 1:1      Esc or right-click to cancel")
            } else {
                format!("Drag   •   {mode}   •   Esc to cancel")
            };
            let width = self.preview.banner.label(&text, self.preview.font);
            self.preview.banner.show(
                self.mon_x + (self.mon_w - width) / 2,
                self.mon_y + 16,
                width,
                LABEL_HEIGHT,
            );
            self.paint_counter.fetch_add(1, Ordering::Relaxed);
        }

        unsafe fn cancel_timer(&mut self, hwnd: HWND) {
            if self.scheduled {
                let _ = KillTimer(Some(hwnd), PREVIEW_TIMER);
                self.scheduled = false;
            }
        }

        // Keep only the newest pointer position. The first move paints
        // immediately, subsequent moves share a single pending timer.
        unsafe fn request_preview(&mut self, hwnd: HWND) {
            let elapsed = self
                .last_paint
                .map(|t| t.elapsed())
                .unwrap_or(FRAME_INTERVAL);
            if elapsed < FRAME_INTERVAL {
                if self.scheduled {
                    return;
                }
                let delay = (FRAME_INTERVAL - elapsed).as_millis() as u32 + 1;
                self.scheduled = SetTimer(Some(hwnd), PREVIEW_TIMER, delay, None) != 0;
                if self.scheduled {
                    return;
                }
            }
            self.paint_preview(hwnd);
        }

        unsafe fn paint_preview(&mut self, hwnd: HWND) {
            self.cancel_timer(hwnd);
            let Some(r) = self.selection() else {
                return;
            };
            self.last_paint = Some(Instant::now());
            let width = r.right - r.left;
            let height = r.bottom - r.top;
            if width < EDGE || height < EDGE {
                self.preview.hide_selection();
                return;
            }
            let x = self.mon_x + r.left;
            let y = self.mon_y + r.top;
            let [top, bottom, left, right] = &mut self.preview.edges;
            top.edge(x, y, width, EDGE, true, false);
            bottom.edge(x, y + height - EDGE, width, EDGE, true, true);
            left.edge(x, y, EDGE, height, false, false);
            right.edge(x + width - EDGE, y, EDGE, height, false, true);

            let crop = self.rect_to_crop(r);
            let text = format!(
                "{} × {} px   •   {}",
                crop.width,
                crop.height,
                self.preset.label()
            );
            let badge_width = self.preview.badge.label(&text, self.preview.font);
            let badge_x = r.left.clamp(8, self.mon_w - badge_width - 8);
            let badge_y = if r.bottom + LABEL_HEIGHT + 10 <= self.mon_h {
                r.bottom + 8
            } else {
                (r.top - LABEL_HEIGHT - 8).max(60)
            };
            self.preview.badge.show(
                self.mon_x + badge_x,
                self.mon_y + badge_y,
                badge_width,
                LABEL_HEIGHT,
            );
            self.paint_counter.fetch_add(1, Ordering::Relaxed);
        }
    }

    pub fn run_overlay_window(
        mon: MonitorInfo,
        tx: Sender<RegionOverlayResult>,
        hwnd_slot: Arc<AtomicIsize>,
        cancel_flag: Arc<AtomicBool>,
        paint_counter: Arc<AtomicU32>,
    ) {
        let class_name = w!("CapstanLiveRegionOverlay");
        let hinstance = unsafe { GetModuleHandleW(None).unwrap_or_default() };
        CLASS_REGISTERED.get_or_init(|| unsafe {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                hCursor: LoadCursorW(None, IDC_CROSS).unwrap_or_default(),
                lpszClassName: class_name,
                ..Default::default()
            };
            let atom = RegisterClassW(&wc);
            debug!(atom, "Registered CapstanLiveRegionOverlay class");
        });

        let mon_w = mon.width.max(320) as i32;
        let mon_h = mon.height.max(240) as i32;
        // This popup is only a mouse/keyboard target. No background brush,
        // redirected surface, full-screen alpha blending or GPU swap chain.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP,
                class_name,
                w!("Capstan Region Select"),
                WS_POPUP,
                mon.x,
                mon.y,
                mon_w,
                mon_h,
                None,
                None,
                Some(hinstance.into()),
                None,
            )
        };
        let Ok(hwnd) = hwnd else {
            warn!("Could not open the region picker");
            let _ = tx.send(RegionOverlayResult::Cancelled);
            return;
        };
        let Some(preview) = (unsafe { Preview::new(hwnd, mon_w, mon_h) }) else {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
            warn!("Could not create region preview");
            let _ = tx.send(RegionOverlayResult::Cancelled);
            return;
        };

        // The window, message loop and state stay on this thread. Keep data
        // in place until WM_DESTROY clears the window's pointer.
        let mut data = OverlayData {
            mon_x: mon.x,
            mon_y: mon.y,
            mon_w,
            mon_h,
            preview,
            anchor: None,
            cursor: (0, 0),
            preset: AspectPreset::Freeform,
            confirmed: None,
            scheduled: false,
            last_paint: None,
            paint_counter,
        };
        unsafe {
            let ptr = std::ptr::from_mut(&mut data);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
            let _ = ShowWindow(hwnd, SW_SHOW);
            let _ = SetForegroundWindow(hwnd);
            (*ptr).show_instructions();
        }
        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);
        if cancel_flag.load(Ordering::Acquire) {
            unsafe {
                let _ = DestroyWindow(hwnd);
            }
        }
        let mut msg = MSG::default();
        unsafe {
            while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        hwnd_slot.store(0, Ordering::Release);
        let result = data.confirmed.map_or(
            RegionOverlayResult::Cancelled,
            RegionOverlayResult::Confirmed,
        );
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

        match msg {
            WM_ERASEBKGND => return LRESULT(1),
            WM_KEYDOWN if wparam.0 as u16 == VK_ESCAPE.0 => {
                let _ = DestroyWindow(hwnd);
            }
            WM_RBUTTONUP | WM_CLOSE | WM_CANCELMODE => {
                let _ = DestroyWindow(hwnd);
            }
            WM_CHAR => {
                let data = &mut *ptr;
                let preset = match wparam.0 as u8 {
                    b'1' => AspectPreset::Freeform,
                    b'2' => AspectPreset::Ratio16x9,
                    b'3' => AspectPreset::Ratio9x16,
                    b'4' => AspectPreset::Ratio1x1,
                    _ => return LRESULT(0),
                };
                if data.preset != preset {
                    data.preset = preset;
                    data.show_instructions();
                    if data.anchor.is_some() {
                        data.request_preview(hwnd);
                    }
                }
            }
            WM_LBUTTONDOWN => {
                let data = &mut *ptr;
                data.cursor = unpack_lparam_xy(lparam);
                data.anchor = Some(data.cursor);
                data.last_paint = None;
                SetCapture(hwnd);
            }
            WM_MOUSEMOVE => {
                let data = &mut *ptr;
                let pos = unpack_lparam_xy(lparam);
                if data.anchor.is_some() && data.cursor != pos {
                    data.cursor = pos;
                    data.request_preview(hwnd);
                }
            }
            WM_TIMER if wparam.0 == PREVIEW_TIMER => {
                let data = &mut *ptr;
                if data.scheduled {
                    data.paint_preview(hwnd);
                }
            }
            WM_LBUTTONUP => {
                let data = &mut *ptr;
                // Never wait for the preview timer or use the last drawn bounds.
                data.cursor = unpack_lparam_xy(lparam);
                if let Some(r) = data.selection() {
                    data.anchor = None;
                    data.cancel_timer(hwnd);
                    if r.right - r.left >= 24 && r.bottom - r.top >= 24 {
                        data.confirmed = Some(data.rect_to_crop(r));
                        let _ = DestroyWindow(hwnd);
                    } else {
                        data.preview.hide_selection();
                        let _ = ReleaseCapture();
                    }
                }
            }
            WM_CAPTURECHANGED => {
                if (*ptr).anchor.is_some() {
                    let _ = DestroyWindow(hwnd);
                }
            }
            WM_DESTROY => {
                SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                (*ptr).cancel_timer(hwnd);
                let _ = ReleaseCapture();
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, wparam, lparam),
        }
        LRESULT(0)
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
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, PostMessageW, SendMessageW, GWL_EXSTYLE,
        };

        fn pack_xy(x: i32, y: i32) -> LPARAM {
            let low = (x as u16) as usize;
            let high = ((y as u16) as usize) << 16;
            LPARAM((low | high) as isize)
        }

        struct Picker {
            hwnd: HWND,
            paints: Arc<AtomicU32>,
            rx: Receiver<RegionOverlayResult>,
            worker: thread::JoinHandle<()>,
        }

        impl Picker {
            fn open(x: i32, y: i32, width: u32, height: u32) -> Self {
                let mon = MonitorInfo {
                    index: 0,
                    name: "Test".into(),
                    x,
                    y,
                    width,
                    height,
                    is_primary: false,
                };
                let (tx, rx) = crossbeam_channel::bounded(1);
                let slot = Arc::new(AtomicIsize::new(0));
                let paints = Arc::new(AtomicU32::new(0));
                let worker = {
                    let slot = slot.clone();
                    let paints = paints.clone();
                    thread::spawn(move || {
                        run_overlay_window(mon, tx, slot, Arc::new(AtomicBool::new(false)), paints)
                    })
                };
                let deadline = Instant::now() + Duration::from_secs(3);
                loop {
                    let raw = slot.load(Ordering::Acquire);
                    if raw != 0 {
                        return Self {
                            hwnd: HWND(raw as *mut _),
                            paints,
                            rx,
                            worker,
                        };
                    }
                    assert!(
                        !worker.is_finished() && Instant::now() < deadline,
                        "picker failed to start"
                    );
                    thread::sleep(Duration::from_millis(10));
                }
            }

            fn post(&self, msg: u32, value: usize, pos: LPARAM) {
                unsafe { PostMessageW(Some(self.hwnd), msg, WPARAM(value), pos).unwrap() }
            }

            fn finish(self) -> (RegionOverlayResult, u32) {
                let result = self.rx.recv_timeout(Duration::from_secs(8)).unwrap();
                self.worker.join().unwrap();
                (result, self.paints.load(Ordering::Relaxed))
            }
        }

        #[test]
        fn overlay_idle_and_hover_do_not_redraw() {
            let picker = Picker::open(-8000, 0, 5120, 1440);
            let style = unsafe { GetWindowLongW(picker.hwnd, GWL_EXSTYLE) } as u32;
            for x in 0..128 {
                picker.post(WM_MOUSEMOVE, 0, pack_xy(x, 110));
            }
            picker.post(WM_KEYDOWN, VK_ESCAPE.0 as usize, LPARAM(0));
            let (result, paints) = picker.finish();
            assert_eq!(result, RegionOverlayResult::Cancelled);
            assert_eq!(paints, 1, "only draw the instructions once");
            assert_eq!(style & WS_EX_LAYERED.0, 0);
            assert_ne!(style & WS_EX_NOREDIRECTIONBITMAP.0, 0);
        }

        #[test]
        fn overlay_drag_and_release_confirms_exact_crop() {
            let picker = Picker::open(-8000, 0, 800, 600);
            picker.post(WM_LBUTTONDOWN, 1, pack_xy(100, 120));
            picker.post(WM_MOUSEMOVE, 1, pack_xy(320, 240));
            picker.post(WM_MOUSEMOVE, 1, pack_xy(360, 280));
            // Mouse-up may arrive before the next scheduled paint.
            picker.post(WM_LBUTTONUP, 0, pack_xy(500, 420));
            let (result, paints) = picker.finish();
            assert!(paints >= 2, "redraw did not execute");
            assert_eq!(
                result,
                RegionOverlayResult::Confirmed(CropRect {
                    x: 100,
                    y: 120,
                    width: 400,
                    height: 300,
                })
            );
        }

        #[test]
        fn overlay_can_retry_small_drag_with_new_preset() {
            let picker = Picker::open(-8000, 0, 800, 600);
            picker.post(WM_LBUTTONDOWN, 1, pack_xy(10, 10));
            picker.post(WM_MOUSEMOVE, 1, pack_xy(260, 180));
            picker.post(WM_MOUSEMOVE, 1, pack_xy(45, 45));
            picker.post(WM_LBUTTONUP, 0, pack_xy(20, 20));
            picker.post(WM_CHAR, b'4' as usize, LPARAM(0));
            picker.post(WM_LBUTTONDOWN, 1, pack_xy(400, 400));
            picker.post(WM_LBUTTONUP, 0, pack_xy(200, 280));
            assert_eq!(
                picker.finish().0,
                RegionOverlayResult::Confirmed(CropRect {
                    x: 200,
                    y: 200,
                    width: 200,
                    height: 200,
                })
            );
        }

        #[test]
        #[ignore = "Manual offscreen drag throughput check"]
        fn overlay_drag_benchmark() {
            for (width, height) in [(1920, 1080), (5120, 1440)] {
                let picker = Picker::open(-8000, 0, width, height);
                let start = Instant::now();
                picker.post(WM_LBUTTONDOWN, 1, pack_xy(20, 20));
                for i in 0..32 {
                    picker.post(
                        WM_MOUSEMOVE,
                        1,
                        pack_xy(width as i32 - 40 - i * 4, height as i32 - 40 - i * 2),
                    );
                }
                picker.post(WM_LBUTTONUP, 0, pack_xy(520, 320));
                let (result, paints) = picker.finish();
                println!(
                    "{width}x{height} 32 moves + release: {:?}, {paints} paints including startup",
                    start.elapsed()
                );
                assert_eq!(
                    result,
                    RegionOverlayResult::Confirmed(CropRect {
                        x: 20,
                        y: 20,
                        width: 500,
                        height: 300
                    })
                );
            }
        }

        #[test]
        #[ignore = "Requires an interactive Windows desktop"]
        fn overlay_live_input_and_transparency() {
            use windows::Win32::Graphics::Gdi::{GetDC, GetPixel, ReleaseDC, UpdateWindow};
            use windows::Win32::UI::WindowsAndMessaging::{WindowFromPoint, WINDOW_STYLE};

            // Check synthetic white content under the picker and the actual
            // window hit by Windows, independently of our posted mouse events.
            unsafe {
                let panel = CreateWindowExW(
                    WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                    w!("STATIC"),
                    None,
                    WS_POPUP | WINDOW_STYLE(6), // SS_WHITERECT
                    20,
                    50,
                    640,
                    400,
                    None,
                    None,
                    None,
                    None,
                )
                .unwrap();
                let _ = ShowWindow(panel, SW_SHOWNOACTIVATE);
                let _ = UpdateWindow(panel);
                let picker = Picker::open(20, 50, 640, 400);
                thread::sleep(Duration::from_millis(250));
                let point = POINT { x: 260, y: 230 };
                let hit = WindowFromPoint(point);
                let hwnd = picker.hwnd;
                let read_color = |x, y| {
                    let screen = GetDC(None);
                    let color = GetPixel(screen, x, y);
                    ReleaseDC(None, screen);
                    color.0
                };
                let background = read_color(point.x, point.y);
                let idle = picker.paints.load(Ordering::Relaxed);
                let _ = SendMessageW(
                    hwnd,
                    WM_LBUTTONDOWN,
                    Some(WPARAM(1)),
                    Some(pack_xy(100, 100)),
                );
                let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(pack_xy(320, 200)));
                let _ = SendMessageW(hwnd, WM_MOUSEMOVE, Some(WPARAM(1)), Some(pack_xy(440, 340)));
                thread::sleep(Duration::from_millis(150));
                let edge = read_color(458, 280);
                let inside = read_color(point.x, point.y);
                picker.post(WM_RBUTTONUP, 0, LPARAM(0));
                let (result, paints) = picker.finish();
                DestroyWindow(panel).unwrap();
                println!("hit: {}, idle: {idle}, total: {paints}, background: {background:x}, inside: {inside:x}, edge: {edge:x}", hit == hwnd);
                assert_eq!(hit, hwnd);
                assert_eq!(idle, 1);
                assert_eq!(background, 0xffffff);
                assert_eq!(inside, background);
                assert_ne!(edge, background);
                assert!(paints >= 3);
                assert_eq!(result, RegionOverlayResult::Cancelled);
            }
        }
    }
}
