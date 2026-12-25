#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod anchor;
pub mod calibration;
pub mod config;
pub mod estimator;
pub mod filter;
pub mod gait;
pub mod guess;
pub mod ik;
pub mod input;
pub mod leg_lock;
pub mod locomotion;
pub mod lowpose;
mod lying;
pub mod math;
pub mod meta;
pub mod pelvis;
pub mod posture;
pub mod recording;
mod rhythm;
mod seat;
pub mod skeleton;
pub mod supervisor;

pub use anchor::{Glide, HeadAnchor};
pub use calibration::{Calibration, CalibrationProblem, CalibrationStatus, Calibrator};
pub use config::{BodyConfig, ConfigError, SitMode, TrackerRole, TrackerSet};
pub use estimator::{BodyEstimator, BodyFrame, BodyUpdate, TrackerPose};
pub use gait::{GaitDiagnostics, GaitMode, GaitReason, MotionHints};
pub use guess::BodyGuess;
pub use input::BodyInput;
pub use leg_lock::{LegLock, LegLockMode};
pub use locomotion::{FootPose, Locomotion};
pub use math::{Quat, Transform, Vec3};
pub use meta::{MetaBody, MetaBodyFrame, MetaBodyInput, MetaSkeleton, SupervisedTracker};
pub use pelvis::{Torso, TorsoSolver};
pub use posture::{Posture, PostureState, PostureTracker};
pub use skeleton::{override_ranges, BodyProportions, ProportionOverrides};
pub use supervisor::{
    Supervised, Supervisor, SupervisorConfig, SupervisorMetrics, SupervisorProfile,
    SupervisorReason, SupervisorSample, SupervisorState,
};
