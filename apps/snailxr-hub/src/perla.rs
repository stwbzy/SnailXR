//! Perla: one living drop over a still mirror of the same liquid. The server is the drop: a puddle
//! while stopped, it rises when started, and once a game plays its volume is the share of the
//! frames the game delivers, with the ones SSW makes as a second drop.
//!
//! Only motion lives here. What to show comes in as a [`Goal`]; positions, speeds and bounces are
//! those of the approved prototype. Lengths are those of [`Ball`]: the big drop has radius 1.

use snail_hub_core::server_link::Frames;
use snail_ui::Point;

use crate::glyphs::{Face, Glyphs, Type};
use crate::kit::BODY;
use crate::liquid::{smooth, Goal, Layout, Liquid, Pen, Pose, Words};
use crate::look::Look;
use crate::model::{Page, Ssw};
use crate::scene::{Ball, Camera, Pool, Ring, Scene, MAX_BALLS, MAX_RINGS};
use crate::spring::Spring;

/// Height of the big drop over the water.
const HIGH: f32 = 1.52;
/// Digits (and pieces of a broken drop) there is liquid for.
const BEADS: usize = 6;
/// Radius of a digit's drop, and the distance to the next.
const DIGIT: (f32, f32) = (0.30, 0.68);
/// Smallest part of a second that is still a drop.
const LEAST: f32 = 0.2;
/// The same on the options page, which is seen from further away: a number still fits.
const LEAST_SAMPLE: f32 = 0.26;
/// How asleep the drops of the options page are while the server is stopped.
const DREAM: f32 = 0.55;
/// Where the side drops come out of the big one, and go back into it.
const INSIDE: [f32; 3] = [0.5, 1.2, 0.4];
/// Seconds a ring lasts.
const RING: f32 = 4.5;
/// Where the pieces of a broken drop lie: x, y, z, radius.
const PIECES: [[f32; 4]; BEADS] = [
    [-1.35, 0.22, 0.2, 0.34],
    [-0.62, 0.15, 0.9, 0.24],
    [0.02, 0.30, -0.5, 0.46],
    [0.80, 0.19, 0.5, 0.30],
    [1.45, 0.14, -0.2, 0.22],
    [0.45, 0.10, 1.3, 0.15],
];

/// Where a drop should be.
#[derive(Clone, Copy)]
struct Place {
    at: [f32; 3],
    r: f32,
    squash: f32,
    sleep: f32,
}

impl Place {
    const fn ball(at: [f32; 3], r: f32) -> Self {
        Self {
            at,
            r,
            squash: 1.0,
            sleep: 0.0,
        }
    }
}

/// A drop on its springs.
#[derive(Clone, Copy)]
struct Body {
    at: [Spring; 3],
    r: Spring,
    squash: Spring,
    sleep: Spring,
}

impl Body {
    /// On `at`, with nothing in it. `speeds`: frequency and damping of x, y, z and the radius.
    fn new(at: [f32; 3], speeds: [(f32, f32); 4]) -> Self {
        let spring = |x: f32, (f, z): (f32, f32)| Spring::new(x, f, z);
        Self {
            at: std::array::from_fn(|i| spring(at[i], speeds[i])),
            r: spring(0.0, speeds[3]),
            squash: Spring::new(1.0, 1.5, 0.45),
            sleep: Spring::new(0.0, 1.0, 1.0),
        }
    }

    fn springs(&mut self) -> impl Iterator<Item = &mut Spring> {
        self.at
            .iter_mut()
            .chain([&mut self.r, &mut self.squash, &mut self.sleep])
    }

    fn aim(&mut self, place: Place) {
        for (spring, to) in self.at.iter_mut().zip(place.at) {
            spring.target = to;
        }
        self.r.target = place.r;
        self.squash.target = place.squash;
        self.sleep.target = place.sleep;
    }

    fn run(&mut self, dt: f32, calm: bool) -> bool {
        self.springs()
            .fold(false, |moving, s| s.run(dt, calm, 0.0006) | moving)
    }

    fn snap(&mut self) {
        self.springs().for_each(Spring::snap);
    }

    fn place(&self) -> [f32; 3] {
        self.at.map(|s| s.x)
    }
}

/// Perla's liquid.
pub struct Perla {
    /// Where the camera looks (x, y on the window) and how near.
    camera: [Spring; 3],
    main: Body,
    made: Body,
    bubble: Body,
    /// Digits of the code, or pieces of a broken drop.
    beads: [Body; BEADS],
    digits: Vec<char>,
    /// 1 when the game and SSW make about half of the frames each: two drops holding hands.
    twin: Spring,
    /// 1 when the drops must not melt into each other, and how near the water pulls them then.
    apart: Spring,
    pull: f32,
    jelly: Spring,
    /// The drop leans a little towards the pointer.
    lean: [Spring; 2],
    rings: Vec<Ring>,
    /// Seconds since the last ring that comes by itself.
    pulse: f32,
    /// The drop is touching the water.
    wet: bool,
    /// The slow drifting, `0..=1`: it fades out when nobody is looking.
    breath: Spring,
    /// Seconds of drifting so far.
    time: f32,
    layout: Layout,
    goal: Goal,
}

