//! Rocío, the headset's menu on the desktop: five drops and a lens. The drop of the page on
//! screen is joined to the lens by a neck; choosing another swaps them, the neck breaks and grows
//! again. Inside the lens, the same liquid shows the frames of a second and the pairing code.
//!
//! Only motion lives here. What to show comes in as a [`Goal`]; positions, speeds and bounces are
//! those of the approved prototype.

use snail_ui::{Point, Rect};

use crate::glyphs::{Face, Glyphs, Icon, Type};
use crate::kit::SMALL;
use crate::liquid::{smooth, Goal, Layout, Liquid, Pen, Pose, Words};
use crate::look::Look;
use crate::model::{Page, Ssw};
use crate::scene::{Drop, Mood, Scene};
use crate::spring::Spring;

/// Where the drops sit, from the middle of the left side: x, y, radius. The first is the place of
/// the page on screen.
const SLOTS: [(f32, f32, f32); 5] = [
    (246.0, 0.0, 60.0),
    (214.0, -248.0, 41.0),
    (100.0, -154.0, 47.0),
    (94.0, 92.0, 45.0),
    (206.0, 240.0, 41.0),
];
/// Radius of the big drop when a whole second comes from the game.
const FULL: f32 = 125.0;
/// Where the three SSW drops of the options page sit, from the top of the page.
const SSW_DROPS_Y: f32 = 106.0;
/// Where the digits of the pairing code sit, from the top of the page.
pub const DIGITS_Y: f32 = 226.0;

struct Nav {
    page: Page,
    slot: usize,
    x: Spring,
    y: Spring,
    r: Spring,
    squash: Spring,
    phase: f32,
}

#[derive(Clone, Copy)]
struct Blob {
    x: Spring,
    y: Spring,
    r: Spring,
}

impl Blob {
    fn aim(&mut self, x: f32, y: f32, r: f32) {
        (self.x.target, self.y.target, self.r.target) = (x, y, r);
    }

    fn run(&mut self, dt: f32, calm: bool) -> bool {
        let moving = [&mut self.x, &mut self.y, &mut self.r].map(|s| s.run(dt, calm, 0.05));
        moving.contains(&true)
    }
}

#[derive(Clone, Copy)]
enum Beat {
    /// The neck grows again.
    Join,
    /// The lens feels the drop arrive.
    Bump(usize),
}

/// Rocío's liquid.
pub struct Rocio {
    nav: Vec<Nav>,
    neck: Spring,
    jelly: Spring,
    main: Blob,
    sleep: Spring,
    made: Blob,
    repeated: Blob,
    modes: [(Spring, Spring); 3],
    digits: Vec<(char, Blob)>,
    beats: Vec<(f32, Beat)>,
    /// The slow drifting, `0..=1`: it fades out when nobody is looking.
    breath: Spring,
    /// Seconds of drifting so far.
    time: f32,
    layout: Layout,
    goal: Goal,
}

/// The sides of a drop stretched by its speed.
fn stretched(x: f32, y: f32, r: f32, vx: f32, vy: f32) -> Drop {
    let speed = vx.hypot(vy);
    let stretch = 1.0 + (speed / 1100.0).min(0.25);
    let mut drop = Drop::round(x, y, r.max(4.0));
    drop.radii = (drop.radii.0 * stretch, drop.radii.1 / stretch);
    if speed > 8.0 {
        drop.axis = Point::new(vx / speed, vy / speed);
    }
    drop
}

