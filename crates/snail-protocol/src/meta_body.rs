//! v0.23 Meta body tracking (`META_BODY_V1`): the headset streams the joints
//! its runtime tracks (`XR_FB_body_tracking` with the full-body joint set of
//! `XR_META_body_tracking_full_body`) and the PC turns them into the virtual
//! body trackers, like any other body source (setting 38 value 4).

use snail_core::TimestampNs;
pub use snail_core::{
    MetaBodyJoint, BODY_JOINT_KNOWN_FLAGS, BODY_JOINT_ORIENTATION_TRACKED,
    BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED, BODY_JOINT_POSITION_VALID,
    META_BODY_JOINT_COUNT,
};

use crate::types::Sequence;

/// Unit quaternion in four bytes ("smallest three"): the index of the largest
/// component in the top two bits, then the other three, in `x y z w` order,
/// as 10-bit values. The largest component is made positive and rebuilt from
/// the other three. Error under a quarter of a degree.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct PackedQuat(u32);

/// Codes of one 10-bit component: `CENTER ± CENTER` covers `±1/√2`.
const QUAT_CENTER: f32 = 511.0;

impl PackedQuat {
    /// The identity rotation.
    pub const IDENTITY: Self = Self((3 << 30) | (511 << 20) | (511 << 10) | 511);

    /// Packs an `[x, y, z, w]` quaternion. `None` if it is not finite or its
    /// length is not within 1 % of one.
    pub fn from_xyzw(q: [f32; 4]) -> Option<Self> {
        if q.iter().any(|c| !c.is_finite()) {
            return None;
        }
        let norm = q.iter().map(|c| c * c).sum::<f32>().sqrt();
        if (norm - 1.0).abs() > 0.01 {
            return None;
        }
        let mut largest = 0;
        for i in 1..4 {
            if q[i].abs() > q[largest].abs() {
                largest = i;
            }
        }
        let sign = if q[largest] < 0.0 { -1.0 } else { 1.0 };
        let mut bits = (largest as u32) << 30;
        let mut shift = 20;
        for (i, c) in q.iter().enumerate() {
            if i == largest {
                continue;
            }
            let scaled = (c * sign / norm) * core::f32::consts::SQRT_2;
            let code = (scaled.clamp(-1.0, 1.0) * QUAT_CENTER + QUAT_CENTER).round() as u32;
            bits |= code << shift;
            shift -= 10;
        }
        Some(Self(bits))
    }

    /// The quaternion as `[x, y, z, w]`, normalized.
    pub fn to_xyzw(self) -> [f32; 4] {
        let largest = (self.0 >> 30) as usize;
        let mut q = [0.0; 4];
        let mut shift = 20;
        let mut sum = 0.0;
        for (i, slot) in q.iter_mut().enumerate() {
            if i == largest {
                continue;
            }
            let code = ((self.0 >> shift) & 0x3ff) as f32;
            let c = (code - QUAT_CENTER) / QUAT_CENTER * core::f32::consts::FRAC_1_SQRT_2;
            *slot = c;
            sum += c * c;
            shift -= 10;
        }
        q[largest] = (1.0 - sum).max(0.0).sqrt();
        let norm = q.iter().map(|c| c * c).sum::<f32>().sqrt();
        q.map(|c| c / norm)
    }

    /// Wire bits.
    pub const fn bits(self) -> u32 {
        self.0
    }

    /// From wire bits. `None` if a code is outside `0..=1022` or the three
    /// small components are longer than one.
    pub fn from_bits(bits: u32) -> Option<Self> {
        let mut sum = 0.0;
        for shift in [0, 10, 20] {
            let code = (bits >> shift) & 0x3ff;
            if code > 1022 {
                return None;
            }
            let c = (code as f32 - QUAT_CENTER) / QUAT_CENTER * core::f32::consts::FRAC_1_SQRT_2;
            sum += c * c;
        }
        (sum <= 1.0).then_some(Self(bits))
    }
}

/// One located joint in the headset's reference space.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyJoint {
    /// Metres, finite.
    pub position: [f32; 3],
    pub orientation: PackedQuat,
    /// `BODY_JOINT_*` bits.
    pub flags: u8,
}

impl BodyJoint {
    /// A joint the runtime did not locate.
    pub const MISSING: Self = Self {
        position: [0.0; 3],
        orientation: PackedQuat::IDENTITY,
        flags: 0,
    };

    /// Both position and orientation are valid.
    pub const fn is_valid(&self) -> bool {
        let both = BODY_JOINT_ORIENTATION_VALID | BODY_JOINT_POSITION_VALID;
        self.flags & both == both
    }

    pub(crate) fn is_well_formed(&self) -> bool {
        self.flags & !BODY_JOINT_KNOWN_FLAGS == 0 && self.position.iter().all(|c| c.is_finite())
    }
}

/// Body tracking fidelity the runtime reports (`XR_META_body_tracking_fidelity`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BodyFidelity {
    /// The extension is missing.
    #[default]
    Unknown = 0,
    Low = 1,
    /// Inside-out body tracking with the cameras (IOBT).
    High = 2,
}

