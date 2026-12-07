//! Sub-pixel jitter that SnailXR injects from its own OpenVR runtime, so the
//! game samples a different point of each render pixel every frame.
//!
//! Two ways to apply the same offset (plan HSAA-1 decides which one VRChat
//! honours):
//!
//! - [`jitter_tangents`]: shift the frustum returned by `GetProjectionRaw`.
//!   Exact everywhere, but only works if the game re-reads the projection.
//! - [`jitter_rotation`]: rotate the pose by a fraction of a pixel. The game
//!   always reads the pose, and the reprojection undoes the rotation exactly
//!   because HSAA maps pixels through the real render orientation.
//!
//! Offsets are in render pixels and stay inside `±½ px` (decision 4 of the
//! plan: imperceptible, see [`angular_amplitude_deg`]).

use snail_ssw::{EyeIntrinsics, Quat};

/// Largest offset on either axis, in render pixels.
pub const MAX_AMPLITUDE_PX: f32 = 0.5;

/// Default number of phases before the sequence repeats.
pub const DEFAULT_PHASES: u32 = 16;

/// Shorter phase cycle for live streaming at low render scales (faster
/// sub-pixel convergence at 20–50 % without noticeable flicker).
pub const LIVE_PHASES: u32 = 8;

/// Radical inverse of `index` in `base` (the Halton sequence), in `[0, 1)`.
pub fn halton(mut index: u32, base: u32) -> f32 {
    debug_assert!(base >= 2);
    let mut f = 1.0f32;
    let mut r = 0.0f32;
    while index > 0 {
        f /= base as f32;
        r += f * (index % base) as f32;
        index /= base;
    }
    r
}

/// One frame's offset in render pixels: the pixel center `(i + ½, j + ½)` of
/// the jittered render samples the unjittered position `(i + ½ + x, j + ½ + y)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Jitter {
    /// Horizontal offset, `+` = right.
    pub x: f32,
    /// Vertical offset, `+` = down.
    pub y: f32,
}

impl Jitter {
    /// No offset.
    pub const ZERO: Self = Self { x: 0.0, y: 0.0 };

    /// Same offset scaled by `amplitude` (`0..=1` of [`MAX_AMPLITUDE_PX`]).
    pub fn scaled(self, amplitude: f32) -> Self {
        let a = amplitude.clamp(0.0, 1.0);
        Self {
            x: self.x * a,
            y: self.y * a,
        }
    }
}

/// Repeating Halton(2, 3) sequence centred on zero.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JitterSequence {
    phases: u32,
    next: u32,
}

impl JitterSequence {
    /// Sequence of `phases` offsets (clamped to `1..=256`).
    pub fn new(phases: u32) -> Self {
        Self {
            phases: phases.clamp(1, 256),
            next: 0,
        }
    }

    /// Number of phases.
    pub const fn phases(&self) -> u32 {
        self.phases
    }

    /// Offset of phase `i` (wrapped).
    pub fn at(&self, i: u32) -> Jitter {
        if self.phases == 1 {
            return Jitter::ZERO;
        }
        // Skip index 0 (it is the corner, 0/0) like most low-discrepancy use.
        let k = i % self.phases + 1;
        Jitter {
            x: halton(k, 2) - 0.5,
            y: halton(k, 3) - 0.5,
        }
    }

    /// Next offset; advances the phase.
    pub fn advance(&mut self) -> Jitter {
        let j = self.at(self.next);
        self.next = (self.next + 1) % self.phases;
        j
    }
}

impl Default for JitterSequence {
    fn default() -> Self {
        Self::new(DEFAULT_PHASES)
    }
}

/// Frustum to hand to the game so its pixel centers land on the jittered
/// positions. Spans (and so the pixel size) do not change.
pub fn jitter_tangents(k: EyeIntrinsics, j: Jitter) -> EyeIntrinsics {
    let du = (k.tan_right - k.tan_left) / k.width as f32;
    let dv = (k.tan_up - k.tan_down) / k.height as f32;
    EyeIntrinsics {
        tan_left: k.tan_left + j.x * du,
        tan_right: k.tan_right + j.x * du,
        tan_up: k.tan_up - j.y * dv,
        tan_down: k.tan_down - j.y * dv,
        ..k
    }
}

