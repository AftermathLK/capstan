use std::sync::atomic::{AtomicBool, AtomicIsize, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use crossbeam_channel::Receiver;
use eframe::egui;

use crate::capture::MonitorInfo;

pub enum CountdownTick {
    Idle,
    Counting,
    Finished,
    Cancelled,
}

/// Manages a click-through, self-excluded native Win32 3-second countdown overlay
/// running on its own lightweight thread (zero secondary GPU viewports).
pub struct CountdownState {
    active: bool,
    result_rx: Option<Receiver<CountdownTick>>,
    cancel_flag: Arc<AtomicBool>,
    active_hwnd: Arc<AtomicIsize>,
}

impl CountdownState {
    pub fn new() -> Self {
        Self {
            active: false,
            result_rx: None,
            cancel_flag: Arc::new(AtomicBool::new(false)),
            active_hwnd: Arc::new(AtomicIsize::new(0)),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn start(
        &mut self,
        monitor: Option<&MonitorInfo>,
        main_hwnd: Option<isize>,
        egui_ctx: egui::Context,
    ) {
        if self.active {
            return;
        }
        let (cx, cy) = match monitor {
            Some(m) => (m.x + (m.width as i32) / 2, m.y + (m.height as i32) / 2),
            None => (960, 540),
        };
        let (tx, rx) = crossbeam_channel::bounded(1);
        self.result_rx = Some(rx);
        self.active = true;
        self.cancel_flag.store(false, Ordering::Release);
        self.active_hwnd.store(0, Ordering::Release);

        let cancel = Arc::clone(&self.cancel_flag);
        let hwnd_slot = Arc::clone(&self.active_hwnd);

        let _ = thread::Builder::new()
            .name("capstan-countdown".into())
            .spawn(move || {
                #[cfg(windows)]
                let outcome = win32_countdown::run_countdown_window(cx, cy, cancel, hwnd_slot);
                #[cfg(not(windows))]
                let outcome = {
                    let _ = (cx, cy, hwnd_slot);
                    thread::sleep(Duration::from_secs(3));
                    if cancel.load(Ordering::Acquire) {
                        CountdownTick::Cancelled
                    } else {
                        CountdownTick::Finished
                    }
                };
                let _ = tx.send(outcome);
                // Wake the main window if it was minimized so update() handles countdown completion immediately.
                #[cfg(windows)]
                if let Some(h) = main_hwnd {
                    unsafe {
                        use windows::Win32::Foundation::HWND;
                        use windows::Win32::UI::WindowsAndMessaging::{ShowWindow, SW_SHOWNOACTIVATE};
                        let _ = ShowWindow(HWND(h as *mut _), SW_SHOWNOACTIVATE);
                    }
                }
                egui_ctx.request_repaint();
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
        self.active = false;
        self.result_rx = None;
    }

    pub fn poll(&mut self) -> CountdownTick {
        if !self.active {
            return CountdownTick::Idle;
        }
        if let Some(rx) = &self.result_rx {
            match rx.try_recv() {
                Ok(tick) => {
                    self.active = false;
                    self.result_rx = None;
                    return tick;
                }
                Err(crossbeam_channel::TryRecvError::Disconnected) => {
                    self.active = false;
                    self.result_rx = None;
                    return CountdownTick::Cancelled;
                }
                Err(crossbeam_channel::TryRecvError::Empty) => return CountdownTick::Counting,
            }
        }
        CountdownTick::Idle
    }
}

#[cfg(windows)]
mod win32_countdown {
    use super::*;
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::sync::atomic::AtomicU32;
    use std::sync::OnceLock;

    use windows::core::PCWSTR;
    use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::Graphics::Gdi::{
        BeginPaint, CreateFontW, CreatePen, CreateSolidBrush, DeleteObject, DrawTextW, Ellipse,
        EndPaint, FillRect, InvalidateRect, SelectObject, SetBkMode, SetTextColor, UpdateWindow,
        DT_CENTER, DT_SINGLELINE, DT_VCENTER, FONT_CHARSET, FONT_CLIP_PRECISION,
        FONT_OUTPUT_PRECISION, FONT_QUALITY, FW_BOLD, HBRUSH, PAINTSTRUCT, PS_SOLID, TRANSPARENT,
    };
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowLongPtrW,
        PeekMessageW, RegisterClassW, SetLayeredWindowAttributes, SetWindowDisplayAffinity,
        SetWindowLongPtrW, ShowWindow, TranslateMessage, CS_HREDRAW, CS_VREDRAW, GWLP_USERDATA,
        HMENU, LWA_COLORKEY, MSG, PM_REMOVE, SW_SHOWNOACTIVATE, WDA_EXCLUDEFROMCAPTURE, WM_CLOSE,
        WM_ERASEBKGND, WM_PAINT, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
    };

    const SIZE: i32 = 160;
    const CHROMA_KEY: u32 = 0x00FF_00FF;
    const CIRCLE_BG: u32 = 0x0020_1610;
    const ACCENT_CYAN: u32 = 0x00FF_C841;
    const WHITE: u32 = 0x00FF_FFFF;

    static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();

    pub fn run_countdown_window(
        cx: i32,
        cy: i32,
        cancel: Arc<AtomicBool>,
        hwnd_slot: Arc<AtomicIsize>,
    ) -> CountdownTick {
        let class_name: Vec<u16> = OsStr::new("CapstanCountdownOverlayClass")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let hinstance = unsafe { GetModuleHandleW(PCWSTR::null()).unwrap_or_default() };

        CLASS_REGISTERED.get_or_init(|| unsafe {
            let wc = WNDCLASSW {
                style: CS_HREDRAW | CS_VREDRAW,
                lpfnWndProc: Some(wnd_proc),
                hInstance: hinstance.into(),
                lpszClassName: PCWSTR(class_name.as_ptr()),
                ..Default::default()
            };
            let _ = RegisterClassW(&wc);
        });

        let digit = Box::new(AtomicU32::new(3));
        let digit_ptr = Box::into_raw(digit);

        let title: Vec<u16> = OsStr::new("Capstan Countdown")
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_LAYERED
                    | WS_EX_TRANSPARENT
                    | WS_EX_NOACTIVATE,
                PCWSTR(class_name.as_ptr()),
                PCWSTR(title.as_ptr()),
                WS_POPUP,
                cx - SIZE / 2,
                cy - SIZE / 2,
                SIZE,
                SIZE,
                None,
                Some(HMENU::default()),
                Some(hinstance.into()),
                None,
            )
        };

        let Ok(hwnd) = hwnd else {
            unsafe { drop(Box::from_raw(digit_ptr)) };
            return CountdownTick::Finished;
        };

        hwnd_slot.store(hwnd.0 as isize, Ordering::Release);

        unsafe {
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, digit_ptr as isize);
            let _ = SetLayeredWindowAttributes(hwnd, COLORREF(CHROMA_KEY), 255, LWA_COLORKEY);
            let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            let _ = InvalidateRect(Some(hwnd), None, false);
            let _ = UpdateWindow(hwnd);
        }

        let started = Instant::now();
        let total = Duration::from_secs(3);
        let mut last_digit = 3u32;
        let mut msg = MSG::default();

        let outcome = loop {
            if cancel.load(Ordering::Acquire) {
                break CountdownTick::Cancelled;
            }
            let elapsed = started.elapsed();
            if elapsed >= total {
                break CountdownTick::Finished;
            }
            let rem = (total - elapsed).as_secs_f32().ceil() as u32;
            if rem != last_digit {
                last_digit = rem;
                unsafe {
                    (*digit_ptr).store(rem, Ordering::Relaxed);
                    let _ = InvalidateRect(Some(hwnd), None, false);
                }
            }

            unsafe {
                while PeekMessageW(&mut msg, Some(hwnd), 0, 0, PM_REMOVE).as_bool() {
                    let _ = TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
            thread::sleep(Duration::from_millis(20));
        };

        hwnd_slot.store(0, Ordering::Release);
        unsafe {
            let _ = DestroyWindow(hwnd);
            drop(Box::from_raw(digit_ptr));
        }

        outcome
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const AtomicU32;
                let value = if ptr.is_null() {
                    3
                } else {
                    (*ptr).load(Ordering::Relaxed)
                };

                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                if !hdc.is_invalid() {
                    let full = RECT {
                        left: 0,
                        top: 0,
                        right: SIZE,
                        bottom: SIZE,
                    };
                    let key_brush = CreateSolidBrush(COLORREF(CHROMA_KEY));
                    FillRect(hdc, &full, key_brush);

                    let bg_brush = CreateSolidBrush(COLORREF(CIRCLE_BG));
                    let pen = CreatePen(PS_SOLID, 4, COLORREF(ACCENT_CYAN));
                    let old_brush = SelectObject(hdc, bg_brush.into());
                    let old_pen = SelectObject(hdc, pen.into());
                    let _ = Ellipse(hdc, 8, 8, SIZE - 8, SIZE - 8);

                    let font_name: Vec<u16> = OsStr::new("Segoe UI")
                        .encode_wide()
                        .chain(std::iter::once(0))
                        .collect();
                    let font = CreateFontW(
                        84,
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
                    let old_font = SelectObject(hdc, font.into());
                    SetBkMode(hdc, TRANSPARENT);
                    SetTextColor(hdc, COLORREF(WHITE));
                    let mut text: Vec<u16> = OsStr::new(&value.to_string()).encode_wide().collect();
                    let mut text_rect = full;
                    let _ = DrawTextW(
                        hdc,
                        &mut text,
                        &mut text_rect,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE,
                    );

                    SelectObject(hdc, old_font);
                    SelectObject(hdc, old_brush);
                    SelectObject(hdc, old_pen);
                    let _ = DeleteObject(font.into());
                    let _ = DeleteObject(pen.into());
                    let _ = DeleteObject(HBRUSH(bg_brush.0).into());
                    let _ = DeleteObject(HBRUSH(key_brush.0).into());
                    let _ = EndPaint(hwnd, &ps);
                }
                LRESULT(0)
            }
            WM_CLOSE => {
                let _ = DestroyWindow(hwnd);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}
