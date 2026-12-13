//! `snailxr-hub --selftest`: draws every page in both languages and every look, and the state page
//! in every state, without a display. It checks that something was drawn and says how long the
//! slowest frame took; with `--dir D` it writes the pictures, and `--gpu` draws them with OpenGL
//! exactly as the window does.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use snail_hub_core::daemon::DaemonStatus;
use snail_hub_core::preflight::Status;
use snail_ui::{Appearance, Canvas, Language};

use crate::gl_context::Headless;
use crate::gpu::Painter;
use crate::kit::Input;
use crate::model::{Design, Model, Page, Setup};
use crate::scene::Scene;
use crate::stage::Stage;
use crate::worker::Update;
use crate::{samples, soft};

/// Window sizes: the one it opens with, a small one, half a screen and a big one.
const SIZES: [(u32, u32); 4] = [(1100, 720), (825, 540), (950, 1060), (2200, 1300)];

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
                painter.draw(scene, &mut stage.glyphs, w, h, 1.0);
                painter.finish();
                let started = Instant::now();
                painter.draw(scene, &mut stage.glyphs, w, h, 1.0);
                painter.finish();
                let took = started.elapsed();
                Ok((painter.read(w, h), took))
            }
        }
    }
}

/// A model with everything known, in `status`.
pub fn model(language: Language, appearance: usize, page: Page, status: DaemonStatus) -> Model {
    let now = Instant::now();
    let mut model = Model::new(language, appearance, true);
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
        Update::Script(Some(Ok(samples::script()))),
    ] {
        model.apply(update, now);
    }
    model.script_asked = true;
    model
}

/// The frame a person sees at `now`, once everything has stopped moving.
pub fn still(stage: &mut Stage, model: &mut Model, size: (u32, u32), now: Instant) -> Scene {
    let input = Input::default();
    // The first lays out, the second knows the heights of what scrolls.
    stage.frame(model, &input, size, 0.016, false, now);
    stage.settle();
    stage.frame(model, &input, size, 0.016, false, now);
    stage.settle();
    stage.frame(model, &input, size, 0.0, false, now).scene
}

struct Shot {
    name: String,
    size: (u32, u32),
    model: Model,
}

