#![doc = include_str!("../README.md")]

pub mod alarm;
pub mod config;
pub mod fps;
pub mod session;

/// One second in nanoseconds.
pub const SECOND_NS: u64 = 1_000_000_000;

pub use alarm::{
    Alarm, AlarmScheduler, AlarmTrigger, RingProfile, TimeOfDay, WallClock, Weekdays,
    DEFAULT_SNOOZE_NS, MIN_SNOOZE_NS,
};
pub use config::{
    SleepConfig, SleepError, SleepTargets, BRIGHTNESS_RANGE_PERCENT, MAX_ALARMS, MAX_RAMP_NS,
    PIPELINE_FLOOR_PERCENT, RESOLUTION_RANGE_PERCENT,
};
pub use fps::{FpsCap, FrameLimiter, FrameSource, MAX_FPS_CAP, MIN_FPS_CAP};
pub use session::{
    RingState, SleepEvent, SleepPhase, SleepSession, SleepUpdate, APPLY_AT_FADE_PROGRESS,
    EXIT_RAMP_NS, RESLEEP_RAMP_NS,
};
