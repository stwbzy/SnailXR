//! Minimal WebSocket client (RFC 6455) for SlimeVR's GUI port on localhost:
//! plain TCP, binary messages, masked client frames, ping/pong and close.
//! No TLS, no extensions. The handshake checks for `101 Switching Protocols`
//! and an `Upgrade: websocket` header; the `Sec-WebSocket-Accept` hash is not
//! verified (it only guards against caching proxies, absent on loopback).

use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// Largest message accepted from the server (SolarXR updates are a few KiB).
pub const MAX_MESSAGE_BYTES: usize = 1 << 20;

const OP_CONTINUATION: u8 = 0x0;
const OP_TEXT: u8 = 0x1;
const OP_BINARY: u8 = 0x2;
const OP_CLOSE: u8 = 0x8;
const OP_PING: u8 = 0x9;
const OP_PONG: u8 = 0xa;

/// A connected client.
pub struct WsClient {
    stream: TcpStream,
    /// Bytes received but not parsed yet.
    pending: Vec<u8>,
    /// A fragmented message being assembled.
    partial: Option<Vec<u8>>,
    mask_state: u32,
}

/// What [`WsClient::poll`] produced.
#[derive(Debug, PartialEq, Eq)]
pub enum WsEvent {
    /// A complete binary (or text) message.
    Message(Vec<u8>),
    /// Nothing complete yet.
    Idle,
}

fn other(message: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.to_owned())
}

