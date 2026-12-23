//! Spatial resampling and Contrast Adaptive Sharpening (CAS) helpers + offline filter benchmark.

use core::fmt;

use snail_core::TimestampNs;
use snail_timing::SamplingFilter;

/// Spatial upscaling and sharpening quality preset.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum ResampleQuality {
    /// Fast bilinear scaling without sharpening.
    Bilinear,
    /// Bilinear scaling followed by luma Contrast Adaptive Sharpening (CAS).
    BilinearCas,
    /// Separable 4-tap Lanczos-2 (or edge-adaptive) resample plus luma CAS.
    #[default]
    Lanczos2Cas,
    /// Snapdragon Game Super Resolution 1 (edge direction) in the GPU shader.
    /// It has its own fixed sharpening; the offline CPU resampler lacks it.
    Sgsr,
    /// HSAA (Helix Snail Anti-Aliasing): temporal reconstruction of each eye
    /// at the stream size before compositing (`StereoHsaa`), then the user's
    /// explicit CAS at 1:1. Where it cannot run (downscaling, no
    /// `VK_KHR_vulkan_memory_model`) it falls back to Lanczos-2 + CAS. GPU
    /// only.
    Hsaa,
}

impl ResampleQuality {
    /// Stable lowercase identifier for CLI arguments and telemetry logs.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Bilinear => "bilinear",
            Self::BilinearCas => "bilinear-cas",
            Self::Lanczos2Cas => "lanczos",
            Self::Sgsr => "sgsr",
            Self::Hsaa => "hsaa",
        }
    }
}

/// Maps Auto-DRS sampling recommendations and quality preference to GPU shader parameters.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) fn resolve_shader_sampling(
    filter: SamplingFilter,
    quality: ResampleQuality,
    sharpness_mille: u16,
) -> (u32, f32) {
    if filter == SamplingFilter::Bypass || quality == ResampleQuality::Bilinear {
        return (0, 0.0);
    }
    if quality == ResampleQuality::Sgsr {
        return (4, 0.0);
    }
    let clamped = sharpness_mille.min(1_000);
    if clamped == 0 {
        return (0, 0.0);
    }
    let sharpness = f32::from(clamped) / 1_000.0;
    let mode = match (quality, filter) {
        (ResampleQuality::BilinearCas, _)
        | (ResampleQuality::Lanczos2Cas | ResampleQuality::Hsaa, SamplingFilter::BilinearCas) => 1,
        (ResampleQuality::Lanczos2Cas | ResampleQuality::Hsaa, SamplingFilter::Lanczos2Cas) => 2,
        (ResampleQuality::Lanczos2Cas | ResampleQuality::Hsaa, SamplingFilter::EdgeAdaptiveCas) => {
            3
        }
        (_, SamplingFilter::Bypass) | (ResampleQuality::Bilinear | ResampleQuality::Sgsr, _) => 0,
    };
    (mode, sharpness)
}

/// Shader strength of the sharpness slider: AMD's strongest CAS (1.0) halfway,
/// and the edge boost of `cas.glsl` on top up to 2.0. Automatic sharpening
/// never goes past 1.0.
fn slider_strength(percent: u8) -> f32 {
    f32::from(percent.min(100)) / 50.0
}

/// Gentle CAS post-filter for HSAA's `rgba16f` output (`rgb, weight`).
/// Uses compositor shader mode `5` (`hsaa_confidence_CAS`), which scales
/// sharpness locally by HSAA's accumulated weight (`raw.a`) so settled
/// regions regain crispness without amplifying disocclusion edges.
pub fn resolve_hsaa_post_sampling(
    src_extent: Option<[u32; 2]>,
    dst_extent: [u32; 2],
    explicit_sharpness_percent: u8,
) -> (u32, f32) {
    if explicit_sharpness_percent > 0 {
        return (5, slider_strength(explicit_sharpness_percent));
    }
    let Some([src_w, src_h]) = src_extent else {
        return (0, 0.0);
    };
    let [dst_w, dst_h] = dst_extent;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return (0, 0.0);
    }
    if src_w.abs_diff(dst_w) <= 1 && src_h.abs_diff(dst_h) <= 1 {
        return (0, 0.0);
    }
    let ratio = (src_w as f32 / dst_w as f32)
        .min(src_h as f32 / dst_h as f32)
        .clamp(0.1, 1.0);
    let auto_sharp = (0.12 + (1.0 - ratio) * 0.22).clamp(0.15, 0.30);
    (5, auto_sharp)
}

