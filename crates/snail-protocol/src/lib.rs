#![doc = include_str!("../README.md")]

mod audio;
mod body;
mod codec;
mod codec_v07;
mod codec_v08;
mod codec_v09;
mod codec_v10;
mod codec_v11;
mod codec_v12;
mod codec_v14;
mod codec_v15;
mod codec_v16;
mod codec_v17;
mod codec_v18;
mod codec_v21;
mod codec_v23;
mod codec_v26;
mod codec_v27;
mod codec_v30;
mod codec_v32;
mod codec_v33;
mod desktop;
mod discovery;
pub mod fec;
pub mod fec_rs;
mod games;
mod list;
mod messages;
mod meta_body;
mod pairing;
mod settings;
mod ssw;
mod streamers;
mod text_input;
mod tracking;
mod types;
mod version;
mod wire;

pub use audio::{
    audio_payload_len_checked, AudioCodecId, AudioDirection, AUDIO_VOLUME_DEFAULT_PERCENT,
    AUDIO_VOLUME_RANGE, DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_SAMPLE_RATE_HZ,
    MAX_AUDIO_FRAME_SAMPLES, MIC_GAIN_DEFAULT_PERCENT, MIC_GAIN_RANGE, MIN_AUDIO_FRAME_SAMPLES,
};
pub use body::{BodyCommand, BodyPosture, BodyRequest, BodyResult, BodyStatus, BODY_TRACKER_SETS};
pub use codec::{
    decode_frame_metadata, decode_message, decode_message_prefix, encode_frame_metadata,
    encode_message, DecodeError, EncodeError,
};
pub use codec_v10::{MAX_DESKTOP_LAYER_SIDE, MIN_DESKTOP_LAYER_SIDE};
pub use desktop::{
    keyboard_v1_key_allowed, workspace_from_select_code, workspace_select_code, GamepadState,
    HostKeyboardLayout, PointerButtonId, Source, SourceKind, StreamContent, WorkspaceEntry,
    WorkspaceList, GAMEPAD_BTN_A, GAMEPAD_BTN_B, GAMEPAD_BTN_BACK, GAMEPAD_BTN_DPAD_DOWN,
    GAMEPAD_BTN_DPAD_LEFT, GAMEPAD_BTN_DPAD_RIGHT, GAMEPAD_BTN_DPAD_UP, GAMEPAD_BTN_GUIDE,
    GAMEPAD_BTN_L3, GAMEPAD_BTN_LB, GAMEPAD_BTN_R3, GAMEPAD_BTN_RB, GAMEPAD_BTN_START,
    GAMEPAD_BTN_X, GAMEPAD_BTN_Y, GAMEPAD_BUTTONS_MASK, GAMEPAD_STATE_LEN, MAX_WORKSPACES,
    MAX_WORKSPACE_SELECT, WORKSPACE_FLAG_FOCUSED, WORKSPACE_FLAG_VISIBLE,
};
pub use discovery::{
    decode_discovery, encode_discovery, truncate_server_name, valid_server_name, DiscoveryError,
    DiscoveryPacket, DiscoveryProbe, ProtocolWindow, ServerBeacon, BEACON_FIXED_LEN,
    DISCOVERY_FORMAT, DISCOVERY_HEADER_LEN, DISCOVERY_MAGIC, DISCOVERY_PORT,
    MAX_DISCOVERY_DATAGRAM_BYTES, MAX_SERVER_NAME_BYTES,
};
pub use games::{
    game_icon_hash, GameAction, GameEntry, GameIcon, GameLaunchFailure, GameLaunchState,
    GameLaunchStatus, GameList, GameRequest, GAME_ICON_CHUNK_BYTES, MAX_GAMES, MAX_GAME_ICON_BYTES,
    MAX_GAME_NAME_BYTES,
};
pub use list::{ListItem, WireList, WireListIter};
pub use messages::{
    AudioPacket, ChatboxText, ClientHello, ClientTelemetry, ClipCommand, ClockSyncComplete,
    ClockSyncRequest, ClockSyncResponse, DesktopLayerConfig, DesktopLayerState, DesktopLayerStatus,
    DesktopLayerStream, DesktopOverlay, Disconnect, Envelope, HandTrackingPacket, HapticFeedback,
    HeadsetOpticsUpdate, Heartbeat, HostTelemetry, KeyEvent, KeyframeRequest, MediaAction,
    MediaCommand, Message, MotionFieldChunk, PairingChallenge, PairingResponse, PairingResult,
    PointerButton, PointerMotion, PointerScroll, ServerHello, SettingsQuery, SettingsResult,
    SettingsSnapshot, SettingsUpdate, SourceList, SourceSelect, SswTelemetry, StreamReady,
    StreamStart, StreamStop, StreamersStatus, TelemetryQuantiles, TrackingPacket, VideoFeedback,
    VideoNack, VideoNackMap, VideoPacket, VideoShardPacket, VrNotification, BATTERY_FLAG_CHARGING,
    CHATBOX_FLAG_PLAY_SFX, CHATBOX_FLAG_SEND_IMMEDIATELY, CHATBOX_FLAG_TYPING_OFF,
    CHATBOX_FLAG_TYPING_ON, MAX_NACK_MAP_BYTES, MAX_NACK_SHARDS, MEDIA_FLAG_CAN_CONTROL,
    MEDIA_FLAG_HAS_MEDIA, MEDIA_FLAG_MUTED, MEDIA_FLAG_PLAYING,
};
pub use meta_body::{
    BodyCalibration, BodyFidelity, BodyJoint, BodyJointsPacket, BodySkeleton, BodySkeletonJoint,
    MetaBodyJoint, PackedQuat, BODY_JOINT_KNOWN_FLAGS, BODY_JOINT_ORIENTATION_TRACKED,
    BODY_JOINT_ORIENTATION_VALID, BODY_JOINT_POSITION_TRACKED, BODY_JOINT_POSITION_VALID,
    META_BODY_JOINT_COUNT,
};
pub use pairing::{PairingKind, PairingStatus};
pub use settings::{
    RejectReason, SettingApply, SettingDescriptor, SettingEntry, SettingId, SettingKind,
    SettingOutcome, SettingRange, SettingResult, SettingValue, BODY_FLOOR_RANGE,
    BODY_FLOOR_ZERO_MM, BODY_HEIGHT_MIN_CM, BODY_HEIGHT_RANGE, BODY_META_LEG_LOCK_MODES,
    BODY_META_LEG_LOCK_RANGE, BODY_META_SUPERVISOR_DEFAULT, BODY_META_SUPERVISOR_PROFILES,
    BODY_META_SUPERVISOR_RANGE, BODY_PROFILES, BODY_PROFILE_RANGE, BODY_SIT_MODE_RANGE,
    BODY_SMOOTHING_RANGE, BODY_SOURCE_META_RANGE, BODY_SOURCE_RANGE, BODY_STEP_LENGTH_RANGE,
    BODY_TRACKING_RANGE, DESKTOP_BITRATE_DEFAULT_KBPS, DESKTOP_BITRATE_RANGE,
    DESKTOP_RESOLUTION_HEIGHTS, DESKTOP_RESOLUTION_RANGE, SPACE_DRAG_SPEED_DEFAULT_PERCENT,
    SPACE_DRAG_SPEED_RANGE,
};
pub use ssw::{
    motion_field_decoded_len, motion_field_decoded_len_checked, motion_field_depth_len,
    motion_field_hands_len, motion_field_panels_len, MotionFieldEncoding, MotionFieldFlags,
    SSW_ESTIMATOR_RANGE, SSW_MODE_RANGE, SSW_MOTION_BUDGET_DEFAULT_KBPS, SSW_MOTION_BUDGET_RANGE,
};
pub use streamers::{
    ClipAction, ClipCodec, ClipQuality, ClipResult, SpectatorView, StreamersFlags,
    CLIP_CODEC_RANGE, CLIP_QUALITY_RANGE, CLIP_SECONDS_DEFAULT_INDEX, CLIP_SECONDS_OPTIONS,
    CLIP_SECONDS_RANGE, KNOWN_CLIP_CODEC_BITS, MAX_CLIP_SECONDS, SPECTATOR_HEIGHTS,
    SPECTATOR_RESOLUTION_DEFAULT_INDEX, SPECTATOR_RESOLUTION_RANGE, SPECTATOR_VIEW_RANGE,
};
pub use text_input::{
    TextInputAction, TextInputEvent, TextInputState, MAX_TEXT_INPUT_BYTES,
    TEXT_INPUT_FLAG_MULTILINE, TEXT_INPUT_FLAG_OPEN, TEXT_INPUT_FLAG_PASSWORD,
};
pub use tracking::tracker_place;
pub use tracking::{
    BodyPart, BodyProportions, ProportionEntry, ProportionSource, SlimeLink, SlimeReset,
    TrackerEntry, TrackerHealth, TrackingCommand, TrackingRequest, TrackingResult, TrackingStatus,
    MAX_PROPORTION_MM, MAX_PROPORTION_PARTS, MAX_TRACKING_ENTRIES,
};
pub use types::{
    CapabilityFlags, CodecId, CodecSet, ColorDepth, ControllerState, DisconnectReason,
    EndpointCapabilities, FrameFlags, FrameMetadata, KeyframeReason, PoseFlags, ProtocolVersion,
    Sequence, StreamId, StreamProtocolConfiguration, StreamStopReason, TrackedPose, ViewLayout,
};
pub use version::{
    accepts_negotiated_version, capability_negotiated, current_version, interleaved_fec_negotiated,
    message_permitted, negotiate_version, negotiate_version_within, next_older_proposal,
    ten_bit_negotiated_for_codec,
};
pub use wire::FAST_NACK_MINOR;
pub use wire::GAMEPAD_MINOR;
pub use wire::WIRED_TCP_MINOR;
pub use wire::{
    MessageType, AUDIO_MINOR, AUDIO_PACKET_HEADER_LEN, FRAME_METADATA_LEN, HEADER_LEN,
    INTERLEAVED_FEC_MINOR, LAN_DATAGRAM_BYTES, MAX_AUDIO_PACKET_PAYLOAD_BYTES,
    MAX_AUDIO_PAYLOAD_BYTES, MAX_CLIENT_NAME_BYTES, MAX_CONTROL_PAYLOAD_BYTES,
    MAX_ENCODED_FRAME_BYTES, MAX_RELIABLE_MESSAGE_BYTES, MAX_SETTINGS_SNAPSHOT_PAYLOAD_BYTES,
    MAX_SNAPSHOT_SETTINGS, MAX_SOURCES, MAX_SOURCE_LIST_PAYLOAD_BYTES, MAX_SOURCE_NAME_BYTES,
    MAX_TRACKING_PAYLOAD_BYTES, MAX_UPDATE_SETTINGS, MAX_VIDEO_DATA_BYTES,
    MAX_VIDEO_PACKETS_PER_FRAME, MAX_VIDEO_PAYLOAD_BYTES, MAX_VIDEO_SHARDS_PER_FRAME,
    MAX_VIDEO_SHARD_BYTES, MAX_VIDEO_SHARD_PAYLOAD_BYTES, MIN_PROTOCOL_MINOR,
    OLDEST_NEGOTIATED_MINOR, PROTOCOL_MAGIC, PROTOCOL_MAJOR, PROTOCOL_MINOR,
    SETTINGS_DESKTOP_MINOR, VIDEO_SHARD_FIXED_PAYLOAD_LEN,
};
pub use wire::{BODY_COMMAND_LEN, BODY_MINOR, BODY_STATUS_LEN};
pub use wire::{
    BODY_JOINTS_HEADER_LEN, BODY_JOINTS_LEN, BODY_JOINT_WIRE_LEN, BODY_SKELETON_LEN,
    DESKTOP_LAYER_AV1_MINOR, META_BODY_MINOR, PERF_TELEMETRY_MINOR, PRESENT_TELEMETRY_MINOR,
    TEN_BIT_MINOR,
};
pub use wire::{
    BODY_PROPORTIONS_HEADER_LEN, FOVEATION_MINOR, HAND_JOINT_COUNT, HAND_STATE_WIRE_LEN,
    HAND_TRACKING_HEADER_LEN, HAND_TRACKING_MINOR, MAX_HAND_TRACKING_PAYLOAD_BYTES,
    PROPORTION_ENTRY_LEN, TRACKER_ENTRY_LEN, TRACKING_COMMAND_LEN, TRACKING_MINOR,
    TRACKING_STATUS_HEADER_LEN, USER_PRESENCE_MINOR,
};
pub use wire::{
    CLIP_COMMAND_LEN, DESKTOP_LAYER_STATUS_LEN, HEADSET_OPTICS_LEN, MAX_CHATBOX_BYTES,
    MAX_MEDIA_APP_BYTES, MAX_MEDIA_ARTIST_BYTES, MAX_MEDIA_TITLE_BYTES, MAX_NOTIFY_APP_BYTES,
    MAX_NOTIFY_BODY_BYTES, MAX_NOTIFY_TITLE_BYTES, MEDIA_COMMAND_LEN, OPTICS_MINOR,
    OVERLAY_EX_MINOR, SPACE_DRAG_MINOR, STREAMERS_MINOR, STREAMERS_STATUS_LEN,
};
pub use wire::{
    DESKTOP_LAYER_MINOR, DESKTOP_LAYER_STREAM_LEN, DESKTOP_OVERLAY_LEN, KEYBOARD_MINOR,
    KEY_EVENT_LEN, MAX_KEY_CODE, MAX_LATE_FRAME_SEND_NS, MAX_LATE_FRAME_SHOW_NS, MAX_MOTION_CHUNKS,
    MAX_MOTION_FIELD_CHUNK_PAYLOAD_BYTES, MAX_MOTION_FIELD_DECODED, MAX_MOTION_GRID,
    MAX_MOTION_SOURCE_INTERVAL_NS, MIN_MOTION_SOURCE_INTERVAL_NS, MOTION_CHUNK_BYTES,
    MOTION_FIELD_CHUNK_HEADER_LEN, SSW_MINOR, SSW_TELEMETRY_LEN,
};
pub use wire::{
    FRAME_RECOVERY_MINOR, GAME_LAUNCHER_MINOR, REED_SOLOMON_FEC_MINOR, SSW_DEPTH_MINOR,
    SSW_HANDS_MINOR, SSW_PANELS_MINOR, TEXT_INPUT_MINOR, TRANSPORT_AEAD_MINOR, WORKSPACES_MINOR,
};
