use std::f32::consts::TAU;

use eframe::egui::{self, Color32, CornerRadius, Pos2, Rect, Response, Sense, Stroke, StrokeKind, Vec2};

// Midnight-indigo Game-Bar-inspired palette
pub const BG_DOCK: Color32 = Color32::from_rgb(24, 28, 46);
pub const BG_PANEL: Color32 = Color32::from_rgb(20, 24, 39);
pub const BG_CARD: Color32 = Color32::from_rgb(31, 36, 58);
pub const BG_HOVER: Color32 = Color32::from_rgb(44, 51, 80);
pub const BG_ACTIVE: Color32 = Color32::from_rgb(50, 62, 98);
pub const BORDER_SUBTLE: Color32 = Color32::from_rgb(58, 66, 98);
pub const DIVIDER: Color32 = Color32::from_rgb(52, 60, 90);

pub const TEXT_PRIMARY: Color32 = Color32::from_rgb(238, 242, 250);
pub const TEXT_MUTED: Color32 = Color32::from_rgb(138, 148, 178);

pub const ACCENT_RED: Color32 = Color32::from_rgb(235, 38, 56);
pub const ACCENT_CYAN: Color32 = Color32::from_rgb(65, 200, 255);
pub const ACCENT_AMBER: Color32 = Color32::from_rgb(245, 195, 65);
pub const ACCENT_GREEN: Color32 = Color32::from_rgb(82, 210, 132);

/// Applies the cohesive midnight-indigo Capstan visual theme to `egui::Context`.
pub fn apply_capstan_theme(ctx: &egui::Context) {
    let mut visuals = egui::Visuals::dark();
    visuals.window_fill = BG_PANEL;
    visuals.panel_fill = BG_PANEL;
    visuals.faint_bg_color = BG_CARD;
    visuals.extreme_bg_color = Color32::from_rgb(14, 17, 29);
    visuals.window_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.window_corner_radius = CornerRadius::same(10);

    visuals.widgets.noninteractive.bg_fill = BG_CARD;
    visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0_f32, DIVIDER);
    visuals.widgets.noninteractive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

    visuals.widgets.inactive.bg_fill = BG_CARD;
    visuals.widgets.inactive.weak_bg_fill = BG_CARD;
    visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, BORDER_SUBTLE);
    visuals.widgets.inactive.fg_stroke = Stroke::new(1.0_f32, TEXT_PRIMARY);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

    visuals.widgets.hovered.bg_fill = BG_HOVER;
    visuals.widgets.hovered.weak_bg_fill = BG_HOVER;
    visuals.widgets.hovered.bg_stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
    visuals.widgets.hovered.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

    visuals.widgets.active.bg_fill = BG_ACTIVE;
    visuals.widgets.active.weak_bg_fill = BG_ACTIVE;
    visuals.widgets.active.bg_stroke = Stroke::new(1.0_f32, ACCENT_CYAN);
    visuals.widgets.active.fg_stroke = Stroke::new(1.0_f32, Color32::WHITE);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    visuals.selection.bg_fill = Color32::from_rgb(36, 98, 138);
    visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_CYAN);

    let mut style = (*ctx.style()).clone();
    style.visuals = visuals;
    style.spacing.item_spacing = Vec2::new(8.0, 6.0);
    style.spacing.button_padding = Vec2::new(10.0, 5.0);
    style.spacing.slider_width = 140.0;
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
    Close,
}

/// Renders a crisp 42×42 hoverable vector icon button for the vertical micro-dock.
pub fn dock_icon_button(
    ui: &mut egui::Ui,
    icon: DockIcon,
    enabled: bool,
    active: bool,
    tooltip: &str,
) -> Response {
    let size = Vec2::new(40.0, 36.0);
    let sense = if enabled { Sense::click() } else { Sense::hover() };
    let (rect, response) = ui.allocate_exact_size(size, sense);

    let painter = ui.painter();

    // Subtle rounded tile background on hover / active
    if active {
        painter.rect_filled(rect, 8.0_f32, BG_ACTIVE);
        painter.rect_stroke(
            rect,
            8.0_f32,
            Stroke::new(1.0_f32, ACCENT_CYAN.linear_multiply(0.75)),
            StrokeKind::Inside,
        );
    } else if enabled && response.hovered() {
        painter.rect_filled(rect, 8.0_f32, BG_HOVER);
    }

    let fg = if !enabled {
        TEXT_MUTED.linear_multiply(0.55)
    } else if active {
        ACCENT_CYAN
    } else if response.hovered() {
        Color32::WHITE
    } else {
        TEXT_PRIMARY
    };

    paint_dock_icon(painter, rect.center(), icon, fg, enabled, response.hovered());

    response.on_hover_text(tooltip)
}

