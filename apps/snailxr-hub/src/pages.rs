//! What is in the panel. The pages read the [`Model`], draw with the [`Kit`] and answer with
//! [`Action`]s; nothing here talks to the daemon.

use std::time::Instant;

use snail_hub_core::preflight::Status;
use snail_hub_core::scripts::{selection_for, Selection};
use snail_hub_core::server_link::{CaptureMethod, Frames, VideoInfo};
use snail_hub_core::usb::UsbState;
use snail_ui::{Color, Language, Point, Rect};

use crate::glyphs::Icon;
use crate::kit::{
    id, Button, Kit, BODY, BUTTON, CODE, DIGIT, HEAD, SEGMENTS, SLIDER, SMALL, TITLE,
};
use crate::look::Theme;
use crate::model::{is_warning, Copied, Forget, Model, Page, Setup, Ssw};
use crate::says::{self, t, Face, Main, Pose};
use crate::scene::Finish;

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
    /// Download/update the Roblox VR companion and prepare the verified Roblox payload in one click.
    SetupRobloxVr,
    /// Launch Roblox VR over SnailXR's native OpenXR runtime.
    LaunchRobloxVr,
    /// Remove the user-installed Roblox VR companion package.
    UninstallRobloxVr,
    /// Prepare the USB cable and open SnailXR on the headset.
    ConnectUsb,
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

/// `foveated_encoding` goes up to 80 %, 5 % at a time.
const FOVEATION_STEP: f32 = 5.0;
const FOVEATION_STEPS: f32 = 16.0;

/// Between two modules.
const GAP: f32 = 10.0;

/// Draws what stays on top of the page while it scrolls, from the top of `at`. Returns its bottom.
pub fn head(
    kit: &mut Kit<'_>,
    model: &mut Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    if model.page == Page::Home && !model.reading_script {
        return at.y;
    }
    let title = if model.reading_script {
        t(l, "What the command does", "Lo que hace la orden")
    } else {
        says::page(l, model.page)
    };
    let bar = Rect::new(at.x - 4.0, at.y + 10.0, at.w - 44.0, 38.0);
    if kit.back(bar, title) {
        if model.reading_script {
            model.reading_script = false;
        } else {
            model.page = model.page.parent().unwrap_or(Page::Home);
        }
    }
    let y = bar.bottom();
    if model.page == Page::Log && !model.reading_script {
        return log_bar(
            kit,
            model,
            Rect::new(at.x, y + 8.0, at.w, 0.0),
            now,
            actions,
        ) + 4.0;
    }
    y
}

/// Draws the page from the top of `at`, which moves as it scrolls inside `seen`. Returns its
/// bottom. `saying` is how much of a new sentence has come in.
#[allow(clippy::too_many_arguments)]
pub fn body(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    saying: f32,
    at: Rect,
    seen: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let installed = model.setup == Setup::Done;
    let wanted = installed && (face.fix || model.page == Page::Pc);
    if wanted && !model.script_asked && model.report.is_some() {
        model.script_asked = true;
        actions.push(Action::PrepareScript);
    }
    let y = match model.page {
        _ if model.reading_script => script(kit, model, at.down(8.0), now, actions),
        Page::Home => home(kit, model, face, saying, at.down(14.0), now, actions),
        Page::Video => video(kit, model, at.down(8.0), actions),
        Page::Headsets => headsets(kit, model, at.down(8.0), now, actions),
        Page::Pc => pc(kit, model, at.down(8.0), now, actions),
        Page::Log => log(kit, model, at.down(6.0), seen),
        Page::Language => languages(kit, model, at.down(8.0), actions),
    };
    y + 14.0
}

/// A rectangle that only says where a column is: its top moves, its height means nothing.
trait Column {
    /// The same column from `by` further down.
    fn down(self, by: f32) -> Self;
    /// The same column from `y`.
    fn from(self, y: f32) -> Self;
}

impl Column for Rect {
    fn down(self, by: f32) -> Self {
        Self::new(self.x, self.y + by, self.w, 0.0)
    }

    fn from(self, y: f32) -> Self {
        Self::new(self.x, y, self.w, 0.0)
    }
}

fn set(model: &mut Model, name: &str, value: &str, actions: &mut Vec<Action>) {
    model.change(name, value);
    actions.push(Action::Set(name.to_owned(), value.to_owned()));
}

// ------------------------------------------------------------------ home

fn home(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    saying: f32,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let mut y = connection(kit, model, face, saying, at, now, actions) + GAP;
    // While there is something to do first, only that.
    let steady = model.setup == Setup::Done && !face.fix && !model.leaving;
    if steady {
        y = toggles(kit, model, at.from(y + 2.0), actions) + GAP + 2.0;
        if let Some(Err(error)) = &model.settings {
            let text = says::sentence(&says::reason(model.language, error));
            y = kit.group(at.from(y), |kit, inside| {
                let at = inside.down(14.0);
                at.y + kit.words(at, 0.0, &text, SMALL, kit.inks.dim) + 14.0
            }) + GAP;
        } else {
            y = fluency(kit, model, face, at.from(y), actions) + GAP;
            y = bitrate(kit, model, at.from(y), actions) + GAP;
        }
    }
    links(kit, model, at.from(y))
}

/// The picture of the headset, the state in a sentence and the button that changes it; under
/// them, what the state needs: the code, the command or the first button.
#[allow(clippy::too_many_arguments)]
fn connection(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    saying: f32,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let power = match face.main {
        Main::Start => Some((Some(false), Some(Action::Start))),
        Main::Stop => Some((Some(true), Some(Action::Stop))),
        Main::Wait => Some((None, None)),
        _ => None,
    };
    let awake = kit.shown("awake", !matches!(face.pose, Pose::Asleep | Pose::Fallen));
    kit.group(at, |kit, inside| {
        let card = Rect::new(at.x, at.y, at.w, 0.0);
        let x = card.x + 114.0;
        let right = inside.right() - if power.is_some() { 58.0 } else { 0.0 };
        let column = Rect::new(x, card.y + 14.0, right - x, 0.0);
        let step = face.step.map(|step| says::step(l, step));
        let step_h = if step.is_some() { SMALL.line } else { 0.0 };
        let title_h = kit.height(&face.title, TITLE, column.w);
        let beside = kit.height(&face.body, SMALL, column.w);
        // A long explanation goes under the picture, across the card.
        let long = beside > SMALL.line * 4.0;
        let words = step_h + title_h + if long { 0.0 } else { 3.0 + beside };
        let tall = words.max(66.0);
        let middle = card.y + 14.0 + tall * 0.5;

        let picture = Rect::new(card.x + 11.0, middle - 35.0, 92.0, 68.4);
        kit.visor(picture, 0.45 + 0.55 * awake);
        if let Some((on, action)) = power {
            let button = Rect::new(inside.right() - 46.0, middle - 23.0, 46.0, 46.0);
            if kit.round("main", button, Icon::Power, on) {
                actions.extend(action);
            }
        }
        let mut y = middle - words * 0.5;
        let mut below = card.y + 14.0 + tall;
        kit.entering(saying, Point::new(0.0, 0.0), |kit| {
            if let Some(step) = &step {
                let line = Rect::new(column.x, y, column.w, SMALL.line);
                kit.line(line, 0.0, step, SMALL.bold(), kit.inks.blue);
                y += SMALL.line;
            }
            y += kit.words(column.from(y), 0.0, &face.title, TITLE, kit.inks.ink);
            let dim = kit.inks.dim;
            if long {
                let at = inside.from(below + 8.0);
                below = at.y + kit.words(at, 0.0, &face.body, SMALL, dim);
            } else {
                kit.words(column.from(y + 3.0), 0.0, &face.body, SMALL, dim);
            }
            if let Pose::Code(code) = &face.pose {
                below = digits(kit, code, inside.from(below + 12.0));
            }
        });
        let wide = |y: f32| Rect::new(inside.x, y, inside.w, BUTTON);
        match face.main {
            Main::Install | Main::Retry => {
                let label = if face.main == Main::Install {
                    t(l, "Install", "Instalar")
                } else {
                    t(l, "Try again", "Volver a intentarlo")
                };
                if kit.button("main", wide(below + 14.0), label, Button::Go, true) {
                    actions.push(Action::Install);
                }
                below += 14.0 + BUTTON;
            }
            Main::Continue => {
                below = command(kit, model, inside.from(below + 12.0));
                let mut row = wide(below + GAP);
                if matches!(model.script, Some(Ok(_))) {
                    copy_command(kit, model, row, now, actions);
                    row = wide(row.bottom() + 8.0);
                    let half = row.take_left((row.w - 8.0) * 0.5);
                    row.take_left(8.0);
                    let read = t(l, "Read it", "Leerla");
                    if kit.button("read-script", half, read, Button::Quiet, true) {
                        model.reading_script = true;
                    }
                }
                let label = t(l, "Continue", "Continuar");
                if kit.button("main", row, label, Button::Quiet, true) {
                    actions.push(Action::SkipPermits);
                }
                below = row.bottom();
            }
            _ => {
                let usb_ready = model.setup == Setup::Done
                    && !face.fix
                    && !model.leaving
                    && !matches!(face.pose, Pose::Code(_))
                    && model.daemon().is_some_and(|status| {
                        status.headset.is_none()
                            && status
                                .usb
                                .as_ref()
                                .is_some_and(|usb| usb.state == UsbState::Ready)
                    });
                if usb_ready {
                    let label = if model.usb_busy {
                        t(l, "Connecting via USB cable…", "Conectando por cable USB…")
                    } else {
                        t(l, "Connect via USB cable", "Conectar por cable USB")
                    };
                    if kit.button(
                        "usb-connect",
                        wide(below + 12.0),
                        label,
                        Button::Go,
                        !model.usb_busy,
                    ) {
                        actions.push(Action::ConnectUsb);
                    }
                    below += 12.0 + BUTTON;
                }
            }
        }
        below + 14.0
    })
}

