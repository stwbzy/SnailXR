//! The five pages, inside the lens of Rocío or beside the drop of Perla. They read the [`Model`],
//! draw with the [`Kit`] and answer with [`Action`]s; nothing here talks to the daemon.

use std::time::Instant;

use snail_hub_core::preflight::Status;
use snail_hub_core::scripts::{selection_for, Selection};
use snail_ui::{Appearance, Language, Rect};

use crate::glyphs::{Face as Font, Icon, Type};
use crate::kit::{id, Button, Kit, BODY, CODE, HEADING, SECTION, SMALL};
use crate::liquid::{Layout, Pose};
use crate::model::{is_warning, Copied, Design, Forget, Model, Page, Setup, Ssw};
use crate::perla_pages;
use crate::rocio::DIGITS_Y;
use crate::says::{self, t, Face, Main};
use crate::scene::Finish;
use crate::vision_pages;

/// What the user asked for this frame.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum Action {
    /// Start the server.
    Start,
    /// Stop the server.
    Stop,
    /// Unpair the headset with this hex id.
    Forget(String),
    /// Unpair all headsets (already confirmed).
    ForgetAll,
    /// The headsets page was opened: read them again.
    RefreshPaired,
    /// Install SnailXR for this user.
    Install,
    /// Make Steam's games use SnailXR again.
    Register,
    /// Do not ask for the missing permissions any more.
    SkipPermits,
    /// Run the PC checks again.
    Recheck,
    /// Start with the session (`true`) or no longer (`false`).
    Autostart(bool),
    /// Disable the older install's units that would start a second server.
    AutostartFix,
    /// Install the OBS source (`true`) or remove it (`false`).
    ObsPlugin(bool),
    /// Put the line for the window manager's configuration on the clipboard.
    CopyAutostart(String),
    /// Prepare the administrator steps.
    PrepareScript,
    /// Put the administrator command on the clipboard.
    CopyCommand,
    /// Put the report on the clipboard.
    CopyReport,
    /// Put the log on the clipboard.
    CopyLog,
    /// Change a server setting.
    Set(String, String),
    /// A setting of the window changed: save it.
    SaveSettings,
    /// Stop everything and leave.
    QuitAndStop,
}

/// Refresh rates offered, those of the Quest headsets.
const RATES: [u32; 4] = [72, 80, 90, 120];
/// Largest bitrate the server takes, in Mbps.
const MOST_MBPS: f32 = 250.0;
const CODECS: [(&str, &str); 4] = [
    ("auto", "Auto"),
    ("hevc", "HEVC"),
    ("avc", "H.264"),
    ("av1", "AV1"),
];

/// Keys of `foveated_encoding`, weakest first.
const FOVEATION: [&str; 4] = ["off", "subtle", "balanced", "aggressive"];

/// Draws the page on screen.
pub fn build(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    layout: &Layout,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let installed = model.setup == Setup::Done;
    let wanted = installed && (face.fix || model.page == Page::Pc);
    if wanted && !model.script_asked && model.report.is_some() {
        model.script_asked = true;
        actions.push(Action::PrepareScript);
    }
    match model.page {
        Page::State if layout.design == Design::Vision => {
            vision_pages::state_page(kit, model, face, layout, now, actions);
        }
        Page::State if layout.design == Design::Perla => {
            perla_pages::state(kit, model, face, layout, now, actions);
        }
        Page::State => state(kit, model, face, layout.body, now, actions),
        Page::Options => options(kit, model, layout, actions),
        Page::Headsets => headsets(kit, model, layout.narrow(), now, actions),
        Page::Log => log(kit, model, layout.body, now, actions),
        Page::Pc if model.reading_script => script(kit, model, layout.body, now, actions),
        Page::Pc => pc(kit, model, layout.body, now, actions),
    }
    notice(kit, model, layout, now);
}

fn set(model: &mut Model, name: &str, value: &str, actions: &mut Vec<Action>) {
    model.change(name, value);
    actions.push(Action::Set(name.to_owned(), value.to_owned()));
}

// ------------------------------------------------------------------ state

fn state(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    body: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    if matches!(face.pose, Pose::Code(_)) {
        let title = Type::new(Font::Title, 36.0, 44.0).bold();
        let mut y = body.y + 26.0;
        y += kit.title(Rect::new(body.x, y, body.w, 0.0), 0.5, &face.title, title);
        let under = Rect::new(body.x + 30.0, y + 10.0, body.w - 60.0, 0.0);
        kit.even(under, 0.5, &face.body, BODY, kit.inks.dim);
        let y = body.y + DIGITS_Y + 88.0;
        let w = button_size(kit, model, face.main, 54.0);
        let row = Rect::new(body.x + (body.w - w) * 0.5, y, w, 54.0);
        main_button(kit, model, face.main, row, y, 54.0, false, actions);
        fact_table(kit, model, body);
        return;
    }
    let small = face.fix;
    let (title, lead) = if small {
        (Type::new(Font::Title, 33.0, 39.0).bold(), BODY)
    } else {
        (
            Type::new(Font::Title, 46.0, 52.0).bold(),
            Type::new(Font::Text, 17.0, 25.0),
        )
    };
    let w = if small {
        body.w * 0.66
    } else {
        (body.w * 0.52).min(420.0)
    };
    // A headset may have any name: smaller letters before breaking a word.
    let mut title = title;
    while title.size > 24.0
        && face
            .title
            .split_whitespace()
            .any(|word| kit.width(word, title) > w)
    {
        title = Type::new(Font::Title, title.size - 4.0, title.line - 4.0).bold();
    }
    let mut y = body.y + if small { 4.0 } else { 14.0 };
    if let Some(step) = face.step {
        let at = Rect::new(body.x, y - 4.0, w, SMALL.line);
        let text = says::step(model.language, step);
        kit.line(at, 0.0, &text, SMALL.bold(), kit.inks.accent_ink);
        y += SMALL.line;
    }
    y += kit.title(Rect::new(body.x, y, w, 0.0), 0.0, &face.title, title);
    y += 12.0;
    y += kit.words(
        Rect::new(body.x, y, w, 0.0),
        0.0,
        &face.body,
        lead,
        kit.inks.dim,
    );
    if face.fix {
        y = command(kit, model, Rect::new(body.x, y + 14.0, body.w, 0.0), true);
        y += 16.0;
        let x = fix_buttons(kit, model, body.x, y, 54.0, now, actions);
        let rest = Rect::new(x, body.y, body.right() - x, body.h);
        main_button(kit, model, face.main, rest, y, 54.0, false, actions);
    } else {
        main_button(kit, model, face.main, body, y + 24.0, 54.0, false, actions);
        fact_table(kit, model, body);
    }
}

