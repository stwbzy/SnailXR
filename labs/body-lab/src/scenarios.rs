//! Synthetic, deterministic movement scenarios (90 Hz, 1.70 m user, floor 0).
//!
//! They complement real recordings (`body record` on the server); the same
//! metrics run on both.

use core::f32::consts::{FRAC_PI_2, TAU};

use snail_body::math::{smoothstep, Quat, Transform, Vec3};
use snail_body::skeleton::BodyProportions;
use snail_body::BodyInput;

pub const RATE_HZ: f64 = 90.0;

/// What a scenario is expected to show (checked by the lab tests).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Expect {
    /// No steps at all.
    pub no_steps: bool,
    /// At least this many steps.
    pub min_steps: u64,
    pub sees_crouching: bool,
    pub sees_sitting: bool,
    pub sees_lying: bool,
    /// Ends standing with both feet planted.
    pub ends_planted: bool,
}

/// One named scenario.
#[derive(Clone, Copy)]
pub struct Scenario {
    pub name: &'static str,
    pub description: &'static str,
    pub duration_s: f64,
    pub expect: Expect,
    /// `false`: informational only (known limitation, tuned in stage 6).
    pub gated: bool,
    head_at: fn(f32) -> Pose,
}

/// Synthetic head and hand description at one instant.
#[derive(Clone, Copy, Debug)]
struct Pose {
    head: Vec3,
    yaw: f32,
    pitch: f32,
    roll: f32,
    /// Facing of the shoulders/hands; `None` = same as the head.
    body_yaw: Option<f32>,
    hands: Hands,
    /// Cross-fade towards `hands_to` (`0` = all `hands`).
    hands_to: Hands,
    hands_mix: f32,
}

#[derive(Clone, Copy, Debug)]
enum Hands {
    /// Hanging at the sides, swinging by `swing` (radians of arm swing).
    Sides { swing: f32 },
    /// Held forward at chest height, `reach` metres in front.
    Forward { reach: f32 },
    /// Resting on the thighs/lap (seated).
    Lap,
    /// Next to the body on the floor (lying).
    Floor,
}

fn eye() -> f32 {
    BodyProportions::from_height(1.70).eye_height
}

/// Small deterministic wobble in `[-1, 1]` (sum of incommensurate sines).
fn wobble(t: f32, seed: f32) -> f32 {
    0.6 * (t * 1.37 + seed).sin() + 0.4 * (t * 3.11 + seed * 2.3).sin()
}

/// Head jitter like a real headset: ~2 mm noise plus ~1 cm slow sway.
fn jitter(t: f32) -> Vec3 {
    Vec3::new(
        0.002 * (t * 91.0).sin() + 0.008 * wobble(t * 0.4, 1.0),
        0.002 * (t * 83.0).sin() + 0.003 * wobble(t * 0.3, 2.0),
        0.002 * (t * 77.0).sin() + 0.008 * wobble(t * 0.4, 3.0),
    )
}

fn standing_still(t: f32) -> Pose {
    Pose {
        head: Vec3::new(0.0, eye(), 0.0) + jitter(t),
        yaw: 0.04 * wobble(t * 0.5, 4.0),
        pitch: -0.1 + 0.05 * wobble(t * 0.5, 5.0),
        roll: 0.0,
        body_yaw: None,
        hands: Hands::Sides {
            swing: 0.05 * wobble(t, 6.0),
        },
        hands_to: Hands::Sides { swing: 0.0 },
        hands_mix: 0.0,
    }
}

fn look_around(t: f32) -> Pose {
    Pose {
        yaw: 80.0_f32.to_radians() * (t * TAU * 0.15).sin(),
        pitch: 40.0_f32.to_radians() * (t * TAU * 0.11).sin(),
        roll: 0.1 * (t * TAU * 0.07).sin(),
        body_yaw: Some(0.0),
        ..standing_still(t)
    }
}

/// Speed ramp: still for `lead` s, then accelerating over 0.5 s.
fn ramp(t: f32, lead: f32, stop: f32) -> f32 {
    smoothstep((t - lead) / 0.5) * (1.0 - smoothstep((t - stop) / 0.5))
}

