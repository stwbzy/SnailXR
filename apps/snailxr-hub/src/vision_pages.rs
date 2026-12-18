//! Pure Apple visionOS dark spatial glass sidebar and Status (`Estado`) view for the desktop window.

use std::time::Instant;

use snail_ui::{Color, Rect};

use crate::glyphs::{Face as Font, Icon, Type};
use crate::kit::{id, Kit, BODY, HEADING, SECTION, SMALL};
use crate::liquid::{Layout, Pose};
use crate::model::{Model, Page, Setup};
use crate::pages::{command, fact_table, fix_buttons, main_button, Action};
use crate::says::{self, t, Face, Main};
use crate::scene::Finish;
use crate::stage::nav_name;

fn page_icon(page: Page) -> Icon {
    match page {
        Page::State => Icon::Pulse,
        Page::Options => Icon::Sliders,
        Page::Headsets => Icon::Headset,
        Page::Log => Icon::Lines,
        Page::Pc => Icon::Tower,
    }
}

fn status_dot_and_label(model: &Model, face: &Face) -> (Color, &'static str) {
    let l = model.language;
    let blue = Color::hex(0x0A84FF);
    let orange = Color::hex(0xFF9F0A);
    let red = Color::hex(0xFF453A);
    let green = Color::hex(0x30D158);
    let dim = Color::hex(0x8E96A4);

    if model.setup != Setup::Done {
        return match model.setup {
            Setup::Failed(_) => (red, t(l, "Install failed", "Error al instalar")),
            _ => (blue, t(l, "Setup", "Instalación")),
        };
    }
    if matches!(face.pose, Pose::Code(_)) {
        return (blue, t(l, "Pairing", "Emparejando"));
    }
    let Some(status) = model.daemon() else {
        return match &model.link {
            crate::model::Link::Down(_) => (red, t(l, "No reply", "Sin respuesta")),
            _ => (orange, t(l, "Starting", "Iniciando")),
        };
    };
    match status.state.as_str() {
        "running" if status.headset.is_some() => (green, t(l, "Connected", "Conectado")),
        "running" => (green, t(l, "Ready", "Listo")),
        "degraded" => (orange, t(l, "Attention", "Atención")),
        "starting" => (orange, t(l, "Starting", "Iniciando")),
        "stopping" => (dim, t(l, "Stopping", "Deteniendo")),
        "failed" => (red, t(l, "Stopped", "Detenido")),
        _ => (dim, t(l, "Stopped", "Detenido")),
    }
}

/// Draws the dual smoked dark glass containers: leading sidebar and main window.
pub fn shell(kit: &mut Kit<'_>, layout: &Layout) {
    kit.glass_window(layout.sidebar(), 26.0);
    kit.glass_window(layout.window(), 26.0);
}

