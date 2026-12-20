//! What a frame of the window looks like, as data: plates, pictures and texts in order. The pages
//! build one; the GPU (`gpu.rs`) or, without OpenGL, the CPU (`soft.rs`) draws it. Everything is
//! in design units, which are the desktop's logical pixels.

use snail_ui::{Color, Point, Rect};

use crate::glyphs::Run;
use crate::look::Inks;

/// What a plate is made of.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Finish {
    /// One color.
    Fill(Color),
    /// From one color at the top to another at the bottom.
    Fade(Color, Color),
    /// The soft shadow of the rectangle, spreading this far.
    Shadow(Color, f32),
    /// A hairline just inside the edge, from one color at the top to another at the bottom.
    Edge(Color, Color),
    /// An outline around the rectangle (keyboard focus).
    Ring(Color),
}

/// A rounded rectangle.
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

/// The picture of the headset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Visor {
    /// Where.
    pub rect: Rect,
    /// `0..=1`.
    pub alpha: f32,
    /// Nothing is drawn outside.
    pub clip: Rect,
}

impl Visor {
    /// Pixels of the picture, twice: for a light panel and for a dark one. Premultiplied RGBA.
    pub const PIXELS: [&'static [u8; 288 * 214 * 4]; 2] = [
        include_bytes!("../assets/visor-claro.rgba"),
        include_bytes!("../assets/visor-oscuro.rgba"),
    ];
    /// Width and height of the picture.
    pub const SIZE: (u32, u32) = (288, 214);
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
    /// Size on screen over the size it was rasterized at: not 1 only while something is pressed.
    pub grow: f32,
    /// Nothing is drawn outside.
    pub clip: Rect,
}

/// Something in the window.
#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    /// A plate.
    Plate(Plate),
    /// The headset.
    Visor(Visor),
    /// A text.
    Text(Text),
}

/// How far the panel has come out of its icon.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Pop {
    /// `0..=1`.
    pub alpha: f32,
    /// Size, 1 once it is there.
    pub scale: f32,
    /// The point it grows from.
    pub from: Point,
}

impl Pop {
    /// Fully out.
    pub const OUT: Self = Self {
        alpha: 1.0,
        scale: 1.0,
        from: Point::new(0.0, 0.0),
    };
}

/// One frame.
#[derive(Clone, Debug, PartialEq)]
pub struct Scene {
    /// Window size in design units.
    pub size: (f32, f32),
    /// Physical pixels per design unit.
    pub scale: f32,
    /// The panel; the rest of the window is see-through.
    pub panel: Rect,
    /// Its corners: only shadows are drawn outside them.
    pub round: f32,
    /// The panel on its way in or out, as one thing.
    pub pop: Pop,
    /// Colors right now (they may be on their way to another look).
    pub inks: Inks,
    /// In order.
    pub items: Vec<Item>,
}

impl Scene {
    /// The whole window.
    pub fn bounds(&self) -> Rect {
        Rect::new(0.0, 0.0, self.size.0, self.size.1)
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