/// Label, looks and effect of the main button, if there is one.
fn main_parts(model: &Model, main: Main) -> Option<(&'static str, Button, Option<Action>)> {
    let l = model.language;
    match main {
        Main::Start => Some((t(l, "Start", "Iniciar"), Button::Go, Some(Action::Start))),
        Main::Stop => Some((t(l, "Stop", "Detener"), Button::Quiet, Some(Action::Stop))),
        Main::Install | Main::Retry => {
            let label = if main == Main::Install {
                t(l, "Install", "Instalar")
            } else {
                t(l, "Try again", "Volver a intentarlo")
            };
            Some((label, Button::Go, Some(Action::Install)))
        }
        Main::Continue => Some((
            t(l, "Continue", "Continuar"),
            Button::Quiet,
            Some(Action::SkipPermits),
        )),
        Main::Wait => Some((t(l, "One moment", "Un momento"), Button::Quiet, None)),
        Main::None => None,
    }
}

/// Width of the main button when it is `h` high, or 0.
fn button_size(kit: &mut Kit<'_>, model: &Model, main: Main, h: f32) -> f32 {
    main_parts(model, main).map_or(0.0, |(label, ..)| {
        let least = if h > 48.0 { 150.0 } else { 0.0 };
        kit.button_width(label, h).max(least)
    })
}

/// Start or Stop, at the left of `within` or at its right. Returns its width.
#[allow(clippy::too_many_arguments)]
pub fn main_button(
    kit: &mut Kit<'_>,
    model: &Model,
    main: Main,
    within: Rect,
    y: f32,
    h: f32,
    right: bool,
    actions: &mut Vec<Action>,
) -> f32 {
    let w = button_size(kit, model, main, h);
    let Some((label, kind, action)) = main_parts(model, main) else {
        return 0.0;
    };
    let x = if right { within.right() - w } else { within.x };
    let rect = Rect::new(x, y, w, h);
    if kit.button("main", rect, label, kind, action.is_some()) {
        actions.extend(action);
    }
    w
}

/// What is going on, in short. `None` is what nobody knows or does not apply.
pub struct Facts {
    /// Codec and bitrate of the video being sent.
    pub video: Option<String>,
    /// Refresh rate.
    pub hz: Option<String>,
    /// SSW mode.
    pub ssw: Option<String>,
    /// Name this PC announces.
    pub pc: Option<String>,
    /// Its address.
    pub address: Option<String>,
}

/// Collects them.
pub fn facts(model: &Model) -> Facts {
    let l = model.language;
    let status = model.daemon();
    let running = model.server_active();
    let video = status.and_then(|s| s.video.as_ref()).filter(|_| running);
    let desktop = status
        .and_then(|s| s.desktop.as_ref())
        .is_some_and(|d| d.active);
    let sent =
        status.is_some_and(|s| s.headset.is_some()) && video.is_some_and(|v| v.game || desktop);
    let ready = status.and_then(|s| s.ready.as_ref());
    Facts {
        video: video
            .filter(|_| sent)
            .map(|v| format!("{}, {:.0} Mbps", codec_name(&v.codec), v.bitrate_mbps)),
        hz: video
            .map(|v| v.hz.to_string())
            .or_else(|| model.setting("refresh_hz").map(str::to_owned))
            .map(|hz| format!("{hz} Hz")),
        ssw: match (model.ssw(), model.setting("ssw_mode")) {
            (Some(mode), _) => Some(says::ssw(l, mode).to_owned()),
            (None, Some("adaptive")) => Some(t(l, "Adaptive", "Adaptativo").to_owned()),
            _ => None,
        },
        pc: ready.and_then(|r| r.name.clone()),
        address: ready
            .and_then(|r| r.ip.clone())
            .or_else(|| model.report.as_ref()?.lan.as_ref()?.address.clone()),
    }
}

/// Two columns of facts at the foot of the page.
pub fn fact_table(kit: &mut Kit<'_>, model: &Model, body: Rect) {
    if model.setup != Setup::Done {
        return;
    }
    let l = model.language;
    let status = model.daemon();
    let running = model.server_active();
    let dash = || t(l, "Unknown", "Sin datos").to_owned();
    let known = facts(model);
    let monitor = match status.and_then(|s| s.desktop.as_ref()) {
        _ if status.is_some_and(|s| s.state == "degraded") => if model.capture_denied() {
            t(l, "No permission", "Sin permiso")
        } else {
            t(l, "Not available", "No disponible")
        }
        .to_owned(),
        Some(desktop) => desktop
            .output
            .clone()
            .or_else(|| desktop.outputs.first().cloned())
            .unwrap_or_else(|| t(l, "None", "Ninguno").to_owned()),
        None if running => dash(),
        None => t(l, "Stopped", "Parado").to_owned(),
    };
    let left = [
        (
            t(l, "Video", "Vídeo"),
            known
                .video
                .unwrap_or_else(|| t(l, "Not sending", "No se envía").to_owned()),
        ),
        (
            t(l, "Refresh rate", "Frecuencia"),
            known.hz.unwrap_or_else(dash),
        ),
        ("SSW", known.ssw.unwrap_or_else(dash)),
    ];
    let right = [
        (
            t(l, "This PC", "Este PC"),
            known.pc.unwrap_or_else(|| {
                if running {
                    dash()
                } else {
                    t(l, "Not visible", "No visible").to_owned()
                }
            }),
        ),
        (
            t(l, "Address", "Dirección"),
            known.address.unwrap_or_else(dash),
        ),
        (t(l, "Monitor in VR", "Monitor en VR"), monitor),
    ];
    const ROW: f32 = 42.0;
    let gap = 34.0;
    let w = (body.w - gap) * 0.5;
    for (column, list) in [left, right].iter().enumerate() {
        let x = body.x + (w + gap) * column as f32;
        for (i, (name, value)) in list.iter().enumerate() {
            let y = body.bottom() - ROW * (list.len() - i) as f32;
            kit.rule(x, y, w);
            let mut row = Rect::new(x, y + 1.0, w, ROW - 1.0);
            let used = kit.line(row, 0.0, name, BODY, kit.inks.dim);
            row.take_left(used + 14.0);
            kit.line(row, 1.0, value, BODY.bold().tabular(), kit.inks.ink);
        }
    }
}

fn codec_name(codec: &str) -> &str {
    let lower = codec.to_ascii_lowercase();
    if lower.contains("hevc") || lower.contains("265") {
        "HEVC"
    } else if lower.contains("avc") || lower.contains("264") {
        "H.264"
    } else if lower.contains("av1") || lower.contains("av01") {
        "AV1"
    } else {
        codec
    }
}

// ------------------------------------------------------------------ the administrator steps

