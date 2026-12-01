//! Hip hinge versus walking: bending forward to reach something must not
//! step, walking while looking down must keep stepping smoothly.

use body_lab::analysis::{run, Metrics};
use snail_body::math::{smoothstep, Quat, Transform, Vec3};
use snail_body::skeleton::BodyProportions;
use snail_body::{BodyConfig, BodyInput, TrackerSet};

const RATE_HZ: f32 = 90.0;
/// Same per-frame limit as the scenario gates.
const MAX_JUMP_M: f32 = 0.05;

/// Head-only input: `offset` from the level standing eye position, rotated
/// about the neck pivot by `pitch_down_deg`.
fn head(offset: Vec3, pitch_down_deg: f32) -> Transform {
    let p = BodyProportions::from_height(1.70);
    let rot = Quat::from_axis_angle(Vec3::RIGHT, -pitch_down_deg.to_radians());
    let pivot = Vec3::new(0.0, p.eye_height, 0.0) + offset + p.eye_to_c1;
    Transform::new(pivot - rot.rotate(p.eye_to_c1), rot)
}

fn simulate(secs: f32, f: impl Fn(f32) -> (Vec3, f32)) -> Metrics {
    let inputs = (0..(secs * RATE_HZ) as usize)
        .map(|i| {
            let t = i as f32 / RATE_HZ;
            let (offset, pitch) = f(t);
            BodyInput::head_only(f64::from(t), head(offset, pitch))
        })
        .collect();
    let config = BodyConfig {
        trackers: TrackerSet::Six,
        ..BodyConfig::default()
    };
    run(inputs, config).metrics
}

/// Bend over `bend_s`, hold 1 s, come back over `bend_s`, rest 1 s.
fn cycle(t: f32, bend_s: f32) -> f32 {
    let c = t % (2.0 * bend_s + 2.0);
    if c < bend_s {
        smoothstep(c / bend_s)
    } else if c < bend_s + 1.0 {
        1.0
    } else if c < 2.0 * bend_s + 1.0 {
        1.0 - smoothstep((c - bend_s - 1.0) / bend_s)
    } else {
        0.0
    }
}

#[test]
fn reaching_forward_does_not_step() {
    // (name, bend s, forward m, down m, extra pitch °, allowed steps)
    let cases = [
        ("slow", 2.0, 0.25, 0.15, 45.0, 0),
        ("fast", 0.4, 0.25, 0.15, 45.0, 0),
        ("shallow", 1.0, 0.12, 0.05, 25.0, 0),
        ("deep", 1.0, 0.38, 0.30, 60.0, 0),
        ("straight legs", 1.0, 0.25, 0.06, 45.0, 0),
        // Barely tipping the head is ambiguous: only a few steps.
        ("little pitch", 1.0, 0.25, 0.12, 20.0, 4),
    ];
    let mut failures = Vec::new();
    for (name, bend_s, fwd, down, pitch, allowed) in cases {
        let m = simulate(12.0, |t| {
            let u = cycle(t, bend_s);
            (Vec3::new(0.0, -down * u, -fwd * u), 8.0 + pitch * u)
        });
        if m.steps > allowed {
            failures.push(format!("{name}: {} steps at {:?}", m.steps, m.step_times));
        }
        if m.max_jump_m > MAX_JUMP_M {
            failures.push(format!(
                "{name}: {:?} jumped {}",
                m.max_jump_role, m.max_jump_m
            ));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}

#[test]
fn walking_while_looking_down_keeps_stepping_smoothly() {
    // (name, speed m/s, pitch before/after looking down at 3 s, bob m)
    let cases = [
        ("looking down", 0.4, 35.0, 35.0, 0.025),
        ("then looks down", 0.6, 5.0, 40.0, 0.025),
        ("slow, then looks down", 0.3, 5.0, 40.0, 0.03),
        ("big bob", 0.8, 30.0, 30.0, 0.04),
    ];
    let moving = |t: f32| smoothstep((t - 1.0) / 0.5) * (1.0 - smoothstep((t - 8.0) / 0.5));
    let mut failures = Vec::new();
    for (name, speed, pitch0, pitch1, bob) in cases {
        let m = simulate(10.0, |t| {
            let n = (t * RATE_HZ) as usize;
            let z: f32 = (0..n)
                .map(|i| moving(i as f32 / RATE_HZ) * speed / RATE_HZ)
                .sum();
            let pitch = pitch0 + (pitch1 - pitch0) * smoothstep((t - 3.0) / 0.4);
            let y = bob * moving(t) * (t * 11.3).sin() - 0.02 * moving(t);
            (Vec3::new(0.0, y, -z), pitch)
        });
        if m.steps < 15 {
            failures.push(format!("{name}: only {} steps", m.steps));
        }
        if m.max_jump_m > MAX_JUMP_M {
            failures.push(format!(
                "{name}: {:?} jumped {}",
                m.max_jump_role, m.max_jump_m
            ));
        }
        if !m.ends_planted {
            failures.push(format!("{name}: does not end planted"));
        }
    }
    assert!(failures.is_empty(), "\n{}", failures.join("\n"));
}
