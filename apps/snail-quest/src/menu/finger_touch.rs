//! Touching a flat UI with a bare fingertip, like a phone screen.
//!
//! The index tip of a tracked hand hovers a surface when it is just in front
//! of it and presses when it reaches it. It becomes a short virtual laser
//! straight down onto the surface plus a trigger, so the UI behind it (the
//! watch) needs no second input path: hover, taps, drags and swipes work as
//! with a controller laser.
//!
//! A press only starts from the front: a finger that reaches the surface from
//! the side or through it (the watch wrist moving under it) does nothing.

use snail_core::HandTrackingHand;
use snail_openxr_client::RigidPose;

use super::geometry::{self, Vec3};

/// OpenXR `XR_HAND_JOINT_INDEX_TIP_EXT`.
const INDEX_TIP: usize = 10;

/// In front of the surface closer than this, the finger hovers it.
const HOVER_M: f32 = 0.04;
/// A hovering finger leaves past this.
const HOVER_OUT_M: f32 = 0.05;
/// The finger presses within this of the surface: the tip joint sits in
/// the middle of the fingertip, so the pad is already on the face.
const PRESS_M: f32 = 0.015;
/// A press ends when the finger lifts past this.
const RELEASE_M: f32 = 0.025;
/// How far a finger may sink through the surface and still hold it.
const SINK_M: f32 = 0.04;
/// Sideways slack around the surface while hovering or pressing.
const EDGE_M: f32 = 0.01;
/// The virtual laser starts this far in front of the surface.
const RAY_LIFT_M: f32 = 0.1;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    #[default]
    Away,
    Hover,
    Pressed,
}

/// The finger as a laser: aim at the touched point and the trigger.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Touch {
    pub(crate) aim: RigidPose,
    pub(crate) trigger: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct FingerTouch {
    state: State,
}

impl FingerTouch {
    /// Feeds one frame: the fingertip (`None` while it is not tracked) and
    /// the surface (`+Z` out of its face, `size` in metres around its centre).
    pub(crate) fn update(
        &mut self,
        tip: Option<Vec3>,
        surface: RigidPose,
        size: [f32; 2],
    ) -> Option<Touch> {
        let Some(tip) = tip else {
            self.state = State::Away;
            return None;
        };
        let offset = geometry::sub(tip, surface.position);
        let axis = |v| geometry::rotate(surface.orientation, v);
        let normal = axis([0.0, 0.0, 1.0]);
        let local = [
            geometry::dot(offset, axis([1.0, 0.0, 0.0])),
            geometry::dot(offset, axis([0.0, 1.0, 0.0])),
        ];
        let depth = geometry::dot(offset, normal);
        let over =
            local[0].abs() <= size[0] * 0.5 + EDGE_M && local[1].abs() <= size[1] * 0.5 + EDGE_M;
        self.state = match self.state {
            _ if !over || depth < -SINK_M => State::Away,
            State::Away if depth > PRESS_M && depth <= HOVER_M => State::Hover,
            State::Away => State::Away,
            State::Hover if depth > HOVER_OUT_M => State::Away,
            State::Hover if depth <= PRESS_M => State::Pressed,
            State::Hover => State::Hover,
            State::Pressed if depth > RELEASE_M => State::Hover,
            State::Pressed => State::Pressed,
        };
        if self.state == State::Away {
            return None;
        }
        let on_surface = geometry::sub(tip, geometry::scale(normal, depth));
        Some(Touch {
            aim: RigidPose {
                position: geometry::add(on_surface, geometry::scale(normal, RAY_LIFT_M)),
                orientation: surface.orientation,
            },
            trigger: if self.state == State::Pressed {
                1.0
            } else {
                0.0
            },
        })
    }
}

/// World position of the index fingertip of a tracked hand.
pub(crate) fn index_tip(hand: &HandTrackingHand) -> Option<Vec3> {
    if hand.valid_joint_mask & (1 << INDEX_TIP) == 0 {
        return None;
    }
    let (local, _) = hand.joints[INDEX_TIP].decode();
    Some(geometry::add(
        hand.wrist_position,
        geometry::rotate(hand.wrist_orientation, local),
    ))
}

#[cfg(test)]
mod tests {
    use snail_core::{CompactHandJoint, HAND_FLAG_TRACKED};

