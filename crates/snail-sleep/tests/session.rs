//! End-to-end scenarios of the sleep session, driven by hand-advanced clocks.

use snail_sleep::*;

const FRIDAY: u32 = 20_791; // 2026-12-04
const SEC: u64 = SECOND_NS;
const MIN: u64 = 60 * SEC;

fn awake() -> SleepTargets {
    SleepTargets {
        brightness_percent: 100,
        fps_cap: None,
        resolution_percent: 100,
    }
}

/// Both clocks in one place: `elapsed` nanoseconds after 23:00 on Friday.
fn clocks(elapsed: u64) -> (u64, WallClock) {
    let minutes = 23 * 60 + elapsed / MIN;
    let wall = WallClock {
        day_index: FRIDAY + (minutes / 1440) as u32,
        minute_of_day: (minutes % 1440) as u16,
    };
    (elapsed, wall)
}

fn config_with_alarm() -> SleepConfig {
    SleepConfig {
        fade_in_ns: 60 * SEC,
        wake_ramp_ns: 30 * SEC,
        alarms: vec![Alarm::at(
            1,
            TimeOfDay::new(7, 0).unwrap(),
            Weekdays::EVERY_DAY,
        )],
        ..SleepConfig::default()
    }
}

fn tick(s: &mut SleepSession, elapsed: u64) -> SleepUpdate {
    let (now, wall) = clocks(elapsed);
    s.tick(now, wall)
}

fn enter(s: &mut SleepSession) {
    let (now, wall) = clocks(0);
    assert!(s.enter(now, wall, awake()));
}

#[test]
fn night_with_a_wake_up_alarm() {
    let mut s = SleepSession::new(config_with_alarm()).unwrap();
    assert_eq!(s.phase(), SleepPhase::Awake);
    let idle = tick(&mut s, 0);
    assert_eq!(idle.targets, awake());
    assert!(!idle.pause_auto_drs);

    enter(&mut s);
    let start = tick(&mut s, 0);
    assert_eq!(start.phase, SleepPhase::FadingIn);
    assert_eq!(start.targets, awake()); // nothing changes at the first instant
    assert_eq!(
        start.events,
        vec![SleepEvent::PhaseChanged(SleepPhase::FadingIn)]
    );

    // Dimming is monotonic; FPS cap / resolution wait until the fade is 75 % along.
    let mut previous = 100;
    for t in 1..=59 {
        let u = tick(&mut s, t * SEC);
        assert!(u.targets.brightness_percent <= previous);
        previous = u.targets.brightness_percent;
        let applied = u.targets.fps_cap.is_some();
        assert_eq!(applied, u.pause_auto_drs);
        assert_eq!(applied, u.targets.resolution_percent == 30);
        assert_eq!(applied, t >= 45, "applied at t={t}"); // p >= 0.75 at 45 s
    }

    // Fully asleep.
    let asleep = tick(&mut s, 61 * SEC);
    assert_eq!(asleep.phase, SleepPhase::Asleep);
    assert_eq!(asleep.targets.brightness_percent, 10);
    assert_eq!(asleep.targets.fps_cap, FpsCap::new(30));
    assert_eq!(asleep.targets.resolution_percent, 30);
    assert!(asleep.pause_auto_drs);
    assert_eq!(asleep.ring, None);

    // Hours later, still asleep and nothing changes.
    let night = tick(&mut s, 5 * 60 * MIN);
    assert_eq!(night.phase, SleepPhase::Asleep);
    assert!(night.events.is_empty());

    // 07:00: the alarm rings. Targets go back to normal at once, brightness rises.
    let ring_at = 8 * 60 * MIN;
    let ring = tick(&mut s, ring_at);
    assert_eq!(ring.phase, SleepPhase::Ringing);
    assert!(ring
        .events
        .contains(&SleepEvent::AlarmRinging { alarm_id: 1 }));
    assert_eq!(ring.targets.fps_cap, None);
    assert_eq!(ring.targets.resolution_percent, 100);
    assert!(!ring.pause_auto_drs);
    assert_eq!(ring.targets.brightness_percent, 10);
    let state = ring.ring.unwrap();
    assert_eq!(state.alarm_id, 1);
    assert_eq!(state.volume_percent, 10);
    assert_eq!(state.snoozes_left, 3);

    let mid = tick(&mut s, ring_at + 15 * SEC);
    assert_eq!(mid.targets.brightness_percent, 55);
    assert!(mid.ring.unwrap().volume_percent > 10);
    let full = tick(&mut s, ring_at + 40 * SEC);
    assert_eq!(full.targets.brightness_percent, 100);

    // Dismiss: a short ramp, then awake and silent.
    let (now, _) = clocks(ring_at + 41 * SEC);
    assert!(s.dismiss_alarm(now));
    let waking = tick(&mut s, ring_at + 41 * SEC);
    assert_eq!(waking.phase, SleepPhase::Waking);
    assert!(waking
        .events
        .contains(&SleepEvent::AlarmDismissed { alarm_id: 1 }));
    let done = tick(&mut s, ring_at + 41 * SEC + EXIT_RAMP_NS);
    assert_eq!(done.phase, SleepPhase::Awake);
    assert_eq!(done.targets, awake());
    // The alarm is disarmed: tomorrow's 07:00 does not ring outside sleep mode.
    let later = tick(&mut s, 32 * 60 * MIN);
    assert_eq!(later.phase, SleepPhase::Awake);
}

