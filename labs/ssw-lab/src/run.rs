//! The experiment: play a full-rate sequence as if the game only produced
//! some frames, rebuild each missing one like the headset would, and score it
//! against the real frame.
//!
//! For every missing frame `k` with real frames `previous < current < k`:
//!
//! - **repeat**: show `current` unchanged (no reprojection at all);
//! - **ATW**: `current` re-projected from its render orientation to the one of
//!   `k` (what the runtime does today with a repeated frame);
//! - **SSW**: the PC field `previous → current` goes through the wire codec
//!   and the bitrate budget, `current` is mesh-warped by `r` intervals and the
//!   result gets the same ATW. When the headset would not synthesize (scene
//!   cut, no field, `r` out of range) SSW equals ATW, as on the headset.
//!
//! All three are scored over the same mask: pixels ATW can fill, minus a
//! border margin. Sequences with known geometry also get a geometric score
//! ([`crate::truth`]) for ATW and SSW.

use std::fmt;
use std::path::PathBuf;
use std::time::Instant;

use snail_ssw::{
    anchor_mask, attach_to_head, between, budget_bytes_per_field, compensate_head, decode_payload,
    decode_with_depth, decode_with_hands, draw_mesh, draw_mesh_inpainted, estimate,
    estimate_compensated, estimate_depth, extrapolation_ratio, eye_translation, fit_to_budget,
    prewarp_rotation, CompensatedEye, DepthConfig, DepthField, DepthInput, Encoding, Estimate,
    EstimatorConfig, EyeInput, EyeMesh, FieldShape, HandConfig, HandField, HandFrames, HandPicture,
    HandTracker, HeadMotion, InpaintContext, MotionField, Plane, PlaneRef, Rigid, Steered,
    DEFAULT_DEPTH_CUT_THRESHOLD, DEFAULT_DEPTH_GATE_TOLERANCE,
};

use crate::gpu::Gpu;
use crate::metrics::{masked_psnr, masked_ssim, quantile, relative_sharpness};
use crate::recording::write_pgm;
use crate::sequence::{FrameMeta, LabError, Sequence};
use crate::truth::{mesh_motion, Errors, Geometry, Samples};

/// Default of setting 16 (SSW motion budget), kbps.
pub const DEFAULT_BUDGET_KBPS: u32 = 2_000;
/// Per-frame ΔPSNR (SSW − ATW) below which a frame counts as made worse.
pub const WORSE_DB: f64 = -0.5;

/// Refreshes between the real frames of a late warp: a game at half rate.
const LATE_STEP: usize = 2;

/// Which frames the game produces.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Cadence {
    /// `locked_half`: even frames are real, odd ones are synthesized (`r ≈ 0.5`).
    Half,
    /// `auto` covering late frames: the last frame of every group of `n` is
    /// missing and extrapolated a whole interval (`r ≈ 1`).
    Drop(usize),
    /// Sustained low rate: one real frame out of every `n`, so the source
    /// interval is `n` refreshes (`r = 1/n … (n−1)/n`).
    Every(usize),
    /// A stall after a normal interval: two real frames in a row out of every
    /// `n`, then `n − 2` missing ones (`r = 1, 2, …`).
    Stall(usize),
}

impl Cadence {
    /// Whether full-rate frame `index` comes from the game.
    pub const fn is_real(self, index: usize) -> bool {
        match self {
            Self::Half => index.is_multiple_of(2),
            Self::Drop(n) => index % n != n - 1,
            Self::Every(n) => index.is_multiple_of(n),
            Self::Stall(n) => index % n < 2,
        }
    }
}

impl fmt::Display for Cadence {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Half => f.write_str("half"),
            Self::Drop(n) => write!(f, "drop:{n}"),
            Self::Every(n) => write!(f, "every:{n}"),
            Self::Stall(n) => write!(f, "stall:{n}"),
        }
    }
}

/// Lab configuration.
#[derive(Clone, Debug)]
pub struct LabConfig {
    /// Estimator tunables (`plane_scale` is taken from the sequence).
    pub estimator: EstimatorConfig,
    /// Late warp (Reflex2) instead of missing frames: every other frame is real, and
    /// is drawn as if shown this many refreshes later. Objects stay where they were
    /// drawn; the head moves, and with `hands` the controllers move theirs.
    pub late: Option<usize>,
    /// Only this stretch of the sequence: first frame and how many.
    pub window: Option<(usize, usize)>,
    /// Which frames are dropped.
    pub cadence: Cadence,
    /// Setting 16, kbps.
    pub budget_kbps: u32,
    /// Stereo depth and the real head pose under the motion field (V2); needs
    /// two eyes and their distance.
    pub depth: Option<DepthConfig>,
    /// Hands that follow the controllers (V4); needs `depth`.
    pub hands: Option<HandConfig>,
    /// Panels that move go as one piece ([`HandTracker::find_with_panels`]); needs `depth`.
    pub panels: bool,
    /// V3 depth-cut + stereo/temporal disocclusion inpainting; needs `depth`.
    pub inpaint: bool,
    /// Estimate on the GPU, like the server.
    pub gpu: bool,
    /// Feed the previous field to the estimator as temporal candidate.
    pub temporal: bool,
    /// Border excluded from the scores, in stored pixels.
    pub margin: usize,
    /// Write `truth | ATW | SSW | error×4` images of eye 0 here.
    pub dump: Option<PathBuf>,
    /// Dump one synthesized frame out of this many.
    pub dump_every: usize,
}

impl Default for LabConfig {
    fn default() -> Self {
        Self {
            estimator: EstimatorConfig::default(),
            late: None,
            window: None,
            cadence: Cadence::Half,
            budget_kbps: DEFAULT_BUDGET_KBPS,
            depth: None,
            hands: None,
            panels: false,
            inpaint: false,
            gpu: false,
            temporal: true,
            margin: 4,
            dump: None,
            dump_every: 8,
        }
    }
}

