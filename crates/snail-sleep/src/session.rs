//! The sleep-mode state machine.
//!
//! ```text
//!            enter                 fade done            alarm due
//!   Awake ──────────▶ FadingIn ───────────────▶ Asleep ───────────▶ Ringing
//!     ▲                  ▲  │ alarm due (during the fade)               │
//!     │                  │  └──────────────────────────────▶ Ringing    │
//!     │     snooze / ignored (with snoozes left)                        │
//!     │                  └──────────────────────────────────────────────┤
//!     │  ramp done                      dismiss / ignored (no snoozes)  │
//!     └──────────── Waking ◀────────────────────────────────────────────┘
//!                      ▲ exit (from FadingIn, Asleep or Ringing)
//! ```
//!
//! The session owns no clock and applies nothing. The host calls
//! [`SleepSession::tick`] about once per second (more often while a ramp is
//! visible) and applies the returned [`SleepUpdate`].

use crate::alarm::{AlarmScheduler, WallClock};
use crate::config::{SleepConfig, SleepError, SleepTargets};
use crate::SECOND_NS;

/// Ramp back to the normal brightness when the user leaves sleep mode or
/// dismisses an alarm.
pub const EXIT_RAMP_NS: u64 = 3 * SECOND_NS;
/// Ramp back to the sleep brightness after a snooze.
pub const RESLEEP_RAMP_NS: u64 = 10 * SECOND_NS;
/// While dimming, the FPS cap and the resolution switch once the fade is this far
/// along (the screen is already dark, the change is not noticeable). They are
/// restored at once when an alarm rings.
pub const APPLY_AT_FADE_PROGRESS: f32 = 0.75;

/// Where the session is.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SleepPhase {
    /// Sleep mode is off; the targets are the user's normal values.
    Awake,
    /// Dimming towards the sleep values.
    FadingIn,
    /// Fully asleep: sleep brightness, FPS cap and resolution applied.
    Asleep,
    /// An alarm is ringing; brightness is rising, everything else is restored.
    Ringing,
    /// Brightness is returning to normal; sleep mode ends when it gets there.
    Waking,
}

/// Something the host may want to react to (log, notify, drive the alarm sound).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SleepEvent {
    /// The phase changed.
    PhaseChanged(SleepPhase),
    /// An alarm started ringing: start its sound.
    AlarmRinging {
        /// The alarm.
        alarm_id: u8,
    },
    /// The alarm was snoozed (by the user or because nobody answered).
    AlarmSnoozed {
        /// The alarm.
        alarm_id: u8,
        /// Monotonic time it rings again, nanoseconds.
        rings_again_at_ns: u64,
    },
    /// The user dismissed the alarm.
    AlarmDismissed {
        /// The alarm.
        alarm_id: u8,
    },
    /// Nobody answered the last allowed ring.
    AlarmMissed {
        /// The alarm.
        alarm_id: u8,
    },
}

/// State of the ringing alarm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RingState {
    /// The alarm that is ringing.
    pub alarm_id: u8,
    /// Sound volume now, percent.
    pub volume_percent: u8,
    /// Snoozes the user may still use on this alarm.
    pub snoozes_left: u8,
}

/// What the host applies after a [`SleepSession::tick`].
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SleepUpdate {
    /// Current phase.
    pub phase: SleepPhase,
    /// Brightness, FPS cap and resolution to apply now. Resolution is the value
    /// sleep mode asks for: clamp it with
    /// [`SleepTargets::reachable_resolution_percent`] until the pipeline can render
    /// that small.
    pub targets: SleepTargets,
    /// Auto-DRS must stay paused while this is set, or it would undo the resolution.
    pub pause_auto_drs: bool,
    /// The ringing alarm, if one is.
    pub ring: Option<RingState>,
    /// What happened since the previous update.
    pub events: Vec<SleepEvent>,
}

#[derive(Clone, Copy, Debug)]
struct Ramp {
    start_ns: u64,
    duration_ns: u64,
    from: f32,
    to: f32,
}

impl Ramp {
    fn progress(&self, now_ns: u64) -> f32 {
        if self.duration_ns == 0 {
            return 1.0;
        }
        let elapsed = now_ns.saturating_sub(self.start_ns);
        (elapsed as f64 / self.duration_ns as f64).min(1.0) as f32
    }

    /// Smoothstep-eased value: the dimming starts and ends gently.
    fn value(&self, now_ns: u64) -> f32 {
        let p = self.progress(now_ns);
        let eased = p * p * (3.0 - 2.0 * p);
        self.from + (self.to - self.from) * eased
    }

    fn done(&self, now_ns: u64) -> bool {
        now_ns.saturating_sub(self.start_ns) >= self.duration_ns
    }
}

#[derive(Clone, Copy, Debug)]
enum Stage {
    Awake,
    FadingIn(Ramp),
    Asleep,
    Ringing {
        alarm_id: u8,
        since_ns: u64,
        ramp: Ramp,
    },
    Waking(Ramp),
}

