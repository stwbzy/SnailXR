//! Fixed byte vector and validation tests for v0.21 `FAST_NACK_V1`.

use snail_core::{FrameId, SessionId};
use snail_protocol::{
    decode_message, encode_message, message_permitted, CapabilityFlags, Envelope, Message,
    MessageType, ProtocolVersion, Sequence, StreamId, VideoNack, FAST_NACK_MINOR, HEADER_LEN,
    PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

fn nack(count: u8, shard_indices: [u16; 4]) -> Envelope<'static> {
    Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, FAST_NACK_MINOR),
        session_id: SessionId::new(7),
        message: Message::VideoNack(VideoNack {
            sequence: Sequence::new(1),
            stream_id: StreamId::new(2).unwrap(),
            frame_id: FrameId::new(3),
            count,
            shard_indices,
        }),
    }
}

#[test]
fn v021_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= FAST_NACK_MINOR) };
    assert_eq!(FAST_NACK_MINOR, 21);
    assert_eq!(MessageType::VideoNack as u8, 50);
    assert_eq!(CapabilityFlags::FAST_NACK_V1.bits(), 1 << 24);
}

#[test]
fn nack_has_fixed_bytes_and_round_trips() {
    let envelope = nack(2, [4, 260, 0, 0]);
    let mut buf = [0_u8; 128];
    let n = encode_message(&envelope, &mut buf).unwrap();
    assert_eq!(
        &buf[HEADER_LEN..n],
        &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 2, 4, 0, 4, 1]
    );
    assert_eq!(decode_message(&buf[..n]).unwrap(), envelope);
}

#[test]
fn nack_rejects_empty_unordered_and_dirty_lists() {
    let mut buf = [0_u8; 128];
    for bad in [
        nack(0, [0; 4]),
        nack(5, [1, 2, 3, 4]),
        nack(2, [5, 5, 0, 0]),
        nack(2, [6, 5, 0, 0]),
        nack(1, [1, 2, 0, 0]),
    ] {
        assert!(encode_message(&bad, &mut buf).is_err(), "{bad:?}");
    }
}

#[test]
fn nack_needs_the_negotiated_capability() {
    let envelope = nack(1, [0; 4]);
    let v21 = ProtocolVersion::new(PROTOCOL_MAJOR, FAST_NACK_MINOR);
    let v20 = ProtocolVersion::new(PROTOCOL_MAJOR, 20);
    let offered = CapabilityFlags::FAST_NACK_V1;
    assert!(message_permitted(v21, offered, &envelope.message));
    assert!(!message_permitted(v20, offered, &envelope.message));
    assert!(!message_permitted(
        v21,
        CapabilityFlags::NONE,
        &envelope.message
    ));
}
