//! Pieces of the «Arpa» menu (plan `ARPA_MENU_PLAN.md`, §3): glass bubbles,
//! the threads that fan out of the column and one selector per kind of
//! setting. Painters only: the menu decides where they go and what they do.
//!
//! What is chosen, filled or on is **liquid**, in the same light color
//! everywhere; what can be pressed is **glass**; a value that is only read is
//! a drawing on its thread.

use crate::brush::iridescence;
use crate::canvas::Canvas;
use crate::color::Color;
use crate::geom::{Point, Rect};
use crate::icons::{draw_icon, Icon};
use crate::math;
use crate::skin::Skin;

type Rgb = [f32; 3];

/// Height of the pills and the switch.
pub const PILL: f32 = 60.0;
/// Radius of the drop of [`range`].
pub const DROP: f32 = 25.0;
/// Radius of the `−` and `+` buttons.
pub const STEP: f32 = 25.0;
/// Width of the switch of [`toggle`].
pub const TOGGLE: f32 = 132.0;
/// How far the knob of [`toggle`] stays from each end.
pub const TOGGLE_END: f32 = 30.0;

fn rgb(color: Color) -> Rgb {
    [color.r, color.g, color.b].map(|c| f32::from(c) / 255.0)
}

fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

fn scale(a: Rgb, k: f32) -> Rgb {
    a.map(|v| v * k)
}

fn add(a: Rgb, b: Rgb, k: f32) -> Rgb {
    std::array::from_fn(|i| a[i] + b[i] * k)
}

fn gray(a: Rgb) -> Rgb {
    [0.299 * a[0] + 0.587 * a[1] + 0.114 * a[2]; 3]
}

