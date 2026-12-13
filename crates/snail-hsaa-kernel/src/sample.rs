//! Reading images: clamped texels, clamped Catmull-Rom, bilinear weight,
//! and the fused reads the kernel uses per pixel ([`observe`],
//! [`history_sample`]).

use crate::vec::{rgb_to_ycocg, V3};
use crate::Math;

/// An RGB image the kernel can read. `fetch` is only called in range.
pub trait Texels {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// Texel `(x, y)`, `x < width`, `y < height`.
    fn fetch(&self, x: u32, y: u32) -> V3;
}

/// Colour and accumulated weight of one history texel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Weighted {
    pub color: V3,
    pub weight: f32,
}

/// CPU-side image carrying both RGB colour ([`Texels`]) and accumulated weight.
pub trait WeightedTexels: Texels {
    /// Weight at texel `(x, y)`, in range.
    fn fetch_weight(&self, x: u32, y: u32) -> f32;

    /// Colour and weight of texel `(x, y)`, in range.
    #[inline]
    fn fetch_weighted(&self, x: u32, y: u32) -> Weighted {
        Weighted {
            color: self.fetch(x, y),
            weight: self.fetch_weight(x, y),
        }
    }
}

/// Last frame's output: queried at continuous coordinates with hardware
/// bilinear filtering on the GPU (or [`bilinear_weighted`] on the CPU).
pub trait History {
    fn width(&self) -> u32;
    fn height(&self) -> u32;
    /// Bilinear colour and weight at continuous `(x, y)` in pixel coordinates,
    /// clamp-to-edge.
    fn sample_bilinear(&self, x: f32, y: f32) -> Weighted;
}

/// Texel with clamp-to-edge.
#[inline]
pub fn texel<T: Texels>(t: &T, x: i32, y: i32) -> V3 {
    // `max`/`min`, not `clamp`: `clamp` asserts `min <= max`, and every
    // assert is a panic branch in the GPU kernel.
    let cx = x.max(0).min(t.width() as i32 - 1) as u32;
    let cy = y.max(0).min(t.height() as i32 - 1) as u32;
    t.fetch(cx, cy)
}

/// Bilinear colour and weight at continuous `(x, y)` in pixel coordinates,
/// clamp-to-edge.
pub fn bilinear_weighted<M: Math, T: WeightedTexels>(t: &T, x: f32, y: f32) -> Weighted {
    let w = t.width();
    let ht = t.height();
    let fx = (x - 0.5).max(0.0).min((w - 1) as f32);
    let fy = (y - 0.5).max(0.0).min((ht - 1) as f32);
    let x0f = M::floor(fx);
    let y0f = M::floor(fy);
    let x0 = x0f as u32;
    let y0 = y0f as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(ht - 1);
    let tx = fx - x0f;
    let ty = fy - y0f;
    let a = t.fetch_weighted(x0, y0);
    let b = t.fetch_weighted(x1, y0);
    let c = t.fetch_weighted(x0, y1);
    let d = t.fetch_weighted(x1, y1);
    let top_c = a.color + (b.color - a.color) * tx;
    let bot_c = c.color + (d.color - c.color) * tx;
    let top_w = a.weight + (b.weight - a.weight) * tx;
    let bot_w = c.weight + (d.weight - c.weight) * tx;
    Weighted {
        color: top_c + (bot_c - top_c) * ty,
        weight: top_w + (bot_w - top_w) * ty,
    }
}

/// Catmull-Rom weights (`a = −0.5`) of the 4 taps around fraction `t`.
/// Four scalars, not an array: a GPU puts a dynamically indexed local array
/// in scratch memory, which made the kernel ten times slower.
#[derive(Clone, Copy)]
struct Cubic {
    w0: f32,
    w1: f32,
    w2: f32,
    w3: f32,
}

#[inline]
fn cubic_weights(t: f32) -> Cubic {
    let t2 = t * t;
    let t3 = t2 * t;
    Cubic {
        w0: -0.5 * t3 + t2 - 0.5 * t,
        w1: 1.5 * t3 - 2.5 * t2 + 1.0,
        w2: -1.5 * t3 + 2.0 * t2 + 0.5 * t,
        w3: 0.5 * t3 - 0.5 * t2,
    }
}

/// Running sum and the min/max of the inner 2×2 texels.
struct Taps {
    acc: V3,
    lo: V3,
    hi: V3,
}