/// Draws the leading vertical glass sidebar (`SnailXR` brand, gliding nav rows, session summary).
pub fn sidebar(kit: &mut Kit<'_>, model: &Model, face: &Face, layout: &Layout) -> Option<Page> {
    let l = model.language;
    let side = layout.sidebar().inset_xy(16.0, 22.0);
    let (dot_col, status_label) = status_dot_and_label(model, face);

    // Brand header + live semantic status pill row.
    kit.line(
        Rect::new(side.x + 8.0, side.y, side.w - 16.0, 28.0),
        0.0,
        "SnailXR",
        HEADING,
        kit.inks.ink,
    );
    let dot_r = Rect::new(side.x + 10.0, side.y + 38.0, 8.0, 8.0);
    kit.plate(dot_r, 4.0, Finish::Flat(dot_col), 1.0);
    kit.line(
        Rect::new(side.x + 24.0, side.y + 32.0, side.w - 32.0, 20.0),
        0.0,
        status_label,
        SMALL.bold(),
        kit.inks.dim,
    );
    kit.rule(side.x + 6.0, side.y + 62.0, side.w - 12.0);

    // Gliding active selection capsule + vertical nav list.
    let nav_top = side.y + 78.0;
    let row_h = 46.0;
    let gap = 6.0;
    let active_idx = Page::ALL.iter().position(|&p| p == model.page).unwrap_or(0);
    let gliding_y = kit.follow(
        id("vside-y"),
        nav_top + active_idx as f32 * (row_h + gap),
        4.8,
        0.96,
    );
    let active_pill = Rect::new(side.x, gliding_y, side.w, row_h);
    kit.plate(
        active_pill,
        23.0,
        Finish::Flat(Color::rgba(255, 255, 255, 28)),
        1.0,
    );

    let mut asked = None;
    for (i, page) in Page::ALL.into_iter().enumerate() {
        let here = page == model.page;
        let rect = Rect::new(side.x, nav_top + i as f32 * (row_h + gap), side.w, row_h);
        let response = kit.touch(id(nav_name(page)), rect, false);
        if !here && response.hovered {
            kit.plate(
                rect,
                23.0,
                Finish::Flat(Color::rgba(255, 255, 255, 13)),
                1.0,
            );
        }
        let fg = if here || response.hovered {
            kit.inks.ink
        } else {
            kit.inks.dim
        };
        kit.icon(page_icon(page), 19.0, rect.x + 24.0, rect.center().y, fg);
        let name = says::page(l, page);
        let style = if here { BODY.bold() } else { BODY };
        kit.line(
            Rect::new(rect.x + 44.0, rect.y, rect.w - 54.0, rect.h),
            0.0,
            name,
            style,
            fg,
        );
        kit.ring(rect, 23.0, response);
        if response.clicked {
            asked = Some(page);
        }
    }

    // Bottom live connection summary card inside the sidebar.
    let summary = Rect::new(side.x, side.bottom() - 92.0, side.w, 92.0);
    kit.glass_card(summary, 18.0);
    let inner = summary.inset_xy(14.0, 12.0);
    kit.line(
        Rect::new(inner.x, inner.y, inner.w, 18.0),
        0.0,
        t(l, "HEADSET", "VISOR"),
        SMALL.bold(),
        kit.inks.dim,
    );
    let headset = model
        .daemon()
        .and_then(|s| s.headset.as_deref())
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| t(l, "None connected", "Sin visor"));
    kit.line(
        Rect::new(inner.x, inner.y + 22.0, inner.w, 22.0),
        0.0,
        headset,
        BODY.bold(),
        kit.inks.ink,
    );
    let (meta, meta_col) = match &face.pose {
        Pose::Playing { frames, .. } => (
            format!("{} fps · SSW {}", frames.game, frames.ssw),
            kit.inks.accent_ink,
        ),
        Pose::Waiting { .. } => (
            t(l, "Server ready", "Servidor listo").to_owned(),
            kit.inks.dim,
        ),
        Pose::Code(_) => (
            t(l, "Code on screen", "Código activo").to_owned(),
            Color::hex(0x0A84FF),
        ),
        _ => (t(l, "Idle", "En reposo").to_owned(), kit.inks.dim),
    };
    kit.line(
        Rect::new(inner.x, inner.y + 46.0, inner.w, 18.0),
        0.0,
        &meta,
        SMALL.tabular(),
        meta_col,
    );

    asked
}

