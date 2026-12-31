//! What the see-through controller does: one short loop per lesson, with the
//! timing of the real gestures. Everything is in the space of the guide
//! (metres, the user at the origin looking at -Z).

use std::f32::consts::{PI, TAU};

use snail_core::{touch_plus_buttons, ControllerInputSnapshot};
use snail_openxr_client::ControllerPart;

use super::super::geometry::{add, lerp_vec3, Vec3};
use super::texts::Tag;
use super::Lesson;

/// Where it floats: ahead, or beside what the lesson is about.
const AHEAD: Vec3 = [0.0, -0.17, -1.0];
const RIGHT_SIDE: Vec3 = [0.77, -0.15, -1.12];
const LEFT_SIDE: Vec3 = [-0.77, -0.12, -1.12];
const BESIDE_BUBBLE: Vec3 = [0.6, -0.32, -1.02];

/// Places of the room the loops point at.
pub(crate) struct Stage<'a> {
    pub menu_open: bool,
    /// Reduced motion: the button lit and nothing moving.
    pub calm: bool,
    /// The user has the dock open already.
    pub dock_busy: bool,
    pub screen: Vec3,
    pub bubble: Vec3,
    /// A point of the practice screen, from its top left corner.
    pub on_screen: &'a dyn Fn(f32, f32) -> Vec3,
    /// The number the loop goes to in the dock.
    pub number: Vec3,
    pub pencil: Vec3,
    pub letters: [Vec3; 4],
    /// Any key in the middle of the keyboard.
    pub keys: Vec3,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Turn {
    /// Degrees; it shows its buttons.
    Show { pitch: f32, yaw: f32 },
    /// It points at a place.
    PointAt(Vec3),
}

/// Where the tag and the ring go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Spot {
    Part(ControllerPart),
    /// The end of its laser.
    Laser,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Act {
    pub right: bool,
    pub position: Vec3,
    pub turn: Turn,
    pub input: ControllerInputSnapshot,
    pub lit: Vec<ControllerPart>,
    /// The button is down this moment: full light.
    pub down: bool,
    pub tag: Option<Tag>,
    pub ring: Option<f32>,
    pub spot: Spot,
    /// Where its laser ends and how strong it is.
    pub laser: Option<(Vec3, f32)>,
    /// It wants the dock out to show it.
    pub opens_dock: bool,
}

impl Act {
    fn new(right: bool, position: Vec3, pitch: f32, yaw: f32, spot: Spot) -> Self {
        Self {
            right,
            position,
            turn: Turn::Show { pitch, yaw },
            input: ControllerInputSnapshot::ZERO,
            lit: match spot {
                Spot::Part(part) => vec![part],
                Spot::Laser => Vec::new(),
            },
            down: false,
            tag: None,
            ring: None,
            spot,
            laser: None,
            opens_dock: false,
        }
    }

    fn pointing(mut self, at: Vec3, strength: f32) -> Self {
        self.turn = Turn::PointAt(at);
        self.laser = Some((at, strength));
        self
    }
}

