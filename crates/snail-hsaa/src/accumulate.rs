//! HSAA reconstruction, CPU reference (one eye). The GPU kernel (HSAA-3) must
//! match this function; keep them in step.
//!
//! Per output pixel `p`:
//!
//! 1. **Observe.** Map `p` into the jittered render image through the real
//!    render orientation/frustum ([`ViewMap`]). The observation is the
//!    clamped Catmull-Rom interpolation there (exactly a texel when one lands
//!    on `p`). Its weight is how close the 3×3 texel centers fell to `p`
//!    (compact bump `(1 − d²/R²)²`, see [`HsaaConfig::radius`]). The same
//!    texels give the neighbourhood mean/deviation in YCoCg.
//! 2. **Fetch the history.** Subtract the scene motion at `p` (if any), map
//!    into last frame's output view, sample colour (Catmull-Rom) and
//!    accumulated weight. Outside the previous image there is no history.
//! 3. **Rectify.** Pull the history into the box `mean ± γ·dev` (widened to
//!    contain this frame's own estimate at `p`) along the line to the mean.
//!    `γ` is wide where the motion grid says the scene is still and narrow
//!    where it moves or nothing is known. Low motion confidence drops weight.
//! 4. **Blend** as a weighted running mean of history (weight `W`) and the
//!    observation (closeness, plus a small floor that fades as the history
//!    fills, so a pixel without history is a clean spatial upscale and a
//!    settled one is not blurred by far-off samples). The new weight is
//!    capped at `max_history_weight`: how many frames the image remembers.
//!
//! The per-pixel math lives in `snail-hsaa-kernel` ([`reconstruct`]), the
//! same code the GPU kernel runs; this module owns the state and the frame
//! parameters ([`frame_params`]).
//!
//! Ideas from public literature on temporal anti-aliasing (jittered
//! accumulation, neighbourhood clamping in YCoCg, variance boxes). No code
//! from any existing upscaler was used.

use snail_hsaa_kernel::{reconstruct, NoMotion, Params, Pixel, Texels, V3};

use crate::image::{Image, ImageError};
use crate::motion::MotionGrid;
use crate::view::{EyeView, ViewMap};
use crate::StdMath;

/// Tuning of the reconstruction.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HsaaConfig {
    /// Cap of the accumulated weight. Higher = steadier image and more
    /// detail, slower to follow changes. In "sample term" units.
    pub max_history_weight: f32,
    /// Floor weight of the observation while the history is not full.
    pub spatial_weight: f32,
    /// Minimum fraction (`0..0.95`) of the current observation even when the
    /// history is full and `closeness == 0`, so inter-texel pixels never stall
    /// when there is no jitter.
    pub min_blend_alpha: f32,
    /// Width of the box around the neighbourhood mean, in deviations, where
    /// the scene moves or its motion is unknown (no [`MotionGrid`]).
    pub clip_gamma: f32,
    /// Width of the box where the motion grid says the scene is still (head
    /// motion is compensated exactly, so the history there is trustworthy
    /// and a tight box would only erase the sub-pixel detail HSAA rebuilt).
    pub clip_gamma_static: f32,
    /// Largest scene motion (output px, block and neighbours) still "static".
    pub static_motion_px: f32,
    /// Smallest deviation of the box (flat regions), in working `0..=1` units.
    pub min_deviation: f32,
    /// How strongly a history far outside the box loses weight. The bench
    /// showed that dropping weight for histories just outside the box turns
    /// jitter into sparkle (each reset makes the next sample jump), so only
    /// the part beyond [`Self::clip_reset_ratio`] counts: that is a
    /// disocclusion or a wrong motion vector, not jitter noise.
    pub clip_weight_falloff: f32,
    /// How far outside the box (in box half-widths) a history must be before
    /// it starts losing weight.
    pub clip_reset_ratio: f32,
    /// Weight floor after clip/reactivity decay so disocclusions clear in a
    /// couple of frames without zeroing history into single-frame sparkle.
    pub min_clipped_weight: f32,
    /// Extra decay rate when perceptual luminance/colour jumps between
    /// previous and current frame (`|prev − obs| > 0.08`).
    pub luma_reactivity: f32,
    /// Factor on the sample radius (see [`Self::radius`]).
    pub radius_scale: f32,
    /// Jitter phases the game is cycling through (sets the radius).
    pub jitter_phases: u32,
    /// Input and history textures are linear light; blend in the reversible
    /// perceptual `sqrt` domain and evaluate temporal reactivity there.
    pub linear_input: bool,
    /// Clamp moving/unknown-motion history to the inner 2×2 RGB bounds
    /// (best when there is no jitter).
    pub tight_2x2: bool,
    /// Blend diagonal edges toward tangent-aligned interpolation inside the
    /// inner 2×2 cell to reduce stairstepping at low render scales.
    pub edge_directed: bool,
}

