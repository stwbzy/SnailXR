//! SnailXR M2 message contracts.

use snail_core::{FoveationParams, FrameId, HeadsetOptics, SessionId, TimestampNs};

use crate::audio::{AudioCodecId, AudioDirection};
use crate::desktop::{PointerButtonId, Source, StreamContent};
use crate::list::WireList;
use crate::settings::{SettingDescriptor, SettingEntry, SettingResult};
use crate::ssw::{
    motion_field_decoded_len, motion_field_depth_len, motion_field_hands_len,
    motion_field_panels_len, MotionFieldEncoding, MotionFieldFlags,
};
use crate::types::{
    CodecId, ColorDepth, ControllerState, DisconnectReason, EndpointCapabilities, FrameFlags,
    FrameMetadata, KeyframeReason, ProtocolVersion, Sequence, StreamId,
    StreamProtocolConfiguration, StreamStopReason, TrackedPose,
};

/// First handshake message, sent before a session ID has been assigned.
///
/// `sequence` is the first reliable-control sequence chosen by the client.
/// This message has no timestamp because ordering and retry are control-channel
/// concerns. A malformed or incompatible hello rejects the handshake.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClientHello<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Version the client proposes. It must equal the envelope version.
    pub version: ProtocolVersion,
    /// UTF-8 diagnostic name, limited to [`crate::MAX_CLIENT_NAME_BYTES`].
    pub client_name: &'a str,
    /// Transport- and runtime-neutral endpoint capabilities.
    pub capabilities: EndpointCapabilities,
}

/// Handshake acceptance and session assignment from the server.
///
/// Duplicate messages with the same control sequence and session ID are
/// idempotent. A client must discard any prior session state before accepting a
/// different nonzero session ID.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ServerHello {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Version selected for this session.
    pub accepted_version: ProtocolVersion,
    /// Full session identity, also present in the common envelope.
    pub session_id: SessionId,
    /// Capabilities offered by the server.
    pub capabilities: EndpointCapabilities,
}

/// Liveness sample for an established session.
///
/// Sequence numbers belong to the heartbeat stream. `local_time` is monotonic
/// in the sender's clock and is not directly comparable to the peer's clock.
/// Missing heartbeats contribute to a configurable timeout; they are not
/// retransmitted as stale samples.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Heartbeat {
    /// Heartbeat stream sequence.
    pub sequence: Sequence,
    /// Sender-local monotonic send time.
    pub local_time: TimestampNs,
}

/// First half of a four-timestamp clock synchronization exchange.
///
/// `t1` is captured by the headset at the documented transport-send boundary.
/// A request may be dropped; a later sequence supersedes it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockSyncRequest {
    /// Synchronization exchange sequence.
    pub sequence: Sequence,
    /// Headset-local request send time.
    pub t1: TimestampNs,
}

/// Server timestamps for a clock synchronization request.
///
/// The response echoes `sequence` and `t1`; `t2` and `t3` use the PC clock.
/// The headset records `t4` locally on receipt. Invalid domains or `t3 < t2`
/// reject the sample. Lost responses are not retransmitted after a newer probe.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockSyncResponse {
    /// Synchronization exchange sequence.
    pub sequence: Sequence,
    /// Echoed headset request send time.
    pub t1: TimestampNs,
    /// PC-local receive time.
    pub t2: TimestampNs,
    /// PC-local response send time.
    pub t3: TimestampNs,
}

/// Completes a four-timestamp exchange for consumers on the PC.
///
/// The headset records `t4` at the transport-receive boundary and publishes the
/// complete immutable sample. Both endpoints can then run the same estimator.
/// This timing-stream message is replaceable: loss is recovered by a later
/// sequence rather than retransmitting a stale sample. Introduced in v0.2.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockSyncComplete {
    /// Sequence shared by the three messages in this exchange.
    pub sequence: Sequence,
    /// Headset-local request send time.
    pub t1: TimestampNs,
    /// PC-local request receive time.
    pub t2: TimestampNs,
    /// PC-local response send time.
    pub t3: TimestampNs,
    /// Headset-local response receive time.
    pub t4: TimestampNs,
}

/// Latest-state tracking snapshot from the headset.
///
/// Tracking sequences form their own unreliable stream. Receivers process a
/// packet only when it is newer than the last accepted sequence. All times use
/// the headset clock: `observed_time` is the local acquisition boundary,
/// `pose_time` is when the returned poses are valid, and
/// `target_display_time` is the intended display target. Missing packets are
/// not retransmitted; the newest valid snapshot replaces older state.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TrackingPacket {
    /// Tracking stream sequence.
    pub sequence: Sequence,
    /// Time the headset obtained this snapshot.
    pub observed_time: TimestampNs,
    /// Evaluation time represented by the included poses.
    pub pose_time: TimestampNs,
    /// Headset display time for which tracking was requested.
    pub target_display_time: TimestampNs,
    /// Nonzero generation of the shared reference-space interpretation.
    ///
    /// This is `None` only when a v0.1-v0.3 packet is decoded. Encoding v0.4
    /// requires `Some(nonzero)`; older envelope versions require `None` so the
    /// encoder cannot silently discard spatial provenance.
    pub reference_space_generation: Option<u32>,
    /// Head pose.
    pub head: TrackedPose,
    /// Up to two primary controller snapshots without heap allocation.
    pub controllers: [Option<ControllerState>; 2],
}

/// Graceful or diagnostic end of an established session.
///
/// This reliable-control message is idempotent. Receipt closes the matching
/// session generation and releases its in-flight data; stale-session messages
/// remain invalid.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Disconnect {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Reason supplied to the peer.
    pub reason: DisconnectReason,
}

