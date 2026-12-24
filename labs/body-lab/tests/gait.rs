//! Walking looks like walking: limits on what `body-lab gait` prints.

use body_lab::gait::{day, sit, walk, walks, GaitReport};
use snail_body::GaitMode;

fn each(name: &str, check: impl Fn(&str, f32, &GaitReport)) {
    let mut seen = 0;
    for w in walks().iter().filter(|w| name.is_empty() || w.name == name) {
        let label = format!("{} a {} m/s", w.name, w.speed);
        check(&label, w.speed, &walk(w, 10.0, GaitMode::Hybrid));
        seen += 1;
    }
    assert!(seen > 0, "{name}");
}

#[test]
fn feet_never_slip_jump_or_leave_the_floor_together() {
    each("", |walk, _, r| {
        assert_eq!(r.slip, 0.0, "{walk}");
        assert!(r.jump < 0.06, "{walk}: {} m in a frame", r.jump);
        assert!(r.airborne < 0.01, "{walk}: {}", r.airborne);
        assert_eq!(r.repeated, 0, "{walk}");
        assert_eq!(r.late_steps, 0, "{walk}");
    });
}

#[test]
fn straight_walks_have_the_pace_of_people() {
    each("recto", |walk, _, r| {
        let off = r.cadence / r.cadence_real - 1.0;
        assert!(off.abs() < 0.12, "{walk}: {off}");
        assert!((0.15..0.50).contains(&r.double_support), "{walk}");
        assert!(r.bob < 0.05, "{walk}: hips bob {} m", r.bob);
        assert!(r.reach < 1.09, "{walk}: {}", r.reach);
    });
}

#[test]
fn the_foot_rolls_from_the_toes_to_the_heel() {
    each("recto", |walk, speed, r| {
        let [off, lowest, landing] = r.pitch;
        assert!(r.rise_at < 0.35, "{walk}: top at {}", r.rise_at);
        if speed >= 0.7 {
            // Off the toes, hanging, and onto the heel.
            assert!((-45.0..-25.0).contains(&off), "{walk}: {off}");
            assert!((-65.0..-35.0).contains(&lowest), "{walk}: {lowest}");
            assert!((4.0..20.0).contains(&landing), "{walk}: {landing}");
            assert!((0.11..0.18).contains(&r.rise), "{walk}: {}", r.rise);
        } else {
            // Slowly the feet barely come up.
            assert!(r.rise < 0.11, "{walk}: {}", r.rise);
        }
    });
}

#[test]
fn sitting_leans_forward_and_stays_on_the_seat() {
    for mode in [GaitMode::Original, GaitMode::Hybrid] {
        for down in [0.8, 1.3, 2.2] {
            let r = sit(down, mode);
            assert!((12.0..50.0).contains(&r.lean), "{mode:?} {down}: {r:?}");
            assert!(r.hips_on_seat < 0.02, "{mode:?} {down}: {r:?}");
            assert!(r.feet < 0.01, "{mode:?} {down}: {r:?}");
        }
    }
}

#[test]
fn no_direction_leaves_a_leg_behind() {
    each("", |walk, _, r| {
        assert!(r.reach < 1.13, "{walk}: {}", r.reach);
        assert!(r.cadence < 130.0, "{walk}: {} steps/min", r.cadence);
    });
}

#[test]
fn walking_turning_and_sitting_follow_each_other() {
    let r = day(GaitMode::Hybrid);
    assert!(r.jump < 0.06, "{r:?}");
    assert!(r.slip < 0.002, "{r:?}");
    assert!(r.reach < 1.15, "{r:?}");
    // The feet do pass each other in the quick turn round, for 0.7 s.
    assert!(r.crossed < 0.04, "{r:?}");
}
