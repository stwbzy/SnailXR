//! The controls of the window. A page is a function that runs once per frame: each call draws its
//! control into the [`Scene`] and says what the user did with it.
//!
//! `snail-ui` has the same controls for the headset, at fixed pixel sizes and for a laser. A
//! window needs any scale, a mouse and the keyboard, so these are its own; they share the fonts,
//! colors and motion.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use snail_ui::{Color, Point, Rect};

use crate::glyphs::{icon_run, Face, Glyphs, Icon, Run, Type};
use crate::look::{Inks, Matter};
use crate::scene::{Finish, Item, Plate, Scene, Text};
use crate::spring::Spring;

/// Text of the page.
pub const BODY: Type = Type::new(Face::Text, 16.0, 24.0);
/// Notes under a name.
pub const SMALL: Type = Type::new(Face::Text, 14.0, 20.0);
/// Names under small things, on two lines if need be.
const NAME: Type = Type::new(Face::Text, 14.0, 18.0);
/// Commands.
pub const CODE: Type = Type::new(Face::Mono, 13.5, 20.0);
/// Title of a page.
pub const HEADING: Type = Type::new(Face::Title, 25.0, 32.0).bold();
/// Title of a section.
pub const SECTION: Type = Type::new(Face::Title, 18.0, 24.0).bold();

/// Identity of a control: the hash of its name.
pub type Id = u64;

/// The identity of `name`.
pub fn id(name: &str) -> Id {
    let mut hasher = DefaultHasher::new();
    name.hash(&mut hasher);
    hasher.finish()
}

fn child(parent: Id, part: &str) -> Id {
    let mut hasher = DefaultHasher::new();
    (parent, part).hash(&mut hasher);
    hasher.finish()
}

/// Keys the controls understand.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Key {
    /// Next control.
    Tab,
    /// The one before.
    BackTab,
    /// Press it.
    Enter,
    /// Press it.
    Space,
    /// Give up.
    Escape,
    /// Arrows.
    Left,
    /// Arrows.
    Right,
    /// Arrows.
    Up,
    /// Arrows.
    Down,
    /// A page.
    PageUp,
    /// A page.
    PageDown,
    /// The start.
    Home,
    /// The end.
    End,
}

/// What the user did since the last frame, in design units.
#[derive(Clone, Debug, Default)]
pub struct Input {
    /// Where the pointer is.
    pub pointer: Option<Point>,
    /// The button went down.
    pub pressed: bool,
    /// The button is down.
    pub held: bool,
    /// The button went up. A fast click has both in one frame.
    pub released: bool,
    /// Wheel, in design units: positive moves the page up.
    pub scroll: f32,
    /// Keys, oldest first.
    pub keys: Vec<Key>,
}

/// What happened to a control in this frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Response {
    /// The pointer is over it.
    pub hovered: bool,
    /// It is being pressed.
    pub held: bool,
    /// It was pressed and released, or chosen with the keyboard.
    pub clicked: bool,
    /// The keyboard is on it, and that should show.
    pub focused: bool,
}

/// What the controls remember between frames.
#[derive(Default)]
pub struct Memory {
    active: Option<Id>,
    focus: Option<Id>,
    /// The keyboard is in use: show where it is.
    show_focus: bool,
    /// Controls of the last frame in keyboard order.
    order: Vec<Id>,
    next_order: Vec<Id>,
    springs: HashMap<Id, Spring>,
    used: HashSet<Id>,
    scrolls: HashMap<Id, f32>,
    heights: HashMap<Id, f32>,
    rects: HashMap<Id, Rect>,
    /// A value being dragged, so the model only hears the last one.
    drag: Option<(Id, f32)>,
    grab: f32,
    moving: bool,
    hand: bool,
}

impl Memory {
    /// Something is still moving.
    pub fn moving(&self) -> bool {
        self.moving
    }

    /// The pointer is over something that can be pressed.
    pub fn hand(&self) -> bool {
        self.hand
    }

    /// Where a control was drawn in the last frame, for tests.
    #[cfg(test)]
    pub fn rect(&self, name: &str) -> Option<Rect> {
        self.rects.get(&id(name)).copied()
    }

    /// The keyboard is on `name`, for tests.
    #[cfg(test)]
    pub fn has_focus(&self, name: &str) -> bool {
        self.focus == Some(id(name))
    }
}

/// The controls, for one frame.
pub struct Kit<'a> {
    mem: &'a mut Memory,
    input: &'a Input,
    glyphs: &'a mut Glyphs,
    scene: &'a mut Scene,
    /// Colors.
    pub inks: Inks,
    fonts: usize,
    clip: Rect,
    alpha: f32,
    rise: f32,
    dt: f32,
    calm: bool,
}

/// The type of a button's label: the title font while it is big enough to read well.
fn label_type(height: f32) -> Type {
    if height > 48.0 {
        Type::new(Face::Title, 17.0, 24.0).bold()
    } else {
        Type::new(Face::Text, 15.0, 22.0).bold()
    }
}

/// Looks of a button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    /// The one to press.
    Go,
    /// The others.
    Quiet,
    /// A confirmation that destroys something.
    Sure,
}

