//! Session policy and telemetry for estimated trackers. Kept out of BodyConfig
//! so that the same recording can be played with either solver.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GaitMode {
    #[default]
    Original,
    Dynamic,
    DynamicInPlace,
    /// Recurrent contact and ankle prediction with constrained foot placement.
    Hybrid,
}

impl GaitMode {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Original => "original",
            Self::Dynamic => "dynamic",
            Self::DynamicInPlace => "dynamic-in-place",
            Self::Hybrid => "hybrid",
        }
    }
}

impl core::str::FromStr for GaitMode {
    type Err = &'static str;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "original" => Ok(Self::Original),
            "dynamic" => Ok(Self::Dynamic),
            "dynamic-in-place" => Ok(Self::DynamicInPlace),
            "hybrid" => Ok(Self::Hybrid),
            _ => Err("expected original, dynamic, dynamic-in-place or hybrid"),
        }
    }
}

/// Optional tracking quality for the current sample. Only Hybrid consumes
/// these hints. A recording without them can still use `BodyEstimator::update`.
#[derive(Clone, Copy, Debug, Default)]
pub struct MotionHints {
    /// Tracked head linear velocity in world metres per second.
    pub head_velocity: Option<crate::Vec3>,
    /// Left and right poses are currently tracked rather than inferred.
    pub tracked_hands: [bool; 2],
}

/// Reason for the current swing, including its landing frame.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(u8)]
pub enum GaitReason {
    #[default]
    Idle,
    Walk,
    Lateral,
    Turn,
    Recovery,
    Settle,
    InPlace,
    Reset,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct GaitDiagnostics {
    pub reason: GaitReason,
    /// Observed contacts per second. Zero if no rhythm is known.
    pub cadence_hz: f32,
    pub rhythm_confidence: f32,
    pub side_confidence: f32,
    /// No feasible landing found or measured reach beyond tolerance.
    pub infeasible: bool,
    /// Hip to ankle distance divided by calibrated leg length, left then right.
    pub reach: [f32; 2],
    /// Horizontal distance between support centre and ankle midpoint, metres.
    pub lag: f32,
    /// Filtered horizontal speed, metres per second.
    pub speed: f32,
    /// Estimated share of weight on the right leg, from 0 to 1.
    pub weight_right: f32,
}
