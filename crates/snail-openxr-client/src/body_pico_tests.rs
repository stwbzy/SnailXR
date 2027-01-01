//! A simulated PICO body, from its 24 joints to the trackers of the game.

use super::*;
use openxr_sys::BodyJointBD as B;
use snail_body::{
    math::{Quat, Transform, Vec3 as V},
    meta::{MetaBody, MetaBodyFrame, MetaBodyInput, MetaSkeleton},
    SupervisorProfile, TrackerRole, TrackerSet,
};
use snail_core::{MetaBodyJoint as J, BODY_JOINT_KNOWN_FLAGS};

const FRAME_NS: u64 = 11_000_000;
type Joints = [MetaBodyJointSample; JOINT_COUNT];

/// Joints of the specification by index, hands included.
const ALL_BD: [B; JOINT_COUNT] = [
    B::PELVIS,
    B::LEFT_HIP,
    B::RIGHT_HIP,
    B::SPINE1,
    B::LEFT_KNEE,
    B::RIGHT_KNEE,
    B::SPINE2,
    B::LEFT_ANKLE,
    B::RIGHT_ANKLE,
    B::SPINE3,
    B::LEFT_FOOT,
    B::RIGHT_FOOT,
    B::NECK,
    B::LEFT_COLLAR,
    B::RIGHT_COLLAR,
    B::HEAD,
    B::LEFT_SHOULDER,
    B::RIGHT_SHOULDER,
    B::LEFT_ELBOW,
    B::RIGHT_ELBOW,
    B::LEFT_WRIST,
    B::RIGHT_WRIST,
    B::LEFT_HAND,
    B::RIGHT_HAND,
];

/// A user who is not the average one: `scale`, and bones a bit off the axes.
fn bone(joint: usize, scale: f32) -> V {
    let wobble = 0.004 * (joint as f32 * 1.7).sin();
    (V::from_array(BONES[joint].1) + V::new(0.0, 0.0, wobble)) * scale
}

/// What PICO would return: each joint turned from the T-pose by `turn(joint)`
/// in world axes, chained from a pelvis at `hips`. In a T-pose every joint has
/// the axes of the body, as in the specification.
fn body(hips: V, scale: f32, turn: impl Fn(B) -> Quat) -> Joints {
    let mut joints = [MetaBodyJointSample::MISSING; JOINT_COUNT];
    for joint in 0..JOINT_COUNT {
        let (parent, offset) = match joint {
            PELVIS => (PELVIS, hips),
            1..REST_JOINTS => (BONES[joint].0, bone(joint, scale)),
            // Wrists and hands, which nothing may read.
            _ => (PELVIS, V::new(9.0, 9.0, 9.0)),
        };
        let position = if joint == PELVIS {
            offset
        } else {
            V::from_array(joints[parent].position) + turn(ALL_BD[parent]).rotate(offset)
        };
        joints[joint] = MetaBodyJointSample {
            position: position.to_array(),
            orientation: turn(ALL_BD[joint]).to_array(),
            flags: BODY_JOINT_KNOWN_FLAGS,
        };
    }
    joints
}

fn pitch(degrees: f32) -> Quat {
    Quat::from_axis_angle(V::RIGHT, degrees.to_radians())
}

fn standing() -> Joints {
    body(V::new(0.0, 0.95, 0.0), 1.0, |_| Quat::IDENTITY)
}

/// The headset and the PC together, as `android.rs` and the server use them.
struct Rig {
    rest: RestPose,
    pc: MetaBody,
    frame: u64,
    skeletons: u32,
}

impl Rig {
    fn new(profile: SupervisorProfile) -> Self {
        Self {
            rest: RestPose::default(),
            pc: MetaBody::new(TrackerSet::Eight, Some(profile)),
            frame: 100,
            skeletons: 0,
        }
    }

