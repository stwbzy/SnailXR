//! OpenVR hand skeleton (31 bones) driven by five finger curls, in Valve's conventions.
//!
//! Port of the OpenVR SDK sample `samples/drivers/drivers/handskeletonsimulation`
//! (`hand_simulation.cpp`, `utils/vrmath/vrmath.h`):
//!
//! > Copyright (c) 2015, Valve Corporation. All rights reserved.
//! > Redistribution and use in source and binary forms, with or without modification, are
//! > permitted provided that the following conditions are met: 1. Redistributions of source
//! > code must retain the above copyright notice, this list of conditions and the following
//! > disclaimer. 2. Redistributions in binary form must reproduce the above copyright notice,
//! > this list of conditions and the following disclaimer in the documentation and/or other
//! > materials provided with the distribution. 3. Neither the name of the copyright holder nor
//! > the names of its contributors may be used to endorse or promote products derived from
//! > this software without specific prior written permission.
//! > THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS" AND ANY
//! > EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED WARRANTIES OF
//! > MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE DISCLAIMED. IN NO EVENT SHALL THE
//! > COPYRIGHT HOLDER OR CONTRIBUTORS BE LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL,
//! > EXEMPLARY, OR CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
//! > SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
//! > HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT LIABILITY, OR
//! > TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY OUT OF THE USE OF THIS
//! > SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF SUCH DAMAGE.
//!
//! The root bone is aligned to the controller's `/pose/raw`; the wrist bone places the hand
//! where SteamVR places it for this controller. The same wrist transform appears in skeletons
//! dumped from SteamVR with Quest Touch controllers, so with the exact `/pose/raw` from
//! [`crate::touch_geometry`] VRChat receives the same hand as through SteamVR.
//!
//! Differences from the sample: splays are always 0 (Touch controllers report none), and the
//! aux bones (26..30), which the sample leaves untouched, are the model-space transforms of
//! each finger's distal bone parented to the root, as SteamVR reports them.

use std::f32::consts::FRAC_1_SQRT_2;

use snail_core::{
    HandTrackingHand, Pose, PoseComponentState, PoseSample, PoseValidity, HAND_FLAG_TRACKED,
};

use crate::abi::{
    EVRSkeletalTransformSpace, HmdQuaternionf_t, HmdVector4_t, VRBoneTransform_t,
    VRSkeletalSummaryData_t, VRSkeletalTransformSpace_Model,
};
use crate::actions_json::{HandSide, SKELETON_BONE_COUNT, SKELETON_BONE_PARENTS};

/// Valve quaternion `(w, x, y, z)`.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Quat {
    w: f32,
    x: f32,
    y: f32,
    z: f32,
}

impl Quat {
    const IDENTITY: Self = Self {
        w: 1.0,
        x: 0.0,
        y: 0.0,
        z: 0.0,
    };

    fn from_xyzw(q: [f32; 4]) -> Self {
        Self {
            w: q[3],
            x: q[0],
            y: q[1],
            z: q[2],
        }
        .normalized()
    }

    fn to_xyzw(self) -> [f32; 4] {
        let q = self.normalized();
        [q.x, q.y, q.z, q.w]
    }

    fn mul(self, r: Self) -> Self {
        let l = self;
        Self {
            w: l.w * r.w - l.x * r.x - l.y * r.y - l.z * r.z,
            x: l.w * r.x + l.x * r.w + l.y * r.z - l.z * r.y,
            y: l.w * r.y - l.x * r.z + l.y * r.w + l.z * r.x,
            z: l.w * r.z + l.x * r.y - l.y * r.x + l.z * r.w,
        }
    }

    fn conjugate(self) -> Self {
        Self {
            w: self.w,
            x: -self.x,
            y: -self.y,
            z: -self.z,
        }
    }

    fn normalized(self) -> Self {
        let n = (self.w * self.w + self.x * self.x + self.y * self.y + self.z * self.z).sqrt();
        if !n.is_finite() || n < 1e-6 {
            return Self::IDENTITY;
        }
        Self {
            w: self.w / n,
            x: self.x / n,
            y: self.y / n,
            z: self.z / n,
        }
    }

