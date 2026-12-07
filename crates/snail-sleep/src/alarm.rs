//! Wake-up alarms.
//!
//! Pure logic: the caller injects both clocks on every poll.
//!
//! * a monotonic clock in nanoseconds (`now_ns`) for timers, snoozes and ringing;
//! * a [`WallClock`] in the user's *local* time for time-of-day alarms.
//!
//! Alarms are only armed while a sleep session is active ([`AlarmScheduler::arm`]
//! ... [`AlarmScheduler::disarm`]), so an alarm never goes off in the middle of a
//! normal VR session.

use crate::SECOND_NS;

/// Minutes in a day.
pub const MINUTES_PER_DAY: u16 = 24 * 60;
/// Default snooze length (the classic 9 minutes).
pub const DEFAULT_SNOOZE_NS: u64 = 9 * 60 * SECOND_NS;
/// Shortest snooze accepted.
pub const MIN_SNOOZE_NS: u64 = 60 * SECOND_NS;
/// How many days back the scheduler looks for a missed occurrence (covers a
/// headset that was suspended with the sleep session still armed).
const LOOKBACK_DAYS: u32 = 7;

/// A time of day, minute resolution.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct TimeOfDay(u16);

impl TimeOfDay {
    /// Creates a time of day; `None` when `hour >= 24` or `minute >= 60`.
    pub const fn new(hour: u8, minute: u8) -> Option<Self> {
        if hour >= 24 || minute >= 60 {
            None
        } else {
            Some(Self(hour as u16 * 60 + minute as u16))
        }
    }

    /// Minutes since local midnight.
    pub const fn minute_of_day(self) -> u16 {
        self.0
    }

    /// The hour, 0–23.
    pub const fn hour(self) -> u8 {
        (self.0 / 60) as u8
    }

    /// The minute, 0–59.
    pub const fn minute(self) -> u8 {
        (self.0 % 60) as u8
    }
}

/// Set of weekdays, Monday = bit 0 … Sunday = bit 6.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Weekdays(u8);

impl Weekdays {
    /// No day (invalid for a time-of-day alarm).
    pub const NONE: Self = Self(0);
    /// Every day.
    pub const EVERY_DAY: Self = Self(0b111_1111);
    /// Monday to Friday.
    pub const WORKDAYS: Self = Self(0b001_1111);
    /// Saturday and Sunday.
    pub const WEEKEND: Self = Self(0b110_0000);

    /// Builds a set from a bit mask; bit 7 is ignored.
    pub const fn from_mask(mask: u8) -> Self {
        Self(mask & 0b111_1111)
    }

    /// The bit mask.
    pub const fn mask(self) -> u8 {
        self.0
    }

    /// Whether `weekday` (0 = Monday … 6 = Sunday) is in the set.
    pub const fn contains(self, weekday: u8) -> bool {
        weekday < 7 && self.0 & (1 << weekday) != 0
    }

    /// Whether the set is empty.
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }
}

/// The user's local date and time, as the caller reads it from the OS.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WallClock {
    /// Local days since 1970-01-01.
    pub day_index: u32,
    /// Minutes since local midnight, 0–1439.
    pub minute_of_day: u16,
}

impl WallClock {
    /// Builds a clock from *local* seconds since the Unix epoch (UTC seconds plus
    /// the time-zone offset). `None` for times before 1970.
    pub fn from_local_unix_secs(secs: i64) -> Option<Self> {
        if secs < 0 {
            return None;
        }
        let day_index = u32::try_from(secs / 86_400).ok()?;
        let minute_of_day = ((secs % 86_400) / 60) as u16;
        Some(Self {
            day_index,
            minute_of_day,
        })
    }

    /// Weekday, 0 = Monday … 6 = Sunday (1970-01-01 was a Thursday).
    pub const fn weekday(self) -> u8 {
        ((self.day_index + 3) % 7) as u8
    }

    /// Minutes since the epoch, a total order over wall times.
    const fn key(self) -> u64 {
        self.day_index as u64 * MINUTES_PER_DAY as u64 + self.minute_of_day as u64
    }
}

