//! The snail in the desktop's tray: how SnailXR is, without opening anything. Pressing it opens
//! the panel there; the other button has the three things one may want without looking.

use std::sync::Arc;

use ksni::blocking::{Handle, TrayMethods};
use ksni::menu::StandardItem;
use ksni::{Category, Icon, MenuItem, ToolTip};

/// Coverage of the snail, 128 × 128.
const SNAIL: &[u8; 128 * 128] = include_bytes!("../assets/lag-128.a8");
/// Sizes the icon is given in: the bar takes the nearest.
const SIZES: [usize; 5] = [22, 24, 32, 48, 64];

/// What the user did with the icon.
#[derive(Clone, Debug, PartialEq)]
pub enum Press {
    /// Pressed it, there, with a token to come to the front.
    Toggle(i32, i32, Option<String>),
    /// Asked for the panel in the menu.
    Open(Option<String>),
    /// Asked to start or stop the server.
    Power,
    /// Asked to leave.
    Quit,
}

/// The dot beside the snail.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Dot {
    /// Nothing runs.
    #[default]
    None,
    /// Waiting for the headset.
    Waiting,
    /// A headset is connected.
    Connected,
    /// The user has something to do: a code, a permission.
    Wanted,
    /// It failed.
    Failed,
}

impl Dot {
    const fn color(self) -> Option<[u8; 3]> {
        match self {
            Self::None => None,
            Self::Waiting => Some([0x4D, 0xA3, 0xFF]),
            Self::Connected => Some([0x30, 0xD1, 0x58]),
            Self::Wanted => Some([0xFF, 0x9F, 0x0A]),
            Self::Failed => Some([0xFF, 0x62, 0x59]),
        }
    }
}

/// What the icon shows and says.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Look {
    /// Name of the app.
    pub name: String,
    /// The state, in a sentence.
    pub state: String,
    /// The same, as a color.
    pub dot: Dot,
    /// The bar is dark: a light snail.
    pub dark: bool,
    /// Name of the menu's first item.
    pub open: String,
    /// Name of the one that starts or stops; empty when neither makes sense now.
    pub power: String,
    /// Name of the last one.
    pub quit: String,
}

struct Snail {
    id: String,
    look: Look,
    press: Arc<dyn Fn(Press) + Send + Sync>,
}

/// The token that came with the press. Plasma sends it just before.
fn token() -> Option<String> {
    (0..8).find_map(|i| {
        if i > 0 {
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        ksni::current_xdg_activation_token()
    })
}

impl ksni::Tray for Snail {
    fn id(&self) -> String {
        self.id.clone()
    }

    fn title(&self) -> String {
        self.look.name.clone()
    }

    fn category(&self) -> Category {
        Category::ApplicationStatus
    }

    fn icon_pixmap(&self) -> Vec<Icon> {
        SIZES
            .iter()
            .map(|&size| Icon {
                width: size as i32,
                height: size as i32,
                data: draw(size, self.look.dark, self.look.dot),
            })
            .collect()
    }

    fn tool_tip(&self) -> ToolTip {
        ToolTip {
            title: self.look.name.clone(),
            description: self.look.state.clone(),
            ..ToolTip::default()
        }
    }

    fn activate(&mut self, x: i32, y: i32) {
        (self.press)(Press::Toggle(x, y, token()));
    }

    fn menu(&self) -> Vec<MenuItem<Self>> {
        let item = |label: &str, press: fn() -> Press| {
            StandardItem {
                label: label.to_owned(),
                activate: Box::new(move |snail: &mut Self| (snail.press)(press())),
                ..StandardItem::default()
            }
            .into()
        };
        let mut items = vec![item(&self.look.open, || Press::Open(token()))];
        if !self.look.power.is_empty() {
            items.push(item(&self.look.power, || Press::Power));
        }
        items.push(MenuItem::Separator);
        items.push(item(&self.look.quit, || Press::Quit));
        items
    }
}

/// The icon in the tray.
pub struct Tray {
    handle: Handle<Snail>,
    shown: Look,
}

impl Tray {
    /// Puts it there. `None`: this desktop has no tray.
    pub fn new(
        id: &str,
        look: Look,
        press: impl Fn(Press) + Send + Sync + 'static,
    ) -> Option<Self> {
        let snail = Snail {
            id: id.to_owned(),
            look: look.clone(),
            press: Arc::new(press),
        };
        match snail.spawn() {
            Ok(handle) => Some(Self {
                handle,
                shown: look,
            }),
            Err(error) => {
                eprintln!("snailxr-hub: no tray, a window instead ({error})");
                None
            }
        }
    }

    /// Changes what it shows, if it is not that already.
    pub fn set(&mut self, look: Look) {
        if self.shown == look {
            return;
        }
        self.shown = look.clone();
        self.handle.update(move |snail| snail.look = look);
    }
}

/// The icon as ARGB32 in network order: the snail, and the dot with a clear ring around it.
fn draw(size: usize, dark: bool, dot: Dot) -> Vec<u8> {
    let ink = if dark { 0xF2_u8 } else { 0x23 };
    let unit = size as f32;
    let radius = (unit * 0.19).max(3.5);
    let center = unit - radius;
    let ring = (unit * 0.06).max(1.2);
    let mut out = Vec::with_capacity(size * size * 4);
    for y in 0..size {
        for x in 0..size {
            let mut cover = average(x, y, size);
            let mut color = [ink; 3];
            if let Some(paint) = dot.color() {
                let away = (x as f32 + 0.5 - center).hypot(y as f32 + 0.5 - center);
                let inside = (radius - away + 0.5).clamp(0.0, 1.0);
                cover *= 1.0 - (radius + ring - away + 0.5).clamp(0.0, 1.0);
                if inside > 0.0 {
                    (color, cover) = (paint, inside);
                }
            }
            out.push((cover * 255.0 + 0.5) as u8);
            out.extend(color);
        }
    }
    out
}

/// How much of the pixel `(x, y)` of an icon of `size` is snail. It leaves a little room around.
fn average(x: usize, y: usize, size: usize) -> f32 {
    let step = 128.0 * 1.08 / size as f32;
    let start = -128.0 * 0.04;
    let range = |i: usize| {
        let from = start + step * i as f32;
        (
            from.max(0.0) as usize,
            (from + step).clamp(0.0, 128.0) as usize,
        )
    };
    let ((x0, x1), (y0, y1)) = (range(x), range(y));
    let sum: u32 = (y0..y1)
        .flat_map(|y| &SNAIL[y * 128 + x0.min(x1)..y * 128 + x1])
        .map(|&c| u32::from(c))
        .sum();
    (sum as f32 / 255.0 / (step * step)).min(1.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_icon_has_a_snail_and_its_dot_at_every_size() {
        for size in SIZES {
            for dark in [false, true] {
                let plain = draw(size, dark, Dot::None);
                assert_eq!(plain.len(), size * size * 4);
                let solid = |icon: &[u8], color: [u8; 3]| {
                    icon.as_chunks::<4>()
                        .0
                        .iter()
                        .filter(|p| p[0] > 200 && p[1..] == color)
                        .count()
                };
                let ink = [if dark { 0xF2 } else { 0x23 }; 3];
                assert!(solid(&plain, ink) > size * size / 12, "{size}");
                let lit = draw(size, dark, Dot::Connected);
                assert!(solid(&lit, [0x30, 0xD1, 0x58]) > 20, "{size}");
                assert!(solid(&lit, ink) < solid(&plain, ink));
            }
        }
    }
}