    fn step(&mut self, state: BodyState, joints: &Joints) -> Option<MetaBodyFrame> {
        let active = state.active(joints[PELVIS].flags == BODY_JOINT_KNOWN_FLAGS);
        if active && self.rest.update(joints) {
            let skeleton = self.rest.skeleton().unwrap();
            assert_eq!(skeleton.skeleton_changed_count, self.rest.count());
            self.pc
                .set_skeleton(MetaSkeleton::from_rest_pose(&skeleton.joints).unwrap());
            self.skeletons += 1;
        }
        self.frame += 1;
        self.pc.update(&MetaBodyInput {
            time_ns: self.frame * FRAME_NS,
            active,
            confidence: state.confidence(),
            floor_y: Some(0.0),
            joints: if active {
                pick_joints(joints)
            } else {
                [MetaBodyJointSample::MISSING; META_BODY_JOINT_COUNT]
            },
        })
    }
}

fn live(joints: &Joints) -> MetaBodyFrame {
    let mut rig = Rig::new(SupervisorProfile::Balanced);
    let frame = rig.step(BodyState::Valid, joints).unwrap();
    assert_eq!(frame.trackers.len(), 8);
    assert!(frame.trackers.iter().all(|t| !t.held), "{frame:?}");
    frame
}

fn pose(frame: &MetaBodyFrame, role: TrackerRole) -> Transform {
    frame.tracker(role).unwrap().tracker.pose
}

#[track_caller]
fn near(a: V, b: V) {
    assert!(a.distance(b) < 2.0e-3, "{a:?} {b:?}");
}

#[track_caller]
fn along(a: V, b: V) {
    assert!(a.dot(b) > 0.98, "{a:?} {b:?}");
}

#[test]
fn indices_match_openxr_sys() {
    for (index, joint) in ALL_BD.into_iter().enumerate() {
        assert_eq!(joint.into_raw() as usize, index);
    }
    assert_eq!(JOINT_COUNT, openxr_sys::BODY_JOINT_COUNT_BD);
    assert_eq!(JOINT_COUNT_WITHOUT_ARMS, B::HEAD.into_raw() as usize + 1);
    let expected = [
        (J::Hips, B::PELVIS),
        (J::SpineMiddle, B::SPINE2),
        (J::Chest, B::SPINE3),
        (J::Neck, B::NECK),
        (J::Head, B::HEAD),
        (J::LeftArmUpper, B::LEFT_SHOULDER),
        (J::LeftArmLower, B::LEFT_ELBOW),
        (J::RightArmUpper, B::RIGHT_SHOULDER),
        (J::RightArmLower, B::RIGHT_ELBOW),
        (J::LeftUpperLeg, B::LEFT_HIP),
        (J::LeftLowerLeg, B::LEFT_KNEE),
        (J::LeftFootAnkle, B::LEFT_ANKLE),
        (J::LeftFootBall, B::LEFT_FOOT),
        (J::RightUpperLeg, B::RIGHT_HIP),
        (J::RightLowerLeg, B::RIGHT_KNEE),
        (J::RightFootAnkle, B::RIGHT_ANKLE),
        (J::RightFootBall, B::RIGHT_FOOT),
    ];
    assert_eq!(expected.map(|(joint, _)| joint), J::ALL);
    for (joint, bd) in expected {
        assert_eq!(bd_index(joint), bd.into_raw() as usize, "{joint:?}");
        assert!(bd_index(joint) < REST_JOINTS);
    }
}

#[test]
fn the_bones_are_a_tree_with_parents_first_and_both_sides_alike() {
    for (joint, (parent, _)) in BONES.iter().enumerate().skip(1) {
        assert!(*parent < joint, "{joint}");
    }
    for (left, right) in [
        (1, 2),
        (4, 5),
        (7, 8),
        (10, 11),
        (13, 14),
        (16, 17),
        (18, 19),
    ] {
        let ([lx, ly, lz], [rx, ry, rz]) = (BONES[left].1, BONES[right].1);
        assert_eq!([-lx, ly, lz], [rx, ry, rz]);
        assert!(lx <= 0.0, "the left is -X");
    }
}