    /// `q · v · q*` (vrmath `operator*(HmdVector3_t, HmdQuaternion_t)`).
    fn rotate(self, v: [f32; 3]) -> [f32; 3] {
        let p = Self {
            w: 0.0,
            x: v[0],
            y: v[1],
            z: v[2],
        };
        let r = self.mul(p).mul(self.conjugate());
        [r.x, r.y, r.z]
    }

    /// vrmath `HmdQuaternion_FromSwingTwist`: `twist` about `+X`, `swing = [z, y]` components.
    fn from_swing_twist(swing: [f32; 2], twist: f32) -> Self {
        let swing_sq = swing[0] * swing[0] + swing[1] * swing[1];
        let (sin_ht, cos_ht) = (twist * 0.5).sin_cos();
        if swing_sq > 0.0 {
            let theta = swing_sq.sqrt();
            let cos_hs = (theta * 0.5).cos();
            let s = (theta * 0.5).sin() / theta;
            Self {
                w: cos_hs * cos_ht,
                x: cos_hs * sin_ht,
                y: swing[1] * cos_ht * s - swing[0] * sin_ht * s,
                z: swing[0] * cos_ht * s + swing[1] * sin_ht * s,
            }
        } else {
            Self {
                w: cos_ht,
                x: sin_ht,
                y: 0.0,
                z: 0.0,
            }
        }
    }

    /// vrmath `HmdQuaternion_FromEulerAngles(roll, 0, 0)`: a rotation about `+Z`.
    fn from_roll(roll: f32) -> Self {
        let (s, c) = (roll * 0.5).sin_cos();
        Self {
            w: c,
            x: 0.0,
            y: 0.0,
            z: s,
        }
    }
}

#[derive(Clone, Copy, Default)]
struct SplayableJoint {
    swing: [f32; 2],
    twist: f32,
}

#[derive(Clone, Copy, Default)]
struct Finger {
    metacarpal: SplayableJoint,
    proximal: SplayableJoint,
    intermediate: f32,
    distal: f32,
}

#[derive(Clone, Copy, Default)]
struct Thumb {
    metacarpal: SplayableJoint,
    proximal: SplayableJoint,
    distal: f32,
}

/// Rough joint lengths in metres (thumb, index, middle, ring, pinky).
const FINGER_JOINT_LENGTHS: [[f32; 5]; 5] = [
    [0.05, 0.05, 0.035, 0.025, 0.0],
    [0.03, 0.073, 0.045, 0.025, 0.02],
    [0.01, 0.091, 0.049, 0.03, 0.02],
    [0.02, 0.073, 0.045, 0.03, 0.03],
    [0.03, 0.067, 0.03, 0.025, 0.02],
];

/// Left wrist relative to `/pose/raw` (`position`, `(w, x, y, z)`).
const WRIST_LEFT_POSITION: [f32; 3] = [-0.034_038, 0.036_503, 0.164_722];
const WRIST_LEFT_ORIENTATION: Quat = Quat {
    w: -0.055_147,
    x: -0.078_608,
    y: -0.920_279,
    z: 0.379_296,
};

/// Distal bone of thumb, index, middle, ring and pinky (source of aux bones 26..30).
const DISTAL_BONES: [usize; 5] = [4, 9, 14, 19, 24];

fn to_bone(position: [f32; 3], q: Quat) -> VRBoneTransform_t {
    let q = q.normalized();
    VRBoneTransform_t {
        position: HmdVector4_t {
            v: [position[0], position[1], position[2], 1.0],
        },
        orientation: HmdQuaternionf_t {
            w: q.w,
            x: q.x,
            y: q.y,
            z: q.z,
        },
    }
}

fn from_bone(b: &VRBoneTransform_t) -> ([f32; 3], Quat) {
    let o = b.orientation;
    (
        [b.position.v[0], b.position.v[1], b.position.v[2]],
        Quat {
            w: o.w,
            x: o.x,
            y: o.y,
            z: o.z,
        },
    )
}

/// `ComputeBoneTransform`: bone along `+X` (left-hand frame), X mirrored for the right hand.
fn joint_bone(right: bool, q: Quat, position: [f32; 3]) -> VRBoneTransform_t {
    let x = if right { -position[0] } else { position[0] };
    to_bone([x, position[1], position[2]], q)
}

fn length_bone(right: bool, q: Quat, length: f32) -> VRBoneTransform_t {
    joint_bone(right, q, [length, 0.0, 0.0])
}