/// Geometry-aware shader sampling resolution across upscaling (`src < dst`),
/// native 1:1 (`src == dst` within ±1 px), and downscaling (`src > dst`).
pub fn resolve_effective_shader_sampling(
    src_extent: Option<[u32; 2]>,
    dst_extent: [u32; 2],
    drs_filter: SamplingFilter,
    quality: ResampleQuality,
    drs_sharpness_mille: u16,
    explicit_sharpness_percent: u8,
) -> (u32, f32) {
    let explicit_sharp =
        (explicit_sharpness_percent > 0).then(|| slider_strength(explicit_sharpness_percent));

    let Some([src_w, src_h]) = src_extent else {
        return explicit_sharp.map_or((0, 0.0), |s| (1, s));
    };
    let [dst_w, dst_h] = dst_extent;
    if src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0 {
        return explicit_sharp.map_or((0, 0.0), |s| (1, s));
    }

    if src_w.abs_diff(dst_w) <= 1 && src_h.abs_diff(dst_h) <= 1 {
        // Native 1:1: upscalers enter clean bypass; explicit CAS stays available.
        return explicit_sharp.map_or((0, 0.0), |s| (1, s));
    }

    let is_upscale = (src_w.saturating_add(1) < dst_w && src_h <= dst_h.saturating_add(1))
        || (src_h.saturating_add(1) < dst_h && src_w <= dst_w.saturating_add(1));
    if is_upscale {
        let ratio_w = (src_w as f32) / (dst_w as f32);
        let ratio_h = (src_h as f32) / (dst_h as f32);
        let min_ratio = ratio_w.min(ratio_h).clamp(0.1, 1.0);
        let auto_sharp = if drs_sharpness_mille > 0 {
            f32::from(drs_sharpness_mille.min(1_000)) / 1_000.0
        } else {
            ((1.0 - min_ratio) * 1.5).clamp(0.05, 0.80)
        };
        match quality {
            ResampleQuality::Bilinear => explicit_sharp.map_or((0, 0.0), |s| (1, s)),
            ResampleQuality::BilinearCas => (1, explicit_sharp.unwrap_or(auto_sharp)),
            // HSAA lands here only when it could not run: Lanczos instead.
            ResampleQuality::Lanczos2Cas | ResampleQuality::Hsaa => {
                let mode = if min_ratio < 0.65 || drs_filter == SamplingFilter::EdgeAdaptiveCas {
                    3
                } else {
                    2
                };
                (mode, explicit_sharp.unwrap_or(auto_sharp))
            }
            ResampleQuality::Sgsr => (4, 0.0),
        }
    } else {
        // Downscaling / supersampling: Lanczos-2 (clean at 0% or + CAS at >0%), never SGSR.
        let s = explicit_sharp.unwrap_or(0.0);
        match quality {
            ResampleQuality::Bilinear => {
                if s > 0.0 {
                    (1, s)
                } else {
                    (0, 0.0)
                }
            }
            ResampleQuality::BilinearCas
            | ResampleQuality::Lanczos2Cas
            | ResampleQuality::Sgsr
            | ResampleQuality::Hsaa => (2, s),
        }
    }
}

/// Bounded counters describing spatial sampling & CAS sharpening activity.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SamplingStats {
    pub frames_processed: u64,
    pub upscaled_frames: u64,
    pub cas_applied_frames: u64,
    pub last_src_width: u32,
    pub last_src_height: u32,
    pub last_dst_width: u32,
    pub last_dst_height: u32,
    pub last_sharpness_mille: u16,
    pub last_filter_mode: u8,
}

impl SamplingStats {
    /// [`Self::last_filter_mode`] of frames HSAA reconstructed (not a
    /// compositor shader mode: the compositor then samples HSAA's output).
    pub const HSAA_MODE: u8 = 5;

    /// Human-readable name for [`Self::last_filter_mode`].
    pub const fn filter_mode_name(mode: u8) -> &'static str {
        match mode {
            0 => "bypass",
            1 => "bilinear-cas",
            2 => "lanczos2-cas",
            3 => "edge-cas",
            4 => "sgsr",
            SamplingStats::HSAA_MODE => "hsaa",
            _ => "unknown",
        }
    }
}

