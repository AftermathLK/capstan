pub mod controls;
pub mod countdown;
pub mod icon;
pub mod layout;
pub mod region_overlay;
pub mod theme;
pub mod tray_hotkeys;
pub mod trim_modal;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use anyhow::Result;
use crossbeam_channel::Receiver;
use eframe::egui;
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use tracing::{error, info, warn};

use crate::app::{ActiveRecording, RecorderEngine};
use crate::audio::AudioDeviceInfo;
use crate::capture::{
    set_window_capture_exclusion, CaptureTarget, CropRect, MonitorInfo, WindowInfo,
};
use crate::config::AppConfig;
use crate::encoder::probe::{probe_encoders, ProbeReport};
use crate::encoder::{EncoderPreference, EncoderSummary, VideoCodec};
use crate::postprocess::{
    derived_output_path, PostProcessEvent, PostProcessJob, PostProcessWorker,
};
use crate::ui::controls::{show_vertical_dock, DockAction};
use crate::ui::countdown::{CountdownState, CountdownTick};
use crate::ui::region_overlay::{RegionOverlayResult, RegionOverlayState};
use crate::ui::theme::{
    apply_capstan_theme, ACCENT_AMBER, ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED, BG_CARD, BG_PANEL,
    BORDER_SUBTLE, DIVIDER, TEXT_MUTED, TEXT_PRIMARY,
};
use crate::ui::tray_hotkeys::{ShellCommand, TrayAndHotkeys, TrayStatus};
use crate::ui::trim_modal::QuickTrimState;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CaptureModeUi {
    FullMonitor,
    CroppedRegion,
    Window,
}

pub struct CapstanApp {
    logo: egui::TextureHandle,
    engine: RecorderEngine,
    probe_rx: Option<Receiver<Result<ProbeReport>>>,
    config: AppConfig,
    monitors: Vec<MonitorInfo>,
    windows: Vec<WindowInfo>,
    output_audio_devices: Vec<AudioDeviceInfo>,
    input_audio_devices: Vec<AudioDeviceInfo>,
    mode: CaptureModeUi,
    selected_monitor: usize,
    selected_window: usize,
    crop: CropRect,
    recording: Option<ActiveRecording>,
    last_summary: Option<EncoderSummary>,
    status_error: Option<String>,
    hotkey_status: Option<String>,
    output_dir_edit: String,
    exclusion_requested: bool,
    excluded_from_capture: bool,
    main_hwnd: Option<isize>,
    frame_count: u64,
    window_visible: Arc<AtomicBool>,
    settings_open: bool,
    region_overlay: RegionOverlayState,
    countdown: CountdownState,
    tray_hotkeys: TrayAndHotkeys,
    postprocess: PostProcessWorker,
    postprocess_busy: Option<String>,
    postprocess_status: Option<String>,
    quick_trim: QuickTrimState,
    auto_stop_triggered: Arc<AtomicBool>,
    watchdog_cancel: Option<Arc<AtomicBool>>,
}

impl CapstanApp {
    pub fn new(cc: &eframe::CreationContext<'_>, config: AppConfig) -> Self {
        apply_capstan_theme(&cc.egui_ctx);
        let icon = icon::window_icon();
        let logo = cc.egui_ctx.load_texture(
            "capstan-icon",
            egui::ColorImage::from_rgba_unmultiplied(
                [icon.width as usize, icon.height as usize],
                &icon.rgba,
            ),
            egui::TextureOptions::LINEAR,
        );

        let mut main_hwnd = None;
        if let Ok(handle) = cc.window_handle() {
            if let RawWindowHandle::Win32(win32) = handle.as_raw() {
                main_hwnd = Some(win32.hwnd.get());
            }
        }

        // Start engine immediately without blocking the UI thread on FFmpeg probing.
        let engine = RecorderEngine::new_unprobed();
        let probe_rx = Some(spawn_async_probe());

        let monitors = engine.list_monitors().unwrap_or_default();
        let windows = capture_windows(&engine, main_hwnd);
        let output_audio_devices = engine.list_output_audio_devices().unwrap_or_default();
        let input_audio_devices = engine.list_input_audio_devices().unwrap_or_default();
        let selected_monitor = monitors.iter().position(|m| m.is_primary).unwrap_or(0);
        let crop = config.default_crop;
        let output_dir_edit = config.output_dir.to_string_lossy().to_string();

        let tray_hotkeys = TrayAndHotkeys::new(
            &config.hotkey_start_stop,
            &config.hotkey_pause,
            &config.hotkey_region,
            main_hwnd,
            cc.egui_ctx.clone(),
        );

        Self {
            logo,
            engine,
            probe_rx,
            config,
            monitors,
            windows,
            output_audio_devices,
            input_audio_devices,
            mode: CaptureModeUi::FullMonitor,
            selected_monitor,
            selected_window: 0,
            crop,
            recording: None,
            last_summary: None,
            status_error: None,
            hotkey_status: None,
            output_dir_edit,
            exclusion_requested: false,
            excluded_from_capture: false,
            main_hwnd,
            frame_count: 0,
            window_visible: Arc::new(AtomicBool::new(true)),
            settings_open: false,
            region_overlay: RegionOverlayState::new(),
            countdown: CountdownState::new(),
            tray_hotkeys,
            postprocess: PostProcessWorker::spawn(),
            postprocess_busy: None,
            postprocess_status: None,
            quick_trim: QuickTrimState::new(),
            auto_stop_triggered: Arc::new(AtomicBool::new(false)),
            watchdog_cancel: None,
        }
    }

    fn refresh_sources(&mut self) {
        self.monitors = self.engine.list_monitors().unwrap_or_default();
        self.refresh_windows();
        self.output_audio_devices = self.engine.list_output_audio_devices().unwrap_or_default();
        self.input_audio_devices = self.engine.list_input_audio_devices().unwrap_or_default();
        if self.selected_monitor >= self.monitors.len() {
            self.selected_monitor = 0;
        }
        self.probe_rx = Some(spawn_async_probe());
    }