impl Default for HsaaConfig {
    fn default() -> Self {
        Self {
            max_history_weight: 16.0,
            spatial_weight: 0.25,
            min_blend_alpha: 0.0,
            clip_gamma: 1.75,
            clip_gamma_static: 6.0,
            static_motion_px: 0.25,
            min_deviation: 1.5 / 255.0,
            clip_weight_falloff: 1.5,
            clip_reset_ratio: 2.0,
            min_clipped_weight: 0.75,
            luma_reactivity: 2.0,
            radius_scale: 1.0,
            jitter_phases: crate::jitter::DEFAULT_PHASES,
            linear_input: false,
            tight_2x2: false,
            edge_directed: false,
        }
    }
}

impl HsaaConfig {
    /// Preset for the live stream before HSAA-1 (jitter), using pre-HSAA scene
    /// motion (HSAA-4): `jitter_phases = 1` keeps the closeness bump across
    /// every texel cell (`R ≥ 1.0`), a shorter history, inner 2×2 RGB clamping,
    /// perceptual jump reactivity and higher `min_blend_alpha` prevent frozen
    /// inter-texel comb trails while `clip_gamma_static = 2.5` locks static zones.
    pub fn live_no_jitter() -> Self {
        Self {
            max_history_weight: 6.0,
            min_blend_alpha: 0.15,
            clip_gamma: 1.15,
            clip_gamma_static: 2.5,
            clip_weight_falloff: 2.0,
            clip_reset_ratio: 1.5,
            min_clipped_weight: 0.25,
            luma_reactivity: 8.0,
            jitter_phases: 1,
            tight_2x2: true,
            edge_directed: true,
            ..Self::default()
        }
    }

    /// Live preset when HSAA-1 8-phase Halton(2,3) sub-pixel jitter is active:
    /// combines longer static convergence (`clip_gamma_static = 6.0`,
    /// `max_history_weight = 12.0`, `min_blend_alpha = 0.0`) with anti-trail
    /// guards (`tight_2x2` active outside confirmed static regions and
    /// `luma_reactivity = 6.0`).
    pub fn live_jittered() -> Self {
        Self {
            max_history_weight: 12.0,
            min_blend_alpha: 0.0,
            clip_gamma: 1.25,
            clip_gamma_static: 6.0,
            clip_weight_falloff: 1.75,
            clip_reset_ratio: 1.75,
            min_clipped_weight: 0.50,
            luma_reactivity: 6.0,
            jitter_phases: crate::jitter::LIVE_PHASES,
            tight_2x2: true,
            edge_directed: false,
            ..Self::default()
        }
    }

    /// Radius of the sample-closeness bump, in render pixels: the larger of
    /// an output pixel (seen in render pixels) and the spacing of the jitter
    /// pattern (`1/√phases`). At native resolution it is one texel, so only
    /// the texel under `p` counts and nothing is blurred.
    pub fn radius(&self, render_px_per_output_px: f32) -> f32 {
        let pattern = 1.0 / (self.jitter_phases.max(1) as f32).sqrt();
        (render_px_per_output_px.max(pattern) * self.radius_scale).max(0.05)
    }
}

