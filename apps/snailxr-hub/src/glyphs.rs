//! Text and icons as coverage masks, measured and rasterized once per size and kept. Both
//! painters use the same masks; the color is applied when drawing.

use std::collections::HashMap;
use std::rc::Rc;

use snail_ui::{Appearance, Canvas, Color, Fonts, TextStyle, Weight};

/// The window's monospace (commands and the log): `snail-ui` ships none.
const MONO: &[u8] = include_bytes!("../assets/NotoSansMono-Regular-Latin1.ttf");
/// Small text is drawn this many times bigger and averaged down: `Fonts` puts every letter on a
/// whole pixel, which at 15 pixels leaves uneven gaps. Above 48 px the rounding error is small and
/// `snail-ui` caps glyphs at 512 px, so the oversampling steps down cleanly for 4K / HiDPI.
fn fine_for(size_px: f32) -> usize {
    if size_px <= 48.0 {
        4
    } else if size_px <= 96.0 {
        2
    } else {
        1
    }
}
/// Masks and wrapped paragraphs kept before starting over.
const KEPT: usize = 3_000;

/// Which font.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Face {
    /// The look's text font.
    Text,
    /// The look's font for titles and numbers.
    Title,
    /// Monospace.
    Mono,
}

/// How a text is set, in design units.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Type {
    /// Font.
    pub face: Face,
    /// Em size.
    pub size: f32,
    /// Distance between baselines.
    pub line: f32,
    /// Bold or medium.
    pub bold: bool,
    /// Digits of equal width, for numbers that change.
    pub tabular: bool,
}

impl Type {
    /// Medium text.
    pub const fn new(face: Face, size: f32, line: f32) -> Self {
        Self {
            face,
            size,
            line,
            bold: false,
            tabular: false,
        }
    }

    /// The same in bold.
    pub const fn bold(self) -> Self {
        Self { bold: true, ..self }
    }

    /// The same with digits of equal width.
    pub const fn tabular(self) -> Self {
        Self {
            tabular: true,
            ..self
        }
    }
}

/// The window's own icons, drawn with one round stroke.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Icon {
    /// State: a pulse.
    Pulse,
    /// Options: two sliders.
    Sliders,
    /// Headsets.
    Headset,
    /// Log: three lines.
    Lines,
    /// This PC: a tower.
    Tower,
    /// Right.
    Check,
    /// Look at this.
    Alert,
}

/// What to rasterize: a text in a font of a look, or an icon, at a size in physical pixels.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub enum Run {
    /// A text.
    Words {
        /// The text.
        text: Rc<str>,
        /// Font.
        face: Face,
        /// Bold.
        bold: bool,
        /// Digits of equal width.
        tabular: bool,
        /// Em size in quarters of a pixel.
        size: u32,
        /// Which look's fonts.
        look: usize,
    },
    /// An icon, `size` quarters of a pixel wide.
    Icon {
        /// Which.
        icon: Icon,
        /// Side of its box in quarters of a pixel.
        size: u32,
    },
}

impl Run {
    /// The text, if it is one.
    #[cfg(test)]
    pub fn words(&self) -> Option<&str> {
        match self {
            Self::Words { text, .. } => Some(text),
            Self::Icon { .. } => None,
        }
    }
}

/// Coverage of a run. The origin is the left end of the baseline (the center of an icon).
#[derive(Clone, Debug, Default)]
pub struct Mask {
    /// Size in pixels.
    pub width: u32,
    /// Size in pixels.
    pub height: u32,
    /// Left edge from the origin.
    pub left: i32,
    /// Top edge from the origin.
    pub top: i32,
    /// One byte per pixel.
    pub coverage: Vec<u8>,
}

/// Fonts of the looks used so far, and everything already rasterized with them.
pub struct Glyphs {
    looks: [Option<Fonts>; crate::look::COUNT],
    mono: Fonts,
    masks: HashMap<Run, Rc<Mask>>,
    wraps: HashMap<(Run, u32), Rc<[Rc<str>]>>,
    widths: HashMap<Run, f32>,
}

fn quarters(size: f32) -> u32 {
    (size * 4.0).round().max(1.0) as u32
}