/// The pairing code, a tile per digit.
fn digits(kit: &mut Kit<'_>, code: &str, at: Rect) -> f32 {
    let count = code.chars().count().max(1) as f32;
    let w = (at.w - 8.0 * (count - 1.0)) / count;
    for (i, digit) in code.chars().enumerate() {
        let tile = Rect::new(at.x + (w + 8.0) * i as f32, at.y, w, 64.0);
        kit.plate(tile, 18.0, Finish::Fill(kit.inks.quiet), 1.0);
        kit.line(tile, 0.5, &digit.to_string(), DIGIT, kit.inks.ink);
    }
    at.y + 64.0
}

/// What is turned on and off every day.
fn toggles(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    let l = model.language;
    let all = [
        ("audio", Icon::Sound, t(l, "Sound", "Sonido")),
        ("mic", Icon::Mic, t(l, "Microphone", "Micrófono")),
        ("hand_tracking", Icon::Hand, t(l, "Hands", "Manos")),
        (
            "abr",
            Icon::Signal,
            t(l, "Adaptive bitrate", "Bitrate adaptable"),
        ),
    ];
    let column = at.w / all.len() as f32;
    let mut tall = 0.0_f32;
    for (i, (name, icon, label)) in all.into_iter().enumerate() {
        let cell = Rect::new(at.x + column * i as f32, at.y, column, 0.0);
        let on = model.server().map(|_| is_on(model, name));
        let button = Rect::new(cell.x + (column - 56.0) * 0.5, at.y, 56.0, 56.0);
        if kit.round(name, button, icon, on) {
            flip(model, name, actions);
        }
        let words = Rect::new(cell.x + 2.0, at.y + 63.0, column - 4.0, 0.0);
        tall = tall.max(kit.words(words, 0.5, label, NAME, kit.inks.dim));
    }
    at.y + 63.0 + tall
}

/// Names under the round buttons, on two lines if need be.
const NAME: crate::glyphs::Type = crate::glyphs::Type::new(crate::glyphs::Face::Text, 13.0, 16.0);

fn is_on(model: &Model, name: &str) -> bool {
    model.setting(name) == Some("on")
}

fn flip(model: &mut Model, name: &str, actions: &mut Vec<Action>) {
    let value = if is_on(model, name) { "off" } else { "on" };
    set(model, name, value, actions);
}

/// SSW: the mode, and what a second is made of while a game runs.
fn fluency(
    kit: &mut Kit<'_>,
    model: &mut Model,
    face: &Face,
    at: Rect,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    kit.group(at, |kit, inside| {
        let mut y = inside.y + 14.0;
        let line = Rect::new(inside.x, y, inside.w, HEAD.line);
        kit.line(line, 0.0, t(l, "Smoothness", "Fluidez"), HEAD, kit.inks.ink);
        kit.line(line, 1.0, "SSW", HEAD, kit.inks.dim);
        y = line.bottom() + 10.0;
        let index = model
            .ssw()
            .and_then(|mode| Ssw::ALL.iter().position(|&m| m == mode));
        let names = Ssw::ALL.map(|mode| says::ssw(l, mode));
        let place = Rect::new(inside.x, y, inside.w, SEGMENTS);
        if model.server().is_none() {
            kit.entering(0.45, Point::new(0.0, 0.0), |kit| {
                kit.within(place, |kit| kit.select("ssw-none", place, &names, None));
            });
        } else if let Some(i) = kit.select("ssw", place, &names, index) {
            set(model, "ssw_mode", Ssw::ALL[i].key(), actions);
        }
        y = place.bottom() + 12.0;
        y = match &face.pose {
            Pose::Playing(frames) => second(kit, l, *frames, inside.from(y + 2.0)),
            _ => {
                let why = says::why(l, model.setting("ssw_mode"), model.hz());
                y + kit.words(inside.from(y - 2.0), 0.0, &why, SMALL, kit.inks.dim)
            }
        };
        if let Some(video) = model.video().cloned() {
            y += 10.0;
            kit.hair(inside.x, y, inside.w);
            y += 6.0;
            let budget = video.frame_budget_ms();
            let summary = match (video.stage_total_ms(), budget > 0.0) {
                (Some(total), true) => format!("{total:.1} / {budget:.1} ms"),
                (Some(total), false) => format!("{total:.1} ms"),
                (None, _) => String::new(),
            };
            let toggle = Rect::new(inside.x, y, inside.w, 30.0);
            if kit.disclosure(
                "perf-details",
                toggle,
                says::perf_toggle(l, model.show_perf_details),
                &summary,
                model.show_perf_details,
            ) {
                model.show_perf_details = !model.show_perf_details;
            }
            y = toggle.bottom();
            if model.show_perf_details {
                y = perf_details(
                    kit,
                    l,
                    &video,
                    model.encoder_label(),
                    model.capture_method(),
                    inside.from(y + 8.0),
                );
            }
            y + 10.0
        } else {
            y + 14.0
        }
    })
}

/// Virtual-Desktop-style per-stage latency budget bar and live stream vitals.
fn perf_details(
    kit: &mut Kit<'_>,
    l: Language,
    video: &VideoInfo,
    encoder: &'static str,
    capture_method: Option<CaptureMethod>,
    at: Rect,
) -> f32 {
    let i = kit.inks;
    let budget = video.frame_budget_ms();
    let total = video.stage_total_ms();

    // Header: title on left, total vs 1000/Hz budget on right.
    let head_row = Rect::new(at.x, at.y, at.w, SMALL.line);
    let total_text = match (total, budget > 0.0) {
        (Some(t), true) => format!("{t:.1} / {budget:.1} ms"),
        (Some(t), false) => format!("{t:.1} ms"),
        (None, true) => format!("- / {budget:.1} ms"),
        (None, false) => "-".to_owned(),
    };
    let total_color = match (total, budget > 0.0) {
        (Some(t), true) if t > budget => i.warn,
        (Some(_), true) => i.good,
        _ => i.dim,
    };
    let val_w = kit.width(&total_text, SMALL.bold().tabular()) + 6.0;
    kit.line(
        Rect::new(at.x, at.y, (at.w - val_w).max(0.0), SMALL.line),
        0.0,
        says::perf_latency_title(l),
        SMALL.bold(),
        i.ink,
    );
    kit.line(
        Rect::new(at.right() - val_w, at.y, val_w, SMALL.line),
        1.0,
        &total_text,
        SMALL.bold().tabular(),
        total_color,
    );

    // Segmented latency budget bar (Vulkan / VA-API|NVENC / Wi-Fi / Quest vs 1000/Hz).
    let bar = Rect::new(at.x, head_row.bottom() + 8.0, at.w, 10.0);
    kit.plate(bar, 5.0, Finish::Fill(i.track), 1.0);
    let stages = [
        ("Vulkan", video.render_ms, i.blue),
        (encoder, video.encode_ms, i.good),
        ("Wi-Fi", video.network_rtt_ms, i.orange),
        ("Quest", video.decode_ms, i.dim),
    ];
    let stage_sum: f64 = stages.iter().filter_map(|&(_, ms, _)| ms).sum();
    let scale = (budget.max(1.0) * 1.25).max(stage_sum * 1.05).max(16.0);
    let mut cursor = bar.x;
    for (_, ms, color) in stages {
        let Some(ms) = ms.filter(|&v| v > 0.05) else {
            continue;
        };
        let remaining = (bar.right() - cursor).max(0.0);
        if remaining <= 1.0 {
            break;
        }
        let seg_w = (((ms / scale) as f32) * bar.w).min(remaining).max(2.0);
        let seg = Rect::new(cursor, bar.y, (seg_w - 1.5).max(1.5), bar.h);
        kit.plate(seg, 3.5, Finish::Fill(color), 1.0);
        cursor += seg_w;
    }
    if budget > 0.0 {
        let mark_x = (bar.x + ((budget / scale).min(1.0) as f32) * bar.w - 0.75)
            .clamp(bar.x, bar.right() - 1.5);
        kit.plate(
            Rect::new(mark_x, bar.y - 2.0, 1.5, bar.h + 4.0),
            0.75,
            Finish::Fill(i.ink.with_alpha(190)),
            1.0,
        );
    }

    // 4-stage wrapping legend with tabular millisecond values.
    let mut x = at.x;
    let mut line = bar.bottom() + 9.0;
    for (name, ms, color) in stages {
        let val = ms.map_or_else(|| "-".to_owned(), |v| format!("{v:.1} ms"));
        let name_w = kit.width(name, SMALL);
        let val_w = kit.width(&val, SMALL.bold().tabular());
        let item_w = 8.0 + name_w + 5.0 + val_w;
        if x > at.x && x + item_w > at.right() + 1.0 {
            x = at.x;
            line += SMALL.line + 2.0;
        }
        kit.plate(
            Rect::new(x, line + 3.0, 3.0, 12.0),
            1.5,
            Finish::Fill(color),
            1.0,
        );
        kit.line(
            Rect::new(x + 8.0, line, name_w + 2.0, SMALL.line),
            0.0,
            name,
            SMALL,
            i.dim,
        );
        kit.line(
            Rect::new(x + 8.0 + name_w + 5.0, line, val_w + 2.0, SMALL.line),
            0.0,
            &val,
            SMALL.bold().tabular(),
            i.ink,
        );
        x += item_w + 12.0;
    }
    let mut y = line + SMALL.line + 10.0;
    kit.hair(at.x, y, at.w);
    y += 8.0;

    // Live vitals rows (bitrate, resolution, dropped frames, headset battery).
    let bitrate_val = match video.effective_bitrate_mbps {
        Some(eff) if video.bitrate_mbps > 0.0 => {
            format!("{eff:.1} / {:.0} Mbps", video.bitrate_mbps)
        }
        Some(eff) => format!("{eff:.1} Mbps"),
        None if video.bitrate_mbps > 0.0 => format!("{:.0} Mbps", video.bitrate_mbps),
        None => "-".to_owned(),
    };
    let codec = match video.codec.as_str() {
        "hevc" => "HEVC",
        "avc" => "H.264",
        "av1" => "AV1",
        other => other,
    };
    let codec = match video.color_bits {
        10 if !codec.is_empty() => format!("{codec} 10 bits"),
        _ => codec.to_owned(),
    };
    let res_val = match (video.resolution(), video.hz > 0, !codec.is_empty()) {
        (Some((w, h)), true, true) => format!("{w} × {h} · {} Hz · {codec}", video.hz),
        (Some((w, h)), true, false) => format!("{w} × {h} · {} Hz", video.hz),
        (Some((w, h)), false, _) => format!("{w} × {h}"),
        (None, true, true) => format!("{} Hz · {codec}", video.hz),
        (None, true, false) => format!("{} Hz", video.hz),
        (None, false, _) => "-".to_owned(),
    };
    let drop_val = video.dropped_frames.to_string();
    let drop_color = if video.dropped_frames > 0 {
        i.warn
    } else {
        i.ink
    };
    let bat_val = says::perf_battery_value(l, video.battery_pct, video.battery_charging);
    let bat_color =
        if video.battery_pct.is_some_and(|p| p <= 20) && video.battery_charging != Some(true) {
            i.warn
        } else if video.battery_pct.is_some() {
            i.ink
        } else {
            i.dim
        };

    let mut rows = vec![
        (says::perf_bitrate_label(l), bitrate_val, i.ink),
        (says::perf_resolution_label(l), res_val, i.ink),
        (says::perf_dropped_label(l), drop_val, drop_color),
        (says::perf_battery_label(l), bat_val, bat_color),
    ];
    if let Some(method) = capture_method.filter(|&m| m != CaptureMethod::None) {
        let color = match method {
            CaptureMethod::Kms => i.good,
            CaptureMethod::PortalPipeWire => i.blue,
            CaptureMethod::None => i.dim,
        };
        rows.push((
            says::capture_method_label(l),
            says::capture_method_value(l, method).to_owned(),
            color,
        ));
    }

    for (label, value, color) in rows {
        let vw = kit.width(&value, SMALL.bold().tabular()) + 6.0;
        kit.line(
            Rect::new(at.x, y, (at.w - vw).max(0.0), SMALL.line),
            0.0,
            label,
            SMALL,
            i.dim,
        );
        kit.line(
            Rect::new(at.right() - vw, y, vw, SMALL.line),
            1.0,
            &value,
            SMALL.bold().tabular(),
            color,
        );
        y += SMALL.line + 4.0;
    }
    y
}

