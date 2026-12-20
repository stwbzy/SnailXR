//! The «Tracking» side drop's logic on the XR thread (plan
//! `TRACKING_BUBBLE_PLAN.md` §7): what the panel shows from the PC's state,
//! what a press asks of the PC, the calibration countdown and the repeat of
//! held −/+ buttons. Pure: [`super::MenuOverlay`] sends the
//! [`TrackingAction`]s through the settings handle.

use snail_protocol::{
    BodyPart, BodyProportions, BodyRequest, ProportionSource, SettingEntry, SettingId,
    SettingValue, SlimeReset, TrackerEntry, TrackingRequest, TrackingResult, MAX_TRACKING_ENTRIES,
};
use snail_ui::{Language, TextId};

use super::tracking_face::{
    group_parts, groups, part_editable, BodyView, TrackingContent, TrackingControl, TrackingPage,
    PART_STEP_MM, RESET_DELAYS,
};
use crate::remote_settings::{RemoteSettings, TrackingOutcome};

/// Seconds before a calibration starts (time to stand straight).
const COUNTDOWN_S: f64 = 3.0;
/// Held −/+ buttons repeat after this, then every [`REPEAT_EVERY_S`].
const REPEAT_AFTER_S: f64 = 0.45;
const REPEAT_EVERY_S: f64 = 0.12;
/// How long an outcome stays on the panel.
const NOTICE_S: f64 = 4.0;

/// What the panel asks for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TrackingAction {
    /// A setting change (body source, tracker set, height…).
    Setting(SettingEntry),
    Body(BodyRequest),
    Tracking(TrackingRequest),
    /// Fold the panel back into its drop.
    Fold,
}

/// The values the panel shows, from the PC's settings.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Values {
    source: u8,
    auto_real: bool,
    set: u8,
    height_cm: u16,
    smoothing: u16,
    step_length: u16,
    sit: u8,
}

/// XR-thread state of the «Tracking» drop.
#[derive(Debug, Default)]
pub(crate) struct TrackingUi {
    pub page: TrackingPage,
    pub group: u8,
    /// Index into [`RESET_DELAYS`].
    pub delay: u8,
    pub hover: Option<TrackingControl>,
    /// The PC's values, and edits not yet confirmed by a snapshot.
    server: Option<Values>,
    local: Option<Values>,
    status: Option<snail_protocol::TrackingStatus>,
    body: Option<snail_protocol::BodyStatus>,
    estimated: Option<BodyProportions>,
    slimevr: Option<BodyProportions>,
    /// A proportion step sent and not yet reflected: `(source, part, mm)`.
    pending_part: Option<(ProportionSource, BodyPart, i16)>,
    busy: bool,
    /// Calibration countdown end.
    countdown_until: Option<f64>,
    /// A held −/+ button and when it repeats next.
    held: Option<(TrackingControl, f64)>,
    notice: Option<(TextId, bool, f64)>,
    seen_outcome: Option<TrackingOutcome>,
    seen_body_outcome: Option<crate::remote_settings::BodyOutcome>,
    /// User asked for SlimeVR manually; cleared once the PC confirms it or
    /// another source is chosen.
    manual_slimevr_pending: bool,
    /// Unsolicited PC switch to SlimeVR (`body_auto_real`) waiting for a HUD toast.
    pending_auto_slimevr_toast: bool,
}

fn enum_of(settings: &RemoteSettings, id: SettingId) -> Option<u8> {
    match settings.snapshot.as_ref()?.get(id)?.value {
        SettingValue::Enum(value) => Some(value),
        _ => None,
    }
}

fn u32_of(settings: &RemoteSettings, id: SettingId) -> Option<u32> {
    match settings.snapshot.as_ref()?.get(id)?.value {
        SettingValue::U32(value) => Some(value),
        _ => None,
    }
}

fn bool_of(settings: &RemoteSettings, id: SettingId) -> Option<bool> {
    match settings.snapshot.as_ref()?.get(id)?.value {
        SettingValue::Bool(value) => Some(value),
        _ => None,
    }
}

fn setting(id: SettingId, value: SettingValue) -> TrackingAction {
    TrackingAction::Setting(SettingEntry { id, value })
}

impl TrackingUi {
    /// Whether the PC offers the bubble (`TRACKING_V1` and settings 38–39).
    pub(crate) fn available(&self) -> bool {
        self.server.is_some()
    }

