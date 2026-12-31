//! Pictures of the controller guide: the calm room, the card, the practice
//! screen and the labels, painted on a thread of their own that lives as long
//! as the guide.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use snail_openxr_client::{OverlayImage, SkyCube};
use snail_ui::vision;
use snail_ui::{
    Align, Appearance, Canvas, Color, Fonts, Gradient, Language, Point, Rect, TextStyle, Weight,
};

use super::super::render::next_sky_revision;
use super::super::zen_art;
use super::texts::{Tag, Word};
use super::Lesson;

pub(crate) const CARD_PX: [u32; 2] = [1024, 312];
pub(crate) const SCREEN_PX: [u32; 2] = [1024, 576];
pub(crate) const LABELS_PX: [u32; 2] = [1800, 480];
pub(crate) const TAG_PX: [u32; 2] = [384, 96];
/// How many metres the picture of the floor covers.
pub(crate) const FLOOR_M: f32 = 8.0;

/// Sides of a face of the room and of the floor. The room is as big as zen's
/// sky: changing one for the other keeps the same textures.
fn room_px() -> [u32; 2] {
    // Tests that nobody looks at do not need more.
    if cfg!(test) && std::env::var_os("SNAILXR_TOUR_PREVIEW").is_none() {
        [zen_art::ART.sky_face, 128]
    } else if cfg!(test) {
        [1024, 1024]
    } else {
        [zen_art::ART.sky_face, 1024]
    }
}

/// The glass of the card, inside its picture.
const GLASS: Rect = Rect {
    x: 18.0,
    y: 14.0,
    w: 988.0,
    h: 278.0,
};
const FOOT_Y: f32 = GLASS.y + GLASS.h - 78.0;
/// «Omitir» and «Empezar» on the card, whatever their words: what the laser
/// presses does not move with the language.
pub(crate) const SKIP: Rect = Rect {
    x: GLASS.x + GLASS.w - 292.0,
    y: FOOT_Y,
    w: 268.0,
    h: 62.0,
};
pub(crate) const START: Rect = Rect {
    x: GLASS.x + GLASS.w * 0.5 - 130.0,
    y: FOOT_Y,
    w: 260.0,
    h: 62.0,
};

/// Something the laser can press on the card.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Button {
    Start,
    Skip,
}

/// Steps of the ring of a held A.
pub(crate) const SKIP_STEPS: u8 = 16;

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Card {
    /// Language of the buttons; the texts come already written.
    pub language: Language,
    pub title: String,
    pub line: String,
    pub start: Option<Word>,
    pub skip: Word,
    /// The lesson it is about, for the dots.
    pub lesson: Option<Lesson>,
    /// Done: the tick shows.
    pub good: bool,
    pub hovered: Option<Button>,
    pub skip_held: u8,
}

impl Card {
    /// The same words: nothing to cross-fade.
    fn says_the_same(&self, other: &Self) -> bool {
        self.title == other.title && self.line == other.line && self.start == other.start
    }
}

/// The practice PC.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Screen {
    pub workspace: u16,
    pub text: String,
}

/// All that depends on what the guide is doing.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Wanted {
    pub language: Language,
    pub card: Card,
    pub screen: Screen,
    pub tag: Option<Tag>,
    /// No fades.
    pub calm: bool,
}

/// What is painted so far.
#[derive(Clone, Default)]
pub(crate) struct Pictures {
    pub sky: Option<Arc<SkyCube>>,
    pub floor: Option<Arc<OverlayImage>>,
    pub screen: Option<Arc<OverlayImage>>,
    pub card: Option<Arc<OverlayImage>>,
    pub labels: Option<Arc<OverlayImage>>,
    /// The tag and which one it is.
    pub tag: Option<(Tag, Arc<OverlayImage>)>,
}

/// Places of [`Pictures::scenery`].
pub(crate) const FLOOR: usize = 0;
pub(crate) const SCREEN: usize = 1;
pub(crate) const LABELS: usize = 2;
pub(crate) const CARD: usize = 3;