/// Who made the frame `i` of a second.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Maker {
    Game,
    Ssw,
    Nobody,
}

/// The frames of a second, one by one, with those that are not of the game spread among them.
fn makers(frames: Frames) -> Vec<Maker> {
    let total = frames.game + frames.ssw + frames.repeated;
    let (mut ssw, mut repeated) = (0, 0);
    (1..=total)
        .map(|i| {
            // How many there should be by now, rounded: the surplus falls on this one.
            let due = |count: u32| (2 * count * i + total) / (2 * total);
            if due(frames.repeated) > repeated {
                repeated += 1;
                Maker::Nobody
            } else if due(frames.ssw + frames.repeated) > ssw + repeated {
                ssw += 1;
                Maker::Ssw
            } else {
                Maker::Game
            }
        })
        .collect()
}

/// A second of the game: a bar per frame, and how many of each kind.
fn second(kit: &mut Kit<'_>, l: Language, frames: Frames, at: Rect) -> f32 {
    let i = kit.inks;
    let bars = makers(frames);
    let pitch = at.w / bars.len().max(1) as f32;
    let game = i.ink.with_alpha(92);
    for (n, maker) in bars.into_iter().enumerate() {
        let (color, h) = match maker {
            Maker::Game => (game, 18.0),
            Maker::Ssw => (i.blue, 18.0),
            Maker::Nobody => (i.orange, 11.0),
        };
        let x = at.x + pitch * n as f32;
        let bar = Rect::new(x, at.y + (18.0 - h) * 0.5, (pitch - 1.4).max(1.0), h);
        kit.plate(bar, 1.2, Finish::Fill(color), 1.0);
    }
    let y = at.y + 18.0 + 9.0;
    let mut x = at.x;
    let mut line = y;
    for (count, what, color) in [
        (frames.game, t(l, "from the game", "del juego"), game),
        (frames.ssw, t(l, "made by SSW", "de SSW"), i.blue),
        (frames.repeated, t(l, "repeated", "repetidos"), i.orange),
    ] {
        if count == 0 && color != game {
            continue;
        }
        let number = count.to_string();
        let w = kit.width(&number, SMALL.bold().tabular());
        let w = (w, kit.width(what, SMALL));
        if x + 9.0 + w.0 + 4.0 + w.1 > at.right() + 1.0 {
            x = at.x;
            line += SMALL.line + 2.0;
        }
        kit.plate(
            Rect::new(x, line + 3.0, 3.0, 12.0),
            1.5,
            Finish::Fill(color),
            1.0,
        );
        let row = |x: f32, w: f32| Rect::new(x, line, w + 2.0, SMALL.line);
        kit.line(
            row(x + 9.0, w.0),
            0.0,
            &number,
            SMALL.bold().tabular(),
            i.ink,
        );
        kit.line(row(x + 13.0 + w.0, w.1), 0.0, what, SMALL, i.dim);
        x += 13.0 + w.0 + w.1 + 14.0;
    }
    line + SMALL.line
}

fn bitrate(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    kit.group(at, |kit, inside| {
        bitrate_row(kit, model, inside, actions) + 16.0
    })
}

/// The highest bitrate, with its value over the slider.
fn bitrate_row(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    let l = model.language;
    let known = model.server().is_some();
    let mbps = model
        .setting("bitrate_mbps")
        .and_then(|v| v.parse::<f32>().ok());
    let line = Rect::new(at.x, at.y + 14.0, at.w, HEAD.line);
    let name = t(l, "Highest bitrate", "Bitrate máximo");
    kit.line(line, 0.0, name, HEAD, kit.inks.ink);
    let slider = Rect::new(at.x, line.bottom() + 10.0, at.w, SLIDER);
    if !known {
        kit.plate(slider, SLIDER * 0.5, Finish::Fill(kit.inks.off), 0.45);
        return slider.bottom();
    }
    let (shown, keep) = kit.slider("bitrate", slider, mbps.unwrap_or(50.0), (1.0, MOST_MBPS));
    let value = format!("{} Mbps", round_mbps(shown));
    kit.line(line, 1.0, &value, HEAD.tabular(), kit.inks.dim);
    if let Some(value) = keep {
        set(model, "bitrate_mbps", &round_mbps(value), actions);
    }
    slider.bottom()
}

/// `65`, or `37.5` when the file says so.
fn round_mbps(value: f32) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// The other pages.
fn links(kit: &mut Kit<'_>, model: &mut Model, at: Rect) -> f32 {
    let l = model.language;
    let pages = [
        (Page::Video, Icon::Film),
        (Page::Headsets, Icon::Headset),
        (Page::Pc, Icon::Tower),
        (Page::Log, Icon::Lines),
    ];
    let w = (at.w - GAP * 3.0) / 4.0;
    for (i, (page, icon)) in pages.into_iter().enumerate() {
        let tile = Rect::new(at.x + (w + GAP) * i as f32, at.y, w, 66.0);
        let dot = page == Page::Pc && needs_a_look(model);
        let label = says::page(l, page);
        if kit.tile(tile_name(page), tile, icon, label, dot) && !model.leaving {
            model.page = page;
        }
    }
    at.y + 66.0
}

/// Name of the tile that opens `page`.
pub fn tile_name(page: Page) -> &'static str {
    match page {
        Page::Home => "back",
        Page::Video => "open-video",
        Page::Headsets => "open-headsets",
        Page::Pc => "open-pc",
        Page::Log => "open-log",
        Page::Language => "language",
    }
}

/// Something in This PC is not right.
fn needs_a_look(model: &Model) -> bool {
    model.setup == Setup::Done
        && model.report.as_ref().is_some_and(|report| {
            report
                .checks
                .iter()
                .filter(|c| says::worth_showing(model, c))
                .any(|c| matches!(c.status, Status::Warn | Status::Fail))
        })
}

// ------------------------------------------------------------------ the administrator steps

