//! Full QWERTY (US, Spain, Latin America) virtual keyboard (`KEYBOARD_V1`, RFC-0009), supporting
//! simultaneous two-handed typing and a collapsed liquid bubble painter.
//!
//! Renders to a 1440×544 `snail_ui::Canvas` (and 448×160 centered orb→pill bubble
//! canvas) on the menu background thread and hit-tests laser rays on the XR
//! thread. Modifiers (`Shift`, `Ctrl`, `Alt`, snail/Super) are sticky one-shot toggles
//! shared between both hands so shortcuts (`Ctrl+C`, `Alt+Tab`, capitals) work
//! smoothly with one or two controllers.

use snail_ui::{
    draw_icon, Align, Appearance, Canvas, Color, Fonts, GooField, GooShape, Icon, Language, Point,
    Rect, TextId, TextStyle, Theme, Weight,
};

use super::rocio::{paint_liquid, paint_pool};
use super::toast::drawable_text;
use crate::settings::KeyboardLayout;

/// Keyboard quad texture dimensions (`1408×540` window with symmetric 12 px vertical padding).
pub(crate) const KEYBOARD_WIDTH: u32 = 1440;
pub(crate) const KEYBOARD_HEIGHT: u32 = 564;
pub(crate) const KEYBOARD_ASPECT: f32 = KEYBOARD_WIDTH as f32 / KEYBOARD_HEIGHT as f32;
pub(super) const WINDOW_RECT: Rect = Rect::new(16.0, 12.0, 1408.0, 540.0);
pub(crate) const TOP_BAR_HEIGHT: f32 = 88.0;
/// Centered bottom keyboard orb → pill texture dimensions (`448 × 160` px).
pub(crate) const KEYBOARD_BUBBLE_WIDTH: u32 = 448;
pub(crate) const KEYBOARD_BUBBLE_HEIGHT: u32 = 160;
/// Resting circular orb diameter in texture pixels (centered inside 448×160).
pub(crate) const KEYBOARD_BUBBLE_ORB_PX: f32 = 132.0;
/// Hovered pill width and height in texture pixels.
pub(crate) const KEYBOARD_BUBBLE_PILL_W_PX: f32 = 396.0;
pub(crate) const KEYBOARD_BUBBLE_PILL_H_PX: f32 = 118.0;
/// Quantized morph steps between orb (`0`) and pill (`96`): fine enough that
/// the texture repainted every display frame never shows a visible step (12
/// steps played back as ~15 distinct images over the 0.5 s spring).
pub(crate) const KEYBOARD_BUBBLE_MORPH_STEPS: u8 = 96;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum KeyboardMode {
    #[default]
    Pc,
    VrcChat,
    /// Direct UTF-8 text input into a focused VR app (`TEXT_INPUT_V1`, e.g. Roblox).
    AppText,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyboardTopAction {
    ModePc,
    ModeVrc,
    ToggleLayout,
    ToggleCompact,
    /// Pencil button: type by dwelling the laser on a key.
    ToggleDwell,
    ChatClear,
    ChatSend,
}

// Linux evdev key codes (<linux/input-event-codes.h>).
pub(crate) const KEY_ESC: u16 = 1;
pub(crate) const KEY_1: u16 = 2;
pub(crate) const KEY_2: u16 = 3;
pub(crate) const KEY_3: u16 = 4;
pub(crate) const KEY_4: u16 = 5;
pub(crate) const KEY_5: u16 = 6;
pub(crate) const KEY_6: u16 = 7;
pub(crate) const KEY_7: u16 = 8;
pub(crate) const KEY_8: u16 = 9;
pub(crate) const KEY_9: u16 = 10;
pub(crate) const KEY_0: u16 = 11;
pub(crate) const KEY_MINUS: u16 = 12;
pub(crate) const KEY_EQUAL: u16 = 13;
pub(crate) const KEY_BACKSPACE: u16 = 14;
pub(crate) const KEY_TAB: u16 = 15;
pub(crate) const KEY_Q: u16 = 16;
pub(crate) const KEY_W: u16 = 17;
pub(crate) const KEY_E: u16 = 18;
pub(crate) const KEY_R: u16 = 19;
pub(crate) const KEY_T: u16 = 20;
pub(crate) const KEY_Y: u16 = 21;
pub(crate) const KEY_U: u16 = 22;
pub(crate) const KEY_I: u16 = 23;
pub(crate) const KEY_O: u16 = 24;
pub(crate) const KEY_P: u16 = 25;
pub(crate) const KEY_LEFTBRACE: u16 = 26;
pub(crate) const KEY_RIGHTBRACE: u16 = 27;
pub(crate) const KEY_ENTER: u16 = 28;
pub(crate) const KEY_LEFTCTRL: u16 = 29;
pub(crate) const KEY_A: u16 = 30;
pub(crate) const KEY_S: u16 = 31;
pub(crate) const KEY_D: u16 = 32;
pub(crate) const KEY_F: u16 = 33;
pub(crate) const KEY_G: u16 = 34;
pub(crate) const KEY_H: u16 = 35;
pub(crate) const KEY_J: u16 = 36;
pub(crate) const KEY_K: u16 = 37;
pub(crate) const KEY_L: u16 = 38;
pub(crate) const KEY_SEMICOLON: u16 = 39;
pub(crate) const KEY_APOSTROPHE: u16 = 40;
pub(crate) const KEY_GRAVE: u16 = 41;
pub(crate) const KEY_LEFTSHIFT: u16 = 42;
pub(crate) const KEY_BACKSLASH: u16 = 43;
pub(crate) const KEY_Z: u16 = 44;
pub(crate) const KEY_X: u16 = 45;
pub(crate) const KEY_C: u16 = 46;
pub(crate) const KEY_V: u16 = 47;
pub(crate) const KEY_B: u16 = 48;
pub(crate) const KEY_N: u16 = 49;
pub(crate) const KEY_M: u16 = 50;
pub(crate) const KEY_COMMA: u16 = 51;
pub(crate) const KEY_DOT: u16 = 52;
pub(crate) const KEY_SLASH: u16 = 53;
pub(crate) const KEY_RIGHTSHIFT: u16 = 54;
pub(crate) const KEY_LEFTALT: u16 = 56;
pub(crate) const KEY_SPACE: u16 = 57;
pub(crate) const KEY_CAPSLOCK: u16 = 58;
pub(crate) const KEY_F1: u16 = 59;
pub(crate) const KEY_F2: u16 = 60;
pub(crate) const KEY_F3: u16 = 61;
pub(crate) const KEY_F4: u16 = 62;
pub(crate) const KEY_F5: u16 = 63;
pub(crate) const KEY_F6: u16 = 64;
pub(crate) const KEY_F7: u16 = 65;
pub(crate) const KEY_F8: u16 = 66;
pub(crate) const KEY_F9: u16 = 67;
pub(crate) const KEY_F10: u16 = 68;
pub(crate) const KEY_102ND: u16 = 86;
pub(crate) const KEY_F11: u16 = 87;
pub(crate) const KEY_F12: u16 = 88;
pub(crate) const KEY_RIGHTCTRL: u16 = 97;
pub(crate) const KEY_SYSRQ: u16 = 99;
pub(crate) const KEY_RIGHTALT: u16 = 100;
pub(crate) const KEY_HOME: u16 = 102;
pub(crate) const KEY_UP: u16 = 103;
pub(crate) const KEY_PAGEUP: u16 = 104;
pub(crate) const KEY_LEFT: u16 = 105;
pub(crate) const KEY_RIGHT: u16 = 106;
pub(crate) const KEY_END: u16 = 107;
pub(crate) const KEY_DOWN: u16 = 108;
pub(crate) const KEY_PAGEDOWN: u16 = 109;
pub(crate) const KEY_INSERT: u16 = 110;
pub(crate) const KEY_DELETE: u16 = 111;
pub(crate) const KEY_LEFTMETA: u16 = 125;
pub(crate) const KEY_F13: u16 = 183;
pub(crate) const KEY_F14: u16 = 184;

pub(crate) const MOD_SHIFT: u8 = 1 << 0;
pub(crate) const MOD_CTRL: u8 = 1 << 1;
pub(crate) const MOD_ALT: u8 = 1 << 2;
pub(crate) const MOD_META: u8 = 1 << 3;
/// Painter-only flag: the latched `Alt` is the right one on a layout with AltGr.
pub(crate) const MOD_ALTGR: u8 = 1 << 4;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum KeyKind {
    Normal(u16),
    StickyModifier {
        code: u16,
        mask: u8,
    },
    CapsLock,
    #[allow(dead_code)]
    Hide,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct KeySpec {
    pub rect: Rect,
    pub label: &'static str,
    pub shifted_label: &'static str,
    pub is_letter: bool,
    pub kind: KeyKind,
}

/// Snapshot of keyboard visual highlights passed to the background painter.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeyboardVisualState {
    pub hovered: [Option<usize>; 2],
    pub pressed: [Option<usize>; 2],
    pub modifiers: u8,
    pub caps_lock: bool,
    pub mode: KeyboardMode,
    pub layout: KeyboardLayout,
    pub full_layout: bool,
    pub glass_blur: bool,
    pub language: Language,
    pub chat_buffer: String,
    /// True when the active `AppText` field is a password and must mask the preview bar.
    pub password_masked: bool,
    pub hovered_top: [Option<KeyboardTopAction>; 2],
    /// Dwell typing ("point to type") is on.
    pub dwell: bool,
    /// Dwell progress ring per hand on a main key: `(key index, step 1..=DWELL_RING_STEPS)`.
    pub dwell_key: [Option<(usize, u8)>; 2],
    /// Same, when the laser rests on a top-bar button.
    pub dwell_top: [Option<(KeyboardTopAction, u8)>; 2],
}

/// Quantized steps of the dwell progress ring (keeps repaints bounded).
pub(crate) const DWELL_RING_STEPS: u8 = 16;

/// Visual state of the centered bottom keyboard orb/pill passed to the background painter.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct KeyboardBubbleVisualState {
    pub hovered: bool,
    pub morph_step: u8,
    pub language: Language,
    pub glass_blur: bool,
}

/// Outcome of one XR frame of one hand's interaction with the virtual keyboard.
#[derive(Debug, Default)]
pub(crate) struct KeyboardFrameOutput {
    pub hand: usize,
    pub events: Vec<(u16, bool)>,
    pub hide_requested: bool,
    pub key_pressed_haptic: bool,
    pub key_hovered_haptic: bool,
    pub top_action: Option<KeyboardTopAction>,
    pub chatbox_send: Option<String>,
    pub chatbox_typing: Option<bool>,
    /// Live UTF-8 text edit actions emitted in [`KeyboardMode::AppText`] (`TEXT_INPUT_V1`).
    pub text_input_events: Vec<(u32, snail_protocol::TextInputAction, String)>,
}

#[derive(Clone, Copy)]
struct RowEntry {
    width_units: f32,
    label: &'static str,
    shifted: &'static str,
    is_letter: bool,
    kind: Option<KeyKind>,
}

const fn gap(units: f32) -> RowEntry {
    RowEntry {
        width_units: units,
        label: "",
        shifted: "",
        is_letter: false,
        kind: None,
    }
}

const fn key(width_units: f32, label: &'static str, shifted: &'static str, code: u16) -> RowEntry {
    RowEntry {
        width_units,
        label,
        shifted,
        is_letter: false,
        kind: Some(KeyKind::Normal(code)),
    }
}

const fn letter(label: &'static str, shifted: &'static str, code: u16) -> RowEntry {
    RowEntry {
        width_units: 1.0,
        label,
        shifted,
        is_letter: true,
        kind: Some(KeyKind::Normal(code)),
    }
}

const fn modifier(width_units: f32, label: &'static str, code: u16, mask: u8) -> RowEntry {
    RowEntry {
        width_units,
        label,
        shifted: label,
        is_letter: false,
        kind: Some(KeyKind::StickyModifier { code, mask }),
    }
}

const fn hide_key(width_units: f32) -> RowEntry {
    RowEntry {
        width_units,
        label: "X",
        shifted: "X",
        is_letter: false,
        kind: Some(KeyKind::Hide),
    }
}

/// Builds the active virtual keyboard layout (`false` = compact 5-row default, `true` = full F1–F12 + nav).
#[cfg(test)]
pub(crate) fn build_layout() -> Vec<KeySpec> {
    build_layout_for(false)
}

