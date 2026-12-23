//! Workspace dock (`WORKSPACES_V1`): a smoked-glass visionOS capsule matching
//! the top desktop toolbar that slides out from behind the right edge of the
//! desktop screen when a laser nears it, and slides back behind it when the
//! laser leaves.
//!
//! Each workspace sits in a concentric circular chip (`40 px` inside a `60 px`
//! capsule, matching the monitor selector pills on the top bar). A chip
//! switches the PC to its workspace after a short dwell, or at once on a
//! trigger press.

use std::f32::consts::FRAC_PI_2;

use snail_openxr_client::{DesktopShape, RigidPose};
use snail_ui::motion::{Spring, SpringParams};
use snail_ui::vision;
use snail_ui::{Align, Canvas, Color, Fonts, Point, Rect, TextStyle, Weight};

use super::geometry::{self, Vec3};
use crate::desktop::DesktopWorkspace;

/// Dock texture size in pixels; the quad keeps this aspect.
pub(crate) const DOCK_WIDTH: u32 = 92;
pub(crate) const DOCK_HEIGHT: u32 = 440;
/// Dock quad width in metres (~1.04 mm/px, matching the top desktop toolbar's
/// `60 px` capsule height and `40 px` circular monitor pills 1:1).
pub(crate) const DOCK_WIDTH_M: f32 = 0.096;
pub(crate) const DOCK_HEIGHT_M: f32 = DOCK_WIDTH_M * DOCK_HEIGHT as f32 / DOCK_WIDTH as f32;
/// Strip along the screen's right edge, in metres, whose hover opens the dock.
pub(crate) const REVEAL_EDGE_M: f32 = 0.045;
/// Most workspace chips shown at once.
pub(crate) const MAX_CARDS: usize = 8;

/// Outer smoked-glass capsule width (matches `RAIL_H = 60.0` on the top bar).
const CAPSULE_W: f32 = 60.0;
/// Concentric inset between the outer capsule (`r = 30`) and each chip (`r = 20`).
const CAPSULE_PAD: f32 = 10.0;
/// Circular workspace chip diameter (matches `mon_chip_w = 40.0` on the top bar).
const CARD_W: f32 = 40.0;
const CARD_H: f32 = 40.0;
/// Vertical gap between circular chips (matches `mon_gap = 6.0` on the top bar).
const CARD_GAP: f32 = 6.0;
/// A hovered chip keeps the laser this many pixels past its edge.
const STICKY_PX: f32 = 8.0;

/// Laser rest on one card before it switches.
pub(crate) const DWELL_S: f32 = 0.14;
/// Closes this long after nothing wakes it.
const IDLE_CLOSE_S: f32 = 0.35;
/// Stays open this long after a switch, so the new focus mark is seen.
const AFTER_SWITCH_S: f32 = 0.6;
/// Takes input once this far out.
const INPUT_THRESHOLD: f32 = 0.55;
const SETTLED: f32 = 0.004;
pub(crate) const REVEAL_STEPS: u8 = 16;

const OPEN_SPRING: SpringParams = SpringParams::new(4.6, 0.86);
const CLOSE_SPRING: SpringParams = SpringParams::new(5.6, 1.0);

/// One card: its workspace and its rectangle in dock pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockCard {
    pub workspace: DesktopWorkspace,
    pub rect: Rect,
}

/// The cards for `workspaces` (ordered by id), centred in a column. With more
/// than [`MAX_CARDS`] the focused one always stays and the rest are the
/// lowest ids.
pub(crate) fn layout(workspaces: &[DesktopWorkspace]) -> Vec<DockCard> {
    let mut shown: Vec<DesktopWorkspace> = workspaces.iter().copied().take(MAX_CARDS).collect();
    if let Some(focused) = workspaces.iter().skip(MAX_CARDS).find(|w| w.focused) {
        shown.pop();
        shown.push(*focused);
    }
    let n = shown.len() as f32;
    let column_h = n * CARD_H + (n - 1.0).max(0.0) * CARD_GAP;
    let top = (DOCK_HEIGHT as f32 - column_h) * 0.5;
    let x = (DOCK_WIDTH as f32 - CARD_W) * 0.5;
    shown
        .into_iter()
        .enumerate()
        .map(|(i, workspace)| DockCard {
            workspace,
            rect: Rect::new(x, top + i as f32 * (CARD_H + CARD_GAP), CARD_W, CARD_H),
        })
        .collect()
}

