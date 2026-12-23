//! Quality guards over the built-in scenes and the recording format. Sizes
//! are small so the debug build stays fast; `ssw-lab` itself defaults to
//! larger frames.

use snail_ssw::{DepthConfig, EstimatorConfig, Scan, SettleConfig};
use ssw_lab::run::{run_sequence, summarize, Cadence, LabConfig, Outcome, Summary};
use ssw_lab::scenes::catalog;
use ssw_lab::{rooms, Recording, RecordingWriter, RoomSequence, Sequence, SyntheticSequence};

const SIZE: (usize, usize) = (128, 136);
const FRAMES: usize = 18;

fn scene(name: &str, eyes: usize) -> SyntheticSequence {
    let spec = catalog(SIZE.0, FRAMES)
        .into_iter()
        .find(|s| s.name == name)
        .unwrap();
    SyntheticSequence::new(spec, eyes, SIZE.0, SIZE.1, FRAMES).unwrap()
}

fn lab(name: &str, cadence: Cadence) -> Summary {
    let config = LabConfig {
        cadence,
        ..LabConfig::default()
    };
    let sequence = scene(name, 1);
    let summary = summarize(name, &run_sequence(&sequence, &config).unwrap());
    println!(
        "{name:<11} {cadence}: repeat {:.2} ATW {:.2} SSW {:.2} Δ{:+.2} p5 {:+.2} cuts {} worse {}",
        summary.repeat.psnr,
        summary.atw.psnr,
        summary.ssw.psnr,
        summary.delta_psnr(),
        summary.delta_p5,
        summary.scene_cuts,
        summary.worse_frames
    );
    summary
}

#[test]
fn no_motion_and_head_rotation_only_cost_nothing() {
    let s = lab("static", Cadence::Half);
    assert_eq!(s.synthesized, s.frames);
    assert_eq!((s.repeat.psnr, s.atw.psnr, s.ssw.psnr), (60.0, 60.0, 60.0));

    // Pure head rotation is ATW's job; the head-compensated field must be
    // (nearly) zero and SSW must not change the result.
    let s = lab("yaw", Cadence::Half);
    assert!(s.atw.psnr > s.repeat.psnr + 8.0);
    assert!(s.delta_psnr().abs() < 0.2, "{}", s.delta_psnr());
    assert_eq!(s.worse_frames, 0);
}

/// Smallest PSNR accepted over static text with a still head.
const MIN_TEXT_DB: f64 = 33.0;
/// Smallest mean gain over ATW accepted on moving content at the test size
/// (the default 192×208 run gains 4.5–6 dB).
const MIN_GAIN_DB: f64 = 1.5;

#[test]
fn moving_content_beats_reprojection_in_both_cadences() {
    for name in ["object", "yaw-object", "crossing", "orbit"] {
        for cadence in [Cadence::Half, Cadence::Drop(3)] {
            let s = lab(name, cadence);
            assert_eq!(s.synthesized, s.frames, "{name} {cadence}");
            assert!(
                s.delta_psnr() > MIN_GAIN_DB,
                "{name} {cadence}: Δ {:.2}",
                s.delta_psnr()
            );
            assert!(s.ssw.ssim > s.atw.ssim, "{name} {cadence}");
            assert_eq!(s.worse_frames, 0, "{name} {cadence}");
            assert!(s.bytes_p95 < 1_352, "{name}: one chunk per field");
        }
    }
}

/// SSW-14: an object and a laser passing over a menu must not deform the
/// static text around them (before, ~29 dB over the text pixels).
#[test]
fn static_text_survives_what_passes_in_front_of_it() {
    for cadence in [Cadence::Half, Cadence::Every(3)] {
        let s = lab("text", cadence);
        let [atw, ssw] = s.text_psnr.unwrap();
        println!("text {cadence}: ATW {atw:.2} SSW {ssw:.2}");
        assert_eq!(atw, 60.0, "static head, static text: a repeat is perfect");
        assert!(ssw > MIN_TEXT_DB, "{cadence}: {ssw:.2}");
        assert!(s.delta_psnr() > 0.0, "{cadence}: {:.2}", s.delta_psnr());
        // While the head turns the text costs next to nothing over ATW.
        let s = lab("text-yaw", cadence);
        let [atw, ssw] = s.text_psnr.unwrap();
        println!("text-yaw {cadence}: ATW {atw:.2} SSW {ssw:.2}");
        assert!(ssw > atw - 0.6, "{cadence}: ATW {atw:.2} SSW {ssw:.2}");
    }
}

