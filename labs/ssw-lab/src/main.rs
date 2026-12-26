//! `ssw-lab`: offline SSW quality lab (plan PR-3). See the README.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use ssw_lab::room::{rooms, ROOM_SIZE};
use ssw_lab::run::{summarize, LabConfig, Summary};
use ssw_lab::scenes::catalog;
use ssw_lab::{
    run_sequence, Cadence, FrameResult, Geometry, LabError, Recording, RecordingWriter,
    RoomSequence, Sequence, SyntheticSequence,
};

const USAGE: &str = "\
usage:
  ssw-lab [synth] [--scene all|rooms|NAME[,NAME..]] [--size WxH] [--frames N] [--eyes 1|2] [OPTIONS]
  ssw-lab recording DIR [OPTIONS]
  ssw-lab export NAME DIR [--size WxH] [--frames N] [--eyes 1|2]
  ssw-lab list

flat scenes default to --size 192x208 --frames 48 --eyes 1, rooms to 640x720, 24 and 2

options:
  --late N                late warp (Reflex2): real frames two apart, shown N refreshes later;
                          with --hands they follow the controllers, without only the head moves
  --window FROM:COUNT     only that stretch of the frames
  --cadence half|drop:N|every:N|stall:N
                          half = locked_half (r≈0.5); drop:N = last of every N missing (r≈1);
                          every:N = one real frame out of N (long intervals);
                          stall:N = two real frames, then N−2 missing (r = 1, 2, …)
  --block 8|16|32  --quant 1|2|4  --levels 1-4  --passes N  --radius N  --length F  --calm F  --fast F
  --sharp-detail F  --sharp-residual F   static text tunables
  --no-settle  --settle-margin F  --settle-grain F  --settle-texture F  --settle-gradient F  --settle-reach N
                          proof a block needs before it moves
  --depth                 stereo depth and the real head pose under the field (V2)
  --inpaint               --depth, plus V3 depth-cut + stereo/temporal disocclusion inpainting
  --hands                 --depth, and hands that follow the controllers (V4)
  --panels                --depth, and flat things that move go as one piece
  --hands-lag MS          how late the game draws the hands, until they show it
  --hands-gain F  --hands-reach M  --hands-grow M  --hands-search PX  --hands-cling N   see HandConfig
  --gpu                   the estimator of the server (needs --features gpu)
  --depth-refine N        steps of the depth refinement
  --depth-rounds N        rounds of the plane fit
  --depth-reach N         reach of the plane fit, blocks
  --depth-levels N        the same with N depths searched (default 48)
  --parallel              the GPU form of the recursive passes (what the server runs)
  --budget-kbps N         setting 16 (default 2000)
  --no-temporal           no temporal 3DRS candidate
  --margin N              border excluded from scores (stored px, default 4)
  --csv FILE              per-frame results
  --dump DIR [--dump-every N]   truth | ATW | SSW | error×4 images (eye 0)
  --check                 exit 1 if SSW is worse than ATW on average in any sequence";

#[derive(Debug)]
struct Args {
    command: String,
    positional: Vec<String>,
    scenes: Option<String>,
    size: Option<(usize, usize)>,
    frames: Option<usize>,
    eyes: Option<usize>,
    lab: LabConfig,
    csv: Option<PathBuf>,
    check: bool,
}

fn parse<T: std::str::FromStr>(flag: &str, value: Option<String>) -> Result<T, LabError> {
    value
        .as_deref()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| LabError::Usage(format!("{flag} needs a valid value\n\n{USAGE}")))
}

