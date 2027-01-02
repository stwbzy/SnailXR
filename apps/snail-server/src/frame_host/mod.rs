//! Canal B (`FrameIpc`) host service, `ZeroCopyVideoSession` bridge, and live resolution controller.

mod budget;
mod policy;
pub use budget::FrameBudgetStats;
use budget::{FrameBudget, StreamRate};
#[cfg(test)]
use policy::parse_ten_bit_env;
use policy::{pixel_format_for_depth, session_video_codec, vaapi_codec_for, video_codec_for};
pub use policy::{resolve_codec_for_caps, ten_bit_requested_from_env};

use std::collections::VecDeque;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::fd::OwnedFd;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_codec::{AccessUnitDependency, VideoCodec};
use snail_core::{
    ControllerPoseSample, FoveationParams, FrameId, Pose, SessionId, StreamConfiguration,
    TimestampNs, TrackingSnapshot,
};
use snail_gpu::{
    CompositorRenderParams, EncodedAccessUnit, GpuDevice, GpuMotionEstimator, HeadPose,
    ImportedDmaBufImage, OverlayRenderQuad, PixelFormat, ResampleQuality, SamplingStats,
    ZeroCopyVideoSession,
};
use snail_local_ipc::{
    CompositorVisualsMsg, FrameClientMessage, FrameIpcListener, FrameIpcServerConn, JitterMode,
    LatestPoseInputSlot, OverlayLayerMsg, PoseUpdate, ServerFrameFeedbackMsg, ServerOpticsMsg,
    ServerPacingMsg, SlotSnapshot, SubmitEyeMsg, SystemMonotonicClock, TouchPlusControllerState,
    MAX_COMPOSITOR_OVERLAY_SLOTS, MAX_PACE_DIVISOR, MAX_RAW_UPLOAD_BYTES,
    OVERLAY_TRANSFORM_ABSOLUTE_SEATED, OVERLAY_TRANSFORM_HEAD_RELATIVE,
    OVERLAY_TRANSFORM_LEFT_CONTROLLER, OVERLAY_TRANSFORM_RIGHT_CONTROLLER,
};
use snail_protocol::{
    ten_bit_negotiated_for_codec, CapabilityFlags, CodecId, CodecSet, ColorDepth, FrameFlags,
    FrameMetadata, ProtocolVersion, Sequence, StreamContent, StreamId, StreamProtocolConfiguration,
    StreamReady, StreamStart, VideoFeedback, ViewLayout,
};
use snail_runtime::{
    DynamicRenderTargetSink, NoopRenderTargetSink, RenderTargetGeometry, RenderTimingFeedback,
    RuntimeTracking,
};
use snail_sleep::FpsCap;
use snail_ssw::{DepthConfig, EstimatorConfig, EyeIntrinsics, Quat, Scan};
use snail_telemetry::{DrsTelemetry, DrsTelemetrySnapshot, E2eLatencyHooks, E2eLatencySnapshot};
use snail_timing::{
    AutoDrsConfig, AutoDrsController, DrsAction, DrsBudgetSample, RenderScaleMille, SamplingFilter,
    SamplingRecommendation, WindowClassification,
};

use crate::control::CodecPreference;
use crate::dashboard_overlay::DashboardOverlayHub;
use crate::desktop::{
    CaptureTargets, DesktopCapture, DesktopFrame, DesktopLink, DesktopOverlayState,
};
use crate::desktop_layer::{layer_stream_size, AsyncLayerOpener, LayerEncoder, LayerOpenSpec};
use crate::hsaa_record::{HsaaRecordFrame, HsaaRecordRequest, HsaaRecorder};
use crate::live_video::{
    admit_with_expected_codec, game_frame_policy, live_pcvr_policy, pre_encode_admit,
    AdmissionError, AdmissionPolicy,
};
use crate::socket_guard::validate_private_socket_parent;
use crate::ssw_hands::{HandInput, HandWorker};
use crate::ssw_record::{SswRecordFrame, SswRecordOptics, SswRecordRequest, SswRecorder};
use crate::ssw_send::{FieldJob, LiveMotionField, SeenDepth, SswChain, SswFrame, SswSendStats};
use crate::{LiveEncodedFrame, LiveVideoMailbox};

const FEEDBACK_FLUSH_TIMEOUT: Duration = Duration::from_millis(50);
const OPTICS_FLUSH_TIMEOUT: Duration = Duration::from_millis(5);
const OPTICS_SEND_RETRY_COOLDOWN: Duration = Duration::from_millis(250);
const MAX_DRAIN_MESSAGES_PER_TICK: usize = 64;
const FRAME_ERROR_LOG_INTERVAL: Duration = Duration::from_secs(5);

/// Rate-limited log for failures that can repeat on every frame. A silent one
/// leaves the headset grey with nothing in the terminal to explain it.
#[derive(Default)]
struct FrameErrorLog {
    last_line_at: Option<Instant>,
    unlogged: u64,
}

impl FrameErrorLog {
    /// The line to print for this failure, or `None` to only count it.
    fn line(&mut self, now: Instant, what: &str, error: &dyn std::fmt::Display) -> Option<String> {
        if self
            .last_line_at
            .is_some_and(|at| now.duration_since(at) < FRAME_ERROR_LOG_INTERVAL)
        {
            self.unlogged = self.unlogged.saturating_add(1);
            return None;
        }
        self.last_line_at = Some(now);
        let unlogged = std::mem::take(&mut self.unlogged);
        Some(if unlogged == 0 {
            format!("snail-server: {what} failed: {error}")
        } else {
            format!("snail-server: {what} failed: {error} ({unlogged} more since the last line)")
        })
    }

    fn report(&mut self, what: &str, error: &dyn std::fmt::Display) {
        if let Some(line) = self.line(Instant::now(), what, error) {
            eprintln!("{line}");
        }
    }
}

type PendingEye = (SubmitEyeMsg, Option<OwnedFd>);
type ReadyEyePair = (PendingEye, PendingEye);

#[derive(Default)]
struct DrainedIpcBatch {
    progressed: bool,
    disconnected: bool,
    submitted_eyes: u64,
    stale_pairs_dropped: u64,
    released_stale_image_ids: Vec<u64>,
    latest_pair: Option<ReadyEyePair>,
}

/// Drains queued Canal B messages in nonblocking order (`FX-3`), applying every
/// non-eye control/registration/overlay message immediately while keeping only
/// the newest complete `(L, R)` eye pair for composition and encoding.
fn drain_frame_ipc_messages<F>(
    conn: &FrameIpcServerConn,
    pending_left: &mut Option<PendingEye>,
    pending_right: &mut Option<PendingEye>,
    mut on_control: F,
) -> DrainedIpcBatch
where
    F: FnMut(FrameClientMessage),
{
    let mut batch = DrainedIpcBatch::default();
    for _ in 0..MAX_DRAIN_MESSAGES_PER_TICK {
        match conn.recv_message(true) {
            Ok(Some(FrameClientMessage::SubmitEye {
                msg,
                acquire_sync_fd,
            })) => {
                batch.progressed = true;
                batch.submitted_eyes = batch.submitted_eyes.saturating_add(1);
                if msg.eye == 0 {
                    *pending_left = Some((msg, acquire_sync_fd));
                } else {
                    *pending_right = Some((msg, acquire_sync_fd));
                }
                if pending_left.is_some() && pending_right.is_some() {
                    if let (Some(left), Some(right)) = (pending_left.take(), pending_right.take()) {
                        let pair = (left, right);
                        if let Some((_, (old_r, _))) = batch.latest_pair.replace(pair) {
                            batch.stale_pairs_dropped = batch.stale_pairs_dropped.saturating_add(1);
                            batch.released_stale_image_ids.push(old_r.image_id);
                        }
                    }
                }
            }
            Ok(Some(FrameClientMessage::UnregisterImage(msg))) => {
                batch.progressed = true;
                if pending_left
                    .as_ref()
                    .is_some_and(|(eye, _)| eye.image_id == msg.image_id)
                {
                    *pending_left = None;
                }
                if pending_right
                    .as_ref()
                    .is_some_and(|(eye, _)| eye.image_id == msg.image_id)
                {
                    *pending_right = None;
                }
                if batch.latest_pair.as_ref().is_some_and(|((l, _), (r, _))| {
                    l.image_id == msg.image_id || r.image_id == msg.image_id
                }) {
                    if let Some((_, (old_r, _))) = batch.latest_pair.take() {
                        batch.stale_pairs_dropped = batch.stale_pairs_dropped.saturating_add(1);
                        batch.released_stale_image_ids.push(old_r.image_id);
                    }
                }
                on_control(FrameClientMessage::UnregisterImage(msg));
            }
            Ok(Some(other)) => {
                batch.progressed = true;
                on_control(other);
            }
            Ok(None) => {
                batch.disconnected = true;
                *pending_left = None;
                *pending_right = None;
                batch.latest_pair = None;
                break;
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => {
                batch.disconnected = true;
                *pending_left = None;
                *pending_right = None;
                batch.latest_pair = None;
                break;
            }
        }
    }
    batch
}

/// Immutable stream geometry & codec parameters for one revision within an active `SessionId`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DynamicStreamConfig {
    pub stream_id: StreamId,
    pub config_revision: u32,
    pub eye_width: u32,
    pub eye_height: u32,
    pub refresh_millihz: u32,
    pub bitrate_bps: u32,
    pub codec: CodecId,
    /// Immersive (stereo) or desktop (mono) frames. A desktop stream keeps
    /// the frame `2 * eye_width` wide: the encoder pipeline sees the desktop
    /// as two halves.
    pub content: StreamContent,
    /// Foveated encoding of this revision (`v0.20`, setting 44); `None` is a
    /// linear image and the only value for desktop content.
    pub foveation: Option<FoveationParams>,
    /// Coded color bit depth of this revision (`v0.25`, setting 55).
    /// Never `Bit10` for AVC/H.264.
    pub color_depth: ColorDepth,
}

impl DynamicStreamConfig {
    /// Size of each eye in the encoded frame. `eye_width` and `eye_height` stay
    /// those of the linear image, which the game's size follows.
    pub fn coded_eye(&self) -> (u32, u32) {
        let eye = (self.eye_width, self.eye_height);
        self.foveation
            .map_or(eye, |f| snail_core::foveated_canvas(eye, f.edge_ratio))
    }

    /// Converts eye dimensions to SBS (immersive) or mono (desktop) wire
    /// [`StreamProtocolConfiguration`].
    pub fn protocol_configuration(&self) -> Result<StreamProtocolConfiguration, String> {
        let _ = video_codec_for(self.codec)?;
        let (eye_width, eye_height) = self.coded_eye();
        let sbs_width = eye_width
            .checked_mul(2)
            .ok_or_else(|| "SBS stream width overflow".to_string())?;
        let stream = StreamConfiguration::new(
            sbs_width,
            eye_height,
            self.refresh_millihz,
            u64::from(self.bitrate_bps),
        )
        .map_err(|e| format!("invalid stream configuration: {e:?}"))?;
        Ok(StreamProtocolConfiguration {
            stream,
            codec: self.codec,
            view_layout: match self.content {
                StreamContent::Immersive => ViewLayout::StereoSideBySide,
                StreamContent::Desktop { .. } => ViewLayout::Mono,
            },
        })
    }

    pub fn fps_num(&self) -> u32 {
        (self.refresh_millihz / 1_000).max(30)
    }