impl Rocio {
    /// At rest, showing `goal`.
    pub fn new(layout: Layout, goal: Goal) -> Self {
        let at = layout.body.center();
        let blob = |f: f32, z: f32| Blob {
            x: Spring::new(at.x, f, z + 0.1),
            y: Spring::new(at.y, f, z + 0.1),
            r: Spring::new(0.0, f, z),
        };
        // The page on screen first; the rest keep their order around it.
        let mut order: Vec<Page> = Page::ALL.to_vec();
        if let Some(index) = order.iter().position(|&p| p == goal.page) {
            order.swap(0, index);
        }
        let nav = order
            .into_iter()
            .enumerate()
            .map(|(slot, page)| {
                let (x, y, r) = SLOTS[slot];
                Nav {
                    page,
                    slot,
                    x: Spring::new(column(&layout).x + x, 1.35, 0.5),
                    y: Spring::new(column(&layout).y + y, 1.35, 0.5),
                    r: Spring::new(r, 1.6, 0.5),
                    squash: Spring::new(1.0, 3.0, 0.2),
                    phase: Page::ALL.iter().position(|&p| p == page).unwrap_or(0) as f32 * 1.7
                        + 0.4,
                }
            })
            .collect();
        let mut new = Self {
            nav,
            neck: Spring::new(1.0, 1.9, 0.34),
            jelly: Spring::new(0.0, 4.5, 0.3),
            main: blob(1.5, 0.5),
            sleep: Spring::new(0.0, 1.2, 1.0),
            made: blob(1.6, 0.45),
            repeated: blob(1.5, 0.5),
            modes: std::array::from_fn(|i| {
                (
                    Spring::new(0.0, 1.5 + i as f32 * 0.1, 0.5),
                    Spring::new(0.0, 2.0, 0.5),
                )
            }),
            digits: Vec::new(),
            beats: Vec::new(),
            breath: Spring::new(0.0, 0.7, 1.0),
            time: 20.0,
            layout,
            goal: Goal {
                calm: true,
                ..goal.clone()
            },
        };
        new.set(layout, goal);
        new.settle();
        new
    }

    /// The chosen drop and the one on the lens change places, going round each other.
    fn swap(&mut self) {
        let Some(new) = self.nav.iter().position(|n| n.page == self.goal.page) else {
            return;
        };
        let Some(old) = self.nav.iter().position(|n| n.slot == 0) else {
            return;
        };
        let (dx, dy) = (
            column(&self.layout).x + SLOTS[0].0 - self.nav[new].x.x,
            column(&self.layout).y + SLOTS[0].1 - self.nav[new].y.x,
        );
        let length = dx.hypot(dy).max(1.0);
        let (sx, sy) = (-dy / length, dx / length);
        self.nav[old].slot = self.nav[new].slot;
        self.nav[new].slot = 0;
        if self.goal.calm {
            return;
        }
        self.nav[new].squash.v -= 2.4;
        self.nav[new].x.v += sx * 230.0;
        self.nav[new].y.v += sy * 230.0;
        self.nav[old].x.v -= sx * 190.0;
        self.nav[old].y.v -= sy * 190.0;
        self.neck.target = 0.0;
        (self.neck.frequency, self.neck.damping) = (2.6, 0.9);
        self.beats = vec![(0.30, Beat::Join), (0.43, Beat::Bump(new))];
    }