/// `ComputeBoneTransformMetacarpal`: metacarpals hang off the wrist with the FBX axis change
/// ("magic" quaternion) and their offset rotated by the bone orientation.
fn metacarpal_bone(right: bool, q: Quat, length: f32) -> VRBoneTransform_t {
    const MAGIC: Quat = Quat {
        w: 0.5,
        x: 0.5,
        y: -0.5,
        z: 0.5,
    };
    let mut o = MAGIC.mul(q);
    let position = o.rotate([length, 0.0, 0.0]);
    if right {
        o = Quat {
            w: o.x,
            x: -o.w,
            y: o.z,
            z: -o.y,
        };
    }
    joint_bone(right, o, position)
}

/// Builds the 31 SteamVR hand bones for `curls = [thumb, index, middle, ring, pinky]`
/// (`0` open, `1` closed), in parent or model space.
pub fn build_hand_skeleton_bones(
    side: HandSide,
    curls: [f32; 5],
    space: EVRSkeletalTransformSpace,
) -> [VRBoneTransform_t; SKELETON_BONE_COUNT] {
    let right = side == HandSide::Right;
    let c = curls.map(|v| {
        if v.is_finite() {
            v.clamp(0.0, 1.0)
        } else {
            0.0
        }
    });
    let rad = f32::to_radians;

    // InitHand.
    let mut fingers = [Finger::default(); 4];
    let metacarpal_splay = [13.0, 0.0, -15.0, -27.0];
    let proximal_splay = [3.0, 0.0, -1.0, -2.0];
    for (i, finger) in fingers.iter_mut().enumerate() {
        finger.metacarpal.swing[1] = rad(metacarpal_splay[i]);
        finger.proximal.swing[1] = rad(proximal_splay[i]);
        finger.intermediate = rad(5.0);
        finger.distal = rad(5.0);
    }
    let mut thumb = Thumb::default();
    thumb.metacarpal.swing = [rad(10.0), rad(40.0)];
    thumb.metacarpal.twist = rad(70.0);

    // Thumb curl (splay 0). The sample then clears the metacarpal twist.
    thumb.metacarpal.swing[0] += rad(c[0] * 5.0);
    thumb.metacarpal.twist = 0.0;
    thumb.proximal.swing[0] += rad(c[0] * 90.0);
    thumb.proximal.twist = 0.0;
    thumb.distal += rad(c[0] * 90.0);

    // ApplyGenericFingerTransform (splay 0).
    for (finger, &curl) in fingers.iter_mut().zip(&c[1..]) {
        finger.metacarpal.swing[0] += rad(curl * 5.0);
        finger.proximal.swing[0] += rad(curl * 90.0);
        finger.intermediate += rad(curl * 80.0);
        finger.distal += rad(curl * 80.0);
    }

    let mut parent = [to_bone([0.0; 3], Quat::IDENTITY); SKELETON_BONE_COUNT];
    let mut wrist_q = WRIST_LEFT_ORIENTATION;
    let mut wrist_p = WRIST_LEFT_POSITION;
    if right {
        wrist_p[0] = -wrist_p[0];
        wrist_q.y = -wrist_q.y;
        wrist_q.z = -wrist_q.z;
    }
    parent[1] = to_bone(wrist_p, wrist_q);

    // ComputeSkeletalTransforms.
    let t = FINGER_JOINT_LENGTHS[0];
    parent[2] = metacarpal_bone(
        right,
        Quat::from_swing_twist(thumb.metacarpal.swing, thumb.metacarpal.twist),
        t[0],
    );
    // The sample pairs the proximal swing with the metacarpal twist (both 0 here).
    parent[3] = length_bone(
        right,
        Quat::from_swing_twist(thumb.proximal.swing, thumb.metacarpal.twist),
        t[1],
    );
    parent[4] = length_bone(right, Quat::from_roll(thumb.distal), t[2]);
    parent[5] = length_bone(right, Quat::IDENTITY, t[3]);
    for (f, finger) in fingers.iter().enumerate() {
        let len = FINGER_JOINT_LENGTHS[f + 1];
        let base = 6 + f * 5;
        parent[base] = metacarpal_bone(
            right,
            Quat::from_swing_twist(finger.metacarpal.swing, finger.metacarpal.twist),
            len[0],
        );
        parent[base + 1] = length_bone(
            right,
            Quat::from_swing_twist(finger.proximal.swing, finger.proximal.twist),
            len[1],
        );
        parent[base + 2] = length_bone(right, Quat::from_roll(finger.intermediate), len[2]);
        parent[base + 3] = length_bone(right, Quat::from_roll(finger.distal), len[3]);
        parent[base + 4] = length_bone(right, Quat::IDENTITY, len[4]);
    }

    let mut model = parent;
    for idx in 1..26 {
        let p = SKELETON_BONE_PARENTS[idx] as usize;
        let (pp, pq) = from_bone(&model[p]);
        let (lp, lq) = from_bone(&parent[idx]);
        let r = pq.rotate(lp);
        model[idx] = to_bone([pp[0] + r[0], pp[1] + r[1], pp[2] + r[2]], pq.mul(lq));
    }
    // Aux bones are children of the root (identity), so both spaces hold the model transform.
    for (k, &distal) in DISTAL_BONES.iter().enumerate() {
        model[26 + k] = model[distal];
        parent[26 + k] = model[distal];
    }

    if space == VRSkeletalTransformSpace_Model {
        model
    } else {
        parent
    }
}

