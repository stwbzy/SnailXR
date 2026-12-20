//! Fixed byte vectors, capability negotiation, and backward-compatibility tests
//! for v0.25 optional 10-bit video color depth (`COLOR_DEPTH_10BIT_HEVC_V1`,
//! `COLOR_DEPTH_10BIT_AV1_V1`, and `StreamStart::color_depth`).

use snail_core::{FrameId, SessionId, StreamConfiguration};
use snail_protocol::{
    capability_negotiated, decode_message, encode_message, message_permitted,
    ten_bit_negotiated_for_codec, CapabilityFlags, CodecId, ColorDepth, DecodeError, EncodeError,
    Envelope, Message, ProtocolVersion, Sequence, StreamContent, StreamId,
    StreamProtocolConfiguration, StreamStart, ViewLayout, HEADER_LEN, PROTOCOL_MAJOR,
    PROTOCOL_MINOR, TEN_BIT_MINOR,
};

fn v(minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(PROTOCOL_MAJOR, minor)
}

fn stream_start(codec: CodecId, color_depth: ColorDepth) -> Message<'static> {
    Message::StreamStart(StreamStart {
        sequence: Sequence::new(11),
        stream_id: StreamId::new(4).unwrap(),
        config_revision: 2,
        initial_frame_id: FrameId::new(1),
        configuration: StreamProtocolConfiguration {
            stream: StreamConfiguration::new(3_664, 1_920, 90_000, 120_000_000).unwrap(),
            codec,
            view_layout: ViewLayout::StereoSideBySide,
        },
        content: StreamContent::Immersive,
        foveation: None,
        color_depth,
    })
}

fn encode(minor: u16, message: Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let envelope = Envelope {
        version: v(minor),
        session_id: SessionId::new(17),
        message,
    };
    let mut buffer = [0_u8; 256];
    let length = encode_message(&envelope, &mut buffer)?;
    Ok(buffer[..length].to_vec())
}

#[test]
fn v025_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= TEN_BIT_MINOR) };
    assert_eq!(TEN_BIT_MINOR, 25);
    assert_eq!(CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1.bits(), 1 << 27);
    assert_eq!(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1.bits(), 1 << 28);
    assert_eq!(ColorDepth::Bit8.bits(), 8);
    assert_eq!(ColorDepth::Bit10.bits(), 10);
    assert_eq!(ColorDepth::from_wire(8), Some(ColorDepth::Bit8));
    assert_eq!(ColorDepth::from_wire(10), Some(ColorDepth::Bit10));
    assert_eq!(ColorDepth::from_wire(0), None);
    assert_eq!(ColorDepth::from_wire(12), None);
}

#[test]
fn stream_start_color_depth_suffix_roundtrips_and_preserves_v024() {
    for codec in [CodecId::HEVC, CodecId::AV1] {
        let old = encode(24, stream_start(codec, ColorDepth::Bit8)).unwrap();
        let new_8 = encode(25, stream_start(codec, ColorDepth::Bit8)).unwrap();
        let new_10 = encode(25, stream_start(codec, ColorDepth::Bit10)).unwrap();

        assert_eq!(new_8.len(), old.len() + 1);
        assert_eq!(new_10.len(), old.len() + 1);
        assert_eq!(new_8[HEADER_LEN..old.len()], old[HEADER_LEN..]);
        assert_eq!(new_10[HEADER_LEN..old.len()], old[HEADER_LEN..]);
        assert_eq!(new_8[old.len()], 8);
        assert_eq!(new_10[old.len()], 10);

        assert_eq!(
            decode_message(&old).unwrap().message,
            stream_start(codec, ColorDepth::Bit8)
        );
        assert_eq!(
            decode_message(&new_8).unwrap().message,
            stream_start(codec, ColorDepth::Bit8)
        );
        assert_eq!(
            decode_message(&new_10).unwrap().message,
            stream_start(codec, ColorDepth::Bit10)
        );
    }

    // AVC 8-bit still round-trips cleanly at v0.24 and v0.25.
    let avc_old = encode(24, stream_start(CodecId::AVC, ColorDepth::Bit8)).unwrap();
    let avc_new = encode(25, stream_start(CodecId::AVC, ColorDepth::Bit8)).unwrap();
    assert_eq!(avc_new.len(), avc_old.len() + 1);
    assert_eq!(avc_new[avc_old.len()], 8);
    assert_eq!(
        decode_message(&avc_new).unwrap().message,
        stream_start(CodecId::AVC, ColorDepth::Bit8)
    );
}

