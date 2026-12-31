//! The card that opens over the menu (sleep mode): the alarms and their time,
//! and the one that rings. While it is open the menu stays behind, faded, and
//! does not answer. The card of the languages opens the same way; what is on
//! it is in [`languages`].

use snail_sleep::{Alarm, AlarmTrigger, Weekdays};
use snail_ui::motion::SpringParams;
use snail_ui::{arpa as art, Align, Canvas, Icon, Language, Point, Rect, Skin, TextId, Ui};

use super::super::model::MenuModel;
use super::languages::{self, Sheet};
use super::rows::{clock_text, duration_text};
use super::{
    area, bold, fitted, medium, over_liquid, step_due, ArpaState, Commands, Hands, Scene, Spot,
    Touch, ROWS,
};
use crate::sleep::{timer, timer_minutes, ALARMS, TIMER_MAX_MINUTES};

/// How much of the menu is left behind the card.
const BEHIND: f32 = 0.20;
const RADIUS: f32 = 58.0;
pub(super) const SHEET: Rect = area(-560.0, -336.0, 560.0, 336.0);
const RING_SHEET: Rect = area(-440.0, -250.0, 440.0, 250.0);

const LIST_X: f32 = -510.0;
const LIST_W: f32 = 372.0;
const SLOT_H: f32 = 84.0;
const SLOT_PITCH: f32 = 98.0;
const SLOT_Y: f32 = -196.0;
/// The right half, where one alarm is changed.
const EDIT_X: f32 = -86.0;
const EDIT_END: f32 = 510.0;
const HEAD_Y: f32 = -278.0;
const TIME_Y: f32 = -66.0;
const HOURS_X: f32 = 92.0;
const MINUTES_X: f32 = 332.0;
/// From the middle of a figure to its `+` and its `−`.
const STEP_DY: f32 = 106.0;
const STEP_R: f32 = 30.0;
const DAYS_Y: f32 = 124.0;
const DAY: f32 = 68.0;
const BUTTONS_Y: f32 = 212.0;
const NOTE_Y: f32 = 286.0;
/// How far what is drawn at a rect reaches beyond it.
const GLOW: f32 = 12.0;

/// Something to press on the card.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Part {
    Slot(usize),
    Switch(usize),
    Add,
    /// At a time (`false`) or after a while (`true`).
    Kind(bool),
    Hour(bool),
    Minute(bool),
    Day(u8),
    Try,
    Delete,
    Done,
    Snooze,
    Off,
    /// The languages: that of the headset, one of [`Language::ALL`], and the
    /// page before (`false`) or after (`true`).
    System,
    Language(usize),
    Page(bool),
    /// The card itself and the menu behind it.
    Sheet,
    Outside,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Slot {
    id: u8,
    time: String,
    when: String,
    on: bool,
}

/// The alarm being changed.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Editor {
    after: bool,
    hours: String,
    minutes: String,
    /// AM or PM, under the hour.
    half: Option<&'static str>,
    days: Weekdays,
}

/// What is open over the menu.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Card {
    Alarms {
        slots: Vec<Slot>,
        selected: usize,
        editor: Option<Editor>,
        testing: bool,
    },
    Ring {
        now: String,
        snooze: Option<String>,
        left: String,
    },
    Languages(Sheet),
}

fn days_text(days: Weekdays, language: Language) -> String {
    let known = [
        (Weekdays::EVERY_DAY, TextId::ArpaAlarmEveryDay),
        (Weekdays::WORKDAYS, TextId::ArpaAlarmWorkdays),
        (Weekdays::WEEKEND, TextId::ArpaAlarmWeekend),
    ];
    if let Some((_, text)) = known.iter().find(|(set, _)| *set == days) {
        return text.text(language).to_owned();
    }
    let letters = TextId::ArpaAlarmDays.text(language).chars();
    (0..)
        .zip(letters)
        .filter(|(day, _)| days.contains(*day))
        .map(|(_, letter)| letter.to_string())
        .collect::<Vec<_>>()
        .join(" ")
}

