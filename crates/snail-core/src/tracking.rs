//! Runtime-independent tracking state and spatial provenance.

use crate::{ControllerId, Pose, TimestampNs};

/// Validity/provenance state of one independently tracked pose component.
///
/// A valid component may be inferred by the runtime without being actively
/// tracked. Encoding the three states as an enum makes "tracked but invalid"
/// unrepresentable at the runtime-neutral boundary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PoseComponentState {
    /// The component must not be consumed.
    Invalid,
    /// The component is valid but not reported as actively tracked.
    Valid,
    /// The component is valid and actively tracked.
    Tracked,
}

impl PoseComponentState {
    /// Returns whether the component value may be consumed.
    pub const fn is_valid(self) -> bool {
        !matches!(self, Self::Invalid)
    }

    /// Returns whether the source reports active tracking.
    pub const fn is_tracked(self) -> bool {
        matches!(self, Self::Tracked)
    }
}

/// Independent validity state for every component carried by a [`Pose`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PoseValidity {
    /// Position validity and tracking provenance.
    pub position: PoseComponentState,
    /// Orientation validity and tracking provenance.
    pub orientation: PoseComponentState,
    /// Whether linear velocity may be consumed.
    pub linear_velocity_valid: bool,
    /// Whether angular velocity may be consumed.
    pub angular_velocity_valid: bool,
}

impl PoseValidity {
    /// No component is valid.
    pub const INVALID: Self = Self {
        position: PoseComponentState::Invalid,
        orientation: PoseComponentState::Invalid,
        linear_velocity_valid: false,
        angular_velocity_valid: false,
    };
}

/// A pose and the source-provided meaning of all its components.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PoseSample {
    /// Pose components in SnailXR coordinates and units.
    pub pose: Pose,
    /// Independent component validity and tracking provenance.
    pub validity: PoseValidity,
    /// Whether the source evaluated the pose for a future target.
    pub predicted: bool,
}

impl PoseSample {
    /// Marks this sample as a controller held for a long time without tracking.
    ///
    /// Convention shared by the server controller guard and `snail-vrclient`,
    /// needing no change to the wire or the local IPC format: position `Valid`
    /// (never `Tracked`), linear velocity invalid and zero, and angular
    /// velocity flagged valid but exactly zero. A held controller otherwise
    /// has both velocities invalid, so the combination is distinguishable.
    pub fn mark_long_hold(&mut self) {
        self.validity.position = PoseComponentState::Valid;
        self.validity.linear_velocity_valid = false;
        self.validity.angular_velocity_valid = true;
        self.pose.linear_velocity = [0.0; 3];
        self.pose.angular_velocity = [0.0; 3];
    }

    /// Returns whether [`Self::mark_long_hold`] was applied: position `Valid`,
    /// linear velocity invalid and zero, angular velocity valid and exactly zero.
    pub fn is_long_hold(&self) -> bool {
        self.validity.position == PoseComponentState::Valid
            && !self.validity.linear_velocity_valid
            && self.validity.angular_velocity_valid
            && self.pose.linear_velocity == [0.0; 3]
            && self.pose.angular_velocity == [0.0; 3]
    }
}

/// Nonzero generation of a reference-space interpretation.
///
/// Producers advance the generation whenever recentering or lifecycle changes
/// invalidate continuity. Consumers must not infer continuity across unequal
/// generations.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(transparent)]
pub struct ReferenceSpaceGeneration(u32);

impl ReferenceSpaceGeneration {
    /// First valid generation for a new spatial session.
    pub const INITIAL: Self = Self(1);

    /// Creates a generation, rejecting the reserved zero value.
    pub const fn new(value: u32) -> Option<Self> {
        if value == 0 {
            None
        } else {
            Some(Self(value))
        }
    }

    /// Returns the integer representation used at serialization boundaries.
    pub const fn get(self) -> u32 {
        self.0
    }

    /// Advances without silently wrapping to the reserved zero value.
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }
}

/// One primary controller pose in a runtime-neutral local snapshot.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControllerPoseSample {
    /// Stable controller identity within the spatial session.
    pub controller_id: ControllerId,
    /// Grip pose and independent component state.
    pub pose: PoseSample,
}

