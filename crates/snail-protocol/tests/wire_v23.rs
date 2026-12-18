//! Fixed byte vectors and validation tests for v0.23 `META_BODY_V1`.

use snail_core::{ClockDomain, SessionId, TimestampNs};
use snail_protocol::{
    decode_message, encode_message, message_permitted, BodyCalibration, BodyCommand, BodyFidelity,
    BodyJoint, BodyJointsPacket, BodyRequest, BodySkeleton, BodySkeletonJoint, CapabilityFlags,
    DecodeError, EncodeError, Envelope, Message, MessageType, MetaBodyJoint, PackedQuat,
    ProtocolVersion, Sequence, SettingId, SettingRange, SlimeLink, TrackerEntry, TrackerHealth,
    TrackingResult, TrackingStatus, BODY_JOINTS_HEADER_LEN, BODY_JOINTS_LEN,
    BODY_JOINT_ORIENTATION_TRACKED, BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED,
    BODY_JOINT_POSITION_VALID, BODY_JOINT_WIRE_LEN, BODY_META_SUPERVISOR_DEFAULT,
    BODY_META_SUPERVISOR_PROFILES, BODY_META_SUPERVISOR_RANGE, BODY_SKELETON_LEN,
    BODY_SOURCE_META_RANGE, BODY_SOURCE_RANGE, HEADER_LEN, MAX_CONTROL_PAYLOAD_BYTES,
    MAX_TRACKING_ENTRIES, META_BODY_JOINT_COUNT, META_BODY_MINOR, PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

const V22: ProtocolVersion = ProtocolVersion::new(PROTOCOL_MAJOR, 22);
const V23: ProtocolVersion = ProtocolVersion::new(PROTOCOL_MAJOR, META_BODY_MINOR);
const ALL_FLAGS: u8 = BODY_JOINT_ORIENTATION_VALID
    | BODY_JOINT_POSITION_VALID
    | BODY_JOINT_ORIENTATION_TRACKED
    | BODY_JOINT_POSITION_TRACKED;

fn envelope(version: ProtocolVersion, message: Message<'static>) -> Envelope<'static> {
    Envelope {
        version,
        session_id: SessionId::new(7),
        message,
    }
}

fn encode(version: ProtocolVersion, message: Message<'static>) -> Result<Vec<u8>, EncodeError> {
    let mut buf = vec![0_u8; 1024];
    let n = encode_message(&envelope(version, message), &mut buf)?;
    buf.truncate(n);
    Ok(buf)
}

fn joints() -> BodyJointsPacket {
    let mut joints = [BodyJoint::MISSING; META_BODY_JOINT_COUNT];
    for (i, joint) in joints.iter_mut().enumerate() {
        *joint = BodyJoint {
            position: [0.01 * i as f32, 1.0 - 0.05 * i as f32, -0.2],
            orientation: PackedQuat::from_xyzw([0.0, 0.258_819, 0.0, 0.965_926]).unwrap(),
            flags: ALL_FLAGS,
        };
    }
    joints[MetaBodyJoint::LeftFootBall.index()] = BodyJoint::MISSING;
    BodyJointsPacket {
        sequence: Sequence::new(0x0102_0304),
        pose_time: TimestampNs::new(ClockDomain::Headset, 0x0506_0708),
        reference_space_generation: 2,
        active: true,
        paused: false,
        confidence: 87,
        skeleton_changed_count: 3,
        fidelity: BodyFidelity::High,
        calibration: BodyCalibration::Valid,
        joints,
    }
}

fn skeleton() -> BodySkeleton {
    let mut joints = [BodySkeletonJoint {
        position: [0.0; 3],
        orientation: PackedQuat::IDENTITY,
    }; META_BODY_JOINT_COUNT];
    joints[MetaBodyJoint::Head.index()].position = [0.0, 1.62, 0.0];
    BodySkeleton {
        sequence: Sequence::new(9),
        skeleton_changed_count: 3,
        joints,
    }
}

fn meta_status(source: u8, health: TrackerHealth) -> TrackingStatus {
    let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
    trackers[0] = TrackerEntry {
        role: 1,
        health,
        battery_percent: None,
        tps: 72,
    };
    TrackingStatus {
        sequence: Sequence::new(0),
        result: TrackingResult::Report,
        source,
        link: SlimeLink::Disabled,
        paused: false,
        resetting: None,
        count: 1,
        trackers,
    }
}

#[test]
fn v023_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= META_BODY_MINOR) };
    assert_eq!(META_BODY_MINOR, 23);
    assert_eq!(MessageType::BodyJoints as u8, 51);
    assert_eq!(MessageType::BodySkeleton as u8, 52);
    assert_eq!(CapabilityFlags::META_BODY_V1.bits(), 1 << 26);
    assert_eq!(SettingId::BODY_META_FIDELITY.get(), 45);
    assert_eq!(SettingId::BODY_META_SUPERVISOR.get(), 46);
    assert_eq!(SettingId::BODY_META_LEG_LOCK.get(), 47);
    assert_eq!(
        snail_protocol::BODY_META_LEG_LOCK_RANGE,
        SettingRange::Enum { options: 3 }
    );
    assert_eq!(BODY_SOURCE_RANGE, SettingRange::Enum { options: 4 });
    assert_eq!(BODY_SOURCE_META_RANGE, SettingRange::Enum { options: 5 });
    assert_eq!(
        BODY_META_SUPERVISOR_RANGE,
        SettingRange::Enum { options: 4 }
    );
    assert_eq!(
        BODY_META_SUPERVISOR_PROFILES[usize::from(BODY_META_SUPERVISOR_DEFAULT)],
        "balanced"
    );
    assert_eq!(BodyRequest::ResetCalibration as u8, 5);
    assert_eq!(TrackerHealth::Held as u8, 6);
    assert_eq!(BODY_JOINTS_HEADER_LEN, 25);
    assert_eq!(BODY_JOINT_WIRE_LEN, 17);
    assert_eq!(BODY_JOINTS_LEN, 314);
    assert_eq!(BODY_SKELETON_LEN, 280);
    const { assert!(BODY_JOINTS_LEN <= MAX_CONTROL_PAYLOAD_BYTES) };
}