fn walk_circle(t: f32) -> Pose {
    // 0.7 m/s on a 1.5 m circle, counter-clockwise, 2 s still at both ends.
    let (lead, stop, speed, radius) = (2.0, 23.0, 0.7, 1.5);
    // Integrate the ramped speed analytically enough: sample-based arc length.
    let steps = (t * 90.0) as usize;
    let dist: f32 = (0..steps)
        .map(|i| ramp(i as f32 / 90.0, lead, stop) * speed / 90.0)
        .sum();
    let a = dist / radius;
    let centre = Vec3::new(-radius, 0.0, 0.0);
    let pos = centre + Vec3::new(radius * a.cos(), 0.0, -radius * a.sin());
    let moving = ramp(t, lead, stop);
    let phase = t * TAU * 0.9;
    let bob = 0.02 * moving * (2.0 * phase).sin();
    let sway = 0.02 * moving * phase.sin();
    let yaw = a; // tangent of a CCW circle starting facing -Z
    let side = Vec3::from_yaw(yaw).cross(Vec3::UP);
    Pose {
        head: Vec3::new(pos.x, eye() + bob, pos.z) + side * sway + jitter(t),
        yaw: yaw + 0.05 * wobble(t, 7.0),
        pitch: -0.15,
        roll: 0.0,
        body_yaw: None,
        hands: Hands::Sides {
            swing: 0.35 * moving * phase.sin(),
        },
        hands_to: Hands::Lap,
        hands_mix: 0.0,
    }
}

fn turn_in_place(t: f32) -> Pose {
    let yaw = if t < 1.0 {
        0.0
    } else if t < 7.0 {
        TAU * smoothstep((t - 1.0) / 6.0)
    } else if t < 8.0 {
        TAU
    } else {
        TAU * (1.0 - smoothstep((t - 8.0) / 6.0))
    };
    Pose {
        yaw,
        ..standing_still(t)
    }
}

fn crouch_x5(t: f32) -> Pose {
    // 1 s still, five 4 s squats (down 1.2 s, hold 1 s, up 1.2 s, rest).
    let mut p = standing_still(t);
    if t >= 1.0 {
        let c = (t - 1.0) % 4.0;
        let n = ((t - 1.0) / 4.0) as u32;
        let depth = if n < 5 {
            if c < 1.2 {
                smoothstep(c / 1.2)
            } else if c < 2.2 {
                1.0
            } else if c < 3.4 {
                1.0 - smoothstep((c - 2.2) / 1.2)
            } else {
                0.0
            }
        } else {
            0.0
        };
        p.head.y -= eye() * 0.42 * depth;
        p.head.z -= 0.04 * depth;
        p.pitch -= 0.4 * depth;
        p.hands_to = Hands::Forward { reach: 0.3 };
        p.hands_mix = depth;
    }
    p
}

fn sit_stand(t: f32) -> Pose {
    // Two cycles of 12 s: stand 2, sit down 1.2, seated 5 (leaning and
    // looking around), stand up 1.5, stand 2.3.
    let mut p = standing_still(t);
    let c = t % 12.0;
    let (down, back) = if c < 2.0 {
        (0.0, 0.0)
    } else if c < 3.2 {
        let u = smoothstep((c - 2.0) / 1.2);
        (u, u)
    } else if c < 8.2 {
        (1.0, 1.0)
    } else if c < 9.7 {
        let u = 1.0 - smoothstep((c - 8.2) / 1.5);
        (u, u)
    } else {
        (0.0, 0.0)
    };
    p.head.y -= eye() * 0.28 * down;
    p.head.z += 0.25 * back;
    if (3.2..8.2).contains(&c) {
        let s = c - 3.2;
        // Lean forward towards a desk and back, look around.
        let lean = smoothstep(s / 1.0) * (1.0 - smoothstep((s - 2.5) / 1.0));
        p.head.z -= 0.2 * lean;
        p.head.y -= 0.08 * lean;
        p.yaw += 0.6 * (s * 1.3).sin() * (1.0 - lean);
        p.body_yaw = Some(0.0);
    }
    p.hands_to = Hands::Lap;
    p.hands_mix = down;
    p.pitch -= 0.25 * down;
    p
}

