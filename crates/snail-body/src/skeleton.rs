//! Body proportions derived from the user's height.
//!
//! Ratios are fractions of total standing height, from the classic
//! anthropometric tables (Drillis & Contini, as tabulated by Winter,
//! *Biomechanics and Motor Control of Human Movement*), rounded and adjusted so
//! the joint heights chain consistently. They only need to be plausible: VRChat
//! maps trackers to the avatar at calibration by proximity and keeps the offset.

use crate::math::Vec3;

/// Eye height / total height.
pub const EYE_HEIGHT_RATIO: f32 = 0.936;
/// Upper neck pivot (atlas, C1) relative to the eyes, in head space
/// (down and back), as fractions of height.
const C1_DOWN_RATIO: f32 = 0.046;
const C1_BACK_RATIO: f32 = 0.040;
/// Base of the neck (C7) height.
const NECK_BASE_RATIO: f32 = 0.830;
/// Hip joint centre height.
const HIP_RATIO: f32 = 0.520;
/// Chest tracker (mid sternum) height.
const CHEST_RATIO: f32 = 0.720;
const KNEE_RATIO: f32 = 0.285;
const ANKLE_RATIO: f32 = 0.039;
const HIP_HALF_WIDTH_RATIO: f32 = 0.050;
const SHOULDER_HEIGHT_RATIO: f32 = 0.818;
const SHOULDER_HALF_WIDTH_RATIO: f32 = 0.110;
const UPPER_ARM_RATIO: f32 = 0.186;
const FOREARM_RATIO: f32 = 0.146;
const FOOT_LENGTH_RATIO: f32 = 0.152;

/// Segments the user set by hand (metres), on top of the ones derived from
/// the height. The head (eye height) and the floor pin the vertical chain,
/// so the spine is never set: it takes what the neck and legs leave.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ProportionOverrides {
    pub neck: Option<f32>,
    /// Chest tracker height above the hip joints, along the spine.
    pub chest_from_hips: Option<f32>,
    /// Hip joint to hip joint.
    pub hips_width: Option<f32>,
    pub thigh: Option<f32>,
    pub shin: Option<f32>,
    pub ankle_height: Option<f32>,
    pub foot_length: Option<f32>,
    /// Shoulder joint to shoulder joint.
    pub shoulders_width: Option<f32>,
    pub shoulder_drop: Option<f32>,
    pub upper_arm: Option<f32>,
    pub forearm: Option<f32>,
}

/// Accepted range of each override, metres.
pub mod override_ranges {
    pub const NECK: (f32, f32) = (0.03, 0.25);
    pub const CHEST_FROM_HIPS: (f32, f32) = (0.05, 0.80);
    pub const HIPS_WIDTH: (f32, f32) = (0.10, 0.50);
    pub const THIGH: (f32, f32) = (0.25, 0.70);
    pub const SHIN: (f32, f32) = (0.25, 0.70);
    pub const ANKLE_HEIGHT: (f32, f32) = (0.03, 0.15);
    pub const FOOT_LENGTH: (f32, f32) = (0.15, 0.35);
    pub const SHOULDERS_WIDTH: (f32, f32) = (0.20, 0.60);
    pub const SHOULDER_DROP: (f32, f32) = (0.0, 0.15);
    pub const UPPER_ARM: (f32, f32) = (0.18, 0.45);
    pub const FOREARM: (f32, f32) = (0.15, 0.40);
    /// What the spine may end up with.
    pub const SPINE: (f32, f32) = (0.25, 0.90);
}

impl ProportionOverrides {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    /// Every set value is finite and in its [`override_ranges`] range.
    pub fn in_range(&self) -> bool {
        use override_ranges as r;
        let ok = |v: Option<f32>, (lo, hi): (f32, f32)| {
            v.is_none_or(|v| v.is_finite() && (lo..=hi).contains(&v))
        };
        ok(self.neck, r::NECK)
            && ok(self.chest_from_hips, r::CHEST_FROM_HIPS)
            && ok(self.hips_width, r::HIPS_WIDTH)
            && ok(self.thigh, r::THIGH)
            && ok(self.shin, r::SHIN)
            && ok(self.ankle_height, r::ANKLE_HEIGHT)
            && ok(self.foot_length, r::FOOT_LENGTH)
            && ok(self.shoulders_width, r::SHOULDERS_WIDTH)
            && ok(self.shoulder_drop, r::SHOULDER_DROP)
            && ok(self.upper_arm, r::UPPER_ARM)
            && ok(self.forearm, r::FOREARM)
    }
}

