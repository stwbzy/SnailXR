//! World offset driven by the headset's space-drag gesture (`SPACE_DRAG_V1`).
//!
//! The headset marks the left controller with two synthetic buttons while the
//! Menu button is held (`HOLD`) or after a double tap (`RESET`). While `HOLD` is
//! active the whole tracked world is translated by
//! `offset0 - (left_raw_pos - anchor)`, so the player appears to grab the
//! space and pull it. Only translation is applied (no yaw) and the offset is
//! applied at the output of tracking snapshots: the raw render pose echoed to
//! the headset and the shared pose slot are never touched.

use snail_core::SessionId;

/// Identity of the space the offset belongs to. When it changes the offset is
/// meaningless and drops back to zero.
pub type SpaceKey = (SessionId, u32);

/// Minimum Space Drag speed multiplier in percent (`1.0x`).
pub const SPACE_DRAG_SPEED_MIN_PERCENT: u32 = 100;
/// Maximum Space Drag speed multiplier in percent (`10.0x`).
pub const SPACE_DRAG_SPEED_MAX_PERCENT: u32 = 1000;
/// Step for Space Drag speed multiplier in percent (`0.5x`).
pub const SPACE_DRAG_SPEED_STEP_PERCENT: u32 = 50;
/// Default Space Drag speed multiplier in percent (`1.0x`).
pub const SPACE_DRAG_SPEED_DEFAULT_PERCENT: u32 = 100;
/// Minimum linear Space Drag scale factor (`1.0x`).
pub const SPACE_DRAG_SCALE_MIN: f32 = 1.0;
/// Maximum linear Space Drag scale factor (`10.0x`).
pub const SPACE_DRAG_SCALE_MAX: f32 = 10.0;

#[derive(Clone, Copy, Debug)]
pub struct SpaceDrag {
    offset: [f32; 3],
    anchor: [f32; 3],
    offset0: [f32; 3],
    key: Option<SpaceKey>,
    scale: f32,
    holding: bool,
    swallow_hold: bool,
    reset_was_set: bool,
    hold_was_set: bool,
}

impl Default for SpaceDrag {
    fn default() -> Self {
        Self {
            offset: [0.0; 3],
            anchor: [0.0; 3],
            offset0: [0.0; 3],
            key: None,
            scale: SPACE_DRAG_SCALE_MIN,
            holding: false,
            swallow_hold: false,
            reset_was_set: false,
            hold_was_set: false,
        }
    }
}

impl SpaceDrag {
    /// Current translation to add to every tracked position.
    pub fn offset(&self) -> [f32; 3] {
        self.offset
    }

    /// Current linear drag speed multiplier (`1.0..=10.0`).
    pub fn scale(&self) -> f32 {
        self.scale
    }

    /// Updates the linear drag speed multiplier (clamped to `1.0..=10.0`).
    /// Changing it mid-drag re-anchors cleanly on the next frame without jumping.
    pub fn set_scale(&mut self, scale: f32) {
        if !scale.is_finite() {
            return;
        }
        let clamped = scale.clamp(SPACE_DRAG_SCALE_MIN, SPACE_DRAG_SCALE_MAX);
        if (clamped - self.scale).abs() > 1e-6 {
            self.scale = clamped;
            if self.holding {
                self.holding = false;
            }
        }
    }

    /// Back to zero and not dragging. The held button state is remembered so a
    /// hold that is still down does not re-anchor on the next frame.
    pub fn clear(&mut self) {
        self.offset = [0.0; 3];
        self.holding = false;
        self.swallow_hold = self.hold_was_set;
    }

    /// Feeds one frame. `key` is the space identity of a live pose (`None`
    /// when the pose is held from grace or invalid and nothing can be said),
    /// `left_raw` the left controller position before any local transform
    /// (`None` when it is not tracked: the drag freezes).
    pub fn update(
        &mut self,
        key: Option<SpaceKey>,
        hold: bool,
        reset: bool,
        left_raw: Option<[f32; 3]>,
    ) -> [f32; 3] {
        self.update_with_reset_edge(key, hold, reset, left_raw).0
    }

