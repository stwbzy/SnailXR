//! Full-rate frame sequences the lab drops frames from: synthetic scenes
//! (`scenes`) or recordings of real games (`recording`, written by
//! `snail-server --ssw-record`, PR-4).

use std::fmt;
use std::path::PathBuf;

use snail_ssw::{EyeIntrinsics, Plane, Quat};

/// Per-frame metadata, mirroring the fields of `FrameMetadata` the SSW
/// pipeline needs.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameMeta {
    /// Frame identity, strictly increasing.
    pub frame_id: u64,
    /// `render_pose_time` in nanoseconds (any epoch), strictly increasing.
    pub render_ns: u64,
    /// Configuration revision; a change resets estimation.
    pub config_revision: u32,
    /// Reference-space generation; a change (recenter) resets estimation.
    pub reference_space_generation: u32,
    /// Tracked head position in metres.
    pub position: [f32; 3],
    /// Head orientation of the render pose (view → tracking space).
    pub orientation: Quat,
    /// Controllers the game drew the hands with (left, right): position in
    /// the space of the head and orientation.
    pub hands: [Option<([f32; 3], Quat)>; 2],
}

/// Ground truth of one image point (only sequences with real geometry).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TruePoint {
    /// Identity of the surface the point lies on.
    pub surface: u16,
    /// The surface itself moves in the world.
    pub moving: bool,
    /// Stored pixels a perfect synthesis moves the point by, before ATW.
    pub displacement: [f32; 2],
    /// Where the other eye sees the same point, if in front of it.
    pub other_eye: Option<[f32; 2]>,
}

/// A sequence of full-rate frames with known poses.
pub trait Sequence {
    /// Display name.
    fn name(&self) -> &str;
    /// Encoded pixels per stored pixel (1, or 2 for the ½-res luma).
    fn plane_scale(&self) -> u8;
    /// Projection of each eye at the **stored** resolution. All eyes have the
    /// same size.
    fn eyes(&self) -> &[EyeIntrinsics];
    /// Metadata of every frame.
    fn frames(&self) -> &[FrameMeta];
    /// Luma of every eye of frame `index`.
    fn load(&self, index: usize) -> Result<Vec<Plane>, LabError>;
    /// Distance between the eyes in metres, if known.
    fn ipd_m(&self) -> Option<f32> {
        None
    }
    /// What is at stored pixel `at` of `eye` in frame `shown`, and where a
    /// perfect synthesis of frame `index` from it puts that point. `None`
    /// when the sequence has no geometry (the default) or nothing is there.
    fn true_point(
        &self,
        _shown: usize,
        _index: usize,
        _eye: usize,
        _at: [f32; 2],
    ) -> Option<TruePoint> {
        None
    }
    /// Per eye, the pixels of frame `index` that show static text which frame
    /// `shown` also showed: a perfect synthesis leaves them exactly like ATW.
    /// `None` when the sequence does not know (recordings) or has no text.
    fn static_text(&self, _shown: usize, _index: usize) -> Option<Vec<Vec<bool>>> {
        None
    }
}

/// Lab failure.
#[derive(Debug)]
pub enum LabError {
    /// File-system error on a path.
    Io(PathBuf, std::io::Error),
    /// Malformed recording or image.
    Format(String),
    /// Invalid command line or configuration.
    Usage(String),
}

impl fmt::Display for LabError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(path, error) => write!(f, "{}: {error}", path.display()),
            Self::Format(message) => write!(f, "invalid recording: {message}"),
            Self::Usage(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for LabError {}