fn base64(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let b = [
            chunk[0],
            chunk.get(1).copied().unwrap_or(0),
            chunk.get(2).copied().unwrap_or(0),
        ];
        let n = (u32::from(b[0]) << 16) | (u32::from(b[1]) << 8) | u32::from(b[2]);
        for (index, shift) in [18, 12, 6, 0].into_iter().enumerate() {
            if index <= chunk.len() {
                out.push(TABLE[((n >> shift) & 63) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Seed for the masking keys: masks only need to be unpredictable to
/// proxies, not secret.
fn seed() -> u32 {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.subsec_nanos());
    nanos ^ std::process::id().rotate_left(16) | 1
}

impl WsClient {
    /// Connects to `ws://{addr}{path}` within `timeout`.
    pub fn connect(addr: SocketAddr, path: &str, timeout: Duration) -> io::Result<Self> {
        let mut stream = TcpStream::connect_timeout(&addr, timeout)?;
        stream.set_nodelay(true)?;
        stream.set_read_timeout(Some(timeout))?;
        stream.set_write_timeout(Some(timeout))?;
        let mut client = Self {
            stream: stream.try_clone()?,
            pending: Vec::new(),
            partial: None,
            mask_state: seed(),
        };
        let mut key = [0_u8; 16];
        for chunk in key.chunks_mut(4) {
            chunk.copy_from_slice(&client.next_mask());
        }
        let request = format!(
            "GET {path} HTTP/1.1\r\nHost: {addr}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n\
             Sec-WebSocket-Key: {}\r\nSec-WebSocket-Version: 13\r\n\r\n",
            base64(&key)
        );
        stream.write_all(request.as_bytes())?;
        // Response headers end at the first blank line; anything after it
        // is already frame data.
        let mut response = Vec::new();
        let header_end = loop {
            let mut chunk = [0_u8; 1024];
            let read = stream.read(&mut chunk)?;
            if read == 0 {
                return Err(other("closed during the WebSocket handshake"));
            }
            response.extend_from_slice(&chunk[..read]);
            if let Some(end) = response.windows(4).position(|w| w == b"\r\n\r\n") {
                break end + 4;
            }
            if response.len() > 16 * 1024 {
                return Err(other("WebSocket handshake too long"));
            }
        };
        let head = String::from_utf8_lossy(&response[..header_end]).to_ascii_lowercase();
        let status_ok = head
            .lines()
            .next()
            .is_some_and(|line| line.split_whitespace().nth(1) == Some("101"));
        if !status_ok || !head.contains("upgrade: websocket") {
            return Err(other("server refused the WebSocket upgrade"));
        }
        client.pending.extend_from_slice(&response[header_end..]);
        stream.set_nonblocking(true)?;
        Ok(client)
    }

    fn next_mask(&mut self) -> [u8; 4] {
        // xorshift32
        let mut x = self.mask_state;
        x ^= x << 13;
        x ^= x >> 17;
        x ^= x << 5;
        self.mask_state = x;
        x.to_le_bytes()
    }

    /// Sends one binary message (blocking up to the write timeout).
    pub fn send_binary(&mut self, payload: &[u8]) -> io::Result<()> {
        self.send_frame(OP_BINARY, payload)
    }

    fn send_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let mut frame = Vec::with_capacity(payload.len() + 14);
        frame.push(0x80 | opcode);
        match payload.len() {
            len @ 0..=125 => frame.push(0x80 | len as u8),
            len @ 126..=0xffff => {
                frame.push(0x80 | 126);
                frame.extend_from_slice(&(len as u16).to_be_bytes());
            }
            len => {
                frame.push(0x80 | 127);
                frame.extend_from_slice(&(len as u64).to_be_bytes());
            }
        }
        let mask = self.next_mask();
        frame.extend_from_slice(&mask);
        frame.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
        self.stream.set_nonblocking(false)?;
        let written = self.stream.write_all(&frame);
        self.stream.set_nonblocking(true)?;
        written
    }

    /// Reads what arrived without blocking and returns the next complete
    /// message, answering pings on the way. `Err` when the connection ended.
    pub fn poll(&mut self) -> io::Result<WsEvent> {
        loop {
            if let Some(message) = self.parse_one()? {
                return Ok(WsEvent::Message(message));
            }
            let mut chunk = [0_u8; 8192];
            match self.stream.read(&mut chunk) {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(read) => {
                    self.pending.extend_from_slice(&chunk[..read]);
                    if self.pending.len() > MAX_MESSAGE_BYTES + 16 {
                        return Err(other("WebSocket frame too large"));
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    return Ok(WsEvent::Idle)
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }

    /// Parses one frame from `pending`; `Ok(Some)` for a finished message.
    fn parse_one(&mut self) -> io::Result<Option<Vec<u8>>> {
        loop {
            let Some((fin, opcode, payload, used)) = parse_frame(&self.pending)? else {
                return Ok(None);
            };
            self.pending.drain(..used);
            match opcode {
                OP_PING => self.send_frame(OP_PONG, &payload)?,
                OP_PONG => {}
                OP_CLOSE => {
                    let _ = self.send_frame(OP_CLOSE, &[]);
                    return Err(io::ErrorKind::ConnectionAborted.into());
                }
                OP_TEXT | OP_BINARY if self.partial.is_none() => {
                    if fin {
                        return Ok(Some(payload));
                    }
                    self.partial = Some(payload);
                }
                OP_CONTINUATION if self.partial.is_some() => {
                    let mut message = self.partial.take().unwrap_or_default();
                    message.extend_from_slice(&payload);
                    if message.len() > MAX_MESSAGE_BYTES {
                        return Err(other("WebSocket message too large"));
                    }
                    if fin {
                        return Ok(Some(message));
                    }
                    self.partial = Some(message);
                }
                _ => return Err(other("unexpected WebSocket frame")),
            }
        }
    }
}

/// `(fin, opcode, unmasked payload, bytes used)` of one frame.
type Frame = (bool, u8, Vec<u8>, usize);

/// The first frame in `buf`, or `None` while incomplete.
fn parse_frame(buf: &[u8]) -> io::Result<Option<Frame>> {
    if buf.len() < 2 {
        return Ok(None);
    }
    let fin = buf[0] & 0x80 != 0;
    if buf[0] & 0x70 != 0 {
        return Err(other("WebSocket extension bits set"));
    }
    let opcode = buf[0] & 0x0f;
    let masked = buf[1] & 0x80 != 0;
    let (len, mut at) = match buf[1] & 0x7f {
        126 => {
            let Some(bytes) = buf.get(2..4) else {
                return Ok(None);
            };
            (usize::from(u16::from_be_bytes([bytes[0], bytes[1]])), 4)
        }
        127 => {
            let Some(bytes) = buf.get(2..10) else {
                return Ok(None);
            };
            let len = u64::from_be_bytes(bytes.try_into().unwrap_or([0xff; 8]));
            (usize::try_from(len).unwrap_or(usize::MAX), 10)
        }
        len => (usize::from(len), 2),
    };
    if len > MAX_MESSAGE_BYTES {
        return Err(other("WebSocket frame too large"));
    }
    let mask = if masked {
        let Some(bytes) = buf.get(at..at + 4) else {
            return Ok(None);
        };
        at += 4;
        Some([bytes[0], bytes[1], bytes[2], bytes[3]])
    } else {
        None
    };
    let Some(data) = buf.get(at..at + len) else {
        return Ok(None);
    };
    let payload = match mask {
        Some(mask) => data
            .iter()
            .enumerate()
            .map(|(i, b)| b ^ mask[i % 4])
            .collect(),
        None => data.to_vec(),
    };
    Ok(Some((fin, opcode, payload, at + len)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    #[test]
    fn base64_matches_rfc4648() {
        assert_eq!(base64(b""), "");
        assert_eq!(base64(b"f"), "Zg==");
        assert_eq!(base64(b"fo"), "Zm8=");
        assert_eq!(base64(b"foo"), "Zm9v");
        assert_eq!(base64(b"foobar"), "Zm9vYmFy");
    }

    #[test]
    fn frames_parse_incrementally() {
        // Server frame (unmasked), 300-byte binary payload.
        let payload: Vec<u8> = (0..300).map(|i| i as u8).collect();
        let mut frame = vec![0x82, 126];
        frame.extend_from_slice(&300_u16.to_be_bytes());
        frame.extend_from_slice(&payload);
        for cut in 0..frame.len() {
            assert!(parse_frame(&frame[..cut]).unwrap().is_none());
        }
        let (fin, opcode, data, used) = parse_frame(&frame).unwrap().unwrap();
        assert!(fin && opcode == OP_BINARY && data == payload && used == frame.len());
        assert!(parse_frame(&[0xc2, 0]).is_err(), "extension bits");
    }

    /// A tiny server: answers the handshake, sends a ping and a fragmented
    /// message, echoes the client's first message back unmasked.
    #[test]
    fn talks_to_a_loopback_server() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0_u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                socket.read_exact(&mut byte).unwrap();
                request.push(byte[0]);
            }
            let text = String::from_utf8(request).unwrap();
            assert!(text.starts_with("GET / HTTP/1.1\r\n"));
            assert!(text.contains("Sec-WebSocket-Version: 13"));
            socket
                .write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\
                      Connection: Upgrade\r\nSec-WebSocket-Accept: x\r\n\r\n",
                )
                .unwrap();
            socket.write_all(&[0x89, 2, b'h', b'i']).unwrap(); // ping
            socket.write_all(&[0x02, 2, 1, 2]).unwrap(); // binary, not fin
            socket.write_all(&[0x80, 1, 3]).unwrap(); // continuation, fin
                                                      // Pong (masked) comes back first.
            let mut pong = [0_u8; 8];
            socket.read_exact(&mut pong).unwrap();
            assert_eq!(pong[0], 0x8a);
            assert_eq!(pong[1], 0x82);
            let mask = [pong[2], pong[3], pong[4], pong[5]];
            assert_eq!([pong[6] ^ mask[0], pong[7] ^ mask[1]], *b"hi");
            // Then the client's binary message.
            let mut head = [0_u8; 6];
            socket.read_exact(&mut head).unwrap();
            assert_eq!(head[0], 0x82);
            let len = usize::from(head[1] & 0x7f);
            let mut body = vec![0_u8; len];
            socket.read_exact(&mut body).unwrap();
            let echoed: Vec<u8> = body
                .iter()
                .enumerate()
                .map(|(i, b)| b ^ head[2 + i % 4])
                .collect();
            let mut frame = vec![0x82, echoed.len() as u8];
            frame.extend_from_slice(&echoed);
            socket.write_all(&frame).unwrap();
            socket.write_all(&[0x88, 0]).unwrap(); // close
            let _ = socket.read(&mut [0_u8; 16]);
        });

        let mut client = WsClient::connect(addr, "/", Duration::from_secs(2)).unwrap();
        let wait = |client: &mut WsClient| loop {
            match client.poll().unwrap() {
                WsEvent::Message(m) => break m,
                WsEvent::Idle => thread::sleep(Duration::from_millis(1)),
            }
        };
        assert_eq!(wait(&mut client), vec![1, 2, 3]);
        client.send_binary(b"snail").unwrap();
        assert_eq!(wait(&mut client), b"snail".to_vec());
        let closed = loop {
            match client.poll() {
                Ok(WsEvent::Idle) => thread::sleep(Duration::from_millis(1)),
                Ok(WsEvent::Message(_)) => panic!("no more messages"),
                Err(error) => break error,
            }
        };
        assert_eq!(closed.kind(), io::ErrorKind::ConnectionAborted);
        server.join().unwrap();
    }
}