impl Pictures {
    /// The pictures that go round the user, once all are there: their set of
    /// sizes must not change while the guide is up.
    pub(crate) fn scenery(&self) -> Option<Vec<Arc<OverlayImage>>> {
        Some(vec![
            self.floor.clone()?,
            self.screen.clone()?,
            self.labels.clone()?,
            self.card.clone()?,
        ])
    }

    pub(crate) fn ready(&self) -> bool {
        self.sky.is_some() && self.scenery().is_some()
    }
}

/// Handle of the XR thread. The painter ends when it is dropped.
pub(crate) struct Painter {
    wanted: Sender<Wanted>,
    painted: Arc<Mutex<Pictures>>,
    last: Option<Wanted>,
    seen: Pictures,
}

impl Painter {
    pub(crate) fn spawn(appearance: Appearance) -> std::io::Result<Self> {
        let (wanted, requests) = mpsc::channel();
        let painted = Arc::new(Mutex::new(Pictures::default()));
        let out = painted.clone();
        std::thread::Builder::new()
            .name("snailxr-guide".to_owned())
            .spawn(move || run(appearance, &requests, &out))?;
        Ok(Self {
            wanted,
            painted,
            last: None,
            seen: Pictures::default(),
        })
    }

    pub(crate) fn show(&mut self, wanted: Wanted) {
        if self.last.as_ref() != Some(&wanted) {
            let _ = self.wanted.send(wanted.clone());
            self.last = Some(wanted);
        }
    }

    /// The last ones painted; never waits for the painter.
    pub(crate) fn pictures(&mut self) -> &Pictures {
        if let Ok(painted) = self.painted.try_lock() {
            self.seen = painted.clone();
        }
        &self.seen
    }
}

fn run(appearance: Appearance, requests: &Receiver<Wanted>, out: &Mutex<Pictures>) {
    let started = std::time::Instant::now();
    let publish = |change: &dyn Fn(&mut Pictures)| {
        change(&mut out.lock().unwrap_or_else(PoisonError::into_inner));
    };
    let Ok(mut fonts) = Fonts::with_set(appearance.font_category().set()) else {
        log::error!("SnailXR guide: no fonts");
        return;
    };
    let revision = next_sky_revision();
    let [sky_px, floor_px] = room_px();
    let (sky, floor) = std::thread::scope(|threads| {
        let sky = threads.spawn(move || paint_sky(sky_px, revision));
        let floor = paint_floor(floor_px, revision);
        (sky.join(), floor)
    });
    let Ok(sky) = sky else {
        log::error!("SnailXR guide: the room could not be painted");
        return;
    };
    let (sky, floor) = (Arc::new(sky), Arc::new(floor));
    publish(&|out| {
        out.sky = Some(sky.clone());
        out.floor = Some(floor.clone());
    });
    let mut card = None::<(Card, Canvas)>;
    let mut screen = None::<(Screen, Language)>;
    let mut labels = None::<Language>;
    let mut tag = None::<(Tag, Language)>;
    let mut ready = false;
    while let Ok(next) = requests.recv() {
        // Only the last of several quick changes matters.
        let next = requests.try_iter().last().unwrap_or(next);
        let language = next.language;
        if let Some(wanted) = next.tag.filter(|wanted| tag != Some((*wanted, language))) {
            let canvas = paint_tag(&mut fonts, wanted.text(language));
            let image = Arc::new(picture(&canvas));
            publish(&|out| out.tag = Some((wanted, image.clone())));
            tag = Some((wanted, language));
        }
        if screen.as_ref() != Some(&(next.screen.clone(), language)) {
            let image = Arc::new(paint_screen(&mut fonts, &next.screen, language));
            publish(&|out| out.screen = Some(image.clone()));
            screen = Some((next.screen.clone(), language));
        }
        if labels != Some(language) {
            let image = Arc::new(picture(&paint_labels(&mut fonts, language)));
            publish(&|out| out.labels = Some(image.clone()));
            labels = Some(language);
        }
        if card.as_ref().map(|(card, _)| card) != Some(&next.card) {
            let canvas = paint_card(&mut fonts, &next.card);
            let fade = card
                .as_ref()
                .filter(|(before, _)| !next.calm && !before.says_the_same(&next.card));
            if let Some((_, before)) = fade {
                for step in 1..5_u8 {
                    let mut between = Canvas::new(CARD_PX[0], CARD_PX[1]);
                    between.blend_region(
                        between.bounds(),
                        before.pixels(),
                        canvas.pixels(),
                        f32::from(step) / 5.0,
                    );
                    let image = Arc::new(picture(&between));
                    publish(&|out| out.card = Some(image.clone()));
                    std::thread::sleep(Duration::from_millis(28));
                }
            }
            let image = Arc::new(picture(&canvas));
            publish(&|out| out.card = Some(image.clone()));
            card = Some((next.card, canvas));
        }
        if !std::mem::replace(&mut ready, true) {
            log::info!("SnailXR guide painted in {:?}", started.elapsed());
        }
    }
}

