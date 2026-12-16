use eframe::egui::{self, pos2, vec2, Color32, Rect, Vec2};

use crate::app::ActiveRecording;
use crate::config::AppConfig;
use crate::ui::theme::{
    dock_icon_button, paint_drag_grip, DockIcon, ACCENT_AMBER, ACCENT_GREEN, ACCENT_RED, DIVIDER,
    TEXT_MUTED,
};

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
    let bounds = ui.max_rect();
    let grip = paint_drag_grip(ui);
    if grip.drag_started() {
        ctx.send_viewport_cmd(egui::ViewportCommand::StartDrag);
    }
    if grip.double_clicked() {
        action = DockAction::SnapRight;
    }

    let running = recording.is_some();
    let paused = recording.is_some_and(ActiveRecording::is_paused);
    let busy = running || countdown_active;
    let can_select = !busy;
    let has_system = recording.map_or(config.capture_system_audio, |r| r.system_enabled);
    let has_mic = recording.map_or(config.capture_mic, |r| r.mic_enabled);
    let system_on = has_system && !config.system_muted;
    let mic_on = has_mic && !config.mic_muted;

    let record_tip = if countdown_active {
        "Cancel countdown"
    } else if running {
        "Stop recording"
    } else if encoder_ready {
        "Record"
    } else {
        "Check encoder in Settings"
    };

    // The same nine hit targets, timer and meter slots are used in every state.
    let buttons = [
        (
            if busy {
                DockIcon::Stop
            } else {
                DockIcon::Record
            },
            busy || encoder_ready,
            false,
            record_tip,
            DockAction::StartOrStop,
        ),
        (
            if paused {
                DockIcon::Resume
            } else {
                DockIcon::Pause
            },
            running,
            paused,
            if paused { "Resume" } else { "Pause" },
            DockAction::TogglePause,
        ),
        (
            DockIcon::Region,
            can_select,
            is_region_mode,
            "Select region",
            DockAction::SelectRegion,
        ),
        (
            if is_window_mode {
                DockIcon::Window
            } else {
                DockIcon::Monitor
            },
            can_select,
            !is_region_mode,
            if is_window_mode {
                "Use monitor"
            } else {
                "Pick window"
            },
            DockAction::CycleCaptureMode,
        ),
        (
            if system_on {
                DockIcon::SpeakerOn
            } else {
                DockIcon::SpeakerOff
            },
            !running || has_system,
            system_on,
            if system_on {
                "Mute system"
            } else {
                "System audio"
            },
            DockAction::ToggleSystemAudio,
        ),
        (
            if mic_on {
                DockIcon::MicOn
            } else {
                DockIcon::MicOff
            },
            !running || has_mic,
            mic_on,
            if mic_on { "Mute mic" } else { "Microphone" },
            DockAction::ToggleMic,
        ),
        (
            DockIcon::Gear,
            true,
            settings_open,
            "Settings",
            DockAction::ToggleSettings,
        ),
        (
            DockIcon::DockRight,
            true,
            false,
            "Snap right",
            DockAction::SnapRight,
        ),
        (
            DockIcon::Minimize,
            true,
            false,
            "Hide in tray",
            DockAction::MinimizeToTray,
        ),
    ];

    const TIMER: f32 = 15.0;
    const GAP: f32 = 9.0;
    const FOOTER: f32 = 14.0;
    let mut y = grip.rect.bottom();
    let height =
        ((bounds.bottom() - y - TIMER - 3.0 * GAP - FOOTER) / buttons.len() as f32).max(1.0);
    let x = bounds.center().x;
    for (i, (icon, enabled, active, tip, command)) in buttons.into_iter().enumerate() {
        let row = Rect::from_center_size(pos2(x, y + height * 0.5), vec2(bounds.width(), height));
        let response = dock_icon_button(ui, row, icon, enabled, active, tip);
        if response.clicked() {
            action = command;
        }
        y += height;
        if i == 0 {
            let secs = recording.map_or(0, |r| r.elapsed_active().as_secs());
            let color = if paused {
                ACCENT_AMBER
            } else if busy {
                ACCENT_RED
            } else {
                TEXT_MUTED
            };
            let time = format!("{:02}:{:02}", secs / 60, secs % 60);
            let font = egui::FontId::monospace(if time.len() > 5 { 10.0 } else { 11.0 });
            ui.painter().text(
                pos2(x, y + TIMER * 0.5),
                egui::Align2::CENTER_CENTER,
                time,
                font,
                color,
            );
            y += TIMER;
        }
        if let Some(r) = recording {
            let peak = match command {
                DockAction::ToggleSystemAudio if has_system => {
                    Some(r.audio_controls.system.peak_level())
                }
                DockAction::ToggleMic if has_mic => Some(r.audio_controls.mic.peak_level()),
                _ => None,
            };
            if let Some(peak) = peak {
                draw_micro_vu(ui, row, peak);
            }
        }
        if matches!(i, 1 | 3 | 5) {
            ui.painter().hline(
                x - 12.0..=x + 12.0,
                y + GAP * 0.5,
                egui::Stroke::new(1.0_f32, DIVIDER),
            );
            y += GAP;
        }
    }
    action
}

fn draw_micro_vu(ui: &egui::Ui, row: Rect, peak: f32) {
    let rect = Rect::from_center_size(row.center_bottom() - vec2(0.0, 1.5), Vec2::new(24.0, 2.0));
    let painter = ui.painter();
    painter.rect_filled(rect, 1.0, Color32::from_gray(72));
    let level = peak.clamp(0.0, 1.0);
    if level > 0.01 {
        let mut fill = rect;
        fill.set_width(level * rect.width());
        let color = if level > 0.85 {
            ACCENT_RED
        } else if level > 0.6 {
            ACCENT_AMBER
        } else {
            ACCENT_GREEN
        };
        painter.rect_filled(fill, 1.0, color);
    }
}