/// What makes an alarm go off.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AlarmTrigger {
    /// At a time of day, on the given weekdays.
    TimeOfDay {
        /// Local time.
        time: TimeOfDay,
        /// Days the alarm repeats on.
        days: Weekdays,
    },
    /// This long after the sleep session started ("wake me in 8 hours").
    After {
        /// Delay in nanoseconds, at least [`MIN_SNOOZE_NS`].
        delay_ns: u64,
    },
}

/// One alarm.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Alarm {
    /// Identifier, unique inside a configuration.
    pub id: u8,
    /// What triggers it.
    pub trigger: AlarmTrigger,
    /// Disabled alarms never fire.
    pub enabled: bool,
    /// How long a snooze lasts.
    pub snooze_ns: u64,
    /// How many times the user may snooze it in a row.
    pub max_snoozes: u8,
}

impl Alarm {
    /// An enabled time-of-day alarm with default snooze settings.
    pub const fn at(id: u8, time: TimeOfDay, days: Weekdays) -> Self {
        Self {
            id,
            trigger: AlarmTrigger::TimeOfDay { time, days },
            enabled: true,
            snooze_ns: DEFAULT_SNOOZE_NS,
            max_snoozes: 3,
        }
    }

    /// An enabled "wake me in `delay_ns`" alarm with default snooze settings.
    pub const fn after(id: u8, delay_ns: u64) -> Self {
        Self {
            id,
            trigger: AlarmTrigger::After { delay_ns },
            enabled: true,
            snooze_ns: DEFAULT_SNOOZE_NS,
            max_snoozes: 3,
        }
    }

    /// Minutes from `wall` to the next time it would go off, if a sleep session
    /// runs then: 1 to seven days. A timer counts from the start of the session.
    /// `None` when it cannot go off.
    pub fn minutes_until(&self, wall: WallClock) -> Option<u32> {
        if !self.enabled || self.problem().is_some() {
            return None;
        }
        match self.trigger {
            AlarmTrigger::After { delay_ns } => {
                u32::try_from(delay_ns.div_ceil(60 * SECOND_NS)).ok()
            }
            AlarmTrigger::TimeOfDay { time, days } => (0..=7).find_map(|day| {
                let at = WallClock {
                    day_index: wall.day_index.saturating_add(day),
                    minute_of_day: time.minute_of_day(),
                };
                let ahead = at.key().checked_sub(wall.key()).filter(|m| *m > 0)?;
                days.contains(at.weekday())
                    .then(|| u32::try_from(ahead).ok())?
            }),
        }
    }

    /// Why the alarm is not usable, if it is not.
    pub(crate) fn problem(&self) -> Option<&'static str> {
        if self.snooze_ns < MIN_SNOOZE_NS {
            return Some("snooze shorter than one minute");
        }
        match self.trigger {
            AlarmTrigger::TimeOfDay { days, .. } if days.is_empty() => {
                Some("time-of-day alarm without weekdays")
            }
            AlarmTrigger::After { delay_ns } if delay_ns < MIN_SNOOZE_NS => {
                Some("timer shorter than one minute")
            }
            _ => None,
        }
    }
}

/// How a ringing alarm sounds.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RingProfile {
    /// Volume when the alarm starts ringing, percent.
    pub start_volume_percent: u8,
    /// Time to reach full volume.
    pub ramp_ns: u64,
    /// After this long without an answer the ring counts as ignored.
    pub max_ring_ns: u64,
}

impl Default for RingProfile {
    fn default() -> Self {
        Self {
            start_volume_percent: 10,
            ramp_ns: 60 * SECOND_NS,
            max_ring_ns: 5 * 60 * SECOND_NS,
        }
    }
}

impl RingProfile {
    /// Volume in percent after ringing for `elapsed_ns`: linear from the start
    /// volume to 100 over `ramp_ns`.
    pub fn volume_percent(&self, elapsed_ns: u64) -> u8 {
        let start = u64::from(self.start_volume_percent.min(100));
        if self.ramp_ns == 0 || elapsed_ns >= self.ramp_ns {
            return 100;
        }
        (start + (100 - start) * elapsed_ns / self.ramp_ns) as u8
    }
}

