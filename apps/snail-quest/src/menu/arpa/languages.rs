//! The card of the languages: that of the headset on top and the 36 of the
//! menu by their own names, in two pages. Each has its place and keeps it,
//! whatever is chosen, and pressing one changes the menu at once with the card
//! still open, so a slip of the hand is put right where it happened.

use snail_ui::{arpa as art, Align, Icon, Language, Point, Rect, Skin, TextId, Ui};

use super::super::model::MenuModel;
use super::alarm::{draw_button, hot, seen, Card, Part, SHEET};
use super::{area, bold, fitted, medium, Scene};

const COLUMNS: usize = 3;
const PER_PAGE: usize = 18;
const PAGES: usize = Language::ALL.len().div_ceil(PER_PAGE);

const LEFT: f32 = -510.0;
const RIGHT: f32 = 510.0;
const HEAD_Y: f32 = -278.0;
const SYSTEM_Y: f32 = -196.0;
const TOP_Y: f32 = -116.0;
const PITCH: f32 = 76.0;
const HIGH: f32 = 64.0;
const GAP: f32 = 16.0;
/// The arrows of the page, around its number.
const PAGE_X: f32 = 214.0;
const ARROW_DX: f32 = 74.0;
const ARROW_R: f32 = 28.0;

/// The card as shown.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Sheet {
    page: usize,
    language: Language,
    auto: bool,
    system: Option<Language>,
}

/// The page where `language` is.
pub(super) fn page_of(language: Language) -> usize {
    let index = Language::ALL.iter().position(|one| *one == language);
    index.unwrap_or(0) / PER_PAGE
}

/// The page after `page`, or before it, going around.
pub(super) fn turn(page: usize, after: bool) -> usize {
    (page + if after { 1 } else { PAGES - 1 }) % PAGES
}

/// Where `part` is painted.
pub(super) fn rect(part: Part) -> Rect {
    let row = |y: f32, from: f32, to: f32| area(from, y - HIGH * 0.5, to, y + HIGH * 0.5);
    match part {
        Part::System => row(SYSTEM_Y, LEFT, RIGHT),
        Part::Language(index) => {
            let place = index % PER_PAGE;
            let width = (RIGHT - LEFT - GAP * (COLUMNS - 1) as f32) / COLUMNS as f32;
            let x = LEFT + (width + GAP) * (place % COLUMNS) as f32;
            row(TOP_Y + PITCH * (place / COLUMNS) as f32, x, x + width)
        }
        Part::Page(after) => {
            let x = PAGE_X + if after { ARROW_DX } else { -ARROW_DX };
            area(x - ARROW_R, HEAD_Y - ARROW_R, x + ARROW_R, HEAD_Y + ARROW_R)
        }
        Part::Done => area(346.0, HEAD_Y - 30.0, RIGHT, HEAD_Y + 30.0),
        _ => SHEET,
    }
}

impl Sheet {
    pub(super) fn of(model: &MenuModel, page: usize) -> Self {
        Self {
            page: page.min(PAGES - 1),
            language: model.language,
            auto: model.language_auto,
            system: model.system_language,
        }
    }

    /// The languages of this page, by their place in [`Language::ALL`].
    fn shown(&self) -> std::ops::Range<usize> {
        let from = self.page * PER_PAGE;
        from..(from + PER_PAGE).min(Language::ALL.len())
    }

    pub(super) fn parts(&self) -> impl Iterator<Item = Part> {
        [
            Part::Page(false),
            Part::Page(true),
            Part::Done,
            Part::System,
        ]
        .into_iter()
        .chain(self.shown().map(Part::Language))
    }

    pub(super) fn changes(&self, old: &Self) -> Vec<Rect> {
        if self == old {
            Vec::new()
        } else {
            vec![SHEET.inset(-2.0)]
        }
    }
}

pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene, skin: &Skin, card: &Card, sheet: &Sheet) {
    let language = scene.language;
    ui.paint(|canvas, fonts| {
        let head = area(
            LEFT,
            HEAD_Y - 30.0,
            PAGE_X - ARROW_DX - ARROW_R - 20.0,
            HEAD_Y + 30.0,
        );
        if seen(canvas, head) {
            let globe = Point::new(head.x + 24.0, head.center().y);
            snail_ui::draw_icon(canvas, Icon::Globe, globe, 46.0, skin.ink);
            let title = Rect::new(head.x + 66.0, head.y, head.w - 66.0, head.h);
            let text = TextId::Language.text(language);
            fitted(
                canvas,
                fonts,
                bold(38.0, skin.ink),
                title,
                Align::Start,
                text,
            );
        }
        for after in [false, true] {
            let part = Part::Page(after);
            let rect = card.rect(part);
            if !seen(canvas, rect) {
                continue;
            }
            let center = rect.center();
            art::pill(canvas, skin, rect, 0.35 + 0.65 * hot(scene, part), true);
            // The tip, to the side it goes.
            let (tip, back) = if after { (7.0, -5.0) } else { (-7.0, 5.0) };
            for dy in [-11.0, 11.0] {
                canvas.line(
                    Point::new(center.x + back, center.y + dy),
                    Point::new(center.x + tip, center.y),
                    3.5,
                    skin.ink,
                );
            }
        }
        let number = area(PAGE_X - 44.0, HEAD_Y - 20.0, PAGE_X + 44.0, HEAD_Y + 20.0);
        if seen(canvas, number) {
            let text = format!("{} / {PAGES}", sheet.page + 1);
            let style = medium(24.0, skin.ink).tabular();
            fitted(canvas, fonts, style, number, Align::Center, &text);
        }

        let system = card.rect(Part::System);
        if seen(canvas, system) {
            let ink = pill(canvas, skin, system, hot(scene, Part::System), sheet.auto);
            let text = system.inset_xy(30.0, 0.0);
            let half = (text.w - 24.0) * 0.5;
            let left = Rect::new(text.x, text.y, half, text.h);
            let label = TextId::LanguageAuto.text(language);
            fitted(canvas, fonts, bold(26.0, ink), left, Align::Start, label);
            let right = Rect::new(text.right() - half, text.y, half, text.h);
            let name = match sheet.system {
                Some(system) => TextId::LanguageAutoSub.with(language, system.native_name()),
                None => Language::default().native_name().to_owned(),
            };
            fitted(canvas, fonts, medium(23.0, ink), right, Align::End, &name);
        }
        for index in sheet.shown() {
            let rect = card.rect(Part::Language(index));
            if !seen(canvas, rect) {
                continue;
            }
            let one = Language::ALL[index];
            let chosen = !sheet.auto && one == sheet.language;
            let ink = pill(
                canvas,
                skin,
                rect,
                hot(scene, Part::Language(index)),
                chosen,
            );
            // Each name as its own language writes it.
            fonts.set_language(one);
            let text = rect.inset_xy(24.0, 0.0);
            fitted(
                canvas,
                fonts,
                bold(26.0, ink),
                text,
                Align::Center,
                one.native_name(),
            );
        }
        fonts.set_language(language);
    });
    draw_button(
        ui,
        scene,
        skin,
        card,
        Part::Done,
        TextId::ArpaAlarmDone,
        true,
    );
}

/// The body of an option; returns the ink for what is written on it.
fn pill(
    canvas: &mut snail_ui::Canvas,
    skin: &Skin,
    rect: Rect,
    hot: f32,
    chosen: bool,
) -> snail_ui::Color {
    art::pill(canvas, skin, rect, 0.10 + 0.6 * hot, true);
    if chosen {
        art::liquid(canvas, skin, rect, true);
        skin.ink_dark
    } else {
        skin.ink
    }
}
