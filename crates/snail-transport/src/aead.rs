//! Authenticated transport encryption (`TRANSPORT_AEAD_V1`, ADR-0015).
//!
//! Uses ChaCha20-Poly1305 (RFC 8439) and HKDF-SHA256 (RFC 5869) with zero
//! `unsafe` code:
//! - TCP control frames carry a 16-byte Poly1305 tag with an implicit
//!   monotonic 64-bit counter per direction.
//! - UDP realtime / wired TCP datagrams carry a 16-byte header
//!   (`"SNXE" || session_tag[4] || counter_u64_le[8]`) and a 16-byte tag,
//!   protected by a 256-packet anti-replay sliding window.

use chacha20poly1305::aead::{AeadInPlace, KeyInit};
use chacha20poly1305::{ChaCha20Poly1305, Key, Nonce, Tag};
use hkdf::Hkdf;
use sha2::Sha256;
use snail_core::SessionId;
use zeroize::{Zeroize, ZeroizeOnDrop};

use crate::TransportError;

/// Poly1305 authentication tag length in bytes.
pub const AEAD_TAG_BYTES: usize = 16;

/// Wire magic prefix for encrypted realtime datagrams (`TRANSPORT_AEAD_V1`).
pub const AEAD_UDP_MAGIC: [u8; 4] = *b"SNXE";

/// Header length on encrypted realtime datagrams: magic(4) + session_tag(4) + counter(8).
pub const AEAD_UDP_HEADER_BYTES: usize = 16;

/// Total wire overhead added to each encrypted realtime datagram.
pub const AEAD_UDP_OVERHEAD_BYTES: usize = AEAD_UDP_HEADER_BYTES + AEAD_TAG_BYTES;

/// Directional 256-bit session keys derived after pairing authentication.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct SessionKeys {
    /// Client -> Server TCP control key.
    pub c2s_control: [u8; 32],
    /// Server -> Client TCP control key.
    pub s2c_control: [u8; 32],
    /// Client -> Server UDP / wired realtime key.
    pub c2s_realtime: [u8; 32],
    /// Server -> Client UDP / wired realtime key.
    pub s2c_realtime: [u8; 32],
    /// 4-byte fast-reject session tag carried in plaintext UDP headers.
    pub session_tag: [u8; 4],
}

impl std::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionKeys")
            .field("session_tag", &self.session_tag)
            .finish_non_exhaustive()
    }
}

impl SessionKeys {
    /// Derives all four directional session keys and the 4-byte UDP session tag
    /// using HKDF-SHA256 bound to the full pairing handshake transcript.
    pub fn derive(
        master_secret: &[u8; 32],
        server_id: &[u8; 16],
        client_id: &[u8; 16],
        session_id: SessionId,
        server_nonce: &[u8; 16],
        client_nonce: &[u8; 16],
    ) -> Self {
        let mut salt = [0_u8; 16 + 16 + 16 + 16 + 16];
        salt[0..16].copy_from_slice(server_id);
        salt[16..32].copy_from_slice(client_id);
        salt[32..48].copy_from_slice(&u128::from(session_id).to_le_bytes());
        salt[48..64].copy_from_slice(server_nonce);
        salt[64..80].copy_from_slice(client_nonce);

        let hk = Hkdf::<Sha256>::new(Some(&salt), master_secret);
        let mut c2s_control = [0_u8; 32];
        let mut s2c_control = [0_u8; 32];
        let mut c2s_realtime = [0_u8; 32];
        let mut s2c_realtime = [0_u8; 32];
        let mut session_tag = [0_u8; 4];

        hk.expand(b"snailxr-v031-c2s-ctrl", &mut c2s_control)
            .expect("32-byte HKDF output is valid");
        hk.expand(b"snailxr-v031-s2c-ctrl", &mut s2c_control)
            .expect("32-byte HKDF output is valid");
        hk.expand(b"snailxr-v031-c2s-rt", &mut c2s_realtime)
            .expect("32-byte HKDF output is valid");
        hk.expand(b"snailxr-v031-s2c-rt", &mut s2c_realtime)
            .expect("32-byte HKDF output is valid");
        hk.expand(b"snailxr-v031-session-tag", &mut session_tag)
            .expect("4-byte HKDF output is valid");

        salt.zeroize();
        Self {
            c2s_control,
            s2c_control,
            c2s_realtime,
            s2c_realtime,
            session_tag,
        }
    }
}

fn counter_nonce(counter: u64) -> [u8; 12] {
    let mut nonce = [0_u8; 12];
    nonce[4..12].copy_from_slice(&counter.to_le_bytes());
    nonce
}

