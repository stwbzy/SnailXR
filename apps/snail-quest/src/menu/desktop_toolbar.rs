//! Retractable Valve Desktop Toolbar (`OVERLAY_EX_V1`) in the «Rocío» aesthetic:
//! rests retracted as a 5 px iridescent hairline behind the top monitor bezel,
//! glides upward on top-zone hover, and provides monitor chips, hover-only
//! `Anclaje` (`World`/`Head`/`Hand`) and `Pantalla` (`Rotar`/`Bloquear`/`Curvar`)
//! sub-drawers, continuous `Opacidad` pill slider, and a detached `Cerrar (×)` drop.

use snail_ui::motion::{Spring, SpringParams};
use snail_ui::{
    draw_icon, Align, Appearance, Canvas, Color, Fonts, GooField, GooScene, GooShape, GooSprite,
    Gradient, Icon, Language, Point, Rect, TextId, TextStyle, Weight,
};

pub(crate) const TOOLBAR_WIDTH: u32 = 1120;
pub(crate) const TOOLBAR_HEIGHT: u32 = 224;
pub(crate) const TOOLBAR_ATLAS_SIZE: (u32, u32) = (1120, 240);
pub(crate) const TOOLBAR_ASPECT: f32 = TOOLBAR_WIDTH as f32 / TOOLBAR_HEIGHT as f32;

const MAX_VISIBLE_MONITORS: usize = 4;
const RAIL_H: f32 = 84.0;
const RAIL_Y: f32 = 122.0;
const DRAWER_Y: f32 = 18.0;
const DRAWER_H: f32 = 72.0;
const FULL_AW: f32 = 408.0;
const FULL_SW: f32 = 446.0;
const CLOSE_R: f32 = 38.0;
const RETRACT_SHIFT_PX: f32 = 116.0;
const REVEAL_STEPS: u8 = 16;
const DRAWER_STEPS: u8 = 12;
const SETTLED: f32 = 0.004;

const REVEAL_OPEN_SPRING: SpringParams = SpringParams::new(2.20, 0.68);
const REVEAL_CLOSE_SPRING: SpringParams = SpringParams::new(2.55, 0.82);
const DRAWER_SPRING: SpringParams = SpringParams::new(2.35, 0.62);

/// Anchoring mode for the in-VR desktop overlay.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) enum DesktopAnchorMode {
    #[default]
    World,
    Head,
    Hand,
}

impl DesktopAnchorMode {
    pub(crate) const ALL: [Self; 3] = [Self::World, Self::Head, Self::Hand];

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

/// Auto-retract and hover-only drawer timing parameters.
pub(crate) const TOOLBAR_IDLE_HIDE_DELAY_S: f32 = 1.00;
pub(crate) const TOOLBAR_OPEN_GRACE_S: f32 = 2.20;
const DRAWER_LEAVE_GRACE_S: f32 = 0.22;
const TOOLBAR_INPUT_THRESHOLD: f32 = 0.35;

/// Per-frame continuous & quantized animation state for [`ToolbarPresence`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ToolbarPresenceFrame {
    pub reveal: f32,
    pub anchor: f32,
    pub screen: f32,
    pub reveal_step: u8,
    pub anchor_step: u8,
    pub screen_step: u8,
    pub visible: bool,
    pub accepts_input: bool,
}

/// Smooth retractable bezel + two mutually-exclusive hover-only drawer state machine,
/// driven by closed-form springs so the GPU `GooLayer` animates at native 72–120 Hz.
#[derive(Clone, Copy, Debug)]
pub(crate) struct ToolbarPresence {
    reveal: Spring,
    reveal_want: bool,
    idle_s: f32,
    grace_s: f32,
    anchor: Spring,
    anchor_want: bool,
    anchor_leave_s: f32,
    screen: Spring,
    screen_want: bool,
    screen_leave_s: f32,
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
            reveal: Spring::at_rest(REVEAL_OPEN_SPRING, 1.0),
            reveal_want: true,
            idle_s: 0.0,
            grace_s: TOOLBAR_OPEN_GRACE_S,
            anchor: Spring::at_rest(DRAWER_SPRING, 0.0),
            anchor_want: false,
            anchor_leave_s: 0.0,
            screen: Spring::at_rest(DRAWER_SPRING, 0.0),
            screen_want: false,
            screen_leave_s: 0.0,
            reduce_motion: false,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        if reduce_motion {
            self.reveal.snap(if self.reveal_want { 1.0 } else { 0.0 });
            self.anchor.snap(if self.anchor_want { 1.0 } else { 0.0 });
            self.screen.snap(if self.screen_want { 1.0 } else { 0.0 });
        }
    }

    /// Briefly reveals the retractable bar when the in-VR desktop first opens.
    pub(crate) fn on_desktop_opened(&mut self) {
        self.reveal = Spring::at_rest(REVEAL_OPEN_SPRING, 1.0);
        self.reveal_want = true;
        self.idle_s = 0.0;
        self.grace_s = TOOLBAR_OPEN_GRACE_S;
        self.anchor = Spring::at_rest(DRAWER_SPRING, 0.0);
        self.anchor_want = false;
        self.anchor_leave_s = 0.0;
        self.screen = Spring::at_rest(DRAWER_SPRING, 0.0);
        self.screen_want = false;
        self.screen_leave_s = 0.0;
    }

    /// Resets cleanly when the in-VR desktop closes.
    pub(crate) fn reset(&mut self) {
        self.reveal = Spring::at_rest(REVEAL_CLOSE_SPRING, 0.0);
        self.reveal_want = false;
        self.idle_s = 0.0;
        self.grace_s = TOOLBAR_IDLE_HIDE_DELAY_S;
        self.anchor = Spring::at_rest(DRAWER_SPRING, 0.0);
        self.anchor_want = false;
        self.anchor_leave_s = 0.0;
        self.screen = Spring::at_rest(DRAWER_SPRING, 0.0);
        self.screen_want = false;
        self.screen_leave_s = 0.0;
    }

    pub(crate) fn animating(&self, now: f64) -> bool {
        !self.reduce_motion
            && (!self.reveal.is_settled(now, SETTLED)
                || !self.anchor.is_settled(now, SETTLED)
                || !self.screen.is_settled(now, SETTLED))
    }

    fn set_target(spring: &mut Spring, target: f32, params: SpringParams, now: f64, reduce: bool) {
        if reduce {
            spring.params = params;
            spring.snap(target);
        } else {
            spring.set_target(target, now);
            spring.params = params;
        }
    }

    /// Advances retractable rail + hover-only drawers at display time `now`.
    pub(crate) fn step(
        &mut self,
        bar_active: bool,
        anchor_hovered: bool,
        screen_hovered: bool,
        dt: f32,
        now: f64,
    ) -> ToolbarPresenceFrame {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        let keep_open = bar_active || anchor_hovered || screen_hovered;
        if keep_open {
            self.idle_s = 0.0;
            self.grace_s = TOOLBAR_IDLE_HIDE_DELAY_S;
            if !self.reveal_want {
                self.reveal_want = true;
                Self::set_target(
                    &mut self.reveal,
                    1.0,
                    REVEAL_OPEN_SPRING,
                    now,
                    self.reduce_motion,
                );
            }
        } else {
            self.idle_s += dt;
            if self.idle_s >= self.grace_s && self.reveal_want {
                self.reveal_want = false;
                Self::set_target(
                    &mut self.reveal,
                    0.0,
                    REVEAL_CLOSE_SPRING,
                    now,
                    self.reduce_motion,
                );
            }
        }

        let reveal = if self.reduce_motion || self.reveal.is_settled(now, SETTLED) {
            self.reveal.target()
        } else {
            self.reveal.value(now).clamp(0.0, 1.04)
        };
        let accepts_input = reveal >= TOOLBAR_INPUT_THRESHOLD;

        let step_drawer = |spring: &mut Spring,
                           want: &mut bool,
                           leave: &mut f32,
                           active: bool,
                           force_close: bool| {
            let next_want = if !accepts_input || force_close {
                *leave = 0.0;
                false
            } else if active {
                *leave = DRAWER_LEAVE_GRACE_S;
                true
            } else if *leave > 0.0 {
                *leave = (*leave - dt).max(0.0);
                *leave > 0.0
            } else {
                false
            };
            if *want != next_want {
                *want = next_want;
                Self::set_target(
                    spring,
                    if next_want { 1.0 } else { 0.0 },
                    DRAWER_SPRING,
                    now,
                    self.reduce_motion,
                );
            }
        };

        step_drawer(
            &mut self.anchor,
            &mut self.anchor_want,
            &mut self.anchor_leave_s,
            anchor_hovered,
            screen_hovered,
        );
        step_drawer(
            &mut self.screen,
            &mut self.screen_want,
            &mut self.screen_leave_s,
            screen_hovered,
            anchor_hovered,
        );

        let anchor = if self.reduce_motion || self.anchor.is_settled(now, SETTLED) {
            self.anchor.target()
        } else {
            self.anchor.value(now).clamp(0.0, 1.04)
        };
        let screen = if self.reduce_motion || self.screen.is_settled(now, SETTLED) {
            self.screen.target()
        } else {
            self.screen.value(now).clamp(0.0, 1.04)
        };

        ToolbarPresenceFrame {
            reveal,
            anchor,
            screen,
            reveal_step: (reveal.clamp(0.0, 1.0) * f32::from(REVEAL_STEPS)).round() as u8,
            anchor_step: (anchor.clamp(0.0, 1.0) * f32::from(DRAWER_STEPS)).round() as u8,
            screen_step: (screen.clamp(0.0, 1.0) * f32::from(DRAWER_STEPS)).round() as u8,
            visible: true,
            accepts_input,
        }
    }
}