    /// Consumes a queued HUD toast notice for an automatic `body_auto_real`
    /// switch to SlimeVR.
    pub(crate) fn take_auto_slimevr_toast(&mut self) -> bool {
        std::mem::take(&mut self.pending_auto_slimevr_toast)
    }

    /// The source was picked by hand somewhere else («Arpa»): its change is
    /// not news.
    pub(crate) fn picked_source(&mut self, source: u8) {
        self.manual_slimevr_pending = source == 2;
    }

    fn values(&self) -> Option<Values> {
        self.local.or(self.server)
    }

    /// Reads the PC's state (call when the settings handle changed).
    pub(crate) fn refresh(&mut self, remote: &RemoteSettings, now: f64) {
        let server = remote
            .tracking
            .available
            .then(|| {
                Some(Values {
                    source: enum_of(remote, SettingId::BODY_SOURCE)?,
                    auto_real: bool_of(remote, SettingId::BODY_AUTO_REAL)?,
                    set: enum_of(remote, SettingId::BODY_TRACKING).unwrap_or(0),
                    height_cm: u32_of(remote, SettingId::BODY_HEIGHT_CM).unwrap_or(0) as u16,
                    smoothing: u32_of(remote, SettingId::BODY_SMOOTHING_PERCENT).unwrap_or(50)
                        as u16,
                    step_length: u32_of(remote, SettingId::BODY_STEP_LENGTH_PERCENT).unwrap_or(100)
                        as u16,
                    sit: enum_of(remote, SettingId::BODY_SIT_MODE).unwrap_or(0),
                })
            })
            .flatten();
        let prev_server = self.server;
        if server != self.server {
            // A new snapshot settles the local edits.
            self.local = None;
        }
        if server.is_none() {
            self.page = TrackingPage::Home;
            self.countdown_until = None;
            self.manual_slimevr_pending = false;
            self.pending_auto_slimevr_toast = false;
        }
        if let (Some(prev), Some(curr)) = (prev_server, server) {
            if prev.source != 2 && curr.source == 2 {
                if !self.manual_slimevr_pending && curr.auto_real {
                    self.notice = Some((TextId::TrackingAutoSlimeVr, false, now + NOTICE_S));
                    self.pending_auto_slimevr_toast = true;
                }
                self.manual_slimevr_pending = false;
            }
        }
        self.server = server;
        if remote.pending.is_none() && self.local == self.server {
            self.local = None;
        }
        self.status = remote.tracking.status;
        self.body = remote.body.status;
        self.busy = remote.tracking.busy || remote.body.pending.is_some();
        if remote.tracking.estimated != self.estimated || remote.tracking.slimevr != self.slimevr {
            self.pending_part = None;
        }
        self.estimated = remote.tracking.estimated;
        self.slimevr = remote.tracking.slimevr;
        if remote.tracking.last_outcome != self.seen_outcome {
            self.seen_outcome = remote.tracking.last_outcome;
            if let Some(outcome) = remote.tracking.last_outcome {
                self.pending_part = None;
                let notice = match outcome.result {
                    TrackingResult::Done | TrackingResult::Report => {
                        // Steps and reads need no "done".
                        (!matches!(
                            outcome.request,
                            TrackingRequest::ProportionSet { .. }
                                | TrackingRequest::ProportionsGet(_)
                        ))
                        .then_some((TextId::TrackingDone, false))
                    }
                    TrackingResult::Failed => Some((TextId::TrackingFailed, true)),
                    TrackingResult::Unavailable => Some((TextId::TrackingUnavailable, true)),
                    TrackingResult::Unsupported => Some((TextId::TrackingUnsupported, true)),
                    TrackingResult::Busy => Some((TextId::TrackingBusy, true)),
                };
                if let Some((text, warn)) = notice {
                    self.notice = Some((text, warn, now + NOTICE_S));
                }
            }
        }
        if remote.body.last_outcome != self.seen_body_outcome {
            self.seen_body_outcome = remote.body.last_outcome;
            if let Some(outcome) = remote.body.last_outcome {
                use snail_protocol::BodyResult;
                let notice = match (outcome.request, outcome.result) {
                    (BodyRequest::Calibrate, BodyResult::Done) => {
                        Some((TextId::BodyCalibrationDone, false))
                    }
                    (BodyRequest::Calibrate, BodyResult::Failed) => {
                        Some((TextId::BodyCalibrationFailed, true))
                    }
                    (BodyRequest::RecenterFloor, BodyResult::Done) => {
                        Some((TextId::BodyFloorDone, false))
                    }
                    (BodyRequest::RecenterFloor, BodyResult::Failed) => {
                        Some((TextId::BodyFloorFailed, true))
                    }
                    (BodyRequest::ResetFeet, BodyResult::Done) => {
                        Some((TextId::BodyFeetDone, false))
                    }
                    (_, BodyResult::Off) => Some((TextId::BodyIsOff, true)),
                    (_, BodyResult::Busy) => Some((TextId::BodyBusy, true)),
                    _ => None,
                };
                if let Some((text, warn)) = notice {
                    self.notice = Some((text, warn, now + NOTICE_S));
                }
            }
        }
    }

