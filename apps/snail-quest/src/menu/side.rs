//! The side drops right of the menu lens (plan `TRACKING_BUBBLE_PLAN.md` §6):
//! «Streamers» and «Tracking» share one «Gota» layer. Folded, they are round
//! drops stacked beside the lens; tapped, one unfolds into its panel **over
//! the lens** (the Rocío lens and drops hide meanwhile) and the other drop
//! melts away. Folding brings both back.
//!
//! The layer quad moves with the unfolding drop (beside the lens → centred
//! on it), so it only needs the size of the largest panel. Pure and on the
//! XR thread like [`super::watch`]: placement, springs, idle float, laser
//! hit test and the [`GooScene`]. The pictures come from
//! [`super::side_face`].
//!
//! Coordinates are metres on the menu plane with the origin at the lens
//! centre and `y` down, like [`super::rocio`].

use snail_openxr_client::RigidPose;
use snail_ui::motion::{idle_float, Spring, SpringParams, ACTIVE_FLOAT, CLUSTER_FLOAT};
use snail_ui::{Appearance, GooField, GooScene, GooShape, GooSprite, Point, Rect};

use super::side_face::{BUBBLE_CONTENT, SIDE_PANELS};

/// Pixels per metre of the layer: the density of the lens screen.
pub(crate) const SIDE_PX_PER_M: f32 = 1280.0;
/// Left edge of the folded drops: lens half width (0.359) + rim (0.014) + a
/// 4 cm gap.
const LEFT_EDGE: f32 = 0.415;
/// Folded drop: 9 cm across.
const BUBBLE_RADIUS: f32 = 0.045;
const PANEL_RADIUS: f32 = 0.03;
/// Room around the largest panel for the bounce and the float.
const MARGIN: f32 = 0.03;
const MIN_SCALE: f32 = 0.02;
const HIT_MARGIN: f32 = 0.006;

/// One side drop.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub(crate) enum Side {
    Streamers = 0,
    Tracking = 1,
}

impl Side {
    pub(crate) const ALL: [Self; 2] = [Self::Streamers, Self::Tracking];

    const fn index(self) -> usize {
        self as usize
    }

    /// Folded drop centre: Streamers near the top of the lens, Tracking
    /// below it.
    pub(crate) const fn bubble_center(self) -> Point {
        match self {
            Self::Streamers => Point::new(LEFT_EDGE + BUBBLE_RADIUS, -0.2),
            Self::Tracking => Point::new(LEFT_EDGE + BUBBLE_RADIUS, -0.08),
        }
    }

    /// Unfolded panel size in metres.
    pub(crate) fn panel_size(self) -> (f32, f32) {
        let px = SIDE_PANELS[self.index()].panel;
        (px.w / SIDE_PX_PER_M, px.h / SIDE_PX_PER_M)
    }

    const fn float_id(self) -> u32 {
        match self {
            Self::Streamers => 0x5354_524d,
            Self::Tracking => 0x5452_434b,
        }
    }
}

/// Largest panel, in pixels.
const fn max_panel_px() -> (f32, f32) {
    let a = SIDE_PANELS[0].panel;
    let b = SIDE_PANELS[1].panel;
    (
        if a.w > b.w { a.w } else { b.w },
        if a.h > b.h { a.h } else { b.h },
    )
}

pub(crate) const LAYER_SIZE_PX: (u32, u32) = (
    (max_panel_px().0 + 2.0 * MARGIN * SIDE_PX_PER_M) as u32,
    (max_panel_px().1 + 2.0 * MARGIN * SIDE_PX_PER_M) as u32,
);
pub(crate) const LAYER_SIZE_M: [f32; 2] = [
    LAYER_SIZE_PX.0 as f32 / SIDE_PX_PER_M,
    LAYER_SIZE_PX.1 as f32 / SIDE_PX_PER_M,
];
/// Layer centre while folded: right of the lens, both drops inside.
const FOLDED_CENTER: Point = Point::new(
    LEFT_EDGE - 0.012 + LAYER_SIZE_M[0] * 0.5,
    (Side::Streamers.bubble_center().y + Side::Tracking.bubble_center().y) * 0.5,
);
/// Layer and panel centre while unfolded: the lens centre.
const OPEN_CENTER: Point = Point::new(0.0, 0.0);

/// What the laser points at.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum SideTarget {
    /// A folded drop.
    Drop(Side),
    /// The open panel of `Side`, at this point of its picture (pixels).
    Panel(Side, Point),
}

