//! Appearances of the «Rocío» menu (plan `BUBBLE_MENU_ROCIO_PLAN.md`, §4):
//! widget colors ([`Theme`]), liquid shading ([`LiquidStyle`]) and the
//! colors drawn on top of the liquid, and the font category.

use crate::canvas::goo::LiquidStyle;
use crate::color::Color;
use crate::fonts::FontCategory;
use crate::geom::Point;
use crate::paint::lerp_color;
use crate::skin::Skin;
use crate::theme::Theme;

/// A user-selectable look. A local Quest setting (`appearance=<key>`); it
/// never travels to the PC.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum Appearance {
    /// Iridescent night nacre with a mint accent. The default; its widget
    /// theme is exactly [`Theme::default`].
    #[default]
    Nacar,
    /// Glossy aqua glass, sky and grass.
    FrutigerAereo,
    /// Milk cream with soap-bubble rims.
    CreamBubbles,
    /// Candy pink with a deep berry-pink accent.
    PinkBubblegum,
    /// Night garden: moss strokes and lime liquid («Arpa» menu).
    Rocio,
    /// Deep to clear blue («Arpa» menu).
    Azul,
    /// Garnet to ember («Arpa» menu).
    Rojo,
    /// Graphite and silver («Arpa» menu).
    Plata,
}

impl Appearance {
    pub const ALL: [Self; 8] = [
        Self::Nacar,
        Self::FrutigerAereo,
        Self::CreamBubbles,
        Self::PinkBubblegum,
        Self::Rocio,
        Self::Azul,
        Self::Rojo,
        Self::Plata,
    ];

    /// The choices of the «Rocío» menu: the first ones of [`Self::ALL`], so
    /// an index into one is an index into the other.
    pub const CLASSIC: [Self; 4] = [
        Self::Nacar,
        Self::FrutigerAereo,
        Self::CreamBubbles,
        Self::PinkBubblegum,
    ];

    /// The choices of the «Arpa» menu, in the order its picker and the left
    /// stick's click go through them.
    pub const ARPA: [Self; 5] = [
        Self::Nacar,
        Self::Rocio,
        Self::Azul,
        Self::Rojo,
        Self::Plata,
    ];

    /// This appearance in the «Arpa» menu, which has no light ones: the
    /// closest of [`Self::ARPA`].
    pub const fn in_arpa(self) -> Self {
        match self {
            Self::FrutigerAereo => Self::Azul,
            Self::CreamBubbles => Self::Plata,
            Self::PinkBubblegum => Self::Rojo,
            other => other,
        }
    }

    /// The next choice of [`Self::ARPA`], going around.
    pub fn next_in_arpa(self) -> Self {
        let current = self.in_arpa();
        let at = Self::ARPA
            .into_iter()
            .position(|other| other == current)
            .unwrap_or(0);
        Self::ARPA[(at + 1) % Self::ARPA.len()]
    }

    /// Strokes, liquid and ink of the «Arpa» menu.
    pub fn skin(self) -> Skin {
        Skin::of(self.in_arpa())
    }