#[derive(Clone, Copy, Debug)]
struct Slot {
    alarm: Alarm,
    /// Wall key of the last occurrence that already fired.
    last_fired_key: Option<u64>,
    /// A timer alarm that already fired (or was dismissed) is done.
    timer_done: bool,
    snoozes_used: u8,
    snooze_due_ns: Option<u64>,
    /// When the timer started, if it was added while the session ran.
    added_at_ns: Option<u64>,
}

impl Slot {
    const fn new(alarm: Alarm) -> Self {
        Self {
            alarm,
            last_fired_key: None,
            timer_done: false,
            snoozes_used: 0,
            snooze_due_ns: None,
            added_at_ns: None,
        }
    }
}

/// Decides which alarm is due. See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct AlarmScheduler {
    slots: Vec<Slot>,
    armed: Option<Armed>,
}

#[derive(Clone, Copy, Debug)]
struct Armed {
    at_ns: u64,
    wall_key: u64,
}

impl AlarmScheduler {
    /// Creates a scheduler for `alarms` (not armed).
    pub fn new(alarms: &[Alarm]) -> Self {
        Self {
            slots: alarms.iter().copied().map(Slot::new).collect(),
            armed: None,
        }
    }

    /// Changes the alarms without disarming. One that stays the same keeps its
    /// timer and its snoozes; a new or changed one counts from now, so setting
    /// 07:00 at 07:01 does not ring at once.
    pub fn update(&mut self, alarms: &[Alarm], now_ns: u64, wall: WallClock) {
        let old = std::mem::take(&mut self.slots);
        self.slots = alarms
            .iter()
            .map(|alarm| {
                let same = old.iter().find(|slot| slot.alarm == *alarm);
                same.copied().unwrap_or_else(|| Slot {
                    last_fired_key: self.armed.map(|_| wall.key()),
                    added_at_ns: self.armed.map(|_| now_ns),
                    ..Slot::new(*alarm)
                })
            })
            .collect();
    }

    /// Starts watching the alarms. Only occurrences after `wall` can fire: arming
    /// at 07:01 does not ring a 07:00 alarm.
    pub fn arm(&mut self, now_ns: u64, wall: WallClock) {
        for slot in &mut self.slots {
            *slot = Slot::new(slot.alarm);
        }
        self.armed = Some(Armed {
            at_ns: now_ns,
            wall_key: wall.key(),
        });
    }

    /// Stops watching and forgets pending snoozes.
    pub fn disarm(&mut self) {
        self.armed = None;
        for slot in &mut self.slots {
            slot.snooze_due_ns = None;
            slot.snoozes_used = 0;
        }
    }

    /// The alarm that is due now, if any. A returned alarm is marked as fired, so
    /// the next poll does not return it again until it is snoozed.
    pub fn poll(&mut self, now_ns: u64, wall: WallClock) -> Option<u8> {
        let armed = self.armed?;
        let now_key = wall.key();
        for slot in &mut self.slots {
            if !slot.alarm.enabled {
                continue;
            }
            if let Some(due) = slot.snooze_due_ns {
                if now_ns >= due {
                    slot.snooze_due_ns = None;
                    return Some(slot.alarm.id);
                }
                continue;
            }
            match slot.alarm.trigger {
                AlarmTrigger::After { delay_ns } => {
                    let since = slot.added_at_ns.unwrap_or(armed.at_ns);
                    if !slot.timer_done && now_ns.saturating_sub(since) >= delay_ns {
                        slot.timer_done = true;
                        return Some(slot.alarm.id);
                    }
                }
                AlarmTrigger::TimeOfDay { time, days } => {
                    if let Some(key) =
                        latest_occurrence(time, days, armed.wall_key, now_key, slot.last_fired_key)
                    {
                        slot.last_fired_key = Some(key);
                        return Some(slot.alarm.id);
                    }
                }
            }
        }
        None
    }

    /// Snoozes `alarm_id`; returns the monotonic time it rings again, or `None`
    /// when it has no snoozes left (or is unknown), which the caller treats as a
    /// dismissal.
    pub fn snooze(&mut self, alarm_id: u8, now_ns: u64) -> Option<u64> {
        let slot = self.slots.iter_mut().find(|s| s.alarm.id == alarm_id)?;
        if slot.snoozes_used >= slot.alarm.max_snoozes {
            return None;
        }
        slot.snoozes_used += 1;
        let due = now_ns.saturating_add(slot.alarm.snooze_ns);
        slot.snooze_due_ns = Some(due);
        Some(due)
    }

