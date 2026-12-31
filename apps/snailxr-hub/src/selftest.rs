//! `snailxr-hub --selftest`: draws every page in English and Spanish and both looks, and the first
//! page in every state, without a display. It checks that something was drawn and says how long the
//! slowest frame took; with `--dir D` it writes the pictures, over a flat desktop, and `--gpu`
//! draws them with OpenGL exactly as the window does.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snail_hub_core::daemon::DaemonStatus;
use snail_hub_core::preflight::Status;
use snail_ui::{Canvas, Language};

use crate::gl_context::Headless;
use crate::gpu::Painter;
use crate::kit::Input;
use crate::look::Theme;
use crate::model::{Model, Page, Setup};
use crate::scene::Scene;
use crate::stage::{Stage, View, MOST};
use crate::worker::Update;
use crate::{samples, soft};

/// The desktop behind the pictures of a light and of a dark panel.
const DESK: [[u8; 3]; 2] = [[0xB9, 0xC4, 0xD6], [0x3A, 0x44, 0x58]];

/// The window at `factor` physical pixels per logical one, with room for `most` of panel.
pub fn view(factor: f32, most: f32, plain: bool) -> View {
    let (w, h) = View::wanted(plain, most);
    View {
        width: (w * factor) as u32,
        height: (h * factor) as u32,
        factor,
        plain,
    }
}

/// Draws scenes of some size and gives back RGBA rows.
enum Press {
    Cpu,
    // Field order is drop order: `Painter` must drop before `Headless` while the context is current.
    Gpu(Option<((u32, u32), Box<Painter>, Headless)>),
}

impl Press {
    fn print(
        &mut self,
        scene: &Scene,
        stage: &mut Stage,
        size: (u32, u32),
    ) -> Result<(Vec<u8>, Duration), String> {
        let (w, h) = size;
        match self {
            Self::Cpu => {
                let mut canvas = Canvas::new(w, h);
                let started = Instant::now();
                soft::draw(scene, &mut stage.glyphs, &mut canvas);
                let took = started.elapsed();
                Ok((canvas.as_bytes().to_vec(), took))
            }
            Self::Gpu(open) => {
                if open.as_ref().is_none_or(|(have, ..)| *have != size) {
                    *open = None;
                    let (context, gl) = Headless::new(w, h)?;
                    *open = Some((size, Box::new(Painter::new(gl)?), context));
                }
                let Some((_, painter, _)) = open else {
                    return Err("no OpenGL".into());
                };
                // Once to upload the texts, once to time.
                painter.draw(scene, &mut stage.glyphs, w, h);
                painter.finish();
                let started = Instant::now();
                painter.draw(scene, &mut stage.glyphs, w, h);
                painter.finish();
                let took = started.elapsed();
                Ok((painter.read(w, h), took))
            }
        }
    }
}

/// A model with everything known, in `status`.
pub fn model(language: Language, theme: Theme, page: Page, status: DaemonStatus) -> Model {
    let now = Instant::now();
    let mut model = Model::new(language, theme, true);
    model.page = page;
    let mut settings = samples::settings("auto");
    settings.live = matches!(status.state.as_str(), "running" | "degraded");
    for update in [
        Update::Status(Box::new(status), now),
        Update::Log(samples::log()),
        Update::Paired(Ok(samples::paired())),
        Update::Settings(Ok(settings)),
        Update::Report(Box::new(samples::report())),
        Update::Autostart(Box::new(samples::autostart(false))),
        Update::ObsPlugin(Box::new(samples::obs(false))),
        Update::RobloxVr(Box::new(samples::roblox(false))),
        Update::Script(Some(Ok(samples::script()))),
    ] {
        model.apply(update, now);
    }
    model.script_asked = true;
    model
}

/// The frame a person sees at `now`, once everything has stopped moving.
pub fn still(stage: &mut Stage, model: &mut Model, view: View, now: Instant) -> Scene {
    let input = Input::default();
    stage.show();
    for _ in 0..4 {
        stage.settle();
        stage.frame(model, &input, view, 0.016, now);
    }
    stage.settle();
    stage.frame(model, &input, view, 0.0, now).scene
}

struct Shot {
    name: String,
    view: View,
    windowed: bool,
    model: Model,
}