impl Card {
    /// The card open now, if any.
    pub(super) fn of(model: &MenuModel, state: &ArpaState, language: Language) -> Option<Self> {
        let tr = |id: TextId| id.text(language).to_owned();
        if let Some(ring) = model.night.ring {
            let minutes = model
                .sleep
                .alarms()
                .find(|alarm| alarm.id == ring.alarm_id)
                .map_or(0, |alarm| alarm.snooze_ns / (60 * snail_sleep::SECOND_NS));
            return Some(Self::Ring {
                now: clock_text(model, model.night.wall.minute_of_day),
                snooze: (ring.snoozes_left > 0)
                    .then(|| format!("{} {minutes} min", tr(TextId::ArpaAlarmSnooze))),
                left: match ring.snoozes_left {
                    0 => tr(TextId::ArpaAlarmSnoozeLast),
                    1 => tr(TextId::ArpaAlarmSnoozeOnce),
                    more => tr(TextId::ArpaAlarmSnoozeMore).replace("{}", &more.to_string()),
                },
            });
        }
        if let Some(page) = state.languages_open {
            return Some(Self::Languages(Sheet::of(model, page)));
        }
        let selected = state.alarms_open?;
        let slots: Vec<Slot> = model
            .sleep
            .alarms()
            .map(|alarm| Slot {
                id: alarm.id,
                on: alarm.enabled,
                time: match alarm.trigger {
                    AlarmTrigger::TimeOfDay { time, .. } => clock_text(model, time.minute_of_day()),
                    AlarmTrigger::After { .. } => duration_text(timer_minutes(&alarm).into()),
                },
                when: match alarm.trigger {
                    AlarmTrigger::TimeOfDay { days, .. } => days_text(days, language),
                    AlarmTrigger::After { .. } => tr(TextId::ArpaAlarmAfterSub),
                },
            })
            .collect();
        let selected = selected.min(slots.len().saturating_sub(1));
        let editor = model.sleep.alarms().nth(selected).map(|alarm| {
            let minutes = timer_minutes(&alarm);
            let (hour, minute) = (minutes / 60, minutes % 60);
            let (after, days) = match alarm.trigger {
                AlarmTrigger::TimeOfDay { days, .. } => (false, days),
                AlarmTrigger::After { .. } => (true, Weekdays::NONE),
            };
            let twelve = model.clock != 0 && !after;
            Editor {
                after,
                hours: if twelve {
                    ((hour + 11) % 12 + 1).to_string()
                } else {
                    format!("{hour:02}")
                },
                minutes: format!("{minute:02}"),
                half: twelve.then_some(if hour < 12 { "AM" } else { "PM" }),
                days,
            }
        });
        Some(Self::Alarms {
            slots,
            selected,
            editor,
            testing: model.night.testing,
        })
    }

    pub(super) const fn sheet(&self) -> Rect {
        match self {
            Self::Alarms { .. } | Self::Languages(_) => SHEET,
            Self::Ring { .. } => RING_SHEET,
        }
    }

