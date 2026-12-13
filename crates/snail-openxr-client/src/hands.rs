//! Rules for bare hands versus physical controllers (`HAND_TRACKING_V1`).
//!
//! With the controllers put down the headset keeps a controller-like grip pose
//! alive through `khr/simple_controller`. Sending that to the PC as a
//! controller makes the game ignore the tracked hand: no buttons are ever
//! pressed, so the avatar hand stays open, and the pose is not the wrist pose.
//! While a hand is optical it is therefore not published as a controller.

use snail_core::{
    touch_plus_buttons, CompactHandJoint, ControllerInputSnapshot, HandTrackingHand,
    HAND_FLAG_PINCH_VALID, HAND_FLAG_TRACKED, HAND_JOINT_COUNT,
};

/// Analog pinch at which the matching click bit is set (same as the PC side).
const CLICK_AT: f32 = 0.8;
/// Small residual pinch readings on relaxed hands still count as open fingers.
const FREE_FINGERS_MAX_PINCH: u8 = 15;

/// Remembers per hand whether it replaced its controller.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct OpticalHands {
    optical: [bool; 2],
}

impl OpticalHands {
    /// `[left, right]` hands that are optical this frame.
    ///
    /// A hand becomes optical once its joints are located while no physical
    /// controller profile is bound, and stays so (even through short tracking
    /// losses) until a physical controller returns or `streaming` stops. If the
    /// joints are never located (no permission) the controller keeps flowing.
    pub(crate) fn update(
        &mut self,
        streaming: bool,
        physical: [bool; 2],
        located: [bool; 2],
    ) -> [bool; 2] {
        for hand in 0..2 {
            self.optical[hand] =
                streaming && !physical[hand] && (self.optical[hand] || located[hand]);
        }
        self.optical
    }
}

/// What a bare hand presses on the headset's own UI (laser, monitor, watch):
/// index pinch is the trigger and thumb-to-little-finger pinch is the grip,
/// the hand's way of grabbing the in-VR monitor.
///
/// The little finger only counts while it is closer to the thumb than the
/// index: a fist or an index pinch also brings the little finger near, and
/// must not grab. The stick stays centred, so a hand never resizes the
/// monitor or pushes it away.
pub(crate) fn pinch_input(hand: &HandTrackingHand) -> ControllerInputSnapshot {
    let mut input = ControllerInputSnapshot::ZERO;
    if hand.flags & HAND_FLAG_PINCH_VALID == 0 {
        return input;
    }
    let [index, _, _, little] = hand.pinch_strength;
    input.trigger = f32::from(index) / 255.0;
    if little > index {
        input.grip = f32::from(little) / 255.0;
    }
    for (value, click) in [
        (input.trigger, touch_plus_buttons::TRIGGER_CLICK),
        (input.grip, touch_plus_buttons::GRIP_CLICK),
    ] {
        if value >= CLICK_AT {
            input.buttons_pressed |= click as u16;
            input.buttons_touched |= click as u16;
        }
    }
    input
}

/// Fingers of one hand as the game last saw them while the hand was free.
/// Joints are wrist-local, so the frozen fingers still follow the live wrist.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) struct FreeFingers(Option<([CompactHandJoint; HAND_JOINT_COUNT], u32)>);

/// Removes the pinches of a hand the headset UI is using, so one pinch never
/// also clicks in the game.
///
/// A game that reads the hand skeleton (VRChat with an optical hand profile)
/// detects the pinch from the fingers themselves, so while the UI holds the
/// hand its fingers are frozen at the last open pose the game saw (`free`):
/// the wrist keeps moving, the pinch never reaches the game.
///
/// `local` is what the UI was fed and `forwarded` what it let through;
/// `claimed` is set by a gesture that owns the hand.
pub(crate) fn withhold_pinch(
    hand: &mut HandTrackingHand,
    local: Option<ControllerInputSnapshot>,
    forwarded: Option<ControllerInputSnapshot>,
    claimed: bool,
    free: &mut FreeFingers,
) {
    let held_back = local.is_some_and(|local| {
        let forwarded = forwarded.unwrap_or(ControllerInputSnapshot::ZERO);
        (local.trigger > 0.0 && forwarded.trigger == 0.0)
            || (local.grip > 0.0 && forwarded.grip == 0.0)
    });
    if claimed || held_back {
        hand.pinch_strength = [0; 4];
        hand.flags &= !HAND_FLAG_PINCH_VALID;
        if let Some((joints, mask)) = free.0 {
            hand.joints = joints;
            hand.valid_joint_mask = mask;
        }
    } else if (hand.flags & HAND_FLAG_TRACKED) != 0
        && hand.valid_joint_mask != 0
        && hand
            .pinch_strength
            .iter()
            .all(|&p| p <= FREE_FINGERS_MAX_PINCH)
    {
        // Only a tracked, open hand is worth freezing: never overwrite with
        // untracked zeroed joints, and tolerate small sensor noise on relaxed fingers.
        free.0 = Some((hand.joints, hand.valid_joint_mask));
    }
}

#[cfg(test)]
mod tests {
    use snail_core::HAND_FLAG_TRACKED;

    use super::*;

    fn hand(index: u8, little: u8) -> HandTrackingHand {
        HandTrackingHand {
            flags: HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID,
            pinch_strength: [index, 0, 0, little],
            ..HandTrackingHand::default()
        }
    }

