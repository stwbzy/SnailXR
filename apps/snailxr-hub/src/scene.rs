//! What a frame of the window looks like, as data: the liquid, and the plates and texts laid over
//! it in order. The pages build one; the GPU (`gpu.rs`) or, without OpenGL, the CPU (`soft.rs`)
//! draws it. Everything is in design units: the window is at least 1100 × 720 of them.

use snail_ui::{Color, Point, Rect};

use crate::glyphs::Run;
use crate::look::{Inks, Matter};

/// Shapes the shader takes.
pub const MAX_DROPS: usize = 30;

/// Balls the pool's shader takes.
pub const MAX_BALLS: usize = 8;
/// Rings on the water it takes.
pub const MAX_RINGS: usize = 4;

/// How a piece of liquid feels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mood {
    /// Bright.
    Awake,
    /// Grey and still, `0..=1`.
    Asleep(f32),
    /// Hardly there: a frame that repeats the one before.
    Bubble,
}

/// One primitive of the liquid. Those of the same layer melt together.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Drop {
    /// Center.
    pub at: Point,
    /// Semi-axes along and across `axis`.
    pub radii: (f32, f32),
    /// Unit vector of the long axis.
    pub axis: Point,
    /// Corner radius of a lens (a rounded box with a screen inside); `None` for a drop.
    pub lens: Option<f32>,
    /// Width of the rounded edge; `None` = as a sphere.
    pub bevel: Option<f32>,
    /// 0 under, 1 and 2 over the lens.
    pub layer: u8,
    /// 0 = the game's liquid, 1 = the one SSW makes.
    pub ssw: f32,
    /// Its mood.
    pub mood: Mood,
}

impl Drop {
    /// A round drop on layer 0.
    pub const fn round(x: f32, y: f32, radius: f32) -> Self {
        Self {
            at: Point::new(x, y),
            radii: (radius, radius),
            axis: Point::new(1.0, 0.0),
            lens: None,
            bevel: None,
            layer: 0,
            ssw: 0.0,
            mood: Mood::Awake,
        }
    }

    /// Moved to `layer`.
    pub const fn on(self, layer: u8) -> Self {
        Self { layer, ..self }
    }

    /// Made of the SSW liquid.
    pub const fn synthetic(self) -> Self {
        Self { ssw: 1.0, ..self }
    }

    /// With this mood.
    pub const fn feeling(self, mood: Mood) -> Self {
        Self { mood, ..self }
    }
}

/// A drop of Perla, in her world: x to the right, y up from the water, z towards the viewer. The
/// big drop has radius 1 when every frame comes from the game.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ball {
    /// Center.
    pub at: [f32; 3],
    /// Radius as a sphere.
    pub radius: f32,
    /// Height over width: 1 is a sphere, less is a puddle.
    pub squash: f32,
    /// 0 = the game's liquid, 1 = the one SSW makes.
    pub ssw: f32,
    /// How grey and still it is, `0..=1`.
    pub sleep: f32,
}

/// A ring running over the water.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ring {
    /// Where it was born.
    pub x: f32,
    /// Where it was born.
    pub z: f32,
    /// Seconds ago.
    pub age: f32,
    /// Its strength.
    pub strength: f32,
}

/// From where the pool is seen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Camera {
    /// Where on the window the middle of the world is.
    pub at: Point,
    /// Design units per unit of the world.
    pub scale: f32,
}

impl Camera {
    /// How much it looks down.
    pub const TILT: f32 = 0.16;
    /// Distance to the middle of the world, which is this high over the water.
    const AWAY: f32 = 9.0;
    const HIGH: f32 = 1.15;

    /// Where a point of the world is on the window, and how many design units a unit of the world
    /// takes there. The shader does the same backwards.
    pub fn project(&self, [x, y, z]: [f32; 3]) -> (Point, f32) {
        let length = 1.0_f32.hypot(Self::TILT);
        let (down, ahead) = (-Self::TILT / length, -1.0 / length);
        let (y, z) = (y - Self::HIGH + down * Self::AWAY, z + ahead * Self::AWAY);
        let depth = y * down + z * ahead;
        let scale = self.scale * Self::AWAY / depth;
        let up = y * -ahead + z * down;
        (
            Point::new(self.at.x + x * scale, self.at.y - up * scale),
            scale,
        )
    }
}

/// The liquid of Perla: balls over still water.
#[derive(Clone, Debug, PartialEq)]
pub struct Pool {
    /// At most [`MAX_BALLS`].
    pub balls: Vec<Ball>,
    /// Distance at which balls melt together.
    pub fuse: f32,
    /// Distance at which they melt with the water.
    pub sink: f32,
    /// At most [`MAX_RINGS`].
    pub rings: Vec<Ring>,
    /// The clear bubble of the repeated frames: center and radius.
    pub bubble: ([f32; 3], f32),
    /// How asleep the water is.
    pub sleep: f32,
    /// The eye.
    pub camera: Camera,
}

