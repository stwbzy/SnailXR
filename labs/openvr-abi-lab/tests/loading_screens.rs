//! Loads a level the way games do and looks at the video the headset would get.
//!
//! `cpp/loading_probe.cpp` plays the game: native, Vulkan, through the system `libopenvr_api`.
//! It talks to the real `vrclient.so`, and that one to the real frame host with its encoder.
//!
//! Set `SNAILXR_LOADING_OUT=DIR` to keep a contact sheet (`KIND.png`) of each load.

mod common;

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use common::{find_or_build_vrclient_so, TempDir};
use openvr_abi_lab::LOADING_PROBE_BIN;
use snail_core::{
    ClockDomain, DurationNs, HeadsetOptics, Pose, PoseComponentState, PoseSample, PoseValidity,
    ReferenceSpaceGeneration, SessionId, TimestampNs,
};
use snail_gpu::ResampleQuality;
use snail_local_ipc::{
    bind_v2_listener, serve_v2_connection_until, BodySnapshot, LatestPoseInputSlot, PoseSource,
    PoseUpdate, ServerEpoch, SystemMonotonicClock,
};
use snail_protocol::CodecId;
use snail_server::{
    DynamicStreamController, FrameHostConfig, FrameIpcHostService, LiveVideoMailbox,
};

const RENDER_NODE: &str = "/dev/dri/renderD128";
const EYE: u32 = 320;
/// Size of the video, both eyes.
const VIDEO: (usize, usize) = (EYE as usize * 2, EYE as usize);

const SCENE: [u8; 3] = [217, 115, 26];
const SKY: [u8; 3] = [26, 77, 204];
const PANEL: [u8; 3] = [230, 230, 230];
const COLOR: [u8; 3] = [13, 89, 38];

/// Where to look in the left eye, as a fraction of it.
const MIDDLE: (f32, f32) = (0.535, 0.48);
const CORNER: (f32, f32) = (0.10, 0.10);

/// Only one load at a time: they share the GPU, and with whatever the user is doing.
static GPU: Mutex<()> = Mutex::new(());

struct Frame {
    at_ns: u64,
    rgb: Vec<u8>,
}

impl Frame {
    fn at(&self, (x, y): (f32, f32)) -> [u8; 3] {
        let (w, h) = VIDEO;
        let x = (x * (w / 2) as f32) as usize;
        let y = (y * h as f32) as usize;
        let i = (y * w + x) * 3;
        [self.rgb[i], self.rgb[i + 1], self.rgb[i + 2]]
    }

    /// Centre and width of the panel in the left eye, as fractions of it.
    fn panel(&self) -> ((f32, f32), f32) {
        let (w, h) = VIDEO;
        let (mut x0, mut x1, mut y0, mut y1) = (w, 0, h, 0);
        for y in 0..h {
            // The top panel is the measured one; another may hang below it.
            if y1 > 0 && y > y1 {
                break;
            }
            for x in 0..w / 2 {
                let i = (y * w + x) * 3;
                if self.rgb[i..i + 3].iter().all(|&c| c > 190) {
                    (x0, x1) = (x0.min(x), x1.max(x + 1));
                    (y0, y1) = (y0.min(y), y + 1);
                }
            }
        }
        assert!(x1 > x0, "no panel in the picture");
        let eye = EYE as f32;
        (
            ((x0 + x1) as f32 / 2.0 / eye, (y0 + y1) as f32 / 2.0 / eye),
            (x1 - x0) as f32 / eye,
        )
    }
}

struct Load {
    kind: String,
    frames: Vec<Frame>,
    phases: Vec<(String, u64)>,
    /// Where the game's own projection puts the panel.
    panel_spot: (f32, f32),
}

fn distance(a: [u8; 3], b: [u8; 3]) -> u8 {
    a.iter().zip(b).map(|(a, b)| a.abs_diff(b)).max().unwrap()
}

impl Load {
    fn starts(&self, phase: &str) -> u64 {
        self.phases
            .iter()
            .find(|(name, _)| name == phase)
            .unwrap_or_else(|| panic!("{}: no phase {phase}", self.kind))
            .1
    }