/// What the headset would have done with a missing frame.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Outcome {
    /// Synthesized; `coarsened` halvings were needed to fit the budget.
    Synthesized {
        /// 0 = sent at the estimator's block size.
        coarsened: u8,
    },
    /// The estimator flagged a scene cut: repeat with ATW.
    SceneCut,
    /// The field did not fit the bitrate budget even at block 32: no field.
    OverBudget,
    /// Configuration or reference space changed between the two frames.
    NoField,
    /// The real frame is too old to extrapolate.
    Ratio,
}

impl Outcome {
    /// Short label for tables and CSV.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Synthesized { .. } => "synth",
            Self::SceneCut => "scene_cut",
            Self::OverBudget => "over_budget",
            Self::NoField => "no_field",
            Self::Ratio => "ratio",
        }
    }
}

/// PSNR (dB) and SSIM of one method on one frame (mean over eyes).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Score {
    /// dB, capped at [`crate::metrics::PSNR_CAP`].
    pub psnr: f64,
    /// 0..1.
    pub ssim: f64,
}

/// Result for one missing frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameResult {
    /// Full-rate index of the missing frame.
    pub index: usize,
    /// Real frame it was rebuilt from.
    pub current: usize,
    /// Extrapolation ratio `r`.
    pub ratio: f32,
    /// Headset decision.
    pub outcome: Outcome,
    /// Repeat without reprojection.
    pub repeat: Score,
    /// Rotation-only reprojection.
    pub atw: Score,
    /// Synthesized frame (equals `atw` when not synthesized).
    pub ssw: Score,
    /// PSNR of `[ATW, SSW]` over static text only (mean over eyes), if the
    /// sequence has any.
    pub text_psnr: Option<[f64; 2]>,
    /// PSNR of `[ATW, SSW]` around the controllers only (mean over eyes), if the
    /// sequence has them and they are in view.
    pub hands_psnr: Option<[f64; 2]>,
    /// Detail of static text in the synthesized frame relative to the real
    /// frame it was made from, both before ATW (mean over eyes): below 1 the
    /// text turns blurry and sharp again on every other refresh.
    pub text_sharpness: Option<f64>,
    /// Share of the detailed blocks drawn `[a little, clearly]` out of shape, per
    /// thousand ([`out_of_shape`]): text that ripples, menus that break.
    pub bent: Option<[f64; 2]>,
    /// Geometric score of `[ATW, SSW]`, if the sequence knows its geometry.
    pub geometry: Option<[Geometry; 2]>,
    /// Encoded field bytes on the wire (0 without field).
    pub field_bytes: usize,
    /// Fraction of blocks with nonzero confidence.
    pub confident: f32,
    /// Mean motion-compensated residual of the field (scene-cut diagnostics).
    pub residual: f32,
    /// CPU time of the reference estimator for this field, ms.
    pub estimate_ms: f64,
    /// Part of [`Self::estimate_ms`] spent on depth.
    pub depth_ms: f64,
    /// CPU time of the reference mesh warp (all eyes), ms.
    pub warp_ms: f64,
}

/// Aggregates of one run.
#[derive(Clone, Debug, PartialEq)]
pub struct Summary {
    /// Sequence name.
    pub name: String,
    /// Missing frames scored.
    pub frames: usize,
    /// Frames actually synthesized.
    pub synthesized: usize,
    /// Fallbacks by reason.
    pub scene_cuts: usize,
    /// Fields over the bitrate budget.
    pub over_budget: usize,
    /// Missing frames with no usable field (config/space change).
    pub no_field: usize,
    /// Missing frames with `r` out of range.
    pub ratio_skips: usize,
    /// Synthesized frames whose field had to be coarsened.
    pub coarsened: usize,
    /// Mean scores: repeat, ATW, SSW.
    pub repeat: Score,
    /// See [`Summary::repeat`].
    pub atw: Score,
    /// See [`Summary::repeat`].
    pub ssw: Score,
    /// Mean of [`FrameResult::text_psnr`].
    pub text_psnr: Option<[f64; 2]>,
    /// Mean of [`FrameResult::hands_psnr`].
    pub hands_psnr: Option<[f64; 2]>,
    /// Mean of [`FrameResult::text_sharpness`].
    pub text_sharpness: Option<f64>,
    /// Share of the detailed blocks drawn `[a little, clearly]` out of shape, per
    /// thousand ([`out_of_shape`]): text that ripples, menus that break.
    pub bent: Option<[f64; 2]>,
    /// [`FrameResult::geometry`] pooled over the frames.
    pub geometry: Option<[Geometry; 2]>,
    /// 5th percentile of per-frame PSNR(SSW) − PSNR(ATW).
    pub delta_p5: f64,
    /// Frames where SSW lost more than [`WORSE_DB`] against ATW.
    pub worse_frames: usize,
    /// Field size percentiles (synthesized frames).
    pub bytes_p50: usize,
    /// See [`Summary::bytes_p50`].
    pub bytes_p95: usize,
    /// Mean confident fraction (synthesized frames).
    pub confident: f32,
    /// Mean estimator CPU time per field, ms.
    pub estimate_ms: f64,
    /// Mean of [`FrameResult::depth_ms`], ms.
    pub depth_ms: f64,
    /// Mean warp CPU time per synthesized frame, ms.
    pub warp_ms: f64,
}

impl Summary {
    /// Mean PSNR(SSW) − PSNR(ATW).
    pub fn delta_psnr(&self) -> f64 {
        self.ssw.psnr - self.atw.psnr
    }
}

struct Field {
    /// Pair it describes.
    previous: usize,
    current: usize,
    /// As estimated: the candidates for the next pair.
    estimated: MotionField,
    /// As sent.
    estimate: Estimate,
    estimate_ms: f64,
    /// As estimated.
    depth: Option<DepthField>,
    depth_ms: f64,
}

#[allow(clippy::large_enum_variant)] // one at a time
enum Sent {
    Field(
        MotionField,
        Option<DepthField>,
        Option<HandField>,
        usize,
        u8,
    ),
    SceneCut,
    OverBudget,
}

