//! Sleep-mode configuration and the targets it produces.

use std::fmt;
use std::ops::RangeInclusive;

use crate::alarm::{Alarm, RingProfile};
use crate::fps::FpsCap;
use crate::SECOND_NS;

/// Sleep brightness, percent of the normal VR brightness slider (the same unit as
/// the Quest `brightness=` setting, but allowed to go far below its 20 % floor).
pub const BRIGHTNESS_RANGE_PERCENT: RangeInclusive<u8> = 1..=100;
/// Target render resolution of sleep mode, percent of the native stream size.
pub const RESOLUTION_RANGE_PERCENT: RangeInclusive<u16> = 20..=50;
/// Lowest render scale the pipeline can do (`snail_timing::MIN_RENDER_SCALE_MILLE`):
/// all of [`RESOLUTION_RANGE_PERCENT`] since the manual scale reaches 20 %.
/// [`SleepTargets::reachable_resolution_percent`] clamps to it (a test fails when
/// the two diverge).
pub const PIPELINE_FLOOR_PERCENT: u16 = 20;
/// Most alarms in one configuration.
pub const MAX_ALARMS: usize = 8;
/// Longest dimming or wake ramp.
pub const MAX_RAMP_NS: u64 = 30 * 60 * SECOND_NS;

/// Values the host applies. Brightness and resolution are percentages; the FPS
/// cap applies to VR games only (never to the monitor).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SleepTargets {
    /// VR brightness (world, monitor and keyboard), percent.
    pub brightness_percent: u8,
    /// Frame cap for VR games; `None` = uncapped.
    pub fps_cap: Option<FpsCap>,
    /// Render resolution, percent of native (may exceed 100 when the user
    /// supersamples).
    pub resolution_percent: u16,
}

impl SleepTargets {
    /// The resolution the pipeline can actually render: the requested percent, but
    /// never below `floor_percent` (use [`PIPELINE_FLOOR_PERCENT`]).
    pub const fn reachable_resolution_percent(&self, floor_percent: u16) -> u16 {
        if self.resolution_percent < floor_percent {
            floor_percent
        } else {
            self.resolution_percent
        }
    }
}

/// User-facing sleep-mode settings.
#[derive(Clone, Debug, PartialEq)]
pub struct SleepConfig {
    /// Brightness once asleep, percent.
    pub brightness_percent: u8,
    /// FPS cap for VR games while asleep; `None` leaves them uncapped.
    pub fps_cap: Option<FpsCap>,
    /// Target resolution while asleep, percent ([`RESOLUTION_RANGE_PERCENT`]).
    pub resolution_percent: u16,
    /// Time to dim from the normal brightness to the sleep brightness.
    pub fade_in_ns: u64,
    /// Time to brighten back when an alarm rings.
    pub wake_ramp_ns: u64,
    /// How a ringing alarm sounds.
    pub ring: RingProfile,
    /// Wake-up alarms, at most [`MAX_ALARMS`].
    pub alarms: Vec<Alarm>,
}

impl Default for SleepConfig {
    fn default() -> Self {
        Self {
            brightness_percent: 10,
            fps_cap: FpsCap::new(30),
            resolution_percent: 30,
            fade_in_ns: 60 * SECOND_NS,
            wake_ramp_ns: 30 * SECOND_NS,
            ring: RingProfile::default(),
            alarms: Vec::new(),
        }
    }
}

impl SleepConfig {
    /// Checks every value; the session refuses an invalid configuration.
    pub fn validate(&self) -> Result<(), SleepError> {
        if !BRIGHTNESS_RANGE_PERCENT.contains(&self.brightness_percent) {
            return Err(SleepError::Brightness(self.brightness_percent));
        }
        if !RESOLUTION_RANGE_PERCENT.contains(&self.resolution_percent) {
            return Err(SleepError::Resolution(self.resolution_percent));
        }
        if self.fade_in_ns > MAX_RAMP_NS || self.wake_ramp_ns > MAX_RAMP_NS {
            return Err(SleepError::RampTooLong);
        }
        if self.ring.start_volume_percent > 100 {
            return Err(SleepError::RingVolume(self.ring.start_volume_percent));
        }
        if self.alarms.len() > MAX_ALARMS {
            return Err(SleepError::TooManyAlarms(self.alarms.len()));
        }
        for (i, alarm) in self.alarms.iter().enumerate() {
            if self.alarms[..i].iter().any(|other| other.id == alarm.id) {
                return Err(SleepError::DuplicateAlarmId(alarm.id));
            }
            if let Some(reason) = alarm.problem() {
                return Err(SleepError::InvalidAlarm {
                    id: alarm.id,
                    reason,
                });
            }
        }
        Ok(())
    }

    /// The sleeping targets for a user whose normal targets are `awake`. Sleep mode
    /// only ever lowers things: it never brightens a dim headset, raises a lower
    /// FPS cap or upsamples a smaller render.
    pub(crate) fn sleeping_targets(&self, awake: SleepTargets) -> SleepTargets {
        SleepTargets {
            brightness_percent: self.brightness_percent.min(awake.brightness_percent),
            fps_cap: match (self.fps_cap, awake.fps_cap) {
                (Some(sleep), Some(awake)) => Some(sleep.min(awake)),
                (sleep, None) => sleep,
                (None, awake) => awake,
            },
            resolution_percent: self.resolution_percent.min(awake.resolution_percent),
        }
    }
}

