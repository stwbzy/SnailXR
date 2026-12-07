//! Bare-hand gesture for the in-VR monitor: with the left palm turned to the
//! face, join thumb and index and hold briefly.
//!
//! The palm condition keeps ordinary left pinches (clicks) out of it. The
//! pinch has to *start* with the palm already facing the face, and fires once
//! until the fingers separate.

use snail_core::{HandTrackingHand, HAND_FLAG_PINCH_VALID};
use snail_openxr_client::RigidPose;

use super::geometry::{dot, length, rotate, sub};

/// Index pinch strength that starts the hold (tips about 3 cm apart).
const PINCH_ON: u8 = 184;
/// Strength under which the fingers count as separated.
const PINCH_OFF: u8 = 107;
/// How long the pinch is held before it fires.
pub(crate) const HOLD_NS: u64 = 300_000_000;
/// Cosine of the widest angle between the palm normal and the head (~49°).
const FACING_COS: f32 = 0.65;
/// Wrist to head distance in which the palm can be "shown" to the face.
const NEAR_M: f32 = 0.15;
const FAR_M: f32 = 0.85;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
enum State {
    /// Waiting for the fingers to separate before it can arm.
    #[default]
    NeedsRelease,
    /// Fired: the pinch stays claimed until the fingers separate.
    FiredHeld,
    Ready,
    Holding {
        since: u64,
    },
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct PinchUpdate {
    /// The gesture completed on this frame.
    pub(crate) fired: bool,
    /// This pinch belongs to the gesture: it must not click anything.
    pub(crate) claimed: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct MonitorPinch {
    state: State,
}

impl MonitorPinch {
    /// Feeds one frame of the left hand (`None` while it is not optical).
    pub(crate) fn update(
        &mut self,
        now_ns: u64,
        hand: Option<&HandTrackingHand>,
        head: Option<RigidPose>,
    ) -> PinchUpdate {
        let Some(hand) = hand.filter(|hand| hand.flags & HAND_FLAG_PINCH_VALID != 0) else {
            self.state = State::NeedsRelease;
            return PinchUpdate::default();
        };
        let pinch = hand.pinch_strength[0];
        let facing = head.is_some_and(|head| palm_faces_head(hand, head));
        let mut fired = false;
        self.state = if pinch <= PINCH_OFF {
            State::Ready
        } else {
            match self.state {
                State::Ready if pinch >= PINCH_ON && facing => State::Holding { since: now_ns },
                // Closed with the palm turned away: not this gesture.
                State::Ready if pinch >= PINCH_ON => State::NeedsRelease,
                State::Holding { since } if facing => {
                    if now_ns.saturating_sub(since) >= HOLD_NS {
                        fired = true;
                        State::FiredHeld
                    } else {
                        State::Holding { since }
                    }
                }
                State::Holding { .. } => State::NeedsRelease,
                state => state,
            }
        };
        let claimed = match self.state {
            State::Holding { .. } | State::FiredHeld => true,
            // Fingers closing in front of the face: hold the click back early.
            State::Ready | State::NeedsRelease => facing && pinch > PINCH_OFF,
        };
        PinchUpdate { fired, claimed }
    }
}

/// OpenXR hand joints have +Y out of the back of the hand, so the palm looks
/// along the wrist's -Y.
fn palm_faces_head(hand: &HandTrackingHand, head: RigidPose) -> bool {
    let normal = rotate(hand.wrist_orientation, [0.0, -1.0, 0.0]);
    let to_head = sub(head.position, hand.wrist_position);
    let distance = length(to_head);
    (NEAR_M..=FAR_M).contains(&distance) && dot(normal, to_head) / distance >= FACING_COS
}

#[cfg(test)]
mod tests {
    use snail_core::HAND_FLAG_TRACKED;

    use super::*;

    const HEAD: RigidPose = RigidPose {
        position: [0.0, 1.6, 0.0],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };
    const MS: u64 = 1_000_000;

    /// Left hand 40 cm in front of the head; `to_face` turns the palm (-Y)
    /// toward +Z, otherwise it looks away.
    fn hand(pinch: u8, to_face: bool) -> HandTrackingHand {
        let half = std::f32::consts::FRAC_PI_4;
        let angle = if to_face { -half } else { half };
        HandTrackingHand {
            flags: HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID,
            pinch_strength: [pinch, 0, 0, 0],
            wrist_position: [0.0, 1.6, -0.4],
            wrist_orientation: [angle.sin(), 0.0, 0.0, angle.cos()],
            ..HandTrackingHand::default()
        }
    }

    fn feed(gesture: &mut MonitorPinch, ms: u64, pinch: u8, to_face: bool) -> PinchUpdate {
        gesture.update(ms * MS, Some(&hand(pinch, to_face)), Some(HEAD))
    }

    #[test]
    fn a_held_pinch_with_the_palm_to_the_face_fires_once() {
        let mut gesture = MonitorPinch::default();
        assert_eq!(feed(&mut gesture, 0, 0, true), PinchUpdate::default());
        let closing = feed(&mut gesture, 10, 150, true);
        assert!(closing.claimed && !closing.fired);
        assert!(!feed(&mut gesture, 20, 255, true).fired);
        assert!(!feed(&mut gesture, 200, 255, true).fired);
        assert!(feed(&mut gesture, 320, 255, true).fired);
        let held = feed(&mut gesture, 900, 255, false);
        assert!(held.claimed && !held.fired, "still ours until released");
        assert!(!feed(&mut gesture, 910, 0, true).claimed);
        feed(&mut gesture, 920, 255, true);
        assert!(feed(&mut gesture, 1_300, 255, true).fired, "fires again");
    }

    #[test]
    fn a_short_pinch_or_a_palm_turned_away_does_nothing() {
        let mut gesture = MonitorPinch::default();
        feed(&mut gesture, 0, 0, true);
        feed(&mut gesture, 10, 255, true);
        feed(&mut gesture, 100, 0, true);
        assert!(!feed(&mut gesture, 500, 0, true).fired);

        // An ordinary click: palm away, left alone.
        feed(&mut gesture, 600, 255, false);
        assert_eq!(
            feed(&mut gesture, 1_200, 255, false),
            PinchUpdate::default()
        );
        // Turning the palm while already pinching does not arm it.
        assert!(!feed(&mut gesture, 2_000, 255, true).fired);
    }

    #[test]
    fn a_pinch_that_appears_closed_must_be_released_first() {
        let mut gesture = MonitorPinch::default();
        assert!(!feed(&mut gesture, 0, 255, true).fired);
        assert!(!feed(&mut gesture, 1_000, 255, true).fired);
        gesture.update(1_100 * MS, None, Some(HEAD));
        assert!(!feed(&mut gesture, 2_000, 255, true).fired);
    }

    #[test]
    fn the_hand_must_be_at_viewing_distance() {
        let mut far = hand(0, true);
        far.wrist_position = [0.0, 1.6, -1.2];
        assert!(!palm_faces_head(&far, HEAD));
        assert!(palm_faces_head(&hand(0, true), HEAD));
        assert!(!palm_faces_head(&hand(0, false), HEAD));
    }
}