fn parse_args(raw: Vec<String>) -> Result<Args, LabError> {
    let mut args = Args {
        command: "synth".to_owned(),
        positional: Vec::new(),
        scenes: None,
        size: None,
        frames: None,
        eyes: None,
        lab: LabConfig::default(),
        csv: None,
        check: false,
    };
    let mut it = raw.into_iter();
    let mut first = true;
    while let Some(arg) = it.next() {
        let est = &mut args.lab.estimator;
        match arg.as_str() {
            "--scene" => args.scenes = Some(parse(&arg, it.next())?),
            "--size" => {
                let v: String = parse(&arg, it.next())?;
                let (w, h) = v
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
                    .ok_or_else(|| LabError::Usage("--size expects WxH".into()))?;
                args.size = Some((w, h));
            }
            "--frames" => args.frames = Some(parse(&arg, it.next())?),
            "--eyes" => args.eyes = Some(parse(&arg, it.next())?),
            "--cadence" => {
                let v: String = parse(&arg, it.next())?;
                let (kind, n) = v.split_once(':').unwrap_or((&v, "0"));
                args.lab.cadence = match (kind, n.parse().unwrap_or(0)) {
                    ("half", 0) => Cadence::Half,
                    ("drop", n @ 3..) => Cadence::Drop(n),
                    ("every", n @ 2..) => Cadence::Every(n),
                    ("stall", n @ 3..) => Cadence::Stall(n),
                    _ => {
                        return Err(LabError::Usage(
                            "--cadence half|drop:N|every:N|stall:N (N ≥ 3; every: N ≥ 2)".into(),
                        ))
                    }
                };
            }
            "--panels" => {
                args.lab.depth.get_or_insert_default();
                args.lab.panels = true;
            }
            "--late" => args.lab.late = Some(parse(&arg, it.next())?),
            "--window" => {
                let value: String = parse(&arg, it.next())?;
                args.lab.window = value
                    .split_once(':')
                    .and_then(|(from, count)| Some((from.parse().ok()?, count.parse().ok()?)));
                if args.lab.window.is_none() {
                    return Err(LabError::Usage("--window expects FROM:COUNT".into()));
                }
            }
            "--block" => est.block_px = parse(&arg, it.next())?,
            "--quant" => est.quant = parse(&arg, it.next())?,
            "--levels" => est.levels = parse(&arg, it.next())?,
            "--passes" => est.passes = parse(&arg, it.next())?,
            "--radius" => est.coarse_search_radius = parse(&arg, it.next())?,
            "--sharp-detail" => est.sharp_detail = parse(&arg, it.next())?,
            "--sharp-residual" => est.sharp_residual = parse(&arg, it.next())?,
            "--length" => est.penalty_length = parse(&arg, it.next())?,
            "--calm" => est.calm_px[0] = parse(&arg, it.next())?,
            "--fast" => est.calm_px[1] = parse(&arg, it.next())?,
            "--no-settle" => est.settle.enabled = false,
            "--settle-margin" => est.settle.margin = parse(&arg, it.next())?,
            "--settle-grain" => est.settle.margin_grain = parse(&arg, it.next())?,
            "--settle-texture" => est.settle.margin_texture = parse(&arg, it.next())?,
            "--settle-gradient" => est.settle.gradient_grain = parse(&arg, it.next())?,
            "--settle-reach" => est.settle.reach = parse(&arg, it.next())?,
            "--depth" => {
                args.lab.depth.get_or_insert_default();
                est.settle = est.settle.over_depth();
            }
            "--inpaint" => {
                args.lab.depth.get_or_insert_default();
                args.lab.inpaint = true;
                est.settle = est.settle.over_depth();
            }
            "--hands" => {
                args.lab.depth.get_or_insert_default();
                args.lab.hands.get_or_insert_default();
                est.settle = est.settle.over_depth();
            }
            "--hands-lag" => {
                args.lab.hands.get_or_insert_default().lag_ms = parse(&arg, it.next())?;
            }
            "--hands-gain" => {
                args.lab.hands.get_or_insert_default().gain = parse(&arg, it.next())?;
            }
            "--hands-reach" => {
                args.lab.hands.get_or_insert_default().reach_m = parse(&arg, it.next())?;
            }
            "--hands-grow" => {
                args.lab.hands.get_or_insert_default().grow_m = parse(&arg, it.next())?;
            }
            "--hands-search" => {
                args.lab.hands.get_or_insert_default().search = parse(&arg, it.next())?;
            }
            "--hands-cling" => {
                args.lab.hands.get_or_insert_default().cling = parse(&arg, it.next())?;
            }
            "--depth-levels" => {
                let depth = args.lab.depth.get_or_insert_default();
                depth.levels = parse(&arg, it.next())?;
                est.settle = est.settle.over_depth();
            }
            "--depth-refine" => {
                args.lab.depth.get_or_insert_default().refine_steps = parse(&arg, it.next())?;
            }
            "--depth-rounds" => {
                args.lab.depth.get_or_insert_default().plane_rounds = parse(&arg, it.next())?;
            }
            "--depth-reach" => {
                args.lab.depth.get_or_insert_default().plane_reach = parse(&arg, it.next())?;
            }
            "--parallel" => est.scan = snail_ssw::Scan::Parallel,
            "--budget-kbps" => args.lab.budget_kbps = parse(&arg, it.next())?,
            "--gpu" => args.lab.gpu = true,
            "--no-temporal" => args.lab.temporal = false,
            "--margin" => args.lab.margin = parse(&arg, it.next())?,
            "--csv" => args.csv = Some(parse(&arg, it.next())?),
            "--dump" => args.lab.dump = Some(parse(&arg, it.next())?),
            "--dump-every" => args.lab.dump_every = parse(&arg, it.next())?,
            "--check" => args.check = true,
            "-h" | "--help" | "help" => {
                args.command = "help".to_owned();
            }
            flag if flag.starts_with("--") => {
                return Err(LabError::Usage(format!("unknown option {flag}\n\n{USAGE}")))
            }
            _ if first && matches!(arg.as_str(), "synth" | "recording" | "export" | "list") => {
                args.command = arg;
            }
            _ => args.positional.push(arg),
        }
        first = false;
    }
    Ok(args)
}