/// The workspace under dock pixel `px`. The card under the laser last frame
/// (`sticky`) reaches a little further, so a laser trembling on its edge
/// does not flicker between two cards.
pub(crate) fn hit_test(cards: &[DockCard], px: [f32; 2], sticky: Option<u16>) -> Option<u16> {
    let inside = |rect: Rect, margin: f32| {
        px[0] >= rect.x - margin
            && px[0] <= rect.x + rect.w + margin
            && px[1] >= rect.y - margin
            && px[1] <= rect.y + rect.h + margin
    };
    if let Some(card) = cards
        .iter()
        .find(|c| Some(c.workspace.id) == sticky && inside(c.rect, STICKY_PX))
    {
        return Some(card.workspace.id);
    }
    cards
        .iter()
        .find(|c| inside(c.rect, 0.0))
        .map(|c| c.workspace.id)
}

/// Whether a laser point on the screen, in screen-local metres from its
/// centre (`x` right, `y` up), is in the strip that opens the dock.
pub(crate) fn in_reveal_zone(local: [f32; 2], screen_size: [f32; 2]) -> bool {
    let half_w = screen_size[0] * 0.5;
    local[0] >= half_w - REVEAL_EDGE_M
        && local[0] <= half_w + 1e-3
        && local[1].abs() <= DOCK_HEIGHT_M.min(screen_size[1]) * 0.5
}

/// Gap between the screen's right edge and the dock's hairline/texture edge, in metres.
const EDGE_GAP_M: f32 = 0.004;
/// The dock sits this far behind the screen plane, so anything in front of
/// the screen (toolbar, keyboard) wins the laser.
const BEHIND_M: f32 = 0.004;

/// Where the dock hangs: the screen's right edge, facing like the screen
/// does there (a curved screen turns toward the viewer at its edge).
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockPlacement {
    /// Mid-point of the right edge; +X runs away from the screen.
    edge: RigidPose,
    /// Screen width (arc length when curved) and height, metres.
    screen_size: [f32; 2],
}

impl DockPlacement {
    pub(crate) fn beside(shape: DesktopShape) -> Self {
        match shape {
            DesktopShape::Quad { pose, size } => Self {
                edge: RigidPose {
                    position: geometry::add(
                        pose.position,
                        geometry::rotate(pose.orientation, [size[0] * 0.5, 0.0, 0.0]),
                    ),
                    orientation: pose.orientation,
                },
                screen_size: size,
            },
            DesktopShape::Cylinder {
                pose,
                radius,
                central_angle,
                aspect_ratio,
            } => {
                let half = central_angle * 0.5;
                let arc = radius * central_angle;
                let local = [radius * half.sin(), 0.0, -radius * half.cos()];
                Self {
                    edge: RigidPose {
                        position: geometry::add(
                            pose.position,
                            geometry::rotate(pose.orientation, local),
                        ),
                        orientation: geometry::normalize_quat(geometry::mul_quat(
                            pose.orientation,
                            geometry::yaw_rotation(-half),
                        )),
                    },
                    screen_size: [arc, arc / aspect_ratio.max(1e-3)],
                }
            }
        }
    }

    /// Orientation of the dock's face.
    pub(crate) fn orientation(&self) -> geometry::Quat {
        self.edge.orientation
    }

    /// A laser hit on the screen at `uv` (top-left origin) is in the strip
    /// that opens the dock.
    pub(crate) fn wakes(&self, uv: [f32; 2]) -> bool {
        let [w, h] = self.screen_size;
        in_reveal_zone([(uv[0] - 0.5) * w, (0.5 - uv[1]) * h], self.screen_size)
    }

    /// Point `x` metres out from the screen edge along the dock's plane.
    fn along(&self, x: f32) -> Vec3 {
        geometry::add(
            self.edge.position,
            geometry::rotate(self.edge.orientation, [x, 0.0, -BEHIND_M]),
        )
    }

