# SnailXR wire format v0.23

This document fixes the M2 binary representation. Integers and IEEE-754 `f32`
bit patterns are little-endian. Offsets below are relative to their enclosing
structure. No Rust struct memory layout is placed directly on the wire.

## Common envelope

| Offset | Size | Field |
| ---: | ---: | --- |
| 0 | 4 | literal bytes `53 4e 58 52` (`SNXR`) |
| 4 | 2 | protocol major (`0`) |
| 6 | 2 | protocol minor (`1`–`22`, or current `23`); the session minor selected by negotiation |
| 8 | 1 | message type |
| 9 | 1 | flags; bit 0 means appended fields require this newer minor |
| 10 | 2 | reserved, must be zero |
| 12 | 4 | payload length, excluding this envelope |
| 16 | 16 | full `SessionId`; zero only for `ClientHello` |

Message tags are stable: `ClientHello=1`, `ServerHello=2`, `Heartbeat=3`,
`ClockSyncRequest=4`, `ClockSyncResponse=5`, `Tracking=6`, `Disconnect=7`,
`StreamStart=8`, `StreamReady=9`, `Video=10`, `KeyframeRequest=11`,
`StreamStop=12`, `ClockSyncComplete=13`, `VideoFeedback=14`,
`HapticFeedback=15`, `ClientTelemetry=16`, and `VideoShard=17`. Tags 1–12 were
introduced in v0.1; tag 13 was introduced in v0.2; tag 14 was introduced in
v0.3. v0.4 adds no message tag. Tag 15 was introduced in v0.4 and tags 16–17 in
v0.5. v0.6 adds no message tag. v0.7 adds `SettingsQuery=18`,
`SettingsSnapshot=19`, `SettingsUpdate=20`, `SettingsResult=21`,
`SourceList=22`, `SourceSelect=23`, `PointerMotion=24`, `PointerButton=25`,
`PointerScroll=26`, `PairingChallenge=27` and `PairingResponse=28`
([RFC-0006](../../docs/rfcs/RFC-0006-PROTOCOL-NEGOTIATION-SETTINGS-DESKTOP.md));
`PairingResult=39` completes the v0.7 pairing exchange (added before any build
advertised `PAIRING_V1`);
see "v0.7 settings, desktop, pointer and pairing" below. v0.8 adds
`MotionFieldChunk=29` and `SswTelemetry=30`
([RFC-0007](../../docs/rfcs/RFC-0007-SYNCHRONOUS-SPACEWARP.md)); see "v0.8 SSW
motion field" below. v0.9 adds `AudioPacket=31`
([RFC-0008](../../docs/rfcs/RFC-0008-BIDIRECTIONAL-AUDIO-AND-VIRTUAL-DRIVERS.md))
and `DesktopOverlay=32`; see "v0.9 bidirectional audio" and "v0.9 in-VR desktop
overlay" below. v0.9 changes the interpretation of no existing byte. v0.10 adds
`DesktopLayerStream=33`; see "v0.10 native desktop layer" below. v0.11 adds
`KeyEvent=34`; v0.12 adds `ClipCommand=37` and `StreamersStatus=38`; v0.13 adds
no message tag (synthetic space drag button bits); v0.14 adds
`HeadsetOptics=40`; v0.15 adds `HostTelemetry=41`, `MediaCommand=42`,
`VrNotification=43`, `ChatboxText=44`, and `DesktopLayerStatus=45`; v0.16 adds
`BodyCommand=35` and `BodyStatus=36`; v0.17 adds `TrackingCommand=46`,
`TrackingStatus=47`, and `BodyProportions=48`; v0.18 adds `HandTracking=49`;
v0.19 adds no message tag (`PoseFlags::USER_ABSENT`); v0.20 adds no message tag
(`StreamStart` foveation suffix); v0.21 adds `VideoNack=50`; v0.22 adds no
message tag (`WIRED_TCP_V1`); v0.23 adds `BodyJoints=51` and
`BodySkeleton=52`.

## Shared layouts

`Timestamp` is 9 bytes: `ClockDomain` (`Pc=0`, `Headset=1`) followed by a
monotonic `u64` nanosecond value.

`Capabilities` is 36 bytes in this order: maximum width `u32`, maximum height
`u32`, maximum refresh millihertz `u32`, maximum bitrate `u64`, codec bitset
`u64`, optional feature bitset `u64`. Codec bit `n-1` represents codec ID `n`;
the initial registry assigns AVC=1 and HEVC=2. These are identifiers, not
backend requirements; no codec is implemented by this crate.

Through v0.3, a hello must advertise at least one codec. In v0.4, an endpoint
whose codec set is empty is valid only when its optional feature set is
nonempty. This permits tracking-only M6 sessions without falsely claiming a
codec backend. An endpoint with neither a codec nor an optional function is
still rejected.

`Pose` is 52 bytes (13 `f32` values): position `[x,y,z]`, orientation
`[x,y,z,w]`, linear velocity `[x,y,z]`, angular velocity `[x,y,z]`.
`TrackedPose` appends `PoseFlags u16`, for 54 bytes total.

`ControllerState` is 76 bytes: controller ID `u16`, `TrackedPose`, buttons
`u32`, trigger `f32`, grip `f32`, and thumbstick `[f32;2]`.

`StreamConfiguration` is 22 bytes: codec ID `u8`, view layout `u8`, complete
image width `u32`, complete image height `u32`, refresh millihertz `u32`, and
bitrate `u64`. View layouts are mono=0, stereo side-by-side=1, stereo
top-bottom=2.

`FrameMetadata` is 97 bytes: frame ID `u64`, configuration revision `u32`, PC
source timestamp, headset target-display timestamp, headset render-pose
timestamp, render `Pose`, reference-space generation `u32`, and frame flags
`u16`.

### Stable flags, capabilities, and enums

| Type | v0.1 value |
| --- | --- |
| `PoseFlags` | position valid=`1<<0`, orientation valid=`1<<1`, linear velocity valid=`1<<2`, angular velocity valid=`1<<3`, tracked=`1<<4`, predicted=`1<<5` |
| `FrameFlags` | keyframe=`1<<0`, reference=`1<<1`, discardable=`1<<2`, config changed=`1<<3`, end of stream=`1<<4`, recovery=`1<<5` (v0.34) |
| `DisconnectReason` | requested=0, protocol error=1, timeout=2, internal error=3 |
| `KeyframeReason` | decoder desync=0, frame loss=1, codec reset=2, stream recovery=3 |
| `StreamStopReason` | requested=0, runtime stopped=1, network failure=2, codec failure=3, reconfigure=4 |

v0.4 assigns `PoseFlags` position tracked=`1<<6` and orientation
tracked=`1<<7`. The legacy tracked bit remains a compatibility summary and, in
a v0.4 body, must equal the conjunction of those two independent bits. Each
tracked component also requires its corresponding valid bit. A v0.1-v0.3 body
may use only the original bits; its legacy tracked bit is interpreted as both
position and orientation actively tracked.

v0.19 adds `USER_PRESENCE_V1 = 1<<22` and assigns `PoseFlags::USER_ABSENT =
1<<8` (head pose only; invalid in minors below v0.19 and on controllers) to
report when the headset IR proximity sensor detects the user has removed the HMD.

v0.4 assigns these optional `CapabilityFlags` bits:

| Bit | Capability |
| ---: | --- |
| `1<<0` | headset pose publication/consumption |
| `1<<1` | primary-controller pose publication/consumption |
| `1<<2` | controller button/analog snapshot publication/consumption |

