//! Automated backwards-compatibility matrix for `snail-protocol`.
//!
//! Verifies across the entire negotiated window (`v0.5..=PROTOCOL_MINOR`):
//! 1. Every `MessageType` discriminant (`1..=54`) is rejected before its
//!    `introduced_minor`, gated by its `required_capability`, and round-trips
//!    cleanly on the wire at every minor `>= introduced_minor`.
//! 2. Every known `CapabilityFlags` bit (`1<<0..1<<32`) gates cleanly at its
//!    exact minor boundary, while unknown bits (`1<<33..1<<63`) are never
//!    accepted.
//! 3. Every `(client_minor, server_minor)` pair in `0.5..=PROTOCOL_MINOR`
//!    completes a wire-encoded `ClientHello` / `ServerHello` handshake with
//!    consistent capability intersection.
//! 4. Version-gated suffix fields (`StreamStart` content / foveation / 10-bit,
//!    `DesktopLayerStream` AV1, `TrackingPacket` `USER_ABSENT`,
//!    `ClientTelemetry` battery suffix, `HostTelemetry` perf suffix) obey
//!    their exact minor boundaries.

use snail_core::{
    Capabilities, ClockDomain, ControllerId, FoveationParams, FrameId, HeadsetOptics, Pose,
    SessionId, StreamConfiguration, TimestampNs,
};
use snail_protocol::{
    accepts_negotiated_version, capability_negotiated, decode_message, encode_message,
    message_permitted, negotiate_version_within, next_older_proposal, ten_bit_negotiated_for_codec,
    AudioCodecId, AudioDirection, AudioPacket, BodyCalibration, BodyCommand, BodyFidelity,
    BodyJoint, BodyJointsPacket, BodyPosture, BodyProportions, BodyRequest, BodyResult,
    BodySkeleton, BodySkeletonJoint, BodyStatus, CapabilityFlags, ChatboxText, ClientHello,
    ClientTelemetry, ClipAction, ClipCommand, ClipResult, ClockSyncComplete, ClockSyncRequest,
    ClockSyncResponse, CodecId, CodecSet, ColorDepth, DesktopLayerConfig, DesktopLayerState,
    DesktopLayerStatus, DesktopLayerStream, DesktopOverlay, Disconnect, DisconnectReason,
    EndpointCapabilities, Envelope, FrameFlags, FrameMetadata, GameAction, GameEntry, GameIcon,
    GameLaunchState, GameLaunchStatus, GameList, GameRequest, GamepadState, HandTrackingPacket,
    HapticFeedback, HeadsetOpticsUpdate, Heartbeat, HostTelemetry, KeyEvent, KeyframeReason,
    KeyframeRequest, MediaAction, MediaCommand, Message, MessageType, MotionFieldChunk,
    MotionFieldEncoding, MotionFieldFlags, PackedQuat, PairingChallenge, PairingKind,
    PairingResponse, PairingResult, PairingStatus, PointerButton, PointerButtonId, PointerMotion,
    PointerScroll, PoseFlags, ProportionEntry, ProportionSource, ProtocolVersion, Sequence,
    ServerHello, SettingDescriptor, SettingEntry, SettingId, SettingOutcome, SettingResult,
    SettingValue, SettingsQuery, SettingsResult, SettingsSnapshot, SettingsUpdate, SlimeLink,
    Source, SourceList, SourceSelect, SswTelemetry, StreamContent, StreamId,
    StreamProtocolConfiguration, StreamReady, StreamStart, StreamStop, StreamStopReason,
    StreamersFlags, StreamersStatus, TelemetryQuantiles, TextInputAction, TextInputEvent,
    TextInputState, TrackedPose, TrackerEntry, TrackingCommand, TrackingPacket, TrackingRequest,
    TrackingResult, TrackingStatus, VideoFeedback, VideoNack, VideoNackMap, VideoPacket,
    VideoShardPacket, ViewLayout, VrNotification, WireList, WorkspaceEntry, WorkspaceList,
    AUDIO_MINOR, BODY_MINOR, DESKTOP_LAYER_AV1_MINOR, DESKTOP_LAYER_MINOR, FAST_NACK_MINOR,
    FOVEATION_MINOR, FRAME_RECOVERY_MINOR, GAMEPAD_BTN_A, GAMEPAD_BTN_DPAD_UP, GAMEPAD_BTN_START,
    GAMEPAD_MINOR, GAME_LAUNCHER_MINOR, HAND_TRACKING_MINOR, INTERLEAVED_FEC_MINOR, KEYBOARD_MINOR,
    MAX_NACK_SHARDS, MAX_PROPORTION_PARTS, MAX_TRACKING_ENTRIES, MAX_WORKSPACES,
    MEDIA_FLAG_HAS_MEDIA, META_BODY_JOINT_COUNT, META_BODY_MINOR, OLDEST_NEGOTIATED_MINOR,
    OPTICS_MINOR, OVERLAY_EX_MINOR, PERF_TELEMETRY_MINOR, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    REED_SOLOMON_FEC_MINOR, SETTINGS_DESKTOP_MINOR, SPACE_DRAG_MINOR, SSW_DEPTH_MINOR,
    SSW_HANDS_MINOR, SSW_MINOR, SSW_PANELS_MINOR, STREAMERS_MINOR, TEN_BIT_MINOR,
    TEXT_INPUT_FLAG_OPEN, TEXT_INPUT_MINOR, TRACKING_MINOR, TRANSPORT_AEAD_MINOR,
    USER_PRESENCE_MINOR, WIRED_TCP_MINOR, WORKSPACES_MINOR, WORKSPACE_FLAG_FOCUSED,
    WORKSPACE_FLAG_VISIBLE,
};

const fn v(minor: u16) -> ProtocolVersion {
    ProtocolVersion::new(PROTOCOL_MAJOR, minor)
}