impl<'a> Kit<'a> {
    /// Starts a frame. `fonts` is the look whose fonts are used, `dt` the seconds since the last
    /// one and `calm` reduced motion.
    #[allow(clippy::too_many_arguments)]
    pub fn begin(
        mem: &'a mut Memory,
        input: &'a Input,
        glyphs: &'a mut Glyphs,
        scene: &'a mut Scene,
        fonts: usize,
        dt: f32,
        calm: bool,
    ) -> Self {
        mem.moving = false;
        mem.hand = false;
        mem.next_order.clear();
        mem.used.clear();
        mem.rects.clear();
        if input.pressed {
            mem.show_focus = false;
            mem.focus = None;
        }
        for key in &input.keys {
            let order = &mem.order;
            let at = mem.focus.and_then(|f| order.iter().position(|&o| o == f));
            let next = match (key, at) {
                (Key::Tab, Some(at)) => at + 1,
                (Key::Tab, None) => 0,
                (Key::BackTab, Some(at)) => at + order.len() - 1,
                (Key::BackTab, None) => order.len().saturating_sub(1),
                (Key::Escape, _) => {
                    mem.focus = None;
                    continue;
                }
                _ => {
                    mem.show_focus = true;
                    continue;
                }
            };
            mem.show_focus = true;
            if !order.is_empty() {
                mem.focus = Some(order[next % order.len()]);
            }
        }
        let clip = scene.bounds();
        let inks = scene.inks;
        Self {
            mem,
            input,
            glyphs,
            scene,
            inks,
            fonts,
            clip,
            alpha: 1.0,
            rise: 0.0,
            dt,
            calm,
        }
    }

    /// What a quiet button is made of.
    fn quiet(&self, hovered: bool) -> Color {
        if self.scene.pool.is_none() {
            return self.inks.ink.with_alpha(if hovered { 36 } else { 22 });
        }
        let water = self.inks.water;
        let more = if hovered { water.a / 3 } else { 0 };
        water.with_alpha(water.a.saturating_add(more))
    }

    /// A subtle card for grouped options or readouts.
    pub fn card(&mut self, rect: Rect, radius: f32) {
        if self.inks.glare < 0.35 {
            self.glass_card(rect, radius);
            return;
        }
        let color = if self.scene.pool.is_none() {
            self.inks.ink.with_alpha(18)
        } else {
            self.inks.plate.with_alpha(165)
        };
        self.plate(rect, radius, Finish::Flat(color), 1.0);
    }

    /// A smoked dark visionOS floating glass window.
    pub fn glass_window(&mut self, rect: Rect, radius: f32) {
        self.plate(rect, radius, Finish::GlassWindow, 1.0);
    }

    /// An elevated visionOS sub-card inside a floating glass window.
    pub fn glass_card(&mut self, rect: Rect, radius: f32) {
        self.plate(rect, radius, Finish::GlassCard, 1.0);
    }

    /// The liquid of the look.
    pub fn matter(&self) -> &Matter {
        &self.scene.matter
    }

    /// Where the window was pressed this frame, if it was not on a control.
    pub fn loose(&self) -> Option<Point> {
        self.input
            .pointer
            .filter(|_| self.input.pressed && self.mem.active.is_none())
    }

    /// Ends the frame.
    pub fn end(self) {
        let mem = self.mem;
        std::mem::swap(&mut mem.order, &mut mem.next_order);
        if !self.input.held {
            mem.active = None;
            mem.drag = None;
        }
        let used = std::mem::take(&mut mem.used);
        mem.springs.retain(|id, _| used.contains(id));
        mem.used = used;
        if mem.focus.is_some_and(|f| !mem.order.contains(&f)) {
            mem.focus = None;
        }
    }

    /// Everything drawn inside `body` comes in `alpha` and `rise` units lower.
    pub fn entering<R>(&mut self, alpha: f32, rise: f32, body: impl FnOnce(&mut Self) -> R) -> R {
        let before = (self.alpha, self.rise);
        self.alpha *= alpha;
        self.rise += rise;
        let result = body(self);
        (self.alpha, self.rise) = before;
        result
    }

    /// A number that follows `target` on a spring of its own.
    pub fn follow(&mut self, id: Id, target: f32, frequency: f32, damping: f32) -> f32 {
        let spring = self
            .mem
            .springs
            .entry(id)
            .or_insert_with(|| Spring::new(target, frequency, damping));
        spring.target = target;
        let tolerance = if target.abs() > 4.0 { 0.04 } else { 0.002 };
        if self.mem.used.insert(id) {
            self.mem.moving |= spring.run(self.dt, self.calm, tolerance);
        }
        spring.x
    }

