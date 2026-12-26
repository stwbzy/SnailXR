//! Fixed byte vectors and version gating of v0.31:
//! - `SSW_PANELS_V1`: the panels section of `MotionFieldChunk` (RFC-0007 §2.5).
//! - `PRESENT_TELEMETRY_MINOR`: the presentation suffix of `ClientTelemetry`.

use snail_core::{ClockDomain, FrameId, SessionId, TimestampNs};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, motion_field_hands_len,
    motion_field_panels_len, CapabilityFlags, ClientTelemetry, DecodeError, EncodeError, Envelope,
    Message, MotionFieldChunk, MotionFieldEncoding, MotionFieldFlags, ProtocolVersion, Sequence,
    StreamId, TelemetryQuantiles, HEADER_LEN, MOTION_FIELD_CHUNK_HEADER_LEN,
    PRESENT_TELEMETRY_MINOR, PROTOCOL_MAJOR, PROTOCOL_MINOR, SSW_PANELS_MINOR,
};

/// One block per eye: two vectors, a confidence byte, two depths, a byte of head
/// bits, 14 ms of lag, two hands (only the right one), and the bits of the blocks
/// that are a hand's and the right one's. Then four panels (only the third), whose
/// block is the right eye's.
fn raw_field() -> Vec<u8> {
    let mut raw = vec![0x02, 0xfe, 0, 0, 0b0011, 48, 16, 0b10, 14];
    raw.extend([0; 60]);
    let right: [f32; 15] = [2.5, 0., 0., 0., 0., 1., -1., 0., 0., 0., 0., 8., 8., 7., 8.];
    raw.extend(right.iter().flat_map(|v| v.to_le_bytes()));
    raw.extend([0b01, 0b01]);
    raw.extend([0; 2 * 72]);
    let mut board = [0f32; 18];
    (board[2], board[12], board[17]) = (4.0, -1.5, 2.0);
    raw.extend(board.iter().flat_map(|v| v.to_le_bytes()));
    raw.extend([0; 72]);
    raw.extend([0b10, 0b10, 0]);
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
                .union(MotionFieldFlags::HAS_HANDS)
                .union(MotionFieldFlags::HAS_PANELS),
            encoding: MotionFieldEncoding::Raw,
            chunk_index: 0,
            chunk_count: 1,
            payload_total: payload.len() as u16,
            payload,
        }),
    }
}

#[test]
fn v031_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= SSW_PANELS_MINOR) };
    assert_eq!(SSW_PANELS_MINOR, 31);
    assert_eq!(CapabilityFlags::SSW_PANELS_V1.bits(), 1 << 35);
    assert_eq!(MotionFieldFlags::HAS_PANELS.bits(), 1 << 4);
}

#[test]
fn a_field_with_panels_has_fixed_bytes_and_round_trips() {
    let raw = raw_field();
    let original = envelope(31, &raw);
    let mut buf = [0_u8; 1_024];
    let n = encode_message(&original, &mut buf).unwrap();
    let payload = &buf[HEADER_LEN..n];
    assert_eq!(payload.len(), MOTION_FIELD_CHUNK_HEADER_LEN + raw.len());
    assert_eq!(
        raw.len(),
        8 + motion_field_hands_len(2, 1, 1) + motion_field_panels_len(2, 1, 1)
    );
    assert_eq!(payload[29], 0b1_1101, "flags");
    assert_eq!(&payload[MOTION_FIELD_CHUNK_HEADER_LEN..], raw);
    assert_eq!(decode_message(&buf[..n]).unwrap(), original);
}

#[test]
fn a_raw_field_must_have_room_for_its_panels() {
    let mut buf = [0_u8; 1_024];
    assert_eq!(
        encode_message(
            &envelope(31, &raw_field()[..8 + motion_field_hands_len(2, 1, 1)]),
            &mut buf
        ),
        Err(EncodeError::InvalidField("motion_field.payload_total"))
    );
}

#[test]
fn older_sessions_refuse_panels() {
    let raw = raw_field();
    let mut buf = [0_u8; 1_024];
    assert_eq!(
        encode_message(&envelope(30, &raw), &mut buf),
        Err(EncodeError::InvalidField("motion_field.flags"))
    );
    let n = encode_message(&envelope(31, &raw), &mut buf).unwrap();
    buf[6..8].copy_from_slice(&30_u16.to_le_bytes());
    assert_eq!(
        decode_message(&buf[..n]),
        Err(DecodeError::InvalidField("motion_field.flags"))
    );
    let negotiated = |minor| {
        let version = ProtocolVersion::new(PROTOCOL_MAJOR, minor);
        let panels = CapabilityFlags::SSW_PANELS_V1;
        capability_negotiated(version, panels, panels)
    };
    assert!(negotiated(31) && !negotiated(30));
}

const WAIT: TelemetryQuantiles = TelemetryQuantiles {
    total_observations: 3,
    retained_observations: 3,
    minimum_ns: 1,
    p50_ns: 2,
    p95_ns: 3,
    maximum_ns: 4,
};

fn telemetry(wait: TelemetryQuantiles) -> Message<'static> {
    let none = TelemetryQuantiles::default();
    Message::ClientTelemetry(ClientTelemetry {
        sequence: Sequence::new(7),
        stream_id: StreamId::new(2).unwrap(),
        observed_time: TimestampNs::new(ClockDomain::Headset, 123_456),
        rtt_ns: 0,
        clock_uncertainty_ns: 0,
        presentation_late_drops: 0,
        reassembly: none,
        decode: none,
        ahb_convert: none,
        pose_age_at_present: none,
        source_mapped_to_present: none,
        lan_source_to_receive: none,
        battery_percent: None,
        battery_charging: false,
        decoded_to_selected: wait,
        selected_to_display: none,
    })
}

fn encode(minor: u16, message: Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let envelope = Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, minor),
        session_id: SessionId::new(42),
        message,
    };
    let mut buffer = [0_u8; 512];
    let length = encode_message(&envelope, &mut buffer)?;
    Ok(buffer[..length].to_vec())
}

#[test]
fn the_suffix_is_appended_and_older_sessions_keep_their_bytes() {
    assert_eq!(PRESENT_TELEMETRY_MINOR, 31);
    let empty = telemetry(TelemetryQuantiles::default());
    let old = encode(30, empty.clone()).unwrap();
    let new = encode(31, telemetry(WAIT)).unwrap();
    assert_eq!(new.len(), old.len() + 2 * 42);
    assert_eq!(new[HEADER_LEN..old.len()], old[HEADER_LEN..]);
    // total u64, retained u16, then minimum, p50, p95 and maximum as i64.
    assert_eq!(new[old.len()], 3);
    assert_eq!(new[old.len() + 8], 3);
    assert_eq!(new[old.len() + 18], 2);
    assert!(new[old.len() + 42..].iter().all(|byte| *byte == 0));
    assert_eq!(decode_message(&new).unwrap().message, telemetry(WAIT));
    assert_eq!(decode_message(&old).unwrap().message, empty);
}

#[test]
fn an_older_session_refuses_to_drop_it_silently_and_a_cut_message_fails() {
    assert_eq!(
        encode(30, telemetry(WAIT)),
        Err(EncodeError::InvalidField("client_telemetry.present"))
    );
    let bytes = encode(31, telemetry(WAIT)).unwrap();
    assert!(decode_message(&bytes[..bytes.len() - 1]).is_err());
}
