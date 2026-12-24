//! v0.7 desktop content, capture sources and pointer values (RFC-0006).

/// What a stream generation shows. Carried by `StreamStart` from v0.7.
///
/// Sessions negotiated below v0.7 can only express [`Self::Immersive`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum StreamContent {
    /// Stereo frames rendered by a VR application.
    Immersive,
    /// Mono frames of a desktop source (`DESKTOP_V1`).
    Desktop {
        /// Nonzero [`Source::id`] being shown.
        source_id: u32,
    },
}

/// Kind of a desktop capture source.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum SourceKind {
    /// A whole monitor.
    Monitor = 0,
    /// One application window.
    Window = 1,
}

impl SourceKind {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Monitor),
            1 => Some(Self::Window),
            _ => None,
        }
    }
}

/// One desktop source listed in a `SourceList`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Source<'a> {
    /// Nonzero ID. Window IDs are only valid during the current session.
    pub id: u32,
    /// Monitor or window.
    pub kind: SourceKind,
    /// Width in pixels (nonzero).
    pub width: u32,
    /// Height in pixels (nonzero).
    pub height: u32,
    /// Refresh rate in millihertz, or `0` when unknown.
    pub refresh_millihz: u32,
    /// UTF-8 display name, `1..=`[`crate::MAX_SOURCE_NAME_BYTES`] bytes.
    pub name: &'a str,
}

/// Pointer button carried by `PointerButton`.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum PointerButtonId {
    /// Primary button.
    Left = 0,
    /// Secondary button.
    Right = 1,
    /// Middle button or wheel click.
    Middle = 2,
}

impl PointerButtonId {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Left),
            1 => Some(Self::Right),
            2 => Some(Self::Middle),
            _ => None,
        }
    }
}

/// Whether a `KEYBOARD_V1` server injects Linux evdev key `code` (RFC-0009).
///
/// Covers a full US QWERTY keyboard: letters, digits, punctuation, F1–F12,
/// modifiers, navigation and editing keys. Power, sleep, media, keypad and
/// vendor keys are never injected, whatever a headset sends.
pub const fn keyboard_v1_key_allowed(code: u16) -> bool {
    matches!(
        code,
        // ESC, digits, punctuation, letters, BACKSPACE, TAB, ENTER, LEFTCTRL,
        // LEFTSHIFT, RIGHTSHIFT (KEY_KPASTERISK = 55 excluded).
        1..=54
        // LEFTALT, SPACE, CAPSLOCK, F1..F10.
        | 56..=68
        // 102ND: the extra `< >` key of ISO (Spanish, Latin American) layouts.
        | 86
        // F11, F12.
        | 87 | 88
        // RIGHTCTRL, SYSRQ (Print Screen), RIGHTALT.
        | 97 | 99 | 100
        // HOME, UP, PAGEUP, LEFT, RIGHT, END, DOWN, PAGEDOWN, INSERT, DELETE.
        | 102..=111
        // LEFTMETA, RIGHTMETA.
        | 125 | 126
        // F13, F14.
        | 183 | 184
    )
}

/// Host keyboard layout a headset can ask a `KEYBOARD_V1` server to apply to
/// its virtual keyboard (RFC-0009 §2.1).
///
/// The request travels as a `KeyEvent` press with a reserved code above every
/// real key. A server that predates it drops the code with its allow-list, so
/// no protocol bump is needed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum HostKeyboardLayout {
    /// XKB `us`.
    Us,
    /// XKB `es` (Spain).
    Es,
    /// XKB `latam` (Latin America).
    Latam,
}

impl HostKeyboardLayout {
    /// Reserved `KeyEvent` code that selects this layout.
    pub const fn select_code(self) -> u16 {
        match self {
            Self::Us => 0x2f0,
            Self::Es => 0x2f1,
            Self::Latam => 0x2f2,
        }
    }

    /// The layout selected by `code`, if it is one of the reserved codes.
    pub const fn from_select_code(code: u16) -> Option<Self> {
        match code {
            0x2f0 => Some(Self::Us),
            0x2f1 => Some(Self::Es),
            0x2f2 => Some(Self::Latam),
            _ => None,
        }
    }

