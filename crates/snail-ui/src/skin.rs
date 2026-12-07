//! Colors of the «Arpa» menu (plan `ARPA_MENU_PLAN.md`, §3.2): the paint of
//! the strokes, the liquid of what is chosen and the ink of the text.

use crate::appearance::Appearance;
use crate::color::Color;

/// Colors of one look of the «Arpa» menu.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Skin {
    /// Night behind the text.
    pub deep: Color,
    /// Body of the paint.
    pub mid: Color,
    /// The strokes.
    pub wave: Color,
    /// Light on the edge of a stroke and on the threads.
    pub edge: Color,
    /// Liquid of what is chosen, filled or on.
    pub liquid: Color,
    /// Text over the paint.
    pub ink: Color,
    /// Text over the liquid.
    pub ink_dark: Color,
    /// A figure or a state that needs attention.
    pub warn: Color,
    /// Iridescence of the glass.
    pub rim: [Color; 3],
    /// The paint is iridescent too.
    pub nacre: bool,
}

impl Skin {
    /// The skin of one of [`Appearance::ARPA`]; the light appearances have
    /// none of their own ([`Appearance::skin`] picks the closest).
    pub(crate) fn of(appearance: Appearance) -> Self {
        let skin = |colors: [u32; 8], nacre| {
            let [deep, mid, wave, edge, liquid, ink, ink_dark, warn] = colors.map(Color::hex);
            Self {
                deep,
                mid,
                wave,
                edge,
                liquid,
                ink,
                ink_dark,
                warn,
                rim: [
                    Color::hex(0x9EE7D8),
                    Color::hex(0xB9B4FF),
                    Color::hex(0xFFC9E3),
                ],
                nacre,
            }
        };
        match appearance.in_arpa() {
            Appearance::Rocio => skin(
                [
                    0x06170F, 0x1C5238, 0x6F9A3C, 0xEAD27C, 0xE2F28C, 0xF3FAE8, 0x0F2C1A, 0xFFA964,
                ],
                false,
            ),
            Appearance::Azul => skin(
                [
                    0x03102B, 0x0C4A97, 0x3C97DE, 0xBDE6FF, 0xD3F0FF, 0xF2FAFF, 0x06285A, 0xFFC04D,
                ],
                false,
            ),
            Appearance::Rojo => skin(
                [
                    0x1B0307, 0x86121F, 0xDB4A35, 0xFFC58A, 0xFFE08F, 0xFFF6EA, 0x4A0710, 0xFFFFFF,
                ],
                false,
            ),
            Appearance::Plata => skin(
                [
                    0x111418, 0x4B545E, 0x98A5B1, 0xE8EEF3, 0xF1F5F8, 0xFFFFFF, 0x1C2329, 0xFFB347,
                ],
                false,
            ),
            _ => skin(
                [
                    0x0A0F1F, 0x2B4866, 0x5E6FA6, 0xB9D8EC, 0xB4F0E0, 0xF1F7FB, 0x10263A, 0xFFB65C,
                ],
                true,
            ),
        }
    }
}
