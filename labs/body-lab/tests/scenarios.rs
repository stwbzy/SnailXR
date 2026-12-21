//! Stability gates over every synthetic scenario.

use body_lab::analysis::{run, run_entries_mode};
use body_lab::scenarios::SCENARIOS;
use snail_body::recording::RecordingEntry;
use snail_body::{BodyConfig, GaitMode, Posture, TrackerSet};

/// Largest allowed per-frame movement of any tracker at 90 Hz (4.5 m/s, a
/// fast foot swing) and rotation (~10°).
const MAX_JUMP_M: f32 = 0.05;
const MAX_TURN_RAD: f32 = 0.17;

#[test]
fn every_gated_scenario_is_stable_and_behaves() {
    for mode in [
        GaitMode::Original,
        GaitMode::Dynamic,
        GaitMode::DynamicInPlace,
        GaitMode::Hybrid,
    ] {
        check_gates(mode);
    }
}

fn check_gates(mode: GaitMode) {
    let mut failures = Vec::new();
    for s in SCENARIOS.iter().filter(|s| s.gated) {
        let config = BodyConfig {
            trackers: TrackerSet::Eight,
            ..BodyConfig::default()
        };
        let entries = s
            .samples()
            .into_iter()
            .map(RecordingEntry::Sample)
            .collect();
        let m = run_entries_mode(entries, config, mode).metrics;
        let mut fail = |what: String| failures.push(format!("{} {mode:?}: {what}", s.name));
        if m.missing > 0 {
            fail(format!("{} frames without output", m.missing));
        }
        if m.non_finite > 0 {
            fail(format!("{} non-finite values", m.non_finite));
        }
        if m.max_planted_slip_m > 0.0 {
            fail(format!("planted foot slipped {} m", m.max_planted_slip_m));
        }
        if m.max_jump_m > MAX_JUMP_M {
            fail(format!(
                "{:?} jumped {} m at {:.2}s",
                m.max_jump_role, m.max_jump_m, m.max_jump_at_s
            ));
        }
        if m.max_turn_rad > MAX_TURN_RAD {
            fail(format!(
                "{:?} turned {} rad at {:.2}s",
                m.max_turn_role, m.max_turn_rad, m.max_turn_at_s
            ));
        }
        if m.both_feet_airborne > 0 {
            fail(format!(
                "{} frames with both feet in the air",
                m.both_feet_airborne
            ));
        }
        if m.feet_crossed > 0 {
            fail(format!("{} frames with crossed feet", m.feet_crossed));
        }
        let e = s.expect;
        if e.no_steps && m.steps > 0 {
            fail(format!(
                "{} steps, expected none (at {:?})",
                m.steps, m.step_times
            ));
        }
        if m.steps < e.min_steps {
            fail(format!(
                "{} steps, expected at least {}",
                m.steps, e.min_steps
            ));
        }
        for (want, posture) in [
            (e.sees_crouching, Posture::Crouching),
            (e.sees_sitting, Posture::Sitting),
            (e.sees_lying, Posture::Lying),
        ] {
            let seen = m.postures_seen.contains(&posture);
            if want != seen {
                fail(format!("{posture:?} seen = {seen}, expected {want}"));
            }
        }
        if e.ends_planted && !m.ends_planted {
            fail("does not end with both feet planted".to_owned());
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn runs_are_deterministic() {
    for s in SCENARIOS {
        let a = run(s.samples(), BodyConfig::default());
        let b = run(s.samples(), BodyConfig::default());
        assert_eq!(a.frames, b.frames, "{}", s.name);
    }
}

#[test]
fn recordings_replay_identically() {
    use snail_body::recording::{format_sample, parse_recording, HEADER};
    let s = SCENARIOS.iter().find(|s| s.name == "walk_circle").unwrap();
    let samples = s.samples();
    let mut text = format!("{HEADER}\n");
    for x in &samples {
        text.push_str(&format_sample(x));
        text.push('\n');
    }
    let replayed = parse_recording(&text).unwrap();
    assert_eq!(replayed, samples);
    let a = run(samples, BodyConfig::default());
    let b = run(replayed, BodyConfig::default());
    assert_eq!(a.frames, b.frames);
}