/// Validated even-dimension YUV 4:2:0 (I420) frame geometry for offline filter checks.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct I420Geometry {
    width: u32,
    height: u32,
}

impl I420Geometry {
    /// Validates even nonzero dimensions (`2..=8192`).
    pub const fn new(width: u32, height: u32) -> Result<Self, SamplingError> {
        if width < 2 || height < 2 || width > 8_192 || height > 8_192 {
            return Err(SamplingError::InvalidDimensions);
        }
        if !width.is_multiple_of(2) || !height.is_multiple_of(2) {
            return Err(SamplingError::OddDimensions);
        }
        Ok(Self { width, height })
    }

    pub const fn width(self) -> u32 {
        self.width
    }

    pub const fn height(self) -> u32 {
        self.height
    }

    pub const fn i420_bytes(self) -> usize {
        let w = self.width as usize;
        let h = self.height as usize;
        let y = w * h;
        let uv = (w / 2) * (h / 2);
        y + uv + uv
    }
}

/// CPU-accessible planar I420 frame used by `snail-server sampling-tool` and filter tests.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct I420Frame {
    geometry: I420Geometry,
    yuv: Vec<u8>,
    captured_at: Option<TimestampNs>,
}

impl I420Frame {
    /// Builds a validated planar I420 frame.
    pub fn new(
        width: u32,
        height: u32,
        yuv: Vec<u8>,
        captured_at: Option<TimestampNs>,
    ) -> Result<Self, SamplingError> {
        let geometry = I420Geometry::new(width, height)?;
        let expected = geometry.i420_bytes();
        if yuv.len() != expected {
            return Err(SamplingError::BufferLength {
                expected,
                actual: yuv.len(),
            });
        }
        Ok(Self {
            geometry,
            yuv,
            captured_at,
        })
    }

    pub const fn width(&self) -> u32 {
        self.geometry.width
    }

    pub const fn height(&self) -> u32 {
        self.geometry.height
    }

    pub fn yuv(&self) -> &[u8] {
        &self.yuv
    }

    pub const fn captured_at(&self) -> Option<TimestampNs> {
        self.captured_at
    }
}

/// Rejection from [`I420Geometry`] or [`I420Resampler`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SamplingError {
    InvalidDimensions,
    OddDimensions,
    BufferLength {
        expected: usize,
        actual: usize,
    },
    /// The filter has no CPU implementation.
    GpuOnly,
}

impl fmt::Display for SamplingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidDimensions => write!(f, "sampling dimensions must be within 2..=8192"),
            Self::OddDimensions => write!(f, "I420 sampling dimensions must be even"),
            Self::BufferLength { expected, actual } => {
                write!(f, "expected {expected} I420 bytes, got {actual}")
            }
            Self::GpuOnly => write!(f, "this filter only runs in the GPU shader"),
        }
    }
}

impl std::error::Error for SamplingError {}

/// Safe-Rust CPU spatial resampler + luma Contrast Adaptive Sharpening (CAS).
#[derive(Clone, Debug, Default)]
pub struct I420Resampler {
    stats: SamplingStats,
}

impl I420Resampler {
    /// Creates a new resampler with zeroed counters.
    pub const fn new() -> Self {
        Self {
            stats: SamplingStats {
                frames_processed: 0,
                upscaled_frames: 0,
                cas_applied_frames: 0,
                last_src_width: 0,
                last_src_height: 0,
                last_dst_width: 0,
                last_dst_height: 0,
                last_sharpness_mille: 0,
                last_filter_mode: 0,
            },
        }
    }

    /// Resets bounded counters for a fresh session.
    pub fn reset_stats(&mut self) {
        self.stats = SamplingStats::default();
    }

    /// Returns bounded resampling and CAS statistics.
    pub const fn stats(&self) -> SamplingStats {
        self.stats
    }