    /// Where this card differs from the `old` one: the figures, switches and
    /// buttons that changed, and the whole card only when what is on it
    /// changes place.
    pub(super) fn changes(&self, old: &Self) -> Vec<Rect> {
        let whole = || vec![old.sheet().inset(-2.0), self.sheet().inset(-2.0)];
        let grow = |rect: Rect| rect.inset(-GLOW);
        let mut out = Vec::new();
        match (self, old) {
            (
                Self::Ring { now, snooze, left },
                Self::Ring {
                    now: old_now,
                    snooze: old_snooze,
                    left: old_left,
                },
            ) => {
                if now != old_now {
                    out.push(area(-390.0, -150.0, 390.0, 30.0));
                }
                if snooze.is_some() != old_snooze.is_some() {
                    out.extend([Part::Snooze, Part::Off].map(|part| grow(self.rect(part))));
                } else if snooze != old_snooze {
                    out.push(grow(self.rect(Part::Snooze)));
                }
                if left != old_left {
                    out.push(area(-390.0, 38.0, 390.0, 74.0));
                }
            }
            (
                Self::Alarms {
                    slots,
                    selected,
                    editor,
                    testing,
                },
                Self::Alarms {
                    slots: old_slots,
                    selected: old_selected,
                    editor: old_editor,
                    testing: old_testing,
                },
            ) => {
                if slots.len() != old_slots.len() {
                    return whole();
                }
                for (index, (slot, old_slot)) in slots.iter().zip(old_slots).enumerate() {
                    let moved = *selected != *old_selected
                        && (index == *selected || index == *old_selected);
                    if slot != old_slot || moved {
                        out.push(grow(self.rect(Part::Slot(index))));
                    }
                }
                if testing != old_testing {
                    out.push(grow(self.rect(Part::Try)));
                }
                match (editor, old_editor) {
                    (Some(new), Some(old)) if new.after == old.after => {
                        let figure =
                            |x: f32| area(x - 110.0, TIME_Y - 74.0, x + 110.0, TIME_Y + 74.0);
                        if new.hours != old.hours {
                            out.push(figure(HOURS_X));
                        }
                        if new.minutes != old.minutes {
                            out.push(figure(MINUTES_X));
                        }
                        if new.half != old.half {
                            let x = MINUTES_X + 140.0;
                            out.push(area(x - 50.0, TIME_Y - 20.0, x + 50.0, TIME_Y + 20.0));
                        }
                        for day in 0..7 {
                            if new.days.contains(day) != old.days.contains(day) {
                                out.push(grow(self.rect(Part::Day(day))));
                            }
                        }
                    }
                    (None, None) => {}
                    // Another kind of alarm, or the editor comes or goes:
                    // the whole right half, with its buttons.
                    _ => out.push(area(
                        EDIT_X - GLOW,
                        HEAD_Y - 30.0 - GLOW,
                        EDIT_END + GLOW,
                        BUTTONS_Y + 32.0 + GLOW,
                    )),
                }
            }
            (Self::Languages(new), Self::Languages(old)) => return new.changes(old),
            _ => return whole(),
        }
        out
    }

    /// Everything that can be pressed now, what is on top first.
    pub(super) fn parts(&self) -> Vec<Part> {
        let mut parts = Vec::new();
        match self {
            Self::Ring { snooze, .. } => {
                if snooze.is_some() {
                    parts.push(Part::Snooze);
                }
                parts.push(Part::Off);
            }
            Self::Alarms { slots, editor, .. } => {
                for index in 0..slots.len() {
                    parts.extend([Part::Switch(index), Part::Slot(index)]);
                }
                if slots.len() < ALARMS {
                    parts.push(Part::Add);
                }
                if let Some(editor) = editor {
                    parts.extend([false, true].map(Part::Kind));
                    parts.extend([true, false].map(Part::Hour));
                    parts.extend([true, false].map(Part::Minute));
                    if !editor.after {
                        parts.extend((0..7).map(Part::Day));
                    }
                    parts.push(Part::Delete);
                }
                parts.extend([Part::Try, Part::Done]);
            }
            Self::Languages(sheet) => parts.extend(sheet.parts()),
        }
        parts.extend([Part::Sheet, Part::Outside]);
        parts
    }

    /// Where `part` is painted.
    pub(super) fn rect(&self, part: Part) -> Rect {
        let slot = |index: usize| {
            let y = SLOT_Y + SLOT_PITCH * index as f32;
            area(LIST_X, y - SLOT_H * 0.5, LIST_X + LIST_W, y + SLOT_H * 0.5)
        };
        let round = |x: f32, y: f32, r: f32| area(x - r, y - r, x + r, y + r);
        let button = |from: f32, to: f32, y: f32| area(from, y - 32.0, to, y + 32.0);
        match part {
            Part::Slot(index) => slot(index),
            Part::Switch(index) => {
                let slot = slot(index);
                Rect::new(
                    slot.right() - art::TOGGLE - 14.0,
                    slot.center().y - art::PILL * 0.5,
                    art::TOGGLE,
                    art::PILL,
                )
            }
            Part::Add => {
                let place = match self {
                    Self::Alarms { slots, .. } => slots.len(),
                    Self::Ring { .. } | Self::Languages(_) => 0,
                };
                slot(place).inset_xy(0.0, 10.0)
            }
            Part::Kind(after) => {
                let x = EDIT_X + if after { 214.0 } else { 0.0 };
                area(x, HEAD_Y - 30.0, x + 204.0, HEAD_Y + 30.0)
            }
            Part::Hour(up) | Part::Minute(up) => {
                let x = if matches!(part, Part::Hour(_)) {
                    HOURS_X
                } else {
                    MINUTES_X
                };
                let dy = if up { -STEP_DY } else { STEP_DY };
                round(x, TIME_Y + dy, STEP_R)
            }
            Part::Day(day) => {
                let pitch = (EDIT_END - EDIT_X - DAY) / 6.0;
                let x = EDIT_X + DAY * 0.5 + pitch * f32::from(day);
                round(x, DAYS_Y, DAY * 0.5)
            }
            Part::Try => button(EDIT_X, EDIT_X + 188.0, BUTTONS_Y),
            Part::Delete => button(EDIT_X + 204.0, EDIT_X + 392.0, BUTTONS_Y),
            Part::System | Part::Language(_) | Part::Page(_) => languages::rect(part),
            Part::Done if matches!(self, Self::Languages(_)) => languages::rect(part),
            Part::Done => button(EDIT_X + 408.0, EDIT_END, BUTTONS_Y),
            Part::Snooze => area(-390.0, 98.0, 80.0, 186.0),
            Part::Off => area(100.0, 98.0, 390.0, 186.0),
            Part::Sheet => self.sheet(),
            Part::Outside => area(-690.0, -440.0, 686.0, 440.0),
        }
    }