/// The three parts of a second as drops.
struct Parts {
    game: Place,
    made: Place,
    bubble: Place,
    twin: bool,
}

/// `mode`: the SSW mode being explained. Its own drop is there even with nothing to do.
fn parts(frames: &Frames, mode: Option<Ssw>) -> Parts {
    let total = (frames.game + frames.ssw + frames.repeated).max(1) as f32;
    let share = |n: u32| (n as f32 / total).cbrt();
    let least = if mode.is_some() { LEAST_SAMPLE } else { LEAST };
    let side = |n: u32, kept: bool| {
        if n > 0 || kept {
            share(n).max(least)
        } else {
            0.0
        }
    };
    let twin = frames.ssw as f32 > total * 0.25;
    // A game that is loading still shows as a drop.
    let game = share(frames.game).max(0.3);
    let made = side(frames.ssw, mode.is_some_and(|m| m != Ssw::Off));
    let repeated = side(frames.repeated, mode == Some(Ssw::Off));
    if twin {
        return Parts {
            game: Place::ball([-0.84, 1.36, 0.0], game),
            made: Place::ball([0.84, 1.36, 0.0], made),
            bubble: Place::ball([0.0, 2.34, 0.0], repeated.min(0.22)),
            twin,
        };
    }
    // Beside the big drop and lower, further out the bigger it is, and never in the water.
    let beside = |r: f32| {
        let away = game.max(0.6) + r + 0.31;
        let (y, z) = ((HIGH - 0.51 * away).max(r + 0.2), 0.34 * away);
        let x = (away * away - (HIGH - y).powi(2) - z * z).max(0.0).sqrt();
        Place::ball([x, y, z], r)
    };
    Parts {
        game: Place::ball([0.0, HIGH, 0.0], game),
        made: beside(made),
        bubble: if made == 0.0 {
            beside(repeated.min(0.6))
        } else {
            // The other side drop is there: this one floats over it.
            Place::ball([1.42, 2.08, 0.3], repeated.min(0.4))
        },
        twin,
    }
}

impl Perla {
    /// At rest, showing `goal`.
    pub fn new(layout: Layout, goal: Goal) -> Self {
        let mut new = Self {
            camera: [
                Spring::new(0.0, 0.9, 0.85),
                Spring::new(0.0, 0.9, 0.85),
                Spring::new(172.0, 0.9, 0.85),
            ],
            main: Body::new(
                [0.0, HIGH, 0.0],
                [(1.1, 0.5), (0.85, 0.46), (1.0, 0.6), (1.3, 0.55)],
            ),
            made: Body::new(INSIDE, [(1.0, 0.5), (1.0, 0.5), (1.0, 0.6), (1.5, 0.5)]),
            bubble: Body::new(INSIDE, [(1.0, 0.6), (1.0, 0.6), (1.0, 0.6), (1.4, 0.6)]),
            beads: std::array::from_fn(|i| {
                let late = i as f32 * 0.06;
                Body::new(
                    [0.0, 1.0, 0.0],
                    [
                        (1.0 + late, 0.55),
                        (1.0 + late, 0.5),
                        (2.0, 0.55),
                        (1.5, 0.6),
                    ],
                )
            }),
            digits: Vec::new(),
            twin: Spring::new(0.0, 1.5, 1.0),
            apart: Spring::new(0.0, 2.0, 1.0),
            pull: 0.16,
            jelly: Spring::new(0.0, 2.6, 0.16),
            lean: [Spring::new(0.0, 1.0, 0.8), Spring::new(0.0, 1.0, 0.8)],
            rings: Vec::new(),
            pulse: 0.0,
            wet: false,
            breath: Spring::new(0.0, 0.7, 1.0),
            time: 20.0,
            layout,
            goal,
        };
        new.aim();
        new.settle();
        new
    }