/// Both drops on the XR thread.
pub(crate) struct SideBubbles {
    available: [bool; 2],
    /// Unfolded (or unfolding) drop.
    active: Option<Side>,
    /// The drop the fold spring moves (stays set while folding back).
    morphing: Side,
    /// 0 folded … 1 unfolded, with the arrive spring's small bounce.
    fold: Spring,
    /// Pop-in when the menu opens.
    appear: Spring,
    reduce_motion: bool,
}

fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

fn lerp_point(a: Point, b: Point, t: f32) -> Point {
    Point::new(lerp(a.x, b.x, t), lerp(a.y, b.y, t))
}

impl SideBubbles {
    pub(crate) fn new(reduce_motion: bool) -> Self {
        Self {
            available: [false; 2],
            active: None,
            morphing: Side::Streamers,
            fold: Spring::at_rest(SpringParams::ARRIVE, 0.0),
            appear: Spring::at_rest(SpringParams::ARRIVE, 0.0),
            reduce_motion,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, reduce_motion: bool) {
        if reduce_motion && !self.reduce_motion {
            self.fold.snap(self.fold.target());
            self.appear.snap(self.appear.target());
        }
        self.reduce_motion = reduce_motion;
    }

    /// Shows or hides `side`'s drop (its PC feature is there or not). An
    /// open panel whose side goes away folds at once.
    pub(crate) fn set_available(&mut self, side: Side, available: bool) {
        self.available[side.index()] = available;
        if !available && self.active == Some(side) {
            self.close_now();
        }
    }

    pub(crate) fn available(&self, side: Side) -> bool {
        self.available[side.index()]
    }

    pub(crate) fn any_available(&self) -> bool {
        self.available.iter().any(|a| *a)
    }

    /// The unfolded (or unfolding) panel.
    pub(crate) fn active(&self) -> Option<Side> {
        self.active
    }

    /// Unfolds `side` over the lens.
    pub(crate) fn open(&mut self, side: Side, now: f64) {
        if self.active == Some(side) || !self.available(side) {
            return;
        }
        if self.active.is_none() && self.fold_t(now) > 0.05 && self.morphing != side {
            // The other one is still folding back: finish it first.
            self.fold.snap(0.0);
        }
        self.active = Some(side);
        self.morphing = side;
        if self.reduce_motion {
            self.fold.snap(1.0);
        } else {
            self.fold.set_target(1.0, now);
        }
    }

    /// Folds the open panel back into its drop.
    pub(crate) fn close(&mut self, now: f64) {
        if self.active.take().is_none() {
            return;
        }
        if self.reduce_motion {
            self.fold.snap(0.0);
        } else {
            self.fold.set_target(0.0, now);
        }
    }

    /// Folds without animation (menu closed, session lost).
    pub(crate) fn close_now(&mut self) {
        self.active = None;
        self.fold.snap(0.0);
    }

    /// The menu opened (`true`) or closed: pop in from nothing.
    pub(crate) fn set_shown(&mut self, shown: bool, now: f64) {
        self.appear.snap(0.0);
        if shown {
            if self.reduce_motion {
                self.appear.snap(1.0);
            } else {
                self.appear.set_target(1.0, now);
            }
        }
    }

    /// Something moves at `now` (the scene must be repacked).
    pub(crate) fn animating(&self, now: f64) -> bool {
        self.springs_moving(now) || !self.reduce_motion
    }

    /// Whether the fold or pop-in spring is still moving at `now`.
    pub(crate) fn springs_moving(&self, now: f64) -> bool {
        !self.fold.is_settled(now, 0.001) || !self.appear.is_settled(now, 0.001)
    }

    pub(crate) fn fold_t(&self, now: f64) -> f32 {
        if self.fold.is_settled(now, 0.001) {
            self.fold.target()
        } else {
            self.fold.value(now).clamp(-0.03, 1.04)
        }
    }

    /// The open panel has landed and takes clicks.
    pub(crate) fn settled_open(&self, now: f64) -> Option<Side> {
        self.active.filter(|_| self.fold_t(now) >= 0.9)
    }

    fn appear_scale(&self, now: f64) -> f32 {
        if self.appear.is_settled(now, 0.001) {
            self.appear.target()
        } else {
            self.appear.value(now).clamp(0.0, 1.05)
        }
    }

    fn float_offset(&self, side: Side, now: f64) -> Point {
        if self.reduce_motion {
            return Point::default();
        }
        let t = if side == self.morphing {
            self.fold_t(now).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let amount = CLUSTER_FLOAT + (ACTIVE_FLOAT * 0.4 - CLUSTER_FLOAT) * t;
        idle_float(side.float_id(), now, amount).offset
    }

    /// Layer centre on the menu plane at `now`.
    pub(crate) fn layer_center(&self, now: f64) -> Point {
        let t = self.fold_t(now).clamp(0.0, 1.0);
        lerp_point(FOLDED_CENTER, OPEN_CENTER, t)
    }

    /// Pose of the layer quad for the menu `panel_pose` (the Rocío layer,
    /// whose centre is `rocio_center` from the lens).
    pub(crate) fn layer_pose(
        &self,
        panel_pose: RigidPose,
        rocio_center: Point,
        now: f64,
    ) -> RigidPose {
        let center = self.layer_center(now);
        super::offset_pose(
            panel_pose,
            center.x - rocio_center.x,
            center.y - rocio_center.y,
        )
    }

    /// Menu-plane point under a hit on the layer quad (`local` in metres from
    /// its centre, `+y` up).
    pub(crate) fn plane_point(&self, local: [f32; 2], now: f64) -> Point {
        let center = self.layer_center(now);
        Point::new(local[0] + center.x, -local[1] + center.y)
    }

    fn to_layer(&self, point: Point, now: f64) -> Point {
        let center = self.layer_center(now);
        Point::new(
            (point.x - center.x) * SIDE_PX_PER_M + LAYER_SIZE_PX.0 as f32 * 0.5,
            (point.y - center.y) * SIDE_PX_PER_M + LAYER_SIZE_PX.1 as f32 * 0.5,
        )
    }

    /// Liquid shape of `side` (menu plane), its corner radius and the extra
    /// opacity/scale of a drop that melts away; `None` when not drawn.
    fn shape(&self, side: Side, now: f64) -> Option<(Rect, f32, f32)> {
        if !self.available(side) {
            return None;
        }
        let appear = self.appear_scale(now);
        let t = self.fold_t(now);
        let c = side.bubble_center();
        let folded = Rect::new(
            c.x - BUBBLE_RADIUS,
            c.y - BUBBLE_RADIUS,
            2.0 * BUBBLE_RADIUS,
            2.0 * BUBBLE_RADIUS,
        );
        let float = self.float_offset(side, now);
        let (mut rect, radius, fade) = if side == self.morphing {
            let (w, h) = side.panel_size();
            let center = lerp_point(c, OPEN_CENTER, t.clamp(0.0, 1.0));
            let (rw, rh) = (
                lerp(folded.w, w, t).max(0.01),
                lerp(folded.h, h, t).max(0.01),
            );
            (
                Rect::new(center.x - rw * 0.5, center.y - rh * 0.5, rw, rh),
                lerp(BUBBLE_RADIUS, PANEL_RADIUS, t),
                1.0,
            )
        } else {
            // The other drop melts away while one unfolds.
            let fade = (1.0 - t.clamp(0.0, 1.0) * 2.5).clamp(0.0, 1.0);
            (folded, BUBBLE_RADIUS, fade)
        };
        let scale = appear * fade;
        if scale < MIN_SCALE {
            return None;
        }
        rect.x += float.x;
        rect.y += float.y;
        let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
        rect = Rect::new(
            cx - rect.w * scale * 0.5,
            cy - rect.h * scale * 0.5,
            rect.w * scale,
            rect.h * scale,
        );
        let radius = radius.min(rect.w.min(rect.h) * 0.5) * scale.min(1.0);
        Some((rect, radius, fade))
    }

    fn inside(rect: Rect, point: Point) -> bool {
        point.x >= rect.x - HIT_MARGIN
            && point.x <= rect.x + rect.w + HIT_MARGIN
            && point.y >= rect.y - HIT_MARGIN
            && point.y <= rect.y + rect.h + HIT_MARGIN
    }

    /// What is under `point` (menu plane) at `now`.
    pub(crate) fn target(&self, point: Point, now: f64) -> Option<SideTarget> {
        if self.appear_scale(now) < 0.5 {
            return None;
        }
        if let Some(side) = self.active {
            let (rect, _, _) = self.shape(side, now)?;
            if !Self::inside(rect, point) {
                return None;
            }
            if self.settled_open(now).is_none() {
                return Some(SideTarget::Drop(side));
            }
            return Some(SideTarget::Panel(side, self.panel_px(side, rect, point)));
        }
        if self.fold_t(now) > 0.1 {
            return None;
        }
        Side::ALL.into_iter().find_map(|side| {
            let (rect, _, _) = self.shape(side, now)?;
            let (cx, cy) = (rect.x + rect.w * 0.5, rect.y + rect.h * 0.5);
            ((point.x - cx).hypot(point.y - cy) <= rect.w * 0.5 + HIT_MARGIN)
                .then_some(SideTarget::Drop(side))
        })
    }

    fn panel_px(&self, side: Side, rect: Rect, point: Point) -> Point {
        let panel = SIDE_PANELS[side.index()].panel;
        Point::new(
            (point.x - rect.x) / rect.w * panel.w,
            (point.y - rect.y) / rect.h * panel.h,
        )
    }

    /// Panel picture point under `point`, even outside the panel (slider
    /// drags); `None` unless `side` is open and settled.
    pub(crate) fn panel_point_px(&self, side: Side, point: Point, now: f64) -> Option<Point> {
        if self.settled_open(now) != Some(side) {
            return None;
        }
        let (rect, _, _) = self.shape(side, now)?;
        Some(self.panel_px(side, rect, point))
    }

    /// Menu-plane point of a point of `side`'s settled panel picture.
    #[cfg(test)]
    pub(crate) fn panel_point(side: Side, px: Point) -> Point {
        let (w, h) = side.panel_size();
        Point::new(
            OPEN_CENTER.x - w * 0.5 + px.x / SIDE_PX_PER_M,
            OPEN_CENTER.y - h * 0.5 + px.y / SIDE_PX_PER_M,
        )
    }

    /// Where the appearance wave starts.
    pub(crate) fn wave_center(&self, now: f64) -> Point {
        let center = match self.shape(self.morphing, now) {
            Some((rect, _, _)) if self.active.is_some() => {
                Point::new(rect.x + rect.w * 0.5, rect.y + rect.h * 0.5)
            }
            _ => self.layer_center(now),
        };
        self.to_layer(center, now)
    }

    /// The «Gota» layer at `now`; `None` when nothing is visible.
    pub(crate) fn scene(&self, appearance: Appearance, now: f64) -> Option<GooScene> {
        let mut field = GooField::new(0.004 * SIDE_PX_PER_M);
        let mut sprites = Vec::new();
        for side in Side::ALL {
            let Some((rect, radius, fade)) = self.shape(side, now) else {
                continue;
            };
            let origin = self.to_layer(Point::new(rect.x, rect.y), now);
            let size = Point::new(rect.w * SIDE_PX_PER_M, rect.h * SIDE_PX_PER_M);
            field.push(GooShape::rounded_rect(
                Rect::new(origin.x, origin.y, size.x, size.y),
                radius * SIDE_PX_PER_M,
            ));
            let center = Point::new(origin.x + size.x * 0.5, origin.y + size.y * 0.5);
            let atlas = SIDE_PANELS[side.index()];
            let t = if side == self.morphing {
                self.fold_t(now).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let opacity = self.appear_scale(now).min(1.0) * fade;
            // Folded: the icon, fading out as the panel grows.
            let icon_opacity = (1.0 - t * 2.0).clamp(0.0, 1.0) * opacity;
            if icon_opacity > 0.0 {
                let diameter = size.x.min(size.y);
                let sprite = diameter * atlas.bubble.w / BUBBLE_CONTENT;
                sprites.push(
                    GooSprite::new(atlas.bubble, center)
                        .sized(sprite, sprite)
                        .with_opacity(icon_opacity),
                );
            }
            // Unfolded: the panel picture over the whole rectangle.
            let panel_opacity = ((t - 0.5) * 2.0).clamp(0.0, 1.0) * opacity;
            if panel_opacity > 0.0 {
                sprites.push(
                    GooSprite::new(atlas.panel, center)
                        .sized(size.x, size.y)
                        .with_opacity(panel_opacity),
                );
            }
        }
        if sprites.is_empty() && field.shapes().is_empty() {
            return None;
        }
        let mut scene = GooScene::new(field, appearance.liquid());
        for sprite in sprites {
            scene.push_sprite(sprite);
        }
        Some(scene)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn both(reduce_motion: bool) -> SideBubbles {
        let mut bubbles = SideBubbles::new(reduce_motion);
        bubbles.set_available(Side::Streamers, true);
        bubbles.set_available(Side::Tracking, true);
        bubbles.set_shown(true, 0.0);
        bubbles
    }

    #[test]
    fn layer_fits_and_folded_drops_sit_right_of_the_lens() {
        assert!(LAYER_SIZE_PX.0 <= 2048 && LAYER_SIZE_PX.1 <= 2048);
        let lens_right = 0.359 + 0.014;
        assert!(FOLDED_CENTER.x - LAYER_SIZE_M[0] * 0.5 > lens_right);
        let bubbles = both(true);
        for side in Side::ALL {
            let c = side.bubble_center();
            assert_eq!(bubbles.target(c, 5.0), Some(SideTarget::Drop(side)));
        }
        assert_eq!(bubbles.target(Point::new(0.0, 0.0), 5.0), None, "lens");
    }

    #[test]
    fn a_drop_unfolds_over_the_lens_and_folds_back() {
        let mut bubbles = both(false);
        bubbles.open(Side::Tracking, 1.0);
        assert!(bubbles.animating(1.05));
        assert_eq!(bubbles.settled_open(1.01), None, "still moving");
        let landed = 4.0;
        assert_eq!(bubbles.settled_open(landed), Some(Side::Tracking));
        assert_eq!(bubbles.layer_center(landed), OPEN_CENTER);
        // The lens centre is now the middle of the Tracking panel.
        let middle = SideBubbles::panel_point(Side::Tracking, {
            let px = SIDE_PANELS[Side::Tracking.index()].panel;
            Point::new(px.w * 0.5, px.h * 0.5)
        });
        match bubbles.target(middle, landed) {
            Some(SideTarget::Panel(Side::Tracking, px)) => {
                let panel = SIDE_PANELS[Side::Tracking.index()].panel;
                assert!((px.x - panel.w * 0.5).abs() < 4.0, "{px:?}");
            }
            other => panic!("{other:?}"),
        }
        // The Streamers drop melted away; its spot is empty.
        assert_eq!(
            bubbles.target(Side::Streamers.bubble_center(), landed),
            None
        );
        bubbles.close(landed);
        assert_eq!(bubbles.active(), None);
        let back = landed + 4.0;
        assert_eq!(bubbles.layer_center(back), FOLDED_CENTER);
        assert_eq!(
            bubbles.target(Side::Streamers.bubble_center(), back),
            Some(SideTarget::Drop(Side::Streamers))
        );
    }

    #[test]
    fn unavailable_drops_draw_nothing_and_cannot_open() {
        let mut bubbles = SideBubbles::new(true);
        bubbles.set_shown(true, 0.0);
        assert!(bubbles.scene(Appearance::Nacar, 0.0).is_none());
        bubbles.open(Side::Tracking, 0.0);
        assert_eq!(bubbles.active(), None);
        bubbles.set_available(Side::Streamers, true);
        assert!(bubbles.scene(Appearance::Nacar, 0.0).is_some());
        assert_eq!(bubbles.target(Side::Tracking.bubble_center(), 0.0), None);
        bubbles.open(Side::Streamers, 0.0);
        bubbles.set_available(Side::Streamers, false);
        assert_eq!(bubbles.active(), None, "folds when the PC drops it");
    }

    #[test]
    fn plane_point_inverts_the_layer_pose() {
        let mut bubbles = both(true);
        assert_eq!(bubbles.plane_point([0.0, 0.0], 0.0), FOLDED_CENTER);
        bubbles.open(Side::Streamers, 0.0);
        let up = bubbles.plane_point([0.0, 0.1], 0.0);
        assert!((up.y - (OPEN_CENTER.y - 0.1)).abs() < 1e-6);
    }

    #[test]
    fn shapes_stay_inside_the_layer_while_moving() {
        let (width, height) = (LAYER_SIZE_PX.0 as f32, LAYER_SIZE_PX.1 as f32);
        for side in Side::ALL {
            let mut bubbles = both(false);
            for i in 0..=400 {
                let t = f64::from(i) * 0.01;
                match i {
                    30 => bubbles.open(side, t),
                    150 => bubbles.close(t),
                    260 => bubbles.open(side, t),
                    _ => {}
                }
                if let Some(scene) = bubbles.scene(Appearance::Nacar, t) {
                    let bounds = scene.field.cull_bounds();
                    assert!(
                        bounds.x >= 0.0
                            && bounds.y >= 0.0
                            && bounds.right() <= width
                            && bounds.bottom() <= height,
                        "{side:?} t={t:.2}: {bounds:?}"
                    );
                }
            }
        }
    }
}
