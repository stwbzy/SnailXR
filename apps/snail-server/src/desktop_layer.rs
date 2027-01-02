//! Native desktop layer stream (`DESKTOP_LAYER_V1`, protocol v0.10).
//!
//! While the headset shows the in-VR desktop and negotiated
//! `DESKTOP_LAYER_V1`, the frame host encodes the captured monitor into a
//! second, mono video stream instead of compositing it into the eyes. The
//! headset decodes it on its own and shows it on a composition layer, so the
//! desktop keeps its resolution and is only encoded when it changes.
//!
//! - [`LayerMailbox`]: one latest-frame slot from the frame host to the
//!   network thread, plus the headset's keyframe requests going back.
//! - [`layer_stream_size`]: encoded size for a monitor and the
//!   `desktop_resolution` setting.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use snail_codec::AccessUnitDependency;
use snail_core::{FrameId, TimestampNs};
use snail_gpu::{CompositorRenderParams, GpuDevice, VaapiCodec, ZeroCopyVideoSession};
use snail_local_ipc::{PoseUpdate, SystemMonotonicClock};
use snail_protocol::{CodecId, DesktopLayerConfig, FrameFlags, FrameMetadata, Sequence, StreamId};
use snail_timing::SamplingFilter;

use crate::desktop::DesktopFrame;

/// How far after the newest pose's display time a layer frame may still be
/// shown. Layer frames carry no rendered pose: the headset places the layer
/// itself, so only the reassembly deadline uses this.
const LAYER_DISPLAY_SLACK_NS: u64 = 500_000_000;

/// Largest encoded layer frame accepted by the mailbox.
pub const MAX_LAYER_FRAME_BYTES: usize = 2 * 1_024 * 1_024;

/// One encoded desktop layer frame.
#[derive(Clone, Debug, PartialEq)]
pub struct LayerFrame {
    /// Layer stream the frame belongs to.
    pub stream_id: StreamId,
    pub metadata: FrameMetadata,
    pub bytes: Vec<u8>,
}

/// Mailbox counters.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct LayerMailboxReport {
    pub published: u64,
    pub replaced: u64,
    pub taken: u64,
    pub idr_requests: u64,
}

#[derive(Debug, Default)]
struct Inner {
    latest: Mutex<Option<LayerFrame>>,
    force_idr: AtomicBool,
    published: AtomicU64,
    replaced: AtomicU64,
    taken: AtomicU64,
    idr_requests: AtomicU64,
    /// A [`SlowFrame`] is on its way.
    sending: AtomicBool,
}

/// Latest-frame slot shared by the frame host (producer) and the network
/// thread (consumer).
#[derive(Clone, Debug, Default)]
pub struct LayerMailbox(Arc<Inner>);

impl LayerMailbox {
    /// Publishes `frame`. Replacing an unsent frame breaks the reference
    /// chain, so the next frame becomes an IDR unless `frame` already is one.
    pub fn publish(&self, frame: LayerFrame) -> bool {
        if frame.bytes.is_empty() || frame.bytes.len() > MAX_LAYER_FRAME_BYTES {
            return false;
        }
        let keyframe = frame.metadata.flags.contains(FrameFlags::KEYFRAME);
        let mut latest = self
            .0
            .latest
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let replaced = latest.replace(frame).is_some();
        drop(latest);
        self.0.published.fetch_add(1, Ordering::Relaxed);
        if replaced {
            self.0.replaced.fetch_add(1, Ordering::Relaxed);
            if !keyframe {
                self.request_idr();
            }
        }
        true
    }

    /// Takes the frame waiting to be sent.
    pub fn take(&self) -> Option<LayerFrame> {
        let frame = self
            .0
            .latest
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
        if frame.is_some() {
            self.0.taken.fetch_add(1, Ordering::Relaxed);
        }
        frame
    }

    /// A frame is still waiting or being sent: another one would replace it
    /// or wait behind it.
    pub fn is_busy(&self) -> bool {
        self.0.sending.load(Ordering::Acquire)
            || self
                .0
                .latest
                .lock()
                .unwrap_or_else(|poison| poison.into_inner())
                .is_some()
    }

    /// Drops any unsent frame (the layer stream stopped or changed).
    pub fn clear(&self) {
        self.0
            .latest
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .take();
    }

    /// The next layer frame must be an IDR (headset request or lost frame).
    pub fn request_idr(&self) {
        self.0.idr_requests.fetch_add(1, Ordering::Relaxed);
        self.0.force_idr.store(true, Ordering::Release);
    }