    /// Where the camera goes for the page and the pose.
    fn shot(&self, twin: bool) -> [f32; 3] {
        let frame = self.layout.frame;
        let (wider, taller) = (frame.w - 1100.0, frame.h - 720.0);
        let [x, y, scale] = if self.goal.page == Page::State {
            let (x, scale) = match &self.goal.pose {
                Pose::Code(_) => (776.0, 164.0),
                Pose::Waiting { aside: true } => (790.0, 146.0),
                Pose::Playing { aside: true, .. } if twin => (790.0, 128.0),
                Pose::Playing { aside: true, .. } => (770.0, 146.0),
                Pose::Playing { .. } if twin => (772.0, 168.0),
                Pose::Asleep | Pose::Fallen => (760.0, 172.0),
                _ => (724.0, 172.0),
            };
            let (x, scale) = self.between(x + wider * 0.6, scale);
            [x, 372.0 + taller * 0.5, scale]
        } else {
            [236.0, 396.0 + taller * 0.3, 104.0]
        };
        [frame.x + x, y, scale]
    }

    /// The same shot, a little to the side or from further away if the drops would not fit
    /// between the text and the edge of the window.
    fn between(&self, x: f32, scale: f32) -> (f32, f32) {
        let Pose::Playing { frames, aside } = &self.goal.pose else {
            return (x, scale);
        };
        let parts = parts(frames, None);
        // What is nearer looks bigger.
        let edge = |p: &Place, side: f32| {
            let size = 1.0 + 0.11 * p.at[2].max(0.0) + 0.02;
            (p.at[0] + side * p.r) * size
        };
        let all = [&parts.game, &parts.made, &parts.bubble];
        let all = || all.iter().filter(|p| p.r > 0.0);
        let left = all().map(|p| edge(p, -1.0)).fold(0.0, f32::min);
        let right = all().map(|p| edge(p, 1.0)).fold(0.0, f32::max);
        let from = if *aside { 528.0 } else { 488.0 };
        let to = self.layout.frame.w - 26.0;
        let scale = scale.min((to - from) / (right - left));
        (x.min(to - right * scale).max(from - left * scale), scale)
    }

    /// The frames the drops stand for, if they do, and the SSW mode they explain.
    fn frames(&self) -> Option<(Frames, Option<Ssw>)> {
        match (&self.goal.sample, &self.goal.pose) {
            (Some(sample), _) => Some((sample.frames, Some(sample.mode))),
            (None, Pose::Playing { frames, .. }) => Some((*frames, None)),
            _ => None,
        }
    }

    /// Where everything should be.
    fn aim(&mut self) {
        let pose = self.goal.pose.clone();
        let under = [0.5, -0.4, 0.5];
        let mut main = Place::ball([0.0, HIGH, 0.0], 1.0);
        let (mut made, mut bubble) = (Place::ball(under, 0.0), Place::ball(INSIDE, 0.0));
        let mut beads = [Place::ball([0.0, -0.4, 0.0], 0.0); BEADS];
        let (mut twin, mut apart) = (false, false);
        let counted = self.frames();
        if let Some((frames, mode)) = &counted {
            let parts = parts(frames, *mode);
            (main, made, bubble, twin) = (parts.game, parts.made, parts.bubble, parts.twin);
            for side in [&mut made, &mut bubble] {
                if side.r == 0.0 {
                    side.at = INSIDE;
                }
            }
            if matches!(pose, Pose::Asleep) {
                // The server is stopped: they only dream of it.
                (main.sleep, made.sleep) = (DREAM, DREAM);
            }
        }
        match &pose {
            _ if counted.is_some() => {}
            Pose::Asleep => {
                main = Place {
                    at: [0.0, 0.14, 0.0],
                    r: 0.92,
                    squash: 0.36,
                    sleep: 0.62,
                };
            }
            Pose::Rising | Pose::Waiting { .. } | Pose::Playing { .. } => made.at[1] = 1.2,
            Pose::Fallen => {
                main = Place::ball([0.0, 0.14, 0.0], 0.0);
                apart = true;
                self.pull = 0.07;
                for (bead, [x, y, z, r]) in beads.iter_mut().zip(PIECES) {
                    *bead = Place {
                        at: [x, y, z],
                        r,
                        squash: 0.70,
                        sleep: 0.72,
                    };
                }
            }
            Pose::Code(code) => {
                main = Place::ball([0.0, 1.0, 0.0], 0.0);
                apart = true;
                self.pull = 0.16;
                self.digits = code.chars().take(BEADS).collect();
                let middle = (self.digits.len() as f32 - 1.0) * 0.5;
                for (i, bead) in beads.iter_mut().enumerate().take(self.digits.len()) {
                    let x = (i as f32 - middle) * DIGIT.1;
                    *bead = Place::ball([x, 0.98, 0.0], DIGIT.0);
                }
            }
        }
        if !apart {
            let y = if main.at[1] < 1.0 { -0.4 } else { 1.4 };
            beads = [Place::ball([0.0, y, 0.0], 0.0); BEADS];
        }
        self.main.aim(main);
        self.made.aim(made);
        self.bubble.aim(bubble);
        for (body, place) in self.beads.iter_mut().zip(beads) {
            body.aim(place);
        }
        self.twin.target = f32::from(u8::from(twin));
        self.apart.target = f32::from(u8::from(apart));
        let shot = self.shot(twin);
        for (spring, to) in self.camera.iter_mut().zip(shot) {
            spring.target = to;
        }
        let (x, y) = match self.goal.pointer {
            Some(p) if !self.goal.calm => {
                let frame = self.layout.frame;
                (
                    ((p.x - frame.x) / frame.w - 0.5) * 0.16,
                    -((p.y - frame.y) / frame.h - 0.5) * 0.08,
                )
            }
            _ => (0.0, 0.0),
        };
        (self.lean[0].target, self.lean[1].target) = (x, y);
    }

