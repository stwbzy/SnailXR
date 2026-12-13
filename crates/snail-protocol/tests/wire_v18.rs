//! Fixed byte vectors and validation tests for v0.18 `HAND_TRACKING_V1`.

use snail_core::{
    ClockDomain, CompactHandJoint, HandTrackingHand, SessionId, TimestampNs, HAND_ALL_JOINTS_MASK,
    HAND_FLAG_PINCH_VALID, HAND_FLAG_TRACKED,
};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, message_permitted, CapabilityFlags,
    DecodeError, EncodeError, Envelope, HandTrackingPacket, Message, MessageType, ProtocolVersion,
    Sequence, SettingId, HAND_JOINT_COUNT, HAND_STATE_WIRE_LEN, HAND_TRACKING_HEADER_LEN,
    HAND_TRACKING_MINOR, HEADER_LEN, MAX_HAND_TRACKING_PAYLOAD_BYTES, PROTOCOL_MAJOR,
    PROTOCOL_MINOR,
};

fn sample_hand(seed: f32) -> HandTrackingHand {
    let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
    joints[5] = CompactHandJoint::encode([0.04, 0.01, -0.09], [0.0, 0.0, 0.0, 1.0]).unwrap();
    HandTrackingHand {
        flags: HAND_FLAG_TRACKED | HAND_FLAG_PINCH_VALID,
        pinch_strength: [220, 10, 0, 0],
        wrist_position: [0.15 * seed, 1.15, -0.35],
        wrist_orientation: [0.0, 0.0, 0.0, 1.0],
        valid_joint_mask: HAND_ALL_JOINTS_MASK,
        joints,
    }
}

#[test]
fn v018_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= HAND_TRACKING_MINOR) };
    assert_eq!(HAND_TRACKING_MINOR, 18);
    assert_eq!(MessageType::HandTracking as u8, 49);
    assert_eq!(CapabilityFlags::HAND_TRACKING_V1.bits(), 1 << 21);
    assert_eq!(SettingId::HAND_TRACKING.get(), 43);
    assert_eq!(HAND_TRACKING_HEADER_LEN, 18);
    assert_eq!(HAND_STATE_WIRE_LEN, 401);
    assert_eq!(MAX_HAND_TRACKING_PAYLOAD_BYTES, 820);
}

#[test]
fn hand_tracking_round_trips_for_zero_one_and_two_hands() {
    let version = ProtocolVersion::new(PROTOCOL_MAJOR, HAND_TRACKING_MINOR);
    let session = SessionId::new(9);
    for hands in [
        [None, None],
        [Some(sample_hand(-1.0)), None],
        [None, Some(sample_hand(1.0))],
        [Some(sample_hand(-1.0)), Some(sample_hand(1.0))],
    ] {
        let packet = HandTrackingPacket {
            sequence: Sequence::new(42),
            pose_time: TimestampNs::new(ClockDomain::Headset, 123_456_789),
            reference_space_generation: 3,
            hands,
        };
        let env = Envelope {
            version,
            session_id: session,
            message: Message::HandTracking(packet),
        };
        let mut buf = [0_u8; HEADER_LEN + MAX_HAND_TRACKING_PAYLOAD_BYTES];
        let n = encode_message(&env, &mut buf).unwrap();
        let expected_hands = hands.iter().filter(|h| h.is_some()).count();
        assert_eq!(
            n,
            HEADER_LEN + HAND_TRACKING_HEADER_LEN + expected_hands * HAND_STATE_WIRE_LEN
        );
        let decoded = decode_message(&buf[..n]).unwrap();
        assert_eq!(decoded, env);
    }
}

#[test]
fn hand_tracking_rejects_bad_fields_and_requires_capability() {
    let v18 = ProtocolVersion::new(PROTOCOL_MAJOR, HAND_TRACKING_MINOR);
    let v17 = ProtocolVersion::new(PROTOCOL_MAJOR, 17);
    let session = SessionId::new(1);

    let bad_domain = Envelope {
        version: v18,
        session_id: session,
        message: Message::HandTracking(HandTrackingPacket {
            sequence: Sequence::new(1),
            pose_time: TimestampNs::new(ClockDomain::Pc, 100),
            reference_space_generation: 1,
            hands: [None, None],
        }),
    };
    let mut buf = [0_u8; HEADER_LEN + MAX_HAND_TRACKING_PAYLOAD_BYTES];
    assert!(matches!(
        encode_message(&bad_domain, &mut buf),
        Err(EncodeError::InvalidField("hand_tracking.pose_time"))
    ));

    let mut bad_hand = sample_hand(1.0);
    bad_hand.wrist_orientation = [0.0; 4];
    let bad_quat = Envelope {
        version: v18,
        session_id: session,
        message: Message::HandTracking(HandTrackingPacket {
            sequence: Sequence::new(1),
            pose_time: TimestampNs::new(ClockDomain::Headset, 100),
            reference_space_generation: 1,
            hands: [Some(bad_hand), None],
        }),
    };
    assert!(matches!(
        encode_message(&bad_quat, &mut buf),
        Err(EncodeError::InvalidField("hand_tracking.hand"))
    ));

    let valid = Envelope {
        version: v18,
        session_id: session,
        message: Message::HandTracking(HandTrackingPacket {
            sequence: Sequence::new(1),
            pose_time: TimestampNs::new(ClockDomain::Headset, 100),
            reference_space_generation: 1,
            hands: [Some(sample_hand(1.0)), None],
        }),
    };
    let n = encode_message(&valid, &mut buf).unwrap();
    // Corrupt hand_mask byte at payload offset 17.
    buf[HEADER_LEN + 17] = 0x07;
    assert!(matches!(
        decode_message(&buf[..n]),
        Err(DecodeError::InvalidField("hand_tracking.hand_mask"))
    ));

    assert!(capability_negotiated(
        v18,
        CapabilityFlags::HAND_TRACKING_V1,
        CapabilityFlags::HAND_TRACKING_V1
    ));
    assert!(!capability_negotiated(
        v17,
        CapabilityFlags::HAND_TRACKING_V1,
        CapabilityFlags::HAND_TRACKING_V1
    ));
    assert!(message_permitted(
        v18,
        CapabilityFlags::HAND_TRACKING_V1,
        &valid.message
    ));
    assert!(!message_permitted(
        v18,
        CapabilityFlags::HEAD_POSE,
        &valid.message
    ));
    assert!(!message_permitted(
        v17,
        CapabilityFlags::HAND_TRACKING_V1,
        &valid.message
    ));
}