    /// Builds Canal B feedback targeting `snail-vrclient`.
    pub fn to_feedback(
        &self,
        released_image_id: u64,
        dropped_late_frames: u64,
    ) -> ServerFrameFeedbackMsg {
        ServerFrameFeedbackMsg {
            config_revision: self.config_revision,
            recommended_eye_width: self.eye_width,
            recommended_eye_height: self.eye_height,
            active_refresh_millihz: self.refresh_millihz,
            released_image_id,
            dropped_late_frames,
            sharpness_mille: 0,
            mip_lod_bias_mille: 0,
            pace_divisor: 1,
            jitter_mode: JitterMode::Off,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct RenderTargetOverride {
    recommended_eye_width: u32,
    recommended_eye_height: u32,
    sharpness_mille: u16,
    mip_lod_bias_mille: i16,
}

#[derive(Debug)]
struct ControllerState {
    session_id: SessionId,
    active: DynamicStreamConfig,
    /// Server-configured refresh ceiling before per-headset clamping (`FX-4`).
    configured_refresh_millihz: u32,
    /// Negotiated ceiling advertised by the connected headset (`FX-4`).
    headset_refresh_ceiling_millihz: Option<u32>,
    /// Immersive bitrate asked for, before clamping to the headset.
    configured_bitrate_bps: u32,
    /// Highest bitrate the connected headset advertises. It refuses a
    /// `StreamStart` above it.
    headset_bitrate_ceiling_bps: Option<u32>,
    /// Live headset optical parameters (`OPTICS_V1`), paired with a monotonic revision.
    headset_optics: Option<(u64, snail_core::HeadsetOptics)>,
    /// Setting 48, applied only while `foveation_peer`.
    foveation_percent: u8,
    /// The connected headset negotiated `FOVEATED_ENCODING_V1`.
    foveation_peer: bool,
    supported_codecs: CodecSet,
    /// Hardware codecs that support 10-bit P010 zero-copy encoding on this GPU.
    hardware_10bit_codecs: CodecSet,
    /// Setting 55: 10-bit video is wanted.
    ten_bit_requested: bool,
    /// Codecs for which the active session negotiated 10-bit decode (`v0.25`).
    session_ten_bit_codecs: CodecSet,
    headset_codecs: Option<CodecSet>,
    codec_preference: CodecPreference,
    render_override: RenderTargetOverride,
    jitter_mode: JitterMode,
    confirmed: Option<(StreamId, u32)>,
    pending_start: Option<DynamicStreamConfig>,
    unsent_start: Option<(DynamicStreamConfig, FrameId)>,
    next_stream_id_raw: u32,
}

fn negotiated_bitrate(state: &ControllerState, headset_max_bitrate_bps: u64) -> u32 {
    let ceiling = u32::try_from(headset_max_bitrate_bps).unwrap_or(u32::MAX);
    // The desktop stream has its own bitrate, already far below any headset.
    let wanted = match state.active.content {
        StreamContent::Immersive => state.configured_bitrate_bps,
        StreamContent::Desktop { .. } => state.active.bitrate_bps,
    };
    wanted.min(ceiling)
}

impl ControllerState {
    /// Warp of a revision showing `content`, from the live headset optics.
    fn foveation_for(&self, content: StreamContent) -> Option<FoveationParams> {
        if !self.foveation_peer || content != StreamContent::Immersive {
            return None;
        }
        let optics = self.headset_optics.map(|(_, o)| o).unwrap_or_default();
        FoveationParams::from_optics(self.foveation_percent, &optics)
    }

    /// `config` with the warp asked for now.
    fn warped(&self, config: DynamicStreamConfig) -> DynamicStreamConfig {
        DynamicStreamConfig {
            foveation: self.foveation_for(config.content),
            ..config
        }
    }

    /// Resolves the coded color depth for `codec`: 10-bit only when explicitly
    /// requested (setting 55), allowed by `codec` (HEVC/AV1, never AVC),
    /// supported by the PC GPU encoder, and negotiated with the connected headset.
    fn color_depth_for(&self, codec: CodecId) -> ColorDepth {
        if self.ten_bit_requested
            && ColorDepth::Bit10.valid_for_codec(codec)
            && self.hardware_10bit_codecs.contains(codec)
            && self.session_ten_bit_codecs.contains(codec)
        {
            ColorDepth::Bit10
        } else {
            ColorDepth::Bit8
        }
    }
}

/// Coordinates Level 1 (Quest `StreamStart`/`StreamReady`) & Level 2 (`ServerFrameFeedbackMsg`)
/// resolution transitions inside a single live `SessionId` without tearing down tracking.
pub struct DynamicStreamController {
    inner: Mutex<ControllerState>,
    confirmed_notify: Condvar,
    /// SSW game pacing sent with every feedback (`1` full rate, `2`
    /// `locked_half`; plan PR-9).
    pace_divisor: AtomicU8,
    /// Frame cap of VR games while the headset sleeps; 0 is none.
    vr_fps_cap: AtomicU16,
}

impl DynamicStreamController {
    /// Creates a controller starting at `(StreamId(1), config_revision = 1)` waiting for Quest `StreamReady`.
    pub fn new(
        session_id: SessionId,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
    ) -> Result<Arc<Self>, String> {
        Self::create(
            session_id,
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            CodecId::AVC,
            CodecSet::EMPTY.with(CodecId::AVC),
            false,
        )
    }

    /// Creates a controller with an explicit initial codec preference and supported codec set.
    pub fn new_with_codec(
        session_id: SessionId,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecId,
        supported_codecs: CodecSet,
    ) -> Result<Arc<Self>, String> {
        Self::create(
            session_id,
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            codec,
            supported_codecs,
            false,
        )
    }

    /// Creates a pre-confirmed controller for local/standalone loops without Quest TCP control.
    pub fn new_preconfirmed(
        session_id: SessionId,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
    ) -> Result<Arc<Self>, String> {
        Self::create(
            session_id,
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            CodecId::AVC,
            CodecSet::EMPTY.with(CodecId::AVC),
            true,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn create(
        session_id: SessionId,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecId,
        supported_codecs: CodecSet,
        preconfirmed: bool,
    ) -> Result<Arc<Self>, String> {
        if !supported_codecs.contains(codec) {
            return Err(format!(
                "initial codec {codec:?} missing from supported_codecs"
            ));
        }
        let stream_id = StreamId::new(1).ok_or_else(|| "invalid initial StreamId".to_string())?;
        let active = DynamicStreamConfig {
            stream_id,
            config_revision: 1,
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            codec,
            content: StreamContent::Immersive,
            foveation: None,
            color_depth: ColorDepth::Bit8,
        };
        let _ = active.protocol_configuration()?;
        Ok(Arc::new(Self {
            inner: Mutex::new(ControllerState {
                session_id,
                active,
                configured_refresh_millihz: refresh_millihz,
                headset_refresh_ceiling_millihz: None,
                configured_bitrate_bps: bitrate_bps,
                headset_bitrate_ceiling_bps: None,
                headset_optics: None,
                foveation_percent: 0,
                foveation_peer: false,
                supported_codecs,
                hardware_10bit_codecs: CodecSet::EMPTY,
                ten_bit_requested: false,
                session_ten_bit_codecs: CodecSet::EMPTY,
                headset_codecs: None,
                codec_preference: CodecPreference::Auto,
                render_override: RenderTargetOverride {
                    recommended_eye_width: eye_width,
                    recommended_eye_height: eye_height,
                    sharpness_mille: 0,
                    mip_lod_bias_mille: 0,
                },
                jitter_mode: JitterMode::Off,
                confirmed: preconfirmed.then_some((stream_id, 1)),
                pending_start: (!preconfirmed).then_some(active),
                unsent_start: (!preconfirmed).then_some((active, FrameId::new(1))),
                next_stream_id_raw: 2,
            }),
            confirmed_notify: Condvar::new(),
            pace_divisor: AtomicU8::new(1),
            vr_fps_cap: AtomicU16::new(0),
        }))
    }

    /// SSW pacing for `snail-vrclient` (1 or 2), sent with the next feedback.
    pub fn set_pace_divisor(&self, divisor: u8) {
        self.pace_divisor
            .store(divisor.clamp(1, 2), Ordering::Release);
    }

    /// Frame cap of VR games (sleep mode), sent with the next feedback. The
    /// desktop is not paced by it: it has no `WaitGetPoses`.
    fn vr_fps_capped(&self) -> bool {
        self.vr_fps_cap.load(Ordering::Acquire) != 0
    }

    pub fn set_vr_fps_cap(&self, fps: Option<u16>) {
        self.vr_fps_cap.store(fps.unwrap_or(0), Ordering::Release);
    }

    /// Display refreshes per game frame at `refresh_millihz`: what SSW asks
    /// for, or the cap when it is slower.
    fn paced_at(&self, refresh_millihz: u32) -> u8 {
        let refresh_hz = u16::try_from(refresh_millihz.div_ceil(1_000)).unwrap_or(u16::MAX);
        let cap = FpsCap::new(self.vr_fps_cap.load(Ordering::Acquire))
            .map_or(1, |cap| cap.display_divisor(refresh_hz));
        u8::try_from(cap)
            .unwrap_or(MAX_PACE_DIVISOR)
            .min(MAX_PACE_DIVISOR)
            .max(self.pace_divisor.load(Ordering::Acquire))
    }

    pub fn supported_codecs(&self) -> CodecSet {
        self.inner.lock().expect("controller lock").supported_codecs
    }

    pub fn set_headset_codecs(&self, codecs: Option<CodecSet>) {
        self.inner.lock().expect("controller lock").headset_codecs = codecs;
    }

    pub fn headset_codecs(&self) -> Option<CodecSet> {
        self.inner.lock().expect("controller lock").headset_codecs
    }

    pub fn clear_headset_session(&self) {
        let mut guard = self.inner.lock().expect("controller lock");
        guard.headset_codecs = None;
        guard.headset_refresh_ceiling_millihz = None;
        guard.headset_bitrate_ceiling_bps = None;
        guard.foveation_peer = false;
        guard.active.foveation = None;
    }

    pub fn set_codec_preference(&self, pref: CodecPreference) {
        self.inner.lock().expect("controller lock").codec_preference = pref;
    }

    pub fn codec_preference(&self) -> CodecPreference {
        self.inner.lock().expect("controller lock").codec_preference
    }

    pub fn resolve_codec_preference(&self, pref: CodecPreference) -> Result<CodecId, String> {
        let guard = self.inner.lock().expect("controller lock");
        resolve_codec_for_caps(pref, guard.supported_codecs, guard.headset_codecs)
    }

    pub fn set_active_codec(&self, codec: CodecId) -> Result<(), String> {
        let _ = video_codec_for(codec)?;
        let mut guard = self.inner.lock().expect("controller lock");
        if !guard.supported_codecs.contains(codec) {
            return Err(format!("codec {codec:?} not in supported_codecs"));
        }
        guard.active.codec = codec;
        if let Some(pending) = guard.pending_start.as_mut() {
            pending.codec = codec;
        }
        if let Some((unsent, _)) = guard.unsent_start.as_mut() {
            unsent.codec = codec;
        }
        Ok(())
    }

    /// The configuration [`Self::set_active_codec`],
    /// [`Self::negotiate_bitrate_bps`] and
    /// [`Self::negotiate_refresh_millihz`] would leave for this headset,
    /// without changing anything: used before pairing has authenticated it.
    pub fn preview_for_headset(
        &self,
        codec: CodecId,
        headset_max_millihz: u32,
        headset_max_bitrate_bps: u64,
    ) -> Result<DynamicStreamConfig, String> {
        let _ = video_codec_for(codec)?;
        let guard = self.inner.lock().expect("controller lock");
        if !guard.supported_codecs.contains(codec) {
            return Err(format!("codec {codec:?} not in supported_codecs"));
        }
        let mut preview = guard.active;
        preview.codec = codec;
        if headset_max_bitrate_bps != 0 {
            preview.bitrate_bps = negotiated_bitrate(&guard, headset_max_bitrate_bps);
        }
        if headset_max_millihz != 0 {
            let mut candidate = preview;
            candidate.refresh_millihz = guard
                .configured_refresh_millihz
                .min(headset_max_millihz.clamp(30_000, 144_000));
            if candidate.protocol_configuration().is_ok() {
                preview = candidate;
            }
        }
        Ok(preview)
    }

    /// Clamps the stream bitrate to the headset's advertised maximum,
    /// restoring up to the configured one for a headset that allows more.
    pub fn negotiate_bitrate_bps(&self, headset_max_bitrate_bps: u64) -> Option<u32> {
        if headset_max_bitrate_bps == 0 {
            return None;
        }
        let mut guard = self.inner.lock().expect("controller lock");
        let target = negotiated_bitrate(&guard, headset_max_bitrate_bps);
        guard.headset_bitrate_ceiling_bps =
            Some(u32::try_from(headset_max_bitrate_bps).unwrap_or(u32::MAX));
        if guard.active.bitrate_bps == target {
            return None;
        }
        guard.active.bitrate_bps = target;
        if let Some(pending) = guard.pending_start.as_mut() {
            pending.bitrate_bps = target;
        }
        if let Some((unsent, _)) = guard.unsent_start.as_mut() {
            unsent.bitrate_bps = target;
        }
        Some(target)
    }

    /// `requested_bps`, limited to what the connected headset advertises.
    pub fn clamp_bitrate_bps(&self, requested_bps: u32) -> u32 {
        let guard = self.inner.lock().expect("controller lock");
        guard
            .headset_bitrate_ceiling_bps
            .map_or(requested_bps, |cap| requested_bps.min(cap))
    }

    /// Negotiates the active stream refresh rate against the headset's
    /// advertised ceiling (`FX-4`), restoring up to `configured_refresh_millihz`
    /// if a subsequent headset connects at a higher rate.
    pub fn negotiate_refresh_millihz(
        &self,
        headset_max_millihz: u32,
    ) -> Result<Option<u32>, String> {
        if headset_max_millihz == 0 {
            return Ok(None);
        }
        let ceiling = headset_max_millihz.clamp(30_000, 144_000);
        let mut guard = self.inner.lock().expect("controller lock");
        guard.headset_refresh_ceiling_millihz = Some(ceiling);
        let target = guard.configured_refresh_millihz.min(ceiling);
        if guard.active.refresh_millihz == target {
            return Ok(None);
        }
        let mut candidate = guard.active;
        candidate.refresh_millihz = target;
        let _ = candidate.protocol_configuration()?;
        guard.active.refresh_millihz = target;
        if let Some(pending) = guard.pending_start.as_mut() {
            pending.refresh_millihz = target;
        }
        if let Some((unsent, _)) = guard.unsent_start.as_mut() {
            unsent.refresh_millihz = target;
        }
        Ok(Some(target))
    }

    /// Clamps a requested stream refresh rate against the connected headset's
    /// negotiated refresh ceiling (`FX-4`).
    pub fn effective_refresh_millihz(&self, requested_millihz: u32) -> u32 {
        let guard = self.inner.lock().expect("controller lock");
        guard
            .headset_refresh_ceiling_millihz
            .map_or(requested_millihz, |cap| requested_millihz.min(cap))
    }

    /// Raises the connected headset's refresh ceiling when the headset itself
    /// explicitly switches to a higher display rate during a live session
    /// (e.g. connecting at 72 Hz and switching to 90/120 Hz from the headset menu).
    pub fn raise_headset_refresh_ceiling(&self, millihz: u32) {
        if millihz == 0 {
            return;
        }
        let target = millihz.clamp(30_000, 144_000);
        let mut guard = self.inner.lock().expect("controller lock");
        if let Some(cap) = guard.headset_refresh_ceiling_millihz.as_mut() {
            if target > *cap {
                *cap = target;
            }
        }
    }

    pub fn set_bitrate_bps(&self, bitrate_bps: u32) -> Result<(), String> {
        if bitrate_bps == 0 {
            return Err("bitrate_bps must be nonzero".to_string());
        }
        let mut guard = self.inner.lock().expect("controller lock");
        if matches!(guard.active.content, StreamContent::Immersive) {
            guard.configured_bitrate_bps = bitrate_bps;
        }
        guard.active.bitrate_bps = guard
            .headset_bitrate_ceiling_bps
            .map_or(bitrate_bps, |cap| bitrate_bps.min(cap));
        Ok(())
    }

    pub fn session_id(&self) -> SessionId {
        self.inner.lock().expect("controller lock").session_id
    }

    pub fn set_session_id(&self, session_id: SessionId) {
        self.inner.lock().expect("controller lock").session_id = session_id;
    }

    pub fn active_config(&self) -> DynamicStreamConfig {
        self.inner.lock().expect("controller lock").active
    }

    /// Records the connected headset's measured OpenXR IPD and per-eye FOV (`OPTICS_V1`).
    pub fn set_headset_optics(&self, optics: snail_core::HeadsetOptics) {
        if !optics.is_valid() {
            return;
        }
        if let Ok(mut guard) = self.inner.lock() {
            if let Some((_, prev)) = guard.headset_optics {
                if !optics.significantly_differs(&prev) {
                    return;
                }
            }
            let next_rev = guard
                .headset_optics
                .map_or(1, |(rev, _)| rev.saturating_add(1));
            guard.headset_optics = Some((next_rev, optics));
        }
    }

    /// Records whether the session being set up can unwarp foveated frames
    /// and refreshes the warp of the revision it is about to receive. Call
    /// before reading [`Self::active_config`] for its first `StreamStart`.
    pub fn set_foveation_peer(&self, negotiated: bool) {
        let mut guard = self.inner.lock().expect("controller lock");
        guard.foveation_peer = negotiated;
        let active = guard.warped(guard.active);
        guard.active = active;
        let revision = guard.active.config_revision;
        if let Some(pending) = &mut guard.pending_start {
            if pending.config_revision == revision {
                pending.foveation = active.foveation;
            }
        }
        if let Some((unsent, _)) = &mut guard.unsent_start {
            if unsent.config_revision == revision {
                unsent.foveation = active.foveation;
            }
        }
    }

    /// Records which hardware codecs support P010 10-bit zero-copy encoding.
    pub fn set_hardware_10bit_codecs(&self, codecs: CodecSet) {
        let mut guard = self.inner.lock().expect("controller lock");
        let mut sanitized = CodecSet::EMPTY;
        if codecs.contains(CodecId::HEVC) {
            sanitized = sanitized.with(CodecId::HEVC);
        }
        if codecs.contains(CodecId::AV1) {
            sanitized = sanitized.with(CodecId::AV1);
        }
        guard.hardware_10bit_codecs = sanitized;
        guard.active.color_depth = guard.color_depth_for(guard.active.codec);
    }

    /// Stores setting 55. The next revision carries it: the active one keeps
    /// the depth its headset was told.
    pub fn set_ten_bit_requested(&self, requested: bool) {
        self.inner
            .lock()
            .expect("controller lock")
            .ten_bit_requested = requested;
    }

    /// Setting 55, as last stored.
    pub fn ten_bit_requested(&self) -> bool {
        self.inner
            .lock()
            .expect("controller lock")
            .ten_bit_requested
    }

    /// Whether the active revision no longer has the depth that setting 55
    /// gives its codec, and has to be replaced.
    pub fn color_depth_stale(&self) -> bool {
        let guard = self.inner.lock().expect("controller lock");
        guard.active.color_depth != guard.color_depth_for(guard.active.codec)
    }

    /// Capability bits to advertise in `ServerHello` for 10-bit hardware codecs.
    pub fn advertised_ten_bit_features(&self) -> CapabilityFlags {
        let guard = self.inner.lock().expect("controller lock");
        let mut flags = CapabilityFlags::NONE;
        if guard.hardware_10bit_codecs.contains(CodecId::HEVC) {
            flags = flags.union(CapabilityFlags::COLOR_DEPTH_10BIT_HEVC_V1);
        }
        if guard.hardware_10bit_codecs.contains(CodecId::AV1) {
            flags = flags.union(CapabilityFlags::COLOR_DEPTH_10BIT_AV1_V1);
        }
        flags
    }

    /// Records the negotiated 10-bit capabilities for the connected headset.
    pub fn set_session_ten_bit_caps(
        &self,
        version: ProtocolVersion,
        negotiated_features: CapabilityFlags,
    ) {
        let mut guard = self.inner.lock().expect("controller lock");
        let mut codecs = CodecSet::EMPTY;
        if ten_bit_negotiated_for_codec(version, negotiated_features, CodecId::HEVC) {
            codecs = codecs.with(CodecId::HEVC);
        }
        if ten_bit_negotiated_for_codec(version, negotiated_features, CodecId::AV1) {
            codecs = codecs.with(CodecId::AV1);
        }
        guard.session_ten_bit_codecs = codecs;
        let depth = guard.color_depth_for(guard.active.codec);
        guard.active.color_depth = depth;
        let revision = guard.active.config_revision;
        if let Some(pending) = &mut guard.pending_start {
            if pending.config_revision == revision {
                pending.color_depth = depth;
            }
        }
        if let Some((unsent, _)) = &mut guard.unsent_start {
            if unsent.config_revision == revision {
                unsent.color_depth = depth;
            }
        }
    }

    /// Returns the resolved color depth for `codec` under current policy and caps.
    pub fn color_depth_for(&self, codec: CodecId) -> ColorDepth {
        self.inner
            .lock()
            .expect("controller lock")
            .color_depth_for(codec)
    }

    /// Disables 10-bit for `codec` after a runtime P010 encoder failure so the
    /// session cleanly falls back to 8-bit NV12 without retrying broken P010.
    pub fn force_eight_bit_fallback(&self, codec: CodecId) {
        let mut guard = self.inner.lock().expect("controller lock");
        let mut remaining = CodecSet::EMPTY;
        if codec != CodecId::HEVC && guard.hardware_10bit_codecs.contains(CodecId::HEVC) {
            remaining = remaining.with(CodecId::HEVC);
        }
        if codec != CodecId::AV1 && guard.hardware_10bit_codecs.contains(CodecId::AV1) {
            remaining = remaining.with(CodecId::AV1);
        }
        guard.hardware_10bit_codecs = remaining;
        if guard.active.codec == codec {
            guard.active.color_depth = ColorDepth::Bit8;
        }
    }

    /// Stores setting 48, in percent. The next revision carries it.
    pub fn set_foveation_percent(&self, percent: u8) {
        self.inner
            .lock()
            .expect("controller lock")
            .foveation_percent = percent;
    }

    /// Encoded eye of a revision showing `content` with this linear eye.
    fn coded_eye_for(&self, content: StreamContent, eye: (u32, u32)) -> (u32, u32) {
        let guard = self.inner.lock().expect("controller lock");
        guard
            .warped(DynamicStreamConfig {
                eye_width: eye.0,
                eye_height: eye.1,
                content,
                ..guard.active
            })
            .coded_eye()
    }

    /// Whether the active revision no longer matches setting 48 and
    /// has to be replaced for the headset to learn about it.
    pub fn foveation_stale(&self) -> bool {
        let guard = self.inner.lock().expect("controller lock");
        let seen = |config: DynamicStreamConfig| {
            let ratio = config.foveation.map(|f| f.edge_ratio);
            (ratio, config.coded_eye())
        };
        seen(guard.active) != seen(guard.warped(guard.active))
    }

    /// Returns the latest live headset optics and its monotonic revision.
    pub fn headset_optics(&self) -> Option<(u64, snail_core::HeadsetOptics)> {
        self.inner.lock().ok().and_then(|g| g.headset_optics)
    }

    /// Returns the active sub-pixel jitter mode sent to `snail-vrclient`.
    pub fn set_jitter_mode(&self, mode: JitterMode) {
        self.inner.lock().expect("controller lock").jitter_mode = mode;
    }

    /// Builds Canal B feedback including any Level 2 Auto-DRS render target scale + CAS sharpness.
    pub fn current_feedback(
        &self,
        released_image_id: u64,
        dropped_late_frames: u64,
    ) -> ServerFrameFeedbackMsg {
        let guard = self.inner.lock().expect("controller lock");
        ServerFrameFeedbackMsg {
            config_revision: guard.active.config_revision,
            recommended_eye_width: guard.render_override.recommended_eye_width,
            recommended_eye_height: guard.render_override.recommended_eye_height,
            active_refresh_millihz: guard.active.refresh_millihz,
            released_image_id,
            dropped_late_frames,
            sharpness_mille: guard.render_override.sharpness_mille,
            mip_lod_bias_mille: guard.render_override.mip_lod_bias_mille,
            pace_divisor: self.paced_at(guard.active.refresh_millihz),
            jitter_mode: guard.jitter_mode,
        }
    }

    /// Updates Level 2 Auto-DRS render target size & sampling hint WITHOUT altering `StreamId` or encoder canvas.
    pub fn set_recommended_render_target(
        &self,
        recommended_eye_width: u32,
        recommended_eye_height: u32,
        sharpness_mille: u16,
        mip_lod_bias_mille: i16,
        released_image_id: u64,
        dropped_late_frames: u64,
    ) -> ServerFrameFeedbackMsg {
        let mut guard = self.inner.lock().expect("controller lock");
        guard.render_override = RenderTargetOverride {
            recommended_eye_width: recommended_eye_width.max(64),
            recommended_eye_height: recommended_eye_height.max(64),
            sharpness_mille: sharpness_mille.min(1_000),
            mip_lod_bias_mille,
        };
        ServerFrameFeedbackMsg {
            config_revision: guard.active.config_revision,
            recommended_eye_width: guard.render_override.recommended_eye_width,
            recommended_eye_height: guard.render_override.recommended_eye_height,
            active_refresh_millihz: guard.active.refresh_millihz,
            released_image_id,
            dropped_late_frames,
            sharpness_mille: guard.render_override.sharpness_mille,
            mip_lod_bias_mille: guard.render_override.mip_lod_bias_mille,
            pace_divisor: self.paced_at(guard.active.refresh_millihz),
            jitter_mode: guard.jitter_mode,
        }
    }

    /// Returns `(stream_id, config_revision)` confirmed by Quest `StreamReady`, or `None` while pending.
    pub fn confirmed_stream(&self) -> Option<(StreamId, u32)> {
        self.inner.lock().expect("controller lock").confirmed
    }

    /// Waits up to `timeout` until `confirmed_stream()` equals `expected`.
    #[cfg(test)]
    pub fn wait_confirmed_stream(&self, expected: (StreamId, u32), timeout: Duration) -> bool {
        let guard = self.inner.lock().expect("controller lock");
        let (guard, _) = self
            .confirmed_notify
            .wait_timeout_while(guard, timeout, |state| state.confirmed != Some(expected))
            .expect("controller lock");
        guard.confirmed == Some(expected)
    }

    /// Allocates a new `StreamId` + `config_revision` inside the same `SessionId` and queues
    /// an immersive [`StreamStart`] for the TCP control loop.
    pub fn request_reconfigure(
        &self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        initial_frame_id: FrameId,
        confirm_immediately: bool,
    ) -> Result<(DynamicStreamConfig, StreamStart, ServerFrameFeedbackMsg), String> {
        let codec = self.active_config().codec;
        self.request_reconfigure_with_content(
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            initial_frame_id,
            confirm_immediately,
            StreamContent::Immersive,
            codec,
        )
    }

    /// [`Self::request_reconfigure`] for a stream showing `content` and `codec`.
    #[allow(clippy::too_many_arguments)]
    pub fn request_reconfigure_with_content(
        &self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        initial_frame_id: FrameId,
        confirm_immediately: bool,
        content: StreamContent,
        codec: CodecId,
    ) -> Result<(DynamicStreamConfig, StreamStart, ServerFrameFeedbackMsg), String> {
        let _ = video_codec_for(codec)?;
        let mut guard = self.inner.lock().expect("controller lock");
        if !guard.supported_codecs.contains(codec) {
            return Err(format!("codec {codec:?} not in supported_codecs"));
        }
        let stream_id = StreamId::new(guard.next_stream_id_raw)
            .ok_or_else(|| "exhausted dynamic StreamId range".to_string())?;
        let next_rev = guard
            .active
            .config_revision
            .checked_add(1)
            .ok_or_else(|| "exhausted config_revision range".to_string())?;
        let effective_refresh = guard
            .headset_refresh_ceiling_millihz
            .map_or(refresh_millihz, |cap| refresh_millihz.min(cap));
        let cfg = DynamicStreamConfig {
            stream_id,
            config_revision: next_rev,
            eye_width,
            eye_height,
            refresh_millihz: effective_refresh,
            bitrate_bps: guard
                .headset_bitrate_ceiling_bps
                .map_or(bitrate_bps, |cap| bitrate_bps.min(cap)),
            codec,
            content,
            foveation: guard.foveation_for(content),
            color_depth: guard.color_depth_for(codec),
        };
        let proto = cfg.protocol_configuration()?;
        guard.next_stream_id_raw = guard.next_stream_id_raw.saturating_add(1);
        guard.active = cfg;
        if matches!(content, StreamContent::Immersive) {
            guard.configured_refresh_millihz = refresh_millihz;
            guard.configured_bitrate_bps = bitrate_bps;
        }
        guard.render_override = RenderTargetOverride {
            recommended_eye_width: eye_width,
            recommended_eye_height: eye_height,
            sharpness_mille: 0,
            mip_lod_bias_mille: 0,
        };
        if confirm_immediately {
            guard.confirmed = Some((cfg.stream_id, cfg.config_revision));
            guard.pending_start = None;
            guard.unsent_start = None;
            self.confirmed_notify.notify_all();
        } else {
            guard.pending_start = Some(cfg);
            guard.unsent_start = Some((cfg, initial_frame_id));
        }
        let start = StreamStart {
            sequence: Sequence::new(cfg.config_revision),
            stream_id: cfg.stream_id,
            config_revision: cfg.config_revision,
            initial_frame_id,
            configuration: proto,
            content,
            foveation: cfg.foveation,
            color_depth: cfg.color_depth,
        };
        let mut feedback = cfg.to_feedback(0, 0);
        feedback.pace_divisor = self.paced_at(cfg.refresh_millihz);
        Ok((cfg, start, feedback))
    }

    /// Allocates a `StreamId` no main stream of this controller uses (for the
    /// native desktop layer stream).
    pub fn allocate_stream_id(&self) -> Result<StreamId, String> {
        let mut guard = self.inner.lock().expect("controller lock");
        let stream_id = StreamId::new(guard.next_stream_id_raw)
            .ok_or_else(|| "exhausted dynamic StreamId range".to_string())?;
        guard.next_stream_id_raw = guard.next_stream_id_raw.saturating_add(1);
        Ok(stream_id)
    }

    /// Takes any un-transmitted `StreamStart` configuration so the server control loop can send it.
    pub fn take_pending_stream_start(&self) -> Option<(DynamicStreamConfig, FrameId)> {
        self.inner
            .lock()
            .expect("controller lock")
            .unsent_start
            .take()
    }

    /// Whether a live `StreamStart` reconfiguration (after the initial stream was
    /// confirmed) is still awaiting `StreamReady` from Quest.
    pub fn has_pending_reconfigure(&self) -> bool {
        let guard = self.inner.lock().expect("controller lock");
        guard.confirmed.is_some() && guard.pending_start.is_some()
    }

    /// Confirms a `StreamReady` reply from Quest and promotes the matching `(stream_id, config_revision)`.
    pub fn confirm_stream_ready(&self, ready: StreamReady) -> bool {
        let mut guard = self.inner.lock().expect("controller lock");
        let Some(pending) = guard.pending_start else {
            return false;
        };
        if ready.stream_id == pending.stream_id && ready.config_revision == pending.config_revision
        {
            guard.pending_start = None;
            guard.confirmed = Some((ready.stream_id, ready.config_revision));
            self.confirmed_notify.notify_all();
            true
        } else {
            false
        }
    }
}

/// Configuration for [`FrameIpcHostService`].
#[derive(Clone, Debug)]
pub struct FrameHostConfig {
    pub frame_socket: PathBuf,
    pub render_node: PathBuf,
    pub initial_eye_width: u32,
    pub initial_eye_height: u32,
    pub refresh_millihz: u32,
    pub bitrate_bps: u32,
    pub codec: CodecId,
    pub min_send_lead_ms: u64,
    /// When true, `reconfigure()` confirms the new revision immediately without waiting for TCP `StreamReady`.
    pub standalone_preconfirmed: bool,
    /// Enables windowed Level 2 Auto-DRS render target scaling + compensating GPU Lanczos2/CAS.
    pub auto_drs: bool,
    /// Spatial upscaling & CAS quality preset used when Auto-DRS scales below 100%.
    pub resample_quality: ResampleQuality,
    /// Lower scale bound in per-mille (`200..=1500`).
    pub auto_drs_min_scale_mille: u16,
    /// Upper scale bound in per-mille (`200..=1500`).
    pub auto_drs_max_scale_mille: u16,
    /// Desktop mode (UX-11): stream this capture while no VR application
    /// is connected and the headset understands desktop content.
    pub desktop: Option<DesktopHostConfig>,
    /// Clips and OBS mirror (RFC-0010): the stable spectator view is drawn
    /// after each published frame while they are on.
    pub streamers: Option<crate::streamers::StreamersLink>,
}

/// How long a disconnected VR application keeps the server in immersive mode
/// before falling back to standalone desktop mode. Games like Roblox tear down
/// and recreate their Vulkan device + OpenXR session for ~350–1000 ms when
/// transitioning from home into an experience; holding immersive mode across
/// that brief handoff avoids flashing the standalone desktop screen and
/// activating the virtual desktop pointer mid-load.
pub const DEFAULT_VR_DISCONNECT_GRACE: Duration = Duration::from_millis(2_500);

/// Where the frame host finds the desktop capture helper.
#[derive(Clone, Debug)]
pub struct DesktopHostConfig {
    /// `snail-capture` socket (Canal C).
    pub capture_socket: PathBuf,
    /// Shared with the control loop (source list, `DESKTOP_V1` sessions).
    pub link: Arc<DesktopLink>,
    /// Grace window after a VR client disconnects before switching to desktop.
    pub vr_disconnect_grace: Duration,
    /// Optional local socket (`dashboard.sock`) for OpenVR dashboard overlays (Standable).
    pub dashboard_socket: Option<PathBuf>,
    /// Optional shared hub connecting dashboard overlays with pointer/scroll/keyboard routing.
    pub dashboard_hub: Option<Arc<DashboardOverlayHub>>,
}

/// How often the frame budget reads the headset's decode time and is reported.
const BUDGET_REPORT_INTERVAL: Duration = Duration::from_millis(500);
/// Lowest capture rate while the desktop layer stream runs.
const LAYER_MIN_FPS: u16 = 30;
/// Wait before trying to open the layer encoder again after a failure.
const LAYER_RETRY_INTERVAL: Duration = Duration::from_secs(5);
/// Consecutive layer encode failures before falling back to eye compositing.
const LAYER_MAX_ENCODE_ERRORS: u32 = 3;

/// What the encoder streams.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum HostMode {
    Immersive,
    Desktop {
        source_id: u32,
        stream: (u32, u32),
        refresh_millihz: u32,
    },
}

/// The immersive stream the applier configured; desktop mode returns to it.
#[derive(Clone, Copy, Debug)]
struct ImmersiveTarget {
    eye_width: u32,
    eye_height: u32,
    refresh_millihz: u32,
    bitrate_bps: u32,
    codec: CodecPreference,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct FrameHostReport {
    pub connections: u64,
    pub registered_images: u64,
    pub unregistered_images: u64,
    pub submitted_eyes: u64,
    /// Stale complete `(L, R)` eye pairs dropped during latest-frame IPC drain (`FX-3`).
    pub stale_eye_pairs_dropped: u64,
    pub encoded_frames: u64,
    /// Total encoded bitstream bytes produced across game, idle, and desktop frames.
    pub encoded_bytes: u64,
    pub published_frames: u64,
    pub dropped_pre_ready: u64,
    pub dropped_no_pose: u64,
    pub pose_history_fallbacks: u64,
    pub dropped_admission: u64,
    pub dropped_admission_invalid: u64,
    pub dropped_admission_source_changed: u64,
    pub dropped_admission_late: u64,
    /// Game frames published after the display time they were rendered for.
    pub published_late: u64,
    pub reconfigurations: u64,
    pub encode_errors: u64,
    /// Bounded capture/IPC→encode & Quest latency distribution recorded by this worker.
    pub e2e_latency: E2eLatencySnapshot,
    /// Latest headset UDP `VideoFeedback` reception health snapshot.
    pub link_feedback: Option<VideoFeedback>,
    /// Auto-DRS scale & sharpness summary recorded during the session.
    pub drs: Option<DrsTelemetrySnapshot>,
    /// Vulkan compute spatial sampling & CAS counters.
    pub sampling: SamplingStats,
    /// Desktop frames encoded (UX-11).
    pub desktop_frames: u64,
    /// Frames encoded for the native desktop layer stream.
    pub layer_frames: u64,
    /// Switches between immersive and desktop streams.
    pub desktop_switches: u64,
    /// SSW motion estimation and field counters (PR-6).
    pub ssw: SswSendStats,
    /// Bytes per game frame and what limits them (VQ-1).
    pub video: FrameBudgetStats,
}

enum HostCommand {
    Reconfigure {
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecPreference,
        reply: mpsc::SyncSender<Result<Option<StreamStart>, String>>,
    },
    SetBitrate {
        bitrate_bps: u32,
        reply: mpsc::SyncSender<Result<u32, String>>,
    },
    SetDrs {
        auto_enabled: Option<bool>,
        manual_scale_mille: Option<u16>,
        reply: mpsc::SyncSender<Result<ServerFrameFeedbackMsg, String>>,
    },
    SetDrsBounds {
        min_scale_mille: u16,
        max_scale_mille: u16,
        reply: mpsc::SyncSender<Result<ServerFrameFeedbackMsg, String>>,
    },
    SetResample {
        quality: ResampleQuality,
        reply: mpsc::SyncSender<Result<ServerFrameFeedbackMsg, String>>,
    },
    SetSharpness {
        percent: u8,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
    SswRecord {
        action: SswRecordAction,
        reply: mpsc::SyncSender<Result<String, String>>,
    },
    HsaaRecord {
        action: HsaaRecordAction,
        reply: mpsc::SyncSender<Result<String, String>>,
    },
    SetFrameBudget {
        enabled: bool,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
    SetFineChroma {
        enabled: bool,
        reply: mpsc::SyncSender<Result<(), String>>,
    },
    Jitter {
        action: JitterAction,
        reply: mpsc::SyncSender<Result<String, String>>,
    },
}

/// Console/CLI control of the HSAA raw-eye sequence recorder (plan HSAA-0).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum HsaaRecordAction {
    /// Arm a new recording; replaces a finished or stopped one.
    Start(HsaaRecordRequest),
    /// End the current recording early (frames already queued are kept).
    Stop,
    /// Report the current recording.
    Status,
}

/// Console/CLI control of live HSAA-1 sub-pixel jitter.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum JitterAction {
    /// Report requested, effective and client-applied jitter state.
    Status,
    /// Switch the requested jitter mode (`off`, `projection`, or `rotation`).
    Set(JitterMode),
}

/// Console/CLI control of the SSW frame recorder (plan PR-4).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum SswRecordAction {
    /// Arm a new recording; replaces a finished or stopped one.
    Start(SswRecordRequest),
    /// End the current recording early (frames already queued are kept).
    Stop,
    /// Report the current recording.
    Status,
}

/// Worker hosting Canal B (`FrameIpc`), [`ZeroCopyVideoSession`], live GPU/encoder resize, and
/// publishing VA-API IDR/P access units into [`LiveVideoMailbox`].
pub struct FrameIpcHostService {
    stop: Arc<AtomicBool>,
    client_connected: Arc<AtomicBool>,
    /// Process of the connected game, 0 if unknown.
    client_pid: Arc<AtomicU32>,
    reconfig_tx: mpsc::Sender<HostCommand>,
    report: Arc<Mutex<FrameHostReport>>,
    latency: Arc<Mutex<E2eLatencyHooks>>,
    link_feedback: crate::synthetic::LinkFeedbackSlot,
    controller: Arc<DynamicStreamController>,
    thread: Option<JoinHandle<()>>,
}

impl FrameIpcHostService {
    /// Frame cap of VR games (sleep mode); reaches the game with its next
    /// frame. `None` lifts it.
    pub fn set_vr_fps_cap(&self, fps: Option<u16>) {
        self.controller.set_vr_fps_cap(fps);
    }

    /// Raises the active headset refresh ceiling when the headset itself
    /// selects a higher display refresh rate live.
    pub fn raise_headset_refresh_ceiling(&self, millihz: u32) {
        self.controller.raise_headset_refresh_ceiling(millihz);
    }

    /// Binds `config.frame_socket` inside a private `0700` dir and launches the GPU + encoder worker.
    pub fn start(
        config: FrameHostConfig,
        pose_slot: Arc<LatestPoseInputSlot>,
        mailbox: LiveVideoMailbox,
        controller: Arc<DynamicStreamController>,
    ) -> io::Result<Self> {
        validate_private_socket_parent(&config.frame_socket, "frame ipc socket")?;
        let listener = FrameIpcListener::bind(&config.frame_socket)?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let client_connected = Arc::new(AtomicBool::new(false));
        let client_pid = Arc::new(AtomicU32::new(0));
        let report = Arc::new(Mutex::new(FrameHostReport::default()));
        let latency = Arc::new(Mutex::new(E2eLatencyHooks::default()));
        let link_feedback = Arc::new(Mutex::new(None));
        let (reconfig_tx, reconfig_rx) = mpsc::channel::<HostCommand>();
        let worker_controller = controller.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), io::Error>>(1);

        let worker_stop = stop.clone();
        let worker_connected = client_connected.clone();
        let worker_pid = client_pid.clone();
        let worker_report = report.clone();
        let worker_latency = latency.clone();
        let thread = thread::Builder::new()
            .name("snailxr-frame-host".into())
            .spawn(move || {
                run_frame_host_worker(
                    config,
                    listener,
                    pose_slot,
                    mailbox,
                    worker_controller,
                    reconfig_rx,
                    worker_stop,
                    worker_connected,
                    worker_pid,
                    worker_report,
                    worker_latency,
                    ready_tx,
                );
            })?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                client_connected,
                client_pid,
                reconfig_tx,
                report,
                latency,
                link_feedback,
                controller,
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(err)
            }
            Err(_) => {
                stop.store(true, Ordering::Release);
                let _ = thread.join();
                Err(io::Error::other("frame host worker died during startup"))
            }
        }
    }

    /// Triggers a live GPU + VA-API resize/codec switch and pushes updated `ServerFrameFeedbackMsg`
    /// to `snail-vrclient`, returning `Some(StreamStart)` when a stream restart is required or
    /// `None` when only the codec preference changed without altering the active wire codec.
    pub fn reconfigure_with_codec(
        &self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
        codec: CodecPreference,
    ) -> Result<Option<StreamStart>, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::Reconfigure {
                eye_width,
                eye_height,
                refresh_millihz,
                bitrate_bps,
                codec,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for frame host reconfigure".to_string())?
    }

    /// Triggers a live GPU + VA-API resize and pushes updated `ServerFrameFeedbackMsg` to `snail-vrclient`,
    /// returning the [`StreamStart`] that must be transmitted to Quest (when paired with TCP control).
    pub fn reconfigure(
        &self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        bitrate_bps: u32,
    ) -> Result<StreamStart, String> {
        self.reconfigure_with_codec(
            eye_width,
            eye_height,
            refresh_millihz,
            bitrate_bps,
            CodecPreference::Auto,
        )?
        .ok_or_else(|| "reconfigure unexpectedly returned no StreamStart".to_string())
    }

    /// Setting 48, in percent. The next [`Self::reconfigure_with_codec`] replaces the
    /// stream if the warp changed.
    pub fn set_foveation(&self, percent: u8) {
        self.controller.set_foveation_percent(percent);
    }

    /// Setting 55. The next [`Self::reconfigure_with_codec`] replaces the
    /// stream if its color depth changes.
    pub fn set_ten_bit_color(&self, on: bool) {
        self.controller.set_ten_bit_requested(on);
    }

    /// Updates VA-API encoder target bitrate dynamically without tearing down the stream or VA surfaces.
    pub fn set_bitrate_bps(&self, bitrate_bps: u32) -> Result<u32, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetBitrate {
                bitrate_bps,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for frame host bitrate update".to_string())?
    }

    /// Toggles automatic DRS evaluation and/or applies an explicit manual render scale in per-mille
    /// (`200..=1500`) without restarting the VA-API encoder or Quest video stream.
    pub fn set_drs_control(
        &self,
        auto_enabled: Option<bool>,
        manual_scale_mille: Option<u16>,
    ) -> Result<ServerFrameFeedbackMsg, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetDrs {
                auto_enabled,
                manual_scale_mille,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for DRS control update".to_string())?
    }

    /// Changes the Auto-DRS bounds (per-mille, `200..=1500`) live. The current scale is
    /// clamped into them and the paused/automatic state is kept.
    pub fn set_drs_bounds(
        &self,
        min_scale_mille: u16,
        max_scale_mille: u16,
    ) -> Result<ServerFrameFeedbackMsg, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetDrsBounds {
                min_scale_mille,
                max_scale_mille,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for DRS bounds update".to_string())?
    }

    /// Switches the resampling filter live, at the current render scale.
    pub fn set_resample_quality(
        &self,
        quality: ResampleQuality,
    ) -> Result<ServerFrameFeedbackMsg, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetResample {
                quality,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for resample update".to_string())?
    }

    pub fn set_sharpness_percent(&self, percent: u8) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetSharpness {
                percent: percent.min(100),
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for sharpness update".to_string())?
    }

    /// Starts, stops or reports the SSW frame recorder; the reply is the
    /// line to show the operator.
    pub fn ssw_record(&self, action: SswRecordAction) -> Result<String, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SswRecord {
                action,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for the SSW recorder".to_string())?
    }

    /// Turns the per-frame byte budget (VQ-1) on or off live, to compare both.
    pub fn set_frame_budget(&self, enabled: bool) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetFrameBudget {
                enabled,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for the frame budget".to_string())?
    }

    /// Turns fine colour (VQ-2) on or off live, to compare both.
    pub fn set_fine_chroma(&self, enabled: bool) -> Result<(), String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::SetFineChroma {
                enabled,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for the fine colour switch".to_string())?
    }

    /// Queries or switches HSAA sub-pixel jitter (`off`, `projection`, or `rotation`).
    pub fn jitter(&self, action: JitterAction) -> Result<String, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::Jitter {
                action,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for jitter update".to_string())?
    }

    /// Starts, stops, or reports the HSAA raw-eye sequence recorder (plan HSAA-0).
    pub fn hsaa_record(&self, action: HsaaRecordAction) -> Result<String, String> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.reconfig_tx
            .send(HostCommand::HsaaRecord {
                action,
                reply: reply_tx,
            })
            .map_err(|_| "frame host worker has stopped".to_string())?;
        reply_rx
            .recv_timeout(Duration::from_secs(5))
            .map_err(|_| "timed out waiting for the HSAA recorder".to_string())?
    }

