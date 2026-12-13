//! One output pixel of HSAA: observe, fetch the history, rectify, blend.

use crate::geometry::Projection;
use crate::motion::{motion_at, MotionBlocks, MotionSample};
use crate::sample::{history_sample_adaptive, observe_directed, observe_native, History, Texels};
use crate::vec::{from_perceptual, rgb_to_ycocg, to_perceptual, ycocg_to_rgb, V2, V3};
use crate::Math;

/// Everything one frame of one eye needs, as plain 4-byte fields so the same
/// struct is the GPU's parameter buffer (std430 layout without padding).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Params {
    /// Output pixel → jittered render pixel.
    pub to_render: Projection,
    /// Output pixel → last frame's output pixel (unused without history).
    pub to_previous: Projection,
    pub output_width: u32,
    pub output_height: u32,
    /// [`Params::HAS_HISTORY`] | [`Params::HAS_MOTION`] | [`Params::LINEAR_INPUT`]
    /// | [`Params::TIGHT_2X2`] | [`Params::EDGE_DIRECTED`] | [`Params::NATIVE_1TO1`].
    pub flags: u32,
    /// `1 / R²` of the sample-closeness bump, in render pixels.
    pub inv_radius2: f32,
    pub max_history_weight: f32,
    pub spatial_weight: f32,
    pub clip_gamma: f32,
    pub clip_gamma_static: f32,
    pub static_motion_px: f32,
    pub min_deviation: f32,
    pub clip_weight_falloff: f32,
    pub clip_reset_ratio: f32,
    /// Minimum observation fraction (`0..0.95`) even when history is full and
    /// `closeness == 0`, preventing frozen inter-texel pixels without jitter.
    pub min_blend_alpha: f32,
    /// Floor for history weight after clip/reactivity decay (avoids single-frame
    /// aliased sparkle while clearing trails in a couple of frames).
    pub min_clipped_weight: f32,
    /// Extra decay rate when perceptual luminance/colour jumps between
    /// previous and current frame (`|prev − obs| > 0.08`).
    pub luma_reactivity: f32,
    /// Motion grid size and block side (output px), for implementations of
    /// [`MotionBlocks`] over a flat buffer (the GPU's). Unused by the CPU.
    pub motion_grid_w: u32,
    pub motion_grid_h: u32,
    pub motion_block_px: f32,
}

impl Params {
    /// A history of the output's size exists and may be read.
    pub const HAS_HISTORY: u32 = 1;
    /// A motion grid is bound (otherwise only head motion is known).
    pub const HAS_MOTION: u32 = 2;
    /// Input and history textures are linear light; blend in the reversible
    /// perceptual `sqrt` domain and evaluate temporal reactivity there.
    pub const LINEAR_INPUT: u32 = 4;
    /// Clamp moving/unknown-motion history to the inner 2×2 RGB bounds
    /// (`obs.lo_2x2..=obs.hi_2x2` padded by `min_deviation`). Recommended
    /// when there is no jitter.
    pub const TIGHT_2X2: u32 = 8;
    /// Blend diagonal edges in `observe_directed` toward edge-tangent
    /// interpolation inside the 2×2 cell to soften low-scale stairstepping.
    pub const EDGE_DIRECTED: u32 = 16;
    /// `to_render` maps output `(x, y)` 1:1 without rotation or jitter; read
    /// only the 3×3 window with [`observe_native`].
    pub const NATIVE_1TO1: u32 = 32;
}

/// Result for one output pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pixel {
    /// Output RGB in `0..=1`, rounded to half precision ([`half`]).
    pub color: V3,
    /// Accumulated weight to store with it, rounded to half precision.
    pub weight: f32,
    /// [`Pixel::HAD_HISTORY`] | [`Pixel::CLIPPED`].
    pub flags: u32,
}

impl Pixel {
    /// A history sample was found and used.
    pub const HAD_HISTORY: u32 = 1;
    /// The history was outside the box and pulled into it.
    pub const CLIPPED: u32 = 2;
}

/// Half-width of the box on the history's side of the mean for one
/// channel: `γ·dev`, widened to contain this frame's own estimate.
#[inline]
fn limit(prev: f32, mean: f32, own: f32, half: f32) -> f32 {
    let l = if prev >= mean {
        half.max(own - mean)
    } else {
        half.max(mean - own)
    };
    l.max(1e-6)
}