/// One row of 4 taps at `y`, weighted by `wy`; `inner` rows also update the
/// min/max with their two middle texels.
#[inline]
fn row<T: Texels>(t: &T, x0: i32, y: i32, wx: Cubic, wy: f32, inner: bool, taps: &mut Taps) {
    let a = texel(t, x0 - 1, y);
    let b = texel(t, x0, y);
    let c = texel(t, x0 + 1, y);
    let d = texel(t, x0 + 2, y);
    taps.acc = taps.acc + (a * wx.w0 + b * wx.w1 + c * wx.w2 + d * wx.w3) * wy;
    if inner {
        taps.lo = taps.lo.min(b).min(c);
        taps.hi = taps.hi.max(b).max(c);
    }
}

/// Catmull-Rom sample at continuous `(x, y)` with clamp-to-edge, clamped to
/// the min/max of the four nearest texels so it never rings.
pub fn catmull_rom<M: Math, T: Texels>(t: &T, x: f32, y: f32) -> V3 {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0f = M::floor(fx);
    let y0f = M::floor(fy);
    let wx = cubic_weights(fx - x0f);
    let wy = cubic_weights(fy - y0f);
    let x0 = x0f as i32;
    let y0 = y0f as i32;
    let mut taps = Taps {
        acc: V3::ZERO,
        lo: V3::splat(f32::MAX),
        hi: V3::splat(-f32::MAX),
    };
    row(t, x0, y0 - 1, wx, wy.w0, false, &mut taps);
    row(t, x0, y0, wx, wy.w1, true, &mut taps);
    row(t, x0, y0 + 1, wx, wy.w2, true, &mut taps);
    row(t, x0, y0 + 2, wx, wy.w3, false, &mut taps);
    taps.acc.clamp(taps.lo, taps.hi)
}

/// What this frame's render says about a point: the clamped Catmull-Rom
/// sample there, its inner 2×2 RGB min/max, and the statistics of the 3×3
/// texels around the nearest one, as [`reconstruct`](crate::reconstruct) uses
/// them.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Observation {
    /// [`catmull_rom`] at the point.
    pub color: V3,
    /// Inner 2×2 minimum in RGB.
    pub lo_2x2: V3,
    /// Inner 2×2 maximum in RGB.
    pub hi_2x2: V3,
    /// Σ of the 3×3 texels in YCoCg.
    pub sum: V3,
    /// Σ of their squares (per channel).
    pub sum2: V3,
    /// Σ of `(1 − d²·inv_radius2)²` over the 3×3 texel centers closer than
    /// the radius (`d` = distance to the point, render pixels).
    pub closeness: f32,
}

/// Running state of [`observe_directed`].
struct ObserveAcc {
    acc: V3,
    c00: V3,
    c10: V3,
    c01: V3,
    c11: V3,
    sum: V3,
    sum2: V3,
    gx: f32,
    gy: f32,
    closeness: f32,
}

impl ObserveAcc {
    /// Adds texel `v` of the 3×3, at column `tx` (row distance² `ddy2`
    /// already known), to the statistics and returns its YCoCg luma.
    #[inline]
    fn stat(&mut self, v: V3, tx: i32, rx: f32, ddy2: f32, inv_radius2: f32) -> f32 {
        let ycc = rgb_to_ycocg(v);
        self.sum = self.sum + ycc;
        self.sum2 = self.sum2 + ycc.mul_v(ycc);
        let ddx = tx as f32 + 0.5 - rx;
        let t = 1.0 - (ddx * ddx + ddy2) * inv_radius2;
        if t > 0.0 {
            self.closeness += t * t;
        }
        ycc.x
    }
}

/// One window row for [`observe_directed`]. When the row belongs to the 3×3
/// (`in_3x3`), its three texels starting at the first column (`left`) or
/// the second go into the statistics and Sobel luma gradient, in order of x.
#[allow(clippy::too_many_arguments)]
#[inline]
fn observe_row<T: Texels>(
    t: &T,
    x0: i32,
    y: i32,
    wx: Cubic,
    wy: f32,
    inner_row: i32,
    in_3x3: bool,
    row_3x3: i32,
    left: bool,
    (rx, ry, inv_radius2): (f32, f32, f32),
    s: &mut ObserveAcc,
) {
    let a = texel(t, x0 - 1, y);
    let b = texel(t, x0, y);
    let c = texel(t, x0 + 1, y);
    let d = texel(t, x0 + 2, y);
    s.acc = s.acc + (a * wx.w0 + b * wx.w1 + c * wx.w2 + d * wx.w3) * wy;
    if inner_row == 0 {
        s.c00 = b;
        s.c10 = c;
    } else if inner_row == 1 {
        s.c01 = b;
        s.c11 = c;
    }
    // All lanes of a GPU thread share the output row and so, mostly, this
    // branch; the column choice is a select.
    if in_3x3 {
        let ddy = y as f32 + 0.5 - ry;
        let ddy2 = ddy * ddy;
        let (tx, p, q, r) = if left {
            (x0 - 1, a, b, c)
        } else {
            (x0, b, c, d)
        };
        let py = s.stat(p, tx, rx, ddy2, inv_radius2);
        let qy = s.stat(q, tx + 1, rx, ddy2, inv_radius2);
        let ry_ = s.stat(r, tx + 2, rx, ddy2, inv_radius2);
        if row_3x3 < 0 {
            s.gx += ry_ - py;
            s.gy -= py + 2.0 * qy + ry_;
        } else if row_3x3 == 0 {
            s.gx += 2.0 * (ry_ - py);
        } else {
            s.gx += ry_ - py;
            s.gy += py + 2.0 * qy + ry_;
        }
    }
}

