use eframe::egui::{self, Color32, Pos2, Rect, Vec2};

use crate::app::ActiveRecording;
use crate::config::AppConfig;
use crate::ui::theme::{
    dock_icon_button, paint_drag_grip, paint_hairline_divider, DockIcon, ACCENT_AMBER,
    ACCENT_CYAN, ACCENT_GREEN, ACCENT_RED, BG_DOCK,
};

pub const DOCK_WIDTH: f32 = 56.0;
pub const DOCK_HEIGHT: f32 = 468.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DockAction {
    None,
    StartOrStop,
    TogglePause,
    SelectRegion,
    CycleCaptureMode,
    ToggleMic,
    ToggleSystemAudio,
    ToggleSettings,
    SnapRight,
    MinimizeToTray,
}

#[allow(clippy::too_many_arguments)]
pub fn show_vertical_dock(
    ui: &mut egui::Ui,
    ctx: &egui::Context,
    recording: Option<&ActiveRecording>,
    countdown_active: bool,
    encoder_ready: bool,
    is_region_mode: bool,
    is_window_mode: bool,
    settings_open: bool,
    config: &AppConfig,
) -> DockAction {
    let mut action = DockAction::None;
    let compact = !settings_open;

    let frame = egui::Frame::NONE
        .fill(BG_DOCK)
        .inner_margin(egui::Margin::symmetric(8, 8));

    frame.show(ui, |ui| {
        ui.set_min_width(DOCK_WIDTH - 16.0);
        ui.vertical_centered(|ui| {
            ui.spacing_mut().item_spacing.y = 4.0;

            // 1. Top twin-bar drag handle (drag to move, double-click to snap right)
            let grip = paint_drag_grip(ui, compact);
            if grip.drag_started() {
                ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
            }
            if grip.double_clicked() {
                action = DockAction::SnapRight;
            }

            paint_hairline_divider(ui);

            // 2. Record / Stop primary button
            let is_rec = recording.is_some();
            if is_rec {
                let tip = if compact { "Stop" } else { "Stop Recording (Ctrl+Shift+R)" };
                if dock_icon_button(ui, DockIcon::Stop, true, false, tip).clicked() {
                    action = DockAction::StartOrStop;
                }
            } else if countdown_active {
                let tip = if compact { "Cancel" } else { "Cancel Countdown" };
                if dock_icon_button(ui, DockIcon::Stop, true, true, tip).clicked() {
                    action = DockAction::StartOrStop;
                }
            } else {
                let tip = if !encoder_ready {
                    if compact { "Wait" } else { "Detecting hardware encoders..." }
                } else if compact {
                    "Rec"
                } else {
                    "Start Recording (Ctrl+Shift+R)"
                };
                if dock_icon_button(ui, DockIcon::Record, encoder_ready, false, tip).clicked() {
                    action = DockAction::StartOrStop;
                }
            }

            // Live elapsed timer badge right under Record/Stop while active
            if let Some(active) = recording {
                let secs = active.elapsed_active().as_secs();
                let color = if active.is_paused() {
                    ACCENT_AMBER
                } else {
                    ACCENT_RED
                };
                ui.label(
                    egui::RichText::new(format!("{:02}:{:02}", secs / 60, secs % 60))
                        .monospace()
                        .size(11.0)
                        .strong()
                        .color(color),
                );
            }

            // 3. Pause / Resume button
            let paused = recording.is_some_and(|r| r.is_paused());
            let pause_icon = if paused {
                DockIcon::Resume
            } else {
                DockIcon::Pause
            };
            let pause_tip = if paused {
                if compact { "Play" } else { "Resume Recording (Ctrl+Shift+P)" }
            } else if compact {
                "Pause"
            } else {
                "Pause Recording (Ctrl+Shift+P)"
            };
            if dock_icon_button(ui, pause_icon, is_rec, paused, pause_tip).clicked() {
                action = DockAction::TogglePause;
            }

            paint_hairline_divider(ui);

            // 4. Select Region (crop / resize capture area)
            let region_tip = if compact { "Area" } else { "Select Region (Ctrl+Shift+S)" };
            if dock_icon_button(
                ui,
                DockIcon::Region,
                !is_rec && !countdown_active,
                is_region_mode,
                region_tip,
            )
            .clicked()
            {
                action = DockAction::SelectRegion;
            }

            // 5. Switch between Full Monitor & Specific Window capture
            let source_icon = if is_window_mode {
                DockIcon::Window
            } else {
                DockIcon::Monitor
            };
            let source_tip = if is_window_mode {
                if compact { "Win" } else { "Window Capture Mode (click for Monitor)" }
            } else if compact {
                "Full"
            } else {
                "Full Monitor Mode (click to pick a Window)"
            };
            if dock_icon_button(
                ui,
                source_icon,
                !is_rec && !countdown_active,
                is_window_mode,
                source_tip,
            )
            .clicked()
            {
                action = DockAction::CycleCaptureMode;
            }

            paint_hairline_divider(ui);

            // 6. System Audio quick toggle + micro VU bar
            let sys_active = config.capture_system_audio && !config.system_muted;
            let sys_icon = if sys_active {
                DockIcon::SpeakerOn
            } else {
                DockIcon::SpeakerOff
            };
            let sys_tip = if compact {
                "Audio"
            } else if sys_active {
                "System Audio: ON (click to mute)"
            } else {
                "System Audio: OFF / Muted (click to enable)"
            };
            if dock_icon_button(ui, sys_icon, true, false, sys_tip).clicked() {
                action = DockAction::ToggleSystemAudio;
            }
            if let Some(active) = recording {
                draw_micro_vu(ui, active.audio_controls.system.peak_level());
            }

            // 7. Microphone quick toggle + micro VU bar
            let mic_active = config.capture_mic && !config.mic_muted;
            let mic_icon = if mic_active {
                DockIcon::MicOn
            } else {
                DockIcon::MicOff
            };
            let mic_tip = if compact {
                "Mic"
            } else if mic_active {
                "Microphone: ON (click to mute)"
            } else {
                "Microphone: OFF / Muted (click to enable)"
            };
            if dock_icon_button(ui, mic_icon, true, false, mic_tip).clicked() {
                action = DockAction::ToggleMic;
            }
            if let Some(active) = recording {
                draw_micro_vu(ui, active.audio_controls.mic.peak_level());
            }

            paint_hairline_divider(ui);

            // 8. Expand / Collapse full Settings & Quick Trim drawer
            let gear_tip = if compact {
                "Prefs"
            } else if settings_open {
                "Hide Settings & Export Panel"
            } else {
                "Open Settings, Audio & Quick Trim"
            };
            if dock_icon_button(ui, DockIcon::Gear, true, settings_open, gear_tip).clicked() {
                action = DockAction::ToggleSettings;
            }

            // 9. Snap back to right edge
            let snap_tip = if compact { "Snap" } else { "Snap Dock to Right Edge" };
            if dock_icon_button(ui, DockIcon::DockRight, true, false, snap_tip).clicked() {
                action = DockAction::SnapRight;
            }

            // 10. Minimize to System Tray (right-click tray icon -> Quit Capstan to exit)
            let tray_tip = if compact {
                "Tray"
            } else {
                "Minimize to System Tray (right-click tray icon to Quit)"
            };
            if dock_icon_button(ui, DockIcon::Close, true, false, tray_tip).clicked() {
                action = DockAction::MinimizeToTray;
            }
        });
    });

    action
}

fn draw_micro_vu(ui: &mut egui::Ui, peak: f32) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(34.0, 3.0), egui::Sense::hover());
    let painter = ui.painter();
    painter.rect_filled(rect, 1.5_f32, Color32::from_rgb(38, 44, 68));
    let clamped = peak.clamp(0.0, 1.0);
    if clamped > 0.01 {
        let fill = Rect::from_min_max(
            rect.min,
            Pos2::new(rect.left() + rect.width() * clamped, rect.bottom()),
        );
        let col = if clamped > 0.85 {
            ACCENT_RED
        } else if clamped > 0.6 {
            ACCENT_AMBER
        } else if clamped > 0.25 {
            ACCENT_GREEN
        } else {
            ACCENT_CYAN
        };
        painter.rect_filled(fill, 1.5_f32, col);
    }
}
