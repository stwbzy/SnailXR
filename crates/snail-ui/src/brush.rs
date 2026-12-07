//! Brushstrokes of the «Arpa» menu (plan `ARPA_MENU_PLAN.md`, §4): the body
//! of paint behind the rows, the stroke behind the column and the one behind
//! the row in use.
//!
//! A stroke is computed once as [`Pigment`]: how much of each color of a
//! [`Skin`] every pixel carries, and how opaque it is. Changing the
//! appearance only mixes the colors again, which costs a few additions per
//! pixel instead of the noise behind the bristles.
//!
//! Coordinates are panel pixels from the panel's center, `y` down. Like the
//! rest of the crate only IEEE basic operations, `sqrt` and [`crate::math`]
//! are used, so every device paints the same.

use crate::canvas::Canvas;
use crate::color::Color;
use crate::geom::Rect;
use crate::math;
use crate::skin::Skin;

/// One of the strokes, each a layer of its own.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Stroke {
    /// The wide pass of paint with dry ends behind the whole menu.
    Body,
    /// The notable stroke under the column of bubbles.
    Column,
    /// The stroke under the row in use, centered on `y` = 0.
    Row,
}

impl Stroke {
    pub const ALL: [Self; 3] = [Self::Body, Self::Column, Self::Row];

    /// The panel area the stroke's layer covers.
    pub const fn area(self) -> Rect {
        match self {
            Self::Body => Rect::new(-900.0, -520.0, 1850.0, 1010.0),
            Self::Column => Rect::new(-700.0, -640.0, 250.0, 1240.0),
            Self::Row => Rect::new(-570.0, -70.0, 1400.0, 140.0),
        }
    }

    /// Size of the layer's picture. The body and the row are painted under
    /// the panel's density: they are out of focus behind the text.
    pub const fn size(self) -> (u32, u32) {
        match self {
            Self::Body => (1296, 708),
            Self::Column => (250, 1240),
            Self::Row => (1050, 106),
        }
    }
}

/// Middle of the column at `y`: a gentle arc, as the hand sweeps it.
pub fn column_x(y: f32) -> f32 {
    let t = y / 480.0;
    -604.0 + 34.0 * t * t - 10.0 * t
}

/// Weights of deep, mid, wave, edge and liquid, premultiplied by the last
/// one, the opacity.
type Ink = [f32; 6];

const DEEP: usize = 0;
const MID: usize = 1;
const WAVE: usize = 2;
const EDGE: usize = 3;
const LIQUID: usize = 4;
const ALPHA: usize = 5;

/// `above` painted over `below`.
fn over(below: Ink, above: Ink) -> Ink {
    std::array::from_fn(|i| above[i] + below[i] * (1.0 - above[ALPHA]))
}

fn scaled(ink: Ink, k: f32) -> Ink {
    ink.map(|value| value * k)
}

