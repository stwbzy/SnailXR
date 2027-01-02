//! Pure visionOS dark-mode spatial glass primitives for Quest UI surfaces.
//!
//! Designed to be self-contained and decoupled from upstream theme/goo painters
//! so merges from `upstream/main` remain clean while every migrated Quest
//! surface shares one cohesive Apple-inspired smoked glass language.

use crate::canvas::Canvas;
use crate::color::Color;
use crate::geom::{Point, Rect};
use crate::paint::{Gradient, GradientKind, GradientStop};

// ------------------------------------------------------------------ Material & Ink Tokens

/// Backdrop material mode for visionOS surfaces (`Solid` = Sin blur, `Frosted` = Con blur).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum GlassMode {
    #[default]
    Solid,
    Frosted,
}

impl From<bool> for GlassMode {
    fn from(blur: bool) -> Self {
        if blur {
            Self::Frosted
        } else {
            Self::Solid
        }
    }
}

/// Primary calm smoked dark glass window gradient matching Prototype v2.
pub const GLASS_TOP: Color = Color::rgba(30, 33, 40, 226);
pub const GLASS_BOTTOM: Color = Color::rgba(19, 21, 26, 236);

/// Translucent frosted glass fill when GPU backdrop blur is enabled.
pub const GLASS_FROSTED_TOP: Color = Color::rgba(38, 42, 52, 138);
pub const GLASS_FROSTED_BOTTOM: Color = Color::rgba(20, 23, 30, 164);

/// Slightly denser smoked glass for detached floating ornaments.
pub const ORNAMENT_TOP: Color = Color::rgba(34, 37, 45, 234);
pub const ORNAMENT_BOTTOM: Color = Color::rgba(22, 24, 30, 242);

/// Translucent ornament fill when GPU backdrop blur is enabled.
pub const ORNAMENT_FROSTED_TOP: Color = Color::rgba(44, 48, 58, 152);
pub const ORNAMENT_FROSTED_BOTTOM: Color = Color::rgba(24, 27, 34, 174);

/// Recessed slider well and crisp luminous slider fill tokens.
pub const SLIDER_WELL_TOP: Color = Color::rgba(15, 17, 22, 216);
pub const SLIDER_WELL_BOTTOM: Color = Color::rgba(22, 24, 30, 224);
pub const SLIDER_WELL_FROSTED_TOP: Color = Color::rgba(18, 20, 26, 128);
pub const SLIDER_WELL_FROSTED_BOTTOM: Color = Color::rgba(26, 29, 36, 146);
pub const SLIDER_FILL: Color = Color::rgba(252, 252, 255, 240);

/// Grouped inner card and interactive control fills.
pub const CARD_BG: Color = Color::rgba(255, 255, 255, 17);
pub const CARD_HOVER: Color = Color::rgba(255, 255, 255, 30);
pub const CARD_ACTIVE: Color = Color::rgba(255, 255, 255, 44);
pub const PILL_TRACK: Color = Color::rgba(0, 0, 0, 66);
pub const PILL_SELECTED: Color = Color::rgba(245, 245, 247, 242);
pub const TAB_SELECTED: Color = Color::rgba(255, 255, 255, 54);
pub const HAIRLINE: Color = Color::rgba(255, 255, 255, 23);

/// Crisp 1 px glass rim and subtle top catch-light edge.
pub const RIM_BORDER: Color = Color::rgba(255, 255, 255, 32);
pub const RIM_TOP: Color = Color::rgba(255, 255, 255, 58);
pub const RIM_BOTTOM: Color = Color::rgba(255, 255, 255, 13);

/// Three-tier dark vibrancy ink hierarchy.
pub const INK_1: Color = Color::rgb(245, 245, 247);
pub const INK_2: Color = Color::rgba(235, 235, 245, 174);
pub const INK_3: Color = Color::rgba(235, 235, 245, 118);
pub const INK_DARK: Color = Color::rgb(17, 19, 24);

/// Apple dark-mode semantic system palette (used sparingly for active/status cues).
pub const GREEN: Color = Color::rgb(48, 209, 88);
pub const BLUE: Color = Color::rgb(10, 132, 255);
pub const ORANGE: Color = Color::rgb(255, 159, 10);
pub const RED: Color = Color::rgb(255, 69, 58);

// ------------------------------------------------------------------ Keycap State

/// Visual state of a single keycap on the virtual keyboard.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum KeyVisual {
    #[default]
    Normal,
    Modifier,
    Hovered,
    ModifierHovered,
    Pressed,
    Latched,
    LatchedHovered,
    Danger,
    DangerHovered,
}

// ------------------------------------------------------------------ Helpers

fn vertical_gradient(rect: Rect, top: Color, bottom: Color) -> Gradient {
    Gradient::linear(
        Point::new(rect.x, rect.y),
        Point::new(rect.x, rect.bottom()),
        &[top, bottom],
    )
}

