//! Bounded M6 Quest tracking handoff and network worker.

use std::collections::VecDeque;
use std::fmt;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, TryLockError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::{
    Capabilities, ClockDomain, ControllerInputSnapshot, DurationNs, FoveationParams, FrameId,
    HandTrackingSnapshot, HapticPulse, SessionId, TimestampNs, TrackingSnapshot,
};
use snail_protocol::{
    accepts_negotiated_version, capability_negotiated, current_version, decode_message,
    encode_message, interleaved_fec_negotiated, message_permitted, next_older_proposal,
    AudioCodecId, AudioDirection, AudioPacket, CapabilityFlags, ClientHello, ClientTelemetry,
    ClockSyncComplete, ClockSyncRequest, CodecId, CodecSet, ControllerState, Disconnect,
    DisconnectReason, EndpointCapabilities, Envelope, FrameFlags, HandTrackingPacket, Heartbeat,
    KeyframeReason, KeyframeRequest, Message, PairingChallenge, PairingResult, PoseFlags,
    ProtocolVersion, Sequence, ServerHello, SettingId, SettingValue, SettingsQuery, SettingsUpdate,
    StreamReady, StreamStart, TelemetryQuantiles, TrackedPose, VideoFeedback, VideoNack,
    VideoNackMap, ViewLayout, WireList, DEFAULT_AUDIO_FRAME_SAMPLES, DEFAULT_AUDIO_SAMPLE_RATE_HZ,
    MAX_NACK_MAP_BYTES, MAX_NACK_SHARDS, MAX_RELIABLE_MESSAGE_BYTES,
};
use snail_telemetry::{E2eLatencyHooks, E2eLatencySnapshot, LatencySummary};
use snail_timing::{
    ClockMapper, ClockSyncConfig, ClockSyncEstimator, ClockSyncSample, ObserveOutcome,
};

use crate::connection::{
    ConnectionIssue, ConnectionPhase, ConnectionStatusHandle, ServerTargetHandle,
};
use crate::desktop::{DesktopHandle, DesktopMonitor, DesktopWorkspace};
use crate::pairing::{PairingAttempt, PairingGate, PairingHandle, PairingStop};
use crate::remote_settings::{Outgoing, RemoteSettingsHandle};
use crate::settings::ServerEndpoints;
use crate::video::{
    AssemblerConfig, AssemblyReport, CompleteSyntheticFrame, NackMode, SyntheticAssembler,
    APPLICATION_DATAGRAM_BYTES,
};
use snail_transport::{
    Channel, ControlReceiveOutcome, ControlSendOutcome, RealtimePacket, RealtimeTransport,
    ReceiveOutcome, SendOutcome, TcpControlStream,
};

/// Largest reliable message of any version (a v0.7 settings snapshot does not
/// fit the older 512-byte payload bound).
mod error;
mod profiles;
#[cfg(test)]
mod tests;

pub(crate) use error::NetworkWorkerError;
use profiles::{
    capabilities_for, capabilities_for_refresh_with_av1, duration_ns, elapsed_ns, read_clock,
};
pub(crate) use profiles::{endpoint_profile, parse_debug_endpoints, product_profile};

const CONTROL_FRAME_LIMIT: usize = MAX_RELIABLE_MESSAGE_BYTES;
const DATAGRAM_LIMIT: usize = APPLICATION_DATAGRAM_BYTES;
const MAX_DATAGRAMS_PER_TICK: usize = 256;
const MAX_PENDING_HAPTICS: usize = 16;
const RECOVERY_REQUEST_RETRY_INTERVAL: Duration = Duration::from_millis(250);
/// The same when the answer weighs no more than any frame (`FRAME_RECOVERY_V1`).
const LIGHT_RECOVERY_RETRY_INTERVAL: Duration = Duration::from_millis(80);
pub(crate) const MAX_DEBUG_CONFIG_BYTES: u64 = 512;
const CLIENT_NAME: &str = "snail-quest";
/// Highest video bitrate the headset accepts in a `StreamStart`.
const MAX_PCVR_BITRATE_BPS: u64 = 250_000_000;
/// What the headset takes over the USB cable, where nothing is lost on the way (NQ-7b).
const MAX_WIRED_BITRATE_BPS: u64 = 500_000_000;
/// Matches the PC PCVR receiver: mapping older than 30 s is rejected as stale.
const QUEST_MAPPING_MAX_AGE: DurationNs = DurationNs::new(30_000_000_000);

/// Explicit M6 debug endpoints and finite worker timing limits.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct NetworkWorkerConfig {
    pub avc_fixture_sink: bool,
    pub avc_native_sink: bool,
    /// Explicit controlled-PCVR profile; never inferred from image dimensions.
    pub pcvr_avc_sbs: bool,
    /// When true, uses Quest runtime OpenXR panel FOV instead of nominal CAL-5 +/-0.7 rad.
    pub headset_optics: bool,
    /// Initial headset display refresh rate in millihertz (`0` = default capability ceiling).
    pub headset_refresh_millihz: u32,
    /// Whether the OpenXR runtime supports `XR_KHR_android_surface_swapchain`
    /// for `DESKTOP_LAYER_V1`.
    pub desktop_layer_supported: bool,
    /// Whether the OpenXR runtime has full-body tracking, Meta's or PICO's
    /// (`META_BODY_V1`).
    pub meta_body_supported: bool,
    /// Whether this device has a hardware `video/av01` MediaCodec decoder.
    pub av1_decode_supported: bool,
    /// Whether this device has a hardware 10-bit HEVC (`HEVCProfileMain10`) decoder.
    pub hevc_10bit_decode_supported: bool,
    /// Whether this device has a hardware 10-bit AV1 (`AV1ProfileMain10`) decoder.
    pub av1_10bit_decode_supported: bool,
    pub control_address: SocketAddr,
    pub realtime_address: SocketAddr,
    pub connect_timeout: Duration,
    pub handshake_timeout: Duration,
    pub reconnect_backoff: Duration,
    pub poll_interval: Duration,
    pub maximum_tracking_age: Duration,
    pub clock_sync_interval: Duration,
    pub clock_sync_timeout: Duration,
    pub heartbeat_interval: Duration,
    pub peer_timeout: Duration,
}

impl NetworkWorkerConfig {
    pub(crate) fn m6_debug(control_address: SocketAddr, realtime_address: SocketAddr) -> Self {
        Self {
            avc_fixture_sink: false,
            avc_native_sink: false,
            pcvr_avc_sbs: false,
            headset_optics: false,
            headset_refresh_millihz: 0,
            desktop_layer_supported: true,
            meta_body_supported: false,
            av1_decode_supported: false,
            hevc_10bit_decode_supported: false,
            av1_10bit_decode_supported: false,
            control_address,
            realtime_address,
            connect_timeout: Duration::from_millis(500),
            handshake_timeout: Duration::from_secs(2),
            reconnect_backoff: Duration::from_millis(250),
            poll_interval: Duration::from_millis(1),
            maximum_tracking_age: Duration::from_millis(25),
            clock_sync_interval: Duration::from_millis(250),
            clock_sync_timeout: Duration::from_millis(500),
            heartbeat_interval: Duration::from_secs(1),
            peer_timeout: Duration::from_secs(3),
        }
    }

    /// Checks everything but the endpoints, which a worker spawned with a
    /// [`ServerTargetHandle`] takes from the target instead.
    fn validate_profile(self) -> Result<Self, NetworkWorkerError> {
        if (self.avc_native_sink && !self.avc_fixture_sink)
            || (self.pcvr_avc_sbs && !self.avc_native_sink)
        {
            return Err(NetworkWorkerError::InvalidConfiguration(
                "native AVC profile",
            ));
        }
        for (name, value) in [
            ("connect_timeout", self.connect_timeout),
            ("handshake_timeout", self.handshake_timeout),
            ("reconnect_backoff", self.reconnect_backoff),
            ("poll_interval", self.poll_interval),
            ("maximum_tracking_age", self.maximum_tracking_age),
            ("clock_sync_interval", self.clock_sync_interval),
            ("clock_sync_timeout", self.clock_sync_timeout),
            ("heartbeat_interval", self.heartbeat_interval),
            ("peer_timeout", self.peer_timeout),
        ] {
            if value.is_zero() {
                return Err(NetworkWorkerError::InvalidConfiguration(name));
            }
        }
        duration_ns(self.maximum_tracking_age)?;
        Ok(self)
    }

    fn validate(self) -> Result<Self, NetworkWorkerError> {
        let config = self.validate_profile()?;
        if self.control_address.ip().is_unspecified()
            || self.realtime_address.ip().is_unspecified()
            || self.control_address.port() == 0
            || self.realtime_address.port() == 0
        {
            return Err(NetworkWorkerError::InvalidConfiguration("debug_endpoint"));
        }
        Ok(config)
    }

    /// The configured endpoints, as the initial target.
    fn endpoints(self) -> ServerEndpoints {
        ServerEndpoints {
            control: self.control_address,
            realtime: self.realtime_address,
        }
    }

    /// This configuration aimed at `endpoints`.
    fn aimed_at(self, endpoints: ServerEndpoints) -> Self {
        Self {
            control_address: endpoints.control,
            realtime_address: endpoints.realtime,
            ..self
        }
    }

    #[cfg(test)]
    pub(crate) const fn avc_dimensions(self) -> (u32, u32) {
        if self.pcvr_avc_sbs {
            (640, 360)
        } else {
            (320, 180)
        }
    }

    fn accepts_video(
        self,
        configuration: snail_protocol::StreamProtocolConfiguration,
        content: snail_protocol::StreamContent,
    ) -> bool {
        let codec_ok = if self.pcvr_avc_sbs || self.avc_native_sink {
            configuration.codec == CodecId::AVC
                || configuration.codec == CodecId::HEVC
                || (self.av1_decode_supported && configuration.codec == CodecId::AV1)
        } else if self.avc_fixture_sink {
            configuration.codec == CodecId::AVC
        } else {
            configuration.codec == CodecId::SYNTHETIC_LAB
        };
        // Desktop content (UX-11) is one mono view; VR content is stereo.
        let desktop = !matches!(content, snail_protocol::StreamContent::Immersive);
        let layout = if self.pcvr_avc_sbs && !desktop {
            ViewLayout::StereoSideBySide
        } else {
            ViewLayout::Mono
        };
        if desktop && !self.pcvr_avc_sbs {
            return false;
        }
        if !codec_ok
            || configuration.view_layout != layout
            || !capabilities_for(self).supports(configuration)
        {
            return false;
        }
        let width = configuration.stream.width_pixels();
        let height = configuration.stream.height_pixels();
        if self.avc_native_sink {
            crate::image_layout::supported_native_extent(width, height)
        } else if self.avc_fixture_sink {
            (width, height, configuration.stream.refresh_rate_millihz()) == (320, 180, 30_000)
        } else {
            true
        }
    }
}

/// Fixed counters retained by the one-slot OpenXR-to-worker handoff.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct HandoffReport {
    pub published: u64,
    pub replaced: u64,
    pub contention_drops: u64,
    pub taken: u64,
}

#[derive(Debug)]
struct HandoffCounters {
    published: AtomicU64,
    replaced: AtomicU64,
    contention_drops: AtomicU64,
    taken: AtomicU64,
}

impl HandoffCounters {
    const fn new() -> Self {
        Self {
            published: AtomicU64::new(0),
            replaced: AtomicU64::new(0),
            contention_drops: AtomicU64::new(0),
            taken: AtomicU64::new(0),
        }
    }

    fn snapshot(&self) -> HandoffReport {
        HandoffReport {
            published: self.published.load(Ordering::Relaxed),
            replaced: self.replaced.load(Ordering::Relaxed),
            contention_drops: self.contention_drops.load(Ordering::Relaxed),
            taken: self.taken.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct QueuedTracking {
    snapshot: TrackingSnapshot,
    inputs: [Option<ControllerInputSnapshot>; 2],
}

/// Nonblocking bounded queue passing PC-sent haptics from network worker to Quest OpenXR thread.
#[derive(Clone, Default)]
pub(crate) struct HapticHandoff {
    queue: Arc<Mutex<VecDeque<HapticPulse>>>,
}

impl HapticHandoff {
    pub(crate) fn try_push(&self, pulse: HapticPulse) -> bool {
        let Ok(mut guard) = self.queue.try_lock() else {
            return false;
        };
        if guard.len() >= MAX_PENDING_HAPTICS {
            let _ = guard.pop_front();
        }
        guard.push_back(pulse);
        true
    }

    pub(crate) fn try_pop(&self) -> Option<HapticPulse> {
        self.queue.try_lock().ok().and_then(|mut q| q.pop_front())
    }

    pub(crate) fn clear(&self) {
        if let Ok(mut guard) = self.queue.try_lock() {
            guard.clear();
        }
    }
}

#[derive(Debug)]
struct HandoffShared {
    slot: Mutex<Option<QueuedTracking>>,
    wake: Condvar,
    stop_wake: Condvar,
    stop: AtomicBool,
    counters: HandoffCounters,
}

/// Cloneable publisher used only for nonblocking OpenXR-thread admission.
#[derive(Clone, Debug)]
pub(crate) struct TrackingHandoff {
    shared: Arc<HandoffShared>,
}

/// Result of one nonblocking publication attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum HandoffPublication {
    Published,
    Replaced,
    DroppedContention,
}

/// Result of one nonblocking video publication attempt.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VideoPublishOutcome {
    Published,
    Replaced,
    DependentDroppedBehindKeyframe,
    DroppedContention,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct VideoHandoffReport {
    pub published: u64,
    pub replaced: u64,
    pub dependent_dropped_behind_keyframe: u64,
    pub contention_drops: u64,
    pub taken: u64,
    pub generation_clears: u64,
    pub decoder_recovery_requests: u64,
    pub retained: bool,
    pub latest_frame_id: Option<u64>,
    pub presentation_selected: u64,
    pub presentation_late_drops: u64,
    pub presentation_contention: u64,
    pub e2e_latency: E2eLatencySnapshot,
    pub clock_mapper_revisions: u64,
    pub clock_map_failures: u64,
}

#[derive(Clone, Copy, Debug)]
struct QuestClockMapping {
    session_id: SessionId,
    mapper: ClockMapper,
}

#[derive(Debug)]
struct VideoHandoffShared {
    slot: Mutex<Option<QueuedCompleteFrame>>,
    notify: Condvar,
    generation: AtomicU64,
    active: AtomicBool,
    /// Packed `(width << 32) | height` (0 = unset) so geometry changes atomically without torn reads.
    negotiated_geometry: AtomicU64,
    /// `0` = AVC, `1` = HEVC.
    negotiated_codec: AtomicU8,
    /// Coded bit depth (`8` or `10`) from the active `StreamStart`.
    negotiated_color_depth: AtomicU8,
    published: AtomicU64,
    replaced: AtomicU64,
    dependent_dropped_behind_keyframe: AtomicU64,
    contention_drops: AtomicU64,
    taken: AtomicU64,
    generation_clears: AtomicU64,
    decoder_recovery_requests: AtomicU64,
    decoder_recovery_pending: AtomicU64,
    decoder_flush_epoch: AtomicU64,
    presentation_selected: AtomicU64,
    presentation_late_drops: AtomicU64,
    presentation_contention: AtomicU64,
    latency: Mutex<E2eLatencyHooks>,
    clock_mapping: Mutex<Option<QuestClockMapping>>,
    clock_mapper_revisions: AtomicU64,
    clock_map_failures: AtomicU64,
    /// Desktop source of the current stream; 0 for immersive content.
    desktop_source: AtomicU32,
    /// Warp of the current stream's frames (foveated encoding).
    foveation: Mutex<Option<FoveationParams>>,
    /// Active headset display refresh rate in millihertz (`0` = unset / use default).
    headset_refresh_millihz: AtomicU32,
    /// Measured OpenXR physical IPD and per-eye FOV (`(revision, optics)`).
    headset_optics: Mutex<Option<(u64, snail_core::HeadsetOptics)>>,
    /// Motion fields that accompany the frames (SSW, RFC-0007).
    ssw: crate::ssw::SswLink,
    /// Whether the device reported a hardware AV1 decoder at startup.
    av1_decode_supported: AtomicBool,
    /// Decision D5: disabled for the rest of this session after a runtime AV1 decoder open failure.
    av1_runtime_disabled: AtomicBool,
    /// Requests the network loop to drop and reconnect so the next `Hello` omits AV1.
    av1_fallback_reconnect: AtomicBool,
    /// Controlled by PC `SettingId::HAND_TRACKING` (`false` by default).
    hand_tracking_enabled: AtomicBool,
    /// The current session negotiated `HAND_TRACKING_V1`.
    hand_tracking_negotiated: AtomicBool,
    /// Latest-state OpenXR optical hand tracking slot (`HAND_TRACKING_V1`).
    hand_slot: Mutex<Option<HandTrackingSnapshot>>,
    /// Meta body tracking (`META_BODY_V1`).
    meta_body: crate::meta_body::MetaBodyLink,
    /// Whether the OpenXR proximity sensor detects the user wearing the headset.
    user_present: AtomicBool,
    /// Desktop mode: the user looks at the PC screen only, so VRChat sees the
    /// same frozen "user away" state as with the headset off the head.
    desktop_mode: AtomicBool,
}

#[derive(Debug)]
struct QueuedCompleteFrame {
    generation: u64,
    frame: CompleteSyntheticFrame,
}

/// Single complete-frame slot. Network publication and presentation
/// consumption are both nonblocking.
#[derive(Clone, Debug)]
pub(crate) struct VideoHandoff {
    shared: Arc<VideoHandoffShared>,
}

impl VideoHandoff {
    /// The motion fields of this stream's frames (SSW plan PR-7). They are
    /// side data of the video frames, so they travel with the video handoff.
    pub(crate) fn ssw(&self) -> &crate::ssw::SswLink {
        &self.shared.ssw
    }

    fn new() -> Self {
        Self {
            shared: Arc::new(VideoHandoffShared {
                slot: Mutex::new(None),
                notify: Condvar::new(),
                generation: AtomicU64::new(1),
                active: AtomicBool::new(false),
                negotiated_geometry: AtomicU64::new(0),
                negotiated_codec: AtomicU8::new(0),
                negotiated_color_depth: AtomicU8::new(snail_protocol::ColorDepth::Bit8.bits()),
                published: AtomicU64::new(0),
                replaced: AtomicU64::new(0),
                dependent_dropped_behind_keyframe: AtomicU64::new(0),
                contention_drops: AtomicU64::new(0),
                taken: AtomicU64::new(0),
                generation_clears: AtomicU64::new(0),
                decoder_recovery_requests: AtomicU64::new(0),
                decoder_recovery_pending: AtomicU64::new(0),
                decoder_flush_epoch: AtomicU64::new(0),
                presentation_selected: AtomicU64::new(0),
                presentation_late_drops: AtomicU64::new(0),
                presentation_contention: AtomicU64::new(0),
                latency: Mutex::new(E2eLatencyHooks::default()),
                clock_mapping: Mutex::new(None),
                clock_mapper_revisions: AtomicU64::new(0),
                clock_map_failures: AtomicU64::new(0),
                desktop_source: AtomicU32::new(0),
                foveation: Mutex::new(None),
                headset_refresh_millihz: AtomicU32::new(0),
                headset_optics: Mutex::new(None),
                ssw: crate::ssw::SswLink::default(),
                av1_decode_supported: AtomicBool::new(false),
                av1_runtime_disabled: AtomicBool::new(false),
                av1_fallback_reconnect: AtomicBool::new(false),
                hand_tracking_enabled: AtomicBool::new(false),
                hand_tracking_negotiated: AtomicBool::new(false),
                hand_slot: Mutex::new(None),
                meta_body: crate::meta_body::MetaBodyLink::default(),
                user_present: AtomicBool::new(true),
                desktop_mode: AtomicBool::new(false),
            }),
        }
    }

    pub(crate) fn set_hand_tracking_enabled(&self, enabled: bool) {
        self.shared
            .hand_tracking_enabled
            .store(enabled, Ordering::Release);
    }

    pub(crate) fn hand_tracking_enabled(&self) -> bool {
        self.shared.hand_tracking_enabled.load(Ordering::Acquire)
    }

    /// Tracked hands reach the PC: negotiated and switched on.
    pub(crate) fn hand_tracking_streaming(&self) -> bool {
        self.hand_tracking_enabled() && self.shared.hand_tracking_negotiated.load(Ordering::Acquire)
    }

    pub(crate) fn set_user_present(&self, present: bool) {
        self.shared.user_present.store(present, Ordering::Release);
    }

    pub(crate) fn user_present(&self) -> bool {
        self.shared.user_present.load(Ordering::Acquire)
    }

    pub(crate) fn set_desktop_mode(&self, on: bool) {
        self.shared.desktop_mode.store(on, Ordering::Release);
    }

    pub(crate) fn desktop_mode(&self) -> bool {
        self.shared.desktop_mode.load(Ordering::Acquire)
    }

    /// Whether the PC should see the user inside VRChat: wearing the headset
    /// and not in desktop mode. When false, tracking carries `USER_ABSENT`
    /// (the avatar keeps its last valid pose) and controller input is zeroed.
    pub(crate) fn in_world(&self) -> bool {
        self.user_present() && !self.desktop_mode()
    }

    /// Meta body tracking between the render thread and the network.
    pub(crate) fn meta_body(&self) -> &crate::meta_body::MetaBodyLink {
        &self.shared.meta_body
    }

    pub(crate) fn try_publish_hands(&self, snapshot: HandTrackingSnapshot) {
        if let Ok(mut slot) = self.shared.hand_slot.try_lock() {
            *slot = Some(snapshot);
        }
    }

    fn try_take_hands(&self) -> Option<HandTrackingSnapshot> {
        self.shared
            .hand_slot
            .try_lock()
            .ok()
            .and_then(|mut slot| slot.take())
    }

    pub(crate) fn set_av1_decode_supported(&self, supported: bool) {
        self.shared
            .av1_decode_supported
            .store(supported, Ordering::Release);
    }

    pub(crate) fn av1_available(&self) -> bool {
        self.shared.av1_decode_supported.load(Ordering::Acquire) && !self.is_av1_runtime_disabled()
    }

    pub(crate) fn is_av1_runtime_disabled(&self) -> bool {
        self.shared.av1_runtime_disabled.load(Ordering::Acquire)
    }

    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) fn disable_av1_and_request_reconnect(&self) {
        self.shared
            .av1_runtime_disabled
            .store(true, Ordering::Release);
        self.shared
            .av1_fallback_reconnect
            .store(true, Ordering::Release);
        self.end_generation();
    }

    fn take_av1_fallback_reconnect(&self) -> bool {
        self.shared
            .av1_fallback_reconnect
            .swap(false, Ordering::AcqRel)
    }

    /// Records the observed headset display refresh rate in millihertz (`FX-4`).
    pub(crate) fn set_headset_refresh_millihz(&self, millihz: u32) {
        if (45_000..=144_000).contains(&millihz) {
            self.shared
                .headset_refresh_millihz
                .store(millihz, Ordering::Release);
        }
    }

    /// Records the live OpenXR physical IPD and per-eye FOV (`OPTICS_V1`).
    pub(crate) fn set_headset_optics(&self, optics: snail_core::HeadsetOptics) {
        if !optics.is_valid() {
            return;
        }
        if let Ok(mut slot) = self.shared.headset_optics.lock() {
            let next_rev = slot.map_or(1, |(rev, _)| rev.saturating_add(1));
            *slot = Some((next_rev, optics));
        }
    }

    /// Latest live OpenXR optics and its monotonic revision.
    pub(crate) fn headset_optics(&self) -> Option<(u64, snail_core::HeadsetOptics)> {
        self.shared.headset_optics.lock().ok().and_then(|s| *s)
    }

    /// Observed headset display refresh rate in millihertz, or `0` if unset.
    pub(crate) fn headset_refresh_millihz(&self) -> u32 {
        self.shared.headset_refresh_millihz.load(Ordering::Acquire)
    }

    /// The stream shows desktop `source` (UX-11), or immersive content.
    pub(crate) fn set_desktop_source(&self, source: Option<u32>) {
        self.shared
            .desktop_source
            .store(source.unwrap_or(0), Ordering::Release);
    }

    /// Desktop source of the current stream; `None` while immersive.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn desktop_source(&self) -> Option<u32> {
        Some(self.shared.desktop_source.load(Ordering::Acquire)).filter(|source| *source != 0)
    }