#[test]
fn snooze_then_dismiss() {
    let mut c = config_with_alarm();
    c.alarms[0].snooze_ns = 5 * MIN;
    c.alarms[0].max_snoozes = 1;
    let mut s = SleepSession::new(c).unwrap();
    enter(&mut s);
    tick(&mut s, 61 * SEC);

    let ring_at = 8 * 60 * MIN;
    assert_eq!(tick(&mut s, ring_at).phase, SleepPhase::Ringing);

    let (now, _) = clocks(ring_at + 10 * SEC);
    assert!(s.snooze_alarm(now));
    let snoozed = tick(&mut s, ring_at + 10 * SEC);
    assert_eq!(snoozed.phase, SleepPhase::FadingIn);
    assert!(snoozed.events.contains(&SleepEvent::AlarmSnoozed {
        alarm_id: 1,
        rings_again_at_ns: ring_at + 10 * SEC + 5 * MIN,
    }));
    // It goes back to sleep (dim, capped, small) and rings again later.
    let asleep = tick(&mut s, ring_at + 10 * SEC + RESLEEP_RAMP_NS);
    assert_eq!(asleep.phase, SleepPhase::Asleep);
    assert_eq!(asleep.targets.brightness_percent, 10);
    assert!(asleep.pause_auto_drs);

    let again = tick(&mut s, ring_at + 10 * SEC + 5 * MIN);
    assert_eq!(again.phase, SleepPhase::Ringing);
    assert_eq!(again.ring.unwrap().snoozes_left, 0);

    // No snoozes left: the call is refused and the alarm keeps ringing.
    let (now, _) = clocks(ring_at + 6 * MIN);
    assert!(!s.snooze_alarm(now));
    assert_eq!(s.phase(), SleepPhase::Ringing);
    assert!(s.dismiss_alarm(now));
}

#[test]
fn an_ignored_alarm_snoozes_itself_and_is_finally_missed() {
    let mut c = config_with_alarm();
    c.alarms[0].snooze_ns = 5 * MIN;
    c.alarms[0].max_snoozes = 1;
    c.ring.max_ring_ns = 2 * MIN;
    let mut s = SleepSession::new(c).unwrap();
    enter(&mut s);
    tick(&mut s, 61 * SEC);

    let ring_at = 8 * 60 * MIN;
    assert_eq!(tick(&mut s, ring_at).phase, SleepPhase::Ringing);
    // Nobody answers: the ring is ignored and snoozed by itself.
    let auto = tick(&mut s, ring_at + 2 * MIN);
    assert_eq!(auto.phase, SleepPhase::FadingIn);
    assert!(auto
        .events
        .iter()
        .any(|e| matches!(e, SleepEvent::AlarmSnoozed { alarm_id: 1, .. })));

    // Second ring, ignored again, no snoozes left: missed, and the visor wakes up.
    let second = ring_at + 2 * MIN + 5 * MIN;
    assert_eq!(tick(&mut s, second).phase, SleepPhase::Ringing);
    let missed = tick(&mut s, second + 2 * MIN);
    assert_eq!(missed.phase, SleepPhase::Waking);
    assert!(missed
        .events
        .contains(&SleepEvent::AlarmMissed { alarm_id: 1 }));
    assert_eq!(
        tick(&mut s, second + 2 * MIN + EXIT_RAMP_NS).phase,
        SleepPhase::Awake
    );
}

#[test]
fn a_timer_alarm_rings_during_the_fade_and_exit_cancels_everything() {
    let c = SleepConfig {
        alarms: vec![Alarm::after(7, MIN)], // the minimum timer
        ..SleepConfig::default()
    };
    let mut s = SleepSession::new(c).unwrap();
    enter(&mut s);
    assert_eq!(tick(&mut s, 30 * SEC).phase, SleepPhase::FadingIn);
    // The timer elapses at 60 s, exactly when the fade ends: it still rings.
    assert_eq!(tick(&mut s, 60 * SEC).phase, SleepPhase::Ringing);

    // Leaving sleep mode while ringing dismisses the alarm.
    let (now, _) = clocks(61 * SEC);
    assert!(s.exit(now));
    assert_eq!(tick(&mut s, 61 * SEC).phase, SleepPhase::Waking);
    assert_eq!(
        tick(&mut s, 61 * SEC + EXIT_RAMP_NS).phase,
        SleepPhase::Awake
    );
    assert!(!s.exit(now));
    assert!(!s.dismiss_alarm(now));
    assert!(!s.snooze_alarm(now));
}