    fn refresh_windows(&mut self) {
        let previous = self.windows.get(self.selected_window).map(|w| w.hwnd);
        self.windows = capture_windows(&self.engine, self.main_hwnd);
        self.selected_window = self
            .windows
            .iter()
            .position(|w| Some(w.hwnd) == previous)
            .unwrap_or(0);
    }

    fn current_target(&self) -> Option<CaptureTarget> {
        match self.mode {
            CaptureModeUi::FullMonitor => {
                self.monitors
                    .get(self.selected_monitor)
                    .map(|m| CaptureTarget::Monitor {
                        index: m.index,
                        crop: None,
                    })
            }
            CaptureModeUi::CroppedRegion => {
                self.monitors
                    .get(self.selected_monitor)
                    .map(|m| CaptureTarget::Monitor {
                        index: m.index,
                        crop: Some(self.crop),
                    })
            }
            CaptureModeUi::Window => self
                .windows
                .get(self.selected_window)
                .map(|w| CaptureTarget::Window { hwnd: w.hwnd }),
        }
    }

    // A crop outside the dock already omits it. Avoid changing display affinity
    // there, since some Windows display paths also suppress excluded windows.
    fn dock_outside_region(&self) -> bool {
        if self.mode != CaptureModeUi::CroppedRegion {
            return false;
        }
        let Some(monitor) = self.monitors.get(self.selected_monitor) else {
            return false;
        };
        let Some(dock) = self.main_hwnd.and_then(layout::physical_window_rect) else {
            return false;
        };
        layout::outside_crop(dock, monitor, self.crop)
    }

    fn protect_dock_motion(&mut self) {
        if self.recording.is_some() {
            self.set_capture_exclusion(true);
        }
    }

    fn set_capture_exclusion(&mut self, exclude: bool) {
        let exclude = exclude && self.config.exclude_dock_from_capture;
        // Avoid retrying an unsupported affinity request on every repaint.
        if self.exclusion_requested == exclude {
            return;
        }
        self.exclusion_requested = exclude;
        if let Some(hwnd) = self.main_hwnd {
            match set_window_capture_exclusion(hwnd, exclude) {
                Ok(()) => self.excluded_from_capture = exclude,
                Err(e) => warn!("Could not update WDA_EXCLUDEFROMCAPTURE({exclude}): {e}"),
            }
        }
    }

    fn snap_dock_right(&mut self, ctx: &egui::Context) {
        self.protect_dock_motion();
        if let Some(monitor) = self
            .monitors
            .get(self.selected_monitor)
            .or_else(|| self.monitors.first())
        {
            let bounds = layout::monitor_rect(monitor, ctx.pixels_per_point());
            let size = layout::window_size(&self.config, self.settings_open);
            let pos = layout::anchored_position(bounds.right_center(), size, bounds);
            ctx.send_viewport_cmd(egui::ViewportCommand::OuterPosition(pos));
        }
    }

    fn set_settings_open(&mut self, ctx: &egui::Context, open: bool) {
        if self.settings_open != open {
            self.protect_dock_motion();
            self.settings_open = open;
            layout::toggle_drawer(ctx, &self.config, open, &self.monitors);
        }
    }

    fn request_start_recording(&mut self, ctx: &egui::Context) {
        if self.recording.is_some() || self.countdown.is_active() || self.region_overlay.open {
            return;
        }

        if self.config.countdown_enabled {
            let mon = self.monitors.get(self.selected_monitor);
            self.countdown.start(mon, ctx.clone());
        } else {
            self.start_recording_now(ctx);
        }
    }

    fn start_recording_now(&mut self, ctx: &egui::Context) {
        self.status_error = None;
        self.config.default_crop = self.crop;
        let _ = self.config.save();

        let Some(target) = self.current_target() else {
            self.status_error = Some("No capture target selected".into());
            self.set_main_window_visible(ctx, true);
            self.set_settings_open(ctx, true);
            return;
        };

        self.set_capture_exclusion(!self.dock_outside_region());

        match self.engine.start_recording(&self.config, target, None) {
            Ok(active) => {
                self.set_main_window_visible(ctx, !self.config.hide_dock_on_record);
                let cancel = Arc::new(AtomicBool::new(false));
                self.watchdog_cancel = Some(Arc::clone(&cancel));
                self.auto_stop_triggered = Arc::new(AtomicBool::new(false));
                spawn_recording_watchdog(
                    Arc::clone(&active.clock),
                    self.config.max_recording_duration(),
                    Arc::clone(&self.auto_stop_triggered),
                    cancel,
                    self.main_hwnd,
                    Arc::clone(&self.window_visible),
                    ctx.clone(),
                );
                self.recording = Some(active);
                self.tray_hotkeys.set_status(TrayStatus::Recording);
            }
            Err(e) => {
                error!("Failed to start recording: {e:#}");
                self.set_capture_exclusion(false);
                self.status_error = Some(format!("Start failed: {e}"));
                self.set_main_window_visible(ctx, true);
                self.set_settings_open(ctx, true);
            }
        }
    }

    fn stop_recording(&mut self, ctx: Option<&egui::Context>) {
        self.countdown.cancel();
        if let Some(cancel) = self.watchdog_cancel.take() {
            cancel.store(true, Ordering::Release);
        }
        self.auto_stop_triggered.store(false, Ordering::Release);
        if let Some(active) = self.recording.take() {
            let had_audio = active.audio_track_count > 0;
            match active.stop() {
                Ok(summary) => {
                    let mkv_path = summary.output_path.clone();
                    let dur_secs = summary.active_duration.as_secs_f64();

                    if self.config.auto_remux_mp4 {
                        if let Some(probe) = &self.engine.probe {
                            let mp4_path = derived_output_path(&mkv_path, "", "mp4");
                            self.postprocess.submit(PostProcessJob::RemuxMp4 {
                                ffmpeg_path: probe.ffmpeg_path.clone(),
                                input_mkv: mkv_path.clone(),
                                output_mp4: mp4_path,
                            });
                        }
                    }

                    self.quick_trim.open_for(mkv_path, dur_secs, had_audio);
                    self.last_summary = Some(summary);
                    self.status_error = None;
                    if let Some(c) = ctx {
                        self.set_settings_open(c, true);
                    }
                }
                Err(e) => {
                    error!("Failed to finalize recording: {e:#}");
                    self.status_error = Some(format!("Finalize failed: {e}"));
                    if let Some(c) = ctx {
                        self.set_settings_open(c, true);
                    }
                }
            }
        }
        self.set_capture_exclusion(false);
        self.tray_hotkeys.set_status(TrayStatus::Idle);
        if let Some(ctx) = ctx {
            self.set_main_window_visible(ctx, true);
        }
    }

