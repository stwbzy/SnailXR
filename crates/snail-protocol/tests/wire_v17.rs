//! v0.17 wire contract: fixed byte vectors, version and capability gating of
//! `TrackingCommand`/`TrackingStatus`/`BodyProportions` (`TRACKING_V1`) and
//! settings 38–39.

use snail_core::SessionId;
use snail_protocol::{
    decode_message, encode_message, message_permitted, BodyPart, BodyProportions, CapabilityFlags,
    DecodeError, EncodeError, Envelope, Message, MessageType, ProportionEntry, ProportionSource,
    ProtocolVersion, Sequence, SettingId, SettingRange, SlimeLink, SlimeReset, TrackerEntry,
    TrackerHealth, TrackingCommand, TrackingRequest, TrackingResult, TrackingStatus,
    BODY_PROPORTIONS_HEADER_LEN, BODY_SOURCE_RANGE, HEADER_LEN, MAX_PROPORTION_PARTS,
    MAX_TRACKING_ENTRIES, PROPORTION_ENTRY_LEN, PROTOCOL_MAJOR, PROTOCOL_MINOR, TRACKER_ENTRY_LEN,
    TRACKING_COMMAND_LEN, TRACKING_MINOR, TRACKING_STATUS_HEADER_LEN,
};

const SESSION: SessionId = SessionId::new(0x0011_2233_4455_6677_8899_aabb_ccdd_eeff);
const SESSION_BYTES: [u8; 16] = [
    0xff, 0xee, 0xdd, 0xcc, 0xbb, 0xaa, 0x99, 0x88, 0x77, 0x66, 0x55, 0x44, 0x33, 0x22, 0x11, 0x00,
];

const fn v(minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(PROTOCOL_MAJOR, minor)
}

const V17: ProtocolVersion = v(17);

fn encode(version: ProtocolVersion, message: Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let mut bytes = vec![0_u8; 512];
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
    bytes.extend_from_slice(&17_u16.to_le_bytes());
    bytes.push(tag);
    bytes.push(0);
    bytes.extend_from_slice(&[0, 0]);
    bytes.extend_from_slice(&u32::try_from(len).unwrap().to_le_bytes());
    bytes.extend_from_slice(&SESSION_BYTES);
    assert_eq!(bytes.len(), HEADER_LEN);
    bytes
}

fn command(request: TrackingRequest) -> TrackingCommand {
    TrackingCommand {
        sequence: Sequence::new(0x0102_0304),
        request,
    }
}

fn status() -> TrackingStatus {
    let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
    trackers[0] = TrackerEntry {
        role: 1,
        health: TrackerHealth::Ok,
        battery_percent: Some(87),
        tps: 100,
    };
    trackers[1] = TrackerEntry {
        role: 2,
        health: TrackerHealth::Occluded,
        battery_percent: None,
        tps: 0,
    };
    TrackingStatus {
        sequence: Sequence::new(0x0102_0304),
        result: TrackingResult::Report,
        source: 2,
        link: SlimeLink::Connected,
        paused: true,
        resetting: Some((SlimeReset::Mounting, 40)),
        count: 2,
        trackers,
    }
}

fn proportions() -> BodyProportions {
    let mut value = BodyProportions::empty(
        Sequence::new(0x0102_0304),
        TrackingResult::Done,
        ProportionSource::SlimeVr,
    );
    value.height_mm = 1_745;
    value.push(ProportionEntry {
        part: BodyPart::UpperLeg,
        mm: 480,
        derived: false,
    });
    value.push(ProportionEntry {
        part: BodyPart::FootShift,
        mm: -50,
        derived: true,
    });
    value
}

#[rustfmt::skip]
const SET_PAYLOAD: [u8; TRACKING_COMMAND_LEN] = [
    0x04, 0x03, 0x02, 0x01, // sequence
    0x04,                   // kind ProportionSet
    0x02,                   // source SlimeVR
    0x08,                   // part UpperLeg
    0x00,                   // reserved
    0xe0, 0x01,             // 480 mm
    0x00, 0x00,             // reserved
];