/// Runs the lab over one sequence.
pub fn run_sequence(
    sequence: &dyn Sequence,
    config: &LabConfig,
) -> Result<Vec<FrameResult>, LabError> {
    let frames = sequence.frames();
    let eyes = sequence.eyes();
    let mut estimator = config.estimator;
    estimator.plane_scale = sequence.plane_scale();
    let ppe = 1.0 / f32::from(sequence.plane_scale());

    if let Some(dir) = &config.dump {
        std::fs::create_dir_all(dir).map_err(|e| LabError::Io(dir.clone(), e))?;
    }

    let mut cache: Vec<(usize, std::rc::Rc<Vec<Plane>>)> = Vec::new();
    let mut load = |index: usize| -> Result<std::rc::Rc<Vec<Plane>>, LabError> {
        if let Some((_, planes)) = cache.iter().find(|(i, _)| *i == index) {
            return Ok(planes.clone());
        }
        let planes = std::rc::Rc::new(sequence.load(index)?);
        if planes.len() != eyes.len()
            || planes
                .iter()
                .any(|p| (p.width(), p.height()) != (eyes[0].width, eyes[0].height))
        {
            return Err(LabError::Format(format!(
                "frame {index} has the wrong size"
            )));
        }
        if cache.len() >= 4 {
            cache.remove(0);
        }
        cache.push((index, planes.clone()));
        Ok(planes)
    };

    let mut gpu = config
        .gpu
        .then(|| Gpu::new(sequence, &estimator, config.depth))
        .transpose()?;
    let mut reals: Vec<usize> = Vec::new();
    let mut field: Option<Field> = None;
    let mut results = Vec::new();
    let mut synthesized = 0usize;
    let mut last_errors: Option<[Errors; 2]> = None;
    // What each hand turns around: it belongs to the avatar.
    let mut tracker = (config.hands.is_some() || config.panels)
        .then(|| HandTracker::new(config.hands.unwrap_or_default()));
    let mut hands: Option<HandField> = None;

    let (first, count) = config.window.unwrap_or((0, frames.len()));
    for index in first..frames.len().min(first.saturating_add(count)) {
        let late_pair = match config.late {
            // Real frames two apart, `late` refreshes before this one.
            Some(late) => match index.checked_sub(late + LATE_STEP) {
                Some(previous) if previous >= first && previous.is_multiple_of(LATE_STEP) => {
                    Some([previous, previous + LATE_STEP])
                }
                _ => continue,
            },
            None => None,
        };
        if let Some(pair) = late_pair {
            field = estimate_pair(
                sequence,
                &mut load,
                &estimator,
                config,
                gpu.as_mut(),
                pair,
                field.take(),
            )?;
            hands = match &field {
                Some(f) => find_hands(sequence, &mut load, f, tracker.as_mut(), config)?,
                None => None,
            };
            reals = pair.to_vec();
        } else if config.cadence.is_real(index) {
            // The PC estimates a field for every new real frame.
            if let Some(&previous) = reals.last() {
                field = estimate_pair(
                    sequence,
                    &mut load,
                    &estimator,
                    config,
                    gpu.as_mut(),
                    [previous, index],
                    field.take(),
                )?;
            }
            hands = None;
            if let Some(f) = &field {
                hands = find_hands(sequence, &mut load, f, tracker.as_mut(), config)?;
            }
            reals.push(index);
            continue;
        }
        let (Some(&current), Some(&previous)) = (reals.last(), reals.iter().rev().nth(1)) else {
            continue; // warm-up: nothing presented or no field possible yet
        };
        let truth_meta = frames[index];
        let (cur_meta, prev_meta) = (frames[current], frames[previous]);
        let interval = cur_meta.render_ns - prev_meta.render_ns;
        let ratio = u32::try_from(interval)
            .ok()
            .and_then(|i| extrapolation_ratio(truth_meta.render_ns, cur_meta.render_ns, i));
        // The vectors of a late warp are whole displacements.
        let ratio = if late_pair.is_some() {
            Some(1.0)
        } else {
            ratio
        };

        let usable = field.as_ref().filter(|f| {
            f.previous == previous && f.current == current && same_space(&prev_meta, &cur_meta)
        });
        let residual = usable.map_or(f32::NAN, |f| f.estimate.mean_residual);
        let (outcome, sent, estimate_ms) = match (usable, ratio) {
            (None, _) => (Outcome::NoField, None, 0.0),
            (Some(f), _) if f.estimate.scene_cut => (Outcome::SceneCut, None, f.estimate_ms),
            (Some(f), None) => (Outcome::Ratio, None, f.estimate_ms),
            (Some(f), Some(_)) => {
                let budget = budget_bytes_per_field(config.budget_kbps, interval as u32);
                match send(&f.estimate, f.depth.as_ref(), hands.as_ref(), budget) {
                    Sent::Field(field, depth, hands, bytes, coarsened) => (
                        Outcome::Synthesized { coarsened },
                        Some((field, depth, hands, bytes)),
                        f.estimate_ms,
                    ),
                    Sent::SceneCut => (Outcome::SceneCut, None, f.estimate_ms),
                    Sent::OverBudget => (Outcome::OverBudget, None, f.estimate_ms),
                }
            }
        };

        let current_planes = load(current)?;
        let truth_planes = load(index)?;
        let mut scores = [[Score::default(); 3]; 2];
        let mut warp_ms = 0.0;
        let received = sent.as_ref().zip(ratio);
        let meshes: Option<Vec<EyeMesh>> = received.map(|((field, depth, hands, _), r)| {
            let mut depth = depth.clone();
            let ipd = sequence.ipd_m();
            let steered = hands.as_ref().zip(ipd).map(|(hands, ipd)| {
                // The lab knows the exact pose the missing frame was drawn with;
                // the headset only its own prediction.
                let lag = (f64::from(hands.lag_ms()) * 1e6) as i64;
                let at =
                    |hand, f: &FrameMeta| controller_at(frames, hand, f.render_ns as i64 - lag);
                let paths = [0, 1].map(|hand| Some([at(hand, &cur_meta)?, at(hand, &truth_meta)?]));
                let shape = field.shape();
                let encoded = [0, 1].map(|eye: usize| {
                    let k = eyes[eye];
                    let side = usize::from(shape.grid_w()) * usize::from(shape.block_px());
                    let scale = (side / k.width).max(1);
                    k.scaled_to(k.width * scale, k.height * scale)
                });
                if let Some(depth) = depth.as_mut() {
                    hands.place(depth, &encoded, ipd);
                }
                let head = (cur_meta.position, cur_meta.orientation);
                if late_pair.is_some() {
                    return hands.steered_alone(field, &encoded, (head, ipd), &paths);
                }
                hands.steered(field, &encoded, (head, ipd), &paths, r)
            });
            let steered = match late_pair {
                Some(_) => steered.or_else(|| {
                    let blocks = field.shape().blocks();
                    Some(Steered {
                        vectors: vec![[0.0; 2]; blocks],
                        front: vec![false; blocks],
                    })
                }),
                None => steered,
            };
            let depth = depth.as_ref().zip(ipd);
            let mesh = |(eye, k): (usize, &snail_ssw::EyeIntrinsics)| {
                let head = depth.map(|(depth, ipd)| HeadMotion {
                    depth,
                    intrinsics: *k,
                    translation: moved(&cur_meta, &truth_meta, eye, ipd),
                });
                match (config.inpaint, head.as_ref()) {
                    (true, Some(head)) => EyeMesh::new_v3(
                        field,
                        eye,
                        [k.width, k.height],
                        ppe,
                        r,
                        head,
                        steered.as_ref(),
                        DEFAULT_DEPTH_CUT_THRESHOLD,
                        [0.0; 3],
                    ),
                    _ => EyeMesh::new(
                        field,
                        eye,
                        [k.width, k.height],
                        ppe,
                        r,
                        head.as_ref(),
                        steered.as_ref(),
                    ),
                }
            };
            eyes.iter().enumerate().map(mesh).collect()
        });
        let text_masks = sequence.static_text(current, index);
        let mut text: Vec<[f64; 2]> = Vec::new();
        let mut around_hands: Vec<[f64; 2]> = Vec::new();
        let text_before_atw = sequence.static_text(current, current);
        let mut sharpness: Vec<f64> = Vec::new();
        let mut bent: Vec<[f64; 2]> = Vec::new();
        let dump_this = config.dump.is_some()
            && sent.is_some()
            && synthesized.is_multiple_of(config.dump_every.max(1));
        let sent_depth = sent.as_ref().and_then(|(_, d, ..)| d.as_ref());
        let prev_hist = if config.inpaint && sent_depth.is_some() {
            usable.and_then(|f| {
                let prev_idx = f.previous;
                let prev_planes = load(prev_idx).ok()?;
                let prev_meta = frames[prev_idx];
                Some((prev_planes, prev_meta))
            })
        } else {
            None
        };
        for (eye, k) in eyes.iter().enumerate() {
            let cur = current_planes[eye].view();
            let truth = truth_planes[eye].view();
            let (atw, valid) =
                prewarp_rotation(cur, *k, cur_meta.orientation, truth_meta.orientation);
            let ssw = match &meshes {
                Some(meshes) => {
                    let (w, h) = (meshes[eye].grid_w(), meshes[eye].grid_h());
                    let mut map = vec![0u8; w * h];
                    bent.extend(out_of_shape(&meshes[eye], cur, |i, level| map[i] = level));
                    if let (true, 0, Some(dir)) = (dump_this, eye, &config.dump) {
                        let file = format!("{}-{index:05}-bent.pgm", sequence.name());
                        write_pgm(&dir.join(file), w, h, &map)?;
                    }
                    let start = Instant::now();
                    let warped = match (config.inpaint, sent_depth, sequence.ipd_m()) {
                        (true, Some(depth), Some(ipd_m)) => {
                            let head_moved = moved(&cur_meta, &truth_meta, eye, ipd_m);
                            let other_eye = (eyes.len() == 2).then(|| {
                                let other = 1 - eye;
                                let ipd_sign = if eye == 0 { 1.0 } else { -1.0 };
                                (
                                    current_planes[other].view(),
                                    eyes[other],
                                    [
                                        ipd_sign * ipd_m - head_moved[0],
                                        -head_moved[1],
                                        -head_moved[2],
                                    ],
                                )
                            });
                            let history = prev_hist.as_ref().and_then(|(pplanes, pmeta)| {
                                // Translation-only history valid while head rotation < ~10 deg.
                                let q0 = cur_meta.orientation.0;
                                let q1 = pmeta.orientation.0;
                                let dot =
                                    (q0[0] * q1[0] + q0[1] * q1[1] + q0[2] * q1[2] + q0[3] * q1[3])
                                        .abs();
                                (dot >= 0.996).then(|| {
                                    let hist_to_cur = moved(&cur_meta, pmeta, eye, ipd_m);
                                    (
                                        pplanes[eye].view(),
                                        depth,
                                        [
                                            hist_to_cur[0] - head_moved[0],
                                            hist_to_cur[1] - head_moved[1],
                                            hist_to_cur[2] - head_moved[2],
                                        ],
                                    )
                                })
                            });
                            draw_mesh_inpainted(
                                cur,
                                &meshes[eye],
                                &InpaintContext {
                                    depth,
                                    eye,
                                    intrinsics: *k,
                                    head_moved,
                                    stick_rotation: [0.0; 3],
                                    other_eye,
                                    history,
                                    depth_gate_tolerance: DEFAULT_DEPTH_GATE_TOLERANCE,
                                },
                            )
                            .0
                        }
                        _ => draw_mesh(cur, &meshes[eye]),
                    };
                    warp_ms += start.elapsed().as_secs_f64() * 1e3;
                    sharpness.extend(
                        text_before_atw
                            .as_ref()
                            .and_then(|m| relative_sharpness(warped.view(), cur, &m[eye])),
                    );
                    prewarp_rotation(
                        warped.view(),
                        *k,
                        cur_meta.orientation,
                        truth_meta.orientation,
                    )
                    .0
                }
                None => atw.clone(),
            };
            let score = |img: PlaneRef<'_>| -> Score {
                Score {
                    psnr: masked_psnr(img, truth, &valid, config.margin).unwrap_or(f64::NAN),
                    ssim: masked_ssim(img, truth, &valid, config.margin).unwrap_or(f64::NAN),
                }
            };
            let s = [score(cur), score(atw.view()), score(ssw.view())];
            if let Some(masks) = &text_masks {
                let mask: Vec<bool> = masks[eye]
                    .iter()
                    .zip(&valid)
                    .map(|(&t, &v)| t && v)
                    .collect();
                let psnr = |img: PlaneRef<'_>| masked_psnr(img, truth, &mask, config.margin);
                if let (Some(a), Some(s)) = (psnr(atw.view()), psnr(ssw.view())) {
                    text.push([a, s]);
                }
            }
            if let Some(mask) = hand_mask(sequence, &truth_meta, eye, &valid) {
                let psnr = |img: PlaneRef<'_>| masked_psnr(img, truth, &mask, config.margin);
                if let (Some(a), Some(s)) = (psnr(atw.view()), psnr(ssw.view())) {
                    around_hands.push([a, s]);
                }
            }
            scores[eye] = s;
            if dump_this && eye == 0 {
                if let Some(dir) = &config.dump {
                    dump_frame(dir, sequence.name(), index, truth, atw.view(), ssw.view())?;
                }
            }
        }
        let mut map_result = Ok(());
        let geometry = Samples::new(sequence, current, index).map(|samples| {
            let (scores, errors) = score_geometry(&samples, meshes.as_deref(), &last_errors);
            last_errors = Some(errors);
            if let (true, Some(dir), Some(meshes)) = (dump_this, &config.dump, &meshes) {
                let (w, h, map) = samples.map(|_, at| mesh_motion(&meshes[0], at));
                let file = format!("{}-{index:05}-motion.pgm", sequence.name());
                map_result = write_pgm(&dir.join(file), w, h, &map);
            }
            scores
        });
        map_result?;
        if sent.is_some() {
            synthesized += 1;
        }
        let mean = |m: usize| {
            let n = eyes.len() as f64;
            Score {
                psnr: scores[..eyes.len()].iter().map(|s| s[m].psnr).sum::<f64>() / n,
                ssim: scores[..eyes.len()].iter().map(|s| s[m].ssim).sum::<f64>() / n,
            }
        };
        results.push(FrameResult {
            index,
            current,
            ratio: ratio.unwrap_or(f32::NAN),
            outcome,
            repeat: mean(0),
            atw: mean(1),
            ssw: mean(2),
            text_psnr: mean_pair(&text),
            hands_psnr: mean_pair(&around_hands),
            text_sharpness: mean_of(&sharpness),
            bent: mean_pair(&bent),
            geometry,
            field_bytes: sent.as_ref().map_or(0, |(.., b)| *b),
            confident: sent.as_ref().map_or(0.0, |(f, ..)| f.confident_fraction()),
            residual,
            estimate_ms,
            depth_ms: usable.map_or(0.0, |f| f.depth_ms),
            warp_ms,
        });
    }
    Ok(results)
}

