//! Fixed byte vectors and validation tests for v0.20 `FOVEATED_ENCODING_V1`.

use snail_core::{FoveationParams, FrameId, SessionId, StreamConfiguration};
use snail_protocol::{
    decode_message, encode_message, CapabilityFlags, CodecId, DecodeError, EncodeError, Envelope,
    Message, ProtocolVersion, Sequence, SettingId, StreamContent, StreamId,
    StreamProtocolConfiguration, StreamStart, ViewLayout, FOVEATION_MINOR, HEADER_LEN,
    PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

const PARAMS: FoveationParams = FoveationParams {
    center_left: [0.5, 0.25],
    center_right: [0.375, 0.75],
    edge_ratio: [0.5, 1.0],
};

fn start(content: StreamContent, foveation: Option<FoveationParams>) -> Message<'static> {
    Message::StreamStart(StreamStart {
        sequence: Sequence::new(3),
        stream_id: StreamId::new(2).unwrap(),
        config_revision: 4,
        initial_frame_id: FrameId::new(5),
        configuration: StreamProtocolConfiguration {
            stream: StreamConfiguration::new(2_560, 1_280, 72_000, 50_000_000).unwrap(),
            codec: CodecId::HEVC,
            view_layout: ViewLayout::StereoSideBySide,
        },
        content,
        foveation,
        color_depth: snail_protocol::ColorDepth::Bit8,
    })
}

fn encode(minor: u16, message: Message) -> Result<Vec<u8>, EncodeError> {
    let envelope = Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, minor),
        session_id: SessionId::new(9),
        message,
    };
    let mut buffer = [0_u8; 256];
    let length = encode_message(&envelope, &mut buffer)?;
    Ok(buffer[..length].to_vec())
}

#[test]
fn v020_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= FOVEATION_MINOR) };
    assert_eq!(FOVEATION_MINOR, 20);
    assert_eq!(CapabilityFlags::FOVEATED_ENCODING_V1.bits(), 1 << 23);
    assert_eq!(SettingId::FOVEATED_ENCODING.get(), 44);
}

#[test]
fn suffix_is_fixed_and_round_trips() {
    let bytes = encode(20, start(StreamContent::Immersive, Some(PARAMS))).unwrap();
    let mut suffix = vec![1_u8];
    for value in [0.5_f32, 0.25, 0.375, 0.75, 0.5, 1.0] {
        suffix.extend_from_slice(&value.to_le_bytes());
    }
    assert_eq!(&bytes[bytes.len() - suffix.len()..], suffix);
    let decoded = decode_message(&bytes).unwrap().message;
    assert_eq!(decoded, start(StreamContent::Immersive, Some(PARAMS)));

    let linear = encode(20, start(StreamContent::Immersive, None)).unwrap();
    assert_eq!(linear.len(), bytes.len());
    assert!(linear[linear.len() - suffix.len()..]
        .iter()
        .all(|b| *b == 0));
    assert_eq!(
        decode_message(&linear).unwrap().message,
        start(StreamContent::Immersive, None)
    );
}

#[test]
fn older_sessions_keep_the_v019_bytes_and_cannot_carry_a_warp() {
    let old = encode(19, start(StreamContent::Immersive, None)).unwrap();
    let new = encode(20, start(StreamContent::Immersive, None)).unwrap();
    assert_eq!(new.len(), old.len() + 25);
    assert_eq!(new[HEADER_LEN..old.len()], old[HEADER_LEN..]);
    assert_eq!(
        decode_message(&old).unwrap().message,
        start(StreamContent::Immersive, None)
    );
    assert_eq!(
        encode(19, start(StreamContent::Immersive, Some(PARAMS))),
        Err(EncodeError::InvalidField("stream_start.foveation"))
    );
}

#[test]
fn invalid_warps_are_rejected_both_ways() {
    let invalid = EncodeError::InvalidField("stream_start.foveation");
    assert_eq!(
        encode(
            20,
            start(StreamContent::Desktop { source_id: 1 }, Some(PARAMS))
        ),
        Err(invalid)
    );
    let mut out_of_range = PARAMS;
    out_of_range.edge_ratio = [0.1, 0.5];
    assert_eq!(
        encode(20, start(StreamContent::Immersive, Some(out_of_range))),
        Err(invalid)
    );

    let good = encode(20, start(StreamContent::Immersive, Some(PARAMS))).unwrap();
    let curve = good.len() - 25;
    let rejected = Err(DecodeError::InvalidField("stream_start.foveation"));
    let mut unknown_curve = good.clone();
    unknown_curve[curve] = 2;
    assert_eq!(decode_message(&unknown_curve), rejected);
    let mut not_a_number = good.clone();
    not_a_number[curve + 1..curve + 5].copy_from_slice(&f32::NAN.to_le_bytes());
    assert_eq!(decode_message(&not_a_number), rejected);
    let mut parameters_without_curve = good;
    parameters_without_curve[curve] = 0;
    assert_eq!(decode_message(&parameters_without_curve), rejected);
}
