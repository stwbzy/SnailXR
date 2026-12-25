//! Synthetic walks and sits with known truth, and how the body does them.
//!
//! The walker's head bobs once per step and sways once per two, and the
//! hands swing against the legs, as in people of that height and speed. The
//! switches in [`Walk`] take that information away: it is what happens with
//! both hands holding something, or while shuffling.

use std::f32::consts::PI;
use std::fmt::Write as _;

use snail_body::math::smoothstep;
use snail_body::{
    BodyConfig, BodyEstimator, BodyFrame, BodyInput, BodyProportions, GaitMode, Quat, TrackerRole,
    TrackerSet, Transform, Vec3,
};

use crate::analysis::{clearance, TOUCH_M};

const RATE: f32 = 90.0;
const FEET: [TrackerRole; 2] = [TrackerRole::LeftFoot, TrackerRole::RightFoot];

/// A walker.
#[derive(Clone, Copy, Debug)]
pub struct Walk {
    pub name: &'static str,
    pub height: f32,
    /// Speed it gets to, m/s, and where it goes seen from where it looks
    /// (0 ahead, positive to the right), radians.
    pub speed: f32,
    pub heading: f32,
    /// Share of the usual head motion and arm swing.
    pub bob: f32,
    pub arms: f32,
}

impl Walk {
    pub const fn new(name: &'static str, speed: f32) -> Self {
        Self {
            name,
            height: 1.70,
            speed,
            heading: 0.0,
            bob: 1.0,
            arms: 1.0,
        }
    }

    /// Steps per second of people of this size at that speed.
    pub fn cadence(&self, speed: f32) -> f32 {
        if speed < 0.05 {
            return 0.0;
        }
        speed / (0.39 * speed).sqrt() * (1.70 / self.height).sqrt()
    }

    /// Stands, walks from 1 s to `stop_s` and stands for 2.5 s.
    pub fn inputs(&self, stop_s: f32) -> Vec<BodyInput> {
        let eye = BodyProportions::from_height(self.height).eye_height;
        let k = self.height / 1.70;
        let (mut dist, mut phase) = (0.0_f32, 0.0_f32);
        let along = Vec3::new(self.heading.sin(), 0.0, -self.heading.cos());
        let across = Vec3::new(self.heading.cos(), 0.0, self.heading.sin());
        (0..((stop_s + 2.5) * RATE) as usize)
            .map(|i| {
                let t = i as f32 / RATE;
                let v = self.speed
                    * smoothstep((t - 1.0) / 0.6)
                    * (1.0 - smoothstep((t - stop_s) / 0.5));
                dist += v / RATE;
                phase += self.cadence(v) / RATE;
                let size = (v / 0.7).min(1.3) * k;
                let ph = phase * PI;
                let bob = -0.014 * size * self.bob * (2.0 * ph).cos();
                let sway = 0.022 * size.min(1.0) * self.bob * ph.sin();
                let noise = |f: f32| 0.002 * (t * f).sin();
                let at = along * dist + across * sway;
                let head = at + Vec3::new(noise(91.0), eye + bob + noise(83.0), noise(77.0));
                let hand = |side: f32| {
                    let a = side * 0.35 * size.min(1.0) * self.arms * ph.sin();
                    let from_head = Vec3::new(side * 0.24 * k, 0.0, -0.55 * k * a.sin());
                    let up = Vec3::UP * (0.78 * k + 0.05 * a.abs());
                    Some(Transform::new(
                        at + from_head + up,
                        Quat::from_axis_angle(Vec3::RIGHT, -0.6),
                    ))
                };
                BodyInput {
                    time_s: f64::from(i as u32) / f64::from(RATE),
                    head: Some(Transform::new(
                        head,
                        Quat::from_axis_angle(Vec3::RIGHT, -0.12),
                    )),
                    left_hand: hand(-1.0),
                    right_hand: hand(1.0),
                }
            })
            .collect()
    }
}

