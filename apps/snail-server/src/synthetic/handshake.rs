//! Handshake state machine, pairing exchange, and session ID generation.

use super::*;

pub(super) struct SyntheticHandshake {
    pub(super) control: TcpControlStream,
    pub(super) control_peer: SocketAddr,
    pub(super) client_name: String,
    pub(super) client_id: Option<[u8; 16]>,
    pub(super) session_keys: Option<snail_transport::SessionKeys>,
    pub(super) session_id: SessionId,
    pub(super) receiver: TrackingReceiver,
}

pub(super) struct OwnedClientHello {
    pub(super) version: ProtocolVersion,
    pub(super) sequence: Sequence,
    pub(super) client_name: String,
    pub(super) capabilities: EndpointCapabilities,
}

pub(super) enum PostFlushAction {
    None,
    CompleteSession {
        accepted: Box<AcceptedHello>,
        client_id: Option<[u8; 16]>,
        session_keys: Option<snail_transport::SessionKeys>,
    },
    Reject,
}

/// A connection that is not a session yet. It can only send `ClientHello`
/// and, with pairing, `PairingResponse`.
pub(super) struct PendingHandshake {
    pub(super) control: TcpControlStream,
    pub(super) peer: SocketAddr,
    /// When the message now expected started to be waited for.
    pub(super) since: Instant,
    pub(super) pairing: Option<Box<PairingExchange>>,
    /// Bounded nonblocking TX queue so a Slowloris peer with a zero TCP window
    /// never blocks the main server loop.
    pub(super) tx_queue: std::collections::VecDeque<Vec<u8>>,
    pub(super) post_flush: PostFlushAction,
}

impl PendingHandshake {
    pub(super) fn enqueue_frame(&mut self, envelope: Envelope<'_>) -> Result<(), HandshakeError> {
        let mut bytes = [0_u8; CONTROL_FRAME_LIMIT];
        let written =
            encode_message(&envelope, &mut bytes).map_err(|_| HandshakeError::Rejected)?;
        if !self.control.has_pending_send() && self.tx_queue.is_empty() {
            self.control
                .try_send(&bytes[..written])
                .map_err(|_| HandshakeError::Rejected)?;
        } else {
            self.tx_queue.push_back(bytes[..written].to_vec());
        }
        Ok(())
    }

    /// Drives any queued handshake frames without blocking. Returns `Ok(true)`
    /// once all frames have been flushed to the kernel socket buffer.
    pub(super) fn poll_tx(&mut self) -> Result<bool, HandshakeError> {
        loop {
            if self.control.has_pending_send() {
                match self
                    .control
                    .poll_flush()
                    .map_err(|_| HandshakeError::Rejected)?
                {
                    ControlSendOutcome::Pending => return Ok(false),
                    ControlSendOutcome::Sent => {}
                }
            }
            if let Some(next) = self.tx_queue.pop_front() {
                match self
                    .control
                    .try_send(&next)
                    .map_err(|_| HandshakeError::Rejected)?
                {
                    ControlSendOutcome::Pending => return Ok(false),
                    ControlSendOutcome::Sent => continue,
                }
            }
            return Ok(true);
        }
    }
}

/// A hello that was answered with a challenge.
pub(super) struct PairingExchange {
    pub(super) accepted: AcceptedHello,
    pub(super) issued: IssuedChallenge,
}

pub(super) struct AcceptedHello {
    pub(super) hello: OwnedClientHello,
    pub(super) session_id: SessionId,
    pub(super) codec: CodecId,
    /// What this server advertised in `ServerHello`.
    pub(super) capabilities: EndpointCapabilities,
}

pub(super) enum HandshakeStep {
    /// Boxed: the control stream keeps its buffers inline.
    Waiting(Box<PendingHandshake>),
    Done(Box<SyntheticHandshake>),
}

