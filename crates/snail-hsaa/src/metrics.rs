//! Scores for the HSAA bench: fidelity against a supersampled reference,
//! temporal flicker (how much the output changes between frames beyond what
//! the reference changes), edge/text acutance, and an original LDR-FLIP metric
//! following the published pipeline of Andersson et al. (2020), *"FLIP: A
//! Difference Evaluator for Alternating Images"*, HPG 2020.

use crate::color::luma;
use crate::image::Image;

/// Default viewing angular density for Quest 3S (`1600 px / ~96° ≈ 16.7 ppd`).
pub const VR_DEFAULT_PPD: f32 = 18.0;

/// PSNR in dB over RGB, `0..=1` peak. Panics if sizes differ.
pub fn psnr(a: &Image, b: &Image) -> f64 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    let mut se = 0.0f64;
    for (p, q) in a.pixels().iter().zip(b.pixels()) {
        for i in 0..3 {
            let d = f64::from(p[i] - q[i]);
            se += d * d;
        }
    }
    let mse = se / (a.pixels().len() * 3) as f64;
    if mse <= 1e-12 {
        return 99.0;
    }
    10.0 * (1.0 / mse).log10()
}

/// Mean absolute luma error in `0..=255` units.
pub fn mean_abs_luma_error(a: &Image, b: &Image) -> f64 {
    assert_eq!((a.width(), a.height()), (b.width(), b.height()));
    let s: f64 = a
        .pixels()
        .iter()
        .zip(b.pixels())
        .map(|(p, q)| f64::from((luma(*p) - luma(*q)).abs()))
        .sum();
    255.0 * s / a.pixels().len() as f64
}

/// Temporal flicker in `0..=255` luma units: mean of
/// `|(out_t − out_{t−1}) − (ref_t − ref_{t−1})|`. Zero when the output
/// changes exactly as the true scene does.
pub fn flicker(out_prev: &Image, out: &Image, ref_prev: &Image, reference: &Image) -> f64 {
    let n = out.pixels().len();
    assert!(
        out_prev.pixels().len() == n
            && ref_prev.pixels().len() == n
            && reference.pixels().len() == n
    );
    let mut s = 0.0f64;
    for i in 0..n {
        let d_out = luma(out.pixels()[i]) - luma(out_prev.pixels()[i]);
        let d_ref = luma(reference.pixels()[i]) - luma(ref_prev.pixels()[i]);
        s += f64::from((d_out - d_ref).abs());
    }
    255.0 * s / n as f64
}

/// Standard piecewise linear → sRGB OETF on `0..=1`.
#[inline]
pub fn linear_to_srgb(c: f32) -> f32 {
    let cl = c.clamp(0.0, 1.0);
    if cl <= 0.003_130_8 {
        cl * 12.92
    } else {
        1.055 * cl.powf(1.0 / 2.4) - 0.055
    }
}

/// Standard piecewise sRGB → linear EOTF on `0..=1` (exact inverse of [`linear_to_srgb`]).
#[inline]
pub fn srgb_to_linear(c: f32) -> f32 {
    let cl = c.clamp(0.0, 1.0);
    if cl <= 0.040_45 {
        cl / 12.92
    } else {
        ((cl + 0.055) / 1.055).powf(2.4)
    }
}

/// Edge/text acutance and fidelity on high-contrast gradients against `reference`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct EdgeScore {
    /// Ratio of mean Sobel edge gradient `mean(|∇out|) / mean(|∇ref|)` (`1.0` matches reference sharpness).
    pub acutance: f64,
    /// PSNR (dB) restricted to edge/text pixels where `|∇ref| > 0.15`.
    pub edge_psnr: f64,
    /// Number of interior pixels above the edge threshold.
    pub edge_pixels: usize,
}