    /// Where it is pressed: larger than it looks, without overlapping.
    pub(super) fn target(&self, part: Part) -> Rect {
        let rect = self.rect(part);
        match part {
            Part::Hour(_) | Part::Minute(_) => rect.inset_xy(-52.0, -10.0),
            Part::Day(_) => rect.inset_xy(-9.0, -8.0),
            Part::Switch(_) => rect.inset_xy(-10.0, -10.0),
            Part::Slot(_) | Part::Add => rect.inset_xy(0.0, -6.0),
            Part::Kind(_) | Part::Try | Part::Delete | Part::Done => rect.inset_xy(-4.0, -8.0),
            Part::Snooze | Part::Off => rect.inset_xy(-9.0, -12.0),
            Part::Page(_) => rect.inset_xy(-8.0, -8.0),
            Part::System | Part::Language(_) => rect.inset_xy(-5.0, -4.0),
            Part::Sheet | Part::Outside => rect,
        }
    }

    /// What changes when the laser goes on or off `part`.
    pub(super) fn paint(&self, part: Part) -> Option<Rect> {
        let seen = !matches!(part, Part::Sheet | Part::Outside);
        seen.then(|| self.rect(part).inset(-6.0))
    }
}

pub(super) fn interact(
    ui: &mut Ui<'_>,
    hands: &mut Hands<'_>,
    model: &mut MenuModel,
    card: &Card,
    commands: Commands,
) {
    if let Card::Ring { snooze, .. } = card {
        if commands.dismiss {
            hands.actions.alarm_dismiss = true;
        } else if commands.undo {
            // A, which says so on its button.
            hands.actions.alarm_snooze = snooze.is_some();
            hands.touch(if snooze.is_some() {
                Touch::Press
            } else {
                Touch::Refuse
            });
        }
    }
    for part in card.parts() {
        let (pressed, clicked) = hands.spot(ui, Spot::Card(part), card.target(part));
        let now = ui.now();
        match part {
            Part::Hour(up) | Part::Minute(up) => {
                let hours = matches!(part, Part::Hour(_));
                let row = ROWS + usize::from(hours);
                if step_due(hands.state, row, up, pressed, now) {
                    turn(hands, model, hours, up);
                    hands.touch(if pressed { Touch::Press } else { Touch::Step });
                }
            }
            // What cannot be taken back, when it is let go.
            Part::Delete | Part::Off | Part::Snooze => {
                if pressed {
                    hands.touch(Touch::Press);
                }
                if clicked {
                    press(hands, model, part);
                }
            }
            Part::Sheet => {}
            _ => {
                if pressed {
                    if part != Part::Outside {
                        hands.touch(Touch::Press);
                    }
                    press(hands, model, part);
                }
            }
        }
    }
    if hands.state.held.is_some() {
        ui.stay_awake();
    }
}

/// Changes the alarm being edited.
fn edit(hands: &mut Hands<'_>, model: &mut MenuModel, change: impl FnOnce(&mut Alarm)) {
    let selected = hands.state.alarms_open.unwrap_or(0);
    if let Some(Some(alarm)) = model.sleep.alarms.get_mut(selected) {
        change(alarm);
        hands.actions.sleep_changed = true;
    }
}