/// Reconstructs output pixel `(x, y)`.
///
/// 1. **Observe.** Map the pixel center into the jittered render image. The
///    observation is the clamped Catmull-Rom interpolation there; its weight
///    is how close the 3×3 texel centers fell (compact bump
///    `(1 − d²/R²)²`). The same texels give the YCoCg mean, deviation and
///    inner 2×2 RGB bounds.
/// 2. **Fetch the history** at `p − motion` mapped into last frame's view:
///    colour by Catmull-Rom, weight bilinear. None outside the old image.
/// 3. **Rectify.** Pull the history along the line to the mean into the box
///    `mean ± γ·dev` (widened to hold this frame's estimate), optionally
///    clamped to the inner 2×2 RGB box when `TIGHT_2X2` is set and not
///    known static. Drop excess weight down to `min_clipped_weight` on
///    large disocclusions or perceptual jumps.
/// 4. **Blend** as a weighted running mean (in the reversible `sqrt`
///    perceptual domain when `LINEAR_INPUT` is set) with a guaranteed
///    `min_blend_alpha` observation floor so inter-texel pixels never freeze
///    without jitter. The stored weight is capped at `max_history_weight`.
/// 5. **Round** colour and weight to half precision, the GPU's storage
///    format, so that CPU and GPU keep the same history.
pub fn reconstruct<M: Math, R: Texels, H: History, B: MotionBlocks>(
    p: &Params,
    x: u32,
    y: u32,
    render: &R,
    history: &H,
    motion: &B,
) -> Pixel {
    let px = x as f32 + 0.5;
    let py = y as f32 + 0.5;
    let linear = p.flags & Params::LINEAR_INPUT != 0;

    // 1. Render samples around p: use the 3×3 native fast path when 1:1
    // unjittered, otherwise map through `to_render` and read the 4×4 window.
    let obs = if p.flags & Params::NATIVE_1TO1 != 0 {
        observe_native(render, x, y, p.inv_radius2)
    } else {
        let r = p.to_render.map(px, py);
        if !r.valid {
            return Pixel::default();
        }
        observe_directed::<M, R>(
            render,
            r.x,
            r.y,
            p.inv_radius2,
            p.flags & Params::EDGE_DIRECTED != 0,
        )
    };
    let mean = obs.sum * (1.0 / 9.0);
    let var = (obs.sum2 * (1.0 / 9.0) - mean.mul_v(mean)).max(V3::ZERO);
    let low_contrast = var.x < 0.000225 && (var.y + var.z) < 0.000225;
    let dev =
        V3::new(M::sqrt(var.x), M::sqrt(var.y), M::sqrt(var.z)).max(V3::splat(p.min_deviation));
    // This frame's observation at p is always the interpolated render (it
    // equals a texel that lands on p); closeness only sets how much it counts.
    let obs_p = if linear {
        to_perceptual::<M>(obs.color)
    } else {
        obs.color
    };
    let closeness = obs.closeness.min(1.0);

    // 2-3. History, rectified.
    let mut flags = 0u32;
    let mut hist_w = 0.0f32;
    let mut hist_c = V3::ZERO;
    if p.flags & Params::HAS_HISTORY != 0 {
        let has_motion = p.flags & Params::HAS_MOTION != 0;
        let m = if has_motion {
            motion_at::<M, B>(motion, px, py)
        } else {
            MotionSample {
                vector: V2::ZERO,
                confidence: 1.0,
                activity: 0.0,
            }
        };
        let h = p.to_previous.map(px - m.vector.x, py - m.vector.y);
        if h.valid
            && h.x >= 0.0
            && h.y >= 0.0
            && h.x < p.output_width as f32
            && h.y < p.output_height as f32
        {
            let is_static = has_motion && m.activity <= p.static_motion_px;
            let gamma = if is_static {
                p.clip_gamma_static
            } else {
                p.clip_gamma
            };
            let motion_trust = if m.vector.length_squared() > 0.25 * 0.25 {
                0.25 + 0.75 * m.confidence
            } else {
                1.0
            };
            let prev = history_sample_adaptive::<M, H>(history, h.x, h.y, low_contrast);
            let w_prev = prev.weight;
            let c_prev = rgb_to_ycocg(prev.color);
            let own = rgb_to_ycocg(obs.color);
            // How far outside the box, along the line to the mean.
            let d = c_prev - mean;
            let ratio = (d.x.abs() / limit(c_prev.x, mean.x, own.x, gamma * dev.x))
                .max(d.y.abs() / limit(c_prev.y, mean.y, own.y, gamma * dev.y))
                .max(d.z.abs() / limit(c_prev.z, mean.z, own.z, gamma * dev.z));
            let rectified_rgb = if ratio > 1.0 {
                flags |= Pixel::CLIPPED;
                ycocg_to_rgb(mean + d * (1.0 / ratio))
            } else {
                prev.color
            };
            let clamped_rgb = if !is_static && (p.flags & Params::TIGHT_2X2 != 0) {
                let pad = V3::splat(p.min_deviation);
                let tight = rectified_rgb.clamp(obs.lo_2x2 - pad, obs.hi_2x2 + pad);
                if tight.x != rectified_rgb.x
                    || tight.y != rectified_rgb.y
                    || tight.z != rectified_rgb.z
                {
                    flags |= Pixel::CLIPPED;
                }
                tight
            } else {
                rectified_rgb
            };
            let (decayed_w, hist_p) = if is_static {
                let hp = if linear {
                    to_perceptual::<M>(clamped_rgb)
                } else {
                    clamped_rgb
                };
                (w_prev, hp)
            } else {
                let prev_p = if linear {
                    to_perceptual::<M>(prev.color)
                } else {
                    prev.color
                };
                let hist_p = if flags & Pixel::CLIPPED == 0 {
                    prev_p
                } else if linear {
                    to_perceptual::<M>(clamped_rgb)
                } else {
                    clamped_rgb
                };
                let y_jump = (0.25 * (prev_p.x - obs_p.x)
                    + 0.5 * (prev_p.y - obs_p.y)
                    + 0.25 * (prev_p.z - obs_p.z))
                    .abs();
                let c_jump = (prev_p.x - obs_p.x)
                    .abs()
                    .max((prev_p.y - obs_p.y).abs())
                    .max((prev_p.z - obs_p.z).abs());
                let jump = y_jump.max(c_jump * 0.75);
                let clip_excess = (ratio - p.clip_reset_ratio).max(0.0);
                let react_excess = (jump - 0.08).max(0.0);
                let decay = clip_excess * p.clip_weight_falloff + react_excess * p.luma_reactivity;
                let decayed_w = if decay > 0.0 {
                    let keep = M::exp(-decay);
                    let floor_w = p.min_clipped_weight.min(w_prev);
                    (w_prev * keep).max(floor_w)
                } else {
                    w_prev
                };
                (decayed_w, hist_p)
            };
            hist_w = decayed_w * motion_trust;
            hist_c = hist_p;
            flags |= Pixel::HAD_HISTORY;
        }
    }

    // 4. Blend. Far-off samples still count a little while the history is
    // short (`spatial_weight`), and `min_blend_alpha` prevents stale pixels
    // from stalling when `hist_w` saturates without jitter.
    let fill = 1.0 - (hist_w / p.max_history_weight).min(1.0);
    // `max`/`min`, not `clamp`: `clamp` asserts `min <= max`, creating a GPU
    // panic branch.
    #[allow(clippy::manual_clamp)]
    let alpha = p.min_blend_alpha.max(0.0).min(0.95);
    let min_obs = if alpha > 0.0 {
        hist_w * (alpha / (1.0 - alpha))
    } else {
        0.0
    };
    let w_obs = (closeness + p.spatial_weight * fill).max(min_obs).max(1e-4);
    let total = hist_w + w_obs;
    let blended =
        ((hist_c * hist_w + obs_p * w_obs) * (1.0 / total)).clamp(V3::ZERO, V3::splat(1.0));
    let color = if linear {
        from_perceptual(blended).clamp(V3::ZERO, V3::splat(1.0))
    } else {
        blended
    };
    Pixel {
        color: V3::new(
            M::quantize_half(color.x),
            M::quantize_half(color.y),
            M::quantize_half(color.z),
        ),
        weight: M::quantize_half(total.min(p.max_history_weight)),
        flags,
    }
}
