//! Sleep mode on the headset (plan `SLEEP_MODE_PLAN.md`): keeps the
//! `snail_sleep` session running on the menu thread, plays the alarm and says
//! what the XR loop and the PC have to do. The night does not depend on the
//! PC: without one the headset still dims and the alarm still rings.

use std::time::{Duration, Instant};

use snail_audio::AlarmPlayer;
use snail_sleep::{
    Alarm, AlarmTrigger, FpsCap, RingState, SleepConfig, SleepPhase, SleepSession, SleepTargets,
    TimeOfDay, WallClock, Weekdays, BRIGHTNESS_RANGE_PERCENT, RESOLUTION_RANGE_PERCENT,
};

/// Alarms the menu shows.
pub(crate) const ALARMS: usize = 4;
/// Longest timer, in minutes.
pub(crate) const TIMER_MAX_MINUTES: u16 = 23 * 60 + 59;
/// How long «listen to it» plays.
const TEST: Duration = Duration::from_secs(5);
const MINUTE_NS: u64 = 60 * snail_sleep::SECOND_NS;

/// What the user chose (`sleep_*=` and `alarms=` of the settings file).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct SleepSettings {
    pub brightness_percent: u8,
    /// `None` does not slow the games down.
    pub fps_cap: Option<FpsCap>,
    pub scale_percent: u16,
    /// In the order they were added, without holes.
    pub alarms: [Option<Alarm>; ALARMS],
}

impl Default for SleepSettings {
    fn default() -> Self {
        let defaults = SleepConfig::default();
        Self {
            brightness_percent: defaults.brightness_percent,
            fps_cap: defaults.fps_cap,
            scale_percent: defaults.resolution_percent,
            alarms: [None; ALARMS],
        }
    }
}

impl SleepSettings {
    pub(crate) fn alarms(&self) -> impl Iterator<Item = Alarm> + '_ {
        self.alarms.iter().flatten().copied()
    }

    /// The alarm that rings first and how many minutes are left, if sleep mode
    /// starts now.
    pub(crate) fn next_alarm(&self, wall: WallClock) -> Option<(Alarm, u32)> {
        self.alarms()
            .filter_map(|alarm| Some((alarm, alarm.minutes_until(wall)?)))
            .min_by_key(|(_, minutes)| *minutes)
    }

    /// Adds an alarm at 07:00 every day. Returns its place, or `None` when
    /// there is no room.
    pub(crate) fn add_alarm(&mut self) -> Option<usize> {
        let place = self.alarms.iter().position(Option::is_none)?;
        let id = (1..).find(|id| self.alarms().all(|alarm| alarm.id != *id))?;
        let time = TimeOfDay::new(7, 0)?;
        self.alarms[place] = Some(Alarm::at(id, time, Weekdays::EVERY_DAY));
        Some(place)
    }

    pub(crate) fn remove_alarm(&mut self, place: usize) {
        if place < ALARMS {
            self.alarms[place] = None;
            self.alarms[place..].rotate_left(1);
        }
    }

    fn config(&self) -> SleepConfig {
        SleepConfig {
            brightness_percent: self.brightness_percent,
            fps_cap: self.fps_cap,
            resolution_percent: self.scale_percent,
            alarms: self.alarms().collect(),
            ..SleepConfig::default()
        }
    }

    pub(crate) fn parse_brightness(value: &str) -> Option<u8> {
        let percent = value.parse().ok()?;
        BRIGHTNESS_RANGE_PERCENT
            .contains(&percent)
            .then_some(percent)
    }

    pub(crate) fn parse_fps(value: &str) -> Option<Option<FpsCap>> {
        match value {
            "off" => Some(None),
            _ => FpsCap::new(value.parse().ok()?).map(Some),
        }
    }

    pub(crate) fn parse_scale(value: &str) -> Option<u16> {
        let percent = value.parse().ok()?;
        RESOLUTION_RANGE_PERCENT
            .contains(&percent)
            .then_some(percent)
    }

    /// `on 07:30 12345, off +08:00`: each alarm is on or off, and rings at a
    /// time on some weekdays (1 is Monday) or that long after falling asleep.
    pub(crate) fn parse_alarms(value: &str) -> Option<[Option<Alarm>; ALARMS]> {
        let mut alarms = [None; ALARMS];
        for (place, text) in value.split(',').enumerate() {
            let mut words = text.split_whitespace();
            let enabled = match words.next()? {
                "on" => true,
                "off" => false,
                _ => return None,
            };
            let time = words.next()?;
            let (hours, minutes) = time.trim_start_matches('+').split_once(':')?;
            let time_of_day = TimeOfDay::new(hours.parse().ok()?, minutes.parse().ok()?)?;
            let id = place as u8 + 1;
            let mut alarm = if time.starts_with('+') {
                timer(id, time_of_day.minute_of_day())
            } else {
                let mut mask = 0;
                for day in words.next()?.chars() {
                    let day = day.to_digit(10).filter(|day| (1..=7).contains(day))?;
                    mask |= 1 << (day - 1);
                }
                let days = Weekdays::from_mask(mask);
                (!days.is_empty()).then(|| Alarm::at(id, time_of_day, days))?
            };
            alarm.enabled = enabled;
            if words.next().is_some() {
                return None;
            }
            *alarms.get_mut(place)? = Some(alarm);
        }
        Some(alarms)
    }

    pub(crate) fn alarms_text(&self) -> String {
        let one = |alarm: Alarm| {
            let state = if alarm.enabled { "on" } else { "off" };
            match alarm.trigger {
                AlarmTrigger::TimeOfDay { time, days } => {
                    let days: String = (0..7)
                        .filter(|day| days.contains(*day))
                        .map(|day| char::from(b'1' + day))
                        .collect();
                    format!("{state} {:02}:{:02} {days}", time.hour(), time.minute())
                }
                AlarmTrigger::After { .. } => {
                    let minutes = timer_minutes(&alarm);
                    format!("{state} +{:02}:{:02}", minutes / 60, minutes % 60)
                }
            }
        };
        self.alarms().map(one).collect::<Vec<_>>().join(", ")
    }
}