/// The line to paste in a terminal, or why there is none. Returns its bottom; without `draw`, it
/// is only measured.
pub fn command(kit: &mut Kit<'_>, model: &Model, at: Rect, draw: bool) -> f32 {
    let l = model.language;
    let (text, style) = match &model.script {
        Some(Ok(script)) => (script.one_liner.clone(), CODE),
        Some(Err(error)) => (says::reason(l, error), SMALL),
        None => (
            t(l, "Preparing the command…", "Preparando la orden…").to_owned(),
            SMALL,
        ),
    };
    let h = kit.height(&text, style, at.w - 36.0) + 24.0;
    let card = Rect::new(at.x, at.y, at.w, h);
    if !draw {
        return card.bottom();
    }
    kit.card(card, 18.0);
    let inside = Rect::new(at.x + 18.0, at.y + 12.0, at.w - 36.0, h);
    kit.words(inside, 0.0, &text, style, kit.inks.ink);
    card.bottom()
}

/// "Copy the command" and "Read the script". Returns the end of the row.
pub fn fix_buttons(
    kit: &mut Kit<'_>,
    model: &mut Model,
    x: f32,
    y: f32,
    h: f32,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    if !matches!(model.script, Some(Ok(_))) {
        return x;
    }
    let mut x = x;
    let label = if model.just_copied(Copied::Command, now) {
        t(l, "Copied", "Copiada")
    } else {
        t(l, "Copy the command", "Copiar la orden")
    };
    let w = kit
        .button_width(t(l, "Copy the command", "Copiar la orden"), h)
        .max(150.0);
    if kit.button(
        "copy-command",
        Rect::new(x, y, w, h),
        label,
        Button::Go,
        true,
    ) {
        actions.push(Action::CopyCommand);
    }
    x += w + 12.0;
    if !model.reading_script {
        let label = t(l, "Read it", "Leerla");
        let w = kit.button_width(label, h);
        if kit.button(
            "read-script",
            Rect::new(x, y, w, h),
            label,
            Button::Quiet,
            true,
        ) {
            model.page = Page::Pc;
            model.reading_script = true;
        }
        x += w + 12.0;
    }
    x
}

fn script(
    kit: &mut Kit<'_>,
    model: &mut Model,
    body: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let mut area = body;
    let mut bar = area.take_top(44.0);
    let label = t(l, "Back", "Volver");
    let w = kit.button_width(label, 42.0);
    if kit.button("back", bar.take_right(w), label, Button::Quiet, true) {
        model.reading_script = false;
    }
    kit.line(
        bar,
        0.0,
        t(l, "What the command does", "Lo que hace la orden"),
        HEADING,
        kit.inks.ink,
    );
    let Some(Ok(prepared)) = model.script.clone() else {
        return;
    };
    area.take_top(6.0);
    let text = t(
        l,
        "This app never asks for your password nor runs anything as administrator. The command runs this script, and only if nobody has changed it since you read it here.",
        "Esta app nunca te pide la contraseña ni ejecuta nada como administrador. La orden lanza este guion, y solo si nadie lo ha cambiado desde que lo lees aquí.",
    );
    let h = kit.words(area, 0.0, text, BODY, kit.inks.dim);
    area.take_top(h + 12.0);
    let buttons = area.take_bottom(54.0);
    area.take_bottom(14.0);
    let lines = kit.height(&prepared.one_liner, CODE, area.w - 36.0) + 24.0;
    let card = area.take_bottom(lines);
    area.take_bottom(12.0);
    kit.card(area, 18.0);
    kit.scroller("script", area.inset_xy(0.0, 10.0), false, |kit, inside| {
        let column = Rect::new(inside.x + 18.0, inside.y, inside.w - 22.0, 0.0);
        inside.y + kit.words(column, 0.0, &prepared.script.text, CODE, kit.inks.ink)
    });
    command(kit, model, card, true);
    fix_buttons(kit, model, buttons.x, buttons.y, 54.0, now, actions);
}

// ------------------------------------------------------------------ options

/// On the pages that need a server to ask.
fn not_yet(l: Language) -> String {
    t(
        l,
        "Install SnailXR first, in Status.",
        "Instala antes SnailXR, en Estado.",
    )
    .to_owned()
}

/// A row of the options: its name and a note on the left, the place for its control on the right.
fn row(kit: &mut Kit<'_>, page: Rect, y: f32, h: f32, name: &str, note: &str) {
    kit.rule(page.x, y, page.w);
    let y = y + (h - ROW) * 0.5;
    let column = Rect::new(page.x, y + 11.0, 176.0, 24.0);
    kit.line(column, 0.0, name, BODY.bold(), kit.inks.ink);
    let under = Rect::new(page.x, y + 34.0, 176.0, 20.0);
    kit.line(under, 0.0, note, SMALL.tabular(), kit.inks.dim);
}

/// Height of a row of the options inside the lens; over the water there is more room.
const ROW: f32 = 66.0;
const WIDE_ROW: f32 = 74.0;