/// Small rotation `q_j` such that rendering with orientation `head * q_j`
/// moves the image-center sample by `j`. HSAA must be given that render
/// orientation; the headset and SSW keep using `head`.
pub fn jitter_rotation(k: EyeIntrinsics, j: Jitter) -> Quat {
    let cx = k.width as f32 * 0.5;
    let cy = k.height as f32 * 0.5;
    let a = normalize(k.ray(cx, cy));
    let b = normalize(k.ray(cx + j.x, cy + j.y));
    shortest_arc(a, b)
}

/// Angle in degrees by which a jitter moves the line of sight (for the
/// imperceptibility check of HSAA-1).
pub fn angular_amplitude_deg(k: EyeIntrinsics, j: Jitter) -> f32 {
    let cx = k.width as f32 * 0.5;
    let cy = k.height as f32 * 0.5;
    let a = normalize(k.ray(cx, cy));
    let b = normalize(k.ray(cx + j.x, cy + j.y));
    dot(a, b).clamp(-1.0, 1.0).acos().to_degrees()
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(v: [f32; 3]) -> [f32; 3] {
    let n = dot(v, v).sqrt();
    v.map(|c| c / n)
}

/// Rotation taking unit `a` onto unit `b` (they are never opposite here).
fn shortest_arc(a: [f32; 3], b: [f32; 3]) -> Quat {
    let c = [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ];
    let w = 1.0 + dot(a, b);
    Quat([c[0], c[1], c[2], w])
        .normalized()
        .unwrap_or(Quat::IDENTITY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::{EyeView, ViewMap};

    #[test]
    fn halton_matches_known_values() {
        assert_eq!(halton(1, 2), 0.5);
        assert_eq!(halton(2, 2), 0.25);
        assert_eq!(halton(3, 2), 0.75);
        assert!((halton(1, 3) - 1.0 / 3.0).abs() < 1e-6);
        assert!((halton(4, 3) - 4.0 / 9.0).abs() < 1e-6);
    }

    #[test]
    fn sequence_is_bounded_centred_and_repeats() {
        let mut s = JitterSequence::new(16);
        let first: Vec<_> = (0..16).map(|_| s.advance()).collect();
        assert_eq!(s.advance(), first[0]);
        let (mut mx, mut my) = (0.0, 0.0);
        for j in &first {
            assert!(j.x.abs() < MAX_AMPLITUDE_PX && j.y.abs() < MAX_AMPLITUDE_PX);
            mx += j.x / 16.0;
            my += j.y / 16.0;
        }
        assert!(mx.abs() < 0.07 && my.abs() < 0.07, "{mx} {my}");
        assert_eq!(JitterSequence::new(1).advance(), Jitter::ZERO);
    }

    #[test]
    fn projection_jitter_moves_every_pixel_center() {
        let k = EyeIntrinsics {
            tan_left: -1.1,
            tan_right: 0.9,
            tan_up: 1.0,
            tan_down: -1.2,
            width: 160,
            height: 176,
        };
        let j = Jitter { x: 0.3, y: -0.2 };
        let kj = jitter_tangents(k, j);
        for (x, y) in [(0.5, 0.5), (80.5, 88.5), (159.5, 175.5)] {
            let jittered = kj.ray(x, y);
            let want = k.ray(x + j.x, y + j.y);
            assert!((jittered[0] - want[0]).abs() < 1e-5);
            assert!((jittered[1] - want[1]).abs() < 1e-5);
        }
    }

    #[test]
    fn rotation_jitter_moves_the_center_sample_and_is_tiny() {
        let k = EyeIntrinsics::symmetric(1.0, 320, 360);
        let j = Jitter { x: 0.4, y: 0.25 };
        let head = Quat::from_axis_angle([0.0, 1.0, 0.0], 0.3);
        let render = EyeView::new(head * jitter_rotation(k, j), k);
        let unjittered = EyeView::new(head, k);
        // The render's center pixel looks where the unjittered view's
        // center + j looks.
        let p = ViewMap::new(&render, &unjittered)
            .map(160.0, 180.0)
            .unwrap();
        assert!(
            (p[0] - 160.4).abs() < 1e-3 && (p[1] - 180.25).abs() < 1e-3,
            "{p:?}"
        );
        // 20 % of a Quest 3S eye (320 px over ~90°): the worst corner of the
        // pattern moves the line of sight ~0.25°; at 50 % it is ~0.1°.
        let deg = angular_amplitude_deg(k, Jitter { x: 0.5, y: 0.5 });
        assert!(deg > 0.2 && deg < 0.3, "{deg}");
        let deg50 = angular_amplitude_deg(k.scaled_to(800, 900), Jitter { x: 0.5, y: 0.5 });
        assert!(deg50 < 0.11, "{deg50}");
    }
}