    /// Frames from `from_ms` after `phase` starts until the next phase.
    fn during(&self, phase: &str, from_ms: u64) -> Vec<&Frame> {
        let start = self.starts(phase);
        let end = self
            .phases
            .iter()
            .map(|p| p.1)
            .filter(|&t| t > start)
            .min()
            .unwrap_or(u64::MAX);
        let from = start + from_ms * 1_000_000;
        self.frames
            .iter()
            .filter(|f| (from..end).contains(&f.at_ns))
            .collect()
    }

    /// Every frame of `phase`, once `settle_ms` have passed, has `want` at `spot`.
    fn expect(&self, phase: &str, settle_ms: u64, spot: (f32, f32), want: [u8; 3]) {
        let frames = self.during(phase, settle_ms);
        assert!(frames.len() >= 5, "{}: {phase} has no video", self.kind);
        for f in frames {
            let got = f.at(spot);
            assert!(
                distance(got, want) <= 14,
                "{}: {phase}+{} ms at {spot:?}: got {got:?}, want {want:?}",
                self.kind,
                (f.at_ns - self.starts(phase)) / 1_000_000
            );
        }
    }

    /// The panel, one metre wide, is within 2 cm of where the game put it.
    fn expect_panel_in_place(&self) {
        let frames = self.during("loading", 400);
        let (got, metre) = frames.first().expect("video while loading").panel();
        let want = self.panel_spot;
        let off = [(got.0 - want.0) / metre, (got.1 - want.1) / metre];
        println!("   {}: panel off by {off:.3?} m", self.kind);
        assert!(
            off.iter().all(|m| m.abs() <= 0.02),
            "{}: panel {off:.3?} m away from its place",
            self.kind
        );
    }

    /// The headset keeps getting new pictures from the first fade to the end.
    fn expect_no_gap(&self, max_ms: u64) {
        let (from, to) = (self.starts("fade_out"), self.starts("end"));
        let mut last = from;
        for f in self.frames.iter().filter(|f| (from..to).contains(&f.at_ns)) {
            let gap = f.at_ns.saturating_sub(last) / 1_000_000;
            assert!(
                gap <= max_ms,
                "{}: {gap} ms without video, {} ms after the fade began",
                self.kind,
                (last - from) / 1_000_000
            );
            last = f.at_ns;
        }
    }

    /// Between two pictures `spot` never moves more than `max` levels.
    fn expect_smooth(&self, phase: &str, spot: (f32, f32), max: u8) {
        for pair in self.during(phase, 0).windows(2) {
            let (a, b) = (pair[0].at(spot), pair[1].at(spot));
            assert!(
                distance(a, b) <= max,
                "{}: {phase} jumps from {a:?} to {b:?} at {} ms",
                self.kind,
                (pair[1].at_ns - self.starts(phase)) / 1_000_000
            );
        }
    }

    fn summary(&self) {
        println!("== {} ({} frames)", self.kind, self.frames.len());
        for (name, _) in &self.phases {
            let frames = self.during(name, 0);
            let show = |f: Option<&&Frame>| f.map(|f| (f.at(MIDDLE), f.at(CORNER)));
            println!(
                "   {name:9} {:3} frames  first {:?}  last {:?}",
                frames.len(),
                show(frames.first()),
                show(frames.last())
            );
        }
    }
}

