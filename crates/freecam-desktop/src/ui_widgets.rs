//! High-contrast Obsidian Black / Pirate Crimson Red / Pure White studio design system
//! and custom vector widgets for PirateCam Desktop.

use std::ops::RangeInclusive;

use egui::{
    Align, Align2, Color32, CornerRadius, FontId, Painter, Pos2, Rect, Response, Sense, Shape,
    Stroke, StrokeKind, Ui, Vec2,
};

// PirateCam Logo Palette: Obsidian Black, Crimson Red, Pure White
pub const CANVAS_BG: Color32 = Color32::from_rgb(9, 9, 11);          // #09090B Deep obsidian canvas
pub const TOPBAR_BG: Color32 = Color32::from_rgb(14, 14, 17);        // #0E0E11 Frameless titlebar
pub const PANEL_BG: Color32 = Color32::from_rgb(18, 18, 22);         // #121216 Sidebars & modals
pub const WELL_BG: Color32 = Color32::from_rgb(10, 10, 13);          // #0A0A0D Recessed wells / LCD
pub const CTRL_BG: Color32 = Color32::from_rgb(29, 29, 34);          // #1D1D22 Buttons / pills
pub const CTRL_HOVER: Color32 = Color32::from_rgb(42, 42, 50);       // #2A2A32 Hover surface
pub const HAIRLINE: Color32 = Color32::from_rgb(43, 43, 51);         // #2B2B33 Crisp 1px section dividers

pub const ACCENT: Color32 = Color32::from_rgb(220, 38, 38);          // #DC2626 Pirate Bandana Crimson
pub const ACCENT_BRIGHT: Color32 = Color32::from_rgb(239, 68, 68);   // #EF4444 Highlight & selection stroke
pub const ACCENT_SUBTLE: Color32 = Color32::from_rgb(43, 18, 20);    // #2B1214 Selected card tint
pub const AMBER_SUBTLE: Color32 = Color32::from_rgb(38, 26, 10);     // #261A0A Unsaved indicator tint
pub const GREEN_SUBTLE: Color32 = Color32::from_rgb(13, 34, 22);     // #0D2216 Non-destructive adaptation tint

pub const INK_PRIMARY: Color32 = Color32::from_rgb(255, 255, 255);   // #FFFFFF Pure white
pub const INK_SECONDARY: Color32 = Color32::from_rgb(209, 213, 219); // #D1D5DB High-contrast silver
pub const INK_MUTED: Color32 = Color32::from_rgb(156, 163, 175);     // #9CA3AF Readable metadata

pub const LED_GREEN: Color32 = Color32::from_rgb(34, 197, 94);       // #22C55E Active tally
pub const LED_RED: Color32 = Color32::from_rgb(220, 38, 38);         // #DC2626 Stop / error
pub const LED_AMBER: Color32 = Color32::from_rgb(245, 158, 11);      // #F59E0B Warnings / torch
pub const LED_OFF: Color32 = Color32::from_rgb(113, 113, 122);       // #71717A Standby

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    Link,
    Play,
    StopSquare,
    Gear,
    Mic,
    Camera,
    VideoCamLarge,
    ZoomOut,
    ZoomIn,
    Flash,
    AutoFocus,
    Flip,
    Rotate,
    SwitchLens,
    Aperture,
    Layers,
    ChevronRight,
    ChevronDown,
    ChevronUp,
    Eye,
    EyeOff,
    Download,
    StarFilled,
    StarOutline,
    Pencil,
    Trash,
    Warning,
    Check,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaptionButton {
    Tray,
    Minimize,
    Maximize,
    Close,
}

