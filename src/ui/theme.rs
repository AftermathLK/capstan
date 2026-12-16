use std::f32::consts::TAU;

use eframe::egui::{
    self, Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2,
};

// Dark tonal surfaces with a mint primary color and a distinct coral record action.
pub const BG_DOCK: Color32 = Color32::from_rgb(28, 33, 39);
pub const BG_PANEL: Color32 = Color32::from_rgb(18, 22, 27);
pub const BG_CARD: Color32 = Color32::from_rgb(31, 37, 44);
pub const BG_HOVER: Color32 = Color32::from_rgb(54, 64, 73);
pub const BG_ACTIVE: Color32 = Color32::from_rgb(28, 77, 74);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(74, 85, 93);
pub const DIVIDER: Color32 = Color32::from_rgb(55, 65, 73);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(237, 242, 246);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(168, 182, 192);

pub const ACCENT_RED: Color32 = Color32::from_rgb(255, 126, 126);
pub const ACCENT_CYAN: Color32 = Color32::from_rgb(124, 228, 208);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(255, 203, 127);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(147, 225, 170);

pub fn apply_capstan_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_PANEL;
    visuals.panel_fill = BG_PANEL;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = BG_PANEL;
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.window_corner_radius = CornerRadius::same(14);
    visuals.hyperlink_color = ACCENT_CYAN;

    let widgets = &mut visuals.widgets;
    widgets.noninteractive.bg_fill = BG_CARD;
    widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, DIVIDER);
    widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    for (widget, fill, outline, text) in [
        (
            &mut widgets.inactive,
            Color32::from_rgb(43, 51, 60),
            BORDER_SUBTLE,
            TEXT_PRIMARY,
        ),
        (&mut widgets.hovered, BG_HOVER, ACCENT_CYAN, Color32::WHITE),
        (&mut widgets.active, BG_ACTIVE, ACCENT_CYAN, ACCENT_CYAN),
        (&mut widgets.open, BG_ACTIVE, ACCENT_CYAN, ACCENT_CYAN),
    ] {
        widget.bg_fill = fill;
        widget.weak_bg_fill = fill;
        widget.bg_stroke = Stroke::new(1.0_f32, outline);
        widget.fg_stroke = Stroke::new(1.5_f32, text);
        widget.corner_radius = CornerRadius::same(9);
    }
    visuals.selection.bg_fill = BG_ACTIVE;
    visuals.selection.stroke = Stroke::new(1.5_f32, ACCENT_CYAN);
    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style
        .text_styles
        .insert(egui::TextStyle::Small, egui::FontId::proportional(11.5));
    style.spacing.item_spacing = Vec2::new(6.0, 7.0);
    style.spacing.button_padding = Vec2::new(8.0, 5.0);
    style.spacing.slider_width = 112.0;
    style.spacing.interact_size.y = 24.0;
    ctx.set_style(style);
}

#[derive(Clone, Copy)]
pub enum DockIcon {
    Record,
    Stop,
    Pause,
    Resume,
    Region,
    Monitor,
    Window,
    MicOn,
    MicOff,
    SpeakerOn,
    SpeakerOff,
    Gear,
    DockRight,
    Minimize,
}

pub fn dock_icon_button(
    ui: &mut egui::Ui,
    row: Rect,
    icon: DockIcon,
    enabled: bool,
    active: bool,
    tooltip: &str,
) -> Response {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.allocate_rect(row.shrink2(Vec2::new(2.0, 0.5)), sense);
    response.widget_info(|| egui::WidgetInfo::labeled(egui::WidgetType::Button, enabled, tooltip));
    let painter = ui.painter();
    let hovered = enabled && (response.hovered() || response.has_focus());
    let primary = matches!(icon, DockIcon::Record | DockIcon::Stop);
    let size = (row.size() - Vec2::new(9.0, 4.0))
        .min(Vec2::new(50.0, 40.0))
        .max(Vec2::ZERO);
    let tile = Rect::from_center_size(row.center(), size);
    let radius = size.y / 2.0;
    if primary && enabled {
        let fill = if hovered {
            Color32::from_rgb(255, 160, 150)
        } else {
            ACCENT_RED
        };
        painter.rect_filled(tile, radius, fill);
    } else if active && enabled {
        painter.rect_filled(tile, radius, BG_ACTIVE);
    } else if hovered {
        painter.rect_filled(tile, radius, BG_HOVER);
    }
    if hovered {
        painter.rect_stroke(
            tile,
            radius,
            Stroke::new(1.0_f32, TEXT_PRIMARY),
            StrokeKind::Inside,
        );
    }
    let fg = if !enabled {
        TEXT_MUTED.linear_multiply(0.5)
    } else if primary {
        Color32::from_rgb(70, 14, 23)
    } else if active {
        ACCENT_CYAN
    } else {
        TEXT_PRIMARY
    };
    paint_dock_icon(painter, row.center(), icon, fg);
    response
        .on_hover_cursor(if enabled {
            egui::CursorIcon::PointingHand
        } else {
            egui::CursorIcon::Default
        })
        .on_hover_text(tooltip)
}

