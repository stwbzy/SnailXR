//! Realtime datagrams over TCP, for a headset wired through `adb reverse`
//! (`WIRED_TCP_V1`).
//!
//! The datagrams are the same ones UDP carries, each behind a two-byte
//! little-endian length. Two streams keep video from delaying everything else:
//! one for [`Channel::Video`], one for the rest. The headset connects and
//! announces each stream with a [`LANE_PREAMBLE_BYTES`] preamble.
//!
//! [`RealtimeTransport`] behaves as the plain [`UdpTransport`] until wired
//! lanes are attached or expected.

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::time::{Duration, Instant};

use snail_core::{SessionId, TimestampNs};

use crate::udp::socket_opts;
use crate::{
    AppliedSocketTuning, Channel, RealtimePacket, ReceiveOutcome, SendOutcome, SocketTuning,
    TransportError, TransportMetrics, UdpTransport,
};

/// Magic, session id (little-endian) and lane.
pub const LANE_PREAMBLE_BYTES: usize = 21;
const LANE_MAGIC: &[u8; 4] = b"SNWL";
const BULK_LANE: u8 = 0;
const PRIORITY_LANE: u8 = 1;
const PREFIX_BYTES: usize = 2;
const READ_CHUNK_BYTES: usize = 64 * 1024;
/// Connections waiting to finish their preamble.
const MAX_PENDING_LANES: usize = 4;
const PENDING_LANE_TIMEOUT: Duration = Duration::from_secs(2);

fn preamble(session_id: SessionId, lane: u8) -> [u8; LANE_PREAMBLE_BYTES] {
    let mut bytes = [0; LANE_PREAMBLE_BYTES];
    bytes[..4].copy_from_slice(LANE_MAGIC);
    bytes[4..20].copy_from_slice(&u128::from(session_id).to_le_bytes());
    bytes[20] = lane;
    bytes
}

/// One nonblocking framed stream.
#[derive(Debug)]
struct Lane {
    stream: TcpStream,
    /// Tail of a frame the kernel only took part of.
    unsent: Vec<u8>,
    /// Reusable framing buffer so steady-state sends allocate nothing.
    scratch: Vec<u8>,
    received: Vec<u8>,
    /// Bytes of `received` already handed out.
    consumed: usize,
    dead: bool,
}

impl Lane {
    fn new(stream: TcpStream) -> io::Result<Self> {
        stream.set_nodelay(true)?;
        stream.set_nonblocking(true)?;
        Ok(Self {
            stream,
            unsent: Vec::new(),
            scratch: Vec::new(),
            received: Vec::new(),
            consumed: 0,
            dead: false,
        })
    }

    /// Writes what the kernel takes; returns how much.
    fn write_some(stream: &mut TcpStream, dead: &mut bool, mut bytes: &[u8]) -> usize {
        let total = bytes.len();
        while !bytes.is_empty() && !*dead {
            match stream.write(bytes) {
                Ok(0) => *dead = true,
                Ok(written) => bytes = &bytes[written..],
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(_) => *dead = true,
            }
        }
        total - bytes.len()
    }

    /// True once no partial frame is left.
    fn flush(&mut self) -> bool {
        if !self.unsent.is_empty() {
            let written = Self::write_some(&mut self.stream, &mut self.dead, &self.unsent);
            if self.dead {
                self.unsent.clear();
            } else {
                self.unsent.drain(..written);
            }
        }
        self.unsent.is_empty()
    }

    /// Queues one frame, or returns false while the previous one is stuck.
    /// A dead lane swallows frames, as UDP does towards a vanished peer.
    fn send(&mut self, datagram: &[u8]) -> bool {
        if self.dead {
            return true;
        }
        if !self.flush() {
            return false;
        }
        self.scratch.clear();
        // The transport bound keeps datagrams below `u16::MAX`.
        self.scratch
            .extend_from_slice(&(datagram.len() as u16).to_le_bytes());
        self.scratch.extend_from_slice(datagram);
        let written = Self::write_some(&mut self.stream, &mut self.dead, &self.scratch);
        if self.dead {
            self.unsent.clear();
            return true;
        }
        if written == 0 {
            return false;
        }
        self.unsent.extend_from_slice(&self.scratch[written..]);
        true
    }

