//! Passes a `debug=meta_body` recording through [`LegLock`] (lying mode) and
//! says how much the ankles still move with the head still:
//!
//! `cargo run --release -p snail-body --example leg_lock_probe -- meta_body_probe.txt`

use snail_body::{
    anchor::EYES_TO_NECK, LegLock, LegLockMode, MetaBody, MetaBodyInput, MetaSkeleton, Quat,
    SupervisorProfile, TrackerRole, TrackerSet, Transform, Vec3,
};
use snail_core::{MetaBodyJoint as J, MetaBodyJointSample, META_BODY_JOINT_COUNT as N};

/// One published frame: head, left ankle without and with the lock.
struct Frame {
    t: f64,
    head: Transform,
    live: Transform,
    shown: Transform,
    locked: bool,
}

fn main() {
    let path = std::env::args()
        .nth(1)
        .expect("usage: leg_lock_probe <file>");
    let text = std::fs::read_to_string(path).expect("readable recording");
    let mut body = MetaBody::new(TrackerSet::Eight, Some(SupervisorProfile::Balanced));
    let mut lock = LegLock::new(LegLockMode::Lying);
    let mut frames: Vec<Frame> = Vec::new();
    let mut start = None;
    for line in text.lines() {
        let mut fields = line.split_ascii_whitespace();
        let kind = fields.next();
        let v: Vec<f64> = fields.filter_map(|f| f.parse().ok()).collect();
        let pose = |at: usize| {
            let f = |i: usize| v[at + i] as f32;
            ([f(0), f(1), f(2)], [f(3), f(4), f(5), f(6)])
        };
        match kind {
            Some("S") if v.len() == 1 + 7 * N => {
                let rest = std::array::from_fn(|i| pose(1 + 7 * i));
                if let Some(skeleton) = MetaSkeleton::from_rest_pose(&rest) {
                    body.set_skeleton(skeleton);
                }
            }
            Some("J") if v.len() == 7 + 8 * N => {
                let joints: [MetaBodyJointSample; N] = std::array::from_fn(|i| {
                    let (position, orientation) = pose(7 + 8 * i);
                    MetaBodyJointSample {
                        position,
                        orientation,
                        flags: v[14 + 8 * i] as u8,
                    }
                });
                let time_ns = v[0] as u64;
                let t = time_ns.saturating_sub(*start.get_or_insert(time_ns)) as f64 / 1e9;
                let input = MetaBodyInput {
                    time_ns,
                    active: v[1] != 0.0,
                    confidence: v[2] as f32,
                    floor_y: None,
                    joints,
                };
                let Some(mut frame) = body.update(&input).filter(|_| input.active) else {
                    continue;
                };
                // The head joint stands in for the top of the neck.
                let head = &joints[J::Head.index()];
                let rotation = Quat::from_array(head.orientation).normalize();
                let top = Vec3::from_array(head.position);
                let head = Transform::new(top - rotation.rotate(EYES_TO_NECK), rotation);
                let foot = TrackerRole::LeftFoot;
                let Some(live) = frame.tracker(foot).map(|f| f.tracker.pose) else {
                    continue;
                };
                lock.apply(&mut frame.trackers, &head, time_ns);
                let shown = frame.tracker(foot).map_or(live, |f| f.tracker.pose);
                frames.push(Frame {
                    t,
                    head,
                    live,
                    shown,
                    locked: lock.is_locked(),
                });
            }
            _ => {}
        }
    }

    for w in frames.windows(2) {
        let jump =
            |of: fn(&Frame) -> &Transform| of(&w[0]).position.distance(of(&w[1]).position) * 100.0;
        if jump(|f| &f.shown) > 5.0 && w[0].t > 600.0 {
            println!(
                "salto en {:.2} s tras {:.0} ms: {:.1} cm, sin bloqueo {:.1}, cabeza {:.1}, bloqueado {} -> {}",
                w[1].t,
                (w[1].t - w[0].t) * 1e3,
                jump(|f| &f.shown),
                jump(|f| &f.live),
                jump(|f| &f.head),
                w[0].locked,
                w[1].locked
            );
        }
    }
    println!("minuto | % bloqueado | veces que se suelta | salto máx entre frames cm");
    for minute in 0..=(frames.last().map_or(0.0, |f| f.t) / 60.0) as u32 {
        let of: Vec<&Frame> = frames
            .iter()
            .filter(|f| (f.t / 60.0) as u32 == minute)
            .collect();
        let locked = of.iter().filter(|f| f.locked).count();
        let pairs = of.windows(2);
        let freed = pairs
            .clone()
            .filter(|w| w[0].locked && !w[1].locked)
            .count();
        let jump = pairs
            .map(|w| w[0].shown.position.distance(w[1].shown.position))
            .fold(0.0, f32::max);
        println!(
            "{minute:>3} | {:>3} | {freed} | {:.1}",
            100 * locked / of.len().max(1),
            jump * 100.0
        );
    }

    let mut moved: [Vec<f32>; 2] = Default::default();
    let mut turned: [Vec<f32>; 2] = Default::default();
    let mut first = 0;
    while first < frames.len() {
        let end = frames[first..]
            .iter()
            .position(|f| f.t - frames[first].t > 10.0)
            .map(|n| first + n);
        let Some(end) = end else { break };
        let window = &frames[first..end];
        let a = &window[0];
        let still = window.iter().all(|f| {
            f.locked
                && f.head.position.distance(a.head.position) < 0.04
                && f.head.rotation.angle_to(a.head.rotation) < 0.14
        });
        if still {
            let far = |of: fn(&Frame) -> &Transform| {
                window.iter().fold((0.0_f32, 0.0_f32), |m, f| {
                    (
                        m.0.max(of(f).position.distance(of(a).position) * 100.0),
                        m.1.max(of(f).rotation.angle_to(of(a).rotation).to_degrees()),
                    )
                })
            };
            for (i, (cm, deg)) in [far(|f| &f.live), far(|f| &f.shown)]
                .into_iter()
                .enumerate()
            {
                moved[i].push(cm);
                turned[i].push(deg);
            }
        }
        first += (end - first) / 2;
    }
    println!("\ntobillo en 10 s con la cabeza quieta y bloqueado: mediana / máx");
    for (i, name) in ["sin bloqueo", "con bloqueo"].into_iter().enumerate() {
        for values in [&mut moved[i], &mut turned[i]] {
            values.sort_by(f32::total_cmp);
        }
        let of = |v: &[f32]| (v.get(v.len() / 2).copied(), v.last().copied());
        println!(
            "{name}: {} ventanas, cm {:.1?}, grados {:.1?}",
            moved[i].len(),
            of(&moved[i]),
            of(&turned[i])
        );
    }
}