/// Of the blocks of `frame` with detail, how many per thousand `mesh` draws with a
/// side `[4 %, 25 %]` longer, shorter or more turned than it was. Next to nothing of a
/// room or a menu gets there in a refresh or two unless it is drawn wrong; the edges of
/// what moves over something else do.
fn out_of_shape(
    mesh: &EyeMesh,
    frame: PlaneRef<'_>,
    mut each: impl FnMut(usize, u8),
) -> Option<[f64; 2]> {
    const DETAIL: f32 = 8.0;
    let (mut detailed, mut bent) = (0usize, [0usize; 2]);
    for by in 0..mesh.grid_h() {
        for bx in 0..mesh.grid_w() {
            let quad = mesh.quad(bx, by);
            let [x0, y0] = quad[0].src.map(|c| c as usize);
            let [x1, y1] = quad[2].src.map(|c| c as usize);
            let (mut sum, mut squares, mut n) = (0f32, 0f32, 0f32);
            for y in y0..y1 {
                for x in x0..x1 {
                    let v = f32::from(frame.at(x, y));
                    sum += v;
                    squares += v * v;
                    n += 1.0;
                }
            }
            if n < 16.0 || (squares / n - (sum / n).powi(2)).max(0.0).sqrt() < DETAIL {
                continue;
            }
            detailed += 1;
            let worst = (0..4)
                .map(|i| {
                    let (a, b) = (&quad[i], &quad[(i + 1) % 4]);
                    let was = [b.src[0] - a.src[0], b.src[1] - a.src[1]];
                    let is = [b.dst[0] - a.dst[0], b.dst[1] - a.dst[1]];
                    (is[0] - was[0]).hypot(is[1] - was[1]) / was[0].hypot(was[1])
                })
                .fold(0.0, f32::max);
            for (count, limit) in bent.iter_mut().zip([0.04, 0.25]) {
                *count += usize::from(worst > limit);
            }
            let level = 60 + 60 * u8::from(worst > 0.04) + 120 * u8::from(worst > 0.25);
            each(by * mesh.grid_w() + bx, level);
        }
    }
    (detailed > 0).then(|| bent.map(|n| 1000.0 * n as f64 / detailed as f64))
}