v0.5 assigns `1<<3`: compact `VideoShard` datagrams (`COMPACT_VIDEO_FEC`).
v0.6 assigns `1<<4`: interleaved XOR parity (`INTERLEAVED_VIDEO_FEC`); see
"v0.6 version negotiation" below. v0.7 assigns `1<<5` `SETTINGS_V1`, `1<<6`
`DESKTOP_V1`, `1<<7` `POINTER_V1` and `1<<8` `PAIRING_V1`. v0.8 assigns
`1<<9` `SSW_V1`. v0.9 assigns `1<<10` `AUDIO_V1`, `1<<11` `MIC_V1` and
`1<<12` `DESKTOP_OVERLAY_V1`. v0.10 assigns `1<<13` `DESKTOP_LAYER_V1`.
v0.11 assigns `1<<14` `KEYBOARD_V1`. v0.12 assigns `1<<16` `STREAMERS_V1`.
v0.13 assigns `1<<17` `SPACE_DRAG_V1`. v0.14 assigns `1<<18` `OPTICS_V1`.
v0.15 assigns `1<<19` `OVERLAY_EX_V1`. v0.16 assigns `1<<15` `BODY_V1`.
v0.17 assigns `1<<20` `TRACKING_V1`. v0.18 assigns `1<<21`
`HAND_TRACKING_V1`. v0.19 assigns `1<<22` `USER_PRESENCE_V1`. v0.20 assigns
`1<<23` `FOVEATED_ENCODING_V1`. v0.21 assigns `1<<24` `FAST_NACK_V1`. v0.22
assigns `1<<25` `WIRED_TCP_V1`. v0.23 assigns `1<<26` `META_BODY_V1`.

Features are negotiated by intersection. Head/controller pose features are not
advertised by an M6 publisher when it lacks the required native monotonic-time
conversion. Controller `buttons`, `trigger`, `grip`, and `thumbstick` bytes
remain present for stable layout but must be ignored unless bit 2 was
negotiated. This snapshot capability does not guarantee delivery of short
press/release edges.

Codec IDs 1, 2 and 3 identify AVC, HEVC and AV1. ID 64 is reserved for opaque,
deterministic `network-lab` payloads. It is not a production codec or a
decodable media bitstream.

No `CapabilityFlags` bits were assigned in v0.1-v0.3. Unknown capability bits
remain optional advertisements and are preserved. Unknown pose/frame flags and
enum discriminants are rejected because they can change mandatory processing.

Sequences are `u32` values scoped to their logical stream. They increment with
wrapping arithmetic; comparisons use the half-range serial-number rule. A
distance of exactly `2^31` is ambiguous and is not considered newer.

## Message payloads

| Message | Ordered payload fields | Exact/maximum size |
| --- | --- | ---: |
| ClientHello | sequence `u32`, proposed major/minor, name length `u8`, UTF-8 name, capabilities | 46–109 |
| ServerHello | sequence, accepted major/minor, repeated session ID, capabilities | 60 |
| Heartbeat | sequence, sender-local timestamp | 13 |
| ClockSyncRequest | sequence, headset T1 timestamp | 13 |
| ClockSyncResponse | sequence, headset T1, PC T2, PC T3 | 31 |
| ClockSyncComplete | sequence, headset T1, PC T2, PC T3, headset T4 | 40 |
| Tracking v0.1-v0.3 | sequence, observed/pose/target headset timestamps, head tracked pose, controller presence `u8`, zero to two controller states | 86/162/238 |
| Tracking v0.4 | complete legacy tracking body, then reference-space generation `u32` | 90/166/242 |
| Disconnect | control sequence, reason `u8` | 5 |
| StreamStart v0.1-v0.6 | control sequence, stream ID `u32`, config revision `u32`, initial frame ID `u64`, stream configuration | 42 |
| StreamStart v0.7–v0.19 | complete legacy body, then content `u8`, source ID `u32` | 47 |
| StreamStart v0.20+ | complete v0.7 body, then foveation curve `u8` and six `f32` parameters | 72 |
| StreamReady | control sequence, stream ID, config revision | 12 |
| Video | video sequence, stream ID, frame metadata, packet index/count `u16`, fragment offset `u32`, complete frame length `u32`, fragment length `u16`, borrowed fragment bytes | 120–1,319 |
| KeyframeRequest | control sequence, stream ID, reason `u8`, last good frame ID | 17 |
| StreamStop | control sequence, stream ID, reason `u8` | 9 |
| VideoFeedback | feedback sequence, stream ID, headset observation timestamp, expected/received/shortfall packets `u64`, duplicate/reordered packets `u32`, complete/dropped frames `u64`, maximum forward sequence gap `u32` | 69 |
| HapticFeedback | sequence, controller ID `u16`, duration ns `u64`, frequency Hz `f32`, amplitude `f32` | 22 |
| ClientTelemetry | sequence, stream ID, headset observation timestamp, RTT ns `u64`, clock uncertainty ns `u64`, presentation late drops `u64`, six `TelemetryQuantiles` (reassembly, decode, AHB convert, pose age at present, source-mapped-to-present, LAN source-to-receive) | 293 |
| VideoShard | video sequence, stream ID, frame ID `u64`, config revision `u32`, headset target-display timestamp, frame flags `u16`, payload total length `u32`, shard bytes `u16`, data shards `u16`, parity shards `u16`, group size `u8`, shard index `u16`, payload length `u16`, borrowed payload | 47–1,388 |

`TelemetryQuantiles` is 42 bytes: total observations `u64`, retained
observations `u16`, then minimum, p50, p95 and maximum as `i64` nanoseconds.

Enum values and flag masks are defined by their public Rust types. Unknown v0.1
enum values, unknown mandatory flag bits, invalid domains, non-finite poses,
invalid analog ranges, zero stream/revision IDs, inconsistent fragment ranges,
oversized declarations, feedback shortfall larger than its expected count, and
truncated bodies are rejected.

The v0.4 tracking generation is nonzero and changes whenever lifecycle or
recentering changes the interpretation of the shared reference space. It is
appended after all present controller states. In the Rust compatibility model,
decoding v0.1-v0.3 produces `reference_space_generation: None`; encoding those
old minors requires `None`. Encoding or decoding v0.4 requires
`Some(nonzero)`, and its envelope sets mandatory-extension flag bit 0. This
prevents an older reader from accepting the base pose bytes while silently
discarding required spatial provenance.

`VideoFeedback` counters describe one stream generation. All counts except the
derived current shortfall are cumulative, so a newer valid sequence replaces
older feedback without requiring a telemetry queue. The maximum sequence gap
is an observation before late reordering is resolved and must not be
interpreted alone as confirmed link-layer burst loss.

For current-minor input the declared payload must end exactly after the typed
body. A future v0.x sender may append optional bytes and increase payload
length. It must set envelope flag bit 0 when interpreting those bytes is
mandatory, so older readers fail closed. The maximum v0.4 tracking datagram is
274 bytes including the envelope and therefore stays below the 1,200-byte
application-datagram target without IP fragmentation.

## v0.5 compact video shards

A frame's logical payload is the 97-byte `FrameMetadata` followed by the encoded
access unit. It is split into `K = ceil(total / shard_bytes)` data shards, so the
metadata travels once, inside shard 0. Only the final data shard may be shorter
than `shard_bytes`; parity shards are always `shard_bytes` long. A complete
datagram is at most 1,420 bytes (`LAN_DATAGRAM_BYTES`). Shard indices `0..K`
are data and `K..K+P` are parity. `group_size` is zero iff `P` is zero.

## v0.6 version negotiation

The client sends `ClientHello` in the newest minor it speaks, with the same
proposal in its body. The server selects
`negotiated = min(proposal, server newest)` when it is at least
`OLDEST_NEGOTIATED_MINOR` (5) and the majors match, and encodes `ServerHello`
in `negotiated` with `accepted_version = negotiated`. Every later message of the
session, on TCP and UDP and in both directions, uses `negotiated`; datagrams in
any other version are rejected. A client accepts any `accepted_version` with its
major and a minor in `[5, proposal]`.

