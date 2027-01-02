//! Bidirectional in-VR text input messages (`TEXT_INPUT_V1`, `v0.32`).
//!
//! Lets any local OpenXR/VR application (such as the Roblox VR bridge) open
//! SnailXR's floating 3D keyboard over the game when a text field gains focus
//! and receive live UTF-8 edits without needing Wayland window focus or opening
//! the desktop monitor overlay.

use crate::types::Sequence;

/// Maximum UTF-8 payload carried by [`TextInputState`] or [`TextInputEvent`].
///
/// Header (11 bytes) + 480 bytes = 491 bytes <= [`crate::MAX_CONTROL_PAYLOAD_BYTES`].
pub const MAX_TEXT_INPUT_BYTES: usize = 480;

/// Bitmask constants for [`TextInputState::flags`].
pub const TEXT_INPUT_FLAG_OPEN: u8 = 1 << 0;
pub const TEXT_INPUT_FLAG_MULTILINE: u8 = 1 << 1;
pub const TEXT_INPUT_FLAG_PASSWORD: u8 = 1 << 2;
pub(crate) const TEXT_INPUT_KNOWN_FLAGS: u8 =
    TEXT_INPUT_FLAG_OPEN | TEXT_INPUT_FLAG_MULTILINE | TEXT_INPUT_FLAG_PASSWORD;

/// Host-to-headset focus state of an in-VR text field (`v0.32`, `TEXT_INPUT_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextInputState<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Focus session identifier chosen by the host app (`0` when closed).
    pub session_id: u32,
    /// Bitmask of `TEXT_INPUT_FLAG_*`.
    pub flags: u8,
    /// Initial or authoritative UTF-8 text of the field (empty when closed or password).
    pub text: &'a str,
}

impl TextInputState<'_> {
    /// Whether the remote text field is open and requesting keyboard input.
    pub const fn is_open(&self) -> bool {
        self.flags & TEXT_INPUT_FLAG_OPEN != 0
    }

    /// Whether Enter inserts a newline instead of submitting immediately.
    pub const fn is_multiline(&self) -> bool {
        self.flags & TEXT_INPUT_FLAG_MULTILINE != 0
    }

    /// Whether the preview bar must mask characters.
    pub const fn is_password(&self) -> bool {
        self.flags & TEXT_INPUT_FLAG_PASSWORD != 0
    }
}

/// Edit action sent from the headset's floating keyboard to the host app (`v0.32`, `TEXT_INPUT_V1`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum TextInputAction {
    /// Append UTF-8 `text` at the current cursor.
    Insert = 1,
    /// Delete one character before the cursor.
    Backspace = 2,
    /// Commit/submit the text field (Enter / Send).
    Submit = 3,
    /// Close/cancel the keyboard without submitting (Esc / Hide).
    Dismiss = 4,
    /// Clear the field's text buffer.
    Clear = 5,
}

impl TextInputAction {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Insert),
            2 => Some(Self::Backspace),
            3 => Some(Self::Submit),
            4 => Some(Self::Dismiss),
            5 => Some(Self::Clear),
            _ => None,
        }
    }
}

/// Headset-to-host text edit event from the floating VR keyboard (`v0.32`, `TEXT_INPUT_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TextInputEvent<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Focus session identifier echoed from [`TextInputState::session_id`], or `0` if manual.
    pub session_id: u32,
    /// Edit operation.
    pub action: TextInputAction,
    /// UTF-8 text to insert when `action == TextInputAction::Insert`; empty otherwise.
    pub text: &'a str,
}