fn picture(canvas: &Canvas) -> OverlayImage {
    let bounds = canvas.bounds();
    OverlayImage {
        width: bounds.w as u32,
        height: bounds.h as u32,
        revision: next_sky_revision(),
        rgba: canvas.as_bytes().to_vec(),
    }
}

// ---------------------------------------------------------------- The room

fn smoothstep(from: f32, to: f32, x: f32) -> f32 {
    let t = ((x - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
}

pub(super) fn to_srgb(linear: f32) -> f32 {
    let x = linear.clamp(0.0, 1.0);
    if x <= 0.003_130_8 {
        12.92 * x
    } else {
        1.055 * x.powf(1.0 / 2.4) - 0.055
    }
}

/// Grey-blue, lighter at the horizon ahead (linear light).
fn room_color(direction: [f32; 3]) -> [f32; 3] {
    let up = direction[1];
    let sky = mix(
        [0.27, 0.37, 0.45],
        [0.045, 0.085, 0.13],
        smoothstep(-0.02, 0.95, up),
    );
    let room = mix(sky, [0.085, 0.135, 0.18], smoothstep(0.0, 0.75, -up));
    let glow = (-(up * 5.0).powi(2)).exp() * smoothstep(0.2, 1.0, -direction[2]);
    let light = [0.10, 0.10, 0.09];
    std::array::from_fn(|i| room[i] + light[i] * glow)
}

fn paint_sky(face: u32, revision: u64) -> SkyCube {
    let mut rgba = vec![0_u8; SkyCube::byte_len(face)];
    let face_bytes = rgba.len() / SkyCube::FACES;
    std::thread::scope(|threads| {
        for (index, chunk) in rgba.chunks_mut(face_bytes).enumerate() {
            threads.spawn(move || {
                let (pixels, _) = chunk.as_chunks_mut::<4>();
                for (i, out) in pixels.iter_mut().enumerate() {
                    let (x, y) = (i as u32 % face, i as u32 / face);
                    let direction =
                        zen_art::face_direction(index, x as f32 + 0.5, y as f32 + 0.5, face);
                    let color = room_color(direction);
                    // Noise under one step hides the bands of the gradient.
                    let noise = zen_art::pixel_noise(index, x, y) - 0.5;
                    let [r, g, b] =
                        color.map(|c| (to_srgb(c) * 255.0 + noise).round().clamp(0.0, 255.0) as u8);
                    *out = [r, g, b, 255];
                }
            });
        }
    });
    SkyCube {
        face,
        revision,
        rgba,
    }
}

/// Dots every half metre and a ring where the guide's controller floats.
fn paint_floor(side: u32, revision: u64) -> OverlayImage {
    let metres = FLOOR_M / side as f32;
    let mut rgba = Vec::with_capacity(side as usize * side as usize * 4);
    for y in 0..side {
        for x in 0..side {
            let p = [x, y].map(|v| (v as f32 + 0.5) * metres - FLOOR_M * 0.5);
            let cell = p.map(|v| ((v / 0.5 + 0.5).rem_euclid(1.0) - 0.5) * 0.5);
            let dot = 1.0 - smoothstep(0.018, 0.018 + metres, cell[0].hypot(cell[1]));
            let away = p[0].hypot(p[1]);
            let ring = 1.0 - smoothstep(0.009, 0.009 + metres, (away - 0.45).abs());
            let fade = 1.0 - smoothstep(1.2, FLOOR_M * 0.5 - 0.1, away);
            let alpha = (dot * 0.5).max(ring * 0.8) * fade;
            let channel = |c: f32| (to_srgb(c) * alpha * 255.0).round() as u8;
            rgba.extend_from_slice(&[
                channel(0.86),
                channel(0.93),
                channel(1.0),
                (alpha * 255.0).round() as u8,
            ]);
        }
    }
    OverlayImage {
        width: side,
        height: side,
        revision,
        rgba,
    }
}

// ----------------------------------------------------------------- Writing

/// A sign the fonts do not have, drawn by hand.
#[derive(Clone, Copy)]
enum Sign {
    /// «≡», as on the button: three bars.
    Menu,
    /// «›», the way through the menu.
    Then,
}

impl Sign {
    fn of(letter: char) -> Option<Self> {
        match letter {
            '≡' => Some(Self::Menu),
            '›' => Some(Self::Then),
            _ => None,
        }
    }

    /// Width with its margins, in ems.
    const fn width(self) -> f32 {
        match self {
            Self::Menu => 0.74,
            Self::Then => 0.34,
        }
    }

    fn draw(self, canvas: &mut Canvas, x: f32, baseline: f32, style: TextStyle) {
        let em = style.size;
        match self {
            Self::Menu => {
                let left = x + em * (self.width() - 0.56) * 0.5;
                for row in 0..3_u8 {
                    let y = baseline - em * (0.10 + 0.235 * f32::from(row));
                    let bar = Rect::new(left, y - em * 0.045, em * 0.56, em * 0.09);
                    canvas.fill_rounded_rect(bar, em * 0.045, style.color);
                }
            }
            Self::Then => {
                let at = |across: f32, up: f32| Point::new(x + em * across, baseline - em * up);
                canvas.line(at(0.09, 0.52), at(0.25, 0.30), em * 0.075, style.color);
                canvas.line(at(0.25, 0.30), at(0.09, 0.08), em * 0.075, style.color);
            }
        }
    }
}

/// Measures and draws text that may have a [`Sign`].
struct Pen<'a> {
    fonts: &'a mut Fonts,
    style: TextStyle,
}

impl Pen<'_> {
    fn width(&mut self, text: &str) -> f32 {
        self.walk(None, 0.0, 0.0, text)
    }

    /// Goes through `text` from `x`, drawing it when there is a canvas, and
    /// returns where it ends.
    fn walk(
        &mut self,
        mut canvas: Option<&mut Canvas>,
        mut x: f32,
        baseline: f32,
        text: &str,
    ) -> f32 {
        let mut rest = text;
        while !rest.is_empty() {
            let end = rest
                .find(|letter| Sign::of(letter).is_some())
                .unwrap_or(rest.len());
            let (part, after) = rest.split_at(end);
            if !part.is_empty() {
                if let Some(canvas) = canvas.as_deref_mut() {
                    self.fonts.draw(canvas, self.style, x, baseline, part);
                }
                x += self.fonts.measure(self.style, part);
            }
            let mut letters = after.chars();
            if let Some(sign) = letters.next().and_then(Sign::of) {
                if let Some(canvas) = canvas.as_deref_mut() {
                    sign.draw(canvas, x, baseline, self.style);
                }
                x += sign.width() * self.style.size;
            }
            rest = letters.as_str();
        }
        x
    }

    fn wrap(&mut self, text: &str, most: f32) -> Vec<String> {
        let mut lines = Vec::new();
        let mut line = String::new();
        for word in text.split_whitespace() {
            let longer = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if !line.is_empty() && self.width(&longer) > most {
                lines.push(std::mem::replace(&mut line, word.to_owned()));
            } else {
                line = longer;
            }
        }
        lines.push(line);
        lines
    }

    /// Lines of about the same length: no single word left at the end.
    fn balanced(&mut self, text: &str, most: f32) -> Vec<String> {
        let lines = self.wrap(text, most);
        let (mut low, mut high) = (most * 0.4, most);
        if lines.len() < 2 {
            return lines;
        }
        for _ in 0..9 {
            let middle = (low + high) * 0.5;
            if self.wrap(text, middle).len() > lines.len() {
                low = middle;
            } else {
                high = middle;
            }
        }
        self.wrap(text, high)
    }

    /// Draws `text` from `x` on `baseline`.
    fn draw(&mut self, canvas: &mut Canvas, x: f32, baseline: f32, text: &str) {
        self.walk(Some(canvas), x, baseline, text);
    }

    fn draw_centred(&mut self, canvas: &mut Canvas, middle: f32, baseline: f32, text: &str) {
        let width = self.width(text);
        self.draw(canvas, middle - width * 0.5, baseline, text);
    }
}