/// Renders the subtle horizontal twin-bar drag handle (matching the `=` grip on Game Bar).
pub fn paint_drag_grip(ui: &mut egui::Ui, compact_tip: bool) -> Response {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(42.0, 18.0), Sense::click_and_drag());
    let painter = ui.painter();
    let color = if response.hovered() || response.dragged() {
        TEXT_PRIMARY
    } else {
        TEXT_MUTED
    };
    let c = rect.center();
    let stroke = Stroke::new(1.8_f32, color);
    painter.line_segment(
        [Pos2::new(c.x - 10.0, c.y - 2.5), Pos2::new(c.x + 10.0, c.y - 2.5)],
        stroke,
    );
    painter.line_segment(
        [Pos2::new(c.x - 10.0, c.y + 2.5), Pos2::new(c.x + 10.0, c.y + 2.5)],
        stroke,
    );
    let tip = if compact_tip {
        "Move"
    } else {
        "Drag to move dock • Double-click to snap right"
    };
    response.on_hover_text(tip)
}

pub fn paint_hairline_divider(ui: &mut egui::Ui) {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(42.0, 7.0), Sense::hover());
    let y = rect.center().y;
    ui.painter().line_segment(
        [Pos2::new(rect.left() + 6.0, y), Pos2::new(rect.right() - 6.0, y)],
        Stroke::new(1.0_f32, DIVIDER),
    );
}

