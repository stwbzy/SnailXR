//! Stable envelope constants and message tags through v0.19.

use crate::messages::Message;
use crate::types::CapabilityFlags;

/// Literal bytes at the start of every SnailXR message.
pub const PROTOCOL_MAGIC: [u8; 4] = *b"SNXR";

/// Current structurally incompatible protocol generation.
pub const PROTOCOL_MAJOR: u16 = 0;

/// Current backwards-compatible protocol revision.
pub const PROTOCOL_MINOR: u16 = 34;

/// Oldest minor revision understood by this implementation.
pub const MIN_PROTOCOL_MINOR: u16 = 1;

/// Oldest minor revision that SnailXR applications negotiate for a live session.
///
/// `v0.5` is the oldest revision shipped by both Quest APKs and PC servers that
/// carry [`crate::VideoShardPacket`]. The codec still decodes older minors for
/// tools and fixtures, but [`crate::negotiate_version`] never selects them.
pub const OLDEST_NEGOTIATED_MINOR: u16 = 5;

/// First minor revision whose XOR parity groups are defined as interleaved.
pub const INTERLEAVED_FEC_MINOR: u16 = 6;

/// First minor with settings, desktop source, pointer and pairing messages,
/// and with [`crate::StreamContent`] appended to `StreamStart` (RFC-0006).
pub const SETTINGS_DESKTOP_MINOR: u16 = 7;

/// First minor with the synchronous spacewarp messages `MotionFieldChunk`
/// and `SswTelemetry` (RFC-0007).
pub const SSW_MINOR: u16 = 8;

/// First minor with bidirectional `AudioPacket` datagrams (`AUDIO_V1`,
/// `MIC_V1`, RFC-0008).
pub const AUDIO_MINOR: u16 = 9;

/// First minor with the native desktop layer stream `DesktopLayerStream`
/// (`DESKTOP_LAYER_V1`).
pub const DESKTOP_LAYER_MINOR: u16 = 10;

/// First minor with virtual keyboard `KeyEvent` messages (`KEYBOARD_V1`, RFC-0009).
pub const KEYBOARD_MINOR: u16 = 11;

/// First minor with the clip replay buffer and OBS mirror messages
/// (`STREAMERS_V1`, RFC-0010).
pub const STREAMERS_MINOR: u16 = 12;

/// First minor with the synthetic space drag button bits (`SPACE_DRAG_V1`).
/// No new messages: the bits ride in `ControllerState.buttons`.
pub const SPACE_DRAG_MINOR: u16 = 13;

/// First minor with live headset optics (`HeadsetOptics`, `OPTICS_V1`).
pub const OPTICS_MINOR: u16 = 14;

/// First minor with extended overlay telemetry, MPRIS media controls,
/// VR toast notifications, VRChat chatbox OSC text, and desktop layer fallback
/// reporting (`OVERLAY_EX_V1`).
pub const OVERLAY_EX_MINOR: u16 = 15;

/// First minor with the estimated body tracking messages `BodyCommand` and
/// `BodyStatus` (`BODY_V1`).
pub const BODY_MINOR: u16 = 16;

/// First minor with the tracking control messages `TrackingCommand`,
/// `TrackingStatus` and `BodyProportions` and settings 38–39
/// (`TRACKING_V1`).
pub const TRACKING_MINOR: u16 = 17;

/// First minor with `HandTracking` (`HAND_TRACKING_V1`) and setting 43.
pub const HAND_TRACKING_MINOR: u16 = 18;

/// First minor with headset user-presence / `PoseFlags::USER_ABSENT` and
/// `CapabilityFlags::USER_PRESENCE_V1`.
pub const USER_PRESENCE_MINOR: u16 = 19;

/// First minor with foveated encoding (`FOVEATED_ENCODING_V1`): the curve
/// suffix of `StreamStart` and setting 44.
pub const FOVEATION_MINOR: u16 = 20;

/// First minor with `VideoNack` (`FAST_NACK_V1`).
pub const FAST_NACK_MINOR: u16 = 21;
/// First minor with `WIRED_TCP_V1`; it adds no message.
pub const WIRED_TCP_MINOR: u16 = 22;

/// First minor with Meta body tracking (`META_BODY_V1`): `BodyJoints`,
/// `BodySkeleton`, value 4 of setting 38, settings 45 and 46,
/// `BodyRequest::ResetCalibration` and `TrackerHealth::Held`.
pub const META_BODY_MINOR: u16 = 23;

/// First minor with extended performance telemetry suffixes on
/// `ClientTelemetry` (headset battery % / charging) and `HostTelemetry`
/// (PC render/encode ms and measured live bitrate).
pub const PERF_TELEMETRY_MINOR: u16 = 24;

/// First minor with optional 10-bit video encoding/decoding negotiation
/// (`COLOR_DEPTH_10BIT_HEVC_V1`, `COLOR_DEPTH_10BIT_AV1_V1`, and the
/// `color_depth` suffix on `StreamStart`).
pub const TEN_BIT_MINOR: u16 = 25;