/// One frame of one eye.
#[derive(Clone, Copy, Debug)]
pub struct FrameInput<'a> {
    /// What the game rendered (jittered).
    pub color: &'a Image,
    /// Orientation and frustum the game rendered with, jitter included. Its
    /// intrinsics' size must match `color`.
    pub render_view: EyeView,
    /// Unjittered orientation and frustum of the output, at output size.
    pub output_view: EyeView,
    /// Scene motion in output pixels (`None` = head motion only).
    pub motion: Option<&'a MotionGrid>,
    /// Drop the history (scene cut, settings change, SSW-synthesized input…).
    pub reset: bool,
}

/// Errors of [`Hsaa::process`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum HsaaError {
    /// Render view size does not match the colour image.
    RenderSizeMismatch,
    /// Bad output size.
    Image(ImageError),
}

impl core::fmt::Display for HsaaError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::RenderSizeMismatch => f.write_str("render view size does not match the image"),
            Self::Image(e) => write!(f, "output image: {e}"),
        }
    }
}

impl std::error::Error for HsaaError {}

impl From<ImageError> for HsaaError {
    fn from(e: ImageError) -> Self {
        Self::Image(e)
    }
}

/// What happened in the last frame (telemetry and tests).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct FrameStats {
    /// Fraction of output pixels that found a history.
    pub history_fraction: f32,
    /// Fraction whose history had to be pulled into the box.
    pub clipped_fraction: f32,
    /// Mean accumulated weight after the frame.
    pub mean_weight: f32,
}

/// Reconstruction state of one eye.
#[derive(Clone, Debug)]
pub struct Hsaa {
    config: HsaaConfig,
    history: Option<History>,
    stats: FrameStats,
}

#[derive(Clone, Debug)]
struct History {
    color: Image,
    weight: Vec<f32>,
    view: EyeView,
}

impl Hsaa {
    /// Empty state.
    pub const fn new(config: HsaaConfig) -> Self {
        Self {
            config,
            history: None,
            stats: FrameStats {
                history_fraction: 0.0,
                clipped_fraction: 0.0,
                mean_weight: 0.0,
            },
        }
    }

    /// Current tuning.
    pub const fn config(&self) -> &HsaaConfig {
        &self.config
    }

    /// Statistics of the last processed frame.
    pub const fn stats(&self) -> FrameStats {
        self.stats
    }

    /// Forgets the history.
    pub fn reset(&mut self) {
        self.history = None;
    }

    /// Reconstructs one output frame and keeps it as the next history.
    pub fn process(&mut self, input: &FrameInput<'_>) -> Result<&Image, HsaaError> {
        let ok = input.output_view.intrinsics;
        let (ow, oh) = (ok.width, ok.height);
        let history = match &self.history {
            Some(h) if !input.reset && h.color.width() == ow && h.color.height() == oh => Some(h),
            _ => None,
        };
        let params = frame_params(&self.config, input, history.map(|h| &h.view))?;
        let mut out = Image::filled(ow, oh, [0.0; 3])?;
        let mut weight = vec![0.0f32; ow * oh];

        // The kernel never reads the history without `HAS_HISTORY`; a 1×1
        // stand-in keeps one code path.
        let empty_color;
        let empty_weight = [0.0f32];
        let hist = match history {
            Some(h) => HistoryRef {
                color: &h.color,
                weight: &h.weight,
            },
            None => {
                empty_color = Image::filled(1, 1, [0.0; 3])?;
                HistoryRef {
                    color: &empty_color,
                    weight: &empty_weight,
                }
            }
        };

        let mut with_history = 0usize;
        let mut clipped = 0usize;
        let mut weight_sum = 0.0f64;
        for y in 0..oh {
            for x in 0..ow {
                let px = match input.motion {
                    Some(m) => reconstruct::<StdMath, _, _, _>(
                        &params,
                        x as u32,
                        y as u32,
                        input.color,
                        &hist,
                        m,
                    ),
                    None => reconstruct::<StdMath, _, _, _>(
                        &params,
                        x as u32,
                        y as u32,
                        input.color,
                        &hist,
                        &NoMotion,
                    ),
                };
                with_history += usize::from(px.flags & Pixel::HAD_HISTORY != 0);
                clipped += usize::from(px.flags & Pixel::CLIPPED != 0);
                *out.at_mut(x, y) = px.color.to_array();
                weight[y * ow + x] = px.weight;
                weight_sum += f64::from(px.weight);
            }
        }

        let n = (ow * oh) as f32;
        self.stats = FrameStats {
            history_fraction: with_history as f32 / n,
            clipped_fraction: clipped as f32 / n,
            mean_weight: (weight_sum / f64::from(n)) as f32,
        };
        self.history = Some(History {
            color: out,
            weight,
            view: input.output_view,
        });
        Ok(&self.history.as_ref().expect("just stored").color)
    }
}