/// Formats an integer with ASCII comma thousands separators (e.g. `10_000` -> `"10,000"`).
pub fn format_with_commas(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + 3);
    for (idx, &b) in bytes.iter().enumerate() {
        if idx > 0 && (bytes.len() - idx) % 3 == 0 {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Paints crisp DPI-independent vector icons.
pub fn paint_icon(painter: &Painter, center: Pos2, size: f32, kind: IconKind, color: Color32) {
    let r = size * 0.5;
    let sw = (size * 0.115).clamp(1.3, 2.3);
    let stroke = Stroke::new(sw, color);

    match kind {
        IconKind::Link => {
            let left = Rect::from_center_size(
                center + Vec2::new(-r * 0.24, 0.0),
                Vec2::new(r * 0.85, r * 0.58),
            );
            let right = Rect::from_center_size(
                center + Vec2::new(r * 0.24, 0.0),
                Vec2::new(r * 0.85, r * 0.58),
            );
            painter.rect_stroke(left, CornerRadius::same(3), stroke, StrokeKind::Middle);
            painter.rect_stroke(right, CornerRadius::same(3), stroke, StrokeKind::Middle);
            painter.line_segment(
                [center + Vec2::new(-r * 0.18, 0.0), center + Vec2::new(r * 0.18, 0.0)],
                stroke,
            );
        }
        IconKind::Play => {
            let pts = vec![
                center + Vec2::new(-r * 0.36, -r * 0.56),
                center + Vec2::new(r * 0.56, 0.0),
                center + Vec2::new(-r * 0.36, r * 0.56),
            ];
            painter.add(Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        IconKind::StopSquare => {
            let sq = Rect::from_center_size(center, Vec2::splat(size * 0.54));
            painter.rect_filled(sq, CornerRadius::same(2), color);
        }
        IconKind::Gear => {
            painter.circle_stroke(center, r * 0.48, stroke);
            painter.circle_filled(center, r * 0.16, color);
            for i in 0..8 {
                let ang = (i as f32) * std::f32::consts::FRAC_PI_4;
                let (sin_a, cos_a) = ang.sin_cos();
                let p0 = center + Vec2::new(cos_a * r * 0.55, sin_a * r * 0.55);
                let p1 = center + Vec2::new(cos_a * r * 0.86, sin_a * r * 0.86);
                painter.line_segment([p0, p1], stroke);
            }
        }
        IconKind::Mic => {
            let cap = Rect::from_center_size(
                center + Vec2::new(0.0, -r * 0.22),
                Vec2::new(r * 0.56, r * 0.88),
            );
            painter.rect_stroke(cap, CornerRadius::same(4), stroke, StrokeKind::Middle);
            painter.line_segment(
                [center + Vec2::new(-r * 0.5, -r * 0.05), center + Vec2::new(-r * 0.5, r * 0.34)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r * 0.5, -r * 0.05), center + Vec2::new(r * 0.5, r * 0.34)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.5, r * 0.34), center + Vec2::new(r * 0.5, r * 0.34)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(0.0, r * 0.34), center + Vec2::new(0.0, r * 0.72)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.35, r * 0.72), center + Vec2::new(r * 0.35, r * 0.72)],
                stroke,
            );
        }
        IconKind::Camera => {
            let body = Rect::from_center_size(
                center + Vec2::new(0.0, r * 0.12),
                Vec2::new(size * 0.82, size * 0.56),
            );
            painter.rect_stroke(body, CornerRadius::same(2), stroke, StrokeKind::Middle);
            let top = Rect::from_center_size(
                center + Vec2::new(0.0, -r * 0.42),
                Vec2::new(size * 0.34, size * 0.14),
            );
            painter.rect_filled(top, CornerRadius::same(1), color);
            painter.circle_stroke(center + Vec2::new(0.0, r * 0.12), r * 0.26, stroke);
        }
        IconKind::VideoCamLarge => {
            let l_sw = (size * 0.048).clamp(1.8, 2.6);
            let l_stroke = Stroke::new(l_sw, color);
            let body = Rect::from_center_size(
                center + Vec2::new(-r * 0.16, 0.0),
                Vec2::new(size * 0.58, size * 0.46),
            );
            painter.rect_stroke(body, CornerRadius::same(6), l_stroke, StrokeKind::Middle);
            let cone_left = body.right() + size * 0.03;
            let cone_right = center.x + r * 0.88;
            let cone_top = center.y - size * 0.17;
            let cone_bot = center.y + size * 0.17;
            let pts = [
                Pos2::new(cone_left, center.y - size * 0.07),
                Pos2::new(cone_right, cone_top),
                Pos2::new(cone_right, cone_bot),
                Pos2::new(cone_left, center.y + size * 0.07),
            ];
            painter.line_segment([pts[0], pts[1]], l_stroke);
            painter.line_segment([pts[1], pts[2]], l_stroke);
            painter.line_segment([pts[2], pts[3]], l_stroke);
            painter.line_segment([pts[3], pts[0]], l_stroke);
        }
        IconKind::ZoomOut | IconKind::ZoomIn => {
            let arm = r * 0.56;
            painter.line_segment([center - Vec2::new(arm, 0.0), center + Vec2::new(arm, 0.0)], stroke);
            if kind == IconKind::ZoomIn {
                painter.line_segment([center - Vec2::new(0.0, arm), center + Vec2::new(0.0, arm)], stroke);
            }
        }
        IconKind::Flash => {
            let pts = [
                center + Vec2::new(r * 0.14, -r * 0.82),
                center + Vec2::new(-r * 0.42, r * 0.08),
                center + Vec2::new(r * 0.05, r * 0.08),
                center + Vec2::new(-r * 0.18, r * 0.82),
                center + Vec2::new(r * 0.46, -r * 0.12),
                center + Vec2::new(-r * 0.02, -r * 0.12),
            ];
            for i in 0..pts.len() {
                painter.line_segment([pts[i], pts[(i + 1) % pts.len()]], stroke);
            }
        }
        IconKind::AutoFocus => {
            let b = r * 0.75;
            let leg = r * 0.34;
            for sx in [-1.0_f32, 1.0] {
                for sy in [-1.0_f32, 1.0] {
                    let corner = center + Vec2::new(sx * b, sy * b);
                    painter.line_segment([corner, corner - Vec2::new(sx * leg, 0.0)], stroke);
                    painter.line_segment([corner, corner - Vec2::new(0.0, sy * leg)], stroke);
                }
            }
            painter.circle_filled(center, r * 0.22, color);
        }
        IconKind::Flip => {
            let top_y = center.y - r * 0.34;
            let bot_y = center.y + r * 0.34;
            painter.line_segment([Pos2::new(center.x - r * 0.65, top_y), Pos2::new(center.x + r * 0.65, top_y)], stroke);
            painter.line_segment([Pos2::new(center.x + r * 0.65, top_y), Pos2::new(center.x + r * 0.35, top_y - r * 0.26)], stroke);
            painter.line_segment([Pos2::new(center.x + r * 0.65, top_y), Pos2::new(center.x + r * 0.35, top_y + r * 0.26)], stroke);

            painter.line_segment([Pos2::new(center.x - r * 0.65, bot_y), Pos2::new(center.x + r * 0.65, bot_y)], stroke);
            painter.line_segment([Pos2::new(center.x - r * 0.65, bot_y), Pos2::new(center.x - r * 0.35, bot_y - r * 0.26)], stroke);
            painter.line_segment([Pos2::new(center.x - r * 0.65, bot_y), Pos2::new(center.x - r * 0.35, bot_y + r * 0.26)], stroke);
        }
        IconKind::Rotate => {
            let arc_r = r * 0.64;
            let segs = 12;
            for i in 0..segs {
                let a0 = -0.3 + (i as f32) * 4.7 / (segs as f32);
                let a1 = -0.3 + ((i + 1) as f32) * 4.7 / (segs as f32);
                let p0 = center + Vec2::new(a0.cos() * arc_r, a0.sin() * arc_r);
                let p1 = center + Vec2::new(a1.cos() * arc_r, a1.sin() * arc_r);
                painter.line_segment([p0, p1], stroke);
            }
            let tip = center + Vec2::new(arc_r * 0.96, -arc_r * 0.24);
            painter.line_segment([tip, tip + Vec2::new(-r * 0.36, -r * 0.14)], stroke);
            painter.line_segment([tip, tip + Vec2::new(-r * 0.04, -r * 0.38)], stroke);
        }
        IconKind::SwitchLens => {
            let rect = Rect::from_center_size(center, Vec2::new(size * 0.84, size * 0.60));
            painter.rect_stroke(rect, CornerRadius::same(3), stroke, StrokeKind::Middle);
            painter.circle_stroke(center, r * 0.24, stroke);
            painter.line_segment(
                [center + Vec2::new(-r * 0.68, -r * 0.72), center + Vec2::new(-r * 0.32, -r * 0.72)],
                stroke,
            );
        }
        IconKind::Aperture => {
            painter.circle_stroke(center, r * 0.78, stroke);
            painter.circle_stroke(center, r * 0.32, stroke);
            for i in 0..6 {
                let a = (i as f32) * std::f32::consts::FRAC_PI_3;
                let (s, c) = a.sin_cos();
                let p0 = center + Vec2::new(c * r * 0.32, s * r * 0.32);
                let p1 = center + Vec2::new((a + 0.55).cos() * r * 0.76, (a + 0.55).sin() * r * 0.76);
                painter.line_segment([p0, p1], stroke);
            }
        }
        IconKind::Layers => {
            for (idx, dy) in [-r * 0.38, 0.0, r * 0.38].iter().enumerate() {
                let c = center + Vec2::new(0.0, *dy);
                let hw = r * 0.78;
                let hh = r * 0.26;
                let top = c + Vec2::new(0.0, -hh);
                let right = c + Vec2::new(hw, 0.0);
                let bot = c + Vec2::new(0.0, hh);
                let left = c + Vec2::new(-hw, 0.0);
                if idx == 0 {
                    painter.line_segment([top, right], stroke);
                    painter.line_segment([right, bot], stroke);
                    painter.line_segment([bot, left], stroke);
                    painter.line_segment([left, top], stroke);
                } else {
                    painter.line_segment([left, bot], stroke);
                    painter.line_segment([bot, right], stroke);
                }
            }
        }
        IconKind::ChevronRight => {
            painter.line_segment(
                [center + Vec2::new(-r * 0.26, -r * 0.52), center + Vec2::new(r * 0.28, 0.0)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r * 0.28, 0.0), center + Vec2::new(-r * 0.26, r * 0.52)],
                stroke,
            );
        }
        IconKind::Download => {
            painter.line_segment(
                [center + Vec2::new(0.0, -r * 0.68), center + Vec2::new(0.0, r * 0.26)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.36, -r * 0.08), center + Vec2::new(0.0, r * 0.30)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r * 0.36, -r * 0.08), center + Vec2::new(0.0, r * 0.30)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.62, r * 0.64), center + Vec2::new(r * 0.62, r * 0.64)],
                stroke,
            );
        }
        IconKind::ChevronDown => {
            painter.line_segment(
                [center + Vec2::new(-r * 0.52, -r * 0.24), center + Vec2::new(0.0, r * 0.30)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(0.0, r * 0.30), center + Vec2::new(r * 0.52, -r * 0.24)],
                stroke,
            );
        }
        IconKind::ChevronUp => {
            painter.line_segment(
                [center + Vec2::new(-r * 0.52, r * 0.24), center + Vec2::new(0.0, -r * 0.30)],
                stroke,
            );
            painter.line_segment(
                [center + Vec2::new(0.0, -r * 0.30), center + Vec2::new(r * 0.52, r * 0.24)],
                stroke,
            );
        }
        IconKind::StarFilled | IconKind::StarOutline => {
            let outer_r = r * 0.86;
            let inner_r = r * 0.38;
            let mut pts = [Pos2::ZERO; 10];
            for i in 0..10 {
                let rad = if i % 2 == 0 { outer_r } else { inner_r };
                let ang = -std::f32::consts::FRAC_PI_2 + (i as f32) * (std::f32::consts::PI / 5.0);
                let (s, c) = ang.sin_cos();
                pts[i] = center + Vec2::new(c * rad, s * rad);
            }
            if kind == IconKind::StarFilled {
                for tip in 0..5 {
                    let prev = pts[(tip * 2 + 9) % 10];
                    let apex = pts[tip * 2];
                    let next = pts[(tip * 2 + 1) % 10];
                    painter.add(Shape::convex_polygon(
                        vec![center, prev, apex, next],
                        color,
                        Stroke::NONE,
                    ));
                }
            } else {
                let star_stroke = Stroke::new((size * 0.105).clamp(1.2, 2.0), color);
                for i in 0..10 {
                    painter.line_segment([pts[i], pts[(i + 1) % 10]], star_stroke);
                }
            }
        }
        IconKind::Pencil => {
            let p_stroke = Stroke::new((size * 0.105).clamp(1.2, 2.0), color);
            let tip = center + Vec2::new(-r * 0.62, r * 0.52);
            let top = center + Vec2::new(r * 0.44, -r * 0.54);
            let top2 = center + Vec2::new(r * 0.66, -r * 0.32);
            let nib_back = center + Vec2::new(-r * 0.30, r * 0.56);
            let body_back = center + Vec2::new(-r * 0.58, r * 0.26);
            painter.line_segment([body_back, top], p_stroke);
            painter.line_segment([top, top2], p_stroke);
            painter.line_segment([top2, nib_back], p_stroke);
            painter.line_segment([nib_back, tip], p_stroke);
            painter.line_segment([tip, body_back], p_stroke);
            painter.line_segment(
                [center + Vec2::new(-r * 0.12, r * 0.66), center + Vec2::new(r * 0.72, r * 0.66)],
                p_stroke,
            );
        }
        IconKind::Trash => {
            let t_stroke = Stroke::new((size * 0.105).clamp(1.2, 2.0), color);
            // Lid + handle
            painter.line_segment(
                [center + Vec2::new(-r * 0.66, -r * 0.46), center + Vec2::new(r * 0.66, -r * 0.46)],
                t_stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.26, -r * 0.46), center + Vec2::new(-r * 0.20, -r * 0.74)],
                t_stroke,
            );
            painter.line_segment(
                [center + Vec2::new(-r * 0.20, -r * 0.74), center + Vec2::new(r * 0.20, -r * 0.74)],
                t_stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r * 0.20, -r * 0.74), center + Vec2::new(r * 0.26, -r * 0.46)],
                t_stroke,
            );
            // Bin body
            let tl = center + Vec2::new(-r * 0.50, -r * 0.46);
            let tr = center + Vec2::new(r * 0.50, -r * 0.46);
            let bl = center + Vec2::new(-r * 0.38, r * 0.72);
            let br = center + Vec2::new(r * 0.38, r * 0.72);
            painter.line_segment([tl, bl], t_stroke);
            painter.line_segment([bl, br], t_stroke);
            painter.line_segment([br, tr], t_stroke);
            painter.line_segment(
                [center + Vec2::new(-r * 0.16, -r * 0.18), center + Vec2::new(-r * 0.14, r * 0.44)],
                t_stroke,
            );
            painter.line_segment(
                [center + Vec2::new(r * 0.16, -r * 0.18), center + Vec2::new(r * 0.14, r * 0.44)],
                t_stroke,
            );
        }
        IconKind::Warning => {
            let w_stroke = Stroke::new((size * 0.11).clamp(1.3, 2.2), color);
            let top = center + Vec2::new(0.0, -r * 0.74);
            let bl = center + Vec2::new(-r * 0.78, r * 0.66);
            let br = center + Vec2::new(r * 0.78, r * 0.66);
            painter.line_segment([top, br], w_stroke);
            painter.line_segment([br, bl], w_stroke);
            painter.line_segment([bl, top], w_stroke);
            painter.line_segment(
                [center + Vec2::new(0.0, -r * 0.26), center + Vec2::new(0.0, r * 0.18)],
                w_stroke,
            );
            painter.circle_filled(center + Vec2::new(0.0, r * 0.42), (r * 0.11).max(1.2), color);
        }
        IconKind::Check => {
            let c_stroke = Stroke::new((size * 0.13).clamp(1.4, 2.4), color);
            let p0 = center + Vec2::new(-r * 0.54, r * 0.04);
            let p1 = center + Vec2::new(-r * 0.12, r * 0.48);
            let p2 = center + Vec2::new(r * 0.58, -r * 0.42);
            painter.line_segment([p0, p1], c_stroke);
            painter.line_segment([p1, p2], c_stroke);
        }
        IconKind::Reset => {
            let arc_r = r * 0.64;
            let segs = 12;
            for i in 0..segs {
                let a0 = std::f32::consts::PI + 0.3 - (i as f32) * 4.7 / (segs as f32);
                let a1 = std::f32::consts::PI + 0.3 - ((i + 1) as f32) * 4.7 / (segs as f32);
                let p0 = center + Vec2::new(a0.cos() * arc_r, a0.sin() * arc_r);
                let p1 = center + Vec2::new(a1.cos() * arc_r, a1.sin() * arc_r);
                painter.line_segment([p0, p1], stroke);
            }
            let tip = center + Vec2::new(-arc_r * 0.96, -arc_r * 0.24);
            painter.line_segment([tip, tip + Vec2::new(r * 0.36, -r * 0.14)], stroke);
            painter.line_segment([tip, tip + Vec2::new(r * 0.04, -r * 0.38)], stroke);
        }
        IconKind::Eye | IconKind::EyeOff => {
            let hw = r * 0.85;
            let hh = r * 0.48;
            let left = center + Vec2::new(-hw, 0.0);
            let right = center + Vec2::new(hw, 0.0);
            let top = center + Vec2::new(0.0, -hh);
            let bot = center + Vec2::new(0.0, hh);
            painter.line_segment([left, top], stroke);
            painter.line_segment([top, right], stroke);
            painter.line_segment([right, bot], stroke);
            painter.line_segment([bot, left], stroke);
            painter.circle_filled(center, r * 0.22, color);
            if kind == IconKind::EyeOff {
                painter.line_segment(
                    [center + Vec2::new(-r * 0.68, r * 0.68), center + Vec2::new(r * 0.68, -r * 0.68)],
                    stroke,
                );
            }
        }
    }
}

