//! Configuration, source profiles, impairments, and reports for the M7 synthetic server.

use super::*;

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
    pub(super) const fn is_avc(self) -> bool {
        matches!(
            self,
            Self::AvcFixture | Self::AvcDependent | Self::PcvrAvcSbs
        )
    }

    pub(super) const fn is_finite_avc_replay(self) -> bool {
        matches!(self, Self::AvcFixture | Self::AvcDependent)
    }

    pub(super) const fn avc_bytes(self) -> Option<&'static [u8]> {
        match self {
            Self::Synthetic | Self::PcvrAvcSbs => None,
            Self::AvcFixture => Some(AVC_BYTES),
            Self::AvcDependent => Some(AVC_DEPENDENT_BYTES),
        }
    }

    pub(super) const fn avc_unit_count(self) -> usize {
        match self {
            Self::Synthetic | Self::PcvrAvcSbs => 0,
            Self::AvcFixture => AVC_UNIT_COUNT,
            Self::AvcDependent => AVC_DEPENDENT_UNIT_COUNT,
        }
    }

    pub(super) fn configuration(self) -> StreamProtocolConfiguration {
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

    pub(super) fn capabilities(self) -> EndpointCapabilities {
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
pub(super) const LEGACY_DATAGRAM_BYTES: usize = 1_200;
/// Bounded wait for SO_SNDBUF space before a fragment is abandoned.
pub(super) const LIVE_SEND_BLOCK_BUDGET: Duration = Duration::from_millis(2);
/// Wired TCP (`adb reverse`) delivers frames reliably in order, so abandoning
/// mid-frame on brief backpressure guarantees a broken frame and an IDR burst.
pub(super) const LIVE_SEND_BLOCK_BUDGET_WIRED: Duration = Duration::from_millis(12);
pub(super) const LIVE_SEND_BLOCK_BACKOFF: Duration = Duration::from_micros(50);
/// A headset KeyframeRequest whose `last_good_frame` predates an IDR sent
/// within this window was issued before that IDR could arrive (one Wi-Fi RTT
/// plus reassembly). Honouring it would emit a second, redundant IDR burst.
/// It stays below the headset's 250 ms retry interval, so a request retried
/// because the IDR itself was lost is still honoured.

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

    pub(super) fn validate(self) -> Result<Self, ServerError> {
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