    fn toggle_pause(&mut self) {
        if let Some(active) = &self.recording {
            active.toggle_pause();
            let status = if active.is_paused() {
                TrayStatus::Paused
            } else {
                TrayStatus::Recording
            };
            self.tray_hotkeys.set_status(status);
        }
    }

    fn open_region_selector(&mut self, ctx: &egui::Context) {
        if self.recording.is_some() || self.countdown.is_active() || self.region_overlay.open {
            return;
        }
        if let Some(mon) = self.monitors.get(self.selected_monitor).cloned() {
            self.region_overlay.open_for_monitor(&mon, ctx.clone());
        }
    }

    fn set_main_window_visible(&mut self, ctx: &egui::Context, visible: bool) {
        let visible = visible || !self.tray_hotkeys.has_tray();
        self.window_visible.store(visible, Ordering::Release);
        if let Some(hwnd) = self.main_hwnd {
            set_dock_visibility(hwnd, visible);
        } else {
            ctx.send_viewport_cmd(egui::ViewportCommand::Visible(visible));
        }
        ctx.request_repaint();
    }

    fn handle_dock_action(&mut self, ctx: &egui::Context, action: DockAction) {
        match action {
            DockAction::None => {}
            DockAction::StartOrStop => {
                if self.recording.is_some() || self.countdown.is_active() {
                    self.stop_recording(Some(ctx));
                } else {
                    self.request_start_recording(ctx);
                }
            }
            DockAction::TogglePause => self.toggle_pause(),
            DockAction::SelectRegion => self.open_region_selector(ctx),
            DockAction::CycleCaptureMode => {
                if self.mode == CaptureModeUi::Window {
                    self.mode = CaptureModeUi::FullMonitor;
                } else {
                    self.refresh_windows();
                    self.mode = CaptureModeUi::Window;
                    self.set_settings_open(ctx, true);
                }
            }
            DockAction::ToggleMic => {
                if self.recording.is_some() {
                    self.config.mic_muted = !self.config.mic_muted;
                } else if !self.config.capture_mic {
                    self.config.capture_mic = true;
                    self.config.mic_muted = false;
                } else {
                    self.config.mic_muted = !self.config.mic_muted;
                }
            }
            DockAction::ToggleSystemAudio => {
                if self.recording.is_some() {
                    self.config.system_muted = !self.config.system_muted;
                } else if !self.config.capture_system_audio {
                    self.config.capture_system_audio = true;
                    self.config.system_muted = false;
                } else {
                    self.config.system_muted = !self.config.system_muted;
                }
            }
            DockAction::ToggleSettings => {
                let next = !self.settings_open;
                self.set_settings_open(ctx, next);
            }
            DockAction::Move => {
                self.protect_dock_motion();
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            DockAction::SnapRight => self.snap_dock_right(ctx),
            DockAction::MinimizeToTray => {
                self.set_settings_open(ctx, false);
                self.set_main_window_visible(ctx, false);
            }
        }
    }

    fn process_shell_commands(&mut self, ctx: &egui::Context) {
        for cmd in self.tray_hotkeys.poll_commands() {
            match cmd {
                ShellCommand::ToggleStartStop => {
                    if self.recording.is_some() || self.countdown.is_active() {
                        self.stop_recording(Some(ctx));
                    } else {
                        self.request_start_recording(ctx);
                    }
                }
                ShellCommand::TogglePause => {
                    self.toggle_pause();
                    // The shell bridge wakes hidden windows to process commands.
                    self.set_main_window_visible(ctx, self.window_visible.load(Ordering::Acquire));
                }
                ShellCommand::SelectRegion => self.open_region_selector(ctx),
                ShellCommand::ToggleWindowVisibility => {
                    let next = !self.window_visible.load(Ordering::Acquire);
                    self.set_main_window_visible(ctx, next);
                }
                ShellCommand::Quit => {
                    self.region_overlay.cancel();
                    self.stop_recording(None);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
            }
        }
    }

    fn show_settings_drawer(&mut self, ui: &mut egui::Ui, ctx: &egui::Context) {
        let is_busy = self.recording.is_some() || self.countdown.is_active();

        ui.horizontal(|ui| {
            // The source icon includes a white margin outside its rounded corners.
            ui.add(
                egui::Image::new((self.logo.id(), egui::Vec2::splat(30.0)))
                    .uv(egui::Rect::from_min_max(
                        egui::pos2(0.11, 0.11),
                        egui::pos2(0.89, 0.89),
                    ))
                    .corner_radius(9.0_f32),
            );
            ui.label(
                egui::RichText::new("Capstan")
                    .size(20.0)
                    .strong()
                    .color(TEXT_PRIMARY),
            );
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui
                    .button(egui::RichText::new("Quit").color(ACCENT_RED))
                    .clicked()
                {
                    self.region_overlay.cancel();
                    self.stop_recording(None);
                    ctx.send_viewport_cmd(egui::ViewportCommand::Close);
                }
                if ui
                    .add_enabled(!is_busy, egui::Button::new("Refresh"))
                    .clicked()
                {
                    self.refresh_sources();
                }
            });
        });
        egui::ScrollArea::vertical()
            .id_salt(self.quick_trim.open && !is_busy)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                // Encoder status subtitle
                if self.probe_rx.is_some() {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(
                            egui::RichText::new("Detecting hardware encoders...")
                                .small()
                                .color(TEXT_MUTED),
                        );
                    });
                } else if let Some(probe) = &self.engine.probe {
                    let selected = probe
                        .select_encoder(self.config.codec, self.config.encoder_preference)
                        .map(|e| e.display_label())
                        .unwrap_or_else(|| "None".into());
                    ui.label(egui::RichText::new(selected).small().color(ACCENT_CYAN));
                } else {
                    section_card(ui, |ui| {
                        ui.label(
                            egui::RichText::new("FFmpeg required to record")
                                .strong()
                                .color(ACCENT_RED),
                        );
                        ui.label(
                            egui::RichText::new(
                                "Install via winget or place ffmpeg.exe next to capstan.exe:",
                            )
                            .small()
                            .color(TEXT_MUTED),
                        );
                        ui.horizontal_wrapped(|ui| {
                            if ui.small_button("Copy winget command").clicked() {
                                ctx.copy_text("winget install Gyan.FFmpeg".to_string());
                                self.postprocess_status =
                                    Some("Copied: winget install Gyan.FFmpeg".into());
                            }
                            ui.hyperlink_to(
                                "Download FFmpeg",
                                "https://www.gyan.dev/ffmpeg/builds/",
                            );
                            if ui.small_button("Re-check").clicked() {
                                self.probe_rx = Some(spawn_async_probe());
                            }
                        });
                    });
                }

                ui.add_space(6.0);

                // Live recording telemetry banner if active
                if let Some(active) = &self.recording {
                    let secs = active.elapsed_active().as_secs();
                    let state = if active.is_paused() {
                        "PAUSED"
                    } else {
                        "RECORDING"
                    };
                    let accent = if active.is_paused() {
                        ACCENT_AMBER
                    } else {
                        ACCENT_RED
                    };
                    section_card(ui, |ui| {
                        ui.horizontal_wrapped(|ui| {
                            pill_badge(ui, state, accent);
                            ui.label(
                                egui::RichText::new(format!("{:02}:{:02}", secs / 60, secs % 60))
                                    .monospace()
                                    .strong()
                                    .color(TEXT_PRIMARY),
                            );
                            ui.label(
                                egui::RichText::new(format!(
                                    "{}x{} @ {}fps • {} audio",
                                    active.width,
                                    active.height,
                                    active.fps,
                                    active.audio_track_count
                                ))
                                .small()
                                .color(TEXT_MUTED),
                            );
                        });
                        if self.dock_outside_region() {
                            ui.label(egui::RichText::new("Dock outside the recorded region").small().color(ACCENT_GREEN));
                        } else if !self.config.exclude_dock_from_capture {
                            ui.label(egui::RichText::new("Dock exclusion is off").small().color(ACCENT_AMBER));
                        } else if self.excluded_from_capture {
                            ui.label(
                                egui::RichText::new("Dock excluded from capture")
                                    .small()
                                    .color(ACCENT_GREEN),
                            );
                        } else {
                            ui.label(
                                egui::RichText::new(
                                    "Windows couldn't exclude the dock from capture",
                                )
                                .small()
                                .color(ACCENT_AMBER),
                            );
                        }
                        ui.label(
                            egui::RichText::new(format!(
                                "Captured: {} frames  •  Dropped: {}",
                                active.stats.captured(),
                                active.stats.dropped()
                            ))
                            .small()
                            .color(TEXT_MUTED),
                        );
                    });
                    ui.add_space(6.0);
                }

                // Quick Trim & Export card (shown right at top after stopping a recording!)
                if !is_busy && self.quick_trim.open {
                    let ffmpeg_path = self.engine.probe.as_ref().map(|p| p.ffmpeg_path.as_path());
                    if let Some(job) =
                        self.quick_trim
                            .show(ui, ffmpeg_path, self.postprocess_busy.is_some())
                    {
                        self.postprocess.submit(job);
                    }
                    ui.add_space(6.0);
                }

                if let Some(busy_label) = &self.postprocess_busy {
                    ui.horizontal(|ui| {
                        ui.spinner();
                        ui.label(egui::RichText::new(busy_label).small().color(ACCENT_CYAN));
                    });
                    ui.add_space(4.0);
                } else if let Some(msg) = &self.postprocess_status {
                    ui.label(egui::RichText::new(msg).small().color(ACCENT_GREEN));
                    ui.add_space(4.0);
                }

                if let Some(err) = &self.status_error {
                    ui.label(egui::RichText::new(err).small().color(ACCENT_RED));
                    ui.add_space(4.0);
                }

                // CARD 1: Capture Source & Framing
                section_card(ui, |ui| {
                    section_title(ui, "Capture source");
                    ui.add_enabled_ui(!is_busy, |ui| {
                        ui.horizontal(|ui| {
                            ui.selectable_value(
                                &mut self.mode,
                                CaptureModeUi::FullMonitor,
                                "Monitor",
                            );
                            ui.selectable_value(
                                &mut self.mode,
                                CaptureModeUi::CroppedRegion,
                                "Region",
                            );
                            if ui
                                .selectable_value(&mut self.mode, CaptureModeUi::Window, "Window")
                                .clicked()
                            {
                                self.refresh_windows();
                            }
                        });

                        match self.mode {
                            CaptureModeUi::FullMonitor | CaptureModeUi::CroppedRegion => {
                                let current_label = self
                                    .monitors
                                    .get(self.selected_monitor)
                                    .map(|m| {
                                        format!(
                                            "{}{} ({}x{})",
                                            m.name,
                                            if m.is_primary { " [Primary]" } else { "" },
                                            m.width,
                                            m.height
                                        )
                                    })
                                    .unwrap_or_else(|| "No monitors".into());

                                egui::ComboBox::from_id_salt("display_select")
                                    .selected_text(current_label)
                                    .width(ui.available_width())
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for (i, m) in self.monitors.iter().enumerate() {
                                            let label = format!(
                                                "{}{} ({}x{})",
                                                m.name,
                                                if m.is_primary { " [Primary]" } else { "" },
                                                m.width,
                                                m.height
                                            );
                                            ui.selectable_value(
                                                &mut self.selected_monitor,
                                                i,
                                                label,
                                            );
                                        }
                                    });

                                if self.mode == CaptureModeUi::CroppedRegion {
                                    ui.horizontal_wrapped(|ui| {
                                        if ui.button("Select Area...").clicked() {
                                            self.open_region_selector(ctx);
                                        }
                                        ui.label(
                                            egui::RichText::new(format!(
                                                "{} × {} px @ ({}, {})",
                                                self.crop.width,
                                                self.crop.height,
                                                self.crop.x,
                                                self.crop.y
                                            ))
                                            .small()
                                            .color(ACCENT_CYAN),
                                        );
                                    });
                                }
                            }
                            CaptureModeUi::Window => {
                                let current_label = self
                                    .windows
                                    .get(self.selected_window)
                                    .map(|w| w.title.clone())
                                    .unwrap_or_else(|| "No windows".into());

                                egui::ComboBox::from_id_salt("window_select")
                                    .selected_text(current_label)
                                    .width(ui.available_width())
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        for (i, w) in self.windows.iter().enumerate() {
                                            ui.selectable_value(
                                                &mut self.selected_window,
                                                i,
                                                &w.title,
                                            );
                                        }
                                    });
                            }
                        }
                    });
                });

                ui.add_space(6.0);

                // Video and recording preferences
                section_card(ui, |ui| {
                    section_title(ui, "Video");
                    ui.add_enabled_ui(!is_busy, |ui| {
                        egui::Grid::new("video_options")
                            .num_columns(2)
                            .spacing([16.0, 6.0])
                            .show(ui, |ui| {
                                ui.label("Frame rate");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(&mut self.config.fps, 30, "30 fps");
                                    ui.selectable_value(&mut self.config.fps, 60, "60 fps");
                                });
                                ui.end_row();
                                ui.label("Codec");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.config.codec,
                                        VideoCodec::H264,
                                        "H.264",
                                    );
                                    ui.selectable_value(
                                        &mut self.config.codec,
                                        VideoCodec::Hevc,
                                        "HEVC",
                                    );
                                });
                                ui.end_row();
                                ui.label("Encoder");
                                ui.horizontal(|ui| {
                                    ui.selectable_value(
                                        &mut self.config.encoder_preference,
                                        EncoderPreference::Auto,
                                        "Auto",
                                    );
                                    ui.selectable_value(
                                        &mut self.config.encoder_preference,
                                        EncoderPreference::Software,
                                        "Software",
                                    );
                                });
                                ui.end_row();
                            });

                        ui.horizontal_wrapped(|ui| {
                            ui.checkbox(&mut self.config.capture_cursor, "Cursor");
                            ui.checkbox(&mut self.config.cursor_halo, "Halo");
                            ui.checkbox(&mut self.config.click_ripples, "Click ripples");
                        });
                    });
                });

                section_card(ui, |ui| {
                    section_title(ui, "Recording");
                    ui.add_enabled_ui(!is_busy, |ui| {
                        let mut keep_visible = !self.config.hide_dock_on_record;
                        if ui
                            .checkbox(&mut keep_visible, "Keep dock visible while recording")
                            .changed()
                        {
                            self.config.hide_dock_on_record = !keep_visible;
                        }
                        ui.checkbox(&mut self.config.exclude_dock_from_capture, "Exclude dock from video");
                        if !self.config.exclude_dock_from_capture {
                            ui.label(egui::RichText::new("The dock can appear in the video if it overlaps the captured area.").small().color(ACCENT_AMBER));
                        }
                        ui.checkbox(&mut self.config.countdown_enabled, "3-second countdown");
                        ui.checkbox(&mut self.config.auto_remux_mp4, "Also save an MP4 copy");
                        ui.horizontal_wrapped(|ui| {
                            ui.label("Auto-stop");
                            for (mins, label) in
                                [(0u32, "Off"), (15, "15m"), (30, "30m"), (60, "60m")]
                            {
                                ui.selectable_value(
                                    &mut self.config.max_recording_minutes,
                                    mins,
                                    label,
                                );
                            }
                            ui.add(
                                egui::DragValue::new(&mut self.config.max_recording_minutes)
                                    .range(0..=480)
                                    .speed(1)
                                    .suffix("m"),
                            );
                        });
                        ui.horizontal(|ui| {
                            ui.label("Save to:");
                            let resp = ui.add(
                                egui::TextEdit::singleline(&mut self.output_dir_edit)
                                    .desired_width(ui.available_width() - 56.0),
                            );
                            if resp.lost_focus() && !self.output_dir_edit.trim().is_empty() {
                                self.config.output_dir =
                                    std::path::PathBuf::from(self.output_dir_edit.trim());
                                let _ = self.config.save();
                            }
                            if ui.small_button("Open").clicked() {
                                let _ = std::fs::create_dir_all(&self.config.output_dir);
                                let _ = std::process::Command::new("explorer")
                                    .arg(&self.config.output_dir)
                                    .spawn();
                            }
                        });
                    });
                });

                ui.add_space(6.0);

                // CARD 3: Audio Routing
                section_card(ui, |ui| {
                    section_title(ui, "Audio");

                    // System Audio
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!is_busy, |ui| {
                            ui.checkbox(&mut self.config.capture_system_audio, "System");
                        });
                        if self.config.capture_system_audio {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                let selected_name = audio_device_label(
                                    &self.output_audio_devices,
                                    self.config.system_device_id.as_deref(),
                                );
                                egui::ComboBox::from_id_salt("sys_audio_dev")
                                    .selected_text(selected_name)
                                    .width(ui.available_width())
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.config.system_device_id,
                                            None,
                                            "System Default",
                                        );
                                        for dev in &self.output_audio_devices {
                                            ui.selectable_value(
                                                &mut self.config.system_device_id,
                                                Some(dev.id.clone()),
                                                &dev.name,
                                            );
                                        }
                                    });
                            });
                        }
                    });
                    if self.recording.as_ref().is_some_and(|r| !r.system_enabled)
                        && self.config.capture_system_audio
                    {
                        ui.colored_label(
                            ACCENT_AMBER,
                            "System audio unavailable for this recording",
                        );
                    } else if self.config.capture_system_audio {
                        ui.horizontal_wrapped(|ui| {
                            let lbl = if self.config.system_muted {
                                "Unmute"
                            } else {
                                "Mute"
                            };
                            if ui.small_button(lbl).clicked() {
                                self.config.system_muted = !self.config.system_muted;
                            }
                            ui.add(
                                egui::Slider::new(&mut self.config.system_volume, 0.0..=2.0)
                                    .fixed_decimals(2),
                            );
                            let peak = self
                                .recording
                                .as_ref()
                                .map(|r| r.audio_controls.system.peak_level())
                                .unwrap_or(0.0);
                            draw_vu_bar(ui, peak);
                        });
                    }

                    // Microphone
                    ui.horizontal(|ui| {
                        ui.add_enabled_ui(!is_busy, |ui| {
                            ui.checkbox(&mut self.config.capture_mic, "Mic");
                        });
                        if self.config.capture_mic {
                            ui.add_enabled_ui(!is_busy, |ui| {
                                let selected_name = audio_device_label(
                                    &self.input_audio_devices,
                                    self.config.mic_device_id.as_deref(),
                                );
                                egui::ComboBox::from_id_salt("mic_audio_dev")
                                    .selected_text(selected_name)
                                    .width(ui.available_width())
                                    .truncate()
                                    .show_ui(ui, |ui| {
                                        ui.selectable_value(
                                            &mut self.config.mic_device_id,
                                            None,
                                            "System Default",
                                        );
                                        for dev in &self.input_audio_devices {
                                            ui.selectable_value(
                                                &mut self.config.mic_device_id,
                                                Some(dev.id.clone()),
                                                &dev.name,
                                            );
                                        }
                                    });
                            });
                        }
                    });
                    if self.recording.as_ref().is_some_and(|r| !r.mic_enabled)
                        && self.config.capture_mic
                    {
                        ui.colored_label(ACCENT_AMBER, "Microphone unavailable for this recording");
                    } else if self.config.capture_mic {
                        ui.horizontal_wrapped(|ui| {
                            let lbl = if self.config.mic_muted {
                                "Unmute"
                            } else {
                                "Mute"
                            };
                            if ui.small_button(lbl).clicked() {
                                self.config.mic_muted = !self.config.mic_muted;
                            }
                            ui.add(
                                egui::Slider::new(&mut self.config.mic_volume, 0.0..=2.0)
                                    .fixed_decimals(2),
                            );
                            let peak = self
                                .recording
                                .as_ref()
                                .map(|r| r.audio_controls.mic.peak_level())
                                .unwrap_or(0.0);
                            draw_vu_bar(ui, peak);
                        });
                    }

                    ui.add_enabled_ui(!is_busy, |ui| {
                        ui.checkbox(
                            &mut self.config.multi_track_audio,
                            "Save separate audio tracks alongside the mix",
                        );
                    });
                });

                ui.add_space(6.0);

                // CARD 4: Global Hotkeys (collapsible)
                section_card(ui, |ui| {
                    egui::CollapsingHeader::new(
                        egui::RichText::new("Global shortcuts")
                            .strong()
                            .color(ACCENT_CYAN),
                    )
                    .default_open(false)
                    .show(ui, |ui| {
                        ui.spacing_mut().text_edit_width = (ui.available_width() - 110.0).max(80.0);
                        ui.horizontal(|ui| {
                            ui.label("Start / Stop");
                            ui.text_edit_singleline(&mut self.config.hotkey_start_stop);
                        });
                        ui.horizontal(|ui| {
                            ui.label("Pause / Resume");
                            ui.text_edit_singleline(&mut self.config.hotkey_pause);
                        });
                        ui.horizontal(|ui| {
                            ui.label("Select region");
                            ui.text_edit_singleline(&mut self.config.hotkey_region);
                        });
                        if ui.button("Apply Hotkeys").clicked() {
                            match self.tray_hotkeys.register_hotkeys(
                                &self.config.hotkey_start_stop,
                                &self.config.hotkey_pause,
                                &self.config.hotkey_region,
                            ) {
                                Ok(()) => {
                                    self.hotkey_status = Some("Hotkeys saved".into());
                                    let _ = self.config.save();
                                }
                                Err(e) => {
                                    self.hotkey_status = Some(format!("Hotkey error: {e}"));
                                }
                            }
                        }
                        if let Some(msg) = &self.hotkey_status {
                            ui.label(egui::RichText::new(msg).small().color(ACCENT_CYAN));
                        }
                    });
                });

                // Last recording summary & reopen Quick Trim button
                if let Some(summary) = &self.last_summary {
                    ui.add_space(6.0);
                    let mb = summary.file_size_bytes as f64 / (1024.0 * 1024.0);
                    ui.horizontal_wrapped(|ui| {
                        if let Some(name) = summary.output_path.file_name().and_then(|s| s.to_str())
                        {
                            ui.label(
                                egui::RichText::new(format!(
                                    "Saved: {name} ({mb:.2} MB, {:.1}s)",
                                    summary.active_duration.as_secs_f64()
                                ))
                                .small()
                                .color(TEXT_MUTED),
                            );
                        }
                        if !self.quick_trim.open && ui.small_button("Trim / Export").clicked() {
                            self.quick_trim.open_for(
                                summary.output_path.clone(),
                                summary.active_duration.as_secs_f64(),
                                self.quick_trim.has_audio,
                            );
                        }
                    });
                }
            });
    }
}

