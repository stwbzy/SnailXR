//! Rules for bare hands versus physical controllers (`HAND_TRACKING_V1`).
//!
//! With the controllers put down the headset keeps a controller-like grip pose
//! alive through `khr/simple_controller`. Sending that to the PC as a
//! controller makes the game ignore the tracked hand: no buttons are ever
//! pressed, so the avatar hand stays open, and the pose is not the wrist pose.
//! While a hand is optical it is therefore not published as a controller.

use snail_core::{
    touch_plus_buttons, ControllerInputSnapshot, HandTrackingHand, HAND_FLAG_PINCH_VALID,
};

/// Analog pinch at which the matching click bit is set (same as the PC side).
const CLICK_AT: f32 = 0.8;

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
/// index pinch is the trigger and middle pinch is the grip.
pub(crate) fn pinch_input(hand: &HandTrackingHand) -> ControllerInputSnapshot {
    let mut input = ControllerInputSnapshot::ZERO;
    if hand.flags & HAND_FLAG_PINCH_VALID == 0 {
        return input;
    }
    input.trigger = f32::from(hand.pinch_strength[0]) / 255.0;
    input.grip = f32::from(hand.pinch_strength[1]) / 255.0;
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

/// Removes the pinches of a hand the headset UI is using, so one pinch never
/// also clicks in the game. Joints are untouched: the fingers still move.
///
/// `local` is what the UI was fed and `forwarded` what it let through;
/// `claimed` is set by a gesture that owns the hand.
pub(crate) fn withhold_pinch(
    hand: &mut HandTrackingHand,
    local: Option<ControllerInputSnapshot>,
    forwarded: Option<ControllerInputSnapshot>,
    claimed: bool,
) {
    let held_back = local.zip(forwarded).is_some_and(|(local, forwarded)| {
        (local.trigger > 0.0 && forwarded.trigger == 0.0)
            || (local.grip > 0.0 && forwarded.grip == 0.0)
    });
    if claimed || held_back {
        hand.pinch_strength = [0; 4];
        hand.flags &= !HAND_FLAG_PINCH_VALID;
    }
}

#[cfg(test)]
mod tests {
    use snail_core::HAND_FLAG_TRACKED;

    use super::*;

    fn hand(index: u8, middle: u8) -> HandTrackingHand {
        HandTrackingHand {
            flags: HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID,
            pinch_strength: [index, middle, 0, 0],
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
    fn index_pinch_is_the_trigger_and_middle_pinch_the_grip() {
        let input = pinch_input(&hand(255, 102));
        assert_eq!((input.trigger, input.grip), (1.0, 0.4));
        assert_eq!(
            input.buttons_pressed,
            touch_plus_buttons::TRIGGER_CLICK as u16
        );
        let mut no_pinch = hand(255, 255);
        no_pinch.flags = HAND_FLAG_TRACKED;
        assert_eq!(pinch_input(&no_pinch), ControllerInputSnapshot::ZERO);
    }

    #[test]
    fn a_pinch_used_by_the_ui_does_not_reach_the_game() {
        let local = pinch_input(&hand(255, 0));
        let mut passed = hand(255, 0);
        withhold_pinch(&mut passed, Some(local), Some(local), false);
        assert_eq!(passed, hand(255, 0));

        for (forwarded, claimed) in [(ControllerInputSnapshot::ZERO, false), (local, true)] {
            let mut held = hand(255, 0);
            withhold_pinch(&mut held, Some(local), Some(forwarded), claimed);
            assert_eq!(held.pinch_strength, [0; 4]);
            assert_eq!(held.flags, HAND_FLAG_TRACKED);
        }
    }
}
