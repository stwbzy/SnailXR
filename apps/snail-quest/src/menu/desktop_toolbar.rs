//! Floating per-panel Desktop Toolbar (`OVERLAY_EX_V1`) in the «Rocío / Nácar»
//! aesthetic: monitor switcher chips, lock, curve, resize, opacity slider,
//! World/Head/Hand anchor mode, recenter, virtual keyboard toggle, and close.

use snail_ui::{
    draw_icon, Align, Appearance, Canvas, Color, Fonts, Icon, Language, Point, Rect, TextId,
    TextStyle, Weight,
};

use super::rocio::{paint_knob, paint_liquid, paint_pool};

pub(crate) const TOOLBAR_WIDTH: u32 = 1280;
pub(crate) const TOOLBAR_HEIGHT: u32 = 128;
pub(crate) const TOOLBAR_ASPECT: f32 = TOOLBAR_WIDTH as f32 / TOOLBAR_HEIGHT as f32;

const MAX_VISIBLE_MONITORS: usize = 4;
const PILL_Y: f32 = 30.0;
const PILL_H: f32 = 68.0;

/// Anchoring mode for the in-VR desktop overlay.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DesktopAnchorMode {
    #[default]
    World,
    Head,
    Hand,
}

impl DesktopAnchorMode {
    pub(crate) const fn next(self) -> Self {
        match self {
            Self::World => Self::Head,
            Self::Head => Self::Hand,
            Self::Hand => Self::World,
        }
    }

    pub(crate) const fn icon(self) -> Icon {
        match self {
            Self::World => Icon::PinWorld,
            Self::Head => Icon::PinHead,
            Self::Hand => Icon::PinHand,
        }
    }

    pub(crate) const fn label_id(self) -> TextId {
        match self {
            Self::World => TextId::ToolbarWorld,
            Self::Head => TextId::ToolbarHead,
            Self::Hand => TextId::ToolbarHand,
        }
    }
}

/// Auto-hide durations and slide parameters for the floating desktop toolbar.
pub(crate) const TOOLBAR_SHOW_DURATION_S: f32 = 0.18;
pub(crate) const TOOLBAR_HIDE_DURATION_S: f32 = 0.24;
pub(crate) const TOOLBAR_IDLE_HIDE_DELAY_S: f32 = 1.20;
pub(crate) const TOOLBAR_OPEN_GRACE_S: f32 = 2.20;
const TOOLBAR_SLIDE_DROP_M: f32 = 0.028;
const TOOLBAR_MIN_SCALE: f32 = 0.94;
const TOOLBAR_INPUT_THRESHOLD: f32 = 0.35;

/// Per-frame animated transform for [`ToolbarPresence`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ToolbarPresenceFrame {
    pub opacity: f32,
    pub scale: f32,
    pub y_drop_m: f32,
    pub visible: bool,
    pub accepts_input: bool,
}

/// Smooth auto-hide state machine for the floating desktop toolbar:
/// appears smoothly when aiming at the screen or toolbar band, rests briefly
/// after desktop open, and glides away cleanly when idle.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ToolbarPresence {
    reveal: f32,
    idle_s: f32,
    grace_s: f32,
    reduce_motion: bool,
}

impl Default for ToolbarPresence {
    fn default() -> Self {
        Self::new()
    }
}

impl ToolbarPresence {
    pub(crate) fn new() -> Self {
        Self {
            reveal: 1.0,
            idle_s: 0.0,
            grace_s: TOOLBAR_OPEN_GRACE_S,
            reduce_motion: false,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
    }

    /// Briefly reveals the toolbar when the in-VR desktop first opens.
    pub(crate) fn on_desktop_opened(&mut self) {
        self.reveal = 1.0;
        self.idle_s = 0.0;
        self.grace_s = TOOLBAR_OPEN_GRACE_S;
    }

    /// Resets cleanly when the in-VR desktop closes.
    pub(crate) fn reset(&mut self) {
        self.reveal = 0.0;
        self.idle_s = 0.0;
        self.grace_s = TOOLBAR_IDLE_HIDE_DELAY_S;
    }

    /// Advances visibility by `dt` seconds given whether the user is actively
    /// interacting with or hovering the screen/toolbar zone.
    pub(crate) fn step(&mut self, active: bool, dt: f32) -> ToolbarPresenceFrame {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        if active {
            self.idle_s = 0.0;
            self.grace_s = TOOLBAR_IDLE_HIDE_DELAY_S;
            if self.reduce_motion {
                self.reveal = 1.0;
            } else {
                self.reveal = (self.reveal + dt / TOOLBAR_SHOW_DURATION_S).clamp(0.0, 1.0);
            }
        } else {
            self.idle_s += dt;
            if self.idle_s >= self.grace_s {
                if self.reduce_motion {
                    self.reveal = 0.0;
                } else {
                    self.reveal = (self.reveal - dt / TOOLBAR_HIDE_DURATION_S).clamp(0.0, 1.0);
                }
            }
        }
        let inv = 1.0 - self.reveal;
        let eased = 1.0 - inv * inv;
        ToolbarPresenceFrame {
            opacity: eased,
            scale: TOOLBAR_MIN_SCALE + (1.0 - TOOLBAR_MIN_SCALE) * eased,
            y_drop_m: TOOLBAR_SLIDE_DROP_M * (1.0 - eased),
            visible: eased > 0.01,
            accepts_input: self.reveal >= TOOLBAR_INPUT_THRESHOLD,
        }
    }
}

/// Interactive controls rendered on the floating toolbar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToolbarAction {
    SelectMonitor(u32),
    ToggleRotate,
    ToggleLock,
    ToggleCurve,
    SizeDown,
    SizeUp,
    SetOpacity(u8),
    CycleAnchor,
    Recenter,
    ToggleKeyboard,
    Close,
}