#[test]
fn body_joints_have_fixed_bytes_and_round_trip() {
    let message = Message::BodyJoints(joints());
    let bytes = encode(V23, message).unwrap();
    assert_eq!(bytes.len(), HEADER_LEN + BODY_JOINTS_LEN);
    let payload = &bytes[HEADER_LEN..];
    assert_eq!(
        &payload[..BODY_JOINTS_HEADER_LEN],
        &[
            4, 3, 2, 1, // sequence
            1, 8, 7, 6, 5, 0, 0, 0, 0, // pose_time (headset domain)
            2, 0, 0, 0,  // reference_space_generation
            1,  // flags: active
            87, // confidence
            3, 0, 0, 0, // skeleton_changed_count
            2, // fidelity: high
            1, // calibration: valid
        ]
    );
    let hips = &payload[BODY_JOINTS_HEADER_LEN..BODY_JOINTS_HEADER_LEN + BODY_JOINT_WIRE_LEN];
    assert_eq!(
        &hips[..12],
        &[0, 0, 0, 0, 0, 0, 0x80, 0x3f, 0xcd, 0xcc, 0x4c, 0xbe]
    );
    assert_eq!(hips[16], ALL_FLAGS);
    let decoded = decode_message(&bytes).unwrap();
    assert_eq!(decoded, envelope(V23, message));
    let Message::BodyJoints(packet) = decoded.message else {
        unreachable!()
    };
    assert!(!packet.joint(MetaBodyJoint::LeftFootBall).is_valid());
    assert!(packet.joint(MetaBodyJoint::Hips).is_valid());
}

#[test]
fn a_paused_body_round_trips() {
    let mut packet = joints();
    packet.active = false;
    packet.paused = true;
    let bytes = encode(V23, Message::BodyJoints(packet)).unwrap();
    assert_eq!(bytes[HEADER_LEN + 17], 2);
    let decoded = decode_message(&bytes).unwrap().message;
    assert_eq!(decoded, Message::BodyJoints(packet));
    packet.active = true;
    assert!(encode(V23, Message::BodyJoints(packet)).is_err());
}

#[test]
fn body_skeleton_round_trips() {
    let message = Message::BodySkeleton(skeleton());
    let bytes = encode(V23, message).unwrap();
    assert_eq!(bytes.len(), HEADER_LEN + BODY_SKELETON_LEN);
    assert_eq!(
        &bytes[HEADER_LEN..HEADER_LEN + 8],
        &[9, 0, 0, 0, 3, 0, 0, 0]
    );
    assert_eq!(decode_message(&bytes).unwrap(), envelope(V23, message));
}

