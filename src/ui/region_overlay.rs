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

        // The picker wakes the dock on completion without periodic polling.
        // Also wake it if spawning fails or the worker unwinds.
        struct WakeDock(egui::Context);
        impl Drop for WakeDock {
            fn drop(&mut self) {
                self.0.request_repaint();
            }
        }
        let wake = WakeDock(egui_ctx);
        let worker = thread::Builder::new()
            .name("capstan-region-overlay".into())
            .spawn(move || {
                let _wake = wake;
                #[cfg(windows)]
                {
                    win32_overlay::run_overlay_window(
                        mon,
                        tx,
                        hwnd_slot,
                        cancel_flag,
                        paint_counter,
                    );
                }
                #[cfg(not(windows))]
                {
                    let _ = (mon, hwnd_slot, cancel_flag, paint_counter);
                    let _ = tx.send(RegionOverlayResult::Cancelled);
                }
            });
        if let Err(error) = worker {
            tracing::warn!("Could not start the region picker: {error}");
            self.cancel();
        }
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
mod preview;

#[cfg(windows)]
mod win32_overlay {
    use super::preview::Preview;
    use super::*;
    use std::sync::OnceLock;
    use tracing::{debug, warn};
    use windows::core::w;
    use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture, VK_ESCAPE};
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW,
        GetWindowLongPtrW, LoadCursorW, PostQuitMessage, RegisterClassW, SetForegroundWindow,
        SetWindowLongPtrW, ShowWindow, TranslateMessage, GWLP_USERDATA, IDC_CROSS, MSG, SW_SHOW,
        WM_CANCELMODE, WM_CAPTURECHANGED, WM_CHAR, WM_CLOSE, WM_DESTROY, WM_ERASEBKGND, WM_KEYDOWN,
        WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_RBUTTONUP, WNDCLASSW,
        WS_EX_NOREDIRECTIONBITMAP, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    static CLASS_REGISTERED: OnceLock<()> = OnceLock::new();

    struct OverlayData {
        mon_w: i32,
        mon_h: i32,
        preview: Preview,
        anchor: Option<(i32, i32)>,
        cursor: (i32, i32),
        preset: AspectPreset,
        confirmed: Option<CropRect>,
        last_rect: Option<RECT>,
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

        // WM_MOUSEMOVE already combines physical movement in the Windows
        // queue. Submit the newest bounds immediately, including single pixels.
        unsafe fn paint_preview(&mut self) -> windows::core::Result<()> {
            let Some(r) = self.selection() else {
                return Ok(());
            };
            if self.last_rect != Some(r) {
                self.preview.show(r)?;
                self.last_rect = Some(r);
                self.paint_counter.fetch_add(1, Ordering::Relaxed);
            }
            Ok(())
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
        // DirectComposition supplies the visuals. The popup catches input
        // without a background brush or a monitor-sized backing bitmap.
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
        let preview = match unsafe { Preview::new(hwnd, mon_w, mon_h) } {
            Ok(preview) => preview,
            Err(error) => {
                unsafe {
                    let _ = DestroyWindow(hwnd);
                }
                warn!("Could not create region preview: {error}");
                let _ = tx.send(RegionOverlayResult::Cancelled);
                return;
            }
        };
        paint_counter.fetch_add(1, Ordering::Relaxed);

        // The window, message loop and state stay on this thread. Keep data
        // in place until WM_DESTROY clears the window's pointer.
        let mut data = OverlayData {
            mon_w,
            mon_h,
            preview,
            anchor: None,
            cursor: (0, 0),
            preset: AspectPreset::Freeform,
            confirmed: None,
            last_rect: None,
            paint_counter,
        };
        unsafe {
            let ptr = std::ptr::from_mut(&mut data);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, ptr as isize);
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
                    if let Err(err) = data
                        .preview
                        .set_preset(preset)
                        .and_then(|_| data.paint_preview())
                    {
                        warn!("Could not change region preset: {err}");
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            WM_LBUTTONDOWN => {
                let data = &mut *ptr;
                data.cursor = unpack_lparam_xy(lparam);
                data.anchor = Some(data.cursor);
                data.last_rect = None;
                SetCapture(hwnd);
            }
            WM_MOUSEMOVE => {
                let data = &mut *ptr;
                let pos = unpack_lparam_xy(lparam);
                if data.anchor.is_some() && data.cursor != pos {
                    data.cursor = pos;
                    if let Err(err) = data.paint_preview() {
                        warn!("Could not display region: {err}");
                        let _ = DestroyWindow(hwnd);
                    }
                }
            }
            WM_LBUTTONUP => {
                let data = &mut *ptr;
                // The final button event can have a newer position than the last move.
                data.cursor = unpack_lparam_xy(lparam);
                if let Some(r) = data.selection() {
                    data.anchor = None;
                    if r.right - r.left >= 24 && r.bottom - r.top >= 24 {
                        data.confirmed = Some(data.rect_to_crop(r));
                        let _ = DestroyWindow(hwnd);
                    } else {
                        let _ = data.preview.hide_selection();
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
        use std::time::{Duration, Instant};
        use windows::Win32::Foundation::POINT;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetWindowLongW, PostMessageW, SendMessageW, GWL_EXSTYLE, SW_SHOWNOACTIVATE,
            WS_EX_LAYERED, WS_EX_NOACTIVATE,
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
            // Mouse-up can be newer than the last move.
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
        fn overlay_updates_on_single_pixels_and_only_rounds_on_release() {
            let picker = Picker::open(-8000, 0, 800, 600);
            picker.post(WM_LBUTTONDOWN, 1, pack_xy(101, 121));
            for x in [499, 500, 501, 502] {
                picker.post(WM_MOUSEMOVE, 1, pack_xy(x, 422));
            }
            picker.post(WM_LBUTTONUP, 0, pack_xy(502, 422));
            let (result, paints) = picker.finish();
            assert!(
                paints >= 5,
                "each one-pixel step should reach the compositor"
            );
            assert_eq!(
                result,
                RegionOverlayResult::Confirmed(CropRect {
                    x: 101,
                    y: 121,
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
        #[ignore = "Manual sustained drag latency check"]
        fn overlay_sustained_drag() {
            for (width, height) in [(1920, 1080), (5120, 1440)] {
                let picker = Picker::open(-8000, 0, width, height);
                let send = |msg, x, y| unsafe {
                    let _ = SendMessageW(picker.hwnd, msg, Some(WPARAM(1)), Some(pack_xy(x, y)));
                };
                send(WM_LBUTTONDOWN, 20, 20);
                // Warm up, then feed one-pixel steps at 120 Hz. Measure time
                // inside the picker, independently of desktop presentation.
                let x = width as i32 - 180;
                let y = height as i32 - 180;
                send(WM_MOUSEMOVE, x, y);
                thread::sleep(Duration::from_millis(80));
                let before = picker.paints.load(Ordering::Relaxed);
                let mut latencies = Vec::new();
                let start = Instant::now();
                for i in 1..=120 {
                    let due = start + Duration::from_secs_f64(i as f64 / 120.0);
                    thread::sleep(due.saturating_duration_since(Instant::now()));
                    let sent = Instant::now();
                    send(WM_MOUSEMOVE, x + i, y + i);
                    latencies.push(sent.elapsed());
                }
                let elapsed = start.elapsed();
                thread::sleep(Duration::from_millis(60));
                let updates = picker.paints.load(Ordering::Relaxed) - before;
                picker.post(WM_LBUTTONUP, 0, pack_xy(x + 120, y + 120));
                let (result, _) = picker.finish();
                latencies.sort_unstable();
                println!("{width}x{height}: {updates} previews for 120 inputs in {elapsed:?}, median {:?}, p95 {:?}, max {:?}", latencies[59], latencies[113], latencies[119]);
                assert_eq!(
                    result,
                    RegionOverlayResult::Confirmed(CropRect {
                        x: 20,
                        y: 20,
                        width: width - 80,
                        height: height - 80
                    })
                );
            }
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
                let outside = read_color(460, 280);
                let top = read_color(260, 151);
                let bottom = read_color(260, 388);
                let left = read_color(121, 280);
                let past_corner = read_color(480, 151);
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
                assert_eq!(outside, background);
                assert_eq!(
                    past_corner, background,
                    "stripe must stop at the right corner"
                );
                assert_eq!([top, bottom, left], [edge; 3]);
                assert!(paints >= 3);
                assert_eq!(result, RegionOverlayResult::Cancelled);
            }
        }
    }
}