/// The line to paste in a terminal, or why there is none. Returns its bottom.
fn command(kit: &mut Kit<'_>, model: &Model, at: Rect) -> f32 {
    let l = model.language;
    let (text, style) = match &model.script {
        Some(Ok(script)) => (script.one_liner.clone(), CODE),
        Some(Err(error)) => (says::sentence(&says::reason(l, error)), SMALL),
        None => (
            t(l, "Preparing the command…", "Preparando la orden…").to_owned(),
            SMALL,
        ),
    };
    let inside = at.down(10.0).inset_xy(12.0, 0.0);
    let h = kit.height(&text, style, inside.w);
    let track = Finish::Fill(kit.inks.track);
    kit.plate(Rect::new(at.x, at.y, at.w, h + 20.0), 14.0, track, 1.0);
    kit.words(inside, 0.0, &text, style, kit.inks.ink);
    at.y + h + 20.0
}

fn copy_command(
    kit: &mut Kit<'_>,
    model: &Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) {
    let l = model.language;
    let label = if model.just_copied(Copied::Command, now) {
        t(l, "Copied", "Copiada")
    } else {
        t(l, "Copy the command", "Copiar la orden")
    };
    if kit.button("copy-command", at, label, Button::Go, true) {
        actions.push(Action::CopyCommand);
    }
}

fn script(
    kit: &mut Kit<'_>,
    model: &Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let Some(Ok(prepared)) = model.script.clone() else {
        let text = t(l, "Preparing the command…", "Preparando la orden…");
        return at.y + kit.words(at, 0.0, text, SMALL, kit.inks.dim);
    };
    let text = t(
        l,
        "This app never asks for your password nor runs anything as administrator. The command runs this script, and only if nobody has changed it since you read it here.",
        "Esta app nunca te pide la contraseña ni ejecuta nada como administrador. La orden lanza este guion, y solo si nadie lo ha cambiado desde que lo lees aquí.",
    );
    let words = at.inset_xy(4.0, 0.0);
    let mut y = at.y + kit.words(words, 0.0, text, SMALL, kit.inks.dim) + 12.0;
    y = kit.group(at.from(y), |kit, inside| {
        let at = inside.down(12.0);
        at.y + kit.words(at, 0.0, &prepared.script.text, CODE, kit.inks.ink) + 12.0
    });
    y = command(kit, model, at.from(y + GAP)) + GAP;
    let button = Rect::new(at.x, y, at.w, BUTTON);
    copy_command(kit, model, button, now, actions);
    button.bottom()
}

// ------------------------------------------------------------------ video

/// On the pages that need a server to ask.
fn not_yet(l: Language) -> &'static str {
    t(l, "Install SnailXR first.", "Instala antes SnailXR.")
}

/// A card with nothing but a sentence.
fn only(kit: &mut Kit<'_>, at: Rect, text: &str) -> f32 {
    kit.group(at, |kit, inside| {
        let at = inside.down(15.0);
        at.y + kit.words(at, 0.0, text, BODY, kit.inks.dim) + 15.0
    })
}

/// The name of a setting and a note at its right. Returns where its control goes.
fn named(kit: &mut Kit<'_>, at: Rect, name: &str, note: &str) -> f32 {
    let line = Rect::new(at.x, at.y + 12.0, at.w, BODY.line);
    let used = kit.line(line, 0.0, name, BODY, kit.inks.ink);
    let rest = Rect::new(at.x + used + 10.0, line.y, at.w - used - 10.0, line.h);
    kit.line(rest, 1.0, note, SMALL, kit.inks.dim);
    line.bottom() + 9.0
}

/// Bits per color of the video a headset is getting, if one is.
fn sent_bits(model: &Model) -> Option<u32> {
    let status = model.daemon()?;
    status.headset.as_ref()?;
    status.video.as_ref().map(|video| video.color_bits)
}

/// What 10-bit color is for, or whether the video being sent has it.
fn ten_bit_note(l: Language, on: bool, sent: Option<u32>) -> &'static str {
    match (on, sent) {
        (true, Some(10)) => t(
            l,
            "Active: the video has 10 bits.",
            "Activo: el vídeo va en 10 bits.",
        ),
        (true, Some(8)) => t(
            l,
            "No effect: the codec, the graphics card or the headset stays at 8 bits.",
            "Sin efecto: el códec, la gráfica o el visor se quedan en 8 bits.",
        ),
        _ => t(
            l,
            "Fewer bands in skies, fog and dark areas. Needs HEVC or AV1. Restarts the video.",
            "Menos bandas en cielos, niebla y zonas oscuras. Necesita HEVC o AV1. Reinicia el vídeo.",
        ),
    }
}

fn video(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    let l = model.language;
    let Some(Ok(settings)) = model.settings.clone() else {
        let text = match &model.settings {
            Some(Err(error)) => says::sentence(&says::reason(l, error)),
            _ if model.setup != Setup::Done => not_yet(l).to_owned(),
            _ => t(l, "Reading the settings…", "Leyendo los ajustes…").to_owned(),
        };
        return only(kit, at, &text);
    };
    let note = if settings.live {
        t(l, "Restarts the video", "Reinicia el vídeo")
    } else {
        t(l, "Applied on start", "Se aplica al iniciar")
    };
    let control = |inside: Rect, y: f32| Rect::new(inside.x, y, inside.w, SEGMENTS);
    let mut y = kit.group(at, |kit, inside| {
        let hz = model.hz();
        let mut rates = RATES.to_vec();
        // The file or the headset may ask for another one.
        if !rates.contains(&hz) {
            rates.push(hz);
            rates.sort_unstable();
        }
        let names: Vec<String> = rates.iter().map(u32::to_string).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        let index = rates.iter().position(|&r| r == hz);
        let name = t(l, "Refresh rate, in hertz", "Frecuencia, en hercios");
        let place = control(inside, named(kit, inside, name, note));
        if let Some(i) = kit.select("hz", place, &names, index) {
            set(model, "refresh_hz", names[i], actions);
        }
        let y = place.bottom() + 14.0;

        kit.hair(inside.x, y, inside.w);
        let names = CODECS.map(|(_, name)| name);
        let codec = model.setting("codec").unwrap_or("auto");
        let index = CODECS.iter().position(|(key, _)| *key == codec);
        let name = t(l, "Codec", "Códec");
        let place = control(inside, named(kit, inside.from(y), name, note));
        if let Some(i) = kit.select("codec", place, &names, index) {
            set(model, "codec", CODECS[i].0, actions);
        }
        let mut y = place.bottom() + 14.0;

        if model.setting("ten_bit_color").is_some() {
            kit.hair(inside.x, y, inside.w);
            let on = is_on(model, "ten_bit_color");
            let name = t(l, "10-bit color", "Color de 10 bits");
            let why = ten_bit_note(l, on, sent_bits(model));
            let (clicked, below) = flips(kit, "ten_bit_color", inside.from(y), name, why, on);
            if clicked {
                flip(model, "ten_bit_color", actions);
            }
            y = below;
        }

        if let Some(percent) = model
            .setting("foveated_encoding")
            .and_then(|v| v.parse::<f32>().ok())
        {
            kit.hair(inside.x, y, inside.w);
            let line = Rect::new(inside.x, y + 14.0, inside.w, HEAD.line);
            let name = t(l, "Foveated video", "Vídeo foveado");
            kit.line(line, 0.0, name, HEAD, kit.inks.ink);
            let place = Rect::new(inside.x, line.bottom() + 10.0, inside.w, SLIDER);
            let steps = (0.0, FOVEATION_STEPS);
            let (shown, keep) =
                kit.slider("foveated_encoding", place, percent / FOVEATION_STEP, steps);
            let value = match shown * FOVEATION_STEP {
                0.0 => t(l, "Off", "No").to_owned(),
                percent => format!("{percent:.0} %"),
            };
            kit.line(line, 1.0, &value, HEAD.tabular(), kit.inks.dim);
            if let Some(steps) = keep {
                let percent = format!("{:.0}", steps * FOVEATION_STEP);
                set(model, "foveated_encoding", &percent, actions);
            }
            let why = t(
                l,
                "The higher, the more detail moves from the edges to the center. Restarts the stream.",
                "Cuanto más alto, más detalle pasa de los bordes al centro. Reinicia el stream.",
            );
            let words = inside.from(place.bottom() + 8.0);
            y = words.y + kit.words(words, 0.0, why, SMALL, kit.inks.dim) + 14.0;
        }
        y
    }) + GAP;
    y = kit.group(at.from(y), |kit, inside| {
        let y = bitrate_row(kit, model, inside, actions) + 16.0;
        kit.hair(inside.x, y, inside.w);
        let name = t(l, "Adaptive bitrate", "Bitrate adaptable");
        let why = t(
            l,
            "Goes down by itself when the network is short.",
            "Baja solo cuando la red va justa.",
        );
        let on = is_on(model, "abr");
        let (clicked, y) = flips(kit, "abr", inside.from(y), name, why, on);
        if clicked {
            flip(model, "abr", actions);
        }
        y
    });
    y
}

/// A row with a switch: its name and what it does. Returns whether it was flipped, and its bottom.
fn flips(
    kit: &mut Kit<'_>,
    name: &str,
    at: Rect,
    label: &str,
    note: &str,
    on: bool,
) -> (bool, f32) {
    let w = at.w - 60.0;
    let words = BODY.line + kit.height(note, SMALL, w);
    let h = (words + 22.0).max(54.0);
    let y = at.y + (h - words) * 0.5;
    let line = Rect::new(at.x, y, w, BODY.line);
    kit.line(line, 0.0, label, BODY, kit.inks.ink);
    let under = Rect::new(at.x, line.bottom(), w, 0.0);
    kit.words(under, 0.0, note, SMALL, kit.inks.dim);
    let row = Rect::new(at.x, at.y, at.w, h);
    (kit.switch(name, row, on), at.y + h)
}