#[rustfmt::skip]
const STATUS_PAYLOAD: [u8; TRACKING_STATUS_HEADER_LEN + 2 * TRACKER_ENTRY_LEN] = [
    0x04, 0x03, 0x02, 0x01, // sequence
    0x00,                   // result Report
    0x02,                   // source SlimeVR
    0x03,                   // link Connected
    0x03,                   // flags paused | resetting
    0x02,                   // reset Mounting
    0x28,                   // 40 %
    0x02,                   // count
    0x00,                   // reserved
    0x01, 0x01, 0x57, 0x00, 0x64, 0x00, // waist, ok, 87 %, 100 tps
    0x02, 0x04, 0xff, 0x00, 0x00, 0x00, // left foot, occluded, battery unknown
];

#[rustfmt::skip]
const PROPORTIONS_PAYLOAD: [u8; BODY_PROPORTIONS_HEADER_LEN + 2 * PROPORTION_ENTRY_LEN] = [
    0x04, 0x03, 0x02, 0x01, // sequence
    0x01,                   // result Done
    0x02,                   // source SlimeVR
    0xd1, 0x06,             // height 1745 mm
    0x02,                   // count
    0x00, 0x00, 0x00,       // reserved
    0x08, 0x00, 0xe0, 0x01, // UpperLeg 480 mm
    0x0b, 0x01, 0xce, 0xff, // FootShift -50 mm, derived
];

#[test]
fn v017_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= TRACKING_MINOR) };
    assert_eq!(TRACKING_MINOR, 17);
    assert_eq!(MessageType::TrackingCommand as u8, 46);
    assert_eq!(MessageType::TrackingStatus as u8, 47);
    assert_eq!(MessageType::BodyProportions as u8, 48);
    assert_eq!(CapabilityFlags::TRACKING_V1.bits(), 1 << 20);
    assert_eq!(TRACKING_COMMAND_LEN, 12);
    assert_eq!(TRACKING_STATUS_HEADER_LEN, 12);
    assert_eq!(TRACKER_ENTRY_LEN, 6);
    assert_eq!(BODY_PROPORTIONS_HEADER_LEN, 12);
    assert_eq!(PROPORTION_ENTRY_LEN, 4);
    assert_eq!(SettingId::BODY_SOURCE.get(), 38);
    assert_eq!(SettingId::BODY_AUTO_REAL.get(), 39);
    assert_eq!(BODY_SOURCE_RANGE, SettingRange::Enum { options: 4 });
    assert_eq!(BodyPart::ALL.len(), 25);
    for (index, part) in BodyPart::ALL.iter().enumerate() {
        assert_eq!(*part as usize, index + 1);
        assert_eq!(BodyPart::from_wire(*part as u8), Some(*part));
    }
    assert_eq!(BodyPart::from_wire(0), None);
    assert_eq!(BodyPart::from_wire(26), None);
}

#[test]
fn fixed_vectors_round_trip() {
    let set = Message::TrackingCommand(command(TrackingRequest::ProportionSet {
        source: ProportionSource::SlimeVr,
        part: BodyPart::UpperLeg,
        mm: 480,
    }));
    for (message, tag, payload) in [
        (set, 46, &SET_PAYLOAD[..]),
        (Message::TrackingStatus(status()), 47, &STATUS_PAYLOAD[..]),
        (
            Message::TrackingStatus(TrackingStatus {
                source: 3,
                ..status()
            }),
            47,
            &{
                let mut p = STATUS_PAYLOAD;
                p[5] = 0x03;
                p
            }[..],
        ),
        (
            Message::BodyProportions(proportions()),
            48,
            &PROPORTIONS_PAYLOAD[..],
        ),
    ] {
        let bytes = encode(V17, message).unwrap();
        let mut expected = header(tag, payload.len());
        expected.extend_from_slice(payload);
        assert_eq!(bytes, expected, "tag {tag}");
        let decoded = decode_message(&bytes).unwrap();
        assert_eq!(decoded.version, V17);
        assert_eq!(decoded.message, message);
    }
}