    /// Proportions of the active source.
    fn proportions(&self, values: Values) -> Option<BodyProportions> {
        let mut props = if values.source == 2 {
            self.slimevr
        } else {
            self.estimated
        }?;
        // Show a step already sent at once.
        if let Some((source, part, mm)) = self.pending_part {
            if source == props.source {
                if let Some(entry) = props.parts[..usize::from(props.count)]
                    .iter_mut()
                    .find(|e| e.part == part)
                {
                    entry.mm = mm;
                    entry.derived = false;
                }
            }
        }
        Some(props)
    }

    fn source_of(values: Values) -> ProportionSource {
        if values.source == 2 {
            ProportionSource::SlimeVr
        } else {
            ProportionSource::Estimated
        }
    }

    /// The picture of the panel at `now`.
    pub(crate) fn content(&self, language: Language, now: f64) -> Option<TrackingContent> {
        let values = self.values()?;
        let status = self.status;
        let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
        let mut tracker_count = 0;
        if let Some(status) = status {
            tracker_count = status.count.min(MAX_TRACKING_ENTRIES as u8);
            trackers = status.trackers;
        }
        let countdown = self
            .countdown_until
            .map(|until| (until - now).max(0.0).ceil() as u8);
        let body = self.body.map(|b| BodyView {
            calibrated: b.calibrated,
            height_mm: b.height_mm,
            posture: b.posture as u8,
            publishing: b.publishing,
        });
        Some(TrackingContent {
            language,
            page: self.page,
            group: self.group,
            source: values.source,
            auto_real: values.auto_real,
            link: status.map(|s| s.link).unwrap_or_default(),
            set: if values.set == 0 { 2 } else { values.set },
            body,
            countdown,
            calibrating: self.body.and_then(|b| b.calibrating_percent),
            height_cm: values.height_cm,
            smoothing: values.smoothing,
            step_length: values.step_length,
            sit: values.sit,
            trackers,
            tracker_count,
            paused: status.is_some_and(|s| s.paused),
            resetting: status.and_then(|s| s.resetting),
            delay: self.delay,
            proportions: self.proportions(values),
            hover: self.hover,
            notice: self
                .notice
                .filter(|(_, _, until)| now < *until)
                .map(|(text, warn, _)| (text, warn)),
            busy: self.busy,
        })
    }

    /// Whether `control` repeats while held.
    fn repeats(control: TrackingControl) -> bool {
        matches!(
            control,
            TrackingControl::Height(_)
                | TrackingControl::Smoothing(_)
                | TrackingControl::StepLength(_)
                | TrackingControl::Part { .. }
        )
    }

    /// A trigger press on `control`.
    pub(crate) fn press(&mut self, control: TrackingControl, now: f64) -> Vec<TrackingAction> {
        if Self::repeats(control) {
            self.held = Some((control, now + REPEAT_AFTER_S));
        }
        self.act(control, now)
    }

    /// The trigger was released (or the laser left).
    pub(crate) fn release(&mut self) {
        self.held = None;
    }

    /// Countdown and held-button repeats; `holding` is the control under a
    /// still-pressed trigger.
    pub(crate) fn tick(
        &mut self,
        now: f64,
        holding: Option<TrackingControl>,
    ) -> Vec<TrackingAction> {
        let mut actions = Vec::new();
        if let Some(until) = self.countdown_until {
            let source = self.values().map_or(0, |v| v.source);
            if source != 1 {
                self.countdown_until = None;
            } else if now >= until {
                self.countdown_until = None;
                actions.push(TrackingAction::Body(BodyRequest::Calibrate));
            }
        }
        match (self.held, holding) {
            (Some((held, next)), Some(control)) if held == control && now >= next => {
                self.held = Some((held, now + REPEAT_EVERY_S));
                actions.extend(self.act(held, now));
            }
            (Some((held, _)), Some(control)) if held != control => self.held = None,
            (Some(_), None) => self.held = None,
            _ => {}
        }
        actions
    }

