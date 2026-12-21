//! Carrying the open menu with the grip. The panel faces the head from
//! its own height, not from the bar, and eases after the hand.

use snail_openxr_client::RigidPose;

use super::geometry::{self, Vec3};

/// Time constants of the ease, seconds: the turn is softer than the travel.
const MOVE_TAU_S: f32 = 0.08;
const TURN_TAU_S: f32 = 0.12;
/// Closer than this to where it was left, the panel has arrived.
const ARRIVED_M: f32 = 0.001;
const ARRIVED_DOT: f32 = 0.999_999;

#[derive(Clone, Copy, Debug)]
pub(super) struct PanelGrab {
    pub(super) hand: usize,
    pub(super) distance: f32,
    pub(super) local_grab: [f32; 2],
    /// Where the hand asks for the panel; the panel drawn eases towards it.
    pub(super) target: RigidPose,
}

/// Where the panel goes with its grabbed point at `grab_world`. It looks at the
/// head from `lift` metres up its own +Y, which is how it opens in front of the
/// gaze, so taking hold of it does not tilt it.
pub(super) fn target(
    grab_world: Vec3,
    local_grab: [f32; 2],
    previous: RigidPose,
    head: RigidPose,
    lift: f32,
    min_head_distance: f32,
) -> RigidPose {
    let facing = geometry::add(
        previous.position,
        geometry::rotate(previous.orientation, [0.0, lift, 0.0]),
    );
    let orientation =
        geometry::screen_facing_head_with_roll(facing, head).unwrap_or(previous.orientation);
    let mut position = geometry::sub(
        grab_world,
        geometry::rotate(orientation, [local_grab[0], local_grab[1], 0.0]),
    );
    // Never through the viewer's head.
    let from_head = geometry::sub(position, head.position);
    if geometry::length(from_head) < min_head_distance {
        let away = geometry::normalize(from_head)
            .or_else(|| geometry::normalize(geometry::sub(previous.position, head.position)))
            .unwrap_or([0.0, 0.0, -1.0]);
        position = geometry::add(head.position, geometry::scale(away, min_head_distance));
    }
    RigidPose {
        position,
        orientation,
    }
}

/// One frame of `current` going towards `target`, at any frame rate.
pub(super) fn ease(current: RigidPose, target: RigidPose, dt: f32) -> RigidPose {
    let share = |tau: f32| 1.0 - (-dt.clamp(0.0, 0.1) / tau).exp();
    let travel = share(MOVE_TAU_S);
    let position = geometry::add(
        current.position,
        geometry::scale(geometry::sub(target.position, current.position), travel),
    );
    // The short way round: q and -q are the same turn.
    let sign = dot(current.orientation, target.orientation).signum();
    let turn = share(TURN_TAU_S);
    let orientation = geometry::normalize_quat(core::array::from_fn(|i| {
        current.orientation[i] + (sign * target.orientation[i] - current.orientation[i]) * turn
    }));
    RigidPose {
        position,
        orientation,
    }
}

/// `current` is as good as `target`.
pub(super) fn arrived(current: RigidPose, target: RigidPose) -> bool {
    geometry::length(geometry::sub(target.position, current.position)) < ARRIVED_M
        && dot(current.orientation, target.orientation).abs() > ARRIVED_DOT
}

fn dot(a: [f32; 4], b: [f32; 4]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIFT: f32 = 0.12;
    const BAR: [f32; 2] = [0.0, -0.31];

    fn head() -> RigidPose {
        RigidPose::IDENTITY
    }

    fn bar_of(pose: RigidPose) -> Vec3 {
        geometry::add(
            pose.position,
            geometry::rotate(pose.orientation, [BAR[0], BAR[1], 0.0]),
        )
    }

    #[test]
    fn taking_hold_of_the_open_menu_does_not_move_or_tilt_it() {
        let open = geometry::place_in_gaze(head(), 1.1, LIFT);
        let held = target(bar_of(open), BAR, open, head(), LIFT, 0.35);
        assert!(arrived(open, held), "{open:?} {held:?}");
    }

    #[test]
    fn a_carried_menu_tilts_for_its_own_height_not_the_bars() {
        let mut pose = geometry::place_in_gaze(head(), 1.1, LIFT);
        for _ in 0..20 {
            pose = target(bar_of(pose), BAR, pose, head(), LIFT, 0.35);
        }
        let normal = geometry::rotate(pose.orientation, [0.0, 0.0, 1.0]);
        assert!(normal[1].abs() < 0.01, "level in front: {normal:?}");
    }

    #[test]
    fn it_eases_the_same_at_any_frame_rate_and_arrives() {
        let from = geometry::place_in_gaze(head(), 1.1, LIFT);
        let mut to = from;
        to.position[0] += 0.5;
        to.orientation = geometry::yaw_rotation(0.6).map(|v| -v);
        let run = |hz: u16| (0..hz / 6).fold(from, |pose, _| ease(pose, to, 1.0 / f32::from(hz)));
        assert!((run(72).position[0] - run(120).position[0]).abs() < 0.005);
        let first = ease(from, to, 1.0 / 72.0);
        assert!(
            first.position[0] > 0.0 && first.position[0] < 0.1,
            "no jump"
        );
        let settled = (0..144).fold(from, |pose, _| ease(pose, to, 1.0 / 72.0));
        assert!(arrived(settled, to));
    }

    #[test]
    fn it_never_goes_through_the_head() {
        let open = geometry::place_in_gaze(head(), 1.1, LIFT);
        let held = target([0.0, -0.31, 0.0], BAR, open, head(), LIFT, 0.35);
        assert!(geometry::length(held.position) >= 0.35 - 1e-4);
    }
}