/// Builds either the 5-row Compact layout or 6-row Full (F1–F12 + Nav) layout in pixel space.
pub(crate) fn build_layout_for(full: bool) -> Vec<KeySpec> {
    if !full {
        let rows: [&[RowEntry]; 5] = [
            // Row 0: Numbers + Backspace (15.0u)
            &[
                key(1.0, "`", "~", KEY_GRAVE),
                key(1.0, "1", "!", KEY_1),
                key(1.0, "2", "@", KEY_2),
                key(1.0, "3", "#", KEY_3),
                key(1.0, "4", "$", KEY_4),
                key(1.0, "5", "%", KEY_5),
                key(1.0, "6", "^", KEY_6),
                key(1.0, "7", "&", KEY_7),
                key(1.0, "8", "*", KEY_8),
                key(1.0, "9", "(", KEY_9),
                key(1.0, "0", ")", KEY_0),
                key(1.0, "-", "_", KEY_MINUS),
                key(1.0, "=", "+", KEY_EQUAL),
                key(2.0, "Bksp", "Bksp", KEY_BACKSPACE),
            ],
            // Row 1: QWERTY (15.0u)
            &[
                key(1.5, "Tab", "Tab", KEY_TAB),
                letter("q", "Q", KEY_Q),
                letter("w", "W", KEY_W),
                letter("e", "E", KEY_E),
                letter("r", "R", KEY_R),
                letter("t", "T", KEY_T),
                letter("y", "Y", KEY_Y),
                letter("u", "U", KEY_U),
                letter("i", "I", KEY_I),
                letter("o", "O", KEY_O),
                letter("p", "P", KEY_P),
                key(1.0, "[", "{", KEY_LEFTBRACE),
                key(1.0, "]", "}", KEY_RIGHTBRACE),
                key(1.5, "\\", "|", KEY_BACKSLASH),
            ],
            // Row 2: Home row (15.0u)
            &[
                RowEntry {
                    width_units: 1.75,
                    label: "Caps",
                    shifted: "Caps",
                    is_letter: false,
                    kind: Some(KeyKind::CapsLock),
                },
                letter("a", "A", KEY_A),
                letter("s", "S", KEY_S),
                letter("d", "D", KEY_D),
                letter("f", "F", KEY_F),
                letter("g", "G", KEY_G),
                letter("h", "H", KEY_H),
                letter("j", "J", KEY_J),
                letter("k", "K", KEY_K),
                letter("l", "L", KEY_L),
                key(1.0, ";", ":", KEY_SEMICOLON),
                key(1.0, "'", "\"", KEY_APOSTROPHE),
                key(2.25, "Enter", "Enter", KEY_ENTER),
            ],
            // Row 3: Shift row (15.0u)
            &[
                modifier(2.25, "Shift", KEY_LEFTSHIFT, MOD_SHIFT),
                letter("z", "Z", KEY_Z),
                letter("x", "X", KEY_X),
                letter("c", "C", KEY_C),
                letter("v", "V", KEY_V),
                letter("b", "B", KEY_B),
                letter("n", "N", KEY_N),
                letter("m", "M", KEY_M),
                key(1.0, ",", "<", KEY_COMMA),
                key(1.0, ".", ">", KEY_DOT),
                key(1.0, "/", "?", KEY_SLASH),
                modifier(2.75, "Shift", KEY_RIGHTSHIFT, MOD_SHIFT),
            ],
            // Row 4: Modifiers + Space + < > + Hide (15.0u)
            &[
                modifier(1.25, "Ctrl", KEY_LEFTCTRL, MOD_CTRL),
                modifier(1.25, "Win", KEY_LEFTMETA, MOD_META),
                modifier(1.25, "Alt", KEY_LEFTALT, MOD_ALT),
                key(6.25, "Space", "Space", KEY_SPACE),
                key(1.25, "<", "<", KEY_LEFT),
                key(1.25, ">", ">", KEY_RIGHT),
                key(1.25, "<", ">", KEY_102ND),
                hide_key(1.25),
            ],
        ];

        let pad_x = 18.0_f32;
        let pad_top = 12.0_f32;
        let key_gap = 8.0_f32;
        let total_units = 15.0_f32;
        let inner_w = WINDOW_RECT.w - pad_x * 2.0;
        let inner_h = WINDOW_RECT.bottom() - 16.0 - (TOP_BAR_HEIGHT + pad_top);
        let unit_w = inner_w / total_units;
        let row_h = (inner_h - key_gap * 4.0) / 5.0;

        let mut specs = Vec::with_capacity(64);
        for (row_idx, row) in rows.iter().enumerate() {
            let y = TOP_BAR_HEIGHT + pad_top + row_idx as f32 * (row_h + key_gap);
            let mut x = WINDOW_RECT.x + pad_x;
            for entry in *row {
                let span = entry.width_units * unit_w;
                if let Some(kind) = entry.kind {
                    let rect = Rect::new(
                        (x + key_gap * 0.5).round(),
                        y.round(),
                        (span - key_gap).max(8.0).round(),
                        row_h.round(),
                    );
                    specs.push(KeySpec {
                        rect,
                        label: entry.label,
                        shifted_label: entry.shifted,
                        is_letter: entry.is_letter,
                        kind,
                    });
                }
                x += span;
            }
        }
        return specs;
    }

    let rows: [&[RowEntry]; 6] = [
        // Row 0: Function keys + F13 / F14 / Prt (total 18.5u)
        &[
            key(1.5, "Esc", "Esc", KEY_ESC),
            gap(0.5),
            key(1.0, "F1", "F1", KEY_F1),
            key(1.0, "F2", "F2", KEY_F2),
            key(1.0, "F3", "F3", KEY_F3),
            key(1.0, "F4", "F4", KEY_F4),
            gap(0.5),
            key(1.0, "F5", "F5", KEY_F5),
            key(1.0, "F6", "F6", KEY_F6),
            key(1.0, "F7", "F7", KEY_F7),
            key(1.0, "F8", "F8", KEY_F8),
            gap(0.5),
            key(1.0, "F9", "F9", KEY_F9),
            key(1.0, "F10", "F10", KEY_F10),
            key(1.0, "F11", "F11", KEY_F11),
            key(1.0, "F12", "F12", KEY_F12),
            gap(0.5),
            key(1.0, "F13", "F13", KEY_F13),
            key(1.0, "F14", "F14", KEY_F14),
            key(1.0, "Prt", "Prt", KEY_SYSRQ),
        ],
        // Row 1: Number row + Del / Home / PgUp (total 18.5u)
        &[
            key(1.0, "`", "~", KEY_GRAVE),
            key(1.0, "1", "!", KEY_1),
            key(1.0, "2", "@", KEY_2),
            key(1.0, "3", "#", KEY_3),
            key(1.0, "4", "$", KEY_4),
            key(1.0, "5", "%", KEY_5),
            key(1.0, "6", "^", KEY_6),
            key(1.0, "7", "&", KEY_7),
            key(1.0, "8", "*", KEY_8),
            key(1.0, "9", "(", KEY_9),
            key(1.0, "0", ")", KEY_0),
            key(1.0, "-", "_", KEY_MINUS),
            key(1.0, "=", "+", KEY_EQUAL),
            key(2.0, "Bksp", "Bksp", KEY_BACKSPACE),
            gap(0.5),
            key(1.0, "Del", "Del", KEY_DELETE),
            key(1.0, "Home", "Home", KEY_HOME),
            key(1.0, "PgUp", "PgUp", KEY_PAGEUP),
        ],
        // Row 2: QWERTY + Ins / End / PgDn (total 18.5u)
        &[
            key(1.5, "Tab", "Tab", KEY_TAB),
            letter("q", "Q", KEY_Q),
            letter("w", "W", KEY_W),
            letter("e", "E", KEY_E),
            letter("r", "R", KEY_R),
            letter("t", "T", KEY_T),
            letter("y", "Y", KEY_Y),
            letter("u", "U", KEY_U),
            letter("i", "I", KEY_I),
            letter("o", "O", KEY_O),
            letter("p", "P", KEY_P),
            key(1.0, "[", "{", KEY_LEFTBRACE),
            key(1.0, "]", "}", KEY_RIGHTBRACE),
            key(1.5, "\\", "|", KEY_BACKSLASH),
            gap(0.5),
            key(1.0, "Ins", "Ins", KEY_INSERT),
            key(1.0, "End", "End", KEY_END),
            key(1.0, "PgDn", "PgDn", KEY_PAGEDOWN),
        ],
        // Row 3: Home row (total 15.0u main block)
        &[
            RowEntry {
                width_units: 1.75,
                label: "Caps",
                shifted: "Caps",
                is_letter: false,
                kind: Some(KeyKind::CapsLock),
            },
            letter("a", "A", KEY_A),
            letter("s", "S", KEY_S),
            letter("d", "D", KEY_D),
            letter("f", "F", KEY_F),
            letter("g", "G", KEY_G),
            letter("h", "H", KEY_H),
            letter("j", "J", KEY_J),
            letter("k", "K", KEY_K),
            letter("l", "L", KEY_L),
            key(1.0, ";", ":", KEY_SEMICOLON),
            key(1.0, "'", "\"", KEY_APOSTROPHE),
            key(2.25, "Enter", "Enter", KEY_ENTER),
        ],
        // Row 4: Shift row + Up arrow (total 18.5u)
        &[
            modifier(2.25, "Shift", KEY_LEFTSHIFT, MOD_SHIFT),
            letter("z", "Z", KEY_Z),
            letter("x", "X", KEY_X),
            letter("c", "C", KEY_C),
            letter("v", "V", KEY_V),
            letter("b", "B", KEY_B),
            letter("n", "N", KEY_N),
            letter("m", "M", KEY_M),
            key(1.0, ",", "<", KEY_COMMA),
            key(1.0, ".", ">", KEY_DOT),
            key(1.0, "/", "?", KEY_SLASH),
            modifier(2.75, "Shift", KEY_RIGHTSHIFT, MOD_SHIFT),
            gap(0.5),
            gap(1.0),
            key(1.0, "^", "^", KEY_UP),
            gap(1.0),
        ],
        // Row 5: Modifiers + Space + Arrows (total 18.5u)
        &[
            modifier(1.25, "Ctrl", KEY_LEFTCTRL, MOD_CTRL),
            modifier(1.25, "Win", KEY_LEFTMETA, MOD_META),
            modifier(1.25, "Alt", KEY_LEFTALT, MOD_ALT),
            key(6.25, "Space", "Space", KEY_SPACE),
            modifier(1.25, "Alt", KEY_RIGHTALT, MOD_ALT),
            modifier(1.25, "Ctrl", KEY_RIGHTCTRL, MOD_CTRL),
            key(1.25, "<", ">", KEY_102ND),
            hide_key(1.25),
            gap(0.5),
            key(1.0, "<", "<", KEY_LEFT),
            key(1.0, "v", "v", KEY_DOWN),
            key(1.0, ">", ">", KEY_RIGHT),
        ],
    ];

    let pad_x = 18.0_f32;
    let pad_top = 12.0_f32;
    let key_gap = 8.0_f32;
    let fn_row_h = 52.0_f32;
    let fn_gap = 10.0_f32;
    let total_units = 18.5_f32;
    let inner_w = WINDOW_RECT.w - pad_x * 2.0;
    let total_h = WINDOW_RECT.bottom() - 16.0 - (TOP_BAR_HEIGHT + pad_top);
    let unit_w = inner_w / total_units;
    let main_row_h = (total_h - fn_row_h - fn_gap - key_gap * 4.0) / 5.0;

    let mut specs = Vec::with_capacity(90);
    for (row_idx, row) in rows.iter().enumerate() {
        let (y, h) = if row_idx == 0 {
            (TOP_BAR_HEIGHT + pad_top, fn_row_h)
        } else {
            (
                TOP_BAR_HEIGHT
                    + pad_top
                    + fn_row_h
                    + fn_gap
                    + (row_idx - 1) as f32 * (main_row_h + key_gap),
                main_row_h,
            )
        };
        let mut x = WINDOW_RECT.x + pad_x;
        for entry in *row {
            let span = entry.width_units * unit_w;
            if let Some(kind) = entry.kind {
                let rect = Rect::new(
                    (x + key_gap * 0.5).round(),
                    y.round(),
                    (span - key_gap).max(8.0).round(),
                    h.round(),
                );
                specs.push(KeySpec {
                    rect,
                    label: entry.label,
                    shifted_label: entry.shifted,
                    is_letter: entry.is_letter,
                    kind,
                });
            }
            x += span;
        }
    }
    specs
}

#[derive(Clone, Copy, Debug, Default)]
struct HandKeys {
    hovered: Option<usize>,
    hovered_top: Option<KeyboardTopAction>,
    /// Key currently held down by this hand's trigger: `(layout_index, evdev_code)`.
    held: Option<(usize, u16)>,
    /// Trigger state from previous frame for rising/falling edge detection.
    prev_trigger: bool,
    dwell: DwellState,
}

/// Ring step of `idx` on any hand in `state` (0 = none).
fn ring_of_key(state: &KeyboardVisualState, idx: usize) -> u8 {
    state
        .dwell_key
        .iter()
        .flatten()
        .filter(|(i, _)| *i == idx)
        .map(|(_, s)| *s)
        .max()
        .unwrap_or(0)
}

/// Ring step of a top-bar `action` on any hand in `state` (0 = none).
fn ring_of_top(state: &KeyboardVisualState, action: KeyboardTopAction) -> u8 {
    state
        .dwell_top
        .iter()
        .flatten()
        .filter(|(a, _)| *a == action)
        .map(|(_, s)| *s)
        .max()
        .unwrap_or(0)
}

/// What the laser rests on for dwell typing.
#[derive(Clone, Copy, Debug, PartialEq)]
enum DwellTarget {
    Key(usize),
    Top(KeyboardTopAction),
}

/// Per-hand dwell timer: the laser resting on one target fires it once.
#[derive(Clone, Copy, Debug, Default)]
struct DwellState {
    target: Option<DwellTarget>,
    anchor: [f32; 2],
    elapsed: f32,
    fired: bool,
    /// Seconds until the synthetic key-up of a dwell press.
    release_in: Option<f32>,
}

/// Seconds the laser must rest on a letter, digit or symbol to type it.
pub(crate) const DWELL_DELAY_S: f32 = 0.22;
/// Longer rest for keys that are costly to hit by accident: Enter, Backspace
/// held-off modifiers, Hide and every top-bar button.
pub(crate) const DWELL_CAREFUL_DELAY_S: f32 = 0.6;
/// How far (keyboard pixels) the laser may drift while still counting as rest.
const DWELL_REST_RADIUS: f32 = 14.0;
/// How long a dwell press stays down before its synthetic release.
const DWELL_PRESS_S: f32 = 0.035;

pub(crate) fn top_bar_buttons(mode: KeyboardMode) -> Vec<(Rect, KeyboardTopAction)> {
    let mut out = vec![
        (
            Rect::new(38.0, 30.0, 142.0, 40.0),
            KeyboardTopAction::ModePc,
        ),
        (
            Rect::new(184.0, 30.0, 142.0, 40.0),
            KeyboardTopAction::ModeVrc,
        ),
        (
            Rect::new(338.0, 30.0, 44.0, 40.0),
            KeyboardTopAction::ToggleDwell,
        ),
        (
            Rect::new(1144.0, 29.0, 88.0, 42.0),
            KeyboardTopAction::ToggleLayout,
        ),
        (
            Rect::new(1240.0, 29.0, 166.0, 42.0),
            KeyboardTopAction::ToggleCompact,
        ),
    ];
    if matches!(mode, KeyboardMode::VrcChat | KeyboardMode::AppText) {
        out.push((
            Rect::new(920.0, 29.0, 102.0, 42.0),
            KeyboardTopAction::ChatClear,
        ));
        out.push((
            Rect::new(1030.0, 29.0, 106.0, 42.0),
            KeyboardTopAction::ChatSend,
        ));
    }
    out
}

fn top_bar_hit_test(pixel: [f32; 2], mode: KeyboardMode) -> Option<KeyboardTopAction> {
    let pt = Point::new(pixel[0], pixel[1]);
    top_bar_buttons(mode)
        .into_iter()
        .find(|(rect, _)| rect.contains(pt))
        .map(|(_, action)| action)
}

/// What a Spanish layout types on `code`: `[plain, Shift, AltGr]`, with `""`
/// for no AltGr symbol. Mirrors the XKB `es` and `latam` symbol tables.
fn spanish_symbols(layout: KeyboardLayout, code: u16) -> Option<[&'static str; 3]> {
    let latam = match layout {
        KeyboardLayout::En => return None,
        KeyboardLayout::Es => false,
        KeyboardLayout::Latam => true,
    };
    let pick = |es: [&'static str; 3], la: [&'static str; 3]| if latam { la } else { es };
    Some(match code {
        KEY_GRAVE => pick(["º", "ª", "\\"], ["|", "°", "¬"]),
        KEY_1 => ["1", "!", "|"],
        KEY_2 => ["2", "\"", "@"],
        KEY_3 => pick(["3", "·", "#"], ["3", "#", "·"]),
        KEY_4 => ["4", "$", "~"],
        KEY_5 => ["5", "%", "½"],
        KEY_6 => ["6", "&", "¬"],
        KEY_7 => ["7", "/", "{"],
        KEY_8 => ["8", "(", "["],
        KEY_9 => ["9", ")", "]"],
        KEY_0 => ["0", "=", "}"],
        KEY_MINUS => ["'", "?", "\\"],
        KEY_EQUAL => pick(["¡", "¿", ""], ["¿", "¡", ""]),
        KEY_Q => ["q", "Q", "@"],
        KEY_E => ["e", "E", "€"],
        KEY_LEFTBRACE => pick(["`", "^", "["], ["´", "¨", "¨"]),
        KEY_RIGHTBRACE => pick(["+", "*", "]"], ["+", "*", "~"]),
        KEY_SEMICOLON => ["ñ", "Ñ", "~"],
        KEY_APOSTROPHE => pick(["´", "¨", "{"], ["{", "[", "^"]),
        KEY_BACKSLASH => pick(["ç", "Ç", "}"], ["}", "]", "`"]),
        KEY_102ND => pick(["<", ">", "|"], ["<", ">", "\\"]),
        KEY_COMMA => [",", ";", ""],
        KEY_DOT => [".", ":", ""],
        KEY_SLASH => ["-", "_", ""],
        _ => return None,
    })
}

