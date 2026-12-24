//! Virtual Xbox 360 gamepad injection via Linux `/dev/uinput` (`GAMEPAD_V1`).
//!
//! Creates a USB Xbox 360 controller (`045e:028e`, `"SnailXR Virtual Xbox 360 Pad"`)
//! lazily on the first non-neutral gamepad input so users never see a phantom
//! controller when they are not using Gamepad Mode or a Bluetooth pad.

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::fd::AsRawFd;
use std::os::unix::fs::OpenOptionsExt;

use snail_protocol::{
    GamepadState, GAMEPAD_BTN_A, GAMEPAD_BTN_B, GAMEPAD_BTN_BACK, GAMEPAD_BTN_DPAD_DOWN,
    GAMEPAD_BTN_DPAD_LEFT, GAMEPAD_BTN_DPAD_RIGHT, GAMEPAD_BTN_DPAD_UP, GAMEPAD_BTN_GUIDE,
    GAMEPAD_BTN_L3, GAMEPAD_BTN_LB, GAMEPAD_BTN_R3, GAMEPAD_BTN_RB, GAMEPAD_BTN_START,
    GAMEPAD_BTN_X, GAMEPAD_BTN_Y,
};

use crate::uinput_pointer::{
    ioctl_int, make_event, write_events, InputEvent, InputId, UinputUserDev, ABS_CNT, EV_ABS,
    EV_KEY, EV_SYN, SYN_REPORT, UINPUT_MAX_NAME_SIZE, UI_DEV_CREATE, UI_DEV_DESTROY, UI_SET_ABSBIT,
    UI_SET_EVBIT, UI_SET_KEYBIT,
};

const BUS_USB: u16 = 0x03;
const XBOX360_VENDOR: u16 = 0x045e;
const XBOX360_PRODUCT: u16 = 0x028e;
const XBOX360_VERSION: u16 = 0x0110;

const BTN_SOUTH: u16 = 0x130;
const BTN_EAST: u16 = 0x131;
const BTN_NORTH: u16 = 0x133;
const BTN_WEST: u16 = 0x134;
const BTN_TL: u16 = 0x136;
const BTN_TR: u16 = 0x137;
const BTN_SELECT: u16 = 0x13a;
const BTN_START: u16 = 0x13b;
const BTN_MODE: u16 = 0x13c;
const BTN_THUMBL: u16 = 0x13d;
const BTN_THUMBR: u16 = 0x13e;

const ABS_X: u16 = 0x00;
const ABS_Y: u16 = 0x01;
const ABS_Z: u16 = 0x02;
const ABS_RX: u16 = 0x03;
const ABS_RY: u16 = 0x04;
const ABS_RZ: u16 = 0x05;
const ABS_HAT0X: u16 = 0x10;
const ABS_HAT0Y: u16 = 0x11;

const BUTTON_MAP: [(u16, u16); 11] = [
    (GAMEPAD_BTN_A, BTN_SOUTH),
    (GAMEPAD_BTN_B, BTN_EAST),
    (GAMEPAD_BTN_X, BTN_NORTH),
    (GAMEPAD_BTN_Y, BTN_WEST),
    (GAMEPAD_BTN_LB, BTN_TL),
    (GAMEPAD_BTN_RB, BTN_TR),
    (GAMEPAD_BTN_BACK, BTN_SELECT),
    (GAMEPAD_BTN_START, BTN_START),
    (GAMEPAD_BTN_GUIDE, BTN_MODE),
    (GAMEPAD_BTN_L3, BTN_THUMBL),
    (GAMEPAD_BTN_R3, BTN_THUMBR),
];

enum Backend {
    Unopened,
    Active(File),
    Disabled,
}

/// Session-scoped Linux `uinput` virtual Xbox 360 gamepad.
pub struct VirtualGamepad {
    backend: Backend,
    last: GamepadState,
}

fn hat_axis(neg_pressed: bool, pos_pressed: bool) -> i32 {
    i32::from(pos_pressed) - i32::from(neg_pressed)
}