fn smooth(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Paints `color` over the premultiplied `below`.
fn put(below: [f32; 4], color: Rgb, alpha: f32) -> [f32; 4] {
    let alpha = alpha.clamp(0.0, 1.0);
    let keep = 1.0 - alpha;
    [
        color[0].clamp(0.0, 1.0) * alpha + below[0] * keep,
        color[1].clamp(0.0, 1.0) * alpha + below[1] * keep,
        color[2].clamp(0.0, 1.0) * alpha + below[2] * keep,
        alpha + below[3] * keep,
    ]
}

/// Distance to a horizontal capsule of radius `r` whose ends are centered at
/// `x0` and `x1`.
fn capsule(x: f32, y: f32, x0: f32, x1: f32, r: f32) -> f32 {
    let dx = x - x.clamp(x0, x1.max(x0));
    math::length(dx, y) - r
}

/// Colors as light, ready for the shaders.
struct Light {
    deep: Rgb,
    mid: Rgb,
    wave: Rgb,
    edge: Rgb,
    liquid: Rgb,
    ink: Rgb,
    ink_dark: Rgb,
    rim: [Rgb; 3],
    nacre: f32,
}

impl Light {
    fn new(skin: &Skin) -> Self {
        Self {
            deep: rgb(skin.deep),
            mid: rgb(skin.mid),
            wave: rgb(skin.wave),
            edge: rgb(skin.edge),
            liquid: rgb(skin.liquid),
            ink: rgb(skin.ink),
            ink_dark: rgb(skin.ink_dark),
            rim: skin.rim.map(rgb),
            nacre: if skin.nacre { 1.0 } else { 0.0 },
        }
    }

    /// Glass of a pressable part at distance `d` of its edge; `ny` goes from
    /// −1 at the top to 1 at the bottom and `hot` is how much it is pointed at.
    fn glass(&self, below: [f32; 4], d: f32, ny: f32, hot: f32, opacity: f32) -> [f32; 4] {
        let inside = smooth(0.7, -0.7, d);
        let body = mix(
            scale(self.deep, 0.55),
            scale(self.wave, 0.62),
            0.22 + 0.46 * hot,
        );
        let body = add(
            body,
            self.ink,
            0.10 * smooth(0.1, -0.9, ny) * smooth(0.0, -8.0, d),
        );
        let below = put(below, body, inside * (0.60 + 0.16 * hot) * opacity);
        let rim = smooth(2.0, 0.8, (d + 1.6).abs());
        let light = 0.30 + 0.36 * (0.4 - 0.6 * ny).clamp(0.0, 1.0) + 0.30 * hot;
        put(below, self.ink, rim * light * opacity)
    }

    /// Liquid at distance `d` inside a shape of half thickness `r`.
    fn liquid(&self, d: f32, r: f32, ny: f32, nx: f32) -> Rgb {
        let h = (-d / r).clamp(0.0, 1.0);
        let dome = (1.0 - (1.0 - h) * (1.0 - h)).sqrt();
        let fall = 1.06 - 0.26 * smooth(-0.6, 1.0, ny);
        let mut color = scale(self.liquid, (0.70 + 0.34 * dome) * fall);
        color = add(color, self.liquid, 0.22 * smooth(0.55, 1.0, ny) * (1.0 - h));
        let shine =
            smooth(0.30, 0.0, (ny + 0.62).abs()) * smooth(0.0, 0.35, h) * smooth(0.75, 0.25, h);
        color = add(color, [1.0; 3], 0.34 * shine);
        if self.nacre > 0.0 {
            let tint = iridescence(&self.rim, nx * 0.4 + ny * 0.3 + 4.0);
            let tinted = std::array::from_fn(|i| color[i] * (0.80 + 0.35 * tint[i]));
            color = mix(color, tinted, 0.75);
        }
        color
    }
}

/// How much an unusable control keeps of its opacity.
fn strength(enabled: bool) -> f32 {
    if enabled {
        1.0
    } else {
        0.42
    }
}

/// A glass capsule: something to press. `hot` goes from 0 at rest to 1 while
/// it is pointed at.
pub fn pill(canvas: &mut Canvas, skin: &Skin, rect: Rect, hot: f32, enabled: bool) {
    let light = Light::new(skin);
    let (r, cy) = (rect.h * 0.5, rect.center().y);
    let opacity = strength(enabled);
    canvas.shade_light(rect, |x, y| {
        let d = capsule(x, y - cy, rect.x + r, rect.right() - r, r);
        if d > 2.0 {
            return [0.0; 4];
        }
        light.glass([0.0; 4], d, (y - cy) / r, hot, opacity)
    });
}

/// A capsule of liquid: what is chosen. Its labels go over it in
/// [`Skin::ink_dark`].
pub fn liquid(canvas: &mut Canvas, skin: &Skin, rect: Rect, enabled: bool) {
    liquid_up_to(canvas, skin, rect, rect.right() + 1.0, enabled);
}

/// The liquid of a button that works, up to `front`.
pub fn liquid_up_to(canvas: &mut Canvas, skin: &Skin, rect: Rect, front: f32, enabled: bool) {
    let light = Light::new(skin);
    let (r, cy) = (rect.h * 0.5, rect.center().y);
    let opacity = strength(enabled);
    canvas.shade_light(rect, |x, y| {
        let d = capsule(x, y - cy, rect.x + r, rect.right() - r, r);
        let cover = smooth(0.7, -0.7, d) * smooth(1.5, -1.5, x - front);
        if cover <= 0.0 {
            return [0.0; 4];
        }
        let mut color = light.liquid(d, r, (y - cy) / r, (x - rect.x) / 90.0);
        if !enabled {
            color = scale(gray(color), 0.8);
        }
        put([0.0; 4], color, cover * opacity)
    });
}

/// How deep inside a sheet its light stops changing along a row: the glow of
/// the edge reaches 46 px in, and one more keeps float error out of it.
const SHEET_FLAT: f32 = 47.0;
/// From here in, the rim (2.2 px either side of 1.8 px inside) is gone.
const SHEET_RIM: f32 = 4.5;

/// A sheet of dark glass that opens over the menu: the same glass as the
/// bubbles, thick enough to read on. Its edge AA fades over ~1 px outside `rect`.
pub fn sheet(canvas: &mut Canvas, skin: &Skin, rect: Rect, radius: f32) {
    sheet_with(canvas, skin, rect, radius, true);
}

/// [`sheet`], with or without painting the flat stretch of each row in one
/// go (without: every pixel by its own, the slow way to know what it must
/// look like).
fn sheet_with(canvas: &mut Canvas, skin: &Skin, rect: Rect, radius: f32, by_rows: bool) {
    if rect.is_empty() {
        return;
    }
    let light = Light::new(skin);
    let center = rect.center();
    let (hw, hh) = (rect.w * 0.5, rect.h * 0.5);
    let half = Point::new(hw - radius, hh - radius);
    // Light comes from above and the glass gathers it at the bottom edge.
    let body = |ny: f32| mix(light.deep, light.mid, 0.16 - 0.10 * ny);
    let glow = mix(light.wave, light.liquid, 0.4);
    // What does not change along a row, for the row last seen.
    struct Row {
        py: f32,
        ny: f32,
        body: Rgb,
        low: f32,
        high: f32,
    }
    let new_row = |py: f32| {
        let ny = (py - center.y) / hh;
        Row {
            py,
            ny,
            body: body(ny),
            low: smooth(0.2, 1.0, ny),
            high: smooth(-0.2, -1.0, ny),
        }
    };
    // The glass over a row, from the distance `d` of its edge, with the rim
    // left out: the cover is whole and the tint of the rim does not show.
    let inner = |row: &Row, d: f32| {
        let edge = smooth(-46.0, 0.0, d);
        let color = add(row.body, glow, 0.34 * edge * edge * row.low);
        let color = add(color, light.ink, 0.10 * edge * row.high);
        put([0.0; 4], color, 0.95)
    };
    // Along a row where `qy` says how far past the straight part of the edge
    // it is, `d` is the same for as long as the row is not beside the edge.
    let flat = |py: f32| {
        let qy = (py - center.y).abs() - half.y;
        let d = qy - radius;
        if !by_rows || d > -SHEET_RIM {
            return None;
        }
        // Past the corners (`qy > 0`) it is the straight part; before, up to
        // where the side edge is too near, or all the way where it is too
        // far to show.
        let reach = (if qy > 0.0 {
            half.x
        } else {
            hw + d.max(-SHEET_FLAT)
        }) - 1e-3;
        (reach >= 0.0).then(|| (center.x - reach, center.x + reach, inner(&new_row(py), d)))
    };
    let mut row = new_row(f32::NAN);
    canvas.shade_light_flat(rect, flat, |px, py| {
        let (x, y) = (px - center.x, py - center.y);
        if py != row.py {
            row = new_row(py);
        }
        let (qx, qy) = (x.abs() - half.x, y.abs() - half.y);
        let d = math::length(qx.max(0.0), qy.max(0.0)) + qx.max(qy).min(0.0) - radius;
        // Whole from 0.7 px inside the edge.
        let cover = if d <= -0.7 { 1.0 } else { smooth(0.7, -0.7, d) };
        if cover <= 0.0 {
            return [0.0; 4];
        }
        let mut color = row.body;
        let edge = smooth(-46.0, 0.0, d);
        color = add(color, glow, 0.34 * edge * edge * row.low);
        color = add(color, light.ink, 0.10 * edge * row.high);
        // The rim is a few pixels wide; its tint shows only there.
        if d > -SHEET_RIM {
            let rim = smooth(2.2, 0.8, (d + 1.8).abs());
            if rim > 0.0 {
                let tint = iridescence(&light.rim, x / 420.0 + row.ny * 0.5 + 4.0);
                let rim_color = mix(light.edge, tint, 0.35 + 0.5 * light.nacre);
                color = mix(color, rim_color, rim * (0.62 - 0.22 * row.ny));
            }
        }
        put([0.0; 4], color, cover * 0.95)
    });
}

/// A round glass button with an icon (`−`, `+`, close).
pub fn round_button(
    canvas: &mut Canvas,
    skin: &Skin,
    center: Point,
    radius: f32,
    icon: Icon,
    hot: f32,
    enabled: bool,
) {
    let rect = Rect::new(
        center.x - radius,
        center.y - radius,
        radius * 2.0,
        radius * 2.0,
    );
    pill(canvas, skin, rect, hot, enabled);
    let ink = skin.ink.with_alpha(if enabled { 255 } else { 110 });
    draw_icon(canvas, icon, center, radius * 0.86, ink);
}

/// State of a [`range`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RangeLook {
    /// Ends of the track.
    pub from: f32,
    pub to: f32,
    /// The drop.
    pub x: f32,
    /// The factory value.
    pub usual: Option<f32>,
    /// Stretch of the drop by its speed, `−0.4..0.4`.
    pub stretch: f32,
    /// How much the row is in use, 0 to 1.
    pub focus: f32,
    pub held: bool,
    pub enabled: bool,
}