    /// XKB layout name.
    pub const fn xkb_name(self) -> &'static str {
        match self {
            Self::Us => "us",
            Self::Es => "es",
            Self::Latam => "latam",
        }
    }
}

/// Highest workspace a headset can ask the PC to switch to.
pub const MAX_WORKSPACE_SELECT: u16 = 16;

const WORKSPACE_SELECT_BASE: u16 = 0x2d0;

/// Reserved `KeyEvent` code asking the PC to switch to workspace `id`
/// (`1..=MAX_WORKSPACE_SELECT`), like [`HostKeyboardLayout::select_code`]: a
/// server that predates it drops the code with its key allow-list.
pub const fn workspace_select_code(id: u16) -> Option<u16> {
    if id >= 1 && id <= MAX_WORKSPACE_SELECT {
        Some(WORKSPACE_SELECT_BASE + id - 1)
    } else {
        None
    }
}

/// The workspace selected by `code`, if it is one of the reserved codes.
pub const fn workspace_from_select_code(code: u16) -> Option<u16> {
    if code >= WORKSPACE_SELECT_BASE && code < WORKSPACE_SELECT_BASE + MAX_WORKSPACE_SELECT {
        Some(code - WORKSPACE_SELECT_BASE + 1)
    } else {
        None
    }
}

/// Most workspaces one [`WorkspaceList`] carries; ids are `1..=MAX_WORKSPACES`.
pub const MAX_WORKSPACES: usize = MAX_WORKSPACE_SELECT as usize;

/// [`WorkspaceEntry::flags`]: shown on some monitor.
pub const WORKSPACE_FLAG_VISIBLE: u8 = 1 << 0;
/// [`WorkspaceEntry::flags`]: shown on the focused monitor (at most one entry).
pub const WORKSPACE_FLAG_FOCUSED: u8 = 1 << 1;

/// One PC workspace in a [`WorkspaceList`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct WorkspaceEntry {
    /// Workspace number, `1..=MAX_WORKSPACES`.
    pub id: u8,
    /// Open windows, saturated at 255.
    pub windows: u8,
    /// [`WORKSPACE_FLAG_VISIBLE`] and [`WORKSPACE_FLAG_FOCUSED`].
    pub flags: u8,
}

/// The PC's numbered workspaces that hold windows or are shown
/// (`v0.23`, `WORKSPACES_V1`).
///
/// Sent when the list changes. The headset switches with
/// [`workspace_select_code`]. An empty list means the PC cannot switch.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct WorkspaceList {
    /// Reliable-control sequence number.
    pub sequence: crate::Sequence,
    /// Used entries of `entries`, `0..=MAX_WORKSPACES`.
    pub count: u8,
    /// Strictly ascending ids; unused slots are zero.
    pub entries: [WorkspaceEntry; MAX_WORKSPACES],
}

impl WorkspaceList {
    /// The listed workspaces.
    pub fn workspaces(&self) -> &[WorkspaceEntry] {
        &self.entries[..usize::from(self.count).min(MAX_WORKSPACES)]
    }
}

/// Exact payload length in bytes of [`GamepadState`] (`GAMEPAD_V1`).
pub const GAMEPAD_STATE_LEN: usize = 16;

/// [`GamepadState::buttons`] bitmask constants (Xbox 360 layout).
pub const GAMEPAD_BTN_A: u16 = 1 << 0;
pub const GAMEPAD_BTN_B: u16 = 1 << 1;
pub const GAMEPAD_BTN_X: u16 = 1 << 2;
pub const GAMEPAD_BTN_Y: u16 = 1 << 3;
pub const GAMEPAD_BTN_LB: u16 = 1 << 4;
pub const GAMEPAD_BTN_RB: u16 = 1 << 5;
pub const GAMEPAD_BTN_BACK: u16 = 1 << 6;
pub const GAMEPAD_BTN_START: u16 = 1 << 7;
pub const GAMEPAD_BTN_GUIDE: u16 = 1 << 8;
pub const GAMEPAD_BTN_L3: u16 = 1 << 9;
pub const GAMEPAD_BTN_R3: u16 = 1 << 10;
pub const GAMEPAD_BTN_DPAD_UP: u16 = 1 << 11;
pub const GAMEPAD_BTN_DPAD_DOWN: u16 = 1 << 12;
pub const GAMEPAD_BTN_DPAD_LEFT: u16 = 1 << 13;
pub const GAMEPAD_BTN_DPAD_RIGHT: u16 = 1 << 14;
/// Union of all defined [`GamepadState::buttons`] bits.
pub const GAMEPAD_BUTTONS_MASK: u16 = 0x7FFF;