/// Every known capability bit paired with the minor that introduced it.
const CAPABILITY_TABLE: [(CapabilityFlags, u16); 40] = [
    (CapabilityFlags::HEAD_POSE, 4),
    (CapabilityFlags::PRIMARY_CONTROLLER_POSE, 4),
    (CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT, 4),
    (CapabilityFlags::COMPACT_VIDEO_FEC, 5),
    (
        CapabilityFlags::INTERLEAVED_VIDEO_FEC,
        INTERLEAVED_FEC_MINOR,
    ),
    (CapabilityFlags::SETTINGS_V1, SETTINGS_DESKTOP_MINOR),
    (CapabilityFlags::DESKTOP_V1, SETTINGS_DESKTOP_MINOR),
    (CapabilityFlags::POINTER_V1, SETTINGS_DESKTOP_MINOR),
    (CapabilityFlags::PAIRING_V1, SETTINGS_DESKTOP_MINOR),
    (CapabilityFlags::SSW_V1, SSW_MINOR),
    (CapabilityFlags::AUDIO_V1, AUDIO_MINOR),
    (CapabilityFlags::MIC_V1, AUDIO_MINOR),
    (CapabilityFlags::DESKTOP_OVERLAY_V1, AUDIO_MINOR),
    (CapabilityFlags::DESKTOP_LAYER_V1, DESKTOP_LAYER_MINOR),
    (CapabilityFlags::KEYBOARD_V1, KEYBOARD_MINOR),
    (CapabilityFlags::BODY_V1, BODY_MINOR),
    (CapabilityFlags::STREAMERS_V1, STREAMERS_MINOR),
    (CapabilityFlags::SPACE_DRAG_V1, SPACE_DRAG_MINOR),
    (CapabilityFlags::OPTICS_V1, OPTICS_MINOR),
    (CapabilityFlags::OVERLAY_EX_V1, OVERLAY_EX_MINOR),
    (CapabilityFlags::TRACKING_V1, TRACKING_MINOR),
    (CapabilityFlags::HAND_TRACKING_V1, HAND_TRACKING_MINOR),
    (CapabilityFlags::USER_PRESENCE_V1, USER_PRESENCE_MINOR),
    (CapabilityFlags::FOVEATED_ENCODING_V1, FOVEATION_MINOR),
    (CapabilityFlags::FAST_NACK_V1, FAST_NACK_MINOR),
    (CapabilityFlags::WIRED_TCP_V1, WIRED_TCP_MINOR),
    (CapabilityFlags::META_BODY_V1, META_BODY_MINOR),
    (CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1, TEN_BIT_MINOR),
    (CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1, TEN_BIT_MINOR),
    (CapabilityFlags::WORKSPACES_V1, WORKSPACES_MINOR),
    (CapabilityFlags::GAMEPAD_V1, GAMEPAD_MINOR),
    (CapabilityFlags::SSW_DEPTH_V1, SSW_DEPTH_MINOR),
    (CapabilityFlags::SSW_HANDS_V1, SSW_HANDS_MINOR),
    (CapabilityFlags::GAME_LAUNCHER_V1, GAME_LAUNCHER_MINOR),
    (CapabilityFlags::TRANSPORT_AEAD_V1, TRANSPORT_AEAD_MINOR),
    (CapabilityFlags::SSW_PANELS_V1, SSW_PANELS_MINOR),
    (CapabilityFlags::TEXT_INPUT_V1, TEXT_INPUT_MINOR),
    (
        CapabilityFlags::REED_SOLOMON_VIDEO_FEC,
        REED_SOLOMON_FEC_MINOR,
    ),
    (CapabilityFlags::FAST_NACK_V2, REED_SOLOMON_FEC_MINOR),
    (CapabilityFlags::FRAME_RECOVERY_V1, FRAME_RECOVERY_MINOR),
];

fn all_known_capabilities() -> CapabilityFlags {
    let mut bits = 0_u64;
    for (flag, _) in CAPABILITY_TABLE {
        bits |= flag.bits();
    }
    CapabilityFlags::from_bits(bits)
}

fn capabilities_for_minor(minor: u16) -> CapabilityFlags {
    let mut bits = 0_u64;
    for (flag, since) in CAPABILITY_TABLE {
        if since <= minor {
            bits |= flag.bits();
        }
    }
    CapabilityFlags::from_bits(bits)
}

fn sample_capabilities(minor: u16) -> EndpointCapabilities {
    EndpointCapabilities {
        limits: Capabilities::new(3_664, 1_920, 90_000, 120_000_000).unwrap(),
        codecs: CodecSet::EMPTY.with(CodecId::AVC).with(CodecId::HEVC),
        features: capabilities_for_minor(minor),
    }
}

fn sample_tracked_pose(flags: PoseFlags) -> TrackedPose {
    TrackedPose {
        pose: Pose::IDENTITY,
        flags,
    }
}

fn sample_stream_start(
    codec: CodecId,
    content: StreamContent,
    foveation: Option<FoveationParams>,
    color_depth: ColorDepth,
) -> Message<'static> {
    Message::StreamStart(StreamStart {
        sequence: Sequence::new(10),
        stream_id: StreamId::new(1).unwrap(),
        config_revision: 1,
        initial_frame_id: FrameId::new(1),
        configuration: StreamProtocolConfiguration {
            stream: StreamConfiguration::new(3_664, 1_920, 90_000, 80_000_000).unwrap(),
            codec,
            view_layout: ViewLayout::StereoSideBySide,
        },
        content,
        foveation,
        color_depth,
    })
}