/// Interactive click/drag actions on the retractable Valve toolbar.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToolbarAction {
    SelectMonitor(u32),
    SetAnchor(DesktopAnchorMode),
    ToggleRotate,
    ToggleLock,
    ToggleCurve,
    SetOpacity(u8),
    Close,
}

/// Full hover target classification (including hover-only valve triggers & bridges).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum ToolbarHover {
    Action(ToolbarAction),
    AnchorValve,
    AnchorBridge,
    ScreenValve,
    ScreenBridge,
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
    pub loading: bool,
    pub reveal_step: u8,
    pub anchor_step: u8,
    pub screen_step: u8,
    pub hovered: Option<ToolbarHover>,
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
            loading: false,
            reveal_step: REVEAL_STEPS,
            anchor_step: 0,
            screen_step: 0,
            hovered: None,
            appearance: Appearance::Nacar,
            language: Language::English,
        }
    }
}

impl ToolbarState {
    /// Content-only subset painted into the static GPU toolbar atlas (never varies on animation frames).
    pub(crate) fn atlas_state(&self) -> ToolbarAtlasState {
        ToolbarAtlasState {
            monitors: self.monitors.clone(),
            active_source: self.active_source,
            rotating: self.rotating,
            locked: self.locked,
            curved: self.curved,
            opacity_pct: self.opacity_pct,
            anchor: self.anchor,
            loading: self.loading,
            hovered: self.hovered,
            appearance: self.appearance,
            language: self.language,
        }
    }
}

/// Content-only state painted into [`TOOLBAR_ATLAS_SIZE`] (updated only on content/hover changes).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct ToolbarAtlasState {
    pub monitors: Vec<(u32, String)>,
    pub active_source: Option<u32>,
    pub rotating: bool,
    pub locked: bool,
    pub curved: bool,
    pub opacity_pct: u8,
    pub anchor: DesktopAnchorMode,
    pub loading: bool,
    pub hovered: Option<ToolbarHover>,
    pub appearance: Appearance,
    pub language: Language,
}

impl From<&ToolbarAtlasState> for ToolbarState {
    fn from(s: &ToolbarAtlasState) -> Self {
        Self {
            monitors: s.monitors.clone(),
            active_source: s.active_source,
            rotating: s.rotating,
            locked: s.locked,
            curved: s.curved,
            opacity_pct: s.opacity_pct,
            anchor: s.anchor,
            loading: s.loading,
            reveal_step: REVEAL_STEPS,
            anchor_step: DRAWER_STEPS,
            screen_step: DRAWER_STEPS,
            hovered: s.hovered,
            appearance: s.appearance,
            language: s.language,
        }
    }
}

/// Source sprite rectangles inside [`TOOLBAR_ATLAS_SIZE`] (`1120 × 240`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct ToolbarAtlasLayout {
    pub rail_lens: Rect,
    pub close_disc: Rect,
    pub anchor_drawer: Rect,
    pub screen_drawer: Rect,
    pub hairline: Rect,
}

struct ToolbarGeometry {
    rail: Rect,
    lens: Rect,
    divider: Option<Rect>,
    close_center: Point,
    monitors: Vec<(Rect, u32, usize, bool)>,
    anchor_valve: Rect,
    opacity_slider: Rect,
    screen_valve: Rect,
    anchor_drawer: Rect,
    anchor_neck: (Point, f32),
    anchor_items: [(Rect, DesktopAnchorMode); 3],
    anchor_bridge: Rect,
    screen_drawer: Rect,
    screen_neck: (Point, f32),
    screen_items: [(Rect, ToolbarAction, Icon, TextId, bool); 3],
    screen_bridge: Rect,
}

