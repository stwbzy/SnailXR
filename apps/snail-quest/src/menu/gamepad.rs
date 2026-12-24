//! Quest Touch → Xbox 360 gamepad mapping («Modo mando»), Android Bluetooth
//! gamepad merging, and the L3 + R3 hold toggle combo (`GAMEPAD_V1`).
//!
//! Matches Meta Horizon OS's Gamepad Mode layout:
//! - Left: LS, L3, LT (trigger), LB (grip), X, Y, Menu → Back.
//! - Right: RS, R3, RT (trigger), RB (grip), A, B.
//! - Capacitive thumb-rest modifier (either hand):
//!   - Either thumbstick → D-Pad (zeros that analog stick axis)
//!   - A or Left Menu → Start
//!   - B → Guide (Xbox button)
//!   - X → Back

use snail_core::{touch_plus_buttons as btn, ControllerInputSnapshot};
use snail_openxr_client::AndroidGamepadSnapshot;
use snail_protocol::{
    GamepadState, GAMEPAD_BTN_A, GAMEPAD_BTN_B, GAMEPAD_BTN_BACK, GAMEPAD_BTN_DPAD_DOWN,
    GAMEPAD_BTN_DPAD_LEFT, GAMEPAD_BTN_DPAD_RIGHT, GAMEPAD_BTN_DPAD_UP, GAMEPAD_BTN_GUIDE,
    GAMEPAD_BTN_L3, GAMEPAD_BTN_LB, GAMEPAD_BTN_R3, GAMEPAD_BTN_RB, GAMEPAD_BTN_START,
    GAMEPAD_BTN_X, GAMEPAD_BTN_Y,
};

const STICK_DEADZONE: f32 = 0.08;
const DPAD_THRESHOLD: f32 = 0.45;
const GRIP_BUMPER_THRESHOLD: f32 = 0.55;
const TOGGLE_HOLD_S: f64 = 0.45;

fn stick_axis_to_i16(raw: f32) -> i16 {
    if !raw.is_finite() || raw.abs() < STICK_DEADZONE {
        return 0;
    }
    let v = raw.clamp(-1.0, 1.0);
    if v < 0.0 {
        (v * 32_768.0).round().clamp(-32_768.0, 0.0) as i16
    } else {
        (v * 32_767.0).round().clamp(0.0, 32_767.0) as i16
    }
}