fn shots() -> Vec<Shot> {
    let mut shots = Vec::new();
    let usual = view(1.0, MOST, false);
    let mut add = |name: String, view, model: Model| {
        shots.push(Shot {
            windowed: name.starts_with("window"),
            name,
            view,
            model,
        });
    };
    let es = Language::Spanish;
    let both = [(Theme::Dark, "dark"), (Theme::Light, "light")];
    for (theme, look) in both {
        for language in Language::ALL {
            // The tests check every page of the others: here, the look of each alphabet.
            let written = matches!(language, Language::English | Language::Spanish);
            for page in Page::ALL {
                if !written && !matches!((page, theme), (Page::Home, Theme::Dark)) {
                    continue;
                }
                let status = samples::playing(70.0, 2.0);
                let name = format!("{page:?}-{}-{look}", language.code());
                add(name, usual, model(language, theme, page, status));
            }
        }
        for (name, status) in [
            ("stopped", samples::status("stopped")),
            ("starting", samples::status("starting")),
            ("waiting", samples::waiting()),
            ("pairing", samples::pairing()),
            ("half", samples::playing(36.0, 36.0)),
            ("repeats", samples::playing(64.0, 0.0)),
            ("mixed", samples::playing(58.0, 10.0)),
            ("degraded", samples::degraded()),
            ("failed", samples::failed()),
            ("foreign", samples::foreign()),
        ] {
            let model = model(es, theme, Page::Home, status);
            add(format!("state-{name}-{look}"), usual, model);
        }
        for factor in [1.25, 1.5, 2.0] {
            let model = model(es, theme, Page::Home, samples::playing(58.0, 10.0));
            let name = format!("scale-{factor}-{look}");
            add(name, view(factor, MOST, false), model);
        }
        let status = samples::playing(70.0, 2.0);
        add(
            format!("small-{look}"),
            view(1.0, 420.0, false),
            model(es, theme, Page::Pc, status.clone()),
        );
        for page in [Page::Home, Page::Pc] {
            let model = model(es, theme, page, status.clone());
            add(format!("window-{page:?}-{look}"), usual, model);
        }
        let name = format!("window-plain-{look}");
        add(
            name,
            view(1.0, MOST, true),
            model(es, theme, Page::Home, status),
        );
    }
    let stopped = samples::status("stopped");
    let mut broken = model(es, Theme::Dark, Page::Home, stopped.clone());
    broken.settings = Some(Err("cannot run snail-server: No such file".into()));
    add("settings-error".into(), usual, broken);
    let mut empty = model(es, Theme::Light, Page::Headsets, stopped);
    empty.paired = Some(Ok(Vec::new()));
    add("headsets-empty".into(), usual, empty);
    let mut sure = model(es, Theme::Light, Page::Headsets, samples::waiting());
    sure.forget = Some((
        crate::model::Forget::One("0a1b2c3d4e5f6071".into()),
        Instant::now(),
    ));
    add("headsets-sure".into(), usual, sure);
    let mut reading = model(es, Theme::Dark, Page::Home, samples::degraded());
    reading.reading_script = true;
    add("script".into(), usual, reading);
    for (theme, look) in both {
        let mut told = model(es, theme, Page::Headsets, samples::playing(72.0, 0.0));
        let note = Update::Notice(true, "Headset forgotten".into());
        told.apply(note, Instant::now());
        add(format!("notice-{look}"), usual, told);
    }
    // The first time.
    let error = "bin/snail-server cannot load: libva.so.2; install libva: Arch 'libva'";
    for (name, language, theme, setup) in [
        ("install", es, Theme::Dark, Setup::Missing),
        (
            "install-en",
            Language::English,
            Theme::Light,
            Setup::Missing,
        ),
        ("installing", es, Theme::Dark, Setup::Installing),
        (
            "install-failed",
            es,
            Theme::Light,
            Setup::Failed(error.into()),
        ),
    ] {
        let mut model = Model::new(language, theme, true);
        model.apply(Update::Setup(setup), Instant::now());
        add(name.into(), usual, model);
    }
    for (name, language, theme) in [
        ("permits", es, Theme::Dark),
        ("permits-en", Language::English, Theme::Light),
        ("first-headset", es, Theme::Dark),
    ] {
        let mut model = model(language, theme, Page::Home, samples::waiting());
        model.paired = Some(Ok(Vec::new()));
        model.permits_done = name == "first-headset";
        add(name.into(), usual, model);
    }
    let mut broken = model(es, Theme::Dark, Page::Home, samples::failed());
    let mut line = samples::log()[0].clone();
    line.source = "server".into();
    line.text = "snail-server error: hardware encode open: vaInitialize failed".into();
    broken.apply(Update::Log(vec![line]), Instant::now());
    add("no-encoder".into(), usual, broken);
    let mut taken = model(es, Theme::Dark, Page::Pc, samples::waiting());
    let mut report = samples::report();
    for check in report.checks.iter_mut().filter(|c| c.id == "openvr") {
        check.status = Status::Warn;
    }
    taken.report = Some(report);
    add("taken".into(), usual, taken);
    let mut lost = Model::new(es, Theme::Dark, true);
    lost.apply(
        Update::Lost("the SnailXR Server daemon is not running (connection refused)".into()),
        Instant::now(),
    );
    add("lost".into(), usual, lost);
    shots
}