/// OpenXR left wrist joint frame -> SteamVR left wrist bone frame.
const Q_XR_TO_VR_WRIST_LEFT: Quat = Quat {
    w: 0.0,
    x: FRAC_1_SQRT_2,
    y: FRAC_1_SQRT_2,
    z: 0.0,
};
/// OpenXR right wrist joint frame -> SteamVR right wrist bone frame.
const Q_XR_TO_VR_WRIST_RIGHT: Quat = Quat {
    w: 0.0,
    x: -FRAC_1_SQRT_2,
    y: FRAC_1_SQRT_2,
    z: 0.0,
};
/// OpenXR left finger/metacarpal joint frame -> SteamVR left finger bone frame.
const Q_XR_TO_VR_BONE_LEFT: Quat = Quat {
    w: 0.0,
    x: -FRAC_1_SQRT_2,
    y: 0.0,
    z: FRAC_1_SQRT_2,
};
/// OpenXR right finger/metacarpal joint frame -> SteamVR right finger bone frame.
const Q_XR_TO_VR_BONE_RIGHT: Quat = Quat {
    w: FRAC_1_SQRT_2,
    x: 0.0,
    y: -FRAC_1_SQRT_2,
    z: 0.0,
};

fn wrist_in_ctrl(side: HandSide) -> ([f32; 3], Quat) {
    let mut pos = WRIST_LEFT_POSITION;
    let mut ori = WRIST_LEFT_ORIENTATION;
    if side == HandSide::Right {
        pos[0] = -pos[0];
        ori.y = -ori.y;
        ori.z = -ori.z;
    }
    (pos, ori.normalized())
}

const fn q_xr_to_vr_wrist(side: HandSide) -> Quat {
    match side {
        HandSide::Left => Q_XR_TO_VR_WRIST_LEFT,
        HandSide::Right => Q_XR_TO_VR_WRIST_RIGHT,
    }
}

const fn q_xr_to_vr_bone(side: HandSide) -> Quat {
    match side {
        HandSide::Left => Q_XR_TO_VR_BONE_LEFT,
        HandSide::Right => Q_XR_TO_VR_BONE_RIGHT,
    }
}

/// Computes the virtual `/pose/raw` controller pose in STAGE space that places
/// the OpenVR wrist bone at OpenXR's tracked wrist pose.
pub fn controller_pose_from_openxr_wrist(
    side: HandSide,
    hand: &HandTrackingHand,
) -> Option<PoseSample> {
    if (hand.flags & HAND_FLAG_TRACKED) == 0 || !hand.is_well_formed() {
        return None;
    }
    let (wrist_p, wrist_q) = wrist_in_ctrl(side);
    let q_wrist_xr = Quat::from_xyzw(hand.wrist_orientation);
    let ctrl_ori = q_wrist_xr
        .mul(q_xr_to_vr_wrist(side))
        .mul(wrist_q.conjugate())
        .normalized();
    let rotated = ctrl_ori.rotate(wrist_p);
    let ctrl_pos = [
        hand.wrist_position[0] - rotated[0],
        hand.wrist_position[1] - rotated[1],
        hand.wrist_position[2] - rotated[2],
    ];
    if !ctrl_pos.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(PoseSample {
        pose: Pose {
            orientation: ctrl_ori.to_xyzw(),
            position: ctrl_pos,
            ..Pose::IDENTITY
        },
        validity: PoseValidity {
            position: PoseComponentState::Tracked,
            orientation: PoseComponentState::Tracked,
            linear_velocity_valid: false,
            angular_velocity_valid: false,
        },
        predicted: false,
    })
}