impl eframe::App for CapstanApp {
    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        layout::remember_size(
            &mut self.config,
            self.settings_open,
            ctx.screen_rect().size(),
        );
        self.frame_count += 1;
        if self.frame_count == 1 {
            info!(hwnd = ?self.main_hwnd, "Capstan UI first frame rendered");
            self.snap_dock_right(ctx);
        }

        // Poll background FFmpeg hardware-encoder probe completion.
        if let Some(rx) = &self.probe_rx {
            if let Ok(result) = rx.try_recv() {
                self.engine.apply_probe_result(result);
                self.probe_rx = None;
            }
        }

        let repaint_ms = if self.region_overlay.open {
            // The native picker wakes egui on completion. Only poll as a
            // fallback if its worker disconnects before it can notify us.
            500
        } else if self.recording.is_some()
            || self.countdown.is_active()
            || self.probe_rx.is_some()
        {
            50
        } else {
            150
        };
        ctx.request_repaint_after(Duration::from_millis(repaint_ms));

        // Restore the ordinary desktop presentation after a drag or drawer
        // change finishes outside the crop. Never drop protection mid-drag.
        if self.recording.is_some()
            && self.mode == CaptureModeUi::CroppedRegion
            && !ctx.input(|i| i.pointer.any_down())
        {
            let exclude = !self.dock_outside_region();
            self.set_capture_exclusion(exclude);
        }
        self.process_shell_commands(ctx);

