//! Explicit M7 synthetic-video composition profile.

use std::io;
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use snail_core::{
    Capabilities, ClockDomain, ControllerId, FrameId, SessionId, StreamConfiguration, TimestampNs,
};
use snail_local_ipc::SystemMonotonicClock;
use snail_pairing::{IssuedChallenge, Random, SystemRandom};
use snail_protocol::{
    decode_message, encode_frame_metadata, encode_message, fec, fec_rs, interleaved_fec_negotiated,
    negotiate_version, CapabilityFlags, CodecId, CodecSet, Disconnect, DisconnectReason,
    EndpointCapabilities, Envelope, FrameFlags, FrameMetadata, HapticFeedback, Message,
    PairingResponse, ProtocolVersion, Sequence, ServerHello, StreamId, StreamProtocolConfiguration,
    StreamStart, StreamStop, StreamStopReason, TelemetryQuantiles, VideoFeedback, VideoPacket,
    VideoShardPacket, ViewLayout, FRAME_METADATA_LEN, HEADER_LEN, LAN_DATAGRAM_BYTES,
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
use crate::fec_policy::ParityPlan;
use crate::nack_ring::{NackRequest, NackRing};
use crate::receiver::DatagramOutcome;
use crate::{
    LiveTrackingSink, LiveVideoMailbox, LiveVideoReport, PairingGate, ReceiverConfig,
    RuntimeBridgeReport, RuntimeTrackingBridge, ServerError, SessionEndReason, SessionReport,
    TrackingReceiver,
};

const AVC_BYTES: &[u8] = include_bytes!("../../../snail-quest/assets/m8_avc_baseline.h264");
const AVC_UNIT_COUNT: usize = 8;
const AVC_DEPENDENT_BYTES: &[u8] = include_bytes!("../../assets/m8_avc_dependent.h264");
const AVC_DEPENDENT_UNIT_COUNT: usize = 16;
const MAX_AVC_REPLAY_FRAMES: u32 = 18_000;
const AVC_RECOVERY_RETRY_DELAYED_P_FRAMES: u8 = 10;
const AVC_RECOVERY_RETRY_MIN_FRAME_COUNT: u32 = 24;

mod config;
mod handshake;
mod pacing;
#[cfg(test)]
mod tests;

pub use config::*;
use handshake::*;
pub use pacing::*;

const LIVE_IDR_IN_FLIGHT_WINDOW: Duration = Duration::from_millis(150);
/// The same for a frame that recovers without being a keyframe: it is light and
/// the headset asks again after 80 ms.
const RECOVERY_IN_FLIGHT_WINDOW: Duration = Duration::from_millis(60);
/// And for a keyframe when the headset asks every 80 ms: no more keyframes than
/// when it asked every 250 ms.
const KEYFRAME_IN_FLIGHT_WINDOW: Duration = Duration::from_millis(250);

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
    /// Dashboard overlay hub routing Standable pointer/scroll/keyboard events.
    dashboard: Option<Arc<crate::DashboardOverlayHub>>,
    /// VR game launcher; `GAME_LAUNCHER_V1` is advertised only with it.
    games: Option<crate::games::GamesLink>,
    /// Local Unix socket for in-VR text input (`TEXT_INPUT_V1`).
    text_input: Option<snail_local_ipc::TextInputIpcServer>,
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
            dashboard: None,
            games: None,
            text_input: None,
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

    /// Lists the last VR games and opens them for the headset
    /// (`GAME_LAUNCHER_V1`) in dynamic PCVR sessions.
    #[must_use]
    pub fn with_games(mut self, games: crate::games::GamesLink) -> Self {
        self.games = Some(games);
        self
    }

    /// Bridges local OpenXR/VR app text-field focus and floating keyboard edits
    /// (`TEXT_INPUT_V1`, `text_input.sock`).
    #[must_use]
    pub fn with_text_input(mut self, server: snail_local_ipc::TextInputIpcServer) -> Self {
        self.text_input = Some(server);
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

    /// Routes VR pointer/scroll/keyboard input to connected OpenVR dashboard
    /// overlays (e.g. Standable) when selected in the monitor bar.
    #[must_use]
    pub fn with_dashboard(mut self, dashboard: Arc<crate::DashboardOverlayHub>) -> Self {
        self.dashboard = Some(dashboard);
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
        let mut preempting_session: Option<SyntheticHandshake> = None;
        while started.elapsed() < self.config.run_duration && !live_stopped(&live) {
            let session = if let Some(next_session) = preempting_session.take() {
                next_session
            } else {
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
                session
            };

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
            let result = self.run_session(
                session,
                started,
                &mut live,
                &mut pending,
                capacity,
                &mut preempting_session,
                &mut report,
            );
            self.udp.expect_wired(None);
            self.udp.disable_aead();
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
                if let Some(ref fb_slot) = run.link_feedback {
                    if let Ok(mut guard) = fb_slot.lock() {
                        *guard = None;
                    }
                }
                if let Some(ctrl) = run.controller.as_ref() {
                    ctrl.clear_headset_session();
                }
                run.mailbox.set_ssw_peer(false);
                run.mailbox.set_bitrate_limit(None);
                run.bridge.end(run.sink.as_tracking_sink_mut());
            }
            match result {
                Ok(summary) => report.last_session = Some(summary),
                Err(
                    err @ (ServerError::Transport(_)
                    | ServerError::Io(_)
                    | ServerError::ControlSendTimeout),
                ) => {
                    eprintln!(
                        "snail-server: session ended with transport error (continuing to listen): {err}"
                    );
                }
                Err(err) => return Err(err),
            }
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
            tx_queue: std::collections::VecDeque::new(),
            post_flush: PostFlushAction::None,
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
        if !pending.poll_tx()? {
            return Ok(HandshakeStep::Waiting(Box::new(pending)));
        }
        match std::mem::replace(&mut pending.post_flush, PostFlushAction::None) {
            PostFlushAction::None => {}
            PostFlushAction::Reject => return Err(HandshakeError::Rejected),
            PostFlushAction::CompleteSession {
                accepted,
                client_id,
                session_keys,
            } => {
                apply_headset(controller, &accepted);
                return self.accept_session(pending, *accepted, client_id, session_keys);
            }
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
            capabilities.features = capabilities
                .features
                .union(CapabilityFlags::PAIRING_V1)
                .union(CapabilityFlags::TRANSPORT_AEAD_V1);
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
            pending.enqueue_frame(Envelope {
                version: accepted.hello.version,
                session_id: accepted.session_id,
                message: Message::ServerHello(ServerHello {
                    sequence: accepted.hello.sequence,
                    accepted_version: accepted.hello.version,
                    session_id: accepted.session_id,
                    capabilities,
                }),
            })?;
            if restricted {
                if let Some(gate) = &self.pairing {
                    gate.log_legacy_admitted(&accepted.hello.client_name, pending.peer.ip());
                }
            }
            if pending.poll_tx()? {
                apply_headset(controller, &accepted);
                return self.accept_session(pending, accepted, None, None);
            }
            pending.since = Instant::now();
            pending.post_flush = PostFlushAction::CompleteSession {
                accepted: Box::new(accepted),
                client_id: None,
                session_keys: None,
            };
            return Ok(HandshakeStep::Waiting(Box::new(pending)));
        }
        let issued = self
            .pairing
            .as_mut()
            .and_then(|gate| gate.challenge(accepted.session_id, accepted.hello.sequence.next()))
            .ok_or(HandshakeError::Rejected)?;
        pending.enqueue_frame(Envelope {
            version: accepted.hello.version,
            session_id: accepted.session_id,
            message: Message::ServerHello(ServerHello {
                sequence: accepted.hello.sequence,
                accepted_version: accepted.hello.version,
                session_id: accepted.session_id,
                capabilities,
            }),
        })?;
        pending.enqueue_frame(Envelope {
            version: accepted.hello.version,
            session_id: accepted.session_id,
            message: Message::PairingChallenge(issued.message()),
        })?;
        let _ = pending.poll_tx()?;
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
        let client_id = Some(response.client_id);
        let challenge_msg = issued.message();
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
        pending.enqueue_frame(Envelope {
            version: accepted.hello.version,
            session_id: accepted.session_id,
            message: Message::PairingResult(reply.result),
        })?;
        let flushed = pending.poll_tx()?;
        if !reply.grants_session() {
            if flushed {
                return Err(HandshakeError::Rejected);
            }
            pending.since = Instant::now();
            pending.post_flush = PostFlushAction::Reject;
            return Ok(HandshakeStep::Waiting(Box::new(pending)));
        }
        let negotiated_features = accepted
            .hello
            .capabilities
            .features
            .intersection(accepted.capabilities.features);
        let session_keys = if snail_protocol::capability_negotiated(
            accepted.hello.version,
            negotiated_features,
            CapabilityFlags::TRANSPORT_AEAD_V1,
        ) {
            reply.session_secret.map(|secret| {
                snail_transport::SessionKeys::derive(
                    secret.as_bytes(),
                    &challenge_msg.server_id,
                    &response.client_id,
                    accepted.session_id,
                    &challenge_msg.nonce,
                    &response.client_nonce,
                )
            })
        } else {
            None
        };
        if flushed {
            apply_headset(controller, &accepted);
            return self.accept_session(pending, accepted, client_id, session_keys);
        }
        pending.since = Instant::now();
        pending.post_flush = PostFlushAction::CompleteSession {
            accepted: Box::new(accepted),
            client_id,
            session_keys,
        };
        Ok(HandshakeStep::Waiting(Box::new(pending)))
    }

    fn accept_session(
        &self,
        mut pending: PendingHandshake,
        accepted: AcceptedHello,
        client_id: Option<[u8; 16]>,
        session_keys: Option<snail_transport::SessionKeys>,
    ) -> Result<HandshakeStep, HandshakeError> {
        if let Some(keys) = &session_keys {
            pending
                .control
                .enable_aead(&keys.s2c_control, &keys.c2s_control, accepted.session_id);
        }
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
            client_id,
            session_keys,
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
            .union(CapabilityFlags::SSW_DEPTH_V1)
            .union(CapabilityFlags::SSW_HANDS_V1)
            .union(CapabilityFlags::SSW_PANELS_V1)
            .union(CapabilityFlags::SPACE_DRAG_V1)
            .union(CapabilityFlags::OPTICS_V1)
            .union(CapabilityFlags::OVERLAY_EX_V1)
            .union(CapabilityFlags::HAND_TRACKING_V1)
            .union(CapabilityFlags::USER_PRESENCE_V1)
            .union(CapabilityFlags::FOVEATED_ENCODING_V1)
            .union(ctrl.advertised_ten_bit_features());
        if fast_nack_enabled() {
            features = features
                .union(CapabilityFlags::FAST_NACK_V1)
                .union(CapabilityFlags::FAST_NACK_V2);
        }
        if reed_solomon_enabled() {
            features = features.union(CapabilityFlags::REED_SOLOMON_VIDEO_FEC);
        }
        if frame_recovery_enabled() {
            features = features.union(CapabilityFlags::FRAME_RECOVERY_V1);
        }
        if self.settings.is_some() {
            features = features.union(CapabilityFlags::SETTINGS_V1);
        }
        if self.games.is_some() {
            features = features.union(CapabilityFlags::GAME_LAUNCHER_V1);
        }
        if self.text_input.is_some() {
            features = features.union(CapabilityFlags::TEXT_INPUT_V1);
        }
        if self.desktop.is_some() {
            features = features
                .union(CapabilityFlags::DESKTOP_V1)
                .union(CapabilityFlags::POINTER_V1)
                .union(CapabilityFlags::DESKTOP_OVERLAY_V1)
                .union(CapabilityFlags::KEYBOARD_V1)
                .union(CapabilityFlags::GAMEPAD_V1);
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

    #[allow(clippy::too_many_arguments)]
    fn run_session(
        &mut self,
        mut session: SyntheticHandshake,
        server_started: Instant,
        live: &mut Option<LiveRun<'_>>,
        pending: &mut Vec<PendingHandshake>,
        pending_capacity: usize,
        preempting_session: &mut Option<SyntheticHandshake>,
        server_report: &mut SyntheticServerReport,
    ) -> Result<SyntheticSessionReport, ServerError> {
        let mut last_listener_poll = Instant::now();
        let mut last_revocation_check = Instant::now();
        let version = session.receiver.version();
        if let Some(keys) = &session.session_keys {
            self.udp.enable_aead(
                &keys.s2c_realtime,
                &keys.c2s_realtime,
                session.session_id,
                keys.session_tag,
            );
            println!("SnailXR v0.31 TRANSPORT_AEAD_V1 enabled (ChaCha20-Poly1305)");
        } else {
            self.udp.disable_aead();
        }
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
            && [CapabilityFlags::FAST_NACK_V1, CapabilityFlags::FAST_NACK_V2]
                .into_iter()
                .any(|nack| {
                    snail_protocol::capability_negotiated(
                        version,
                        session.receiver.negotiated_features(),
                        nack,
                    )
                });
        // Interleaved parity first: v0.5 peers get data shards only (RFC-0006).
        let parity = interleaved_fec_negotiated(version, session.receiver.negotiated_features())
            && !self.wired_session;
        let reed_solomon = parity
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::REED_SOLOMON_VIDEO_FEC,
            );
        let frame_recovery = snail_protocol::capability_negotiated(
            version,
            session.receiver.negotiated_features(),
            CapabilityFlags::FRAME_RECOVERY_V1,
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
        let gamepad_session = desktop_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::GAMEPAD_V1,
            );
        // The dock switches with reserved `KeyEvent` codes, so it needs a
        // keyboard session too.
        let workspaces_session = keyboard_session
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::WORKSPACES_V1,
            );
        let mut games_session = self
            .games
            .clone()
            .filter(|_| {
                snail_protocol::capability_negotiated(
                    version,
                    session.receiver.negotiated_features(),
                    CapabilityFlags::GAME_LAUNCHER_V1,
                )
            })
            .map(crate::games::GamesSession::new);
        let text_input_session = self.text_input.is_some()
            && snail_protocol::capability_negotiated(
                version,
                session.receiver.negotiated_features(),
                CapabilityFlags::TEXT_INPUT_V1,
            );
        let mut sent_text_input_revision: Option<u64> = None;
        let overlay_ex_session = snail_protocol::capability_negotiated(
            version,
            session.receiver.negotiated_features(),
            CapabilityFlags::OVERLAY_EX_V1,
        );
        // Until the session ends, notifications go straight to the headset.
        let _notified_headset = self
            .notifications
            .as_ref()
            .filter(|_| overlay_ex_session)
            .map(|service| service.headset_connected());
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
        let mut slow_layer: Option<crate::desktop_layer::SlowFrame> = None;
        let mut layer_keyframe_requests = 0_u64;
        let mut layer_frames_sent = 0_u64;
        let mut virtual_pointer = snail_local_ipc::VirtualPointer::lazy();
        let mut virtual_keyboard = snail_local_ipc::VirtualKeyboard::lazy();
        let mut virtual_gamepad = snail_local_ipc::VirtualGamepad::lazy();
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
            if ctrl.ten_bit_requested() {
                match active.color_depth {
                    snail_protocol::ColorDepth::Bit10 => {
                        eprintln!("snail-server: 10-bit color active")
                    }
                    snail_protocol::ColorDepth::Bit8 => eprintln!(
                        "snail-server: 10-bit color not available with this codec, GPU or headset; sending 8 bits"
                    ),
                }
            }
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
            run.mailbox
                .set_ssw_depth_peer(snail_protocol::capability_negotiated(
                    version,
                    features,
                    CapabilityFlags::SSW_DEPTH_V1,
                ));
            run.mailbox
                .set_ssw_hands_peer(snail_protocol::capability_negotiated(
                    version,
                    features,
                    CapabilityFlags::SSW_HANDS_V1,
                ));
            run.mailbox
                .set_ssw_panels_peer(snail_protocol::capability_negotiated(
                    version,
                    features,
                    CapabilityFlags::SSW_PANELS_V1,
                ));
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
        let mut last_recovery_sent: Option<(FrameId, Instant)> = None;
        let mut recovery_frames_sent = 0_u64;
        let mut live_keyframes_sent = 0_u64;
        let mut next_link_health = Instant::now();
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
        let mut audio_repeat =
            crate::audio_repeat::enabled_from_env().then(crate::audio_repeat::AudioRepeat::default);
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
        let mut link_brake = (!self.wired_session && crate::link_brake::enabled_from_env())
            .then(crate::LinkBrake::default);
        if let Some(run) = live.as_ref() {
            run.mailbox.set_bitrate_limit(None);
        }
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
                let mut tick_gamepad_reliable = None;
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
                        last_recovery_sent = None;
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
                if let Some(games) = &mut games_session {
                    let sequence = Sequence::new(next_control_sequence.saturating_add(1));
                    if let Some(message) = games.next(sequence) {
                        next_control_sequence = sequence.get();
                        if let Err(err) = send_control(
                            &mut session.control,
                            Envelope {
                                version,
                                session_id: session.session_id,
                                message,
                            },
                            self.config.handshake_timeout,
                            self.config.poll_interval,
                        ) {
                            eprintln!("snail-server: control closed sending VR games: {err}");
                            break SessionEndReason::ControlClosed;
                        }
                    }
                }
                if let Some(text_input) = &mut self.text_input {
                    text_input.poll();
                    if text_input_session {
                        let snap = text_input.handle().snapshot();
                        let should_send = match sent_text_input_revision {
                            None => snap.open,
                            Some(rev) => rev != snap.revision,
                        };
                        if should_send {
                            sent_text_input_revision = Some(snap.revision);
                            let sequence = Sequence::new(next_control_sequence.saturating_add(1));
                            next_control_sequence = sequence.get();
                            let message = Message::TextInputState(snail_protocol::TextInputState {
                                sequence,
                                session_id: snap.session_id,
                                flags: snap.wire_flags(),
                                text: &snap.text,
                            });
                            if let Err(err) = send_control(
                                &mut session.control,
                                Envelope {
                                    version,
                                    session_id: session.session_id,
                                    message,
                                },
                                self.config.handshake_timeout,
                                self.config.poll_interval,
                            ) {
                                eprintln!(
                                    "snail-server: control closed sending text input state: {err}"
                                );
                                break SessionEndReason::ControlClosed;
                            }
                        } else if sent_text_input_revision.is_none() {
                            sent_text_input_revision = Some(snap.revision);
                        }
                    }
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
                                Message::GameRequest(request) => {
                                    if let Some(games) = &mut games_session {
                                        games.request(request.action);
                                    } else {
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
                                    if accepted
                                        && select.source_id
                                            == crate::dashboard_overlay::STANDABLE_SOURCE_ID
                                    {
                                        crate::standable::launch_standable_ui_if_needed(
                                            self.dashboard.as_deref(),
                                        );
                                    }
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
                                Message::GamepadState(state) => {
                                    if gamepad_session {
                                        tick_gamepad_reliable = Some(state);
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
                                        match status.state {
                                            snail_protocol::DesktopLayerState::UnavailableFallback => {
                                                if let Some(desktop) = &self.desktop {
                                                    eprintln!(
                                                        "snail-server: desktop layer fallback to PC compositing (stream_id={})",
                                                        status.stream_id
                                                    );
                                                    desktop.disable_layer_for_session();
                                                }
                                            }
                                            snail_protocol::DesktopLayerState::Ready => {
                                                if let Some(desktop) = &self.desktop {
                                                    if desktop.restore_layer_for_session() {
                                                        eprintln!(
                                                            "snail-server: desktop layer restored to native stream (stream_id={})",
                                                            status.stream_id
                                                        );
                                                    }
                                                }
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
                                            if event.pressed {
                                                if let Some(dash) = &self.dashboard {
                                                    dash.set_keyboard_layout(layout);
                                                }
                                                if virtual_keyboard.open() {
                                                    crate::keyboard_layout::apply(layout);
                                                }
                                            }
                                        } else if (input_active || !event.pressed)
                                            && self
                                                .desktop
                                                .as_ref()
                                                .is_some_and(|d| d.is_standable_selected())
                                        {
                                            if let Some(dash) = &self.dashboard {
                                                dash.push_key_event(event.key, event.pressed);
                                            }
                                        } else if input_active || !event.pressed {
                                            if !event.pressed {
                                                if let Some(dash) = &self.dashboard {
                                                    dash.release_modifier(event.key);
                                                }
                                            }
                                            let _ = virtual_keyboard.key(event.key, event.pressed);
                                        }
                                    } else {
                                        invalid_control_frames =
                                            invalid_control_frames.saturating_add(1);
                                    }
                                }
                                Message::TextInputEvent(event) => {
                                    if text_input_session {
                                        if let Some(text_input) = &mut self.text_input {
                                            let _ = text_input.handle().send_event(
                                                snail_local_ipc::TextInputServerMessage {
                                                    session_id: event.session_id,
                                                    action: event.action,
                                                    text: event.text.to_owned(),
                                                },
                                            );
                                            text_input.poll();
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
                                    last_recovery_sent = None;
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
                                    // One on its way already answers it.
                                    if let (None, Some(desktop)) = (&slow_layer, &self.desktop) {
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
                                            if frame_recovery && request.last_good_frame.get() != 0
                                            {
                                                KEYFRAME_IN_FLIGHT_WINDOW
                                            } else {
                                                LIVE_IDR_IN_FLIGHT_WINDOW
                                            },
                                        ) || (request.last_good_frame.get() != 0
                                            && idr_already_in_flight(
                                                last_recovery_sent,
                                                request.last_good_frame,
                                                RECOVERY_IN_FLIGHT_WINDOW,
                                            ))
                                        {
                                            keyframe_requests_suppressed_in_flight =
                                                keyframe_requests_suppressed_in_flight
                                                    .saturating_add(1);
                                        } else if frame_recovery
                                            && request.last_good_frame.get() != 0
                                        {
                                            eprintln!(
                                                "LINK loss: last good frame {}, next {}",
                                                request.last_good_frame.get(),
                                                next_frame_id.get()
                                            );
                                            run.mailbox.request_recovery(request.last_good_frame);
                                        } else {
                                            eprintln!("LINK loss: no good frame, keyframe");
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
                if let Some(run) = live.as_ref().filter(|_| Instant::now() >= next_link_health) {
                    next_link_health = Instant::now() + Duration::from_secs(1);
                    let receiver = session.receiver.report(self.clock.now()?)?;
                    run.mailbox.set_link_health(crate::LinkHealth {
                        keyframes_sent: live_keyframes_sent,
                        recovery_frames_sent,
                        keyframe_requests: keyframe_requests_received,
                        keyframe_requests_held: keyframe_requests_suppressed_in_flight,
                        clock_uncertainty_ns: receiver
                            .mapping
                            .valid
                            .then_some(receiver.mapping.uncertainty_ns)
                            .flatten(),
                        clock_samples_slow: receiver.clock_outliers_rejected,
                        queue_ms: link_brake
                            .as_ref()
                            .map_or(0, |brake| (brake.queue_ns() / 1_000_000) as u32),
                        brake_bps: link_brake.as_ref().and_then(crate::LinkBrake::limit_bps),
                        loss_permille: fec_policy.loss_permille(),
                        audio_copies: audio_repeat
                            .as_ref()
                            .map_or(0, crate::audio_repeat::AudioRepeat::copies),
                    });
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
                    if let Err(err) = self.answer_body_command(&mut session, command) {
                        eprintln!("snail-server: control closed answering body command: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }
                if let Some(command) = tracking_command {
                    if let Err(err) = self.answer_tracking_command(&mut session, command) {
                        eprintln!("snail-server: control closed answering tracking command: {err}");
                        break SessionEndReason::ControlClosed;
                    }
                }

                let now = self.clock.now()?;
                session.receiver.tick(now)?;
                for _ in 0..MAX_DATAGRAMS_PER_TICK {
                    let outcome = match self.udp.try_receive_from(&mut receive_buffer) {
                        Ok(outcome) => outcome,
                        Err(err) if err.is_transient_udp() => break,
                        Err(err) => return Err(err.into()),
                    };
                    let ReceiveOutcome::Received { bytes, peer } = outcome else {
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
                                if let Some(live_run) = live.as_ref() {
                                    if let (Some(brake), Some(ctrl)) =
                                        (link_brake.as_mut(), &dynamic_ctrl)
                                    {
                                        let event = brake.observe(
                                            fb,
                                            ctrl.active_config().bitrate_bps,
                                            self.clock.now()?.as_nanos(),
                                        );
                                        live_run.mailbox.set_bitrate_limit(brake.limit_bps());
                                        match event {
                                            Some(crate::BrakeEvent::On {
                                                limit_bps,
                                                queue_ms,
                                            }) => println!(
                                                "LINK brake on: {:.1}Mbps ({queue_ms} ms of queue)",
                                                f64::from(limit_bps) / 1e6
                                            ),
                                            Some(crate::BrakeEvent::Off) => {
                                                println!("LINK brake off");
                                            }
                                            None => {}
                                        }
                                    }
                                    if let Some(ref fb_slot) = live_run.link_feedback {
                                        if let Ok(mut guard) = fb_slot.try_lock() {
                                            *guard = Some((fb, self.keep_for_nack));
                                        }
                                    }
                                }
                                if link_brake.as_ref().is_some_and(crate::LinkBrake::was_full) {
                                    fec_policy.skip(fb);
                                } else {
                                    fec_policy.observe(fb);
                                }
                                if let Some(repeat) = audio_repeat.as_mut() {
                                    repeat.observe(fec_policy.loss_permille(), Instant::now());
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
                                        lat.update_remote_present(
                                            quantiles_to_summary(tel.decoded_to_selected),
                                            quantiles_to_summary(tel.selected_to_display),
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
                    let route_to_dashboard = pointer_active
                        && self
                            .desktop
                            .as_ref()
                            .is_some_and(|desktop| desktop.is_standable_selected())
                        && self.dashboard.is_some();
                    if pointer_session {
                        let motion = session.receiver.take_pointer_motion();
                        let button = tick_pointer_button.take();
                        let scroll = tick_pointer_scroll.take();
                        if route_to_dashboard {
                            virtual_pointer.release_all();
                            if let Some(dash) = &self.dashboard {
                                if let Some(m) = motion {
                                    dash.push_pointer_motion(m.u, m.v);
                                }
                                if let Some(b) = button {
                                    dash.push_pointer_button(b.button, b.pressed);
                                }
                                if let Some(s) = scroll {
                                    dash.push_pointer_scroll(s.dx, s.dy);
                                }
                            }
                        } else {
                            apply_pointer_tick(
                                &mut virtual_pointer,
                                pointer_active,
                                motion,
                                button,
                                scroll,
                                self.desktop.as_deref(),
                            );
                        }
                    }
                    if (!pointer_active || route_to_dashboard) && keyboard_session {
                        virtual_keyboard.release_all();
                    }
                }
                if gamepad_session {
                    if let Some(state) = session.receiver.take_gamepad_state() {
                        virtual_gamepad.apply(state);
                    }
                    if let Some(state) = tick_gamepad_reliable.take() {
                        virtual_gamepad.apply(state);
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
                                    let full =
                                        link_brake.as_ref().is_some_and(crate::LinkBrake::was_full);
                                    let copy = audio_repeat.as_mut().and_then(|repeat| {
                                        repeat.after(&bytes[..len], full, Instant::now())
                                    });
                                    for datagram in
                                        std::iter::once(&bytes[..len]).chain(copy.as_deref())
                                    {
                                        let _ = self.udp.try_send_to(
                                            RealtimePacket {
                                                channel: Channel::Telemetry,
                                                session_id: session.session_id,
                                                sequence: next_downlink_audio_sequence.get(),
                                                frame_id: None,
                                                deadline: None,
                                                bytes: datagram,
                                            },
                                            peer,
                                            now,
                                        );
                                    }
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
                                crate::live_video::game_frame_policy(run.mailbox.late_frames())
                            } else {
                                snail_runtime::CalibrationPolicy::default().into()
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
                                        let sent_from = self.clock.now()?;
                                        let use_compact_fec = session
                                            .receiver
                                            .negotiated_features()
                                            .contains(CapabilityFlags::COMPACT_VIDEO_FEC);
                                        let parity_plan =
                                            parity.then(|| fec_policy.plan(reed_solomon));
                                        let outcome = if use_compact_fec {
                                            self.send_live_frame_compact(
                                                peer,
                                                session.session_id,
                                                active_stream_id,
                                                &frame,
                                                next_video_sequence,
                                                deadline,
                                                parity_plan,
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
                                        if let Some(brake) = link_brake.as_mut() {
                                            let packets = outcome
                                                .next_sequence
                                                .get()
                                                .wrapping_sub(next_video_sequence.get());
                                            brake.sent(
                                                active_stream_id.get(),
                                                u64::from(packets),
                                                frame.bytes.len(),
                                                sent_from.as_nanos(),
                                            );
                                        }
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
                                                live_keyframes_sent += 1;
                                                last_idr_sent =
                                                    Some((frame.metadata.frame_id, Instant::now()));
                                            }
                                            if frame.metadata.flags.contains(FrameFlags::RECOVERY) {
                                                recovery_frames_sent += 1;
                                                last_recovery_sent =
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
                        if let Some(mut slow) = slow_layer.take() {
                            let id = slow.stream_id();
                            let peer = session.receiver.realtime_peer().filter(|_| {
                                desktop.layer().is_some_and(|layer| layer.stream_id == id)
                            });
                            if let Some(peer) = peer {
                                let sent =
                                    self.send_slow_frame(peer, session.session_id, &mut slow)?;
                                if !sent {
                                    desktop.layer_frames().request_idr();
                                } else if slow.is_done() {
                                    layer_frames_sent = layer_frames_sent.saturating_add(1);
                                } else {
                                    slow_layer = Some(slow);
                                }
                            }
                        } else if let Some(frame) = desktop.layer_frames().take() {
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
                                let parity_plan = parity.then(|| fec_policy.plan(reed_solomon));
                                let stream_id = frame.stream_id;
                                let slow = run.mailbox.is_limited()
                                    && frame.metadata.flags.contains(FrameFlags::KEYFRAME);
                                let mut held = slow.then(Vec::new);
                                let outcome = self.send_compact_frame(
                                    peer,
                                    session.session_id,
                                    stream_id,
                                    &frame.metadata,
                                    &frame.bytes,
                                    next_layer_sequence,
                                    deadline,
                                    parity_plan,
                                    false,
                                    &|| {
                                        desktop
                                            .layer()
                                            .is_some_and(|layer| layer.stream_id == stream_id)
                                    },
                                    held.as_mut(),
                                )?;
                                next_layer_sequence = outcome.next_sequence;
                                if let Some(packets) = held {
                                    slow_layer = Some(crate::desktop_layer::SlowFrame::new(
                                        stream_id,
                                        frame.metadata.frame_id,
                                        packets,
                                        desktop.layer_frames().clone(),
                                        Instant::now(),
                                    ));
                                } else if outcome.abandoned + outcome.expired + outcome.revoked > 0
                                {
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
                        } else if field.config_revision != active_config_revision
                            || !field_fits_session(&field, version, features)
                        {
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
                // Enforce immediate disconnect if the operator runs `pairings forget`/`reset`.
                if let (Some(client_id), Some(gate)) = (session.client_id, self.pairing.as_ref()) {
                    if last_revocation_check.elapsed() >= Duration::from_secs(1) {
                        last_revocation_check = Instant::now();
                        if !gate.is_client_still_paired(&client_id) {
                            eprintln!(
                                "snail-server: paired headset was revoked; disconnecting active session"
                            );
                            let _ = send_disconnect_with_reason(
                                &mut session.control,
                                version,
                                session.session_id,
                                DisconnectReason::Requested,
                            );
                            break SessionEndReason::ControlClosed;
                        }
                    }
                }
                // Poll listener nonblockingly only once the active peer has gone
                // silent (zombie session) so a reconnecting headset replaces it
                // quickly without exposing the listener while a healthy session runs.
                if last_valid_peer_activity.elapsed() >= Duration::from_millis(1_000)
                    && last_listener_poll.elapsed() >= Duration::from_millis(25)
                {
                    last_listener_poll = Instant::now();
                    let _ = self.accept_pending(pending, pending_capacity, server_report);
                    let dyn_ctrl = live.as_ref().and_then(|run| run.controller.clone());
                    if let Ok(Some(new_session)) =
                        self.advance_pending(pending, dyn_ctrl.as_deref(), server_report)
                    {
                        let same_paired_client = session.client_id.is_some()
                            && new_session.client_id == session.client_id;
                        let stale_unpaired = session.client_id.is_none()
                            && last_valid_peer_activity.elapsed() >= Duration::from_millis(1_500);
                        if same_paired_client || stale_unpaired {
                            eprintln!(
                                "snail-server: preempting stale session for reconnecting headset"
                            );
                            *preempting_session = Some(new_session);
                            break SessionEndReason::ControlClosed;
                        }
                        let mut rejected = new_session;
                        let _ = send_disconnect_with_reason(
                            &mut rejected.control,
                            rejected.receiver.version(),
                            rejected.session_id,
                            DisconnectReason::Requested,
                        );
                    }
                }
                if last_valid_peer_activity.elapsed() >= self.config.peer_timeout {
                    let _ = send_stream_stop_once(
                        &mut session.control,
                        version,
                        session.session_id,
                        active_stream_id,
                        &mut next_control_sequence,
                        &mut stop_sent,
                        Duration::from_millis(25),
                        Duration::from_millis(1),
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

        // Backstop: peer disconnect before frame budget still tries to flush
        // a StreamStop so Quest releases video leases before session shutdown,
        // bounded to 50ms and skipped when the peer socket is already dead.
        if stream_ready
            && !stop_sent
            && !matches!(
                end_reason,
                SessionEndReason::ControlClosed
                    | SessionEndReason::PeerTimedOut
                    | SessionEndReason::WiredLinkLost
            )
        {
            let _ = send_stream_stop_once(
                &mut session.control,
                version,
                session.session_id,
                active_stream_id,
                &mut next_control_sequence,
                &mut stop_sent,
                Duration::from_millis(50),
                Duration::from_millis(1),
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
            let outcome = match self.udp.try_send_to(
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
            ) {
                Ok(outcome) => outcome,
                Err(err) if err.is_transient_udp() => SendOutcome::WouldBlock,
                Err(err) => return Err(err.into()),
            };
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
        let ten_bit_ok = [snail_protocol::CodecId::HEVC, snail_protocol::CodecId::AV1]
            .into_iter()
            .any(|codec| snail_protocol::ten_bit_negotiated_for_codec(version, features, codec));
        let space_drag_ok = snail_protocol::capability_negotiated(
            version,
            features,
            CapabilityFlags::SPACE_DRAG_V1,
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
                    || !ten_bit_ok
                    || !space_drag_ok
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
                            d.id.get() != crate::control::SettingKey::PhaseSync as u16
                                && (ssw_ok || !crate::control::is_ssw_setting(d.id))
                                && (audio_ok || !crate::control::is_audio_setting(d.id))
                                && (mic_ok || !crate::control::is_mic_setting(d.id))
                                && (layer_ok || !crate::control::is_desktop_layer_setting(d.id))
                                && (body_ok || !crate::control::is_body_setting(d.id))
                                && (tracking_ok || !crate::control::is_tracking_setting(d.id))
                                && (meta_body_ok || !crate::control::is_meta_body_setting(d.id))
                                && (hand_tracking_ok
                                    || !crate::control::is_hand_tracking_setting(d.id))
                                && (foveation_ok || !crate::control::is_foveation_setting(d.id))
                                && (ten_bit_ok || !crate::control::is_ten_bit_setting(d.id))
                                && (space_drag_ok || !crate::control::is_space_drag_setting(d.id))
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
            match self.udp.try_send_to(packet, peer, self.clock.now()?) {
                Ok(SendOutcome::Sent { .. }) => return Ok(LiveDatagramOutcome::Sent { retries }),
                Ok(SendOutcome::WouldBlock) => {
                    if (self.wired_session && self.udp.wired_failed())
                        || wait_started.elapsed() >= block_budget
                    {
                        return Ok(LiveDatagramOutcome::TimedOut { retries });
                    }
                    retries += 1;
                    std::thread::sleep(LIVE_SEND_BLOCK_BACKOFF);
                }
                Ok(SendOutcome::DroppedExpired) => {
                    return Ok(LiveDatagramOutcome::Expired { retries });
                }
                Err(err) if err.is_transient_udp() => {
                    return Ok(LiveDatagramOutcome::TimedOut { retries });
                }
                Err(err) => return Err(err.into()),
            }
        }
    }

    /// Sends the packets of `slow` whose time has come. False if one failed.
    fn send_slow_frame(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        slow: &mut crate::desktop_layer::SlowFrame,
    ) -> Result<bool, ServerError> {
        let frame_id = slow.frame_id();
        while let Some((sequence, datagram)) = slow.due(Instant::now()) {
            let now = self.clock.now()?;
            let deadline = TimestampNs::new(
                now.domain(),
                now.as_nanos().saturating_add(LAYER_SEND_DEADLINE_NS),
            );
            let outcome =
                self.send_live_datagram(peer, session_id, frame_id, sequence, deadline, datagram)?;
            if !matches!(outcome, LiveDatagramOutcome::Sent { .. }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Sends the asked-for shards again, unchanged, if the frame is still held.
    fn resend_for_nack(
        &mut self,
        peer: SocketAddr,
        session_id: SessionId,
        nack: &NackRequest,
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
            .then(|| {
                BurstPacer::new(
                    usize::from(count),
                    remaining_ns,
                    deadline,
                    frame.metadata.flags.contains(FrameFlags::KEYFRAME),
                )
            })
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
        parity_plan: Option<ParityPlan>,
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
            parity_plan,
            self.keep_for_nack,
            &|| mailbox.can_send(frame),
            None,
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
        parity_plan: Option<ParityPlan>,
        keep_for_nack: bool,
        can_send: &dyn Fn() -> bool,
        // Takes the datagrams instead of the network.
        mut held: Option<&mut crate::desktop_layer::HeldPackets>,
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
        let (parity_shards, blocks) = parity_plan.map_or((0, None), |plan| {
            plan.for_frame(data_shards, max_parity_for_frame)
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
        let mut pacer = (!self.wired_session && held.is_none())
            .then(|| {
                BurstPacer::new(
                    usize::from(total_packets_u16),
                    remaining_ns,
                    deadline,
                    metadata.flags.contains(FrameFlags::KEYFRAME),
                )
            })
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

        // Send all data shards first while accumulating their parity
        // (`fec_rs`, or XOR for older peers), then send it. Separating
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
            if let Some(blocks) = blocks {
                fec_rs::add_to_parity(
                    &mut parity_bufs,
                    shard_bytes,
                    (blocks, parity_shards),
                    shard_idx,
                    &shard_buf[..slice_len],
                );
            } else if parity_shards > 0 {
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
            let outcome = if let Some(held) = held.as_deref_mut() {
                held.push((seq, datagram[..encoded_len].to_vec()));
                LiveDatagramOutcome::Sent { retries: 0 }
            } else {
                self.send_live_datagram(
                    peer,
                    session_id,
                    metadata.frame_id,
                    seq,
                    deadline,
                    &datagram[..encoded_len],
                )?
            };
            match outcome {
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
            let outcome = if let Some(held) = held.as_deref_mut() {
                held.push((parity_seq, datagram[..parity_encoded_len].to_vec()));
                LiveDatagramOutcome::Sent { retries: 0 }
            } else {
                self.send_live_datagram(
                    peer,
                    session_id,
                    metadata.frame_id,
                    parity_seq,
                    deadline,
                    &datagram[..parity_encoded_len],
                )?
            };
            match outcome {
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
            match self.udp.try_receive_from(&mut receive_buffer) {
                Ok(ReceiveOutcome::Received { .. }) => {
                    self.udp.record_invalid();
                    report.datagrams_without_active_session =
                        report.datagrams_without_active_session.saturating_add(1);
                }
                Ok(ReceiveOutcome::WouldBlock) => break,
                Err(err) if err.is_transient_udp() => break,
                Err(err) => return Err(err.into()),
            }
        }
        Ok(())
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

/// Whether this headset understands `field`: one with depth or hands may have
/// been estimated for the session before.
fn field_fits_session(
    field: &crate::ssw_send::LiveMotionField,
    version: snail_protocol::ProtocolVersion,
    features: CapabilityFlags,
) -> bool {
    use snail_protocol::MotionFieldFlags;
    [
        (MotionFieldFlags::HAS_DEPTH, CapabilityFlags::SSW_DEPTH_V1),
        (MotionFieldFlags::HAS_HANDS, CapabilityFlags::SSW_HANDS_V1),
        (MotionFieldFlags::HAS_PANELS, CapabilityFlags::SSW_PANELS_V1),
    ]
    .into_iter()
    .all(|(flag, needed)| {
        !field.flags.contains(flag)
            || snail_protocol::capability_negotiated(version, features, needed)
    })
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
    match udp.try_send_to(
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
    ) {
        Ok(outcome) => Ok(outcome),
        Err(err) if err.is_transient_udp() => Ok(SendOutcome::WouldBlock),
        Err(err) => Err(err.into()),
    }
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