/// Every picture, in `design`.
fn each(design: Design) -> Vec<Shot> {
    let mut shots = Vec::new();
    let mut add = |name: String, size, mut model: Model| {
        model.design = design;
        shots.push(Shot { name, size, model });
    };
    for (look, appearance) in Appearance::CLASSIC.into_iter().enumerate() {
        for language in Language::ALL {
            for page in Page::ALL {
                let status = samples::playing(70.0, 2.0);
                add(
                    format!("{}-{page:?}-{}", appearance.key(), language.code()),
                    SIZES[0],
                    model(language, look, page, status),
                );
            }
        }
    }
    let es = Language::Spanish;
    let states = [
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
    ];
    for (look, appearance) in Appearance::CLASSIC.into_iter().enumerate() {
        for (name, status) in &states {
            let name = format!("{}-state-{name}", appearance.key());
            add(name, SIZES[0], model(es, look, Page::State, status.clone()));
        }
    }
    for (name, mode, game, made) in [
        ("off", "off", 61.0, 0.0),
        ("half", "locked-half", 36.0, 36.0),
        ("idle", "auto", 72.0, 0.0),
        ("mixed", "auto", 58.0, 10.0),
        ("adaptive", "adaptive", 70.0, 2.0),
    ] {
        let mut model = model(es, 3, Page::Options, samples::playing(game, made));
        model.settings = Some(Ok(samples::settings(mode)));
        add(format!("options-{name}"), SIZES[0], model);
    }
    for (look, mode) in ["off", "locked-half", "auto"].into_iter().enumerate() {
        let mut model = model(es, look, Page::Options, samples::waiting());
        model.settings = Some(Ok(samples::settings(mode)));
        add(format!("options-waiting-{mode}"), SIZES[0], model);
    }
    let stopped = samples::status("stopped");
    add(
        "options-stopped".into(),
        SIZES[0],
        model(es, 2, Page::Options, stopped.clone()),
    );
    let mut broken = model(es, 0, Page::Options, stopped.clone());
    broken.settings = Some(Err("cannot run snail-server: No such file".into()));
    add("options-error".into(), SIZES[0], broken);
    let mut empty = model(es, 1, Page::Headsets, stopped);
    empty.paired = Some(Ok(Vec::new()));
    add("headsets-empty".into(), SIZES[0], empty);
    let mut reading = model(es, 0, Page::Pc, samples::degraded());
    reading.reading_script = true;
    add("script".into(), SIZES[0], reading);
    let mut told = model(es, 3, Page::Headsets, samples::playing(72.0, 0.0));
    told.apply(
        Update::Notice(true, "Headset forgotten".into()),
        Instant::now(),
    );
    add("notice".into(), SIZES[0], told);
    // The first time.
    let error = "bin/snail-server cannot load: libva.so.2; install libva: Arch 'libva'";
    for (name, language, setup) in [
        ("install", es, Setup::Missing),
        ("install-en", Language::English, Setup::Missing),
        ("installing", es, Setup::Installing),
        ("install-failed", es, Setup::Failed(error.into())),
    ] {
        let mut model = Model::new(language, 1, true);
        model.apply(Update::Setup(setup), Instant::now());
        add(name.into(), SIZES[0], model);
    }
    let mut none = Model::new(es, 1, true);
    none.apply(Update::Setup(Setup::Missing), Instant::now());
    none.page = Page::Options;
    add("install-options".into(), SIZES[0], none);
    for (name, language, size) in [
        ("permits", es, SIZES[0]),
        ("permits-en", Language::English, SIZES[0]),
        ("permits-small", es, SIZES[1]),
        ("first-headset", es, SIZES[0]),
    ] {
        let mut model = model(language, 1, Page::State, samples::waiting());
        model.paired = Some(Ok(Vec::new()));
        model.permits_done = name == "first-headset";
        add(name.into(), size, model);
    }
    let mut broken = model(es, 1, Page::State, samples::failed());
    let mut line = samples::log()[0].clone();
    line.source = "server".into();
    line.text = "snail-server error: hardware encode open: vaInitialize failed".into();
    broken.apply(Update::Log(vec![line]), Instant::now());
    add("no-encoder".into(), SIZES[0], broken);
    let mut taken = model(es, 1, Page::Pc, samples::waiting());
    let mut report = samples::report();
    for check in report.checks.iter_mut().filter(|c| c.id == "openvr") {
        check.status = Status::Warn;
    }
    taken.report = Some(report);
    add("taken".into(), SIZES[0], taken);
    let mut lost = Model::new(es, 1, true);
    lost.apply(
        Update::Lost("the SnailXR Server daemon is not running (connection refused)".into()),
        Instant::now(),
    );
    add("lost".into(), SIZES[0], lost);
    for size in &SIZES[1..] {
        for page in Page::ALL {
            let name = format!("{}x{}-{page:?}", size.0, size.1);
            let look = size.0 as usize / 100 % 4;
            let model = model(es, look, page, samples::playing(70.0, 2.0));
            add(name, *size, model);
        }
        let name = format!("{}x{}-degraded", size.0, size.1);
        add(name, *size, model(es, 0, Page::State, samples::degraded()));
    }
    shots
}

/// Every picture, in both designs (Perla as primary, Rocío with `rocio-`).
fn shots() -> Vec<Shot> {
    let mut all = each(Design::Perla);
    all.extend(each(Design::Rocio).into_iter().map(|mut shot| {
        shot.name = format!("rocio-{}", shot.name);
        shot
    }));
    all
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
        let printed = Stage::new(shot.model.appearance).and_then(|mut stage| {
            let scene = still(&mut stage, &mut shot.model, shot.size, Instant::now());
            press.print(&scene, &mut stage, shot.size)
        });
        let (pixels, took) = match printed {
            Ok(printed) => printed,
            Err(error) => {
                eprintln!("snailxr-hub --selftest: {}: {error}", shot.name);
                return 1;
            }
        };
        let first = &pixels[..3];
        let lit = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| &p[..3] != first)
            .count();
        let clear = pixels
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|p| p[3] != 255)
            .count();
        if lit < 20_000 || clear > 0 {
            eprintln!(
                "snailxr-hub --selftest: {}: {lit} pixels drawn, {clear} see-through",
                shot.name
            );
            return 1;
        }
        frames += 1;
        if took > slowest.0 {
            slowest = (took, shot.name.clone());
        }
        if let Some(dir) = &dir {
            write(&dir.join(format!("{}.ppm", shot.name)), &pixels, shot.size);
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