fn sample_client_telemetry(
    battery_percent: Option<u8>,
    battery_charging: bool,
) -> Message<'static> {
    Message::ClientTelemetry(ClientTelemetry {
        sequence: Sequence::new(16),
        stream_id: StreamId::new(1).unwrap(),
        observed_time: TimestampNs::new(ClockDomain::Headset, 1_000_000),
        rtt_ns: 2_000_000,
        clock_uncertainty_ns: 150_000,
        presentation_late_drops: 0,
        reassembly: TelemetryQuantiles::default(),
        decode: TelemetryQuantiles::default(),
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

fn sample_host_telemetry(
    render_ms_tenths: Option<u16>,
    encode_ms_tenths: Option<u16>,
    effective_bitrate_kbps: Option<u32>,
) -> Message<'static> {
    Message::HostTelemetry(HostTelemetry {
        sequence: Sequence::new(41),
        cpu_percent: 35,
        gpu_percent: 58,
        vram_used_mb: 4_096,
        vram_total_mb: 8_192,
        host_fps_tenths: 900,
        media_flags: MEDIA_FLAG_HAS_MEDIA,
        media_volume_pct: 65,
        tracker_count: 3,
        media_title: "Track",
        media_artist: "Artist",
        media_app: "Player",
        render_ms_tenths,
        encode_ms_tenths,
        effective_bitrate_kbps,
    })
}

struct MessageCase {
    tag: u8,
    name: &'static str,
    introduced_minor: u16,
    required_capability: CapabilityFlags,
    message: Message<'static>,
}

const EMPTY_DESCRIPTORS: [SettingDescriptor; 0] = [];
const SAMPLE_ENTRIES: [SettingEntry; 1] = [SettingEntry {
    id: SettingId::new(1).expect("nonzero setting id"),
    value: SettingValue::Bool(true),
}];
const SAMPLE_RESULTS: [SettingResult; 1] = [SettingResult {
    id: SettingId::new(1).expect("nonzero setting id"),
    outcome: SettingOutcome::Applied,
}];
const EMPTY_SOURCES: [Source<'static>; 0] = [];
const VIDEO_BYTES: [u8; 4] = [0, 0, 0, 1];
const VIDEO_SHARD_BYTES: [u8; 100] = [0xAA; 100];
const MOTION_BYTES: [u8; 4] = [1, 2, 3, 4];
const AUDIO_BYTES: [u8; 320] = [0_u8; 320];

fn canonical_message_cases() -> Vec<MessageCase> {
    let ts_headset = TimestampNs::new(ClockDomain::Headset, 1_000_000);
    let ts_host = TimestampNs::new(ClockDomain::Pc, 2_000_000);
    let sid = StreamId::new(1).unwrap();

    let mut nack_indices = [0_u16; MAX_NACK_SHARDS];
    nack_indices[0] = 2;

    let mut workspaces = [WorkspaceEntry::default(); MAX_WORKSPACES];
    workspaces[0] = WorkspaceEntry {
        id: 1,
        windows: 2,
        flags: WORKSPACE_FLAG_VISIBLE | WORKSPACE_FLAG_FOCUSED,
    };

    vec![
        MessageCase {
            tag: MessageType::ClientHello as u8,
            name: "ClientHello",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::ClientHello(ClientHello {
                sequence: Sequence::new(1),
                version: v(PROTOCOL_MINOR),
                client_name: "matrix-client",
                capabilities: sample_capabilities(5),
            }),
        },
        MessageCase {
            tag: MessageType::ServerHello as u8,
            name: "ServerHello",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::ServerHello(ServerHello {
                sequence: Sequence::new(2),
                accepted_version: v(5),
                session_id: SessionId::new(7),
                capabilities: sample_capabilities(5),
            }),
        },
        MessageCase {
            tag: MessageType::Heartbeat as u8,
            name: "Heartbeat",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::Heartbeat(Heartbeat {
                sequence: Sequence::new(3),
                local_time: ts_headset,
            }),
        },
        MessageCase {
            tag: MessageType::ClockSyncRequest as u8,
            name: "ClockSyncRequest",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::ClockSyncRequest(ClockSyncRequest {
                sequence: Sequence::new(4),
                t1: ts_headset,
            }),
        },
        MessageCase {
            tag: MessageType::ClockSyncResponse as u8,
            name: "ClockSyncResponse",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::ClockSyncResponse(ClockSyncResponse {
                sequence: Sequence::new(5),
                t1: ts_headset,
                t2: ts_host,
                t3: TimestampNs::new(ClockDomain::Pc, 2_000_500),
            }),
        },
        MessageCase {
            tag: MessageType::Tracking as u8,
            name: "Tracking",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::Tracking(TrackingPacket {
                sequence: Sequence::new(6),
                observed_time: ts_headset,
                pose_time: ts_headset,
                target_display_time: TimestampNs::new(ClockDomain::Headset, 12_000_000),
                reference_space_generation: Some(1),
                head: sample_tracked_pose(
                    PoseFlags::POSITION_VALID
                        .union(PoseFlags::ORIENTATION_VALID)
                        .union(PoseFlags::POSITION_TRACKED)
                        .union(PoseFlags::ORIENTATION_TRACKED)
                        .union(PoseFlags::TRACKED),
                ),
                controllers: [None, None],
            }),
        },
        MessageCase {
            tag: MessageType::Disconnect as u8,
            name: "Disconnect",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::Disconnect(Disconnect {
                sequence: Sequence::new(7),
                reason: DisconnectReason::Requested,
            }),
        },
        MessageCase {
            tag: MessageType::StreamStart as u8,
            name: "StreamStart(Immersive)",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: sample_stream_start(
                CodecId::AVC,
                StreamContent::Immersive,
                None,
                ColorDepth::Bit8,
            ),
        },
        MessageCase {
            tag: MessageType::StreamReady as u8,
            name: "StreamReady",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::StreamReady(StreamReady {
                sequence: Sequence::new(9),
                stream_id: sid,
                config_revision: 1,
            }),
        },
        MessageCase {
            tag: MessageType::Video as u8,
            name: "Video",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::Video(VideoPacket {
                sequence: Sequence::new(10),
                stream_id: sid,
                metadata: FrameMetadata {
                    frame_id: FrameId::new(1),
                    config_revision: 1,
                    source_time: ts_host,
                    target_display_time: ts_headset,
                    render_pose_time: ts_headset,
                    render_pose: Pose::IDENTITY,
                    reference_space_generation: 1,
                    flags: FrameFlags::KEYFRAME,
                },
                packet_index: 0,
                packet_count: 1,
                fragment_offset: 0,
                encoded_frame_len: VIDEO_BYTES.len() as u32,
                payload: &VIDEO_BYTES,
            }),
        },
        MessageCase {
            tag: MessageType::KeyframeRequest as u8,
            name: "KeyframeRequest",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::KeyframeRequest(KeyframeRequest {
                sequence: Sequence::new(11),
                stream_id: sid,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: FrameId::new(1),
            }),
        },
        MessageCase {
            tag: MessageType::StreamStop as u8,
            name: "StreamStop",
            introduced_minor: 1,
            required_capability: CapabilityFlags::NONE,
            message: Message::StreamStop(StreamStop {
                sequence: Sequence::new(12),
                stream_id: sid,
                reason: StreamStopReason::Requested,
            }),
        },
        MessageCase {
            tag: MessageType::ClockSyncComplete as u8,
            name: "ClockSyncComplete",
            introduced_minor: 2,
            required_capability: CapabilityFlags::NONE,
            message: Message::ClockSyncComplete(ClockSyncComplete {
                sequence: Sequence::new(13),
                t1: ts_headset,
                t2: ts_host,
                t3: TimestampNs::new(ClockDomain::Pc, 2_000_500),
                t4: TimestampNs::new(ClockDomain::Headset, 1_500_000),
            }),
        },
        MessageCase {
            tag: MessageType::VideoFeedback as u8,
            name: "VideoFeedback",
            introduced_minor: 3,
            required_capability: CapabilityFlags::NONE,
            message: Message::VideoFeedback(VideoFeedback {
                sequence: Sequence::new(14),
                stream_id: sid,
                observed_time: ts_headset,
                expected_packets: 10,
                received_packets: 10,
                packet_shortfall: 0,
                duplicate_packets: 0,
                reordered_packets: 0,
                completed_frames: 1,
                dropped_frames: 0,
                maximum_sequence_gap: 0,
            }),
        },
        MessageCase {
            tag: MessageType::HapticFeedback as u8,
            name: "HapticFeedback",
            introduced_minor: 4,
            required_capability: CapabilityFlags::NONE,
            message: Message::HapticFeedback(HapticFeedback {
                sequence: Sequence::new(15),
                controller_id: ControllerId::LEFT,
                duration_ns: 20_000_000,
                frequency_hz: 160.0,
                amplitude: 0.5,
            }),
        },
        MessageCase {
            tag: MessageType::ClientTelemetry as u8,
            name: "ClientTelemetry",
            introduced_minor: 5,
            required_capability: CapabilityFlags::NONE,
            message: sample_client_telemetry(None, false),
        },
        MessageCase {
            tag: MessageType::VideoShard as u8,
            name: "VideoShard",
            introduced_minor: 5,
            required_capability: CapabilityFlags::NONE,
            message: Message::VideoShard(VideoShardPacket {
                sequence: Sequence::new(17),
                stream_id: sid,
                frame_id: FrameId::new(1),
                config_revision: 1,
                target_display_time: ts_headset,
                flags: FrameFlags::KEYFRAME,
                payload_total_len: VIDEO_SHARD_BYTES.len() as u32,
                shard_bytes: VIDEO_SHARD_BYTES.len() as u16,
                data_shards: 1,
                parity_shards: 0,
                group_size: 0,
                shard_index: 0,
                payload: &VIDEO_SHARD_BYTES,
            }),
        },
        MessageCase {
            tag: MessageType::SettingsQuery as u8,
            name: "SettingsQuery",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::SETTINGS_V1,
            message: Message::SettingsQuery(SettingsQuery {
                sequence: Sequence::new(18),
            }),
        },
        MessageCase {
            tag: MessageType::SettingsSnapshot as u8,
            name: "SettingsSnapshot",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::SETTINGS_V1,
            message: Message::SettingsSnapshot(SettingsSnapshot {
                sequence: Sequence::new(19),
                revision: 1,
                settings: WireList::new(&EMPTY_DESCRIPTORS),
            }),
        },
        MessageCase {
            tag: MessageType::SettingsUpdate as u8,
            name: "SettingsUpdate",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::SETTINGS_V1,
            message: Message::SettingsUpdate(SettingsUpdate {
                sequence: Sequence::new(20),
                base_revision: 1,
                changes: WireList::new(&SAMPLE_ENTRIES),
            }),
        },
        MessageCase {
            tag: MessageType::SettingsResult as u8,
            name: "SettingsResult",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::SETTINGS_V1,
            message: Message::SettingsResult(SettingsResult {
                sequence: Sequence::new(21),
                update_sequence: Sequence::new(20),
                revision: 1,
                results: WireList::new(&SAMPLE_RESULTS),
            }),
        },
        MessageCase {
            tag: MessageType::SourceList as u8,
            name: "SourceList",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::DESKTOP_V1,
            message: Message::SourceList(SourceList {
                sequence: Sequence::new(22),
                sources: WireList::new(&EMPTY_SOURCES),
            }),
        },
        MessageCase {
            tag: MessageType::SourceSelect as u8,
            name: "SourceSelect",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::DESKTOP_V1,
            message: Message::SourceSelect(SourceSelect {
                sequence: Sequence::new(23),
                source_id: 1,
            }),
        },
        MessageCase {
            tag: MessageType::PointerMotion as u8,
            name: "PointerMotion",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::POINTER_V1,
            message: Message::PointerMotion(PointerMotion {
                sequence: Sequence::new(24),
                source_id: 1,
                u: 0.5,
                v: 0.5,
            }),
        },
        MessageCase {
            tag: MessageType::PointerButton as u8,
            name: "PointerButton",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::POINTER_V1,
            message: Message::PointerButton(PointerButton {
                sequence: Sequence::new(25),
                button: PointerButtonId::Left,
                pressed: true,
            }),
        },
        MessageCase {
            tag: MessageType::PointerScroll as u8,
            name: "PointerScroll",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::POINTER_V1,
            message: Message::PointerScroll(PointerScroll {
                sequence: Sequence::new(26),
                dx: 0.0,
                dy: 1.0,
            }),
        },
        MessageCase {
            tag: MessageType::PairingChallenge as u8,
            name: "PairingChallenge",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::PAIRING_V1,
            message: Message::PairingChallenge(PairingChallenge {
                sequence: Sequence::new(27),
                nonce: [0x11; 16],
                server_id: [0x22; 16],
            }),
        },
        MessageCase {
            tag: MessageType::PairingResponse as u8,
            name: "PairingResponse",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::PAIRING_V1,
            message: Message::PairingResponse(PairingResponse {
                sequence: Sequence::new(28),
                client_id: [0x33; 16],
                kind: PairingKind::RequestCode,
                client_nonce: [0x44; 16],
                mac: [0; 32],
            }),
        },
        MessageCase {
            tag: MessageType::MotionFieldChunk as u8,
            name: "MotionFieldChunk",
            introduced_minor: SSW_MINOR,
            required_capability: CapabilityFlags::SSW_V1,
            message: Message::MotionFieldChunk(MotionFieldChunk {
                frame_id: FrameId::new(2),
                prev_frame_id: FrameId::new(1),
                config_revision: 1,
                source_interval_ns: 11_111_111,
                eyes: 2,
                grid_w: 16,
                grid_h: 16,
                block_px: 16,
                quant: 4,
                flags: MotionFieldFlags::HEAD_COMPENSATED,
                encoding: MotionFieldEncoding::DeltaZeroRun,
                chunk_index: 0,
                chunk_count: 1,
                payload_total: MOTION_BYTES.len() as u16,
                payload: &MOTION_BYTES,
            }),
        },
        MessageCase {
            tag: MessageType::SswTelemetry as u8,
            name: "SswTelemetry",
            introduced_minor: SSW_MINOR,
            required_capability: CapabilityFlags::SSW_V1,
            message: Message::SswTelemetry(SswTelemetry::default()),
        },
        MessageCase {
            tag: MessageType::AudioPacket as u8,
            name: "AudioPacket(Downlink)",
            introduced_minor: AUDIO_MINOR,
            required_capability: CapabilityFlags::AUDIO_V1,
            message: Message::AudioPacket(AudioPacket {
                sequence: Sequence::new(31),
                stream_id: sid,
                direction: AudioDirection::Downlink,
                codec: AudioCodecId::PcmS16Le,
                channels: 2,
                sample_rate_hz: 48_000,
                frame_samples: 80,
                payload: &AUDIO_BYTES,
            }),
        },
        MessageCase {
            tag: MessageType::DesktopOverlay as u8,
            name: "DesktopOverlay",
            introduced_minor: AUDIO_MINOR,
            required_capability: CapabilityFlags::DESKTOP_OVERLAY_V1,
            message: Message::DesktopOverlay(DesktopOverlay {
                sequence: Sequence::new(32),
                source_id: 1,
                visible: true,
                position: [0.0, 1.2, -1.5],
                orientation: [0.0, 0.0, 0.0, 1.0],
                size: [1.6, 0.9],
            }),
        },
        MessageCase {
            tag: MessageType::DesktopLayerStream as u8,
            name: "DesktopLayerStream",
            introduced_minor: DESKTOP_LAYER_MINOR,
            required_capability: CapabilityFlags::DESKTOP_LAYER_V1,
            message: Message::DesktopLayerStream(DesktopLayerStream {
                sequence: Sequence::new(33),
                stream: Some(DesktopLayerConfig {
                    stream_id: sid,
                    config_revision: 1,
                    initial_frame_id: FrameId::new(1),
                    codec: CodecId::AVC,
                    width: 1920,
                    height: 1080,
                    source_id: 1,
                }),
            }),
        },
        MessageCase {
            tag: MessageType::KeyEvent as u8,
            name: "KeyEvent",
            introduced_minor: KEYBOARD_MINOR,
            required_capability: CapabilityFlags::KEYBOARD_V1,
            message: Message::KeyEvent(KeyEvent {
                sequence: Sequence::new(34),
                key: 30,
                pressed: true,
            }),
        },
        MessageCase {
            tag: MessageType::BodyCommand as u8,
            name: "BodyCommand(Status)",
            introduced_minor: BODY_MINOR,
            required_capability: CapabilityFlags::BODY_V1,
            message: Message::BodyCommand(BodyCommand {
                sequence: Sequence::new(35),
                request: BodyRequest::Status,
            }),
        },
        MessageCase {
            tag: MessageType::BodyStatus as u8,
            name: "BodyStatus",
            introduced_minor: BODY_MINOR,
            required_capability: CapabilityFlags::BODY_V1,
            message: Message::BodyStatus(BodyStatus {
                sequence: Sequence::new(36),
                result: BodyResult::Report,
                calibrated: true,
                calibrating_percent: None,
                posture: BodyPosture::Standing,
                trackers: 3,
                publishing: 3,
                height_mm: 1_720,
            }),
        },
        MessageCase {
            tag: MessageType::ClipCommand as u8,
            name: "ClipCommand",
            introduced_minor: STREAMERS_MINOR,
            required_capability: CapabilityFlags::STREAMERS_V1,
            message: Message::ClipCommand(ClipCommand {
                sequence: Sequence::new(37),
                action: ClipAction::Save,
            }),
        },
        MessageCase {
            tag: MessageType::StreamersStatus as u8,
            name: "StreamersStatus",
            introduced_minor: STREAMERS_MINOR,
            required_capability: CapabilityFlags::STREAMERS_V1,
            message: Message::StreamersStatus(StreamersStatus {
                sequence: Sequence::new(38),
                result: ClipResult::Report,
                flags: StreamersFlags::NONE,
                codecs: 0,
                buffered_ms: 0,
                ram_kib: 0,
                last_clip_ms: 0,
                mirror_fps_x10: 0,
                saved_clips: 0,
            }),
        },
        MessageCase {
            tag: MessageType::PairingResult as u8,
            name: "PairingResult",
            introduced_minor: SETTINGS_DESKTOP_MINOR,
            required_capability: CapabilityFlags::PAIRING_V1,
            message: Message::PairingResult(PairingResult {
                sequence: Sequence::new(39),
                status: PairingStatus::CodeShown,
                retry_after_secs: 0,
                server_proof: [0; 32],
                wrapped_secret: [0; 32],
            }),
        },
        MessageCase {
            tag: MessageType::HeadsetOptics as u8,
            name: "HeadsetOptics",
            introduced_minor: OPTICS_MINOR,
            required_capability: CapabilityFlags::OPTICS_V1,
            message: Message::HeadsetOptics(HeadsetOpticsUpdate {
                sequence: Sequence::new(40),
                optics: HeadsetOptics {
                    ipd_meters: 0.063,
                    left_fov_rad: [-0.9, 0.85, 0.85, -0.9],
                    right_fov_rad: [-0.85, 0.9, 0.85, -0.9],
                },
            }),
        },
        MessageCase {
            tag: MessageType::HostTelemetry as u8,
            name: "HostTelemetry",
            introduced_minor: OVERLAY_EX_MINOR,
            required_capability: CapabilityFlags::OVERLAY_EX_V1,
            message: sample_host_telemetry(None, None, None),
        },
        MessageCase {
            tag: MessageType::MediaCommand as u8,
            name: "MediaCommand",
            introduced_minor: OVERLAY_EX_MINOR,
            required_capability: CapabilityFlags::OVERLAY_EX_V1,
            message: Message::MediaCommand(MediaCommand {
                sequence: Sequence::new(42),
                action: MediaAction::PlayPause,
                value: 0,
            }),
        },
        MessageCase {
            tag: MessageType::VrNotification as u8,
            name: "VrNotification",
            introduced_minor: OVERLAY_EX_MINOR,
            required_capability: CapabilityFlags::OVERLAY_EX_V1,
            message: Message::VrNotification(VrNotification {
                sequence: Sequence::new(43),
                id: 1,
                timeout_ms: 4_000,
                urgency: 1,
                app_name: "SnailXR",
                title: "Ready",
                body: "Connected",
            }),
        },
        MessageCase {
            tag: MessageType::ChatboxText as u8,
            name: "ChatboxText",
            introduced_minor: OVERLAY_EX_MINOR,
            required_capability: CapabilityFlags::OVERLAY_EX_V1,
            message: Message::ChatboxText(ChatboxText {
                sequence: Sequence::new(44),
                flags: 0,
                text: "hello",
            }),
        },
        MessageCase {
            tag: MessageType::DesktopLayerStatus as u8,
            name: "DesktopLayerStatus",
            introduced_minor: OVERLAY_EX_MINOR,
            required_capability: CapabilityFlags::OVERLAY_EX_V1,
            message: Message::DesktopLayerStatus(DesktopLayerStatus {
                sequence: Sequence::new(45),
                stream_id: 1,
                state: DesktopLayerState::Ready,
            }),
        },
        MessageCase {
            tag: MessageType::TrackingCommand as u8,
            name: "TrackingCommand",
            introduced_minor: TRACKING_MINOR,
            required_capability: CapabilityFlags::TRACKING_V1,
            message: Message::TrackingCommand(TrackingCommand {
                sequence: Sequence::new(46),
                request: TrackingRequest::Status,
            }),
        },
        MessageCase {
            tag: MessageType::TrackingStatus as u8,
            name: "TrackingStatus",
            introduced_minor: TRACKING_MINOR,
            required_capability: CapabilityFlags::TRACKING_V1,
            message: Message::TrackingStatus(TrackingStatus {
                sequence: Sequence::new(47),
                result: TrackingResult::Report,
                source: 0,
                link: SlimeLink::Disabled,
                paused: false,
                resetting: None,
                count: 0,
                trackers: [TrackerEntry::default(); MAX_TRACKING_ENTRIES],
            }),
        },
        MessageCase {
            tag: MessageType::BodyProportions as u8,
            name: "BodyProportions",
            introduced_minor: TRACKING_MINOR,
            required_capability: CapabilityFlags::TRACKING_V1,
            message: Message::BodyProportions(BodyProportions {
                sequence: Sequence::new(48),
                result: TrackingResult::Report,
                source: ProportionSource::Estimated,
                height_mm: 1_700,
                count: 0,
                parts: [ProportionEntry {
                    part: snail_protocol::BodyPart::Head,
                    mm: 0,
                    derived: false,
                }; MAX_PROPORTION_PARTS],
            }),
        },
        MessageCase {
            tag: MessageType::HandTracking as u8,
            name: "HandTracking",
            introduced_minor: HAND_TRACKING_MINOR,
            required_capability: CapabilityFlags::HAND_TRACKING_V1,
            message: Message::HandTracking(HandTrackingPacket {
                sequence: Sequence::new(49),
                pose_time: ts_headset,
                reference_space_generation: 1,
                hands: [None, None],
            }),
        },
        MessageCase {
            tag: MessageType::VideoNack as u8,
            name: "VideoNack",
            introduced_minor: FAST_NACK_MINOR,
            required_capability: CapabilityFlags::FAST_NACK_V1,
            message: Message::VideoNack(VideoNack {
                sequence: Sequence::new(50),
                stream_id: sid,
                frame_id: FrameId::new(4),
                count: 1,
                shard_indices: nack_indices,
            }),
        },
        MessageCase {
            tag: MessageType::BodyJoints as u8,
            name: "BodyJoints",
            introduced_minor: META_BODY_MINOR,
            required_capability: CapabilityFlags::META_BODY_V1,
            message: Message::BodyJoints(BodyJointsPacket {
                sequence: Sequence::new(51),
                pose_time: ts_headset,
                reference_space_generation: 1,
                active: true,
                paused: false,
                confidence: 90,
                skeleton_changed_count: 1,
                fidelity: BodyFidelity::High,
                calibration: BodyCalibration::Valid,
                joints: [BodyJoint::MISSING; META_BODY_JOINT_COUNT],
            }),
        },
        MessageCase {
            tag: MessageType::BodySkeleton as u8,
            name: "BodySkeleton",
            introduced_minor: META_BODY_MINOR,
            required_capability: CapabilityFlags::META_BODY_V1,
            message: Message::BodySkeleton(BodySkeleton {
                sequence: Sequence::new(52),
                skeleton_changed_count: 1,
                joints: [BodySkeletonJoint {
                    position: [0.0; 3],
                    orientation: PackedQuat::IDENTITY,
                }; META_BODY_JOINT_COUNT],
            }),
        },
        MessageCase {
            tag: MessageType::WorkspaceList as u8,
            name: "WorkspaceList",
            introduced_minor: WORKSPACES_MINOR,
            required_capability: CapabilityFlags::WORKSPACES_V1,
            message: Message::WorkspaceList(WorkspaceList {
                sequence: Sequence::new(53),
                count: 1,
                entries: workspaces,
            }),
        },
        MessageCase {
            tag: MessageType::GamepadState as u8,
            name: "GamepadState",
            introduced_minor: GAMEPAD_MINOR,
            required_capability: CapabilityFlags::GAMEPAD_V1,
            message: Message::GamepadState(GamepadState {
                sequence: Sequence::new(54),
                buttons: GAMEPAD_BTN_A | GAMEPAD_BTN_START | GAMEPAD_BTN_DPAD_UP,
                lt: 120,
                rt: 255,
                lx: -12_000,
                ly: 6_400,
                rx: 32_767,
                ry: -32_768,
            }),
        },
        MessageCase {
            tag: MessageType::GameList as u8,
            name: "GameList",
            introduced_minor: GAME_LAUNCHER_MINOR,
            required_capability: CapabilityFlags::GAME_LAUNCHER_V1,
            message: Message::GameList(GameList {
                sequence: Sequence::new(55),
                vr_active: true,
                count: 1,
                entries: [
                    GameEntry {
                        app_id: 438_100,
                        icon: 7,
                        minutes_ago: 11,
                        name: "VRChat",
                    },
                    GameEntry::default(),
                    GameEntry::default(),
                ],
            }),
        },
        MessageCase {
            tag: MessageType::GameIcon as u8,
            name: "GameIcon",
            introduced_minor: GAME_LAUNCHER_MINOR,
            required_capability: CapabilityFlags::GAME_LAUNCHER_V1,
            message: Message::GameIcon(GameIcon {
                sequence: Sequence::new(56),
                icon: 7,
                total_bytes: 3,
                offset: 0,
                data: &[1, 2, 3],
            }),
        },
        MessageCase {
            tag: MessageType::GameRequest as u8,
            name: "GameRequest",
            introduced_minor: GAME_LAUNCHER_MINOR,
            required_capability: CapabilityFlags::GAME_LAUNCHER_V1,
            message: Message::GameRequest(GameRequest {
                sequence: Sequence::new(57),
                action: GameAction::Launch(438_100),
            }),
        },
        MessageCase {
            tag: MessageType::GameLaunchStatus as u8,
            name: "GameLaunchStatus",
            introduced_minor: GAME_LAUNCHER_MINOR,
            required_capability: CapabilityFlags::GAME_LAUNCHER_V1,
            message: Message::GameLaunchStatus(GameLaunchStatus {
                sequence: Sequence::new(58),
                state: GameLaunchState::Opening(438_100),
            }),
        },
        MessageCase {
            tag: MessageType::TextInputState as u8,
            name: "TextInputState",
            introduced_minor: TEXT_INPUT_MINOR,
            required_capability: CapabilityFlags::TEXT_INPUT_V1,
            message: Message::TextInputState(TextInputState {
                sequence: Sequence::new(59),
                session_id: 1,
                flags: TEXT_INPUT_FLAG_OPEN,
                text: "hola",
            }),
        },
        MessageCase {
            tag: MessageType::TextInputEvent as u8,
            name: "TextInputEvent",
            introduced_minor: TEXT_INPUT_MINOR,
            required_capability: CapabilityFlags::TEXT_INPUT_V1,
            message: Message::TextInputEvent(TextInputEvent {
                sequence: Sequence::new(60),
                session_id: 1,
                action: TextInputAction::Insert,
                text: "a",
            }),
        },
        MessageCase {
            tag: MessageType::VideoNackMap as u8,
            name: "VideoNackMap",
            introduced_minor: REED_SOLOMON_FEC_MINOR,
            required_capability: CapabilityFlags::FAST_NACK_V2,
            message: Message::VideoNackMap(VideoNackMap {
                sequence: Sequence::new(61),
                stream_id: sid,
                frame_id: FrameId::new(4),
                first_shard: 2,
                map: &[0b101],
            }),
        },
    ]
}

#[test]
fn all_message_types_encode_decode_and_gate_across_v05_to_current() {
    let cases = canonical_message_cases();
    assert_eq!(
        cases.len(),
        MessageType::VideoNackMap as usize,
        "extend canonical_message_cases when adding a new MessageType"
    );
    let mut seen_tags = vec![false; cases.len() + 1];
    for case in &cases {
        assert!(
            (1..=cases.len()).contains(&(case.tag as usize)),
            "unexpected tag {} for {}",
            case.tag,
            case.name
        );
        assert!(
            !seen_tags[case.tag as usize],
            "duplicate tag {} for {}",
            case.tag, case.name
        );
        seen_tags[case.tag as usize] = true;
    }
    assert!(
        seen_tags[1..].iter().all(|seen| *seen),
        "every tag 1..={} must be covered",
        cases.len()
    );

    let all_caps = all_known_capabilities();
    let mut buf = vec![0_u8; 4_096];

    for case in &cases {
        for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
            let version = v(minor);
            let (session_id, message) = match case.message {
                Message::ClientHello(mut hello) => {
                    hello.version = version;
                    (SessionId::new(0), Message::ClientHello(hello))
                }
                Message::ServerHello(mut hello) => {
                    hello.accepted_version = version;
                    hello.session_id = SessionId::new(42);
                    (SessionId::new(42), Message::ServerHello(hello))
                }
                other => (SessionId::new(42), other),
            };
            let envelope = Envelope {
                version,
                session_id,
                message,
            };

            if minor < case.introduced_minor {
                assert!(
                    !message_permitted(version, all_caps, &case.message),
                    "{} must not be permitted in v0.{minor}",
                    case.name
                );
                assert!(
                    encode_message(&envelope, &mut buf).is_err(),
                    "{} must fail to encode in v0.{minor}",
                    case.name
                );
            } else {
                let len = encode_message(&envelope, &mut buf).unwrap_or_else(|err| {
                    panic!("{} failed to encode in v0.{minor}: {err:?}", case.name)
                });
                let decoded = decode_message(&buf[..len]).unwrap_or_else(|err| {
                    panic!("{} failed to decode in v0.{minor}: {err:?}", case.name)
                });
                assert_eq!(
                    decoded, envelope,
                    "{} did not round-trip identically in v0.{minor}",
                    case.name
                );

                if case.required_capability.bits() == 0 {
                    assert!(
                        message_permitted(version, CapabilityFlags::NONE, &case.message),
                        "{} should not require any capability in v0.{minor}",
                        case.name
                    );
                } else {
                    let without_req = CapabilityFlags::from_bits(
                        all_caps.bits() & !case.required_capability.bits(),
                    );
                    assert!(
                        !message_permitted(version, without_req, &case.message),
                        "{} must be rejected without {:?} in v0.{minor}",
                        case.name,
                        case.required_capability
                    );
                    assert!(
                        message_permitted(version, case.required_capability, &case.message),
                        "{} must be permitted with {:?} in v0.{minor}",
                        case.name,
                        case.required_capability
                    );
                }
            }
        }
    }
}

#[test]
fn special_message_variant_capability_gating_matrix() {
    let all_caps = all_known_capabilities();
    let sid = StreamId::new(1).unwrap();

    // AudioPacket::UplinkMic requires MIC_V1 (not AUDIO_V1).
    let mic = Message::AudioPacket(AudioPacket {
        sequence: Sequence::new(1),
        stream_id: sid,
        direction: AudioDirection::UplinkMic,
        codec: AudioCodecId::PcmS16Le,
        channels: 1,
        sample_rate_hz: 48_000,
        frame_samples: 80,
        payload: &AUDIO_BYTES[..160],
    });
    for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
        assert_eq!(
            message_permitted(v(minor), CapabilityFlags::MIC_V1, &mic),
            minor >= AUDIO_MINOR
        );
        assert!(!message_permitted(
            v(minor),
            CapabilityFlags::AUDIO_V1,
            &mic
        ));
    }

    // BodyCommand::ResetCalibration requires META_BODY_V1 (v0.23), not just BODY_V1 (v0.16).
    let reset_cal = Message::BodyCommand(BodyCommand {
        sequence: Sequence::new(2),
        request: BodyRequest::ResetCalibration,
    });
    for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
        assert_eq!(
            message_permitted(v(minor), CapabilityFlags::META_BODY_V1, &reset_cal),
            minor >= META_BODY_MINOR
        );
        assert!(!message_permitted(
            v(minor),
            CapabilityFlags::BODY_V1,
            &reset_cal
        ));
    }

    // Desktop StreamStart requires DESKTOP_V1 (v0.7).
    let desktop_start = sample_stream_start(
        CodecId::AVC,
        StreamContent::Desktop { source_id: 1 },
        None,
        ColorDepth::Bit8,
    );
    for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
        assert_eq!(
            message_permitted(v(minor), CapabilityFlags::DESKTOP_V1, &desktop_start),
            minor >= SETTINGS_DESKTOP_MINOR
        );
        assert!(!message_permitted(
            v(minor),
            CapabilityFlags::from_bits(all_caps.bits() & !CapabilityFlags::DESKTOP_V1.bits()),
            &desktop_start
        ));
    }
}