/// Computes the minimal evdev event diff between `prev` and `next` (with trailing `SYN_REPORT`).
fn diff_events(prev: &GamepadState, next: &GamepadState) -> Vec<InputEvent> {
    let mut events = Vec::new();
    let changed_buttons = prev.buttons ^ next.buttons;
    for (mask, code) in BUTTON_MAP {
        if changed_buttons & mask != 0 {
            events.push(make_event(
                EV_KEY,
                code,
                i32::from(next.buttons & mask != 0),
            ));
        }
    }

    let prev_hx = hat_axis(
        prev.buttons & GAMEPAD_BTN_DPAD_LEFT != 0,
        prev.buttons & GAMEPAD_BTN_DPAD_RIGHT != 0,
    );
    let next_hx = hat_axis(
        next.buttons & GAMEPAD_BTN_DPAD_LEFT != 0,
        next.buttons & GAMEPAD_BTN_DPAD_RIGHT != 0,
    );
    if prev_hx != next_hx {
        events.push(make_event(EV_ABS, ABS_HAT0X, next_hx));
    }

    let prev_hy = hat_axis(
        prev.buttons & GAMEPAD_BTN_DPAD_UP != 0,
        prev.buttons & GAMEPAD_BTN_DPAD_DOWN != 0,
    );
    let next_hy = hat_axis(
        next.buttons & GAMEPAD_BTN_DPAD_UP != 0,
        next.buttons & GAMEPAD_BTN_DPAD_DOWN != 0,
    );
    if prev_hy != next_hy {
        events.push(make_event(EV_ABS, ABS_HAT0Y, next_hy));
    }

    if prev.lt != next.lt {
        events.push(make_event(EV_ABS, ABS_Z, i32::from(next.lt)));
    }
    if prev.rt != next.rt {
        events.push(make_event(EV_ABS, ABS_RZ, i32::from(next.rt)));
    }
    if prev.lx != next.lx {
        events.push(make_event(EV_ABS, ABS_X, i32::from(next.lx)));
    }
    if prev.ly != next.ly {
        events.push(make_event(EV_ABS, ABS_Y, i32::from(next.ly)));
    }
    if prev.rx != next.rx {
        events.push(make_event(EV_ABS, ABS_RX, i32::from(next.rx)));
    }
    if prev.ry != next.ry {
        events.push(make_event(EV_ABS, ABS_RY, i32::from(next.ry)));
    }

    if !events.is_empty() {
        events.push(make_event(EV_SYN, SYN_REPORT, 0));
    }
    events
}

impl VirtualGamepad {
    /// Creates an unopened handle; `/dev/uinput` is only opened on first non-neutral input.
    pub fn lazy() -> Self {
        Self {
            backend: Backend::Unopened,
            last: GamepadState::default(),
        }
    }

    /// Applies the newest gamepad state, emitting only changed buttons/axes.
    pub fn apply(&mut self, state: GamepadState) {
        if matches!(self.backend, Backend::Unopened) && state.is_neutral() {
            return;
        }
        if matches!(self.backend, Backend::Disabled) {
            return;
        }
        let events = diff_events(&self.last, &state);
        if events.is_empty() {
            self.last = state;
            return;
        }
        let Some(file) = self.ensure_open() else {
            return;
        };
        if write_events(file, &events).is_ok() {
            self.last = state;
        } else {
            self.backend = Backend::Disabled;
        }
    }

    /// Resets all buttons, triggers, and thumbsticks to neutral if the device is active.
    pub fn release_all(&mut self) {
        if matches!(self.backend, Backend::Active(_)) && !self.last.is_neutral() {
            self.apply(GamepadState::default());
        }
    }

    fn ensure_open(&mut self) -> Option<&mut File> {
        if matches!(self.backend, Backend::Unopened) {
            match open_uinput_gamepad() {
                Ok(file) => {
                    eprintln!("snail-server: virtual Xbox 360 gamepad ready (/dev/uinput)");
                    self.backend = Backend::Active(file);
                }
                Err(error) => {
                    eprintln!(
                        "snail-server: virtual Xbox 360 gamepad disabled (/dev/uinput: {error})"
                    );
                    self.backend = Backend::Disabled;
                }
            }
        }
        match &mut self.backend {
            Backend::Active(file) => Some(file),
            Backend::Unopened | Backend::Disabled => None,
        }
    }
}

impl Drop for VirtualGamepad {
    fn drop(&mut self) {
        self.release_all();
        if let Backend::Active(file) = &self.backend {
            // SAFETY: valid uinput fd created via UI_DEV_CREATE.
            unsafe {
                let _ = libc::ioctl(file.as_raw_fd(), UI_DEV_DESTROY);
            }
        }
    }
}

