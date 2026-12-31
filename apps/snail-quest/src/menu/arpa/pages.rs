//! The two pages that take the place of the rows: typing the address of a PC
//! and pairing with it. They keep the rules of the previous menu
//! ([`screen::pairing_texts`], [`screen::pairing_action`]) with the pieces
//! of this one.

use snail_pairing::{PairingCode, CODE_LEN};
use snail_ui::motion::SpringParams;
use snail_ui::{
    arpa as art, vision, Align, Color, Icon, Language, Point, Rect, TextId, TextStyle, Ui, Weight,
};

use super::super::model::{parse_manual_ip, ConnectRequest, MenuModel, ScreenActions};
use super::super::screen;
use super::vision_draw;
use super::{
    area, bold, fitted, medium, over_liquid, Hands, Scene, Section, Spot, Touch, BUTTON_TEXT,
    CONTROL_X, END_X, NAME, PAGE, SUB, TEXT_X,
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

// Pure visionOS layout coordinates: start strictly below header divider (`y = 114`, i.e. layout `-326`).
const V_TEXT_LEFT: f32 = -418.0; // panel x = 272 (`vision_draw::CONTENT_LEFT`)
const V_PAD_X: f32 = 24.0; // panel x = 714
const V_PAD_END_X: f32 = 638.0; // panel x = 1328 (`vision_draw::CONTENT_RIGHT`)
const V_FIELD_Y: f32 = -253.0; // panel y = 187 (`148..226`)
const V_PAD_Y: f32 = -151.0; // panel y = 289 (`254..570`)
const V_KEY_H: f32 = 70.0;
const V_GAP: f32 = 12.0;
const V_BUTTONS_Y: f32 = 196.0; // panel y = 636 (`606..666`)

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
            text = TextId::TryAgainIn.with(language, format!("{remaining_secs} s"));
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
    if vision_draw::ENABLED {
        let width = (V_PAD_END_X - V_PAD_X - 2.0 * V_GAP) / 3.0;
        let x = V_PAD_X + (width + V_GAP) * (index % 3) as f32;
        let y = V_PAD_Y + (V_KEY_H + V_GAP) * (index / 3) as f32;
        area(x, y - V_KEY_H * 0.5, x + width, y + V_KEY_H * 0.5)
    } else {
        let width = (END_X - PAD_X - 2.0 * GAP) / 3.0;
        let x = PAD_X + (width + GAP) * (index % 3) as f32;
        let y = PAD_Y + (KEY_H + GAP) * (index / 3) as f32;
        area(x, y - KEY_H * 0.5, x + width, y + KEY_H * 0.5)
    }
}

