//! Reads a recording of `debug=meta_body` (MF-0, see `meta_body_probe.rs` in
//! `apps/snail-quest`) and passes it through [`MetaBody`]:
//!
//! `cargo run -p snail-body --example meta_probe -- meta_body_probe.txt [from_s] [to_s]`

use snail_body::{
    MetaBody, MetaBodyInput, MetaSkeleton, Quat, SupervisorProfile, SupervisorReason, TrackerRole,
    TrackerSet, Vec3,
};
use snail_core::{MetaBodyJoint as J, MetaBodyJointSample, META_BODY_JOINT_COUNT as N};

type Rest = [([f32; 3], [f32; 4]); N];

struct Sample {
    time_ns: u64,
    active: bool,
    confidence: f32,
    fidelity: u8,
    calibration: u8,
    skeleton: u32,
    generation: u64,
    joints: [MetaBodyJointSample; N],
}

enum Record {
    Skeleton(u32, Box<Rest>),
    Joints(Box<Sample>),
}

fn parse(line: &str) -> Option<Record> {
    let mut fields = line.split_ascii_whitespace();
    let kind = fields.next()?;
    let pose = |fields: &mut std::str::SplitAsciiWhitespace<'_>| {
        let mut v = [0.0_f32; 7];
        for slot in &mut v {
            *slot = fields.next()?.parse().ok()?;
        }
        Some(([v[0], v[1], v[2]], [v[3], v[4], v[5], v[6]]))
    };
    match kind {
        "S" => {
            let count = fields.next()?.parse().ok()?;
            let mut rest = [([0.0; 3], [0.0; 4]); N];
            for slot in &mut rest {
                *slot = pose(&mut fields)?;
            }
            Some(Record::Skeleton(count, Box::new(rest)))
        }
        "J" => {
            let mut sample = Sample {
                time_ns: fields.next()?.parse().ok()?,
                active: fields.next()? == "1",
                confidence: fields.next()?.parse().ok()?,
                fidelity: fields.next()?.parse().ok()?,
                calibration: fields.next()?.parse().ok()?,
                skeleton: fields.next()?.parse().ok()?,
                generation: fields.next()?.parse().ok()?,
                joints: [MetaBodyJointSample::MISSING; N],
            };
            for slot in &mut sample.joints {
                (slot.position, slot.orientation) = pose(&mut fields)?;
                slot.flags = fields.next()?.parse().ok()?;
            }
            Some(Record::Joints(Box::new(sample)))
        }
        _ => None,
    }
}

fn percentile(values: &mut [f32], p: f32) -> f32 {
    if values.is_empty() {
        return f32::NAN;
    }
    values.sort_by(f32::total_cmp);
    values[((values.len() - 1) as f32 * p) as usize]
}

fn angle(a: Vec3, b: Vec3) -> f32 {
    let d = a.normalize_or(Vec3::new(0.0, 1.0, 0.0));
    let e = b.normalize_or(Vec3::new(0.0, 1.0, 0.0));
    d.dot(e).clamp(-1.0, 1.0).acos().to_degrees()
}

const BONES: [(&str, J, J); 6] = [
    ("muslo izq", J::LeftUpperLeg, J::LeftLowerLeg),
    ("muslo der", J::RightUpperLeg, J::RightLowerLeg),
    ("espinilla izq", J::LeftLowerLeg, J::LeftFootAnkle),
    ("espinilla der", J::RightLowerLeg, J::RightFootAnkle),
    ("brazo izq", J::LeftArmUpper, J::LeftArmLower),
    ("brazo der", J::RightArmUpper, J::RightArmLower),
];

const REFUSALS: [SupervisorReason; 10] = [
    SupervisorReason::Reordered,
    SupervisorReason::InvalidFlags,
    SupervisorReason::NonFinite,
    SupervisorReason::InvalidQuaternion,
    SupervisorReason::InvalidConfidence,
    SupervisorReason::LowConfidence,
    SupervisorReason::ExcessiveLinearVelocity,
    SupervisorReason::ExcessiveAngularVelocity,
    SupervisorReason::OutOfReach,
    SupervisorReason::Dropout,
];