#[test]
fn all_capability_flags_gate_cleanly_across_v05_to_current() {
    let mut union_bits = 0_u64;
    for (index, (flag, since)) in CAPABILITY_TABLE.iter().enumerate() {
        assert_eq!(
            flag.bits().count_ones(),
            1,
            "entry {index} must be a single capability bit"
        );
        assert_eq!(
            union_bits & flag.bits(),
            0,
            "duplicate capability bit at entry {index}"
        );
        union_bits |= flag.bits();

        for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
            let expected = minor >= *since;
            assert_eq!(
                capability_negotiated(v(minor), *flag, *flag),
                expected,
                "capability {flag:?} at v0.{minor} (introduced v0.{since})"
            );
            assert!(
                !capability_negotiated(v(minor), CapabilityFlags::NONE, *flag),
                "capability {flag:?} must not pass when not negotiated at v0.{minor}"
            );
        }
    }

    // All 33 contiguous bits 0..33 must be covered, and any unknown bit (>= 33) must be rejected.
    assert_eq!(union_bits, (1_u64 << CAPABILITY_TABLE.len()) - 1);
    for bit in CAPABILITY_TABLE.len()..64 {
        let unknown = CapabilityFlags::from_bits(1_u64 << bit);
        assert!(
            !capability_negotiated(v(PROTOCOL_MINOR), unknown, unknown),
            "unknown capability bit {bit} must never count as negotiated"
        );
    }
}