/// Fixed-size local tracking sample before sequence or wire policy is applied.
///
/// Runtime adapters produce this value. Composition roots add protocol
/// sequence numbers and negotiated input state later; core owns neither.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackingSnapshot {
    /// Headset monotonic time captured after all location queries completed.
    pub observed_time: TimestampNs,
    /// Headset monotonic evaluation time shared by every included pose.
    pub pose_time: TimestampNs,
    /// Headset monotonic display target used for the location query.
    pub target_display_time: TimestampNs,
    /// Spatial interpretation shared by the head and controller poses.
    pub reference_space_generation: ReferenceSpaceGeneration,
    /// View-space pose relative to the chosen base space.
    pub head: PoseSample,
    /// Active primary-controller grip poses in left/right slots.
    pub controllers: [Option<ControllerPoseSample>; 2],
}

/// Touch Plus button bitmask definitions and wire 32-bit pressed/touched packing.
pub mod touch_plus_buttons {
    pub const A: u64 = 1 << 0;
    pub const B: u64 = 1 << 1;
    pub const X: u64 = 1 << 2;
    pub const Y: u64 = 1 << 3;
    pub const MENU: u64 = 1 << 4;
    pub const SYSTEM: u64 = 1 << 5;
    pub const TRIGGER_CLICK: u64 = 1 << 6;
    pub const GRIP_CLICK: u64 = 1 << 7;
    pub const THUMBSTICK_CLICK: u64 = 1 << 8;
    pub const THUMBREST: u64 = 1 << 9;
    /// Synthetic, left hand only: the headset is dragging the world (Menu held).
    /// Never a physical button; only meaningful with `SPACE_DRAG_V1` negotiated.
    pub const SPACE_DRAG_HOLD: u64 = 1 << 10;
    /// Synthetic, left hand only: reset the dragged world (level, rising edge counts).
    pub const SPACE_DRAG_RESET: u64 = 1 << 11;
    /// Both synthetic space-drag bits. Games never see them.
    pub const SPACE_DRAG_MASK: u64 = SPACE_DRAG_HOLD | SPACE_DRAG_RESET;
    pub const KNOWN_MASK: u64 =
        A | B | X | Y | MENU | SYSTEM | TRIGGER_CLICK | GRIP_CLICK | THUMBSTICK_CLICK | THUMBREST;

    /// Bit shift storing capacitive touch flags in the upper half of `ControllerState.buttons`.
    pub const TOUCH_SHIFT: u32 = 16;

    /// Packs pressed (low 16 bits) and capacitive touch (high 16 bits) into wire `u32`.
    pub const fn pack_wire_buttons(pressed: u16, touched: u16) -> u32 {
        (pressed as u32) | ((touched as u32) << TOUCH_SHIFT)
    }

    /// Unpacks `(buttons_pressed, buttons_touched)` from wire `ControllerState.buttons`.
    /// Every pressed button also marks its corresponding capacitive touch bit.
    pub const fn unpack_wire_buttons(wire: u32) -> (u64, u64) {
        let pressed = (wire & 0xFFFF) as u64;
        let touched = ((wire >> TOUCH_SHIFT) as u64) | pressed;
        (pressed, touched)
    }
}

/// Primary controller digital buttons, capacitive touches, and analog axes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ControllerInputSnapshot {
    pub buttons_pressed: u16,
    pub buttons_touched: u16,
    pub trigger: f32,
    pub grip: f32,
    pub thumbstick: [f32; 2],
}

impl ControllerInputSnapshot {
    pub const ZERO: Self = Self {
        buttons_pressed: 0,
        buttons_touched: 0,
        trigger: 0.0,
        grip: 0.0,
        thumbstick: [0.0; 2],
    };

    pub const fn to_wire_buttons(self) -> u32 {
        touch_plus_buttons::pack_wire_buttons(self.buttons_pressed, self.buttons_touched)
    }
}

/// Transport-neutral haptic vibration request targeted at one controller.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HapticPulse {
    pub controller_id: ControllerId,
    pub duration_ns: u64,
    pub frequency_hz: f32,
    pub amplitude: f32,
}

/// Number of joints reported per hand by OpenXR `XR_EXT_hand_tracking`.
pub const HAND_JOINT_COUNT: usize = 26;