    pub fn take_idr_request(&self) -> bool {
        self.0.force_idr.swap(false, Ordering::AcqRel)
    }

    pub fn report(&self) -> LayerMailboxReport {
        LayerMailboxReport {
            published: self.0.published.load(Ordering::Relaxed),
            replaced: self.0.replaced.load(Ordering::Relaxed),
            taken: self.0.taken.load(Ordering::Relaxed),
            idr_requests: self.0.idr_requests.load(Ordering::Relaxed),
        }
    }
}

/// Time to send a keyframe on a narrow network. The headset waits up to 250 ms
/// for one whose packets keep coming.
const SLOW_FRAME_TIME: Duration = Duration::from_millis(200);
/// Frames a second while the network is narrow. Fewer of them, not worse ones:
/// the desktop is mostly text.
const NARROW_FPS: u32 = 24;
/// Part of what the eyes may use that the desktop takes then.
const NARROW_SHARE: u32 = 5;

/// Encoded datagrams that have not been sent yet.
pub type HeldPackets = Vec<(Sequence, Vec<u8>)>;

/// A frame that leaves little by little. Keyframes of the desktop weigh up to
/// 370 kB (1080p AV1), more than the queue of a narrow network: at once they
/// would be lost, and the frames of the game with them.
pub struct SlowFrame {
    stream_id: StreamId,
    frame_id: FrameId,
    packets: HeldPackets,
    next: usize,
    started: Instant,
    mailbox: LayerMailbox,
}

impl SlowFrame {
    pub fn new(
        stream_id: StreamId,
        frame_id: FrameId,
        packets: HeldPackets,
        mailbox: LayerMailbox,
        now: Instant,
    ) -> Self {
        mailbox.0.sending.store(true, Ordering::Release);
        Self {
            stream_id,
            frame_id,
            packets,
            next: 0,
            started: now,
            mailbox,
        }
    }

    pub fn stream_id(&self) -> StreamId {
        self.stream_id
    }

    pub fn frame_id(&self) -> FrameId {
        self.frame_id
    }

    /// The next packet, if its time has come.
    pub fn due(&mut self, now: Instant) -> Option<(Sequence, &[u8])> {
        let gone = now.saturating_duration_since(self.started).as_nanos();
        let due = self.packets.len() as u128 * gone / SLOW_FRAME_TIME.as_nanos();
        if self.next as u128 > due {
            return None;
        }
        let (sequence, datagram) = self.packets.get(self.next)?;
        self.next += 1;
        Some((*sequence, datagram))
    }

    pub fn is_done(&self) -> bool {
        self.next == self.packets.len()
    }
}

impl Drop for SlowFrame {
    fn drop(&mut self) {
        self.mailbox.0.sending.store(false, Ordering::Release);
    }
}

/// Rate for the encoder of the desktop, which splits it among `fps` frames a
/// second, when the eyes may use `limit_bps` and only [`NARROW_FPS`] are sent.
fn narrow_rate(bitrate_bps: u32, fps: u32, limit_bps: u32) -> u32 {
    let share = u64::from(limit_bps / NARROW_SHARE);
    let rate = share * u64::from(fps.max(NARROW_FPS)) / u64::from(NARROW_FPS);
    bitrate_bps.min(u32::try_from(rate).unwrap_or(u32::MAX))
}

/// Key identifying one desired [`LayerEncoder`] configuration so async opens
/// match the latest request across monitor switches or session restarts.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct LayerOpenSpec {
    pub session_gen: u64,
    pub source_id: u32,
    pub codec: CodecId,
    pub width: u32,
    pub height: u32,
}

/// Nonblocking background opener for [`LayerEncoder`] so initializing a second
/// Vulkan/NVENC/VA-API session never stalls VR eye encoding (`snailxr-frame-host`).
#[derive(Default)]
pub struct AsyncLayerOpener {
    in_flight: Option<(LayerOpenSpec, mpsc::Receiver<Result<LayerEncoder, String>>)>,
}

impl AsyncLayerOpener {
    /// Returns true while an open matching `spec` is already in progress.
    pub fn is_opening(&self, spec: LayerOpenSpec) -> bool {
        self.in_flight
            .as_ref()
            .is_some_and(|(active, _)| *active == spec)
    }

