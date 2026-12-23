//! Foveated encoding: a separable non-linear warp that spends more of the
//! encoded frame on the optical centre of each eye (plan NQ-4).
//!
//! `warp` maps a point of the linear eye image to the encoded frame and
//! `unwarp` maps it back. Each axis is split at the optical centre `c`; on each
//! side, with `u` the distance from the centre as a fraction of that side and
//! `r` the edge ratio:
//!
//! - warp: `v = u * (k - (k - 1) * u)`, `k = 2 - r`
//! - unwarp: `u = 2 v / (k + sqrt(k² - 4 (k - 1) v))`
//!
//! So the encoded density is `k` times the linear one at the centre and `r`
//! times at both edges, the centre and the edges of the image stay in place,
//! the two sides meet with the same slope, and `r = 1` is the identity.
//!
//! The GLSL copy of `unwarp` lives in
//! `crates/snail-gpu/assets/dynamic_sbs_nv12.comp`.

use crate::HeadsetOptics;

/// Wire identifier of the curve above.
pub const FOVEATION_CURVE_V1: u8 = 1;

/// Range accepted for an optical centre, in eye UV.
pub const FOVEATION_CENTER_RANGE: core::ops::RangeInclusive<f32> = 0.2..=0.8;

/// Range accepted for an edge ratio.
pub const FOVEATION_RATIO_RANGE: core::ops::RangeInclusive<f32> = 0.25..=1.0;

/// Product preset. `Off` is the identity.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FoveationPreset {
    /// No warp.
    #[default]
    Off,
    /// Pancake lenses with a wide clear area (Quest 3).
    Subtle,
    /// General compromise.
    Balanced,
    /// Fresnel lenses (Quest 3S, Quest 2).
    Aggressive,
}

impl FoveationPreset {
    /// All presets, in setting-index order.
    pub const ALL: [Self; 4] = [Self::Off, Self::Subtle, Self::Balanced, Self::Aggressive];

    /// Encoded density at the edges relative to the linear image.
    pub const fn edge_ratio(self) -> f32 {
        match self {
            Self::Off => 1.0,
            Self::Subtle => 0.70,
            Self::Balanced => 0.55,
            Self::Aggressive => 0.42,
        }
    }

    /// Name used by the server settings.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Subtle => "subtle",
            Self::Balanced => "balanced",
            Self::Aggressive => "aggressive",
        }
    }

    /// Position in [`Self::ALL`].
    pub const fn index(self) -> u8 {
        self as u8
    }

    /// Inverse of [`Self::index`].
    pub fn from_index(index: u8) -> Option<Self> {
        Self::ALL.get(usize::from(index)).copied()
    }
}

/// Curve parameters of one stream. Both eyes share the ratios; each has its
/// own centre.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FoveationParams {
    /// Left-eye optical centre in eye UV `[x, y]`.
    pub center_left: [f32; 2],
    /// Right-eye optical centre in eye UV `[x, y]`.
    pub center_right: [f32; 2],
    /// Edge ratio per axis `[x, y]`.
    pub edge_ratio: [f32; 2],
}

// The fields are finite in every value built through `from_optics` or accepted
// by `is_valid`, so equality is reflexive for them.
impl Eq for FoveationParams {}

impl FoveationParams {
    /// Parameters of `preset` for these optics; `None` for `Off`.
    pub fn from_optics(preset: FoveationPreset, optics: &HeadsetOptics) -> Option<Self> {
        if preset == FoveationPreset::Off {
            return None;
        }
        let ratio = preset.edge_ratio();
        Some(Self {
            center_left: optical_center(optics.left_fov_tan()),
            center_right: optical_center(optics.right_fov_tan()),
            edge_ratio: [ratio, ratio],
        })
    }

    /// True when every value is finite and within the accepted ranges.
    pub fn is_valid(&self) -> bool {
        self.center_left
            .iter()
            .chain(&self.center_right)
            .all(|c| FOVEATION_CENTER_RANGE.contains(c))
            && self
                .edge_ratio
                .iter()
                .all(|r| FOVEATION_RATIO_RANGE.contains(r))
    }

    /// Centre of one eye.
    pub const fn center(&self, right_eye: bool) -> [f32; 2] {
        if right_eye {
            self.center_right
        } else {
            self.center_left
        }
    }

