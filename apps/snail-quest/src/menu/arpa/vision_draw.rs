//! Pure visionOS dark-mode spatial glass painter for the main Settings menu.
//!
//! Uses an independent Prototype v2 spatial grid: compact vertically centered
//! floating Tab Bar ornament (`TAB_BAR_RECT`), smoked dark glass window with
//! generous uniform margins (`MAIN_WINDOW_RECT`), featured Quality preset
//! cards, dynamic-height grouped row cards, right-aligned Apple controls, and
//! the close disc (`CHROME_RECT`).

use snail_ui::motion::SpringParams;
use snail_ui::vision;
use snail_ui::{
    draw_icon, Align, Canvas, Color, Fonts, Icon, Language, Point, Rect, Skin, TextId, TextStyle,
    Ui, Weight,
};

use super::rows::{Control, RowId, RowView, Section};
use super::{
    action_rect, area, bubble_center, bubble_paint, control_rect, motion, option_rect_for,
    row_rect, stop_x, tab_rect, toggle_range_stop_x, undo_rect, Motion, Place, Scene, Spot, BACK,
    CONTROL_X, END_X, FOOT, FOOT_Y, HEADER, HISTORY_W, ORIGIN, PLUS_X, TEXT_X, TOGGLE_RANGE_PLUS_X,
    TOGGLE_RANGE_VALUE_END,
};
use crate::menu::model::PRESETS;
use snail_ui::arpa as art;

/// Master switch for the visionOS dark-mode main Settings menu aesthetic.
pub(crate) const ENABLED: bool = true;

const NAME_SIZE: f32 = 24.5;
const SUB_SIZE: f32 = 18.0;
const VALUE_SIZE: f32 = 29.0;
const PILL_TEXT_SIZE: f32 = 19.5;
const BUTTON_TEXT_SIZE: f32 = 20.5;

/// Compact, vertically centered floating left Tab Bar ornament (`208 × 400 px`, 6 sections).
pub(crate) const TAB_BAR_RECT: Rect = Rect::new(12.0, 212.0, 208.0, 400.0);
/// Primary dark smoked-glass window (`1116 × 784 px`).
pub(crate) const MAIN_WINDOW_RECT: Rect = Rect::new(240.0, 20.0, 1116.0, 784.0);

/// Horizontal inner window bounds with symmetric margins.
pub(super) const CONTENT_LEFT: f32 = 272.0;
pub(super) const CONTENT_RIGHT: f32 = 1328.0;
pub(super) const CONTENT_W: f32 = CONTENT_RIGHT - CONTENT_LEFT;

/// The `(×)` below `MAIN_WINDOW_RECT`, centred. The panel has no grab bar:
/// it is taken hold of with the grip, anywhere on its windows.
pub(crate) const CHROME_CX: f32 = MAIN_WINDOW_RECT.x + MAIN_WINDOW_RECT.w * 0.5;
pub(crate) const CHROME_Y: f32 = 842.0;
pub(super) const CHROME_RECT: Rect = Rect::new(676.0, 808.0, 260.0, 72.0);

pub(super) fn close_hit_rect() -> Rect {
    Rect::new(CHROME_CX - 30.0, CHROME_Y - 28.0, 60.0, 56.0)
}

fn bold(size: f32, color: Color) -> TextStyle {
    TextStyle::new(size, Weight::Bold, color)
}

fn medium(size: f32, color: Color) -> TextStyle {
    TextStyle::new(size, Weight::Medium, color)
}

fn fitted(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    mut style: TextStyle,
    rect: Rect,
    align: Align,
    text: &str,
) {
    let smallest = style.size * 0.72;
    while style.size > smallest && fonts.measure(style, text) > rect.w {
        style.size -= 1.0;
    }
    fonts.draw_in(canvas, style, rect, align, text);
}

fn section_subtitle(section: Section, language: Language) -> &'static str {
    match section {
        Section::Pc => TextId::ArpaSectionPcSub,
        Section::Image => TextId::ArpaSectionImageSub,
        Section::Desktop => TextId::ArpaSectionDesktopSub,
        Section::Audio => TextId::ArpaSectionAudioSub,
        Section::Tracking => TextId::ArpaSectionTrackingSub,
        Section::Settings => TextId::ArpaSectionSettingsSub,
    }
    .text(language)
}

/// Neutral dark skin passed to `pages::draw` and `alarm::draw` so takeover
/// keypads and sleep alarms inherit the same smoked dark glass aesthetic.
fn vision_skin() -> Skin {
    Skin {
        deep: Color::rgb(20, 22, 27),
        mid: Color::rgb(32, 35, 42),
        wave: Color::rgba(255, 255, 255, 28),
        edge: Color::rgba(255, 255, 255, 55),
        liquid: vision::PILL_SELECTED,
        ink: vision::INK_1,
        ink_dark: vision::INK_DARK,
        warn: vision::ORANGE,
        rim: [
            Color::rgba(255, 255, 255, 65),
            Color::rgba(255, 255, 255, 35),
            Color::rgba(255, 255, 255, 20),
        ],
        nacre: false,
    }
}

/// Draws the compact Tab Bar ornament, main smoked-glass window, dynamic grouped
/// settings card, footer divider, and the close disc.
fn draw_backdrop(ui: &mut Ui<'_>, scene: &Scene) {
    let glass = vision::GlassMode::from(scene.glass_blur);
    ui.paint(|canvas, _| {
        canvas.clear(Color::TRANSPARENT);
        // No drop shadows: their hard steps read as a badly cut picture below
        // the windows when the panel is seen at an angle.
        vision::glass_ornament_mode(canvas, TAB_BAR_RECT, 34.0, glass);

        vision::glass_window_mode(canvas, MAIN_WINDOW_RECT, 36.0, glass);

        if scene.takeover.is_none() && !scene.rows.is_empty() {
            // The rows between those that are cards themselves share one card.
            let plain = |view: &RowView| view.id != RowId::Quality && view.cards.is_empty();
            let mut first = 0;
            for group in scene.rows.chunk_by(|a, b| plain(a) && plain(b)) {
                let places = &scene.places[first..first + group.len()];
                first += group.len();
                if !plain(&group[0]) {
                    continue;
                }
                let end = |place: &Place| ORIGIN.y + place.y + place.half;
                let top = ORIGIN.y + places[0].y - places[0].half;
                let height = end(&places[places.len() - 1]) - top;
                let card = Rect::new(CONTENT_LEFT, top, CONTENT_W, height);
                vision::glass_card(canvas, card, 22.0);
                for place in &places[..places.len() - 1] {
                    let (from, to) = (CONTENT_LEFT + 20.0, CONTENT_RIGHT - 20.0);
                    vision::hairline_h(canvas, from, to, end(place));
                }
            }
            vision::hairline_h(canvas, CONTENT_LEFT, CONTENT_RIGHT, 716.0);
        }

        vision::close_disc_mode(
            canvas,
            Point::new(CHROME_CX, CHROME_Y),
            scene.hover == Some(Spot::Close) || scene.down == Some(Spot::Close),
            glass,
        );
    });
}