pub(crate) fn ease(t: f32, from: f32, to: f32) -> f32 {
    let t = ((t - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn half_wave(t: f32) -> f32 {
    (t.clamp(0.0, 1.0) * PI).sin()
}

/// The loop of `lesson` at `t` seconds since it (or its second half) began.
pub(crate) fn act(lesson: Lesson, second: bool, t: f32, stage: &Stage<'_>) -> Act {
    use ControllerPart as P;
    let calm = stage.calm;
    let between = |u: f32, from: f32, to: f32| !calm && u > from && u < to;
    let stick = touch_plus_buttons::THUMBSTICK_CLICK as u16;
    let menu = touch_plus_buttons::MENU as u16;
    match lesson {
        Lesson::Menu => {
            let u = t % 2.9;
            let down = calm || (u > 0.45 && u < 1.6);
            let (place, yaw) = if stage.menu_open {
                (RIGHT_SIDE, 16.0)
            } else {
                (AHEAD, -6.0)
            };
            let mut act = Act::new(true, place, 50.0, yaw, Spot::Part(P::Stick));
            act.input.buttons_pressed = if down { stick } else { 0 };
            act.down = down;
            act.tag = Some(Tag::Hold);
            act.ring = if calm {
                Some(0.75)
            } else {
                down.then(|| (u - 0.5).clamp(0.02, 1.0))
            };
            act
        }
        Lesson::Monitor => {
            let down = between(t % 2.4, 0.8, 0.98);
            let pitch = if down { 48.0 } else { 50.0 };
            let mut act = Act::new(false, AHEAD, pitch, 8.0, Spot::Part(P::Menu));
            act.input.buttons_pressed = if down { menu } else { 0 };
            act.down = down;
            act.tag = Some(Tag::Press);
            act
        }
        Lesson::Move if second => {
            let turn = t / 0.9;
            let way = [[0.0, 1.0], [0.0, -1.0], [-1.0, 0.0], [1.0, 0.0]][turn as usize % 4];
            let push = if calm {
                0.0
            } else {
                half_wave((t % 0.9) / 0.75)
            };
            let mut act = Act::new(true, RIGHT_SIDE, 38.0, 14.0, Spot::Part(P::Grip));
            act.input.grip = 1.0;
            act.input.thumbstick = way.map(|axis| axis * push);
            act.lit.push(P::Stick);
            act.down = true;
            act.tag = Some(Tag::Hold);
            act
        }
        Lesson::Move => {
            let u = t % 3.6;
            let grip = if calm {
                1.0
            } else {
                ease(u, 0.4, 0.6) - ease(u, 2.9, 3.1)
            };
            let sway = if calm {
                0.0
            } else {
                (((u - 0.7) / 2.1).clamp(0.0, 1.0) * TAU).sin()
            };
            let at = add(stage.screen, [0.2 + sway * 0.08, -0.03, 0.004]);
            let place = add(RIGHT_SIDE, [sway * 0.085, sway.abs() * 0.02, 0.0]);
            let mut act = Act::new(true, place, 0.0, 0.0, Spot::Part(P::Grip))
                .pointing(at, 0.25 + 0.75 * grip);
            act.input.grip = grip;
            act.down = grip > 0.5;
            act.tag = Some(Tag::Hold);
            act
        }
        Lesson::Workspaces => {
            let u = t % 3.8;
            let (to_edge, to_number) = if calm {
                (1.0, 1.0)
            } else {
                (ease(u, 0.2, 1.0), ease(u, 1.25, 1.75))
            };
            let at = lerp_vec3(
                lerp_vec3(
                    (stage.on_screen)(0.62, 0.6),
                    (stage.on_screen)(0.985, 0.5),
                    to_edge,
                ),
                stage.number,
                to_number,
            );
            let strength = if calm { 1.0 } else { 1.0 - ease(u, 3.1, 3.4) };
            let mut act = Act::new(true, RIGHT_SIDE, 0.0, 0.0, Spot::Laser).pointing(at, strength);
            act.opens_dock = !stage.dock_busy && (calm || (u > 0.9 && u < 3.2));
            act.tag = (to_number > 0.9 && u < 3.2).then_some(Tag::HoldHere);
            act
        }
        Lesson::Typing if second => {
            let u = (t / 0.62) % 5.0;
            let index = (u as usize).min(3);
            let next = (index + 1).min(3);
            let k = if calm {
                0.0
            } else {
                ease(u - index as f32, 0.55, 1.0)
            };
            let at = lerp_vec3(stage.letters[index], stage.letters[next], k);
            Act::new(true, RIGHT_SIDE, 0.0, 0.0, Spot::Laser).pointing(at, 1.0)
        }
        Lesson::Typing => {
            let u = t % 2.6;
            let (go, pull) = if calm {
                (1.0, 1.0)
            } else {
                (ease(u, 0.2, 0.8), ease(u, 1.05, 1.2) - ease(u, 1.4, 1.55))
            };
            let at = lerp_vec3(stage.keys, stage.pencil, go);
            let mut act =
                Act::new(true, RIGHT_SIDE, 0.0, 0.0, Spot::Part(P::Trigger)).pointing(at, 1.0);
            act.input.trigger = pull;
            act.down = pull > 0.5;
            act.tag = Some(Tag::Trigger);
            act
        }
        Lesson::Space if second => {
            let u = t % 2.2;
            let down = between(u, 0.6, 0.74) || between(u, 0.92, 1.06);
            let pitch = if down { 48.0 } else { 50.0 };
            let mut act = Act::new(false, LEFT_SIDE, pitch, -10.0, Spot::Part(P::Menu));
            act.input.buttons_pressed = if down { menu } else { 0 };
            act.down = down;
            act.tag = Some(Tag::PressTwice);
            act
        }
        Lesson::Space => {
            let u = t % 3.4;
            let down = calm || (u > 0.4 && u < 2.8);
            let k = if calm {
                0.0
            } else {
                half_wave((u - 0.8) / 1.9)
            };
            let place = add(LEFT_SIDE, [k * 0.2, k * 0.04, 0.0]);
            let mut act = Act::new(false, place, 48.0, -10.0, Spot::Part(P::Menu));
            act.input.buttons_pressed = if down { menu } else { 0 };
            act.down = down;
            act.tag = Some(Tag::Hold);
            act
        }
        Lesson::Zen if second => {
            let u = t % 2.8;
            let (go, pull) = if calm {
                (1.0, 1.0)
            } else {
                (ease(u, 0.2, 0.9), ease(u, 1.1, 1.25) - ease(u, 1.5, 1.65))
            };
            let at = lerp_vec3((stage.on_screen)(0.8, 0.75), stage.bubble, go);
            let mut act =
                Act::new(true, BESIDE_BUBBLE, 0.0, 0.0, Spot::Part(P::Trigger)).pointing(at, 1.0);
            act.input.trigger = pull;
            act.down = pull > 0.5;
            act.tag = Some(Tag::Trigger);
            act
        }
        Lesson::Zen => {
            let down = between(t % 2.4, 0.8, 0.98);
            let mut act = Act::new(true, RIGHT_SIDE, 48.0, 12.0, Spot::Part(P::Stick));
            act.input.buttons_pressed = if down { stick } else { 0 };
            act.down = down;
            act.tag = Some(Tag::Press);
            act
        }
    }
}

/// Where a part of the controller is, in the space of its aim pose (metres at
/// its real size). Measured on the model.
pub(crate) fn part_place(part: ControllerPart, right: bool) -> Vec3 {
    // The left one is the mirror of the right one.
    let side = if right { 1.0 } else { -1.0 };
    let [x, y, z] = match part {
        ControllerPart::Stick => [0.012, 0.0148, 0.0467],
        ControllerPart::Trigger => [-0.006, -0.0142, 0.030],
        ControllerPart::Grip => [-0.004, -0.0232, 0.0822],
        ControllerPart::Low => [0.0004, 0.0085, 0.0639],
        ControllerPart::High => [-0.010, 0.0093, 0.0511],
        ControllerPart::Menu => [0.0167, 0.0067, 0.0658],
    };
    [x * side, y, z]
}