    /// Returns the shared multi-stage [`E2eLatencyHooks`] handle for coordinated telemetry updates.
    pub fn shared_latency(&self) -> Arc<Mutex<E2eLatencyHooks>> {
        Arc::clone(&self.latency)
    }

    /// Returns the shared slot updated whenever Quest reports live `VideoFeedback`.
    pub fn shared_link_feedback(&self) -> crate::synthetic::LinkFeedbackSlot {
        Arc::clone(&self.link_feedback)
    }

    pub fn report(&self) -> FrameHostReport {
        let mut snap = *self.report.lock().expect("frame host report lock");
        if let Ok(lat) = self.latency.lock() {
            snap.e2e_latency = lat.snapshot();
        }
        if let Ok(fb) = self.link_feedback.lock() {
            snap.link_feedback = fb.map(|(feedback, _)| feedback);
        }
        snap
    }

    /// Returns true while a Canal B scene application (`vrclient`) is connected.
    pub fn has_active_client(&self) -> bool {
        self.client_connected.load(Ordering::Acquire)
    }

    /// The connected game: `Some(0)` if its process cannot be told.
    pub fn active_client_pid(&self) -> Option<u32> {
        self.has_active_client()
            .then(|| self.client_pid.load(Ordering::Acquire))
    }

    pub fn shutdown(mut self) -> io::Result<FrameHostReport> {
        self.stop_worker();
        Ok(self.report())
    }