/// The buttons sit under the pad, or under the text without it.
fn button_rect(index: usize, count: usize, pad: bool) -> Rect {
    if vision_draw::ENABLED {
        let (from, width) = if pad {
            let count = count.max(1) as f32;
            (
                V_PAD_X,
                (V_PAD_END_X - V_PAD_X - V_GAP * (count - 1.0)) / count,
            )
        } else {
            let count = count.max(1) as f32;
            let full = (V_PAD_END_X - V_TEXT_LEFT - V_GAP * (count - 1.0)) / count;
            (V_TEXT_LEFT, full.min(310.0))
        };
        let x = from + (width + V_GAP) * index as f32;
        area(x, V_BUTTONS_Y - 30.0, x + width, V_BUTTONS_Y + 30.0)
    } else {
        let (from, width) = if pad {
            let count = count as f32;
            (PAD_X, (END_X - PAD_X - GAP * (count - 1.0)) / count)
        } else {
            (TEXT_X, 340.0)
        };
        let x = from + (width + GAP) * index as f32;
        area(x, BUTTONS_Y - 32.0, x + width, BUTTONS_Y + 32.0)
    }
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

pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene, skin: &snail_ui::Skin, page: &Takeover) {
    if vision_draw::ENABLED {
        draw_vision(ui, scene, page);
        return;
    }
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

fn draw_vision(ui: &mut Ui<'_>, scene: &Scene, page: &Takeover) {
    let mut digit_scale = [1.0_f32; CODE_LEN];
    if let Some(Field::Code(typed)) = &page.field {
        for (index, slot) in digit_scale.iter_mut().enumerate() {
            let target = if index < typed.len() { 1.0 } else { 0.0 };
            let key = format!("vpin_pop_{index}");
            let (v, _) = ui.glide(&key, SpringParams::new(6.0, 0.92), target, PAGE);
            *slot = v.clamp(0.0, 1.0);
        }
    }
    // Subtle error shake impulse when a problem banner appears.
    let err_target = if page.problem.is_some() { 1.0 } else { 0.0 };
    let (err_mix, err_vel) = ui.glide("vpin_err", SpringParams::new(5.5, 0.85), err_target, PAGE);
    let shake_x = if page.problem.is_some() && err_mix < 0.98 && err_mix > 0.02 {
        (err_mix * std::f32::consts::TAU * 2.5).sin() * (1.0 - err_mix) * 9.0 + err_vel * 0.2
    } else {
        0.0
    };
    if shake_x.abs() > 0.1 {
        ui.stay_awake();
    }
    if !ui.shows(PAGE) {
        return;
    }

    let pad = page.field.is_some();
    let has_problem = page.problem.is_some();
    ui.paint(|canvas, fonts| {
        let left = vision_draw::CONTENT_LEFT;
        let right = if pad {
            super::ORIGIN.x + V_PAD_X - 38.0
        } else {
            vision_draw::CONTENT_RIGHT
        };
        let col_w = (right - left).max(200.0);
        let mut y = super::ORIGIN.y - 304.0; // panel y = 136 (below y = 114 header rule)

        // Title
        let title_rect = Rect::new(left, y, col_w, 38.0);
        fitted(
            canvas,
            fonts,
            bold(30.0, vision::INK_1).tracked(-0.02),
            title_rect,
            Align::Start,
            &page.title,
        );
        y += 46.0;

        // PC identity badge pill (`hostname · ip`)
        if !page.line.is_empty() {
            let badge_style = TextStyle::new(17.5, Weight::Medium, vision::INK_1).tabular();
            let badge_w = (fonts.measure(badge_style, &page.line) + 28.0).min(col_w);
            let badge_r = Rect::new(left, y, badge_w, 32.0);
            canvas.fill_rounded_rect(badge_r, 16.0, Color::rgba(255, 255, 255, 20));
            canvas.stroke_rounded_rect(badge_r, 16.0, 1.0, Color::rgba(255, 255, 255, 36));
            canvas.fill_circle(
                Point::new(badge_r.x + 13.0, badge_r.center().y),
                3.5,
                vision::BLUE,
            );
            fonts.draw_in(
                canvas,
                badge_style,
                Rect::new(badge_r.x + 22.0, badge_r.y, badge_r.w - 30.0, badge_r.h),
                Align::Start,
                &page.line,
            );
            y += 44.0;
        }

        // Problem alert glass card
        if let Some(problem) = &page.problem {
            let p_style = TextStyle::new(19.0, Weight::Bold, Color::rgb(255, 195, 190));
            let lines = fonts.wrap(p_style, problem, col_w - 28.0);
            let card_h = (lines.len() as f32 * 26.0 + 20.0).max(46.0);
            let alert_r = Rect::new(left, y, col_w, card_h);
            canvas.fill_rounded_rect(alert_r, 16.0, vision::RED.with_alpha(38));
            canvas.stroke_rounded_rect(alert_r, 16.0, 1.0, vision::RED.with_alpha(120));
            let mut ly = alert_r.y + 10.0;
            for line in lines {
                fonts.draw_in(
                    canvas,
                    p_style,
                    Rect::new(alert_r.x + 14.0, ly, col_w - 28.0, 26.0),
                    Align::Start,
                    &line,
                );
                ly += 26.0;
            }
            y += card_h + 14.0;
        }

        // Body instructions
        let body_style = TextStyle::new(20.5, Weight::Medium, vision::INK_2);
        for line in fonts.wrap(body_style, &page.text, col_w) {
            fonts.draw_in(
                canvas,
                body_style,
                Rect::new(left, y, col_w, 28.0),
                Align::Start,
                &line,
            );
            y += 28.0;
        }

        // PIN slots or Manual IP field
        match &page.field {
            Some(Field::Ip(typed)) => {
                let rect = area(
                    V_PAD_X + shake_x,
                    V_FIELD_Y - 38.0,
                    V_PAD_END_X + shake_x,
                    V_FIELD_Y + 38.0,
                );
                vision::glass_input_slot(
                    canvas,
                    rect,
                    18.0,
                    !has_problem,
                    !typed.is_empty(),
                    has_problem,
                );
                let (text, color) = if typed.is_empty() {
                    ("192.168.1.2", vision::INK_3)
                } else {
                    (typed.as_str(), vision::INK_1)
                };
                let style = bold(33.0, color).tabular();
                fonts.draw_in(canvas, style, rect.inset_xy(16.0, 0.0), Align::Center, text);
            }
            Some(Field::Code(typed)) => {
                let total_w = V_PAD_END_X - V_PAD_X;
                let slot_w = (total_w - V_GAP * (CODE_LEN - 1) as f32) / CODE_LEN as f32;
                for (index, pop) in digit_scale.into_iter().enumerate() {
                    let x = V_PAD_X + (slot_w + V_GAP) * index as f32 + shake_x;
                    let rect = area(x, V_FIELD_Y - 39.0, x + slot_w, V_FIELD_Y + 39.0);
                    let filled = index < typed.len();
                    let active_focus = !has_problem && index == typed.len();
                    vision::glass_input_slot(canvas, rect, 18.0, active_focus, filled, has_problem);
                    if let Some(digit) = typed.get(index..=index) {
                        let size = 24.0 + 18.0 * pop;
                        let ink = vision::INK_1.with_alpha((255.0 * pop.max(0.25)) as u8);
                        fonts.draw_in(
                            canvas,
                            bold(size, ink).tabular(),
                            rect,
                            Align::Center,
                            digit,
                        );
                    }
                }
            }
            None => {}
        }

        // Numeric keypad
        if let Some(field) = &page.field {
            for (index, key) in KEYS.into_iter().enumerate() {
                if index == DOT && matches!(field, Field::Code(_)) {
                    continue;
                }
                let rect = key_rect(index);
                let pressed = scene.down == Some(Spot::Key(index));
                let hovered = scene.hover == Some(Spot::Key(index));
                let visual = if pressed {
                    vision::KeyVisual::Pressed
                } else if hovered {
                    vision::KeyVisual::Hovered
                } else {
                    vision::KeyVisual::Normal
                };
                let fg = vision::keycap(canvas, rect, 18.0, visual);
                let draw_r = vision::press_inset(rect, pressed);
                if index == ERASE {
                    snail_ui::draw_icon(canvas, Icon::Backspace, draw_r.center(), 30.0, fg);
                } else {
                    fonts.draw_in(canvas, bold(30.0, fg).tabular(), draw_r, Align::Center, key);
                }
            }
        }

        // Action buttons
        for (index, (button, label, enabled)) in page.buttons.iter().enumerate() {
            let rect = button_rect(index, page.buttons.len(), pad);
            let hovered = *enabled && scene.hover == Some(Spot::PageButton(index));
            let pressed = *enabled && scene.down == Some(Spot::PageButton(index));
            let draw_r = vision::press_inset(rect, pressed);
            let main = matches!(button, Button::Confirm | Button::Main);
            let danger = matches!(button, Button::Forget);

            let fg = if !*enabled {
                canvas.fill_rounded_rect(draw_r, draw_r.h * 0.5, Color::rgba(255, 255, 255, 10));
                canvas.stroke_rounded_rect(
                    draw_r,
                    draw_r.h * 0.5,
                    1.0,
                    Color::rgba(255, 255, 255, 18),
                );
                vision::INK_3
            } else if danger {
                vision::accent_pill(
                    canvas,
                    draw_r,
                    vision::RED.with_alpha(200),
                    hovered || pressed,
                )
            } else if main {
                vision::accent_pill(canvas, draw_r, vision::BLUE, hovered || pressed)
            } else {
                vision::pill(canvas, draw_r, false, hovered || pressed)
            };
            let style = bold(21.0, fg);
            fitted(
                canvas,
                fonts,
                style,
                draw_r.inset_xy(16.0, 0.0),
                Align::Center,
                label,
            );
        }
    });
}
