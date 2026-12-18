//! Passes a `body_tap` recording (trackers as the game got them) through the
//! calm hold and the lock, and says how far each part goes with the head
//! still. With a `body record` file it only checks that walking lets go:
//!
//! `cargo run --release -p snail-body --example calm_probe -- FILE`

use snail_body::{
    anchor::neck, LegLock, LegLockMode, Quat, SupervisedTracker, SupervisorReason, SupervisorState,
    TrackerPose, TrackerRole as T, Transform, Vec3,
};

type Frame = (f64, Transform, Vec<SupervisedTracker>);

fn pose(v: &[f64]) -> Transform {
    let f: Vec<f32> = v.iter().map(|x| *x as f32).collect();
    Transform::new(
        Vec3::new(f[0], f[1], f[2]),
        Quat::new(f[3], f[4], f[5], f[6]).normalize(),
    )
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
    let numbers = |s: &str, sep: char| -> Option<Vec<f64>> {
        s.split(sep).map(|f| f.trim().parse().ok()).collect()
    };
    if let Some((time, rest)) = line.split_once(';') {
        let head = pose(&numbers(rest.split(';').next()?, ',')?);
        // Only the head: a stiff body under it.
        let at = |down: f32| Transform::new(neck(&head) - Vec3::UP * down, Quat::IDENTITY);
        let body = vec![tracker(T::Waist, at(0.5)), tracker(T::LeftFoot, at(1.4))];
        return Some((time.parse().ok()?, head, body));
    }
    let v = numbers(line, ' ')?;
    if v.len() < 18 || (v.len() - 9) % 9 != 0 {
        return None;
    }
    let body = v[9..]
        .chunks(9)
        .filter_map(|t| {
            let role = T::ALL.into_iter().find(|r| f64::from(r.id()) == t[0])?;
            Some(tracker(role, pose(&t[2..])))
        })
        .collect();
    Some((v[1], pose(&v[2..]), body))
}

fn main() {
    let path = std::env::args().nth(1).expect("usage: calm_probe <file>");
    let text = std::fs::read_to_string(path).expect("readable recording");
    let frames: Vec<Frame> = text.lines().filter_map(read).collect();
    println!("{} frames", frames.len());
    let modes = [
        ("as recorded", None),
        ("calm", Some(LegLockMode::Off)),
        ("always", Some(LegLockMode::Always)),
    ];
    for (name, mode) in modes {
        let mut lock = mode.map(|mode| {
            let mut lock = LegLock::new(mode);
            lock.set_calm(true);
            lock
        });
        let mut held = [0_usize; 2];
        let mut freed = 0;
        let mut was = false;
        // Neck and time when the hold began, and how far each one let it go.
        let mut began = (0.0, Vec3::ZERO);
        let mut went: Vec<String> = Vec::new();
        let shown: Vec<Vec<SupervisedTracker>> = frames
            .iter()
            .enumerate()
            .map(|(i, (t, head, body))| {
                let mut body = body.clone();
                if let Some(lock) = &mut lock {
                    lock.apply(&mut body, head, (t * 1e9) as u64);
                    let holding = lock.is_holding();
                    freed += usize::from(was && !holding);
                    if holding && !was {
                        began = (*t, neck(head));
                    } else if was && !holding {
                        went.push(format!(
                            "{:.1}s after {:.1}s at {:.0} cm, {:.0} cm/s",
                            t - frames[0].0,
                            t - began.0,
                            neck(head).distance(began.1) * 100.0,
                            speed(&frames, i) * 100.0
                        ));
                    }
                    was = holding;
                    held[0] += usize::from(holding);
                    held[1] += usize::from(holding && speed(&frames, i) > 0.2);
                }
                body
            })
            .collect();
        // CALM_DUMP=prefix: head, then waist, chest and left knee, per frame.
        if let Ok(prefix) = std::env::var("CALM_DUMP") {
            let rows = frames.iter().zip(&shown).map(|((t, head, _), body)| {
                let at = |role| {
                    let found = body.iter().find(|t| t.tracker.role == role);
                    let p = found.map_or(Vec3::ZERO, |t| t.tracker.pose.position);
                    format!("{} {} {}", p.x, p.y, p.z)
                };
                let n = neck(head);
                let (waist, chest, knee) = (at(T::Waist), at(T::Chest), at(T::LeftKnee));
                format!("{t} {} {} {} {waist} {chest} {knee}\n", n.x, n.y, n.z)
            });
            let path = format!("{prefix}-{}.txt", name.replace(' ', "-"));
            std::fs::write(path, rows.collect::<String>()).expect("writable dump");
        }
        let quick = (0..frames.len())
            .filter(|i| speed(&frames, *i) > 0.2)
            .count();
        print!(
            "{name}: held {} %, {} % of the {quick} frames with the head over 20 cm/s, let go {freed} times | cm with the head still:",
            100 * held[0] / frames.len(),
            100 * held[1] / quick.max(1)
        );
        for role in [T::Waist, T::Chest, T::LeftKnee, T::LeftFoot, T::RightFoot] {
            let at = |i: usize| {
                let t = shown[i].iter().find(|t| t.tracker.role == role)?;
                Some(t.tracker.pose.position)
            };
            // Every 0.1 s, so the noise does not add up.
            let mut path = 0.0;
            for i in (7..frames.len()).step_by(7) {
                if let (Some(a), Some(b)) = (at(i - 7), at(i)) {
                    if speed(&frames, i) < 0.03 {
                        path += a.distance(b) * 100.0;
                    }
                }
            }
            print!(" {role:?} {path:.0}");
        }
        let jump = shown
            .windows(2)
            .flat_map(|w| w[0].iter().zip(&w[1]))
            .filter(|(a, _)| a.tracker.role == T::LeftFoot)
            .map(|(a, b)| a.tracker.pose.position.distance(b.tracker.pose.position) * 100.0)
            .fold(0.0, f32::max);
        let mut torso: Vec<f32> = shown
            .iter()
            .filter_map(|body| {
                let at = |role| body.iter().find(|t| t.tracker.role == role);
                let (waist, chest) = (at(T::Waist)?, at(T::Chest)?);
                let waist = waist.tracker.pose.position;
                Some(waist.distance(chest.tracker.pose.position) * 100.0)
            })
            .collect();
        torso.sort_by(f32::total_cmp);
        println!(
            " | biggest foot step between frames {jump:.1} | waist to chest {:.1?}..{:.1?}",
            torso.first(),
            torso.last()
        );
        if mode == Some(LegLockMode::Always) {
            println!("  let go: {}", went.join("; "));
        }
    }
}

/// Speed of the neck around frame `i`, m/s.
fn speed(frames: &[Frame], i: usize) -> f32 {
    let (a, b) = (
        &frames[i.saturating_sub(9)],
        &frames[(i + 9).min(frames.len() - 1)],
    );
    neck(&a.1).distance(neck(&b.1)) / ((b.0 - a.0) as f32).max(1e-3)
}
