//! What the game gets behind the system menu, for a `body_tap` recording with
//! the menu opened from each `from` to its `to` (seconds, same clock as the
//! second column). The skeleton comes from a `debug=meta_body` recording:
//!
//! `cargo run --release -p snail-body --example menu_probe -- TAP SKELETON [-v] from to ...`
//!
//! `-d` prints the bodies themselves instead, in the format of `body_tap`.

use snail_body::{
    anchor::neck, BodyGuess, HeadAnchor, MetaSkeleton, Quat, SupervisedTracker, SupervisorReason,
    SupervisorState, TrackerPose, TrackerRole as T, Transform, Vec3,
};

type Frame = (f64, Transform, Vec<SupervisedTracker>);

fn pose(v: &[f64]) -> Transform {
    let f: Vec<f32> = v.iter().map(|x| *x as f32).collect();
    let rotation = Quat::new(f[3], f[4], f[5], f[6]).normalize();
    Transform::new(Vec3::new(f[0], f[1], f[2]), rotation)
}

fn tracker(role: T, pose: Transform) -> SupervisedTracker {
    SupervisedTracker {
        tracker: TrackerPose {
            role,
            pose,
            linear_velocity: Vec3::ZERO,
            angular_velocity: Vec3::ZERO,
            confidence: 1.0,
            planted: false,
        },
        state: SupervisorState::Tracking,
        reason: SupervisorReason::Accepted,
        held: false,
        stale: false,
    }
}

fn read(line: &str) -> Option<Frame> {
    let v: Option<Vec<f64>> = line.split(' ').map(|f| f.parse().ok()).collect();
    let v = v.filter(|v| v.len() >= 18 && v.len() % 9 == 0)?;
    let body = v[9..].chunks(9).filter_map(|t| {
        let role = T::ALL.into_iter().find(|r| f64::from(r.id()) == t[0])?;
        Some(tracker(role, pose(&t[2..])))
    });
    Some((v[1], pose(&v[2..]), body.collect()))
}

fn skeleton(path: &str) -> Option<MetaSkeleton> {
    let text = std::fs::read_to_string(path).ok()?;
    let line = text.lines().rfind(|l| l.starts_with("S "))?;
    let v: Vec<f64> = line
        .split(' ')
        .skip(2)
        .filter_map(|f| f.parse().ok())
        .collect();
    let joints: Vec<_> = v
        .as_chunks::<7>()
        .0
        .iter()
        .map(|c| (pose(c).position.to_array(), pose(c).rotation.to_array()))
        .collect();
    MetaSkeleton::from_rest_pose(&joints.try_into().ok()?)
}

fn dump(t: f64, head: &Transform, body: &[SupervisedTracker]) {
    let pose = |p: &Transform| {
        let v = p.position.to_array().into_iter();
        let v = v.chain(p.rotation.to_array());
        v.map(|v| format!(" {v:.4}")).collect::<String>()
    };
    let body = body.iter().map(|t| &t.tracker);
    let body: String = body
        .map(|t| format!(" {} 4{}", t.role.id(), pose(&t.pose)))
        .collect();
    println!("{t:.3} {t:.4}{}{body}", pose(head));
}

fn at(body: &[SupervisedTracker], role: T) -> Vec3 {
    let found = body.iter().find(|t| t.tracker.role == role);
    found.expect("eight trackers").tracker.pose.position
}

