//! Where the panel goes: beside its icon, inside the monitor the icon is on, and never over the
//! bar. Everything here is in the desktop's logical pixels.

use crate::stage::{Anchor, View, ABOVE, BELOW, SIDE, WIDTH};

/// Between the panel and the bar or the edge of the monitor.
const GAP: f32 = 10.0;

/// A bar whose height nobody tells.
const BAR: f32 = 48.0;

/// A rectangle of the desktop: x, y, width, height.
pub type Area = [f32; 4];

/// A monitor.
#[derive(Clone, Debug, PartialEq)]
pub struct Monitor {
    /// All of it.
    pub whole: Area,
    /// What the bars leave free.
    pub free: Area,
}

/// Where the window of the panel goes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    /// Its top left corner on the desktop.
    pub at: (f32, f32),
    /// Its size.
    pub size: (f32, f32),
    /// Where the icon is from it.
    pub anchor: Anchor,
}

impl Monitor {
    /// A monitor at `at` with `pixels` of its own, `scale` of them per logical one. `free` is what
    /// the desktop says its bars leave, if it says.
    pub fn new(at: (f32, f32), pixels: (f32, f32), scale: f32, free: Option<Area>) -> Self {
        let Some(free) = free else {
            let (w, h) = (pixels.0 / scale, pixels.1 / scale);
            // There is a bar for sure, or there would be no icon: room for it on either side.
            return Self {
                whole: [at.0, at.1, w, h],
                free: [at.0, at.1 + BAR, w, (h - BAR * 2.0).max(1.0)],
            };
        };
        // Wayland rounds the scale it tells up to a whole number, but the bars only take from one
        // side: the other one gives the real scale away.
        let turned = (pixels.0 > pixels.1) != (free[2] > free[3]);
        let (w, h) = if turned { (pixels.1, pixels.0) } else { pixels };
        let scale = (w / free[2]).min(h / free[3]);
        Self {
            whole: [at.0, at.1, w / scale, h / scale],
            free,
        }
    }

    /// The bars leave some of it.
    pub fn has_bar(&self) -> bool {
        self.free[2] * self.free[3] < self.whole[2] * self.whole[3] - 1.0
    }
}

/// Where the press was, if it can be: on a bar, and not in the middle of a window.
pub fn on_bar(monitors: &[Monitor], icon: (f32, f32)) -> bool {
    let on = |m: &&Monitor| holds(m.whole, icon);
    monitors.iter().find(on).is_some_and(|m| {
        let edge = (icon.1 - m.whole[1]).min(m.whole[1] + m.whole[3] - icon.1);
        // A bar that hides leaves everything free.
        let hides = !monitors.iter().any(Monitor::has_bar) && edge < 64.0;
        !holds(m.free, icon) || hides
    })
}

/// Where the icon was last pressed, kept in `file`, so that the panel opened from a launcher (where
/// nobody says where the icon is) still comes out beside it. Costs nothing if it is the same.
pub fn remember(file: &std::path::Path, icon: (f32, f32)) {
    let text = format!("{} {}\n", icon.0.round(), icon.1.round());
    if std::fs::read_to_string(file).is_ok_and(|old| old == text) {
        return;
    }
    let temp = file.with_extension("tmp");
    let _ = file.parent().map(std::fs::create_dir_all);
    if std::fs::write(&temp, text).is_ok() {
        let _ = std::fs::rename(&temp, file);
    }
}

/// What [`remember`] kept: nothing if there is no file or it makes no sense.
pub fn recall(file: &std::path::Path) -> Option<(f32, f32)> {
    let text = std::fs::read_to_string(file).ok()?;
    let mut numbers = text.split_whitespace().map(|n| n.parse::<f32>().ok());
    let (x, y) = (numbers.next()??, numbers.next()??);
    (numbers.next().is_none() && x.is_finite() && y.is_finite()).then_some((x, y))
}

/// Whether `point` is in `area`.
pub fn holds([x, y, w, h]: Area, point: (f32, f32)) -> bool {
    (x..x + w).contains(&point.0) && (y..y + h).contains(&point.1)
}

