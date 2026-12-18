//! One frame of the window, from the model and the user's input to a [`Scene`]. It knows nothing
//! of windows or painters, so the tests and `--selftest` run exactly what the user sees.

use std::time::{Duration, Instant};

use snail_ui::{Appearance, Point, Rect};

use crate::glyphs::Glyphs;
use crate::kit::{id, Input, Kit, Memory};
use crate::liquid::{Goal, Layout, Liquid, Pose, Sample, Words};
use crate::look::{Inks, Look, Matter};
use crate::model::{Design, Model, Page, Ssw};
use crate::pages::{self, Action};
use crate::perla::Perla;
use crate::perla_pages;
use crate::rocio::Rocio;
use crate::says;
use crate::scene::Scene;
use crate::spring::MAX_DT;
use crate::vision::VisionBackdrop;
use crate::vision_pages;

/// Seconds a page takes to come in.
const ENTER: f32 = 0.34;
/// Seconds one look takes to become another.
const BLEND: f32 = 0.55;
/// How long the counts of a game may still be those of the SSW mode it had before.
const OLD_COUNTS: Duration = Duration::from_secs(3);

/// What a frame leaves for the window to do.
pub struct Outcome {
    /// What to draw.
    pub scene: Scene,
    /// What the user asked for.
    pub actions: Vec<Action>,
    /// Something is moving: another frame as soon as possible.
    pub moving: bool,
    /// The liquid drifts: another frame soon, with less hurry.
    pub drifting: bool,
    /// Show a hand instead of an arrow.
    pub hand: bool,
}

/// What the window remembers between frames.
pub struct Stage {
    /// Fonts and everything drawn with them.
    pub glyphs: Glyphs,
    memory: Memory,
    liquid: Option<(Design, Box<dyn Liquid>)>,
    hot: Option<Page>,
    /// What the liquid was last asked to show, if it had come to rest on it.
    rested: Option<Goal>,
    /// The SSW mode and refresh rate on screen, and when somebody changed them.
    chosen: (Option<Ssw>, u32, Option<Instant>),
    /// What is in the lens, to notice when it changes.
    shown: Option<(Design, Page, bool, u8)>,
    enter: f32,
    /// How far the state in small has come in, beside the pages of Perla.
    small: f32,
    look: usize,
    from: (Matter, Inks),
    blend: f32,
    /// Reduced motion.
    pub calm: bool,
}

fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(4)
}

impl Stage {
    /// A window that has shown nothing yet, in `appearance`.
    pub fn new(appearance: usize) -> Result<Self, String> {
        let look = Look::of(Appearance::CLASSIC[appearance]);
        Ok(Self {
            glyphs: Glyphs::new()?,
            memory: Memory::default(),
            liquid: None,
            small: 1.0,
            rested: None,
            hot: None,
            chosen: (None, 0, None),
            shown: None,
            enter: 1.0,
            look: appearance,
            from: (look.matter, look.inks),
            blend: 1.0,
            calm: false,
        })
    }

    /// The liquid and the colors right now, and whose fonts to use.
    fn colors(&mut self, design: Design, wanted: usize, dt: f32) -> (Look, usize) {
        if design == Design::Vision {
            return (Look::vision(), 0);
        }
        let to = Look::of(Appearance::CLASSIC[wanted]);
        if wanted != self.look {
            let (now, _) = self.colors(design, self.look, 0.0);
            self.from = (now.matter, now.inks);
            self.look = wanted;
            self.blend = if self.calm { 1.0 } else { 0.0 };
        }
        self.blend = (self.blend + dt / BLEND).min(1.0);
        let t = self.blend * self.blend * (3.0 - 2.0 * self.blend);
        let look = Look {
            matter: self.from.0.mix(&to.matter, t),
            inks: self.from.1.mix(&to.inks, t),
        };
        (look, wanted)
    }

