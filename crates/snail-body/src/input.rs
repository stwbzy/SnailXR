//! One sample of tracked input for the body estimator.

use crate::math::Transform;

/// Headset and controller poses at one instant, in the standing tracking space
/// (floor at the calibration's `floor_y`). `None` means not tracked this sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyInput {
    /// Monotonic pose time in seconds. Only differences are used.
    pub time_s: f64,
    /// Eye midpoint (OpenXR view space origin).
    pub head: Option<Transform>,
    /// Grip poses.
    pub left_hand: Option<Transform>,
    pub right_hand: Option<Transform>,
}

impl BodyInput {
    /// Head-only input.
    pub fn head_only(time_s: f64, head: Transform) -> Self {
        Self {
            time_s,
            head: Some(head),
            left_hand: None,
            right_hand: None,
        }
    }

    /// Drops any pose that is not finite, so later stages only see clean data.
    pub fn sanitized(mut self) -> Self {
        let keep = |t: Option<Transform>| t.filter(Transform::is_finite);
        self.head = keep(self.head);
        self.left_hand = keep(self.left_hand);
        self.right_hand = keep(self.right_hand);
        self
    }
}