    /// Where everything should be.
    fn aim(&mut self) {
        let body = self.layout.body;
        let middle = column(&self.layout);
        for nav in &mut self.nav {
            let (x, y, r) = SLOTS[nav.slot];
            (nav.x.target, nav.y.target, nav.r.target) = (middle.x + x, middle.y + y, r);
            nav.squash.target = if self.goal.hot == Some(nav.page) && nav.slot != 0 {
                1.1
            } else {
                1.0
            };
        }
        let state = self.goal.page == Page::State;
        let center = |fx: f32, y: f32| (body.x + body.w * fx, body.y + y);
        let (mut cx, mut cy) = center(0.75, 192.0);
        let mut radius = 0.0;
        let (mut made, mut repeated) = ((cx + 96.0, cy + 82.0, 0.0), (cx - 96.0, cy + 82.0, 0.0));
        let mut sleep = 0.0;
        match &self.goal.pose {
            Pose::Asleep | Pose::Rising => (radius, sleep) = (FULL * 0.9, 0.9),
            Pose::Fallen => (radius, sleep) = (FULL * 0.6, 0.9),
            Pose::Waiting { aside: false } => (radius, sleep) = (FULL * 0.9, 0.4),
            Pose::Waiting { aside: true } => {
                (radius, sleep) = (FULL * 0.5, 0.4);
                (cx, cy) = center(0.84, 72.0);
            }
            Pose::Playing { frames, aside } => {
                let total = (frames.game + frames.ssw + frames.repeated).max(1) as f32;
                let share = |n: u32| (n as f32 / total).cbrt();
                let twin = frames.ssw as f32 > total * 0.25;
                let k = if *aside {
                    0.5
                } else if twin {
                    0.9
                } else {
                    1.0
                };
                if *aside {
                    (cx, cy) = center(0.84, 72.0);
                } else if twin {
                    cx = body.x + body.w * 0.71;
                }
                let full = FULL * k;
                // A game that is loading still shows as a drop.
                radius = full * share(frames.game).max(0.3);
                let (near, far) = (72.0 * k, 78.0 * k);
                // A side drop leans on the big one, further out the bigger it is.
                let beside = |side: f32, r: f32| {
                    let away = radius.max(full * 0.6) * 0.86 + r * 0.55;
                    (cx + side * away * 0.76, cy + away * 0.65, r)
                };
                let made_r = small(full, share(frames.ssw));
                // A game that hangs repeats them all: still a side drop.
                let repeated_r = small(full, share(frames.repeated)).min(full * 0.6);
                let side = if frames.ssw == 0 { 1.0 } else { -1.0 };
                (made, repeated) = if twin {
                    (
                        (cx + far, cy, full * share(frames.ssw)),
                        (
                            cx - near - 30.0 * k,
                            cy + 112.0 * k,
                            repeated_r.min(34.0 * k),
                        ),
                    )
                } else {
                    (beside(1.0, made_r), beside(side, repeated_r))
                };
                if twin {
                    cx -= near;
                }
            }
            Pose::Code(_) => {}
        }
        if !state {
            radius = 0.0;
            made.2 = 0.0;
            repeated.2 = 0.0;
        }
        self.main.aim(cx, cy, radius);
        self.made.aim(made.0, made.1, made.2);
        self.repeated.aim(repeated.0, repeated.1, repeated.2);
        self.sleep.target = sleep;
        for (mode, (size, awake)) in Ssw::ALL.into_iter().zip(&mut self.modes) {
            size.target = f32::from(u8::from(self.goal.page == Page::Options));
            awake.target = f32::from(u8::from(self.goal.ssw == Some(mode)));
        }
        let code: Vec<char> = match &self.goal.pose {
            Pose::Code(code) if state => code.chars().take(8).collect(),
            _ => Vec::new(),
        };
        if !code.is_empty() && self.digits.len() != code.len() {
            let (x, y) = (self.main.x.x, self.main.y.x);
            self.digits = code
                .iter()
                .enumerate()
                .map(|(i, &ch)| {
                    let f = 1.3 + i as f32 * 0.09;
                    let spring = |at, z| Spring::new(at, f, z);
                    (
                        ch,
                        Blob {
                            x: spring(x, 0.6),
                            y: spring(y, 0.5),
                            r: spring(0.0, 0.5),
                        },
                    )
                })
                .collect();
        }
        let count = self.digits.len() as f32;
        for (i, (ch, blob)) in self.digits.iter_mut().enumerate() {
            match code.get(i) {
                Some(&now) => {
                    *ch = now;
                    let x = body.center().x + (i as f32 - (count - 1.0) * 0.5) * 104.0;
                    blob.aim(x, body.y + DIGITS_Y, 44.0);
                }
                None => blob.aim(cx, cy, 0.0),
            }
        }
    }

    /// The window was resized: go along with it, do not fly there.
    fn follow(&mut self) {
        for nav in &mut self.nav {
            nav.x.snap();
            nav.y.snap();
        }
        let digits = self.digits.iter_mut().map(|(_, blob)| blob);
        for blob in [&mut self.main, &mut self.made, &mut self.repeated]
            .into_iter()
            .chain(digits)
        {
            blob.x.snap();
            blob.y.snap();
        }
    }

    fn beat(&mut self, beat: Beat) {
        match beat {
            Beat::Join => {
                self.neck.target = 1.0;
                (self.neck.frequency, self.neck.damping) = (1.9, 0.34);
            }
            Beat::Bump(index) => {
                self.jelly.v -= 0.16;
                self.nav[index].squash.v += 3.0;
            }
        }
    }

    /// Where a drop of the navigation is right now, drifting included.
    fn place(&self, nav: &Nav) -> (f32, f32) {
        let hot = self.goal.hot == Some(nav.page);
        let amplitude = if hot {
            0.0
        } else if nav.slot == 0 {
            1.6
        } else {
            4.0
        } * self.breath.x;
        let t = self.time;
        (
            nav.x.x + amplitude * 0.45 * (t * 1.3 + nav.phase * 2.0).sin(),
            nav.y.x + amplitude * (t * 1.55 + nav.phase).sin(),
        )
    }

