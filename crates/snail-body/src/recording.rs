//! Text recording of [`BodyInput`] samples, for replaying real sessions.
//!
//! One sample per line, `;`-separated: `time;head;left;right`, each pose as
//! `x,y,z,qx,qy,qz,qw` or `-` when not tracked. Lines starting with `#` are
//! comments; the first line is [`HEADER`]. Floats use Rust's shortest
//! round-trip formatting, so a recording replays bit-exactly.
//!
//! Comments starting with `#!` are [`RecordingEvent`]s (settings, calibration,
//! floor, feet reset) that happened before the next sample, so a replay
//! drives the estimator exactly like the live session did. Readers that only
//! want samples ([`parse_recording`]) skip them like any comment.

use core::fmt;

use crate::calibration::Calibration;
use crate::config::{BodyConfig, SitMode, TrackerSet};
use crate::estimator::BodyEstimator;
use crate::input::BodyInput;
use crate::math::{Quat, Transform, Vec3};
use crate::skeleton::{BodyProportions, ProportionOverrides};

pub const HEADER: &str = "# snail-body recording v1";

/// Formats one sample as a line (without newline).
pub fn format_sample(input: &BodyInput) -> String {
    format!(
        "{};{};{};{}",
        input.time_s,
        format_pose(input.head),
        format_pose(input.left_hand),
        format_pose(input.right_hand)
    )
}

fn format_pose(pose: Option<Transform>) -> String {
    match pose {
        None => "-".to_owned(),
        Some(t) => {
            let p = t.position;
            let q = t.rotation;
            format!("{},{},{},{},{},{},{}", p.x, p.y, p.z, q.x, q.y, q.z, q.w)
        }
    }
}

/// Something the live session did to the estimator between two samples.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecordingEvent {
    /// New settings; `None` switches body tracking off.
    Config(Option<BodyConfig>),
    /// [`BodyEstimator::start_calibration`].
    Calibrate,
    /// [`BodyEstimator::set_calibration`] (a calibration kept from before).
    Calibration(Calibration),
    /// [`BodyEstimator::set_floor_y`].
    Floor(f32),
    /// [`BodyEstimator::reset_pose`].
    ResetFeet,
}

impl RecordingEvent {
    /// Applies the event to `estimator`, which is `None` while off.
    pub fn apply(&self, estimator: &mut Option<BodyEstimator>) {
        match (*self, estimator.as_mut()) {
            (Self::Config(None), _) => *estimator = None,
            (Self::Config(Some(config)), Some(est)) => {
                let _ = est.set_config(config);
            }
            (Self::Config(Some(config)), None) => *estimator = BodyEstimator::new(config).ok(),
            (Self::Calibrate, Some(est)) => est.start_calibration(),
            (Self::Calibration(cal), Some(est)) => est.set_calibration(cal),
            (Self::Floor(y), Some(est)) => est.set_floor_y(y),
            (Self::ResetFeet, Some(est)) => est.reset_pose(),
            (_, None) => {}
        }
    }
}

/// One line of a recording.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum RecordingEntry {
    Sample(BodyInput),
    Event(RecordingEvent),
}

const EVENT_PREFIX: &str = "#!";

type PropAccessor = (
    &'static str,
    fn(&mut ProportionOverrides) -> &mut Option<f32>,
);

const PROP_FIELDS: [PropAccessor; 11] = [
    ("neck", |p| &mut p.neck),
    ("chest_from_hips", |p| &mut p.chest_from_hips),
    ("hips_width", |p| &mut p.hips_width),
    ("thigh", |p| &mut p.thigh),
    ("shin", |p| &mut p.shin),
    ("ankle_height", |p| &mut p.ankle_height),
    ("foot_length", |p| &mut p.foot_length),
    ("shoulders_width", |p| &mut p.shoulders_width),
    ("shoulder_drop", |p| &mut p.shoulder_drop),
    ("upper_arm", |p| &mut p.upper_arm),
    ("forearm", |p| &mut p.forearm),
];