        // Enforce auto-stop failsafe if triggered by the watchdog thread.
        if self.auto_stop_triggered.swap(false, Ordering::AcqRel) && self.recording.is_some() {
            let mins = self.config.max_recording_minutes;
            info!(
                max_minutes = mins,
                "Auto-stop failsafe reached; stopping recording"
            );
            self.stop_recording(Some(ctx));
            self.postprocess_status = Some(format!("Auto-stopped at {mins} min failsafe limit"));
        }

        for ev in self.postprocess.poll_events() {
            match ev {
                PostProcessEvent::Started(label) => {
                    self.postprocess_busy = Some(label);
                }
                PostProcessEvent::Completed {
                    label,
                    output_path,
                    size_bytes,
                } => {
                    self.postprocess_busy = None;
                    let mb = size_bytes as f64 / (1024.0 * 1024.0);
                    self.postprocess_status = Some(format!(
                        "{label} done -> {} ({mb:.2} MB)",
                        output_path
                            .file_name()
                            .and_then(|s| s.to_str())
                            .unwrap_or("saved")
                    ));
                }
                PostProcessEvent::Failed { label, error } => {
                    self.postprocess_busy = None;
                    self.postprocess_status = Some(format!("{label} failed: {error}"));
                }
            }
        }

        // Poll native Win32 3-second countdown thread
        match self.countdown.poll() {
            CountdownTick::Finished => self.start_recording_now(ctx),
            CountdownTick::Cancelled => self.set_main_window_visible(ctx, true),
            CountdownTick::Idle | CountdownTick::Counting => {}
        }