    /// The three SSW modes as drops; the chosen one is alive.
    fn pour_modes(&self, scene: &mut Scene) {
        for (i, (mode, (size, awake))) in Ssw::ALL.into_iter().zip(&self.modes).enumerate() {
            if size.x < 0.04 {
                continue;
            }
            let alive = awake.x.clamp(0.0, 1.15);
            let z = size.x * (0.92 + 0.20 * alive);
            let at = ssw_drop(self.layout.narrow(), i);
            let sway = 2.5 * (self.time * 1.2 + i as f32 * 1.4).sin() * self.breath.x * alive;
            let y = at.y + sway;
            let mood = Mood::Asleep(0.92 * (1.0 - alive.min(1.0)));
            if mode == Ssw::Half {
                scene.pour(
                    Drop::round(at.x - 26.0 * z, y, 32.0 * z)
                        .on(1)
                        .feeling(mood),
                );
                scene.pour(
                    Drop::round(at.x + 30.0 * z, y, 32.0 * z)
                        .on(1)
                        .synthetic()
                        .feeling(mood),
                );
                continue;
            }
            scene.pour(
                Drop::round(at.x - 10.0 * z, y, 41.0 * z)
                    .on(1)
                    .feeling(mood),
            );
            let small = Drop::round(at.x + 34.0 * z, y + 32.0 * z, 13.0 * z);
            scene.pour(if mode == Ssw::Off {
                small.on(2).feeling(Mood::Bubble)
            } else {
                small.on(1).synthetic().feeling(mood)
            });
        }
    }

    fn digit_sway(&self, index: usize) -> f32 {
        3.0 * (self.time * 1.3 + index as f32 * 0.8).sin() * self.breath.x
    }
}

impl Liquid for Rocio {
    fn set(&mut self, layout: Layout, goal: Goal) {
        let resized = layout != self.layout;
        self.layout = layout;
        self.goal = goal;
        if self
            .nav
            .iter()
            .any(|n| n.slot == 0 && n.page != self.goal.page)
        {
            self.swap();
        }
        self.aim();
        if resized {
            self.follow();
        }
    }

    fn step(&mut self, dt: f32, awake: bool) -> bool {
        let calm = self.goal.calm;
        self.breath.target = f32::from(u8::from(awake && !calm));
        self.breath.run(dt, true, 0.002);
        self.time += dt * self.breath.x;
        for (left, _) in &mut self.beats {
            *left -= dt;
        }
        while let Some(index) = self.beats.iter().position(|(left, _)| *left <= 0.0) {
            let (_, beat) = self.beats.remove(index);
            self.beat(beat);
        }
        let mut moving = !self.beats.is_empty();
        for nav in &mut self.nav {
            moving |= nav.x.run(dt, calm, 0.05);
            moving |= nav.y.run(dt, calm, 0.05);
            moving |= nav.r.run(dt, calm, 0.05);
            moving |= nav.squash.run(dt, calm, 0.002);
        }
        moving |= self.neck.run(dt, calm, 0.004);
        moving |= self.jelly.run(dt, calm, 0.001);
        moving |= self.main.run(dt, calm);
        moving |= self.made.run(dt, calm);
        moving |= self.repeated.run(dt, calm);
        moving |= self.sleep.run(dt, calm, 0.004);
        for (size, alive) in &mut self.modes {
            moving |= size.run(dt, calm, 0.004);
            moving |= alive.run(dt, calm, 0.004);
        }
        for (_, blob) in &mut self.digits {
            moving |= blob.run(dt, calm);
        }
        if self
            .digits
            .iter()
            .all(|(_, b)| b.r.target == 0.0 && b.r.x < 0.5)
        {
            self.digits.clear();
        }
        moving
    }

    fn drifting(&self) -> bool {
        self.breath.x > 0.0
    }

    fn time(&self) -> f32 {
        self.time
    }

