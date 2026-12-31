//! The controls of the panel. A page is a function that runs once per frame: each call draws its
//! control into the [`Scene`] and says what the user did with it.
//!
//! Everything answers on the press, not on the release, and moves on critically damped springs
//! that start from where the thing is: any motion can be turned round halfway.

use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hash, Hasher};

use snail_ui::{Color, Point, Rect};

use crate::glyphs::{icon_run, Face, Glyphs, Icon, Run, Type};
use crate::look::{mix, Inks};
use crate::scene::{Finish, Item, Plate, Scene, Text, Visor};
use crate::spring::Spring;

/// Text of the page.
pub const BODY: Type = Type::new(Face::Text, 15.0, 21.0);
/// Notes under a name.
pub const SMALL: Type = Type::new(Face::Text, 13.0, 18.0);
/// Commands and the log.
pub const CODE: Type = Type::new(Face::Mono, 12.0, 18.0);
/// Title of a module.
pub const HEAD: Type = Type::new(Face::Text, 14.0, 20.0).bold();
/// Title of a page.
pub const TITLE: Type = Type::new(Face::Title, 17.0, 21.0);
/// The pairing code.
pub const DIGIT: Type = Type::new(Face::Title, 34.0, 40.0);

/// Height of a button.
pub const BUTTON: f32 = 38.0;
/// Height of the segmented controls.
pub const SEGMENTS: f32 = 40.0;
/// Height of the slider, whose knob is as big.
pub const SLIDER: f32 = 34.0;
/// Oscillations per second of what moves from one place to another (a response of 0.3 s)...
const MOVE: f32 = 3.3;
/// ...and of what answers to a press.
const PRESS: f32 = 6.0;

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
    /// Fingers on a touchpad, in design units: positive moves the page up.
    pub scroll: f32,
    /// Notches of a wheel, in design units: the page glides there.
    pub wheel: f32,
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
    /// Where each scroller is going.
    scrolls: HashMap<Id, f32>,
    heights: HashMap<Id, f32>,
    rects: HashMap<Id, Rect>,
    /// The control the keyboard just reached, so its scroller brings it into view.
    reveal: Option<Rect>,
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

    /// The keyboard is on something.
    pub fn focused(&self) -> bool {
        self.focus.is_some()
    }

    /// Ends every motion, for a picture.
    pub fn settle(&mut self) {
        self.springs.values_mut().for_each(Spring::snap);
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
    clip: Rect,
    alpha: f32,
    shift: Point,
    dt: f32,
    calm: bool,
}

/// Looks of a button.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Button {
    /// The one to press.
    Go,
    /// The others.
    Quiet,
    /// One that destroys something, before and while it asks if you are sure.
    Sure,
}