    /// Lowest point of the big drop.
    fn bottom(&self) -> f32 {
        self.main.at[1].x - self.main.r.x * self.main.squash.x
    }

    fn ring(&mut self, strength: f32) {
        self.ring_at(self.main.at[0].x, strength);
    }

    fn ring_at(&mut self, x: f32, strength: f32) {
        if self.goal.calm {
            return;
        }
        if self.rings.len() == MAX_RINGS {
            self.rings.remove(0);
        }
        self.rings.push(Ring {
            x,
            z: 0.0,
            age: 0.0,
            strength,
        });
    }

    /// The big drop leaving the water or falling into it.
    fn splash(&mut self) {
        if self.main.r.x < 0.4 {
            return;
        }
        let bottom = self.bottom();
        if self.wet && bottom > 0.10 {
            self.wet = false;
            if !self.goal.calm {
                self.jelly.v -= 7.0;
            }
            self.ring(1.1);
        } else if !self.wet && bottom < 0.0 {
            self.wet = true;
            self.ring(1.7);
        }
    }

    /// Another SSW mode has been chosen: the big drop shakes off the one of the old mode, and the
    /// water feels where the new one goes.
    fn change(&mut self, mode: Ssw) {
        if self.goal.calm {
            return;
        }
        self.jelly.v -= 4.0;
        let side = if mode == Ssw::Off {
            &self.bubble
        } else {
            &self.made
        };
        let x = side.at[0].target;
        self.ring(1.1);
        self.ring_at(x, 0.9);
    }

    /// Where everything is right now, drifting included.
    fn pool(&self) -> Pool {
        let (t, b) = (self.time, self.breath.x);
        let (main, made) = (&self.main, &self.made);
        let [x, y, _] = main.place();
        let up = smooth(-0.2, 0.6, y - main.r.x);
        let (twin, apart) = (self.twin.x.clamp(0.0, 1.0), self.apart.x.clamp(0.0, 1.0));
        // A puddle neither stretches nor trembles as a drop does.
        let nap = smooth(0.95, 0.45, main.squash.x);
        let squash = main.squash.x * (1.0 + main.at[1].v * 0.11 * (1.0 - nap) + self.jelly.x * 0.9);
        let lean = self.lean.map(|s| s.x);
        let at = [
            x + lean[0] * up,
            y + 0.045 * (t * 1.15).sin() * up * b + lean[1] * up,
            0.0,
        ];
        let mut balls = vec![Ball {
            at,
            radius: main.r.x,
            squash: squash.clamp(0.30, 1.40),
            ssw: 0.0,
            sleep: main.sleep.x.clamp(0.0, 1.0),
        }];
        // The second drop goes a little around the first.
        let orbit = (1.0 - twin) * b * 0.16 * (t * 0.55).sin();
        let [x, y, z] = made.place();
        let beside = [
            x + lean[0] * 1.5 + orbit * 0.5,
            y + 0.05 * (t * 1.5 + 1.0).sin() * b,
            z + orbit * 2.2,
        ];
        let squash = 1.0 + made.at[1].v * 0.08 + self.jelly.x * 0.4;
        balls.push(Ball {
            at: beside,
            radius: made.r.x,
            squash: squash.clamp(0.75, 1.3),
            ssw: 1.0,
            sleep: made.sleep.x.clamp(0.0, 1.0),
        });
        for (i, bead) in self.beads.iter().enumerate() {
            let [x, y, z] = bead.place();
            let squash = bead.squash.x + bead.at[1].v * 0.06;
            balls.push(Ball {
                at: [x, y + self.bob(i), z],
                radius: bead.r.x,
                squash: squash.clamp(0.6, 1.3),
                ssw: 0.0,
                sleep: bead.sleep.x.clamp(0.0, 1.0),
            });
        }
        let gap = (0..3)
            .map(|i| (beside[i] - at[i]).powi(2))
            .sum::<f32>()
            .sqrt()
            - main.r.x
            - made.r.x;
        // Near enough they hold hands; once apart, they let go for good.
        let near = if gap > 0.06 {
            (0.9 * gap).min(0.12)
        } else {
            mix(0.42, 0.054, smooth(-0.14, 0.06, gap))
        };
        let near = near.max(0.30 * twin);
        let wet = mix(0.85, 0.24, smooth(-0.10, 0.42, self.bottom()));
        balls.retain(|ball| ball.radius > 0.02);
        balls.truncate(MAX_BALLS);
        let [x, y, z] = self.bubble.place();
        Pool {
            balls,
            fuse: mix(near, 0.10, apart),
            sink: mix(mix(wet, 0.13, nap), self.pull, apart),
            rings: self.rings.clone(),
            bubble: (
                [x, y + 0.06 * (t * 1.3).sin() * b, z],
                self.bubble.r.x.max(0.0),
            ),
            sleep: main.sleep.x.clamp(0.0, 1.0),
            camera: self.eye(),
        }
    }