/// Whether the key waits for the next letter to put an accent on it.
fn is_dead_key(layout: KeyboardLayout, code: u16, altgr: bool) -> bool {
    match layout {
        KeyboardLayout::En => false,
        KeyboardLayout::Es => !altgr && matches!(code, KEY_LEFTBRACE | KEY_APOSTROPHE),
        KeyboardLayout::Latam => {
            code == KEY_LEFTBRACE || (altgr && matches!(code, KEY_APOSTROPHE | KEY_BACKSLASH))
        }
    }
}

/// `accent` applied to `letter`, when that pair exists.
fn compose(accent: &str, letter: &str) -> Option<&'static str> {
    const LETTERS: &str = "aeiouAEIOU";
    let accented: [&'static str; 10] = match accent {
        "´" => ["á", "é", "í", "ó", "ú", "Á", "É", "Í", "Ó", "Ú"],
        "¨" => ["ä", "ë", "ï", "ö", "ü", "Ä", "Ë", "Ï", "Ö", "Ü"],
        "`" => ["à", "è", "ì", "ò", "ù", "À", "È", "Ì", "Ò", "Ù"],
        "^" => ["â", "ê", "î", "ô", "û", "Â", "Ê", "Î", "Ô", "Û"],
        _ => return None,
    };
    let mut chars = letter.chars();
    let (first, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    LETTERS.find(first).map(|index| accented[index])
}

pub(crate) const fn effective_key_kind(
    spec: &KeySpec,
    full_layout: bool,
    layout: KeyboardLayout,
) -> KeyKind {
    if !full_layout
        && matches!(layout, KeyboardLayout::En)
        && matches!(spec.kind, KeyKind::Normal(KEY_102ND))
    {
        KeyKind::StickyModifier {
            code: KEY_RIGHTALT,
            mask: MOD_ALT,
        }
    } else {
        spec.kind
    }
}

pub(super) fn localized_labels(
    spec: &KeySpec,
    layout: KeyboardLayout,
    shift_active: bool,
    letters_upper: bool,
    altgr: bool,
) -> &'static str {
    if let KeyKind::Normal(code) = spec.kind {
        if let Some([plain, shifted, third]) = spanish_symbols(layout, code) {
            if altgr && !third.is_empty() {
                return third;
            }
            // Letters follow Caps Lock, symbols only Shift.
            let upper = if spec.is_letter || code == KEY_SEMICOLON {
                letters_upper
            } else {
                shift_active
            };
            return match (upper, code) {
                // Caps Lock also raises ç.
                (false, KEY_BACKSLASH) if letters_upper && plain == "ç" => shifted,
                (true, _) => shifted,
                (false, _) => plain,
            };
        }
    }
    if layout != KeyboardLayout::En
        && matches!(
            spec.kind,
            KeyKind::StickyModifier {
                code: KEY_RIGHTALT,
                ..
            }
        )
    {
        return "AltGr";
    }
    if spec.is_letter {
        if letters_upper {
            spec.shifted_label
        } else {
            spec.label
        }
    } else if shift_active {
        spec.shifted_label
    } else {
        spec.label
    }
}

fn chatbox_char_for_key(
    spec: &KeySpec,
    layout: KeyboardLayout,
    shift_active: bool,
    letters_upper: bool,
    altgr: bool,
) -> Option<&'static str> {
    let KeyKind::Normal(code) = spec.kind else {
        return None;
    };
    match code {
        KEY_SPACE => Some(" "),
        KEY_TAB => Some("  "),
        KEY_A | KEY_B | KEY_C | KEY_D | KEY_E | KEY_F | KEY_G | KEY_H | KEY_I | KEY_J | KEY_K
        | KEY_L | KEY_M | KEY_N | KEY_O | KEY_P | KEY_Q | KEY_R | KEY_S | KEY_T | KEY_U | KEY_V
        | KEY_W | KEY_X | KEY_Y | KEY_Z | KEY_1 | KEY_2 | KEY_3 | KEY_4 | KEY_5 | KEY_6 | KEY_7
        | KEY_8 | KEY_9 | KEY_0 | KEY_MINUS | KEY_EQUAL | KEY_LEFTBRACE | KEY_RIGHTBRACE
        | KEY_BACKSLASH | KEY_SEMICOLON | KEY_APOSTROPHE | KEY_GRAVE | KEY_COMMA | KEY_DOT
        | KEY_SLASH | KEY_102ND => Some(localized_labels(
            spec,
            layout,
            shift_active,
            letters_upper,
            altgr,
        )),
        _ => None,
    }
}

/// What the key `code` of the compact keyboard writes on its own, if anything.
pub(crate) fn plain_text(layout: KeyboardLayout, code: u16) -> Option<&'static str> {
    build_layout_for(false)
        .iter()
        .find(|spec| spec.kind == KeyKind::Normal(code))
        .and_then(|spec| chatbox_char_for_key(spec, layout, false, false, false))
}

/// Stack-allocated reference counter for held evdev keycodes (at most 2 hands
/// can hold keys simultaneously, so 4 slots never overflow and avoid heap work).
#[derive(Clone, Copy, Debug, Default)]
struct HeldCounts {
    entries: [(u16, u8); 4],
    len: usize,
}

impl HeldCounts {
    /// Increments the hold count for `code`. Returns `true` when it transitions
    /// `0 -> 1` (caller must emit key `down`).
    fn increment(&mut self, code: u16) -> bool {
        for (existing, count) in &mut self.entries[..self.len] {
            if *existing == code {
                *count = count.saturating_add(1);
                return false;
            }
        }
        debug_assert!(self.len < self.entries.len());
        if self.len < self.entries.len() {
            self.entries[self.len] = (code, 1);
            self.len += 1;
        }
        true
    }

    /// Decrements the hold count for `code`. Returns `true` when it transitions
    /// `1 -> 0` (caller must emit key `up`).
    fn decrement(&mut self, code: u16) -> bool {
        for idx in 0..self.len {
            if self.entries[idx].0 == code {
                if self.entries[idx].1 > 1 {
                    self.entries[idx].1 -= 1;
                    return false;
                }
                self.len -= 1;
                self.entries[idx] = self.entries[self.len];
                return true;
            }
        }
        false
    }

    fn clear(&mut self) {
        self.len = 0;
    }
}

/// Interactive state machine for the virtual keyboard on the XR thread.
pub(crate) struct KeyboardState {
    layout: Vec<KeySpec>,
    hands: [HandKeys; 2],
    held_count: HeldCounts,
    /// Active sticky modifiers and the exact evdev keycode pressed for each slot:
    /// `[Shift, Ctrl, Alt, Meta]`.
    latched_mod_codes: [Option<u16>; 4],
    /// Slots (bit `1 << slot`) already latched when a normal key went down:
    /// only these are spent when the last normal key is released. A modifier
    /// latched while another key is still held (fast typing with two hands)
    /// waits for the next key instead of being dropped with the old one.
    mods_in_use: u8,
    caps_lock: bool,
    mode: KeyboardMode,
    layout_lang: KeyboardLayout,
    full_layout: bool,
    glass_blur: bool,
    ui_language: Language,
    chat_buffer: String,
    /// Accent typed in VRC Chat or AppText mode, waiting for its letter.
    chat_dead: Option<&'static str>,
    typing_notified: bool,
    /// Active `TEXT_INPUT_V1` focus session metadata when in `AppText` mode.
    app_text_session_id: u32,
    app_text_multiline: bool,
    app_text_password: bool,
    mode_before_app_text: KeyboardMode,
    dwell_enabled: bool,
    /// Rest time before a normal key fires; careful keys take ~2.8x as long.
    dwell_delay_s: f32,
}

impl Default for KeyboardState {
    fn default() -> Self {
        Self::new()
    }
}

impl KeyboardState {
    pub(crate) fn new() -> Self {
        Self {
            layout: build_layout_for(false),
            hands: [HandKeys::default(); 2],
            held_count: HeldCounts::default(),
            latched_mod_codes: [None; 4],
            mods_in_use: 0,
            caps_lock: false,
            mode: KeyboardMode::Pc,
            layout_lang: KeyboardLayout::En,
            full_layout: false,
            glass_blur: false,
            ui_language: Language::English,
            chat_buffer: String::new(),
            chat_dead: None,
            typing_notified: false,
            app_text_session_id: 0,
            app_text_multiline: false,
            app_text_password: false,
            mode_before_app_text: KeyboardMode::Pc,
            dwell_enabled: false,
            dwell_delay_s: DWELL_DELAY_S,
        }
    }

    /// Sets the dwell delay from the saved setting (clamped to its range).
    pub(crate) fn set_dwell_delay_ms(&mut self, ms: u16) {
        let range = crate::settings::KEYBOARD_DWELL_MS_RANGE;
        let ms = ms.clamp(*range.start(), *range.end());
        self.dwell_delay_s = f32::from(ms) / 1000.0;
    }

    /// Quantized progress (1..=steps) of the dwell timer on the hand's target.
    fn dwell_step(&self, hand: usize) -> Option<(DwellTarget, u8)> {
        let d = &self.hands[hand].dwell;
        let target = d.target?;
        if !self.dwell_enabled || d.fired || d.elapsed <= 0.0 {
            return None;
        }
        let needed = self.dwell_needed(target);
        let t = (d.elapsed / needed).clamp(0.0, 1.0);
        let step = (t * f32::from(DWELL_RING_STEPS)).ceil() as u8;
        (step > 0).then_some((target, step.min(DWELL_RING_STEPS)))
    }

    fn dwell_ring_key(&self, hand: usize) -> Option<(usize, u8)> {
        match self.dwell_step(hand)? {
            (DwellTarget::Key(idx), step) => Some((idx, step)),
            _ => None,
        }
    }

    fn dwell_ring_top(&self, hand: usize) -> Option<(KeyboardTopAction, u8)> {
        match self.dwell_step(hand)? {
            (DwellTarget::Top(action), step) => Some((action, step)),
            _ => None,
        }
    }

    fn dwell_needed(&self, target: DwellTarget) -> f32 {
        let careful = match target {
            DwellTarget::Top(_) => true,
            DwellTarget::Key(idx) => {
                match effective_key_kind(&self.layout[idx], self.full_layout, self.layout_lang) {
                    KeyKind::Hide | KeyKind::StickyModifier { .. } | KeyKind::CapsLock => true,
                    KeyKind::Normal(code) => code == KEY_ENTER,
                }
            }
        };
        if careful {
            self.dwell_delay_s * (DWELL_CAREFUL_DELAY_S / DWELL_DELAY_S)
        } else {
            self.dwell_delay_s
        }
    }

    pub(crate) fn set_dwell_enabled(&mut self, enabled: bool) {
        self.dwell_enabled = enabled;
        if !enabled {
            for hand in &mut self.hands {
                hand.dwell = DwellState::default();
            }
        }
    }

    pub(crate) fn set_keyboard_layout(&mut self, layout: KeyboardLayout) {
        self.layout_lang = layout;
    }

    pub(crate) fn keyboard_layout(&self) -> KeyboardLayout {
        self.layout_lang
    }

    pub(crate) fn set_full_layout(&mut self, full: bool) {
        if self.full_layout != full {
            self.full_layout = full;
            self.layout = build_layout_for(full);
            self.hands[0].hovered = None;
            self.hands[1].hovered = None;
        }
    }

    pub(crate) fn full_layout(&self) -> bool {
        self.full_layout
    }

    pub(crate) fn dwell_enabled(&self) -> bool {
        self.dwell_enabled
    }

    pub(crate) fn dwell_delay_ms(&self) -> u16 {
        (self.dwell_delay_s * 1000.0).round() as u16
    }

    pub(crate) fn set_ui_language(&mut self, language: Language) {
        self.ui_language = language;
    }

    pub(crate) fn set_glass_blur(&mut self, glass_blur: bool) {
        self.glass_blur = glass_blur;
    }

    /// Enters direct UTF-8 in-VR text input mode (`TEXT_INPUT_V1`) for a
    /// focused app field (such as Roblox Search, Login, or Chat).
    pub(crate) fn begin_app_text(
        &mut self,
        session_id: u32,
        multiline: bool,
        password: bool,
        initial_text: String,
    ) {
        if self.mode != KeyboardMode::AppText {
            self.mode_before_app_text = self.mode;
        }
        self.mode = KeyboardMode::AppText;
        self.app_text_session_id = session_id;
        self.app_text_multiline = multiline;
        self.app_text_password = password;
        self.chat_dead = None;
        self.latched_mod_codes = [None; 4];
        self.mods_in_use = 0;
        self.chat_buffer = if password {
            String::new()
        } else {
            initial_text
        };
    }

    /// Updates the preview buffer when the host app mutates the focused text.
    pub(crate) fn sync_app_text(&mut self, session_id: u32, text: String) {
        if self.mode == KeyboardMode::AppText
            && self.app_text_session_id == session_id
            && !self.app_text_password
        {
            self.chat_buffer = text;
        }
    }

    /// Leaves direct in-VR text input mode and restores the previous keyboard mode.
    pub(crate) fn end_app_text(&mut self) {
        if self.mode == KeyboardMode::AppText {
            self.mode = self.mode_before_app_text;
            self.chat_dead = None;
            self.chat_buffer.clear();
        }
        self.app_text_session_id = 0;
        self.app_text_multiline = false;
        self.app_text_password = false;
    }

    /// Active `TEXT_INPUT_V1` session id, if currently in `AppText` mode.
    pub(crate) fn app_text_session(&self) -> Option<u32> {
        (self.mode == KeyboardMode::AppText && self.app_text_session_id != 0)
            .then_some(self.app_text_session_id)
    }

    #[cfg(test)]
    pub(crate) fn mode(&self) -> KeyboardMode {
        self.mode
    }

    pub(crate) fn visual_state(&self) -> KeyboardVisualState {
        let mut modifiers = 0_u8;
        for (slot, code) in self.latched_mod_codes.iter().enumerate() {
            if code.is_some() {
                modifiers |= 1 << slot;
            }
        }
        if self.altgr_latched() {
            modifiers |= MOD_ALTGR;
        }
        KeyboardVisualState {
            hovered: [self.hands[0].hovered, self.hands[1].hovered],
            pressed: [
                self.hands[0].held.map(|(idx, _)| idx),
                self.hands[1].held.map(|(idx, _)| idx),
            ],
            modifiers,
            caps_lock: self.caps_lock,
            mode: self.mode,
            layout: self.layout_lang,
            full_layout: self.full_layout,
            glass_blur: self.glass_blur,
            language: self.ui_language,
            chat_buffer: self.chat_buffer.clone(),
            password_masked: self.mode == KeyboardMode::AppText && self.app_text_password,
            hovered_top: [self.hands[0].hovered_top, self.hands[1].hovered_top],
            dwell: self.dwell_enabled,
            dwell_key: [self.dwell_ring_key(0), self.dwell_ring_key(1)],
            dwell_top: [self.dwell_ring_top(0), self.dwell_ring_top(1)],
        }
    }

