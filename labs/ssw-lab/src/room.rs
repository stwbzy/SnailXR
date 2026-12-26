//! Synthetic 3D rooms (SSW-16): planes at real distances seen by two eyes, so
//! that moving the head or the game camera produces **parallax**. The flat
//! scenes of [`crate::scenes`] live in world angles and cannot show what SSW
//! does to a static world when the head translates.
//!
//! The geometry is known exactly, so besides images these sequences answer
//! [`Sequence::true_point`]: where every point should land.

use snail_ssw::testscene::Rng;
use snail_ssw::{EyeIntrinsics, Plane, Quat};

use crate::scenes::{default_eye, FRAME_NS};
use crate::sequence::{FrameMeta, LabError, Sequence, TruePoint};

/// Distance between the eyes, metres.
pub const IPD_M: f32 = 0.064;
/// Stored size the rooms are meant for (1280×1440 encoded): thin lines vanish
/// in smaller eyes.
pub const ROOM_SIZE: (usize, usize) = (640, 720);

/// Samples per pixel and axis.
const SUPERSAMPLE: usize = 3;
/// From the neck to the point between the eyes (up, forward), metres.
const NECK: [f32; 2] = [0.07, 0.10];

type V3 = [f32; 3];

fn add(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] + b[i])
}

fn sub(a: V3, b: V3) -> V3 {
    std::array::from_fn(|i| a[i] - b[i])
}

fn scale(a: V3, s: f32) -> V3 {
    a.map(|v| v * s)
}

fn dot(a: V3, b: V3) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn cross(a: V3, b: V3) -> V3 {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn yaw(angle: f32) -> Quat {
    Quat::from_axis_angle([0.0, 1.0, 0.0], angle)
}

/// How a surface is painted; coordinates are metres on the surface.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Paint {
    /// Light plaster with a grid of thin dark joints.
    Wall,
    /// Plain plaster: next to nothing to match.
    Plain,
    /// Wooden planks.
    Floor,
    /// Dark menu with small light glyphs.
    Text,
    /// White column with dark vertical lines.
    Column,
    /// Busy texture, for what moves.
    Cloth,
}

/// A rectangle `origin + u·a + v·b`, `0 ≤ a < size[0]`, `0 ≤ b < size[1]`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Surface {
    origin: V3,
    u: V3,
    v: V3,
    size: [f32; 2],
    paint: Paint,
    swing: Option<Swing>,
}

/// Motion of a surface.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Swing {
    /// Amplitude in metres and frequency in Hz.
    Sine(V3, f32),
    /// At constant speed to one side for the first third of every period, back
    /// for the second and still for the last: it stops and turns at once.
    /// Metres of one trip and seconds of the period.
    Jerk(V3, f32),
}

impl Swing {
    fn at(self, t: f32) -> V3 {
        match self {
            Self::Sine(amplitude, hz) => scale(amplitude, (std::f32::consts::TAU * hz * t).sin()),
            Self::Jerk(trip, period) => {
                let third = (t / period).fract() * 3.0;
                let gone = if third < 1.0 {
                    third
                } else {
                    (2.0 - third).max(0.0)
                };
                scale(trip, gone)
            }
        }
    }
}

impl Surface {
    fn offset(&self, t: f32) -> V3 {
        self.swing.map_or([0.0; 3], |swing| swing.at(t))
    }
}

/// Head and game-camera motion of a room.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Motion {
    /// Nothing moves.
    Still,
    /// Head swaying sideways, up to 0.13 m/s.
    Sway,
    /// Head moving up and down and back and forth.
    Bob,
    /// Head turning at 60°/s about the neck, which also translates the eyes.
    NeckYaw,
    /// Still head, game camera walking forward at 2 m/s.
    Stick,
    /// Still head, game camera turning at 90°/s.
    SmoothTurn,
}

/// Description of a room sequence.
#[derive(Clone, Debug, PartialEq)]
pub struct RoomSpec {
    /// Name used on the command line.
    pub name: &'static str,
    /// One-line description.
    pub about: &'static str,
    /// Camera motion.
    pub motion: Motion,
    /// Walls without joints.
    pub plain: bool,
    /// A hand-sized and a person-sized object move in front of the world.
    pub objects: bool,
    /// The hand holds a menu wider than itself.
    pub holds_menu: bool,
    hand: Hand,
}