/// Reliable request to create one stream generation.
///
/// The receiver validates the configuration against negotiated capabilities
/// and answers with [`StreamReady`]. Duplicate control sequences are
/// idempotent. Video must not begin until the matching revision is ready.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamStart {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Fresh nonzero ID, never reused within the session.
    pub stream_id: StreamId,
    /// Nonzero configuration revision.
    pub config_revision: u32,
    /// First frame ID that may use this stream.
    pub initial_frame_id: FrameId,
    /// Negotiated stream configuration.
    pub configuration: StreamProtocolConfiguration,
    /// What the stream shows. Sent from v0.7; older sessions decode it as
    /// [`StreamContent::Immersive`] and cannot encode anything else.
    pub content: StreamContent,
    /// Warp applied to every frame of this revision; `None` is a linear
    /// image. Sent from v0.20 and only `Some` for sessions that negotiated
    /// `FOVEATED_ENCODING_V1`, never for desktop content.
    pub foveation: Option<FoveationParams>,
    /// Coded color bit depth of every frame of this revision (`v0.25`).
    /// Sessions below v0.25 decode this as [`ColorDepth::Bit8`] and reject
    /// [`ColorDepth::Bit10`]. Never [`ColorDepth::Bit10`] for AVC/H.264.
    pub color_depth: ColorDepth,
}

/// Reliable acknowledgement that a stream configuration is ready.
///
/// A sender may begin video only after this message matches both the stream ID
/// and revision. Duplicate acknowledgements are harmless.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamReady {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Stream generation being acknowledged.
    pub stream_id: StreamId,
    /// Configuration revision ready for decoding.
    pub config_revision: u32,
}

/// One independently validated fragment of an encoded frame.
///
/// Video sequences form an unreliable stream and detect loss/reordering; they
/// do not request automatic retransmission. `fragment_offset` and
/// `encoded_frame_len` permit deterministic placement into bounded assembly
/// storage. Metadata is repeated in every fragment so identity, revision, and
/// deadline remain available when fragment zero is lost. `payload` borrows the
/// receive buffer on decode, enabling a future bounded zero-copy handoff.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct VideoPacket<'a> {
    /// Video packet sequence.
    pub sequence: Sequence,
    /// Stream generation that owns the frame.
    pub stream_id: StreamId,
    /// Frame identity, timing, rendering provenance, and dependency flags.
    pub metadata: FrameMetadata,
    /// Zero-based fragment index.
    pub packet_index: u16,
    /// Total fragment count, bounded by the wire contract.
    pub packet_count: u16,
    /// Byte offset in the complete encoded frame.
    pub fragment_offset: u32,
    /// Total encoded frame size in bytes.
    pub encoded_frame_len: u32,
    /// Borrowed encoded bytes, limited to [`crate::MAX_VIDEO_DATA_BYTES`].
    pub payload: &'a [u8],
}

/// Compact `v0.5` source or XOR-parity shard for one encoded video frame.
///
/// Full [`FrameMetadata`] (`97` bytes) is serialized once at the front of the
/// logical source buffer `[FrameMetadata || encoded_frame_bytes]`, removing the
/// repeated pose/timestamp overhead from every fragment while allowing XOR
/// parity shards to reconstruct lost metadata as well as encoded video.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoShardPacket<'a> {
    /// Video packet sequence.
    pub sequence: Sequence,
    /// Stream generation that owns the frame.
    pub stream_id: StreamId,
    /// Frame identity.
    pub frame_id: FrameId,
    /// Nonzero configuration revision that encoded this frame.
    pub config_revision: u32,
    /// Requested display time in [`snail_core::ClockDomain::Headset`].
    pub target_display_time: TimestampNs,
    /// Frame dependency/discontinuity flags.
    pub flags: FrameFlags,
    /// Total byte length of `[FrameMetadata (97 B) || encoded_frame_bytes]`.
    pub payload_total_len: u32,
    /// Uniform shard stride in bytes (`1..=crate::MAX_VIDEO_SHARD_BYTES`).
    pub shard_bytes: u16,
    /// Source shard count (`K >= 1`).
    pub data_shards: u16,
    /// XOR FEC parity shard count (`M >= 0`).
    pub parity_shards: u16,
    /// Maximum data shards protected per interleaved parity group (`0` iff `parity_shards == 0`).
    pub group_size: u8,
    /// Zero-based shard index (`0..K` = data, `K..K+M` = XOR parity).
    pub shard_index: u16,
    /// Borrowed shard payload bytes (`1..=shard_bytes`).
    pub payload: &'a [u8],
}

impl VideoShardPacket<'_> {
    /// Returns whether this shard carries systematic XOR parity instead of source data.
    pub const fn is_parity(&self) -> bool {
        self.shard_index >= self.data_shards
    }
}

/// Coalescible request for an independently decodable frame.
///
/// Reliable-control sequences make duplicates detectable. A sender should
/// coalesce repeated requests and resume at a suitable keyframe; this protocol
/// message does not mandate retransmitting expired video.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyframeRequest {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Stream generation needing recovery.
    pub stream_id: StreamId,
    /// Recovery trigger.
    pub reason: KeyframeReason,
    /// Last frame known to have decoded correctly.
    pub last_good_frame: FrameId,
}

/// Most shards one [`VideoNack`] can ask for.
pub const MAX_NACK_SHARDS: usize = 4;

/// Headset request to resend a few missing data shards of one recent frame
/// (`v0.21`, `FAST_NACK_V1`).
///
/// Best effort on the unreliable channel: the server resends what it still
/// holds and stays silent otherwise, so the headset bounds its own wait.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoNack {
    /// Request sequence number.
    pub sequence: Sequence,
    /// Video stream generation that owns the frame.
    pub stream_id: StreamId,
    /// Incomplete frame.
    pub frame_id: FrameId,
    /// Used entries of `shard_indices`, `1..=MAX_NACK_SHARDS`.
    pub count: u8,
    /// Ascending [`VideoShardPacket::shard_index`] values; unused slots are zero.
    pub shard_indices: [u16; MAX_NACK_SHARDS],
}

impl VideoNack {
    /// The requested shard indices.
    pub fn shards(&self) -> &[u16] {
        &self.shard_indices[..usize::from(self.count).min(MAX_NACK_SHARDS)]
    }
}

/// Longest [`VideoNackMap::map`].
pub const MAX_NACK_MAP_BYTES: usize = 64;