    #[test]
    fn a_hand_replaces_its_controller_only_after_it_is_seen() {
        let mut hands = OpticalHands::default();
        // Controllers in the hands: never optical.
        assert_eq!(hands.update(true, [true; 2], [true; 2]), [false; 2]);
        // Put down, joints not located yet: the controller keeps flowing.
        assert_eq!(hands.update(true, [false; 2], [false; 2]), [false; 2]);
        assert_eq!(hands.update(true, [false; 2], [true, false]), [true, false]);
        // A short tracking loss does not bring the fake controller back.
        assert_eq!(hands.update(true, [false; 2], [false; 2]), [true, false]);
        // Picking the controller up ends it.
        assert_eq!(hands.update(true, [true, false], [true; 2]), [false, true]);
        // No hand stream to the PC: controllers as before.
        assert_eq!(hands.update(false, [false; 2], [true; 2]), [false; 2]);
    }

    #[test]
    fn index_pinch_is_the_trigger_and_little_finger_pinch_the_grip() {
        let input = pinch_input(&hand(0, 255));
        assert_eq!((input.trigger, input.grip), (0.0, 1.0));
        assert_eq!(input.buttons_pressed, touch_plus_buttons::GRIP_CLICK as u16);
        assert_eq!(input.thumbstick, [0.0; 2], "a hand never moves the stick");

        // An index pinch (or a fist) brings the little finger closer too: no grab.
        let input = pinch_input(&hand(255, 102));
        assert_eq!((input.trigger, input.grip), (1.0, 0.0));
        assert_eq!(
            input.buttons_pressed,
            touch_plus_buttons::TRIGGER_CLICK as u16
        );
        // The middle finger no longer grabs.
        let mut middle = hand(0, 0);
        middle.pinch_strength[1] = 255;
        assert_eq!(pinch_input(&middle).grip, 0.0);
        let mut no_pinch = hand(255, 255);
        no_pinch.flags = HAND_FLAG_TRACKED;
        assert_eq!(pinch_input(&no_pinch), ControllerInputSnapshot::ZERO);
    }

    #[test]
    fn a_pinch_used_by_the_ui_does_not_reach_the_game() {
        let local = pinch_input(&hand(255, 0));
        let mut passed = hand(255, 0);
        withhold_pinch(
            &mut passed,
            Some(local),
            Some(local),
            false,
            &mut FreeFingers::default(),
        );
        assert_eq!(passed, hand(255, 0));

        for (forwarded, claimed) in [(ControllerInputSnapshot::ZERO, false), (local, true)] {
            let mut held = hand(255, 0);
            let mut free = FreeFingers::default();
            withhold_pinch(&mut held, Some(local), Some(forwarded), claimed, &mut free);
            assert_eq!(held.pinch_strength, [0; 4]);
            assert_eq!(held.flags, HAND_FLAG_TRACKED);
        }
    }

    /// VRChat reads the pinch from the skeleton: while the UI holds the hand
    /// the game keeps seeing the last open fingers, with the live wrist.
    #[test]
    fn a_held_hand_shows_the_game_its_last_open_fingers() {
        let finger = |mm: i16| {
            let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
            joints[10].rel_pos_tenth_mm = [mm, 0, -1500];
            joints
        };
        let mut free = FreeFingers::default();
        let mut open = hand(0, 0);
        open.valid_joint_mask = 1 << 10;
        open.joints = finger(400);
        let idle = pinch_input(&open);
        withhold_pinch(&mut open, Some(idle), Some(idle), false, &mut free);
        assert_eq!(open.joints, finger(400), "a free hand is untouched");

        // An untracked frame never overwrites the saved open fingers.
        let mut untracked = HandTrackingHand::default();
        withhold_pinch(&mut untracked, None, None, false, &mut free);

        // Withholding input via `forwarded: None` also freezes the fingers.
        let mut swallowed = hand(255, 0);
        swallowed.joints = finger(50);
        let local_swallowed = pinch_input(&swallowed);
        withhold_pinch(
            &mut swallowed,
            Some(local_swallowed),
            None,
            false,
            &mut free,
        );
        assert_eq!(swallowed.pinch_strength, [0; 4]);
        assert_eq!(swallowed.joints, finger(400));

        for (index, little) in [(255, 0), (0, 255)] {
            let mut pinching = hand(index, little);
            pinching.joints = finger(50);
            pinching.wrist_position = [0.3, 1.2, -0.4];
            let local = pinch_input(&pinching);
            withhold_pinch(
                &mut pinching,
                Some(local),
                Some(ControllerInputSnapshot::ZERO),
                false,
                &mut free,
            );
            assert_eq!(
                pinching.joints,
                finger(400),
                "the game never sees the pinch"
            );
            assert_eq!(
                pinching.wrist_position,
                [0.3, 1.2, -0.4],
                "the wrist stays live"
            );
        }

        // A pinch the game is allowed to see is never stored as the open pose.
        let mut game_pinch = hand(255, 0);
        game_pinch.joints = finger(50);
        let local = pinch_input(&game_pinch);
        withhold_pinch(&mut game_pinch, Some(local), Some(local), false, &mut free);
        assert_eq!(game_pinch.joints, finger(50));
        let mut held = hand(255, 0);
        withhold_pinch(&mut held, Some(local), None, true, &mut free);
        assert_eq!(held.joints, finger(400));
    }
}