/// The place for a panel whose icon was pressed at `icon`. Without it (the app was just opened)
/// the panel goes to the end of the bar, where trays are.
pub fn spot(monitor: &Monitor, icon: Option<(f32, f32)>, plain: bool) -> Spot {
    let [x, y, w, h] = monitor.free;
    let whole = monitor.whole;
    let icon = icon.filter(|&icon| holds(whole, icon));
    let bar_above = y > whole[1] + 1.0 && y + h >= whole[1] + whole[3] - 1.0;
    let under = icon.map_or(!bar_above, |icon| icon.1 > whole[1] + whole[3] * 0.5);
    let size = View::wanted(plain, h - GAP * 2.0);
    let icon_x = icon.map_or(x + w, |icon| icon.0);
    let (first, last) = (x + GAP, (x + w - GAP - WIDTH).max(x + GAP));
    let left = (icon_x - WIDTH * 0.5).clamp(first, last).round();
    let (side, above, below) = if plain {
        (0.0, 0.0, 0.0)
    } else {
        (SIDE, ABOVE, BELOW)
    };
    let top = if under {
        y + h - GAP + below - size.1
    } else {
        y + GAP - above
    };
    Spot {
        at: (left - side, top.round()),
        size,
        anchor: Anchor {
            x: icon_x - left + side,
            under,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Where the panel ends up: left, right, and the edge beside the bar.
    fn panel(spot: &Spot) -> (f32, f32, f32) {
        let left = spot.at.0 + SIDE;
        let edge = if spot.anchor.under {
            spot.at.1 + spot.size.1 - BELOW
        } else {
            spot.at.1 + ABOVE
        };
        (left, left + WIDTH, edge)
    }

    const BOTTOM: Monitor = Monitor {
        whole: [1920.0, 0.0, 1920.0, 1080.0],
        free: [1920.0, 0.0, 1920.0, 1018.0],
    };

    #[test]
    fn it_opens_over_a_bar_at_the_bottom_and_grows_from_the_icon() {
        let spot = spot(&BOTTOM, Some((3_000.0, 1_050.0)), false);
        assert_eq!(panel(&spot), (2_808.0, 3_192.0, 1_008.0));
        assert!(spot.anchor.under);
        assert_eq!(spot.at.0 + spot.anchor.x, 3_000.0);
    }

    #[test]
    fn it_never_leaves_the_monitor_even_if_the_icon_is_in_the_corner() {
        for x in [1_921.0, 3_839.0] {
            let spot = spot(&BOTTOM, Some((x, 1_060.0)), false);
            let (left, right, _) = panel(&spot);
            assert!(left >= 1_930.0 && right <= 3_830.0, "{left}..{right}");
            assert_eq!(spot.at.0 + spot.anchor.x, x, "it still grows from the icon");
        }
    }

    #[test]
    fn it_opens_under_a_bar_at_the_top() {
        let top = Monitor {
            whole: [0.0, 0.0, 2560.0, 1440.0],
            free: [0.0, 32.0, 2560.0, 1408.0],
        };
        for icon in [Some((2_400.0, 16.0)), None] {
            let spot = spot(&top, icon, false);
            assert!(!spot.anchor.under);
            assert_eq!(panel(&spot).2, 42.0);
        }
    }

    #[test]
    fn without_a_press_it_waits_at_the_end_of_the_bar() {
        let spot_now = spot(&BOTTOM, None, false);
        assert_eq!(panel(&spot_now), (3_446.0, 3_830.0, 1_008.0));
        // A press that is nowhere on this monitor says nothing.
        assert_eq!(spot(&BOTTOM, Some((0.0, 0.0)), false), spot_now);
    }

    #[test]
    fn a_low_monitor_gets_a_lower_panel() {
        let low = Monitor {
            whole: [0.0, 0.0, 1280.0, 720.0],
            free: [0.0, 0.0, 1280.0, 676.0],
        };
        let spot = spot(&low, Some((1_000.0, 700.0)), false);
        assert_eq!(spot.at.1 + ABOVE, 10.0);
        assert_eq!(panel(&spot).2, 666.0);
    }

    #[test]
    fn the_real_scale_is_found_from_what_the_bar_leaves() {
        // 150 %: Wayland says 2.
        let free = Some([0.0, 0.0, 1707.0, 916.0]);
        let one = Monitor::new((0.0, 0.0), (2560.0, 1440.0), 2.0, free);
        assert!((one.whole[2] - 1707.0).abs() < 1.0 && (one.whole[3] - 960.0).abs() < 1.0);
        assert!(one.has_bar() && on_bar(&[one], (1_500.0, 940.0)));
        // On its side.
        let free = Some([0.0, 0.0, 1080.0, 1876.0]);
        let one = Monitor::new((0.0, 0.0), (1920.0, 1080.0), 1.0, free);
        assert_eq!(one.whole, [0.0, 0.0, 1080.0, 1920.0]);
    }

    #[test]
    fn the_last_press_is_kept_between_runs() {
        let dir = std::env::temp_dir().join(format!("snailxr-spot-{}", std::process::id()));
        let file = dir.join("icon-spot");
        assert_eq!(recall(&file), None);
        remember(&file, (40.4, 16.0));
        assert_eq!(recall(&file), Some((40.0, 16.0)));
        remember(&file, (2_400.0, 16.0));
        assert_eq!(recall(&file), Some((2_400.0, 16.0)));
        std::fs::write(&file, "nonsense").unwrap();
        assert_eq!(recall(&file), None);
        std::fs::write(&file, "1 2 3").unwrap();
        assert_eq!(recall(&file), None);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_remembered_icon_at_the_top_left_opens_there() {
        let top = Monitor {
            whole: [0.0, 0.0, 1920.0, 1080.0],
            free: [0.0, 38.0, 1920.0, 1042.0],
        };
        assert!(on_bar(std::slice::from_ref(&top), (60.0, 16.0)));
        let spot = spot(&top, Some((60.0, 16.0)), false);
        assert!(!spot.anchor.under);
        assert_eq!(panel(&spot).0, 10.0);
        assert_eq!(spot.at.0 + spot.anchor.x, 60.0);
    }

    #[test]
    fn a_press_in_the_middle_of_a_window_is_not_believed() {
        let other = Monitor {
            whole: [0.0, 0.0, 1920.0, 1080.0],
            free: [0.0, 0.0, 1920.0, 1080.0],
        };
        let both = [other.clone(), BOTTOM];
        assert!(on_bar(&both, (3_000.0, 1_050.0)));
        // From the corner of the bar instead of that of the desktop.
        assert!(!on_bar(&both, (1_080.0, 22.0)));
        assert!(on_bar(&[other], (1_080.0, 1_060.0)), "a bar that hides");
    }
}
