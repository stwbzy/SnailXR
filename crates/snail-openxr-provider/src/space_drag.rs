//! World translation offset driven by the headset's space-drag gesture
//! (`SPACE_DRAG_V1`) for native OpenXR sessions.
//!
//! Mirrors `crates/snail-vrclient/src/space_drag.rs`: while `SPACE_DRAG_HOLD`
//! is active the tracked HMD and hand positions translate by
//! `offset0 - (left_raw - anchor)`. A rising edge on `SPACE_DRAG_RESET`
//! (double-tap of Left Menu) zeroes the offset and signals callers so they can
//! emit `XR_TYPE_EVENT_DATA_REFERENCE_SPACE_CHANGE_PENDING`.

use snail_core::{ReferenceSpaceGeneration, SessionId};

/// Identity of the reference space the offset belongs to. When it changes, the
/// offset is meaningless and drops back to zero.
pub(crate) type SpaceKey = (SessionId, ReferenceSpaceGeneration);

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SpaceDrag {
    offset: [f32; 3],
    anchor: [f32; 3],
    offset0: [f32; 3],
    key: Option<SpaceKey>,
    holding: bool,
    swallow_hold: bool,
    reset_was_set: bool,
    hold_was_set: bool,
}

impl SpaceDrag {
    /// Resets offset to zero and stops dragging. Remembers a still-held button
    /// so it does not re-anchor on the next frame.
    pub(crate) fn clear(&mut self) {
        self.offset = [0.0; 3];
        self.holding = false;
        self.swallow_hold = self.hold_was_set;
    }

    /// Feeds one live pose sample. Returns `(current_offset, reset_edge)` where
    /// `reset_edge` is true on the rising edge of `SPACE_DRAG_RESET`.
    pub(crate) fn update(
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
            // Untracked hand: freeze current offset until tracking returns.
            self.holding = false;
            return (self.offset, false);
        };
        if hold_edge || !self.holding {
            self.anchor = pos;
            self.offset0 = self.offset;
            self.holding = true;
            return (self.offset, false);
        }
        let next_offset =
            std::array::from_fn(|axis| self.offset0[axis] - (pos[axis] - self.anchor[axis]));
        if next_offset.iter().all(|v| v.is_finite()) {
            self.offset = next_offset;
        }
        (self.offset, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: SpaceKey = (SessionId::new(1), ReferenceSpaceGeneration::INITIAL);

    fn approx(a: [f32; 3], b: [f32; 3]) {
        for i in 0..3 {
            assert!((a[i] - b[i]).abs() < 1e-6, "{a:?} != {b:?}");
        }
    }

    #[test]
    fn drag_translates_and_reset_edge_zeroes_once() {
        let mut drag = SpaceDrag::default();
        let (off, reset) = drag.update(Some(KEY), true, false, Some([0.1, 1.0, 0.0]));
        approx(off, [0.0; 3]);
        assert!(!reset);

        let (off, reset) = drag.update(Some(KEY), true, false, Some([0.6, 0.8, 0.0]));
        approx(off, [-0.5, 0.2, 0.0]);
        assert!(!reset);

        // Release keeps the offset.
        let (off, reset) = drag.update(Some(KEY), false, false, Some([2.0, 2.0, 2.0]));
        approx(off, [-0.5, 0.2, 0.0]);
        assert!(!reset);

        // Double-tap reset zeroes offset and fires reset edge once.
        let (off, reset) = drag.update(Some(KEY), false, true, Some([2.0, 2.0, 2.0]));
        approx(off, [0.0; 3]);
        assert!(reset);

        // Sustained reset level does not re-fire reset edge.
        let (off, reset) = drag.update(Some(KEY), false, true, Some([2.0, 2.0, 2.0]));
        approx(off, [0.0; 3]);
        assert!(!reset);
    }

    #[test]
    fn reference_space_change_clears_offset() {
        let mut drag = SpaceDrag::default();
        drag.update(Some(KEY), true, false, Some([0.0; 3]));
        let (off, _) = drag.update(Some(KEY), true, false, Some([0.5, 0.0, 0.0]));
        approx(off, [-0.5, 0.0, 0.0]);

        let next_key = (
            SessionId::new(1),
            ReferenceSpaceGeneration::new(2).unwrap_or(ReferenceSpaceGeneration::INITIAL),
        );
        let (off, reset) = drag.update(Some(next_key), false, false, Some([0.5, 0.0, 0.0]));
        approx(off, [0.0; 3]);
        assert!(!reset);
    }
}