    /// What Perla's drops show beside the options: the chosen mode at work. With a game, what is
    /// counted; without one, or until the counts are of this mode, an example.
    fn sample(&mut self, model: &Model, pose: &Pose, now: Instant) -> Option<Sample> {
        let (mode, hz) = (model.ssw(), model.hz());
        let (was, was_hz, mut since) = self.chosen;
        if (was, was_hz) != (mode, hz) {
            // The first time they are read, nobody has changed anything.
            since = was.map(|_| now);
        }
        self.chosen = (mode, hz, since);
        let mode = mode.filter(|_| model.page == Page::Options && !model.leaving)?;
        let live = match pose {
            // These have something more urgent to say.
            Pose::Fallen | Pose::Code(_) => return None,
            Pose::Playing { frames, .. } => Some(*frames),
            Pose::Asleep | Pose::Rising | Pose::Waiting { .. } => None,
        };
        let old = since.is_some_and(|at| now.duration_since(at) < OLD_COUNTS);
        let live = live.filter(|f| !old && f.game + f.ssw + f.repeated == hz);
        Some(Sample {
            mode,
            frames: live.unwrap_or_else(|| says::share(mode, hz, says::LATE)),
            real: live.is_some(),
        })
    }

    /// Builds a frame for a window of `width × height` physical pixels, `dt` seconds after the
    /// last one. `awake`: someone may be looking, so the liquid drifts.
    pub fn frame(
        &mut self,
        model: &mut Model,
        input: &Input,
        (width, height): (u32, u32),
        dt: f32,
        awake: bool,
        now: Instant,
    ) -> Outcome {
        let dt = dt.clamp(0.0, MAX_DT);
        let scale = Layout::scale(width, height);
        let size = (width as f32 / scale, height as f32 / scale);
        let design = model.design;
        let layout = Layout::new(design, size);
        let face = says::face(model, now);
        let sample = self
            .sample(model, &face.pose, now)
            .filter(|_| design == Design::Perla);
        let goal = Goal {
            page: model.page,
            pose: face.pose.clone(),
            ssw: model.ssw(),
            sample,
            hot: self.hot,
            pointer: input.pointer,
            calm: self.calm,
        };
        let before = self.liquid.as_ref().map(|(design, _)| *design);
        if before != Some(design) {
            let mut new: Box<dyn Liquid> = match design {
                Design::Vision => Box::new(VisionBackdrop),
                Design::Rocio => Box::new(Rocio::new(layout, goal.clone())),
                Design::Perla => Box::new(Perla::new(layout, goal.clone())),
            };
            if before.is_some() {
                new.enter();
            }
            self.rested = None;
            self.liquid = Some((design, new));
        }
        let Some((_, liquid)) = &mut self.liquid else {
            unreachable!("made above")
        };
        // The count changes every second. With the headset on nobody sees the drops adjust, and
        // the game needs the GPU: one frame with the new numbers is enough.
        let counted = self.rested.as_ref().filter(|_| !awake);
        let counted = counted.is_some_and(|rested| rested.same_but_frames(&goal));
        liquid.set(layout, goal.clone());
        if counted {
            liquid.settle();
        }
        let mut moving = liquid.step(dt, awake);
        self.rested = (!moving && !liquid.drifting()).then_some(goal);
        let (drifting, time) = (liquid.drifting(), liquid.time());
        let (mut look, fonts) = self.colors(design, model.appearance, dt);
        if design == Design::Perla {
            look.inks = look.inks.over_water();
        }
        moving |= design != Design::Vision && self.blend < 1.0;

        // A page (or another face of it) comes in with a short rise.
        let face_kind = match face.main {
            says::Main::Start => 0,
            says::Main::Stop => 1 + u8::from(face.fix) * 4 + pose_kind(&face.pose),
            says::Main::Wait | says::Main::None => 8,
            says::Main::Install | says::Main::Retry => 9,
            says::Main::Continue => 10,
        };
        let kind = if model.page == Page::State {
            face_kind
        } else {
            0
        };
        let shown = (design, model.page, model.reading_script, kind);
        if self.shown != Some(shown) {
            let first = self.shown.is_none();
            self.shown = Some(shown);
            self.enter = if first || self.calm { 1.0 } else { 0.0 };
        }
        self.enter = (self.enter + dt / ENTER).min(1.0);
        moving |= self.enter < 1.0;
        let arrived = ease(self.enter);
        self.small = if model.page == Page::State {
            0.0
        } else if self.calm {
            1.0
        } else {
            (self.small + dt / ENTER).min(1.0)
        };
        moving |= model.page != Page::State && self.small < 1.0;

        let mut scene = Scene {
            size,
            scale,
            time,
            matter: look.matter,
            inks: look.inks,
            drops: Vec::new(),
            pool: None,
            items: Vec::new(),
        };
        let Some((_, liquid)) = &mut self.liquid else {
            unreachable!("made above")
        };
        liquid.pour(&mut scene);

        let mut actions = Vec::new();
        let before = model.page;
        let mut hot = None;
        let mut kit = Kit::begin(
            &mut self.memory,
            input,
            &mut self.glyphs,
            &mut scene,
            fonts,
            dt,
            self.calm,
        );
        for (page, at, r) in liquid.targets() {
            let rect = Rect::new(at.x - r, at.y - r, r * 2.0, r * 2.0);
            let response = kit.touch(id(nav_name(page)), rect, true);
            kit.ring(rect, r, response);
            if response.hovered {
                hot = Some(page);
            }
            if response.clicked && !model.leaving {
                model.page = page;
            }
        }
        if design == Design::Vision {
            vision_pages::shell(&mut kit, &layout);
            if let Some(page) = vision_pages::sidebar(&mut kit, model, &face, &layout) {
                if !model.leaving {
                    model.page = page;
                }
            }
        }
        if design == Design::Perla {
            let asked = perla_pages::nav(&mut kit, model, &layout);
            if let Some(page) = asked.filter(|_| !model.leaving) {
                model.page = page;
            }
            if before != Page::State {
                kit.entering(ease(self.small), 0.0, |kit| {
                    perla_pages::aside(kit, model, &face, &layout, &mut actions);
                    if sample.is_some_and(|s| !s.real) {
                        perla_pages::example(kit, model, &layout, now);
                    }
                });
            }
        }
        let slide = if self.calm {
            0.0
        } else if design == Design::Vision {
            5.0 * (1.0 - arrived)
        } else {
            8.0 * (1.0 - arrived)
        };
        kit.entering(arrived, slide, |kit| {
            // The page that was on screen when the frame began: a click changes the next one.
            let chosen = std::mem::replace(&mut model.page, before);
            pages::build(kit, model, &face, &layout, now, &mut actions);
            if chosen != before {
                model.page = chosen;
            }
        });
        if let Some(at) = kit.loose() {
            liquid.poke(at);
            moving = true;
        }
        kit.end();
        if model.page != before {
            model.reading_script &= model.page == Page::Pc;
            model.forget = None;
            if model.page == Page::Headsets {
                actions.push(Action::RefreshPaired);
            }
            moving = true;
        }
        moving |= self.memory.moving() || hot != self.hot || !actions.is_empty();
        // Another design starts on the next frame.
        moving |= model.design != design;
        self.hot = hot;
        let l = model.language;
        liquid.write(
            &mut scene,
            &mut self.glyphs,
            &look,
            fonts,
            &Words {
                pages: Page::ALL.map(|page| says::page(l, page)),
                game: says::t(l, "from the game", "del juego"),
                ssw: says::t(l, "from SSW", "de SSW"),
                repeated: says::t(l, "repeated", "repetidos"),
            },
        );
        Outcome {
            scene,
            actions,
            moving,
            drifting,
            hand: self.memory.hand(),
        }
    }

    /// Ends every motion, for a picture.
    pub fn settle(&mut self) {
        if let Some((_, liquid)) = &mut self.liquid {
            liquid.settle();
        }
        self.enter = 1.0;
        self.small = 1.0;
        self.blend = 1.0;
    }

    /// Where a control of the last frame is, for the tests.
    #[cfg(test)]
    pub fn place(&self, name: &str) -> Option<Rect> {
        self.memory.rect(name)
    }
}

/// Name of the navigation drop of `page`.
pub fn nav_name(page: Page) -> &'static str {
    match page {
        Page::State => "nav-state",
        Page::Options => "nav-options",
        Page::Headsets => "nav-headsets",
        Page::Log => "nav-log",
        Page::Pc => "nav-pc",
    }
}

fn pose_kind(pose: &Pose) -> u8 {
    match pose {
        Pose::Playing { .. } => 1,
        Pose::Code(_) => 2,
        _ => 0,
    }
}

/// A pointer position in physical pixels, as the pages see it.
pub fn to_design(x: f64, y: f64, width: u32, height: u32) -> Point {
    let scale = f64::from(Layout::scale(width, height));
    Point::new((x / scale) as f32, (y / scale) as f32)
}
