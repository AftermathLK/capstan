use eframe::egui::{self, pos2, vec2, Pos2, Rect, Vec2, ViewportCommand};

use crate::capture::{CropRect, MonitorInfo};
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
    let size = window_size(config, open);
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

/// Compare physical pixels, including for monitors left of the primary display.
pub fn outside_crop(dock: Rect, monitor: &MonitorInfo, crop: CropRect) -> bool {
    let crop = crop.clamp_even(monitor.width, monitor.height);
    let area = Rect::from_min_size(
        pos2(
            monitor.x as f32 + crop.x as f32,
            monitor.y as f32 + crop.y as f32,
        ),
        vec2(crop.width as f32, crop.height as f32),
    );
    !dock.expand(2.0).intersects(area)
}

pub fn physical_window_rect(raw: isize) -> Option<Rect> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsIconic};
    let hwnd = HWND(raw as *mut _);
    let mut r = RECT::default();
    unsafe {
        if IsIconic(hwnd).as_bool() {
            return None;
        }
        GetWindowRect(hwnd, &mut r).ok()?;
    }
    Some(Rect::from_min_max(
        pos2(r.left as f32, r.top as f32),
        pos2(r.right as f32, r.bottom as f32),
    ))
}

/// Windows' interactive resize loop imposes a minimum tracking width greater
/// than the entire dock. Set position and size together without entering it.
pub fn apply_resize(hwnd: isize, size: Vec2, scale: f32) -> windows::core::Result<()> {
    use windows::Win32::Foundation::{HWND, RECT};
    use windows::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SetWindowPos, HWND_TOPMOST, SWP_NOACTIVATE,
    };
    let hwnd = HWND(hwnd as *mut _);
    let mut frame = RECT::default();
    let width = (size.x * scale).round() as i32;
    let height = (size.y * scale).round() as i32;
    unsafe {
        GetWindowRect(hwnd, &mut frame)?;
        SetWindowPos(
            hwnd,
            Some(HWND_TOPMOST),
            frame.right - width,
            frame.top,
            width,
            height,
            SWP_NOACTIVATE,
        )
    }
}

pub fn resize_grip(ui: &mut egui::Ui, open: bool) -> Option<Vec2> {
    let screen = ui.ctx().screen_rect();
    let corner = screen.left_bottom();
    let rect = Rect::from_min_size(corner - vec2(0.0, 18.0), Vec2::splat(18.0));
    let id = ui.id().with("resize");
    let response = ui
        .interact(rect, id, egui::Sense::click_and_drag())
        .on_hover_cursor(egui::CursorIcon::ResizeNeSw);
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

    if response.double_clicked() {
        return Some(window_size(&AppConfig::default(), open));
    }

    if response.drag_started() {
        let origin = ui.input(|i| i.pointer.press_origin())?;
        ui.data_mut(|data| data.insert_temp(id, origin - corner));
    }
    if !response.dragged() && !response.drag_stopped() {
        return None;
    }
    // Only consume fresh local pointer coordinates. A resize also causes
    // repaint events, which must not reapply the last movement.
    let pos = ui.input(|i| {
        i.events.iter().rev().find_map(|event| match event {
            egui::Event::PointerMoved(pos) | egui::Event::PointerButton { pos, .. } => Some(*pos),
            _ => None,
        })
    })?;
    let grab = ui.data(|data| data.get_temp::<Vec2>(id))?;
    let delta = (pos - corner) - grab;
    let (min, max) = limits(open);
    Some((screen.size() + vec2(-delta.x, delta.y)).max(min).min(max))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grip_tracks_both_axes_and_clamps_without_replaying_stale_input() {
        use egui::{Event, PointerButton, RawInput};
        for open in [false, true] {
            let ctx = egui::Context::default();
            let initial = window_size(&AppConfig::default(), open);
            let pos = pos2(7.0, initial.y - 7.0);
            let render = |size, events| {
                let mut requested = None;
                let output = ctx.run(
                    RawInput {
                        screen_rect: Some(Rect::from_min_size(Pos2::ZERO, size)),
                        events,
                        ..Default::default()
                    },
                    |ctx| {
                        egui::CentralPanel::default().show(ctx, |ui| {
                            requested = resize_grip(ui, open);
                        });
                    },
                );
                assert!(!output.viewport_output[&egui::ViewportId::ROOT]
                    .commands
                    .iter()
                    .any(|cmd| matches!(cmd, ViewportCommand::BeginResize(_))));
                requested
            };
            render(initial, vec![Event::PointerMoved(pos)]);
            render(
                initial,
                vec![Event::PointerButton {
                    pos,
                    button: PointerButton::Primary,
                    pressed: true,
                    modifiers: Default::default(),
                }],
            );
            let bigger = initial + vec2(20.0, 30.0);
            assert_eq!(
                render(initial, vec![Event::PointerMoved(pos + vec2(-20.0, 30.0))]),
                Some(bigger)
            );
            assert_eq!(render(bigger, vec![]), None);
            assert_eq!(
                render(bigger, vec![Event::PointerMoved(pos + vec2(20.0, 0.0))]),
                Some(initial)
            );
            assert_eq!(
                render(
                    initial,
                    vec![Event::PointerMoved(pos + vec2(200.0, -200.0))]
                ),
                Some(limits(open).0)
            );
            assert_eq!(
                render(
                    initial,
                    vec![Event::PointerMoved(pos + vec2(-900.0, 900.0))]
                ),
                Some(limits(open).1)
            );
        }
    }

    #[test]
    fn resizing_does_not_mix_dock_and_settings_sizes() {
        let mut config: AppConfig = toml::from_str("fps = 30").unwrap();
        assert!(!config.hide_dock_on_record);
        assert!(config.exclude_dock_from_capture);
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
    fn region_exclusion_follows_dock_bounds_on_negative_coordinates() {
        let monitor = MonitorInfo {
            index: 1,
            name: "Left".into(),
            x: -1280,
            y: -200,
            width: 1280,
            height: 720,
            is_primary: false,
        };
        let crop = CropRect {
            x: 100,
            y: 60,
            width: 600,
            height: 300,
        };
        let dock = Rect::from_min_size(pos2(-100.0, -100.0), vec2(52.0, 368.0));
        assert!(outside_crop(dock, &monitor, crop));
        let expanded = Rect::from_min_max(pos2(-600.0, -100.0), dock.max);
        assert!(!outside_crop(expanded, &monitor, crop));
        assert!(!outside_crop(
            dock.translate(vec2(-500.0, 0.0)),
            &monitor,
            crop
        ));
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