    /// Makes something pressable. `round`: only inside the circle that fits.
    pub fn touch(&mut self, id: Id, rect: Rect, round: bool) -> Response {
        self.mem.next_order.push(id);
        self.mem.rects.insert(id, rect);
        let over = self.input.pointer.is_some_and(|p| {
            let inside = if round {
                let c = rect.center();
                (p.x - c.x).hypot(p.y - c.y) <= rect.w.min(rect.h) * 0.5
            } else {
                rect.contains(p)
            };
            inside && self.clip.contains(p)
        });
        if over && self.input.pressed && self.mem.active.is_none() {
            self.mem.active = Some(id);
        }
        let mine = self.mem.active == Some(id);
        let hovered = over && (mine || self.mem.active.is_none());
        self.mem.hand |= hovered || mine;
        let focused = self.mem.focus == Some(id);
        let key = focused
            && self
                .input
                .keys
                .iter()
                .any(|k| matches!(k, Key::Enter | Key::Space));
        Response {
            hovered,
            held: mine && self.input.held,
            clicked: (mine && self.input.released && over) || key,
            focused: focused && self.mem.show_focus,
        }
    }

    /// Steps the keyboard asked of a focused control: left and up are -1.
    fn steps(&self, response: Response) -> i32 {
        if !response.focused {
            return 0;
        }
        self.input
            .keys
            .iter()
            .map(|key| match key {
                Key::Left | Key::Up => -1,
                Key::Right | Key::Down => 1,
                _ => 0,
            })
            .sum()
    }

    // -------------------------------------------------------------- drawing

    /// A plate, moved and faded like everything around it.
    pub fn plate(&mut self, rect: Rect, radius: f32, finish: Finish, alpha: f32) {
        self.scene.items.push(Item::Plate(Plate {
            rect: rect.translate(0.0, self.rise),
            radius,
            finish,
            alpha: alpha * self.alpha,
            clip: self.clip,
        }));
    }

    /// The ring of the keyboard's place.
    pub fn ring(&mut self, rect: Rect, radius: f32, response: Response) {
        if response.focused {
            self.plate(rect, radius, Finish::Ring, 1.0);
        }
    }

    /// A line between rows, two units thick.
    pub fn rule(&mut self, x: f32, y: f32, w: f32) {
        let color = self.inks.ink.with_alpha(40);
        self.plate(Rect::new(x, y - 1.0, w, 2.0), 0.0, Finish::Flat(color), 1.0);
    }

    fn set(&mut self, run: Run, x: f32, baseline: f32, color: Color, alpha: f32) {
        self.scene.items.push(Item::Text(Text {
            run,
            at: Point::new(x, baseline + self.rise),
            color,
            alpha: alpha * self.alpha,
            clip: self.clip,
            snap: true,
        }));
    }

    fn run(&self, text: &str, style: Type) -> Run {
        self.glyphs.run(text, style, self.fonts, self.scene.scale)
    }

    /// Width of `text`.
    pub fn width(&mut self, text: &str, style: Type) -> f32 {
        let run = self.run(text, style);
        self.glyphs.width(&run) / self.scene.scale
    }

    /// One line in `rect`, centered on its height and cut with «…» if it does not fit. `align` is
    /// 0 for the left, 0.5 for the middle and 1 for the right. Returns the width used.
    pub fn line(&mut self, rect: Rect, align: f32, text: &str, style: Type, color: Color) -> f32 {
        let scale = self.scene.scale;
        let run = self.run(text, style);
        let run = self.glyphs.shorten(&run, rect.w * scale);
        let width = self.glyphs.width(&run) / scale;
        let cap = self.glyphs.cap_height(&run) / scale;
        let x = rect.x + (rect.w - width) * align;
        self.set(run, x, rect.center().y + cap * 0.5, color, 1.0);
        width
    }

    /// Height of `text` in a column `w` wide.
    pub fn height(&mut self, text: &str, style: Type, w: f32) -> f32 {
        let run = self.run(text, style);
        let lines = self.glyphs.wrap(&run, w * self.scene.scale).len();
        lines as f32 * style.line
    }

    /// Lines of text from the top of `at`, `at.w` wide. Returns their height.
    pub fn words(&mut self, at: Rect, align: f32, text: &str, style: Type, color: Color) -> f32 {
        let scale = self.scene.scale;
        let run = self.run(text, style);
        let lines = self.glyphs.wrap(&run, at.w * scale);
        for (i, line) in lines.iter().enumerate() {
            let row = Rect::new(at.x, at.y + i as f32 * style.line, at.w + 2.0, style.line);
            if row.bottom() < self.clip.y || row.y > self.clip.bottom() || line.is_empty() {
                continue;
            }
            self.line(row, align, line, style, color);
        }
        lines.len() as f32 * style.line
    }

    /// A title in the main ink, its lines of about the same length.
    pub fn title(&mut self, at: Rect, align: f32, text: &str, style: Type) -> f32 {
        self.even(at, align, text, style, self.inks.ink)
    }

    /// Lines of about the same length, so no word is left alone in the last one.
    pub fn even(&mut self, at: Rect, align: f32, text: &str, style: Type, color: Color) -> f32 {
        let lines = self.height(text, style, at.w);
        // Never narrower than a word, or it would be broken.
        let word = text
            .split_whitespace()
            .map(|word| self.width(word, style))
            .fold(0.0_f32, f32::max);
        let (mut narrow, mut wide) = ((word + 1.0).min(at.w), at.w);
        if self.height(text, style, narrow) <= lines {
            wide = narrow;
        }
        for _ in 0..7 {
            let middle = (narrow + wide) * 0.5;
            if self.height(text, style, middle) > lines {
                narrow = middle;
            } else {
                wide = middle;
            }
        }
        let x = at.x + (at.w - wide) * align;
        let at = Rect::new(x, at.y, wide + 1.0, at.h);
        self.words(at, align, text, style, color)
    }