impl Glyphs {
    /// Loads the monospace; the looks' fonts come when first used.
    pub fn new() -> Result<Self, String> {
        Ok(Self {
            looks: [None, None, None, None],
            mono: Fonts::from_ttf(MONO).map_err(|e| format!("fonts: {e:?}"))?,
            masks: HashMap::new(),
            wraps: HashMap::new(),
            widths: HashMap::new(),
        })
    }

    /// The run that shows `text` in `style`, for a window drawn at `scale`.
    pub fn run(&self, text: &str, style: Type, look: usize, scale: f32) -> Run {
        Run::Words {
            text: text.into(),
            face: style.face,
            bold: style.bold && style.face != Face::Mono,
            tabular: style.tabular,
            size: quarters(style.size * scale),
            look: if style.face == Face::Mono { 0 } else { look },
        }
    }

    /// The fonts, style, and oversampling factor of a run.
    fn fonts(&mut self, run: &Run) -> Option<(&mut Fonts, TextStyle, usize)> {
        let Run::Words {
            face,
            bold,
            tabular,
            size,
            look,
            ..
        } = *run
        else {
            return None;
        };
        let size_px = size as f32 / 4.0;
        let fine = fine_for(size_px);
        let weight = if bold { Weight::Bold } else { Weight::Medium };
        let mut style = TextStyle::new(size_px * fine as f32, weight, Color::WHITE);
        if tabular {
            style = style.tabular();
        }
        if face == Face::Title {
            // The geometric face is loose at big sizes; the round ones already touch.
            let tracking = [-0.02, -0.01, 0.005, 0.005].get(look).copied();
            style = style.display().tracked(tracking.unwrap_or(0.0));
        }
        if face == Face::Mono {
            return Some((&mut self.mono, style, fine));
        }
        let slot = self.looks.get_mut(look)?;
        if slot.is_none() {
            *slot = Fonts::with_set(Appearance::CLASSIC[look].font_category().set()).ok();
        }
        slot.as_mut().map(|fonts| (fonts, style, fine))
    }

    /// Width of a run in physical pixels.
    pub fn width(&mut self, run: &Run) -> f32 {
        if let Some(width) = self.widths.get(run) {
            return *width;
        }
        let Run::Words { text, .. } = run else {
            return 0.0;
        };
        let text = text.clone();
        let width = self.fonts(run).map_or(0.0, |(fonts, style, fine)| {
            fonts.measure(style, &text) / fine as f32
        });
        if self.widths.len() > KEPT {
            self.widths.clear();
        }
        self.widths.insert(run.clone(), width);
        width
    }

    /// Height of the capitals of a run, in physical pixels.
    pub fn cap_height(&mut self, run: &Run) -> f32 {
        self.fonts(run).map_or(0.0, |(fonts, style, fine)| {
            fonts.line_metrics(style).cap_height / fine as f32
        })
    }

    /// The words of `run` broken into lines of at most `width` physical pixels. Words longer than
    /// a line (a path, a hash) are broken where it ends.
    pub fn wrap(&mut self, run: &Run, width: f32) -> Rc<[Rc<str>]> {
        let key = (run.clone(), width.round().max(1.0) as u32);
        if let Some(lines) = self.wraps.get(&key) {
            return lines.clone();
        }
        let Run::Words { text, .. } = run else {
            return Rc::from([]);
        };
        let text = text.clone();
        let lines: Rc<[Rc<str>]> = match self.fonts(run) {
            Some((fonts, style, fine)) => {
                let mut lines: Vec<Rc<str>> = Vec::new();
                for paragraph in text.split('\n') {
                    break_lines(
                        paragraph,
                        |piece| fonts.measure(style, piece) <= width * fine as f32,
                        &mut lines,
                    );
                }
                lines.into()
            }
            None => Rc::from([]),
        };
        if self.wraps.len() > KEPT {
            self.wraps.clear();
        }
        self.wraps.insert(key, lines.clone());
        lines
    }