/// An alarm `minutes` after falling asleep (at least one).
pub(crate) fn timer(id: u8, minutes: u16) -> Alarm {
    let minutes = minutes.clamp(1, TIMER_MAX_MINUTES);
    Alarm::after(id, u64::from(minutes) * MINUTE_NS)
}

/// Minutes of a timer; of a time of day, the ones since midnight.
pub(crate) fn timer_minutes(alarm: &Alarm) -> u16 {
    match alarm.trigger {
        AlarmTrigger::TimeOfDay { time, .. } => time.minute_of_day(),
        AlarmTrigger::After { delay_ns } => u16::try_from(delay_ns / MINUTE_NS).unwrap_or(u16::MAX),
    }
}

/// What the menu shows of the session.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SleepView {
    pub phase: SleepPhase,
    pub ring: Option<RingState>,
    /// The local time of the headset.
    pub wall: WallClock,
    /// The sound of the alarm is being tried.
    pub testing: bool,
}

impl Default for SleepView {
    fn default() -> Self {
        Self {
            phase: SleepPhase::Awake,
            ring: None,
            wall: WallClock {
                day_index: 0,
                minute_of_day: 0,
            },
            testing: false,
        }
    }
}

impl SleepView {
    /// Sleep mode is on: from «sleep» until it is woken up.
    pub(crate) fn running(&self) -> bool {
        matches!(
            self.phase,
            SleepPhase::FadingIn | SleepPhase::Asleep | SleepPhase::Ringing
        )
    }
}

/// Hand tracking while sleep mode runs. It is expensive, so it stops once
/// asleep; but someone without controllers only has hands to wake up with, and
/// the volume buttons of the headset bring them back for a while.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SleepHands {
    asleep: bool,
    awake_until_ns: u64,
    /// The end of what an open menu may add.
    in_use_until_ns: u64,
    next_look_ns: u64,
    resting: bool,
}

impl SleepHands {
    /// How long the hands stay after a press, or after the menu closes.
    const STAY_NS: u64 = 60 * snail_sleep::SECOND_NS;
    /// An open menu keeps them no longer than this after falling asleep or a
    /// press: one left open is not being used.
    const IN_USE_NS: u64 = 300 * snail_sleep::SECOND_NS;
    /// How often the volume buttons are looked at.
    const LOOK_NS: u64 = snail_sleep::SECOND_NS / 4;