// ---------------------------------------------------------------- The card

fn break_line(fonts: &mut Fonts, style: TextStyle, line: &str) -> Vec<String> {
    Pen { fonts, style }.balanced(line, GLASS.w - 84.0)
}

/// Lines `text` takes on the card.
#[cfg(test)]
pub(super) fn card_lines(fonts: &mut Fonts, text: &str) -> usize {
    let style = TextStyle::new(30.0, Weight::Medium, Color::WHITE);
    break_line(fonts, style, text).len()
}

fn paint_card(fonts: &mut Fonts, card: &Card) -> Canvas {
    let mut canvas = Canvas::new(CARD_PX[0], CARD_PX[1]);
    let radius = 44.0;
    vision::drop_shadow(&mut canvas, GLASS, radius, 9.0);
    vision::glass_ornament_mode(&mut canvas, GLASS, radius, vision::GlassMode::Solid);
    let middle = GLASS.center().x;
    let line_style = TextStyle::new(30.0, Weight::Medium, Color::rgb(223, 227, 232));
    let lines = break_line(fonts, line_style, &card.line);
    // One line sits as high as two would: the title does not jump.
    Pen {
        fonts,
        style: TextStyle::new(44.0, Weight::Bold, vision::INK_1).tracked(-0.01),
    }
    .draw_centred(&mut canvas, middle, GLASS.y + 66.0, &card.title);
    let mut baseline = GLASS.y + 122.0;
    for line in &lines {
        Pen {
            fonts,
            style: line_style,
        }
        .draw_centred(&mut canvas, middle, baseline, line);
        baseline += 41.0;
    }

    if let Some(lesson) = card.lesson {
        paint_dots(&mut canvas, lesson);
    }
    if card.good {
        let c = Point::new(middle, SKIP.center().y);
        let ink = vision::INK_1;
        canvas.line(
            Point::new(c.x - 13.0, c.y),
            Point::new(c.x - 4.0, c.y + 10.0),
            5.0,
            ink,
        );
        canvas.line(
            Point::new(c.x - 4.0, c.y + 10.0),
            Point::new(c.x + 15.0, c.y - 11.0),
            5.0,
            ink,
        );
    }
    if let Some(word) = card.start {
        let hot = card.hovered == Some(Button::Start);
        let fill = if hot { Color::WHITE } else { vision::INK_1 };
        canvas.fill_rounded_rect(START, START.h * 0.5, fill);
        let style = TextStyle::new(28.0, Weight::Bold, vision::INK_DARK);
        fonts.draw_in(
            &mut canvas,
            style,
            START,
            Align::Center,
            word.text(card.language),
        );
    }
    paint_skip(&mut canvas, fonts, card);
    canvas
}

