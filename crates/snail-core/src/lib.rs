#![doc = include_str!("../README.md")]

mod config;
mod foveation;
mod ids;
mod meta_body;
mod optics;
mod pose;
mod time;
mod tracking;

pub use config::{Capabilities, ConfigurationError, StreamConfiguration};
pub use foveation::{
    foveated_canvas, foveation_edge_ratio, unwarp_axis, warp_axis, FoveationParams,
    FOVEATION_CENTER_RANGE, FOVEATION_CURVE_V1, FOVEATION_PERCENT_DEFAULT, FOVEATION_PERCENT_MAX,
    FOVEATION_RATIO_RANGE,
};
pub use ids::{ControllerId, FrameId, SessionId};
pub use meta_body::{
    MetaBodyCalibration, MetaBodyFidelity, MetaBodyJoint, MetaBodyJointSample, MetaBodyRequest,
    MetaBodySkeletonSnapshot, MetaBodySnapshot, BODY_JOINT_KNOWN_FLAGS,
    BODY_JOINT_ORIENTATION_TRACKED, BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED,
    BODY_JOINT_POSITION_VALID, META_BODY_JOINT_COUNT,
};
pub use optics::HeadsetOptics;
pub use pose::Pose;
pub use time::{ClockDomain, DurationNs, TimeArithmeticError, TimestampNs};
pub use tracking::{
    touch_plus_buttons, CompactHandJoint, ControllerInputSnapshot, ControllerPoseSample,
    HandTrackingHand, HandTrackingSnapshot, HapticPulse, PoseComponentState, PoseSample,
    PoseValidity, ReferenceSpaceGeneration, TrackingSnapshot, HAND_ALL_JOINTS_MASK,
    HAND_FLAG_PINCH_VALID, HAND_FLAG_TRACKED, HAND_JOINT_COUNT,
};