/// Pixels of `eye` within 20 cm of a controller, among the `valid` ones.
fn hand_mask(
    sequence: &dyn Sequence,
    at: &FrameMeta,
    eye: usize,
    valid: &[bool],
) -> Option<Vec<bool>> {
    const AROUND_M: f32 = 0.2;
    let k = sequence.eyes()[eye];
    let offset = sequence.ipd_m()? * (eye as f32 - 0.5);
    let discs: Vec<([f32; 2], f32)> = at
        .hands
        .iter()
        .flatten()
        .filter_map(|(position, _)| {
            let side = at.orientation.rotate([offset, 0.0, 0.0]);
            let view = at.orientation.conjugate().rotate(std::array::from_fn(|i| {
                position[i] - at.position[i] - side[i]
            }));
            let per_tan = k.width as f32 / (k.tan_right - k.tan_left);
            let radius = AROUND_M / (-view[2]).max(0.15) * per_tan;
            Some((k.project(view)?, radius))
        })
        .collect();
    let mut any = false;
    let mask = valid
        .iter()
        .enumerate()
        .map(|(i, &valid)| {
            let (x, y) = ((i % k.width) as f32, (i / k.width) as f32);
            let near = |(c, r): &([f32; 2], f32)| (x - c[0]).hypot(y - c[1]) < *r;
            let inside = valid && discs.iter().any(near);
            any |= inside;
            inside
        })
        .collect();
    any.then_some(mask)
}