fn trigger_to_u8(raw: f32) -> u8 {
    if !raw.is_finite() || raw < 0.02 {
        return 0;
    }
    (raw.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn stick_dpad_bits(x: f32, y: f32) -> u16 {
    let mut bits = 0_u16;
    if x <= -DPAD_THRESHOLD {
        bits |= GAMEPAD_BTN_DPAD_LEFT;
    } else if x >= DPAD_THRESHOLD {
        bits |= GAMEPAD_BTN_DPAD_RIGHT;
    }
    // OpenXR thumbstick Y is positive UP; Xbox/evdev DPAD_UP is negative Y on ABS_HAT0Y.
    if y >= DPAD_THRESHOLD {
        bits |= GAMEPAD_BTN_DPAD_UP;
    } else if y <= -DPAD_THRESHOLD {
        bits |= GAMEPAD_BTN_DPAD_DOWN;
    }
    bits
}

fn pressed(input: ControllerInputSnapshot, mask: u64) -> bool {
    u64::from(input.buttons_pressed) & mask != 0
}

fn touched(input: ControllerInputSnapshot, mask: u64) -> bool {
    u64::from(input.buttons_touched) & mask != 0
}

/// Converts Quest `[left, right]` Touch controller inputs into an Xbox 360 [`GamepadState`].
pub(crate) fn map_touch_to_gamepad(inputs: [Option<ControllerInputSnapshot>; 2]) -> GamepadState {
    let left = inputs[0].unwrap_or(ControllerInputSnapshot::ZERO);
    let right = inputs[1].unwrap_or(ControllerInputSnapshot::ZERO);
    let modifier = touched(left, btn::THUMBREST) || touched(right, btn::THUMBREST);

    let mut buttons = 0_u16;
    let lt = trigger_to_u8(left.trigger);
    let rt = trigger_to_u8(right.trigger);

    if left.grip >= GRIP_BUMPER_THRESHOLD || pressed(left, btn::GRIP_CLICK) {
        buttons |= GAMEPAD_BTN_LB;
    }
    if right.grip >= GRIP_BUMPER_THRESHOLD || pressed(right, btn::GRIP_CLICK) {
        buttons |= GAMEPAD_BTN_RB;
    }
    if pressed(left, btn::THUMBSTICK_CLICK) {
        buttons |= GAMEPAD_BTN_L3;
    }
    if pressed(right, btn::THUMBSTICK_CLICK) {
        buttons |= GAMEPAD_BTN_R3;
    }
    if pressed(left, btn::Y) {
        buttons |= GAMEPAD_BTN_Y;
    }

    let (mut lx, mut ly) = (
        stick_axis_to_i16(left.thumbstick[0]),
        stick_axis_to_i16(-left.thumbstick[1]),
    );
    let (mut rx, mut ry) = (
        stick_axis_to_i16(right.thumbstick[0]),
        stick_axis_to_i16(-right.thumbstick[1]),
    );

    if modifier {
        let l_dpad = stick_dpad_bits(left.thumbstick[0], left.thumbstick[1]);
        if l_dpad != 0 {
            buttons |= l_dpad;
            lx = 0;
            ly = 0;
        }
        let r_dpad = stick_dpad_bits(right.thumbstick[0], right.thumbstick[1]);
        if r_dpad != 0 {
            buttons |= r_dpad;
            rx = 0;
            ry = 0;
        }
        if pressed(right, btn::A) || pressed(left, btn::MENU) {
            buttons |= GAMEPAD_BTN_START;
        }
        if pressed(right, btn::B) {
            buttons |= GAMEPAD_BTN_GUIDE;
        }
        if pressed(left, btn::X) {
            buttons |= GAMEPAD_BTN_BACK;
        }
    } else {
        if pressed(right, btn::A) {
            buttons |= GAMEPAD_BTN_A;
        }
        if pressed(right, btn::B) {
            buttons |= GAMEPAD_BTN_B;
        }
        if pressed(left, btn::X) {
            buttons |= GAMEPAD_BTN_X;
        }
        if pressed(left, btn::MENU) {
            buttons |= GAMEPAD_BTN_BACK;
        }
    }

    GamepadState {
        sequence: snail_protocol::Sequence::new(0),
        buttons,
        lt,
        rt,
        lx,
        ly,
        rx,
        ry,
    }
}

/// Converts an Android Bluetooth/USB gamepad snapshot into a protocol [`GamepadState`].
pub(crate) fn from_android_snapshot(snap: AndroidGamepadSnapshot) -> GamepadState {
    GamepadState {
        sequence: snail_protocol::Sequence::new(0),
        buttons: snap.buttons & snail_protocol::GAMEPAD_BUTTONS_MASK,
        lt: snap.lt,
        rt: snap.rt,
        lx: snap.lx,
        ly: snap.ly,
        rx: snap.rx,
        ry: snap.ry,
    }
}

fn pick_axis(a: i16, b: i16) -> i16 {
    if a.unsigned_abs() >= b.unsigned_abs() {
        a
    } else {
        b
    }
}

/// Merges Touch Gamepad Mode and a physical Android Bluetooth/USB gamepad.
pub(crate) fn merge_gamepad(
    touch: Option<GamepadState>,
    android: Option<GamepadState>,
) -> Option<GamepadState> {
    match (touch, android) {
        (None, None) => None,
        (Some(t), None) => Some(t),
        (None, Some(a)) => Some(a),
        (Some(t), Some(a)) => Some(GamepadState {
            sequence: snail_protocol::Sequence::new(0),
            buttons: t.buttons | a.buttons,
            lt: t.lt.max(a.lt),
            rt: t.rt.max(a.rt),
            lx: pick_axis(t.lx, a.lx),
            ly: pick_axis(t.ly, a.ly),
            rx: pick_axis(t.rx, a.rx),
            ry: pick_axis(t.ry, a.ry),
        }),
    }
}

/// Detects holding both thumbstick clicks (`L3 + R3`) together for `0.45 s`.
/// Fires once per hold and re-arms only after at least one stick click is released.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct GamepadToggleCombo {
    held_since: Option<f64>,
    fired: bool,
}

impl GamepadToggleCombo {
    pub(crate) fn reset(&mut self) {
        self.held_since = None;
        self.fired = false;
    }

    pub(crate) fn update(&mut self, left_click: bool, right_click: bool, now: f64) -> bool {
        if !(left_click && right_click) {
            self.held_since = None;
            self.fired = false;
            return false;
        }
        if self.fired {
            return false;
        }
        let since = *self.held_since.get_or_insert(now);
        if now - since >= TOGGLE_HOLD_S {
            self.fired = true;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        pressed: u64,
        touched: u64,
        trigger: f32,
        grip: f32,
        stick: [f32; 2],
    ) -> ControllerInputSnapshot {
        ControllerInputSnapshot {
            buttons_pressed: pressed as u16,
            buttons_touched: touched as u16,
            trigger,
            grip,
            thumbstick: stick,
        }
    }

    #[test]
    fn normal_touch_mapping_covers_buttons_triggers_bumpers_and_inverted_y() {
        let left = snap(
            btn::X | btn::Y | btn::MENU | btn::THUMBSTICK_CLICK,
            0,
            0.5,
            0.8,
            [-1.0, 1.0],
        );
        let right = snap(
            btn::A | btn::B | btn::THUMBSTICK_CLICK,
            0,
            1.0,
            0.0,
            [0.5, -1.0],
        );
        let gp = map_touch_to_gamepad([Some(left), Some(right)]);
        let expected = GAMEPAD_BTN_A
            | GAMEPAD_BTN_B
            | GAMEPAD_BTN_X
            | GAMEPAD_BTN_Y
            | GAMEPAD_BTN_LB
            | GAMEPAD_BTN_BACK
            | GAMEPAD_BTN_L3
            | GAMEPAD_BTN_R3;
        assert_eq!(gp.buttons, expected);
        assert_eq!(gp.lt, 128);
        assert_eq!(gp.rt, 255);
        assert_eq!(gp.lx, -32_768);
        // OpenXR +1.0 up -> Linux evdev negative up.
        assert_eq!(gp.ly, -32_768);
        assert!(gp.rx > 16_000);
        assert_eq!(gp.ry, 32_767);
    }

    #[test]
    fn thumbrest_modifier_maps_dpad_start_guide_and_back() {
        let left = snap(btn::X, btn::THUMBREST, 0.0, 0.0, [-0.9, 0.0]);
        let right = snap(btn::A | btn::B, 0, 0.0, 0.0, [0.0, 0.8]);
        let gp = map_touch_to_gamepad([Some(left), Some(right)]);
        assert_eq!(
            gp.buttons,
            GAMEPAD_BTN_DPAD_LEFT
                | GAMEPAD_BTN_DPAD_UP
                | GAMEPAD_BTN_BACK
                | GAMEPAD_BTN_START
                | GAMEPAD_BTN_GUIDE
        );
        // Sticks used as D-pad are zeroed so analog doesn't fight the D-pad.
        assert_eq!((gp.lx, gp.ly, gp.rx, gp.ry), (0, 0, 0, 0));

        // Left Menu + modifier also triggers Start.
        let left_menu = snap(btn::MENU, btn::THUMBREST, 0.0, 0.0, [0.0, 0.0]);
        assert_eq!(
            map_touch_to_gamepad([Some(left_menu), None]).buttons,
            GAMEPAD_BTN_START
        );
    }

    #[test]
    fn deadzone_and_merge_prefer_stronger_axes() {
        let tiny = snap(0, 0, 0.01, 0.1, [0.05, -0.04]);
        assert!(map_touch_to_gamepad([Some(tiny), None]).is_neutral());

        let touch = GamepadState {
            buttons: GAMEPAD_BTN_A,
            lt: 80,
            lx: 4_000,
            rx: -20_000,
            ..GamepadState::default()
        };
        let android = GamepadState {
            buttons: GAMEPAD_BTN_DPAD_RIGHT,
            lt: 200,
            rt: 150,
            lx: -15_000,
            rx: 3_000,
            ..GamepadState::default()
        };
        let merged = merge_gamepad(Some(touch), Some(android)).unwrap();
        assert_eq!(merged.buttons, GAMEPAD_BTN_A | GAMEPAD_BTN_DPAD_RIGHT);
        assert_eq!((merged.lt, merged.rt), (200, 150));
        assert_eq!((merged.lx, merged.rx), (-15_000, -20_000));
    }

    #[test]
    fn l3_r3_combo_fires_once_per_hold_and_rearms_after_release() {
        let mut combo = GamepadToggleCombo::default();
        assert!(!combo.update(true, false, 0.0));
        assert!(!combo.update(true, true, 1.0));
        assert!(!combo.update(true, true, 1.40));
        assert!(combo.update(true, true, 1.46));
        // Still held: must not re-fire.
        assert!(!combo.update(true, true, 2.0));
        // Release one stick and hold again.
        assert!(!combo.update(true, false, 2.1));
        assert!(!combo.update(true, true, 2.2));
        assert!(combo.update(true, true, 2.66));
    }
}