/// The hand of a room and the controller that carries it.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Hand {
    /// Slow, as big as the ones of [`RoomSpec::objects`].
    Slow,
    /// Alone in front of the world, moving like this.
    Alone(Swing),
    /// The controller moves like this and the hand of the avatar ignores it.
    Ignores(Swing),
}

const SLOW: Swing = Swing::Sine([0.25, 0.08, 0.0], 0.6);
/// Corner of the hand at rest.
const HAND_AT: V3 = [0.1, -0.25, -0.55];
const HAND_SIZE: [f32; 2] = [0.10, 0.16];

/// Every built-in room.
pub fn rooms() -> Vec<RoomSpec> {
    let room = |name, about, motion| RoomSpec {
        name,
        about,
        motion,
        plain: false,
        objects: false,
        holds_menu: false,
        hand: Hand::Slow,
    };
    vec![
        room(
            "room-still",
            "nothing moves: no method may move anything",
            Motion::Still,
        ),
        room("room-sway", "head swaying sideways", Motion::Sway),
        room("room-bob", "head going up/down and back/forth", Motion::Bob),
        room(
            "room-neck-yaw",
            "head turning 60°/s about the neck",
            Motion::NeckYaw,
        ),
        room(
            "room-stick",
            "walking at 2 m/s with the stick",
            Motion::Stick,
        ),
        room(
            "room-smooth-turn",
            "turning at 90°/s with the stick",
            Motion::SmoothTurn,
        ),
        RoomSpec {
            objects: true,
            ..room(
                "room-hand",
                "swaying head; a hand and an avatar move over a menu and the walls",
                Motion::Sway,
            )
        },
        RoomSpec {
            hand: Hand::Alone(Swing::Sine([0.2, 0.06, 0.0], 1.5)),
            ..room(
                "room-hand-wave",
                "a hand waving at up to 1.9 m/s",
                Motion::Sway,
            )
        },
        RoomSpec {
            hand: Hand::Alone(Swing::Jerk([0.2, 0.05, 0.0], 0.6)),
            ..room(
                "room-hand-jerk",
                "a hand at 1 m/s that stops and turns at once",
                Motion::Sway,
            )
        },
        RoomSpec {
            hand: Hand::Alone(Swing::Sine([0.25, 0.1, 0.0], 2.5)),
            ..room(
                "room-hand-fast",
                "a hand shaking at up to 4 m/s",
                Motion::Sway,
            )
        },
        RoomSpec {
            hand: Hand::Ignores(Swing::Jerk([0.2, 0.05, 0.0], 0.6)),
            ..room(
                "room-hand-loose",
                "the controller moves and the hand of the avatar does not",
                Motion::Sway,
            )
        },
        RoomSpec {
            holds_menu: true,
            hand: Hand::Alone(Swing::Sine([0.12, 0.05, 0.0], 0.8)),
            ..room(
                "room-menu-wave",
                "a hand that holds a menu and sways it at up to 0.65 m/s",
                Motion::Sway,
            )
        },
        RoomSpec {
            holds_menu: true,
            hand: Hand::Alone(Swing::Jerk([0.15, 0.04, 0.0], 0.6)),
            ..room(
                "room-menu-jerk",
                "a hand that holds a menu, stops and turns at once",
                Motion::Sway,
            )
        },
        RoomSpec {
            plain: true,
            ..room(
                "room-flat",
                "swaying head in a room with bare walls",
                Motion::Sway,
            )
        },
    ]
}

