//! Fixed byte vectors and compatibility tests for v0.24 performance telemetry suffixes
//! on `ClientTelemetry` (headset battery) and `HostTelemetry` (PC render/encode ms + live bitrate).

use snail_core::{ClockDomain, SessionId, TimestampNs};
use snail_protocol::{
    decode_message, encode_message, ClientTelemetry, DecodeError, EncodeError, Envelope,
    HostTelemetry, Message, ProtocolVersion, Sequence, StreamId, TelemetryQuantiles,
    BATTERY_FLAG_CHARGING, HEADER_LEN, MEDIA_FLAG_HAS_MEDIA, MEDIA_FLAG_PLAYING,
    PERF_TELEMETRY_MINOR, PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

fn v(minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(PROTOCOL_MAJOR, minor)
}

fn client_telemetry(battery_percent: Option<u8>, battery_charging: bool) -> Message<'static> {
    Message::ClientTelemetry(ClientTelemetry {
        sequence: Sequence::new(7),
        stream_id: StreamId::new(2).unwrap(),
        observed_time: TimestampNs::new(ClockDomain::Headset, 123_456),
        rtt_ns: 3_400_000,
        clock_uncertainty_ns: 200_000,
        presentation_late_drops: 1,
        reassembly: TelemetryQuantiles::default(),
        decode: TelemetryQuantiles {
            total_observations: 10,
            retained_observations: 10,
            minimum_ns: 3_000_000,
            p50_ns: 4_100_000,
            p95_ns: 4_800_000,
            maximum_ns: 5_200_000,
        },
        ahb_convert: TelemetryQuantiles::default(),
        pose_age_at_present: TelemetryQuantiles::default(),
        source_mapped_to_present: TelemetryQuantiles::default(),
        lan_source_to_receive: TelemetryQuantiles::default(),
        battery_percent,
        battery_charging,
        decoded_to_selected: TelemetryQuantiles::default(),
        selected_to_display: TelemetryQuantiles::default(),
    })
}

fn host_telemetry(
    render_ms_tenths: Option<u16>,
    encode_ms_tenths: Option<u16>,
    effective_bitrate_kbps: Option<u32>,
) -> Message<'static> {
    Message::HostTelemetry(HostTelemetry {
        sequence: Sequence::new(5),
        cpu_percent: 38,
        gpu_percent: 64,
        vram_used_mb: 5_120,
        vram_total_mb: 8_192,
        host_fps_tenths: 900,
        media_flags: MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_PLAYING,
        media_volume_pct: 70,
        tracker_count: 6,
        media_title: "Song",
        media_artist: "Artist",
        media_app: "Spotify",
        render_ms_tenths,
        encode_ms_tenths,
        effective_bitrate_kbps,
    })
}

fn encode(minor: u16, message: Message<'_>) -> Result<Vec<u8>, EncodeError> {
    let env = Envelope {
        version: v(minor),
        session_id: SessionId::new(42),
        message,
    };
    let mut buf = [0_u8; 512];
    let n = encode_message(&env, &mut buf)?;
    Ok(buf[..n].to_vec())
}

#[test]
fn v024_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= PERF_TELEMETRY_MINOR) };
    assert_eq!(PERF_TELEMETRY_MINOR, 24);
    assert_eq!(BATTERY_FLAG_CHARGING, 1);
}

#[test]
fn client_telemetry_battery_suffix_roundtrips_and_preserves_v023() {
    let old = encode(23, client_telemetry(None, false)).unwrap();
    let new_known = encode(24, client_telemetry(Some(84), true)).unwrap();
    assert_eq!(new_known.len(), old.len() + 2);
    assert_eq!(new_known[HEADER_LEN..old.len()], old[HEADER_LEN..]);
    assert_eq!(&new_known[old.len()..], &[84, BATTERY_FLAG_CHARGING]);
    assert_eq!(
        decode_message(&new_known).unwrap().message,
        client_telemetry(Some(84), true)
    );

    let new_unknown = encode(24, client_telemetry(None, false)).unwrap();
    assert_eq!(&new_unknown[old.len()..], &[255, 0]);
    assert_eq!(
        decode_message(&new_unknown).unwrap().message,
        client_telemetry(None, false)
    );
    assert_eq!(
        decode_message(&old).unwrap().message,
        client_telemetry(None, false)
    );

    // Older sessions reject non-empty battery fields so encoders never drop them silently.
    assert_eq!(
        encode(23, client_telemetry(Some(50), false)),
        Err(EncodeError::InvalidField("client_telemetry.battery"))
    );
    assert_eq!(
        encode(23, client_telemetry(None, true)),
        Err(EncodeError::InvalidField("client_telemetry.battery"))
    );
    assert_eq!(
        encode(24, client_telemetry(Some(101), false)),
        Err(EncodeError::InvalidField("client_telemetry.battery"))
    );

    let mut bad_pct = new_known.clone();
    bad_pct[old.len()] = 101;
    assert_eq!(
        decode_message(&bad_pct),
        Err(DecodeError::InvalidField("client_telemetry.battery"))
    );
    let mut bad_flags = new_known;
    bad_flags[old.len() + 1] = 0b10;
    assert_eq!(
        decode_message(&bad_flags),
        Err(DecodeError::InvalidField("client_telemetry.battery_flags"))
    );
}

#[test]
fn host_telemetry_perf_suffix_roundtrips_and_preserves_v023() {
    let old = encode(23, host_telemetry(None, None, None)).unwrap();
    let new_known = encode(24, host_telemetry(Some(42), Some(26), Some(58_400))).unwrap();
    assert_eq!(new_known.len(), old.len() + 8);
    assert_eq!(new_known[HEADER_LEN..old.len()], old[HEADER_LEN..]);
    let mut expected_suffix = Vec::new();
    expected_suffix.extend_from_slice(&42_u16.to_le_bytes());
    expected_suffix.extend_from_slice(&26_u16.to_le_bytes());
    expected_suffix.extend_from_slice(&58_400_u32.to_le_bytes());
    assert_eq!(&new_known[old.len()..], expected_suffix.as_slice());
    assert_eq!(
        decode_message(&new_known).unwrap().message,
        host_telemetry(Some(42), Some(26), Some(58_400))
    );

    let new_unknown = encode(24, host_telemetry(None, None, None)).unwrap();
    assert_eq!(&new_unknown[old.len()..], &[0xFF; 8]);
    assert_eq!(
        decode_message(&new_unknown).unwrap().message,
        host_telemetry(None, None, None)
    );
    assert_eq!(
        decode_message(&old).unwrap().message,
        host_telemetry(None, None, None)
    );

    assert_eq!(
        encode(23, host_telemetry(Some(10), None, None)),
        Err(EncodeError::InvalidField("host_telemetry.perf"))
    );
    assert_eq!(
        encode(24, host_telemetry(Some(u16::MAX), None, None)),
        Err(EncodeError::InvalidField("host_telemetry.render_ms_tenths"))
    );
    assert_eq!(
        encode(24, host_telemetry(None, Some(u16::MAX), None)),
        Err(EncodeError::InvalidField("host_telemetry.encode_ms_tenths"))
    );
    assert_eq!(
        encode(24, host_telemetry(None, None, Some(u32::MAX))),
        Err(EncodeError::InvalidField(
            "host_telemetry.effective_bitrate_kbps"
        ))
    );
}
