//! Fixed byte vectors and validation tests for v0.19 `USER_PRESENCE_V1`.

use snail_core::{
    ClockDomain, ControllerId, Pose, PoseComponentState, PoseSample, PoseValidity, SessionId,
    TimestampNs,
};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, CapabilityFlags, ControllerState,
    DecodeError, EncodeError, Envelope, Message, PoseFlags, ProtocolVersion, Sequence, TrackedPose,
    TrackingPacket, HEADER_LEN, MAX_TRACKING_PAYLOAD_BYTES, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    USER_PRESENCE_MINOR,
};

fn valid_sample() -> PoseSample {
    PoseSample {
        pose: Pose {
            position: [0.1, 1.5, -0.2],
            orientation: [0.0, 0.0, 0.0, 1.0],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
        },
        validity: PoseValidity {
            position: PoseComponentState::Tracked,
            orientation: PoseComponentState::Tracked,
            linear_velocity_valid: true,
            angular_velocity_valid: true,
        },
        predicted: false,
    }
}

fn sample_packet(head_flags: PoseFlags, ctrl_flags: PoseFlags) -> TrackingPacket {
    TrackingPacket {
        sequence: Sequence::new(7),
        observed_time: TimestampNs::new(ClockDomain::Headset, 100),
        pose_time: TimestampNs::new(ClockDomain::Headset, 100),
        target_display_time: TimestampNs::new(ClockDomain::Headset, 111),
        reference_space_generation: Some(1),
        head: TrackedPose {
            pose: valid_sample().pose,
            flags: head_flags,
        },
        controllers: [
            Some(ControllerState {
                controller_id: ControllerId::LEFT,
                tracked_pose: TrackedPose {
                    pose: valid_sample().pose,
                    flags: ctrl_flags,
                },
                buttons: 0,
                trigger: 0.0,
                grip: 0.0,
                thumbstick: [0.0, 0.0],
            }),
            None,
        ],
    }
}

#[test]
fn v019_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= USER_PRESENCE_MINOR) };
    assert_eq!(USER_PRESENCE_MINOR, 19);
    assert_eq!(CapabilityFlags::USER_PRESENCE_V1.bits(), 1 << 22);
    assert_eq!(PoseFlags::USER_ABSENT.bits(), 1 << 8);
}

#[test]
fn user_absent_round_trips_in_v19_and_is_rejected_below_v19_or_on_controllers() {
    let v19 = ProtocolVersion::new(PROTOCOL_MAJOR, USER_PRESENCE_MINOR);
    let v18 = ProtocolVersion::new(PROTOCOL_MAJOR, 18);
    let session = SessionId::new(11);
    let base_flags = TrackedPose::from(valid_sample()).flags;

    let env = Envelope {
        version: v19,
        session_id: session,
        message: Message::Tracking(sample_packet(
            base_flags.union(PoseFlags::USER_ABSENT),
            base_flags,
        )),
    };
    let mut buf = [0_u8; HEADER_LEN + MAX_TRACKING_PAYLOAD_BYTES];
    let n = encode_message(&env, &mut buf).unwrap();
    let decoded = decode_message(&buf[..n]).unwrap();
    assert_eq!(decoded, env);

    // Reject USER_ABSENT on head when encoding in v0.18.
    let env_v18 = Envelope {
        version: v18,
        ..env
    };
    assert!(matches!(
        encode_message(&env_v18, &mut buf),
        Err(EncodeError::InvalidField("tracking.head"))
    ));

    // Reject USER_ABSENT on head when decoding a corrupted v0.18 wire buffer.
    let mut corrupted_v18 = buf[..n].to_vec();
    corrupted_v18[6..8].copy_from_slice(&18_u16.to_le_bytes());
    assert!(matches!(
        decode_message(&corrupted_v18),
        Err(DecodeError::InvalidField("pose.flags"))
    ));

    // Reject USER_ABSENT on a controller in v0.19 (both encode and decode).
    let bad_ctrl = Envelope {
        version: v19,
        session_id: session,
        message: Message::Tracking(sample_packet(
            base_flags,
            base_flags.union(PoseFlags::USER_ABSENT),
        )),
    };
    assert!(matches!(
        encode_message(&bad_ctrl, &mut buf),
        Err(EncodeError::InvalidField("tracking.controller.flags"))
    ));

    // Corrupt controller flags inside a valid v0.19 packet (right after head + presence byte).
    // Header (32) + seq (4) + 3*ts (27) + head TrackedPose (54) + presence (1) + ctrl_id (2) + pose (52) = offset 172.
    let mut corrupted_ctrl = buf[..n].to_vec();
    let ctrl_flags_off = HEADER_LEN + 4 + 3 * 9 + (52 + 2) + 1 + 2 + 52;
    let ctrl_flags = base_flags
        .union(PoseFlags::USER_ABSENT)
        .bits()
        .to_le_bytes();
    corrupted_ctrl[ctrl_flags_off..ctrl_flags_off + 2].copy_from_slice(&ctrl_flags);
    assert!(matches!(
        decode_message(&corrupted_ctrl),
        Err(DecodeError::InvalidField("tracking.controller.flags"))
    ));

    assert!(capability_negotiated(
        v19,
        CapabilityFlags::USER_PRESENCE_V1,
        CapabilityFlags::USER_PRESENCE_V1
    ));
    assert!(!capability_negotiated(
        v18,
        CapabilityFlags::USER_PRESENCE_V1,
        CapabilityFlags::USER_PRESENCE_V1
    ));
}
