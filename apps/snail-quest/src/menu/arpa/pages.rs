//! The two pages that take the place of the rows: typing the address of a PC
//! and pairing with it. They keep the rules of the previous menu
//! ([`screen::pairing_texts`], [`screen::pairing_action`]) with the pieces
//! of this one.

use snail_pairing::{PairingCode, CODE_LEN};
use snail_ui::{arpa as art, Align, Icon, Language, Rect, Skin, TextId, Ui};

use super::super::model::{parse_manual_ip, ConnectRequest, MenuModel, ScreenActions};
use super::super::screen;
use super::{
    area, bold, fitted, medium, over_liquid, Hands, Scene, Section, Spot, Touch, BUTTON_TEXT,
    CONTROL_X, END_X, NAME, SUB, TEXT_X,
};
use crate::pairing::{PairingCommand, PairingPhase};

const KEYS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", ".", "0", ""];
const DOT: usize = 9;
const ERASE: usize = 11;
/// Longest IPv4 address.
const IP_CHARS: usize = 15;
const PAD_X: f32 = CONTROL_X + 44.0;
const FIELD_Y: f32 = -292.0;
const PAD_Y: f32 = -192.0;
const KEY_H: f32 = 72.0;
const GAP: f32 = 14.0;
const BUTTONS_Y: f32 = 206.0;

/// What a button does when it is let go.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Button {
    Cancel,
    Confirm,
    /// Back to the list, leaving the pairing for later.
    Others,
    /// What the state of the pairing asks for.
    Main,
    Forget,
}

/// What is being typed.
#[derive(Clone, Debug, PartialEq)]
pub(super) enum Field {
    Ip(String),
    Code(String),
}

/// A page without rows, as shown.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Takeover {
    title: String,
    line: String,
    text: String,
    problem: Option<String>,
    field: Option<Field>,
    buttons: Vec<(Button, String, bool)>,
}

impl Takeover {
    /// The page open now, if any.
    pub(super) fn of(model: &MenuModel, section: Section, language: Language) -> Option<Self> {
        if section != Section::Pc {
            return None;
        }
        let tr = |id: TextId| id.text(language).to_owned();
        if let Some(typed) = &model.connect.manual {
            return Some(Self {
                title: tr(TextId::ManualIp),
                line: String::new(),
                text: tr(TextId::EnterIp),
                problem: model.connect.manual_invalid.then(|| tr(TextId::InvalidIp)),
                field: Some(Field::Ip(typed.clone())),
                buttons: vec![
                    (Button::Cancel, tr(TextId::Cancel), true),
                    (Button::Confirm, tr(TextId::Connect), !typed.is_empty()),
                ],
            });
        }
        if !model.pairing.page_open() {
            return None;
        }
        let phase = model.pairing.view.phase;
        let (text, problem) = screen::pairing_texts(phase);
        let typing = matches!(phase, PairingPhase::EnterCode(_) | PairingPhase::Submitting);
        let pc = model.connect.target.map_or_else(String::new, |endpoints| {
            let address = endpoints.control.ip();
            match model.connect.name_of(endpoints) {
                Some(name) => format!("{name} · {address}"),
                None => address.to_string(),
            }
        });
        let mut text = text.map_or_else(String::new, tr);
        if let PairingPhase::Locked { remaining_secs } = phase {
            text = format!("{} {remaining_secs} s", tr(TextId::TryAgainIn));
        }
        let mut buttons = Vec::new();
        if typing {
            let ready = phase != PairingPhase::Submitting && model.pairing.code.len() == CODE_LEN;
            buttons.push((
                Button::Cancel,
                tr(TextId::Cancel),
                !matches!(phase, PairingPhase::Submitting),
            ));
            buttons.push((Button::Confirm, tr(TextId::Confirm), ready));
        } else if phase == PairingPhase::Requesting {
            buttons.push((Button::Cancel, tr(TextId::Cancel), true));
        } else {
            buttons.push((Button::Others, tr(TextId::OtherPcs), true));
            if let Some((label, _)) = screen::pairing_action(phase) {
                buttons.push((Button::Main, tr(label), true));
            }
            let broken = matches!(phase, PairingPhase::Downgrade | PairingPhase::Untrusted);
            if broken && model.pairing.view.stored {
                let label = screen::forget_label(&model.pairing);
                buttons.push((Button::Forget, tr(label), true));
            }
        }
        Some(Self {
            title: tr(TextId::PairingTitle),
            line: pc,
            text,
            problem: problem.map(|(_, text)| tr(text)),
            field: typing.then(|| Field::Code(model.pairing.code.clone())),
            buttons,
        })
    }
}