    /// `text` cut with «…» to `width` physical pixels.
    pub fn shorten(&mut self, run: &Run, width: f32) -> Run {
        if self.width(run) <= width {
            return run.clone();
        }
        let Run::Words {
            text,
            face,
            bold,
            tabular,
            size,
            look,
        } = run.clone()
        else {
            return run.clone();
        };
        let short = self
            .fonts(run)
            .map(|(fonts, style, fine)| fonts.ellipsize(style, &text, width * fine as f32))
            .unwrap_or_default();
        Run::Words {
            text: short.into(),
            face,
            bold,
            tabular,
            size,
            look,
        }
    }

    /// The coverage of a run.
    pub fn mask(&mut self, run: &Run) -> Rc<Mask> {
        if let Some(mask) = self.masks.get(run) {
            return mask.clone();
        }
        let mask = Rc::new(match run {
            Run::Words { text, .. } => {
                let text = text.clone();
                self.fonts(run)
                    .map(|(fonts, style, fine)| words_mask(fonts, style, fine, &text))
                    .unwrap_or_default()
            }
            Run::Icon { icon, size } => icon_mask(*icon, *size as f32 / 4.0),
        });
        if self.masks.len() > KEPT {
            self.masks.clear();
        }
        self.masks.insert(run.clone(), mask.clone());
        mask
    }
}

/// An icon of `size` design units for a window drawn at `scale`.
pub fn icon_run(icon: Icon, size: f32, scale: f32) -> Run {
    Run::Icon {
        icon,
        size: quarters(size * scale),
    }
}

/// Greedy line breaking. `fits` says whether a piece fits in a line.
fn break_lines(text: &str, mut fits: impl FnMut(&str) -> bool, lines: &mut Vec<Rc<str>>) {
    let mut line = String::new();
    for word in text.split(' ') {
        let longer = if line.is_empty() {
            word.to_owned()
        } else {
            format!("{line} {word}")
        };
        if fits(&longer) {
            line = longer;
            continue;
        }
        if !line.is_empty() {
            lines.push(std::mem::take(&mut line).into());
        }
        // Too long for a line of its own: as many characters as fit, again and again.
        let mut rest = word;
        while !fits(rest) {
            let mut end = rest.chars().next().map_or(0, char::len_utf8);
            for (at, ch) in rest.char_indices().skip(1) {
                if !fits(&rest[..at + ch.len_utf8()]) {
                    break;
                }
                end = at + ch.len_utf8();
            }
            if end == 0 || end >= rest.len() {
                break;
            }
            lines.push(rest[..end].into());
            rest = &rest[end..];
        }
        rest.clone_into(&mut line);
    }
    lines.push(line.into());
}

fn words_mask(fonts: &mut Fonts, style: TextStyle, fine: usize, text: &str) -> Mask {
    let fine_f = fine as f32;
    let metrics = fonts.line_metrics(style);
    let size = style.size / fine_f;
    let pad = (size * 0.2).ceil() + 1.0;
    let up = (metrics.ascent.max(metrics.cap_height) / fine_f).ceil() + pad;
    let down = (-metrics.descent / fine_f).max(size * 0.25).ceil() + pad;
    let width = (fonts.measure(style, text) / fine_f + pad * 2.0)
        .ceil()
        .max(1.0);
    if width > 8_000.0 || text.trim().is_empty() {
        return Mask::default();
    }
    let (width, height) = (width as usize, (up + down) as usize);
    let mut canvas = Canvas::new((width * fine) as u32, (height * fine) as u32);
    fonts.draw(&mut canvas, style, pad * fine_f, up * fine_f, text);
    let pixels = canvas.pixels();
    let mut coverage = Vec::with_capacity(width * height);
    for y in 0..height {
        for x in 0..width {
            let sum: usize = (0..fine)
                .flat_map(|row| {
                    let start = (y * fine + row) * width * fine + x * fine;
                    &pixels[start..start + fine]
                })
                .map(|px| usize::from(px[3]))
                .sum();
            coverage.push(((sum + fine * fine / 2) / (fine * fine)) as u8);
        }
    }
    Mask {
        width: width as u32,
        height: height as u32,
        left: -(pad as i32),
        top: -(up as i32),
        coverage,
    }
}