    fn altgr_latched(&self) -> bool {
        self.layout_lang != KeyboardLayout::En && self.latched_mod_codes[2] == Some(KEY_RIGHTALT)
    }

    #[allow(dead_code)]
    pub(crate) fn hit_test(&self, pixel: [f32; 2]) -> Option<usize> {
        let pt = Point::new(pixel[0], pixel[1]);
        self.layout.iter().position(|k| k.rect.contains(pt))
    }

    /// Key hit test with 3 px edge hysteresis across inter-key gaps so sweeping
    /// a laser smoothly from key A to key B does not flicker `None` in the gap.
    pub(crate) fn hit_test_hover(&self, pixel: [f32; 2]) -> Option<usize> {
        let pt = Point::new(pixel[0], pixel[1]);
        self.layout
            .iter()
            .position(|k| k.rect.contains(pt))
            .or_else(|| {
                self.layout
                    .iter()
                    .position(|k| k.rect.inset(-3.0).contains(pt))
            })
    }

    fn any_normal_key_held(&self) -> bool {
        self.hands.iter().any(|h| {
            h.held.is_some_and(|(idx, _)| {
                matches!(
                    effective_key_kind(&self.layout[idx], self.full_layout, self.layout_lang),
                    KeyKind::Normal(_)
                )
            })
        })
    }

    fn release_held_for_hand(&mut self, hand: usize, events: &mut Vec<(u16, bool)>) {
        if let Some((idx, code)) = self.hands[hand].held.take() {
            if self.held_count.decrement(code) {
                events.push((code, false));
            }
            // Auto-unlatch the sticky modifiers this key used once no normal
            // key remains held by either hand. One latched after the key went
            // down stays for the next key (Shift tapped while the other hand
            // still holds the previous letter).
            if matches!(
                effective_key_kind(&self.layout[idx], self.full_layout, self.layout_lang),
                KeyKind::Normal(_)
            ) && !self.any_normal_key_held()
            {
                let in_use = std::mem::take(&mut self.mods_in_use);
                for (slot, latched) in self.latched_mod_codes.iter_mut().enumerate() {
                    if in_use & (1 << slot) == 0 {
                        continue;
                    }
                    if let Some(mod_code) = latched.take() {
                        events.push((mod_code, false));
                    }
                }
            }
        }
    }

    /// Updates hover and trigger press/release state for one hand on one frame.
    ///
    /// When `pixel` is `None`, hover clears and any key held by `hand` is
    /// released, while `prev_trigger` still tracks `trigger` so drifting back
    /// onto the keyboard with the trigger already held never fires a spurious
    /// keypress.
    #[cfg(test)]
    pub(crate) fn update(
        &mut self,
        hand: usize,
        pixel: Option<[f32; 2]>,
        trigger: bool,
    ) -> KeyboardFrameOutput {
        self.step(hand, pixel, trigger, false, false)
    }

    /// Updates hover, trigger press/release, and dwell typing for one hand on
    /// one frame: while the pencil toggle is on, a laser resting on a key
    /// presses it without the trigger. The trigger still presses instantly.
    pub(crate) fn update_with_dwell(
        &mut self,
        hand: usize,
        pixel: Option<[f32; 2]>,
        trigger: bool,
        dt: f32,
    ) -> KeyboardFrameOutput {
        if hand >= self.hands.len() {
            return KeyboardFrameOutput {
                hand,
                ..KeyboardFrameOutput::default()
            };
        }
        let dt = if dt.is_finite() {
            dt.clamp(0.0, 0.1)
        } else {
            0.0
        };
        let mut release = false;
        if let Some(left) = self.hands[hand].dwell.release_in {
            if left - dt <= 0.0 {
                self.hands[hand].dwell.release_in = None;
                release = true;
            } else {
                self.hands[hand].dwell.release_in = Some(left - dt);
            }
        }
        let (Some(p), true) = (pixel, self.dwell_enabled) else {
            self.hands[hand].dwell.target = None;
            self.hands[hand].dwell.elapsed = 0.0;
            self.hands[hand].dwell.fired = false;
            return self.step(hand, pixel, trigger, false, release && !trigger);
        };
        let target = top_bar_hit_test(p, self.mode)
            .map(DwellTarget::Top)
            .or_else(|| self.hit_test_hover(p).map(DwellTarget::Key));
        let mut fire = false;
        if trigger {
            // The trigger is pressing: never also fire by dwell on this target.
            let d = &mut self.hands[hand].dwell;
            d.target = target;
            d.anchor = p;
            d.elapsed = 0.0;
            d.fired = true;
        } else {
            let needed = target.map_or(self.dwell_delay_s, |t| self.dwell_needed(t));
            let d = &mut self.hands[hand].dwell;
            let moved = (p[0] - d.anchor[0]).hypot(p[1] - d.anchor[1]) > DWELL_REST_RADIUS;
            if d.target != target {
                d.target = target;
                d.anchor = p;
                d.elapsed = 0.0;
                d.fired = false;
            } else if moved && !d.fired {
                // Still on the same key but not at rest: wait again. Once the
                // key has typed, wobbling inside it never types it a second
                // time: leave the key and come back for that.
                d.anchor = p;
                d.elapsed = 0.0;
            } else if target.is_some() && !d.fired {
                d.elapsed += dt;
                if d.elapsed >= needed {
                    d.fired = true;
                    fire = true;
                }
            }
        }
        let mut out = self.step(hand, pixel, trigger, false, release && !trigger);
        if fire {
            let second = self.step(hand, pixel, false, true, false);
            self.hands[hand].dwell.release_in = Some(DWELL_PRESS_S);
            out.events.extend(second.events);
            out.hide_requested |= second.hide_requested;
            out.key_pressed_haptic |= second.key_pressed_haptic;
            out.key_hovered_haptic |= second.key_hovered_haptic;
            out.top_action = out.top_action.or(second.top_action);
            out.chatbox_send = out.chatbox_send.or(second.chatbox_send);
            out.chatbox_typing = second.chatbox_typing.or(out.chatbox_typing);
            out.text_input_events.extend(second.text_input_events);
        }
        out
    }

    fn step(
        &mut self,
        hand: usize,
        pixel: Option<[f32; 2]>,
        trigger: bool,
        force_rising: bool,
        force_falling: bool,
    ) -> KeyboardFrameOutput {
        let mut out = KeyboardFrameOutput {
            hand,
            ..KeyboardFrameOutput::default()
        };
        if hand >= self.hands.len() {
            return out;
        }
        let prev_hovered = self.hands[hand].hovered;
        let prev_hovered_top = self.hands[hand].hovered_top;
        let hovered = pixel.and_then(|p| self.hit_test_hover(p));
        let hovered_top = pixel.and_then(|p| top_bar_hit_test(p, self.mode));
        self.hands[hand].hovered = hovered;
        self.hands[hand].hovered_top = hovered_top;
        out.key_hovered_haptic = (hovered.is_some() && hovered != prev_hovered)
            || (hovered_top.is_some() && hovered_top != prev_hovered_top);

        let rising = force_rising || (trigger && !self.hands[hand].prev_trigger);
        let falling = force_falling || (!trigger && self.hands[hand].prev_trigger);
        if !force_rising && !force_falling {
            self.hands[hand].prev_trigger = trigger;
        }

        if pixel.is_none() {
            self.release_held_for_hand(hand, &mut out.events);
            return out;
        }

        if rising {
            if let Some(action) = hovered_top {
                out.top_action = Some(action);
                out.key_pressed_haptic = true;
                match action {
                    KeyboardTopAction::ModePc => {
                        if self.mode != KeyboardMode::Pc {
                            self.chat_dead = None;
                            self.latched_mod_codes = [None; 4];
                            self.mods_in_use = 0;
                            self.mode = KeyboardMode::Pc;
                            if self.typing_notified {
                                self.typing_notified = false;
                                out.chatbox_typing = Some(false);
                            }
                        }
                    }
                    KeyboardTopAction::ModeVrc => {
                        if self.mode != KeyboardMode::VrcChat {
                            out.events
                                .extend(self.release_all_keys_keeping_trigger(hand));
                            self.latched_mod_codes = [None; 4];
                            self.mods_in_use = 0;
                            self.mode = KeyboardMode::VrcChat;
                        }
                    }
                    KeyboardTopAction::ToggleDwell => {
                        let on = !self.dwell_enabled;
                        self.set_dwell_enabled(on);
                    }
                    KeyboardTopAction::ToggleLayout => {
                        self.chat_dead = None;
                        self.layout_lang = self.layout_lang.toggled();
                    }
                    KeyboardTopAction::ToggleCompact => {
                        out.events
                            .extend(self.release_all_keys_keeping_trigger(hand));
                        self.full_layout = !self.full_layout;
                        self.layout = build_layout_for(self.full_layout);
                        self.hands[0].hovered = None;
                        self.hands[1].hovered = None;
                    }
                    KeyboardTopAction::ChatClear => {
                        self.chat_dead = None;
                        self.chat_buffer.clear();
                        if self.mode == KeyboardMode::AppText {
                            out.text_input_events.push((
                                self.app_text_session_id,
                                snail_protocol::TextInputAction::Clear,
                                String::new(),
                            ));
                        } else if self.typing_notified {
                            self.typing_notified = false;
                            out.chatbox_typing = Some(false);
                        }
                    }
                    KeyboardTopAction::ChatSend => {
                        self.chat_dead = None;
                        if self.mode == KeyboardMode::AppText {
                            out.text_input_events.push((
                                self.app_text_session_id,
                                snail_protocol::TextInputAction::Submit,
                                String::new(),
                            ));
                            self.chat_buffer.clear();
                            out.hide_requested = true;
                        } else {
                            if !self.chat_buffer.is_empty() {
                                out.chatbox_send = Some(std::mem::take(&mut self.chat_buffer));
                            }
                            if self.typing_notified {
                                self.typing_notified = false;
                                out.chatbox_typing = Some(false);
                            }
                        }
                    }
                }
                return out;
            }
            if let Some(idx) = hovered {
                if matches!(self.mode, KeyboardMode::VrcChat | KeyboardMode::AppText) {
                    let is_app_text = self.mode == KeyboardMode::AppText;
                    match effective_key_kind(&self.layout[idx], self.full_layout, self.layout_lang)
                    {
                        KeyKind::Hide => {
                            if is_app_text {
                                out.text_input_events.push((
                                    self.app_text_session_id,
                                    snail_protocol::TextInputAction::Dismiss,
                                    String::new(),
                                ));
                            }
                            out.hide_requested = true;
                            out.key_pressed_haptic = true;
                        }
                        KeyKind::StickyModifier { code, mask } => {
                            // Only the modifiers that change the character.
                            let altgr =
                                code == KEY_RIGHTALT && self.layout_lang != KeyboardLayout::En;
                            if mask == MOD_SHIFT || altgr {
                                let slot = mask.trailing_zeros() as usize;
                                if self.latched_mod_codes[slot].take().is_none() {
                                    self.latched_mod_codes[slot] = Some(code);
                                }
                                out.key_pressed_haptic = true;
                            }
                        }
                        KeyKind::CapsLock => {
                            self.caps_lock = !self.caps_lock;
                            out.key_pressed_haptic = true;
                        }
                        KeyKind::Normal(code) => {
                            let shift_active = self.latched_mod_codes[0].is_some();
                            let letters_upper = shift_active ^ self.caps_lock;
                            let altgr = self.altgr_latched();
                            if code == KEY_ESC && is_app_text {
                                self.chat_dead = None;
                                out.text_input_events.push((
                                    self.app_text_session_id,
                                    snail_protocol::TextInputAction::Dismiss,
                                    String::new(),
                                ));
                                out.hide_requested = true;
                            } else if code == KEY_BACKSPACE {
                                if self.chat_dead.take().is_none() {
                                    self.chat_buffer.pop();
                                    if is_app_text {
                                        out.text_input_events.push((
                                            self.app_text_session_id,
                                            snail_protocol::TextInputAction::Backspace,
                                            String::new(),
                                        ));
                                    }
                                }
                                if !is_app_text
                                    && self.chat_buffer.is_empty()
                                    && self.typing_notified
                                {
                                    self.typing_notified = false;
                                    out.chatbox_typing = Some(false);
                                }
                            } else if code == KEY_ENTER {
                                self.chat_dead = None;
                                if is_app_text {
                                    if self.app_text_multiline {
                                        if self.chat_buffer.len()
                                            < snail_protocol::MAX_TEXT_INPUT_BYTES
                                        {
                                            self.chat_buffer.push('\n');
                                        }
                                        out.text_input_events.push((
                                            self.app_text_session_id,
                                            snail_protocol::TextInputAction::Insert,
                                            "\n".to_owned(),
                                        ));
                                    } else {
                                        out.text_input_events.push((
                                            self.app_text_session_id,
                                            snail_protocol::TextInputAction::Submit,
                                            String::new(),
                                        ));
                                        self.chat_buffer.clear();
                                        out.hide_requested = true;
                                    }
                                } else {
                                    if !self.chat_buffer.is_empty() {
                                        out.chatbox_send =
                                            Some(std::mem::take(&mut self.chat_buffer));
                                    }
                                    if self.typing_notified {
                                        self.typing_notified = false;
                                        out.chatbox_typing = Some(false);
                                    }
                                }
                            } else if let Some(ch_str) = chatbox_char_for_key(
                                &self.layout[idx],
                                self.layout_lang,
                                shift_active,
                                letters_upper,
                                altgr,
                            ) {
                                if is_dead_key(self.layout_lang, code, altgr)
                                    && self.chat_dead.is_none()
                                {
                                    self.chat_dead = Some(ch_str);
                                } else if is_app_text {
                                    let inserted = self.compose_chat(ch_str);
                                    if !inserted.is_empty() {
                                        if self.chat_buffer.len() + inserted.len()
                                            <= snail_protocol::MAX_TEXT_INPUT_BYTES
                                        {
                                            self.chat_buffer.push_str(&inserted);
                                        }
                                        out.text_input_events.push((
                                            self.app_text_session_id,
                                            snail_protocol::TextInputAction::Insert,
                                            inserted,
                                        ));
                                    }
                                } else {
                                    self.push_chat(ch_str);
                                }
                                if !is_app_text && !self.typing_notified {
                                    self.typing_notified = true;
                                    out.chatbox_typing = Some(true);
                                }
                            }
                            self.latched_mod_codes[0] = None;
                            self.latched_mod_codes[2] = None;
                            out.key_pressed_haptic = true;
                        }
                    }
                    return out;
                }
                match effective_key_kind(&self.layout[idx], self.full_layout, self.layout_lang) {
                    KeyKind::Normal(code) => {
                        self.release_held_for_hand(hand, &mut out.events);
                        // The modifiers latched now apply to this key.
                        for (slot, latched) in self.latched_mod_codes.iter().enumerate() {
                            if latched.is_some() {
                                self.mods_in_use |= 1 << slot;
                            }
                        }
                        if self.held_count.increment(code) {
                            out.events.push((code, true));
                        }
                        self.hands[hand].held = Some((idx, code));
                        out.key_pressed_haptic = true;
                    }
                    KeyKind::StickyModifier { code, mask } => {
                        let slot = mask.trailing_zeros() as usize;
                        if let Some(prev_code) = self.latched_mod_codes[slot].take() {
                            self.mods_in_use &= !(1 << slot);
                            out.events.push((prev_code, false));
                        } else {
                            self.latched_mod_codes[slot] = Some(code);
                            out.events.push((code, true));
                        }
                        out.key_pressed_haptic = true;
                    }
                    KeyKind::CapsLock => {
                        self.release_held_for_hand(hand, &mut out.events);
                        if self.held_count.increment(KEY_CAPSLOCK) {
                            out.events.push((KEY_CAPSLOCK, true));
                            self.caps_lock = !self.caps_lock;
                        }
                        self.hands[hand].held = Some((idx, KEY_CAPSLOCK));
                        out.key_pressed_haptic = true;
                    }
                    KeyKind::Hide => {
                        out.hide_requested = true;
                        out.key_pressed_haptic = true;
                    }
                }
            }
        } else if falling {
            self.release_held_for_hand(hand, &mut out.events);
        }

        out
    }