fn options(kit: &mut Kit<'_>, model: &mut Model, layout: &Layout, actions: &mut Vec<Action>) {
    let l = model.language;
    let mut page = layout.narrow();
    let vision = layout.design == Design::Vision;
    let perla = layout.design == Design::Perla;
    // With the row of the foveated video the four rows sit closer.
    let foveated = matches!(&model.settings, Some(Ok(s))
        if s.list.iter().any(|setting| setting.name == "foveated_encoding"));
    let h = match (perla, foveated) {
        (true, false) => WIDE_ROW,
        (false, false) => ROW,
        (true, true) => WIDE_ROW - 14.0,
        (false, true) => ROW - 12.0,
    };
    if perla {
        // Shorter than the place it has: in the middle, beside the drop.
        page.y = (layout.frame.h * 0.53 - 252.0).max(page.y);
    }
    if vision {
        let ssw_h = if matches!(model.settings, Some(Ok(_))) {
            138.0
        } else {
            154.0
        };
        kit.glass_card(
            Rect::new(page.x - 16.0, page.y - 10.0, page.w + 32.0, ssw_h),
            18.0,
        );
    }
    let mut head = Rect::new(page.x, page.y, page.w, 32.0);
    let title = t(
        l,
        "SSW, when a frame is missing",
        "SSW, cuando falta un frame",
    );
    let used = kit.line(head, 0.0, title, HEADING, kit.inks.ink);
    let closing = t(l, "Keep running when closed", "Mantener activo al cerrar");
    let Some(Ok(settings)) = model.settings.clone() else {
        let text = match &model.settings {
            Some(Err(error)) => says::reason(l, error),
            _ if model.setup != Setup::Done => not_yet(l),
            _ => t(l, "Reading the settings…", "Leyendo los ajustes…").to_owned(),
        };
        let (down, align) = if perla || vision {
            (48.0, 0.0)
        } else {
            (196.0, 0.5)
        };
        let at = Rect::new(page.x, page.y + down, page.w, 0.0);
        let h = kit.words(at, align, &text, BODY, kit.inks.dim);
        let y = at.y + h.max(48.0) + 34.0;
        kit.rule(page.x, y, page.w);
        let row = Rect::new(page.x, y + 8.0, (page.w - 34.0) * 0.5, 42.0);
        if kit.switch("background", row, closing, model.background_on_close) {
            model.background_on_close = !model.background_on_close;
            actions.push(Action::SaveSettings);
        }
        return;
    };
    if !settings.live {
        head.take_left(used + 16.0);
        let note = t(l, "Applied on start", "Se aplica al iniciar");
        kit.line(head, 1.0, note, SMALL, kit.inks.dim);
    }
    let hz = model.hz();

    let mut y = if vision {
        ssw_select(kit, model, page, hz, actions) - 24.0
    } else if perla {
        ssw_select(kit, model, page, hz, actions)
    } else {
        ssw_drops(kit, model, page, hz, actions)
    };
    if vision {
        let card_top = y;
        let switch_h = if foveated { 132.0 } else { 148.0 };
        let total_h = (if foveated { 4.0 } else { 3.0 }) * h + switch_h + 20.0;
        kit.glass_card(
            Rect::new(page.x - 16.0, card_top - 10.0, page.w + 32.0, total_h),
            18.0,
        );
    }

    // The stream.
    let cut = t(l, "Restarts the video", "Reinicia el vídeo");
    let note = if settings.live {
        cut
    } else {
        t(l, "Hertz of the headset", "Hercios del visor")
    };
    row(kit, page, y, h, t(l, "Refresh rate", "Frecuencia"), note);
    let place = Rect::new(page.x + 180.0, y, page.w - 180.0, h);
    let lower = (h - ROW) * 0.5;
    let mut rates = RATES.to_vec();
    if !rates.contains(&hz) {
        rates.push(hz);
        rates.sort_unstable();
    }
    let names: Vec<String> = rates.iter().map(u32::to_string).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let index = rates.iter().position(|&r| r == hz);
    let place = Rect::new(place.x, y + 6.0 + lower, place.w, 56.0);
    if let Some(i) = kit.stops("hz", place, &names, index) {
        set(model, "refresh_hz", names[i], actions);
    }
    y += h;

    let mbps: f32 = model
        .setting("bitrate_mbps")
        .and_then(|v| v.parse().ok())
        .unwrap_or(50.0);
    let place = Rect::new(page.x + 180.0, y + 6.0 + lower, page.w - 180.0, 56.0);
    let marks = [1.0, 50.0, 100.0, 150.0, 200.0, 250.0];
    let (shown, keep) = kit.ruler("bitrate", place, mbps, (1.0, MOST_MBPS), &marks);
    let name = t(l, "Highest bitrate", "Bitrate máximo");
    row(
        kit,
        page,
        y,
        h,
        name,
        &format!("{} Mbps", round_mbps(shown)),
    );
    if let Some(value) = keep {
        set(model, "bitrate_mbps", &round_mbps(value), actions);
    }
    y += h;

    let note = if settings.live {
        cut
    } else {
        t(l, "Video format", "Formato del vídeo")
    };
    row(kit, page, y, h, t(l, "Codec", "Códec"), note);
    let names = CODECS.map(|(_, name)| name);
    let codec = model.setting("codec").unwrap_or("auto");
    let index = CODECS.iter().position(|(key, _)| *key == codec);
    let place = Rect::new(page.x + 180.0, y + 10.0 + lower, page.w - 180.0, 46.0);
    if let Some(i) = kit.select("codec", place, &names, index) {
        set(model, "codec", CODECS[i].0, actions);
    }
    y += h;

    if let Some(preset) = model.setting("foveated_encoding").map(str::to_owned) {
        let name = t(l, "Foveated video", "Vídeo foveado");
        let note = if settings.live {
            cut
        } else {
            t(l, "Smaller edges", "Bordes más pequeños")
        };
        row(kit, page, y, h, name, note);
        let names = [
            t(l, "Off", "No"),
            t(l, "Light", "Suave"),
            t(l, "Medium", "Media"),
            t(l, "Strong", "Fuerte"),
        ];
        let index = FOVEATION.iter().position(|key| *key == preset);
        let place = Rect::new(page.x + 180.0, y + 10.0 + lower, page.w - 180.0, 46.0);
        if let Some(i) = kit.select("foveated_encoding", place, &names, index) {
            set(model, "foveated_encoding", FOVEATION[i], actions);
        }
        y += h;
    }

    // Switches, in two columns.
    kit.rule(page.x, y, page.w);
    let w = (page.w - 34.0) * 0.5;
    let pitch = if foveated { 36.0 } else { 42.0 };
    let cell = |column: usize, line: usize| {
        Rect::new(
            page.x + (w + 34.0) * column as f32,
            y + 8.0 + pitch * line as f32,
            w,
            pitch,
        )
    };
    let flips = [
        (
            "abr",
            cell(0, 0),
            t(l, "Adaptive bitrate", "Bitrate adaptable"),
        ),
        (
            "audio",
            cell(1, 0),
            t(l, "Sound in the headset", "Sonido en el visor"),
        ),
        (
            "mic",
            cell(1, 1),
            t(l, "Microphone in the PC", "Micrófono en el PC"),
        ),
    ];
    for (name, at, label) in flips {
        let on = model.setting(name) == Some("on");
        if kit.switch(name, at, label, on) {
            set(model, name, if on { "off" } else { "on" }, actions);
        }
    }
    if kit.switch("background", cell(0, 1), closing, model.background_on_close) {
        model.background_on_close = !model.background_on_close;
        actions.push(Action::SaveSettings);
    }
    let hands_on = model.setting("hand_tracking") != Some("off");
    if kit.switch(
        "hand_tracking",
        cell(0, 2),
        t(l, "Hand tracking", "Seguimiento de manos"),
        hands_on,
    ) {
        set(
            model,
            "hand_tracking",
            if hands_on { "off" } else { "on" },
            actions,
        );
    }
}