/// Applies the headset's codec and refresh ceiling to the live stream, once it
/// is allowed to have a session.
pub(super) fn apply_headset(
    controller: Option<&crate::frame_host::DynamicStreamController>,
    accepted: &AcceptedHello,
) {
    let Some(ctrl) = controller else {
        return;
    };
    // `preview_for_headset` already accepted this codec.
    ctrl.set_headset_codecs(Some(accepted.hello.capabilities.codecs));
    let _ = ctrl.set_active_codec(accepted.codec);
    let max_refresh = accepted
        .hello
        .capabilities
        .limits
        .max_refresh_rate_millihz();
    if let Ok(Some(hz)) = ctrl.negotiate_refresh_millihz(max_refresh) {
        eprintln!(
            "snail-server: negotiated stream refresh rate to {:.3} Hz (headset limit {:.3} Hz)",
            f64::from(hz) / 1_000.0,
            f64::from(max_refresh) / 1_000.0,
        );
    }
    let max_bitrate = accepted.hello.capabilities.limits.max_bitrate_bps();
    if let Some(bps) = ctrl.negotiate_bitrate_bps(max_bitrate) {
        eprintln!(
            "snail-server: stream bitrate set to {} Mbps (headset limit {} Mbps)",
            bps / 1_000_000,
            max_bitrate / 1_000_000,
        );
    }
    ctrl.set_session_id(accepted.session_id);
}

/// Which pending handshake to drop so that one from `ip` fits.
pub(super) fn eviction(
    pending: &[PendingHandshake],
    ip: std::net::IpAddr,
    capacity: usize,
) -> Option<usize> {
    let from = |ip| pending.iter().filter(|other| other.peer.ip() == ip).count();
    if from(ip) >= MAX_PENDING_HANDSHAKES_PER_IP {
        return pending.iter().position(|other| other.peer.ip() == ip);
    }
    if pending.len() < capacity {
        return None;
    }
    let busiest = pending.iter().map(|other| from(other.peer.ip())).max()?;
    // Oldest first, so this is the oldest of a busiest address.
    pending
        .iter()
        .position(|other| from(other.peer.ip()) == busiest)
}

pub(super) enum HandshakeError {
    Rejected,
    Server(ServerError),
}

pub(super) struct FrameSendReport {
    pub(super) next_sequence: Sequence,
    pub(super) packets_sent: u64,
    pub(super) packets_would_block: u64,
    pub(super) packets_omitted: u64,
    pub(super) duplicate_packets_sent: u64,
    pub(super) reordered_packets_sent: u64,
    pub(super) recovery_keyframe_sent: bool,
}

/// Session IDs are random: a host that does not see the traffic cannot guess
/// the one a UDP datagram must carry. Fails closed if the OS CSPRNG fails.
pub(super) struct SessionIdGenerator;

impl SessionIdGenerator {
    pub(super) fn new() -> Self {
        Self
    }

    pub(super) fn next(&mut self) -> Result<SessionId, ServerError> {
        for _ in 0..8 {
            let mut random = [0_u8; 16];
            SystemRandom
                .fill(&mut random)
                .map_err(|_| ServerError::SessionIdExhausted)?;
            if random != [0; 16] {
                return Ok(SessionId::new(u128::from_le_bytes(random)));
            }
        }
        Err(ServerError::SessionIdExhausted)
    }
}

pub(super) fn synthetic_capabilities() -> EndpointCapabilities {
    EndpointCapabilities {
        limits: Capabilities::new(64, 64, 90_000, 1_000_000)
            .expect("M7 synthetic capability constants are nonzero"),
        codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
        features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
    }
}

pub(super) fn synthetic_configuration() -> StreamProtocolConfiguration {
    StreamProtocolConfiguration {
        stream: StreamConfiguration::new(64, 64, 90_000, 1_000_000)
            .expect("M7 synthetic stream constants are nonzero"),
        codec: CodecId::SYNTHETIC_LAB,
        view_layout: ViewLayout::Mono,
    }
}
