#![doc = include_str!("../README.md")]

mod gpu;
pub mod metrics;
pub mod recording;
pub mod room;
pub mod run;
pub mod scenes;
pub mod sequence;
pub mod truth;

pub use recording::{Recording, RecordingWriter};
pub use room::{rooms, RoomSequence, RoomSpec};
pub use run::{run_sequence, summarize, Cadence, FrameResult, LabConfig, Outcome, Score, Summary};
pub use scenes::{catalog, SceneSpec, SyntheticSequence};
pub use sequence::{FrameMeta, LabError, Sequence, TruePoint};
pub use truth::Geometry;
