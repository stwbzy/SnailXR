//! Tracker roles, tracker sets and user-facing body settings.

use core::fmt;

/// Body part a virtual tracker stands for.
///
/// The numeric ids are stable wire values (Canal A v3, settings): append only,
/// never renumber.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u8)]
pub enum TrackerRole {
    Waist = 1,
    LeftFoot = 2,
    RightFoot = 3,
    LeftKnee = 4,
    RightKnee = 5,
    Chest = 6,
    LeftElbow = 7,
    RightElbow = 8,
}

impl TrackerRole {
    /// Every role, in id order.
    pub const ALL: [Self; 8] = [
        Self::Waist,
        Self::LeftFoot,
        Self::RightFoot,
        Self::LeftKnee,
        Self::RightKnee,
        Self::Chest,
        Self::LeftElbow,
        Self::RightElbow,
    ];

    pub const fn id(self) -> u8 {
        self as u8
    }

    pub fn from_id(id: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|r| r.id() == id)
    }

    /// Stable lowercase name (serials, logs, config files).
    pub const fn name(self) -> &'static str {
        match self {
            Self::Waist => "waist",
            Self::LeftFoot => "left_foot",
            Self::RightFoot => "right_foot",
            Self::LeftKnee => "left_knee",
            Self::RightKnee => "right_knee",
            Self::Chest => "chest",
            Self::LeftElbow => "left_elbow",
            Self::RightElbow => "right_elbow",
        }
    }
}

/// Which trackers are published.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TrackerSet {
    /// Waist + both feet.
    Three,
    /// Waist, feet, knees and chest. Default when FBT is switched on.
    #[default]
    Six,
    /// Six plus both elbows.
    Eight,
}

impl TrackerSet {
    pub const fn roles(self) -> &'static [TrackerRole] {
        use TrackerRole::*;
        match self {
            Self::Three => &[Waist, LeftFoot, RightFoot],
            Self::Six => &[Waist, LeftFoot, RightFoot, LeftKnee, RightKnee, Chest],
            Self::Eight => &[
                Waist, LeftFoot, RightFoot, LeftKnee, RightKnee, Chest, LeftElbow, RightElbow,
            ],
        }
    }

    pub const fn count(self) -> u8 {
        self.roles().len() as u8
    }

    /// Set for a tracker count (the `body_tracking` setting value).
    pub const fn from_count(count: u8) -> Option<Self> {
        match count {
            3 => Some(Self::Three),
            6 => Some(Self::Six),
            8 => Some(Self::Eight),
            _ => None,
        }
    }

    pub fn contains(self, role: TrackerRole) -> bool {
        self.roles().contains(&role)
    }
}

/// How the sitting posture is chosen.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SitMode {
    /// Detected from head motion.
    #[default]
    Auto,
    /// Always seated (seated play); lying is still detected.
    ForceSitting,
    /// Never seated: lowering the head always means crouching.
    ForceStanding,
}

/// User-facing body estimation settings.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyConfig {
    pub trackers: TrackerSet,
    /// Total body height in metres; `None` derives it at calibration from the
    /// eye height above the tracking floor.
    pub user_height_m: Option<f32>,
    /// `0` = raw (only the stability rules), `1` = heaviest smoothing.
    pub smoothing: f32,
    /// Multiplier on the natural step length.
    pub step_length_scale: f32,
    pub sit_mode: SitMode,
    /// The user stays on a bed or a seat that counts as the floor
    /// ([`Self::floor_y`]): a low head is sitting on it, never kneeling.
    pub seated: bool,
    /// Height of the floor in the tracking space, metres.
    pub floor_y: f32,
    /// Segments set by hand on top of the height (Tracking bubble).
    pub proportions: crate::skeleton::ProportionOverrides,
}

impl Default for BodyConfig {
    fn default() -> Self {
        Self {
            trackers: TrackerSet::Six,
            user_height_m: None,
            smoothing: 0.5,
            step_length_scale: 1.0,
            sit_mode: SitMode::Auto,
            seated: false,
            floor_y: 0.0,
            proportions: crate::skeleton::ProportionOverrides::default(),
        }
    }
}