fn main() {
    let mut args = std::env::args().skip(1);
    let path = args
        .next()
        .expect("usage: meta_probe <file> [from_s] [to_s]");
    let from: f64 = args.next().map_or(0.0, |v| v.parse().expect("from_s"));
    let to: f64 = args.next().map_or(f64::MAX, |v| v.parse().expect("to_s"));
    let text = std::fs::read_to_string(path).expect("readable recording");

    let mut rest: Option<Box<Rest>> = None;
    let mut samples = Vec::new();
    let mut body = MetaBody::new(TrackerSet::Eight, Some(SupervisorProfile::Balanced));
    let mut start = None;
    let mut held = [0_u32; 9];
    let mut frames = 0_u32;
    // (name, degrees) of each axis against what the joint positions say.
    let names = [
        "cintura arriba / columna",
        "pecho arriba / cuello",
        "cintura delante / línea de cadera",
        "rodilla izq arriba / muslo",
        "rodilla der arriba / muslo",
        "pie izq delante / punta",
        "pie der delante / punta",
    ];
    let mut errors: [Vec<f32>; 7] = Default::default();
    for record in text.lines().filter_map(parse) {
        match record {
            Record::Skeleton(count, joints) => {
                let usable = MetaSkeleton::from_rest_pose(&joints);
                println!("esqueleto {count}: utilizable={}", usable.is_some());
                if let Some(skeleton) = usable {
                    body.set_skeleton(skeleton);
                }
                rest = Some(joints);
            }
            Record::Joints(sample) => {
                let first = *start.get_or_insert(sample.time_ns);
                let t = sample.time_ns.saturating_sub(first) as f64 / 1e9;
                if t < from || t > to {
                    continue;
                }
                let input = MetaBodyInput {
                    time_ns: sample.time_ns,
                    active: sample.active,
                    confidence: sample.confidence,
                    floor_y: None,
                    joints: sample.joints,
                };
                if let Some(frame) = body.update(&input) {
                    frames += 1;
                    let p = |j: J| Vec3::from_array(sample.joints[j.index()].position);
                    let to = |a: J, b: J| {
                        let (a, b) = (p(a), p(b));
                        Vec3::new(b.x - a.x, b.y - a.y, b.z - a.z)
                    };
                    for tracker in &frame.trackers {
                        held[tracker.tracker.role as usize] += u32::from(tracker.held);
                    }
                    let rotation = |role| {
                        frame
                            .tracker(role)
                            .filter(|t| !t.held)
                            .map(|t| t.tracker.pose.rotation)
                    };
                    let mut push = |i: usize, role, axis: fn(Quat) -> Vec3, want: Vec3| {
                        if let Some(q) = rotation(role) {
                            errors[i].push(angle(axis(q), want));
                        }
                    };
                    push(0, TrackerRole::Waist, Quat::up, to(J::Hips, J::SpineMiddle));
                    push(1, TrackerRole::Chest, Quat::up, to(J::Chest, J::Neck));
                    push(
                        3,
                        TrackerRole::LeftKnee,
                        Quat::up,
                        to(J::LeftLowerLeg, J::LeftUpperLeg),
                    );
                    push(
                        4,
                        TrackerRole::RightKnee,
                        Quat::up,
                        to(J::RightLowerLeg, J::RightUpperLeg),
                    );
                    push(
                        5,
                        TrackerRole::LeftFoot,
                        Quat::forward,
                        to(J::LeftFootAnkle, J::LeftFootBall).horizontal(),
                    );
                    push(
                        6,
                        TrackerRole::RightFoot,
                        Quat::forward,
                        to(J::RightFootAnkle, J::RightFootBall).horizontal(),
                    );
                    // Facing from the line between the hips.
                    let side = to(J::LeftUpperLeg, J::RightUpperLeg);
                    let facing = Vec3::new(0.0, 1.0, 0.0).cross(side);
                    if let Some(q) = rotation(TrackerRole::Waist) {
                        errors[2].push(angle(q.forward().horizontal(), facing));
                    }
                }
                samples.push(sample);
            }
        }
    }

    let (Some(first), Some(last)) = (samples.first(), samples.last()) else {
        println!("sin muestras");
        return;
    };
    let seconds = last.time_ns.saturating_sub(first.time_ns) as f32 / 1e9;
    println!(
        "{} muestras en {seconds:.1} s ({:.1} Hz), activas {}, espacios de referencia {}..{}",
        samples.len(),
        samples.len() as f32 / seconds.max(0.001),
        samples.iter().filter(|s| s.active).count(),
        first.generation,
        last.generation
    );
    for value in 0..4 {
        println!(
            "fidelidad {value}: {}   calibración {value}: {}",
            samples.iter().filter(|s| s.fidelity == value).count(),
            samples.iter().filter(|s| s.calibration == value).count()
        );
    }
    samples.retain(|s| s.active);
    let mut confidence: Vec<f32> = samples.iter().map(|s| s.confidence).collect();
    println!(
        "confianza p5 {:.2} mediana {:.2}; esqueletos distintos hasta {}",
        percentile(&mut confidence, 0.05),
        percentile(&mut confidence, 0.5),
        samples.last().map_or(0, |s| s.skeleton)
    );

    println!("\narticulación: posición en reposo | % seguida | temblor p95 mm | paso máx mm");
    for joint in J::ALL {
        let i = joint.index();
        let at = rest.as_ref().map_or([f32::NAN; 3], |r| r[i].0);
        let tracked = samples
            .iter()
            .filter(|s| s.joints[i].flags & 0b1000 != 0)
            .count();
        let p = |s: &Sample| Vec3::from_array(s.joints[i].position);
        // Second difference: what is not smooth motion.
        let mut jitter: Vec<f32> = samples
            .windows(3)
            .map(|w| {
                let mid = p(&w[0]).lerp(p(&w[2]), 0.5);
                mid.distance(p(&w[1])) * 1_000.0
            })
            .collect();
        let step = samples
            .windows(2)
            .map(|w| p(&w[0]).distance(p(&w[1])) * 1_000.0)
            .fold(0.0, f32::max);
        println!(
            "{:<15} {:>6.2} {:>6.2} {:>6.2} | {:>3.0} % | {:>5.2} | {step:>6.1}",
            format!("{joint:?}"),
            at[0],
            at[1],
            at[2],
            100.0 * tracked as f32 / samples.len().max(1) as f32,
            percentile(&mut jitter, 0.95)
        );
    }

    println!("\nhueso: reposo m | en vivo p5 / mediana / p95 m");
    for (name, a, b) in BONES {
        let length = rest.as_ref().map_or(f32::NAN, |r| {
            Vec3::from_array(r[a.index()].0).distance(Vec3::from_array(r[b.index()].0))
        });
        let mut live: Vec<f32> = samples
            .iter()
            .map(|s| {
                Vec3::from_array(s.joints[a.index()].position)
                    .distance(Vec3::from_array(s.joints[b.index()].position))
            })
            .collect();
        println!(
            "{name:<14} {length:.3} | {:.3} / {:.3} / {:.3}",
            percentile(&mut live, 0.05),
            percentile(&mut live, 0.5),
            percentile(&mut live, 0.95)
        );
    }

    println!("\nejes de los trackers, error en grados (mediana / p95), {frames} frames");
    for (name, mut values) in names.into_iter().zip(errors) {
        println!(
            "{name:<32} {:>5.1} / {:>5.1}",
            percentile(&mut values, 0.5),
            percentile(&mut values, 0.95)
        );
    }

    println!("\nsupervisor: tracker, frames retenidos, aceptadas, rechazadas, motivos");
    for role in TrackerRole::ALL {
        {
            let metrics = body.metrics(role);
            let reasons: Vec<String> = REFUSALS
                .into_iter()
                .filter(|r| metrics.count(*r) > 0)
                .map(|r| format!("{r:?}={}", metrics.count(r)))
                .collect();
            println!(
                "{:<11} {:>6} {:>7} {:>6} {}",
                format!("{role:?}"),
                held[role as usize],
                metrics.accepted,
                metrics.rejected,
                reasons.join(" ")
            );
        }
    }
}