fn lie_down(t: f32) -> Pose {
    // Stand 2 s, kneel 2 s, roll onto the back 3 s, lie 6 s, reverse 5 s, stand 2 s.
    let mut p = standing_still(t);
    let lower = |u: f32| (eye() * (1.0 - 0.5 * u), 0.0);
    let (y, z, pitch, floor) = if t < 2.0 {
        (eye(), 0.0, -0.1, 0.0)
    } else if t < 4.0 {
        let u = smoothstep((t - 2.0) / 2.0);
        (lower(u).0, 0.0, -0.1 - 0.3 * u, u)
    } else if t < 7.0 {
        let u = smoothstep((t - 4.0) / 3.0);
        let y = eye() * 0.5 + (0.18 - eye() * 0.5) * u;
        (y, 0.9 * u, -0.4 + (FRAC_PI_2 + 0.4) * u, 1.0)
    } else if t < 13.0 {
        (0.18, 0.9, FRAC_PI_2, 1.0)
    } else if t < 16.0 {
        let u = 1.0 - smoothstep((t - 13.0) / 3.0);
        let y = eye() * 0.5 + (0.18 - eye() * 0.5) * u;
        (y, 0.9 * u, -0.4 + (FRAC_PI_2 + 0.4) * u, 1.0)
    } else if t < 18.0 {
        let u = 1.0 - smoothstep((t - 16.0) / 2.0);
        (lower(u).0, 0.0, -0.1 - 0.3 * u, u)
    } else {
        (eye(), 0.0, -0.1, 0.0)
    };
    p.hands_to = Hands::Floor;
    p.hands_mix = floor;
    p.head = Vec3::new(p.head.x, y + p.head.y - eye(), z + p.head.z);
    p.pitch = pitch;
    p
}

/// Head path through a low pose: `(time, height ratio, metres forward)` keys,
/// smoothly interpolated, from standing.
fn low_path(t: f32, keys: &[(f32, f32, f32)]) -> Pose {
    let mut p = standing_still(t);
    let mut ratio = 1.0;
    let mut fwd = 0.0;
    let mut prev = (0.0, 1.0, 0.0);
    for &(kt, kr, kf) in keys {
        if t >= kt {
            ratio = kr;
            fwd = kf;
            prev = (kt, kr, kf);
        } else {
            let u = smoothstep((t - prev.0) / (kt - prev.0));
            ratio = prev.1 + (kr - prev.1) * u;
            fwd = prev.2 + (kf - prev.2) * u;
            break;
        }
    }
    let low = smoothstep((1.0 - ratio) / 0.3);
    p.head = Vec3::new(p.head.x, p.head.y - eye() * (1.0 - ratio), p.head.z - fwd);
    p.pitch += 0.3 * low;
    p
}

fn kneel(t: f32) -> Pose {
    // Stand 2 s, go down over 1.5 s and stay low and still 4 s (kneels),
    // rise to an upright kneel for 2 s, stand up, stand 4 s.
    low_path(
        t,
        &[
            (2.0, 1.0, 0.0),
            (3.5, 0.57, 0.05),
            (7.5, 0.57, 0.05),
            (8.5, 0.75, 0.02),
            (10.5, 0.75, 0.02),
            (12.0, 1.0, 0.0),
        ],
    )
}

fn floor_sit(t: f32) -> Pose {
    // Stand 2 s, sit down on the floor over 2 s (head goes back 35 cm),
    // sit 4 s, get back up over 2 s, stand 4 s.
    low_path(
        t,
        &[
            (2.0, 1.0, 0.0),
            (4.0, 0.42, -0.35),
            (8.0, 0.42, -0.35),
            (10.0, 1.0, 0.0),
        ],
    )
}

fn walk_look_down(t: f32) -> Pose {
    // Straight ahead at 0.6 m/s looking at the floor (35° down), slightly
    // hunched, with a walking bob: must keep stepping, not read as a hinge.
    let (lead, stop, speed) = (1.0, 9.0, 0.6);
    let steps = (t * 90.0) as usize;
    let dist: f32 = (0..steps)
        .map(|i| ramp(i as f32 / 90.0, lead, stop) * speed / 90.0)
        .sum();
    let moving = ramp(t, lead, stop);
    let phase = t * TAU * 0.9;
    let bob = 0.025 * moving * (2.0 * phase).sin();
    let mut p = standing_still(t);
    p.head.z -= dist;
    p.head.y += bob - 0.03 * moving;
    p.pitch = -0.1 - 0.5 * moving;
    p.hands = Hands::Sides {
        swing: 0.3 * moving * phase.sin(),
    };
    p
}

fn reach_forward(t: f32) -> Pose {
    // Bends at the hips to reach a table, three times.
    let mut p = standing_still(t);
    let c = t % 4.0;
    let u = if c < 1.0 {
        smoothstep(c)
    } else if c < 2.0 {
        1.0
    } else if c < 3.0 {
        1.0 - smoothstep(c - 2.0)
    } else {
        0.0
    };
    p.head.z -= 0.25 * u;
    p.head.y -= 0.15 * u;
    p.pitch -= 0.8 * u;
    p.hands_to = Hands::Forward { reach: 0.55 };
    p.hands_mix = u;
    p
}