fn draw_column(ui: &mut Ui<'_>, scene: &Scene) {
    let active_center = bubble_center(scene.section.index());
    let (gliding_y, _) = ui.glide(
        "vnav_y",
        SpringParams::new(5.2, 0.96),
        active_center.y - 27.0,
        TAB_BAR_RECT,
    );
    if ui.shows(TAB_BAR_RECT) {
        let active_pressed = scene.down == Some(Spot::Section(scene.section.index()));
        let active_r = vision::press_inset(
            Rect::new(active_center.x - 94.0, gliding_y, 188.0, 54.0),
            active_pressed,
        );
        ui.paint(|canvas, _| {
            canvas.fill_rounded_rect(active_r, active_r.h * 0.5, vision::TAB_SELECTED);
            canvas.stroke_rounded_rect(
                active_r,
                active_r.h * 0.5,
                1.0,
                Color::rgba(255, 255, 255, 36),
            );
        });
    }
    for (index, section) in super::rows::Section::ALL.into_iter().enumerate() {
        let cell = bubble_paint(index);
        if !ui.shows(cell) {
            continue;
        }
        let active = section == scene.section;
        let hot = scene.hover == Some(Spot::Section(index));
        let pressed = scene.down == Some(Spot::Section(index));
        let center = bubble_center(index);
        let name = section.name().text(scene.language);

        ui.paint(|canvas, fonts| {
            let pill_rect = vision::press_inset(
                Rect::new(center.x - 94.0, center.y - 27.0, 188.0, 54.0),
                pressed,
            );
            let pill_r = pill_rect.h * 0.5;
            if !active && (hot || pressed) {
                canvas.fill_rounded_rect(pill_rect, pill_r, vision::CARD_HOVER);
            }

            let fg = if active || hot {
                vision::INK_1
            } else {
                vision::INK_2
            };
            draw_icon(
                canvas,
                section.icon(),
                Point::new(pill_rect.x + 26.0, pill_rect.center().y),
                24.0,
                fg,
            );
            let badge_pad = if scene.badges[index].is_some() {
                16.0
            } else {
                0.0
            };
            let label_rect = Rect::new(
                pill_rect.x + 48.0,
                pill_rect.y,
                pill_rect.w - 58.0 - badge_pad,
                pill_rect.h,
            );
            let label_style = if active {
                bold(20.0, fg)
            } else {
                medium(20.0, fg)
            };
            fitted(canvas, fonts, label_style, label_rect, Align::Start, name);

            if let Some(warn) = scene.badges[index] {
                let badge_col = if warn { vision::ORANGE } else { vision::GREEN };
                canvas.fill_circle(
                    Point::new(pill_rect.right() - 14.0, pill_rect.center().y),
                    4.5,
                    badge_col,
                );
            }
        });
    }
}