    use super::*;

    const SIZE: [f32; 2] = [0.1, 0.06];

    /// A surface facing +X (turned a quarter about Y) to keep the axes honest.
    fn surface() -> RigidPose {
        RigidPose {
            position: [0.2, 1.1, -0.3],
            orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
        }
    }

    /// The point `along` the surface's own X and `depth` in front of it.
    fn at(along: f32, depth: f32) -> Vec3 {
        let surface = surface();
        geometry::add(
            surface.position,
            geometry::rotate(surface.orientation, [along, 0.0, depth]),
        )
    }

    fn feed(touch: &mut FingerTouch, tip: Vec3) -> Option<Touch> {
        touch.update(Some(tip), surface(), SIZE)
    }

    fn hit(touch: Touch) -> geometry::QuadHit {
        let direction = geometry::rotate(touch.aim.orientation, [0.0, 0.0, -1.0]);
        geometry::ray_hit_quad(touch.aim.position, direction, surface(), SIZE).unwrap()
    }

    #[test]
    fn a_finger_hovers_then_presses_then_lifts_like_a_phone() {
        let mut touch = FingerTouch::default();
        assert_eq!(feed(&mut touch, at(0.02, 0.08)), None, "too far");
        let hover = feed(&mut touch, at(0.02, 0.03)).unwrap();
        assert_eq!(hover.trigger, 0.0);
        let point = hit(hover);
        assert!(point.inside && (point.local[0] - 0.02).abs() < 1e-4);
        assert_eq!(feed(&mut touch, at(0.02, 0.02)).unwrap().trigger, 0.0);
        assert_eq!(feed(&mut touch, at(0.02, 0.012)).unwrap().trigger, 1.0);
        // Sinking into it and sliding along it keeps the press (drags).
        let dragged = feed(&mut touch, at(-0.03, -0.02)).unwrap();
        assert_eq!(dragged.trigger, 1.0);
        assert!((hit(dragged).local[0] + 0.03).abs() < 1e-4);
        assert_eq!(feed(&mut touch, at(-0.03, 0.02)).unwrap().trigger, 1.0);
        assert_eq!(feed(&mut touch, at(-0.03, 0.03)).unwrap().trigger, 0.0);
        assert_eq!(feed(&mut touch, at(-0.03, 0.06)), None);
    }

    #[test]
    fn a_finger_from_behind_or_the_side_never_presses() {
        let mut touch = FingerTouch::default();
        assert_eq!(feed(&mut touch, at(0.0, -0.01)), None);
        assert_eq!(feed(&mut touch, at(0.0, 0.003)), None, "came through it");
        assert_eq!(feed(&mut touch, at(0.0, 0.003)), None, "and stays there");
        let mut touch = FingerTouch::default();
        assert_eq!(feed(&mut touch, at(0.2, 0.003)), None, "beside it");
        assert_eq!(
            feed(&mut touch, at(0.0, 0.003)),
            None,
            "slid in at the surface"
        );
        // Lifting off and coming back from the front works.
        assert!(feed(&mut touch, at(0.0, 0.03)).is_some());
        assert_eq!(feed(&mut touch, at(0.0, 0.003)).unwrap().trigger, 1.0);
        // Losing the finger lets go.
        assert_eq!(touch.update(None, surface(), SIZE), None);
        assert_eq!(feed(&mut touch, at(0.0, 0.003)), None);
    }

    #[test]
    fn the_index_tip_is_placed_from_the_wrist() {
        let mut hand = HandTrackingHand {
            flags: HAND_FLAG_TRACKED,
            wrist_position: [0.0, 1.0, 0.0],
            wrist_orientation: geometry::yaw_rotation(core::f32::consts::FRAC_PI_2),
            ..HandTrackingHand::default()
        };
        assert_eq!(index_tip(&hand), None, "not located");
        hand.joints[INDEX_TIP] =
            CompactHandJoint::encode([0.0, 0.0, -0.17], [0.0, 0.0, 0.0, 1.0]).unwrap();
        hand.valid_joint_mask = 1 << INDEX_TIP;
        let tip = index_tip(&hand).unwrap();
        // Fingers along the wrist's -Z, turned to point at -X.
        assert!(geometry::length(geometry::sub(tip, [-0.17, 1.0, 0.0])) < 1e-3);
    }
}
