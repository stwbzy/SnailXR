//! Which source feeds the body trackers the game sees (plan
//! `TRACKING_BUBBLE_PLAN.md` §1): nothing, the estimator or Meta's body
//! tracking (both in [`crate::body::BodyService`]), physical trackers from SlimeVR
//! ([`crate::slimevr::SlimeVrBridge`]), or Standable
//! ([`crate::standable::StandableBridge`]).
//!
//! Producers write the same Canal A v3 body block
//! ([`LatestPoseInputSlot::try_publish_body`]). Without a referee they
//! overwrite each other: bridges clear the block when they lose a session
//! and the estimator rewrites it on every head sample. [`BodySourceGate`]
//! lets only the active source write; switching publishes one empty block so
//! `snail-vrclient` deactivates the old trackers before the new source fills
//! the block.
//!
//! [`RealFbtDetector`] is the optional "switch to SlimeVR when physical
//! trackers show up" rule (setting 39). It never turns the estimator on.

use std::sync::atomic::{AtomicU32, AtomicU8, Ordering};
use std::sync::{Mutex, TryLockError};
use std::time::{Duration, Instant};

use snail_local_ipc::{BodySnapshot, LatestPoseInputSlot, SlotError};

/// Setting 38 (`body_source`), in wire order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[repr(u8)]
pub enum BodySource {
    /// No body trackers.
    #[default]
    Off = 0,
    /// Trackers estimated from the headset and controllers.
    Estimated = 1,
    /// Physical trackers through SlimeVR.
    SlimeVr = 2,
    /// Virtual trackers computed by Standable FBE.
    Standable = 3,
    /// Meta body tracking from the headset, supervised here (plan
    /// `FBT_META_XR_PLAN.md`).
    Meta = 4,
}

impl BodySource {
    pub const ALL: [Self; 5] = [
        Self::Off,
        Self::Estimated,
        Self::SlimeVr,
        Self::Standable,
        Self::Meta,
    ];

    pub fn from_index(index: u8) -> Option<Self> {
        Self::ALL.get(usize::from(index)).copied()
    }

    pub const fn index(self) -> u8 {
        self as u8
    }

    /// `server.conf` / console name.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Estimated => "estimated",
            Self::SlimeVr => "slimevr",
            Self::Standable => "standable",
            Self::Meta => "meta",
        }
    }
}

/// Only the active [`BodySource`] may write the body block.
#[derive(Debug)]
pub struct BodySourceGate {
    /// Held while publishing, so a switch never interleaves with a stale
    /// producer's write.
    lock: Mutex<()>,
    active: AtomicU8,
    /// Bumped on every switch: producers republish their current state when
    /// it changes (SlimeVR only publishes when its trackers move).
    generation: AtomicU32,
    /// Set if clearing the slot on switch hit `SlotError::Busy`, so the next
    /// flush finishes wiping stale trackers even when switching to `Off`.
    pending_clear: std::sync::atomic::AtomicBool,
}