/// One stroke of an icon: its points, in a 24 × 24 box.
type Stroke = Vec<(f32, f32)>;

fn arc(x: f32, y: f32, radius: f32, from: f32, to: f32) -> Stroke {
    (0..=12)
        .map(|i| {
            let a = (from + (to - from) * i as f32 / 12.0).to_radians();
            (x + radius * a.cos(), y + radius * a.sin())
        })
        .collect()
}

fn curve(a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) -> Stroke {
    (0..=10)
        .map(|i| {
            let t = i as f32 / 10.0;
            let u = 1.0 - t;
            let (p, q, r, s) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
            (
                p * a.0 + q * b.0 + r * c.0 + s * d.0,
                p * a.1 + q * b.1 + r * c.1 + s * d.1,
            )
        })
        .collect()
}

fn strokes(icon: Icon) -> Vec<Stroke> {
    match icon {
        Icon::Pulse => vec![vec![
            (2.0, 12.0),
            (6.5, 12.0),
            (8.5, 7.0),
            (12.5, 17.0),
            (15.0, 10.0),
            (16.5, 12.0),
            (22.0, 12.0),
        ]],
        Icon::Sliders => vec![
            vec![(3.0, 7.0), (12.0, 7.0)],
            vec![(18.0, 7.0), (21.0, 7.0)],
            vec![(3.0, 17.0), (6.0, 17.0)],
            vec![(12.0, 17.0), (21.0, 17.0)],
            arc(15.0, 7.0, 3.0, 0.0, 360.0),
            arc(9.0, 17.0, 3.0, 0.0, 360.0),
        ],
        Icon::Headset => {
            // Goggles: a rounded box whose lower edge lifts over the nose.
            let mut line = vec![(6.0, 7.0), (18.0, 7.0)];
            line.extend(arc(18.0, 10.5, 3.5, -90.0, 0.0));
            line.extend(arc(18.0, 13.5, 3.5, 0.0, 90.0));
            line.extend(curve(
                (16.5, 17.0),
                (15.0, 17.0),
                (14.5, 14.5),
                (12.0, 14.5),
            ));
            line.extend(curve((12.0, 14.5), (9.5, 14.5), (9.0, 17.0), (7.5, 17.0)));
            line.extend(arc(6.0, 13.5, 3.5, 90.0, 180.0));
            line.extend(arc(6.0, 10.5, 3.5, 180.0, 270.0));
            vec![line]
        }
        Icon::Lines => vec![
            vec![(4.0, 6.0), (20.0, 6.0)],
            vec![(4.0, 12.0), (20.0, 12.0)],
            vec![(4.0, 18.0), (14.0, 18.0)],
        ],
        Icon::Tower => vec![
            vec![
                (7.0, 2.5),
                (17.0, 2.5),
                (17.0, 21.5),
                (7.0, 21.5),
                (7.0, 2.5),
            ],
            vec![(10.0, 7.0), (14.0, 7.0)],
            vec![(10.0, 10.5), (14.0, 10.5)],
            vec![(12.0, 17.0), (12.0, 17.1)],
        ],
        Icon::Check => vec![vec![(5.0, 12.5), (10.0, 17.5), (19.0, 6.5)]],
        Icon::Alert => vec![
            vec![(12.0, 4.0), (12.0, 14.0)],
            vec![(12.0, 19.5), (12.0, 19.6)],
        ],
    }
}

/// Coverage from the distance to the strokes: round caps and joints for free.
fn icon_mask(icon: Icon, size: f32) -> Mask {
    let unit = size / 24.0;
    let half = unit
        * match icon {
            Icon::Check | Icon::Alert => 1.5,
            _ => 1.0,
        };
    let side = (size + 4.0).ceil() as u32;
    let center = side as f32 * 0.5;
    let strokes = strokes(icon);
    let mut coverage = Vec::with_capacity((side * side) as usize);
    for y in 0..side {
        for x in 0..side {
            let p = (
                (x as f32 + 0.5 - center) / unit + 12.0,
                (y as f32 + 0.5 - center) / unit + 12.0,
            );
            let mut nearest = f32::MAX;
            for stroke in &strokes {
                for pair in stroke.windows(2) {
                    nearest = nearest.min(to_segment(p, pair[0], pair[1]));
                }
            }
            let alpha = (half - nearest * unit + 0.5).clamp(0.0, 1.0);
            coverage.push((alpha * 255.0 + 0.5) as u8);
        }
    }
    Mask {
        width: side,
        height: side,
        left: -((side / 2) as i32),
        top: -((side / 2) as i32),
        coverage,
    }
}