impl Stage {
    const fn phase(&self) -> SleepPhase {
        match self {
            Self::Awake => SleepPhase::Awake,
            Self::FadingIn(_) => SleepPhase::FadingIn,
            Self::Asleep => SleepPhase::Asleep,
            Self::Ringing { .. } => SleepPhase::Ringing,
            Self::Waking(_) => SleepPhase::Waking,
        }
    }
}

/// Sleep-mode controller. See the module documentation.
#[derive(Clone, Debug)]
pub struct SleepSession {
    config: SleepConfig,
    scheduler: AlarmScheduler,
    stage: Stage,
    awake: SleepTargets,
    sleeping: SleepTargets,
    pending: Vec<SleepEvent>,
}

impl SleepSession {
    /// Creates an idle session for a validated configuration.
    pub fn new(config: SleepConfig) -> Result<Self, SleepError> {
        config.validate()?;
        let scheduler = AlarmScheduler::new(&config.alarms);
        let awake = SleepTargets {
            brightness_percent: 100,
            fps_cap: None,
            resolution_percent: 100,
        };
        Ok(Self {
            sleeping: config.sleeping_targets(awake),
            config,
            scheduler,
            stage: Stage::Awake,
            awake,
            pending: Vec::new(),
        })
    }

    /// The configuration in use.
    pub fn config(&self) -> &SleepConfig {
        &self.config
    }

    /// Current phase.
    pub fn phase(&self) -> SleepPhase {
        self.stage.phase()
    }

    /// Starts sleep mode, remembering `awake` (the user's current brightness,
    /// FPS cap and resolution) so they can be restored. Returns `false` while
    /// sleep mode is already running.
    pub fn enter(&mut self, now_ns: u64, wall: WallClock, awake: SleepTargets) -> bool {
        if !matches!(self.stage, Stage::Awake | Stage::Waking(_)) {
            return false;
        }
        // The fade starts from what is on the screen: the ramp in progress, or
        // the user's own brightness.
        let from = match self.stage {
            Stage::Waking(ramp) => ramp.value(now_ns),
            _ => f32::from(awake.brightness_percent),
        };
        self.awake = awake;
        self.sleeping = self.config.sleeping_targets(awake);
        self.scheduler.arm(now_ns, wall);
        let ramp = Ramp {
            start_ns: now_ns,
            duration_ns: self.config.fade_in_ns,
            from,
            to: f32::from(self.sleeping.brightness_percent),
        };
        self.set_stage(Stage::FadingIn(ramp));
        true
    }

    /// Changes the settings, also in the middle of the night: brightness, cap
    /// and resolution follow at once, and the alarms that stay the same keep
    /// their timers and snoozes. An invalid configuration changes nothing.
    pub fn reconfigure(
        &mut self,
        config: SleepConfig,
        now_ns: u64,
        wall: WallClock,
    ) -> Result<(), SleepError> {
        config.validate()?;
        self.scheduler.update(&config.alarms, now_ns, wall);
        self.sleeping = config.sleeping_targets(self.awake);
        self.config = config;
        if let Stage::FadingIn(ramp) = &mut self.stage {
            ramp.to = f32::from(self.sleeping.brightness_percent);
        }
        Ok(())
    }

    /// Leaves sleep mode (the user took the headset off the bed or cancelled).
    /// A ringing alarm counts as dismissed. Returns `false` when already awake.
    pub fn exit(&mut self, now_ns: u64) -> bool {
        match self.stage {
            Stage::Awake | Stage::Waking(_) => false,
            Stage::Ringing { .. } => self.dismiss_alarm(now_ns),
            Stage::FadingIn(_) | Stage::Asleep => {
                self.begin_waking(now_ns);
                true
            }
        }
    }

    /// Dismisses the ringing alarm and wakes up. Returns `false` when no alarm is
    /// ringing.
    pub fn dismiss_alarm(&mut self, now_ns: u64) -> bool {
        let Stage::Ringing { alarm_id, .. } = self.stage else {
            return false;
        };
        self.scheduler.dismiss(alarm_id);
        self.pending.push(SleepEvent::AlarmDismissed { alarm_id });
        self.begin_waking(now_ns);
        true
    }

    /// Snoozes the ringing alarm: the screen dims again and the alarm rings later.
    /// Returns `false` when no alarm is ringing or it has no snoozes left (it
    /// keeps ringing).
    pub fn snooze_alarm(&mut self, now_ns: u64) -> bool {
        let Stage::Ringing { alarm_id, .. } = self.stage else {
            return false;
        };
        match self.scheduler.snooze(alarm_id, now_ns) {
            Some(rings_again_at_ns) => {
                self.pending.push(SleepEvent::AlarmSnoozed {
                    alarm_id,
                    rings_again_at_ns,
                });
                self.begin_resleep(now_ns);
                true
            }
            None => false,
        }
    }