    /// Composes `text` with any pending dead-key accent.
    fn compose_chat(&mut self, text: &str) -> String {
        match self.chat_dead.take() {
            None => text.to_owned(),
            Some(accent) => match compose(accent, text) {
                Some(composed) => composed.to_owned(),
                None if text == " " => accent.to_owned(),
                None => format!("{accent}{text}"),
            },
        }
    }

    /// Appends to the chatbox, applying a pending accent: accent + vowel
    /// composes, accent + space is the bare accent.
    fn push_chat(&mut self, text: &str) {
        let full = self.compose_chat(text);
        if self.chat_buffer.len() + full.len() <= snail_protocol::MAX_CHATBOX_BYTES {
            self.chat_buffer.push_str(&full);
        }
    }

    fn release_all_keys_keeping_trigger(&mut self, active_hand: usize) -> Vec<(u16, bool)> {
        let mut events = Vec::new();
        for hand in 0..self.hands.len() {
            if let Some((_, code)) = self.hands[hand].held.take() {
                if self.held_count.decrement(code) {
                    events.push((code, false));
                }
            }
            if hand != active_hand {
                self.hands[hand].prev_trigger = false;
            }
        }
        self.chat_dead = None;
        self.held_count.clear();
        self.mods_in_use = 0;
        for slot in &mut self.latched_mod_codes {
            if let Some(mod_code) = slot.take() {
                if self.mode == KeyboardMode::Pc {
                    events.push((mod_code, false));
                }
            }
        }
        events
    }

    /// Releases any key held by `hand` (applying the shared sticky-modifier
    /// unlatch rule) and clears its hover and trigger state.
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn release_hand(&mut self, hand: usize) -> Vec<(u16, bool)> {
        let mut events = Vec::new();
        if hand >= self.hands.len() {
            return events;
        }
        self.release_held_for_hand(hand, &mut events);
        self.hands[hand].hovered = None;
        self.hands[hand].prev_trigger = false;
        self.hands[hand].dwell = DwellState::default();
        events
    }

    /// Releases any currently held keys across both hands and all latched
    /// sticky modifiers, emitting at most one `up` per keycode.
    pub(crate) fn release_all(&mut self) -> Vec<(u16, bool)> {
        let mut events = Vec::new();
        for hand in 0..self.hands.len() {
            if let Some((_, code)) = self.hands[hand].held.take() {
                if self.held_count.decrement(code) {
                    events.push((code, false));
                }
            }
            self.hands[hand].hovered = None;
            self.hands[hand].hovered_top = None;
            self.hands[hand].prev_trigger = false;
            self.hands[hand].dwell = DwellState::default();
        }
        self.chat_dead = None;
        self.held_count.clear();
        self.mods_in_use = 0;
        for slot in &mut self.latched_mod_codes {
            if let Some(mod_code) = slot.take() {
                if self.mode == KeyboardMode::Pc {
                    events.push((mod_code, false));
                }
            }
        }
        events
    }
}

pub(super) fn is_typing_island(kind: KeyKind, is_letter: bool) -> bool {
    if is_letter {
        return true;
    }
    matches!(
        kind,
        KeyKind::Normal(
            KEY_1
                | KEY_2
                | KEY_3
                | KEY_4
                | KEY_5
                | KEY_6
                | KEY_7
                | KEY_8
                | KEY_9
                | KEY_0
                | KEY_MINUS
                | KEY_EQUAL
                | KEY_BACKSPACE
                | KEY_LEFTBRACE
                | KEY_RIGHTBRACE
                | KEY_ENTER
                | KEY_SEMICOLON
                | KEY_APOSTROPHE
                | KEY_GRAVE
                | KEY_BACKSLASH
                | KEY_COMMA
                | KEY_DOT
                | KEY_SLASH
                | KEY_102ND
                | KEY_SPACE
        )
    )
}

#[derive(Clone, Debug, Eq, PartialEq)]
struct KeyboardBaseCacheKey {
    modifiers: u8,
    caps_lock: bool,
    mode: KeyboardMode,
    layout: KeyboardLayout,
    full_layout: bool,
    glass_blur: bool,
    language: Language,
    chat_buffer: String,
    dwell: bool,
}

impl From<&KeyboardVisualState> for KeyboardBaseCacheKey {
    fn from(s: &KeyboardVisualState) -> Self {
        Self {
            modifiers: s.modifiers,
            caps_lock: s.caps_lock,
            mode: s.mode,
            layout: s.layout,
            full_layout: s.full_layout,
            glass_blur: s.glass_blur,
            language: s.language,
            chat_buffer: s.chat_buffer.clone(),
            dwell: s.dwell,
        }
    }
}

/// Renders the virtual keyboard canvas on the menu background thread.
pub(crate) struct KeyboardPainter {
    canvas: Canvas,
    fonts: Fonts,
    appearance: Appearance,
    theme: Theme,
    compact_layout: Vec<KeySpec>,
    full_layout: Vec<KeySpec>,
    base_key: Option<KeyboardBaseCacheKey>,
    base_pixels: Vec<[u8; 4]>,
    last_state: Option<KeyboardVisualState>,
}

impl KeyboardPainter {
    pub(crate) fn new(appearance: Appearance) -> Result<Self, snail_ui::FontError> {
        Ok(Self {
            canvas: Canvas::new(KEYBOARD_WIDTH, KEYBOARD_HEIGHT),
            fonts: Fonts::with_set(appearance.font_category().set())?,
            appearance,
            theme: appearance.theme(),
            compact_layout: build_layout_for(false),
            full_layout: build_layout_for(true),
            base_key: None,
            base_pixels: Vec::new(),
            last_state: None,
        })
    }