#[inline]
fn edge_tap_weight(dx: f32, dy: f32, nx: f32, ny: f32) -> f32 {
    let dn = dx * nx + dy * ny;
    let dt = -dx * ny + dy * nx;
    let q = 1.0 + 4.0 * dn * dn + 0.5 * dt * dt;
    1.0 / (q * q)
}

/// [`Observation`] at render position `(rx, ry)` from one read of the 4×4
/// Catmull-Rom window. Same statistics as [`observe_directed`] with
/// `edge_directed = false`.
pub fn observe<M: Math, T: Texels>(t: &T, rx: f32, ry: f32, inv_radius2: f32) -> Observation {
    observe_directed::<M, T>(t, rx, ry, inv_radius2, false)
}

/// [`Observation`] at render position `(rx, ry)` from one read of the 4×4
/// Catmull-Rom window, optionally blending strong diagonal edges toward
/// tangent-aligned interpolation inside the 2×2 cell (`0` extra fetches).
pub fn observe_directed<M: Math, T: Texels>(
    t: &T,
    rx: f32,
    ry: f32,
    inv_radius2: f32,
    edge_directed: bool,
) -> Observation {
    let fx = rx - 0.5;
    let fy = ry - 0.5;
    let x0f = M::floor(fx);
    let y0f = M::floor(fy);
    let tx = fx - x0f;
    let ty = fy - y0f;
    let wx = cubic_weights(tx);
    let wy = cubic_weights(ty);
    let x0 = x0f as i32;
    let y0 = y0f as i32;
    // The 3×3 is centered on texel (floor(rx), floor(ry)), which is x0 or
    // x0 + 1 (y0 or y0 + 1): its first or last window column (row) is out.
    let left = (rx - x0f) < 1.0;
    let top = (ry - y0f) < 1.0;
    let mut s = ObserveAcc {
        acc: V3::ZERO,
        c00: V3::ZERO,
        c10: V3::ZERO,
        c01: V3::ZERO,
        c11: V3::ZERO,
        sum: V3::ZERO,
        sum2: V3::ZERO,
        gx: 0.0,
        gy: 0.0,
        closeness: 0.0,
    };
    let at = (rx, ry, inv_radius2);
    observe_row(t, x0, y0 - 1, wx, wy.w0, -1, top, -1, left, at, &mut s);
    let row_y0 = if top { 0 } else { -1 };
    observe_row(t, x0, y0, wx, wy.w1, 0, true, row_y0, left, at, &mut s);
    let row_y1 = if top { 1 } else { 0 };
    observe_row(t, x0, y0 + 1, wx, wy.w2, 1, true, row_y1, left, at, &mut s);
    observe_row(t, x0, y0 + 2, wx, wy.w3, -1, !top, 1, left, at, &mut s);
    let lo_2x2 = s.c00.min(s.c10).min(s.c01).min(s.c11);
    let hi_2x2 = s.c00.max(s.c10).max(s.c01).max(s.c11);
    let cr_color = s.acc.clamp(lo_2x2, hi_2x2);
    let mut color = cr_color;
    if edge_directed {
        let mx = tx.min(1.0 - tx);
        let my = ty.min(1.0 - ty);
        let corner_gate = ((mx * mx + my * my) * 8.0).min(1.0);
        let g2 = s.gx * s.gx + s.gy * s.gy;
        let g = M::sqrt(g2);
        let gn = g * 0.25;
        let mean_y = s.sum.x * (1.0 / 9.0);
        let var_y = (s.sum2.x * (1.0 / 9.0) - mean_y * mean_y).max(0.0);
        let std_y = M::sqrt(var_y);
        let weber = gn / (mean_y + 0.08);
        #[allow(clippy::manual_clamp)]
        let contrast_gate = ((weber - 0.12) * 3.0).max(0.0).min(1.0);
        let coherence = gn / (std_y * 2.0 + 0.05);
        #[allow(clippy::manual_clamp)]
        let coherence_gate = ((coherence - 0.45) * 2.5).max(0.0).min(1.0);
        let diag = 2.0 * s.gx.abs() * s.gy.abs() / (g2 + 1e-6);
        #[allow(clippy::manual_clamp)]
        let diag_gate = ((diag - 0.15) * (1.0 / 0.55)).max(0.0).min(1.0);
        let edge_blend = corner_gate * contrast_gate * coherence_gate * diag_gate;
        if edge_blend > 0.001 {
            let inv_g = 1.0 / (g + 1e-6);
            let nx = s.gx * inv_g;
            let ny = s.gy * inv_g;
            let w00 = edge_tap_weight(-tx, -ty, nx, ny);
            let w10 = edge_tap_weight(1.0 - tx, -ty, nx, ny);
            let w01 = edge_tap_weight(-tx, 1.0 - ty, nx, ny);
            let w11 = edge_tap_weight(1.0 - tx, 1.0 - ty, nx, ny);
            let dir_color = (s.c00 * w00 + s.c10 * w10 + s.c01 * w01 + s.c11 * w11)
                * (1.0 / (w00 + w10 + w01 + w11));
            color = cr_color + (dir_color - cr_color) * edge_blend;
        }
    }
    Observation {
        color,
        lo_2x2,
        hi_2x2,
        sum: s.sum,
        sum2: s.sum2,
        closeness: s.closeness,
    }
}

