#![doc = include_str!("../README.md")]
#![deny(unsafe_code)]

mod aead;
mod control;
mod queue;
mod types;
mod udp;
mod wired;

pub use aead::{
    ControlAead, RealtimeAead, ReplayWindow, SessionKeys, AEAD_TAG_BYTES, AEAD_UDP_HEADER_BYTES,
    AEAD_UDP_MAGIC, AEAD_UDP_OVERHEAD_BYTES,
};
pub use control::{
    ControlReceiveOutcome, ControlSendOutcome, TcpControlStream, MAX_CONTROL_FRAME_BYTES,
};
pub use queue::{BoundedQueue, LatestValue, QueueConfigurationError, QueueFull};
pub use types::{
    channel_policy, Channel, ChannelMetrics, ChannelPolicy, DeliveryReliability, OrderingPolicy,
    PressurePolicy, RealtimePacket, ReceiveOutcome, SendOutcome, TransportError, TransportMetrics,
};
pub use udp::{
    AppliedSocketTuning, SocketTuning, UdpTransport, MAX_UDP_DATAGRAM_BYTES,
    TOS_INTERACTIVE_VIDEO_AF41, TOS_REALTIME_EF,
};
pub use wired::{RealtimeTransport, LANE_PREAMBLE_BYTES};