/// One step of the hours or of the minutes, going around.
fn turn(hands: &mut Hands<'_>, model: &mut MenuModel, hours: bool, up: bool) {
    edit(hands, model, |alarm| {
        let minutes = timer_minutes(alarm).min(TIMER_MAX_MINUTES);
        let (mut hour, mut minute) = (minutes / 60, minutes % 60);
        let (figure, count) = if hours {
            (&mut hour, 24)
        } else {
            (&mut minute, 60)
        };
        *figure = (*figure + if up { 1 } else { count - 1 }) % count;
        set_time(alarm, hour * 60 + minute);
        // Who sets the time wants it to ring.
        alarm.enabled = true;
    });
}

fn set_time(alarm: &mut Alarm, minutes: u16) {
    alarm.trigger = match alarm.trigger {
        AlarmTrigger::After { .. } => timer(alarm.id, minutes).trigger,
        AlarmTrigger::TimeOfDay { time, days } => AlarmTrigger::TimeOfDay {
            time: snail_sleep::TimeOfDay::new((minutes / 60) as u8, (minutes % 60) as u8)
                .unwrap_or(time),
            days,
        },
    };
}

fn press(hands: &mut Hands<'_>, model: &mut MenuModel, part: Part) {
    match part {
        Part::Slot(index) => hands.state.alarms_open = Some(index),
        Part::Switch(index) => {
            hands.state.alarms_open = Some(index);
            edit(hands, model, |alarm| alarm.enabled = !alarm.enabled);
        }
        Part::Add => {
            if let Some(place) = model.sleep.add_alarm() {
                hands.state.alarms_open = Some(place);
                hands.actions.sleep_changed = true;
            }
        }
        Part::Kind(after) => edit(hands, model, |alarm| {
            let is_after = matches!(alarm.trigger, AlarmTrigger::After { .. });
            if is_after != after {
                alarm.trigger = if after {
                    timer(alarm.id, 8 * 60).trigger
                } else {
                    AlarmTrigger::TimeOfDay {
                        time: snail_sleep::TimeOfDay::new(7, 0).expect("a time of day"),
                        days: Weekdays::EVERY_DAY,
                    }
                };
            }
        }),
        Part::Day(day) => edit(hands, model, |alarm| {
            if let AlarmTrigger::TimeOfDay { days, .. } = &mut alarm.trigger {
                let next = Weekdays::from_mask(days.mask() ^ (1 << day));
                // Without days it would never ring: its switch is for that.
                if !next.is_empty() {
                    *days = next;
                }
            }
        }),
        Part::Try => hands.actions.alarm_test = true,
        Part::Delete => {
            let selected = hands.state.alarms_open.unwrap_or(0);
            model.sleep.remove_alarm(selected);
            let last = model.sleep.alarms().count().saturating_sub(1);
            hands.state.alarms_open = Some(selected.min(last));
            hands.actions.sleep_changed = true;
        }
        Part::Done => {
            hands.state.alarms_open = None;
            hands.state.languages_open = None;
        }
        Part::System | Part::Language(_) => {
            let chosen = match part {
                Part::Language(index) => Language::ALL.get(index).copied(),
                _ => None,
            };
            model.choose_language(chosen);
            hands.actions.language_changed = true;
        }
        Part::Page(after) => {
            let page = hands.state.languages_open.unwrap_or(0);
            hands.state.languages_open = Some(languages::turn(page, after));
        }
        Part::Outside => {
            // A ringing alarm does not go away by pressing beside it.
            if model.night.ring.is_none() {
                hands.state.alarms_open = None;
                hands.state.languages_open = None;
            }
        }
        Part::Snooze => hands.actions.alarm_snooze = true,
        Part::Off => hands.actions.alarm_dismiss = true,
        Part::Hour(_) | Part::Minute(_) | Part::Sheet => {}
    }
}

// --------------------------------------------------------------------- Draw

pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, card: &Card) {
    ui.paint(|canvas, _| {
        canvas.fade(BEHIND);
        art::sheet(canvas, skin, card.sheet(), RADIUS);
    });
    match card {
        Card::Languages(sheet) => languages::draw(ui, scene, skin, card, sheet),
        Card::Ring { now, snooze, left } => {
            draw_ring(ui, scene, skin, card, now, snooze.as_deref(), left);
        }
        Card::Alarms {
            slots,
            selected,
            editor,
            testing,
        } => {
            draw_list(ui, scene, skin, card, slots, *selected);
            if let Some(editor) = editor {
                draw_editor(ui, scene, skin, card, editor);
            }
            let label = if *testing {
                TextId::ArpaAlarmStop
            } else {
                TextId::ArpaAlarmTry
            };
            draw_button(ui, scene, skin, card, Part::Try, label, *testing);
            if editor.is_some() {
                let label = TextId::ArpaAlarmDelete;
                draw_button(ui, scene, skin, card, Part::Delete, label, false);
            }
            draw_button(
                ui,
                scene,
                skin,
                card,
                Part::Done,
                TextId::ArpaAlarmDone,
                true,
            );
            let note = TextId::ArpaAlarmHelp.text(scene.language);
            ui.paint(|canvas, fonts| {
                let rect = area(LIST_X, NOTE_Y - 20.0, EDIT_END, NOTE_Y + 20.0);
                if !seen(canvas, rect) {
                    return;
                }
                let style = medium(23.0, skin.ink);
                fitted(canvas, fonts, style, rect, Align::Center, note);
            });
        }
    }
}

/// Whether anything of `rect` (and the glow around it) is inside the clip:
/// what is painted by region skips what is outside it.
pub(super) fn seen(canvas: &Canvas, rect: Rect) -> bool {
    !rect.inset(-GLOW).intersect(canvas.clip()).is_empty()
}

pub(super) fn hot(scene: &Scene, part: Part) -> f32 {
    if scene.hover == Some(Spot::Card(part)) {
        1.0
    } else {
        0.0
    }
}

pub(super) fn draw_button(
    ui: &mut Ui<'_>,
    scene: &Scene,
    skin: &Skin,
    card: &Card,
    part: Part,
    label: TextId,
    full: bool,
) {
    let rect = card.rect(part);
    let hot = hot(scene, part);
    let label = label.text(scene.language);
    ui.paint(|canvas, fonts| {
        if !seen(canvas, rect) {
            return;
        }
        art::pill(canvas, skin, rect, 0.35 + 0.65 * hot, true);
        if full {
            art::liquid(canvas, skin, rect, true);
        }
        let ink = if full { skin.ink_dark } else { skin.ink };
        let text = rect.inset_xy(16.0, 0.0);
        fitted(canvas, fonts, bold(25.0, ink), text, Align::Center, label);
    });
}