/// First minor where `DesktopLayerStream` accepts `CodecId::AV1` (shipped in
/// v0.2.0 alongside `TEN_BIT_MINOR`). Older clients (`<= v0.24`) reject
/// `CodecId::AV1` in `DesktopLayerStream` with `DecodeError::InvalidField`
/// and close the control stream.
pub const DESKTOP_LAYER_AV1_MINOR: u16 = TEN_BIT_MINOR;

/// First minor with `WorkspaceList` (`WORKSPACES_V1`).
pub const WORKSPACES_MINOR: u16 = 26;

/// First minor with `GamepadState` (`GAMEPAD_V1`).
pub const GAMEPAD_MINOR: u16 = 27;

/// First minor where a motion field may carry depth
/// ([`crate::MotionFieldFlags::HAS_DEPTH`], `SSW_DEPTH_V1`).
pub const SSW_DEPTH_MINOR: u16 = 28;

/// First minor where a motion field with depth may carry hands
/// ([`crate::MotionFieldFlags::HAS_HANDS`], `SSW_HANDS_V1`).
pub const SSW_HANDS_MINOR: u16 = 29;

/// First minor where a motion field with hands may carry panels
/// ([`crate::MotionFieldFlags::HAS_PANELS`], `SSW_PANELS_V1`).
pub const SSW_PANELS_MINOR: u16 = 31;

/// First minor with the VR game launcher (`GAME_LAUNCHER_V1`).
pub const GAME_LAUNCHER_MINOR: u16 = 30;

/// First minor with authenticated transport encryption (`TRANSPORT_AEAD_V1`, ADR-0015).
pub const TRANSPORT_AEAD_MINOR: u16 = 31;

/// First minor where `ClientTelemetry` ends with the wait of a decoded frame
/// and the time from its choice to the display.
pub const PRESENT_TELEMETRY_MINOR: u16 = 31;

/// First minor with bidirectional in-VR text input (`TextInputState`, `TextInputEvent`, `TEXT_INPUT_V1`).
pub const TEXT_INPUT_MINOR: u16 = 32;

/// First minor with Reed-Solomon parity (`REED_SOLOMON_VIDEO_FEC`, [`crate::fec_rs`])
/// and with `VideoNackMap` (`FAST_NACK_V2`).
pub const REED_SOLOMON_FEC_MINOR: u16 = 33;

/// First minor where a frame may predict from the last one the headset has
/// ([`crate::FrameFlags::RECOVERY`], `FRAME_RECOVERY_V1`).
pub const FRAME_RECOVERY_MINOR: u16 = 34;

/// Fixed bytes of [`crate::VideoNack`] before its shard indices.
pub(crate) const VIDEO_NACK_HEADER_LEN: usize = 17;

/// Exact encoded size of the common envelope.
pub const HEADER_LEN: usize = 32;

/// Maximum UTF-8 client name size in bytes.
pub const MAX_CLIENT_NAME_BYTES: usize = 64;

/// Maximum payload for a control, heartbeat, or clock-sync message.
pub const MAX_CONTROL_PAYLOAD_BYTES: usize = 512;

/// Maximum payload for one tracking snapshot.
pub const MAX_TRACKING_PAYLOAD_BYTES: usize = 256;

/// Maximum encoded-video bytes carried by one packet.
///
/// This experimental v0.1 value avoids assuming an Ethernet MTU and can be
/// changed only with a protocol compatibility and packet-size review.
pub const MAX_VIDEO_DATA_BYTES: usize = 1_200;

/// Maximum complete encoded frame size accepted by the v0.1 parser.
pub const MAX_ENCODED_FRAME_BYTES: u32 = 16 * 1024 * 1024;

/// Maximum number of fragments declared for one frame.
pub const MAX_VIDEO_PACKETS_PER_FRAME: u16 = 16_384;

/// Fixed v0.1 video metadata plus the maximum encoded-video fragment.
pub const MAX_VIDEO_PAYLOAD_BYTES: usize = 1_319;

/// Exact serialized byte length of [`crate::FrameMetadata`].
pub const FRAME_METADATA_LEN: usize = 97;

/// Conservative IPv4 LAN UDP application datagram size (below `1472 B` Ethernet payload limit).
pub const LAN_DATAGRAM_BYTES: usize = 1_420;

/// Fixed `v0.5` payload header bytes in one [`crate::VideoShardPacket`].
pub const VIDEO_SHARD_FIXED_PAYLOAD_LEN: usize = 46;

/// Maximum encoded/parity shard payload carried in one `1420 B` LAN [`crate::VideoShardPacket`].
pub const MAX_VIDEO_SHARD_BYTES: usize =
    LAN_DATAGRAM_BYTES - HEADER_LEN - VIDEO_SHARD_FIXED_PAYLOAD_LEN;

