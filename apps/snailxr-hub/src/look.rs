//! The four looks as the window draws them: the liquid of the shader and the inks of the text.
//!
//! Body and rim of the liquid are the ones the headset uses (`snail_ui::Appearance::liquid`).
//! The room behind, the second liquid (SSW) and some inks are the window's own: a window has no
//! game behind it, and its smaller text needs more contrast.

use snail_ui::{Appearance, Color};

/// The four looks in the order of `Appearance::CLASSIC`.
pub const COUNT: usize = 4;

/// Colors of the widgets and the text, as written on screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Inks {
    /// Main text.
    pub ink: Color,
    /// Secondary text.
    pub dim: Color,
    /// A switch that is on.
    pub accent: Color,
    /// Focus ring and good marks.
    pub accent_ink: Color,
    /// Something to look at.
    pub warn: Color,
    /// Something broken.
    pub bad: Color,
    /// Text on `bad`.
    pub on_bad: Color,
    /// Body of the control liquid, light to dark.
    pub liquid: [Color; 3],
    /// Outline of the control liquid.
    pub liquid_rim: Color,
    /// Text on the control liquid.
    pub liquid_ink: Color,
    /// Nacre around it.
    pub rim: [Color; 3],
    /// The main button's liquid.
    pub go: [Color; 3],
    /// Text on it.
    pub go_ink: Color,
    /// Icons and numbers on the big drops.
    pub on_drop: Color,
    /// Numbers on the SSW drop.
    pub on_ssw: Color,
    /// Names under the drops, over the room.
    pub on_room: Color,
    /// The plate of the lens.
    pub plate: Color,
    /// Quiet buttons and hollows when they lie on the room itself, without a plate.
    pub water: Color,
    /// Shadow of things that float.
    pub shadow: Color,
    /// Strength of the highlights, `0..=1`.
    pub glare: f32,
}

/// What the shader mixes, in linear light. Every field is a number, so two looks can be blended.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matter {
    /// Body of the liquid, light to dark.
    pub body: [[f32; 3]; 3],
    /// Nacre.
    pub rim: [[f32; 3]; 3],
    /// The SSW liquid.
    pub ssw: [[f32; 3]; 3],
    /// The room, top to bottom.
    pub sky: [[f32; 3]; 3],
    /// Its lights.
    pub lit: [[f32; 3]; 3],
    /// The studio's main light.
    pub key: [f32; 3],
    /// Shell, clouds, bubbles, window light.
    pub room: [f32; 4],
    /// Iridescence, glass, glare, coat.
    pub coat: [f32; 4],
    /// Ambient light and exposure.
    pub light: [f32; 2],
    /// The lens plate, and how much it covers.
    pub plate: [f32; 4],
}

/// One look.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Look {
    /// Widgets and text.
    pub inks: Inks,
    /// The liquid.
    pub matter: Matter,
}

fn linear(channel: u8) -> f32 {
    let c = f32::from(channel) / 255.0;
    if c <= 0.04045 {
        c / 12.92
    } else {
        ((c + 0.055) / 1.055).powf(2.4)
    }
}

fn lin(hex: u32) -> [f32; 3] {
    let c = Color::hex(hex);
    [linear(c.r), linear(c.g), linear(c.b)]
}

fn lin3(colors: [u32; 3]) -> [[f32; 3]; 3] {
    colors.map(lin)
}

fn hex3(colors: [u32; 3]) -> [Color; 3] {
    colors.map(Color::hex)
}

impl Look {
    /// The look of `appearance`.
    pub fn of(appearance: Appearance) -> Self {
        match appearance {
            Appearance::Nacar => Self::nacar(),
            Appearance::FrutigerAereo => Self::frutiger(),
            Appearance::CreamBubbles => Self::cream(),
            Appearance::PinkBubblegum => Self::pink(),
            // Colors of the headset's menu only: the window does not offer them.
            Appearance::Rocio | Appearance::Azul | Appearance::Rojo | Appearance::Plata => {
                Self::nacar()
            }
        }
    }