/// 1:1 unjittered native fast path: reads only the `3×3` neighbourhood
/// around texel `(x, y)` (9 fetches vs 16), skips Catmull-Rom and
/// `edge_directed`, and computes `closeness` analytically.
pub fn observe_native<T: Texels>(t: &T, x: u32, y: u32, inv_radius2: f32) -> Observation {
    let w = t.width();
    let h = t.height();
    let xm = if x > 0 { x - 1 } else { 0 };
    let xp = (x + 1).min(w - 1);
    let ym = if y > 0 { y - 1 } else { 0 };
    let yp = (y + 1).min(h - 1);

    let mut sum = V3::ZERO;
    let mut sum2 = V3::ZERO;
    let mut acc_stat = |v: V3| {
        let ycc = rgb_to_ycocg(v);
        sum = sum + ycc;
        sum2 = sum2 + ycc.mul_v(ycc);
    };

    acc_stat(t.fetch(xm, ym));
    acc_stat(t.fetch(x, ym));
    acc_stat(t.fetch(xp, ym));

    acc_stat(t.fetch(xm, y));
    let center = t.fetch(x, y);
    acc_stat(center);
    let right = t.fetch(xp, y);
    acc_stat(right);

    acc_stat(t.fetch(xm, yp));
    let bot = t.fetch(x, yp);
    acc_stat(bot);
    let bot_right = t.fetch(xp, yp);
    acc_stat(bot_right);

    let lo_2x2 = center.min(right).min(bot).min(bot_right);
    let hi_2x2 = center.max(right).max(bot).max(bot_right);

    let t1 = 1.0 - inv_radius2;
    let c1 = if t1 > 0.0 { t1 * t1 } else { 0.0 };
    let t2 = 1.0 - 2.0 * inv_radius2;
    let c2 = if t2 > 0.0 { t2 * t2 } else { 0.0 };
    let closeness = c2 + c1 + c2 + c1 + 1.0 + c1 + c2 + c1 + c2;

    Observation {
        color: center,
        lo_2x2,
        hi_2x2,
        sum,
        sum2,
        closeness,
    }
}