impl Pool {
    /// The same in two dimensions, for what cannot march rays: reflections first.
    pub fn flat(&self) -> Vec<Drop> {
        let one = |ball: &Ball, mirrored: bool| {
            let [x, y, z] = ball.at;
            let y = if mirrored { -y } else { y };
            let (at, scale) = self.camera.project([x, y, z]);
            let wide = ball.radius * scale / ball.squash.sqrt();
            let mut drop = Drop::round(at.x, at.y, wide);
            drop.radii.1 = ball.radius * scale * ball.squash;
            drop.ssw = ball.ssw;
            if mirrored {
                drop.feeling(Mood::Bubble)
            } else {
                drop.on(1).feeling(Mood::Asleep(ball.sleep))
            }
        };
        let mut drops: Vec<Drop> = Vec::new();
        drops.extend(self.balls.iter().map(|ball| one(ball, true)));
        drops.extend(self.balls.iter().map(|ball| one(ball, false)));
        let (at, radius) = self.bubble;
        if radius > 0.01 {
            let (at, scale) = self.camera.project(at);
            let bubble = Drop::round(at.x, at.y, radius * scale);
            drops.push(bubble.on(2).feeling(Mood::Bubble));
        }
        drops
    }
}

/// What a plate is made of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Finish {
    /// One color.
    Flat(Color),
    /// A smoked dark visionOS floating glass window with top-heavy specular rim.
    GlassWindow,
    /// An elevated visionOS sub-card over a glass window.
    GlassCard,
    /// A hollow where liquid sits.
    Pool,
    /// Liquid: a chosen option, a slider's drop.
    Liquid,
    /// The liquid of the main button.
    Go,
    /// The channel of a switch that is on.
    Channel,
    /// The drop of a switch.
    Knob,
    /// The liquid of look number `0..=3`, whatever the current one is.
    Sample(usize),
    /// An outline around the rectangle (keyboard focus).
    Ring,
}

/// A rounded rectangle over the liquid.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Plate {
    /// Where.
    pub rect: Rect,
    /// Corner radius.
    pub radius: f32,
    /// Made of.
    pub finish: Finish,
    /// `0..=1`.
    pub alpha: f32,
    /// Nothing is drawn outside.
    pub clip: Rect,
}

/// A run of text (or an icon), already measured.
#[derive(Clone, Debug, PartialEq)]
pub struct Text {
    /// What.
    pub run: Run,
    /// Left end of the baseline; the center for an icon.
    pub at: Point,
    /// Ink.
    pub color: Color,
    /// `0..=1`.
    pub alpha: f32,
    /// Nothing is drawn outside.
    pub clip: Rect,
    /// On whole pixels. Text that rides a moving drop is not, or it would stutter.
    pub snap: bool,
}

/// Something over the liquid.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A plate.
    Plate(Plate),
    /// A text.
    Text(Text),
}

/// One frame.
#[derive(Clone, Debug)]
pub struct Scene {
    /// Window size in design units.
    pub size: (f32, f32),
    /// Physical pixels per design unit.
    pub scale: f32,
    /// Seconds, for the slow drift of the room.
    pub time: f32,
    /// The liquid's look right now (it may be on its way to another).
    pub matter: Matter,
    /// Colors of the plates.
    pub inks: Inks,
    /// The liquid of Rocío.
    pub drops: Vec<Drop>,
    /// The liquid of Perla, instead of the drops.
    pub pool: Option<Pool>,
    /// Over it, in order.
    pub items: Vec<Item>,
}

impl Scene {
    /// The whole window.
    pub fn bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.size.0, self.size.1)
    }

    /// The color of a hollow ([`Finish::Pool`]).
    pub fn hollow(&self) -> Color {
        if self.pool.is_some() {
            self.inks.water
        } else {
            self.inks.ink.with_alpha(20)
        }
    }

    /// Drawing `other` instead would not change a pixel.
    pub fn looks_like(&self, other: &Self) -> bool {
        self.size == other.size
            && self.scale == other.scale
            && self.time == other.time
            && self.drops == other.drops
            && self.pool == other.pool
            && self.items == other.items
            && self.matter == other.matter
            && self.inks == other.inks
    }

    /// Adds liquid; more than the shader takes is dropped.
    pub fn pour(&mut self, drop: Drop) {
        if self.drops.len() < MAX_DROPS && drop.radii.0 > 0.4 && drop.radii.1 > 0.4 {
            self.drops.push(drop);
        }
    }

    /// Every text of the frame, for tests.
    #[cfg(test)]
    pub fn words(&self) -> Vec<String> {
        self.items
            .iter()
            .filter_map(|item| match item {
                Item::Text(text) if text.alpha > 0.5 => text.run.words().map(str::to_owned),
                _ => None,
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_middle_of_the_world_is_where_the_camera_says() {
        let camera = Camera {
            at: Point::new(700.0, 372.0),
            scale: 172.0,
        };
        let (at, scale) = camera.project([0.0, 1.15, 0.0]);
        assert!((at.x - 700.0).abs() < 0.01 && (at.y - 372.0).abs() < 0.01);
        assert!((scale - 172.0).abs() < 0.01);
        let (higher, _) = camera.project([1.0, 2.15, 0.0]);
        assert!(higher.y < at.y - 160.0 && higher.x > at.x + 160.0);
        let (_, nearer) = camera.project([0.0, 1.15, 1.0]);
        assert!(nearer > scale);
    }
}