    /// Pure Apple visionOS dark spatial glass look for the PC desktop window.
    pub fn vision() -> Self {
        Self {
            inks: Inks {
                ink: Color::hex(0xF5F5F7),
                dim: Color::hex(0xA6AEBC),
                accent: Color::hex(0x30D158),
                accent_ink: Color::hex(0x30D158),
                warn: Color::hex(0xFF9F0A),
                bad: Color::hex(0xFF5A52),
                on_bad: Color::hex(0x180505),
                liquid: hex3([0xF5F6F8, 0xEFF1F5, 0xE7EAEF]),
                liquid_rim: Color::rgba(255, 255, 255, 200),
                liquid_ink: Color::hex(0x111318),
                rim: hex3([0xFFFFFF, 0xC2CCE0, 0x8C96AA]),
                go: hex3([0x1485FF, 0x006CE0, 0x0058BD]),
                go_ink: Color::WHITE,
                on_drop: Color::hex(0xF5F5F7),
                on_ssw: Color::hex(0x30D158),
                on_room: Color::hex(0xF5F5F7),
                plate: Color::hex(0x161920),
                water: Color::rgba(255, 255, 255, 18),
                shadow: Color::rgba(0, 0, 0, 130),
                glare: 0.22,
            },
            matter: Matter {
                body: lin3([0xF5F6F8, 0xEFF1F5, 0xE7EAEF]),
                rim: lin3([0xFFFFFF, 0xC2CCE0, 0x8C96AA]),
                ssw: lin3([0x30D158, 0x28B84C, 0x1E8F3B]),
                sky: lin3([0x06080C, 0x0A0D13, 0x0E121B]),
                lit: lin3([0x141A24, 0x10151F, 0x0C1018]),
                key: lin(0xDDE6F5),
                room: [0.0, 0.0, 0.0, 0.0],
                coat: [0.0, 0.0, 0.22, 0.90],
                light: [0.25, 1.0],
                plate: plate(0x161920, 0.88),
            },
        }
    }

    fn nacar() -> Self {
        Self {
            inks: Inks {
                ink: Color::hex(0xEEF1F5),
                dim: Color::hex(0xAAB4C3),
                accent: Color::hex(0x4FC3A1),
                accent_ink: Color::hex(0x63D6B4),
                warn: Color::hex(0xF5C04F),
                bad: Color::hex(0xF58A8A),
                on_bad: Color::hex(0x2B0808),
                liquid: hex3([0x2E5260, 0x2A3060, 0x50304C]),
                liquid_rim: Color::hex(0x7FCFC0),
                liquid_ink: Color::hex(0xEEF1F5),
                rim: hex3([0x9EE7D8, 0xB9B4FF, 0xFFC9E3]),
                go: hex3([0x9EE7D8, 0xC3BEFF, 0xFFC9E3]),
                go_ink: Color::hex(0x10161D),
                on_drop: Color::WHITE,
                on_ssw: Color::hex(0x06261D),
                on_room: Color::hex(0xEEF1F5),
                plate: Color::hex(0x12151B),
                water: Color::rgba(238, 241, 245, 26),
                shadow: Color::rgba(0, 0, 0, 158),
                glare: 0.30,
            },
            matter: Matter {
                body: lin3([0x2A4A57, 0x252A52, 0x4A2A44]),
                rim: lin3([0x9EE7D8, 0xB9B4FF, 0xFFC9E3]),
                ssw: lin3([0xC9FFEF, 0x58D6B2, 0x1B7F69]),
                sky: lin3([0x0B0E13, 0x12161C, 0x06070A]),
                lit: lin3([0x1C5A58, 0x23314A, 0x4A2638]),
                key: lin(0xEAF4FF),
                room: [1.0, 0.0, 0.0, 0.0],
                coat: [0.95, 0.10, 0.62, 0.80],
                light: [0.50, 1.12],
                plate: plate(0x12151B, 0.92),
            },
        }
    }