fn to_segment(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let (dx, dy) = (b.0 - a.0, b.1 - a.1);
    let length = dx * dx + dy * dy;
    let t = if length > 0.0 {
        (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / length).clamp(0.0, 1.0)
    } else {
        0.0
    };
    (p.0 - a.0 - dx * t).hypot(p.1 - a.1 - dy * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(text: &str, columns: usize) -> Vec<String> {
        let mut out = Vec::new();
        break_lines(text, |piece| piece.chars().count() <= columns, &mut out);
        out.iter().map(|l| l.to_string()).collect()
    }

    #[test]
    fn lines_break_at_spaces_and_long_words_where_the_line_ends() {
        assert_eq!(lines("uno dos tres", 7), ["uno dos", "tres"]);
        assert_eq!(
            lines("sha 0123456789ab", 5),
            ["sha", "01234", "56789", "ab"]
        );
        assert_eq!(lines("", 5), [""]);
        assert_eq!(
            lines("ññññññ", 4),
            ["ññññ", "ññ"],
            "never inside a character"
        );
        assert_eq!(lines("ab", 0), ["a", "b"], "a hopeless width still ends");
        let command = "printf '%s  %s\\n' 4c1e && bash '/home/ana/x y.sh'";
        assert_eq!(
            lines(command, 9).concat().replace(' ', ""),
            command.replace(' ', ""),
            "nothing is lost"
        );
    }

    #[test]
    fn every_look_has_its_fonts_and_the_mask_covers_the_ink() {
        let mut glyphs = Glyphs::new().unwrap();
        for look in 0..crate::look::COUNT {
            for face in [Face::Text, Face::Title, Face::Mono] {
                let run = glyphs.run("Ágil 70", Type::new(face, 20.0, 24.0).bold(), look, 1.5);
                assert!(glyphs.width(&run) > 60.0);
                let mask = glyphs.mask(&run);
                assert!(mask.coverage.iter().any(|&c| c > 200));
                let (w, h) = (mask.width as usize, mask.height as usize);
                let edge =
                    (0..w).any(|x| mask.coverage[x] > 0 || mask.coverage[(h - 1) * w + x] > 0);
                assert!(!edge, "look {look} {face:?}: the mask cuts the letters");
            }
        }
        for icon in [
            Icon::Pulse,
            Icon::Sliders,
            Icon::Headset,
            Icon::Lines,
            Icon::Tower,
            Icon::Check,
            Icon::Alert,
        ] {
            assert!(glyphs
                .mask(&icon_run(icon, 32.0, 1.0))
                .coverage
                .contains(&255));
        }
    }

    #[test]
    fn large_hidpi_titles_and_numbers_are_not_dropped() {
        let mut glyphs = Glyphs::new().unwrap();
        let run = glyphs.run("70 Á", Type::new(Face::Title, 70.0, 72.0).bold(), 0, 3.0);
        let mask = glyphs.mask(&run);
        assert!(mask.width > 0 && mask.height > 0);
        assert!(mask.coverage.iter().any(|&c| c > 200));
    }

    #[test]
    fn a_long_text_is_cut_to_its_width() {
        let mut glyphs = Glyphs::new().unwrap();
        let style = Type::new(Face::Text, 16.0, 24.0);
        let run = glyphs.run("un nombre de visor larguísimo", style, 0, 1.0);
        let short = glyphs.shorten(&run, 90.0);
        assert!(glyphs.width(&short) <= 90.0);
        assert!(short.words().unwrap().ends_with('…'));
        assert_eq!(glyphs.shorten(&run, 900.0), run);
    }
}