/// Segment lengths and reference heights of one user, in metres.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyProportions {
    pub height: f32,
    /// Standing eye height above the floor.
    pub eye_height: f32,
    /// From the eye midpoint to the upper neck pivot, in head space.
    pub eye_to_c1: Vec3,
    /// Upper neck pivot (C1) to neck base (C7).
    pub neck_length: f32,
    /// Neck base (C7) to hip joint centre.
    pub spine_length: f32,
    /// Where the chest tracker sits on the spine, `0` = hips, `1` = neck base.
    pub chest_along_spine: f32,
    /// Standing hip joint centre height.
    pub hip_height: f32,
    /// Hip centre to each hip joint, sideways.
    pub hip_half_width: f32,
    /// Hip joint to knee.
    pub thigh: f32,
    /// Knee to ankle.
    pub shin: f32,
    pub ankle_height: f32,
    pub foot_length: f32,
    /// Neck base to each shoulder joint, sideways.
    pub shoulder_half_width: f32,
    /// Neck base to shoulder joints, downwards.
    pub shoulder_drop: f32,
    pub upper_arm: f32,
    pub forearm: f32,
}

/// From the ankle ahead to the ball of the foot and to the heel, over the
/// body height, and down to the sole there, over the ankle height.
const BALL_AHEAD: f32 = 0.076;
const HEEL_AHEAD: f32 = -0.026;
const SOLE_BELOW: f32 = 0.9;

impl BodyProportions {
    /// Proportions for a standing height in metres (clamped to a sane range so a
    /// bad input can never produce degenerate segments).
    pub fn from_height(height: f32) -> Self {
        let h = if height.is_finite() {
            height.clamp(0.9, 2.5)
        } else {
            1.70
        };
        let eye_height = EYE_HEIGHT_RATIO * h;
        let c1_height = eye_height - C1_DOWN_RATIO * h;
        let neck_base = NECK_BASE_RATIO * h;
        let hip_height = HIP_RATIO * h;
        let spine_length = neck_base - hip_height;
        Self {
            height: h,
            eye_height,
            eye_to_c1: Vec3::new(0.0, -C1_DOWN_RATIO * h, C1_BACK_RATIO * h),
            neck_length: c1_height - neck_base,
            spine_length,
            chest_along_spine: (CHEST_RATIO * h - hip_height) / spine_length,
            hip_height,
            hip_half_width: HIP_HALF_WIDTH_RATIO * h,
            thigh: (HIP_RATIO - KNEE_RATIO) * h,
            shin: (KNEE_RATIO - ANKLE_RATIO) * h,
            ankle_height: ANKLE_RATIO * h,
            foot_length: FOOT_LENGTH_RATIO * h,
            shoulder_half_width: SHOULDER_HALF_WIDTH_RATIO * h,
            shoulder_drop: (NECK_BASE_RATIO - SHOULDER_HEIGHT_RATIO) * h,
            upper_arm: UPPER_ARM_RATIO * h,
            forearm: FOREARM_RATIO * h,
        }
    }

    /// These proportions with `overrides` applied, keeping the eye height:
    /// the legs set the hip height and the spine fills the rest. `None` when
    /// an override is out of range or the spine would end up implausible.
    pub fn with_overrides(&self, overrides: &ProportionOverrides) -> Option<Self> {
        if !overrides.in_range() {
            return None;
        }
        let mut p = *self;
        let neck_base = p.hip_height + p.spine_length;
        let chest_from_hips = p.chest_along_spine * p.spine_length;
        if let Some(v) = overrides.neck {
            p.neck_length = v;
        }
        if let Some(v) = overrides.thigh {
            p.thigh = v;
        }
        if let Some(v) = overrides.shin {
            p.shin = v;
        }
        if let Some(v) = overrides.ankle_height {
            p.ankle_height = v;
        }
        // The neck hangs from the head; the legs stand on the floor.
        let neck_base = neck_base + (self.neck_length - p.neck_length);
        p.hip_height = p.ankle_height + p.thigh + p.shin;
        p.spine_length = neck_base - p.hip_height;
        if !(override_ranges::SPINE.0..=override_ranges::SPINE.1).contains(&p.spine_length) {
            return None;
        }
        let chest = overrides.chest_from_hips.unwrap_or(chest_from_hips);
        p.chest_along_spine = (chest / p.spine_length).clamp(0.1, 0.95);
        if let Some(v) = overrides.hips_width {
            p.hip_half_width = v * 0.5;
        }
        if let Some(v) = overrides.foot_length {
            p.foot_length = v;
        }
        if let Some(v) = overrides.shoulders_width {
            p.shoulder_half_width = v * 0.5;
        }
        if let Some(v) = overrides.shoulder_drop {
            p.shoulder_drop = v;
        }
        if let Some(v) = overrides.upper_arm {
            p.upper_arm = v;
        }
        if let Some(v) = overrides.forearm {
            p.forearm = v;
        }
        Some(p)
    }