/// Snapshot of state painted by the menu thread and hit-tested on XR thread.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct ToolbarState {
    pub monitors: Vec<(u32, String)>,
    pub active_source: Option<u32>,
    pub rotating: bool,
    pub locked: bool,
    pub curved: bool,
    pub opacity_pct: u8,
    pub anchor: DesktopAnchorMode,
    pub keyboard_open: bool,
    pub loading: bool,
    pub hovered: Option<ToolbarAction>,
    pub appearance: Appearance,
    pub language: Language,
}

impl Default for ToolbarState {
    fn default() -> Self {
        Self {
            monitors: Vec::new(),
            active_source: None,
            rotating: false,
            locked: false,
            curved: false,
            opacity_pct: 100,
            anchor: DesktopAnchorMode::World,
            keyboard_open: false,
            loading: false,
            hovered: None,
            appearance: Appearance::Nacar,
            language: Language::English,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum EntryVisual {
    MonitorChip {
        num: usize,
        active: bool,
    },
    IconButton {
        icon: Icon,
        active: bool,
        danger: bool,
    },
    OpacitySlider {
        track: Rect,
    },
    AnchorButton {
        icon: Icon,
        label: TextId,
    },
}

#[derive(Clone, Copy, Debug)]
struct LayoutEntry {
    rect: Rect,
    action: ToolbarAction,
    visual: EntryVisual,
}

fn layout_entries(state: &ToolbarState) -> Vec<LayoutEntry> {
    let mut entries = Vec::with_capacity(14);
    let mut x = 28.0_f32;
    let gap = 8.0_f32;

    for (idx, (id, _name)) in state.monitors.iter().take(MAX_VISIBLE_MONITORS).enumerate() {
        let active =
            state.active_source == Some(*id) || (state.active_source.is_none() && idx == 0);
        let rect = Rect::new(x, PILL_Y, 58.0, PILL_H);
        entries.push(LayoutEntry {
            rect,
            action: ToolbarAction::SelectMonitor(*id),
            visual: EntryVisual::MonitorChip {
                num: idx + 1,
                active,
            },
        });
        x = rect.right() + gap;
    }

    // Center-right tools anchored cleanly from the right edge so positions are
    // rock-steady when monitors change.
    let mut rx = (TOOLBAR_WIDTH as f32) - 28.0;
    let icon_w = 58.0_f32;
    let anchor_w = 132.0_f32;
    let opacity_w = 166.0_f32;

    let push_right = |rx: &mut f32, w: f32| -> Rect {
        let rect = Rect::new(*rx - w, PILL_Y, w, PILL_H);
        *rx = rect.x - gap;
        rect
    };

    let close_rect = push_right(&mut rx, icon_w);
    let kbd_rect = push_right(&mut rx, icon_w);
    let recenter_rect = push_right(&mut rx, icon_w);
    let anchor_rect = push_right(&mut rx, anchor_w);
    rx -= 12.0; // Space for hairline divider between right group and display controls.
    let opacity_rect = push_right(&mut rx, opacity_w);
    let size_up_rect = push_right(&mut rx, icon_w);
    let size_down_rect = push_right(&mut rx, icon_w);
    let curve_rect = push_right(&mut rx, icon_w);
    let lock_rect = push_right(&mut rx, icon_w);
    let rotate_rect = push_right(&mut rx, icon_w);

    entries.push(LayoutEntry {
        rect: rotate_rect,
        action: ToolbarAction::ToggleRotate,
        visual: EntryVisual::IconButton {
            icon: Icon::Rotate,
            active: state.rotating,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: lock_rect,
        action: ToolbarAction::ToggleLock,
        visual: EntryVisual::IconButton {
            icon: if state.locked {
                Icon::Lock
            } else {
                Icon::Unlock
            },
            active: state.locked,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: curve_rect,
        action: ToolbarAction::ToggleCurve,
        visual: EntryVisual::IconButton {
            icon: Icon::Curve,
            active: state.curved,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: size_down_rect,
        action: ToolbarAction::SizeDown,
        visual: EntryVisual::IconButton {
            icon: Icon::Minus,
            active: false,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: size_up_rect,
        action: ToolbarAction::SizeUp,
        visual: EntryVisual::IconButton {
            icon: Icon::Plus,
            active: false,
            danger: false,
        },
    });
    let track = Rect::new(
        opacity_rect.x + 42.0,
        opacity_rect.center().y - 6.0,
        opacity_rect.w - 60.0,
        12.0,
    );
    entries.push(LayoutEntry {
        rect: opacity_rect,
        action: ToolbarAction::SetOpacity(state.opacity_pct),
        visual: EntryVisual::OpacitySlider { track },
    });
    entries.push(LayoutEntry {
        rect: anchor_rect,
        action: ToolbarAction::CycleAnchor,
        visual: EntryVisual::AnchorButton {
            icon: state.anchor.icon(),
            label: state.anchor.label_id(),
        },
    });
    entries.push(LayoutEntry {
        rect: recenter_rect,
        action: ToolbarAction::Recenter,
        visual: EntryVisual::IconButton {
            icon: Icon::Recenter,
            active: false,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: kbd_rect,
        action: ToolbarAction::ToggleKeyboard,
        visual: EntryVisual::IconButton {
            icon: Icon::Keyboard,
            active: state.keyboard_open,
            danger: false,
        },
    });
    entries.push(LayoutEntry {
        rect: close_rect,
        action: ToolbarAction::Close,
        visual: EntryVisual::IconButton {
            icon: Icon::Close,
            active: false,
            danger: true,
        },
    });

    entries
}

/// Hit-tests `(x, y)` in `[0..TOOLBAR_WIDTH, 0..TOOLBAR_HEIGHT]` pixels.
pub(crate) fn hit_test(state: &ToolbarState, x: f32, y: f32) -> Option<ToolbarAction> {
    let pt = Point::new(x, y);
    for entry in layout_entries(state) {
        if entry.rect.contains(pt) {
            if let EntryVisual::OpacitySlider { track } = entry.visual {
                let t = ((x - track.x) / track.w.max(1.0)).clamp(0.0, 1.0);
                let pct = (25.0 + t * 75.0).round().clamp(25.0, 100.0) as u8;
                return Some(ToolbarAction::SetOpacity(pct));
            }
            return Some(entry.action);
        }
    }
    None
}

/// Paints the «Rocío / Nácar» frosted glass capsule toolbar canvas.
pub(crate) fn paint(fonts: &mut Fonts, state: &ToolbarState) -> Canvas {
    let mut canvas = Canvas::new(TOOLBAR_WIDTH, TOOLBAR_HEIGHT);
    let theme = state.appearance.theme();

    // True capsule frosted plate with pearlescent liquid rim and subtle top sheen.
    let shell = Rect::new(
        8.0,
        12.0,
        TOOLBAR_WIDTH as f32 - 16.0,
        TOOLBAR_HEIGHT as f32 - 24.0,
    );
    let shell_radius = shell.h * 0.5;
    canvas.fill_rounded_rect(shell, shell_radius, state.appearance.lens_plate());
    canvas.stroke_rounded_rect(shell, shell_radius, 1.5, theme.liquid_rim.with_alpha(110));
    let sheen = Rect::new(shell.x + 36.0, shell.y + 4.0, shell.w - 72.0, 2.5);
    canvas.fill_rounded_rect(sheen, 1.25, Color::WHITE.with_alpha(55));

    let entries = layout_entries(state);

    // Unified sunken «Gota» pool behind the monitor chips on the left.
    let monitor_count = state.monitors.len().min(MAX_VISIBLE_MONITORS);
    if monitor_count > 0 {
        let first = entries[0].rect;
        let last = entries[monitor_count - 1].rect;
        let pool = Rect::new(
            first.x - 4.0,
            first.y - 4.0,
            last.right() - first.x + 8.0,
            first.h + 8.0,
        );
        paint_pool(&mut canvas, &theme, pool, pool.h * 0.5);

        let div_x = if state.loading {
            pool.right() + 36.0
        } else {
            pool.right() + 14.0
        };
        if let Some(rotate_entry) = entries
            .iter()
            .find(|e| e.action == ToolbarAction::ToggleRotate)
        {
            if div_x + 12.0 < rotate_entry.rect.x {
                canvas.fill_rounded_rect(
                    Rect::new(div_x, shell.y + 20.0, 1.5, shell.h - 40.0),
                    0.75,
                    theme.border.with_alpha(105),
                );
            }
        }
    }

    // Subtle hairline divider before the right anchor / recenter / keyboard / close cluster.
    if let Some(anchor_entry) = entries
        .iter()
        .find(|e| e.action == ToolbarAction::CycleAnchor)
    {
        canvas.fill_rounded_rect(
            Rect::new(
                anchor_entry.rect.x - 10.5,
                shell.y + 20.0,
                1.5,
                shell.h - 40.0,
            ),
            0.75,
            theme.border.with_alpha(105),
        );
    }

    for entry in entries {
        let is_hovered = match (state.hovered, entry.action) {
            (Some(ToolbarAction::SetOpacity(_)), ToolbarAction::SetOpacity(_)) => true,
            (a, b) => a == Some(b),
        };
        let pill_radius = entry.rect.h * 0.5;

        match entry.visual {
            EntryVisual::MonitorChip { num, active } => {
                let fg = if active {
                    paint_liquid(&mut canvas, &theme, entry.rect, pill_radius);
                    if is_hovered {
                        canvas.fill_rounded_rect(
                            entry.rect,
                            pill_radius,
                            Color::WHITE.with_alpha(28),
                        );
                    }
                    theme.liquid_ink
                } else if is_hovered {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.surface_hover);
                    theme.text
                } else {
                    theme.text_dim
                };
                let label = format!("{num}");
                let style = TextStyle::new(25.0, Weight::Bold, fg);
                fonts.draw_in(&mut canvas, style, entry.rect, Align::Center, &label);
            }
            EntryVisual::IconButton {
                icon,
                active,
                danger,
            } => {
                let fg = if active {
                    paint_liquid(&mut canvas, &theme, entry.rect, pill_radius);
                    if is_hovered {
                        canvas.fill_rounded_rect(
                            entry.rect,
                            pill_radius,
                            Color::WHITE.with_alpha(28),
                        );
                    }
                    theme.liquid_ink
                } else if danger && is_hovered {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.danger.with_alpha(215));
                    theme.on_accent
                } else if is_hovered {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.surface_hover);
                    canvas.stroke_rounded_rect(
                        entry.rect,
                        pill_radius,
                        1.5,
                        theme.liquid_rim.with_alpha(160),
                    );
                    theme.text
                } else {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.text.with_alpha(14));
                    if danger {
                        theme.danger
                    } else {
                        theme.text
                    }
                };
                draw_icon(&mut canvas, icon, entry.rect.center(), 28.0, fg);
            }
            EntryVisual::OpacitySlider { track } => {
                paint_pool(&mut canvas, &theme, entry.rect, pill_radius);
                if is_hovered {
                    canvas.stroke_rounded_rect(
                        entry.rect,
                        pill_radius,
                        1.5,
                        theme.liquid_rim.with_alpha(150),
                    );
                }
                let icon_pos = Point::new(entry.rect.x + 22.0, entry.rect.center().y);
                draw_icon(&mut canvas, Icon::Opacity, icon_pos, 22.0, theme.text);

                paint_pool(&mut canvas, &theme, track, track.h * 0.5);
                let frac = (f32::from(state.opacity_pct.clamp(25, 100)) - 25.0) / 75.0;
                let fill_w = (track.w * frac).max(track.h).min(track.w);
                let fill = Rect::new(track.x, track.y, fill_w, track.h);
                paint_liquid(&mut canvas, &theme, fill, track.h * 0.5);

                let thumb = Point::new(track.x + track.w * frac, track.center().y);
                paint_knob(&mut canvas, &theme, thumb, 12.0);
            }
            EntryVisual::AnchorButton { icon, label } => {
                let fg = if is_hovered {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.surface_hover);
                    canvas.stroke_rounded_rect(
                        entry.rect,
                        pill_radius,
                        1.5,
                        theme.liquid_rim.with_alpha(160),
                    );
                    theme.text
                } else {
                    canvas.fill_rounded_rect(entry.rect, pill_radius, theme.text.with_alpha(14));
                    theme.text
                };
                let icon_pos = Point::new(entry.rect.x + 28.0, entry.rect.center().y);
                draw_icon(&mut canvas, icon, icon_pos, 23.0, fg);
                let text_rect = Rect::new(
                    entry.rect.x + 48.0,
                    entry.rect.y,
                    entry.rect.w - 58.0,
                    entry.rect.h,
                );
                let style = TextStyle::new(19.0, Weight::Bold, fg);
                fonts.draw_in(
                    &mut canvas,
                    style,
                    text_rect,
                    Align::Start,
                    label.text(state.language),
                );
            }
        }
    }

    if state.loading {
        let dot_x = 38.0 + (monitor_count as f32) * 66.0;
        if dot_x < 400.0 {
            let badge = Rect::new(dot_x, PILL_Y + 23.0, 22.0, 22.0);
            canvas.fill_circle(badge.center(), 7.0, theme.accent);
        }
    }

    canvas
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_state() -> ToolbarState {
        ToolbarState {
            monitors: vec![(1, "HDMI-A-1".into()), (2, "DP-1".into())],
            active_source: Some(2),
            ..ToolbarState::default()
        }
    }

    #[test]
    fn hit_test_covers_monitors_buttons_and_opacity_range() {
        let state = sample_state();
        let entries = layout_entries(&state);

        // Monitor 1 & Monitor 2 chips
        assert_eq!(
            hit_test(
                &state,
                entries[0].rect.center().x,
                entries[0].rect.center().y
            ),
            Some(ToolbarAction::SelectMonitor(1))
        );
        assert_eq!(
            hit_test(
                &state,
                entries[1].rect.center().x,
                entries[1].rect.center().y
            ),
            Some(ToolbarAction::SelectMonitor(2))
        );

        // Lock, Curve, Close
        for entry in &entries {
            if !matches!(entry.action, ToolbarAction::SetOpacity(_)) {
                assert_eq!(
                    hit_test(&state, entry.rect.center().x, entry.rect.center().y),
                    Some(entry.action)
                );
            }
        }

        // Opacity slider left -> 25%, right -> 100%
        let slider = entries
            .iter()
            .find(|e| matches!(e.action, ToolbarAction::SetOpacity(_)))
            .unwrap();
        let EntryVisual::OpacitySlider { track } = slider.visual else {
            panic!("expected slider");
        };
        assert_eq!(
            hit_test(&state, track.x, track.center().y),
            Some(ToolbarAction::SetOpacity(25))
        );
        assert_eq!(
            hit_test(&state, track.right(), track.center().y),
            Some(ToolbarAction::SetOpacity(100))
        );
    }

    #[test]
    fn anchor_mode_cycles_cleanly() {
        assert_eq!(DesktopAnchorMode::World.next(), DesktopAnchorMode::Head);
        assert_eq!(DesktopAnchorMode::Head.next(), DesktopAnchorMode::Hand);
        assert_eq!(DesktopAnchorMode::Hand.next(), DesktopAnchorMode::World);
    }

    #[test]
    fn toolbar_presence_auto_hides_after_idle_and_reveals_on_hover() {
        let mut presence = ToolbarPresence::new();
        presence.on_desktop_opened();

        // Remains visible during initial grace window even when idle.
        let opened = presence.step(false, 1.0);
        assert!(opened.visible);
        assert!(opened.accepts_input);

        // Once grace window expires, slides and fades out smoothly.
        let hidden = presence.step(false, 2.0);
        assert!(!hidden.visible);
        assert!(!hidden.accepts_input);

        // Hovering brings it back quickly.
        let revealed = presence.step(true, TOOLBAR_SHOW_DURATION_S);
        assert!(revealed.visible);
        assert!(revealed.accepts_input);
        assert!((revealed.opacity - 1.0).abs() < 1e-4);
        assert!((revealed.y_drop_m - 0.0).abs() < 1e-4);
    }

    #[test]
    fn toolbar_paints_cleanly_in_every_appearance() {
        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            let state = ToolbarState {
                monitors: vec![(1, "HDMI-A-1".into()), (2, "DP-1".into())],
                active_source: Some(1),
                rotating: true,
                curved: true,
                keyboard_open: true,
                opacity_pct: 75,
                hovered: Some(ToolbarAction::Close),
                appearance,
                language: Language::Spanish,
                ..ToolbarState::default()
            };
            let canvas = paint(&mut fonts, &state);
            assert!(canvas.pixel(640, 64)[3] > 0, "{appearance:?} toolbar empty");
            assert_eq!(
                canvas.pixel(0, 0),
                [0; 4],
                "{appearance:?} corner should stay clear"
            );
        }
    }
}
