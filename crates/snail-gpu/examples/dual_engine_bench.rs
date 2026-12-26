//! Does encoding each eye apart, both at once, finish sooner than one picture
//! with both (E2)? It depends on the driver sharing the two encoders among the
//! two video engines of the GPU.
//!
//! ```text
//! cargo run --release -p snail-gpu --example dual_engine_bench -- [av1|hevc] [mbps] [seconds]
//! ```
//!
//! Close games first: they use the same GPU and spoil both. Rounds of about a
//! second at 72 fps take turns, so heat and clocks affect every mode alike:
//!
//! - `both`: one encoder, both eyes side by side (what the app does);
//! - `alone`: one encoder with one eye, half the bitrate;
//! - `pair`: two of those at the same time, until the later one ends.
//!
//! `pair` close to `alone` means two engines at work; close to twice `alone`
//! means they queue on one. E2 is worth it if `pair` is under 0.7 of `both`.

use std::path::Path;
use std::sync::{mpsc, Arc, Barrier};
use std::time::{Duration, Instant};

use snail_core::{ClockDomain, FrameId, TimestampNs};
use snail_gpu::{
    CompositorRenderParams, ExportedDmaBufRgba, GpuDevice, PixelFormat, VaapiCodec,
    ZeroCopyVideoSession,
};
use snail_local_ipc::{ColorSpace, JitterMode, SubmitEyeMsg};

type Error = Box<dyn std::error::Error + Send + Sync>;

const EYE: (u32, u32) = (1_600, 1_792);
const FPS: u32 = 72;
const PICTURES: usize = 6;

/// One encoder with moving pictures ready to be encoded.
struct Encoder {
    session: ZeroCopyVideoSession,
    /// They must outlive the session's use of them.
    _pictures: Vec<ExportedDmaBufRgba>,
    frame: u64,
}

impl Encoder {
    /// `eyes`: 2 for both side by side, 1 for one eye filling the picture.
    fn open(codec: VaapiCodec, eyes: u32, bps: u32) -> Result<Self, Error> {
        let gpu = GpuDevice::create_external()?;
        // The compositor always places two halves: one eye is cut in two.
        let half = EYE.0 * eyes / 2;
        let mut session = ZeroCopyVideoSession::open_with_codec_and_format(
            &gpu,
            Path::new(snail_gpu::DEFAULT_RENDER_NODE),
            codec,
            PixelFormat::Nv12,
            half * 2,
            EYE.1,
            FPS,
            bps,
        )?;
        let mut pictures = Vec::new();
        for index in 0..PICTURES * 2 {
            let shift = (index / 2) as u32 * 7;
            let mut rgba = Vec::with_capacity((half * EYE.1 * 4) as usize);
            for y in 0..EYE.1 {
                for x in 0..half {
                    // Smooth shapes with grain: neither trivial nor pure noise.
                    let (u, v) = (x + shift, y + shift / 2);
                    let grain = (u.wrapping_mul(0x9e37_79b1) ^ v.wrapping_mul(0x85eb_ca77)) >> 28;
                    let shape = ((u / 24 + v / 24) % 2) * 90 + (u * 255 / 2_000) % 120;
                    rgba.extend_from_slice(&[
                        (shape + grain) as u8,
                        (shape / 2 + v % 97 + grain) as u8,
                        (200 - shape / 2 + grain) as u8,
                        255,
                    ]);
                }
            }
            let picture = ExportedDmaBufRgba::create_and_upload(&gpu, half, EYE.1, &rgba)?;
            let (register, fd) = picture.export_dmabuf(index as u64 + 1)?;
            session.register_image(&register, fd)?;
            pictures.push(picture);
        }
        Ok(Self {
            session,
            _pictures: pictures,
            frame: 0,
        })
    }