/// «How much»: a tube of liquid up to a drop to drag. Dots every tenth and a
/// ring on the factory value.
pub fn range(canvas: &mut Canvas, skin: &Skin, y: f32, look: &RangeLook) {
    let light = Light::new(skin);
    let opacity = strength(look.enabled);
    let radius = if look.held { DROP * 1.16 } else { DROP };
    let tube = 5.0 + 2.0 * look.focus;
    let span = (look.to - look.from).max(1.0);
    let bounds = Rect::new(look.from - 34.0, y - 46.0, span + 68.0, 92.0);
    canvas.shade_light(bounds, |px, py| {
        let (x, dy) = (px, py - y);
        let mut out = [0.0; 4];
        let u = (x - look.from) / span;
        if dy.abs() < 12.0 && (-0.03..=1.03).contains(&u) {
            let cell = (u * 10.0 + 0.5).floor().clamp(0.0, 10.0);
            let to_dot = math::length(x - (look.from + cell * span / 10.0), dy);
            out = put(out, light.ink, smooth(3.2, 1.8, to_dot) * 0.75 * opacity);
            if let Some(usual) = look.usual {
                let ring = (math::length(x - usual, dy) - 8.5).abs();
                out = put(out, light.ink, smooth(2.0, 0.9, ring) * 0.95 * opacity);
            }
        }
        let drop_x = (x - look.x) / (1.0 + look.stretch.abs());
        let drop_y = dy * (1.0 + look.stretch.abs() * 0.7);
        let to_drop = math::length(drop_x, drop_y);
        let shadow = smooth(
            16.0,
            -6.0,
            math::length(x - look.x - 2.0, dy - 10.0) - radius,
        );
        out = put(out, [0.0; 3], shadow * 0.42 * opacity);
        let ball = to_drop - radius;
        let line = capsule(x, dy, look.from, look.x.max(look.from), tube);
        let d = crate::canvas::goo::smooth_min(line, ball, 15.0);
        let cover = smooth(0.7, -0.7, d);
        if cover <= 0.0 {
            return out;
        }
        let big = smooth(8.0, -8.0, ball);
        let depth = d + (ball - d) * big;
        let half = 8.0 + (radius * 0.95 - 8.0) * big;
        let ny = dy / 8.0 + (drop_y / radius - dy / 8.0) * big;
        let mut color = light.liquid(depth, half, ny, drop_x / radius);
        // The drop is a lens: the paint shows in its middle.
        let inner = smooth(radius * 0.66, radius * 0.40, to_drop) * big;
        let seen = mix(add(light.mid, light.wave, 0.35), light.liquid, 0.28);
        color = mix(color, seen, inner * 0.6);
        let glare = math::length(drop_x / radius + 0.34, (drop_y / radius + 0.42) * 1.3);
        color = add(color, [1.0; 3], smooth(0.20, 0.08, glare) * 0.8 * big);
        if !look.enabled {
            color = scale(gray(color), 0.7);
        }
        put(out, color, cover * opacity)
    });
}