/// Headset request to resend any number of data shards of one recent frame
/// (`v0.33`, `FAST_NACK_V2`). Best effort, like [`VideoNack`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoNackMap<'a> {
    /// Request sequence number.
    pub sequence: Sequence,
    /// Video stream generation that owns the frame.
    pub stream_id: StreamId,
    /// Incomplete frame.
    pub frame_id: FrameId,
    /// The first shard asked for.
    pub first_shard: u16,
    /// Bit `b` of byte `n` asks for shard `first_shard + 8 * n + b`. Starts
    /// with a set bit, ends with a nonzero byte, `1..=MAX_NACK_MAP_BYTES`.
    pub map: &'a [u8],
}

impl<'a> VideoNackMap<'a> {
    /// The map for these ascending shards, written in `map`: its first shard
    /// and its length. Shards too far from the first one are left out.
    pub fn fill(shards: &[u16], map: &mut [u8; MAX_NACK_MAP_BYTES]) -> Option<(u16, usize)> {
        let first = *shards.first()?;
        let mut length = 0;
        *map = [0; MAX_NACK_MAP_BYTES];
        for shard in shards {
            let bit = usize::from(shard.checked_sub(first)?);
            let Some(byte) = map.get_mut(bit / 8) else {
                break;
            };
            *byte |= 1 << (bit % 8);
            length = bit / 8 + 1;
        }
        Some((first, length))
    }

    /// The requested shard indices, ascending.
    pub fn shards(self) -> impl Iterator<Item = u16> + 'a {
        let bits =
            (0..self.map.len() * 8).filter(move |bit| self.map[bit / 8] >> (bit % 8) & 1 != 0);
        bits.filter_map(move |bit| self.first_shard.checked_add(bit as u16))
    }
}

/// Replaceable cumulative observation of one unreliable video stream.
///
/// Feedback is transport-neutral and does not request retransmission. A newer
/// `sequence` completely supersedes an older snapshot for the same stream.
/// Counters are cumulative from the beginning of the stream generation so a
/// dropped feedback datagram does not create a telemetry hole. `packet_shortfall`
/// is the current derived deficit and may decrease if reordered packets arrive.
/// Policy layers may derive windows from successive accepted snapshots.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VideoFeedback {
    /// Feedback-stream sequence number.
    pub sequence: Sequence,
    /// Video stream generation described by this snapshot.
    pub stream_id: StreamId,
    /// Headset-local time at which the snapshot was produced.
    pub observed_time: TimestampNs,
    /// Video packet positions expected through the highest observed sequence.
    pub expected_packets: u64,
    /// Valid video datagrams observed, including classified duplicates.
    pub received_packets: u64,
    /// Receiver-computed packet deficit after accounting for known duplicates.
    pub packet_shortfall: u64,
    /// Packet duplicates classified by the receiver.
    pub duplicate_packets: u32,
    /// Older packet sequences classified by the receiver.
    pub reordered_packets: u32,
    /// Frames assembled completely.
    pub completed_frames: u64,
    /// Incomplete, expired, or capacity-evicted frames.
    pub dropped_frames: u64,
    /// Largest forward video-sequence gap observed before reordering is resolved.
    pub maximum_sequence_gap: u32,
}

impl VideoFeedback {
    /// Cumulative deficit as parts per million of expected packet positions.
    pub fn packet_shortfall_ppm(self) -> u32 {
        if self.expected_packets == 0 {
            return 0;
        }
        let scaled = u128::from(self.packet_shortfall) * 1_000_000;
        u32::try_from(scaled / u128::from(self.expected_packets)).unwrap_or(u32::MAX)
    }
}

/// Best-effort controller haptic vibration pulse sent from PC server to headset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HapticFeedback {
    /// Channel sequence number.
    pub sequence: Sequence,
    /// Target controller identity (`LEFT` or `RIGHT`).
    pub controller_id: snail_core::ControllerId,
    /// Pulse duration in nanoseconds (`0` for shortest hardware pulse).
    pub duration_ns: u64,
    /// Target vibration frequency in Hz (`0.0` for runtime default).
    pub frequency_hz: f32,
    /// Normalized vibration amplitude in `0.0..=1.0`.
    pub amplitude: f32,
}

/// Reliable request to stop one stream while preserving the session.
///
/// The command is idempotent. The receiver discards incomplete data for this
/// stream ID and must not reinterpret delayed packets as a later stream.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamStop {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Stream generation to stop.
    pub stream_id: StreamId,
    /// Stop reason.
    pub reason: StreamStopReason,
}

/// Quantile summary for one telemetry stage in nanoseconds.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct TelemetryQuantiles {
    /// Total observations recorded during this stream generation.
    pub total_observations: u64,
    /// Number of recent samples retained for percentile computation.
    pub retained_observations: u16,
    /// Minimum retained duration in nanoseconds.
    pub minimum_ns: i64,
    /// Median retained duration in nanoseconds.
    pub p50_ns: i64,
    /// 95th percentile retained duration in nanoseconds.
    pub p95_ns: i64,
    /// Maximum retained duration in nanoseconds.
    pub maximum_ns: i64,
}

/// Bitmask constant for the `v0.24` headset battery flags byte in [`ClientTelemetry`].
pub const BATTERY_FLAG_CHARGING: u8 = 1 << 0;

/// Replaceable periodic headset-to-PC stage latency summary (`v0.5`; battery suffix in `v0.24`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClientTelemetry {
    /// Telemetry-stream sequence number.
    pub sequence: Sequence,
    /// Video stream generation described by this telemetry snapshot.
    pub stream_id: StreamId,
    /// Headset-local time at which the snapshot was produced.
    pub observed_time: TimestampNs,
    /// Best accepted clock-sync RTT in nanoseconds (`0` when unknown).
    pub rtt_ns: u64,
    /// Conservative clock mapping uncertainty in nanoseconds (`0` when unknown).
    pub clock_uncertainty_ns: u64,
    /// Frames dropped at headset presentation due to missed target display time.
    pub presentation_late_drops: u64,
    /// Fragment reassembly duration (`first fragment` -> `complete frame`).
    pub reassembly: TelemetryQuantiles,
    /// Hardware decoder admission-to-output duration.
    pub decode: TelemetryQuantiles,
    /// Vulkan AHB-to-swapchain conversion duration.
    pub ahb_convert: TelemetryQuantiles,
    /// Headset `present_now - render_pose_time`.
    pub pose_age_at_present: TelemetryQuantiles,
    /// Headset `present_now - mapped(source_time)`.
    pub source_mapped_to_present: TelemetryQuantiles,
    /// Headset `assembled_at - mapped(source_time)`.
    pub lan_source_to_receive: TelemetryQuantiles,
    /// Headset battery percentage (`0..=100`), `None` when unknown or `< v0.24`.
    pub battery_percent: Option<u8>,
    /// Whether the headset battery is currently charging (`false` when unknown or `< v0.24`).
    pub battery_charging: bool,
    /// From the end of decoding to the refresh that chose the frame (empty `< v0.31`).
    pub decoded_to_selected: TelemetryQuantiles,
    /// From that choice to the predicted display time (empty `< v0.31`).
    pub selected_to_display: TelemetryQuantiles,
}