    fn eye(&self) -> Camera {
        let [x, y, scale] = self.camera.map(|s| s.x);
        Camera {
            at: Point::new(x, y),
            scale,
        }
    }

    /// The digits bob one after the other.
    fn bob(&self, index: usize) -> f32 {
        if matches!(self.goal.pose, Pose::Code(_)) {
            0.035 * (self.time * 1.4 + index as f32 * 0.9).sin() * self.breath.x
        } else {
            0.0
        }
    }
}

impl Liquid for Perla {
    fn set(&mut self, layout: Layout, goal: Goal) {
        let resized = layout != self.layout;
        let before = self.goal.sample.map(|s| s.mode);
        self.layout = layout;
        self.goal = goal;
        self.aim();
        let mode = self.goal.sample.map(|s| s.mode);
        if let Some(mode) = mode.filter(|_| before.is_some() && before != mode) {
            self.change(mode);
        }
        if resized {
            // Go along with the window, do not fly there.
            self.camera.iter_mut().for_each(Spring::snap);
        }
    }

    fn step(&mut self, dt: f32, awake: bool) -> bool {
        let calm = self.goal.calm;
        self.breath.target = f32::from(u8::from(awake && !calm));
        self.breath.run(dt, true, 0.002);
        self.time += dt * self.breath.x;
        let mut moving = false;
        for spring in &mut self.camera {
            moving |= spring.run(dt, calm, 0.04);
        }
        for body in [&mut self.main, &mut self.made, &mut self.bubble] {
            moving |= body.run(dt, calm);
        }
        for body in &mut self.beads {
            moving |= body.run(dt, calm);
        }
        if !matches!(self.goal.pose, Pose::Code(_)) && self.beads.iter().all(|b| b.r.x <= 0.02) {
            self.digits.clear();
        }
        for spring in [&mut self.twin, &mut self.apart, &mut self.jelly] {
            moving |= spring.run(dt, calm, 0.001);
        }
        for spring in &mut self.lean {
            moving |= spring.run(dt, calm, 0.0004);
        }
        for ring in &mut self.rings {
            ring.age += dt;
        }
        self.rings.retain(|ring| ring.age < RING);
        self.splash();
        // Waiting, it calls; playing, it only breathes.
        let every = match self.goal.pose {
            Pose::Waiting { .. } => Some((1.5, 0.75)),
            Pose::Playing { .. } => Some((5.0, 0.35)),
            _ => None,
        };
        self.pulse += dt;
        if let Some((_, strength)) = every.filter(|(every, _)| self.pulse > *every) {
            self.pulse = 0.0;
            if awake {
                self.ring(strength);
            }
        }
        // A strong ring is worth every frame; the rest goes with the drifting.
        moving | self.rings.iter().any(|r| r.strength > 1.0 && r.age < 2.0)
    }

    fn drifting(&self) -> bool {
        self.breath.x > 0.0 || !self.rings.is_empty()
    }

    fn time(&self) -> f32 {
        self.time
    }

    fn settle(&mut self) {
        self.camera.iter_mut().for_each(Spring::snap);
        for body in [&mut self.main, &mut self.made, &mut self.bubble] {
            body.snap();
        }
        self.beads.iter_mut().for_each(Body::snap);
        if !matches!(self.goal.pose, Pose::Code(_)) {
            self.digits.clear();
        }
        for spring in [&mut self.twin, &mut self.apart, &mut self.jelly] {
            spring.snap();
        }
        self.lean.iter_mut().for_each(Spring::snap);
        self.rings.clear();
        self.wet = self.bottom() < 0.0;
    }

    fn pour(&self, scene: &mut Scene) {
        scene.pool = Some(self.pool());
    }