fn specular_rim(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    top_alpha: u8,
    mid_alpha: u8,
    bot_alpha: u8,
) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    let side_alpha = ((u16::from(mid_alpha) + u16::from(bot_alpha)) / 2) as u8;
    let outer_paint = Gradient::new(
        GradientKind::Linear {
            from: Point::new(rect.x, rect.y),
            to: Point::new(rect.x, rect.bottom()),
        },
        &[
            GradientStop::new(0.00, Color::rgba(255, 255, 255, top_alpha)),
            GradientStop::new(0.24, Color::rgba(255, 255, 255, mid_alpha)),
            GradientStop::new(0.60, Color::rgba(255, 255, 255, side_alpha)),
            GradientStop::new(1.00, Color::rgba(255, 255, 255, bot_alpha)),
        ],
    );
    canvas.stroke_rounded_rect_paint(rect, radius, 1.0, outer_paint);

    let inner = rect.inset(1.0);
    if !inner.is_empty() && inner.h >= 8.0 {
        let inner_r = (radius - 1.0).max(0.0);
        let bevel_top = (top_alpha / 3).max(10);
        let bevel_mid = (top_alpha / 8).max(3);
        let inner_paint = Gradient::new(
            GradientKind::Linear {
                from: Point::new(inner.x, inner.y),
                to: Point::new(inner.x, inner.bottom()),
            },
            &[
                GradientStop::new(0.00, Color::rgba(255, 255, 255, bevel_top)),
                GradientStop::new(0.14, Color::rgba(255, 255, 255, bevel_mid)),
                GradientStop::new(0.26, Color::rgba(255, 255, 255, 0)),
            ],
        );
        canvas.stroke_rounded_rect_paint(inner, inner_r, 1.0, inner_paint);
    }
}

fn draw_glass_surface(canvas: &mut Canvas, rect: Rect, radius: f32, top: Color, bottom: Color) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    canvas.fill_rounded_rect_paint(rect, radius, vertical_gradient(rect, top, bottom));
    // Ultra-subtle internal top specular wash so smoked dark surfaces read as curved glass.
    let wash = Gradient::new(
        GradientKind::Linear {
            from: Point::new(rect.x, rect.y),
            to: Point::new(rect.x, rect.bottom()),
        },
        &[
            GradientStop::new(0.00, Color::rgba(255, 255, 255, 10)),
            GradientStop::new(0.18, Color::rgba(255, 255, 255, 4)),
            GradientStop::new(0.38, Color::rgba(255, 255, 255, 0)),
        ],
    );
    canvas.fill_rounded_rect_paint(rect, radius, wash);
    // Smooth 360-degree top-lit curved corner specular rim fading cleanly along bottom.
    specular_rim(canvas, rect, radius, 78, 30, 12);
}

/// Returns `rect` inset by `1.5 px` on active pointer-down (~96–97% scale), clamped safely.
pub fn press_inset(rect: Rect, pressed: bool) -> Rect {
    if !pressed || rect.w <= 6.0 || rect.h <= 6.0 {
        return rect;
    }
    let d = 1.5_f32
        .min((rect.w - 3.0) * 0.25)
        .min((rect.h - 3.0) * 0.25);
    rect.inset(d.max(0.0))
}

// ------------------------------------------------------------------ Primitives

/// Soft ambient spatial shadow beneath elevated glass surfaces (safe when margin allows).
pub fn drop_shadow(canvas: &mut Canvas, rect: Rect, radius: f32, spread: f32) {
    if rect.is_empty() || spread <= 0.0 {
        return;
    }
    let layers = [
        (spread * 0.85, 8.0, 10_u8),
        (spread * 0.50, 5.0, 16_u8),
        (spread * 0.22, 2.0, 24_u8),
    ];
    for (pad, dy, alpha) in layers {
        let shadow_r = Rect::new(
            rect.x - pad,
            rect.y - pad * 0.5 + dy,
            rect.w + pad * 2.0,
            rect.h + pad * 1.5,
        );
        let max_r = shadow_r.w.min(shadow_r.h) * 0.5;
        canvas.fill_rounded_rect(
            shadow_r,
            (radius + pad).min(max_r),
            Color::rgba(0, 0, 0, alpha),
        );
    }
}

/// Calm smoked dark spatial glass window (`GlassMode::Solid` default or `Frosted`).
pub fn glass_window_mode(canvas: &mut Canvas, rect: Rect, radius: f32, mode: GlassMode) {
    let (top, bottom) = match mode {
        GlassMode::Solid => (GLASS_TOP, GLASS_BOTTOM),
        GlassMode::Frosted => (GLASS_FROSTED_TOP, GLASS_FROSTED_BOTTOM),
    };
    draw_glass_surface(canvas, rect, radius, top, bottom);
}