// ------------------------------------------------------------------ headsets

fn headsets(
    kit: &mut Kit<'_>,
    model: &mut Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let list = model.paired.clone();
    let mut y = match &list {
        None if model.setup != Setup::Done => only(kit, at, not_yet(l)),
        None => only(kit, at, t(l, "Reading…", "Leyendo…")),
        Some(Err(error)) => only(kit, at, &says::sentence(&says::reason(l, error))),
        Some(Ok(list)) if list.is_empty() => {
            let text = t(
                l,
                "No headset is paired yet. The first one to connect will appear here.",
                "Aún no hay ningún visor emparejado. El primero que se conecte aparecerá aquí.",
            );
            only(kit, at, text)
        }
        Some(Ok(list)) => kit.group(at, |kit, inside| {
            let here = model.daemon().and_then(|s| s.headset.clone());
            let mut y = inside.y;
            for (i, headset) in list.iter().enumerate() {
                if i > 0 {
                    kit.hair(inside.x, y, inside.w);
                }
                let mut row = Rect::new(inside.x, y, inside.w, 62.0);
                y = row.bottom();
                let what = Forget::One(headset.id.clone());
                let sure = model.armed(&what, now);
                let label = if sure {
                    t(l, "Yes, forget", "Sí, olvidar")
                } else {
                    t(l, "Forget", "Olvidar")
                };
                let w = kit.button_width(label);
                let place = row.take_right(w);
                let place = Rect::new(place.x, row.y + 12.0, w, BUTTON);
                let kind = if sure { Button::Sure } else { Button::Quiet };
                if kit.button(&format!("forget-{}", headset.id), place, label, kind, true) {
                    let action = Action::Forget(headset.id.clone());
                    ask(model, what, sure, action, now, actions);
                }
                row.take_right(12.0);
                let name = if headset.name.is_empty() {
                    t(l, "Headset without a name", "Visor sin nombre")
                } else {
                    &headset.name
                };
                let line = Rect::new(row.x, row.y + 11.0, row.w, BODY.line);
                kit.line(line, 0.0, name, BODY, kit.inks.ink);
                let (note, ink) = if here.as_deref() == Some(headset.name.as_str()) {
                    (t(l, "Connected now", "Conectado ahora"), kit.inks.blue)
                } else {
                    (
                        t(l, "Connects without a code", "Se conecta sin código"),
                        kit.inks.dim,
                    )
                };
                let line = Rect::new(row.x, line.bottom(), row.w, SMALL.line);
                kit.line(line, 0.0, note, SMALL, ink);
            }
            y
        }),
    };
    y += GAP;
    let pc = model
        .daemon()
        .and_then(|s| s.ready.as_ref())
        .and_then(|r| r.name.clone())
        .unwrap_or_else(|| t(l, "this PC", "este PC").to_owned());
    let text = t(
        l,
        "Put it on, open SnailXR and choose {pc}. A four-digit code will appear here to type there.",
        "Póntelo, abre SnailXR y elige {pc}. Aquí aparecerá un código de cuatro cifras para escribirlo allí.",
    );
    let text = says::fill(text, &[("pc", &pc)]);
    y = kit.group(at.from(y), |kit, inside| {
        let line = Rect::new(inside.x, inside.y + 12.0, inside.w, BODY.line);
        let name = t(l, "Add another", "Añadir otro");
        kit.line(line, 0.0, name, BODY, kit.inks.ink);
        let under = inside.from(line.bottom() + 2.0);
        under.y + kit.words(under, 0.0, &text, SMALL, kit.inks.dim) + 13.0
    });
    if matches!(&list, Some(Ok(list)) if list.len() > 1) {
        let sure = model.armed(&Forget::All, now);
        let (label, kind) = if sure {
            (
                t(l, "Yes, forget them all", "Sí, olvidar todos"),
                Button::Sure,
            )
        } else {
            (t(l, "Forget them all", "Olvidar todos"), Button::Quiet)
        };
        let button = Rect::new(at.x, y + GAP, at.w, BUTTON);
        if kit.button("forget-all", button, label, kind, true) {
            ask(model, Forget::All, sure, Action::ForgetAll, now, actions);
        }
        y = button.bottom();
    }
    y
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

fn log_bar(
    kit: &mut Kit<'_>,
    model: &mut Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    let label = if model.just_copied(Copied::Log, now) {
        t(l, "Copied", "Copiado")
    } else {
        t(l, "Copy", "Copiar")
    };
    let w = kit.button_width(t(l, "Copied", "Copiado"));
    let button = Rect::new(at.right() - w, at.y, w, SEGMENTS);
    if kit.button("copy-log", button, label, Button::Quiet, true) {
        actions.push(Action::CopyLog);
    }
    let names = [t(l, "All", "Todo"), t(l, "Warnings", "Avisos")];
    let index = usize::from(model.only_warnings);
    let place = Rect::new(at.x, at.y, at.w - w - GAP, SEGMENTS);
    if let Some(i) = kit.select("log-filter", place, &names, Some(index)) {
        model.only_warnings = i == 1;
        kit.rewind("log");
    }
    place.bottom()
}

fn log(kit: &mut Kit<'_>, model: &Model, at: Rect, seen: Rect) -> f32 {
    let l = model.language;
    let only_warnings = model.only_warnings;
    let mut y = at.y + 4.0;
    let mut empty = true;
    for line in model.log.iter() {
        let loud = is_warning(line);
        if only_warnings && !loud {
            continue;
        }
        empty = false;
        let column = Rect::new(at.x + 72.0, y, at.w - 74.0, 0.0);
        let h = kit.height(&line.text, CODE, column.w) + 8.0;
        if y + h >= seen.y && y <= seen.bottom() {
            let i = kit.inks;
            let time = Rect::new(at.x + 4.0, y, 64.0, CODE.line);
            kit.line(time, 0.0, &line.time, CODE, i.dim);
            let ink = if loud { i.warn } else { i.ink };
            kit.words(column, 0.0, &line.text, CODE, ink);
        }
        y += h;
    }
    if empty {
        let text = if only_warnings {
            t(l, "No warnings.", "Ningún aviso.")
        } else {
            t(l, "Nothing yet.", "Aún no hay nada.")
        };
        return only(kit, at, text);
    }
    y
}

// ------------------------------------------------------------------ this PC

/// A card that says what is wrong and has the button that fixes it. Returns whether it was
/// pressed, and its bottom.
fn offer(
    kit: &mut Kit<'_>,
    at: Rect,
    name: &str,
    text: &str,
    label: &str,
    enabled: bool,
) -> (bool, f32) {
    let mut clicked = false;
    let y = kit.group(at, |kit, inside| {
        let words = inside.down(13.0);
        let y = words.y + kit.words(words, 0.0, text, SMALL, kit.inks.ink) + 12.0;
        let button = Rect::new(inside.x, y, inside.w, BUTTON);
        clicked = kit.button(name, button, label, Button::Go, enabled);
        button.bottom() + 14.0
    });
    (clicked, y)
}

/// A row with a name and a longer note, and nothing to press.
fn told(kit: &mut Kit<'_>, at: Rect, name: &str, note: &str) -> f32 {
    let line = Rect::new(at.x, at.y + 11.0, at.w, BODY.line);
    kit.line(line, 0.0, name, BODY, kit.inks.ink);
    let under = at.from(line.bottom());
    under.y + kit.words(under, 0.0, note, SMALL, kit.inks.dim) + 11.0
}

/// "Start with the PC": the switch, how it is done here, and what stands in the way.
fn autostart(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    use snail_hub_core::autostart::Method;
    let l = model.language;
    let Some(status) = model.autostart.clone() else {
        return at.y;
    };
    let name = t(l, "Start with the PC", "Iniciar con el PC");
    if status.method == Method::Manual {
        // Nothing the app can set up: the line to add is in its own card, below.
        let note = t(
            l,
            "This desktop starts nothing by itself.",
            "Este escritorio no inicia nada por sí solo.",
        );
        return told(kit, at, name, note);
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
                "When you log in, as a user service.",
                "Al entrar, como servicio de usuario.",
            ),
            _ => t(l, "When you log in.", "Al entrar en tu sesión."),
        }
    };
    if !status.installed || status.foreign {
        return told(kit, at, name, note);
    }
    let (clicked, y) = flips(kit, "autostart", at, name, note, status.enabled);
    if clicked {
        if let Some(shown) = model.autostart.as_mut() {
            shown.enabled = !status.enabled;
        }
        actions.push(Action::Autostart(!status.enabled));
    }
    y
}