/// Computes Sobel edge acutance and edge PSNR in sRGB luma over `|∇ref| > 0.15`.
/// Returns `None` if image sizes differ, images are smaller than `3×3`, or no high-contrast edges exist.
pub fn edge_acutance(out: &Image, reference: &Image, linear: bool) -> Option<EdgeScore> {
    let (w, h) = (out.width(), out.height());
    if (w, h) != (reference.width(), reference.height()) || w < 3 || h < 3 {
        return None;
    }
    let to_srgb = |rgb: [f32; 3]| -> f32 {
        if linear {
            luma([
                linear_to_srgb(rgb[0]),
                linear_to_srgb(rgb[1]),
                linear_to_srgb(rgb[2]),
            ])
        } else {
            luma(rgb.map(|c| c.clamp(0.0, 1.0)))
        }
    };
    let out_y: Vec<f32> = out.pixels().iter().copied().map(to_srgb).collect();
    let ref_y: Vec<f32> = reference.pixels().iter().copied().map(to_srgb).collect();

    let sobel = |buf: &[f32], x: usize, y: usize| -> f32 {
        let row0 = (y - 1) * w;
        let row1 = y * w;
        let row2 = (y + 1) * w;
        let tl = buf[row0 + x - 1];
        let tc = buf[row0 + x];
        let tr = buf[row0 + x + 1];
        let ml = buf[row1 + x - 1];
        let mr = buf[row1 + x + 1];
        let bl = buf[row2 + x - 1];
        let bc = buf[row2 + x];
        let br = buf[row2 + x + 1];
        let gx = ((tr + 2.0 * mr + br) - (tl + 2.0 * ml + bl)) * 0.25;
        let gy = ((bl + 2.0 * bc + br) - (tl + 2.0 * tc + tr)) * 0.25;
        gx.hypot(gy)
    };

    let mut sum_g_ref = 0.0_f64;
    let mut sum_g_out = 0.0_f64;
    let mut edge_se = 0.0_f64;
    let mut count = 0_usize;
    for y in 1..h - 1 {
        for x in 1..w - 1 {
            let g_ref = sobel(&ref_y, x, y);
            if g_ref > 0.15 {
                let g_out = sobel(&out_y, x, y);
                sum_g_ref += f64::from(g_ref);
                sum_g_out += f64::from(g_out);
                let idx = y * w + x;
                let diff = f64::from(out_y[idx] - ref_y[idx]);
                edge_se += diff * diff;
                count += 1;
            }
        }
    }
    if count == 0 || sum_g_ref <= 1e-12 {
        return None;
    }
    let mse = edge_se / count as f64;
    let edge_psnr = if mse <= 1e-12 {
        99.0
    } else {
        10.0 * (1.0 / mse).log10()
    };
    Some(EdgeScore {
        acutance: sum_g_out / sum_g_ref,
        edge_psnr,
        edge_pixels: count,
    })
}