    /// Resamples `src` to `dst` and applies luma CAS when `sharpness_mille > 0`.
    pub fn resample_and_sharpen(
        &mut self,
        src: &I420Frame,
        dst: I420Geometry,
        quality: ResampleQuality,
        sharpness_mille: u16,
    ) -> Result<I420Frame, SamplingError> {
        if matches!(quality, ResampleQuality::Sgsr | ResampleQuality::Hsaa) {
            return Err(SamplingError::GpuOnly);
        }
        let src_cfg = I420Geometry::new(src.width(), src.height())?;
        if src.yuv().len() != src_cfg.i420_bytes() {
            return Err(SamplingError::BufferLength {
                expected: src_cfg.i420_bytes(),
                actual: src.yuv().len(),
            });
        }

        let sw = src.width() as usize;
        let sh = src.height() as usize;
        let dw = dst.width() as usize;
        let dh = dst.height() as usize;
        let sharpness = sharpness_mille.min(1_000);
        let apply_cas = sharpness > 0 && quality != ResampleQuality::Bilinear;
        let same_geometry = sw == dw && sh == dh;

        self.stats.frames_processed = self.stats.frames_processed.saturating_add(1);
        self.stats.last_src_width = src.width();
        self.stats.last_src_height = src.height();
        self.stats.last_dst_width = dst.width();
        self.stats.last_dst_height = dst.height();
        self.stats.last_sharpness_mille = if apply_cas { sharpness } else { 0 };

        if same_geometry && !apply_cas {
            return I420Frame::new(
                dst.width(),
                dst.height(),
                src.yuv().to_vec(),
                src.captured_at(),
            );
        }

        let s_luma_len = sw * sh;
        let s_chroma_len = (sw / 2) * (sh / 2);
        let s_y = &src.yuv()[..s_luma_len];
        let s_u = &src.yuv()[s_luma_len..s_luma_len + s_chroma_len];
        let s_v = &src.yuv()[s_luma_len + s_chroma_len..];

        let mut out = vec![0_u8; dst.i420_bytes()];
        let d_luma_len = dw * dh;
        let d_chroma_len = (dw / 2) * (dh / 2);

        if same_geometry {
            out.copy_from_slice(src.yuv());
        } else {
            self.stats.upscaled_frames = self.stats.upscaled_frames.saturating_add(1);
            let (d_y, d_chroma) = out.split_at_mut(d_luma_len);
            let (d_u, d_v) = d_chroma.split_at_mut(d_chroma_len);

            match quality {
                ResampleQuality::Lanczos2Cas => resize_plane_lanczos2(s_y, sw, sh, d_y, dw, dh),
                ResampleQuality::Bilinear | ResampleQuality::BilinearCas => {
                    resize_plane_bilinear(s_y, sw, sh, d_y, dw, dh);
                }
                ResampleQuality::Sgsr | ResampleQuality::Hsaa => unreachable!("rejected above"),
            }
            resize_plane_bilinear(s_u, sw / 2, sh / 2, d_u, dw / 2, dh / 2);
            resize_plane_bilinear(s_v, sw / 2, sh / 2, d_v, dw / 2, dh / 2);
        }

        if apply_cas {
            self.stats.cas_applied_frames = self.stats.cas_applied_frames.saturating_add(1);
            let mut sharpened = vec![0_u8; d_luma_len];
            apply_cas_luma(&out[..d_luma_len], &mut sharpened, dw, dh, sharpness);
            out[..d_luma_len].copy_from_slice(&sharpened);
        }

        I420Frame::new(dst.width(), dst.height(), out, src.captured_at())
    }
}

/// Computes the mean horizontal+vertical luma edge gradient for quality checks.
pub fn luma_edge_contrast_score(frame: &I420Frame) -> u64 {
    let width = frame.width() as usize;
    let height = frame.height() as usize;
    if width < 2 || height < 2 {
        return 0;
    }
    let y_plane = &frame.yuv()[..width * height];
    let mut sum = 0_u64;
    let mut count = 0_u64;
    for y in 0..(height - 1) {
        let row = &y_plane[y * width..(y + 1) * width];
        let next_row = &y_plane[(y + 1) * width..(y + 2) * width];
        for x in 0..(width - 1) {
            let dx = u64::from(row[x].abs_diff(row[x + 1]));
            let dy = u64::from(row[x].abs_diff(next_row[x]));
            sum = sum.saturating_add(dx + dy);
            count = count.saturating_add(1);
        }
    }
    sum.saturating_mul(1_000).checked_div(count).unwrap_or(0)
}

struct Tap4 {
    idx: [usize; 4],
    w: [f32; 4],
}