fn main() -> ExitCode {
    match real_main() {
        Ok(code) => code,
        Err(error) => {
            eprintln!("ssw-lab: {error}");
            ExitCode::from(2)
        }
    }
}

fn real_main() -> Result<ExitCode, LabError> {
    let args = parse_args(std::env::args().skip(1).collect())?;
    match args.command.as_str() {
        "help" => {
            println!("{USAGE}");
            Ok(ExitCode::SUCCESS)
        }
        "list" => {
            for spec in catalog(FLAT_SIZE.0, FLAT_FRAMES) {
                println!("{:<16} {}", spec.name, spec.about);
            }
            for spec in rooms() {
                println!("{:<16} {}", spec.name, spec.about);
            }
            Ok(ExitCode::SUCCESS)
        }
        "export" => {
            let [name, dir] = args.positional.as_slice() else {
                return Err(LabError::Usage(USAGE.into()));
            };
            let sequence = synthetic(name, &args)?;
            let mut writer = RecordingWriter::create(
                dir,
                sequence.plane_scale(),
                sequence.ipd_m(),
                sequence.eyes(),
            )?;
            for (i, meta) in sequence.frames().iter().enumerate() {
                let planes = sequence.load(i)?;
                let views: Vec<_> = planes.iter().map(|p| p.view()).collect();
                writer.push(meta, &views)?;
            }
            let n = writer.finish()?;
            println!("wrote {n} frames of `{name}` to {dir}");
            Ok(ExitCode::SUCCESS)
        }
        "recording" => {
            let [dir] = args.positional.as_slice() else {
                return Err(LabError::Usage(USAGE.into()));
            };
            let recording = Recording::open(dir)?;
            if recording.ignored_keys() > 0 {
                eprintln!(
                    "note: {} unknown manifest lines ignored",
                    recording.ignored_keys()
                );
            }
            evaluate(&[&recording], &args)
        }
        "synth" => {
            if !args.positional.is_empty() {
                return Err(LabError::Usage(USAGE.into()));
            }
            let wanted = args.scenes.clone().unwrap_or_else(|| "all".to_owned());
            let names: Vec<String> = if wanted == "all" {
                catalog(FLAT_SIZE.0, FLAT_FRAMES)
                    .iter()
                    .map(|s| s.name.to_owned())
                    .collect()
            } else if wanted == "rooms" {
                rooms().iter().map(|s| s.name.to_owned()).collect()
            } else {
                wanted.split(',').map(str::to_owned).collect()
            };
            let sequences = names
                .iter()
                .map(|n| synthetic(n, &args))
                .collect::<Result<Vec<_>, _>>()?;
            let refs: Vec<&dyn Sequence> = sequences.iter().map(|s| s.as_ref()).collect();
            evaluate(&refs, &args)
        }
        _ => unreachable!(),
    }
}