/// Pill button with optional vector icon, readable 14.5pt typography, and crisp hover border.
pub fn icon_pill_button(
    ui: &mut Ui,
    icon: Option<IconKind>,
    label: &str,
    fill: Color32,
    text_col: Color32,
    border_col: Color32,
    size: Vec2,
) -> Response {
    let desired_w = if size.x > 0.0 {
        size.x
    } else {
        ui.available_width()
    };
    let (rect, response) = ui.allocate_exact_size(Vec2::new(desired_w, size.y), Sense::click());

    if ui.is_rect_visible(rect) {
        let enabled = ui.is_enabled();
        let bg = if !enabled {
            WELL_BG
        } else if response.is_pointer_button_down_on() {
            ACCENT
        } else if response.hovered() && fill == ACCENT {
            ACCENT_BRIGHT
        } else if response.hovered()
            && fill != Color32::TRANSPARENT
            && fill != LED_RED
            && fill != LED_AMBER
        {
            CTRL_HOVER
        } else {
            fill
        };
        let fg = if !enabled { INK_MUTED } else { text_col };
        let b_col = if response.hovered() && enabled && fill != ACCENT && fill != LED_RED {
            ACCENT_BRIGHT
        } else {
            border_col
        };

        let p = ui.painter();
        if bg != Color32::TRANSPARENT {
            p.rect_filled(rect, CornerRadius::same(5), bg);
        }
        // Only ghost/transparent buttons (e.g. topbar Connect & Test Camera) keep an outer stroke;
        // filled buttons use flat tonal elevation with zero repetitive round strokes.
        if enabled && fill == Color32::TRANSPARENT {
            p.rect_stroke(
                rect,
                CornerRadius::same(5),
                Stroke::new(1.0_f32, b_col),
                StrokeKind::Inside,
            );
        }

        let font = FontId::proportional(14.5);
        let galley = p.layout_no_wrap(label.to_string(), font, fg);
        let icon_sz = 14.5_f32;
        let gap = if icon.is_some() && !label.is_empty() { 7.0 } else { 0.0 };
        let content_w = if icon.is_some() { icon_sz + gap } else { 0.0 } + galley.size().x;
        let start_x = rect.center().x - content_w * 0.5;

        let clipped = p.with_clip_rect(rect.shrink2(Vec2::new(4.0, 0.0)));
        if let Some(kind) = icon {
            paint_icon(
                &clipped,
                Pos2::new(start_x + icon_sz * 0.5, rect.center().y),
                icon_sz,
                kind,
                fg,
            );
        }
        if !label.is_empty() {
            let text_x = start_x + if icon.is_some() { icon_sz + gap } else { 0.0 };
            let text_pos = Pos2::new(text_x, rect.center().y - galley.size().y * 0.5);
            clipped.galley(text_pos, galley, fg);
        }
    }

    response
}

