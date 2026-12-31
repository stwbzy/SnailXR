//! Text and icons as coverage masks, measured and rasterized once per size and kept. Both
//! painters use the same masks; the color is applied when drawing.

use std::collections::HashMap;
use std::rc::Rc;

use snail_ui::{pieces, Canvas, Color, Fonts, Language, TextStyle, Weight};

/// The window's own fonts: Inter at the optical size each use has, and a monospace for commands
/// and the log.
const TEXT: &[u8] = include_bytes!("../assets/Inter-Text-Medium-Latin1.ttf");
const BOLD: &[u8] = include_bytes!("../assets/Inter-Text-SemiBold-Latin1.ttf");
const TITLE: &[u8] = include_bytes!("../assets/Inter-Display-SemiBold-Latin1.ttf");
/// What each lacks of the Latin, Greek and Cyrillic of the other languages. Japanese, Korean and
/// Chinese come from the fonts of the menu.
const TEXT_WIDE: &[u8] = include_bytes!("../assets/Inter-Text-Medium-Wide.ttf");
const BOLD_WIDE: &[u8] = include_bytes!("../assets/Inter-Text-SemiBold-Wide.ttf");
const TITLE_WIDE: &[u8] = include_bytes!("../assets/Inter-Display-SemiBold-Wide.ttf");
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
    /// Text.
    Text,
    /// Titles and big numbers.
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
    /// Start and stop.
    Power,
    /// Sound in the headset.
    Sound,
    /// Microphone.
    Mic,
    /// Hand tracking.
    Hand,
    /// Bars of signal: the adaptive bitrate.
    Signal,
    /// Video.
    Film,
    /// Headsets.
    Headset,
    /// This PC.
    Tower,
    /// Log.
    Lines,
    /// Language.
    Globe,
    /// Back.
    Back,
    /// Opens another page.
    Next,
    /// Close.
    Close,
    /// Right.
    Check,
    /// Look at this.
    Alert,
}

/// What to rasterize: a text in a font, or an icon, at a size in physical pixels.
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

/// The fonts, and everything already rasterized with them.
pub struct Glyphs {
    text: Fonts,
    bold: Fonts,
    title: Fonts,
    mono: Fonts,
    masks: HashMap<Run, Rc<Mask>>,
    wraps: HashMap<(Run, u32), Rc<[Rc<str>]>>,
    widths: HashMap<Run, f32>,
    language: Language,
}

fn quarters(size: f32) -> u32 {
    (size * 4.0).round().max(1.0) as u32
}

impl Glyphs {
    /// Loads the fonts.
    pub fn new() -> Result<Self, String> {
        let load = |bytes, more| Fonts::from_ttf(bytes, more).map_err(|e| format!("fonts: {e:?}"));
        Ok(Self {
            text: load(TEXT, Some(TEXT_WIDE))?,
            bold: load(BOLD, Some(BOLD_WIDE))?,
            title: load(TITLE, Some(TITLE_WIDE))?,
            mono: load(MONO, None)?,
            masks: HashMap::new(),
            wraps: HashMap::new(),
            widths: HashMap::new(),
            language: Language::default(),
        })
    }

    /// The characters that Japanese, Korean and Chinese share are drawn as `language` does.
    pub fn set_language(&mut self, language: Language) {
        if self.language == language {
            return;
        }
        self.language = language;
        for fonts in [
            &mut self.text,
            &mut self.bold,
            &mut self.title,
            &mut self.mono,
        ] {
            fonts.set_language(language);
        }
        self.masks.clear();
        self.wraps.clear();
        self.widths.clear();
    }

    /// The run that shows `text` in `style`, for a window drawn at `scale`.
    pub fn run(&self, text: &str, style: Type, scale: f32) -> Run {
        Run::Words {
            text: text.into(),
            face: style.face,
            bold: style.bold && style.face == Face::Text,
            tabular: style.tabular,
            size: quarters(style.size * scale),
        }
    }

