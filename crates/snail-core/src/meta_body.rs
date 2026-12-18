//! Meta body tracking samples (`XR_FB_body_tracking` with the full-body joint
//! set of `XR_META_body_tracking_full_body`) as the OpenXR client produces
//! them, before they are packed for the PC.

use crate::{ReferenceSpaceGeneration, TimestampNs};

/// Meta body joints SnailXR uses, in the order of the `BodyJoints` message
/// (`snail-protocol`) and of [`MetaBodySnapshot::joints`].
///
/// Only the joints the PC needs for 3, 6 or 8 trackers and the T-pose travel;
/// the other 67 joints of the Meta set stay on the headset.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MetaBodyJoint {
    Hips = 0,
    SpineMiddle = 1,
    Chest = 2,
    Neck = 3,
    Head = 4,
    LeftArmUpper = 5,
    LeftArmLower = 6,
    RightArmUpper = 7,
    RightArmLower = 8,
    LeftUpperLeg = 9,
    LeftLowerLeg = 10,
    LeftFootAnkle = 11,
    LeftFootBall = 12,
    RightUpperLeg = 13,
    RightLowerLeg = 14,
    RightFootAnkle = 15,
    RightFootBall = 16,
}

/// Number of [`MetaBodyJoint`]s.
pub const META_BODY_JOINT_COUNT: usize = 17;

impl MetaBodyJoint {
    /// Every joint in wire order.
    pub const ALL: [Self; META_BODY_JOINT_COUNT] = [
        Self::Hips,
        Self::SpineMiddle,
        Self::Chest,
        Self::Neck,
        Self::Head,
        Self::LeftArmUpper,
        Self::LeftArmLower,
        Self::RightArmUpper,
        Self::RightArmLower,
        Self::LeftUpperLeg,
        Self::LeftLowerLeg,
        Self::LeftFootAnkle,
        Self::LeftFootBall,
        Self::RightUpperLeg,
        Self::RightLowerLeg,
        Self::RightFootAnkle,
        Self::RightFootBall,
    ];

    /// Position in [`MetaBodySnapshot::joints`] and on the wire.
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Index of this joint in the OpenXR `XrFullBodyJointMETA` array.
    pub const fn openxr_index(self) -> usize {
        match self {
            Self::Hips => 1,
            Self::SpineMiddle => 3,
            Self::Chest => 5,
            Self::Neck => 6,
            Self::Head => 7,
            Self::LeftArmUpper => 10,
            Self::LeftArmLower => 11,
            Self::RightArmUpper => 15,
            Self::RightArmLower => 16,
            Self::LeftUpperLeg => 70,
            Self::LeftLowerLeg => 71,
            Self::LeftFootAnkle => 73,
            Self::LeftFootBall => 76,
            Self::RightUpperLeg => 77,
            Self::RightLowerLeg => 78,
            Self::RightFootAnkle => 80,
            Self::RightFootBall => 83,
        }
    }
}

/// [`MetaBodyJointSample::flags`]: the orientation is valid.
pub const BODY_JOINT_ORIENTATION_VALID: u8 = 1 << 0;
/// [`MetaBodyJointSample::flags`]: the position is valid.
pub const BODY_JOINT_POSITION_VALID: u8 = 1 << 1;
/// [`MetaBodyJointSample::flags`]: the orientation is tracked, not inferred.
pub const BODY_JOINT_ORIENTATION_TRACKED: u8 = 1 << 2;
/// [`MetaBodyJointSample::flags`]: the position is tracked, not inferred.
pub const BODY_JOINT_POSITION_TRACKED: u8 = 1 << 3;
/// Every defined [`MetaBodyJointSample::flags`] bit (the `XrSpaceLocationFlags` values).
pub const BODY_JOINT_KNOWN_FLAGS: u8 = BODY_JOINT_ORIENTATION_VALID
    | BODY_JOINT_POSITION_VALID
    | BODY_JOINT_ORIENTATION_TRACKED
    | BODY_JOINT_POSITION_TRACKED;

/// One located joint in the headset's reference space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetaBodyJointSample {
    /// Metres.
    pub position: [f32; 3],
    /// `[x, y, z, w]`, normalised when the orientation is valid.
    pub orientation: [f32; 4],
    /// `BODY_JOINT_*` bits.
    pub flags: u8,
}

impl MetaBodyJointSample {
    /// A joint the runtime did not locate.
    pub const MISSING: Self = Self {
        position: [0.0; 3],
        orientation: [0.0, 0.0, 0.0, 1.0],
        flags: 0,
    };
}

/// Body tracking fidelity the runtime reports
/// (`XR_META_body_tracking_fidelity`). Same numbers as the wire.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MetaBodyFidelity {
    /// The extension is missing.
    #[default]
    Unknown = 0,
    Low = 1,
    /// Inside-out body tracking with the cameras (IOBT).
    High = 2,
}

/// Body calibration state the runtime reports
/// (`XR_META_body_tracking_calibration`). Same numbers as the wire.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MetaBodyCalibration {
    /// The extension is missing.
    #[default]
    Unknown = 0,
    Valid = 1,
    Calibrating = 2,
    Invalid = 3,
}

/// Latest-state body sample located at the head pose time.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetaBodySnapshot {
    pub observed_time: TimestampNs,
    pub pose_time: TimestampNs,
    pub reference_space_generation: ReferenceSpaceGeneration,
    /// `XrBodyJointLocationsFB::isActive`.
    pub active: bool,
    /// No body because the app lost the focus (the system menu is open).
    pub paused: bool,
    /// `XrBodyJointLocationsFB::confidence`, `0.0..=1.0`.
    pub confidence: f32,
    pub skeleton_changed_count: u32,
    pub fidelity: MetaBodyFidelity,
    pub calibration: MetaBodyCalibration,
    /// Indexed by [`MetaBodyJoint::index`].
    pub joints: [MetaBodyJointSample; META_BODY_JOINT_COUNT],
}

/// The user's skeleton in its rest pose (`xrGetBodySkeletonFB`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MetaBodySkeletonSnapshot {
    pub skeleton_changed_count: u32,
    /// `(position, [x, y, z, w])` per joint, indexed by [`MetaBodyJoint::index`].
    pub joints: [([f32; 3], [f32; 4]); META_BODY_JOINT_COUNT],
}

/// What the app wants from the Meta body tracker, read every frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct MetaBodyRequest {
    /// Run the tracker (setting 38 is Meta and the PC speaks `META_BODY_V1`).
    pub enabled: bool,
    /// Ask for high fidelity (setting 45).
    pub high_fidelity: bool,
    /// Body height to suggest to the runtime; `0` lets it estimate the height.
    pub height_cm: u16,
    /// Bumped once per "reset calibration" request.
    pub reset_serial: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn openxr_indices_are_the_meta_ones() {
        assert_eq!(MetaBodyJoint::Hips.openxr_index(), 1);
        assert_eq!(MetaBodyJoint::RightFootBall.openxr_index(), 83);
        for (i, joint) in MetaBodyJoint::ALL.iter().enumerate() {
            assert_eq!(joint.index(), i);
        }
    }
}