    fn frutiger() -> Self {
        Self {
            inks: Inks {
                ink: Color::hex(0x072740),
                dim: Color::hex(0x0A2F4C),
                accent: Color::hex(0x1B7A14),
                accent_ink: Color::hex(0x176B11),
                warn: Color::hex(0x8A4F00),
                bad: Color::hex(0xA51D1D),
                on_bad: Color::WHITE,
                liquid: hex3([0xD4F3FF, 0xA6DEF7, 0x6BC0EA]),
                liquid_rim: Color::hex(0x2F8FC8),
                liquid_ink: Color::hex(0x0B2F4A),
                rim: hex3([0xFFFFFF, 0xCFF6FF, 0xA6EC8E]),
                go: hex3([0xDDF9C4, 0x93DE62, 0x54B93C]),
                go_ink: Color::hex(0x0C3A06),
                on_drop: Color::hex(0x052A46),
                on_ssw: Color::hex(0x123B06),
                on_room: Color::hex(0x072740),
                plate: Color::hex(0xF3FBFF),
                water: Color::rgba(255, 255, 255, 140),
                shadow: Color::rgba(11, 47, 74, 87),
                glare: 0.95,
            },
            matter: Matter {
                body: lin3([0xB8ECFF, 0x4CC0F0, 0x1C86C8]),
                rim: lin3([0xFFFFFF, 0xCFF6FF, 0xA6EC8E]),
                ssw: lin3([0xF0FFD8, 0x9BE36B, 0x3F9E2A]),
                sky: lin3([0x3A9FEA, 0x86D2FA, 0xE2F7FF]),
                lit: lin3([0xFFFFFF, 0xBDF2A2, 0xFFFFFF]),
                key: lin(0xFFFFFF),
                room: [0.0, 1.0, 0.35, 0.0],
                coat: [0.22, 0.80, 1.0, 0.9],
                light: [0.60, 1.04],
                plate: plate(0xF3FBFF, 0.95),
            },
        }
    }

    fn cream() -> Self {
        Self {
            inks: Inks {
                ink: Color::hex(0x3B2619),
                dim: Color::hex(0x674B38),
                accent: Color::hex(0x96561B),
                accent_ink: Color::hex(0x854B16),
                warn: Color::hex(0x8C4B06),
                bad: Color::hex(0xAE2F2F),
                on_bad: Color::WHITE,
                liquid: hex3([0xFFF9F0, 0xF2DEC4, 0xE3C29E]),
                liquid_rim: Color::hex(0x9C6E42),
                liquid_ink: Color::hex(0x3B2619),
                rim: hex3([0xC9B6FF, 0xA8E6E0, 0xFFC8A8]),
                go: hex3([0xEFE7FF, 0xC9B4FF, 0xAE96EE]),
                go_ink: Color::hex(0x2C1B5C),
                on_drop: Color::hex(0x3B2619),
                on_ssw: Color::hex(0x2C1B5C),
                on_room: Color::hex(0x3B2619),
                plate: Color::hex(0xFFFAF3),
                water: Color::rgba(120, 78, 40, 28),
                shadow: Color::rgba(74, 44, 20, 71),
                glare: 0.95,
            },
            matter: Matter {
                body: lin3([0xFFFFFF, 0xF7EBDA, 0xE3C39C]),
                rim: lin3([0xC9B6FF, 0xA8E6E0, 0xFFC8A8]),
                ssw: lin3([0xF3ECFF, 0xC9B4FF, 0x8E76D6]),
                sky: lin3([0xEBD3B4, 0xF8EAD7, 0xFFF8EE]),
                lit: lin3([0xFFFFFF, 0xFFE3CB, 0xE9DBFF]),
                key: lin(0xFFF6E8),
                room: [0.0, 0.0, 1.0, 1.0],
                coat: [0.85, 0.06, 0.8, 0.95],
                light: [0.34, 1.02],
                plate: plate(0xFFFAF3, 0.95),
            },
        }
    }