/// Evaluates LDR-FLIP mean perceptual difference (`0.0` identical, `1.0` max)
/// between `out` and `reference` at viewing resolution `ppd` pixels/degree.
///
/// Original implementation following Andersson et al. (2020), HPG 2020:
/// - Color pipeline: linear RGB → XYZ (D65) → YCxCz opponent space → spatial
///   CSF Gaussian filtering → Hunt-adjusted CIE L*a*b* → HyAB distance → `[0, 1]`.
/// - Feature pipeline: achromatic Y → Gaussian 1st & 2nd derivative filters → `[0, 1]`.
/// - Output: `de_c.powf(1.0 - de_f)` averaged over all pixels.
pub fn flip_mean(out: &Image, reference: &Image, ppd: f32, linear: bool) -> f64 {
    let (w, h) = (out.width(), out.height());
    assert_eq!((w, h), (reference.width(), reference.height()));
    let n = w * h;
    if n == 0 {
        return 0.0;
    }
    let ppd = ppd.max(4.0);
    let to_lin = |rgb: [f32; 3]| -> [f32; 3] {
        if linear {
            rgb.map(|c| c.clamp(0.0, 1.0))
        } else {
            rgb.map(srgb_to_linear)
        }
    };

    let rgb_to_ycxcz = |rgb: [f32; 3]| -> [f32; 3] {
        let x = 0.412_456_4 * rgb[0] + 0.357_576_1 * rgb[1] + 0.180_437_5 * rgb[2];
        let y = 0.212_672_9 * rgb[0] + 0.715_152_2 * rgb[1] + 0.072_175 * rgb[2];
        let z = 0.019_333_9 * rgb[0] + 0.119_192 * rgb[1] + 0.950_304_1 * rgb[2];
        [
            116.0 * y,
            500.0 * (x / 0.950_47 - y),
            200.0 * (y - z / 1.088_83),
        ]
    };

    let mut out_opp = vec![[0.0_f32; 3]; n];
    let mut ref_opp = vec![[0.0_f32; 3]; n];
    let mut out_y = vec![0.0_f32; n];
    let mut ref_y = vec![0.0_f32; n];
    for i in 0..n {
        let ro = to_lin(out.pixels()[i]);
        let rr = to_lin(reference.pixels()[i]);
        let oo = rgb_to_ycxcz(ro);
        let or = rgb_to_ycxcz(rr);
        out_opp[i] = oo;
        ref_opp[i] = or;
        out_y[i] = (oo[0] / 116.0).clamp(0.0, 1.0);
        ref_y[i] = (or[0] / 116.0).clamp(0.0, 1.0);
    }

    let sigmas = [
        (0.008 * ppd).max(0.35),
        (0.016 * ppd).max(0.55),
        (0.032 * ppd).max(0.85),
    ];
    let out_csf = filter_opponent_csf(&out_opp, w, h, sigmas);
    let ref_csf = filter_opponent_csf(&ref_opp, w, h, sigmas);

    let opp_to_lab = |o: [f32; 3]| -> [f32; 3] {
        let y_n = (o[0] / 116.0).clamp(0.0, 1.0);
        let x_n = (y_n + o[1] / 500.0).clamp(0.0, 1.5);
        let z_n = (y_n - o[2] / 200.0).clamp(0.0, 1.5);
        let f_lab = |t: f32| -> f32 {
            if t > 0.008_856_45 {
                t.cbrt()
            } else {
                7.787_037 * t + 16.0 / 116.0
            }
        };
        let fx = f_lab(x_n);
        let fy = f_lab(y_n);
        let fz = f_lab(z_n);
        let l_star = 116.0 * fy - 16.0;
        let a_star = 500.0 * (fx - fy);
        let b_star = 200.0 * (fy - fz);
        let hunt = (0.01 * l_star).clamp(0.0, 1.0);
        [l_star, a_star * hunt, b_star * hunt]
    };

    let c_max = opp_to_lab(rgb_to_ycxcz([0.0, 1.0, 0.0]))[0]
        + opp_to_lab(rgb_to_ycxcz([0.0, 0.0, 1.0]))[2]
            .hypot(opp_to_lab(rgb_to_ycxcz([1.0, 0.0, 0.0]))[1])
            .max(100.0);

    let feat_sigma = (0.04 * ppd).max(0.6);
    let (out_edge, out_point) = filter_features(&out_y, w, h, feat_sigma);
    let (ref_edge, ref_point) = filter_features(&ref_y, w, h, feat_sigma);

    let inv_sqrt2 = std::f32::consts::FRAC_1_SQRT_2;
    let mut sum = 0.0_f64;
    for i in 0..n {
        let lo = opp_to_lab(out_csf[i]);
        let lr = opp_to_lab(ref_csf[i]);
        let dl = (lo[0] - lr[0]).abs();
        let da = lo[1] - lr[1];
        let db = lo[2] - lr[2];
        let hyab = dl + da.hypot(db);
        let de_c = (hyab / c_max).clamp(0.0, 1.0).powf(0.7);

        let de = (out_edge[i] - ref_edge[i]).abs();
        let dp = (out_point[i] - ref_point[i]).abs();
        let de_f = (de.max(dp) * inv_sqrt2).clamp(0.0, 1.0).powf(0.5);

        let flip_px = if de_c <= 0.0 {
            0.0
        } else {
            de_c.powf((1.0 - de_f).clamp(0.0, 1.0))
        };
        sum += f64::from(flip_px);
    }
    sum / n as f64
}