#[test]
fn every_command_kind_round_trips() {
    for request in [
        TrackingRequest::SlimeReset {
            kind: SlimeReset::Yaw,
            delay_s: 0,
        },
        TrackingRequest::SlimeReset {
            kind: SlimeReset::Full,
            delay_s: 3,
        },
        TrackingRequest::SlimeReset {
            kind: SlimeReset::Mounting,
            delay_s: 10,
        },
        TrackingRequest::SlimePause(true),
        TrackingRequest::SlimePause(false),
        TrackingRequest::ProportionsGet(ProportionSource::Estimated),
        TrackingRequest::ProportionSet {
            source: ProportionSource::Estimated,
            part: BodyPart::ShoulderDrop,
            mm: 40,
        },
        TrackingRequest::ProportionSet {
            source: ProportionSource::SlimeVr,
            part: BodyPart::HipOffset,
            mm: -120,
        },
        TrackingRequest::ProportionsReset(ProportionSource::SlimeVr),
        TrackingRequest::Status,
    ] {
        let message = Message::TrackingCommand(command(request));
        let bytes = encode(V17, message).unwrap();
        assert_eq!(bytes.len(), HEADER_LEN + TRACKING_COMMAND_LEN);
        assert_eq!(decode_message(&bytes).unwrap().message, message);
    }
}

#[test]
fn full_lists_fit_and_empty_lists_are_headers_only() {
    let mut full = status();
    full.count = MAX_TRACKING_ENTRIES as u8;
    full.trackers.fill(TrackerEntry {
        role: 3,
        health: TrackerHealth::Ok,
        battery_percent: Some(100),
        tps: 1_000,
    });
    let bytes = encode(V17, Message::TrackingStatus(full)).unwrap();
    assert_eq!(
        bytes.len(),
        HEADER_LEN + TRACKING_STATUS_HEADER_LEN + MAX_TRACKING_ENTRIES * TRACKER_ENTRY_LEN
    );
    assert_eq!(
        decode_message(&bytes).unwrap().message,
        Message::TrackingStatus(full)
    );

    let mut all = BodyProportions::empty(
        Sequence::new(0),
        TrackingResult::Report,
        ProportionSource::Estimated,
    );
    for part in BodyPart::ALL.iter().take(MAX_PROPORTION_PARTS) {
        assert!(all.push(ProportionEntry {
            part: *part,
            mm: 100,
            derived: true,
        }));
    }
    assert!(!all.push(ProportionEntry {
        part: BodyPart::ShoulderDrop,
        mm: 1,
        derived: false,
    }));
    let bytes = encode(V17, Message::BodyProportions(all)).unwrap();
    assert_eq!(
        decode_message(&bytes).unwrap().message,
        Message::BodyProportions(all)
    );
    assert_eq!(all.get(BodyPart::Head).map(|e| e.mm), Some(100));
    assert_eq!(all.get(BodyPart::ShoulderDrop), None);

    let empty = BodyProportions::empty(
        Sequence::new(9),
        TrackingResult::Unavailable,
        ProportionSource::SlimeVr,
    );
    let bytes = encode(V17, Message::BodyProportions(empty)).unwrap();
    assert_eq!(bytes.len(), HEADER_LEN + BODY_PROPORTIONS_HEADER_LEN);
}

#[test]
fn tracking_messages_need_v017() {
    for message in [
        Message::TrackingCommand(command(TrackingRequest::Status)),
        Message::TrackingStatus(status()),
        Message::BodyProportions(proportions()),
    ] {
        assert!(encode(v(16), message).is_err());
        let mut bytes = encode(V17, message).unwrap();
        bytes[6..8].copy_from_slice(&16_u16.to_le_bytes());
        assert!(decode_message(&bytes).is_err());
    }
}