Servers built before v0.6 accept only their exact minor and close the control
stream otherwise. A client whose hello was answered by that close (not by a
refused or timed-out connection) retries once per minor with the next older
proposal, and re-probes its newest minor after any session ends.

### XOR parity

v0.5 senders used two grouping rules under the same header fields:
contiguous groups of `group_size` consecutive data shards
(`P = ceil(K / group_size)`) and, later, interleaved groups
(`group = shard_index % P`, `group_size = ceil(K / P)`). Therefore:

- In v0.6 and newer, parity is defined as interleaved. Only the interleaved
  shape is valid.
- A v0.5 reader accepts either shape so that data shards from any v0.5 sender
  survive, and **discards** parity shards.
- A sender emits parity only when the negotiated minor is at least 6 **and**
  `INTERLEAVED_VIDEO_FEC` was negotiated. Otherwise `P = 0` and
  `group_size = 0`, which every v0.5 reader accepts.

## v0.7 settings, desktop, pointer and pairing

Every v0.7 message requires a session negotiated at v0.7 or newer **and** its
capability bit in the intersection of both hellos. The codec enforces the
minor; `message_permitted` also checks the capability. Lists start with a `u8`
count. Strings are UTF-8 with a `u8` length and are never empty.

### StreamStart content

From v0.7 `StreamStart` appends `content u8` and `source_id u32`, and its
envelope sets flag bit 0. `content = 0` (immersive) requires `source_id = 0`;
`content = 1` (desktop) requires a nonzero `source_id` and `DESKTOP_V1`. A
session below v0.7 has no suffix and is always immersive; encoding desktop
content in it is an error.

### Settings (`SETTINGS_V1`)

`SettingEntry` is 7 bytes: setting ID `u16` (nonzero), kind `u8`, value `u32`.
Kinds: `Bool=0` (value 0 or 1), `U32=1`, `F32=2` (finite bits), `Enum=3`
(option index, at most 255). Every value takes four bytes, so lists can be
validated without per-kind lengths.

`SettingDescriptor` is 20 bytes: setting ID `u16`, kind `u8`, apply `u8`,
value `u32`, then three range words `u32`:

| Kind | Range words | Rule |
| --- | --- | --- |
| Bool | `0, 0, 0` | — |
| U32 | minimum, maximum, step | `minimum <= value <= maximum`, `step >= 1` |
| F32 | minimum, maximum, step (`f32` bits) | finite, `minimum <= value <= maximum`, `step >= 0` |
| Enum | options, `0`, `0` | `1 <= options <= 255`, `value < options` |

Apply: `Live=0`, `RestartsStream=1`, `ClientOnly=2`, `NextLaunch=3`.

`SettingResult` is 4 bytes: setting ID `u16`, outcome `u8`, reason `u8`.
Outcomes: `Applied=0`, `Rejected=1`, `RestartsStream=2`, `Unsupported=3`,
`Stale=4`, `NextLaunch=5`. Only `Rejected` carries a reason (`WrongKind=1`,
`OutOfRange=2`, `Conflict=3`, `Failed=4`); every other outcome needs 0.

| Message | Ordered payload fields | Size |
| --- | --- | ---: |
| SettingsQuery | control sequence | 4 |
| SettingsSnapshot | control sequence, revision `u32`, count `u8` (0–64), descriptors | 9–1,289 |
| SettingsUpdate | control sequence, base revision `u32`, count `u8` (1–16), entries | 16–121 |
| SettingsResult | control sequence, answered update sequence `u32`, revision `u32`, count `u8` (1–16), results | 17–77 |

Setting IDs are unique inside each list. The PC sends a snapshot after a
query and again, unrequested, whenever its revision changes. An update whose
base revision is not current applies nothing and answers `Stale` for every
entry. A receiver answers IDs it does not know with `Unsupported` and never
disconnects for them.

Registry (stable, never reused):

| ID | Setting | Kind | Unit / options |
| ---: | --- | --- | --- |
| 1 | bitrate | U32 | kbps |
| 2 | render scale | U32 | percent |
| 3 | eye width | U32 | pixels |
| 4 | eye height | U32 | pixels |
| 5 | refresh rate | U32 | Hz |
| 6 | codec | Enum | 0 auto, 1 AVC, 2 HEVC, 3 AV1 (announced when the encoder supports AV1) |
| 7 | ABR | Bool | — |
| 8 | Auto-DRS | Bool | — |
| 9 | DRS minimum | U32 | percent |
| 10 | DRS maximum | U32 | percent |
| 11 | resample | Enum | 0 Lanczos, 1 bilinear + CAS, 2 bilinear, 3 SGSR 1, 4 HSAA |
| 12 | FEC mode | — | reserved |
| 13 | capture FPS | — | reserved |
| 14 | desktop source | — | reserved |
| 15 | SSW mode | Enum | 0 off, 1 auto, 2 locked half, 3 adaptive; Live |
| 16 | SSW motion budget | U32 | kbps, 250–8,000, step 250, default 2,000; Live |
| 17 | SSW estimator | Enum | 0 PC, 1 headset (reserved); Live |
| 18 | audio enabled | Bool | Live (`AUDIO_V1`) |
| 19 | audio volume | U32 | percent, 0–150, step 5, default 100; Live (`AUDIO_V1`) |
| 20 | microphone enabled | Bool | Live (`MIC_V1`) |
| 21 | microphone gain | U32 | percent, 0–200, step 5, default 100; Live (`MIC_V1`) |

IDs 15–17 are defined in v0.8 (RFC-0007 §3). A server lists them in its
snapshot only when the session negotiated `SSW_V1`; a headset hides them
when they are absent. IDs 18–19 are defined in v0.9 (RFC-0008 §3) and listed
only when `AUDIO_V1` is negotiated; IDs 20–21 are listed only when `MIC_V1`
is negotiated. They travel in the unchanged v0.7 settings messages.

### Desktop sources (`DESKTOP_V1`)

`Source` is 18 bytes plus its name: ID `u32` (nonzero, unique in the list),
kind `u8` (`Monitor=0`, `Window=1`), width `u32` and height `u32` (nonzero),
refresh millihertz `u32` (0 when unknown), name length `u8` (1–64) and name.
Window IDs are only valid during the current session.

| Message | Ordered payload fields | Size |
| --- | --- | ---: |
| SourceList | control sequence, count `u8` (0–32), sources | 5–2,629 |
| SourceSelect | control sequence, source ID `u32` (nonzero) | 8 |

### Pointer (`POINTER_V1`)

| Message | Channel | Ordered payload fields | Size |
| --- | --- | --- | ---: |
| PointerMotion | UDP, newest wins | pointer sequence, source ID `u32` (nonzero), u `f32`, v `f32` (both finite, `0..=1`) | 16 |
| PointerButton | TCP | control sequence, button `u8` (`Left=0`, `Right=1`, `Middle=2`), pressed `u8` (0 or 1) | 6 |
| PointerScroll | TCP | control sequence, dx `f32`, dy `f32` (finite wheel notches; positive right/down) | 12 |

A server that requires pairing ends the session before any pointer message when
pairing fails. A server that allows headsets without `PAIRING_V1` does not
advertise nor accept the pointer for them.

### Pairing (`PAIRING_V1`)

| Message | Direction | Ordered payload fields | Size |
| --- | --- | --- | ---: |
| PairingChallenge | PC → headset | control sequence, nonce `[u8;16]`, server ID `[u8;16]` | 36 |
| PairingResponse | headset → PC | control sequence, client ID `[u8;16]` (nonzero), kind `u8`, client nonce `[u8;16]`, MAC `[u8;32]` | 69 |
| PairingResult | PC → headset | control sequence, status `u8`, retry after seconds `u16`, server proof `[u8;32]`, wrapped secret `[u8;32]` | 71 |