    /// Cancels tracking of any stale open request and spawns a background
    /// thread to open `config`.
    pub fn start(
        &mut self,
        spec: LayerOpenSpec,
        gpu: GpuDevice,
        render_node: PathBuf,
        config: DesktopLayerConfig,
        fps: u32,
        bitrate_kbps: u32,
    ) {
        let (tx, rx) = mpsc::sync_channel(1);
        match thread::Builder::new()
            .name("snailxr-layer-open".into())
            .spawn(move || {
                let res = LayerEncoder::open(&gpu, &render_node, config, fps, bitrate_kbps);
                let _ = tx.send(res);
            }) {
            Ok(_) => {
                self.in_flight = Some((spec, rx));
            }
            Err(error) => {
                let (fallback_tx, fallback_rx) = mpsc::sync_channel(1);
                let _ = fallback_tx.send(Err(format!("spawn layer opener: {error}")));
                self.in_flight = Some((spec, fallback_rx));
            }
        }
    }

    /// Discards any in-flight open result.
    pub fn cancel(&mut self) {
        self.in_flight = None;
    }

    /// Polls the background open without blocking. Returns `Some(result)` when
    /// finished and matching `wanted`. Stale completions are dropped cleanly.
    pub fn poll_ready(
        &mut self,
        wanted: Option<LayerOpenSpec>,
    ) -> Option<Result<LayerEncoder, String>> {
        let (spec, rx) = self.in_flight.as_mut()?;
        if wanted != Some(*spec) {
            self.in_flight = None;
            return None;
        }
        match rx.try_recv() {
            Ok(result) => {
                self.in_flight = None;
                Some(result)
            }
            Err(mpsc::TryRecvError::Empty) => None,
            Err(mpsc::TryRecvError::Disconnected) => {
                self.in_flight = None;
                Some(Err("layer opener thread exited unexpectedly".into()))
            }
        }
    }
}

/// The second encoder of the frame host, sized for the desktop layer.
pub struct LayerEncoder {
    session: ZeroCopyVideoSession,
    config: DesktopLayerConfig,
    bitrate_kbps: u32,
    next_frame_id: u64,
    keyframe_sent: bool,
    fps: u32,
    last_encoded: Option<Instant>,
    pub encoded_frames: u64,
}

impl LayerEncoder {
    /// Opens an encoder for `config` (its size, codec and IDs).
    pub fn open(
        gpu: &GpuDevice,
        render_node: &Path,
        config: DesktopLayerConfig,
        fps: u32,
        bitrate_kbps: u32,
    ) -> Result<Self, String> {
        let codec = if config.codec == CodecId::AV1 {
            VaapiCodec::Av1
        } else if config.codec == CodecId::HEVC {
            VaapiCodec::Hevc
        } else if config.codec == CodecId::AVC {
            VaapiCodec::H264
        } else {
            return Err(format!(
                "desktop layer does not support codec {:?}",
                config.codec
            ));
        };
        let mut session = ZeroCopyVideoSession::open_with_codec(
            gpu,
            render_node,
            codec,
            u32::from(config.width),
            u32::from(config.height),
            fps.max(1),
            bitrate_kbps.saturating_mul(1_000),
        )?;
        session.set_sampling(
            SamplingFilter::Bypass,
            snail_gpu::ResampleQuality::Bilinear,
            0,
        );
        Ok(Self {
            session,
            config,
            bitrate_kbps,
            next_frame_id: config.initial_frame_id.get(),
            keyframe_sent: false,
            fps: fps.max(1),
            last_encoded: None,
            encoded_frames: 0,
        })
    }

    pub fn config(&self) -> DesktopLayerConfig {
        self.config
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.bitrate_kbps
    }

    pub fn session_mut(&mut self) -> &mut ZeroCopyVideoSession {
        &mut self.session
    }

    /// Changes the bitrate without a new stream.
    pub fn set_bitrate_kbps(&mut self, bitrate_kbps: u32) -> Result<(), String> {
        self.session
            .set_bitrate_bps(bitrate_kbps.saturating_mul(1_000))?;
        self.bitrate_kbps = bitrate_kbps;
        Ok(())
    }

    /// Follows what the eyes may use while the network is narrow. False when
    /// the next frame has to wait.
    pub fn follow_network(&mut self, limit_bps: Option<u32>, now: Instant) -> Result<bool, String> {
        self.session.set_narrow(limit_bps.is_some());
        if self.session.supports_rc_bitrate() {
            let full = self.session.bitrate_bps();
            let rate = limit_bps.map_or(full, |limit| narrow_rate(full, self.fps, limit));
            let current = self.session.rc_bitrate_bps();
            // Every change makes the next frames bigger for a while.
            if rate.abs_diff(current) > current / 5 || (rate == full && rate != current) {
                self.session.set_rc_bitrate_bps(rate)?;
            }
        }
        let interval = Duration::from_secs(1) / NARROW_FPS;
        Ok(limit_bps.is_none()
            || self
                .last_encoded
                .is_none_or(|at| now.saturating_duration_since(at) >= interval))
    }