#[test]
fn ten_bit_rejected_on_older_versions_and_avc_and_invalid_wire_values() {
    // Older sessions (< v0.25) must reject 10-bit rather than silently dropping it.
    for minor in [5, 7, 19, 20, 23, 24] {
        assert_eq!(
            encode(minor, stream_start(CodecId::HEVC, ColorDepth::Bit10)),
            Err(EncodeError::InvalidField("stream_start.color_depth"))
        );
        assert_eq!(
            encode(minor, stream_start(CodecId::AV1, ColorDepth::Bit10)),
            Err(EncodeError::InvalidField("stream_start.color_depth"))
        );
    }

    // H.264/AVC never uses 10-bit in SnailXR.
    assert_eq!(
        encode(25, stream_start(CodecId::AVC, ColorDepth::Bit10)),
        Err(EncodeError::InvalidField("stream_start.color_depth"))
    );

    // Wire-level corruption: invalid bit depth byte or 10-bit on AVC must fail decode.
    let mut bad_depth = encode(25, stream_start(CodecId::HEVC, ColorDepth::Bit10)).unwrap();
    *bad_depth.last_mut().unwrap() = 12;
    assert_eq!(
        decode_message(&bad_depth),
        Err(DecodeError::InvalidField("stream_start.color_depth"))
    );

    let mut avc_10 = encode(25, stream_start(CodecId::AVC, ColorDepth::Bit8)).unwrap();
    *avc_10.last_mut().unwrap() = 10;
    assert_eq!(
        decode_message(&avc_10),
        Err(DecodeError::InvalidField("stream_start.color_depth"))
    );
}

#[test]
fn ten_bit_capability_negotiation_and_message_permission() {
    let hevc10 = CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1;
    let av1_10 = CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1;
    let both = hevc10.union(av1_10);

    assert!(capability_negotiated(v(25), hevc10, hevc10));
    assert!(!capability_negotiated(v(24), hevc10, hevc10));
    assert!(capability_negotiated(v(25), av1_10, av1_10));
    assert!(!capability_negotiated(v(24), av1_10, av1_10));

    assert!(ten_bit_negotiated_for_codec(v(25), hevc10, CodecId::HEVC));
    assert!(!ten_bit_negotiated_for_codec(v(25), hevc10, CodecId::AV1));
    assert!(!ten_bit_negotiated_for_codec(v(25), both, CodecId::AVC));
    assert!(!ten_bit_negotiated_for_codec(v(24), both, CodecId::HEVC));
    assert!(ten_bit_negotiated_for_codec(v(25), av1_10, CodecId::AV1));

    let hevc_10_msg = stream_start(CodecId::HEVC, ColorDepth::Bit10);
    let av1_10_msg = stream_start(CodecId::AV1, ColorDepth::Bit10);
    let hevc_8_msg = stream_start(CodecId::HEVC, ColorDepth::Bit8);

    assert!(message_permitted(v(25), hevc10, &hevc_10_msg));
    assert!(!message_permitted(v(25), av1_10, &hevc_10_msg));
    assert!(!message_permitted(v(24), both, &hevc_10_msg));
    assert!(message_permitted(v(25), av1_10, &av1_10_msg));
    assert!(!message_permitted(v(25), hevc10, &av1_10_msg));
    assert!(message_permitted(v(24), CapabilityFlags::NONE, &hevc_8_msg));
    assert!(message_permitted(v(25), CapabilityFlags::NONE, &hevc_8_msg));
}