    /// An icon centered on a point.
    pub fn icon(&mut self, icon: Icon, size: f32, x: f32, y: f32, color: Color) {
        let run = icon_run(icon, size, self.scene.scale);
        self.set(run, x, y, color, 1.0);
    }

    // -------------------------------------------------------------- controls

    /// A button. True when pressed.
    pub fn button(
        &mut self,
        name: &str,
        rect: Rect,
        label: &str,
        kind: Button,
        enabled: bool,
    ) -> bool {
        let id = id(name);
        if !enabled {
            self.mem.rects.insert(id, rect);
        }
        let response = if enabled {
            self.touch(id, rect, false)
        } else {
            Response::default()
        };
        let vision = self.inks.glare < 0.35;
        let (sx, sy) = if vision {
            if response.held && response.hovered {
                (0.975, 0.975)
            } else if response.hovered {
                (1.015, 1.015)
            } else {
                (1.0, 1.0)
            }
        } else if response.held {
            (0.955, 1.035)
        } else if response.hovered {
            (1.03, 0.98)
        } else {
            (1.0, 1.0)
        };
        let (freq, damp) = if vision { (4.2, 0.94) } else { (2.8, 0.42) };
        let sx = self.follow(child(id, "x"), sx, freq, damp);
        let sy = self.follow(child(id, "y"), sy, freq, damp);
        let c = rect.center();
        let shape = Rect::new(
            c.x - rect.w * sx * 0.5,
            c.y - rect.h * sy * 0.5,
            rect.w * sx,
            rect.h * sy,
        );
        let radius = shape.h * 0.5;
        let (finish, ink) = match kind {
            Button::Go => (Finish::Go, self.inks.go_ink),
            Button::Quiet => {
                let color = self.quiet(response.hovered);
                (Finish::Flat(color), self.inks.ink)
            }
            Button::Sure => (Finish::Flat(self.inks.bad), self.inks.on_bad),
        };
        let alpha = if enabled { 1.0 } else { 0.55 };
        self.entering(alpha, 0.0, |kit| {
            kit.plate(shape, radius, finish, 1.0);
            let style = label_type(rect.h);
            kit.line(rect.inset_xy(10.0, 0.0), 0.5, label, style, ink);
        });
        self.ring(shape, radius, response);
        response.clicked
    }

    /// Width of a button that says `label`.
    pub fn button_width(&mut self, label: &str, height: f32) -> f32 {
        let pad = if height > 48.0 { 30.0 } else { 20.0 };
        let style = label_type(height);
        (self.width(label, style) + pad * 2.0).round()
    }

    /// Options in a hollow; the chosen one is a pill of liquid that flows to the next.
    pub fn select(
        &mut self,
        name: &str,
        rect: Rect,
        options: &[&str],
        chosen: Option<usize>,
    ) -> Option<usize> {
        if options.is_empty() {
            return None;
        }
        let id = id(name);
        let response = self.touch(id, rect, false);
        let radius = rect.h * 0.5;
        self.plate(rect, radius, Finish::Pool, 1.0);
        let inner = rect.inset(4.0);
        let column = inner.w / options.len().max(1) as f32;
        let over = self
            .input
            .pointer
            .filter(|_| response.hovered)
            .map(|p| (((p.x - inner.x) / column) as usize).min(options.len() - 1));
        if let Some(chosen) = chosen {
            let (freq, damp) = if self.inks.glare < 0.35 {
                (4.6, 0.96)
            } else {
                (2.1, 0.62)
            };
            let x = self.follow(child(id, "x"), chosen as f32, freq, damp);
            let pill = Rect::new(inner.x + column * x, inner.y, column, inner.h);
            self.plate(pill.intersect(inner), inner.h * 0.5, Finish::Liquid, 1.0);
        }
        for (i, option) in options.iter().enumerate() {
            let cell = Rect::new(inner.x + column * i as f32, inner.y, column, inner.h);
            let (style, ink) = if chosen == Some(i) {
                (BODY.bold(), self.inks.liquid_ink)
            } else if over == Some(i) {
                (BODY, self.inks.ink)
            } else {
                (BODY, self.inks.dim)
            };
            self.line(cell.inset_xy(8.0, 0.0), 0.5, option, style, ink);
        }
        self.ring(rect, radius, response);
        self.pick(response, over, options.len(), chosen)
    }

    /// The option a click or an arrow asks for, if it is another one.
    fn pick(
        &self,
        response: Response,
        over: Option<usize>,
        count: usize,
        chosen: Option<usize>,
    ) -> Option<usize> {
        if count == 0 {
            return None;
        }
        let steps = self.steps(response);
        let asked = if steps != 0 {
            let from = chosen.map_or(-1, |c| c as i32);
            Some((from + steps).clamp(0, count as i32 - 1) as usize)
        } else if response.clicked {
            over
        } else {
            None
        };
        asked.filter(|&a| chosen != Some(a))
    }