    fn settle(&mut self) {
        while let Some((_, beat)) = self.beats.pop() {
            self.beat(beat);
        }
        self.follow();
        for nav in &mut self.nav {
            nav.r.snap();
            nav.squash.snap();
        }
        for (size, awake) in &mut self.modes {
            size.snap();
            awake.snap();
        }
        self.main.r.snap();
        self.made.r.snap();
        self.repeated.r.snap();
        self.digits.iter_mut().for_each(|(_, blob)| blob.r.snap());
        self.sleep.snap();
        self.neck.snap();
        self.jelly.snap();
    }

    fn pour(&self, scene: &mut Scene) {
        let lens = self.layout.lens();
        let jelly = self.jelly.x;
        let middle = lens.center();
        let mut glass = Drop::round(middle.x, middle.y, 1.0);
        glass.radii = (
            lens.w * 0.5 * (1.0 - jelly * 0.25),
            lens.h * 0.5 * (1.0 + jelly * 0.25),
        );
        glass.lens = Some(46.0);
        glass.bevel = Some(24.0);
        scene.pour(glass);
        for nav in &self.nav {
            let (x, y) = self.place(nav);
            scene.pour(stretched(x, y, nav.r.x * nav.squash.x, nav.x.v, nav.y.v));
        }
        if let Some(nav) = self.nav.iter().find(|n| n.slot == 0) {
            let open = self.neck.x.clamp(0.0, 1.4);
            let (x, y) = self.place(nav);
            let from = (x + nav.r.x * 0.75, y);
            let to = (lens.x + 4.0, middle.y);
            if open > 0.05 {
                for (f, r) in [(0.34, 14.0), (0.62, 14.0), (0.86, 17.0), (1.0, 18.0)] {
                    let mut bead = Drop::round(
                        from.0 + (to.0 - from.0) * f,
                        from.1 + (to.1 - from.1) * f,
                        r * open,
                    );
                    bead.bevel = Some(24.0);
                    scene.pour(bead);
                }
            }
        }
        let sway = 3.0 * (self.time * 1.1).sin() * self.breath.x;
        let sleep = self.sleep.x.clamp(0.0, 1.0);
        let drop = |b: &Blob, lift: f32| Drop::round(b.x.x, b.y.x + lift, b.r.x).on(1);
        scene.pour(drop(&self.main, sway).feeling(Mood::Asleep(sleep)));
        scene.pour(drop(&self.made, sway * 1.3).synthetic());
        scene.pour(drop(&self.repeated, 0.0).on(2).feeling(Mood::Bubble));
        self.pour_modes(scene);
        for (i, (_, blob)) in self.digits.iter().enumerate() {
            scene.pour(drop(blob, self.digit_sway(i)));
        }
    }