        // Poll native Win32 region-selection overlay thread
        match self.region_overlay.poll() {
            RegionOverlayResult::Confirmed(crop) => {
                self.set_main_window_visible(ctx, true);
                self.crop = crop;
                self.config.default_crop = crop;
                self.mode = CaptureModeUi::CroppedRegion;
                let _ = self.config.save();
            }
            RegionOverlayResult::Cancelled => self.set_main_window_visible(ctx, true),
            RegionOverlayResult::None => {}
        }

        // Sync live audio gain/mute atomics
        if let Some(active) = &self.recording {
            active
                .audio_controls
                .system
                .set_volume(self.config.system_volume);
            active
                .audio_controls
                .system
                .set_muted(self.config.system_muted);
            active.audio_controls.mic.set_volume(self.config.mic_volume);
            active.audio_controls.mic.set_muted(self.config.mic_muted);
        }

        // Outer hairline border frame around the entire borderless window
        let outer_frame = egui::Frame::NONE
            .fill(BG_PANEL)
            .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE));

        let mut resize = None;
        let mut dock_action = DockAction::None;
        let dock_width = if self.settings_open {
            layout::window_size(&self.config, false).x
        } else {
            ctx.screen_rect().width()
        };
        egui::SidePanel::right("capstan_vertical_dock")
            .resizable(false)
            .exact_width(dock_width)
            .frame(
                egui::Frame::NONE
                    .fill(crate::ui::theme::BG_DOCK)
                    .stroke(egui::Stroke::new(1.0_f32, BORDER_SUBTLE)),
            )
            .show(ctx, |ui| {
                dock_action = show_vertical_dock(
                    ui,
                    self.recording.as_ref(),
                    self.countdown.is_active(),
                    self.engine.probe.is_some(),
                    self.mode == CaptureModeUi::CroppedRegion,
                    self.mode == CaptureModeUi::Window,
                    self.settings_open,
                    &self.config,
                );
                if !self.settings_open {
                    resize = layout::resize_grip(ui, false);
                }
            });

        // When expanded, render the full Settings / Audio / Quick-Trim drawer on the left
        if self.settings_open {
            egui::CentralPanel::default()
                .frame(outer_frame.inner_margin(egui::Margin {
                    left: 10,
                    right: 10,
                    top: 10,
                    bottom: 16,
                }))
                .show(ctx, |ui| {
                    self.show_settings_drawer(ui, ctx);
                    resize = layout::resize_grip(ui, true);
                });
        } else {
            // Keep central panel minimal/zero-width when collapsed to pure vertical micro-dock
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE.fill(crate::ui::theme::BG_DOCK))
                .show(ctx, |_ui| {});
        }

        if let (Some(size), Some(hwnd)) = (resize, self.main_hwnd) {
            self.protect_dock_motion();
            if let Err(e) = layout::apply_resize(hwnd, size, ctx.pixels_per_point()) {
                warn!("Dock resize failed: {e}");
            }
        }
        if dock_action != DockAction::None {
            self.handle_dock_action(ctx, dock_action);
        }
    }

    fn on_exit(&mut self) {
        self.region_overlay.cancel();
        self.stop_recording(None);
        let _ = self.config.save();
    }
}

