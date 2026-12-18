//! What the two designs of the window have in common: where things go in a window of any size,
//! what the liquid has to show and how numbers ride on it. `rocio.rs` and `perla.rs` are the two
//! liquids; a page does not know which one is behind it.

use snail_hub_core::server_link::Frames;
use snail_ui::{Color, Point, Rect};

use crate::glyphs::{icon_run, Glyphs, Icon, Run, Type};
use crate::look::Look;
use crate::model::{Design, Page, Ssw};
use crate::scene::{Item, Scene, Text};

/// Smallest window the composition is drawn at, in design units; smaller ones are scaled down.
pub const DESIGN: (f32, f32) = (1100.0, 720.0);
/// Beyond this the composition stays this big, in the middle.
const LARGEST: (f32, f32) = (1400.0, 860.0);

/// What the drops say.
pub struct Words {
    /// Names of the pages, in the order of `Page::ALL`.
    pub pages: [&'static str; 5],
    /// Frames the game delivers.
    pub game: &'static str,
    /// Frames SSW makes.
    pub ssw: &'static str,
    /// Frames shown twice.
    pub repeated: &'static str,
}

impl Words {
    /// Name of a page.
    pub fn page(&self, page: Page) -> &'static str {
        let index = Page::ALL.iter().position(|&p| p == page).unwrap_or(0);
        self.pages[index]
    }
}

/// Where everything goes in a window of some size.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Layout {
    /// The design it is for.
    pub design: Design,
    /// The composition: the window, or the middle of a huge one.
    pub frame: Rect,
    /// Where the pages are written. In Rocío, inside the lens; in Perla, on the right, except the
    /// state page, which has the window to itself.
    pub body: Rect,
}

impl Layout {
    /// Physical pixels per design unit for a window of `width × height` pixels.
    pub fn scale(width: u32, height: u32) -> f32 {
        (width as f32 / DESIGN.0)
            .min(height as f32 / DESIGN.1)
            .max(0.2)
    }

    /// For a window of `size` design units.
    pub fn new(design: Design, size: (f32, f32)) -> Self {
        let w = size.0.clamp(DESIGN.0, LARGEST.0);
        let h = size.1.clamp(DESIGN.1, LARGEST.1);
        let (x, y) = ((size.0 - w) * 0.5, (size.1 - h) * 0.5);
        match design {
            Design::Vision => {
                let frame = Rect::new(x, y, w, h);
                let window = Rect::new(
                    frame.x + 268.0,
                    frame.y + 20.0,
                    frame.w - 288.0,
                    frame.h - 40.0,
                );
                Self {
                    design,
                    frame,
                    body: window.inset_xy(36.0, 28.0),
                }
            }
            Design::Rocio => {
                let frame = Rect::new(x, y, w, h);
                let lens = Self::lens_of(frame);
                Self {
                    design,
                    frame,
                    body: lens.inset_xy(56.0, 46.0),
                }
            }
            Design::Perla => {
                // Water has no edges: up and down it uses the whole window.
                let frame = Rect::new(x, 0.0, w, size.1.max(DESIGN.1));
                let body = Rect::new(x + 494.0, 96.0, w - 548.0, (frame.h - 120.0).min(760.0));
                Self {
                    design,
                    frame,
                    body,
                }
            }
        }
    }

    /// Leading vertical glass sidebar in `Design::Vision`.
    pub fn sidebar(&self) -> Rect {
        Rect::new(
            self.frame.x + 20.0,
            self.frame.y + 20.0,
            232.0,
            self.frame.h - 40.0,
        )
    }

    /// Main frosted dark glass content window in `Design::Vision`.
    pub fn window(&self) -> Rect {
        Rect::new(
            self.frame.x + 268.0,
            self.frame.y + 20.0,
            self.frame.w - 288.0,
            self.frame.h - 40.0,
        )
    }

    fn lens_of(frame: Rect) -> Rect {
        Rect::new(
            frame.x + 332.0,
            frame.y + 24.0,
            frame.w - 356.0,
            frame.h - 48.0,
        )
    }

    /// Rocío's lens, outer edge.
    pub fn lens(&self) -> Rect {
        Self::lens_of(self.frame)
    }

    /// Middle of the bottom edge of the messages that come and go, and how wide they may be.
    pub fn foot(&self, page: Page) -> (Point, f32) {
        match self.design {
            Design::Vision => {
                let win = self.window();
                let at = Point::new(win.center().x, win.bottom() - 26.0);
                (at, self.body.w)
            }
            Design::Rocio => {
                let lens = self.lens();
                let at = Point::new(lens.center().x, lens.bottom() - 34.0);
                (at, self.body.w + 32.0)
            }
            // Wherever the page leaves only water.
            Design::Perla if page == Page::State => {
                let at = Point::new(self.body.center().x, self.frame.bottom() - 24.0);
                (at, self.body.w)
            }
            Design::Perla => {
                let at = Point::new(self.frame.x + 246.0, self.frame.bottom() - 30.0);
                (at, 400.0)
            }
        }
    }

    /// The part of the body the options use: a wide one leaves air on both sides.
    pub fn narrow(&self) -> Rect {
        let w = self.body.w.min(760.0);
        Rect::new(
            self.body.x + (self.body.w - w) * 0.5,
            self.body.y,
            w,
            self.body.h,
        )
    }
}

