#![doc = include_str!("../README.md")]

mod config;
mod ids;
mod optics;
mod pose;
mod time;
mod tracking;

pub use config::{Capabilities, ConfigurationError, StreamConfiguration};
pub use ids::{ControllerId, FrameId, SessionId};
pub use optics::HeadsetOptics;
pub use pose::Pose;
pub use time::{ClockDomain, DurationNs, TimeArithmeticError, TimestampNs};
pub use tracking::{
    touch_plus_buttons, CompactHandJoint, ControllerInputSnapshot, ControllerPoseSample,
    HandTrackingHand, HandTrackingSnapshot, HapticPulse, PoseComponentState, PoseSample,
    PoseValidity, ReferenceSpaceGeneration, TrackingSnapshot, HAND_ALL_JOINTS_MASK,
    HAND_FLAG_PINCH_VALID, HAND_FLAG_TRACKED, HAND_JOINT_COUNT,
};