    pub(crate) fn paint(&mut self, state: KeyboardVisualState) -> &Canvas {
        self.fonts.set_language(state.language);
        let active_layout = if state.full_layout {
            &self.full_layout
        } else {
            &self.compact_layout
        };
        if super::vision_keyboard::ENABLED {
            let key = KeyboardBaseCacheKey::from(&state);
            if self.base_key.as_ref() == Some(&key)
                && self.base_pixels.len() == self.canvas.pixels().len()
            {
                if let Some(prev) = &self.last_state {
                    // Dirty-rect keycap repaint: only restore & repaint changed keys/top buttons.
                    let mut dirty_keys = [None; 8];
                    let mut dk_len = 0;
                    for candidate in [
                        prev.hovered[0],
                        prev.hovered[1],
                        prev.pressed[0],
                        prev.pressed[1],
                        state.hovered[0],
                        state.hovered[1],
                        state.pressed[0],
                        state.pressed[1],
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if candidate < active_layout.len()
                            && !dirty_keys[..dk_len].contains(&Some(candidate))
                        {
                            dirty_keys[dk_len] = Some(candidate);
                            dk_len += 1;
                        }
                    }
                    for &idx in dirty_keys[..dk_len].iter().flatten() {
                        let was_h = prev.hovered.contains(&Some(idx));
                        let was_p = prev.pressed.contains(&Some(idx));
                        let now_h = state.hovered.contains(&Some(idx));
                        let now_p = state.pressed.contains(&Some(idx));
                        let was_r = ring_of_key(prev, idx);
                        let now_r = ring_of_key(&state, idx);
                        if (was_h, was_p, was_r) == (now_h, now_p, now_r) {
                            continue;
                        }
                        let damage = active_layout[idx].rect.inset(-3.0);
                        self.canvas.copy_rect_from(damage, &self.base_pixels);
                        if now_h || now_p || now_r > 0 {
                            let old_clip = self.canvas.set_clip(damage);
                            super::vision_keyboard::paint_key(
                                &mut self.canvas,
                                &mut self.fonts,
                                &active_layout[idx],
                                idx,
                                &state,
                            );
                            self.canvas.set_clip(old_clip);
                        }
                    }

                    let mut dirty_top = [None; 4];
                    let mut dt_len = 0;
                    for candidate in [
                        prev.hovered_top[0],
                        prev.hovered_top[1],
                        state.hovered_top[0],
                        state.hovered_top[1],
                        prev.dwell_top[0].map(|(a, _)| a),
                        prev.dwell_top[1].map(|(a, _)| a),
                        state.dwell_top[0].map(|(a, _)| a),
                        state.dwell_top[1].map(|(a, _)| a),
                    ]
                    .into_iter()
                    .flatten()
                    {
                        if !dirty_top[..dt_len].contains(&Some(candidate)) {
                            dirty_top[dt_len] = Some(candidate);
                            dt_len += 1;
                        }
                    }
                    if dt_len > 0 {
                        let buttons = top_bar_buttons(state.mode);
                        for &action in dirty_top[..dt_len].iter().flatten() {
                            let was_h = prev.hovered_top.contains(&Some(action));
                            let now_h = state.hovered_top.contains(&Some(action));
                            let was_r = ring_of_top(prev, action);
                            let now_r = ring_of_top(&state, action);
                            if (was_h, was_r) == (now_h, now_r) {
                                continue;
                            }
                            let Some((rect, _)) = buttons.iter().find(|(_, a)| *a == action) else {
                                continue;
                            };
                            let damage = rect.inset(-3.0);
                            self.canvas.copy_rect_from(damage, &self.base_pixels);
                            if now_h || now_r > 0 {
                                let old_clip = self.canvas.set_clip(damage);
                                super::vision_keyboard::paint_top_button(
                                    &mut self.canvas,
                                    &mut self.fonts,
                                    &state,
                                    *rect,
                                    action,
                                );
                                self.canvas.set_clip(old_clip);
                            }
                        }
                    }
                    self.last_state = Some(state);
                    return &self.canvas;
                }
            }

            // Neutral base pass cached for instant subsequent hover transitions.
            let base_state = KeyboardVisualState {
                hovered: [None, None],
                pressed: [None, None],
                hovered_top: [None, None],
                dwell_key: [None, None],
                dwell_top: [None, None],
                ..state.clone()
            };
            super::vision_keyboard::paint_keyboard(
                &mut self.canvas,
                &mut self.fonts,
                active_layout,
                &base_state,
            );
            self.base_pixels.clear();
            self.base_pixels.extend_from_slice(self.canvas.pixels());
            self.base_key = Some(key);

            // Overlay active hover/press states on top of base snapshot.
            let mut active_keys = [None; 4];
            let mut ak_len = 0;
            for idx in [
                state.hovered[0],
                state.hovered[1],
                state.pressed[0],
                state.pressed[1],
            ]
            .into_iter()
            .flatten()
            {
                if idx < active_layout.len() && !active_keys[..ak_len].contains(&Some(idx)) {
                    active_keys[ak_len] = Some(idx);
                    ak_len += 1;
                }
            }
            for &idx in active_keys[..ak_len].iter().flatten() {
                let damage = active_layout[idx].rect.inset(-3.0);
                let old_clip = self.canvas.set_clip(damage);
                super::vision_keyboard::paint_key(
                    &mut self.canvas,
                    &mut self.fonts,
                    &active_layout[idx],
                    idx,
                    &state,
                );
                self.canvas.set_clip(old_clip);
            }
            let buttons = top_bar_buttons(state.mode);
            let mut painted_top = [None; 2];
            for (i, action) in state.hovered_top.into_iter().enumerate() {
                let Some(action) = action else { continue };
                if i > 0 && painted_top[0] == Some(action) {
                    continue;
                }
                painted_top[i] = Some(action);
                if let Some((rect, _)) = buttons.iter().find(|(_, a)| *a == action) {
                    let damage = rect.inset(-3.0);
                    let old_clip = self.canvas.set_clip(damage);
                    super::vision_keyboard::paint_top_button(
                        &mut self.canvas,
                        &mut self.fonts,
                        &state,
                        *rect,
                        action,
                    );
                    self.canvas.set_clip(old_clip);
                }
            }
            self.last_state = Some(state);
            return &self.canvas;
        }
        self.canvas.clear(Color::TRANSPARENT);
        let bounds = self.canvas.bounds();
        self.canvas
            .fill_rounded_rect(bounds, 28.0, self.appearance.lens_plate());
        self.canvas.stroke_rounded_rect(
            bounds.inset(1.0),
            27.0,
            1.5,
            self.theme.liquid_rim.with_alpha(110),
        );
        let sheen = Rect::new(bounds.x + 28.0, bounds.y + 4.0, bounds.w - 56.0, 2.5);
        self.canvas
            .fill_rounded_rect(sheen, 1.25, Color::WHITE.with_alpha(50));

        // Unified sunken segmented pool enclosing the PC Keys / VRC Chat mode pills.
        let mode_pool = Rect::new(14.0, 8.0, 290.0, 52.0);
        paint_pool(&mut self.canvas, &self.theme, mode_pool, mode_pool.h * 0.5);

        // Top bar: PC / VRC Chat mode, EN / ES / LATAM layout, and Chatbox buffer + Send/Clear.
        for (rect, action) in top_bar_buttons(state.mode) {
            let active = matches!(
                (action, state.mode),
                (KeyboardTopAction::ModePc, KeyboardMode::Pc)
                    | (KeyboardTopAction::ModeVrc, KeyboardMode::VrcChat)
            );
            let hovered = state.hovered_top.contains(&Some(action));
            let pill_r = rect.h * 0.5;
            let fg = match action {
                KeyboardTopAction::ModePc | KeyboardTopAction::ModeVrc => {
                    if active {
                        paint_liquid(&mut self.canvas, &self.theme, rect, pill_r);
                        if hovered {
                            self.canvas.fill_rounded_rect(
                                rect,
                                pill_r,
                                Color::WHITE.with_alpha(28),
                            );
                        }
                        self.theme.liquid_ink
                    } else if hovered {
                        self.canvas
                            .fill_rounded_rect(rect, pill_r, self.theme.surface_hover);
                        self.theme.text
                    } else {
                        self.theme.text_dim
                    }
                }
                KeyboardTopAction::ToggleDwell if state.dwell => {
                    paint_liquid(&mut self.canvas, &self.theme, rect, pill_r);
                    if hovered {
                        self.canvas
                            .fill_rounded_rect(rect, pill_r, Color::WHITE.with_alpha(28));
                    }
                    self.theme.liquid_ink
                }
                KeyboardTopAction::ToggleLayout
                | KeyboardTopAction::ToggleCompact
                | KeyboardTopAction::ToggleDwell
                | KeyboardTopAction::ChatClear => {
                    paint_pool(&mut self.canvas, &self.theme, rect, 16.0);
                    if hovered {
                        self.canvas
                            .fill_rounded_rect(rect, 16.0, self.theme.surface_hover);
                        self.canvas.stroke_rounded_rect(
                            rect,
                            16.0,
                            1.5,
                            self.theme.liquid_rim.with_alpha(160),
                        );
                    }
                    self.theme.text
                }
                KeyboardTopAction::ChatSend => {
                    if !state.chat_buffer.is_empty() {
                        paint_liquid(&mut self.canvas, &self.theme, rect, pill_r);
                        if hovered {
                            self.canvas.fill_rounded_rect(
                                rect,
                                pill_r,
                                Color::WHITE.with_alpha(28),
                            );
                        }
                        self.theme.liquid_ink
                    } else {
                        paint_pool(&mut self.canvas, &self.theme, rect, pill_r);
                        if hovered {
                            self.canvas
                                .fill_rounded_rect(rect, pill_r, self.theme.surface_hover);
                            self.theme.text
                        } else {
                            self.theme.text_dim
                        }
                    }
                }
            };
            let text = match action {
                KeyboardTopAction::ModePc => TextId::KeyboardModePc.text(state.language),
                KeyboardTopAction::ModeVrc => TextId::KeyboardModeVrc.text(state.language),
                KeyboardTopAction::ToggleLayout => match state.layout {
                    KeyboardLayout::En => "EN",
                    KeyboardLayout::Es => "ES",
                    KeyboardLayout::Latam => "LATAM",
                },
                KeyboardTopAction::ToggleCompact => "F1-F12",
                KeyboardTopAction::ToggleDwell => "",
                KeyboardTopAction::ChatClear => TextId::ChatboxClear.text(state.language),
                KeyboardTopAction::ChatSend => TextId::ChatboxSend.text(state.language),
            };
            if action == KeyboardTopAction::ToggleDwell {
                super::vision_keyboard::paint_pencil(&mut self.canvas, rect, fg);
            }
            self.fonts.draw_in(
                &mut self.canvas,
                TextStyle::new(18.0, Weight::Bold, fg),
                rect,
                Align::Center,
                text,
            );
        }

        if matches!(state.mode, KeyboardMode::VrcChat | KeyboardMode::AppText) {
            let box_rect = Rect::new(406.0, 12.0, 758.0, 44.0);
            paint_pool(&mut self.canvas, &self.theme, box_rect, 16.0);
            let char_count = state.chat_buffer.chars().count();
            let count_str = if state.mode == KeyboardMode::AppText {
                "VR".to_owned()
            } else {
                format!("{char_count}/144")
            };
            let count_color = if state.mode == KeyboardMode::VrcChat && char_count >= 128 {
                self.theme.warning
            } else {
                self.theme.text_dim
            };
            self.fonts.draw_in(
                &mut self.canvas,
                TextStyle::new(15.0, Weight::Bold, count_color),
                Rect::new(box_rect.right() - 94.0, box_rect.y, 80.0, box_rect.h),
                Align::End,
                &count_str,
            );

            let (display, color) = if state.chat_buffer.is_empty() {
                (
                    TextId::ChatboxPlaceholder.text(state.language).to_owned(),
                    self.theme.text_dim,
                )
            } else if state.password_masked {
                ("*".repeat(char_count), self.theme.text)
            } else {
                (drawable_text(&state.chat_buffer), self.theme.text)
            };
            let style = TextStyle::new(19.0, Weight::Medium, color);
            let text_w = box_rect.w - 116.0;
            let fit = self.fonts.ellipsize(style, &display, text_w);
            self.fonts.draw_in(
                &mut self.canvas,
                style,
                Rect::new(box_rect.x + 14.0, box_rect.y, text_w, box_rect.h),
                Align::Start,
                &fit,
            );
        }

        self.canvas.fill_rounded_rect(
            Rect::new(
                18.0,
                TOP_BAR_HEIGHT - 1.0,
                KEYBOARD_WIDTH as f32 - 36.0,
                1.0,
            ),
            0.5,
            self.theme.border.with_alpha(95),
        );

        let shift_active = state.modifiers & MOD_SHIFT != 0;
        let letters_upper = shift_active ^ state.caps_lock;

        for (idx, spec) in active_layout.iter().enumerate() {
            let kind = effective_key_kind(spec, state.full_layout, state.layout);
            let is_pressed = state.pressed.contains(&Some(idx));
            let is_hovered = state.hovered.contains(&Some(idx));
            let is_latched = match kind {
                // AltGr and Left Alt share MOD_ALT; light only the one actually latched.
                KeyKind::StickyModifier {
                    code: KEY_LEFTALT, ..
                } if state.modifiers & MOD_ALTGR != 0 => false,
                KeyKind::StickyModifier {
                    code: KEY_RIGHTALT, ..
                } if state.layout != KeyboardLayout::En && state.modifiers & MOD_ALTGR == 0 => {
                    false
                }
                KeyKind::StickyModifier { mask, .. } => state.modifiers & mask != 0,
                KeyKind::CapsLock => state.caps_lock,
                _ => false,
            };
            let is_hide = matches!(kind, KeyKind::Hide);
            let radius = 12.0;

            let text_color = if is_pressed {
                self.canvas
                    .fill_rounded_rect(spec.rect, radius, self.theme.accent);
                self.canvas
                    .stroke_rounded_rect(spec.rect, radius, 1.5, self.theme.accent_hover);
                self.theme.on_accent
            } else if is_latched {
                paint_liquid(&mut self.canvas, &self.theme, spec.rect, radius);
                self.theme.liquid_ink
            } else if is_hide {
                if is_hovered {
                    self.canvas.fill_rounded_rect(
                        spec.rect,
                        radius,
                        self.theme.danger.with_alpha(210),
                    );
                    self.theme.on_accent
                } else {
                    self.canvas.fill_rounded_rect(
                        spec.rect,
                        radius,
                        self.theme.danger.with_alpha(48),
                    );
                    self.theme.danger
                }
            } else if is_hovered {
                self.canvas
                    .fill_rounded_rect(spec.rect, radius, self.theme.surface_hover);
                self.canvas
                    .stroke_rounded_rect(spec.rect, radius, 1.5, self.theme.liquid_rim);
                self.theme.text
            } else if is_typing_island(kind, spec.is_letter) {
                self.canvas
                    .fill_rounded_rect(spec.rect, radius, self.theme.surface);
                let cap_sheen = Rect::new(
                    spec.rect.x + 8.0,
                    spec.rect.y + 1.5,
                    (spec.rect.w - 16.0).max(4.0),
                    2.0,
                );
                self.canvas
                    .fill_rounded_rect(cap_sheen, 1.0, Color::WHITE.with_alpha(26));
                self.theme.text
            } else {
                self.canvas
                    .fill_rounded_rect(spec.rect, radius, self.theme.text.with_alpha(20));
                self.theme.text.with_alpha(215)
            };

            if spec.kind == KeyKind::Hide {
                draw_icon(
                    &mut self.canvas,
                    Icon::Close,
                    spec.rect.center(),
                    24.0,
                    text_color,
                );
                continue;
            }

            if matches!(
                spec.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTMETA,
                    ..
                }
            ) {
                draw_icon(
                    &mut self.canvas,
                    Icon::Snail,
                    spec.rect.center(),
                    46.0,
                    text_color,
                );
                continue;
            }

            let altgr = state.modifiers & MOD_ALTGR != 0;
            let label = if kind
                == (KeyKind::StickyModifier {
                    code: KEY_RIGHTALT,
                    mask: MOD_ALT,
                })
                && state.layout == KeyboardLayout::En
            {
                "Alt"
            } else {
                localized_labels(spec, state.layout, shift_active, letters_upper, altgr)
            };

            let label = match label {
                // The fonts have no euro sign.
                "€" => "EUR",
                // Both symbols, so it does not read as the left arrow.
                "<" if kind == KeyKind::Normal(KEY_102ND) => "< >",
                other => other,
            };

            let glyphs = label.chars().count();
            let font_size = if glyphs <= 1 {
                26.0
            } else if glyphs <= 3 {
                20.0
            } else {
                18.0
            };
            let weight = if is_pressed || is_latched || glyphs == 1 {
                Weight::Bold
            } else {
                Weight::Medium
            };
            let style = TextStyle::new(font_size, weight, text_color);
            self.fonts
                .draw_in(&mut self.canvas, style, spec.rect, Align::Center, label);
        }

        &self.canvas
    }
}

/// Renders the centered bottom keyboard trigger (Rocío orb at rest morphing
/// into a labeled pill on laser hover) on the menu background thread.
pub(crate) struct KeyboardBubblePainter {
    canvas: Canvas,
    appearance: Appearance,
}

impl KeyboardBubblePainter {
    pub(crate) fn new(appearance: Appearance) -> Self {
        Self {
            canvas: Canvas::new(KEYBOARD_BUBBLE_WIDTH, KEYBOARD_BUBBLE_HEIGHT),
            appearance,
        }
    }

    pub(crate) fn set_appearance(&mut self, appearance: Appearance) {
        self.appearance = appearance;
    }

    pub(crate) fn paint(&mut self, fonts: &mut Fonts, state: KeyboardBubbleVisualState) -> &Canvas {
        if super::vision_keyboard::ENABLED {
            super::vision_keyboard::paint_bubble(&mut self.canvas, fonts, state);
            return &self.canvas;
        }
        self.canvas.clear(Color::TRANSPARENT);
        let theme = self.appearance.theme();
        let liquid = self.appearance.liquid();
        let t = f32::from(state.morph_step.min(KEYBOARD_BUBBLE_MORPH_STEPS))
            / f32::from(KEYBOARD_BUBBLE_MORPH_STEPS);
        let cx = KEYBOARD_BUBBLE_WIDTH as f32 * 0.5;
        let cy = KEYBOARD_BUBBLE_HEIGHT as f32 * 0.5;
        let w = KEYBOARD_BUBBLE_ORB_PX + (KEYBOARD_BUBBLE_PILL_W_PX - KEYBOARD_BUBBLE_ORB_PX) * t;
        let h = KEYBOARD_BUBBLE_ORB_PX + (KEYBOARD_BUBBLE_PILL_H_PX - KEYBOARD_BUBBLE_ORB_PX) * t;
        let outer = Rect::new(cx - w * 0.5, cy - h * 0.5, w, h);

        let mut field = GooField::new(0.0);
        field.push(GooShape::rounded_rect(outer, h * 0.5));
        self.canvas.goo(&field, &liquid);

        let inner = outer.inset(13.0);
        let inner_r = inner.h * 0.5;
        self.canvas
            .fill_rounded_rect(inner, inner_r, self.appearance.lens_plate());
        let (stroke_w, stroke_col) = if state.hovered || t > 0.05 {
            (2.5, theme.accent)
        } else {
            (1.5, theme.liquid_rim.with_alpha(110))
        };
        self.canvas
            .stroke_rounded_rect(inner, inner_r, stroke_w, stroke_col);

        let icon_x = cx + (118.0 - cx) * t;
        draw_icon(
            &mut self.canvas,
            Icon::Keyboard,
            Point::new(icon_x, cy),
            52.0,
            theme.icon_on_lens,
        );

        let label_alpha = ((t - 0.35) / 0.55).clamp(0.0, 1.0);
        if label_alpha > 0.04 {
            let prev_clip = self.canvas.set_clip(inner.intersect(self.canvas.clip()));
            let alpha = (label_alpha * 255.0).round() as u8;
            let label_x = icon_x + 42.0;
            let label_rect = Rect::new(
                label_x,
                inner.y,
                (inner.right() - (icon_x + 56.0)).max(0.0),
                inner.h,
            );
            fonts.draw_in(
                &mut self.canvas,
                TextStyle::new(30.0, Weight::Bold, theme.text.with_alpha(alpha)),
                label_rect,
                Align::Start,
                TextId::ToolbarKeyboard.text(state.language),
            );
            self.canvas.set_clip(prev_clip);
        }

        &self.canvas
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_keys_fit_canvas_never_overlap_and_are_all_allowed() {
        for (full, min_keys) in [(false, 60_usize), (true, 75_usize)] {
            let layout = build_layout_for(full);
            assert!(
                layout.len() >= min_keys,
                "layout full={full} expected >= {min_keys} keys, got {}",
                layout.len()
            );
            for (i, a) in layout.iter().enumerate() {
                assert!(
                    a.rect.x >= WINDOW_RECT.x && a.rect.right() <= WINDOW_RECT.right(),
                    "full={full}: {a:?}"
                );
                assert!(
                    a.rect.y >= TOP_BAR_HEIGHT && a.rect.bottom() <= WINDOW_RECT.bottom(),
                    "full={full}: {a:?}"
                );
                assert!(a.rect.w > 0.0 && a.rect.h > 0.0);
                match a.kind {
                    KeyKind::Normal(code) | KeyKind::StickyModifier { code, .. } => {
                        assert!(
                            snail_protocol::keyboard_v1_key_allowed(code),
                            "key {} ({code}) must be allowed by KEYBOARD_V1",
                            a.label
                        );
                    }
                    KeyKind::CapsLock => {
                        assert!(snail_protocol::keyboard_v1_key_allowed(KEY_CAPSLOCK));
                    }
                    KeyKind::Hide => {}
                }
                for b in &layout[i + 1..] {
                    assert!(
                        a.rect.intersect(b.rect).is_empty(),
                        "keys {} and {} overlap",
                        a.label,
                        b.label
                    );
                }
            }
        }
    }

    fn label_for(layout: KeyboardLayout, code: u16, shift: bool, altgr: bool) -> &'static str {
        let keys = build_layout();
        let spec = keys
            .iter()
            .find(|k| matches!(k.kind, KeyKind::Normal(c) if c == code))
            .unwrap();
        localized_labels(spec, layout, shift, shift, altgr)
    }

