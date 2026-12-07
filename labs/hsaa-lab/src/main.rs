//! `hsaa-lab`: offline bench of HSAA against the current SnailXR upscalers.
//!
//! For every frame it renders the scene as the game would (at the reduced
//! render scale, jittered for HSAA), upscales it with each method, and scores
//! the result against a supersampled render at output size.

mod av1_bench;
mod baseline;
mod recording;
mod scene;

use std::collections::VecDeque;
use std::io::Write as _;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use snail_hsaa::image::quantize;
use snail_hsaa::{
    flicker, flip_mean, jitter_rotation, jitter_tangents, linear_to_srgb, psnr, wake_error_srgb,
    EyeIntrinsics, EyeView, FrameInput, Hsaa, HsaaConfig, Image, JitterSequence, MotionGrid, Quat,
    VR_DEFAULT_PPD,
};
use snail_local_ipc::JitterMode as IpcJitterMode;

use recording::{HsaaRecordingFrame, HsaaRecordingWriter};
use scene::{head, render, SceneKind, World};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum JitterMode {
    Projection,
    Rotation,
    Off,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MotionMode {
    None,
    Ideal,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PresetMode {
    Default,
    LiveNoJitter,
    LiveJittered,
}

struct Args {
    size: usize,
    scales: Vec<u32>,
    frames: u32,
    warmup: u32,
    phases: Option<u32>,
    preset: Option<PresetMode>,
    jitter: JitterMode,
    scenes: Vec<SceneKind>,
    aa: u32,
    motion: MotionMode,
    history: Option<f32>,
    gamma: Option<f32>,
    gamma_static: Option<f32>,
    falloff: Option<f32>,
    reset_ratio: Option<f32>,
    min_alpha: Option<f32>,
    min_clip_w: Option<f32>,
    reactivity: Option<f32>,
    tight_2x2: Option<bool>,
    edge_directed: Option<bool>,
    radius: Option<f32>,
    flip: bool,
    dump: Option<PathBuf>,
}

const HELP: &str = "hsaa-lab — banco HSAA (sintético CPU + GPU/AV1 sobre grabaciones reales)

Uso:
  hsaa-lab [opciones]                   banco sintético CPU
  hsaa-lab export <escena> <dir> [opc]  genera grabación v1 (ojos estéreo sRGB)
  hsaa-lab bench <dir> [opciones]       banco GPU real + VA-API AV1 8 Mbps sobre grabación v1

Opciones del banco sintético:
  --size N          ancho/alto de salida por ojo (512)
  --scales A,B,..   escalas de render por eje en % (20,35,50)
  --frames N        cuadros a 72 Hz (96)
  --warmup N        cuadros sin puntuar al inicio (16)
  --phases N        fases del jitter (16 con jitter, 1 sin jitter)
  --preset NOMBRE   default | live-no-jitter | live-jittered (auto)
  --jitter MODO     projection | rotation | off (projection)
  --scene A,B,..    texto | giro | objeto | mano_oscura | ui_flash (texto,giro,objeto)
  --aa N            muestras por eje dentro de cada píxel del juego (1 = sin AA)
  --motion MODO     none | ideal: vectores de escena para HSAA (ideal)
  --history W       tope de peso del historial de HSAA (16 / 6 sin jitter)
  --gamma G         caja de recorte donde hay movimiento o no se sabe (1.75 / 1.15)
  --gamma-static G  caja de recorte donde la escena está quieta (6)
  --falloff F       pérdida de peso del historial muy fuera de la caja (1.5 / 2.0)
  --reset-ratio R   desde cuántas semianchuras de caja empieza a perder peso (2.0 / 1.5)
  --min-alpha A     fracción mínima de observación aunque el historial esté lleno
  --min-clip-w W    suelo de peso tras decaimiento por recorte (0.25 / 0.75)
  --reactivity K    decaimiento extra ante saltos perceptuales (2 / 8)
  --tight-2x2 B     on | off: recorte al mínimo/máximo 2×2 RGB (auto según jitter)
  --edge-directed B on | off: interpolación espacial orientada a bordes diagonales
  --radius R        factor del radio de las muestras (1)
  --flip            calcula y muestra LDR-FLIP medio (ppd 18) en el banco sintético
  --dump DIR        guarda el último cuadro de cada método en PPM
";

fn parse_bool_flag(v: &str, flag: &str) -> Result<bool, String> {
    match v {
        "1" | "true" | "on" | "si" | "sí" => Ok(true),
        "0" | "false" | "off" | "no" => Ok(false),
        _ => Err(format!("{flag}: on | off")),
    }
}

fn parse() -> Result<Args, String> {
    let mut a = Args {
        size: 512,
        scales: vec![20, 35, 50],
        frames: 96,
        warmup: 16,
        phases: None,
        preset: None,
        jitter: JitterMode::Projection,
        scenes: vec![SceneKind::Text, SceneKind::Turn, SceneKind::Object],
        aa: 1,
        motion: MotionMode::Ideal,
        history: None,
        gamma: None,
        gamma_static: None,
        falloff: None,
        radius: None,
        reset_ratio: None,
        min_alpha: None,
        min_clip_w: None,
        reactivity: None,
        tight_2x2: None,
        edge_directed: None,
        flip: false,
        dump: None,
    };
    let mut it = std::env::args().skip(1);
    while let Some(flag) = it.next() {
        if flag == "--help" || flag == "-h" {
            print!("{HELP}");
            std::process::exit(0);
        }
        if flag == "--flip" {
            a.flip = true;
            continue;
        }
        let val = it
            .next()
            .ok_or_else(|| format!("falta el valor de {flag}"))?;
        let num = |v: &str| {
            v.parse::<u32>()
                .map_err(|_| format!("{flag}: número inválido"))
        };
        let flt = |v: &str| {
            v.parse::<f32>()
                .map_err(|_| format!("{flag}: número inválido"))
        };
        match flag.as_str() {
            "--size" => a.size = num(&val)?.clamp(64, 2048) as usize,
            "--scales" => {
                a.scales = val.split(',').map(num).collect::<Result<_, _>>()?;
            }
            "--frames" => a.frames = num(&val)?.max(2),
            "--warmup" => a.warmup = num(&val)?,
            "--phases" => a.phases = Some(num(&val)?.max(1)),
            "--preset" => {
                a.preset = Some(match val.as_str() {
                    "default" => PresetMode::Default,
                    "live-no-jitter" => PresetMode::LiveNoJitter,
                    "live-jittered" => PresetMode::LiveJittered,
                    _ => return Err("--preset: default | live-no-jitter | live-jittered".into()),
                });
            }
            "--aa" => a.aa = num(&val)?.clamp(1, 8),
            "--history" => a.history = Some(flt(&val)?),
            "--gamma" => a.gamma = Some(flt(&val)?),
            "--gamma-static" => a.gamma_static = Some(flt(&val)?),
            "--reset-ratio" => a.reset_ratio = Some(flt(&val)?),
            "--min-alpha" => a.min_alpha = Some(flt(&val)?),
            "--min-clip-w" => a.min_clip_w = Some(flt(&val)?),
            "--reactivity" => a.reactivity = Some(flt(&val)?),
            "--tight-2x2" => a.tight_2x2 = Some(parse_bool_flag(&val, "--tight-2x2")?),
            "--edge-directed" => {
                a.edge_directed = Some(parse_bool_flag(&val, "--edge-directed")?);
            }
            "--radius" => a.radius = Some(flt(&val)?),
            "--falloff" => a.falloff = Some(flt(&val)?),
            "--jitter" => {
                a.jitter = match val.as_str() {
                    "projection" => JitterMode::Projection,
                    "rotation" => JitterMode::Rotation,
                    "off" => JitterMode::Off,
                    _ => return Err("--jitter: projection | rotation | off".into()),
                }
            }
            "--motion" => {
                a.motion = match val.as_str() {
                    "none" => MotionMode::None,
                    "ideal" => MotionMode::Ideal,
                    _ => return Err("--motion: none | ideal".into()),
                }
            }
            "--scene" => {
                a.scenes = val
                    .split(',')
                    .map(|s| SceneKind::parse(s).ok_or_else(|| format!("escena desconocida: {s}")))
                    .collect::<Result<_, _>>()?;
            }
            "--dump" => a.dump = Some(PathBuf::from(val)),
            _ => return Err(format!("opción desconocida: {flag}")),
        }
    }
    if a.warmup >= a.frames {
        return Err("--warmup debe ser menor que --frames".into());
    }
    Ok(a)
}

#[derive(Default)]
struct Score {
    psnr: f64,
    flip: f64,
    flicker: f64,
    n: u32,
    region_se: f64,
    region_px: f64,
    wake_mae: f64,
    wake_p99_max: f64,
    wake_p99_sum: f64,
    wake_n: u32,
}

/// PSNR from accumulated squared error over `n` channel values.
fn psnr_from(se: f64, n: f64) -> f64 {
    if n <= 0.0 {
        return f64::NAN;
    }
    let mse = se / n;
    if mse <= 1e-12 {
        99.0
    } else {
        10.0 * (1.0 / mse).log10()
    }
}

struct Method {
    name: &'static str,
    prev: Option<Image>,
    score: Score,
    time: Duration,
}

impl Method {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            prev: None,
            score: Score::default(),
            time: Duration::ZERO,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record(
        &mut self,
        out: Image,
        reference: &Image,
        ref_prev: Option<&Image>,
        region: Option<&[bool]>,
        linear: bool,
        with_flip: bool,
        scored: bool,
    ) {
        if scored {
            if let Some(mask) = region {
                for ((o, r), &m) in out.pixels().iter().zip(reference.pixels()).zip(mask) {
                    if m {
                        for i in 0..3 {
                            let d = f64::from(o[i] - r[i]);
                            self.score.region_se += d * d;
                        }
                        self.score.region_px += 3.0;
                    }
                }
                if let Some(wake) = wake_error_srgb(&out, reference, mask, linear) {
                    self.score.wake_mae += wake.mae_srgb;
                    self.score.wake_p99_sum += wake.p99_srgb;
                    self.score.wake_p99_max = self.score.wake_p99_max.max(wake.p99_srgb);
                    self.score.wake_n += 1;
                }
            }
            self.score.psnr += psnr(&out, reference);
            if with_flip {
                self.score.flip += flip_mean(&out, reference, VR_DEFAULT_PPD, linear);
            }
            if let (Some(p), Some(rp)) = (&self.prev, ref_prev) {
                self.score.flicker += flicker(p, &out, rp, reference);
            }
            self.score.n += 1;
        }
        self.prev = Some(out);
    }
}

/// Ideal scene motion for the moving disc, per 16 px block.
fn ideal_motion(
    world: &World,
    prev: &World,
    out_view: &EyeView,
    block: usize,
) -> Option<MotionGrid> {
    let k = out_view.intrinsics;
    let (Some(c), Some(p)) = (world.disc, prev.disc) else {
        // Nothing moves but the head: a known-still grid, as SSW reports.
        let (gw, gh) = (k.width.div_ceil(block), k.height.div_ceil(block));
        return MotionGrid::new(
            gw,
            gh,
            block as f32,
            vec![[0.0; 2]; gw * gh],
            vec![1.0; gw * gh],
        );
    };
    let inv = out_view.orientation.conjugate();
    let now = k.project(inv.rotate([c[0], c[1], -1.0]))?;
    let before = k.project(inv.rotate([p[0], p[1], -1.0]))?;
    let v = [now[0] - before[0], now[1] - before[1]];
    let radius_px = world.disc_radius / world.unit_per_px + block as f32 * 0.5;
    let (gw, gh) = (k.width.div_ceil(block), k.height.div_ceil(block));
    let mut vecs = Vec::with_capacity(gw * gh);
    for by in 0..gh {
        for bx in 0..gw {
            let cx = (bx as f32 + 0.5) * block as f32;
            let cy = (by as f32 + 0.5) * block as f32;
            let inside = (cx - now[0]).hypot(cy - now[1]) < radius_px;
            vecs.push(if inside { v } else { [0.0, 0.0] });
        }
    }
    MotionGrid::new(gw, gh, block as f32, vecs, vec![1.0; gw * gh])
}

fn write_ppm(path: &PathBuf, img: &Image) -> std::io::Result<()> {
    let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
    write!(f, "P6\n{} {}\n255\n", img.width(), img.height())?;
    for p in img.pixels() {
        f.write_all(&p.map(snail_hsaa::image::quantize))?;
    }
    f.flush()
}

fn run_export(args: &[String]) -> Result<(), String> {
    const EXPORT_HELP: &str = "\
hsaa-lab export <escena> <dir> [opciones]

Opciones:
  --width W          ancho por ojo (1600)
  --height H         alto por ojo (1792)
  --frames N         cuadros a exportar (64)
  --fps F            frecuencia de cuadro en Hz (72)
  --scale PCT        escala de render en % (100 = referencia para bench)
  --aa N             muestras AA por eje en cada texel (2)
  --jitter MODO      off | projection | rotation (off)";

    if args.is_empty() || args.iter().any(|a| a == "--help" || a == "-h") {
        println!("{EXPORT_HELP}");
        return Ok(());
    }
    let scene_str = args[0].as_str();
    let kind =
        SceneKind::parse(scene_str).ok_or_else(|| format!("escena desconocida '{scene_str}'"))?;
    let dir = args
        .get(1)
        .map(PathBuf::from)
        .ok_or_else(|| format!("falta <dir>\n\n{EXPORT_HELP}"))?;

    let mut stream_w = 1600_usize;
    let mut stream_h = 1792_usize;
    let mut frames = 64_u32;
    let mut fps = 72_u32;
    let mut scale_pct = 100_u32;
    let mut aa = 2_u32;
    let mut jitter = IpcJitterMode::Off;

    let mut i = 2_usize;
    while i < args.len() {
        let flag = args[i].as_str();
        let next_val = |idx: &mut usize| -> Result<String, String> {
            *idx += 1;
            args.get(*idx)
                .cloned()
                .ok_or_else(|| format!("falta el valor de {flag}"))
        };
        match flag {
            "--width" => {
                stream_w = next_val(&mut i)?
                    .parse::<usize>()
                    .map_err(|_| "--width inválido".to_owned())?
                    .clamp(32, 4096);
            }
            "--height" => {
                stream_h = next_val(&mut i)?
                    .parse::<usize>()
                    .map_err(|_| "--height inválido".to_owned())?
                    .clamp(32, 4096);
            }
            "--frames" => {
                frames = next_val(&mut i)?
                    .parse::<u32>()
                    .map_err(|_| "--frames inválido".to_owned())?
                    .max(4);
            }
            "--fps" => {
                fps = next_val(&mut i)?
                    .parse::<u32>()
                    .map_err(|_| "--fps inválido".to_owned())?
                    .clamp(15, 240);
            }
            "--scale" => {
                scale_pct = next_val(&mut i)?
                    .parse::<u32>()
                    .map_err(|_| "--scale inválido".to_owned())?
                    .clamp(10, 100);
            }
            "--aa" => {
                aa = next_val(&mut i)?
                    .parse::<u32>()
                    .map_err(|_| "--aa inválido".to_owned())?
                    .clamp(1, 4);
            }
            "--jitter" => {
                let v = next_val(&mut i)?;
                jitter = IpcJitterMode::parse(&v)
                    .ok_or_else(|| "--jitter: off | projection | rotation".to_owned())?;
            }
            other => return Err(format!("opción desconocida en export: {other}")),
        }
        i += 1;
    }

    let rw = ((stream_w as u32 * scale_pct).div_ceil(100)).max(16) as usize;
    let rh = ((stream_h as u32 * scale_pct).div_ceil(100)).max(16) as usize;
    // Quest 3S-like asymmetric stereo FOVs (~96 deg/eye).
    let base_l = EyeIntrinsics {
        tan_left: -1.05,
        tan_right: 1.0,
        tan_up: 1.0,
        tan_down: -1.05,
        width: rw,
        height: rh,
    };
    let base_r = EyeIntrinsics {
        tan_left: -1.0,
        tan_right: 1.05,
        tan_up: 1.0,
        tan_down: -1.05,
        width: rw,
        height: rh,
    };
    let unit_per_px = (base_l.tan_right - base_l.tan_left) / stream_w as f32;
    let comment = format!(
        "hsaa-lab export: scene={} scale={}% jitter={}",
        kind.name(),
        scale_pct,
        jitter.as_str()
    );
    let mut writer =
        HsaaRecordingWriter::create(&dir, fps, (stream_w, stream_h), &[base_l, base_r], &comment)
            .map_err(|e| e.to_string())?;
    let mut seq = JitterSequence::new(snail_hsaa::LIVE_PHASES);
    let mut sbs = vec![0_u8; rw * 2 * rh * 3];
    let frame_step_ns = 1_000_000_000_u64 / u64::from(fps);
    let is_lin = kind.is_linear();
    let to_srgb_byte = |c: f32| -> u8 { quantize(if is_lin { linear_to_srgb(c) } else { c }) };

    for f in 0..frames {
        let q = head(kind, f);
        let world = World::at_frame(kind, f, unit_per_px);
        let (rq, lk, rk, jl, jr) = match jitter {
            IpcJitterMode::Off => (q, base_l, base_r, [0.0; 4], [0.0; 4]),
            IpcJitterMode::Projection => {
                let j = seq.advance();
                let kl = jitter_tangents(base_l, j);
                let kr = jitter_tangents(base_r, j);
                (
                    q,
                    kl,
                    kr,
                    [
                        kl.tan_left - base_l.tan_left,
                        base_l.tan_up - kl.tan_up,
                        0.0,
                        0.0,
                    ],
                    [
                        kr.tan_left - base_r.tan_left,
                        base_r.tan_up - kr.tan_up,
                        0.0,
                        0.0,
                    ],
                )
            }
            IpcJitterMode::Rotation => {
                let j = seq.advance();
                let qj = jitter_rotation(base_l, j);
                let rq = (q * qj).normalized().unwrap_or(q);
                (rq, base_l, base_r, qj.0, qj.0)
            }
        };
        let left_img = render(&world, lk, rq, aa);
        let right_img = render(&world, rk, rq, aa);

        let row_bytes = rw * 2 * 3;
        for y in 0..rh {
            let row = &mut sbs[y * row_bytes..][..row_bytes];
            for x in 0..rw {
                let lp = left_img.pixels()[y * rw + x];
                let lo = x * 3;
                row[lo] = to_srgb_byte(lp[0]);
                row[lo + 1] = to_srgb_byte(lp[1]);
                row[lo + 2] = to_srgb_byte(lp[2]);

                let rp = right_img.pixels()[y * rw + x];
                let ro = (rw + x) * 3;
                row[ro] = to_srgb_byte(rp[0]);
                row[ro + 1] = to_srgb_byte(rp[1]);
                row[ro + 2] = to_srgb_byte(rp[2]);
            }
        }
        writer
            .push(
                &HsaaRecordingFrame {
                    file: String::new(),
                    frame_id: u64::from(f) + 1,
                    render_ns: (u64::from(f) + 1) * frame_step_ns,
                    config_revision: 1,
                    reference_space_generation: 1,
                    spatial_revision: 1,
                    position: [0.0, 1.7, 0.0],
                    orientation: q,
                    left_jitter_mode: jitter,
                    left_jitter_data: jl,
                    right_jitter_mode: jitter,
                    right_jitter_data: jr,
                    vk_shader_gpu_ns: 0,
                    vaapi_encode_ns: 0,
                },
                &sbs,
            )
            .map_err(|e| e.to_string())?;
    }
    let written = writer.finish().map_err(|e| e.to_string())?;
    println!(
        "HSAA export: {} cuadros ({}×{}/ojo @ {} Hz, escala {}%, jitter {}) en {}",
        written,
        rw,
        rh,
        fps,
        scale_pct,
        jitter.as_str(),
        dir.display()
    );
    Ok(())
}

fn main() {
    let raw_args: Vec<String> = std::env::args().skip(1).collect();
    if let Some(sub) = raw_args.first().map(String::as_str) {
        if sub == "bench" {
            let bench_args = match av1_bench::BenchArgs::parse(&raw_args[1..]) {
                Ok(a) => a,
                Err(msg) => {
                    if msg.starts_with("hsaa-lab bench") {
                        println!("{msg}");
                        return;
                    }
                    eprintln!("error: {msg}");
                    std::process::exit(2);
                }
            };
            if let Err(e) = av1_bench::run_bench(&bench_args) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
            return;
        }
        if sub == "export" {
            if let Err(e) = run_export(&raw_args[1..]) {
                eprintln!("error: {e}");
                std::process::exit(1);
            }
            return;
        }
    }

    let args = match parse() {
        Ok(a) => a,
        Err(e) => {
            eprintln!("error: {e}\n\n{HELP}");
            std::process::exit(2);
        }
    };
    if let Some(dir) = &args.dump {
        if let Err(e) = std::fs::create_dir_all(dir) {
            eprintln!("error: no se pudo crear {}: {e}", dir.display());
            std::process::exit(1);
        }
    }

    // Quest 3S-like eye: ~96° horizontal, slightly asymmetric.
    let out_k = EyeIntrinsics {
        tan_left: -1.05,
        tan_right: 1.0,
        tan_up: 1.0,
        tan_down: -1.05,
        width: args.size,
        height: args.size,
    };
    let unit_per_px = (out_k.tan_right - out_k.tan_left) / args.size as f32;
    let base_cfg = match args.preset {
        Some(PresetMode::Default) => HsaaConfig::default(),
        Some(PresetMode::LiveNoJitter) => HsaaConfig::live_no_jitter(),
        Some(PresetMode::LiveJittered) => HsaaConfig::live_jittered(),
        None => {
            if args.jitter == JitterMode::Off && args.motion == MotionMode::None {
                HsaaConfig::live_no_jitter()
            } else {
                HsaaConfig::default()
            }
        }
    };
    let build_cfg = |linear_input: bool| HsaaConfig {
        max_history_weight: args.history.unwrap_or(base_cfg.max_history_weight),
        clip_gamma: args.gamma.unwrap_or(base_cfg.clip_gamma),
        clip_gamma_static: args.gamma_static.unwrap_or(base_cfg.clip_gamma_static),
        clip_weight_falloff: args.falloff.unwrap_or(base_cfg.clip_weight_falloff),
        clip_reset_ratio: args.reset_ratio.unwrap_or(base_cfg.clip_reset_ratio),
        min_blend_alpha: args.min_alpha.unwrap_or(base_cfg.min_blend_alpha),
        min_clipped_weight: args.min_clip_w.unwrap_or(base_cfg.min_clipped_weight),
        luma_reactivity: args.reactivity.unwrap_or(base_cfg.luma_reactivity),
        tight_2x2: args.tight_2x2.unwrap_or(base_cfg.tight_2x2),
        edge_directed: args.edge_directed.unwrap_or(base_cfg.edge_directed),
        radius_scale: args.radius.unwrap_or(base_cfg.radius_scale),
        jitter_phases: args.phases.unwrap_or_else(|| {
            if args.jitter == JitterMode::Off {
                base_cfg.jitter_phases
            } else if matches!(args.preset, Some(PresetMode::LiveJittered)) {
                snail_hsaa::LIVE_PHASES
            } else {
                snail_hsaa::DEFAULT_PHASES
            }
        }),
        linear_input,
        ..base_cfg
    };
    let cfg_summary = build_cfg(false);

    println!(
        "HSAA lab — salida {s}×{s}/ojo, {f} cuadros (puntúa desde {w}), jitter {j:?} {p} fases, AA {aa}×{aa}, vectores {m:?}, historial {h}, γ {g}/{gs} quieto, caída {fo} desde {rr}, minα {ma}, sueloW {mcw}, react {lr}, tight2x2 {t2}, edge {ed}, radio ×{r}",
        s = args.size,
        f = args.frames,
        w = args.warmup,
        j = args.jitter,
        p = cfg_summary.jitter_phases,
        aa = args.aa,
        m = args.motion,
        h = cfg_summary.max_history_weight,
        g = cfg_summary.clip_gamma,
        gs = cfg_summary.clip_gamma_static,
        fo = cfg_summary.clip_weight_falloff,
        rr = cfg_summary.clip_reset_ratio,
        ma = cfg_summary.min_blend_alpha,
        mcw = cfg_summary.min_clipped_weight,
        lr = cfg_summary.luma_reactivity,
        t2 = cfg_summary.tight_2x2,
        ed = cfg_summary.edge_directed,
        r = cfg_summary.radius_scale,
    );
    println!();
    println!(
        "{:<11} {:>6} {:>10} | {:>8} {:>9} | {:>8} {:>9} | {:>8} {:>9} | {:>9} {:>9}",
        "escena",
        "escala",
        "render",
        "bil dB",
        "bil parp",
        "lcz dB",
        "lcz parp",
        "hsaa dB",
        "hsaa parp",
        "Δparp",
        "ms hsaa"
    );

    for &kind in &args.scenes {
        struct PerScale {
            pct: u32,
            render_k: EyeIntrinsics,
            seq: JitterSequence,
            hsaa: Hsaa,
            methods: [Method; 3],
            stats: [f64; 3],
        }
        let cfg = build_cfg(kind.is_linear());
        let seq_phases =
            args.phases
                .unwrap_or(if matches!(args.preset, Some(PresetMode::LiveJittered)) {
                    snail_hsaa::LIVE_PHASES
                } else {
                    snail_hsaa::DEFAULT_PHASES
                });
        let mut per: Vec<PerScale> = args
            .scales
            .iter()
            .map(|&pct| {
                let rw = ((args.size as u32 * pct).div_ceil(100)).max(8) as usize;
                PerScale {
                    pct,
                    render_k: out_k.scaled_to(rw, rw),
                    seq: JitterSequence::new(seq_phases),
                    hsaa: Hsaa::new(cfg),
                    methods: [
                        Method::new("bilinear"),
                        Method::new("lanczos+cas"),
                        Method::new("hsaa"),
                    ],
                    stats: [0.0; 3],
                }
            })
            .collect();

        let mut ref_ring: VecDeque<Image> = VecDeque::with_capacity(7);
        let mut prev_world = World::at_frame(kind, 0, unit_per_px);
        for f in 0..args.frames {
            let q = head(kind, f);
            let world = World::at_frame(kind, f, unit_per_px);
            let reference = render(&world, out_k, q, 4);
            let scored = f >= args.warmup;
            let out_view = EyeView::new(q, out_k);
            let ref_prev = ref_ring.back();
            // Moving/disoccluded wake region to expose trails that whole-image PSNR hides.
            let region = if kind == SceneKind::Object {
                world.disc.map(|_| {
                    let back = World::at_frame(kind, f.saturating_sub(6), unit_per_px);
                    let centers: Vec<[f32; 2]> = [world.disc, back.disc]
                        .into_iter()
                        .flatten()
                        .filter_map(|c| out_k.project(q.conjugate().rotate([c[0], c[1], -1.0])))
                        .collect();
                    let r = world.disc_radius / unit_per_px + 24.0;
                    (0..out_k.width * out_k.height)
                        .map(|i| {
                            let x = (i % out_k.width) as f32 + 0.5;
                            let y = (i / out_k.width) as f32 + 0.5;
                            centers.iter().any(|c| (x - c[0]).hypot(y - c[1]) < r)
                        })
                        .collect::<Vec<bool>>()
                })
            } else if kind.has_wake() {
                ref_ring.front().map(|older| {
                    let prev_img = ref_prev.unwrap_or(older);
                    reference
                        .pixels()
                        .iter()
                        .zip(prev_img.pixels())
                        .zip(older.pixels())
                        .map(|((cur, p1), p6)| {
                            (0..3).any(|c| {
                                (cur[c] - p1[c]).abs() > 0.02 || (cur[c] - p6[c]).abs() > 0.02
                            })
                        })
                        .collect::<Vec<bool>>()
                })
            } else {
                None
            };
            let motion = match args.motion {
                MotionMode::Ideal if f > 0 => ideal_motion(&world, &prev_world, &out_view, 16),
                _ => None,
            };

            for ps in &mut per {
                // Baselines: what the game renders today (no jitter).
                let plain = render(&world, ps.render_k, q, args.aa);
                let t = Instant::now();
                let b = baseline::bilinear(&plain, args.size, args.size);
                ps.methods[0].time += t.elapsed();
                ps.methods[0].record(
                    b,
                    &reference,
                    ref_prev,
                    region.as_deref(),
                    kind.is_linear(),
                    args.flip,
                    scored,
                );
                let t = Instant::now();
                let l = baseline::lanczos_cas(&plain, args.size, args.size, 0.8);
                ps.methods[1].time += t.elapsed();
                ps.methods[1].record(
                    l,
                    &reference,
                    ref_prev,
                    region.as_deref(),
                    kind.is_linear(),
                    args.flip,
                    scored,
                );

                // HSAA: the game renders with our jitter.
                let j = if args.jitter == JitterMode::Off {
                    snail_hsaa::Jitter::ZERO
                } else {
                    ps.seq.advance()
                };
                let (rq, rk) = match args.jitter {
                    JitterMode::Projection => (q, jitter_tangents(ps.render_k, j)),
                    JitterMode::Rotation => (q * jitter_rotation(ps.render_k, j), ps.render_k),
                    JitterMode::Off => (q, ps.render_k),
                };
                let jittered = render(&world, rk, rq, args.aa);
                let t = Instant::now();
                let out = ps
                    .hsaa
                    .process(&FrameInput {
                        color: &jittered,
                        render_view: EyeView::new(rq, rk),
                        output_view: out_view,
                        motion: motion.as_ref(),
                        reset: false,
                    })
                    .expect("valid frame")
                    .clone();
                ps.methods[2].time += t.elapsed();
                ps.methods[2].record(
                    out,
                    &reference,
                    ref_prev,
                    region.as_deref(),
                    kind.is_linear(),
                    args.flip,
                    scored,
                );
                if scored {
                    let st = ps.hsaa.stats();
                    ps.stats[0] += f64::from(st.history_fraction);
                    ps.stats[1] += f64::from(st.clipped_fraction);
                    ps.stats[2] += f64::from(st.mean_weight);
                }
            }
            prev_world = world;
            if ref_ring.len() == 6 {
                ref_ring.pop_front();
            }
            ref_ring.push_back(reference);
        }

        for ps in &per {
            let s = |i: usize| {
                let sc = &ps.methods[i].score;
                let n = f64::from(sc.n.max(1));
                (sc.psnr / n, sc.flicker / n)
            };
            let (bp, bf) = s(0);
            let (lp, lf) = s(1);
            let (hp, hf) = s(2);
            let delta = if lf > 0.0 {
                (hf - lf) / lf * 100.0
            } else {
                0.0
            };
            let ms = ps.methods[2].time.as_secs_f64() * 1000.0 / f64::from(args.frames);
            let scored_n = f64::from(args.frames - args.warmup);
            println!(
                "{:<11} {:>5}% {:>10} | {:>8.2} {:>9.2} | {:>8.2} {:>9.2} | {:>8.2} {:>9.2} | {:>8.0}% {:>9.1} | hist {:.2} recorte {:.2} peso {:.2}{}",
                kind.name(),
                ps.pct,
                format!("{}×{}", ps.render_k.width, ps.render_k.height),
                bp,
                bf,
                lp,
                lf,
                hp,
                hf,
                delta,
                ms,
                ps.stats[0] / scored_n,
                ps.stats[1] / scored_n,
                ps.stats[2] / scored_n,
                if args.flip {
                    format!(
                        " | FLIP {:.3}/{:.3}/{:.3}",
                        ps.methods[0].score.flip / scored_n,
                        ps.methods[1].score.flip / scored_n,
                        ps.methods[2].score.flip / scored_n,
                    )
                } else {
                    String::new()
                }
            );
            if kind.has_wake() {
                let r = |i: usize| {
                    psnr_from(ps.methods[i].score.region_se, ps.methods[i].score.region_px)
                };
                let w = |i: usize| {
                    let sc = &ps.methods[i].score;
                    let n = f64::from(sc.wake_n.max(1));
                    (sc.wake_mae / n, sc.wake_p99_sum / n, sc.wake_p99_max)
                };
                let (bm, bp99, bmx) = w(0);
                let (lm, lp99, lmx) = w(1);
                let (hm, hp99, hmx) = w(2);
                println!(
                    "{:<11} {:>6} {:>10} |   estela: bil {:.2} dB ({:.1}/{:.1} max {:.1}), lcz {:.2} dB ({:.1}/{:.1} max {:.1}), hsaa {:.2} dB ({:.1}/{:.1} max {:.1}) [sRGB MAE/p99]",
                    "", "", "", r(0), bm, bp99, bmx, r(1), lm, lp99, lmx, r(2), hm, hp99, hmx
                );
            }
            if let Some(dir) = &args.dump {
                for m in &ps.methods {
                    if let Some(img) = &m.prev {
                        let p = dir.join(format!("{}_{}_{}.ppm", kind.name(), ps.pct, m.name));
                        if let Err(e) = write_ppm(&p, img) {
                            eprintln!("aviso: {}: {e}", p.display());
                        }
                    }
                }
            }
        }
        if let (Some(dir), Some(r)) = (&args.dump, ref_ring.back()) {
            let p = dir.join(format!("{}_referencia.ppm", kind.name()));
            if let Err(e) = write_ppm(&p, r) {
                eprintln!("aviso: {}: {e}", p.display());
            }
        }
    }
    println!();
    println!("dB: PSNR frente a la referencia supermuestreada (más es mejor). parp: parpadeo temporal en unidades de luma 0..255 (menos es mejor). Δparp: HSAA frente a lanczos+cas. ms: CPU de referencia, no GPU.");
    let _ = Quat::IDENTITY;
}
