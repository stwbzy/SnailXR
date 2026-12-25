//! Where the layers of the «Arpa» menu are (plan `ARPA_MENU_PLAN.md`, §4):
//! pure, on the XR thread. The strokes sit a little behind the panel and are
//! as much larger, so from where the menu was opened they line up with it
//! and moving the head shows the depth between them.

use snail_openxr_client::RigidPose;
use snail_ui::motion::{Spring, SpringParams};
use snail_ui::{Rect, Stroke};

use super::super::geometry;
use super::{row_y, PANEL_PX};

const PX_PER_M: f32 = 1280.0;
/// Size of the panel in metres.
pub(crate) const PANEL_M: [f32; 2] = [PANEL_PX.0 as f32 / PX_PER_M, PANEL_PX.1 as f32 / PX_PER_M];
/// Distance of the panel's layout, for which its pixels are measured.
const PANEL_DISTANCE: f32 = 1.1;
/// Center of the layout from the center of the panel, in panel pixels.
const LAYOUT: (f32, f32) = (
    super::ORIGIN.x - PANEL_PX.0 as f32 * 0.5,
    super::ORIGIN.y - PANEL_PX.1 as f32 * 0.5,
);

const fn distance(stroke: Stroke) -> f32 {
    match stroke {
        Stroke::Body => 1.22,
        Stroke::Column => 1.16,
        Stroke::Row => 1.13,
    }
}

/// How fast the stroke goes to the row in use.
const ROW: SpringParams = SpringParams::new(2.8, 0.74);
/// Appearing and going away, without bouncing.
const FADE: SpringParams = SpringParams::new(2.4, 1.0);

/// A stroke to compose this frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Placed {
    pub stroke: Stroke,
    pub pose: RigidPose,
    pub size: [f32; 2],
    pub opacity: f32,
}

/// Motion of the layers.
#[derive(Debug)]
pub(crate) struct Stage {
    /// Height of the stroke of the row in use, in layout pixels.
    row: Spring,
    row_shown: Spring,
    shown: Spring,
    reduce_motion: bool,
}

impl Stage {
    pub(crate) fn new(reduce_motion: bool) -> Self {
        Self {
            row: Spring::at_rest(ROW, row_y(0)),
            row_shown: Spring::at_rest(FADE, 0.0),
            shown: Spring::at_rest(FADE, 1.0),
            reduce_motion,
        }
    }

    pub(crate) fn set_reduce_motion(&mut self, on: bool) {
        self.reduce_motion = on;
    }

    /// The menu opened at `now`.
    pub(crate) fn open(&mut self, now: f64) {
        self.shown.snap(if self.reduce_motion { 1.0 } else { 0.0 });
        self.shown.set_target(1.0, now);
    }

    /// The row in use changed: its middle in the layout (`None`: there are no rows).
    pub(crate) fn set_row(&mut self, y: Option<f32>, now: f64) {
        if let Some(y) = y {
            if self.reduce_motion || self.row_shown.value(now) < 0.05 {
                self.row.snap(y);
            } else {
                self.row.set_target(y, now);
            }
        }
        let shown = if y.is_some() { 1.0 } else { 0.0 };
        if self.reduce_motion {
            self.row_shown.snap(shown);
        } else {
            self.row_shown.set_target(shown, now);
        }
    }

    /// The strokes, from the farthest to the nearest. `panel` is the pose of
    /// the panel and `eye` where the head was when it was placed.
    pub(crate) fn layers(&self, panel: RigidPose, eye: [f32; 3], now: f64) -> [Placed; 3] {
        Stroke::ALL.map(|stroke| {
            let shown = self.shown.value(now).clamp(0.0, 1.0);
            let (dy, opacity) = match stroke {
                Stroke::Row => (
                    self.row.value(now),
                    shown * self.row_shown.value(now).clamp(0.0, 1.0),
                ),
                _ => (0.0, shown),
            };
            let (pose, size) = place(stroke.area(), distance(stroke), dy, panel, eye);
            Placed {
                stroke,
                pose,
                size,
                opacity,
            }
        })
    }
}