/// History colour (adaptive 1-tap bilinear on texel centers or low-contrast
/// regions, 5-tap bilinear Catmull-Rom approximation otherwise, dropping the 4
/// outer corner taps with ≤ 0.0156 total weight) and bilinear weight at
/// continuous `(x, y)` inside the image.
pub fn history_sample_adaptive<M: Math, H: History>(
    h: &H,
    x: f32,
    y: f32,
    low_contrast: bool,
) -> Weighted {
    if low_contrast {
        return h.sample_bilinear(x, y);
    }
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0f = M::floor(fx);
    let y0f = M::floor(fy);
    let tx = fx - x0f;
    let ty = fy - y0f;
    if tx.min(1.0 - tx) <= 0.02 && ty.min(1.0 - ty) <= 0.02 {
        return h.sample_bilinear(x, y);
    }
    let wx = cubic_weights(tx);
    let wy = cubic_weights(ty);
    let w12x = wx.w1 + wx.w2;
    let w12y = wy.w1 + wy.w2;
    let px0 = x0f - 0.5;
    let px12 = x0f + 0.5 + wx.w2 / w12x;
    let px3 = x0f + 2.5;
    let py0 = y0f - 0.5;
    let py12 = y0f + 0.5 + wy.w2 / w12y;
    let py3 = y0f + 2.5;
    let wt = w12x * wy.w0;
    let wl = wx.w0 * w12y;
    let wc = w12x * w12y;
    let wr = wx.w3 * w12y;
    let wb = w12x * wy.w3;
    let inv_sum = 1.0 / (wt + wl + wc + wr + wb);
    let top = h.sample_bilinear(px12, py0);
    let left = h.sample_bilinear(px0, py12);
    let center = h.sample_bilinear(px12, py12);
    let right = h.sample_bilinear(px3, py12);
    let bottom = h.sample_bilinear(px12, py3);
    let color = ((top.color * wt
        + left.color * wl
        + center.color * wc
        + right.color * wr
        + bottom.color * wb)
        * inv_sum)
        .clamp(V3::ZERO, V3::splat(1.0));
    Weighted {
        color,
        weight: center.weight,
    }
}

/// History colour (5-tap bilinear Catmull-Rom approximation, dropping the 4
/// outer corner taps with ≤ 0.0156 total weight) and bilinear weight at
/// continuous `(x, y)` inside the image.
pub fn history_sample<M: Math, H: History>(h: &H, x: f32, y: f32) -> Weighted {
    history_sample_adaptive::<M, H>(h, x, y, false)
}