fn publish_poses(slot: &LatestPoseInputSlot, stop: &AtomicBool, floor_offset: f32) {
    let clock = SystemMonotonicClock;
    let mut sequence = 0;
    while !stop.load(Ordering::Acquire) {
        sequence += 1;
        let now = clock.now().unwrap();
        let headset = TimestampNs::new(ClockDomain::Headset, now.as_nanos());
        let later = |t: TimestampNs| t.checked_add(DurationNs::new(60_000_000)).unwrap();
        let _ = slot.try_publish_head(PoseUpdate {
            source: PoseSource::QuestM6,
            source_space_id: 1,
            session_id: SessionId::new(1),
            sequence,
            reference_space_generation: ReferenceSpaceGeneration::INITIAL,
            clock_mapping_revision: 1,
            spatial_transform_revision: 1,
            observed_at_headset: headset,
            pose_time_headset: headset,
            target_display_time_headset: later(headset),
            received_at_pc: now,
            observed_at_pc: now,
            pose_time_pc: now,
            target_display_time_pc: later(now),
            mapping_uncertainty: DurationNs::new(100_000),
            head: PoseSample {
                pose: Pose {
                    position: [0.3, 1.25, -0.2],
                    ..Pose::IDENTITY
                },
                validity: PoseValidity {
                    position: PoseComponentState::Tracked,
                    orientation: PoseComponentState::Tracked,
                    linear_velocity_valid: false,
                    angular_velocity_valid: false,
                },
                predicted: false,
            },
        });
        if floor_offset != 0.0 {
            let _ = slot.try_publish_body(BodySnapshot {
                revision: 1,
                source_sequence: sequence,
                pose_time_pc_ns: now.as_nanos(),
                calibrated: true,
                world_y_offset_m: floor_offset,
                ..BodySnapshot::EMPTY
            });
        }
        thread::sleep(Duration::from_millis(8));
    }
}