/// Exact-fit 3-way segmented tab bar with clean single representation (text-only) & Crimson active pill.
pub fn segmented_tabs_3<T: Copy + PartialEq>(
    ui: &mut Ui,
    current: &mut T,
    width: f32,
    items: [(T, &str); 3],
) {
    let total_w = width.max(240.0);
    let total_h = 38.0_f32;
    let (track_rect, _) = ui.allocate_exact_size(Vec2::new(total_w, total_h), Sense::hover());

    ui.painter()
        .rect_filled(track_rect, CornerRadius::same(5), WELL_BG);

    let pad = 3.0_f32;
    let gap = 3.0_f32;
    let inner = track_rect.shrink(pad);
    let seg_w = ((inner.width() - gap * 2.0) / 3.0).max(70.0);

    for (idx, (val, label)) in items.into_iter().enumerate() {
        let left = inner.left() + (idx as f32) * (seg_w + gap);
        let right = if idx == 2 { inner.right() } else { left + seg_w };
        let seg_rect = Rect::from_min_max(Pos2::new(left, inner.top()), Pos2::new(right, inner.bottom()));
        let id = ui.id().with(("seg_tab_3", idx));
        let resp = ui.interact(seg_rect, id, Sense::click());
        if resp.clicked() {
            *current = val;
        }

        if ui.is_rect_visible(seg_rect) {
            let active = *current == val;
            let bg = if active {
                ACCENT
            } else if resp.hovered() {
                CTRL_BG
            } else {
                Color32::TRANSPARENT
            };
            let fg = if active {
                Color32::WHITE
            } else if resp.hovered() {
                INK_PRIMARY
            } else {
                INK_SECONDARY
            };

            let p = ui.painter();
            if bg != Color32::TRANSPARENT {
                p.rect_filled(seg_rect, CornerRadius::same(4), bg);
            }

            let clipped = p.with_clip_rect(seg_rect.shrink2(Vec2::new(4.0, 0.0)));
            let font = FontId::proportional(14.0);
            let galley = clipped.layout_no_wrap(label.to_string(), font, fg);
            clipped.galley(
                Pos2::new(
                    seg_rect.center().x - galley.size().x * 0.5,
                    seg_rect.center().y - galley.size().y * 0.5,
                ),
                galley,
                fg,
            );
        }
    }
}

