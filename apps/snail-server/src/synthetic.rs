//! Explicit M7 synthetic-video composition profile.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use snail_core::{
    Capabilities, ClockDomain, ControllerId, FrameId, SessionId, StreamConfiguration, TimestampNs,
};
use snail_local_ipc::SystemMonotonicClock;
use snail_pairing::{IssuedChallenge, Random, SystemRandom};
use snail_protocol::{
    decode_message, encode_frame_metadata, encode_message, fec, interleaved_fec_negotiated,
    negotiate_version, CapabilityFlags, CodecId, CodecSet, Disconnect, DisconnectReason,
    EndpointCapabilities, Envelope, FrameFlags, FrameMetadata, HapticFeedback, Message,
    PairingResponse, ProtocolVersion, Sequence, ServerHello, StreamId, StreamProtocolConfiguration,
    StreamStart, StreamStop, StreamStopReason, TelemetryQuantiles, VideoFeedback, VideoNack,
    VideoPacket, VideoShardPacket, ViewLayout, FRAME_METADATA_LEN, HEADER_LEN, LAN_DATAGRAM_BYTES,
    MAX_CONTROL_PAYLOAD_BYTES, MAX_RELIABLE_MESSAGE_BYTES, MAX_VIDEO_DATA_BYTES,
    MAX_VIDEO_PACKETS_PER_FRAME, MAX_VIDEO_PAYLOAD_BYTES, MAX_VIDEO_SHARDS_PER_FRAME,
    MAX_VIDEO_SHARD_BYTES,
};
use snail_runtime::TrackingSink;
use snail_telemetry::{E2eLatencyHooks, LatencySummary};
use snail_timing::MonotonicClock;
use snail_transport::{
    Channel, ControlReceiveOutcome, ControlSendOutcome, RealtimePacket, RealtimeTransport,
    ReceiveOutcome, SendOutcome, TcpControlStream, TransportMetrics,
};

use crate::control::{SessionSettings, SettingsReply, SettingsRequest};
use crate::nack_ring::NackRing;
use crate::receiver::DatagramOutcome;
use crate::{
    LiveTrackingSink, LiveVideoMailbox, LiveVideoReport, PairingGate, ReceiverConfig,
    RuntimeBridgeReport, RuntimeTrackingBridge, ServerError, SessionEndReason, SessionReport,
    TrackingReceiver,
};

const AVC_BYTES: &[u8] = include_bytes!("../../snail-quest/assets/m8_avc_baseline.h264");
const AVC_UNIT_COUNT: usize = 8;
const AVC_DEPENDENT_BYTES: &[u8] = include_bytes!("../assets/m8_avc_dependent.h264");
const AVC_DEPENDENT_UNIT_COUNT: usize = 16;
const MAX_AVC_REPLAY_FRAMES: u32 = 18_000;
const AVC_RECOVERY_RETRY_DELAYED_P_FRAMES: u8 = 10;
const AVC_RECOVERY_RETRY_MIN_FRAME_COUNT: u32 = 24;

/// Explicit finite source; AVC does not enable a live encoder or PC runtime.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum VideoSourceProfile {
    #[default]
    Synthetic,
    AvcFixture,
    AvcDependent,
    /// Controlled own-provider live lab, with one encoded-frame mailbox.
    PcvrAvcSbs,
}

impl VideoSourceProfile {
    const fn is_avc(self) -> bool {
        matches!(
            self,
            Self::AvcFixture | Self::AvcDependent | Self::PcvrAvcSbs
        )
    }

    const fn is_finite_avc_replay(self) -> bool {
        matches!(self, Self::AvcFixture | Self::AvcDependent)
    }

    const fn avc_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::Synthetic | Self::PcvrAvcSbs => None,
            Self::AvcFixture => Some(AVC_BYTES),
            Self::AvcDependent => Some(AVC_DEPENDENT_BYTES),
        }
    }

    const fn avc_unit_count(self) -> usize {
        match self {
            Self::Synthetic | Self::PcvrAvcSbs => 0,
            Self::AvcFixture => AVC_UNIT_COUNT,
            Self::AvcDependent => AVC_DEPENDENT_UNIT_COUNT,
        }
    }

    fn configuration(self) -> StreamProtocolConfiguration {
        match self {
            Self::Synthetic => synthetic_configuration(),
            Self::PcvrAvcSbs => StreamProtocolConfiguration {
                stream: StreamConfiguration::new(640, 360, 30_000, 8_000_000)
                    .expect("controlled PCVR constants are nonzero"),
                codec: CodecId::AVC,
                view_layout: ViewLayout::StereoSideBySide,
            },
            Self::AvcFixture | Self::AvcDependent => StreamProtocolConfiguration {
                stream: StreamConfiguration::new(320, 180, 30_000, 1_000_000)
                    .expect("finite AVC configuration is nonzero"),
                codec: CodecId::AVC,
                view_layout: ViewLayout::Mono,
            },
        }
    }

    fn capabilities(self) -> EndpointCapabilities {
        let configuration = self.configuration();
        EndpointCapabilities {
            limits: Capabilities::new(
                configuration.stream.width_pixels(),
                configuration.stream.height_pixels(),
                configuration.stream.refresh_rate_millihz(),
                configuration.stream.bitrate_bps(),
            )
            .expect("finite source capability values are nonzero"),
            codecs: CodecSet::EMPTY.with(configuration.codec),
            features: match self {
                Self::PcvrAvcSbs => synthetic_capabilities()
                    .features
                    .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT)
                    .union(CapabilityFlags::COMPACT_VIDEO_FEC)
                    .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC),
                _ => synthetic_capabilities().features,
            },
        }
    }
}

/// Complete SnailXR UDP payload ceiling for the `v0.5` LAN experiment.
pub const M7_SYNTHETIC_DATAGRAM_BYTES: usize = LAN_DATAGRAM_BYTES;
/// Legacy v0.1..v0.4 UDP payload ceiling preserved when `COMPACT_VIDEO_FEC` is not negotiated.
const LEGACY_DATAGRAM_BYTES: usize = 1_200;
/// Bounded wait for SO_SNDBUF space before a fragment is abandoned.
const LIVE_SEND_BLOCK_BUDGET: Duration = Duration::from_millis(2);
/// Wired TCP (`adb reverse`) delivers frames reliably in order, so abandoning
/// mid-frame on brief backpressure guarantees a broken frame and an IDR burst.
const LIVE_SEND_BLOCK_BUDGET_WIRED: Duration = Duration::from_millis(12);
const LIVE_SEND_BLOCK_BACKOFF: Duration = Duration::from_micros(50);
/// A headset KeyframeRequest whose `last_good_frame` predates an IDR sent
/// within this window was issued before that IDR could arrive (one Wi-Fi RTT
/// plus reassembly). Honouring it would emit a second, redundant IDR burst.
/// It stays below the headset's 250 ms retry interval, so a request retried
/// because the IDR itself was lost is still honoured.
const LIVE_IDR_IN_FLIGHT_WINDOW: Duration = Duration::from_millis(150);

/// What settings 24 and 38 look like to a headset that cannot feed the Meta
/// source.
fn hide_meta_source(desc: &mut snail_protocol::SettingDescriptor, meta_active: bool) {
    use snail_protocol::{SettingId, SettingRange, SettingValue};
    if desc.id == SettingId::BODY_SOURCE {
        desc.range = snail_protocol::BODY_SOURCE_RANGE;
    } else if desc.id != SettingId::BODY_TRACKING
        || !matches!(desc.range, SettingRange::Enum { .. })
    {
        return;
    }
    if meta_active {
        desc.value = SettingValue::Enum(0);
    }
}

/// The same for the tracking state: no Meta source, no trackers of it.
fn hide_meta_status(mut status: snail_protocol::TrackingStatus) -> snail_protocol::TrackingStatus {
    if status.source == crate::body_source::BodySource::Meta.index() {
        status.source = 0;
        status.count = 0;
        status.trackers = Default::default();
    }
    status
}

fn idr_already_in_flight(
    last_idr_sent: Option<(FrameId, Instant)>,
    last_good_frame: FrameId,
) -> bool {
    last_idr_sent.is_some_and(|(idr_frame, sent_at)| {
        last_good_frame < idr_frame && sent_at.elapsed() < LIVE_IDR_IN_FLIGHT_WINDOW
    })
}

enum LiveDatagramOutcome {
    Sent { retries: u64 },
    TimedOut { retries: u64 },
    Expired { retries: u64 },
}

#[derive(Clone, Copy, Debug)]
struct LiveSendOutcome {
    sent: u64,
    abandoned: u64,
    would_block_retries: u64,
    pacing_sleeps: u64,
    expired: u64,
    revoked: u64,
    next_sequence: Sequence,
}

const PACING_BATCH_PACKETS: usize = 8;
/// Precise pacing sleeps only past this wait, and spins the last
/// [`PACING_SPIN`] of it: a plain sleep overshoots by tens of microseconds.
const PACING_SLEEP_ABOVE: Duration = Duration::from_micros(150);
const PACING_SPIN: Duration = Duration::from_micros(80);

/// `SNAILXR_PACER=precise` trades CPU time for even batch spacing.
fn precise_pacing_enabled() -> bool {
    static PRECISE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PRECISE
        .get_or_init(|| std::env::var("SNAILXR_PACER").is_ok_and(|value| value.trim() == "precise"))
}

/// Waits until `target` to within a few microseconds; true when it slept.
fn wait_precisely(target: Instant) -> bool {
    let mut slept = false;
    let remaining = target.saturating_duration_since(Instant::now());
    if remaining > PACING_SLEEP_ABOVE {
        std::thread::sleep(remaining - PACING_SPIN);
        slept = true;
    }
    while Instant::now() < target {
        std::hint::spin_loop();
    }
    slept
}

struct BurstPacer {
    batch_interval: Duration,
    next_batch_at: Instant,
    deadline: TimestampNs,
    precise: bool,
}

impl BurstPacer {
    fn new(total_packets: usize, remaining_ns: u64, deadline: TimestampNs) -> Option<Self> {
        if total_packets <= 12 {
            return None;
        }
        let batches = (total_packets - 1) / PACING_BATCH_PACKETS;
        if batches == 0 {
            return None;
        }
        let safe_slack_ns = remaining_ns.saturating_sub(2_500_000);
        if safe_slack_ns < 500_000 {
            return None;
        }
        let window_ns = (safe_slack_ns / 2).min(2_000_000);
        let per_batch_us = (window_ns / batches as u64) / 1_000;
        if per_batch_us < 40 {
            return None;
        }
        let batch_interval = Duration::from_micros(per_batch_us.min(350));
        Some(Self {
            batch_interval,
            next_batch_at: Instant::now() + batch_interval,
            deadline,
            precise: precise_pacing_enabled(),
        })
    }

    fn after_packet(&mut self, packet_index: usize, now_pc: TimestampNs) -> bool {
        if !(packet_index + 1).is_multiple_of(PACING_BATCH_PACKETS) {
            return false;
        }
        if now_pc.as_nanos().saturating_add(1_500_000) >= self.deadline.as_nanos() {
            return false;
        }
        let mut slept = false;
        if self.precise {
            slept = wait_precisely(self.next_batch_at);
        } else if let Some(remaining) = self.next_batch_at.checked_duration_since(Instant::now()) {
            if remaining >= Duration::from_micros(50) {
                std::thread::sleep(remaining);
                slept = true;
            }
        }
        self.next_batch_at = Instant::now() + self.batch_interval;
        slept
    }
}

/// Send deadline of one desktop layer frame (it has no display deadline of
/// its own; this only bounds a blocked socket).
const LAYER_SEND_DEADLINE_NS: u64 = 250_000_000;

/// `SNAILXR_DESKTOP_LAYER=0` keeps compositing the in-VR desktop into the eyes
/// (no `DESKTOP_LAYER_V1`), for comparisons.
/// The newest feedback for the bitrate controller, and whether its session
/// negotiated fast NACK.
pub type LinkFeedbackSlot = Arc<Mutex<Option<(VideoFeedback, bool)>>>;

/// Selective retransmission is offered only on request until it has been
/// measured on a headset.
fn fast_nack_enabled() -> bool {
    std::env::var("SNAILXR_FAST_NACK").is_ok_and(|value| value.trim() == "1")
}

fn desktop_layer_enabled() -> bool {
    std::env::var("SNAILXR_DESKTOP_LAYER").map_or(true, |value| value.trim() != "0")
}

fn copy_logical_slice(meta: &[u8; FRAME_METADATA_LEN], body: &[u8], offset: usize, dst: &mut [u8]) {
    let mut written = 0_usize;
    if offset < FRAME_METADATA_LEN {
        let meta_take = (FRAME_METADATA_LEN - offset).min(dst.len());
        dst[..meta_take].copy_from_slice(&meta[offset..offset + meta_take]);
        written = meta_take;
    }
    if written < dst.len() {
        let body_offset = (offset + written).saturating_sub(FRAME_METADATA_LEN);
        let body_take = dst.len() - written;
        dst[written..].copy_from_slice(&body[body_offset..body_offset + body_take]);
    }
}

/// Deterministic opaque bytes in every M7 synthetic frame.
pub const M7_SYNTHETIC_FRAME_BYTES: usize = 4_096;

/// Largest reliable message of any version (a v0.7 settings snapshot or
/// source list does not fit the older 512-byte payload bound).
const CONTROL_FRAME_LIMIT: usize = MAX_RELIABLE_MESSAGE_BYTES;
const VIDEO_FIXED_BYTES: usize = HEADER_LEN + MAX_VIDEO_PAYLOAD_BYTES - MAX_VIDEO_DATA_BYTES;
const FRAGMENT_DATA_BYTES: usize = LEGACY_DATAGRAM_BYTES - VIDEO_FIXED_BYTES;
const CONFIG_REVISION: u32 = 1;
const STREAM_ID: StreamId = match StreamId::new(1) {
    Some(value) => value,
    None => panic!("M7 stream ID is nonzero"),
};
const FIRST_FRAME_ID: FrameId = FrameId::new(1);
const MAX_DATAGRAMS_PER_TICK: usize = 64;
// Finite AVC-lab admission only. Mapping uncertainty is subtracted separately.
const DEFAULT_MIN_AVC_SEND_LEAD_MS: u64 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum AvcTrackingAdmission {
    Ready(i128),
    NoMapping,
    InvalidAge,
    InsufficientLead(i128),
}

impl AvcTrackingAdmission {
    const fn conservative_lead_ns(self) -> Option<i128> {
        match self {
            Self::Ready(lead) | Self::InsufficientLead(lead) => Some(lead),
            Self::NoMapping | Self::InvalidAge => None,
        }
    }
}

fn record_avc_lead_bucket(buckets: &mut [u64; 5], lead_ns: i128) {
    let bucket = match lead_ns {
        ..8_000_000 => 0,
        8_000_000..10_000_000 => 1,
        10_000_000..12_000_000 => 2,
        12_000_000..16_000_000 => 3,
        _ => 4,
    };
    buckets[bucket] = buckets[bucket].saturating_add(1);
}

fn is_recovery_churn_loss_frame(frame_id: u64, frame_count: u32) -> bool {
    frame_id >= 5
        && (frame_id - 5).is_multiple_of(8)
        && frame_id.saturating_add(2) <= u64::from(frame_count)
}

fn is_recovery_retry_loss_frame(frame_id: u64) -> bool {
    frame_id == 5 || (7..=15).contains(&frame_id) && frame_id % 2 == 1
}

fn recovery_retry_unit_index(
    impairment: SyntheticImpairment,
    recovery_pending: bool,
    deferred_frames_remaining: u8,
    next_avc_unit_index: usize,
) -> usize {
    if impairment == SyntheticImpairment::AvcRecoveryRetry
        && recovery_pending
        && deferred_frames_remaining > 0
    {
        1 + next_avc_unit_index % 7
    } else {
        next_avc_unit_index
    }
}

fn record_keyframe_request(
    impairment: SyntheticImpairment,
    force_keyframe: &mut bool,
    deferred_frames_remaining: &mut u8,
    recovery_keyframes_sent: u64,
) {
    if impairment == SyntheticImpairment::AvcDeferredRecovery {
        *deferred_frames_remaining = 2;
    } else if impairment == SyntheticImpairment::AvcRecoveryRetry
        && !*force_keyframe
        && recovery_keyframes_sent == 0
    {
        *deferred_frames_remaining = AVC_RECOVERY_RETRY_DELAYED_P_FRAMES;
    }
    *force_keyframe = true;
}

fn avc_tracking_admission(
    latest: crate::LatestTracking,
    now: TimestampNs,
    min_send_lead_ms: u64,
) -> AvcTrackingAdmission {
    let (Some(lead), Some(uncertainty)) = (latest.target_lead_ns, latest.mapping_uncertainty)
    else {
        return AvcTrackingAdmission::NoMapping;
    };
    let Ok(age) = now.checked_duration_since(latest.received_at) else {
        return AvcTrackingAdmission::InvalidAge;
    };
    let conservative_lead =
        i128::from(lead) - i128::from(age.as_nanos()) - i128::from(uncertainty.as_nanos());
    if conservative_lead > i128::from(min_send_lead_ms) * 1_000_000 {
        AvcTrackingAdmission::Ready(conservative_lead)
    } else {
        AvcTrackingAdmission::InsufficientLead(conservative_lead)
    }
}

/// Deterministic packet behavior for the M7 qualification run.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SyntheticImpairment {
    #[default]
    None,
    /// Omits frame 5 fragment 1 and reorders/duplicates frame 8 fragments.
    Qualification,
    /// Qualification faults plus one intentionally late first recovery frame.
    RecoveryRetry,
    /// AVC-only loss of frame 5 fragment 1 and reordering/duplication of frame 8.
    AvcQualification,
    /// Dependent AVC loss, then two P units before the requested IDR reset.
    AvcDeferredRecovery,
    /// Dependent AVC omits every datagram of reference P frame 5.
    AvcWholeFrameLoss,
    /// Dependent AVC omits reference P frames 5, 13, 21, ... to exercise recovery churn.
    AvcRecoveryChurn,
    /// Dependent AVC omits frames 5, 7, 9, 11, 13, and 15; delays its first IDR
    /// while sending P units so the Quest retry/coalescing path is observable.
    AvcRecoveryRetry,
    /// AVC-only 30 ms delay before frame 5, to exercise expired deadlines.
    AvcLateFrame,
}

/// Explicit addresses and finite bounds for the M7 synthetic sender.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyntheticServerConfig {
    pub source: VideoSourceProfile,
    pub control_bind: SocketAddr,
    pub realtime_bind: SocketAddr,
    pub run_duration: Duration,
    pub handshake_timeout: Duration,
    pub peer_timeout: Duration,
    pub poll_interval: Duration,
    pub frame_count: u32,
    /// AVC-lab-only conservative target lead required before sending a frame.
    pub min_avc_send_lead_ms: u64,
    pub impairment: SyntheticImpairment,
    pub receiver: ReceiverConfig,
}

impl SyntheticServerConfig {
    /// Creates the M7 profile without inferring an externally reachable address.
    pub fn m7(
        control_bind: SocketAddr,
        realtime_bind: SocketAddr,
        run_duration: Duration,
        frame_count: u32,
    ) -> Self {
        Self {
            source: VideoSourceProfile::Synthetic,
            control_bind,
            realtime_bind,
            run_duration,
            handshake_timeout: Duration::from_secs(2),
            peer_timeout: Duration::from_secs(3),
            poll_interval: Duration::from_millis(1),
            frame_count,
            min_avc_send_lead_ms: DEFAULT_MIN_AVC_SEND_LEAD_MS,
            impairment: SyntheticImpairment::None,
            receiver: ReceiverConfig::m6(),
        }
    }

    fn validate(self) -> Result<Self, ServerError> {
        if self.source == VideoSourceProfile::PcvrAvcSbs
            && self.impairment != SyntheticImpairment::None
        {
            return Err(ServerError::InvalidConfiguration(
                "live PCVR has no synthetic impairment",
            ));
        }
        let lead_range = if self.source == VideoSourceProfile::PcvrAvcSbs {
            2..=16
        } else {
            8..=16
        };
        if !lead_range.contains(&self.min_avc_send_lead_ms) {
            return Err(ServerError::InvalidConfiguration("min_avc_send_lead_ms"));
        }
        if self.source.is_finite_avc_replay()
            && (self.frame_count > MAX_AVC_REPLAY_FRAMES
                || !matches!(
                    self.impairment,
                    SyntheticImpairment::None
                        | SyntheticImpairment::AvcQualification
                        | SyntheticImpairment::AvcLateFrame
                        | SyntheticImpairment::AvcDeferredRecovery
                        | SyntheticImpairment::AvcWholeFrameLoss
                        | SyntheticImpairment::AvcRecoveryChurn
                        | SyntheticImpairment::AvcRecoveryRetry
                ))
        {
            return Err(ServerError::InvalidConfiguration(
                "finite AVC source bounds/impairment",
            ));
        }
        if matches!(
            self.impairment,
            SyntheticImpairment::AvcDeferredRecovery
                | SyntheticImpairment::AvcWholeFrameLoss
                | SyntheticImpairment::AvcRecoveryChurn
                | SyntheticImpairment::AvcRecoveryRetry
        ) && self.source != VideoSourceProfile::AvcDependent
        {
            return Err(ServerError::InvalidConfiguration(
                "reference-loss fault requires dependent AVC",
            ));
        }
        if self.impairment == SyntheticImpairment::AvcWholeFrameLoss && self.frame_count < 8 {
            return Err(ServerError::InvalidConfiguration(
                "whole-frame loss needs at least eight frames",
            ));
        }
        if self.impairment == SyntheticImpairment::AvcRecoveryChurn && self.frame_count < 15 {
            return Err(ServerError::InvalidConfiguration(
                "recovery churn needs at least fifteen frames",
            ));
        }
        if self.impairment == SyntheticImpairment::AvcRecoveryRetry
            && self.frame_count < AVC_RECOVERY_RETRY_MIN_FRAME_COUNT
        {
            return Err(ServerError::InvalidConfiguration(
                "recovery retry needs at least twenty-four frames",
            ));
        }
        if self.source == VideoSourceProfile::Synthetic
            && matches!(
                self.impairment,
                SyntheticImpairment::AvcQualification | SyntheticImpairment::AvcLateFrame
            )
        {
            return Err(ServerError::InvalidConfiguration("AVC-only impairment"));
        }
        for (name, value) in [
            ("run_duration", self.run_duration),
            ("handshake_timeout", self.handshake_timeout),
            ("peer_timeout", self.peer_timeout),
            ("poll_interval", self.poll_interval),
        ] {
            if value.is_zero() {
                return Err(ServerError::InvalidConfiguration(name));
            }
        }
        if self.frame_count == 0 {
            return Err(ServerError::InvalidConfiguration("frame_count"));
        }
        if self.control_bind.is_ipv4() != self.realtime_bind.is_ipv4() {
            return Err(ServerError::InvalidConfiguration(
                "control/realtime address family",
            ));
        }
        Ok(self)
    }
}

/// Actual endpoints after M7 binding.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SyntheticBoundEndpoints {
    pub control: SocketAddr,
    pub realtime: SocketAddr,
}

/// Bounded result for the most recently completed M7 stream session.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntheticSessionReport {
    pub client_name: String,
    pub control_peer: SocketAddr,
    pub stream_ready: bool,
    pub invalid_control_frames: u64,
    pub frames_attempted: u64,
    pub frames_sent_complete: u64,
    pub video_packets_sent: u64,
    /// Video fragments abandoned because the socket stayed full (live PCVR)
    /// or that hit `WouldBlock` (finite replay profiles).
    pub video_packet_would_block: u64,
    /// Live `WouldBlock` results that were retried and later sent.
    pub video_send_would_block_retries: u64,
    /// Pacing pauses inserted between live fragment bursts.
    pub video_pacing_sleeps: u64,
    pub avc_tracking_without_mapping_skips: u64,
    pub avc_tracking_short_lead_skips: u64,
    pub avc_tracking_pacing_skips: u64,
    /// Post-pacing mapped tracking by conservative lead: <8, 8–10, 10–12, 12–16, >=16 ms.
    pub avc_conservative_lead_buckets: [u64; 5],
    pub avc_delayed_frames: u64,
    pub intentionally_omitted_video_packets: u64,
    pub duplicate_video_packets_sent: u64,
    pub reordered_video_packets_sent: u64,
    pub keyframe_requests_received: u64,
    /// Requests ignored because a newer IDR was already in flight.
    pub keyframe_requests_suppressed_in_flight: u64,
    pub recovery_keyframes_sent: u64,
    pub first_frame_id: Option<u64>,
    pub last_frame_id: Option<u64>,
    pub end_reason: SessionEndReason,
    pub receiver: SessionReport,
    pub live_video: LiveVideoReport,
    pub runtime_bridge: Option<RuntimeBridgeReport>,
    /// SSW motion fields sent and headset counters received (PR-6).
    pub ssw: crate::ssw_send::SswSessionReport,
}

/// Final fixed-size report for one M7 process run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyntheticServerReport {
    pub endpoints: SyntheticBoundEndpoints,
    pub handshake_attempts: u64,
    pub handshake_rejections: u64,
    pub sessions_established: u64,
    pub datagrams_without_active_session: u64,
    pub transport: TransportMetrics,
    pub last_session: Option<SyntheticSessionReport>,
    pub elapsed_ns: u64,
}

/// Bound M7 sender. It owns no runtime, codec, or unbounded application queue.
pub struct M7SyntheticServer {
    avc_units: Option<snail_codec::AnnexBTable<AVC_DEPENDENT_UNIT_COUNT>>,
    config: SyntheticServerConfig,
    listener: TcpListener,
    udp: RealtimeTransport,
    socket_tuning: Option<snail_transport::AppliedSocketTuning>,
    endpoints: SyntheticBoundEndpoints,
    clock: SourceClock,
    session_ids: SessionIdGenerator,
    /// Protocol version negotiated for the session currently being served (RFC-0006).
    session_version: ProtocolVersion,
    /// Recent eye frames, filled only for sessions with `FAST_NACK_V1`.
    nack_ring: NackRing,
    /// Whether the frames of this session are kept in `nack_ring`.
    keep_for_nack: bool,
    /// Datagrams sent again after a `VideoNack`, for the session log.
    nack_resent: u64,
    /// The running session negotiated `WIRED_TCP_V1`.
    wired_session: bool,
    /// Headset settings link; `SETTINGS_V1` is advertised only with it.
    settings: Option<SessionSettings>,
    /// Set while a session runs (the LAN beacon reports it as busy).
    session_active: Option<Arc<AtomicBool>>,
    /// Readers of the machine-readable events (F2); none attached unless asked for.
    events: crate::events::Events,
    /// Desktop mode link; `DESKTOP_V1` is advertised only with it (UX-11).
    desktop: Option<Arc<crate::DesktopLink>>,
    /// Bidirectional Linux virtual audio runtime (`AUDIO_V1` + `MIC_V1`, RFC-0008).
    #[cfg(target_os = "linux")]
    audio: Option<Arc<snail_audio::LinuxAudioRuntime>>,
    /// Headless capability flags allowing tests to advertise `AUDIO_V1`/`MIC_V1`
    /// without touching the host audio daemon.
    advertise_audio_v1: bool,
    advertise_mic_v1: bool,
    /// Clips and OBS mirror (`STREAMERS_V1`, RFC-0010).
    streamers: Option<crate::streamers::StreamersLink>,
    /// Background host telemetry + media controller (`OVERLAY_EX_V1`).
    host_telemetry: Option<Arc<crate::host_telemetry::HostTelemetryService>>,
    /// Background Linux/XSOverlay VR notifications (`OVERLAY_EX_V1`).
    notifications: Option<Arc<crate::notifications::NotificationService>>,
    /// VRChat OSC chatbox UDP sender (`OVERLAY_EX_V1`).
    osc_chatbox: Option<Arc<crate::osc_chatbox::OscChatboxSender>>,
    /// Headsets must pair before a session starts (`serve`, `PAIRING_V1`).
    pairing: Option<PairingGate>,
    /// Estimated body trackers; `BODY_V1` is advertised only with them.
    body: Option<Arc<crate::BodyControl>>,
    /// The «Tracking» bubble (`TRACKING_V1`, settings 38–39).
    tracking: Option<Arc<crate::tracking::TrackingControl>>,
}

/// Unsolicited `BodyStatus` updates are at most this frequent.
const BODY_STATUS_MIN_INTERVAL: Duration = Duration::from_millis(200);

/// What the session last told the headset about the body.
struct BodyStatusLink {
    last_report: Option<snail_protocol::BodyStatus>,
    last_sent_at: Option<Instant>,
}

/// Unsolicited `TrackingStatus` updates are at most this frequent.
const TRACKING_STATUS_MIN_INTERVAL: Duration = Duration::from_millis(500);

/// What the session last told the headset about tracking.
struct TrackingStatusLink {
    sent_revision: Option<u64>,
    last_sent_at: Option<Instant>,
}

/// With pairing, connections that have not authenticated yet are served side
/// by side, so a silent or slow one cannot hold back a paired headset. Beyond
/// these limits the oldest one of the busiest address is dropped.
const MAX_PENDING_HANDSHAKES: usize = 16;
const MAX_PENDING_HANDSHAKES_PER_IP: usize = 4;
const MAX_ACCEPTS_PER_TICK: usize = 32;

/// Unsolicited `StreamersStatus` reports are at most this frequent.
const STREAMERS_STATUS_PERIOD: Duration = Duration::from_millis(500);

enum SourceClock {
    Replay(MonotonicClock),
    Native(SystemMonotonicClock),
}

impl SourceClock {
    fn now(&self) -> Result<TimestampNs, ServerError> {
        match self {
            Self::Replay(clock) => Ok(clock.now()?),
            Self::Native(clock) => Ok(clock.now()?),
        }
    }
}

enum LiveSink<'a> {
    Basic(&'a mut dyn TrackingSink),
    Dynamic(&'a mut dyn LiveTrackingSink),
}

impl LiveSink<'_> {
    fn as_tracking_sink_mut(&mut self) -> &mut dyn TrackingSink {
        match self {
            Self::Basic(sink) => *sink,
            Self::Dynamic(sink) => *sink,
        }
    }
}

struct LiveRun<'a> {
    mailbox: LiveVideoMailbox,
    sink: LiveSink<'a>,
    bridge: RuntimeTrackingBridge,
    controller: Option<Arc<crate::frame_host::DynamicStreamController>>,
    latency: Option<Arc<Mutex<E2eLatencyHooks>>>,
    link_feedback: Option<LinkFeedbackSlot>,
}

fn quantiles_to_summary(q: TelemetryQuantiles) -> Option<LatencySummary> {
    (q.total_observations > 0 && q.retained_observations > 0).then_some(LatencySummary {
        total_observations: q.total_observations,
        retained_observations: q.retained_observations,
        minimum_ns: q.minimum_ns,
        p50_ns: q.p50_ns,
        p95_ns: q.p95_ns,
        maximum_ns: q.maximum_ns,
    })
}

trait PointerSink {
    fn move_abs(&mut self, u: f32, v: f32);
    fn button(&mut self, button: snail_protocol::PointerButtonId, pressed: bool);
    fn scroll(&mut self, dx: f32, dy: f32);
    fn release_all(&mut self);
}

impl PointerSink for snail_local_ipc::VirtualPointer {
    fn move_abs(&mut self, u: f32, v: f32) {
        snail_local_ipc::VirtualPointer::move_abs(self, u, v);
    }

    fn button(&mut self, button: snail_protocol::PointerButtonId, pressed: bool) {
        snail_local_ipc::VirtualPointer::button(self, button, pressed);
    }

    fn scroll(&mut self, dx: f32, dy: f32) {
        snail_local_ipc::VirtualPointer::scroll(self, dx, dy);
    }

    fn release_all(&mut self) {
        snail_local_ipc::VirtualPointer::release_all(self);
    }
}

fn apply_pointer_tick(
    pointer: &mut impl PointerSink,
    pointer_active: bool,
    motion: Option<snail_protocol::PointerMotion>,
    button: Option<snail_protocol::PointerButton>,
    scroll: Option<snail_protocol::PointerScroll>,
    desktop: Option<&crate::desktop::DesktopLink>,
) {
    if pointer_active {
        if let Some(motion) = motion {
            let (u, v) = desktop.map_or((motion.u, motion.v), |link| {
                link.map_pointer_uv(motion.source_id, motion.u, motion.v)
            });
            pointer.move_abs(u, v);
        }
        if let Some(btn) = button {
            pointer.button(btn.button, btn.pressed);
        }
        if let Some(scroll) = scroll {
            pointer.scroll(scroll.dx, scroll.dy);
        }
    } else {
        pointer.release_all();
    }
}

fn live_stopped(live: &Option<LiveRun<'_>>) -> bool {
    live.as_ref().is_some_and(|run| run.mailbox.is_stopped())
}

