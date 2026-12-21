//! Where the desktop screen goes (UX-11). Portable, tested on the host.
//!
//! The PC streams its monitor as mono frames while no VR application runs.
//! The headset shows them on one composition layer: a cylinder centred on
//! the user (`XR_KHR_composition_layer_cylinder`) or, without the extension
//! or when the user prefers it, a flat quad. The compositor reprojects it
//! with the head, so moving never waits for the network.

use std::time::Duration;

use crate::RigidPose;

/// How long a switch between desktop and immersive content fades in.
pub const DESKTOP_FADE: Duration = Duration::from_millis(300);
/// Distance range of the screen, metres.
pub const DESKTOP_DISTANCE_RANGE: (f32, f32) = (0.8, 4.0);
/// Width range of the screen, metres.
pub const DESKTOP_WIDTH_RANGE: (f32, f32) = (0.8, 5.0);
/// A cylinder never wraps further than this around the user.
const MAX_CENTRAL_ANGLE: f32 = std::f32::consts::PI;
/// The screen never takes more than this of the user's view (120°). Past it, a big screen
/// brought close wraps around the head and the keyboard, toolbar and pointer end up inside
/// it, popping in and out of sight.
const MAX_VIEW_ANGLE: f32 = std::f32::consts::TAU / 3.0;

/// Size and shape the user chose for the desktop screen.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopLayout {
    /// From the eyes to the middle of the screen.
    pub distance_m: f32,
    /// Width of the screen (arc length when curved).
    pub width_m: f32,
    /// Cylinder around the user instead of a flat quad.
    pub curved: bool,
}

impl Default for DesktopLayout {
    /// 1.8 m wide at 1.5 m: about 62° of view, where 1440p stays legible.
    fn default() -> Self {
        Self {
            distance_m: 1.5,
            width_m: 1.8,
            curved: true,
        }
    }
}

impl DesktopLayout {
    /// The layout with distance and width inside their ranges.
    pub fn clamped(self) -> Self {
        let clamp = |value: f32, (low, high): (f32, f32), default: f32| {
            if value.is_finite() {
                value.clamp(low, high)
            } else {
                default
            }
        };
        let defaults = Self::default();
        let distance_m = clamp(self.distance_m, DESKTOP_DISTANCE_RANGE, defaults.distance_m);
        // The widest the screen can be at this distance without passing MAX_VIEW_ANGLE: the arc
        // of a cylinder, or the chord of a flat quad.
        let widest = if self.curved {
            distance_m * MAX_VIEW_ANGLE
        } else {
            2.0 * distance_m * (MAX_VIEW_ANGLE * 0.5).tan()
        };
        let width_m = clamp(self.width_m, DESKTOP_WIDTH_RANGE, defaults.width_m);
        Self {
            distance_m,
            width_m: width_m.min(widest),
            curved: self.curved,
        }
    }
}

/// One desktop composition layer, in the LOCAL space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DesktopShape {
    /// `XrCompositionLayerCylinderKHR`: `pose` is the cylinder's axis point,
    /// the image is centred on its -Z side.
    Cylinder {
        pose: RigidPose,
        radius: f32,
        central_angle: f32,
        aspect_ratio: f32,
    },
    /// `XrCompositionLayerQuad` facing the user.
    Quad { pose: RigidPose, size: [f32; 2] },
}

/// The point the screen hangs from: where the head is, facing where it
/// looks, but upright (no pitch or roll), so the screen stays level.
pub fn desktop_anchor(head: RigidPose) -> RigidPose {
    let forward = rotate(head.orientation, [0.0, 0.0, -1.0]);
    let horizontal = [forward[0], forward[2]];
    let length = (horizontal[0] * horizontal[0] + horizontal[1] * horizontal[1]).sqrt();
    // Looking straight up or down: keep the last sensible heading (-Z).
    let yaw = if length > 1.0e-3 {
        (-horizontal[0]).atan2(-horizontal[1])
    } else {
        0.0
    };
    RigidPose {
        position: head.position,
        orientation: yaw_rotation(yaw),
    }
}

/// The layer showing an `extent` (pixels) desktop at `anchor`.
pub fn desktop_shape(anchor: RigidPose, layout: DesktopLayout, extent: [u32; 2]) -> DesktopShape {
    let layout = layout.clamped();
    let aspect_ratio = extent[0].max(1) as f32 / extent[1].max(1) as f32;
    if layout.curved {
        let radius = layout.distance_m;
        let central_angle = (layout.width_m / radius).min(MAX_CENTRAL_ANGLE);
        DesktopShape::Cylinder {
            pose: anchor,
            radius,
            central_angle,
            aspect_ratio,
        }
    } else {
        let ahead = rotate(anchor.orientation, [0.0, 0.0, -layout.distance_m]);
        DesktopShape::Quad {
            pose: RigidPose {
                position: [
                    anchor.position[0] + ahead[0],
                    anchor.position[1] + ahead[1],
                    anchor.position[2] + ahead[2],
                ],
                orientation: anchor.orientation,
            },
            size: [layout.width_m, layout.width_m / aspect_ratio],
        }
    }
}