    /// Encodes `frame`. The first frame and every `force_idr` is an IDR.
    /// `pose` (the newest headset pose) only dates the frame in the headset
    /// clock for the receiver's reassembly deadline.
    pub fn encode(
        &mut self,
        frame: &DesktopFrame,
        pose: &PoseUpdate,
        force_idr: bool,
    ) -> Result<LayerFrame, String> {
        let source_time = SystemMonotonicClock
            .now()
            .map_err(|error| format!("clock: {error:?}"))?;
        let frame_id = FrameId::new(self.next_frame_id);
        let params = CompositorRenderParams {
            desktop: Some(frame.compose),
            ..CompositorRenderParams::default()
        };
        let idr = force_idr || !self.keyframe_sent;
        let (au, _) = self.session.compose_and_encode_composited_gop(
            None,
            None,
            None,
            None,
            frame_id,
            source_time,
            &params,
            true,
            idr,
        )?;
        self.next_frame_id = self.next_frame_id.saturating_add(1);
        let flags = match au.dependency {
            AccessUnitDependency::Independent => {
                self.keyframe_sent = true;
                FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME)
            }
            AccessUnitDependency::Reference | AccessUnitDependency::Discardable => {
                FrameFlags::REFERENCE_FRAME
            }
        };
        self.encoded_frames = self.encoded_frames.saturating_add(1);
        self.last_encoded = Some(Instant::now());
        // The newest pose freezes while the headset sends no tracking (desktop
        // or zen mode: "user away"), so a deadline taken straight from it goes
        // stale and the headset drops every later frame as late. Map the
        // current PC time into the headset domain with the pose's own
        // headset/PC offset instead, never earlier than the pose target.
        let pose_target = pose.target_display_time_headset.as_nanos();
        let offset = i128::from(pose_target) - i128::from(pose.target_display_time_pc.as_nanos());
        let now_headset = (i128::from(source_time.as_nanos()) + offset).max(0);
        let live_target = u64::try_from(now_headset).unwrap_or(pose_target);
        let target_display_time = TimestampNs::new(
            pose.target_display_time_headset.domain(),
            pose_target
                .max(live_target)
                .saturating_add(LAYER_DISPLAY_SLACK_NS),
        );
        Ok(LayerFrame {
            stream_id: self.config.stream_id,
            metadata: FrameMetadata {
                frame_id: au.frame_id,
                config_revision: self.config.config_revision,
                source_time: au.source_time,
                target_display_time,
                render_pose_time: pose.pose_time_headset,
                render_pose: pose.head.pose,
                reference_space_generation: pose.reference_space_generation.get(),
                flags,
            },
            bytes: au.bytes,
        })
    }
}