/// Pose and size of a layer that covers `area` of the layout as seen from
/// `eye`, at `distance` instead of the panel's.
fn place(
    area: Rect,
    distance: f32,
    dy: f32,
    panel: RigidPose,
    eye: [f32; 3],
) -> (RigidPose, [f32; 2]) {
    let k = distance / PANEL_DISTANCE;
    let center = area.center();
    let right = (center.x + LAYOUT.0) / PX_PER_M;
    let down = (center.y + dy + LAYOUT.1) / PX_PER_M;
    let offset = geometry::rotate(panel.orientation, [right, -down, 0.0]);
    let on_panel = geometry::add(panel.position, offset);
    let from_eye: [f32; 3] = std::array::from_fn(|i| on_panel[i] - eye[i]);
    let pose = RigidPose {
        position: geometry::add(eye, geometry::scale(from_eye, k)),
        orientation: panel.orientation,
    };
    (pose, [area.w / PX_PER_M * k, area.h / PX_PER_M * k])
}

#[cfg(test)]
mod tests {
    use super::*;

    const EYE: [f32; 3] = [0.1, 1.6, 0.0];
    const PANEL: RigidPose = RigidPose {
        position: [0.1, 1.48, -1.1],
        orientation: [0.0, 0.0, 0.0, 1.0],
    };

    /// Where the ray from the eye to a corner of `placed` crosses the panel.
    fn on_panel(placed: &Placed, u: f32, v: f32) -> [f32; 2] {
        let x = placed.pose.position[0] + placed.size[0] * u - EYE[0];
        let y = placed.pose.position[1] + placed.size[1] * v - EYE[1];
        let k = -1.1 / placed.pose.position[2];
        [
            (x * k + EYE[0] - PANEL.position[0]) * PX_PER_M - LAYOUT.0,
            -(y * k + EYE[1] - PANEL.position[1]) * PX_PER_M - LAYOUT.1,
        ]
    }

    #[test]
    fn strokes_line_up_with_the_panel_from_where_it_was_opened() {
        let mut stage = Stage::new(true);
        stage.set_row(Some(row_y(3)), 0.0);
        stage.open(0.0);
        let layers = stage.layers(PANEL, EYE, 0.0);
        let mut nearest = f32::MIN;
        for placed in &layers {
            let area = placed.stroke.area();
            let dy = if placed.stroke == Stroke::Row {
                row_y(3)
            } else {
                0.0
            };
            let [x, y] = on_panel(placed, -0.5, 0.5);
            assert!((x - area.x).abs() < 0.5 && (y - area.y - dy).abs() < 0.5);
            let [x, _] = on_panel(placed, 0.5, 0.5);
            assert!((x - area.right()).abs() < 0.5);
            // Farthest first, and all behind the panel.
            assert!(placed.pose.position[2] > nearest);
            nearest = placed.pose.position[2];
            assert!(nearest < PANEL.position[2] - 0.02);
            assert_eq!(placed.opacity, 1.0);
        }
    }

    #[test]
    fn the_row_stroke_travels_and_hides_without_rows() {
        let mut stage = Stage::new(false);
        stage.open(0.0);
        stage.set_row(Some(row_y(0)), 0.0);
        let y = |stage: &Stage, t: f64| stage.layers(PANEL, EYE, t)[2].pose.position[1];
        let opacity = |stage: &Stage, t: f64| stage.layers(PANEL, EYE, t)[2].opacity;
        assert!(opacity(&stage, 0.0) < 0.01 && opacity(&stage, 1.0) > 0.99);
        let top = y(&stage, 1.0);
        stage.set_row(Some(row_y(4)), 1.0);
        let (half, end) = (y(&stage, 1.08), y(&stage, 2.0));
        assert!(end < half && half < top);
        stage.set_row(None, 2.0);
        assert!(opacity(&stage, 3.0) < 0.01);
        // Back with rows: it appears where it has to, without travelling.
        stage.set_row(Some(row_y(1)), 3.0);
        assert!((y(&stage, 3.0) - y(&stage, 4.0)).abs() < 1e-4);
    }
}