pub fn paint_drag_grip(ui: &mut egui::Ui) -> Response {
    let rect = Rect::from_min_size(ui.max_rect().min, Vec2::new(ui.max_rect().width(), 20.0));
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let color = if response.hovered() || response.dragged() {
        ACCENT_CYAN
    } else {
        TEXT_MUTED
    };
    for x in [-6.0, 0.0, 6.0] {
        for y in [-2.0, 2.0] {
            ui.painter()
                .circle_filled(rect.center() + Vec2::new(x, y), 1.2, color);
        }
    }
    response
        .on_hover_cursor(egui::CursorIcon::Grab)
        .on_hover_text("Move")
}

fn paint_dock_icon(painter: &egui::Painter, c: Pos2, icon: DockIcon, fg: Color32) {
    let stroke = Stroke::new(1.8_f32, fg);
    let thin = Stroke::new(1.5_f32, fg);

    match icon {
        DockIcon::Record => {
            painter.circle_filled(c, 6.0, fg);
        }
        DockIcon::Stop => {
            painter.rect_filled(Rect::from_center_size(c, Vec2::splat(12.0)), 2.5, fg);
        }
        DockIcon::Pause => {
            let left = Rect::from_center_size(Pos2::new(c.x - 4.0, c.y), Vec2::new(4.0, 14.0));
            let right = Rect::from_center_size(Pos2::new(c.x + 4.0, c.y), Vec2::new(4.0, 14.0));
            painter.rect_filled(left, 1.2_f32, fg);
            painter.rect_filled(right, 1.2_f32, fg);
        }
        DockIcon::Resume => {
            let pts = vec![
                Pos2::new(c.x - 5.0, c.y - 7.5),
                Pos2::new(c.x + 7.5, c.y),
                Pos2::new(c.x - 5.0, c.y + 7.5),
            ];
            painter.add(egui::Shape::convex_polygon(pts, ACCENT_AMBER, Stroke::NONE));
        }
        DockIcon::Region => {
            // Crisp viewfinder / crop corners + center crosshair dot
            let r = 8.5;
            let len = 4.5;
            // Top-left
            painter.line_segment(
                [
                    Pos2::new(c.x - r, c.y - r + len),
                    Pos2::new(c.x - r, c.y - r),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r, c.y - r),
                    Pos2::new(c.x - r + len, c.y - r),
                ],
                stroke,
            );
            // Top-right
            painter.line_segment(
                [
                    Pos2::new(c.x + r - len, c.y - r),
                    Pos2::new(c.x + r, c.y - r),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + r, c.y - r),
                    Pos2::new(c.x + r, c.y - r + len),
                ],
                stroke,
            );
            // Bottom-left
            painter.line_segment(
                [
                    Pos2::new(c.x - r, c.y + r - len),
                    Pos2::new(c.x - r, c.y + r),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - r, c.y + r),
                    Pos2::new(c.x - r + len, c.y + r),
                ],
                stroke,
            );
            // Bottom-right
            painter.line_segment(
                [
                    Pos2::new(c.x + r - len, c.y + r),
                    Pos2::new(c.x + r, c.y + r),
                ],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x + r, c.y + r),
                    Pos2::new(c.x + r, c.y + r - len),
                ],
                stroke,
            );
            // Center plus
            painter.line_segment([Pos2::new(c.x - 2.5, c.y), Pos2::new(c.x + 2.5, c.y)], thin);
            painter.line_segment([Pos2::new(c.x, c.y - 2.5), Pos2::new(c.x, c.y + 2.5)], thin);
        }
        DockIcon::Monitor => {
            let screen = Rect::from_center_size(Pos2::new(c.x, c.y - 2.0), Vec2::new(18.0, 12.0));
            painter.rect_stroke(screen, 2.0_f32, stroke, StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(c.x, c.y + 4.0), Pos2::new(c.x, c.y + 8.0)],
                stroke,
            );
            painter.line_segment(
                [
                    Pos2::new(c.x - 5.0, c.y + 8.0),
                    Pos2::new(c.x + 5.0, c.y + 8.0),
                ],
                stroke,
            );
        }
        DockIcon::Window => {
            let win = Rect::from_center_size(c, Vec2::new(18.0, 14.0));
            painter.rect_stroke(win, 2.0_f32, stroke, StrokeKind::Middle);
            painter.line_segment(
                [
                    Pos2::new(win.left(), win.top() + 4.5),
                    Pos2::new(win.right(), win.top() + 4.5),
                ],
                thin,
            );
            painter.circle_filled(Pos2::new(win.left() + 3.5, win.top() + 2.3), 1.0, fg);
            painter.circle_filled(Pos2::new(win.left() + 6.5, win.top() + 2.3), 1.0, fg);
        }
        DockIcon::MicOn | DockIcon::MicOff => {
            let is_off = matches!(icon, DockIcon::MicOff);
            let col = fg;
            let s = Stroke::new(1.7_f32, col);
            let capsule = Rect::from_center_size(Pos2::new(c.x, c.y - 3.0), Vec2::new(6.5, 10.0));
            painter.rect_stroke(capsule, 3.2_f32, s, StrokeKind::Middle);
            // U-cradle
            let steps = 10;
            let mut arc_pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let angle = std::f32::consts::PI * (i as f32 / steps as f32);
                arc_pts.push(Pos2::new(
                    c.x - angle.cos() * 6.5,
                    c.y - 1.0 + angle.sin() * 5.8,
                ));
            }
            painter.add(egui::Shape::line(arc_pts, s));
            painter.line_segment([Pos2::new(c.x, c.y + 4.8), Pos2::new(c.x, c.y + 8.5)], s);
            painter.line_segment(
                [
                    Pos2::new(c.x - 4.0, c.y + 8.5),
                    Pos2::new(c.x + 4.0, c.y + 8.5),
                ],
                s,
            );
            if is_off {
                painter.line_segment(
                    [
                        Pos2::new(c.x - 8.5, c.y - 8.5),
                        Pos2::new(c.x + 8.5, c.y + 8.5),
                    ],
                    Stroke::new(2.0_f32, ACCENT_RED),
                );
            }
        }
        DockIcon::SpeakerOn | DockIcon::SpeakerOff => {
            let is_off = matches!(icon, DockIcon::SpeakerOff);
            let col = fg;
            let s = Stroke::new(1.7_f32, col);
            let cone = vec![
                Pos2::new(c.x - 8.0, c.y - 3.0),
                Pos2::new(c.x - 4.0, c.y - 3.0),
                Pos2::new(c.x + 1.0, c.y - 7.5),
                Pos2::new(c.x + 1.0, c.y + 7.5),
                Pos2::new(c.x - 4.0, c.y + 3.0),
                Pos2::new(c.x - 8.0, c.y + 3.0),
            ];
            painter.add(egui::Shape::closed_line(cone, s));
            if is_off {
                painter.line_segment(
                    [
                        Pos2::new(c.x + 4.0, c.y - 3.5),
                        Pos2::new(c.x + 9.5, c.y + 3.5),
                    ],
                    Stroke::new(1.8_f32, ACCENT_RED),
                );
                painter.line_segment(
                    [
                        Pos2::new(c.x + 9.5, c.y - 3.5),
                        Pos2::new(c.x + 4.0, c.y + 3.5),
                    ],
                    Stroke::new(1.8_f32, ACCENT_RED),
                );
            } else {
                // Two subtle sound wave arcs
                for r in [4.2_f32, 7.6_f32] {
                    let mut pts = Vec::with_capacity(7);
                    for i in 0..=6 {
                        let a = -0.7 + 1.4 * (i as f32 / 6.0);
                        pts.push(Pos2::new(c.x + 2.0 + a.cos() * r, c.y + a.sin() * r));
                    }
                    painter.add(egui::Shape::line(pts, Stroke::new(1.5_f32, col)));
                }
            }
        }
        DockIcon::Gear => {
            painter.circle_stroke(c, 5.5, stroke);
            painter.circle_stroke(c, 2.2, thin);
            for i in 0..8 {
                let a = (i as f32 / 8.0) * TAU;
                let p0 = Pos2::new(c.x + a.cos() * 6.0, c.y + a.sin() * 6.0);
                let p1 = Pos2::new(c.x + a.cos() * 9.2, c.y + a.sin() * 9.2);
                painter.line_segment([p0, p1], Stroke::new(2.4_f32, fg));
            }
        }
        DockIcon::DockRight => {
            let box_r = Rect::from_center_size(c, Vec2::new(16.0, 13.0));
            painter.rect_stroke(box_r, 2.0_f32, thin, StrokeKind::Middle);
            let bar = Rect::from_min_max(
                Pos2::new(box_r.right() - 4.5, box_r.top() + 1.5),
                Pos2::new(box_r.right() - 1.5, box_r.bottom() - 1.5),
            );
            painter.rect_filled(bar, 1.0_f32, fg);
        }
        DockIcon::Minimize => {
            painter.hline(c.x - 6.0..=c.x + 6.0, c.y, stroke);
        }
    }
}