/// Runs one load and returns its video, or `None` on a PC without the needed GPU.
fn run(kind: &str, floor_offset: f32) -> Option<Load> {
    let _one_at_a_time = GPU.lock().unwrap_or_else(|e| e.into_inner());
    if !Path::new(RENDER_NODE).exists() || snail_gpu::GpuDevice::create_external().is_err() {
        eprintln!("skipping: no usable GPU");
        return None;
    }
    let dir = TempDir::new("snailxr_loading").unwrap();
    let bin = dir.path.join("runtime/bin/linux64");
    fs::create_dir_all(&bin).unwrap();
    let so = find_or_build_vrclient_so(&dir.path.join("vrclient_target"));
    std::os::unix::fs::symlink(so, bin.join("vrclient.so")).unwrap();
    // A home of its own: neither the installed runtime nor its settings take part.
    let registry = dir.path.join(".config/openvr");
    fs::create_dir_all(&registry).unwrap();
    fs::write(
        registry.join("openvrpaths.vrpath"),
        format!(
            r#"{{"version":1,"runtime":["{0}/runtime"],"config":["{0}"],"log":["{0}"]}}"#,
            dir.path.display()
        ),
    )
    .unwrap();
    let pose_sock = dir.path.join("pose.sock");
    let frame_sock = dir.path.join("frame.sock");

    let stop = Arc::new(AtomicBool::new(false));
    let slot = Arc::new(LatestPoseInputSlot::default());
    let listener = bind_v2_listener(&pose_sock).unwrap();
    listener.set_nonblocking(true).unwrap();
    let pose_server = thread::spawn({
        let (slot, stop) = (slot.clone(), stop.clone());
        move || {
            let epoch = ServerEpoch::generate().unwrap();
            while !stop.load(Ordering::Acquire) {
                let Ok((stream, _)) = listener.accept() else {
                    thread::sleep(Duration::from_millis(2));
                    continue;
                };
                let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(20)));
                let _ = serve_v2_connection_until(stream, epoch, &slot, &stop);
            }
        }
    });
    let poses = thread::spawn({
        let (slot, stop) = (slot.clone(), stop.clone());
        move || publish_poses(&slot, &stop, floor_offset)
    });

    let controller =
        DynamicStreamController::new_preconfirmed(SessionId::new(1), EYE, EYE, 72_000, 20_000_000)
            .unwrap();
    // As with a headset connected: the game and the compositor see through the same lenses.
    controller.set_headset_optics(HeadsetOptics::QUEST_3S_DEFAULT);
    let mailbox = LiveVideoMailbox::default();
    assert!(mailbox.activate_spatial_revision(1));
    let host = FrameIpcHostService::start(
        FrameHostConfig {
            frame_socket: frame_sock.clone(),
            render_node: PathBuf::from(RENDER_NODE),
            initial_eye_width: EYE,
            initial_eye_height: EYE,
            refresh_millihz: 72_000,
            bitrate_bps: 20_000_000,
            codec: CodecId::AVC,
            auto_drs: false,
            auto_drs_min_scale_mille: 700,
            auto_drs_max_scale_mille: 1_000,
            desktop: None,
            min_send_lead_ms: 5,
            resample_quality: ResampleQuality::BilinearCas,
            standalone_preconfirmed: true,
            streamers: None,
        },
        slot.clone(),
        mailbox.clone(),
        controller,
    )
    .expect("start the frame host");

    let video = thread::spawn({
        let (mailbox, stop) = (mailbox.clone(), stop.clone());
        move || {
            let mut units: Vec<(u64, Vec<u8>)> = Vec::new();
            while !stop.load(Ordering::Acquire) {
                // Key frames only: each picture stands on its own when measured.
                mailbox.request_idr();
                if let Some(f) = mailbox.wait_for_publish(Duration::from_millis(50)) {
                    let now = SystemMonotonicClock.now().unwrap().as_nanos();
                    units.push((now, f.bytes.clone()));
                }
            }
            units
        }
    });

    let out = Command::new(LOADING_PROBE_BIN)
        .arg(kind)
        .env("HOME", &dir.path)
        .env("XDG_CONFIG_HOME", dir.path.join(".config"))
        .env("VR_OVERRIDE", dir.path.join("runtime"))
        .env("SNAILXR_POSE_V2_SOCKET", &pose_sock)
        .env("SNAILXR_FRAME_SOCKET", &frame_sock)
        .env("SNAILXR_EYE_WIDTH", EYE.to_string())
        .env("SNAILXR_EYE_HEIGHT", EYE.to_string())
        .output()
        .expect("run loading_probe");
    stop.store(true, Ordering::Release);
    let units = video.join().unwrap();
    poses.join().unwrap();
    pose_server.join().unwrap();
    let report = host.shutdown().unwrap();
    assert!(
        out.status.success(),
        "loading_probe {kind}: {}\n{}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(report.encode_errors, 0);

    let told = String::from_utf8(out.stdout).unwrap();
    let panel_spot = told
        .lines()
        .find_map(|l| {
            let (u, v) = l.strip_prefix("panel ")?.split_once(' ')?;
            Some((u.parse().ok()?, v.parse().ok()?))
        })
        .expect("where the panel belongs");
    let phases = told
        .lines()
        .filter_map(|l| {
            let mut words = l.strip_prefix("phase ")?.split(' ');
            Some((words.next()?.to_owned(), words.next()?.parse().ok()?))
        })
        .collect();
    let name = format!("{kind}{}", if floor_offset == 0.0 { "" } else { "_raised" });
    let load = Load {
        frames: decode(&dir.path, &name, &units),
        kind: name,
        phases,
        panel_spot,
    };
    load.summary();
    Some(load)
}

fn decode(dir: &Path, name: &str, units: &[(u64, Vec<u8>)]) -> Vec<Frame> {
    let path = dir.join("video.h264");
    let mut file = fs::File::create(&path).unwrap();
    for (_, bytes) in units {
        file.write_all(bytes).unwrap();
    }
    if let Some(keep) = std::env::var_os("SNAILXR_LOADING_OUT") {
        let sheet = Path::new(&keep).join(format!("{name}.png"));
        let ok = Command::new("ffmpeg")
            .args(["-v", "error", "-y", "-f", "h264", "-i"])
            .arg(&path)
            .args([
                "-vf",
                "select='not(mod(n,6))',crop=iw/2:ih:0:0,scale=200:200,tile=8x6",
            ])
            .args(["-frames:v", "1"])
            .arg(sheet)
            .status()
            .expect("run ffmpeg");
        assert!(ok.success());
    }
    let (w, h) = VIDEO;
    let out = Command::new("ffmpeg")
        .args(["-v", "error", "-f", "h264", "-i"])
        .arg(&path)
        .args(["-vf", "scale=in_color_matrix=bt709"])
        .args([
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "rgb24",
            "-",
        ])
        .stderr(Stdio::inherit())
        .output()
        .expect("run ffmpeg");
    assert!(out.status.success());
    let frames: Vec<_> = out.stdout.chunks_exact(w * h * 3).collect();
    assert_eq!(
        frames.len(),
        units.len(),
        "every access unit is one picture"
    );
    frames
        .into_iter()
        .zip(units)
        .map(|(rgb, (at_ns, _))| Frame {
            at_ns: *at_ns,
            rgb: rgb.to_vec(),
        })
        .collect()
}