fn paint_dots(canvas: &mut Canvas, lesson: Lesson) {
    let y = SKIP.center().y;
    let mut x = GLASS.x + 40.0;
    for dot in Lesson::ALL {
        let now = dot == lesson;
        let width = if now { 30.0 } else { 11.0 };
        let ink = match dot.index().cmp(&lesson.index()) {
            std::cmp::Ordering::Less => vision::INK_1.with_alpha(156),
            std::cmp::Ordering::Equal => vision::INK_1,
            std::cmp::Ordering::Greater => vision::INK_1.with_alpha(64),
        };
        canvas.fill_rounded_rect(Rect::new(x, y - 5.5, width, 11.0), 5.5, ink);
        x += width + 12.0;
    }
}

/// «Ⓐ Omitir», and the ring of a held A.
fn paint_skip(canvas: &mut Canvas, fonts: &mut Fonts, card: &Card) {
    let ink = if card.hovered == Some(Button::Skip) {
        canvas.fill_rounded_rect(SKIP, SKIP.h * 0.5, vision::CARD_HOVER);
        Color::WHITE
    } else {
        Color::rgb(223, 227, 232)
    };
    let style = TextStyle::new(27.0, Weight::Medium, ink);
    let word = card.skip.text(card.language);
    let width = fonts.measure(style, word);
    let text = Rect::new(SKIP.right() - 24.0 - width, SKIP.y, width + 2.0, SKIP.h);
    fonts.draw_in(canvas, style, text, Align::Start, word);
    let c = Point::new(text.x - 34.0, SKIP.center().y);
    canvas.stroke_arc(c, 19.0, 2.6, 0.0, 1.0, ink);
    let letter = TextStyle::new(22.0, Weight::Bold, ink);
    fonts.draw_in(
        canvas,
        letter,
        Rect::new(c.x - 20.0, c.y - 20.0, 40.0, 40.0),
        Align::Center,
        "A",
    );
    if card.skip_held > 0 {
        let part = f32::from(card.skip_held.min(SKIP_STEPS)) / f32::from(SKIP_STEPS);
        canvas.stroke_arc(c, 26.0, 5.0, 0.0, part, Color::WHITE);
    }
}

