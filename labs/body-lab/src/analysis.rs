//! Runs a sample sequence through the estimator and measures stability.

use std::fmt::Write as _;
use std::time::Instant;

use snail_body::recording::RecordingEntry;
use snail_body::{
    BodyConfig, BodyEstimator, BodyFrame, BodyInput, GaitMode, Posture, TrackerPose, TrackerRole,
    TrackerSet, Transform, Vec3,
};

/// Stability and behaviour metrics of one run.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Metrics {
    pub frames: usize,
    /// Updates that produced no frame (trackers disconnected).
    pub missing: usize,
    /// Frames held during a brief head-tracking loss (`BodyFrame::held`).
    pub held_frames: usize,
    pub steps: u64,
    /// Times at which a step landed.
    pub step_times: Vec<f64>,
    /// Largest movement of a foot between two frames where it was planted.
    pub max_planted_slip_m: f32,
    /// Largest per-frame movement of any tracker, and which.
    pub max_jump_m: f32,
    pub max_jump_role: Option<TrackerRole>,
    pub max_jump_at_s: f64,
    /// Largest per-frame rotation of any tracker, radians.
    pub max_turn_rad: f32,
    pub max_turn_role: Option<TrackerRole>,
    pub max_turn_at_s: f64,
    /// Frames fully standing/crouching with neither foot on the ground.
    pub both_feet_airborne: usize,
    /// Frames where the left foot is right of the right foot (seen from the waist).
    pub feet_crossed: usize,
    pub non_finite: usize,
    /// Posture switches and every posture that was current at some point.
    pub posture_switches: usize,
    pub postures_seen: Vec<Posture>,
    pub ends_planted: bool,
    /// Wall-clock cost per update, microseconds (not deterministic).
    pub mean_update_us: f64,
    pub max_update_us: f64,
}

/// Every frame plus metrics.
pub struct Run {
    pub inputs: Vec<BodyInput>,
    pub frames: Vec<Option<BodyFrame>>,
    pub metrics: Metrics,
    /// Last active floor height from the estimator (for PPM rendering).
    pub floor_y: f32,
}

pub fn run(inputs: Vec<BodyInput>, config: BodyConfig) -> Run {
    run_entries(
        inputs.into_iter().map(RecordingEntry::Sample).collect(),
        config,
    )
}

/// Runs a recording with its events (settings, calibration, floor, feet
/// reset). `config` is in effect until the first settings event.
pub fn run_entries(entries: Vec<RecordingEntry>, config: BodyConfig) -> Run {
    run_entries_mode(entries, config, GaitMode::Original)
}

pub fn run_entries_mode(entries: Vec<RecordingEntry>, config: BodyConfig, mode: GaitMode) -> Run {
    let mut est = Some(BodyEstimator::new(config).expect("valid config"));
    let mut inputs = Vec::with_capacity(entries.len());
    let mut frames = Vec::with_capacity(entries.len());
    let mut total_us = 0.0;
    let mut max_us: f64 = 0.0;
    let mut updates = 0_usize;
    let mut steps = 0;
    let mut step_times = Vec::new();
    for entry in entries {
        let input = match entry {
            RecordingEntry::Event(event) => {
                event.apply(&mut est);
                continue;
            }
            RecordingEntry::Sample(input) => input,
        };
        let frame = est.as_mut().and_then(|est| {
            // A recording may disable tracking and later create a new solver.
            est.set_gait_mode(mode);
            let steps_before = est.steps_taken();
            let started = Instant::now();
            let update = est.update(&input);
            let us = started.elapsed().as_secs_f64() * 1.0e6;
            total_us += us;
            max_us = max_us.max(us);
            updates += 1;
            // A new estimator (off and on again) counts from zero.
            let new_steps = est.steps_taken().saturating_sub(steps_before);
            if new_steps > 0 {
                steps += new_steps;
                step_times.push(input.time_s);
            }
            update.frame
        });
        inputs.push(input);
        frames.push(frame);
    }
    let sole = est.as_ref().map(|e| (e.proportions().sole(), e.floor_y()));
    let mut metrics = measure(&frames, sole);
    metrics.steps = steps;
    metrics.step_times = step_times;
    metrics.mean_update_us = total_us / updates.max(1) as f64;
    metrics.max_update_us = max_us;
    let floor_y = est.as_ref().map_or(0.0, BodyEstimator::floor_y);
    Run {
        inputs,
        frames,
        metrics,
        floor_y,
    }
}