    fn stop_worker(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for FrameIpcHostService {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

/// Filters startup warmup frames and CPU/loading stalls
/// ([`crate::ssw_pacing::is_stall`]) so transient `WaitGetPoses`/`Submit` gaps do not collapse Auto-DRS resolution.
struct DrsSampleFilter {
    warmup_frames_remaining: u32,
    settle_frames_remaining: u32,
    outlier_logs_remaining: u8,
}

impl DrsSampleFilter {
    fn for_refresh_rate_millihz(refresh_millihz: u32) -> Self {
        let fps = (refresh_millihz / 1_000).clamp(30, 120);
        Self {
            warmup_frames_remaining: fps.saturating_mul(3),
            settle_frames_remaining: 0,
            outlier_logs_remaining: 8,
        }
    }

    fn reset_warmup(&mut self, refresh_millihz: u32) {
        let fps = (refresh_millihz / 1_000).clamp(30, 120);
        self.warmup_frames_remaining = fps.saturating_mul(3);
        self.settle_frames_remaining = 0;
    }

    fn accept(
        &mut self,
        controller: &mut AutoDrsController,
        sample: DrsBudgetSample,
        raw_work_ns: u64,
        inter_frame_gap_ns: Option<u64>,
    ) -> bool {
        let budget_ns = controller.config().frame_budget_ns;
        if self.warmup_frames_remaining > 0 {
            self.warmup_frames_remaining -= 1;
            if self.warmup_frames_remaining == 0 {
                controller.discard_current_window();
            }
            return false;
        }
        if crate::ssw_pacing::is_stall(raw_work_ns, inter_frame_gap_ns) {
            controller.discard_current_window();
            self.settle_frames_remaining = controller.config().window_frames as u32;
            if self.outlier_logs_remaining > 0 {
                self.outlier_logs_remaining -= 1;
                println!(
                    "AUTO-DRS ignored loading outlier (raw_work_ns={} drs_work_ns={} gap_ns={:?} budget_ns={})",
                    raw_work_ns, sample.work_ns, inter_frame_gap_ns, budget_ns
                );
            }
            return false;
        }
        if self.settle_frames_remaining > 0 {
            self.settle_frames_remaining -= 1;
            return false;
        }
        true
    }
}

struct HostDrsState {
    controller: AutoDrsController,
    telemetry: DrsTelemetry,
    sink: NoopRenderTargetSink,
    quality: ResampleQuality,
    requested_jitter: JitterMode,
    explicit_sharpness_percent: u8,
    /// Target scale to apply whenever Auto-DRS is disabled.
    manual_scale: RenderScaleMille,
    min_scale: RenderScaleMille,
    max_scale: RenderScaleMille,
    refresh_millihz: u32,
    sample_filter: DrsSampleFilter,
    /// SSW game pacing (plan PR-9); shares the render-work samples.
    pacing: crate::ssw_pacing::SswPacing,
}

/// Enables requested sub-pixel jitter only when HSAA is active and the render
/// target does not exceed stream output resolution on either axis.
pub(crate) fn effective_jitter_mode(
    requested: JitterMode,
    quality: ResampleQuality,
    rec_w: u32,
    rec_h: u32,
    out_w: u32,
    out_h: u32,
) -> JitterMode {
    if quality == ResampleQuality::Hsaa && rec_w <= out_w && rec_h <= out_h {
        requested
    } else {
        JitterMode::Off
    }
}

/// Jittered frames in a row that HSAA may skip before jitter is turned off.
const JITTER_UNRECONSTRUCTED_LIMIT: u32 = 15;

/// Counts jittered frames that reached the stream without HSAA (unavailable,
/// or the game renders larger than the stream), which shows as a shaking
/// image. True once there have been too many in a row.
fn jitter_must_stop(streak: &mut u32, jittered: bool, without_hsaa: bool) -> bool {
    *streak = if jittered && without_hsaa {
        streak.saturating_add(1)
    } else {
        0
    };
    *streak >= JITTER_UNRECONSTRUCTED_LIMIT
}

fn format_jitter_status(
    requested: JitterMode,
    effective: JitterMode,
    applied: JitterMode,
    applied_frames: u64,
    unapplied_frames: u64,
    quality: ResampleQuality,
) -> String {
    let mut line = format!(
        "jitter: requested={} effective={} applied={} (applied_frames={applied_frames} unapplied_frames={unapplied_frames}) [resample={}]",
        requested.as_str(),
        effective.as_str(),
        applied.as_str(),
        quality.as_str(),
    );
    if effective == JitterMode::Projection && applied_frames == 0 && unapplied_frames >= 15 {
        line.push_str(" — game is not re-reading projection per frame; try 'jitter rotation'");
    } else if requested != JitterMode::Off && effective == JitterMode::Off {
        line.push_str(" (inactive: requires resample=hsaa and scale<=100%)");
    }
    line
}

/// Auto-DRS controller for `refresh_millihz` with the given bounds, starting
/// at `initial` (100 % when `None`) clamped into them.
fn build_drs_controller(
    refresh_millihz: u32,
    min_scale: RenderScaleMille,
    max_scale: RenderScaleMille,
    initial: Option<RenderScaleMille>,
) -> Result<AutoDrsController, String> {
    if min_scale > max_scale {
        return Err(format!(
            "Auto-DRS minimum {}‰ is above the maximum {}‰",
            min_scale.get(),
            max_scale.get()
        ));
    }
    let mut drs_cfg =
        AutoDrsConfig::for_refresh_rate_millihz(refresh_millihz).map_err(|e| e.to_string())?;
    drs_cfg.min_scale = min_scale;
    drs_cfg.max_scale = max_scale;
    drs_cfg.initial_scale = initial
        .unwrap_or(drs_cfg.initial_scale)
        .clamp(min_scale, max_scale);
    AutoDrsController::new(drs_cfg).map_err(|e| e.to_string())
}

impl HostDrsState {
    fn new(config: &FrameHostConfig) -> Result<Self, String> {
        let min_scale =
            RenderScaleMille::new(config.auto_drs_min_scale_mille).map_err(|e| e.to_string())?;
        let max_scale =
            RenderScaleMille::new(config.auto_drs_max_scale_mille).map_err(|e| e.to_string())?;
        let mut controller =
            build_drs_controller(config.refresh_millihz, min_scale, max_scale, None)?;
        controller.set_paused(!config.auto_drs);
        let initial_scale = controller.current_scale();
        Ok(Self {
            controller,
            telemetry: DrsTelemetry::new(initial_scale.get()),
            sink: NoopRenderTargetSink::new(config.initial_eye_width, config.initial_eye_height),
            quality: config.resample_quality,
            requested_jitter: JitterMode::Off,
            explicit_sharpness_percent: 0,
            manual_scale: initial_scale,
            min_scale,
            max_scale,
            refresh_millihz: config.refresh_millihz,
            sample_filter: DrsSampleFilter::for_refresh_rate_millihz(config.refresh_millihz),
            pacing: crate::ssw_pacing::SswPacing::new(config.refresh_millihz),
        })
    }

    /// SSW mode (setting 15 wire index) and whether the headset
    /// synthesizes; updates the divisor sent to `snail-vrclient` and returns
    /// whether it changed.
    fn set_ssw_mode(
        &mut self,
        mode_index: u8,
        headset_synthesizes: bool,
        stream_ctrl: &DynamicStreamController,
    ) -> bool {
        if let Some(change) = self.pacing.set_mode(mode_index, headset_synthesizes) {
            apply_pacing_change(change, stream_ctrl);
            true
        } else {
            false
        }
    }

    fn on_client_connected(&mut self, stream_ctrl: &DynamicStreamController) {
        self.controller.discard_current_window();
        self.sample_filter.reset_warmup(self.refresh_millihz);
        if let Some(change) = self.pacing.on_client_connected() {
            apply_pacing_change(change, stream_ctrl);
        }
    }

    fn rebase(
        &mut self,
        eye_width: u32,
        eye_height: u32,
        refresh_millihz: u32,
        reset_manual_scale: bool,
        stream_ctrl: &DynamicStreamController,
    ) -> Result<(), String> {
        let was_paused = self.controller.is_paused();
        let initial = if reset_manual_scale {
            None
        } else if was_paused {
            Some(self.manual_scale)
        } else {
            None
        };
        // A reset forgets the manual scale, so the controller only needs the
        // Auto-DRS bounds; otherwise a paused controller also spans it.
        let (low, high) = if reset_manual_scale {
            (self.min_scale, self.max_scale)
        } else {
            self.controller_bounds(was_paused)
        };
        let mut controller = build_drs_controller(refresh_millihz, low, high, initial)?;
        controller.set_paused(was_paused);
        if reset_manual_scale {
            self.manual_scale = controller.current_scale();
        }
        self.telemetry = DrsTelemetry::new(controller.current_scale().get());
        self.controller = controller;
        self.sink = NoopRenderTargetSink::new(eye_width, eye_height);
        self.refresh_millihz = refresh_millihz;
        self.sample_filter.reset_warmup(refresh_millihz);
        if let Some(change) = self.pacing.set_refresh(refresh_millihz) {
            apply_pacing_change(change, stream_ctrl);
        }
        Ok(())
    }

    /// Bounds the controller must accept: the Auto-DRS bounds, widened to
    /// hold the manual scale while Auto-DRS is paused (the manual scale
    /// ranges over the whole `200..=1500‰`, the Auto-DRS bounds do not limit it).
    fn controller_bounds(&self, paused: bool) -> (RenderScaleMille, RenderScaleMille) {
        if paused {
            (
                self.min_scale.min(self.manual_scale),
                self.max_scale.max(self.manual_scale),
            )
        } else {
            (self.min_scale, self.max_scale)
        }
    }

    /// New Auto-DRS bounds without restarting the stream. Keeps the paused
    /// state and the current scale; while automatic the scale is clamped into
    /// the new bounds, while paused the manual scale is kept as is.
    fn set_bounds(&mut self, min_mille: u16, max_mille: u16) -> Result<(), String> {
        let min_scale = RenderScaleMille::new(min_mille).map_err(|e| e.to_string())?;
        let max_scale = RenderScaleMille::new(max_mille).map_err(|e| e.to_string())?;
        let was_paused = self.controller.is_paused();
        let current = self.controller.current_scale();
        let (low, high) = if was_paused {
            (
                min_scale.min(self.manual_scale),
                max_scale.max(self.manual_scale),
            )
        } else {
            (min_scale, max_scale)
        };
        let mut controller = build_drs_controller(self.refresh_millihz, low, high, Some(current))?;
        controller.set_paused(was_paused);
        self.telemetry = DrsTelemetry::new(controller.current_scale().get());
        self.controller = controller;
        self.min_scale = min_scale;
        self.max_scale = max_scale;
        Ok(())
    }

    /// Makes the (paused) controller hold exactly `scale`, widening its
    /// bounds when `scale` lies outside them.
    fn hold_scale(&mut self, scale: RenderScaleMille) -> Result<(), String> {
        let config = self.controller.config();
        if scale < config.min_scale || scale > config.max_scale {
            let (low, high) = (self.min_scale.min(scale), self.max_scale.max(scale));
            let mut controller =
                build_drs_controller(self.refresh_millihz, low, high, Some(scale))?;
            controller.set_paused(true);
            self.telemetry = DrsTelemetry::new(controller.current_scale().get());
            self.controller = controller;
        }
        self.controller
            .set_manual_scale(scale)
            .map_err(|e| e.to_string())
    }

    /// Sets a fixed manual render scale (`200..=1500‰`, independent of the
    /// Auto-DRS bounds) and pauses Auto-DRS.
    fn set_manual_scale(
        &mut self,
        scale_raw: u16,
    ) -> Result<(RenderScaleMille, SamplingRecommendation), String> {
        let scale = RenderScaleMille::new(scale_raw).map_err(|e| e.to_string())?;
        self.controller.set_paused(true);
        self.hold_scale(scale)?;
        self.manual_scale = scale;
        Ok((scale, self.controller.sampling_recommendation()))
    }

    /// Enables or disables Auto-DRS. Disabling restores the user's target
    /// manual scale instead of leaving the stream stuck at a lowered DRS scale.
    fn set_auto_enabled(
        &mut self,
        enabled: bool,
    ) -> Result<(RenderScaleMille, SamplingRecommendation), String> {
        self.controller.set_paused(!enabled);
        let scale = if enabled {
            let config = self.controller.config();
            if config.min_scale != self.min_scale || config.max_scale != self.max_scale {
                // The controller was widened for a manual scale; Auto-DRS
                // works inside its own bounds again.
                let current = self.controller.current_scale();
                let controller = build_drs_controller(
                    self.refresh_millihz,
                    self.min_scale,
                    self.max_scale,
                    Some(current),
                )?;
                self.telemetry = DrsTelemetry::new(controller.current_scale().get());
                self.controller = controller;
            }
            self.controller.discard_current_window();
            self.controller.current_scale()
        } else {
            let target = self.manual_scale;
            self.hold_scale(target)?;
            target
        };
        Ok((scale, self.controller.sampling_recommendation()))
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_scale(
        &mut self,
        scale: RenderScaleMille,
        sampling: SamplingRecommendation,
        session: &mut ZeroCopyVideoSession,
        stream_ctrl: &DynamicStreamController,
        conn: Option<&FrameIpcServerConn>,
        dropped_late_frames: u64,
    ) -> ServerFrameFeedbackMsg {
        let (base_w, base_h) = self.sink.base_render_size();
        let (raw_w, raw_h) = if scale.get() == 1_000 {
            (base_w, base_h)
        } else {
            scale.apply_to_dimensions(base_w, base_h, 8)
        };
        let target_w = raw_w.max(64);
        let target_h = raw_h.max(64);
        self.sink
            .apply_recommended_render_size(RenderTargetGeometry {
                base_width: base_w,
                base_height: base_h,
                target_width: target_w,
                target_height: target_h,
                scale_mille: scale.get(),
                sharpness_mille: sampling.sharpness_mille,
                mip_lod_bias_mille: sampling.mip_lod_bias_mille,
            });
        session.set_sampling(sampling.filter, self.quality, sampling.sharpness_mille);
        session.set_explicit_sharpness(self.explicit_sharpness_percent);
        let active_cfg = stream_ctrl.active_config();
        let effective_jitter = effective_jitter_mode(
            self.requested_jitter,
            self.quality,
            target_w,
            target_h,
            active_cfg.eye_width,
            active_cfg.eye_height,
        );
        stream_ctrl.set_jitter_mode(effective_jitter);
        let fb = stream_ctrl.set_recommended_render_target(
            target_w,
            target_h,
            sampling.sharpness_mille,
            sampling.mip_lod_bias_mille,
            0,
            dropped_late_frames,
        );
        if let Some(c) = conn {
            let _ = send_feedback_with_retry(c, fb);
        }
        fb
    }

    fn observe_frame(
        &mut self,
        feedback: RenderTimingFeedback,
        inter_frame_gap_ns: Option<u64>,
        session: &mut ZeroCopyVideoSession,
        stream_ctrl: &DynamicStreamController,
        conn: Option<&FrameIpcServerConn>,
        dropped_late_frames: u64,
    ) {
        let raw_work_ns = feedback.effective_work_ns();
        let drs_scale =
            (!self.controller.is_paused()).then(|| self.controller.current_scale().get());
        if let Some(change) = self.pacing.observe_frame(
            raw_work_ns,
            inter_frame_gap_ns,
            drs_scale,
            (self.min_scale.get(), self.max_scale.get()),
        ) {
            apply_pacing_change(change, stream_ctrl);
        }
        if self.controller.is_paused() {
            return;
        }
        // In `locked_half` a game frame has two refreshes of budget.
        let work_ns = self.pacing.drs_work_ns(raw_work_ns);
        let budget_ns = self.controller.config().frame_budget_ns;
        let sample = DrsBudgetSample::new(work_ns, feedback.deadline_missed || work_ns > budget_ns);
        if !self.sample_filter.accept(
            &mut self.controller,
            sample,
            raw_work_ns,
            inter_frame_gap_ns,
        ) {
            return;
        }
        let Some(event) = self.controller.observe(sample) else {
            return;
        };
        self.telemetry.record_window(
            matches!(event.classification, WindowClassification::Overloaded),
            matches!(event.classification, WindowClassification::UnderBudget),
            matches!(event.action, DrsAction::DecreaseScale),
            matches!(event.action, DrsAction::IncreaseScale),
            event.scale_after.get(),
            event.sampling.sharpness_mille,
            event.p95_usage_ppm,
        );
        if event.scale_after != event.scale_before {
            let fb = self.apply_scale(
                event.scale_after,
                event.sampling,
                session,
                stream_ctrl,
                conn,
                dropped_late_frames,
            );
            println!(
                "AUTO-DRS scale={}‰ ({}x{} per eye) filter={} sharpness={}‰ (reason={})",
                event.scale_after.get(),
                fb.recommended_eye_width,
                fb.recommended_eye_height,
                event.sampling.filter.as_str(),
                event.sampling.sharpness_mille,
                event.reason.as_str()
            );
        }
    }
}

fn apply_pacing_change(
    change: crate::ssw_pacing::PacingChange,
    stream_ctrl: &DynamicStreamController,
) {
    stream_ctrl.set_pace_divisor(change.divisor);
    println!(
        "SSW pacing: game at 1/{} of the display rate{}",
        change.divisor,
        if change.divisor == 2 {
            " (locked_half: the headset synthesizes every other refresh)"
        } else {
            ""
        }
    );
}

#[derive(Default)]
struct HostCompositorState {
    visuals: CompositorVisualsMsg,
    overlays: [Option<OverlayLayerMsg>; MAX_COMPOSITOR_OVERLAY_SLOTS],
    last_eyes: Option<(SubmitEyeMsg, SubmitEyeMsg)>,
    last_eye_at: Option<Instant>,
    last_idle_encode_at: Option<Instant>,
    dirty: bool,
}

impl HostCompositorState {
    fn has_active_layers(&self) -> bool {
        self.visuals.has_active_layer()
            || self
                .overlays
                .iter()
                .flatten()
                .any(|o| o.visible && o.image_id != 0 && o.color_rgba[3] > 0.001)
    }

    /// The game covered its whole picture, with its loading backdrop or with a colour.
    fn scene_is_hidden(&self) -> bool {
        self.visuals.rendering_suspended
            || self.visuals.scene_fade_rgba[3] >= 0.99
            || self.visuals.grid_alpha >= 0.99
    }

    fn build_render_params(
        &self,
        hmd_pose: &Pose,
        ctrls: &[TouchPlusControllerState; 2],
        has_scene_eyes: bool,
        optics: Option<snail_core::HeadsetOptics>,
    ) -> CompositorRenderParams {
        let mut active: Vec<&OverlayLayerMsg> = self
            .overlays
            .iter()
            .flatten()
            .filter(|o| o.visible && o.image_id != 0 && o.color_rgba[3] > 0.001)
            .collect();
        active.sort_by_key(|o| (o.sort_order, o.slot));
        let overlays = active
            .into_iter()
            .take(MAX_COMPOSITOR_OVERLAY_SLOTS)
            .map(|o| resolve_overlay_quad(o, hmd_pose, ctrls))
            .collect();

        let defaults = CompositorRenderParams::default();
        CompositorRenderParams {
            has_scene_eyes,
            scene_fade_rgba: self.visuals.scene_fade_rgba,
            bg_fade_rgba: self.visuals.bg_fade_rgba,
            grid_alpha: self.visuals.grid_alpha,
            left_fov_tan: optics.map_or(defaults.left_fov_tan, |o| o.left_fov_tan()),
            right_fov_tan: optics.map_or(defaults.right_fov_tan, |o| o.right_fov_tan()),
            hmd_pos: hmd_pose.position,
            half_ipd: optics.map_or(defaults.half_ipd, |o| o.ipd_meters * 0.5),
            hmd_quat: hmd_pose.orientation,
            skybox_image_ids: self.visuals.skybox_image_ids,
            skybox_count: self.visuals.skybox_count,
            overlays,
            ..defaults
        }
    }
}

fn rotate_vec_quat(q: [f32; 4], v: [f32; 3]) -> [f32; 3] {
    let norm = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    let [x, y, z, w] = if norm.is_finite() && norm > 1e-6 {
        [q[0] / norm, q[1] / norm, q[2] / norm, q[3] / norm]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    };
    let dot_uv = x * v[0] + y * v[1] + z * v[2];
    let dot_uu = x * x + y * y + z * z;
    let cross = [
        y * v[2] - z * v[1],
        z * v[0] - x * v[2],
        x * v[1] - y * v[0],
    ];
    let scale_u = 2.0 * dot_uv;
    let scale_v = w * w - dot_uu;
    let scale_c = 2.0 * w;
    [
        scale_u * x + scale_v * v[0] + scale_c * cross[0],
        scale_u * y + scale_v * v[1] + scale_c * cross[1],
        scale_u * z + scale_v * v[2] + scale_c * cross[2],
    ]
}

fn mul_quat(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let out = [
        a[3] * b[0] + a[0] * b[3] + a[1] * b[2] - a[2] * b[1],
        a[3] * b[1] - a[0] * b[2] + a[1] * b[3] + a[2] * b[0],
        a[3] * b[2] + a[0] * b[1] - a[1] * b[0] + a[2] * b[3],
        a[3] * b[3] - a[0] * b[0] - a[1] * b[1] - a[2] * b[2],
    ];
    let norm = (out[0] * out[0] + out[1] * out[1] + out[2] * out[2] + out[3] * out[3]).sqrt();
    if norm.is_finite() && norm > 1e-6 {
        [out[0] / norm, out[1] / norm, out[2] / norm, out[3] / norm]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn resolve_overlay_quad(
    msg: &OverlayLayerMsg,
    hmd_pose: &Pose,
    ctrls: &[TouchPlusControllerState; 2],
) -> OverlayRenderQuad {
    let (anchor_pos, anchor_quat) = match msg.transform_mode {
        OVERLAY_TRANSFORM_ABSOLUTE_SEATED => ([0.0, 1.6, 0.0], [0.0, 0.0, 0.0, 1.0]),
        OVERLAY_TRANSFORM_HEAD_RELATIVE => (hmd_pose.position, hmd_pose.orientation),
        OVERLAY_TRANSFORM_LEFT_CONTROLLER if ctrls[0].connected => (
            ctrls[0].sample.pose.position,
            ctrls[0].sample.pose.orientation,
        ),
        OVERLAY_TRANSFORM_RIGHT_CONTROLLER if ctrls[1].connected => (
            ctrls[1].sample.pose.position,
            ctrls[1].sample.pose.orientation,
        ),
        OVERLAY_TRANSFORM_LEFT_CONTROLLER | OVERLAY_TRANSFORM_RIGHT_CONTROLLER => {
            (hmd_pose.position, hmd_pose.orientation)
        }
        _ => ([0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]),
    };

    let rot_off = rotate_vec_quat(anchor_quat, msg.position);
    let center = [
        anchor_pos[0] + rot_off[0],
        anchor_pos[1] + rot_off[1],
        anchor_pos[2] + rot_off[2],
    ];
    let world_quat = mul_quat(anchor_quat, msg.orientation);
    let right = rotate_vec_quat(world_quat, [1.0, 0.0, 0.0]);
    let up = rotate_vec_quat(world_quat, [0.0, 1.0, 0.0]);
    let normal = rotate_vec_quat(world_quat, [0.0, 0.0, 1.0]);
    let half_w = (msg.width_meters * 0.5).max(0.005);
    let half_h = (half_w * msg.texel_aspect).max(0.005);

    OverlayRenderQuad {
        image_id: msg.image_id,
        center,
        u_axis: right.map(|c| c / half_w),
        v_axis: up.map(|c| c / half_h),
        normal,
        color_rgba: msg.color_rgba,
        uv_bounds: msg.uv_bounds,
        opaque: false,
        foreign_queue: false,
        cursor: None,
    }
}

fn resolve_desktop_overlay_quad(
    overlay: &DesktopOverlayState,
    frame: &DesktopFrame,
) -> OverlayRenderQuad {
    let right = rotate_vec_quat(overlay.orientation, [1.0, 0.0, 0.0]);
    let up = rotate_vec_quat(overlay.orientation, [0.0, 1.0, 0.0]);
    let normal = rotate_vec_quat(overlay.orientation, [0.0, 0.0, 1.0]);
    let half_w = (overlay.size[0] * 0.5).max(0.025);
    let half_h = (overlay.size[1] * 0.5).max(0.025);
    OverlayRenderQuad {
        image_id: frame.compose.image_id,
        center: overlay.position,
        u_axis: right.map(|c| c / half_w),
        v_axis: up.map(|c| c / half_h),
        normal,
        color_rgba: [1.0, 1.0, 1.0, 1.0],
        uv_bounds: frame.compose.source_uv,
        opaque: true,
        foreign_queue: true,
        cursor: frame.compose.cursor,
    }
}

fn append_desktop_overlay(params: &mut CompositorRenderParams, quad: OverlayRenderQuad) {
    // Keep slot 3 free for the KMS cursor plane when present (3 overlays max).
    if params.overlays.len() >= 3 {
        params.overlays.truncate(2);
    }
    params.overlays.push(quad);
}

fn read_raw_rgba_fd(fd: OwnedFd, expected_len: u64) -> io::Result<Vec<u8>> {
    if expected_len == 0 || expected_len > MAX_RAW_UPLOAD_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "raw RGBA payload size out of bounds",
        ));
    }
    let mut file = std::fs::File::from(fd);
    let actual_len = file.metadata()?.len();
    if actual_len != expected_len {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "raw RGBA memfd length mismatch",
        ));
    }
    let mut buf = vec![0_u8; expected_len as usize];
    file.seek(SeekFrom::Start(0))?;
    file.read_exact(&mut buf)?;
    Ok(buf)
}

const POSE_HISTORY_LEN: usize = 128;

fn latest_pose_in_history(
    pose_history: &[Option<PoseUpdate>; POSE_HISTORY_LEN],
) -> Option<PoseUpdate> {
    pose_history
        .iter()
        .flatten()
        .max_by_key(|p| p.sequence)
        .copied()
}

fn lookup_render_pose(
    pose_history: &[Option<PoseUpdate>; POSE_HISTORY_LEN],
    pose_sequence: u32,
    slot_lookup: impl FnOnce(u32) -> Option<PoseUpdate>,
) -> (Option<PoseUpdate>, bool) {
    if pose_sequence == 0 {
        // Zero indicates WaitGetPoses delivered Identity before tracking arrived; never stamp
        // an Identity frame with a newer moving headset orientation (breaks Quest ATW delta).
        let neutral = latest_pose_in_history(pose_history).map(|mut base| {
            base.sequence = 0;
            base.head.pose = Pose::IDENTITY;
            base
        });
        return (neutral, false);
    }
    if let Some(exact) = pose_history
        .iter()
        .flatten()
        .rfind(|p| p.sequence == pose_sequence)
        .copied()
    {
        return (Some(exact), false);
    }
    // The game may have fetched a pose published after this thread's last
    // sample (it is busy encoding between samples). Stamping the frame with a
    // different pose than the one rendered breaks the headset's reprojection
    // delta and shows up as shaking during fast head turns.
    if let Some(exact) = slot_lookup(pose_sequence) {
        return (Some(exact), false);
    }
    match latest_pose_in_history(pose_history) {
        Some(fallback) => (Some(fallback), true),
        None => (None, false),
    }
}

#[allow(clippy::too_many_arguments)]
fn run_frame_host_worker(
    config: FrameHostConfig,
    listener: FrameIpcListener,
    pose_slot: Arc<LatestPoseInputSlot>,
    mailbox: LiveVideoMailbox,
    controller: Arc<DynamicStreamController>,
    reconfig_rx: mpsc::Receiver<HostCommand>,
    stop: Arc<AtomicBool>,
    client_connected: Arc<AtomicBool>,
    client_pid: Arc<AtomicU32>,
    report: Arc<Mutex<FrameHostReport>>,
    latency: Arc<Mutex<E2eLatencyHooks>>,
    ready_tx: mpsc::SyncSender<Result<(), io::Error>>,
) {
    let mut drs = match HostDrsState::new(&config) {
        Ok(d) => d,
        Err(err) => {
            let _ = ready_tx.send(Err(io::Error::other(format!("Auto-DRS init: {err}"))));
            return;
        }
    };
    let gpu = match GpuDevice::create_external() {
        Ok(gpu) => gpu,
        Err(err) => {
            let _ = ready_tx.send(Err(io::Error::other(format!(
                "Vulkan external init: {err}"
            ))));
            return;
        }
    };
    if let Some(matched) = gpu.render_node() {
        if matched != config.render_node.as_path() {
            eprintln!(
                "warning: snail-server Vulkan GPU '{}' matched {} but encoding uses {}",
                gpu.device_name(),
                matched.display(),
                config.render_node.display(),
            );
        }
    }
    eprintln!(
        "snail-server: Vulkan GPU '{}' (vendor=0x{:04x}, matched_render_node={}) using render_node={}",
        gpu.device_name(),
        gpu.vendor_id(),
        gpu.render_node()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "none".to_owned()),
        config.render_node.display(),
    );
    let initial_vaapi_codec = match vaapi_codec_for(config.codec) {
        Ok(c) => c,
        Err(err) => {
            let _ = ready_tx.send(Err(io::Error::other(err)));
            return;
        }
    };
    let sbs_w = config.initial_eye_width.saturating_mul(2);
    let fps = (config.refresh_millihz / 1_000).max(30);
    let mut session = match ZeroCopyVideoSession::open_with_codec(
        &gpu,
        &config.render_node,
        initial_vaapi_codec,
        sbs_w,
        config.initial_eye_height,
        fps,
        config.bitrate_bps,
    ) {
        Ok(s) => s,
        Err(err) => {
            let _ = ready_tx.send(Err(io::Error::other(format!(
                "hardware encode open: {err}"
            ))));
            return;
        }
    };
    // Fine colour unless `SNAILXR_CHROMA` says otherwise; `chroma off` is live.
    if std::env::var_os("SNAILXR_CHROMA").is_none() {
        session.set_fine_chroma(true);
    }
    let initial_scale = drs.controller.current_scale();
    let initial_rec = drs.controller.sampling_recommendation();
    drs.apply_scale(
        initial_scale,
        initial_rec,
        &mut session,
        &controller,
        None,
        0,
    );
    if let Ok(mut guard) = report.lock() {
        guard.drs = Some(drs.telemetry.snapshot());
    }
    let _ = ready_tx.send(Ok(()));
    eprintln!(
        "snail-server: {:?} {:?} zero-copy encoder ready {}x{}@{}fps bitrate={}Mbps (profile={})",
        session.backend_kind(),
        session.codec(),
        sbs_w,
        config.initial_eye_height,
        fps,
        config.bitrate_bps / 1_000_000,
        session.profile_name(),
    );

    let mut conn: Option<FrameIpcServerConn> = None;
    let mut sent_optics_revision = 0_u64;
    let mut last_optics_send_attempt: Option<(u64, Instant)> = None;
    let mut last_phase_sync = mailbox.phase_sync();
    let mut sent_initial_pacing = false;
    let mut pending_left: Option<(SubmitEyeMsg, Option<OwnedFd>)> = None;
    let mut pending_right: Option<(SubmitEyeMsg, Option<OwnedFd>)> = None;
    let mut pose_history: [Option<PoseUpdate>; POSE_HISTORY_LEN] = [None; POSE_HISTORY_LEN];
    let mut pose_hist_idx = 0_usize;
    let mut controllers_latest = [TouchPlusControllerState::DISCONNECTED; 2];
    // By pose sequence, for the recorder: what the game drew the hands with.
    let mut controller_history: VecDeque<(u32, [TouchPlusControllerState; 2])> = VecDeque::new();
    let mut next_frame_num = 1_u64;
    let mut dropped_late_frames = 0_u64;
    let mut last_confirmed_rev: Option<u32> = None;
    let mut last_published_frame: Option<FrameId> = None;
    let mut last_published_pose_gen: Option<snail_core::ReferenceSpaceGeneration> = None;
    let mut last_submit_at: Option<Instant> = None;
    let mut comp_state = HostCompositorState::default();
    let mut compose_errors = FrameErrorLog::default();
    let mut image_errors = FrameErrorLog::default();
    let mut desktop = config.desktop.as_ref().map(|desktop| {
        let cap = DesktopCapture::new(desktop.capture_socket.clone(), Arc::clone(&desktop.link));
        if let (Some(sock), Some(hub)) = (&desktop.dashboard_socket, &desktop.dashboard_hub) {
            cap.with_dashboard(sock.clone(), Arc::clone(hub))
        } else {
            cap
        }
    });
    let mut mode = HostMode::Immersive;
    let mut immersive = ImmersiveTarget {
        eye_width: config.initial_eye_width,
        eye_height: config.initial_eye_height,
        refresh_millihz: config.refresh_millihz,
        bitrate_bps: config.bitrate_bps,
        codec: controller.codec_preference(),
    };
    let mut last_desktop: Option<DesktopFrame> = None;
    let mut loss_answer = LossAnswer::default();
    let mut desktop_dirty = false;
    let mut desktop_bitrate_bps = config
        .desktop
        .as_ref()
        .map_or(snail_protocol::DESKTOP_BITRATE_DEFAULT_KBPS, |d| {
            d.link.video_settings().bitrate_kbps
        })
        .saturating_mul(1_000);
    // Native desktop layer (`DESKTOP_LAYER_V1`): its own encoder for the
    // in-VR desktop. It opens with the VR application and stays open while the
    // desktop is hidden: opening it on demand left the headset with a flat,
    // opaque desktop composited into the eyes until the layer was ready.
    let mut layer: Option<LayerEncoder> = None;
    let mut layer_opener = AsyncLayerOpener::default();
    let mut layer_revision = 0_u32;
    let mut layer_session_gen = 0_u64;
    let mut layer_dirty = false;
    let mut layer_idr = false;
    let mut layer_encode_errors = 0_u32;
    let mut layer_retry_after: Option<Instant> = None;
    // The last open or run failed: try again only while the desktop is shown.
    let mut layer_failed = false;
    let mut layer_seen_gen = 0_u64;
    let mut layer_openings = 0_u64;
    let mut last_pose_gen: Option<snail_core::ReferenceSpaceGeneration> = None;
    let mut last_pose_session: Option<snail_core::SessionId> = None;
    let mut last_desktop_fail_pose_seq: Option<u32> = None;
    let mut last_desktop_fail_at: Option<Instant> = None;
    let mut last_vr_disconnect_at: Option<Instant> = None;
    let mut synced_refresh_millihz = config.refresh_millihz;
    let mut ssw_recorder: Option<SswRecorder> = None;
    let mut hsaa_recorder: Option<HsaaRecorder> = None;
    let mut spectator = config.streamers.clone().map(|link| {
        crate::streamers::spectator::SpectatorHost::new(
            gpu.clone(),
            config.render_node.clone(),
            link,
        )
    });
    let mut ssw = HostSsw::default();
    let mut budget = FrameBudget::new(budget::enabled_from_env());
    let mut next_budget_report = Instant::now();
    let mut last_hsaa_spatial_rev: Option<u64> = None;
    let mut last_applied_jitter = JitterMode::Off;
    let mut jitter_applied_frames: u64 = 0;
    let mut jitter_unapplied_frames: u64 = 0;
    let mut jitter_unreconstructed: u32 = 0;
    const HSAA_GAP_RESET_NS: u64 = 120_000_000;