    /// Stable key for the settings file.
    pub const fn key(self) -> &'static str {
        match self {
            Self::Nacar => "nacar",
            Self::FrutigerAereo => "frutiger_aereo",
            Self::CreamBubbles => "cream_bubbles",
            Self::PinkBubblegum => "pink_bubblegum",
            Self::Rocio => "rocio",
            Self::Azul => "azul",
            Self::Rojo => "rojo",
            Self::Plata => "plata",
        }
    }

    /// Parses [`Self::key`]; unknown values give `None` so the caller can
    /// keep the default.
    pub fn from_key(key: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|a| a.key() == key.trim())
    }

    /// Display name in the «Rocío» menu. These are proper names, the same in
    /// every language. The «Arpa» menu translates its colors.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Nacar => "Nácar",
            Self::FrutigerAereo => "Frutiger aéreo",
            Self::CreamBubbles => "Cream & bubbles",
            Self::PinkBubblegum => "Pink bubblegum",
            Self::Rocio => "Rocío",
            Self::Azul => "Azul",
            Self::Rojo => "Rojo",
            Self::Plata => "Plata",
        }
    }

    /// Fonts: display family for titles, text family for the rest.
    pub const fn font_category(self) -> FontCategory {
        match self {
            Self::Nacar => FontCategory::GeometricTech,
            Self::FrutigerAereo => FontCategory::BrightHumanist,
            Self::CreamBubbles => FontCategory::SoftRounded,
            Self::PinkBubblegum => FontCategory::Bubblegum,
            Self::Rocio | Self::Azul | Self::Rojo | Self::Plata => FontCategory::Console,
        }
    }

    /// Light appearances put dark text on light surfaces.
    pub const fn is_light(self) -> bool {
        matches!(
            self,
            Self::FrutigerAereo | Self::CreamBubbles | Self::PinkBubblegum
        )
    }

    /// Widget colors for the lens screens.
    pub fn theme(self) -> Theme {
        let base = Theme::default();
        match self {
            Self::Nacar => base,
            Self::FrutigerAereo => Theme {
                background: Color::hex(0xEAF8FF).with_alpha(235),
                surface: Color::hex(0xDFF1FC),
                surface_hover: Color::hex(0xC6E6F8),
                surface_active: Color::hex(0xB2DCF4),
                border: Color::hex(0x8AC4E0),
                accent: Color::hex(0x1B7A14),
                accent_hover: Color::hex(0x23911B),
                on_accent: Color::WHITE,
                accent_ink: Color::hex(0x176B11),
                liquid: [
                    Color::hex(0xD4F3FF),
                    Color::hex(0xA6DEF7),
                    Color::hex(0x78C6EC),
                ],
                liquid_rim: Color::hex(0x2F8FC8),
                liquid_ink: Color::hex(0x0B2F4A),
                text: Color::hex(0x0B2F4A),
                icon_on_lens: Color::hex(0x0B2F4A),
                text_dim: Color::hex(0x285775),
                warning: Color::hex(0x945604),
                danger: Color::hex(0xB32424),
                on_danger: Color::WHITE,
                ..base
            },
            Self::CreamBubbles => Theme {
                background: Color::hex(0xFFF9F1).with_alpha(235),
                surface: Color::hex(0xF2E5D3),
                surface_hover: Color::hex(0xE8D5BD),
                surface_active: Color::hex(0xDFC6A8),
                border: Color::hex(0xCFAF8C),
                accent: Color::hex(0x96561B),
                accent_hover: Color::hex(0xAB6624),
                on_accent: Color::WHITE,
                accent_ink: Color::hex(0x854B16),
                liquid: [
                    Color::hex(0xFFF4E6),
                    Color::hex(0xF2DEC4),
                    Color::hex(0xE3C29E),
                ],
                liquid_rim: Color::hex(0x9C6E42),
                liquid_ink: Color::hex(0x3B2619),
                text: Color::hex(0x3B2619),
                icon_on_lens: Color::hex(0x3B2619),
                text_dim: Color::hex(0x674B38),
                warning: Color::hex(0x8C4B06),
                danger: Color::hex(0xAE2F2F),
                on_danger: Color::WHITE,
                ..base
            },
            Self::PinkBubblegum => Theme {
                background: Color::hex(0xFFF0F7).with_alpha(235),
                surface: Color::hex(0xFCE0EE),
                surface_hover: Color::hex(0xF5C6DD),
                surface_active: Color::hex(0xEBB0CD),
                border: Color::hex(0xE894BD),
                accent: Color::hex(0xB81866),
                accent_hover: Color::hex(0xCF2276),
                on_accent: Color::WHITE,
                accent_ink: Color::hex(0xA6135B),
                liquid: [
                    Color::hex(0xFFDDEC),
                    Color::hex(0xFFBCDA),
                    Color::hex(0xFF97C5),
                ],
                liquid_rim: Color::hex(0xC4337A),
                liquid_ink: Color::hex(0x450C32),
                text: Color::hex(0x450C32),
                icon_on_lens: Color::hex(0x450C32),
                text_dim: Color::hex(0x732B59),
                warning: Color::hex(0x8F4705),
                danger: Color::hex(0xAD1B44),
                on_danger: Color::WHITE,
                ..base
            },
            Self::Rocio | Self::Azul | Self::Rojo | Self::Plata => {
                skin_theme(Skin::of(self), self == Self::Rojo, base)
            }
        }
    }

    /// Liquid shading of drops, neck and lens.
    pub fn liquid(self) -> LiquidStyle {
        let light = Point::new(-0.55, -0.85);
        match self {
            Self::Nacar => LiquidStyle {
                body: [
                    Color::hex(0x2A4A57).with_alpha(235),
                    Color::hex(0x252A52).with_alpha(235),
                    Color::hex(0x4A2A44).with_alpha(235),
                ],
                core_opacity: 0.82,
                rim: [
                    Color::hex(0x9EE7D8),
                    Color::hex(0xB9B4FF),
                    Color::hex(0xFFC9E3),
                ],
                rim_width: 7.0,
                rim_strength: 0.78,
                glare: Color::WHITE,
                glare_strength: 0.55,
                light,
            },
            Self::FrutigerAereo => LiquidStyle {
                body: [
                    Color::hex(0xB8ECFF).with_alpha(235),
                    Color::hex(0x4CC0F0).with_alpha(235),
                    Color::hex(0x1C86C8).with_alpha(240),
                ],
                core_opacity: 0.86,
                rim: [
                    Color::hex(0xFFFFFF),
                    Color::hex(0xCFF6FF),
                    Color::hex(0xA6EC8E),
                ],
                rim_width: 6.0,
                rim_strength: 0.7,
                glare: Color::WHITE,
                glare_strength: 0.9,
                light,
            },
            Self::CreamBubbles => LiquidStyle {
                body: [
                    Color::hex(0xFFFFFF).with_alpha(240),
                    Color::hex(0xF7EBDA).with_alpha(240),
                    Color::hex(0xEBD3B8).with_alpha(245),
                ],
                core_opacity: 0.94,
                rim: [
                    Color::hex(0xC9B6FF),
                    Color::hex(0xA8E6E0),
                    Color::hex(0xFFC8A8),
                ],
                rim_width: 8.0,
                rim_strength: 0.85,
                glare: Color::WHITE,
                glare_strength: 0.7,
                light,
            },
            Self::PinkBubblegum => LiquidStyle {
                body: [
                    Color::hex(0xFFC1DE).with_alpha(240),
                    Color::hex(0xFF6FAE).with_alpha(240),
                    Color::hex(0xE0307F).with_alpha(245),
                ],
                core_opacity: 0.9,
                rim: [
                    Color::hex(0xFFFFFF),
                    Color::hex(0xB98CFF),
                    Color::hex(0xFFE3F1),
                ],
                rim_width: 7.0,
                rim_strength: 0.75,
                glare: Color::WHITE,
                glare_strength: 0.85,
                light,
            },
            Self::Rocio | Self::Azul | Self::Rojo | Self::Plata => {
                let skin = Skin::of(self);
                LiquidStyle {
                    body: [
                        lerp_color(skin.mid, skin.wave, 0.35).with_alpha(235),
                        skin.mid.with_alpha(235),
                        lerp_color(skin.deep, skin.mid, 0.45).with_alpha(238),
                    ],
                    core_opacity: 0.84,
                    rim: [skin.liquid, skin.edge, skin.wave],
                    rim_width: 7.0,
                    rim_strength: 0.74,
                    glare: Color::WHITE,
                    glare_strength: 0.6,
                    light,
                }
            }
        }
    }

    /// Icons and labels drawn on top of the drops.
    pub fn on_liquid(self) -> Color {
        match self {
            Self::Nacar => Color::hex(0xE8EDF5),
            Self::FrutigerAereo | Self::PinkBubblegum => Color::WHITE,
            Self::CreamBubbles => Color::hex(0x4A3426),
            Self::Rocio | Self::Azul | Self::Rojo | Self::Plata => Skin::of(self).ink,
        }
    }

    /// High-contrast icon ink on light/dark lens plates and control pools.
    pub fn icon_on_lens(self) -> Color {
        self.theme().icon_on_lens
    }

    /// Plate under the lens screen, so its text reads over any game. Light
    /// appearances use a light plate at 92 % opacity (§4 of the plan).
    pub fn lens_plate(self) -> Color {
        match self {
            Self::Nacar => Color::hex(0x12151B).with_alpha(225),
            Self::FrutigerAereo => Color::hex(0xF3FBFF).with_alpha(235),
            Self::CreamBubbles => Color::hex(0xFFFAF3).with_alpha(235),
            Self::PinkBubblegum => Color::hex(0xFFF3F8).with_alpha(235),
            Self::Rocio | Self::Azul | Self::Rojo | Self::Plata => {
                Skin::of(self).deep.with_alpha(228)
            }
        }
    }
}