    /// Advances the session to `now_ns` / `wall` and returns what to apply.
    pub fn tick(&mut self, now_ns: u64, wall: WallClock) -> SleepUpdate {
        self.advance(now_ns, wall);
        self.update(now_ns)
    }

    fn advance(&mut self, now_ns: u64, wall: WallClock) {
        if let Stage::FadingIn(ramp) = self.stage {
            if ramp.done(now_ns) {
                self.set_stage(Stage::Asleep);
            }
        }
        match self.stage {
            Stage::FadingIn(_) | Stage::Asleep => {
                if let Some(alarm_id) = self.scheduler.poll(now_ns, wall) {
                    self.start_ringing(alarm_id, now_ns);
                }
            }
            Stage::Ringing {
                alarm_id, since_ns, ..
            } => {
                if now_ns.saturating_sub(since_ns) >= self.config.ring.max_ring_ns {
                    self.ring_ignored(alarm_id, now_ns);
                }
            }
            Stage::Waking(ramp) => {
                if ramp.done(now_ns) {
                    self.scheduler.disarm();
                    self.set_stage(Stage::Awake);
                }
            }
            Stage::Awake => {}
        }
    }

    fn update(&mut self, now_ns: u64) -> SleepUpdate {
        let applied = match self.stage {
            Stage::Awake | Stage::Ringing { .. } | Stage::Waking(_) => false,
            Stage::FadingIn(ramp) => ramp.progress(now_ns) >= APPLY_AT_FADE_PROGRESS,
            Stage::Asleep => true,
        };
        let base = if applied { self.sleeping } else { self.awake };
        let brightness = self.brightness_at(now_ns).round().clamp(0.0, 100.0) as u8;
        let ring = match self.stage {
            Stage::Ringing {
                alarm_id, since_ns, ..
            } => Some(RingState {
                alarm_id,
                volume_percent: self
                    .config
                    .ring
                    .volume_percent(now_ns.saturating_sub(since_ns)),
                snoozes_left: self.snoozes_left(alarm_id),
            }),
            _ => None,
        };
        SleepUpdate {
            phase: self.stage.phase(),
            targets: SleepTargets {
                brightness_percent: brightness,
                ..base
            },
            pause_auto_drs: applied,
            ring,
            events: std::mem::take(&mut self.pending),
        }
    }

    fn brightness_at(&self, now_ns: u64) -> f32 {
        match self.stage {
            Stage::Awake => f32::from(self.awake.brightness_percent),
            Stage::Asleep => f32::from(self.sleeping.brightness_percent),
            Stage::FadingIn(ramp) | Stage::Waking(ramp) | Stage::Ringing { ramp, .. } => {
                ramp.value(now_ns)
            }
        }
    }

    fn snoozes_left(&self, alarm_id: u8) -> u8 {
        let used = self.scheduler.snoozes_used(alarm_id);
        self.config
            .alarms
            .iter()
            .find(|a| a.id == alarm_id)
            .map_or(0, |a| a.max_snoozes.saturating_sub(used))
    }

    fn set_stage(&mut self, stage: Stage) {
        let changed = stage.phase() != self.stage.phase();
        self.stage = stage;
        if changed {
            self.pending.push(SleepEvent::PhaseChanged(stage.phase()));
        }
    }

    fn start_ringing(&mut self, alarm_id: u8, now_ns: u64) {
        let ramp = Ramp {
            start_ns: now_ns,
            duration_ns: self.config.wake_ramp_ns,
            from: self.brightness_at(now_ns),
            to: f32::from(self.awake.brightness_percent),
        };
        self.set_stage(Stage::Ringing {
            alarm_id,
            since_ns: now_ns,
            ramp,
        });
        self.pending.push(SleepEvent::AlarmRinging { alarm_id });
    }

    fn ring_ignored(&mut self, alarm_id: u8, now_ns: u64) {
        match self.scheduler.snooze(alarm_id, now_ns) {
            Some(rings_again_at_ns) => {
                self.pending.push(SleepEvent::AlarmSnoozed {
                    alarm_id,
                    rings_again_at_ns,
                });
                self.begin_resleep(now_ns);
            }
            None => {
                self.scheduler.dismiss(alarm_id);
                self.pending.push(SleepEvent::AlarmMissed { alarm_id });
                self.begin_waking(now_ns);
            }
        }
    }

    fn begin_resleep(&mut self, now_ns: u64) {
        let ramp = Ramp {
            start_ns: now_ns,
            duration_ns: RESLEEP_RAMP_NS,
            from: self.brightness_at(now_ns),
            to: f32::from(self.sleeping.brightness_percent),
        };
        self.set_stage(Stage::FadingIn(ramp));
    }

    fn begin_waking(&mut self, now_ns: u64) {
        let ramp = Ramp {
            start_ns: now_ns,
            duration_ns: EXIT_RAMP_NS,
            from: self.brightness_at(now_ns),
            to: f32::from(self.awake.brightness_percent),
        };
        self.set_stage(Stage::Waking(ramp));
    }
}