    /// [`Self::from_height`] with `overrides`, or without them if they do
    /// not fit this height.
    pub fn for_user(height: f32, overrides: &ProportionOverrides) -> Self {
        let base = Self::from_height(height);
        base.with_overrides(overrides).unwrap_or(base)
    }

    /// Height whose standing eye height is `eye_height`.
    pub fn height_from_eye_height(eye_height: f32) -> f32 {
        eye_height / EYE_HEIGHT_RATIO
    }

    /// Ball of the foot and heel, where the foot touches the floor, from the
    /// ankle in the space of the foot.
    pub fn sole(&self) -> [Vec3; 2] {
        [BALL_AHEAD, HEEL_AHEAD]
            .map(|ahead| Vec3::new(0.0, -SOLE_BELOW * self.ankle_height, -ahead * self.height))
    }

    /// Hip joint to ankle with the knee straight.
    pub fn leg_length(&self) -> f32 {
        self.thigh + self.shin
    }

    pub fn arm_length(&self) -> f32 {
        self.upper_arm + self.forearm
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn standing_chain_adds_up_to_eye_height() {
        for h in [1.4_f32, 1.62, 1.75, 1.95] {
            let p = BodyProportions::from_height(h);
            let chain =
                p.ankle_height + p.leg_length() + p.spine_length + p.neck_length - p.eye_to_c1.y;
            assert!(
                (chain - p.eye_height).abs() < 1e-4,
                "h={h}: {chain} vs {}",
                p.eye_height
            );
            assert!((p.hip_height - (p.ankle_height + p.leg_length())).abs() < 1e-4);
            assert!(p.chest_along_spine > 0.3 && p.chest_along_spine < 0.9);
        }
    }

    #[test]
    fn segments_are_plausible_for_average_adult() {
        let p = BodyProportions::from_height(1.75);
        assert!((0.38..0.46).contains(&p.thigh));
        assert!((0.38..0.46).contains(&p.shin));
        assert!((0.45..0.60).contains(&p.spine_length));
        assert!((0.05..0.15).contains(&p.neck_length));
        assert!((1.60..1.68).contains(&p.eye_height));
    }

    #[test]
    fn height_round_trips_through_eye_height() {
        let p = BodyProportions::from_height(1.81);
        let h = BodyProportions::height_from_eye_height(p.eye_height);
        assert!((h - 1.81).abs() < 1e-5);
    }

    #[test]
    fn bad_heights_are_clamped() {
        assert_eq!(BodyProportions::from_height(f32::NAN).height, 1.70);
        assert_eq!(BodyProportions::from_height(0.1).height, 0.9);
        assert_eq!(BodyProportions::from_height(9.0).height, 2.5);
    }

    #[test]
    fn overrides_keep_the_eye_height_and_feed_the_spine() {
        let base = BodyProportions::from_height(1.75);
        assert_eq!(
            base.with_overrides(&ProportionOverrides::default()),
            Some(base)
        );
        let longer_legs = ProportionOverrides {
            thigh: Some(base.thigh + 0.04),
            shin: Some(base.shin + 0.02),
            upper_arm: Some(0.30),
            hips_width: Some(0.20),
            ..ProportionOverrides::default()
        };
        let p = base.with_overrides(&longer_legs).unwrap();
        assert_eq!(p.eye_height, base.eye_height);
        assert!((p.hip_height - (base.hip_height + 0.06)).abs() < 1e-5);
        assert!((p.spine_length - (base.spine_length - 0.06)).abs() < 1e-5);
        assert!(
            (p.hip_height + p.spine_length - (base.hip_height + base.spine_length)).abs() < 1e-5
        );
        assert!((p.hip_half_width - 0.10).abs() < 1e-6);
        assert_eq!(p.upper_arm, 0.30);
        // The chest tracker stays at the same height above the hips.
        let chest = |p: &BodyProportions| p.chest_along_spine * p.spine_length;
        assert!((chest(&p) - chest(&base)).abs() < 1e-5);

        // A longer neck lowers the neck base: the spine shrinks.
        let neck = base
            .with_overrides(&ProportionOverrides {
                neck: Some(base.neck_length + 0.03),
                ..ProportionOverrides::default()
            })
            .unwrap();
        assert!((neck.spine_length - (base.spine_length - 0.03)).abs() < 1e-5);

        // Legs that leave no spine, or values out of range, are refused.
        let absurd = ProportionOverrides {
            thigh: Some(0.70),
            shin: Some(0.70),
            ..ProportionOverrides::default()
        };
        assert_eq!(base.with_overrides(&absurd), None);
        assert_eq!(BodyProportions::for_user(1.75, &absurd), base);
        let bad = ProportionOverrides {
            forearm: Some(f32::NAN),
            ..ProportionOverrides::default()
        };
        assert!(!bad.in_range());
        assert_eq!(base.with_overrides(&bad), None);
    }
}
