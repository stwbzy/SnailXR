#![doc = include_str!("../README.md")]

mod abr;
mod audio_repeat;
mod auto_tpose;
mod body;
pub mod body_proportions;
mod body_record;
pub mod body_source;
mod calibration_ipc;
mod calibration_observer;
pub mod control;
mod controller_guard;
pub mod dashboard_overlay;
mod desktop;
mod desktop_layer;
mod discovery;
pub mod events;
mod fec_policy;
mod frame_host;
pub mod frame_rates;
pub mod games;
pub mod hand_predict;
pub mod host_telemetry;
mod hsaa_record;
mod keyboard_layout;
mod link_brake;
mod live_video;
pub mod meta_body;
mod metrics;
pub mod monitor_layout;
mod nack_ring;
pub mod notifications;
mod open_trace;
pub mod osc_chatbox;
mod pairing_gate;
mod pose_fixture;
mod pose_input_ipc;
mod pose_ipc;
mod receiver;
mod runtime_bridge;
mod serve;
mod server;
pub mod slimevr;
pub mod slimevr_control;
pub mod socket_guard;
mod solarxr;
mod ssw_hands;
mod ssw_pacing;
mod ssw_record;
mod ssw_send;
pub mod standable;
pub mod streamers;
mod synthetic;
pub mod tracking;
pub mod vrchat_log;
mod workspaces;

pub use abr::{AbrConfig, AbrController, AbrDecision, Arrival};
pub use body::{BodyControl, BodyService, BodyStatus, GESTURE_HOLD_S};
pub use calibration_ipc::{
    CalibrationIpcService, CalibrationServiceReport, CalibrationTrackingReport,
    CalibrationTrackingSink,
};
pub use calibration_observer::{
    CalibrationCandidateSummary, CalibrationObservationReport, CalibrationObserver,
};
pub use dashboard_overlay::{
    DashboardOverlayHost, DashboardOverlayHub, STANDABLE_DEFAULT_SIZE, STANDABLE_SOURCE_ID,
    STANDABLE_SOURCE_NAME,
};
pub use desktop::{
    decide_capture_backend, desktop_stream_size, BackendDecision, CaptureBackendPreference,
    CaptureMethod, DesktopLink, DesktopSource, DesktopVideoSettings, SourceListing,
    CAPTURE_BACKEND_ENV, MAX_DESKTOP_STREAM,
};
pub use desktop_layer::{layer_stream_size, LayerFrame, LayerMailbox, LayerMailboxReport};
pub use discovery::{
    default_server_id_path, default_server_name, format_server_id, load_or_create_server_id,
    BeaconConfig, BeaconReport, BeaconService, FALLBACK_SERVER_NAME, MAX_PROBE_REPLIES_PER_SECOND,
};
pub use events::{Event, Events, EventsSocketGuard, StreamStatus, EVENTS_SOCKET_NAME};
pub use fec_policy::{FecPolicy, ParityPlan};
pub use frame_host::{
    ten_bit_requested_from_env, DesktopHostConfig, DynamicStreamConfig, DynamicStreamController,
    FrameBudgetStats, FrameHostConfig, FrameHostReport, FrameIpcHostService, HsaaRecordAction,
    JitterAction, SswRecordAction, DEFAULT_VR_DISCONNECT_GRACE,
};
pub use frame_rates::FrameRates;
pub use hsaa_record::{
    HsaaRecordFrame, HsaaRecordPhase, HsaaRecordRequest, HsaaRecordStatus, HsaaRecorder,
    DEFAULT_HSAA_RECORD_SECONDS, HSAA_RECORDING_MAGIC, HSAA_RECORD_QUEUE, MAX_HSAA_RECORD_SECONDS,
};
pub use link_brake::{BrakeEvent, LinkBrake};
pub use live_video::{
    LinkHealth, LiveEncodedFrame, LiveMailboxReport, LiveVideoMailbox, LiveVideoReport,
};
pub use metrics::NsSummary;
pub use nack_ring::NackRequest;
pub use pairing_gate::{
    default_paired_headsets_path, printable as printable_name, PairingCodeNotice, PairingGate,
};
pub use pose_fixture::{publish_pose_fixture, PoseFixtureReport, SYNTHETIC_HEAD_POSITION};
pub use pose_input_ipc::{PoseInputIpcService, PoseInputTrackingSink};
pub use pose_ipc::{
    IpcTrackingReport, IpcTrackingSink, PoseIpcService, PoseServiceReport, PoseSourceBinding,
};
pub use receiver::{
    LatestTracking, MappingReport, ReceiverConfig, ReceiverError, SessionReport, TrackingReceiver,
    M6_DIAGNOSTIC_SAMPLE_CAPACITY,
};
pub use runtime_bridge::{LiveTrackingSink, RuntimeBridgeReport, RuntimeTrackingBridge};
pub use serve::{
    clear_stale_socket, default_admin_ipc_dir, default_ipc_dir, lan_ipv4, prepare_private_dir,
    SERVE_CONTROL_PORT, SERVE_REALTIME_PORT,
};
pub use server::{
    format_bind_io_error, format_operator_error, BoundEndpoints, CompletedSessionReport, M6Server,
    ServerConfig, ServerError, ServerReport, SessionEndReason,
};
pub use snail_gpu::{
    luma_edge_contrast_score, supports_any_nvenc_codec, supports_vaapi_codec,
    supports_zero_copy_codec, supports_zero_copy_codec_with_format, I420Frame, I420Geometry,
    I420Resampler, PixelFormat, ResampleQuality, SamplingStats, VaapiCodec,
};
pub use snail_telemetry::{DrsTelemetrySnapshot, E2eLatencySnapshot, LatencySummary};
pub use ssw_record::{
    halve_sbs_luma, SswRecordFrame, SswRecordPhase, SswRecordRequest, SswRecordStatus, SswRecorder,
    DEFAULT_SSW_RECORD_SECONDS, MAX_SSW_RECORD_SECONDS, SSW_RECORDING_MAGIC, SSW_RECORD_QUEUE,
};
pub use ssw_send::{
    build_field, LiveMotionField, SeenDepth, SswChain, SswFrame, SswMode, SswSendStats, SswSkip,
    SSW_BUDGET_KBPS_DEFAULT, SSW_BUDGET_KBPS_MAX, SSW_BUDGET_KBPS_MIN, SSW_BUDGET_KBPS_STEP,
};
pub use synthetic::{
    synthetic_byte, M7SyntheticServer, SyntheticBoundEndpoints, SyntheticImpairment,
    SyntheticServerConfig, SyntheticServerReport, SyntheticSessionReport, VideoSourceProfile,
    M7_SYNTHETIC_DATAGRAM_BYTES, M7_SYNTHETIC_FRAME_BYTES,
};