#[test]
fn invalid_tracking_messages_are_rejected_both_ways() {
    let invalid = |message: Message<'_>, field: &'static str| {
        assert_eq!(
            encode(V17, message),
            Err(EncodeError::InvalidField(field)),
            "{field}"
        );
    };
    invalid(
        Message::TrackingCommand(TrackingCommand {
            sequence: Sequence::new(0),
            request: TrackingRequest::Status,
        }),
        "tracking_command.sequence",
    );
    invalid(
        Message::TrackingCommand(command(TrackingRequest::SlimeReset {
            kind: SlimeReset::Full,
            delay_s: 11,
        })),
        "tracking_command.delay",
    );
    // Lengths are never negative; offsets may be.
    invalid(
        Message::TrackingCommand(command(TrackingRequest::ProportionSet {
            source: ProportionSource::SlimeVr,
            part: BodyPart::UpperArm,
            mm: -1,
        })),
        "tracking_command.mm",
    );
    invalid(
        Message::TrackingCommand(command(TrackingRequest::ProportionSet {
            source: ProportionSource::SlimeVr,
            part: BodyPart::HandZ,
            mm: 3_001,
        })),
        "tracking_command.mm",
    );
    let mut bad = status();
    bad.trackers[0].battery_percent = Some(101);
    invalid(Message::TrackingStatus(bad), "tracking_status.battery");
    let mut bad = status();
    bad.trackers[1].role = 21;
    invalid(Message::TrackingStatus(bad), "tracking_status.role");
    let mut bad = status();
    bad.source = 4;
    invalid(Message::TrackingStatus(bad), "tracking_status.source");
    let mut bad = proportions();
    bad.push(ProportionEntry {
        part: BodyPart::UpperLeg,
        mm: 1,
        derived: false,
    });
    invalid(Message::BodyProportions(bad), "body_proportions.duplicate");

    // Decoding: unknown kind, nonzero reserved bytes, unused fields.
    let set = encode(
        V17,
        Message::TrackingCommand(command(TrackingRequest::Status)),
    )
    .unwrap();
    let corrupt = |offset: usize, byte: u8| {
        let mut bytes = set.clone();
        bytes[HEADER_LEN + offset] = byte;
        decode_message(&bytes).map(|_| ())
    };
    assert_eq!(
        corrupt(4, 9).unwrap_err(),
        DecodeError::InvalidField("tracking_command.kind")
    );
    assert_eq!(
        corrupt(7, 1).unwrap_err(),
        DecodeError::InvalidField("tracking_command.reserved")
    );
    assert_eq!(
        corrupt(8, 5).unwrap_err(),
        DecodeError::InvalidField("tracking_command.kind"),
        "a status carries no value"
    );
    let status_bytes = encode(V17, Message::TrackingStatus(status())).unwrap();
    let mut bytes = status_bytes.clone();
    bytes[HEADER_LEN + 7] = 0x07;
    assert_eq!(
        decode_message(&bytes).unwrap_err(),
        DecodeError::InvalidField("tracking_status.flags")
    );
    // Not resetting, yet a reset kind: rejected.
    let mut bytes = encode(V17, Message::TrackingStatus(status())).unwrap();
    bytes[HEADER_LEN + 7] = 0x01;
    assert_eq!(
        decode_message(&bytes).unwrap_err(),
        DecodeError::InvalidField("tracking_status.reset_kind")
    );
    let mut bytes = status_bytes;
    bytes[HEADER_LEN + 11] = 1;
    assert_eq!(
        decode_message(&bytes).unwrap_err(),
        DecodeError::InvalidField("tracking_status.reserved")
    );
}

#[test]
fn tracking_messages_require_the_capability() {
    let tracking = CapabilityFlags::TRACKING_V1;
    for message in [
        Message::TrackingCommand(command(TrackingRequest::Status)),
        Message::TrackingStatus(status()),
        Message::BodyProportions(proportions()),
    ] {
        assert!(message_permitted(V17, tracking, &message));
        assert!(!message_permitted(V17, CapabilityFlags::BODY_V1, &message));
        assert!(!message_permitted(v(16), tracking, &message));
    }
}