/// Calm smoked dark spatial glass window matching Prototype v2.
pub fn glass_window(canvas: &mut Canvas, rect: Rect, radius: f32) {
    glass_window_mode(canvas, rect, radius, GlassMode::Solid);
}

/// Slightly denser smoked dark glass for detached floating ornaments.
pub fn glass_ornament_mode(canvas: &mut Canvas, rect: Rect, radius: f32, mode: GlassMode) {
    let (top, bottom) = match mode {
        GlassMode::Solid => (ORNAMENT_TOP, ORNAMENT_BOTTOM),
        GlassMode::Frosted => (ORNAMENT_FROSTED_TOP, ORNAMENT_FROSTED_BOTTOM),
    };
    draw_glass_surface(canvas, rect, radius, top, bottom);
}

/// Slightly denser smoked dark glass for detached floating ornaments.
pub fn glass_ornament(canvas: &mut Canvas, rect: Rect, radius: f32) {
    glass_ornament_mode(canvas, rect, radius, GlassMode::Solid);
}

/// Calm flat inner card inside a glass window with curved top-lit rim.
pub fn glass_card(canvas: &mut Canvas, rect: Rect, radius: f32) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    canvas.fill_rounded_rect(rect, radius, CARD_BG);
    specular_rim(canvas, rect, radius, 42, 18, 8);
}

/// Capsule/pill button or segmented option chip; returns recommended foreground ink color.
pub fn pill(canvas: &mut Canvas, rect: Rect, selected: bool, hovered: bool) -> Color {
    if rect.is_empty() {
        return INK_1;
    }
    let radius = rect.h * 0.5;
    if selected {
        let fill = if hovered { Color::WHITE } else { PILL_SELECTED };
        canvas.fill_rounded_rect(rect, radius, fill);
        INK_DARK
    } else if hovered {
        canvas.fill_rounded_rect(rect, radius, CARD_HOVER);
        specular_rim(canvas, rect, radius, 68, 26, 9);
        INK_1
    } else {
        canvas.fill_rounded_rect(rect, radius, CARD_BG);
        specular_rim(canvas, rect, radius, 44, 18, 7);
        INK_2
    }
}

/// Semantic tinted pill (e.g. active Send / VRC share); returns foreground ink color.
pub fn accent_pill(canvas: &mut Canvas, rect: Rect, accent: Color, hovered: bool) -> Color {
    if rect.is_empty() {
        return Color::WHITE;
    }
    let radius = rect.h * 0.5;
    canvas.fill_rounded_rect(rect, radius, accent);
    if hovered {
        canvas.fill_rounded_rect(rect, radius, Color::rgba(255, 255, 255, 32));
    }
    Color::WHITE
}

/// Elevated dark-glass keycap; returns recommended label/icon ink color.
pub fn keycap(canvas: &mut Canvas, rect: Rect, radius: f32, visual: KeyVisual) -> Color {
    if rect.is_empty() {
        return INK_1;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    match visual {
        KeyVisual::Pressed => {
            let pressed = press_inset(rect, true);
            let pr = (radius - 1.5).max(0.0);
            canvas.fill_rounded_rect(pressed, pr, BLUE);
            specular_rim(canvas, pressed, pr, 180, 82, 34);
            Color::WHITE
        }
        KeyVisual::LatchedHovered => {
            canvas.fill_rounded_rect(rect, radius, Color::WHITE);
            specular_rim(canvas, rect, radius, 255, 210, 140);
            INK_DARK
        }
        KeyVisual::Latched => {
            canvas.fill_rounded_rect(rect, radius, PILL_SELECTED);
            INK_DARK
        }
        KeyVisual::DangerHovered => {
            canvas.fill_rounded_rect(rect, radius, RED.with_alpha(232));
            specular_rim(canvas, rect, radius, 140, 56, 20);
            Color::WHITE
        }
        KeyVisual::Danger => {
            canvas.fill_rounded_rect(rect, radius, RED.with_alpha(38));
            canvas.stroke_rounded_rect(rect, radius, 1.0, RED.with_alpha(72));
            RED
        }
        KeyVisual::Hovered => {
            canvas.fill_rounded_rect(rect, radius, Color::rgba(255, 255, 255, 76));
            let wash = Gradient::new(
                GradientKind::Linear {
                    from: Point::new(rect.x, rect.y),
                    to: Point::new(rect.x, rect.bottom()),
                },
                &[
                    GradientStop::new(0.00, Color::rgba(255, 255, 255, 22)),
                    GradientStop::new(0.55, Color::rgba(255, 255, 255, 0)),
                ],
            );
            canvas.fill_rounded_rect_paint(rect, radius, wash);
            specular_rim(canvas, rect, radius, 165, 78, 34);
            Color::WHITE
        }
        KeyVisual::ModifierHovered => {
            canvas.fill_rounded_rect(rect, radius, Color::rgba(255, 255, 255, 58));
            specular_rim(canvas, rect, radius, 142, 64, 28);
            Color::WHITE
        }
        KeyVisual::Normal => {
            canvas.fill_rounded_rect(rect, radius, Color::rgba(255, 255, 255, 23));
            specular_rim(canvas, rect, radius, 52, 20, 8);
            INK_1
        }
        KeyVisual::Modifier => {
            canvas.fill_rounded_rect(rect, radius, Color::rgba(255, 255, 255, 12));
            specular_rim(canvas, rect, radius, 36, 14, 6);
            INK_2
        }
    }
}

/// Recessed dark-glass slot for PIN digits or manual IP input with focus/error semantics.
pub fn glass_input_slot(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    active_focus: bool,
    filled: bool,
    error: bool,
) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    let fill = if filled {
        Color::rgba(255, 255, 255, 28)
    } else {
        Color::rgba(12, 14, 20, 196)
    };
    canvas.fill_rounded_rect(rect, radius, fill);
    if error {
        canvas.stroke_rounded_rect(rect, radius, 1.5, RED.with_alpha(220));
    } else if active_focus {
        canvas.stroke_rounded_rect(rect, radius, 1.75, BLUE.with_alpha(230));
        let inner = rect.inset(1.5);
        if !inner.is_empty() {
            specular_rim(canvas, inner, (radius - 1.5).max(0.0), 80, 24, 6);
        }
    } else if filled {
        specular_rim(canvas, rect, radius, 88, 36, 14);
    } else {
        specular_rim(canvas, rect, radius, 48, 20, 8);
    }
}

