#![doc = include_str!("../README.md")]
#![deny(unsafe_code)]

#[cfg(not(target_os = "linux"))]
compile_error!("snail-local-ipc currently supports Linux hosts only");

pub mod body;
pub mod calibration;
pub mod capture_ipc;
#[allow(unsafe_code)]
mod clock;
#[allow(unsafe_code)]
mod connect;
pub mod dashboard_ipc;
mod model;
#[allow(unsafe_code)]
pub mod portal_capture;
mod slot;
#[allow(unsafe_code)]
mod uinput_gamepad;
#[allow(unsafe_code)]
mod uinput_keyboard;
#[allow(unsafe_code)]
mod uinput_pointer;
mod unix;
mod wire;

pub mod frame_ipc;
pub mod input;
pub mod mirror;
pub mod text_input_ipc;

pub use body::{
    body_flags, body_roles, BodySnapshot, BodyTrackerState, BODY_BLOCK_LEN, BODY_TRACKER_WIRE_LEN,
    MAX_BODY_TRACKERS,
};
pub use capture_ipc::{
    capture_pair, default_capture_socket, BufferInfo, BufferKind, CaptureClient, CaptureConn,
    CaptureEvent, CaptureFrame, CaptureListener, CaptureRequest, CaptureStatus, OutputInfo,
    CAPTURE_IPC_VERSION, CAPTURE_MSG_LEN, CAPTURE_SOCKET_NAME, FRAME_FLAG_CONTENT_CHANGED,
    FRAME_FLAG_CURSOR_CHANGED, MAX_CAPTURE_OUTPUTS, MAX_OUTPUT_NAME_BYTES,
};
pub use clock::{local_date_time, LocalDateTime, SystemMonotonicClock};
pub use connect::{effective_uid, verify_same_user};
pub use dashboard_ipc::{
    dashboard_seqpacket_pair, DashboardClientMessage, DashboardIpcClient, DashboardIpcListener,
    DashboardIpcServerConn, DashboardOverlayInfo, DashboardServerMessage, DashboardSubmitFrameMsg,
    DASHBOARD_BUTTON_LEFT, DASHBOARD_BUTTON_MIDDLE, DASHBOARD_BUTTON_RIGHT,
    DASHBOARD_CLIENT_MSG_LEN, DASHBOARD_IPC_VERSION, DASHBOARD_SERVER_MSG_LEN,
    DASHBOARD_SOCKET_NAME, MAX_DASHBOARD_TEXT_BYTES,
};
pub use frame_ipc::{
    create_raw_rgba_memfd, seqpacket_pair, ColorSpace, CompositorVisualsMsg, FrameClientMessage,
    FrameIpcClient, FrameIpcListener, FrameIpcServerConn, FrameServerMessage, ImageTable,
    JitterMode, OverlayLayerMsg, RegisterImageMsg, ServerFrameFeedbackMsg, ServerOpticsMsg,
    ServerPacingMsg, SubmitEyeMsg, UnregisterImageMsg, UploadRawImageMsg, FRAME_CLIENT_MSG_LEN,
    FRAME_IPC_VERSION, FRAME_SERVER_MSG_LEN, MAX_COMPOSITOR_OVERLAY_SLOTS, MAX_PACE_DIVISOR,
    MAX_RAW_UPLOAD_BYTES, MAX_RAW_UPLOAD_DIM, MAX_REGISTERED_IMAGES,
    OVERLAY_TRANSFORM_ABSOLUTE_SEATED, OVERLAY_TRANSFORM_ABSOLUTE_STANDING,
    OVERLAY_TRANSFORM_HEAD_RELATIVE, OVERLAY_TRANSFORM_LEFT_CONTROLLER,
    OVERLAY_TRANSFORM_RIGHT_CONTROLLER,
};
pub use input::{
    bind_v2_listener, serve_v2_connection_until, touch_plus_buttons, HandPoseSnapshot,
    HapticPulseCmd, LatestPoseInputSlot, PoseV2Client, PoseV2Reply, PoseV3Reply, PoseV4Reply,
    PoseV5Reply, TouchPlusControllerState, HAND_BLOCK_LEN, HAND_STATE_WIRE_LEN,
    MAX_HAPTIC_COMMANDS, PROTOCOL_VERSION_V2, PROTOCOL_VERSION_V3, PROTOCOL_VERSION_V4,
    PROTOCOL_VERSION_V5, REQUEST_V2_LEN, REQUEST_V3_LEN, REQUEST_V4_LEN, REQUEST_V5_LEN,
    RESPONSE_V2_LEN, RESPONSE_V3_LEN, RESPONSE_V4_LEN, RESPONSE_V5_LEN, SPACE_DRAG_BLOCK_LEN,
    SPACE_DRAG_SCALE_MAX, SPACE_DRAG_SCALE_MIN,
};
pub use model::{InvalidationReason, PoseSource, PoseUpdate};
pub use slot::{LatestPoseSlot, PublishResult, SlotError, SlotSnapshot, SlotStats};
pub use text_input_ipc::{
    TextInputAppMessage, TextInputBridgeHandle, TextInputFocusSnapshot, TextInputIpcClient,
    TextInputIpcServer, TextInputServerMessage, TEXT_INPUT_HEADER_LEN, TEXT_INPUT_IPC_VERSION,
    TEXT_INPUT_MAX_FRAME_LEN, TEXT_INPUT_SOCKET_NAME,
};
pub use uinput_gamepad::VirtualGamepad;
pub use uinput_keyboard::VirtualKeyboard;
pub use uinput_pointer::VirtualPointer;
pub use unix::{serve_connection, serve_connection_until, PoseIpcListener, PoseIpcReport};
pub use wire::{PoseClient, PoseCursor, PoseReply, PoseReplyState, ServerEpoch};

/// Fixed request size for the local pose protocol v1.
pub const REQUEST_LEN: usize = 60;
/// Fixed response size for the local pose protocol v1.
pub const RESPONSE_LEN: usize = 192;
/// Local pose protocol version.
pub const PROTOCOL_VERSION: u16 = 1;