/// «Yes or no»: a switch that fills with liquid, its knob at `x` (from the
/// left of `rect`, see [`TOGGLE_END`]) and `fill` from 0 to 1.
#[allow(clippy::too_many_arguments)]
pub fn toggle(
    canvas: &mut Canvas,
    skin: &Skin,
    rect: Rect,
    x: f32,
    fill: f32,
    stretch: f32,
    hot: f32,
    enabled: bool,
) {
    let light = Light::new(skin);
    let opacity = strength(enabled);
    let (r, cy) = (rect.h * 0.5, rect.center().y);
    let radius = 22.0 + 2.0 * hot;
    let knob = rect.x + x;
    let fill = fill.clamp(0.0, 1.0);
    canvas.shade_light(rect, |px, py| {
        let dy = py - cy;
        let d = capsule(px, dy, rect.x + r, rect.right() - r, r);
        if d > 2.0 {
            return [0.0; 4];
        }
        let mut out = light.glass([0.0; 4], d, dy / r, hot, opacity);
        let inner = capsule(px, dy, rect.x + r, knob.max(rect.x + r), r - 3.0);
        let wet = smooth(0.7, -0.7, inner) * (fill * 1.6).min(1.0);
        if wet > 0.0 {
            let mut color = light.liquid(inner, r - 3.0, dy / r, (px - rect.x) / 90.0);
            color = scale(color, if enabled { 0.92 } else { 0.7 });
            if !enabled {
                color = gray(color);
            }
            out = put(out, color, wet * opacity);
        }
        let shadow = math::length(px - knob, dy - 4.0) - radius;
        let within = smooth(1.0, -1.0, d);
        out = put(
            out,
            [0.0; 3],
            smooth(10.0, -3.0, shadow) * 0.40 * within * opacity,
        );
        let kx = (px - knob) / (1.0 + stretch.abs());
        let ky = dy * (1.0 + stretch.abs() * 0.6);
        let ball = math::length(kx, ky) - radius;
        let tone = mix(scale(light.ink, 0.80), [1.0; 3], 0.25 + 0.55 * fill);
        let tone = scale(tone, 1.0 - 0.18 * ky / radius);
        out = put(
            out,
            tone,
            smooth(0.7, -0.7, ball) * if enabled { 1.0 } else { 0.5 },
        );
        if fill > 0.4 {
            // Check mark, so the state does not rest on the color.
            let check = segment(kx, ky, (-9.0, 0.0), (-3.0, 6.0)).min(segment(
                kx,
                ky,
                (-3.0, 6.0),
                (8.0, -6.0),
            ));
            let ink = smooth(2.4, 1.2, check) * smooth(0.4, 0.9, fill);
            out = put(out, light.ink_dark, ink * opacity);
        }
        out
    });
}