#[test]
fn a_standing_user_gives_eight_upright_trackers_in_place() {
    let joints = standing();
    let frame = live(&joints);
    let at = |joint: B| V::from_array(joints[joint.into_raw() as usize].position);
    use TrackerRole::*;
    for role in [Waist, Chest, LeftKnee, RightKnee, LeftFoot, RightFoot] {
        along(pose(&frame, role).rotation.up(), V::UP);
        along(pose(&frame, role).rotation.forward(), V::FORWARD);
    }
    along(pose(&frame, LeftElbow).rotation.up(), V::RIGHT);
    along(pose(&frame, RightElbow).rotation.up(), -V::RIGHT);
    for (role, joint) in [
        (Waist, B::PELVIS),
        (Chest, B::SPINE3),
        (LeftKnee, B::LEFT_KNEE),
        (RightFoot, B::RIGHT_ANKLE),
        (LeftElbow, B::LEFT_ELBOW),
    ] {
        near(pose(&frame, role).position, at(joint));
    }
    assert!(pose(&frame, LeftFoot).position.x < pose(&frame, RightFoot).position.x);
}

#[test]
fn a_turned_user_turns_every_tracker() {
    let yaw = Quat::from_yaw(1.2);
    let frame = live(&body(V::new(1.0, 0.95, -2.0), 1.0, |_| yaw));
    for role in [
        TrackerRole::Waist,
        TrackerRole::LeftFoot,
        TrackerRole::RightKnee,
    ] {
        along(pose(&frame, role).rotation.forward(), V::from_yaw(1.2));
    }
}

#[test]
fn sitting_and_lying_are_read_right_from_the_first_sample() {
    use TrackerRole::*;
    let sitting = live(&body(V::new(0.0, 0.52, 0.0), 1.0, |joint| match joint {
        B::LEFT_HIP | B::RIGHT_HIP => pitch(90.0),
        _ => Quat::IDENTITY,
    }));
    for role in [LeftKnee, RightKnee] {
        along(pose(&sitting, role).rotation.up(), V::BACK);
        along(pose(&sitting, role).rotation.forward(), V::UP);
        assert!(pose(&sitting, role).position.z < -0.35);
    }
    along(pose(&sitting, Waist).rotation.up(), V::UP);
    along(pose(&sitting, LeftFoot).rotation.up(), V::UP);

    let lying = live(&body(V::new(0.0, 0.15, 0.0), 1.0, |_| pitch(90.0)));
    for role in [Waist, Chest, LeftKnee, RightFoot] {
        along(pose(&lying, role).rotation.forward(), V::UP);
    }
}

#[test]
fn the_rest_pose_is_the_same_whatever_the_user_is_doing() {
    let rest = |joints: &Joints| {
        let mut rest = RestPose::default();
        assert!(rest.skeleton().is_none());
        assert_eq!(rest.count(), 0);
        assert!(rest.update(joints));
        assert_eq!(rest.agreement(), (19, 19));
        rest.skeleton().unwrap()
    };
    let t_pose = rest(&standing());
    let curled = rest(&body(V::new(3.0, 0.4, 1.0), 1.0, |joint| {
        let angle = joint.into_raw() as f32;
        Quat::from_axis_angle(V::new(angle.sin(), 1.0, angle.cos()), 0.3 * angle)
    }));
    for (a, b) in t_pose.joints.iter().zip(curled.joints) {
        near(V::from_array(a.0), V::from_array(b.0));
        assert_eq!(a.1, [0.0, 0.0, 0.0, 1.0]);
    }
}