    fn buffered_length(&self) -> Option<usize> {
        let pending = &self.received[self.consumed..];
        let prefix = pending.get(..PREFIX_BYTES)?;
        let length = usize::from(u16::from_le_bytes([prefix[0], prefix[1]]));
        (pending.len() >= PREFIX_BYTES + length).then_some(length)
    }

    fn receive(&mut self, output: &mut [u8], maximum: usize) -> Option<usize> {
        if self.buffered_length().is_none() && !self.dead {
            self.received.drain(..self.consumed);
            self.consumed = 0;
            let filled = self.received.len();
            self.received.resize(filled + READ_CHUNK_BYTES, 0);
            let read = match self.stream.read(&mut self.received[filled..]) {
                Ok(0) => {
                    self.dead = true;
                    0
                }
                Ok(read) => read,
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    0
                }
                Err(_) => {
                    self.dead = true;
                    0
                }
            };
            self.received.truncate(filled + read);
        }
        let length = self.buffered_length()?;
        if length == 0 || length > maximum.min(output.len()) {
            // The stream lost its framing; nothing after this can be trusted.
            self.dead = true;
            self.received.clear();
            self.consumed = 0;
            return None;
        }
        let start = self.consumed + PREFIX_BYTES;
        output[..length].copy_from_slice(&self.received[start..start + length]);
        self.consumed = start + length;
        Some(length)
    }
}

#[derive(Debug)]
struct PendingLane {
    stream: TcpStream,
    bytes: [u8; LANE_PREAMBLE_BYTES],
    filled: usize,
    since: Instant,
}

impl PendingLane {
    /// `Some(true)` once the preamble is complete, `Some(false)` if the
    /// connection is to be dropped.
    fn read(&mut self) -> Option<bool> {
        match self.stream.read(&mut self.bytes[self.filled..]) {
            Ok(0) => Some(false),
            Ok(read) => {
                self.filled += read;
                (self.filled == LANE_PREAMBLE_BYTES).then_some(true)
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                (self.since.elapsed() > PENDING_LANE_TIMEOUT).then_some(false)
            }
            Err(_) => Some(false),
        }
    }
}

/// UDP, with the wired lanes of one session when there are any.
#[derive(Debug)]
pub struct RealtimeTransport {
    udp: UdpTransport,
    maximum_datagram_bytes: usize,
    listener: Option<TcpListener>,
    /// Session whose lanes the listener is waiting for.
    expected: Option<SessionId>,
    pending: Vec<PendingLane>,
    bulk: Option<Lane>,
    priority: Option<Lane>,
    /// Remote address of the priority lane: the peer callers address.
    peer: Option<SocketAddr>,
}

impl RealtimeTransport {
    /// Binds the UDP socket; see [`UdpTransport::bind`].
    pub fn bind(
        local_address: SocketAddr,
        maximum_datagram_bytes: usize,
    ) -> Result<Self, TransportError> {
        Ok(Self {
            udp: UdpTransport::bind(local_address, maximum_datagram_bytes)?,
            maximum_datagram_bytes: maximum_datagram_bytes.min(usize::from(u16::MAX)),
            listener: None,
            expected: None,
            pending: Vec::new(),
            bulk: None,
            priority: None,
            peer: None,
        })
    }

    /// Accepts lanes on the loopback TCP port with the UDP socket's number,
    /// which is where `adb reverse` connects. Nothing else can reach it.
    pub fn listen_wired(&mut self) -> Result<SocketAddr, TransportError> {
        let mut address = self.udp.local_address()?;
        address.set_ip(if address.is_ipv4() {
            std::net::Ipv4Addr::LOCALHOST.into()
        } else {
            std::net::Ipv6Addr::LOCALHOST.into()
        });
        let listener = TcpListener::bind(address)?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        self.listener = Some(listener);
        Ok(address)
    }

    /// Whether [`Self::listen_wired`] succeeded.
    pub const fn wired_available(&self) -> bool {
        self.listener.is_some()
    }

