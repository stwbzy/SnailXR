//! `body-lab`: runs scenarios or recordings through snail-body.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

use body_lab::analysis::{run_entries_mode, to_csv_slice};
use body_lab::gait;
use body_lab::render::filmstrip_with_floor;
use body_lab::scenarios::{find, SCENARIOS};
use snail_body::recording::{format_sample, parse_entries, RecordingEntry, RecordingEvent, HEADER};
use snail_body::{BodyConfig, BodyInput, GaitMode, SitMode, TrackerSet};

const USAGE: &str = "\
uso:
  body-lab list
  body-lab run <escenario|all> [--out DIR] [--trackers 3|6|8] [--every SEG] [overrides]
  body-lab replay <grabación.rec> [--out DIR] [--trackers 3|6|8] [--every SEG] [--from SEG] [--to SEG] [overrides]
  body-lab gait [--gait MODO] [--out DIR]
  body-lab export <escenario> <grabación.rec>

Overrides para ajustar parámetros sobre grabaciones reales:
  --smoothing <0..100>     --step-length <50..150>
  --sit-mode <auto|sitting|standing>   --height <auto|120..220>
  --gait <original|dynamic|dynamic-in-place|hybrid>

Una grabación del servidor (`body record` por stdin) trae sus eventos
(ajustes, calibración, suelo, pies); los overrides sustituyen los ajustes grabados.

Con --out escribe <nombre>.csv y <nombre>.ppm (tira de imágenes: vista lateral
arriba, cenital abajo; pies verdes = plantados, naranjas = en el aire).";

struct Options {
    gait: GaitMode,
    out: Option<PathBuf>,
    /// `None`: the default (8) for scenarios, the recorded set for replays.
    trackers: Option<TrackerSet>,
    every_s: f64,
    from_s: Option<f64>,
    to_s: Option<f64>,
    smoothing: Option<f32>,
    step_length: Option<f32>,
    sit_mode: Option<SitMode>,
    user_height_m: Option<Option<f32>>,
}

impl Options {
    fn apply_config(&self, c: &mut BodyConfig) {
        if let Some(t) = self.trackers {
            c.trackers = t;
        }
        if let Some(s) = self.smoothing {
            c.smoothing = s;
        }
        if let Some(l) = self.step_length {
            c.step_length_scale = l;
        }
        if let Some(m) = self.sit_mode {
            c.sit_mode = m;
        }
        if let Some(h) = self.user_height_m {
            c.user_height_m = h;
        }
    }
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let mut o = Options {
        gait: GaitMode::Original,
        out: None,
        trackers: None,
        every_s: 0.5,
        from_s: None,
        to_s: None,
        smoothing: None,
        step_length: None,
        sit_mode: None,
        user_height_m: None,
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        let mut value = || it.next().ok_or(format!("falta el valor de {a}"));
        match a.as_str() {
            "--gait" => o.gait = value()?.parse()?,
            "--out" => o.out = Some(PathBuf::from(value()?)),
            "--trackers" => {
                let v = value()?;
                o.trackers = Some(
                    v.parse()
                        .ok()
                        .and_then(TrackerSet::from_count)
                        .ok_or(format!("--trackers debe ser 3, 6 u 8, no {v}"))?,
                );
            }
            "--every" => {
                let v = value()?;
                o.every_s = v
                    .parse()
                    .ok()
                    .filter(|s: &f64| *s > 0.0 && s.is_finite())
                    .ok_or(format!("--every no válido: {v}"))?;
            }
            "--from" => {
                let v = value()?;
                o.from_s = Some(
                    v.parse()
                        .ok()
                        .filter(|s: &f64| *s >= 0.0 && s.is_finite())
                        .ok_or(format!("--from no válido: {v}"))?,
                );
            }
            "--to" => {
                let v = value()?;
                o.to_s = Some(
                    v.parse()
                        .ok()
                        .filter(|s: &f64| *s >= 0.0 && s.is_finite())
                        .ok_or(format!("--to no válido: {v}"))?,
                );
            }
            "--smoothing" => {
                let v = value()?;
                let pct: f32 = v
                    .parse()
                    .ok()
                    .filter(|s: &f32| (0.0..=100.0).contains(s))
                    .ok_or(format!("--smoothing debe ser 0..100, no {v}"))?;
                o.smoothing = Some(pct / 100.0);
            }
            "--step-length" => {
                let v = value()?;
                let pct: f32 = v
                    .parse()
                    .ok()
                    .filter(|s: &f32| (50.0..=150.0).contains(s))
                    .ok_or(format!("--step-length debe ser 50..150, no {v}"))?;
                o.step_length = Some(pct / 100.0);
            }
            "--sit-mode" => {
                let v = value()?;
                o.sit_mode = Some(match v.as_str() {
                    "auto" => SitMode::Auto,
                    "sitting" => SitMode::ForceSitting,
                    "standing" => SitMode::ForceStanding,
                    _ => return Err(format!("--sit-mode debe ser auto|sitting|standing, no {v}")),
                });
            }
            "--height" => {
                let v = value()?;
                if v == "auto" || v == "0" {
                    o.user_height_m = Some(None);
                } else {
                    let cm: f32 = v
                        .parse()
                        .ok()
                        .filter(|h: &f32| (120.0..=220.0).contains(h))
                        .ok_or(format!("--height debe ser auto o 120..220 cm, no {v}"))?;
                    o.user_height_m = Some(Some(cm / 100.0));
                }
            }
            other => return Err(format!("opción desconocida: {other}")),
        }
    }
    Ok(o)
}