fn smooth(edge0: f32, edge1: f32, x: f32) -> f32 {
    let t = ((x - edge0) / (edge1 - edge0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Sine of an angle in radians.
fn sin(radians: f32) -> f32 {
    math::sin_cos_turns(radians * std::f32::consts::FRAC_1_PI * 0.5).0
}

fn hash(x: i32, y: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(0x9E37_79B1) ^ (y as u32).wrapping_mul(0x85EB_CA77);
    h = (h ^ (h >> 15)).wrapping_mul(0x2C1B_3C6D);
    h = (h ^ (h >> 12)).wrapping_mul(0x297A_2D39);
    (h >> 8) as f32 / 16_777_216.0
}

/// Value noise in `0..1` with a feature per unit.
fn noise(x: f32, y: f32) -> f32 {
    let (fx, fy) = (x.floor(), y.floor());
    let (ix, iy) = (fx as i32, fy as i32);
    let (tx, ty) = (x - fx, y - fy);
    let (tx, ty) = (tx * tx * (3.0 - 2.0 * tx), ty * ty * (3.0 - 2.0 * ty));
    let top = mix(hash(ix, iy), hash(ix + 1, iy), tx);
    let bottom = mix(hash(ix, iy + 1), hash(ix + 1, iy + 1), tx);
    mix(top, bottom, ty)
}

/// Bristle marks: long along the stroke, fine across it.
fn hairs(along: f32, across: f32) -> f32 {
    0.55 * noise(along * 0.0035, across * 0.16)
        + 0.30 * noise(along * 0.006 + 9.0, across * 0.42)
        + 0.15 * noise(along * 0.012, across * 1.05 + 4.0)
}

/// Height of the crest of wave `k` at `x`.
fn crest(x: f32, k: f32) -> f32 {
    44.0 * sin(x * 0.0031 + k * 1.9 + 1.1)
        + 23.0 * sin(x * 0.0067 - k * 2.3 - 0.6)
        + 9.0 * sin(x * 0.0131 + k)
}

/// A sheet of silk falling from its crest, lit along the edge. `edge` is how
/// much of the edge color is in it.
fn sheet(x: f32, y: f32, k: f32, top: f32, height: f32, edge: f32, opacity: f32) -> Ink {
    let tilt = if k % 2.0 == 1.0 { 0.05 } else { -0.05 };
    let d = y - top - crest(x, k) - tilt * x;
    if d < -4.0 {
        return [0.0; 6];
    }
    let inside = smooth(-1.4, 1.4, d);
    let fall = height * (0.65 + 0.5 * noise(x * 0.0022 + k * 5.0, 3.0));
    let body = inside * (0.80 * math::exp(-d / fall * 2.6) + 0.20 * math::exp(-d / fall));
    let body = body * (0.55 + 0.85 * smooth(0.22, 0.80, hairs(x, d * 0.55 + k * 90.0)));
    let line = smooth(3.0, 0.2, d.abs()) * (0.45 + 0.55 * noise(x * 0.004 + k * 3.0, k));
    let light = (body + line * 0.75) * opacity;
    let mut ink = [0.0; 6];
    ink[WAVE] = light * (1.0 - edge);
    ink[EDGE] = light * edge;
    ink[ALPHA] = (body * 0.60 + line * 0.4) * opacity;
    ink
}

/// The wide pass of paint at a point.
fn body(x: f32, y: f32) -> Ink {
    let bristle = hairs(x, y * 0.62);
    let top = -484.0 + 16.0 * sin(x * 0.0042 + 0.6) + 7.0 * sin(x * 0.011);
    let bottom = 466.0 + 18.0 * sin(x * 0.0038 + 2.1) + 6.0 * sin(x * 0.0125);
    let right = 780.0 + 120.0 * (noise(y * 0.013, 2.0) - 0.5) + 170.0 * (bristle - 0.5);
    let left = -742.0 + 90.0 * (noise(y * 0.011, 8.0) - 0.5) - 120.0 * (bristle - 0.5);
    let mut cover = smooth(26.0, -60.0, x - right) * smooth(-26.0, 60.0, x - left);
    let edge = (y - top).min(bottom - y) + 30.0 * (hairs(x, y * 1.3) - 0.5) + 8.0;
    cover *= smooth(-4.0, 46.0, edge);
    let corner = math::length(
        ((x - 20.0).abs() - 640.0).max(0.0) / 150.0,
        ((y + 14.0).abs() - 348.0).max(0.0) / 130.0,
    );
    cover *= smooth(1.28, 0.72, corner + 0.55 * (0.5 - bristle));
    if cover <= 0.0 {
        return [0.0; 6];
    }
    // The night behind the text: lighter in the middle, with a glow.
    let v = y / 480.0;
    let mid = (0.48 + 0.27 * smooth(-1.1, 0.0, v)) * (1.0 - 0.92 * smooth(-0.05, 1.0, v));
    let (gx, gy) = ((x - 330.0) / 430.0, (y + 110.0) / 250.0);
    let grain = 0.90 + 0.44 * (bristle - 0.5);
    let mut ink = [0.0; 6];
    ink[DEEP] = (1.0 - mid) * grain;
    ink[MID] = mid * grain;
    ink[WAVE] = 0.20 * math::exp(-(gx * gx + gy * gy)) * grain;
    ink[ALPHA] = 1.0;
    // Blending is linear in the headset, so a world in daylight shines
    // through more than the number suggests.
    let mut ink = scaled(ink, 0.97 * cover);
    let waves = over(
        over(
            sheet(x, y, 0.0, -372.0, 250.0, 0.0, 0.44),
            sheet(x, y, 2.0, -70.0, 250.0, 0.25, 0.22),
        ),
        sheet(x, y, 5.0, 222.0, 210.0, 0.0, 0.38),
    );
    // Quieter where the rows are read.
    let quiet = mix(1.0, 0.55, smooth(700.0, 300.0, (x - 60.0).abs()));
    let light = quiet * smooth(0.0, 0.9, cover) * 0.86;
    for channel in [WAVE, EDGE] {
        ink[channel] += waves[channel] * light;
    }
    ink
}

/// The stroke under the column, and where its iridescence is (turns).
fn column(x: f32, y: f32) -> (Ink, f32) {
    let t = (590.0 - y) / 1230.0;
    if t <= 0.0 || t >= 1.0 {
        return ([0.0; 6], 0.0);
    }
    let taper = t * t * t * t.sqrt();
    let width = 66.0 * (1.0 - taper) * mix(0.55, 1.0, smooth(0.0, 0.22, t)) + 1.0;
    let d = x - column_x(y);
    if d.abs() > width + 30.0 {
        return ([0.0; 6], 0.0);
    }
    let bristle = hairs(y * 0.85, d * 1.15 + 200.0);
    let dry = smooth(0.02, 0.15, t + 0.42 * (bristle - 0.62)) * smooth(1.0, 0.88, t);
    let ragged = d.abs() + 9.0 * (bristle - 0.5);
    let alpha = smooth(width + 2.0, width - 5.0, ragged) * dry;
    let u = d / width;
    let wave = mix(0.65, 1.12, smooth(-0.9, 0.7, u));
    let mid = 0.35 * (1.0 - smooth(-0.9, 0.7, u));
    let shape = (0.62 + 0.70 * bristle) * mix(0.50, 1.12, smooth(0.30, 0.98, u.abs()));
    let fall = 0.70 + 0.45 * smooth(560.0, -420.0, y);
    let mut ink = [0.0; 6];
    ink[MID] = mid * shape * fall;
    ink[WAVE] = wave * shape * fall;
    ink[EDGE] = 0.50 * smooth(3.5, 0.5, (ragged - width + 4.0).abs()) * fall;
    ink[LIQUID] = 0.16 * smooth(0.10, 0.0, (u - 0.46).abs()) * fall;
    ink[ALPHA] = 1.0;
    let ink = scaled(ink, alpha * 0.97);
    // A soft shadow lifts it from the paint behind.
    let mut shadow = [0.0; 6];
    shadow[ALPHA] = smooth(26.0, 0.0, d.abs() - width) * 0.35 * dry;
    (over(shadow, ink), u * 0.35 + y * 0.0006 + 2.0)
}

/// The stroke under the row in use.
fn row(x: f32, y: f32) -> Ink {
    const FROM: f32 = -560.0;
    const TO: f32 = 705.0;
    let y = y - 5.0 * sin(x * 0.006 + 1.0);
    let bristle = hairs(x * 0.8 + 310.0, y * 0.9 + 40.0);
    let t = (x - FROM) / (TO - FROM);
    let half = (53.0 + 5.0 * sin(x * 0.0045 + 1.0)) * smooth(-0.02, 0.10, t);
    let cover = smooth(half + 3.0, half - 9.0, y.abs() + 18.0 * (bristle - 0.5));
    let end = smooth(
        30.0,
        -120.0,
        x - TO + 230.0 * (0.5 - bristle) + y.abs() * 0.5,
    );
    let start = smooth(FROM, FROM + 20.0, x);
    let alpha = cover * end * start * (0.58 + 0.36 * smooth(0.2, 0.75, bristle));
    let liquid = 0.06 + 0.18 * smooth(0.35, 0.85, bristle);
    // Bright only over the name: text is read on the rest.
    let light = 0.53 + 0.10 * smooth(40.0, -30.0, y) + 0.36 * smooth(-34.0, -54.0, y);
    let rim = smooth(3.0, 0.0, (y + half - 5.0 + 6.0 * (bristle - 0.5)).abs())
        * end
        * smooth(FROM, FROM + 140.0, x)
        * 0.50;
    let mut ink = [0.0; 6];
    ink[WAVE] = (1.0 - liquid) * light * alpha;
    ink[LIQUID] = liquid * light * alpha;
    ink[EDGE] = rim;
    ink[ALPHA] = (alpha + rim * 0.5).min(1.0);
    ink
}

/// Fixed-point one of the stored weights: they reach 1.5 where light adds up.
const ONE: f32 = 32_768.0;

/// A stroke without its colors.
pub struct Pigment {
    size: (u32, u32),
    /// Weights of [`Ink`] and the phase of the iridescence, per pixel.
    pixels: Vec<[u16; 7]>,
}

impl Pigment {
    /// Computes `stroke`, sharing the rows among a few threads.
    pub fn new(stroke: Stroke) -> Self {
        let (width, height) = stroke.size();
        let area = stroke.area();
        let (sx, sy) = (area.w / width as f32, area.h / height as f32);
        let mut pixels = vec![[0_u16; 7]; width as usize * height as usize];
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().clamp(1, 4));
        let rows = (height as usize).div_ceil(threads);
        let paint = |first: usize, out: &mut [[u16; 7]]| {
            for (index, pixel) in out.iter_mut().enumerate() {
                let x = area.x + ((index % width as usize) as f32 + 0.5) * sx;
                let y = area.y + ((first + index / width as usize) as f32 + 0.5) * sy;
                let (ink, phase) = match stroke {
                    Stroke::Body => (body(x, y), 0.0),
                    Stroke::Column => column(x, y),
                    Stroke::Row => (row(x, y), 0.0),
                };
                let store = |value: f32| (value * ONE + 0.5).clamp(0.0, 65_535.0) as u16;
                for (slot, value) in pixel.iter_mut().zip(ink) {
                    *slot = store(value);
                }
                pixel[6] = store(phase - phase.floor());
            }
        };
        std::thread::scope(|scope| {
            for (index, out) in pixels.chunks_mut(rows * width as usize).enumerate() {
                scope.spawn(move || paint(index * rows, out));
            }
        });
        Self {
            size: (width, height),
            pixels,
        }
    }

    /// The stroke in the colors of `skin`.
    pub fn paint(&self, skin: &Skin) -> Canvas {
        let channel = |color: Color| [color.r, color.g, color.b].map(|c| f32::from(c) / ONE);
        let colors = [skin.deep, skin.mid, skin.wave, skin.edge, skin.liquid].map(channel);
        let rim = skin
            .rim
            .map(|c| [c.r, c.g, c.b].map(|c| f32::from(c) / 255.0));
        let (width, height) = self.size;
        let mut canvas = Canvas::new(width, height);
        canvas.write_pixels(|index| {
            let pixel = self.pixels[index];
            let alpha = f32::from(pixel[ALPHA]) * 255.0 / ONE;
            if alpha < 0.5 && pixel[EDGE] == 0 {
                return [0; 4];
            }
            // Dither: the night is dark and smooth, and 8 bits would band.
            let dither = hash(index as i32, 77);
            let mut out = [0_u8; 4];
            let tint =
                (skin.nacre && pixel[6] != 0).then(|| iridescence(&rim, f32::from(pixel[6]) / ONE));
            for (c, slot) in out.iter_mut().take(3).enumerate() {
                let mut value = 0.0;
                for (color, weight) in colors.iter().zip(pixel) {
                    value += color[c] * f32::from(weight);
                }
                if let Some(tint) = tint {
                    value *= 0.3 + 0.7 * (0.75 + 0.55 * tint[c]);
                }
                *slot = (value + dither).clamp(0.0, 255.0) as u8;
            }
            out[3] = (alpha + 0.5).clamp(0.0, 255.0) as u8;
            out
        });
        canvas
    }
}

/// The glass colors around the circle, `t` in turns.
pub(crate) fn iridescence(rim: &[[f32; 3]; 3], t: f32) -> [f32; 3] {
    let t = (t - t.floor()) * 3.0;
    let from = (t as usize).min(2);
    let u = smooth(0.0, 1.0, t - from as f32);
    std::array::from_fn(|c| mix(rim[from][c], rim[(from + 1) % 3][c], u))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{canvas_hash, Appearance};

    #[test]
    fn strokes_end_before_their_layer_does() {
        for stroke in Stroke::ALL {
            let canvas = Pigment::new(stroke).paint(&Appearance::Nacar.skin());
            let (width, height) = stroke.size();
            assert_eq!((canvas.width(), canvas.height()), (width, height));
            let faint = |x: u32, y: u32| canvas.pixel(x, y)[3] < 40;
            let sides = (0..height).all(|y| faint(0, y) && faint(width - 1, y));
            let ends = (0..width).all(|x| faint(x, 0) && faint(x, height - 1));
            assert!(sides && ends, "{stroke:?} is cut by its layer");
        }
    }

    #[test]
    fn the_paint_is_opaque_and_dark_behind_every_row() {
        let area = Stroke::Body.area();
        let (width, height) = Stroke::Body.size();
        let pigment = Pigment::new(Stroke::Body);
        let row = Pigment::new(Stroke::Row);
        let (row_area, row_size) = (Stroke::Row.area(), Stroke::Row.size());
        for appearance in Appearance::ARPA {
            let skin = appearance.skin();
            let canvas = pigment.paint(&skin);
            let row_canvas = row.paint(&skin);
            let mut worst = f32::MAX;
            for y in (-420..=415).step_by(30) {
                for x in (-430..=660).step_by(30) {
                    let px = ((x as f32 - area.x) / area.w * width as f32) as u32;
                    let py = ((y as f32 - area.y) / area.h * height as f32) as u32;
                    let [r, g, b, a] = canvas.pixel(px, py);
                    assert!(a > 225, "{} at {x},{y}: {a}", appearance.key());
                    let ratio = contrast(skin.ink, Color::rgb(r, g, b));
                    assert!(ratio >= 5.0, "{} at {x},{y}: {ratio}", appearance.key());
                    // With the stroke of the row in use under it.
                    let (u, v) = (x as f32 - row_area.x, (y % 40) as f32 - row_area.y);
                    let [sr, sg, sb, sa] = row_canvas.pixel(
                        (u / row_area.w * row_size.0 as f32) as u32,
                        (v / row_area.h * row_size.1 as f32) as u32,
                    );
                    let keep = |below: u8| ((u32::from(below) * u32::from(255 - sa)) / 255) as u8;
                    let mixed = Color::rgb(
                        sr.saturating_add(keep(r)),
                        sg.saturating_add(keep(g)),
                        sb.saturating_add(keep(b)),
                    );
                    worst = worst.min(contrast(skin.ink, mixed));
                }
            }
            println!("{}: {worst:.2} over the row in use", appearance.key());
            assert!(worst >= 4.5, "{}: {worst}", appearance.key());
        }
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let luminance = |c: Color| {
            let channel = |v: u8| {
                let c = f32::from(v) / 255.0;
                if c <= 0.04045 {
                    c / 12.92
                } else {
                    ((c + 0.055) / 1.055).powf(2.4)
                }
            };
            0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b)
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn painting_is_the_same_every_time_and_follows_the_skin() {
        let pigment = Pigment::new(Stroke::Row);
        let hash = |a: Appearance| canvas_hash(&pigment.paint(&a.skin()));
        assert_eq!(hash(Appearance::Rojo), hash(Appearance::PinkBubblegum));
        assert_ne!(hash(Appearance::Rojo), hash(Appearance::Azul));
        let again = Pigment::new(Stroke::Row);
        assert!(again.pixels == pigment.pixels);
    }
}
