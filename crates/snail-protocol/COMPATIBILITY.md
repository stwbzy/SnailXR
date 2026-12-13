# Protocol compatibility rules

SnailXR keeps Quest APKs and PC servers of different builds interoperable.
These rules apply to every change in `snail-protocol` and to every application
that speaks it. Background: [RFC-0006](../../docs/rfcs/RFC-0006-PROTOCOL-NEGOTIATION-SETTINGS-DESKTOP.md).

## Window

| Constant | Value | Meaning |
| --- | ---: | --- |
| `PROTOCOL_MINOR` | 19 | Newest minor this build speaks |
| `OLDEST_NEGOTIATED_MINOR` | 5 | Oldest minor applications negotiate |
| `MIN_PROTOCOL_MINOR` | 1 | Oldest minor the codec can still decode (tools/fixtures) |

Raising `OLDEST_NEGOTIATED_MINOR` drops support for shipped builds. It needs an
explicit owner decision and a note in the release.

## Rules

1. **Negotiate, never require equality.** Servers select the session version with
   `negotiate_version`; clients accept it with `accepts_negotiated_version` and
   may retry with `next_older_proposal` after an exact-version server closes the
   handshake. Every message of a session is encoded and checked in the
   negotiated version, never in `current_version()`.
2. **Never change how existing bytes are interpreted without a new minor and a
   capability bit.** The v0.5 parity change (contiguous → interleaved under the
   same fields) is the counter-example this rule exists for.
3. **New messages** get a new tag and an `introduced_minor`. They may be sent only
   when `negotiated >= introduced_minor` **and** their capability bit was
   negotiated.
4. **New fields** are appended to the end of a body. If ignoring them would be
   unsafe, the envelope sets flag bit 0 (requires a newer minor) so older
   readers fail closed. The encoder emits them only for sessions whose
   negotiated minor defines them.
5. **Unknown optional data is not an error.** Unknown capability bits are kept.
   Unknown settings keys (v0.7) are answered with `Unsupported`, never with a
   disconnect.
6. **Tags and capability bits are never reused**, even after removal.
7. **A layout freezes when a build first advertises its capability.** Until some
   build advertises a capability bit, no peer can send or accept its messages,
   so the PR that first advertises it may still adjust them. From then on rules
   2–4 apply. `SETTINGS_V1` is advertised from UX-5. `PAIRING_V1` used this rule
   once: before any build advertised it, `PairingResponse` gained `kind` and
   `client_nonce` and `PairingResult` (tag 39) was added, without a new minor.
   Both layouts are frozen from the first build that advertises `PAIRING_V1`.
8. **Check before sending.** Applications gate every message with
   `message_permitted(negotiated_version, negotiated_features, &message)`. It
   checks the minor and the capability, including desktop `StreamContent`.

## LAN discovery

The discovery datagrams (`SNXD`, UDP 39450, see `WIRE_FORMAT.md`) sit outside
the session protocol and have their own format byte. They change only by
appending fields or flag bits; a reader accepts any format ≥ 1 and ignores
what it does not know. Kinds 1 (probe) and 2 (beacon) are never reused. The
advertised window is informative: the session still negotiates as usual.
`tests/discovery.rs` holds their fixed byte vectors.

## Required tests for a protocol change

- Fixed byte vectors for every new or changed layout, in every minor that
  encodes it (`tests/wire.rs`, `tests/wire_v07.rs` … `tests/wire_v12.rs`).
- Handshake coverage: the newest client with a server that only knows the
  previous minor, and the previous client with the newest server
  (`apps/snail-server/src/server.rs`, `apps/snail-quest/src/network.rs`).
- The behavior of a feature when the peer did not negotiate it.

## Pairing and mixed builds (`PAIRING_V1`)

`PAIRING_V1` changes who may open a session, so the two ends apply a policy on
top of negotiation (RFC-0006):

- `snail-server serve` requires pairing by default: a headset that does not
  carry `PAIRING_V1`, or fails to pair, gets no session.
- `--allow-unpaired` also admits headsets whose `ClientHello` does not carry
  `PAIRING_V1`, but the server neither advertises nor accepts desktop, pointer,
  keyboard, desktop overlay, desktop layer, microphone, settings or streamers
  capabilities for them. A headset that carries `PAIRING_V1` must always pair.
- A new headset with a server without `PAIRING_V1` behaves as before, unless it
  already stores a secret for that server: then it refuses (no downgrade).
- `pcvr-zero-copy` and the lab modes do not pair.

## Capability bits