    /// Marks `alarm_id` as handled: no pending snooze, snooze budget restored.
    pub fn dismiss(&mut self, alarm_id: u8) {
        if let Some(slot) = self.slots.iter_mut().find(|s| s.alarm.id == alarm_id) {
            slot.snooze_due_ns = None;
            slot.snoozes_used = 0;
            slot.timer_done = true;
        }
    }

    /// How many snoozes `alarm_id` has used since it last rang freshly.
    pub fn snoozes_used(&self, alarm_id: u8) -> u8 {
        self.slots
            .iter()
            .find(|s| s.alarm.id == alarm_id)
            .map_or(0, |s| s.snoozes_used)
    }
}

/// Newest occurrence of a time-of-day alarm inside `(armed_key.., now_key]` that
/// has not fired yet. Looks back at most [`LOOKBACK_DAYS`] days.
fn latest_occurrence(
    time: TimeOfDay,
    days: Weekdays,
    armed_key: u64,
    now_key: u64,
    last_fired: Option<u64>,
) -> Option<u64> {
    let per_day = u64::from(MINUTES_PER_DAY);
    let now_day = now_key / per_day;
    let first_day = (now_day.saturating_sub(u64::from(LOOKBACK_DAYS))).max(armed_key / per_day);
    for day in (first_day..=now_day).rev() {
        // 1970-01-01 (day 0) was a Thursday = 3 with Monday = 0.
        let weekday = ((day + 3) % 7) as u8;
        if !days.contains(weekday) {
            continue;
        }
        let key = day * per_day + u64::from(time.minute_of_day());
        if key > now_key || key < armed_key {
            continue;
        }
        if last_fired.is_some_and(|fired| key <= fired) {
            return None; // The newest valid occurrence already fired.
        }
        return Some(key);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN_NS: u64 = 60 * SECOND_NS;

    /// 2026-12-04 was a Friday: days since epoch = 20_791.
    const FRIDAY: u32 = 20_791;

    fn wall(day: u32, hour: u8, minute: u8) -> WallClock {
        WallClock {
            day_index: day,
            minute_of_day: TimeOfDay::new(hour, minute).unwrap().minute_of_day(),
        }
    }

    fn at(hour: u8, minute: u8) -> TimeOfDay {
        TimeOfDay::new(hour, minute).unwrap()
    }

    #[test]
    fn time_of_day_is_validated() {
        assert!(TimeOfDay::new(24, 0).is_none());
        assert!(TimeOfDay::new(0, 60).is_none());
        let t = at(7, 30);
        assert_eq!((t.hour(), t.minute(), t.minute_of_day()), (7, 30, 450));
    }

    #[test]
    fn wall_clock_weekday_and_conversion() {
        assert_eq!(wall(FRIDAY, 0, 0).weekday(), 4);
        assert_eq!(wall(0, 0, 0).weekday(), 3); // Thursday
        let w = WallClock::from_local_unix_secs(FRIDAY as i64 * 86_400 + 7 * 3600 + 5 * 60 + 59)
            .unwrap();
        assert_eq!(w, wall(FRIDAY, 7, 5));
        assert!(WallClock::from_local_unix_secs(-1).is_none());
    }

    #[test]
    fn weekdays_sets() {
        assert!(Weekdays::WORKDAYS.contains(0));
        assert!(Weekdays::WORKDAYS.contains(4));
        assert!(!Weekdays::WORKDAYS.contains(5));
        assert!(Weekdays::WEEKEND.contains(6));
        assert!(!Weekdays::EVERY_DAY.contains(7));
        assert!(Weekdays::NONE.is_empty());
        assert_eq!(Weekdays::from_mask(0xFF), Weekdays::EVERY_DAY);
    }

    #[test]
    fn ring_volume_ramps_linearly_then_holds() {
        let ring = RingProfile {
            start_volume_percent: 20,
            ramp_ns: 100 * SECOND_NS,
            max_ring_ns: 300 * SECOND_NS,
        };
        assert_eq!(ring.volume_percent(0), 20);
        assert_eq!(ring.volume_percent(50 * SECOND_NS), 60);
        assert_eq!(ring.volume_percent(100 * SECOND_NS), 100);
        assert_eq!(ring.volume_percent(900 * SECOND_NS), 100);
        let instant = RingProfile { ramp_ns: 0, ..ring };
        assert_eq!(instant.volume_percent(0), 100);
    }

    #[test]
    fn time_of_day_alarm_fires_once_at_its_minute() {
        let mut s = AlarmScheduler::new(&[Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY)]);
        s.arm(0, wall(FRIDAY, 23, 0));
        assert_eq!(s.poll(1, wall(FRIDAY, 23, 30)), None);
        assert_eq!(s.poll(2, wall(FRIDAY + 1, 6, 59)), None);
        assert_eq!(s.poll(3, wall(FRIDAY + 1, 7, 0)), Some(1));
        assert_eq!(s.poll(4, wall(FRIDAY + 1, 7, 0)), None);
        assert_eq!(s.poll(5, wall(FRIDAY + 1, 7, 30)), None);
    }

    #[test]
    fn minutes_until_finds_the_next_day_it_rings() {
        let workdays = Alarm::at(1, at(7, 0), Weekdays::WORKDAYS);
        assert_eq!(
            workdays.minutes_until(wall(FRIDAY - 1, 23, 30)),
            Some(7 * 60 + 30)
        );
        // Friday at 07:00 and later: until Monday.
        assert_eq!(
            workdays.minutes_until(wall(FRIDAY, 7, 0)),
            Some(3 * 24 * 60)
        );
        // Only on Fridays, asked on one after it rang: a week.
        let fridays = Alarm::at(1, at(7, 0), Weekdays::from_mask(1 << 4));
        assert_eq!(fridays.minutes_until(wall(FRIDAY, 7, 0)), Some(7 * 24 * 60));
        assert_eq!(
            Alarm::after(1, 90 * MIN_NS).minutes_until(wall(FRIDAY, 7, 0)),
            Some(90)
        );
        let off = Alarm {
            enabled: false,
            ..workdays
        };
        assert_eq!(off.minutes_until(wall(FRIDAY, 6, 0)), None);
    }

    #[test]
    fn changing_the_alarms_at_night_keeps_the_others_running() {
        let timer = Alarm::after(1, 60 * MIN_NS);
        let mut s = AlarmScheduler::new(&[timer]);
        s.arm(0, wall(FRIDAY, 23, 0));
        // At 23:30 another is added for a minute that already passed, and one
        // that counts from now.
        s.update(
            &[
                timer,
                Alarm::at(2, at(23, 10), Weekdays::EVERY_DAY),
                Alarm::after(3, 45 * MIN_NS),
            ],
            30 * MIN_NS,
            wall(FRIDAY, 23, 30),
        );
        assert_eq!(s.poll(31 * MIN_NS, wall(FRIDAY, 23, 31)), None);
        assert_eq!(s.poll(60 * MIN_NS, wall(FRIDAY + 1, 0, 0)), Some(1));
        assert_eq!(s.poll(74 * MIN_NS, wall(FRIDAY + 1, 0, 14)), None);
        assert_eq!(s.poll(75 * MIN_NS, wall(FRIDAY + 1, 0, 15)), Some(3));
        assert_eq!(s.poll(1400 * MIN_NS, wall(FRIDAY + 1, 23, 10)), Some(2));
    }

    #[test]
    fn arming_after_the_alarm_minute_does_not_ring_it() {
        let mut s = AlarmScheduler::new(&[Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY)]);
        s.arm(0, wall(FRIDAY, 7, 1));
        assert_eq!(s.poll(1, wall(FRIDAY, 7, 2)), None);
        // It rings tomorrow instead.
        assert_eq!(s.poll(2, wall(FRIDAY + 1, 7, 0)), Some(1));
    }

    #[test]
    fn a_missed_poll_still_rings_once() {
        // The headset was suspended through 07:00 and polls again at 09:00.
        let mut s = AlarmScheduler::new(&[Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY)]);
        s.arm(0, wall(FRIDAY, 23, 0));
        assert_eq!(s.poll(1, wall(FRIDAY + 1, 9, 0)), Some(1));
        assert_eq!(s.poll(2, wall(FRIDAY + 1, 9, 1)), None);
    }

    #[test]
    fn weekday_filter_skips_other_days() {
        // Friday night → Saturday morning, workdays only: no ring. Monday rings.
        let mut s = AlarmScheduler::new(&[Alarm::at(1, at(7, 0), Weekdays::WORKDAYS)]);
        s.arm(0, wall(FRIDAY, 23, 0));
        assert_eq!(s.poll(1, wall(FRIDAY + 1, 7, 0)), None); // Saturday
        assert_eq!(s.poll(2, wall(FRIDAY + 2, 7, 0)), None); // Sunday
        assert_eq!(s.poll(3, wall(FRIDAY + 3, 7, 0)), Some(1)); // Monday
    }

    #[test]
    fn disabled_alarm_never_fires_and_unarmed_scheduler_is_silent() {
        let mut alarm = Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY);
        alarm.enabled = false;
        let mut s = AlarmScheduler::new(&[alarm]);
        s.arm(0, wall(FRIDAY, 23, 0));
        assert_eq!(s.poll(1, wall(FRIDAY + 1, 7, 0)), None);

        let mut s = AlarmScheduler::new(&[Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY)]);
        assert_eq!(s.poll(1, wall(FRIDAY + 1, 7, 0)), None);
        s.arm(0, wall(FRIDAY, 23, 0));
        s.disarm();
        assert_eq!(s.poll(2, wall(FRIDAY + 1, 7, 0)), None);
    }

    #[test]
    fn timer_alarm_counts_from_arming_and_fires_once() {
        let mut s = AlarmScheduler::new(&[Alarm::after(2, 8 * 60 * MIN_NS)]);
        s.arm(1_000, wall(FRIDAY, 23, 0));
        assert_eq!(
            s.poll(1_000 + 8 * 60 * MIN_NS - 1, wall(FRIDAY, 23, 0)),
            None
        );
        assert_eq!(
            s.poll(1_000 + 8 * 60 * MIN_NS, wall(FRIDAY, 23, 0)),
            Some(2)
        );
        assert_eq!(s.poll(2_000 + 8 * 60 * MIN_NS, wall(FRIDAY, 23, 0)), None);
    }

    #[test]
    fn snooze_rings_again_until_the_budget_runs_out() {
        let mut alarm = Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY);
        alarm.snooze_ns = 5 * MIN_NS;
        alarm.max_snoozes = 2;
        let mut s = AlarmScheduler::new(&[alarm]);
        s.arm(0, wall(FRIDAY, 23, 0));
        let t0 = 10 * MIN_NS;
        assert_eq!(s.poll(t0, wall(FRIDAY + 1, 7, 0)), Some(1));

        assert_eq!(s.snooze(1, t0), Some(t0 + 5 * MIN_NS));
        assert_eq!(s.poll(t0 + 4 * MIN_NS, wall(FRIDAY + 1, 7, 4)), None);
        assert_eq!(s.poll(t0 + 5 * MIN_NS, wall(FRIDAY + 1, 7, 5)), Some(1));
        assert_eq!(s.snooze(1, t0 + 5 * MIN_NS), Some(t0 + 10 * MIN_NS));
        assert_eq!(s.poll(t0 + 10 * MIN_NS, wall(FRIDAY + 1, 7, 10)), Some(1));
        assert_eq!(s.snoozes_used(1), 2);
        assert_eq!(s.snooze(1, t0 + 10 * MIN_NS), None);

        s.dismiss(1);
        assert_eq!(s.snoozes_used(1), 0);
        assert_eq!(s.poll(t0 + 99 * MIN_NS, wall(FRIDAY + 1, 8, 40)), None);
        assert_eq!(s.snooze(9, 0), None);
    }

    #[test]
    fn alarm_problems_are_reported() {
        assert!(Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY)
            .problem()
            .is_none());
        assert!(Alarm::at(1, at(7, 0), Weekdays::NONE).problem().is_some());
        assert!(Alarm::after(1, 1).problem().is_some());
        let mut a = Alarm::at(1, at(7, 0), Weekdays::EVERY_DAY);
        a.snooze_ns = 1;
        assert!(a.problem().is_some());
    }
}