/// Interactive full-band collapsible section header with rounded hover pill between dividers.
pub fn collapsible_section_header(
    ui: &mut Ui,
    icon: IconKind,
    title: &str,
    open: &mut bool,
) {
    let w = ui.available_width();
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(w, 46.0), Sense::click());
    if resp.clicked() {
        *open = !*open;
    }

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hover_t = ui.ctx().animate_bool_with_time(resp.id, resp.hovered(), 0.11);
        if hover_t > 0.001 {
            let hover_bg = Color32::from_rgba_unmultiplied(
                CTRL_BG.r(),
                CTRL_BG.g(),
                CTRL_BG.b(),
                (hover_t * 255.0).round() as u8,
            );
            p.rect_filled(
                rect.shrink2(Vec2::new(0.0, 2.0)),
                CornerRadius::same(8),
                hover_bg,
            );
        }
        paint_icon(
            p,
            Pos2::new(rect.left() + 14.0, rect.center().y),
            16.0,
            icon,
            if *open { ACCENT_BRIGHT } else { INK_MUTED },
        );
        p.text(
            Pos2::new(rect.left() + 32.0, rect.center().y),
            Align2::LEFT_CENTER,
            title,
            FontId::proportional(15.5),
            INK_PRIMARY,
        );
        paint_icon(
            p,
            Pos2::new(rect.right() - 14.0, rect.center().y),
            13.0,
            if *open {
                IconKind::ChevronDown
            } else {
                IconKind::ChevronRight
            },
            if resp.hovered() { INK_PRIMARY } else { INK_SECONDARY },
        );
    }
}