    /// Linear eye UV to encoded eye UV.
    pub fn warp(&self, right_eye: bool, uv: [f32; 2]) -> [f32; 2] {
        let c = self.center(right_eye);
        [
            warp_axis(uv[0], c[0], self.edge_ratio[0]),
            warp_axis(uv[1], c[1], self.edge_ratio[1]),
        ]
    }

    /// Encoded eye UV to linear eye UV.
    pub fn unwarp(&self, right_eye: bool, uv: [f32; 2]) -> [f32; 2] {
        let c = self.center(right_eye);
        [
            unwarp_axis(uv[0], c[0], self.edge_ratio[0]),
            unwarp_axis(uv[1], c[1], self.edge_ratio[1]),
        ]
    }
}

/// Encoded eye of the small canvas (plan VQ-3): four fifths of the linear eye
/// each way, 64 % of its pixels. The centre of a foveated picture still holds
/// `0.8 * (2 - ratio)` times the pixels of the linear one: 1.16 with
/// [`FoveationPreset::Balanced`]. Multiples of 16, which every codec takes
/// without padding.
pub fn small_canvas(eye: (u32, u32)) -> (u32, u32) {
    let shrink = |size: u32| {
        let blocks = (u64::from(size) + 10) / 20;
        u32::try_from(blocks.max(1) * 16).map_or(size, |small| small.min(size))
    };
    (shrink(eye.0), shrink(eye.1))
}

/// Where the eye looks straight ahead, in eye UV (`y` down), from
/// `[tan(left), tan(right), tan(up), tan(down)]`.
fn optical_center([left, right, up, down]: [f32; 4]) -> [f32; 2] {
    let clamp = |c: f32| {
        if c.is_finite() {
            c.clamp(
                *FOVEATION_CENTER_RANGE.start(),
                *FOVEATION_CENTER_RANGE.end(),
            )
        } else {
            0.5
        }
    };
    [clamp(-left / (right - left)), clamp(up / (up - down))]
}

/// One axis of the warp: linear to encoded.
pub fn warp_axis(p: f32, center: f32, ratio: f32) -> f32 {
    if ratio >= 1.0 {
        return p;
    }
    let side = side_of(p, center);
    let u = (p - center) / side;
    let k = 2.0 - ratio;
    center + side * (u * (k - (k - 1.0) * u))
}

/// One axis of the inverse warp: encoded to linear.
pub fn unwarp_axis(e: f32, center: f32, ratio: f32) -> f32 {
    if ratio >= 1.0 {
        return e;
    }
    let side = side_of(e, center);
    let v = (e - center) / side;
    let k = 2.0 - ratio;
    let root = (k * k - 4.0 * (k - 1.0) * v).max(0.0).sqrt();
    center + side * (2.0 * v / (k + root))
}