/// How the feet and the hips went, from 3 s on.
#[derive(Clone, Debug, Default)]
pub struct GaitReport {
    /// Steps per minute, and the ones people take.
    pub cadence: f32,
    pub cadence_real: f32,
    /// Swings by the same foot twice in a row.
    pub repeated: usize,
    /// Medians of all swings: time in the air (s), highest ankle over its
    /// rest (m) and when (`0..=1`), pitch as it leaves the floor, furthest
    /// toes down and as it touches it (degrees, toes up positive).
    pub swing_s: f32,
    pub rise: f32,
    pub rise_at: f32,
    pub pitch: [f32; 3],
    /// Shares of the time with both feet and with none on the floor.
    pub double_support: f32,
    pub airborne: f32,
    /// Up and down of the hips, metres.
    pub bob: f32,
    /// Furthest hip to ankle, over the leg length.
    pub reach: f32,
    /// Largest slip along the floor of a foot that rests on it, metres.
    pub slip: f32,
    /// Largest move of any tracker in a frame, metres.
    pub jump: f32,
    /// Steps begun 1 s or more after standing still, at the end.
    pub late_steps: usize,
}

fn median(mut v: Vec<f32>) -> f32 {
    v.sort_by(f32::total_cmp);
    v.get(v.len() / 2).copied().unwrap_or(f32::NAN)
}

fn pitch(pose: &Transform) -> f32 {
    pose.rotation
        .forward()
        .y
        .clamp(-1.0, 1.0)
        .asin()
        .to_degrees()
}

/// Runs `inputs` for somebody of that height.
pub fn frames(inputs: &[BodyInput], height: f32, mode: GaitMode) -> Vec<BodyFrame> {
    let mut est = BodyEstimator::new(BodyConfig {
        trackers: TrackerSet::Eight,
        user_height_m: Some(height),
        ..BodyConfig::default()
    })
    .expect("valid config");
    est.set_gait_mode(mode);
    inputs.iter().filter_map(|i| est.update(i).frame).collect()
}

fn pose(f: &BodyFrame, role: TrackerRole) -> Transform {
    f.tracker(role).expect("eight trackers").pose
}

/// Walks until `stop_s`.
pub fn walk(w: &Walk, stop_s: f32, mode: GaitMode) -> GaitReport {
    let all = frames(&w.inputs(stop_s), w.height, mode);
    let p = BodyProportions::from_height(w.height);
    let sole = p.sole();
    let steady: Vec<_> = all
        .iter()
        .filter(|f| f.time_s > 3.0 && f.time_s < f64::from(stop_s))
        .collect();
    let touching = |f: &BodyFrame, role| {
        let t = f.tracker(role).expect("eight trackers");
        t.planted || clearance(&t.pose, &sole, 0.0) < TOUCH_M
    };

    let mut r = GaitReport {
        cadence_real: w.cadence(w.speed) * 60.0,
        ..GaitReport::default()
    };
    // (from, to, foot) of every swing.
    let mut swings = Vec::new();
    for (side, role) in FEET.into_iter().enumerate() {
        let mut up = None;
        for (i, f) in steady.iter().enumerate() {
            match (touching(f, role), up) {
                (false, None) if i > 0 => up = Some(i),
                (true, Some(from)) => {
                    swings.push((from, i, side));
                    up = None;
                }
                _ => {}
            }
        }
    }
    swings.retain(|(a, b, _)| b - a > 6);
    swings.sort_unstable();
    r.repeated = swings.windows(2).filter(|w| w[0].2 == w[1].2).count();
    if let (Some(first), Some(last)) = (swings.first(), swings.last()) {
        let time = (last.1 - first.1) as f32 / RATE;
        r.cadence = (swings.len() - 1) as f32 / time.max(0.01) * 60.0;
    }
    let (mut air, mut rise, mut at) = (Vec::new(), Vec::new(), Vec::new());
    let mut turn = [Vec::new(), Vec::new(), Vec::new()];
    for &(a, b, side) in &swings {
        let pose = |i: usize| pose(steady[i], FEET[side]);
        let top = (a..=b)
            .max_by(|&i, &j| pose(i).position.y.total_cmp(&pose(j).position.y))
            .unwrap_or(a);
        air.push((b - a) as f32 / RATE);
        rise.push(pose(top).position.y - p.ankle_height);
        at.push((top - a) as f32 / (b - a) as f32);
        turn[0].push(pitch(&pose(a)));
        turn[1].push((a..=b).map(|i| pitch(&pose(i))).fold(90.0, f32::min));
        turn[2].push(pitch(&pose(b)));
    }
    r.swing_s = median(air);
    r.rise = median(rise);
    r.rise_at = median(at);
    r.pitch = turn.map(median);

    let n = steady.len().max(1) as f32;
    let down = |f: &BodyFrame| FEET.map(|role| touching(f, role));
    let share = |both: [bool; 2]| steady.iter().filter(|f| down(f) == both).count() as f32 / n;
    r.double_support = share([true; 2]);
    r.airborne = share([false; 2]);
    let hips = steady.iter().map(|f| pose(f, TrackerRole::Waist).position);
    let (lo, hi) = hips
        .clone()
        .fold((9.0_f32, 0.0_f32), |(lo, hi), h| (lo.min(h.y), hi.max(h.y)));
    r.bob = hi - lo;
    for f in &steady {
        for (i, role) in FEET.into_iter().enumerate() {
            let side = if i == 0 { -1.0 } else { 1.0 };
            let hip = pose(f, TrackerRole::Waist).transform_point(Vec3::new(
                side * p.hip_half_width,
                0.0,
                0.0,
            ));
            let reach = hip.distance(pose(f, role).position) / p.leg_length();
            r.reach = r.reach.max(reach);
        }
    }
    for w in all.windows(2) {
        for t in &w[1].trackers {
            let Some(q) = w[0].tracker(t.role) else {
                continue;
            };
            r.jump = r.jump.max(t.pose.position.distance(q.pose.position));
            if t.planted && q.planted {
                r.slip = r.slip.max(t.pose.position.distance(q.pose.position));
            }
        }
    }
    let late = f64::from(stop_s) + 1.5;
    r.late_steps = all
        .windows(2)
        .filter(|w| w[1].time_s > late)
        .map(|w| {
            FEET.iter()
                .filter(|&&role| touching(&w[0], role) && !touching(&w[1], role))
                .count()
        })
        .sum();
    r
}

