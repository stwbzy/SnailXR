//! Fixed byte vector and validation tests for v0.33 `FAST_NACK_V2` and
//! `REED_SOLOMON_VIDEO_FEC`.

use snail_core::{FrameId, SessionId};
use snail_protocol::{
    decode_message, encode_message, fec_rs, message_permitted, CapabilityFlags, Envelope, Message,
    MessageType, ProtocolVersion, Sequence, StreamId, VideoNackMap, HEADER_LEN, MAX_NACK_MAP_BYTES,
    PROTOCOL_MAJOR, PROTOCOL_MINOR, REED_SOLOMON_FEC_MINOR,
};

fn nack(first_shard: u16, map: &[u8]) -> Envelope<'_> {
    Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, REED_SOLOMON_FEC_MINOR),
        session_id: SessionId::new(7),
        message: Message::VideoNackMap(VideoNackMap {
            sequence: Sequence::new(1),
            stream_id: StreamId::new(2).unwrap(),
            frame_id: FrameId::new(3),
            first_shard,
            map,
        }),
    }
}

#[test]
fn v033_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= REED_SOLOMON_FEC_MINOR) };
    assert_eq!(REED_SOLOMON_FEC_MINOR, 33);
    assert_eq!(MessageType::VideoNackMap as u8, 61);
    assert_eq!(CapabilityFlags::REED_SOLOMON_VIDEO_FEC.bits(), 1 << 37);
    assert_eq!(CapabilityFlags::FAST_NACK_V2.bits(), 1 << 38);
}

#[test]
fn the_parity_bytes_are_stable() {
    let mut parity = [0; 6];
    for (index, shard) in [[1, 2], [3, 4], [5, 6], [7, 8]].iter().enumerate() {
        fec_rs::add_to_parity(&mut parity, 2, (1, 3), index as u16, shard);
    }
    assert_eq!(parity, PARITY);
}

#[test]
fn a_map_has_fixed_bytes_and_round_trips() {
    let mut map = [0; MAX_NACK_MAP_BYTES];
    let wanted = [260, 261, 269, 300];
    let (first, length) = VideoNackMap::fill(&wanted, &mut map).unwrap();
    let envelope = nack(first, &map[..length]);
    let mut buf = [0_u8; 128];
    let n = encode_message(&envelope, &mut buf).unwrap();
    assert_eq!(
        &buf[HEADER_LEN..n],
        &[1, 0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 4, 1, 6, 3, 2, 0, 0, 0, 1]
    );
    let back = decode_message(&buf[..n]).unwrap();
    assert_eq!(back, envelope);
    let Message::VideoNackMap(back) = back.message else {
        panic!("another message");
    };
    assert!(back.shards().eq(wanted));
}

#[test]
fn a_map_leaves_out_what_is_too_far() {
    let mut map = [0; MAX_NACK_MAP_BYTES];
    assert_eq!(VideoNackMap::fill(&[], &mut map), None);
    let far = 5 + 8 * MAX_NACK_MAP_BYTES as u16;
    assert_eq!(
        VideoNackMap::fill(&[5, far - 1, far], &mut map),
        Some((5, MAX_NACK_MAP_BYTES))
    );
}

#[test]
fn a_map_has_one_form_only() {
    let mut buf = [0_u8; 256];
    let long = [1; MAX_NACK_MAP_BYTES + 1];
    for bad in [&[][..], &[2], &[1, 0], &long] {
        assert!(encode_message(&nack(0, bad), &mut buf).is_err(), "{bad:?}");
    }
}

#[test]
fn a_map_needs_the_negotiated_capability() {
    let message = nack(0, &[1]).message;
    let at = |minor| ProtocolVersion::new(PROTOCOL_MAJOR, minor);
    let offered = CapabilityFlags::FAST_NACK_V2;
    assert!(message_permitted(at(33), offered, &message));
    assert!(!message_permitted(at(32), offered, &message));
    assert!(!message_permitted(
        at(33),
        CapabilityFlags::FAST_NACK_V1,
        &message
    ));
}

const PARITY: [u8; 6] = [171, 114, 80, 235, 64, 235];
