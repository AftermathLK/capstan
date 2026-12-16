use eframe::egui::{self, pos2, vec2, Pos2, Rect, Vec2, ViewportCommand};

use crate::capture::MonitorInfo;
use crate::config::AppConfig;
use crate::ui::theme::{ACCENT_CYAN, TEXT_MUTED};

pub const DOCK_MIN: Vec2 = vec2(44.0, 312.0);
pub const DOCK_MAX: Vec2 = vec2(80.0, 580.0);
const SETTINGS_MIN: Vec2 = vec2(410.0, 340.0);
const SETTINGS_MAX: Vec2 = vec2(960.0, 1200.0);

fn limits(open: bool) -> (Vec2, Vec2) {
    if open {
        (SETTINGS_MIN, SETTINGS_MAX)
    } else {
        (DOCK_MIN, DOCK_MAX)
    }
}

pub fn window_size(config: &AppConfig, open: bool) -> Vec2 {
    let (min, max) = limits(open);
    let size = Vec2::from(if open {
        config.settings_size
    } else {
        config.dock_size
    });
    size.max(min).min(max)
}

pub fn remember_size(config: &mut AppConfig, open: bool, size: Vec2) {
    // The OS can report the previous size for a frame after a drawer transition.
    // Also ignore minimized windows and transient zero-sized swap chains.
    let (min, max) = limits(open);
    if size.x < min.x - 1.0 || size.x > max.x + 1.0 || size.y < min.y - 1.0 || size.y > max.y + 1.0
    {
        return;
    }
    let size: [f32; 2] = size.max(min).min(max).into();
    if open {
        config.settings_size = size;
    } else {
        config.dock_size = size;
    }
}

pub fn monitor_rect(m: &MonitorInfo, scale: f32) -> Rect {
    Rect::from_min_size(
        pos2(m.x as f32 / scale, m.y as f32 / scale),
        vec2(m.width as f32 / scale, m.height as f32 / scale),
    )
}

pub fn anchored_position(anchor: Pos2, size: Vec2, bounds: Rect) -> Pos2 {
    let desired = anchor - vec2(size.x, size.y * 0.5);
    desired
        .max(bounds.min)
        .min((bounds.max - size).max(bounds.min))
}

pub fn toggle_drawer(
    ctx: &egui::Context,
    config: &AppConfig,
    open: bool,
    monitors: &[MonitorInfo],
) {
    let (min, max) = limits(open);
    let size = window_size(config, open);
    // Release the old constraint before applying a disjoint size range.
    if open {
        ctx.send_viewport_cmd(ViewportCommand::MaxInnerSize(max));
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min));
    } else {
        ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(min));
        ctx.send_viewport_cmd(ViewportCommand::MaxInnerSize(max));
    }
    ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));

    if let Some(rect) = ctx.input(|i| i.viewport().outer_rect) {
        // The dock may have been dragged to a different display than the capture target.
        let anchor = rect.right_center();
        let point = anchor - vec2(1.0, 0.0);
        let scale = ctx.pixels_per_point();
        if let Some(bounds) = monitors
            .iter()
            .map(|m| monitor_rect(m, scale))
            .min_by(|a, b| {
                a.distance_sq_to_pos(point)
                    .total_cmp(&b.distance_sq_to_pos(point))
            })
        {
            ctx.send_viewport_cmd(ViewportCommand::OuterPosition(anchored_position(
                anchor, size, bounds,
            )));
        }
    }
}

pub fn resize_grip(ui: &mut egui::Ui) {
    // A left-side grip stays accessible even when snapped against the right screen edge.
    let corner = ui.ctx().screen_rect().left_bottom();
    let rect = Rect::from_min_size(corner - vec2(0.0, 16.0), Vec2::splat(16.0));
    let response = ui
        .interact(rect, ui.id().with("resize"), egui::Sense::drag())
        .on_hover_cursor(egui::CursorIcon::ResizeNeSw);
    if response.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::BeginResize(
            egui::ResizeDirection::SouthWest,
        ));
    }
    let stroke = egui::Stroke::new(
        1.5_f32,
        if response.hovered() {
            ACCENT_CYAN
        } else {
            TEXT_MUTED
        },
    );
    let painter = ui.painter().with_clip_rect(rect);
    for d in [4.0, 8.0] {
        let start = corner + vec2(4.0, -4.0 - d);
        painter.line_segment([start, start + vec2(d, d)], stroke);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resize_grip_starts_native_resize_in_both_layouts() {
        use egui::{Event, PointerButton, RawInput};

        for open in [false, true] {
            let ctx = egui::Context::default();
            let size = window_size(&AppConfig::default(), open);
            let pos = pos2(7.0, size.y - 7.0);
            let render = |events| {
                ctx.run(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::SidePanel::right("dock")
                            .exact_width(52.0)
                            .resizable(false)
                            .show(ctx, |ui| {
                                if !open {
                                    resize_grip(ui)
                                }
                            });
                        if open {
                            egui::CentralPanel::default().show(ctx, resize_grip);
                        }
                    },
                )
            };
            render(vec![Event::PointerMoved(pos)]);
            let result = render(vec![Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: true,
                modifiers: Default::default(),
            }]);
            assert!(
                result.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .any(|cmd| matches!(
                        cmd,
                        ViewportCommand::BeginResize(egui::ResizeDirection::SouthWest)
                    )),
                "settings open: {open}"
            );
        }
    }

    #[test]
    fn resizing_does_not_mix_dock_and_settings_sizes() {
        let mut config: AppConfig = toml::from_str("fps = 30").unwrap();
        assert!(!config.hide_dock_on_record);
        let dock = vec2(48.0, 333.0);
        let expanded = vec2(540.0, 540.0);
        remember_size(&mut config, false, dock);
        remember_size(&mut config, true, expanded);
        remember_size(&mut config, false, expanded);
        remember_size(&mut config, true, dock);
        remember_size(&mut config, false, Vec2::ZERO);
        let reloaded = toml::from_str(&toml::to_string(&config).unwrap()).unwrap();
        assert_eq!(window_size(&reloaded, false), dock);
        assert_eq!(window_size(&reloaded, true), expanded);
    }

    #[test]
    fn drawer_keeps_right_edge_on_secondary_display_and_clamps_at_corners() {
        let screen = Rect::from_min_max(pos2(-1280.0, -200.0), pos2(0.0, 520.0));
        let size = vec2(450.0, 400.0);
        assert_eq!(
            anchored_position(pos2(0.0, 40.0), size, screen),
            pos2(-450.0, -160.0)
        );
        assert_eq!(
            anchored_position(pos2(-1260.0, 500.0), size, screen),
            pos2(-1280.0, 120.0)
        );
    }
}
