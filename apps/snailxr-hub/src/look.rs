//! The colors of the panel: one solid light look and one solid dark one. Nothing here is
//! translucent over the desktop; the alphas are only laid over the panel's own surfaces.

use snail_ui::Color;

/// Which look the user asked for.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Theme {
    /// The desktop's.
    #[default]
    Auto,
    /// Always light.
    Light,
    /// Always dark.
    Dark,
}

impl Theme {
    /// In the order shown.
    pub const ALL: [Self; 3] = [Self::Auto, Self::Light, Self::Dark];

    /// The value of `appearance` in `hub.conf`.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Light => "light",
            Self::Dark => "dark",
        }
    }

    /// The theme a setting value means. The names of the looks of older versions follow the
    /// desktop.
    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|theme| theme.key() == key)
            .unwrap_or_default()
    }

    /// Whether it is dark on a desktop that is (or not).
    pub const fn is_dark(self, desktop: bool) -> bool {
        match self {
            Self::Auto => desktop,
            Self::Light => false,
            Self::Dark => true,
        }
    }
}

/// Colors of everything drawn.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inks {
    /// The panel, top and bottom.
    pub panel: [Color; 2],
    /// Its edge, top and bottom.
    pub edge: [Color; 2],
    /// Main text.
    pub ink: Color,
    /// Secondary text.
    pub dim: Color,
    /// A module on the panel.
    pub card: Color,
    /// Quiet buttons.
    pub quiet: Color,
    /// The same under the pointer.
    pub quiet_hot: Color,
    /// Hollow of the segmented controls, and the plate of the commands.
    pub track: Color,
    /// The chosen segment.
    pub pill: Color,
    /// Text on it.
    pub pill_ink: Color,
    /// Lines between rows.
    pub hair: Color,
    /// The part of a slider still to fill, and a switch that is off.
    pub off: Color,
    /// A switch that is on, and what is right.
    pub good: Color,
    /// The main button.
    pub go: Color,
    /// Text on it.
    pub on_go: Color,
    /// A round button that is on, and the full part of a slider.
    pub lit: Color,
    /// Icon on it.
    pub on_lit: Color,
    /// Focus ring, steps and the frames SSW makes.
    pub blue: Color,
    /// Frames shown twice, and the dot of what needs a look.
    pub orange: Color,
    /// Text about something to look at.
    pub warn: Color,
    /// Something broken.
    pub bad: Color,
    /// Text on it.
    pub on_bad: Color,
    /// Under what floats.
    pub shadow: Color,
    /// Which picture of the headset: 0 = the one for a light panel, 1 = for a dark one.
    pub night: f32,
}

impl Inks {
    /// The look of a dark or a light panel.
    pub const fn of(dark: bool) -> Self {
        if dark {
            Self::dark()
        } else {
            Self::light()
        }
    }

    const fn dark() -> Self {
        Self {
            panel: [Color::hex(0x24272F), Color::hex(0x1A1C22)],
            edge: [
                Color::rgba(255, 255, 255, 60),
                Color::rgba(255, 255, 255, 22),
            ],
            ink: Color::hex(0xF5F5F7),
            dim: Color::hex(0xB4B5BE),
            card: Color::rgba(255, 255, 255, 18),
            quiet: Color::rgba(255, 255, 255, 31),
            quiet_hot: Color::rgba(255, 255, 255, 54),
            track: Color::rgba(0, 0, 0, 82),
            pill: Color::hex(0xF0F0F3),
            pill_ink: Color::hex(0x111318),
            hair: Color::rgba(255, 255, 255, 26),
            off: Color::rgba(255, 255, 255, 56),
            good: Color::hex(0x30D158),
            go: Color::hex(0x0B6FDB),
            on_go: Color::WHITE,
            lit: Color::hex(0xF5F5F7),
            on_lit: Color::hex(0x111318),
            blue: Color::hex(0x5AAEFF),
            orange: Color::hex(0xFF9F0A),
            warn: Color::hex(0xFFB340),
            bad: Color::hex(0xFF9F98),
            on_bad: Color::hex(0x1C0504),
            shadow: Color::rgba(0, 0, 0, 120),
            night: 1.0,
        }
    }

    const fn light() -> Self {
        Self {
            panel: [Color::hex(0xF4F5F8), Color::hex(0xECEEF2)],
            edge: [Color::rgba(255, 255, 255, 230), Color::rgba(24, 34, 60, 30)],
            ink: Color::hex(0x1D1D1F),
            dim: Color::hex(0x55565C),
            card: Color::WHITE,
            quiet: Color::rgba(20, 30, 60, 18),
            quiet_hot: Color::rgba(20, 30, 60, 32),
            track: Color::rgba(30, 40, 70, 23),
            pill: Color::WHITE,
            pill_ink: Color::hex(0x1D1D1F),
            hair: Color::rgba(20, 30, 60, 26),
            off: Color::rgba(30, 40, 70, 46),
            good: Color::hex(0x28B84C),
            go: Color::hex(0x0071E3),
            on_go: Color::WHITE,
            lit: Color::hex(0x0071E3),
            on_lit: Color::WHITE,
            blue: Color::hex(0x0068D1),
            orange: Color::hex(0xE07C00),
            warn: Color::hex(0x9A4D00),
            bad: Color::hex(0xC92A21),
            on_bad: Color::WHITE,
            shadow: Color::rgba(40, 56, 96, 74),
            night: 0.0,
        }
    }