    /// Like [`Self::update`], also returning `true` on the rising edge of
    /// `reset` so OpenXR runtimes can emit `ReferenceSpaceChangePending`.
    pub fn update_with_reset_edge(
        &mut self,
        key: Option<SpaceKey>,
        hold: bool,
        reset: bool,
        left_raw: Option<[f32; 3]>,
    ) -> ([f32; 3], bool) {
        if let Some(key) = key {
            if self.key.is_some_and(|k| k != key) {
                self.clear();
            }
            self.key = Some(key);
        }

        let reset_edge = reset && !self.reset_was_set;
        let hold_edge = hold && !self.hold_was_set;
        self.reset_was_set = reset;
        self.hold_was_set = hold;

        if reset_edge {
            self.clear();
            return (self.offset, true);
        }
        if !hold {
            self.holding = false;
            self.swallow_hold = false;
            return (self.offset, false);
        }
        if self.swallow_hold {
            return (self.offset, false);
        }
        let Some(pos) = left_raw.filter(|p| p.iter().all(|v| v.is_finite())) else {
            // Untracked hand: freeze where we are. A later re-acquire while
            // still holding anchors again so the world does not jump.
            self.holding = false;
            return (self.offset, false);
        };
        if hold_edge || !self.holding {
            self.anchor = pos;
            self.offset0 = self.offset;
            self.holding = true;
            return (self.offset, false);
        }
        let next_offset = std::array::from_fn(|axis| {
            self.offset0[axis] - (pos[axis] - self.anchor[axis]) * self.scale
        });
        if next_offset.iter().all(|v| v.is_finite()) {
            self.offset = next_offset;
        }
        (self.offset, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: SpaceKey = (SessionId::new(1), 1);

    fn approx(a: [f32; 3], b: [f32; 3]) {
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 1e-6, "{a:?} != {b:?}");
        }
    }

    #[test]
    fn drag_moves_the_world_against_the_hand_and_keeps_it_on_release() {
        let mut d = SpaceDrag::default();
        approx(d.update(Some(KEY), false, false, Some([0.0; 3])), [0.0; 3]);
        // Press: anchor at the hand, no jump.
        approx(
            d.update(Some(KEY), true, false, Some([0.1, 1.0, 0.0])),
            [0.0; 3],
        );
        // Hand moves +0.5 on x and -0.2 on y: the world goes the opposite way.
        approx(
            d.update(Some(KEY), true, false, Some([0.6, 0.8, 0.0])),
            [-0.5, 0.2, 0.0],
        );
        // Release keeps the offset.
        approx(
            d.update(Some(KEY), false, false, Some([2.0, 2.0, 2.0])),
            [-0.5, 0.2, 0.0],
        );
        // A second drag starts from the kept offset.
        approx(
            d.update(Some(KEY), true, false, Some([1.0, 1.0, 1.0])),
            [-0.5, 0.2, 0.0],
        );
        approx(
            d.update(Some(KEY), true, false, Some([1.0, 1.0, 1.5])),
            [-0.5, 0.2, -0.5],
        );
    }

    #[test]
    fn reset_edge_zeroes_the_offset_once() {
        let mut d = SpaceDrag::default();
        assert!(
            !d.update_with_reset_edge(Some(KEY), true, false, Some([0.0; 3]))
                .1
        );
        assert!(
            !d.update_with_reset_edge(Some(KEY), true, false, Some([1.0, 0.0, 0.0]))
                .1
        );
        assert_ne!(d.offset(), [0.0; 3]);
        let (off, edge) = d.update_with_reset_edge(Some(KEY), false, true, Some([0.0; 3]));
        approx(off, [0.0; 3]);
        assert!(edge);
        // Level still held on the next frames: no second reset, offset stays 0.
        let (off, edge) = d.update_with_reset_edge(Some(KEY), false, true, Some([0.0; 3]));
        approx(off, [0.0; 3]);
        assert!(!edge);
        // A new drag works afterwards.
        d.update(Some(KEY), false, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([-1.0, 0.0, 0.0]));
        approx(d.offset(), [1.0, 0.0, 0.0]);
    }

    #[test]
    fn generation_or_session_change_drops_the_offset() {
        let mut d = SpaceDrag::default();
        d.update(Some(KEY), true, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([1.0, 0.0, 0.0]));
        d.update(Some(KEY), false, false, None);
        assert_ne!(d.offset(), [0.0; 3]);
        approx(
            d.update(Some((SessionId::new(1), 2)), false, false, None),
            [0.0; 3],
        );
        d.update(Some((SessionId::new(1), 2)), true, false, Some([0.0; 3]));
        d.update(
            Some((SessionId::new(1), 2)),
            true,
            false,
            Some([1.0, 0.0, 0.0]),
        );
        assert_ne!(d.offset(), [0.0; 3]);
        approx(
            d.update(Some((SessionId::new(2), 2)), false, false, None),
            [0.0; 3],
        );
    }