#[test]
fn walking_never_loses_a_tracker_whatever_the_height() {
    for scale in [0.7, 1.0, 1.18] {
        let mut rig = Rig::new(SupervisorProfile::Balanced);
        for i in 0..900 {
            let time = i as f32 * 0.011;
            let swing = 28.0 * (time * std::f32::consts::TAU * 0.9).sin();
            let knee = |lift: f32| -25.0 * lift.max(0.0) / 28.0;
            let hips = V::new(0.0, 0.97 * scale, -0.9 * time);
            let joints = body(hips, scale, |joint| match joint {
                B::LEFT_HIP => pitch(swing),
                B::RIGHT_HIP => pitch(-swing),
                B::LEFT_KNEE => pitch(swing + knee(-swing)),
                B::RIGHT_KNEE => pitch(-swing + knee(swing)),
                B::LEFT_SHOULDER => pitch(-swing) * Quat::from_axis_angle(V::BACK, 1.3),
                B::RIGHT_SHOULDER => pitch(swing) * Quat::from_axis_angle(V::BACK, -1.3),
                _ => Quat::IDENTITY,
            });
            let frame = rig.step(BodyState::Valid, &joints).unwrap();
            assert_eq!(frame.trackers.len(), 8);
            for tracker in &frame.trackers {
                assert!(!tracker.held, "scale {scale} frame {i}: {tracker:?}");
            }
        }
        assert_eq!(rig.skeletons, 1, "the bones did not change");
    }
}

#[test]
fn without_motion_trackers_nothing_reaches_the_game() {
    // The joints look fine: only the state says there is no body.
    for message in 0..8 {
        let mut rig = Rig::new(SupervisorProfile::Responsive);
        for _ in 0..200 {
            let state = BodyState::from_raw(0, message);
            if let Some(frame) = rig.step(state, &standing()) {
                assert!(frame.trackers.is_empty(), "{frame:?}");
            }
        }
        assert_eq!(rig.skeletons, 0);
    }
}

#[test]
fn a_tracker_switched_off_holds_the_body_and_it_comes_back() {
    let mut rig = Rig::new(SupervisorProfile::Balanced);
    for _ in 0..30 {
        rig.step(BodyState::Valid, &standing());
    }
    let held = rig.step(BodyState::Missing(0), &standing()).unwrap();
    assert!(held.trackers.len() == 8 && held.trackers.iter().all(|t| t.held));
    let mut frame = held;
    for _ in 0..60 {
        frame = rig.step(BodyState::Valid, &standing()).unwrap();
    }
    assert!(frame.trackers.iter().all(|t| !t.held));
}

#[test]
fn a_limited_body_is_used_except_by_the_stable_supervisor() {
    let limited = BodyState::from_raw(2, 4);
    for (profile, held) in [
        (SupervisorProfile::Stable, true),
        (SupervisorProfile::Balanced, false),
        (SupervisorProfile::Responsive, false),
    ] {
        let mut rig = Rig::new(profile);
        for _ in 0..30 {
            rig.step(BodyState::Valid, &standing());
        }
        let frame = rig.step(limited, &standing()).unwrap();
        assert!(frame.trackers.iter().all(|t| t.held == held), "{profile:?}");
    }
}

#[test]
fn states_follow_the_registry() {
    assert_eq!(BodyState::from_raw(1, 0), BodyState::Valid);
    assert_eq!(BodyState::from_raw(7, 0), BodyState::Unknown);
    assert_eq!(
        BodyState::from_raw(0, 1).calibration(),
        MetaBodyCalibration::Invalid
    );
    // What a PICO 4 Pro answers without calibration says nothing about it.
    assert_eq!(
        BodyState::from_raw(0, 0).calibration(),
        MetaBodyCalibration::Unknown
    );
    // A runtime without the function: the joints decide.
    assert!(BodyState::Unknown.active(true));
    assert!(!BodyState::Unknown.active(false));
    assert!(!BodyState::Valid.active(false));
    assert!(!BodyState::Missing(0).active(true));
    for message in -1..9 {
        assert!(!BodyState::Missing(message).reason().is_empty());
    }
}

