//! Fixed controlled-PCVR profile, not a measured headset optical calibration.
use snail_core::{FoveationParams, Pose};

/// Raw Quest LOCAL head used to render these pixels. PC alignment transforms
/// the scene, not this compositor-space provenance. Never replace with a newer head.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DecodedStereoProjection {
    head: Pose,
    headset_fov: bool,
    ipd_meters: f32,
    foveation: Option<FoveationParams>,
}

impl DecodedStereoProjection {
    pub fn new(mut head: Pose) -> Option<Self> {
        let norm: f32 = head.orientation.iter().map(|v| v * v).sum();
        if head
            .position
            .iter()
            .chain(head.orientation.iter())
            .any(|v| !v.is_finite())
            || (norm - 1.0).abs() > 0.01
        {
            return None;
        }
        head.orientation = head.orientation.map(|v| v / norm.sqrt());
        Some(Self {
            head,
            headset_fov: false,
            ipd_meters: 0.064,
            foveation: None,
        })
    }

    pub const fn with_headset_fov(mut self, enabled: bool) -> Self {
        self.headset_fov = enabled;
        self
    }

    pub fn with_ipd_meters(mut self, ipd_meters: f32) -> Self {
        if ipd_meters.is_finite() && (0.045..=0.085).contains(&ipd_meters) {
            self.ipd_meters = ipd_meters;
        }
        self
    }

    /// Warp of these pixels (foveated encoding, `StreamStart.foveation`);
    /// invalid parameters are ignored.
    pub fn with_foveation(mut self, foveation: Option<FoveationParams>) -> Self {
        self.foveation = foveation.filter(FoveationParams::is_valid);
        self
    }

    /// The warp to undo when presenting these pixels.
    pub const fn foveation(self) -> Option<FoveationParams> {
        self.foveation
    }

    pub const fn uses_headset_fov(self) -> bool {
        self.headset_fov
    }

    /// Head these pixels were rendered from and the distance between its eyes.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) const fn head_and_ipd(self) -> (Pose, f32) {
        (self.head, self.ipd_meters)
    }

    pub fn eye_pose(self, eye: usize) -> Option<Pose> {
        let half = self.ipd_meters * 0.5;
        let x = match eye {
            0 => -half,
            1 => half,
            _ => return None,
        };
        let [qx, qy, qz, qw] = self.head.orientation;
        // Rotate the nominal +/-32 mm local-X eye offset by the rendered head.
        let offset = [
            (1.0 - 2.0 * (qy * qy + qz * qz)) * x,
            2.0 * (qx * qy + qw * qz) * x,
            2.0 * (qx * qz - qw * qy) * x,
        ];
        Some(Pose {
            position: std::array::from_fn(|i| self.head.position[i] + offset[i]),
            ..self.head
        })
    }

    pub const fn fov(self) -> [f32; 4] {
        [-0.7, 0.7, 0.7, -0.7]
    }

    pub const fn source_x_range(self, eye: usize, image_width: u32) -> Option<(i32, i32)> {
        if image_width < 2 || !image_width.is_multiple_of(2) || image_width > i32::MAX as u32 {
            return None;
        }
        let width = image_width as i32;
        let half = width / 2;
        match eye {
            0 => Some((0, half)),
            1 => Some((half, width)),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stereo_uses_rendered_head_and_never_duplicates_the_image() {
        let mut head = Pose::IDENTITY;
        head.position = [1.0, 2.0, 3.0];
        head.orientation = [
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
            0.0,
            std::f32::consts::FRAC_1_SQRT_2,
        ];
        let projection = DecodedStereoProjection::new(head).unwrap();
        let left = projection.eye_pose(0).unwrap();
        let right = projection.eye_pose(1).unwrap();
        assert!((left.position[2] - 3.032).abs() < 0.0001);
        assert!((right.position[2] - 2.968).abs() < 0.0001);
        let wide = projection.with_ipd_meters(0.068);
        assert!((wide.eye_pose(0).unwrap().position[2] - 3.034).abs() < 0.0001);
        assert!((wide.eye_pose(1).unwrap().position[2] - 2.966).abs() < 0.0001);
        assert_eq!(projection.source_x_range(0, 640), Some((0, 320)));
        assert_eq!(projection.source_x_range(1, 640), Some((320, 640)));
        assert_eq!(projection.source_x_range(0, 2_560), Some((0, 1_280)));
        assert_eq!(projection.source_x_range(1, 2_560), Some((1_280, 2_560)));
        assert_eq!(projection.source_x_range(0, 641), None);
        assert_eq!(projection.source_x_range(0, 0), None);
        assert!(projection.eye_pose(2).is_none());
        assert_eq!(projection.fov(), [-0.7, 0.7, 0.7, -0.7]);
    }
    #[test]
    fn malformed_head_is_rejected_before_native_conversion() {
        let mut head = Pose::IDENTITY;
        head.orientation = [0.0; 4];
        assert!(DecodedStereoProjection::new(head).is_none());
        head = Pose::IDENTITY;
        head.position[0] = f32::NAN;
        assert!(DecodedStereoProjection::new(head).is_none());
    }
}