    /// Warp of the stream's frames, from its `StreamStart`.
    pub(crate) fn set_foveation(&self, foveation: Option<FoveationParams>) {
        if let Ok(mut slot) = self.shared.foveation.lock() {
            *slot = foveation;
        }
    }

    /// The warp to undo when presenting frames of the current stream.
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn foveation(&self) -> Option<FoveationParams> {
        self.shared.foveation.lock().ok().and_then(|slot| *slot)
    }

    pub(crate) fn set_negotiated_geometry(&self, width: u32, height: u32) {
        let packed = (u64::from(width) << 32) | u64::from(height);
        self.shared
            .negotiated_geometry
            .store(packed, Ordering::Release);
    }

    pub(crate) fn set_negotiated_stream(&self, width: u32, height: u32, codec: CodecId) {
        self.set_negotiated_geometry(width, height);
        self.shared
            .negotiated_codec
            .store(codec.get(), Ordering::Release);
    }

    pub(crate) fn set_negotiated_color_depth(&self, depth: snail_protocol::ColorDepth) {
        self.shared
            .negotiated_color_depth
            .store(depth.bits(), Ordering::Release);
    }

    fn clear_negotiated_geometry(&self) {
        self.shared.negotiated_geometry.store(0, Ordering::Release);
        self.shared.negotiated_codec.store(0, Ordering::Release);
        self.shared
            .negotiated_color_depth
            .store(snail_protocol::ColorDepth::Bit8.bits(), Ordering::Release);
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn negotiated_color_depth(&self) -> snail_protocol::ColorDepth {
        snail_protocol::ColorDepth::from_wire(
            self.shared.negotiated_color_depth.load(Ordering::Acquire),
        )
        .unwrap_or(snail_protocol::ColorDepth::Bit8)
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn negotiated_codec(&self) -> Option<snail_codec::VideoCodec> {
        // `None` while no stream is negotiated, or for a wire codec this build cannot decode:
        // never a default family.
        let id = CodecId::new(self.shared.negotiated_codec.load(Ordering::Acquire))?;
        snail_codec::VideoCodec::from_codec_id(id).ok()
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn negotiated_geometry(&self) -> Option<(u32, u32)> {
        let packed = self.shared.negotiated_geometry.load(Ordering::Acquire);
        if packed == 0 {
            return None;
        }
        let width = (packed >> 32) as u32;
        let height = (packed & 0xffff_ffff) as u32;
        if width == 0 || height == 0 {
            None
        } else {
            Some((width, height))
        }
    }

    pub(crate) fn publish_clock_mapper(&self, session_id: SessionId, mapper: ClockMapper) {
        if let Ok(mut slot) = self.shared.clock_mapping.lock() {
            *slot = Some(QuestClockMapping { session_id, mapper });
            self.shared
                .clock_mapper_revisions
                .store(mapper.revision(), Ordering::Release);
        }
    }

    pub(crate) fn clear_clock_mapper(&self) {
        if let Ok(mut slot) = self.shared.clock_mapping.lock() {
            *slot = None;
        }
        self.shared
            .clock_mapper_revisions
            .store(0, Ordering::Release);
    }

    pub(crate) fn observe_present_timing(
        &self,
        present_now: TimestampNs,
        render_pose_time: TimestampNs,
        source_time: TimestampNs,
        predicted_display: Option<TimestampNs>,
    ) {
        let mapped_source = if source_time.domain() == ClockDomain::Pc {
            self.shared.clock_mapping.try_lock().ok().and_then(|slot| {
                slot.as_ref().and_then(|mapping| {
                    match mapping
                        .mapper
                        .pc_to_headset(mapping.session_id, source_time, present_now)
                    {
                        Ok(mapped) => Some(mapped),
                        Err(_) => {
                            self.shared
                                .clock_map_failures
                                .fetch_add(1, Ordering::Relaxed);
                            None
                        }
                    }
                })
            })
        } else {
            None
        };
        if let Ok(mut latency) = self.shared.latency.try_lock() {
            let _ = latency.observe_pose_age_at_present(present_now, render_pose_time);
            if let Some(mapped) = mapped_source {
                let _ = latency.observe_source_mapped_to_present(present_now, mapped);
            }
            latency.observe_selected(source_time, present_now, predicted_display);
        }
    }

    pub(crate) fn observe_quest_reassembly_ns(&self, reassembly_ns: i64) {
        if let Ok(mut latency) = self.shared.latency.try_lock() {
            latency.observe_quest_reassembly(reassembly_ns);
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn observe_quest_decode_ns(
        &self,
        decode_ns: i64,
        source_time: TimestampNs,
        decoded_at: TimestampNs,
    ) {
        if let Ok(mut latency) = self.shared.latency.try_lock() {
            latency.observe_quest_decode(decode_ns);
            latency.observe_decoded(source_time, decoded_at);
        }
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn observe_quest_ahb_convert_ns(&self, ahb_ns: i64) {
        if let Ok(mut latency) = self.shared.latency.try_lock() {
            latency.observe_quest_ahb_convert(ahb_ns);
        }
    }

    pub(crate) fn observe_lan_source_to_receive_hs(
        &self,
        receive_time: TimestampNs,
        source_time: TimestampNs,
    ) {
        if source_time.domain() != ClockDomain::Pc {
            return;
        }
        let mapped_source = self.shared.clock_mapping.try_lock().ok().and_then(|slot| {
            slot.as_ref().and_then(|mapping| {
                mapping
                    .mapper
                    .pc_to_headset(mapping.session_id, source_time, receive_time)
                    .ok()
            })
        });
        if let Some(mapped) = mapped_source {
            if let Ok(mut latency) = self.shared.latency.try_lock() {
                let _ = latency.observe_headset_lan_source_to_receive(receive_time, mapped);
            }
        }
    }

    pub(crate) fn telemetry_snapshot(&self) -> (E2eLatencySnapshot, u64) {
        let snap = self
            .shared
            .latency
            .try_lock()
            .map(|latency| latency.snapshot())
            .unwrap_or_default();
        let drops = self.shared.presentation_late_drops.load(Ordering::Relaxed);
        (snap, drops)
    }

    /// Whether the decoder thread has read the last published frame.
    fn is_drained(&self) -> bool {
        self.shared.slot.try_lock().is_ok_and(|slot| {
            let generation = self.shared.generation.load(Ordering::Acquire);
            slot.as_ref()
                .is_none_or(|queued| queued.generation != generation)
        })
    }

    #[cfg(test)]
    fn try_publish(&self, frame: CompleteSyntheticFrame) -> VideoPublishOutcome {
        self.try_publish_behind(frame, false)
    }

    /// With `keep_queued` a frame the decoder has not taken yet stays, and
    /// `frame` is the one lost: nothing the decoder has or will have breaks.
    fn try_publish_behind(
        &self,
        frame: CompleteSyntheticFrame,
        keep_queued: bool,
    ) -> VideoPublishOutcome {
        match self.shared.slot.try_lock() {
            Ok(mut slot) => {
                let generation = self.shared.generation.load(Ordering::Acquire);
                let incoming_keyframe = frame.metadata.flags.contains(FrameFlags::KEYFRAME);
                if slot.as_ref().is_some_and(|existing| {
                    existing.generation == generation
                        && (keep_queued
                            || existing.frame.metadata.flags.contains(FrameFlags::KEYFRAME))
                }) && !incoming_keyframe
                {
                    // FX-2: never let a dependent P-frame overwrite an unread
                    // keyframe waiting for the decoder thread.
                    self.shared
                        .dependent_dropped_behind_keyframe
                        .fetch_add(1, Ordering::Relaxed);
                    return VideoPublishOutcome::DependentDroppedBehindKeyframe;
                }
                let replaced = slot
                    .replace(QueuedCompleteFrame { generation, frame })
                    .is_some_and(|existing| existing.generation == generation);
                if replaced {
                    self.shared.replaced.fetch_add(1, Ordering::Relaxed);
                }
                self.shared.published.fetch_add(1, Ordering::Relaxed);
                self.shared.notify.notify_all();
                if replaced {
                    VideoPublishOutcome::Replaced
                } else {
                    VideoPublishOutcome::Published
                }
            }
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => {
                self.shared.contention_drops.fetch_add(1, Ordering::Relaxed);
                VideoPublishOutcome::DroppedContention
            }
        }
    }

    /// Signals the network worker that the decoder sink broke reference chain
    /// or hit its watchdog and requires a fresh IDR from the server.
    #[cfg_attr(not(any(test, target_os = "android")), allow(dead_code))]
    pub(crate) fn request_decoder_recovery(&self) {
        self.shared
            .decoder_recovery_requests
            .fetch_add(1, Ordering::Relaxed);
        self.shared
            .decoder_recovery_pending
            .fetch_add(1, Ordering::Release);
    }

    fn take_decoder_recovery_requests(&self) -> u64 {
        self.shared
            .decoder_recovery_pending
            .swap(0, Ordering::AcqRel)
    }

    /// Requests an in-band MediaCodec flush without incrementing the visible
    /// stream generation (preserving the last rendered frame while awaiting an IDR).
    pub(crate) fn request_decoder_flush(&self) {
        self.shared
            .decoder_flush_epoch
            .fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.shared.slot.try_lock() {
            if slot
                .as_ref()
                .is_some_and(|queued| !queued.frame.metadata.flags.contains(FrameFlags::KEYFRAME))
            {
                *slot = None;
            }
        }
        self.shared.notify.notify_all();
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn decoder_flush_epoch(&self) -> u64 {
        self.shared.decoder_flush_epoch.load(Ordering::Acquire)
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn has_pending_keyframe(&self) -> bool {
        let generation = self.shared.generation.load(Ordering::Acquire);
        self.shared.slot.try_lock().is_ok_and(|slot| {
            slot.as_ref().is_some_and(|queued| {
                queued.generation == generation
                    && queued.frame.metadata.flags.contains(FrameFlags::KEYFRAME)
            })
        })
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn notify_waiters(&self) {
        self.shared.notify.notify_all();
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn wait_for_publish(&self, timeout: Duration, stop: &AtomicBool) {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(guard) = self.shared.slot.lock() else {
            return;
        };
        let generation = self.shared.generation.load(Ordering::Acquire);
        if guard
            .as_ref()
            .is_some_and(|queued| queued.generation == generation)
        {
            return;
        }
        let _ = self.shared.notify.wait_timeout(guard, timeout);
    }

    #[cfg(any(test, target_os = "android"))]
    pub(crate) fn try_take(&self) -> Option<CompleteSyntheticFrame> {
        let mut slot = match self.shared.slot.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => return None,
        };
        let current_generation = self.shared.generation.load(Ordering::Acquire);
        let frame = slot
            .take()
            .filter(|queued| queued.generation == current_generation)
            .map(|queued| queued.frame);
        if frame.is_some() {
            self.shared.taken.fetch_add(1, Ordering::Relaxed);
        }
        frame
    }

    fn begin_generation(&self) {
        self.invalidate_generation();
        self.shared.active.store(true, Ordering::Release);
    }

    #[cfg(target_os = "android")]
    pub(crate) fn decoder_generation(&self) -> (u64, bool) {
        (
            self.shared.generation.load(Ordering::Acquire),
            self.shared.active.load(Ordering::Acquire),
        )
    }

    fn end_generation(&self) {
        self.shared.active.store(false, Ordering::Release);
        self.clear_negotiated_geometry();
        self.invalidate_generation();
    }

    fn invalidate_generation(&self) {
        self.shared.generation.fetch_add(1, Ordering::AcqRel);
        if let Ok(mut slot) = self.shared.slot.try_lock() {
            *slot = None;
        }
        self.shared
            .generation_clears
            .fetch_add(1, Ordering::Relaxed);
        self.shared.notify.notify_all();
    }

    pub(crate) fn select_for_presentation(&self, now: TimestampNs) -> VideoPresentationSelection {
        if !self.shared.active.load(Ordering::Acquire) {
            return VideoPresentationSelection::Local;
        }
        let mut slot = match self.shared.slot.try_lock() {
            Ok(slot) => slot,
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => {
                self.shared
                    .presentation_contention
                    .fetch_add(1, Ordering::Relaxed);
                return VideoPresentationSelection::ReuseRemote;
            }
        };
        let current_generation = self.shared.generation.load(Ordering::Acquire);
        let Some(queued) = slot.take() else {
            return VideoPresentationSelection::ReuseRemote;
        };
        if queued.generation != current_generation {
            return VideoPresentationSelection::ReuseRemote;
        }
        self.shared.taken.fetch_add(1, Ordering::Relaxed);
        if now.domain() != ClockDomain::Headset
            || crate::video::too_late_to_show(queued.frame.metadata.target_display_time, now)
        {
            self.shared
                .presentation_late_drops
                .fetch_add(1, Ordering::Relaxed);
            return VideoPresentationSelection::ReuseRemote;
        }
        self.shared
            .presentation_selected
            .fetch_add(1, Ordering::Relaxed);
        self.observe_present_timing(
            now,
            queued.frame.metadata.render_pose_time,
            queued.frame.metadata.source_time,
            None,
        );
        VideoPresentationSelection::Remote {
            frame_id: queued.frame.metadata.frame_id,
            source_time: queued.frame.metadata.source_time,
        }
    }

    #[cfg_attr(not(any(target_os = "android", test)), allow(dead_code))]
    pub(crate) fn report(&self) -> VideoHandoffReport {
        let current_generation = self.shared.generation.load(Ordering::Acquire);
        let (retained, latest_frame_id) =
            self.shared
                .slot
                .try_lock()
                .map_or((false, None), |slot| match slot.as_ref() {
                    Some(queued) if queued.generation == current_generation => {
                        (true, Some(queued.frame.metadata.frame_id.get()))
                    }
                    Some(_) | None => (false, None),
                });
        let e2e_latency = self
            .shared
            .latency
            .try_lock()
            .map(|latency| latency.snapshot())
            .unwrap_or_default();
        VideoHandoffReport {
            published: self.shared.published.load(Ordering::Relaxed),
            replaced: self.shared.replaced.load(Ordering::Relaxed),
            dependent_dropped_behind_keyframe: self
                .shared
                .dependent_dropped_behind_keyframe
                .load(Ordering::Relaxed),
            contention_drops: self.shared.contention_drops.load(Ordering::Relaxed),
            taken: self.shared.taken.load(Ordering::Relaxed),
            generation_clears: self.shared.generation_clears.load(Ordering::Relaxed),
            decoder_recovery_requests: self
                .shared
                .decoder_recovery_requests
                .load(Ordering::Relaxed),
            retained,
            latest_frame_id,
            presentation_selected: self.shared.presentation_selected.load(Ordering::Relaxed),
            presentation_late_drops: self.shared.presentation_late_drops.load(Ordering::Relaxed),
            presentation_contention: self.shared.presentation_contention.load(Ordering::Relaxed),
            e2e_latency,
            clock_mapper_revisions: self.shared.clock_mapper_revisions.load(Ordering::Relaxed),
            clock_map_failures: self.shared.clock_map_failures.load(Ordering::Relaxed),
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum VideoPresentationSelection {
    Remote {
        frame_id: snail_core::FrameId,
        source_time: TimestampNs,
    },
    ReuseRemote,
    Local,
}

impl TrackingHandoff {
    fn new() -> Self {
        Self {
            shared: Arc::new(HandoffShared {
                slot: Mutex::new(None),
                wake: Condvar::new(),
                stop_wake: Condvar::new(),
                stop: AtomicBool::new(false),
                counters: HandoffCounters::new(),
            }),
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn try_publish(&self, snapshot: TrackingSnapshot) -> HandoffPublication {
        self.try_publish_with_controls(snapshot, [None, None])
    }

    pub(crate) fn try_publish_with_controls(
        &self,
        snapshot: TrackingSnapshot,
        inputs: [Option<ControllerInputSnapshot>; 2],
    ) -> HandoffPublication {
        match self.shared.slot.try_lock() {
            Ok(mut slot) => {
                let replaced = slot.replace(QueuedTracking { snapshot, inputs }).is_some();
                self.shared
                    .counters
                    .published
                    .fetch_add(1, Ordering::Relaxed);
                if replaced {
                    self.shared
                        .counters
                        .replaced
                        .fetch_add(1, Ordering::Relaxed);
                }
                drop(slot);
                self.shared.wake.notify_one();
                if replaced {
                    HandoffPublication::Replaced
                } else {
                    HandoffPublication::Published
                }
            }
            Err(TryLockError::WouldBlock | TryLockError::Poisoned(_)) => {
                self.shared
                    .counters
                    .contention_drops
                    .fetch_add(1, Ordering::Relaxed);
                HandoffPublication::DroppedContention
            }
        }
    }

    #[cfg_attr(not(test), allow(dead_code))]
    fn take(&self) -> Option<TrackingSnapshot> {
        self.take_with_controls().map(|(snapshot, _)| snapshot)
    }

    fn take_with_controls(
        &self,
    ) -> Option<(TrackingSnapshot, [Option<ControllerInputSnapshot>; 2])> {
        let mut slot = self
            .shared
            .slot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let value = slot.take().map(|queued| (queued.snapshot, queued.inputs));
        drop(slot);
        if value.is_some() {
            self.shared.counters.taken.fetch_add(1, Ordering::Relaxed);
        }
        value
    }

    fn wait(&self, timeout: Duration) {
        let slot = self
            .shared
            .slot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if slot.is_none() && !self.should_stop() {
            let _ = self.shared.wake.wait_timeout(slot, timeout);
        }
    }

    fn wait_for_stop_or_timeout(&self, timeout: Duration) {
        let started = Instant::now();
        let mut slot = self
            .shared
            .slot
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        loop {
            if self.should_stop() {
                return;
            }
            let Some(remaining) = timeout.checked_sub(started.elapsed()) else {
                return;
            };
            if remaining.is_zero() {
                return;
            }
            let (guard, result) = self
                .shared
                .stop_wake
                .wait_timeout(slot, remaining)
                .unwrap_or_else(|error| error.into_inner());
            slot = guard;
            if result.timed_out() {
                return;
            }
        }
    }

    pub(crate) fn request_stop(&self) {
        self.shared.stop.store(true, Ordering::Release);
        self.shared.wake.notify_all();
        self.shared.stop_wake.notify_all();
    }

    fn should_stop(&self) -> bool {
        self.shared.stop.load(Ordering::Acquire)
    }

    pub(crate) fn report(&self) -> HandoffReport {
        self.shared.counters.snapshot()
    }
}

/// Bounded final report returned when the M6 network worker stops.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct NetworkWorkerReport {
    pub avc_decoder: Option<crate::decode_sink::SinkReport>,
    pub connection_attempts: u64,
    pub sessions_established: u64,
    pub reconnects: u64,
    pub handshake_failures: u64,
    /// Handshakes retried with an older proposal after an exact-version server closed.
    pub version_downgrades: u64,
    /// Minor selected by the server for the most recent session.
    pub negotiated_minor: Option<u16>,
    pub disconnects: u64,
    pub tracking_taken: u64,
    pub tracking_expired: u64,
    pub tracking_encoded: u64,
    pub tracking_sent: u64,
    pub tracking_would_block: u64,
    pub tracking_generation_changes: u64,
    pub heartbeats_sent: u64,
    pub clock_sync_requests_sent: u64,
    pub clock_sync_completions_sent: u64,
    pub clock_sync_timeouts: u64,
    pub clock_samples_accepted: u64,
    pub clock_outliers_rejected: u64,
    pub invalid_datagrams: u64,
    pub invalid_control_frames: u64,
    pub peer_timeouts: u64,
    pub handoff: HandoffReport,
    pub stream_starts: u64,
    pub stream_ready_sent: u64,
    pub duplicate_stream_starts: u64,
    pub stream_stops: u64,
    pub video_datagrams_received: u64,
    pub downlink_audio_packets_received: u64,
    /// Datagrams and complete frames of the native desktop layer stream.
    pub layer_datagrams_received: u64,
    pub layer_frames_completed: u64,
    pub uplink_mic_packets_sent: u64,
    pub keyframe_requests_sent: u64,
    pub keyframe_request_retries: u64,
    pub keyframe_requests_coalesced: u64,
    pub recovery_keyframes_completed: u64,
    pub video_feedbacks_sent: u64,
    pub client_telemetries_sent: u64,
    /// `MotionFieldChunk` datagrams accepted (SSW, `SSW_V1` sessions only).
    pub ssw_chunks_received: u64,
    /// `SswTelemetry` datagrams sent (1 Hz while streaming).
    pub ssw_telemetries_sent: u64,
    /// Request-to-assembled-IDR time: <50, 50–100, 100–250, >=250 ms.
    pub recovery_request_to_idr_buckets: [u64; 4],
    pub recovery_request_to_idr_max_ns: u64,
    pub dependent_frames_suppressed: u64,
    pub avc_frame_id_gap_events: u64,
    pub avc_missing_frame_ids: u64,
    pub video_assembly: AssemblyReport,
    pub video_handoff: VideoHandoffReport,
    pub shutdown_elapsed_ns: u64,
    /// Kernel-effective realtime socket tuning of the latest session.
    pub udp_socket_tuning: Option<snail_transport::AppliedSocketTuning>,
    pub terminal_error: Option<String>,
}

impl NetworkWorkerReport {
    fn record_session(&mut self) {
        if self.sessions_established != 0 {
            self.reconnects = self.reconnects.saturating_add(1);
        }
        self.sessions_established = self.sessions_established.saturating_add(1);
        self.terminal_error = None;
    }

    fn record_tracking_send(&mut self, outcome: SendOutcome) {
        match outcome {
            SendOutcome::Sent { .. } => {
                self.tracking_sent = self.tracking_sent.saturating_add(1);
            }
            SendOutcome::WouldBlock => {
                self.tracking_would_block = self.tracking_would_block.saturating_add(1);
            }
            SendOutcome::DroppedExpired => {
                self.tracking_expired = self.tracking_expired.saturating_add(1);
            }
        }
    }
}

/// Handle whose shutdown wait is explicitly bounded.
pub(crate) struct NetworkWorkerHandle {
    #[cfg(target_os = "android")]
    decoder: Option<crate::decode_sink::SinkHandle>,
    handoff: TrackingHandoff,
    video_handoff: VideoHandoff,
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    haptic_handoff: HapticHandoff,
    connection: ConnectionStatusHandle,
    remote_settings: RemoteSettingsHandle,
    desktop: DesktopHandle,
    overlay_ex: crate::overlay_ex::OverlayExHandle,
    target: ServerTargetHandle,
    report_rx: mpsc::Receiver<NetworkWorkerReport>,
    join: Option<JoinHandle<()>>,
}

impl NetworkWorkerHandle {
    #[cfg(target_os = "android")]
    pub(crate) fn native_handoff(&self) -> Option<crate::native_handoff::Handoff> {
        self.decoder.as_ref().map(|d| d.native_handoff())
    }
    pub(crate) fn handoff(&self) -> TrackingHandoff {
        self.handoff.clone()
    }

    pub(crate) fn video_handoff(&self) -> VideoHandoff {
        self.video_handoff.clone()
    }

    /// Readable connection state for logs and the in-headset menu.
    pub(crate) fn connection_status(&self) -> ConnectionStatusHandle {
        self.connection.clone()
    }

    /// The PC the worker connects to; the menu changes it (UX-9).
    pub(crate) fn server_target(&self) -> ServerTargetHandle {
        self.target.clone()
    }

    /// The PC's settings and the way to change them (protocol v0.7).
    pub(crate) fn remote_settings(&self) -> RemoteSettingsHandle {
        self.remote_settings.clone()
    }

    /// The PC's monitors and which one is shown (UX-11).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn desktop(&self) -> DesktopHandle {
        self.desktop.clone()
    }

    /// Host telemetry, VR notifications, and VRChat OSC chatbox (`OVERLAY_EX_V1`).
    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn overlay_ex(&self) -> crate::overlay_ex::OverlayExHandle {
        self.overlay_ex.clone()
    }

    #[cfg_attr(not(target_os = "android"), allow(dead_code))]
    pub(crate) fn haptic_handoff(&self) -> HapticHandoff {
        self.haptic_handoff.clone()
    }

    pub(crate) fn shutdown(
        mut self,
        timeout: Duration,
    ) -> Result<NetworkWorkerReport, NetworkWorkerError> {
        let shutdown_started = Instant::now();
        self.handoff.request_stop();
        #[cfg(target_os = "android")]
        if let Some(decoder) = &self.decoder {
            decoder.request_stop();
        }
        let mut report = self
            .report_rx
            .recv_timeout(timeout)
            .map_err(|_| NetworkWorkerError::ShutdownTimeout)?;
        if let Some(join) = self.join.take() {
            join.join()
                .map_err(|_| NetworkWorkerError::WorkerPanicked)?;
        }
        #[cfg(target_os = "android")]
        if let Some(decoder) = self.decoder.take() {
            report.avc_decoder = Some(
                decoder
                    .shutdown(
                        timeout
                            .checked_sub(shutdown_started.elapsed())
                            .ok_or(NetworkWorkerError::ShutdownTimeout)?,
                    )
                    .map_err(NetworkWorkerError::Decoder)?,
            );
        }
        report.shutdown_elapsed_ns = elapsed_ns(shutdown_started);
        Ok(report)
    }
}

impl Drop for NetworkWorkerHandle {
    fn drop(&mut self) {
        self.handoff.request_stop();
    }
}

/// Creates exactly one worker aimed at the configured endpoints.
#[cfg_attr(not(test), allow(dead_code))] // The app uses a target (UX-9).
pub(crate) fn spawn_network_worker<F>(
    config: NetworkWorkerConfig,
    clock: F,
) -> Result<NetworkWorkerHandle, NetworkWorkerError>
where
    F: Fn() -> Result<TimestampNs, String> + Send + Sync + 'static,
{
    let config = config.validate()?;
    let target = ServerTargetHandle::new(Some(config.endpoints()));
    spawn_network_worker_with_target(config, target, clock)
}

/// [`spawn_network_worker_with_pairing`] without a place to store pairings:
/// only servers that do not pair can be used.
#[cfg_attr(not(test), allow(dead_code))] // The app always pairs.
pub(crate) fn spawn_network_worker_with_target<F>(
    config: NetworkWorkerConfig,
    target: ServerTargetHandle,
    clock: F,
) -> Result<NetworkWorkerHandle, NetworkWorkerError>
where
    F: Fn() -> Result<TimestampNs, String> + Send + Sync + 'static,
{
    spawn_network_worker_with_pairing(config, target, PairingHandle::new(None), clock)
}

/// Creates exactly one worker and its one-slot publisher. The worker connects
/// to whatever `target` holds (and stays idle while it holds nothing); the
/// endpoints inside `config` are ignored. `pairing` carries the user's orders
/// and where the secrets live.
pub(crate) fn spawn_network_worker_with_pairing<F>(
    config: NetworkWorkerConfig,
    target: ServerTargetHandle,
    pairing: PairingHandle,
    clock: F,
) -> Result<NetworkWorkerHandle, NetworkWorkerError>
where
    F: Fn() -> Result<TimestampNs, String> + Send + Sync + 'static,
{
    let config = config.validate_profile()?;
    let handoff = TrackingHandoff::new();
    let video_handoff = VideoHandoff::new();
    video_handoff.set_av1_decode_supported(config.av1_decode_supported);
    if config.headset_refresh_millihz != 0 {
        video_handoff.set_headset_refresh_millihz(config.headset_refresh_millihz);
    }
    let haptic_handoff = HapticHandoff::default();
    #[cfg(target_os = "android")]
    let decoder = if config.avc_fixture_sink {
        Some(
            crate::decode_sink::spawn(
                video_handoff.clone(),
                handoff.clone(),
                config.avc_native_sink,
                config.pcvr_avc_sbs,
            )
            .map_err(NetworkWorkerError::Decoder)?,
        )
    } else {
        None
    };
    let worker_handoff = handoff.clone();
    let worker_video_handoff = video_handoff.clone();
    let worker_haptic_handoff = haptic_handoff.clone();
    let connection = ConnectionStatusHandle::new(target.get().1.map(|endpoints| endpoints.control));
    let worker_connection = connection.clone();
    let worker_target = target.clone();
    let remote_settings = RemoteSettingsHandle::default();
    let worker_remote_settings = remote_settings.clone();
    let desktop = DesktopHandle::default();
    let worker_desktop = desktop.clone();
    let overlay_ex = crate::overlay_ex::OverlayExHandle::default();
    let worker_overlay_ex = overlay_ex.clone();
    let (report_tx, report_rx) = mpsc::sync_channel(1);
    let join = thread::Builder::new()
        .name("snailxr-m6-network".to_owned())
        .spawn(move || {
            let report = run_worker(
                config,
                &worker_handoff,
                &worker_video_handoff,
                &worker_haptic_handoff,
                &worker_connection,
                &worker_remote_settings,
                &worker_desktop,
                &worker_overlay_ex,
                &worker_target,
                &pairing,
                &clock,
            );
            let _ = report_tx.send(report);
        })
        .map_err(NetworkWorkerError::Spawn)?;
    Ok(NetworkWorkerHandle {
        #[cfg(target_os = "android")]
        decoder,
        handoff,
        video_handoff,
        haptic_handoff,
        connection,
        remote_settings,
        desktop,
        overlay_ex,
        target,
        report_rx,
        join: Some(join),
    })
}

#[allow(clippy::too_many_arguments)]
fn run_worker<F>(
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    video_handoff: &VideoHandoff,
    haptic_handoff: &HapticHandoff,
    connection: &ConnectionStatusHandle,
    remote_settings: &RemoteSettingsHandle,
    desktop: &DesktopHandle,
    overlay_ex: &crate::overlay_ex::OverlayExHandle,
    target: &ServerTargetHandle,
    pairing: &PairingHandle,
    clock: &F,
) -> NetworkWorkerReport
where
    F: Fn() -> Result<TimestampNs, String>,
{
    let mut report = NetworkWorkerReport::default();
    let mut proposal = current_version();
    let mut last_negotiated_version: Option<ProtocolVersion> = None;
    let mut consecutive_failures: u32 = 0;
    let mut aimed_revision = None;
    let mut last_target: Option<(IpAddr, Option<[u8; 16]>)> = None;
    let mut gate = PairingGate::new(pairing.clone());
    while !handoff.should_stop() {
        let (target_revision, endpoints) = target.get();
        if aimed_revision != Some(target_revision) {
            // Execute any pending Forget/Reset for the previous PC before switching away.
            if let Some((prev_addr, prev_hint)) = last_target {
                gate.flush_ending_command(prev_addr, prev_hint);
            }
            // A new PC: forget the old one's protocol and failure.
            aimed_revision = Some(target_revision);
            last_target = endpoints.map(|e| (e.control.ip(), target.server_id()));
            proposal = current_version();
            last_negotiated_version = None;
            consecutive_failures = 0;
            gate.reset();
            connection.update(|status| {
                status.server = endpoints.map(|endpoints| endpoints.control);
                status.negotiated = None;
                status.compatibility_mode = false;
                status.issue = None;
            });
        }
        let Some(endpoints) = endpoints else {
            connection.update(|status| status.phase = ConnectionPhase::Idle);
            handoff.wait_for_stop_or_timeout(config.reconnect_backoff);
            continue;
        };
        let config = config.aimed_at(endpoints);
        let address = endpoints.control.ip();
        let server_id = target.server_id();
        gate.turn(address, server_id, Instant::now());
        if gate.holding() {
            // Waiting for the user: nothing is sent to the PC meanwhile.
            connection.update(|status| {
                status.phase = ConnectionPhase::AwaitingPairing;
                status.negotiated = None;
                status.compatibility_mode = false;
                status.issue = None;
            });
            handoff.wait_for_stop_or_timeout(config.reconnect_backoff);
            continue;
        }
        let mut attempt_pairing = gate.attempt(address, server_id);
        report.connection_attempts = report.connection_attempts.saturating_add(1);
        let attempt = report.connection_attempts;
        connection.update(|status| {
            status.phase = ConnectionPhase::Connecting;
            status.attempt = attempt;
        });
        match connect_session(
            config,
            proposal,
            &mut attempt_pairing,
            handoff,
            video_handoff,
            target,
            target_revision,
            &mut report,
        ) {
            Ok(mut session) => {
                gate.succeeded(&attempt_pairing);
                last_negotiated_version = Some(session.version);
                consecutive_failures = 0;
                // A downgraded session re-probes the newest version next time so
                // an updated PC is used without restarting the app.
                proposal = current_version();
                report.record_session();
                connection.update(|status| {
                    status.phase = ConnectionPhase::SyncingClock;
                    status.negotiated = Some(session.version);
                    status.compatibility_mode = session.version.minor < current_version().minor;
                    status.issue = None;
                });
                let mut phases = SessionPhases::new(connection);
                remote_settings.begin_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::SETTINGS_V1,
                ));
                remote_settings.begin_body_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::BODY_V1,
                ));
                remote_settings.begin_tracking(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::TRACKING_V1,
                ));
                remote_settings.begin_streamers(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::STREAMERS_V1,
                ));
                remote_settings.begin_space_drag(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::SPACE_DRAG_V1,
                ));
                desktop.begin_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::DESKTOP_V1,
                ));
                desktop.set_pointer_available(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::POINTER_V1,
                ));
                desktop.set_overlay_available(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::DESKTOP_OVERLAY_V1,
                ));
                desktop.set_keyboard_available(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::KEYBOARD_V1,
                ));
                desktop.set_text_input_available(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::TEXT_INPUT_V1,
                ));
                desktop.set_gamepad_available(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::GAMEPAD_V1,
                ));
                desktop.set_workspaces_available(
                    capability_negotiated(
                        session.version,
                        session.negotiated_features,
                        CapabilityFlags::WORKSPACES_V1,
                    ) && capability_negotiated(
                        session.version,
                        session.negotiated_features,
                        CapabilityFlags::KEYBOARD_V1,
                    ),
                );
                desktop.games().begin_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::GAME_LAUNCHER_V1,
                ));
                video_handoff.ssw().begin_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::SSW_V1,
                ));
                desktop.layer().begin_session(
                    capability_negotiated(
                        session.version,
                        session.negotiated_features,
                        CapabilityFlags::DESKTOP_LAYER_V1,
                    ) && session
                        .negotiated_features
                        .contains(CapabilityFlags::COMPACT_VIDEO_FEC),
                );
                overlay_ex.begin_session(capability_negotiated(
                    session.version,
                    session.negotiated_features,
                    CapabilityFlags::OVERLAY_EX_V1,
                ));
                // A panic must end this session, not the worker: without the
                // worker no PC can be reached until the app restarts.
                let result = panic::catch_unwind(AssertUnwindSafe(|| {
                    run_session(
                        config,
                        handoff,
                        video_handoff,
                        haptic_handoff,
                        remote_settings,
                        desktop,
                        overlay_ex,
                        target,
                        target_revision,
                        pairing,
                        clock,
                        &mut session,
                        &mut report,
                        &mut phases,
                    )
                }))
                .unwrap_or(Err(NetworkWorkerError::SessionPanicked));
                remote_settings.end_session();
                video_handoff.ssw().end_session();
                desktop.layer().begin_session(false);
                desktop.end_session();
                desktop.games().begin_session(false);
                overlay_ex.begin_session(false);
                video_handoff.set_desktop_source(None);
                video_handoff.set_foveation(None);
                video_handoff
                    .shared
                    .hand_tracking_negotiated
                    .store(false, Ordering::Release);
                video_handoff.meta_body().set_negotiated(false);
                match result {
                    Ok(()) => log::info!("SnailXR session closed by the headset"),
                    Err(error) => {
                        log::warn!("SnailXR session ended: {error}");
                        report.disconnects = report.disconnects.saturating_add(1);
                        if matches!(error, NetworkWorkerError::PeerTimedOut) {
                            report.peer_timeouts = report.peer_timeouts.saturating_add(1);
                        }
                        connection.update(|status| {
                            status.phase = ConnectionPhase::Retrying;
                            status.issue = Some(ConnectionIssue::from_error(&error));
                        });
                        report.terminal_error = Some(error.to_string());
                    }
                }
                // All error exits invalidate media and clear session clock mapping.
                video_handoff.end_generation();
                video_handoff.clear_clock_mapper();
                haptic_handoff.clear();
            }
            Err(NetworkWorkerError::Pairing(stop)) => {
                // The PC was reached: neither a failure nor an old protocol.
                proposal = current_version();
                consecutive_failures = 0;
                gate.stopped(&attempt_pairing, stop, Instant::now());
                connection.update(|status| {
                    status.phase = ConnectionPhase::AwaitingPairing;
                    status.issue = None;
                });
                continue;
            }
            Err(error) => {
                if matches!(error, NetworkWorkerError::ClosedBeforeResult) {
                    if gate.closed_without_result(&attempt_pairing) {
                        report.handshake_failures = report.handshake_failures.saturating_add(1);
                        report.terminal_error = Some(error.to_string());
                        proposal = current_version();
                        connection.update(|status| {
                            status.phase = ConnectionPhase::AwaitingPairing;
                            status.issue = None;
                        });
                        continue;
                    }
                } else {
                    gate.failed(&attempt_pairing);
                }
                report.handshake_failures = report.handshake_failures.saturating_add(1);
                consecutive_failures = consecutive_failures.saturating_add(1);
                let mut issue = ConnectionIssue::from_error(&error);
                if matches!(error, NetworkWorkerError::HandshakeClosedByPeer) {
                    let rejected = proposal;
                    // Never silently downgrade below a version this PC already
                    // negotiated (e.g. during a brief server restart).
                    if last_negotiated_version.is_none() {
                        proposal = match next_older_proposal(proposal) {
                            Some(older) => {
                                report.version_downgrades =
                                    report.version_downgrades.saturating_add(1);
                                issue =
                                    ConnectionIssue::ServerRejectedVersion { proposed: rejected };
                                older
                            }
                            None => {
                                issue = ConnectionIssue::ServerProtocolUnsupported {
                                    newest: current_version(),
                                    oldest: rejected,
                                };
                                current_version()
                            }
                        };
                    }
                }
                let message = error.to_string();
                // Every retry fails alike; say it once.
                if report.terminal_error.as_ref() != Some(&message) {
                    log::warn!("SnailXR connection to {address} failed: {message}");
                }
                if !matches!(error, NetworkWorkerError::Stopped) {
                    connection.update(|status| {
                        status.phase = ConnectionPhase::Retrying;
                        status.issue = Some(issue);
                    });
                }
                report.terminal_error = Some(error.to_string());
            }
        }
        if !handoff.should_stop() && target.revision() == target_revision && !pairing.ends_session()
        {
            // Exponential backoff with bounded jitter, capped at max(base, 5s).
            // Fast test configs (base < 100ms) stay proportional to base so
            // multi-step negotiation tests remain snappy.
            let base = config.reconnect_backoff;
            let shift = consecutive_failures.saturating_sub(1).min(4);
            let max_backoff = if base >= Duration::from_millis(100) {
                Duration::from_secs(5).max(base)
            } else {
                base.saturating_mul(4)
            };
            let scaled = base.saturating_mul(1_u32 << shift).min(max_backoff);
            let jitter_pct = 90_u32
                + (report
                    .connection_attempts
                    .wrapping_mul(1_103_515_245)
                    .wrapping_add(12_345)
                    % 21) as u32;
            let delay = scaled
                .saturating_mul(jitter_pct)
                .checked_div(100)
                .unwrap_or(scaled);
            handoff.wait_for_stop_or_timeout(delay);
        }
    }
    connection.update(|status| status.phase = ConnectionPhase::Stopped);
    report.handoff = handoff.report();
    report.video_handoff = video_handoff.report();
    report
}

