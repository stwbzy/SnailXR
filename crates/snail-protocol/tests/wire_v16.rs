//! v0.16 wire contract: fixed byte vectors, version and capability gating of
//! `BodyCommand`/`BodyStatus` (`BODY_V1`) and the body settings 24–28.

use snail_core::SessionId;
use snail_protocol::{
    decode_message, encode_message, message_permitted, BodyCommand, BodyPosture, BodyRequest,
    BodyResult, BodyStatus, CapabilityFlags, DecodeError, EncodeError, Envelope, Message,
    MessageType, ProtocolVersion, Sequence, SettingId, SettingRange, BODY_COMMAND_LEN,
    BODY_HEIGHT_MIN_CM, BODY_HEIGHT_RANGE, BODY_MINOR, BODY_SIT_MODE_RANGE, BODY_SMOOTHING_RANGE,
    BODY_STATUS_LEN, BODY_STEP_LENGTH_RANGE, BODY_TRACKER_SETS, BODY_TRACKING_RANGE, HEADER_LEN,
    PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

const SESSION: SessionId = SessionId::new(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff);
const SESSION_BYTES: [u8; 16] = [
    0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
];

const fn v(minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(PROTOCOL_MAJOR, minor)
}

const V16: ProtocolVersion = v(16);

fn encode(version: ProtocolVersion, message: Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let mut bytes = vec![0_u8; 256];
    let len = encode_message(
        &Envelope {
            version,
            session_id: SESSION,
            message,
        },
        &mut bytes,
    )?;
    bytes.truncate(len);
    Ok(bytes)
}

fn header(tag: u8, len: usize) -> Vec<u8> {
    let mut bytes = b"SNXR".to_vec();
    bytes.extend_from_slice(&PROTOCOL_MAJOR.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.push(tag);
    bytes.push(0);
    bytes.extend_from_slice(&[0, 0]);
    bytes.extend_from_slice(&u32::try_from(len).unwrap().to_le_bytes());
    bytes.extend_from_slice(&SESSION_BYTES);
    assert_eq!(bytes.len(), HEADER_LEN);
    bytes
}

fn calibrate() -> BodyCommand {
    BodyCommand {
        sequence: Sequence::new(0x0102_0304),
        request: BodyRequest::Calibrate,
    }
}

fn status() -> BodyStatus {
    BodyStatus {
        sequence: Sequence::new(0x0102_0304),
        result: BodyResult::Report,
        calibrated: true,
        calibrating_percent: Some(40),
        posture: BodyPosture::Sitting,
        trackers: 6,
        publishing: 6,
        height_mm: 1_745,
    }
}

#[rustfmt::skip]
const COMMAND_PAYLOAD: [u8; BODY_COMMAND_LEN] = [
    0x04, 0x03, 0x02, 0x01, // sequence
    0x01,                   // request Calibrate
    0x00, 0x00, 0x00,       // reserved
];

#[rustfmt::skip]
const STATUS_PAYLOAD: [u8; BODY_STATUS_LEN] = [
    0x04, 0x03, 0x02, 0x01, // sequence
    0x00,                   // result Report
    0x03,                   // flags calibrated | calibrating
    0x03,                   // posture Sitting
    0x06,                   // trackers
    0x06,                   // publishing
    0x28,                   // calibrating 40 %
    0xd1, 0x06,             // height 1745 mm
];

#[test]
fn v016_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= BODY_MINOR) };
    assert_eq!(BODY_MINOR, 16);
    assert_eq!(MessageType::BodyCommand as u8, 35);
    assert_eq!(MessageType::BodyStatus as u8, 36);
    assert_eq!(CapabilityFlags::BODY_V1.bits(), 1 << 15);
    assert_eq!(BODY_COMMAND_LEN, 8);
    assert_eq!(BODY_STATUS_LEN, 12);
    assert_eq!(BODY_TRACKER_SETS, [0, 3, 6, 8]);
    let ids = [
        SettingId::BODY_TRACKING,
        SettingId::BODY_HEIGHT_CM,
        SettingId::BODY_SMOOTHING_PERCENT,
        SettingId::BODY_STEP_LENGTH_PERCENT,
        SettingId::BODY_SIT_MODE,
    ];
    assert_eq!(ids.map(SettingId::get), [24, 25, 26, 27, 28]);
}

#[test]
fn body_settings_ranges_are_stable() {
    assert_eq!(BODY_TRACKING_RANGE, SettingRange::Enum { options: 4 });
    assert_eq!(
        BODY_HEIGHT_RANGE,
        SettingRange::U32 {
            minimum: 0,
            maximum: 220,
            step: 1
        }
    );
    assert_eq!(BODY_HEIGHT_MIN_CM, 120);
    assert_eq!(
        BODY_SMOOTHING_RANGE,
        SettingRange::U32 {
            minimum: 0,
            maximum: 100,
            step: 5
        }
    );
    assert_eq!(
        BODY_STEP_LENGTH_RANGE,
        SettingRange::U32 {
            minimum: 50,
            maximum: 150,
            step: 5
        }
    );
    assert_eq!(BODY_SIT_MODE_RANGE, SettingRange::Enum { options: 3 });
}