fn draw_header(ui: &mut Ui<'_>, scene: &Scene) {
    let count = scene.pages.len();
    let mut active_pill = None;
    if count > 1 && scene.takeover.is_none() {
        let target = tab_rect(scene.page, count);
        let key = format!("vtab{:?}{count}", scene.section);
        let (x, _) = ui.glide(&key, SpringParams::new(5.2, 0.95), target.x, HEADER);
        active_pill = Some(Rect::new(x, target.y + 4.0, target.w, target.h - 8.0));
    }
    if !ui.shows(HEADER) {
        return;
    }

    ui.paint(|canvas, fonts| {
        // Compute status pill widths first so title/subtitle cleanly respect right edge.
        let styled = |index: usize, warn: bool| {
            let color = if warn {
                vision::ORANGE
            } else if index == 0 {
                vision::INK_1
            } else {
                vision::INK_2
            };
            if index == 0 {
                bold(18.5, color).tabular()
            } else {
                medium(18.5, color).tabular()
            }
        };
        let widths: Vec<f32> = scene
            .status
            .iter()
            .enumerate()
            .map(|(index, (text, warn))| {
                let has_dot = *warn || index == 0;
                fonts.measure(styled(index, *warn), text) + if has_dot { 36.0 } else { 24.0 }
            })
            .collect();

        let status_max_left = CONTENT_LEFT + 540.0;
        let mut right = CONTENT_RIGHT;
        let total_status_w =
            widths.iter().sum::<f32>() + 8.0 * widths.len().saturating_sub(1) as f32;
        let all = total_status_w <= CONTENT_RIGHT - status_max_left;
        let mut status_left = CONTENT_RIGHT;
        for (index, (text, warn)) in scene.status.iter().enumerate().rev() {
            let pill_w = widths[index];
            if !(all || *warn && pill_w <= CONTENT_RIGHT - status_max_left) {
                continue;
            }
            let pill_r = Rect::new(right - pill_w, 50.0, pill_w, 34.0);
            let border = if *warn {
                vision::ORANGE.with_alpha(90)
            } else {
                Color::rgba(255, 255, 255, 24)
            };
            canvas.fill_rounded_rect(pill_r, 17.0, Color::rgba(0, 0, 0, 82));
            canvas.stroke_rounded_rect(pill_r, 17.0, 1.0, border);
            let mut text_x = pill_r.x + 12.0;
            if *warn || index == 0 {
                let dot_col = if *warn { vision::ORANGE } else { vision::GREEN };
                canvas.fill_circle(Point::new(pill_r.x + 14.0, pill_r.center().y), 4.0, dot_col);
                text_x += 12.0;
            }
            let text_r = Rect::new(text_x, pill_r.y, pill_r.right() - text_x - 10.0, pill_r.h);
            fonts.draw_in(canvas, styled(index, *warn), text_r, Align::Center, text);
            status_left = pill_r.x;
            right -= pill_w + 8.0;
        }

        // Row 1 Left: Bold 32 px Section Title + Subtitle
        let title_w = (status_left - CONTENT_LEFT - 18.0).max(220.0);
        let title_rect = Rect::new(CONTENT_LEFT, 42.0, title_w, 36.0);
        let name = scene.section.name().text(scene.language);
        fitted(
            canvas,
            fonts,
            bold(32.0, vision::INK_1).tracked(-0.02),
            title_rect,
            Align::Start,
            name,
        );
        let sub_rect = Rect::new(CONTENT_LEFT, 80.0, title_w, 22.0);
        let sub = section_subtitle(scene.section, scene.language);
        fitted(
            canvas,
            fonts,
            medium(16.0, vision::INK_2),
            sub_rect,
            Align::Start,
            sub,
        );

        // Row 2: Suppress sub-tabs during takeover (Pairing / Manual IP) so title and tabs never collide.
        if scene.takeover.is_some() {
            vision::hairline_h(canvas, CONTENT_LEFT, CONTENT_RIGHT, 114.0);
        } else if count > 1 {
            let first = tab_rect(0, count);
            let last = tab_rect(count - 1, count);
            let track = Rect::new(
                first.x - 4.0,
                first.y,
                last.right() - first.x + 8.0,
                first.h,
            );
            canvas.fill_rounded_rect(track, track.h * 0.5, vision::PILL_TRACK);
            canvas.stroke_rounded_rect(track, track.h * 0.5, 1.0, Color::rgba(255, 255, 255, 16));

            let active_r = active_pill
                .map(|r| vision::press_inset(r, scene.down == Some(Spot::Page(scene.page))));
            if let Some(active_r) = active_r {
                canvas.fill_rounded_rect(active_r, active_r.h * 0.5, vision::PILL_SELECTED);
            }

            for (index, page_id) in scene.pages.iter().enumerate() {
                let rect = tab_rect(index, count);
                let pressed = scene.down == Some(Spot::Page(index));
                let pill_r = vision::press_inset(
                    Rect::new(rect.x, rect.y + 4.0, rect.w, rect.h - 8.0),
                    pressed,
                );
                let hovered = scene.hover == Some(Spot::Page(index));
                let is_selected = index == scene.page;
                if (hovered || pressed) && !is_selected {
                    canvas.fill_rounded_rect(pill_r, pill_r.h * 0.5, vision::CARD_HOVER);
                }
                let base_ink = if hovered {
                    vision::INK_1
                } else {
                    vision::INK_2
                };
                fitted(
                    canvas,
                    fonts,
                    bold(PILL_TEXT_SIZE, base_ink),
                    pill_r.inset_xy(8.0, 0.0),
                    Align::Center,
                    page_id.text(scene.language),
                );
            }
            if let Some(active_r) = active_r {
                let prev_clip = canvas.set_clip(active_r.intersect(canvas.clip()));
                for (index, page_id) in scene.pages.iter().enumerate() {
                    let rect = tab_rect(index, count);
                    let pressed = scene.down == Some(Spot::Page(index));
                    let pill_r = vision::press_inset(
                        Rect::new(rect.x, rect.y + 4.0, rect.w, rect.h - 8.0),
                        pressed,
                    );
                    if !pill_r.intersect(active_r).is_empty() {
                        fitted(
                            canvas,
                            fonts,
                            bold(PILL_TEXT_SIZE, vision::INK_DARK),
                            pill_r.inset_xy(8.0, 0.0),
                            Align::Center,
                            page_id.text(scene.language),
                        );
                    }
                }
                canvas.set_clip(prev_clip);
            }
        } else {
            let caption = match scene.section {
                Section::Audio => TextId::ArpaAudioControlsCaption,
                _ => TextId::ArpaOptionsCaption,
            }
            .text(scene.language);
            fonts.draw_in(
                canvas,
                bold(13.5, vision::INK_3).tracked(0.08),
                Rect::new(CONTENT_LEFT + 4.0, 126.0, 420.0, 22.0),
                Align::Start,
                caption,
            );
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_quality_cards(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    language: Language,
    place: Place,
    enabled: bool,
    names: &[String],
    selected: Option<usize>,
    allowed: u16,
    hover: Option<Spot>,
    down: Option<Spot>,
    gliding_x: Option<f32>,
) {
    for (option, _title) in names.iter().enumerate() {
        let usable = enabled && allowed & (1 << option.min(15)) != 0;
        let hovered = hover == Some(Spot::Option(0, option)) && usable;
        let pressed = down == Some(Spot::Option(0, option)) && usable;
        let card_r = vision::press_inset(
            option_rect_for(Some(RowId::Quality), place, option, names.len()),
            pressed,
        );
        if hovered || pressed {
            canvas.fill_rounded_rect(card_r, 18.0, vision::CARD_HOVER);
            canvas.stroke_rounded_rect(card_r, 18.0, 1.0, Color::rgba(255, 255, 255, 42));
        } else {
            vision::glass_card(canvas, card_r, 18.0);
        }
    }

    let active_r = selected.filter(|s| *s < names.len()).map(|sel| {
        let base = option_rect_for(Some(RowId::Quality), place, sel, names.len());
        let pressed =
            down == Some(Spot::Option(0, sel)) && enabled && allowed & (1 << sel.min(15)) != 0;
        let r = Rect::new(gliding_x.unwrap_or(base.x), base.y, base.w, base.h);
        vision::press_inset(r, pressed)
    });
    if let Some(ar) = active_r {
        let fill = if enabled {
            vision::PILL_SELECTED
        } else {
            Color::rgba(255, 255, 255, 48)
        };
        canvas.fill_rounded_rect(ar, 18.0, fill);
    }

    for (option, title) in names.iter().enumerate() {
        let usable = enabled && allowed & (1 << option.min(15)) != 0;
        let pressed = down == Some(Spot::Option(0, option)) && usable;
        let card_r = vision::press_inset(
            option_rect_for(Some(RowId::Quality), place, option, names.len()),
            pressed,
        );
        let title_col = if usable { vision::INK_1 } else { vision::INK_3 };
        let sub_col = if usable { vision::INK_2 } else { vision::INK_3 };
        let sub = if let Some(preset) = PRESETS.get(option) {
            format!("{} × {}", preset.eye_width, preset.eye_height)
        } else {
            TextId::ArpaPresetCustomSub.text(language).to_owned()
        };
        fitted(
            canvas,
            fonts,
            bold(21.0, title_col),
            Rect::new(card_r.x + 16.0, card_r.y + 14.0, card_r.w - 32.0, 28.0),
            Align::Start,
            title,
        );
        fitted(
            canvas,
            fonts,
            medium(14.5, sub_col).tabular(),
            Rect::new(card_r.x + 16.0, card_r.y + 46.0, card_r.w - 32.0, 22.0),
            Align::Start,
            &sub,
        );
    }

    if let Some(ar) = active_r {
        let prev_clip = canvas.set_clip(ar.intersect(canvas.clip()));
        let title_col = if enabled {
            vision::INK_DARK
        } else {
            vision::INK_1
        };
        let sub_col = if enabled {
            Color::rgba(17, 19, 24, 185)
        } else {
            vision::INK_2
        };
        for (option, title) in names.iter().enumerate() {
            let usable = enabled && allowed & (1 << option.min(15)) != 0;
            let pressed = down == Some(Spot::Option(0, option)) && usable;
            let card_r = vision::press_inset(
                option_rect_for(Some(RowId::Quality), place, option, names.len()),
                pressed,
            );
            if card_r.intersect(ar).is_empty() {
                continue;
            }
            let sub = if let Some(preset) = PRESETS.get(option) {
                format!("{} × {}", preset.eye_width, preset.eye_height)
            } else {
                TextId::ArpaPresetCustomSub.text(language).to_owned()
            };
            fitted(
                canvas,
                fonts,
                bold(21.0, title_col),
                Rect::new(card_r.x + 16.0, card_r.y + 14.0, card_r.w - 32.0, 28.0),
                Align::Start,
                title,
            );
            fitted(
                canvas,
                fonts,
                medium(14.5, sub_col).tabular(),
                Rect::new(card_r.x + 16.0, card_r.y + 46.0, card_r.w - 32.0, 22.0),
                Align::Start,
                &sub,
            );
        }
        canvas.set_clip(prev_clip);
    }
}

/// The options of a row as cards with a picture: beside the text when they are
/// wide, over it when they are square. `active_x` is where the light of the
/// chosen one is.
fn draw_picture_cards(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    scene: &Scene,
    index: usize,
    active_x: Option<f32>,
) {
    let view = &scene.rows[index];
    let Control::Options {
        names, selected, ..
    } = &view.control
    else {
        return;
    };
    let rect_of = |option: usize| {
        let pressed = scene.down == Some(Spot::Option(index, option)) && view.enabled;
        let rect = option_rect_for(Some(view.id), scene.places[index], option, names.len());
        vision::press_inset(rect, pressed)
    };
    let mut contents = |canvas: &mut Canvas, option: usize, ink: Color, sub_ink: Color| {
        let rect = rect_of(option);
        let (icon, sub) = &view.cards[option];
        let square = rect.w < rect.h * 1.5;
        let (icon_at, icon_size, title, line, align) = if square {
            (
                Point::new(rect.center().x, rect.y + rect.h * 0.37),
                184.0,
                Rect::new(rect.x + 16.0, rect.bottom() - 98.0, rect.w - 32.0, 36.0),
                Rect::new(rect.x + 16.0, rect.bottom() - 60.0, rect.w - 32.0, 26.0),
                Align::Center,
            )
        } else {
            let text = rect.x + 176.0;
            let width = rect.right() - 20.0 - text;
            (
                Point::new(rect.x + 96.0, rect.center().y),
                124.0,
                Rect::new(text, rect.center().y - 38.0, width, 36.0),
                Rect::new(text, rect.center().y + 4.0, width, 30.0),
                Align::Start,
            )
        };
        draw_icon(canvas, *icon, icon_at, icon_size, ink);
        fitted(canvas, fonts, bold(28.0, ink), title, align, &names[option]);
        let style = medium(if square { 18.0 } else { 22.0 }, sub_ink).tabular();
        fitted(canvas, fonts, style, line, align, sub);
    };
    for option in 0..names.len().min(view.cards.len()) {
        let rect = rect_of(option);
        let spot = Some(Spot::Option(index, option));
        if view.enabled && (scene.hover == spot || scene.down == spot) {
            canvas.fill_rounded_rect(rect, 26.0, vision::CARD_HOVER);
            canvas.stroke_rounded_rect(rect, 26.0, 1.0, Color::rgba(255, 255, 255, 42));
        } else {
            vision::glass_card(canvas, rect, 26.0);
        }
        let (ink, sub_ink) = if view.enabled {
            (vision::INK_1, vision::INK_2)
        } else {
            (vision::INK_3, vision::INK_3)
        };
        contents(canvas, option, ink, sub_ink);
    }
    let Some((x, chosen)) = active_x.zip(*selected) else {
        return;
    };
    let base = rect_of(chosen);
    let slot = option_rect_for(Some(view.id), scene.places[index], chosen, names.len());
    let light = Rect::new(x + base.x - slot.x, base.y, base.w, base.h);
    if !view.enabled {
        canvas.stroke_rounded_rect(light, 26.0, 2.0, Color::rgba(255, 255, 255, 60));
        return;
    }
    // Opaque: the light inks under it must not show through.
    canvas.fill_rounded_rect(light, 26.0, Color::rgb(245, 245, 247));
    let clip = canvas.set_clip(light.intersect(canvas.clip()));
    for option in 0..names.len().min(view.cards.len()) {
        if !rect_of(option).intersect(light).is_empty() {
            let sub_ink = Color::rgba(17, 19, 24, 185);
            contents(canvas, option, vision::INK_DARK, sub_ink);
        }
    }
    canvas.set_clip(clip);
}

/// The arrow back, below the tabs, and the name of what is open.
fn draw_back(ui: &mut Ui<'_>, scene: &Scene) {
    let Some(title) = scene.back.filter(|_| ui.shows(BACK.inset(-4.0))) else {
        return;
    };
    let pressed = scene.down == Some(Spot::Back);
    let hovered = scene.hover == Some(Spot::Back);
    ui.paint(|canvas, fonts| {
        let center = Point::new(BACK.x + 20.0, BACK.center().y);
        let radius = if pressed { 16.5 } else { 18.0 };
        let ink = vision::circle_btn(canvas, center, radius, false, hovered || pressed);
        draw_icon(canvas, Icon::ChevronLeft, center, 20.0, ink);
        let text = Rect::new(BACK.x + 50.0, BACK.y, BACK.w - 56.0, BACK.h);
        let style = bold(22.0, vision::INK_1);
        fitted(
            canvas,
            fonts,
            style,
            text,
            Align::Start,
            title.text(scene.language),
        );
    });
}

fn draw_row(ui: &mut Ui<'_>, scene: &Scene, index: usize) {
    let view = &scene.rows[index];
    let place = scene.places[index];
    let motion_state = motion(ui, place, view);
    let rect = row_rect(place);
    let (gliding_opt_x, gliding_qual_x) = if view.id == RowId::Quality {
        let qx = if let Control::Options {
            names, selected, ..
        } = &view.control
        {
            selected.filter(|s| *s < names.len()).map(|sel| {
                let target = option_rect_for(Some(RowId::Quality), place, sel, names.len());
                ui.glide("vqual_x", SpringParams::new(5.2, 0.96), target.x, rect)
                    .0
            })
        } else {
            None
        };
        (None, qx)
    } else if let Control::Options {
        names, selected, ..
    } = &view.control
    {
        let ox = selected.filter(|s| *s < names.len()).map(|sel| {
            let target = option_rect_for(Some(view.id), place, sel, names.len());
            ui.glide(
                &format!("vopt{:?}", view.id),
                SpringParams::new(5.2, 0.96),
                target.x,
                rect,
            )
            .0
        });
        (ox, None)
    } else {
        (None, None)
    };
    if !ui.shows(rect) {
        return;
    }
    let y = ORIGIN.y + place.y;
    let ink = if view.enabled {
        vision::INK_1
    } else {
        vision::INK_3
    };
    let sub_ink = if view.sub_warn {
        vision::ORANGE.with_alpha(ink.a.max(200))
    } else if view.enabled {
        vision::INK_2
    } else {
        vision::INK_3
    };

    ui.paint(|canvas, fonts| {
        if !view.cards.is_empty() {
            draw_picture_cards(canvas, fonts, scene, index, gliding_opt_x);
            return;
        }
        if view.id == RowId::Quality {
            if let Control::Options {
                names,
                selected,
                allowed,
            } = &view.control
            {
                draw_quality_cards(
                    canvas,
                    fonts,
                    scene.language,
                    place,
                    view.enabled,
                    names,
                    *selected,
                    *allowed,
                    scene.hover,
                    scene.down,
                    gliding_qual_x,
                );
                return;
            }
        }

        let text_x = match view.icon {
            Some(icon) => {
                let center = Point::new(ORIGIN.x + TEXT_X + 17.0, y);
                draw_icon(canvas, icon, center, 34.0, ink);
                TEXT_X + 52.0
            }
            None => TEXT_X,
        };
        let name = area(text_x, place.y - 34.0, CONTROL_X - 24.0, place.y - 2.0);
        fitted(
            canvas,
            fonts,
            bold(NAME_SIZE, ink),
            name,
            Align::Start,
            &view.name,
        );
        let sub = area(text_x, place.y + 4.0, CONTROL_X - 24.0, place.y + 32.0);
        fitted(
            canvas,
            fonts,
            medium(SUB_SIZE, sub_ink),
            sub,
            Align::Start,
            &view.sub,
        );

        match &view.control {
            Control::Range {
                last,
                usual,
                value,
                unit,
                ..
            } => {
                if let Motion::Drop { x, .. } = motion_state {
                    let from_x = stop_x(0, *last);
                    let to_x = stop_x(*last, *last);
                    let span = (to_x - from_x).max(1.0);
                    let val_01 = ((x - from_x) / span).clamp(0.0, 1.0);
                    let def_01 =
                        usual.map(|u| ((stop_x(u, *last) - from_x) / span).clamp(0.0, 1.0));
                    let track_rect = Rect::new(from_x, y - 14.0, span, 28.0);
                    vision::slider_track(canvas, track_rect, val_01, def_01);
                }

                for (spot, cx_off, icon) in [
                    (Spot::Minus(index), art::STEP, Icon::Minus),
                    (Spot::Plus(index), PLUS_X, Icon::Plus),
                ] {
                    let center = Point::new(ORIGIN.x + CONTROL_X + cx_off, y);
                    let hovered = scene.hover == Some(spot);
                    let pressed = scene.down == Some(spot);
                    let rad = if pressed { 16.5 } else { 18.0 };
                    let fg = if view.enabled {
                        vision::circle_btn(canvas, center, rad, false, hovered || pressed)
                    } else {
                        canvas.fill_circle(center, 18.0, vision::CARD_BG);
                        vision::INK_3
                    };
                    draw_icon(canvas, icon, center, 18.0, fg);
                }
                draw_figure(canvas, fonts, y, value, unit, ink);
            }
            Control::Options {
                names,
                selected,
                allowed,
            } => {
                let usable = |opt: usize| view.enabled && allowed & (1 << opt.min(15)) != 0;
                if !names.is_empty() {
                    let first_r = option_rect_for(Some(view.id), place, 0, names.len());
                    let last_r =
                        option_rect_for(Some(view.id), place, names.len() - 1, names.len());
                    let track = Rect::new(
                        first_r.x - 4.0,
                        first_r.y - 4.0,
                        last_r.right() - first_r.x + 8.0,
                        first_r.h + 8.0,
                    );
                    canvas.fill_rounded_rect(track, track.h * 0.5, vision::PILL_TRACK);
                    canvas.stroke_rounded_rect(
                        track,
                        track.h * 0.5,
                        1.0,
                        Color::rgba(255, 255, 255, 16),
                    );
                }

                let active_r = gliding_opt_x
                    .zip(selected.filter(|s| *s < names.len()))
                    .map(|(gx, sel)| {
                        let base_r = option_rect_for(Some(view.id), place, sel, names.len());
                        let pressed = scene.down == Some(Spot::Option(index, sel)) && usable(sel);
                        vision::press_inset(Rect::new(gx, base_r.y, base_r.w, base_r.h), pressed)
                    });
                if let Some(active_r) = active_r {
                    let fill = if view.enabled {
                        vision::PILL_SELECTED
                    } else {
                        Color::rgba(255, 255, 255, 44)
                    };
                    canvas.fill_rounded_rect(active_r, active_r.h * 0.5, fill);
                }

                for (option, text) in names.iter().enumerate() {
                    let pressed = scene.down == Some(Spot::Option(index, option)) && usable(option);
                    let pill_r = vision::press_inset(
                        option_rect_for(Some(view.id), place, option, names.len()),
                        pressed,
                    );
                    let is_selected = *selected == Some(option);
                    let hovered =
                        scene.hover == Some(Spot::Option(index, option)) && usable(option);
                    if !is_selected && (hovered || pressed) {
                        canvas.fill_rounded_rect(pill_r, pill_r.h * 0.5, vision::CARD_HOVER);
                    }
                    let fg = if usable(option) {
                        if hovered || pressed {
                            vision::INK_1
                        } else {
                            vision::INK_2
                        }
                    } else {
                        vision::INK_3
                    };
                    fitted(
                        canvas,
                        fonts,
                        bold(PILL_TEXT_SIZE, fg),
                        pill_r.inset_xy(8.0, 0.0),
                        Align::Center,
                        text,
                    );
                }
                if let Some(active_r) = active_r {
                    let prev_clip = canvas.set_clip(active_r.intersect(canvas.clip()));
                    let sel_fg = if view.enabled {
                        vision::INK_DARK
                    } else {
                        vision::INK_2
                    };
                    for (option, text) in names.iter().enumerate() {
                        let pressed =
                            scene.down == Some(Spot::Option(index, option)) && usable(option);
                        let pill_r = vision::press_inset(
                            option_rect_for(Some(view.id), place, option, names.len()),
                            pressed,
                        );
                        if !pill_r.intersect(active_r).is_empty() {
                            fitted(
                                canvas,
                                fonts,
                                bold(PILL_TEXT_SIZE, sel_fg),
                                pill_r.inset_xy(8.0, 0.0),
                                Align::Center,
                                text,
                            );
                        }
                    }
                    canvas.set_clip(prev_clip);
                }
            }
            Control::Toggle { on } => {
                let right = ORIGIN.x + END_X;
                let sw_r = Rect::new(right - 68.0, y - 19.0, 68.0, 38.0);
                let hovered = scene.hover == Some(Spot::Switch(index));
                let pressed = scene.down == Some(Spot::Switch(index));
                let fill_01 = match motion_state {
                    Motion::Knob { fill, .. } => fill,
                    _ => {
                        if *on {
                            1.0
                        } else {
                            0.0
                        }
                    }
                };
                vision::apple_switch_animated(canvas, sw_r, fill_01, hovered, pressed);
                let word = if *on { TextId::ArpaOn } else { TextId::ArpaOff };
                let label_r = Rect::new(sw_r.x - 138.0, y - 16.0, 124.0, 32.0);
                fonts.draw_in(
                    canvas,
                    medium(
                        BUTTON_TEXT_SIZE,
                        if *on { vision::INK_1 } else { vision::INK_2 },
                    ),
                    label_r,
                    Align::End,
                    word.text(scene.language),
                );
            }
            Control::ToggleRange {
                on,
                range_enabled,
                last,
                usual,
                value,
                unit,
                ..
            } => {
                let range_active = *range_enabled;
                if let Motion::ToggleRange {
                    drop_x, knob_fill, ..
                } = motion_state
                {
                    let from_x = toggle_range_stop_x(0, *last);
                    let to_x = toggle_range_stop_x(*last, *last);
                    let span = (to_x - from_x).max(1.0);
                    let val_01 = ((drop_x - from_x) / span).clamp(0.0, 1.0);
                    let def_01 = usual
                        .map(|u| ((toggle_range_stop_x(u, *last) - from_x) / span).clamp(0.0, 1.0));
                    let track_rect = Rect::new(from_x, y - 14.0, span, 28.0);
                    vision::slider_track_enabled(canvas, track_rect, val_01, def_01, range_active);

                    let right = ORIGIN.x + END_X;
                    let sw_r = Rect::new(right - 68.0, y - 19.0, 68.0, 38.0);
                    let hovered = view.enabled && scene.hover == Some(Spot::Switch(index));
                    let pressed = view.enabled && scene.down == Some(Spot::Switch(index));
                    let fill_01 = if view.enabled {
                        knob_fill
                    } else if *on {
                        0.4
                    } else {
                        0.0
                    };
                    vision::apple_switch_animated(canvas, sw_r, fill_01, hovered, pressed);
                }

                for (spot, cx_off, icon) in [
                    (Spot::Minus(index), art::STEP, Icon::Minus),
                    (Spot::Plus(index), TOGGLE_RANGE_PLUS_X, Icon::Plus),
                ] {
                    let center = Point::new(ORIGIN.x + CONTROL_X + cx_off, y);
                    let hovered = scene.hover == Some(spot);
                    let pressed = scene.down == Some(spot);
                    let rad = if pressed && range_active { 16.5 } else { 18.0 };
                    let fg = if range_active {
                        vision::circle_btn(canvas, center, rad, false, hovered || pressed)
                    } else {
                        canvas.fill_circle(center, 18.0, vision::CARD_BG);
                        vision::INK_3
                    };
                    draw_icon(canvas, icon, center, 18.0, fg);
                }

                let val_ink = if range_active {
                    vision::INK_1
                } else {
                    vision::INK_3
                };
                let right = ORIGIN.x + CONTROL_X + TOGGLE_RANGE_VALUE_END;
                let room = TOGGLE_RANGE_VALUE_END - (TOGGLE_RANGE_PLUS_X + art::STEP + 8.0);
                draw_figure_in(canvas, fonts, y, right, room, (value, unit), val_ink);
            }
            Control::Action { label, .. } => {
                let pressed = scene.down == Some(Spot::Button(index));
                let btn_r = vision::press_inset(action_rect(place), pressed);
                let hovered = scene.hover == Some(Spot::Button(index));
                let front = match motion_state {
                    Motion::Front(front) => front,
                    _ => 0.0,
                };
                if front > 1.0 {
                    let fg = vision::accent_pill(canvas, btn_r, vision::BLUE, hovered);
                    let prog_w = front.clamp(0.0, btn_r.w);
                    let prev = canvas.set_clip(
                        Rect::new(btn_r.x, btn_r.y, prog_w, btn_r.h).intersect(canvas.clip()),
                    );
                    canvas.fill_rounded_rect(btn_r, btn_r.h * 0.5, Color::rgba(255, 255, 255, 55));
                    canvas.set_clip(prev);
                    fitted(
                        canvas,
                        fonts,
                        bold(BUTTON_TEXT_SIZE, fg),
                        btn_r.inset_xy(12.0, 0.0),
                        Align::Center,
                        label,
                    );
                } else {
                    let fg = vision::pill(canvas, btn_r, false, hovered);
                    let fg = if view.enabled {
                        if hovered {
                            fg
                        } else {
                            vision::INK_1
                        }
                    } else {
                        vision::INK_3
                    };
                    fitted(
                        canvas,
                        fonts,
                        bold(BUTTON_TEXT_SIZE, fg),
                        btn_r.inset_xy(12.0, 0.0),
                        Align::Center,
                        label,
                    );
                }
            }
            Control::Read {
                value,
                unit,
                bad,
                samples,
                limit,
                below: _,
            } => {
                let rect = control_rect(place, 0.0, HISTORY_W, 34.0);
                let (norm, th_01) = normalized_sparkline(samples, *limit);
                vision::sparkline(canvas, rect, &norm, th_01, *bad);
                let color = if *bad { vision::ORANGE } else { vision::INK_1 };
                draw_figure(canvas, fonts, y, value, unit, color);
            }
            Control::Fact { value, warn: bad } => {
                let rect = Rect::new(ORIGIN.x + CONTROL_X, y - 18.0, END_X - CONTROL_X, 36.0);
                let color = if *bad { vision::ORANGE } else { vision::INK_1 };
                fitted(
                    canvas,
                    fonts,
                    bold(23.0, color).tabular(),
                    rect,
                    Align::End,
                    value,
                );
            }
        }
    });
}

fn normalized_sparkline(samples: &[Option<f32>], limit: Option<f32>) -> (Vec<f32>, f32) {
    let valid: Vec<f32> = samples.iter().flatten().copied().collect();
    if valid.len() < 2 {
        return (Vec::new(), 0.0);
    }
    let peak = valid.iter().copied().fold(1.0_f32, f32::max).max(1.0);
    let ceiling = limit.map_or(0.0, |v| v.abs() * 1.4).max(peak);
    let norm = valid
        .into_iter()
        .map(|v| (v / ceiling).clamp(0.0, 1.0))
        .collect();
    let th_01 = limit.map_or(0.0, |v| (v.abs() / ceiling).clamp(0.05, 0.95));
    (norm, th_01)
}

fn draw_figure(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    y: f32,
    value: &str,
    unit: &str,
    color: Color,
) {
    let right = ORIGIN.x + END_X;
    let room = END_X - (CONTROL_X + PLUS_X + art::STEP + 10.0);
    draw_figure_in(canvas, fonts, y, right, room, (value, unit), color);
}

fn draw_figure_in(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    y: f32,
    mut right: f32,
    room: f32,
    (value, unit): (&str, &str),
    color: Color,
) {
    let mut style = bold(VALUE_SIZE, color).tabular().tracked(-0.02);
    let small = medium(
        VALUE_SIZE * 0.56,
        if color == vision::ORANGE || color == vision::INK_3 {
            color
        } else {
            vision::INK_2
        },
    );
    let unit_width = if unit.is_empty() {
        0.0
    } else {
        fonts.measure(small, unit) + 7.0
    };
    while style.size > 19.0 && fonts.measure(style, value) + unit_width > room {
        style.size -= 1.0;
    }
    let baseline = y + fonts.line_metrics(style).cap_height * 0.5;
    if !unit.is_empty() {
        let width = fonts.measure(small, unit);
        fonts.draw(canvas, small, right - width, baseline, unit);
        right -= unit_width;
    }
    let width = fonts.measure(style, value);
    fonts.draw(canvas, style, right - width, baseline, value);
}

fn draw_foot(ui: &mut Ui<'_>, scene: &Scene) {
    if !ui.shows(FOOT) {
        return;
    }
    let undo = scene
        .undo
        .as_ref()
        .map(|label| (undo_rect(ui, label), label));
    let hot = scene.hover == Some(Spot::Undo);
    ui.paint(|canvas, fonts| {
        let end = undo
            .as_ref()
            .map_or(CONTENT_RIGHT, |(rect, _)| rect.x - 28.0);
        let left = CONTENT_LEFT;
        let (note, warn) = &scene.note;
        let mut style = medium(20.0, if *warn { vision::ORANGE } else { vision::INK_2 });
        let mut lines = fonts.wrap(style, note, end - left);
        while lines.len() > 2 && style.size > 16.0 {
            style.size -= 1.0;
            lines = fonts.wrap(style, note, end - left);
        }
        let pitch = style.size * 1.28;
        let top = ORIGIN.y + FOOT_Y - pitch * lines.len() as f32 * 0.5;
        for (index, line) in lines.iter().enumerate() {
            let rect = Rect::new(left, top + pitch * index as f32, end - left, pitch);
            fonts.draw_in(canvas, style, rect, Align::Start, line);
        }
        if let Some((btn_r, label)) = &undo {
            let pressed = scene.down == Some(Spot::Undo);
            let btn_r = vision::press_inset(*btn_r, pressed);
            let fg = vision::pill(canvas, btn_r, false, hot || pressed);
            fitted(
                canvas,
                fonts,
                bold(18.5, if hot || pressed { fg } else { vision::INK_1 }),
                btn_r.inset_xy(20.0, 0.0),
                Align::Center,
                label,
            );
        }
    });
}

/// Paints the entire main Settings menu in pure visionOS dark glass.
pub(super) fn draw(ui: &mut Ui<'_>, scene: &Scene) {
    let skin = vision_skin();
    draw_backdrop(ui, scene);
    draw_column(ui, scene);
    draw_header(ui, scene);
    if let Some(page) = &scene.takeover {
        super::pages::draw(ui, scene, &skin, page);
    } else {
        draw_back(ui, scene);
        for index in 0..scene.rows.len() {
            draw_row(ui, scene, index);
        }
        super::games::draw(ui, scene);
        draw_foot(ui, scene);
    }
    if let Some(card) = &scene.card {
        super::alarm::draw(ui, scene, &skin, card);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::menu::arpa::bubble_cell;
    use crate::menu::arpa::rows::Section;
    use crate::menu::arpa::tests::{session, Menu};
    use snail_ui::encode_ppm;

    #[test]
    fn vision_settings_margins_chrome_and_tabs_stay_balanced() {
        const { assert!(TAB_BAR_RECT.h < MAIN_WINDOW_RECT.h * 0.72) };
        assert!(MAIN_WINDOW_RECT.x - TAB_BAR_RECT.right() >= 18.0);
        for idx in 0..Section::ALL.len() {
            let cell = bubble_cell(idx);
            assert!(cell.x >= TAB_BAR_RECT.x + 8.0);
            assert!(cell.right() <= TAB_BAR_RECT.right() - 8.0);
            assert!(cell.y >= TAB_BAR_RECT.y + 10.0);
            assert!(cell.bottom() <= TAB_BAR_RECT.bottom() - 10.0);
        }
        const { assert!(CONTENT_LEFT - MAIN_WINDOW_RECT.x >= 28.0) };
        assert!(MAIN_WINDOW_RECT.right() - CONTENT_RIGHT >= 28.0);
        const { assert!((ORIGIN.x + END_X) <= CONTENT_RIGHT - 18.0) };
        assert!(close_hit_rect().y >= MAIN_WINDOW_RECT.bottom() + 6.0);
    }

    #[test]
    fn vision_settings_dumps_image_and_pulse_screens() {
        let dump_ppm = std::env::var("SNAIL_DUMP_VISION_DIR").ok();
        let dump_rgba = std::env::var("SNAIL_DUMP_VISION_RGBA_DIR").ok();
        if dump_ppm.is_none() && dump_rgba.is_none() {
            return;
        }
        let bg = Color::rgb(12, 14, 18);
        let bright = Color::rgb(236, 240, 246);

        let mut menu = Menu::new(session(1));
        menu.open(Section::Image, 0);
        menu.settle();
        if let Some(dir) = &dump_rgba {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(
                format!("{dir}/settings_image.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
        }

        menu.open(Section::Image, 1);
        menu.settle();
        if let Some(dir) = &dump_ppm {
            let _ = std::fs::create_dir_all(dir);
            let _ = std::fs::write(
                format!("{dir}/settings_image.ppm"),
                encode_ppm(menu.panel.canvas(), bg),
            );
            let _ = std::fs::write(
                format!("{dir}/settings_image_bright.ppm"),
                encode_ppm(menu.panel.canvas(), bright),
            );
        }
        if let Some(dir) = &dump_rgba {
            let _ = std::fs::write(
                format!("{dir}/settings_video.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
        }

        if let Some(dir) = &dump_ppm {
            let write = |menu: &Menu, name: &str| {
                let image = encode_ppm(menu.panel.canvas(), bg);
                std::fs::write(format!("{dir}/{name}.ppm"), image).unwrap();
            };
            menu.open(Section::Tracking, 0);
            write(&menu, "body_standing");
            menu.click(menu.option(RowId::Profile, 1, 2));
            menu.rest();
            write(&menu, "body_seated");
            for part in 0..3 {
                menu.open(Section::Tracking, 2);
                let card = menu.option(RowId::BodyParts, part, 3);
                if part == 0 {
                    write(&menu, "body_parts");
                }
                menu.click(card);
                menu.rest();
                write(&menu, &format!("body_part_{part}"));
            }
            menu.open(Section::Settings, 5);
            menu.model.remote.edit(
                snail_protocol::SettingId::SPACE_DRAG_SPEED_PERCENT,
                snail_protocol::SettingValue::U32(350),
            );
            menu.settle();
            write(&menu, "settings_headset_on");
            std::fs::write(
                format!("{dir}/settings_headset_on_bright.ppm"),
                encode_ppm(menu.panel.canvas(), bright),
            )
            .unwrap();
            menu.model.space_drag = false;
            menu.settle();
            write(&menu, "settings_headset_off");
        }

        menu.open(Section::Pc, 2);
        menu.settle();
        if let Some(dir) = &dump_ppm {
            let _ = std::fs::write(
                format!("{dir}/settings_pulse.ppm"),
                encode_ppm(menu.panel.canvas(), bg),
            );
        }
        if let Some(dir) = &dump_rgba {
            let _ = std::fs::write(
                format!("{dir}/settings_pulse.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
            menu.open(Section::Settings, 2);
            menu.settle();
            let _ = std::fs::write(
                format!("{dir}/settings_sleep.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
            menu.open(Section::Settings, 0);
            menu.settle();
            let _ = std::fs::write(
                format!("{dir}/settings_interface.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
            menu.model.glass_blur = true;
            menu.model.glass_blur_gpu_us = 280;
            menu.settle();
            let _ = std::fs::write(
                format!("{dir}/settings_interface_blur.rgba"),
                vision::encode_rgba_dump(menu.panel.canvas()),
            );
            let mut offline = Menu::new(crate::menu::model::MenuModel {
                arpa: Some(Box::default()),
                ..crate::menu::model::MenuModel::default()
            });
            offline.open(Section::Desktop, 0);
            offline.settle();
            let _ = std::fs::write(
                format!("{dir}/settings_desktop_offline.rgba"),
                vision::encode_rgba_dump(offline.panel.canvas()),
            );
        }
    }
}