/// Publishes session phases on change only (one comparison per loop turn).
struct SessionPhases<'a> {
    connection: &'a ConnectionStatusHandle,
    published: ConnectionPhase,
    clock_samples_at_start: Option<u64>,
}

impl<'a> SessionPhases<'a> {
    fn new(connection: &'a ConnectionStatusHandle) -> Self {
        Self {
            connection,
            published: ConnectionPhase::SyncingClock,
            clock_samples_at_start: None,
        }
    }

    fn observe(&mut self, report: &NetworkWorkerReport, streaming: bool) {
        let at_start = *self
            .clock_samples_at_start
            .get_or_insert(report.clock_samples_accepted);
        let phase = if streaming {
            ConnectionPhase::Streaming
        } else if report.clock_samples_accepted > at_start {
            ConnectionPhase::WaitingForStream
        } else {
            ConnectionPhase::SyncingClock
        };
        if phase != self.published {
            self.published = phase;
            self.connection.update(|status| status.phase = phase);
        }
    }
}

struct NetworkSession {
    /// Protocol version selected by the server for this session (RFC-0006).
    version: ProtocolVersion,
    control: TcpControlStream,
    udp: RealtimeTransport,
    session_id: SessionId,
    negotiated_features: CapabilityFlags,
    negotiated_codecs: CodecSet,
    /// Realtime traffic runs over the USB cable's TCP lanes.
    wired: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct VideoPacketTracker {
    highest_sequence: Option<Sequence>,
    expected_packets: u64,
    received_packets: u64,
    unique_packets: u64,
    duplicate_packets: u32,
    reordered_packets: u32,
    maximum_sequence_gap: u32,
}

impl VideoPacketTracker {
    fn record_packet(&mut self, seq: Sequence, is_duplicate: bool) {
        self.received_packets = self.received_packets.saturating_add(1);
        if is_duplicate {
            self.duplicate_packets = self.duplicate_packets.saturating_add(1);
            return;
        }
        match self.highest_sequence {
            None => {
                self.highest_sequence = Some(seq);
                self.expected_packets = 1;
                self.unique_packets = 1;
            }
            Some(highest) if seq.is_newer_than(highest) => {
                let gap = seq.get().wrapping_sub(highest.get());
                if gap > 1 {
                    self.maximum_sequence_gap = self.maximum_sequence_gap.max(gap - 1);
                }
                self.expected_packets = self.expected_packets.saturating_add(u64::from(gap));
                self.unique_packets = self.unique_packets.saturating_add(1);
                self.highest_sequence = Some(seq);
            }
            Some(_) => {
                self.reordered_packets = self.reordered_packets.saturating_add(1);
                if self.unique_packets < self.expected_packets {
                    self.unique_packets = self.unique_packets.saturating_add(1);
                }
            }
        }
    }