/// The three modes under the drops that `Rocio` pours: their names and the touch. Returns where
/// the rest goes.
fn ssw_drops(
    kit: &mut Kit<'_>,
    model: &mut Model,
    page: Rect,
    hz: u32,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let video = model.daemon().and_then(|s| s.video.as_ref());
    let live = video.filter(|v| v.game && v.hz == hz).map(|v| v.frames());
    let chosen = model.ssw();
    let index = chosen.and_then(|c| Ssw::ALL.iter().position(|&m| m == c));
    let block = Rect::new(page.x, page.y + 38.0, page.w, 172.0);
    let (response, over, asked) = kit.columns("ssw", block, Ssw::ALL.len(), index);
    let column = page.w / 3.0;
    if let Some(index) = index {
        let at = kit.follow(id("ssw-pill"), index as f32, 2.1, 0.62);
        let pill = Rect::new(
            page.x + column * (at + 0.5) - 62.0,
            page.y + 149.0,
            124.0,
            32.0,
        );
        kit.plate(pill, 16.0, Finish::Liquid, 1.0);
        kit.ring(pill, 16.0, response);
    } else {
        kit.ring(block, 18.0, response);
    }
    for (i, mode) in Ssw::ALL.into_iter().enumerate() {
        let cell = Rect::new(page.x + column * i as f32, page.y + 149.0, column, 32.0);
        let ink = if chosen == Some(mode) {
            kit.inks.liquid_ink
        } else if over == Some(i) {
            kit.inks.ink
        } else {
            kit.inks.dim
        };
        let name = Type::new(Font::Text, 17.0, 23.0).bold();
        kit.line(cell, 0.5, says::ssw(l, mode), name, ink);
        let split = says::split(l, mode, hz, live);
        let cell = Rect::new(cell.x, page.y + 184.0, column, 20.0);
        kit.line(cell, 0.5, &split, SMALL.tabular(), kit.inks.dim);
    }
    if let Some(asked) = asked {
        set(model, "ssw_mode", Ssw::ALL[asked].key(), actions);
    }
    let why = says::why(l, model.setting("ssw_mode"), hz);
    let h = kit.height(&why, BODY, page.w - 20.0);
    let at = Rect::new(page.x + 10.0, page.y + 240.0 - h * 0.5, page.w - 20.0, 0.0);
    kit.even(at, 0.5, &why, BODY, kit.inks.dim);
    page.y + 274.0
}

/// The three modes in a row: beside them the big drop already shows what they do. Returns where
/// the rest goes.
fn ssw_select(
    kit: &mut Kit<'_>,
    model: &mut Model,
    page: Rect,
    hz: u32,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let index = model
        .ssw()
        .and_then(|c| Ssw::ALL.iter().position(|&m| m == c));
    let names = Ssw::ALL.map(|mode| says::ssw(l, mode));
    let place = Rect::new(page.x, page.y + 46.0, page.w, 46.0);
    if let Some(i) = kit.select("ssw", place, &names, index) {
        set(model, "ssw_mode", Ssw::ALL[i].key(), actions);
    }
    let why = says::why(l, model.setting("ssw_mode"), hz);
    let at = Rect::new(page.x, page.y + 104.0, page.w, 0.0);
    kit.words(at, 0.0, &why, BODY, kit.inks.dim);
    page.y + 166.0
}

/// `65`, or `37.5` when the file says so.
fn round_mbps(value: f32) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

// ------------------------------------------------------------------ headsets

fn headsets(
    kit: &mut Kit<'_>,
    model: &mut Model,
    body: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let mut area = body;
    let mut bar = area.take_top(44.0);
    let list = model.paired.clone();
    if list
        .as_ref()
        .is_some_and(|p| p.as_ref().is_ok_and(|p| p.len() > 1))
    {
        let sure = model.armed(&Forget::All, now);
        let label = if sure {
            t(l, "Yes, forget all", "Sí, olvidar todos")
        } else {
            t(l, "Forget all", "Olvidar todos")
        };
        let w = kit.button_width(label, 42.0);
        let kind = if sure { Button::Sure } else { Button::Quiet };
        if kit.button("forget-all", bar.take_right(w), label, kind, true) {
            ask(model, Forget::All, sure, Action::ForgetAll, now, actions);
        }
    }
    let title = t(l, "Paired headsets", "Visores emparejados");
    kit.line(bar, 0.0, title, HEADING, kit.inks.ink);
    area.take_top(8.0);
    let foot = area.take_bottom(112.0);
    let text = match &list {
        None if model.setup != Setup::Done => not_yet(l),
        None => t(l, "Reading…", "Leyendo…").to_owned(),
        Some(Err(error)) => says::reason(l, error),
        Some(Ok(list)) if list.is_empty() => t(
            l,
            "No headset is paired yet.",
            "Aún no hay ningún visor emparejado.",
        )
        .to_owned(),
        Some(Ok(_)) => String::new(),
    };
    if text.is_empty() {
        let list = list.and_then(Result::ok).unwrap_or_default();
        let here = model.daemon().and_then(|s| s.headset.clone());
        kit.scroller("headsets", area, false, |kit, inside| {
            let mut y = inside.y;
            for headset in &list {
                kit.rule(inside.x, y + 1.0, inside.w);
                let mut row = Rect::new(inside.x, y + 2.0, inside.w, 68.0);
                let what = Forget::One(headset.id.clone());
                let sure = model.armed(&what, now);
                let label = if sure {
                    t(l, "Yes, forget", "Sí, olvidar")
                } else {
                    t(l, "Forget", "Olvidar")
                };
                let w = kit.button_width(label, 42.0);
                let place = row.take_right(w);
                let place = Rect::new(place.x, row.y + 13.0, w, 42.0);
                let kind = if sure { Button::Sure } else { Button::Quiet };
                if kit.button(&format!("forget-{}", headset.id), place, label, kind, true) {
                    let action = Action::Forget(headset.id.clone());
                    ask(model, what, sure, action, now, actions);
                }
                row.take_right(16.0);
                let name = if headset.name.is_empty() {
                    t(l, "Headset without a name", "Visor sin nombre")
                } else {
                    &headset.name
                };
                let line = Rect::new(row.x, row.y + 10.0, row.w, 24.0);
                kit.line(line, 0.0, name, BODY.bold(), kit.inks.ink);
                let connected = here.as_deref() == Some(headset.name.as_str());
                let note = if connected {
                    t(l, "Connected now", "Conectado ahora")
                } else {
                    t(l, "Connects without a code", "Se conecta sin código")
                };
                let ink = if connected {
                    kit.inks.accent_ink
                } else {
                    kit.inks.dim
                };
                let line = Rect::new(row.x, row.y + 34.0, row.w, 20.0);
                kit.line(line, 0.0, note, SMALL, ink);
                y += 70.0;
            }
            y
        });
    } else {
        kit.rule(area.x, area.y + 1.0, area.w);
        let at = Rect::new(area.x, area.y + 24.0, area.w, 0.0);
        kit.words(at, 0.0, &text, BODY, kit.inks.dim);
    }
    kit.rule(foot.x, foot.y, foot.w);
    let head = Rect::new(foot.x, foot.y + 14.0, foot.w, 24.0);
    kit.line(
        head,
        0.0,
        t(l, "Add another", "Añadir otro"),
        SECTION,
        kit.inks.ink,
    );
    let pc = model
        .daemon()
        .and_then(|s| s.ready.as_ref())
        .and_then(|r| r.name.clone())
        .unwrap_or_else(|| t(l, "this PC", "este PC").to_owned());
    let text = match l {
        Language::English => format!("Put it on, open SnailXR and choose {pc}. A four-digit code will appear here to type there."),
        Language::Spanish => format!("Póntelo, abre SnailXR y elige {pc}. Aquí aparecerá un código de cuatro cifras para escribirlo allí."),
    };
    let at = Rect::new(foot.x, foot.y + 44.0, foot.w, 0.0);
    kit.words(at, 0.0, &text, BODY, kit.inks.dim);
}