// The shell bridge can show the HWND outside winit, so its cached
// visibility and window level may already be stale.
fn set_dock_visibility(raw: isize, visible: bool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SetWindowPos, ShowWindow, HWND_TOPMOST, SWP_NOACTIVATE,
        SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, SW_HIDE, SW_SHOWNOACTIVATE,
    };
    let hwnd = HWND(raw as *mut _);
    unsafe {
        if visible {
            if IsIconic(hwnd).as_bool() || !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
            // Keep keyboard focus in the recorded app.
            if let Err(e) = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
            ) {
                warn!("Could not restore Capstan dock: {e}");
            }
        } else if IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_HIDE);
        }
    }
}

fn capture_windows(engine: &RecorderEngine, own: Option<isize>) -> Vec<WindowInfo> {
    let mut windows = engine.list_windows().unwrap_or_default();
    windows.retain(|w| Some(w.hwnd) != own);
    windows
}

fn section_title(ui: &mut egui::Ui, title: &str) {
    ui.label(
        egui::RichText::new(title)
            .size(14.0)
            .strong()
            .color(ACCENT_CYAN),
    );
}

fn section_card(ui: &mut egui::Ui, add_contents: impl FnOnce(&mut egui::Ui)) {
    egui::Frame::NONE
        .fill(BG_CARD)
        .stroke(egui::Stroke::new(1.0_f32, DIVIDER))
        .corner_radius(14.0_f32)
        .inner_margin(egui::Margin::same(12))
        .show(ui, |ui| {
            ui.set_min_width(ui.available_width());
            add_contents(ui);
        });
}