fn geometry_for(state: &ToolbarState) -> ToolbarGeometry {
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);
    let ao = f32::from(state.anchor_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    let so = f32::from(state.screen_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    geometry_for_floats(state, reveal, ao, so)
}

fn geometry_for_floats(state: &ToolbarState, reveal: f32, ao: f32, so: f32) -> ToolbarGeometry {
    let reveal = reveal.clamp(0.0, 1.04);
    let ao = ao.clamp(0.0, 1.04);
    let so = so.clamp(0.0, 1.04);
    let y_shift = (1.0 - reveal) * RETRACT_SHIFT_PX;
    let rail_y = RAIL_Y + y_shift;
    let cy = rail_y + RAIL_H * 0.5;

    let mon_count = state.monitors.len().min(MAX_VISIBLE_MONITORS);
    let mon_chip_w = 48.0_f32;
    let mon_gap = 8.0_f32;
    let ctrl_gap = 12.0_f32;
    let anchor_w = 164.0_f32;
    let opacity_w = 204.0_f32;
    let screen_w = 216.0_f32;
    let mon_section_w = if mon_count > 0 {
        mon_count as f32 * mon_chip_w + (mon_count - 1) as f32 * mon_gap + 16.0
    } else if state.loading {
        36.0
    } else {
        0.0
    };
    let inner_controls_w = mon_section_w + anchor_w + ctrl_gap + opacity_w + ctrl_gap + screen_w;
    let lens_w = inner_controls_w + 30.0;
    let rail_w = lens_w + 20.0;
    let close_gap = 16.0_f32;
    let total_w = rail_w + close_gap + CLOSE_R * 2.0;
    let start_x = ((TOOLBAR_WIDTH as f32 - total_w) * 0.5).round();

    let rail = Rect::new(start_x, rail_y, rail_w, RAIL_H);
    let lens = rail.inset(10.0);
    let close_center = Point::new(rail.right() + close_gap + CLOSE_R, cy);

    let mut x = lens.x + 15.0;
    let mut monitors = Vec::with_capacity(mon_count);
    for (idx, (id, _)) in state.monitors.iter().take(MAX_VISIBLE_MONITORS).enumerate() {
        let active =
            state.active_source == Some(*id) || (state.active_source.is_none() && idx == 0);
        let rect = Rect::new(x, cy - 24.0, mon_chip_w, 48.0);
        monitors.push((rect, *id, idx + 1, active));
        x = rect.right() + mon_gap;
    }

    let divider = if mon_count > 0 {
        let d = Rect::new(x - mon_gap + 7.5, cy - 16.0, 1.5, 32.0);
        x = d.right() + 7.0;
        Some(d)
    } else if state.loading {
        x += 36.0;
        None
    } else {
        None
    };

    let anchor_valve = Rect::new(x, cy - 24.0, anchor_w, 48.0);
    let opacity_slider = Rect::new(anchor_valve.right() + ctrl_gap, cy - 24.0, opacity_w, 48.0);
    let screen_valve = Rect::new(opacity_slider.right() + ctrl_gap, cy - 24.0, screen_w, 48.0);

    // Hover-only Drawer 1: Anclaje (World / Head / Hand)
    let full_aw = FULL_AW;
    let full_ax = (anchor_valve.center().x - full_aw * 0.5)
        .clamp(24.0, TOOLBAR_WIDTH as f32 - 24.0 - full_aw);
    let aw = 76.0 + (full_aw - 76.0) * ao;
    let ah = 24.0 + (DRAWER_H - 24.0) * ao;
    let target_acx = full_ax + full_aw * 0.5;
    let acx = anchor_valve.center().x + (target_acx - anchor_valve.center().x) * ao;
    let ay = (rail_y + 18.0) + (DRAWER_Y + y_shift - (rail_y + 18.0)) * ao;
    let anchor_drawer = Rect::new(acx - aw * 0.5, ay, aw, ah);
    let anchor_neck = (Point::new(anchor_valve.center().x, rail_y - 8.0), 16.0 * ao);

    let mut ax = acx - full_aw * 0.5 + 14.0;
    let a_item_y = anchor_drawer.y + (anchor_drawer.h - 44.0) * 0.5;
    let mut a_rects = [Rect::default(); 3];
    for (i, w) in [122.0_f32, 122.0, 124.0].into_iter().enumerate() {
        a_rects[i] = Rect::new(ax, a_item_y, w, 44.0);
        ax += w + 6.0;
    }
    let anchor_items = [
        (a_rects[0], DesktopAnchorMode::World),
        (a_rects[1], DesktopAnchorMode::Head),
        (a_rects[2], DesktopAnchorMode::Hand),
    ];
    let bx1 = anchor_valve.x.max(anchor_drawer.x) - 10.0;
    let bx2 = anchor_valve.right().min(anchor_drawer.right()) + 10.0;
    let anchor_bridge = Rect::new(
        bx1,
        anchor_drawer.bottom() - 8.0,
        (bx2 - bx1).max(anchor_valve.w),
        (anchor_valve.y + 10.0) - (anchor_drawer.bottom() - 8.0),
    );

    // Hover-only Drawer 2: Pantalla (Rotar / Bloquear / Curvar)
    let full_sw = FULL_SW;
    let full_sx = (screen_valve.center().x - full_sw * 0.5)
        .clamp(24.0, TOOLBAR_WIDTH as f32 - 24.0 - full_sw);
    let sw = 76.0 + (full_sw - 76.0) * so;
    let sh = 24.0 + (DRAWER_H - 24.0) * so;
    let target_scx = full_sx + full_sw * 0.5;
    let scx = screen_valve.center().x + (target_scx - screen_valve.center().x) * so;
    let sy = (rail_y + 18.0) + (DRAWER_Y + y_shift - (rail_y + 18.0)) * so;
    let screen_drawer = Rect::new(scx - sw * 0.5, sy, sw, sh);
    let screen_neck = (Point::new(screen_valve.center().x, rail_y - 8.0), 16.0 * so);

    let mut sx = scx - full_sw * 0.5 + 14.0;
    let s_item_y = screen_drawer.y + (screen_drawer.h - 44.0) * 0.5;
    let mut s_rects = [Rect::default(); 3];
    for (i, w) in [124.0_f32, 150.0, 132.0].into_iter().enumerate() {
        s_rects[i] = Rect::new(sx, s_item_y, w, 44.0);
        sx += w + 6.0;
    }
    let screen_items = [
        (
            s_rects[0],
            ToolbarAction::ToggleRotate,
            Icon::Rotate,
            TextId::ToolbarRotate,
            state.rotating,
        ),
        (
            s_rects[1],
            ToolbarAction::ToggleLock,
            if state.locked {
                Icon::Lock
            } else {
                Icon::Unlock
            },
            TextId::ToolbarLock,
            state.locked,
        ),
        (
            s_rects[2],
            ToolbarAction::ToggleCurve,
            Icon::Curve,
            TextId::ToolbarCurve,
            state.curved,
        ),
    ];
    let sx1 = screen_valve.x.max(screen_drawer.x) - 10.0;
    let sx2 = screen_valve.right().min(screen_drawer.right()) + 10.0;
    let screen_bridge = Rect::new(
        sx1,
        screen_drawer.bottom() - 8.0,
        (sx2 - sx1).max(screen_valve.w),
        (screen_valve.y + 10.0) - (screen_drawer.bottom() - 8.0),
    );

    ToolbarGeometry {
        rail,
        lens,
        divider,
        close_center,
        monitors,
        anchor_valve,
        opacity_slider,
        screen_valve,
        anchor_drawer,
        anchor_neck,
        anchor_items,
        anchor_bridge,
        screen_drawer,
        screen_neck,
        screen_items,
        screen_bridge,
    }
}

pub(crate) fn opacity_from_x_frame(
    state: &ToolbarState,
    frame: ToolbarPresenceFrame,
    x: f32,
) -> u8 {
    opacity_from_x_floats(state, frame.reveal, frame.anchor, frame.screen, x)
}

fn opacity_from_x_floats(state: &ToolbarState, reveal: f32, ao: f32, so: f32, x: f32) -> u8 {
    let slider = geometry_for_floats(state, reveal, ao, so).opacity_slider;
    let t = ((x - slider.x) / slider.w.max(1.0)).clamp(0.0, 1.0);
    let raw = 25.0 + t * 75.0;
    ((raw / 5.0).round() * 5.0).clamp(25.0, 100.0) as u8
}

/// Whether `(x, y)` lies over any visible part of the active toolbar (rail,
/// close drop, or an open drawer + its hover bridge) so empty sky does not
/// swallow clicks onto the desktop behind it.
#[cfg(test)]
pub(crate) fn pointer_hits_surface(state: &ToolbarState, x: f32, y: f32) -> bool {
    if state.reveal_step == 0 {
        return false;
    }
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);
    let ao = f32::from(state.anchor_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    let so = f32::from(state.screen_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    pointer_hits_surface_floats(state, reveal, ao, so, x, y)
}

pub(crate) fn pointer_hits_surface_frame(
    state: &ToolbarState,
    frame: ToolbarPresenceFrame,
    x: f32,
    y: f32,
) -> bool {
    if !frame.accepts_input {
        return false;
    }
    pointer_hits_surface_floats(state, frame.reveal, frame.anchor, frame.screen, x, y)
}

fn pointer_hits_surface_floats(
    state: &ToolbarState,
    reveal: f32,
    ao: f32,
    so: f32,
    x: f32,
    y: f32,
) -> bool {
    if reveal < TOOLBAR_INPUT_THRESHOLD {
        return false;
    }
    let pt = Point::new(x, y);
    let g = geometry_for_floats(state, reveal, ao, so);
    if g.rail.contains(pt)
        || (pt.x - g.close_center.x).hypot(pt.y - g.close_center.y) <= CLOSE_R + 4.0
    {
        return true;
    }
    if ao >= 0.30 && (g.anchor_drawer.contains(pt) || g.anchor_bridge.contains(pt)) {
        return true;
    }
    if so >= 0.30 && (g.screen_drawer.contains(pt) || g.screen_bridge.contains(pt)) {
        return true;
    }
    false
}

/// Hit-tests `(x, y)` in `[0..TOOLBAR_WIDTH, 0..TOOLBAR_HEIGHT]` pixels.
#[cfg(test)]
pub(crate) fn hit_test(state: &ToolbarState, x: f32, y: f32) -> Option<ToolbarHover> {
    if state.reveal_step == 0 {
        return None;
    }
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);
    let ao = f32::from(state.anchor_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    let so = f32::from(state.screen_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    hit_test_floats(state, reveal, ao, so, x, y)
}

pub(crate) fn hit_test_frame(
    state: &ToolbarState,
    frame: ToolbarPresenceFrame,
    x: f32,
    y: f32,
) -> Option<ToolbarHover> {
    if !frame.accepts_input {
        return None;
    }
    hit_test_floats(state, frame.reveal, frame.anchor, frame.screen, x, y)
}

fn hit_test_floats(
    state: &ToolbarState,
    reveal: f32,
    ao: f32,
    so: f32,
    x: f32,
    y: f32,
) -> Option<ToolbarHover> {
    if reveal < TOOLBAR_INPUT_THRESHOLD {
        return None;
    }
    let pt = Point::new(x, y);
    let g = geometry_for_floats(state, reveal, ao, so);

    // Open Drawer 1 (`Anclaje`) options + bridge corridor.
    if ao >= 0.30 {
        if g.anchor_drawer.contains(pt) {
            for (rect, mode) in g.anchor_items {
                if rect.contains(pt) {
                    return Some(ToolbarHover::Action(ToolbarAction::SetAnchor(mode)));
                }
            }
            return Some(ToolbarHover::AnchorBridge);
        }
        if g.anchor_bridge.contains(pt) {
            return Some(ToolbarHover::AnchorBridge);
        }
    }

    // Open Drawer 2 (`Pantalla`) options + bridge corridor.
    if so >= 0.30 {
        if g.screen_drawer.contains(pt) {
            for (rect, action, _, _, _) in g.screen_items {
                if rect.contains(pt) {
                    return Some(ToolbarHover::Action(action));
                }
            }
            return Some(ToolbarHover::ScreenBridge);
        }
        if g.screen_bridge.contains(pt) {
            return Some(ToolbarHover::ScreenBridge);
        }
    }

    // Detached Close drop.
    if (pt.x - g.close_center.x).hypot(pt.y - g.close_center.y) <= CLOSE_R {
        return Some(ToolbarHover::Action(ToolbarAction::Close));
    }

    // Main Valve Rail controls.
    for (rect, id, _, _) in g.monitors {
        if rect.contains(pt) {
            return Some(ToolbarHover::Action(ToolbarAction::SelectMonitor(id)));
        }
    }
    if g.anchor_valve.contains(pt) {
        return Some(ToolbarHover::AnchorValve);
    }
    if g.opacity_slider.contains(pt) {
        return Some(ToolbarHover::Action(ToolbarAction::SetOpacity(
            opacity_from_x_floats(state, reveal, ao, so, x),
        )));
    }
    if g.screen_valve.contains(pt) {
        return Some(ToolbarHover::ScreenValve);
    }

    None
}

/// Paints the static sprites (`1120 × 240`), builds the GPU [`GooScene`],
/// and provides the fast CPU fallback [`paint`].
fn fill_clipped_progress(canvas: &mut Canvas, rect: Rect, radius: f32, fill_w: f32, color: Color) {
    if fill_w <= 0.5 || rect.is_empty() {
        return;
    }
    let clip_rect = Rect::new(rect.x, rect.y, fill_w.clamp(0.0, rect.w), rect.h);
    let prev = canvas.set_clip(clip_rect.intersect(canvas.clip()));
    canvas.fill_rounded_rect(rect, radius, color);
    canvas.set_clip(prev);
}

#[allow(clippy::too_many_arguments)]
fn paint_rail_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    lens: Rect,
    divider: Option<Rect>,
    monitors: &[(Rect, u32, usize, bool)],
    anchor_valve: Rect,
    opacity_slider: Rect,
    screen_valve: Rect,
    ao_open: bool,
    so_open: bool,
) {
    let theme = state.appearance.theme();
    let plate = state.appearance.lens_plate();
    canvas.fill_rounded_rect(lens, lens.h * 0.5, plate);
    canvas.stroke_rounded_rect(lens, lens.h * 0.5, 1.5, theme.liquid_rim.with_alpha(95));

    if let Some(div) = divider {
        canvas.fill_rounded_rect(div, 0.75, theme.border.with_alpha(115));
    }

    for (rect, id, num, active) in monitors {
        let hovered =
            state.hovered == Some(ToolbarHover::Action(ToolbarAction::SelectMonitor(*id)));
        let radius = rect.h * 0.5;
        let bg = if *active {
            theme.accent
        } else if hovered {
            theme.surface_active
        } else {
            theme.surface_hover
        };
        canvas.fill_rounded_rect(*rect, radius, bg);
        if hovered && !*active {
            canvas.stroke_rounded_rect(*rect, radius, 1.8, theme.accent);
        }
        let fg = if *active { theme.on_accent } else { theme.text };
        let label = format!("{num}");
        fonts.draw_in(
            canvas,
            TextStyle::new(20.0, Weight::Bold, fg).tabular(),
            *rect,
            Align::Center,
            &label,
        );
    }

    if state.loading && monitors.is_empty() {
        canvas.fill_circle(
            Point::new(lens.x + 24.0, lens.center().y),
            7.0,
            theme.accent,
        );
    }

    // Valve 1: Anclaje
    {
        let r = anchor_valve;
        let rad = r.h * 0.5;
        let active_hover = matches!(
            state.hovered,
            Some(ToolbarHover::AnchorValve | ToolbarHover::AnchorBridge)
        ) || ao_open;
        canvas.fill_rounded_rect(
            r,
            rad,
            if active_hover {
                theme.surface_active
            } else {
                theme.surface_hover
            },
        );
        if active_hover {
            canvas.stroke_rounded_rect(r, rad, 1.8, theme.accent);
        }
        draw_icon(
            canvas,
            state.anchor.icon(),
            Point::new(r.x + 28.0, r.center().y),
            24.0,
            theme.accent_ink,
        );
        let style = TextStyle::new(18.0, Weight::Bold, theme.text);
        let text = state.anchor.label_id().text(state.language);
        let text_rect = Rect::new(r.x + 48.0, r.y, r.w - 60.0, r.h);
        let fit = fonts.ellipsize(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }

    // Center: Continuous Opacity pill slider
    {
        let r = opacity_slider;
        let rad = r.h * 0.5;
        let hovered = matches!(
            state.hovered,
            Some(ToolbarHover::Action(ToolbarAction::SetOpacity(_)))
        );
        let pct = state.opacity_pct.clamp(25, 100);
        let frac = f32::from(pct - 25) / 75.0;
        canvas.fill_rounded_rect(r, rad, theme.surface_hover);
        fill_clipped_progress(canvas, r, rad, r.w * frac, theme.accent.with_alpha(95));
        if hovered {
            canvas.stroke_rounded_rect(r, rad, 1.8, theme.accent);
        }
        let label = format!("Op {pct}%");
        fonts.draw_in(
            canvas,
            TextStyle::new(17.5, Weight::Bold, theme.text).tabular(),
            r,
            Align::Center,
            &label,
        );
    }

    // Valve 2: Pantalla + 3 status dots
    {
        let r = screen_valve;
        let rad = r.h * 0.5;
        let any_on = state.rotating || state.locked || state.curved;
        let active_hover = matches!(
            state.hovered,
            Some(ToolbarHover::ScreenValve | ToolbarHover::ScreenBridge)
        ) || so_open;
        canvas.fill_rounded_rect(
            r,
            rad,
            if active_hover {
                theme.surface_active
            } else {
                theme.surface_hover
            },
        );
        if active_hover || any_on {
            canvas.stroke_rounded_rect(r, rad, 1.8, theme.accent);
        }
        draw_icon(
            canvas,
            Icon::Sliders,
            Point::new(r.x + 26.0, r.center().y),
            22.0,
            theme.accent_ink,
        );
        let style = TextStyle::new(17.5, Weight::Bold, theme.text);
        let text = TextId::ToolbarScreen.text(state.language);
        let text_rect = Rect::new(r.x + 42.0, r.y, 102.0, r.h);
        let fit = fonts.ellipsize(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);

        let dots_x0 = r.right() - 56.0;
        for (i, on) in [state.rotating, state.locked, state.curved]
            .into_iter()
            .enumerate()
        {
            let col = if on {
                theme.accent
            } else {
                theme.text_dim.with_alpha(150)
            };
            canvas.fill_circle(
                Point::new(dots_x0 + i as f32 * 16.0, r.center().y),
                5.0,
                col,
            );
        }
    }
}

fn paint_close_disc(canvas: &mut Canvas, state: &ToolbarState, center: Point) {
    let theme = state.appearance.theme();
    let plate = state.appearance.lens_plate();
    let hovered = state.hovered == Some(ToolbarHover::Action(ToolbarAction::Close));
    let r = CLOSE_R - 9.0;
    if hovered {
        canvas.fill_circle(center, r, theme.danger);
        draw_icon(canvas, Icon::Close, center, 26.0, theme.on_danger);
    } else {
        canvas.fill_circle(center, r, plate);
        draw_icon(canvas, Icon::Close, center, 26.0, theme.danger);
    }
}

fn paint_anchor_drawer_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    a_plate: Rect,
    items: &[(Rect, DesktopAnchorMode); 3],
) {
    let theme = state.appearance.theme();
    let plate = state.appearance.lens_plate();
    canvas.fill_rounded_rect(a_plate, a_plate.h * 0.5, plate);
    canvas.stroke_rounded_rect(
        a_plate,
        a_plate.h * 0.5,
        1.5,
        theme.liquid_rim.with_alpha(95),
    );
    let prev_clip = canvas.set_clip(a_plate.intersect(canvas.clip()));
    for (rect, mode) in items {
        let on = state.anchor == *mode;
        let hovered = state.hovered == Some(ToolbarHover::Action(ToolbarAction::SetAnchor(*mode)));
        let rad = rect.h * 0.5;
        let bg = if on {
            theme.accent
        } else if hovered {
            theme.surface_active
        } else {
            theme.surface_hover
        };
        canvas.fill_rounded_rect(*rect, rad, bg);
        if hovered && !on {
            canvas.stroke_rounded_rect(*rect, rad, 1.8, theme.accent);
        }
        let ic_fg = if on {
            theme.on_accent
        } else {
            theme.icon_on_lens
        };
        let txt_fg = if on { theme.on_accent } else { theme.text };
        draw_icon(
            canvas,
            mode.icon(),
            Point::new(rect.x + 24.0, rect.center().y),
            21.0,
            ic_fg,
        );
        let style = TextStyle::new(16.0, Weight::Bold, txt_fg);
        let text = mode.label_id().text(state.language);
        let text_rect = Rect::new(rect.x + 40.0, rect.y, rect.w - 48.0, rect.h);
        let fit = fonts.ellipsize(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }
    canvas.set_clip(prev_clip);
}

fn paint_screen_drawer_contents(
    canvas: &mut Canvas,
    fonts: &mut Fonts,
    state: &ToolbarState,
    s_plate: Rect,
    items: &[(Rect, ToolbarAction, Icon, TextId, bool); 3],
) {
    let theme = state.appearance.theme();
    let plate = state.appearance.lens_plate();
    canvas.fill_rounded_rect(s_plate, s_plate.h * 0.5, plate);
    canvas.stroke_rounded_rect(
        s_plate,
        s_plate.h * 0.5,
        1.5,
        theme.liquid_rim.with_alpha(95),
    );
    let prev_clip = canvas.set_clip(s_plate.intersect(canvas.clip()));
    for (rect, action, icon, label_id, on) in items {
        let hovered = state.hovered == Some(ToolbarHover::Action(*action));
        let rad = rect.h * 0.5;
        let bg = if *on {
            theme.accent
        } else if hovered {
            theme.surface_active
        } else {
            theme.surface_hover
        };
        canvas.fill_rounded_rect(*rect, rad, bg);
        if hovered && !*on {
            canvas.stroke_rounded_rect(*rect, rad, 1.8, theme.accent);
        }
        let ic_fg = if *on {
            theme.on_accent
        } else {
            theme.icon_on_lens
        };
        let txt_fg = if *on { theme.on_accent } else { theme.text };
        draw_icon(
            canvas,
            *icon,
            Point::new(rect.x + 24.0, rect.center().y),
            20.0,
            ic_fg,
        );
        let style = TextStyle::new(16.0, Weight::Bold, txt_fg);
        let text = label_id.text(state.language);
        let text_rect = Rect::new(rect.x + 40.0, rect.y, rect.w - 48.0, rect.h);
        let fit = fonts.ellipsize(style, text, text_rect.w);
        fonts.draw_in(canvas, style, text_rect, Align::Center, &fit);
    }
    canvas.set_clip(prev_clip);
}

/// Paints the static sprite atlas (`1120 × 240`) for the GPU `GOO_TOOLBAR` layer.
pub(crate) fn paint_atlas(
    fonts: &mut Fonts,
    atlas_state: &ToolbarAtlasState,
) -> (Canvas, ToolbarAtlasLayout) {
    let state = ToolbarState::from(atlas_state);
    let g = geometry_for_floats(&state, 1.0, 1.0, 1.0);
    let mut canvas = Canvas::new(TOOLBAR_ATLAS_SIZE.0, TOOLBAR_ATLAS_SIZE.1);

    let shift_rect = |r: Rect, dx: f32, dy: f32| Rect::new(r.x + dx, r.y + dy, r.w, r.h);
    let r_dx = 2.0 - g.lens.x;
    let r_dy = 2.0 - g.lens.y;
    let a_lens = shift_rect(g.lens, r_dx, r_dy);
    let a_div = g.divider.map(|d| shift_rect(d, r_dx, r_dy));
    let a_mons: Vec<(Rect, u32, usize, bool)> = g
        .monitors
        .iter()
        .map(|(r, id, n, on)| (shift_rect(*r, r_dx, r_dy), *id, *n, *on))
        .collect();
    let ao_open = matches!(
        state.hovered,
        Some(
            ToolbarHover::AnchorValve
                | ToolbarHover::AnchorBridge
                | ToolbarHover::Action(ToolbarAction::SetAnchor(_))
        )
    );
    let so_open = matches!(
        state.hovered,
        Some(
            ToolbarHover::ScreenValve
                | ToolbarHover::ScreenBridge
                | ToolbarHover::Action(
                    ToolbarAction::ToggleRotate
                        | ToolbarAction::ToggleLock
                        | ToolbarAction::ToggleCurve
                )
        )
    );
    paint_rail_contents(
        &mut canvas,
        fonts,
        &state,
        a_lens,
        a_div,
        &a_mons,
        shift_rect(g.anchor_valve, r_dx, r_dy),
        shift_rect(g.opacity_slider, r_dx, r_dy),
        shift_rect(g.screen_valve, r_dx, r_dy),
        ao_open,
        so_open,
    );
    let rail_lens_sprite = Rect::new(0.0, 0.0, a_lens.w + 4.0, a_lens.h + 4.0);

    let close_c = Point::new(1074.0, 32.0);
    paint_close_disc(&mut canvas, &state, close_c);
    let close_disc_sprite = Rect::new(1042.0, 0.0, 64.0, 64.0);

    let a_plate_orig = g.anchor_drawer.inset(8.0);
    let adx = 2.0 - a_plate_orig.x;
    let ady = 78.0 - a_plate_orig.y;
    let a_plate = shift_rect(a_plate_orig, adx, ady);
    let a_items = g.anchor_items.map(|(r, m)| (shift_rect(r, adx, ady), m));
    paint_anchor_drawer_contents(&mut canvas, fonts, &state, a_plate, &a_items);
    let anchor_sprite = Rect::new(0.0, 76.0, a_plate.w + 4.0, a_plate.h + 4.0);

    let s_plate_orig = g.screen_drawer.inset(8.0);
    let sdx = 2.0 - s_plate_orig.x;
    let sdy = 146.0 - s_plate_orig.y;
    let s_plate = shift_rect(s_plate_orig, sdx, sdy);
    let s_items = g
        .screen_items
        .map(|(r, a, ic, t, on)| (shift_rect(r, sdx, sdy), a, ic, t, on));
    paint_screen_drawer_contents(&mut canvas, fonts, &state, s_plate, &s_items);
    let screen_sprite = Rect::new(0.0, 144.0, s_plate.w + 4.0, s_plate.h + 4.0);

    let liquid = state.appearance.liquid();
    let hairline_r = Rect::new(2.0, 216.0, 896.0, 5.0);
    let hairline_paint = Gradient::linear(
        Point::new(hairline_r.x, hairline_r.y),
        Point::new(hairline_r.right(), hairline_r.y),
        &liquid.rim,
    );
    canvas.fill_rounded_rect_paint(hairline_r, 2.5, hairline_paint);
    let hairline_sprite = Rect::new(0.0, 214.0, 900.0, 9.0);

    (
        canvas,
        ToolbarAtlasLayout {
            rail_lens: rail_lens_sprite,
            close_disc: close_disc_sprite,
            anchor_drawer: anchor_sprite,
            screen_drawer: screen_sprite,
            hairline: hairline_sprite,
        },
    )
}

/// Builds the 72–120 FPS GPU `GooScene` for `GOO_TOOLBAR` from continuous spring progress.
pub(crate) fn scene(
    state: &ToolbarState,
    layout: &ToolbarAtlasLayout,
    frame: ToolbarPresenceFrame,
) -> GooScene {
    let r = frame.reveal.clamp(0.0, 1.04);
    let ao = frame.anchor.clamp(0.0, 1.04);
    let so = frame.screen.clamp(0.0, 1.04);
    let liquid = state.appearance.liquid();
    let mut field = GooField::new(14.0);

    let g = geometry_for_floats(state, r, ao, so);
    if r > 0.01 {
        field.push(GooShape::rounded_rect(g.rail, RAIL_H * 0.5));
        field.push(GooShape::circle(
            g.close_center,
            CLOSE_R * r.clamp(0.0, 1.04),
        ));
        if ao > 0.04 {
            field.push(GooShape::circle(g.anchor_neck.0, g.anchor_neck.1));
            field.push(GooShape::rounded_rect(
                g.anchor_drawer,
                (g.anchor_drawer.h * 0.5).max(8.0),
            ));
        }
        if so > 0.04 {
            field.push(GooShape::circle(g.screen_neck.0, g.screen_neck.1));
            field.push(GooShape::rounded_rect(
                g.screen_drawer,
                (g.screen_drawer.h * 0.5).max(8.0),
            ));
        }
    }

    let mut scene = GooScene::new(field, liquid);
    let hairline_op = (1.0 - r * 0.72).clamp(0.22, 1.0);
    scene.push_sprite(
        GooSprite::new(
            layout.hairline,
            Point::new(560.0, TOOLBAR_HEIGHT as f32 - 4.5),
        )
        .with_opacity(hairline_op),
    );
    if r > 0.01 {
        let rail_op = (r / 0.22).clamp(0.0, 1.0);
        scene.push_sprite(GooSprite::new(layout.rail_lens, g.lens.center()).with_opacity(rail_op));
        let close_sc = r.clamp(0.05, 1.04);
        scene.push_sprite(
            GooSprite::new(layout.close_disc, g.close_center)
                .sized(
                    layout.close_disc.w * close_sc,
                    layout.close_disc.h * close_sc,
                )
                .with_opacity(rail_op),
        );
        if ao > 0.06 {
            let a_op = ((ao - 0.12) / 0.45).clamp(0.0, 1.0) * rail_op;
            if a_op > 0.01 {
                let a_plate = g.anchor_drawer.inset(8.0);
                let sx = (a_plate.w / (FULL_AW - 16.0)).clamp(0.15, 1.04);
                let sy = (a_plate.h / (DRAWER_H - 16.0)).clamp(0.15, 1.04);
                scene.push_sprite(
                    GooSprite::new(layout.anchor_drawer, g.anchor_drawer.center())
                        .sized(layout.anchor_drawer.w * sx, layout.anchor_drawer.h * sy)
                        .with_opacity(a_op),
                );
            }
        }
        if so > 0.06 {
            let s_op = ((so - 0.12) / 0.45).clamp(0.0, 1.0) * rail_op;
            if s_op > 0.01 {
                let s_plate = g.screen_drawer.inset(8.0);
                let sx = (s_plate.w / (FULL_SW - 16.0)).clamp(0.15, 1.04);
                let sy = (s_plate.h / (DRAWER_H - 16.0)).clamp(0.15, 1.04);
                scene.push_sprite(
                    GooSprite::new(layout.screen_drawer, g.screen_drawer.center())
                        .sized(layout.screen_drawer.w * sx, layout.screen_drawer.h * sy)
                        .with_opacity(s_op),
                );
            }
        }
    }
    scene
}

/// CPU fallback painter (used only when OpenXR compute `GooLayer` is unavailable).
pub(crate) fn paint(fonts: &mut Fonts, state: &ToolbarState) -> Canvas {
    let mut canvas = Canvas::new(TOOLBAR_WIDTH, TOOLBAR_HEIGHT);
    let theme = state.appearance.theme();
    let liquid = state.appearance.liquid();
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);

    // Resting 5 px iridescent hairline along the top monitor bezel.
    let hairline = Rect::new(112.0, TOOLBAR_HEIGHT as f32 - 7.0, 896.0, 5.0);
    let hairline_alpha = ((1.0 - reveal * 0.72).clamp(0.18, 1.0) * 255.0).round() as u8;
    let hairline_paint = Gradient::linear(
        Point::new(hairline.x, hairline.y),
        Point::new(hairline.right(), hairline.y),
        &liquid.rim.map(|c| c.with_alpha(hairline_alpha)),
    );
    canvas.fill_rounded_rect_paint(hairline, 2.5, hairline_paint);

    if state.reveal_step == 0 {
        return canvas;
    }

    let g = geometry_for(state);
    let ao = f32::from(state.anchor_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);
    let so = f32::from(state.screen_step.min(DRAWER_STEPS)) / f32::from(DRAWER_STEPS);

    super::rocio::paint_liquid(&mut canvas, &theme, g.rail, RAIL_H * 0.5);
    let close_shell = Rect::new(
        g.close_center.x - CLOSE_R,
        g.close_center.y - CLOSE_R,
        CLOSE_R * 2.0,
        CLOSE_R * 2.0,
    );
    super::rocio::paint_liquid(&mut canvas, &theme, close_shell, CLOSE_R);
    if ao > 0.04 {
        super::rocio::paint_liquid(
            &mut canvas,
            &theme,
            g.anchor_drawer,
            (g.anchor_drawer.h * 0.5).max(8.0),
        );
    }
    if so > 0.04 {
        super::rocio::paint_liquid(
            &mut canvas,
            &theme,
            g.screen_drawer,
            (g.screen_drawer.h * 0.5).max(8.0),
        );
    }

    paint_rail_contents(
        &mut canvas,
        fonts,
        state,
        g.lens,
        g.divider,
        &g.monitors,
        g.anchor_valve,
        g.opacity_slider,
        g.screen_valve,
        state.anchor_step >= 4,
        state.screen_step >= 4,
    );
    paint_close_disc(&mut canvas, state, g.close_center);
    if state.anchor_step >= 4 && ((ao - 0.25) / 0.65).clamp(0.0, 1.0) > 0.05 {
        paint_anchor_drawer_contents(
            &mut canvas,
            fonts,
            state,
            g.anchor_drawer.inset(8.0),
            &g.anchor_items,
        );
    }
    if state.screen_step >= 4 && ((so - 0.25) / 0.65).clamp(0.0, 1.0) > 0.05 {
        paint_screen_drawer_contents(
            &mut canvas,
            fonts,
            state,
            g.screen_drawer.inset(8.0),
            &g.screen_items,
        );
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
    fn hit_test_covers_monitors_valves_opacity_and_hover_only_drawers() {
        let mut state = sample_state();
        let g = geometry_for(&state);

        // Monitor chips
        assert_eq!(
            hit_test(
                &state,
                g.monitors[0].0.center().x,
                g.monitors[0].0.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::SelectMonitor(1)))
        );
        assert_eq!(
            hit_test(
                &state,
                g.monitors[1].0.center().x,
                g.monitors[1].0.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::SelectMonitor(2)))
        );

        // Hover-only valves
        assert_eq!(
            hit_test(&state, g.anchor_valve.center().x, g.anchor_valve.center().y),
            Some(ToolbarHover::AnchorValve)
        );
        assert_eq!(
            hit_test(&state, g.screen_valve.center().x, g.screen_valve.center().y),
            Some(ToolbarHover::ScreenValve)
        );

        // Close button
        assert_eq!(
            hit_test(&state, g.close_center.x, g.close_center.y),
            Some(ToolbarHover::Action(ToolbarAction::Close))
        );

        // Opacity slider left -> 25%, right -> 100%
        assert_eq!(
            hit_test(
                &state,
                g.opacity_slider.x + 1.0,
                g.opacity_slider.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::SetOpacity(25)))
        );
        assert_eq!(
            hit_test(
                &state,
                g.opacity_slider.right() - 1.0,
                g.opacity_slider.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::SetOpacity(100)))
        );

        // Open Anclaje drawer exposes World / Head / Hand + hover bridge
        state.anchor_step = DRAWER_STEPS;
        let g_open = geometry_for(&state);
        for (i, mode) in DesktopAnchorMode::ALL.into_iter().enumerate() {
            assert_eq!(
                hit_test(
                    &state,
                    g_open.anchor_items[i].0.center().x,
                    g_open.anchor_items[i].0.center().y
                ),
                Some(ToolbarHover::Action(ToolbarAction::SetAnchor(mode)))
            );
        }
        assert!(pointer_hits_surface(
            &state,
            g_open.anchor_bridge.center().x,
            g_open.anchor_bridge.center().y
        ));

        // Open Pantalla drawer exposes Rotar / Bloquear / Curvar
        state.anchor_step = 0;
        state.screen_step = DRAWER_STEPS;
        let g_scr = geometry_for(&state);
        assert_eq!(
            hit_test(
                &state,
                g_scr.screen_items[0].0.center().x,
                g_scr.screen_items[0].0.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::ToggleRotate))
        );
        assert_eq!(
            hit_test(
                &state,
                g_scr.screen_items[1].0.center().x,
                g_scr.screen_items[1].0.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::ToggleLock))
        );
        assert_eq!(
            hit_test(
                &state,
                g_scr.screen_items[2].0.center().x,
                g_scr.screen_items[2].0.center().y
            ),
            Some(ToolbarHover::Action(ToolbarAction::ToggleCurve))
        );

        // Retracted hairline only: no hit targets and sky does not swallow clicks
        state.reveal_step = 0;
        state.screen_step = 0;
        assert_eq!(hit_test(&state, 560.0, 219.0), None);
        assert!(!pointer_hits_surface(&state, 560.0, 219.0));
    }

    #[test]
    fn retractable_toolbar_and_hover_only_drawers_respect_grace_and_mutual_exclusion() {
        let mut presence = ToolbarPresence::new();
        presence.on_desktop_opened();
        let mut now = 1.0;

        // Remains open during initial grace window even when idle.
        now += 1.0;
        let opened = presence.step(false, false, false, 1.0, now);
        assert!(opened.visible);
        assert!(opened.accepts_input);
        assert_eq!(opened.reveal_step, REVEAL_STEPS);

        // Once grace window expires, retracts to resting hairline (`reveal == 0`).
        now += 2.0;
        let _ = presence.step(false, false, false, 2.0, now);
        now += 1.0;
        let retracted = presence.step(false, false, false, 1.0, now);
        assert!(retracted.visible, "hairline stays visible");
        assert!(!retracted.accepts_input);
        assert_eq!(retracted.reveal_step, 0);

        // Top-zone hover glides bar open again smoothly.
        now += 0.01;
        let _ = presence.step(true, false, false, 0.01, now);
        now += 0.6;
        let revealed = presence.step(true, false, false, 0.6, now);
        assert!(revealed.accepts_input);
        assert_eq!(revealed.reveal_step, REVEAL_STEPS);

        // Hovering Anclaje opens Anchor drawer smoothly while Screen stays closed.
        now += 0.01;
        let _ = presence.step(true, true, false, 0.01, now);
        now += 0.6;
        let anc = presence.step(true, true, false, 0.6, now);
        assert_eq!(anc.anchor_step, DRAWER_STEPS);
        assert_eq!(anc.screen_step, 0);

        // Leaving keeps Anchor drawer open during 220 ms grace window, then closes it.
        now += 0.10;
        let grace = presence.step(true, false, false, 0.10, now);
        assert_eq!(grace.anchor_step, DRAWER_STEPS);
        now += 0.25;
        let _ = presence.step(true, false, false, 0.25, now);
        now += 0.6;
        let closed = presence.step(true, false, false, 0.6, now);
        assert_eq!(closed.anchor_step, 0);

        // Hovering Pantalla while Anchor was open closes Anchor immediately.
        now += 0.01;
        let _ = presence.step(true, true, false, 0.01, now);
        now += 0.5;
        let _ = presence.step(true, true, false, 0.5, now);
        now += 0.01;
        let _ = presence.step(true, false, true, 0.01, now);
        now += 0.6;
        let switched = presence.step(true, false, true, 0.6, now);
        assert_eq!(switched.screen_step, DRAWER_STEPS);
        assert_eq!(switched.anchor_step, 0);
    }

    #[test]
    fn gpu_scene_renders_cleanly_at_rest_and_across_drawers() {
        let mut fonts = Fonts::with_set(Appearance::Nacar.font_category().set()).unwrap();
        let atlas_state = sample_state().atlas_state();
        let (atlas, layout) = paint_atlas(&mut fonts, &atlas_state);
        assert!(layout.rail_lens.right() < layout.close_disc.x);

        let full = ToolbarState {
            reveal_step: REVEAL_STEPS,
            anchor_step: DRAWER_STEPS,
            ..sample_state()
        };
        let s = scene(
            &full,
            &layout,
            ToolbarPresenceFrame {
                reveal: 1.0,
                anchor: 1.0,
                screen: 0.0,
                reveal_step: REVEAL_STEPS,
                anchor_step: DRAWER_STEPS,
                screen_step: 0,
                visible: true,
                accepts_input: true,
            },
        );
        let mut canvas = Canvas::new(TOOLBAR_WIDTH, TOOLBAR_HEIGHT);
        canvas.goo_scene(&s, &atlas);
        assert!(canvas.pixel(500, 164)[3] > 0, "GPU scene rail empty");
        assert!(canvas.pixel(360, 54)[3] > 0, "GPU scene drawer empty");
    }

    #[test]
    fn toolbar_paints_cleanly_in_every_appearance_open_and_retracted() {
        for appearance in Appearance::ALL {
            let mut fonts = Fonts::with_set(appearance.font_category().set()).unwrap();
            let retracted = ToolbarState {
                monitors: vec![(1, "HDMI-A-1".into())],
                reveal_step: 0,
                appearance,
                ..ToolbarState::default()
            };
            let hairline_canvas = paint(&mut fonts, &retracted);
            assert!(
                hairline_canvas.pixel(560, 219)[3] > 0,
                "{appearance:?} resting hairline missing"
            );
            assert_eq!(
                hairline_canvas.pixel(560, 150)[3],
                0,
                "{appearance:?} retracted rail should be clipped cleanly"
            );

            let state = ToolbarState {
                monitors: vec![(1, "HDMI-A-1".into()), (2, "DP-1".into())],
                active_source: Some(1),
                rotating: true,
                curved: true,
                opacity_pct: 75,
                reveal_step: REVEAL_STEPS,
                anchor_step: DRAWER_STEPS,
                hovered: Some(ToolbarHover::Action(ToolbarAction::Close)),
                appearance,
                language: Language::Spanish,
                ..ToolbarState::default()
            };
            let canvas = paint(&mut fonts, &state);
            assert!(
                canvas.pixel(500, 164)[3] > 0,
                "{appearance:?} toolbar rail empty"
            );
            assert!(canvas.pixel(360, 54)[3] > 0, "{appearance:?} drawer empty");
            assert_eq!(
                canvas.pixel(0, 0),
                [0; 4],
                "{appearance:?} corner should stay clear"
            );
        }
    }
}