fn surfaces(spec: &RoomSpec) -> Vec<Surface> {
    const X: V3 = [1.0, 0.0, 0.0];
    const Y: V3 = [0.0, 1.0, 0.0];
    const IN: V3 = [0.0, 0.0, -1.0];
    let wall = if spec.plain {
        Paint::Plain
    } else {
        Paint::Wall
    };
    let s = |origin, u, v, size, paint| Surface {
        origin,
        u,
        v,
        size,
        paint,
        swing: None,
    };
    let mut list = vec![
        s([-3.0, -1.5, -4.0], X, Y, [6.0, 4.0], wall),
        s([-3.0, -1.5, 2.0], X, IN, [6.0, 6.0], Paint::Floor),
        s([-3.0, -1.5, 2.0], IN, Y, [6.0, 4.0], wall),
        s([3.0, -1.5, 2.0], IN, Y, [6.0, 4.0], wall),
        s([-3.0, 2.5, 2.0], X, IN, [6.0, 6.0], wall),
        s([-3.0, -1.5, 2.0], X, Y, [6.0, 4.0], wall),
        s([-0.2, -0.35, -1.2], X, Y, [0.9, 0.6], Paint::Text),
        s([-1.3, -1.5, -2.2], X, Y, [0.3, 4.0], Paint::Column),
    ];
    if spec.objects {
        list.push(Surface {
            swing: Some(SLOW),
            ..s(HAND_AT, X, Y, HAND_SIZE, Paint::Cloth)
        });
        list.push(Surface {
            swing: Some(Swing::Sine([0.5, 0.0, 0.0], 0.4)),
            ..s([0.9, -1.5, -2.6], X, Y, [0.45, 1.7], Paint::Cloth)
        });
    }
    let alone = match spec.hand {
        Hand::Slow => return list,
        Hand::Alone(swing) => Some(swing),
        Hand::Ignores(_) => None,
    };
    list.push(Surface {
        swing: alone,
        ..s(HAND_AT, X, Y, HAND_SIZE, Paint::Cloth)
    });
    if spec.holds_menu {
        // Up and to the left of the hand, like the ones games put there.
        let at = add(HAND_AT, [-0.30, 0.04, -0.02]);
        list.push(Surface {
            swing: alone,
            ..s(at, X, Y, [0.42, 0.28], Paint::Text)
        });
    }
    list
}

/// Right controller at time `t`: in the middle of the hand.
fn controller(spec: &RoomSpec, t: f32) -> Option<(V3, Quat)> {
    let swing = match spec.hand {
        Hand::Slow if !spec.objects => return None,
        Hand::Slow => SLOW,
        Hand::Alone(swing) | Hand::Ignores(swing) => swing,
    };
    let middle = add(HAND_AT, [HAND_SIZE[0] / 2.0, HAND_SIZE[1] / 2.0, 0.0]);
    Some((add(middle, swing.at(t)), Quat::IDENTITY))
}

/// Uniform hash of a cell, `0..1`.
fn cell(a: i64, b: i64, seed: i64) -> f32 {
    let key =
        a.wrapping_mul(73_856_093) ^ b.wrapping_mul(19_349_663) ^ seed.wrapping_mul(83_492_791);
    let mut rng = Rng::new(key as u64 | 1);
    rng.next_u64();
    rng.unit()
}

/// Bilinear value noise of unit cell size, `0..1`.
fn noise(u: f32, v: f32, seed: i64) -> f32 {
    let (a, b) = (u.floor(), v.floor());
    let (x, y) = (u - a, v - b);
    let at = |i: i64, j: i64| cell(a as i64 + i, b as i64 + j, seed);
    let top = at(0, 0) * (1.0 - x) + at(1, 0) * x;
    let bottom = at(0, 1) * (1.0 - x) + at(1, 1) * x;
    top * (1.0 - y) + bottom * y
}

/// Whether `x` is on a line of `width` repeated every `period`.
fn line(x: f32, period: f32, width: f32) -> bool {
    x.rem_euclid(period) < width
}