#[test]
fn client_server_handshake_wire_matrix_v05_to_current() {
    let mut buf = [0_u8; 512];
    let mut pairs = 0_usize;

    for client_minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
        for server_minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
            let negotiated = if server_minor == OLDEST_NEGOTIATED_MINOR {
                // Exact pre-RFC-0006 v0.5 server: client walks down until 0.5 matches.
                let mut proposal = v(client_minor);
                loop {
                    if proposal.minor == OLDEST_NEGOTIATED_MINOR {
                        break proposal;
                    }
                    proposal = next_older_proposal(proposal).expect("must reach v0.5");
                }
            } else {
                negotiate_version_within(v(client_minor), OLDEST_NEGOTIATED_MINOR, server_minor)
                    .expect("in-window server must negotiate")
            };

            assert_eq!(negotiated, v(client_minor.min(server_minor)));
            assert!(accepts_negotiated_version(v(client_minor), negotiated));

            // Wire-encode ClientHello at client's proposal (or retried v0.5) and decode it.
            let hello_version = if server_minor == OLDEST_NEGOTIATED_MINOR {
                negotiated
            } else {
                v(client_minor)
            };
            let client_caps = sample_capabilities(client_minor);
            let client_hello = Envelope {
                version: hello_version,
                session_id: SessionId::new(0),
                message: Message::ClientHello(ClientHello {
                    sequence: Sequence::new(1),
                    version: hello_version,
                    client_name: "quest-matrix",
                    capabilities: client_caps,
                }),
            };
            let n = encode_message(&client_hello, &mut buf).unwrap();
            let decoded_ch = decode_message(&buf[..n]).unwrap();
            assert_eq!(decoded_ch, client_hello);

            // Wire-encode ServerHello in the negotiated minor and decode it.
            let server_caps = sample_capabilities(server_minor);
            let server_hello = Envelope {
                version: negotiated,
                session_id: SessionId::new(100 + pairs as u128),
                message: Message::ServerHello(ServerHello {
                    sequence: Sequence::new(1),
                    accepted_version: negotiated,
                    session_id: SessionId::new(100 + pairs as u128),
                    capabilities: server_caps,
                }),
            };
            let n = encode_message(&server_hello, &mut buf).unwrap();
            let decoded_sh = decode_message(&buf[..n]).unwrap();
            assert_eq!(decoded_sh, server_hello);

            // Intersection of capabilities must match negotiated minor cleanly.
            let common = client_caps.features.intersection(server_caps.features);
            for (flag, since) in CAPABILITY_TABLE {
                assert_eq!(
                    capability_negotiated(negotiated, common, flag),
                    negotiated.minor >= since,
                    "client 0.{client_minor} × server 0.{server_minor} flag {flag:?}"
                );
            }

            pairs += 1;
        }
    }

    let expected = usize::from(PROTOCOL_MINOR - OLDEST_NEGOTIATED_MINOR + 1).pow(2);
    assert_eq!(pairs, expected);
}