    /// The quad to draw at `reveal`: stays placed beside the right edge of the
    /// screen so the resting hairline is visible at `reveal == 0` and crossfades
    /// into the sliding capsule as `reveal` approaches `1` (plus spring overshoot).
    pub(crate) fn quad(&self, reveal: f32) -> Option<(RigidPose, [f32; 2], [f32; 4])> {
        let past = (reveal - 1.0).max(0.0) * DOCK_WIDTH_M;
        let centre = EDGE_GAP_M + past + DOCK_WIDTH_M * 0.5;
        let pose = RigidPose {
            position: self.along(centre),
            orientation: self.edge.orientation,
        };
        Some((pose, [DOCK_WIDTH_M, DOCK_HEIGHT_M], [0.0, 0.0, 1.0, 1.0]))
    }

    /// Where a ray meets the dock quad at `reveal`: the hit and the dock
    /// picture pixel under it.
    pub(crate) fn hit(
        &self,
        origin: Vec3,
        direction: Vec3,
        reveal: f32,
    ) -> Option<(geometry::QuadHit, [f32; 2])> {
        let (pose, size, crop) = self.quad(reveal)?;
        let hit = geometry::ray_hit_quad(origin, direction, pose, size).filter(|hit| hit.inside)?;
        let u = crop[0] + (hit.local[0] / size[0] + 0.5) * (crop[2] - crop[0]);
        let v = 0.5 - hit.local[1] / size[1];
        Some((hit, [u * DOCK_WIDTH as f32, v * DOCK_HEIGHT as f32]))
    }
}

/// What the dock picture shows. Repainted only when it changes.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct DockPaint {
    pub cards: Vec<DockCard>,
    pub hovered: Option<u16>,
    /// Dwell progress in eighths.
    pub dwell_step: u8,
    /// Open animation progress (`0` = resting vertical hairline, `REVEAL_STEPS` = full capsule).
    pub reveal_step: u8,
}

impl DockPaint {
    pub(crate) fn new(cards: Vec<DockCard>, frame: &DockFrame) -> Self {
        Self {
            cards,
            hovered: frame.hovered,
            dwell_step: (frame.dwell.clamp(0.0, 1.0) * 8.0).round() as u8,
            reveal_step: frame.reveal_step.min(REVEAL_STEPS),
        }
    }
}

/// Draws a subtle clockwise circular progress arc around `center` for dwell feedback.
fn stroke_dwell_arc(canvas: &mut Canvas, center: Point, radius: f32, fraction: f32) {
    let frac = fraction.clamp(0.0, 1.0);
    if frac <= 0.01 {
        return;
    }
    let segments = ((frac * 32.0).ceil() as usize).max(2);
    let sweep = std::f32::consts::TAU * frac;
    let start = -FRAC_PI_2;
    let mut prev = Point::new(
        center.x + radius * start.cos(),
        center.y + radius * start.sin(),
    );
    for i in 1..=segments {
        let angle = start + sweep * (i as f32 / segments as f32);
        let next = Point::new(
            center.x + radius * angle.cos(),
            center.y + radius * angle.sin(),
        );
        canvas.line(prev, next, 1.8, vision::INK_1.with_alpha(230));
        prev = next;
    }
}

/// Computes the outer smoked-glass capsule enclosing `cards`.
fn capsule_rect(cards: &[DockCard]) -> Option<Rect> {
    let first = cards.first()?.rect;
    let last = cards.last()?.rect;
    let x = (DOCK_WIDTH as f32 - CAPSULE_W) * 0.5;
    let top = first.y - CAPSULE_PAD;
    let height = (last.bottom() - first.y) + CAPSULE_PAD * 2.0;
    Some(Rect::new(x, top, CAPSULE_W, height))
}