fn shade(paint: Paint, id: usize, u: f32, v: f32) -> f32 {
    let seed = id as i64 + 1;
    match paint {
        Paint::Wall if line(u, 0.6, 0.015) || line(v, 0.8, 0.015) => 70.0,
        Paint::Wall | Paint::Plain => {
            150.0 + 4.0 * seed as f32 + 8.0 * noise(u * 3.0, v * 3.0, seed)
        }
        Paint::Floor => {
            let plank = (u / 0.15).floor() as i64;
            if line(u, 0.15, 0.008) || line(v + cell(plank, 1, seed), 1.2, 0.008) {
                30.0
            } else {
                85.0 + 30.0 * cell(plank, 0, seed) + 14.0 * noise(u * 40.0, v * 3.0, seed)
            }
        }
        Paint::Text => {
            let (col, row) = ((u / 0.016).floor(), (v / 0.032).floor());
            let gx = ((u - col * 0.016) / 0.004) as i64;
            let gy = ((v - row * 0.032) / 0.005) as i64;
            let margin = !(0.04..0.86).contains(&u) || !(0.04..0.56).contains(&v);
            let ink = cell(col as i64 * 5 + gx, row as i64 * 7 + gy, 9) > 0.5;
            if margin || gx >= 3 || gy >= 5 || !ink {
                28.0
            } else {
                230.0
            }
        }
        Paint::Column if line(u, 0.1, 0.012) => 60.0,
        Paint::Column => 200.0 + 6.0 * noise(u * 5.0, v * 5.0, seed),
        Paint::Cloth => 30.0 + 190.0 * noise(u * 60.0, v * 60.0, seed),
    }
}

/// Camera of one frame: the game's view and the tracked head behind it.
#[derive(Clone, Copy, Debug)]
struct Camera {
    /// Where the game really draws from.
    position: V3,
    orientation: Quat,
    /// Yaw the game adds to the tracked orientation (smooth turning).
    turn: Quat,
    tracked_position: V3,
    tracked_orientation: Quat,
}

fn camera(motion: Motion, t: f32) -> Camera {
    let wave = |amplitude: f32, hz: f32| amplitude * (std::f32::consts::TAU * hz * t).sin();
    let mut tracked_position = [0.0; 3];
    let mut tracked_orientation = Quat::IDENTITY;
    let mut turn = Quat::IDENTITY;
    let mut walked = [0.0; 3];
    match motion {
        Motion::Still => {}
        Motion::Sway => tracked_position = [wave(0.04, 0.5), 0.0, 0.0],
        Motion::Bob => tracked_position = [0.0, wave(0.03, 0.7), wave(0.02, 0.5)],
        Motion::NeckYaw => {
            // Starts to the side and crosses the center of the room.
            tracked_orientation = yaw((60.0 * t - 6.0).to_radians());
            let eyes = [0.0, NECK[0], -NECK[1]];
            tracked_position = sub(tracked_orientation.rotate(eyes), eyes);
        }
        Motion::Stick => walked = [0.3 * t, 0.0, 0.6 - 2.0 * t],
        Motion::SmoothTurn => turn = yaw((90.0 * t - 9.0).to_radians()),
    }
    Camera {
        position: add(walked, turn.rotate(tracked_position)),
        orientation: turn * tracked_orientation,
        turn,
        tracked_position,
        tracked_orientation,
    }
}

#[derive(Clone, Copy)]
struct Hit {
    surface: usize,
    point: V3,
    uv: [f32; 2],
}

/// A [`RoomSpec`] rendered on demand.
#[derive(Clone, Debug)]
pub struct RoomSequence {
    spec: RoomSpec,
    surfaces: Vec<Surface>,
    eyes: Vec<EyeIntrinsics>,
    frames: Vec<FrameMeta>,
}

impl RoomSequence {
    /// Sequence of `frames` full-rate frames with `eyes` (1 or 2) eyes of
    /// `width × height` stored pixels (½-res luma: `plane_scale` 2).
    pub fn new(
        spec: RoomSpec,
        eyes: usize,
        width: usize,
        height: usize,
        frames: usize,
    ) -> Result<Self, LabError> {
        if !(1..=2).contains(&eyes) || width < 16 || height < 16 || frames < 3 {
            return Err(LabError::Usage(
                "rooms need 1–2 eyes, at least 16×16 px and 3 frames".into(),
            ));
        }
        let frames = (0..frames)
            .map(|i| {
                let c = camera(spec.motion, seconds(i));
                FrameMeta {
                    frame_id: i as u64 + 1,
                    render_ns: 1_000_000_000 + i as u64 * FRAME_NS,
                    config_revision: 1,
                    reference_space_generation: 1,
                    position: c.tracked_position,
                    orientation: c.tracked_orientation,
                    hands: [None, controller(&spec, seconds(i))],
                }
            })
            .collect();
        Ok(Self {
            surfaces: surfaces(&spec),
            spec,
            eyes: (0..eyes).map(|e| default_eye(e, width, height)).collect(),
            frames,
        })
    }