    #[test]
    fn untracked_hand_freezes_and_reanchors_without_jumping() {
        let mut d = SpaceDrag::default();
        d.update(Some(KEY), true, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([0.4, 0.0, 0.0]));
        approx(d.offset(), [-0.4, 0.0, 0.0]);
        approx(d.update(Some(KEY), true, false, None), [-0.4, 0.0, 0.0]);
        // Hand comes back somewhere else: no jump, drag resumes from there.
        approx(
            d.update(Some(KEY), true, false, Some([5.0, 0.0, 0.0])),
            [-0.4, 0.0, 0.0],
        );
        approx(
            d.update(Some(KEY), true, false, Some([5.1, 0.0, 0.0])),
            [-0.5, 0.0, 0.0],
        );
        // Non-finite position also freezes.
        approx(
            d.update(Some(KEY), true, false, Some([f32::NAN, 0.0, 0.0])),
            [-0.5, 0.0, 0.0],
        );
    }

    #[test]
    fn missing_key_keeps_the_offset() {
        let mut d = SpaceDrag::default();
        d.update(Some(KEY), true, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([1.0, 0.0, 0.0]));
        approx(d.update(None, false, false, None), [-1.0, 0.0, 0.0]);
    }

    #[test]
    fn key_change_or_reset_while_holding_swallows_until_release() {
        let mut d = SpaceDrag::default();
        d.update(Some(KEY), true, false, Some([0.0; 3]));
        d.update(Some(KEY), true, false, Some([0.4, 0.0, 0.0]));
        approx(d.offset(), [-0.4, 0.0, 0.0]);
        // Generation changes while hold stays down: resets to 0 and stays 0 until released.
        let key2 = (SessionId::new(1), 2);
        approx(
            d.update(Some(key2), true, false, Some([0.5, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([1.2, 0.0, 0.0])),
            [0.0; 3],
        );
        // Release and press again starts dragging from the new anchor.
        approx(
            d.update(Some(key2), false, false, Some([1.2, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([1.2, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([1.5, 0.0, 0.0])),
            [-0.3, 0.0, 0.0],
        );

        // Reset edge while hold stays true also swallows until hold is released.
        approx(
            d.update(Some(key2), true, true, Some([2.0, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([3.0, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), false, false, Some([3.0, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([3.0, 0.0, 0.0])),
            [0.0; 3],
        );
        approx(
            d.update(Some(key2), true, false, Some([3.2, 0.0, 0.0])),
            [-0.2, 0.0, 0.0],
        );
    }

    #[test]
    fn scale_multiplies_hand_delta_and_reanchors_cleanly_mid_drag() {
        let mut d = SpaceDrag::default();
        assert_eq!(d.scale(), 1.0);
        d.set_scale(3.0);
        assert_eq!(d.scale(), 3.0);

        approx(
            d.update(Some(KEY), true, false, Some([0.0, 1.0, 0.0])),
            [0.0; 3],
        );
        // Hand moves +0.2 in X, -0.1 in Y -> world shifts -0.6 in X, +0.3 in Y.
        approx(
            d.update(Some(KEY), true, false, Some([0.2, 0.9, 0.0])),
            [-0.6, 0.3, 0.0],
        );

        // Changing scale mid-drag re-anchors at the next sample without jumping.
        d.set_scale(10.0);
        approx(
            d.update(Some(KEY), true, false, Some([0.2, 0.9, 0.0])),
            [-0.6, 0.3, 0.0],
        );
        approx(
            d.update(Some(KEY), true, false, Some([0.3, 0.9, 0.0])),
            [-1.6, 0.3, 0.0],
        );

        // Out-of-range or non-finite values are clamped / ignored safely.
        d.set_scale(f32::NAN);
        assert_eq!(d.scale(), 10.0);
        d.set_scale(0.1);
        assert_eq!(d.scale(), 1.0);
        d.set_scale(42.0);
        assert_eq!(d.scale(), 10.0);
    }
}
