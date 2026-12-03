//! What Perla writes over the water: the names of the pages on top, the state page with the window
//! to itself, and the state in small beside every other page. The other pages are the ones of
//! `pages.rs`, on the right.

use std::time::Instant;

use snail_ui::{Language, Rect};

use crate::glyphs::{Face as Font, Type};
use crate::kit::{id, Kit, BODY, SMALL};
use crate::liquid::{Layout, Pose};
use crate::look::srgb;
use crate::model::{Model, Page, Setup};
use crate::pages::{command, facts, fix_buttons, main_button, Action};
use crate::says::{self, t, Face};
use crate::scene::Finish;
use crate::stage::nav_name;

/// Where the text of the state page begins, from the left of the frame.
const LEFT: f32 = 60.0;

/// The pages by their names, a drop hanging from the one on screen. Returns the one asked for.
pub fn nav(kit: &mut Kit<'_>, model: &Model, layout: &Layout) -> Option<Page> {
    let mut asked = None;
    let mut x = layout.frame.x + LEFT - 16.0;
    let mut under = 0.0;
    for page in Page::ALL {
        let name = says::page(model.language, page);
        let here = page == model.page;
        // The width of the bold one, so nothing moves when another is chosen.
        let w = kit.width(name, BODY.bold()) + 32.0;
        let rect = Rect::new(x, 26.0, w, 44.0);
        let response = kit.touch(id(nav_name(page)), rect, false);
        let (style, ink) = if here {
            under = rect.center().x;
            (BODY.bold(), kit.inks.ink)
        } else if response.hovered {
            (BODY, kit.inks.ink)
        } else {
            (BODY, kit.inks.dim)
        };
        kit.line(rect, 0.5, name, style, ink);
        kit.ring(rect, 22.0, response);
        if response.clicked {
            asked = Some(page);
        }
        x += w + 4.0;
    }
    let at = kit.follow(id("nav-drop"), under, 2.2, 0.8);
    // It stretches while it runs.
    let away = ((at - under).abs() * 0.12).min(9.0);
    let drop = Rect::new(at - 4.5 - away, 61.0, 9.0 + away * 2.0, 9.0 - away * 0.35);
    let body = srgb(kit.matter().ssw[1]);
    let light = srgb(kit.matter().ssw[0]);
    kit.plate(drop, drop.h * 0.5, Finish::Flat(body), 1.0);
    let spot = Rect::new(drop.x + 2.0, drop.y + 1.6, 3.4, 3.4);
    kit.plate(spot, 1.7, Finish::Flat(light), 1.0);
    asked
}

/// The first size in which `text` takes few lines and no word is broken.
fn fit(kit: &mut Kit<'_>, text: &str, w: f32, sizes: &[(f32, f32, f32)]) -> Type {
    let mut last = Type::new(Font::Title, 30.0, 36.0).bold();
    for &(size, line, most) in sizes {
        let style = Type::new(Font::Title, size, line).bold();
        let whole = text
            .split_whitespace()
            .all(|word| kit.width(word, style) <= w);
        if whole && kit.height(text, style, w) <= most * line {
            return style;
        }
        last = style;
    }
    last
}