    fn pink() -> Self {
        Self {
            inks: Inks {
                ink: Color::hex(0x450C32),
                dim: Color::hex(0x6E2553),
                accent: Color::hex(0xB81866),
                accent_ink: Color::hex(0xA6135B),
                warn: Color::hex(0x8F4705),
                bad: Color::hex(0xAD1B44),
                on_bad: Color::WHITE,
                liquid: hex3([0xFFE6F1, 0xFFBCDA, 0xFF8CBF]),
                liquid_rim: Color::hex(0xC4337A),
                liquid_ink: Color::hex(0x450C32),
                rim: hex3([0xFFFFFF, 0xB98CFF, 0xFFE3F1]),
                go: hex3([0xE55A9C, 0xC41F6B, 0xA6135B]),
                go_ink: Color::WHITE,
                on_drop: Color::hex(0x450C32),
                on_ssw: Color::hex(0x04382B),
                on_room: Color::hex(0x450C32),
                plate: Color::hex(0xFFF3F8),
                water: Color::rgba(255, 255, 255, 128),
                shadow: Color::rgba(96, 12, 60, 77),
                glare: 0.95,
            },
            matter: Matter {
                body: lin3([0xFFC1DE, 0xFF6FAE, 0xD82474]),
                rim: lin3([0xFFFFFF, 0xB98CFF, 0xFFE3F1]),
                ssw: lin3([0xDCFFF6, 0x5FE3C2, 0x1A9C80]),
                sky: lin3([0xFF8CC3, 0xFFC0DD, 0xFFE6F2]),
                lit: lin3([0xFFFFFF, 0xC9A0FF, 0xFFD0E6]),
                key: lin(0xFFFFFF),
                room: [0.0, 0.0, 0.6, 0.35],
                coat: [0.26, 0.06, 1.0, 0.95],
                light: [0.45, 1.04],
                plate: plate(0xFFF3F8, 0.95),
            },
        }
    }

    /// Icons on the navigation drops: these looks have dark enough drops for white.
    pub fn on_nav(&self) -> Color {
        if self.matter.room[0] > 0.5 || self.matter.coat[2] >= 1.0 {
            Color::WHITE
        } else {
            self.inks.on_drop
        }
    }
}

impl Inks {
    /// For text on the room itself: the colors that mean something, nearer to the main ink.
    pub fn over_water(self) -> Self {
        Self {
            accent_ink: mix(self.accent_ink, self.ink, 0.45),
            warn: mix(self.warn, self.ink, 0.30),
            bad: mix(self.bad, self.ink, 0.15),
            ..self
        }
    }

    /// These colors on their way to `to`: `t` goes from 0 to 1.
    pub fn mix(&self, to: &Self, t: f32) -> Self {
        let m = |a, b| mix(a, b, t);
        let m3 = |a: [Color; 3], b: [Color; 3]| std::array::from_fn(|i| mix(a[i], b[i], t));
        Self {
            ink: m(self.ink, to.ink),
            dim: m(self.dim, to.dim),
            accent: m(self.accent, to.accent),
            accent_ink: m(self.accent_ink, to.accent_ink),
            warn: m(self.warn, to.warn),
            bad: m(self.bad, to.bad),
            on_bad: m(self.on_bad, to.on_bad),
            liquid: m3(self.liquid, to.liquid),
            liquid_rim: m(self.liquid_rim, to.liquid_rim),
            liquid_ink: m(self.liquid_ink, to.liquid_ink),
            rim: m3(self.rim, to.rim),
            go: m3(self.go, to.go),
            go_ink: m(self.go_ink, to.go_ink),
            on_drop: m(self.on_drop, to.on_drop),
            on_ssw: m(self.on_ssw, to.on_ssw),
            on_room: m(self.on_room, to.on_room),
            plate: m(self.plate, to.plate),
            water: m(self.water, to.water),
            shadow: m(self.shadow, to.shadow),
            glare: self.glare + (to.glare - self.glare) * t,
        }
    }
}

fn plate(hex: u32, cover: f32) -> [f32; 4] {
    let [r, g, b] = lin(hex);
    [r, g, b, cover]
}

impl Matter {
    /// This look on its way to `to`: `t` goes from 0 to 1.
    pub fn mix(&self, to: &Self, t: f32) -> Self {
        fn m<const N: usize>(a: [f32; N], b: [f32; N], t: f32) -> [f32; N] {
            std::array::from_fn(|i| a[i] + (b[i] - a[i]) * t)
        }
        let m3 = |a: [[f32; 3]; 3], b: [[f32; 3]; 3]| std::array::from_fn(|i| m(a[i], b[i], t));
        Self {
            body: m3(self.body, to.body),
            rim: m3(self.rim, to.rim),
            ssw: m3(self.ssw, to.ssw),
            sky: m3(self.sky, to.sky),
            lit: m3(self.lit, to.lit),
            key: m(self.key, to.key, t),
            room: m(self.room, to.room, t),
            coat: m(self.coat, to.coat, t),
            light: m(self.light, to.light, t),
            plate: m(self.plate, to.plate, t),
        }
    }
}