/// Distance to the segment between two points.
fn segment(x: f32, y: f32, a: (f32, f32), b: (f32, f32)) -> f32 {
    let (vx, vy) = (b.0 - a.0, b.1 - a.1);
    let (wx, wy) = (x - a.0, y - a.1);
    let t = ((wx * vx + wy * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
    math::length(wx - vx * t, wy - vy * t)
}

/// A thread from `from` that bends to the height `y` by `bend_x` and goes on
/// to `to_x`. `focus` (0 to 1) is how much its row is in use.
pub fn thread(
    canvas: &mut Canvas,
    skin: &Skin,
    from: Point,
    bend_x: f32,
    to_x: f32,
    y: f32,
    focus: f32,
) {
    if to_x <= from.x {
        return;
    }
    let light = Light::new(skin);
    let color = mix(light.ink, light.edge, 0.25);
    let half = 0.9 + 0.6 * focus;
    let strength = 0.50 + 0.45 * focus;
    let height = |x: f32| from.y + (y - from.y) * smooth(from.x, bend_x, x);
    let reach = half + 1.5;
    // The bend and the straight part apart: one box around both would be
    // mostly empty for the rows far from the bubble.
    let mut paint = |x0: f32, x1: f32, top: f32, bottom: f32| {
        let bounds = Rect::new(x0, top - reach, x1 - x0, bottom - top + reach * 2.0);
        canvas.shade_light(bounds, |px, py| {
            if px < x0 || px >= x1 {
                return [0.0; 4];
            }
            let at = height(px);
            let slope = height(px + 1.0) - at;
            let d = (py - at).abs() / (1.0 + slope * slope).sqrt();
            let cover = smooth(half + 0.8, half - 0.5, d);
            put(
                [0.0; 4],
                color,
                cover * strength * smooth(from.x, from.x + 30.0, px),
            )
        });
    };
    let bend = bend_x.min(to_x);
    let steps = 16;
    for step in 0..steps {
        // Whole pixels: neighbours must not share one.
        let x0 = (from.x + (bend - from.x) * step as f32 / steps as f32).round();
        let x1 = (from.x + (bend - from.x) * (step + 1) as f32 / steps as f32).round();
        let (y0, y1) = (height(x0), height(x1));
        paint(x0, x1, y0.min(y1), y0.max(y1));
    }
    paint(bend.round(), to_x, y, y);
}

/// «How it goes»: samples from 0 to 1 (`None` is a gap) drawn as the thread
/// itself, oldest first, over `rect`. Values past `limit` are in the warning
/// color; `below` says a good value stays under it.
pub fn history(
    canvas: &mut Canvas,
    skin: &Skin,
    rect: Rect,
    samples: &[Option<f32>],
    limit: Option<f32>,
    below: bool,
) {
    let light = Light::new(skin);
    let warn = rgb(skin.warn);
    let count = samples.len();
    let height = |value: f32| rect.bottom() - rect.h * value.clamp(0.0, 1.0);
    let limit_y = limit.map(height);
    if count < 2 || samples.iter().all(Option::is_none) {
        let y = rect.center().y;
        let line = Rect::new(rect.x, y - 2.0, rect.w, 4.0);
        canvas.shade_light(line, |x, py| {
            let dash = ((x - rect.x) / 12.0).fract() < 0.5;
            let cover = smooth(1.8, 0.4, (py - y).abs()) * 0.4;
            put([0.0; 4], light.ink, if dash { cover } else { 0.0 })
        });
        return;
    }
    let bounds = rect.inset_xy(-12.0, -12.0);
    let last = samples[count - 1].map(height);
    // The curve by columns: where it is, how steep and in which color.
    struct Column {
        at: f32,
        steep: f32,
        color: Rgb,
        fade: f32,
    }
    let first = rect.x.floor();
    let columns: Vec<Option<Column>> = (0..rect.w.ceil() as usize + 1)
        .map(|index| {
            let u = (first + index as f32 + 0.5 - rect.x) / rect.w;
            if !(0.0..1.0).contains(&u) {
                return None;
            }
            let f = u * (count - 1) as f32;
            let i = f as usize;
            let (a, b) = (samples[i]?, samples[(i + 1).min(count - 1)]?);
            let t = f - i as f32;
            let (ya, yb) = (height(a), height(b));
            let at = ya + (yb - ya) * t * t * (3.0 - 2.0 * t);
            let slope = (yb - ya) * 6.0 * t * (1.0 - t) * (count - 1) as f32 / rect.w;
            let bad = limit_y.map_or(0.0, |limit_y| {
                let over = if below { limit_y - at } else { at - limit_y };
                smooth(-1.0, 1.0, over)
            });
            Some(Column {
                at,
                steep: (1.0 + slope * slope).sqrt(),
                color: mix(light.liquid, warn, bad),
                fade: smooth(0.0, 0.12, u),
            })
        })
        .collect();
    canvas.shade_light(bounds, |x, y| {
        let mut out = [0.0; 4];
        if let Some(limit_y) = limit_y.filter(|limit_y| (y - limit_y).abs() < 1.6) {
            let along = x - rect.x;
            if (0.0..=rect.w).contains(&along) && (along / 14.0).fract() < 0.5 {
                let cover = smooth(1.6, 0.4, (y - limit_y).abs());
                out = put(out, light.ink, cover * 0.6);
            }
        }
        let column = columns.get((x - first) as usize).filter(|_| x >= first);
        if let Some(column) = column.and_then(Option::as_ref) {
            let d = (y - column.at) / column.steep;
            if d > -2.6 {
                let fall = smooth(0.0, 1.5, y - column.at)
                    * smooth(rect.bottom() + 6.0, column.at - 10.0, y);
                out = put(out, column.color, fall * 0.34 * column.fade);
                out = put(out, column.color, smooth(2.6, 1.2, d.abs()) * column.fade);
            }
        }
        if let Some(at) = last.filter(|_| x > rect.right() - 14.0) {
            let d = math::length(x - rect.right(), y - at) - 8.0;
            let bad = limit_y.is_some_and(|l| if below { at < l } else { at > l });
            let color = if bad { warn } else { light.liquid };
            out = put(out, [0.0; 3], smooth(5.0, 0.0, d) * 0.35);
            out = put(out, scale(color, 1.1), smooth(0.7, -0.7, d));
        }
        out
    });
}

/// A glass bubble of the column. `active` (0 to 1) fills it with liquid from
/// below; `hot` is how much it is pointed at. Its icon goes over it in
/// [`bubble_ink`].
pub fn bubble(canvas: &mut Canvas, skin: &Skin, center: Point, radius: f32, active: f32, hot: f32) {
    let light = Light::new(skin);
    let active = active.clamp(0.0, 1.0);
    let reach = radius + 16.0;
    let bounds = Rect::new(
        center.x - reach,
        center.y - reach,
        reach * 2.0,
        reach * 2.0 + 8.0,
    );
    canvas.shade_light(bounds, |px, py| {
        let (x, y) = (px - center.x, py - center.y);
        let l = math::length(x, y);
        let (nx, ny, t) = (x / radius, y / radius, l / radius);
        let shadow = smooth(18.0, -8.0, math::length(x - 3.0, y - 10.0) - radius);
        let mut out = put([0.0; 4], [0.0; 3], shadow * 0.50);
        let cover = smooth(0.7, -0.7, l - radius);
        if cover <= 0.0 {
            return out;
        }
        // What is behind, upside down, with the stroke as a bright band.
        let t2 = t * t;
        let mut color = mix(light.deep, light.mid, 0.55 + 0.35 * -ny);
        let band = mix(light.mid, light.wave, 0.75);
        color = mix(color, band, smooth(0.85, 0.1, (nx - 0.1).abs()) * 0.5);
        color = scale(color, 1.0 - 0.60 * t2 * t2 * t);
        let low = smooth(-0.1, 0.95, nx * 0.30 + ny * 0.92);
        let caustic = low * low * smooth(1.0, 0.78, t) * (0.65 + 0.5 * hot);
        color = add(color, mix(light.wave, light.liquid, 0.45), caustic);
        let rim = smooth(0.84, 0.96, t) * (0.40 + 0.6 * (-ny).clamp(0.0, 1.0));
        color = add(color, light.ink, rim * (0.34 + 0.25 * hot));
        let tint = iridescence(&light.rim, t * 0.8 + nx * 0.35 + 4.0);
        // Every glass catches some color on its rim; nacre is made of it.
        let share = (0.10 + 0.90 * light.nacre) * (0.30 + 0.70 * t2) * 0.80;
        let pearly = add(scale(color, 0.55), tint, 0.30 + 0.55 * t2);
        color = mix(color, pearly, share);
        if active > 0.0 {
            let z = (1.0 - t2).max(0.0).sqrt();
            let mut wet = scale(
                light.liquid,
                (0.66 + 0.38 * z) * (1.05 - 0.21 * smooth(-0.5, 1.0, ny)),
            );
            wet = add(wet, light.liquid, 0.25 * low * low * (1.0 - z));
            if light.nacre > 0.0 {
                let tint = iridescence(&light.rim, t * 0.5 + nx * 0.4 + 4.0);
                wet = std::array::from_fn(|i| wet[i] * (0.78 + 0.36 * tint[i]));
            }
            let level = 1.25 - active * 2.5;
            color = mix(color, wet, smooth(-0.10, 0.10, ny - level));
        }
        // Highlight at the light's side.
        let (gx, gy) = (nx + 0.40, ny + 0.62);
        let (gx, gy) = (gx * 0.80 + gy * -0.60, gx * 0.60 + gy * 0.80);
        let glare = math::length(gx * 0.75, gy * 1.5);
        color = add(color, [1.0; 3], smooth(0.20, 0.07, glare) * 0.8);
        out = put(out, color, cover);
        out
    });
}

/// Color of what is drawn over a [`bubble`].
pub fn bubble_ink(skin: &Skin, active: f32) -> Color {
    if active > 0.5 {
        skin.ink_dark
    } else {
        skin.ink
    }
}

/// A small drop on a bubble: something there wants attention (`warn`) or is
/// running.
pub fn badge(canvas: &mut Canvas, skin: &Skin, center: Point, warn: bool) {
    let light = Light::new(skin);
    let color = if warn { rgb(skin.warn) } else { light.liquid };
    let bounds = Rect::new(center.x - 16.0, center.y - 16.0, 32.0, 32.0);
    canvas.shade_light(bounds, |x, y| {
        let d = math::length(x - center.x, y - center.y) - 10.0;
        let out = put([0.0; 4], light.deep, smooth(4.0, 2.0, d) * 0.7);
        let ny = (y - center.y) / 10.0;
        put(out, scale(color, 1.05 - 0.15 * ny), smooth(0.7, -0.7, d))
    });
}

/// Soft night behind a name that sits on a bright stroke.
pub fn name_shade(canvas: &mut Canvas, skin: &Skin, rect: Rect) {
    let light = Light::new(skin);
    let (r, cy) = (rect.h * 0.5, rect.center().y);
    canvas.shade_light(rect.inset(-8.0), |x, y| {
        let d = capsule(x, y - cy, rect.x + r, rect.right() - r, r);
        put(
            [0.0; 4],
            scale(light.deep, 0.6),
            smooth(7.0, -9.0, d) * 0.72,
        )
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Appearance;

    fn canvas() -> Canvas {
        Canvas::new(400, 120)
    }

    fn brightness(canvas: &Canvas, x: u32, y: u32) -> u32 {
        canvas.pixel(x, y)[..3].iter().map(|c| u32::from(*c)).sum()
    }

    /// The flat middle of a sheet painted a row at a time is the very same
    /// picture as every pixel by its own, with any clip and either radius.
    #[test]
    fn a_sheet_painted_by_rows_is_the_same_picture() {
        let patterned = || {
            let mut canvas = Canvas::new(420, 300);
            canvas.write_pixels(|index| {
                let v = (index * 2_654_435_761) >> 7;
                [
                    v as u8,
                    (v >> 8) as u8,
                    (v >> 16) as u8,
                    200 + (v >> 3) as u8 % 56,
                ]
            });
            canvas
        };
        let clips = [
            None,
            Some(Rect::new(60.0, 40.0, 200.0, 120.0)),
            Some(Rect::new(60.5, 40.25, 199.5, 120.75)),
            Some(Rect::new(-30.0, -20.0, 500.0, 340.0)),
            Some(Rect::new(30.0, 30.0, 6.0, 6.0)),
        ];
        let rects = [
            Rect::new(20.0, 20.0, 380.0, 260.0),
            Rect::new(20.3, 25.7, 301.2, 200.4),
            Rect::new(20.0, 20.0, 80.0, 60.0),
        ];
        for appearance in Appearance::ARPA {
            let skin = appearance.skin();
            for rect in rects {
                for radius in [58.0, 30.0, 47.0] {
                    for clip in clips {
                        let (mut rows, mut each) = (patterned(), patterned());
                        for canvas in [&mut rows, &mut each] {
                            if let Some(clip) = clip {
                                canvas.set_clip(clip);
                            }
                        }
                        sheet_with(&mut rows, &skin, rect, radius, true);
                        sheet_with(&mut each, &skin, rect, radius, false);
                        assert!(
                            rows.pixels() == each.pixels(),
                            "{appearance:?} {rect:?} r{radius} {clip:?}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn what_is_chosen_is_lighter_than_what_can_be_pressed() {
        let rect = Rect::new(20.0, 30.0, 200.0, PILL);
        for appearance in Appearance::ARPA {
            let skin = appearance.skin();
            let (mut glass, mut wet) = (canvas(), canvas());
            pill(&mut glass, &skin, rect, 1.0, true);
            pill(&mut wet, &skin, rect, 0.0, true);
            liquid(&mut wet, &skin, rect, true);
            let (a, b) = (brightness(&glass, 120, 60), brightness(&wet, 120, 60));
            assert!(b > a * 2, "{}: {a} {b}", appearance.key());
            // Dark labels over the liquid, light ones over the glass.
            assert!(brightness(&wet, 120, 60) > 480);
        }
    }

    #[test]
    fn a_working_button_fills_up_to_its_front() {
        let skin = Appearance::Nacar.skin();
        let rect = Rect::new(20.0, 30.0, 200.0, PILL);
        let mut canvas = canvas();
        liquid_up_to(&mut canvas, &skin, rect, 120.0, true);
        assert!(canvas.pixel(100, 60)[3] > 250);
        assert_eq!(canvas.pixel(140, 60)[3], 0);
    }

    #[test]
    fn a_bubble_fills_from_below() {
        let skin = Appearance::Azul.skin();
        let center = Point::new(60.0, 60.0);
        let paint = |active| {
            let mut canvas = canvas();
            bubble(&mut canvas, &skin, center, 40.0, active, 0.0);
            canvas
        };
        let (rest, half, full) = (paint(0.0), paint(0.5), paint(1.0));
        let low = |c: &Canvas| brightness(c, 60, 84);
        let high = |c: &Canvas| brightness(c, 72, 36);
        assert!(low(&half) > low(&rest) && high(&half) == high(&rest));
        assert!(high(&full) > high(&rest));
    }

    #[test]
    fn a_thread_has_one_weight_along_its_bend() {
        let skin = Appearance::Nacar.skin();
        let mut canvas = Canvas::new(400, 300);
        thread(
            &mut canvas,
            &skin,
            Point::new(10.0, 20.0),
            200.0,
            390.0,
            250.0,
            1.0,
        );
        // Opacity added up over each column of pixels, past the start's fade.
        let column = |x: u32| -> f32 { (0..300).map(|y| f32::from(canvas.pixel(x, y)[3])).sum() };
        let straight = column(300);
        for x in 45..390 {
            let height = |x: f32| 20.0 + 230.0 * smooth(10.0, 200.0, x);
            let slope = height(x as f32 + 1.0) - height(x as f32);
            let expected = straight * (1.0 + slope * slope).sqrt();
            let ratio = column(x) / expected;
            assert!((0.8..1.25).contains(&ratio), "{x}: {ratio}");
        }
    }

    #[test]
    fn history_marks_what_passes_the_limit() {
        let skin = Appearance::Rocio.skin();
        let rect = Rect::new(20.0, 20.0, 300.0, 80.0);
        let warm = |samples: &[Option<f32>]| {
            let mut canvas = canvas();
            history(&mut canvas, &skin, rect, samples, Some(0.5), true);
            let [r, g, _, a] = canvas.pixel(320, (100.0 - 80.0 * samples[9].unwrap()) as u32);
            assert!(a > 200);
            i32::from(r) - i32::from(g)
        };
        assert!(warm(&[Some(0.8); 10]) > warm(&[Some(0.2); 10]) + 40);
        let mut empty = canvas();
        history(&mut empty, &skin, rect, &[None; 10], Some(0.5), true);
        assert!((20..320).any(|x| empty.pixel(x, 60)[3] > 0));
    }

    #[test]
    fn empty_sheet_leaves_canvas_untouched() {
        let skin = Appearance::Rocio.skin();
        let mut canvas = canvas();
        let before = canvas.pixels().to_vec();
        sheet(&mut canvas, &skin, Rect::new(40.0, 40.0, 0.0, 0.0), 16.0);
        assert_eq!(canvas.pixels(), before.as_slice());
    }
}