/// Renders the `Estado` (`Status`) page inside the main visionOS dark glass window.
pub fn state_page(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    layout: &Layout,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let body = layout.body;
    let btn_h = 46.0;
    let btn_reserve = if !face.fix && face.main != Main::None {
        210.0
    } else {
        0.0
    };
    let text_w = (body.w - 48.0 - btn_reserve).max(280.0);

    let mut title_style = Type::new(Font::Title, 32.0, 38.0).bold();
    while title_style.size > 24.0
        && face
            .title
            .split_whitespace()
            .any(|word| kit.width(word, title_style) > text_w)
    {
        title_style = Type::new(Font::Title, title_style.size - 2.0, title_style.line - 2.0).bold();
    }
    let step_h = if face.step.is_some() { 24.0 } else { 0.0 };
    let title_h = kit.height(&face.title, title_style, text_w);
    let body_h = kit.height(&face.body, BODY, text_w);
    let hero_h = (20.0 + step_h + title_h + 8.0 + body_h + 20.0).max(110.0);
    let hero = Rect::new(body.x, body.y, body.w, hero_h);
    kit.glass_card(hero, 22.0);

    let mut y = hero.y + 20.0;
    let left_x = hero.x + 24.0;
    if let Some(step) = face.step {
        let step_txt = says::step(l, step);
        kit.line(
            Rect::new(left_x, y, text_w, 20.0),
            0.0,
            &step_txt,
            SMALL.bold(),
            kit.inks.accent_ink,
        );
        y += 24.0;
    }
    y += kit.title(
        Rect::new(left_x, y, text_w, 0.0),
        0.0,
        &face.title,
        title_style,
    );
    kit.words(
        Rect::new(left_x, y + 8.0, text_w, 0.0),
        0.0,
        &face.body,
        BODY,
        kit.inks.dim,
    );
    if !face.fix && face.main != Main::None {
        let right_box = Rect::new(hero.right() - 230.0, hero.y, 206.0, hero.h);
        main_button(
            kit,
            model,
            face.main,
            right_box,
            hero.center().y - btn_h * 0.5,
            btn_h,
            true,
            actions,
        );
    }

    let mid_y = hero.bottom() + 18.0;
    if let Pose::Code(code) = &face.pose {
        let digits: Vec<char> = code.chars().collect();
        let count = digits.len().max(1);
        let card_w = 88.0;
        let card_h = 104.0;
        let gap = 16.0;
        let total_w = count as f32 * card_w + (count.saturating_sub(1)) as f32 * gap;
        let start_x = body.center().x - total_w * 0.5;
        let card_y = mid_y + 12.0;
        let digit_style = Type::new(Font::Title, 46.0, 52.0).bold().tabular();
        for (i, ch) in digits.into_iter().enumerate() {
            let card = Rect::new(start_x + i as f32 * (card_w + gap), card_y, card_w, card_h);
            kit.glass_card(card, 20.0);
            let s = ch.to_string();
            kit.line(card, 0.5, &s, digit_style, kit.inks.ink);
        }
    } else if face.fix {
        let cmd_bottom = command(kit, model, Rect::new(body.x, mid_y, body.w, 0.0), true);
        let btn_y = cmd_bottom + 14.0;
        let next_x = fix_buttons(kit, model, body.x, btn_y, 46.0, now, actions);
        let rest = Rect::new(next_x, btn_y, (body.right() - next_x).max(160.0), 46.0);
        main_button(kit, model, face.main, rest, btn_y, 46.0, false, actions);
    } else if let Pose::Playing { frames, .. } = face.pose {
        let gap = 14.0;
        let card_w = (body.w - gap * 2.0) / 3.0;
        let card_h = 92.0;
        let val_style = Type::new(Font::Title, 28.0, 34.0).bold().tabular();
        let metrics = [
            (
                t(l, "GAME FRAMES", "DEL JUEGO"),
                format!("{} fps", frames.game),
                kit.inks.ink,
            ),
            (
                t(l, "GENERATED (SSW)", "GENERADOS (SSW)"),
                format!("{} fps", frames.ssw),
                if frames.ssw > 0 {
                    kit.inks.accent_ink
                } else {
                    kit.inks.dim
                },
            ),
            (
                t(l, "REPEATED", "REPETIDOS"),
                format!("{} fps", frames.repeated),
                if frames.repeated > 0 {
                    kit.inks.warn
                } else {
                    kit.inks.dim
                },
            ),
        ];
        for (i, (label, val, col)) in metrics.into_iter().enumerate() {
            let card = Rect::new(body.x + i as f32 * (card_w + gap), mid_y, card_w, card_h);
            kit.glass_card(card, 18.0);
            let inner = card.inset_xy(18.0, 14.0);
            kit.line(
                Rect::new(inner.x, inner.y, inner.w, 18.0),
                0.0,
                label,
                SMALL.bold(),
                kit.inks.dim,
            );
            kit.line(
                Rect::new(inner.x, inner.y + 28.0, inner.w, 34.0),
                0.0,
                &val,
                val_style,
                col,
            );
        }
    }

    if model.setup == Setup::Done {
        let card_h = 178.0;
        let card = Rect::new(body.x, body.bottom() - card_h - 14.0, body.w, card_h);
        kit.glass_card(card, 20.0);
        let inner = card.inset_xy(20.0, 14.0);
        kit.line(
            Rect::new(inner.x, inner.y, inner.w, 22.0),
            0.0,
            t(l, "CONNECTION DETAILS", "DETALLES DE CONEXIÓN"),
            SECTION.bold(),
            kit.inks.dim,
        );
        let table_area = Rect::new(inner.x, inner.y + 24.0, inner.w, inner.h - 24.0);
        fact_table(kit, model, table_area);
    }
}