/// Request for the peer's current settings (`v0.7`, `SETTINGS_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingsQuery {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
}

/// Every setting the server exposes, with ranges (`v0.7`, `SETTINGS_V1`).
///
/// Sent in reply to [`SettingsQuery`] and again, unrequested, whenever
/// `revision` changes for any reason (for example a change typed on the PC).
/// The newest revision replaces older snapshots. IDs are unique.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsSnapshot<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Settings revision; it changes after every applied batch.
    pub revision: u32,
    /// Up to [`crate::MAX_SNAPSHOT_SETTINGS`] settings.
    pub settings: WireList<'a, SettingDescriptor>,
}

/// Requested changes applied as one batch (`v0.7`, `SETTINGS_V1`).
///
/// If `base_revision` is not the current revision nothing is applied and every
/// entry is answered with `Stale`. IDs are unique.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettingsUpdate<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Revision of the snapshot the changes were based on.
    pub base_revision: u32,
    /// `1..=`[`crate::MAX_UPDATE_SETTINGS`] changes.
    pub changes: WireList<'a, SettingEntry>,
}

/// Outcome of one [`SettingsUpdate`] (`v0.7`, `SETTINGS_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingsResult<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// `sequence` of the update being answered.
    pub update_sequence: Sequence,
    /// Settings revision after the batch.
    pub revision: u32,
    /// One result per update entry, in the same order.
    pub results: WireList<'a, SettingResult>,
}

/// Desktop sources the server can show (`v0.7`, `DESKTOP_V1`).
///
/// Sent when the list changes and after [`SourceSelect`]. IDs are unique.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceList<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Up to [`crate::MAX_SOURCES`] sources.
    pub sources: WireList<'a, Source<'a>>,
}

/// Request to show another desktop source (`v0.7`, `DESKTOP_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SourceSelect {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Nonzero [`Source::id`].
    pub source_id: u32,
}

/// Latest pointer position over the active source (`v0.7`, `POINTER_V1`).
///
/// Unreliable: a newer `sequence` replaces older positions and lost ones are
/// not resent.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerMotion {
    /// Pointer stream sequence.
    pub sequence: Sequence,
    /// Source the coordinates refer to.
    pub source_id: u32,
    /// Horizontal position in `0.0..=1.0`, left to right.
    pub u: f32,
    /// Vertical position in `0.0..=1.0`, top to bottom.
    pub v: f32,
}

/// Pointer button press or release (`v0.7`, `POINTER_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PointerButton {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Button.
    pub button: PointerButtonId,
    /// `true` when pressed, `false` when released.
    pub pressed: bool,
}

/// Scroll by wheel notches; fractions allowed (`v0.7`, `POINTER_V1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerScroll {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Horizontal notches, positive to the right.
    pub dx: f32,
    /// Vertical notches, positive down.
    pub dy: f32,
}

/// Server challenge that starts authentication (`v0.7`, `PAIRING_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PairingChallenge {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Fresh random bytes for this session.
    pub nonce: [u8; 16],
    /// Stable server identity, used by the headset to pick its secret.
    pub server_id: [u8; 16],
}

/// Headset answer to [`PairingChallenge`] (`v0.7`, `PAIRING_V1`).
///
/// `Debug` omits `mac`, so logging a whole message never leaks it.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PairingResponse {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Stable, nonzero headset identity, used by the server to pick its secret.
    pub client_id: [u8; 16],
    /// What the headset asks for.
    pub kind: crate::PairingKind,
    /// Fresh random bytes chosen by the headset.
    pub client_nonce: [u8; 16],
    /// Message authentication code over the exchange; all zeros for
    /// [`crate::PairingKind::RequestCode`].
    pub mac: [u8; 32],
}

impl core::fmt::Debug for PairingResponse {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PairingResponse")
            .field("sequence", &self.sequence)
            .field("client_id", &self.client_id)
            .field("kind", &self.kind)
            .finish_non_exhaustive()
    }
}

/// Server answer to a [`PairingResponse`] (`v0.7`, `PAIRING_V1`).
///
/// Fields a status does not use are zero; the codec enforces it. `Debug` omits
/// `server_proof` and `wrapped_secret`.
#[derive(Clone, Copy, Eq, PartialEq)]
pub struct PairingResult {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Outcome.
    pub status: crate::PairingStatus,
    /// Seconds before a new code may be tried; nonzero only for
    /// [`crate::PairingStatus::Locked`].
    pub retry_after_secs: u16,
    /// Proof that the server holds the secret (`Authenticated`) or knows the
    /// code (`Paired`).
    pub server_proof: [u8; 32],
    /// The new secret, masked with a key derived from the code (`Paired`).
    pub wrapped_secret: [u8; 32],
}

impl PairingResult {
    /// A result with every optional field zero.
    pub const fn bare(sequence: Sequence, status: crate::PairingStatus) -> Self {
        Self {
            sequence,
            status,
            retry_after_secs: 0,
            server_proof: [0; 32],
            wrapped_secret: [0; 32],
        }
    }
}

impl core::fmt::Debug for PairingResult {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter
            .debug_struct("PairingResult")
            .field("sequence", &self.sequence)
            .field("status", &self.status)
            .field("retry_after_secs", &self.retry_after_secs)
            .finish_non_exhaustive()
    }
}

