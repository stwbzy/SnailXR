#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

pub mod calibration;
pub mod config;
pub mod estimator;
pub mod filter;
pub mod ik;
pub mod input;
pub mod locomotion;
pub mod lowpose;
pub mod math;
pub mod pelvis;
pub mod posture;
pub mod recording;
pub mod skeleton;

pub use calibration::{Calibration, CalibrationProblem, CalibrationStatus, Calibrator};
pub use config::{BodyConfig, ConfigError, SitMode, TrackerRole, TrackerSet};
pub use estimator::{BodyEstimator, BodyFrame, BodyUpdate, TrackerPose};
pub use input::BodyInput;
pub use locomotion::{FootPose, Locomotion};
pub use math::{Quat, Transform, Vec3};
pub use pelvis::{Torso, TorsoSolver};
pub use posture::{Posture, PostureState, PostureTracker};
pub use skeleton::{override_ranges, BodyProportions, ProportionOverrides};