    /// Encodes the next picture: time in the video engine (queue included)
    /// and bytes.
    fn encode(&mut self) -> Result<(u64, usize), Error> {
        let period = 2 * (PICTURES as u64 - 1);
        let last = PICTURES as u64 - 1;
        let source = last - (self.frame % period).abs_diff(last);
        self.frame += 1;
        let left = SubmitEyeMsg {
            frame_id: self.frame,
            eye: 0,
            image_id: source * 2 + 1,
            uv_bounds: [0.0, 0.0, 1.0, 1.0],
            pose_sequence: 1,
            submitted_at_pc_ns: 1_000_000,
            has_acquire_sync_fd: false,
            render_work_ns: 0,
            deadline_missed: false,
            jitter_mode: JitterMode::Off,
            jitter_data: [0.0; 4],
            color_space: ColorSpace::Auto,
        };
        let right = SubmitEyeMsg {
            eye: 1,
            image_id: left.image_id + 1,
            ..left
        };
        let (unit, timings) = self.session.compose_and_encode_composited_gop(
            Some(&left),
            Some(&right),
            None,
            None,
            FrameId::new(self.frame),
            TimestampNs::new(ClockDomain::Pc, self.frame * 13_888_888),
            &CompositorRenderParams {
                has_scene_eyes: true,
                ..CompositorRenderParams::default()
            },
            true,
            false,
        )?;
        Ok((timings.vaapi_encode_ns, unit.bytes.len()))
    }
}

fn median(values: &mut [f64], percent: usize) -> f64 {
    values.sort_by(f64::total_cmp);
    values[(values.len() - 1) * percent / 100]
}

fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let codec = match args.first().map(String::as_str) {
        None | Some("av1") => VaapiCodec::Av1,
        Some("hevc") => VaapiCodec::Hevc,
        Some(other) => return Err(format!("unknown codec {other}").into()),
    };
    let mbps: u32 = args.get(1).map_or(Ok(55), |value| value.parse())?;
    let seconds: f64 = args.get(2).map_or(Ok(18.0), |value| value.parse())?;
    if !(1..=400).contains(&mbps) || !(0.1..=120.0).contains(&seconds) {
        return Err("mbps goes from 1 to 400 and seconds from 0.1 to 120".into());
    }
    let bps = mbps * 1_000_000;
    let round = ((seconds / 9.0 * f64::from(FPS)) as usize).clamp(2, FPS as usize);
    let rounds = ((seconds * f64::from(FPS)) as usize / (3 * round)).max(1);

    let mut both = Encoder::open(codec, 2, bps)?;
    let mut left = Encoder::open(codec, 1, bps / 2)?;
    // The other eye, on its own thread. The barrier starts both together.
    let start = Arc::new(Barrier::new(2));
    let (go, goes) = mpsc::channel::<()>();
    let (done, results) = mpsc::channel::<Result<(u64, usize), String>>();
    let other = Arc::clone(&start);
    let mut right = Encoder::open(codec, 1, bps / 2)?;
    let worker = std::thread::spawn(move || {
        while goes.recv().is_ok() {
            other.wait();
            let _ = done.send(right.encode().map_err(|error| error.to_string()));
        }
    });

    let mut times = [Vec::new(), Vec::new(), Vec::new()];
    let mut bytes = [0_usize; 3];
    let interval = Duration::from_secs(1) / FPS;
    let mut next = Instant::now();
    for _ in 0..rounds {
        for mode in 0..3 {
            for index in 0..round {
                std::thread::sleep(next.saturating_duration_since(Instant::now()));
                next = next.max(Instant::now()) + interval;
                let (ns, size) = match mode {
                    0 => both.encode()?,
                    1 => left.encode()?,
                    _ => {
                        go.send(())?;
                        start.wait();
                        let mine = left.encode();
                        let theirs = results.recv()??;
                        let mine = mine?;
                        (mine.0.max(theirs.0), mine.1 + theirs.1)
                    }
                };
                // The first frames of a round pay for waking the engine up.
                if index >= round / 6 {
                    times[mode].push(ns as f64 / 1e6);
                    bytes[mode] += size;
                }
            }
        }
    }
    drop(go);
    worker.join().map_err(|_| "the second encoder panicked")?;

    println!("{codec:?} {}x{} per eye, {mbps} Mbps", EYE.0, EYE.1);
    let mut medians = [0.0; 3];
    for (mode, name) in ["both", "alone", "pair"].iter().enumerate() {
        medians[mode] = median(&mut times[mode], 50);
        println!(
            "{name:<6} p50 {:.2} ms  p95 {:.2} ms  {:.0} kB  n={}",
            medians[mode],
            median(&mut times[mode], 95),
            bytes[mode] as f64 / times[mode].len() as f64 / 1e3,
            times[mode].len(),
        );
    }
    println!(
        "pair/alone {:.2} (1: two engines, 2: one)   pair/both {:.2} (worth it under 0.70)",
        medians[2] / medians[1],
        medians[2] / medians[0]
    );
    Ok(())
}