/// SSW-10: refreshes after a whole source interval are still better than
/// snapping back to the unwarped frame.
#[test]
fn a_late_frame_is_extrapolated_past_one_interval() {
    for name in ["object", "yaw-object", "crossing"] {
        let s = lab(name, Cadence::Stall(5));
        assert_eq!((s.synthesized, s.ratio_skips), (s.frames, 0), "{name}");
        assert!(s.delta_psnr() > 2.0, "{name}: {:.2}", s.delta_psnr());
        assert_eq!(s.worse_frames, 0, "{name}");
    }
}

#[test]
fn scene_cut_falls_back_to_reprojection() {
    let s = lab("cut", Cadence::Half);
    assert_eq!(s.scene_cuts, 1);
    assert_eq!(s.worse_frames, 0);
    assert!(s.delta_psnr() > 2.0);
}

#[test]
fn tiny_budget_coarsens_the_field_and_never_drops_it() {
    let sequence = scene("crossing", 1);
    let run = |kbps| {
        let config = LabConfig {
            budget_kbps: kbps,
            ..LabConfig::default()
        };
        summarize("crossing", &run_sequence(&sequence, &config).unwrap())
    };
    let roomy = run(2_000);
    assert_eq!(roomy.coarsened, 0);
    // ~27.8 ms per field: 40 kbps ≈ 138 B, below the block-16 field but
    // enough at block 32; 1 kbps (3 B) does not even fit a field of zeros.
    let tight = run(40);
    assert!(tight.coarsened > 0 && tight.synthesized > 0, "{tight:?}");
    assert!(tight.bytes_p95 <= 138);
    let starved = run(1);
    assert_eq!(starved.synthesized, 0);
    assert_eq!(starved.over_budget, starved.frames);
    assert_eq!(starved.ssw, starved.atw);
}