/// Maximum payload length for [`MessageType::VideoShard`] after [`HEADER_LEN`].
pub const MAX_VIDEO_SHARD_PAYLOAD_BYTES: usize =
    VIDEO_SHARD_FIXED_PAYLOAD_LEN + MAX_VIDEO_SHARD_BYTES;

/// Maximum shard count (data + parity) permitted for one frame.
pub const MAX_VIDEO_SHARDS_PER_FRAME: u16 = 16_384;

/// Maximum settings in one [`crate::SettingsSnapshot`].
pub const MAX_SNAPSHOT_SETTINGS: usize = 64;

/// Maximum changes in one [`crate::SettingsUpdate`] (and results in its answer).
pub const MAX_UPDATE_SETTINGS: usize = 16;

/// Maximum sources in one [`crate::SourceList`].
pub const MAX_SOURCES: usize = 32;

/// Maximum UTF-8 source name size in bytes.
pub const MAX_SOURCE_NAME_BYTES: usize = 64;

pub(crate) const SETTING_ENTRY_LEN: usize = 2 + 1 + 4;
pub(crate) const SETTING_DESCRIPTOR_LEN: usize = 2 + 1 + 1 + 4 * 4;
pub(crate) const SETTING_RESULT_LEN: usize = 2 + 1 + 1;
pub(crate) const SOURCE_FIXED_LEN: usize = 4 + 1 + 4 + 4 + 4 + 1;

/// Maximum payload length for [`MessageType::SettingsSnapshot`].
pub const MAX_SETTINGS_SNAPSHOT_PAYLOAD_BYTES: usize =
    4 + 4 + 1 + MAX_SNAPSHOT_SETTINGS * SETTING_DESCRIPTOR_LEN;

/// Maximum payload length for [`MessageType::SourceList`].
pub const MAX_SOURCE_LIST_PAYLOAD_BYTES: usize =
    4 + 1 + MAX_SOURCES * (SOURCE_FIXED_LEN + MAX_SOURCE_NAME_BYTES);

/// Largest complete message sent on the reliable control stream, envelope
/// included. A v0.7 endpoint that negotiates `SETTINGS_V1` or `DESKTOP_V1`
/// must accept control frames of this size.
pub const MAX_RELIABLE_MESSAGE_BYTES: usize = HEADER_LEN + MAX_SOURCE_LIST_PAYLOAD_BYTES;

/// Fixed header bytes of one [`crate::MotionFieldChunk`] before its payload slice.
pub const MOTION_FIELD_CHUNK_HEADER_LEN: usize = 36;

/// Compressed motion-field bytes carried by every chunk except the last one,
/// so that a complete chunk fills one `1420 B` LAN datagram.
pub const MOTION_CHUNK_BYTES: usize =
    LAN_DATAGRAM_BYTES - HEADER_LEN - MOTION_FIELD_CHUNK_HEADER_LEN;

/// Maximum chunks of one motion field.
pub const MAX_MOTION_CHUNKS: u8 = 48;

/// Maximum blocks per eye in either grid dimension.
pub const MAX_MOTION_GRID: u8 = 160;

/// Largest decompressed motion field: `2B + ceil(B / 4)` bytes for
/// `B = eyes * grid_w * grid_h` blocks.
pub const MAX_MOTION_FIELD_DECODED: usize = 65_536;

/// Shortest `source_interval_ns` of a motion field (1 ms).
pub const MIN_MOTION_SOURCE_INTERVAL_NS: u32 = 1_000_000;

/// Longest `source_interval_ns` of a motion field (250 ms). A saturated GPU
/// spends more than 100 ms on some frames, when synthesis matters most.
pub const MAX_MOTION_SOURCE_INTERVAL_NS: u32 = 250_000_000;

/// How long after its `target_display_time` a new game frame may still be sent
/// (300 ms). A game that falls behind misses that time with every frame, and a
/// late frame is still newer than the one on screen.
pub const MAX_LATE_FRAME_SEND_NS: u64 = 300_000_000;

/// How long after its `target_display_time` the headset still decodes and shows
/// a frame newer than the one on screen: the above plus the trip.
pub const MAX_LATE_FRAME_SHOW_NS: u64 = 400_000_000;

/// Maximum payload length for [`MessageType::MotionFieldChunk`] after [`HEADER_LEN`].
pub const MAX_MOTION_FIELD_CHUNK_PAYLOAD_BYTES: usize =
    MOTION_FIELD_CHUNK_HEADER_LEN + MOTION_CHUNK_BYTES;

/// Exact payload length of [`crate::SswTelemetry`].
pub const SSW_TELEMETRY_LEN: usize = 12 * 4;

/// Fixed header bytes of one [`crate::AudioPacket`] before its PCM payload slice.
pub const AUDIO_PACKET_HEADER_LEN: usize = 16;

/// Maximum PCM bytes carried by one [`crate::AudioPacket`] (`340 * 2 * 2 = 1360`).
pub const MAX_AUDIO_PAYLOAD_BYTES: usize = (crate::audio::MAX_AUDIO_FRAME_SAMPLES as usize) * 2 * 2;