fn paint_dock_icon(
    painter: &egui::Painter,
    c: Pos2,
    icon: DockIcon,
    fg: Color32,
    enabled: bool,
    hovered: bool,
) {
    let stroke = Stroke::new(1.8_f32, fg);
    let thin = Stroke::new(1.5_f32, fg);

    match icon {
        DockIcon::Record => {
            let red = if enabled { ACCENT_RED } else { TEXT_MUTED };
            if enabled && hovered {
                painter.circle_filled(c, 12.5, red.linear_multiply(0.28));
            }
            painter.circle_filled(c, 8.5, red);
        }
        DockIcon::Stop => {
            let red = ACCENT_RED;
            if hovered {
                painter.circle_filled(c, 13.0, red.linear_multiply(0.25));
            }
            let r = Rect::from_center_size(c, Vec2::splat(13.0));
            painter.rect_filled(r, 3.0_f32, red);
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
            painter.line_segment([Pos2::new(c.x - r, c.y - r + len), Pos2::new(c.x - r, c.y - r)], stroke);
            painter.line_segment([Pos2::new(c.x - r, c.y - r), Pos2::new(c.x - r + len, c.y - r)], stroke);
            // Top-right
            painter.line_segment([Pos2::new(c.x + r - len, c.y - r), Pos2::new(c.x + r, c.y - r)], stroke);
            painter.line_segment([Pos2::new(c.x + r, c.y - r), Pos2::new(c.x + r, c.y - r + len)], stroke);
            // Bottom-left
            painter.line_segment([Pos2::new(c.x - r, c.y + r - len), Pos2::new(c.x - r, c.y + r)], stroke);
            painter.line_segment([Pos2::new(c.x - r, c.y + r), Pos2::new(c.x - r + len, c.y + r)], stroke);
            // Bottom-right
            painter.line_segment([Pos2::new(c.x + r - len, c.y + r), Pos2::new(c.x + r, c.y + r)], stroke);
            painter.line_segment([Pos2::new(c.x + r, c.y + r), Pos2::new(c.x + r, c.y + r - len)], stroke);
            // Center plus
            painter.line_segment([Pos2::new(c.x - 2.5, c.y), Pos2::new(c.x + 2.5, c.y)], thin);
            painter.line_segment([Pos2::new(c.x, c.y - 2.5), Pos2::new(c.x, c.y + 2.5)], thin);
        }
        DockIcon::Monitor => {
            let screen = Rect::from_center_size(Pos2::new(c.x, c.y - 2.0), Vec2::new(18.0, 12.0));
            painter.rect_stroke(screen, 2.0_f32, stroke, StrokeKind::Middle);
            painter.line_segment([Pos2::new(c.x, c.y + 4.0), Pos2::new(c.x, c.y + 8.0)], stroke);
            painter.line_segment([Pos2::new(c.x - 5.0, c.y + 8.0), Pos2::new(c.x + 5.0, c.y + 8.0)], stroke);
        }
        DockIcon::Window => {
            let win = Rect::from_center_size(c, Vec2::new(18.0, 14.0));
            painter.rect_stroke(win, 2.0_f32, stroke, StrokeKind::Middle);
            painter.line_segment(
                [Pos2::new(win.left(), win.top() + 4.5), Pos2::new(win.right(), win.top() + 4.5)],
                thin,
            );
            painter.circle_filled(Pos2::new(win.left() + 3.5, win.top() + 2.3), 1.0, fg);
            painter.circle_filled(Pos2::new(win.left() + 6.5, win.top() + 2.3), 1.0, fg);
        }
        DockIcon::MicOn | DockIcon::MicOff => {
            let is_off = matches!(icon, DockIcon::MicOff);
            let col = if is_off { TEXT_MUTED } else { fg };
            let s = Stroke::new(1.7_f32, col);
            let capsule = Rect::from_center_size(Pos2::new(c.x, c.y - 3.0), Vec2::new(6.5, 10.0));
            painter.rect_stroke(capsule, 3.2_f32, s, StrokeKind::Middle);
            // U-cradle
            let steps = 10;
            let mut arc_pts = Vec::with_capacity(steps + 1);
            for i in 0..=steps {
                let angle = std::f32::consts::PI * (i as f32 / steps as f32);
                arc_pts.push(Pos2::new(c.x - angle.cos() * 6.5, c.y - 1.0 + angle.sin() * 5.8));
            }
            painter.add(egui::Shape::line(arc_pts, s));
            painter.line_segment([Pos2::new(c.x, c.y + 4.8), Pos2::new(c.x, c.y + 8.5)], s);
            painter.line_segment([Pos2::new(c.x - 4.0, c.y + 8.5), Pos2::new(c.x + 4.0, c.y + 8.5)], s);
            if is_off {
                painter.line_segment(
                    [Pos2::new(c.x - 8.5, c.y - 8.5), Pos2::new(c.x + 8.5, c.y + 8.5)],
                    Stroke::new(2.0_f32, ACCENT_RED),
                );
            }
        }
        DockIcon::SpeakerOn | DockIcon::SpeakerOff => {
            let is_off = matches!(icon, DockIcon::SpeakerOff);
            let col = if is_off { TEXT_MUTED } else { fg };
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
                    [Pos2::new(c.x + 4.0, c.y - 3.5), Pos2::new(c.x + 9.5, c.y + 3.5)],
                    Stroke::new(1.8_f32, ACCENT_RED),
                );
                painter.line_segment(
                    [Pos2::new(c.x + 9.5, c.y - 3.5), Pos2::new(c.x + 4.0, c.y + 3.5)],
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
            // Minimalist 8-tooth gear matching the reference image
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
        DockIcon::Close => {
            let s = Stroke::new(1.7_f32, if hovered { ACCENT_CYAN } else { TEXT_MUTED });
            painter.line_segment([Pos2::new(c.x - 5.0, c.y - 5.0), Pos2::new(c.x + 5.0, c.y + 5.0)], s);
            painter.line_segment([Pos2::new(c.x + 5.0, c.y - 5.0), Pos2::new(c.x - 5.0, c.y + 5.0)], s);
        }
    }
}