/// A color of the liquid as it is written on screen.
pub fn srgb(c: [f32; 3]) -> Color {
    let [r, g, b] = c.map(|v| {
        let v = v.clamp(0.0, 1.0);
        let v = if v <= 0.003_130_8 {
            v * 12.92
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (v * 255.0 + 0.5) as u8
    });
    Color::rgb(r, g, b)
}

/// A color between `a` and `b`.
pub fn mix(a: Color, b: Color, t: f32) -> Color {
    snail_ui::lerp_color(a, b, t.clamp(0.0, 1.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn contrast(a: Color, b: Color) -> f32 {
        let l = |c: Color| 0.2126 * linear(c.r) + 0.7152 * linear(c.g) + 0.0722 * linear(c.b);
        let (a, b) = (l(a), l(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_ink_reads_on_what_is_under_it() {
        let mut looks: Vec<(String, Inks)> = Appearance::CLASSIC
            .into_iter()
            .map(|a| (format!("{a:?}"), Look::of(a).inks))
            .collect();
        looks.push(("Vision".to_owned(), Look::vision().inks));
        for (tag, inks) in looks {
            let Inks {
                ink,
                dim,
                warn,
                bad,
                on_bad,
                accent_ink,
                liquid,
                liquid_ink,
                go,
                go_ink,
                plate,
                ..
            } = inks;
            let mut pairs = vec![
                ("ink", ink, plate, 7.0),
                ("dim", dim, plate, 4.5),
                ("warn", warn, plate, 4.5),
                ("bad", bad, plate, 4.5),
                ("accent", accent_ink, plate, 4.5),
                ("on bad", on_bad, bad, 4.5),
                // Where the label sits; the light end of the pink button carries no text.
                ("go", go_ink, go[1], 4.5),
            ];
            for stop in liquid {
                pairs.push(("liquid", liquid_ink, stop, 4.5));
            }
            for (name, front, back, least) in pairs {
                let ratio = contrast(front, back);
                assert!(ratio >= least, "{tag} {name}: {ratio:.2}");
            }
        }
    }

    #[test]
    fn every_ink_reads_over_the_room_too() {
        // Perla & Vision: the darkest and the lightest the room gets behind a text.
        let mut checks: Vec<(String, Look)> = Appearance::CLASSIC
            .into_iter()
            .map(|a| (format!("{a:?}"), Look::of(a)))
            .collect();
        checks.push(("Vision".to_owned(), Look::vision()));
        for (tag, Look { inks, matter }) in checks {
            let inks = inks.over_water();
            for sky in matter.sky.map(srgb) {
                for (name, ink, least) in [
                    ("ink", inks.ink, 4.5),
                    ("dim", inks.dim, 4.5),
                    ("accent", inks.accent_ink, 3.0),
                    ("warn", inks.warn, 3.0),
                ] {
                    let ratio = contrast(ink, sky);
                    assert!(ratio >= least, "{tag} {name}: {ratio:.2}");
                }
            }
        }
    }

    #[test]
    fn a_blend_starts_and_ends_at_the_looks() {
        let a = Look::of(Appearance::Nacar).matter;
        let b = Look::of(Appearance::PinkBubblegum).matter;
        assert_eq!(a.mix(&b, 0.0), a);
        let end = a.mix(&b, 1.0);
        assert!((end.body[1][0] - b.body[1][0]).abs() < 1e-6);
        assert!((end.light[1] - b.light[1]).abs() < 1e-6);
        let (a, b) = (
            Look::of(Appearance::Nacar).inks,
            Look::of(Appearance::CreamBubbles).inks,
        );
        assert_eq!((a.mix(&b, 0.0), a.mix(&b, 1.0)), (a, b));
    }
}