    /// The room description.
    pub const fn spec(&self) -> &RoomSpec {
        &self.spec
    }

    fn eye_position(&self, c: &Camera, eye: usize) -> V3 {
        let x = match (self.eyes.len(), eye) {
            (1, _) => 0.0,
            (_, 0) => -IPD_M / 2.0,
            _ => IPD_M / 2.0,
        };
        add(c.position, c.orientation.rotate([x, 0.0, 0.0]))
    }

    /// Nearest surface at time `t` along `direction` from `from`.
    fn trace(&self, t: f32, from: V3, direction: V3) -> Option<Hit> {
        let mut best: Option<(f32, Hit)> = None;
        for (surface, s) in self.surfaces.iter().enumerate() {
            let normal = cross(s.u, s.v);
            let slope = dot(direction, normal);
            if slope.abs() < 1e-6 {
                continue;
            }
            let origin = add(s.origin, s.offset(t));
            let distance = dot(sub(origin, from), normal) / slope;
            if distance <= 0.01 || best.is_some_and(|(d, _)| distance >= d) {
                continue;
            }
            let point = add(from, scale(direction, distance));
            let on = sub(point, origin);
            let uv = [dot(on, s.u), dot(on, s.v)];
            if (0.0..s.size[0]).contains(&uv[0]) && (0.0..s.size[1]).contains(&uv[1]) {
                best = Some((distance, Hit { surface, point, uv }));
            }
        }
        best.map(|(_, hit)| hit)
    }

    /// What `eye` sees at stored pixel `at` of frame `index`.
    fn look(&self, index: usize, eye: usize, at: [f32; 2]) -> Option<Hit> {
        let t = seconds(index);
        let c = camera(self.spec.motion, t);
        let direction = c.orientation.rotate(self.eyes[eye].ray(at[0], at[1]));
        self.trace(t, self.eye_position(&c, eye), direction)
    }

    fn render_row(&self, index: usize, eye: usize, y: usize, row: &mut [u8]) {
        let t = seconds(index);
        let c = camera(self.spec.motion, t);
        let from = self.eye_position(&c, eye);
        let mut rng = Rng::new(((index * 2 + eye) * 100_003 + y + 1) as u64);
        let n = SUPERSAMPLE as f32;
        for (x, out) in row.iter_mut().enumerate() {
            let mut sum = 0.0;
            for s in 0..SUPERSAMPLE * SUPERSAMPLE {
                let at = [
                    x as f32 + ((s % SUPERSAMPLE) as f32 + 0.5) / n,
                    y as f32 + ((s / SUPERSAMPLE) as f32 + 0.5) / n,
                ];
                let direction = c.orientation.rotate(self.eyes[eye].ray(at[0], at[1]));
                sum += self.trace(t, from, direction).map_or(0.0, |hit| {
                    let paint = self.surfaces[hit.surface].paint;
                    shade(paint, hit.surface, hit.uv[0], hit.uv[1])
                });
            }
            // Triangular ±2 levels: no game image is noise-free.
            let grain = 2.0 * (rng.unit() + rng.unit() - 1.0);
            *out = (sum / (n * n) + grain).round().clamp(0.0, 255.0) as u8;
        }
    }

    /// Bytes under `key` from the directory in `SSW_LAB_CACHE`, or `make` them
    /// (and keep them there). Rooms take far longer to draw than to score, so
    /// parameter sweeps reuse them; empty the directory after changing a room.
    fn cached(&self, key: &str, make: impl FnOnce() -> Vec<u8>) -> Vec<u8> {
        let Some(dir) = std::env::var_os("SSW_LAB_CACHE") else {
            return make();
        };
        let k = &self.eyes[0];
        let file = std::path::Path::new(&dir).join(format!(
            "{}-{}x{}x{}-{key}",
            self.spec.name,
            self.eyes.len(),
            k.width,
            k.height
        ));
        match std::fs::read(&file) {
            Ok(bytes) if bytes.len() == k.width * k.height => bytes,
            _ => {
                let bytes = make();
                // Best effort: without the file the next run draws it again.
                let part = file.with_extension(std::process::id().to_string());
                if std::fs::write(&part, &bytes).is_ok() {
                    let _ = std::fs::rename(&part, &file);
                }
                bytes
            }
        }
    }