    #[test]
    fn spanish_keycaps_follow_each_xkb_table() {
        use KeyboardLayout::{En, Es, Latam};
        // Same key position, three different characters.
        assert_eq!(label_for(En, KEY_3, true, false), "#");
        assert_eq!(label_for(Es, KEY_3, true, false), "·");
        assert_eq!(label_for(Latam, KEY_3, true, false), "#");
        assert_eq!(label_for(En, KEY_LEFTBRACE, false, false), "[");
        assert_eq!(label_for(Es, KEY_LEFTBRACE, false, false), "`");
        assert_eq!(label_for(Latam, KEY_LEFTBRACE, false, false), "´");
        // `@` lives on AltGr+2 in Spain and also AltGr+Q.
        assert_eq!(label_for(Es, KEY_2, false, true), "@");
        assert_eq!(label_for(Latam, KEY_Q, false, true), "@");
        assert_eq!(label_for(En, KEY_Q, false, true), "q");
    }

    #[test]
    fn chat_accents_compose_with_the_next_vowel() {
        assert_eq!(compose("´", "a"), Some("á"));
        assert_eq!(compose("¨", "U"), Some("Ü"));
        assert_eq!(compose("´", "n"), None);
        assert_eq!(compose("´", " "), None);
        let mut kb = KeyboardState::new();
        for (accent, next) in [(Some("´"), "o"), (Some("´"), " "), (Some("´"), "n")] {
            kb.chat_dead = accent;
            kb.push_chat(next);
        }
        assert_eq!(kb.chat_buffer, "ó´´n");
    }

    fn key_center(kb: &KeyboardState, pred: impl Fn(&KeySpec) -> bool) -> [f32; 2] {
        let c = kb.layout.iter().find(|k| pred(k)).unwrap().rect.center();
        [c.x, c.y]
    }