/// Defaults of the flat scenes.
const FLAT_SIZE: (usize, usize) = (192, 208);
const FLAT_FRAMES: usize = 48;
/// Default length of the rooms: big stereo frames take a while.
const ROOM_FRAMES: usize = 24;

fn synthetic(name: &str, args: &Args) -> Result<Box<dyn Sequence>, LabError> {
    if let Some(spec) = rooms().into_iter().find(|r| r.name == name) {
        let (width, height) = args.size.unwrap_or(ROOM_SIZE);
        let (eyes, frames) = (args.eyes.unwrap_or(2), args.frames.unwrap_or(ROOM_FRAMES));
        return Ok(Box::new(RoomSequence::new(
            spec, eyes, width, height, frames,
        )?));
    }
    let (width, height) = args.size.unwrap_or(FLAT_SIZE);
    let (eyes, frames) = (args.eyes.unwrap_or(1), args.frames.unwrap_or(FLAT_FRAMES));
    let spec = catalog(width, frames)
        .into_iter()
        .find(|s| s.name == name)
        .ok_or_else(|| LabError::Usage(format!("unknown scene `{name}` (see `ssw-lab list`)")))?;
    Ok(Box::new(SyntheticSequence::new(
        spec, eyes, width, height, frames,
    )?))
}

fn evaluate(sequences: &[&dyn Sequence], args: &Args) -> Result<ExitCode, LabError> {
    let lab = &args.lab;
    let e = &lab.estimator;
    if let Some(late) = lab.late {
        println!("late warp: real frames shown {late} refreshes after they were drawn");
    }
    println!(
        "cadence {}  block {}  quant {}  levels {}  passes {}  radius {}  budget {} kbps  temporal {}",
        lab.cadence,
        e.block_px,
        e.quant,
        e.levels,
        e.passes,
        e.coarse_search_radius,
        lab.budget_kbps,
        if lab.temporal { "on" } else { "off" }
    );
    println!(
        "{:<16} {:>5} | {:>6} {:>6} {:>6} | {:>6} {:>6} | {:>5} {:>5} | {:>5} {:>5} {:>5} {:>5} | {:>6} {:>6} | {:>4} | {:>6} {:>6}",
        "sequence", "miss", "repeat", "ATW", "SSW", "Δmean", "Δp5", "SSIMa", "SSIMs",
        "synth", "cut", "skip", "worse", "B p50", "B p95", "conf", "ME ms", "warp"
    );
    let mut csv = match &args.csv {
        Some(path) => {
            let file = File::create(path).map_err(|e| LabError::Io(path.clone(), e))?;
            let mut w = BufWriter::new(file);
            writeln!(
                w,
                "sequence,index,current,ratio,outcome,psnr_repeat,psnr_atw,psnr_ssw,ssim_repeat,ssim_atw,ssim_ssw,field_bytes,confident,residual,estimate_ms,warp_ms,text_sharpness,bent,broken{}",
                ["atw", "ssw"]
                    .iter()
                    .flat_map(|m| Geometry::NAMES.map(|n| format!(",{n}_{m}")))
                    .collect::<String>()
            )
            .map_err(|e| LabError::Io(path.clone(), e))?;
            Some((path.clone(), w))
        }
        None => None,
    };
    let mut failed = Vec::new();
    for sequence in sequences {
        let results = run_sequence(*sequence, lab)?;
        let summary = summarize(sequence.name(), &results);
        print_summary(&summary);
        if let Some((path, w)) = &mut csv {
            write_csv(w, sequence.name(), &results).map_err(|e| LabError::Io(path.clone(), e))?;
        }
        if summary.synthesized > 0 && summary.delta_psnr() < -0.1 {
            failed.push(summary.name.clone());
        }
    }
    if let Some((path, mut w)) = csv {
        w.flush().map_err(|e| LabError::Io(path, e))?;
    }
    if args.check && !failed.is_empty() {
        eprintln!("check failed: SSW worse than ATW in {}", failed.join(", "));
        return Ok(ExitCode::FAILURE);
    }
    Ok(ExitCode::SUCCESS)
}