fn build_lanczos2_taps(src_len: usize, dst_len: usize) -> Vec<Tap4> {
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let center = (d as f32 + 0.5) * (src_len as f32) / (dst_len as f32) - 0.5;
        let base = center.floor() as isize;
        let mut idx = [0_usize; 4];
        let mut w = [0.0_f32; 4];
        let mut wsum = 0.0_f32;
        for (k, tap) in (-1_isize..=2_isize).enumerate() {
            idx[k] = (base + tap).clamp(0, (src_len - 1) as isize) as usize;
            let weight = lanczos2(center - (base + tap) as f32);
            w[k] = weight;
            wsum += weight;
        }
        if wsum > 0.0 {
            let inv = 1.0 / wsum;
            for item in &mut w {
                *item *= inv;
            }
        }
        taps.push(Tap4 { idx, w });
    }
    taps
}

fn resize_plane_lanczos2(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    let x_taps = build_lanczos2_taps(sw, dw);
    let y_taps = build_lanczos2_taps(sh, dh);
    let mut horiz = vec![0.0_f32; dw * sh];

    for sy in 0..sh {
        let s_row = &src[sy * sw..(sy + 1) * sw];
        let h_row = &mut horiz[sy * dw..(sy + 1) * dw];
        for (out_px, tap) in h_row.iter_mut().zip(x_taps.iter()) {
            *out_px = f32::from(s_row[tap.idx[0]]) * tap.w[0]
                + f32::from(s_row[tap.idx[1]]) * tap.w[1]
                + f32::from(s_row[tap.idx[2]]) * tap.w[2]
                + f32::from(s_row[tap.idx[3]]) * tap.w[3];
        }
    }

    for (dy, tap) in y_taps.iter().enumerate() {
        let r0 = &horiz[tap.idx[0] * dw..(tap.idx[0] + 1) * dw];
        let r1 = &horiz[tap.idx[1] * dw..(tap.idx[1] + 1) * dw];
        let r2 = &horiz[tap.idx[2] * dw..(tap.idx[2] + 1) * dw];
        let r3 = &horiz[tap.idx[3] * dw..(tap.idx[3] + 1) * dw];
        let d_row = &mut dst[dy * dw..(dy + 1) * dw];
        for dx in 0..dw {
            let acc = r0[dx] * tap.w[0] + r1[dx] * tap.w[1] + r2[dx] * tap.w[2] + r3[dx] * tap.w[3];
            d_row[dx] = acc.round().clamp(0.0, 255.0) as u8;
        }
    }
}

struct Tap2 {
    i0: usize,
    i1: usize,
    w1: f32,
}

fn build_bilinear_taps(src_len: usize, dst_len: usize) -> Vec<Tap2> {
    let mut taps = Vec::with_capacity(dst_len);
    for d in 0..dst_len {
        let sf = ((d as f32 + 0.5) * (src_len as f32) / (dst_len as f32) - 0.5)
            .clamp(0.0, (src_len - 1) as f32);
        let i0 = sf.floor() as usize;
        let i1 = (i0 + 1).min(src_len - 1);
        let w1 = sf - (i0 as f32);
        taps.push(Tap2 { i0, i1, w1 });
    }
    taps
}

fn resize_plane_bilinear(src: &[u8], sw: usize, sh: usize, dst: &mut [u8], dw: usize, dh: usize) {
    let x_taps = build_bilinear_taps(sw, dw);
    let y_taps = build_bilinear_taps(sh, dh);
    for (dy, yt) in y_taps.iter().enumerate() {
        let row0 = &src[yt.i0 * sw..(yt.i0 + 1) * sw];
        let row1 = &src[yt.i1 * sw..(yt.i1 + 1) * sw];
        let d_row = &mut dst[dy * dw..(dy + 1) * dw];
        for (out_px, xt) in d_row.iter_mut().zip(x_taps.iter()) {
            let p00 = f32::from(row0[xt.i0]);
            let p10 = f32::from(row0[xt.i1]);
            let p01 = f32::from(row1[xt.i0]);
            let p11 = f32::from(row1[xt.i1]);
            let top = p00 + (p10 - p00) * xt.w1;
            let bot = p01 + (p11 - p01) * xt.w1;
            *out_px = (top + (bot - top) * yt.w1).round().clamp(0.0, 255.0) as u8;
        }
    }
}