    /// Whether the countdown is running (the panel repaints each second).
    #[cfg(test)]
    pub(crate) fn counting(&self) -> bool {
        self.countdown_until.is_some()
    }

    fn act(&mut self, control: TrackingControl, now: f64) -> Vec<TrackingAction> {
        use TrackingControl as C;
        let Some(values) = self.values() else {
            return Vec::new();
        };
        let mut next = values;
        let mut actions = Vec::new();
        match control {
            C::Fold => actions.push(TrackingAction::Fold),
            C::Back => self.page = TrackingPage::Home,
            C::Source(source) => {
                next.source = source.min(2);
                self.manual_slimevr_pending = next.source == 2;
                actions.push(setting(
                    SettingId::BODY_SOURCE,
                    SettingValue::Enum(next.source),
                ));
                self.countdown_until = None;
            }
            C::AutoReal => {
                next.auto_real = !values.auto_real;
                actions.push(setting(
                    SettingId::BODY_AUTO_REAL,
                    SettingValue::Bool(next.auto_real),
                ));
            }
            C::TrackerSet(index) => {
                next.set = index.min(2) + 1;
                actions.push(setting(
                    SettingId::BODY_TRACKING,
                    SettingValue::Enum(next.set),
                ));
            }
            C::Calibrate => {
                self.countdown_until = if self.countdown_until.is_some() {
                    None
                } else {
                    Some(now + COUNTDOWN_S)
                };
            }
            C::Floor => actions.push(TrackingAction::Body(BodyRequest::RecenterFloor)),
            C::Feet => actions.push(TrackingAction::Body(BodyRequest::ResetFeet)),
            C::Height(up) => {
                let measured = self
                    .body
                    .map(|b| b.height_mm / 10)
                    .filter(|cm| (120..=220).contains(cm))
                    .unwrap_or(170);
                next.height_cm = match (values.height_cm, up) {
                    (0, true) => measured,
                    (0, false) => 0,
                    (cm, true) => (cm + 1).min(220),
                    (cm, false) if cm <= 120 => 0,
                    (cm, false) => cm - 1,
                };
                actions.push(setting(
                    SettingId::BODY_HEIGHT_CM,
                    SettingValue::U32(u32::from(next.height_cm)),
                ));
            }
            C::Smoothing(up) => {
                next.smoothing = if up {
                    (values.smoothing + 5).min(100)
                } else {
                    values.smoothing.saturating_sub(5)
                };
                actions.push(setting(
                    SettingId::BODY_SMOOTHING_PERCENT,
                    SettingValue::U32(u32::from(next.smoothing)),
                ));
            }
            C::StepLength(up) => {
                next.step_length = if up {
                    (values.step_length + 5).min(150)
                } else {
                    values.step_length.saturating_sub(5).max(50)
                };
                actions.push(setting(
                    SettingId::BODY_STEP_LENGTH_PERCENT,
                    SettingValue::U32(u32::from(next.step_length)),
                ));
            }
            C::Sit(mode) => {
                next.sit = mode.min(2);
                actions.push(setting(
                    SettingId::BODY_SIT_MODE,
                    SettingValue::Enum(next.sit),
                ));
            }
            C::OpenProportions => {
                self.page = TrackingPage::Proportions;
                self.group = 0;
                actions.push(TrackingAction::Tracking(TrackingRequest::ProportionsGet(
                    Self::source_of(values),
                )));
            }
            C::Reset(kind) => {
                let kind = match kind {
                    0 => SlimeReset::Yaw,
                    1 => SlimeReset::Full,
                    _ => SlimeReset::Mounting,
                };
                actions.push(TrackingAction::Tracking(TrackingRequest::SlimeReset {
                    kind,
                    delay_s: RESET_DELAYS[usize::from(self.delay).min(RESET_DELAYS.len() - 1)],
                }));
            }
            C::Delay(index) => self.delay = index.min(RESET_DELAYS.len() as u8 - 1),
            C::Pause => {
                let paused = self.status.is_some_and(|s| s.paused);
                actions.push(TrackingAction::Tracking(TrackingRequest::SlimePause(
                    !paused,
                )));
            }
            C::Group(group) => {
                self.group = group.min(groups(values.source == 2).len() as u8 - 1);
            }
            C::Part { row, up } => {
                let slime = values.source == 2;
                let part = group_parts(slime, self.group)
                    .get(usize::from(row))
                    .copied();
                let current = part
                    .zip(self.proportions(values))
                    .and_then(|(part, props)| props.get(part).map(|entry| (part, entry.mm)));
                if let Some((part, mm)) = current.filter(|(part, _)| part_editable(*part, slime)) {
                    let step = if up { PART_STEP_MM } else { -PART_STEP_MM };
                    let mm = mm.saturating_add(step);
                    let mm = if part.signed() { mm } else { mm.max(0) };
                    let source = Self::source_of(values);
                    self.pending_part = Some((source, part, mm));
                    actions.push(TrackingAction::Tracking(TrackingRequest::ProportionSet {
                        source,
                        part,
                        mm,
                    }));
                }
            }
            C::ResetProportions => {
                actions.push(TrackingAction::Tracking(TrackingRequest::ProportionsReset(
                    Self::source_of(values),
                )));
            }
        }
        if next != values {
            self.local = Some(next);
        }
        actions
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote_settings::RemoteSnapshot;
    use snail_protocol::{
        ProportionEntry, Sequence, SettingApply, SettingDescriptor, SettingRange, SlimeLink,
    };

    fn remote(source: u8) -> RemoteSettings {
        let d = |id, value, range| SettingDescriptor {
            id,
            value,
            range,
            apply: SettingApply::Live,
        };
        let mut settings = RemoteSettings {
            available: true,
            snapshot: Some(RemoteSnapshot {
                revision: 1,
                settings: vec![
                    d(
                        SettingId::BODY_SOURCE,
                        SettingValue::Enum(source),
                        SettingRange::Enum { options: 3 },
                    ),
                    d(
                        SettingId::BODY_AUTO_REAL,
                        SettingValue::Bool(true),
                        SettingRange::Bool,
                    ),
                    d(
                        SettingId::BODY_TRACKING,
                        SettingValue::Enum(2),
                        SettingRange::Enum { options: 4 },
                    ),
                    d(
                        SettingId::BODY_HEIGHT_CM,
                        SettingValue::U32(0),
                        SettingRange::U32 {
                            minimum: 0,
                            maximum: 220,
                            step: 1,
                        },
                    ),
                ],
            }),
            ..RemoteSettings::default()
        };
        settings.tracking.available = true;
        settings.tracking.status = Some(snail_protocol::TrackingStatus {
            sequence: Sequence::new(0),
            result: TrackingResult::Report,
            source,
            link: SlimeLink::Connected,
            paused: false,
            resetting: None,
            count: 0,
            trackers: [TrackerEntry::default(); MAX_TRACKING_ENTRIES],
        });
        let mut props = BodyProportions::empty(
            Sequence::new(0),
            TrackingResult::Report,
            ProportionSource::SlimeVr,
        );
        props.push(ProportionEntry {
            part: BodyPart::Head,
            mm: 100,
            derived: false,
        });
        settings.tracking.slimevr = Some(props);
        settings
    }

    #[test]
    fn needs_the_tracking_settings() {
        let mut ui = TrackingUi::default();
        assert!(!ui.available());
        let mut settings = remote(0);
        settings.tracking.available = false;
        ui.refresh(&settings, 0.0);
        assert!(!ui.available() && ui.content(Language::Spanish, 0.0).is_none());
        ui.refresh(&remote(0), 0.0);
        assert!(ui.available());
    }

    #[test]
    fn source_chips_edit_setting_38_and_show_at_once() {
        let mut ui = TrackingUi::default();
        ui.refresh(&remote(0), 0.0);
        let actions = ui.press(TrackingControl::Source(2), 0.0);
        assert_eq!(
            actions,
            vec![setting(SettingId::BODY_SOURCE, SettingValue::Enum(2))]
        );
        assert_eq!(ui.content(Language::Spanish, 0.0).unwrap().source, 2);
        // The PC's snapshot settles it.
        ui.refresh(&remote(2), 0.1);
        assert_eq!(ui.content(Language::Spanish, 0.1).unwrap().source, 2);
    }

    #[test]
    fn calibration_counts_down_then_asks_the_pc() {
        let mut ui = TrackingUi::default();
        ui.refresh(&remote(1), 0.0);
        assert!(ui.press(TrackingControl::Calibrate, 1.0).is_empty());
        assert_eq!(
            ui.content(Language::Spanish, 1.2).unwrap().countdown,
            Some(3)
        );
        assert!(ui.tick(2.0, None).is_empty());
        assert_eq!(
            ui.tick(4.0, None),
            vec![TrackingAction::Body(BodyRequest::Calibrate)]
        );
        assert!(!ui.counting());
        // Pressing again during the countdown cancels it.
        ui.press(TrackingControl::Calibrate, 5.0);
        ui.press(TrackingControl::Calibrate, 5.5);
        assert!(ui.tick(9.0, None).is_empty());
    }

    #[test]
    fn held_steppers_repeat_and_heights_start_from_the_measured_one() {
        let mut ui = TrackingUi::default();
        ui.refresh(&remote(1), 0.0);
        let first = ui.press(TrackingControl::Height(true), 0.0);
        assert_eq!(
            first,
            vec![setting(SettingId::BODY_HEIGHT_CM, SettingValue::U32(170))]
        );
        let held = Some(TrackingControl::Height(true));
        assert!(ui.tick(0.2, held).is_empty());
        assert_eq!(
            ui.tick(0.5, held),
            vec![setting(SettingId::BODY_HEIGHT_CM, SettingValue::U32(171))]
        );
        assert_eq!(ui.tick(0.7, held).len(), 1);
        assert!(ui.tick(0.75, None).is_empty(), "released");
        assert!(
            ui.tick(2.0, held).is_empty(),
            "no repeat without a new press"
        );
    }

    #[test]
    fn proportion_steps_build_on_the_last_value_sent() {
        let mut ui = TrackingUi::default();
        ui.refresh(&remote(2), 0.0);
        let open = ui.press(TrackingControl::OpenProportions, 0.0);
        assert_eq!(
            open,
            vec![TrackingAction::Tracking(TrackingRequest::ProportionsGet(
                ProportionSource::SlimeVr
            ))]
        );
        let up = TrackingControl::Part { row: 0, up: true };
        let set = |mm| {
            TrackingAction::Tracking(TrackingRequest::ProportionSet {
                source: ProportionSource::SlimeVr,
                part: BodyPart::Head,
                mm,
            })
        };
        assert_eq!(ui.press(up, 0.0), vec![set(105)]);
        ui.release();
        assert_eq!(ui.press(up, 0.1), vec![set(110)]);
        let shown = ui
            .content(Language::Spanish, 0.1)
            .unwrap()
            .proportions
            .unwrap();
        assert_eq!(shown.get(BodyPart::Head).unwrap().mm, 110);
        // A row without a value does nothing.
        assert!(ui
            .press(TrackingControl::Part { row: 3, up: true }, 0.2)
            .is_empty());
        assert_eq!(ui.press(TrackingControl::Back, 0.3), vec![]);
        assert_eq!(ui.page, TrackingPage::Home);
    }

    #[test]
    fn outcomes_show_a_notice_for_a_while() {
        let mut ui = TrackingUi::default();
        let mut settings = remote(2);
        ui.refresh(&settings, 0.0);
        settings.tracking.last_outcome = Some(TrackingOutcome {
            request: TrackingRequest::SlimePause(true),
            result: TrackingResult::Unavailable,
        });
        ui.refresh(&settings, 1.0);
        assert_eq!(
            ui.content(Language::Spanish, 2.0).unwrap().notice,
            Some((TextId::TrackingUnavailable, true))
        );
        assert_eq!(ui.content(Language::Spanish, 6.0).unwrap().notice, None);
    }

    #[test]
    fn unsolicited_slimevr_switch_raises_notice_and_toast_only_when_automatic() {
        let mut ui = TrackingUi::default();
        ui.refresh(&remote(1), 0.0);
        assert!(!ui.take_auto_slimevr_toast());

        // PC switches by itself (`body_auto_real`): sets both panel notice & toast.
        ui.refresh(&remote(2), 1.0);
        assert!(ui.take_auto_slimevr_toast());
        assert!(!ui.take_auto_slimevr_toast());
        assert_eq!(
            ui.content(Language::Spanish, 2.0).unwrap().notice,
            Some((TextId::TrackingAutoSlimeVr, false))
        );

        // User chooses SlimeVR by hand: no auto-switch toast.
        ui.refresh(&remote(1), 7.0);
        let _ = ui.press(TrackingControl::Source(2), 8.0);
        ui.refresh(&remote(2), 8.1);
        assert!(!ui.take_auto_slimevr_toast());
    }
}