/// Circular control button; returns recommended icon ink color.
pub fn circle_btn(
    canvas: &mut Canvas,
    center: Point,
    radius: f32,
    primary: bool,
    hovered: bool,
) -> Color {
    if radius <= 0.0 {
        return INK_1;
    }
    let bounds = Rect::new(
        center.x - radius,
        center.y - radius,
        radius * 2.0,
        radius * 2.0,
    );
    if primary {
        let fill = if hovered { Color::WHITE } else { PILL_SELECTED };
        canvas.fill_circle(center, radius, fill);
        INK_DARK
    } else if hovered {
        canvas.fill_circle(center, radius, CARD_HOVER);
        specular_rim(canvas, bounds, radius, 72, 26, 9);
        INK_1
    } else {
        canvas.fill_circle(center, radius, CARD_BG);
        specular_rim(canvas, bounds, radius, 54, 20, 8);
        INK_1
    }
}

/// Bento Control Center glass tile matching Prototype v2 `.bento-tile` with backdrop mode.
pub fn glass_tile_mode(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    active: bool,
    danger_active: bool,
    hovered: bool,
    mode: GlassMode,
) -> Color {
    if rect.is_empty() {
        return INK_1;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    if danger_active {
        let (top, bottom) = match (mode, hovered) {
            (GlassMode::Frosted, true) => {
                (Color::rgba(92, 34, 34, 178), Color::rgba(52, 20, 20, 196))
            }
            (GlassMode::Frosted, false) => {
                (Color::rgba(76, 28, 28, 166), Color::rgba(46, 18, 18, 188))
            }
            (GlassMode::Solid, true) => {
                (Color::rgba(76, 28, 28, 238), Color::rgba(44, 18, 18, 242))
            }
            (GlassMode::Solid, false) => {
                (Color::rgba(64, 24, 24, 236), Color::rgba(44, 18, 18, 242))
            }
        };
        canvas.fill_rounded_rect_paint(rect, radius, vertical_gradient(rect, top, bottom));
        let danger_rim = Gradient::new(
            GradientKind::Linear {
                from: Point::new(rect.x, rect.y),
                to: Point::new(rect.x, rect.bottom()),
            },
            &[
                GradientStop::new(0.00, RED.with_alpha(150)),
                GradientStop::new(0.35, RED.with_alpha(96)),
                GradientStop::new(1.00, RED.with_alpha(52)),
            ],
        );
        canvas.stroke_rounded_rect_paint(rect, radius, 1.0, danger_rim);
        RED
    } else if active {
        let fill = if hovered { Color::WHITE } else { PILL_SELECTED };
        canvas.fill_rounded_rect(rect, radius, fill);
        INK_DARK
    } else if hovered {
        let (top, bottom) = match mode {
            GlassMode::Solid => (Color::rgba(48, 52, 62, 236), Color::rgba(30, 33, 40, 240)),
            GlassMode::Frosted => (Color::rgba(64, 68, 80, 176), Color::rgba(36, 40, 48, 192)),
        };
        draw_glass_surface(canvas, rect, radius, top, bottom);
        INK_1
    } else {
        glass_window_mode(canvas, rect, radius, mode);
        INK_1
    }
}

/// Bento Control Center glass tile matching Prototype v2 `.bento-tile`.
pub fn glass_tile(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    active: bool,
    danger_active: bool,
    hovered: bool,
) -> Color {
    glass_tile_mode(
        canvas,
        rect,
        radius,
        active,
        danger_active,
        hovered,
        GlassMode::Solid,
    )
}

/// Watch muted circle button matching Prototype v2 `.watch-act-btn.is-muted[aria-pressed="true"]`.
pub fn muted_circle_btn(canvas: &mut Canvas, center: Point, radius: f32, hovered: bool) -> Color {
    if radius <= 0.0 {
        return RED;
    }
    let bounds = Rect::new(
        center.x - radius,
        center.y - radius,
        radius * 2.0,
        radius * 2.0,
    );
    let fill = if hovered {
        RED.with_alpha(86)
    } else {
        RED.with_alpha(64)
    };
    canvas.fill_circle(center, radius, fill);
    canvas.stroke_rounded_rect(bounds, radius, 1.0, RED.with_alpha(105));
    RED
}

/// Apple-style toggle switch with smooth animation progress (`0.0..=1.0`), hover, and press states.
pub fn apple_switch_animated(
    canvas: &mut Canvas,
    rect: Rect,
    progress_01: f32,
    hovered: bool,
    pressed: bool,
) {
    if rect.is_empty() {
        return;
    }
    let p = progress_01.clamp(0.0, 1.0);
    let radius = rect.h * 0.5;
    let off_col = if hovered || pressed {
        Color::rgba(255, 255, 255, 56)
    } else {
        Color::rgba(255, 255, 255, 40)
    };
    let on_col = if pressed {
        Color::rgb(42, 190, 79)
    } else {
        GREEN
    };
    let track_col = crate::paint::lerp_color(off_col, on_col, p);
    canvas.fill_rounded_rect(rect, radius, track_col);
    let border_alpha = ((1.0 - p) * 24.0).round() as u8;
    if border_alpha > 0 {
        canvas.stroke_rounded_rect(rect, radius, 1.0, Color::rgba(255, 255, 255, border_alpha));
    }
    let pad = 2.0;
    let knob_r = (rect.h * 0.5 - pad).max(2.0);
    let left_cx = rect.x + pad + knob_r;
    let right_cx = rect.right() - pad - knob_r;
    let cy = rect.center().y;
    if pressed && rect.w > rect.h + 4.0 {
        let stretch = knob_r * 0.35;
        let cx = left_cx + (right_cx - left_cx) * p;
        let half_w = knob_r + stretch;
        let thumb_x0 = (cx - half_w).max(rect.x + pad);
        let thumb_x1 = (cx + half_w).min(rect.right() - pad);
        let thumb_r = Rect::new(
            thumb_x0,
            cy - knob_r,
            (thumb_x1 - thumb_x0).max(knob_r * 2.0),
            knob_r * 2.0,
        );
        let shadow_r = Rect::new(thumb_r.x, thumb_r.y + 1.5, thumb_r.w, thumb_r.h + 1.0);
        canvas.fill_rounded_rect(shadow_r, knob_r, Color::rgba(0, 0, 0, 52));
        canvas.fill_rounded_rect(thumb_r, knob_r, Color::WHITE);
    } else {
        let cx = left_cx + (right_cx - left_cx) * p;
        canvas.fill_circle(
            Point::new(cx, cy + 1.5),
            knob_r + 1.0,
            Color::rgba(0, 0, 0, 48),
        );
        canvas.fill_circle(Point::new(cx, cy), knob_r, Color::WHITE);
    }
}

/// Apple-style toggle switch (`on` uses System Green Dark); returns nothing.
pub fn apple_switch(canvas: &mut Canvas, rect: Rect, on: bool, hovered: bool) {
    apple_switch_animated(canvas, rect, if on { 1.0 } else { 0.0 }, hovered, false);
}

/// Horizontal slider track with optional factory-default marker and circular white thumb.
pub fn slider_track(canvas: &mut Canvas, rect: Rect, value_01: f32, default_01: Option<f32>) {
    slider_track_enabled(canvas, rect, value_01, default_01, true);
}

/// Horizontal visionOS slider track with active/disabled styling.
pub fn slider_track_enabled(
    canvas: &mut Canvas,
    rect: Rect,
    value_01: f32,
    default_01: Option<f32>,
    enabled: bool,
) {
    if rect.is_empty() {
        return;
    }
    let v = value_01.clamp(0.0, 1.0);
    let cy = rect.center().y;
    let rail_h = 6.0_f32.min(rect.h);
    let rail = Rect::new(rect.x, cy - rail_h * 0.5, rect.w, rail_h);
    let rail_col = if enabled {
        Color::rgba(255, 255, 255, 36)
    } else {
        Color::rgba(255, 255, 255, 18)
    };
    let fill_col = if enabled {
        Color::rgba(255, 255, 255, 232)
    } else {
        Color::rgba(255, 255, 255, 68)
    };
    canvas.fill_rounded_rect(rail, rail_h * 0.5, rail_col);
    let fill_w = (rect.w * v).max(rail_h);
    let fill = Rect::new(rect.x, rail.y, fill_w.min(rect.w), rail_h);
    canvas.fill_rounded_rect(fill, rail_h * 0.5, fill_col);
    if let Some(def) = default_01 {
        let dx = rect.x + rect.w * def.clamp(0.0, 1.0);
        canvas.fill_circle(
            Point::new(dx, cy),
            4.0,
            Color::rgba(20, 22, 27, if enabled { 230 } else { 150 }),
        );
        canvas.fill_circle(
            Point::new(dx, cy),
            2.5,
            Color::rgba(255, 255, 255, if enabled { 160 } else { 64 }),
        );
    }
    let thumb_x = rect.x + rect.w * v;
    canvas.fill_circle(
        Point::new(thumb_x, cy + 2.0),
        12.5,
        Color::rgba(0, 0, 0, if enabled { 72 } else { 36 }),
    );
    canvas.fill_circle(
        Point::new(thumb_x, cy),
        11.0,
        if enabled {
            Color::WHITE
        } else {
            Color::rgba(235, 235, 245, 108)
        },
    );
}

/// Vertical Apple Control Center capsule slider filled from bottom up with backdrop mode.
pub fn vertical_slider_mode(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    value_01: f32,
    mode: GlassMode,
) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    let (top, bottom) = match mode {
        GlassMode::Solid => (SLIDER_WELL_TOP, SLIDER_WELL_BOTTOM),
        GlassMode::Frosted => (SLIDER_WELL_FROSTED_TOP, SLIDER_WELL_FROSTED_BOTTOM),
    };
    canvas.fill_rounded_rect_paint(rect, radius, vertical_gradient(rect, top, bottom));
    let inner = rect.inset(1.0);
    let inner_r = (radius - 1.0).max(0.0);
    let v = value_01.clamp(0.0, 1.0);
    let fill_h = (rect.h * v).round();
    if fill_h > 1.0 && !inner.is_empty() {
        let prev = canvas.set_clip(
            Rect::new(rect.x, rect.bottom() - fill_h, rect.w, fill_h).intersect(canvas.clip()),
        );
        canvas.fill_rounded_rect(inner, inner_r, SLIDER_FILL);
        canvas.set_clip(prev);
    }
    specular_rim(canvas, rect, radius, 76, 30, 12);
}