    /// Columns to choose from, without any drawing: something else shows them. Returns the touch,
    /// the column under the pointer and the one asked for.
    pub fn columns(
        &mut self,
        name: &str,
        rect: Rect,
        count: usize,
        chosen: Option<usize>,
    ) -> (Response, Option<usize>, Option<usize>) {
        let response = self.touch(id(name), rect, false);
        if count == 0 {
            return (response, None, None);
        }
        let column = rect.w / count.max(1) as f32;
        let over = self
            .input
            .pointer
            .filter(|_| response.hovered)
            .map(|p| (((p.x - rect.x) / column) as usize).min(count - 1));
        (response, over, self.pick(response, over, count, chosen))
    }

    /// Measured steps on a line; a drop marks the chosen one.
    pub fn stops(
        &mut self,
        name: &str,
        rect: Rect,
        options: &[&str],
        chosen: Option<usize>,
    ) -> Option<usize> {
        if options.is_empty() {
            return None;
        }
        let id = id(name);
        let response = self.touch(id, rect, false);
        let column = rect.w / options.len().max(1) as f32;
        let track = Rect::new(rect.x + column * 0.5, rect.y + 14.0, rect.w - column, 4.0);
        self.plate(track, 2.0, Finish::Pool, 1.0);
        let over = self
            .input
            .pointer
            .filter(|_| response.hovered)
            .map(|p| (((p.x - rect.x) / column) as usize).min(options.len() - 1));
        for (i, option) in options.iter().enumerate() {
            let x = rect.x + column * (i as f32 + 0.5);
            let here = chosen == Some(i);
            let size = if over == Some(i) { 14.0 } else { 10.0 };
            if !here {
                let dot = Rect::new(x - size * 0.5, rect.y + 16.0 - size * 0.5, size, size);
                let color = self.inks.ink.with_alpha(115);
                self.plate(dot, size * 0.5, Finish::Flat(color), 1.0);
            }
            let label = Rect::new(x - column * 0.5, rect.y + 32.0, column, 24.0);
            let (style, ink) = if here {
                (BODY.bold(), self.inks.ink)
            } else {
                (BODY, self.inks.dim)
            };
            self.line(label, 0.5, option, style, ink);
        }
        if let Some(chosen) = chosen {
            let at = self.follow(child(id, "x"), chosen as f32, 2.1, 0.62);
            let grow = if response.hovered && over == Some(chosen) {
                1.1
            } else {
                1.0
            };
            let grow = self.follow(child(id, "r"), grow, 2.8, 0.42);
            let r = 14.0 * grow;
            let x = rect.x + column * (at + 0.5);
            let drop = Rect::new(x - r, rect.y + 16.0 - r, r * 2.0, r * 2.0);
            self.plate(drop, r, Finish::Liquid, 1.0);
        }
        self.ring(rect, 14.0, response);
        self.pick(response, over, options.len(), chosen)
    }