    /// `in_use`: the menu or the watch is open. `volume_pressed` says whether
    /// the volume changed since it was last asked.
    pub(crate) fn step(
        &mut self,
        now_ns: u64,
        phase: SleepPhase,
        in_use: bool,
        volume_pressed: impl FnOnce() -> bool,
    ) {
        let asleep = phase == SleepPhase::Asleep;
        let fell_asleep = asleep && !self.asleep;
        self.asleep = asleep;
        if !asleep {
            self.awake_until_ns = 0;
            self.resting = false;
            return;
        }
        let mut pressed = false;
        if fell_asleep || now_ns >= self.next_look_ns {
            self.next_look_ns = now_ns + Self::LOOK_NS;
            // What was pressed while awake does not count.
            pressed = volume_pressed() && !fell_asleep;
        }
        if fell_asleep || pressed {
            self.in_use_until_ns = now_ns + Self::IN_USE_NS;
        }
        if pressed || (in_use && now_ns < self.in_use_until_ns) {
            self.awake_until_ns = now_ns + Self::STAY_NS;
        }
        self.resting = now_ns >= self.awake_until_ns;
    }

    pub(crate) fn resting(&self) -> bool {
        self.resting
    }
}

/// What has to be true outside after a [`Sleeper::tick`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct SleepOrders {
    /// Brightness of everything that dims; `None` is the user's own.
    pub brightness_percent: Option<u8>,
    /// Render scale and frame cap for the PC; 0 is the user's own.
    pub scale_percent: u32,
    pub fps_cap: u32,
    pub ringing: bool,
}

/// Runs the session with the clocks of the headset.
pub(crate) struct Sleeper {
    session: SleepSession,
    applied: SleepSettings,
    player: AlarmPlayer,
    started: Instant,
    testing_until: Option<Instant>,
    next_tick: Instant,
}

impl Sleeper {
    pub(crate) fn new(settings: &SleepSettings) -> Self {
        let now = Instant::now();
        let session = SleepSession::new(settings.config()).unwrap_or_else(|error| {
            // The parser and the menu keep every value in range.
            log::error!("SnailXR sleep mode: {error}; using the defaults");
            SleepSession::new(SleepConfig::default()).expect("valid defaults")
        });
        Self {
            session,
            applied: *settings,
            player: AlarmPlayer::default(),
            started: now,
            testing_until: None,
            next_tick: now,
        }
    }

    fn nanos(&self, now: Instant) -> u64 {
        u64::try_from(now.duration_since(self.started).as_nanos()).unwrap_or(u64::MAX)
    }

    /// Whether [`Self::tick`] has something to do at `now`.
    pub(crate) fn due(&self, now: Instant) -> bool {
        now >= self.next_tick && self.awaited()
    }

    /// The menu thread has to wake up by itself to call [`Self::tick`].
    pub(crate) fn awaited(&self) -> bool {
        self.session.phase() != SleepPhase::Awake || self.testing_until.is_some()
    }

    /// Starts sleep mode, or wakes up. `brightness` is the user's own.
    pub(crate) fn toggle(&mut self, now: Instant, wall: WallClock, brightness: f32) {
        let at = self.nanos(now);
        if !self.session.exit(at) {
            let awake = SleepTargets {
                brightness_percent: brightness.round().clamp(1.0, 100.0) as u8,
                fps_cap: None,
                // The PC keeps the lower of this and the user's own scale.
                resolution_percent: 100,
            };
            self.session.enter(at, wall, awake);
            log::info!("SnailXR sleep mode on: {:?}", self.applied);
        } else {
            log::info!("SnailXR sleep mode off");
        }
        self.next_tick = now;
    }

    pub(crate) fn snooze(&mut self, now: Instant) {
        if self.session.snooze_alarm(self.nanos(now)) {
            log::info!("SnailXR alarm snoozed");
            self.next_tick = now;
        }
    }

    pub(crate) fn dismiss(&mut self, now: Instant) {
        if self.session.dismiss_alarm(self.nanos(now)) {
            log::info!("SnailXR alarm dismissed");
            self.next_tick = now;
        }
    }

    /// Plays the alarm for a moment, to check the volume; again stops it.
    pub(crate) fn test_sound(&mut self, now: Instant) {
        self.testing_until = match self.testing_until {
            Some(_) => None,
            None => Some(now + TEST),
        };
        self.next_tick = now;
    }