fn gaussian_kernel_1d(sigma: f32) -> (usize, Vec<f32>) {
    let radius = (3.0 * sigma).ceil().clamp(1.0, 16.0) as usize;
    let mut k = Vec::with_capacity(radius * 2 + 1);
    let mut sum = 0.0_f32;
    let denom = 2.0 * sigma * sigma;
    for i in -(radius as isize)..=(radius as isize) {
        let v = (-(i * i) as f32 / denom).exp();
        k.push(v);
        sum += v;
    }
    for v in &mut k {
        *v /= sum.max(1e-6);
    }
    (radius, k)
}

fn filter_opponent_csf(src: &[[f32; 3]], w: usize, h: usize, sigmas: [f32; 3]) -> Vec<[f32; 3]> {
    let kernels: [(usize, Vec<f32>); 3] = sigmas.map(gaussian_kernel_1d);
    let mut horiz = vec![[0.0_f32; 3]; w * h];
    let mut out = vec![[0.0_f32; 3]; w * h];

    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let mut acc = [0.0_f32; 3];
            for c in 0..3 {
                let (rad, ref k) = kernels[c];
                let mut sum = 0.0_f32;
                for (ki, weight) in k.iter().enumerate() {
                    let sx =
                        (x as isize + ki as isize - rad as isize).clamp(0, w as isize - 1) as usize;
                    sum += src[row + sx][c] * *weight;
                }
                acc[c] = sum;
            }
            horiz[row + x] = acc;
        }
    }

    for y in 0..h {
        for x in 0..w {
            let mut acc = [0.0_f32; 3];
            for c in 0..3 {
                let (rad, ref k) = kernels[c];
                let mut sum = 0.0_f32;
                for (ki, weight) in k.iter().enumerate() {
                    let sy =
                        (y as isize + ki as isize - rad as isize).clamp(0, h as isize - 1) as usize;
                    sum += horiz[sy * w + x][c] * *weight;
                }
                acc[c] = sum;
            }
            out[y * w + x] = acc;
        }
    }
    out
}

fn filter_features(y_buf: &[f32], w: usize, h: usize, sigma: f32) -> (Vec<f32>, Vec<f32>) {
    let radius = (3.0 * sigma).ceil().clamp(1.0, 16.0) as usize;
    let s2 = sigma * sigma;
    let len = radius * 2 + 1;
    let mut g0 = Vec::with_capacity(len);
    let mut g1 = Vec::with_capacity(len);
    let mut g2 = Vec::with_capacity(len);
    let mut g0_sum = 0.0_f32;
    for i in -(radius as isize)..=(radius as isize) {
        let t = i as f32;
        let v0 = (-t * t / (2.0 * s2)).exp();
        let v1 = (-t / s2) * v0;
        let v2 = ((t * t - s2) / (s2 * s2)) * v0;
        g0_sum += v0;
        g0.push(v0);
        g1.push(v1);
        g2.push(v2);
    }
    for v in &mut g0 {
        *v /= g0_sum.max(1e-6);
    }
    let g1_scale = (0.5 * g1.iter().map(|v| v.abs()).sum::<f32>()).max(1e-6);
    for v in &mut g1 {
        *v /= g1_scale;
    }
    let g2_mean = g2.iter().sum::<f32>() / len as f32;
    for v in &mut g2 {
        *v -= g2_mean;
    }
    let g2_scale = (0.5 * g2.iter().map(|v| v.abs()).sum::<f32>()).max(1e-6);
    for v in &mut g2 {
        *v /= g2_scale;
    }

    let n = w * h;
    let mut h_g0 = vec![0.0_f32; n];
    let mut h_g1 = vec![0.0_f32; n];
    let mut h_g2 = vec![0.0_f32; n];
    for y in 0..h {
        let row = y * w;
        for x in 0..w {
            let (mut s0, mut s1, mut s2v) = (0.0_f32, 0.0_f32, 0.0_f32);
            for ki in 0..len {
                let sx =
                    (x as isize + ki as isize - radius as isize).clamp(0, w as isize - 1) as usize;
                let px = y_buf[row + sx];
                s0 += px * g0[ki];
                s1 += px * g1[ki];
                s2v += px * g2[ki];
            }
            h_g0[row + x] = s0;
            h_g1[row + x] = s1;
            h_g2[row + x] = s2v;
        }
    }

    let mut edges = vec![0.0_f32; n];
    let mut points = vec![0.0_f32; n];
    for y in 0..h {
        for x in 0..w {
            let (mut dx, mut dy, mut dxx, mut dyy) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
            for ki in 0..len {
                let sy =
                    (y as isize + ki as isize - radius as isize).clamp(0, h as isize - 1) as usize;
                let idx = sy * w + x;
                dx += h_g1[idx] * g0[ki];
                dy += h_g0[idx] * g1[ki];
                dxx += h_g2[idx] * g0[ki];
                dyy += h_g0[idx] * g2[ki];
            }
            edges[y * w + x] = dx.hypot(dy);
            points[y * w + x] = (dxx * dxx + dyy * dyy).sqrt();
        }
    }
    (edges, points)
}