/// Time for the pipeline to show what the game just asked for.
const SETTLE_MS: u64 = 80;

#[test]
fn a_level_with_its_own_sky_fades_to_it_and_back() {
    let Some(load) = run("sky", 0.0) else { return };
    load.expect("scene", SETTLE_MS, CORNER, SCENE);
    load.expect_smooth("fade_out", CORNER, 40);
    load.expect("loading", SETTLE_MS, CORNER, SKY);
    load.expect("loading", SETTLE_MS, MIDDLE, PANEL);
    load.expect_panel_in_place();
    load.expect_smooth("fade_in", CORNER, 40);
    load.expect("back", SETTLE_MS, CORNER, SCENE);
    load.expect("back", SETTLE_MS, MIDDLE, SCENE);
    load.expect_no_gap(150);
}

#[test]
fn the_panel_is_in_front_of_the_player_with_a_raised_floor() {
    let Some(load) = run("sky", -0.476) else {
        return;
    };
    load.expect("loading", SETTLE_MS, CORNER, SKY);
    load.expect("loading", SETTLE_MS, MIDDLE, PANEL);
    load.expect_panel_in_place();
}

#[test]
fn the_panel_is_in_front_of_a_seated_player() {
    let Some(load) = run("seated", 0.0) else {
        return;
    };
    load.expect("loading", SETTLE_MS, CORNER, SKY);
    load.expect("loading", SETTLE_MS, MIDDLE, PANEL);
    load.expect_panel_in_place();
}

#[test]
fn a_load_like_vrchats_keeps_its_sky_with_four_panels() {
    let Some(load) = run("vrchat", 0.0) else {
        return;
    };
    load.expect("loading", SETTLE_MS, CORNER, SKY);
    load.expect("loading", SETTLE_MS, MIDDLE, PANEL);
    load.expect_panel_in_place();
    load.expect("back", SETTLE_MS, CORNER, SCENE);
    load.expect_no_gap(150);
}

#[test]
fn a_level_without_sky_uses_the_colour_it_asked_for() {
    for kind in ["grid", "color"] {
        let Some(load) = run(kind, 0.0) else { return };
        load.expect_smooth("fade_out", CORNER, 40);
        load.expect("loading", SETTLE_MS, CORNER, COLOR);
        load.expect("loading", SETTLE_MS, MIDDLE, PANEL);
        load.expect_panel_in_place();
        load.expect_smooth("fade_in", CORNER, 40);
        load.expect("back", SETTLE_MS, CORNER, SCENE);
        load.expect_no_gap(150);
    }
}

/// A game that just stops: nothing is asked for, so today the headset keeps the last picture.
#[test]
fn a_game_that_freezes_comes_back_to_its_scene() {
    let Some(load) = run("frozen", 0.0) else {
        return;
    };
    load.expect("scene", SETTLE_MS, CORNER, SCENE);
    load.expect("back", SETTLE_MS, CORNER, SCENE);
}

/// A game that stops for a second with a panel over its scene, without having asked for a loading
/// screen.
#[test]
#[ignore = "known: the scene is cut to the backdrop after 200 ms"]
fn a_hitch_with_a_panel_does_not_cut_the_scene() {
    let Some(load) = run("hitch", 0.0) else {
        return;
    };
    load.expect_smooth("loading", CORNER, 40);
    load.expect("back", SETTLE_MS, CORNER, SCENE);
}