/// How long each part takes to stop after the head does, going down in 0.6 s.
fn settle(skeleton: &MetaSkeleton, head: &Transform, rest: &[SupervisedTracker]) {
    let yaw = Quat::from_yaw(head.rotation.robust_yaw());
    let level = Transform::new(head.position, yaw);
    let moves = [
        ("crouch", 0.95, 0.0, 0.0),
        ("deep", 0.72, 0.0, 0.0),
        ("floor", 0.55, 0.1, 0.0),
        ("lie down", 0.15, 0.6, 80.0),
    ];
    for (name, eyes, back, pitch) in moves {
        let path = |t: f32| {
            let t = (t / 0.6).clamp(0.0, 1.0);
            let t = t * t * (3.0 - 2.0 * t);
            let tilt = Quat::from_axis_angle(Vec3::RIGHT, pitch * t / 57.3);
            let mut head = level * Transform::new(Vec3::new(0.0, 0.0, back * t), tilt);
            head.position.y += (eyes - head.position.y) * t;
            head
        };
        let mut anchor = HeadAnchor::new(path(0.0));
        let mut guess = BodyGuess::new(skeleton, &path(0.0)).expect("a body");
        let shown: Vec<_> = (0..360_u32)
            .map(|i| {
                let head = path(i as f32 / 72.0 - 1.0);
                anchor.follow(head);
                guess.follow(&head, u64::from(i + 1) * 13_888_889);
                let mut now = rest.to_vec();
                anchor.place(&mut now, &mut [], Some(&guess));
                now
            })
            .collect();
        print!("{name}:");
        for role in [T::Waist, T::Chest, T::LeftKnee, T::LeftFoot] {
            let end = at(&shown[359], role);
            let late = shown.iter().rposition(|b| at(b, role).distance(end) > 0.05);
            let late = late.map_or(0.0, |i| (i as f32 / 72.0 - 1.6).max(0.0));
            print!(" {role:?} {late:.2} s");
        }
        let mut fastest = (0.0, T::Waist, 0);
        for (i, w) in shown.windows(2).enumerate() {
            for (a, b) in w[0].iter().zip(&w[1]) {
                let step = a.tracker.pose.position.distance(b.tracker.pose.position) * 72.0;
                if step > fastest.0 {
                    fastest = (step, a.tracker.role, i);
                }
            }
        }
        let (step, role, i) = fastest;
        println!(
            " | fastest {step:.1} m/s ({role:?} at {:.2} s)",
            i as f32 / 72.0 - 1.0
        );
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let text = std::fs::read_to_string(&args[0]).expect("readable recording");
    let frames: Vec<Frame> = text.lines().filter_map(read).collect();
    let skeleton = skeleton(&args[1]).expect("a skeleton");
    let verbose = args.iter().any(|a| a == "-v");
    let dumping = args.iter().any(|a| a == "-d");
    if args.iter().any(|a| a == "-s") {
        let standing = frames.iter().find(|f| neck(&f.1).y > 1.45);
        let (_, head, rest) = standing.expect("a standing user");
        settle(&skeleton, head, rest);
        return;
    }
    let times: Vec<f64> = args[2..].iter().filter_map(|a| a.parse().ok()).collect();
    for span in times.as_chunks::<2>().0 {
        let from = frames.partition_point(|f| f.0 < span[0]);
        let to = frames.partition_point(|f| f.0 < span[1]);
        let (_, head, rest) = &frames[from];
        let mut anchor = HeadAnchor::new(*head);
        let mut guess = BodyGuess::new(&skeleton, head);
        let (mut trunk, mut neck_len) = ((f32::MAX, 0.0_f32), (f32::MAX, 0.0_f32));
        let (mut feet, mut waist) = ((f32::MAX, 0.0_f32), (f32::MAX, 0.0_f32));
        let mut under = 0.0_f32;
        let mut step = (0.0_f32, T::Waist, 0.0);
        let mut live_off = [(T::Waist, 0.0_f32), (T::Chest, 0.0), (T::LeftKnee, 0.0)];
        let mut last = rest.clone();
        let mut lasthead = neck(head);
        let mut next = 0.0;
        let widen = |r: &mut (f32, f32), v: f32| *r = (r.0.min(v), r.1.max(v));
        for (t, head, live) in &frames[from..to] {
            anchor.follow(*head);
            if let Some(guess) = &mut guess {
                guess.follow(head, (t * 1e9) as u64);
            }
            let mut now = rest.clone();
            anchor.place(&mut now, &mut [], guess.as_ref());
            if dumping {
                dump(*t, head, &now);
            }
            let (w, c, n) = (at(&now, T::Waist), at(&now, T::Chest), neck(head));
            widen(&mut trunk, w.distance(c) * 100.0);
            widen(&mut neck_len, w.distance(n) * 100.0);
            widen(&mut waist, w.y * 100.0);
            for foot in [T::LeftFoot, T::RightFoot] {
                widen(&mut feet, at(&now, foot).y * 100.0);
            }
            for (role, off) in &mut live_off {
                *off += at(&now, *role).distance(at(live, *role)) * 100.0 / (to - from) as f32;
            }
            under = under.max((w.y - c.y) * 100.0);
            for (a, b) in last.iter().zip(&now) {
                let moved = a.tracker.pose.position.distance(b.tracker.pose.position);
                let own = (moved - lasthead.distance(n)) * 100.0;
                if own > step.0 {
                    step = (own, a.tracker.role, t - span[0]);
                }
            }
            if verbose && *t >= next {
                next = t + 0.4;
                let c = |role| {
                    let p = at(&now, role);
                    let d = (p - n) * 100.0;
                    format!("{:4.0}{:4.0}{:4.0}", d.x, p.y * 100.0, d.z)
                };
                println!(
                    "  {:5.1} neck {:3.0} waist {} chest {} feet {} {} knee {} elbow {}",
                    t - span[0],
                    n.y * 100.0,
                    c(T::Waist),
                    c(T::Chest),
                    c(T::LeftFoot),
                    c(T::RightFoot),
                    c(T::LeftKnee),
                    c(T::LeftElbow)
                );
            }
            last = now;
            lasthead = n;
        }
        if dumping {
            continue;
        }
        // Only means something where the menu was not really open.
        println!("off the recorded body, mean cm: {live_off:.0?}");
        let live = &frames[(to + 60).min(frames.len() - 1)];
        let off = |role| {
            let a = at(&last, role) - lasthead;
            (a - (at(&live.2, role) - neck(&live.1))).length() * 100.0
        };
        println!(
            "{:.1}s: waist-chest {:.0}..{:.0} cm, waist-neck {:.0}..{:.0}, chest under waist {under:.0}, waist {:.0}..{:.0}, feet {:.0}..{:.0}, worst step over the head's {:.1} cm ({:?} at {:.1}) | from live 0.8 s later: waist {:.0} foot {:.0}",
            span[1] - span[0], trunk.0, trunk.1, neck_len.0, neck_len.1, waist.0, waist.1, feet.0, feet.1, step.0, step.1, step.2, off(T::Waist), off(T::LeftFoot)
        );
    }
}