fn joint_distal_dir(hand: &HandTrackingHand, idx: usize) -> Option<[f32; 3]> {
    if idx == 1 {
        return Some([0.0, 0.0, -1.0]);
    }
    if (hand.valid_joint_mask & (1_u32 << idx)) == 0 {
        return None;
    }
    let (_, q_xyzw) = hand.joints[idx].decode();
    Some(Quat::from_xyzw(q_xyzw).rotate([0.0, 0.0, -1.0]))
}

fn joint_pair_angle(hand: &HandTrackingHand, a: usize, b: usize) -> f32 {
    let (Some(da), Some(db)) = (joint_distal_dir(hand, a), joint_distal_dir(hand, b)) else {
        return 0.0;
    };
    let dot = (da[0] * db[0] + da[1] * db[1] + da[2] * db[2]).clamp(-1.0, 1.0);
    dot.acos()
}

/// Computes OpenVR `flFingerCurl` `[0..1]` and `flFingerSplay` `[0..1]` from
/// an OpenXR 26-joint hand snapshot.
pub fn summarize_openxr_hand(hand: &HandTrackingHand) -> VRSkeletalSummaryData_t {
    if (hand.flags & HAND_FLAG_TRACKED) == 0 || !hand.is_well_formed() {
        return VRSkeletalSummaryData_t::default();
    }
    let thumb_bend = joint_pair_angle(hand, 2, 3) + joint_pair_angle(hand, 3, 4);
    let mut flFingerCurl = [0.0_f32; 5];
    flFingerCurl[0] = ((thumb_bend - 0.15) / 1.8).clamp(0.0, 1.0);
    for (slot, base) in [6_usize, 11, 16, 21].into_iter().enumerate() {
        let bend = joint_pair_angle(hand, base, base + 1)
            + joint_pair_angle(hand, base + 1, base + 2)
            + joint_pair_angle(hand, base + 2, base + 3);
        flFingerCurl[slot + 1] = ((bend - 0.15) / 3.8).clamp(0.0, 1.0);
    }
    let flFingerSplay = [
        (joint_pair_angle(hand, 3, 7) / 0.55).clamp(0.0, 1.0),
        (joint_pair_angle(hand, 7, 12) / 0.55).clamp(0.0, 1.0),
        (joint_pair_angle(hand, 12, 17) / 0.55).clamp(0.0, 1.0),
        (joint_pair_angle(hand, 17, 22) / 0.55).clamp(0.0, 1.0),
    ];
    VRSkeletalSummaryData_t {
        flFingerCurl,
        flFingerSplay,
    }
}