/// Vertical Apple Control Center capsule slider filled from bottom up.
pub fn vertical_slider(canvas: &mut Canvas, rect: Rect, radius: f32, value_01: f32) {
    vertical_slider_mode(canvas, rect, radius, value_01, GlassMode::Solid);
}

/// Horizontal Apple Control Center capsule slider filled from left to right with backdrop mode.
pub fn horizontal_slider_mode(
    canvas: &mut Canvas,
    rect: Rect,
    radius: f32,
    value_01: f32,
    mode: GlassMode,
) {
    if rect.is_empty() {
        return;
    }
    let radius = radius.min(rect.w.min(rect.h) * 0.5).max(0.0);
    let (top, bottom) = match mode {
        GlassMode::Solid => (SLIDER_WELL_TOP, SLIDER_WELL_BOTTOM),
        GlassMode::Frosted => (SLIDER_WELL_FROSTED_TOP, SLIDER_WELL_FROSTED_BOTTOM),
    };
    canvas.fill_rounded_rect_paint(rect, radius, vertical_gradient(rect, top, bottom));
    let inner = rect.inset(1.0);
    let inner_r = (radius - 1.0).max(0.0);
    let v = value_01.clamp(0.0, 1.0);
    let fill_w = (rect.w * v).round();
    if fill_w > 1.0 && !inner.is_empty() {
        let prev =
            canvas.set_clip(Rect::new(rect.x, rect.y, fill_w, rect.h).intersect(canvas.clip()));
        canvas.fill_rounded_rect(inner, inner_r, SLIDER_FILL);
        canvas.set_clip(prev);
    }
    specular_rim(canvas, rect, radius, 76, 30, 12);
}