    /// Takes the settings of the menu, also in the middle of the night.
    pub(crate) fn configure(&mut self, settings: &SleepSettings, now: Instant, wall: WallClock) {
        if *settings == self.applied {
            return;
        }
        self.applied = *settings;
        let at = self.nanos(now);
        if let Err(error) = self.session.reconfigure(settings.config(), at, wall) {
            log::error!("SnailXR sleep mode settings refused: {error}");
        }
        self.next_tick = now;
    }

    /// Advances the night and plays the alarm. `view` gets what the menu shows.
    pub(crate) fn tick(
        &mut self,
        now: Instant,
        wall: WallClock,
        view: &mut SleepView,
    ) -> SleepOrders {
        let update = self.session.tick(self.nanos(now), wall);
        for event in &update.events {
            log::info!("SnailXR sleep mode: {event:?}");
        }
        if self.testing_until.is_some_and(|until| now >= until) {
            self.testing_until = None;
        }
        match (update.ring, self.testing_until) {
            (Some(ring), _) => {
                self.testing_until = None;
                self.player.play(ring.volume_percent);
            }
            // As loud as it gets: what has to wake the user up.
            (None, Some(_)) => self.player.play(100),
            (None, None) => self.player.stop(),
        }
        *view = SleepView {
            phase: update.phase,
            ring: update.ring,
            wall,
            testing: self.testing_until.is_some(),
        };
        // Nothing is seen between two seconds of a night, a fade is.
        self.next_tick = now
            + match update.phase {
                SleepPhase::Asleep => Duration::from_secs(1),
                _ => Duration::from_millis(200),
            };
        let lowered = update.pause_auto_drs;
        SleepOrders {
            brightness_percent: (update.phase != SleepPhase::Awake)
                .then_some(update.targets.brightness_percent),
            scale_percent: if lowered {
                u32::from(update.targets.resolution_percent)
            } else {
                0
            },
            fps_cap: update
                .targets
                .fps_cap
                .filter(|_| lowered)
                .map_or(0, |cap| u32::from(cap.hz())),
            ringing: update.ring.is_some(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_volume_buttons_bring_the_hands_back_while_asleep() {
        const S: u64 = snail_sleep::SECOND_NS;
        use SleepPhase::{Asleep, Awake, FadingIn, Ringing};
        let mut hands = SleepHands::default();
        let mut at = |second: u64, phase, in_use, pressed| {
            hands.step(second * S, phase, in_use, || pressed);
            hands.resting()
        };
        assert!(!at(1, Awake, false, false));
        assert!(
            !at(2, FadingIn, false, false),
            "still there to change one's mind"
        );
        assert!(at(3, Asleep, false, true), "pressed before sleeping");
        assert!(at(100, Asleep, false, false));
        assert!(!at(101, Asleep, false, true));
        assert!(!at(160, Asleep, false, false));
        assert!(at(161, Asleep, false, false), "back to rest");
        // The menu keeps them, and a minute more.
        assert!(!at(170, Asleep, false, true));
        assert!(!at(225, Asleep, true, false));
        assert!(!at(284, Asleep, false, false));
        assert!(at(285, Asleep, false, false));
        // One left open does not keep them all night.
        assert!(!at(290, Asleep, false, true));
        assert!(!at(589, Asleep, true, false));
        assert!(!at(600, Asleep, true, false));
        assert!(at(650, Asleep, true, false));
        // The alarm is stopped by hand.
        assert!(!at(660, Ringing, false, false));
        assert!(at(661, Asleep, false, false), "snoozed");
    }

    const FRIDAY: u32 = 20_791; // 2026-12-04

    fn wall(hour: u16, minute: u16) -> WallClock {
        WallClock {
            day_index: FRIDAY,
            minute_of_day: hour * 60 + minute,
        }
    }

    #[test]
    fn alarms_are_written_and_read_back() {
        let text = "on 07:30 12345, off +08:00, on 00:05 7";
        let alarms = SleepSettings::parse_alarms(text).unwrap();
        let settings = SleepSettings {
            alarms,
            ..SleepSettings::default()
        };
        assert_eq!(settings.alarms_text(), text);
        assert_eq!(settings.alarms().count(), 3);
        for wrong in [
            "",
            "on",
            "on 24:00 1",
            "on 07:00",
            "on 07:00 8",
            "on 07:00 12 x",
            "maybe 07:00 1",
            "on 1 1",
            "on 07:00 1, on 07:00 1, on 07:00 1, on 07:00 1, on 07:00 1",
        ] {
            assert_eq!(SleepSettings::parse_alarms(wrong), None, "{wrong}");
        }
        // A timer of no time at all would ring before falling asleep.
        let zero = SleepSettings::parse_alarms("on +00:00").unwrap()[0].unwrap();
        assert_eq!(timer_minutes(&zero), 1);
    }

    #[test]
    fn alarms_are_added_and_removed_without_holes() {
        let mut settings = SleepSettings::default();
        for place in 0..ALARMS {
            assert_eq!(settings.add_alarm(), Some(place));
        }
        assert_eq!(settings.add_alarm(), None);
        settings.remove_alarm(1);
        let ids: Vec<u8> = settings.alarms().map(|alarm| alarm.id).collect();
        assert_eq!(ids, [1, 3, 4]);
        assert_eq!(settings.alarms[3], None);
        assert_eq!(settings.add_alarm(), Some(3));
        assert_eq!(settings.alarms[3].unwrap().id, 2, "ids stay unique");
        assert!(settings.config().validate().is_ok());
    }

    #[test]
    fn a_night_dims_slows_the_pc_rings_and_gives_everything_back() {
        let mut settings = SleepSettings::default();
        settings.add_alarm();
        let mut sleeper = Sleeper::new(&settings);
        let start = Instant::now();
        let after = |seconds: u64| start + Duration::from_secs(seconds);
        let mut view = SleepView::default();
        assert!(!sleeper.due(after(0)), "nothing to do while awake");
        assert_eq!(
            sleeper.tick(after(0), wall(6, 50), &mut view),
            SleepOrders::default()
        );

        sleeper.toggle(after(0), wall(6, 50), 80.0);
        assert!(sleeper.due(after(0)));
        let first = sleeper.tick(after(0), wall(6, 50), &mut view);
        assert_eq!(first.brightness_percent, Some(80));
        assert_eq!((first.scale_percent, first.fps_cap), (0, 0));
        assert!(view.running());

        let asleep = sleeper.tick(after(61), wall(6, 51), &mut view);
        assert_eq!(
            asleep,
            SleepOrders {
                brightness_percent: Some(10),
                scale_percent: 30,
                fps_cap: 30,
                ringing: false,
            }
        );
        // Changed in the middle of the night.
        settings.fps_cap = None;
        settings.brightness_percent = 3;
        sleeper.configure(&settings, after(70), wall(6, 51));
        let darker = sleeper.tick(after(70), wall(6, 51), &mut view);
        assert_eq!((darker.brightness_percent, darker.fps_cap), (Some(3), 0));

        let ringing = sleeper.tick(after(601), wall(7, 0), &mut view);
        assert!(ringing.ringing && sleeper.player.is_playing());
        assert_eq!(ringing.scale_percent, 0, "the PC is ready at once");
        sleeper.snooze(after(602));
        let snoozed = sleeper.tick(after(602), wall(7, 0), &mut view);
        assert!(!snoozed.ringing && !sleeper.player.is_playing());
        assert!(sleeper.tick(after(1150), wall(7, 9), &mut view).ringing);
        sleeper.dismiss(after(1151));
        sleeper.tick(after(1151), wall(7, 9), &mut view);
        let awake = sleeper.tick(after(1160), wall(7, 9), &mut view);
        assert_eq!(awake, SleepOrders::default());
        assert!(!sleeper.due(after(1161)));
    }

    #[test]
    fn the_sound_can_be_tried_awake_and_stops_by_itself() {
        let mut sleeper = Sleeper::new(&SleepSettings::default());
        let now = Instant::now();
        let mut view = SleepView::default();
        sleeper.test_sound(now);
        assert!(sleeper.due(now));
        sleeper.tick(now, wall(12, 0), &mut view);
        assert!(view.testing && sleeper.player.is_playing());
        assert!(!view.running());
        sleeper.tick(now + TEST, wall(12, 0), &mut view);
        assert!(!view.testing && !sleeper.player.is_playing());
        assert!(!sleeper.due(now + TEST * 2));
        // Pressed twice it stops at once.
        sleeper.test_sound(now);
        sleeper.test_sound(now);
        sleeper.tick(now, wall(12, 0), &mut view);
        assert!(!sleeper.player.is_playing());
    }
}