/// A controller at any time, between the samples around.
fn controller_at(frames: &[FrameMeta], hand: usize, time: i64) -> Option<Rigid> {
    let known = |f: &&FrameMeta| f.hands[hand].is_some();
    let i = frames.partition_point(|f| (f.render_ns as i64) <= time);
    let a = frames[..i].iter().rev().find(known)?;
    let (pa, qa) = a.hands[hand]?;
    let since = time - a.render_ns as i64;
    if since == 0 {
        return Some((pa, qa));
    }
    let b = frames[i..].iter().find(known)?;
    let gap = (b.render_ns - a.render_ns) as i64;
    (gap <= 60_000_000).then(|| between((pa, qa), b.hands[hand]?, since as f32 / gap as f32))?
}

/// Which blocks of `field` the controllers carried.
fn find_hands(
    sequence: &dyn Sequence,
    load: &mut impl FnMut(usize) -> Result<std::rc::Rc<Vec<Plane>>, LabError>,
    field: &Field,
    tracker: Option<&mut HandTracker>,
    config: &LabConfig,
) -> Result<Option<HandField>, LabError> {
    let all = sequence.frames();
    let [previous, current] = [field.previous, field.current].map(|i| all[i]);
    let (Some(depth), Some(ipd_m)) = (&field.depth, sequence.ipd_m()) else {
        return Ok(None);
    };
    if field.estimate.scene_cut || !same_space(&previous, &current) {
        return Ok(None);
    }
    let (before, now) = (load(field.previous)?, load(field.current)?);
    let picture = |planes: &[Plane]| match planes {
        [left, right] => Some(HandPicture::new([left.view(), right.view()])),
        _ => None,
    };
    let (Some(before), Some(now)) = (picture(&before), picture(&now)) else {
        return Ok(None);
    };
    let eyes = sequence.eyes();
    let frames = HandFrames {
        previous: &before,
        current: &now,
        intrinsics: [eyes[0], eyes[1]],
        heads: [previous, current].map(|m| (m.position, m.orientation)),
        ipd_m,
        lens: None,
    };
    let started = Instant::now();
    let Some(tracker) = tracker else {
        return Ok(None);
    };
    let drawn = [previous, current].map(|m| m.render_ns as i64);
    let controller = |hand: usize, frame: usize, lag_ms: f32| {
        let time = drawn[frame] - (f64::from(lag_ms) * 1e6) as i64;
        config.hands.and_then(|_| controller_at(all, hand, time))
    };
    let found = {
        // What the server does.
        let anchors = anchor_mask(&field.estimate.field);
        if config.panels {
            let field = &field.estimate.field;
            tracker.find_with_panels(&frames, field, depth, &anchors, &controller)
        } else {
            tracker.find_with_anchors(&frames, depth, Some(&anchors), &controller)
        }
    };
    if let (Some(found), true) = (&found, std::env::var_os("SSW_LAB_HANDS").is_some()) {
        if let Some(dir) = std::env::var_os("SSW_LAB_OWNERS") {
            let shape = found.shape();
            let (w, h) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
            let anchors = anchor_mask(&field.estimate.field);
            let grey = |i: usize| match (found.owner()[i], anchors[i]) {
                (0, false) => 0,
                (0, true) => 90,
                (o, _) => 125 + 25 * o,
            };
            let bytes: Vec<u8> = (0..w * h).map(grey).collect();
            let path = std::path::Path::new(&dir).join(format!("owner-{}.pgm", field.current));
            write_pgm(&path, w, h, &bytes)?;
        }
        let n = found.owner().iter().filter(|&&o| o > 0).count();
        let ms = started.elapsed().as_secs_f32() * 1e3;
        let (id, lag) = (current.frame_id, found.lag_ms());
        eprintln!("hands {id} blocks {n} lag {lag} in {ms:.1} ms");
    }
    Ok(found)
}

fn mean_of(values: &[f64]) -> Option<f64> {
    (!values.is_empty()).then(|| values.iter().sum::<f64>() / values.len() as f64)
}

/// Scores `[ATW, SSW]` of one missing frame; without a field SSW is ATW.
fn score_geometry(
    samples: &Samples,
    meshes: Option<&[EyeMesh]>,
    last: &Option<[Errors; 2]>,
) -> ([Geometry; 2], [Errors; 2]) {
    // ATW only turns the image, and the truth is what remains after that.
    let (atw, atw_errors) = samples.score(|_, _| [0.0; 2], last.as_ref().map(|l| &l[0]));
    let before = last.as_ref().map(|l| &l[1]);
    let (ssw, ssw_errors) = match meshes {
        None => samples.score(|_, _| [0.0; 2], before),
        Some(meshes) => samples.score(|eye, at| mesh_motion(&meshes[eye], at), before),
    };
    ([atw, ssw], [atw_errors, ssw_errors])
}

fn mean_pair(values: &[[f64; 2]]) -> Option<[f64; 2]> {
    let n = values.len() as f64;
    (!values.is_empty()).then(|| [0, 1].map(|i| values.iter().map(|v| v[i]).sum::<f64>() / n))
}

fn same_space(a: &FrameMeta, b: &FrameMeta) -> bool {
    a.config_revision == b.config_revision
        && a.reference_space_generation == b.reference_space_generation
}