fn draw_list(
    ui: &mut Ui<'_>,
    scene: &Scene,
    skin: &Skin,
    card: &Card,
    slots: &[Slot],
    selected: usize,
) {
    let language = scene.language;
    ui.paint(|canvas, fonts| {
        let rect = area(LIST_X, HEAD_Y - 30.0, LIST_X + LIST_W, HEAD_Y + 30.0);
        let title = TextId::ArpaAlarms.text(language);
        if seen(canvas, rect) {
            fitted(
                canvas,
                fonts,
                bold(38.0, skin.ink),
                rect,
                Align::Start,
                title,
            );
        }
        if slots.len() < ALARMS && seen(canvas, card.rect(Part::Add)) {
            let rect = card.rect(Part::Add);
            art::pill(canvas, skin, rect, 0.2 + 0.8 * hot(scene, Part::Add), true);
            let label = format!("+ {}", TextId::ArpaAlarmAdd.text(language));
            let style = bold(25.0, skin.ink);
            fitted(canvas, fonts, style, rect, Align::Center, &label);
        }
        let rect = area(EDIT_X, TIME_Y - 30.0, EDIT_END, TIME_Y + 30.0);
        if slots.is_empty() && seen(canvas, rect) {
            let text = TextId::ArpaAlarmEmpty.text(language);
            let style = medium(27.0, skin.ink);
            fitted(canvas, fonts, style, rect, Align::Start, text);
        }
    });
    for (index, slot) in slots.iter().enumerate() {
        let rect = card.rect(Part::Slot(index));
        let switch = card.rect(Part::Switch(index));
        let (from, to) = (art::TOGGLE_END, art::TOGGLE - art::TOGGLE_END);
        let target = if slot.on { to } else { from };
        let key = format!("alarm{}", slot.id);
        let (x, speed) = ui.glide(
            &key,
            SpringParams::new(4.8, 0.96),
            target,
            switch.inset(-8.0),
        );
        let x = x.clamp(from - 4.0, to + 4.0);
        ui.paint(|canvas, fonts| {
            if !seen(canvas, rect) {
                return;
            }
            let chosen = index == selected;
            let hot_slot = hot(scene, Part::Slot(index));
            let heat = if chosen { 0.85 } else { 0.10 + 0.5 * hot_slot };
            art::pill(canvas, skin, rect, heat, true);
            if chosen {
                let edge = rect.inset(1.5);
                canvas.stroke_rounded_rect(edge, edge.h * 0.5, 3.0, skin.liquid);
            }
            let ink = if slot.on {
                skin.ink
            } else {
                skin.ink.with_alpha(200)
            };
            let text_w = switch.x - rect.x - 48.0;
            let time = Rect::new(rect.x + 36.0, rect.y + 8.0, text_w, 42.0);
            let style = bold(34.0, ink).tabular();
            fitted(canvas, fonts, style, time, Align::Start, &slot.time);
            let when = Rect::new(rect.x + 36.0, rect.y + 48.0, text_w, 26.0);
            let style = medium(19.0, ink);
            fitted(canvas, fonts, style, when, Align::Start, &slot.when);
            art::toggle(
                canvas,
                skin,
                switch,
                x,
                ((x - from) / (to - from)).clamp(0.0, 1.0),
                (speed.abs() / 1800.0).min(0.3),
                hot(scene, Part::Switch(index)),
                true,
            );
        });
    }
}

fn draw_editor(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, card: &Card, editor: &Editor) {
    let language = scene.language;
    let chosen = card.rect(Part::Kind(editor.after));
    let region = card
        .rect(Part::Kind(false))
        .union(card.rect(Part::Kind(true)));
    let (x, _) = ui.glide(
        "alarm-kind",
        SpringParams::FLOW,
        chosen.x,
        region.inset(-8.0),
    );
    let liquid = Rect::new(x, chosen.y, chosen.w, chosen.h);
    ui.paint(|canvas, fonts| {
        let kinds = [
            (false, TextId::ArpaAlarmAtTime),
            (true, TextId::ArpaAlarmAfter),
        ];
        if seen(canvas, region) {
            for (after, _) in kinds {
                let rect = card.rect(Part::Kind(after));
                art::pill(canvas, skin, rect, hot(scene, Part::Kind(after)), true);
            }
            art::liquid(canvas, skin, liquid, true);
            for (after, text) in kinds {
                over_liquid(
                    canvas,
                    fonts,
                    skin,
                    bold(24.0, skin.ink),
                    card.rect(Part::Kind(after)).inset_xy(12.0, 0.0),
                    Align::Center,
                    text.text(language),
                    liquid,
                );
            }
        }

        let figures = [
            (HOURS_X, &editor.hours, TextId::ArpaAlarmHours),
            (MINUTES_X, &editor.minutes, TextId::ArpaAlarmMinutes),
        ];
        let digits = bold(132.0, skin.ink).tabular();
        for (x, figure, unit) in figures {
            let rect = area(x - 110.0, TIME_Y - 74.0, x + 110.0, TIME_Y + 74.0);
            if seen(canvas, rect) {
                fonts.draw_in(canvas, digits, rect, Align::Center, figure);
            }
            let y = TIME_Y - STEP_DY;
            let rect = area(x + 44.0, y - 16.0, x + 144.0, y + 16.0);
            if seen(canvas, rect) {
                let style = medium(21.0, skin.ink);
                fitted(
                    canvas,
                    fonts,
                    style,
                    rect,
                    Align::Start,
                    unit.text(language),
                );
            }
        }
        let middle = (HOURS_X + MINUTES_X) * 0.5;
        let colon = area(middle - 30.0, TIME_Y - 84.0, middle + 30.0, TIME_Y + 64.0);
        if seen(canvas, colon) {
            let style = bold(digits.size, skin.ink);
            fonts.draw_in(canvas, style, colon, Align::Center, ":");
        }
        let beside = |x: f32| area(x - 50.0, TIME_Y - 20.0, x + 50.0, TIME_Y + 20.0);
        if let Some(half) = editor.half {
            let style = bold(30.0, skin.ink);
            let rect = beside(MINUTES_X + 140.0);
            if seen(canvas, rect) {
                fonts.draw_in(canvas, style, rect, Align::Center, half);
            }
        }
        for (hours, up) in [(true, true), (true, false), (false, true), (false, false)] {
            let part = if hours {
                Part::Hour(up)
            } else {
                Part::Minute(up)
            };
            let rect = card.rect(part);
            if seen(canvas, rect) {
                let icon = if up { Icon::Plus } else { Icon::Minus };
                let hot = hot(scene, part);
                art::round_button(canvas, skin, rect.center(), STEP_R, icon, hot, true);
            }
        }
        if editor.after {
            let rect = area(EDIT_X, DAYS_Y - 34.0, EDIT_END, DAYS_Y + 34.0);
            if seen(canvas, rect) {
                let text = TextId::ArpaAlarmAfterNote.text(language);
                let style = medium(24.0, skin.ink);
                fitted(canvas, fonts, style, rect, Align::Start, text);
            }
            return;
        }
        let letters = TextId::ArpaAlarmDays.text(language).chars();
        for (day, letter) in (0..).zip(letters) {
            let part = Part::Day(day);
            let rect = card.rect(part);
            if !seen(canvas, rect) {
                continue;
            }
            let on = editor.days.contains(day);
            art::pill(canvas, skin, rect, hot(scene, part), true);
            if on {
                art::liquid(canvas, skin, rect, true);
            }
            let ink = if on { skin.ink_dark } else { skin.ink };
            let letter = letter.to_string();
            fonts.draw_in(canvas, bold(27.0, ink), rect, Align::Center, &letter);
        }
    });
}

