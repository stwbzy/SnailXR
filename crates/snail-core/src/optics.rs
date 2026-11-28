//! Runtime-independent headset optical geometry (IPD and per-eye OpenXR FOV).

/// Physical optical parameters reported by the headset runtime.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadsetOptics {
    /// Physical interpupillary distance in meters (e.g. `0.058`, `0.063`, `0.068`).
    pub ipd_meters: f32,
    /// Left-eye OpenXR FOV angles in radians: `[angle_left, angle_right, angle_up, angle_down]`.
    pub left_fov_rad: [f32; 4],
    /// Right-eye OpenXR FOV angles in radians: `[angle_left, angle_right, angle_up, angle_down]`.
    pub right_fov_rad: [f32; 4],
}

impl HeadsetOptics {
    /// Minimum accepted physical IPD in meters (45 mm).
    pub const MIN_IPD_METERS: f32 = 0.045;
    /// Maximum accepted physical IPD in meters (85 mm).
    pub const MAX_IPD_METERS: f32 = 0.085;
    /// Maximum accepted half-FOV angle magnitude in radians (~86 degrees).
    pub const MAX_FOV_ANGLE_RAD: f32 = 1.5;

    /// Baseline Quest 3S panel optics used before a headset reports live values.
    pub const QUEST_3S_DEFAULT: Self = Self {
        ipd_meters: 0.064,
        left_fov_rad: [
            -0.855_211_3,
            std::f32::consts::FRAC_PI_4,
            0.837_758_06,
            -0.872_664_63,
        ],
        right_fov_rad: [
            -std::f32::consts::FRAC_PI_4,
            0.855_211_3,
            0.837_758_06,
            -0.872_664_63,
        ],
    };

    /// Validates that IPD and both per-eye FOV bounds are finite and physically plausible.
    pub fn is_valid(&self) -> bool {
        self.ipd_meters.is_finite()
            && (Self::MIN_IPD_METERS..=Self::MAX_IPD_METERS).contains(&self.ipd_meters)
            && fov_is_valid(self.left_fov_rad)
            && fov_is_valid(self.right_fov_rad)
    }

    /// True when IPD changed by more than 0.2 mm or any FOV angle by more than 0.001 rad.
    pub fn significantly_differs(&self, other: &Self) -> bool {
        if (self.ipd_meters - other.ipd_meters).abs() > 0.000_2 {
            return true;
        }
        self.left_fov_rad
            .iter()
            .zip(other.left_fov_rad.iter())
            .chain(self.right_fov_rad.iter().zip(other.right_fov_rad.iter()))
            .any(|(a, b)| (a - b).abs() > 0.001)
    }

    /// Left-eye FOV tangents `[tan(left), tan(right), tan(up), tan(down)]`.
    pub fn left_fov_tan(&self) -> [f32; 4] {
        self.left_fov_rad.map(f32::tan)
    }

    /// Right-eye FOV tangents `[tan(left), tan(right), tan(up), tan(down)]`.
    pub fn right_fov_tan(&self) -> [f32; 4] {
        self.right_fov_rad.map(f32::tan)
    }
}

impl Default for HeadsetOptics {
    fn default() -> Self {
        Self::QUEST_3S_DEFAULT
    }
}

fn fov_is_valid(fov: [f32; 4]) -> bool {
    let [left, right, up, down] = fov;
    fov.iter()
        .all(|v| v.is_finite() && v.abs() <= HeadsetOptics::MAX_FOV_ANGLE_RAD)
        && right - left >= 0.2
        && up - down >= 0.2
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_optics_are_valid_and_detect_ipd_or_fov_changes() {
        let base = HeadsetOptics::QUEST_3S_DEFAULT;
        assert!(base.is_valid());
        assert!(!base.significantly_differs(&base));

        let mut quest2_ipd3 = base;
        quest2_ipd3.ipd_meters = 0.068;
        assert!(quest2_ipd3.is_valid());
        assert!(quest2_ipd3.significantly_differs(&base));

        let mut invalid = base;
        invalid.ipd_meters = 0.01;
        assert!(!invalid.is_valid());

        let mut inverted_fov = base;
        inverted_fov.left_fov_rad[0] = 0.8;
        inverted_fov.left_fov_rad[1] = -0.8;
        assert!(!inverted_fov.is_valid());
    }
}