    /// Drops the previous session's lanes and, with an id, waits for that
    /// session's.
    pub fn expect_wired(&mut self, session_id: Option<SessionId>) {
        self.expected = session_id;
        self.pending.clear();
        self.bulk = None;
        self.priority = None;
        self.peer = None;
    }

    /// Headset side: opens both lanes to `server` for `session_id`.
    pub fn connect_wired(
        &mut self,
        server: SocketAddr,
        session_id: SessionId,
        timeout: Duration,
    ) -> Result<(), TransportError> {
        self.expect_wired(None);
        let connect = |lane: u8| -> io::Result<Lane> {
            let mut stream = TcpStream::connect_timeout(&server, timeout)?;
            stream.set_write_timeout(Some(timeout))?;
            stream.write_all(&preamble(session_id, lane))?;
            Lane::new(stream)
        };
        self.bulk = Some(connect(BULK_LANE)?);
        self.priority = Some(connect(PRIORITY_LANE)?);
        self.peer = Some(server);
        Ok(())
    }

    /// Whether both lanes are up.
    pub fn wired_connected(&self) -> bool {
        self.bulk.as_ref().is_some_and(|lane| !lane.dead)
            && self.priority.as_ref().is_some_and(|lane| !lane.dead)
    }

    /// Whether a previously attached wired peer has lost a lane.
    /// Returns `false` while waiting for initial lanes or on plain UDP sessions.
    pub fn wired_failed(&self) -> bool {
        self.peer.is_some() && !self.wired_connected()
    }

    fn accept_lanes(&mut self) {
        let Some(session_id) = self.expected else {
            return;
        };
        if self.peer.is_some() {
            return;
        }
        let Some(listener) = &self.listener else {
            return;
        };
        while self.pending.len() < MAX_PENDING_LANES {
            let Ok((stream, _)) = listener.accept() else {
                break;
            };
            if stream.set_nonblocking(true).is_ok() {
                self.pending.push(PendingLane {
                    stream,
                    bytes: [0; LANE_PREAMBLE_BYTES],
                    filled: 0,
                    since: Instant::now(),
                });
            }
        }
        let mut index = 0;
        while index < self.pending.len() {
            match self.pending[index].read() {
                None => index += 1,
                Some(false) => {
                    self.pending.remove(index);
                }
                Some(true) => {
                    let lane = self.pending.remove(index);
                    let id = lane.bytes[20];
                    if lane.bytes != preamble(session_id, id) {
                        continue;
                    }
                    let Ok(lane) = Lane::new(lane.stream) else {
                        continue;
                    };
                    match id {
                        BULK_LANE => self.bulk = Some(lane),
                        PRIORITY_LANE => self.priority = Some(lane),
                        _ => {}
                    }
                }
            }
        }
        // Surface datagrams only once video has somewhere to go.
        if self.bulk.is_some() {
            if let Some(priority) = &self.priority {
                self.peer = priority.stream.peer_addr().ok();
            }
        }
    }

    /// As [`UdpTransport::try_send_to`]; `target` equal to the wired peer
    /// goes down a lane.
    pub fn try_send_to(
        &mut self,
        packet: RealtimePacket<'_>,
        target: SocketAddr,
        now: TimestampNs,
    ) -> Result<SendOutcome, TransportError> {
        if self.peer != Some(target) {
            return self.udp.try_send_to(packet, target, now);
        }
        if packet.bytes.is_empty() {
            return Err(TransportError::EmptyPacket);
        }
        if packet.bytes.len() > self.maximum_datagram_bytes {
            return Err(TransportError::PacketTooLarge {
                actual: packet.bytes.len(),
                maximum: self.maximum_datagram_bytes,
            });
        }
        if let Some(deadline) = packet.deadline {
            if deadline.domain() != now.domain() {
                return Err(TransportError::ClockDomainMismatch);
            }
            if now > deadline {
                self.udp.metrics_mut().record_expired(packet.channel);
                return Ok(SendOutcome::DroppedExpired);
            }
        }
        let lane = if packet.channel == Channel::Video {
            self.bulk.as_mut()
        } else {
            self.priority.as_mut()
        };
        let Some(lane) = lane else {
            return Ok(SendOutcome::WouldBlock);
        };
        if lane.send(packet.bytes) {
            let bytes = packet.bytes.len();
            self.udp.metrics_mut().record_sent(packet.channel, bytes);
            Ok(SendOutcome::Sent { bytes })
        } else {
            self.udp.metrics_mut().record_would_block(packet.channel);
            Ok(SendOutcome::WouldBlock)
        }
    }