/// One self-describing chunk of a frame's motion field (`v0.8`, `SSW_V1`).
///
/// Unreliable P→Q datagram (RFC-0007 §2.1). A field is split into
/// `chunk_count` chunks that can be assembled in any order. Every chunk except
/// the last carries exactly [`crate::MOTION_CHUNK_BYTES`]; the last carries the
/// rest of `payload_total`. All header fields except `chunk_index` must match
/// between the chunks of one `frame_id` ([`Self::same_field_as`]); otherwise the
/// receiver drops the whole field. Losing a field never affects video.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MotionFieldChunk<'a> {
    /// `FrameId` of the video frame N this field accompanies.
    pub frame_id: FrameId,
    /// Previously sent frame the motion is measured from (`< frame_id`).
    pub prev_frame_id: FrameId,
    /// Nonzero configuration revision, equal to N's `FrameMetadata`.
    pub config_revision: u32,
    /// `render_pose_time(N) - render_pose_time(prev)` in headset nanoseconds,
    /// `1 ms..=100 ms`.
    pub source_interval_ns: u32,
    /// Views in the field; `2` (side by side) in v0.8.
    pub eyes: u8,
    /// Blocks per eye horizontally (`1..=160`).
    pub grid_w: u8,
    /// Blocks per eye vertically (`1..=160`).
    pub grid_h: u8,
    /// Block edge in encoded pixels: `8`, `16` or `32`.
    pub block_px: u8,
    /// Vector subdivisions per pixel: `1`, `2` or `4`.
    pub quant: u8,
    /// Processing flags; `HEAD_COMPENSATED` is mandatory.
    pub flags: MotionFieldFlags,
    /// Payload compression.
    pub encoding: MotionFieldEncoding,
    /// Zero-based chunk index (`< chunk_count`).
    pub chunk_index: u8,
    /// Chunks of this field, `ceil(payload_total / MOTION_CHUNK_BYTES)`, `1..=48`.
    pub chunk_count: u8,
    /// Compressed bytes of the whole field across all chunks (`>= 1`).
    pub payload_total: u16,
    /// Borrowed bytes of this chunk.
    pub payload: &'a [u8],
}

impl MotionFieldChunk<'_> {
    /// Exact decompressed size of the whole field: `2B + ceil(B / 4)` with
    /// `B = eyes * grid_w * grid_h`, plus its depth, hands and panels if it
    /// carries them.
    pub const fn decoded_len(&self) -> usize {
        let mut len = motion_field_decoded_len(self.eyes, self.grid_w, self.grid_h);
        if self.flags.contains(MotionFieldFlags::HAS_DEPTH) {
            len += motion_field_depth_len(self.eyes, self.grid_w, self.grid_h, self.block_px);
        }
        if self.flags.contains(MotionFieldFlags::HAS_HANDS) {
            len += motion_field_hands_len(self.eyes, self.grid_w, self.grid_h);
        }
        if self.flags.contains(MotionFieldFlags::HAS_PANELS) {
            len += motion_field_panels_len(self.eyes, self.grid_w, self.grid_h);
        }
        len
    }

    /// Byte offset of this chunk inside the compressed field.
    pub const fn payload_offset(&self) -> usize {
        self.chunk_index as usize * crate::wire::MOTION_CHUNK_BYTES
    }

    /// Whether both chunks carry the same 36-byte header apart from
    /// `chunk_index`, i.e. may belong to the same field.
    pub fn same_field_as(&self, other: &MotionFieldChunk<'_>) -> bool {
        self.frame_id == other.frame_id
            && self.prev_frame_id == other.prev_frame_id
            && self.config_revision == other.config_revision
            && self.source_interval_ns == other.source_interval_ns
            && self.eyes == other.eyes
            && self.grid_w == other.grid_w
            && self.grid_h == other.grid_h
            && self.block_px == other.block_px
            && self.quant == other.quant
            && self.flags == other.flags
            && self.encoding == other.encoding
            && self.chunk_count == other.chunk_count
            && self.payload_total == other.payload_total
    }
}

/// Cumulative synchronous spacewarp counters of the headset (`v0.8`, `SSW_V1`).
///
/// Unreliable Q→P datagram sent at 1 Hz (RFC-0007 §2.2). Counters saturate;
/// a newer snapshot replaces older ones.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SswTelemetry {
    /// Refreshes presented with a synthesized frame.
    pub synth_frames: u32,
    /// Refreshes presented with a new real frame.
    pub real_frames: u32,
    /// Skips: no complete field for the last presented frame.
    pub skip_no_field: u32,
    /// Skips: `SCENE_CUT`, keyframe or configuration change.
    pub skip_scene_cut: u32,
    /// Skips: stale configuration revision or reference-space generation.
    pub skip_revision: u32,
    /// Skips: extrapolation ratio `r` outside `(0, 1]`.
    pub skip_ratio: u32,
    /// Skips: the field's `prev_frame_id` was not the previously presented frame.
    pub skip_prev_mismatch: u32,
    /// Fields that arrived after they were needed.
    pub late_field: u32,
    /// Chunks rejected (malformed, mismatched header or duplicate).
    pub chunks_rejected: u32,
    /// Median warp GPU time in microseconds.
    pub warp_gpu_us_p50: u32,
    /// 95th percentile warp GPU time in microseconds.
    pub warp_gpu_us_p95: u32,
    /// Median time a field arrived before it was needed, in microseconds;
    /// negative when late.
    pub field_lead_us_p50: i32,
}

/// One self-describing bidirectional audio frame (`v0.9`, `AUDIO_V1` / `MIC_V1`).
///
/// Unreliable UDP datagram (RFC-0008 §2.3). Downlink frames (`direction = Downlink`)
/// carry stereo PCM captured from the Linux virtual speaker sink `snailXR (Audio)`.
/// Uplink frames (`direction = UplinkMic`) carry mono or stereo PCM captured from
/// the headset microphone and routed into the Linux virtual source `snailXR (Microphone)`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AudioPacket<'a> {
    /// Monotonic sequence number scoped to `(stream_id, direction)`.
    pub sequence: Sequence,
    /// Active stream generation that owns this audio stream.
    pub stream_id: StreamId,
    /// Transfer direction (`Downlink` = PC → Quest, `UplinkMic` = Quest → PC).
    pub direction: AudioDirection,
    /// Audio payload encoding (`PcmS16Le` in v0.9).
    pub codec: AudioCodecId,
    /// Interleaved channel count (`1` = mono, `2` = stereo).
    pub channels: u8,
    /// Sample rate in Hz (`48_000` in v0.9).
    pub sample_rate_hz: u16,
    /// Samples per channel in this packet (`48..=340`, default `240` = 5 ms).
    pub frame_samples: u16,
    /// Borrowed interleaved little-endian `i16` PCM bytes.
    pub payload: &'a [u8],
}