fn pill_badge(ui: &mut egui::Ui, text: &str, color: egui::Color32) {
    egui::Frame::NONE
        .fill(color.linear_multiply(0.22))
        .stroke(egui::Stroke::new(1.0_f32, color.linear_multiply(0.7)))
        .corner_radius(12.0_f32)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(egui::RichText::new(text).size(10.0).strong().color(color));
        });
}

fn spawn_async_probe() -> Receiver<Result<ProbeReport>> {
    let (tx, rx) = crossbeam_channel::bounded(1);
    let _ = thread::Builder::new()
        .name("capstan-encoder-probe".into())
        .spawn(move || {
            let _ = tx.send(probe_encoders());
        });
    rx
}

// A minimized window can stop receiving eframe updates. Check the native
// state from the existing recording watchdog, even with auto-stop disabled.
fn repair_dock_if_needed(raw: isize, visible: &AtomicBool) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowLongW, IsIconic, IsWindowVisible, GWL_EXSTYLE, WS_EX_TOPMOST,
    };
    let hwnd = HWND(raw as *mut _);
    let lost = unsafe {
        IsIconic(hwnd).as_bool()
            || !IsWindowVisible(hwnd).as_bool()
            || GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0
    };
    if lost && visible.load(Ordering::Acquire) {
        set_dock_visibility(raw, true);
    }
}

fn spawn_recording_watchdog(
    clock: Arc<crate::clock::RecordingClock>,
    limit: Option<Duration>,
    triggered: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    main_hwnd: Option<isize>,
    visible: Arc<AtomicBool>,
    egui_ctx: egui::Context,
) {
    let _ = thread::Builder::new()
        .name("capstan-recording-watchdog".into())
        .spawn(move || {
            while !cancel.load(Ordering::Acquire) {
                if limit.is_some_and(|limit| clock.elapsed_active() >= limit) {
                    triggered.store(true, Ordering::Release);
                    if let Some(h) = main_hwnd {
                        set_dock_visibility(h, true);
                    }
                    egui_ctx.request_repaint();
                    break;
                }
                if let Some(h) = main_hwnd {
                    repair_dock_if_needed(h, &visible);
                }
                thread::sleep(Duration::from_millis(350));
            }
        });
}

fn audio_device_label(devices: &[AudioDeviceInfo], selected_id: Option<&str>) -> String {
    let Some(id) = selected_id else {
        return "System Default".to_string();
    };
    devices
        .iter()
        .find(|d| d.id == id)
        .map(|d| d.name.clone())
        .unwrap_or_else(|| "System Default".to_string())
}

fn draw_vu_bar(ui: &mut egui::Ui, level: f32) {
    let desired = egui::vec2(78.0, 8.0);
    let (rect, _) = ui.allocate_exact_size(desired, egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 3.0_f32, egui::Color32::from_rgb(16, 20, 34));
    let clamped = level.clamp(0.0, 1.0);
    if clamped > 0.005 {
        let fill_rect =
            egui::Rect::from_min_size(rect.min, egui::vec2(rect.width() * clamped, rect.height()));
        let color = if clamped > 0.85 {
            ACCENT_RED
        } else if clamped > 0.6 {
            ACCENT_AMBER
        } else {
            ACCENT_GREEN
        };
        painter.rect_filled(fill_rect, 3.0_f32, color);
    }
}

#[cfg(test)]
mod tests {
    use super::{layout, repair_dock_if_needed, set_dock_visibility, AtomicBool};
    use eframe::egui::vec2;
    use windows::core::w;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, GetWindowLongW, IsIconic, IsWindowVisible, SetWindowPos,
        ShowWindow, GWL_EXSTYLE, HWND_NOTOPMOST, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
        SW_SHOWMINNOACTIVE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    };

    #[test]
    fn dock_resizes_below_windows_tracking_width_and_recovers_unless_hidden() {
        unsafe {
            let hwnd = CreateWindowExW(
                // Match the topmost style Capstan requests at window creation.
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_TOPMOST,
                w!("STATIC"),
                w!("Dock visibility test"),
                WS_POPUP,
                150,
                30,
                2,
                2,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let raw = hwnd.0 as isize;
            let check_visible = || {
                assert!(IsWindowVisible(hwnd).as_bool());
                assert!(!IsIconic(hwnd).as_bool());
                assert_ne!(
                    GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                    0
                );
            };
            set_dock_visibility(raw, true);
            check_visible();
            set_dock_visibility(raw, false);
            repair_dock_if_needed(raw, &AtomicBool::new(false));
            assert!(!IsWindowVisible(hwnd).as_bool());
            repair_dock_if_needed(raw, &AtomicBool::new(true));
            check_visible();
            SetWindowPos(
                hwnd,
                Some(HWND_NOTOPMOST),
                0,
                0,
                0,
                0,
                SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE,
            )
            .unwrap();
            assert_eq!(
                GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0,
                0
            );
            // Windows can defer a z-order change during initial display. Exercise
            // the same periodic repair as an active recording, with a deadline.
            for _ in 0..3 {
                repair_dock_if_needed(raw, &AtomicBool::new(true));
                if GetWindowLongW(hwnd, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 != 0 {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(350));
            }
            check_visible();
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            assert!(IsIconic(hwnd).as_bool());
            repair_dock_if_needed(raw, &AtomicBool::new(true));
            check_visible();
            let anchor = layout::physical_window_rect(raw).unwrap().right_top();
            for size in [
                vec2(136.0, 414.0),
                layout::DOCK_MIN,
                layout::DOCK_MAX,
                vec2(52.0, 368.0),
            ] {
                layout::apply_resize(raw, size, 1.0).unwrap();
                let bounds = layout::physical_window_rect(raw).unwrap();
                assert_eq!(bounds.size(), size);
                assert_eq!(bounds.right_top(), anchor);
                check_visible();
            }
            DestroyWindow(hwnd).unwrap();
        }
    }
}