/// Maximum payload length for [`MessageType::AudioPacket`] after [`HEADER_LEN`].
pub const MAX_AUDIO_PACKET_PAYLOAD_BYTES: usize = AUDIO_PACKET_HEADER_LEN + MAX_AUDIO_PAYLOAD_BYTES;

/// Exact payload length of [`crate::DesktopOverlay`].
pub const DESKTOP_OVERLAY_LEN: usize = 4 + 4 + 1 + 3 * 4 + 4 * 4 + 2 * 4;

/// Exact payload length of [`crate::DesktopLayerStream`].
pub const DESKTOP_LAYER_STREAM_LEN: usize = 4 + 4 + 4 + 8 + 1 + 1 + 2 + 2 + 4;

/// Exact payload length of [`crate::KeyEvent`] (`sequence u32`, `key u16`, `pressed u8`).
pub const KEY_EVENT_LEN: usize = 4 + 2 + 1;

/// Highest Linux evdev `KEY_*` code accepted on the wire (`KEY_MAX = 0x2ff`).
pub const MAX_KEY_CODE: u16 = 0x2ff;

/// Exact payload length of [`crate::ClipCommand`] (`sequence u32`, `action u8`,
/// three reserved zero bytes).
pub const CLIP_COMMAND_LEN: usize = 4 + 1 + 3;

/// Exact payload length of [`crate::StreamersStatus`].
pub const STREAMERS_STATUS_LEN: usize = 4 + 1 + 1 + 1 + 1 + 4 + 4 + 4 + 2 + 2;

/// Exact payload length of [`crate::HeadsetOpticsUpdate`] (`sequence u32`, `ipd_meters f32`,
/// `left_fov_rad [f32; 4]`, `right_fov_rad [f32; 4]`).
pub const HEADSET_OPTICS_LEN: usize = 4 + 4 + 16 + 16;

/// Maximum UTF-8 media title bytes in [`crate::HostTelemetry`].
pub const MAX_MEDIA_TITLE_BYTES: usize = 80;
/// Maximum UTF-8 media artist bytes in [`crate::HostTelemetry`].
pub const MAX_MEDIA_ARTIST_BYTES: usize = 64;
/// Maximum UTF-8 media app bytes in [`crate::HostTelemetry`].
pub const MAX_MEDIA_APP_BYTES: usize = 32;
/// Maximum UTF-8 notification app name bytes in [`crate::VrNotification`].
pub const MAX_NOTIFY_APP_BYTES: usize = 32;
/// Maximum UTF-8 notification title bytes in [`crate::VrNotification`].
pub const MAX_NOTIFY_TITLE_BYTES: usize = 96;
/// Maximum UTF-8 notification body bytes in [`crate::VrNotification`].
pub const MAX_NOTIFY_BODY_BYTES: usize = 220;
/// Maximum UTF-8 VRChat chatbox text bytes in [`crate::ChatboxText`].
pub const MAX_CHATBOX_BYTES: usize = 144;
/// Exact payload length of [`crate::MediaCommand`] (`sequence u32`, `action u8`, `value u8`).
pub const MEDIA_COMMAND_LEN: usize = 4 + 1 + 1;
/// Exact payload length of [`crate::DesktopLayerStatus`] (`sequence u32`, `stream_id u32`, `state u8`).
pub const DESKTOP_LAYER_STATUS_LEN: usize = 4 + 4 + 1;

/// Exact payload length of [`crate::BodyCommand`].
pub const BODY_COMMAND_LEN: usize = 4 + 1 + 3;

/// Exact payload length of [`crate::BodyStatus`].
pub const BODY_STATUS_LEN: usize = 4 + 1 + 1 + 1 + 1 + 1 + 1 + 2;

/// Exact payload length of [`crate::TrackingCommand`].
pub const TRACKING_COMMAND_LEN: usize = 4 + 1 + 1 + 1 + 1 + 2 + 2;

/// Fixed part of [`crate::TrackingStatus`]; each tracker adds
/// [`TRACKER_ENTRY_LEN`].
pub const TRACKING_STATUS_HEADER_LEN: usize = 4 + 1 + 1 + 1 + 1 + 1 + 1 + 1 + 1;

/// One tracker of a [`crate::TrackingStatus`].
pub const TRACKER_ENTRY_LEN: usize = 1 + 1 + 1 + 1 + 2;

/// Fixed part of [`crate::BodyProportions`]; each part adds
/// [`PROPORTION_ENTRY_LEN`].
pub const BODY_PROPORTIONS_HEADER_LEN: usize = 4 + 1 + 1 + 2 + 1 + 3;

/// One part of a [`crate::BodyProportions`].
pub const PROPORTION_ENTRY_LEN: usize = 1 + 1 + 2;