/// Colour scale `elapsed` after a switch: 0 (black) to 1, eased.
pub fn fade_scale(elapsed: Duration) -> f32 {
    let t = (elapsed.as_secs_f32() / DESKTOP_FADE.as_secs_f32()).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Curved composition layer (`XR_KHR_composition_layer_cylinder`) matching a
/// floating panel centred at `pose` with size `[width_m, height_m]` and a
/// comfortable wrap radius proportional to screen width.
pub fn surface_layer_cylinder_shape(pose: RigidPose, size: [f32; 2]) -> DesktopShape {
    let radius = (size[0].max(0.05) * 0.85).clamp(0.75, 1.45);
    cylinder_with_radius(pose, size, radius)
}

/// Like [`surface_layer_cylinder_shape`], but the cylinder is centred on the `eye` (its radius is
/// the distance to the panel), so the viewer is always inside it, wherever the panel is: a
/// panel above or behind the head would otherwise be seen from outside the cylinder and be
/// culled in pieces.
pub fn surface_layer_cylinder_around(
    pose: RigidPose,
    size: [f32; 2],
    eye: [f32; 3],
) -> DesktopShape {
    let d = [
        pose.position[0] - eye[0],
        pose.position[1] - eye[1],
        pose.position[2] - eye[2],
    ];
    let distance = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
    if !distance.is_finite() {
        return surface_layer_cylinder_shape(pose, size);
    }
    cylinder_with_radius(pose, size, distance.clamp(0.3, 4.0))
}

fn cylinder_with_radius(pose: RigidPose, size: [f32; 2], radius: f32) -> DesktopShape {
    let w = size[0].max(0.05);
    let h = size[1].max(0.05);
    let central_angle = (w / radius).clamp(0.25, MAX_CENTRAL_ANGLE);
    let offset = rotate(pose.orientation, [0.0, 0.0, radius]);
    DesktopShape::Cylinder {
        pose: RigidPose {
            position: [
                pose.position[0] + offset[0],
                pose.position[1] + offset[1],
                pose.position[2] + offset[2],
            ],
            orientation: pose.orientation,
        },
        radius,
        central_angle,
        aspect_ratio: w / h,
    }
}

/// Rotation of `yaw` radians about +Y.
fn yaw_rotation(yaw: f32) -> [f32; 4] {
    let half = yaw * 0.5;
    [0.0, half.sin(), 0.0, half.cos()]
}

/// `v` rotated by the unit quaternion `q` (`[x, y, z, w]`).
fn rotate(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let u = [q[0], q[1], q[2]];
    let w = q[3];
    let dot_uv = u[0] * v[0] + u[1] * v[1] + u[2] * v[2];
    let dot_uu = u[0] * u[0] + u[1] * u[1] + u[2] * u[2];
    let cross = [
        u[1] * v[2] - u[2] * v[1],
        u[2] * v[0] - u[0] * v[2],
        u[0] * v[1] - u[1] * v[0],
    ];
    [
        2.0 * dot_uv * u[0] + (w * w - dot_uu) * v[0] + 2.0 * w * cross[0],
        2.0 * dot_uv * u[1] + (w * w - dot_uu) * v[1] + 2.0 * w * cross[1],
        2.0 * dot_uv * u[2] + (w * w - dot_uu) * v[2] + 2.0 * w * cross[2],
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) -> bool {
        (a - b).abs() < 1.0e-4
    }

    fn head(position: [f32; 3], orientation: [f32; 4]) -> RigidPose {
        RigidPose {
            position,
            orientation,
        }
    }

    #[test]
    fn a_big_screen_brought_close_never_wraps_past_the_view_limit() {
        for curved in [true, false] {
            let layout = DesktopLayout {
                distance_m: DESKTOP_DISTANCE_RANGE.0,
                width_m: DESKTOP_WIDTH_RANGE.1,
                curved,
            }
            .clamped();
            assert!(layout.width_m < DESKTOP_WIDTH_RANGE.1, "{layout:?}");
            assert!(layout.width_m >= DESKTOP_WIDTH_RANGE.0, "{layout:?}");
        }
        let far = DesktopLayout {
            distance_m: 4.0,
            width_m: 5.0,
            curved: true,
        };
        assert_eq!(far.clamped(), far, "far away it is still allowed");
    }

    #[test]
    fn the_anchor_keeps_heading_and_drops_pitch_and_roll() {
        // Looking 90° to the left (+Y yaw), tilted down 30°.
        let yaw = yaw_rotation(std::f32::consts::FRAC_PI_2);
        let half_pitch = (-30.0_f32).to_radians() * 0.5;
        let pitch = [half_pitch.sin(), 0.0, 0.0, half_pitch.cos()];
        // q = yaw * pitch
        let q = [
            yaw[3] * pitch[0] + yaw[0] * pitch[3] + yaw[1] * pitch[2] - yaw[2] * pitch[1],
            yaw[3] * pitch[1] - yaw[0] * pitch[2] + yaw[1] * pitch[3] + yaw[2] * pitch[0],
            yaw[3] * pitch[2] + yaw[0] * pitch[1] - yaw[1] * pitch[0] + yaw[2] * pitch[3],
            yaw[3] * pitch[3] - yaw[0] * pitch[0] - yaw[1] * pitch[1] - yaw[2] * pitch[2],
        ];
        let anchor = desktop_anchor(head([0.1, 1.6, 0.2], q));
        assert_eq!(anchor.position, [0.1, 1.6, 0.2]);
        let forward = rotate(anchor.orientation, [0.0, 0.0, -1.0]);
        assert!(close(forward[0], -1.0) && close(forward[1], 0.0) && close(forward[2], 0.0));
        // Straight down (pitch -90°): a level default heading.
        let quarter = std::f32::consts::FRAC_PI_4;
        let down = [-quarter.sin(), 0.0, 0.0, quarter.cos()];
        let anchor = desktop_anchor(head([0.0; 3], down));
        assert_eq!(anchor.orientation[0], 0.0);
        assert_eq!(anchor.orientation[2], 0.0);
    }

    #[test]
    fn a_curved_screen_wraps_its_width_around_the_user() {
        let anchor = desktop_anchor(head([0.0, 1.6, 0.0], [0.0, 0.0, 0.0, 1.0]));
        let DesktopShape::Cylinder {
            pose,
            radius,
            central_angle,
            aspect_ratio,
        } = desktop_shape(anchor, DesktopLayout::default(), [2_560, 1_440])
        else {
            panic!("curved by default");
        };
        assert_eq!(pose, anchor);
        assert!(close(radius, 1.5));
        assert!(close(central_angle, 1.2), "1.8 m of arc at 1.5 m");
        assert!(close(aspect_ratio, 16.0 / 9.0));
        // Very wide screens stop at a third of a turn.
        let wide = DesktopLayout {
            distance_m: 0.8,
            width_m: 5.0,
            curved: true,
        };
        let DesktopShape::Cylinder { central_angle, .. } =
            desktop_shape(anchor, wide, [1_920, 1_080])
        else {
            panic!("curved");
        };
        assert!(close(central_angle, MAX_VIEW_ANGLE));
    }

    #[test]
    fn a_flat_screen_hangs_in_front_at_the_distance() {
        let anchor = desktop_anchor(head(
            [1.0, 1.5, 0.0],
            yaw_rotation(std::f32::consts::FRAC_PI_2),
        ));
        let layout = DesktopLayout {
            distance_m: 2.0,
            width_m: 1.6,
            curved: false,
        };
        let DesktopShape::Quad { pose, size } = desktop_shape(anchor, layout, [1_920, 1_080])
        else {
            panic!("flat");
        };
        // Facing -X: the screen is 2 m along -X.
        assert!(close(pose.position[0], -1.0));
        assert!(close(pose.position[1], 1.5));
        assert!(close(pose.position[2], 0.0));
        assert!(close(size[0], 1.6) && close(size[1], 0.9));
    }

    #[test]
    fn layouts_are_clamped_and_fades_ease_in() {
        let wild = DesktopLayout {
            distance_m: 50.0,
            width_m: f32::NAN,
            curved: false,
        }
        .clamped();
        assert_eq!(wild.distance_m, DESKTOP_DISTANCE_RANGE.1);
        assert_eq!(wild.width_m, DesktopLayout::default().width_m);
        assert_eq!(fade_scale(Duration::ZERO), 0.0);
        assert!(close(fade_scale(DESKTOP_FADE / 2), 0.5));
        assert_eq!(fade_scale(DESKTOP_FADE * 2), 1.0);
    }

    #[test]
    fn surface_layer_cylinder_offsets_axis_behind_panel() {
        let pose = RigidPose {
            position: [0.0, 1.2, -1.5],
            orientation: [0.0, 0.0, 0.0, 1.0],
        };
        let DesktopShape::Cylinder {
            pose: axis,
            radius,
            central_angle,
            aspect_ratio,
        } = surface_layer_cylinder_shape(pose, [1.6, 0.9])
        else {
            panic!("expected cylinder");
        };
        assert!(close(radius, 1.36));
        assert!(close(axis.position[2], -1.5 + 1.36));
        assert!(close(central_angle, 1.6 / 1.36));
        assert!(close(aspect_ratio, 1.6 / 0.9));
    }
}