/// Horizontal Apple Control Center capsule slider filled from left to right.
pub fn horizontal_slider(canvas: &mut Canvas, rect: Rect, radius: f32, value_01: f32) {
    horizontal_slider_mode(canvas, rect, radius, value_01, GlassMode::Solid);
}

/// Geometry for the native visionOS bottom window chrome `(close_center, close_hit_rect, grab_rect)`.
/// Keeps `close_center` fixed even when `grab_hovered` widens the grab bar symmetrically.
pub fn window_chrome_geometry(cx: f32, y: f32, grab_hovered: bool) -> (Point, Rect, Rect) {
    let close_r = 18.0;
    let base_grab_w = 148.0;
    let grab_h = 10.0;
    let gap = 12.0;
    let total_w = close_r * 2.0 + gap + base_grab_w;
    let start_x = cx - total_w * 0.5;
    let close_center = Point::new(start_x + close_r, y);
    let close_hit_rect = Rect::new(close_center.x - 30.0, close_center.y - 28.0, 60.0, 56.0);
    let grab_cx = start_x + close_r * 2.0 + gap + base_grab_w * 0.5;
    let grab_w = if grab_hovered { 166.0 } else { base_grab_w };
    let grab_rect = Rect::new(grab_cx - grab_w * 0.5, y - grab_h * 0.5, grab_w, grab_h);
    (close_center, close_hit_rect, grab_rect)
}