fn estimate_pair(
    sequence: &dyn Sequence,
    load: &mut impl FnMut(usize) -> Result<std::rc::Rc<Vec<Plane>>, LabError>,
    estimator: &EstimatorConfig,
    config: &LabConfig,
    gpu: Option<&mut Gpu>,
    [previous, current]: [usize; 2],
    last: Option<Field>,
) -> Result<Option<Field>, LabError> {
    let frames = sequence.frames();
    if !same_space(&frames[previous], &frames[current]) {
        return Ok(None);
    }
    let prev_planes = load(previous)?;
    let cur_planes = load(current)?;
    let inputs: Vec<EyeInput<'_>> = sequence
        .eyes()
        .iter()
        .enumerate()
        .map(|(eye, &k)| EyeInput {
            previous: prev_planes[eye].view(),
            current: cur_planes[eye].view(),
            intrinsics: k,
        })
        .collect();
    // The previous field is a valid temporal candidate only if it ends where
    // this one starts and was not a cut.
    let temporal = last
        .as_ref()
        .filter(|f| config.temporal && f.current == previous && !f.estimate.scene_cut)
        .map(|f| &f.estimated);
    let start = Instant::now();
    let (from, to) = (&frames[previous], &frames[current]);
    if let Some(gpu) = gpu {
        let (result, depth, [estimate_ms, depth_ms]) = gpu.run(&inputs, [from, to], temporal)?;
        let mut field = Field {
            previous,
            current,
            estimated: result.field.clone(),
            estimate: result,
            estimate_ms,
            depth,
            depth_ms,
        };
        attach(&mut field, &inputs, [from, to], sequence, estimator);
        return Ok(Some(field));
    }
    let depth = match (config.depth, sequence.ipd_m(), inputs.as_slice()) {
        (Some(depth), Some(ipd), [left, right]) => Some(solve_depth(
            [*left, *right],
            from,
            to,
            ipd,
            estimator,
            &depth,
        )?),
        _ => None,
    };
    let depth_ms = start.elapsed().as_secs_f64() * 1e3;
    let result = match &depth {
        None => estimate(
            &inputs,
            from.orientation,
            to.orientation,
            estimator,
            temporal,
        ),
        Some(depth) => {
            let ipd = sequence.ipd_m().unwrap_or(0.0);
            let block = block_side(estimator);
            let turn_and_move = |eye: usize, input: &EyeInput<'_>| {
                compensate_head(
                    input,
                    from.orientation,
                    to.orientation,
                    moved(to, from, eye, ipd),
                    depth,
                    eye,
                    block,
                )
            };
            let eyes: Vec<_> = inputs
                .iter()
                .enumerate()
                .map(|(eye, input)| CompensatedEye {
                    previous: turn_and_move(eye, input),
                    current: input.current,
                })
                .collect();
            estimate_compensated(&eyes, estimator, temporal)
        }
    }
    .map_err(|e| LabError::Usage(format!("estimator: {e:?}")))?;
    let mut field = Field {
        previous,
        current,
        estimated: result.field.clone(),
        estimate: result,
        estimate_ms: 0.0,
        depth,
        depth_ms,
    };
    attach(&mut field, &inputs, [from, to], sequence, estimator);
    field.estimate_ms = start.elapsed().as_secs_f64() * 1e3;
    Ok(Some(field))
}