// -------------------------------------------------------- Tag and end labels

fn paint_tag(fonts: &mut Fonts, text: &str) -> Canvas {
    let mut canvas = Canvas::new(TAG_PX[0], TAG_PX[1]);
    let style = TextStyle::new(34.0, Weight::Medium, vision::INK_1);
    let width = Pen { fonts, style }
        .width(text)
        .min(TAG_PX[0] as f32 - 64.0);
    let middle = Point::new(TAG_PX[0] as f32 * 0.5, TAG_PX[1] as f32 * 0.5);
    let pill = Rect::new(
        middle.x - width * 0.5 - 26.0,
        middle.y - 30.0,
        width + 52.0,
        60.0,
    );
    canvas.fill_rounded_rect(pill, 30.0, Color::rgba(19, 21, 26, 232));
    fonts.draw_in(&mut canvas, style, pill, Align::Center, text);
    canvas
}

/// The three captions of the last card, in the places their controls have
/// beside it: two for the left controller, one for the right.
fn paint_labels(fonts: &mut Fonts, language: Language) -> Canvas {
    let mut canvas = Canvas::new(LABELS_PX[0], LABELS_PX[1]);
    const WIDE: f32 = 400.0;
    let across = LABELS_PX[0] as f32;
    for (name, does, x, top) in [
        (Word::LabelMenu, Word::LabelMenuDoes, 40.0, 40.0),
        (Word::LabelGrip, Word::LabelGripDoes, 40.0, 268.0),
        (
            Word::LabelStick,
            Word::LabelStickDoes,
            across - 40.0 - WIDE,
            40.0,
        ),
    ] {
        let title = TextStyle::new(30.0, Weight::Bold, vision::INK_1);
        let body = TextStyle::new(27.0, Weight::Medium, Color::rgb(195, 202, 209));
        let lines = Pen { fonts, style: body }.wrap(does.text(language), WIDE - 56.0);
        let height = 84.0 + 36.0 * lines.len() as f32;
        let plate = Rect::new(x, top, WIDE, height);
        canvas.fill_rounded_rect(plate, 28.0, Color::rgba(19, 21, 26, 232));
        Pen {
            fonts,
            style: title,
        }
        .draw(&mut canvas, x + 28.0, top + 46.0, name.text(language));
        let mut baseline = top + 86.0;
        for line in &lines {
            Pen { fonts, style: body }.draw(&mut canvas, x + 28.0, baseline, line);
            baseline += 36.0;
        }
    }
    canvas
}