#[test]
fn a_tracker_without_arms_still_gives_the_other_six() {
    let mut joints = standing();
    joints[JOINT_COUNT_WITHOUT_ARMS..].fill(MetaBodyJointSample::MISSING);
    let mut rig = Rig::new(SupervisorProfile::Balanced);
    let frame = rig.step(BodyState::Valid, &joints).unwrap();
    assert_eq!(frame.trackers.len(), 6);
    assert!(frame.tracker(TrackerRole::LeftElbow).is_none());
}

#[test]
fn calibrating_again_resizes_the_body_once_and_a_glitch_does_not() {
    let mut rest = RestPose::default();
    let small = body(V::new(0.0, 0.85, 0.0), 0.9, |_| Quat::IDENTITY);
    assert!(rest.update(&small));
    for _ in 0..CHANGED_SAMPLES - 1 {
        assert!(!rest.update(&standing()));
    }
    assert!(!rest.update(&small), "it was a glitch");
    let changes = (0..1_000).filter(|_| rest.update(&standing())).count();
    assert_eq!((changes, rest.count()), (1, 2));
    let mut fresh = RestPose::default();
    fresh.update(&standing());
    assert_eq!(
        rest.skeleton().unwrap().joints,
        fresh.skeleton().unwrap().joints
    );
}

#[test]
fn bones_out_of_sight_are_average_until_seen() {
    let mut joints = standing();
    for hidden in [4, 7, 10] {
        joints[hidden] = MetaBodyJointSample::MISSING;
    }
    let mut rest = RestPose::default();
    assert!(rest.update(&joints));
    let skeleton = rest.skeleton().unwrap();
    assert!(MetaSkeleton::from_rest_pose(&skeleton.joints).is_some());
    assert_eq!(rest.agreement(), (16, 16));
    let changes = (0..200).filter(|_| rest.update(&standing())).count();
    assert_eq!(changes, 1);
    assert_eq!(rest.agreement(), (19, 19));
    // Hidden again: nothing to measure, nothing to change.
    assert_eq!((0..200).filter(|_| rest.update(&joints)).count(), 0);
}

#[test]
fn other_joint_axes_are_noticed_and_the_lengths_still_hold() {
    // A runtime whose joints are turned a quarter: the pose cannot be read
    // from them, but the user is still as tall.
    let mut joints = standing();
    for joint in &mut joints {
        joint.orientation = pitch(90.0).to_array();
    }
    let mut rest = RestPose::default();
    rest.update(&joints);
    let (seen, agree) = rest.agreement();
    assert_eq!(seen, 19);
    assert!(agree < seen / 2, "{agree}");
    let skeleton = rest.skeleton().unwrap();
    let y = |joint: J| skeleton.joints[joint.index()].0[1];
    let leg = y(J::LeftUpperLeg) - y(J::LeftFootAnkle);
    assert!((leg - 0.82).abs() < 0.01, "{leg}");
    assert!(MetaSkeleton::from_rest_pose(&skeleton.joints).is_some());
}

#[test]
fn the_height_never_opens_the_calibration_app() {
    use crate::body_meta::MetaBodyControl;
    let mut control = MetaBodyControl::default();
    let mut wanted = MetaBodyRequest {
        enabled: true,
        high_fidelity: true,
        height_cm: 170,
        reset_serial: 0,
    };
    let first = control.plan(request(wanted), true);
    assert!(first.create && first.suggest_height_cm.is_none());
    wanted.height_cm = 0;
    assert!(!control.plan(request(wanted), true).reset_calibration);
    wanted.reset_serial = 1;
    assert!(control.plan(request(wanted), true).reset_calibration);
    assert!(!control.plan(request(wanted), true).reset_calibration);
}

#[test]
fn meta_goes_first_and_no_extension_means_no_source() {
    use crate::BodyTrackingSource as S;
    assert_eq!(S::choose(true, false), Some(S::Meta));
    assert_eq!(S::choose(true, true), Some(S::Meta));
    assert_eq!(S::choose(false, true), Some(S::Pico));
    assert_eq!(S::choose(false, false), None);
}