impl M7SyntheticServer {
    /// Binds explicit TCP control and UDP realtime endpoints.
    pub fn bind(config: SyntheticServerConfig) -> Result<Self, ServerError> {
        let config = config.validate()?;
        let avc_units = if let Some(bytes) = config.source.avc_bytes() {
            let units = snail_codec::parse_annex_b_access_units::<AVC_DEPENDENT_UNIT_COUNT>(bytes)
                .map_err(|_| ServerError::InvalidConfiguration("AVC fixture framing"))?;
            if units.len() != config.source.avc_unit_count() {
                return Err(ServerError::InvalidConfiguration("AVC fixture count"));
            }
            for index in 0..units.len() {
                let unit = units
                    .bytes(bytes, index)
                    .expect("validated embedded AVC range");
                let expected_nal =
                    if config.source == VideoSourceProfile::AvcDependent && index % 8 != 0 {
                        1
                    } else {
                        5
                    };
                if unit.len() > 64 * 1024 || !contains_nal_type(unit, expected_nal) {
                    return Err(ServerError::InvalidConfiguration("AVC fixture size/IDR"));
                }
            }
            Some(units)
        } else {
            None
        };
        let listener = TcpListener::bind(config.control_bind)?;
        listener.set_nonblocking(true)?;
        let mut udp = RealtimeTransport::bind(config.realtime_bind, M7_SYNTHETIC_DATAGRAM_BYTES)?;
        if config.source == VideoSourceProfile::PcvrAvcSbs {
            // USB through `adb reverse`; Wi-Fi does not depend on it.
            if let Err(error) = udp.listen_wired() {
                eprintln!("warning: USB (wired) streaming unavailable: {error}");
            }
        }
        let socket_tuning = Some(udp.apply_tuning(snail_transport::SocketTuning::pcvr_server()));
        let endpoints = SyntheticBoundEndpoints {
            control: listener.local_addr()?,
            realtime: udp.local_address()?,
        };
        Ok(Self {
            avc_units,
            config,
            listener,
            udp,
            socket_tuning,
            endpoints,
            clock: if config.source == VideoSourceProfile::PcvrAvcSbs {
                SourceClock::Native(SystemMonotonicClock)
            } else {
                SourceClock::Replay(MonotonicClock::new(ClockDomain::Pc))
            },
            session_ids: SessionIdGenerator::new(),
            session_version: snail_protocol::current_version(),
            nack_ring: NackRing::default(),
            keep_for_nack: false,
            nack_resent: 0,
            wired_session: false,
            settings: None,
            session_active: None,
            events: crate::events::Events::new(),
            desktop: None,
            #[cfg(target_os = "linux")]
            audio: None,
            advertise_audio_v1: false,
            advertise_mic_v1: false,
            body: None,
            tracking: None,
            streamers: None,
            host_telemetry: None,
            notifications: None,
            osc_chatbox: None,
            pairing: None,
        })
    }

    /// Requires headsets to pair (RFC-0006): without it, nothing of a session
    /// (video, audio, desktop, settings, UDP) starts until the headset proves
    /// it is paired. Lab commands do not set it.
    #[must_use]
    pub fn with_pairing(mut self, gate: PairingGate) -> Self {
        self.pairing = Some(gate);
        self
    }

    /// Serves clip and OBS mirror control (`ClipCommand`, `StreamersStatus`,
    /// settings 29–36) and advertises `STREAMERS_V1` in dynamic PCVR sessions.
    #[must_use]
    pub fn with_streamers(mut self, streamers: crate::streamers::StreamersLink) -> Self {
        self.streamers = Some(streamers);
        self
    }

    /// Attaches background host telemetry and MPRIS/volume control (`OVERLAY_EX_V1`).
    #[must_use]
    pub fn with_host_telemetry(
        mut self,
        telemetry: Arc<crate::host_telemetry::HostTelemetryService>,
    ) -> Self {
        self.host_telemetry = Some(telemetry);
        self
    }

    /// Attaches background Linux D-Bus + XSOverlay UDP notification listener (`OVERLAY_EX_V1`).
    #[must_use]
    pub fn with_notifications(
        mut self,
        notifications: Arc<crate::notifications::NotificationService>,
    ) -> Self {
        self.notifications = Some(notifications);
        self
    }

    /// Attaches a VRChat OSC chatbox UDP sender (`OVERLAY_EX_V1`).
    #[must_use]
    pub fn with_osc_chatbox(mut self, osc: Arc<crate::osc_chatbox::OscChatboxSender>) -> Self {
        self.osc_chatbox = Some(osc);
        self
    }

    /// Advertises `AUDIO_V1` / `MIC_V1` in dynamic PCVR sessions without requiring
    /// a live host PipeWire/PulseAudio runtime (for headless protocol/E2E tests).
    #[must_use]
    pub fn with_audio_capabilities(mut self, audio: bool, mic: bool) -> Self {
        self.advertise_audio_v1 = audio;
        self.advertise_mic_v1 = mic;
        self
    }

    /// Streams PC audio from `snailXR (Audio)` and routes Quest microphone
    /// audio into `snailXR (Microphone)` for v0.9 headsets (`AUDIO_V1` / `MIC_V1`).
    #[cfg(target_os = "linux")]
    #[must_use]
    pub fn with_audio(mut self, audio: Arc<snail_audio::LinuxAudioRuntime>) -> Self {
        self.audio = Some(audio);
        self
    }

    /// Streams the desktop to v0.7 headsets that negotiate `DESKTOP_V1`
    /// while no VR application runs, and serves `SourceList`/`SourceSelect`.
    #[must_use]
    pub fn with_desktop(mut self, desktop: Arc<crate::DesktopLink>) -> Self {
        self.desktop = Some(desktop);
        self
    }

    /// Lets v0.16 headsets that negotiate `BODY_V1` control the estimated
    /// body trackers (`BodyCommand`/`BodyStatus`, settings 24–28).
    #[must_use]
    pub fn with_body(mut self, body: Arc<crate::BodyControl>) -> Self {
        self.body = Some(body);
        self
    }

    /// Lets v0.17 headsets that negotiate `TRACKING_V1` pick the body source,
    /// drive SlimeVR and edit proportions (settings 38–39 and
    /// `TrackingCommand`/`TrackingStatus`/`BodyProportions`).
    #[must_use]
    pub fn with_tracking(mut self, tracking: Arc<crate::tracking::TrackingControl>) -> Self {
        self.tracking = Some(tracking);
        self
    }

    /// Serves `SettingsQuery` / `SettingsUpdate` from v0.7 headsets through
    /// `settings` and advertises `SETTINGS_V1` in dynamic PCVR sessions.
    #[must_use]
    pub fn with_settings(mut self, settings: SessionSettings) -> Self {
        self.settings = Some(settings);
        self
    }

    /// Keeps `active` set while a headset session runs, from the accepted
    /// handshake to the end of the session.
    #[must_use]
    pub fn with_session_indicator(mut self, active: Arc<AtomicBool>) -> Self {
        self.session_active = Some(active);
        self
    }

    /// Reports each headset session (`headset` events) to `events`.
    #[must_use]
    pub fn with_events(mut self, events: crate::events::Events) -> Self {
        self.events = events;
        self
    }

    /// Kernel-effective realtime UDP buffer and QoS settings applied at bind.
    pub const fn socket_tuning(&self) -> Option<snail_transport::AppliedSocketTuning> {
        self.socket_tuning
    }

    pub const fn endpoints(&self) -> SyntheticBoundEndpoints {
        self.endpoints
    }

    /// Accepts sequential finite sessions until the process deadline.
    pub fn run(self) -> Result<SyntheticServerReport, ServerError> {
        if self.config.source == VideoSourceProfile::PcvrAvcSbs {
            return Err(ServerError::InvalidConfiguration(
                "live PCVR requires a tracking sink and video mailbox",
            ));
        }
        self.run_inner(None)
    }

    /// Explicit live composition. Native objects remain with the PC application;
    /// networking and the raw tracking publisher run on this separate worker.
    pub fn run_with_live_video(
        self,
        sink: &mut dyn TrackingSink,
        mailbox: LiveVideoMailbox,
    ) -> Result<SyntheticServerReport, ServerError> {
        if self.config.source != VideoSourceProfile::PcvrAvcSbs {
            return Err(ServerError::InvalidConfiguration(
                "live mailbox requires the PCVR source profile",
            ));
        }
        self.run_inner(Some(LiveRun {
            mailbox,
            sink: LiveSink::Basic(sink),
            bridge: RuntimeTrackingBridge::default(),
            controller: None,
            latency: None,
            link_feedback: None,
        }))
    }

    /// Explicit live PCVR composition supporting mid-session [`DynamicStreamController`] resolution changes.
    pub fn run_with_dynamic_pcvr(
        self,
        sink: &mut dyn LiveTrackingSink,
        mailbox: LiveVideoMailbox,
        controller: Arc<crate::frame_host::DynamicStreamController>,
    ) -> Result<SyntheticServerReport, ServerError> {
        self.run_with_dynamic_pcvr_observed(sink, mailbox, controller, None, None)
    }

    /// Dynamic live PCVR run wiring shared end-to-end latency and Quest UDP link feedback hooks.
    pub fn run_with_dynamic_pcvr_observed(
        self,
        sink: &mut dyn LiveTrackingSink,
        mailbox: LiveVideoMailbox,
        controller: Arc<crate::frame_host::DynamicStreamController>,
        latency: Option<Arc<Mutex<E2eLatencyHooks>>>,
        link_feedback: Option<LinkFeedbackSlot>,
    ) -> Result<SyntheticServerReport, ServerError> {
        if self.config.source != VideoSourceProfile::PcvrAvcSbs {
            return Err(ServerError::InvalidConfiguration(
                "dynamic live PCVR requires the PCVR source profile",
            ));
        }
        self.run_inner(Some(LiveRun {
            mailbox,
            sink: LiveSink::Dynamic(sink),
            bridge: RuntimeTrackingBridge::default(),
            controller: Some(controller),
            latency,
            link_feedback,
        }))
    }

    fn run_inner(
        mut self,
        mut live: Option<LiveRun<'_>>,
    ) -> Result<SyntheticServerReport, ServerError> {
        let started = Instant::now();
        let mut report = SyntheticServerReport {
            endpoints: self.endpoints,
            handshake_attempts: 0,
            handshake_rejections: 0,
            sessions_established: 0,
            datagrams_without_active_session: 0,
            transport: TransportMetrics::default(),
            last_session: None,
            elapsed_ns: 0,
        };

        // Without pairing, one connection at a time, in arrival order.
        let capacity = if self.pairing.is_some() {
            MAX_PENDING_HANDSHAKES
        } else {
            1
        };
        let mut pending: Vec<PendingHandshake> = Vec::new();
        while started.elapsed() < self.config.run_duration && !live_stopped(&live) {
            self.drain_idle_datagrams(&mut report)?;
            self.accept_pending(&mut pending, capacity, &mut report)?;
            let dyn_ctrl = live.as_ref().and_then(|run| run.controller.clone());
            let Some(session) =
                self.advance_pending(&mut pending, dyn_ctrl.as_deref(), &mut report)?
            else {
                std::thread::sleep(self.config.poll_interval);
                continue;
            };
            // The others start over once this session ends.
            report.handshake_rejections = report
                .handshake_rejections
                .saturating_add(pending.len() as u64);
            pending.clear();

            report.sessions_established = report.sessions_established.saturating_add(1);
            if let Some(run) = live.as_mut() {
                run.bridge.begin(run.sink.as_tracking_sink_mut());
            }
            let session_ver = session.receiver.version();
            let session_feats = session.receiver.negotiated_features();
            let audio_neg = snail_protocol::capability_negotiated(
                session_ver,
                session_feats,
                CapabilityFlags::AUDIO_V1,
            );
            let mic_neg = snail_protocol::capability_negotiated(
                session_ver,
                session_feats,
                CapabilityFlags::MIC_V1,
            );
            let headset = crate::pairing_gate::printable(&session.client_name);
            self.events.emit(crate::events::Event::Headset {
                connected: true,
                name: headset.clone(),
            });
            self.mark_session_active(true, audio_neg, mic_neg);
            let result = self.run_session(session, started, &mut live);
            self.udp.expect_wired(None);
            self.wired_session = false;
            self.keep_for_nack = false;
            self.nack_ring.clear();
            self.mark_session_active(false, false, false);
            self.events.emit(crate::events::Event::Headset {
                connected: false,
                name: headset,
            });
            if let Some(desktop) = &self.desktop {
                // Back to immersive until the next desktop session.
                desktop.set_session_desktop(false);
                desktop.set_session_layer(false);
            }
            if let Some(run) = live.as_mut() {
                if let Some(ctrl) = run.controller.as_ref() {
                    ctrl.clear_headset_session();
                }
                run.mailbox.set_ssw_peer(false);
                run.bridge.end(run.sink.as_tracking_sink_mut());
            }
            report.last_session = Some(result?);
        }
        report.handshake_rejections = report
            .handshake_rejections
            .saturating_add(pending.len() as u64);

        report.transport = self.udp.metrics();
        report.elapsed_ns = elapsed_ns(started);
        Ok(report)
    }