/// What the big drop of the state page is doing.
#[derive(Clone, Debug, PartialEq)]
pub enum Pose {
    /// Nothing runs.
    Asleep,
    /// On its way up.
    Rising,
    /// Something failed: a small, sleeping drop.
    Fallen,
    /// Running and waiting (for the headset, or for a game).
    Waiting {
        /// The page needs the room: small, in a corner.
        aside: bool,
    },
    /// A game is being sent.
    Playing {
        /// Who makes the frames of a second.
        frames: Frames,
        /// Leave room for a message: smaller, in the corner.
        aside: bool,
    },
    /// The pairing code, a drop per digit.
    Code(String),
}

/// What the chosen SSW mode does with a second, for the options page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sample {
    /// The mode: its own drop is there even when it has nothing to do.
    pub mode: Ssw,
    /// Who makes the frames.
    pub frames: Frames,
    /// Counted in a game; if not, an example.
    pub real: bool,
}

/// What the liquid should show.
#[derive(Clone, Debug, PartialEq)]
pub struct Goal {
    /// The page on screen.
    pub page: Page,
    /// State of the big drop.
    pub pose: Pose,
    /// The mode chosen in the options; `None` while unknown.
    pub ssw: Option<Ssw>,
    /// What that mode does, where the big drop has to show it.
    pub sample: Option<Sample>,
    /// The drop under the pointer.
    pub hot: Option<Page>,
    /// Where the pointer is.
    pub pointer: Option<Point>,
    /// No bounces, no drifting.
    pub calm: bool,
}

impl Goal {
    /// Only the count of the frames is different.
    pub fn same_but_frames(&self, other: &Self) -> bool {
        let still = |goal: &Self| {
            let none = Frames {
                game: 0,
                ssw: 0,
                repeated: 0,
            };
            let mut goal = goal.clone();
            if let Pose::Playing { frames, .. } = &mut goal.pose {
                *frames = none;
            }
            if let Some(sample) = goal.sample.as_mut().filter(|s| s.real) {
                sample.frames = none;
            }
            goal
        };
        still(self) == still(other)
    }
}

/// The moving liquid of a design.
pub trait Liquid {
    /// Follows the window's size and what there is to show.
    fn set(&mut self, layout: Layout, goal: Goal);
    /// `dt` seconds later. `awake`: someone may be looking, so the liquid drifts. Returns true
    /// while something moves that the eye can follow (the drifting does not count).
    fn step(&mut self, dt: f32, awake: bool) -> bool;
    /// The liquid is drifting, or still slowing down.
    fn drifting(&self) -> bool;
    /// Seconds of drifting, for the room behind.
    fn time(&self) -> f32;
    /// Jumps to the end of every motion.
    fn settle(&mut self);
    /// Pours the liquid into the scene.
    fn pour(&self, scene: &mut Scene);
    /// Words and numbers that ride the drops.
    fn write(
        &self,
        scene: &mut Scene,
        glyphs: &mut Glyphs,
        look: &Look,
        fonts: usize,
        words: &Words,
    );
    /// The drops that open a page, if the design has them: page, center and radius.
    fn targets(&self) -> Vec<(Page, Point, f32)> {
        Vec::new()
    }
    /// The window was pressed here, and not on a control.
    fn poke(&mut self, _at: Point) {}
    /// The user has just changed to this design: an entrance.
    fn enter(&mut self) {}
}

/// 0 before `from`, 1 after `to`, smooth between them.
pub fn smooth(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Writes centered on moving things.
pub struct Pen<'a> {
    clip: Rect,
    scale: f32,
    fonts: usize,
    glyphs: &'a mut Glyphs,
    items: &'a mut Vec<Item>,
}

impl<'a> Pen<'a> {
    /// Over everything already in `scene`, with the fonts of look number `fonts`.
    pub fn new(scene: &'a mut Scene, glyphs: &'a mut Glyphs, fonts: usize) -> Self {
        Self {
            clip: scene.bounds(),
            scale: scene.scale,
            fonts,
            glyphs,
            items: &mut scene.items,
        }
    }

    fn put(&mut self, run: Run, at: Point, color: Color, alpha: f32) {
        if alpha > 0.01 {
            self.items.push(Item::Text(Text {
                run,
                at,
                color,
                alpha,
                clip: self.clip,
                snap: false,
            }));
        }
    }

    /// An icon centered on a point.
    pub fn icon(&mut self, icon: Icon, size: f32, x: f32, y: f32, color: Color) {
        self.put(
            icon_run(icon, size, self.scale),
            Point::new(x, y),
            color,
            1.0,
        );
    }

    /// Centered on `x`, its baseline at `y`.
    pub fn centered(&mut self, text: &str, style: Type, x: f32, y: f32, color: Color, alpha: f32) {
        let run = self.glyphs.run(text, style, self.fonts, self.scale);
        let width = self.glyphs.width(&run) / self.scale;
        self.put(run, Point::new(x - width * 0.5, y), color, alpha);
    }

    /// Its capitals (or digits) centered on the point.
    pub fn middle(&mut self, text: &str, style: Type, x: f32, y: f32, color: Color, alpha: f32) {
        if alpha <= 0.01 || style.size < 4.0 {
            return;
        }
        let run = self.glyphs.run(text, style, self.fonts, self.scale);
        let cap = self.glyphs.cap_height(&run) / self.scale;
        self.centered(text, style, x, y + cap * 0.5, color, alpha);
    }
}
