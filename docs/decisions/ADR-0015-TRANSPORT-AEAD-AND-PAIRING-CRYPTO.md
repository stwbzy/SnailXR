# ADR-0015: Authenticated Transport Encryption (AEAD) and Pairing Hardening (v0.31)

- **Status:** Accepted
- **Date:** 2026-12-27
- **Protocol:** `v0.31` (`CapabilityFlags::TRANSPORT_AEAD_V1`)

## Context

Through protocol `v0.30`, SnailXR authenticated headsets during the pairing
handshake (`PAIRING_V1`) using a 256-bit shared `Secret`, but all subsequent
session traffic—TCP control (including desktop pointer/keyboard `/dev/uinput`
events and game launches), UDP realtime (video, tracking, microphone, audio,
haptics), and wired TCP lanes—traveled in cleartext without per-packet
authentication.

Additionally, `snail-pairing` and `snail-transport` avoided external
cryptographic crates. Implementing modern AEAD (ChaCha20-Poly1305), HKDF,
constant-time primitives, and memory zeroization from scratch carries high
implementation risk and forfeits audited SIMD backends (AVX2 / ARM64 NEON).

## Decision

1. **Audited RustCrypto dependencies:** Allow the minimal, audited,
   MIT/Apache-2.0 RustCrypto crates in `snail-transport` and `snail-pairing`
   (compliant with `deny.toml` and `#![forbid(unsafe_code)]` in SnailXR crates):
   - `chacha20poly1305` (RFC 8439 AEAD)
   - `hkdf` + `sha2` (RFC 5869 key derivation)
   - `zeroize` (automatic zeroization of secrets and session keys on drop)
   - `subtle` (constant-time comparisons)
2. **Protocol `v0.31` (`TRANSPORT_AEAD_V1`):**
   - Immediately after `PairingResult` grants a session (`Authenticated` or
     `Paired`) when `TRANSPORT_AEAD_V1` is negotiated, both endpoints derive
     4 directional 256-bit session keys (`c2s_control`, `s2c_control`,
     `c2s_realtime`, `s2c_realtime`) and a 4-byte `session_tag` using
     HKDF-SHA256 over the shared `Secret`, `server_id`, `client_id`,
     `session_id`, `server_nonce`, and `client_nonce`.
   - **TCP Control:** Every frame is sealed with ChaCha20-Poly1305 using an
     implicit monotonic 64-bit per-direction counter (16-byte tag overhead,
     zero wire nonce overhead). Any tag failure closes the stream.
   - **UDP Realtime & Wired TCP:** Every datagram uses the `SNXE` envelope:
     `[4B "SNXE"][4B session_tag][8B counter_u64_le][ciphertext][16B tag]`
     (32-byte overhead) with a 256-packet anti-replay sliding window.
   - **Authenticated UDP Roaming:** When AEAD is active, `TrackingReceiver`
     permits `udp_peer` to migrate across NAT rebinds / Wi-Fi roaming only
     after the datagram passes AEAD verification and anti-replay checks.
3. **Backward Compatibility:** Peers on `<= v0.30` (or lab fixtures without
   `PAIRING_V1`) continue negotiating without `TRANSPORT_AEAD_V1`.

## Consequences

- LAN eavesdroppers can no longer observe desktop video, VR frames, or
  microphone audio, nor inject `/dev/uinput` keystrokes or spoof UDP packets.
- UDP roaming works securely without pinning to a stale NAT port.
- All session keys and pairing secrets are zeroized on drop.