    fn mark_session_active(&self, active: bool, audio_negotiated: bool, mic_negotiated: bool) {
        if let Some(flag) = &self.session_active {
            flag.store(active, Ordering::Release);
        }
        #[cfg(target_os = "linux")]
        if let Some(audio) = &self.audio {
            if active {
                audio.on_session_connected_with(audio_negotiated, mic_negotiated);
            } else {
                audio.on_session_disconnected();
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (audio_negotiated, mic_negotiated);
    }

    /// Takes the connections waiting in the backlog, up to `capacity` pending.
    fn accept_pending(
        &mut self,
        pending: &mut Vec<PendingHandshake>,
        capacity: usize,
        report: &mut SyntheticServerReport,
    ) -> Result<(), ServerError> {
        for _ in 0..MAX_ACCEPTS_PER_TICK {
            if capacity == 1 && !pending.is_empty() {
                break;
            }
            let (stream, peer) = match self.listener.accept() {
                Ok(accepted) => accepted,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                // The peer gave up while waiting in the backlog.
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionAborted
                            | io::ErrorKind::ConnectionReset
                            | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            report.handshake_attempts = report.handshake_attempts.saturating_add(1);
            let Ok(handshake) = self.begin_handshake(stream, peer) else {
                report.handshake_rejections = report.handshake_rejections.saturating_add(1);
                continue;
            };
            if let Some(index) = eviction(pending, peer.ip(), capacity) {
                pending.remove(index);
                report.handshake_rejections = report.handshake_rejections.saturating_add(1);
            }
            pending.push(handshake);
        }
        Ok(())
    }

    /// Moves every pending handshake as far as the bytes received allow, and
    /// returns the first that completes.
    fn advance_pending(
        &mut self,
        pending: &mut Vec<PendingHandshake>,
        controller: Option<&crate::frame_host::DynamicStreamController>,
        report: &mut SyntheticServerReport,
    ) -> Result<Option<SyntheticHandshake>, ServerError> {
        let mut index = 0;
        while index < pending.len() {
            let handshake = pending.remove(index);
            match self.advance_handshake(handshake, controller) {
                Ok(HandshakeStep::Waiting(handshake)) => {
                    pending.insert(index, *handshake);
                    index += 1;
                }
                Ok(HandshakeStep::Done(session)) => return Ok(Some(*session)),
                Err(HandshakeError::Rejected) => {
                    report.handshake_rejections = report.handshake_rejections.saturating_add(1);
                }
                Err(HandshakeError::Server(error)) => return Err(error),
            }
        }
        Ok(None)
    }

    #[cfg(test)]
    fn handshake(
        &mut self,
        stream: TcpStream,
        peer: SocketAddr,
        server_started: Instant,
    ) -> Result<SyntheticHandshake, HandshakeError> {
        self.handshake_with_controller(stream, peer, server_started, None)
    }

    /// Drives one handshake to its end.
    #[cfg(test)]
    fn handshake_with_controller(
        &mut self,
        stream: TcpStream,
        peer: SocketAddr,
        server_started: Instant,
        controller: Option<&crate::frame_host::DynamicStreamController>,
    ) -> Result<SyntheticHandshake, HandshakeError> {
        let mut pending = self.begin_handshake(stream, peer)?;
        while server_started.elapsed() < self.config.run_duration {
            match self.advance_handshake(pending, controller)? {
                HandshakeStep::Waiting(next) => pending = *next,
                HandshakeStep::Done(session) => return Ok(*session),
            }
            std::thread::sleep(self.config.poll_interval);
        }
        Err(HandshakeError::Rejected)
    }

    fn begin_handshake(
        &self,
        stream: TcpStream,
        peer: SocketAddr,
    ) -> Result<PendingHandshake, HandshakeError> {
        let control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT)
            .map_err(|_| HandshakeError::Rejected)?;
        Ok(PendingHandshake {
            control,
            peer,
            since: Instant::now(),
            pairing: None,
        })
    }

    /// One non-blocking step: `ClientHello`, then, with pairing,
    /// `PairingResponse`. Each has `handshake_timeout` to arrive. Anything the
    /// peer does wrong only closes its connection.
    fn advance_handshake(
        &mut self,
        mut pending: PendingHandshake,
        controller: Option<&crate::frame_host::DynamicStreamController>,
    ) -> Result<HandshakeStep, HandshakeError> {
        if pending.since.elapsed() >= self.config.handshake_timeout {
            return Err(HandshakeError::Rejected);
        }
        let frame = match pending.control.try_receive() {
            Ok(ControlReceiveOutcome::Frame(frame)) => frame,
            Ok(ControlReceiveOutcome::WouldBlock) => {
                return Ok(HandshakeStep::Waiting(Box::new(pending)));
            }
            Err(_) => return Err(HandshakeError::Rejected),
        };
        let envelope = decode_message(frame).map_err(|_| HandshakeError::Rejected)?;
        match pending.pairing.take() {
            None => {
                let Message::ClientHello(message) = envelope.message else {
                    return Err(HandshakeError::Rejected);
                };
                if message.version != envelope.version {
                    return Err(HandshakeError::Rejected);
                }
                let hello = OwnedClientHello {
                    version: negotiate_version(envelope.version).ok_or(HandshakeError::Rejected)?,
                    sequence: message.sequence,
                    client_name: message.client_name.to_owned(),
                    capabilities: message.capabilities,
                };
                self.answer_hello(pending, hello, controller)
            }
            Some(exchange) => {
                let Message::PairingResponse(response) = envelope.message else {
                    return Err(HandshakeError::Rejected);
                };
                if envelope.version != exchange.accepted.hello.version
                    || envelope.session_id != exchange.accepted.session_id
                {
                    return Err(HandshakeError::Rejected);
                }
                self.answer_pairing(pending, *exchange, response, controller)
            }
        }
    }

    /// Checks the hello, answers `ServerHello` and, when the headset has to
    /// pair, the challenge. Nothing outside this connection changes unless the
    /// session starts here (no pairing asked).
    fn answer_hello(
        &mut self,
        mut pending: PendingHandshake,
        hello: OwnedClientHello,
        controller: Option<&crate::frame_host::DynamicStreamController>,
    ) -> Result<HandshakeStep, HandshakeError> {
        let offered = hello.capabilities;
        let codec = if let Some(ctrl) = controller {
            crate::frame_host::resolve_codec_for_caps(
                ctrl.codec_preference(),
                ctrl.supported_codecs(),
                Some(offered.codecs),
            )
            .map_err(|_| HandshakeError::Rejected)?
        } else {
            let required_codec = self.config.source.configuration().codec;
            if !offered.codecs.contains(required_codec) {
                return Err(HandshakeError::Rejected);
            }
            required_codec
        };
        if !offered.features.contains(CapabilityFlags::HEAD_POSE) {
            return Err(HandshakeError::Rejected);
        }
        let offers_pairing = offered.features.contains(CapabilityFlags::PAIRING_V1);
        let mut must_pair = false;
        let mut restricted = false;
        if let Some(gate) = &mut self.pairing {
            if offers_pairing {
                // A hello older than the pairing messages cannot mean it.
                if !snail_protocol::capability_negotiated(
                    hello.version,
                    offered.features,
                    CapabilityFlags::PAIRING_V1,
                ) {
                    return Err(HandshakeError::Rejected);
                }
                must_pair = true;
            } else if gate.allows_unpaired() {
                restricted = true;
            } else {
                gate.log_legacy_rejected(&hello.client_name, pending.peer.ip());
                return Err(HandshakeError::Rejected);
            }
        }

        let max_refresh = offered.limits.max_refresh_rate_millihz();
        let (configuration, mut capabilities) = if let Some(ctrl) = controller {
            let cfg = ctrl
                .preview_for_headset(codec, max_refresh, offered.limits.max_bitrate_bps())
                .map_err(|_| HandshakeError::Rejected)?
                .protocol_configuration()
                .map_err(|_| ServerError::InvalidConfiguration("dynamic initial configuration"))
                .map_err(HandshakeError::Server)?;
            (cfg, self.dynamic_capabilities(ctrl))
        } else {
            (
                self.config.source.configuration(),
                self.config.source.capabilities(),
            )
        };
        // Only a control connection from loopback can have come through
        // `adb reverse`.
        if controller.is_some() && self.udp.wired_available() && pending.peer.ip().is_loopback() {
            capabilities.features = capabilities.features.union(CapabilityFlags::WIRED_TCP_V1);
        }
        if must_pair {
            capabilities.features = capabilities.features.union(CapabilityFlags::PAIRING_V1);
        } else if restricted {
            capabilities.features = PairingGate::restrict_unpaired(capabilities.features);
        }
        if !offered.supports(configuration) {
            return Err(HandshakeError::Rejected);
        }
        let accepted = AcceptedHello {
            session_id: self.session_ids.next().map_err(HandshakeError::Server)?,
            codec,
            capabilities,
            hello,
        };
        if !must_pair {
            self.send_handshake(
                &mut pending.control,
                &accepted,
                Message::ServerHello(ServerHello {
                    sequence: accepted.hello.sequence,
                    accepted_version: accepted.hello.version,
                    session_id: accepted.session_id,
                    capabilities,
                }),
            )?;
            if restricted {
                if let Some(gate) = &self.pairing {
                    gate.log_legacy_admitted(&accepted.hello.client_name, pending.peer.ip());
                }
            }
            apply_headset(controller, &accepted);
            return self.accept_session(pending, accepted);
        }
        let issued = self
            .pairing
            .as_mut()
            .and_then(|gate| gate.challenge(accepted.session_id, accepted.hello.sequence.next()))
            .ok_or(HandshakeError::Rejected)?;
        self.send_handshake(
            &mut pending.control,
            &accepted,
            Message::ServerHello(ServerHello {
                sequence: accepted.hello.sequence,
                accepted_version: accepted.hello.version,
                session_id: accepted.session_id,
                capabilities,
            }),
        )?;
        self.send_handshake(
            &mut pending.control,
            &accepted,
            Message::PairingChallenge(issued.message()),
        )?;
        pending.since = Instant::now();
        pending.pairing = Some(Box::new(PairingExchange { accepted, issued }));
        Ok(HandshakeStep::Waiting(Box::new(pending)))
    }

    /// Sends `PairingResult`; only `Authenticated` and `Paired` keep the
    /// connection and start the session.
    fn answer_pairing(
        &mut self,
        mut pending: PendingHandshake,
        exchange: PairingExchange,
        response: PairingResponse,
        controller: Option<&crate::frame_host::DynamicStreamController>,
    ) -> Result<HandshakeStep, HandshakeError> {
        let PairingExchange { accepted, issued } = exchange;
        let reply = self
            .pairing
            .as_mut()
            .and_then(|gate| {
                gate.respond(
                    issued,
                    &response,
                    &accepted.hello.client_name,
                    pending.peer.ip(),
                )
            })
            .ok_or(HandshakeError::Rejected)?;
        self.send_handshake(
            &mut pending.control,
            &accepted,
            Message::PairingResult(reply.result),
        )?;
        if !reply.grants_session() {
            return Err(HandshakeError::Rejected);
        }
        apply_headset(controller, &accepted);
        self.accept_session(pending, accepted)
    }

    fn send_handshake(
        &self,
        control: &mut TcpControlStream,
        accepted: &AcceptedHello,
        message: Message<'_>,
    ) -> Result<(), HandshakeError> {
        send_control(
            control,
            Envelope {
                version: accepted.hello.version,
                session_id: accepted.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
        // A peer that closes or stops reading only loses its connection.
        .map_err(|_| HandshakeError::Rejected)
    }

    fn accept_session(
        &self,
        pending: PendingHandshake,
        accepted: AcceptedHello,
    ) -> Result<HandshakeStep, HandshakeError> {
        let negotiated_features = accepted
            .hello
            .capabilities
            .features
            .intersection(accepted.capabilities.features);
        let receiver = TrackingReceiver::new_negotiated(
            self.config.receiver,
            accepted.hello.version,
            accepted.session_id,
            pending.peer.ip(),
            negotiated_features,
        )
        .map_err(ServerError::from)
        .map_err(HandshakeError::Server)?;
        Ok(HandshakeStep::Done(Box::new(SyntheticHandshake {
            control: pending.control,
            control_peer: pending.peer,
            client_name: accepted.hello.client_name,
            session_id: accepted.session_id,
            receiver,
        })))
    }

    /// What a dynamic PCVR session offers, before any pairing restriction.
    fn dynamic_capabilities(
        &self,
        ctrl: &crate::frame_host::DynamicStreamController,
    ) -> EndpointCapabilities {
        // SSW_V1: the live PCVR path estimates motion and sends fields
        // (RFC-0007); whether it does is setting 15.
        let mut features = synthetic_capabilities()
            .features
            .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT)
            .union(CapabilityFlags::COMPACT_VIDEO_FEC)
            .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC)
            .union(CapabilityFlags::SSW_V1)
            .union(CapabilityFlags::SPACE_DRAG_V1)
            .union(CapabilityFlags::OPTICS_V1)
            .union(CapabilityFlags::OVERLAY_EX_V1)
            .union(CapabilityFlags::HAND_TRACKING_V1)
            .union(CapabilityFlags::USER_PRESENCE_V1)
            .union(CapabilityFlags::FOVEATED_ENCODING_V1)
            .union(ctrl.advertised_ten_bit_features());
        if fast_nack_enabled() {
            features = features.union(CapabilityFlags::FAST_NACK_V1);
        }
        if self.settings.is_some() {
            features = features.union(CapabilityFlags::SETTINGS_V1);
        }
        if self.desktop.is_some() {
            features = features
                .union(CapabilityFlags::DESKTOP_V1)
                .union(CapabilityFlags::POINTER_V1)
                .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
                .union(CapabilityFlags::KEYBOARD_V1);
            if crate::workspaces::available() {
                features = features.union(CapabilityFlags::WORKSPACES_V1);
            }
            if desktop_layer_enabled() {
                features = features.union(CapabilityFlags::DESKTOP_LAYER_V1);
            }
        }
        let mut want_audio = self.advertise_audio_v1;
        let mut want_mic = self.advertise_mic_v1;
        #[cfg(target_os = "linux")]
        if self.audio.is_some() {
            want_audio = true;
            want_mic = true;
        }
        if want_audio {
            features = features.union(CapabilityFlags::AUDIO_V1);
        }
        if want_mic {
            features = features.union(CapabilityFlags::MIC_V1);
        }
        if self.streamers.is_some() {
            features = features.union(CapabilityFlags::STREAMERS_V1);
        }
        if self.body.is_some() {
            features = features.union(CapabilityFlags::BODY_V1);
        }
        if self.tracking.is_some() && self.settings.is_some() {
            features = features.union(CapabilityFlags::TRACKING_V1);
            if self.body.is_some() {
                features = features.union(CapabilityFlags::META_BODY_V1);
            }
        }
        EndpointCapabilities {
            limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000)
                .expect("dynamic limits are valid"),
            codecs: ctrl.supported_codecs(),
            features,
        }
    }

    fn run_session(
        &mut self,
        mut session: SyntheticHandshake,
        server_started: Instant,
        live: &mut Option<LiveRun<'_>>,
    ) -> Result<SyntheticSessionReport, ServerError> {
        let version = session.receiver.version();
        self.session_version = version;
        self.nack_ring.clear();
        self.nack_resent = 0;
        self.wired_session = snail_protocol::capability_negotiated(
            version,
            session.receiver.negotiated_features(),
            CapabilityFlags::WIRED_TCP_V1,
        );
        self.udp
            .expect_wired(self.wired_session.then_some(session.session_id));
        if self.wired_session {
            println!("SnailXR USB (wired) session: TCP lanes, no FEC, no packet pacing");
        }
        // Nothing is lost on the cable, so there is nothing to keep.
        self.keep_for_nack = !self.wired_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::FAST_NACK_V1,
            );
        let dynamic_ctrl = live.as_ref().and_then(|run| run.controller.clone());
        let desktop_session = self.desktop.is_some()
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::DESKTOP_V1,
            );
        let pointer_session = desktop_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::POINTER_V1,
            );
        let desktop_overlay_session = desktop_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::DESKTOP_OVERLAY_V1,
            );
        let layer_session = desktop_overlay_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::DESKTOP_LAYER_V1,
            )
            && session
                .receiver
                .negotiated_features()
                .contains(CapabilityFlags::COMPACT_VIDEO_FEC);
        let layer_av1_session =
            layer_session && version.minor >= snail_protocol::DESKTOP_LAYER_AV1_MINOR;
        eprintln!(
            "snail-server: session started: protocol=v{}.{} layer={layer_session} layer_av1={layer_av1_session}",
            version.major, version.minor
        );
        let body_session = self.body.is_some()
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::BODY_V1,
            );
        let meta_body_session = body_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::META_BODY_V1,
            );
        if let Some(b) = &self.body {
            b.discard_pending_answers();
        }
        let mut body_link = BodyStatusLink {
            last_report: None,
            last_sent_at: None,
        };
        let tracking_session = self.tracking.is_some()
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::TRACKING_V1,
            );
        if let Some(tracking) = &self.tracking {
            tracking.discard_pending_answers();
        }
        let mut tracking_link = TrackingStatusLink {
            sent_revision: None,
            last_sent_at: None,
        };
        let keyboard_session = desktop_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::KEYBOARD_V1,
            );
        // The dock switches with reserved `KeyEvent` codes, so it needs a
        // keyboard session too.
        let workspaces_session = keyboard_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::WORKSPACES_V1,
            );
        let overlay_ex_session = snail_protocol::capability_negotiated(
            version,
            session.receiver.negotiated_features(),
            CapabilityFlags::OVERLAY_EX_V1,
        );
        let streamers_link = self.streamers.clone().filter(|_| {
            snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::STREAMERS_V1,
            )
        });
        if let Some(link) = &streamers_link {
            let _ = link.clips().take_results();
        }
        let mut streamers_replies: Vec<snail_protocol::StreamersStatus> = Vec::new();
        let mut streamers_sent: Option<(u64, Instant)> = None;
        let mut next_layer_sequence = Sequence::new(0);
        let mut layer_keyframe_requests = 0_u64;
        let mut layer_frames_sent = 0_u64;
        let mut virtual_pointer = snail_local_ipc::VirtualPointer::lazy();
        let mut virtual_keyboard = snail_local_ipc::VirtualKeyboard::lazy();
        if let Some(ctrl) = &dynamic_ctrl {
            // A desktop stream from the previous session ends within a few
            // milliseconds; never offer it to a headset that cannot show it.
            let deadline = Instant::now() + Duration::from_secs(1);
            while !matches!(
                ctrl.active_config().content,
                snail_protocol::StreamContent::Immersive
            ) && !desktop_session
                && Instant::now() < deadline
            {
                std::thread::sleep(Duration::from_millis(2));
            }
        }
        let (
            mut active_stream_id,
            mut active_config_revision,
            initial_content,
            initial_config,
            initial_foveation,
            initial_color_depth,
        ) = if let Some(ctrl) = &dynamic_ctrl {
            let _ = ctrl.take_pending_stream_start();
            // Only a headset that can unwarp gets warped frames.
            ctrl.set_foveation_peer(snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::FOVEATED_ENCODING_V1,
            ));
            ctrl.set_session_ten_bit_caps(version, session.receiver.negotiated_features());
            let active = ctrl.active_config();
            let content = if desktop_session {
                active.content
            } else {
                snail_protocol::StreamContent::Immersive
            };
            let config = active
                .protocol_configuration()
                .map_err(|_| ServerError::InvalidConfiguration("dynamic initial configuration"))?;
            let foveation = active.foveation;
            let color_depth = active.color_depth;
            (
                active.stream_id,
                active.config_revision,
                content,
                config,
                foveation,
                color_depth,
            )
        } else {
            (
                STREAM_ID,
                CONFIG_REVISION,
                snail_protocol::StreamContent::Immersive,
                self.config.source.configuration(),
                None,
                snail_protocol::ColorDepth::Bit8,
            )
        };
        let mut active_codec = initial_config.codec;
        let mut next_control_sequence = 1_u32;
        let features = session.receiver.negotiated_features();
        let mut ssw = crate::ssw_send::SswSessionReport {
            negotiated: snail_protocol::capability_negotiated(
                version,
                features,
                CapabilityFlags::SSW_V1,
            ),
            ..Default::default()
        };
        if let Some(run) = live.as_ref() {
            run.mailbox.set_ssw_peer(ssw.negotiated);
        }
        let mut next_motion_sequence = 0_u32;
        let _settings_session = self
            .settings
            .as_ref()
            .map(crate::control::SessionSettings::open);
        // A peer that is already gone ends its session, not the server.
        let stream_offered = send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message: Message::StreamStart(StreamStart {
                    sequence: Sequence::new(next_control_sequence),
                    stream_id: active_stream_id,
                    config_revision: active_config_revision,
                    initial_frame_id: FIRST_FRAME_ID,
                    configuration: initial_config,
                    content: initial_content,
                    foveation: initial_foveation,
                    color_depth: initial_color_depth,
                }),
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
        .is_ok();

        let ready_started = Instant::now();
        let mut invalid_control_frames = 0_u64;
        let stream_ready = loop {
            if !stream_offered
                || ready_started.elapsed() >= self.config.handshake_timeout
                || server_started.elapsed() >= self.config.run_duration
                || live_stopped(live)
            {
                break false;
            }
            if self
                .send_settings_replies(
                    &mut session,
                    &mut next_control_sequence,
                    dynamic_ctrl
                        .as_ref()
                        .is_some_and(|c| c.supported_codecs().contains(CodecId::AV1)),
                )
                .is_err()
            {
                break false;
            }
            match session.control.try_receive() {
                Ok(ControlReceiveOutcome::Frame(frame)) => {
                    let mut settings_request = None;
                    let mut handled_optics = false;
                    let matched_ready = decode_message(frame).ok().and_then(|envelope| {
                        (envelope.version == version && envelope.session_id == session.session_id)
                            .then_some(envelope.message)
                            .and_then(|msg| match msg {
                                Message::StreamReady(ready)
                                    if ready.stream_id == active_stream_id
                                        && ready.config_revision == active_config_revision =>
                                {
                                    Some(ready)
                                }
                                Message::HeadsetOptics(update) => {
                                    if let Some(ctrl) = &dynamic_ctrl {
                                        ctrl.set_headset_optics(update.optics);
                                        eprintln!(
                                            "snail-server: headset optics ipd={:.2}mm left_fov=[{:.4},{:.4},{:.4},{:.4}] right_fov=[{:.4},{:.4},{:.4},{:.4}]",
                                            update.optics.ipd_meters * 1000.0,
                                            update.optics.left_fov_rad[0],
                                            update.optics.left_fov_rad[1],
                                            update.optics.left_fov_rad[2],
                                            update.optics.left_fov_rad[3],
                                            update.optics.right_fov_rad[0],
                                            update.optics.right_fov_rad[1],
                                            update.optics.right_fov_rad[2],
                                            update.optics.right_fov_rad[3],
                                        );
                                        handled_optics = true;
                                    }
                                    None
                                }
                                // A headset may ask for settings before the
                                // stream is ready.
                                message => {
                                    settings_request =
                                        self.settings_request(version, features, &message);
                                    None
                                }
                            })
                    });
                    if let Some(ready) = matched_ready {
                        if let Some(ctrl) = &dynamic_ctrl {
                            let _ = ctrl.confirm_stream_ready(ready);
                        }
                        break true;
                    }
                    match settings_request {
                        Some(request) => {
                            if self
                                .submit_settings(&mut session, request, &mut next_control_sequence)
                                .is_err()
                            {
                                break false;
                            }
                        }
                        None if !handled_optics => {
                            invalid_control_frames = invalid_control_frames.saturating_add(1)
                        }
                        None => {}
                    }
                }
                Ok(ControlReceiveOutcome::WouldBlock) => {
                    std::thread::sleep(self.config.poll_interval);
                }
                // A broken or malformed stream ends this session only.
                Err(_) => break false,
            }
        };

        let mut frames_attempted = 0_u64;
        let mut frames_sent_complete = 0_u64;
        let mut video_packets_sent = 0_u64;
        let mut video_packet_would_block = 0_u64;
        let mut video_send_would_block_retries = 0_u64;
        let mut video_pacing_sleeps = 0_u64;
        let mut avc_tracking_without_mapping_skips = 0_u64;
        let mut avc_tracking_short_lead_skips = 0_u64;
        let mut avc_tracking_pacing_skips = 0_u64;
        let mut avc_conservative_lead_buckets = [0_u64; 5];
        let mut avc_delayed_frames = 0_u64;
        let mut intentionally_omitted_video_packets = 0_u64;
        let mut duplicate_video_packets_sent = 0_u64;
        let mut reordered_video_packets_sent = 0_u64;
        let mut keyframe_requests_received = 0_u64;
        let mut keyframe_requests_suppressed_in_flight = 0_u64;
        let mut recovery_keyframes_sent = 0_u64;
        let mut last_idr_sent: Option<(FrameId, Instant)> = None;
        let mut force_keyframe = false;
        let mut deferred_recovery_frames_remaining = 0_u8;
        let mut last_keyframe_request_sequence = None;
        let mut first_frame_id = None;
        let mut last_frame_id = None;
        let mut receive_buffer = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let mut next_frame_id = FIRST_FRAME_ID;
        let mut next_avc_unit_index = 0_usize;
        let mut last_avc_send: Option<Instant> = None;
        let mut next_video_sequence = Sequence::new(0);
        let mut next_haptic_sequence = Sequence::new(0);
        #[cfg(target_os = "linux")]
        let mut next_downlink_audio_sequence = Sequence::new(0);
        #[cfg(target_os = "linux")]
        let audio_negotiated = self.audio.is_some()
            && snail_protocol::capability_negotiated(version, features, CapabilityFlags::AUDIO_V1);
        #[cfg(target_os = "linux")]
        let mic_negotiated = self.audio.is_some()
            && snail_protocol::capability_negotiated(version, features, CapabilityFlags::MIC_V1);
        let mut stop_sent = false;
        let mut last_valid_peer_activity = Instant::now();
        let mut live_video = LiveVideoReport::default();
        let mut live_timings = crate::live_video::LiveAdmissionTimings::default();
        let mut last_live_frame_id = None;
        let mut pending_live_frame: Option<crate::LiveEncodedFrame> = None;
        let mut fec_policy = crate::fec_policy::FecPolicy::new();
        let mut last_telemetry_at = Instant::now();
        let mut last_telemetry_frames = 0_u64;
        let mut video_bytes_sent = 0_u64;
        let mut last_telemetry_bytes = 0_u64;
        let lazy_osc = std::cell::OnceCell::new();

        // The frame host may switch to the desktop once the first stream
        // is ready (then the next StreamStart carries it).
        let mut sent_sources = 0_u64;
        // `None` until the first list goes out, even an empty one.
        let mut sent_workspaces: Option<u64> = None;
        if let (Some(desktop), true) = (&self.desktop, stream_ready && desktop_session) {
            desktop.set_session_desktop(true);
            desktop.set_session_layer(layer_session);
            desktop.set_session_layer_av1(layer_av1_session);
        }

        let end_reason = if !stream_ready {
            eprintln!("snail-server: control closed: headset did not send StreamReady");
            let _ = send_disconnect_with_reason(
                &mut session.control,
                version,
                session.session_id,
                DisconnectReason::ProtocolError,
            );
            SessionEndReason::ControlClosed
        } else {
            loop {
                // `PointerButton` and `PointerScroll` from TCP wait for this
                // iteration's UDP `PointerMotion` so events land on the new cursor.
                let mut tick_pointer_button = None;
                let mut tick_pointer_scroll = None;
                if live_stopped(live) {
                    let _ = send_stream_stop_once(
                        &mut session.control,
                        version,
                        session.session_id,
                        active_stream_id,
                        &mut next_control_sequence,
                        &mut stop_sent,
                        self.config.handshake_timeout,
                        self.config.poll_interval,
                    );
                    let _ = send_disconnect_with_reason(
                        &mut session.control,
                        version,
                        session.session_id,
                        DisconnectReason::Requested,
                    );
                    break SessionEndReason::LocalSourceStopped;
                }
                if server_started.elapsed() >= self.config.run_duration {
                    let _ = send_stream_stop_once(
                        &mut session.control,
                        version,
                        session.session_id,
                        active_stream_id,
                        &mut next_control_sequence,
                        &mut stop_sent,
                        self.config.handshake_timeout,
                        self.config.poll_interval,
                    );
                    let _ = send_disconnect_with_reason(
                        &mut session.control,
                        version,
                        session.session_id,
                        DisconnectReason::Requested,
                    );
                    break SessionEndReason::ServerDurationElapsed;
                }

                if let Some(ctrl) = &dynamic_ctrl {
                    if let Some((pending_cfg, initial_fid)) = ctrl.take_pending_stream_start() {
                        next_control_sequence = next_control_sequence.saturating_add(1);
                        let proto = pending_cfg.protocol_configuration().map_err(|_| {
                            ServerError::InvalidConfiguration("dynamic stream config")
                        })?;
                        if pending_live_frame.as_ref().is_some_and(|frame| {
                            frame.metadata.config_revision != pending_cfg.config_revision
                                || Some(frame.codec) != expected_video_codec(pending_cfg.codec)
                        }) {
                            pending_live_frame = None;
                        }
                        last_idr_sent = None;
                        if let Some(ref run) = *live {
                            run.mailbox.request_idr();
                        }
                        if let Err(err) = send_control(
                            &mut session.control,
                            Envelope {
                                version,
                                session_id: session.session_id,
                                message: Message::StreamStart(StreamStart {
                                    sequence: Sequence::new(next_control_sequence),
                                    stream_id: pending_cfg.stream_id,
                                    config_revision: pending_cfg.config_revision,
                                    initial_frame_id: initial_fid,
                                    configuration: proto,
                                    content: pending_cfg.content,
                                    foveation: pending_cfg.foveation,
                                    color_depth: pending_cfg.color_depth,
                                }),
                            },
                            self.config.handshake_timeout,
                            self.config.poll_interval,
                        ) {
                            eprintln!("snail-server: control closed sending StreamStart: {err}");
                            break SessionEndReason::ControlClosed;
                        }
                    }
                }

                if let (true, Some(desktop)) = (layer_session, &self.desktop) {
                    if let Some(stream) = desktop.take_unsent_layer() {
                        next_control_sequence = next_control_sequence.saturating_add(1);
                        next_layer_sequence = Sequence::new(0);
                        if let Err(err) = send_control(
                            &mut session.control,
                            Envelope {
                                version,
                                session_id: session.session_id,
                                message: Message::DesktopLayerStream(
                                    snail_protocol::DesktopLayerStream {
                                        sequence: Sequence::new(next_control_sequence),
                                        stream,
                                    },
                                ),
                            },
                            self.config.handshake_timeout,
                            self.config.poll_interval,
                        ) {
                            eprintln!(
                                "snail-server: control closed sending DesktopLayerStream: {err}"
                            );
                            break SessionEndReason::ControlClosed;
                        }
                    }
                }

                if let Err(err) = self.send_settings_replies(
                    &mut session,
                    &mut next_control_sequence,
                    dynamic_ctrl
                        .as_ref()
                        .is_some_and(|c| c.supported_codecs().contains(CodecId::AV1)),
                ) {
                    eprintln!("snail-server: control closed sending settings reply: {err}");
                    break SessionEndReason::ControlClosed;
                }
                if body_session {
                    if let Err(err) = self.send_body_updates(&mut session, &mut body_link) {
                        eprintln!("snail-server: control closed sending body update: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if tracking_session {
                    if let Err(err) = self.send_tracking_updates(&mut session, &mut tracking_link) {
                        eprintln!("snail-server: control closed sending tracking update: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if desktop_session {
                    if let Err(err) = self.send_source_list(
                        &mut session,
                        &mut sent_sources,
                        &mut next_control_sequence,
                    ) {
                        eprintln!("snail-server: control closed sending SourceList: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if workspaces_session
                    && self
                        .send_workspace_list(
                            &mut session,
                            &mut sent_workspaces,
                            &mut next_control_sequence,
                        )
                        .is_err()
                {
                    break SessionEndReason::ControlClosed;
                }
                let mut settings_request = None;
                let mut body_command = None;
                let mut tracking_command = None;
                match session.control.try_receive() {
                    Ok(ControlReceiveOutcome::Frame(frame)) => match decode_message(frame) {
                        Ok(envelope)
                            if envelope.version == version
                                && envelope.session_id == session.session_id =>
                        {
                            match envelope.message {
                                Message::Disconnect(_) => {
                                    break SessionEndReason::PeerRequested;
                                }
                                ref message @ (Message::SettingsQuery(_)
                                | Message::SettingsUpdate(_)) => {
                                    settings_request =
                                        self.settings_request(version, features, message);
                                    if settings_request.is_none() {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::BodyCommand(command) => {
                                    if body_session {
                                        body_command = Some(command);
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::BodySkeleton(skeleton) => {
                                    if meta_body_session {
                                        if let Some(LiveSink::Dynamic(sink)) =
                                            live.as_mut().map(|run| &mut run.sink)
                                        {
                                            sink.publish_body_skeleton(&skeleton);
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::TrackingCommand(command) => {
                                    if tracking_session {
                                        tracking_command = Some(command);
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::SourceSelect(select) => {
                                    let accepted = desktop_session
                                        && self.desktop.as_ref().is_some_and(|desktop| {
                                            desktop.request(select.source_id)
                                        });
                                    if !accepted {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::PointerButton(btn) => {
                                    if pointer_session {
                                        tick_pointer_button = Some(btn);
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::PointerScroll(scroll) => {
                                    if pointer_session {
                                        tick_pointer_scroll = Some(scroll);
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::DesktopOverlay(overlay) => {
                                    if desktop_overlay_session {
                                        if let Some(desktop) = &self.desktop {
                                            let prev_source = desktop.overlay().source_id;
                                            let applied = desktop.set_overlay_sequenced(
                                                overlay.sequence,
                                                crate::desktop::DesktopOverlayState {
                                                    visible: overlay.visible,
                                                    source_id: overlay.source_id,
                                                    position: overlay.position,
                                                    orientation: overlay.orientation,
                                                    size: overlay.size,
                                                },
                                            );
                                            if applied
                                                && overlay.visible
                                                && overlay.source_id != 0
                                                && overlay.source_id != prev_source
                                            {
                                                let _ = desktop.request(overlay.source_id);
                                            }
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::ClipCommand(command) => match &streamers_link {
                                    Some(link) => {
                                        let result = match command.action {
                                            snail_protocol::ClipAction::Save => {
                                                link.clips().request_save(command.sequence.get())
                                            }
                                            snail_protocol::ClipAction::Status => {
                                                snail_protocol::ClipResult::Report
                                            }
                                        };
                                        streamers_replies
                                            .push(link.status(command.sequence.get(), result));
                                    }
                                    None => {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                },
                                Message::DesktopLayerStatus(status) => {
                                    if overlay_ex_session {
                                        if status.state
                                            == snail_protocol::DesktopLayerState::UnavailableFallback
                                        {
                                            if let Some(desktop) = &self.desktop {
                                                eprintln!(
                                                    "snail-server: desktop layer fallback to PC compositing (stream_id={})",
                                                    status.stream_id
                                                );
                                                desktop.disable_layer_for_session();
                                            }
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::MediaCommand(cmd) => {
                                    if overlay_ex_session {
                                        if cmd.action
                                            == snail_protocol::MediaAction::ShareNowPlaying
                                        {
                                            if let Some(telemetry) = &self.host_telemetry {
                                                let snap = telemetry.snapshot();
                                                if snap.media_title.is_empty() {
                                                    eprintln!(
                                                        "snail-server: ShareNowPlaying ignored (no active MPRIS track title)"
                                                    );
                                                } else {
                                                    let msg_text = if snap.media_artist.is_empty() {
                                                        format!("Now playing: {}", snap.media_title)
                                                    } else {
                                                        format!(
                                                            "Now playing: {} - {}",
                                                            snap.media_title, snap.media_artist
                                                        )
                                                    };
                                                    let text = crate::host_telemetry::truncate_utf8(
                                                        &msg_text,
                                                        snail_protocol::MAX_CHATBOX_BYTES,
                                                    );
                                                    let sender =
                                                        self.osc_chatbox.as_deref().or_else(|| {
                                                            lazy_osc
                                                                .get_or_init(|| {
                                                                    crate::osc_chatbox::OscChatboxSender::default_vrchat().ok()
                                                                })
                                                                .as_ref()
                                                        });
                                                    match sender {
                                                        Some(osc) => {
                                                            let pkt = snail_protocol::ChatboxText {
                                                                sequence: cmd.sequence,
                                                                flags: snail_protocol::CHATBOX_FLAG_SEND_IMMEDIATELY
                                                                    | snail_protocol::CHATBOX_FLAG_PLAY_SFX
                                                                    | snail_protocol::CHATBOX_FLAG_TYPING_OFF,
                                                                text: &text,
                                                            };
                                                            match osc.send_chatbox(&pkt) {
                                                                Ok(bytes) => eprintln!(
                                                                    "snail-server: OSC share now playing -> {} ({bytes} bytes): {text}",
                                                                    osc.target()
                                                                ),
                                                                Err(err) => eprintln!(
                                                                    "snail-server: OSC share now playing to {} failed: {err}",
                                                                    osc.target()
                                                                ),
                                                            }
                                                        }
                                                        None => eprintln!(
                                                            "snail-server: OSC share now playing skipped (no UDP sender)"
                                                        ),
                                                    }
                                                }
                                            } else {
                                                eprintln!(
                                                    "snail-server: ShareNowPlaying ignored (host telemetry disabled)"
                                                );
                                            }
                                        } else if let Some(telemetry) = &self.host_telemetry {
                                            telemetry.dispatch_media_command(cmd);
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::ChatboxText(chatbox) => {
                                    if overlay_ex_session {
                                        let sender = self.osc_chatbox.as_deref().or_else(|| {
                                            lazy_osc
                                                .get_or_init(|| {
                                                    crate::osc_chatbox::OscChatboxSender::default_vrchat()
                                                        .ok()
                                                })
                                                .as_ref()
                                        });
                                        match sender {
                                            Some(osc) => match osc.send_chatbox(&chatbox) {
                                                Ok(bytes) => eprintln!(
                                                    "snail-server: OSC chatbox -> {} ({bytes} bytes, flags={:#x}): {:?}",
                                                    osc.target(),
                                                    chatbox.flags,
                                                    chatbox.text
                                                ),
                                                Err(err) => eprintln!(
                                                    "snail-server: OSC chatbox to {} failed: {err}",
                                                    osc.target()
                                                ),
                                            },
                                            None => eprintln!(
                                                "snail-server: OSC chatbox skipped (no UDP sender)"
                                            ),
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::KeyEvent(event) => {
                                    let input_active = self
                                        .desktop
                                        .as_ref()
                                        .is_some_and(|desktop| desktop.pointer_active());
                                    if let Some(workspace) =
                                        snail_protocol::workspace_from_select_code(event.key)
                                    {
                                        // The headset's workspace dock; needs no keyboard.
                                        if event.pressed && input_active {
                                            crate::workspaces::switch_to(workspace);
                                        }
                                    } else if keyboard_session {
                                        if let Some(layout) =
                                            snail_protocol::HostKeyboardLayout::from_select_code(
                                                event.key,
                                            )
                                        {
                                            if event.pressed && virtual_keyboard.open() {
                                                crate::keyboard_layout::apply(layout);
                                            }
                                        } else if input_active || !event.pressed {
                                            let _ = virtual_keyboard.key(event.key, event.pressed);
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::HeadsetOptics(update) => {
                                    if let Some(ctrl) = &dynamic_ctrl {
                                        ctrl.set_headset_optics(update.optics);
                                        eprintln!(
                                            "snail-server: headset optics ipd={:.2}mm left_fov=[{:.4},{:.4},{:.4},{:.4}] right_fov=[{:.4},{:.4},{:.4},{:.4}]",
                                            update.optics.ipd_meters * 1000.0,
                                            update.optics.left_fov_rad[0],
                                            update.optics.left_fov_rad[1],
                                            update.optics.left_fov_rad[2],
                                            update.optics.left_fov_rad[3],
                                            update.optics.right_fov_rad[0],
                                            update.optics.right_fov_rad[1],
                                            update.optics.right_fov_rad[2],
                                            update.optics.right_fov_rad[3],
                                        );
                                    }
                                }
                                Message::StreamReady(ready)
                                    if dynamic_ctrl
                                        .as_ref()
                                        .is_some_and(|ctrl| ctrl.confirm_stream_ready(ready)) =>
                                {
                                    active_stream_id = ready.stream_id;
                                    active_config_revision = ready.config_revision;
                                    if let Some(ctrl) = &dynamic_ctrl {
                                        active_codec = ctrl.active_config().codec;
                                    }
                                    if pending_live_frame.as_ref().is_some_and(|frame| {
                                        frame.metadata.config_revision != ready.config_revision
                                            || Some(frame.codec)
                                                != expected_video_codec(active_codec)
                                    }) {
                                        pending_live_frame = None;
                                    }
                                    last_idr_sent = None;
                                    last_live_frame_id = None;
                                    if let Some(ref run) = *live {
                                        run.mailbox.request_idr();
                                    }
                                }
                                Message::KeyframeRequest(request)
                                    if layer_session
                                        && self.desktop.as_ref().is_some_and(|desktop| {
                                            desktop.layer().is_some_and(|layer| {
                                                layer.stream_id == request.stream_id
                                            })
                                        }) =>
                                {
                                    layer_keyframe_requests =
                                        layer_keyframe_requests.saturating_add(1);
                                    crate::open_trace::mark("keyframe_request", 4);
                                    if let Some(desktop) = &self.desktop {
                                        desktop.layer_frames().request_idr();
                                    }
                                }
                                Message::KeyframeRequest(request)
                                    if request.stream_id == active_stream_id
                                        && request.last_good_frame < next_frame_id
                                        && last_keyframe_request_sequence
                                            != Some(request.sequence) =>
                                {
                                    last_keyframe_request_sequence = Some(request.sequence);
                                    keyframe_requests_received =
                                        keyframe_requests_received.saturating_add(1);
                                    if let Some(ref run) = *live {
                                        if idr_already_in_flight(
                                            last_idr_sent,
                                            request.last_good_frame,
                                        ) {
                                            keyframe_requests_suppressed_in_flight =
                                                keyframe_requests_suppressed_in_flight
                                                    .saturating_add(1);
                                        } else {
                                            run.mailbox.request_idr();
                                            record_keyframe_request(
                                                self.config.impairment,
                                                &mut force_keyframe,
                                                &mut deferred_recovery_frames_remaining,
                                                recovery_keyframes_sent,
                                            );
                                        }
                                    } else {
                                        record_keyframe_request(
                                            self.config.impairment,
                                            &mut force_keyframe,
                                            &mut deferred_recovery_frames_remaining,
                                            recovery_keyframes_sent,
                                        );
                                    }
                                }
                                _ => {
                                    invalid_control_frames =
                                        invalid_control_frames.saturating_add(1);
                                }
                            }
                        }
                        Ok(envelope) => {
                            invalid_control_frames = invalid_control_frames.saturating_add(1);
                            if invalid_control_frames <= 5 {
                                eprintln!(
                                    "snail-server: ignoring control frame with mismatched version/session (v{}.{}, session={})",
                                    envelope.version.major,
                                    envelope.version.minor,
                                    envelope.session_id.get()
                                );
                            }
                        }
                        Err(err) => {
                            invalid_control_frames = invalid_control_frames.saturating_add(1);
                            if invalid_control_frames <= 5 {
                                eprintln!("snail-server: ignoring malformed control frame: {err}");
                            }
                        }
                    },
                    Ok(ControlReceiveOutcome::WouldBlock) => {}
                    // A broken or malformed stream ends this session only.
                    Err(err) => {
                        eprintln!("snail-server: control closed while receiving: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if let Some(request) = settings_request {
                    if let Err(err) =
                        self.submit_settings(&mut session, request, &mut next_control_sequence)
                    {
                        eprintln!("snail-server: control closed answering SettingsUpdate: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if let Some(link) = &streamers_link {
                    let revision = link.revision();
                    for (sequence, result) in link.clips().take_results() {
                        streamers_replies.push(link.status(sequence, result));
                    }
                    let due = streamers_sent.is_none_or(|(sent_revision, at)| {
                        sent_revision != revision && at.elapsed() >= STREAMERS_STATUS_PERIOD
                    });
                    if due && streamers_replies.is_empty() {
                        streamers_replies.push(link.status(0, snail_protocol::ClipResult::Report));
                    }
                    if !streamers_replies.is_empty() {
                        streamers_sent = Some((revision, Instant::now()));
                    }
                    let mut control_failed = false;
                    for status in streamers_replies.drain(..) {
                        if let Err(err) = send_control(
                            &mut session.control,
                            Envelope {
                                version,
                                session_id: session.session_id,
                                message: Message::StreamersStatus(status),
                            },
                            self.config.handshake_timeout,
                            self.config.poll_interval,
                        ) {
                            eprintln!(
                                "snail-server: control closed sending StreamersStatus: {err}"
                            );
                            control_failed = true;
                            break;
                        }
                    }
                    if control_failed {
                        break SessionEndReason::ControlClosed;
                    }
                }
                if overlay_ex_session && last_telemetry_at.elapsed() >= Duration::from_secs(1) {
                    let elapsed_secs = last_telemetry_at.elapsed().as_secs_f64().max(0.05);
                    let delta_frames = frames_sent_complete.saturating_sub(last_telemetry_frames);
                    let delta_bytes = video_bytes_sent.saturating_sub(last_telemetry_bytes);
                    let host_fps_tenths = ((delta_frames as f64 / elapsed_secs) * 10.0)
                        .round()
                        .clamp(0.0, f64::from(u16::MAX))
                        as u16;
                    last_telemetry_at = Instant::now();
                    last_telemetry_frames = frames_sent_complete;
                    last_telemetry_bytes = video_bytes_sent;
                    let snap = self
                        .host_telemetry
                        .as_ref()
                        .map_or_else(Default::default, |h| h.snapshot());
                    let (render_ms_tenths, encode_ms_tenths, effective_bitrate_kbps) =
                        if version.minor >= snail_protocol::PERF_TELEMETRY_MINOR {
                            let ms_to_tenths = |ms: Option<f32>| {
                                ms.filter(|v| v.is_finite() && *v >= 0.0).map(|v| {
                                    (v * 10.0).round().clamp(0.0, f32::from(u16::MAX - 1)) as u16
                                })
                            };
                            let stages = live
                                .as_ref()
                                .and_then(|run| run.latency.as_ref())
                                .and_then(|lat| {
                                    lat.try_lock()
                                        .ok()
                                        .map(|g| g.snapshot().stage_latencies_ms())
                                });
                            let kbps = (delta_bytes > 0).then(|| {
                                ((delta_bytes as f64 * 8.0 / elapsed_secs) / 1000.0)
                                    .round()
                                    .clamp(0.0, (u32::MAX - 1) as f64)
                                    as u32
                            });
                            (
                                stages.and_then(|s| ms_to_tenths(s.render_ms)),
                                stages.and_then(|s| ms_to_tenths(s.encode_ms)),
                                kbps,
                            )
                        } else {
                            (None, None, None)
                        };
                    next_control_sequence = next_control_sequence.saturating_add(1);
                    if let Err(err) = send_control(
                        &mut session.control,
                        Envelope {
                            version,
                            session_id: session.session_id,
                            message: Message::HostTelemetry(snail_protocol::HostTelemetry {
                                sequence: Sequence::new(next_control_sequence),
                                cpu_percent: snap.cpu_percent,
                                gpu_percent: snap.gpu_percent,
                                vram_used_mb: snap.vram_used_mb,
                                vram_total_mb: snap.vram_total_mb,
                                host_fps_tenths,
                                media_flags: snap.media_flags,
                                media_volume_pct: snap.media_volume_pct,
                                tracker_count: snap.tracker_count,
                                media_title: &snap.media_title,
                                media_artist: &snap.media_artist,
                                media_app: &snap.media_app,
                                render_ms_tenths,
                                encode_ms_tenths,
                                effective_bitrate_kbps,
                            }),
                        },
                        self.config.handshake_timeout,
                        self.config.poll_interval,
                    ) {
                        eprintln!("snail-server: control closed sending HostTelemetry: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if overlay_ex_session {
                    if let Some(notif_svc) = &self.notifications {
                        let mut control_failed = false;
                        for _ in 0..4 {
                            let Some(notif) = notif_svc.pop_pending() else {
                                break;
                            };
                            next_control_sequence = next_control_sequence.saturating_add(1);
                            if let Err(err) = send_control(
                                &mut session.control,
                                Envelope {
                                    version,
                                    session_id: session.session_id,
                                    message: Message::VrNotification(
                                        snail_protocol::VrNotification {
                                            sequence: Sequence::new(next_control_sequence),
                                            id: notif.id,
                                            timeout_ms: notif.timeout_ms,
                                            urgency: notif.urgency,
                                            app_name: &notif.app_name,
                                            title: &notif.title,
                                            body: &notif.body,
                                        },
                                    ),
                                },
                                self.config.handshake_timeout,
                                self.config.poll_interval,
                            ) {
                                eprintln!(
                                    "snail-server: control closed sending VrNotification: {err}"
                                );
                                control_failed = true;
                                break;
                            }
                        }
                        if control_failed {
                            break SessionEndReason::ControlClosed;
                        }
                    }
                }
                if let Some(command) = body_command {
                    self.answer_body_command(&mut session, command)?;
                }
                if let Some(command) = tracking_command {
                    self.answer_tracking_command(&mut session, command)?;
                }

                let now = self.clock.now()?;
                session.receiver.tick(now)?;
                for _ in 0..MAX_DATAGRAMS_PER_TICK {
                    let ReceiveOutcome::Received { bytes, peer } =
                        self.udp.try_receive_from(&mut receive_buffer)?
                    else {
                        break;
                    };
                    let received_at = self.clock.now()?;
                    let outcome = match session.receiver.receive_datagram(
                        peer,
                        &receive_buffer[..bytes],
                        received_at,
                    ) {
                        Ok(outcome) => outcome,
                        Err(_) => {
                            session.receiver.record_invalid_datagram();
                            self.udp.record_invalid();
                            continue;
                        }
                    };
                    if let Some(channel) = outcome.channel() {
                        self.udp.record_received(channel, bytes);
                        last_valid_peer_activity = Instant::now();
                    } else {
                        self.udp.record_invalid();
                    }

                    match outcome {
                        DatagramOutcome::Accepted(Channel::Tracking)
                            if self.config.source != VideoSourceProfile::PcvrAvcSbs
                                && frames_attempted < u64::from(self.config.frame_count) =>
                        {
                            if self.config.source.is_avc()
                                && last_avc_send.is_some_and(|sent| {
                                    sent.elapsed() < Duration::from_nanos(33_333_334)
                                })
                            {
                                avc_tracking_pacing_skips =
                                    avc_tracking_pacing_skips.saturating_add(1);
                                continue;
                            }
                            let latest = session
                                .receiver
                                .latest()
                                .expect("accepted tracking retains latest state");
                            if self.config.source.is_avc() {
                                let admission = avc_tracking_admission(
                                    latest,
                                    self.clock.now()?,
                                    self.config.min_avc_send_lead_ms,
                                );
                                if let Some(lead) = admission.conservative_lead_ns() {
                                    record_avc_lead_bucket(
                                        &mut avc_conservative_lead_buckets,
                                        lead,
                                    );
                                }
                                match admission {
                                    AvcTrackingAdmission::Ready(_) => {}
                                    AvcTrackingAdmission::NoMapping => {
                                        avc_tracking_without_mapping_skips =
                                            avc_tracking_without_mapping_skips.saturating_add(1);
                                        continue;
                                    }
                                    AvcTrackingAdmission::InsufficientLead(_)
                                    | AvcTrackingAdmission::InvalidAge => {
                                        avc_tracking_short_lead_skips =
                                            avc_tracking_short_lead_skips.saturating_add(1);
                                        continue;
                                    }
                                }
                            }
                            if self.config.impairment == SyntheticImpairment::RecoveryRetry
                                && force_keyframe
                                && recovery_keyframes_sent == 0
                            {
                                std::thread::sleep(Duration::from_millis(30));
                            }
                            if self.config.impairment == SyntheticImpairment::AvcLateFrame
                                && next_frame_id.get() == 5
                            {
                                std::thread::sleep(Duration::from_millis(30));
                                avc_delayed_frames = avc_delayed_frames.saturating_add(1);
                            }
                            let request_idr_now =
                                force_keyframe && deferred_recovery_frames_remaining == 0;
                            if self.config.source == VideoSourceProfile::AvcDependent
                                && request_idr_now
                            {
                                next_avc_unit_index = 0;
                            }
                            let avc_unit_index = recovery_retry_unit_index(
                                self.config.impairment,
                                force_keyframe,
                                deferred_recovery_frames_remaining,
                                next_avc_unit_index,
                            );
                            let send = self.send_synthetic_frame(
                                peer,
                                session.session_id,
                                next_frame_id,
                                next_video_sequence,
                                latest.packet,
                                frames_attempted + 1 == u64::from(self.config.frame_count),
                                request_idr_now,
                                avc_unit_index,
                            )?;
                            if force_keyframe && deferred_recovery_frames_remaining > 0 {
                                deferred_recovery_frames_remaining -= 1;
                            }
                            if send.recovery_keyframe_sent {
                                recovery_keyframes_sent = recovery_keyframes_sent.saturating_add(1);
                                force_keyframe = false;
                            }
                            frames_attempted = frames_attempted.saturating_add(1);
                            if self.config.source.is_avc() {
                                last_avc_send = Some(Instant::now());
                                next_avc_unit_index =
                                    (next_avc_unit_index + 1) % self.config.source.avc_unit_count();
                            }
                            video_packets_sent =
                                video_packets_sent.saturating_add(send.packets_sent);
                            video_packet_would_block =
                                video_packet_would_block.saturating_add(send.packets_would_block);
                            intentionally_omitted_video_packets =
                                intentionally_omitted_video_packets
                                    .saturating_add(send.packets_omitted);
                            duplicate_video_packets_sent = duplicate_video_packets_sent
                                .saturating_add(send.duplicate_packets_sent);
                            reordered_video_packets_sent = reordered_video_packets_sent
                                .saturating_add(send.reordered_packets_sent);
                            if send.packets_would_block == 0 && send.packets_omitted == 0 {
                                frames_sent_complete = frames_sent_complete.saturating_add(1);
                                first_frame_id.get_or_insert(next_frame_id.get());
                                last_frame_id = Some(next_frame_id.get());
                            }
                            next_video_sequence = send.next_sequence;
                            next_frame_id = next_frame_id
                                .checked_next()
                                .ok_or(ServerError::FrameIdExhausted)?;
                        }
                        DatagramOutcome::Accepted(Channel::Telemetry) => {
                            if let Some(fb) = session.receiver.latest_video_feedback() {
                                fec_policy.observe(fb);
                                if let Some(live_run) = live.as_ref() {
                                    if let Some(ref fb_slot) = live_run.link_feedback {
                                        if let Ok(mut guard) = fb_slot.try_lock() {
                                            *guard = Some((fb, self.keep_for_nack));
                                        }
                                    }
                                }
                            }
                            if let (Some(tel), Some(live_run)) =
                                (session.receiver.latest_client_telemetry(), live.as_ref())
                            {
                                if let Some(ref lat_hooks) = live_run.latency {
                                    if let Ok(mut lat) = lat_hooks.try_lock() {
                                        lat.update_remote_quest_telemetry(
                                            quantiles_to_summary(tel.reassembly),
                                            quantiles_to_summary(tel.decode),
                                            quantiles_to_summary(tel.ahb_convert),
                                            quantiles_to_summary(tel.pose_age_at_present),
                                            quantiles_to_summary(tel.source_mapped_to_present),
                                            quantiles_to_summary(tel.lan_source_to_receive),
                                            (tel.rtt_ns > 0).then_some(tel.rtt_ns),
                                            (tel.clock_uncertainty_ns > 0)
                                                .then_some(tel.clock_uncertainty_ns),
                                            Some(tel.presentation_late_drops),
                                        );
                                        lat.update_remote_headset_battery(
                                            tel.battery_percent,
                                            tel.battery_percent.map(|_| tel.battery_charging),
                                        );
                                    }
                                }
                            }
                        }
                        DatagramOutcome::Accepted(_) | DatagramOutcome::Rejected => {}
                        DatagramOutcome::DuplicateTracking => {
                            self.udp.record_duplicate(Channel::Tracking);
                        }
                        DatagramOutcome::ReorderedTracking => {
                            self.udp.record_reordered(Channel::Tracking);
                        }
                        DatagramOutcome::ClockResponse(directive) => {
                            let t3 = self.clock.now()?;
                            let response = session.receiver.clock_response(directive, t3)?;
                            let send = send_realtime(
                                &mut self.udp,
                                peer,
                                version,
                                session.session_id,
                                Channel::ClockSync,
                                response.sequence,
                                Message::ClockSyncResponse(response),
                                t3,
                            )?;
                            match send {
                                SendOutcome::Sent { .. } => {
                                    session.receiver.record_clock_response_sent(response);
                                }
                                SendOutcome::WouldBlock => {
                                    session.receiver.record_clock_response_would_block();
                                }
                                SendOutcome::DroppedExpired => {
                                    unreachable!("clock response has no deadline")
                                }
                            }
                        }
                    }
                }

                if desktop_overlay_session {
                    if let Some(overlay) = session.receiver.take_desktop_overlay() {
                        if let Some(desktop) = &self.desktop {
                            let prev_source = desktop.overlay().source_id;
                            let applied = desktop.set_overlay_sequenced(
                                overlay.sequence,
                                crate::desktop::DesktopOverlayState {
                                    visible: overlay.visible,
                                    source_id: overlay.source_id,
                                    position: overlay.position,
                                    orientation: overlay.orientation,
                                    size: overlay.size,
                                },
                            );
                            if applied
                                && overlay.visible
                                && overlay.source_id != 0
                                && overlay.source_id != prev_source
                            {
                                let _ = desktop.request(overlay.source_id);
                            }
                        }
                    }
                }

                if pointer_session || keyboard_session {
                    let pointer_active = self
                        .desktop
                        .as_ref()
                        .is_some_and(|desktop| desktop.pointer_active());
                    if pointer_session {
                        apply_pointer_tick(
                            &mut virtual_pointer,
                            pointer_active,
                            session.receiver.take_pointer_motion(),
                            tick_pointer_button.take(),
                            tick_pointer_scroll.take(),
                            self.desktop.as_deref(),
                        );
                    }
                    if !pointer_active && keyboard_session {
                        virtual_keyboard.release_all();
                    }
                }

                #[cfg(target_os = "linux")]
                if let Some(audio_rt) = &self.audio {
                    if mic_negotiated {
                        for frame in session.receiver.drain_uplink_mic_frames() {
                            let pkt = snail_protocol::AudioPacket {
                                sequence: frame.sequence,
                                stream_id: frame.stream_id,
                                direction: snail_protocol::AudioDirection::UplinkMic,
                                codec: snail_protocol::AudioCodecId::PcmS16Le,
                                channels: frame.channels,
                                sample_rate_hz: snail_protocol::DEFAULT_AUDIO_SAMPLE_RATE_HZ,
                                frame_samples: frame.frame_samples,
                                payload: frame.payload(),
                            };
                            audio_rt.push_uplink_mic_packet(&pkt);
                        }
                    } else {
                        let _ = session.receiver.drain_uplink_mic_frames();
                    }
                    if audio_negotiated {
                        if let Some(peer) = session.receiver.realtime_peer() {
                            for _ in 0..8 {
                                let Some(pcm_frame) = audio_rt.try_pop_downlink_frame() else {
                                    break;
                                };
                                let audio_pkt = snail_protocol::AudioPacket {
                                    sequence: next_downlink_audio_sequence,
                                    stream_id: active_stream_id,
                                    direction: snail_protocol::AudioDirection::Downlink,
                                    codec: snail_protocol::AudioCodecId::PcmS16Le,
                                    channels: snail_audio::DOWNLINK_CHANNELS,
                                    sample_rate_hz: snail_protocol::DEFAULT_AUDIO_SAMPLE_RATE_HZ,
                                    frame_samples: snail_protocol::DEFAULT_AUDIO_FRAME_SAMPLES,
                                    payload: &pcm_frame,
                                };
                                let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                                if let Ok(len) = encode_message(
                                    &Envelope {
                                        version,
                                        session_id: session.session_id,
                                        message: Message::AudioPacket(audio_pkt),
                                    },
                                    &mut bytes,
                                ) {
                                    let _ = self.udp.try_send_to(
                                        RealtimePacket {
                                            channel: Channel::Telemetry,
                                            session_id: session.session_id,
                                            sequence: next_downlink_audio_sequence.get(),
                                            frame_id: None,
                                            deadline: None,
                                            bytes: &bytes[..len],
                                        },
                                        peer,
                                        now,
                                    );
                                    next_downlink_audio_sequence =
                                        next_downlink_audio_sequence.next();
                                }
                            }
                        }
                    }
                }

                while let Some(nack) = session.receiver.take_video_nack() {
                    if let Some(peer) = session.receiver.realtime_peer() {
                        self.resend_for_nack(peer, session.session_id, &nack)?;
                    }
                }

                if let Some(run) = live.as_mut() {
                    let latest_tracking = session.receiver.latest();
                    match &mut run.sink {
                        LiveSink::Basic(sink) => {
                            run.bridge.poll(session.session_id, latest_tracking, *sink);
                        }
                        LiveSink::Dynamic(sink) => {
                            if let Some(hands) = session.receiver.take_hand_tracking() {
                                sink.publish_hand_tracking(hands);
                            }
                            run.bridge
                                .poll_live(session.session_id, latest_tracking, *sink);
                            // After the head sample of the same frame.
                            if let Some(joints) = session.receiver.take_body_joints() {
                                sink.publish_body_joints(&joints);
                            }
                            if let Some(peer) = session.receiver.realtime_peer() {
                                for cmd in sink.drain_pending_haptics() {
                                    let duration_ns = if cmd.duration_s.is_finite()
                                        && cmd.duration_s > 0.0
                                    {
                                        (f64::from(cmd.duration_s).min(2.0) * 1_000_000_000.0)
                                            .round() as u64
                                    } else {
                                        0
                                    };
                                    let controller_id = if cmd.controller == 0 {
                                        ControllerId::LEFT
                                    } else {
                                        ControllerId::RIGHT
                                    };
                                    let haptic = HapticFeedback {
                                        sequence: next_haptic_sequence,
                                        controller_id,
                                        duration_ns,
                                        frequency_hz: if cmd.frequency_hz.is_finite()
                                            && cmd.frequency_hz >= 0.0
                                        {
                                            cmd.frequency_hz
                                        } else {
                                            0.0
                                        },
                                        amplitude: if cmd.amplitude.is_finite() {
                                            cmd.amplitude.clamp(0.0, 1.0)
                                        } else {
                                            0.0
                                        },
                                    };
                                    let mut bytes = [0_u8; HEADER_LEN + MAX_CONTROL_PAYLOAD_BYTES];
                                    if let Ok(len) = encode_message(
                                        &Envelope {
                                            version,
                                            session_id: session.session_id,
                                            message: Message::HapticFeedback(haptic),
                                        },
                                        &mut bytes,
                                    ) {
                                        let _ = self.udp.try_send_to(
                                            RealtimePacket {
                                                channel: Channel::Telemetry,
                                                session_id: session.session_id,
                                                sequence: next_haptic_sequence.get(),
                                                frame_id: None,
                                                deadline: None,
                                                bytes: &bytes[..len],
                                            },
                                            peer,
                                            now,
                                        );
                                        next_haptic_sequence = next_haptic_sequence.next();
                                    }
                                }
                            }
                        }
                    }
                    if frames_attempted < u64::from(self.config.frame_count) {
                        if let Some(frame) =
                            pending_live_frame.take().or_else(|| run.mailbox.try_take())
                        {
                            let latest = session.receiver.latest();
                            let generation =
                                latest.and_then(|v| v.packet.reference_space_generation);
                            let admission_time = self.clock.now()?;
                            live_timings.observe(
                                &frame,
                                admission_time,
                                self.config.min_avc_send_lead_ms,
                            );
                            let policy = if self.config.source == VideoSourceProfile::PcvrAvcSbs {
                                crate::live_video::live_pcvr_policy()
                            } else {
                                snail_runtime::CalibrationPolicy::default()
                            };
                            match crate::live_video::admit_with_expected_codec(
                                &frame,
                                session.session_id,
                                generation,
                                active_config_revision,
                                last_live_frame_id,
                                admission_time,
                                self.config.min_avc_send_lead_ms,
                                expected_video_codec(active_codec),
                                policy,
                            ) {
                                Ok(deadline) => {
                                    // Preserve source IDs, including gaps; never manufacture replay IDs.
                                    last_live_frame_id = Some(frame.metadata.frame_id);
                                    next_frame_id = frame
                                        .metadata
                                        .frame_id
                                        .checked_next()
                                        .ok_or(ServerError::FrameIdExhausted)?;
                                    if let Some(peer) = session.receiver.realtime_peer() {
                                        let tx_started = Instant::now();
                                        let use_compact_fec = session
                                            .receiver
                                            .negotiated_features()
                                            .contains(CapabilityFlags::COMPACT_VIDEO_FEC);
                                        // RFC-0006: parity only for v0.6+ peers that negotiated
                                        // interleaved groups; v0.5 peers get data shards only.
                                        let fec_ratio_permille = interleaved_fec_negotiated(
                                            version,
                                            session.receiver.negotiated_features(),
                                        )
                                        .then(|| fec_policy.ratio_permille())
                                        .filter(|_| !self.wired_session);
                                        let outcome = if use_compact_fec {
                                            self.send_live_frame_compact(
                                                peer,
                                                session.session_id,
                                                active_stream_id,
                                                &frame,
                                                next_video_sequence,
                                                deadline,
                                                fec_ratio_permille,
                                                &run.mailbox,
                                            )?
                                        } else {
                                            self.send_live_frame(
                                                peer,
                                                session.session_id,
                                                active_stream_id,
                                                &frame,
                                                next_video_sequence,
                                                deadline,
                                                &run.mailbox,
                                            )?
                                        };
                                        if let Some(ref lat_hooks) = run.latency {
                                            if let Ok(mut lat) = lat_hooks.try_lock() {
                                                lat.observe_udp_tx_burst(
                                                    i64::try_from(tx_started.elapsed().as_nanos())
                                                        .unwrap_or(i64::MAX),
                                                );
                                            }
                                        }
                                        frames_attempted += 1;
                                        video_packets_sent += outcome.sent;
                                        video_packet_would_block += outcome.abandoned;
                                        video_send_would_block_retries +=
                                            outcome.would_block_retries;
                                        video_pacing_sleeps += outcome.pacing_sleeps;
                                        live_video.expired_packets += outcome.expired;
                                        live_video.revoked_packets += outcome.revoked;
                                        next_video_sequence = outcome.next_sequence;
                                        last_avc_send = Some(Instant::now());
                                        if outcome.abandoned == 0
                                            && outcome.expired == 0
                                            && outcome.revoked == 0
                                        {
                                            frames_sent_complete += 1;
                                            video_bytes_sent = video_bytes_sent
                                                .saturating_add(frame.bytes.len() as u64);
                                            first_frame_id
                                                .get_or_insert(frame.metadata.frame_id.get());
                                            last_frame_id = Some(frame.metadata.frame_id.get());
                                            if frame.metadata.flags.contains(FrameFlags::KEYFRAME) {
                                                last_idr_sent =
                                                    Some((frame.metadata.frame_id, Instant::now()));
                                            }
                                            if force_keyframe {
                                                recovery_keyframes_sent += 1;
                                                force_keyframe = false;
                                            }
                                        } else {
                                            run.mailbox.request_idr();
                                        }
                                    } else {
                                        run.mailbox.request_idr();
                                    }
                                }
                                Err(crate::live_video::AdmissionError::Invalid) => {
                                    live_video.invalid_drops += 1;
                                    run.mailbox.request_idr();
                                }
                                Err(crate::live_video::AdmissionError::SourceChanged) => {
                                    live_video.source_changed_drops += 1;
                                    run.mailbox.request_idr();
                                }
                                Err(crate::live_video::AdmissionError::Late) => {
                                    live_video.late_drops += 1;
                                    run.mailbox.request_idr();
                                }
                            }
                        }
                    }
                    // Native desktop layer (v0.10): its frames go out after
                    // the eye frame, as compact shards of the layer stream.
                    if let (true, Some(desktop)) = (layer_session, self.desktop.clone()) {
                        if let Some(frame) = desktop.layer_frames().take() {
                            let current = desktop.layer().is_some_and(|layer| {
                                layer.stream_id == frame.stream_id
                                    && layer.config_revision == frame.metadata.config_revision
                            });
                            if let (true, Some(peer)) = (current, session.receiver.realtime_peer())
                            {
                                let now = self.clock.now()?;
                                let deadline = TimestampNs::new(
                                    now.domain(),
                                    now.as_nanos().saturating_add(LAYER_SEND_DEADLINE_NS),
                                );
                                let fec_ratio_permille = interleaved_fec_negotiated(
                                    version,
                                    session.receiver.negotiated_features(),
                                )
                                .then(|| fec_policy.ratio_permille())
                                .filter(|_| !self.wired_session);
                                let stream_id = frame.stream_id;
                                let outcome = self.send_compact_frame(
                                    peer,
                                    session.session_id,
                                    stream_id,
                                    &frame.metadata,
                                    &frame.bytes,
                                    next_layer_sequence,
                                    deadline,
                                    fec_ratio_permille,
                                    false,
                                    &|| {
                                        desktop
                                            .layer()
                                            .is_some_and(|layer| layer.stream_id == stream_id)
                                    },
                                )?;
                                next_layer_sequence = outcome.next_sequence;
                                if outcome.abandoned + outcome.expired + outcome.revoked > 0 {
                                    desktop.layer_frames().request_idr();
                                } else {
                                    crate::open_trace::mark("layer_sent", 3);
                                    layer_frames_sent = layer_frames_sent.saturating_add(1);
                                }
                            }
                        }
                    }
                    if let Some(telemetry) = session.receiver.take_ssw_telemetry() {
                        ssw.telemetry_received += 1;
                        run.mailbox.set_ssw_telemetry(telemetry);
                    }
                    // RFC-0007: fields go out after their frame's video, and
                    // only to a session that negotiated SSW_V1.
                    if let Some(field) = run.mailbox.try_take_motion() {
                        if !ssw.negotiated {
                            // Unreachable: the frame thread only estimates
                            // for negotiated peers. Drop it anyway.
                        } else if field.config_revision != active_config_revision {
                            ssw.fields_stale += 1;
                        } else if let Some(peer) = session.receiver.realtime_peer() {
                            self.send_motion_field(
                                peer,
                                version,
                                session.session_id,
                                &field,
                                &mut next_motion_sequence,
                                &mut ssw,
                            )?;
                        }
                    }
                }

                // Reliable control and UDP have no cross-channel arrival order.
                // A finite replay grace lets the sink observe final datagrams;
                // it is not an acknowledgement or a delivery guarantee.
                let terminal_grace_elapsed = !self.config.source.is_avc()
                    || last_avc_send
                        .is_some_and(|sent| sent.elapsed() >= Duration::from_millis(100));
                if frames_attempted == u64::from(self.config.frame_count)
                    && !stop_sent
                    && terminal_grace_elapsed
                {
                    if let Err(err) = send_stream_stop_once(
                        &mut session.control,
                        version,
                        session.session_id,
                        active_stream_id,
                        &mut next_control_sequence,
                        &mut stop_sent,
                        self.config.handshake_timeout,
                        self.config.poll_interval,
                    ) {
                        eprintln!("snail-server: control closed sending StreamStop: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }

                if self.wired_session && self.udp.wired_failed() {
                    break SessionEndReason::WiredLinkLost;
                }
                if last_valid_peer_activity.elapsed() >= self.config.peer_timeout {
                    let _ = send_stream_stop_once(
                        &mut session.control,
                        version,
                        session.session_id,
                        active_stream_id,
                        &mut next_control_sequence,
                        &mut stop_sent,
                        self.config.handshake_timeout,
                        self.config.poll_interval,
                    );
                    let _ = send_disconnect_with_reason(
                        &mut session.control,
                        version,
                        session.session_id,
                        DisconnectReason::Timeout,
                    );
                    break SessionEndReason::PeerTimedOut;
                }
                if let Some(ref run) = *live {
                    if stream_ready
                        && frames_attempted < u64::from(self.config.frame_count)
                        && pending_live_frame.is_none()
                    {
                        pending_live_frame =
                            run.mailbox.wait_for_publish(Duration::from_micros(250));
                    } else if pending_live_frame.is_none() {
                        std::thread::sleep(self.config.poll_interval);
                    }
                } else {
                    std::thread::sleep(self.config.poll_interval);
                }
            }
        };

        if let Some(run) = live.as_ref() {
            run.mailbox.set_ssw_peer(false);
            if let Some(ref lat_hooks) = run.latency {
                if let Ok(mut lat) = lat_hooks.try_lock() {
                    lat.clear_remote_quest_telemetry();
                }
            }
        }
        eprintln!("snail-server: session ended: {end_reason:?}");

        // Backstop: peer disconnect or TCP close before frame budget still tries to flush
        // a StreamStop so Quest releases video leases before session shutdown.
        if stream_ready && !stop_sent {
            let _ = send_stream_stop_once(
                &mut session.control,
                version,
                session.session_id,
                active_stream_id,
                &mut next_control_sequence,
                &mut stop_sent,
                self.config.handshake_timeout,
                self.config.poll_interval,
            );
        }

        if self.keep_for_nack {
            eprintln!(
                "snail-server: fast NACK session summary: shards_resent={}",
                self.nack_resent
            );
        }
        if layer_session {
            eprintln!(
                "snail-server: desktop layer session summary: frames_sent={layer_frames_sent} keyframe_requests={layer_keyframe_requests} mailbox={:?}",
                self.desktop
                    .as_ref()
                    .map(|desktop| desktop.layer_frames().report())
            );
        }
        let now = self.clock.now()?;
        session.receiver.tick(now)?;
        live_timings.finish(&mut live_video);
        Ok(SyntheticSessionReport {
            client_name: session.client_name,
            control_peer: session.control_peer,
            stream_ready,
            invalid_control_frames,
            frames_attempted,
            frames_sent_complete,
            video_packets_sent,
            video_packet_would_block,
            video_send_would_block_retries,
            video_pacing_sleeps,
            avc_tracking_without_mapping_skips,
            avc_tracking_short_lead_skips,
            avc_tracking_pacing_skips,
            avc_conservative_lead_buckets,
            avc_delayed_frames,
            intentionally_omitted_video_packets,
            duplicate_video_packets_sent,
            reordered_video_packets_sent,
            keyframe_requests_received,
            keyframe_requests_suppressed_in_flight,
            recovery_keyframes_sent,
            first_frame_id,
            last_frame_id,
            end_reason,
            receiver: session.receiver.report(now)?,
            live_video,
            ssw,
            runtime_bridge: live.as_ref().map(|run| run.bridge.report()),
        })
    }

    /// Sends every chunk of `field` (RFC-0007 §2.1). A full socket drops the
    /// rest of the field: the headset then repeats with ATW, as without SSW.
    fn send_motion_field(
        &mut self,
        peer: SocketAddr,
        version: ProtocolVersion,
        session_id: SessionId,
        field: &crate::ssw_send::LiveMotionField,
        next_sequence: &mut u32,
        report: &mut crate::ssw_send::SswSessionReport,
    ) -> Result<(), ServerError> {
        let mut datagram = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        for index in 0..field.chunk_count() {
            let len = encode_message(
                &Envelope {
                    version,
                    session_id,
                    message: Message::MotionFieldChunk(field.chunk(index)),
                },
                &mut datagram,
            )?;
            *next_sequence = next_sequence.wrapping_add(1);
            let outcome = self.udp.try_send_to(
                RealtimePacket {
                    channel: Channel::Telemetry,
                    session_id,
                    sequence: *next_sequence,
                    frame_id: Some(field.frame_id),
                    deadline: None,
                    bytes: &datagram[..len],
                },
                peer,
                self.clock.now()?,
            )?;
            match outcome {
                SendOutcome::Sent { .. } => report.chunks_sent += 1,
                SendOutcome::WouldBlock | SendOutcome::DroppedExpired => {
                    report.fields_would_block += 1;
                    return Ok(());
                }
            }
        }
        report.fields_sent += 1;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    /// The settings request in `message` if this session negotiated
    /// `SETTINGS_V1` and the server has a settings link.
    fn settings_request(
        &self,
        version: ProtocolVersion,
        features: CapabilityFlags,
        message: &Message<'_>,
    ) -> Option<SettingsRequest> {
        let permitted = snail_protocol::message_permitted(version, features, message);
        (self.settings.is_some() && permitted)
            .then(|| SettingsRequest::from_message(message))
            .flatten()
    }

    /// Hands `request` to the applier thread, or answers it at once when the
    /// queue is full.
    fn submit_settings(
        &self,
        session: &mut SyntheticHandshake,
        request: SettingsRequest,
        next_control_sequence: &mut u32,
    ) -> Result<(), ServerError> {
        let Some(settings) = &self.settings else {
            return Ok(());
        };
        if let Err(request) = settings.submit(session.session_id, request) {
            if let Some(reply) = request.unserved_reply() {
                self.send_settings_reply(session, &reply, next_control_sequence, false)?;
            }
        }
        Ok(())
    }

    /// Sends the PC's workspaces when they changed since `sent_revision`.
    fn send_workspace_list(
        &self,
        session: &mut SyntheticHandshake,
        sent_revision: &mut Option<u64>,
        next_control_sequence: &mut u32,
    ) -> Result<(), ServerError> {
        let (revision, list) = crate::workspaces::watch().snapshot();
        if *sent_revision == Some(revision) {
            return Ok(());
        }
        *sent_revision = Some(revision);
        let version = session.receiver.version();
        let sequence = Sequence::new(next_control_sequence.saturating_add(1));
        let message = Message::WorkspaceList(crate::workspaces::wire_list(sequence, &list));
        if !snail_protocol::message_permitted(
            version,
            session.receiver.negotiated_features(),
            &message,
        ) {
            return Ok(());
        }
        *next_control_sequence = sequence.get();
        send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
    }

    /// Sends the desktop source list when it changed since `sent_revision`.
    fn send_source_list(
        &self,
        session: &mut SyntheticHandshake,
        sent_revision: &mut u64,
        next_control_sequence: &mut u32,
    ) -> Result<(), ServerError> {
        let Some(listing) = self
            .desktop
            .as_ref()
            .and_then(|desktop| desktop.listing_since(*sent_revision))
        else {
            return Ok(());
        };
        *sent_revision = listing.revision;
        // The headset learns the active one from `StreamStart.content`.
        let sources: Vec<_> = listing.sources.iter().map(|source| source.wire()).collect();
        let version = session.receiver.version();
        let sequence = Sequence::new(next_control_sequence.saturating_add(1));
        let message = Message::SourceList(snail_protocol::SourceList {
            sequence,
            sources: snail_protocol::WireList::new(&sources),
        });
        if !snail_protocol::message_permitted(
            version,
            session.receiver.negotiated_features(),
            &message,
        ) {
            return Ok(());
        }
        *next_control_sequence = sequence.get();
        send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
    }

    /// Answers a `BodyCommand` right away: `Report` when it was queued (a
    /// later `BodyStatus` with the same sequence carries the outcome), `Off`
    /// or `Busy` when nothing will happen.
    fn answer_body_command(
        &self,
        session: &mut SyntheticHandshake,
        command: snail_protocol::BodyCommand,
    ) -> Result<(), ServerError> {
        use snail_protocol::{BodyRequest, BodyResult};
        let Some(body) = &self.body else {
            return Ok(());
        };
        let action = match command.request {
            BodyRequest::Calibrate => Some(crate::control::BodyAction::Calibrate),
            BodyRequest::RecenterFloor => Some(crate::control::BodyAction::RecenterFloor),
            BodyRequest::ResetFeet => Some(crate::control::BodyAction::ResetFeet),
            // The headset resets its own calibration: only report the state.
            BodyRequest::Status | BodyRequest::ResetCalibration => None,
        };
        let result = match action {
            None => BodyResult::Report,
            Some(_) if !body.is_on() => BodyResult::Off,
            Some(action) if body.push_request(action, command.sequence.get()) => BodyResult::Report,
            Some(_) => BodyResult::Busy,
        };
        let status = body.status().to_wire(command.sequence.get(), result);
        self.send_body_status(session, status)
    }

    /// Sends finished requests, and the body state whenever it changed.
    fn send_body_updates(
        &self,
        session: &mut SyntheticHandshake,
        link: &mut BodyStatusLink,
    ) -> Result<(), ServerError> {
        use snail_protocol::BodyResult;
        let Some(body) = &self.body else {
            return Ok(());
        };
        let Some((status, answers)) = body.try_status_and_drain_answers() else {
            return Ok(());
        };
        let report = status.to_wire(0, BodyResult::Report);
        let mut force_report = false;
        for answer in answers {
            if answer.request == 0 {
                force_report = true;
                continue;
            }
            let result = if answer.ok {
                BodyResult::Done
            } else {
                BodyResult::Failed
            };
            self.send_body_status(session, status.to_wire(answer.request, result))?;
            link.last_report = Some(report);
            link.last_sent_at = Some(Instant::now());
        }
        let due = link
            .last_sent_at
            .is_none_or(|at| at.elapsed() >= BODY_STATUS_MIN_INTERVAL);
        if force_report || (link.last_report != Some(report) && due) {
            self.send_body_status(session, report)?;
            link.last_report = Some(report);
            link.last_sent_at = Some(Instant::now());
        }
        Ok(())
    }

    /// Queues a `TrackingCommand` for the main loop, or answers it at once
    /// (a status request, or `Busy`).
    fn answer_tracking_command(
        &self,
        session: &mut SyntheticHandshake,
        command: snail_protocol::TrackingCommand,
    ) -> Result<(), ServerError> {
        let Some(tracking) = &self.tracking else {
            return Ok(());
        };
        match tracking.push_request(command.sequence.get(), command.request) {
            Ok(()) => Ok(()),
            Err(result) => {
                let status = tracking.state().to_wire(command.sequence.get(), result);
                self.send_tracking_message(session, Message::TrackingStatus(status))
            }
        }
    }

    /// Sends the main loop's answers, and the tracking state when it changed.
    fn send_tracking_updates(
        &self,
        session: &mut SyntheticHandshake,
        link: &mut TrackingStatusLink,
    ) -> Result<(), ServerError> {
        use crate::tracking::TrackingAnswer;
        use snail_protocol::TrackingResult;
        let Some(tracking) = &self.tracking else {
            return Ok(());
        };
        let Some((state, revision, answers)) = tracking.try_drain() else {
            return Ok(());
        };
        for answer in answers {
            let message = match answer {
                TrackingAnswer::Status { sequence, result } => {
                    Message::TrackingStatus(state.to_wire(sequence, result))
                }
                TrackingAnswer::Proportions(proportions) => Message::BodyProportions(proportions),
            };
            self.send_tracking_message(session, message)?;
        }
        let due = link
            .last_sent_at
            .is_none_or(|at| at.elapsed() >= TRACKING_STATUS_MIN_INTERVAL);
        if link.sent_revision != Some(revision) && due {
            self.send_tracking_message(
                session,
                Message::TrackingStatus(state.to_wire(0, TrackingResult::Report)),
            )?;
            link.sent_revision = Some(revision);
            link.last_sent_at = Some(Instant::now());
        }
        Ok(())
    }

    fn send_tracking_message(
        &self,
        session: &mut SyntheticHandshake,
        message: Message<'_>,
    ) -> Result<(), ServerError> {
        let version = session.receiver.version();
        let message = match message {
            Message::TrackingStatus(status)
                if !snail_protocol::capability_negotiated(
                    version,
                    session.receiver.negotiated_features(),
                    CapabilityFlags::META_BODY_V1,
                ) =>
            {
                Message::TrackingStatus(hide_meta_status(status))
            }
            message => message,
        };
        if !snail_protocol::message_permitted(
            version,
            session.receiver.negotiated_features(),
            &message,
        ) {
            return Ok(());
        }
        send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
    }

    fn send_body_status(
        &self,
        session: &mut SyntheticHandshake,
        status: snail_protocol::BodyStatus,
    ) -> Result<(), ServerError> {
        let version = session.receiver.version();
        let message = Message::BodyStatus(status);
        if !snail_protocol::message_permitted(
            version,
            session.receiver.negotiated_features(),
            &message,
        ) {
            return Ok(());
        }
        send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
    }

    /// Sends the replies the applier thread produced for this session.
    fn send_settings_replies(
        &self,
        session: &mut SyntheticHandshake,
        next_control_sequence: &mut u32,
        av1_supported: bool,
    ) -> Result<(), ServerError> {
        let Some(settings) = &self.settings else {
            return Ok(());
        };
        while let Some(reply) = settings.next_reply(session.session_id) {
            self.send_settings_reply(session, &reply, next_control_sequence, av1_supported)?;
        }
        Ok(())
    }

    /// Sends one reply if the session negotiated it; otherwise drops it.
    fn send_settings_reply(
        &self,
        session: &mut SyntheticHandshake,
        reply: &SettingsReply,
        next_control_sequence: &mut u32,
        av1_supported: bool,
    ) -> Result<(), ServerError> {
        let version = session.receiver.version();
        let features = session.receiver.negotiated_features();
        // RFC-0007 §3 / RFC-0008 §3: capability-gated settings are listed
        // only when their capability was negotiated by the session.
        let ssw_ok =
            snail_protocol::capability_negotiated(version, features, CapabilityFlags::SSW_V1);
        let audio_ok =
            snail_protocol::capability_negotiated(version, features, CapabilityFlags::AUDIO_V1);
        let mic_ok =
            snail_protocol::capability_negotiated(version, features, CapabilityFlags::MIC_V1);
        let layer_ok = snail_protocol::capability_negotiated(
            version,
            features,
            CapabilityFlags::DESKTOP_LAYER_V1,
        );
        let streamers_ok = self.streamers.is_some()
            && snail_protocol::capability_negotiated(
                version,
                features,
                CapabilityFlags::STREAMERS_V1,
            );
        let body_ok =
            snail_protocol::capability_negotiated(version, features, CapabilityFlags::BODY_V1);
        // Settings 38–39 only for headsets with the «Tracking» bubble.
        let tracking_ok = self.tracking.is_some()
            && snail_protocol::capability_negotiated(
                version,
                features,
                CapabilityFlags::TRACKING_V1,
            );
        // Headsets without the Meta source see it as «off», which is what
        // their trackers are, and the two sets they can still choose.
        let meta_body_ok = tracking_ok
            && snail_protocol::capability_negotiated(
                version,
                features,
                CapabilityFlags::META_BODY_V1,
            );
        let hand_tracking_ok = snail_protocol::capability_negotiated(
            version,
            features,
            CapabilityFlags::HAND_TRACKING_V1,
        );
        let foveation_ok = snail_protocol::capability_negotiated(
            version,
            features,
            CapabilityFlags::FOVEATED_ENCODING_V1,
        );
        let filtered;
        let reply = match reply {
            SettingsReply::Snapshot { revision, settings }
                if !ssw_ok
                    || !audio_ok
                    || !mic_ok
                    || !layer_ok
                    || !body_ok
                    || !tracking_ok
                    || !meta_body_ok
                    || !hand_tracking_ok
                    || !foveation_ok
                    || !streamers_ok
                    || !av1_supported =>
            {
                let meta_source = settings.iter().any(|d| {
                    d.id == snail_protocol::SettingId::BODY_SOURCE
                        && d.value
                            == snail_protocol::SettingValue::Enum(
                                crate::body_source::BodySource::Meta.index(),
                            )
                });
                filtered = SettingsReply::Snapshot {
                    revision: *revision,
                    settings: settings
                        .iter()
                        .filter(|d| {
                            (ssw_ok || !crate::control::is_ssw_setting(d.id))
                                && (audio_ok || !crate::control::is_audio_setting(d.id))
                                && (mic_ok || !crate::control::is_mic_setting(d.id))
                                && (layer_ok || !crate::control::is_desktop_layer_setting(d.id))
                                && (body_ok || !crate::control::is_body_setting(d.id))
                                && (tracking_ok || !crate::control::is_tracking_setting(d.id))
                                && (meta_body_ok || !crate::control::is_meta_body_setting(d.id))
                                && (hand_tracking_ok
                                    || !crate::control::is_hand_tracking_setting(d.id))
                                && (foveation_ok || !crate::control::is_foveation_setting(d.id))
                                && (streamers_ok || !crate::control::is_streamers_setting(d.id))
                        })
                        .map(|d| {
                            let mut desc = *d;
                            if !av1_supported && desc.id == snail_protocol::SettingId::CODEC {
                                if let snail_protocol::SettingRange::Enum { options } =
                                    &mut desc.range
                                {
                                    *options = (*options).min(3);
                                }
                            }
                            if !meta_body_ok {
                                hide_meta_source(&mut desc, meta_source);
                            }
                            desc
                        })
                        .collect(),
                };
                &filtered
            }
            _ => reply,
        };
        let sequence = Sequence::new(next_control_sequence.saturating_add(1));
        let message = reply.message(sequence);
        if !snail_protocol::message_permitted(
            version,
            session.receiver.negotiated_features(),
            &message,
        ) {
            return Ok(());
        }
        *next_control_sequence = sequence.get();
        send_control(
            &mut session.control,
            Envelope {
                version,
                session_id: session.session_id,
                message,
            },
            self.config.handshake_timeout,
            self.config.poll_interval,
        )
    }

    fn send_live_datagram(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        frame_id: FrameId,
        sequence: Sequence,
        deadline: TimestampNs,
        bytes: &[u8],
    ) -> Result<LiveDatagramOutcome, ServerError> {
        let packet = RealtimePacket {
            channel: Channel::Video,
            session_id,
            frame_id: Some(frame_id),
            sequence: sequence.get(),
            deadline: Some(deadline),
            bytes,
        };
        let block_budget = if self.wired_session {
            LIVE_SEND_BLOCK_BUDGET_WIRED
        } else {
            LIVE_SEND_BLOCK_BUDGET
        };
        let mut retries = 0_u64;
        let wait_started = Instant::now();
        loop {
            match self.udp.try_send_to(packet, peer, self.clock.now()?)? {
                SendOutcome::Sent { .. } => return Ok(LiveDatagramOutcome::Sent { retries }),
                SendOutcome::WouldBlock => {
                    if (self.wired_session && self.udp.wired_failed())
                        || wait_started.elapsed() >= block_budget
                    {
                        return Ok(LiveDatagramOutcome::TimedOut { retries });
                    }
                    retries += 1;
                    std::thread::sleep(LIVE_SEND_BLOCK_BACKOFF);
                }
                SendOutcome::DroppedExpired => return Ok(LiveDatagramOutcome::Expired { retries }),
            }
        }
    }

    /// Sends the asked-for shards again, unchanged, if the frame is still held.
    fn resend_for_nack(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        nack: &VideoNack,
    ) -> Result<(), ServerError> {
        let mut ring = std::mem::take(&mut self.nack_ring);
        let mut result = Ok(());
        for shard in ring.answer(nack) {
            match self.send_live_datagram(
                peer,
                session_id,
                shard.frame_id,
                shard.sequence,
                shard.deadline,
                shard.datagram,
            ) {
                Ok(LiveDatagramOutcome::Sent { .. }) => self.nack_resent += 1,
                Ok(_) => break,
                Err(error) => {
                    result = Err(error);
                    break;
                }
            }
        }
        self.nack_ring = ring;
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn send_live_frame(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        stream_id: StreamId,
        frame: &crate::LiveEncodedFrame,
        first_sequence: Sequence,
        deadline: TimestampNs,
        mailbox: &LiveVideoMailbox,
    ) -> Result<LiveSendOutcome, ServerError> {
        let count = frame.bytes.len().div_ceil(FRAGMENT_DATA_BYTES) as u16;
        if count == 0 || count > MAX_VIDEO_PACKETS_PER_FRAME {
            return Err(ServerError::InvalidConfiguration("live packet count"));
        }
        let end_sequence = Sequence::new(first_sequence.get().wrapping_add(u32::from(count)));
        let remaining_ns = deadline
            .as_nanos()
            .saturating_sub(self.clock.now()?.as_nanos());
        let mut pacer = (!self.wired_session)
            .then(|| BurstPacer::new(usize::from(count), remaining_ns, deadline))
            .flatten();
        let mut sent = 0;
        let mut abandoned = 0;
        let mut would_block_retries = 0;
        let mut pacing_sleeps = 0;
        let mut expired = 0;
        let mut revoked = 0;
        for (index, payload) in frame.bytes.chunks(FRAGMENT_DATA_BYTES).enumerate() {
            if !mailbox.can_send(frame) {
                revoked += u64::from(count) - index as u64;
                break;
            }
            let sequence = Sequence::new(first_sequence.get().wrapping_add(index as u32));
            let mut bytes = [0u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let len = encode_message(
                &Envelope {
                    version: self.session_version,
                    session_id,
                    message: Message::Video(VideoPacket {
                        sequence,
                        stream_id,
                        metadata: frame.metadata,
                        packet_index: index as u16,
                        packet_count: count,
                        fragment_offset: (index * FRAGMENT_DATA_BYTES) as u32,
                        encoded_frame_len: frame.bytes.len() as u32,
                        payload,
                    }),
                },
                &mut bytes,
            )?;
            match self.send_live_datagram(
                peer,
                session_id,
                frame.metadata.frame_id,
                sequence,
                deadline,
                &bytes[..len],
            )? {
                LiveDatagramOutcome::Sent { retries } => {
                    sent += 1;
                    would_block_retries += retries;
                }
                LiveDatagramOutcome::TimedOut { retries } => {
                    would_block_retries += retries;
                    // Once one fragment is lost on the legacy path, the frame
                    // is undecodable; stop spending airtime on its remainder.
                    abandoned += u64::from(count) - index as u64;
                    break;
                }
                LiveDatagramOutcome::Expired { retries } => {
                    would_block_retries += retries;
                    expired += u64::from(count) - index as u64;
                    break;
                }
            }
            if let Some(ref mut p) = pacer {
                if p.after_packet(index, self.clock.now()?) {
                    pacing_sleeps += 1;
                }
            }
        }
        Ok(LiveSendOutcome {
            sent,
            abandoned,
            would_block_retries,
            pacing_sleeps,
            expired,
            revoked,
            next_sequence: end_sequence,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn send_live_frame_compact(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        stream_id: StreamId,
        frame: &crate::LiveEncodedFrame,
        first_sequence: Sequence,
        deadline: TimestampNs,
        fec_ratio_permille: Option<u16>,
        mailbox: &LiveVideoMailbox,
    ) -> Result<LiveSendOutcome, ServerError> {
        self.send_compact_frame(
            peer,
            session_id,
            stream_id,
            &frame.metadata,
            &frame.bytes,
            first_sequence,
            deadline,
            fec_ratio_permille,
            self.keep_for_nack,
            &|| mailbox.can_send(frame),
        )
    }

    /// Sends one frame as compact `VideoShard`s of `stream_id` (shard 0
    /// carries `metadata`), stopping early once `can_send` turns false.
    #[allow(clippy::too_many_arguments)]
    fn send_compact_frame(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        stream_id: StreamId,
        metadata: &FrameMetadata,
        bytes: &[u8],
        first_sequence: Sequence,
        deadline: TimestampNs,
        fec_ratio_permille: Option<u16>,
        keep_for_nack: bool,
        can_send: &dyn Fn() -> bool,
    ) -> Result<LiveSendOutcome, ServerError> {
        if keep_for_nack {
            self.nack_ring.begin(stream_id, metadata.frame_id, deadline);
        }
        let mut meta_bytes = [0_u8; FRAME_METADATA_LEN];
        encode_frame_metadata(*metadata, &mut meta_bytes)?;
        let payload_total_len = FRAME_METADATA_LEN.checked_add(bytes.len()).ok_or(
            ServerError::InvalidConfiguration("compact payload overflow"),
        )?;
        let payload_total_len_u32 = u32::try_from(payload_total_len)
            .map_err(|_| ServerError::InvalidConfiguration("compact payload overflow"))?;
        let shard_bytes = MAX_VIDEO_SHARD_BYTES;
        let data_shards = u16::try_from(payload_total_len.div_ceil(shard_bytes))
            .map_err(|_| ServerError::InvalidConfiguration("compact shard count"))?;
        if data_shards == 0 {
            return Err(ServerError::InvalidConfiguration("compact empty frame"));
        }
        let max_parity_for_frame = MAX_VIDEO_SHARDS_PER_FRAME.saturating_sub(data_shards);
        let parity_shards = fec_ratio_permille.map_or(0, |ratio| {
            fec::parity_count_for(data_shards, ratio).min(max_parity_for_frame)
        });
        let group_size = fec::max_group_size(data_shards, parity_shards);
        let total_packets_u16 = data_shards
            .checked_add(parity_shards)
            .filter(|&n| n <= MAX_VIDEO_SHARDS_PER_FRAME)
            .ok_or(ServerError::InvalidConfiguration(
                "compact total shard count",
            ))?;
        let total_packets = u64::from(total_packets_u16);
        let end_sequence = Sequence::new(
            first_sequence
                .get()
                .wrapping_add(u32::from(total_packets_u16)),
        );

        let remaining_ns = deadline
            .as_nanos()
            .saturating_sub(self.clock.now()?.as_nanos());
        let mut pacer = (!self.wired_session)
            .then(|| BurstPacer::new(usize::from(total_packets_u16), remaining_ns, deadline))
            .flatten();
        let mut sent = 0_u64;
        let mut abandoned = 0_u64;
        let mut would_block_retries = 0_u64;
        let mut pacing_sleeps = 0_u64;
        let mut expired = 0_u64;
        let mut revoked = 0_u64;
        let mut packet_step = 0_u64;

        let mut shard_buf = [0_u8; MAX_VIDEO_SHARD_BYTES];
        let mut parity_bufs = vec![0_u8; usize::from(parity_shards) * shard_bytes];
        let mut datagram = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];

        // Send all data shards first while accumulating interleaved XOR parity
        // (`shard_idx % parity_shards`), then send parity shards. Separating
        // parity in time from the data shards it protects maximizes burst recovery.
        for shard_idx in 0..data_shards {
            if !can_send() {
                revoked += total_packets.saturating_sub(packet_step);
                return Ok(LiveSendOutcome {
                    sent,
                    abandoned,
                    would_block_retries,
                    pacing_sleeps,
                    expired,
                    revoked,
                    next_sequence: end_sequence,
                });
            }
            let offset = usize::from(shard_idx) * shard_bytes;
            let slice_len = shard_bytes.min(payload_total_len - offset);
            copy_logical_slice(&meta_bytes, bytes, offset, &mut shard_buf[..slice_len]);
            if parity_shards > 0 {
                let group = fec::parity_group(shard_idx, parity_shards);
                let p_off = usize::from(group) * shard_bytes;
                fec::xor_into(
                    &mut parity_bufs[p_off..p_off + shard_bytes],
                    &shard_buf[..slice_len],
                );
            }

            let seq = Sequence::new(first_sequence.get().wrapping_add(packet_step as u32));
            let encoded_len = encode_message(
                &Envelope {
                    version: self.session_version,
                    session_id,
                    message: Message::VideoShard(VideoShardPacket {
                        sequence: seq,
                        stream_id,
                        frame_id: metadata.frame_id,
                        config_revision: metadata.config_revision,
                        target_display_time: metadata.target_display_time,
                        flags: metadata.flags,
                        payload_total_len: payload_total_len_u32,
                        shard_bytes: shard_bytes as u16,
                        data_shards,
                        parity_shards,
                        group_size,
                        shard_index: shard_idx,
                        payload: &shard_buf[..slice_len],
                    }),
                },
                &mut datagram,
            )?;
            if keep_for_nack {
                self.nack_ring.push(seq, &datagram[..encoded_len]);
            }
            match self.send_live_datagram(
                peer,
                session_id,
                metadata.frame_id,
                seq,
                deadline,
                &datagram[..encoded_len],
            )? {
                LiveDatagramOutcome::Sent { retries } => {
                    sent += 1;
                    would_block_retries += retries;
                }
                LiveDatagramOutcome::TimedOut { retries } => {
                    would_block_retries += retries;
                    abandoned += total_packets.saturating_sub(packet_step);
                    return Ok(LiveSendOutcome {
                        sent,
                        abandoned,
                        would_block_retries,
                        pacing_sleeps,
                        expired,
                        revoked,
                        next_sequence: end_sequence,
                    });
                }
                LiveDatagramOutcome::Expired { retries } => {
                    would_block_retries += retries;
                    expired += total_packets.saturating_sub(packet_step);
                    return Ok(LiveSendOutcome {
                        sent,
                        abandoned,
                        would_block_retries,
                        pacing_sleeps,
                        expired,
                        revoked,
                        next_sequence: end_sequence,
                    });
                }
            }
            if let Some(ref mut p) = pacer {
                if p.after_packet(packet_step as usize, self.clock.now()?) {
                    pacing_sleeps += 1;
                }
            }
            packet_step += 1;
        }

        for group_idx in 0..parity_shards {
            if !can_send() {
                revoked += total_packets.saturating_sub(packet_step);
                return Ok(LiveSendOutcome {
                    sent,
                    abandoned,
                    would_block_retries,
                    pacing_sleeps,
                    expired,
                    revoked,
                    next_sequence: end_sequence,
                });
            }
            let p_off = usize::from(group_idx) * shard_bytes;
            let parity_seq = Sequence::new(first_sequence.get().wrapping_add(packet_step as u32));
            let parity_encoded_len = encode_message(
                &Envelope {
                    version: self.session_version,
                    session_id,
                    message: Message::VideoShard(VideoShardPacket {
                        sequence: parity_seq,
                        stream_id,
                        frame_id: metadata.frame_id,
                        config_revision: metadata.config_revision,
                        target_display_time: metadata.target_display_time,
                        flags: metadata.flags,
                        payload_total_len: payload_total_len_u32,
                        shard_bytes: shard_bytes as u16,
                        data_shards,
                        parity_shards,
                        group_size,
                        shard_index: data_shards + group_idx,
                        payload: &parity_bufs[p_off..p_off + shard_bytes],
                    }),
                },
                &mut datagram,
            )?;
            match self.send_live_datagram(
                peer,
                session_id,
                metadata.frame_id,
                parity_seq,
                deadline,
                &datagram[..parity_encoded_len],
            )? {
                LiveDatagramOutcome::Sent { retries } => {
                    sent += 1;
                    would_block_retries += retries;
                }
                LiveDatagramOutcome::TimedOut { retries } => {
                    would_block_retries += retries;
                    abandoned += total_packets.saturating_sub(packet_step);
                    return Ok(LiveSendOutcome {
                        sent,
                        abandoned,
                        would_block_retries,
                        pacing_sleeps,
                        expired,
                        revoked,
                        next_sequence: end_sequence,
                    });
                }
                LiveDatagramOutcome::Expired { retries } => {
                    would_block_retries += retries;
                    expired += total_packets.saturating_sub(packet_step);
                    return Ok(LiveSendOutcome {
                        sent,
                        abandoned,
                        would_block_retries,
                        pacing_sleeps,
                        expired,
                        revoked,
                        next_sequence: end_sequence,
                    });
                }
            }
            if let Some(ref mut p) = pacer {
                if p.after_packet(packet_step as usize, self.clock.now()?) {
                    pacing_sleeps += 1;
                }
            }
            packet_step += 1;
        }

        Ok(LiveSendOutcome {
            sent,
            abandoned,
            would_block_retries,
            pacing_sleeps,
            expired,
            revoked,
            next_sequence: end_sequence,
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn send_synthetic_frame(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        frame_id: FrameId,
        first_sequence: Sequence,
        tracking: snail_protocol::TrackingPacket,
        terminal: bool,
        force_keyframe: bool,
        avc_unit_index: usize,
    ) -> Result<FrameSendReport, ServerError> {
        let avc_unit = self.avc_units.as_ref().map(|units| {
            units
                .bytes(
                    self.config.source.avc_bytes().expect("AVC table has bytes"),
                    avc_unit_index,
                )
                .expect("validated embedded AVC range")
        });
        let frame_bytes = avc_unit.map_or(M7_SYNTHETIC_FRAME_BYTES, <[u8]>::len);
        let packet_count = frame_bytes.div_ceil(FRAGMENT_DATA_BYTES);
        let packet_count = u16::try_from(packet_count)
            .map_err(|_| ServerError::InvalidConfiguration("synthetic packet count"))?;
        if packet_count == 0 || packet_count > MAX_VIDEO_PACKETS_PER_FRAME {
            return Err(ServerError::InvalidConfiguration("synthetic packet count"));
        }
        let is_avc_keyframe = self.config.source == VideoSourceProfile::AvcFixture
            || (self.config.source == VideoSourceProfile::AvcDependent
                && avc_unit_index.is_multiple_of(8));
        let mut flags = if is_avc_keyframe
            || (!self.config.source.is_avc() && (frame_id == FIRST_FRAME_ID || force_keyframe))
        {
            FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME)
        } else if self.config.source == VideoSourceProfile::AvcDependent {
            FrameFlags::REFERENCE_FRAME
        } else {
            FrameFlags::DISCARDABLE
        };
        if terminal {
            flags = flags.union(FrameFlags::END_OF_STREAM);
        }
        let metadata = FrameMetadata {
            frame_id,
            config_revision: CONFIG_REVISION,
            source_time: self.clock.now()?,
            target_display_time: tracking.target_display_time,
            render_pose_time: tracking.pose_time,
            render_pose: tracking.head.pose,
            reference_space_generation: tracking
                .reference_space_generation
                .expect("accepted v0.4 tracking has a generation"),
            flags,
        };
        let mut packets_sent = 0_u64;
        let mut packets_would_block = 0_u64;
        let qualification_faults = matches!(
            self.config.impairment,
            SyntheticImpairment::Qualification
                | SyntheticImpairment::RecoveryRetry
                | SyntheticImpairment::AvcQualification
                | SyntheticImpairment::AvcDeferredRecovery
        );
        let omit_fragment = qualification_faults && frame_id.get() == 5;
        let omit_whole_frame = match self.config.impairment {
            SyntheticImpairment::AvcWholeFrameLoss => frame_id.get() == 5,
            SyntheticImpairment::AvcRecoveryChurn => {
                is_recovery_churn_loss_frame(frame_id.get(), self.config.frame_count)
            }
            SyntheticImpairment::AvcRecoveryRetry => is_recovery_retry_loss_frame(frame_id.get()),
            _ => false,
        };
        let reorder_and_duplicate = qualification_faults && frame_id.get() == 8;
        let order_len = if reorder_and_duplicate {
            usize::from(packet_count) + 1
        } else {
            usize::from(packet_count)
        };
        let mut packets_omitted = 0_u64;
        let mut duplicate_packets_sent = 0_u64;
        let mut reordered_packets_sent = 0_u64;
        for send_position in 0..order_len {
            let packet_index = if reorder_and_duplicate {
                match send_position {
                    0 => 1,
                    1 | 2 => 0,
                    _ => (send_position - 1) as u16,
                }
            } else {
                send_position as u16
            };
            if omit_whole_frame || (omit_fragment && packet_index == 1) {
                packets_omitted = packets_omitted.saturating_add(1);
                continue;
            }
            if reorder_and_duplicate {
                if send_position == 2 {
                    duplicate_packets_sent = duplicate_packets_sent.saturating_add(1);
                } else if send_position < 2 {
                    reordered_packets_sent = reordered_packets_sent.saturating_add(1);
                }
            }
            let offset = usize::from(packet_index) * FRAGMENT_DATA_BYTES;
            let payload_len = FRAGMENT_DATA_BYTES.min(frame_bytes - offset);
            let mut payload = [0_u8; FRAGMENT_DATA_BYTES];
            if let Some(unit) = avc_unit {
                payload[..payload_len].copy_from_slice(&unit[offset..offset + payload_len]);
            } else {
                for (relative, byte) in payload[..payload_len].iter_mut().enumerate() {
                    *byte = synthetic_byte(frame_id, offset + relative);
                }
            }
            let sequence =
                Sequence::new(first_sequence.get().wrapping_add(u32::from(packet_index)));
            let packet = VideoPacket {
                sequence,
                stream_id: STREAM_ID,
                metadata,
                packet_index,
                packet_count,
                fragment_offset: u32::try_from(offset)
                    .map_err(|_| ServerError::InvalidConfiguration("fragment offset"))?,
                encoded_frame_len: frame_bytes as u32,
                payload: &payload[..payload_len],
            };
            match send_realtime(
                &mut self.udp,
                peer,
                self.session_version,
                session_id,
                Channel::Video,
                sequence,
                Message::Video(packet),
                self.clock.now()?,
            )? {
                SendOutcome::Sent { .. } => packets_sent = packets_sent.saturating_add(1),
                SendOutcome::WouldBlock => {
                    packets_would_block = packets_would_block.saturating_add(1);
                }
                SendOutcome::DroppedExpired => unreachable!("M7 video has no PC-domain deadline"),
            }
        }
        Ok(FrameSendReport {
            next_sequence: Sequence::new(
                first_sequence.get().wrapping_add(u32::from(packet_count)),
            ),
            packets_sent,
            packets_would_block,
            packets_omitted,
            duplicate_packets_sent,
            reordered_packets_sent,
            recovery_keyframe_sent: force_keyframe
                && packets_omitted == 0
                && packets_would_block == 0,
        })
    }

    fn drain_idle_datagrams(
        &mut self,
        report: &mut SyntheticServerReport,
    ) -> Result<(), ServerError> {
        let mut receive_buffer = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        for _ in 0..MAX_DATAGRAMS_PER_TICK {
            match self.udp.try_receive_from(&mut receive_buffer)? {
                ReceiveOutcome::Received { .. } => {
                    self.udp.record_invalid();
                    report.datagrams_without_active_session =
                        report.datagrams_without_active_session.saturating_add(1);
                }
                ReceiveOutcome::WouldBlock => break,
            }
        }
        Ok(())
    }
}

struct SyntheticHandshake {
    control: TcpControlStream,
    control_peer: SocketAddr,
    client_name: String,
    session_id: SessionId,
    receiver: TrackingReceiver,
}

struct OwnedClientHello {
    version: ProtocolVersion,
    sequence: Sequence,
    client_name: String,
    capabilities: EndpointCapabilities,
}

/// A connection that is not a session yet. It can only send `ClientHello`
/// and, with pairing, `PairingResponse`.
struct PendingHandshake {
    control: TcpControlStream,
    peer: SocketAddr,
    /// When the message now expected started to be waited for.
    since: Instant,
    pairing: Option<Box<PairingExchange>>,
}

/// A hello that was answered with a challenge.
struct PairingExchange {
    accepted: AcceptedHello,
    issued: IssuedChallenge,
}

struct AcceptedHello {
    hello: OwnedClientHello,
    session_id: SessionId,
    codec: CodecId,
    /// What this server advertised in `ServerHello`.
    capabilities: EndpointCapabilities,
}

enum HandshakeStep {
    /// Boxed: the control stream keeps its buffers inline.
    Waiting(Box<PendingHandshake>),
    Done(Box<SyntheticHandshake>),
}

/// Applies the headset's codec and refresh ceiling to the live stream, once it
/// is allowed to have a session.
fn apply_headset(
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
fn eviction(pending: &[PendingHandshake], ip: std::net::IpAddr, capacity: usize) -> Option<usize> {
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

enum HandshakeError {
    Rejected,
    Server(ServerError),
}

struct FrameSendReport {
    next_sequence: Sequence,
    packets_sent: u64,
    packets_would_block: u64,
    packets_omitted: u64,
    duplicate_packets_sent: u64,
    reordered_packets_sent: u64,
    recovery_keyframe_sent: bool,
}

/// Session IDs are random: a host that does not see the traffic cannot guess
/// the one a UDP datagram must carry. The seed and counter are the fallback
/// when the kernel generator fails.
struct SessionIdGenerator {
    seed: u128,
    counter: u64,
}

impl SessionIdGenerator {
    fn new() -> Self {
        let time = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |duration| duration.as_nanos());
        let process = u128::from(std::process::id()) << 96;
        Self {
            seed: (time ^ process).max(1),
            counter: 0,
        }
    }

    fn next(&mut self) -> Result<SessionId, ServerError> {
        let mut random = [0_u8; 16];
        if SystemRandom.fill(&mut random).is_ok() && random != [0; 16] {
            return Ok(SessionId::new(u128::from_le_bytes(random)));
        }
        loop {
            self.counter = self
                .counter
                .checked_add(1)
                .ok_or(ServerError::SessionIdExhausted)?;
            let candidate = self.seed ^ u128::from(self.counter);
            if candidate != 0 {
                return Ok(SessionId::new(candidate));
            }
        }
    }
}

fn synthetic_capabilities() -> EndpointCapabilities {
    EndpointCapabilities {
        limits: Capabilities::new(64, 64, 90_000, 1_000_000)
            .expect("M7 synthetic capability constants are nonzero"),
        codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
        features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
    }
}

fn synthetic_configuration() -> StreamProtocolConfiguration {
    StreamProtocolConfiguration {
        stream: StreamConfiguration::new(64, 64, 90_000, 1_000_000)
            .expect("M7 synthetic stream constants are nonzero"),
        codec: CodecId::SYNTHETIC_LAB,
        view_layout: ViewLayout::Mono,
    }
}

/// Deterministic byte contract shared by tests and the future Quest adapter.
pub fn synthetic_byte(frame_id: FrameId, index: usize) -> u8 {
    let frame_term = frame_id.get().wrapping_mul(31);
    let index_term = u64::try_from(index).unwrap_or(u64::MAX).wrapping_mul(17);
    frame_term.wrapping_add(index_term).rem_euclid(251) as u8
}

fn send_control(
    control: &mut TcpControlStream,
    envelope: Envelope<'_>,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), ServerError> {
    let mut bytes = [0_u8; CONTROL_FRAME_LIMIT];
    let written = encode_message(&envelope, &mut bytes)?;
    let started = Instant::now();
    let mut outcome = control.try_send(&bytes[..written])?;
    while outcome == ControlSendOutcome::Pending {
        if started.elapsed() >= timeout {
            return Err(ServerError::ControlSendTimeout);
        }
        std::thread::sleep(poll_interval);
        outcome = control.poll_flush()?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn send_stream_stop_once(
    control: &mut TcpControlStream,
    version: ProtocolVersion,
    session_id: SessionId,
    stream_id: StreamId,
    sequence: &mut u32,
    stop_sent: &mut bool,
    timeout: Duration,
    poll_interval: Duration,
) -> Result<(), ServerError> {
    if *stop_sent {
        return Ok(());
    }
    *sequence = sequence.saturating_add(1);
    *stop_sent = true;
    send_control(
        control,
        Envelope {
            version,
            session_id,
            message: Message::StreamStop(StreamStop {
                sequence: Sequence::new(*sequence),
                stream_id,
                reason: StreamStopReason::Requested,
            }),
        },
        timeout,
        poll_interval,
    )
}

fn send_disconnect_with_reason(
    control: &mut TcpControlStream,
    version: ProtocolVersion,
    session_id: SessionId,
    reason: DisconnectReason,
) -> Result<(), ServerError> {
    send_control(
        control,
        Envelope {
            version,
            session_id,
            message: Message::Disconnect(Disconnect {
                sequence: Sequence::new(3),
                reason,
            }),
        },
        Duration::from_millis(50),
        Duration::from_millis(1),
    )
}

#[allow(clippy::too_many_arguments)]
fn send_realtime(
    udp: &mut RealtimeTransport,
    peer: SocketAddr,
    version: ProtocolVersion,
    session_id: SessionId,
    channel: Channel,
    sequence: Sequence,
    message: Message<'_>,
    now: TimestampNs,
) -> Result<SendOutcome, ServerError> {
    let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
    let written = encode_message(
        &Envelope {
            version,
            session_id,
            message,
        },
        &mut bytes,
    )?;
    Ok(udp.try_send_to(
        RealtimePacket {
            channel,
            session_id,
            sequence: sequence.get(),
            frame_id: match message {
                Message::Video(packet) => Some(packet.metadata.frame_id),
                _ => None,
            },
            deadline: None,
            bytes: &bytes[..written],
        },
        peer,
        now,
    )?)
}

#[cfg(test)]
pub(crate) fn negotiate_controller_codec(
    preferred: CodecId,
    server_codecs: CodecSet,
    client_codecs: CodecSet,
) -> Option<CodecId> {
    let shared = server_codecs.intersection(client_codecs);
    if shared.contains(preferred) {
        Some(preferred)
    } else if shared.contains(CodecId::HEVC) {
        Some(CodecId::HEVC)
    } else if shared.contains(CodecId::AVC) {
        Some(CodecId::AVC)
    } else {
        None
    }
}

/// Decodable family of a negotiated codec; `None` (never AVC) when it has none.
fn expected_video_codec(codec: CodecId) -> Option<snail_codec::VideoCodec> {
    snail_codec::VideoCodec::from_codec_id(codec).ok()
}

pub(crate) fn contains_nal_type(unit: &[u8], nal_type: u8) -> bool {
    unit.windows(5).any(|window| {
        ((window[..4] == [0, 0, 0, 1]) || window[1..4] == [0, 0, 1]) && window[4] & 0x1f == nal_type
    })
}

fn elapsed_ns(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX)
}

#[cfg(test)]
mod tests {
    use super::wait_precisely;
    use snail_protocol::current_version;
    use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream, UdpSocket};
    use std::thread;
    use std::time::{Duration, Instant};

    use snail_core::{Capabilities, ClockDomain, DurationNs, Pose, SessionId, TimestampNs};
    use snail_protocol::{
        decode_message, encode_message, CapabilityFlags, ClientHello, CodecId, CodecSet,
        Disconnect, DisconnectReason, EndpointCapabilities, Envelope, FrameFlags, FrameMetadata,
        KeyframeReason, KeyframeRequest, Message, PoseFlags, Sequence, StreamId, StreamReady,
        TrackedPose, TrackingPacket, VideoPacket,
    };
    use snail_transport::{ControlReceiveOutcome, TcpControlStream};

    use super::{
        apply_pointer_tick, avc_tracking_admission, record_avc_lead_bucket, send_control,
        synthetic_byte, AvcTrackingAdmission, M7SyntheticServer, PointerSink,
        SyntheticServerConfig, CONFIG_REVISION, CONTROL_FRAME_LIMIT, M7_SYNTHETIC_DATAGRAM_BYTES,
        M7_SYNTHETIC_FRAME_BYTES, STREAM_ID,
    };
    use crate::SessionEndReason;

    fn localhost() -> SocketAddr {
        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), 0)
    }

    #[test]
    fn precise_wait_reaches_its_target() {
        for micros in [40, 400] {
            let target = Instant::now() + Duration::from_micros(micros);
            wait_precisely(target);
            assert!(Instant::now() >= target);
        }
    }

    #[test]
    fn live_source_uses_native_clock_and_drops_expired_or_revoked_fragments() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 20);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let native = snail_local_ipc::SystemMonotonicClock.now().unwrap();
        let server_now = server.clock.now().unwrap();
        assert!(server_now.as_nanos().abs_diff(native.as_nanos()) < 100_000_000);
        let receiver = UdpSocket::bind(localhost()).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        let peer = receiver.local_addr().unwrap();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let mut frame = crate::live_video::tests::frame(29);
        frame.metadata.source_time = server_now;
        let count = frame.bytes.len().div_ceil(super::FRAGMENT_DATA_BYTES) as u64;
        let deadline = server_now
            .checked_add(DurationNs::new(1_000_000_000))
            .unwrap();
        let super::LiveSendOutcome {
            sent,
            abandoned: blocked,
            expired,
            revoked,
            ..
        } = server
            .send_live_frame(
                peer,
                SessionId::new(7),
                STREAM_ID,
                &frame,
                Sequence::new(0),
                deadline,
                &mailbox,
            )
            .unwrap();
        assert_eq!((sent, blocked, expired, revoked), (count, 0, 0, 0));
        let mut bytes = [0u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let mut reconstructed = Vec::new();
        for _ in 0..count {
            let (len, _) = receiver.recv_from(&mut bytes).unwrap();
            let envelope = decode_message(&bytes[..len]).unwrap();
            let Message::Video(packet) = envelope.message else {
                panic!("not video")
            };
            assert_eq!(packet.metadata, frame.metadata);
            reconstructed.extend_from_slice(packet.payload);
        }
        assert_eq!(reconstructed, frame.bytes);
        let expired_time = TimestampNs::new(ClockDomain::Pc, server_now.as_nanos() - 1);
        let super::LiveSendOutcome {
            sent,
            expired,
            revoked,
            ..
        } = server
            .send_live_frame(
                peer,
                SessionId::new(7),
                STREAM_ID,
                &frame,
                Sequence::new(50),
                expired_time,
                &mailbox,
            )
            .unwrap();
        assert_eq!((sent, expired, revoked), (0, count, 0));
        mailbox.revoke_spatial_revision();
        let super::LiveSendOutcome {
            sent,
            expired,
            revoked,
            ..
        } = server
            .send_live_frame(
                peer,
                SessionId::new(7),
                STREAM_ID,
                &frame,
                Sequence::new(100),
                deadline,
                &mailbox,
            )
            .unwrap();
        assert_eq!((sent, expired, revoked), (0, 0, count));
    }

    #[test]
    fn avc_admission_requires_mapping_and_conservative_target_lead() {
        let received_at = TimestampNs::new(ClockDomain::Pc, 100_000_000);
        let mut latest = crate::LatestTracking {
            packet: tracking(0),
            received_at,
            mapped_observed_at: None,
            estimated_uplink_transit: None,
            target_lead_ns: None,
            mapping_revision: None,
            mapping_uncertainty: None,
        };
        assert_eq!(
            avc_tracking_admission(latest, received_at, 8),
            AvcTrackingAdmission::NoMapping
        );
        latest.target_lead_ns = Some(15_000_000);
        latest.mapping_uncertainty = Some(DurationNs::new(2_000_000));
        assert_eq!(
            avc_tracking_admission(latest, received_at, 8),
            AvcTrackingAdmission::Ready(13_000_000)
        );
        assert_eq!(
            avc_tracking_admission(latest, received_at, 13),
            AvcTrackingAdmission::InsufficientLead(13_000_000)
        );
        assert_eq!(
            avc_tracking_admission(latest, TimestampNs::new(ClockDomain::Pc, 106_000_000), 8),
            AvcTrackingAdmission::InsufficientLead(7_000_000)
        );
        latest.target_lead_ns = Some(-1);
        assert_eq!(
            avc_tracking_admission(latest, received_at, 8),
            AvcTrackingAdmission::InsufficientLead(-2_000_001)
        );
        assert_eq!(
            avc_tracking_admission(latest, TimestampNs::new(ClockDomain::Pc, 99_000_000), 8),
            AvcTrackingAdmission::InvalidAge
        );
    }

    #[test]
    fn avc_conservative_lead_buckets_have_fixed_boundaries() {
        let mut buckets = [0; 5];
        for lead in [
            -1, 7_999_999, 8_000_000, 9_999_999, 10_000_000, 11_999_999, 12_000_000, 15_999_999,
            16_000_000,
        ] {
            record_avc_lead_bucket(&mut buckets, lead);
        }
        assert_eq!(buckets, [2, 2, 2, 2, 1]);
    }

    #[test]
    fn m7_process_requires_ready_rejects_stale_data_and_stops_finitely() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_millis(500), 4);
        config.handshake_timeout = Duration::from_millis(200);
        config.peer_timeout = Duration::from_millis(300);
        let server = M7SyntheticServer::bind(config).expect("localhost endpoints bind");
        let endpoints = server.endpoints();
        let server_thread = thread::spawn(move || server.run().expect("M7 server succeeds"));

        let stream = TcpStream::connect(endpoints.control).expect("control connects");
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT)
            .expect("client control wraps");
        send_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id: SessionId::new(0),
                message: Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version: current_version(),
                    client_name: "m7-process-test",
                    capabilities: synthetic_client_capabilities(),
                }),
            },
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .expect("client hello sends");

        let hello = receive_control(&mut control);
        let Message::ServerHello(hello) = hello.message else {
            panic!("expected ServerHello")
        };
        let session_id = hello.session_id;
        assert!(hello.capabilities.codecs.contains(CodecId::SYNTHETIC_LAB));

        let start = receive_control(&mut control);
        let Message::StreamStart(start) = start.message else {
            panic!("expected StreamStart")
        };
        assert_eq!(start.stream_id, STREAM_ID);
        assert_eq!(start.config_revision, CONFIG_REVISION);
        assert_eq!(start.initial_frame_id.get(), 1);
        assert!(synthetic_client_capabilities().supports(start.configuration));

        let wrong_stream = StreamId::new(STREAM_ID.get() + 1).unwrap();
        send_control_message(
            &mut control,
            session_id,
            Message::StreamReady(StreamReady {
                sequence: Sequence::new(1),
                stream_id: wrong_stream,
                config_revision: CONFIG_REVISION,
            }),
        );
        send_control_message(
            &mut control,
            session_id,
            Message::StreamReady(StreamReady {
                sequence: Sequence::new(2),
                stream_id: STREAM_ID,
                config_revision: CONFIG_REVISION,
            }),
        );
        // A repeated readiness message is harmless to the stream but remains
        // observable as unexpected control after the transition completed.
        send_control_message(
            &mut control,
            session_id,
            Message::StreamReady(StreamReady {
                sequence: Sequence::new(2),
                stream_id: STREAM_ID,
                config_revision: CONFIG_REVISION,
            }),
        );

        let udp = UdpSocket::bind(localhost()).expect("client UDP binds");
        udp.set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();

        // A validly encoded prior-session video datagram cannot establish the
        // UDP peer and cannot trigger a PC frame.
        let stale_session = SessionId::new(session_id.get().wrapping_add(1));
        let stale_payload = [7_u8; 1];
        let stale = VideoPacket {
            sequence: Sequence::new(0),
            stream_id: STREAM_ID,
            metadata: FrameMetadata {
                frame_id: snail_core::FrameId::new(99),
                config_revision: CONFIG_REVISION,
                source_time: TimestampNs::new(ClockDomain::Pc, 1),
                target_display_time: TimestampNs::new(ClockDomain::Headset, 2),
                render_pose_time: TimestampNs::new(ClockDomain::Headset, 2),
                render_pose: Pose::IDENTITY,
                reference_space_generation: 1,
                flags: FrameFlags::DISCARDABLE,
            },
            packet_index: 0,
            packet_count: 1,
            fragment_offset: 0,
            encoded_frame_len: 1,
            payload: &stale_payload,
        };
        send_datagram(
            &udp,
            endpoints.realtime,
            stale_session,
            Message::Video(stale),
        );

        for sequence in 0..3 {
            send_datagram(
                &udp,
                endpoints.realtime,
                session_id,
                Message::Tracking(tracking(sequence)),
            );
        }

        let mut seen_fragments = [[false; 4]; 3];
        let mut received_packets = 0_usize;
        while received_packets < 12 {
            let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let (received, peer) = udp.recv_from(&mut bytes).expect("video fragment arrives");
            assert_eq!(peer, endpoints.realtime);
            let envelope = decode_message(&bytes[..received]).expect("video decodes");
            assert_eq!(envelope.session_id, session_id);
            let Message::Video(packet) = envelope.message else {
                panic!("expected video")
            };
            let frame_index = usize::try_from(packet.metadata.frame_id.get() - 1).unwrap();
            assert!(frame_index < 3);
            assert_eq!(packet.stream_id, STREAM_ID);
            assert_eq!(packet.metadata.config_revision, CONFIG_REVISION);
            assert_eq!(packet.encoded_frame_len as usize, M7_SYNTHETIC_FRAME_BYTES);
            assert_eq!(packet.packet_count, 4);
            let packet_index = usize::from(packet.packet_index);
            assert!(!seen_fragments[frame_index][packet_index]);
            seen_fragments[frame_index][packet_index] = true;
            let offset = packet.fragment_offset as usize;
            assert!(packet
                .payload
                .iter()
                .enumerate()
                .all(|(index, byte)| *byte
                    == synthetic_byte(packet.metadata.frame_id, offset + index)));
            let source_tracking = tracking(u32::try_from(frame_index).unwrap());
            assert_eq!(
                packet.metadata.target_display_time,
                source_tracking.target_display_time
            );
            assert_eq!(packet.metadata.render_pose_time, source_tracking.pose_time);
            assert_eq!(packet.metadata.render_pose, source_tracking.head.pose);
            received_packets += 1;
        }
        assert!(seen_fragments.iter().flatten().all(|seen| *seen));

        send_control_message(
            &mut control,
            session_id,
            Message::KeyframeRequest(KeyframeRequest {
                sequence: Sequence::new(3),
                stream_id: STREAM_ID,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: snail_core::FrameId::new(3),
            }),
        );
        send_datagram(
            &udp,
            endpoints.realtime,
            session_id,
            Message::Tracking(tracking(3)),
        );
        for packet_index in 0..4 {
            let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let (received, _) = udp
                .recv_from(&mut bytes)
                .expect("recovery fragment arrives");
            let envelope = decode_message(&bytes[..received]).expect("recovery video decodes");
            let Message::Video(packet) = envelope.message else {
                panic!("expected recovery video")
            };
            assert_eq!(packet.packet_index, packet_index);
            assert_eq!(packet.metadata.frame_id.get(), 4);
            assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
        }

        let stop = receive_control(&mut control);
        assert!(matches!(
            stop.message,
            Message::StreamStop(message)
                if message.stream_id == STREAM_ID
                    && message.reason == snail_protocol::StreamStopReason::Requested
        ));
        send_control_message(
            &mut control,
            session_id,
            Message::Disconnect(Disconnect {
                sequence: Sequence::new(3),
                reason: DisconnectReason::Requested,
            }),
        );

        let report = server_thread.join().expect("server joins");
        assert_eq!(report.sessions_established, 1);
        let session = report.last_session.expect("session report exists");
        assert!(session.stream_ready);
        assert_eq!(session.invalid_control_frames, 2);
        assert_eq!(session.frames_attempted, 4);
        assert_eq!(session.frames_sent_complete, 4);
        assert_eq!(session.video_packets_sent, 16);
        assert_eq!(session.video_packet_would_block, 0);
        assert_eq!(session.first_frame_id, Some(1));
        assert_eq!(session.last_frame_id, Some(4));
        assert_eq!(session.keyframe_requests_received, 1);
        assert_eq!(session.recovery_keyframes_sent, 1);
        assert_eq!(session.end_reason, SessionEndReason::PeerRequested);
        assert_eq!(session.receiver.invalid_datagrams, 1);
        assert_eq!(session.receiver.tracking_accepted, 4);
    }

    #[test]
    fn deterministic_bytes_depend_on_stable_frame_identity_and_offset() {
        assert_eq!(synthetic_byte(snail_core::FrameId::new(1), 0), 31);
        assert_eq!(synthetic_byte(snail_core::FrameId::new(1), 1), 48);
        assert_ne!(
            synthetic_byte(snail_core::FrameId::new(1), 99),
            synthetic_byte(snail_core::FrameId::new(2), 99)
        );
    }

    #[test]
    fn avc_profile_is_explicit_bounded_and_not_synthetic() {
        let source = super::VideoSourceProfile::AvcFixture;
        assert!(source.capabilities().codecs.contains(CodecId::AVC));
        assert!(!source
            .capabilities()
            .codecs
            .contains(CodecId::SYNTHETIC_LAB));
        assert!(!synthetic_client_capabilities().supports(source.configuration()));
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        config.source = source;
        assert!(config.validate().is_ok());
        config.min_avc_send_lead_ms = 7;
        assert!(config.validate().is_err());
        config.min_avc_send_lead_ms = 16;
        assert!(config.validate().is_ok());
        config.min_avc_send_lead_ms = 17;
        assert!(config.validate().is_err());
        config.min_avc_send_lead_ms = 8;

        let mut pcvr_cfg =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        pcvr_cfg.source = super::VideoSourceProfile::PcvrAvcSbs;
        pcvr_cfg.min_avc_send_lead_ms = 1;
        assert!(pcvr_cfg.validate().is_err());
        pcvr_cfg.min_avc_send_lead_ms = 2;
        assert!(pcvr_cfg.validate().is_ok());
        pcvr_cfg.min_avc_send_lead_ms = 4;
        assert!(pcvr_cfg.validate().is_ok());
        pcvr_cfg.min_avc_send_lead_ms = 17;
        assert!(pcvr_cfg.validate().is_err());
        config.frame_count = 18_000;
        assert!(config.validate().is_ok());
        config.frame_count = 18_001;
        assert!(config.validate().is_err());
        config.frame_count = 8;
        config.impairment = super::SyntheticImpairment::Qualification;
        assert!(config.validate().is_err());
        config.impairment = super::SyntheticImpairment::AvcQualification;
        assert!(config.validate().is_ok());
        config.impairment = super::SyntheticImpairment::AvcLateFrame;
        assert!(config.validate().is_ok());
        config.impairment = super::SyntheticImpairment::AvcDeferredRecovery;
        assert!(config.validate().is_err());
        config.impairment = super::SyntheticImpairment::AvcWholeFrameLoss;
        assert!(config.validate().is_err());
        config.source = super::VideoSourceProfile::AvcDependent;
        assert!(config.validate().is_ok());
        config.frame_count = 7;
        assert!(config.validate().is_err());
        config.frame_count = 8;
        assert!(config.validate().is_ok());
        config.impairment = super::SyntheticImpairment::AvcRecoveryChurn;
        assert!(config.validate().is_err());
        config.frame_count = 13;
        assert!(config.validate().is_err());
        config.frame_count = 14;
        assert!(config.validate().is_err());
        config.frame_count = 15;
        assert!(config.validate().is_ok());
        config.impairment = super::SyntheticImpairment::AvcRecoveryRetry;
        assert!(config.validate().is_err());
        config.frame_count = 23;
        assert!(config.validate().is_err());
        config.frame_count = 24;
        assert!(config.validate().is_ok());
        config.source = super::VideoSourceProfile::AvcFixture;
        assert!(config.validate().is_err());
        config.source = super::VideoSourceProfile::Synthetic;
        assert!(config.validate().is_err());

        // Live PCVR runs continuously (e.g. 1 hour at 90 Hz) without finite 18,000-frame replay bounds.
        let mut live =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(3600), 324_000);
        live.source = super::VideoSourceProfile::PcvrAvcSbs;
        assert!(live.validate().is_ok());
        live.impairment = super::SyntheticImpairment::AvcQualification;
        assert!(live.validate().is_err());
        live.impairment = super::SyntheticImpairment::None;
        live.frame_count = 0;
        assert!(live.validate().is_err());
    }

    #[test]
    fn avc_recovery_retry_faults_are_bounded_and_repeat_requests_do_not_reset_delay() {
        let omitted: Vec<u64> = (1..=20)
            .filter(|frame_id| super::is_recovery_retry_loss_frame(*frame_id))
            .collect();
        assert_eq!(omitted, [5, 7, 9, 11, 13, 15]);

        let mut force_keyframe = false;
        let mut deferred_frames_remaining = 0;
        super::record_keyframe_request(
            super::SyntheticImpairment::AvcRecoveryRetry,
            &mut force_keyframe,
            &mut deferred_frames_remaining,
            0,
        );
        assert!(force_keyframe);
        assert_eq!(
            deferred_frames_remaining,
            super::AVC_RECOVERY_RETRY_DELAYED_P_FRAMES
        );

        let forced_units: Vec<usize> = (0..super::AVC_DEPENDENT_UNIT_COUNT)
            .map(|next_index| {
                super::recovery_retry_unit_index(
                    super::SyntheticImpairment::AvcRecoveryRetry,
                    force_keyframe,
                    deferred_frames_remaining,
                    next_index,
                )
            })
            .collect();
        assert!(forced_units.iter().all(|index| (1..=7).contains(index)));

        deferred_frames_remaining = 4;
        super::record_keyframe_request(
            super::SyntheticImpairment::AvcRecoveryRetry,
            &mut force_keyframe,
            &mut deferred_frames_remaining,
            0,
        );
        assert_eq!(deferred_frames_remaining, 4);

        force_keyframe = false;
        deferred_frames_remaining = 0;
        super::record_keyframe_request(
            super::SyntheticImpairment::AvcRecoveryRetry,
            &mut force_keyframe,
            &mut deferred_frames_remaining,
            1,
        );
        assert!(force_keyframe);
        assert_eq!(deferred_frames_remaining, 0);
    }

    #[test]
    fn avc_packetization_preserves_every_fixture_byte_and_frame_identity() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        config.source = super::VideoSourceProfile::AvcFixture;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let socket = UdpSocket::bind(localhost()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let units = snail_codec::parse_annex_b_access_units::<8>(super::AVC_BYTES).unwrap();
        let mut sequence = Sequence::new(0);
        for index in 0..16 {
            let unit = units.bytes(super::AVC_BYTES, index % 8).unwrap();
            let frame_id = snail_core::FrameId::new(index as u64 + 1);
            let sent = server
                .send_synthetic_frame(
                    socket.local_addr().unwrap(),
                    SessionId::new(42),
                    frame_id,
                    sequence,
                    tracking(index as u32),
                    index == 15,
                    false,
                    index % 8,
                )
                .unwrap();
            assert_eq!(sent.packets_would_block, 0);
            let mut reconstructed = Vec::new();
            for packet_index in 0..unit.len().div_ceil(super::FRAGMENT_DATA_BYTES) {
                let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                let received = socket.recv(&mut bytes).unwrap();
                assert!(received <= 1200);
                let envelope = decode_message(&bytes[..received]).unwrap();
                assert_eq!(envelope.session_id, SessionId::new(42));
                let Message::Video(packet) = envelope.message else {
                    panic!("expected video")
                };
                assert_eq!(packet.metadata.frame_id, frame_id);
                assert_eq!(packet.packet_index as usize, packet_index);
                assert_eq!(packet.fragment_offset as usize, reconstructed.len());
                assert_eq!(packet.encoded_frame_len as usize, unit.len());
                assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
                assert_eq!(
                    packet.metadata.flags.contains(FrameFlags::END_OF_STREAM),
                    index == 15
                );
                reconstructed.extend_from_slice(packet.payload);
            }
            assert_eq!(reconstructed, unit);
            sequence = sent.next_sequence;
        }
    }

    #[test]
    fn dependent_avc_units_have_true_idr_and_reference_flags() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 16);
        config.source = super::VideoSourceProfile::AvcDependent;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let socket = UdpSocket::bind(localhost()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        let units =
            snail_codec::parse_annex_b_access_units::<16>(super::AVC_DEPENDENT_BYTES).unwrap();
        assert_eq!(units.len(), 16);
        for index in 0..16 {
            let unit = units.bytes(super::AVC_DEPENDENT_BYTES, index).unwrap();
            let sent = server
                .send_synthetic_frame(
                    socket.local_addr().unwrap(),
                    SessionId::new(42),
                    snail_core::FrameId::new(index as u64 + 1),
                    Sequence::new(0),
                    tracking(index as u32),
                    index == 15,
                    false,
                    index,
                )
                .unwrap();
            assert_eq!(sent.packets_would_block, 0);
            let mut reconstructed = Vec::new();
            for _ in 0..unit.len().div_ceil(super::FRAGMENT_DATA_BYTES) {
                let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                let received = socket.recv(&mut bytes).unwrap();
                let envelope = decode_message(&bytes[..received]).unwrap();
                let Message::Video(packet) = envelope.message else {
                    panic!("expected video")
                };
                assert_eq!(
                    packet.metadata.flags.contains(FrameFlags::KEYFRAME),
                    index.is_multiple_of(8)
                );
                assert!(packet.metadata.flags.contains(FrameFlags::REFERENCE_FRAME));
                reconstructed.extend_from_slice(packet.payload);
            }
            assert_eq!(reconstructed, unit);
        }
    }

    #[test]
    fn whole_reference_frame_fault_sends_no_fragment_of_frame_five() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        config.source = super::VideoSourceProfile::AvcDependent;
        config.impairment = super::SyntheticImpairment::AvcWholeFrameLoss;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let socket = UdpSocket::bind(localhost()).unwrap();
        let unit = server
            .avc_units
            .unwrap()
            .bytes(super::AVC_DEPENDENT_BYTES, 4)
            .unwrap();
        let sent = server
            .send_synthetic_frame(
                socket.local_addr().unwrap(),
                SessionId::new(42),
                snail_core::FrameId::new(5),
                Sequence::new(0),
                tracking(5),
                false,
                false,
                4,
            )
            .unwrap();
        assert_eq!(sent.packets_sent, 0);
        assert_eq!(
            sent.packets_omitted as usize,
            unit.len().div_ceil(super::FRAGMENT_DATA_BYTES)
        );
    }

    #[test]
    fn recovery_churn_impairment_repeats_whole_reference_losses_between_idrs() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 23);
        config.source = super::VideoSourceProfile::AvcDependent;
        config.impairment = super::SyntheticImpairment::AvcRecoveryChurn;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let socket = UdpSocket::bind(localhost()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();

        for (frame_id, unit_index, omit) in [
            (5, 4, true),
            (6, 0, false),
            (13, 7, true),
            (14, 0, false),
            (21, 7, true),
            (22, 0, false),
        ] {
            let unit = server
                .avc_units
                .unwrap()
                .bytes(super::AVC_DEPENDENT_BYTES, unit_index)
                .unwrap();
            let expected_packets = unit.len().div_ceil(super::FRAGMENT_DATA_BYTES);
            let sent = server
                .send_synthetic_frame(
                    socket.local_addr().unwrap(),
                    SessionId::new(42),
                    snail_core::FrameId::new(frame_id),
                    Sequence::new(frame_id as u32 * 8),
                    tracking(frame_id as u32),
                    false,
                    !omit,
                    unit_index,
                )
                .unwrap();

            if omit {
                assert_eq!(sent.packets_sent, 0, "frame {frame_id} is wholly omitted");
                assert_eq!(sent.packets_omitted as usize, expected_packets);
                assert!(matches!(
                    socket.recv_from(&mut [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES]),
                    Err(error)
                        if matches!(error.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut)
                ));
            } else {
                assert_eq!(sent.packets_sent as usize, expected_packets);
                assert!(sent.recovery_keyframe_sent);
                for _ in 0..expected_packets {
                    let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                    let (received, _) = socket.recv_from(&mut bytes).unwrap();
                    let envelope = decode_message(&bytes[..received]).unwrap();
                    let Message::Video(packet) = envelope.message else {
                        panic!("expected recovery video")
                    };
                    assert_eq!(packet.metadata.frame_id.get(), frame_id);
                    assert!(packet.metadata.flags.contains(FrameFlags::KEYFRAME));
                }
            }
        }
    }

    #[test]
    fn avc_qualification_omits_one_fragment_and_reorders_without_truncating() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        config.source = super::VideoSourceProfile::AvcFixture;
        config.impairment = super::SyntheticImpairment::AvcQualification;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let socket = UdpSocket::bind(localhost()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(300)))
            .unwrap();
        for frame_number in [5_u64, 8] {
            let unit_index = (frame_number - 1) as usize;
            let unit = server
                .avc_units
                .unwrap()
                .bytes(super::AVC_BYTES, unit_index)
                .unwrap();
            let fragment_count = unit.len().div_ceil(super::FRAGMENT_DATA_BYTES);
            assert!(fragment_count >= 2);
            let sent = server
                .send_synthetic_frame(
                    socket.local_addr().unwrap(),
                    SessionId::new(42),
                    snail_core::FrameId::new(frame_number),
                    Sequence::new(100),
                    tracking(frame_number as u32),
                    false,
                    false,
                    unit_index,
                )
                .unwrap();
            assert_eq!(sent.packets_would_block, 0);
            let expected: Vec<usize> = if frame_number == 5 {
                (0..fragment_count).filter(|index| *index != 1).collect()
            } else {
                [1, 0, 0].into_iter().chain(2..fragment_count).collect()
            };
            assert_eq!(sent.packets_sent as usize, expected.len());
            assert_eq!(sent.packets_omitted, u64::from(frame_number == 5));
            assert_eq!(sent.duplicate_packets_sent, u64::from(frame_number == 8));
            for expected_index in expected {
                let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
                let received = socket.recv(&mut bytes).unwrap();
                let envelope = decode_message(&bytes[..received]).unwrap();
                let Message::Video(packet) = envelope.message else {
                    panic!("expected video")
                };
                assert_eq!(packet.packet_index as usize, expected_index);
                let offset = expected_index * super::FRAGMENT_DATA_BYTES;
                assert_eq!(
                    packet.payload,
                    &unit[offset..unit.len().min(offset + super::FRAGMENT_DATA_BYTES)]
                );
            }
        }
    }

    #[test]
    fn avc_handshake_rejects_m7_and_advertises_only_avc_to_compatible_peer() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 8);
        config.source = super::VideoSourceProfile::AvcFixture;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        for compatible in [false, true] {
            let stream = TcpStream::connect(server.endpoints().control).unwrap();
            let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
            let capabilities = if compatible {
                config.source.capabilities()
            } else {
                synthetic_client_capabilities()
            };
            send_control_message(
                &mut control,
                SessionId::new(0),
                Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version: current_version(),
                    client_name: "finite-avc-test",
                    capabilities,
                }),
            );
            let (stream, peer) = server.listener.accept().unwrap();
            let result = server.handshake(stream, peer, Instant::now());
            if compatible {
                assert!(result.is_ok());
                let envelope = receive_control(&mut control);
                let Message::ServerHello(hello) = envelope.message else {
                    panic!("expected hello")
                };
                assert!(hello.capabilities.codecs.contains(CodecId::AVC));
                assert!(!hello.capabilities.codecs.contains(CodecId::SYNTHETIC_LAB));
            } else {
                assert!(matches!(result, Err(super::HandshakeError::Rejected)));
            }
        }
    }

    fn synthetic_client_capabilities() -> EndpointCapabilities {
        EndpointCapabilities {
            limits: Capabilities::new(64, 64, 90_000, 1_000_000).unwrap(),
            codecs: CodecSet::EMPTY.with(CodecId::SYNTHETIC_LAB),
            features: CapabilityFlags::HEAD_POSE.union(CapabilityFlags::PRIMARY_CONTROLLER_POSE),
        }
    }

    fn tracking(sequence: u32) -> TrackingPacket {
        let observed = 1_000_000_000 + u64::from(sequence) * 10_000_000;
        TrackingPacket {
            sequence: Sequence::new(sequence),
            observed_time: TimestampNs::new(ClockDomain::Headset, observed),
            pose_time: TimestampNs::new(ClockDomain::Headset, observed + 1_000_000),
            target_display_time: TimestampNs::new(ClockDomain::Headset, observed + 2_000_000),
            reference_space_generation: Some(1),
            head: TrackedPose {
                pose: Pose {
                    position: [sequence as f32, 0.0, 0.0],
                    ..Pose::IDENTITY
                },
                flags: PoseFlags::POSITION_VALID.union(PoseFlags::ORIENTATION_VALID),
            },
            controllers: [None, None],
        }
    }

    fn send_control_message(
        control: &mut TcpControlStream,
        session_id: SessionId,
        message: Message<'_>,
    ) {
        send_control(
            control,
            Envelope {
                version: current_version(),
                session_id,
                message,
            },
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .expect("control message sends");
    }

    fn receive_control(control: &mut TcpControlStream) -> Envelope<'static> {
        let started = Instant::now();
        loop {
            assert!(started.elapsed() < Duration::from_secs(2));
            match control.try_receive().expect("control receive succeeds") {
                ControlReceiveOutcome::Frame(frame) => {
                    let decoded = decode_message(frame).expect("control frame decodes");
                    // All control messages used by this test are fully owned.
                    return match decoded.message {
                        Message::ServerHello(value) => Envelope {
                            version: decoded.version,
                            session_id: decoded.session_id,
                            message: Message::ServerHello(value),
                        },
                        Message::StreamStart(value) => Envelope {
                            version: decoded.version,
                            session_id: decoded.session_id,
                            message: Message::StreamStart(value),
                        },
                        Message::StreamStop(value) => Envelope {
                            version: decoded.version,
                            session_id: decoded.session_id,
                            message: Message::StreamStop(value),
                        },
                        Message::DesktopLayerStream(value) => Envelope {
                            version: decoded.version,
                            session_id: decoded.session_id,
                            message: Message::DesktopLayerStream(value),
                        },
                        _ => panic!("unexpected control message"),
                    };
                }
                ControlReceiveOutcome::WouldBlock => thread::yield_now(),
            }
        }
    }

    fn send_datagram(
        socket: &UdpSocket,
        target: SocketAddr,
        session_id: SessionId,
        message: Message<'_>,
    ) {
        let mut bytes = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let written = encode_message(
            &Envelope {
                version: current_version(),
                session_id,
                message,
            },
            &mut bytes,
        )
        .expect("datagram encodes");
        assert_eq!(socket.send_to(&bytes[..written], target).unwrap(), written);
    }

    #[test]
    fn dynamic_pcvr_reconfigures_stream_live_without_ending_session() {
        use snail_core::FrameId;
        use snail_protocol::{ClockSyncComplete, ClockSyncRequest, StreamReady};
        use snail_runtime::{RuntimeTracking, TrackingSink, TrackingSubmit};
        use std::sync::{Arc, Condvar, Mutex};

        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(5), 10);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        config.handshake_timeout = Duration::from_secs(2);
        config.peer_timeout = Duration::from_secs(2);
        let server = M7SyntheticServer::bind(config).unwrap();
        let endpoints = server.endpoints();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let ctrl =
            crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
                .unwrap();

        let latest_tracking = Arc::new((Mutex::new(None::<RuntimeTracking>), Condvar::new()));
        struct SharedSink(Arc<(Mutex<Option<RuntimeTracking>>, Condvar)>);
        impl TrackingSink for SharedSink {
            fn try_submit_tracking(&mut self, tracking: RuntimeTracking) -> TrackingSubmit {
                let (lock, cvar) = &*self.0;
                *lock.lock().unwrap() = Some(tracking);
                cvar.notify_all();
                TrackingSubmit::Accepted
            }
            fn clear_tracking(&mut self) {}
        }
        impl crate::LiveTrackingSink for SharedSink {}

        let wait_tracking = |seq: u32| {
            let (lock, cvar) = &*latest_tracking;
            let guard = lock.lock().unwrap();
            let (guard, _) = cvar
                .wait_timeout_while(guard, Duration::from_secs(2), |slot| {
                    slot.is_none_or(|t| t.sequence != seq)
                })
                .unwrap();
            let track = guard
                .filter(|t| t.sequence == seq)
                .unwrap_or_else(|| panic!("timed out waiting for tracking sequence {seq}"));
            track
        };

        let srv_mailbox = mailbox.clone();
        let srv_ctrl = ctrl.clone();
        let srv_tracking = latest_tracking.clone();
        let server_thread = std::thread::spawn(move || {
            let mut sink = SharedSink(srv_tracking);
            server
                .run_with_dynamic_pcvr(&mut sink, srv_mailbox, srv_ctrl)
                .unwrap()
        });

        let stream = TcpStream::connect(endpoints.control).unwrap();
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        send_control_message(
            &mut control,
            SessionId::new(0),
            Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: current_version(),
                client_name: "dynamic-pcvr-test",
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features: CapabilityFlags::HEAD_POSE,
                },
            }),
        );

        let hello = receive_control(&mut control);
        let Message::ServerHello(server_hello) = hello.message else {
            panic!("expected ServerHello");
        };
        let sid = server_hello.session_id;
        assert!(server_hello.capabilities.limits.max_width_pixels() >= 2560);

        let start1_env = receive_control(&mut control);
        assert_eq!(start1_env.session_id, sid);
        let Message::StreamStart(start1) = start1_env.message else {
            panic!("expected StreamStart 1");
        };
        assert_eq!(start1.stream_id.get(), 1);
        assert_eq!(start1.config_revision, 1);
        send_control_message(
            &mut control,
            sid,
            Message::StreamReady(StreamReady {
                sequence: start1.sequence,
                stream_id: start1.stream_id,
                config_revision: start1.config_revision,
            }),
        );

        let udp = UdpSocket::bind(localhost()).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(2))).unwrap();

        // Calibrate clock sync so live tracking maps into PC clock domain.
        for seq in 0_u32..4 {
            let t1_ns = snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos();
            let t1 = TimestampNs::new(ClockDomain::Headset, t1_ns);
            send_datagram(
                &udp,
                endpoints.realtime,
                sid,
                Message::ClockSyncRequest(ClockSyncRequest {
                    sequence: Sequence::new(seq),
                    t1,
                }),
            );
            let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let resp = loop {
                let (len, _) = udp.recv_from(&mut buf).unwrap();
                let env = decode_message(&buf[..len]).unwrap();
                if let Message::ClockSyncResponse(r) = env.message {
                    break r;
                }
            };
            let t4_ns = snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos();
            send_datagram(
                &udp,
                endpoints.realtime,
                sid,
                Message::ClockSyncComplete(ClockSyncComplete {
                    sequence: resp.sequence,
                    t1: resp.t1,
                    t2: resp.t2,
                    t3: resp.t3,
                    t4: TimestampNs::new(ClockDomain::Headset, t4_ns),
                }),
            );
        }

        // Send a fresh tracked sample with comfortable lead within live_pcvr_policy (max 200ms).
        let send_track = |seq: u32| {
            let now_ns = snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos();
            let mut pkt = tracking(seq);
            pkt.observed_time = TimestampNs::new(ClockDomain::Headset, now_ns);
            pkt.pose_time = TimestampNs::new(ClockDomain::Headset, now_ns);
            pkt.target_display_time = TimestampNs::new(ClockDomain::Headset, now_ns + 150_000_000);
            pkt.head.flags = PoseFlags::POSITION_VALID
                .union(PoseFlags::POSITION_TRACKED)
                .union(PoseFlags::ORIENTATION_VALID)
                .union(PoseFlags::ORIENTATION_TRACKED)
                .union(PoseFlags::TRACKED);
            send_datagram(&udp, endpoints.realtime, sid, Message::Tracking(pkt));
        };
        send_track(10);

        let rt = wait_tracking(10);

        let make_live_frame = |fid: u64, rev: u32, track: RuntimeTracking| {
            let mut f = crate::live_video::tests::frame(fid);
            f.metadata.config_revision = rev;
            f.metadata.source_time = snail_local_ipc::SystemMonotonicClock.now().unwrap();
            f.metadata.render_pose = track.source.head.pose;
            f.metadata.render_pose_time = track.source.pose_time;
            f.metadata.target_display_time = track.source.target_display_time;
            f.metadata.reference_space_generation = track.reference_space_generation().get();
            f.render_tracking = track;
            f
        };

        // Publish phase-1 frame on rev=1 -> Quest receives VideoPacket with stream_id=1.
        assert!(mailbox.publish_blocking(make_live_frame(1, 1, rt)));
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let pkt1 = loop {
            let (len, _) = udp.recv_from(&mut buf).unwrap();
            let env = decode_message(&buf[..len]).unwrap();
            if let Message::Video(p) = env.message {
                break p;
            }
        };
        assert_eq!(pkt1.stream_id.get(), 1);
        assert_eq!(pkt1.metadata.config_revision, 1);

        // Request live dynamic resize to 1280x720 per eye (2560x720 SBS) on SAME SessionId!
        ctrl.request_reconfigure(1280, 720, 90_000, 12_000_000, FrameId::new(2), false)
            .unwrap();
        let start2_env = receive_control(&mut control);
        assert_eq!(start2_env.session_id, sid);
        let Message::StreamStart(start2) = start2_env.message else {
            panic!("expected StreamStart 2");
        };
        assert_eq!(start2.stream_id.get(), 2);
        assert_eq!(start2.config_revision, 2);
        assert_eq!(start2.configuration.stream.width_pixels(), 2560);
        assert_eq!(start2.configuration.stream.height_pixels(), 720);

        send_control_message(
            &mut control,
            sid,
            Message::StreamReady(StreamReady {
                sequence: start2.sequence,
                stream_id: start2.stream_id,
                config_revision: start2.config_revision,
            }),
        );
        assert!(
            ctrl.wait_confirmed_stream((start2.stream_id, 2), Duration::from_secs(2)),
            "timed out waiting for stream revision 2 confirmation"
        );

        // Refresh tracking sample & verify stale rev=1 frame is dropped while rev=2 succeeds!
        send_track(11);
        let rt2 = wait_tracking(11);
        assert!(mailbox.publish_blocking(make_live_frame(2, 1, rt2)));
        assert!(
            mailbox.wait_until_taken(2, Duration::from_secs(2)),
            "timed out waiting for server to consume stale rev=1 frame"
        );
        send_track(12);
        let rt3 = wait_tracking(12);
        assert!(mailbox.publish_blocking(make_live_frame(3, 2, rt3)));

        let pkt2 = loop {
            let (len, _) = udp.recv_from(&mut buf).unwrap();
            let env = decode_message(&buf[..len]).unwrap();
            if let Message::Video(p) = env.message {
                if p.metadata.frame_id.get() == 3 {
                    break p;
                }
            }
        };
        assert_eq!(pkt2.stream_id.get(), 2);
        assert_eq!(pkt2.metadata.config_revision, 2);

        send_control_message(
            &mut control,
            sid,
            Message::Disconnect(Disconnect {
                sequence: Sequence::new(99),
                reason: DisconnectReason::Requested,
            }),
        );
        // Wait for the server to process Disconnect and close the control stream
        // before stopping the mailbox to exit the outer accept loop.
        let disconnect_deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < disconnect_deadline {
            match control.try_receive() {
                Ok(ControlReceiveOutcome::WouldBlock) => thread::yield_now(),
                Ok(ControlReceiveOutcome::Frame(_)) => {}
                Err(_) => break,
            }
        }
        mailbox.stop();
        let report = server_thread.join().unwrap();
        assert_eq!(report.sessions_established, 1);
        let ses = report.last_session.unwrap();
        assert_eq!(ses.live_video.invalid_drops, 1);
        assert_eq!(ses.frames_sent_complete, 2);
    }

    /// Owned copy of a received settings message.
    fn receive_settings(control: &mut TcpControlStream) -> crate::control::SettingsReply {
        use crate::control::SettingsReply;
        let started = Instant::now();
        loop {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "no settings reply"
            );
            match control.try_receive().expect("control receive succeeds") {
                ControlReceiveOutcome::Frame(frame) => {
                    match decode_message(frame)
                        .expect("control frame decodes")
                        .message
                    {
                        Message::SettingsSnapshot(snapshot) => {
                            return SettingsReply::Snapshot {
                                revision: snapshot.revision,
                                settings: snapshot.settings.iter().collect(),
                            }
                        }
                        Message::SettingsResult(result) => {
                            return SettingsReply::Result {
                                update_sequence: result.update_sequence,
                                revision: result.revision,
                                results: result.results.iter().collect(),
                            }
                        }
                        other => panic!("unexpected control message {other:?}"),
                    }
                }
                ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    /// Records stream changes; the settings tests only need the outcome.
    #[derive(Default)]
    struct SettingsRecorder(Vec<String>);

    impl crate::control::StreamControl for SettingsRecorder {
        fn restart_stream(
            &mut self,
            w: u32,
            h: u32,
            mhz: u32,
            bps: u32,
            codec: crate::control::CodecPreference,
        ) -> Result<bool, String> {
            self.0
                .push(format!("restart {w}x{h}@{mhz} {bps} {}", codec.name()));
            Ok(true)
        }
        fn set_bitrate(&mut self, bps: u32) -> Result<u32, String> {
            self.0.push(format!("bitrate {bps}"));
            Ok(bps)
        }
        fn set_abr(&mut self, enabled: bool) -> Result<(), String> {
            self.0.push(format!("abr {enabled}"));
            Ok(())
        }
        fn set_resample(&mut self, _: crate::ResampleQuality) -> Result<(), String> {
            Ok(())
        }
        fn set_sharpness(&mut self, _: u8) -> Result<(), String> {
            Ok(())
        }
        fn set_drs_bounds(&mut self, _: u16, _: u16) -> Result<(), String> {
            Ok(())
        }
        fn set_manual_scale(&mut self, _: u16) -> Result<(), String> {
            Ok(())
        }
        fn set_auto_drs(&mut self, _: bool) -> Result<(), String> {
            Ok(())
        }
        fn set_ssw(&mut self, _: crate::SswMode, _: u32) -> Result<(), String> {
            Ok(())
        }
    }

    /// A dynamic PCVR server with a settings link, and the applier thread
    /// that serves it (what `pcvr-zero-copy` runs, minus the encoder).
    struct SettingsLoopback {
        endpoints: super::SyntheticBoundEndpoints,
        server: thread::JoinHandle<super::SyntheticServerReport>,
        host: thread::JoinHandle<(crate::control::ControlApplier, SettingsRecorder)>,
        stop_host: std::sync::Arc<std::sync::atomic::AtomicBool>,
        change_abr: std::sync::Arc<std::sync::atomic::AtomicBool>,
        session_active: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl SettingsLoopback {
        fn start() -> Self {
            Self::start_with(None)
        }

        fn start_with(desktop: Option<std::sync::Arc<crate::DesktopLink>>) -> Self {
            Self::start_full(desktop, None)
        }

        fn start_full(
            desktop: Option<std::sync::Arc<crate::DesktopLink>>,
            body: Option<std::sync::Arc<crate::BodyControl>>,
        ) -> Self {
            Self::start_tracking(desktop, body, None)
        }

        fn start_tracking(
            desktop: Option<std::sync::Arc<crate::DesktopLink>>,
            body: Option<std::sync::Arc<crate::BodyControl>>,
            tracking: Option<std::sync::Arc<crate::tracking::TrackingControl>>,
        ) -> Self {
            use std::sync::atomic::{AtomicBool, Ordering};
            use std::sync::Arc;

            let mut config =
                SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(2), 10);
            config.source = super::VideoSourceProfile::PcvrAvcSbs;
            config.handshake_timeout = Duration::from_millis(800);
            config.peer_timeout = Duration::from_secs(2);
            let (mut host, session) = crate::control::settings_link();
            let session_active = Arc::new(AtomicBool::new(false));
            let mut server = M7SyntheticServer::bind(config)
                .unwrap()
                .with_settings(session)
                .with_session_indicator(Arc::clone(&session_active));
            if let Some(desktop) = desktop {
                server = server.with_desktop(desktop);
            }
            if let Some(body) = body {
                server = server.with_body(body);
            }
            if let Some(tracking) = tracking {
                server = server.with_tracking(tracking);
            }
            let endpoints = server.endpoints();
            let mailbox = crate::LiveVideoMailbox::default();
            assert!(mailbox.activate_spatial_revision(1));
            let ctrl =
                crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
                    .unwrap();
            let server = thread::spawn(move || {
                struct NoSink;
                impl snail_runtime::TrackingSink for NoSink {
                    fn try_submit_tracking(
                        &mut self,
                        _: snail_runtime::RuntimeTracking,
                    ) -> snail_runtime::TrackingSubmit {
                        snail_runtime::TrackingSubmit::Accepted
                    }
                    fn clear_tracking(&mut self) {}
                }
                impl crate::LiveTrackingSink for NoSink {}
                server
                    .run_with_dynamic_pcvr(&mut NoSink, mailbox, ctrl)
                    .unwrap()
            });
            let stop_host = Arc::new(AtomicBool::new(false));
            let change_abr = Arc::new(AtomicBool::new(false));
            let (stop, abr) = (Arc::clone(&stop_host), Arc::clone(&change_abr));
            let host = thread::spawn(move || {
                let mut applier =
                    crate::control::ControlApplier::new(crate::control::ServerSettings::default());
                let mut stream = SettingsRecorder::default();
                while !stop.load(Ordering::Acquire) {
                    // Stands in for an operator typing `abr off` on stdin.
                    if abr.swap(false, Ordering::AcqRel) {
                        applier.apply(
                            &[crate::control::SettingChange::new(
                                crate::control::SettingKey::Abr,
                                crate::control::SettingValue::Bool(false),
                            )],
                            &mut stream,
                        );
                    }
                    host.serve(&mut applier, &mut stream);
                    thread::sleep(Duration::from_millis(1));
                }
                (applier, stream)
            });
            Self {
                endpoints,
                server,
                host,
                stop_host,
                change_abr,
                session_active,
            }
        }

        /// Handshakes at `version` with `features` and confirms the stream.
        fn connect(
            &self,
            version: snail_protocol::ProtocolVersion,
            features: CapabilityFlags,
        ) -> (TcpControlStream, SessionId, CapabilityFlags) {
            let stream = TcpStream::connect(self.endpoints.control).unwrap();
            let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
            send_versioned(
                &mut control,
                version,
                SessionId::new(0),
                Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version,
                    client_name: "settings-test",
                    capabilities: EndpointCapabilities {
                        limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                        codecs: CodecSet::EMPTY.with(CodecId::AVC),
                        features,
                    },
                }),
            );
            let Message::ServerHello(hello) = receive_control(&mut control).message else {
                panic!("expected ServerHello");
            };
            assert_eq!(hello.accepted_version, version);
            let session_id = hello.session_id;
            let negotiated = features.intersection(hello.capabilities.features);
            let Message::StreamStart(start) = receive_control(&mut control).message else {
                panic!("expected StreamStart");
            };
            send_versioned(
                &mut control,
                version,
                session_id,
                Message::StreamReady(StreamReady {
                    sequence: start.sequence,
                    stream_id: start.stream_id,
                    config_revision: start.config_revision,
                }),
            );
            (control, session_id, negotiated)
        }

        fn finish(
            self,
            mut control: TcpControlStream,
            version: snail_protocol::ProtocolVersion,
            session_id: SessionId,
        ) -> (
            super::SyntheticSessionReport,
            crate::control::ControlApplier,
            SettingsRecorder,
        ) {
            send_versioned(
                &mut control,
                version,
                session_id,
                Message::Disconnect(Disconnect {
                    sequence: Sequence::new(99),
                    reason: DisconnectReason::Requested,
                }),
            );
            let report = self.server.join().unwrap();
            self.stop_host
                .store(true, std::sync::atomic::Ordering::Release);
            let (applier, stream) = self.host.join().unwrap();
            (report.last_session.unwrap(), applier, stream)
        }
    }

    fn send_versioned(
        control: &mut TcpControlStream,
        version: snail_protocol::ProtocolVersion,
        session_id: SessionId,
        message: Message<'_>,
    ) {
        send_control(
            control,
            Envelope {
                version,
                session_id,
                message,
            },
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .expect("control message sends");
    }

    #[test]
    fn session_indicator_follows_the_headset_session() {
        use std::sync::atomic::Ordering;

        let loopback = SettingsLoopback::start();
        let active = std::sync::Arc::clone(&loopback.session_active);
        assert!(!active.load(Ordering::Acquire));
        let version = current_version();
        let (control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
        assert!(active.load(Ordering::Acquire), "busy while streaming");
        let (report, _, _) = loopback.finish(control, version, sid);
        assert!(report.stream_ready);
        assert!(!active.load(Ordering::Acquire), "idle after the session");
    }

    #[test]
    fn desktop_sessions_list_monitors_and_take_source_selections() {
        use snail_protocol::SourceSelect;
        use std::sync::Arc;

        let link = Arc::new(crate::DesktopLink::default());
        let monitor = |id, name: &str| crate::DesktopSource {
            id,
            width: 1_920,
            height: 1_080,
            refresh_millihz: 144_000,
            name: name.into(),
        };
        link.publish(vec![monitor(42, "DP-1"), monitor(43, "HDMI-A-1")], Some(42));
        let loopback = SettingsLoopback::start_with(Some(Arc::clone(&link)));
        let version = current_version();
        let (mut control, sid, negotiated) = loopback.connect(
            version,
            CapabilityFlags::HEAD_POSE.union(CapabilityFlags::DESKTOP_V1),
        );
        assert!(snail_protocol::capability_negotiated(
            version,
            negotiated,
            CapabilityFlags::DESKTOP_V1
        ));
        let started = Instant::now();
        let names: Vec<String> = loop {
            assert!(started.elapsed() < Duration::from_secs(1), "no SourceList");
            if let ControlReceiveOutcome::Frame(frame) = control.try_receive().unwrap() {
                match decode_message(frame).unwrap().message {
                    Message::SourceList(list) => {
                        break list
                            .sources
                            .iter()
                            .map(|source| source.name.to_owned())
                            .collect()
                    }
                    other => panic!("expected SourceList, got {other:?}"),
                }
            }
            thread::sleep(Duration::from_millis(1));
        };
        assert_eq!(names, ["DP-1", "HDMI-A-1"]);
        assert!(
            link.session_desktop(),
            "the frame host may show the desktop"
        );
        for source_id in [43, 7] {
            send_versioned(
                &mut control,
                version,
                sid,
                Message::SourceSelect(SourceSelect {
                    sequence: Sequence::new(source_id),
                    source_id,
                }),
            );
        }
        let started = Instant::now();
        while link.take_request() != Some(43) {
            assert!(started.elapsed() < Duration::from_secs(1), "no selection");
            thread::sleep(Duration::from_millis(2));
        }
        thread::sleep(Duration::from_millis(30));
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 1, "source 7 is not listed");
        assert!(!link.session_desktop(), "immersive again after the session");

        // A headset without DESKTOP_V1 gets neither the list nor desktop content.
        let loopback = SettingsLoopback::start_with(Some(Arc::clone(&link)));
        let (mut control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
        assert!(!link.session_desktop());
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(100) {
            if let ControlReceiveOutcome::Frame(frame) = control.try_receive().unwrap() {
                panic!("unexpected {:?}", decode_message(frame));
            }
            thread::sleep(Duration::from_millis(2));
        }
        let (session, _, _) = loopback.finish(control, version, sid);
        assert!(session.stream_ready);
    }

    #[test]
    fn headset_settings_round_trip_through_the_applier() {
        use crate::control::SettingsReply;
        use snail_protocol::{
            SettingEntry, SettingId, SettingOutcome, SettingResult, SettingValue, SettingsQuery,
            SettingsUpdate, WireList,
        };

        let loopback = SettingsLoopback::start();
        let version = current_version();
        let (mut control, sid, negotiated) = loopback.connect(
            version,
            CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
        );
        assert!(negotiated.contains(CapabilityFlags::SETTINGS_V1));

        send_versioned(
            &mut control,
            version,
            sid,
            Message::SettingsQuery(SettingsQuery {
                sequence: Sequence::new(1),
            }),
        );
        let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
            panic!("a query is answered with a snapshot");
        };
        assert_eq!(revision, 1);
        // 11 ungated settings plus CONTROLLER_SAFEGUARDS (37), SHARPNESS_PERCENT (40) and
        // the two of sleep mode (41, 42), none of which has a capability bit.
        assert_eq!(settings.len(), 15);
        assert!(settings
            .iter()
            .any(|descriptor| descriptor.id == SettingId::BITRATE_KBPS
                && descriptor.value == SettingValue::U32(8_000)));

        let changes = [
            SettingEntry {
                id: SettingId::BITRATE_KBPS,
                value: SettingValue::U32(30_000),
            },
            SettingEntry {
                id: SettingId::FEC_MODE,
                value: SettingValue::Enum(1),
            },
        ];
        send_versioned(
            &mut control,
            version,
            sid,
            Message::SettingsUpdate(SettingsUpdate {
                sequence: Sequence::new(2),
                base_revision: revision,
                changes: WireList::new(&changes),
            }),
        );
        assert_eq!(
            receive_settings(&mut control),
            SettingsReply::Result {
                update_sequence: Sequence::new(2),
                revision: 2,
                results: vec![
                    SettingResult {
                        id: SettingId::BITRATE_KBPS,
                        outcome: SettingOutcome::Applied,
                    },
                    SettingResult {
                        id: SettingId::FEC_MODE,
                        outcome: SettingOutcome::Unsupported,
                    },
                ],
            }
        );
        let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
            panic!("the new revision is published");
        };
        assert_eq!(revision, 2);
        assert!(settings
            .iter()
            .any(|descriptor| descriptor.id == SettingId::BITRATE_KBPS
                && descriptor.value == SettingValue::U32(30_000)));

        // An update on an old revision changes nothing.
        send_versioned(
            &mut control,
            version,
            sid,
            Message::SettingsUpdate(SettingsUpdate {
                sequence: Sequence::new(3),
                base_revision: 1,
                changes: WireList::new(&changes[..1]),
            }),
        );
        let SettingsReply::Result { results, .. } = receive_settings(&mut control) else {
            panic!("expected a result");
        };
        assert_eq!(results[0].outcome, SettingOutcome::Stale);

        // A change made on the PC reaches the headset unrequested.
        loopback
            .change_abr
            .store(true, std::sync::atomic::Ordering::Release);
        let SettingsReply::Snapshot { revision, settings } = receive_settings(&mut control) else {
            panic!("expected the PC change");
        };
        assert_eq!(revision, 3);
        assert!(settings
            .iter()
            .any(|descriptor| descriptor.id == SettingId::ABR
                && descriptor.value == SettingValue::Bool(false)));

        let (session, applier, stream) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 0);
        assert_eq!(applier.settings().bitrate_kbps, 30_000);
        assert_eq!(stream.0, ["bitrate 30000000", "abr false"]);
    }

    #[test]
    fn sessions_without_settings_v1_never_see_settings_messages() {
        use snail_protocol::{ProtocolVersion, SettingsQuery};

        // v0.6 headset: the server's SETTINGS_V1 bit means nothing there.
        let loopback = SettingsLoopback::start();
        let v06 = ProtocolVersion::new(0, 6);
        let (mut control, sid, negotiated) = loopback.connect(
            v06,
            CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
        );
        assert!(!snail_protocol::capability_negotiated(
            v06,
            negotiated,
            CapabilityFlags::SETTINGS_V1
        ));
        loopback
            .change_abr
            .store(true, std::sync::atomic::Ordering::Release);
        let started = Instant::now();
        while started.elapsed() < Duration::from_millis(150) {
            match control.try_receive().unwrap() {
                ControlReceiveOutcome::Frame(frame) => {
                    panic!("unexpected {:?}", decode_message(frame))
                }
                ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(2)),
            }
        }
        let (_, applier, _) = loopback.finish(control, v06, sid);
        assert_eq!(applier.revision(), 2, "the PC change was applied");

        // v0.7 headset that did not ask for SETTINGS_V1: a query is invalid.
        let loopback = SettingsLoopback::start();
        let version = current_version();
        let (mut control, sid, _) = loopback.connect(version, CapabilityFlags::HEAD_POSE);
        send_versioned(
            &mut control,
            version,
            sid,
            Message::SettingsQuery(SettingsQuery {
                sequence: Sequence::new(1),
            }),
        );
        thread::sleep(Duration::from_millis(50));
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 1);
    }

    #[test]
    fn negotiate_controller_codec_prioritizes_hevc_and_falls_back_to_avc() {
        let hevc_and_avc = CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC);
        let avc_only = CodecSet::EMPTY.with(CodecId::AVC);
        let hevc_only = CodecSet::EMPTY.with(CodecId::HEVC);

        assert_eq!(
            super::negotiate_controller_codec(CodecId::HEVC, hevc_and_avc, hevc_and_avc),
            Some(CodecId::HEVC)
        );
        assert_eq!(
            super::negotiate_controller_codec(CodecId::HEVC, hevc_and_avc, avc_only),
            Some(CodecId::AVC)
        );
        assert_eq!(
            super::negotiate_controller_codec(CodecId::AVC, hevc_and_avc, hevc_and_avc),
            Some(CodecId::AVC)
        );
        assert_eq!(
            super::negotiate_controller_codec(CodecId::HEVC, hevc_only, avc_only),
            None
        );
    }

    #[test]
    fn answer_hello_uses_codec_preference_on_reconnect_and_explicit_hevc() {
        let both = CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC);
        let avc_only = CodecSet::EMPTY.with(CodecId::AVC);
        let ctrl = crate::frame_host::DynamicStreamController::new_with_codec(
            SessionId::new(1),
            1280,
            1280,
            90_000,
            40_000_000,
            CodecId::HEVC,
            both,
        )
        .unwrap();

        let mut server = M7SyntheticServer::bind(SyntheticServerConfig::m7(
            localhost(),
            localhost(),
            Duration::from_millis(500),
            8,
        ))
        .unwrap();

        // Helper to drive answer_hello via a real local TCP pair.
        let run_hello = |srv: &mut M7SyntheticServer, codecs: CodecSet| {
            let listener = std::net::TcpListener::bind(localhost()).unwrap();
            let addr = listener.local_addr().unwrap();
            let mut client = TcpControlStream::from_stream(
                TcpStream::connect(addr).unwrap(),
                CONTROL_FRAME_LIMIT,
            )
            .unwrap();
            let (server_stream, peer) = listener.accept().unwrap();
            let mut caps = synthetic_client_capabilities();
            caps.limits = Capabilities::new(4096, 4096, 120_000, 100_000_000).unwrap();
            caps.codecs = codecs;
            send_control(
                &mut client,
                Envelope {
                    version: current_version(),
                    session_id: SessionId::new(0),
                    message: Message::ClientHello(ClientHello {
                        sequence: Sequence::new(0),
                        version: current_version(),
                        client_name: "codec-pref-test",
                        capabilities: caps,
                    }),
                },
                Duration::from_millis(200),
                Duration::from_millis(1),
            )
            .unwrap();
            let Ok(mut pending) = srv.begin_handshake(server_stream, peer) else {
                panic!("begin_handshake failed");
            };
            let deadline = Instant::now() + Duration::from_millis(500);
            loop {
                match srv.advance_handshake(pending, Some(&ctrl)) {
                    Ok(super::HandshakeStep::Waiting(next)) => {
                        assert!(
                            Instant::now() < deadline,
                            "timed out waiting for ClientHello"
                        );
                        pending = *next;
                        std::thread::sleep(Duration::from_millis(1));
                    }
                    other => break other,
                }
            }
        };

        // 1. Auto preference: AVC-only headset falls back to AVC and sets active codec to AVC.
        let step = run_hello(&mut server, avc_only);
        assert!(matches!(step, Ok(super::HandshakeStep::Done(_))));
        assert_eq!(ctrl.active_config().codec, CodecId::AVC);
        assert_eq!(ctrl.headset_codecs(), Some(avc_only));

        // Disconnect clears headset session, keeping preference = Auto.
        ctrl.clear_headset_session();

        // 2. Subsequent HEVC+AVC headset must re-select HEVC (not get stuck on AVC).
        let step2 = run_hello(&mut server, both);
        assert!(matches!(step2, Ok(super::HandshakeStep::Done(_))));
        assert_eq!(ctrl.active_config().codec, CodecId::HEVC);
        assert_eq!(ctrl.headset_codecs(), Some(both));

        // 3. Explicit HEVC preference rejects an AVC-only headset.
        ctrl.clear_headset_session();
        ctrl.set_codec_preference(crate::control::CodecPreference::Hevc);
        assert!(matches!(
            run_hello(&mut server, avc_only),
            Err(super::HandshakeError::Rejected)
        ));
    }

    #[test]
    fn peer_timeout_sends_stream_stop_before_disconnect() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_millis(800), 8);
        config.handshake_timeout = Duration::from_millis(200);
        config.peer_timeout = Duration::from_millis(120);
        let server = M7SyntheticServer::bind(config).expect("localhost endpoints bind");
        let endpoints = server.endpoints();
        let server_thread = thread::spawn(move || server.run().expect("M7 server succeeds"));

        let stream = TcpStream::connect(endpoints.control).expect("control connects");
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT)
            .expect("client control wraps");
        send_control(
            &mut control,
            Envelope {
                version: current_version(),
                session_id: SessionId::new(0),
                message: Message::ClientHello(ClientHello {
                    sequence: Sequence::new(0),
                    version: current_version(),
                    client_name: "timeout-stop-test",
                    capabilities: synthetic_client_capabilities(),
                }),
            },
            Duration::from_millis(200),
            Duration::from_millis(1),
        )
        .expect("client hello sends");
        let hello = receive_control(&mut control);
        let Message::ServerHello(hello) = hello.message else {
            panic!("expected ServerHello")
        };
        let session_id = hello.session_id;
        let _start = receive_control(&mut control);
        send_control_message(
            &mut control,
            session_id,
            Message::StreamReady(StreamReady {
                sequence: Sequence::new(1),
                stream_id: STREAM_ID,
                config_revision: CONFIG_REVISION,
            }),
        );
        let udp = UdpSocket::bind(localhost()).expect("client UDP binds");
        send_datagram(
            &udp,
            endpoints.realtime,
            session_id,
            Message::Tracking(tracking(0)),
        );
        let mut saw_stream_stop = false;
        let mut saw_disconnect = false;
        let deadline = Instant::now() + Duration::from_millis(700);
        while Instant::now() < deadline && !(saw_stream_stop && saw_disconnect) {
            match control.try_receive() {
                Ok(ControlReceiveOutcome::Frame(frame)) => {
                    let envelope = decode_message(frame).expect("control decodes");
                    match envelope.message {
                        Message::StreamStop(_) => saw_stream_stop = true,
                        Message::Disconnect(_) => saw_disconnect = true,
                        _ => {}
                    }
                }
                Ok(ControlReceiveOutcome::WouldBlock) => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(_) => break,
            }
        }
        assert!(
            saw_stream_stop,
            "timeout teardown must send StreamStop before Disconnect"
        );
        assert!(saw_disconnect, "timeout teardown must send Disconnect");
        let _ = server_thread.join().expect("server joins");
    }

    #[test]
    fn dynamic_pcvr_forwards_controller_inputs_and_udp_haptics() {
        use crate::{LiveVideoMailbox, VideoSourceProfile};
        use snail_core::{touch_plus_buttons, ControllerId, ReferenceSpaceGeneration};
        use snail_local_ipc::{
            HapticPulseCmd, LatestPoseInputSlot, PoseCursor, PoseReplyState, PoseV2Client,
        };
        use snail_protocol::{ClockSyncComplete, ClockSyncRequest, ControllerState};
        use std::os::unix::fs::PermissionsExt;

        let priv_dir = std::env::temp_dir().join(format!(
            "snailxr_dyn_p3_{}_{}",
            std::process::id(),
            snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&priv_dir).unwrap();
        std::fs::set_permissions(&priv_dir, std::fs::Permissions::from_mode(0o700)).unwrap();
        let pose_sock = priv_dir.join("pose.sock");
        let pose_service = crate::PoseInputIpcService::bind(&pose_sock).unwrap();
        let mut sink = crate::PoseInputTrackingSink::new(
            pose_service.slot(),
            crate::PoseSourceBinding {
                source_space_id: 1,
                generation: ReferenceSpaceGeneration::INITIAL,
                spatial_transform_revision: 1,
            },
        )
        .with_udp_haptics();
        let mut cfg =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(3), 100);
        cfg.source = VideoSourceProfile::PcvrAvcSbs;
        cfg.handshake_timeout = Duration::from_secs(2);
        cfg.peer_timeout = Duration::from_secs(2);
        let server = M7SyntheticServer::bind(cfg).unwrap();
        let endpoints = server.endpoints();
        let mailbox = LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let ctrl =
            crate::DynamicStreamController::new(SessionId::new(1), 640, 360, 90_000, 8_000_000)
                .unwrap();

        let srv_mailbox = mailbox.clone();
        let srv_ctrl = ctrl.clone();
        let server_thread = std::thread::spawn(move || {
            server
                .run_with_dynamic_pcvr(&mut sink, srv_mailbox, srv_ctrl)
                .unwrap()
        });

        let stream = TcpStream::connect(endpoints.control).unwrap();
        let mut control = TcpControlStream::from_stream(stream, CONTROL_FRAME_LIMIT).unwrap();
        send_control_message(
            &mut control,
            SessionId::new(0),
            Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: current_version(),
                client_name: "p3-ctrl-haptic-test",
                capabilities: EndpointCapabilities {
                    limits: Capabilities::new(4_096, 2_160, 120_000, 100_000_000).unwrap(),
                    codecs: CodecSet::EMPTY.with(CodecId::AVC),
                    features: CapabilityFlags::HEAD_POSE
                        .union(CapabilityFlags::PRIMARY_CONTROLLER_POSE)
                        .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
                },
            }),
        );
        let Message::ServerHello(server_hello) = receive_control(&mut control).message else {
            panic!("expected ServerHello");
        };
        assert!(server_hello
            .capabilities
            .features
            .contains(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT));
        let sid = server_hello.session_id;
        let Message::StreamStart(start) = receive_control(&mut control).message else {
            panic!("expected StreamStart");
        };
        send_control_message(
            &mut control,
            sid,
            Message::StreamReady(StreamReady {
                sequence: start.sequence,
                stream_id: start.stream_id,
                config_revision: start.config_revision,
            }),
        );

        let udp = UdpSocket::bind(localhost()).unwrap();
        udp.set_read_timeout(Some(Duration::from_millis(50)))
            .unwrap();
        for seq in 0_u32..4 {
            let t1_ns = snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos();
            send_datagram(
                &udp,
                endpoints.realtime,
                sid,
                Message::ClockSyncRequest(ClockSyncRequest {
                    sequence: Sequence::new(seq),
                    t1: TimestampNs::new(ClockDomain::Headset, t1_ns),
                }),
            );
            let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            let resp = loop {
                let (len, _) = udp.recv_from(&mut buf).unwrap();
                let env = decode_message(&buf[..len]).unwrap();
                if let Message::ClockSyncResponse(r) = env.message {
                    break r;
                }
            };
            let t4_ns = snail_local_ipc::SystemMonotonicClock
                .now()
                .unwrap()
                .as_nanos();
            send_datagram(
                &udp,
                endpoints.realtime,
                sid,
                Message::ClockSyncComplete(ClockSyncComplete {
                    sequence: resp.sequence,
                    t1: resp.t1,
                    t2: resp.t2,
                    t3: resp.t3,
                    t4: TimestampNs::new(ClockDomain::Headset, t4_ns),
                }),
            );
        }

        let tracked = PoseFlags::POSITION_VALID
            .union(PoseFlags::POSITION_TRACKED)
            .union(PoseFlags::ORIENTATION_VALID)
            .union(PoseFlags::ORIENTATION_TRACKED)
            .union(PoseFlags::TRACKED);
        let now_ns = snail_local_ipc::SystemMonotonicClock
            .now()
            .unwrap()
            .as_nanos();
        let mut pkt = tracking(10);
        pkt.observed_time = TimestampNs::new(ClockDomain::Headset, now_ns);
        pkt.pose_time = TimestampNs::new(ClockDomain::Headset, now_ns);
        pkt.target_display_time = TimestampNs::new(ClockDomain::Headset, now_ns + 25_000_000);
        pkt.head.flags = tracked;
        pkt.controllers = [
            Some(ControllerState {
                controller_id: ControllerId::LEFT,
                tracked_pose: TrackedPose {
                    pose: Pose::IDENTITY,
                    flags: tracked,
                },
                buttons: touch_plus_buttons::pack_wire_buttons(
                    touch_plus_buttons::X as u16,
                    touch_plus_buttons::THUMBREST as u16,
                ),
                trigger: 0.65,
                grip: 0.90,
                thumbstick: [-0.4, 0.7],
            }),
            None,
        ];
        send_datagram(&udp, endpoints.realtime, sid, Message::Tracking(pkt));

        let mut client = PoseV2Client::connect_timeout(&pose_sock, Duration::from_secs(1)).unwrap();
        let mut cursor = PoseCursor::EMPTY;
        let deadline = Instant::now() + Duration::from_secs(1);
        let reply = loop {
            let r = client
                .request_latest_timeout(cursor, Duration::from_millis(100))
                .unwrap();
            cursor = cursor.after(r.head);
            if matches!(r.head.state, PoseReplyState::Updated(_)) && r.left.connected {
                break r;
            }
            assert!(
                Instant::now() < deadline,
                "timed out waiting for left controller"
            );
            std::thread::sleep(Duration::from_millis(2));
        };
        assert!((reply.left.trigger - 0.65).abs() < 1e-4);
        assert!((reply.left.grip - 0.90).abs() < 1e-4);
        assert!((reply.left.thumbstick[0] + 0.4).abs() < 1e-4);
        assert!((reply.left.thumbstick[1] - 0.7).abs() < 1e-4);
        assert_eq!(reply.left.buttons_pressed, touch_plus_buttons::X);
        assert_eq!(
            reply.left.buttons_touched,
            touch_plus_buttons::X | touch_plus_buttons::THUMBREST
        );

        // Send haptic via Canal A v2 and verify Quest UDP socket receives Message::HapticFeedback.
        client
            .send_haptic_timeout(
                cursor,
                HapticPulseCmd {
                    controller: 1,
                    start_offset_s: 0.0,
                    duration_s: 0.02,
                    frequency_hz: 200.0,
                    amplitude: 0.8,
                },
                Duration::from_secs(1),
            )
            .unwrap();
        let mut got_haptic = None;
        let haptic_deadline = Instant::now() + Duration::from_secs(1);
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        while Instant::now() < haptic_deadline && got_haptic.is_none() {
            if let Ok((len, _)) = udp.recv_from(&mut buf) {
                if let Ok(env) = decode_message(&buf[..len]) {
                    if let Message::HapticFeedback(h) = env.message {
                        got_haptic = Some(h);
                    }
                }
            }
        }
        let h = got_haptic.expect("UDP client must receive HapticFeedback");
        assert_eq!(h.controller_id, ControllerId::RIGHT);
        assert_eq!(h.duration_ns, 20_000_000);
        assert!((h.frequency_hz - 200.0).abs() < 1e-3);
        assert!((h.amplitude - 0.8).abs() < 1e-3);

        mailbox.stop();
        let _ = server_thread.join().unwrap();
        let _ = pose_service.shutdown().unwrap();
        let _ = std::fs::remove_dir_all(&priv_dir);
        let _: LatestPoseInputSlot = LatestPoseInputSlot::default();
    }

    #[test]
    fn compact_video_fec_sends_1420b_shards_and_recovers_shard_zero_metadata() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let server_now = server.clock.now().unwrap();
        let receiver = UdpSocket::bind(localhost()).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let peer = receiver.local_addr().unwrap();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));

        let mut frame = crate::live_video::tests::frame(55);
        frame.bytes = (0..18_000).map(|i| (i % 251) as u8).collect();
        frame.metadata.source_time = server_now;
        frame.metadata.flags = FrameFlags::KEYFRAME;
        let deadline = server_now
            .checked_add(DurationNs::new(1_000_000_000))
            .unwrap();

        let super::LiveSendOutcome {
            sent,
            abandoned,
            expired,
            revoked,
            ..
        } = server
            .send_live_frame_compact(
                peer,
                SessionId::new(11),
                STREAM_ID,
                &frame,
                Sequence::new(0),
                deadline,
                Some(200), // 20% parity => 3 parity shards for 14 data shards
                &mailbox,
            )
            .unwrap();
        assert!(sent > 14);
        assert_eq!((abandoned, expired, revoked), (0, 0, 0));

        // Drop a consecutive burst of `parity_shards` shards starting at shard 0
        // (including FrameMetadata) and verify interleaved XOR parity recovers all of them.
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let mut payload_total_len = 0_usize;
        let mut shard_bytes = 0_usize;
        let mut data_shards = 0_u16;
        let mut parity_shards = 0_u16;
        let mut shards: Vec<Option<Vec<u8>>> = Vec::new();
        let mut parities: Vec<Option<Vec<u8>>> = Vec::new();
        for i in 0..sent {
            let (len, _) = receiver.recv_from(&mut buf).unwrap();
            assert!(len <= M7_SYNTHETIC_DATAGRAM_BYTES);
            let env = decode_message(&buf[..len]).unwrap();
            let snail_protocol::Message::VideoShard(pkt) = env.message else {
                panic!("expected compact VideoShard message");
            };
            if i == 0 {
                payload_total_len = pkt.payload_total_len as usize;
                shard_bytes = usize::from(pkt.shard_bytes);
                data_shards = pkt.data_shards;
                parity_shards = pkt.parity_shards;
                assert!(parity_shards >= 2);
                shards = vec![None; usize::from(pkt.data_shards)];
                parities = vec![None; usize::from(pkt.parity_shards)];
            }
            if pkt.shard_index < parity_shards {
                continue; // Intentionally drop `parity_shards` consecutive data shards (0..P)
            }
            if pkt.is_parity() {
                parities[usize::from(pkt.shard_index - pkt.data_shards)] =
                    Some(pkt.payload.to_vec());
            } else {
                shards[usize::from(pkt.shard_index)] = Some(pkt.payload.to_vec());
            }
        }
        for missing in 0..parity_shards {
            assert!(shards[usize::from(missing)].is_none());
            let group = snail_protocol::fec::parity_group(missing, parity_shards);
            let mut recovered = vec![0_u8; shard_bytes];
            assert!(snail_protocol::fec::recover_single_missing_shard(
                group,
                data_shards,
                parity_shards,
                missing,
                shard_bytes,
                parities[usize::from(group)].as_deref().unwrap(),
                &mut recovered,
                |idx| shards[usize::from(idx)].as_deref(),
            ));
            shards[usize::from(missing)] = Some(recovered);
        }

        let mut logical = Vec::with_capacity(payload_total_len);
        for s in shards {
            logical.extend_from_slice(&s.unwrap());
        }
        logical.truncate(payload_total_len);
        let decoded_meta =
            snail_protocol::decode_frame_metadata(&logical[..snail_protocol::FRAME_METADATA_LEN])
                .unwrap();
        assert_eq!(decoded_meta, frame.metadata);
        assert_eq!(
            &logical[snail_protocol::FRAME_METADATA_LEN..],
            &frame.bytes[..]
        );
    }

    #[test]
    fn compact_video_without_negotiated_fec_sends_v05_data_shards_only() {
        // RFC-0006: a v0.5 peer may expect contiguous or interleaved parity, so
        // the session carries none and is encoded entirely in the negotiated v0.5.
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        server.session_version = snail_protocol::ProtocolVersion::new(0, 5);
        let server_now = server.clock.now().unwrap();
        let receiver = UdpSocket::bind(localhost()).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_millis(200)))
            .unwrap();
        let peer = receiver.local_addr().unwrap();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));

        let mut frame = crate::live_video::tests::frame(56);
        frame.bytes = (0..18_000).map(|i| (i % 249) as u8).collect();
        frame.metadata.source_time = server_now;
        frame.metadata.flags = FrameFlags::KEYFRAME;
        let deadline = server_now
            .checked_add(DurationNs::new(1_000_000_000))
            .unwrap();

        let outcome = server
            .send_live_frame_compact(
                peer,
                SessionId::new(12),
                STREAM_ID,
                &frame,
                Sequence::new(0),
                deadline,
                None,
                &mailbox,
            )
            .unwrap();
        assert_eq!(outcome.sent, 14);

        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        for _ in 0..outcome.sent {
            let (len, _) = receiver.recv_from(&mut buf).unwrap();
            let env = decode_message(&buf[..len]).unwrap();
            assert_eq!(env.version, snail_protocol::ProtocolVersion::new(0, 5));
            let snail_protocol::Message::VideoShard(pkt) = env.message else {
                panic!("expected compact VideoShard message");
            };
            assert_eq!((pkt.parity_shards, pkt.group_size), (0, 0));
            assert!(!pkt.is_parity());
        }
    }

    #[test]
    fn a_frame_crosses_the_wired_lanes_without_touching_udp() {
        let mut config =
            SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(1), 4);
        config.source = super::VideoSourceProfile::PcvrAvcSbs;
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let session = SessionId::new(13);
        server.wired_session = true;
        server.udp.expect_wired(Some(session));
        let mut headset =
            snail_transport::RealtimeTransport::bind(localhost(), M7_SYNTHETIC_DATAGRAM_BYTES)
                .unwrap();
        headset
            .connect_wired(server.endpoints.realtime, session, Duration::from_secs(1))
            .unwrap();
        // The lanes are accepted by the session's receive loop.
        let mut buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        headset
            .try_send_to(
                snail_transport::RealtimePacket {
                    channel: super::Channel::Tracking,
                    session_id: session,
                    sequence: 1,
                    frame_id: None,
                    deadline: None,
                    bytes: b"hello",
                },
                server.endpoints.realtime,
                server.clock.now().unwrap(),
            )
            .unwrap();
        let started = Instant::now();
        let peer = loop {
            if let super::ReceiveOutcome::Received { peer, .. } =
                server.udp.try_receive_from(&mut buf).unwrap()
            {
                break peer;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
        };

        let server_now = server.clock.now().unwrap();
        let mailbox = crate::LiveVideoMailbox::default();
        assert!(mailbox.activate_spatial_revision(1));
        let mut frame = crate::live_video::tests::frame(57);
        frame.bytes = (0..18_000).map(|i| (i % 249) as u8).collect();
        frame.metadata.source_time = server_now;
        frame.metadata.flags = FrameFlags::KEYFRAME;
        let deadline = server_now
            .checked_add(DurationNs::new(1_000_000_000))
            .unwrap();
        let outcome = server
            .send_live_frame_compact(
                peer,
                session,
                STREAM_ID,
                &frame,
                Sequence::new(0),
                deadline,
                None,
                &mailbox,
            )
            .unwrap();
        assert_eq!((outcome.sent, outcome.pacing_sleeps), (14, 0));

        let mut received = 0;
        while received < outcome.sent {
            server.udp.try_receive_from(&mut buf).unwrap();
            let mut datagram = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
            if let super::ReceiveOutcome::Received { bytes, .. } =
                headset.try_receive_from(&mut datagram).unwrap()
            {
                let env = decode_message(&datagram[..bytes]).unwrap();
                assert!(matches!(
                    env.message,
                    snail_protocol::Message::VideoShard(_)
                ));
                received += 1;
            }
            assert!(started.elapsed() < Duration::from_secs(2));
        }
    }

    #[test]
    fn keyframe_request_is_suppressed_only_while_newer_idr_is_in_flight() {
        use super::{idr_already_in_flight, FrameId, LIVE_IDR_IN_FLIGHT_WINDOW};
        let now = Instant::now();
        // No IDR yet: always honour.
        assert!(!idr_already_in_flight(None, FrameId::new(9)));
        // IDR 10 just left; request reports last good 9 -> it predates the IDR.
        assert!(idr_already_in_flight(
            Some((FrameId::new(10), now)),
            FrameId::new(9)
        ));
        // Loss after the IDR (last good >= IDR) is a new loss: honour.
        assert!(!idr_already_in_flight(
            Some((FrameId::new(10), now)),
            FrameId::new(10)
        ));
        assert!(!idr_already_in_flight(
            Some((FrameId::new(10), now)),
            FrameId::new(14)
        ));
        // Old IDR (likely lost, headset retried): honour.
        let old = now - LIVE_IDR_IN_FLIGHT_WINDOW - Duration::from_millis(1);
        assert!(!idr_already_in_flight(
            Some((FrameId::new(10), old)),
            FrameId::new(9)
        ));
    }

    #[test]
    fn handshake_with_controller_clamps_stream_refresh_to_headset_limit() {
        let controller = crate::frame_host::DynamicStreamController::new_with_codec(
            SessionId::new(1),
            1280,
            1280,
            90_000,
            30_000_000,
            CodecId::HEVC,
            CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC),
        )
        .unwrap();
        let config = SyntheticServerConfig::m7(localhost(), localhost(), Duration::from_secs(2), 1);
        let mut server = M7SyntheticServer::bind(config).unwrap();
        let control_addr = server.listener.local_addr().unwrap();
        let ctrl_clone = std::sync::Arc::clone(&controller);

        let client = std::thread::spawn(move || {
            let mut stream = TcpControlStream::connect_timeout(
                control_addr,
                CONTROL_FRAME_LIMIT,
                Duration::from_secs(1),
            )
            .unwrap();
            let caps = EndpointCapabilities {
                limits: Capabilities::new(4_096, 2_160, 72_000, 100_000_000).unwrap(),
                codecs: CodecSet::EMPTY.with(CodecId::HEVC).with(CodecId::AVC),
                features: CapabilityFlags::HEAD_POSE
                    .union(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT),
            };
            send_control(
                &mut stream,
                Envelope {
                    version: current_version(),
                    session_id: SessionId::new(0),
                    message: Message::ClientHello(ClientHello {
                        sequence: Sequence::new(0),
                        version: current_version(),
                        client_name: "quest-3s-72hz",
                        capabilities: caps,
                    }),
                },
                Duration::from_secs(1),
                Duration::from_millis(1),
            )
            .unwrap();
            let deadline = Instant::now() + Duration::from_secs(1);
            loop {
                match stream.try_receive().unwrap() {
                    ControlReceiveOutcome::Frame(frame) => {
                        let env = decode_message(frame).unwrap();
                        let Message::ServerHello(reply) = env.message else {
                            panic!("expected ServerHello");
                        };
                        return reply;
                    }
                    ControlReceiveOutcome::WouldBlock => {
                        assert!(Instant::now() < deadline);
                        std::thread::sleep(Duration::from_millis(1));
                    }
                }
            }
        });

        let deadline = Instant::now() + Duration::from_secs(2);
        let (stream, peer) = loop {
            match server.listener.accept() {
                Ok(pair) => break pair,
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline);
                    std::thread::sleep(Duration::from_millis(1));
                }
                Err(e) => panic!("accept failed: {e}"),
            }
        };
        let Ok(handshake) =
            server.handshake_with_controller(stream, peer, Instant::now(), Some(&ctrl_clone))
        else {
            panic!("72 Hz headset should clamp 90 Hz controller instead of rejecting");
        };
        let reply = client.join().unwrap();
        assert_eq!(reply.session_id, handshake.session_id);
        assert_eq!(controller.active_config().refresh_millihz, 72_000);
        let (pending, _) = controller.take_pending_stream_start().unwrap();
        assert_eq!(pending.refresh_millihz, 72_000);
    }

    #[test]
    fn desktop_layer_session_sends_stream_control_shards_and_routes_keyframe_requests() {
        use snail_core::FrameId;
        use snail_protocol::ClockSyncRequest;
        use std::sync::Arc;
        let desktop = Arc::new(crate::DesktopLink::default());
        let server = SettingsLoopback::start_with(Some(Arc::clone(&desktop)));
        let version = current_version();
        let features = CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::COMPACT_VIDEO_FEC)
            .union(CapabilityFlags::INTERLEAVED_VIDEO_FEC)
            .union(CapabilityFlags::SETTINGS_V1)
            .union(CapabilityFlags::DESKTOP_V1)
            .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
            .union(CapabilityFlags::DESKTOP_LAYER_V1);
        let (mut control, session_id, negotiated) = server.connect(version, features);
        assert!(negotiated.contains(CapabilityFlags::DESKTOP_LAYER_V1));

        // Establish UDP realtime peer by sending one heartbeat/clock-sync packet.
        let udp = UdpSocket::bind(localhost()).unwrap();
        udp.set_read_timeout(Some(Duration::from_secs(1))).unwrap();
        let mut sync_buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let sync_len = encode_message(
            &Envelope {
                version,
                session_id,
                message: Message::ClockSyncRequest(ClockSyncRequest {
                    sequence: Sequence::new(1),
                    t1: TimestampNs::new(ClockDomain::Headset, 1_000_000),
                }),
            },
            &mut sync_buf,
        )
        .unwrap();
        udp.send_to(&sync_buf[..sync_len], server.endpoints.realtime)
            .unwrap();
        let mut rx_buf = [0_u8; M7_SYNTHETIC_DATAGRAM_BYTES];
        let _ = udp.recv_from(&mut rx_buf).unwrap();

        // Wait until the server loop has armed session_desktop + session_layer.
        let arm_deadline = Instant::now() + Duration::from_secs(1);
        while !desktop.session_desktop() {
            assert!(Instant::now() < arm_deadline);
            thread::sleep(Duration::from_millis(2));
        }

        // Start a layer stream on stream_id 42 and confirm the client receives DesktopLayerStream.
        let layer_cfg = snail_protocol::DesktopLayerConfig {
            stream_id: StreamId::new(42).unwrap(),
            config_revision: 1,
            initial_frame_id: FrameId::new(1),
            codec: CodecId::AVC,
            width: 1280,
            height: 720,
            source_id: 7,
        };
        desktop.set_layer(Some(layer_cfg));
        let received = receive_control(&mut control);
        let Message::DesktopLayerStream(announced) = received.message else {
            panic!("expected DesktopLayerStream, got {:?}", received.message);
        };
        assert_eq!(announced.stream, Some(layer_cfg));

        // Publish one encoded layer frame and verify a compact VideoShard arrives on stream_id 42.
        let published = desktop.layer_frames().publish(crate::LayerFrame {
            stream_id: layer_cfg.stream_id,
            metadata: FrameMetadata {
                frame_id: FrameId::new(1),
                config_revision: 1,
                source_time: TimestampNs::new(ClockDomain::Pc, 1_000_000),
                target_display_time: TimestampNs::new(ClockDomain::Headset, 500_000_000),
                render_pose_time: TimestampNs::new(ClockDomain::Headset, 1_000_000),
                render_pose: Pose::IDENTITY,
                reference_space_generation: 1,
                flags: FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME),
            },
            bytes: vec![0x00, 0x00, 0x00, 0x01, 0x65, 0x88, 0x84, 0x21],
        });
        assert!(published);
        let shard_deadline = Instant::now() + Duration::from_secs(1);
        loop {
            assert!(
                Instant::now() < shard_deadline,
                "timed out waiting for layer VideoShard"
            );
            let (len, _) = udp.recv_from(&mut rx_buf).unwrap();
            let env = decode_message(&rx_buf[..len]).unwrap();
            if let Message::VideoShard(pkt) = env.message {
                if pkt.stream_id == layer_cfg.stream_id {
                    assert_eq!(pkt.frame_id, FrameId::new(1));
                    assert_eq!(pkt.config_revision, 1);
                    break;
                }
            }
        }

        // KeyframeRequest for the layer's stream_id must trigger layer_frames().take_idr_request().
        assert!(!desktop.layer_frames().take_idr_request());
        send_versioned(
            &mut control,
            version,
            session_id,
            Message::KeyframeRequest(KeyframeRequest {
                sequence: Sequence::new(1),
                stream_id: layer_cfg.stream_id,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: FrameId::new(1),
            }),
        );
        let idr_deadline = Instant::now() + Duration::from_secs(1);
        while !desktop.layer_frames().take_idr_request() {
            assert!(
                Instant::now() < idr_deadline,
                "layer KeyframeRequest was not routed"
            );
            thread::sleep(Duration::from_millis(2));
        }

        // Stopping the layer stream sends DesktopLayerStream(None).
        desktop.set_layer(None);
        let stopped = receive_control(&mut control);
        let Message::DesktopLayerStream(stop_msg) = stopped.message else {
            panic!(
                "expected DesktopLayerStream stop, got {:?}",
                stopped.message
            );
        };
        assert_eq!(stop_msg.stream, None);

        let _ = server.finish(control, version, session_id);
    }

    /// Next message the test cares about, skipping the others.
    fn receive_matching<T>(
        control: &mut TcpControlStream,
        mut pick: impl FnMut(&Message<'_>) -> Option<T>,
    ) -> T {
        let started = Instant::now();
        loop {
            assert!(
                started.elapsed() < Duration::from_secs(2),
                "no matching message"
            );
            match control.try_receive().expect("control receive succeeds") {
                ControlReceiveOutcome::Frame(frame) => {
                    let decoded = decode_message(frame).expect("control frame decodes");
                    if let Some(value) = pick(&decoded.message) {
                        return value;
                    }
                }
                ControlReceiveOutcome::WouldBlock => thread::sleep(Duration::from_millis(1)),
            }
        }
    }

    fn body_status(control: &mut TcpControlStream) -> snail_protocol::BodyStatus {
        receive_matching(control, |m| match m {
            Message::BodyStatus(status) => Some(*status),
            _ => None,
        })
    }

    fn snapshot_ids(
        control: &mut TcpControlStream,
        version: snail_protocol::ProtocolVersion,
        sid: SessionId,
    ) -> Vec<u16> {
        send_versioned(
            control,
            version,
            sid,
            Message::SettingsQuery(snail_protocol::SettingsQuery {
                sequence: Sequence::new(1),
            }),
        );
        receive_matching(control, |m| match m {
            Message::SettingsSnapshot(snapshot) => {
                Some(snapshot.settings.iter().map(|d| d.id.get()).collect())
            }
            _ => None,
        })
    }

    #[test]
    fn tracking_session_answers_requests_and_lists_settings_38_39() {
        use crate::tracking::{TrackingAnswer, TrackingControl};
        use snail_protocol::{
            ProportionSource, SlimeLink, TrackingCommand, TrackingRequest, TrackingResult,
        };
        use std::sync::Arc;
        let tracking = Arc::new(TrackingControl::new());
        tracking.update_state(|s| s.link = SlimeLink::NoServer);
        let loopback = SettingsLoopback::start_tracking(None, None, Some(Arc::clone(&tracking)));
        let version = current_version();
        let features = CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::SETTINGS_V1)
            .union(CapabilityFlags::TRACKING_V1);
        let (mut control, sid, negotiated) = loopback.connect(version, features);
        assert!(negotiated.contains(CapabilityFlags::TRACKING_V1));

        // The session opens with the state.
        let first = receive_matching(&mut control, |m| match m {
            Message::TrackingStatus(s) => Some(*s),
            _ => None,
        });
        assert_eq!(
            (first.sequence.get(), first.result, first.link),
            (0, TrackingResult::Report, SlimeLink::NoServer)
        );
        let send = |control: &mut TcpControlStream, sequence: u32, request| {
            send_versioned(
                control,
                version,
                sid,
                Message::TrackingCommand(TrackingCommand {
                    sequence: Sequence::new(sequence),
                    request,
                }),
            );
        };
        // A status request is answered by the network thread itself.
        send(&mut control, 4, TrackingRequest::Status);
        let report = receive_matching(&mut control, |m| match m {
            Message::TrackingStatus(s) if s.sequence.get() == 4 => Some(*s),
            _ => None,
        });
        assert_eq!(report.result, TrackingResult::Report);
        // Others wait for the main loop, which answers through the control.
        send(
            &mut control,
            5,
            TrackingRequest::ProportionsGet(ProportionSource::SlimeVr),
        );
        let started = Instant::now();
        let queued = loop {
            let requests = tracking.take_requests();
            if !requests.is_empty() {
                break requests;
            }
            assert!(started.elapsed() < Duration::from_secs(2), "not queued");
            thread::sleep(Duration::from_millis(2));
        };
        assert_eq!(
            queued,
            vec![(
                5,
                TrackingRequest::ProportionsGet(ProportionSource::SlimeVr)
            )]
        );
        tracking.answer(TrackingAnswer::Proportions(
            snail_protocol::BodyProportions::empty(
                Sequence::new(5),
                TrackingResult::Unavailable,
                ProportionSource::SlimeVr,
            ),
        ));
        let answer = receive_matching(&mut control, |m| match m {
            Message::BodyProportions(p) => Some(*p),
            _ => None,
        });
        assert_eq!(
            (answer.sequence.get(), answer.result),
            (5, TrackingResult::Unavailable)
        );

        let ids = snapshot_ids(&mut control, version, sid);
        assert!(ids.contains(&38) && ids.contains(&39), "{ids:?}");
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 0);

        // Without TRACKING_V1: no settings 38–39, commands are invalid.
        let loopback = SettingsLoopback::start_tracking(None, None, Some(Arc::clone(&tracking)));
        let (mut control, sid, negotiated) = loopback.connect(
            version,
            CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
        );
        assert!(!negotiated.contains(CapabilityFlags::TRACKING_V1));
        let ids = snapshot_ids(&mut control, version, sid);
        assert!(!ids.contains(&38) && !ids.contains(&39), "{ids:?}");
        send_versioned(
            &mut control,
            version,
            sid,
            Message::TrackingCommand(TrackingCommand {
                sequence: Sequence::new(1),
                request: TrackingRequest::Status,
            }),
        );
        thread::sleep(Duration::from_millis(50));
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 1);
    }

    #[test]
    fn meta_source_is_only_shown_to_headsets_that_can_feed_it() {
        use crate::body_source::BodySource;
        use crate::tracking::TrackingControl;
        use std::sync::Arc;
        let body = Arc::new(crate::BodyControl::new(None));
        let tracking = Arc::new(TrackingControl::new());
        tracking.update_state(|s| {
            s.source = BodySource::Meta;
            s.set_trackers(&[snail_protocol::TrackerEntry {
                role: 5,
                health: snail_protocol::TrackerHealth::Held,
                battery_percent: None,
                tps: 0,
            }]);
        });
        let version = current_version();
        let old = CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::SETTINGS_V1)
            .union(CapabilityFlags::BODY_V1)
            .union(CapabilityFlags::TRACKING_V1);
        for (features, meta) in [
            (old, false),
            (old.union(CapabilityFlags::META_BODY_V1), true),
        ] {
            let loopback = SettingsLoopback::start_tracking(
                None,
                Some(Arc::clone(&body)),
                Some(Arc::clone(&tracking)),
            );
            let (mut control, sid, negotiated) = loopback.connect(version, features);
            assert_eq!(negotiated.contains(CapabilityFlags::META_BODY_V1), meta);
            let state = receive_matching(&mut control, |m| match m {
                Message::TrackingStatus(s) => Some(*s),
                _ => None,
            });
            assert_eq!(
                (state.source, state.count),
                if meta { (4, 1) } else { (0, 0) }
            );
            let ids = snapshot_ids(&mut control, version, sid);
            assert_eq!(ids.contains(&45) && ids.contains(&46), meta, "{ids:?}");
            assert_eq!(ids.contains(&45) || ids.contains(&46), meta, "{ids:?}");
            let (session, _, _) = loopback.finish(control, version, sid);
            assert_eq!(session.invalid_control_frames, 0);
        }
    }

    #[test]
    fn settings_hide_the_meta_source_from_older_headsets() {
        use crate::body_source::BodySource;
        use crate::control::{ControlApplier, ServerSettings};
        use snail_protocol::{SettingId, SettingRange, SettingValue};
        let described = |source| {
            let applier = ControlApplier::new(ServerSettings {
                body_source: source,
                ..ServerSettings::default()
            });
            let mut settings = crate::control::snapshot_to_wire(&applier.snapshot());
            for desc in &mut settings {
                super::hide_meta_source(desc, source == BodySource::Meta);
            }
            let find = |id| *settings.iter().find(|d| d.id == id).unwrap();
            (find(SettingId::BODY_SOURCE), find(SettingId::BODY_TRACKING))
        };
        let (source, set) = described(BodySource::Meta);
        assert_eq!(source.range, SettingRange::Enum { options: 4 });
        assert_eq!(source.value, SettingValue::Enum(0));
        assert_eq!(set.value, SettingValue::Enum(0));
        let (source, set) = described(BodySource::Estimated);
        assert_eq!(source.value, SettingValue::Enum(1));
        assert_eq!(set.value, SettingValue::Enum(2));
    }

    #[test]
    fn body_session_answers_commands_reports_state_and_lists_body_settings() {
        use snail_protocol::{BodyCommand, BodyRequest, BodyResult};
        use std::sync::Arc;
        let body = Arc::new(crate::BodyControl::new(None));
        let loopback = SettingsLoopback::start_full(None, Some(Arc::clone(&body)));
        let version = current_version();
        let features = CapabilityFlags::HEAD_POSE
            .union(CapabilityFlags::SETTINGS_V1)
            .union(CapabilityFlags::BODY_V1);
        let (mut control, sid, negotiated) = loopback.connect(version, features);
        assert!(negotiated.contains(CapabilityFlags::BODY_V1));

        // The session opens with the current state.
        let first = body_status(&mut control);
        assert_eq!(first.sequence.get(), 0);
        assert_eq!(first.result, BodyResult::Report);
        assert_eq!(first.trackers, 0);

        let command = |control: &mut TcpControlStream, sequence: u32, request| {
            send_versioned(
                control,
                version,
                sid,
                Message::BodyCommand(BodyCommand {
                    sequence: Sequence::new(sequence),
                    request,
                }),
            );
            body_status(control)
        };
        let off = command(&mut control, 5, BodyRequest::Calibrate);
        assert_eq!((off.sequence.get(), off.result), (5, BodyResult::Off));
        let report = command(&mut control, 6, BodyRequest::Status);
        assert_eq!(
            (report.sequence.get(), report.result),
            (6, BodyResult::Report)
        );

        // On: the request is queued, its outcome follows with the same sequence.
        body.set_config(Some(snail_body::BodyConfig::default()));
        let queued = receive_matching(&mut control, |m| match m {
            Message::BodyStatus(s) if s.trackers == 6 => Some(*s),
            _ => None,
        });
        assert_eq!(
            queued.sequence.get(),
            0,
            "unsolicited: the trackers turned on"
        );
        let accepted = command(&mut control, 7, BodyRequest::Calibrate);
        assert_eq!(
            (accepted.sequence.get(), accepted.result),
            (7, BodyResult::Report)
        );
        assert_eq!(
            body.take_requests_for_test(),
            vec![(crate::control::BodyAction::Calibrate, 7)]
        );
        body.finish_request_for_test(7, true);
        let done = receive_matching(&mut control, |m| match m {
            Message::BodyStatus(s) if s.sequence.get() == 7 && s.result != BodyResult::Report => {
                Some(*s)
            }
            _ => None,
        });
        assert_eq!(done.result, BodyResult::Done);

        let ids = snapshot_ids(&mut control, version, sid);
        for id in 24..=28 {
            assert!(
                ids.contains(&id),
                "setting {id} listed to a BODY_V1 headset"
            );
        }
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 0);

        // A headset without BODY_V1 sees no body settings and may not send
        // BodyCommand.
        let loopback = SettingsLoopback::start_full(None, Some(Arc::clone(&body)));
        let (mut control, sid, negotiated) = loopback.connect(
            version,
            CapabilityFlags::HEAD_POSE.union(CapabilityFlags::SETTINGS_V1),
        );
        assert!(!negotiated.contains(CapabilityFlags::BODY_V1));
        let ids = snapshot_ids(&mut control, version, sid);
        assert!(ids.iter().all(|id| !(24..=28).contains(id)));
        send_versioned(
            &mut control,
            version,
            sid,
            Message::BodyCommand(BodyCommand {
                sequence: Sequence::new(1),
                request: BodyRequest::Status,
            }),
        );
        thread::sleep(Duration::from_millis(50));
        let (session, _, _) = loopback.finish(control, version, sid);
        assert_eq!(session.invalid_control_frames, 1);
    }

    #[derive(Default)]
    struct MockPointerSink {
        ops: Vec<String>,
    }

    impl PointerSink for MockPointerSink {
        fn move_abs(&mut self, u: f32, v: f32) {
            self.ops.push(format!("move:{u:.2},{v:.2}"));
        }

        fn button(&mut self, button: snail_protocol::PointerButtonId, pressed: bool) {
            self.ops.push(format!("btn:{button:?}:{pressed}"));
        }

        fn scroll(&mut self, dx: f32, dy: f32) {
            self.ops.push(format!("scroll:{dx:.1},{dy:.1}"));
        }

        fn release_all(&mut self) {
            self.ops.push("release_all".to_string());
        }
    }

    #[test]
    fn pointer_tick_applies_motion_before_button_and_scroll() {
        let mut sink = MockPointerSink::default();
        apply_pointer_tick(
            &mut sink,
            true,
            Some(snail_protocol::PointerMotion {
                sequence: Sequence::new(1),
                source_id: 1,
                u: 0.25,
                v: 0.75,
            }),
            Some(snail_protocol::PointerButton {
                sequence: Sequence::new(1),
                button: snail_protocol::PointerButtonId::Left,
                pressed: true,
            }),
            Some(snail_protocol::PointerScroll {
                sequence: Sequence::new(2),
                dx: 0.0,
                dy: 1.0,
            }),
            None,
        );
        assert_eq!(
            sink.ops,
            vec!["move:0.25,0.75", "btn:Left:true", "scroll:0.0,1.0"]
        );
    }

    #[test]
    fn pointer_tick_maps_multi_monitor_coordinates() {
        let link = crate::desktop::DesktopLink::default();
        link.publish(
            vec![
                crate::DesktopSource {
                    id: 201,
                    width: 1920,
                    height: 1080,
                    refresh_millihz: 60_000,
                    name: "HDMI-A-1".into(),
                },
                crate::DesktopSource {
                    id: 378,
                    width: 1920,
                    height: 1080,
                    refresh_millihz: 240_000,
                    name: "DP-1".into(),
                },
            ],
            Some(378),
        );
        link.set_monitor_layout(crate::monitor_layout::MonitorLayout::from_rects(vec![
            crate::monitor_layout::MonitorRect {
                name: "HDMI-A-1".into(),
                x: 0,
                y: 0,
                width: 1920,
                height: 1080,
            },
            crate::monitor_layout::MonitorRect {
                name: "DP-1".into(),
                x: 1920,
                y: 0,
                width: 1920,
                height: 1080,
            },
        ]));
        let mut sink = MockPointerSink::default();
        apply_pointer_tick(
            &mut sink,
            true,
            Some(snail_protocol::PointerMotion {
                sequence: Sequence::new(1),
                source_id: 201, // Even if client fell back to first monitor, active=378 maps to DP-1
                u: 0.5,
                v: 0.5,
            }),
            None,
            None,
            Some(&link),
        );
        assert_eq!(sink.ops, vec!["move:0.75,0.50"]);
    }

    #[test]
    fn pointer_tick_releases_all_when_inactive() {
        let mut sink = MockPointerSink::default();
        apply_pointer_tick(
            &mut sink,
            false,
            Some(snail_protocol::PointerMotion {
                sequence: Sequence::new(1),
                source_id: 1,
                u: 0.5,
                v: 0.5,
            }),
            Some(snail_protocol::PointerButton {
                sequence: Sequence::new(1),
                button: snail_protocol::PointerButtonId::Left,
                pressed: true,
            }),
            Some(snail_protocol::PointerScroll {
                sequence: Sequence::new(2),
                dx: 1.0,
                dy: 0.0,
            }),
            None,
        );
        assert_eq!(sink.ops, vec!["release_all"]);
    }
}