/// Pill toggle switch styled in PirateCam Crimson Red & Pure White.
pub fn toggle_switch(ui: &mut Ui, on: &mut bool) -> Response {
    let size = Vec2::new(42.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(size, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    if ui.is_rect_visible(rect) {
        let how_on = ui.ctx().animate_bool_responsive(response.id, *on);
        let track_col = if *on { ACCENT } else { Color32::from_rgb(52, 52, 60) };
        let knob_x = egui::lerp((rect.left() + 12.0)..=(rect.right() - 12.0), how_on);
        let p = ui.painter();
        p.rect_filled(rect, CornerRadius::same(12), track_col);
        p.circle_filled(Pos2::new(knob_x, rect.center().y), 9.0, Color32::WHITE);
    }
    response
}

/// Selectable radio row card for Camera Lenses list, sized for comfortable 14.5pt/12.5pt reading.
pub fn radio_lens_row(ui: &mut Ui, selected: bool, label: &str, hw_summary: Option<&str>) -> Response {
    let row_h = if hw_summary.is_some() { 56.0 } else { 40.0 };
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), row_h), Sense::click());

    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let bg = if selected {
            ACCENT_SUBTLE
        } else if response.hovered() {
            CTRL_BG
        } else {
            WELL_BG
        };
        p.rect_filled(rect, CornerRadius::same(5), bg);
        if selected {
            p.rect_filled(
                Rect::from_min_max(
                    Pos2::new(rect.left() + 1.0, rect.top() + 8.0),
                    Pos2::new(rect.left() + 4.0, rect.bottom() - 8.0),
                ),
                CornerRadius::same(2),
                ACCENT_BRIGHT,
            );
        }

        let radio_center = Pos2::new(rect.left() + 20.0, rect.center().y);
        if selected {
            p.circle_filled(radio_center, 8.0, ACCENT_BRIGHT);
            p.circle_filled(radio_center, 3.2, Color32::WHITE);
        } else {
            p.circle_stroke(radio_center, 7.5, Stroke::new(1.5_f32, INK_MUTED));
        }

        let clipped = p.with_clip_rect(rect.shrink2(Vec2::new(8.0, 0.0)));
        let text_x = rect.left() + 38.0;
        if let Some(sub) = hw_summary {
            clipped.text(
                Pos2::new(text_x, rect.top() + 9.0),
                Align2::LEFT_TOP,
                label,
                FontId::proportional(14.5),
                if selected { INK_PRIMARY } else { INK_SECONDARY },
            );
            clipped.text(
                Pos2::new(text_x, rect.top() + 31.0),
                Align2::LEFT_TOP,
                sub,
                FontId::monospace(12.0),
                INK_MUTED,
            );
        } else {
            clipped.text(
                Pos2::new(text_x, rect.center().y),
                Align2::LEFT_CENTER,
                label,
                FontId::proportional(14.5),
                if selected { INK_PRIMARY } else { INK_SECONDARY },
            );
        }
    }
    response
}