fn lean_around(t: f32) -> Pose {
    // Leans from the hips (feet still): forward, back, left, right; each
    // 1 s in, 1.5 s held, 1 s out, 1 s upright. The head tips with the
    // trunk (pitch forward/back, roll sideways) by half the lean.
    let mut p = standing_still(t);
    let c = t - 1.0;
    if !(0.0..18.0).contains(&c) {
        return p;
    }
    let (n, k) = ((c / 4.5) as usize, c % 4.5);
    let u = if k < 1.0 {
        smoothstep(k)
    } else if k < 2.5 {
        1.0
    } else if k < 3.5 {
        1.0 - smoothstep(k - 2.5)
    } else {
        0.0
    };
    // (forward, right) direction and lean angle.
    let (dir, angle) = [
        ((1.0, 0.0), 25.0_f32),
        ((-1.0, 0.0), 18.0),
        ((0.0, -1.0), 20.0),
        ((0.0, 1.0), 20.0),
    ][n.min(3)];
    let props = BodyProportions::from_height(1.70);
    let reach = props.spine_length + props.neck_length;
    let a = angle.to_radians() * u;
    // Forward is -Z, right is +X.
    let horizontal = Vec3::new(dir.1, 0.0, -dir.0) * (reach * a.sin());
    let drop = reach * (1.0 - a.cos());
    p.head += horizontal + Vec3::DOWN * drop;
    p.pitch -= dir.0 * a * 0.5;
    p.roll -= dir.1 * a * 0.5;
    p
}