/// Converts OpenXR 26-joint wrist-local poses into the 31 SteamVR hand skeleton
/// bones in Model or Parent space.
pub fn build_hand_skeleton_from_openxr(
    side: HandSide,
    hand: &HandTrackingHand,
    space: EVRSkeletalTransformSpace,
) -> [VRBoneTransform_t; SKELETON_BONE_COUNT] {
    let summary = summarize_openxr_hand(hand);
    let fallback_model =
        build_hand_skeleton_bones(side, summary.flFingerCurl, VRSkeletalTransformSpace_Model);
    if (hand.flags & HAND_FLAG_TRACKED) == 0 || !hand.is_well_formed() {
        return build_hand_skeleton_bones(side, summary.flFingerCurl, space);
    }

    let (wrist_p, wrist_q) = wrist_in_ctrl(side);
    let q_xr_wrist_in_ctrl = wrist_q.mul(q_xr_to_vr_wrist(side).conjugate()).normalized();
    let bone_rot = q_xr_to_vr_bone(side);

    let mut model = [to_bone([0.0; 3], Quat::IDENTITY); SKELETON_BONE_COUNT];
    model[0] = to_bone([0.0; 3], Quat::IDENTITY);
    model[1] = to_bone(wrist_p, wrist_q);

    for j in 2..26 {
        if (hand.valid_joint_mask & (1_u32 << j)) != 0 {
            let (rel_pos, q_local_xr_xyzw) = hand.joints[j].decode();
            let rotated = q_xr_wrist_in_ctrl.rotate(rel_pos);
            let pos = [
                wrist_p[0] + rotated[0],
                wrist_p[1] + rotated[1],
                wrist_p[2] + rotated[2],
            ];
            let ori = q_xr_wrist_in_ctrl
                .mul(Quat::from_xyzw(q_local_xr_xyzw))
                .mul(bone_rot)
                .normalized();
            model[j] = to_bone(pos, ori);
        } else {
            model[j] = fallback_model[j];
        }
    }

    for (k, &distal) in DISTAL_BONES.iter().enumerate() {
        model[26 + k] = model[distal];
    }

    if space == VRSkeletalTransformSpace_Model {
        return model;
    }

    let mut parent = model;
    for idx in 2..26 {
        let p = SKELETON_BONE_PARENTS[idx] as usize;
        let (pp, pq) = from_bone(&model[p]);
        let (mp, mq) = from_bone(&model[idx]);
        let inv_p = pq.conjugate().normalized();
        let lp = inv_p.rotate([mp[0] - pp[0], mp[1] - pp[1], mp[2] - pp[2]]);
        let lq = inv_p.mul(mq).normalized();
        parent[idx] = to_bone(lp, lq);
    }
    parent
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::abi::VRSkeletalTransformSpace_Parent;

    fn quat_of(b: &VRBoneTransform_t) -> [f32; 4] {
        let o = b.orientation;
        [o.w, o.x, o.y, o.z]
    }

    #[test]
    fn root_is_raw_and_wrist_is_steamvr_reference() {
        for space in [
            VRSkeletalTransformSpace_Model,
            VRSkeletalTransformSpace_Parent,
        ] {
            let left = build_hand_skeleton_bones(HandSide::Left, [0.3; 5], space);
            assert_eq!(left[0].position.v, [0.0, 0.0, 0.0, 1.0]);
            assert_eq!(quat_of(&left[0]), [1.0, 0.0, 0.0, 0.0]);
            let p = left[1].position.v;
            assert!((p[0] + 0.034_038).abs() < 1e-6);
            assert!((p[1] - 0.036_503).abs() < 1e-6);
            assert!((p[2] - 0.164_722).abs() < 1e-6);
            let q = quat_of(&left[1]);
            let expected = [-0.055_147, -0.078_608, -0.920_279, 0.379_296];
            for i in 0..4 {
                assert!((q[i] - expected[i]).abs() < 1e-4, "q[{i}]={}", q[i]);
            }

            let right = build_hand_skeleton_bones(HandSide::Right, [0.3; 5], space);
            let pr = right[1].position.v;
            assert!((pr[0] - 0.034_038).abs() < 1e-6);
            let qr = quat_of(&right[1]);
            assert!((qr[0] - q[0]).abs() < 1e-6 && (qr[1] - q[1]).abs() < 1e-6);
            assert!((qr[2] + q[2]).abs() < 1e-6 && (qr[3] + q[3]).abs() < 1e-6);
        }
    }

    #[test]
    fn bones_are_finite_and_normalized_for_all_curls() {
        for side in [HandSide::Left, HandSide::Right] {
            for space in [
                VRSkeletalTransformSpace_Model,
                VRSkeletalTransformSpace_Parent,
            ] {
                for curl in [0.0, 0.25, 0.5, 1.0, f32::NAN, 7.0] {
                    for b in build_hand_skeleton_bones(side, [curl; 5], space) {
                        assert_eq!(b.position.v[3], 1.0);
                        assert!(b.position.v.iter().all(|v| v.is_finite()));
                        let n: f32 = quat_of(&b).iter().map(|v| v * v).sum();
                        assert!((n - 1.0).abs() < 1e-4);
                    }
                }
            }
        }
    }

    #[test]
    fn right_hand_mirrors_left_in_model_space() {
        // Mirroring across the YZ plane negates X positions.
        for curl in [0.0, 0.6, 1.0] {
            let l = build_hand_skeleton_bones(
                HandSide::Left,
                [curl; 5],
                VRSkeletalTransformSpace_Model,
            );
            let r = build_hand_skeleton_bones(
                HandSide::Right,
                [curl; 5],
                VRSkeletalTransformSpace_Model,
            );
            for i in 0..SKELETON_BONE_COUNT {
                let (lp, rp) = (l[i].position.v, r[i].position.v);
                assert!(
                    (lp[0] + rp[0]).abs() < 1e-5,
                    "bone {i} x {} {}",
                    lp[0],
                    rp[0]
                );
                assert!((lp[1] - rp[1]).abs() < 1e-5, "bone {i} y");
                assert!((lp[2] - rp[2]).abs() < 1e-5, "bone {i} z");
            }
        }
    }

    #[test]
    fn model_space_chains_parent_space_and_aux_follow_distal() {
        let parent =
            build_hand_skeleton_bones(HandSide::Left, [0.4; 5], VRSkeletalTransformSpace_Parent);
        let model =
            build_hand_skeleton_bones(HandSide::Left, [0.4; 5], VRSkeletalTransformSpace_Model);
        // Index proximal (7) = model(index metacarpal 6) ∘ parent(7).
        let (pp, pq) = from_bone(&model[6]);
        let (lp, lq) = from_bone(&parent[7]);
        let r = pq.rotate(lp);
        let (mp, mq) = from_bone(&model[7]);
        for i in 0..3 {
            assert!((mp[i] - (pp[i] + r[i])).abs() < 1e-6);
        }
        let expected = pq.mul(lq).normalized();
        assert!((mq.w - expected.w).abs() < 1e-5 && (mq.y - expected.y).abs() < 1e-5);
        for (k, &distal) in DISTAL_BONES.iter().enumerate() {
            assert_eq!(model[26 + k], model[distal]);
            assert_eq!(parent[26 + k], model[distal]);
        }
    }

    fn make_openxr_test_hand(curled: bool) -> HandTrackingHand {
        use snail_core::{CompactHandJoint, HAND_ALL_JOINTS_MASK, HAND_JOINT_COUNT};
        let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
        let bend = |rad: f32| -> [f32; 4] {
            let (s, c) = (rad * 0.5).sin_cos();
            // Positive pitch about -X bends distal -Z toward palm -Y in OpenXR.
            [-s, 0.0, 0.0, c]
        };
        let thumb_bend = if curled { 1.1 } else { 0.0 };
        let prox_bend = if curled { 1.3 } else { 0.0 };
        let inter_bend = if curled { 1.4 } else { 0.0 };
        let dist_bend = if curled { 1.2 } else { 0.0 };

        joints[2] = CompactHandJoint::encode([0.02, -0.01, -0.03], [0.0, 0.0, 0.0, 1.0]).unwrap();
        joints[3] = CompactHandJoint::encode([0.03, -0.01, -0.06], bend(thumb_bend * 0.8)).unwrap();
        joints[4] = CompactHandJoint::encode([0.03, -0.02, -0.09], bend(thumb_bend * 1.8)).unwrap();
        joints[5] = CompactHandJoint::encode([0.03, -0.02, -0.11], bend(thumb_bend * 1.8)).unwrap();

        for (slot, base) in [6_usize, 11, 16, 21].into_iter().enumerate() {
            let x = (slot as f32 - 1.5) * 0.018;
            joints[base] = CompactHandJoint::encode([x, 0.0, -0.03], [0.0, 0.0, 0.0, 1.0]).unwrap();
            joints[base + 1] = CompactHandJoint::encode([x, 0.0, -0.09], bend(prox_bend)).unwrap();
            joints[base + 2] =
                CompactHandJoint::encode([x, -0.01, -0.13], bend(prox_bend + inter_bend * 0.5))
                    .unwrap();
            joints[base + 3] = CompactHandJoint::encode(
                [x, -0.02, -0.16],
                bend(prox_bend + inter_bend + dist_bend),
            )
            .unwrap();
            joints[base + 4] = CompactHandJoint::encode(
                [x, -0.02, -0.18],
                bend(prox_bend + inter_bend + dist_bend),
            )
            .unwrap();
        }
        HandTrackingHand {
            flags: HAND_FLAG_TRACKED,
            pinch_strength: [0; 4],
            wrist_position: [0.25, 1.15, -0.35],
            wrist_orientation: [0.0, 0.0, 0.0, 1.0],
            valid_joint_mask: HAND_ALL_JOINTS_MASK,
            joints,
        }
    }

    #[test]
    fn openxr_summary_distinguishes_open_hand_and_fist() {
        let open = summarize_openxr_hand(&make_openxr_test_hand(false));
        let fist = summarize_openxr_hand(&make_openxr_test_hand(true));
        for f in 0..5 {
            assert!(
                open.flFingerCurl[f] < 0.05,
                "open[{f}]={}",
                open.flFingerCurl[f]
            );
            assert!(
                fist.flFingerCurl[f] > 0.75,
                "fist[{f}]={}",
                fist.flFingerCurl[f]
            );
        }
    }

    #[test]
    fn openxr_wrist_pose_and_skeleton_chain_consistently_for_both_hands() {
        let mut hand = make_openxr_test_hand(false);
        // Arbitrary unit wrist rotation in STAGE space.
        let q = Quat {
            w: 0.6,
            x: 0.4,
            y: -0.3,
            z: 0.62,
        }
        .normalized();
        hand.wrist_orientation = q.to_xyzw();

        for side in [HandSide::Left, HandSide::Right] {
            let ctrl = controller_pose_from_openxr_wrist(side, &hand).unwrap();
            let ctrl_q = Quat::from_xyzw(ctrl.pose.orientation);
            let parent =
                build_hand_skeleton_from_openxr(side, &hand, VRSkeletalTransformSpace_Parent);
            let model =
                build_hand_skeleton_from_openxr(side, &hand, VRSkeletalTransformSpace_Model);

            // Virtual controller pose * model[1] reproduces the OpenXR wrist position and orientation.
            let (wp, wq) = from_bone(&model[1]);
            let rot_wp = ctrl_q.rotate(wp);
            for (axis, &rot_c) in rot_wp.iter().enumerate() {
                let got = ctrl.pose.position[axis] + rot_c;
                assert!((got - hand.wrist_position[axis]).abs() < 1e-4);
            }
            let got_world_wq = ctrl_q.mul(wq).normalized();
            let want_world_wq = q.mul(q_xr_to_vr_wrist(side)).normalized();
            let dot = (got_world_wq.w * want_world_wq.w
                + got_world_wq.x * want_world_wq.x
                + got_world_wq.y * want_world_wq.y
                + got_world_wq.z * want_world_wq.z)
                .abs();
            assert!(dot > 0.9999, "wrist quat dot={dot}");

            // Parent -> Model chaining holds for every bone 1..26.
            for idx in 1..26 {
                let p = SKELETON_BONE_PARENTS[idx] as usize;
                let (pp, pq) = from_bone(&model[p]);
                let (lp, lq) = from_bone(&parent[idx]);
                let (mp, mq) = from_bone(&model[idx]);
                let rp = pq.rotate(lp);
                for (axis, &rp_c) in rp.iter().enumerate() {
                    assert!((mp[axis] - (pp[axis] + rp_c)).abs() < 1e-4);
                }
                let expected_q = pq.mul(lq).normalized();
                let bdot = (mq.w * expected_q.w
                    + mq.x * expected_q.x
                    + mq.y * expected_q.y
                    + mq.z * expected_q.z)
                    .abs();
                assert!(bdot > 0.9999, "bone {idx} dot={bdot}");
            }

            // Aux bones match distal and appear identically in Parent & Model.
            for (k, &distal) in DISTAL_BONES.iter().enumerate() {
                assert_eq!(model[26 + k], model[distal]);
                assert_eq!(parent[26 + k], model[distal]);
            }
        }
    }

    #[test]
    fn curling_moves_fingertips_toward_the_palm() {
        let open =
            build_hand_skeleton_bones(HandSide::Left, [0.0; 5], VRSkeletalTransformSpace_Model);
        let fist =
            build_hand_skeleton_bones(HandSide::Left, [1.0; 5], VRSkeletalTransformSpace_Model);
        let wrist = open[1].position.v;
        let dist = |b: &VRBoneTransform_t| {
            let p = b.position.v;
            ((p[0] - wrist[0]).powi(2) + (p[1] - wrist[1]).powi(2) + (p[2] - wrist[2]).powi(2))
                .sqrt()
        };
        for tip in [5, 10, 15, 20, 25] {
            assert!(
                dist(&fist[tip]) < dist(&open[tip]) - 0.02,
                "tip {tip}: open {} fist {}",
                dist(&open[tip]),
                dist(&fist[tip])
            );
        }
    }
}