/// The first click asks, the second does it.
fn ask(
    model: &mut Model,
    what: Forget,
    sure: bool,
    action: Action,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    if sure {
        model.forget = None;
        actions.push(action);
    } else {
        model.forget = Some((what, now));
    }
}

// ------------------------------------------------------------------ log

fn log(kit: &mut Kit<'_>, model: &mut Model, body: Rect, now: Instant, actions: &mut Vec<Action>) {
    let l = model.language;
    let mut area = body;
    let mut bar = area.take_top(46.0);
    let label = if model.just_copied(Copied::Log, now) {
        t(l, "Copied", "Copiado")
    } else {
        t(l, "Copy", "Copiar")
    };
    let w = kit.button_width(t(l, "Copied", "Copiado"), 42.0);
    let place = bar.take_right(w);
    let place = Rect::new(place.x, place.y + 2.0, w, 42.0);
    if kit.button("copy-log", place, label, Button::Quiet, true) {
        actions.push(Action::CopyLog);
    }
    bar.take_right(14.0);
    let names = [t(l, "All", "Todo"), t(l, "Warnings", "Avisos")];
    let index = usize::from(model.only_warnings);
    if let Some(i) = kit.select("log-filter", bar.take_right(210.0), &names, Some(index)) {
        model.only_warnings = i == 1;
        kit.rewind("log");
    }
    kit.line(bar, 0.0, t(l, "Log", "Registro"), HEADING, kit.inks.ink);
    area.take_top(12.0);
    kit.rule(area.x, area.y, area.w);
    area.take_top(1.0);
    let only = model.only_warnings;
    let lines: Vec<_> = model
        .log
        .iter()
        .filter(|line| !only || is_warning(line))
        .collect();
    if lines.is_empty() {
        let text = if only {
            t(l, "No warnings.", "Ningún aviso.")
        } else {
            t(l, "Nothing yet.", "Aún no hay nada.")
        };
        let at = Rect::new(area.x, area.y + 24.0, area.w, 0.0);
        kit.words(at, 0.0, text, BODY, kit.inks.dim);
        return;
    }
    kit.scroller("log", area, true, |kit, inside| {
        let mut y = inside.y;
        let text_x = 152.0;
        for line in &lines {
            let w = inside.w - text_x;
            let h = kit.height(&line.text, CODE, w) + 12.0;
            if y + h >= area.y && y <= area.bottom() {
                let at = |x: f32, w: f32| Rect::new(inside.x + x, y + 6.0, w, CODE.line);
                kit.line(at(0.0, 70.0), 0.0, &line.time, CODE, kit.inks.dim);
                let who = says::source(l, &line.source);
                kit.line(at(76.0, 72.0), 0.0, who, CODE, kit.inks.dim);
                let ink = if is_warning(line) {
                    kit.inks.warn
                } else {
                    kit.inks.ink
                };
                kit.words(at(text_x, w), 0.0, &line.text, CODE, ink);
                let color = kit.inks.ink.with_alpha(24);
                let hair = Rect::new(inside.x, y + h - 1.0, inside.w, 1.0);
                kit.plate(hair, 0.0, Finish::Flat(color), 1.0);
            }
            y += h;
        }
        y
    });
}

// ------------------------------------------------------------------ this PC

/// A card that says what is wrong and has the button that fixes it, at `(x, *y)` with width `w`.
/// It grows with its text and advances `*y`.
#[allow(clippy::too_many_arguments)]
fn offer(
    kit: &mut Kit<'_>,
    x: f32,
    w: f32,
    y: &mut f32,
    name: &str,
    text: &str,
    label: &str,
    width_label: &str,
    enabled: bool,
) -> bool {
    let bw = kit.button_width(width_label, 42.0).max(130.0);
    let h = kit.height(text, BODY, w - 36.0 - bw - 16.0);
    let card_h = (h + 28.0).max(66.0);
    let card = Rect::new(x, *y, w, card_h);
    *y += card_h + 10.0;
    kit.card(card, 20.0);
    let mut inner = card.inset_xy(18.0, 12.0);
    let button = inner.take_right(bw);
    let button = Rect::new(button.x, inner.y + (inner.h - 42.0) * 0.5, button.w, 42.0);
    let clicked = kit.button(name, button, label, Button::Go, enabled);
    inner.take_right(16.0);
    let at = Rect::new(inner.x, inner.y + (inner.h - h) * 0.5, inner.w, 0.0);
    kit.words(at, 0.0, text, BODY, kit.inks.ink);
    clicked
}

/// "Start with the PC": the switch, how it is done here, and what stands in the way.
fn autostart(
    kit: &mut Kit<'_>,
    model: &mut Model,
    x: f32,
    w: f32,
    y: &mut f32,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    use snail_hub_core::autostart::Method;
    let l = model.language;
    let Some(status) = model.autostart.clone() else {
        return;
    };
    let name = t(l, "Start with the PC", "Iniciar con el PC");
    let row = Rect::new(x, *y, w, 42.0);
    *y += 42.0;
    if status.method == Method::Manual {
        // Nothing the app can set up: the line to add, with its place.
        kit.line(row, 0.0, name, BODY, kit.inks.ink);
        *y += 6.0;
        let mut text = t(
            l,
            "This desktop starts nothing by itself. Add to your configuration:",
            "Este escritorio no inicia nada por sí solo. Añade a tu configuración:",
        )
        .to_owned();
        for line in &status.manual {
            let place = line.file.as_deref().unwrap_or_else(|| {
                t(
                    l,
                    "your session's startup script",
                    "el script de inicio de tu sesión",
                )
            });
            text += &format!("\n{place}\n{}", line.line);
        }
        let width_label = t(l, "Copy the line", "Copiar la línea");
        let label = if model.just_copied(Copied::Autostart, now) {
            t(l, "Copied", "Copiada")
        } else {
            width_label
        };
        if offer(
            kit,
            x,
            w,
            y,
            "copy-autostart",
            &text,
            label,
            width_label,
            true,
        ) {
            if let Some(first) = status.manual.first() {
                actions.push(Action::CopyAutostart(first.line.clone()));
            }
        }
        return;
    }
    let note = if !status.installed {
        t(
            l,
            "Finish the setup first.",
            "Termina primero la instalación.",
        )
    } else if status.foreign {
        t(
            l,
            "A file of another program is in the way.",
            "Un archivo de otro programa estorba.",
        )
    } else {
        match status.method {
            Method::Systemd => t(
                l,
                "Starts when you log in, as a user service.",
                "Se inicia al entrar, como servicio de usuario.",
            ),
            Method::Xdg => t(
                l,
                "Starts when you log in, with your desktop.",
                "Se inicia al entrar, con tu escritorio.",
            ),
            Method::Manual => "",
        }
    };
    if status.installed && !status.foreign {
        if kit.switch("autostart", row, name, status.enabled) {
            if let Some(shown) = model.autostart.as_mut() {
                shown.enabled = !status.enabled;
            }
            actions.push(Action::Autostart(!status.enabled));
        }
    } else {
        kit.line(row, 0.0, name, BODY, kit.inks.dim);
    }
    let under = Rect::new(x, *y - 2.0, w - 70.0, 0.0);
    let h = kit.words(under, 0.0, note, SMALL, kit.inks.dim);
    *y += h + 12.0;
    if !status.conflicts.is_empty() {
        let text = t(
            l,
            "The older install also starts a server at login: two would fight for the same port.",
            "La instalación anterior también inicia un servidor al entrar: dos pelearían por el mismo puerto.",
        );
        let label = t(l, "Turn it off", "Desactivarla");
        if offer(kit, x, w, y, "autostart-fix", text, label, label, true) {
            actions.push(Action::AutostartFix);
        }
    }
}