impl<'a> Kit<'a> {
    /// Starts a frame. `dt` is the seconds since the last one and `calm` reduced motion.
    pub fn begin(
        mem: &'a mut Memory,
        input: &'a Input,
        glyphs: &'a mut Glyphs,
        scene: &'a mut Scene,
        dt: f32,
        calm: bool,
    ) -> Self {
        mem.moving = false;
        mem.hand = false;
        mem.reveal = None;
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
            clip,
            alpha: 1.0,
            shift: Point::new(0.0, 0.0),
            dt,
            calm,
        }
    }

    /// Where the panel was pressed this frame, if it was not on a control.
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

    /// Everything drawn inside `body` is faded to `alpha` and moved by `shift`.
    pub fn entering<R>(
        &mut self,
        alpha: f32,
        shift: Point,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let before = (self.alpha, self.shift);
        self.alpha *= alpha;
        self.shift = Point::new(self.shift.x + shift.x, self.shift.y + shift.y);
        let result = body(self);
        (self.alpha, self.shift) = before;
        result
    }

    /// Nothing drawn or pressed inside `body` is outside of `rect`.
    pub fn within<R>(&mut self, rect: Rect, body: impl FnOnce(&mut Self) -> R) -> R {
        let outer = self.clip;
        self.clip = outer.intersect(rect);
        let result = body(self);
        self.clip = outer;
        result
    }

    /// What `body` draws shrinks around the middle of `rect` while `response` is held.
    fn springy<R>(
        &mut self,
        id: Id,
        rect: Rect,
        response: Response,
        body: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let down = response.held && response.hovered && !self.calm;
        let size = self.follow(
            child(id, "press"),
            if down { 0.965 } else { 1.0 },
            PRESS,
            1.0,
        );
        let first = self.scene.items.len();
        let result = body(self);
        if size == 1.0 {
            return result;
        }
        let c = rect.center();
        let c = Point::new(c.x + self.shift.x, c.y + self.shift.y);
        let near = |p: Point| Point::new(c.x + (p.x - c.x) * size, c.y + (p.y - c.y) * size);
        let smaller = |r: Rect| {
            let at = near(Point::new(r.x, r.y));
            Rect::new(at.x, at.y, r.w * size, r.h * size)
        };
        for item in &mut self.scene.items[first..] {
            match item {
                Item::Plate(plate) => {
                    plate.rect = smaller(plate.rect);
                    plate.radius *= size;
                }
                Item::Visor(visor) => visor.rect = smaller(visor.rect),
                Item::Text(text) => {
                    text.at = near(text.at);
                    text.grow *= size;
                }
            }
        }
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

    /// [`Self::follow`] without overshoot, for what shows or hides: `0..=1`.
    pub fn shown(&mut self, name: &str, yes: bool) -> f32 {
        self.follow(id(name), f32::from(u8::from(yes)), MOVE, 1.0)
            .clamp(0.0, 1.0)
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
        let reached = [Key::Tab, Key::BackTab]
            .iter()
            .any(|k| self.input.keys.contains(k));
        if self.mem.focus == Some(id) && reached {
            self.mem.reveal = Some(rect);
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
            rect: rect.translate(self.shift.x, self.shift.y),
            radius,
            finish,
            alpha: alpha * self.alpha,
            clip: self.clip,
        }));
    }

    /// The ring of the keyboard's place.
    fn ring(&mut self, rect: Rect, radius: f32, response: Response) {
        if response.focused {
            self.plate(rect, radius, Finish::Ring(self.inks.blue), 1.0);
        }
    }

    /// A module on the panel.
    pub fn card(&mut self, rect: Rect, radius: f32) {
        self.plate(rect, radius, Finish::Fill(self.inks.card), 1.0);
    }

    /// A module as high as what `body` draws in it from the given top: `body` returns the bottom.
    pub fn group(&mut self, at: Rect, body: impl FnOnce(&mut Self, Rect) -> f32) -> f32 {
        self.soft_group(at, 1.0, body)
    }

    /// Like [`Kit::group`], with a softer translucent card surface (`alpha` in `0..=1`).
    pub fn soft_group(
        &mut self,
        at: Rect,
        alpha: f32,
        body: impl FnOnce(&mut Self, Rect) -> f32,
    ) -> f32 {
        let first = self.scene.items.len();
        self.plate(at, 18.0, Finish::Fill(self.inks.card), alpha);
        let bottom = body(self, at.inset_xy(16.0, 0.0));
        if let Some(Item::Plate(plate)) = self.scene.items.get_mut(first) {
            plate.rect.h = bottom - at.y;
        }
        bottom
    }

    /// A line between two rows.
    pub fn hair(&mut self, x: f32, y: f32, w: f32) {
        // One physical pixel, on a whole one.
        let s = self.scene.scale;
        let line = Rect::new(x, (y * s).round() / s, w, s.round().max(1.0) / s);
        self.plate(line, 0.0, Finish::Fill(self.inks.hair), 1.0);
    }

    /// The picture of the headset.
    pub fn visor(&mut self, rect: Rect, alpha: f32) {
        self.scene.items.push(Item::Visor(Visor {
            rect: rect.translate(self.shift.x, self.shift.y),
            alpha: alpha * self.alpha,
            clip: self.clip,
        }));
    }

    fn set(&mut self, run: Run, x: f32, baseline: f32, color: Color) {
        self.scene.items.push(Item::Text(Text {
            run,
            at: Point::new(x + self.shift.x, baseline + self.shift.y),
            color,
            alpha: self.alpha,
            grow: 1.0,
            clip: self.clip,
        }));
    }

    fn run(&self, text: &str, style: Type) -> Run {
        self.glyphs.run(text, style, self.scene.scale)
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
        self.set(run, x, rect.center().y + cap * 0.5, color);
        width
    }

    /// Height of `text` in a column `w` wide.
    pub fn height(&mut self, text: &str, style: Type, w: f32) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let run = self.run(text, style);
        let lines = self.glyphs.wrap(&run, w * self.scene.scale).len();
        lines as f32 * style.line
    }

    /// Lines of text from the top of `at`, `at.w` wide. Returns their height.
    pub fn words(&mut self, at: Rect, align: f32, text: &str, style: Type, color: Color) -> f32 {
        if text.is_empty() {
            return 0.0;
        }
        let scale = self.scene.scale;
        let run = self.run(text, style);
        let lines = self.glyphs.wrap(&run, at.w * scale);
        for (i, line) in lines.iter().enumerate() {
            let row = Rect::new(at.x, at.y + i as f32 * style.line, at.w + 2.0, style.line);
            let y = row.y + self.shift.y;
            if y + row.h < self.clip.y || y > self.clip.bottom() || line.is_empty() {
                continue;
            }
            self.line(row, align, line, style, color);
        }
        lines.len() as f32 * style.line
    }

    /// An icon centered on a point.
    pub fn icon(&mut self, icon: Icon, size: f32, at: Point, color: Color) {
        let run = icon_run(icon, size, self.scene.scale);
        self.set(run, at.x, at.y, color);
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
        let response = if enabled {
            self.touch(id, rect, false)
        } else {
            self.mem.rects.insert(id, rect);
            Response::default()
        };
        let hot = self.hot(id, response);
        let i = self.inks;
        let quiet = mix(i.quiet, i.quiet_hot, hot);
        let (back, ink) = match kind {
            Button::Go => (mix(i.go, Color::WHITE, hot * 0.08), i.on_go),
            Button::Quiet => (quiet, i.ink),
            Button::Sure => (quiet, i.bad),
        };
        let radius = rect.h * 0.5;
        let alpha = if enabled { 1.0 } else { 0.55 };
        self.springy(id, rect, response, |kit| {
            kit.entering(alpha, Point::new(0.0, 0.0), |kit| {
                kit.plate(rect, radius, Finish::Fill(back), 1.0);
                kit.line(rect.inset_xy(10.0, 0.0), 0.5, label, BODY.bold(), ink);
            });
            kit.ring(rect, radius, response);
        });
        response.clicked
    }

    /// A compact disclosure row that opens or closes extra details. True when pressed.
    pub fn disclosure(
        &mut self,
        name: &str,
        rect: Rect,
        label: &str,
        summary: &str,
        open: bool,
    ) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        let radius = 10.0;
        let fill_alpha = if open { 0.55 + 0.45 * hot } else { 0.85 * hot };
        let label_ink = if open || response.hovered {
            i.ink
        } else {
            i.dim
        };
        self.springy(id, rect, response, |kit| {
            if fill_alpha > 0.01 {
                kit.plate(rect, radius, Finish::Fill(i.quiet), fill_alpha);
            }
            let inner = rect.inset_xy(8.0, 0.0);
            let sum_w = if summary.is_empty() {
                0.0
            } else {
                kit.width(summary, SMALL.tabular()) + 10.0
            };
            let left = Rect::new(inner.x, inner.y, (inner.w - sum_w).max(0.0), inner.h);
            kit.line(left, 0.0, label, SMALL.bold(), label_ink);
            if !summary.is_empty() {
                let right = Rect::new(inner.right() - sum_w, inner.y, sum_w, inner.h);
                kit.line(right, 1.0, summary, SMALL.tabular(), i.dim);
            }
            kit.ring(rect, radius, response);
        });
        response.clicked
    }

    /// A subtle translucent "Show more / Show less" pill bar. True when pressed.
    pub fn more_bar(
        &mut self,
        name: &str,
        rect: Rect,
        label: &str,
        summary: &str,
        open: bool,
    ) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        let radius = rect.h * 0.5;
        let fill_alpha = if open {
            0.58 + 0.32 * hot
        } else {
            0.40 + 0.40 * hot
        };
        let label_ink = if open || response.hovered {
            i.ink
        } else {
            i.dim
        };
        self.springy(id, rect, response, |kit| {
            kit.plate(rect, radius, Finish::Fill(i.quiet), fill_alpha);
            let inner = rect.inset_xy(12.0, 0.0);
            let sum_w = if summary.is_empty() {
                0.0
            } else {
                kit.width(summary, SMALL.tabular()) + 10.0
            };
            let left = Rect::new(inner.x, inner.y, (inner.w - sum_w).max(0.0), inner.h);
            kit.line(left, 0.0, label, SMALL.bold(), label_ink);
            if !summary.is_empty() {
                let right = Rect::new(inner.right() - sum_w, inner.y, sum_w, inner.h);
                kit.line(right, 1.0, summary, SMALL.tabular(), i.dim);
            }
            kit.ring(rect, radius, response);
        });
        response.clicked
    }

    /// A row of a card that opens another page, with what is chosen there. True when pressed.
    pub fn opens(&mut self, name: &str, rect: Rect, icon: Icon, label: &str, value: &str) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        let around = rect.inset_xy(-8.0, 4.0);
        self.plate(around, 12.0, Finish::Fill(i.quiet), hot);
        let middle = rect.center().y;
        self.icon(icon, 21.0, Point::new(rect.x + 11.0, middle), i.ink);
        self.icon(
            Icon::Next,
            16.0,
            Point::new(rect.right() - 7.0, middle),
            i.dim,
        );
        let words = Rect::new(rect.x + 32.0, rect.y, rect.w - 52.0, rect.h);
        let used = self.line(words, 0.0, label, BODY, i.ink);
        let rest = Rect::new(words.x + used + 12.0, rect.y, words.w - used - 12.0, rect.h);
        self.line(rest, 1.0, value, BODY, i.dim);
        self.ring(around, 12.0, response);
        response.clicked
    }

    /// A row of a list where one is chosen, with a mark. True when another one is pressed.
    pub fn option(&mut self, name: &str, rect: Rect, label: &str, note: &str, on: bool) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        let around = rect.inset_xy(-8.0, 3.0);
        self.plate(around, 12.0, Finish::Fill(i.quiet), hot);
        let words = Rect::new(rect.x, rect.y, rect.w - 26.0, rect.h);
        let style = if on { BODY.bold() } else { BODY };
        let used = self.line(words, 0.0, label, style, i.ink);
        let rest = Rect::new(words.x + used + 12.0, rect.y, words.w - used - 12.0, rect.h);
        self.line(rest, 1.0, note, BODY, i.dim);
        let mark = self.follow(child(id, "mark"), f32::from(u8::from(on)), MOVE, 1.0);
        if mark > 0.004 {
            let at = Point::new(rect.right() - 9.0, rect.center().y);
            let ink = i.blue.with_alpha((255.0 * mark.clamp(0.0, 1.0)) as u8);
            self.icon(Icon::Check, 18.0, at, ink);
        }
        self.ring(around, 12.0, response);
        response.clicked && !on
    }
    /// Width of a button that says `label`.
    pub fn button_width(&mut self, label: &str) -> f32 {
        (self.width(label, BODY.bold()) + 36.0).ceil()
    }

    /// How much a control is lit because of the pointer, `0..=1`. It lights at once and goes out
    /// slowly.
    fn hot(&mut self, id: Id, response: Response) -> f32 {
        let on = response.hovered || response.held;
        let speed = if on { PRESS * 2.0 } else { MOVE };
        let hot = child(id, "hot");
        if let Some(spring) = self.mem.springs.get_mut(&hot) {
            spring.frequency = speed;
        }
        self.follow(hot, f32::from(u8::from(on)), speed, 1.0)
            .clamp(0.0, 1.0)
    }

    /// A round button that is on or off; `None` is neither, and waits. True when pressed.
    pub fn round(&mut self, name: &str, rect: Rect, icon: Icon, on: Option<bool>) -> bool {
        let id = id(name);
        let response = if on.is_some() {
            self.touch(id, rect, true)
        } else {
            self.mem.rects.insert(id, rect);
            Response::default()
        };
        let hot = self.hot(id, response);
        let target = f32::from(u8::from(on == Some(true)));
        let lit = self.follow(child(id, "on"), target, MOVE * 1.4, 1.0);
        let i = self.inks;
        let back = mix(mix(i.quiet, i.quiet_hot, hot), i.lit, lit);
        let ink = mix(i.ink, i.on_lit, lit);
        let alpha = if on.is_some() { 1.0 } else { 0.45 };
        self.springy(id, rect, response, |kit| {
            kit.entering(alpha, Point::new(0.0, 0.0), |kit| {
                kit.plate(rect, rect.w * 0.5, Finish::Fill(back), 1.0);
                kit.icon(icon, rect.w * 0.43, rect.center(), ink);
            });
            kit.ring(rect, rect.w * 0.5, response);
        });
        response.clicked
    }

    /// A tile that opens a page, with a dot when something there wants a look. True when pressed.
    pub fn tile(&mut self, name: &str, rect: Rect, icon: Icon, label: &str, dot: bool) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        self.springy(id, rect, response, |kit| {
            kit.card(rect, 18.0);
            kit.plate(rect, 18.0, Finish::Fill(i.quiet), hot);
            let c = rect.center();
            let at = Point::new(c.x, rect.y + 24.0);
            kit.icon(icon, 22.0, at, i.ink);
            if dot {
                let dot = Rect::new(at.x + 9.0, at.y - 13.0, 8.0, 8.0);
                kit.plate(dot, 4.0, Finish::Fill(i.orange), 1.0);
            }
            let words = Rect::new(rect.x + 2.0, rect.y + 40.0, rect.w - 4.0, 18.0);
            kit.line(words, 0.5, label, SMALL, i.ink);
            kit.ring(rect, 18.0, response);
        });
        response.clicked
    }

    /// The way back: an arrow and the name of this page. True when pressed.
    pub fn back(&mut self, rect: Rect, title: &str) -> bool {
        let id = id("back");
        let w = self.width(title, TITLE) + 46.0;
        let rect = Rect::new(rect.x, rect.y, w.min(rect.w), rect.h);
        let response = self.touch(id, rect, false);
        let hot = self.hot(id, response);
        let i = self.inks;
        let radius = rect.h * 0.5;
        self.springy(id, rect, response, |kit| {
            kit.plate(rect, radius, Finish::Fill(i.quiet), hot);
            kit.icon(
                Icon::Back,
                22.0,
                Point::new(rect.x + 18.0, rect.center().y),
                i.ink,
            );
            let words = Rect::new(rect.x + 32.0, rect.y, rect.w - 40.0, rect.h);
            kit.line(words, 0.0, title, TITLE, i.ink);
            kit.ring(rect, radius, response);
        });
        response.clicked
    }

    /// Options in a hollow; the chosen one is on a pill that slides to the next.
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
        let i = self.inks;
        self.plate(rect, radius, Finish::Fill(i.track), 1.0);
        let inner = rect.inset(3.0);
        let column = inner.w / options.len() as f32;
        let over = self
            .input
            .pointer
            .filter(|_| response.hovered)
            .map(|p| (((p.x - inner.x).max(0.0) / column) as usize).min(options.len() - 1));
        let pill = chosen.map(|chosen| {
            let x = self.follow(child(id, "x"), chosen as f32, MOVE, 1.0);
            // Pressing the chosen one sinks it, as a button.
            let down = response.held && over == Some(chosen) && !self.calm;
            let sink = self.follow(child(id, "sink"), f32::from(u8::from(down)), PRESS, 1.0);
            let pill = Rect::new(inner.x + column * x, inner.y, column, inner.h).inset(sink);
            let shade = i.shadow.with_alpha(40);
            let under = pill.translate(0.0, 1.0);
            self.plate(under, pill.h * 0.5, Finish::Shadow(shade, 3.0), 1.0);
            self.plate(pill, pill.h * 0.5, Finish::Fill(i.pill), 1.0);
            x
        });
        for (n, option) in options.iter().enumerate() {
            let cell = Rect::new(inner.x + column * n as f32, inner.y, column, inner.h);
            let rest = if over == Some(n) { i.ink } else { i.dim };
            // The words change color as the pill passes under them.
            let near = pill.map_or(0.0, |x| (1.0 - (x - n as f32).abs()).clamp(0.0, 1.0));
            let ink = mix(rest, i.pill_ink, near);
            let style = if chosen == Some(n) { HEAD } else { WORD };
            self.line(cell.inset_xy(4.0, 0.0), 0.5, option, style, ink);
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

    /// A thick slider. It sticks to the pointer while dragged, from where it was grabbed. Returns
    /// the value it shows and, when the user lets go, the one to keep.
    pub fn slider(
        &mut self,
        name: &str,
        rect: Rect,
        value: f32,
        range: (f32, f32),
    ) -> (f32, Option<f32>) {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let knob = rect.h;
        let lane = (rect.w - knob).max(1.0);
        let span = (range.1 - range.0).max(1e-4);
        let value = if value.is_finite() {
            value.clamp(range.0, range.1)
        } else {
            range.0
        };
        let center = |v: f32| rect.x + knob * 0.5 + lane * ((v - range.0) / span).clamp(0.0, 1.0);
        let mut shown = value;
        let mut keep = None;
        if self.mem.active == Some(id) {
            if let Some(p) = self.input.pointer {
                if self.input.pressed {
                    let off = p.x - center(value);
                    self.mem.grab = if off.abs() <= knob * 0.5 { off } else { 0.0 };
                    self.mem.drag = None;
                }
                // A press on the knob that does not move leaves the value alone.
                let x = p.x - self.mem.grab;
                if self.mem.drag.is_some() || (x - center(value)).abs() > 0.5 {
                    let t = ((x - rect.x - knob * 0.5) / lane).clamp(0.0, 1.0);
                    shown = (range.0 + t * span).round().clamp(range.0, range.1);
                    self.mem.drag = Some((id, shown));
                }
            } else if let Some((_, dragged)) = self.mem.drag.filter(|(drag, _)| *drag == id) {
                shown = dragged;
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
        let at = child(id, "x");
        let x = self.follow(at, center(shown) - rect.x, MOVE, 1.0);
        let dragging =
            self.mem.active == Some(id) && self.mem.drag.is_some() && !self.input.pressed;
        let x = if dragging {
            if let Some(spring) = self.mem.springs.get_mut(&at) {
                spring.snap();
            }
            center(shown)
        } else {
            rect.x + x
        };
        let i = self.inks;
        let radius = rect.h * 0.5;
        self.plate(rect, radius, Finish::Fill(i.off), 1.0);
        let full = Rect::new(rect.x, rect.y, x + knob * 0.5 - rect.x, rect.h);
        self.plate(full, radius, Finish::Fill(i.lit), 1.0);
        let bead = Rect::new(x - knob * 0.5, rect.y, knob, knob);
        let down = self.follow(
            child(id, "held"),
            f32::from(u8::from(response.held)),
            PRESS,
            1.0,
        );
        let bead = bead.inset(1.0 - down.clamp(0.0, 1.0));
        let shade = Color::rgba(0, 0, 0, 70);
        self.plate(
            bead.translate(0.0, 1.0),
            radius,
            Finish::Shadow(shade, 5.0),
            1.0,
        );
        self.plate(bead, radius, Finish::Fill(Color::WHITE), 1.0);
        self.ring(rect, radius, response);
        (shown, keep)
    }

    /// A row whose switch is at its right end. `rect` is all of it: any part flips the switch.
    /// True when the user did.
    pub fn switch(&mut self, name: &str, rect: Rect, on: bool) -> bool {
        let id = id(name);
        let response = self.touch(id, rect, false);
        let channel = Rect::new(
            rect.right() - 46.0,
            (rect.center().y - 14.0).round(),
            46.0,
            28.0,
        );
        let i = self.inks;
        let t = self.follow(child(id, "x"), f32::from(u8::from(on)), MOVE * 1.2, 1.0);
        let color = mix(i.off, i.good, t);
        self.plate(channel, 14.0, Finish::Fill(color), 1.0);
        // The knob leans to where it will go while it is held.
        let wide = if response.held { 29.0 } else { 24.0 };
        let wide = self.follow(child(id, "w"), wide, PRESS, 1.0);
        let x = channel.x + 2.0 + (channel.w - 4.0 - wide) * t;
        let knob = Rect::new(x, channel.y + 2.0, wide, 24.0);
        let shade = Color::rgba(0, 0, 0, 60);
        self.plate(
            knob.translate(0.0, 1.5),
            12.0,
            Finish::Shadow(shade, 4.0),
            1.0,
        );
        self.plate(knob, 12.0, Finish::Fill(Color::WHITE), 1.0);
        self.ring(channel, 14.0, response);
        response.clicked
    }

    /// A part of the page that scrolls. `body` draws from the given top and returns the bottom.
    /// With `stick`, it stays at the end while the end is what is being looked at (a log).
    /// Returns the height of what is inside.
    pub fn scroller(
        &mut self,
        name: &str,
        rect: Rect,
        stick: bool,
        body: impl FnOnce(&mut Self, Rect) -> f32,
    ) -> f32 {
        let id = id(name);
        let glide = child(id, "at");
        self.mem.rects.insert(id, rect);
        let known = self.mem.heights.get(&id).copied().unwrap_or(0.0);
        let most = (known - rect.h).max(0.0);
        let first = !self.mem.scrolls.contains_key(&id);
        let mut to = self.mem.scrolls.get(&id).copied().unwrap_or(0.0);
        let mut direct = 0.0;
        let over = self.input.pointer.is_some_and(|p| rect.contains(p));
        if over {
            direct = self.input.scroll;
            to += self.input.wheel;
        }
        let focused = self.mem.focus == Some(id);
        if most > 0.0 {
            self.mem.next_order.push(id);
        }
        if focused {
            for key in &self.input.keys {
                to += match key {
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
        let thumb = (rect.h * rect.h / known.max(1.0)).clamp(36.0, rect.h.max(36.0));
        let grip = child(id, "grip");
        if most > 0.0 {
            let lane = Rect::new(rect.right() - 12.0, rect.y, 12.0, rect.h);
            let y = rect.y + (rect.h - thumb) * (to.clamp(0.0, most) / most);
            if let Some(p) = self.input.pointer {
                if self.input.pressed && lane.contains(p) && self.mem.active.is_none() {
                    self.mem.active = Some(grip);
                    let on = (y..=y + thumb).contains(&p.y);
                    self.mem.grab = if on { p.y - y } else { thumb * 0.5 };
                }
                if self.mem.active == Some(grip) {
                    let y = p.y - self.mem.grab - rect.y;
                    direct = y / (rect.h - thumb).max(1.0) * most - to;
                }
            }
        }
        // Fingers move the page itself; keys and wheels only say where it goes.
        to = (to + direct).clamp(0.0, most);
        if let Some(spring) = self.mem.springs.get_mut(&glide) {
            if self.mem.active == Some(grip) {
                spring.x = to;
                spring.v = 0.0;
            } else {
                spring.x = (spring.x + direct).clamp(0.0, most);
            }
        }
        let was_at_end = to >= most - 1.0;
        let at = self.follow(glide, to, MOVE, 1.0).clamp(0.0, most);
        let outer_reveal = self.mem.reveal.take();
        let inside = Rect::new(rect.x, rect.y - at, rect.w, rect.h);
        let total = self.within(rect, |kit| body(kit, inside)) - inside.y;
        let now_most = (total - rect.h).max(0.0);
        if let Some(found) = self.mem.reveal.take() {
            let above = found.y - 10.0 - rect.y;
            let below = found.bottom() + 10.0 - rect.bottom();
            let by = if above < 0.0 { above } else { below.max(0.0) };
            if by != 0.0 {
                to = (at + by).clamp(0.0, now_most);
                self.mem.moving = true;
            }
        }
        self.mem.reveal = outer_reveal;
        if stick && (first || was_at_end) && self.mem.active.is_none() && now_most > to + 0.5 {
            // Laid out with the old height: draw again with the new one.
            self.mem.moving = true;
            to = now_most;
            if let Some(spring) = self.mem.springs.get_mut(&glide) {
                spring.target = to;
                spring.snap();
            }
        }
        self.mem.heights.insert(id, total);
        self.mem.scrolls.insert(id, to.min(now_most));
        if now_most > 0.0 {
            self.edges(rect, at, now_most);
            let thumb = (rect.h * rect.h / total).clamp(36.0, rect.h.max(36.0));
            let y = rect.y + (rect.h - thumb) * (at.min(now_most) / now_most);
            let near = |p: Point| p.x >= rect.right() - 12.0;
            let hot = self.mem.active == Some(grip) || over && self.input.pointer.is_some_and(near);
            let w = self.follow(child(id, "thumb"), if hot { 7.0 } else { 4.0 }, PRESS, 1.0);
            let bar = Rect::new(rect.right() - 7.0 - w * 0.5, y + 3.0, w, thumb - 6.0);
            let color = self.inks.ink.with_alpha(if hot { 130 } else { 76 });
            self.plate(bar, w * 0.5, Finish::Fill(color), 1.0);
        }
        if focused && self.mem.show_focus {
            let around = rect.inset_xy(6.0, 4.0);
            self.plate(around, 14.0, Finish::Ring(self.inks.blue), 1.0);
        }
        total
    }

    /// What scrolls melts into the panel where it goes under its edges, instead of being cut.
    fn edges(&mut self, rect: Rect, at: f32, most: f32) {
        const SOFT: f32 = 18.0;
        let panel = self.scene.panel;
        let under = |y: f32| {
            let t = (y - panel.y) / panel.h.max(1.0);
            mix(self.inks.panel[0], self.inks.panel[1], t)
        };
        let (top, bottom) = (under(rect.y), under(rect.bottom()));
        let above = Rect::new(rect.x, rect.y, rect.w, SOFT);
        let below = Rect::new(rect.x, rect.bottom() - SOFT, rect.w, SOFT);
        let fade = Finish::Fade(top, top.with_alpha(0));
        self.plate(above, 0.0, fade, (at / SOFT).clamp(0.0, 1.0));
        let fade = Finish::Fade(bottom.with_alpha(0), bottom);
        self.plate(below, 0.0, fade, ((most - at) / SOFT).clamp(0.0, 1.0));
    }

    /// Whether a scroller has been on screen since the panel came out.
    pub fn scrolled(&self, name: &str) -> bool {
        self.mem.scrolls.contains_key(&id(name))
    }

    /// Moves what is around `rect` until it can be seen.
    pub fn bring(&mut self, rect: Rect) {
        self.mem.reveal = Some(rect);
    }

    /// Forgets where a scroller was, so it starts at the top.
    pub fn rewind(&mut self, name: &str) {
        self.mem.scrolls.remove(&id(name));
        self.mem.springs.remove(&child(id(name), "at"));
    }
}

/// An option that is not the chosen one.
const WORD: Type = Type::new(Face::Text, 14.0, 20.0);

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scene::Pop;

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
            let size = (400.0, 720.0);
            let mut scene = Scene {
                size,
                scale: 1.0,
                panel: Rect::new(0.0, 0.0, size.0, size.1),
                round: 0.0,
                pop: Pop::OUT,
                inks: Inks::of(true),
                items: Vec::new(),
            };
            let mut kit = Kit::begin(
                &mut self.mem,
                &input,
                &mut self.glyphs,
                &mut scene,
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
            let b = kit.switch("b", RECT.translate(0.0, 60.0), false);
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
    fn a_slider_follows_the_drag_from_where_it_is_grabbed_and_keeps_only_the_last_value() {
        let mut bench = Bench::new();
        // The knob is as wide as the slider is high: 150 units for 1..=151.
        let mut slide = |input| bench.frame(input, |kit| kit.slider("r", RECT, 65.0, (1.0, 151.0)));
        let knob = RECT.x + 25.0 + 64.0;
        let drag = |x, pressed| Input {
            pressed,
            held: true,
            ..at(x, 110.0)
        };
        assert_eq!(slide(drag(knob + 12.0, true)), (65.0, None), "no jump");
        assert_eq!(slide(drag(knob + 22.0, false)), (75.0, None));
        assert_eq!(
            slide(drag(900.0, false)),
            (151.0, None),
            "outside still drags"
        );
        let up = Input {
            released: true,
            ..at(900.0, 400.0)
        };
        assert_eq!(slide(up).1, Some(151.0));
        assert_eq!(slide(Input::default()), (65.0, None));
        let click = Input {
            pressed: true,
            released: true,
            ..at(RECT.x + 25.0 + 120.0, 110.0)
        };
        assert_eq!(
            slide(click).1,
            Some(121.0),
            "a click on the track goes there"
        );
        slide(key(Key::Tab));
        assert_eq!(slide(key(Key::Right)).1, Some(66.0));
        assert_eq!(slide(key(Key::PageDown)).1, Some(55.0));
        assert_eq!(slide(key(Key::End)).1, Some(151.0));
    }

    #[test]
    fn the_keyboard_brings_what_it_reaches_into_view() {
        let mut bench = Bench::new();
        let seen = std::cell::Cell::new(0.0);
        let mut show = |input| {
            bench.frame(input, |kit| {
                kit.scroller("page", RECT, false, |kit, inside| {
                    seen.set(inside.y);
                    let button = Rect::new(inside.x, inside.y + 300.0, 100.0, 38.0);
                    kit.button("far", button, "Far", Button::Quiet, true);
                    inside.y + 400.0
                });
            });
        };
        show(Input::default());
        show(Input::default());
        show(key(Key::Tab));
        show(key(Key::Tab));
        for _ in 0..200 {
            show(Input::default());
        }
        assert_eq!(seen.get(), RECT.y - 298.0);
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
        let notch = Input {
            wheel: 56.0,
            ..at(150.0, 120.0)
        };
        show(notch, 500.0);
        assert!(seen.get() > RECT.y - 346.0, "a wheel glides");
        for _ in 0..120 {
            show(Input::default(), 500.0);
        }
        assert_eq!(seen.get(), RECT.y - 346.0);
    }
}
