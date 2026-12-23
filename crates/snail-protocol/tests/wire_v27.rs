//! Fixed byte vector and version gating of v0.27 `SSW_DEPTH_V1`: the depth
//! section of `MotionFieldChunk` (RFC-0007 §2.3).

use snail_core::{FrameId, SessionId};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, CapabilityFlags, DecodeError,
    EncodeError, Envelope, Message, MotionFieldChunk, MotionFieldEncoding, MotionFieldFlags,
    ProtocolVersion, HEADER_LEN, MOTION_FIELD_CHUNK_HEADER_LEN, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    SSW_DEPTH_MINOR,
};

/// One block per eye: two vectors, a confidence byte, two depths and a byte
/// of head bits.
const RAW_FIELD: [u8; 8] = [0x02, 0xfe, 0, 0, 0b0011, 48, 16, 0b10];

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
            flags: MotionFieldFlags::HEAD_COMPENSATED.union(MotionFieldFlags::HAS_DEPTH),
            encoding: MotionFieldEncoding::Raw,
            chunk_index: 0,
            chunk_count: 1,
            payload_total: payload.len() as u16,
            payload,
        }),
    }
}

#[test]
fn v027_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= SSW_DEPTH_MINOR) };
    assert_eq!(SSW_DEPTH_MINOR, 27);
    assert_eq!(CapabilityFlags::SSW_DEPTH_V1.bits(), 1 << 30);
    assert_eq!(MotionFieldFlags::HAS_DEPTH.bits(), 1 << 2);
}

#[test]
fn a_field_with_depth_has_fixed_bytes_and_round_trips() {
    let original = envelope(27, &RAW_FIELD);
    let mut buf = [0_u8; 256];
    let n = encode_message(&original, &mut buf).unwrap();
    let payload = &buf[HEADER_LEN..n];
    assert_eq!(payload.len(), MOTION_FIELD_CHUNK_HEADER_LEN + 8);
    assert_eq!(payload[29], 0b101, "flags");
    assert_eq!(&payload[MOTION_FIELD_CHUNK_HEADER_LEN..], RAW_FIELD);
    assert_eq!(decode_message(&buf[..n]).unwrap(), original);
}

#[test]
fn a_raw_field_must_have_room_for_its_depth() {
    let mut buf = [0_u8; 256];
    assert_eq!(
        encode_message(&envelope(27, &RAW_FIELD[..5]), &mut buf),
        Err(EncodeError::InvalidField("motion_field.payload_total"))
    );
}

#[test]
fn older_sessions_refuse_depth() {
    let mut buf = [0_u8; 256];
    assert_eq!(
        encode_message(&envelope(26, &RAW_FIELD), &mut buf),
        Err(EncodeError::InvalidField("motion_field.flags"))
    );
    let n = encode_message(&envelope(27, &RAW_FIELD), &mut buf).unwrap();
    buf[6..8].copy_from_slice(&26_u16.to_le_bytes());
    assert_eq!(
        decode_message(&buf[..n]),
        Err(DecodeError::InvalidField("motion_field.flags"))
    );
    let negotiated = |minor| {
        let version = ProtocolVersion::new(PROTOCOL_MAJOR, minor);
        let depth = CapabilityFlags::SSW_DEPTH_V1;
        capability_negotiated(version, depth, depth)
    };
    assert!(negotiated(27) && !negotiated(26));
}