/// In-VR desktop overlay state sent from headset to server (`v0.9`, `DESKTOP_OVERLAY_V1`).
///
/// Carried on TCP for reliable open/close edges and on UDP for smooth
/// controller-grabbed repositioning while visible.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DesktopOverlay {
    /// Monotonic overlay update sequence shared across TCP and UDP.
    pub sequence: Sequence,
    /// Nonzero [`Source::id`] to show, or `0` to follow the server's active monitor.
    pub source_id: u32,
    /// Whether the desktop quad should be composited over the VR scene.
    pub visible: bool,
    /// Quad centre in headset LOCAL space (metres).
    pub position: [f32; 3],
    /// Unit orientation quaternion `[x, y, z, w]` in headset LOCAL space (+Z faces viewer).
    pub orientation: [f32; 4],
    /// Quad width and height in metres.
    pub size: [f32; 2],
}

/// One native desktop layer stream (`v0.10`, `DESKTOP_LAYER_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopLayerConfig {
    /// Stream of the layer frames; never the active main stream.
    pub stream_id: StreamId,
    /// Nonzero configuration revision; a new one restarts the layer decoder.
    pub config_revision: u32,
    /// First frame ID of this configuration.
    pub initial_frame_id: FrameId,
    /// Codec of the layer frames.
    pub codec: CodecId,
    /// Encoded width in pixels: even, `64..=4096`.
    pub width: u16,
    /// Encoded height in pixels: even, `64..=4096`.
    pub height: u16,
    /// Captured monitor ([`crate::Source::id`]), nonzero.
    pub source_id: u32,
}

/// Starts, reconfigures or stops the native desktop layer stream (`v0.10`,
/// `DESKTOP_LAYER_V1`, server to headset, reliable).
///
/// While a layer stream runs, the server sends the in-VR desktop as
/// `VideoShard` frames of `stream_id` and no longer composites it into the
/// eyes; the headset shows them on its own composition layer.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopLayerStream {
    /// Control sequence.
    pub sequence: Sequence,
    /// The running layer stream, or `None` when there is none.
    pub stream: Option<DesktopLayerConfig>,
}

/// Virtual keyboard key press or release sent from headset to server
/// (`v0.11`, `KEYBOARD_V1`, RFC-0009).
///
/// Carried exclusively on the reliable TCP control stream so press/release
/// pairs are never lost or reordered. Modifiers are ordinary key events
/// (`KEY_LEFTSHIFT` down, `KEY_A` down/up, `KEY_LEFTSHIFT` up).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct KeyEvent {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Linux evdev `KEY_*` code (`1..=crate::MAX_KEY_CODE`).
    pub key: u16,
    /// `true` when pressed, `false` when released.
    pub pressed: bool,
}

/// Headset request to the clip replay buffer (`v0.12`, `STREAMERS_V1`,
/// RFC-0010). Reliable control stream only.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClipCommand {
    /// Request sequence, echoed by the answering [`StreamersStatus`].
    pub sequence: Sequence,
    /// What to do.
    pub action: crate::ClipAction,
}

/// State of the server's «Streamers» features (`v0.12`, `STREAMERS_V1`,
/// RFC-0010): sent unsolicited at most twice a second while it changes, and
/// as the answer to every [`ClipCommand`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct StreamersStatus {
    /// Sequence of the answered [`ClipCommand`], `0` when unsolicited.
    pub sequence: Sequence,
    /// Why this status was sent.
    pub result: crate::ClipResult,
    /// Current state bits.
    pub flags: crate::StreamersFlags,
    /// Clip codecs the server can encode ([`crate::ClipCodec::bit`]).
    pub codecs: u8,
    /// Video currently held by the replay buffer, in milliseconds.
    pub buffered_ms: u32,
    /// Memory held by the replay buffer, in KiB.
    pub ram_kib: u32,
    /// Length of the last saved clip in milliseconds (`0` if none).
    pub last_clip_ms: u32,
    /// Frames per second delivered to OBS, times ten.
    pub mirror_fps_x10: u16,
    /// Clips saved since the server started (saturating).
    pub saved_clips: u16,
}

/// Measured OpenXR headset optics sent from headset to PC (`v0.14`, `OPTICS_V1`).
///
/// Sent right after handshake and whenever physical IPD or per-eye FOV changes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HeadsetOpticsUpdate {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Physical IPD and per-eye OpenXR FOV bounds.
    pub optics: HeadsetOptics,
}

/// Bitmask constants for [`HostTelemetry::media_flags`].
pub const MEDIA_FLAG_HAS_MEDIA: u8 = 1 << 0;
pub const MEDIA_FLAG_PLAYING: u8 = 1 << 1;
pub const MEDIA_FLAG_MUTED: u8 = 1 << 2;
pub const MEDIA_FLAG_CAN_CONTROL: u8 = 1 << 3;

/// PC host telemetry and now-playing media summary (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostTelemetry<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Host CPU usage (`0..=100`, or `255` when unavailable).
    pub cpu_percent: u8,
    /// Host GPU usage (`0..=100`, or `255` when unavailable).
    pub gpu_percent: u8,
    /// Used VRAM in MiB.
    pub vram_used_mb: u16,
    /// Total VRAM in MiB (`0` when unavailable).
    pub vram_total_mb: u16,
    /// Encoded stream cadence in tenths of Hz (e.g. `720` = `72.0 fps`).
    pub host_fps_tenths: u16,
    /// Media state flags (`MEDIA_FLAG_*`).
    pub media_flags: u8,
    /// Active player volume (`0..=100`, or `255` when unknown).
    pub media_volume_pct: u8,
    /// Active external body tracker count (e.g. SlimeVR).
    pub tracker_count: u8,
    /// Playing track title (`0..=`[`crate::MAX_MEDIA_TITLE_BYTES`]).
    pub media_title: &'a str,
    /// Playing track artist (`0..=`[`crate::MAX_MEDIA_ARTIST_BYTES`]).
    pub media_artist: &'a str,
    /// Playing media player name (`0..=`[`crate::MAX_MEDIA_APP_BYTES`]).
    pub media_app: &'a str,
    /// PC render + Vulkan compose p50 in tenths of ms (`0.1 ms`), `None` when unknown or `< v0.24`.
    pub render_ms_tenths: Option<u16>,
    /// PC hardware encoder p50 in tenths of ms (`0.1 ms`), `None` when unknown or `< v0.24`.
    pub encode_ms_tenths: Option<u16>,
    /// Measured live stream bitrate in kbps, `None` when unknown or `< v0.24`.
    pub effective_bitrate_kbps: Option<u32>,
}