    /// A channel filled up to `value`, with marks under it. Returns the value it shows and, when
    /// the user lets go, the one to keep.
    pub fn ruler(
        &mut self,
        name: &str,
        rect: Rect,
        value: f32,
        range: (f32, f32),
        marks: &[f32],
    ) -> (f32, Option<f32>) {
        let id = id(name);
        let response = self.touch(id, Rect::new(rect.x, rect.y - 6.0, rect.w, 44.0), false);
        let track = Rect::new(rect.x + 16.0, rect.y + 8.0, rect.w - 32.0, 16.0);
        let span = (range.1 - range.0).max(1e-4);
        let value = if value.is_finite() {
            value.clamp(range.0, range.1)
        } else {
            range.0
        };
        let mut shown = value;
        let mut keep = None;
        if self.mem.active == Some(id) {
            if let Some(p) = self.input.pointer {
                if self.input.held || self.input.released {
                    let t = ((p.x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0);
                    shown = (range.0 + t * span).round().clamp(range.0, range.1);
                    self.mem.drag = Some((id, shown));
                }
            } else if self.input.held || self.input.released {
                if let Some((_, dragged)) = self.mem.drag.filter(|(drag_id, _)| *drag_id == id) {
                    shown = dragged.clamp(range.0, range.1);
                }
            }
            if self.input.released {
                keep = self.mem.drag.map(|(_, v)| v).filter(|v| *v != value);
            }
        }
        if response.focused {
            let mut to = value;
            for key in &self.input.keys {
                to = match key {
                    Key::Left | Key::Down => to - 1.0,
                    Key::Right | Key::Up => to + 1.0,
                    Key::PageDown => to - 10.0,
                    Key::PageUp => to + 10.0,
                    Key::Home => range.0,
                    Key::End => range.1,
                    _ => to,
                }
                .clamp(range.0, range.1);
            }
            if to != value {
                (shown, keep) = (to, Some(to));
            }
        }
        let target_t = ((shown - range.0) / span).clamp(0.0, 1.0);
        let t = self
            .follow(child(id, "x"), target_t, 4.2, 0.8)
            .clamp(0.0, 1.0);
        let x = track.x + track.w * t;
        let channel = Rect::new(track.x - 8.0, track.y, track.w + 16.0, track.h);
        self.plate(channel, 8.0, Finish::Pool, 1.0);
        let full = Rect::new(channel.x, channel.y, x - channel.x + 4.0, channel.h);
        self.plate(full, 8.0, Finish::Liquid, 1.0);
        let grow = if response.held {
            1.18
        } else if response.hovered {
            1.08
        } else {
            1.0
        };
        let grow = self.follow(child(id, "r"), grow, 2.8, 0.42);
        let r = 16.0 * grow;
        let bead = Rect::new(x - r, track.y + 8.0 - r, r * 2.0, r * 2.0);
        self.plate(bead, r, Finish::Liquid, 1.0);
        self.ring(bead, r, response);
        for mark in marks {
            let x = track.x + track.w * (mark - range.0) / span;
            let cell = Rect::new(x - 24.0, rect.y + 36.0, 48.0, 20.0);
            let ink = self.inks.dim;
            self.line(cell, 0.5, &format!("{mark:.0}"), SMALL.tabular(), ink);
        }
        (shown, keep)
    }

    /// A name and a droplet switch at the right of `rect`. True when the user flipped it.
    pub fn switch(&mut self, name: &str, rect: Rect, label: &str, on: bool) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let channel = Rect::new(
            rect.right() - 56.0,
            (rect.center().y - 16.0).round(),
            56.0,
            32.0,
        );
        let words = Rect::new(rect.x, rect.y, rect.w - 70.0, rect.h);
        let ink = self.inks.ink;
        self.line(words, 0.0, label, BODY, ink);
        self.plate(channel, 16.0, Finish::Pool, 1.0);
        let t = self.follow(
            child(id, "x"),
            f32::from(u8::from(on)),
            if self.inks.glare < 0.35 { 4.4 } else { 2.6 },
            if self.inks.glare < 0.35 { 0.95 } else { 0.6 },
        );
        self.plate(channel, 16.0, Finish::Channel, t.clamp(0.0, 1.0));
        let wide = if response.hovered { 28.0 } else { 24.0 };
        let wide = self.follow(child(id, "w"), wide, 3.5, 0.8);
        let x = channel.x + 4.0 + (channel.w - 8.0 - wide) * t;
        self.plate(
            Rect::new(x, channel.y + 4.0, wide, 24.0),
            12.0,
            Finish::Knob,
            1.0,
        );
        self.ring(channel, 16.0, response);
        response.clicked
    }

    /// The four looks as drops of their own liquid; the chosen one is bigger.
    pub fn looks(&mut self, rect: Rect, names: &[&str], chosen: usize) -> Option<usize> {
        if names.is_empty() {
            return None;
        }
        let id = id("look");
        let response = self.touch(id, rect, false);
        let column = rect.w / names.len().max(1) as f32;
        let over = self
            .input
            .pointer
            .filter(|_| response.hovered)
            .map(|p| (((p.x - rect.x) / column) as usize).min(names.len() - 1));
        for (i, name) in names.iter().enumerate() {
            let x = rect.x + column * (i as f32 + 0.5);
            let here = chosen == i;
            let target = if here {
                26.0
            } else if over == Some(i) {
                23.0
            } else {
                20.0
            };
            let r = self.follow(child(id, name), target, 2.4, 0.4);
            let drop = Rect::new(x - r, rect.y + 28.0 - r, r * 2.0, r * 2.0);
            self.plate(drop, r, Finish::Sample(i), 1.0);
            if here {
                self.ring(drop, r, response);
            }
            let label = Rect::new(x - column * 0.5, rect.y + 60.0, column, 0.0);
            let (style, ink) = if here {
                (NAME.bold(), self.inks.ink)
            } else {
                (NAME, self.inks.dim)
            };
            self.words(label, 0.5, name, style, ink);
        }
        self.pick(response, over, names.len(), Some(chosen))
    }

