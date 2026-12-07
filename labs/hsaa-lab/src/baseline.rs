//! The current SnailXR spatial upscalers, re-expressed on RGB `f32` for the
//! bench: bilinear, and Lanczos-2 followed by the same CAS formula as
//! `crates/snail-gpu/assets/cas_upscale.comp` (neighbours one source texel
//! away).

use snail_hsaa::{Image, Rgb};

/// Plain bilinear upscale.
pub fn bilinear(src: &Image, w: usize, h: usize) -> Image {
    let sx = src.width() as f32 / w as f32;
    let sy = src.height() as f32 / h as f32;
    Image::from_fn(w, h, |x, y| {
        src.bilinear((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy)
    })
    .expect("valid size")
}

fn lanczos2(x: f32) -> f32 {
    let x = x.abs();
    if x < 1e-6 {
        return 1.0;
    }
    if x >= 2.0 {
        return 0.0;
    }
    let px = std::f32::consts::PI * x;
    2.0 * px.sin() * (px / 2.0).sin() / (px * px)
}

/// Lanczos-2 sample (4×4 taps), clamp-to-edge.
fn lanczos_at(src: &Image, x: f32, y: f32) -> Rgb {
    let fx = x - 0.5;
    let fy = y - 0.5;
    let x0 = fx.floor() as isize;
    let y0 = fy.floor() as isize;
    let mut acc = [0.0f32; 3];
    let mut wsum = 0.0f32;
    for j in -1..=2 {
        let wy = lanczos2(fy - (y0 + j) as f32);
        for i in -1..=2 {
            let w = wy * lanczos2(fx - (x0 + i) as f32);
            let t = src.texel(x0 + i, y0 + j);
            for c in 0..3 {
                acc[c] += w * t[c];
            }
            wsum += w;
        }
    }
    acc.map(|v| (v / wsum).clamp(0.0, 1.0))
}

fn luma_approx(c: Rgb) -> f32 {
    0.5 * c[1] + 0.25 * (c[0] + c[2])
}

/// Lanczos-2 upscale plus CAS of strength `sharpness` (0..=1).
pub fn lanczos_cas(src: &Image, w: usize, h: usize, sharpness: f32) -> Image {
    let sx = src.width() as f32 / w as f32;
    let sy = src.height() as f32 / h as f32;
    Image::from_fn(w, h, |x, y| {
        let u = (x as f32 + 0.5) * sx;
        let v = (y as f32 + 0.5) * sy;
        let c = lanczos_at(src, u, v);
        if sharpness <= 0.001 {
            return c;
        }
        let n = lanczos_at(src, u, v - 1.0);
        let s = lanczos_at(src, u, v + 1.0);
        let wv = lanczos_at(src, u - 1.0, v);
        let e = lanczos_at(src, u + 1.0, v);
        let ls = [c, n, s, wv, e].map(luma_approx);
        let min_l = ls.iter().copied().fold(f32::INFINITY, f32::min);
        let max_l = ls.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let dist = min_l.min(1.0 - max_l);
        let amp = (dist / max_l.max(1e-5)).clamp(0.0, 1.0).sqrt();
        let peak = -1.0 / (8.0 - 3.0 * sharpness.clamp(0.0, 1.0));
        let weight = amp * peak;
        core::array::from_fn(|i| {
            (((n[i] + s[i] + wv[i] + e[i]) * weight + c[i]) / (1.0 + 4.0 * weight)).clamp(0.0, 1.0)
        })
    })
    .expect("valid size")
}