#[test]
fn recording_round_trip_reproduces_the_synthetic_run() {
    let synthetic = scene("yaw-object", 2);
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR")).join("ssw-lab-roundtrip");
    let _ = std::fs::remove_dir_all(&dir);
    let mut writer =
        RecordingWriter::create(&dir, synthetic.plane_scale(), Some(0.063), synthetic.eyes())
            .unwrap();
    for (i, meta) in synthetic.frames().iter().enumerate() {
        let planes = synthetic.load(i).unwrap();
        let views: Vec<_> = planes.iter().map(|p| p.view()).collect();
        writer.push(meta, &views).unwrap();
    }
    assert_eq!(writer.finish().unwrap(), FRAMES);

    let recording = Recording::open(&dir).unwrap();
    assert_eq!(recording.eyes(), synthetic.eyes());
    assert_eq!(recording.plane_scale(), 2);
    assert_eq!(recording.ipd_m(), Some(0.063));
    for (a, b) in recording.frames().iter().zip(synthetic.frames()) {
        assert_eq!(
            (a.frame_id, a.render_ns, a.config_revision),
            (b.frame_id, b.render_ns, b.config_revision)
        );
        // Orientation goes through text with full f32 precision.
        assert!(a
            .orientation
            .0
            .iter()
            .zip(b.orientation.0)
            .all(|(x, y)| (x - y).abs() < 1e-6));
    }
    assert_eq!(recording.load(5).unwrap(), synthetic.load(5).unwrap());

    let config = LabConfig::default();
    let from_disk = run_sequence(&recording, &config).unwrap();
    let in_memory = run_sequence(&synthetic, &config).unwrap();
    assert_eq!(from_disk.len(), in_memory.len());
    for (a, b) in from_disk.iter().zip(&in_memory) {
        assert_eq!(
            (a.index, a.outcome, a.field_bytes),
            (b.index, b.outcome, b.field_bytes)
        );
        assert!((a.ssw.psnr - b.ssw.psnr).abs() < 0.05, "{a:?} vs {b:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn recentering_resets_estimation() {
    // A reference-space change between real frames 8 and 10 leaves frame 11
    // (pair 8 → 10) without a field; later frames recover.
    struct Recentered(SyntheticSequence, Vec<ssw_lab::FrameMeta>);
    impl Sequence for Recentered {
        fn name(&self) -> &str {
            "recentered"
        }
        fn plane_scale(&self) -> u8 {
            2
        }
        fn eyes(&self) -> &[snail_ssw::EyeIntrinsics] {
            self.0.eyes()
        }
        fn frames(&self) -> &[ssw_lab::FrameMeta] {
            &self.1
        }
        fn load(&self, i: usize) -> Result<Vec<snail_ssw::Plane>, ssw_lab::LabError> {
            self.0.load(i)
        }
    }
    let base = scene("object", 1);
    let mut frames = base.frames().to_vec();
    for f in &mut frames[10..] {
        f.reference_space_generation = 2;
    }
    let results = run_sequence(&Recentered(base, frames), &LabConfig::default()).unwrap();
    let outcome = |i| results.iter().find(|r| r.index == i).unwrap().outcome;
    assert_eq!(outcome(11), Outcome::NoField);
    assert_eq!(outcome(9), Outcome::Synthesized { coarsened: 0 });
    assert_eq!(outcome(13), Outcome::Synthesized { coarsened: 0 });
}

/// SSW-16: the geometric score of a room at a size that keeps debug fast.
fn room_geometry(name: &str) -> [ssw_lab::Geometry; 2] {
    room_geometry_with(name, None)
}

fn room_geometry_with(name: &str, depth: Option<DepthConfig>) -> [ssw_lab::Geometry; 2] {
    let spec = rooms().into_iter().find(|r| r.name == name).unwrap();
    let sequence = RoomSequence::new(spec, 2, 320, 360, 10).unwrap();
    let config = LabConfig {
        estimator: EstimatorConfig {
            scan: Scan::Parallel,
            settle: match depth {
                Some(_) => SettleConfig::default().over_depth(),
                None => SettleConfig::default(),
            },
            ..EstimatorConfig::default()
        },
        depth,
        ..LabConfig::default()
    };
    let summary = summarize(name, &run_sequence(&sequence, &config).unwrap());
    assert_eq!(summary.synthesized, summary.frames, "{name}");
    let geometry = summary.geometry.unwrap();
    for (method, g) in ["ATW", "SSW"].iter().zip(&geometry) {
        println!("{name} {method}: {:.3?}", g.values());
    }
    geometry
}

/// V1 of `SSW_V2_PLAN.md`: image grain alone moves nothing.
#[test]
fn a_still_room_stays_still() {
    let [_, ssw] = room_geometry("room-still");
    assert!(ssw.error.value() < 0.1, "{:?}", ssw.values());
    assert!(ssw.flicker.value() < 0.1, "{:?}", ssw.values());
}

/// The view moves whole: the field must still fit and help.
#[test]
fn walking_with_the_stick_is_always_synthesized() {
    let [atw, ssw] = room_geometry("room-stick");
    assert!(ssw.error.value() < atw.error.value(), "{:?}", ssw.values());
}

/// The 2D field still bends a static world a little when the head translates
/// (`SSW_STATIC_WORLD_PLAN.md` §1). V1 took most of it away, which the upper
/// bounds keep; the rest needs depth (V2, the tests below).
#[test]
fn known_defect_a_static_world_wobbles_when_the_head_translates() {
    for (name, bend, flicker) in [("room-sway", 0.25, 0.3), ("room-neck-yaw", 0.25, 0.4)] {
        let [atw, ssw] = room_geometry(name);
        assert!(atw.bend.value() < 0.05 && atw.flicker.value() < 0.1);
        assert!(ssw.bend.value() > 2.0 * atw.bend.value(), "{name}");
        assert!(ssw.bend.value() < bend, "{name}: {:?}", ssw.values());
        assert!(ssw.flicker.value() < flicker, "{name}: {:?}", ssw.values());
    }
}

/// V2 of `SSW_V2_PLAN.md`: with depth and the real pose a static world moves
/// as one piece.
fn static_world_with_depth(name: &str) {
    let [_, flat] = room_geometry(name);
    let [_, deep] = room_geometry_with(name, Some(DepthConfig::default()));
    let (error, flicker) = (deep.error.value(), deep.flicker.value());
    assert!(
        error < 0.25 && flicker < 0.15,
        "{name}: {:?}",
        deep.values()
    );
    assert!(
        error < 0.5 * flat.error.value(),
        "{name}: {:?}",
        flat.values()
    );
}

#[test]
fn depth_holds_a_static_world_when_the_head_sways() {
    static_world_with_depth("room-sway");
}

#[test]
fn depth_holds_a_static_world_when_the_head_turns() {
    static_world_with_depth("room-neck-yaw");
}