/// Encoded layer size for a `width × height` monitor: scaled down to
/// `target_height` (never up), else capped by the encoder limits. Width is
/// a multiple of 4 and height of 2, as the encoder and the wire need.
pub fn layer_stream_size(width: u32, height: u32, target_height: Option<u32>) -> (u32, u32) {
    let (native_w, native_h) = crate::desktop::desktop_stream_size(width, height);
    let Some(target) = target_height.filter(|&target| target < native_h) else {
        return (native_w, native_h);
    };
    let scale = f64::from(target) / f64::from(native_h.max(1));
    let w = (f64::from(native_w) * scale).round() as u32 / 4 * 4;
    let h = target / 2 * 2;
    (w.max(64), h.max(64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::{ClockDomain, FrameId, Pose, TimestampNs};

    fn frame(id: u64, keyframe: bool) -> LayerFrame {
        LayerFrame {
            stream_id: StreamId::new(9).unwrap(),
            metadata: FrameMetadata {
                frame_id: FrameId::new(id),
                config_revision: 1,
                source_time: TimestampNs::new(ClockDomain::Pc, 1),
                target_display_time: TimestampNs::new(ClockDomain::Headset, 2),
                render_pose_time: TimestampNs::new(ClockDomain::Headset, 1),
                render_pose: Pose::IDENTITY,
                reference_space_generation: 1,
                flags: if keyframe {
                    FrameFlags::KEYFRAME
                } else {
                    FrameFlags::REFERENCE_FRAME
                },
            },
            bytes: vec![1, 2, 3],
        }
    }

    #[test]
    fn a_slow_frame_is_spread_and_keeps_the_encoder_waiting() {
        let mailbox = LayerMailbox::default();
        let start = Instant::now();
        let packets = vec![(Sequence::new(0), vec![0]); 200];
        let (stream, id) = (StreamId::new(9).unwrap(), FrameId::new(1));
        let mut slow = SlowFrame::new(stream, id, packets, mailbox.clone(), start);
        let mut most = 0;
        for ms in 0..SLOW_FRAME_TIME.as_millis() as u64 {
            let now = start + Duration::from_millis(ms);
            assert!(mailbox.is_busy() && !slow.is_done());
            most = most
                .max(std::iter::from_fn(|| slow.due(now).map(|(_, bytes)| bytes.len())).count());
        }
        assert!(most <= 2, "{most} packets at once");
        while slow.due(start + SLOW_FRAME_TIME).is_some() {}
        assert!(slow.is_done());
        drop(slow);
        assert!(!mailbox.is_busy());
        mailbox.publish(frame(1, true));
        assert!(mailbox.is_busy());
    }

    #[test]
    fn the_desktop_takes_a_small_part_of_a_narrow_network() {
        for (bitrate, limit) in [(8, 10), (30, 10), (50, 5), (8, 60)] {
            let rate = narrow_rate(bitrate * 1_000_000, 72, limit * 1_000_000);
            let sent = rate / 72 * NARROW_FPS;
            assert!(sent <= limit * 1_000_000 / NARROW_SHARE, "{sent}");
            assert!(rate <= bitrate * 1_000_000);
        }
        // Wide enough: as asked.
        assert_eq!(narrow_rate(8_000_000, 72, 60_000_000), 8_000_000);
    }

    #[test]
    fn replacing_an_unsent_p_frame_asks_for_an_idr() {
        let mailbox = LayerMailbox::default();
        assert!(mailbox.publish(frame(1, true)));
        assert!(!mailbox.take_idr_request());
        assert!(mailbox.publish(frame(2, false)));
        assert!(mailbox.take_idr_request(), "frame 1 was never sent");
        assert_eq!(mailbox.take().unwrap().metadata.frame_id, FrameId::new(2));
        assert!(mailbox.take().is_none());
        assert!(mailbox.publish(frame(3, false)));
        assert!(mailbox.publish(frame(4, true)));
        assert!(!mailbox.take_idr_request(), "the replacement is an IDR");
        let report = mailbox.report();
        assert_eq!((report.published, report.replaced, report.taken), (4, 2, 1));
    }

    #[test]
    fn empty_or_huge_frames_are_refused_and_clear_drops() {
        let mailbox = LayerMailbox::default();
        let mut empty = frame(1, true);
        empty.bytes.clear();
        assert!(!mailbox.publish(empty));
        let mut huge = frame(1, true);
        huge.bytes = vec![0; MAX_LAYER_FRAME_BYTES + 1];
        assert!(!mailbox.publish(huge));
        assert!(mailbox.publish(frame(2, true)));
        mailbox.clear();
        assert!(mailbox.take().is_none());
    }

    #[test]
    fn layer_size_scales_down_only() {
        assert_eq!(layer_stream_size(1920, 1080, None), (1920, 1080));
        assert_eq!(layer_stream_size(1920, 1080, Some(1080)), (1920, 1080));
        assert_eq!(layer_stream_size(1920, 1080, Some(2160)), (1920, 1080));
        assert_eq!(layer_stream_size(1920, 1080, Some(900)), (1600, 900));
        assert_eq!(layer_stream_size(1920, 1080, Some(720)), (1280, 720));
        assert_eq!(layer_stream_size(1920, 1080, Some(540)), (960, 540));
        assert_eq!(layer_stream_size(2560, 1440, Some(720)), (1280, 720));
        // Ultrawide 3440x1440 at 540p keeps its aspect (1290 → 1288).
        assert_eq!(layer_stream_size(3440, 1440, Some(540)), (1288, 540));
        // 4K is first capped to the encoder limits.
        assert_eq!(layer_stream_size(3840, 2160, None), (3840, 2160));
        assert_eq!(layer_stream_size(3840, 2160, Some(720)), (1280, 720));
    }
}