    fn render_eye(&self, index: usize, eye: usize) -> Plane {
        let (width, height) = (self.eyes[eye].width, self.eyes[eye].height);
        let data = self.cached(&format!("{index}-{eye}"), || self.draw_eye(index, eye));
        Plane::from_vec(width, height, data).expect("nonempty")
    }

    fn draw_eye(&self, index: usize, eye: usize) -> Vec<u8> {
        let (width, height) = (self.eyes[eye].width, self.eyes[eye].height);
        let mut data = vec![0u8; width * height];
        let threads = std::thread::available_parallelism().map_or(1, usize::from);
        let rows = height.div_ceil(threads);
        std::thread::scope(|scope| {
            for (band, chunk) in data.chunks_mut(width * rows).enumerate() {
                scope.spawn(move || {
                    for (y, row) in chunk.chunks_mut(width).enumerate() {
                        self.render_row(index, eye, band * rows + y, row);
                    }
                });
            }
        });
        data
    }
}

fn seconds(index: usize) -> f32 {
    (index as f64 * FRAME_NS as f64 * 1e-9) as f32
}

impl Sequence for RoomSequence {
    fn name(&self) -> &str {
        self.spec.name
    }

    fn plane_scale(&self) -> u8 {
        2
    }

    fn eyes(&self) -> &[EyeIntrinsics] {
        &self.eyes
    }

    fn frames(&self) -> &[FrameMeta] {
        &self.frames
    }

    fn load(&self, index: usize) -> Result<Vec<Plane>, LabError> {
        Ok((0..self.eyes.len())
            .map(|eye| self.render_eye(index, eye))
            .collect())
    }

    fn ipd_m(&self) -> Option<f32> {
        (self.eyes.len() == 2).then_some(IPD_M)
    }

    fn true_point(
        &self,
        shown: usize,
        index: usize,
        eye: usize,
        at: [f32; 2],
    ) -> Option<TruePoint> {
        let hit = self.look(shown, eye, at)?;
        let surface = &self.surfaces[hit.surface];
        let (t0, t1) = (seconds(shown), seconds(index));
        let from = camera(self.spec.motion, t0);
        let to = camera(self.spec.motion, t1);
        let point = add(hit.point, sub(surface.offset(t1), surface.offset(t0)));
        // The synthesis keeps the tracked orientation of `shown` (ATW applies
        // the rest of the head turn) but must include the game's own turn.
        let view = (to.turn * from.tracked_orientation).conjugate();
        let seen = self.eyes[eye].project(view.rotate(sub(point, self.eye_position(&to, eye))))?;
        let other_eye = (self.eyes.len() == 2)
            .then(|| {
                let other = 1 - eye;
                let from_other = sub(hit.point, self.eye_position(&from, other));
                self.eyes[other].project(from.orientation.conjugate().rotate(from_other))
            })
            .flatten();
        Some(TruePoint {
            surface: hit.surface as u16,
            moving: surface.swing.is_some(),
            displacement: [seen[0] - at[0], seen[1] - at[1]],
            other_eye,
        })
    }

