//! Pure-Rust Open Sound Control (OSC 1.0) UDP sender for VRChat's Chatbox.
//!
//! Targets `SNAILXR_VRC_OSC_ADDR` or `127.0.0.1:9000` (VRChat's default OSC
//! input port) with `/chatbox/input` and `/chatbox/typing`.

use std::io;
use std::net::{SocketAddr, UdpSocket};

use snail_protocol::{
    ChatboxText, CHATBOX_FLAG_PLAY_SFX, CHATBOX_FLAG_SEND_IMMEDIATELY, CHATBOX_FLAG_TYPING_OFF,
    CHATBOX_FLAG_TYPING_ON,
};

pub const DEFAULT_VRC_OSC_ADDR: &str = "127.0.0.1:9000";
/// VRChat's maximum character limit for `/chatbox/input` messages.
pub const VRCHAT_MAX_CHATBOX_CHARS: usize = 144;

/// Resolves the target VRChat OSC UDP address from `SNAILXR_VRC_OSC_ADDR` or defaults to loopback.
pub fn resolve_osc_addr() -> SocketAddr {
    std::env::var("SNAILXR_VRC_OSC_ADDR")
        .ok()
        .and_then(|v| v.trim().parse::<SocketAddr>().ok())
        .unwrap_or_else(|| {
            DEFAULT_VRC_OSC_ADDR
                .parse::<SocketAddr>()
                .expect("valid default OSC addr")
        })
}

/// Truncates `text` to at most `max_chars` Unicode scalar values on a valid UTF-8 boundary.
pub fn truncate_chars(text: &str, max_chars: usize) -> &str {
    match text.char_indices().nth(max_chars) {
        Some((idx, _)) => &text[..idx],
        None => text,
    }
}

/// Appends an OSC 1.0 NUL-terminated, 4-byte-padded ASCII/UTF-8 string.
pub fn encode_osc_string(s: &str, out: &mut Vec<u8>) {
    out.extend_from_slice(s.as_bytes());
    out.push(0);
    while !out.len().is_multiple_of(4) {
        out.push(0);
    }
}

/// Encodes `/chatbox/input` (`s`, `b`, `b`) per VRChat's OSC spec.
pub fn encode_chatbox_input(text: &str, send_immediately: bool, play_sfx: bool) -> Vec<u8> {
    let text = truncate_chars(text, VRCHAT_MAX_CHATBOX_CHARS);
    let mut pkt = Vec::with_capacity(32 + text.len());
    encode_osc_string("/chatbox/input", &mut pkt);
    let typetag = match (send_immediately, play_sfx) {
        (true, true) => ",sTT",
        (true, false) => ",sTF",
        (false, true) => ",sFT",
        (false, false) => ",sFF",
    };
    encode_osc_string(typetag, &mut pkt);
    encode_osc_string(text, &mut pkt);
    pkt
}

/// Encodes `/chatbox/typing` (`b`) per VRChat's OSC spec.
pub fn encode_chatbox_typing(typing: bool) -> Vec<u8> {
    let mut pkt = Vec::with_capacity(24);
    encode_osc_string("/chatbox/typing", &mut pkt);
    encode_osc_string(if typing { ",T" } else { ",F" }, &mut pkt);
    pkt
}

/// Reusable UDP sender dispatching Quest virtual-keyboard chatbox updates to VRChat.
pub struct OscChatboxSender {
    socket: UdpSocket,
    target: SocketAddr,
}

impl OscChatboxSender {
    /// Binds an ephemeral UDP socket pointed at `target`.
    /// When targeting loopback, binds to `127.0.0.1:0` / `[::1]:0` so VPN or
    /// split-tunnel interfaces never divert loopback OSC packets.
    pub fn new(target: SocketAddr) -> io::Result<Self> {
        let bind_addr = match (target.is_ipv4(), target.ip().is_loopback()) {
            (true, true) => "127.0.0.1:0",
            (true, false) => "0.0.0.0:0",
            (false, true) => "[::1]:0",
            (false, false) => "[::]:0",
        };
        let socket = UdpSocket::bind(bind_addr)?;
        socket.set_nonblocking(true)?;
        Ok(Self { socket, target })
    }

    pub fn target(&self) -> SocketAddr {
        self.target
    }

    /// Binds a sender targeting [`resolve_osc_addr`].
    pub fn default_vrchat() -> io::Result<Self> {
        Self::new(resolve_osc_addr())
    }

    /// Encodes and sends `ChatboxText` typing indicators and/or chatbox text.
    pub fn send_chatbox(&self, msg: &ChatboxText<'_>) -> io::Result<usize> {
        let mut sent_bytes = 0_usize;
        if msg.flags & CHATBOX_FLAG_TYPING_ON != 0 {
            let pkt = encode_chatbox_typing(true);
            sent_bytes += self.socket.send_to(&pkt, self.target)?;
        } else if msg.flags & CHATBOX_FLAG_TYPING_OFF != 0 {
            let pkt = encode_chatbox_typing(false);
            sent_bytes += self.socket.send_to(&pkt, self.target)?;
        }
        if !msg.text.is_empty() || msg.flags & CHATBOX_FLAG_SEND_IMMEDIATELY != 0 {
            let immediate = msg.flags & CHATBOX_FLAG_SEND_IMMEDIATELY != 0;
            let sfx = msg.flags & CHATBOX_FLAG_PLAY_SFX != 0;
            let pkt = encode_chatbox_input(msg.text, immediate, sfx);
            sent_bytes += self.socket.send_to(&pkt, self.target)?;
        }
        Ok(sent_bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_protocol::Sequence;

    #[test]
    fn encodes_four_byte_aligned_osc_packets() {
        let input = encode_chatbox_input("hola", true, false);
        assert_eq!(input.len() % 4, 0);
        assert_eq!(input, b"/chatbox/input\0\0,sTF\0\0\0\0hola\0\0\0\0");

        let typing_on = encode_chatbox_typing(true);
        assert_eq!(typing_on.len() % 4, 0);
        assert_eq!(typing_on, b"/chatbox/typing\0,T\0\0");
    }

    #[test]
    fn udp_loopback_delivers_chatbox_message() {
        let rx = UdpSocket::bind("127.0.0.1:0").unwrap();
        rx.set_read_timeout(Some(std::time::Duration::from_secs(1)))
            .unwrap();
        let sender = OscChatboxSender::new(rx.local_addr().unwrap()).unwrap();
        let msg = ChatboxText {
            sequence: Sequence::new(1),
            flags: CHATBOX_FLAG_SEND_IMMEDIATELY | CHATBOX_FLAG_TYPING_OFF,
            text: "hi vr",
        };
        let bytes = sender.send_chatbox(&msg).unwrap();
        assert!(bytes > 0);
        let mut buf = [0_u8; 256];
        let (n1, _) = rx.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n1], &encode_chatbox_typing(false)[..]);
        let (n2, _) = rx.recv_from(&mut buf).unwrap();
        assert_eq!(&buf[..n2], &encode_chatbox_input("hi vr", true, false)[..]);
    }

    #[test]
    fn enforces_vrchat_144_char_limit_on_utf8() {
        let long = "á".repeat(200);
        let truncated = truncate_chars(&long, VRCHAT_MAX_CHATBOX_CHARS);
        assert_eq!(truncated.chars().count(), VRCHAT_MAX_CHATBOX_CHARS);
        let pkt = encode_chatbox_input(&long, true, true);
        assert_eq!(pkt.len() % 4, 0);
    }
}