    fn write(
        &self,
        scene: &mut Scene,
        glyphs: &mut Glyphs,
        look: &Look,
        fonts: usize,
        words: &Words,
    ) {
        let pool = self.pool();
        let eye = pool.camera;
        let mut pen = Pen::new(scene, glyphs, fonts);
        let inks = &look.inks;
        // The code stays in sight on every page: it runs out in two minutes.
        for (i, ch) in self.digits.iter().enumerate() {
            let bead = &self.beads[i];
            let [x, y, z] = bead.place();
            let (at, scale) = eye.project([x, y + self.bob(i), z]);
            let shown = matches!(self.goal.pose, Pose::Code(_));
            let alpha = if shown && bead.sleep.x < 0.1 {
                smooth(0.12, 0.23, bead.r.x)
            } else {
                0.0
            };
            let size = bead.r.x * scale * 0.92;
            let digit = Type::new(Face::Title, size, size).bold().tabular();
            // A little low, clear of the window the drop reflects.
            let y = at.y + bead.r.x * scale * 0.12;
            pen.middle(&ch.to_string(), digit, at.x, y, inks.on_drop, alpha);
        }
        let Some((frames, _)) = self.frames() else {
            return;
        };
        let over = smooth(0.2, 0.6, self.main.at[1].x - 0.3);
        let number = |size: f32| Type::new(Face::Title, size, size).bold();
        let word = Type::new(Face::Text, 15.0, 22.0).bold();
        // The number goes inside the drop, and what it counts too if it fits; under it if not.
        // `down` leaves the window it reflects alone.
        let mut count = |([x, y, z], r): ([f32; 3], f32), n: u32, what: &str, inside, down: f32| {
            let (at, scale) = eye.project([x, y, z]);
            let r = r * scale;
            let alpha = smooth(14.0, 24.0, r) * over;
            // One or the other: a drop may stay at any size.
            let room = if r > 66.0 { 1.0 } else { 0.0 };
            let size = (r * 0.36).clamp(34.0, 62.0);
            let (x, y) = (at.x + down * 0.3, at.y + down);
            let digits = n.to_string();
            pen.middle(&digits, number(size), x, y - 11.0, inside, alpha * room);
            let under = y + size * 0.36 + 11.0;
            pen.centered(what, word, x, under, inside, alpha * room);
            let alpha = alpha * (1.0 - room);
            let (x, y) = (at.x + r * 0.06, at.y + r * 0.14);
            pen.middle(&digits, number(r * 0.74), x, y, inside, alpha);
            pen.centered(what, BODY, at.x, at.y + r + 26.0, inks.ink, alpha);
        };
        let twin = self.twin.x.clamp(0.0, 1.0);
        let mut balls = pool.balls.iter();
        if let Some(main) = balls
            .clone()
            .next()
            .filter(|b| self.main.r.x > 0.02 && b.ssw == 0.0)
        {
            count(
                (main.at, main.radius),
                frames.game,
                words.game,
                inks.on_drop,
                20.0 - 14.0 * twin,
            );
        }
        if let Some(made) = balls.find(|b| b.ssw == 1.0) {
            // One on its way back into the big drop has nothing to say.
            if self.made.r.target > 0.0 {
                let at = (made.at, made.radius);
                count(at, frames.ssw, words.ssw, inks.on_ssw, 6.0);
            }
        }
        if self.bubble.r.target > 0.0 {
            count(pool.bubble, frames.repeated, words.repeated, inks.ink, 8.0);
        }
    }

    fn poke(&mut self, at: Point) {
        let (center, scale) = self.eye().project(self.main.place());
        let (w, h) = (
            self.main.r.x * scale / self.main.squash.x.max(0.1).sqrt(),
            self.main.r.x * scale * self.main.squash.x,
        );
        let inside = ((at.x - center.x) / w.max(1.0)).hypot((at.y - center.y) / h.max(1.0)) < 1.0;
        if inside && !self.goal.calm {
            self.jelly.v += 5.5;
            self.ring(0.9);
        }
    }

    fn enter(&mut self) {
        if self.goal.calm || self.main.r.target < 0.4 || self.main.at[1].target < 1.0 {
            return;
        }
        // Out of the water.
        self.main.at[1].x = 0.14;
        self.main.squash.x = 0.5;
        for body in [&mut self.made, &mut self.bubble] {
            body.r.x = 0.0;
        }
        self.wet = true;
    }
}

