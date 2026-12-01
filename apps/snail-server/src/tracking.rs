//! Shared state of the headset's «Tracking» bubble (protocol v0.17,
//! `TRACKING_V1`, plan `TRACKING_BUBBLE_PLAN.md`).
//!
//! The network thread queues the headset's [`TrackingCommand`]s here and
//! sends what comes back; the main loop takes the requests, runs them
//! (SlimeVR control, estimator proportions) and posts answers plus the state
//! the headset shows. Nothing here blocks the network thread: it only uses
//! `try_lock`.

use std::collections::VecDeque;
use std::sync::{Mutex, TryLockError};

use snail_protocol::{
    BodyProportions, ProportionSource, SlimeLink, SlimeReset, TrackerEntry, TrackingRequest,
    TrackingResult, TrackingStatus, MAX_TRACKING_ENTRIES,
};

/// Requests waiting for the main loop; more are answered `Busy`.
pub const MAX_PENDING_TRACKING_REQUESTS: usize = 8;

/// Answers waiting for the network thread; the oldest are dropped beyond.
const MAX_PENDING_TRACKING_ANSWERS: usize = 32;

/// What the headset sees in the bubble, minus the answer fields.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TrackingState {
    pub source: crate::body_source::BodySource,
    pub link: SlimeLink,
    pub paused: bool,
    pub resetting: Option<(SlimeReset, u8)>,
    pub trackers: [TrackerEntry; MAX_TRACKING_ENTRIES],
    pub count: u8,
}

impl Default for TrackingState {
    fn default() -> Self {
        Self {
            source: crate::body_source::BodySource::Off,
            link: SlimeLink::Disabled,
            paused: false,
            resetting: None,
            trackers: [TrackerEntry::default(); MAX_TRACKING_ENTRIES],
            count: 0,
        }
    }
}

impl TrackingState {
    /// The listed trackers.
    pub fn entries(&self) -> &[TrackerEntry] {
        &self.trackers[..usize::from(self.count).min(MAX_TRACKING_ENTRIES)]
    }

    /// Replaces the tracker list (extra entries are dropped).
    pub fn set_trackers(&mut self, entries: &[TrackerEntry]) {
        let count = entries.len().min(MAX_TRACKING_ENTRIES);
        self.trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
        self.trackers[..count].copy_from_slice(&entries[..count]);
        self.count = count as u8;
    }

    /// This state as a wire message.
    pub fn to_wire(&self, sequence: u32, result: TrackingResult) -> TrackingStatus {
        TrackingStatus {
            sequence: snail_protocol::Sequence::new(sequence),
            result,
            source: self.source.index(),
            link: self.link,
            paused: self.paused,
            resetting: self.resetting,
            count: self.count,
            trackers: self.trackers,
        }
    }
}

/// Something to send to the headset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum TrackingAnswer {
    /// The outcome of request `sequence`, with the current state.
    Status {
        sequence: u32,
        result: TrackingResult,
    },
    /// Proportions (answer when `sequence != 0`, else unsolicited).
    Proportions(BodyProportions),
}

#[derive(Debug, Default)]
struct Inner {
    requests: VecDeque<(u32, TrackingRequest)>,
    answers: VecDeque<TrackingAnswer>,
    state: TrackingState,
    /// Bumped when the state changes, so sessions send it again.
    revision: u64,
}

/// Shared between the network thread and the main loop.
#[derive(Debug, Default)]
pub struct TrackingControl {
    inner: Mutex<Inner>,
}