/// Number of OpenXR joints per hand in [`crate::HandTrackingPacket`].
pub const HAND_JOINT_COUNT: usize = snail_core::HAND_JOINT_COUNT;

/// Fixed header bytes of [`crate::HandTrackingPacket`] (`sequence`, `pose_time`,
/// `reference_space_generation`, `hand_mask`).
pub const HAND_TRACKING_HEADER_LEN: usize = 4 + 9 + 4 + 1;

/// Serialized byte length of one [`snail_core::HandTrackingHand`] on the wire.
pub const HAND_STATE_WIRE_LEN: usize = 1 + 4 + 12 + 16 + 4 + HAND_JOINT_COUNT * (3 * 2 + 4 * 2);

/// Maximum payload length for [`MessageType::HandTracking`] after [`HEADER_LEN`].
pub const MAX_HAND_TRACKING_PAYLOAD_BYTES: usize =
    HAND_TRACKING_HEADER_LEN + 2 * HAND_STATE_WIRE_LEN;

/// Fixed header bytes of [`crate::BodyJointsPacket`] (`sequence`,
/// `pose_time`, `reference_space_generation`, flags, confidence,
/// `skeleton_changed_count`, fidelity, calibration).
pub const BODY_JOINTS_HEADER_LEN: usize = 4 + 9 + 4 + 1 + 1 + 4 + 1 + 1;

/// One [`crate::BodyJoint`]: position, packed orientation, flags.
pub const BODY_JOINT_WIRE_LEN: usize = 12 + 4 + 1;

/// Exact payload length of [`crate::BodyJointsPacket`].
pub const BODY_JOINTS_LEN: usize =
    BODY_JOINTS_HEADER_LEN + crate::meta_body::META_BODY_JOINT_COUNT * BODY_JOINT_WIRE_LEN;

/// Exact payload length of [`crate::BodySkeleton`].
pub const BODY_SKELETON_LEN: usize = 4 + 4 + crate::meta_body::META_BODY_JOINT_COUNT * (12 + 4);

pub(crate) const FLAG_REQUIRES_NEWER_MINOR: u8 = 1 << 0;
pub(crate) const KNOWN_HEADER_FLAGS: u8 = FLAG_REQUIRES_NEWER_MINOR;

/// Stable wire discriminants through v0.14.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum MessageType {
    /// [`crate::ClientHello`]
    ClientHello = 1,
    /// [`crate::ServerHello`]
    ServerHello = 2,
    /// [`crate::Heartbeat`]
    Heartbeat = 3,
    /// [`crate::ClockSyncRequest`]
    ClockSyncRequest = 4,
    /// [`crate::ClockSyncResponse`]
    ClockSyncResponse = 5,
    /// [`crate::TrackingPacket`]
    Tracking = 6,
    /// [`crate::Disconnect`]
    Disconnect = 7,
    /// [`crate::StreamStart`]
    StreamStart = 8,
    /// [`crate::StreamReady`]
    StreamReady = 9,
    /// [`crate::VideoPacket`]
    Video = 10,
    /// [`crate::KeyframeRequest`]
    KeyframeRequest = 11,
    /// [`crate::StreamStop`]
    StreamStop = 12,
    /// [`crate::ClockSyncComplete`]
    ClockSyncComplete = 13,
    /// [`crate::VideoFeedback`]
    VideoFeedback = 14,
    /// [`crate::HapticFeedback`]
    HapticFeedback = 15,
    /// [`crate::ClientTelemetry`]
    ClientTelemetry = 16,
    /// [`crate::VideoShardPacket`]
    VideoShard = 17,
    /// [`crate::SettingsQuery`]
    SettingsQuery = 18,
    /// [`crate::SettingsSnapshot`]
    SettingsSnapshot = 19,
    /// [`crate::SettingsUpdate`]
    SettingsUpdate = 20,
    /// [`crate::SettingsResult`]
    SettingsResult = 21,
    /// [`crate::SourceList`]
    SourceList = 22,
    /// [`crate::SourceSelect`]
    SourceSelect = 23,
    /// [`crate::PointerMotion`]
    PointerMotion = 24,
    /// [`crate::PointerButton`]
    PointerButton = 25,
    /// [`crate::PointerScroll`]
    PointerScroll = 26,
    /// [`crate::PairingChallenge`]
    PairingChallenge = 27,
    /// [`crate::PairingResponse`]
    PairingResponse = 28,
    /// [`crate::MotionFieldChunk`]
    MotionFieldChunk = 29,
    /// [`crate::SswTelemetry`]
    SswTelemetry = 30,
    /// [`crate::AudioPacket`]
    AudioPacket = 31,
    /// [`crate::DesktopOverlay`]
    DesktopOverlay = 32,
    /// [`crate::DesktopLayerStream`]
    DesktopLayerStream = 33,
    /// [`crate::KeyEvent`]
    KeyEvent = 34,
    /// [`crate::BodyCommand`]
    BodyCommand = 35,
    /// [`crate::BodyStatus`]
    BodyStatus = 36,
    /// [`crate::ClipCommand`]
    ClipCommand = 37,
    /// [`crate::StreamersStatus`]
    StreamersStatus = 38,
    /// [`crate::PairingResult`]
    PairingResult = 39,
    /// [`crate::HeadsetOpticsUpdate`]
    HeadsetOptics = 40,
    /// [`crate::HostTelemetry`]
    HostTelemetry = 41,
    /// [`crate::MediaCommand`]
    MediaCommand = 42,
    /// [`crate::VrNotification`]
    VrNotification = 43,
    /// [`crate::ChatboxText`]
    ChatboxText = 44,
    /// [`crate::DesktopLayerStatus`]
    DesktopLayerStatus = 45,
    /// [`crate::TrackingCommand`]
    TrackingCommand = 46,
    /// [`crate::TrackingStatus`]
    TrackingStatus = 47,
    /// [`crate::BodyProportions`]
    BodyProportions = 48,
    /// [`crate::HandTrackingPacket`]
    HandTracking = 49,
    /// [`crate::VideoNack`]
    VideoNack = 50,
    /// [`crate::BodyJointsPacket`]
    BodyJoints = 51,
    /// [`crate::BodySkeleton`]
    BodySkeleton = 52,
    /// [`crate::WorkspaceList`]
    WorkspaceList = 53,
    /// [`crate::GamepadState`]
    GamepadState = 54,
    /// [`crate::GameList`]
    GameList = 55,
    /// [`crate::GameIcon`]
    GameIcon = 56,
    /// [`crate::GameRequest`]
    GameRequest = 57,
    /// [`crate::GameLaunchStatus`]
    GameLaunchStatus = 58,
    /// [`crate::TextInputState`]
    TextInputState = 59,
    /// [`crate::TextInputEvent`]
    TextInputEvent = 60,
    /// [`crate::VideoNackMap`]
    VideoNackMap = 61,
}