/// The state page: a sentence, what to do about it and, at the foot, the facts in one line.
pub fn state(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    layout: &Layout,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let frame = layout.frame;
    let coded = matches!(face.pose, Pose::Code(_));
    let w = if face.fix { 450.0 } else { 420.0 };
    let sizes: &[(f32, f32, f32)] = if face.fix || coded {
        &[(48.0, 51.0, 3.0), (40.0, 44.0, 3.0), (32.0, 37.0, 4.0)]
    } else {
        &[
            (62.0, 64.0, 2.0),
            (48.0, 51.0, 3.0),
            (38.0, 42.0, 3.0),
            (30.0, 35.0, 4.0),
        ]
    };
    let title = fit(kit, &face.title, w, sizes);
    let lead = if face.fix {
        Type::new(Font::Text, 17.0, 25.0)
    } else {
        Type::new(Font::Text, 19.0, 28.0)
    };
    let column = if face.fix { w } else { 380.0 };
    let said = kit.height(&face.title, title, w) + 16.0 + kit.height(&face.body, lead, column);
    let steps = if face.fix {
        14.0 + command(kit, model, Rect::new(0.0, 0.0, w, 0.0), false) + 18.0
    } else {
        28.0
    };
    // In the middle of the window, a little high, as the eye expects it.
    let tall = said + steps + 54.0;
    let mut y = (frame.h * 0.475 - tall * 0.5).max(92.0);
    let x = frame.x + LEFT;
    if let Some(step) = face.step {
        let at = Rect::new(x, y - 10.0, w, SMALL.line);
        let text = says::step(model.language, step);
        kit.line(at, 0.0, &text, SMALL.bold(), kit.inks.accent_ink);
        y += 14.0;
    }
    y += kit.title(Rect::new(x, y, w, 0.0), 0.0, &face.title, title) + 16.0;
    let ink = kit.inks.dim;
    y += kit.words(Rect::new(x, y, column, 0.0), 0.0, &face.body, lead, ink);
    if face.fix {
        y = command(kit, model, Rect::new(x, y + 14.0, w, 0.0), true) + 18.0;
        let x = fix_buttons(kit, model, x, y, 54.0, now, actions);
        let rest = Rect::new(x, y, frame.right() - x, 54.0);
        main_button(kit, model, face.main, rest, y, 54.0, false, actions);
        return;
    }
    let row = Rect::new(x, y, w, 54.0);
    main_button(kit, model, face.main, row, y + 28.0, 54.0, false, actions);

    // A notice card sits in the same bottom band on State.
    if model.setup != Setup::Done || model.current_notice(now).is_some() {
        return;
    }
    let l = model.language;
    let facts = facts(model);
    let mut line: Vec<String> = [facts.pc, facts.address].into_iter().flatten().collect();
    if let Some(video) = facts.video {
        line.extend(facts.hz);
        line.push(video.replace(", ", t(l, " at ", " a ")));
        line.extend(facts.ssw.map(|mode| format!("SSW {}", mode.to_lowercase())));
    }
    let style = Type::new(Font::Text, 15.0, 24.0).tabular();
    let limit = frame.right() - LEFT;
    let mut at = Rect::new(x, frame.bottom() - 54.0, 0.0, 24.0);
    for text in line {
        let room = limit - at.x;
        if room < 40.0 {
            break;
        }
        let needed = kit.width(&text, style) + 2.0;
        at.w = needed.min(room);
        kit.line(at, 0.0, &text, style, ink);
        if needed > room {
            break;
        }
        at.x += at.w + 24.0;
    }
}

/// The state in small, over the drop, on every other page.
pub fn aside(
    kit: &mut Kit<'_>,
    model: &Model,
    face: &Face,
    layout: &Layout,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let column = Rect::new(layout.frame.x + LEFT, 100.0, 372.0, 0.0);
    let button = main_button(kit, model, face.main, column, 102.0, 42.0, true, actions);
    let title = Type::new(Font::Title, 22.0, 28.0).bold();
    let w = column.w - button - if button > 0.0 { 16.0 } else { 0.0 };
    let mut y = column.y;
    y += kit.title(Rect::new(column.x, y, w, 0.0), 0.0, &face.title, title);
    let text = match &face.pose {
        Pose::Playing { frames, .. } => {
            let parts = [
                (frames.game, t(l, "from the game", "del juego")),
                (frames.ssw, t(l, "from SSW", "de SSW")),
                (frames.repeated, t(l, "repeated", "repetidos")),
            ];
            let parts: Vec<String> = parts
                .iter()
                .enumerate()
                .filter(|(i, (n, _))| *i == 0 || *n > 0)
                .map(|(_, (n, what))| format!("{n} {what}"))
                .collect();
            let parts: Vec<&str> = parts.iter().map(String::as_str).collect();
            says::join(l, &parts)
        }
        _ => face.body.clone(),
    };
    let style = Type::new(Font::Text, 15.0, 22.0).tabular();
    let w = if y < 150.0 && kit.width(&text, style) <= w {
        w
    } else {
        // Under the button, with the whole width.
        y = y.max(146.0 + 4.0);
        column.w
    };
    let ink = kit.inks.dim;
    kit.words(Rect::new(column.x, y + 2.0, w, 0.0), 0.0, &text, style, ink);
}

/// Under the drops of the options page when there is no game to count.
pub fn example(kit: &mut Kit<'_>, model: &Model, layout: &Layout, now: Instant) {
    // A message goes in the same place.
    if model.current_notice(now).is_some() {
        return;
    }
    let hz = model.hz();
    let text = match model.language {
        Language::English => format!("Example at {hz} Hz"),
        Language::Spanish => format!("Ejemplo a {hz} Hz"),
    };
    let x = layout.frame.x + LEFT;
    let at = Rect::new(x, layout.frame.bottom() - 54.0, 352.0, 24.0);
    kit.line(at, 0.5, &text, SMALL.tabular(), kit.inks.dim);
}
