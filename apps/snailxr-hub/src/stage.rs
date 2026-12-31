//! One frame of the panel, from the model and the user's input to a [`Scene`]. It knows nothing
//! of windows or painters, so the tests and `--selftest` run exactly what the user sees.

use std::time::Instant;

use snail_ui::{Point, Rect};

use crate::glyphs::{Glyphs, Icon};
use crate::kit::{Input, Key, Kit, Memory, TITLE};
use crate::look::Inks;
use crate::model::{Model, Page};
use crate::pages::{self, Action};
use crate::says;
use crate::scene::{Finish, Pop, Scene};
use crate::spring::{Spring, MAX_DT};

/// Width of the panel.
pub const WIDTH: f32 = 384.0;
/// The highest it gets; what does not fit scrolls.
pub const MOST: f32 = 720.0;
/// Its corners.
const RADIUS: f32 = 30.0;
/// Room around it, inside the window, for its shadow.
pub const SIDE: f32 = 34.0;
/// The same, above.
pub const ABOVE: f32 = 24.0;
/// The same, below.
pub const BELOW: f32 = 50.0;
/// How small it is when it comes out of its icon.
const SMALLEST: f32 = 0.94;
/// How far a page comes from.
const SLIDE: f32 = 30.0;

/// The window the panel is drawn in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct View {
    /// Physical pixels.
    pub width: u32,
    /// Physical pixels.
    pub height: u32,
    /// Physical pixels per logical one, as the desktop says.
    pub factor: f32,
    /// The window cannot be see-through: the panel is all of it.
    pub plain: bool,
}

impl View {
    /// Size of the window that holds a panel at most `most` high, in logical pixels.
    pub fn wanted(plain: bool, most: f32) -> (f32, f32) {
        let most = most.clamp(320.0, MOST);
        if plain {
            (WIDTH, most)
        } else {
            (WIDTH + SIDE * 2.0, most + ABOVE + BELOW)
        }
    }

    /// Physical pixels per design unit: less than the desktop's only if the window is narrower
    /// than the panel.
    pub fn scale(&self) -> f32 {
        let wide = Self::wanted(self.plain, MOST).0;
        self.factor.min(self.width as f32 / wide).max(0.1)
    }

    /// A point of the window in physical pixels, as the pages see it.
    pub fn to_design(self, x: f64, y: f64) -> Point {
        let scale = f64::from(self.scale());
        Point::new((x / scale) as f32, (y / scale) as f32)
    }
}

/// Where the panel comes from.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Anchor {
    /// The icon, from the left of the window.
    pub x: f32,
    /// The bar is under the panel: it grows upwards.
    pub under: bool,
}

/// What a frame leaves for the window to do.
pub struct Outcome {
    /// What to draw.
    pub scene: Scene,
    /// What the user asked for.
    pub actions: Vec<Action>,
    /// Something is moving: another frame as soon as possible.
    pub moving: bool,
    /// Show a hand instead of an arrow.
    pub hand: bool,
    /// The user is done with the panel.
    pub hide: bool,
    /// The panel was grabbed by a place where there is nothing.
    pub grabbed: bool,
    /// It has gone back into its icon: nothing is on screen any more.
    pub gone: bool,
}

/// What the panel remembers between frames.
pub struct Stage {
    /// Fonts and everything drawn with them.
    pub glyphs: Glyphs,
    memory: Memory,
    /// Reduced motion.
    pub calm: bool,
    /// There is no tray: this is a window like any other, with a name and a way to close it.
    pub windowed: Option<String>,
    /// Where the icon is.
    pub anchor: Anchor,
    /// 0 = inside its icon, 1 = out.
    open: Spring,
    height: Spring,
    /// 0 = light, 1 = dark.
    night: Spring,
    /// The page coming in, and from which side.
    enter: Spring,
    from: f32,
    /// What is on screen, to notice when it changes.
    page: Option<(Page, bool)>,
    /// The sentence on screen, and how much of it is there.
    said: String,
    saying: Spring,
}

impl Stage {
    /// A panel that has shown nothing yet.
    pub fn new() -> Result<Self, String> {
        let still = |x| Spring::new(x, 3.3, 1.0);
        Ok(Self {
            glyphs: Glyphs::new()?,
            memory: Memory::default(),
            calm: false,
            windowed: None,
            anchor: Anchor {
                x: SIDE + WIDTH * 0.5,
                under: false,
            },
            open: still(0.0),
            height: still(0.0),
            night: still(0.0),
            enter: still(1.0),
            from: 0.0,
            page: None,
            said: String::new(),
            saying: still(1.0),
        })
    }