    fn write(
        &self,
        scene: &mut Scene,
        glyphs: &mut Glyphs,
        look: &Look,
        fonts: usize,
        words: &Words,
    ) {
        let mut pen = Pen::new(scene, glyphs, fonts);
        let inks = &look.inks;
        for nav in &self.nav {
            let (x, y) = self.place(nav);
            let here = nav.slot == 0;
            let size = if here { 42.0 } else { 32.0 };
            // White on a light drop needs an edge to stand out.
            let shade = inks.shadow.with_alpha(inks.shadow.a / 2);
            pen.icon(icon(nav.page), size, x, y + 1.3, shade);
            pen.icon(icon(nav.page), size, x, y, look.on_nav());
            let style = Type::new(Face::Text, 15.0, 20.0);
            let style = if here { style.bold() } else { style };
            let under = y + nav.r.x * nav.squash.x + 22.0;
            pen.centered(words.page(nav.page), style, x, under, inks.on_room, 1.0);
        }
        if self.goal.page != Page::State {
            return;
        }
        let digit = Type::new(Face::Title, 44.0, 44.0).bold().tabular();
        for (i, (ch, blob)) in self.digits.iter().enumerate() {
            let alpha = smooth(18.0, 36.0, blob.r.x);
            let y = blob.y.x + self.digit_sway(i);
            pen.middle(&ch.to_string(), digit, blob.x.x, y, inks.on_drop, alpha);
        }
        let Pose::Playing { frames, aside } = &self.goal.pose else {
            return;
        };
        let sway = 3.0 * (self.time * 1.1).sin() * self.breath.x;
        let number = |size: f32| Type::new(Face::Title, size, size).bold();
        let word = Type::new(Face::Text, 15.0, 22.0).bold();
        // A number, and under it what it counts when the drop has room for the words.
        let count = |pen: &mut Pen<'_>, blob: &Blob, n: u32, what: &str, lift: f32, ink| {
            let (x, y, r) = (blob.x.x, blob.y.x + lift, blob.r.x);
            let alpha = smooth(10.0, 22.0, r);
            let room = if *aside { 0.0 } else { smooth(62.0, 68.0, r) };
            let size = r * (0.74 - 0.18 * room);
            let up = r * 0.12 * room;
            pen.middle(&n.to_string(), number(size), x, y - up, ink, alpha);
            pen.middle(what, word, x, y + r * 0.34, ink, room);
            if !*aside {
                // Too small for them: they go under it, on the plate.
                let under = y + r + 22.0;
                let alpha = (1.0 - smooth(60.0, 64.0, r)) * alpha;
                pen.centered(what, SMALL, x, under, inks.ink, alpha);
            }
        };
        count(
            &mut pen,
            &self.main,
            frames.game,
            words.game,
            sway,
            inks.on_drop,
        );
        if frames.ssw > 0 {
            let lift = sway * 1.3;
            count(
                &mut pen,
                &self.made,
                frames.ssw,
                words.ssw,
                lift,
                inks.on_ssw,
            );
        }
        if frames.repeated > 0 {
            count(
                &mut pen,
                &self.repeated,
                frames.repeated,
                words.repeated,
                0.0,
                inks.ink,
            );
        }
    }

    fn targets(&self) -> Vec<(Page, Point, f32)> {
        let mut all: Vec<_> = self
            .nav
            .iter()
            .map(|nav| {
                let (x, y) = self.place(nav);
                (nav.page, Point::new(x, y), nav.r.x.max(44.0))
            })
            .collect();
        all.sort_by_key(|(page, ..)| Page::ALL.iter().position(|p| p == page));
        all
    }
}

/// A part of the frames as a drop big enough for its number, or nothing.
fn small(full: f32, share: f32) -> f32 {
    if share <= 0.0 {
        0.0
    } else {
        (full * share).max(26.0 * full / FULL)
    }
}

/// Where the SSW drop number `index` of the options page sits.
fn ssw_drop(page: Rect, index: usize) -> Point {
    let column = page.w / 3.0;
    Point::new(page.x + column * (index as f32 + 0.5), page.y + SSW_DROPS_Y)
}

/// Middle of the drops' column.
fn column(layout: &Layout) -> Point {
    Point::new(layout.frame.x, layout.frame.center().y)
}

/// The icon of a page.
pub fn icon(page: Page) -> Icon {
    match page {
        Page::State => Icon::Pulse,
        Page::Options => Icon::Sliders,
        Page::Headsets => Icon::Headset,
        Page::Log => Icon::Lines,
        Page::Pc => Icon::Tower,
    }
}

#[cfg(test)]
mod tests {
    use snail_hub_core::server_link::Frames;

    use super::*;
    use crate::liquid::DESIGN;
    use crate::model::Design;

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

    fn run(rocio: &mut Rocio, limit: f32) -> f32 {
        let mut time = 0.0;
        while rocio.step(1.0 / 60.0, false) {
            time += 1.0 / 60.0;
            assert!(time < limit, "still moving after {limit} s");
        }
        time
    }

    fn slot_of(rocio: &Rocio, page: Page) -> usize {
        rocio.nav.iter().find(|n| n.page == page).unwrap().slot
    }

    #[test]
    fn choosing_a_drop_swaps_it_breaks_the_neck_and_joins_it_again() {
        let layout = Layout::new(Design::Rocio, DESIGN);
        let mut rocio = Rocio::new(layout, goal(Page::State, Pose::Asleep));
        assert_eq!(slot_of(&rocio, Page::State), 0);
        let was = slot_of(&rocio, Page::Log);
        rocio.set(layout, goal(Page::Log, Pose::Asleep));
        assert_eq!(
            (slot_of(&rocio, Page::Log), slot_of(&rocio, Page::State)),
            (0, was)
        );
        let mut thinnest = 1.0_f32;
        for _ in 0..18 {
            rocio.step(1.0 / 60.0, false);
            thinnest = thinnest.min(rocio.neck.x);
        }
        assert!(thinnest < 0.12, "the neck never broke: {thinnest}");
        run(&mut rocio, 6.0);
        assert_eq!(rocio.neck.x, 1.0);
        let here = rocio.nav.iter().find(|n| n.slot == 0).unwrap();
        assert_eq!((here.x.x, here.r.x), (SLOTS[0].0, SLOTS[0].2));
    }