/// Action requested from the headset watch or keyboard (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MediaAction {
    PlayPause = 1,
    Next = 2,
    Previous = 3,
    VolumeUp = 4,
    VolumeDown = 5,
    ToggleMute = 6,
    SetVolume = 7,
    ShareNowPlaying = 8,
}

impl MediaAction {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::PlayPause),
            2 => Some(Self::Next),
            3 => Some(Self::Previous),
            4 => Some(Self::VolumeUp),
            5 => Some(Self::VolumeDown),
            6 => Some(Self::ToggleMute),
            7 => Some(Self::SetVolume),
            8 => Some(Self::ShareNowPlaying),
            _ => None,
        }
    }
}

/// Media playback / share command sent by the headset (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MediaCommand {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Playback or chatbox share action.
    pub action: MediaAction,
    /// Optional parameter (`0..=100` for [`MediaAction::SetVolume`]).
    pub value: u8,
}

/// Forwarded desktop notification toast for the headset (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct VrNotification<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Monotonic notification identifier.
    pub id: u32,
    /// Display timeout in milliseconds (`1000..=30000`).
    pub timeout_ms: u16,
    /// Urgency level (`0` = low, `1` = normal, `2` = critical).
    pub urgency: u8,
    /// Source application name (`0..=`[`crate::MAX_NOTIFY_APP_BYTES`]).
    pub app_name: &'a str,
    /// Short heading (`0..=`[`crate::MAX_NOTIFY_TITLE_BYTES`]).
    pub title: &'a str,
    /// Body text (`0..=`[`crate::MAX_NOTIFY_BODY_BYTES`]).
    pub body: &'a str,
}

/// Bitmask constants for [`ChatboxText::flags`].
pub const CHATBOX_FLAG_SEND_IMMEDIATELY: u8 = 1 << 0;
pub const CHATBOX_FLAG_PLAY_SFX: u8 = 1 << 1;
pub const CHATBOX_FLAG_TYPING_ON: u8 = 1 << 2;
pub const CHATBOX_FLAG_TYPING_OFF: u8 = 1 << 3;

/// Text / typing state sent from the headset keyboard to the PC VRChat OSC bridge (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ChatboxText<'a> {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Delivery and typing flags (`CHATBOX_FLAG_*`).
    pub flags: u8,
    /// UTF-8 message text (`0..=`[`crate::MAX_CHATBOX_BYTES`]).
    pub text: &'a str,
}

/// Runtime status of the native desktop video layer on the headset (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum DesktopLayerState {
    Ready = 0,
    UnavailableFallback = 1,
}

impl DesktopLayerState {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Ready),
            1 => Some(Self::UnavailableFallback),
            _ => None,
        }
    }
}

/// Native desktop layer status reported by the headset (`v0.15`, `OVERLAY_EX_V1`).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DesktopLayerStatus {
    /// Reliable-control sequence number.
    pub sequence: Sequence,
    /// Layer stream ID this report refers to (`0` when failed before stream start).
    pub stream_id: u32,
    /// Whether the native layer is healthy or requires PC eye-compositing fallback.
    pub state: DesktopLayerState,
}

/// Latest-state OpenXR optical hand tracking snapshot (`v0.18`, `HAND_TRACKING_V1`).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HandTrackingPacket {
    /// Unreliable hand-tracking stream sequence.
    pub sequence: Sequence,
    /// Headset monotonic evaluation time when these hand poses were located.
    pub pose_time: TimestampNs,
    /// Reference space generation of the wrist poses.
    pub reference_space_generation: u32,
    /// Left (`[0]`) and right (`[1]`) tracked hands.
    pub hands: [Option<snail_core::HandTrackingHand>; 2],
}

