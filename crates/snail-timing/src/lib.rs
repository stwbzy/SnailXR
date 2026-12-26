#![doc = include_str!("../README.md")]

mod clock;
mod deadline;
mod drs;
mod mapper;
mod phase_sync;
mod sync;

pub use clock::{MonotonicClock, MonotonicClockError};
pub use deadline::{check_deadline, DeadlineError, DeadlineStatus, FrameTiming};
pub use drs::{
    AutoDrsConfig, AutoDrsController, AutoDrsError, AutoDrsEvent, AutoDrsReport, DrsAction,
    DrsBudgetSample, DrsReason, RenderScaleMille, SamplingFilter, SamplingRecommendation,
    WindowClassification, MAX_DRS_WINDOW_FRAMES, MAX_RENDER_SCALE_MILLE, MIN_RENDER_SCALE_MILLE,
};
pub use mapper::{ClockMapper, ClockMappingError};
pub use phase_sync::{
    PhaseSyncConfig, PhaseSyncDecision, PhaseSyncInput, PhaseSyncPacer, PhaseSyncSnapshot,
    DEFAULT_SAFETY_MARGIN_NS, DEFAULT_STALL_THRESHOLD_NS, MAX_DELAY_PPM,
};
pub use sync::{
    ClockOffsetNs, ClockSyncConfig, ClockSyncError, ClockSyncEstimate, ClockSyncEstimator,
    ClockSyncObservation, ClockSyncSample, ObserveOutcome, MAX_SYNC_HISTORY,
};