/// What to do about starting with the PC, when the switch is not enough.
fn autostart_help(
    kit: &mut Kit<'_>,
    model: &Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    use snail_hub_core::autostart::Method;
    let l = model.language;
    let Some(status) = &model.autostart else {
        return at.y;
    };
    if status.method == Method::Manual {
        let mut text = t(
            l,
            "To start with the PC, add to your configuration:",
            "Para iniciar con el PC, añade a tu configuración:",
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
        let label = if model.just_copied(Copied::Autostart, now) {
            t(l, "Copied", "Copiada")
        } else {
            t(l, "Copy the line", "Copiar la línea")
        };
        let (clicked, y) = offer(kit, at, "copy-autostart", &text, label, true);
        if let Some(first) = status.manual.first().filter(|_| clicked) {
            actions.push(Action::CopyAutostart(first.line.clone()));
        }
        return y + GAP;
    }
    if status.conflicts.is_empty() {
        return at.y;
    }
    let text = t(
        l,
        "The older install also starts a server at login: two would fight for the same port.",
        "La instalación anterior también inicia un servidor al entrar: dos pelearían por el mismo puerto.",
    );
    let label = t(l, "Turn it off", "Desactivarla");
    let (clicked, y) = offer(kit, at, "autostart-fix", text, label, true);
    if clicked {
        actions.push(Action::AutostartFix);
    }
    y + GAP
}

/// The OBS source: what OBS this PC has, and the button that installs the plugin in it.
fn obs_plugin(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    let l = model.language;
    let Some(status) = model.obs.as_ref() else {
        return at.y;
    };
    let busy = model.obs_busy;
    let name = t(l, "OBS plugin", "Plugin de OBS");
    let missing = if !status.obs_found() {
        Some(t(
            l,
            "OBS Studio is not installed. Install it to stream the headset's view.",
            "OBS Studio no está instalado. Instálalo para transmitir la vista del visor.",
        ))
    } else if status.source.is_none() {
        Some(t(
            l,
            "This build of SnailXR does not carry the OBS plugin.",
            "Esta versión de SnailXR no trae el plugin de OBS.",
        ))
    } else {
        None
    };
    if let Some(text) = missing {
        return kit.group(at, |kit, inside| told(kit, inside, name, text)) + GAP;
    }
    if !status.installed() || status.stale() {
        let (text, label) = if status.installed() {
            (
                t(
                    l,
                    "The OBS plugin is older than this SnailXR, or missing in one of your OBS.",
                    "El plugin de OBS es más antiguo que este SnailXR, o falta en uno de tus OBS.",
                ),
                t(l, "Update", "Actualizar"),
            )
        } else {
            (
                t(
                    l,
                    "Shows the headset's steady view in OBS as the source «SnailXR (VR view)», and VRChat's Spout camera as «VRChat camera (SnailXR)», with no launch options.",
                    "Muestra en OBS la vista estable del visor como la fuente «SnailXR (vista VR)» y la cámara Spout de VRChat como «Cámara de VRChat (SnailXR)», sin parámetros de lanzamiento.",
                ),
                t(l, "Install OBS plugin", "Instalar plugin de OBS"),
            )
        };
        let label = if busy {
            t(l, "Installing…", "Instalando…")
        } else {
            label
        };
        let (clicked, y) = offer(kit, at, "obs-install", text, label, !busy);
        if clicked {
            actions.push(Action::ObsPlugin(true));
        }
        return y + GAP;
    }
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
    } else if model.setting("mirror").is_some() {
        t(
            l,
            " In OBS, add «SnailXR (VR view)» and turn on «OBS mirror» below (or in the headset: Settings → OBS).",
            " En OBS, añade «SnailXR (vista VR)» y activa «Espejo para OBS» abajo (o en el visor: Ajustes → OBS).",
        )
    } else {
        t(
            l,
            " In OBS, add «SnailXR (VR view)» and turn on «OBS mirror» in the headset (Settings → OBS).",
            " En OBS, añade «SnailXR (vista VR)» y activa «Espejo para OBS» en el visor (Ajustes → OBS).",
        )
    };
    let camera = &status.camera;
    let camera = match &camera.bridge {
        None => t(
            l,
            " «VRChat camera (SnailXR)» needs snail-spout-bridge and snail-spout-helper.exe (not included in this build).",
            " «Cámara de VRChat (SnailXR)» necesita snail-spout-bridge y snail-spout-helper.exe (no incluidos en esta versión).",
        ),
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
    let text = format!("{place}{then}{camera}");
    let has_mirror = model.setting("mirror").is_some();
    let mirror_on = is_on(model, "mirror");
    let mut toggled_mirror = false;
    let bottom = kit.group(at, |kit, inside| {
        let label = t(l, "Remove", "Quitar");
        let w = kit.button_width(label);
        let button = Rect::new(inside.right() - w, inside.y + 12.0, w, BUTTON);
        if kit.button("obs-remove", button, label, Button::Quiet, !busy) {
            actions.push(Action::ObsPlugin(false));
        }
        let line = Rect::new(inside.x, button.y, inside.w - w - 12.0, BUTTON);
        kit.line(line, 0.0, name, BODY, kit.inks.ink);
        let under = inside.from(button.bottom() + 4.0);
        let y = under.y + kit.words(under, 0.0, &text, SMALL, kit.inks.dim) + 13.0;
        if has_mirror {
            kit.hair(inside.x, y, inside.w);
            let m_label = t(l, "OBS mirror", "Espejo para OBS");
            let m_note = t(
                l,
                "Opens spectator.sock for «SnailXR (VR view)» while a VR game runs.",
                "Abre spectator.sock para «SnailXR (vista VR)» mientras corre un juego VR.",
            );
            let (clicked, y) = flips(kit, "mirror", inside.from(y), m_label, m_note, mirror_on);
            toggled_mirror = clicked;
            y
        } else {
            y
        }
    });
    if toggled_mirror {
        flip(model, "mirror", actions);
    }
    bottom + GAP
}

/// Name, address and monitor: what one needs to find this PC from the headset.
fn fact_rows(model: &Model) -> Vec<(&'static str, String)> {
    let l = model.language;
    let status = model.daemon();
    let ready = status.and_then(|s| s.ready.as_ref());
    let name = ready.and_then(|r| r.name.clone());
    let address = ready
        .and_then(|r| r.ip.clone())
        .or_else(|| model.report.as_ref()?.lan.as_ref()?.address.clone());
    let capture_method = model.capture_method();
    let monitor = status.and_then(|s| {
        if let Some(desktop) = s.desktop.as_ref() {
            if let Some(output) = desktop.output.as_ref().or(desktop.outputs.first()) {
                return Some(output.clone());
            }
        }
        if s.state == "degraded" && capture_method != Some(CaptureMethod::PortalPipeWire) {
            let why = if model.capture_denied() {
                t(l, "No permission", "Sin permiso")
            } else {
                t(l, "Not available", "No disponible")
            };
            return Some(why.to_owned());
        }
        None
    });
    let capture_row = capture_method
        .filter(|&m| m != CaptureMethod::None)
        .map(|m| says::capture_method_value(l, m).to_owned());
    [
        (t(l, "Name", "Nombre"), name),
        (t(l, "Address", "Dirección"), address),
        (t(l, "Monitor in VR", "Monitor en VR"), monitor),
        (says::capture_method_label(l), capture_row),
    ]
    .into_iter()
    .filter_map(|(name, value)| Some((name, value?)))
    .collect()
}

fn draw_fact_rows(kit: &mut Kit<'_>, rows: &[(&str, String)], inside: Rect, mut y: f32) -> f32 {
    for (i, (name, value)) in rows.iter().enumerate() {
        if i > 0 {
            kit.hair(inside.x, y, inside.w);
        }
        let row = Rect::new(inside.x, y, inside.w, 40.0);
        let used = kit.line(row, 0.0, name, BODY, kit.inks.ink);
        let rest = Rect::new(row.x + used + 14.0, y, row.w - used - 14.0, row.h);
        kit.line(rest, 1.0, value, BODY.tabular(), kit.inks.dim);
        y = row.bottom();
    }
    y
}

fn pc(
    kit: &mut Kit<'_>,
    model: &mut Model,
    at: Rect,
    now: Instant,
    actions: &mut Vec<Action>,
) -> f32 {
    let l = model.language;
    // The app itself.
    let mut y = kit.group(at, |kit, inside| {
        let y = autostart(kit, model, inside, actions);
        if y > inside.y {
            kit.hair(inside.x, y, inside.w);
        }
        let name = t(l, "Keep running when closed", "Mantener activo al cerrar");
        let note = t(
            l,
            "Quitting the app leaves the server on.",
            "Al salir de la app, el servidor sigue.",
        );
        let on = model.background_on_close;
        let (clicked, y) = flips(kit, "background", inside.from(y), name, note, on);
        if clicked {
            model.background_on_close = !on;
            actions.push(Action::SaveSettings);
        }
        y
    }) + GAP;
    y = autostart_help(kit, model, at.from(y), now, actions);
    y = kit.group(at.from(y), |kit, inside| {
        let place = |y: f32| Rect::new(inside.x, y, inside.w, SEGMENTS);
        let names = [
            t(l, "Automatic", "Automático"),
            t(l, "Light", "Claro"),
            t(l, "Dark", "Oscuro"),
        ];
        let index = Theme::ALL.iter().position(|&theme| theme == model.theme);
        let row = place(named(kit, inside, t(l, "Appearance", "Apariencia"), ""));
        if let Some(i) = kit.select("theme", row, &names, index) {
            model.theme = Theme::ALL[i];
            actions.push(Action::SaveSettings);
        }
        let y = row.bottom() + 14.0;
        kit.hair(inside.x, y, inside.w);
        let row = Rect::new(inside.x, y, inside.w, 50.0);
        let name = t(l, "Language", "Idioma");
        if kit.opens("language", row, Icon::Globe, name, l.native_name()) {
            model.page = Page::Language;
        }
        row.bottom()
    }) + GAP;

    // This PC: what needs attention first.
    if model.taken() {
        let text = t(
            l,
            "Steam VR games open with another program.",
            "Los juegos de VR de Steam se abren con otro programa.",
        );
        let label = t(l, "Use SnailXR", "Usar SnailXR");
        let (clicked, bottom) = offer(kit, at.from(y), "register", text, label, true);
        if clicked {
            actions.push(Action::Register);
        }
        y = bottom + GAP;
    }
    let report = model.report.clone();
    let fixable = report
        .as_ref()
        .is_some_and(|r| selection_for(r) != Selection::default());
    if model.setup == Setup::Done && fixable {
        let text = match &model.script {
            Some(Err(error)) => says::sentence(&says::reason(l, error)),
            _ => t(
                l,
                "One command, run once, gives the missing permissions.",
                "Una sola orden, una sola vez, da los permisos que faltan.",
            )
            .to_owned(),
        };
        let label = t(l, "See the command", "Ver la orden");
        let ready = matches!(model.script, Some(Ok(_)));
        let (clicked, bottom) = offer(kit, at.from(y), "see-script", &text, label, ready);
        model.reading_script |= clicked;
        y = bottom + GAP;
    }
    y = checks_and_facts(kit, model, at.from(y)) + GAP;
    y = roblox_vr(kit, model, at.from(y), actions);
    y = obs_plugin(kit, model, at.from(y), actions);

    let mut row = Rect::new(at.x, y, at.w, BUTTON);
    let half = row.take_left((row.w - 8.0) * 0.5);
    row.take_left(8.0);
    let label = t(l, "Check again", "Comprobar");
    if kit.button("recheck", half, label, Button::Quiet, true) {
        model.report = None;
        actions.push(Action::Recheck);
    }
    let label = if model.just_copied(Copied::Report, now) {
        t(l, "Copied", "Copiado")
    } else {
        t(l, "Copy report", "Copiar informe")
    };
    if kit.button("copy-report", row, label, Button::Quiet, true) {
        actions.push(Action::CopyReport);
    }
    let quit = Rect::new(at.x, row.bottom() + 8.0, at.w, BUTTON);
    let label = t(l, "Quit and stop the server", "Salir y detener el servidor");
    if kit.button("quit", quit, label, Button::Sure, !model.leaving) {
        // The first page says what is going on until the panel goes.
        model.leaving = true;
        model.page = Page::Home;
        actions.push(Action::QuitAndStop);
    }
    quit.bottom()
}

/// Every language by its own name, after that of the desktop.
fn languages(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    let l = model.language;
    // It opens with the chosen one in sight.
    let opening = !kit.scrolled("languages");
    let automatic = t(l, "Automatic", "Automático");
    let row = |inside: Rect, y: f32| Rect::new(inside.x, y, inside.w, 42.0);
    let mut chosen = None;
    let y = kit.group(at, |kit, inside| {
        let note = model.desktop_language.native_name();
        let place = row(inside, inside.y);
        if kit.option("language-auto", place, automatic, note, model.language_auto) {
            chosen = Some((model.desktop_language, true));
        }
        place.bottom()
    }) + GAP;
    let y = kit.group(at.from(y), |kit, inside| {
        let mut y = inside.y;
        for (i, one) in Language::ALL.into_iter().enumerate() {
            if i > 0 {
                kit.hair(inside.x, y, inside.w);
            }
            let place = row(inside, y);
            y = place.bottom();
            let on = !model.language_auto && one == l;
            let name = format!("language-{}", one.code());
            if kit.option(&name, place, one.native_name(), "", on) {
                chosen = Some((one, false));
            }
            if on && opening {
                kit.bring(place);
            }
        }
        y
    });
    if let Some((language, auto)) = chosen {
        model.language = language;
        model.language_auto = auto;
        actions.push(Action::SaveSettings);
    }
    y
}

/// Optional Roblox VR companion bridge: one-click setup and launch right from SnailXR Server.
fn roblox_vr(kit: &mut Kit<'_>, model: &mut Model, at: Rect, actions: &mut Vec<Action>) -> f32 {
    use snail_hub_core::roblox_vr::SetupStage;
    let l = model.language;
    let Some(status) = model.roblox.as_ref() else {
        return at.y;
    };
    let name = "Roblox VR";
    let busy = model.roblox_busy;

    if let Some(stage) = model.roblox_stage {
        let text = match stage {
            SetupStage::Downloading => t(
                l,
                "Downloading the Roblox VR bridge.",
                "Descargando el puente de Roblox VR.",
            ),
            SetupStage::InstallingBridge => t(
                l,
                "Verifying and installing files.",
                "Verificando e instalando archivos.",
            ),
            SetupStage::PreparingRoblox => t(
                l,
                "Downloading and verifying Roblox VR (takes about a minute; Roblox will briefly open and close twice while verifying).",
                "Descargando y verificando Roblox VR (tarda un minuto; Roblox se abrirá y cerrará dos veces mientras se verifica).",
            ),
        };
        let label = t(l, "Preparing…", "Preparando…");
        let bottom = kit.group(at, |kit, inside| {
            let y = told(kit, inside, name, text);
            let button = Rect::new(inside.x, y, inside.w, BUTTON);
            let _ = kit.button("roblox-setup", button, label, Button::Go, false);
            button.bottom() + 14.0
        });
        return bottom + GAP;
    }

    if status.ready() {
        let ver = status
            .active_payload
            .as_ref()
            .map(|p| p.version_name.as_str())
            .filter(|v| !v.is_empty());
        let needs_update = status.needs_update();
        let text = if needs_update {
            t(
                l,
                "An update is available for Roblox or the SnailXR bridge. Click Update to stay current.",
                "Hay una actualización disponible para Roblox o el puente de SnailXR. Pulsa Actualizar para dejarlo al día.",
            )
            .to_owned()
        } else {
            match (l, ver) {
                (Language::Spanish, Some(v)) => format!(
                    "Roblox {v} listo en VR, con micrófono del visor y teclado flotante. También aparece en el lanzador de tus gafas."
                ),
                (Language::Spanish, None) => {
                    "Listo en VR, con micrófono del visor y teclado flotante. También aparece en el lanzador de tus gafas."
                        .to_owned()
                }
                (Language::English, Some(v)) => format!(
                    "Roblox {v} is ready in VR, with headset mic and floating keyboard. It also appears in the headset launcher."
                ),
                (Language::English, None) => {
                    "Ready in VR, with headset mic and floating keyboard. It also appears in the headset launcher."
                        .to_owned()
                }
            }
        };
        let bottom = kit.group(at, |kit, inside| {
            let header_bottom = if status.removable {
                let rm = t(l, "Remove", "Quitar");
                let w = kit.button_width(rm);
                let button = Rect::new(inside.right() - w, inside.y + 12.0, w, BUTTON);
                if kit.button("roblox-remove", button, rm, Button::Quiet, !busy) {
                    actions.push(Action::UninstallRobloxVr);
                }
                let line = Rect::new(inside.x, button.y, inside.w - w - 12.0, BUTTON);
                kit.line(line, 0.0, name, BODY, kit.inks.ink);
                button.bottom() + 4.0
            } else {
                let line = Rect::new(inside.x, inside.y + 12.0, inside.w, 22.0);
                kit.line(line, 0.0, name, BODY, kit.inks.ink);
                line.bottom() + 4.0
            };
            let under = inside.from(header_bottom);
            let y = under.y + kit.words(under, 0.0, &text, SMALL, kit.inks.dim) + 12.0;
            let launch_label = if busy {
                t(l, "Launching…", "Abriendo…")
            } else {
                t(l, "Launch Roblox VR", "Abrir Roblox VR")
            };
            if needs_update {
                let mut row = Rect::new(inside.x, y, inside.w, BUTTON);
                let left = row.take_left((row.w - 8.0) * 0.5);
                row.take_left(8.0);
                let up_label = t(l, "Update", "Actualizar");
                if kit.button("roblox-setup", left, up_label, Button::Go, !busy) {
                    actions.push(Action::SetupRobloxVr);
                }
                if kit.button("roblox-launch", row, launch_label, Button::Quiet, !busy) {
                    actions.push(Action::LaunchRobloxVr);
                }
                row.bottom() + 14.0
            } else {
                let button = Rect::new(inside.x, y, inside.w, BUTTON);
                if kit.button("roblox-launch", button, launch_label, Button::Go, !busy) {
                    actions.push(Action::LaunchRobloxVr);
                }
                button.bottom() + 14.0
            }
        });
        return bottom + GAP;
    }

    if status.can_setup() {
        let (text, label) = if status.installed() {
            (
                t(
                    l,
                    "Click below to finish preparing Roblox VR automatically (downloads the verified Roblox build if needed).",
                    "Pulsa abajo para terminar de preparar Roblox VR automáticamente (descarga la versión verificada de Roblox si hace falta).",
                ),
                t(l, "Set up Roblox VR", "Preparar Roblox VR"),
            )
        } else {
            (
                t(
                    l,
                    "Play Roblox in VR with headset mic and floating keyboard. Click below to download and set up Roblox VR automatically.",
                    "Juega Roblox en VR con micrófono del visor y teclado flotante. Pulsa abajo para descargar y preparar Roblox VR automáticamente.",
                ),
                t(l, "Install Roblox VR", "Instalar Roblox VR"),
            )
        };
        let label = if busy {
            t(l, "Preparing…", "Preparando…")
        } else {
            label
        };
        let bottom = kit.group(at, |kit, inside| {
            let y = told(kit, inside, name, text);
            let button = Rect::new(inside.x, y, inside.w, BUTTON);
            if kit.button("roblox-setup", button, label, Button::Go, !busy) {
                actions.push(Action::SetupRobloxVr);
            }
            button.bottom() + 14.0
        });
        return bottom + GAP;
    }

    let text = if !status.bwrap_found {
        t(
            l,
            "Install bubblewrap (bwrap) to enable the isolated Roblox VR sandbox.",
            "Instala bubblewrap (bwrap) para aislar Roblox VR de forma segura.",
        )
    } else if !status.python3_found {
        t(
            l,
            "Install python3 to set up and launch Roblox VR.",
            "Instala python3 para preparar y abrir Roblox VR.",
        )
    } else if !status.openxr_ready {
        t(
            l,
            "SnailXR's native OpenXR runtime is missing. Reinstall SnailXR first.",
            "Falta el runtime OpenXR nativo de SnailXR. Reinstala SnailXR primero.",
        )
    } else {
        t(
            l,
            "Install curl and tar to download Roblox VR automatically.",
            "Instala curl y tar para descargar Roblox VR automáticamente.",
        )
    };
    kit.group(at, |kit, inside| told(kit, inside, name, text)) + GAP
}

fn draw_check_rows(
    kit: &mut Kit<'_>,
    l: Language,
    rows: &[&snail_hub_core::preflight::Check],
    inside: Rect,
    mut y: f32,
    badge_alpha: f32,
) -> f32 {
    for (i, check) in rows.iter().enumerate() {
        if i > 0 {
            kit.hair(inside.x + 36.0, y, inside.w - 36.0);
        }
        let (icon, back) = match check.status {
            Status::Ok | Status::Note => (Icon::Check, kit.inks.good),
            Status::Warn => (Icon::Alert, kit.inks.orange),
            Status::Fail => (Icon::Alert, kit.inks.bad),
        };
        let (name, text) = says::check(l, check);
        let column = Rect::new(inside.x + 36.0, y, inside.w - 36.0, 0.0);
        let bottom = told(kit, column, &name, &text);
        let mark = Rect::new(
            inside.x,
            (y + (bottom - y) * 0.5 - 12.0).round(),
            24.0,
            24.0,
        );
        kit.plate(mark, 12.0, Finish::Fill(back), badge_alpha);
        kit.icon(icon, 16.0, mark.center(), Color::WHITE);
        y = bottom;
    }
    y
}

fn checks_and_facts(kit: &mut Kit<'_>, model: &mut Model, at: Rect) -> f32 {
    let l = model.language;
    let facts = fact_rows(model);
    let Some(report) = &model.report else {
        return kit.soft_group(at, 0.58, |kit, inside| {
            let line = Rect::new(inside.x, inside.y + 12.0, inside.w, 22.0);
            kit.line(
                line,
                0.0,
                t(l, "Checking…", "Comprobando…"),
                BODY,
                kit.inks.dim,
            );
            line.bottom() + 12.0
        });
    };

    let mut issues: Vec<_> = report
        .checks
        .iter()
        .filter(|c| {
            says::worth_showing(model, c) && matches!(c.status, Status::Fail | Status::Warn)
        })
        .collect();
    issues.sort_by_key(|c| match c.status {
        Status::Fail => 0,
        _ => 1,
    });
    let ok_checks: Vec<_> = report
        .checks
        .iter()
        .filter(|c| says::worth_showing(model, c) && matches!(c.status, Status::Ok | Status::Note))
        .collect();

    let mut y = at.y;
    if !issues.is_empty() {
        y = kit.group(at.from(y), |kit, inside| {
            draw_check_rows(kit, l, &issues, inside, inside.y, 1.0)
        }) + GAP;
    }

    if ok_checks.is_empty() && facts.is_empty() {
        return (y - GAP).max(at.y);
    }

    let quick_ip = model
        .daemon()
        .and_then(|s| s.ready.as_ref())
        .and_then(|r| r.ip.as_deref())
        .or_else(|| report.lan.as_ref().and_then(|lan| lan.address.as_deref()))
        .map(str::to_owned);
    let ok_count = ok_checks.len();
    let has_facts = !facts.is_empty();
    let open = model.show_pc_checks;
    let summary = if open {
        String::new()
    } else {
        match (l, ok_count > 0, has_facts) {
            (Language::Spanish, true, true) => format!("{ok_count} bien · info"),
            (Language::Spanish, true, false) => format!("{ok_count} bien"),
            (Language::Spanish, false, true) => "Info del PC".to_owned(),
            (Language::English, true, true) => format!("{ok_count} ok · info"),
            (Language::English, true, false) => format!("{ok_count} ok"),
            (Language::English, false, true) => "PC info".to_owned(),
            (_, false, false) => String::new(),
        }
    };
    let bar_label = if open {
        t(l, "Show less", "Ver menos")
    } else {
        t(l, "Show more", "Ver más")
    };
    let mut toggled = false;

    let bottom = kit.soft_group(at.from(y), 0.56, |kit, inside| {
        let mut cy = inside.y + 11.0;
        if issues.is_empty() {
            let row = Rect::new(inside.x, cy, inside.w, 24.0);
            let mark = Rect::new(inside.x, row.y + 2.0, 20.0, 20.0);
            kit.plate(mark, 10.0, Finish::Fill(kit.inks.good), 0.80);
            kit.icon(Icon::Check, 13.0, mark.center(), Color::WHITE);
            let ip_w = quick_ip
                .as_deref()
                .map_or(0.0, |ip| kit.width(ip, SMALL.tabular()) + 10.0);
            let title_rect = Rect::new(
                inside.x + 28.0,
                row.y,
                (inside.w - 28.0 - ip_w).max(0.0),
                row.h,
            );
            kit.entering(0.88, Point::new(0.0, 0.0), |kit| {
                kit.line(
                    title_rect,
                    0.0,
                    t(l, "All checks passed", "Todo en orden"),
                    BODY,
                    kit.inks.ink,
                );
                if let Some(ip) = quick_ip.as_deref() {
                    let ip_rect = Rect::new(inside.right() - ip_w, row.y, ip_w, row.h);
                    kit.line(ip_rect, 1.0, ip, SMALL.tabular(), kit.inks.dim);
                }
            });
            cy = row.bottom() + 8.0;
        }

        if open {
            if issues.is_empty() {
                kit.hair(inside.x, cy, inside.w);
                cy += 2.0;
            }
            kit.entering(0.86, Point::new(0.0, 0.0), |kit| {
                if !ok_checks.is_empty() {
                    cy = draw_check_rows(kit, l, &ok_checks, inside, cy, 0.82);
                }
                if !facts.is_empty() {
                    if !ok_checks.is_empty() {
                        kit.hair(inside.x, cy, inside.w);
                    }
                    cy = draw_fact_rows(kit, &facts, inside, cy);
                }
            });
            cy += 4.0;
        }

        let bar = Rect::new(inside.x, cy, inside.w, 28.0);
        if kit.more_bar("pc-checks-more", bar, bar_label, &summary, open) {
            toggled = true;
        }
        bar.bottom() + 10.0
    });

    if toggled {
        model.show_pc_checks = !model.show_pc_checks;
    }
    bottom
}

// ------------------------------------------------------------------ messages

/// What the last action did, for a few seconds at the foot of the panel.
pub fn notice(kit: &mut Kit<'_>, model: &Model, panel: Rect, now: Instant) {
    let shown = kit.follow(
        id("notice"),
        f32::from(u8::from(model.current_notice(now).is_some())),
        3.3,
        1.0,
    );
    let Some(notice) = model.notice.as_ref().filter(|_| shown > 0.004) else {
        return;
    };
    let text = says::reason(model.language, &notice.text);
    let style = SMALL.bold();
    let w = (kit.width(&text, style) + 36.0).min(panel.w - 28.0);
    let h = kit.height(&text, style, w - 36.0) + 18.0;
    let x = panel.x + (panel.w - w) * 0.5;
    let card = Rect::new(x, panel.bottom() - 14.0 - h, w, h);
    let i = kit.inks;
    let (back, ink) = if notice.ok {
        (i.ink, i.panel[0])
    } else {
        (i.bad, i.on_bad)
    };
    // It comes from the edge it is at, and goes back there.
    kit.entering(shown, Point::new(0.0, (1.0 - shown) * 14.0), |kit| {
        let radius = 18.0_f32.min(h * 0.5);
        let under = card.translate(0.0, 3.0);
        kit.plate(under, radius, Finish::Shadow(i.shadow, 12.0), 1.0);
        kit.plate(card, radius, Finish::Fill(back), 1.0);
        let at = Rect::new(card.x + 18.0, card.y + 9.0, w - 36.0, 0.0);
        kit.words(at, 0.5, &text, style, ink);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_second_has_every_frame_once_and_the_made_ones_spread_out() {
        for (game, ssw, repeated) in [(70, 2, 0), (36, 36, 0), (58, 10, 4), (0, 0, 72), (0, 0, 0)] {
            let all = makers(Frames {
                game,
                ssw,
                repeated,
            });
            let count = |maker| all.iter().filter(|&&m| m == maker).count() as u32;
            assert_eq!(
                (count(Maker::Game), count(Maker::Ssw), count(Maker::Nobody)),
                (game, ssw, repeated)
            );
        }
        for rest in 0..=72 {
            for repeated in 0..=rest {
                let frames = Frames {
                    game: 72 - rest,
                    ssw: rest - repeated,
                    repeated,
                };
                let ssw = makers(frames).iter().filter(|&&m| m == Maker::Ssw).count();
                assert_eq!(ssw as u32, frames.ssw, "{frames:?}");
            }
        }
        let half = makers(Frames {
            game: 36,
            ssw: 36,
            repeated: 0,
        });
        assert!(
            half.windows(2).all(|pair| pair[0] != pair[1]),
            "one and one"
        );
    }
}
