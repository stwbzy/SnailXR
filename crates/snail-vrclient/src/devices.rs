//! Tracked device table: the headset, both controllers and the virtual body
//! trackers estimated by `snail-server` (Canal A v3).
//!
//! Every device has a fixed index. Trackers sit at `2 + role` (waist = 3 …
//! right elbow = 10), so an index never changes meaning when the tracker set
//! is switched between 3, 6 and 8: games like VRChat keep their calibration
//! per index and never see a device move to another slot.

use snail_core::{PoseComponentState, PoseSample, PoseValidity};
use snail_local_ipc::{body_flags, BodySnapshot, MAX_BODY_TRACKERS};

use crate::abi::*;
use crate::actions_json::HandSide;
use crate::math::sample_to_tracked_pose;

pub const HMD_INDEX: TrackedDeviceIndex_t = 0;
pub const LEFT_CONTROLLER_INDEX: TrackedDeviceIndex_t = 1;
pub const RIGHT_CONTROLLER_INDEX: TrackedDeviceIndex_t = 2;
pub const FIRST_TRACKER_INDEX: TrackedDeviceIndex_t = 3;
/// Device slots with a meaning: headset, two controllers, eight trackers.
pub const DEVICE_SLOTS: usize = FIRST_TRACKER_INDEX as usize + MAX_BODY_TRACKERS;

/// Render model reported for every tracker (a box of a Vive tracker's size).
pub const TRACKER_RENDER_MODEL: &str = "{htc}vr_tracker_vive_1_0";

/// Poses of every device slot, indexed by tracked device index.
pub type DevicePoses = [TrackedDevicePose_t; DEVICE_SLOTS];

/// Static description of one virtual tracker.
#[derive(Debug, PartialEq, Eq)]
pub struct TrackerInfo {
    /// `snail_local_ipc::body_roles` id.
    pub role: u8,
    /// `Prop_ControllerType_String`: the SteamVR tracker role name.
    pub controller_type: &'static str,
    pub serial: &'static str,
    pub registered_type: &'static str,
    /// SteamVR input path (`IVRInput` device root).
    pub input_path: &'static str,
}

const fn tracker(
    role: u8,
    controller_type: &'static str,
    serial: &'static str,
    registered_type: &'static str,
    input_path: &'static str,
) -> TrackerInfo {
    TrackerInfo {
        role,
        controller_type,
        serial,
        registered_type,
        input_path,
    }
}

/// Trackers in role order (`TRACKERS[role - 1]`).
pub static TRACKERS: [TrackerInfo; MAX_BODY_TRACKERS] = [
    tracker(
        1,
        "vive_tracker_waist",
        "SNAILXR-BODY-WAIST",
        "snailxr/body_waist",
        "/user/waist",
    ),
    tracker(
        2,
        "vive_tracker_left_foot",
        "SNAILXR-BODY-LEFT-FOOT",
        "snailxr/body_left_foot",
        "/user/foot/left",
    ),
    tracker(
        3,
        "vive_tracker_right_foot",
        "SNAILXR-BODY-RIGHT-FOOT",
        "snailxr/body_right_foot",
        "/user/foot/right",
    ),
    tracker(
        4,
        "vive_tracker_left_knee",
        "SNAILXR-BODY-LEFT-KNEE",
        "snailxr/body_left_knee",
        "/user/knee/left",
    ),
    tracker(
        5,
        "vive_tracker_right_knee",
        "SNAILXR-BODY-RIGHT-KNEE",
        "snailxr/body_right_knee",
        "/user/knee/right",
    ),
    tracker(
        6,
        "vive_tracker_chest",
        "SNAILXR-BODY-CHEST",
        "snailxr/body_chest",
        "/user/chest",
    ),
    tracker(
        7,
        "vive_tracker_left_elbow",
        "SNAILXR-BODY-LEFT-ELBOW",
        "snailxr/body_left_elbow",
        "/user/elbow/left",
    ),
    tracker(
        8,
        "vive_tracker_right_elbow",
        "SNAILXR-BODY-RIGHT-ELBOW",
        "snailxr/body_right_elbow",
        "/user/elbow/right",
    ),
];

