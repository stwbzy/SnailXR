//! Error types for the Quest network worker.

use super::*;

/// Explicit configuration, protocol, transport, or bounded-shutdown failure.
#[derive(Debug)]
pub(crate) enum NetworkWorkerError {
    #[cfg(target_os = "android")]
    Decoder(String),
    InvalidConfiguration(&'static str),
    DebugConfigurationTooLarge,
    DuplicateDebugEndpoint(&'static str),
    MissingDebugEndpoint(&'static str),
    InvalidDebugConfigurationLine,
    InvalidServerHello,
    /// The server closed the control stream before `ServerHello`.
    HandshakeClosedByPeer,
    MissingServerTrackingCapability,
    /// Something else arrived during the pairing exchange.
    InvalidPairingMessage,
    /// The PC closed the control stream instead of sending `PairingResult`.
    ClosedBeforeResult,
    /// Pairing ended the connection; the worker waits for the user.
    Pairing(PairingStop),
    HandshakeTimeout,
    InvalidTrackingClock,
    TrackingDeadlineOverflow,
    PeerDisconnected,
    PeerTimedOut,
    /// Realtime UDP/wired traffic stopped even though TCP control remained alive.
    RealtimeChannelLost,
    /// A TCP lane of a USB session closed or broke.
    WiredLinkLost,
    /// The session panicked; the worker reconnects.
    SessionPanicked,
    ShutdownTimeout,
    WorkerPanicked,
    Stopped,
    Clock(String),
    Spawn(io::Error),
    Io(io::Error),
    Address(std::net::AddrParseError),
    Encode(snail_protocol::EncodeError),
    Decode(snail_protocol::DecodeError),
    Transport(snail_transport::TransportError),
    Assembly(crate::video::AssemblyError),
}

impl fmt::Display for NetworkWorkerError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            #[cfg(target_os = "android")]
            Self::Decoder(error) => write!(formatter, "AVC sink: {error}"),
            Self::InvalidConfiguration(name) => write!(formatter, "invalid {name}"),
            Self::DebugConfigurationTooLarge => {
                formatter.write_str("debug configuration exceeds 512 bytes")
            }
            Self::DuplicateDebugEndpoint(name) => {
                write!(formatter, "duplicate {name} debug endpoint")
            }
            Self::MissingDebugEndpoint(name) => write!(formatter, "missing {name} debug endpoint"),
            Self::InvalidDebugConfigurationLine => {
                formatter.write_str("invalid debug endpoint configuration line")
            }
            Self::InvalidServerHello => formatter.write_str("invalid M6 ServerHello"),
            Self::HandshakeClosedByPeer => {
                formatter.write_str("server closed the handshake (protocol version not accepted?)")
            }
            Self::MissingServerTrackingCapability => {
                formatter.write_str("server did not negotiate head tracking")
            }
            Self::InvalidPairingMessage => formatter.write_str("invalid pairing message"),
            Self::ClosedBeforeResult => {
                formatter.write_str("the PC closed the connection during pairing")
            }
            Self::Pairing(stop) => write!(formatter, "pairing: {stop:?}"),
            Self::HandshakeTimeout => formatter.write_str("M6 handshake timed out"),
            Self::InvalidTrackingClock => {
                formatter.write_str("tracking timestamp is not in the headset clock")
            }
            Self::TrackingDeadlineOverflow => formatter.write_str("tracking deadline overflowed"),
            Self::PeerDisconnected => formatter.write_str("M6 peer disconnected"),
            Self::PeerTimedOut => formatter.write_str("M6 peer liveness timed out"),
            Self::RealtimeChannelLost => {
                formatter.write_str("realtime video/tracking channel timed out")
            }
            Self::WiredLinkLost => formatter.write_str("USB link lost"),
            Self::SessionPanicked => formatter.write_str("session panicked"),
            Self::ShutdownTimeout => formatter.write_str("M6 worker shutdown timed out"),
            Self::WorkerPanicked => formatter.write_str("M6 worker panicked"),
            Self::Stopped => formatter.write_str("M6 worker was stopped"),
            Self::Clock(error) => write!(formatter, "headset clock failed: {error}"),
            Self::Spawn(error) | Self::Io(error) => error.fmt(formatter),
            Self::Address(error) => error.fmt(formatter),
            Self::Encode(error) => error.fmt(formatter),
            Self::Decode(error) => error.fmt(formatter),
            Self::Transport(error) => error.fmt(formatter),
            Self::Assembly(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for NetworkWorkerError {}

impl From<io::Error> for NetworkWorkerError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<std::net::AddrParseError> for NetworkWorkerError {
    fn from(value: std::net::AddrParseError) -> Self {
        Self::Address(value)
    }
}

impl From<snail_protocol::EncodeError> for NetworkWorkerError {
    fn from(value: snail_protocol::EncodeError) -> Self {
        Self::Encode(value)
    }
}

impl From<snail_protocol::DecodeError> for NetworkWorkerError {
    fn from(value: snail_protocol::DecodeError) -> Self {
        Self::Decode(value)
    }
}

impl From<snail_transport::TransportError> for NetworkWorkerError {
    fn from(value: snail_transport::TransportError) -> Self {
        Self::Transport(value)
    }
}

impl From<crate::video::AssemblyError> for NetworkWorkerError {
    fn from(value: crate::video::AssemblyError) -> Self {
        Self::Assembly(value)
    }
}