/// Widget colors of a dark appearance from its strokes: surfaces are the
/// deep color with a little of the stroke, and the accent is the liquid.
fn skin_theme(skin: Skin, red: bool, base: Theme) -> Theme {
    let surface = |amount| lerp_color(skin.deep, skin.mid, amount);
    Theme {
        background: skin.deep.with_alpha(242),
        surface: surface(0.34),
        surface_hover: surface(0.52),
        surface_active: surface(0.72),
        border: lerp_color(skin.mid, skin.wave, 0.35),
        accent: skin.liquid,
        accent_hover: lerp_color(skin.liquid, Color::WHITE, 0.45),
        on_accent: skin.ink_dark,
        accent_ink: skin.liquid,
        liquid: [surface(0.95), surface(0.8), surface(0.62)],
        liquid_rim: skin.edge,
        liquid_ink: skin.ink,
        text: skin.ink,
        icon_on_lens: skin.ink,
        text_dim: lerp_color(skin.ink, skin.wave, 0.3),
        warning: if red { Color::hex(0xFFD36B) } else { skin.warn },
        // On garnet a red would vanish: danger is a pale rose there.
        danger: Color::hex(if red { 0xFFC2C8 } else { 0xFF9D94 }),
        on_danger: Color::hex(0x2A0508),
        ..base
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WCAG relative luminance contrast of two opaque colors.
    fn contrast(a: Color, b: Color) -> f32 {
        fn channel(value: u8) -> f32 {
            let c = f32::from(value) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        let luminance =
            |c: Color| 0.2126 * channel(c.r) + 0.7152 * channel(c.g) + 0.0722 * channel(c.b);
        let (la, lb) = (luminance(a), luminance(b));
        (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
    }

    #[test]
    fn keys_round_trip_and_default_is_nacar() {
        for appearance in Appearance::ALL {
            assert_eq!(Appearance::from_key(appearance.key()), Some(appearance));
        }
        assert_eq!(
            Appearance::from_key(" cream_bubbles\n"),
            Some(Appearance::CreamBubbles)
        );
        assert_eq!(Appearance::from_key("neon"), None);
        assert_eq!(Appearance::default(), Appearance::Nacar);
        assert_eq!(Appearance::Nacar.theme(), Theme::default());
    }

    #[test]
    fn arpa_goes_around_its_five_choices_from_any_saved_one() {
        assert_eq!(Appearance::ALL[..4], Appearance::CLASSIC);
        let mut seen = vec![Appearance::default()];
        for _ in 1..Appearance::ARPA.len() {
            seen.push(seen[seen.len() - 1].next_in_arpa());
        }
        assert_eq!(seen, Appearance::ARPA);
        assert_eq!(Appearance::Plata.next_in_arpa(), Appearance::Nacar);
        for appearance in Appearance::ALL {
            let shown = appearance.in_arpa();
            assert!(Appearance::ARPA.contains(&shown) && !shown.is_light());
            assert_eq!(appearance.skin(), shown.skin());
        }
        assert_eq!(Appearance::FrutigerAereo.next_in_arpa(), Appearance::Rojo);
    }

    #[test]
    fn text_is_readable_on_every_surface() {
        for appearance in Appearance::ALL {
            let theme = appearance.theme();
            let plate = appearance.lens_plate().with_alpha(255);
            for (name, fg, bg, minimum) in [
                ("text/plate", theme.text, plate, 7.0),
                ("text/surface", theme.text, theme.surface, 4.5),
                ("text/active", theme.text, theme.surface_active, 4.5),
                ("icon_on_lens/plate", theme.icon_on_lens, plate, 7.0),
                (
                    "icon_on_lens/surface",
                    theme.icon_on_lens,
                    theme.surface,
                    4.5,
                ),
                (
                    "icon_on_lens/surface_hover",
                    theme.icon_on_lens,
                    theme.surface_hover,
                    4.5,
                ),
                ("dim/plate", theme.text_dim, plate, 4.5),
                ("on_accent/accent", theme.on_accent, theme.accent, 4.5),
                ("on_danger/danger", theme.on_danger, theme.danger, 4.5),
                ("warning/surface", theme.warning, theme.surface, 4.5),
                ("danger/surface", theme.danger, theme.surface, 4.5),
                // The lens screen paints `background` as its plate (HUD-2).
                (
                    "dim/background",
                    theme.text_dim,
                    theme.background.with_alpha(255),
                    4.5,
                ),
                ("accent_ink/plate", theme.accent_ink, plate, 4.5),
                (
                    "accent_ink/background",
                    theme.accent_ink,
                    theme.background.with_alpha(255),
                    4.5,
                ),
                ("accent_ink/surface", theme.accent_ink, theme.surface, 4.5),
                ("liquid_ink/liquid0", theme.liquid_ink, theme.liquid[0], 4.5),
                ("liquid_ink/liquid1", theme.liquid_ink, theme.liquid[1], 4.5),
                ("liquid_ink/liquid2", theme.liquid_ink, theme.liquid[2], 4.5),
                (
                    "rim/background",
                    theme.liquid_rim,
                    theme.background.with_alpha(255),
                    3.0,
                ),
                ("rim/plate", theme.liquid_rim, plate, 3.0),
            ] {
                let ratio = contrast(fg, bg);
                assert!(
                    ratio >= minimum,
                    "{} {name}: contrast {ratio:.2} < {minimum}",
                    appearance.key()
                );
            }
        }
        let pink = Appearance::PinkBubblegum.theme();
        assert!(
            pink.accent.r > pink.accent.g.saturating_mul(2),
            "PinkBubblegum accent should be deep pink, not green: {:?}",
            pink.accent
        );
        assert!(
            pink.accent_ink.r > pink.accent_ink.g.saturating_mul(2),
            "PinkBubblegum accent_ink should be deep pink, not green: {:?}",
            pink.accent_ink
        );
    }
}