    /// As [`UdpTransport::try_receive_from`], lanes first.
    pub fn try_receive_from(
        &mut self,
        output: &mut [u8],
    ) -> Result<ReceiveOutcome, TransportError> {
        self.accept_lanes();
        if let Some(peer) = self.peer {
            let maximum = self.maximum_datagram_bytes;
            // Priority first: clock sync and tracking must not queue behind
            // video that already arrived.
            for lane in [&mut self.priority, &mut self.bulk].into_iter().flatten() {
                lane.flush();
                if let Some(bytes) = lane.receive(output, maximum) {
                    self.udp.record_raw(bytes);
                    return Ok(ReceiveOutcome::Received { bytes, peer });
                }
            }
        }
        self.udp.try_receive_from(output)
    }

    /// As [`UdpTransport::poll_readable`], waking for the lanes too.
    pub fn poll_readable(&self, timeout: Duration) -> bool {
        let lanes = [&self.priority, &self.bulk];
        let live = lanes.into_iter().flatten().filter(|lane| !lane.dead);
        if live.clone().any(|lane| lane.buffered_length().is_some()) {
            return true;
        }
        let streams: Vec<&TcpStream> = live.map(|lane| &lane.stream).collect();
        if streams.is_empty() {
            return self.udp.poll_readable(timeout);
        }
        socket_opts::poll_any_readable(&streams, timeout)
    }

    /// See [`UdpTransport::local_address`].
    pub fn local_address(&self) -> Result<SocketAddr, TransportError> {
        self.udp.local_address()
    }

    /// Tuning of the UDP socket. The TCP buffers stay on kernel autotuning:
    /// a fixed large one would let whole frames queue up unnoticed.
    pub fn apply_tuning(&self, tuning: SocketTuning) -> AppliedSocketTuning {
        self.udp.apply_tuning(tuning)
    }

    /// See [`UdpTransport::metrics`]; wired datagrams count here too.
    pub const fn metrics(&self) -> TransportMetrics {
        self.udp.metrics()
    }

    /// See [`UdpTransport::record_received`].
    pub fn record_received(&mut self, channel: Channel, bytes: usize) {
        self.udp.record_received(channel, bytes);
    }

    /// See [`UdpTransport::record_invalid`].
    pub fn record_invalid(&mut self) {
        self.udp.record_invalid();
    }

    /// See [`UdpTransport::record_duplicate`].
    pub fn record_duplicate(&mut self, channel: Channel) {
        self.udp.record_duplicate(channel);
    }

    /// See [`UdpTransport::record_reordered`].
    pub fn record_reordered(&mut self, channel: Channel) {
        self.udp.record_reordered(channel);
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use snail_core::{ClockDomain, SessionId, TimestampNs};

    use super::{RealtimeTransport, LANE_PREAMBLE_BYTES};
    use crate::{Channel, RealtimePacket, ReceiveOutcome, SendOutcome};

    const LIMIT: usize = 1_420;

    fn pair() -> (RealtimeTransport, RealtimeTransport, std::net::SocketAddr) {
        let loopback = "127.0.0.1:0".parse().unwrap();
        let mut server = RealtimeTransport::bind(loopback, LIMIT).unwrap();
        let address = server.listen_wired().unwrap();
        server.expect_wired(Some(SessionId::from(7_u128)));
        let mut headset = RealtimeTransport::bind(loopback, LIMIT).unwrap();
        headset
            .connect_wired(address, SessionId::from(7_u128), Duration::from_secs(1))
            .unwrap();
        (server, headset, address)
    }

    fn receive(transport: &mut RealtimeTransport) -> (Vec<u8>, std::net::SocketAddr) {
        let mut buffer = [0; LIMIT];
        let started = Instant::now();
        loop {
            if let ReceiveOutcome::Received { bytes, peer } =
                transport.try_receive_from(&mut buffer).unwrap()
            {
                return (buffer[..bytes].to_vec(), peer);
            }
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "nothing arrived"
            );
        }
    }