#[test]
fn command_has_fixed_bytes_and_round_trips() {
    let message = Message::BodyCommand(calibrate());
    let bytes = encode(V16, message).unwrap();
    let mut expected = header(35, BODY_COMMAND_LEN);
    expected.extend_from_slice(&COMMAND_PAYLOAD);
    assert_eq!(bytes, expected);
    let decoded = decode_message(&bytes).unwrap();
    assert_eq!(decoded.version, V16);
    assert_eq!(decoded.message, message);
    for request in [
        BodyRequest::RecenterFloor,
        BodyRequest::ResetFeet,
        BodyRequest::Status,
    ] {
        let message = Message::BodyCommand(BodyCommand {
            request,
            ..calibrate()
        });
        let bytes = encode(V16, message).unwrap();
        assert_eq!(bytes[HEADER_LEN + 4], request as u8);
        assert_eq!(decode_message(&bytes).unwrap().message, message);
    }
}

#[test]
fn status_has_fixed_bytes_and_round_trips() {
    let message = Message::BodyStatus(status());
    let bytes = encode(V16, message).unwrap();
    let mut expected = header(36, BODY_STATUS_LEN);
    expected.extend_from_slice(&STATUS_PAYLOAD);
    assert_eq!(bytes, expected);
    assert_eq!(decode_message(&bytes).unwrap().message, message);

    // Off, unsolicited, not calibrating: every optional byte is zero.
    let off = BodyStatus {
        sequence: Sequence::new(0),
        result: BodyResult::Off,
        calibrated: false,
        calibrating_percent: None,
        posture: BodyPosture::Unknown,
        trackers: 0,
        publishing: 0,
        height_mm: 0,
    };
    let bytes = encode(V16, Message::BodyStatus(off)).unwrap();
    assert_eq!(&bytes[HEADER_LEN..], &[0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(
        decode_message(&bytes).unwrap().message,
        Message::BodyStatus(off)
    );
}

#[test]
fn body_messages_need_v016() {
    for message in [
        Message::BodyCommand(calibrate()),
        Message::BodyStatus(status()),
    ] {
        assert!(encode(v(15), message).is_err());
        let mut bytes = encode(V16, message).unwrap();
        bytes[6..8].copy_from_slice(&15_u16.to_le_bytes());
        assert!(decode_message(&bytes).is_err());
    }
}

#[test]
fn invalid_body_messages_are_rejected_both_ways() {
    let zero_seq = Message::BodyCommand(BodyCommand {
        sequence: Sequence::new(0),
        ..calibrate()
    });
    assert_eq!(
        encode(V16, zero_seq),
        Err(EncodeError::InvalidField("body_command.sequence"))
    );
    for (bad, field) in [
        (
            BodyStatus {
                trackers: 5,
                ..status()
            },
            "body_status.trackers",
        ),
        (
            BodyStatus {
                publishing: 9,
                ..status()
            },
            "body_status.publishing",
        ),
        (
            BodyStatus {
                calibrating_percent: Some(101),
                ..status()
            },
            "body_status.calibrating",
        ),
    ] {
        assert_eq!(
            encode(V16, Message::BodyStatus(bad)),
            Err(EncodeError::InvalidField(field))
        );
    }

    let p = HEADER_LEN;
    let command = encode(V16, Message::BodyCommand(calibrate())).unwrap();
    for (at, value, field) in [
        (4, 0, "body_command.request"),
        (4, 5, "body_command.request"),
        (5, 1, "body_command.reserved"),
        (7, 1, "body_command.reserved"),
    ] {
        let mut bytes = command.clone();
        bytes[p + at] = value;
        assert_eq!(
            decode_message(&bytes),
            Err(DecodeError::InvalidField(field))
        );
    }

    let good = encode(V16, Message::BodyStatus(status())).unwrap();
    for (at, value, field) in [
        (4, 5, "body_status.result"),
        (5, 4, "body_status.flags"),
        (6, 5, "body_status.posture"),
        (7, 7, "body_status.trackers"),
        (8, 9, "body_status.publishing"),
        (9, 101, "body_status.calibrating"),
    ] {
        let mut bytes = good.clone();
        bytes[p + at] = value;
        assert_eq!(
            decode_message(&bytes),
            Err(DecodeError::InvalidField(field))
        );
    }
    // A progress byte without the calibrating flag.
    let mut bytes = good;
    bytes[p + 5] = 1;
    assert_eq!(
        decode_message(&bytes),
        Err(DecodeError::InvalidField("body_status.calibrating"))
    );
}

#[test]
fn body_messages_require_the_capability() {
    let body = CapabilityFlags::BODY_V1;
    for message in [
        Message::BodyCommand(calibrate()),
        Message::BodyStatus(status()),
    ] {
        assert!(message_permitted(V16, body, &message));
        assert!(!message_permitted(
            V16,
            CapabilityFlags::OVERLAY_EX_V1,
            &message
        ));
        assert!(!message_permitted(v(15), body, &message));
    }
}