/// 256-packet sliding anti-replay window for out-of-order UDP datagrams.
#[derive(Clone, Debug, Default)]
pub struct ReplayWindow {
    initialized: bool,
    highest: u64,
    bitmap: [u64; 4],
}

impl ReplayWindow {
    const WINDOW_SIZE: u64 = 256;

    /// Returns `true` if `counter` is fresh (not yet accepted and within the
    /// sliding window). Does NOT mutate state; call [`Self::accept`] only after
    /// AEAD tag verification succeeds.
    pub fn check(&self, counter: u64) -> bool {
        if !self.initialized {
            return true;
        }
        if counter > self.highest {
            return true;
        }
        let diff = self.highest - counter;
        if diff >= Self::WINDOW_SIZE {
            return false;
        }
        let word = (diff / 64) as usize;
        let bit = diff % 64;
        (self.bitmap[word] & (1_u64 << bit)) == 0
    }

    /// Marks `counter` as seen after AEAD verification succeeded.
    pub fn accept(&mut self, counter: u64) {
        if !self.initialized {
            self.initialized = true;
            self.highest = counter;
            self.bitmap = [1, 0, 0, 0];
            return;
        }
        if counter > self.highest {
            let shift = counter - self.highest;
            self.shift_left(shift);
            self.highest = counter;
            self.bitmap[0] |= 1;
        } else {
            let diff = self.highest - counter;
            if diff < Self::WINDOW_SIZE {
                let word = (diff / 64) as usize;
                let bit = diff % 64;
                self.bitmap[word] |= 1_u64 << bit;
            }
        }
    }

    fn shift_left(&mut self, shift: u64) {
        if shift >= Self::WINDOW_SIZE {
            self.bitmap = [0; 4];
            return;
        }
        let word_shift = (shift / 64) as usize;
        let bit_shift = (shift % 64) as u32;
        let mut next = [0_u64; 4];
        for i in (0..4).rev() {
            if i >= word_shift {
                let mut val = self.bitmap[i - word_shift] << bit_shift;
                if bit_shift > 0 && i > word_shift {
                    val |= self.bitmap[i - word_shift - 1] >> (64 - bit_shift);
                }
                next[i] = val;
            }
        }
        self.bitmap = next;
    }
}

/// Stateful ChaCha20-Poly1305 cipher pair for ordered TCP control streams.
pub struct ControlAead {
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    tx_counter: u64,
    rx_counter: u64,
    aad: [u8; 16],
}

impl std::fmt::Debug for ControlAead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlAead")
            .field("tx_counter", &self.tx_counter)
            .field("rx_counter", &self.rx_counter)
            .finish_non_exhaustive()
    }
}

impl ControlAead {
    /// Creates a directional AEAD pair bound to `session_id`.
    pub fn new(tx_key: &[u8; 32], rx_key: &[u8; 32], session_id: SessionId) -> Self {
        Self {
            tx: ChaCha20Poly1305::new(Key::from_slice(tx_key)),
            rx: ChaCha20Poly1305::new(Key::from_slice(rx_key)),
            tx_counter: 0,
            rx_counter: 0,
            aad: u128::from(session_id).to_le_bytes(),
        }
    }

    /// Encrypts `plaintext` into `out` (`out.len()` must be `>= plaintext.len() + AEAD_TAG_BYTES`).
    pub fn seal(&mut self, plaintext: &[u8], out: &mut [u8]) -> Result<usize, TransportError> {
        let total = plaintext.len() + AEAD_TAG_BYTES;
        if out.len() < total {
            return Err(TransportError::PacketTooLarge {
                actual: total,
                maximum: out.len(),
            });
        }
        let counter = self.tx_counter;
        self.tx_counter = self
            .tx_counter
            .checked_add(1)
            .ok_or(TransportError::ConnectionClosed)?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        out[..plaintext.len()].copy_from_slice(plaintext);
        let tag = self
            .tx
            .encrypt_in_place_detached(nonce, &self.aad, &mut out[..plaintext.len()])
            .map_err(|_| TransportError::ConnectionClosed)?;
        out[plaintext.len()..total].copy_from_slice(tag.as_slice());
        Ok(total)
    }

    /// Decrypts `buf[..len]` in place, returning the plaintext length (`len - AEAD_TAG_BYTES`).
    pub fn open_in_place(&mut self, buf: &mut [u8], len: usize) -> Result<usize, TransportError> {
        if len < AEAD_TAG_BYTES {
            return Err(TransportError::ConnectionClosed);
        }
        let counter = self.rx_counter;
        self.rx_counter = self
            .rx_counter
            .checked_add(1)
            .ok_or(TransportError::ConnectionClosed)?;
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);
        let ct_len = len - AEAD_TAG_BYTES;
        let mut tag_bytes = [0_u8; AEAD_TAG_BYTES];
        tag_bytes.copy_from_slice(&buf[ct_len..len]);
        let tag = Tag::from_slice(&tag_bytes);
        self.rx
            .decrypt_in_place_detached(nonce, &self.aad, &mut buf[..ct_len], tag)
            .map_err(|_| TransportError::ConnectionClosed)?;
        Ok(ct_len)
    }
}