#[test]
fn exit_in_the_middle_of_the_fade_restores_from_the_current_brightness() {
    let mut s = SleepSession::new(SleepConfig::default()).unwrap();
    enter(&mut s);
    let dim = tick(&mut s, 30 * SEC); // halfway through the 60 s fade
    assert_eq!(dim.targets.brightness_percent, 55);
    let (now, _) = clocks(30 * SEC);
    assert!(s.exit(now));
    let start = tick(&mut s, 30 * SEC);
    assert_eq!(start.phase, SleepPhase::Waking);
    assert_eq!(start.targets.brightness_percent, 55); // no jump
    assert_eq!(start.targets.fps_cap, None);
    let end = tick(&mut s, 30 * SEC + EXIT_RAMP_NS);
    assert_eq!(end.phase, SleepPhase::Awake);
    assert_eq!(end.targets.brightness_percent, 100);
}

#[test]
fn sleep_mode_never_raises_the_users_own_values() {
    let mut s = SleepSession::new(SleepConfig::default()).unwrap();
    let low = SleepTargets {
        brightness_percent: 6,
        fps_cap: FpsCap::new(20),
        resolution_percent: 25,
    };
    let (now, wall) = clocks(0);
    assert!(s.enter(now, wall, low));
    let u = tick(&mut s, 61 * SEC);
    assert_eq!(u.targets, low);
}

#[test]
fn enter_is_refused_while_running_and_invalid_configs_are_rejected() {
    let mut s = SleepSession::new(SleepConfig::default()).unwrap();
    enter(&mut s);
    let (now, wall) = clocks(1);
    assert!(!s.enter(now, wall, awake()));

    let bad = SleepConfig {
        resolution_percent: 10,
        ..SleepConfig::default()
    };
    assert_eq!(
        SleepSession::new(bad).unwrap_err(),
        SleepError::Resolution(10)
    );
}

#[test]
fn the_limiter_can_be_driven_by_the_session_targets() {
    let mut s = SleepSession::new(SleepConfig::default()).unwrap();
    enter(&mut s);
    let asleep = tick(&mut s, 61 * SEC);
    let mut limiter = FrameLimiter::new();
    limiter.set_cap(asleep.targets.fps_cap, 61 * SEC);
    assert_eq!(limiter.cap(), FpsCap::new(30));
    assert_eq!(limiter.delay_before_frame(FrameSource::VrGame, 61 * SEC), 0);
    assert!(limiter.delay_before_frame(FrameSource::VrGame, 61 * SEC) > 0);
    assert_eq!(
        limiter.delay_before_frame(FrameSource::Desktop, 61 * SEC),
        0
    );
}

#[test]
fn settings_change_in_the_middle_of_the_night() {
    let mut s = SleepSession::new(config_with_alarm()).unwrap();
    enter(&mut s);
    assert_eq!(tick(&mut s, 2 * MIN).targets.brightness_percent, 10);
    let darker = SleepConfig {
        brightness_percent: 4,
        fps_cap: FpsCap::new(20),
        ..config_with_alarm()
    };
    let (now, wall) = clocks(3 * MIN);
    s.reconfigure(darker.clone(), now, wall).unwrap();
    let update = tick(&mut s, 3 * MIN);
    assert_eq!(update.phase, SleepPhase::Asleep);
    assert_eq!(update.targets.brightness_percent, 4);
    assert_eq!(update.targets.fps_cap, FpsCap::new(20));
    // What is wrong changes nothing, and the alarm still rings.
    let broken = SleepConfig {
        brightness_percent: 0,
        ..darker.clone()
    };
    assert!(s.reconfigure(broken, now, wall).is_err());
    assert_eq!(s.config(), &darker);
    assert_eq!(tick(&mut s, 8 * 60 * MIN).phase, SleepPhase::Ringing);
}

#[test]
fn the_fade_starts_at_the_users_own_brightness() {
    let mut s = SleepSession::new(SleepConfig::default()).unwrap();
    let (now, wall) = clocks(0);
    let dim = SleepTargets {
        brightness_percent: 45,
        ..awake()
    };
    assert!(s.enter(now, wall, dim));
    assert_eq!(tick(&mut s, 0).targets.brightness_percent, 45);
}