Pairing runs on TCP right after `ServerHello`, only when both hellos carried
`PAIRING_V1`: one challenge, one response, one result. The server echoes the
response sequence in its result.

Kind: `Authenticate=0`, `RequestCode=1`, `SubmitCode=2`. `RequestCode` carries
an all-zero MAC.

| Status | Value | `retry_after` | `server_proof` | `wrapped_secret` | Connection |
| --- | ---: | --- | --- | --- | --- |
| `Authenticated` | 0 | 0 | set | zero | session continues |
| `Paired` | 1 | 0 | set | set | session continues |
| `NotPaired` | 2 | 0 | zero | zero | server closes |
| `CodeShown` | 3 | 0 | zero | zero | server closes |
| `WrongCode` | 4 | 0 | zero | zero | server closes |
| `Locked` | 5 | nonzero | zero | zero | server closes |

The codec rejects unknown kinds and statuses, a zero client ID, a `RequestCode`
with a MAC, and any unused result field that is not zero.

The MACs are HMAC-SHA256 over
`T = nonce ‖ session ID (16 bytes, as in the envelope) ‖ client ID ‖ client nonce`
(64 bytes), with ASCII labels and no terminator. `code_key =
HMAC(code, "snailxr-pair-key" ‖ server ID)`, where `code` is the 4 ASCII digits
shown by the PC.

| Value | Definition |
| --- | --- |
| `Authenticate` MAC | `HMAC(secret, "snailxr-auth-client" ‖ T)` |
| `Authenticated` proof | `HMAC(secret, "snailxr-auth-server" ‖ T)` |
| `SubmitCode` MAC | `HMAC(code_key, "snailxr-pair-client" ‖ T)` |
| `wrapped_secret` | `secret XOR HMAC(code_key, "snailxr-pair-wrap" ‖ T)` |
| `Paired` proof | `HMAC(code_key, "snailxr-pair-server" ‖ T ‖ wrapped_secret)` |

The headset must verify the proof before it trusts the server or stores the
secret. `crates/snail-pairing` implements the exchange and holds fixed vectors
of these values.

### Reliable frame size

The largest v0.7 control message is a full `SourceList`: 2,661 bytes with its
envelope (`MAX_RELIABLE_MESSAGE_BYTES`). `snail-transport` accepts reliable
frames up to 4,096 bytes. An endpoint that advertises `SETTINGS_V1` or
`DESKTOP_V1` must accept control frames up to `MAX_RELIABLE_MESSAGE_BYTES`.

## v0.8 SSW motion field

Both messages require a session negotiated at v0.8 or newer **and** `SSW_V1`
in the intersection of both hellos. The codec enforces the minor;
`message_permitted` also checks the capability. A receiver that gets one
without both drops it, counts it and stays connected. Neither message carries
a sequence number: chunks are identified by `frame_id` and `chunk_index`, and
the newest telemetry replaces older ones.

| Message | Direction | Channel | Size |
| --- | --- | --- | ---: |
| MotionFieldChunk (29) | PC → headset | UDP | 37–1,388 |
| SswTelemetry (30) | headset → PC | UDP | 48 |

### MotionFieldChunk

A field is split into `chunk_count` datagrams that can be assembled in any
order. Fixed 36-byte header (`MOTION_FIELD_CHUNK_HEADER_LEN`), then the chunk's
bytes (no length field; the header fixes it):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 8 | `frame_id u64` | `FrameId` of the video frame it accompanies |
| 8 | 8 | `prev_frame_id u64` | `< frame_id` |
| 16 | 4 | `config_revision u32` | nonzero, equal to the frame's `FrameMetadata` |
| 20 | 4 | `source_interval_ns u32` | `1,000,000..=250,000,000` |
| 24 | 1 | `eyes u8` | `2` (side by side); `1` reserved and rejected |
| 25 | 1 | `grid_w u8` | `1..=160` |
| 26 | 1 | `grid_h u8` | `1..=160` |
| 27 | 1 | `block_px u8` | `8`, `16` or `32` |
| 28 | 1 | `quant u8` | `1`, `2` or `4` subdivisions per pixel |
| 29 | 1 | `flags u8` | bit 0 `HEAD_COMPENSATED` (required), bit 1 `SCENE_CUT`, bit 2 `HAS_DEPTH` (from v0.28 with `SSW_DEPTH_V1`, 0 before), bit 3 `HAS_HANDS` (from v0.29 with `SSW_HANDS_V1`, only with bit 2), bit 4 `HAS_PANELS` (from v0.31 with `SSW_PANELS_V1`, only with bit 3); other bits rejected |
| 30 | 1 | `encoding u8` | `0` raw, `1` delta + zero-run v1 |
| 31 | 1 | `chunk_index u8` | `< chunk_count` |
| 32 | 1 | `chunk_count u8` | `1..=48`, equal to `ceil(payload_total / 1,352)` |
| 33 | 1 | reserved | 0 |
| 34 | 2 | `payload_total u16` | compressed bytes of the whole field, `>= 1` |

Every chunk except the last carries exactly `MOTION_CHUNK_BYTES = 1,420 − 32 −
36 = 1,352` bytes; the last carries `payload_total − chunk_index · 1,352`. A
complete chunk is therefore at most 1,420 bytes (`LAN_DATAGRAM_BYTES`). All
header fields except `chunk_index` must match between the chunks of one
`frame_id` (`MotionFieldChunk::same_field_as`); otherwise the receiver drops
the whole field.

The decompressed field is exactly `2B + ceil(B / 4)` bytes with
`B = eyes · grid_w · grid_h` (`motion_field_decoded_len`), at most
`MAX_MOTION_FIELD_DECODED = 65,536`; headers whose grid exceeds it are
rejected. With `encoding = 0` the field is sent as is, so `payload_total` must
equal that size. This crate does not decompress `encoding = 1` or interpret
vectors; `snail-ssw` does (RFC-0007 §2.1 has the payload layout and the
zero-run tokens).

With `HAS_DEPTH` the depth section follows (`motion_field_depth_len`, not
counted in that limit): one byte per 32-px block, then `ceil(B / 8)` bytes with
one bit per vector block. See RFC-0007 §2.3.

With `HAS_HANDS` the hands section goes next (`motion_field_hands_len`): one byte
of lag, 15 `f32` per hand, then two bitmaps of `ceil(B / 8)` bytes. See RFC-0007
§2.4.

With `HAS_PANELS` the panels section goes last (`motion_field_panels_len`): 18
`f32` for each of four panels, then three bitmaps of `ceil(B / 8)` bytes. See
RFC-0007 §2.5.

### SswTelemetry

48 bytes of cumulative, saturating headset counters, sent at 1 Hz:
`synth_frames`, `real_frames`, `skip_no_field`, `skip_scene_cut`,
`skip_revision`, `skip_ratio`, `skip_prev_mismatch`, `late_field`,
`chunks_rejected`, `warp_gpu_us_p50`, `warp_gpu_us_p95` (all `u32`), then
`field_lead_us_p50 i32` (negative when the field arrived late).

## v0.9 bidirectional audio

`AudioPacket` (`MessageType = 31`) carries one self-contained `5 ms` (or
`1..=7 ms`) PCM frame over UDP in a single datagram (`<= 1,420 B`). Downlink
frames (`direction = 0`, PC → Quest) require `AUDIO_V1` (`1<<10`); uplink
microphone frames (`direction = 1`, Quest → PC) require `MIC_V1` (`1<<11`).