/// Paints the dock: a subtle 5 px vertical visionOS hairline along the right
/// screen bezel when retracted (mirroring the top desktop bar), crossfading
/// smoothly into a smoked-glass vertical capsule with circular workspace chips.
pub(crate) fn paint(fonts: &mut Fonts, state: &DockPaint, glass_blur: bool) -> Canvas {
    let mut canvas = Canvas::new(DOCK_WIDTH, DOCK_HEIGHT);
    let Some(base_capsule) = capsule_rect(&state.cards) else {
        return canvas;
    };
    let reveal = f32::from(state.reveal_step.min(REVEAL_STEPS)) / f32::from(REVEAL_STEPS);

    // Resting 5 px neutral visionOS vertical hairline along the right screen bezel.
    let hairline_h = 320.0_f32;
    let hairline = Rect::new(
        2.0,
        (DOCK_HEIGHT as f32 - hairline_h) * 0.5,
        5.0,
        hairline_h,
    );
    let hairline_alpha = ((1.0 - reveal * 1.4).clamp(0.0, 1.0) * 140.0).round() as u8;
    if hairline_alpha > 0 {
        canvas.fill_rounded_rect(hairline, 2.5, Color::rgba(255, 255, 255, hairline_alpha));
    }

    if state.reveal_step == 0 {
        return canvas;
    }

    let x_shift = -(1.0 - reveal) * (CAPSULE_W + 20.0);
    let capsule = Rect::new(
        base_capsule.x + x_shift,
        base_capsule.y,
        base_capsule.w,
        base_capsule.h,
    );
    let mode = vision::GlassMode::from(glass_blur);
    let capsule_radius = capsule.w * 0.5;
    vision::drop_shadow(&mut canvas, capsule, capsule_radius, 5.0);
    vision::glass_ornament_mode(&mut canvas, capsule, capsule_radius, mode);

    for card in &state.cards {
        let rect = Rect::new(card.rect.x + x_shift, card.rect.y, card.rect.w, card.rect.h);
        let radius = rect.h * 0.5;
        let workspace = card.workspace;
        let hovered = state.hovered == Some(workspace.id);
        let fg = vision::pill(&mut canvas, rect, workspace.focused, hovered);
        if workspace.visible && !workspace.focused {
            canvas.stroke_rounded_rect(rect, radius, 1.5, vision::INK_3);
        }
        let has_windows = workspace.windows > 0 && !workspace.focused;
        let text_rect = if has_windows {
            Rect::new(rect.x, rect.y - 2.0, rect.w, rect.h)
        } else {
            rect
        };
        let label = TextStyle::new(17.5, Weight::Bold, fg).tabular();
        fonts.draw_in(
            &mut canvas,
            label,
            text_rect,
            Align::Center,
            &workspace.id.to_string(),
        );
        if has_windows {
            let dots = usize::from(workspace.windows.min(3));
            let pitch = 5.0;
            let first = rect.center().x - (dots as f32 - 1.0) * pitch * 0.5;
            for i in 0..dots {
                canvas.fill_circle(
                    Point::new(first + i as f32 * pitch, rect.bottom() - 6.5),
                    1.6,
                    fg.with_alpha(165),
                );
            }
        }
        if hovered && state.dwell_step > 0 {
            let frac = f32::from(state.dwell_step.min(8)) / 8.0;
            stroke_dwell_arc(&mut canvas, rect.center(), radius - 1.5, frac);
        }
    }
    canvas
}

/// What the dock gets each frame.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct DockInput {
    /// The PC listed workspaces, the setting is on and the screen is up.
    pub available: bool,
    /// Something else owns the laser: a mouse button or grab is held.
    pub suppressed: bool,
    /// Resting the laser over a chip switches automatically (`false` = trigger click only).
    pub dwell_enabled: bool,
    /// Some laser is in the reveal strip or on the dock.
    pub wake: bool,
    /// Workspace under each hand's laser (left, right).
    pub hovered: [Option<u16>; 2],
    /// Trigger pressed this frame, per hand.
    pub trigger_rising: [bool; 2],
}

/// Per-frame dock output.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct DockFrame {
    /// 0 hidden behind the screen, 1 fully out (may overshoot a little).
    pub reveal: f32,
    pub reveal_step: u8,
    pub visible: bool,
    pub accepts_input: bool,
    /// Card under a laser, for highlight.
    pub hovered: Option<u16>,
    /// Dwell progress on `hovered`, 0..1.
    pub dwell: f32,
    /// Switch the PC to this workspace now.
    pub switch_to: Option<u16>,
}