impl BodyFidelity {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Unknown),
            1 => Some(Self::Low),
            2 => Some(Self::High),
            _ => None,
        }
    }
}

/// Body calibration state the runtime reports
/// (`XR_META_body_tracking_calibration`).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum BodyCalibration {
    /// The extension is missing.
    #[default]
    Unknown = 0,
    Valid = 1,
    Calibrating = 2,
    Invalid = 3,
}

impl BodyCalibration {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Unknown),
            1 => Some(Self::Valid),
            2 => Some(Self::Calibrating),
            3 => Some(Self::Invalid),
            _ => None,
        }
    }
}

/// Headset to PC, unreliable, latest state wins (`v0.23`, `META_BODY_V1`).
///
/// Sent once per frame while setting 38 is Meta and the runtime tracks the
/// body. The PC treats a gap as missing data, never as a reason to switch
/// sources.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyJointsPacket {
    pub sequence: Sequence,
    /// Headset time the joints were located at (the head pose time).
    pub pose_time: TimestampNs,
    /// Reference space generation of the joint poses; nonzero.
    pub reference_space_generation: u32,
    /// `XrBodyJointLocationsFB::isActive`.
    pub active: bool,
    /// The headset gives no body for now because another app has the focus
    /// (the system menu is open); never together with `active`.
    pub paused: bool,
    /// Whole-body confidence `0..=100`.
    pub confidence: u8,
    /// `XrBodyJointLocationsFB::skeletonChangedCount`; a change means a new
    /// [`BodySkeleton`] follows.
    pub skeleton_changed_count: u32,
    pub fidelity: BodyFidelity,
    pub calibration: BodyCalibration,
    /// Indexed by [`MetaBodyJoint::index`].
    pub joints: [BodyJoint; META_BODY_JOINT_COUNT],
}

impl BodyJointsPacket {
    /// The joint `joint`.
    pub const fn joint(&self, joint: MetaBodyJoint) -> &BodyJoint {
        &self.joints[joint.index()]
    }
}

/// One joint of the user's skeleton in its rest pose.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodySkeletonJoint {
    /// Metres in skeleton space, finite.
    pub position: [f32; 3],
    pub orientation: PackedQuat,
}

/// Headset to PC, reliable (`v0.23`, `META_BODY_V1`): the rest pose from
/// `xrGetBodySkeletonFB`, sent when tracking starts and whenever
/// `skeleton_changed_count` changes. The PC builds the T-pose from it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodySkeleton {
    /// Nonzero reliable-control sequence number.
    pub sequence: Sequence,
    /// The [`BodyJointsPacket::skeleton_changed_count`] it belongs to.
    pub skeleton_changed_count: u32,
    /// Indexed by [`MetaBodyJoint::index`].
    pub joints: [BodySkeletonJoint; META_BODY_JOINT_COUNT],
}

#[cfg(test)]
mod tests {
    use super::*;

    fn angle_between(a: [f32; 4], b: [f32; 4]) -> f32 {
        let dot: f32 = a.iter().zip(b).map(|(x, y)| x * y).sum();
        2.0 * dot.abs().min(1.0).acos()
    }

    #[test]
    fn packed_identity_is_exact() {
        assert_eq!(
            PackedQuat::from_xyzw([0.0, 0.0, 0.0, 1.0]),
            Some(PackedQuat::IDENTITY)
        );
        assert_eq!(PackedQuat::IDENTITY.to_xyzw(), [0.0, 0.0, 0.0, 1.0]);
    }

    #[test]
    fn packed_quat_error_is_under_a_quarter_of_a_degree() {
        let mut worst = 0.0_f32;
        for i in 0..2000 {
            let t = i as f32 * 0.7331;
            let raw = [
                t.sin(),
                (t * 1.7).cos(),
                (t * 0.3).sin() - 0.2,
                (t * 2.3).cos(),
            ];
            let n = raw.iter().map(|c| c * c).sum::<f32>().sqrt();
            let q = raw.map(|c| c / n);
            let back = PackedQuat::from_xyzw(q).unwrap().to_xyzw();
            worst = worst.max(angle_between(q, back));
            assert!(PackedQuat::from_bits(PackedQuat::from_xyzw(q).unwrap().bits()).is_some());
        }
        assert!(worst.to_degrees() < 0.25, "{}", worst.to_degrees());
    }

    #[test]
    fn packed_quat_rejects_bad_input() {
        assert!(PackedQuat::from_xyzw([0.0, 0.0, 0.0, 2.0]).is_none());
        assert!(PackedQuat::from_xyzw([f32::NAN, 0.0, 0.0, 1.0]).is_none());
        assert!(PackedQuat::from_bits(1023).is_none());
        // Three components at +1/√2 are longer than one.
        assert!(PackedQuat::from_bits((1022 << 20) | (1022 << 10) | 1022).is_none());
    }
}