/// Inclusive valid ranges (they match the `SETTINGS_V1` keys of the plan).
pub const USER_HEIGHT_RANGE_M: (f32, f32) = (1.20, 2.20);
pub const SMOOTHING_RANGE: (f32, f32) = (0.0, 1.0);
pub const STEP_LENGTH_RANGE: (f32, f32) = (0.5, 1.5);
/// Floor over the tracking floor, metres.
pub const FLOOR_RANGE_M: (f32, f32) = (-0.5, 1.5);

/// A rejected [`BodyConfig`] field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    UserHeight,
    Smoothing,
    StepLength,
    Floor,
    Proportions,
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (field, range) = match self {
            Self::UserHeight => ("user height", USER_HEIGHT_RANGE_M),
            Self::Smoothing => ("smoothing", SMOOTHING_RANGE),
            Self::StepLength => ("step length", STEP_LENGTH_RANGE),
            Self::Floor => ("floor", FLOOR_RANGE_M),
            Self::Proportions => return f.write_str("body proportion out of range"),
        };
        write!(f, "{field} out of range {}..={}", range.0, range.1)
    }
}

impl std::error::Error for ConfigError {}

fn in_range(v: f32, (lo, hi): (f32, f32)) -> bool {
    v.is_finite() && (lo..=hi).contains(&v)
}

impl BodyConfig {
    /// Checks every field; a config that passes never makes the estimator
    /// produce non-finite output.
    pub fn validate(&self) -> Result<(), ConfigError> {
        if let Some(h) = self.user_height_m {
            if !in_range(h, USER_HEIGHT_RANGE_M) {
                return Err(ConfigError::UserHeight);
            }
        }
        if !in_range(self.smoothing, SMOOTHING_RANGE) {
            return Err(ConfigError::Smoothing);
        }
        if !in_range(self.step_length_scale, STEP_LENGTH_RANGE) {
            return Err(ConfigError::StepLength);
        }
        if !in_range(self.floor_y, FLOOR_RANGE_M) {
            return Err(ConfigError::Floor);
        }
        if !self.proportions.in_range() {
            return Err(ConfigError::Proportions);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_ids_are_stable() {
        let ids: Vec<u8> = TrackerRole::ALL.iter().map(|r| r.id()).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7, 8]);
        for r in TrackerRole::ALL {
            assert_eq!(TrackerRole::from_id(r.id()), Some(r));
        }
        assert_eq!(TrackerRole::from_id(0), None);
        assert_eq!(TrackerRole::from_id(9), None);
    }

    #[test]
    fn sets_nest_and_default_is_six() {
        assert_eq!(TrackerSet::default(), TrackerSet::Six);
        assert_eq!(BodyConfig::default().trackers.count(), 6);
        for set in [TrackerSet::Three, TrackerSet::Six, TrackerSet::Eight] {
            assert_eq!(TrackerSet::from_count(set.count()), Some(set));
            assert!(set.contains(TrackerRole::Waist));
        }
        assert!(TrackerSet::Three
            .roles()
            .iter()
            .all(|r| TrackerSet::Six.contains(*r)));
        assert!(TrackerSet::Six
            .roles()
            .iter()
            .all(|r| TrackerSet::Eight.contains(*r)));
        assert_eq!(TrackerSet::from_count(0), None);
    }

    #[test]
    fn validation_rejects_out_of_range_and_nan() {
        assert!(BodyConfig::default().validate().is_ok());
        let bad = |f: fn(&mut BodyConfig)| {
            let mut c = BodyConfig::default();
            f(&mut c);
            c.validate()
        };
        assert_eq!(
            bad(|c| c.user_height_m = Some(0.5)),
            Err(ConfigError::UserHeight)
        );
        assert_eq!(
            bad(|c| c.user_height_m = Some(f32::NAN)),
            Err(ConfigError::UserHeight)
        );
        assert_eq!(bad(|c| c.smoothing = 1.5), Err(ConfigError::Smoothing));
        assert_eq!(
            bad(|c| c.step_length_scale = 0.1),
            Err(ConfigError::StepLength)
        );
        assert!(bad(|c| c.user_height_m = Some(1.75)).is_ok());
    }
}