pub const SCENARIOS: &[Scenario] = &[
    Scenario {
        name: "stand_still",
        description: "30 s quieto con jitter y balanceo del casco",
        duration_s: 30.0,
        expect: Expect {
            no_steps: true,
            min_steps: 0,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: standing_still,
    },
    Scenario {
        name: "look_around",
        description: "de pie mirando ±80° a los lados y ±40° arriba/abajo",
        duration_s: 20.0,
        expect: Expect {
            no_steps: true,
            min_steps: 0,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: look_around,
    },
    Scenario {
        name: "walk_circle",
        description: "caminar en círculo de 1,5 m a 0,7 m/s",
        duration_s: 25.0,
        expect: Expect {
            no_steps: false,
            min_steps: 15,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: walk_circle,
    },
    Scenario {
        name: "turn_in_place",
        description: "girar 360° en el sitio y volver",
        duration_s: 20.0,
        expect: Expect {
            no_steps: false,
            min_steps: 4,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: turn_in_place,
    },
    Scenario {
        name: "crouch_x5",
        description: "cinco sentadillas",
        duration_s: 22.0,
        expect: Expect {
            no_steps: true,
            min_steps: 0,
            sees_crouching: true,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: crouch_x5,
    },
    Scenario {
        name: "sit_stand",
        description: "sentarse en una silla, inclinarse, mirar alrededor y levantarse (x2)",
        duration_s: 24.0,
        expect: Expect {
            no_steps: false,
            min_steps: 0,
            sees_crouching: false,
            sees_sitting: true,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: sit_stand,
    },
    Scenario {
        name: "lie_down",
        description: "agacharse, tumbarse boca arriba, quedarse y levantarse",
        duration_s: 20.0,
        expect: Expect {
            no_steps: false,
            min_steps: 0,
            sees_crouching: true,
            sees_sitting: false,
            sees_lying: true,
            ends_planted: true,
        },
        gated: true,
        head_at: lie_down,
    },
    Scenario {
        name: "reach_forward",
        description: "inclinarse hacia delante para alcanzar una mesa (x3), sin pasos",
        duration_s: 12.0,
        expect: Expect {
            no_steps: true,
            min_steps: 0,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: reach_forward,
    },
    Scenario {
        name: "lean_around",
        description: "inclinarse desde la cadera adelante, atrás, izquierda y derecha, sin pasos",
        duration_s: 20.0,
        expect: Expect {
            no_steps: true,
            min_steps: 0,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: false,
        head_at: lean_around,
    },
    Scenario {
        name: "walk_look_down",
        description: "caminar recto mirando al suelo, algo encorvado; no es inclinarse",
        duration_s: 11.0,
        expect: Expect {
            no_steps: false,
            min_steps: 10,
            sees_crouching: false,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: walk_look_down,
    },
    Scenario {
        name: "kneel",
        description: "bajar y quedarse quieto abajo (se arrodilla), rodilla erguida, levantarse",
        duration_s: 16.0,
        expect: Expect {
            no_steps: false,
            min_steps: 0,
            sees_crouching: true,
            sees_sitting: false,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: kneel,
    },
    Scenario {
        name: "floor_sit",
        description: "sentarse en el suelo (la cabeza va hacia atrás) y levantarse",
        duration_s: 14.0,
        expect: Expect {
            no_steps: false,
            min_steps: 0,
            sees_crouching: true,
            // Passes through the chair range on the way down (head going back).
            sees_sitting: true,
            sees_lying: false,
            ends_planted: true,
        },
        gated: true,
        head_at: floor_sit,
    },
];

pub fn find(name: &str) -> Option<&'static Scenario> {
    SCENARIOS.iter().find(|s| s.name == name)
}

impl Scenario {
    /// All samples at [`RATE_HZ`].
    pub fn samples(&self) -> Vec<BodyInput> {
        let n = (self.duration_s * RATE_HZ) as usize;
        (0..n)
            .map(|i| {
                let t = i as f64 / RATE_HZ;
                to_input(t, (self.head_at)(t as f32))
            })
            .collect()
    }
}

fn to_input(time_s: f64, p: Pose) -> BodyInput {
    let rot = Quat::from_yaw(p.yaw)
        * Quat::from_axis_angle(Vec3::RIGHT, p.pitch)
        * Quat::from_axis_angle(Vec3::BACK, p.roll);
    // `p.head` is where the eyes would be with the head level; real heads
    // rotate about the neck, so pitch and roll move the eyes around it.
    let eye_to_c1 = BodyProportions::from_height(1.70).eye_to_c1;
    let pivot = p.head + Quat::from_yaw(p.body_yaw.unwrap_or(p.yaw)).rotate(eye_to_c1);
    let head = Transform::new(pivot - rot.rotate(eye_to_c1), rot);
    let (l, r, hand_rot) = hands(&p, rot);
    BodyInput {
        time_s,
        head: Some(head),
        left_hand: Some(Transform::new(l, hand_rot)),
        right_hand: Some(Transform::new(r, hand_rot)),
    }
}

fn hands(p: &Pose, rot: Quat) -> (Vec3, Vec3, Quat) {
    let a = hand_style(p, p.hands, rot);
    if p.hands_mix <= 0.0 {
        return a;
    }
    let b = hand_style(p, p.hands_to, rot);
    let u = p.hands_mix.min(1.0);
    (a.0.lerp(b.0, u), a.1.lerp(b.1, u), a.2.slerp(b.2, u))
}

fn hand_style(p: &Pose, style: Hands, rot: Quat) -> (Vec3, Vec3, Quat) {
    let yaw = p.body_yaw.unwrap_or(p.yaw);
    let body = Quat::from_yaw(yaw);
    let at = |local: Vec3| p.head + body.rotate(local);
    let grip_down = body * Quat::from_axis_angle(Vec3::RIGHT, -FRAC_PI_2);
    match style {
        Hands::Sides { swing } => {
            let arm = 0.62;
            let fwd = arm * swing.sin();
            (
                at(Vec3::new(-0.22, -0.80 + arm * (1.0 - swing.cos()), -fwd)),
                at(Vec3::new(0.22, -0.80 + arm * (1.0 - swing.cos()), fwd)),
                grip_down,
            )
        }
        Hands::Forward { reach } => (
            at(Vec3::new(-0.18, -0.40, -0.15 - reach)),
            at(Vec3::new(0.18, -0.40, -0.15 - reach)),
            body,
        ),
        Hands::Lap => (
            at(Vec3::new(-0.15, -0.45, -0.25)),
            at(Vec3::new(0.15, -0.45, -0.25)),
            body,
        ),
        Hands::Floor => {
            // Lying: hands beside the hips, along the body.
            let along = rot.up();
            let side = rot.right();
            let hip = p.head - along * 0.75;
            (
                Vec3::new((hip - side * 0.25).x, 0.05, (hip - side * 0.25).z),
                Vec3::new((hip + side * 0.25).x, 0.05, (hip + side * 0.25).z),
                rot,
            )
        }
    }
}