/// The kernel parameters of one frame: the GPU kernel gets exactly these.
/// `previous` is the view of the history to read (`None` = no history; the
/// caller checks that it has the output's size and that `reset` is unset).
pub fn frame_params(
    config: &HsaaConfig,
    input: &FrameInput<'_>,
    previous: Option<&EyeView>,
) -> Result<Params, HsaaError> {
    let rk = input.render_view.intrinsics;
    if rk.width != input.color.width() || rk.height != input.color.height() {
        return Err(HsaaError::RenderSizeMismatch);
    }
    view_params(
        config,
        &input.render_view,
        &input.output_view,
        if input.reset { None } else { previous },
        input.motion,
        false,
    )
}

/// [`frame_params`] from the views alone, for callers whose render is not a
/// CPU [`Image`] (the GPU stream path reads it straight from the game's
/// texture). `reset` drops `previous`.
pub fn view_params(
    config: &HsaaConfig,
    render_view: &EyeView,
    output_view: &EyeView,
    previous: Option<&EyeView>,
    motion: Option<&MotionGrid>,
    reset: bool,
) -> Result<Params, HsaaError> {
    let motion_layout = motion.map(|m| {
        let (w, h) = m.grid_size();
        (w as u32, h as u32, m.block_px())
    });
    view_params_with_motion_layout(
        config,
        render_view,
        output_view,
        previous,
        motion_layout,
        reset,
    )
}

/// [`view_params`] when the motion grid stays GPU-resident and only its
/// `(grid_w, grid_h, block_px)` layout is passed from the host.
pub fn view_params_with_motion_layout(
    config: &HsaaConfig,
    render_view: &EyeView,
    output_view: &EyeView,
    previous: Option<&EyeView>,
    motion_layout: Option<(u32, u32, f32)>,
    reset: bool,
) -> Result<Params, HsaaError> {
    let rk = render_view.intrinsics;
    let ok = output_view.intrinsics;
    let bad = |w: usize, h: usize| w == 0 || h == 0 || w > Image::MAX_DIM || h > Image::MAX_DIM;
    if bad(rk.width, rk.height) {
        return Err(HsaaError::RenderSizeMismatch);
    }
    if bad(ok.width, ok.height) {
        return Err(HsaaError::Image(ImageError::InvalidDimensions));
    }
    let render_px_per_output =
        (rk.width as f32 / ok.width as f32).max(rk.height as f32 / ok.height as f32);
    let radius = config.radius(render_px_per_output);
    let mut flags = 0;
    let to_previous = match previous {
        Some(v) if !reset => {
            flags |= Params::HAS_HISTORY;
            ViewMap::new(output_view, v).projection()
        }
        _ => Default::default(),
    };
    let (mut grid_w, mut grid_h, mut block_px) = (0, 0, 0.0);
    if let Some((w, h, px)) = motion_layout {
        flags |= Params::HAS_MOTION;
        (grid_w, grid_h, block_px) = (w, h, px);
    }
    if config.linear_input {
        flags |= Params::LINEAR_INPUT;
    }
    if config.tight_2x2 {
        flags |= Params::TIGHT_2X2;
    }
    if config.edge_directed {
        flags |= Params::EDGE_DIRECTED;
    }
    let to_render = ViewMap::new(output_view, render_view).projection();
    if to_render.is_native_identity() {
        flags |= Params::NATIVE_1TO1;
    }
    Ok(Params {
        to_render,
        to_previous,
        output_width: ok.width as u32,
        output_height: ok.height as u32,
        flags,
        inv_radius2: 1.0 / (radius * radius),
        max_history_weight: config.max_history_weight,
        spatial_weight: config.spatial_weight,
        clip_gamma: config.clip_gamma,
        clip_gamma_static: config.clip_gamma_static,
        static_motion_px: config.static_motion_px,
        min_deviation: config.min_deviation,
        clip_weight_falloff: config.clip_weight_falloff,
        clip_reset_ratio: config.clip_reset_ratio,
        min_blend_alpha: config.min_blend_alpha,
        min_clipped_weight: config.min_clipped_weight,
        luma_reactivity: config.luma_reactivity,
        motion_grid_w: grid_w,
        motion_grid_h: grid_h,
        motion_block_px: block_px,
    })
}

