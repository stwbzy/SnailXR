//! Real-GPU + VA-API post-AV1 8 Mbps replay benchmark (plan HSAA-0 / Phase 5).
//!
//! Takes an `snailxr-hsaa-recording 1` directory (either a real VRChat capture
//! from `snail-server --hsaa-record` / `ctl hsaa-record` or an exported
//! full-resolution sequence from `hsaa-lab export`), replays it through
//! `ZeroCopyVaapiSession` (`DynamicSbsNv12Pipeline` + `StereoHsaa` +
//! VA-API AV1/HEVC/H264 hardware encoder), streams the compressed bitstream
//! frame-by-frame through `ffmpeg` (`bt709` limited → `rgb24` full range),
//! and scores post-codec PSNR, FLIP, temporal flicker (`Δparp`), wake sRGB
//! MAE/p99, edge/text acutance, actual bitrate (Mbps), and real
//! `vk_shader_gpu_ns`. Memory footprint stays bounded (~100–250 MB) regardless
//! of recording length.

use std::collections::VecDeque;
use std::fs::{self, File};
use std::io::{BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use snail_core::{ClockDomain, FrameId, TimestampNs};
use snail_gpu::{
    supports_zero_copy_codec, CompositorRenderParams, ExportedDmaBufRgba, GpuDevice,
    ResampleQuality, VaapiCodec, ZeroCopyVaapiSession,
};
use snail_hsaa::color::luma;
use snail_hsaa::image::quantize;
use snail_hsaa::{
    edge_acutance, flicker, flip_mean, jitter_rotation, jitter_tangents, linear_to_srgb, psnr,
    srgb_to_linear, wake_error_srgb, EyeIntrinsics, EyeView, Image, Jitter, JitterSequence, Quat,
    ViewMap, LIVE_PHASES, VR_DEFAULT_PPD,
};
use snail_local_ipc::{JitterMode, SubmitEyeMsg};
use snail_timing::SamplingFilter;

use crate::recording::{write_ppm_p6, HsaaRecording};

#[derive(Clone, Debug)]
pub struct BenchArgs {
    pub dir: PathBuf,
    pub render_node: String,
    pub codec: VaapiCodec,
    pub bitrate_mbps: f32,
    pub scales: Option<Vec<u32>>,
    pub native: bool,
    pub jitter: JitterMode,
    pub warmup: usize,
    pub max_frames: Option<usize>,
    pub flip_stride: usize,
    pub ppd: f32,
    pub both_eyes: bool,
    pub dump: Option<PathBuf>,
    pub keep_video: bool,
    pub gate: bool,
}

impl BenchArgs {
    pub fn parse(args: &[String]) -> Result<Self, String> {
        let mut dir: Option<PathBuf> = None;
        let mut render_node = "/dev/dri/renderD128".to_owned();
        let mut codec = VaapiCodec::Av1;
        let mut bitrate_mbps = 8.0_f32;
        let mut scales: Option<Vec<u32>> = None;
        let mut native = false;
        let mut jitter = JitterMode::Off;
        let mut warmup = 16_usize;
        let mut max_frames: Option<usize> = None;
        let mut flip_stride = 8_usize;
        let mut ppd = VR_DEFAULT_PPD;
        let mut both_eyes = false;
        let mut dump: Option<PathBuf> = None;
        let mut keep_video = false;
        let mut gate = false;

        let mut i = 0_usize;
        while i < args.len() {
            let arg = args[i].as_str();
            let next_val = |idx: &mut usize| -> Result<String, String> {
                *idx += 1;
                args.get(*idx)
                    .cloned()
                    .ok_or_else(|| format!("falta el valor de {arg}"))
            };
            match arg {
                "--help" | "-h" => {
                    return Err(BENCH_HELP.to_owned());
                }
                "--node" | "--render-node" => render_node = next_val(&mut i)?,
                "--codec" => {
                    let v = next_val(&mut i)?;
                    codec = match v.as_str() {
                        "av1" => VaapiCodec::Av1,
                        "hevc" | "h265" => VaapiCodec::Hevc,
                        "avc" | "h264" => VaapiCodec::H264,
                        _ => return Err(format!("--codec inválido '{v}' (av1 | hevc | h264)")),
                    };
                }
                "--bitrate-mbps" | "--mbps" => {
                    let v = next_val(&mut i)?;
                    bitrate_mbps = v
                        .parse::<f32>()
                        .map_err(|_| "--bitrate-mbps: número inválido".to_owned())?
                        .clamp(1.0, 100.0);
                }
                "--scales" => {
                    let v = next_val(&mut i)?;
                    let parsed = v
                        .split(',')
                        .map(|t| {
                            t.parse::<u32>()
                                .map_err(|_| "--scales: entero inválido".to_owned())
                                .and_then(|s| {
                                    if (10..=100).contains(&s) {
                                        Ok(s)
                                    } else {
                                        Err("--scales debe estar entre 10 y 100".to_owned())
                                    }
                                })
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    scales = Some(parsed);
                }
                "--native" => native = true,
                "--jitter" => {
                    let v = next_val(&mut i)?;
                    jitter = JitterMode::parse(&v)
                        .ok_or_else(|| "--jitter: off | projection | rotation".to_owned())?;
                }
                "--warmup" => {
                    let v = next_val(&mut i)?;
                    warmup = v
                        .parse::<usize>()
                        .map_err(|_| "--warmup: entero inválido".to_owned())?;
                }
                "--frames" | "--max-frames" => {
                    let v = next_val(&mut i)?;
                    max_frames = Some(
                        v.parse::<usize>()
                            .map_err(|_| "--frames: entero inválido".to_owned())?
                            .max(4),
                    );
                }
                "--flip-stride" => {
                    let v = next_val(&mut i)?;
                    flip_stride = v
                        .parse::<usize>()
                        .map_err(|_| "--flip-stride: entero inválido".to_owned())?
                        .max(1);
                }
                "--ppd" => {
                    let v = next_val(&mut i)?;
                    ppd = v
                        .parse::<f32>()
                        .map_err(|_| "--ppd: número inválido".to_owned())?
                        .clamp(4.0, 60.0);
                }
                "--both-eyes" => both_eyes = true,
                "--dump" => dump = Some(PathBuf::from(next_val(&mut i)?)),
                "--keep-video" => keep_video = true,
                "--gate" => gate = true,
                flag if flag.starts_with("--") => {
                    return Err(format!("opción desconocida en bench: {flag}"));
                }
                path => {
                    if dir.is_some() {
                        return Err(format!("argumento posicional extra: {path}"));
                    }
                    dir = Some(PathBuf::from(path));
                }
            }
            i += 1;
        }
        let dir = dir.ok_or_else(|| format!("falta <dir>\n\n{BENCH_HELP}"))?;
        Ok(Self {
            dir,
            render_node,
            codec,
            bitrate_mbps,
            scales,
            native,
            jitter,
            warmup,
            max_frames,
            flip_stride,
            ppd,
            both_eyes,
            dump,
            keep_video,
            gate,
        })
    }
}

pub const BENCH_HELP: &str = "\
hsaa-lab bench <dir> [opciones] — banco GPU real + post-AV1 sobre grabaciones v1

Opciones:
  --node PATH         nodo VA-API DRM (/dev/dri/renderD128)
  --codec C           av1 | hevc | h264 (av1)
  --bitrate-mbps M    tasa objetivo en Mbps (8)
  --scales A,B,..     reescalado offline desde captura 100 % (por defecto 20,35,50 si 100 %)
  --native            reproducir tal cual las texturas y jitter grabados (sin referencia 100 %)
  --jitter MODO       off | projection | rotation para --scales (off)
  --warmup N          cuadros iniciales sin puntuar (16)
  --frames N          limitar cuadros procesados (todos)
  --flip-stride N     evaluar FLIP y agudeza cada N cuadros puntuados (8)
  --ppd V             píxeles/grado para FLIP (18.0 ≈ Quest 3S)
  --both-eyes         puntuar ojo derecho además del izquierdo
  --dump DIR          guardar último cuadro lado a lado (PPM) y recortes 512×512
  --keep-video        conservar ficheros .ivf/.h265/.h264 en --dump DIR
  --gate              comprobar criterios de éxito HSAA-0 / §6 al finalizar";

fn codec_name(codec: VaapiCodec) -> &'static str {
    match codec {
        VaapiCodec::Av1 => "av1",
        VaapiCodec::Hevc => "hevc",
        VaapiCodec::H264 => "h264",
    }
}

fn codec_ext(codec: VaapiCodec) -> &'static str {
    match codec {
        VaapiCodec::Av1 => "ivf",
        VaapiCodec::Hevc => "h265",
        VaapiCodec::H264 => "h264",
    }
}

/// Writes an IVF container header + frames for raw OBU AV1 access units, or raw Annex-B bytes.
fn write_encoded_bitstream(
    path: &Path,
    codec: VaapiCodec,
    width: u32,
    height: u32,
    fps_num: u32,
    access_units: &[Vec<u8>],
) -> Result<(), String> {
    let file = File::create(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut w = BufWriter::new(file);
    if codec == VaapiCodec::Av1 {
        let mut hdr = [0_u8; 32];
        hdr[0..4].copy_from_slice(b"DKIF");
        hdr[4..6].copy_from_slice(&0_u16.to_le_bytes());
        hdr[6..8].copy_from_slice(&32_u16.to_le_bytes());
        hdr[8..12].copy_from_slice(b"AV01");
        hdr[12..14].copy_from_slice(&(width as u16).to_le_bytes());
        hdr[14..16].copy_from_slice(&(height as u16).to_le_bytes());
        hdr[16..20].copy_from_slice(&fps_num.to_le_bytes());
        hdr[20..24].copy_from_slice(&1_u32.to_le_bytes());
        hdr[24..28].copy_from_slice(&(access_units.len() as u32).to_le_bytes());
        hdr[28..32].copy_from_slice(&0_u32.to_le_bytes());
        w.write_all(&hdr)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        for (pts, au) in access_units.iter().enumerate() {
            let mut fh = [0_u8; 12];
            fh[0..4].copy_from_slice(&(au.len() as u32).to_le_bytes());
            fh[4..12].copy_from_slice(&(pts as u64).to_le_bytes());
            w.write_all(&fh)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            w.write_all(au)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
    } else {
        for au in access_units {
            w.write_all(au)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
    }
    w.flush().map_err(|e| format!("{}: {e}", path.display()))
}

/// Streams decoded BT.709 full-range sRGB RGB24 SBS frames one-by-one from `ffmpeg`.
fn stream_decode_bitstream(
    path: &Path,
    codec: VaapiCodec,
    width: u32,
    height: u32,
    expected_frames: usize,
    mut on_frame: impl FnMut(usize, &[u8]) -> Result<(), String>,
) -> Result<(), String> {
    let mut cmd = Command::new("ffmpeg");
    cmd.args(["-v", "error"]);
    if codec == VaapiCodec::Hevc {
        cmd.args(["-f", "hevc"]);
    } else if codec == VaapiCodec::H264 {
        cmd.args(["-f", "h264"]);
    }
    cmd.arg("-i")
        .arg(path)
        .args([
            "-vf",
            "scale=in_color_matrix=bt709:in_range=tv:out_range=pc",
            "-pix_fmt",
            "rgb24",
            "-f",
            "rawvideo",
            "-",
        ])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let mut child = cmd
        .spawn()
        .map_err(|e| format!("no se pudo ejecutar ffmpeg ({e})"))?;
    let stdout = child.stdout.take().ok_or("ffmpeg stdout no disponible")?;
    let mut stderr_pipe = child.stderr.take();
    let mut reader = BufReader::new(stdout);
    let frame_bytes = width as usize * height as usize * 3;
    let mut buf = vec![0_u8; frame_bytes];

    for f in 0..expected_frames {
        if let Err(err) = reader.read_exact(&mut buf) {
            let mut err_msg = String::new();
            if let Some(ref mut se) = stderr_pipe {
                let _ = se.read_to_string(&mut err_msg);
            }
            let _ = child.wait();
            return Err(format!(
                "ffmpeg truncó en el cuadro {f}/{expected_frames} de {}: {err} ({})",
                path.display(),
                err_msg.trim()
            ));
        }
        on_frame(f, &buf)?;
    }

    let mut trailing = [0_u8; 1];
    let has_trailing = reader.read(&mut trailing).unwrap_or(0) > 0;
    let mut err_msg = String::new();
    if let Some(ref mut se) = stderr_pipe {
        let _ = se.read_to_string(&mut err_msg);
    }
    let status = child
        .wait()
        .map_err(|e| format!("ffmpeg wait falló: {e}"))?;
    if !status.success() {
        return Err(format!(
            "ffmpeg falló decodificando {}: {}",
            path.display(),
            err_msg.trim()
        ));
    }
    if has_trailing {
        return Err(format!(
            "ffmpeg emitió bytes extra más allá de {expected_frames} cuadros"
        ));
    }
    Ok(())
}

fn sbs_rgb_to_rgba_eyes(sbs: &[u8], eye_w: usize, h: usize) -> [Vec<u8>; 2] {
    let sbs_w = eye_w * 2;
    let row_bytes = sbs_w * 3;
    let eye_bytes = eye_w * 3;
    let mut left = Vec::with_capacity(eye_w * h * 4);
    let mut right = Vec::with_capacity(eye_w * h * 4);
    for y in 0..h {
        let row = &sbs[y * row_bytes..][..row_bytes];
        for px in row[..eye_bytes].as_chunks::<3>().0 {
            left.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        for px in row[eye_bytes..].as_chunks::<3>().0 {
            right.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
    }
    [left, right]
}

/// Precomputed 8-bit sRGB → linear lookup table (`powf(2.4)` eliminated from inner loops).
fn build_srgb_lut() -> [f32; 256] {
    let mut lut = [0.0_f32; 256];
    for (i, slot) in lut.iter_mut().enumerate() {
        *slot = srgb_to_linear(i as f32 / 255.0);
    }
    lut
}

/// Bilinear sample in linear RGB directly over an SBS RGB24 byte slice for `eye` (`0` or `1`).
fn sample_sbs_eye_linear_bilinear(
    sbs: &[u8],
    src_w: usize,
    src_h: usize,
    eye: usize,
    lut: &[f32; 256],
    sx: f32,
    sy: f32,
) -> [f32; 3] {
    let w = src_w as isize;
    let h = src_h as isize;
    let fx = (sx - 0.5).clamp(0.0, (w - 1) as f32);
    let fy = (sy - 0.5).clamp(0.0, (h - 1) as f32);
    let x0 = (fx.floor() as isize).clamp(0, w - 1) as usize;
    let y0 = (fy.floor() as isize).clamp(0, h - 1) as usize;
    let x1 = (x0 + 1).min(src_w - 1);
    let y1 = (y0 + 1).min(src_h - 1);
    let tx = fx - x0 as f32;
    let ty = fy - y0 as f32;

    let row_bytes = src_w * 2 * 3;
    let eye_off = eye * src_w * 3;
    let read = |x: usize, y: usize| -> [f32; 3] {
        let base = y * row_bytes + eye_off + x * 3;
        [
            lut[sbs[base] as usize],
            lut[sbs[base + 1] as usize],
            lut[sbs[base + 2] as usize],
        ]
    };
    let c00 = read(x0, y0);
    let c10 = read(x1, y0);
    let c01 = read(x0, y1);
    let c11 = read(x1, y1);
    let mut out = [0.0_f32; 3];
    for i in 0..3 {
        let top = c00[i] + (c10[i] - c00[i]) * tx;
        let bot = c01[i] + (c11[i] - c01[i]) * tx;
        out[i] = top + (bot - top) * ty;
    }
    out
}

/// Downsamples a full-res eye from raw SBS RGB24 to `(rw, rh)` using a 3×3 linear-light box
/// filter, evaluated at pixel centers matching either unjittered or jittered frustum/orientation.
#[allow(clippy::too_many_arguments)]
fn downsample_eye_rgba8(
    sbs: &[u8],
    src_w: usize,
    src_h: usize,
    eye: usize,
    lut: &[f32; 256],
    base_k: EyeIntrinsics,
    render_k: EyeIntrinsics,
    render_view: Option<EyeView>,
    base_view: Option<EyeView>,
) -> Vec<u8> {
    let rw = render_k.width;
    let rh = render_k.height;
    let sw = src_w as f32;
    let sh = src_h as f32;
    let scale_x = sw / rw as f32;
    let scale_y = sh / rh as f32;
    let sub_offs = [-0.30_f32, 0.0, 0.30];
    let inv_n = 1.0_f32 / 9.0;

    let map = render_view
        .zip(base_view)
        .map(|(rv, bv)| ViewMap::new(&rv, &bv));
    let mut out = Vec::with_capacity(rw * rh * 4);
    for ry in 0..rh {
        for rx in 0..rw {
            let mut acc = [0.0_f32; 3];
            for &dy in &sub_offs {
                for &dx in &sub_offs {
                    let px = rx as f32 + 0.5 + dx;
                    let py = ry as f32 + 0.5 + dy;
                    let (sx, sy) = match &map {
                        Some(m) => {
                            let [bx, by] = m.map(px, py).unwrap_or([px * scale_x, py * scale_y]);
                            (
                                bx * (sw / base_k.width as f32),
                                by * (sh / base_k.height as f32),
                            )
                        }
                        None => (px * scale_x, py * scale_y),
                    };
                    let lin = sample_sbs_eye_linear_bilinear(sbs, src_w, src_h, eye, lut, sx, sy);
                    for c in 0..3 {
                        acc[c] += lin[c];
                    }
                }
            }
            out.push(quantize(linear_to_srgb(acc[0] * inv_n)));
            out.push(quantize(linear_to_srgb(acc[1] * inv_n)));
            out.push(quantize(linear_to_srgb(acc[2] * inv_n)));
            out.push(255);
        }
    }
    out
}

#[derive(Clone, Copy)]
struct MethodPreset {
    name: &'static str,
    filter: SamplingFilter,
    quality: ResampleQuality,
    sharpness_mille: u16,
    use_jitter: bool,
}

const PRESETS: [MethodPreset; 3] = [
    MethodPreset {
        name: "bilinear",
        filter: SamplingFilter::Bypass,
        quality: ResampleQuality::Bilinear,
        sharpness_mille: 0,
        use_jitter: false,
    },
    MethodPreset {
        name: "lanczos+cas",
        filter: SamplingFilter::Lanczos2Cas,
        quality: ResampleQuality::Lanczos2Cas,
        sharpness_mille: 800,
        use_jitter: false,
    },
    MethodPreset {
        name: "hsaa",
        filter: SamplingFilter::Lanczos2Cas,
        quality: ResampleQuality::Hsaa,
        sharpness_mille: 0,
        use_jitter: true,
    },
];

struct MethodStats {
    name: &'static str,
    psnr_sum: f64,
    flip_sum: f64,
    flip_n: usize,
    flicker_sum: f64,
    wake_mae_sum: f64,
    wake_p99_sum: f64,
    wake_p99_max: f64,
    wake_n: usize,
    edge_acutance_sum: f64,
    edge_psnr_sum: f64,
    edge_n: usize,
    native_shimmer_sum: f64,
    native_edge_sum: f64,
    scored_n: usize,
    flicker_n: usize,
    mbps: f64,
    gpu_ns: Vec<u64>,
    enc_ns: Vec<u64>,
    last_eyes: Option<[Image; 2]>,
}

impl MethodStats {
    fn new(name: &'static str) -> Self {
        Self {
            name,
            psnr_sum: 0.0,
            flip_sum: 0.0,
            flip_n: 0,
            flicker_sum: 0.0,
            wake_mae_sum: 0.0,
            wake_p99_sum: 0.0,
            wake_p99_max: 0.0,
            wake_n: 0,
            edge_acutance_sum: 0.0,
            edge_psnr_sum: 0.0,
            edge_n: 0,
            native_shimmer_sum: 0.0,
            native_edge_sum: 0.0,
            scored_n: 0,
            flicker_n: 0,
            mbps: 0.0,
            gpu_ns: Vec::new(),
            enc_ns: Vec::new(),
            last_eyes: None,
        }
    }

    fn avg_psnr(&self) -> f64 {
        self.psnr_sum / self.scored_n.max(1) as f64
    }

    fn avg_flip(&self) -> f64 {
        self.flip_sum / self.flip_n.max(1) as f64
    }

    fn avg_flicker(&self) -> f64 {
        self.flicker_sum / self.flicker_n.max(1) as f64
    }

    fn avg_native_shimmer(&self) -> f64 {
        self.native_shimmer_sum / self.flicker_n.max(1) as f64
    }

    fn gpu_percentiles_ms(&self) -> (f64, f64, f64) {
        if self.gpu_ns.is_empty() {
            return (0.0, 0.0, 0.0);
        }
        let mut s = self.gpu_ns.clone();
        s.sort_unstable();
        let best = s[0] as f64 / 1e6;
        let p50 = s[s.len() / 2] as f64 / 1e6;
        let p95 = s[((s.len() - 1) * 95) / 100] as f64 / 1e6;
        (best, p50, p95)
    }

    fn enc_p50_ms(&self) -> f64 {
        if self.enc_ns.is_empty() {
            return 0.0;
        }
        let mut s = self.enc_ns.clone();
        s.sort_unstable();
        s[s.len() / 2] as f64 / 1e6
    }
}

/// Auto-detects moving / disoccluded pixels where scene ground truth changed across 1 or 6 frames.
fn compute_wake_mask(reference: &Image, prev: &Image, older: &Image) -> Option<Vec<bool>> {
    let mut mask = Vec::with_capacity(reference.pixels().len());
    let mut any = false;
    for ((cur, p1), p6) in reference
        .pixels()
        .iter()
        .zip(prev.pixels())
        .zip(older.pixels())
    {
        let diff = (0..3).any(|c| (cur[c] - p1[c]).abs() > 0.03 || (cur[c] - p6[c]).abs() > 0.03);
        if diff {
            any = true;
        }
        mask.push(diff);
    }
    any.then_some(mask)
}

/// Computes rotation-compensated temporal shimmer (`0..=255` sRGB luma) on native captures
/// where no 100 % ground truth is available: warps `prev_out` into `cur_out`'s view using
/// head orientation homography and ignores the top 15 % largest scene-motion differences.
fn rotation_compensated_shimmer(
    prev_out: &Image,
    cur_out: &Image,
    prev_q: Quat,
    cur_q: Quat,
    k: EyeIntrinsics,
) -> f64 {
    let map = ViewMap::new(&EyeView::new(cur_q, k), &EyeView::new(prev_q, k));
    let mut diffs = Vec::with_capacity(cur_out.pixels().len());
    let w = k.width;
    let h = k.height;
    let margin = 16_usize.min(w / 8).min(h / 8);
    for y in margin..h.saturating_sub(margin) {
        for x in margin..w.saturating_sub(margin) {
            if let Some([px, py]) = map.map(x as f32 + 0.5, y as f32 + 0.5) {
                if px >= 1.0 && px < (w - 1) as f32 && py >= 1.0 && py < (h - 1) as f32 {
                    let prev_rgb = prev_out.bilinear(px, py);
                    let cur_rgb = cur_out.pixels()[y * w + x];
                    diffs.push((luma(cur_rgb) - luma(prev_rgb)).abs() * 255.0);
                }
            }
        }
    }
    if diffs.is_empty() {
        return 0.0;
    }
    diffs.sort_by(f32::total_cmp);
    let keep = ((diffs.len() as f64) * 0.85).ceil() as usize;
    let kept = &diffs[..keep.max(1)];
    kept.iter().map(|&v| f64::from(v)).sum::<f64>() / kept.len() as f64
}

fn image_edge_contrast(img: &Image) -> f64 {
    let w = img.width();
    let h = img.height();
    if w < 2 || h < 2 {
        return 0.0;
    }
    let y_buf: Vec<f32> = img.pixels().iter().map(|&p| luma(p) * 255.0).collect();
    let mut sum = 0.0_f64;
    let mut count = 0_usize;
    for y in 0..h - 1 {
        let row = &y_buf[y * w..][..w];
        let next = &y_buf[(y + 1) * w..][..w];
        for x in 0..w - 1 {
            sum += f64::from((row[x] - row[x + 1]).abs() + (row[x] - next[x]).abs());
            count += 1;
        }
    }
    sum / count.max(1) as f64
}

fn dump_comparison_ppms(
    dir: &Path,
    tag: &str,
    ref_eye: Option<&Image>,
    results: &[MethodStats],
) -> Result<(), String> {
    fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let mut panels: Vec<&Image> = Vec::new();
    if let Some(r) = ref_eye {
        panels.push(r);
    }
    for m in results {
        if let Some(eyes) = &m.last_eyes {
            panels.push(&eyes[0]);
        }
    }
    if panels.is_empty() {
        return Ok(());
    }
    let pw = panels[0].width();
    let ph = panels[0].height();
    let total_w = pw * panels.len();
    let mut strip = vec![0_u8; total_w * ph * 3];
    for y in 0..ph {
        for (pi, panel) in panels.iter().enumerate() {
            for x in 0..pw {
                let src = panel.pixels()[y * pw + x];
                let dst = (y * total_w + pi * pw + x) * 3;
                strip[dst] = quantize(src[0]);
                strip[dst + 1] = quantize(src[1]);
                strip[dst + 2] = quantize(src[2]);
            }
        }
    }
    let strip_path = dir.join(format!("{tag}_strip.ppm"));
    write_ppm_p6(&strip_path, total_w, ph, &strip).map_err(|e| e.to_string())?;

    let cw = pw.min(512);
    let ch = ph.min(512);
    let x0 = (pw - cw) / 2;
    let y0 = (ph - ch) / 2;
    let zoom_w = cw * panels.len();
    let mut zoom = vec![0_u8; zoom_w * ch * 3];
    for y in 0..ch {
        for (pi, panel) in panels.iter().enumerate() {
            for x in 0..cw {
                let src = panel.pixels()[(y0 + y) * pw + (x0 + x)];
                let dst = (y * zoom_w + pi * cw + x) * 3;
                zoom[dst] = quantize(src[0]);
                zoom[dst + 1] = quantize(src[1]);
                zoom[dst + 2] = quantize(src[2]);
            }
        }
    }
    let zoom_path = dir.join(format!("{tag}_crop512.ppm"));
    write_ppm_p6(&zoom_path, zoom_w, ch, &zoom).map_err(|e| e.to_string())?;
    Ok(())
}

struct JitteredFrame {
    bufs: [Vec<u8>; 2],
    mode: JitterMode,
    jdata_l: [f32; 4],
    jdata_r: [f32; 4],
}

fn sbs_rgb_to_eye_pair(sbs: &[u8], stream_eye_w: usize, h: usize, both_eyes: bool) -> Vec<Image> {
    let sbs_w = stream_eye_w * 2;
    let row_bytes = sbs_w * 3;
    let eye_bytes = stream_eye_w * 3;
    let mut left = Vec::with_capacity(stream_eye_w * h);
    let mut right = if both_eyes {
        Vec::with_capacity(stream_eye_w * h)
    } else {
        Vec::new()
    };
    for y in 0..h {
        let row = &sbs[y * row_bytes..][..row_bytes];
        for px in row[..eye_bytes].as_chunks::<3>().0 {
            left.push([
                f32::from(px[0]) / 255.0,
                f32::from(px[1]) / 255.0,
                f32::from(px[2]) / 255.0,
            ]);
        }
        if both_eyes {
            for px in row[eye_bytes..].as_chunks::<3>().0 {
                right.push([
                    f32::from(px[0]) / 255.0,
                    f32::from(px[1]) / 255.0,
                    f32::from(px[2]) / 255.0,
                ]);
            }
        }
    }
    let l_img = Image::from_vec(stream_eye_w, h, left).expect("valid left");
    let mut out = vec![l_img];
    if both_eyes {
        out.push(Image::from_vec(stream_eye_w, h, right).expect("valid right"));
    }
    out
}

fn load_reference_eye_list(
    rec: &HsaaRecording,
    f: usize,
    src_w: usize,
    src_h: usize,
    stream_eye_w: usize,
    stream_eye_h: usize,
    both_eyes: bool,
) -> Result<Vec<Image>, String> {
    let mut list = if both_eyes {
        let [l, r] = rec.load_eyes(f).map_err(|e| e.to_string())?;
        vec![l, r]
    } else {
        vec![rec.load_eye(f, 0).map_err(|e| e.to_string())?]
    };
    if (src_w, src_h) != (stream_eye_w, stream_eye_h) {
        for img in &mut list {
            *img = crate::baseline::bilinear(img, stream_eye_w, stream_eye_h);
        }
    }
    Ok(list)
}

/// Runs the real GPU + VA-API post-codec benchmark against an `snailxr-hsaa-recording 1` dataset.
pub fn run_bench(args: &BenchArgs) -> Result<(), String> {
    let rec = HsaaRecording::open(&args.dir).map_err(|e| e.to_string())?;
    let total_frames = rec.frames().len();
    let frame_count = args
        .max_frames
        .map_or(total_frames, |m| m.min(total_frames));
    if frame_count <= args.warmup + 2 {
        return Err(format!(
            "grabación con {frame_count} cuadros; necesita > warmup + 2 ({})",
            args.warmup + 2
        ));
    }

    if !supports_zero_copy_codec(&args.render_node, args.codec) {
        return Err(format!(
            "{} no soporta codificación VA-API {}",
            args.render_node,
            codec_name(args.codec)
        ));
    }
    let gpu = GpuDevice::create_external().map_err(|e| e.to_string())?;

    let rec_eyes = rec.eyes();
    let src_w = rec_eyes[0].width;
    let src_h = rec_eyes[0].height;
    let (stream_eye_w, stream_eye_h) = rec.stream_eye();
    let stream_w = (stream_eye_w as u32) * 2;
    let stream_h = stream_eye_h as u32;
    let fps = rec.refresh_hz();
    let bitrate_bps = (args.bitrate_mbps * 1_000_000.0).round() as u32;

    let use_native = args.native || (args.scales.is_none() && src_w < stream_eye_w);
    if !use_native && (src_w < stream_eye_w || src_h < stream_eye_h) {
        return Err(format!(
            "la grabación es {src_w}×{src_h} (< stream {stream_eye_w}×{stream_eye_h}); usa --native para evaluarla tal cual"
        ));
    }

    println!(
        "HSAA bench GPU+AV1 — '{}' ({} cuadros @ {} Hz), stream {}×{}/ojo ({}×{} SBS), {} {:.1} Mbps, warmup {}, jitter {:?}, ppd {:.1}",
        rec.name(),
        frame_count,
        fps,
        stream_eye_w,
        stream_eye_h,
        stream_w,
        stream_h,
        codec_name(args.codec).to_uppercase(),
        args.bitrate_mbps,
        args.warmup,
        args.jitter,
        args.ppd
    );

    let scales: Vec<Option<u32>> = if use_native {
        vec![None]
    } else {
        args.scales
            .as_deref()
            .unwrap_or(&[20, 35, 50])
            .iter()
            .map(|&s| Some(s))
            .collect()
    };

    let mut session = ZeroCopyVaapiSession::open_with_codec(
        &gpu,
        &args.render_node,
        args.codec,
        stream_w,
        stream_h,
        fps,
        bitrate_bps,
    )?;

    let out_eyes = [
        EyeIntrinsics {
            width: stream_eye_w,
            height: stream_eye_h,
            ..rec_eyes[0]
        },
        EyeIntrinsics {
            width: stream_eye_w,
            height: stream_eye_h,
            ..rec_eyes[1]
        },
    ];

    let eye_indices: &[usize] = if args.both_eyes { &[0, 1] } else { &[0] };
    let mut gate_ok = true;
    let mut gate_notes: Vec<String> = Vec::new();
    let mut next_img_id = 1_u64;

    for scale_opt in scales {
        let (rw, rh, scale_label) = match scale_opt {
            Some(pct) => (
                ((stream_eye_w as u32 * pct).div_ceil(100)).max(16) as usize,
                ((stream_eye_h as u32 * pct).div_ceil(100)).max(16) as usize,
                format!("{pct}%"),
            ),
            None => (src_w, src_h, "nativo".to_owned()),
        };

        let render_k = [rec_eyes[0].scaled_to(rw, rh), rec_eyes[1].scaled_to(rw, rh)];

        let blank_rgba = vec![0_u8; rw * rh * 4];
        let l_img =
            ExportedDmaBufRgba::create_and_upload_srgb(&gpu, rw as u32, rh as u32, &blank_rgba)
                .map_err(|e| e.to_string())?;
        let r_img =
            ExportedDmaBufRgba::create_and_upload_srgb(&gpu, rw as u32, rh as u32, &blank_rgba)
                .map_err(|e| e.to_string())?;
        let l_id = next_img_id;
        let r_id = next_img_id + 1;
        next_img_id += 2;
        let (l_reg, l_fd) = l_img.export_dmabuf(l_id).map_err(|e| e.to_string())?;
        let (r_reg, r_fd) = r_img.export_dmabuf(r_id).map_err(|e| e.to_string())?;
        session
            .register_image(&l_reg, l_fd)
            .map_err(|e| e.to_string())?;
        session
            .register_image(&r_reg, r_fd)
            .map_err(|e| e.to_string())?;

        // In downsampled mode, stream-load each 100 % PPM frame one at a time and cache
        // only the tiny render-res RGBA8 inputs (~1.5 MB/frame total). In native mode, read
        // directly from disk per frame so peak RAM stays under ~100 MB.
        let srgb_lut = build_srgb_lut();
        let mut plain_inputs: Vec<[Vec<u8>; 2]> = Vec::new();
        let mut jittered_inputs: Option<Vec<JitteredFrame>> = None;
        if !use_native {
            plain_inputs.reserve(frame_count);
            let mut j_vec =
                (args.jitter != JitterMode::Off).then(|| Vec::with_capacity(frame_count));
            let mut seq = JitterSequence::new(LIVE_PHASES);
            for f_idx in 0..frame_count {
                let (_, _, sbs) = rec.load_sbs_rgb(f_idx).map_err(|e| e.to_string())?;
                let meta = &rec.frames()[f_idx];
                plain_inputs.push([
                    downsample_eye_rgba8(
                        &sbs,
                        src_w,
                        src_h,
                        0,
                        &srgb_lut,
                        rec_eyes[0],
                        render_k[0],
                        None,
                        None,
                    ),
                    downsample_eye_rgba8(
                        &sbs,
                        src_w,
                        src_h,
                        1,
                        &srgb_lut,
                        rec_eyes[1],
                        render_k[1],
                        None,
                        None,
                    ),
                ]);
                if let Some(jv) = &mut j_vec {
                    let j: Jitter = seq.advance();
                    let (jdata_l, jdata_r, rview_l, rview_r) = match args.jitter {
                        JitterMode::Projection => {
                            let jl = jitter_tangents(render_k[0], j);
                            let jr = jitter_tangents(render_k[1], j);
                            let dl = [
                                jl.tan_left - render_k[0].tan_left,
                                render_k[0].tan_up - jl.tan_up,
                                0.0,
                                0.0,
                            ];
                            let dr = [
                                jr.tan_left - render_k[1].tan_left,
                                render_k[1].tan_up - jr.tan_up,
                                0.0,
                                0.0,
                            ];
                            (
                                dl,
                                dr,
                                EyeView::new(meta.orientation, jl),
                                EyeView::new(meta.orientation, jr),
                            )
                        }
                        JitterMode::Rotation => {
                            let qj = jitter_rotation(render_k[0], j);
                            let r_q = (meta.orientation * qj)
                                .normalized()
                                .unwrap_or(meta.orientation);
                            (
                                qj.0,
                                qj.0,
                                EyeView::new(r_q, render_k[0]),
                                EyeView::new(r_q, render_k[1]),
                            )
                        }
                        JitterMode::Off => unreachable!(),
                    };
                    let l_buf = downsample_eye_rgba8(
                        &sbs,
                        src_w,
                        src_h,
                        0,
                        &srgb_lut,
                        rec_eyes[0],
                        render_k[0],
                        Some(rview_l),
                        Some(EyeView::new(meta.orientation, rec_eyes[0])),
                    );
                    let r_buf = downsample_eye_rgba8(
                        &sbs,
                        src_w,
                        src_h,
                        1,
                        &srgb_lut,
                        rec_eyes[1],
                        render_k[1],
                        Some(rview_r),
                        Some(EyeView::new(meta.orientation, rec_eyes[1])),
                    );
                    jv.push(JitteredFrame {
                        bufs: [l_buf, r_buf],
                        mode: args.jitter,
                        jdata_l,
                        jdata_r,
                    });
                }
            }
            jittered_inputs = j_vec;
        }

        let mut all_stats = Vec::with_capacity(PRESETS.len());
        let mut last_ref_left: Option<Image> = None;
        let tmp_dir = std::env::temp_dir().join(format!(
            "snailxr-hsaa-bench-{}-{}",
            std::process::id(),
            scale_label.replace('%', "pct")
        ));
        fs::create_dir_all(&tmp_dir).map_err(|e| format!("{}: {e}", tmp_dir.display()))?;

        for preset in PRESETS {
            session.set_sampling(preset.filter, preset.quality, preset.sharpness_mille);
            session.set_explicit_sharpness(0);

            let mut stats = MethodStats::new(preset.name);
            let mut access_units: Vec<Vec<u8>> = Vec::with_capacity(frame_count);
            let mut total_bytes = 0_usize;

            for f in 0..frame_count {
                let meta = &rec.frames()[f];
                let (jmode_l, jdata_l, jmode_r, jdata_r) = if use_native {
                    let (_, _, sbs) = rec.load_sbs_rgb(f).map_err(|e| e.to_string())?;
                    let [lb, rb] = sbs_rgb_to_rgba_eyes(&sbs, rw, rh);
                    l_img.write_rgba(&lb).map_err(|e| e.to_string())?;
                    r_img.write_rgba(&rb).map_err(|e| e.to_string())?;
                    (
                        meta.left_jitter_mode,
                        meta.left_jitter_data,
                        meta.right_jitter_mode,
                        meta.right_jitter_data,
                    )
                } else if preset.use_jitter {
                    if let Some(jv) = &jittered_inputs {
                        let jf = &jv[f];
                        l_img.write_rgba(&jf.bufs[0]).map_err(|e| e.to_string())?;
                        r_img.write_rgba(&jf.bufs[1]).map_err(|e| e.to_string())?;
                        (jf.mode, jf.jdata_l, jf.mode, jf.jdata_r)
                    } else {
                        l_img
                            .write_rgba(&plain_inputs[f][0])
                            .map_err(|e| e.to_string())?;
                        r_img
                            .write_rgba(&plain_inputs[f][1])
                            .map_err(|e| e.to_string())?;
                        (JitterMode::Off, [0.0; 4], JitterMode::Off, [0.0; 4])
                    }
                } else {
                    l_img
                        .write_rgba(&plain_inputs[f][0])
                        .map_err(|e| e.to_string())?;
                    r_img
                        .write_rgba(&plain_inputs[f][1])
                        .map_err(|e| e.to_string())?;
                    (JitterMode::Off, [0.0; 4], JitterMode::Off, [0.0; 4])
                };

                let sub_l = SubmitEyeMsg {
                    frame_id: (f + 1) as u64,
                    eye: 0,
                    image_id: l_id,
                    uv_bounds: [0.0, 0.0, 1.0, 1.0],
                    pose_sequence: (f + 1) as u32,
                    submitted_at_pc_ns: ((f as u64 + 1) * 1_000_000_000 / u64::from(fps)) as i64,
                    has_acquire_sync_fd: false,
                    render_work_ns: 0,
                    deadline_missed: false,
                    jitter_mode: jmode_l,
                    jitter_data: jdata_l,
                    color_space: snail_local_ipc::ColorSpace::Auto,
                };
                let sub_r = SubmitEyeMsg {
                    eye: 1,
                    image_id: r_id,
                    jitter_mode: jmode_r,
                    jitter_data: jdata_r,
                    color_space: snail_local_ipc::ColorSpace::Auto,
                    ..sub_l
                };
                let mut params = CompositorRenderParams {
                    left_fov_tan: [
                        rec_eyes[0].tan_left,
                        rec_eyes[0].tan_right,
                        rec_eyes[0].tan_up,
                        rec_eyes[0].tan_down,
                    ],
                    right_fov_tan: [
                        rec_eyes[1].tan_left,
                        rec_eyes[1].tan_right,
                        rec_eyes[1].tan_up,
                        rec_eyes[1].tan_down,
                    ],
                    hmd_quat: meta.orientation.0,
                    hmd_pos: meta.position,
                    has_scene_eyes: true,
                    hsaa_reset: f == 0,
                    ..CompositorRenderParams::default()
                };
                if f > 0 {
                    let prev_meta = &rec.frames()[f - 1];
                    if meta.spatial_revision != prev_meta.spatial_revision
                        || meta.render_ns.saturating_sub(prev_meta.render_ns) > 120_000_000
                    {
                        params.hsaa_reset = true;
                    }
                }
                let (au, timings) = session.compose_and_encode_composited_gop_with(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new((f + 1) as u64),
                    TimestampNs::new(
                        ClockDomain::Pc,
                        (f as u64 + 1) * 1_000_000_000 / u64::from(fps),
                    ),
                    &params,
                    true,
                    f == 0,
                    |_| {},
                )?;
                if f >= args.warmup {
                    if let Some(ns) = timings.vk_shader_gpu_ns {
                        stats.gpu_ns.push(ns);
                    }
                    stats.enc_ns.push(timings.vaapi_encode_ns);
                    total_bytes += au.bytes.len();
                }
                access_units.push(au.bytes);
            }

            let scored_frames = frame_count - args.warmup;
            let secs = scored_frames as f64 / f64::from(fps);
            stats.mbps = (total_bytes as f64 * 8.0) / (secs * 1e6);

            let vid_path = if args.keep_video {
                if let Some(dump_dir) = &args.dump {
                    fs::create_dir_all(dump_dir)
                        .map_err(|e| format!("{}: {e}", dump_dir.display()))?;
                    dump_dir.join(format!(
                        "{}_{}_{}.{}",
                        rec.name(),
                        scale_label.replace('%', "pct"),
                        preset.name,
                        codec_ext(args.codec)
                    ))
                } else {
                    tmp_dir.join(format!("{}.{}", preset.name, codec_ext(args.codec)))
                }
            } else {
                tmp_dir.join(format!("{}.{}", preset.name, codec_ext(args.codec)))
            };
            write_encoded_bitstream(
                &vid_path,
                args.codec,
                stream_w,
                stream_h,
                fps,
                &access_units,
            )?;
            drop(access_units);

            let mut prev_dec: Option<Vec<Image>> = None;
            let mut ref_ring: VecDeque<Vec<Image>> = VecDeque::with_capacity(7);

            stream_decode_bitstream(
                &vid_path,
                args.codec,
                stream_w,
                stream_h,
                frame_count,
                |f, dec_sbs| {
                    let cur_eyes =
                        sbs_rgb_to_eye_pair(dec_sbs, stream_eye_w, stream_eye_h, args.both_eyes);
                    if use_native {
                        if f >= args.warmup {
                            for (slot, &ei) in eye_indices.iter().enumerate() {
                                stats.native_edge_sum += image_edge_contrast(&cur_eyes[slot]);
                                stats.scored_n += 1;
                                if let Some(prev) = &prev_dec {
                                    stats.native_shimmer_sum += rotation_compensated_shimmer(
                                        &prev[slot],
                                        &cur_eyes[slot],
                                        rec.frames()[f - 1].orientation,
                                        rec.frames()[f].orientation,
                                        out_eyes[ei],
                                    );
                                    stats.flicker_n += 1;
                                }
                            }
                        }
                    } else {
                        let ref_pair = load_reference_eye_list(
                            &rec,
                            f,
                            src_w,
                            src_h,
                            stream_eye_w,
                            stream_eye_h,
                            args.both_eyes,
                        )?;
                        if f >= args.warmup {
                            let eval_perceptual =
                                (f - args.warmup).is_multiple_of(args.flip_stride);
                            for slot in 0..eye_indices.len() {
                                let r_cur = &ref_pair[slot];
                                stats.psnr_sum += psnr(&cur_eyes[slot], r_cur);
                                if eval_perceptual {
                                    stats.flip_sum +=
                                        flip_mean(&cur_eyes[slot], r_cur, args.ppd, false);
                                    stats.flip_n += 1;
                                    if let Some(edge) = edge_acutance(&cur_eyes[slot], r_cur, false)
                                    {
                                        stats.edge_acutance_sum += edge.acutance;
                                        stats.edge_psnr_sum += edge.edge_psnr;
                                        stats.edge_n += 1;
                                    }
                                }
                                if let Some(old) = ref_ring.front() {
                                    let p1 = ref_ring.back().unwrap_or(old);
                                    if let Some(mask) =
                                        compute_wake_mask(r_cur, &p1[slot], &old[slot])
                                    {
                                        if let Some(wake) =
                                            wake_error_srgb(&cur_eyes[slot], r_cur, &mask, false)
                                        {
                                            stats.wake_mae_sum += wake.mae_srgb;
                                            stats.wake_p99_sum += wake.p99_srgb;
                                            stats.wake_p99_max =
                                                stats.wake_p99_max.max(wake.p99_srgb);
                                            stats.wake_n += 1;
                                        }
                                    }
                                }
                                stats.scored_n += 1;
                                if let (Some(prev), Some(rp)) = (&prev_dec, ref_ring.back()) {
                                    stats.flicker_sum +=
                                        flicker(&prev[slot], &cur_eyes[slot], &rp[slot], r_cur);
                                    stats.flicker_n += 1;
                                }
                            }
                        }
                        if ref_ring.len() == 6 {
                            ref_ring.pop_front();
                        }
                        if f + 1 == frame_count && args.dump.is_some() && last_ref_left.is_none() {
                            last_ref_left = Some(ref_pair[0].clone());
                        }
                        ref_ring.push_back(ref_pair);
                    }
                    if f + 1 == frame_count && args.dump.is_some() {
                        stats.last_eyes = Some(if cur_eyes.len() >= 2 {
                            [cur_eyes[0].clone(), cur_eyes[1].clone()]
                        } else {
                            [cur_eyes[0].clone(), cur_eyes[0].clone()]
                        });
                    }
                    prev_dec = Some(cur_eyes);
                    Ok(())
                },
            )?;
            if !args.keep_video {
                let _ = fs::remove_file(&vid_path);
            }
            all_stats.push(stats);
        }

        let _ = session.unregister_image(l_id);
        let _ = session.unregister_image(r_id);
        let _ = fs::remove_dir_all(&tmp_dir);

        if let Some(dump_dir) = &args.dump {
            let tag = format!("{}_{}", rec.name(), scale_label.replace('%', "pct"));
            dump_comparison_ppms(dump_dir, &tag, last_ref_left.as_ref(), &all_stats)?;
        }

        println!();
        println!(
            "=== Escala {} ({}×{} → {}×{}/ojo) ===",
            scale_label, rw, rh, stream_eye_w, stream_eye_h
        );
        if use_native {
            println!(
                "{:<12} | {:>9} {:>8} | {:>7} | {:>16} {:>7}",
                "método", "shimmer", "contr", "Mbps", "GPU best/p50/p95", "enc p50"
            );
            let lcz_shim = all_stats[1].avg_native_shimmer();
            for st in &all_stats {
                let shim = st.avg_native_shimmer();
                let delta = if st.name == "hsaa" && lcz_shim > 1e-6 {
                    format!(" ({:+.0}%)", (shim - lcz_shim) / lcz_shim * 100.0)
                } else {
                    String::new()
                };
                let (best, p50, p95) = st.gpu_percentiles_ms();
                println!(
                    "{:<12} | {:>5.2}{:<4} {:>8.1} | {:>7.2} | {:>4.2}/{:>4.2}/{:>4.2} ms {:>5.2}ms",
                    st.name,
                    shim,
                    delta,
                    st.native_edge_sum / st.scored_n.max(1) as f64,
                    st.mbps,
                    best,
                    p50,
                    p95,
                    st.enc_p50_ms()
                );
            }
            let (_, hsaa_p50, _) = all_stats[2].gpu_percentiles_ms();
            if hsaa_p50 > 1.50 {
                gate_ok = false;
                gate_notes.push(format!("GPU p50 ({hsaa_p50:.2} ms) > 1.50 ms"));
            } else {
                gate_notes.push(format!("GPU p50 OK ({hsaa_p50:.2} ms ≤ 1.50 ms)"));
            }
        } else {
            println!(
                "{:<12} | {:>7} {:>6} {:>6} {:>7} | {:>6} {:>7} | {:>10} | {:>5} | {:>14}",
                "método",
                "PSNR",
                "FLIP",
                "parp",
                "Δparp",
                "acut",
                "edg dB",
                "estela",
                "Mbps",
                "GPU best/p50"
            );
            let lcz_fl = all_stats[1].avg_flicker();
            for st in &all_stats {
                let fl = st.avg_flicker();
                let delta = if lcz_fl > 1e-6 {
                    format!("{:+.0}%", (fl - lcz_fl) / lcz_fl * 100.0)
                } else {
                    "—".to_owned()
                };
                let acut = if st.edge_n > 0 {
                    st.edge_acutance_sum / st.edge_n as f64
                } else {
                    0.0
                };
                let edb = if st.edge_n > 0 {
                    st.edge_psnr_sum / st.edge_n as f64
                } else {
                    0.0
                };
                let wake_str = if st.wake_n > 0 {
                    format!(
                        "{:.1}/{:.0}",
                        st.wake_mae_sum / st.wake_n as f64,
                        st.wake_p99_sum / st.wake_n as f64
                    )
                } else {
                    "—".to_owned()
                };
                let (best, p50, _) = st.gpu_percentiles_ms();
                println!(
                    "{:<12} | {:>7.2} {:>6.3} {:>6.2} {:>7} | {:>6.2} {:>7.2} | {:>10} | {:>5.2} | {:>4.2}/{:>4.2} ms",
                    st.name,
                    st.avg_psnr(),
                    st.avg_flip(),
                    fl,
                    delta,
                    acut,
                    edb,
                    wake_str,
                    st.mbps,
                    best,
                    p50
                );
            }

            let lcz = &all_stats[1];
            let hsaa = &all_stats[2];
            let (_, hsaa_p50, _) = hsaa.gpu_percentiles_ms();
            let fl_delta = if lcz.avg_flicker() > 1e-6 {
                (hsaa.avg_flicker() - lcz.avg_flicker()) / lcz.avg_flicker() * 100.0
            } else {
                0.0
            };
            if hsaa_p50 > 1.50 {
                gate_ok = false;
                gate_notes.push(format!("{scale_label}: GPU p50 {hsaa_p50:.2} ms > 1.50 ms"));
            }
            if scale_opt == Some(35) {
                if fl_delta > -40.0 {
                    gate_ok = false;
                    gate_notes.push(format!("35%: Δparp {fl_delta:+.1}% (meta ≤ -40%)"));
                } else {
                    gate_notes.push(format!("35%: Δparp OK ({fl_delta:+.1}%)"));
                }
                if hsaa.avg_psnr() + 0.15 < lcz.avg_psnr() {
                    gate_ok = false;
                    gate_notes.push(format!(
                        "35%: PSNR {:.2} < Lanczos {:.2}",
                        hsaa.avg_psnr(),
                        lcz.avg_psnr()
                    ));
                }
                if hsaa.avg_flip() > lcz.avg_flip() + 0.005 {
                    gate_ok = false;
                    gate_notes.push(format!(
                        "35%: FLIP {:.3} > Lanczos {:.3}",
                        hsaa.avg_flip(),
                        lcz.avg_flip()
                    ));
                }
            }
        }
    }

    if args.gate {
        println!();
        let verdict = if gate_ok { "PASS" } else { "FAIL" };
        println!("GATE HSAA-0/§6: {verdict} — {}", gate_notes.join(" | "));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vaapi_av1_ivf_and_ffmpeg_preserve_bt709_srgb_levels() {
        let node = "/dev/dri/renderD128";
        let Ok(gpu) = GpuDevice::create_external() else {
            return;
        };
        if !supports_zero_copy_codec(node, VaapiCodec::Av1) {
            return;
        }
        let w = 640_u32;
        let h = 360_u32;
        let eye_w = w / 2;
        let mut session = ZeroCopyVaapiSession::open_with_codec(
            &gpu,
            node,
            VaapiCodec::Av1,
            w,
            h,
            72,
            16_000_000,
        )
        .unwrap();

        let left_color = [180_u8, 70, 120, 255];
        let right_color = [60_u8, 175, 95, 255];
        let mut l_rgba = Vec::with_capacity((eye_w * h * 4) as usize);
        let mut r_rgba = Vec::with_capacity((eye_w * h * 4) as usize);
        for _ in 0..eye_w * h {
            l_rgba.extend_from_slice(&left_color);
            r_rgba.extend_from_slice(&right_color);
        }
        let l_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, eye_w, h, &l_rgba).unwrap();
        let r_img = ExportedDmaBufRgba::create_and_upload_srgb(&gpu, eye_w, h, &r_rgba).unwrap();
        let (l_reg, l_fd) = l_img.export_dmabuf(1).unwrap();
        let (r_reg, r_fd) = r_img.export_dmabuf(2).unwrap();
        session.register_image(&l_reg, l_fd).unwrap();
        session.register_image(&r_reg, r_fd).unwrap();

        let mut aus = Vec::new();
        for f in 0..6_u64 {
            let sub_l = SubmitEyeMsg {
                frame_id: f + 1,
                eye: 0,
                image_id: 1,
                uv_bounds: [0.0, 0.0, 1.0, 1.0],
                pose_sequence: 1,
                submitted_at_pc_ns: ((f + 1) * 13_888_888) as i64,
                has_acquire_sync_fd: false,
                render_work_ns: 0,
                deadline_missed: false,
                jitter_mode: JitterMode::Off,
                jitter_data: [0.0; 4],
                color_space: snail_local_ipc::ColorSpace::Auto,
            };
            let sub_r = SubmitEyeMsg {
                eye: 1,
                image_id: 2,
                ..sub_l
            };
            let params = CompositorRenderParams {
                has_scene_eyes: true,
                hsaa_reset: f == 0,
                ..CompositorRenderParams::default()
            };
            let (au, _) = session
                .compose_and_encode_composited_gop_with(
                    Some(&sub_l),
                    Some(&sub_r),
                    None,
                    None,
                    FrameId::new(f + 1),
                    TimestampNs::new(ClockDomain::Pc, (f + 1) * 13_888_888),
                    &params,
                    true,
                    f == 0,
                    |_| {},
                )
                .unwrap();
            aus.push(au.bytes);
        }

        let ivf =
            std::env::temp_dir().join(format!("snailxr-av1-roundtrip-{}.ivf", std::process::id()));
        write_encoded_bitstream(&ivf, VaapiCodec::Av1, w, h, 72, &aus).unwrap();
        let mut mid = Vec::new();
        stream_decode_bitstream(&ivf, VaapiCodec::Av1, w, h, 6, |f, sbs| {
            if f == 3 {
                mid = sbs.to_vec();
            }
            Ok(())
        })
        .unwrap();
        let _ = fs::remove_file(&ivf);

        let l_px = &mid[(h as usize / 2 * w as usize + eye_w as usize / 2) * 3..][..3];
        let r_px =
            &mid[(h as usize / 2 * w as usize + eye_w as usize + eye_w as usize / 2) * 3..][..3];
        for c in 0..3 {
            assert!(
                (i16::from(l_px[c]) - i16::from(left_color[c])).abs() <= 6,
                "left channel {c}: got {} expected {}",
                l_px[c],
                left_color[c]
            );
            assert!(
                (i16::from(r_px[c]) - i16::from(right_color[c])).abs() <= 6,
                "right channel {c}: got {} expected {}",
                r_px[c],
                right_color[c]
            );
        }
    }
}