Fixed 16-byte header (`AUDIO_PACKET_HEADER_LEN`), followed by
`frame_samples * channels * 2` little-endian `i16` PCM bytes:

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | monotonic per `(stream_id, direction)` |
| 4 | 4 | `stream_id u32` | nonzero `StreamId` |
| 8 | 1 | `direction u8` | `0` downlink (PC → Quest), `1` uplink mic (Quest → PC) |
| 9 | 1 | `codec u8` | `1` `PCM_S16LE` |
| 10 | 1 | `channels u8` | `1` (mono) or `2` (stereo) |
| 11 | 1 | `reserved u8` | `0` |
| 12 | 2 | `sample_rate_hz u16` | `48,000` |
| 14 | 2 | `frame_samples u16` | `48..=340` samples per channel (`240` = 5 ms default) |

## v0.9 in-VR desktop overlay

`DesktopOverlay` (`MessageType = 32`, `DESKTOP_OVERLAY_V1 = 1<<12`) controls an
in-VR virtual desktop quad composited over an active immersive VR stream. Open,
close and grab-release edges travel reliably on TCP; live repositioning travels
on UDP using the same monotonic `sequence` so stale datagrams cannot overwrite a
newer reliable state.

Fixed 45-byte payload (`DESKTOP_OVERLAY_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | monotonic across TCP and UDP |
| 4 | 4 | `source_id u32` | nonzero `Source::id`, or `0` to follow active monitor |
| 8 | 1 | `visible u8` | `0` hidden, `1` visible |
| 9 | 12 | `position [f32; 3]` | finite quad centre in headset LOCAL metres |
| 21 | 16 | `orientation [f32; 4]` | finite unit quaternion `[x, y, z, w]` when visible |
| 37 | 8 | `size [f32; 2]` | finite width/height in `(0.0, 20.0]` metres when visible |

## v0.10 native desktop layer

`DesktopLayerStream` (`MessageType = 33`, `DESKTOP_LAYER_V1 = 1<<13`, server
→ headset, TCP) starts, reconfigures or stops a second video stream that
carries the in-VR desktop. While it runs the server no longer composites the
`DesktopOverlay` quad into the eyes; the headset decodes the layer frames
itself and shows them on its own composition layer at the `DesktopOverlay`
pose. Layer frames are ordinary `VideoShard` datagrams whose `stream_id` is
the layer's, with their own video sequence. The headset asks for a layer
keyframe with `KeyframeRequest` carrying the layer's `stream_id` (also once its
decoder is ready, since TCP and UDP have no common order).

Fixed 30-byte payload (`DESKTOP_LAYER_STREAM_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | control sequence |
| 4 | 4 | `stream_id u32` | `0` = no layer stream; never the main stream |
| 8 | 4 | `config_revision u32` | nonzero with a stream, else `0` |
| 12 | 8 | `initial_frame_id u64` | first frame of this configuration |
| 20 | 1 | `codec u8` | `1` AVC or `2` HEVC; `0` without a stream (desktop layers never use `3` AV1: the server opens them as AVC or HEVC) |
| 21 | 1 | `reserved u8` | `0` |
| 22 | 2 | `width u16` | even, `64..=4096`; `0` without a stream |
| 24 | 2 | `height u16` | even, `64..=4096`; `0` without a stream |
| 26 | 4 | `source_id u32` | captured monitor, nonzero; `0` without a stream |

Without a stream every byte after `sequence` is zero. Settings 22
(`DESKTOP_RESOLUTION`, enum: native, 900p, 720p, 540p) and 23
(`DESKTOP_BITRATE_KBPS`, 2,000–50,000 step 1,000, default 30,000) size the desktop video of both
desktop mode and the layer; servers list them only to `DESKTOP_LAYER_V1` peers.

## v0.11 virtual keyboard

`KeyEvent` (`MessageType = 34`, `KEYBOARD_V1 = 1<<14`) carries one key press or
release from the headset's virtual keyboard (RFC-0009). It travels only on the
reliable TCP control stream so press/release pairs are never lost or reordered.
Modifiers are ordinary keys: a headset sends `KEY_LEFTSHIFT` down, the key down
and up, then `KEY_LEFTSHIFT` up.

Fixed 7-byte payload (`KEY_EVENT_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | monotonic per session |
| 4 | 2 | `key u16` | Linux evdev `KEY_*` code in `1..=0x2ff` (`MAX_KEY_CODE`) |
| 6 | 1 | `pressed u8` | `0` release, `1` press; other values are invalid |

A server ignores codes outside its allow-list (power, sleep, media and so on)
and injects keys only while desktop input is active (standalone desktop mode or
a visible in-VR desktop overlay). Releases are always honoured, and every held
key is released when desktop input stops or the session ends.

## v0.17 tracking control

With `TRACKING_V1 = 1<<20` negotiated, the headset's «Tracking» bubble picks
who feeds the game's body trackers (setting 38 `BODY_SOURCE`: `0` off, `1`
estimated, `2` SlimeVR, `3` Standable, `4` Meta [`v0.23`, `META_BODY_V1`]; setting 39 `BODY_AUTO_REAL`: switch to
SlimeVR when physical trackers appear, never back to the estimator), drives
SlimeVR and
edits body proportions. Servers list settings 38–39 only to `TRACKING_V1`
peers; older headsets keep using setting 24 (`0` stops the estimator, `3/6/8`
selects it). All three messages are reliable (TCP).

`TrackingCommand` (`MessageType = 46`, headset → PC), fixed 12-byte payload
(`TRACKING_COMMAND_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | nonzero; echoed by the answer |
| 4 | 1 | `kind u8` | `1` SlimeVR reset, `2` SlimeVR pause, `3` proportions get, `4` proportion set, `5` proportions reset, `6` status |
| 5 | 1 | `a u8` | reset: `0` yaw, `1` full, `2` mounting; pause: `0`/`1`; proportions: source `1` estimated / `2` SlimeVR; status: `0` |
| 6 | 1 | `b u8` | reset: delay `0..=10` s; set: part id; else `0` |
| 7 | 1 | reserved | `0` |
| 8 | 2 | `mm i16` | set: millimetres (lengths ≥ 0, offsets may be negative, \|mm\| ≤ 3000); else `0` |
| 10 | 2 | reserved | `0` |

`TrackingStatus` (`MessageType = 47`, PC → headset): a 12-byte header
(`TRACKING_STATUS_HEADER_LEN`) and `count` 6-byte trackers. Answers every
command except proportion requests (same `sequence`), and is sent
unsolicited (`sequence = 0`, at most twice a second) when the state changes:

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | answered command, or `0` |
| 4 | 1 | `result u8` | `0` report, `1` done, `2` failed, `3` unavailable, `4` busy, `5` unsupported |
| 5 | 1 | `source u8` | active source (setting 38) |
| 6 | 1 | `link u8` | `0` bridge disabled, `1` no SlimeVR, `2` poses only, `3` poses and control |
| 7 | 1 | `flags u8` | bit 0 paused, bit 1 resetting |
| 8 | 1 | `reset_kind u8` | with bit 1; else `0` |
| 9 | 1 | `reset_percent u8` | `0..=100` with bit 1; else `0` |
| 10 | 1 | `count u8` | `0..=16` |
| 11 | 1 | reserved | `0` |

Each tracker: `place u8` (`0` none, `1` head, `2` neck, `3` upper chest, `4`
chest, `5` waist, `6` hip, `7`/`8` left/right upper leg, `9`/`10` lower leg,
`11`/`12` foot, `13`/`14` upper arm, `15`/`16` lower arm, `17`/`18` hand,
`19`/`20` shoulder),
`health u8` (`0` disconnected, `1` ok, `2` busy, `3` error, `4` occluded,
`5` timed out, `6` held [`v0.23` Meta source only]), `battery u8` (`0..=100`, `255` unknown), reserved `u8`,
`tps u16`.

`BodyProportions` (`MessageType = 48`, PC → headset): a 12-byte header
(`BODY_PROPORTIONS_HEADER_LEN`: `sequence u32`, `result u8`, `source u8`,
`height_mm u16`, `count u8`, 3 reserved) and `count` 4-byte parts (`part u8`,
`flags u8` with bit 0 = derived from the height, `mm i16`), each part at most
once. It answers proportion requests and follows changes made elsewhere
(`sequence = 0`). Part ids: `1` head, `2` neck, `3` upper chest, `4` chest,
`5` waist, `6` hip, `7` hips width, `8` upper leg, `9` lower leg, `10` foot
length, `11` foot shift, `12` skeleton offset, `13` shoulders distance, `14`
shoulders width, `15` upper arm, `16` lower arm, `17` hand Y, `18` hand Z,
`19` elbow offset, `20` chest offset, `21` hip offset; estimator only: `22`
spine, `23` chest along spine, `24` ankle height, `25` shoulder drop.

## v0.16 estimated body tracking

The PC estimates virtual full-body trackers (waist, feet, knees, chest,
elbows) from the headset and controller poses and gives them to the game.
With `BODY_V1 = 1<<15` negotiated, the headset controls them with
`BodyCommand` and the PC reports their state with `BodyStatus`, both on TCP.
Servers list settings 24–28 only to `BODY_V1` peers.

`BodyCommand` (`MessageType = 35`, headset → PC), fixed 8-byte payload
(`BODY_COMMAND_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | nonzero; echoed by the answering `BodyStatus` |
| 4 | 1 | `request u8` | `1` calibrate, `2` recenter floor, `3` reset feet, `4` status, `5` reset Meta calibration (`v0.23`, `META_BODY_V1`) |
| 5 | 3 | reserved | `0` |

`BodyStatus` (`MessageType = 36`, PC → headset), fixed 12-byte payload
(`BODY_STATUS_LEN`). The PC sends one to answer every `BodyCommand` and one
whenever the state changes (unsolicited, `sequence = 0`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | answered command, or `0` |
| 4 | 1 | `result u8` | `0` report, `1` done, `2` failed, `3` body tracking off, `4` busy |
| 5 | 1 | `flags u8` | bit 0 calibrated, bit 1 calibrating; other bits `0` |
| 6 | 1 | `posture u8` | `0` unknown, `1` standing, `2` crouching, `3` sitting, `4` lying |
| 7 | 1 | `trackers u8` | configured set: `0` (off), `3`, `6` or `8` |
| 8 | 1 | `publishing u8` | trackers the game receives, `0..=8` |
| 9 | 1 | `calibrating_percent u8` | `0..=100`; `0` unless bit 1 is set |
| 10 | 2 | `height_mm u16` | body height (calibrated or configured), `0` if unknown |

A calibration takes a moment: the PC first answers with `result = 0` and
the calibrating flag, then sends `1` (done) or `2` (failed) with the same
`sequence`. Settings: 24 `BODY_TRACKING` (enum: off, 3, 6, 8), 25
`BODY_HEIGHT_CM` (0–220 step 1, 0 = from calibration, 1–119 rejected), 26
`BODY_SMOOTHING_PERCENT` (0–100 step 5), 27 `BODY_STEP_LENGTH_PERCENT`
(50–150 step 5), 28 `BODY_SIT_MODE` (enum: auto, always sitting, always
standing), 49 `BODY_PROFILE` (enum: standing, seated), 50 `BODY_FLOOR_STANDING`
and 51 `BODY_FLOOR_SEATED` (0–2000 mm step 1, 500 = the tracking floor).

`RecenterFloor` measures the floor of the profile in use with the lower
controller. The game sees the headset, the controllers and the trackers lowered
by that floor, so it always is the game's floor; the poses echoed to the headset
are not changed.

## v0.13 Space drag

`SPACE_DRAG_V1 = 1<<17`. No new messages. Both hellos advertise it; only then the
headset may set two synthetic bits in the left controller's `ControllerState.buttons`
(pressed half): `SPACE_DRAG_HOLD = 1<<10` (level while the Menu button drags the
world) and `SPACE_DRAG_RESET = 1<<11` (level held 250 ms after a double tap; the PC
resets on the rising edge). Without the capability a receiver clears both bits.
The PC strips them before mapping buttons for games. Bit `1<<15` stays reserved.

## v0.12 Streamers: clip replay buffer and OBS mirror

`STREAMERS_V1 = 1<<16` (RFC-0010). The server keeps the clip replay buffer, writes
the clip files and serves the OBS mirror; the headset only controls them. Both
features are off until the user turns them on. Bit `1<<15`, tags 35–36 and
settings 24–28 are left for the estimated body trackers.

`ClipCommand` (`MessageType = 37`, headset → server, reliable control stream only),
fixed 8-byte payload (`CLIP_COMMAND_LEN`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | echoed by the answering `StreamersStatus` |
| 4 | 1 | `action u8` | `1` save clip, `2` status report; other values are invalid |
| 5 | 3 | reserved | zero |

`StreamersStatus` (`MessageType = 38`, server → headset), fixed 24-byte payload
(`STREAMERS_STATUS_LEN`). Sent once after the handshake, at most twice a second
while a field changes, and as the answer to every `ClipCommand` (a save gets
`Accepted` right away and then `Saved` or `Failed` with the same sequence):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | answered command, `0` when unsolicited |
| 4 | 1 | `result u8` | `0` report, `1` saved, `2` failed, `3` empty, `4` disabled, `5` busy, `6` accepted |
| 5 | 1 | `flags u8` | `1` recording, `2` mirror listening, `4` OBS connected, `8` paused, `16` saving; other bits invalid |
| 6 | 1 | `codecs u8` | clip codecs available on the PC: `1` H.264, `2` HEVC, `4` AV1; other bits invalid |
| 7 | 1 | reserved | zero |
| 8 | 4 | `buffered_ms u32` | video held by the replay buffer |
| 12 | 4 | `ram_kib u32` | memory held by the replay buffer |
| 16 | 4 | `last_clip_ms u32` | length of the last saved clip, `0` if none |
| 20 | 2 | `mirror_fps_x10 u16` | frames per second delivered to OBS × 10 |
| 22 | 2 | `saved_clips u16` | clips saved since the server started, saturating |

Settings, listed only to `STREAMERS_V1` peers, all `Live`:

| ID | Name | Kind | Options / default |
| ---: | --- | --- | --- |
| 29 | `CLIPS_ENABLED` | Bool | **off** |
| 30 | `CLIP_SECONDS` | Enum | 10, 15, 20, **30**, 45, 60, 90, 120, 180, 240, 300 s |
| 31 | `CLIP_QUALITY` | Enum | normal, **high**, maximum |
| 32 | `CLIP_MIC` | Bool | **off** |
| 33 | `MIRROR_ENABLED` | Bool | **off** |
| 34 | `SPECTATOR_RESOLUTION` | Enum | 720p, **1080p**, 1440p |
| 35 | `SPECTATOR_VIEW` | Enum | **16:9**, full eye |
| 36 | `CLIP_CODEC` | Enum | **H.264**, HEVC, AV1 |

Setting 37, `CONTROLLER_SAFEGUARDS` (Bool, **off**, `Live`), needs no capability
bit: a server that does not list it has no such setting, and the headset hides
the row. When on, the server holds a controller whose tracking is lost (body-locked,
at most 1 m from the head, velocities zero) instead of forwarding Meta's
extrapolation. A hold longer than 2 s is flagged to `snail-vrclient` with
`PoseSample::is_long_hold`, which needs no wire change.

Settings 41 and 42 carry the headset's sleep mode to the PC, without a
capability bit either:

| ID | Name | Kind | Values |
| ---: | --- | --- | --- |
| 41 | `SLEEP_SCALE_PERCENT` | U32, step 1 | **0** off, 20–100 render scale in percent (1–19 rejected) |
| 42 | `SLEEP_FPS_CAP` | U32, step 1 | **0** off, 10–144 frames per second of a VR game (1–9 rejected) |

Both are `Live` and belong to the session: the server never saves them and sets
them back to 0 when the session ends or another begins, so the headset asks
again after a reconnection. 41 only lowers the user's own scale (settings 2 and
8 keep their values and come back with 0). 42 paces the game in whole display
refreshes, so 30 fps at 72 Hz is 24; the desktop is never capped.

Setting 40 (`SHARPNESS_PERCENT`, `U32`, 0–100 step 5, default 0, `Live`) needs
no capability bit and controls explicit Contrast Adaptive Sharpening (CAS).

## v0.14 live headset optics

With `OPTICS_V1 = 1<<18`, the headset reports its measured OpenXR IPD and
per-eye FOV over TCP via `HeadsetOptics` (`MessageType = 40`, fixed 40-byte
payload `HEADSET_OPTICS_LEN`): `sequence u32`, `ipd_meters f32`,
`left_fov_rad [f32; 4]`, `right_fov_rad [f32; 4]`.

## v0.15 extended overlay telemetry

With `OVERLAY_EX_V1 = 1<<19`, both peers may exchange five reliable messages:

| Message | Tag | Ordered payload fields | Size |
| --- | ---: | --- | ---: |
| HostTelemetry | 41 | `sequence u32`, `cpu_percent u8`, `gpu_percent u8`, `vram_used_mb u16`, `vram_total_mb u16`, `host_fps_tenths u16`, `media_flags u8`, `media_volume_pct u8`, `tracker_count u8`, `u8`-prefixed `media_title` (≤80), `media_artist` (≤64), `media_app` (≤32) | 18–194 |
| MediaCommand | 42 | `sequence u32`, `action u8`, `value u8` | 6 |
| VrNotification | 43 | `sequence u32`, `id u32`, `timeout_ms u16`, `urgency u8` (0–2), `u8`-prefixed `app_name` (≤32), `title` (≤96), `body` (≤220) | 14–362 |
| ChatboxText | 44 | `sequence u32`, `flags u8`, `u8`-prefixed `text` (≤144) | 6–150 |
| DesktopLayerStatus | 45 | `sequence u32`, `stream_id u32`, `state u8` | 9 |

Percentages accept `0..=100` or `255` (unknown). `media_flags` uses bits 0–3
(`HAS_MEDIA`, `PLAYING`, `MUTED`, `CAN_CONTROL`); `chatbox_text.flags` uses bits
0–3 (`SEND_IMMEDIATELY`, `PLAY_SFX`, `TYPING_ON`, `TYPING_OFF`).

## v0.18 optical hand tracking

With `HAND_TRACKING_V1 = 1<<21`, the headset sends `HandTracking`
(`MessageType = 49`, UDP, latest wins) with an 18-byte header
(`HAND_TRACKING_HEADER_LEN`: `sequence u32`, `pose_time Timestamp` in Headset
domain, `reference_space_generation u32` nonzero, `hand_mask u8` bit 0 left /
bit 1 right) followed by 0–2 serialized `HandTrackingHand` records
(`HAND_STATE_WIRE_LEN = 401` bytes each: `flags u8`, `pinch_strength [u8; 4]`,
`wrist_position [f32; 3]`, `wrist_orientation [f32; 4]`,
`valid_joint_mask u32`, and 26 `CompactHandJoint` entries of `i16[3]` relative
position in tenths of a millimetre + `i16[4]` Q15 local orientation). Maximum
payload: 820 bytes (`MAX_HAND_TRACKING_PAYLOAD_BYTES`).

Setting 43 (`HAND_TRACKING`, `Bool`, default on, `Live`) is listed only to
`HAND_TRACKING_V1` peers.

## v0.19 user presence

`USER_PRESENCE_V1 = 1<<22`. No new messages. Assigns `PoseFlags::USER_ABSENT =
1<<8` on the head pose only (invalid below v0.19 and on controllers) when the
headset proximity sensor detects the user is not wearing the HMD.

## v0.20 foveated encoding

`FOVEATED_ENCODING_V1 = 1<<23`. No new messages. From v0.20 `StreamStart`
appends a 25-byte suffix (`STREAM_FOVEATION_LEN = 1 + 6 * 4`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 1 | `curve u8` | `0` none (all parameters must be zero bits), `1` `FOVEATION_CURVE_V1` |
| 1 | 8 | `center_left [f32; 2]` | left-eye fovea center |
| 9 | 8 | `center_right [f32; 2]` | right-eye fovea center |
| 17 | 8 | `edge_ratio [f32; 2]` | edge compression ratio |

Desktop `StreamStart` messages must set `curve = 0`. Setting 44
(`FOVEATED_ENCODING`, `Enum`: `0` off, `1` subtle, `2` balanced, `3`
aggressive) is listed only to `FOVEATED_ENCODING_V1` peers.

## v0.21 fast shard NACK

`FAST_NACK_V1 = 1<<24`. Adds `VideoNack` (`MessageType = 50`, headset → PC,
UDP, best effort), with a 17-byte header (`VIDEO_NACK_HEADER_LEN`) followed by
`count` (`1..=4`, `MAX_NACK_SHARDS`) strictly ascending `u16` shard indices
(19–25 bytes total):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | request sequence |
| 4 | 4 | `stream_id u32` | nonzero stream generation |
| 8 | 8 | `frame_id u64` | incomplete frame |
| 16 | 1 | `count u8` | `1..=4` |
| 17 | `2*count` | `shard_indices [u16]` | strictly ascending `VideoShard` indices |

## v0.22 wired TCP realtime transport

`WIRED_TCP_V1 = 1<<25`. No new messages. Permits realtime datagrams to ride
over TCP for headsets tethered with `adb reverse`. Servers offer this bit only
over a loopback control connection.

## v0.23 Meta body tracking

`META_BODY_V1 = 1<<26` (`XR_FB_body_tracking` +
`XR_META_body_tracking_full_body`). Adds two headset → PC messages carrying the
17-joint Meta body set (`META_BODY_JOINT_COUNT = 17`), extends setting 38
(`BODY_SOURCE`) with value `4` (`Meta`), adds settings 45–47, adds
`BodyRequest::ResetCalibration = 5`, and adds `TrackerHealth::Held = 6`.

Unit quaternions use `PackedQuat` (4 bytes, "smallest three": top 2 bits select
largest component index, remaining 3 components packed as 10-bit values in
`0..=1022` with center `511`, covering `±1/√2`, error < 0.25°).

`BodyJoints` (`MessageType = 51`, UDP, latest wins), exact 314-byte payload
(`BODY_JOINTS_LEN = 25 + 17 * 17`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | datagram sequence |
| 4 | 9 | `pose_time Timestamp` | Headset clock domain |
| 13 | 4 | `reference_space_generation u32` | nonzero |
| 17 | 1 | `flags u8` | bit 0 `ACTIVE`, bit 1 `PAUSED` (never both set); other bits 0 |
| 18 | 1 | `confidence u8` | `0..=100` |
| 19 | 4 | `skeleton_changed_count u32` | increments when a new `BodySkeleton` follows |
| 23 | 1 | `fidelity u8` | `0` unknown, `1` low, `2` high (IOBT) |
| 24 | 1 | `calibration u8` | `0` unknown, `1` valid, `2` calibrating, `3` invalid |
| 25 | 289 | `joints [BodyJoint; 17]` | each 17 B: `position [f32; 3]`, `orientation PackedQuat (u32)`, `flags u8` (`BODY_JOINT_*` bits 0–3) |

`BodySkeleton` (`MessageType = 52`, TCP reliable), exact 280-byte payload
(`BODY_SKELETON_LEN = 8 + 17 * 16`):

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | nonzero reliable control sequence |
| 4 | 4 | `skeleton_changed_count u32` | matching `BodyJoints.skeleton_changed_count` |
| 8 | 272 | `joints [BodySkeletonJoint; 17]` | each 16 B: `position [f32; 3]`, `orientation PackedQuat (u32)` |

Settings listed only to `META_BODY_V1` peers (all `Live`):

| ID | Name | Kind | Options / default |
| ---: | --- | --- | --- |
| 45 | `BODY_META_FIDELITY` | Bool | **on** (camera IOBT high fidelity) |
| 46 | `BODY_META_SUPERVISOR` | Enum | `0` off, `1` stable, `2` **balanced**, `3` responsive |
| 47 | `BODY_META_LEG_LOCK` | Enum | `0` **off**, `1` lying, `2` always |

Note: `BodyCommand` with `BodyRequest::ResetCalibration = 5`, `TrackingStatus`
with `source = 4`, and `TrackerHealth::Held = 6` are rejected when encoding or
decoding sessions with `minor < 23`.

## v0.30 VR game launcher

`GAME_LAUNCHER_V1` (`1<<33`), reliable control channel. The headset only names a
listed app id: commands and paths never travel.

`GameList` (tag 55, PC → headset), on connecting and on any change:

| Field | Type | Notes |
| --- | --- | --- |
| sequence | `u32` | |
| flags | `u8` | bit 0: a VR game is connected now; others 0 |
| count | `u8` | 0–3, newest first |
| per game: app id | `u32` | Steam's, nonzero, unique in the list |
| icon | `u64` | FNV-1a 64 of the PNG; 0 without icon |
| minutes ago | `u32` | since it was played, when sent |
| name length, name | `u8`, UTF-8 | 1–64 bytes, no control characters |

`GameIcon` (tag 56, PC → headset), pieces in order after a request: sequence
`u32`, icon `u64`, total bytes `u32` (1–65536), offset `u32` (multiple of 480),
data length `u16` and data (480 bytes, or what is left).

`GameRequest` (tag 57, headset → PC): sequence `u32`, action `u8` (1 icon,
2 launch), value `u64` (icon hash or app id, nonzero).

`GameLaunchStatus` (tag 58, PC → headset), on any change and after every launch
request: sequence `u32`, state `u8` (0 idle, 1 opening, 2 open in VR, 3 failed),
app id `u32` (0 only when idle), reason `u8` (0 unless failed: 1 Steam did not
run, 2 not started, 3 not in VR, 4 another game is open, 5 not listed).

## v0.31 Presentation telemetry

`ClientTelemetry` (tag 16) grows by two `TelemetryQuantiles` (42 bytes each),
after the battery suffix of v0.24. No capability: the negotiated minor decides.

| Field | Meaning |
| --- | --- |
| decoded to selected | from the end of decoding to the refresh that chose the frame |
| selected to display | from that choice to the `predictedDisplayTime` of the refresh |

`source-mapped-to-present` still ends when the frame is chosen; adding the
second field gives the latency up to the display. Both are empty when unknown,
and encoding a non-empty one in a session below v0.31 is an error.

## v0.33 Reed-Solomon parity and resend maps

`REED_SOLOMON_VIDEO_FEC = 1<<37`. `VideoShard` keeps its layout; only the
meaning of the parity shards changes, and only when both peers offer the bit
and `INTERLEAVED_VIDEO_FEC`. With `K` data and `P` parity shards there are
`B = min(ceil(K / 64), P)` blocks. Data shard `i` is column `i / B` of block
`i % B`, and parity shard `j` is row `j / B` of block `j % B`. Arithmetic is in
GF(2^8) with the polynomial `0x11d`; each parity byte is the sum of the bytes at
the same offset of the data shards of its block, each times
`1 / ((128 + row) xor column)`. A short last shard counts as padded with zeros.
A block may not have more than 128 shards of either kind.

`FAST_NACK_V2 = 1<<38`. Adds `VideoNackMap` (tag 61, headset → PC, UDP, best
effort), at most two per frame:

| Offset | Size | Field | Rule |
| ---: | ---: | --- | --- |
| 0 | 4 | `sequence u32` | request sequence |
| 4 | 4 | `stream_id u32` | nonzero stream generation |
| 8 | 8 | `frame_id u64` | incomplete frame |
| 16 | 2 | `first_shard u16` | first data shard asked for |
| 18 | 1 | `length u8` | `1..=64` |
| 19 | `length` | `map` | bit `b` of byte `n` is shard `first_shard + 8n + b`; the first bit is set and the last byte is nonzero |

## v0.34 Recovery without a keyframe

`FRAME_RECOVERY_V1 = 1<<39`. Only with it may the PC set `FrameFlags` bit
`1<<5` (recovery) in a `VideoShard`, as an answer to a `KeyframeRequest` whose
`last_good_frame` is not zero. The frame predicts from that frame or an older
one and from nothing sent later, so the headset decodes it although frames
before it are missing. To keep that promise:

- The headset keeps the pictures of its decoder after a loss, and decodes
  nothing between `last_good_frame` and the recovery frame or a keyframe.
- When its decoder no longer has those pictures, it asks with
  `last_good_frame = 0`, drops recovery frames and waits for a keyframe.

Several frames in a row may carry the bit; any of them is enough.

## LAN discovery (UX-6)

Discovery datagrams are not session messages: they have their own magic and
format byte and no 32-byte envelope, so any build reads any other build's
beacon. Both kinds use UDP port **39450** (`DISCOVERY_PORT`), little-endian
integers and at most 512 bytes.

- The PC broadcasts a beacon to `255.255.255.255:39450` once per second.
- The headset broadcasts a probe once per second; every PC answers with a
  unicast beacon to the probe's source. This path still works on devices that
  do not deliver incoming broadcasts to the app.
- The receiver takes the PC's address from the datagram source, never from
  the payload.

Shared 16-byte header:

| Offset | Field | Type | Notes |
| ---: | --- | --- | --- |
| 0 | magic | `[u8;4]` | `SNXD` |
| 4 | format | `u8` | `1`; `0` is invalid |
| 5 | kind | `u8` | `1` probe, `2` beacon; others are dropped |
| 6 | flags | `u16` | beacon bit 0: busy (a headset is connected); unknown bits ignored |
| 8 | protocol major | `u16` | |
| 10 | oldest minor | `u16` | oldest session minor the sender negotiates |
| 12 | newest minor | `u16` | newest session minor; `oldest > newest` is invalid |
| 14 | reserved | `u16` | written as 0, ignored |

A format-1 probe is exactly the header. A beacon continues:

| Offset | Field | Type | Notes |
| ---: | --- | --- | --- |
| 16 | server ID | `[u8;16]` | random, stable per installation (`~/.config/snailxr/server_id`) |
| 32 | control port | `u16` | TCP, nonzero |
| 34 | realtime port | `u16` | UDP, nonzero |
| 36 | name length | `u8` | 1–64 |
| 37 | name | UTF-8 | no control characters |

Later formats only **append** fields and flag bits: a reader accepts any
format ≥ 1, ignores bytes after the fields it knows and never reuses a kind.
The headset computes the version it would negotiate from both windows
(`ProtocolWindow::newest_common`) and lists incompatible PCs last.

See [COMPATIBILITY.md](COMPATIBILITY.md) for the rules every protocol change
must follow.