/// Puts a picture over the desktop: what is see-through shows it, as a compositor would do.
fn over(pixels: &mut [u8], desk: [u8; 3]) {
    for pixel in pixels.as_chunks_mut::<4>().0 {
        let left = 255 - u32::from(pixel[3]);
        for (c, under) in pixel.iter_mut().zip(desk) {
            *c = (u32::from(*c) + (u32::from(under) * left + 127) / 255).min(255) as u8;
        }
    }
}

pub fn run(args: &[String]) -> i32 {
    let mut dir: Option<PathBuf> = None;
    let mut only: Option<String> = None;
    let mut press = Press::Cpu;
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        match arg.as_str() {
            "--dir" => dir = it.next().map(PathBuf::from),
            "--only" => only = it.next().cloned(),
            "--gpu" => press = Press::Gpu(None),
            other => {
                eprintln!("snailxr-hub --selftest: unknown argument {other}");
                return 2;
            }
        }
    }
    if let Some(dir) = &dir {
        if let Err(error) = std::fs::create_dir_all(dir) {
            eprintln!("snailxr-hub --selftest: {}: {error}", dir.display());
            return 1;
        }
    }
    let mut frames = 0;
    let mut slowest = (Duration::ZERO, String::new());
    for mut shot in shots() {
        if only.as_ref().is_some_and(|only| !shot.name.contains(only)) {
            continue;
        }
        let size = (shot.view.width, shot.view.height);
        let printed = Stage::new().and_then(|mut stage| {
            stage.windowed = shot.windowed.then(|| "SnailXR Server".to_owned());
            // The pictures before this one took their time, and these do not last.
            let now = Instant::now();
            if let Some(notice) = &mut shot.model.notice {
                notice.at = now;
            }
            if let Some((_, at)) = &mut shot.model.forget {
                *at = now;
            }
            let scene = still(&mut stage, &mut shot.model, shot.view, now);
            let panel = scene.panel;
            let (pixels, took) = press.print(&scene, &mut stage, size)?;
            Ok((pixels, took, panel))
        });
        let (mut pixels, took, panel) = match printed {
            Ok(printed) => printed,
            Err(error) => {
                eprintln!("snailxr-hub --selftest: {}: {error}", shot.name);
                return 1;
            }
        };
        // Inside the panel, away from its round corners, nothing shows through; at the corner of
        // the window everything does.
        let s = shot.view.scale();
        let solid = panel.inset(12.0);
        let alpha = |x: u32, y: u32| pixels[((y * size.0 + x) * 4 + 3) as usize];
        let clear = ((solid.y * s) as u32..(solid.bottom() * s) as u32)
            .flat_map(|y| ((solid.x * s) as u32..(solid.right() * s) as u32).map(move |x| (x, y)))
            .filter(|&(x, y)| alpha(x, y) != 255)
            .count();
        let corner = alpha(0, 0);
        let first = pixels[((solid.y * s) as u32 * size.0 + (solid.x * s) as u32) as usize * 4];
        let lit = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] == 255 && p[0].abs_diff(first) > 24)
            .count();
        let hollow = if shot.view.plain { 255 } else { 0 };
        if lit < 1_500 || clear > 0 || corner != hollow {
            eprintln!(
                "snailxr-hub --selftest: {}: {lit} pixels drawn, {clear} see-through, corner {corner}",
                shot.name
            );
            return 1;
        }
        over(
            &mut pixels,
            DESK[usize::from(shot.model.theme == Theme::Dark)],
        );
        frames += 1;
        if took > slowest.0 {
            slowest = (took, shot.name.clone());
        }
        if let Some(dir) = &dir {
            write(&dir.join(format!("{}.ppm", shot.name)), &pixels, size);
        }
    }
    println!(
        "selftest ok: {frames} frames, slowest {:?} ({})",
        slowest.0, slowest.1
    );
    0
}

fn write(path: &Path, rgba: &[u8], (w, h): (u32, u32)) {
    let mut out = format!("P6\n{w} {h}\n255\n").into_bytes();
    out.extend(
        rgba.as_chunks::<4>()
            .0
            .iter()
            .flat_map(|p| [p[0], p[1], p[2]]),
    );
    if let Err(error) = std::fs::write(path, out) {
        eprintln!("snailxr-hub --selftest: {}: {error}", path.display());
    }
}
