//! v0.16 estimated full-body tracking control (`BODY_V1`): the headset asks
//! the PC to calibrate or adjust the virtual body trackers and the PC reports
//! their state.

use crate::types::Sequence;

/// What a [`BodyCommand`] asks the PC to do.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BodyRequest {
    /// Measure the user standing straight and looking ahead.
    Calibrate = 1,
    /// Set the floor from the lower controller resting on it.
    RecenterFloor = 2,
    /// Put both feet back under the body.
    ResetFeet = 3,
    /// Only report the current state.
    Status = 4,
    /// Forget the Meta runtime's body calibration and measure again
    /// (`v0.23`, `META_BODY_V1` only). The headset resets the runtime itself;
    /// the PC drops its T-pose and supervisor state.
    ResetCalibration = 5,
}

impl BodyRequest {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Calibrate),
            2 => Some(Self::RecenterFloor),
            3 => Some(Self::ResetFeet),
            4 => Some(Self::Status),
            5 => Some(Self::ResetCalibration),
            _ => None,
        }
    }
}

/// Outcome carried by a [`BodyStatus`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BodyResult {
    /// A state report: the answer to [`BodyRequest::Status`], an accepted
    /// request that has not finished yet, or an unsolicited update.
    Report = 0,
    /// The request finished successfully.
    Done = 1,
    /// The request ran and failed (for example a calibration while moving).
    Failed = 2,
    /// Body tracking is off; nothing was done.
    Off = 3,
    /// The PC is busy with other requests; nothing was done.
    Busy = 4,
}

impl BodyResult {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Report),
            1 => Some(Self::Done),
            2 => Some(Self::Failed),
            3 => Some(Self::Off),
            4 => Some(Self::Busy),
            _ => None,
        }
    }
}

/// Posture the PC estimates.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BodyPosture {
    Unknown = 0,
    Standing = 1,
    Crouching = 2,
    Sitting = 3,
    Lying = 4,
}

impl BodyPosture {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Unknown),
            1 => Some(Self::Standing),
            2 => Some(Self::Crouching),
            3 => Some(Self::Sitting),
            4 => Some(Self::Lying),
            _ => None,
        }
    }
}

/// Tracker counts of a running body (`body_tracking` setting): off, 3, 6, 8.
pub const BODY_TRACKER_SETS: [u8; 4] = [0, 3, 6, 8];

/// Headset to PC, reliable (`v0.16`, `BODY_V1`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BodyCommand {
    /// Nonzero; echoed by the [`BodyStatus`] that answers it.
    pub sequence: Sequence,
    pub request: BodyRequest,
}

/// PC to headset, reliable (`v0.16`, `BODY_V1`). Sent to answer a
/// [`BodyCommand`] and whenever the body state changes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BodyStatus {
    /// The [`BodyCommand`] this answers, or 0 for an unsolicited update.
    pub sequence: Sequence,
    pub result: BodyResult,
    pub calibrated: bool,
    /// Calibration progress `0..=100` while one runs.
    pub calibrating_percent: Option<u8>,
    pub posture: BodyPosture,
    /// Configured trackers, one of [`BODY_TRACKER_SETS`] (0 = off).
    pub trackers: u8,
    /// Trackers the game currently receives, `0..=8`.
    pub publishing: u8,
    /// Body height in millimetres (calibrated or configured), 0 if unknown.
    pub height_mm: u16,
}