/// Perceptual sRGB luma error over a moving/disoccluded wake mask, in `0..=255` units.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct WakeError {
    pub mae_srgb: f64,
    pub p99_srgb: f64,
}

/// Computes `MAE` and 99th-percentile absolute sRGB luma error (`0..=255`) over
/// the pixels where `mask[i]` is `true`. When `linear` is `true`, RGB values are
/// converted with [`linear_to_srgb`] before taking luma. Returns `None` if the
/// mask is empty or sizes do not match.
pub fn wake_error_srgb(
    out: &Image,
    reference: &Image,
    mask: &[bool],
    linear: bool,
) -> Option<WakeError> {
    if (out.width(), out.height()) != (reference.width(), reference.height())
        || mask.len() != out.pixels().len()
    {
        return None;
    }
    let to_srgb_luma = |rgb: [f32; 3]| -> f64 {
        let s = if linear {
            [
                linear_to_srgb(rgb[0]),
                linear_to_srgb(rgb[1]),
                linear_to_srgb(rgb[2]),
            ]
        } else {
            rgb
        };
        f64::from(luma(s))
    };
    let mut errs = Vec::new();
    let mut sum = 0.0f64;
    for ((o, r), &m) in out.pixels().iter().zip(reference.pixels()).zip(mask) {
        if m {
            let e = (to_srgb_luma(*o) - to_srgb_luma(*r)).abs() * 255.0;
            sum += e;
            errs.push(e);
        }
    }
    if errs.is_empty() {
        return None;
    }
    errs.sort_by(f64::total_cmp);
    let idx = (((errs.len() - 1) as f64) * 0.99).round() as usize;
    Some(WakeError {
        mae_srgb: sum / errs.len() as f64,
        p99_srgb: errs[idx],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_images_score_perfectly() {
        let a = Image::from_fn(4, 4, |x, y| [x as f32 / 4.0, y as f32 / 4.0, 0.3]).unwrap();
        assert_eq!(psnr(&a, &a), 99.0);
        assert_eq!(mean_abs_luma_error(&a, &a), 0.0);
        assert_eq!(flicker(&a, &a, &a, &a), 0.0);
    }

    #[test]
    fn flicker_ignores_true_scene_changes() {
        let a = Image::filled(2, 2, [0.2; 3]).unwrap();
        let b = Image::filled(2, 2, [0.6; 3]).unwrap();
        assert!(flicker(&a, &b, &a, &b) < 1e-9);
        assert!((flicker(&a, &b, &a, &a) - 0.4 * 255.0).abs() < 1e-3);
        assert!((psnr(&a, &b) - 10.0 * (1.0f64 / 0.16).log10()).abs() < 1e-3);
    }

    #[test]
    fn wake_error_reports_srgb_p99_over_mask() {
        assert!((linear_to_srgb(0.0) - 0.0).abs() < 1e-6);
        assert!((linear_to_srgb(1.0) - 1.0).abs() < 1e-6);
        assert!(linear_to_srgb(0.02) > 0.14);

        let reference = Image::filled(10, 10, [0.02; 3]).unwrap();
        let mut out = Image::filled(10, 10, [0.02; 3]).unwrap();
        // Put one bright residual outlier inside the mask and a worse one outside.
        out.pixels_mut()[0] = [0.9; 3];
        out.pixels_mut()[55] = [0.2; 3];
        let mut mask = vec![false; 100];
        for px in &mut mask[50..70] {
            *px = true;
        }
        let err = wake_error_srgb(&out, &reference, &mask, true).unwrap();
        let expected_peak = (linear_to_srgb(0.2) - linear_to_srgb(0.02)) * 255.0;
        assert!((err.p99_srgb - f64::from(expected_peak)).abs() < 0.05);
        assert!(err.mae_srgb < err.p99_srgb / 10.0);
        assert!(wake_error_srgb(&out, &reference, &[false; 100], true).is_none());
    }

    #[test]
    fn flip_is_zero_for_identical_and_monotonic_with_distortion() {
        let reference = Image::from_fn(24, 24, |x, y| {
            let v = if ((x / 4) + (y / 4)).is_multiple_of(2) {
                0.85
            } else {
                0.15
            };
            [v, v * 0.9, v * 0.8]
        })
        .unwrap();
        assert_eq!(
            flip_mean(&reference, &reference, VR_DEFAULT_PPD, false),
            0.0
        );

        let mild = Image::from_fn(24, 24, |x, y| {
            let r = reference.pixels()[y * 24 + x];
            r.map(|c| c * 0.85 + 0.08)
        })
        .unwrap();
        let flat = Image::filled(24, 24, [0.5, 0.45, 0.4]).unwrap();
        let inverted = Image::from_fn(24, 24, |x, y| {
            let r = reference.pixels()[y * 24 + x];
            r.map(|c| 1.0 - c)
        })
        .unwrap();

        let f_mild = flip_mean(&mild, &reference, VR_DEFAULT_PPD, false);
        let f_flat = flip_mean(&flat, &reference, VR_DEFAULT_PPD, false);
        let f_inv = flip_mean(&inverted, &reference, VR_DEFAULT_PPD, false);
        assert!(
            f_mild > 0.01 && f_mild < f_flat,
            "mild={f_mild} flat={f_flat}"
        );
        assert!(f_flat < f_inv && f_inv <= 1.0, "flat={f_flat} inv={f_inv}");
    }

    #[test]
    fn edge_acutance_tracks_sharpness_and_blur() {
        let reference = Image::from_fn(24, 24, |x, _| {
            let v = if x < 12 { 0.1 } else { 0.9 };
            [v; 3]
        })
        .unwrap();
        let exact = edge_acutance(&reference, &reference, false).unwrap();
        assert!((exact.acutance - 1.0).abs() < 1e-6);
        assert_eq!(exact.edge_psnr, 99.0);
        assert!(exact.edge_pixels >= 20);

        // Box-blur the step horizontally to lower edge acutance.
        let blurred = Image::from_fn(24, 24, |x, y| {
            let mut sum = [0.0_f32; 3];
            for dx in -1_isize..=1 {
                let sx = (x as isize + dx).clamp(0, 23) as usize;
                let p = reference.pixels()[y * 24 + sx];
                for c in 0..3 {
                    sum[c] += p[c] / 3.0;
                }
            }
            sum
        })
        .unwrap();
        let blur_score = edge_acutance(&blurred, &reference, false).unwrap();
        assert!(
            blur_score.acutance < 0.85,
            "expected blurred acutance < 0.85, got {}",
            blur_score.acutance
        );
        assert!(blur_score.edge_psnr < 25.0);
    }
}