/// Bitmask covering all 26 OpenXR hand joints (`0..26`).
pub const HAND_ALL_JOINTS_MASK: u32 = (1_u32 << HAND_JOINT_COUNT) - 1;

/// [`HandTrackingHand::flags`] bit: hand is currently tracked by the runtime.
pub const HAND_FLAG_TRACKED: u8 = 1 << 0;

/// [`HandTrackingHand::flags`] bit: [`HandTrackingHand::pinch_strength`] holds valid values.
pub const HAND_FLAG_PINCH_VALID: u8 = 1 << 1;

/// Known [`HandTrackingHand::flags`] bits.
pub const HAND_FLAGS_KNOWN: u8 = HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID;

/// Compact wrist-local hand joint pose (14 bytes).
///
/// Position is relative to the wrist joint in 0.1 mm increments (`±3.2767 m`);
/// orientation is wrist-local `xyzw` unit quaternion scaled by `32767`.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct CompactHandJoint {
    pub rel_pos_tenth_mm: [i16; 3],
    pub local_orient_q15: [i16; 4],
}

impl CompactHandJoint {
    pub const IDENTITY: Self = Self {
        rel_pos_tenth_mm: [0; 3],
        local_orient_q15: [0, 0, 0, i16::MAX],
    };

    /// Quantizes wrist-local position (metres) and orientation (`[x, y, z, w]`).
    pub fn encode(rel_pos_m: [f32; 3], local_orient_xyzw: [f32; 4]) -> Option<Self> {
        if !rel_pos_m.iter().all(|v| v.is_finite())
            || !local_orient_xyzw.iter().all(|v| v.is_finite())
        {
            return None;
        }
        let rel_pos_tenth_mm =
            rel_pos_m.map(|v| (v * 10_000.0).round().clamp(-32_767.0, 32_767.0) as i16);
        let norm_sq: f32 = local_orient_xyzw.iter().map(|v| v * v).sum();
        let q = if norm_sq > 1e-12 {
            let inv = norm_sq.sqrt().recip();
            local_orient_xyzw.map(|v| v * inv)
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        let local_orient_q15 = q.map(|v| (v * 32_767.0).round().clamp(-32_767.0, 32_767.0) as i16);
        Some(Self {
            rel_pos_tenth_mm,
            local_orient_q15,
        })
    }

    /// Dequantizes to wrist-local `(position_m, orientation_xyzw)` with a normalized quaternion.
    pub fn decode(self) -> ([f32; 3], [f32; 4]) {
        let pos = self.rel_pos_tenth_mm.map(|v| f32::from(v) / 10_000.0);
        let raw_q = self.local_orient_q15.map(|v| f32::from(v) / 32_767.0);
        let norm_sq: f32 = raw_q.iter().map(|v| v * v).sum();
        let q = if norm_sq > 1e-12 {
            let inv = norm_sq.sqrt().recip();
            raw_q.map(|v| v * inv)
        } else {
            [0.0, 0.0, 0.0, 1.0]
        };
        (pos, q)
    }
}

/// Tracked hand state in OpenXR STAGE space (`wrist_*`) with wrist-local joints.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandTrackingHand {
    pub flags: u8,
    /// Pinch strength `[index, middle, ring, little]` in `0..=255`.
    pub pinch_strength: [u8; 4],
    /// Wrist joint position `[x, y, z]` in STAGE space (metres).
    pub wrist_position: [f32; 3],
    /// Wrist joint orientation `[x, y, z, w]` in STAGE space.
    pub wrist_orientation: [f32; 4],
    /// Bitmask of valid joints (`0..26`, matching `XrHandJointEXT`).
    pub valid_joint_mask: u32,
    pub joints: [CompactHandJoint; HAND_JOINT_COUNT],
}

impl Default for HandTrackingHand {
    fn default() -> Self {
        Self {
            flags: 0,
            pinch_strength: [0; 4],
            wrist_position: [0.0; 3],
            wrist_orientation: [0.0, 0.0, 0.0, 1.0],
            valid_joint_mask: 0,
            joints: [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT],
        }
    }
}