    /// Takes the panel out of its icon, from wherever it is now.
    pub fn show(&mut self) {
        self.open.target = 1.0;
    }

    /// Puts it back.
    pub fn hide(&mut self) {
        self.open.target = 0.0;
    }

    /// It is out, or on its way out.
    pub fn is_open(&self) -> bool {
        self.open.target > 0.5
    }

    /// The next time the panel comes out it starts as if it had never been.
    pub fn forget(&mut self) {
        self.page = None;
        self.memory = Memory::default();
        self.height = Spring::new(0.0, 3.3, 1.0);
        self.open = Spring::new(0.0, 3.3, 1.0);
    }

    /// Builds a frame for `view`, `dt` seconds after the last one.
    pub fn frame(
        &mut self,
        model: &mut Model,
        input: &Input,
        view: View,
        dt: f32,
        now: Instant,
    ) -> Outcome {
        let dt = dt.clamp(0.0, MAX_DT);
        self.glyphs.set_language(model.language);
        let first = self.page.is_none();
        let nothing = Input::default();
        // On its way in it no longer listens.
        let input = if self.is_open() { input } else { &nothing };
        let mut hide = false;
        if input.keys.contains(&Key::Escape) && !self.memory.focused() {
            if model.reading_script {
                model.reading_script = false;
            } else if let Some(parent) = model.page.parent() {
                model.page = parent;
            } else {
                hide = true;
            }
        }

        // Colors, and how much of the panel there is.
        self.night.target = f32::from(u8::from(model.theme.is_dark(model.desktop_dark)));
        if first {
            self.night.snap();
        }
        let mut moving = self.night.run(dt, self.calm, 0.004);
        let t = self.night.x.clamp(0.0, 1.0);
        let inks = Inks::of(false).mix(&Inks::of(true), t);
        moving |= self.open.run(dt, self.calm, 0.002);
        let open = self.open.x.clamp(0.0, 1.0);

        // A page comes from the side it is on: the ones behind from the right.
        let page = (model.page, model.reading_script);
        if self.page != Some(page) {
            let depth = |(page, reading): (Page, bool)| page.depth() + u8::from(reading);
            self.enter.x = f32::from(u8::from(first));
            self.enter.v = 0.0;
            let deeper = self.page.is_none_or(|was| depth(page) >= depth(was));
            self.from = if deeper { SLIDE } else { -SLIDE };
            self.page = Some(page);
        }
        moving |= self.enter.run(dt, self.calm, 0.002);
        let arrived = self.enter.x.clamp(0.0, 1.0);

        let face = says::face(model, now);
        if self.said != face.title {
            self.said.clone_from(&face.title);
            self.saying.x = f32::from(u8::from(first));
            self.saying.v = 0.0;
        }
        moving |= self.saying.run(dt, self.calm, 0.002);

        // Where the panel is.
        let scale = view.scale();
        let size = (view.width as f32 / scale, view.height as f32 / scale);
        let (above, below) = if view.plain {
            (0.0, 0.0)
        } else {
            (ABOVE, BELOW)
        };
        let most = if view.plain {
            size.1
        } else {
            (size.1 - above - below).clamp(1.0, MOST)
        };
        let h = if view.plain {
            most
        } else {
            self.height.x.min(most)
        };
        let y = if self.anchor.under && !view.plain {
            size.1 - below - h
        } else {
            above
        };
        // On whole pixels, or every line of the panel would be blurred.
        let whole = |v: f32| (v * scale).round() / scale;
        let panel = Rect::new(whole((size.0 - WIDTH) * 0.5), whole(y), WIDTH, whole(h));
        let at = if self.anchor.under {
            panel.bottom()
        } else {
            panel.y
        };
        let pop = Pop {
            // It is all there well before it stops growing.
            alpha: (open * 1.5).min(1.0),
            scale: if self.calm {
                1.0
            } else {
                SMALLEST + (1.0 - SMALLEST) * open
            },
            from: Point::new(self.anchor.x.clamp(panel.x, panel.right()), at),
        };
        let mut scene = Scene {
            size,
            scale,
            panel,
            round: if view.plain { 0.0 } else { RADIUS },
            pop: if open >= 1.0 || view.plain {
                Pop::OUT
            } else {
                pop
            },
            inks,
            items: Vec::new(),
        };

        let mut actions = Vec::new();
        let before = page;
        let mut kit = Kit::begin(
            &mut self.memory,
            input,
            &mut self.glyphs,
            &mut scene,
            dt,
            self.calm,
        );
        sheet(&mut kit, panel, view.plain);
        let mut natural = 0.0;
        kit.within(panel, |kit| {
            let mut top = panel.y;
            if let Some(name) = &self.windowed {
                let bar = Rect::new(panel.x + 14.0, panel.y + 12.0, panel.w - 28.0, 32.0);
                if page == (Page::Home, false) {
                    let words = Rect::new(bar.x + 6.0, bar.y, bar.w - 48.0, bar.h);
                    kit.line(words, 0.0, name, TITLE, kit.inks.ink);
                    top = bar.bottom();
                }
                let close = Rect::new(bar.right() - 32.0, bar.y, 32.0, 32.0);
                hide |= kit.round("close", close, Icon::Close, Some(false));
            }
            let slide = if self.calm { 0.0 } else { self.from };
            let shift = Point::new(slide * (1.0 - arrived), 0.0);
            kit.entering(arrived, shift, |kit| {
                let column = Rect::new(panel.x + 14.0, top, panel.w - 28.0, 0.0);
                let head = pages::head(kit, model, column, now, &mut actions);
                // As high as it is going to be: while the panel grows, nothing scrolls.
                let room = if view.plain {
                    panel.h
                } else {
                    self.height.target.min(most)
                };
                let body = Rect::new(panel.x, head, panel.w, (room - (head - panel.y)).max(1.0));
                let name = scroll_name(page);
                let stick = page == (Page::Log, false);
                let total = kit.scroller(name, body, stick, |kit, inside| {
                    let column = inside.inset_xy(14.0, 0.0);
                    let asked = &mut actions;
                    pages::body(kit, model, &face, self.saying.x, column, body, now, asked)
                });
                natural = head - panel.y + total;
            });
            pages::notice(kit, model, panel, now);
        });
        let loose = kit.loose();
        kit.end();
        let page = (model.page, model.reading_script);
        if page != before {
            model.forget = None;
            if page.0 == Page::Headsets && before.0 != Page::Headsets {
                actions.push(Action::RefreshPaired);
            }
            moving = true;
        }

        // Fixed to whole units, or a rounding would keep it moving for ever.
        self.height.target = natural.ceil().min(most);
        if first {
            // Drawn without knowing how high it is: again, now that it is known.
            self.height.snap();
            let mut again = self.frame(model, &nothing, view, 0.0, now);
            actions.append(&mut again.actions);
            again.actions = actions;
            return again;
        }
        moving |= self.height.run(dt, self.calm, 0.3);
        moving |= self.memory.moving() || !actions.is_empty();
        Outcome {
            scene,
            actions,
            moving,
            hand: self.memory.hand(),
            hide,
            grabbed: loose.is_some_and(|p| panel.contains(p)),
            gone: self.open.target == 0.0 && self.open.x <= 0.002,
        }
    }