/// The walks of the table and the tests.
pub fn walks() -> Vec<Walk> {
    let base = Walk::new("", 0.0);
    let mut all: Vec<_> = [0.3, 0.5, 0.7, 1.0, 1.3]
        .into_iter()
        .map(|v| Walk::new("recto", v))
        .collect();
    all.extend([
        Walk {
            name: "manos quietas",
            speed: 0.8,
            arms: 0.0,
            ..base
        },
        Walk {
            name: "sin rebote",
            speed: 0.8,
            bob: 0.0,
            ..base
        },
        Walk {
            name: "ni manos ni rebote",
            speed: 0.6,
            bob: 0.0,
            arms: 0.0,
            ..base
        },
        Walk {
            name: "1,50 m",
            height: 1.50,
            speed: 0.8,
            ..base
        },
        Walk {
            name: "1,90 m",
            height: 1.90,
            speed: 0.8,
            ..base
        },
        Walk {
            name: "de lado",
            speed: 0.5,
            heading: PI / 2.0,
            ..base
        },
        Walk {
            name: "en diagonal",
            speed: 0.7,
            heading: PI / 4.0,
            ..base
        },
        Walk {
            name: "hacia atrás",
            speed: 0.5,
            heading: PI,
            ..base
        },
    ]);
    all
}

/// One line per walk (Spanish, like the rest of the lab output).
pub fn table(mode: GaitMode) -> String {
    let mut s = format!(
        "== marcha {}\n{:<20} m/s  pasos/min (gente) vuelo  alto cuándo giro despegue/máx/apoyo  2 pies/ninguno rebote alcance salto repite tarde\n",
        mode.as_str(),
        ""
    );
    for w in walks() {
        let r = walk(&w, 10.0, mode);
        let _ = writeln!(
            s,
            "{:<20} {:.1}  {:>4.0} ({:>3.0})  {:.2} s  {:>4.1} cm {:>3.0} %  {:>4.0} {:>4.0} {:>4.0}°  {:>3.0} % {:>2.0} %  {:.1} cm  {:.2}  {:.3}  {}  {}",
            w.name, w.speed, r.cadence, r.cadence_real, r.swing_s, r.rise * 100.0,
            r.rise_at * 100.0, r.pitch[0], r.pitch[1], r.pitch[2], r.double_support * 100.0,
            r.airborne * 100.0, r.bob * 100.0, r.reach, r.jump, r.repeated, r.late_steps
        );
    }
    s
}