fn mix(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::liquid::{Sample, DESIGN};
    use crate::model::{Design, Ssw};

    fn goal(page: Page, pose: Pose) -> Goal {
        Goal {
            page,
            pose,
            ssw: Some(Ssw::Auto),
            sample: None,
            hot: None,
            pointer: None,
            calm: false,
        }
    }

    fn playing(game: u32, ssw: u32, repeated: u32) -> Pose {
        Pose::Playing {
            frames: Frames {
                game,
                ssw,
                repeated,
            },
            aside: false,
        }
    }

    fn layout() -> Layout {
        Layout::new(Design::Perla, DESIGN)
    }

    fn run(perla: &mut Perla, limit: f32) {
        let mut time = 0.0;
        while perla.step(1.0 / 60.0, false) {
            time += 1.0 / 60.0;
            assert!(time < limit, "still moving after {limit} s");
        }
    }

    #[test]
    fn it_rises_out_of_the_water_when_started_and_falls_back_when_stopped() {
        let mut perla = Perla::new(layout(), goal(Page::State, Pose::Asleep));
        assert!(perla.wet && perla.bottom() < 0.0);
        perla.set(layout(), goal(Page::State, Pose::Rising));
        let mut highest = 0.0_f32;
        let mut rings = 0;
        for _ in 0..120 {
            perla.step(1.0 / 60.0, true);
            highest = highest.max(perla.main.at[1].x);
            rings = rings.max(perla.rings.len());
        }
        assert!(highest > HIGH + 0.1, "it overshoots: {highest}");
        assert!(rings > 0 && !perla.wet);
        perla.set(layout(), goal(Page::State, Pose::Asleep));
        run(&mut perla, 8.0);
        assert!(perla.wet && perla.main.squash.x < 0.4);
    }

    #[test]
    fn the_volume_of_the_drops_is_the_share_of_the_frames() {
        let at = |pose| Perla::new(layout(), goal(Page::State, pose));
        let half = at(playing(36, 36, 0));
        assert_eq!(half.main.r.x, half.made.r.x);
        assert!(half.twin.x == 1.0 && half.pool().fuse >= 0.3);
        let auto = at(playing(70, 2, 0));
        assert!((auto.main.r.x.powi(3) - 70.0 / 72.0).abs() < 0.001);
        assert!((auto.made.r.x.powi(3) - 2.0 / 72.0).abs() < 0.001);
        assert_eq!(auto.bubble.r.x, 0.0);
        let off = at(playing(70, 0, 2));
        assert!(off.made.r.x == 0.0 && off.bubble.r.x > 0.25);
    }

    fn explaining(mode: Ssw, game: u32, ssw: u32, repeated: u32) -> Goal {
        let frames = Frames {
            game,
            ssw,
            repeated,
        };
        Goal {
            ssw: Some(mode),
            sample: Some(Sample {
                mode,
                frames,
                real: false,
            }),
            ..goal(Page::Options, Pose::Waiting { aside: false })
        }
    }

    #[test]
    fn each_ssw_mode_has_its_drops_and_they_come_out_of_the_big_one() {
        let mut perla = Perla::new(layout(), explaining(Ssw::Off, 70, 0, 2));
        assert!(perla.made.r.x == 0.0 && perla.bubble.r.x > 0.25);
        perla.set(layout(), explaining(Ssw::Half, 36, 36, 0));
        assert!(perla.rings.len() == 2 && perla.jelly.v != 0.0, "it is felt");
        let inside = |b: &Body| b.at[0].x < perla.main.r.x;
        assert!(inside(&perla.made), "it buds");
        run(&mut perla, 8.0);
        assert!(perla.main.r.x == perla.made.r.x && perla.twin.x == 1.0);
        assert_eq!(perla.bubble.r.x, 0.0);
        perla.set(layout(), explaining(Ssw::Auto, 70, 2, 0));
        run(&mut perla, 8.0);
        assert!(perla.main.r.x > 0.98 && perla.made.r.x < 0.35 && perla.twin.x == 0.0);
        // The same mode with other counts is not a change.
        perla.rings.clear();
        perla.set(layout(), explaining(Ssw::Auto, 72, 0, 0));
        assert!(perla.rings.is_empty() && perla.jelly.v == 0.0);
        run(&mut perla, 8.0);
        assert_eq!(perla.made.r.x, LEAST_SAMPLE, "there with nothing to do");
    }

    #[test]
    fn beside_the_options_the_drops_stay_out_of_them() {
        for size in [DESIGN, (1100.0, 1228.0), (2400.0, 720.0)] {
            let layout = Layout::new(Design::Perla, size);
            for mode in Ssw::ALL {
                for (game, ssw, repeated) in [
                    (72, 0, 0),
                    (36, 36, 0),
                    (56, 16, 0),
                    (58, 10, 4),
                    (36, 0, 36),
                    (30, 30, 12),
                ] {
                    let perla = Perla::new(layout, explaining(mode, game, ssw, repeated));
                    let pool = perla.pool();
                    let mut round: Vec<_> = pool.balls.iter().map(|b| (b.at, b.radius)).collect();
                    round.push(pool.bubble);
                    for (at, r) in round.into_iter().filter(|(_, r)| *r > 0.0) {
                        let (c, scale) = pool.camera.project(at);
                        let what = format!("{size:?} {mode:?} {game}+{ssw}+{repeated}");
                        assert!(c.x + r * scale < layout.body.x - 8.0, "{what}: on the page");
                        assert!(c.x - r * scale > layout.frame.x + 16.0, "{what}: outside");
                        assert!(c.y - r * scale > 150.0, "{what}: over the state");
                        assert!(at[1] - r > 0.05, "{what}: in the water");
                    }
                }
            }
        }
    }

    #[test]
    fn the_drops_keep_to_their_side_whatever_the_frames() {
        for size in [DESIGN, (1100.0, 1228.0), (1240.0, 720.0), (2400.0, 720.0)] {
            let layout = Layout::new(Design::Perla, size);
            for (game, ssw, repeated) in [
                (72, 0, 0),
                (70, 2, 0),
                (70, 0, 2),
                (58, 14, 0),
                (36, 36, 0),
                (30, 36, 6),
                (58, 10, 4),
                (20, 0, 52),
                (0, 0, 90),
            ] {
                for aside in [false, true] {
                    let mut pose = playing(game, ssw, repeated);
                    if let Pose::Playing { aside: a, .. } = &mut pose {
                        *a = aside;
                    }
                    let perla = Perla::new(layout, goal(Page::State, pose));
                    let pool = perla.pool();
                    let mut round: Vec<_> = pool.balls.iter().map(|b| (b.at, b.radius)).collect();
                    round.push(pool.bubble);
                    for (at, r) in round.into_iter().filter(|(_, r)| *r > 0.0) {
                        let (c, scale) = pool.camera.project(at);
                        let what = format!("{size:?} {game}+{ssw}+{repeated} {aside}");
                        // The sentence of the state page ends at 480 or, with a command, 510.
                        let text = layout.frame.x + if aside { 510.0 } else { 480.0 };
                        assert!(
                            c.x - r * scale > text,
                            "{what}: over the text {}",
                            c.x - r * scale
                        );
                        assert!(c.x + r * scale < size.0 - 16.0, "{what}: out at the right");
                        assert!(c.y - r * scale > 70.0, "{what}: over the navigation");
                        assert!(at[1] - r > 0.05, "{what}: in the water");
                    }
                }
            }
        }
    }

    #[test]
    fn the_code_comes_in_one_drop_per_digit_and_leaves() {
        let mut perla = Perla::new(layout(), goal(Page::State, Pose::Waiting { aside: false }));
        perla.set(layout(), goal(Page::State, Pose::Code("4821".into())));
        run(&mut perla, 8.0);
        let drops = |p: &Perla| p.beads.iter().filter(|b| b.r.x == DIGIT.0).count();
        assert_eq!((drops(&perla), perla.main.r.x), (4, 0.0));
        perla.set(layout(), goal(Page::State, playing(72, 0, 0)));
        run(&mut perla, 8.0);
        assert!(perla.beads.iter().all(|b| b.r.x == 0.0) && perla.main.r.x == 1.0);
    }

    #[test]
    fn a_poke_makes_it_tremble_and_only_on_the_drop() {
        let mut perla = Perla::new(layout(), goal(Page::State, Pose::Waiting { aside: false }));
        perla.poke(Point::new(100.0, 300.0));
        assert!(perla.rings.is_empty() && perla.jelly.v == 0.0);
        perla.poke(Point::new(724.0, 310.0));
        assert!(perla.rings.len() == 1 && perla.jelly.v > 0.0);
        run(&mut perla, 6.0);
    }

    #[test]
    fn it_rests_when_nobody_looks_and_with_reduced_motion() {
        let mut perla = Perla::new(layout(), goal(Page::State, Pose::Waiting { aside: false }));
        for _ in 0..200 {
            perla.step(1.0 / 60.0, true);
        }
        assert!(perla.drifting() && !perla.rings.is_empty());
        for _ in 0..600 {
            perla.step(1.0 / 60.0, false);
        }
        assert!(!perla.drifting());
        let before = perla.pool();
        perla.step(1.0 / 60.0, false);
        assert_eq!(perla.pool(), before, "still means equal");
        let mut calm = goal(Page::State, Pose::Asleep);
        calm.calm = true;
        let mut perla = Perla::new(layout(), calm.clone());
        calm.pose = Pose::Waiting { aside: false };
        perla.set(layout(), calm);
        for _ in 0..200 {
            perla.step(1.0 / 60.0, true);
        }
        assert!(!perla.drifting() && perla.rings.is_empty());
    }
}
