//! Fixed byte vector and version gating of v0.28 `SSW_HANDS_V1`: the hands
//! section of `MotionFieldChunk` (RFC-0007 §2.4).

use snail_core::{FrameId, SessionId};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, motion_field_hands_len, CapabilityFlags,
    DecodeError, EncodeError, Envelope, Message, MotionFieldChunk, MotionFieldEncoding,
    MotionFieldFlags, ProtocolVersion, HEADER_LEN, MOTION_FIELD_CHUNK_HEADER_LEN, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, SSW_HANDS_MINOR,
};

/// One block per eye: two vectors, a confidence byte, two depths, a byte of head
/// bits, 14 ms of lag, two hands (only the right one), and the bits of the blocks
/// that are a hand's and the right one's.
fn raw_field() -> Vec<u8> {
    let mut raw = vec![0x02, 0xfe, 0, 0, 0b0011, 48, 16, 0b10, 14];
    raw.extend([0; 60]);
    let right: [f32; 15] = [2.5, 0., 0., 0., 0., 1., -1., 0., 0., 0., 0., 8., 8., 7., 8.];
    raw.extend(right.iter().flat_map(|v| v.to_le_bytes()));
    raw.extend([0b01, 0b01]);
    raw
}

fn envelope(minor: u16, payload: &[u8]) -> Envelope<'_> {
    Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, minor),
        session_id: SessionId::new(7),
        message: Message::MotionFieldChunk(MotionFieldChunk {
            frame_id: FrameId::new(1_000),
            prev_frame_id: FrameId::new(999),
            config_revision: 3,
            source_interval_ns: 13_888_889,
            eyes: 2,
            grid_w: 1,
            grid_h: 1,
            block_px: 16,
            quant: 2,
            flags: MotionFieldFlags::HEAD_COMPENSATED
                .union(MotionFieldFlags::HAS_DEPTH)
                .union(MotionFieldFlags::HAS_HANDS),
            encoding: MotionFieldEncoding::Raw,
            chunk_index: 0,
            chunk_count: 1,
            payload_total: payload.len() as u16,
            payload,
        }),
    }
}

#[test]
fn v028_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= SSW_HANDS_MINOR) };
    assert_eq!(SSW_HANDS_MINOR, 28);
    assert_eq!(CapabilityFlags::SSW_HANDS_V1.bits(), 1 << 31);
    assert_eq!(MotionFieldFlags::HAS_HANDS.bits(), 1 << 3);
}

#[test]
fn a_field_with_hands_has_fixed_bytes_and_round_trips() {
    let raw = raw_field();
    let original = envelope(28, &raw);
    let mut buf = [0_u8; 512];
    let n = encode_message(&original, &mut buf).unwrap();
    let payload = &buf[HEADER_LEN..n];
    assert_eq!(payload.len(), MOTION_FIELD_CHUNK_HEADER_LEN + raw.len());
    assert_eq!(raw.len(), 8 + motion_field_hands_len(2, 1, 1));
    assert_eq!(payload[29], 0b1101, "flags");
    assert_eq!(&payload[MOTION_FIELD_CHUNK_HEADER_LEN..], raw);
    assert_eq!(decode_message(&buf[..n]).unwrap(), original);
}

#[test]
fn a_raw_field_must_have_room_for_its_hands() {
    let mut buf = [0_u8; 512];
    assert_eq!(
        encode_message(&envelope(28, &raw_field()[..8]), &mut buf),
        Err(EncodeError::InvalidField("motion_field.payload_total"))
    );
}

#[test]
fn older_sessions_refuse_hands() {
    let raw = raw_field();
    let mut buf = [0_u8; 512];
    assert_eq!(
        encode_message(&envelope(27, &raw), &mut buf),
        Err(EncodeError::InvalidField("motion_field.flags"))
    );
    let n = encode_message(&envelope(28, &raw), &mut buf).unwrap();
    buf[6..8].copy_from_slice(&27_u16.to_le_bytes());
    assert_eq!(
        decode_message(&buf[..n]),
        Err(DecodeError::InvalidField("motion_field.flags"))
    );
    let negotiated = |minor| {
        let version = ProtocolVersion::new(PROTOCOL_MAJOR, minor);
        let hands = CapabilityFlags::SSW_HANDS_V1;
        capability_negotiated(version, hands, hands)
    };
    assert!(negotiated(28) && !negotiated(27));
}