fn lanczos2(x: f32) -> f32 {
    let ax = x.abs();
    if ax < 1.0e-5 {
        1.0
    } else if ax >= 2.0 {
        0.0
    } else {
        let pix = core::f32::consts::PI * ax;
        (pix.sin() / pix) * ((pix * 0.5).sin() / (pix * 0.5))
    }
}

/// Below this strength CAS fades to nothing, so 0 % is the untouched image;
/// from here up it is AMD's own scale (`CAS_FULL_AT` in `cas.glsl`).
const CAS_FULL_AT: f32 = 0.2;

/// Weight of each of the four neighbours, from the lowest and highest linear
/// luma of the cross and a strength of 0..=1. CPU reference of `cas.glsl`.
fn cas_weight(lowest: f32, highest: f32, sharpness: f32) -> f32 {
    let amount = (lowest.min(1.0 - highest) / highest.max(1.0e-5))
        .clamp(0.0, 1.0)
        .sqrt();
    let sharp = sharpness.clamp(0.0, 1.0);
    -amount * (sharp / CAS_FULL_AT).min(1.0) / (8.0 - 3.0 * sharp)
}

/// Applies Contrast Adaptive Sharpening (CAS) across the luma plane.
fn apply_cas_luma(src: &[u8], dst: &mut [u8], width: usize, height: usize, sharpness_mille: u16) {
    if width < 3 || height < 3 || sharpness_mille == 0 {
        dst.copy_from_slice(src);
        return;
    }
    let sharpness = f32::from(sharpness_mille) / 1_000.0;
    // Squaring stands in for the sRGB decode, as in the shader.
    let load = |x: usize, y: usize| {
        let v = f32::from(src[y * width + x]) / 255.0;
        v * v
    };

    for y in 0..height {
        let ym = y.saturating_sub(1);
        let yp = (y + 1).min(height - 1);
        for x in 0..width {
            let xm = x.saturating_sub(1);
            let xp = (x + 1).min(width - 1);
            let c = load(x, y);
            let around = [load(x, ym), load(x, yp), load(xm, y), load(xp, y)];
            let lowest = around.into_iter().fold(c, f32::min);
            let highest = around.into_iter().fold(c, f32::max);
            let weight = cas_weight(lowest, highest, sharpness);
            let out = (around.into_iter().sum::<f32>() * weight + c) / (1.0 + 4.0 * weight);
            dst[y * width + x] = (out.clamp(0.0, 1.0).sqrt() * 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use snail_core::{ClockDomain, TimestampNs};

    use super::*;

    #[test]
    fn identity_without_cas_preserves_frame_and_timestamp() {
        let cfg = I420Geometry::new(64, 64).unwrap();
        let ts = Some(TimestampNs::new(ClockDomain::Pc, 42_000_000));
        let src = I420Frame::new(64, 64, vec![120_u8; cfg.i420_bytes()], ts).unwrap();
        let mut resampler = I420Resampler::new();
        let out = resampler
            .resample_and_sharpen(&src, cfg, ResampleQuality::Lanczos2Cas, 0)
            .unwrap();
        assert_eq!(out, src);
        assert_eq!(resampler.stats().frames_processed, 1);
        assert_eq!(resampler.stats().upscaled_frames, 0);
        assert_eq!(resampler.stats().cas_applied_frames, 0);
    }

    #[test]
    fn lanczos2_cas_upscale_improves_edge_contrast_over_bilinear() {
        let src_cfg = I420Geometry::new(224, 126).unwrap();
        let dst_cfg = I420Geometry::new(320, 180).unwrap();
        let mut yuv = vec![128_u8; src_cfg.i420_bytes()];
        for row in 0..126_usize {
            for col in 0..224_usize {
                let checker = ((row / 8) ^ (col / 8)) & 1;
                yuv[row * 224 + col] = if checker == 0 { 45 } else { 205 };
            }
        }
        let src = I420Frame::new(224, 126, yuv, None).unwrap();

        let mut bilin = I420Resampler::new();
        let out_bilin = bilin
            .resample_and_sharpen(&src, dst_cfg, ResampleQuality::Bilinear, 0)
            .unwrap();

        let mut cas = I420Resampler::new();
        let out_cas = cas
            .resample_and_sharpen(&src, dst_cfg, ResampleQuality::Lanczos2Cas, 500)
            .unwrap();

        assert_eq!(out_cas.yuv().len(), dst_cfg.i420_bytes());
        assert!(
            luma_edge_contrast_score(&out_cas) > luma_edge_contrast_score(&out_bilin),
            "Lanczos2+CAS should produce sharper edges than plain bilinear"
        );
        assert_eq!(cas.stats().upscaled_frames, 1);
        assert_eq!(cas.stats().cas_applied_frames, 1);
    }

    #[test]
    fn cas_strength_grows_from_nothing_to_the_amd_maximum() {
        assert_eq!(cas_weight(0.2, 0.6, 0.0), 0.0);
        // Mid grey is where CAS works the hardest: -1/5 at 100 %.
        assert!((cas_weight(0.5, 0.5, 1.0) + 0.2).abs() < 1.0e-6);
        assert!((cas_weight(0.5, 0.5, 0.5) + 1.0 / 6.5).abs() < 1.0e-6);
        let weights: Vec<f32> = (0..=20)
            .map(|step| cas_weight(0.2, 0.6, step as f32 / 20.0))
            .collect();
        assert!(weights.windows(2).all(|pair| pair[1] < pair[0]));
        // Black next to anything, and pure white, are left alone.
        assert_eq!(cas_weight(0.0, 0.6, 1.0), 0.0);
        assert_eq!(cas_weight(0.4, 1.0, 1.0), 0.0);
    }

    #[test]
    fn only_the_upper_half_of_the_slider_goes_past_amd_cas() {
        assert_eq!(slider_strength(50), 1.0);
        assert_eq!(slider_strength(100), 2.0);
        assert_eq!(slider_strength(u8::MAX), 2.0);
        // Automatic sharpening stays on AMD's scale.
        for eye in [160, 800, 1_500] {
            let (_, auto) = resolve_hsaa_post_sampling(Some([eye, eye]), [1_600, 1_600], 0);
            assert!(auto <= 0.3, "{auto}");
        }
    }

    #[test]
    fn resolve_shader_sampling_maps_quality_and_bypass() {
        assert_eq!(
            resolve_shader_sampling(SamplingFilter::Bypass, ResampleQuality::Lanczos2Cas, 0),
            (0, 0.0)
        );
        assert_eq!(
            resolve_shader_sampling(SamplingFilter::Lanczos2Cas, ResampleQuality::Bilinear, 450),
            (0, 0.0)
        );
        assert_eq!(
            resolve_shader_sampling(
                SamplingFilter::Lanczos2Cas,
                ResampleQuality::BilinearCas,
                450
            ),
            (1, 0.45)
        );
        assert_eq!(
            resolve_shader_sampling(
                SamplingFilter::Lanczos2Cas,
                ResampleQuality::Lanczos2Cas,
                450
            ),
            (2, 0.45)
        );
        assert_eq!(
            resolve_shader_sampling(
                SamplingFilter::EdgeAdaptiveCas,
                ResampleQuality::Lanczos2Cas,
                750
            ),
            (3, 0.75)
        );
        for filter in [
            SamplingFilter::BilinearCas,
            SamplingFilter::Lanczos2Cas,
            SamplingFilter::EdgeAdaptiveCas,
        ] {
            for sharpness in [0, 450] {
                assert_eq!(
                    resolve_shader_sampling(filter, ResampleQuality::Sgsr, sharpness),
                    (4, 0.0)
                );
            }
        }
        assert_eq!(
            resolve_shader_sampling(SamplingFilter::Bypass, ResampleQuality::Sgsr, 450),
            (0, 0.0)
        );
    }

    #[test]
    fn sgsr_cpu_resampler_returns_gpu_only() {
        let cfg = I420Geometry::new(64, 64).unwrap();
        let src = I420Frame::new(64, 64, vec![120_u8; cfg.i420_bytes()], None).unwrap();
        let mut resampler = I420Resampler::new();
        assert_eq!(
            resampler.resample_and_sharpen(&src, cfg, ResampleQuality::Sgsr, 450),
            Err(SamplingError::GpuOnly)
        );
        assert_eq!(resampler.stats().frames_processed, 0);
    }

    #[test]
    fn effective_shader_sampling_respects_all_regimes() {
        // 1:1 native: upscalers bypass at sharpness=0, CAS-only when sharpness>0.
        for quality in [
            ResampleQuality::Bilinear,
            ResampleQuality::BilinearCas,
            ResampleQuality::Lanczos2Cas,
            ResampleQuality::Sgsr,
        ] {
            assert_eq!(
                resolve_effective_shader_sampling(
                    Some([1600, 1792]),
                    [1600, 1792],
                    SamplingFilter::Bypass,
                    quality,
                    0,
                    0,
                ),
                (0, 0.0)
            );
            assert_eq!(
                resolve_effective_shader_sampling(
                    Some([1601, 1791]),
                    [1600, 1792],
                    SamplingFilter::Bypass,
                    quality,
                    0,
                    35,
                ),
                (1, 0.70)
            );
        }

        // Upscaling (src < dst): SGSR and Lanczos stay active even when DRS is Bypass/0.
        assert_eq!(
            resolve_effective_shader_sampling(
                Some([1440, 1600]),
                [1600, 1792],
                SamplingFilter::Bypass,
                ResampleQuality::Sgsr,
                0,
                50,
            ),
            (4, 0.0)
        );
        let (mode_lanczos, sharp_lanczos) = resolve_effective_shader_sampling(
            Some([1440, 1600]),
            [1600, 1792],
            SamplingFilter::Bypass,
            ResampleQuality::Lanczos2Cas,
            0,
            0,
        );
        assert_eq!(mode_lanczos, 2);
        assert!(sharp_lanczos > 0.05);

        // Downscaling (src > dst): Lanczos-2 clean at 0% and +CAS at >0%, never SGSR.
        assert_eq!(
            resolve_effective_shader_sampling(
                Some([2048, 2240]),
                [1600, 1792],
                SamplingFilter::Bypass,
                ResampleQuality::Sgsr,
                0,
                0,
            ),
            (2, 0.0)
        );
        assert_eq!(
            resolve_effective_shader_sampling(
                Some([2048, 2240]),
                [1600, 1792],
                SamplingFilter::Bypass,
                ResampleQuality::Lanczos2Cas,
                0,
                40,
            ),
            (2, 0.80)
        );

        // Mixed/anamorphic scaling (one axis up, one axis down): must not invoke upscale-only SGSR.
        assert_eq!(
            resolve_effective_shader_sampling(
                Some([1200, 2000]),
                [1600, 1600],
                SamplingFilter::Bypass,
                ResampleQuality::Sgsr,
                0,
                30,
            ),
            (2, 0.60)
        );
    }

    #[test]
    fn hsaa_post_sampling_scales_gently_and_honors_explicit() {
        let (mode_20, sharp_20) = resolve_hsaa_post_sampling(Some([320, 358]), [1600, 1792], 0);
        let (mode_50, sharp_50) = resolve_hsaa_post_sampling(Some([800, 896]), [1600, 1792], 0);
        let (mode_85, sharp_85) = resolve_hsaa_post_sampling(Some([1360, 1523]), [1600, 1792], 0);
        assert_eq!((mode_20, mode_50, mode_85), (5, 5, 5));
        assert!(
            (0.15..=0.30).contains(&sharp_20)
                && (0.15..=0.30).contains(&sharp_50)
                && (0.15..=0.30).contains(&sharp_85),
            "unexpected auto sharpness: 20%={sharp_20}, 50%={sharp_50}, 85%={sharp_85}"
        );
        assert!(sharp_20 > sharp_50 && sharp_50 > sharp_85);
        assert_eq!(
            resolve_hsaa_post_sampling(Some([320, 358]), [1600, 1792], 45),
            (5, 0.90)
        );
        assert_eq!(
            resolve_hsaa_post_sampling(Some([1600, 1792]), [1600, 1792], 0),
            (0, 0.0)
        );
        assert_eq!(
            resolve_hsaa_post_sampling(Some([1601, 1791]), [1600, 1792], 0),
            (0, 0.0)
        );
        assert_eq!(
            resolve_hsaa_post_sampling(Some([1600, 1792]), [1600, 1792], 35),
            (5, 0.70)
        );
        assert_eq!(resolve_hsaa_post_sampling(None, [1600, 1792], 0), (0, 0.0));
    }
}