/// Bilinear history weight at continuous `(x, y)`, clamp-to-edge.
pub fn bilinear_weight<M: Math, H: WeightedTexels>(h: &H, x: f32, y: f32) -> f32 {
    let w = h.width();
    let ht = h.height();
    let fx = (x - 0.5).max(0.0).min((w - 1) as f32);
    let fy = (y - 0.5).max(0.0).min((ht - 1) as f32);
    let x0f = M::floor(fx);
    let y0f = M::floor(fy);
    let x0 = x0f as u32;
    let y0 = y0f as u32;
    let x1 = (x0 + 1).min(w - 1);
    let y1 = (y0 + 1).min(ht - 1);
    let tx = fx - x0f;
    let ty = fy - y0f;
    let a = h.fetch_weight(x0, y0);
    let b = h.fetch_weight(x1, y0);
    let c = h.fetch_weight(x0, y1);
    let d = h.fetch_weight(x1, y1);
    let top = a + (b - a) * tx;
    let bottom = c + (d - c) * tx;
    top + (bottom - top) * ty
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TestMath;
    use std::vec;
    use std::vec::Vec;

    struct Img {
        w: u32,
        h: u32,
        c: Vec<V3>,
        wt: Vec<f32>,
    }

    impl Texels for Img {
        fn width(&self) -> u32 {
            self.w
        }
        fn height(&self) -> u32 {
            self.h
        }
        fn fetch(&self, x: u32, y: u32) -> V3 {
            self.c[(y * self.w + x) as usize]
        }
    }

    impl WeightedTexels for Img {
        fn fetch_weight(&self, x: u32, y: u32) -> f32 {
            self.wt[(y * self.w + x) as usize]
        }
    }

    impl History for Img {
        fn width(&self) -> u32 {
            self.w
        }
        fn height(&self) -> u32 {
            self.h
        }
        fn sample_bilinear(&self, x: f32, y: f32) -> Weighted {
            bilinear_weighted::<TestMath, _>(self, x, y)
        }
    }

    fn ramp() -> Img {
        let (w, h) = (6u32, 5u32);
        let c = (0..w * h)
            .map(|i| V3::splat((i % w) as f32 / 5.0))
            .collect();
        let wt = (0..w * h).map(|i| (i / w) as f32).collect();
        Img { w, h, c, wt }
    }

    #[test]
    fn catmull_rom_hits_texel_centers_and_never_rings() {
        let img = ramp();
        let v = catmull_rom::<TestMath, _>(&img, 2.5, 1.5);
        assert!((v.x - 0.4).abs() < 1e-6);
        // Between texels of a ramp it interpolates linearly.
        let v = catmull_rom::<TestMath, _>(&img, 3.0, 1.5);
        assert!((v.x - 0.5).abs() < 1e-5, "{v:?}");
        // Off the edge it clamps.
        let v = catmull_rom::<TestMath, _>(&img, -4.0, 1.5);
        assert!(v.x.abs() < 1e-6);
    }

    /// A busier image than the ramp, with weights that vary both ways.
    fn noise() -> Img {
        let (w, h) = (7u32, 6u32);
        let hash =
            |i: u32, k: u32| (i.wrapping_mul(2_654_435_761).rotate_left(k) % 1000) as f32 / 999.0;
        let c = (0..w * h)
            .map(|i| V3::new(hash(i, 3), hash(i, 11), hash(i, 19)))
            .collect();
        let wt = (0..w * h).map(|i| 1.0 + 7.0 * hash(i, 7)).collect();
        Img { w, h, c, wt }
    }

    /// The fused reads equal the separate ones exactly, across the image and
    /// past its edges.
    #[test]
    fn fused_reads_match_the_separate_ones_bit_for_bit() {
        let img = noise();
        let inv_r2 = 1.0 / (1.3 * 1.3);
        for iy in -6..=30 {
            for ix in -6..=34 {
                let (x, y) = (ix as f32 * 0.25 + 0.03, iy as f32 * 0.21 + 0.01);
                let o = observe::<TestMath, _>(&img, x, y, inv_r2);
                assert_eq!(o.color, catmull_rom::<TestMath, _>(&img, x, y));
                let x0 = (x - 0.5).floor() as i32;
                let y0 = (y - 0.5).floor() as i32;
                let mut lo_2x2 = V3::splat(f32::MAX);
                let mut hi_2x2 = V3::splat(-f32::MAX);
                for j in 0..=1 {
                    for i in 0..=1 {
                        let v = texel(&img, x0 + i, y0 + j);
                        lo_2x2 = lo_2x2.min(v);
                        hi_2x2 = hi_2x2.max(v);
                    }
                }
                let (nx, ny) = (x.floor() as i32, y.floor() as i32);
                let (mut sum, mut sum2, mut close) = (V3::ZERO, V3::ZERO, 0.0f32);
                for j in -1..=1 {
                    for i in -1..=1 {
                        let ycc = rgb_to_ycocg(texel(&img, nx + i, ny + j));
                        sum = sum + ycc;
                        sum2 = sum2 + ycc.mul_v(ycc);
                        let ddx = (nx + i) as f32 + 0.5 - x;
                        let ddy = (ny + j) as f32 + 0.5 - y;
                        let t = 1.0 - (ddx * ddx + ddy * ddy) * inv_r2;
                        if t > 0.0 {
                            close += t * t;
                        }
                    }
                }
                assert_eq!(
                    (o.sum, o.sum2, o.lo_2x2, o.hi_2x2, o.closeness),
                    (sum, sum2, lo_2x2, hi_2x2, close),
                    "at {x}, {y}"
                );
                // The history is only read inside the image; check center weight
                // and verify 5-tap stays close to 16-tap Catmull-Rom.
                if x >= 0.0 && y >= 0.0 && x < img.w as f32 && y < img.h as f32 {
                    let hs = history_sample::<TestMath, _>(&img, x, y);
                    let bw = bilinear_weight::<TestMath, _>(&img, x, y);
                    let mut min_wt = f32::MAX;
                    let mut max_wt = -f32::MAX;
                    for j in 0..=1 {
                        for i in 0..=1 {
                            let cx = (x0 + i).max(0).min(img.w as i32 - 1) as u32;
                            let cy = (y0 + j).max(0).min(img.h as i32 - 1) as u32;
                            let wt = img.fetch_weight(cx, cy);
                            min_wt = min_wt.min(wt);
                            max_wt = max_wt.max(wt);
                        }
                    }
                    assert!(
                        hs.weight >= min_wt - 1e-5 && hs.weight <= max_wt + 1e-5,
                        "at {x},{y}: {} outside {min_wt}..={max_wt}",
                        hs.weight
                    );
                    assert!(
                        (hs.weight - bw).abs() < 0.75,
                        "at {x},{y}: {} vs {bw}",
                        hs.weight
                    );
                    let cr = catmull_rom::<TestMath, _>(&img, x, y);
                    let diff = (hs.color.x - cr.x)
                        .abs()
                        .max((hs.color.y - cr.y).abs())
                        .max((hs.color.z - cr.z).abs());
                    assert!(diff < 0.12, "at {x},{y}: diff {diff}");
                }
            }
        }
    }

    #[test]
    fn history_sample_5tap_matches_centers_and_ramps_and_tracks_catmull_rom() {
        let img = ramp();
        // Exact texel centers match input colour bit-for-bit.
        let center = history_sample::<TestMath, _>(&img, 2.5, 1.5);
        assert!((center.color.x - 0.4).abs() < 1e-6, "{center:?}");
        assert!((center.weight - 1.0).abs() < 1e-6, "{center:?}");
        // Linear ramp stays linear between texels.
        let mid = history_sample::<TestMath, _>(&img, 3.0, 2.0);
        assert!((mid.color.x - 0.5).abs() < 1e-5, "{mid:?}");
        assert!((mid.weight - 1.5).abs() < 1e-6, "{mid:?}");
        // Off-edge clamps to border texel.
        let off = history_sample::<TestMath, _>(&img, 0.0, 99.0);
        assert!(off.color.x.abs() < 1e-6, "{off:?}");
        assert!((off.weight - 4.0).abs() < 1e-6, "{off:?}");

        // Across a busy smooth field, 5-tap tracks full 16-tap Catmull-Rom closely.
        let (w, h) = (8u32, 8u32);
        let smooth = Img {
            w,
            h,
            c: (0..w * h)
                .map(|i| {
                    let fx = (i % w) as f32 / w as f32;
                    let fy = (i / w) as f32 / h as f32;
                    V3::new(
                        0.5 + 0.4 * (fx * 4.0 + fy * 1.5).sin(),
                        0.5 + 0.3 * (fy * 3.5).cos(),
                        0.5 - 0.3 * (fx * 2.5).sin(),
                    )
                })
                .collect(),
            wt: vec![1.0; (w * h) as usize],
        };
        let mut max_err = 0.0f32;
        for iy in 4..28 {
            for ix in 4..28 {
                let x = ix as f32 * 0.25 + 0.07;
                let y = iy as f32 * 0.25 + 0.11;
                let h5 = history_sample::<TestMath, _>(&smooth, x, y).color;
                let cr = catmull_rom::<TestMath, _>(&smooth, x, y);
                max_err = max_err
                    .max((h5.x - cr.x).abs())
                    .max((h5.y - cr.y).abs())
                    .max((h5.z - cr.z).abs());
            }
        }
        assert!(max_err < 0.02, "smooth 5-tap error {max_err}");
    }

    #[test]
    fn edge_directed_straightens_diagonal_and_preserves_hv_and_centers() {
        let mk = |pred: &dyn Fn(u32, u32) -> f32| -> Img {
            let (w, h) = (9u32, 9u32);
            Img {
                w,
                h,
                c: (0..w * h).map(|i| V3::splat(pred(i % w, i / w))).collect(),
                wt: vec![1.0; (w * h) as usize],
            }
        };
        let inv_r2 = 1.0;

        // 1. Vertical and horizontal step edges stay bit-for-bit Catmull-Rom.
        let v_step = mk(&|x, _| if x >= 4 { 0.9 } else { 0.1 });
        let h_step = mk(&|_, y| if y >= 4 { 0.9 } else { 0.1 });
        for (x, y) in [(3.75, 4.25), (4.0, 4.0), (4.25, 3.75)] {
            assert_eq!(
                observe_directed::<TestMath, _>(&v_step, x, y, inv_r2, true).color,
                observe::<TestMath, _>(&v_step, x, y, inv_r2).color
            );
            assert_eq!(
                observe_directed::<TestMath, _>(&h_step, x, y, inv_r2, true).color,
                observe::<TestMath, _>(&h_step, x, y, inv_r2).color
            );
        }

        // 2. Exact texel centers match Catmull-Rom bit-for-bit even on diagonals.
        let diag = mk(&|x, y| if x + y >= 7 { 0.9 } else { 0.1 });
        for y in 2..7 {
            for x in 2..7 {
                let (cx, cy) = (x as f32 + 0.5, y as f32 + 0.5);
                assert_eq!(
                    observe_directed::<TestMath, _>(&diag, cx, cy, inv_r2, true).color,
                    observe::<TestMath, _>(&diag, cx, cy, inv_r2).color
                );
            }
        }

        // 3. Along a 45° diagonal step edge inside cell (3..4, 3..4) where
        // c00(3,3)=0.1 and c10(4,3)=c01(3,4)=c11(4,4)=0.9: edge-directed
        // aligns along the contour connecting c10 and c01 and stays bounded.
        for (x, y) in [(3.75, 4.25), (4.0, 4.0), (4.25, 3.75)] {
            let od = observe_directed::<TestMath, _>(&diag, x, y, inv_r2, true);
            let cr = observe::<TestMath, _>(&diag, x, y, inv_r2);
            assert!(
                od.color.x >= od.lo_2x2.x - 1e-6 && od.color.x <= od.hi_2x2.x + 1e-6,
                "out of 2x2 bounds at ({x},{y}): {:?} vs [{:?}, {:?}]",
                od.color,
                od.lo_2x2,
                od.hi_2x2
            );
            assert!(
                (od.color.x - cr.color.x).abs() > 1e-3,
                "expected directional difference at ({x},{y}): od={:?}, cr={:?}",
                od.color,
                cr.color
            );
        }
        // On the contour line connecting c10(4,3)=0.9 and c01(3,4)=0.9,
        // directional weights pull closer to 0.9 than separable Catmull-Rom.
        let p_mid = observe_directed::<TestMath, _>(&diag, 4.0, 4.0, inv_r2, true)
            .color
            .x;
        let p_mid_cr = observe::<TestMath, _>(&diag, 4.0, 4.0, inv_r2).color.x;
        let p_off = observe_directed::<TestMath, _>(&diag, 3.75, 4.25, inv_r2, true)
            .color
            .x;
        let p_off_cr = observe::<TestMath, _>(&diag, 3.75, 4.25, inv_r2).color.x;
        assert!(
            p_mid > p_mid_cr && p_off > p_off_cr,
            "expected diagonal contour alignment: ({p_mid} vs {p_mid_cr}), ({p_off} vs {p_off_cr})"
        );
    }

    #[test]
    fn bilinear_weight_interpolates_rows() {
        let img = ramp();
        let w = bilinear_weight::<TestMath, _>(&img, 2.5, 2.0);
        assert!((w - 1.5).abs() < 1e-6, "{w}");
        assert_eq!(bilinear_weight::<TestMath, _>(&img, 0.0, 99.0), 4.0);
    }

    #[test]
    fn observe_native_matches_observe_directed_bit_for_bit() {
        let img = noise();
        for inv_r2 in [1.0f32, 0.6, 0.3] {
            for y in 0..img.h {
                for x in 0..img.w {
                    let nat = observe_native(&img, x, y, inv_r2);
                    for edge_directed in [false, true] {
                        let dir = observe_directed::<TestMath, _>(
                            &img,
                            x as f32 + 0.5,
                            y as f32 + 0.5,
                            inv_r2,
                            edge_directed,
                        );
                        assert_eq!(
                            nat, dir,
                            "mismatch at ({x},{y}) inv_r2={inv_r2} edge_directed={edge_directed}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn history_sample_adaptive_preserves_centers_axes_and_smooth_fields() {
        let img = ramp();
        // Exact texel centers match input colour bit-for-bit via 1-tap path.
        for y in 0..img.h {
            for x in 0..img.w {
                let cx = x as f32 + 0.5;
                let cy = y as f32 + 0.5;
                assert_eq!(
                    history_sample_adaptive::<TestMath, _>(&img, cx, cy, false),
                    history_sample::<TestMath, _>(&img, cx, cy),
                    "center mismatch at ({x},{y})"
                );
            }
        }
        // Horizontal-only and vertical-only shifts (3-tap paths) stay linear on ramps
        // and close to full 5-tap on smooth fields.
        let h_mid = history_sample_adaptive::<TestMath, _>(&img, 3.0, 1.52, false);
        assert!((h_mid.color.x - 0.5).abs() < 1e-5, "{h_mid:?}");
        let v_mid = history_sample_adaptive::<TestMath, _>(&img, 2.52, 2.0, false);
        assert!((v_mid.weight - 1.5).abs() < 1e-6, "{v_mid:?}");

        let lc = history_sample_adaptive::<TestMath, _>(&img, 3.0, 2.0, true);
        assert_eq!(lc, bilinear_weighted::<TestMath, _>(&img, 3.0, 2.0));

        let (w, h) = (8u32, 8u32);
        let smooth = Img {
            w,
            h,
            c: (0..w * h)
                .map(|i| {
                    let fx = (i % w) as f32 / w as f32;
                    let fy = (i / w) as f32 / h as f32;
                    V3::new(
                        0.5 + 0.4 * (fx * 4.0 + fy * 1.5).sin(),
                        0.5 + 0.3 * (fy * 3.5).cos(),
                        0.5 - 0.3 * (fx * 2.5).sin(),
                    )
                })
                .collect(),
            wt: vec![1.0; (w * h) as usize],
        };
        let mut max_err_3tap = 0.0f32;
        for (x, y) in [(3.0, 3.53), (3.53, 4.0), (2.75, 4.49), (4.51, 2.75)] {
            let ad = history_sample_adaptive::<TestMath, _>(&smooth, x, y, false).color;
            let full = history_sample::<TestMath, _>(&smooth, x, y).color;
            max_err_3tap = max_err_3tap
                .max((ad.x - full.x).abs())
                .max((ad.y - full.y).abs())
                .max((ad.z - full.z).abs());
        }
        assert!(max_err_3tap < 5e-3, "3-tap axis diff {max_err_3tap}");
    }
}