    #[test]
    fn the_volume_of_the_drops_is_the_share_of_the_frames() {
        let layout = Layout::new(Design::Rocio, DESIGN);
        let rocio = Rocio::new(layout, goal(Page::State, playing(36, 36, 0)));
        assert!(
            (rocio.main.r.x - rocio.made.r.x).abs() < 0.01,
            "half and half"
        );
        let rocio = Rocio::new(layout, goal(Page::State, playing(70, 2, 0)));
        assert!(rocio.main.r.x > 120.0 && rocio.made.r.x < 40.0);
        assert_eq!(rocio.repeated.r.x, 0.0);
        let rocio = Rocio::new(layout, goal(Page::State, playing(70, 0, 2)));
        assert!(rocio.made.r.x == 0.0 && rocio.repeated.r.x > 20.0);
        // Everything stays inside the lens.
        for pose in [playing(36, 36, 0), playing(60, 8, 4), playing(0, 0, 90)] {
            let rocio = Rocio::new(layout, goal(Page::State, pose));
            for b in [&rocio.main, &rocio.made, &rocio.repeated] {
                assert!(b.x.x + b.r.x < layout.lens().right() - 20.0);
                assert!(b.y.x - b.r.x > layout.lens().y + 20.0);
            }
        }
    }

    #[test]
    fn the_code_comes_in_one_drop_per_digit_and_leaves() {
        let layout = Layout::new(Design::Rocio, DESIGN);
        let mut rocio = Rocio::new(layout, goal(Page::State, Pose::Waiting { aside: false }));
        rocio.set(layout, goal(Page::State, Pose::Code("4821".into())));
        run(&mut rocio, 6.0);
        assert_eq!(rocio.digits.len(), 4);
        assert!(rocio.digits.iter().all(|(_, b)| b.r.x == 44.0));
        assert_eq!(rocio.main.r.x, 0.0);
        rocio.set(layout, goal(Page::State, playing(72, 0, 0)));
        run(&mut rocio, 6.0);
        assert!(rocio.digits.is_empty() && rocio.main.r.x > 120.0);
    }

    #[test]
    fn it_fits_any_window_and_stays_centered_in_a_huge_one() {
        for size in [
            (1100.0, 720.0),
            (1100.0, 1300.0),
            (2400.0, 720.0),
            (2560.0, 1440.0),
        ] {
            let layout = Layout::new(Design::Rocio, size);
            assert!(layout.lens().x > column(&layout).x && layout.lens().right() <= size.0);
            assert!(layout.lens().y >= 24.0 && layout.lens().bottom() <= size.1 - 24.0);
            for (x, y, r) in SLOTS {
                assert!(column(&layout).x + x - r > 0.0);
                assert!(column(&layout).y + y - r > 0.0);
                assert!(column(&layout).y + y + r + 30.0 < size.1);
            }
        }
        assert!((Layout::scale(1650, 1080) - 1.5).abs() < 1e-6);
        assert!((Layout::scale(950, 1060) - 950.0 / 1100.0).abs() < 1e-6);
    }

    #[test]
    fn nothing_drifts_when_nobody_looks_or_with_reduced_motion() {
        let layout = Layout::new(Design::Rocio, DESIGN);
        let mut rocio = Rocio::new(layout, goal(Page::State, Pose::Waiting { aside: false }));
        for _ in 0..120 {
            rocio.step(1.0 / 60.0, true);
        }
        assert!(rocio.drifting());
        for _ in 0..600 {
            rocio.step(1.0 / 60.0, false);
        }
        assert!(!rocio.drifting());
        let mut still = Rocio::new(
            layout,
            Goal {
                calm: true,
                ..goal(Page::State, Pose::Waiting { aside: false })
            },
        );
        still.step(1.0, true);
        assert!(!still.drifting());
    }
}