    fn packet(channel: Channel, bytes: &[u8]) -> RealtimePacket<'_> {
        RealtimePacket {
            channel,
            session_id: SessionId::from(7_u128),
            sequence: 1,
            frame_id: None,
            deadline: None,
            bytes,
        }
    }

    fn now() -> TimestampNs {
        TimestampNs::new(ClockDomain::Pc, 1)
    }

    #[test]
    fn datagrams_cross_both_lanes_whole_and_in_order() {
        let (mut server, mut headset, address) = pair();
        headset
            .try_send_to(packet(Channel::Tracking, b"pose"), address, now())
            .unwrap();
        let (bytes, peer) = receive(&mut server);
        assert_eq!(bytes, b"pose");
        assert!(server.wired_connected());

        // Enough video to span many reads and fill the socket at least once.
        let mut sent = 0_u32;
        let mut read = 0_u32;
        while sent < 4_000 {
            let mut datagram = vec![0x5A; LIMIT];
            datagram[..4].copy_from_slice(&sent.to_le_bytes());
            let outcome = server
                .try_send_to(packet(Channel::Video, &datagram), peer, now())
                .unwrap();
            if matches!(outcome, SendOutcome::Sent { .. }) {
                sent += 1;
                continue;
            }
            let (bytes, from) = receive(&mut headset);
            assert_eq!((bytes.len(), from), (LIMIT, address));
            assert_eq!(bytes[..4], read.to_le_bytes());
            read += 1;
        }
        while read < sent {
            // The server's loop polls between ticks, which flushes the tail.
            let _ = server.try_receive_from(&mut [0; LIMIT]).unwrap();
            let (bytes, _) = receive(&mut headset);
            assert_eq!(bytes[..4], read.to_le_bytes());
            read += 1;
        }
    }

    #[test]
    fn another_session_cannot_take_the_lanes() {
        let loopback = "127.0.0.1:0".parse().unwrap();
        let mut server = RealtimeTransport::bind(loopback, LIMIT).unwrap();
        let address = server.listen_wired().unwrap();
        server.expect_wired(Some(SessionId::from(7_u128)));
        let mut stranger = RealtimeTransport::bind(loopback, LIMIT).unwrap();
        stranger
            .connect_wired(address, SessionId::from(8_u128), Duration::from_secs(1))
            .unwrap();
        stranger
            .try_send_to(packet(Channel::Tracking, b"pose"), address, now())
            .unwrap();
        let mut buffer = [0; LIMIT];
        for _ in 0..50 {
            assert_eq!(
                server.try_receive_from(&mut buffer).unwrap(),
                ReceiveOutcome::WouldBlock
            );
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!server.wired_connected());
        assert!(!server.wired_failed());
    }

    #[test]
    fn a_vanished_peer_is_silence_not_an_error() {
        let (mut server, mut headset, address) = pair();
        headset
            .try_send_to(packet(Channel::Tracking, b"pose"), address, now())
            .unwrap();
        let (_, peer) = receive(&mut server);
        drop(headset);
        let mut buffer = [0; LIMIT];
        for _ in 0..20 {
            server.try_receive_from(&mut buffer).unwrap();
            server
                .try_send_to(packet(Channel::Video, &[1; 100]), peer, now())
                .unwrap();
            std::thread::sleep(Duration::from_millis(1));
        }
        assert!(!server.wired_connected());
        assert!(server.wired_failed());
        server.expect_wired(None);
        assert!(!server.wired_failed());
    }

    #[test]
    fn preamble_is_fixed() {
        let bytes = super::preamble(SessionId::from(0x0102_u128), 1);
        assert_eq!(bytes.len(), LANE_PREAMBLE_BYTES);
        assert_eq!(&bytes[..6], b"SNWL\x02\x01");
        assert_eq!(bytes[20], 1);
    }
}
