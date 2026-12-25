//! «Juegos VR en TORRE»: the PC's last VR games at the bottom of the page of
//! the PCs, to open one again without its panel (`GAME_LAUNCHER_V1`). Only
//! while no VR game is open.

use std::sync::Arc;

use snail_protocol::GameLaunchState;
use snail_ui::motion::SpringParams;
use snail_ui::{vision, Align, Canvas, Color, Language, Point, Rect, TextId, Ui};

use super::super::game_launcher::{draw_game, failure_text, played_ago, Icon, WARNING};
use super::super::model::MenuModel;
use super::super::toast::sanitize_latin1;
use super::vision_draw::{CONTENT_LEFT, CONTENT_RIGHT, CONTENT_W};
use super::{bold, medium, rows, Hands, Scene, Section, Spot, Touch};

/// Rows of the page while the strip is under them.
pub(super) const ROWS_ABOVE: usize = 4;
/// Everything the strip paints, from the last row to the line of the help.
pub(super) const STRIP: Rect = Rect::new(CONTENT_LEFT, 562.0, CONTENT_W, 154.0);
const TITLE_Y: f32 = 568.0;
const CARDS_Y: f32 = 602.0;
const CARD_H: f32 = 104.0;
const CARD_GAP: f32 = 14.0;
const CARD_RADIUS: f32 = 26.0;
/// Side of the icons in pixels.
pub(crate) const ICON_SIDE: usize = 80;
/// It comes up this far.
const RISE: f32 = 8.0;
/// What is left of the other games while one opens.
const DIMMED: f32 = 0.42;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mood {
    Usual,
    Opening,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
struct GameCard {
    app_id: u32,
    name: String,
    line: String,
    mood: Mood,
    icon: Option<Arc<Icon>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Strip {
    /// `false` while it leaves.
    open: bool,
    title: String,
    /// What to do about a game that did not open.
    hint: Option<&'static str>,
    cards: Vec<GameCard>,
}

/// Whether the PC has VR games to offer now.
pub(super) fn offered(model: &MenuModel) -> bool {
    let view = &model.games.view;
    model.connect.target.is_some()
        && !view.games.is_empty()
        && !view.vr_active
        && !matches!(view.launch, GameLaunchState::Open(_))
}

pub(super) fn card_rect(index: usize) -> Rect {
    let width = (CONTENT_W - 2.0 * CARD_GAP) / 3.0;
    let x = CONTENT_LEFT + (width + CARD_GAP) * index as f32;
    Rect::new(x, CARDS_Y, width, CARD_H)
}

impl Strip {
    /// The strip of the page of the PCs. When its games go, `old` stays there
    /// to fade, unless the `rows` need its place.
    pub(super) fn of(
        model: &MenuModel,
        language: Language,
        rows: usize,
        old: Option<&Self>,
    ) -> Option<Self> {
        if !offered(model) {
            return old.filter(|_| rows <= ROWS_ABOVE).map(|old| Self {
                open: false,
                ..old.clone()
            });
        }
        let view = &model.games.view;
        let pc = rows::status(model, language).swap_remove(0).0;
        let since = view
            .listed_at
            .map_or(0, |listed| listed.elapsed().as_secs() / 60);
        let since = u32::try_from(since).unwrap_or(u32::MAX);
        let mut hint = None;
        let cards = view.games.iter().take(3).enumerate();
        let cards = cards.map(|(index, game)| {
            let (mood, line) = match view.launch {
                GameLaunchState::Opening(id) if id == game.app_id => (
                    Mood::Opening,
                    TextId::GamesOpening.text(language).to_owned(),
                ),
                GameLaunchState::Failed(id, reason) if id == game.app_id => {
                    let (what, todo) = failure_text(reason);
                    hint = Some(todo.text(language));
                    let mut text = what.text(language).chars();
                    let first = text.next().into_iter().flat_map(char::to_uppercase);
                    (Mood::Failed, first.chain(text).collect())
                }
                _ => {
                    let minutes = game.minutes_ago.saturating_add(since);
                    (Mood::Usual, played_ago(minutes, language))
                }
            };
            GameCard {
                app_id: game.app_id,
                name: sanitize_latin1(&game.name),
                line,
                mood,
                icon: model.games.icons.get(index).cloned().flatten(),
            }
        });
        Some(Self {
            open: true,
            cards: cards.collect(),
            title: format!("{} {pc}", TextId::GamesOnPc.text(language)),
            hint,
        })
    }
}

/// The game is opened on release: it cannot be undone.
pub(super) fn interact(ui: &mut Ui<'_>, hands: &mut Hands<'_>, model: &MenuModel) {
    if !offered(model) {
        return;
    }
    let view = &model.games.view;
    let opening = matches!(view.launch, GameLaunchState::Opening(_));
    for (index, game) in view.games.iter().take(3).enumerate() {
        // By game, not by place: the list may change under a held trigger.
        let spot = Spot::Game(index, game.app_id);
        let (pressed, clicked) = hands.spot(ui, spot, card_rect(index));
        if pressed {
            hands.touch(if opening { Touch::Refuse } else { Touch::Press });
        }
        if clicked && !opening {
            hands.actions.launch_game = Some(game.app_id);
        }
    }
}

/// Runs `draw` in `rect` with `keep` of its opacity.
fn faded(canvas: &mut Canvas, rect: Rect, keep: f32, draw: impl FnOnce(&mut Canvas)) {
    let area = rect.intersect(canvas.clip());
    if keep >= 1.0 || area.is_empty() {
        draw(canvas);
        return;
    }
    let bare = canvas.read_region(area);
    draw(canvas);
    let drawn = canvas.read_region(area);
    canvas.blend_region(area, &bare, &drawn, keep);
}

pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene) {
    if !(scene.section == Section::Pc && scene.page == 0) {
        return;
    }
    let open = scene.strip.as_ref().is_some_and(|strip| strip.open);
    let target = f32::from(u8::from(open));
    let (shown, _) = ui.glide("vgames", SpringParams::new(4.0, 1.0), target, STRIP);
    let Some(strip) = scene.strip.as_ref().filter(|_| ui.shows(STRIP)) else {
        return;
    };
    let shown = shown.clamp(0.0, 1.0);
    if shown <= 0.0 {
        return;
    }
    let down = ((1.0 - shown) * RISE).round();
    let opening = strip.cards.iter().any(|card| card.mood == Mood::Opening);
    ui.paint(|canvas, fonts| {
        faded(canvas, STRIP, shown, |canvas| {
            let title = Rect::new(CONTENT_LEFT + 4.0, TITLE_Y + down, CONTENT_W - 8.0, 28.0);
            let style = bold(22.0, vision::INK_1);
            let mut room = title.w;
            if let Some(hint) = strip.hint {
                let style = medium(19.0, WARNING);
                fonts.draw_in(canvas, style, title, Align::End, hint);
                room -= fonts.measure(style, hint) + 24.0;
            }
            let text = fonts.ellipsize(style, &strip.title, room);
            fonts.draw_in(canvas, style, title, Align::Start, &text);

            for (index, card) in strip.cards.iter().enumerate() {
                let slot = card_rect(index);
                let slot = Rect::new(slot.x, slot.y + down, slot.w, slot.h);
                let spot = Some(Spot::Game(index, card.app_id));
                let usable = strip.open && !opening;
                let pressed = usable && scene.down == spot;
                let hovered = usable && scene.hover == spot;
                let keep = if opening && card.mood != Mood::Opening {
                    DIMMED
                } else {
                    1.0
                };
                faded(canvas, slot, keep, |canvas| {
                    let rect = vision::press_inset(slot, pressed);
                    let fill = if hovered || pressed {
                        vision::CARD_HOVER
                    } else {
                        vision::CARD_BG
                    };
                    canvas.fill_rounded_rect(rect, CARD_RADIUS, fill);
                    if hovered || pressed {
                        let edge = Color::rgba(255, 255, 255, 42);
                        canvas.stroke_rounded_rect(rect, CARD_RADIUS, 1.0, edge);
                    }
                    let side = ICON_SIDE as f32;
                    let middle = Point::new(slot.x + 12.0 + side * 0.5, slot.center().y);
                    let icon = Rect::new(middle.x - side * 0.5, middle.y - side * 0.5, side, side);
                    draw_game(canvas, fonts, card.icon.as_deref(), &card.name, icon, false);
                    let x = icon.right() + 16.0;
                    let width = slot.right() - 14.0 - x;
                    let style = bold(24.0, vision::INK_1).tracked(-0.01);
                    let name = fonts.ellipsize(style, &card.name, width);
                    let line = Rect::new(x, slot.y + 21.0, width, 32.0);
                    fonts.draw_in(canvas, style, line, Align::Start, &name);
                    let (text, ink) = match card.mood {
                        Mood::Failed if hovered || pressed => {
                            (TextId::GamesRetry.text(scene.language), vision::INK_1)
                        }
                        Mood::Failed => (card.line.as_str(), WARNING),
                        Mood::Opening => (card.line.as_str(), vision::INK_1),
                        Mood::Usual => (card.line.as_str(), vision::INK_2),
                    };
                    let line = Rect::new(x, slot.y + 54.0, width, 28.0);
                    let style = medium(20.0, ink).tabular();
                    fonts.draw_in(canvas, style, line, Align::Start, text);
                });
            }
        });
    });
    debug_assert!(card_rect(2).right() <= CONTENT_RIGHT + 0.5);
}