| Bit | Name | Since |
| ---: | --- | --- |
| `1<<0` | `HEAD_POSE` | v0.4 |
| `1<<1` | `PRIMARY_CONTROLLER_POSE` | v0.4 |
| `1<<2` | `CONTROLLER_INPUT_SNAPSHOT` | v0.4 |
| `1<<3` | `COMPACT_VIDEO_FEC` | v0.5 |
| `1<<4` | `INTERLEAVED_VIDEO_FEC` | v0.6 |
| `1<<5` | `SETTINGS_V1` | v0.7 |
| `1<<6` | `DESKTOP_V1` | v0.7 |
| `1<<7` | `POINTER_V1` | v0.7 |
| `1<<8` | `PAIRING_V1` | v0.7 |
| `1<<9` | `SSW_V1` | v0.8 |
| `1<<10` | `AUDIO_V1` | v0.9 |
| `1<<11` | `MIC_V1` | v0.9 |
| `1<<12` | `DESKTOP_OVERLAY_V1` | v0.9 |
| `1<<13` | `DESKTOP_LAYER_V1` | v0.10 |
| `1<<14` | `KEYBOARD_V1` | v0.11 |
| `1<<15` | `BODY_V1` (estimated body trackers) | v0.16 |
| `1<<16` | `STREAMERS_V1` | v0.12 |
| `1<<17` | `SPACE_DRAG_V1` | v0.13 |
| `1<<18` | `OPTICS_V1` | v0.14 |
| `1<<19` | `OVERLAY_EX_V1` | v0.15 |
| `1<<20` | `TRACKING_V1` (body source, SlimeVR, proportions) | v0.17 |
| `1<<21` | `HAND_TRACKING_V1` (`XR_EXT_hand_tracking` joints) | v0.18 |
| `1<<22` | `USER_PRESENCE_V1` (`PoseFlags::USER_ABSENT` on head poses) | v0.19 |

## Matrix

| Client \ Server | 0.5 (exact, before RFC-0006) | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.16 | 0.17 | 0.18 | 0.19 |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 | 0.5 |
| 0.6 | 0.5 after 1 retry | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 | 0.6 |
| 0.7 | 0.5 after 2 retries | 0.6 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 | 0.7 |
| 0.8 | 0.5 after 3 retries | 0.6 | 0.7 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 | 0.8 |
| 0.9 | 0.5 after 4 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 | 0.9 |
| 0.10 | 0.5 after 5 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 | 0.10 |
| 0.11 | 0.5 after 6 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.11 | 0.11 | 0.11 | 0.11 | 0.11 | 0.11 | 0.11 | 0.11 |
| 0.12 | 0.5 after 7 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.12 | 0.12 | 0.12 | 0.12 | 0.12 | 0.12 | 0.12 |
| 0.13 | 0.5 after 8 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.13 | 0.13 | 0.13 | 0.13 | 0.13 | 0.13 |
| 0.14 | 0.5 after 9 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.14 | 0.14 | 0.14 | 0.14 | 0.14 |
| 0.15 | 0.5 after 10 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.15 | 0.15 | 0.15 | 0.15 |
| 0.16 | 0.5 after 11 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.16 | 0.16 | 0.16 | 0.16 |
| 0.17 | 0.5 after 12 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.16 | 0.17 | 0.17 | 0.17 |
| 0.18 | 0.5 after 13 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.16 | 0.17 | 0.18 | 0.18 |
| 0.19 | 0.5 after 14 retries | 0.6 | 0.7 | 0.8 | 0.9 | 0.10 | 0.11 | 0.12 | 0.13 | 0.14 | 0.15 | 0.16 | 0.17 | 0.18 | 0.19 |

`version::tests::compatibility_matrix_v05_to_v19` checks this table. The
handshakes run against real sockets in `apps/snail-server/src/server.rs`
(clients 0.5, 0.6, 0.7, 0.8, 0.9 and a future one) and
`apps/snail-quest/src/network.rs` (exact 0.5 server, negotiating 0.6 server,
current server).

SSW (RFC-0007 §6) only runs in a 0.8 session where both hellos carried
`SSW_V1`. A 0.8 client with a ≤ 0.7 server never gets `SSW_V1`: it keeps
repeating frames with ATW and hides settings 15–17. A ≤ 0.7 client with a 0.8
server makes the server compute and send no fields for that session.
`version::tests::ssw_capability_needs_a_v08_session_and_both_peers` and
`tests/wire_v08.rs` check this gating.

The native desktop layer (v0.10) needs a 0.10 session where both hellos carried
`DESKTOP_LAYER_V1`. Otherwise the server keeps compositing the
`DesktopOverlay` quad into the eyes exactly like a 0.9 server, never sends
`DesktopLayerStream`, and hides settings 22–23.

Estimated body tracking (v0.16) is controlled from the headset only in a 0.16
session where both hellos carried `BODY_V1`. Otherwise the server hides
settings 24–28 and never sends `BodyStatus`; the trackers themselves still
work (they reach the game through the local Canal A, not this protocol) and
are driven from the server console, `server.conf` or the calibration gesture.

Tracking control (v0.17) needs a 0.17 session where both hellos carried
`TRACKING_V1` (`1<<20`). Otherwise the server hides settings 38–39 and never
sends `TrackingStatus`/`BodyProportions`; a 0.16 headset still turns the
estimator on and off with setting 24, and physical trackers keep working.