    /// A part of the page that scrolls. `body` draws from the given top and returns the bottom.
    /// With `stick`, it stays at the end while the end is what is being looked at (a log).
    pub fn scroller(
        &mut self,
        name: &str,
        rect: Rect,
        stick: bool,
        body: impl FnOnce(&mut Self, Rect) -> f32,
    ) {
        let id = id(name);
        self.mem.next_order.push(id);
        self.mem.rects.insert(id, rect);
        let known = self.mem.heights.get(&id).copied().unwrap_or(0.0);
        let most = (known - rect.h).max(0.0);
        let first = !self.mem.scrolls.contains_key(&id);
        let mut at = self.mem.scrolls.get(&id).copied().unwrap_or(0.0);
        let over = self.input.pointer.is_some_and(|p| rect.contains(p));
        if over {
            at += self.input.scroll;
        }
        let focused = self.mem.focus == Some(id);
        if focused {
            for key in &self.input.keys {
                at += match key {
                    Key::Up => -40.0,
                    Key::Down => 40.0,
                    Key::PageUp => -rect.h * 0.9,
                    Key::PageDown | Key::Space => rect.h * 0.9,
                    Key::Home => -known,
                    Key::End => known,
                    _ => 0.0,
                };
            }
        }
        // The thumb.
        let thumb = (rect.h * rect.h / known.max(1.0)).clamp(36.0, rect.h);
        let lane = Rect::new(rect.right() - 12.0, rect.y, 12.0, rect.h);
        if most > 0.0 {
            let grip = child(id, "grip");
            let y = rect.y + (rect.h - thumb) * (at.clamp(0.0, most) / most);
            if let Some(p) = self.input.pointer {
                if self.input.pressed && lane.contains(p) && self.mem.active.is_none() {
                    self.mem.active = Some(grip);
                    let on = (y..=y + thumb).contains(&p.y);
                    self.mem.grab = if on { p.y - y } else { thumb * 0.5 };
                }
                if self.mem.active == Some(grip) {
                    let y = p.y - self.mem.grab - rect.y;
                    at = y / (rect.h - thumb).max(1.0) * most;
                }
            }
        }
        at = at.clamp(0.0, most);
        let was_at_end = at >= most - 1.0;
        let outer = self.clip;
        self.clip = outer.intersect(rect);
        let lane = if most > 0.0 { 20.0 } else { 0.0 };
        let inside = Rect::new(rect.x, rect.y - at, rect.w - lane, rect.h);
        let bottom = body(self, inside);
        self.clip = outer;
        let total = bottom - inside.y;
        let now_most = (total - rect.h).max(0.0);
        if stick && (first || was_at_end) && self.mem.active.is_none() {
            let follow = at.max(now_most);
            if follow > at + 0.5 {
                // Laid out with the old height: draw again with the new one.
                self.mem.moving = true;
            }
            at = follow;
        }
        self.mem.heights.insert(id, total);
        self.mem.scrolls.insert(id, at.min(now_most));
        if now_most > 0.0 {
            let thumb = (rect.h * rect.h / total).clamp(36.0, rect.h);
            let y = rect.y + (rect.h - thumb) * (at.min(now_most) / now_most);
            let hot = over
                && self
                    .input
                    .pointer
                    .is_some_and(|p| p.x >= rect.right() - 12.0);
            let w = if hot { 8.0 } else { 5.0 };
            let bar = Rect::new(rect.right() - 4.0 - w * 0.5, y, w, thumb);
            let color = self.inks.ink.with_alpha(if hot { 130 } else { 80 });
            self.plate(bar, w * 0.5, Finish::Flat(color), 1.0);
        }
        if focused && self.mem.show_focus {
            let around = rect.inset(-2.0);
            self.plate(around, 12.0, Finish::Ring, 1.0);
        }
    }