/// Formats one event as a line (without newline).
pub fn format_event(event: &RecordingEvent) -> String {
    match event {
        RecordingEvent::Config(None) => format!("{EVENT_PREFIX} off"),
        RecordingEvent::Config(Some(c)) => {
            let mut out = format!(
                "{EVENT_PREFIX} config {} {} {} {} {}",
                c.trackers.count(),
                c.user_height_m.unwrap_or(0.0),
                c.smoothing,
                c.step_length_scale,
                sit_mode_name(c.sit_mode)
            );
            if c.seated {
                out.push_str(" seated=1");
            }
            if c.floor_y != 0.0 {
                out.push_str(&format!(" floor={}", c.floor_y));
            }
            let mut props = c.proportions;
            for (name, field) in PROP_FIELDS {
                if let Some(v) = *field(&mut props) {
                    out.push_str(&format!(" {name}={v}"));
                }
            }
            out
        }
        RecordingEvent::Calibrate => format!("{EVENT_PREFIX} calibrate"),
        RecordingEvent::Calibration(cal) => {
            let h = cal.head_position;
            format!(
                "{EVENT_PREFIX} calibration {} {} {} {} {} {}",
                cal.proportions.height, cal.floor_y, cal.reference_yaw, h.x, h.y, h.z
            )
        }
        RecordingEvent::Floor(y) => format!("{EVENT_PREFIX} floor {y}"),
        RecordingEvent::ResetFeet => format!("{EVENT_PREFIX} reset"),
    }
}

const fn sit_mode_name(mode: SitMode) -> &'static str {
    match mode {
        SitMode::Auto => "auto",
        SitMode::ForceSitting => "sitting",
        SitMode::ForceStanding => "standing",
    }
}

fn parse_event(text: &str) -> Result<RecordingEvent, &'static str> {
    let mut words = text.split_whitespace();
    let kind = words.next().ok_or("empty event")?;
    let mut nums = |n: usize| -> Result<Vec<f32>, &'static str> {
        let v = (0..n)
            .map(|_| {
                words
                    .next()
                    .and_then(|w| w.parse::<f32>().ok())
                    .filter(|x| x.is_finite())
                    .ok_or("bad event value")
            })
            .collect::<Result<Vec<_>, _>>()?;
        Ok(v)
    };
    let event = match kind {
        "off" => RecordingEvent::Config(None),
        "config" => {
            let v = nums(4)?;
            let trackers = TrackerSet::from_count(v[0] as u8)
                .filter(|_| v[0].fract() == 0.0)
                .ok_or("bad tracker count")?;
            let sit_mode = match words.next() {
                Some("auto") => SitMode::Auto,
                Some("sitting") => SitMode::ForceSitting,
                Some("standing") => SitMode::ForceStanding,
                _ => return Err("bad sit mode"),
            };
            let mut proportions = ProportionOverrides::default();
            let (mut seated, mut floor_y) = (false, 0.0);
            for token in words.by_ref() {
                let (name, val) = token.split_once('=').ok_or("too many event values")?;
                let val: f32 = val
                    .parse()
                    .ok()
                    .filter(|x: &f32| x.is_finite())
                    .ok_or("bad event value")?;
                match name {
                    "seated" => {
                        seated = val != 0.0;
                        continue;
                    }
                    "floor" => {
                        floor_y = val;
                        continue;
                    }
                    _ => {}
                }
                let (_, field) = PROP_FIELDS
                    .iter()
                    .find(|(key, _)| *key == name)
                    .ok_or("unknown proportion")?;
                *field(&mut proportions) = Some(val);
            }
            let config = BodyConfig {
                trackers,
                user_height_m: (v[1] > 0.0).then_some(v[1]),
                smoothing: v[2],
                step_length_scale: v[3],
                sit_mode,
                seated,
                floor_y,
                proportions,
            };
            config.validate().map_err(|_| "config out of range")?;
            RecordingEvent::Config(Some(config))
        }
        "calibrate" => RecordingEvent::Calibrate,
        "calibration" => {
            let v = nums(6)?;
            if !(0.5..=3.0).contains(&v[0]) {
                return Err("bad calibrated height");
            }
            RecordingEvent::Calibration(Calibration {
                proportions: BodyProportions::from_height(v[0]),
                floor_y: v[1],
                reference_yaw: v[2],
                head_position: Vec3::new(v[3], v[4], v[5]),
            })
        }
        "floor" => RecordingEvent::Floor(nums(1)?[0]),
        "reset" => RecordingEvent::ResetFeet,
        _ => return Err("unknown event"),
    };
    if words.next().is_some() {
        return Err("too many event values");
    }
    Ok(event)
}