/// Custom PirateCam crimson progress slider (f32).
pub fn crimson_slider_f32(
    ui: &mut Ui,
    value: &mut f32,
    range: RangeInclusive<f32>,
    logarithmic: bool,
) -> Response {
    let min = *range.start();
    let max = *range.end();
    let w = ui.available_width().max(80.0);
    let (rect, mut response) = ui.allocate_exact_size(Vec2::new(w, 26.0), Sense::click_and_drag());

    let track_left = rect.left() + 9.0;
    let track_right = (rect.right() - 9.0).max(track_left + 8.0);
    let track_w = track_right - track_left;

    let to_t = |v: f32| -> f32 {
        let clamped = v.clamp(min, max);
        if (max - min).abs() < f32::EPSILON {
            return 0.0;
        }
        if logarithmic && min > 0.0 && max > min {
            ((clamped.ln() - min.ln()) / (max.ln() - min.ln())).clamp(0.0, 1.0)
        } else {
            ((clamped - min) / (max - min)).clamp(0.0, 1.0)
        }
    };
    let from_t = |t: f32| -> f32 {
        let t = t.clamp(0.0, 1.0);
        if logarithmic && min > 0.0 && max > min {
            (min.ln() + t * (max.ln() - min.ln())).exp().clamp(min, max)
        } else {
            (min + t * (max - min)).clamp(min, max)
        }
    };

    if (response.dragged() || response.clicked()) && response.interact_pointer_pos().is_some() {
        let px = response.interact_pointer_pos().unwrap().x;
        let new_t = ((px - track_left) / track_w).clamp(0.0, 1.0);
        let new_v = from_t(new_t);
        if (new_v - *value).abs() > 1e-4 {
            *value = new_v;
            response.mark_changed();
        }
    }

    if ui.is_rect_visible(rect) {
        let t = to_t(*value);
        let cy = rect.center().y;
        let knob_x = track_left + t * track_w;
        let p = ui.painter();

        let track_rect = Rect::from_min_max(Pos2::new(track_left, cy - 3.0), Pos2::new(track_right, cy + 3.0));
        p.rect_filled(track_rect, CornerRadius::same(3), HAIRLINE);

        let fill_rect = Rect::from_min_max(
            Pos2::new(track_left, cy - 3.0),
            Pos2::new(knob_x.max(track_left + 3.0), cy + 3.0),
        );
        p.rect_filled(fill_rect, CornerRadius::same(3), ACCENT);

        if response.hovered() || response.dragged() {
            p.circle_filled(Pos2::new(knob_x, cy), 11.5, Color32::from_rgba_unmultiplied(239, 68, 68, 70));
        }
        p.circle_filled(Pos2::new(knob_x, cy), 8.0, Color32::WHITE);
        p.circle_stroke(Pos2::new(knob_x, cy), 8.0, Stroke::new(1.5_f32, ACCENT_BRIGHT));
    }
    response
}

/// Custom PirateCam crimson progress slider (u32 wrapper).
pub fn crimson_slider_u32(
    ui: &mut Ui,
    value: &mut u32,
    range: RangeInclusive<u32>,
    logarithmic: bool,
) -> Response {
    let mut f = *value as f32;
    let resp = crimson_slider_f32(ui, &mut f, (*range.start() as f32)..=(*range.end() as f32), logarithmic);
    if resp.changed() {
        *value = f.round() as u32;
    }
    resp
}

/// Paints a sleek frameless Windows caption button (`—`, `□` / restore, `×`) with smooth hover transition.
pub fn window_caption_button(
    ui: &mut Ui,
    kind: CaptionButton,
    maximized: bool,
    height: f32,
) -> Response {
    let (rect, resp) = ui.allocate_exact_size(Vec2::new(48.0, height), Sense::click());
    if ui.is_rect_visible(rect) {
        let p = ui.painter();
        let hovered = resp.hovered();
        let hover_t = ui.ctx().animate_bool_with_time(resp.id, hovered, 0.14);
        if hover_t > 0.001 {
            let target_bg = if kind == CaptionButton::Close {
                ACCENT
            } else {
                CTRL_HOVER
            };
            let bg = Color32::from_rgba_unmultiplied(
                target_bg.r(),
                target_bg.g(),
                target_bg.b(),
                (hover_t * 255.0).round() as u8,
            );
            // Stop 1px above the bottom divider so the hairline stays crisp & continuous
            let fill_rect = Rect::from_min_max(
                rect.min,
                Pos2::new(rect.right(), (rect.bottom() - 1.0).max(rect.top())),
            );
            p.rect_filled(fill_rect, CornerRadius::ZERO, bg);
        }
        let fg = Color32::from_rgb(
            egui::lerp(INK_SECONDARY.r() as f32..=INK_PRIMARY.r() as f32, hover_t).round() as u8,
            egui::lerp(INK_SECONDARY.g() as f32..=INK_PRIMARY.g() as f32, hover_t).round() as u8,
            egui::lerp(INK_SECONDARY.b() as f32..=INK_PRIMARY.b() as f32, hover_t).round() as u8,
        );
        let c = Pos2::new(rect.center().x, rect.center().y - 0.5);
        let stroke = Stroke::new(1.3_f32, fg);
        match kind {
            CaptionButton::Tray => {
                // Downward arrow into clean tray bracket
                p.line_segment([Pos2::new(c.x, c.y - 4.5), Pos2::new(c.x, c.y + 1.5)], stroke);
                p.line_segment([Pos2::new(c.x - 3.0, c.y - 1.5), Pos2::new(c.x, c.y + 1.5)], stroke);
                p.line_segment([Pos2::new(c.x + 3.0, c.y - 1.5), Pos2::new(c.x, c.y + 1.5)], stroke);
                p.line_segment([Pos2::new(c.x - 5.0, c.y + 2.5), Pos2::new(c.x - 5.0, c.y + 4.5)], stroke);
                p.line_segment([Pos2::new(c.x - 5.0, c.y + 4.5), Pos2::new(c.x + 5.0, c.y + 4.5)], stroke);
                p.line_segment([Pos2::new(c.x + 5.0, c.y + 4.5), Pos2::new(c.x + 5.0, c.y + 2.5)], stroke);
            }
            CaptionButton::Minimize => {
                p.line_segment([Pos2::new(c.x - 5.5, c.y), Pos2::new(c.x + 5.5, c.y)], stroke);
            }
            CaptionButton::Maximize => {
                if maximized {
                    let front = Rect::from_center_size(c + Vec2::new(-1.5, 1.5), Vec2::splat(8.5));
                    let back = Rect::from_center_size(c + Vec2::new(1.5, -1.5), Vec2::splat(8.5));
                    p.line_segment([back.left_top(), back.right_top()], stroke);
                    p.line_segment([back.right_top(), back.right_bottom()], stroke);
                    p.rect_stroke(front, CornerRadius::ZERO, stroke, StrokeKind::Middle);
                } else {
                    let sq = Rect::from_center_size(c, Vec2::splat(10.0));
                    p.rect_stroke(sq, CornerRadius::ZERO, stroke, StrokeKind::Middle);
                }
            }
            CaptionButton::Close => {
                let d = 5.0_f32;
                p.line_segment([c + Vec2::new(-d, -d), c + Vec2::new(d, d)], stroke);
                p.line_segment([c + Vec2::new(-d, d), c + Vec2::new(d, -d)], stroke);
            }
        }
    }
    resp
}