    fn shortfall(&self) -> u64 {
        self.expected_packets.saturating_sub(self.unique_packets)
    }
}

fn quantiles_from_summary(s: Option<LatencySummary>) -> TelemetryQuantiles {
    match s {
        Some(v) => TelemetryQuantiles {
            total_observations: v.total_observations,
            retained_observations: v.retained_observations,
            minimum_ns: v.minimum_ns,
            p50_ns: v.p50_ns,
            p95_ns: v.p95_ns,
            maximum_ns: v.maximum_ns,
        },
        None => TelemetryQuantiles::default(),
    }
}

#[derive(Debug)]
struct ActiveSyntheticStream {
    start: StreamStart,
    assembler: SyntheticAssembler,
    recovery_outstanding: bool,
    recovery_requested_at: Option<Instant>,
    recovery_first_requested_at: Option<Instant>,
    last_good_frame: FrameId,
    awaiting_independent_frame: bool,
    /// The PC may answer a loss with a frame that predicts from
    /// `last_good_frame`, so the decoder keeps its pictures after one.
    frame_recovery: bool,
    /// The `last_good_frame` of the last request: what recovers predicts from
    /// this frame or an older one.
    recovery_base: FrameId,
    next_recovery_sequence: Sequence,
    packet_tracker: VideoPacketTracker,
    next_feedback_sequence: Sequence,
    next_telemetry_sequence: Sequence,
}

/// The native desktop layer stream of the session (`DESKTOP_LAYER_V1`).
struct ActiveLayer {
    stream: crate::desktop_layer::LayerStream,
    assembler: SyntheticAssembler,
    last_good_frame: FrameId,
    next_keyframe_sequence: Sequence,
    last_keyframe_request: Option<Instant>,
    /// Frames were lost since the last keyframe request.
    loss_pending: bool,
}

/// Shortest gap between two layer keyframe requests.
const LAYER_KEYFRAME_REQUEST_INTERVAL: Duration = Duration::from_millis(150);

#[derive(Clone, Copy, Debug)]
enum SessionControl {
    StreamStart(StreamStart),
    StreamStop(snail_protocol::StreamStop),
    Invalid,
}

#[allow(clippy::too_many_arguments)]
fn connect_session(
    config: NetworkWorkerConfig,
    proposed: ProtocolVersion,
    pairing: &mut PairingAttempt,
    handoff: &TrackingHandoff,
    video_handoff: &VideoHandoff,
    target: &ServerTargetHandle,
    target_revision: u64,
    report: &mut NetworkWorkerReport,
) -> Result<NetworkSession, NetworkWorkerError> {
    let av1_enabled = config.av1_decode_supported && !video_handoff.is_av1_runtime_disabled();
    let mut client_caps = capabilities_for_refresh_with_av1(
        config,
        video_handoff.headset_refresh_millihz(),
        av1_enabled,
    );
    // Always announced: this app has no unpaired mode.
    client_caps.features = client_caps
        .features
        .union(CapabilityFlags::PAIRING_V1)
        .union(CapabilityFlags::TRANSPORT_AEAD_V1);
    // A PC at a loopback address is at the other end of `adb reverse`.
    if config.pcvr_avc_sbs && config.control_address.ip().is_loopback() {
        client_caps.features = client_caps.features.union(CapabilityFlags::WIRED_TCP_V1);
    }
    let mut control = TcpControlStream::connect_timeout(
        config.control_address,
        CONTROL_FRAME_LIMIT,
        config.connect_timeout,
    )?;
    send_control(
        &mut control,
        Envelope {
            version: proposed,
            session_id: SessionId::new(0),
            message: Message::ClientHello(ClientHello {
                sequence: Sequence::new(0),
                version: proposed,
                client_name: CLIENT_NAME,
                capabilities: client_caps,
            }),
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )?;

    let started = Instant::now();
    let server_hello = loop {
        if handoff.should_stop() || target.revision() != target_revision {
            return Err(NetworkWorkerError::Stopped);
        }
        if started.elapsed() >= config.handshake_timeout {
            return Err(NetworkWorkerError::HandshakeTimeout);
        }
        let received = match control.try_receive() {
            Ok(received) => received,
            // An exact-version (pre-v0.6) server closes the control stream after
            // reading a hello it cannot accept; the caller may retry older (RFC-0006).
            Err(snail_transport::TransportError::ConnectionClosed) => {
                return Err(NetworkWorkerError::HandshakeClosedByPeer);
            }
            Err(snail_transport::TransportError::Io(error))
                if matches!(
                    error.kind(),
                    io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                ) =>
            {
                return Err(NetworkWorkerError::HandshakeClosedByPeer);
            }
            Err(error) => return Err(error.into()),
        };
        match received {
            ControlReceiveOutcome::Frame(frame) => {
                let envelope = decode_message(frame)?;
                match envelope.message {
                    Message::ServerHello(message)
                        if envelope.session_id == message.session_id
                            && message.session_id.get() != 0
                            && envelope.version == message.accepted_version
                            && accepts_negotiated_version(proposed, message.accepted_version) =>
                    {
                        break message;
                    }
                    _ => {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                        return Err(NetworkWorkerError::InvalidServerHello);
                    }
                }
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(config.poll_interval),
        }
    };

    let required = CapabilityFlags::HEAD_POSE;
    if !server_hello.capabilities.features.contains(required) {
        return Err(NetworkWorkerError::MissingServerTrackingCapability);
    }
    let negotiated_features = client_caps
        .features
        .intersection(server_hello.capabilities.features);
    let negotiated_codecs = client_caps
        .codecs
        .intersection(server_hello.capabilities.codecs);
    // Before anything of the session is used.
    if capability_negotiated(
        server_hello.accepted_version,
        negotiated_features,
        CapabilityFlags::PAIRING_V1,
    ) {
        pair(
            config,
            &mut control,
            &server_hello,
            pairing,
            handoff,
            target,
            target_revision,
            report,
        )?;
    } else {
        pairing
            .without_pairing()
            .map_err(NetworkWorkerError::Pairing)?;
    }
    let bind_address = match config.realtime_address {
        SocketAddr::V4(_) => SocketAddr::new(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 0),
        SocketAddr::V6(_) => SocketAddr::new(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0),
    };
    let mut udp = RealtimeTransport::bind(bind_address, DATAGRAM_LIMIT)?;
    // A keyframe arrives as hundreds of fragments within a few ms while
    // this thread may be parked; the ~200 KiB Android default overflows.
    report.udp_socket_tuning =
        Some(udp.apply_tuning(snail_transport::SocketTuning::pcvr_headset()));
    report.negotiated_minor = Some(server_hello.accepted_version.minor);
    if capability_negotiated(
        server_hello.accepted_version,
        negotiated_features,
        CapabilityFlags::TRANSPORT_AEAD_V1,
    ) {
        if let Some(mat) = pairing.take_session_material() {
            let keys = snail_transport::SessionKeys::derive(
                mat.secret.as_bytes(),
                &mat.server_id,
                &mat.client_id,
                server_hello.session_id,
                &mat.server_nonce,
                &mat.client_nonce,
            );
            control.enable_aead(
                &keys.c2s_control,
                &keys.s2c_control,
                server_hello.session_id,
            );
            udp.enable_aead(
                &keys.c2s_realtime,
                &keys.s2c_realtime,
                server_hello.session_id,
                keys.session_tag,
            );
            log::info!("SnailXR v0.31 TRANSPORT_AEAD_V1 enabled (ChaCha20-Poly1305)");
        }
    }
    let wired = capability_negotiated(
        server_hello.accepted_version,
        negotiated_features,
        CapabilityFlags::WIRED_TCP_V1,
    );
    if wired {
        udp.connect_wired(
            config.realtime_address,
            server_hello.session_id,
            config.connect_timeout,
        )?;
        log::info!("SnailXR USB (wired) session: realtime over TCP");
    } else if cfg!(target_os = "android") && config.realtime_address.ip().is_loopback() {
        log::warn!(
            "SnailXR USB target {} did not negotiate WIRED_TCP_V1; refusing loopback UDP",
            config.realtime_address
        );
        return Err(NetworkWorkerError::WiredLinkLost);
    }
    Ok(NetworkSession {
        version: server_hello.accepted_version,
        control,
        udp,
        session_id: server_hello.session_id,
        negotiated_features,
        negotiated_codecs,
        wired,
    })
}

/// The pairing exchange that follows `ServerHello` (RFC-0006). It either
/// grants the session on this connection or ends it.
#[allow(clippy::too_many_arguments)]
fn pair(
    config: NetworkWorkerConfig,
    control: &mut TcpControlStream,
    hello: &ServerHello,
    pairing: &mut PairingAttempt,
    handoff: &TrackingHandoff,
    target: &ServerTargetHandle,
    target_revision: u64,
    report: &mut NetworkWorkerReport,
) -> Result<(), NetworkWorkerError> {
    let challenge = match receive_pairing(
        config,
        control,
        hello,
        handoff,
        target,
        target_revision,
        report,
    )? {
        PairingMessage::Challenge(challenge) => challenge,
        PairingMessage::Result(_) => return Err(NetworkWorkerError::InvalidPairingMessage),
    };
    let response = pairing
        .answer(&challenge, hello.session_id, Sequence::new(1))
        .map_err(NetworkWorkerError::Pairing)?;
    send_control(
        control,
        Envelope {
            version: hello.accepted_version,
            session_id: hello.session_id,
            message: Message::PairingResponse(response),
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )?;
    let result = match receive_pairing(
        config,
        control,
        hello,
        handoff,
        target,
        target_revision,
        report,
    ) {
        Ok(PairingMessage::Result(result)) => result,
        Ok(PairingMessage::Challenge(_)) => return Err(NetworkWorkerError::InvalidPairingMessage),
        // For instance a PC that cannot read its own pairing file.
        Err(error) if peer_hung_up(&error) => return Err(NetworkWorkerError::ClosedBeforeResult),
        Err(error) => return Err(error),
    };
    pairing
        .conclude(&result)
        .map_err(NetworkWorkerError::Pairing)
}

/// The other side closed the control stream.
fn peer_hung_up(error: &NetworkWorkerError) -> bool {
    let error = match error {
        NetworkWorkerError::Transport(snail_transport::TransportError::ConnectionClosed) => {
            return true
        }
        NetworkWorkerError::Transport(snail_transport::TransportError::Io(error))
        | NetworkWorkerError::Io(error) => error,
        _ => return false,
    };
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
    )
}

enum PairingMessage {
    Challenge(PairingChallenge),
    Result(PairingResult),
}

fn receive_pairing(
    config: NetworkWorkerConfig,
    control: &mut TcpControlStream,
    hello: &ServerHello,
    handoff: &TrackingHandoff,
    target: &ServerTargetHandle,
    target_revision: u64,
    report: &mut NetworkWorkerReport,
) -> Result<PairingMessage, NetworkWorkerError> {
    let started = Instant::now();
    loop {
        if handoff.should_stop() || target.revision() != target_revision {
            return Err(NetworkWorkerError::Stopped);
        }
        if started.elapsed() >= config.handshake_timeout {
            return Err(NetworkWorkerError::HandshakeTimeout);
        }
        // A close here says nothing about the protocol version: it must not
        // become `HandshakeClosedByPeer`, which would try an older one.
        match control.try_receive()? {
            ControlReceiveOutcome::Frame(frame) => {
                let envelope = decode_message(frame)?;
                if envelope.session_id == hello.session_id {
                    match envelope.message {
                        Message::PairingChallenge(challenge) => {
                            return Ok(PairingMessage::Challenge(challenge));
                        }
                        Message::PairingResult(result) => {
                            return Ok(PairingMessage::Result(result));
                        }
                        _ => {}
                    }
                }
                report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
                return Err(NetworkWorkerError::InvalidPairingMessage);
            }
            ControlReceiveOutcome::WouldBlock => thread::sleep(config.poll_interval),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn run_session<F>(
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    video_handoff: &VideoHandoff,
    haptic_handoff: &HapticHandoff,
    remote_settings: &RemoteSettingsHandle,
    desktop: &DesktopHandle,
    overlay_ex: &crate::overlay_ex::OverlayExHandle,
    target: &ServerTargetHandle,
    target_revision: u64,
    pairing: &PairingHandle,
    clock: &F,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    phases: &mut SessionPhases<'_>,
) -> Result<(), NetworkWorkerError>
where
    F: Fn() -> Result<TimestampNs, String>,
{
    let mut tracking_sequence = Sequence::new(0);
    let mut heartbeat_sequence = Sequence::new(0);
    let mut sync_sequence = Sequence::new(0);
    let mut pointer_motion_sequence = Sequence::new(0);
    let mut gamepad_sequence = Sequence::new(0);
    let mut pending_sync: Option<(Sequence, TimestampNs, Instant)> = None;
    let mut next_heartbeat = Instant::now();
    let mut next_sync = Instant::now();
    let mut next_feedback = Instant::now() + Duration::from_millis(200);
    let mut next_ssw_telemetry = Instant::now() + SSW_TELEMETRY_INTERVAL;
    let mut ssw_telemetry_sequence = Sequence::new(0);
    let mut ssw_log_ticks = 0_u64;
    let mut receive_buffer = [0_u8; DATAGRAM_LIMIT];
    let mut last_generation = None;
    let mut last_peer_response = Instant::now();
    let mut last_realtime_rx = Instant::now();
    let mut realtime_probe_sent: Option<Instant> = None;
    let mut active_stream: Option<ActiveSyntheticStream> = None;
    let mut active_layer: Option<ActiveLayer> = None;
    let sync_config =
        ClockSyncConfig::new(16, 4, DurationNs::new(12_000_000)).expect("valid quest sync config");
    let mut clock_estimator = ClockSyncEstimator::new(ClockDomain::Headset, sync_config);
    let mut settings_sequence = Sequence::new(0);
    let mut desktop_overlay_sequence = Sequence::new(0);
    let mut sent_optics_revision = 0_u64;
    let mut uplink_mic_sequence = Sequence::new(0);
    let mut body_sequence = Sequence::new(0);
    let mut tracking_command_sequence = Sequence::new(0);
    let mut hand_tracking_sequence = Sequence::new(0);
    let mut video_nack_sequence = Sequence::new(0);
    let nack_mode = [
        (CapabilityFlags::FAST_NACK_V2, NackMode::Map),
        (CapabilityFlags::FAST_NACK_V1, NackMode::List),
    ]
    .into_iter()
    .find(|(nack, _)| capability_negotiated(session.version, session.negotiated_features, *nack))
    .map(|(_, mode)| mode);
    let mut sent_hands_active = false;
    video_handoff.set_hand_tracking_enabled(false);
    let hand_tracking_negotiated = capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::HAND_TRACKING_V1,
    );
    video_handoff
        .shared
        .hand_tracking_negotiated
        .store(hand_tracking_negotiated, Ordering::Release);
    let meta_body_negotiated = capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::META_BODY_V1,
    );
    video_handoff
        .meta_body()
        .set_negotiated(meta_body_negotiated);
    let mut meta_body_sequence = Sequence::new(0);
    let mut meta_skeleton_sequence = Sequence::new(0);
    // Every session gets the rest pose again.
    let mut meta_skeleton_sent: Option<u64> = None;
    let audio_negotiated = capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::AUDIO_V1,
    );
    let mic_negotiated = capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::MIC_V1,
    );
    let audio_runtime =
        snail_audio::QuestAudioRuntime::start_with(audio_negotiated, mic_negotiated);
    let mut was_streaming = false;
    video_handoff.clear_clock_mapper();

    loop {
        let is_streaming = active_stream.is_some();
        if was_streaming && !is_streaming {
            audio_runtime.reset();
        }
        was_streaming = is_streaming;
        phases.observe(report, is_streaming);
        // Stopping the app and choosing another PC end the session the same
        // way: the PC is told, so it frees the headset slot at once.
        // So does forgetting this PC.
        if handoff.should_stop() || target.revision() != target_revision || pairing.ends_session() {
            finish_stream(&mut active_stream, video_handoff, report);
            video_handoff.clear_clock_mapper();
            let _ = try_send_disconnect(session, config.poll_interval);
            return Ok(());
        }
        if video_handoff.take_av1_fallback_reconnect() {
            log::warn!("AV1 decoder fallback triggered; reconnecting without AV1 capability");
            finish_stream(&mut active_stream, video_handoff, report);
            video_handoff.clear_clock_mapper();
            let _ = try_send_disconnect(session, config.poll_interval);
            return Ok(());
        }

        match session.control.try_receive() {
            Ok(ControlReceiveOutcome::Frame(frame)) => {
                let envelope = match decode_message(frame) {
                    Ok(envelope) => envelope,
                    Err(err) => {
                        log::warn!("ignoring malformed control frame: {err}");
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                        continue;
                    }
                };
                if envelope.session_id != session.session_id || envelope.version != session.version
                {
                    report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
                } else if matches!(envelope.message, Message::Disconnect(_)) {
                    finish_stream(&mut active_stream, video_handoff, report);
                    video_handoff.clear_clock_mapper();
                    return Err(NetworkWorkerError::PeerDisconnected);
                } else if matches!(envelope.message, Message::StreamersStatus(_)) {
                    last_peer_response = Instant::now();
                    let accepted = message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && remote_settings.receive(&envelope.message);
                    if !accepted {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if matches!(
                    envelope.message,
                    Message::SettingsSnapshot(_) | Message::SettingsResult(_)
                ) {
                    last_peer_response = Instant::now();
                    let accepted = message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && remote_settings.receive(&envelope.message);
                    if accepted {
                        sync_audio_settings_from_message(&audio_runtime, &envelope.message);
                        sync_ssw_settings_from_message(video_handoff.ssw(), &envelope.message);
                        sync_hand_tracking_settings_from_message(video_handoff, &envelope.message);
                        video_handoff.meta_body().sync_settings(&envelope.message);
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::BodyStatus(status) = envelope.message {
                    last_peer_response = Instant::now();
                    let accepted = message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && remote_settings.receive_body(&status);
                    if !accepted {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::TrackingStatus(status) = envelope.message {
                    last_peer_response = Instant::now();
                    let accepted = message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && remote_settings.receive_tracking_status(&status);
                    if !accepted {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::BodyProportions(proportions) = envelope.message {
                    last_peer_response = Instant::now();
                    let accepted = message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && remote_settings.receive_proportions(&proportions);
                    if !accepted {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::DesktopLayerStream(layer) = envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) && desktop.layer().available()
                    {
                        handle_desktop_layer_stream(
                            layer,
                            desktop,
                            &mut active_layer,
                            session,
                            report,
                        )?;
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::SourceList(list) = &envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        desktop.set_monitors(
                            list.sources
                                .iter()
                                .map(|source| DesktopMonitor {
                                    id: source.id,
                                    kind: source.kind,
                                    name: source.name.to_owned(),
                                    width: source.width,
                                    height: source.height,
                                    refresh_millihz: source.refresh_millihz,
                                })
                                .collect(),
                        );
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::WorkspaceList(list) = &envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        desktop.set_workspaces(
                            list.workspaces()
                                .iter()
                                .map(|entry| DesktopWorkspace {
                                    id: u16::from(entry.id),
                                    windows: entry.windows,
                                    visible: entry.flags & snail_protocol::WORKSPACE_FLAG_VISIBLE
                                        != 0,
                                    focused: entry.flags & snail_protocol::WORKSPACE_FLAG_FOCUSED
                                        != 0,
                                })
                                .collect(),
                        );
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if matches!(
                    envelope.message,
                    Message::GameList(_) | Message::GameIcon(_) | Message::GameLaunchStatus(_)
                ) {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        match &envelope.message {
                            Message::GameList(list) => desktop.games().set_list(list),
                            Message::GameIcon(icon) => desktop.games().push_icon(icon),
                            Message::GameLaunchStatus(status) => {
                                desktop.games().set_launch(status.state);
                            }
                            _ => {}
                        }
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::HostTelemetry(tel) = &envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        overlay_ex.set_telemetry(crate::overlay_ex::HostTelemetryState {
                            cpu_percent: tel.cpu_percent,
                            gpu_percent: tel.gpu_percent,
                            vram_used_mb: tel.vram_used_mb,
                            vram_total_mb: tel.vram_total_mb,
                            host_fps_tenths: tel.host_fps_tenths,
                            media_flags: tel.media_flags,
                            media_volume_pct: tel.media_volume_pct,
                            tracker_count: tel.tracker_count,
                            media_title: tel.media_title.to_owned(),
                            media_artist: tel.media_artist.to_owned(),
                            media_app: tel.media_app.to_owned(),
                            render_ms_tenths: tel.render_ms_tenths,
                            encode_ms_tenths: tel.encode_ms_tenths,
                            effective_bitrate_kbps: tel.effective_bitrate_kbps,
                        });
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::TextInputState(state) = &envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        desktop.set_remote_text_input(crate::desktop::RemoteTextInputState {
                            session_id: state.session_id,
                            open: state.is_open(),
                            multiline: state.is_multiline(),
                            password: state.is_password(),
                            text: state.text.to_owned(),
                        });
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else if let Message::VrNotification(notif) = &envelope.message {
                    last_peer_response = Instant::now();
                    if message_permitted(
                        session.version,
                        session.negotiated_features,
                        &envelope.message,
                    ) {
                        overlay_ex.push_notification(crate::overlay_ex::VrNotificationItem {
                            id: notif.id,
                            timeout_ms: notif.timeout_ms,
                            urgency: notif.urgency,
                            app_name: notif.app_name.to_owned(),
                            title: notif.title.to_owned(),
                            body: notif.body.to_owned(),
                            received_at: Instant::now(),
                        });
                    } else {
                        report.invalid_control_frames =
                            report.invalid_control_frames.saturating_add(1);
                    }
                } else {
                    let message = match envelope.message {
                        // Desktop content only in sessions that negotiated
                        // DESKTOP_V1 (UX-11).
                        Message::StreamStart(start)
                            if message_permitted(
                                session.version,
                                session.negotiated_features,
                                &envelope.message,
                            ) =>
                        {
                            SessionControl::StreamStart(start)
                        }
                        Message::StreamStop(stop) => SessionControl::StreamStop(stop),
                        _ => SessionControl::Invalid,
                    };
                    last_peer_response = Instant::now();
                    handle_session_control(
                        message,
                        config,
                        handoff,
                        video_handoff,
                        desktop,
                        session,
                        report,
                        &mut active_stream,
                    )?;
                }
            }
            Ok(ControlReceiveOutcome::WouldBlock) => {}
            Err(error) => return Err(error.into()),
        }
        if let Some((rev, optics)) = video_handoff.headset_optics() {
            if rev != sent_optics_revision {
                send_headset_optics(session, optics, &mut settings_sequence, config, handoff)?;
                sent_optics_revision = rev;
            }
        }
        if let Some(source_id) = desktop.take_selection() {
            send_source_select(session, source_id, &mut settings_sequence, config, handoff)?;
        }
        // Motion first: a click must land where the cursor already is (the
        // menu holds a press back one frame when it needs a new motion).
        if let Some((source_id, u, v)) = desktop.take_pointer_motion() {
            let next = Sequence::new(pointer_motion_sequence.get().wrapping_add(1));
            let message = Message::PointerMotion(snail_protocol::PointerMotion {
                sequence: next,
                source_id,
                u,
                v,
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                pointer_motion_sequence = next;
                let now = read_clock(clock)?;
                let _ = send_realtime(
                    session,
                    config.realtime_address,
                    now,
                    Channel::Telemetry,
                    next,
                    message,
                    None,
                )?;
            }
        }
        while let Some((button, pressed)) = desktop.take_pointer_button() {
            send_pointer_button(
                session,
                button,
                pressed,
                &mut settings_sequence,
                config,
                handoff,
            )?;
        }
        if let Some(code) = desktop.take_layout_select() {
            send_key_event(session, code, true, &mut settings_sequence, config, handoff)?;
        }
        if let Some(code) = desktop.take_workspace_select() {
            send_key_event(session, code, true, &mut settings_sequence, config, handoff)?;
        }
        while let Some(action) = desktop.games().take_request() {
            send_game_request(session, action, &mut settings_sequence, config, handoff)?;
        }
        while let Some((key, pressed)) = desktop.take_key_event() {
            send_key_event(
                session,
                key,
                pressed,
                &mut settings_sequence,
                config,
                handoff,
            )?;
        }
        while let Some(event) = desktop.take_text_input_event() {
            send_text_input_event(session, &event, &mut settings_sequence, config, handoff)?;
        }
        if let Some((dx, dy)) = desktop.take_pointer_scroll() {
            send_pointer_scroll(session, dx, dy, &mut settings_sequence, config, handoff)?;
        }
        if let Some(gp) = desktop.take_gamepad_reliable() {
            let next = Sequence::new(gamepad_sequence.get().wrapping_add(1));
            let message = Message::GamepadState(snail_protocol::GamepadState {
                sequence: next,
                ..gp
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                gamepad_sequence = next;
                send_control(
                    &mut session.control,
                    Envelope {
                        version: session.version,
                        session_id: session.session_id,
                        message,
                    },
                    config.handshake_timeout,
                    config.poll_interval,
                    handoff,
                )?;
            }
        }
        if let Some(gp) = desktop.take_gamepad_realtime() {
            let next = Sequence::new(gamepad_sequence.get().wrapping_add(1));
            let message = Message::GamepadState(snail_protocol::GamepadState {
                sequence: next,
                ..gp
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                gamepad_sequence = next;
                let now = read_clock(clock)?;
                let _ = send_realtime(
                    session,
                    config.realtime_address,
                    now,
                    Channel::Telemetry,
                    next,
                    message,
                    None,
                )?;
            }
        }
        if let Some(overlay) = desktop.take_overlay_reliable() {
            send_desktop_overlay_control(
                session,
                overlay,
                &mut desktop_overlay_sequence,
                config,
                handoff,
            )?;
        }
        if let Some(overlay) = desktop.take_overlay_realtime() {
            let next = Sequence::new(desktop_overlay_sequence.get().wrapping_add(1));
            let message = Message::DesktopOverlay(snail_protocol::DesktopOverlay {
                sequence: next,
                source_id: overlay.source_id,
                visible: overlay.visible,
                position: overlay.position,
                orientation: overlay.orientation,
                size: overlay.size,
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                desktop_overlay_sequence = next;
                let now = read_clock(clock)?;
                let _ = send_realtime(
                    session,
                    config.realtime_address,
                    now,
                    Channel::Telemetry,
                    next,
                    message,
                    None,
                )?;
            }
        }
        if remote_settings.has_outgoing() {
            send_settings(
                session,
                remote_settings,
                &mut settings_sequence,
                config,
                handoff,
            )?;
        }
        if remote_settings.has_body_outgoing() {
            send_body_command(
                session,
                remote_settings,
                &mut body_sequence,
                config,
                handoff,
            )?;
        }
        if remote_settings.has_tracking_outgoing() {
            send_tracking_command(
                session,
                remote_settings,
                &mut tracking_command_sequence,
                config,
                handoff,
            )?;
        }

        for _ in 0..MAX_DATAGRAMS_PER_TICK {
            match session.udp.try_receive_from(&mut receive_buffer) {
                Ok(ReceiveOutcome::Received { bytes, peer }) => {
                    let t4 = read_clock(clock)?;
                    if peer != config.realtime_address {
                        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
                        session.udp.record_invalid();
                    } else if handle_realtime_response(
                        &receive_buffer[..bytes],
                        t4,
                        config,
                        handoff,
                        session,
                        report,
                        &mut pending_sync,
                        &mut clock_estimator,
                        active_stream.as_mut(),
                        active_layer.as_mut(),
                        desktop.layer(),
                        video_handoff,
                        haptic_handoff,
                        &audio_runtime,
                    )? {
                        let now_rx = Instant::now();
                        last_peer_response = now_rx;
                        last_realtime_rx = now_rx;
                        realtime_probe_sent = None;
                    }
                }
                Ok(ReceiveOutcome::WouldBlock) => break,
                Err(err) if err.is_transient_udp() => {
                    log::debug!("ignoring transient UDP receive error: {err}");
                    break;
                }
                Err(err) => return Err(err.into()),
            }
        }
        if mic_negotiated {
            if let Some(active) = active_stream.as_ref() {
                for _ in 0..8 {
                    let Some(frame) = audio_runtime.try_pop_uplink_mic_frame() else {
                        break;
                    };
                    let next = Sequence::new(uplink_mic_sequence.get().wrapping_add(1));
                    let now = read_clock(clock)?;
                    let outcome = send_realtime(
                        session,
                        config.realtime_address,
                        now,
                        Channel::Telemetry,
                        next,
                        Message::AudioPacket(AudioPacket {
                            sequence: next,
                            stream_id: active.start.stream_id,
                            direction: AudioDirection::UplinkMic,
                            codec: AudioCodecId::PcmS16Le,
                            channels: snail_audio::UPLINK_MIC_CHANNELS,
                            sample_rate_hz: DEFAULT_AUDIO_SAMPLE_RATE_HZ,
                            frame_samples: DEFAULT_AUDIO_FRAME_SAMPLES,
                            payload: &frame,
                        }),
                        None,
                    )?;
                    uplink_mic_sequence = next;
                    if matches!(outcome, SendOutcome::Sent { .. }) {
                        report.uplink_mic_packets_sent =
                            report.uplink_mic_packets_sent.saturating_add(1);
                    }
                }
            }
        }
        if let Some(active) = active_stream.as_mut() {
            let drops_before = recovery_drop_count(active.assembler.report());
            let reference_losses_before = active.assembler.report().reference_loss_events;
            active.assembler.expire(read_clock(clock)?)?;
            let mut continuity_losses = 0_u64;
            if config.avc_fixture_sink
                && active.assembler.report().reference_loss_events > reference_losses_before
            {
                if !active.awaiting_independent_frame && !active.frame_recovery {
                    video_handoff.request_decoder_flush();
                }
                active.awaiting_independent_frame = true;
            }
            let sink_recovery = video_handoff.take_decoder_recovery_requests();
            if config.avc_fixture_sink && sink_recovery > 0 {
                log::info!(
                    "the decoder lost its pictures after frame {}",
                    active.last_good_frame.get()
                );
                active.forget_last_good();
                active.awaiting_independent_frame = true;
                continuity_losses = continuity_losses.saturating_add(sink_recovery);
            }
            request_recovery_after_drop(
                drops_before,
                continuity_losses,
                config,
                handoff,
                session,
                report,
                active,
            )?;
            if let Some((mode, estimate)) = nack_mode.zip(clock_estimator.estimate()) {
                service_fast_nack(
                    read_clock(clock)?,
                    (mode, estimate.best_rtt.as_nanos()),
                    &mut video_nack_sequence,
                    config,
                    handoff,
                    session,
                    report,
                    active,
                    video_handoff,
                )?;
            }
        }
        if let Some(layer) = active_layer.as_mut() {
            let drops_before = recovery_drop_count(layer.assembler.report());
            layer.assembler.expire(read_clock(clock)?)?;
            if recovery_drop_count(layer.assembler.report()) > drops_before {
                layer.loss_pending = true;
            }
            if desktop.layer().take_keyframe_request() {
                layer.loss_pending = true;
            }
            request_layer_keyframe(layer, config, handoff, session)?;
        }
        if let Some((stream_id, state)) = desktop.layer().take_status_report() {
            let next = Sequence::new(settings_sequence.get().wrapping_add(1));
            let message = Message::DesktopLayerStatus(snail_protocol::DesktopLayerStatus {
                sequence: next,
                stream_id,
                state,
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                settings_sequence = next;
                send_control(
                    &mut session.control,
                    Envelope {
                        version: session.version,
                        session_id: session.session_id,
                        message,
                    },
                    config.handshake_timeout,
                    config.poll_interval,
                    handoff,
                )?;
            }
        }
        while let Some((action, value)) = overlay_ex.take_media_command() {
            let next = Sequence::new(settings_sequence.get().wrapping_add(1));
            let message = Message::MediaCommand(snail_protocol::MediaCommand {
                sequence: next,
                action,
                value,
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                settings_sequence = next;
                send_control(
                    &mut session.control,
                    Envelope {
                        version: session.version,
                        session_id: session.session_id,
                        message,
                    },
                    config.handshake_timeout,
                    config.poll_interval,
                    handoff,
                )?;
            }
        }
        while let Some(item) = overlay_ex.take_chatbox() {
            let next = Sequence::new(settings_sequence.get().wrapping_add(1));
            let message = Message::ChatboxText(snail_protocol::ChatboxText {
                sequence: next,
                flags: item.flags,
                text: &item.text,
            });
            if message_permitted(session.version, session.negotiated_features, &message) {
                settings_sequence = next;
                send_control(
                    &mut session.control,
                    Envelope {
                        version: session.version,
                        session_id: session.session_id,
                        message,
                    },
                    config.handshake_timeout,
                    config.poll_interval,
                    handoff,
                )?;
            }
        }

        if pending_sync
            .is_some_and(|(_, _, started)| started.elapsed() >= config.clock_sync_timeout)
        {
            pending_sync = None;
            report.clock_sync_timeouts = report.clock_sync_timeouts.saturating_add(1);
        }

        // A dead USB lane drops frames silently, and control traffic can
        // keep the session looking alive.
        if session.wired && !session.udp.wired_connected() {
            finish_stream(&mut active_stream, video_handoff, report);
            video_handoff.clear_clock_mapper();
            return Err(NetworkWorkerError::WiredLinkLost);
        }

        if last_peer_response.elapsed() >= config.peer_timeout {
            finish_stream(&mut active_stream, video_handoff, report);
            video_handoff.clear_clock_mapper();
            return Err(NetworkWorkerError::PeerTimedOut);
        }

        // TCP HostTelemetry (1 Hz) refreshes `last_peer_response`, which would
        // otherwise mask a one-way PC->Quest UDP blackhole forever. Probe once
        // and reconnect if realtime datagrams do not resume.
        if last_realtime_rx.elapsed() >= config.peer_timeout {
            let probe_grace = Duration::from_millis(1_500).min(config.peer_timeout);
            match realtime_probe_sent {
                None => {
                    realtime_probe_sent = Some(Instant::now());
                    next_sync = Instant::now();
                    if let Some(active) = active_stream.as_mut() {
                        let _ = request_recovery_after_drop(
                            0, 1, config, handoff, session, report, active,
                        );
                    }
                    log::warn!(
                        "realtime channel silent for {:?} while control is alive; probing",
                        last_realtime_rx.elapsed()
                    );
                }
                Some(sent_at) if sent_at.elapsed() >= probe_grace => {
                    finish_stream(&mut active_stream, video_handoff, report);
                    video_handoff.clear_clock_mapper();
                    return Err(NetworkWorkerError::RealtimeChannelLost);
                }
                Some(_) => {}
            }
        }

        let now_instant = Instant::now();
        if now_instant >= next_heartbeat {
            let now = read_clock(clock)?;
            let outcome = send_realtime(
                session,
                config.realtime_address,
                now,
                Channel::Heartbeat,
                heartbeat_sequence,
                Message::Heartbeat(Heartbeat {
                    sequence: heartbeat_sequence,
                    local_time: now,
                }),
                None,
            )?;
            if matches!(outcome, SendOutcome::Sent { .. }) {
                report.heartbeats_sent = report.heartbeats_sent.saturating_add(1);
            }
            heartbeat_sequence = heartbeat_sequence.next();
            next_heartbeat = now_instant + config.heartbeat_interval;
        }

        if pending_sync.is_none() && now_instant >= next_sync {
            let t1 = read_clock(clock)?;
            let outcome = send_realtime(
                session,
                config.realtime_address,
                t1,
                Channel::ClockSync,
                sync_sequence,
                Message::ClockSyncRequest(ClockSyncRequest {
                    sequence: sync_sequence,
                    t1,
                }),
                None,
            )?;
            if matches!(outcome, SendOutcome::Sent { .. }) {
                pending_sync = Some((sync_sequence, t1, Instant::now()));
                report.clock_sync_requests_sent = report.clock_sync_requests_sent.saturating_add(1);
            }
            sync_sequence = sync_sequence.next();
            next_sync = now_instant + config.clock_sync_interval;
        }

        if now_instant >= next_feedback {
            if let Some(active) = active_stream.as_mut() {
                let fb_now = read_clock(clock)?;
                let asm = active.assembler.report();
                let dropped_frames = asm
                    .incomplete_frames_expired
                    .saturating_add(asm.incomplete_frames_evicted)
                    .saturating_add(asm.incomplete_frames_dropped_after_completion);
                let fb_seq = active.next_feedback_sequence;
                let fb = VideoFeedback {
                    sequence: fb_seq,
                    stream_id: active.start.stream_id,
                    observed_time: fb_now,
                    expected_packets: active.packet_tracker.expected_packets,
                    received_packets: active.packet_tracker.received_packets,
                    packet_shortfall: active.packet_tracker.shortfall(),
                    duplicate_packets: active.packet_tracker.duplicate_packets,
                    reordered_packets: active.packet_tracker.reordered_packets,
                    completed_frames: asm.frames_completed,
                    dropped_frames,
                    maximum_sequence_gap: active.packet_tracker.maximum_sequence_gap,
                };
                if let Ok(SendOutcome::Sent { .. }) = send_realtime(
                    session,
                    config.realtime_address,
                    fb_now,
                    Channel::Telemetry,
                    fb_seq,
                    Message::VideoFeedback(fb),
                    None,
                ) {
                    report.video_feedbacks_sent = report.video_feedbacks_sent.saturating_add(1);
                }
                active.next_feedback_sequence = fb_seq.next();

                let (lat_snap, present_late_drops) = video_handoff.telemetry_snapshot();
                let est = clock_estimator.estimate();
                let tel_seq = active.next_telemetry_sequence;
                let (battery_percent, battery_charging) =
                    if session.version.minor >= snail_protocol::PERF_TELEMETRY_MINOR {
                        overlay_ex
                            .headset_battery()
                            .map_or((None, false), |(pct, chg)| (Some(pct.min(100)), chg))
                    } else {
                        (None, false)
                    };
                let (decoded_to_selected, selected_to_display) =
                    if session.version.minor >= snail_protocol::PRESENT_TELEMETRY_MINOR {
                        (
                            quantiles_from_summary(lat_snap.decoded_to_selected),
                            quantiles_from_summary(lat_snap.selected_to_display),
                        )
                    } else {
                        Default::default()
                    };
                let tel = ClientTelemetry {
                    sequence: tel_seq,
                    stream_id: active.start.stream_id,
                    observed_time: fb_now,
                    rtt_ns: est.map_or(0, |e| e.best_rtt.as_nanos()),
                    clock_uncertainty_ns: est.map_or(0, |e| e.uncertainty.as_nanos()),
                    presentation_late_drops: present_late_drops,
                    reassembly: quantiles_from_summary(lat_snap.quest_reassembly),
                    decode: quantiles_from_summary(lat_snap.quest_decode),
                    ahb_convert: quantiles_from_summary(lat_snap.quest_ahb_convert),
                    pose_age_at_present: quantiles_from_summary(lat_snap.pose_age_at_present),
                    source_mapped_to_present: quantiles_from_summary(
                        lat_snap.source_mapped_to_present,
                    ),
                    lan_source_to_receive: quantiles_from_summary(lat_snap.lan_source_to_receive),
                    battery_percent,
                    battery_charging,
                    decoded_to_selected,
                    selected_to_display,
                };
                if let Ok(SendOutcome::Sent { .. }) = send_realtime(
                    session,
                    config.realtime_address,
                    fb_now,
                    Channel::Telemetry,
                    tel_seq,
                    Message::ClientTelemetry(tel),
                    None,
                ) {
                    report.client_telemetries_sent =
                        report.client_telemetries_sent.saturating_add(1);
                }
                active.next_telemetry_sequence = tel_seq.next();
            }
            next_feedback = now_instant + Duration::from_millis(200);
        }

        if now_instant >= next_ssw_telemetry {
            next_ssw_telemetry = now_instant + SSW_TELEMETRY_INTERVAL;
            let ssw = video_handoff.ssw();
            if ssw.negotiated() && active_stream.is_some() {
                let sequence = ssw_telemetry_sequence;
                ssw_telemetry_sequence = sequence.next();
                if let Ok(SendOutcome::Sent { .. }) = send_realtime(
                    session,
                    config.realtime_address,
                    read_clock(clock)?,
                    Channel::Telemetry,
                    sequence,
                    Message::SswTelemetry(ssw.telemetry()),
                    None,
                ) {
                    report.ssw_telemetries_sent = report.ssw_telemetries_sent.saturating_add(1);
                }
                ssw_log_ticks += 1;
                if ssw_log_ticks % SSW_LOG_EVERY_TICKS == 1 {
                    let summary = ssw.summary();
                    let telemetry = ssw.telemetry();
                    log::info!(
                        "SSW fields: chunks={} completed={} incomplete={} late={} rejected={} lead_p50_us={:?} synth={} synth_extended={} head_only={} real={} skip_no_field={} skip_cut={} skip_prev={} skip_revision={} skip_ratio={} warp_us_p50={} p95={} reflex2={} real_warped={} real_old_depth={} real_unwarped={} repeats_warped={} hands={}",
                        report.ssw_chunks_received,
                        summary.fields_completed,
                        summary.fields_incomplete,
                        summary.late_field,
                        summary.chunks_rejected,
                        summary.lead_us_p50,
                        telemetry.synth_frames,
                        summary.synth_extended,
                        summary.synth_head_only,
                        telemetry.real_frames,
                        telemetry.skip_no_field,
                        telemetry.skip_scene_cut,
                        telemetry.skip_prev_mismatch,
                        telemetry.skip_revision,
                        telemetry.skip_ratio,
                        telemetry.warp_gpu_us_p50,
                        telemetry.warp_gpu_us_p95,
                        ssw.reflex2(),
                        summary.reflex2.real_warped_exact,
                        summary.reflex2.real_warped_fallback,
                        summary.reflex2.real_unwarped,
                        summary.reflex2.ssw_warped_unified,
                        summary.hands_moved
                    );
                }
            }
        }

        if meta_body_negotiated {
            send_meta_body(
                session,
                video_handoff,
                &mut meta_body_sequence,
                &mut meta_skeleton_sequence,
                &mut meta_skeleton_sent,
                config,
                handoff,
            )?;
        }

        if hand_tracking_negotiated {
            let latest_hands = video_handoff.try_take_hands();
            if video_handoff.hand_tracking_enabled() {
                // Freeze bare-hand tracking when in desktop mode or with headset off,
                // matching how body/controller TrackingPacket is gated on `in_world()`.
                if video_handoff.in_world() {
                    if let Some(hand_snap) = latest_hands {
                        let any_tracked = hand_snap.hands.iter().any(Option::is_some);
                        if any_tracked || sent_hands_active {
                            let pkt = HandTrackingPacket {
                                sequence: hand_tracking_sequence,
                                pose_time: hand_snap.pose_time,
                                reference_space_generation: hand_snap
                                    .reference_space_generation
                                    .get(),
                                hands: hand_snap.hands,
                            };
                            let _ = send_realtime(
                                session,
                                config.realtime_address,
                                hand_snap.observed_time,
                                Channel::Tracking,
                                hand_tracking_sequence,
                                Message::HandTracking(pkt),
                                None,
                            );
                            hand_tracking_sequence = hand_tracking_sequence.next();
                            sent_hands_active = any_tracked;
                        }
                    }
                }
            } else if sent_hands_active {
                let now = read_clock(clock)?;
                let pkt = HandTrackingPacket {
                    sequence: hand_tracking_sequence,
                    pose_time: now,
                    reference_space_generation: last_generation.unwrap_or(1),
                    hands: [None, None],
                };
                let _ = send_realtime(
                    session,
                    config.realtime_address,
                    now,
                    Channel::Tracking,
                    hand_tracking_sequence,
                    Message::HandTracking(pkt),
                    None,
                );
                hand_tracking_sequence = hand_tracking_sequence.next();
                sent_hands_active = false;
            }
        }

        if let Some((snapshot, inputs)) = handoff.take_with_controls() {
            report.tracking_taken = report.tracking_taken.saturating_add(1);
            let now = read_clock(clock)?;
            let deadline = tracking_deadline(snapshot, now, config.maximum_tracking_age)?;
            let Some(deadline) = deadline else {
                report.tracking_expired = report.tracking_expired.saturating_add(1);
                tracking_sequence = tracking_sequence.next();
                continue;
            };
            if record_generation(
                &mut last_generation,
                snapshot.reference_space_generation.get(),
                report,
            ) {
                if let Some(active) = active_stream.as_mut() {
                    active.assembler.stop();
                    video_handoff.begin_generation();
                    if config.avc_fixture_sink {
                        active.awaiting_independent_frame = true;
                        active.last_good_frame = FrameId::new(0);
                        active.recovery_outstanding = false;
                        active.recovery_requested_at = None;
                        active.recovery_first_requested_at = None;
                        let drops_before = recovery_drop_count(active.assembler.report());
                        request_recovery_after_drop(
                            drops_before,
                            1,
                            config,
                            handoff,
                            session,
                            report,
                            active,
                        )?;
                    }
                }
            }
            let user_present = video_handoff.in_world();
            if !user_present
                && !session
                    .negotiated_features
                    .contains(CapabilityFlags::USER_PRESENCE_V1)
            {
                continue;
            }
            let packet = tracking_packet(
                snapshot,
                inputs,
                tracking_sequence,
                session.negotiated_features,
                user_present,
            );
            let outcome = send_realtime(
                session,
                config.realtime_address,
                now,
                Channel::Tracking,
                tracking_sequence,
                Message::Tracking(packet),
                Some(deadline),
            )?;
            report.tracking_encoded = report.tracking_encoded.saturating_add(1);
            report.record_tracking_send(outcome);
            tracking_sequence = tracking_sequence.next();
            continue;
        }

        if active_stream.is_some() {
            let poll_budget = config.poll_interval.min(Duration::from_micros(250));
            let _ = session.udp.poll_readable(poll_budget);
        } else {
            handoff.wait(config.poll_interval);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_session_control(
    message: SessionControl,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    video_handoff: &VideoHandoff,
    desktop: &DesktopHandle,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    active_stream: &mut Option<ActiveSyntheticStream>,
) -> Result<(), NetworkWorkerError> {
    match message {
        SessionControl::StreamStart(start) => {
            let supported = start.config_revision != 0
                && !(start.configuration.codec == CodecId::AV1
                    && video_handoff.is_av1_runtime_disabled())
                && config.accepts_video(start.configuration, start.content)
                && session
                    .negotiated_codecs
                    .contains(start.configuration.codec);
            if !supported {
                report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
                return Ok(());
            }
            if let Some(active) = active_stream.as_ref() {
                if active.start == start {
                    report.duplicate_stream_starts =
                        report.duplicate_stream_starts.saturating_add(1);
                    send_stream_ready(session, start, config, handoff)?;
                    report.stream_ready_sent = report.stream_ready_sent.saturating_add(1);
                    return Ok(());
                }
                let stale_same_stream = start.stream_id == active.start.stream_id
                    && start.config_revision <= active.start.config_revision;
                if stale_same_stream {
                    report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
                    return Ok(());
                }
            }
            if let Some(mut previous) = active_stream.take() {
                previous.assembler.stop();
                report
                    .video_assembly
                    .accumulate(previous.assembler.report());
            }
            let mut assembler = SyntheticAssembler::new(AssemblerConfig {
                maximum_frame_bytes: if config.pcvr_avc_sbs || config.avc_native_sink {
                    crate::video::MAX_PCVR_FRAME_BYTES
                } else if config.avc_fixture_sink {
                    64 * 1024
                } else {
                    crate::video::SYNTHETIC_FRAME_BYTES
                },
                exact_frame_bytes: if config.avc_fixture_sink {
                    None
                } else {
                    Some(crate::video::SYNTHETIC_FRAME_BYTES)
                },
                stream_id: start.stream_id,
                config_revision: start.config_revision,
                initial_frame_id: start.initial_frame_id,
                maximum_incomplete_age: DurationNs::new(50_000_000),
                presentation_safety_margin: DurationNs::new(2_000_000),
            })?;
            if !interleaved_fec_negotiated(session.version, session.negotiated_features) {
                assembler.disable_parity_recovery();
            }
            if capability_negotiated(
                session.version,
                session.negotiated_features,
                CapabilityFlags::REED_SOLOMON_VIDEO_FEC,
            ) {
                assembler.use_reed_solomon();
            }
            video_handoff.set_negotiated_stream(
                start.configuration.stream.width_pixels(),
                start.configuration.stream.height_pixels(),
                start.configuration.codec,
            );
            let showing = match start.content {
                snail_protocol::StreamContent::Immersive => None,
                snail_protocol::StreamContent::Desktop { source_id } => Some(source_id),
            };
            // Set before the new generation so its first frame is presented right.
            video_handoff.set_desktop_source(showing);
            video_handoff.set_foveation(start.foveation);
            video_handoff.set_negotiated_color_depth(start.color_depth);
            desktop.set_showing(showing);
            let _ = video_handoff.take_decoder_recovery_requests();
            video_handoff.begin_generation();
            // Frame ids of a new stream may restart; old fields never apply.
            video_handoff.ssw().begin_stream(start.config_revision);
            send_stream_ready(session, start, config, handoff)?;
            *active_stream = Some(ActiveSyntheticStream {
                start,
                assembler,
                recovery_outstanding: false,
                recovery_requested_at: None,
                recovery_first_requested_at: None,
                last_good_frame: FrameId::new(0),
                awaiting_independent_frame: config.avc_fixture_sink,
                // Only AV1 keeps several pictures; the others still start over.
                frame_recovery: start.configuration.codec == CodecId::AV1
                    && capability_negotiated(
                        session.version,
                        session.negotiated_features,
                        CapabilityFlags::FRAME_RECOVERY_V1,
                    ),
                recovery_base: FrameId::new(0),
                next_recovery_sequence: Sequence::new(2),
                packet_tracker: VideoPacketTracker::default(),
                next_feedback_sequence: Sequence::new(0),
                next_telemetry_sequence: Sequence::new(0),
            });
            report.stream_starts = report.stream_starts.saturating_add(1);
            report.stream_ready_sent = report.stream_ready_sent.saturating_add(1);
        }
        SessionControl::StreamStop(stop) => {
            if active_stream
                .as_ref()
                .is_some_and(|active| active.start.stream_id == stop.stream_id)
            {
                finish_stream(active_stream, video_handoff, report);
                report.stream_stops = report.stream_stops.saturating_add(1);
            } else {
                report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
            }
        }
        SessionControl::Invalid => {
            report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
        }
    }
    Ok(())
}

/// Sends what the menu queued: a settings query or update (v0.7 only).
fn send_settings(
    session: &mut NetworkSession,
    remote_settings: &RemoteSettingsHandle,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let Some(outgoing) = remote_settings.take_outgoing(next) else {
        return Ok(());
    };
    *sequence = next;
    let message = match &outgoing {
        Outgoing::Query => Message::SettingsQuery(SettingsQuery { sequence: next }),
        Outgoing::Update {
            base_revision,
            changes,
        } => Message::SettingsUpdate(SettingsUpdate {
            sequence: next,
            base_revision: *base_revision,
            changes: WireList::new(changes),
        }),
        Outgoing::Clip(command) => Message::ClipCommand(*command),
    };
    // The handle only queues messages in sessions that negotiated settings.
    if !message_permitted(session.version, session.negotiated_features, &message) {
        remote_settings.cancel_rejected_outgoing(next);
        return Ok(());
    }
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

/// Sends the Meta body (`META_BODY_V1`): the rest pose reliably when it is
/// new to this session, then the latest joints. Frozen like the controllers
/// while the user is away or in desktop mode.
#[allow(clippy::too_many_arguments)]
fn send_meta_body(
    session: &mut NetworkSession,
    video_handoff: &VideoHandoff,
    joints_sequence: &mut Sequence,
    skeleton_sequence: &mut Sequence,
    skeleton_sent: &mut Option<u64>,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let link = video_handoff.meta_body();
    let latest = link.take();
    if !link.streaming() || !video_handoff.in_world() {
        return Ok(());
    }
    if let Some((serial, skeleton)) = link.skeleton_after(*skeleton_sent) {
        // Zero is not a valid reliable sequence.
        let next = Sequence::new(skeleton_sequence.get().wrapping_add(1).max(1));
        *skeleton_sent = Some(serial);
        if let Some(packet) = crate::meta_body::pack_skeleton(&skeleton, next) {
            *skeleton_sequence = next;
            let message = Message::BodySkeleton(packet);
            if message_permitted(session.version, session.negotiated_features, &message) {
                send_control(
                    &mut session.control,
                    Envelope {
                        version: session.version,
                        session_id: session.session_id,
                        message,
                    },
                    config.handshake_timeout,
                    config.poll_interval,
                    handoff,
                )?;
            }
        } else {
            log::warn!("Meta body skeleton has a non-finite joint; not sent");
        }
    }
    if let Some(body) = latest {
        let packet = crate::meta_body::pack_joints(&body, *joints_sequence);
        let _ = send_realtime(
            session,
            config.realtime_address,
            body.observed_time,
            Channel::Tracking,
            *joints_sequence,
            Message::BodyJoints(packet),
            None,
        );
        *joints_sequence = joints_sequence.next();
    }
    Ok(())
}

/// Sends the body request the menu queued (v0.16 with `BODY_V1` only).
fn send_body_command(
    session: &mut NetworkSession,
    remote_settings: &RemoteSettingsHandle,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    // Guard before mutating `body.pending.sent_as`.
    if !snail_protocol::capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::BODY_V1,
    ) {
        return Ok(());
    }
    // Zero means "unsolicited" in `BodyStatus`: never use it.
    let next = Sequence::new(sequence.get().wrapping_add(1).max(1));
    let Some(command) = remote_settings.take_body_outgoing(next) else {
        return Ok(());
    };
    *sequence = next;
    let message = Message::BodyCommand(command);
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

/// Sends the «Tracking» request the menu queued (v0.17 with `TRACKING_V1`).
fn send_tracking_command(
    session: &mut NetworkSession,
    remote_settings: &RemoteSettingsHandle,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    if !snail_protocol::capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::TRACKING_V1,
    ) {
        return Ok(());
    }
    // Zero means "unsolicited" in the answers: never use it.
    let next = Sequence::new(sequence.get().wrapping_add(1).max(1));
    let Some(command) = remote_settings.take_tracking_outgoing(next) else {
        return Ok(());
    };
    *sequence = next;
    let message = Message::TrackingCommand(command);
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

/// Asks the PC to show another monitor (v0.7 with `DESKTOP_V1` only).
fn send_source_select(
    session: &mut NetworkSession,
    source_id: u32,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::SourceSelect(snail_protocol::SourceSelect {
        sequence: next,
        source_id,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_pointer_button(
    session: &mut NetworkSession,
    button: snail_protocol::PointerButtonId,
    pressed: bool,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::PointerButton(snail_protocol::PointerButton {
        sequence: next,
        button,
        pressed,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_headset_optics(
    session: &mut NetworkSession,
    optics: snail_core::HeadsetOptics,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::HeadsetOptics(snail_protocol::HeadsetOpticsUpdate {
        sequence: next,
        optics,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_key_event(
    session: &mut NetworkSession,
    key: u16,
    pressed: bool,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::KeyEvent(snail_protocol::KeyEvent {
        sequence: next,
        key,
        pressed,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_text_input_event(
    session: &mut NetworkSession,
    event: &crate::desktop::OutgoingTextInputEvent,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::TextInputEvent(snail_protocol::TextInputEvent {
        sequence: next,
        session_id: event.session_id,
        action: event.action,
        text: &event.text,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_game_request(
    session: &mut NetworkSession,
    action: snail_protocol::GameAction,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::GameRequest(snail_protocol::GameRequest {
        sequence: next,
        action,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_pointer_scroll(
    session: &mut NetworkSession,
    dx: f32,
    dy: f32,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::PointerScroll(snail_protocol::PointerScroll {
        sequence: next,
        dx,
        dy,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_desktop_overlay_control(
    session: &mut NetworkSession,
    overlay: crate::desktop::DesktopOverlayUpdate,
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let next = Sequence::new(sequence.get().wrapping_add(1));
    let message = Message::DesktopOverlay(snail_protocol::DesktopOverlay {
        sequence: next,
        source_id: overlay.source_id,
        visible: overlay.visible,
        position: overlay.position,
        orientation: overlay.orientation,
        size: overlay.size,
    });
    if !message_permitted(session.version, session.negotiated_features, &message) {
        return Ok(());
    }
    *sequence = next;
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn send_stream_ready(
    session: &mut NetworkSession,
    start: StreamStart,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message: Message::StreamReady(StreamReady {
                sequence: start.sequence,
                stream_id: start.stream_id,
                config_revision: start.config_revision,
            }),
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )
}

fn finish_stream(
    active_stream: &mut Option<ActiveSyntheticStream>,
    video_handoff: &VideoHandoff,
    report: &mut NetworkWorkerReport,
) {
    if let Some(mut active) = active_stream.take() {
        active.assembler.stop();
        report.video_assembly.accumulate(active.assembler.report());
        video_handoff.end_generation();
    }
}

fn sync_hand_tracking_settings_from_message(video_handoff: &VideoHandoff, message: &Message<'_>) {
    let Message::SettingsSnapshot(snapshot) = message else {
        return;
    };
    for descriptor in snapshot.settings.iter() {
        if let (SettingId::HAND_TRACKING, SettingValue::Bool(enabled)) =
            (descriptor.id, descriptor.value)
        {
            video_handoff.set_hand_tracking_enabled(enabled);
        }
    }
}

fn sync_ssw_settings_from_message(ssw: &crate::ssw::SswLink, message: &Message<'_>) {
    let Message::SettingsSnapshot(snapshot) = message else {
        return;
    };
    for descriptor in snapshot.settings.iter() {
        match (descriptor.id, descriptor.value) {
            (SettingId::SSW_MODE, SettingValue::Enum(index)) => {
                ssw.set_mode(
                    snail_ssw::SswMode::from_setting(index).unwrap_or(snail_ssw::SswMode::Off),
                );
            }
            (SettingId::SSW_REFLEX2, SettingValue::Bool(enabled)) => {
                ssw.set_reflex2(enabled);
            }
            (SettingId::SSW_REFLEX2_HANDS, SettingValue::U32(percent)) => {
                ssw.set_live_hands(percent);
            }
            _ => {}
        }
    }
}

fn sync_audio_settings_from_message(
    audio_runtime: &snail_audio::QuestAudioRuntime,
    message: &Message<'_>,
) {
    let Message::SettingsSnapshot(snapshot) = message else {
        return;
    };
    for descriptor in snapshot.settings.iter() {
        match (descriptor.id, descriptor.value) {
            (SettingId::AUDIO_ENABLED, SettingValue::Bool(enabled)) => {
                audio_runtime.set_audio_enabled(enabled);
            }
            (SettingId::AUDIO_VOLUME_PERCENT, SettingValue::U32(percent)) => {
                audio_runtime.set_audio_volume_percent(percent);
            }
            (SettingId::MIC_ENABLED, SettingValue::Bool(enabled)) => {
                audio_runtime.set_mic_enabled(enabled);
            }
            (SettingId::MIC_GAIN_PERCENT, SettingValue::U32(percent)) => {
                audio_runtime.set_mic_gain_percent(percent);
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_realtime_response(
    bytes: &[u8],
    t4: TimestampNs,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    pending_sync: &mut Option<(Sequence, TimestampNs, Instant)>,
    clock_estimator: &mut ClockSyncEstimator,
    active_stream: Option<&mut ActiveSyntheticStream>,
    active_layer: Option<&mut ActiveLayer>,
    layer_link: &crate::desktop_layer::DesktopLayerLink,
    video_handoff: &VideoHandoff,
    haptic_handoff: &HapticHandoff,
    audio_runtime: &snail_audio::QuestAudioRuntime,
) -> Result<bool, NetworkWorkerError> {
    let envelope = match decode_message(bytes) {
        Ok(envelope)
            if envelope.session_id == session.session_id && envelope.version == session.version =>
        {
            envelope
        }
        Ok(_) | Err(_) => {
            report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
            session.udp.record_invalid();
            return Ok(false);
        }
    };
    if let Message::HapticFeedback(haptic) = envelope.message {
        session.udp.record_received(Channel::Telemetry, bytes.len());
        let _ = haptic_handoff.try_push(HapticPulse {
            controller_id: haptic.controller_id,
            duration_ns: haptic.duration_ns,
            frequency_hz: haptic.frequency_hz,
            amplitude: haptic.amplitude,
        });
        return Ok(true);
    }
    if let Message::AudioPacket(packet) = envelope.message {
        if packet.direction == AudioDirection::Downlink
            && capability_negotiated(
                session.version,
                session.negotiated_features,
                CapabilityFlags::AUDIO_V1,
            )
            && audio_runtime.push_downlink_packet(&packet)
        {
            session.udp.record_received(Channel::Telemetry, bytes.len());
            report.downlink_audio_packets_received =
                report.downlink_audio_packets_received.saturating_add(1);
            return Ok(true);
        }
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        session.udp.record_invalid();
        return Ok(false);
    }
    if let Message::MotionFieldChunk(chunk) = envelope.message {
        // RFC-0007 §2: only a v0.8+ session that negotiated SSW_V1 receives
        // fields; anything else is dropped and counted, never fatal.
        if video_handoff.ssw().negotiated() {
            session.udp.record_received(Channel::Telemetry, bytes.len());
            report.ssw_chunks_received = report.ssw_chunks_received.saturating_add(1);
            video_handoff.ssw().push_chunk(&chunk, Instant::now());
            return Ok(true);
        }
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        session.udp.record_invalid();
        return Ok(false);
    }
    match envelope.message {
        Message::Video(packet) => {
            return process_video_datagram(
                packet.sequence,
                bytes.len(),
                t4,
                config,
                handoff,
                session,
                report,
                active_stream,
                video_handoff,
                |assembler, now| assembler.push(packet, now),
            );
        }
        Message::VideoShard(packet)
            if active_layer
                .as_ref()
                .is_some_and(|layer| layer.stream.stream_id == packet.stream_id.get()) =>
        {
            let layer = active_layer.expect("checked above");
            return Ok(process_layer_shard(
                packet,
                bytes.len(),
                t4,
                session,
                report,
                layer,
                layer_link,
            ));
        }
        Message::VideoShard(packet)
            if layer_link.available()
                && active_stream
                    .as_ref()
                    .is_some_and(|active| active.start.stream_id != packet.stream_id) =>
        {
            // Early (UDP arriving before TCP DesktopLayerStream) or trailing
            // shards of a stopped/reconfigured desktop layer stream: ignore so
            // they do not inflate the main eye stream's invalid_datagrams.
            return Ok(true);
        }
        Message::VideoShard(packet) => {
            return process_video_datagram(
                packet.sequence,
                bytes.len(),
                t4,
                config,
                handoff,
                session,
                report,
                active_stream,
                video_handoff,
                |assembler, now| assembler.push_shard(packet, now),
            );
        }
        _ => {}
    }
    let Message::ClockSyncResponse(response) = envelope.message else {
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        session.udp.record_invalid();
        return Ok(false);
    };
    let Some((sequence, t1, _)) = *pending_sync else {
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        return Ok(false);
    };
    if response.sequence != sequence || response.t1 != t1 {
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        return Ok(false);
    }
    session.udp.record_received(Channel::ClockSync, bytes.len());
    let outcome = send_realtime(
        session,
        config.realtime_address,
        t4,
        Channel::ClockSync,
        sequence,
        Message::ClockSyncComplete(ClockSyncComplete {
            sequence,
            t1,
            t2: response.t2,
            t3: response.t3,
            t4,
        }),
        None,
    )?;
    if matches!(outcome, SendOutcome::Sent { .. }) {
        report.clock_sync_completions_sent = report.clock_sync_completions_sent.saturating_add(1);
    }
    *pending_sync = None;
    if let Ok(sample) = ClockSyncSample::new(t1, response.t2, response.t3, t4) {
        if let Ok(observe) = clock_estimator.observe(sample, t4) {
            match observe {
                ObserveOutcome::Accepted => {
                    report.clock_samples_accepted = report.clock_samples_accepted.saturating_add(1);
                }
                ObserveOutcome::RejectedOutlier { .. } => {
                    report.clock_outliers_rejected =
                        report.clock_outliers_rejected.saturating_add(1);
                }
            }
            if let Some(estimate) = clock_estimator.estimate() {
                if let Ok(mapper) =
                    ClockMapper::new(session.session_id, estimate, QUEST_MAPPING_MAX_AGE)
                {
                    video_handoff.publish_clock_mapper(session.session_id, mapper);
                }
            }
        }
    }
    Ok(true)
}

/// Publishes a frame the assembler finished, if any, and asks for recovery
/// when the step from `before` lost one.
#[allow(clippy::too_many_arguments)]
fn deliver_assembly_update(
    update: crate::video::AssemblyUpdate,
    before: crate::video::AssemblyReport,
    received_at: TimestampNs,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    active: &mut ActiveSyntheticStream,
    video_handoff: &VideoHandoff,
) -> Result<(), NetworkWorkerError> {
    let drops_before = recovery_drop_count(before);
    if let Some(reassembly_ns) = update.reassembly_ns {
        video_handoff.observe_quest_reassembly_ns(i64::try_from(reassembly_ns).unwrap_or(i64::MAX));
    }
    let was_awaiting = active.awaiting_independent_frame;
    if config.avc_fixture_sink
        && active.assembler.report().reference_loss_events > before.reference_loss_events
    {
        if !was_awaiting && !active.frame_recovery {
            video_handoff.request_decoder_flush();
        }
        active.awaiting_independent_frame = true;
    }
    let mut continuity_losses = 0_u64;
    if let Some(frame) = update.completed {
        video_handoff.observe_lan_source_to_receive_hs(received_at, frame.metadata.source_time);
        let is_keyframe = frame.metadata.flags.contains(FrameFlags::KEYFRAME);
        let stands_alone = active.stands_alone(frame.metadata.flags);
        if config.avc_fixture_sink && !stands_alone {
            let missing = missing_frame_ids_since(
                before.last_completed_frame_id,
                frame.metadata.frame_id.get(),
            );
            if missing > 0 {
                report.avc_frame_id_gap_events = report.avc_frame_id_gap_events.saturating_add(1);
                report.avc_missing_frame_ids = report.avc_missing_frame_ids.saturating_add(missing);
                if !active.awaiting_independent_frame && !active.frame_recovery {
                    video_handoff.request_decoder_flush();
                }
                active.awaiting_independent_frame = true;
                continuity_losses = 1;
            }
        }
        if !admit_independent_frame(&mut active.awaiting_independent_frame, stands_alone) {
            report.dependent_frames_suppressed =
                report.dependent_frames_suppressed.saturating_add(1);
            if config.avc_fixture_sink && !active.recovery_outstanding {
                continuity_losses = 1;
            }
        } else {
            let frame_id = frame.metadata.frame_id;
            // Frames come together when a full network empties. In a recovery
            // session only one that needs nothing queued takes another's place.
            let keep_queued = active.frame_recovery
                && !(stands_alone && active.last_good_frame > active.recovery_base);
            let outcome = video_handoff.try_publish_behind(frame, keep_queued);
            let published_ok = matches!(
                outcome,
                VideoPublishOutcome::Published | VideoPublishOutcome::Replaced
            );
            let took_its_place =
                active.frame_recovery && stands_alone && outcome == VideoPublishOutcome::Replaced;
            if config.avc_fixture_sink
                && !is_keyframe
                && outcome != VideoPublishOutcome::Published
                && !took_its_place
            {
                if outcome == VideoPublishOutcome::Replaced {
                    video_handoff.request_decoder_flush();
                    active.forget_last_good();
                }
                active.awaiting_independent_frame = true;
                continuity_losses = continuity_losses.saturating_add(1);
            } else if config.avc_fixture_sink && is_keyframe && !published_ok {
                active.awaiting_independent_frame = true;
                continuity_losses = continuity_losses.saturating_add(1);
            } else {
                active.last_good_frame = frame_id;
                if active.recovery_outstanding && stands_alone {
                    active.recovery_outstanding = false;
                    active.recovery_requested_at = None;
                    if let Some(first_requested_at) = active.recovery_first_requested_at.take() {
                        record_recovery_duration(report, first_requested_at.elapsed());
                    }
                    report.recovery_keyframes_completed =
                        report.recovery_keyframes_completed.saturating_add(1);
                }
            }
        }
    }
    request_recovery_after_drop(
        drops_before,
        continuity_losses,
        config,
        handoff,
        session,
        report,
        active,
    )
}

fn next_sequence(sequence: &mut Sequence) -> Sequence {
    *sequence = Sequence::new(sequence.get().wrapping_add(1));
    *sequence
}

/// Hands over frames held behind a fast NACK and sends the next request.
#[allow(clippy::too_many_arguments)]
fn service_fast_nack(
    now: TimestampNs,
    (mode, rtt_ns): (NackMode, u64),
    sequence: &mut Sequence,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    active: &mut ActiveSyntheticStream,
    video_handoff: &VideoHandoff,
) -> Result<(), NetworkWorkerError> {
    active.assembler.set_nack(mode, rtt_ns);
    loop {
        let before = active.assembler.report();
        let Some(update) = active
            .assembler
            .take_released(now, video_handoff.is_drained())
        else {
            break;
        };
        deliver_assembly_update(
            update,
            before,
            now,
            config,
            handoff,
            session,
            report,
            active,
            video_handoff,
        )?;
    }
    while let Some((frame_id, shards)) = active.assembler.poll_nack(now) {
        let mut map = [0; MAX_NACK_MAP_BYTES];
        let message = match mode {
            NackMode::List => {
                let mut shard_indices = [0; MAX_NACK_SHARDS];
                for (slot, shard) in shard_indices.iter_mut().zip(&shards) {
                    *slot = *shard;
                }
                Message::VideoNack(VideoNack {
                    sequence: next_sequence(sequence),
                    stream_id: active.start.stream_id,
                    frame_id,
                    count: shards.len() as u8,
                    shard_indices,
                })
            }
            NackMode::Map => {
                let Some((first_shard, length)) = VideoNackMap::fill(&shards, &mut map) else {
                    continue;
                };
                Message::VideoNackMap(VideoNackMap {
                    sequence: next_sequence(sequence),
                    stream_id: active.start.stream_id,
                    frame_id,
                    first_shard,
                    map: &map[..length],
                })
            }
        };
        send_realtime(
            session,
            config.realtime_address,
            now,
            Channel::Telemetry,
            *sequence,
            message,
            None,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn process_video_datagram<F>(
    packet_seq: Sequence,
    datagram_len: usize,
    t4: TimestampNs,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    active_stream: Option<&mut ActiveSyntheticStream>,
    video_handoff: &VideoHandoff,
    push_fn: F,
) -> Result<bool, NetworkWorkerError>
where
    F: FnOnce(
        &mut SyntheticAssembler,
        TimestampNs,
    ) -> Result<crate::video::AssemblyUpdate, crate::video::AssemblyError>,
{
    let Some(active) = active_stream else {
        report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
        session.udp.record_invalid();
        return Ok(false);
    };
    report.video_datagrams_received = report.video_datagrams_received.saturating_add(1);
    let before = active.assembler.report();
    match push_fn(&mut active.assembler, t4) {
        Ok(update) => {
            active.packet_tracker.record_packet(
                packet_seq,
                update.disposition == crate::video::FragmentDisposition::Duplicate,
            );
            session.udp.record_received(Channel::Video, datagram_len);
            deliver_assembly_update(
                update,
                before,
                t4,
                config,
                handoff,
                session,
                report,
                active,
                video_handoff,
            )?;
            Ok(true)
        }
        Err(_) => {
            report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
            session.udp.record_invalid();
            Ok(false)
        }
    }
}

/// `DesktopLayerStream` (v0.10): starts, changes or stops the layer stream.
fn handle_desktop_layer_stream(
    message: snail_protocol::DesktopLayerStream,
    desktop: &DesktopHandle,
    active_layer: &mut Option<ActiveLayer>,
    session: &NetworkSession,
    report: &mut NetworkWorkerReport,
) -> Result<(), NetworkWorkerError> {
    let Some(config) = message.stream else {
        if active_layer.take().is_some() {
            log::info!("SnailXR desktop layer stream stopped by the PC");
        }
        desktop.layer().set_stream(None);
        return Ok(());
    };
    let codec = match snail_codec::VideoCodec::from_codec_id(config.codec) {
        Ok(codec @ (snail_codec::VideoCodec::Avc | snail_codec::VideoCodec::Hevc)) => codec,
        Ok(snail_codec::VideoCodec::Av1) if session.negotiated_codecs.contains(CodecId::AV1) => {
            snail_codec::VideoCodec::Av1
        }
        _ => {
            report.invalid_control_frames = report.invalid_control_frames.saturating_add(1);
            return Ok(());
        }
    };
    let stream = crate::desktop_layer::LayerStream {
        stream_id: config.stream_id.get(),
        config_revision: config.config_revision,
        codec,
        width: u32::from(config.width),
        height: u32::from(config.height),
    };
    if active_layer
        .as_ref()
        .is_some_and(|active| active.stream == stream)
    {
        return Ok(());
    }
    let mut assembler = SyntheticAssembler::new(AssemblerConfig {
        maximum_frame_bytes: crate::video::MAX_PCVR_FRAME_BYTES,
        exact_frame_bytes: None,
        stream_id: config.stream_id,
        config_revision: config.config_revision,
        initial_frame_id: config.initial_frame_id,
        maximum_incomplete_age: DurationNs::new(100_000_000),
        presentation_safety_margin: DurationNs::new(0),
    })?;
    if !interleaved_fec_negotiated(session.version, session.negotiated_features) {
        assembler.disable_parity_recovery();
    }
    if capability_negotiated(
        session.version,
        session.negotiated_features,
        CapabilityFlags::REED_SOLOMON_VIDEO_FEC,
    ) {
        assembler.use_reed_solomon();
    }
    log::info!(
        "SnailXR desktop layer stream started: stream={} rev={} {:?} {}x{} source={}",
        stream.stream_id,
        stream.config_revision,
        stream.codec,
        stream.width,
        stream.height,
        config.source_id
    );
    *active_layer = Some(ActiveLayer {
        stream,
        assembler,
        last_good_frame: FrameId::new(0),
        next_keyframe_sequence: Sequence::new(1),
        last_keyframe_request: None,
        loss_pending: false,
    });
    desktop.set_active_source(Some(config.source_id));
    desktop.layer().set_stream(Some(stream));
    Ok(())
}

/// One `VideoShard` of the layer stream: complete frames go to the decoder.
fn process_layer_shard(
    packet: snail_protocol::VideoShardPacket<'_>,
    datagram_len: usize,
    t4: TimestampNs,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    layer: &mut ActiveLayer,
    link: &crate::desktop_layer::DesktopLayerLink,
) -> bool {
    let drops_before = recovery_drop_count(layer.assembler.report());
    match layer.assembler.push_shard(packet, t4) {
        Ok(update) => {
            session.udp.record_received(Channel::Video, datagram_len);
            report.layer_datagrams_received = report.layer_datagrams_received.saturating_add(1);
            if recovery_drop_count(layer.assembler.report()) > drops_before {
                layer.loss_pending = true;
            }
            if let Some(frame) = update.completed {
                let keyframe = frame.metadata.flags.contains(FrameFlags::KEYFRAME);
                let frame_id = frame.metadata.frame_id;
                let queued = link.push_frame(crate::desktop_layer::LayerFrame {
                    config_revision: frame.metadata.config_revision,
                    frame_id: frame_id.get(),
                    keyframe,
                    bytes: frame.bytes,
                });
                if queued {
                    layer.last_good_frame = frame_id;
                    report.layer_frames_completed = report.layer_frames_completed.saturating_add(1);
                }
            }
            true
        }
        Err(_) => {
            report.invalid_datagrams = report.invalid_datagrams.saturating_add(1);
            session.udp.record_invalid();
            false
        }
    }
}

/// Asks the PC for a layer keyframe after a loss or a decoder (re)start,
/// at most once per [`LAYER_KEYFRAME_REQUEST_INTERVAL`].
fn request_layer_keyframe(
    layer: &mut ActiveLayer,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
) -> Result<(), NetworkWorkerError> {
    if !layer.loss_pending
        || layer
            .last_keyframe_request
            .is_some_and(|at| at.elapsed() < LAYER_KEYFRAME_REQUEST_INTERVAL)
    {
        return Ok(());
    }
    let stream_id = snail_protocol::StreamId::new(layer.stream.stream_id)
        .expect("layer stream IDs are nonzero");
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message: Message::KeyframeRequest(KeyframeRequest {
                sequence: layer.next_keyframe_sequence,
                stream_id,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: layer.last_good_frame,
            }),
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )?;
    layer.next_keyframe_sequence = layer.next_keyframe_sequence.next();
    layer.last_keyframe_request = Some(Instant::now());
    layer.loss_pending = false;
    Ok(())
}

impl ActiveSyntheticStream {
    /// Whether a frame can be decoded whatever was lost before it: a keyframe,
    /// or one that recovers while the decoder still has the last good frame.
    fn stands_alone(&self, flags: FrameFlags) -> bool {
        flags.contains(FrameFlags::KEYFRAME)
            || (self.recovers_lightly() && flags.contains(FrameFlags::RECOVERY))
    }

    fn recovers_lightly(&self) -> bool {
        self.frame_recovery && self.last_good_frame.get() != 0
    }

    /// The decoder lost its pictures: only a keyframe will do. A request that
    /// named one of them no longer serves, so the next one need not wait.
    fn forget_last_good(&mut self) {
        if self.recovers_lightly() {
            self.recovery_outstanding = false;
            self.recovery_requested_at = None;
        }
        self.last_good_frame = FrameId::new(0);
    }
}

fn admit_independent_frame(awaiting: &mut bool, stands_alone: bool) -> bool {
    if stands_alone {
        *awaiting = false;
        true
    } else {
        !*awaiting
    }
}

fn missing_frame_ids_since(previous_completed: Option<u64>, current: u64) -> u64 {
    previous_completed.map_or(0, |previous| {
        current.saturating_sub(previous.saturating_add(1))
    })
}

fn recovery_drop_count(report: AssemblyReport) -> u64 {
    report
        .incomplete_frames_expired
        .saturating_add(report.incomplete_frames_evicted)
        .saturating_add(report.incomplete_frames_dropped_after_completion)
        .saturating_add(report.late_reference_frames)
}

fn request_recovery_after_drop(
    drops_before: u64,
    continuity_losses: u64,
    config: NetworkWorkerConfig,
    handoff: &TrackingHandoff,
    session: &mut NetworkSession,
    report: &mut NetworkWorkerReport,
    active: &mut ActiveSyntheticStream,
) -> Result<(), NetworkWorkerError> {
    let drops_after = recovery_drop_count(active.assembler.report());
    let new_drops = drops_after
        .saturating_sub(drops_before)
        .saturating_add(continuity_losses);
    let retry_interval = if active.recovers_lightly() {
        LIGHT_RECOVERY_RETRY_INTERVAL
    } else {
        RECOVERY_REQUEST_RETRY_INTERVAL
    };
    let retry_due = active.recovery_outstanding
        && active
            .recovery_requested_at
            .is_some_and(|requested| requested.elapsed() >= retry_interval)
        && !active.assembler.keyframe_arriving();
    if new_drops == 0 && !retry_due {
        return Ok(());
    }
    if active.recovery_outstanding && !retry_due {
        report.keyframe_requests_coalesced =
            report.keyframe_requests_coalesced.saturating_add(new_drops);
        return Ok(());
    }
    if retry_due {
        report.keyframe_request_retries = report.keyframe_request_retries.saturating_add(1);
    }
    send_control(
        &mut session.control,
        Envelope {
            version: session.version,
            session_id: session.session_id,
            message: Message::KeyframeRequest(KeyframeRequest {
                sequence: active.next_recovery_sequence,
                stream_id: active.start.stream_id,
                reason: KeyframeReason::FrameLoss,
                last_good_frame: active.last_good_frame,
            }),
        },
        config.handshake_timeout,
        config.poll_interval,
        handoff,
    )?;
    active.next_recovery_sequence = active.next_recovery_sequence.next();
    active.recovery_base = active.last_good_frame;
    let requested_at = Instant::now();
    if !active.recovery_outstanding {
        active.recovery_first_requested_at = Some(requested_at);
    }
    active.recovery_outstanding = true;
    active.recovery_requested_at = Some(requested_at);
    report.keyframe_requests_sent = report.keyframe_requests_sent.saturating_add(1);
    Ok(())
}

fn record_recovery_duration(report: &mut NetworkWorkerReport, elapsed: Duration) {
    let nanos = u64::try_from(elapsed.as_nanos()).unwrap_or(u64::MAX);
    report.recovery_request_to_idr_max_ns = report.recovery_request_to_idr_max_ns.max(nanos);
    let bucket = match nanos {
        0..50_000_000 => 0,
        50_000_000..100_000_000 => 1,
        100_000_000..250_000_000 => 2,
        _ => 3,
    };
    report.recovery_request_to_idr_buckets[bucket] =
        report.recovery_request_to_idr_buckets[bucket].saturating_add(1);
}

fn tracking_packet(
    snapshot: TrackingSnapshot,
    inputs: [Option<ControllerInputSnapshot>; 2],
    sequence: Sequence,
    negotiated_features: CapabilityFlags,
    user_present: bool,
) -> snail_protocol::TrackingPacket {
    let include_inputs =
        user_present && negotiated_features.contains(CapabilityFlags::CONTROLLER_INPUT_SNAPSHOT);
    let drag = snail_core::touch_plus_buttons::SPACE_DRAG_MASK as u32;
    let wire_mask = if negotiated_features.contains(CapabilityFlags::SPACE_DRAG_V1) {
        u32::MAX
    } else {
        !(drag | (drag << snail_core::touch_plus_buttons::TOUCH_SHIFT))
    };
    let controllers = if negotiated_features.contains(CapabilityFlags::PRIMARY_CONTROLLER_POSE) {
        let [left_pose, right_pose] = snapshot.controllers;
        let [left_in, right_in] = inputs;
        [left_pose.zip(Some(left_in)), right_pose.zip(Some(right_in))].map(|pair| {
            pair.map(|(controller, input)| {
                let (buttons, trigger, grip, thumbstick) = if include_inputs {
                    input.map_or((0, 0.0, 0.0, [0.0; 2]), |inp| {
                        (
                            // The synthetic drag bits (MB-2) exist only with
                            // SPACE_DRAG_V1; a PC without it never sees them.
                            inp.to_wire_buttons() & wire_mask,
                            if inp.trigger.is_finite() {
                                inp.trigger.clamp(0.0, 1.0)
                            } else {
                                0.0
                            },
                            if inp.grip.is_finite() {
                                inp.grip.clamp(0.0, 1.0)
                            } else {
                                0.0
                            },
                            [
                                if inp.thumbstick[0].is_finite() {
                                    inp.thumbstick[0].clamp(-1.0, 1.0)
                                } else {
                                    0.0
                                },
                                if inp.thumbstick[1].is_finite() {
                                    inp.thumbstick[1].clamp(-1.0, 1.0)
                                } else {
                                    0.0
                                },
                            ],
                        )
                    })
                } else {
                    (0, 0.0, 0.0, [0.0; 2])
                };
                ControllerState {
                    controller_id: controller.controller_id,
                    tracked_pose: TrackedPose::from(controller.pose),
                    buttons,
                    trigger,
                    grip,
                    thumbstick,
                }
            })
        })
    } else {
        [None, None]
    };
    let mut head = TrackedPose::from(snapshot.head);
    if !user_present && negotiated_features.contains(CapabilityFlags::USER_PRESENCE_V1) {
        head.flags = head.flags.union(PoseFlags::USER_ABSENT);
    }
    snail_protocol::TrackingPacket {
        sequence,
        observed_time: snapshot.observed_time,
        pose_time: snapshot.pose_time,
        target_display_time: snapshot.target_display_time,
        reference_space_generation: Some(snapshot.reference_space_generation.get()),
        head,
        controllers,
    }
}

fn record_generation(
    last_generation: &mut Option<u32>,
    generation: u32,
    report: &mut NetworkWorkerReport,
) -> bool {
    let changed = last_generation.is_some_and(|previous| previous != generation);
    if changed {
        report.tracking_generation_changes = report.tracking_generation_changes.saturating_add(1);
    }
    *last_generation = Some(generation);
    changed
}

fn tracking_deadline(
    snapshot: TrackingSnapshot,
    now: TimestampNs,
    maximum_age: Duration,
) -> Result<Option<TimestampNs>, NetworkWorkerError> {
    if snapshot.observed_time.domain() != ClockDomain::Headset
        || now.domain() != ClockDomain::Headset
    {
        return Err(NetworkWorkerError::InvalidTrackingClock);
    }
    let deadline = snapshot
        .observed_time
        .checked_add(duration_ns(maximum_age)?)
        .ok_or(NetworkWorkerError::TrackingDeadlineOverflow)?;
    Ok((now <= deadline).then_some(deadline))
}

#[allow(clippy::too_many_arguments)]
fn send_realtime(
    session: &mut NetworkSession,
    target: SocketAddr,
    now: TimestampNs,
    channel: Channel,
    sequence: Sequence,
    message: Message<'_>,
    deadline: Option<TimestampNs>,
) -> Result<SendOutcome, NetworkWorkerError> {
    let mut bytes = [0_u8; DATAGRAM_LIMIT];
    let written = encode_message(
        &Envelope {
            version: session.version,
            session_id: session.session_id,
            message,
        },
        &mut bytes,
    )?;
    match session.udp.try_send_to(
        RealtimePacket {
            channel,
            session_id: session.session_id,
            sequence: sequence.get(),
            frame_id: None,
            deadline,
            bytes: &bytes[..written],
        },
        target,
        now,
    ) {
        Ok(outcome) => Ok(outcome),
        Err(err) if err.is_transient_udp() => Ok(SendOutcome::WouldBlock),
        Err(err) => Err(err.into()),
    }
}

fn send_control(
    control: &mut TcpControlStream,
    envelope: Envelope<'_>,
    timeout: Duration,
    poll_interval: Duration,
    handoff: &TrackingHandoff,
) -> Result<(), NetworkWorkerError> {
    let mut bytes = [0_u8; CONTROL_FRAME_LIMIT];
    let written = encode_message(&envelope, &mut bytes)?;
    let started = Instant::now();
    let mut outcome = control.try_send(&bytes[..written])?;
    while outcome == ControlSendOutcome::Pending {
        if handoff.should_stop() {
            return Err(NetworkWorkerError::Stopped);
        }
        if started.elapsed() >= timeout {
            return Err(NetworkWorkerError::HandshakeTimeout);
        }
        thread::sleep(poll_interval);
        outcome = control.poll_flush()?;
    }
    Ok(())
}

fn try_send_disconnect(
    session: &mut NetworkSession,
    poll_interval: Duration,
) -> Result<(), NetworkWorkerError> {
    let mut bytes = [0_u8; CONTROL_FRAME_LIMIT];
    let written = encode_message(
        &Envelope {
            version: session.version,
            session_id: session.session_id,
            message: Message::Disconnect(Disconnect {
                sequence: Sequence::new(1),
                reason: DisconnectReason::Requested,
            }),
        },
        &mut bytes,
    )?;
    let started = Instant::now();
    let mut outcome = session.control.try_send(&bytes[..written])?;
    while outcome == ControlSendOutcome::Pending && started.elapsed() < Duration::from_millis(50) {
        thread::sleep(poll_interval);
        outcome = session.control.poll_flush()?;
    }
    Ok(())
}

/// RFC-0007 §2.2: `SswTelemetry` goes out at 1 Hz.
const SSW_TELEMETRY_INTERVAL: Duration = Duration::from_secs(1);
/// One SSW log line every this many telemetry ticks.
const SSW_LOG_EVERY_TICKS: u64 = 10;