fn draw_ring(
    ui: &mut Ui<'_>,
    scene: &Scene,
    skin: &Skin,
    card: &Card,
    now: &str,
    snooze: Option<&str>,
    left: &str,
) {
    let language = scene.language;
    ui.paint(|canvas, fonts| {
        let title = area(-390.0, -212.0, 390.0, -160.0);
        let text = TextId::ArpaAlarm.text(language);
        if seen(canvas, title) {
            let style = bold(38.0, skin.ink);
            fitted(canvas, fonts, style, title, Align::Center, text);
        }
        let time = area(-390.0, -150.0, 390.0, 30.0);
        if seen(canvas, time) {
            let style = bold(168.0, skin.ink).tabular();
            fitted(canvas, fonts, style, time, Align::Center, now);
        }
        let rect = area(-390.0, 38.0, 390.0, 74.0);
        if seen(canvas, rect) {
            let style = medium(23.0, skin.ink);
            fitted(canvas, fonts, style, rect, Align::Center, left);
        }

        let buttons = [
            (
                Part::Snooze,
                snooze.unwrap_or(TextId::ArpaAlarmSnooze.text(language)),
                "A",
                snooze.is_some(),
            ),
            (Part::Off, TextId::ArpaAlarmOff.text(language), "B", true),
        ];
        for (part, label, key, enabled) in buttons {
            let rect = card.rect(part);
            if !seen(canvas, rect) {
                continue;
            }
            let full = part == Part::Snooze && enabled;
            art::pill(canvas, skin, rect, 0.35 + 0.65 * hot(scene, part), enabled);
            if full {
                art::liquid(canvas, skin, rect, true);
            }
            let ink = if full { skin.ink_dark } else { skin.ink };
            let ink = if enabled { ink } else { ink.with_alpha(165) };
            // The button of the controller that does the same.
            let center = Point::new(rect.x + 48.0, rect.center().y);
            let chip = Rect::new(center.x - 22.0, center.y - 22.0, 44.0, 44.0);
            canvas.stroke_rounded_rect(chip, 22.0, 2.5, ink);
            fonts.draw_in(canvas, bold(24.0, ink), chip, Align::Center, key);
            let text = Rect::new(rect.x + 82.0, rect.y, rect.w - 106.0, rect.h);
            fitted(canvas, fonts, bold(32.0, ink), text, Align::Center, label);
        }
    });
}