/// What lives in one device slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceSlot {
    Hmd,
    Controller(HandSide),
    Tracker(&'static TrackerInfo),
}

pub fn slot(idx: TrackedDeviceIndex_t) -> Option<DeviceSlot> {
    match idx {
        HMD_INDEX => Some(DeviceSlot::Hmd),
        LEFT_CONTROLLER_INDEX => Some(DeviceSlot::Controller(HandSide::Left)),
        RIGHT_CONTROLLER_INDEX => Some(DeviceSlot::Controller(HandSide::Right)),
        _ => tracker_at(idx).map(DeviceSlot::Tracker),
    }
}

pub fn tracker_at(idx: TrackedDeviceIndex_t) -> Option<&'static TrackerInfo> {
    let i = idx.checked_sub(FIRST_TRACKER_INDEX)? as usize;
    TRACKERS.get(i)
}

pub fn tracker_by_role(role: u8) -> Option<&'static TrackerInfo> {
    TRACKERS.get(usize::from(role).checked_sub(1)?)
}

pub fn tracker_index(role: u8) -> Option<TrackedDeviceIndex_t> {
    tracker_by_role(role).map(|t| FIRST_TRACKER_INDEX + u32::from(t.role) - 1)
}

/// The tracker whose input path is `path` or a sub-path of it
/// (`/user/waist/pose/raw` → waist).
pub fn tracker_for_path(path: &str) -> Option<&'static TrackerInfo> {
    let lower = path.to_ascii_lowercase();
    TRACKERS.iter().find(|t| {
        lower
            .strip_prefix(t.input_path)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// One bit per role present in `body` (bit `role - 1`).
pub fn tracker_mask(body: &BodySnapshot) -> u32 {
    body.trackers()
        .iter()
        .filter(|t| tracker_by_role(t.role).is_some())
        .fold(0, |mask, t| mask | 1 << (t.role - 1))
}

/// Device indices that appeared (`true`) or went away (`false`) between two
/// [`tracker_mask`] values, in index order.
pub fn tracker_changes(prev: u32, next: u32) -> impl Iterator<Item = (TrackedDeviceIndex_t, bool)> {
    TRACKERS.iter().filter_map(move |t| {
        let bit = 1 << (t.role - 1);
        let idx = FIRST_TRACKER_INDEX + u32::from(t.role) - 1;
        match (prev & bit != 0, next & bit != 0) {
            (false, true) => Some((idx, true)),
            (true, false) => Some((idx, false)),
            _ => None,
        }
    })
}

/// OpenVR poses of the tracker slots (`DEVICE_SLOTS - FIRST_TRACKER_INDEX`
/// entries, role order). Missing trackers are disconnected; held trackers
/// (headset lost) and `hold` (Wi-Fi grace) report zero velocity.
pub fn tracker_poses(
    body: &BodySnapshot,
    seated_y_offset: f32,
    hold: bool,
) -> [TrackedDevicePose_t; MAX_BODY_TRACKERS] {
    let mut out = [sample_to_tracked_pose(None, false, 0.0); MAX_BODY_TRACKERS];
    for t in body.trackers() {
        let Some(info) = tracker_by_role(t.role) else {
            continue;
        };
        let still = hold || t.flags & body_flags::HELD != 0;
        let mut pose = t.pose;
        if still {
            pose.linear_velocity = [0.0; 3];
            pose.angular_velocity = [0.0; 3];
        }
        out[usize::from(info.role) - 1] = sample_to_tracked_pose(
            Some(PoseSample {
                pose,
                validity: PoseValidity {
                    position: PoseComponentState::Valid,
                    orientation: PoseComponentState::Valid,
                    linear_velocity_valid: true,
                    angular_velocity_valid: true,
                },
                predicted: false,
            }),
            true,
            seated_y_offset,
        );
    }
    out
}

/// `Prop_*_String` of a tracker. They present as SteamVR generic trackers
/// with the standard tracker roles so games map them like Vive trackers.
pub fn tracker_string_property(
    t: &TrackerInfo,
    prop: ETrackedDeviceProperty,
) -> Result<&'static str, ETrackedPropertyError> {
    match prop {
        Prop_TrackingSystemName_String | Prop_ActualTrackingSystemName_String => Ok("snailxr"),
        Prop_ModelNumber_String => Ok("SnailXR Body Tracker"),
        Prop_SerialNumber_String | Prop_AttachedDeviceId_String => Ok(t.serial),
        Prop_RenderModelName_String => Ok(TRACKER_RENDER_MODEL),
        Prop_ManufacturerName_String => Ok("SnailXR"),
        Prop_HardwareRevision_String | Prop_DriverVersion_String => Ok("0.1.0"),
        Prop_ResourceRoot_String => Ok("snailxr"),
        Prop_RegisteredDeviceType_String => Ok(t.registered_type),
        Prop_InputProfilePath_String => Ok("{htc}/input/vive_tracker_profile.json"),
        Prop_ControllerType_String => Ok(t.controller_type),
        _ => Err(TrackedProp_UnknownProperty),
    }
}

pub fn tracker_int32_property(prop: ETrackedDeviceProperty) -> Result<i32, ETrackedPropertyError> {
    match prop {
        Prop_DeviceClass_Int32 => Ok(TrackedDeviceClass_GenericTracker),
        // Never a hand: games must not pick a tracker as a controller.
        Prop_ControllerRoleHint_Int32 => Ok(TrackedControllerRole_OptOut),
        _ => Err(TrackedProp_UnknownProperty),
    }
}

pub fn tracker_bool_property(prop: ETrackedDeviceProperty) -> Result<bool, ETrackedPropertyError> {
    match prop {
        Prop_WillDriftInYaw_Bool | Prop_DeviceIsCharging_Bool => Ok(false),
        Prop_DeviceIsWireless_Bool | Prop_DeviceProvidesBatteryStatus_Bool => Ok(true),
        _ => Err(TrackedProp_UnknownProperty),
    }
}

pub fn tracker_float_property(prop: ETrackedDeviceProperty) -> Result<f32, ETrackedPropertyError> {
    match prop {
        Prop_DeviceBatteryPercentage_Float => Ok(1.0),
        _ => Err(TrackedProp_UnknownProperty),
    }
}

pub fn tracker_uint64_property(prop: ETrackedDeviceProperty) -> Result<u64, ETrackedPropertyError> {
    match prop {
        // Same universe as the headset: the poses share its space.
        Prop_CurrentUniverseId_Uint64 => Ok(2),
        Prop_SupportedButtons_Uint64 => Ok(0),
        _ => Err(TrackedProp_UnknownProperty),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::Pose;
    use snail_local_ipc::{body_roles, BodyTrackerState};

    fn body(roles: &[u8], flags: u8) -> BodySnapshot {
        let mut b = BodySnapshot {
            calibrated: true,
            posture: 1,
            count: roles.len() as u8,
            ..BodySnapshot::EMPTY
        };
        for (i, &role) in roles.iter().enumerate() {
            b.trackers[i] = BodyTrackerState {
                role,
                flags: body_flags::VALID | flags,
                pose: Pose {
                    position: [0.1 * f32::from(role), 0.5, -0.1],
                    orientation: [0.0, 0.0, 0.0, 1.0],
                    linear_velocity: [0.0, 0.0, -1.0],
                    angular_velocity: [0.0, 0.5, 0.0],
                },
                confidence: 1.0,
            };
        }
        assert!(b.is_well_formed());
        b
    }

    #[test]
    fn indices_are_fixed_per_role() {
        assert_eq!(slot(0), Some(DeviceSlot::Hmd));
        assert_eq!(slot(1), Some(DeviceSlot::Controller(HandSide::Left)));
        assert_eq!(slot(2), Some(DeviceSlot::Controller(HandSide::Right)));
        assert_eq!(tracker_index(body_roles::WAIST), Some(3));
        assert_eq!(tracker_index(body_roles::LEFT_FOOT), Some(4));
        assert_eq!(tracker_index(body_roles::RIGHT_ELBOW), Some(10));
        assert_eq!(tracker_index(0), None);
        assert_eq!(tracker_index(9), None);
        for (i, t) in TRACKERS.iter().enumerate() {
            assert_eq!(usize::from(t.role), i + 1);
            let idx = tracker_index(t.role).unwrap();
            assert_eq!(slot(idx), Some(DeviceSlot::Tracker(t)));
        }
        assert_eq!(slot(11), None);
        assert_eq!(DEVICE_SLOTS, 11);
    }

    #[test]
    fn trackers_present_as_generic_trackers_with_roles() {
        let foot = tracker_by_role(body_roles::LEFT_FOOT).unwrap();
        assert_eq!(
            tracker_string_property(foot, Prop_ControllerType_String),
            Ok("vive_tracker_left_foot")
        );
        assert_eq!(
            tracker_string_property(foot, Prop_SerialNumber_String),
            Ok("SNAILXR-BODY-LEFT-FOOT")
        );
        assert_eq!(
            tracker_int32_property(Prop_DeviceClass_Int32),
            Ok(TrackedDeviceClass_GenericTracker)
        );
        assert_eq!(
            tracker_int32_property(Prop_ControllerRoleHint_Int32),
            Ok(TrackedControllerRole_OptOut)
        );
        assert_eq!(
            tracker_uint64_property(Prop_CurrentUniverseId_Uint64),
            Ok(2)
        );
        assert_eq!(
            tracker_string_property(foot, Prop_Audio_DefaultPlaybackDeviceId_String),
            Err(TrackedProp_UnknownProperty)
        );
        let serials: std::collections::HashSet<_> = TRACKERS.iter().map(|t| t.serial).collect();
        assert_eq!(serials.len(), TRACKERS.len());
    }

    #[test]
    fn input_paths_map_to_trackers() {
        assert_eq!(tracker_for_path("/user/waist").unwrap().role, 1);
        assert_eq!(
            tracker_for_path("/user/foot/left/pose/raw").unwrap().role,
            2
        );
        assert_eq!(tracker_for_path("/USER/Knee/Right").unwrap().role, 5);
        assert!(tracker_for_path("/user/waistband").is_none());
        assert!(tracker_for_path("/user/hand/left").is_none());
    }

    #[test]
    fn switching_sets_only_touches_the_changed_roles() {
        let three = tracker_mask(&body(&[1, 2, 3], 0));
        let six = tracker_mask(&body(&[1, 2, 3, 4, 5, 6], 0));
        assert_eq!(three, 0b111);
        assert_eq!(
            tracker_changes(0, three).collect::<Vec<_>>(),
            vec![(3, true), (4, true), (5, true)]
        );
        assert_eq!(
            tracker_changes(three, six).collect::<Vec<_>>(),
            vec![(6, true), (7, true), (8, true)]
        );
        assert_eq!(
            tracker_changes(six, 0).filter(|(_, on)| !on).count(),
            6,
            "turning FBT off deactivates every tracker"
        );
        assert_eq!(tracker_changes(six, six).count(), 0);
    }

    #[test]
    fn tracker_poses_follow_the_body() {
        let b = body(&[1, 2, 3], 0);
        let poses = tracker_poses(&b, 0.0, false);
        for (i, p) in poses.iter().enumerate() {
            let present = i < 3;
            assert_eq!(p.bDeviceIsConnected, present);
            assert_eq!(p.bPoseIsValid, present);
        }
        let waist = poses[0];
        assert!((waist.mDeviceToAbsoluteTracking.m[0][3] - 0.1).abs() < 1e-6);
        assert!((waist.mDeviceToAbsoluteTracking.m[1][3] - 0.5).abs() < 1e-6);
        assert_eq!(waist.vVelocity.v, [0.0, 0.0, -1.0]);

        let seated = tracker_poses(&b, -1.6, false);
        assert!((seated[0].mDeviceToAbsoluteTracking.m[1][3] + 1.1).abs() < 1e-6);

        let held = tracker_poses(&body(&[1], body_flags::HELD), 0.0, false);
        assert!(held[0].bPoseIsValid);
        assert_eq!(held[0].vVelocity.v, [0.0; 3]);
        assert_eq!(held[0].vAngularVelocity.v, [0.0; 3]);
        let grace = tracker_poses(&b, 0.0, true);
        assert_eq!(grace[1].vVelocity.v, [0.0; 3]);

        let none = tracker_poses(&BodySnapshot::EMPTY, 0.0, false);
        assert!(none
            .iter()
            .all(|p| !p.bDeviceIsConnected && !p.bPoseIsValid));
    }
}