/// A malformed recording line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RecordingError {
    /// 1-based line number.
    pub line: usize,
    pub reason: &'static str,
}

impl fmt::Display for RecordingError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.reason)
    }
}

impl std::error::Error for RecordingError {}

/// Parses the samples of a whole recording (events are skipped). Times must
/// not go backwards.
pub fn parse_recording(text: &str) -> Result<Vec<BodyInput>, RecordingError> {
    Ok(parse_entries(text)?
        .into_iter()
        .filter_map(|e| match e {
            RecordingEntry::Sample(s) => Some(s),
            RecordingEntry::Event(_) => None,
        })
        .collect())
}

/// Parses a whole recording, samples and events in order.
pub fn parse_entries(text: &str) -> Result<Vec<RecordingEntry>, RecordingError> {
    let mut out = Vec::new();
    let mut last_time: Option<f64> = None;
    let mut saw_header = false;
    for (idx, raw) in text.lines().enumerate() {
        let line = idx + 1;
        let err = |reason| RecordingError { line, reason };
        let l = raw.trim();
        if l.is_empty() {
            continue;
        }
        if l.starts_with('#') {
            if !saw_header {
                if l != HEADER {
                    return Err(err("unknown header (expected snail-body recording v1)"));
                }
                saw_header = true;
            } else if let Some(event) = l.strip_prefix(EVENT_PREFIX) {
                out.push(RecordingEntry::Event(parse_event(event).map_err(err)?));
            }
            continue;
        }
        if !saw_header {
            return Err(err("missing header"));
        }
        let mut fields = l.split(';');
        let time_s: f64 = fields
            .next()
            .and_then(|t| t.parse().ok())
            .filter(|t: &f64| t.is_finite())
            .ok_or_else(|| err("bad time"))?;
        let mut poses = [None; 3];
        for pose in &mut poses {
            let f = fields.next().ok_or_else(|| err("missing pose field"))?;
            *pose = parse_pose(f).map_err(err)?;
        }
        if fields.next().is_some() {
            return Err(err("too many fields"));
        }
        if last_time.is_some_and(|prev| time_s < prev) {
            return Err(err("time goes backwards"));
        }
        last_time = Some(time_s);
        out.push(RecordingEntry::Sample(BodyInput {
            time_s,
            head: poses[0],
            left_hand: poses[1],
            right_hand: poses[2],
        }));
    }
    Ok(out)
}