/// How sitting on a chair, leaning over a table, looking aside and getting up
/// went.
#[derive(Clone, Copy, Debug, Default)]
pub struct SitReport {
    /// Fastest hips on the way down and up, m/s.
    pub down_mps: f32,
    pub up_mps: f32,
    /// Furthest forward lean of the trunk on the way down, degrees.
    pub lean: f32,
    /// Furthest the hips went on the seat, metres.
    pub hips_on_seat: f32,
    /// Largest move of a foot from standing to seated, metres.
    pub feet: f32,
    /// Steps while getting up.
    pub steps_up: usize,
}

/// Stands 2 s, sits down in `down_s`, leans over a table and looks to both
/// sides, and gets up.
pub fn sit(down_s: f32, mode: GaitMode) -> SitReport {
    let up_s = down_s * 1.15;
    let (seated, table, up) = (2.0 + down_s, 4.0 + down_s, 11.0 + down_s);
    let all = frames(&sit_inputs(down_s), 1.70, mode);
    let at = |t: f32| ((t * RATE) as usize).min(all.len() - 1);
    let hips = |i: usize| pose(&all[i], TrackerRole::Waist).position;
    let fastest = |from: f32, to: f32| {
        (at(from)..at(to))
            .map(|i| hips(i + 3).distance(hips(i - 3)) * RATE / 6.0)
            .fold(0.0, f32::max)
    };
    let mut r = SitReport {
        down_mps: fastest(2.0, seated + 1.0),
        up_mps: fastest(up, up + up_s + 1.0),
        ..SitReport::default()
    };
    for f in &all[at(2.0)..at(seated + 0.5)] {
        let d = pose(f, TrackerRole::Chest).position - pose(f, TrackerRole::Waist).position;
        r.lean = r.lean.max((-d.z).atan2(d.y).to_degrees());
    }
    let on_seat = hips(at(table));
    for i in at(table)..at(up) {
        r.hips_on_seat = r.hips_on_seat.max(hips(i).distance(on_seat));
    }
    for role in FEET {
        let foot = |t: f32| pose(&all[at(t)], role).position;
        r.feet = r.feet.max(foot(1.9).distance(foot(table)));
        r.steps_up += all[at(up)..]
            .windows(2)
            .filter(|w| {
                let planted = |f: &BodyFrame| f.tracker(role).is_some_and(|t| t.planted);
                planted(&w[0]) && !planted(&w[1])
            })
            .count();
    }
    r
}

/// Stands, sits down behind, leans on the table, looks aside and gets up.
fn sit_inputs(down_s: f32) -> Vec<BodyInput> {
    let eye = BodyProportions::from_height(1.70).eye_height;
    let up_s = down_s * 1.15;
    let (table, up) = (4.0 + down_s, 11.0 + down_s);
    let bump = |t: f32, from: f32| {
        smoothstep((t - from) / 0.8) * (1.0 - smoothstep((t - from - 1.4) / 0.8))
    };
    (0..((up + up_s + 2.5) * RATE) as usize)
        .map(|i| {
            let t = i as f32 / RATE;
            let u =
                ((t - 2.0) / down_s).clamp(0.0, 1.0) * (1.0 - ((t - up) / up_s).clamp(0.0, 1.0));
            // The trunk leans over the feet half way.
            let bend = (PI * u).sin();
            let desk = bump(t, table);
            let look = bump(t, table + 2.4) - bump(t, table + 4.6);
            let drop = 0.28 * smoothstep(u) + 0.05 * bend + 0.05 * desk;
            let back = 0.38 * smoothstep((u - 0.15) / 0.85) - 0.20 * bend - 0.24 * desk;
            let noise = |f: f32| 0.002 * (t * f).sin();
            let head = Vec3::new(
                noise(91.0),
                eye * (1.0 - drop) + noise(83.0),
                back + noise(77.0),
            );
            let hand = |side: f32| {
                let at = Vec3::new(side * 0.22, 0.75, back - 0.05 - 0.3 * u);
                Some(Transform::new(at, Quat::from_axis_angle(Vec3::RIGHT, -0.6)))
            };
            BodyInput {
                time_s: f64::from(i as u32) / f64::from(RATE),
                head: Some(Transform::new(
                    head,
                    Quat::from_yaw(1.0 * look)
                        * Quat::from_axis_angle(Vec3::RIGHT, -0.1 - 0.4 * bend - 0.4 * desk),
                )),
                left_hand: hand(-1.0),
                right_hand: hand(1.0),
            }
        })
        .collect()
}