/// A sole this near the floor touches it, metres.
pub const TOUCH_M: f32 = 0.02;

/// How high the lowest of heel and ball of the foot is over the floor. The
/// foot may be turning on it, which is not being planted.
pub fn clearance(ankle: &Transform, sole: &[Vec3; 2], floor_y: f32) -> f32 {
    let [a, b] = sole.map(|s| ankle.transform_point(s).y);
    a.min(b) - floor_y
}

fn measure(frames: &[Option<BodyFrame>], sole: Option<([Vec3; 2], f32)>) -> Metrics {
    let mut m = Metrics {
        frames: frames.len(),
        ..Metrics::default()
    };
    let mut prev: Option<&BodyFrame> = None;
    for f in frames {
        let Some(f) = f else {
            m.missing += 1;
            prev = None;
            continue;
        };
        if f.held {
            m.held_frames += 1;
        }
        if !m.postures_seen.contains(&f.posture.current) {
            m.postures_seen.push(f.posture.current);
        }
        for t in &f.trackers {
            if !t.pose.is_finite()
                || !t.linear_velocity.is_finite()
                || !t.angular_velocity.is_finite()
                || !t.confidence.is_finite()
            {
                m.non_finite += 1;
            }
        }
        let feet = [
            f.tracker(TrackerRole::LeftFoot),
            f.tracker(TrackerRole::RightFoot),
        ];
        let stepping_posture = f.posture.is_settled()
            && matches!(f.posture.current, Posture::Standing | Posture::Crouching);
        if let [Some(l), Some(r)] = feet {
            let up = |t: &TrackerPose| {
                !t.planted && sole.is_none_or(|(s, floor)| clearance(&t.pose, &s, floor) > TOUCH_M)
            };
            if stepping_posture && up(l) && up(r) {
                m.both_feet_airborne += 1;
            }
            if let Some(w) = f.tracker(TrackerRole::Waist) {
                let right = w.pose.rotation.right().horizontal();
                if stepping_posture && (r.pose.position - l.pose.position).dot(right) < 0.0 {
                    m.feet_crossed += 1;
                }
            }
        }
        if let Some(p) = prev {
            if p.posture.current != f.posture.current {
                m.posture_switches += 1;
            }
            // A new revision (recalibration, floor, settings) re-places the
            // body on purpose: not a slip or a jump.
            let trackers = if p.revision == f.revision {
                f.trackers.as_slice()
            } else {
                &[]
            };
            for t in trackers {
                let Some(q) = p.tracker(t.role) else { continue };
                let d = t.pose.position.distance(q.pose.position);
                let a = t.pose.rotation.angle_to(q.pose.rotation);
                if t.planted && q.planted {
                    m.max_planted_slip_m = m.max_planted_slip_m.max(d);
                }
                if d > m.max_jump_m {
                    m.max_jump_m = d;
                    m.max_jump_role = Some(t.role);
                    m.max_jump_at_s = f.time_s;
                }
                if a > m.max_turn_rad {
                    m.max_turn_rad = a;
                    m.max_turn_role = Some(t.role);
                    m.max_turn_at_s = f.time_s;
                }
            }
        }
        prev = Some(f);
    }
    m.ends_planted = frames.last().and_then(|f| f.as_ref()).is_some_and(|f| {
        [TrackerRole::LeftFoot, TrackerRole::RightFoot]
            .iter()
            .all(|r| f.tracker(*r).is_none_or(|t| t.planted))
    });
    m
}