/// Signed length of the side of the centre that `p` is on.
fn side_of(p: f32, center: f32) -> f32 {
    if p < center {
        -center
    } else {
        1.0 - center
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CENTERS: [f32; 4] = [0.2, 0.465, 0.535, 0.8];
    const STEPS: u32 = 4_000;

    fn points() -> impl Iterator<Item = f32> {
        (0..=STEPS).map(|i| i as f32 / STEPS as f32)
    }

    #[test]
    fn unwarp_inverts_warp_everywhere() {
        for preset in FoveationPreset::ALL {
            let r = preset.edge_ratio();
            for c in CENTERS {
                for p in points() {
                    let back = unwarp_axis(warp_axis(p, c, r), c, r);
                    assert!((back - p).abs() < 1e-5, "{preset:?} c={c} p={p}: {back}");
                    let forth = warp_axis(unwarp_axis(p, c, r), c, r);
                    assert!((forth - p).abs() < 1e-5, "{preset:?} c={c} e={p}: {forth}");
                }
            }
        }
    }

    #[test]
    fn warp_is_monotonic_and_keeps_edges_and_centre() {
        for preset in FoveationPreset::ALL {
            let r = preset.edge_ratio();
            for c in CENTERS {
                assert!(warp_axis(0.0, c, r).abs() < 1e-6);
                assert!((warp_axis(1.0, c, r) - 1.0).abs() < 1e-6);
                assert!((warp_axis(c, c, r) - c).abs() < 1e-6);
                let mut last = -1.0;
                for p in points() {
                    let e = warp_axis(p, c, r);
                    assert!(e > last, "{preset:?} c={c} p={p}");
                    last = e;
                }
            }
        }
    }

    #[test]
    fn slope_is_continuous_at_the_centre_and_equals_the_ratio_at_the_edges() {
        let h = 1.0 / 512.0;
        for preset in FoveationPreset::ALL {
            let r = preset.edge_ratio();
            for c in CENTERS {
                let slope = |a: f32, b: f32| (warp_axis(b, c, r) - warp_axis(a, c, r)) / (b - a);
                let (below, above) = (slope(c - h, c), slope(c, c + h));
                assert!((below - (2.0 - r)).abs() < 0.02, "{preset:?} {below}");
                assert!((above - (2.0 - r)).abs() < 0.02, "{preset:?} {above}");
                assert!((slope(0.0, h) - r).abs() < 0.02, "{preset:?}");
                assert!((slope(1.0 - h, 1.0) - r).abs() < 0.02, "{preset:?}");
            }
        }
    }

    #[test]
    fn off_is_exactly_the_identity() {
        for p in points() {
            assert_eq!(warp_axis(p, 0.535, 1.0), p);
            assert_eq!(unwarp_axis(p, 0.535, 1.0), p);
        }
        assert_eq!(
            FoveationParams::from_optics(FoveationPreset::Off, &HeadsetOptics::default()),
            None
        );
    }

    #[test]
    fn centres_follow_the_asymmetry_of_each_eye() {
        let params =
            FoveationParams::from_optics(FoveationPreset::Balanced, &HeadsetOptics::default())
                .unwrap();
        assert!(params.is_valid());
        // Quest 3S: more field to the temple, so each centre leans to the nose.
        assert!((params.center_left[0] - 0.535).abs() < 0.005, "{params:?}");
        assert!((params.center_right[0] - 0.465).abs() < 0.005, "{params:?}");
        assert!((params.center_left[1] - 0.482).abs() < 0.005, "{params:?}");
        assert_eq!(params.edge_ratio, [0.55, 0.55]);
    }

    #[test]
    fn the_small_canvas_has_fewer_pixels_and_a_denser_centre() {
        let eye = (1_600, 1_792);
        let small = small_canvas(eye);
        assert_eq!(small, (1_280, 1_440));
        let params =
            FoveationParams::from_optics(FoveationPreset::Balanced, &HeadsetOptics::default())
                .unwrap();
        // Encoded pixels per linear pixel at the optical centre.
        let (c, h) = (params.center_left[0], 1.0 / 1_024.0);
        let slope = (params.warp(false, [c + h, 0.5])[0] - c) / h;
        let density = slope * small.0 as f32 / eye.0 as f32;
        assert!((density - 1.16).abs() < 0.01, "{density}");
        for size in 1..5_000 {
            let (small, _) = small_canvas((size, size));
            assert!(small <= size, "{size}: {small}");
            assert!(small == size || small.is_multiple_of(16), "{size}: {small}");
        }
    }

    #[test]
    fn preset_indices_round_trip() {
        for preset in FoveationPreset::ALL {
            assert_eq!(FoveationPreset::from_index(preset.index()), Some(preset));
        }
        assert_eq!(FoveationPreset::from_index(4), None);
    }

    /// SSW measures motion on the encoded frames, one vector per block, and
    /// the headset moves grid points there before undoing the warp. A rigid
    /// shift of the linear picture must survive that, edge blocks included.
    #[test]
    fn a_rigid_shift_survives_block_vectors_on_the_warped_picture() {
        // 16-px blocks of a 1600-px eye; a shift of 32 linear pixels.
        let (block, shift) = (16.0 / 1600.0, 32.0 / 1600.0);
        for ratio in [0.70, 0.55, 0.42] {
            let center = 0.54;
            // The vector a perfect estimator reports for the block at `e`.
            let vector =
                |e: f32| warp_axis(unwarp_axis(e, center, ratio) + shift, center, ratio) - e;
            let mut worst = 0.0_f32;
            for i in 0..=1_000 {
                let e = i as f32 / 1_000.0;
                let low = (e / block).floor() * block;
                let t = (e - low) / block;
                let v = vector(low) * (1.0 - t) + vector(low + block) * t;
                let moved = unwarp_axis(e + v, center, ratio) - unwarp_axis(e, center, ratio);
                worst = worst.max((moved - shift).abs() * 1600.0);
            }
            assert!(worst < 0.1, "ratio {ratio}: {worst} px off");
        }
    }
}