/// One line per pace of sitting down.
pub fn sit_table(mode: GaitMode) -> String {
    let mut s = format!("== sentarse y levantarse {}\n", mode.as_str());
    for down in [0.8, 1.3, 2.2] {
        let r = sit(down, mode);
        let _ = writeln!(
            s,
            "en {down:.1} s: cadera {:.2} m/s al bajar, {:.2} al subir; tronco {:.0}°; sentado la cadera se mueve {:.1} cm; pies {:.1} cm; pasos al levantarse {}",
            r.down_mps, r.up_mps, r.lean, r.hips_on_seat * 100.0, r.feet * 100.0, r.steps_up
        );
    }
    s
}

/// How a bit of everything went.
#[derive(Clone, Debug, Default)]
pub struct DayReport {
    /// As in [`GaitReport`].
    pub jump: f32,
    pub slip: f32,
    pub reach: f32,
    /// Share of the time standing with the feet nearly crossed.
    pub crossed: f32,
}

/// Walks, stops, turns round, sits down, gets up and walks again.
pub fn day(mode: GaitMode) -> DayReport {
    let mut inputs: Vec<BodyInput> = Vec::new();
    let mut append = |part: Vec<BodyInput>, turn: f32| {
        let last = inputs.last().and_then(|i| i.head);
        let first = part[0].head.expect("a head");
        let yaw = last.map_or(0.0, |h| h.rotation.robust_yaw());
        let start = last.map_or(Vec3::ZERO, |h| h.position.horizontal());
        let time = inputs.len();
        for (i, input) in part.iter().enumerate() {
            let t = i as f32 / RATE;
            let q = Quat::from_yaw(yaw + turn * smoothstep((t - 0.3) / 1.5));
            let place = |x: Transform| {
                let from = x.position - first.position.horizontal();
                Transform::new(start + q.rotate(from), q * x.rotation)
            };
            inputs.push(BodyInput {
                time_s: (time + i) as f64 / f64::from(RATE),
                head: input.head.map(place),
                left_hand: input.left_hand.map(place),
                right_hand: input.right_hand.map(place),
            });
        }
    };
    let walk = Walk::new("", 0.8);
    append(walk.inputs(5.0), 0.0);
    append(Walk { speed: 0.0, ..walk }.inputs(1.0), PI);
    append(sit_inputs(1.3), 0.0);
    append(walk.inputs(5.0), 0.0);

    let all = frames(&inputs, walk.height, mode);
    let leg = BodyProportions::from_height(walk.height).leg_length();
    let mut r = DayReport::default();
    let mut standing = 0_usize;
    let mut crossed = 0_usize;
    for (i, f) in all.iter().enumerate().skip(RATE as usize) {
        let hips = pose(f, TrackerRole::Waist);
        let feet = FEET.map(|role| pose(f, role));
        for (role, foot) in FEET.iter().zip(feet) {
            let (now, was) = (f.tracker(*role), all[i - 1].tracker(*role));
            let moved = foot.position.distance(pose(&all[i - 1], *role).position);
            r.jump = r.jump.max(moved);
            if now.is_some_and(|t| t.planted) && was.is_some_and(|t| t.planted) {
                r.slip = r.slip.max(moved);
            }
            r.reach = r.reach.max(foot.position.distance(hips.position) / leg);
        }
        r.jump = r.jump.max(
            hips.position
                .distance(pose(&all[i - 1], TrackerRole::Waist).position),
        );
        let head = inputs[i].head.expect("a head").position.y;
        if head > 0.93 * inputs[0].head.expect("a head").position.y {
            standing += 1;
            let right = Quat::from_yaw(hips.rotation.robust_yaw()).rotate(Vec3::RIGHT);
            let gap = (feet[1].position - feet[0].position).dot(right);
            crossed += usize::from(gap < 0.02);
        }
    }
    r.crossed = crossed as f32 / standing.max(1) as f32;
    r
}