impl Metrics {
    /// Human-readable summary (Spanish, like the rest of the lab output).
    pub fn summary(&self, name: &str) -> String {
        let mut s = String::new();
        let role = |r: Option<TrackerRole>| r.map_or("-", |r| r.name());
        let postures: Vec<_> = self
            .postures_seen
            .iter()
            .map(|p| format!("{p:?}"))
            .collect();
        let _ = writeln!(s, "== {name}");
        let _ = writeln!(
            s,
            "  frames            {} (sin salida: {}, retenidos: {})",
            self.frames, self.missing, self.held_frames
        );
        let times: Vec<_> = self
            .step_times
            .iter()
            .take(12)
            .map(|t| format!("{t:.1}"))
            .collect();
        let more = if self.step_times.len() > 12 {
            " …"
        } else {
            ""
        };
        let _ = writeln!(
            s,
            "  pasos             {} [{}{more}]",
            self.steps,
            times.join(" ")
        );
        let _ = writeln!(
            s,
            "  deslizamiento pie {:.4} m (plantado)",
            self.max_planted_slip_m
        );
        let _ = writeln!(
            s,
            "  salto máx/frame   {:.3} m ({} @{:.2}s), {:.1}° ({} @{:.2}s)",
            self.max_jump_m,
            role(self.max_jump_role),
            self.max_jump_at_s,
            self.max_turn_rad.to_degrees(),
            role(self.max_turn_role),
            self.max_turn_at_s
        );
        let _ = writeln!(s, "  dos pies en aire  {} frames", self.both_feet_airborne);
        let _ = writeln!(s, "  pies cruzados     {} frames", self.feet_crossed);
        let _ = writeln!(s, "  no finitos        {}", self.non_finite);
        let _ = writeln!(
            s,
            "  posturas          {} ({} cambios)",
            postures.join(", "),
            self.posture_switches
        );
        let _ = writeln!(
            s,
            "  termina plantado  {}",
            if self.ends_planted { "sí" } else { "no" }
        );
        let _ = writeln!(
            s,
            "  coste update      media {:.1} µs, máx {:.1} µs",
            self.mean_update_us, self.max_update_us
        );
        s
    }
}

/// CSV with one row per frame: time, input head diagnostics, posture, then
/// x,y,z,planted per tracker across the union of all roles seen in `run`.
pub fn to_csv(run: &Run) -> String {
    to_csv_slice(&run.inputs, &run.frames)
}

/// CSV over an arbitrary slice of `(inputs, frames)` (e.g. a `--from`/`--to` window).
pub fn to_csv_slice(inputs: &[BodyInput], frames: &[Option<BodyFrame>]) -> String {
    let mut s = String::new();
    let roles: Vec<TrackerRole> = TrackerSet::Eight
        .roles()
        .iter()
        .copied()
        .filter(|r| frames.iter().flatten().any(|f| f.tracker(*r).is_some()))
        .collect();
    s.push_str(
        "t,head_x,head_y,head_z,head_yaw_deg,head_pitch_deg,posture,height_ratio,held,revision",
    );
    for r in &roles {
        let n = r.name();
        let _ = write!(
            s,
            ",{n}_x,{n}_y,{n}_z,{n}_planted,{n}_qx,{n}_qy,{n}_qz,{n}_qw"
        );
    }
    s.push('\n');
    for (input, frame) in inputs.iter().zip(frames) {
        let _ = write!(s, "{:.4}", input.time_s);
        match input.head {
            Some(h) => {
                let yaw_deg = h.rotation.robust_yaw().to_degrees();
                let pitch_deg = (-h.rotation.forward().y)
                    .clamp(-1.0, 1.0)
                    .asin()
                    .to_degrees();
                let _ = write!(
                    s,
                    ",{:.4},{:.4},{:.4},{:.2},{:.2}",
                    h.position.x, h.position.y, h.position.z, yaw_deg, pitch_deg
                );
            }
            None => s.push_str(",,,,,"),
        }
        match frame {
            None => {
                s.push_str(",none,,,");
                for _ in &roles {
                    s.push_str(",,,,,,,,");
                }
            }
            Some(f) => {
                let _ = write!(
                    s,
                    ",{:?},{:.4},{},{}",
                    f.posture.current,
                    f.posture.height_ratio,
                    u8::from(f.held),
                    f.revision
                );
                for r in &roles {
                    match f.tracker(*r) {
                        Some(t) => {
                            let p = t.pose.position;
                            let q = t.pose.rotation;
                            let _ = write!(
                                s,
                                ",{:.4},{:.4},{:.4},{},{:.5},{:.5},{:.5},{:.5}",
                                p.x,
                                p.y,
                                p.z,
                                u8::from(t.planted),
                                q.x,
                                q.y,
                                q.z,
                                q.w
                            );
                        }
                        None => s.push_str(",,,,,,,,"),
                    }
                }
            }
        }
        s.push('\n');
    }
    s
}