/// Why a configuration or an operation was refused.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SleepError {
    /// Sleep brightness outside [`BRIGHTNESS_RANGE_PERCENT`].
    Brightness(u8),
    /// Sleep resolution outside [`RESOLUTION_RANGE_PERCENT`].
    Resolution(u16),
    /// A ramp longer than [`MAX_RAMP_NS`].
    RampTooLong,
    /// Ring start volume above 100 %.
    RingVolume(u8),
    /// More than [`MAX_ALARMS`] alarms.
    TooManyAlarms(usize),
    /// Two alarms with the same id.
    DuplicateAlarmId(u8),
    /// An alarm that cannot work.
    InvalidAlarm {
        /// The alarm.
        id: u8,
        /// What is wrong with it.
        reason: &'static str,
    },
}

impl fmt::Display for SleepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Brightness(v) => write!(f, "sleep brightness {v} % is outside 1..=100"),
            Self::Resolution(v) => write!(f, "sleep resolution {v} % is outside 20..=50"),
            Self::RampTooLong => write!(f, "a ramp is longer than 30 minutes"),
            Self::RingVolume(v) => write!(f, "ring start volume {v} % is above 100"),
            Self::TooManyAlarms(n) => write!(f, "{n} alarms, at most {MAX_ALARMS}"),
            Self::DuplicateAlarmId(id) => write!(f, "alarm id {id} is used twice"),
            Self::InvalidAlarm { id, reason } => write!(f, "alarm {id}: {reason}"),
        }
    }
}

impl std::error::Error for SleepError {}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::alarm::{TimeOfDay, Weekdays};

    fn awake() -> SleepTargets {
        SleepTargets {
            brightness_percent: 100,
            fps_cap: None,
            resolution_percent: 100,
        }
    }

    #[test]
    fn default_config_is_valid() {
        assert_eq!(SleepConfig::default().validate(), Ok(()));
    }

    #[test]
    fn ranges_are_enforced() {
        let mut c = SleepConfig {
            brightness_percent: 0,
            ..SleepConfig::default()
        };
        assert_eq!(c.validate(), Err(SleepError::Brightness(0)));
        c.brightness_percent = 101;
        assert_eq!(c.validate(), Err(SleepError::Brightness(101)));
        c.brightness_percent = 1;
        assert_eq!(c.validate(), Ok(()));

        for ok in [20, 35, 50] {
            c.resolution_percent = ok;
            assert_eq!(c.validate(), Ok(()));
        }
        for bad in [19, 51, 100] {
            c.resolution_percent = bad;
            assert_eq!(c.validate(), Err(SleepError::Resolution(bad)));
        }
        c.resolution_percent = 30;
        c.fade_in_ns = MAX_RAMP_NS + 1;
        assert_eq!(c.validate(), Err(SleepError::RampTooLong));
    }

    #[test]
    fn alarm_list_is_checked() {
        let t = TimeOfDay::new(7, 0).unwrap();
        let mut c = SleepConfig {
            alarms: vec![
                Alarm::at(1, t, Weekdays::EVERY_DAY),
                Alarm::at(1, t, Weekdays::WORKDAYS),
            ],
            ..SleepConfig::default()
        };
        assert_eq!(c.validate(), Err(SleepError::DuplicateAlarmId(1)));

        c.alarms = (0..=MAX_ALARMS as u8)
            .map(|id| Alarm::at(id, t, Weekdays::EVERY_DAY))
            .collect();
        assert_eq!(c.validate(), Err(SleepError::TooManyAlarms(MAX_ALARMS + 1)));

        c.alarms = vec![Alarm::at(3, t, Weekdays::NONE)];
        assert!(matches!(
            c.validate(),
            Err(SleepError::InvalidAlarm { id: 3, .. })
        ));
    }

    #[test]
    fn sleeping_targets_only_lower() {
        let c = SleepConfig::default();
        let t = c.sleeping_targets(awake());
        assert_eq!(t.brightness_percent, 10);
        assert_eq!(t.fps_cap, FpsCap::new(30));
        assert_eq!(t.resolution_percent, 30);

        // Already dimmer / slower / smaller than the sleep values: kept.
        let dim = SleepTargets {
            brightness_percent: 5,
            fps_cap: FpsCap::new(20),
            resolution_percent: 25,
        };
        assert_eq!(c.sleeping_targets(dim), dim);

        // No sleep cap: the user's own cap stays.
        let no_cap = SleepConfig {
            fps_cap: None,
            ..SleepConfig::default()
        };
        let capped = SleepTargets {
            fps_cap: FpsCap::new(72),
            ..awake()
        };
        assert_eq!(no_cap.sleeping_targets(capped).fps_cap, FpsCap::new(72));
    }

    #[test]
    fn resolution_is_clamped_to_the_pipeline_floor() {
        let t = SleepTargets {
            resolution_percent: 20,
            ..awake()
        };
        assert_eq!(t.reachable_resolution_percent(PIPELINE_FLOOR_PERCENT), 20);
        assert_eq!(t.reachable_resolution_percent(50), 50);
        let big = SleepTargets {
            resolution_percent: 120,
            ..awake()
        };
        assert_eq!(
            big.reachable_resolution_percent(PIPELINE_FLOOR_PERCENT),
            120
        );
    }

    #[test]
    fn pipeline_floor_matches_auto_drs_floor() {
        // If this fails, the pipeline floor moved: update PIPELINE_FLOOR_PERCENT
        // (and the sleep-mode plan) so sleep mode starts using the new, lower range.
        assert_eq!(
            PIPELINE_FLOOR_PERCENT,
            snail_timing::MIN_RENDER_SCALE_MILLE / 10
        );
    }
}