/// The `(×)` disc of the window chrome on its own, centred at `close_center`.
pub fn close_disc_mode(canvas: &mut Canvas, close_center: Point, hovered: bool, mode: GlassMode) {
    let close_r = 18.0;
    let close_rect = Rect::new(
        close_center.x - close_r,
        close_center.y - close_r,
        close_r * 2.0,
        close_r * 2.0,
    );
    glass_ornament_mode(canvas, close_rect, close_r, mode);
    if hovered {
        canvas.fill_circle(close_center, close_r - 1.0, CARD_HOVER);
    }
    let x_half = 5.0;
    let x_col = if hovered { INK_1 } else { INK_2 };
    canvas.line(
        Point::new(close_center.x - x_half, close_center.y - x_half),
        Point::new(close_center.x + x_half, close_center.y + x_half),
        2.0,
        x_col,
    );
    canvas.line(
        Point::new(close_center.x + x_half, close_center.y - x_half),
        Point::new(close_center.x - x_half, close_center.y + x_half),
        2.0,
        x_col,
    );
}

/// Native visionOS bottom grab bar + close disc centered around `(cx, y)` with backdrop mode.
pub fn window_chrome_mode(
    canvas: &mut Canvas,
    cx: f32,
    y: f32,
    close_hovered: bool,
    grab_hovered: bool,
    mode: GlassMode,
) {
    let (close_center, _, grab_rect) = window_chrome_geometry(cx, y, grab_hovered);
    close_disc_mode(canvas, close_center, close_hovered, mode);

    glass_ornament_mode(canvas, grab_rect, grab_rect.h * 0.5, mode);
    if grab_hovered {
        canvas.fill_rounded_rect(grab_rect, grab_rect.h * 0.5, CARD_HOVER);
    }
}

/// Native visionOS bottom grab bar + close disc centered around `(cx, y)`.
pub fn window_chrome(
    canvas: &mut Canvas,
    cx: f32,
    y: f32,
    close_hovered: bool,
    grab_hovered: bool,
) {
    window_chrome_mode(canvas, cx, y, close_hovered, grab_hovered, GlassMode::Solid);
}

/// Crisp 1 px horizontal hairline divider.
pub fn hairline_h(canvas: &mut Canvas, x0: f32, x1: f32, y: f32) {
    if x1 <= x0 {
        return;
    }
    canvas.fill_rect(Rect::new(x0, y, x1 - x0, 1.0), HAIRLINE);
}

/// Refined 1 px vertical separator fading gracefully at top and bottom ends.
pub fn hairline_v_faded(canvas: &mut Canvas, x: f32, y0: f32, y1: f32) {
    if y1 <= y0 {
        return;
    }
    let rect = Rect::new(x, y0, 1.0, y1 - y0);
    let paint = Gradient::new(
        GradientKind::Linear {
            from: Point::new(rect.x, rect.y),
            to: Point::new(rect.x, rect.bottom()),
        },
        &[
            GradientStop::new(0.00, Color::rgba(255, 255, 255, 0)),
            GradientStop::new(0.22, Color::rgba(255, 255, 255, 34)),
            GradientStop::new(0.78, Color::rgba(255, 255, 255, 34)),
            GradientStop::new(1.00, Color::rgba(255, 255, 255, 0)),
        ],
    );
    canvas.fill_rounded_rect_paint(rect, 0.5, paint);
}

/// Minimalist Apple-style readout sparkline with threshold dashed line.
pub fn sparkline(
    canvas: &mut Canvas,
    rect: Rect,
    values_01: &[f32],
    threshold_01: f32,
    warn: bool,
) {
    if rect.is_empty() || values_01.len() < 2 {
        return;
    }
    let th_y = rect.bottom() - 4.0 - threshold_01.clamp(0.0, 1.0) * (rect.h - 8.0).max(1.0);
    let mut x = rect.x;
    while x < rect.right() {
        let seg_end = (x + 4.0).min(rect.right());
        canvas.line(
            Point::new(x, th_y),
            Point::new(seg_end, th_y),
            1.0,
            Color::rgba(255, 255, 255, 62),
        );
        x += 9.0;
    }

    let stroke_col = if warn {
        ORANGE
    } else {
        Color::rgba(255, 255, 255, 220)
    };
    let usable_h = (rect.h - 8.0).max(1.0);
    let denom = (values_01.len() - 1) as f32;
    let mut prev = Point::new(
        rect.x,
        rect.bottom() - 4.0 - values_01[0].clamp(0.0, 1.0) * usable_h,
    );
    for (idx, val) in values_01.iter().enumerate().skip(1) {
        let pt = Point::new(
            rect.x + (idx as f32 / denom) * rect.w,
            rect.bottom() - 4.0 - val.clamp(0.0, 1.0) * usable_h,
        );
        canvas.line(prev, pt, 2.0, stroke_col);
        prev = pt;
    }
}