/// The OBS source: what OBS this PC has, and the button that installs the plugin in it.
fn obs_plugin(
    kit: &mut Kit<'_>,
    model: &Model,
    x: f32,
    w: f32,
    y: &mut f32,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let Some(status) = model.obs.as_ref() else {
        return;
    };
    let busy = model.obs_busy;
    let name = t(l, "OBS plugin", "Plugin de OBS");
    let note = |kit: &mut Kit<'_>, y: &mut f32, text: &str| {
        let row = Rect::new(x, *y, w, 42.0);
        kit.line(row, 0.0, name, BODY, kit.inks.dim);
        let under = Rect::new(x, *y + 40.0, w - 70.0, 0.0);
        let h = kit.words(under, 0.0, text, SMALL, kit.inks.dim);
        *y += 40.0 + h + 12.0;
    };
    if !status.obs_found() {
        let text = t(
            l,
            "OBS Studio is not installed. Install it to stream the headset's view.",
            "OBS Studio no está instalado. Instálalo para transmitir la vista del visor.",
        );
        note(kit, y, text);
        return;
    }
    if status.source.is_none() {
        let text = t(
            l,
            "This build of SnailXR does not carry the OBS plugin.",
            "Esta versión de SnailXR no trae el plugin de OBS.",
        );
        note(kit, y, text);
        return;
    }
    if !status.installed() || status.stale() {
        let text = if status.installed() {
            t(
                l,
                "The OBS plugin is older than this SnailXR, or missing in one of your OBS.",
                "El plugin de OBS es más antiguo que este SnailXR, o falta en uno de tus OBS.",
            )
        } else {
            t(
                l,
                "Shows the headset's steady view in OBS as the source «SnailXR (VR view)», and VRChat's Spout camera as «VRChat camera (SnailXR)», with no launch options.",
                "Muestra en OBS la vista estable del visor como la fuente «SnailXR (vista VR)» y la cámara Spout de VRChat como «Cámara de VRChat (SnailXR)», sin parámetros de lanzamiento.",
            )
        };
        let (label, width_label) = if status.installed() {
            (t(l, "Update", "Actualizar"), t(l, "Update", "Actualizar"))
        } else {
            let wide = t(l, "Install OBS plugin", "Instalar plugin de OBS");
            (wide, wide)
        };
        let label = if busy {
            t(l, "Installing…", "Instalando…")
        } else {
            label
        };
        if offer(kit, x, w, y, "obs-install", text, label, width_label, !busy) {
            actions.push(Action::ObsPlugin(true));
        }
        return;
    }
    let mut row = Rect::new(x, *y, w, 42.0);
    let label = t(l, "Remove", "Quitar");
    let bw = kit.button_width(label, 42.0);
    if kit.button(
        "obs-remove",
        row.take_right(bw),
        label,
        Button::Quiet,
        !busy,
    ) {
        actions.push(Action::ObsPlugin(false));
    }
    kit.line(row, 0.0, name, BODY, kit.inks.ink);
    let place = match (status.native.installed, status.flatpak.installed) {
        (true, true) => t(
            l,
            "Installed in OBS and in the OBS Flatpak.",
            "Instalado en OBS y en el OBS Flatpak.",
        ),
        (false, true) => t(
            l,
            "Installed in the OBS Flatpak.",
            "Instalado en el OBS Flatpak.",
        ),
        _ => t(l, "Installed in OBS.", "Instalado en OBS."),
    };
    let then = if status.obs_running {
        t(
            l,
            " Restart OBS to load it, then add the source «SnailXR (VR view)».",
            " Reinicia OBS para cargarlo y añade la fuente «SnailXR (vista VR)».",
        )
    } else {
        t(
            l,
            " In OBS, add the source «SnailXR (VR view)» and turn on «OBS mirror» in the headset.",
            " En OBS, añade la fuente «SnailXR (vista VR)» y activa «Espejo para OBS» en el visor.",
        )
    };
    let camera = &status.camera;
    let camera = match &camera.bridge {
        None => "",
        Some(_) if !camera.systemd => t(
            l,
            " For «VRChat camera (SnailXR)», start snail-spout-bridge serve yourself: this session has no systemd.",
            " Para «Cámara de VRChat (SnailXR)», arranca tú snail-spout-bridge serve: esta sesión no tiene systemd.",
        ),
        Some(_) if camera.foreign => t(
            l,
            " «VRChat camera (SnailXR)» is off: a file of another program is named snail-spout.",
            " «Cámara de VRChat (SnailXR)» está apagada: un archivo de otro programa se llama snail-spout.",
        ),
        Some(_) => t(
            l,
            " For «VRChat camera (SnailXR)», turn on Spout in VRChat's camera.",
            " Para «Cámara de VRChat (SnailXR)», activa Spout en la cámara de VRChat.",
        ),
    };
    let under = Rect::new(x, *y + 40.0, w - 70.0, 0.0);
    let h = kit.words(
        under,
        0.0,
        &format!("{place}{then}{camera}"),
        SMALL,
        kit.inks.dim,
    );
    *y += 40.0 + h + 12.0;
}