impl MessageType {
    /// Tag of a typed message.
    pub(crate) const fn of(message: &Message<'_>) -> Self {
        match message {
            Message::ClientHello(_) => Self::ClientHello,
            Message::ServerHello(_) => Self::ServerHello,
            Message::Heartbeat(_) => Self::Heartbeat,
            Message::ClockSyncRequest(_) => Self::ClockSyncRequest,
            Message::ClockSyncResponse(_) => Self::ClockSyncResponse,
            Message::ClockSyncComplete(_) => Self::ClockSyncComplete,
            Message::Tracking(_) => Self::Tracking,
            Message::Disconnect(_) => Self::Disconnect,
            Message::StreamStart(_) => Self::StreamStart,
            Message::StreamReady(_) => Self::StreamReady,
            Message::Video(_) => Self::Video,
            Message::KeyframeRequest(_) => Self::KeyframeRequest,
            Message::VideoFeedback(_) => Self::VideoFeedback,
            Message::StreamStop(_) => Self::StreamStop,
            Message::HapticFeedback(_) => Self::HapticFeedback,
            Message::ClientTelemetry(_) => Self::ClientTelemetry,
            Message::VideoShard(_) => Self::VideoShard,
            Message::SettingsQuery(_) => Self::SettingsQuery,
            Message::SettingsSnapshot(_) => Self::SettingsSnapshot,
            Message::SettingsUpdate(_) => Self::SettingsUpdate,
            Message::SettingsResult(_) => Self::SettingsResult,
            Message::SourceList(_) => Self::SourceList,
            Message::SourceSelect(_) => Self::SourceSelect,
            Message::PointerMotion(_) => Self::PointerMotion,
            Message::PointerButton(_) => Self::PointerButton,
            Message::PointerScroll(_) => Self::PointerScroll,
            Message::PairingChallenge(_) => Self::PairingChallenge,
            Message::PairingResponse(_) => Self::PairingResponse,
            Message::PairingResult(_) => Self::PairingResult,
            Message::MotionFieldChunk(_) => Self::MotionFieldChunk,
            Message::SswTelemetry(_) => Self::SswTelemetry,
            Message::AudioPacket(_) => Self::AudioPacket,
            Message::DesktopOverlay(_) => Self::DesktopOverlay,
            Message::DesktopLayerStream(_) => Self::DesktopLayerStream,
            Message::KeyEvent(_) => Self::KeyEvent,
            Message::BodyCommand(_) => Self::BodyCommand,
            Message::BodyStatus(_) => Self::BodyStatus,
            Message::ClipCommand(_) => Self::ClipCommand,
            Message::StreamersStatus(_) => Self::StreamersStatus,
            Message::HeadsetOptics(_) => Self::HeadsetOptics,
            Message::HostTelemetry(_) => Self::HostTelemetry,
            Message::MediaCommand(_) => Self::MediaCommand,
            Message::VrNotification(_) => Self::VrNotification,
            Message::ChatboxText(_) => Self::ChatboxText,
            Message::DesktopLayerStatus(_) => Self::DesktopLayerStatus,
            Message::TrackingCommand(_) => Self::TrackingCommand,
            Message::TrackingStatus(_) => Self::TrackingStatus,
            Message::BodyProportions(_) => Self::BodyProportions,
            Message::HandTracking(_) => Self::HandTracking,
            Message::VideoNack(_) => Self::VideoNack,
            Message::BodyJoints(_) => Self::BodyJoints,
            Message::BodySkeleton(_) => Self::BodySkeleton,
            Message::WorkspaceList(_) => Self::WorkspaceList,
            Message::GamepadState(_) => Self::GamepadState,
            Message::GameList(_) => Self::GameList,
            Message::GameIcon(_) => Self::GameIcon,
            Message::GameRequest(_) => Self::GameRequest,
            Message::GameLaunchStatus(_) => Self::GameLaunchStatus,
            Message::TextInputState(_) => Self::TextInputState,
            Message::TextInputEvent(_) => Self::TextInputEvent,
            Message::VideoNackMap(_) => Self::VideoNackMap,
        }
    }

    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ClientHello),
            2 => Some(Self::ServerHello),
            3 => Some(Self::Heartbeat),
            4 => Some(Self::ClockSyncRequest),
            5 => Some(Self::ClockSyncResponse),
            6 => Some(Self::Tracking),
            7 => Some(Self::Disconnect),
            8 => Some(Self::StreamStart),
            9 => Some(Self::StreamReady),
            10 => Some(Self::Video),
            11 => Some(Self::KeyframeRequest),
            12 => Some(Self::StreamStop),
            13 => Some(Self::ClockSyncComplete),
            14 => Some(Self::VideoFeedback),
            15 => Some(Self::HapticFeedback),
            16 => Some(Self::ClientTelemetry),
            17 => Some(Self::VideoShard),
            18 => Some(Self::SettingsQuery),
            19 => Some(Self::SettingsSnapshot),
            20 => Some(Self::SettingsUpdate),
            21 => Some(Self::SettingsResult),
            22 => Some(Self::SourceList),
            23 => Some(Self::SourceSelect),
            24 => Some(Self::PointerMotion),
            25 => Some(Self::PointerButton),
            26 => Some(Self::PointerScroll),
            27 => Some(Self::PairingChallenge),
            28 => Some(Self::PairingResponse),
            29 => Some(Self::MotionFieldChunk),
            30 => Some(Self::SswTelemetry),
            31 => Some(Self::AudioPacket),
            32 => Some(Self::DesktopOverlay),
            33 => Some(Self::DesktopLayerStream),
            34 => Some(Self::KeyEvent),
            35 => Some(Self::BodyCommand),
            36 => Some(Self::BodyStatus),
            37 => Some(Self::ClipCommand),
            38 => Some(Self::StreamersStatus),
            39 => Some(Self::PairingResult),
            40 => Some(Self::HeadsetOptics),
            41 => Some(Self::HostTelemetry),
            42 => Some(Self::MediaCommand),
            43 => Some(Self::VrNotification),
            44 => Some(Self::ChatboxText),
            45 => Some(Self::DesktopLayerStatus),
            46 => Some(Self::TrackingCommand),
            47 => Some(Self::TrackingStatus),
            48 => Some(Self::BodyProportions),
            49 => Some(Self::HandTracking),
            50 => Some(Self::VideoNack),
            51 => Some(Self::BodyJoints),
            52 => Some(Self::BodySkeleton),
            53 => Some(Self::WorkspaceList),
            54 => Some(Self::GamepadState),
            55 => Some(Self::GameList),
            56 => Some(Self::GameIcon),
            57 => Some(Self::GameRequest),
            58 => Some(Self::GameLaunchStatus),
            59 => Some(Self::TextInputState),
            60 => Some(Self::TextInputEvent),
            61 => Some(Self::VideoNackMap),
            _ => None,
        }
    }

    pub(crate) const fn maximum_payload_len(self) -> usize {
        match self {
            Self::Tracking => MAX_TRACKING_PAYLOAD_BYTES,
            Self::Video => MAX_VIDEO_PAYLOAD_BYTES,
            Self::VideoShard => MAX_VIDEO_SHARD_PAYLOAD_BYTES,
            Self::SettingsSnapshot => MAX_SETTINGS_SNAPSHOT_PAYLOAD_BYTES,
            Self::SourceList => MAX_SOURCE_LIST_PAYLOAD_BYTES,
            Self::MotionFieldChunk => MAX_MOTION_FIELD_CHUNK_PAYLOAD_BYTES,
            Self::AudioPacket => MAX_AUDIO_PACKET_PAYLOAD_BYTES,
            Self::HandTracking => MAX_HAND_TRACKING_PAYLOAD_BYTES,
            _ => MAX_CONTROL_PAYLOAD_BYTES,
        }
    }

    pub(crate) const fn introduced_minor(self) -> u16 {
        match self {
            Self::ClockSyncComplete => 2,
            Self::VideoFeedback => 3,
            Self::HapticFeedback => 4,
            Self::ClientTelemetry | Self::VideoShard => 5,
            Self::SettingsQuery
            | Self::SettingsSnapshot
            | Self::SettingsUpdate
            | Self::SettingsResult
            | Self::SourceList
            | Self::SourceSelect
            | Self::PointerMotion
            | Self::PointerButton
            | Self::PointerScroll
            | Self::PairingChallenge
            | Self::PairingResponse
            | Self::PairingResult => SETTINGS_DESKTOP_MINOR,
            Self::MotionFieldChunk | Self::SswTelemetry => SSW_MINOR,
            Self::AudioPacket | Self::DesktopOverlay => AUDIO_MINOR,
            Self::DesktopLayerStream => DESKTOP_LAYER_MINOR,
            Self::KeyEvent => KEYBOARD_MINOR,
            Self::BodyCommand | Self::BodyStatus => BODY_MINOR,
            Self::TrackingCommand | Self::TrackingStatus | Self::BodyProportions => TRACKING_MINOR,
            Self::HandTracking => HAND_TRACKING_MINOR,
            Self::VideoNack => FAST_NACK_MINOR,
            Self::BodyJoints | Self::BodySkeleton => META_BODY_MINOR,
            Self::WorkspaceList => WORKSPACES_MINOR,
            Self::GamepadState => GAMEPAD_MINOR,
            Self::GameList | Self::GameIcon | Self::GameRequest | Self::GameLaunchStatus => {
                GAME_LAUNCHER_MINOR
            }
            Self::TextInputState | Self::TextInputEvent => TEXT_INPUT_MINOR,
            Self::VideoNackMap => REED_SOLOMON_FEC_MINOR,
            Self::ClipCommand | Self::StreamersStatus => STREAMERS_MINOR,
            Self::HeadsetOptics => OPTICS_MINOR,
            Self::HostTelemetry
            | Self::MediaCommand
            | Self::VrNotification
            | Self::ChatboxText
            | Self::DesktopLayerStatus => OVERLAY_EX_MINOR,
            _ => 1,
        }
    }

    /// Capability both peers must have negotiated before this message may be
    /// sent, or [`CapabilityFlags::NONE`] for messages that need none.
    pub(crate) const fn required_capability(self) -> CapabilityFlags {
        match self {
            Self::SettingsQuery
            | Self::SettingsSnapshot
            | Self::SettingsUpdate
            | Self::SettingsResult => CapabilityFlags::SETTINGS_V1,
            Self::SourceList | Self::SourceSelect => CapabilityFlags::DESKTOP_V1,
            Self::PointerMotion | Self::PointerButton | Self::PointerScroll => {
                CapabilityFlags::POINTER_V1
            }
            Self::PairingChallenge | Self::PairingResponse | Self::PairingResult => {
                CapabilityFlags::PAIRING_V1
            }
            Self::MotionFieldChunk | Self::SswTelemetry => CapabilityFlags::SSW_V1,
            Self::AudioPacket => CapabilityFlags::AUDIO_V1,
            Self::DesktopOverlay => CapabilityFlags::DESKTOP_OVERLAY_V1,
            Self::DesktopLayerStream => CapabilityFlags::DESKTOP_LAYER_V1,
            Self::KeyEvent => CapabilityFlags::KEYBOARD_V1,
            Self::BodyCommand | Self::BodyStatus => CapabilityFlags::BODY_V1,
            Self::TrackingCommand | Self::TrackingStatus | Self::BodyProportions => {
                CapabilityFlags::TRACKING_V1
            }
            Self::HandTracking => CapabilityFlags::HAND_TRACKING_V1,
            Self::VideoNack => CapabilityFlags::FAST_NACK_V1,
            Self::BodyJoints | Self::BodySkeleton => CapabilityFlags::META_BODY_V1,
            Self::WorkspaceList => CapabilityFlags::WORKSPACES_V1,
            Self::GamepadState => CapabilityFlags::GAMEPAD_V1,
            Self::GameList | Self::GameIcon | Self::GameRequest | Self::GameLaunchStatus => {
                CapabilityFlags::GAME_LAUNCHER_V1
            }
            Self::TextInputState | Self::TextInputEvent => CapabilityFlags::TEXT_INPUT_V1,
            Self::VideoNackMap => CapabilityFlags::FAST_NACK_V2,
            Self::ClipCommand | Self::StreamersStatus => CapabilityFlags::STREAMERS_V1,
            Self::HeadsetOptics => CapabilityFlags::OPTICS_V1,
            Self::HostTelemetry
            | Self::MediaCommand
            | Self::VrNotification
            | Self::ChatboxText
            | Self::DesktopLayerStatus => CapabilityFlags::OVERLAY_EX_V1,
            _ => CapabilityFlags::NONE,
        }
    }
}