impl BodySourceGate {
    pub fn new(active: BodySource) -> Self {
        Self {
            lock: Mutex::new(()),
            active: AtomicU8::new(active.index()),
            generation: AtomicU32::new(0),
            pending_clear: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn active(&self) -> BodySource {
        BodySource::from_index(self.active.load(Ordering::Acquire)).unwrap_or_default()
    }

    pub fn generation(&self) -> u32 {
        self.generation.load(Ordering::Acquire)
    }

    fn clear_with(&self, mut clear: impl FnMut() -> Result<(), SlotError>) {
        for attempt in 0..16 {
            match clear() {
                Err(SlotError::Busy) => {
                    if attempt < 4 {
                        std::thread::yield_now();
                    } else {
                        std::thread::sleep(Duration::from_micros(50));
                    }
                }
                _ => {
                    self.pending_clear.store(false, Ordering::Release);
                    return;
                }
            }
        }
        self.pending_clear.store(true, Ordering::Release);
    }

    /// Switches the source. On a change the block is emptied (and if the slot
    /// stays busy across retries, [`Self::flush_pending`] completes the clear
    /// without blocking tracking). Returns whether the source changed.
    pub fn set(&self, source: BodySource, slot: &LatestPoseInputSlot) -> bool {
        let _guard = self.lock.lock().unwrap_or_else(|e| e.into_inner());
        if self.active() == source {
            return false;
        }
        self.active.store(source.index(), Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        self.clear_with(|| slot.try_publish_body(BodySnapshot::EMPTY));
        true
    }

    /// Retries a clear left pending by a `Busy` slot during [`Self::set`].
    pub fn flush_pending(&self, slot: &LatestPoseInputSlot) {
        if !self.pending_clear.load(Ordering::Acquire) {
            return;
        }
        let _guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if self.pending_clear.load(Ordering::Acquire)
            && !matches!(
                slot.try_publish_body(BodySnapshot::EMPTY),
                Err(SlotError::Busy)
            )
        {
            self.pending_clear.store(false, Ordering::Release);
        }
    }

    /// Publishes `snapshot` for `source`. `Ok(false)` when `source` is not the
    /// active one (nothing written) or a switch is in progress (try again on
    /// the next sample). Never blocks.
    pub fn publish(
        &self,
        source: BodySource,
        slot: &LatestPoseInputSlot,
        snapshot: BodySnapshot,
    ) -> Result<bool, SlotError> {
        let _guard = match self.lock.try_lock() {
            Ok(guard) => guard,
            Err(TryLockError::WouldBlock) => return Ok(false),
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if self.active() != source {
            return Ok(false);
        }
        let res = slot.try_publish_body(snapshot);
        if res.is_ok() {
            self.pending_clear.store(false, Ordering::Release);
        }
        res.map(|()| true)
    }
}

/// How long physical trackers must be present before switching to them.
pub const REAL_FBT_SETTLE: Duration = Duration::from_secs(1);

/// Setting 39 (`body_auto_real`): switches to SlimeVR when physical trackers
/// appear, never back to the estimator.
#[derive(Debug, Default)]
pub struct RealFbtDetector {
    present_since: Option<Instant>,
    /// Already acted on (or the user chose another source) while these
    /// trackers are present: wait until they go away and come back.
    handled: bool,
}

impl RealFbtDetector {
    /// One tick: `physical` = SlimeVR trackers currently connected. Returns
    /// the source to switch to, if any.
    pub fn tick(
        &mut self,
        now: Instant,
        enabled: bool,
        physical: u8,
        current: BodySource,
    ) -> Option<BodySource> {
        if physical == 0 {
            self.present_since = None;
            self.handled = false;
            return None;
        }
        let since = *self.present_since.get_or_insert(now);
        if self.handled || !enabled {
            return None;
        }
        if matches!(current, BodySource::SlimeVr | BodySource::Standable) {
            // Already on an external FBT source: nothing to do until the
            // trackers come back after going away.
            self.handled = true;
            return None;
        }
        if now.saturating_duration_since(since) < REAL_FBT_SETTLE {
            return None;
        }
        self.handled = true;
        Some(BodySource::SlimeVr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_local_ipc::{body_flags, body_roles, BodyTrackerState};

    use crate::body::tests::slot;

    fn body(slot: &LatestPoseInputSlot) -> BodySnapshot {
        slot.try_snapshot_body().unwrap()
    }

    fn one_tracker() -> BodySnapshot {
        let mut snapshot = BodySnapshot {
            revision: 1,
            count: 1,
            ..BodySnapshot::EMPTY
        };
        snapshot.trackers[0] = BodyTrackerState {
            role: body_roles::WAIST,
            flags: body_flags::VALID,
            pose: snail_core::Pose::IDENTITY,
            confidence: 1.0,
        };
        snapshot
    }

    #[test]
    fn only_the_active_source_writes() {
        let slot = slot();
        let gate = BodySourceGate::new(BodySource::Estimated);
        assert_eq!(
            gate.publish(BodySource::SlimeVr, &slot, BodySnapshot::EMPTY),
            Ok(false)
        );
        assert_eq!(
            gate.publish(BodySource::Estimated, &slot, one_tracker()),
            Ok(true)
        );
        // A late SlimeVR "clear" no longer wipes the estimated trackers.
        assert_eq!(
            gate.publish(BodySource::SlimeVr, &slot, BodySnapshot::EMPTY),
            Ok(false)
        );
        assert_eq!(body(&slot).count, 1);
    }

    #[test]
    fn switching_empties_the_block_once_and_bumps_the_generation() {
        let slot = slot();
        let gate = BodySourceGate::new(BodySource::Estimated);
        gate.publish(BodySource::Estimated, &slot, one_tracker())
            .unwrap();
        let before = gate.generation();
        assert!(gate.set(BodySource::SlimeVr, &slot));
        assert_eq!(body(&slot).count, 0);
        assert_eq!(gate.generation(), before + 1);
        assert!(!gate.set(BodySource::SlimeVr, &slot), "no change");
        assert_eq!(gate.generation(), before + 1);
        assert_eq!(
            gate.publish(BodySource::Estimated, &slot, one_tracker()),
            Ok(false)
        );
        assert_eq!(gate.active(), BodySource::SlimeVr);
    }

    #[test]
    fn detector_switches_to_slimevr_after_a_second_and_never_back() {
        let t0 = Instant::now();
        let mut d = RealFbtDetector::default();
        assert_eq!(d.tick(t0, true, 0, BodySource::Estimated), None);
        assert_eq!(d.tick(t0, true, 3, BodySource::Estimated), None);
        let later = t0 + REAL_FBT_SETTLE;
        assert_eq!(
            d.tick(later, true, 3, BodySource::Estimated),
            Some(BodySource::SlimeVr)
        );
        // Trackers go away: stay on SlimeVR (no switch to the estimator).
        assert_eq!(d.tick(later, true, 0, BodySource::SlimeVr), None);
        assert_eq!(
            d.tick(later + REAL_FBT_SETTLE * 5, true, 0, BodySource::SlimeVr),
            None
        );
    }

    #[test]
    fn detector_respects_a_manual_choice_until_the_trackers_come_back() {
        let t0 = Instant::now();
        let mut d = RealFbtDetector::default();
        d.tick(t0, true, 2, BodySource::Off);
        assert_eq!(
            d.tick(t0 + REAL_FBT_SETTLE, true, 2, BodySource::Off),
            Some(BodySource::SlimeVr)
        );
        // The user picks the estimator by hand while the trackers stay on.
        let t1 = t0 + REAL_FBT_SETTLE * 3;
        assert_eq!(d.tick(t1, true, 2, BodySource::Estimated), None);
        assert_eq!(
            d.tick(t1 + REAL_FBT_SETTLE * 10, true, 2, BodySource::Estimated),
            None
        );
        // Unplugged and plugged again: the rule applies once more.
        d.tick(t1, true, 0, BodySource::Estimated);
        d.tick(t1, true, 2, BodySource::Estimated);
        assert_eq!(
            d.tick(t1 + REAL_FBT_SETTLE, true, 2, BodySource::Estimated),
            Some(BodySource::SlimeVr)
        );
    }

    #[test]
    fn detector_off_or_already_on_slimevr_does_nothing() {
        let t0 = Instant::now();
        let mut d = RealFbtDetector::default();
        assert_eq!(d.tick(t0, false, 4, BodySource::Off), None);
        assert_eq!(
            d.tick(t0 + REAL_FBT_SETTLE, false, 4, BodySource::Off),
            None
        );
        let mut d = RealFbtDetector::default();
        assert_eq!(d.tick(t0, true, 4, BodySource::SlimeVr), None);
        // Standable stays active when physical trackers appear.
        let mut d = RealFbtDetector::default();
        assert_eq!(d.tick(t0, true, 4, BodySource::Standable), None);
        // Picking Off by hand afterwards is respected.
        assert_eq!(
            d.tick(t0 + REAL_FBT_SETTLE * 2, true, 4, BodySource::Off),
            None
        );
    }

    #[test]
    fn a_gated_slimevr_clear_leaves_the_estimated_trackers_alone() {
        use std::sync::Arc;
        let slot = Arc::new(slot());
        let gate = Arc::new(BodySourceGate::new(BodySource::Estimated));
        let bridge = crate::slimevr::SlimeVrBridge::start_gated_with_candidates(
            Arc::clone(&slot),
            Arc::clone(&gate),
            Vec::new(),
        );
        gate.publish(BodySource::Estimated, &slot, one_tracker())
            .unwrap();
        // Tracking lost: SlimeVR clears its side only.
        bridge.input_handle().clear();
        assert_eq!(body(&slot).count, 1);
        bridge.shutdown();
        assert_eq!(body(&slot).count, 1, "shutdown is gated too");
        // Ungated (old behaviour) the clear wiped them.
        let bridge =
            crate::slimevr::SlimeVrBridge::start_with_candidates(Arc::clone(&slot), Vec::new());
        bridge.input_handle().clear();
        assert_eq!(body(&slot).count, 0);
        bridge.shutdown();
    }

    #[test]
    fn busy_clear_is_marked_pending_and_flushed_later() {
        let slot = slot();
        let gate = BodySourceGate::new(BodySource::Estimated);
        gate.publish(BodySource::Estimated, &slot, one_tracker())
            .unwrap();
        gate.clear_with(|| Err(SlotError::Busy));
        assert!(gate.pending_clear.load(Ordering::Acquire));
        gate.flush_pending(&slot);
        assert!(!gate.pending_clear.load(Ordering::Acquire));
        assert_eq!(body(&slot).count, 0);
    }
}