fn parse_pose(field: &str) -> Result<Option<Transform>, &'static str> {
    if field == "-" {
        return Ok(None);
    }
    let mut v = [0.0_f32; 7];
    let mut n = 0;
    for part in field.split(',') {
        if n == 7 {
            return Err("pose has more than 7 numbers");
        }
        v[n] = part.parse().map_err(|_| "bad number in pose")?;
        n += 1;
    }
    if n != 7 {
        return Err("pose needs 7 numbers");
    }
    let t = Transform::new(
        Vec3::new(v[0], v[1], v[2]),
        Quat::new(v[3], v[4], v[5], v[6]),
    );
    if !t.is_finite() {
        return Err("non-finite pose");
    }
    Ok(Some(t))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(t: f64) -> BodyInput {
        BodyInput {
            time_s: t,
            head: Some(Transform::new(
                Vec3::new(0.1, 1.6, -0.3),
                Quat::from_yaw(0.3),
            )),
            left_hand: None,
            right_hand: Some(Transform::new(
                Vec3::new(0.3, 0.9, -0.2),
                Quat::from_axis_angle(Vec3::RIGHT, -0.7),
            )),
        }
    }

    #[test]
    fn round_trips_bit_exactly() {
        let samples: Vec<_> = (0..50).map(|i| sample(i as f64 / 90.0)).collect();
        let mut text = String::from(HEADER);
        text.push('\n');
        for s in &samples {
            text.push_str(&format_sample(s));
            text.push('\n');
        }
        assert_eq!(parse_recording(&text).unwrap(), samples);
    }

    #[test]
    fn events_round_trip_and_are_skipped_by_sample_readers() {
        let config = BodyConfig {
            trackers: TrackerSet::Eight,
            user_height_m: Some(1.83),
            smoothing: 0.25,
            step_length_scale: 1.2,
            sit_mode: SitMode::ForceStanding,
            seated: true,
            floor_y: 0.8,
            proportions: ProportionOverrides {
                thigh: Some(0.47),
                upper_arm: Some(0.32),
                ..Default::default()
            },
        };
        let mut cal = Calibration::assumed(1.74, 0.02, 0.7);
        cal.head_position = Vec3::new(0.1, 1.63, -0.2);
        let events = [
            RecordingEvent::Config(Some(config)),
            RecordingEvent::Config(Some(BodyConfig::default())),
            RecordingEvent::Calibrate,
            RecordingEvent::Calibration(cal),
            RecordingEvent::Floor(-0.031),
            RecordingEvent::ResetFeet,
            RecordingEvent::Config(None),
        ];
        let mut text = format!("{HEADER}\n");
        let mut want = Vec::new();
        for (i, e) in events.iter().enumerate() {
            text.push_str(&format_event(e));
            text.push('\n');
            let s = sample(i as f64);
            text.push_str(&format_sample(&s));
            text.push('\n');
            want.push(RecordingEntry::Event(*e));
            want.push(RecordingEntry::Sample(s));
        }
        assert_eq!(parse_entries(&text).unwrap(), want);
        assert_eq!(parse_recording(&text).unwrap().len(), events.len());

        for (bad, reason) in [
            ("#! dance", "unknown event"),
            ("#! floor", "bad event value"),
            ("#! floor 1 2", "too many event values"),
            ("#! config 5 0 0.5 1 auto", "bad tracker count"),
            ("#! config 6 0 0.5 1 lying", "bad sit mode"),
            ("#! config 6 0 7 1 auto", "config out of range"),
            ("#! config 6 0 0.5 1 auto wings=1", "unknown proportion"),
            ("#! config 6 0 0.5 1 auto thigh=9", "config out of range"),
        ] {
            assert_eq!(
                parse_entries(&format!("{HEADER}\n{bad}\n")),
                Err(RecordingError { line: 2, reason }),
                "{bad}"
            );
        }
    }

    #[test]
    fn replaying_events_drives_the_estimator() {
        let mut est = None;
        RecordingEvent::Calibrate.apply(&mut est);
        assert!(est.is_none(), "events while off are ignored");
        RecordingEvent::Config(Some(BodyConfig::default())).apply(&mut est);
        RecordingEvent::Floor(0.05).apply(&mut est);
        assert_eq!(est.as_ref().map(BodyEstimator::floor_y), Some(0.05));
        RecordingEvent::Calibrate.apply(&mut est);
        assert!(est.as_ref().is_some_and(BodyEstimator::is_calibrating));
        RecordingEvent::Config(None).apply(&mut est);
        assert!(est.is_none());
    }

    #[test]
    fn rejects_bad_input_with_line_numbers() {
        let ok = format_sample(&sample(1.0));
        let cases = [
            (format!("{ok}\n"), 1, "missing header"),
            (
                "# something else\n".to_owned(),
                1,
                "unknown header (expected snail-body recording v1)",
            ),
            (
                format!("{HEADER}\n{ok}\n0.5;-;-;-\n"),
                3,
                "time goes backwards",
            ),
            (format!("{HEADER}\nx;-;-;-\n"), 2, "bad time"),
            (format!("{HEADER}\n1;-;-\n"), 2, "missing pose field"),
            (format!("{HEADER}\n1;-;-;-;-\n"), 2, "too many fields"),
            (
                format!("{HEADER}\n1;1,2,3;-;-\n"),
                2,
                "pose needs 7 numbers",
            ),
            (
                format!("{HEADER}\n1;1,2,3,0,0,0,NaN;-;-\n"),
                2,
                "non-finite pose",
            ),
        ];
        for (text, line, reason) in cases {
            assert_eq!(
                parse_recording(&text),
                Err(RecordingError { line, reason }),
                "{text}"
            );
        }
    }
}