/// Virtual Xbox 360 gamepad state sent from headset to PC (`v0.27`, `GAMEPAD_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct GamepadState {
    /// Monotonic sequence number (newest wins on UDP).
    pub sequence: crate::Sequence,
    /// Bitmask of `GAMEPAD_BTN_*` flags; bit 15 must be zero.
    pub buttons: u16,
    /// Left analog trigger (`0..=255`).
    pub lt: u8,
    /// Right analog trigger (`0..=255`).
    pub rt: u8,
    /// Left thumbstick X (`-32768..=32767`, negative left, positive right).
    pub lx: i16,
    /// Left thumbstick Y (`-32768..=32767`, negative up, positive down — Linux evdev).
    pub ly: i16,
    /// Right thumbstick X (`-32768..=32767`).
    pub rx: i16,
    /// Right thumbstick Y (`-32768..=32767`, negative up, positive down — Linux evdev).
    pub ry: i16,
}

impl Default for GamepadState {
    fn default() -> Self {
        Self {
            sequence: crate::Sequence::new(0),
            buttons: 0,
            lt: 0,
            rt: 0,
            lx: 0,
            ly: 0,
            rx: 0,
            ry: 0,
        }
    }
}

impl GamepadState {
    /// Returns `true` when all buttons, triggers, and thumbsticks are released/centered.
    pub const fn is_neutral(&self) -> bool {
        self.buttons == 0
            && self.lt == 0
            && self.rt == 0
            && self.lx == 0
            && self.ly == 0
            && self.rx == 0
            && self.ry == 0
    }
}

#[cfg(test)]
mod keyboard_tests {
    use super::{
        keyboard_v1_key_allowed, workspace_from_select_code, workspace_select_code,
        HostKeyboardLayout, MAX_WORKSPACE_SELECT,
    };

    #[test]
    fn workspace_select_codes_round_trip_and_never_collide() {
        for id in 1..=MAX_WORKSPACE_SELECT {
            let code = workspace_select_code(id).unwrap();
            assert_eq!(workspace_from_select_code(code), Some(id));
            assert!(code <= crate::MAX_KEY_CODE);
            assert!(!keyboard_v1_key_allowed(code));
            assert!(HostKeyboardLayout::from_select_code(code).is_none());
        }
        assert_eq!(workspace_select_code(0), None);
        assert_eq!(workspace_select_code(MAX_WORKSPACE_SELECT + 1), None);
        assert_eq!(workspace_from_select_code(30), None);
        assert_eq!(workspace_from_select_code(0x2f0), None);
    }

    #[test]
    fn layout_select_codes_round_trip_and_are_never_typed() {
        use HostKeyboardLayout::{Es, Latam, Us};
        for layout in [Us, Es, Latam] {
            let code = layout.select_code();
            assert_eq!(HostKeyboardLayout::from_select_code(code), Some(layout));
            assert!(code <= crate::MAX_KEY_CODE);
            assert!(!keyboard_v1_key_allowed(code));
        }
        assert_eq!(HostKeyboardLayout::from_select_code(30), None);
    }

    #[test]
    fn keyboard_allow_list_has_typing_keys_but_no_system_keys() {
        // KEY_A, KEY_ENTER, KEY_LEFTSHIFT, KEY_F12, KEY_DELETE, KEY_LEFTMETA, KEY_F13, KEY_F14.
        for key in [30, 28, 42, 88, 111, 125, 183, 184] {
            assert!(keyboard_v1_key_allowed(key), "{key}");
        }
        // 0, KEY_KPASTERISK, KEY_NUMLOCK, KEY_MUTE, KEY_POWER, KEY_SLEEP, KEY_MAX.
        for key in [0, 55, 69, 113, 116, 142, 0x2ff] {
            assert!(!keyboard_v1_key_allowed(key), "{key}");
        }
    }
}