    /// Ends every motion, for a picture.
    pub fn settle(&mut self) {
        for spring in [
            &mut self.open,
            &mut self.height,
            &mut self.night,
            &mut self.enter,
            &mut self.saying,
        ] {
            spring.snap();
        }
        self.memory.settle();
    }

    /// Where a control of the last frame is, for the tests.
    #[cfg(test)]
    pub fn place(&self, name: &str) -> Option<Rect> {
        self.memory.rect(name)
    }
}

/// The panel itself and its shadow.
fn sheet(kit: &mut Kit<'_>, panel: Rect, plain: bool) {
    let i = kit.inks;
    if plain {
        let whole = panel.inset(-2.0);
        kit.plate(whole, 0.0, Finish::Fade(i.panel[0], i.panel[1]), 1.0);
        return;
    }
    let far = panel.inset_xy(12.0, 10.0).translate(0.0, 14.0);
    kit.plate(far, RADIUS, Finish::Shadow(i.shadow, 40.0), 1.0);
    let near = panel.translate(0.0, 2.0);
    kit.plate(near, RADIUS, Finish::Shadow(i.shadow, 8.0), 0.45);
    kit.plate(panel, RADIUS, Finish::Fade(i.panel[0], i.panel[1]), 1.0);
    kit.plate(panel, RADIUS, Finish::Edge(i.edge[0], i.edge[1]), 1.0);
}

fn scroll_name(page: (Page, bool)) -> &'static str {
    match page {
        (_, true) => "script",
        (Page::Home, _) => "home",
        (Page::Video, _) => "video",
        (Page::Headsets, _) => "headsets",
        (Page::Pc, _) => "pc",
        (Page::Log, _) => "log",
        (Page::Language, _) => "languages",
    }
}