    while !stop.load(Ordering::Acquire) {
        // 1. Sample latest pose into bounded ring cache for render_pose provenance lookup.
        if let Ok((SlotSnapshot::Sample(pose), ctrls)) = pose_slot.try_snapshot() {
            controllers_latest = ctrls;
            match controller_history.back_mut() {
                Some((sequence, both)) if *sequence == pose.sequence => *both = ctrls,
                _ => {
                    if controller_history.len() == POSE_HISTORY_LEN {
                        controller_history.pop_front();
                    }
                    controller_history.push_back((pose.sequence, ctrls));
                }
            }
            let space_changed =
                last_pose_gen.is_some_and(|prev| prev != pose.reference_space_generation);
            let session_changed = last_pose_session.is_some_and(|prev| prev != pose.session_id);
            if space_changed || session_changed {
                pose_history.fill(None);
                pose_hist_idx = 0;
                if space_changed {
                    last_desktop_fail_pose_seq = None;
                    last_desktop_fail_at = None;
                    mailbox.request_idr();
                    desktop_dirty |= last_desktop.is_some();
                }
            }
            if space_changed || session_changed {
                ssw.path.clear();
            }
            ssw.path
                .push(pose.pose_time_headset.as_nanos(), grips_of(&ctrls));
            last_pose_gen = Some(pose.reference_space_generation);
            last_pose_session = Some(pose.session_id);
            let same_seq = pose_history
                .iter()
                .flatten()
                .any(|p| p.sequence == pose.sequence && p.session_id == pose.session_id);
            if !same_seq {
                pose_history[pose_hist_idx] = Some(pose);
                pose_hist_idx = (pose_hist_idx + 1) % pose_history.len();
            }
        }

        // 2. Apply any requested live stream/render resolution reconfigure or DRS command.
        while let Ok(cmd) = reconfig_rx.try_recv() {
            match cmd {
                HostCommand::Reconfigure {
                    eye_width,
                    eye_height,
                    refresh_millihz,
                    bitrate_bps,
                    codec,
                    reply,
                } => {
                    let target_codec = match controller.resolve_codec_preference(codec) {
                        Ok(resolved) => resolved,
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    };
                    let target_vaapi = match vaapi_codec_for(target_codec) {
                        Ok(va) => va,
                        Err(err) => {
                            let _ = reply.send(Err(err));
                            continue;
                        }
                    };
                    let same_immersive = immersive.eye_width == eye_width
                        && immersive.eye_height == eye_height
                        && immersive.refresh_millihz == refresh_millihz
                        && immersive.bitrate_bps == bitrate_bps;
                    // A new foveation preset changes the revision with the
                    // same eye size, rate and bitrate.
                    let same_warp = !controller.foveation_stale();
                    let same_depth = !controller.color_depth_stale();
                    if same_immersive
                        && same_warp
                        && same_depth
                        && target_codec == controller.active_config().codec
                        && session.codec() == target_vaapi
                    {
                        controller.set_codec_preference(codec);
                        immersive.codec = codec;
                        let _ = reply.send(Ok(None));
                        continue;
                    }
                    if let HostMode::Desktop {
                        source_id,
                        stream,
                        refresh_millihz: current_desktop_refresh,
                    } = mode
                    {
                        // Shown when the next VR application connects; the
                        // desktop stream follows the new rate, clamped to
                        // the headset's negotiated refresh ceiling.
                        let refresh = desktop_refresh(
                            controller.effective_refresh_millihz(refresh_millihz),
                            desktop.as_ref(),
                        );
                        let desktop_codec_changed = target_codec
                            != controller.active_config().codec
                            || session.codec() != target_vaapi;
                        let desktop_refresh_changed = refresh != current_desktop_refresh;
                        // Desktop frames are never warped, so a preset change
                        // waits for the next immersive revision.
                        if !desktop_codec_changed && !desktop_refresh_changed && same_depth {
                            controller.set_codec_preference(codec);
                            immersive = ImmersiveTarget {
                                eye_width,
                                eye_height,
                                refresh_millihz,
                                bitrate_bps,
                                codec,
                            };
                            let _ = reply.send(Ok(None));
                            continue;
                        }
                        let res = apply_reconfigure(
                            &mut session,
                            &controller,
                            stream.0 / 2,
                            stream.1,
                            refresh,
                            desktop_bitrate_bps,
                            FrameId::new(next_frame_num),
                            config.standalone_preconfirmed,
                            StreamContent::Desktop { source_id },
                            target_codec,
                        );
                        if res.is_ok() {
                            controller.set_codec_preference(codec);
                            immersive = ImmersiveTarget {
                                eye_width,
                                eye_height,
                                refresh_millihz,
                                bitrate_bps,
                                codec,
                            };
                            mode = HostMode::Desktop {
                                source_id,
                                stream,
                                refresh_millihz: refresh,
                            };
                            synced_refresh_millihz = refresh;
                            last_published_frame = None;
                            desktop_dirty = true;
                            mailbox.request_idr();
                            session.set_sampling(SamplingFilter::Bypass, drs.quality, 0);
                            session.set_explicit_sharpness(0);
                        }
                        let _ = reply.send(res.map(Some));
                        continue;
                    }
                    let next_fid = FrameId::new(next_frame_num);
                    let effective_refresh = controller.effective_refresh_millihz(refresh_millihz);
                    let res = apply_reconfigure(
                        &mut session,
                        &controller,
                        eye_width,
                        eye_height,
                        refresh_millihz,
                        bitrate_bps,
                        next_fid,
                        config.standalone_preconfirmed,
                        StreamContent::Immersive,
                        target_codec,
                    );
                    if res.is_ok() {
                        controller.set_codec_preference(codec);
                        immersive = ImmersiveTarget {
                            eye_width,
                            eye_height,
                            refresh_millihz,
                            bitrate_bps,
                            codec,
                        };
                        synced_refresh_millihz = effective_refresh;
                        last_published_frame = None;
                        mailbox.request_idr();
                        let _ = drs.rebase(
                            eye_width,
                            eye_height,
                            effective_refresh,
                            // Only the codec or the warp changed: the game goes
                            // on at the scale it has.
                            !same_immersive,
                            &controller,
                        );
                        let scale = drs.controller.current_scale();
                        let rec = drs.controller.sampling_recommendation();
                        drs.apply_scale(
                            scale,
                            rec,
                            &mut session,
                            &controller,
                            conn.as_ref(),
                            dropped_late_frames,
                        );
                        if let Ok(mut guard) = report.lock() {
                            guard.reconfigurations = guard.reconfigurations.saturating_add(1);
                            guard.drs = Some(drs.telemetry.snapshot());
                        }
                    }
                    let _ = reply.send(res.map(Some));
                }
                HostCommand::SetBitrate { bitrate_bps, reply } => {
                    immersive.bitrate_bps = bitrate_bps;
                    let res = if matches!(mode, HostMode::Desktop { .. }) {
                        // Standalone desktop mode uses its own bitrate (setting 23);
                        // keep `immersive.bitrate_bps` updated for when VR resumes.
                        Ok(bitrate_bps)
                    } else {
                        session
                            .set_bitrate_bps(controller.clamp_bitrate_bps(bitrate_bps))
                            .and_then(|()| {
                                controller.set_bitrate_bps(bitrate_bps)?;
                                Ok(session.bitrate_bps())
                            })
                    };
                    let _ = reply.send(res);
                }
                HostCommand::SetDrs {
                    auto_enabled,
                    manual_scale_mille,
                    reply,
                } => {
                    let res = (|| -> Result<ServerFrameFeedbackMsg, String> {
                        if let Some(scale_raw) = manual_scale_mille {
                            let (scale, rec) = drs.set_manual_scale(scale_raw)?;
                            Ok(drs.apply_scale(
                                scale,
                                rec,
                                &mut session,
                                &controller,
                                conn.as_ref(),
                                dropped_late_frames,
                            ))
                        } else if let Some(enabled) = auto_enabled {
                            let (scale, rec) = drs.set_auto_enabled(enabled)?;
                            Ok(drs.apply_scale(
                                scale,
                                rec,
                                &mut session,
                                &controller,
                                conn.as_ref(),
                                dropped_late_frames,
                            ))
                        } else {
                            Ok(controller.current_feedback(0, dropped_late_frames))
                        }
                    })();
                    let _ = reply.send(res);
                }
                HostCommand::SetDrsBounds {
                    min_scale_mille,
                    max_scale_mille,
                    reply,
                } => {
                    let res = drs.set_bounds(min_scale_mille, max_scale_mille).map(|()| {
                        let scale = drs.controller.current_scale();
                        let rec = drs.controller.sampling_recommendation();
                        drs.apply_scale(
                            scale,
                            rec,
                            &mut session,
                            &controller,
                            conn.as_ref(),
                            dropped_late_frames,
                        )
                    });
                    let _ = reply.send(res);
                }
                HostCommand::SetResample { quality, reply } => {
                    drs.quality = quality;
                    let scale = drs.controller.current_scale();
                    let rec = drs.controller.sampling_recommendation();
                    let fb = drs.apply_scale(
                        scale,
                        rec,
                        &mut session,
                        &controller,
                        conn.as_ref(),
                        dropped_late_frames,
                    );
                    let _ = reply.send(Ok(fb));
                }
                HostCommand::SetSharpness { percent, reply } => {
                    drs.explicit_sharpness_percent = percent.min(100);
                    if !matches!(mode, HostMode::Desktop { .. }) {
                        session.set_explicit_sharpness(drs.explicit_sharpness_percent);
                    }
                    let _ = reply.send(Ok(()));
                }
                HostCommand::SswRecord { action, reply } => {
                    let refresh_hz = controller.active_config().refresh_millihz.div_ceil(1_000);
                    let optics = controller.headset_optics().map(|(_, optics)| optics);
                    let _ = reply.send(handle_ssw_record(
                        &mut ssw_recorder,
                        action,
                        refresh_hz,
                        optics,
                    ));
                }
                HostCommand::HsaaRecord { action, reply } => {
                    let refresh_hz = controller.active_config().refresh_millihz.div_ceil(1_000);
                    let _ = reply.send(handle_hsaa_record(&mut hsaa_recorder, action, refresh_hz));
                }
                HostCommand::SetFrameBudget { enabled, reply } => {
                    budget.set_enabled(enabled);
                    let _ = reply.send(Ok(()));
                }
                HostCommand::SetFineChroma { enabled, reply } => {
                    session.set_fine_chroma(enabled);
                    let _ = reply.send(Ok(()));
                }
                HostCommand::Jitter { action, reply } => {
                    if let JitterAction::Set(mode) = action {
                        drs.requested_jitter = mode;
                        jitter_applied_frames = 0;
                        jitter_unapplied_frames = 0;
                        let active_cfg = controller.active_config();
                        let cur_fb = controller.current_feedback(0, dropped_late_frames);
                        let effective = effective_jitter_mode(
                            drs.requested_jitter,
                            drs.quality,
                            cur_fb.recommended_eye_width,
                            cur_fb.recommended_eye_height,
                            active_cfg.eye_width,
                            active_cfg.eye_height,
                        );
                        controller.set_jitter_mode(effective);
                        if let Some(c) = conn.as_ref() {
                            let fb = controller.current_feedback(0, dropped_late_frames);
                            let _ = send_feedback_with_retry(c, fb);
                        }
                    }
                    let cur_fb = controller.current_feedback(0, dropped_late_frames);
                    let line = format_jitter_status(
                        drs.requested_jitter,
                        cur_fb.jitter_mode,
                        last_applied_jitter,
                        jitter_applied_frames,
                        jitter_unapplied_frames,
                        drs.quality,
                    );
                    let _ = reply.send(Ok(line));
                }
            }
        }

        if matches!(mode, HostMode::Desktop { .. }) {
            // DRS commands above may have set CAS; the desktop stays 1:1.
            session.set_sampling(SamplingFilter::Bypass, drs.quality, 0);
            session.set_explicit_sharpness(0);
            // The budget is for game frames.
            if session.supports_rc_bitrate() && session.rc_bitrate_bps() != session.bitrate_bps() {
                let _ = session.set_rc_bitrate_bps(session.bitrate_bps());
            }
        }

        // Synchronize encoder codec & negotiated headset refresh rate (`FX-4`)
        // before evaluating Desktop mode so desktop streams inherit the clamped rate.
        // Skip while a `StreamStart` is awaiting `StreamReady` so we never revert or
        // double-teardown an in-flight reconfiguration.
        if !controller.has_pending_reconfigure() {
            let desired_cfg = controller.active_config();
            if let Ok(target_codec) = vaapi_codec_for(desired_cfg.codec) {
                let desired_fmt = pixel_format_for_depth(desired_cfg.color_depth);
                let codec_changed = target_codec != session.codec();
                let fmt_changed = desired_fmt != session.pixel_format();
                let refresh_changed = desired_cfg.refresh_millihz != synced_refresh_millihz;
                // A headset that can (or cannot) undo the warp of the small
                // canvas connected.
                let coded_eye = desired_cfg.coded_eye();
                let sbs_w = coded_eye.0.saturating_mul(2);
                let size_changed = session.stream_extent() != (sbs_w, coded_eye.1);
                if !codec_changed
                    && !fmt_changed
                    && !refresh_changed
                    && !size_changed
                    && desired_cfg.bitrate_bps != session.bitrate_bps()
                {
                    // A headset with a lower (or higher) maximum connected.
                    match session.set_bitrate_bps(desired_cfg.bitrate_bps) {
                        Ok(()) => eprintln!(
                            "snail-server: encoder bitrate synced to {} Mbps",
                            desired_cfg.bitrate_bps / 1_000_000
                        ),
                        Err(err) => {
                            eprintln!("snail-server: encoder bitrate sync failed: {err}");
                        }
                    }
                }
                if codec_changed || fmt_changed || refresh_changed || size_changed {
                    let fps = desired_cfg.fps_num();
                    let reconf_res = match session.reconfigure_with_codec_and_format(
                        target_codec,
                        desired_fmt,
                        sbs_w,
                        coded_eye.1,
                        fps,
                        desired_cfg.bitrate_bps,
                    ) {
                        Ok(()) => Ok(()),
                        Err(err) if desired_fmt == PixelFormat::P010 => {
                            eprintln!(
                                "snail-server: 10-bit P010 sync failed ({err}); falling back to 8-bit NV12"
                            );
                            controller.force_eight_bit_fallback(desired_cfg.codec);
                            session.reconfigure_with_codec_and_format(
                                target_codec,
                                PixelFormat::Nv12,
                                sbs_w,
                                coded_eye.1,
                                fps,
                                desired_cfg.bitrate_bps,
                            )
                        }
                        Err(err) => Err(err),
                    };
                    if let Err(err) = reconf_res {
                        eprintln!("snail-server: encoder codec/refresh sync failed: {err}");
                    } else {
                        synced_refresh_millihz = desired_cfg.refresh_millihz;
                        if let HostMode::Desktop {
                            source_id, stream, ..
                        } = mode
                        {
                            mode = HostMode::Desktop {
                                source_id,
                                stream,
                                refresh_millihz: desired_cfg.refresh_millihz,
                            };
                        } else {
                            let _ = drs.rebase(
                                desired_cfg.eye_width,
                                desired_cfg.eye_height,
                                desired_cfg.refresh_millihz,
                                false,
                                &controller,
                            );
                        }
                        if let Some(active_conn) = conn.as_ref() {
                            let fb = controller.current_feedback(0, dropped_late_frames);
                            let _ = send_feedback_with_retry(active_conn, fb);
                        }
                        last_published_frame = None;
                        mailbox.request_idr();
                        eprintln!(
                            "snail-server: encoder synced to {:?} {}x{}@{}fps ({} mHz, profile={})",
                            session.codec(),
                            sbs_w,
                            coded_eye.1,
                            fps,
                            desired_cfg.refresh_millihz,
                            session.profile_name(),
                        );
                    }
                }
            }
        }

        // Desktop mode: while no VR application is connected and the
        // headset understands desktop content, stream the captured monitor.
        // While a VR application IS connected and the headset opened the
        // in-VR desktop overlay (`DESKTOP_OVERLAY_V1`), keep capturing the
        // monitor and composite it as a 3D quad over the stereo VR scene.
        let mut active_vr_desktop_quad: Option<OverlayRenderQuad> = None;
        if let (Some(capture), Some(desktop_config)) = (desktop.as_mut(), config.desktop.as_ref()) {
            let session_desktop = desktop_config.link.session_desktop();
            if !session_desktop {
                // A fresh headset connection with no VR app running must enter
                // desktop mode immediately rather than waiting on a stale grace
                // timer from a previous session.
                last_vr_disconnect_at = None;
            }
            let in_vr_reconnect_grace = conn.is_none()
                && matches!(mode, HostMode::Immersive)
                && last_vr_disconnect_at
                    .is_some_and(|at| at.elapsed() < desktop_config.vr_disconnect_grace);
            let vr_active = conn.is_some() || in_vr_reconnect_grace;
            let want_desktop = !vr_active && session_desktop;
            let want_vr_overlay = vr_active && desktop_config.link.overlay_visible();
            let layer_usable = vr_active
                && matches!(mode, HostMode::Immersive)
                && desktop_config.link.layer_usable();
            let want_layer = layer_usable && want_vr_overlay;
            let want_capture = want_desktop || want_vr_overlay;
            let refresh = desktop_refresh(
                controller.effective_refresh_millihz(immersive.refresh_millihz),
                Some(&*capture),
            );
            let base_max_fps = u16::try_from(refresh / 1_000).unwrap_or(u16::MAX).max(1);
            // The layer follows the headset rate (also used for encoder RC):
            // at half rate a moving cursor, scrolling or video judders on a
            // 72-120 Hz display. It only encodes when the desktop changes,
            // so a still screen costs nothing.
            let layer_fps = base_max_fps.max(LAYER_MIN_FPS);
            let max_fps = if want_layer || layer.is_some() {
                layer_fps
            } else {
                base_max_fps
            };
            capture.poll(
                &gpu,
                &mut CaptureTargets {
                    main: &mut session,
                    layer: layer.as_mut().map(LayerEncoder::session_mut),
                },
                want_capture.then(|| desktop_config.link.capture_fps(max_fps)),
            );
            if let Some(error) = capture.take_layer_import_failed() {
                eprintln!(
                    "snail-server: closing desktop layer after DMA-BUF import failure ({error}); compositing into the eyes"
                );
                layer = None;
                layer_dirty = false;
                layer_idr = false;
                layer_encode_errors = 0;
                desktop_config.link.set_layer(None);
                layer_retry_after = Some(Instant::now() + LAYER_RETRY_INTERVAL);
                layer_failed = true;
                comp_state.dirty = true;
            }
            // Open, resize or close the layer encoder to match what the
            // headset shows and the desktop settings.
            let current_layer_gen = desktop_config.link.layer_session_generation();
            let active_codec = controller.active_config().codec;
            let layer_codec =
                if active_codec == CodecId::AV1 && !desktop_config.link.layer_av1_allowed() {
                    controller
                        .resolve_codec_preference(CodecPreference::Auto)
                        .ok()
                } else {
                    Some(active_codec)
                };
            if layer_seen_gen != current_layer_gen {
                layer_seen_gen = current_layer_gen;
                layer_failed = false;
                layer_retry_after = None;
            }
            let keep_layer = layer_usable && (want_vr_overlay || !layer_failed);
            let layer_target = keep_layer
                .then(|| capture.selected_output())
                .flatten()
                .zip(layer_codec)
                .map(|(output, layer_codec)| {
                    let video = desktop_config.link.video_settings();
                    let size = layer_stream_size(output.width, output.height, video.target_height);
                    (output.crtc_id, size, video.bitrate_kbps, layer_codec)
                });
            let wanted_spec =
                layer_target.map(
                    |(source_id, (width, height), _, layer_codec)| LayerOpenSpec {
                        session_gen: current_layer_gen,
                        source_id,
                        codec: layer_codec,
                        width,
                        height,
                    },
                );
            if let Some(open_result) = layer_opener.poll_ready(wanted_spec) {
                match (open_result, layer_target) {
                    (Ok(mut encoder), Some((_, (width, height), bitrate_kbps, _))) => {
                        eprintln!(
                            "snail-server: desktop layer stream {} started: {width}x{height}@{layer_fps}fps {:?} {} Mbps",
                            encoder.config().stream_id.get(),
                            encoder.config().codec,
                            bitrate_kbps / 1_000
                        );
                        crate::open_trace::mark("encoder_ready", 2);
                        // The helper registers every buffer again, now into both encoders.
                        capture.restart(&mut CaptureTargets {
                            main: &mut session,
                            layer: Some(encoder.session_mut()),
                        });
                        last_desktop = None;
                        layer_dirty = false;
                        layer_idr = true;
                        layer_encode_errors = 0;
                        layer_session_gen = current_layer_gen;
                        desktop_config.link.set_layer(Some(encoder.config()));
                        layer = Some(encoder);
                        layer_retry_after = None;
                        layer_failed = false;
                    }
                    (Err(error), _) => {
                        eprintln!(
                            "snail-server: desktop layer unavailable, compositing into the eyes: {error}"
                        );
                        desktop_config.link.set_layer(None);
                        layer_retry_after = Some(Instant::now() + LAYER_RETRY_INTERVAL);
                        layer_failed = true;
                        comp_state.dirty = true;
                    }
                    _ => {}
                }
            }
            match (layer.as_mut(), layer_target) {
                (Some(encoder), Some((source_id, (width, height), bitrate_kbps, layer_codec)))
                    if layer_session_gen == current_layer_gen
                        && desktop_config.link.layer() == Some(encoder.config())
                        && encoder.config().source_id == source_id
                        && encoder.config().codec == layer_codec
                        && u32::from(encoder.config().width) == width
                        && u32::from(encoder.config().height) == height =>
                {
                    if encoder.bitrate_kbps() != bitrate_kbps {
                        match encoder.set_bitrate_kbps(bitrate_kbps) {
                            Ok(()) => eprintln!(
                                "snail-server: desktop layer bitrate {} Mbps",
                                bitrate_kbps / 1_000
                            ),
                            Err(error) => {
                                eprintln!("snail-server: desktop layer bitrate failed: {error}")
                            }
                        }
                    }
                }
                (_, Some((source_id, (width, height), bitrate_kbps, layer_codec)))
                    if layer_retry_after.is_none_or(|at| Instant::now() >= at) =>
                {
                    let codec_switched = layer
                        .as_ref()
                        .is_some_and(|enc| enc.config().codec != layer_codec);
                    if layer.take().is_some() {
                        layer_dirty = false;
                        layer_idr = false;
                        layer_encode_errors = 0;
                        desktop_config.link.set_layer(None);
                        if codec_switched {
                            // Give Quest time to process DesktopLayerStop and release
                            // the previous AMediaCodec before opening a new one.
                            layer_retry_after = Some(Instant::now() + Duration::from_millis(120));
                            comp_state.dirty = true;
                            continue;
                        }
                    }
                    if let Some(spec) = wanted_spec {
                        if !layer_opener.is_opening(spec) {
                            match controller.allocate_stream_id().and_then(|stream_id| {
                                layer_revision = layer_revision.wrapping_add(1).max(1);
                                Ok(snail_protocol::DesktopLayerConfig {
                                    stream_id,
                                    config_revision: layer_revision,
                                    initial_frame_id: FrameId::new(1),
                                    codec: layer_codec,
                                    width: u16::try_from(width).map_err(|e| e.to_string())?,
                                    height: u16::try_from(height).map_err(|e| e.to_string())?,
                                    source_id,
                                })
                            }) {
                                Ok(layer_config) => {
                                    crate::open_trace::mark("encoder_open", 2);
                                    layer_opener.start(
                                        spec,
                                        gpu.clone(),
                                        config.render_node.clone(),
                                        layer_config,
                                        u32::from(layer_fps),
                                        bitrate_kbps,
                                    );
                                }
                                Err(error) => {
                                    eprintln!(
                                        "snail-server: desktop layer unavailable, compositing into the eyes: {error}"
                                    );
                                    desktop_config.link.set_layer(None);
                                    layer_retry_after = Some(Instant::now() + LAYER_RETRY_INTERVAL);
                                    layer_failed = true;
                                    comp_state.dirty = true;
                                }
                            }
                        }
                    }
                }
                (Some(_), None) => {
                    layer = None;
                    layer_opener.cancel();
                    layer_dirty = false;
                    layer_idr = false;
                    layer_encode_errors = 0;
                    desktop_config.link.set_layer(None);
                    eprintln!("snail-server: desktop layer stream stopped");
                }
                (_, None) => {
                    layer_opener.cancel();
                }
                _ => {}
            }
            if !want_capture {
                // Its buffer was released with the capture, and an old picture
                // must never come back when the desktop is opened again.
                last_desktop = None;
                desktop_dirty = false;
            }
            let openings = desktop_config.link.overlay_openings();
            if !want_vr_overlay || openings != layer_openings {
                // The headset decodes each opening from a keyframe.
                layer_openings = openings;
                layer_dirty = false;
                layer_idr = layer.is_some();
            }
            let desired_desktop_bitrate_bps = desktop_config
                .link
                .video_settings()
                .bitrate_kbps
                .saturating_mul(1_000);
            let target = if want_desktop {
                capture.selected_output().map(|output| {
                    let video = desktop_config.link.video_settings();
                    HostMode::Desktop {
                        source_id: output.crtc_id,
                        stream: layer_stream_size(output.width, output.height, video.target_height),
                        refresh_millihz: refresh,
                    }
                })
            } else {
                None
            };
            let next = target.unwrap_or(HostMode::Immersive);
            if next != mode {
                let (eye_width, eye_height, refresh_millihz, bitrate_bps, content) = match next {
                    HostMode::Desktop {
                        source_id,
                        stream,
                        refresh_millihz,
                    } => (
                        stream.0 / 2,
                        stream.1,
                        refresh_millihz,
                        desired_desktop_bitrate_bps,
                        StreamContent::Desktop { source_id },
                    ),
                    HostMode::Immersive => (
                        immersive.eye_width,
                        immersive.eye_height,
                        immersive.refresh_millihz,
                        immersive.bitrate_bps,
                        StreamContent::Immersive,
                    ),
                };
                let effective_refresh = controller.effective_refresh_millihz(refresh_millihz);
                let switch_codec = controller
                    .resolve_codec_preference(immersive.codec)
                    .unwrap_or_else(|_| controller.active_config().codec);
                match apply_reconfigure(
                    &mut session,
                    &controller,
                    eye_width,
                    eye_height,
                    refresh_millihz,
                    bitrate_bps,
                    FrameId::new(next_frame_num),
                    config.standalone_preconfirmed,
                    content,
                    switch_codec,
                ) {
                    Ok(_) => {
                        eprintln!(
                            "snail-server: stream switched to {} ({}x{} @ {} mHz)",
                            match next {
                                HostMode::Desktop { .. } => "desktop",
                                HostMode::Immersive => "immersive",
                            },
                            eye_width * 2,
                            eye_height,
                            effective_refresh
                        );
                        mode = next;
                        if matches!(mode, HostMode::Desktop { .. }) {
                            desktop_bitrate_bps = bitrate_bps;
                        }
                        synced_refresh_millihz = effective_refresh;
                        capture.note_mode(matches!(mode, HostMode::Desktop { .. }));
                        last_published_frame = None;
                        mailbox.request_idr();
                        if !want_capture {
                            last_desktop = None;
                        }
                        desktop_dirty =
                            matches!(mode, HostMode::Desktop { .. }) && last_desktop.is_some();
                        if matches!(mode, HostMode::Desktop { .. }) {
                            session.set_sampling(SamplingFilter::Bypass, drs.quality, 0);
                            session.set_explicit_sharpness(0);
                        } else {
                            let _ = drs.rebase(
                                eye_width,
                                eye_height,
                                effective_refresh,
                                false,
                                &controller,
                            );
                            let scale = drs.controller.current_scale();
                            let rec = drs.controller.sampling_recommendation();
                            drs.apply_scale(
                                scale,
                                rec,
                                &mut session,
                                &controller,
                                conn.as_ref(),
                                dropped_late_frames,
                            );
                        }
                        if let Ok(mut guard) = report.lock() {
                            guard.desktop_switches = guard.desktop_switches.saturating_add(1);
                        }
                    }
                    Err(error) => {
                        eprintln!("snail-server: desktop stream switch failed: {error}");
                    }
                }
            } else if matches!(mode, HostMode::Desktop { .. })
                && desired_desktop_bitrate_bps != desktop_bitrate_bps
            {
                match session
                    .set_bitrate_bps(desired_desktop_bitrate_bps)
                    .and_then(|()| {
                        let applied = session.bitrate_bps();
                        controller.set_bitrate_bps(applied)?;
                        Ok(applied)
                    }) {
                    Ok(applied) => {
                        desktop_bitrate_bps = applied;
                        eprintln!(
                            "snail-server: desktop stream bitrate {} Mbps",
                            applied / 1_000_000
                        );
                    }
                    Err(error) => {
                        eprintln!("snail-server: desktop stream bitrate failed: {error}");
                    }
                }
            }
            if want_vr_overlay && matches!(mode, HostMode::Immersive) {
                if let Some(frame) = capture.take_frame() {
                    last_desktop = Some(frame);
                    if layer.is_some() {
                        layer_dirty = true;
                    } else {
                        comp_state.dirty = true;
                    }
                }
                if let Some(encoder) = layer.as_mut() {
                    // The headset shows the desktop on its own layer: encode
                    // only new desktop frames (or an IDR it asked for).
                    let link = &desktop_config.link;
                    if link.layer_frames().take_idr_request() {
                        layer_idr = true;
                    }
                    let pose = latest_pose_in_history(&pose_history);
                    let limit = mailbox.bitrate_limit();
                    let may_encode = encoder
                        .follow_network(limit, Instant::now())
                        .unwrap_or_else(|error| {
                            image_errors.report("desktop bitrate", &error);
                            true
                        })
                        && !(limit.is_some() && link.layer_frames().is_busy());
                    if let (true, Some(frame), Some(pose)) =
                        (may_encode && (layer_dirty || layer_idr), last_desktop, pose)
                    {
                        crate::open_trace::mark("layer_encode", 3);
                        match encoder.encode(&frame, &pose, layer_idr) {
                            Ok(layer_frame) => {
                                crate::open_trace::mark("layer_encoded", 3);
                                link.layer_frames().publish(layer_frame);
                                layer_dirty = false;
                                layer_idr = false;
                                layer_encode_errors = 0;
                                if let Ok(mut guard) = report.lock() {
                                    guard.layer_frames = guard.layer_frames.saturating_add(1);
                                }
                            }
                            Err(error) => {
                                layer_encode_errors = layer_encode_errors.saturating_add(1);
                                layer_idr = true;
                                eprintln!(
                                    "snail-server: desktop layer encode failed ({layer_encode_errors}): {error}"
                                );
                                if layer_encode_errors >= LAYER_MAX_ENCODE_ERRORS {
                                    eprintln!(
                                        "snail-server: closing desktop layer after repeated encode errors; compositing into the eyes"
                                    );
                                    layer = None;
                                    layer_dirty = false;
                                    layer_idr = false;
                                    layer_encode_errors = 0;
                                    link.set_layer(None);
                                    layer_retry_after = Some(Instant::now() + LAYER_RETRY_INTERVAL);
                                    layer_failed = true;
                                    comp_state.dirty = true;
                                }
                            }
                        }
                    }
                } else {
                    let overlay = desktop_config.link.overlay();
                    if overlay.visible {
                        if let Some(frame) = last_desktop {
                            active_vr_desktop_quad =
                                Some(resolve_desktop_overlay_quad(&overlay, &frame));
                        }
                    }
                }
            }
            if matches!(mode, HostMode::Desktop { .. }) {
                if let Some(frame) = capture.take_frame() {
                    last_desktop = Some(frame);
                    desktop_dirty = true;
                }
                // A still desktop sends nothing, but a lost or new stream
                // needs a keyframe of what is on screen now.
                if last_published_frame.is_none()
                    || mailbox.wants_recovery()
                    || mailbox.take_idr_request()
                {
                    if last_published_frame.is_some() && !mailbox.wants_recovery() {
                        mailbox.request_idr();
                    }
                    desktop_dirty |= last_desktop.is_some();
                }
                if let (true, Some(frame)) = (desktop_dirty, last_desktop) {
                    let latest_seq = latest_pose_in_history(&pose_history).map(|p| p.sequence);
                    let backoff_active = last_desktop_fail_at
                        .is_some_and(|at| at.elapsed() < Duration::from_millis(25))
                        && last_desktop_fail_pose_seq == latest_seq;
                    if !backoff_active {
                        let encoded = encode_desktop_frame(
                            &frame,
                            &mut session,
                            &mut loss_answer,
                            &controller,
                            &mailbox,
                            &pose_history,
                            &controllers_latest,
                            &mut next_frame_num,
                            &mut last_confirmed_rev,
                            &mut last_published_frame,
                            &mut dropped_late_frames,
                            config.min_send_lead_ms,
                            &report,
                            &latency,
                        );
                        if encoded {
                            desktop_dirty = false;
                            last_desktop_fail_pose_seq = None;
                            last_desktop_fail_at = None;
                        } else {
                            last_desktop_fail_pose_seq = latest_seq;
                            last_desktop_fail_at = Some(Instant::now());
                        }
                    }
                }
            }
        }

        // 3. Accept incoming Canal B client when disconnected.
        if conn.is_none() {
            match listener.accept() {
                Ok(c) => {
                    let _ = c.set_nonblocking(true);
                    drs.on_client_connected(&controller);
                    drs.set_ssw_mode(
                        mailbox.ssw_mode().index(),
                        mailbox.ssw_active(),
                        &controller,
                    );
                    // When switching from Desktop to Immersive, defer initial feedback
                    // until the immersive stream config is active (top of the loop) so
                    // newly connected VR clients never read transient desktop dimensions.
                    if !matches!(mode, HostMode::Desktop { .. }) {
                        let fb = controller.current_feedback(0, dropped_late_frames);
                        let _ = send_feedback_with_retry(&c, fb);
                    }
                    sent_initial_pacing = false;
                    sent_optics_revision = 0;
                    last_optics_send_attempt = None;
                    if let Some((rev, optics)) = controller.headset_optics() {
                        if send_optics_with_retry(&c, ServerOpticsMsg { optics }) {
                            sent_optics_revision = rev;
                        } else {
                            last_optics_send_attempt = Some((rev, Instant::now()));
                        }
                    }
                    client_pid.store(c.peer_pid().unwrap_or(0), Ordering::Release);
                    conn = Some(c);
                    last_vr_disconnect_at = None;
                    client_connected.store(true, Ordering::Release);
                    last_published_frame = None;
                    mailbox.request_idr();
                    last_submit_at = None;
                    if let Ok(mut guard) = report.lock() {
                        guard.connections = guard.connections.saturating_add(1);
                    }
                    if matches!(mode, HostMode::Desktop { .. }) {
                        // Switch to the immersive stream (top of the loop)
                        // before reading any eye into the desktop stream.
                        continue;
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {}
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        let Some(active_conn) = conn.as_ref() else {
            if let Some(spectator) = spectator.as_mut() {
                spectator.poll_idle();
            }
            thread::sleep(Duration::from_millis(1));
            continue;
        };

        let cur_phase_sync = mailbox.phase_sync();
        if active_conn.peer_supports_pacing()
            && (!sent_initial_pacing || cur_phase_sync != last_phase_sync)
        {
            sent_initial_pacing = true;
            last_phase_sync = cur_phase_sync;
            let pacing = build_server_pacing(
                &mailbox,
                &controller,
                latest_pose_in_history(&pose_history).as_ref(),
                &latency,
            );
            let _ = active_conn.send_pacing(pacing, true);
        }
        if drs.set_ssw_mode(
            mailbox.ssw_mode().index(),
            mailbox.ssw_active(),
            &controller,
        ) {
            let fb = controller.current_feedback(0, dropped_late_frames);
            let _ = send_feedback_with_retry(active_conn, fb);
            if active_conn.peer_supports_pacing() {
                let pacing = build_server_pacing(
                    &mailbox,
                    &controller,
                    latest_pose_in_history(&pose_history).as_ref(),
                    &latency,
                );
                let _ = active_conn.send_pacing(pacing, true);
                sent_initial_pacing = true;
            }
        }
        if let Some((rev, optics)) = controller.headset_optics() {
            let cooldown_active = last_optics_send_attempt.is_some_and(|(attempted_rev, at)| {
                attempted_rev == rev && at.elapsed() < OPTICS_SEND_RETRY_COOLDOWN
            });
            if rev != sent_optics_revision && !cooldown_active {
                if send_optics_with_retry(active_conn, ServerOpticsMsg { optics }) {
                    sent_optics_revision = rev;
                    last_optics_send_attempt = None;
                } else {
                    last_optics_send_attempt = Some((rev, Instant::now()));
                }
            }
        }

        // 4. Drain all queued Canal B messages (`FX-3`), applying every non-eye
        // registration/overlay update in order while composing & encoding ONLY
        // the latest complete `(L, R)` eye pair.
        let batch = drain_frame_ipc_messages(
            active_conn,
            &mut pending_left,
            &mut pending_right,
            |control_msg| match control_msg {
                FrameClientMessage::RegisterImage { msg, dmabuf_fd } => {
                    if let Some(spectator) = spectator.as_mut() {
                        if let Ok(dup) = dmabuf_fd.try_clone() {
                            spectator.on_register(&msg, dup);
                        } else {
                            spectator.on_unregister(msg.image_id);
                        }
                    }
                    match session.register_image(&msg, dmabuf_fd) {
                        Ok(_) => {
                            if let Ok(mut guard) = report.lock() {
                                guard.registered_images = guard.registered_images.saturating_add(1);
                            }
                        }
                        Err(error) => image_errors.report("image registration", &error),
                    }
                }
                FrameClientMessage::UnregisterImage(msg) => {
                    if let Some(spectator) = spectator.as_mut() {
                        spectator.on_unregister(msg.image_id);
                    }
                    if session.unregister_image(msg.image_id).unwrap_or(false) {
                        if let Ok(mut guard) = report.lock() {
                            guard.unregistered_images = guard.unregistered_images.saturating_add(1);
                        }
                    }
                }
                FrameClientMessage::UploadRawImage { msg, rgba_fd } => {
                    if let Ok(bytes) = read_raw_rgba_fd(rgba_fd, msg.mem_size) {
                        match session.upload_raw_rgba(msg.image_id, msg.width, msg.height, &bytes) {
                            Ok(_) => {
                                comp_state.dirty = true;
                                if let Ok(mut guard) = report.lock() {
                                    guard.registered_images =
                                        guard.registered_images.saturating_add(1);
                                }
                            }
                            Err(error) => image_errors.report("raw image upload", &error),
                        }
                    }
                }
                FrameClientMessage::OverlayLayer(msg) => {
                    let idx = usize::from(msg.slot);
                    if idx < comp_state.overlays.len() {
                        comp_state.overlays[idx] = msg.visible.then_some(msg);
                        comp_state.dirty = true;
                    }
                }
                FrameClientMessage::CompositorVisuals(msg) => {
                    comp_state.visuals = msg;
                    comp_state.dirty = true;
                }
                FrameClientMessage::SubmitEye { .. } => {}
            },
        );
        let mut progressed = batch.progressed;
        if batch.submitted_eyes > 0 || batch.stale_pairs_dropped > 0 {
            if let Ok(mut guard) = report.lock() {
                guard.submitted_eyes = guard.submitted_eyes.saturating_add(batch.submitted_eyes);
                guard.stale_eye_pairs_dropped = guard
                    .stale_eye_pairs_dropped
                    .saturating_add(batch.stale_pairs_dropped);
            }
        }
        if !batch.disconnected {
            for released_id in batch.released_stale_image_ids {
                let fb = controller.current_feedback(released_id, dropped_late_frames);
                let _ = send_feedback_with_retry(active_conn, fb);
            }
        }
        if batch.disconnected {
            conn = None;
            last_vr_disconnect_at = Some(Instant::now());
            client_connected.store(false, Ordering::Release);
            comp_state = HostCompositorState::default();
            if let Some(spectator) = spectator.as_mut() {
                spectator.on_disconnect();
            }
        } else if let Some(((l_msg, l_fd), (r_msg, r_fd))) = batch.latest_pair {
            let applied = if l_msg.jitter_mode == r_msg.jitter_mode {
                l_msg.jitter_mode
            } else {
                JitterMode::Off
            };
            last_applied_jitter = applied;
            if controller
                .current_feedback(0, dropped_late_frames)
                .jitter_mode
                != JitterMode::Off
            {
                if applied != JitterMode::Off {
                    jitter_applied_frames = jitter_applied_frames.saturating_add(1);
                } else {
                    jitter_unapplied_frames = jitter_unapplied_frames.saturating_add(1);
                }
            }
            comp_state.last_eyes = Some((l_msg, r_msg));
            comp_state.last_eye_at = Some(Instant::now());
            comp_state.dirty = false;
            let source_time = SystemMonotonicClock
                .now()
                .unwrap_or_else(|_| TimestampNs::new(snail_core::ClockDomain::Pc, 1));
            let inter_frame_gap_ns = last_submit_at
                .replace(Instant::now())
                .map(|prev| u64::try_from(prev.elapsed().as_nanos()).unwrap_or(u64::MAX));
            budget.observe_gap(inter_frame_gap_ns);
            let (lookup_res, used_fallback) =
                lookup_render_pose(&pose_history, l_msg.pose_sequence, |seq| {
                    pose_slot.head_pose_by_sequence(seq)
                });
            let stale_space_frame = lookup_res.is_some_and(|pose| {
                last_pose_gen.is_some_and(|cur| pose.reference_space_generation != cur)
            });
            let lookup_res = if stale_space_frame {
                record_admission_drop(&report, AdmissionError::SourceChanged);
                mailbox.request_idr();
                None
            } else {
                lookup_res
            };
            if used_fallback && !stale_space_frame {
                if let Ok(mut guard) = report.lock() {
                    guard.pose_history_fallbacks = guard.pose_history_fallbacks.saturating_add(1);
                }
            }
            if let Some(prepared) = prepare_encode_frame(
                lookup_res,
                &controllers_latest,
                &controller,
                &mailbox,
                source_time,
                config.min_send_lead_ms,
                game_frame_policy(mailbox.late_frames()),
                &report,
            ) {
                if last_confirmed_rev != Some(prepared.confirmed_rev) {
                    last_confirmed_rev = Some(prepared.confirmed_rev);
                    last_published_frame = None;
                    last_published_pose_gen = None;
                    mailbox.request_idr();
                }
                let fid = FrameId::new(next_frame_num);
                next_frame_num = next_frame_num.saturating_add(1);
                let gen_changed = last_published_pose_gen
                    .is_some_and(|prev| prev != prepared.pose.reference_space_generation);
                if gen_changed {
                    mailbox.request_idr();
                }
                let answer = loss_answer.next(&mut session, &mailbox, last_published_frame);
                let live_optics_entry = controller.headset_optics();
                let live_optics = live_optics_entry.map(|(_, o)| o);
                let mut params = comp_state.build_render_params(
                    &prepared.pose.head.pose,
                    &controllers_latest,
                    !comp_state.visuals.rendering_suspended,
                    live_optics,
                );
                if let Some(quad) = active_vr_desktop_quad {
                    append_desktop_overlay(&mut params, quad);
                }
                let spatial_changed = last_hsaa_spatial_rev
                    .replace(prepared.spatial_revision)
                    .is_some_and(|prev| prev != prepared.spatial_revision);
                let gap_reset = inter_frame_gap_ns.is_some_and(|gap| gap > HSAA_GAP_RESET_NS);
                params.hsaa_reset = spatial_changed || gap_reset || gen_changed;
                let encode_started = Instant::now();
                if !mailbox.ssw_active() || gen_changed {
                    ssw.chain.clear();
                }
                let ssw_frame = mailbox
                    .ssw_active()
                    .then(|| ssw_frame_of(&prepared, fid, mailbox.ssw_depth_active()));
                let mut ssw_submitted = None;
                let foveation = controller.active_config().foveation;
                session.set_foveation(foveation);
                session.set_narrow(mailbox.is_limited());
                if session.supports_rc_bitrate() {
                    let rate = StreamRate {
                        bitrate_bps: mailbox.limited_bitrate(session.bitrate_bps()),
                        fps_num: session.fps_num(),
                        saving: controller.vr_fps_capped(),
                    };
                    let current = session.rc_bitrate_bps();
                    if let Some(rate) = budget.next_rate(rate, current, encode_started) {
                        if let Err(error) = session.set_rc_bitrate_bps(rate) {
                            image_errors.report("frame budget", &error);
                        }
                    }
                }
                match session.compose_and_encode_composited_gop_with_seed(
                    Some(&l_msg),
                    Some(&r_msg),
                    l_fd,
                    r_fd,
                    fid,
                    source_time,
                    &params,
                    true,
                    answer == Answer::Keyframe,
                    // The estimator works on the GPU while the
                    // media engine encodes this frame.
                    |luma, hsaa_seed| {
                        if let Some(frame) = ssw_frame {
                            ssw_submitted = ssw.submit(
                                &gpu,
                                luma,
                                frame,
                                live_optics_entry,
                                hsaa_seed,
                                foveation,
                                mailbox.ssw_hands_active(),
                            );
                        }
                    },
                ) {
                    Ok((au, timings)) => {
                        if jitter_must_stop(
                            &mut jitter_unreconstructed,
                            last_applied_jitter != JitterMode::Off,
                            session.scene_without_hsaa(),
                        ) {
                            eprintln!(
                                "warning: jitter turned off: HSAA is not reconstructing these frames"
                            );
                            drs.requested_jitter = JitterMode::Off;
                            controller.set_jitter_mode(JitterMode::Off);
                            let fb = controller.current_feedback(0, dropped_late_frames);
                            let _ = send_feedback_with_retry(active_conn, fb);
                            jitter_unreconstructed = 0;
                        }
                        let elapsed_u64 =
                            u64::try_from(encode_started.elapsed().as_nanos()).unwrap_or(u64::MAX);
                        observe_encode_timings(
                            &latency,
                            timings,
                            elapsed_u64,
                            Some((&l_msg, &r_msg)),
                            source_time,
                        );
                        let timing_fb = RenderTimingFeedback {
                            gpu_render_ns: (r_msg.render_work_ns > 0)
                                .then_some(r_msg.render_work_ns),
                            cpu_submit_ns: None,
                            encode_ns: elapsed_u64,
                            deadline_missed: r_msg.deadline_missed,
                        };
                        drs.set_ssw_mode(
                            mailbox.ssw_mode().index(),
                            mailbox.ssw_active(),
                            &controller,
                        );
                        drs.observe_frame(
                            timing_fb,
                            inter_frame_gap_ns,
                            &mut session,
                            &controller,
                            Some(active_conn),
                            dropped_late_frames,
                        );
                        budget.observe_frame(au.bytes.len());
                        let budget_stats = (encode_started >= next_budget_report).then(|| {
                            next_budget_report = encode_started + BUDGET_REPORT_INTERVAL;
                            let decode = latency.lock().ok().and_then(|lat| lat.quest_decode());
                            if let Some(decode) = decode {
                                budget.observe_decode(decode);
                            }
                            budget.stats()
                        });
                        if let Ok(mut guard) = report.lock() {
                            if let Some(stats) = budget_stats {
                                guard.video = stats;
                            }
                            guard.encoded_frames = guard.encoded_frames.saturating_add(1);
                            guard.encoded_bytes =
                                guard.encoded_bytes.saturating_add(au.bytes.len() as u64);
                            guard.drs = Some(drs.telemetry.snapshot());
                            guard.sampling = session.sampling_stats();
                        }
                        let publish_codec = session_video_codec(&session);
                        let publish_now = SystemMonotonicClock.now().unwrap_or(source_time);
                        let independent =
                            matches!(au.dependency, AccessUnitDependency::Independent);
                        let published = finish_publish_prepared(
                            &prepared,
                            publish_codec,
                            au,
                            answer,
                            &mut last_published_frame,
                            &mailbox,
                            publish_now,
                            config.min_send_lead_ms,
                            &report,
                        );
                        if published {
                            last_published_pose_gen =
                                Some(prepared.pose.reference_space_generation);
                        } else {
                            dropped_late_frames = dropped_late_frames.saturating_add(1);
                        }
                        crate::open_trace::mark(
                            if active_vr_desktop_quad.is_some() {
                                "eyes_flat"
                            } else {
                                "eyes"
                            },
                            12,
                        );
                        // Streamers: the stable view of this frame, before the
                        // game is told it may reuse the eye images.
                        if let Some(spectator) = spectator.as_mut() {
                            spectator.on_frame(
                                &l_msg,
                                prepared.pose.head.pose.orientation,
                                source_time.as_nanos(),
                            );
                        }
                        if let Some(recorder) = hsaa_recorder.as_mut() {
                            let active_cfg = controller.active_config();
                            record_hsaa_frame(
                                recorder,
                                &mut session,
                                &l_msg,
                                &r_msg,
                                &prepared,
                                &params,
                                [active_cfg.eye_width, active_cfg.eye_height],
                                fid,
                                timings.vk_shader_gpu_ns.unwrap_or(0),
                                timings.vaapi_encode_ns,
                                drs.quality.as_str(),
                            );
                        }
                        let fb = controller.current_feedback(r_msg.image_id, dropped_late_frames);
                        let _ = send_feedback_with_retry(active_conn, fb);
                        if active_conn.peer_supports_pacing() {
                            let pacing = build_server_pacing(
                                &mailbox,
                                &controller,
                                latest_pose_in_history(&pose_history)
                                    .as_ref()
                                    .or(Some(&prepared.pose)),
                                &latency,
                            );
                            let _ = active_conn.send_pacing(pacing, true);
                            sent_initial_pacing = true;
                        }
                        if let Some(estimating) = ssw_submitted {
                            let field = if estimating {
                                ssw.collect(
                                    independent,
                                    snail_ssw::field_budget_kbps(
                                        mailbox.ssw_budget_kbps(),
                                        session.bitrate_bps(),
                                    ),
                                    prepared.spatial_revision,
                                    published.then_some(&mailbox),
                                )
                            } else {
                                ssw.wait_priming();
                                None
                            };
                            if published {
                                if let Some(field) = field {
                                    mailbox.try_publish_motion(field);
                                }
                            } else {
                                // The headset will not have this
                                // frame (including a priming frame):
                                // never use it as `prev`.
                                ssw.chain.clear();
                                ssw.stats.unpublished += 1;
                            }
                            if let Ok(mut guard) = report.lock() {
                                guard.ssw = ssw.stats;
                            }
                        }
                        // After the frame is on its way: the readback
                        // only delays the next one.
                        if let Some(recorder) = ssw_recorder.as_mut() {
                            let sequence = prepared.pose.sequence;
                            let controllers = controller_history
                                .iter()
                                .find(|(s, _)| *s == sequence)
                                .map(|(_, both)| *both);
                            record_ssw_frame(recorder, &mut session, &prepared, controllers, fid);
                        }
                    }
                    Err(error) => {
                        compose_errors.report("frame compose/encode", &error);
                        if ssw_submitted.is_some() {
                            ssw.discard_and_clear();
                        }
                        mailbox.request_idr();
                        if let Ok(mut guard) = report.lock() {
                            guard.encode_errors = guard.encode_errors.saturating_add(1);
                            guard.ssw = ssw.stats;
                        }
                    }
                }
            } else {
                if !stale_space_frame {
                    dropped_late_frames = dropped_late_frames.saturating_add(1);
                }
                let fb = controller.current_feedback(r_msg.image_id, dropped_late_frames);
                let _ = send_feedback_with_retry(active_conn, fb);
            }
        }

        // 5. While scene Submit() stalls (e.g., world load/fade/overlay), keep Quest rendered cleanly.
        let active_cfg = controller.active_config();
        let idle_period = Duration::from_nanos(
            (1_000_000_000_000_u64 / u64::from(active_cfg.refresh_millihz.max(30_000)))
                .max(16_000_000),
        );
        let eye_stalled = pending_left.is_none()
            && pending_right.is_none()
            && comp_state
                .last_eye_at
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(60));
        let ready_for_idle = comp_state.dirty
            || comp_state
                .last_idle_encode_at
                .is_none_or(|t| t.elapsed() >= idle_period);
        if (comp_state.has_active_layers() || active_vr_desktop_quad.is_some())
            && eye_stalled
            && ready_for_idle
        {
            if let Some(latest_pose) = latest_pose_in_history(&pose_history) {
                if controller
                    .confirmed_stream()
                    .is_some_and(|(_, rev)| rev == active_cfg.config_revision)
                {
                    // Behind a finished fade the old eyes only make this frame late.
                    let reusable_eyes = (!comp_state.scene_is_hidden()
                        && comp_state
                            .last_eye_at
                            .is_some_and(|t| t.elapsed() < Duration::from_millis(200)))
                    .then_some(comp_state.last_eyes)
                    .flatten()
                    .filter(|&(l, r)| {
                        session.has_image(l.image_id) && session.has_image(r.image_id)
                    });
                    let (opt_l, opt_r, pose_for_meta) = if let Some((l, r)) = reusable_eyes {
                        let (matched, used_fallback) =
                            lookup_render_pose(&pose_history, l.pose_sequence, |seq| {
                                pose_slot.head_pose_by_sequence(seq)
                            });
                        if used_fallback {
                            if let Ok(mut guard) = report.lock() {
                                guard.pose_history_fallbacks =
                                    guard.pose_history_fallbacks.saturating_add(1);
                            }
                        }
                        (Some(l), Some(r), matched.unwrap_or(latest_pose))
                    } else {
                        (None, None, latest_pose)
                    };
                    let live_optics = controller.headset_optics().map(|(_, o)| o);
                    let mut params = comp_state.build_render_params(
                        &pose_for_meta.head.pose,
                        &controllers_latest,
                        opt_l.is_some() && opt_r.is_some(),
                        live_optics,
                    );
                    if let Some(quad) = active_vr_desktop_quad {
                        append_desktop_overlay(&mut params, quad);
                    }
                    let source_time = SystemMonotonicClock
                        .now()
                        .unwrap_or_else(|_| TimestampNs::new(snail_core::ClockDomain::Pc, 1));
                    comp_state.last_idle_encode_at = Some(Instant::now());
                    comp_state.dirty = false;
                    if let Some(prepared) = prepare_encode_frame(
                        Some(pose_for_meta),
                        &controllers_latest,
                        &controller,
                        &mailbox,
                        source_time,
                        config.min_send_lead_ms,
                        // The same eyes again are worth nothing late.
                        live_pcvr_policy().into(),
                        &report,
                    ) {
                        if last_confirmed_rev != Some(prepared.confirmed_rev) {
                            last_confirmed_rev = Some(prepared.confirmed_rev);
                            last_published_frame = None;
                            mailbox.request_idr();
                        }
                        let fid = FrameId::new(next_frame_num);
                        next_frame_num = next_frame_num.saturating_add(1);
                        let answer = loss_answer.next(&mut session, &mailbox, last_published_frame);
                        let idle_encode_started = Instant::now();
                        session.set_foveation(controller.active_config().foveation);
                        session.set_narrow(mailbox.is_limited());
                        let rate = mailbox.limited_bitrate(session.rc_bitrate_bps());
                        follow_rate(&mut session, rate);
                        match session.compose_and_encode_composited_gop(
                            opt_l.as_ref(),
                            opt_r.as_ref(),
                            None,
                            None,
                            fid,
                            source_time,
                            &params,
                            true,
                            answer == Answer::Keyframe,
                        ) {
                            Ok((au, timings)) => {
                                let idle_encode_u64 =
                                    u64::try_from(idle_encode_started.elapsed().as_nanos())
                                        .unwrap_or(u64::MAX);
                                observe_encode_timings(
                                    &latency,
                                    timings,
                                    idle_encode_u64,
                                    None,
                                    source_time,
                                );
                                if let Ok(mut guard) = report.lock() {
                                    guard.encoded_frames = guard.encoded_frames.saturating_add(1);
                                    guard.encoded_bytes =
                                        guard.encoded_bytes.saturating_add(au.bytes.len() as u64);
                                    guard.sampling = session.sampling_stats();
                                }
                                let publish_codec = session_video_codec(&session);
                                let publish_now = SystemMonotonicClock.now().unwrap_or(source_time);
                                let published = finish_publish_prepared(
                                    &prepared,
                                    publish_codec,
                                    au,
                                    answer,
                                    &mut last_published_frame,
                                    &mailbox,
                                    publish_now,
                                    config.min_send_lead_ms,
                                    &report,
                                );
                                if !published {
                                    dropped_late_frames = dropped_late_frames.saturating_add(1);
                                } else {
                                    // An idle frame replaces the last frame on the headset.
                                    ssw.chain.clear();
                                }
                            }
                            Err(error) => {
                                compose_errors.report("idle frame compose/encode", &error);
                                mailbox.request_idr();
                                if let Ok(mut guard) = report.lock() {
                                    guard.encode_errors = guard.encode_errors.saturating_add(1);
                                }
                            }
                        }
                    } else {
                        dropped_late_frames = dropped_late_frames.saturating_add(1);
                    }
                    progressed = true;
                }
            }
        }

        if !progressed {
            if let Some(ref c) = conn {
                let _ = c.poll_readable(1);
            }
        }
    }
}

/// SSW motion estimation on the frame thread (plan PR-6): the GPU
/// estimator, built for the current stream size, and the frame chain.
#[derive(Default)]
struct HostSsw {
    estimator: Option<GpuMotionEstimator>,
    /// SBS stream extent the estimator was built for.
    extent: (u32, u32),
    /// Headset optics revision the estimator was built for (`0` = defaults).
    optics_rev: u64,
    chain: SswChain,
    stats: SswSendStats,
    /// Stream extent at which the estimator failed; it is not retried for
    /// that size (a resize tries again).
    failed_at: Option<(u32, u32)>,
    /// The eyes as encoded.
    eyes: Option<[EyeIntrinsics; 2]>,
    /// Distance between them, when `estimator` finds depth.
    depth_ipd_m: Option<f32>,
    /// Depth failed for this estimator; motion goes on without it.
    depth_failed: bool,
    foveation: Option<FoveationParams>,
    /// Where the controllers were, for the hands of the fields.
    path: snail_ssw::ControllerPath,
    /// Started with the first field that has hands to look for.
    hands: Option<HandWorker>,
    hands_failed: bool,
}

impl HostSsw {
    /// Submits frame N between composition and encoding. Returns `None` if
    /// skipped/failed, `Some(false)` when priming, `Some(true)` when an
    /// estimate is coming.
    #[allow(clippy::too_many_arguments)]
    fn submit(
        &mut self,
        gpu: &GpuDevice,
        luma: &ImportedDmaBufImage,
        frame: SswFrame,
        live_optics: Option<(u64, snail_core::HeadsetOptics)>,
        hsaa_seed: Option<snail_gpu::HsaaMotionSeed>,
        foveation: Option<FoveationParams>,
        hands: bool,
    ) -> Option<bool> {
        let extent = (luma.width, luma.height);
        let optics_rev = live_optics.map_or(0, |(rev, _)| rev);
        if self.failed_at == Some(extent) {
            return None;
        }
        if self.estimator.is_none() || self.extent != extent || self.optics_rev != optics_rev {
            self.chain.clear();
            self.estimator = None;
            let (eye_w, eye_h) = ((luma.width / 4) as usize, (luma.height / 2) as usize);
            let defaults = CompositorRenderParams::default();
            let (left_fov_tan, right_fov_tan) = live_optics.map_or(
                (defaults.left_fov_tan, defaults.right_fov_tan),
                |(_, optics)| (optics.left_fov_tan(), optics.right_fov_tan()),
            );
            let eye = |t: [f32; 4]| EyeIntrinsics {
                tan_left: t[0],
                tan_right: t[1],
                tan_up: t[2],
                tan_down: t[3],
                width: eye_w,
                height: eye_h,
            };
            let config = EstimatorConfig {
                scan: Scan::Parallel,
                ..EstimatorConfig::default()
            }
            .fitting(2, eye_w, eye_h);
            let eyes = [eye(left_fov_tan), eye(right_fov_tan)];
            self.eyes = Some(eyes);
            self.depth_ipd_m = None;
            self.depth_failed = false;
            match GpuMotionEstimator::new(gpu, &eyes, config) {
                Ok(estimator) => {
                    self.estimator = Some(estimator);
                    self.extent = extent;
                    self.optics_rev = optics_rev;
                    self.failed_at = None;
                }
                Err(error) => {
                    self.fail(extent, &error.to_string());
                    return None;
                }
            }
        }
        let reset = self.chain.begin(frame);
        let estimator = self.estimator.as_mut()?;
        // Depth needs the real distance between the eyes.
        let missing = frame.position.is_some() && self.depth_ipd_m.is_none() && !self.depth_failed;
        if let (true, Some((_, optics))) = (missing, live_optics) {
            match estimator.enable_depth(DepthConfig::default(), optics.ipd_meters) {
                Ok(()) => self.depth_ipd_m = Some(optics.ipd_meters),
                Err(error) => {
                    self.depth_failed = true;
                    eprintln!("SSW: motion without depth: {error}");
                }
            }
        }
        self.foveation = foveation;
        estimator.set_foveation(foveation);
        if let Err(error) = estimator.keep_halves(hands && !self.hands_failed) {
            self.hands_failed = true;
            eprintln!("SSW: fields without hands: {error}");
        }
        // `seed_hsaa` in `ssw_motion.comp` maps linear HSAA vectors into
        // encoded (foveated) space via `unwarp_axis` / `warp_axis`.
        if reset {
            estimator.reset();
            self.stats.resets += 1;
        }
        match estimator.submit_sbs_luma_seeded(
            luma,
            HeadPose {
                orientation: frame.orientation,
                position: frame.position,
            },
            self.chain.temporal(),
            hsaa_seed,
        ) {
            Ok(estimating) => Some(estimating),
            Err(error) => {
                self.fail(extent, &error.to_string());
                None
            }
        }
    }

    /// Waits for a priming-only GPU submission so the NV12 luma plane is no
    /// longer read before any subsequent reuse or reconfigure.
    fn wait_priming(&mut self) {
        if let Some(estimator) = self.estimator.as_mut() {
            if let Err(error) = estimator.collect() {
                self.fail(self.extent, &error.to_string());
            }
        }
    }

    /// Waits for any pending GPU submission and breaks the frame chain after
    /// an encode failure.
    fn discard_and_clear(&mut self) {
        self.wait_priming();
        self.chain.clear();
    }

    /// Collects the estimate of the frame submitted last and builds its field.
    /// With hands to look for, their thread finishes the field and gives it to
    /// `mailbox` (`None`: the headset will not have the frame).
    fn collect(
        &mut self,
        keyframe: bool,
        budget_kbps: u32,
        spatial_revision: u64,
        mailbox: Option<&LiveVideoMailbox>,
    ) -> Option<LiveMotionField> {
        self.count_hands();
        let estimator = self.estimator.as_mut()?;
        match estimator.collect() {
            Ok(Some((estimate, timing))) => {
                self.stats
                    .record_timing(timing.gpu_ns, timing.depth_ns, timing.wall_ns);
                let depth = estimator.take_depth();
                let halves = estimator.take_halves();
                let depth = match (depth, self.eyes, self.depth_ipd_m) {
                    (Some(depth), Some(eyes), Some(ipd_m)) => Some(SeenDepth {
                        depth,
                        eyes,
                        ipd_m,
                        foveation: self.foveation,
                    }),
                    _ => None,
                };
                let scene_cut = estimate.scene_cut;
                let job =
                    self.chain
                        .prepare(estimate, depth, keyframe, budget_kbps, spatial_revision);
                let result = match (job, halves, mailbox) {
                    (Err(skip), ..) => Err(skip),
                    (Ok(job), Some(halves), Some(mailbox)) if job.depth().is_some() => {
                        match self.find_hands(job, halves, mailbox) {
                            Ok(()) => return None,
                            Err(job) => job.build(|_, _, _, _| None),
                        }
                    }
                    (Ok(job), ..) => job.build(|_, _, _, _| None),
                };
                let facts = result.as_ref().map(LiveMotionField::facts);
                self.stats.record(&facts.map_err(|skip| *skip), scene_cut);
                result.ok()
            }
            Ok(None) => None,
            Err(error) => {
                self.fail(self.extent, &error.to_string());
                None
            }
        }
    }

    /// Gives a field to the thread that finds the hands, or back if it cannot.
    fn find_hands(
        &mut self,
        job: FieldJob,
        halves: [snail_ssw::Plane; 2],
        mailbox: &LiveVideoMailbox,
    ) -> Result<(), Box<FieldJob>> {
        if self.hands.is_none() && !self.hands_failed {
            let publisher = mailbox.clone();
            match HandWorker::start(move |field| {
                publisher.try_publish_motion(field);
            }) {
                Ok(worker) => self.hands = Some(worker),
                Err(error) => {
                    self.hands_failed = true;
                    eprintln!("SSW: fields without hands: {error}");
                }
            }
        }
        let Some(worker) = &self.hands else {
            return Err(Box::new(job));
        };
        let input = HandInput {
            halves,
            path: self.path.clone(),
            panels: mailbox.ssw_panels_active(),
        };
        let sent = worker.send(job, input);
        self.stats.hands_busy += u64::from(sent.is_err());
        sent
    }

    /// Counts the fields that the thread of the hands finished.
    fn count_hands(&mut self) {
        while let Some(report) = self.hands.as_ref().and_then(HandWorker::report) {
            self.stats.record(&report.result, report.scene_cut);
            self.stats.hands_ns_last = report.took_ns;
            self.stats.hands_ns_max = self.stats.hands_ns_max.max(report.took_ns);
        }
    }

    fn fail(&mut self, extent: (u32, u32), error: &str) {
        self.stats.errors += 1;
        self.estimator = None;
        self.chain.clear();
        self.failed_at = Some(extent);
        eprintln!(
            "SSW: motion estimation off for {}x{} after a GPU error: {error}",
            extent.0, extent.1
        );
    }
}

/// Grip poses of both controllers, of those that are tracked.
fn grips_of(controllers: &[TouchPlusControllerState; 2]) -> [Option<snail_ssw::Rigid>; 2] {
    controllers.map(|c| {
        let usable = c.connected && c.sample.validity.position.is_valid();
        usable.then_some((c.sample.pose.position, Quat(c.sample.pose.orientation)))
    })
}

/// The estimator's view of a frame about to be encoded.
fn ssw_frame_of(prepared: &PreparedFrame, frame_id: FrameId, depth: bool) -> SswFrame {
    SswFrame {
        frame_id,
        render_ns: prepared.pose.pose_time_headset.as_nanos(),
        config_revision: prepared.confirmed_rev,
        reference_space_generation: prepared.pose.reference_space_generation.get(),
        keyframe: false,
        orientation: Quat(prepared.pose.head.pose.orientation),
        position: depth.then_some(prepared.pose.head.pose.position),
    }
}

fn handle_ssw_record(
    recorder: &mut Option<SswRecorder>,
    action: SswRecordAction,
    refresh_hz: u32,
    live_optics: Option<snail_core::HeadsetOptics>,
) -> Result<String, String> {
    match action {
        SswRecordAction::Start(request) => {
            if recorder.as_ref().is_some_and(|r| !r.is_closed()) {
                return Err(
                    "an SSW recording is already running ('ssw-record stop' ends it)".into(),
                );
            }
            // Joins the previous writer, which has nothing left to write.
            *recorder = None;
            // The same projection the SSW estimator uses.
            let optics = live_optics.map_or_else(
                || {
                    let fov = CompositorRenderParams::default();
                    SswRecordOptics {
                        fov_tan: [fov.left_fov_tan, fov.right_fov_tan],
                        ipd_m: None,
                    }
                },
                |live| SswRecordOptics {
                    fov_tan: [live.left_fov_tan(), live.right_fov_tan()],
                    ipd_m: Some(live.ipd_meters),
                },
            );
            let new = SswRecorder::start(&request, refresh_hz, optics)?;
            let status = new.status();
            *recorder = Some(new);
            Ok(format!(
                "SSW-RECORD armed: {} frames ({} s at {refresh_hz} Hz) to {}, starting {} s after the first game frame{}",
                status.target_frames,
                request.seconds,
                request.dir.display(),
                request.delay_seconds,
                if optics.ipd_m.is_some() {
                    ""
                } else {
                    " (WARNING: no headset optics yet, FOV and IPD will be wrong; connect the headset and start again)"
                }
            ))
        }
        SswRecordAction::Stop => match recorder {
            Some(r) if !r.is_closed() => {
                r.stop("stopped from the console".into());
                Ok(r.status().to_string())
            }
            _ => Err("no SSW recording is running".into()),
        },
        SswRecordAction::Status => Ok(recorder.as_ref().map_or_else(
            || "SSW-RECORD idle ('ssw-record <dir> [seconds] [delay]' starts one)".to_owned(),
            |r| r.status().to_string(),
        )),
    }
}

/// Reads back the luma of the frame just encoded and queues it, if the
/// recorder wants it.
fn record_ssw_frame(
    recorder: &mut SswRecorder,
    session: &mut ZeroCopyVideoSession,
    prepared: &PreparedFrame,
    controllers: Option<[TouchPlusControllerState; 2]>,
    frame_id: FrameId,
) {
    if !recorder.wants_frame(Instant::now()) {
        return;
    }
    let mut luma = Vec::new();
    match session.read_last_luma(&mut luma) {
        Ok((width, height)) => recorder.push(SswRecordFrame {
            frame_id: frame_id.get(),
            render_ns: prepared.pose.pose_time_headset.as_nanos(),
            config_revision: prepared.confirmed_rev,
            reference_space_generation: prepared.pose.reference_space_generation.get(),
            position: prepared.pose.head.pose.position,
            orientation: prepared.pose.head.pose.orientation,
            hands: controllers.map_or([None; 2], |both| {
                grips_of(&both).map(|grip| grip.map(|(position, Quat(turn))| (position, turn)))
            }),
            width,
            height,
            luma,
        }),
        Err(error) => {
            recorder.readback_failed(&error);
            eprintln!("{}", recorder.status());
        }
    }
}

fn handle_hsaa_record(
    recorder: &mut Option<HsaaRecorder>,
    action: HsaaRecordAction,
    refresh_hz: u32,
) -> Result<String, String> {
    match action {
        HsaaRecordAction::Start(request) => {
            if recorder.as_ref().is_some_and(|r| !r.is_closed()) {
                return Err(
                    "an HSAA recording is already running ('hsaa-record stop' ends it)".into(),
                );
            }
            *recorder = None;
            let new = HsaaRecorder::start(&request, refresh_hz)?;
            let status = new.status();
            *recorder = Some(new);
            Ok(format!(
                "HSAA-RECORD armed: {} frames ({} s at {refresh_hz} Hz) to {}, starting {} s after the first game frame",
                status.target_frames,
                request.seconds,
                request.dir.display(),
                request.delay_seconds
            ))
        }
        HsaaRecordAction::Stop => match recorder {
            Some(r) if !r.is_closed() => {
                r.stop("stopped from the console".into());
                Ok(r.status().to_string())
            }
            _ => Err("no HSAA recording is running".into()),
        },
        HsaaRecordAction::Status => Ok(recorder.as_ref().map_or_else(
            || "HSAA-RECORD idle ('hsaa-record <dir> [seconds] [delay]' starts one)".to_owned(),
            |r| r.status().to_string(),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn record_hsaa_frame(
    recorder: &mut HsaaRecorder,
    session: &mut ZeroCopyVideoSession,
    left: &SubmitEyeMsg,
    right: &SubmitEyeMsg,
    prepared: &PreparedFrame,
    params: &CompositorRenderParams,
    stream_eye: [u32; 2],
    frame_id: FrameId,
    vk_shader_gpu_ns: u64,
    vaapi_encode_ns: u64,
    resample_name: &'static str,
) {
    if !recorder.wants_frame(Instant::now()) {
        return;
    }
    let mut sbs_rgb = Vec::new();
    match session.read_submitted_eyes_rgb(left, right, &mut sbs_rgb) {
        Ok((eye_width, eye_height)) => recorder.push(HsaaRecordFrame {
            frame_id: frame_id.get(),
            render_ns: prepared.pose.pose_time_headset.as_nanos(),
            config_revision: prepared.confirmed_rev,
            reference_space_generation: prepared.pose.reference_space_generation.get(),
            spatial_revision: prepared.spatial_revision as u32,
            position: prepared.pose.head.pose.position,
            orientation: prepared.pose.head.pose.orientation,
            eye_width,
            eye_height,
            stream_eye_width: stream_eye[0],
            stream_eye_height: stream_eye[1],
            fov_tan: [params.left_fov_tan, params.right_fov_tan],
            left_jitter_mode: left.jitter_mode,
            left_jitter_data: left.jitter_data,
            right_jitter_mode: right.jitter_mode,
            right_jitter_data: right.jitter_data,
            vk_shader_gpu_ns,
            vaapi_encode_ns,
            resample_name,
            sbs_rgb,
        }),
        Err(error) => {
            recorder.readback_failed(&error);
            eprintln!("{}", recorder.status());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_reconfigure(
    session: &mut ZeroCopyVideoSession,
    controller: &DynamicStreamController,
    eye_width: u32,
    eye_height: u32,
    refresh_millihz: u32,
    bitrate_bps: u32,
    initial_frame_id: FrameId,
    confirm_immediately: bool,
    content: StreamContent,
    codec: CodecId,
) -> Result<StreamStart, String> {
    let (coded_width, coded_height) = controller.coded_eye_for(content, (eye_width, eye_height));
    let sbs_w = coded_width
        .checked_mul(2)
        .ok_or_else(|| "SBS width overflow".to_string())?;
    let effective_refresh = controller.effective_refresh_millihz(refresh_millihz);
    let fps = (effective_refresh / 1_000).max(30);
    let target_codec = vaapi_codec_for(codec)?;
    let desired_depth = controller.color_depth_for(codec);
    let desired_fmt = pixel_format_for_depth(desired_depth);
    // Validate wire configuration before touching the GPU encoder.
    let _ = DynamicStreamConfig {
        stream_id: StreamId::new(1).ok_or_else(|| "invalid StreamId".to_string())?,
        config_revision: 1,
        eye_width: coded_width,
        eye_height: coded_height,
        refresh_millihz: effective_refresh,
        bitrate_bps,
        codec,
        content,
        // The encoded size is settled already.
        foveation: None,
        color_depth: desired_depth,
    }
    .protocol_configuration()?;
    let effective_bitrate = controller.clamp_bitrate_bps(bitrate_bps);
    if let Err(err) = session.reconfigure_with_codec_and_format(
        target_codec,
        desired_fmt,
        sbs_w,
        coded_height,
        fps,
        effective_bitrate,
    ) {
        if desired_fmt == PixelFormat::P010 {
            eprintln!(
                "snail-server: 10-bit P010 reconfigure failed ({err}); falling back to 8-bit NV12"
            );
            controller.force_eight_bit_fallback(codec);
            session.reconfigure_with_codec_and_format(
                target_codec,
                PixelFormat::Nv12,
                sbs_w,
                coded_height,
                fps,
                effective_bitrate,
            )?;
        } else {
            return Err(err);
        }
    }
    eprintln!(
        "snail-server: encoder {:?} reconfigured {}x{}@{}fps bitrate={}Mbps (profile={})",
        session.codec(),
        sbs_w,
        coded_height,
        fps,
        effective_bitrate / 1_000_000,
        session.profile_name(),
    );
    let (_, start, _) = controller.request_reconfigure_with_content(
        eye_width,
        eye_height,
        refresh_millihz,
        bitrate_bps,
        initial_frame_id,
        confirm_immediately,
        content,
        codec,
    )?;
    Ok(start)
}

/// Stream rate of desktop mode: the headset's rate, at most the monitor's.
fn desktop_refresh(immersive_millihz: u32, capture: Option<&DesktopCapture>) -> u32 {
    let monitor = capture
        .and_then(DesktopCapture::selected_output)
        .map_or(0, |output| output.refresh_millihz);
    if monitor >= 30_000 {
        immersive_millihz.min(monitor)
    } else {
        immersive_millihz
    }
}

/// Keeps frames that are not the game's within the limit of the network. A
/// change under 5 % is not worth telling the encoder.
fn follow_rate(session: &mut ZeroCopyVideoSession, rate_bps: u32) {
    let current = session.rc_bitrate_bps();
    let nominal = rate_bps == session.bitrate_bps();
    if session.supports_rc_bitrate()
        && rate_bps != current
        && (nominal || rate_bps.abs_diff(current) > current / 20)
    {
        if let Err(error) = session.set_rc_bitrate_bps(rate_bps) {
            eprintln!("frame host: bitrate limit: {error}");
        }
    }
}

/// Encodes and publishes one desktop frame. False when it must be retried
/// (stream not confirmed yet, no headset pose, encoder error).
#[allow(clippy::too_many_arguments)]
fn encode_desktop_frame(
    frame: &DesktopFrame,
    session: &mut ZeroCopyVideoSession,
    loss_answer: &mut LossAnswer,
    controller: &DynamicStreamController,
    mailbox: &LiveVideoMailbox,
    pose_history: &[Option<PoseUpdate>; POSE_HISTORY_LEN],
    controllers_latest: &[TouchPlusControllerState; 2],
    next_frame_num: &mut u64,
    last_confirmed_rev: &mut Option<u32>,
    last_published_frame: &mut Option<FrameId>,
    dropped_late_frames: &mut u64,
    min_send_lead_ms: u64,
    report: &Arc<Mutex<FrameHostReport>>,
    latency: &Arc<Mutex<E2eLatencyHooks>>,
) -> bool {
    let source_time = SystemMonotonicClock
        .now()
        .unwrap_or_else(|_| TimestampNs::new(snail_core::ClockDomain::Pc, 1));
    let Some(prepared) = prepare_encode_frame(
        latest_pose_in_history(pose_history),
        controllers_latest,
        controller,
        mailbox,
        source_time,
        min_send_lead_ms,
        live_pcvr_policy().into(),
        report,
    ) else {
        return false;
    };
    if *last_confirmed_rev != Some(prepared.confirmed_rev) {
        *last_confirmed_rev = Some(prepared.confirmed_rev);
        *last_published_frame = None;
    }
    let fid = FrameId::new(*next_frame_num);
    *next_frame_num = next_frame_num.saturating_add(1);
    let answer = loss_answer.next(session, mailbox, *last_published_frame);
    let params = CompositorRenderParams {
        desktop: Some(frame.compose),
        ..CompositorRenderParams::default()
    };
    let started = Instant::now();
    session.set_foveation(controller.active_config().foveation);
    session.set_narrow(mailbox.is_limited());
    let rate = mailbox.limited_bitrate(session.bitrate_bps());
    follow_rate(session, rate);
    match session.compose_and_encode_composited_gop(
        None,
        None,
        None,
        None,
        fid,
        source_time,
        &params,
        true,
        answer == Answer::Keyframe,
    ) {
        Ok((au, timings)) => {
            let elapsed = u64::try_from(started.elapsed().as_nanos()).unwrap_or(u64::MAX);
            observe_encode_timings(latency, timings, elapsed, None, source_time);
            if let Ok(mut guard) = report.lock() {
                guard.encoded_frames = guard.encoded_frames.saturating_add(1);
                guard.encoded_bytes = guard.encoded_bytes.saturating_add(au.bytes.len() as u64);
                guard.desktop_frames = guard.desktop_frames.saturating_add(1);
                guard.sampling = session.sampling_stats();
            }
            let now = SystemMonotonicClock.now().unwrap_or(source_time);
            if !finish_publish_prepared(
                &prepared,
                session_video_codec(session),
                au,
                answer,
                last_published_frame,
                mailbox,
                now,
                min_send_lead_ms,
                report,
            ) {
                *dropped_late_frames = dropped_late_frames.saturating_add(1);
            }
            true
        }
        Err(error) => {
            mailbox.request_idr();
            if let Ok(mut guard) = report.lock() {
                guard.encode_errors = guard.encode_errors.saturating_add(1);
            }
            eprintln!("snail-server: desktop encode failed: {error}");
            false
        }
    }
}

fn send_feedback_with_retry(conn: &FrameIpcServerConn, fb: ServerFrameFeedbackMsg) -> bool {
    let started = std::time::Instant::now();
    loop {
        match conn.send_feedback(fb, true) {
            Ok(()) => return true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if started.elapsed() >= FEEDBACK_FLUSH_TIMEOUT {
                    return false;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
}

fn send_optics_with_retry(conn: &FrameIpcServerConn, msg: ServerOpticsMsg) -> bool {
    let started = std::time::Instant::now();
    loop {
        match conn.send_optics(msg, true) {
            Ok(()) => return true,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                if started.elapsed() >= OPTICS_FLUSH_TIMEOUT {
                    return false;
                }
                thread::sleep(Duration::from_millis(1));
            }
            Err(_) => return false,
        }
    }
}

fn build_server_pacing(
    mailbox: &LiveVideoMailbox,
    controller: &DynamicStreamController,
    latest_pose: Option<&PoseUpdate>,
    latency: &Arc<Mutex<E2eLatencyHooks>>,
) -> ServerPacingMsg {
    let refresh_millihz = controller.active_config().refresh_millihz.max(30_000);
    // The headset samples its poses and then picks a decoded frame in the same
    // pass of its loop: that is when a frame has to be ready, well before the
    // display time the poses are for.
    let (vsync_anchor_pc_ns, pose_uncertainty_ns) = match latest_pose {
        Some(pose) => (
            pose.observed_at_pc.as_nanos(),
            u32::try_from(pose.mapping_uncertainty.as_nanos()).unwrap_or(u32::MAX),
        ),
        None => (0, 0),
    };
    let (pipeline_tail_ns, spread_ns, clock_unc_ns) = latency
        .lock()
        .ok()
        .map(|lat| {
            let snap = lat.snapshot();
            (
                snap.pipeline_tail_ns().min(250_000_000),
                snap.pipeline_spread_ns(),
                snap.clock_uncertainty_ns
                    .and_then(|v| u32::try_from(v).ok())
                    .unwrap_or(0),
            )
        })
        .unwrap_or((0, 0, 0));
    ServerPacingMsg {
        phase_sync_enabled: mailbox.phase_sync(),
        refresh_millihz,
        vsync_anchor_pc_ns,
        pipeline_tail_ns,
        mapping_uncertainty_ns: pose_uncertainty_ns.max(clock_unc_ns),
        safety_margin_ns: u32::try_from(snail_timing::DEFAULT_SAFETY_MARGIN_NS + spread_ns)
            .unwrap_or(u32::MAX),
    }
}

#[allow(clippy::too_many_arguments)]
struct PreparedFrame {
    spatial_revision: u64,
    confirmed_rev: u32,
    pose: PoseUpdate,
    render_tracking: RuntimeTracking,
    policy: AdmissionPolicy,
}

fn record_admission_drop(report: &Arc<Mutex<FrameHostReport>>, err: AdmissionError) {
    if let Ok(mut guard) = report.lock() {
        guard.dropped_admission = guard.dropped_admission.saturating_add(1);
        match err {
            AdmissionError::Invalid => {
                guard.dropped_admission_invalid = guard.dropped_admission_invalid.saturating_add(1);
            }
            AdmissionError::SourceChanged => {
                guard.dropped_admission_source_changed =
                    guard.dropped_admission_source_changed.saturating_add(1);
            }
            AdmissionError::Late => {
                guard.dropped_admission_late = guard.dropped_admission_late.saturating_add(1);
            }
        }
    }
}

/// Validates readiness, pose binding, and send budget before spending GPU/VA-API work.
#[allow(clippy::too_many_arguments)]
fn prepare_encode_frame(
    pose: Option<PoseUpdate>,
    controllers: &[TouchPlusControllerState; 2],
    controller: &DynamicStreamController,
    mailbox: &LiveVideoMailbox,
    source_time: TimestampNs,
    min_send_lead_ms: u64,
    policy: AdmissionPolicy,
    report: &Arc<Mutex<FrameHostReport>>,
) -> Option<PreparedFrame> {
    let active_cfg = controller.active_config();
    let Some((_, confirmed_rev)) = controller.confirmed_stream() else {
        if let Ok(mut guard) = report.lock() {
            guard.dropped_pre_ready = guard.dropped_pre_ready.saturating_add(1);
        }
        return None;
    };
    if confirmed_rev != active_cfg.config_revision {
        if let Ok(mut guard) = report.lock() {
            guard.dropped_pre_ready = guard.dropped_pre_ready.saturating_add(1);
        }
        return None;
    }

    let Some(pose) = pose else {
        if let Ok(mut guard) = report.lock() {
            guard.dropped_no_pose = guard.dropped_no_pose.saturating_add(1);
        }
        return None;
    };

    let spatial_revision = mailbox.active_spatial_revision();
    if spatial_revision == 0 {
        return None;
    }

    let render_tracking = RuntimeTracking {
        session_id: pose.session_id,
        sequence: pose.sequence,
        source: TrackingSnapshot {
            observed_time: pose.observed_at_headset,
            pose_time: pose.pose_time_headset,
            target_display_time: pose.target_display_time_headset,
            reference_space_generation: pose.reference_space_generation,
            head: pose.head,
            controllers: [
                controllers[0].connected.then_some(ControllerPoseSample {
                    controller_id: snail_core::ControllerId::LEFT,
                    pose: controllers[0].sample,
                }),
                controllers[1].connected.then_some(ControllerPoseSample {
                    controller_id: snail_core::ControllerId::RIGHT,
                    pose: controllers[1].sample,
                }),
            ],
        },
        received_at_pc: pose.received_at_pc,
        observed_at_pc: pose.observed_at_pc,
        pose_time_pc: pose.pose_time_pc,
        target_display_time_pc: pose.target_display_time_pc,
        mapping_revision: pose.clock_mapping_revision,
        mapping_uncertainty: pose.mapping_uncertainty,
    };

    if let Err(err) = pre_encode_admit(
        render_tracking,
        source_time,
        source_time,
        min_send_lead_ms,
        policy,
    ) {
        record_admission_drop(report, err);
        return None;
    }

    Some(PreparedFrame {
        spatial_revision,
        confirmed_rev,
        pose,
        render_tracking,
        policy,
    })
}

fn observe_encode_timings(
    latency: &Arc<Mutex<E2eLatencyHooks>>,
    timings: snail_gpu::CompositedEncodeTimings,
    encode_wall_ns: u64,
    submit_pair: Option<(&SubmitEyeMsg, &SubmitEyeMsg)>,
    source_time: TimestampNs,
) {
    if let Ok(mut lat) = latency.try_lock() {
        if let Some((l_msg, r_msg)) = submit_pair {
            let render_work = r_msg.render_work_ns.max(l_msg.render_work_ns);
            if render_work > 0 {
                lat.observe_vrclient_render_work(i64::try_from(render_work).unwrap_or(i64::MAX));
            }
            let submit_ts_pc = l_msg.submitted_at_pc_ns.min(r_msg.submitted_at_pc_ns);
            if submit_ts_pc > 0 {
                let ipc_wait = source_time.as_nanos() as i64 - submit_ts_pc;
                if ipc_wait >= 0 {
                    lat.observe_ipc_queue_to_encode(ipc_wait);
                }
            }
        }
        lat.observe_gpu_vk_compose(
            i64::try_from(
                timings
                    .vk_shader_gpu_ns
                    .unwrap_or(timings.vk_compose_wall_ns),
            )
            .unwrap_or(i64::MAX),
        );
        lat.observe_vk_compose_wall(i64::try_from(timings.vk_compose_wall_ns).unwrap_or(i64::MAX));
        lat.observe_vaapi_encode(i64::try_from(timings.vaapi_encode_ns).unwrap_or(i64::MAX));
        lat.observe_capture_encode(i64::try_from(encode_wall_ns).unwrap_or(i64::MAX));
    }
}

/// Frames in a row that predict from the last good one: any is enough, and a
/// single one lost would cost another trip to the headset.
const RECOVERY_FRAMES: u8 = 2;

/// How the next frame answers a loss.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Answer {
    None,
    Recovery,
    Keyframe,
}

/// The loss being answered: last good frame and frames left to send.
#[derive(Debug, Default)]
struct LossAnswer(Option<(FrameId, u8)>);

impl LossAnswer {
    fn next(
        &mut self,
        session: &mut ZeroCopyVideoSession,
        mailbox: &LiveVideoMailbox,
        last_published_frame: Option<FrameId>,
    ) -> Answer {
        if let Some(last_good) = mailbox.take_recovery() {
            self.0 = Some((last_good, RECOVERY_FRAMES));
        }
        let keyframe = last_published_frame.is_none() || mailbox.take_idr_request();
        self.step(keyframe, |last_good| session.recover_from(last_good))
    }

    fn step(&mut self, keyframe: bool, recover_from: impl FnOnce(FrameId) -> bool) -> Answer {
        let waiting = self.0.take();
        if keyframe {
            return Answer::Keyframe;
        }
        let Some((last_good, left)) = waiting else {
            return Answer::None;
        };
        if !recover_from(last_good) {
            eprintln!("LINK loss: frame {} is too old, keyframe", last_good.get());
            return Answer::Keyframe;
        }
        self.0 = (left > 1).then(|| (last_good, left - 1));
        Answer::Recovery
    }
}

#[allow(clippy::too_many_arguments)]
fn finish_publish_prepared(
    prepared: &PreparedFrame,
    codec: VideoCodec,
    au: EncodedAccessUnit,
    answer: Answer,
    last_published_frame: &mut Option<FrameId>,
    mailbox: &LiveVideoMailbox,
    now_pc: TimestampNs,
    min_send_lead_ms: u64,
    report: &Arc<Mutex<FrameHostReport>>,
) -> bool {
    let flags = match au.dependency {
        AccessUnitDependency::Independent => {
            FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME)
        }
        AccessUnitDependency::Reference | AccessUnitDependency::Discardable => match answer {
            Answer::Recovery => FrameFlags::REFERENCE_FRAME.union(FrameFlags::RECOVERY),
            Answer::None | Answer::Keyframe => FrameFlags::REFERENCE_FRAME,
        },
    };

    let live_frame = LiveEncodedFrame {
        spatial_revision: prepared.spatial_revision,
        codec,
        metadata: FrameMetadata {
            frame_id: au.frame_id,
            config_revision: prepared.confirmed_rev,
            source_time: au.source_time,
            target_display_time: prepared.pose.target_display_time_headset,
            render_pose_time: prepared.pose.pose_time_headset,
            render_pose: prepared.pose.head.pose,
            reference_space_generation: prepared.pose.reference_space_generation.get(),
            flags,
        },
        render_tracking: prepared.render_tracking,
        bytes: au.bytes,
    };

    if let Err(err) = admit_with_expected_codec(
        &live_frame,
        prepared.pose.session_id,
        Some(prepared.pose.reference_space_generation.get()),
        prepared.confirmed_rev,
        *last_published_frame,
        now_pc,
        min_send_lead_ms,
        Some(codec),
        prepared.policy,
    ) {
        record_admission_drop(report, err);
        mailbox.request_idr();
        return false;
    }

    let late = pre_encode_admit(
        live_frame.render_tracking,
        live_frame.metadata.source_time,
        now_pc,
        min_send_lead_ms,
        live_pcvr_policy(),
    )
    .is_err();
    if mailbox.try_publish(live_frame) {
        *last_published_frame = Some(au.frame_id);
        if let Ok(mut guard) = report.lock() {
            guard.published_frames = guard.published_frames.saturating_add(1);
            guard.published_late = guard.published_late.saturating_add(u64::from(late));
        }
        true
    } else {
        mailbox.request_idr();
        false
    }
}

#[cfg(test)]
mod tests;