fn add_smooth_wave_mesh(
    painter: &Painter,
    crest_pts: &[Pos2],
    bottom_y: f32,
    top_col: Color32,
    bot_col: Color32,
) {
    if crest_pts.len() < 2 {
        return;
    }
    let mut mesh = egui::epaint::Mesh::default();
    let n = crest_pts.len();
    mesh.vertices.reserve(n * 2);
    mesh.indices.reserve((n - 1) * 6);
    for &pt in crest_pts {
        mesh.vertices.push(egui::epaint::Vertex {
            pos: pt,
            uv: egui::epaint::WHITE_UV,
            color: top_col,
        });
        mesh.vertices.push(egui::epaint::Vertex {
            pos: Pos2::new(pt.x, bottom_y),
            uv: egui::epaint::WHITE_UV,
            color: bot_col,
        });
    }
    for i in 0..(n - 1) {
        let base = (i * 2) as u32;
        mesh.indices.extend_from_slice(&[
            base,
            base + 2,
            base + 1,
            base + 1,
            base + 2,
            base + 3,
        ]);
    }
    painter.add(Shape::mesh(mesh));
}

/// Paints the centered No Signal camera icon & caption overlay with smooth opacity in [0.0, 1.0].
pub fn paint_no_signal_overlay(painter: &Painter, rect: Rect, subtitle: &str, alpha: f32) {
    let a = alpha.clamp(0.0, 1.0);
    if a <= 0.005 {
        return;
    }
    let scale_alpha = |col: Color32| {
        Color32::from_rgba_unmultiplied(
            col.r(),
            col.g(),
            col.b(),
            ((col.a() as f32) * a).round() as u8,
        )
    };
    let c = rect.center();
    let has_sub = !subtitle.is_empty();
    let icon_y = if has_sub { c.y - 32.0 } else { c.y - 20.0 };
    let title_y = if has_sub { c.y + 12.0 } else { c.y + 24.0 };
    paint_icon(
        painter,
        Pos2::new(c.x, icon_y),
        52.0,
        IconKind::VideoCamLarge,
        scale_alpha(INK_MUTED),
    );
    painter.text(
        Pos2::new(c.x, title_y),
        Align2::CENTER_CENTER,
        "No Signal",
        FontId::proportional(22.0),
        scale_alpha(INK_PRIMARY),
    );
    if has_sub {
        let max_w = (rect.width() - 48.0).clamp(180.0, 540.0);
        let mut job = egui::text::LayoutJob::single_section(
            subtitle.to_string(),
            egui::TextFormat {
                font_id: FontId::proportional(14.0),
                color: scale_alpha(INK_SECONDARY),
                ..Default::default()
            },
        );
        job.wrap.max_width = max_w;
        job.halign = Align::Center;
        let galley = painter.fonts(|f| f.layout_job(job));
        let top_left = Pos2::new(c.x - galley.rect.center().x, c.y + 34.0);
        painter.galley(top_left, galley, Color32::TRANSPARENT);
    }
}

/// Paints the Obsidian & Pirate Crimson wave backdrop when viewfinder has no signal.
pub fn paint_no_signal_backdrop(painter: &Painter, rect: Rect, subtitle: &str) {
    painter.rect_filled(rect, CornerRadius::ZERO, WELL_BG);

    let w = rect.width().max(1.0);
    let h = rect.height().max(1.0);
    let segs = ((w / 3.0).round() as usize).clamp(160, 420);
    let mut wave1 = Vec::with_capacity(segs + 1);
    let mut wave2 = Vec::with_capacity(segs + 1);

    for i in 0..=segs {
        let t = (i as f32) / (segs as f32);
        let x = rect.left() + t * w;
        let y1 = rect.bottom() - h * (0.27 + 0.12 * (t * 3.5 + 0.35).sin() + 0.06 * t);
        let y2 = rect.bottom() - h * (0.14 + 0.095 * (t * 4.1 + 2.0).cos());
        wave1.push(Pos2::new(x, y1));
        wave2.push(Pos2::new(x, y2));
    }

    // Silky contiguous triangle-strip meshes (zero vertical seams or vertex corners)
    add_smooth_wave_mesh(
        painter,
        &wave1,
        rect.bottom(),
        Color32::from_rgba_unmultiplied(220, 38, 38, 60),
        Color32::from_rgba_unmultiplied(72, 10, 14, 115),
    );
    painter.add(Shape::line(
        wave1,
        Stroke::new(1.4_f32, Color32::from_rgba_unmultiplied(239, 68, 68, 110)),
    ));

    add_smooth_wave_mesh(
        painter,
        &wave2,
        rect.bottom(),
        Color32::from_rgba_unmultiplied(255, 255, 255, 24),
        Color32::from_rgba_unmultiplied(18, 18, 22, 72),
    );
    painter.add(Shape::line(
        wave2,
        Stroke::new(1.1_f32, Color32::from_rgba_unmultiplied(255, 255, 255, 52)),
    ));

    paint_no_signal_overlay(painter, rect, subtitle, 1.0);
}