/// Last frame's colour and weight, as the kernel reads them.
struct HistoryRef<'a> {
    color: &'a Image,
    weight: &'a [f32],
}

impl Texels for HistoryRef<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.color.width() as u32
    }
    #[inline]
    fn height(&self) -> u32 {
        self.color.height() as u32
    }
    #[inline]
    fn fetch(&self, x: u32, y: u32) -> V3 {
        self.color.fetch(x, y)
    }
}

impl snail_hsaa_kernel::WeightedTexels for HistoryRef<'_> {
    #[inline]
    fn fetch_weight(&self, x: u32, y: u32) -> f32 {
        self.weight[y as usize * self.color.width() + x as usize]
    }
}

impl snail_hsaa_kernel::History for HistoryRef<'_> {
    #[inline]
    fn width(&self) -> u32 {
        self.color.width() as u32
    }
    #[inline]
    fn height(&self) -> u32 {
        self.color.height() as u32
    }
    #[inline]
    fn sample_bilinear(&self, x: f32, y: f32) -> snail_hsaa_kernel::Weighted {
        snail_hsaa_kernel::bilinear_weighted::<StdMath, _>(self, x, y)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::image::Rgb;
    use crate::jitter::{jitter_tangents, JitterSequence};
    use crate::metrics::psnr;
    use snail_ssw::{EyeIntrinsics, Quat};

    /// Fine diagonal stripes: above the render Nyquist limit at ⅓ size.
    const FINE: f32 = 165.0;
    /// Medium stripes (~15 output px): resolvable, for motion tests.
    const MEDIUM: f32 = 40.0;

    fn scene(u: f32, v: f32, freq: f32) -> Rgb {
        let s = ((u * freq + v * freq * 0.24).sin() * 0.5 + 0.5).powf(1.5);
        [s, 0.5 * s + 0.2, 1.0 - s]
    }

    /// Renders `k` (with orientation `q`) box-filtering `aa × aa` samples
    /// per pixel (`aa = 1`: a game without anti-aliasing).
    fn render_aa(k: EyeIntrinsics, q: Quat, aa: u32) -> Image {
        render_freq(k, q, aa, FINE)
    }

    fn render_freq(k: EyeIntrinsics, q: Quat, aa: u32, freq: f32) -> Image {
        let n = (aa * aa) as f32;
        Image::from_fn(k.width, k.height, |x, y| {
            let mut acc = [0.0f32; 3];
            for sy in 0..aa {
                for sx in 0..aa {
                    let r = k.ray(
                        x as f32 + (sx as f32 + 0.5) / aa as f32,
                        y as f32 + (sy as f32 + 0.5) / aa as f32,
                    );
                    let d = q.rotate(r);
                    let c = scene(d[0] / -d[2], d[1] / -d[2], freq);
                    for i in 0..3 {
                        acc[i] += c[i] / n;
                    }
                }
            }
            acc
        })
        .unwrap()
    }

    fn render(k: EyeIntrinsics, q: Quat) -> Image {
        render_aa(k, q, 4)
    }

    fn reference(k: EyeIntrinsics, q: Quat) -> Image {
        render_aa(k, q, 4)
    }

    /// Single-frame Catmull-Rom upscale (the spatial baseline).
    fn upscale(src: &Image, w: usize, h: usize) -> Image {
        let sx = src.width() as f32 / w as f32;
        let sy = src.height() as f32 / h as f32;
        Image::from_fn(w, h, |x, y| {
            src.catmull_rom((x as f32 + 0.5) * sx, (y as f32 + 0.5) * sy)
        })
        .unwrap()
    }

    #[test]
    fn rejects_mismatched_render_size() {
        let k = EyeIntrinsics::symmetric(1.0, 8, 8);
        let img = Image::filled(4, 4, [0.0; 3]).unwrap();
        let mut h = Hsaa::new(HsaaConfig::default());
        let err = h.process(&FrameInput {
            color: &img,
            render_view: EyeView::new(Quat::IDENTITY, k),
            output_view: EyeView::new(Quat::IDENTITY, k),
            motion: None,
            reset: false,
        });
        assert_eq!(err.err(), Some(HsaaError::RenderSizeMismatch));
    }

    #[test]
    fn native_resolution_without_jitter_is_nearly_the_input() {
        let k = EyeIntrinsics::symmetric(0.5, 48, 48);
        let img = render(k, Quat::IDENTITY);
        let mut h = Hsaa::new(HsaaConfig::default());
        for _ in 0..4 {
            let out = h
                .process(&FrameInput {
                    color: &img,
                    render_view: EyeView::new(Quat::IDENTITY, k),
                    output_view: EyeView::new(Quat::IDENTITY, k),
                    motion: None,
                    reset: false,
                })
                .unwrap()
                .clone();
            assert!(psnr(&out, &img) > 45.0, "{}", psnr(&out, &img));
        }
        assert!(h.stats().history_fraction > 0.99);
    }

    #[test]
    fn jittered_accumulation_beats_a_single_frame_upscale() {
        let out_k = EyeIntrinsics::symmetric(0.5, 96, 96);
        let render_k = out_k.scaled_to(32, 32);
        let truth = reference(out_k, Quat::IDENTITY);
        let spatial = psnr(
            &upscale(&render_aa(render_k, Quat::IDENTITY, 1), 96, 96),
            &truth,
        );
        let mut seq = JitterSequence::new(16);
        let mut h = Hsaa::new(HsaaConfig::default());
        let mut last = None;
        for _ in 0..32 {
            let j = seq.advance();
            let rk = jitter_tangents(render_k, j);
            let img = render_aa(rk, Quat::IDENTITY, 1);
            let out = h
                .process(&FrameInput {
                    color: &img,
                    render_view: EyeView::new(Quat::IDENTITY, rk),
                    output_view: EyeView::new(Quat::IDENTITY, out_k),
                    motion: None,
                    reset: false,
                })
                .unwrap()
                .clone();
            last = Some(psnr(&out, &truth));
        }
        let last = last.unwrap();
        assert!(
            last > spatial + 2.0,
            "spatial {spatial:.2} dB, hsaa {last:.2} dB"
        );
    }

    #[test]
    fn follows_a_head_turn_without_smearing() {
        // Head turns ~1.9 output px per frame. HSAA told the real views must
        // stay sharp; HSAA told nothing moved (blind) must smear.
        let out_k = EyeIntrinsics::symmetric(0.5, 96, 96);
        let render_k = out_k.scaled_to(48, 48);
        let run = |blind: bool| {
            let mut seq = JitterSequence::new(8);
            let mut h = Hsaa::new(HsaaConfig::default());
            let mut score = 0.0;
            for f in 0..24 {
                let q = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.02 * f as f32);
                let j = seq.advance();
                let rk = jitter_tangents(render_k, j);
                let img = render_freq(rk, q, 4, MEDIUM);
                let told = if blind { Quat::IDENTITY } else { q };
                let out = h
                    .process(&FrameInput {
                        color: &img,
                        render_view: EyeView::new(told, rk),
                        output_view: EyeView::new(told, out_k),
                        motion: None,
                        reset: false,
                    })
                    .unwrap()
                    .clone();
                score = psnr(&out, &render_freq(out_k, q, 4, MEDIUM));
            }
            (score, h.stats().history_fraction)
        };
        let (good, hist) = run(false);
        let (blind, _) = run(true);
        let q_end = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.02 * 23.0);
        let spatial = psnr(
            &upscale(&render_freq(render_k, q_end, 4, MEDIUM), 96, 96),
            &render_freq(out_k, q_end, 4, MEDIUM),
        );
        assert!(
            good > blind + 3.0,
            "views {good:.2} dB, blind {blind:.2} dB"
        );
        assert!(
            good > spatial - 0.5,
            "views {good:.2} dB, spatial {spatial:.2} dB"
        );
        assert!(hist > 0.9);
    }

    #[test]
    fn reset_drops_the_history() {
        let k = EyeIntrinsics::symmetric(0.5, 16, 16);
        let img = Image::filled(16, 16, [0.5; 3]).unwrap();
        let mut h = Hsaa::new(HsaaConfig::default());
        let mut input = FrameInput {
            color: &img,
            render_view: EyeView::new(Quat::IDENTITY, k),
            output_view: EyeView::new(Quat::IDENTITY, k),
            motion: None,
            reset: false,
        };
        h.process(&input).unwrap();
        input.reset = true;
        h.process(&input).unwrap();
        assert_eq!(h.stats().history_fraction, 0.0);
    }

    #[test]
    fn a_new_object_replaces_the_old_colour_quickly() {
        // Disocclusion: the history is black, the scene becomes white.
        let k = EyeIntrinsics::symmetric(0.5, 32, 32);
        let black = Image::filled(16, 16, [0.0; 3]).unwrap();
        let white = Image::filled(16, 16, [1.0; 3]).unwrap();
        let rk = k.scaled_to(16, 16);
        let mut h = Hsaa::new(HsaaConfig::default());
        for img in [&black, &black, &black, &white] {
            h.process(&FrameInput {
                color: img,
                render_view: EyeView::new(Quat::IDENTITY, rk),
                output_view: EyeView::new(Quat::IDENTITY, k),
                motion: None,
                reset: false,
            })
            .unwrap();
        }
        let out = h.history.as_ref().unwrap().color.pixels()[16 * 32 + 16];
        assert!(out[0] > 0.95, "{out:?}");
        assert!(h.stats().clipped_fraction > 0.9);
    }

    /// Regression test for RC-1..RC-3: at 20 % scale without jitter, inter-texel
    /// pixels must converge uniformly when a bright bar moves off a dark room.
    #[test]
    fn no_jitter_low_scale_converges_uniformly_without_comb_trails() {
        let out_k = EyeIntrinsics::symmetric(0.5, 120, 120);
        let rk = out_k.scaled_to(24, 24);
        let dark = [0.02f32; 3];
        let bright = [0.80f32; 3];
        let frame_img = |x0: usize, x1: usize| {
            Image::from_fn(24, 24, |x, _| if x >= x0 && x < x1 { bright } else { dark }).unwrap()
        };
        let cfg = HsaaConfig {
            linear_input: true,
            ..HsaaConfig::live_no_jitter()
        };
        let mut h = Hsaa::new(cfg);
        let bar = frame_img(8, 12);
        // Saturate history weight on the bar in place (48 frames).
        for _ in 0..48 {
            h.process(&FrameInput {
                color: &bar,
                render_view: EyeView::new(Quat::IDENTITY, rk),
                output_view: EyeView::new(Quat::IDENTITY, out_k),
                motion: None,
                reset: false,
            })
            .unwrap();
        }
        // Shift bar away completely and step 3 frames.
        let moved = frame_img(18, 22);
        let mut out = bar.clone();
        for _ in 0..3 {
            out = h
                .process(&FrameInput {
                    color: &moved,
                    render_view: EyeView::new(Quat::IDENTITY, rk),
                    output_view: EyeView::new(Quat::IDENTITY, out_k),
                    motion: None,
                    reset: false,
                })
                .unwrap()
                .clone();
        }
        // Inspect the entire vacated bar region (`x = 40..60`, interior `y = 20..100`):
        // no inter-texel comb pixel may stay bright in sRGB.
        let mut worst_srgb = 0.0f32;
        let expected_srgb = crate::metrics::linear_to_srgb(dark[0]);
        for y in 20..100 {
            for x in 40..60 {
                let p = out.pixels()[y * 120 + x];
                let srgb = crate::metrics::linear_to_srgb(p[0]);
                worst_srgb = worst_srgb.max((srgb - expected_srgb) * 255.0);
            }
        }
        assert!(
            worst_srgb < 12.0,
            "comb trail left max {worst_srgb:.1}/255 sRGB error in vacated wake"
        );
    }

    /// Regression test for RC-4: perceptual (`linear_input: true`) suppresses
    /// sRGB wake residual much better than linear-space clipping/blending.
    #[test]
    fn linear_perceptual_mode_suppresses_dark_room_ghost() {
        let out_k = EyeIntrinsics::symmetric(0.5, 100, 100);
        let rk = out_k.scaled_to(20, 20);
        let dark = [0.02f32; 3];
        let sleeve = [0.85f32; 3];
        let bar =
            Image::from_fn(20, 20, |x, _| if x == 8 || x == 9 { sleeve } else { dark }).unwrap();
        let cleared = Image::filled(20, 20, dark).unwrap();
        let ref_cleared = Image::filled(100, 100, dark).unwrap();
        let wake_mask: Vec<bool> = (0..100 * 100)
            .map(|i| {
                let x = i % 100;
                (40..50).contains(&x)
            })
            .collect();

        let run = |linear_input: bool| {
            let mut h = Hsaa::new(HsaaConfig {
                linear_input,
                min_blend_alpha: 0.05,
                luma_reactivity: 0.0,
                clip_weight_falloff: 0.0,
                ..HsaaConfig::live_no_jitter()
            });
            for _ in 0..24 {
                h.process(&FrameInput {
                    color: &bar,
                    render_view: EyeView::new(Quat::IDENTITY, rk),
                    output_view: EyeView::new(Quat::IDENTITY, out_k),
                    motion: None,
                    reset: false,
                })
                .unwrap();
            }
            let out = h
                .process(&FrameInput {
                    color: &cleared,
                    render_view: EyeView::new(Quat::IDENTITY, rk),
                    output_view: EyeView::new(Quat::IDENTITY, out_k),
                    motion: None,
                    reset: false,
                })
                .unwrap()
                .clone();
            crate::metrics::wake_error_srgb(&out, &ref_cleared, &wake_mask, true).unwrap()
        };

        let linear_space = run(false);
        let perceptual = run(true);
        assert!(
            perceptual.p99_srgb < linear_space.p99_srgb,
            "expected perceptual p99 ({:.2}) < linear ({:.2})",
            perceptual.p99_srgb,
            linear_space.p99_srgb
        );
    }

    #[test]
    fn native_1to1_flag_set_only_for_unjittered_native_render() {
        let out_k = EyeIntrinsics::symmetric(0.5, 1600, 1792);
        let out_view = EyeView::new(Quat::IDENTITY, out_k);
        let cfg = HsaaConfig::live_no_jitter();

        let p_native =
            view_params_with_motion_layout(&cfg, &out_view, &out_view, None, None, false).unwrap();
        assert_ne!(p_native.flags & Params::NATIVE_1TO1, 0);

        let scaled_view = EyeView::new(Quat::IDENTITY, out_k.scaled_to(1120, 1254));
        let p_scaled =
            view_params_with_motion_layout(&cfg, &scaled_view, &out_view, None, None, false)
                .unwrap();
        assert_eq!(p_scaled.flags & Params::NATIVE_1TO1, 0);

        let proj_jitter = EyeView::new(
            Quat::IDENTITY,
            jitter_tangents(out_k, crate::jitter::Jitter { x: 0.25, y: -0.25 }),
        );
        let p_proj =
            view_params_with_motion_layout(&cfg, &proj_jitter, &out_view, None, None, false)
                .unwrap();
        assert_eq!(p_proj.flags & Params::NATIVE_1TO1, 0);

        let rot_jitter = EyeView::new(Quat::from_axis_angle([0.0, 1.0, 0.0], 0.002), out_k);
        let p_rot = view_params_with_motion_layout(&cfg, &rot_jitter, &out_view, None, None, false)
            .unwrap();
        assert_eq!(p_rot.flags & Params::NATIVE_1TO1, 0);
    }
}