    /// The fonts, style, and oversampling factor of a run.
    fn fonts(&mut self, run: &Run) -> Option<(&mut Fonts, TextStyle, usize)> {
        let Run::Words {
            face,
            bold,
            tabular,
            size,
            ..
        } = *run
        else {
            return None;
        };
        let size_px = size as f32 / 4.0;
        let fine = fine_for(size_px);
        let mut style = TextStyle::new(size_px * fine as f32, Weight::Medium, Color::WHITE);
        if tabular {
            style = style.tabular();
        }
        let fonts = match face {
            Face::Text if bold => &mut self.bold,
            Face::Text => &mut self.text,
            Face::Title => {
                // Letters look further apart the bigger they are.
                style = style.tracked(if size_px > 24.0 { -0.022 } else { -0.014 });
                &mut self.title
            }
            Face::Mono => &mut self.mono,
        };
        Some((fonts, style, fine))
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

/// Greedy line breaking: between words, and in Japanese and Chinese between characters. `fits` says whether a piece fits in a line.
fn break_lines(text: &str, mut fits: impl FnMut(&str) -> bool, lines: &mut Vec<Rc<str>>) {
    let mut line = String::new();
    // Spaces at the start indent (the script to read).
    let indent = &text[..text.len() - text.trim_start_matches(' ').len()];
    line.push_str(indent);
    for (spaced, word) in pieces(text) {
        let longer = if spaced && line.len() > indent.len() {
            format!("{line} {word}")
        } else {
            format!("{line}{word}")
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

/// The shape of an icon, as the `d` of an SVG path.
const fn shape(icon: Icon) -> &'static str {
    match icon {
        Icon::Power => "M12 3.5v8M7 6.5a7.5 7.5 0 1 0 10 0",
        Icon::Sound => {
            "M4 10v4h3.5L12 18V6L7.5 10H4ZM15.5 9.2a4 4 0 0 1 0 5.6M18 6.5a8 8 0 0 1 0 11"
        }
        Icon::Mic => {
            "M9 6a3 3 0 0 1 6 0v5a3 3 0 0 1-6 0ZM5.5 11.5a6.5 6.5 0 0 0 13 0M12 18v3"
        }
        Icon::Hand => {
            "M8 12.5V6.3a1.5 1.5 0 0 1 3 0V11m0-.5V4.8a1.5 1.5 0 0 1 3 0V11m0-4a1.5 1.5 0 0 1 3 0v6.5A6.5 6.5 0 0 1 10.5 20c-2.6 0-4-1.3-5.2-3.4L3.6 13.5a1.5 1.5 0 0 1 2.6-1.5L8 14.5"
        }
        Icon::Signal => "M4 18V14M9.3 18v-7M14.7 18V8M20 18V5",
        Icon::Film => {
            "M6 6h6.5a3 3 0 0 1 3 3v6a3 3 0 0 1-3 3H6a3 3 0 0 1-3-3V9a3 3 0 0 1 3-3ZM15.5 11l5.5-3v8l-5.5-3"
        }
        Icon::Headset => {
            "M6.5 7h11A3.5 3.5 0 0 1 21 10.5v3A3.5 3.5 0 0 1 17.5 17h-1.8c-1 0-1.7-.6-2.2-1.4a1.8 1.8 0 0 0-3 0C10 16.4 9.3 17 8.3 17H6.5A3.5 3.5 0 0 1 3 13.5v-3A3.5 3.5 0 0 1 6.5 7Z"
        }
        Icon::Tower => {
            "M9 3h6a2.5 2.5 0 0 1 2.5 2.5v13A2.5 2.5 0 0 1 15 21H9a2.5 2.5 0 0 1-2.5-2.5v-13A2.5 2.5 0 0 1 9 3ZM10 7h4M10 10.5h4M12 16.5v.1"
        }
        Icon::Lines => "M4 7h16M4 12h16M4 17h10",
        Icon::Globe => {
            "M3.5 12a8.5 8.5 0 0 0 17 0a8.5 8.5 0 0 0-17 0ZM3.5 12h17M12 3.5c-5 5-5 12 0 17M12 3.5c5 5 5 12 0 17"
        }
        Icon::Back => "M14.5 5.5L8 12l6.5 6.5",
        Icon::Next => "M9.5 5.5L16 12l-6.5 6.5",
        Icon::Close => "M6.5 6.5l11 11M17.5 6.5l-11 11",
        Icon::Check => "M5.5 12.5l4.2 4.2l8.8-9.4",
        Icon::Alert => "M12 5.5v8M12 18v.1",
    }
}

/// The numbers of a path, up to the next letter.
fn numbers(text: &str) -> Vec<f32> {
    let mut out = Vec::new();
    let mut now = String::new();
    for c in text.chars() {
        let ends = match c {
            '0'..='9' => false,
            '.' => now.contains('.'),
            _ => true,
        };
        if ends {
            out.extend(now.parse::<f32>());
            now.clear();
        }
        if !matches!(c, ' ' | ',') {
            now.push(c);
        }
    }
    out.extend(now.parse::<f32>());
    out
}

/// The strokes of a path. It knows the commands the icons use: `M L H V C A Z`, in both cases.
fn strokes(path: &str) -> Vec<Stroke> {
    let mut all: Vec<Stroke> = Vec::new();
    let mut at = (0.0, 0.0);
    let mut rest = path;
    while let Some(command) = rest.chars().next() {
        let tail = &rest[1..];
        let end = tail
            .find(|c: char| c.is_ascii_alphabetic())
            .unwrap_or(tail.len());
        let n = numbers(&tail[..end]);
        rest = &tail[end..];
        let takes = match command.to_ascii_uppercase() {
            'M' | 'L' => 2,
            'H' | 'V' => 1,
            'C' => 6,
            'A' => 7,
            _ => {
                if let Some(stroke) = all.last_mut() {
                    at = stroke[0];
                    stroke.push(at);
                }
                continue;
            }
        };
        for n in n.chunks_exact(takes) {
            let from = if command.is_ascii_lowercase() {
                at
            } else {
                (0.0, 0.0)
            };
            let p = |i: usize| (from.0 + n[i], from.1 + n[i + 1]);
            match command.to_ascii_uppercase() {
                'M' => {
                    at = p(0);
                    all.push(vec![at]);
                    continue;
                }
                _ if all.is_empty() => continue,
                _ => {}
            }
            let stroke = all.last_mut().expect("a path begins with M");
            match command.to_ascii_uppercase() {
                'L' => stroke.push(p(0)),
                'H' => stroke.push((from.0 + n[0], at.1)),
                'V' => stroke.push((at.0, from.1 + n[0])),
                'C' => curve(stroke, at, p(0), p(2), p(4)),
                _ => arc(stroke, at, n[0], n[3] > 0.5, n[4] > 0.5, p(5)),
            }
            at = *stroke.last().expect("just pushed");
        }
    }
    all
}

fn curve(stroke: &mut Stroke, a: (f32, f32), b: (f32, f32), c: (f32, f32), d: (f32, f32)) {
    stroke.extend((1..=10).map(|i| {
        let t = i as f32 / 10.0;
        let u = 1.0 - t;
        let (p, q, r, s) = (u * u * u, 3.0 * u * u * t, 3.0 * u * t * t, t * t * t);
        (
            p * a.0 + q * b.0 + r * c.0 + s * d.0,
            p * a.1 + q * b.1 + r * c.1 + s * d.1,
        )
    }));
}

/// A round arc, the SVG way: from here to there, the long or the short way round.
fn arc(
    stroke: &mut Stroke,
    from: (f32, f32),
    radius: f32,
    large: bool,
    clockwise: bool,
    to: (f32, f32),
) {
    let half = ((to.0 - from.0) * 0.5, (to.1 - from.1) * 0.5);
    let reach = half.0.hypot(half.1);
    let radius = radius.max(reach);
    if reach <= f32::EPSILON {
        return;
    }
    let off = (radius * radius - reach * reach).max(0.0).sqrt() / reach;
    let off = if large == clockwise { -off } else { off };
    let center = (
        from.0 + half.0 - half.1 * off,
        from.1 + half.1 + half.0 * off,
    );
    let turn = std::f32::consts::TAU;
    let start = (from.1 - center.1).atan2(from.0 - center.0);
    let mut sweep = (to.1 - center.1).atan2(to.0 - center.0) - start;
    if clockwise && sweep < 0.0 {
        sweep += turn;
    } else if !clockwise && sweep > 0.0 {
        sweep -= turn;
    }
    stroke.extend((1..=16).map(|i| {
        let a = start + sweep * i as f32 / 16.0;
        (center.0 + radius * a.cos(), center.1 + radius * a.sin())
    }));
}

/// Coverage from the distance to the strokes: round caps and joints for free.
fn icon_mask(icon: Icon, size: f32) -> Mask {
    let unit = size / 24.0;
    let half = unit
        * match icon {
            Icon::Check | Icon::Alert | Icon::Back => 1.15,
            _ => 0.85,
        };
    let side = (size + 4.0).ceil() as u32;
    let center = side as f32 * 0.5;
    let strokes = strokes(shape(icon));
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
    fn the_mask_of_every_font_and_icon_covers_the_ink() {
        let mut glyphs = Glyphs::new().unwrap();
        for face in [Face::Text, Face::Title, Face::Mono] {
            for style in [
                Type::new(face, 20.0, 24.0),
                Type::new(face, 20.0, 24.0).bold(),
            ] {
                let run = glyphs.run("Ágil 70", style, 1.5);
                assert!(glyphs.width(&run) > 60.0);
                let mask = glyphs.mask(&run);
                assert!(mask.coverage.iter().any(|&c| c > 200));
                assert!(!touches_its_border(&mask), "{face:?}: cuts the letters");
            }
        }
        for icon in [
            Icon::Power,
            Icon::Sound,
            Icon::Mic,
            Icon::Hand,
            Icon::Signal,
            Icon::Film,
            Icon::Headset,
            Icon::Tower,
            Icon::Lines,
            Icon::Back,
            Icon::Close,
            Icon::Check,
            Icon::Alert,
        ] {
            let mask = glyphs.mask(&icon_run(icon, 32.0, 1.0));
            assert!(mask.coverage.contains(&255), "{icon:?}");
            assert!(!touches_its_border(&mask), "{icon:?}");
        }
    }

    fn touches_its_border(mask: &Mask) -> bool {
        let (w, h) = (mask.width as usize, mask.height as usize);
        (0..w).any(|x| mask.coverage[x] > 0 || mask.coverage[(h - 1) * w + x] > 0)
    }

    #[test]
    fn paths_are_read_as_svg_writes_them() {
        assert_eq!(
            strokes("M4 7h16m-2-.5V5l1 1Z"),
            [
                vec![(4.0, 7.0), (20.0, 7.0)],
                vec![(18.0, 6.5), (18.0, 5.0), (19.0, 6.0), (18.0, 6.5)]
            ]
        );
        // Half a turn over the top, from the left of a circle to its right.
        let round = &strokes("M0 5a5 5 0 0 1 10 0")[0];
        assert!(round
            .iter()
            .any(|p| (p.0 - 5.0).abs() < 0.01 && p.1.abs() < 0.01));
        let last = round.last().unwrap();
        assert!((last.0 - 10.0).abs() < 0.01 && (last.1 - 5.0).abs() < 0.01);
        // The power sign goes round the long way, under the center.
        let long = &strokes("M7 6.5a7.5 7.5 0 1 0 10 0")[0];
        assert!(long.iter().any(|p| p.1 > 18.0) && long.iter().all(|p| p.1 > 6.0));
    }

    #[test]
    fn large_hidpi_titles_and_numbers_are_not_dropped() {
        let mut glyphs = Glyphs::new().unwrap();
        let run = glyphs.run("70 Á", Type::new(Face::Title, 70.0, 72.0), 3.0);
        let mask = glyphs.mask(&run);
        assert!(mask.width > 0 && mask.height > 0);
        assert!(mask.coverage.iter().any(|&c| c > 200));
    }

    #[test]
    fn a_long_text_is_cut_to_its_width() {
        let mut glyphs = Glyphs::new().unwrap();
        let style = Type::new(Face::Text, 16.0, 24.0);
        let run = glyphs.run("un nombre de visor larguísimo", style, 1.0);
        let short = glyphs.shorten(&run, 90.0);
        assert!(glyphs.width(&short) <= 90.0);
        assert!(short.words().unwrap().ends_with('…'));
        assert_eq!(glyphs.shorten(&run, 900.0), run);
    }
}