fn print_summary(s: &Summary) {
    println!(
        "{:<16} {:>5} | {:>6.2} {:>6.2} {:>6.2} | {:>+6.2} {:>+6.2} | {:>5.3} {:>5.3} | {:>5} {:>5} {:>5} {:>5} | {:>6} {:>6} | {:>3.0}% | {:>6.1} {:>6.1}",
        s.name,
        s.frames,
        s.repeat.psnr,
        s.atw.psnr,
        s.ssw.psnr,
        s.delta_psnr(),
        s.delta_p5,
        s.atw.ssim,
        s.ssw.ssim,
        s.synthesized,
        s.scene_cuts,
        s.over_budget + s.no_field + s.ratio_skips,
        s.worse_frames,
        s.bytes_p50,
        s.bytes_p95,
        s.confident * 100.0,
        s.estimate_ms,
        s.warp_ms,
    );
    if s.depth_ms > 0.0 {
        println!("{:<16} depth: {:.0} ms of the ME time", "", s.depth_ms);
    }
    if let Some([atw, ssw]) = s.text_psnr {
        println!(
            "{:<16} static text only: ATW {atw:.2}  SSW {ssw:.2}  Δ{:+.2}",
            "",
            ssw - atw
        );
    }
    if let Some([atw, ssw]) = s.hands_psnr {
        println!(
            "{:<16} around the controllers: ATW {atw:.2}  SSW {ssw:.2}  Δ{:+.2}",
            "",
            ssw - atw
        );
    }
    if let Some([little, clearly]) = s.bent {
        println!(
            "{:<16} out of shape, per thousand detailed blocks: a little {little:.1}  clearly {clearly:.1}",
            ""
        );
    }
    if let Some(sharpness) = s.text_sharpness {
        println!(
            "{:<16} static text detail in synthesized frames: {:.0}% of the real ones",
            "",
            sharpness * 100.0
        );
    }
    if let Some(geometry) = &s.geometry {
        println!(
            "{:<16} geometry (encoded px): {}",
            "",
            Geometry::NAMES.map(|n| format!("{n:>7}")).join(" ")
        );
        for (method, g) in ["ATW", "SSW"].iter().zip(geometry) {
            println!(
                "{:<16} {method:>22}: {}",
                "",
                g.values()
                    .map(|v| if v.is_nan() {
                        format!("{:>7}", "-")
                    } else {
                        format!("{v:>7.3}")
                    })
                    .join(" ")
            );
        }
    }
}

fn write_csv(w: &mut impl Write, name: &str, results: &[FrameResult]) -> std::io::Result<()> {
    for r in results {
        writeln!(
            w,
            "{name},{},{},{:.4},{},{:.3},{:.3},{:.3},{:.5},{:.5},{:.5},{},{:.4},{:.2},{:.3},{:.3},{},{}{}",
            r.index,
            r.current,
            r.ratio,
            r.outcome.label(),
            r.repeat.psnr,
            r.atw.psnr,
            r.ssw.psnr,
            r.repeat.ssim,
            r.atw.ssim,
            r.ssw.ssim,
            r.field_bytes,
            r.confident,
            r.residual,
            r.estimate_ms,
            r.warp_ms,
            r.text_sharpness
                .map_or_else(String::new, |v| format!("{v:.4}")),
            r.bent
                .map_or_else(|| ",".to_owned(), |[a, b]| format!("{a:.2},{b:.2}")),
            match &r.geometry {
                Some(g) => g
                    .iter()
                    .flat_map(Geometry::values)
                    .map(|v| format!(",{v:.4}"))
                    .collect(),
                None => ",".repeat(2 * Geometry::NAMES.len()),
            }
        )?;
    }
    Ok(())
}