    #[test]
    fn sticky_shift_latches_and_auto_releases_after_letter() {
        let mut kb = KeyboardState::new();
        let shift_pt = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTSHIFT,
                    ..
                }
            )
        });
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));

        // Click Shift with right hand (1): latches and sends KEY_LEFTSHIFT down.
        let down = kb.update(1, Some(shift_pt), true);
        assert_eq!(down.hand, 1);
        assert_eq!(down.events, vec![(KEY_LEFTSHIFT, true)]);
        assert!(down.key_pressed_haptic);
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);
        let up = kb.update(1, Some(shift_pt), false);
        assert!(up.events.is_empty());
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);

        // Press and release A with left hand (0): shared Shift applies and unlatches on release.
        let a_down = kb.update(0, Some(a_pt), true);
        assert_eq!(a_down.hand, 0);
        assert_eq!(a_down.events, vec![(KEY_A, true)]);
        let a_up = kb.update(0, Some(a_pt), false);
        assert_eq!(a_up.events, vec![(KEY_A, false), (KEY_LEFTSHIFT, false)]);
        assert_eq!(kb.visual_state().modifiers, 0);
    }

    #[test]
    fn hide_key_requests_hide_and_release_all_clears_held_keys() {
        let mut kb = KeyboardState::new();
        let ctrl_pt = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTCTRL,
                    ..
                }
            )
        });
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let b_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_B)));
        let hide_c = key_center(&kb, |k| k.kind == KeyKind::Hide);
        let hide_pt = hide_c;

        kb.update(1, Some(ctrl_pt), true);
        kb.update(1, Some(ctrl_pt), false);
        kb.update(0, Some(a_pt), true);
        kb.update(1, Some(b_pt), true);
        let released = kb.release_all();
        assert_eq!(
            released,
            vec![(KEY_A, false), (KEY_B, false), (KEY_LEFTCTRL, false)]
        );
        assert_eq!(kb.visual_state().modifiers, 0);
        assert_eq!(kb.visual_state().pressed, [None, None]);

        let hide = kb.update(1, Some(hide_pt), true);
        assert!(hide.hide_requested);
        assert!(hide.events.is_empty());

        // ToggleCompact switches cleanly between Compact and Full layouts.
        let toggle_c = top_bar_buttons(KeyboardMode::Pc)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ToggleCompact)
            .unwrap()
            .0
            .center();
        assert!(!kb.visual_state().full_layout);
        kb.update(0, Some([toggle_c.x, toggle_c.y]), true);
        kb.update(0, Some([toggle_c.x, toggle_c.y]), false);
        assert!(kb.visual_state().full_layout);
        assert!(kb
            .layout
            .iter()
            .any(|k| matches!(k.kind, KeyKind::Normal(KEY_F1))));
    }

    #[test]
    fn two_hands_type_overlapping_keys_dedup_same_key_and_share_sticky_modifiers() {
        let mut kb = KeyboardState::new();
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let b_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_B)));
        let shift_pt = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTSHIFT,
                    ..
                }
            )
        });

        // 1. Overlapping A (left) and B (right) with latched Shift:
        //    Shift stays latched until the LAST normal key is released.
        assert_eq!(
            kb.update(0, Some(shift_pt), true).events,
            vec![(KEY_LEFTSHIFT, true)]
        );
        kb.update(0, Some(shift_pt), false);

        assert_eq!(kb.update(0, Some(a_pt), true).events, vec![(KEY_A, true)]);
        assert_eq!(kb.update(1, Some(b_pt), true).events, vec![(KEY_B, true)]);
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);

        // Release A while B is still held -> A up only, Shift stays latched!
        assert_eq!(kb.update(0, Some(a_pt), false).events, vec![(KEY_A, false)]);
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);

        // Release B -> B up AND Shift up!
        assert_eq!(
            kb.update(1, Some(b_pt), false).events,
            vec![(KEY_B, false), (KEY_LEFTSHIFT, false)]
        );
        assert_eq!(kb.visual_state().modifiers, 0);

        // 2. Both hands pressing the SAME key emits only one down and one up.
        let left_down = kb.update(0, Some(a_pt), true);
        assert_eq!(left_down.events, vec![(KEY_A, true)]);
        assert!(left_down.key_pressed_haptic);
        let right_down = kb.update(1, Some(a_pt), true);
        assert!(right_down.events.is_empty(), "no duplicate key down");
        assert!(right_down.key_pressed_haptic);

        // First hand releases -> no up yet.
        assert!(kb.update(0, Some(a_pt), false).events.is_empty());
        // Second hand releases -> single up emitted.
        assert_eq!(kb.update(1, Some(a_pt), false).events, vec![(KEY_A, false)]);

        // 3. Same key held by both hands + release_all emits a single up.
        kb.update(0, Some(a_pt), true);
        kb.update(1, Some(a_pt), true);
        assert_eq!(kb.release_all(), vec![(KEY_A, false)]);
    }

    #[test]
    fn shift_tapped_while_previous_key_is_still_held_waits_for_the_next_key() {
        // Fast two-handed typing: the right hand still holds the previous
        // letter when the left hand taps Shift for `Shift+7` (`/` on ES/LATAM).
        let mut kb = KeyboardState::new();
        kb.set_keyboard_layout(KeyboardLayout::Es);
        let h_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_H)));
        let seven_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_7)));
        let shift_pt = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTSHIFT,
                    ..
                }
            )
        });

        assert_eq!(kb.update(1, Some(h_pt), true).events, vec![(KEY_H, true)]);
        assert_eq!(
            kb.update(0, Some(shift_pt), true).events,
            vec![(KEY_LEFTSHIFT, true)]
        );
        kb.update(0, Some(shift_pt), false);

        // Letting go of H must not spend the Shift meant for the 7.
        assert_eq!(kb.update(1, Some(h_pt), false).events, vec![(KEY_H, false)]);
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);

        assert_eq!(
            kb.update(1, Some(seven_pt), true).events,
            vec![(KEY_7, true)]
        );
        assert_eq!(
            kb.update(1, Some(seven_pt), false).events,
            vec![(KEY_7, false), (KEY_LEFTSHIFT, false)]
        );
        assert_eq!(kb.visual_state().modifiers, 0);

        // A modifier the held key did use is still spent with it.
        kb.update(0, Some(shift_pt), true);
        kb.update(0, Some(shift_pt), false);
        kb.update(1, Some(h_pt), true);
        assert_eq!(
            kb.update(1, Some(h_pt), false).events,
            vec![(KEY_H, false), (KEY_LEFTSHIFT, false)]
        );
    }

    #[test]
    fn leaving_keyboard_releases_only_that_hand_and_prevents_reentry_press() {
        let mut kb = KeyboardState::new();
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let b_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_B)));

        assert_eq!(kb.update(0, Some(a_pt), true).events, vec![(KEY_A, true)]);
        assert_eq!(kb.update(1, Some(b_pt), true).events, vec![(KEY_B, true)]);

        // Left leaves keyboard while trigger stays held -> releases A only.
        assert_eq!(kb.update(0, None, true).events, vec![(KEY_A, false)]);
        assert!(kb.visual_state().pressed[0].is_none());
        assert!(kb.visual_state().pressed[1].is_some());

        // Left drifts back onto keyboard with trigger STILL held -> no spurious press.
        assert!(kb.update(0, Some(a_pt), true).events.is_empty());

        // Explicit release_hand on right releases B.
        assert_eq!(kb.release_hand(1), vec![(KEY_B, false)]);
    }

    #[test]
    fn caps_lock_double_press_does_not_desync_visual_state() {
        let mut kb = KeyboardState::new();
        let caps_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::CapsLock));
        let first = kb.update(0, Some(caps_pt), true);
        assert_eq!(first.events, vec![(KEY_CAPSLOCK, true)]);
        assert!(kb.visual_state().caps_lock);
        // Second hand pressing CapsLock while first still holds it sends no OS
        // down event, so visual caps_lock must stay true.
        let second = kb.update(1, Some(caps_pt), true);
        assert!(second.events.is_empty());
        assert!(kb.visual_state().caps_lock);
        assert!(kb.update(0, Some(caps_pt), false).events.is_empty());
        assert_eq!(
            kb.update(1, Some(caps_pt), false).events,
            vec![(KEY_CAPSLOCK, false)]
        );
    }

    #[test]
    fn painter_renders_distinct_idle_hovered_and_bubble_frames() {
        let mut painter = KeyboardPainter::new(Appearance::Nacar).unwrap();
        let idle = snail_ui::canvas_hash(painter.paint(KeyboardVisualState::default()));
        let shifted = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
            hovered: [Some(0), Some(5)],
            modifiers: MOD_SHIFT,
            ..KeyboardVisualState::default()
        }));
        assert_ne!(idle, shifted);

        // Bubble renders distinctly across all 4 appearances, orb->pill morph steps, and languages.
        let mut idle_hashes = Vec::new();
        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            let mut bp = KeyboardBubblePainter::new(appearance);
            let h_orb = snail_ui::canvas_hash(bp.paint(
                &mut fonts,
                KeyboardBubbleVisualState {
                    hovered: false,
                    morph_step: 0,
                    language: Language::English,
                    glass_blur: false,
                },
            ));
            let h_pill_en = snail_ui::canvas_hash(bp.paint(
                &mut fonts,
                KeyboardBubbleVisualState {
                    hovered: true,
                    morph_step: KEYBOARD_BUBBLE_MORPH_STEPS,
                    language: Language::English,
                    glass_blur: false,
                },
            ));
            let h_pill_es = snail_ui::canvas_hash(bp.paint(
                &mut fonts,
                KeyboardBubbleVisualState {
                    hovered: true,
                    morph_step: KEYBOARD_BUBBLE_MORPH_STEPS,
                    language: Language::Spanish,
                    glass_blur: false,
                },
            ));
            assert_ne!(h_orb, h_pill_en, "{appearance:?} hover morph must repaint");
            assert_ne!(h_pill_en, h_pill_es, "{appearance:?} language must repaint");
            // Corners stay transparent so the liquid capsule floats cleanly.
            assert_eq!(
                bp.paint(&mut fonts, KeyboardBubbleVisualState::default())
                    .pixel(0, 0),
                [0; 4]
            );
            idle_hashes.push(h_orb);
        }
        if !crate::menu::vision_keyboard::ENABLED {
            for i in 0..idle_hashes.len() {
                for j in (i + 1)..idle_hashes.len() {
                    assert_ne!(idle_hashes[i], idle_hashes[j]);
                }
            }
        }
    }

    #[test]
    fn vrc_chat_mode_and_spanish_layout_type_into_chatbox_buffer() {
        let mut kb = KeyboardState::new();
        let vrc_btn = top_bar_buttons(KeyboardMode::Pc)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ModeVrc)
            .unwrap()
            .0
            .center();
        let lang_btn = top_bar_buttons(KeyboardMode::VrcChat)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ToggleLayout)
            .unwrap()
            .0
            .center();
        let send_btn = top_bar_buttons(KeyboardMode::VrcChat)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ChatSend)
            .unwrap()
            .0
            .center();

        assert_eq!(
            kb.update(0, Some([vrc_btn.x, vrc_btn.y]), true).top_action,
            Some(KeyboardTopAction::ModeVrc)
        );
        kb.update(0, Some([vrc_btn.x, vrc_btn.y]), false);
        assert_eq!(kb.mode(), KeyboardMode::VrcChat);

        kb.update(0, Some([lang_btn.x, lang_btn.y]), true);
        kb.update(0, Some([lang_btn.x, lang_btn.y]), false);
        assert_eq!(kb.keyboard_layout(), KeyboardLayout::Es);

        let n_tilde = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_SEMICOLON)));
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));

        let out = kb.update(0, Some(n_tilde), true);
        assert!(
            out.events.is_empty(),
            "VRC mode should not emit OS evdev keys"
        );
        assert_eq!(out.chatbox_typing, Some(true));
        kb.update(0, Some(n_tilde), false);

        kb.update(0, Some(a_pt), true);
        kb.update(0, Some(a_pt), false);
        assert_eq!(kb.visual_state().chat_buffer, "ña");

        let sent = kb.update(0, Some([send_btn.x, send_btn.y]), true);
        assert_eq!(sent.chatbox_send.as_deref(), Some("ña"));
        assert_eq!(sent.chatbox_typing, Some(false));
        assert!(kb.visual_state().chat_buffer.is_empty());
    }

    #[test]
    fn keyboard_painter_renders_all_appearances_in_pc_and_vrc_modes() {
        let mut hashes = Vec::new();
        for appearance in Appearance::ALL {
            let mut painter = KeyboardPainter::new(appearance).unwrap();
            let pc_hash = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
                modifiers: MOD_SHIFT,
                hovered: [Some(18), None],
                pressed: [None, Some(22)],
                ..KeyboardVisualState::default()
            }));
            let vrc_hash = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
                mode: KeyboardMode::VrcChat,
                language: Language::Spanish,
                chat_buffer: "Hola VRChat".to_owned(),
                hovered_top: [Some(KeyboardTopAction::ChatSend), None],
                ..KeyboardVisualState::default()
            }));
            assert_ne!(pc_hash, vrc_hash);
            hashes.push(vrc_hash);
        }
        if !crate::menu::vision_keyboard::ENABLED {
            for i in 0..hashes.len() {
                for j in (i + 1)..hashes.len() {
                    assert_ne!(hashes[i], hashes[j]);
                }
            }
        }
    }

    #[test]
    fn vrc_chat_sticky_modifiers_do_not_corrupt_or_leak_into_pc_mode() {
        let mut kb = KeyboardState::new();
        let vrc_btn = top_bar_buttons(KeyboardMode::Pc)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ModeVrc)
            .unwrap()
            .0
            .center();
        let pc_btn = top_bar_buttons(KeyboardMode::VrcChat)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ModePc)
            .unwrap()
            .0
            .center();
        let shift_pt = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    mask: MOD_SHIFT,
                    ..
                }
            )
        });
        let ctrl_pt = key_center(&kb, |k| {
            matches!(k.kind, KeyKind::StickyModifier { mask: MOD_CTRL, .. })
        });
        let alt_pt = key_center(&kb, |k| {
            matches!(k.kind, KeyKind::StickyModifier { mask: MOD_ALT, .. })
        });
        let meta_pt = key_center(&kb, |k| {
            matches!(k.kind, KeyKind::StickyModifier { mask: MOD_META, .. })
        });
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));

        // Switch to VrcChat mode.
        kb.update(0, Some([vrc_btn.x, vrc_btn.y]), true);
        kb.update(0, Some([vrc_btn.x, vrc_btn.y]), false);
        assert_eq!(kb.mode(), KeyboardMode::VrcChat);

        // Ctrl/Alt/Meta must not latch in VrcChat mode.
        for pt in [ctrl_pt, alt_pt, meta_pt] {
            let out = kb.update(0, Some(pt), true);
            assert!(out.events.is_empty());
            kb.update(0, Some(pt), false);
            assert_eq!(kb.visual_state().modifiers, 0);
        }

        // Shift latches visually in VrcChat without emitting OS key events.
        let out = kb.update(0, Some(shift_pt), true);
        assert!(out.events.is_empty());
        kb.update(0, Some(shift_pt), false);
        assert_eq!(kb.visual_state().modifiers, MOD_SHIFT);

        // Switching back to Pc clears latched VrcChat modifiers without spurious key-ups.
        let switch_out = kb.update(0, Some([pc_btn.x, pc_btn.y]), true);
        assert_eq!(kb.mode(), KeyboardMode::Pc);
        assert!(
            switch_out.events.is_empty(),
            "switching VrcChat -> Pc must not emit spurious key-ups: {:?}",
            switch_out.events
        );
        assert_eq!(kb.visual_state().modifiers, 0);
        kb.update(0, Some([pc_btn.x, pc_btn.y]), false);

        // Typing a normal key in Pc mode only emits that key's down/up.
        let down = kb.update(0, Some(a_pt), true);
        assert_eq!(down.events, vec![(KEY_A, true)]);
        let up = kb.update(0, Some(a_pt), false);
        assert_eq!(up.events, vec![(KEY_A, false)]);
    }

    #[test]
    fn keyboard_hover_haptics_fire_on_key_change_and_not_while_resting() {
        let mut kb = KeyboardState::new();
        let a_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let s_pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_S)));

        let first = kb.update(0, Some(a_pt), false);
        assert!(
            first.key_hovered_haptic,
            "entering first key emits hover haptic"
        );

        let resting = kb.update(0, Some(a_pt), false);
        assert!(
            !resting.key_hovered_haptic,
            "resting on same key must not re-fire"
        );

        let next = kb.update(0, Some(s_pt), false);
        assert!(
            next.key_hovered_haptic,
            "moving to another key emits hover haptic"
        );

        let exit = kb.update(0, None, false);
        assert!(
            !exit.key_hovered_haptic,
            "leaving keyboard must not fire hover haptic"
        );
    }

    #[test]
    fn dwell_delay_setting_scales_and_clamps() {
        let mut kb = KeyboardState::new();
        assert_eq!(kb.dwell_delay_ms(), 220);
        kb.set_dwell_delay_ms(300);
        assert_eq!(kb.dwell_delay_ms(), 300);
        kb.set_dwell_delay_ms(5);
        assert_eq!(kb.dwell_delay_ms(), 100);
        kb.set_dwell_delay_ms(9000);
        assert_eq!(kb.dwell_delay_ms(), 400);
    }

    #[test]
    fn slower_dwell_delay_waits_longer() {
        let mut kb = dwell_kb();
        kb.set_dwell_delay_ms(400);
        let pt = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        assert!(dwell_for(&mut kb, 0, pt, 0.3).is_empty());
        assert!(!dwell_for(&mut kb, 0, pt, 0.2).is_empty());
    }

    #[test]
    fn dwell_ring_grows_then_vanishes_when_the_key_types() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        assert_eq!(kb.visual_state().dwell_key, [None, None]);
        dwell_for(&mut kb, 1, a, 0.11);
        let half = kb.visual_state().dwell_key[1].expect("ring while resting");
        assert!((7..=9).contains(&half.1), "about half: {half:?}");
        let ev = dwell_for(&mut kb, 1, a, 0.2);
        assert!(!ev.is_empty());
        assert_eq!(
            kb.visual_state().dwell_key[1],
            None,
            "ring gone after typing"
        );
        // Leaving also clears it.
        dwell_for(&mut kb, 0, a, 0.05);
        assert!(kb.visual_state().dwell_key[0].is_some());
        kb.update_with_dwell(0, None, false, 0.01);
        assert_eq!(kb.visual_state().dwell_key[0], None);
    }

    #[test]
    fn dwell_ring_on_top_button_and_off_when_dwell_is_off() {
        let mut kb = dwell_kb();
        let (rect, _) = top_bar_buttons(KeyboardMode::Pc)
            .into_iter()
            .find(|(_, a)| *a == KeyboardTopAction::ToggleLayout)
            .unwrap();
        let p = [rect.x + rect.w * 0.5, rect.y + rect.h * 0.5];
        dwell_for(&mut kb, 0, p, 0.1);
        let ring = kb.visual_state().dwell_top[0];
        assert!(matches!(ring, Some((KeyboardTopAction::ToggleLayout, s)) if s >= 1));
        kb.set_dwell_enabled(false);
        assert_eq!(kb.visual_state().dwell_top, [None, None]);
    }

    #[test]
    fn dwell_fire_buzzes_the_controller_like_a_press() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let mut buzzed = false;
        for _ in 0..30 {
            buzzed |= kb
                .update_with_dwell(1, Some(a), false, 0.01)
                .key_pressed_haptic;
        }
        assert!(buzzed);
    }

    #[test]
    fn dwell_ring_changes_the_painted_keyboard() {
        for appearance in Appearance::ALL {
            let mut painter = KeyboardPainter::new(appearance).unwrap();
            let base = KeyboardVisualState {
                dwell: true,
                hovered: [Some(18), None],
                ..KeyboardVisualState::default()
            };
            let idle = snail_ui::canvas_hash(painter.paint(base.clone()));
            let ring = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
                dwell_key: [Some((18, 8)), None],
                ..base.clone()
            }));
            assert_ne!(idle, ring);
            let done = snail_ui::canvas_hash(painter.paint(base));
            assert_eq!(idle, done, "ring leaves no residue");
        }
    }

    fn dwell_kb() -> KeyboardState {
        let mut kb = KeyboardState::new();
        kb.set_dwell_enabled(true);
        kb
    }

    fn dwell_for(kb: &mut KeyboardState, hand: usize, pt: [f32; 2], secs: f32) -> Vec<(u16, bool)> {
        let mut events = Vec::new();
        let steps = (secs / 0.01).round() as usize;
        for _ in 0..steps {
            events.extend(kb.update_with_dwell(hand, Some(pt), false, 0.01).events);
        }
        events
    }

    #[test]
    fn dwell_types_a_letter_once_after_the_delay_and_releases_it() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        assert!(dwell_for(&mut kb, 1, a, 0.15).is_empty(), "too early");
        let ev = dwell_for(&mut kb, 1, a, 0.2);
        assert_eq!(ev, vec![(KEY_A, true), (KEY_A, false)]);
        // Resting longer does not repeat.
        assert!(dwell_for(&mut kb, 1, a, 1.0).is_empty());
    }

    #[test]
    fn dwell_off_by_default_and_never_types_without_the_toggle() {
        let mut kb = KeyboardState::new();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        assert!(dwell_for(&mut kb, 1, a, 1.0).is_empty());
        assert!(!kb.visual_state().dwell);
    }

    #[test]
    fn dwell_restarts_on_another_key_and_ignores_sweeps() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let s = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_S)));
        assert!(dwell_for(&mut kb, 1, a, 0.15).is_empty());
        assert!(dwell_for(&mut kb, 1, s, 0.15).is_empty(), "timer restarted");
        let ev = dwell_for(&mut kb, 1, s, 0.15);
        assert_eq!(ev, vec![(KEY_S, true), (KEY_S, false)]);
    }

    #[test]
    fn dwell_does_not_retype_when_the_laser_wobbles_inside_the_key() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let ev = dwell_for(&mut kb, 1, a, 0.3);
        assert_eq!(ev, vec![(KEY_A, true), (KEY_A, false)]);
        // Move well past the rest radius but stay on the same key.
        let near = [a[0] + 2.0 * DWELL_REST_RADIUS.min(8.0), a[1]];
        assert_eq!(kb.hit_test_hover(near), kb.hit_test_hover(a), "same key");
        for _ in 0..3 {
            assert!(dwell_for(&mut kb, 1, near, 0.5).is_empty());
            assert!(dwell_for(&mut kb, 1, a, 0.5).is_empty());
        }
        // Leaving the key and coming back types it again.
        let s = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_S)));
        dwell_for(&mut kb, 1, s, 0.02);
        assert!(!dwell_for(&mut kb, 1, a, 0.3).is_empty());
    }

    #[test]
    fn dwell_needs_a_longer_rest_for_enter_and_modifiers() {
        let mut kb = dwell_kb();
        let enter = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_ENTER)));
        assert!(dwell_for(&mut kb, 1, enter, 0.3).is_empty());
        let ev = dwell_for(&mut kb, 1, enter, 0.4);
        assert_eq!(ev, vec![(KEY_ENTER, true), (KEY_ENTER, false)]);
    }

    #[test]
    fn dwell_shift_latches_then_the_next_letter_spends_it() {
        let mut kb = dwell_kb();
        let shift = key_center(&kb, |k| {
            matches!(
                k.kind,
                KeyKind::StickyModifier {
                    code: KEY_LEFTSHIFT,
                    ..
                }
            )
        });
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let ev = dwell_for(&mut kb, 1, shift, 0.7);
        assert_eq!(ev, vec![(KEY_LEFTSHIFT, true)]);
        let ev = dwell_for(&mut kb, 1, a, 0.3);
        assert_eq!(
            ev,
            vec![(KEY_A, true), (KEY_A, false), (KEY_LEFTSHIFT, false)]
        );
    }

    #[test]
    fn dwell_leaving_the_keyboard_cancels_and_trigger_still_types_instantly() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        assert!(dwell_for(&mut kb, 1, a, 0.1).is_empty());
        kb.update_with_dwell(1, None, false, 0.01);
        assert!(dwell_for(&mut kb, 1, a, 0.1).is_empty(), "timer was reset");
        let down = kb.update_with_dwell(1, Some(a), true, 0.01);
        assert_eq!(down.events, vec![(KEY_A, true)]);
        // The held trigger never double-fires by dwell.
        for _ in 0..50 {
            assert!(kb
                .update_with_dwell(1, Some(a), true, 0.01)
                .events
                .is_empty());
        }
        let up = kb.update_with_dwell(1, Some(a), false, 0.01);
        assert_eq!(up.events, vec![(KEY_A, false)]);
    }

    #[test]
    fn dwell_two_hands_type_independently() {
        let mut kb = dwell_kb();
        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let l = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_L)));
        let mut events = Vec::new();
        for _ in 0..30 {
            events.extend(kb.update_with_dwell(0, Some(a), false, 0.01).events);
            events.extend(kb.update_with_dwell(1, Some(l), false, 0.01).events);
        }
        assert!(events.contains(&(KEY_A, true)) && events.contains(&(KEY_L, true)));
        assert!(events.contains(&(KEY_A, false)) && events.contains(&(KEY_L, false)));
    }

    #[test]
    fn pencil_button_toggles_dwell_and_sits_next_to_vrc_chat() {
        let mut kb = KeyboardState::new();
        let buttons = top_bar_buttons(KeyboardMode::Pc);
        let vrc = buttons
            .iter()
            .find(|(_, a)| *a == KeyboardTopAction::ModeVrc)
            .unwrap()
            .0;
        let pencil = buttons
            .iter()
            .find(|(_, a)| *a == KeyboardTopAction::ToggleDwell)
            .unwrap()
            .0;
        assert!(pencil.x >= vrc.right() && pencil.x - vrc.right() < 24.0);
        let pt = [pencil.x + pencil.w * 0.5, pencil.y + pencil.h * 0.5];
        kb.update(1, Some(pt), true);
        kb.update(1, Some(pt), false);
        assert!(kb.visual_state().dwell);
        kb.update(1, Some(pt), true);
        assert!(!kb.visual_state().dwell);
    }

    #[test]
    fn pencil_button_changes_the_painted_keyboard() {
        for appearance in Appearance::ALL {
            let mut painter = KeyboardPainter::new(appearance).expect("fonts");
            let off = snail_ui::canvas_hash(painter.paint(KeyboardVisualState::default()));
            let on = snail_ui::canvas_hash(painter.paint(KeyboardVisualState {
                dwell: true,
                ..KeyboardVisualState::default()
            }));
            assert_ne!(off, on);
        }
    }

    #[test]
    fn app_text_mode_streams_live_utf8_backspace_submit_and_masks_passwords() {
        use snail_protocol::TextInputAction;

        let mut kb = KeyboardState::new();
        kb.set_keyboard_layout(KeyboardLayout::Es);
        kb.begin_app_text(11, false, false, "hi".into());
        assert_eq!(kb.mode(), KeyboardMode::AppText);
        assert_eq!(kb.visual_state().chat_buffer, "hi");
        assert!(!kb.visual_state().password_masked);

        let a = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_A)));
        let bs = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_BACKSPACE)));
        let enter = key_center(&kb, |k| matches!(k.kind, KeyKind::Normal(KEY_ENTER)));

        let out = kb.update(1, Some(a), true);
        kb.update(1, Some(a), false);
        assert_eq!(
            out.text_input_events,
            vec![(11, TextInputAction::Insert, "a".to_owned())]
        );
        assert_eq!(kb.visual_state().chat_buffer, "hia");

        let out = kb.update(1, Some(bs), true);
        kb.update(1, Some(bs), false);
        assert_eq!(
            out.text_input_events,
            vec![(11, TextInputAction::Backspace, String::new())]
        );
        assert_eq!(kb.visual_state().chat_buffer, "hi");

        let out = kb.update(1, Some(enter), true);
        kb.update(1, Some(enter), false);
        assert_eq!(
            out.text_input_events,
            vec![(11, TextInputAction::Submit, String::new())]
        );
        assert!(out.hide_requested);

        // Password mode masks preview and ignores initial text.
        kb.begin_app_text(12, false, true, "secret".into());
        assert!(kb.visual_state().password_masked);
        assert!(kb.visual_state().chat_buffer.is_empty());
        kb.end_app_text();
        assert_eq!(kb.mode(), KeyboardMode::Pc);
    }
}