    fn static_text(&self, shown: usize, index: usize) -> Option<Vec<Vec<bool>>> {
        let is_text = |hit: &Hit| self.surfaces[hit.surface].paint == Paint::Text;
        let c = camera(self.spec.motion, seconds(shown));
        let view = c.orientation.conjugate();
        let mask = |eye: usize, k: &EyeIntrinsics| {
            let from = self.eye_position(&c, eye);
            (0..k.width * k.height)
                .map(|i| {
                    let at = [(i % k.width) as f32 + 0.5, (i / k.width) as f32 + 0.5];
                    let Some(hit) = self.look(index, eye, at).filter(is_text) else {
                        return false;
                    };
                    k.project(view.rotate(sub(hit.point, from)))
                        .filter(|p| {
                            (0.0..k.width as f32).contains(&p[0])
                                && (0.0..k.height as f32).contains(&p[1])
                        })
                        .and_then(|p| self.look(shown, eye, p))
                        .is_some_and(|seen| is_text(&seen))
                })
                .collect()
        };
        let eyes = self.eyes.iter().enumerate();
        let bytes = |eye: usize, k| {
            self.cached(&format!("text-{shown}-{index}-{eye}"), || {
                let mask: Vec<bool> = mask(eye, k);
                mask.into_iter().map(u8::from).collect()
            })
        };
        Some(
            eyes.map(|(eye, k)| bytes(eye, k).into_iter().map(|b| b != 0).collect())
                .collect(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn room(name: &str) -> RoomSequence {
        let spec = rooms().into_iter().find(|r| r.name == name).unwrap();
        RoomSequence::new(spec, 2, 160, 180, 8).unwrap()
    }

    /// Where `eye` sees the world point `p` when the head is at the origin.
    fn seen(seq: &RoomSequence, eye: usize, p: V3) -> [f32; 2] {
        let x = if eye == 0 { IPD_M } else { -IPD_M } / 2.0;
        seq.eyes()[eye].project([p[0] + x, p[1], p[2]]).unwrap()
    }

    const MENU: V3 = [0.25, -0.05, -1.2];

    #[test]
    fn a_still_room_never_moves_and_stereo_gives_the_distance() {
        let seq = room("room-still");
        let p = seq.true_point(2, 5, 0, seen(&seq, 0, MENU)).unwrap();
        assert!(p.displacement.iter().all(|d| d.abs() < 1e-3), "{p:?}");
        assert!(!p.moving);
        let want = seen(&seq, 1, MENU);
        let other = p.other_eye.unwrap();
        assert!((other[0] - want[0]).abs() < 1e-2 && (other[1] - want[1]).abs() < 1e-2);
        assert_eq!(seq.ipd_m(), Some(IPD_M));
    }

    #[test]
    fn head_translation_moves_near_things_more() {
        let seq = room("room-sway");
        let k = seq.eyes()[0];
        let dx = |p| {
            let at = seen(&seq, 0, p);
            seq.true_point(2, 4, 0, at).unwrap().displacement[0]
        };
        let focal = k.width as f32 / (k.tan_right - k.tan_left);
        let step = seq.frames()[4].position[0] - seq.frames()[2].position[0];
        assert!(step > 0.001);
        assert!((dx(MENU) + focal * step / 1.2).abs() < 1e-2);
        assert!((dx([1.5, 1.5, -4.0]) + focal * step / 4.0).abs() < 1e-2);
    }

    #[test]
    fn tracked_turns_are_left_to_atw_and_game_turns_are_not() {
        let at = [60.0, 60.0];
        let seq = room("room-neck-yaw");
        let p = seq.true_point(2, 4, 0, at).unwrap();
        assert!(p.displacement[0].abs() < 0.3, "{p:?}");
        assert_ne!(seq.frames()[2].orientation, seq.frames()[4].orientation);
        // 2.5° to the left: the world moves right.
        let seq = room("room-smooth-turn");
        let p = seq.true_point(2, 4, 0, at).unwrap();
        assert!(p.displacement[0] > 2.0, "{p:?}");
        assert_eq!(seq.frames()[2].orientation, seq.frames()[4].orientation);
    }

    #[test]
    fn objects_are_flagged_and_text_is_found() {
        let seq = room("room-hand");
        let moving = (0..160 * 180)
            .filter_map(|i| {
                let at = [(i % 160) as f32 + 0.5, (i / 160) as f32 + 0.5];
                seq.true_point(2, 3, 0, at)
            })
            .filter(|p| p.moving)
            .count();
        assert!(moving > 100, "{moving}");
        let text = seq.static_text(2, 3).unwrap()[0]
            .iter()
            .filter(|&&t| t)
            .count();
        assert!(text > 200 && text < 160 * 90, "{text}");
    }
}