/// Encodes premultiplied RGBA pixels (`<u32 le w><u32 le h><rgba bytes>`) for the PC VR simulator.
pub fn encode_rgba_dump(canvas: &Canvas) -> Vec<u8> {
    let bounds = canvas.bounds();
    let w = bounds.w as u32;
    let h = bounds.h as u32;
    let bytes = canvas.as_bytes();
    let mut out = Vec::with_capacity(8 + bytes.len());
    out.extend_from_slice(&w.to_le_bytes());
    out.extend_from_slice(&h.to_le_bytes());
    out.extend_from_slice(bytes);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primitives_render_cleanly_and_handle_empty_rects() {
        let mut canvas = Canvas::new(420, 260);
        glass_window(&mut canvas, Rect::new(12.0, 12.0, 396.0, 200.0), 28.0);
        glass_ornament(&mut canvas, Rect::new(24.0, 24.0, 140.0, 48.0), 24.0);
        glass_card(&mut canvas, Rect::new(24.0, 84.0, 360.0, 110.0), 18.0);
        assert_eq!(
            pill(&mut canvas, Rect::new(36.0, 96.0, 100.0, 32.0), true, false),
            INK_DARK
        );
        assert_eq!(
            pill(
                &mut canvas,
                Rect::new(146.0, 96.0, 100.0, 32.0),
                false,
                true
            ),
            INK_1
        );
        assert_eq!(
            accent_pill(&mut canvas, Rect::new(256.0, 96.0, 90.0, 32.0), BLUE, false),
            Color::WHITE
        );
        assert_eq!(
            keycap(
                &mut canvas,
                Rect::new(36.0, 140.0, 56.0, 40.0),
                12.0,
                KeyVisual::Normal
            ),
            INK_1
        );
        assert_eq!(
            circle_btn(&mut canvas, Point::new(130.0, 160.0), 18.0, true, false),
            INK_DARK
        );
        apple_switch(
            &mut canvas,
            Rect::new(170.0, 144.0, 50.0, 30.0),
            true,
            false,
        );
        apple_switch_animated(
            &mut canvas,
            Rect::new(170.0, 180.0, 50.0, 30.0),
            0.5,
            true,
            true,
        );
        slider_track(
            &mut canvas,
            Rect::new(236.0, 144.0, 130.0, 30.0),
            0.6,
            Some(0.5),
        );
        vertical_slider(&mut canvas, Rect::new(374.0, 96.0, 24.0, 80.0), 12.0, 0.7);
        horizontal_slider(
            &mut canvas,
            Rect::new(236.0, 184.0, 130.0, 32.0),
            16.0,
            0.45,
        );
        drop_shadow(&mut canvas, Rect::new(12.0, 12.0, 100.0, 40.0), 14.0, 8.0);
        let r = Rect::new(10.0, 10.0, 40.0, 20.0);
        assert_eq!(press_inset(r, false), r);
        assert!(press_inset(r, true).w < r.w);
        assert_eq!(
            glass_tile(
                &mut canvas,
                Rect::new(24.0, 24.0, 90.0, 50.0),
                16.0,
                false,
                true,
                false
            ),
            RED
        );
        assert_eq!(
            muted_circle_btn(&mut canvas, Point::new(40.0, 40.0), 14.0, false),
            RED
        );
        window_chrome(&mut canvas, 210.0, 236.0, false, false);
        hairline_h(&mut canvas, 24.0, 384.0, 134.0);
        hairline_v_faded(&mut canvas, 200.0, 24.0, 90.0);
        sparkline(
            &mut canvas,
            Rect::new(36.0, 32.0, 110.0, 30.0),
            &[0.3, 0.5, 0.4, 0.6],
            0.7,
            false,
        );

        // Edge cases must not panic.
        glass_window(&mut canvas, Rect::new(0.0, 0.0, 0.0, 0.0), 10.0);
        sparkline(
            &mut canvas,
            Rect::new(0.0, 0.0, 40.0, 20.0),
            &[0.5],
            0.5,
            true,
        );

        let non_transparent = canvas.pixels().iter().filter(|p| p[3] > 0).count();
        assert!(non_transparent > 10_000);
    }
}