/// Stateful ChaCha20-Poly1305 cipher pair with anti-replay for UDP / wired realtime.
pub struct RealtimeAead {
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    tx_counter: u64,
    rx_window: ReplayWindow,
    session_tag: [u8; 4],
    session_id_bytes: [u8; 16],
}

impl std::fmt::Debug for RealtimeAead {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RealtimeAead")
            .field("session_tag", &self.session_tag)
            .field("tx_counter", &self.tx_counter)
            .finish_non_exhaustive()
    }
}

impl RealtimeAead {
    /// Creates a directional realtime AEAD pair bound to `session_id` and `session_tag`.
    pub fn new(
        tx_key: &[u8; 32],
        rx_key: &[u8; 32],
        session_id: SessionId,
        session_tag: [u8; 4],
    ) -> Self {
        Self {
            tx: ChaCha20Poly1305::new(Key::from_slice(tx_key)),
            rx: ChaCha20Poly1305::new(Key::from_slice(rx_key)),
            tx_counter: 0,
            rx_window: ReplayWindow::default(),
            session_tag,
            session_id_bytes: u128::from(session_id).to_le_bytes(),
        }
    }

    fn build_aad(&self, header: &[u8; AEAD_UDP_HEADER_BYTES]) -> [u8; 32] {
        let mut aad = [0_u8; 32];
        aad[..16].copy_from_slice(&self.session_id_bytes);
        aad[16..32].copy_from_slice(header);
        aad
    }

    /// Seals `plaintext` into `out` with the `SNXE` header and 16-byte tag.
    pub fn seal(&mut self, plaintext: &[u8], out: &mut [u8]) -> Result<usize, TransportError> {
        let total = plaintext.len() + AEAD_UDP_OVERHEAD_BYTES;
        if out.len() < total {
            return Err(TransportError::PacketTooLarge {
                actual: total,
                maximum: out.len(),
            });
        }
        let counter = self.tx_counter;
        self.tx_counter = self
            .tx_counter
            .checked_add(1)
            .ok_or(TransportError::ConnectionClosed)?;
        let mut header = [0_u8; AEAD_UDP_HEADER_BYTES];
        header[0..4].copy_from_slice(&AEAD_UDP_MAGIC);
        header[4..8].copy_from_slice(&self.session_tag);
        header[8..16].copy_from_slice(&counter.to_le_bytes());

        let aad = self.build_aad(&header);
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);

        out[..AEAD_UDP_HEADER_BYTES].copy_from_slice(&header);
        let ct_start = AEAD_UDP_HEADER_BYTES;
        let ct_end = ct_start + plaintext.len();
        out[ct_start..ct_end].copy_from_slice(plaintext);
        let tag = self
            .tx
            .encrypt_in_place_detached(nonce, &aad, &mut out[ct_start..ct_end])
            .map_err(|_| TransportError::ConnectionClosed)?;
        out[ct_end..total].copy_from_slice(tag.as_slice());
        Ok(total)
    }

    /// Verifies `SNXE` magic, `session_tag`, anti-replay window, and Poly1305 tag,
    /// then writes the decrypted plaintext into `out`.
    pub fn open(&mut self, wire: &[u8], out: &mut [u8]) -> Option<usize> {
        if wire.len() <= AEAD_UDP_OVERHEAD_BYTES {
            return None;
        }
        if wire[0..4] != AEAD_UDP_MAGIC || wire[4..8] != self.session_tag {
            return None;
        }
        let counter = u64::from_le_bytes(wire[8..16].try_into().ok()?);
        if !self.rx_window.check(counter) {
            return None;
        }
        let plaintext_len = wire.len() - AEAD_UDP_OVERHEAD_BYTES;
        if out.len() < plaintext_len {
            return None;
        }
        let mut header = [0_u8; AEAD_UDP_HEADER_BYTES];
        header.copy_from_slice(&wire[..AEAD_UDP_HEADER_BYTES]);
        let aad = self.build_aad(&header);
        let nonce_bytes = counter_nonce(counter);
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ct_start = AEAD_UDP_HEADER_BYTES;
        let ct_end = ct_start + plaintext_len;
        out[..plaintext_len].copy_from_slice(&wire[ct_start..ct_end]);
        let tag = Tag::from_slice(&wire[ct_end..wire.len()]);
        if self
            .rx
            .decrypt_in_place_detached(nonce, &aad, &mut out[..plaintext_len], tag)
            .is_err()
        {
            return None;
        }
        self.rx_window.accept(counter);
        Some(plaintext_len)
    }
}