fn key_rect(index: usize) -> Rect {
    let width = (END_X - PAD_X - 2.0 * GAP) / 3.0;
    let x = PAD_X + (width + GAP) * (index % 3) as f32;
    let y = PAD_Y + (KEY_H + GAP) * (index / 3) as f32;
    area(x, y - KEY_H * 0.5, x + width, y + KEY_H * 0.5)
}

/// The buttons sit under the pad, or under the text without it.
fn button_rect(index: usize, count: usize, pad: bool) -> Rect {
    let (from, width) = if pad {
        let count = count as f32;
        (PAD_X, (END_X - PAD_X - GAP * (count - 1.0)) / count)
    } else {
        (TEXT_X, 340.0)
    };
    let x = from + (width + GAP) * index as f32;
    area(x, BUTTONS_Y - 32.0, x + width, BUTTONS_Y + 32.0)
}

/// Keys answer when pressed and buttons when let go.
pub(super) fn interact(
    ui: &mut Ui<'_>,
    hands: &mut Hands<'_>,
    model: &mut MenuModel,
    page: &Takeover,
) {
    if let Some(field) = &page.field {
        for index in 0..KEYS.len() {
            if index == DOT && matches!(field, Field::Code(_)) {
                continue;
            }
            let rect = key_rect(index).inset(-GAP * 0.5);
            let (pressed, _) = hands.spot(ui, Spot::Key(index), rect);
            if pressed {
                let typed = type_key(model, index);
                hands.touch(if typed { Touch::Press } else { Touch::Refuse });
            }
        }
    }
    for (index, (button, _, enabled)) in page.buttons.iter().enumerate() {
        let rect = button_rect(index, page.buttons.len(), page.field.is_some());
        let (pressed, clicked) = hands.spot(ui, Spot::PageButton(index), rect.inset_xy(-4.0, -8.0));
        if pressed {
            hands.touch(if *enabled {
                Touch::Press
            } else {
                Touch::Refuse
            });
        }
        if clicked && *enabled {
            press(hands.actions, model, *button);
        }
    }
}

/// Types a key. Returns whether it did anything.
fn type_key(model: &mut MenuModel, index: usize) -> bool {
    let (text, max) = match model.connect.manual.as_mut() {
        Some(text) => {
            model.connect.manual_invalid = false;
            (text, IP_CHARS)
        }
        None if model.pairing.view.phase == PairingPhase::Submitting => return false,
        None => (&mut model.pairing.code, CODE_LEN),
    };
    if index == ERASE {
        return text.pop().is_some();
    }
    let fits = text.len() < max;
    if fits {
        text.push_str(KEYS[index]);
    }
    fits
}

fn press(actions: &mut ScreenActions, model: &mut MenuModel, button: Button) {
    if let Some(text) = &model.connect.manual {
        match button {
            Button::Confirm => match parse_manual_ip(text) {
                Some(endpoints) => {
                    actions.connect = Some(ConnectRequest {
                        endpoints,
                        server_id: None,
                    });
                    model.connect.manual = None;
                }
                None => model.connect.manual_invalid = true,
            },
            _ => model.connect.manual = None,
        }
        return;
    }
    let command = match button {
        Button::Cancel => Some(PairingCommand::Cancel),
        Button::Confirm => PairingCode::parse(&model.pairing.code).map(PairingCommand::SubmitCode),
        Button::Others => {
            model.pairing.dismissed = true;
            None
        }
        Button::Main => screen::pairing_action(model.pairing.view.phase).map(|(_, c)| c),
        Button::Forget => {
            screen::press_forget(&mut model.pairing, actions);
            None
        }
    };
    actions.pairing = actions.pairing.or(command);
}

pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, page: &Takeover) {
    let pad = page.field.is_some();
    let hot = |spot| if scene.hover == Some(spot) { 1.0 } else { 0.0 };
    ui.paint(|canvas, fonts| {
        let right = if pad { PAD_X - 40.0 } else { END_X };
        let mut y = -336.0;
        let title = area(TEXT_X, y, right, y + 40.0);
        fitted(
            canvas,
            fonts,
            bold(NAME, skin.ink),
            title,
            Align::Start,
            &page.title,
        );
        y += 46.0;
        if !page.line.is_empty() {
            let line = area(TEXT_X, y, right, y + 30.0);
            fitted(
                canvas,
                fonts,
                medium(SUB, skin.ink),
                line,
                Align::Start,
                &page.line,
            );
            y += 44.0;
        }
        y += 14.0;
        let problem = page.problem.as_deref().map(|text| (text, skin.warn));
        for (text, color) in problem.into_iter().chain([(page.text.as_str(), skin.ink)]) {
            let style = medium(25.0, color);
            for line in fonts.wrap(style, text, right - TEXT_X) {
                let rect = area(TEXT_X, y, right, y + 33.0);
                fonts.draw_in(canvas, style, rect, Align::Start, &line);
                y += 33.0;
            }
            y += 16.0;
        }
        match &page.field {
            Some(Field::Ip(typed)) => {
                let rect = area(PAD_X, FIELD_Y - 34.0, END_X, FIELD_Y + 34.0);
                art::pill(canvas, skin, rect, 0.0, true);
                let (text, color) = if typed.is_empty() {
                    ("192.168.1.2", skin.ink.with_alpha(110))
                } else {
                    (typed.as_str(), skin.ink)
                };
                let style = bold(34.0, color).tabular();
                fonts.draw_in(canvas, style, rect, Align::Center, text);
            }
            Some(Field::Code(typed)) => {
                let width = (END_X - PAD_X - GAP * 3.0) / CODE_LEN as f32;
                for index in 0..CODE_LEN {
                    let x = PAD_X + (width + GAP) * index as f32;
                    let rect = area(x, FIELD_Y - 34.0, x + width, FIELD_Y + 34.0);
                    // The digit that comes next is the lit one.
                    let next = if index == typed.len() { 0.8 } else { 0.0 };
                    art::pill(canvas, skin, rect, next, true);
                    let digit = typed.get(index..=index).unwrap_or("");
                    fonts.draw_in(canvas, bold(40.0, skin.ink), rect, Align::Center, digit);
                }
            }
            None => {}
        }
        if let Some(field) = &page.field {
            for (index, key) in KEYS.into_iter().enumerate() {
                if index == DOT && matches!(field, Field::Code(_)) {
                    continue;
                }
                let rect = key_rect(index);
                art::pill(canvas, skin, rect, hot(Spot::Key(index)), true);
                if index == ERASE {
                    let center = rect.center();
                    snail_ui::draw_icon(canvas, Icon::Backspace, center, 34.0, skin.ink);
                } else {
                    fonts.draw_in(canvas, bold(32.0, skin.ink), rect, Align::Center, key);
                }
            }
        }
        for (index, (button, label, enabled)) in page.buttons.iter().enumerate() {
            let rect = button_rect(index, page.buttons.len(), pad);
            let main = matches!(button, Button::Confirm | Button::Main);
            art::pill(
                canvas,
                skin,
                rect,
                0.3 + 0.7 * hot(Spot::PageButton(index)),
                *enabled,
            );
            let mut liquid = Rect::default();
            if main && *enabled {
                art::liquid(canvas, skin, rect, true);
                liquid = rect;
            }
            let ink = skin.ink.with_alpha(if *enabled { 255 } else { 150 });
            let text = rect.inset_xy(16.0, 0.0);
            over_liquid(
                canvas,
                fonts,
                skin,
                bold(BUTTON_TEXT, ink),
                text,
                Align::Center,
                label,
                liquid,
            );
        }
    });
}

#[cfg(test)]
pub(super) fn key_center(index: usize) -> snail_ui::Point {
    key_rect(index).center()
}

#[cfg(test)]
pub(super) fn button_center(index: usize, count: usize) -> snail_ui::Point {
    button_rect(index, count, true).center()
}