impl TrackingControl {
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Network thread: queues a headset request. `Ok(())` when queued (its
    /// answer comes later), `Err(result)` with the immediate answer
    /// otherwise (`Report` for a status request, `Busy` when full).
    pub fn push_request(
        &self,
        sequence: u32,
        request: TrackingRequest,
    ) -> Result<(), TrackingResult> {
        if request == TrackingRequest::Status {
            return Err(TrackingResult::Report);
        }
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return Err(TrackingResult::Busy),
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        if inner.requests.len() >= MAX_PENDING_TRACKING_REQUESTS {
            return Err(TrackingResult::Busy);
        }
        inner.requests.push_back((sequence, request));
        Ok(())
    }

    /// Main loop: the requests to run, oldest first.
    pub fn take_requests(&self) -> Vec<(u32, TrackingRequest)> {
        self.lock().requests.drain(..).collect()
    }

    /// Main loop: posts something for the headset.
    pub fn answer(&self, answer: TrackingAnswer) {
        let mut inner = self.lock();
        if inner.answers.len() >= MAX_PENDING_TRACKING_ANSWERS {
            inner.answers.pop_front();
        }
        inner.answers.push_back(answer);
    }

    /// Main loop: updates the shared state (only bumps the revision on a
    /// real change).
    pub fn update_state(&self, update: impl FnOnce(&mut TrackingState)) {
        let mut inner = self.lock();
        let before = inner.state;
        update(&mut inner.state);
        if inner.state != before {
            inner.revision = inner.revision.wrapping_add(1);
        }
    }

    pub fn state(&self) -> TrackingState {
        self.lock().state
    }

    /// Network thread: state, its revision and the pending answers, without
    /// blocking (`None` when the main loop holds the lock).
    pub fn try_drain(&self) -> Option<(TrackingState, u64, Vec<TrackingAnswer>)> {
        let mut inner = match self.inner.try_lock() {
            Ok(inner) => inner,
            Err(TryLockError::WouldBlock) => return None,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
        };
        let answers = inner.answers.drain(..).collect();
        Some((inner.state, inner.revision, answers))
    }

    /// Drops answers left from an ended headset session.
    pub fn discard_pending_answers(&self) {
        self.lock().answers.clear();
    }
}

/// Which body source a request concerns.
pub fn request_source(request: &TrackingRequest) -> Option<ProportionSource> {
    match *request {
        TrackingRequest::SlimeReset { .. } | TrackingRequest::SlimePause(_) => {
            Some(ProportionSource::SlimeVr)
        }
        TrackingRequest::ProportionsGet(source)
        | TrackingRequest::ProportionsReset(source)
        | TrackingRequest::ProportionSet { source, .. } => Some(source),
        TrackingRequest::Status => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_protocol::{BodyPart, TrackerHealth};

    #[test]
    fn status_is_answered_at_once_and_the_queue_is_bounded() {
        let control = TrackingControl::new();
        assert_eq!(
            control.push_request(1, TrackingRequest::Status),
            Err(TrackingResult::Report)
        );
        for sequence in 0..MAX_PENDING_TRACKING_REQUESTS as u32 {
            assert_eq!(
                control.push_request(sequence + 2, TrackingRequest::SlimePause(true)),
                Ok(())
            );
        }
        assert_eq!(
            control.push_request(99, TrackingRequest::SlimePause(false)),
            Err(TrackingResult::Busy)
        );
        let taken = control.take_requests();
        assert_eq!(taken.len(), MAX_PENDING_TRACKING_REQUESTS);
        assert_eq!(taken[0], (2, TrackingRequest::SlimePause(true)));
        assert!(control.take_requests().is_empty());
    }

    #[test]
    fn state_changes_bump_the_revision_and_answers_drain_once() {
        let control = TrackingControl::new();
        let (_, first, _) = control.try_drain().unwrap();
        control.update_state(|s| s.link = SlimeLink::NoServer);
        let (state, second, _) = control.try_drain().unwrap();
        assert_eq!(state.link, SlimeLink::NoServer);
        assert_ne!(first, second);
        control.update_state(|s| s.link = SlimeLink::NoServer);
        assert_eq!(control.try_drain().unwrap().1, second, "no change");

        control.update_state(|s| {
            s.set_trackers(&[TrackerEntry {
                role: 1,
                health: TrackerHealth::Ok,
                battery_percent: Some(50),
                tps: 100,
            }])
        });
        let wire = control.state().to_wire(7, TrackingResult::Done);
        assert_eq!(wire.count, 1);
        assert_eq!(wire.sequence.get(), 7);

        control.answer(TrackingAnswer::Status {
            sequence: 3,
            result: TrackingResult::Unavailable,
        });
        let (_, _, answers) = control.try_drain().unwrap();
        assert_eq!(answers.len(), 1);
        assert!(control.try_drain().unwrap().2.is_empty());
    }

    #[test]
    fn requests_name_their_source() {
        assert_eq!(
            request_source(&TrackingRequest::ProportionSet {
                source: ProportionSource::Estimated,
                part: BodyPart::UpperLeg,
                mm: 400,
            }),
            Some(ProportionSource::Estimated)
        );
        assert_eq!(
            request_source(&TrackingRequest::SlimePause(true)),
            Some(ProportionSource::SlimeVr)
        );
        assert_eq!(request_source(&TrackingRequest::Status), None);
    }
}