/// [`attach_to_head`] on what will be sent.
fn attach(
    field: &mut Field,
    inputs: &[EyeInput<'_>],
    [from, to]: [&FrameMeta; 2],
    sequence: &dyn Sequence,
    estimator: &EstimatorConfig,
) {
    if let (Some(depth), Some(ipd), [left, right]) = (&mut field.depth, sequence.ipd_m(), inputs) {
        attach_to_head(
            &mut field.estimate.field,
            depth,
            &[left, right].map(|e| {
                let scale = usize::from(estimator.plane_scale);
                let (w, h) = (e.current.width() * scale, e.current.height() * scale);
                e.intrinsics.scaled_to(w, h)
            }),
            &[0, 1].map(|eye| moved(to, from, eye, ipd)),
            None,
        );
    }
}

/// Side of a block in stored pixels.
fn block_side(estimator: &EstimatorConfig) -> usize {
    usize::from(estimator.block_px / estimator.plane_scale)
}

/// Movement of `eye` between two frames, in the view axes of the first.
fn moved(from: &FrameMeta, to: &FrameMeta, eye: usize, ipd: f32) -> [f32; 3] {
    let offset = if eye == 0 { -ipd } else { ipd } / 2.0;
    eye_translation(
        (from.position, from.orientation),
        (to.position, to.orientation),
        offset,
    )
}

/// Depth of frame `to`.
fn solve_depth(
    eyes: [EyeInput<'_>; 2],
    from: &FrameMeta,
    to: &FrameMeta,
    ipd: f32,
    estimator: &EstimatorConfig,
    config: &DepthConfig,
) -> Result<DepthField, LabError> {
    let scale = usize::from(estimator.plane_scale);
    let (width, height) = (eyes[0].current.width(), eyes[0].current.height());
    let shape = FieldShape::covering(
        2,
        width * scale,
        height * scale,
        estimator.block_px,
        estimator.quant,
    )
    .map_err(|e| LabError::Usage(format!("depth grid: {e:?}")))?;
    let turned = eyes
        .map(|e| prewarp_rotation(e.previous, e.intrinsics, from.orientation, to.orientation).0);
    let inputs = [0, 1].map(|eye| DepthInput {
        current: eyes[eye].current,
        previous: turned[eye].view(),
        intrinsics: eyes[eye].intrinsics,
        moved: moved(to, from, eye, ipd),
    });
    let depth = estimate_depth(&inputs, ipd, shape, block_side(estimator), config);
    Ok(depth)
}

fn send(
    estimate: &Estimate,
    depth: Option<&DepthField>,
    hands: Option<&HandField>,
    budget: usize,
) -> Sent {
    if estimate.scene_cut {
        return Sent::SceneCut;
    }
    let mut depth = depth.cloned();
    if let (Some(depth), Some(hands)) = (&mut depth, hands) {
        hands.make_room(depth);
    }
    let Some(fitted) = fit_to_budget(&estimate.field, depth.as_ref(), hands, budget) else {
        return Sent::OverBudget;
    };
    let (shape, wire) = (fitted.field.shape(), &fitted.payload);
    // What the headset decodes, not what the PC holds.
    let encoding = Encoding::DeltaZeroRun;
    let decoded = match (&fitted.depth, &fitted.hands) {
        (Some(_), Some(hands)) => decode_with_hands(shape, encoding, wire, hands.has_panels())
            .map(|(field, depth, hands)| (field, Some(depth), Some(hands))),
        (Some(_), None) => decode_with_depth(shape, encoding, wire)
            .map(|(field, depth)| (field, Some(depth), None)),
        (None, _) => decode_payload(shape, encoding, wire).map(|field| (field, None, None)),
    };
    let (field, depth, hands) = decoded.expect("codec round trip");
    debug_assert_eq!((&field, &depth), (&fitted.field, &fitted.depth));
    let bytes = wire.len();
    Sent::Field(
        field,
        depth.map(|d| d.field()),
        hands,
        bytes,
        fitted.coarsened,
    )
}

fn dump_frame(
    dir: &std::path::Path,
    name: &str,
    index: usize,
    truth: PlaneRef<'_>,
    atw: PlaneRef<'_>,
    ssw: PlaneRef<'_>,
) -> Result<(), LabError> {
    let (w, h) = (truth.width(), truth.height());
    let mut data = vec![0u8; 4 * w * h];
    for y in 0..h {
        for x in 0..w {
            let row = y * 4 * w;
            data[row + x] = truth.at(x, y);
            data[row + w + x] = atw.at(x, y);
            data[row + 2 * w + x] = ssw.at(x, y);
            data[row + 3 * w + x] =
                (u16::from(ssw.at(x, y).abs_diff(truth.at(x, y))) * 4).min(255) as u8;
        }
    }
    write_pgm(&dir.join(format!("{name}-{index:05}.pgm")), 4 * w, h, &data)
}

/// Aggregates per-frame results.
pub fn summarize(name: &str, results: &[FrameResult]) -> Summary {
    let synth: Vec<&FrameResult> = results
        .iter()
        .filter(|r| matches!(r.outcome, Outcome::Synthesized { .. }))
        .collect();
    let count = |o: Outcome| results.iter().filter(|r| r.outcome == o).count();
    let mean_score = |f: fn(&FrameResult) -> Score| {
        let valid: Vec<Score> = results
            .iter()
            .map(f)
            .filter(|s| s.psnr.is_finite() && s.ssim.is_finite())
            .collect();
        let n = valid.len().max(1) as f64;
        Score {
            psnr: valid.iter().map(|s| s.psnr).sum::<f64>() / n,
            ssim: valid.iter().map(|s| s.ssim).sum::<f64>() / n,
        }
    };
    let deltas: Vec<f64> = results
        .iter()
        .map(|r| r.ssw.psnr - r.atw.psnr)
        .filter(|d| d.is_finite())
        .collect();
    let bytes: Vec<f64> = synth.iter().map(|r| r.field_bytes as f64).collect();
    let estimates: Vec<f64> = results
        .iter()
        .map(|r| r.estimate_ms)
        .filter(|&ms| ms > 0.0)
        .collect();
    let mean = |v: &[f64]| v.iter().sum::<f64>() / v.len().max(1) as f64;
    Summary {
        name: name.to_owned(),
        frames: results.len(),
        synthesized: synth.len(),
        scene_cuts: count(Outcome::SceneCut),
        over_budget: count(Outcome::OverBudget),
        no_field: count(Outcome::NoField),
        ratio_skips: count(Outcome::Ratio),
        coarsened: synth
            .iter()
            .filter(|r| r.outcome != Outcome::Synthesized { coarsened: 0 })
            .count(),
        repeat: mean_score(|r| r.repeat),
        atw: mean_score(|r| r.atw),
        ssw: mean_score(|r| r.ssw),
        text_psnr: mean_pair(
            &results
                .iter()
                .filter_map(|r| r.text_psnr)
                .collect::<Vec<_>>(),
        ),
        hands_psnr: mean_pair(
            &results
                .iter()
                .filter_map(|r| r.hands_psnr)
                .collect::<Vec<_>>(),
        ),
        text_sharpness: mean_of(
            &results
                .iter()
                .filter_map(|r| r.text_sharpness)
                .collect::<Vec<_>>(),
        ),
        bent: mean_pair(&results.iter().filter_map(|r| r.bent).collect::<Vec<_>>()),
        geometry: results
            .iter()
            .filter_map(|r| r.geometry)
            .reduce(|mut total, frame| {
                for (t, f) in total.iter_mut().zip(&frame) {
                    t.merge(f);
                }
                total
            }),
        delta_p5: quantile(&deltas, 0.05).unwrap_or(0.0),
        worse_frames: deltas.iter().filter(|&&d| d < WORSE_DB).count(),
        bytes_p50: quantile(&bytes, 0.5).unwrap_or(0.0) as usize,
        bytes_p95: quantile(&bytes, 0.95).unwrap_or(0.0) as usize,
        confident: synth.iter().map(|r| r.confident).sum::<f32>() / synth.len().max(1) as f32,
        estimate_ms: mean(&estimates),
        depth_ms: mean(&results.iter().map(|r| r.depth_ms).collect::<Vec<_>>()),
        warp_ms: mean(&synth.iter().map(|r| r.warp_ms).collect::<Vec<_>>()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cadences_pick_the_real_frames() {
        let real = |c: Cadence| (0..8).filter(|&i| c.is_real(i)).collect::<Vec<_>>();
        assert_eq!(real(Cadence::Half), [0, 2, 4, 6]);
        assert_eq!(real(Cadence::Drop(4)), [0, 1, 2, 4, 5, 6]);
        assert_eq!(real(Cadence::Every(3)), [0, 3, 6]);
        assert_eq!(real(Cadence::Stall(4)), [0, 1, 4, 5]);
    }
}