// ------------------------------------------------------ The practice screen

fn paint_screen(fonts: &mut Fonts, screen: &Screen, language: Language) -> OverlayImage {
    let [w, h] = SCREEN_PX.map(|side| side as f32);
    let mut canvas = Canvas::new(SCREEN_PX[0], SCREEN_PX[1]);
    let look = usize::from(screen.workspace.clamp(1, 3)) - 1;
    let spanish = language == Language::Spanish;
    let (sky, hills) = [
        (
            [(217, 230, 238), (183, 206, 220)],
            [(143, 179, 198), (95, 139, 163)],
        ),
        (
            [(243, 217, 196), (217, 143, 121)],
            [(184, 102, 95), (127, 63, 76)],
        ),
        (
            [(207, 211, 234), (143, 151, 201)],
            [(102, 112, 173), (68, 76, 134)],
        ),
    ][look];
    let rgb = |(r, g, b): (u8, u8, u8)| Color::rgb(r, g, b);
    canvas.fill_rounded_rect_paint(
        canvas.bounds(),
        0.0,
        Gradient::linear(Point::new(0.0, 0.0), Point::new(0.0, h), &sky.map(rgb)),
    );
    for (index, color) in hills.into_iter().enumerate() {
        let (y, high, slow) = [(448.0, 27.0, 0.0065), (512.0, 21.0, 0.0089)][index];
        let mut points = vec![Point::new(0.0, h)];
        for step in 0..=64 {
            let x = w * step as f32 / 64.0;
            let phase = look as f32 * 2.0 + 2.0;
            let wave = (x * slow + phase).sin() + 0.4 * (x * slow * 2.3).sin();
            points.push(Point::new(x, y + high * wave));
        }
        points.push(Point::new(w, h));
        canvas.fill_polygon(&points, rgb(color));
    }

    let ink = Color::rgb(28, 35, 42);
    let name = match (look, spanish) {
        (0, true) => "Notas",
        (0, false) => "Notes",
        (1, true) => "Fotos",
        (1, false) => "Photos",
        (_, true) => "Música",
        (_, false) => "Music",
    };
    let bar = Rect::new(19.0, 14.0, w - 38.0, 38.0);
    canvas.fill_rounded_rect(bar, 19.0, Color::rgba(255, 255, 255, 176));
    let mark = TextStyle::new(20.0, Weight::Bold, ink);
    let plain = TextStyle::new(18.0, Weight::Medium, ink);
    let number = screen.workspace.to_string();
    fonts.draw_in(
        &mut canvas,
        mark,
        Rect::new(36.0, 14.0, 20.0, 38.0),
        Align::Center,
        &number,
    );
    fonts.draw_in(
        &mut canvas,
        plain,
        Rect::new(70.0, 14.0, 300.0, 38.0),
        Align::Start,
        name,
    );
    let window = |canvas: &mut Canvas, rect: Rect, color: Color| {
        vision::drop_shadow(canvas, rect, 14.0, 16.0);
        canvas.fill_rounded_rect(rect, 14.0, color);
    };
    match look {
        0 => {
            window(
                &mut canvas,
                Rect::new(216.0, 112.0, 592.0, 336.0),
                Color::rgb(251, 251, 249),
            );
            let faint = TextStyle::new(19.0, Weight::Medium, Color::rgb(109, 118, 125));
            fonts.draw_in(
                &mut canvas,
                faint,
                Rect::new(216.0, 124.0, 592.0, 38.0),
                Align::Center,
                name,
            );
            let line = Rect::new(256.0, 184.0, 512.0, 62.0);
            if screen.text.is_empty() {
                let hint = TextStyle::new(35.0, Weight::Medium, Color::rgb(109, 118, 125));
                let words = if spanish {
                    "Escribe aquí"
                } else {
                    "Write here"
                };
                fonts.draw_in(&mut canvas, hint, line, Align::Start, words);
            } else {
                let style = TextStyle::new(46.0, Weight::Bold, Color::rgb(21, 25, 29));
                fonts.draw_in(&mut canvas, style, line, Align::Start, &screen.text);
                let end = line.x + fonts.measure(style, &screen.text).min(line.w) + 6.0;
                canvas.fill_rounded_rect(
                    Rect::new(end, line.y + 7.0, 4.0, 48.0),
                    2.0,
                    vision::BLUE,
                );
            }
        }
        1 => {
            window(
                &mut canvas,
                Rect::new(160.0, 104.0, 448.0, 320.0),
                Color::WHITE,
            );
            let photo = Rect::new(173.0, 117.0, 422.0, 294.0);
            canvas.fill_rounded_rect_paint(
                photo,
                6.0,
                Gradient::linear(
                    Point::new(0.0, photo.y),
                    Point::new(0.0, photo.bottom()),
                    &[Color::rgb(255, 216, 168), Color::rgb(226, 114, 91)],
                ),
            );
            canvas.fill_circle(Point::new(384.0, 292.0), 54.0, Color::rgb(255, 243, 214));
            let mut coast = vec![Point::new(photo.x, photo.bottom())];
            for step in 0..=24 {
                let t = step as f32 / 24.0;
                coast.push(Point::new(
                    photo.x + photo.w * t,
                    345.0 + 24.0 * (t * 6.4 + 2.6).sin(),
                ));
            }
            coast.push(Point::new(photo.right(), photo.bottom()));
            canvas.fill_polygon(&coast, Color::rgb(109, 53, 71));
            for (y, color) in [
                (136.0, Color::rgb(127, 179, 166)),
                (280.0, Color::rgb(79, 111, 156)),
            ] {
                window(&mut canvas, Rect::new(640.0, y, 224.0, 120.0), Color::WHITE);
                canvas.fill_rounded_rect(Rect::new(651.0, y + 11.0, 202.0, 98.0), 5.0, color);
            }
        }
        _ => {
            let night = Color::rgb(29, 32, 56);
            let pink = Color::rgb(240, 167, 160);
            window(&mut canvas, Rect::new(312.0, 120.0, 400.0, 312.0), night);
            canvas.fill_rounded_rect(Rect::new(344.0, 152.0, 160.0, 160.0), 13.0, pink);
            canvas.fill_circle(Point::new(424.0, 232.0), 45.0, night);
            canvas.fill_circle(Point::new(424.0, 232.0), 11.0, pink);
            for (rect, alpha) in [
                (Rect::new(528.0, 176.0, 144.0, 16.0), 208),
                (Rect::new(528.0, 206.0, 96.0, 13.0), 112),
                (Rect::new(344.0, 344.0, 336.0, 6.0), 56),
                (Rect::new(344.0, 344.0, 152.0, 6.0), 255),
            ] {
                canvas.fill_rounded_rect(rect, rect.h * 0.5, Color::WHITE.with_alpha(alpha));
            }
            canvas.fill_polygon(
                &[
                    Point::new(500.0, 374.0),
                    Point::new(500.0, 406.0),
                    Point::new(528.0, 390.0),
                ],
                Color::WHITE,
            );
        }
    }
    let mut image = picture(&canvas);
    round_corners(&mut image, 18.0);
    image
}

/// Cuts the corners of an opaque picture.
fn round_corners(image: &mut OverlayImage, radius: f32) {
    let (w, h) = (image.width as f32, image.height as f32);
    let (pixels, _) = image.rgba.as_chunks_mut::<4>();
    for (index, pixel) in pixels.iter_mut().enumerate() {
        let x = (index as u32 % image.width) as f32 + 0.5;
        let y = (index as u32 / image.width) as f32 + 0.5;
        let dx = (radius - x).max(x - (w - radius)).max(0.0);
        let dy = (radius - y).max(y - (h - radius)).max(0.0);
        if dx > 0.0 && dy > 0.0 {
            let cover = (radius + 0.5 - dx.hypot(dy)).clamp(0.0, 1.0);
            *pixel = pixel.map(|c| (f32::from(c) * cover).round() as u8);
        }
    }
}