impl HandTrackingHand {
    pub fn is_well_formed(&self) -> bool {
        if (self.flags & !HAND_FLAGS_KNOWN) != 0 {
            return false;
        }
        if (self.valid_joint_mask & !HAND_ALL_JOINTS_MASK) != 0 {
            return false;
        }
        if !self.wrist_position.iter().all(|v| v.is_finite())
            || !self.wrist_orientation.iter().all(|v| v.is_finite())
        {
            return false;
        }
        let norm_sq: f32 = self.wrist_orientation.iter().map(|v| v * v).sum();
        norm_sq.is_finite() && (norm_sq - 1.0).abs() <= 0.02
    }
}

/// Latest-state local hand tracking sample (`[left, right]`) produced by OpenXR.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandTrackingSnapshot {
    pub observed_time: TimestampNs,
    pub pose_time: TimestampNs,
    pub reference_space_generation: ReferenceSpaceGeneration,
    pub hands: [Option<HandTrackingHand>; 2],
}

#[cfg(test)]
mod tests {
    use super::{PoseComponentState, PoseSample, PoseValidity, ReferenceSpaceGeneration};
    use crate::Pose;

    #[test]
    fn component_state_cannot_report_invalid_as_tracked() {
        assert!(!PoseComponentState::Invalid.is_valid());
        assert!(!PoseComponentState::Invalid.is_tracked());
        assert!(PoseComponentState::Valid.is_valid());
        assert!(!PoseComponentState::Valid.is_tracked());
        assert!(PoseComponentState::Tracked.is_valid());
        assert!(PoseComponentState::Tracked.is_tracked());
    }

    #[test]
    fn reference_generation_is_nonzero_and_does_not_wrap() {
        assert_eq!(ReferenceSpaceGeneration::new(0), None);
        assert_eq!(ReferenceSpaceGeneration::INITIAL.get(), 1);
        assert_eq!(
            ReferenceSpaceGeneration::INITIAL.checked_next(),
            ReferenceSpaceGeneration::new(2)
        );
        assert_eq!(
            ReferenceSpaceGeneration::new(u32::MAX)
                .expect("maximum is nonzero")
                .checked_next(),
            None
        );
    }

    #[test]
    fn long_hold_marker_is_distinct_from_a_plain_hold_and_live_data() {
        let mut sample = PoseSample {
            pose: Pose::IDENTITY,
            validity: PoseValidity {
                position: PoseComponentState::Valid,
                orientation: PoseComponentState::Tracked,
                linear_velocity_valid: false,
                angular_velocity_valid: false,
            },
            predicted: false,
        };
        assert!(!sample.is_long_hold(), "a plain hold has no valid velocity");
        sample.pose.linear_velocity = [1.0, 0.0, 0.0];
        sample.mark_long_hold();
        assert!(sample.is_long_hold());
        assert_eq!(sample.pose.linear_velocity, [0.0; 3]);
        sample.validity.position = PoseComponentState::Tracked;
        assert!(!sample.is_long_hold(), "tracked data is never a hold");
        sample.mark_long_hold();
        sample.pose.angular_velocity = [0.0, 0.1, 0.0];
        assert!(
            !sample.is_long_hold(),
            "live angular velocity is not a marker"
        );
    }

    #[test]
    fn compact_hand_joint_round_trips_and_hand_validates() {
        let j =
            super::CompactHandJoint::encode([0.0425, -0.015, 0.08], [0.0, 0.0, 0.0, 1.0]).unwrap();
        let (pos, q) = j.decode();
        assert!((pos[0] - 0.0425).abs() < 2e-4);
        assert!((pos[1] + 0.015).abs() < 2e-4);
        assert!((pos[2] - 0.08).abs() < 2e-4);
        assert!((q[3] - 1.0).abs() < 1e-4);
        assert!(
            super::CompactHandJoint::encode([f32::NAN, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]).is_none()
        );

        let mut hand = super::HandTrackingHand::default();
        assert!(hand.is_well_formed());
        hand.valid_joint_mask = 1 << 26;
        assert!(!hand.is_well_formed());
        hand.valid_joint_mask = super::HAND_ALL_JOINTS_MASK;
        hand.wrist_orientation = [0.0; 4];
        assert!(!hand.is_well_formed());
    }
}