fn process(name: &str, inputs: Vec<BodyInput>, o: &Options) -> Result<(), String> {
    let entries = inputs.into_iter().map(RecordingEntry::Sample).collect();
    process_entries(name, entries, o)
}

fn process_entries(
    name: &str,
    mut entries: Vec<RecordingEntry>,
    o: &Options,
) -> Result<(), String> {
    let trackers = o.trackers.unwrap_or(TrackerSet::Eight);
    for entry in &mut entries {
        if let RecordingEntry::Event(RecordingEvent::Config(Some(c))) = entry {
            o.apply_config(c);
        }
    }
    let mut config = BodyConfig {
        trackers,
        ..BodyConfig::default()
    };
    o.apply_config(&mut config);
    let result = run_entries_mode(entries, config, o.gait);
    print!("{}", result.metrics.summary(name));
    if let Some(dir) = &o.out {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        let t0 = result.inputs.first().map_or(0.0, |i| i.time_s);
        let lo = o.from_s.map_or(f64::NEG_INFINITY, |s| t0 + s);
        let hi = o.to_s.map_or(f64::INFINITY, |s| t0 + s);
        let mut sliced_inputs = Vec::new();
        let mut sliced_frames = Vec::new();
        for (inp, fr) in result.inputs.iter().zip(&result.frames) {
            if inp.time_s >= lo && inp.time_s <= hi {
                sliced_inputs.push(*inp);
                sliced_frames.push(fr.clone());
            }
        }
        let write = |ext: &str, data: &[u8]| {
            let path = dir.join(format!("{name}.{ext}"));
            std::fs::write(&path, data).map_err(|e| format!("{}: {e}", path.display()))
        };
        write(
            "csv",
            to_csv_slice(&sliced_inputs, &sliced_frames).as_bytes(),
        )?;
        write(
            "ppm",
            &filmstrip_with_floor(&sliced_inputs, &sliced_frames, o.every_s, result.floor_y),
        )?;
    }
    Ok(())
}

fn main_inner(args: &[String]) -> Result<(), String> {
    match args.first().map(String::as_str) {
        Some("list") => {
            for s in SCENARIOS {
                println!("{:<14} {:>5.1} s  {}", s.name, s.duration_s, s.description);
            }
            Ok(())
        }
        Some("gait") => {
            let o = parse_options(&args[1..])?;
            print!("{}{}", gait::table(o.gait), gait::sit_table(o.gait));
            if o.out.is_some() {
                for w in gait::walks() {
                    let name = format!("{} {:.1}", w.name, w.speed).replace(' ', "_");
                    process(&name, w.inputs(10.0), &o)?;
                }
            }
            Ok(())
        }
        Some("run") => {
            let which = args.get(1).ok_or(USAGE)?;
            let o = parse_options(&args[2..])?;
            if which == "all" {
                for s in SCENARIOS {
                    process(s.name, s.samples(), &o)?;
                }
                Ok(())
            } else {
                let s = find(which).ok_or(format!("escenario desconocido: {which}"))?;
                process(s.name, s.samples(), &o)
            }
        }
        Some("replay") => {
            let file = args.get(1).ok_or(USAGE)?;
            let o = parse_options(&args[2..])?;
            let text = std::fs::read_to_string(file).map_err(|e| format!("{file}: {e}"))?;
            let entries = parse_entries(&text).map_err(|e| format!("{file}: {e}"))?;
            let name = Path::new(file)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("replay");
            process_entries(name, entries, &o)
        }
        Some("export") => {
            let (Some(which), Some(file)) = (args.get(1), args.get(2)) else {
                return Err(USAGE.to_owned());
            };
            let s = find(which).ok_or(format!("escenario desconocido: {which}"))?;
            let mut text = format!("{HEADER}\n# escenario sintético {}\n", s.name);
            for sample in s.samples() {
                text.push_str(&format_sample(&sample));
                text.push('\n');
            }
            std::fs::write(file, text).map_err(|e| format!("{file}: {e}"))
        }
        _ => Err(USAGE.to_owned()),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match main_inner(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