    /// These colors on their way to `to`: `t` goes from 0 to 1.
    pub fn mix(&self, to: &Self, t: f32) -> Self {
        let m = |a, b| mix(a, b, t);
        let m2 = |a: [Color; 2], b: [Color; 2]| [m(a[0], b[0]), m(a[1], b[1])];
        Self {
            panel: m2(self.panel, to.panel),
            edge: m2(self.edge, to.edge),
            ink: m(self.ink, to.ink),
            dim: m(self.dim, to.dim),
            card: m(self.card, to.card),
            quiet: m(self.quiet, to.quiet),
            quiet_hot: m(self.quiet_hot, to.quiet_hot),
            track: m(self.track, to.track),
            pill: m(self.pill, to.pill),
            pill_ink: m(self.pill_ink, to.pill_ink),
            hair: m(self.hair, to.hair),
            off: m(self.off, to.off),
            good: m(self.good, to.good),
            go: m(self.go, to.go),
            on_go: m(self.on_go, to.on_go),
            lit: m(self.lit, to.lit),
            on_lit: m(self.on_lit, to.on_lit),
            blue: m(self.blue, to.blue),
            orange: m(self.orange, to.orange),
            warn: m(self.warn, to.warn),
            bad: m(self.bad, to.bad),
            on_bad: m(self.on_bad, to.on_bad),
            shadow: m(self.shadow, to.shadow),
            night: self.night + (to.night - self.night) * t,
        }
    }
}

/// A color between `a` and `b`.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    snail_ui::lerp_color(a, b, t.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn linear(channel: u8) -> f32 {
        let c = f32::from(channel) / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn contrast(a: Color, b: Color) -> f32 {
        let l = |c: Color| 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
        let (a, b) = (l(a), l(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    /// `top` as it looks over the opaque `under`.
    fn over(under: Color, top: Color) -> Color {
        let t = f32::from(top.a) / 255.0;
        let m = |a: u8, b: u8| (f32::from(a) + (f32::from(b) - f32::from(a)) * t).round() as u8;
        Color::rgb(m(under.r, top.r), m(under.g, top.g), m(under.b, top.b))
    }

    #[test]
    fn every_ink_reads_on_what_is_under_it_in_both_looks() {
        for dark in [false, true] {
            let i = Inks::of(dark);
            for panel in i.panel {
                assert_eq!(panel.a, 255, "the panel is solid");
                let card = over(panel, i.card);
                let mut pairs = vec![
                    ("quiet", i.ink, over(card, i.quiet_hot), 4.5),
                    ("bad on quiet", i.bad, over(card, i.quiet), 4.0),
                    ("segment", i.dim, over(card, i.track), 4.5),
                    ("command", i.ink, over(card, i.track), 7.0),
                    ("pill", i.pill_ink, i.pill, 7.0),
                    ("go", i.on_go, i.go, 4.5),
                    ("lit", i.on_lit, i.lit, 4.5),
                    ("on bad", i.on_bad, i.bad, 4.5),
                ];
                for under in [panel, card] {
                    pairs.extend([
                        ("ink", i.ink, under, 7.0),
                        ("dim", i.dim, under, 4.5),
                        ("blue", i.blue, under, 4.5),
                        ("warn", i.warn, under, 4.5),
                        ("bad", i.bad, under, 4.5),
                    ]);
                }
                for (name, front, back, least) in pairs {
                    let ratio = contrast(front, back);
                    assert!(ratio >= least, "dark {dark}, {name}: {ratio:.2}");
                }
            }
        }
    }

    #[test]
    fn a_blend_starts_and_ends_at_the_looks() {
        let (a, b) = (Inks::of(false), Inks::of(true));
        assert_eq!((a.mix(&b, 0.0), a.mix(&b, 1.0)), (a, b));
    }

    #[test]
    fn the_theme_follows_the_desktop_unless_told_otherwise() {
        assert!(Theme::Auto.is_dark(true) && !Theme::Auto.is_dark(false));
        assert!(Theme::Dark.is_dark(false) && !Theme::Light.is_dark(true));
        for theme in Theme::ALL {
            assert_eq!(Theme::from_key(theme.key()), theme);
        }
        assert_eq!(Theme::from_key("nacar"), Theme::Auto, "an older version's");
    }
}