#[test]
fn version_gated_suffix_fields_matrix() {
    let mut buf = [0_u8; 512];
    let fov = FoveationParams {
        center_left: [0.5, 0.5],
        center_right: [0.5, 0.5],
        edge_ratio: [0.5, 0.5],
    };

    for minor in OLDEST_NEGOTIATED_MINOR..=PROTOCOL_MINOR {
        let ver = v(minor);

        // 1. StreamStart::content (Desktop) requires v0.7+.
        let desktop_env = Envelope {
            version: ver,
            session_id: SessionId::new(1),
            message: sample_stream_start(
                CodecId::AVC,
                StreamContent::Desktop { source_id: 2 },
                None,
                ColorDepth::Bit8,
            ),
        };
        if minor < SETTINGS_DESKTOP_MINOR {
            assert!(encode_message(&desktop_env, &mut buf).is_err());
        } else {
            let n = encode_message(&desktop_env, &mut buf).unwrap();
            assert_eq!(decode_message(&buf[..n]).unwrap(), desktop_env);
        }

        // 2. StreamStart::foveation requires v0.20+.
        let fov_env = Envelope {
            version: ver,
            session_id: SessionId::new(1),
            message: sample_stream_start(
                CodecId::HEVC,
                StreamContent::Immersive,
                Some(fov),
                ColorDepth::Bit8,
            ),
        };
        if minor < FOVEATION_MINOR {
            assert!(encode_message(&fov_env, &mut buf).is_err());
        } else {
            let n = encode_message(&fov_env, &mut buf).unwrap();
            assert_eq!(decode_message(&buf[..n]).unwrap(), fov_env);
        }

        // 3. StreamStart::color_depth == Bit10 requires v0.25+ and HEVC/AV1 (never AVC).
        for (codec, cap) in [
            (CodecId::HEVC, CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1),
            (CodecId::AV1, CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1),
        ] {
            let msg = sample_stream_start(codec, StreamContent::Immersive, None, ColorDepth::Bit10);
            let env = Envelope {
                version: ver,
                session_id: SessionId::new(1),
                message: msg,
            };
            assert_eq!(
                ten_bit_negotiated_for_codec(ver, cap, codec),
                minor >= TEN_BIT_MINOR
            );
            assert_eq!(message_permitted(ver, cap, &msg), minor >= TEN_BIT_MINOR);
            if minor < TEN_BIT_MINOR {
                assert!(encode_message(&env, &mut buf).is_err());
            } else {
                let n = encode_message(&env, &mut buf).unwrap();
                assert_eq!(decode_message(&buf[..n]).unwrap(), env);
            }
        }
        assert!(!ten_bit_negotiated_for_codec(
            ver,
            all_known_capabilities(),
            CodecId::AVC
        ));

        // 4. DesktopLayerStream with CodecId::AV1 wire round-trip at v0.10+
        // (server-side gating uses DESKTOP_LAYER_AV1_MINOR = v0.25).
        assert_eq!(DESKTOP_LAYER_AV1_MINOR, TEN_BIT_MINOR);
        if minor >= DESKTOP_LAYER_MINOR {
            let av1_layer = Envelope {
                version: ver,
                session_id: SessionId::new(1),
                message: Message::DesktopLayerStream(DesktopLayerStream {
                    sequence: Sequence::new(1),
                    stream: Some(DesktopLayerConfig {
                        stream_id: StreamId::new(1).unwrap(),
                        config_revision: 1,
                        initial_frame_id: FrameId::new(1),
                        codec: CodecId::AV1,
                        width: 1920,
                        height: 1080,
                        source_id: 1,
                    }),
                }),
            };
            let n = encode_message(&av1_layer, &mut buf).unwrap();
            assert_eq!(decode_message(&buf[..n]).unwrap(), av1_layer);
        }

        // 5. TrackingPacket with PoseFlags::USER_ABSENT requires v0.19+.
        let absent_tracking = Envelope {
            version: ver,
            session_id: SessionId::new(1),
            message: Message::Tracking(TrackingPacket {
                sequence: Sequence::new(1),
                observed_time: TimestampNs::new(ClockDomain::Headset, 1_000),
                pose_time: TimestampNs::new(ClockDomain::Headset, 1_000),
                target_display_time: TimestampNs::new(ClockDomain::Headset, 2_000),
                reference_space_generation: Some(1),
                head: sample_tracked_pose(PoseFlags::USER_ABSENT),
                controllers: [None, None],
            }),
        };
        if minor < USER_PRESENCE_MINOR {
            assert!(encode_message(&absent_tracking, &mut buf).is_err());
        } else {
            let n = encode_message(&absent_tracking, &mut buf).unwrap();
            assert_eq!(decode_message(&buf[..n]).unwrap(), absent_tracking);
        }

        // 6. ClientTelemetry battery suffix requires v0.24+ (fails closed on < v0.24).
        let battery_env = Envelope {
            version: ver,
            session_id: SessionId::new(1),
            message: sample_client_telemetry(Some(88), true),
        };
        if minor < PERF_TELEMETRY_MINOR {
            assert!(encode_message(&battery_env, &mut buf).is_err());
        } else {
            let n = encode_message(&battery_env, &mut buf).unwrap();
            assert_eq!(decode_message(&buf[..n]).unwrap(), battery_env);
        }

        // 7. HostTelemetry extended perf suffix requires v0.24+ (fails closed on v0.15..=v0.23).
        if minor >= OVERLAY_EX_MINOR {
            let perf_env = Envelope {
                version: ver,
                session_id: SessionId::new(1),
                message: sample_host_telemetry(Some(42), Some(31), Some(95_000)),
            };
            if minor < PERF_TELEMETRY_MINOR {
                assert!(encode_message(&perf_env, &mut buf).is_err());
            } else {
                let n = encode_message(&perf_env, &mut buf).unwrap();
                assert_eq!(decode_message(&buf[..n]).unwrap(), perf_env);
            }
        }
    }
}