/// Any message implemented by the current SnailXR protocol schema.
#[derive(Clone, Copy, Debug, PartialEq)]
// `Message` stays `Copy` for zero-allocation UDP datagram handling; HandTracking is bounded at 840B.
#[allow(clippy::large_enum_variant)]
pub enum Message<'a> {
    /// Client handshake proposal.
    ClientHello(ClientHello<'a>),
    /// Server handshake acceptance.
    ServerHello(ServerHello),
    /// Session liveness sample.
    Heartbeat(Heartbeat),
    /// Clock synchronization request.
    ClockSyncRequest(ClockSyncRequest),
    /// Clock synchronization response.
    ClockSyncResponse(ClockSyncResponse),
    /// Complete four-timestamp synchronization sample.
    ClockSyncComplete(ClockSyncComplete),
    /// Latest-state tracking snapshot.
    Tracking(TrackingPacket),
    /// Session shutdown.
    Disconnect(Disconnect),
    /// Stream start transaction.
    StreamStart(StreamStart),
    /// Stream readiness acknowledgement.
    StreamReady(StreamReady),
    /// Encoded video fragment.
    Video(VideoPacket<'a>),
    /// Decoder recovery request.
    KeyframeRequest(KeyframeRequest),
    /// Replaceable cumulative video reception feedback.
    VideoFeedback(VideoFeedback),
    /// Stream stop transaction.
    StreamStop(StreamStop),
    /// Controller haptic vibration pulse.
    HapticFeedback(HapticFeedback),
    /// Replaceable headset per-stage latency telemetry (`v0.5`).
    ClientTelemetry(ClientTelemetry),
    /// Compact `v0.5` source or XOR FEC parity video shard.
    VideoShard(VideoShardPacket<'a>),
    /// Settings request (`v0.7`).
    SettingsQuery(SettingsQuery),
    /// Settings, ranges and revision (`v0.7`).
    SettingsSnapshot(SettingsSnapshot<'a>),
    /// Requested settings changes (`v0.7`).
    SettingsUpdate(SettingsUpdate<'a>),
    /// Outcome of a settings update (`v0.7`).
    SettingsResult(SettingsResult<'a>),
    /// Desktop sources (`v0.7`).
    SourceList(SourceList<'a>),
    /// Desktop source selection (`v0.7`).
    SourceSelect(SourceSelect),
    /// Pointer position (`v0.7`).
    PointerMotion(PointerMotion),
    /// Pointer button edge (`v0.7`).
    PointerButton(PointerButton),
    /// Pointer scroll (`v0.7`).
    PointerScroll(PointerScroll),
    /// Pairing challenge (`v0.7`).
    PairingChallenge(PairingChallenge),
    /// Pairing response (`v0.7`).
    PairingResponse(PairingResponse),
    /// Pairing result (`v0.7`).
    PairingResult(PairingResult),
    /// Motion-field chunk (`v0.8`).
    MotionFieldChunk(MotionFieldChunk<'a>),
    /// Synchronous spacewarp counters (`v0.8`).
    SswTelemetry(SswTelemetry),
    /// Bidirectional PCM audio frame (`v0.9`).
    AudioPacket(AudioPacket<'a>),
    /// In-VR desktop overlay visibility and pose (`v0.9`, `DESKTOP_OVERLAY_V1`).
    DesktopOverlay(DesktopOverlay),
    /// Native desktop layer stream (`v0.10`, `DESKTOP_LAYER_V1`).
    DesktopLayerStream(DesktopLayerStream),
    /// Virtual keyboard key press or release (`v0.11`, `KEYBOARD_V1`, RFC-0009).
    KeyEvent(KeyEvent),
    /// Clip replay buffer request (`v0.12`, `STREAMERS_V1`, RFC-0010).
    ClipCommand(ClipCommand),
    /// «Streamers» state report (`v0.12`, `STREAMERS_V1`, RFC-0010).
    StreamersStatus(StreamersStatus),
    /// Live headset IPD and per-eye FOV (`v0.14`, `OPTICS_V1`).
    HeadsetOptics(HeadsetOpticsUpdate),
    /// PC host telemetry & active media summary (`v0.15`, `OVERLAY_EX_V1`).
    HostTelemetry(HostTelemetry<'a>),
    /// Headset media playback / share command (`v0.15`, `OVERLAY_EX_V1`).
    MediaCommand(MediaCommand),
    /// Desktop notification toast (`v0.15`, `OVERLAY_EX_V1`).
    VrNotification(VrNotification<'a>),
    /// VRChat OSC chatbox message / typing state (`v0.15`, `OVERLAY_EX_V1`).
    ChatboxText(ChatboxText<'a>),
    /// Headset native desktop layer status / fallback signal (`v0.15`, `OVERLAY_EX_V1`).
    DesktopLayerStatus(DesktopLayerStatus),
    /// Body tracking request from the headset (`v0.16`, `BODY_V1`).
    BodyCommand(crate::body::BodyCommand),
    /// Body tracking state from the PC (`v0.16`, `BODY_V1`).
    BodyStatus(crate::body::BodyStatus),
    /// Tracking request from the headset (`v0.17`, `TRACKING_V1`).
    TrackingCommand(crate::tracking::TrackingCommand),
    /// Tracking state from the PC (`v0.17`, `TRACKING_V1`).
    TrackingStatus(crate::tracking::TrackingStatus),
    /// Body proportions of one source (`v0.17`, `TRACKING_V1`).
    BodyProportions(crate::tracking::BodyProportions),
    /// Optical OpenXR hand tracking snapshot (`v0.18`, `HAND_TRACKING_V1`).
    HandTracking(HandTrackingPacket),
    /// Selective retransmission request (`v0.21`, `FAST_NACK_V1`).
    VideoNack(VideoNack),
    /// Meta body tracking joints (`v0.23`, `META_BODY_V1`).
    BodyJoints(crate::meta_body::BodyJointsPacket),
    /// Meta body skeleton rest pose (`v0.23`, `META_BODY_V1`).
    BodySkeleton(crate::meta_body::BodySkeleton),
    /// The PC's workspaces (`v0.26`, `WORKSPACES_V1`).
    WorkspaceList(crate::desktop::WorkspaceList),
    /// Virtual Xbox 360 gamepad state (`v0.27`, `GAMEPAD_V1`).
    GamepadState(crate::desktop::GamepadState),
    /// The PC's last VR games (`v0.30`, `GAME_LAUNCHER_V1`).
    GameList(crate::games::GameList<'a>),
    /// A piece of a game icon (`v0.30`, `GAME_LAUNCHER_V1`).
    GameIcon(crate::games::GameIcon<'a>),
    /// Asks for an icon or opens a game (`v0.30`, `GAME_LAUNCHER_V1`).
    GameRequest(crate::games::GameRequest),
    /// How opening a game goes (`v0.30`, `GAME_LAUNCHER_V1`).
    GameLaunchStatus(crate::games::GameLaunchStatus),
    /// Focus state of an in-VR text field (`v0.32`, `TEXT_INPUT_V1`).
    TextInputState(crate::text_input::TextInputState<'a>),
    /// Edit action from the headset's floating keyboard (`v0.32`, `TEXT_INPUT_V1`).
    TextInputEvent(crate::text_input::TextInputEvent<'a>),
    /// Selective retransmission request (`v0.33`, `FAST_NACK_V2`).
    VideoNackMap(VideoNackMap<'a>),
}

/// Common wire envelope plus one decoded/encodable protocol message.
///
/// `session_id` is zero only for `ClientHello`; every other message requires a
/// nonzero session identity. `version` describes the bytes in this envelope.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Envelope<'a> {
    /// Wire-format version.
    pub version: ProtocolVersion,
    /// Full session identity, or zero before the server assigns one.
    pub session_id: SessionId,
    /// Typed message body.
    pub message: Message<'a>,
}