fn pc(kit: &mut Kit<'_>, model: &mut Model, body: Rect, now: Instant, actions: &mut Vec<Action>) {
    let l = model.language;
    let mut area = body;
    let mut bar = area.take_top(44.0);
    let label = if model.just_copied(Copied::Report, now) {
        t(l, "Copied", "Copiado")
    } else {
        t(l, "Copy report", "Copiar informe")
    };
    let w = kit.button_width(t(l, "Copy report", "Copiar informe"), 42.0);
    if kit.button("copy-report", bar.take_right(w), label, Button::Quiet, true) {
        actions.push(Action::CopyReport);
    }
    bar.take_right(10.0);
    let label = t(l, "Check again", "Comprobar otra vez");
    let w = kit.button_width(label, 42.0);
    if kit.button("recheck", bar.take_right(w), label, Button::Quiet, true) {
        model.report = None;
        actions.push(Action::Recheck);
    }
    kit.line(bar, 0.0, t(l, "This PC", "Este PC"), HEADING, kit.inks.ink);
    area.take_top(10.0);

    // The window itself, at the foot.
    let vision = model.design == Design::Vision;
    let mut foot = area.take_bottom(if vision { 74.0 } else { 156.0 });
    area.take_bottom(12.0);
    kit.rule(foot.x, foot.y, foot.w);
    foot.take_top(14.0);
    if !vision {
        let names = Appearance::CLASSIC.map(Appearance::name);
        if let Some(look) = kit.looks(foot.take_top(84.0), &names, model.appearance) {
            model.appearance = look;
            actions.push(Action::SaveSettings);
        }
    }
    let mut row = foot.take_bottom(46.0);
    let label = t(l, "Quit and stop", "Salir y detener");
    let w = kit.button_width(label, 46.0);
    if kit.button(
        "quit",
        row.take_right(w),
        label,
        Button::Quiet,
        !model.leaving,
    ) {
        // The state page says what is going on until the window closes.
        model.leaving = true;
        model.page = Page::State;
        actions.push(Action::QuitAndStop);
    }
    row.take_right(14.0);
    if vision {
        let index = usize::from(l == Language::Spanish);
        if let Some(i) = kit.select(
            "language",
            row.take_left(220.0),
            &["English", "Español"],
            Some(index),
        ) {
            model.language = Language::ALL[i];
            actions.push(Action::SaveSettings);
        }
    } else {
        let mut left = row.take_left((row.w - 14.0) * 0.5);
        row.take_left(14.0);
        let names = Design::ALL.map(Design::name);
        let index = Design::ALL.iter().position(|&d| d == model.design);
        if let Some(i) = kit.select("design", left.take_top(46.0), &names, index) {
            model.design = Design::ALL[i];
            actions.push(Action::SaveSettings);
        }
        let index = usize::from(l == Language::Spanish);
        if let Some(i) = kit.select("language", row, &["English", "Español"], Some(index)) {
            model.language = Language::ALL[i];
            actions.push(Action::SaveSettings);
        }
    }

    kit.scroller("checks", area, false, |kit, inside| {
        let (x, w) = (inside.x, inside.w);
        let mut y = inside.y;
        autostart(kit, model, x, w, &mut y, now, actions);
        obs_plugin(kit, model, x, w, &mut y, actions);

        // The checks, what needs attention first.
        let Some(report) = model.report.clone() else {
            kit.rule(x, y, w);
            let at = Rect::new(x, y + 24.0, w, 0.0);
            let ch = kit.words(
                at,
                0.0,
                t(l, "Checking…", "Comprobando…"),
                BODY,
                kit.inks.dim,
            );
            return y + 24.0 + ch;
        };
        if model.taken() {
            let text = t(
                l,
                "Steam VR games open with another program.",
                "Los juegos de VR de Steam se abren con otro programa.",
            );
            let label = t(l, "Use SnailXR", "Usar SnailXR");
            if offer(kit, x, w, &mut y, "register", text, label, label, true) {
                actions.push(Action::Register);
            }
        }
        let installed = model.setup == Setup::Done;
        if installed && selection_for(&report) != Selection::default() {
            let text = match &model.script {
                Some(Err(error)) => says::reason(l, error),
                _ => t(
                    l,
                    "One command, run once, gives the missing permissions.",
                    "Una sola orden, una sola vez, da los permisos que faltan.",
                )
                .to_owned(),
            };
            let label = t(l, "See the command", "Ver la orden");
            let ready = matches!(model.script, Some(Ok(_)));
            if offer(kit, x, w, &mut y, "see-script", &text, label, label, ready) {
                model.reading_script = true;
            }
        }
        let mut checks: Vec<_> = report
            .checks
            .iter()
            .filter(|c| says::worth_showing(c))
            .collect();
        checks.sort_by_key(|c| match c.status {
            Status::Fail => 0,
            Status::Warn => 1,
            Status::Note | Status::Ok => 2,
        });
        for check in checks {
            let (name, text) = says::check(l, check);
            let column = Rect::new(x + 40.0, 0.0, w - 40.0, 0.0);
            let h = 26.0 + kit.height(&text, SMALL, column.w) + 14.0;
            kit.rule(x, y + 1.0, w);
            let (icon, ink) = match check.status {
                Status::Ok | Status::Note => (Icon::Check, kit.inks.accent_ink),
                Status::Warn => (Icon::Alert, kit.inks.warn),
                Status::Fail => (Icon::Alert, kit.inks.bad),
            };
            kit.icon(icon, 22.0, x + 13.0, y + h * 0.5 + 1.0, ink);
            let line = Rect::new(column.x, y + 8.0, column.w, 24.0);
            kit.line(line, 0.0, &name, BODY.bold(), kit.inks.ink);
            let under = Rect::new(column.x, y + 32.0, column.w, 0.0);
            kit.words(under, 0.0, &text, SMALL, kit.inks.dim);
            y += h;
        }
        y
    });
}

// ------------------------------------------------------------------ messages

/// What the last action did, for a few seconds at the foot of the page.
fn notice(kit: &mut Kit<'_>, model: &Model, layout: &Layout, now: Instant) {
    let Some(notice) = model.current_notice(now) else {
        return;
    };
    let text = says::reason(model.language, &notice.text);
    let style = SMALL.bold();
    let (foot, most) = layout.foot(model.page);
    let w = (kit.width(&text, style) + 44.0).min(most);
    let h = kit.height(&text, style, w - 44.0) + 20.0;
    let card = Rect::new(foot.x - w * 0.5, foot.y - h, w, h);
    let (back, ink) = if notice.ok {
        (kit.inks.ink, kit.inks.plate)
    } else {
        (kit.inks.bad, kit.inks.on_bad)
    };
    kit.plate(card, 20.0_f32.min(h * 0.5), Finish::Flat(back), 1.0);
    let at = Rect::new(card.x + 22.0, card.y + 10.0, w - 44.0, 0.0);
    kit.words(at, 0.5, &text, style, ink);
}