    /// Forgets where a scroller was, so it starts at the top.
    pub fn rewind(&mut self, name: &str) {
        self.mem.scrolls.remove(&id(name));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::look::Look;
    use snail_ui::Appearance;

    struct Bench {
        mem: Memory,
        glyphs: Glyphs,
    }

    impl Bench {
        fn new() -> Self {
            Self {
                mem: Memory::default(),
                glyphs: Glyphs::new().unwrap(),
            }
        }

        fn frame<R>(&mut self, input: Input, body: impl FnOnce(&mut Kit<'_>) -> R) -> R {
            let look = Look::of(Appearance::Nacar);
            let mut scene = Scene {
                size: (1100.0, 720.0),
                scale: 1.0,
                time: 0.0,
                matter: look.matter,
                inks: look.inks,
                drops: Vec::new(),
                pool: None,
                items: Vec::new(),
            };
            let mut kit = Kit::begin(
                &mut self.mem,
                &input,
                &mut self.glyphs,
                &mut scene,
                0,
                1.0 / 60.0,
                false,
            );
            let result = body(&mut kit);
            kit.end();
            result
        }
    }

    fn at(x: f32, y: f32) -> Input {
        Input {
            pointer: Some(Point::new(x, y)),
            ..Input::default()
        }
    }

    fn key(key: Key) -> Input {
        Input {
            keys: vec![key],
            ..Input::default()
        }
    }

    const RECT: Rect = Rect::new(100.0, 100.0, 200.0, 50.0);

    #[test]
    fn a_click_needs_press_and_release_on_the_same_button_and_a_fast_one_counts() {
        let mut bench = Bench::new();
        let mut go =
            |input: Input| bench.frame(input, |kit| kit.button("go", RECT, "Go", Button::Go, true));
        let press = |x, y| Input {
            pressed: true,
            held: true,
            ..at(x, y)
        };
        let release = |x, y| Input {
            released: true,
            ..at(x, y)
        };
        assert!(!go(press(150.0, 120.0)));
        assert!(go(release(150.0, 120.0)));
        assert!(!go(at(150.0, 120.0)), "only once");
        go(press(150.0, 120.0));
        assert!(!go(release(500.0, 500.0)), "let go outside");
        go(press(500.0, 500.0));
        assert!(!go(release(150.0, 120.0)), "pressed outside");
        let fast = Input {
            pressed: true,
            released: true,
            ..at(150.0, 120.0)
        };
        assert!(go(fast), "down and up between two frames");
        let disabled = bench.frame(
            Input {
                pressed: true,
                released: true,
                ..at(150.0, 120.0)
            },
            |kit| kit.button("go", RECT, "Go", Button::Go, false),
        );
        assert!(!disabled);
    }

    #[test]
    fn the_keyboard_reaches_every_control_in_order_and_presses_it() {
        let mut bench = Bench::new();
        let page = |kit: &mut Kit<'_>| {
            let a = kit.button("a", RECT, "A", Button::Go, true);
            let b = kit.switch("b", RECT.translate(0.0, 60.0), "B", false);
            (a, b)
        };
        bench.frame(Input::default(), page);
        bench.frame(key(Key::Tab), page);
        assert!(bench.mem.has_focus("a"));
        assert_eq!(bench.frame(key(Key::Enter), page), (true, false));
        bench.frame(key(Key::Tab), page);
        assert_eq!(bench.frame(key(Key::Space), page), (false, true));
        bench.frame(key(Key::Tab), page);
        assert!(bench.mem.has_focus("a"), "round again");
        bench.frame(key(Key::BackTab), page);
        assert!(bench.mem.has_focus("b"));
        bench.frame(key(Key::Escape), page);
        assert_eq!(bench.frame(key(Key::Enter), page), (false, false));
    }

    #[test]
    fn choices_answer_to_the_mouse_and_the_arrows() {
        let mut bench = Bench::new();
        let options = ["uno", "dos", "tres"];
        let pick = |bench: &mut Bench, input, chosen| {
            bench.frame(input, |kit| kit.select("s", RECT, &options, chosen))
        };
        let click = |x| Input {
            pressed: true,
            released: true,
            ..at(x, 120.0)
        };
        assert_eq!(pick(&mut bench, click(280.0), Some(0)), Some(2));
        assert_eq!(pick(&mut bench, click(110.0), Some(0)), None, "the same");
        assert_eq!(pick(&mut bench, click(200.0), None), Some(1));
        pick(&mut bench, key(Key::Tab), Some(1));
        assert_eq!(pick(&mut bench, key(Key::Right), Some(1)), Some(2));
        assert_eq!(pick(&mut bench, key(Key::Left), Some(1)), Some(0));
        assert_eq!(pick(&mut bench, key(Key::Left), Some(0)), None, "the end");
    }

    #[test]
    fn a_ruler_follows_the_drag_and_keeps_only_the_last_value() {
        let mut bench = Bench::new();
        let mut ruler = |input| {
            bench.frame(input, |kit| {
                kit.ruler("r", RECT, 65.0, (1.0, 100.0), &[1.0, 50.0, 100.0])
            })
        };
        let drag = |x, pressed| Input {
            pressed,
            held: true,
            ..at(x, 110.0)
        };
        let (shown, keep) = ruler(drag(200.0, true));
        assert!((shown - 51.0).abs() < 1.5 && keep.is_none(), "{shown}");
        let (shown, keep) = ruler(drag(900.0, false));
        assert_eq!((shown, keep), (100.0, None), "outside still drags");
        let up = Input {
            released: true,
            ..at(900.0, 400.0)
        };
        assert_eq!(ruler(up).1, Some(100.0));
        assert_eq!(ruler(Input::default()), (65.0, None));
        ruler(key(Key::Tab));
        assert_eq!(ruler(key(Key::Right)).1, Some(66.0));
        assert_eq!(ruler(key(Key::PageDown)).1, Some(55.0));
        assert_eq!(ruler(key(Key::End)).1, Some(100.0));
    }

    #[test]
    fn titles_are_balanced_without_breaking_words() {
        let mut bench = Bench::new();
        let style = Type::new(Face::Title, 46.0, 52.0).bold();
        for w in [330.0, 380.0, 420.0, 700.0] {
            for text in [
                "Esperando al visor",
                "Servidor detenido",
                "El gestor del servidor no responde",
                "Ya hay otro servidor en marcha",
            ] {
                let seen = bench.frame(Input::default(), |kit| {
                    kit.title(Rect::new(0.0, 0.0, w, 0.0), 0.0, text, style);
                    kit.scene.words()
                });
                assert_eq!(seen.join(" "), text, "{w}");
            }
        }
    }

    #[test]
    fn a_log_stays_at_its_end_until_the_user_goes_up() {
        let mut bench = Bench::new();
        let seen = std::cell::Cell::new(0.0);
        let mut show = |input, height: f32| {
            bench.frame(input, |kit| {
                kit.scroller("log", RECT, true, |_, inside| {
                    seen.set(inside.y);
                    inside.y + height
                });
            });
        };
        show(Input::default(), 400.0);
        show(Input::default(), 400.0);
        assert_eq!(seen.get(), RECT.y - 350.0);
        show(Input::default(), 440.0);
        show(Input::default(), 440.0);
        assert_eq!(seen.get(), RECT.y - 390.0, "new lines are followed");
        let up = Input {
            scroll: -100.0,
            ..at(150.0, 120.0)
        };
        show(up, 440.0);
        show(Input::default(), 500.0);
        show(Input::default(), 500.0);
        assert_eq!(seen.get(), RECT.y - 290.0, "reading: it stays put");
    }
}