impl DockFrame {
    pub(crate) const HIDDEN: Self = Self {
        reveal: 0.0,
        reveal_step: 0,
        visible: false,
        accepts_input: false,
        hovered: None,
        dwell: 0.0,
        switch_to: None,
    };
}

/// Reveal spring plus dwell timers for both hands.
#[derive(Clone, Copy, Debug)]
pub(crate) struct DockPresence {
    reveal: Spring,
    want_open: bool,
    idle_s: f32,
    hold_open_s: f32,
    /// Per hand: card under the laser and how long it has been there.
    dwell: [(Option<u16>, f32); 2],
    /// Per hand: card already switched to; it must be left to switch again.
    fired: [Option<u16>; 2],
    reduce_motion: bool,
}

impl Default for DockPresence {
    fn default() -> Self {
        Self::new()
    }
}

impl DockPresence {
    pub(crate) const fn new() -> Self {
        Self {
            reveal: Spring::at_rest(CLOSE_SPRING, 0.0),
            want_open: false,
            idle_s: 0.0,
            hold_open_s: 0.0,
            dwell: [(None, 0.0); 2],
            fired: [None; 2],
            reduce_motion: false,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        self.reduce_motion = reduce_motion;
        if reduce_motion {
            self.reveal.snap(if self.want_open { 1.0 } else { 0.0 });
        }
    }

    /// Hides at once (screen closed, session over).
    pub(crate) fn reset(&mut self) {
        *self = Self {
            reduce_motion: self.reduce_motion,
            ..Self::new()
        };
    }

    fn retarget(&mut self, open: bool, now: f64) {
        if self.want_open == open {
            return;
        }
        self.want_open = open;
        let (target, params) = if open {
            (1.0, OPEN_SPRING)
        } else {
            (0.0, CLOSE_SPRING)
        };
        if self.reduce_motion {
            self.reveal.params = params;
            self.reveal.snap(target);
        } else {
            self.reveal.retarget(target, params, now);
        }
    }

    /// Advances one frame. `focused` is the workspace the PC shows now; a
    /// card for it never switches.
    pub(crate) fn step(
        &mut self,
        input: DockInput,
        focused: Option<u16>,
        dt: f32,
        now: f64,
    ) -> DockFrame {
        let dt = if dt.is_finite() && dt > 0.0 { dt } else { 0.0 };
        if !input.available {
            self.reset();
            return DockFrame::HIDDEN;
        }
        self.hold_open_s = (self.hold_open_s - dt).max(0.0);
        let wake = input.wake && !input.suppressed;
        if wake || self.hold_open_s > 0.0 {
            self.idle_s = 0.0;
            self.retarget(true, now);
        } else {
            self.idle_s += dt;
            if self.idle_s >= IDLE_CLOSE_S {
                self.retarget(false, now);
            }
        }

        let reveal = if self.reduce_motion || self.reveal.is_settled(now, SETTLED) {
            self.reveal.target()
        } else {
            self.reveal.value(now).clamp(0.0, 1.06)
        };
        let accepts_input = self.want_open && reveal >= INPUT_THRESHOLD && !input.suppressed;

        let mut switch_to = None;
        let mut shown_hover = None;
        let mut shown_dwell = 0.0_f32;
        for hand in 0..2 {
            let hovered = input.hovered[hand].filter(|_| accepts_input);
            let (card, held) = &mut self.dwell[hand];
            if *card != hovered {
                *card = hovered;
                *held = 0.0;
            } else if hovered.is_some() {
                *held += dt;
            }
            if self.fired[hand] != hovered {
                self.fired[hand] = None;
            }
            let Some(id) = hovered else {
                continue;
            };
            let armed = self.fired[hand].is_none() && Some(id) != focused;
            let progress = if armed && input.dwell_enabled {
                (*held / DWELL_S).min(1.0)
            } else {
                0.0
            };
            if shown_hover.is_none() || progress > shown_dwell {
                shown_hover = Some(id);
                shown_dwell = progress;
            }
            let pressed = input.trigger_rising[hand];
            let dwell_fired = input.dwell_enabled && *held >= DWELL_S;
            if switch_to.is_none() && armed && (pressed || dwell_fired) {
                switch_to = Some(id);
                self.fired[hand] = Some(id);
                self.hold_open_s = AFTER_SWITCH_S;
            }
        }
        if switch_to.is_some() {
            shown_dwell = 0.0;
            // Neither hand fires the same card again until it leaves it.
            for hand in 0..2 {
                if self.dwell[hand].0 == switch_to {
                    self.fired[hand] = switch_to;
                }
            }
        }

        DockFrame {
            reveal,
            reveal_step: (reveal.clamp(0.0, 1.0) * f32::from(REVEAL_STEPS)).round() as u8,
            visible: true,
            accepts_input,
            hovered: shown_hover,
            dwell: shown_dwell,
            switch_to,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ws(id: u16, focused: bool) -> DesktopWorkspace {
        DesktopWorkspace {
            id,
            windows: 1,
            visible: focused,
            focused,
        }
    }

    const DT: f32 = 1.0 / 72.0;

    fn run(
        dock: &mut DockPresence,
        input: DockInput,
        focused: Option<u16>,
        seconds: f32,
        now: &mut f64,
    ) -> Vec<DockFrame> {
        let mut frames = Vec::new();
        let mut t = 0.0;
        while t < seconds {
            *now += f64::from(DT);
            t += DT;
            frames.push(dock.step(input, focused, DT, *now));
        }
        frames
    }

    fn open() -> DockInput {
        DockInput {
            available: true,
            wake: true,
            ..DockInput::default()
        }
    }

    #[test]
    fn cards_are_centred_and_keep_the_focused_one_past_the_limit() {
        let cards = layout(&[ws(1, false), ws(2, true)]);
        assert_eq!(cards.len(), 2);
        let mid = (cards[0].rect.y + cards[1].rect.y + CARD_H) * 0.5;
        assert!((mid - DOCK_HEIGHT as f32 * 0.5).abs() < 0.01);

        let many: Vec<_> = (1..=12).map(|id| ws(id, id == 11)).collect();
        let ids: Vec<_> = layout(&many).iter().map(|c| c.workspace.id).collect();
        assert_eq!(ids, [1, 2, 3, 4, 5, 6, 7, 11]);
        let last = layout(&many)[MAX_CARDS - 1].rect;
        assert!(last.y + last.h <= DOCK_HEIGHT as f32);
        assert!(layout(&[]).is_empty());
    }

    #[test]
    fn hit_test_holds_the_hovered_card_across_the_gap() {
        let cards = layout(&[ws(1, false), ws(2, false)]);
        let r0 = cards[0].rect;
        let x = r0.x + r0.w * 0.5;
        let in_gap = r0.y + r0.h + CARD_GAP * 0.4;
        assert_eq!(hit_test(&cards, [x, r0.y + 1.0], None), Some(1));
        assert_eq!(hit_test(&cards, [x, in_gap], None), None);
        assert_eq!(hit_test(&cards, [x, in_gap], Some(1)), Some(1));
        assert_eq!(hit_test(&cards, [1.0, 1.0], Some(1)), None);
    }

    #[test]
    fn reveal_zone_is_the_right_edge_strip() {
        let size = [1.6, 0.9];
        assert!(in_reveal_zone([0.79, 0.0], size));
        assert!(!in_reveal_zone([0.70, 0.0], size));
        assert!(!in_reveal_zone([-0.79, 0.0], size));
        assert!(
            !in_reveal_zone([0.79, 0.44], size),
            "above the dock's height"
        );
    }

    fn flat() -> DesktopShape {
        DesktopShape::Quad {
            pose: RigidPose::IDENTITY,
            size: [1.6, 0.9],
        }
    }

    #[test]
    fn the_dock_stays_beside_the_right_edge_and_overshoots_on_spring() {
        let place = DockPlacement::beside(flat());
        let (rest_pose, rest_size, rest_crop) = place.quad(0.0).unwrap();
        assert_eq!(rest_size, [DOCK_WIDTH_M, DOCK_HEIGHT_M]);
        assert_eq!(rest_crop, [0.0, 0.0, 1.0, 1.0]);
        let left_edge = rest_pose.position[0] - rest_size[0] * 0.5;
        assert!((left_edge - (0.8 + EDGE_GAP_M)).abs() < 1e-5);
        assert!(rest_pose.position[2] < 0.0, "behind the screen plane");
        // Overshoot slides the whole dock a little further out.
        let (over, over_size, over_crop) = place.quad(1.04).unwrap();
        assert_eq!(over_crop, [0.0, 0.0, 1.0, 1.0]);
        assert!(over.position[0] - over_size[0] * 0.5 > 0.8 + EDGE_GAP_M);
    }

    #[test]
    fn a_ray_on_the_dock_hits_its_picture_centre() {
        let place = DockPlacement::beside(flat());
        let (pose, _, _) = place.quad(1.0).unwrap();
        let origin = [pose.position[0], 0.0, 1.0];
        let (_, px) = place.hit(origin, [0.0, 0.0, -1.0], 1.0).unwrap();
        assert!((px[0] - DOCK_WIDTH as f32 * 0.5).abs() < 0.5, "{px:?}");
        assert!((px[1] - DOCK_HEIGHT as f32 * 0.5).abs() < 0.5);
        assert!(place.hit([0.0, 0.0, 1.0], [0.0, 0.0, -1.0], 1.0).is_none());
    }

    #[test]
    fn a_curved_screen_puts_the_dock_on_its_arc_end_turned_inward() {
        let place = DockPlacement::beside(DesktopShape::Cylinder {
            pose: RigidPose::IDENTITY,
            radius: 1.0,
            central_angle: 1.0,
            aspect_ratio: 16.0 / 9.0,
        });
        assert!((place.screen_size[0] - 1.0).abs() < 1e-5);
        let (pose, _, _) = place.quad(1.0).unwrap();
        // Past the arc's end (x = sin 0.5), bending toward the viewer (+Z).
        assert!(pose.position[0] > 0.5_f32.sin());
        assert!(pose.position[2] > -0.5_f32.cos());
        assert!(place.wakes([0.99, 0.5]));
        assert!(!place.wakes([0.5, 0.5]));
    }

    #[test]
    fn opens_fast_and_closes_to_resting_hairline_after_the_laser_leaves() {
        let mut dock = DockPresence::new();
        let mut now = 10.0;
        let frames = run(&mut dock, open(), None, 0.25, &mut now);
        let first_input = frames.iter().position(|f| f.accepts_input).unwrap();
        assert!((first_input as f32) * DT < 0.2, "takes input within 0.2 s");
        let idle = DockInput {
            available: true,
            ..DockInput::default()
        };
        let frames = run(&mut dock, idle, None, 1.2, &mut now);
        assert!(frames[0].accepts_input, "no flicker as the laser leaves");
        let last = frames.last().unwrap();
        assert_eq!(last.reveal, 0.0);
        assert!(
            last.visible,
            "resting hairline stays visible while available"
        );
        assert!(!last.accepts_input);
    }

    #[test]
    fn dwell_is_off_by_default_and_switches_when_enabled() {
        let mut dock = DockPresence::new();
        let mut now = 0.0;
        run(&mut dock, open(), Some(1), 0.4, &mut now);
        // Default: dwell_enabled == false -> resting never auto-switches or shows progress.
        let hover_off = DockInput {
            hovered: [None, Some(3)],
            ..open()
        };
        let frames = run(&mut dock, hover_off, Some(1), 0.6, &mut now);
        assert!(frames
            .iter()
            .all(|f| f.switch_to.is_none() && f.dwell == 0.0 && f.hovered == Some(3)));

        // Enabled: focused card never switches; unfocused card switches once after DWELL_S.
        let on_focused = DockInput {
            dwell_enabled: true,
            hovered: [None, Some(1)],
            ..open()
        };
        let frames = run(&mut dock, on_focused, Some(1), 0.5, &mut now);
        assert!(frames
            .iter()
            .all(|f| f.switch_to.is_none() && f.dwell == 0.0));

        let on_three = DockInput {
            dwell_enabled: true,
            hovered: [None, Some(3)],
            ..open()
        };
        let frames = run(&mut dock, on_three, Some(1), 0.6, &mut now);
        let switches: Vec<_> = frames.iter().filter_map(|f| f.switch_to).collect();
        assert_eq!(switches, [3]);
        let at = frames.iter().position(|f| f.switch_to.is_some()).unwrap();
        let elapsed = (at + 1) as f32 * DT;
        assert!(
            (DWELL_S..DWELL_S + 2.0 * DT).contains(&elapsed),
            "{elapsed}"
        );
    }

    #[test]
    fn trigger_switches_at_once_and_a_held_mouse_blocks_the_dock() {
        let mut dock = DockPresence::new();
        let mut now = 0.0;
        run(&mut dock, open(), Some(1), 0.4, &mut now);
        let press = DockInput {
            hovered: [Some(2), None],
            trigger_rising: [true, false],
            ..open()
        };
        now += f64::from(DT);
        assert_eq!(dock.step(press, Some(1), DT, now).switch_to, Some(2));

        let mut dock = DockPresence::new();
        let mut now = 0.0;
        let dragging = DockInput {
            suppressed: true,
            hovered: [Some(2), None],
            ..open()
        };
        let frames = run(&mut dock, dragging, Some(1), 0.5, &mut now);
        assert!(frames
            .iter()
            .all(|f| !f.accepts_input && f.switch_to.is_none()));
        assert_eq!(frames.last().unwrap().reveal, 0.0);
    }

    #[test]
    fn unavailable_hides_at_once() {
        let mut dock = DockPresence::new();
        let mut now = 0.0;
        run(&mut dock, open(), None, 0.4, &mut now);
        let frame = dock.step(DockInput::default(), None, DT, now + 0.01);
        assert_eq!(frame, DockFrame::HIDDEN);
    }

    #[test]
    fn capsule_renders_resting_hairline_and_concentric_workspace_chips() {
        let mut fonts = Fonts::with_set(snail_ui::Appearance::Nacar.font_category().set()).unwrap();
        let cards_two = layout(&[
            DesktopWorkspace {
                id: 1,
                windows: 0,
                visible: true,
                focused: true,
            },
            DesktopWorkspace {
                id: 2,
                windows: 0,
                visible: false,
                focused: false,
            },
        ]);

        // Retracted: vertical hairline at x = 4 px, capsule absent at centre.
        let resting = DockPaint {
            cards: cards_two.clone(),
            hovered: None,
            dwell_step: 0,
            reveal_step: 0,
        };
        let canvas_rest = paint(&mut fonts, &resting, false);
        assert!(canvas_rest.pixel(4, DOCK_HEIGHT / 2)[3] > 100);
        assert_eq!(canvas_rest.pixel(DOCK_WIDTH / 2, DOCK_HEIGHT / 2)[3], 0);

        // Open: hairline faded out, capsule chips centred.
        let two = DockPaint {
            cards: cards_two.clone(),
            hovered: None,
            dwell_step: 0,
            reveal_step: REVEAL_STEPS,
        };
        let canvas_two = paint(&mut fonts, &two, false);
        let mid_x = DOCK_WIDTH / 2;
        assert!(canvas_two.pixel(mid_x, two.cards[0].rect.center().y as u32)[3] > 200);
        assert!(canvas_two.pixel(mid_x, two.cards[1].rect.center().y as u32)[3] > 0);
        // Outside the hugging capsule vertically stays transparent.
        assert_eq!(canvas_two.pixel(mid_x, 4)[3], 0);

        let half = DockPaint {
            cards: cards_two,
            hovered: None,
            dwell_step: 0,
            reveal_step: REVEAL_STEPS / 2,
        };
        let canvas_half = paint(&mut fonts, &half, false);

        if let Ok(dir) = std::env::var("SNAIL_DUMP_VISION_DIR") {
            let _ = std::fs::create_dir_all(&dir);
            let _ = std::fs::write(
                format!("{dir}/dock_resting.ppm"),
                snail_ui::encode_ppm(&canvas_rest, snail_ui::Color::rgb(26, 30, 38)),
            );
            let _ = std::fs::write(
                format!("{dir}/dock_half.ppm"),
                snail_ui::encode_ppm(&canvas_half, snail_ui::Color::rgb(26, 30, 38)),
            );
            let _ = std::fs::write(
                format!("{dir}/dock_two.ppm"),
                snail_ui::encode_ppm(&canvas_two, snail_ui::Color::rgb(26, 30, 38)),
            );
        }
    }
}