fn open_uinput_gamepad() -> io::Result<File> {
    let mut file = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open("/dev/uinput")?;
    let fd = file.as_raw_fd();

    ioctl_int(fd, UI_SET_EVBIT, i32::from(EV_KEY))?;
    for &(_, code) in &BUTTON_MAP {
        ioctl_int(fd, UI_SET_KEYBIT, i32::from(code))?;
    }

    ioctl_int(fd, UI_SET_EVBIT, i32::from(EV_ABS))?;
    for code in [
        ABS_X, ABS_Y, ABS_Z, ABS_RX, ABS_RY, ABS_RZ, ABS_HAT0X, ABS_HAT0Y,
    ] {
        ioctl_int(fd, UI_SET_ABSBIT, i32::from(code))?;
    }

    let mut name = [0_u8; UINPUT_MAX_NAME_SIZE];
    let label = b"SnailXR Virtual Xbox 360 Pad";
    name[..label.len()].copy_from_slice(label);

    let mut absmin = [0_i32; ABS_CNT];
    let mut absmax = [0_i32; ABS_CNT];
    let mut absfuzz = [0_i32; ABS_CNT];
    let mut absflat = [0_i32; ABS_CNT];

    for axis in [ABS_X, ABS_Y, ABS_RX, ABS_RY] {
        let i = usize::from(axis);
        absmin[i] = -32_768;
        absmax[i] = 32_767;
        absfuzz[i] = 16;
        absflat[i] = 128;
    }
    for trigger in [ABS_Z, ABS_RZ] {
        let i = usize::from(trigger);
        absmin[i] = 0;
        absmax[i] = 255;
    }
    for hat in [ABS_HAT0X, ABS_HAT0Y] {
        let i = usize::from(hat);
        absmin[i] = -1;
        absmax[i] = 1;
    }

    let dev = UinputUserDev {
        name,
        id: InputId {
            bustype: BUS_USB,
            vendor: XBOX360_VENDOR,
            product: XBOX360_PRODUCT,
            version: XBOX360_VERSION,
        },
        ff_effects_max: 0,
        absmax,
        absmin,
        absfuzz,
        absflat,
    };

    // SAFETY: `dev` is `#[repr(C)]` plain data valid for its exact struct size.
    let bytes = unsafe {
        std::slice::from_raw_parts(
            (&dev as *const UinputUserDev).cast::<u8>(),
            std::mem::size_of::<UinputUserDev>(),
        )
    };
    file.write_all(bytes)?;

    // SAFETY: `fd` is a valid uinput descriptor configured with UinputUserDev above.
    let rc = unsafe { libc::ioctl(fd, UI_DEV_CREATE) };
    if rc < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diff_events_emits_minimal_edges_and_hat_axes() {
        let neutral = GamepadState::default();
        assert!(diff_events(&neutral, &neutral).is_empty());

        let pressed = GamepadState {
            buttons: GAMEPAD_BTN_A
                | GAMEPAD_BTN_START
                | GAMEPAD_BTN_DPAD_RIGHT
                | GAMEPAD_BTN_DPAD_UP,
            lt: 120,
            rt: 255,
            lx: -16_000,
            ly: 8_000,
            rx: 0,
            ry: -32_768,
            ..GamepadState::default()
        };
        let evs = diff_events(&neutral, &pressed);
        assert_eq!(
            evs.last().map(|e| (e.type_, e.code)),
            Some((EV_SYN, SYN_REPORT))
        );
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_KEY, BTN_SOUTH, 1)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_KEY, BTN_START, 1)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_HAT0X, 1)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_HAT0Y, -1)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_Z, 120)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_RZ, 255)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_X, -16_000)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_Y, 8_000)));
        assert!(evs
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_RY, -32_768)));

        // Releasing everything clears every held control and centers hats/axes.
        let release = diff_events(&pressed, &neutral);
        assert!(release
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_KEY, BTN_SOUTH, 0)));
        assert!(release
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_HAT0X, 0)));
        assert!(release
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_HAT0Y, 0)));
        assert!(release
            .iter()
            .any(|e| (e.type_, e.code, e.value) == (EV_ABS, ABS_X, 0)));
    }
}