#[test]
fn malformed_packets_are_rejected() {
    let mut bad = joints();
    bad.confidence = 101;
    assert!(encode(V23, Message::BodyJoints(bad)).is_err());

    let mut bad = joints();
    bad.reference_space_generation = 0;
    assert!(encode(V23, Message::BodyJoints(bad)).is_err());

    let mut bad = joints();
    bad.pose_time = TimestampNs::new(ClockDomain::Pc, 1);
    assert!(encode(V23, Message::BodyJoints(bad)).is_err());

    let mut bad = joints();
    bad.joints[2].position[1] = f32::NAN;
    assert!(encode(V23, Message::BodyJoints(bad)).is_err());

    let mut bad = joints();
    bad.joints[2].flags = 0x10;
    assert!(encode(V23, Message::BodyJoints(bad)).is_err());

    let mut bad = skeleton();
    bad.sequence = Sequence::new(0);
    assert!(encode(V23, Message::BodySkeleton(bad)).is_err());

    // Wire-level corruption: unknown fidelity, unknown flag, bad quaternion.
    let good = encode(V23, Message::BodyJoints(joints())).unwrap();
    for (offset, value) in [
        (HEADER_LEN + 23, 9_u8),
        (HEADER_LEN + 17, 0x03),
        (HEADER_LEN + 17, 0x04),
        (HEADER_LEN + BODY_JOINTS_HEADER_LEN + 12, 0xff),
    ] {
        let mut bytes = good.clone();
        bytes[offset] = value;
        if offset == HEADER_LEN + BODY_JOINTS_HEADER_LEN + 12 {
            bytes[offset + 1] = 0x03; // lowest code 1023
        }
        assert!(
            matches!(decode_message(&bytes), Err(DecodeError::InvalidField(_))),
            "offset {offset}"
        );
    }
}

#[test]
fn new_messages_need_v023_and_the_capability() {
    for message in [
        Message::BodyJoints(joints()),
        Message::BodySkeleton(skeleton()),
    ] {
        assert!(message_permitted(
            V23,
            CapabilityFlags::META_BODY_V1,
            &message
        ));
        assert!(!message_permitted(
            V22,
            CapabilityFlags::META_BODY_V1,
            &message
        ));
        assert!(!message_permitted(V23, CapabilityFlags::NONE, &message));
        assert!(encode(V22, message).is_err());
    }
}

#[test]
fn reset_calibration_is_a_meta_only_body_request() {
    let reset = Message::BodyCommand(BodyCommand {
        sequence: Sequence::new(1),
        request: BodyRequest::ResetCalibration,
    });
    let old = Message::BodyCommand(BodyCommand {
        sequence: Sequence::new(1),
        request: BodyRequest::Calibrate,
    });
    let body_only = CapabilityFlags::BODY_V1;
    let both = CapabilityFlags::from_bits(body_only.bits() | CapabilityFlags::META_BODY_V1.bits());
    assert!(message_permitted(V23, both, &reset));
    assert!(!message_permitted(V23, body_only, &reset));
    assert!(message_permitted(V23, body_only, &old));

    let bytes = encode(V23, reset).unwrap();
    assert_eq!(decode_message(&bytes).unwrap(), envelope(V23, reset));
    assert!(matches!(
        encode(V22, reset),
        Err(EncodeError::InvalidField("body_command.request"))
    ));
    // A v0.22 envelope carrying the new value is refused on decode too.
    let mut forged = bytes;
    forged[6..8].copy_from_slice(&22_u16.to_le_bytes());
    assert!(decode_message(&forged).is_err());
}

#[test]
fn meta_source_and_held_health_need_v023() {
    let meta = Message::TrackingStatus(meta_status(4, TrackerHealth::Ok));
    let held = Message::TrackingStatus(meta_status(1, TrackerHealth::Held));
    for message in [meta, held] {
        let bytes = encode(V23, message).unwrap();
        assert_eq!(decode_message(&bytes).unwrap(), envelope(V23, message));
        assert!(encode(V22, message).is_err());
    }
    assert!(encode(
        V23,
        Message::TrackingStatus(meta_status(5, TrackerHealth::Ok))
    )
    .is_err());
    // Old values still travel in old sessions.
    assert!(encode(
        V22,
        Message::TrackingStatus(meta_status(3, TrackerHealth::Ok))
    )
    .is_ok());
}