#[cfg(test)]
mod tests {
    use snail_core::SessionId;

    use super::{ControlAead, RealtimeAead, ReplayWindow, SessionKeys, AEAD_UDP_OVERHEAD_BYTES};

    #[test]
    fn session_keys_are_deterministic_and_directional() {
        let secret = [0x42; 32];
        let server_id = [0x11; 16];
        let client_id = [0x22; 16];
        let session_id = SessionId::new(99);
        let s_nonce = [0xAA; 16];
        let c_nonce = [0xBB; 16];

        let k1 = SessionKeys::derive(
            &secret, &server_id, &client_id, session_id, &s_nonce, &c_nonce,
        );
        let k2 = SessionKeys::derive(
            &secret, &server_id, &client_id, session_id, &s_nonce, &c_nonce,
        );
        assert_eq!(k1.c2s_control, k2.c2s_control);
        assert_eq!(k1.s2c_control, k2.s2c_control);
        assert_ne!(k1.c2s_control, k1.s2c_control);
        assert_ne!(k1.c2s_realtime, k1.s2c_realtime);
        assert_ne!(k1.c2s_control, k1.c2s_realtime);
    }

    #[test]
    fn control_aead_round_trip_and_tamper_rejection() {
        let keys = SessionKeys::derive(
            &[7; 32],
            &[1; 16],
            &[2; 16],
            SessionId::new(5),
            &[3; 16],
            &[4; 16],
        );
        let mut tx = ControlAead::new(&keys.c2s_control, &keys.s2c_control, SessionId::new(5));
        let mut rx = ControlAead::new(&keys.s2c_control, &keys.c2s_control, SessionId::new(5));

        let mut buf = [0_u8; 64];
        let n = tx.seal(b"hello control", &mut buf).unwrap();
        assert_eq!(n, 13 + 16);
        let pt_len = rx.open_in_place(&mut buf, n).unwrap();
        assert_eq!(&buf[..pt_len], b"hello control");

        // Bit-flip must fail authentication.
        let n2 = tx.seal(b"second frame", &mut buf).unwrap();
        buf[2] ^= 0x01;
        assert!(rx.open_in_place(&mut buf, n2).is_err());
    }

    #[test]
    fn realtime_aead_rejects_replay_and_forged_packets() {
        let keys = SessionKeys::derive(
            &[9; 32],
            &[1; 16],
            &[2; 16],
            SessionId::new(8),
            &[3; 16],
            &[4; 16],
        );
        let mut tx = RealtimeAead::new(
            &keys.s2c_realtime,
            &keys.c2s_realtime,
            SessionId::new(8),
            keys.session_tag,
        );
        let mut rx = RealtimeAead::new(
            &keys.c2s_realtime,
            &keys.s2c_realtime,
            SessionId::new(8),
            keys.session_tag,
        );

        let mut wire0 = [0_u8; 128];
        let mut wire1 = [0_u8; 128];
        let n0 = tx.seal(b"shard-0", &mut wire0).unwrap();
        let n1 = tx.seal(b"shard-1", &mut wire1).unwrap();
        assert_eq!(n0, 7 + AEAD_UDP_OVERHEAD_BYTES);

        // Out-of-order delivery works.
        let mut out = [0_u8; 128];
        assert_eq!(rx.open(&wire1[..n1], &mut out), Some(7));
        assert_eq!(&out[..7], b"shard-1");
        assert_eq!(rx.open(&wire0[..n0], &mut out), Some(7));
        assert_eq!(&out[..7], b"shard-0");

        // Replay is rejected.
        assert_eq!(rx.open(&wire0[..n0], &mut out), None);
        assert_eq!(rx.open(&wire1[..n1], &mut out), None);

        // Tampered packet is rejected and does not advance the replay window.
        let mut wire2 = [0_u8; 128];
        let n2 = tx.seal(b"shard-2", &mut wire2).unwrap();
        let mut bad = wire2;
        bad[AEAD_UDP_OVERHEAD_BYTES - 1] ^= 0x80;
        assert_eq!(rx.open(&bad[..n2], &mut out), None);
        assert_eq!(rx.open(&wire2[..n2], &mut out), Some(7));
    }

    #[test]
    fn replay_window_handles_256_packet_reordering_and_rejects_old() {
        let mut w = ReplayWindow::default();
        assert!(w.check(300));
        w.accept(300);
        assert!(!w.check(300));
        assert!(w.check(45)); // 300 - 45 = 255 < 256
        assert!(!w.check(44)); // 300 - 44 = 256 >= 256
        w.accept(45);
        assert!(!w.check(45));
    }
}
