//! Packet pacing, live datagram outcome tracking, and AVC admission/recovery helpers.

use super::*;

pub(super) fn idr_already_in_flight(
    last_idr_sent: Option<(FrameId, Instant)>,
    last_good_frame: FrameId,
    window: Duration,
) -> bool {
    last_idr_sent.is_some_and(|(idr_frame, sent_at)| {
        last_good_frame < idr_frame && sent_at.elapsed() < window
    })
}

pub(super) enum LiveDatagramOutcome {
    Sent { retries: u64 },
    TimedOut { retries: u64 },
    Expired { retries: u64 },
}

#[derive(Clone, Copy, Debug)]
pub(super) struct LiveSendOutcome {
    pub(super) sent: u64,
    pub(super) abandoned: u64,
    pub(super) would_block_retries: u64,
    pub(super) pacing_sleeps: u64,
    pub(super) expired: u64,
    pub(super) revoked: u64,
    pub(super) next_sequence: Sequence,
}

pub(super) const PACING_BATCH_PACKETS: usize = 8;
/// Precise pacing sleeps only past this wait, and spins the last
/// [`PACING_SPIN`] of it: a plain sleep overshoots by tens of microseconds.
pub(super) const PACING_SLEEP_ABOVE: Duration = Duration::from_micros(150);
pub(super) const PACING_SPIN: Duration = Duration::from_micros(80);

/// `SNAILXR_PACER=precise` trades CPU time for even batch spacing.
pub(super) fn precise_pacing_enabled() -> bool {
    static PRECISE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *PRECISE
        .get_or_init(|| std::env::var("SNAILXR_PACER").is_ok_and(|value| value.trim() == "precise"))
}

/// Waits until `target` to within a few microseconds; true when it slept.
pub(super) fn wait_precisely(target: Instant) -> bool {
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

pub(super) struct BurstPacer {
    batch_interval: Duration,
    next_batch_at: Instant,
    deadline: TimestampNs,
    precise: bool,
}

impl BurstPacer {
    pub(super) fn new(
        total_packets: usize,
        remaining_ns: u64,
        deadline: TimestampNs,
        keyframe: bool,
    ) -> Option<Self> {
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
        // A keyframe weighs about twice as much: same spacing, twice the time.
        let longest_ns = if keyframe { 4_000_000 } else { 2_000_000 };
        let window_ns = (safe_slack_ns / 2).min(longest_ns);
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

    pub(super) fn after_packet(&mut self, packet_index: usize, now_pc: TimestampNs) -> bool {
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
pub(super) const LAYER_SEND_DEADLINE_NS: u64 = 250_000_000;

/// `SNAILXR_DESKTOP_LAYER=0` keeps compositing the in-VR desktop into the eyes
/// (no `DESKTOP_LAYER_V1`), for comparisons.
/// The newest feedback for the bitrate controller, and whether its session
/// negotiated fast NACK.
pub type LinkFeedbackSlot = Arc<Mutex<Option<(VideoFeedback, bool)>>>;

/// Selective retransmission is offered only on request until it has been
/// measured on a headset.
pub(super) fn fast_nack_enabled() -> bool {
    std::env::var("SNAILXR_FAST_NACK").is_ok_and(|value| value.trim() == "1")
}

/// `SNAILXR_REED_SOLOMON=0` keeps the XOR parity, for comparisons.
pub(super) fn reed_solomon_enabled() -> bool {
    std::env::var("SNAILXR_REED_SOLOMON").map_or(true, |value| value.trim() != "0")
}

/// `SNAILXR_RECOVERY=0` answers every loss with a keyframe, for comparisons.
pub(super) fn frame_recovery_enabled() -> bool {
    std::env::var("SNAILXR_RECOVERY").map_or(true, |value| value.trim() != "0")
}

pub(super) fn desktop_layer_enabled() -> bool {
    std::env::var("SNAILXR_DESKTOP_LAYER").map_or(true, |value| value.trim() != "0")
}

pub(super) fn copy_logical_slice(
    meta: &[u8; FRAME_METADATA_LEN],
    body: &[u8],
    offset: usize,
    dst: &mut [u8],
) {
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
pub(super) const CONTROL_FRAME_LIMIT: usize = MAX_RELIABLE_MESSAGE_BYTES;
pub(super) const VIDEO_FIXED_BYTES: usize =
    HEADER_LEN + MAX_VIDEO_PAYLOAD_BYTES - MAX_VIDEO_DATA_BYTES;
pub(super) const FRAGMENT_DATA_BYTES: usize = LEGACY_DATAGRAM_BYTES - VIDEO_FIXED_BYTES;
pub(super) const CONFIG_REVISION: u32 = 1;
pub(super) const STREAM_ID: StreamId = match StreamId::new(1) {
    Some(value) => value,
    None => panic!("M7 stream ID is nonzero"),
};
pub(super) const FIRST_FRAME_ID: FrameId = FrameId::new(1);
pub(super) const MAX_DATAGRAMS_PER_TICK: usize = 64;
// Finite AVC-lab admission only. Mapping uncertainty is subtracted separately.
pub(super) const DEFAULT_MIN_AVC_SEND_LEAD_MS: u64 = 8;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum AvcTrackingAdmission {
    Ready(i128),
    NoMapping,
    InvalidAge,
    InsufficientLead(i128),
}

impl AvcTrackingAdmission {
    pub(super) const fn conservative_lead_ns(self) -> Option<i128> {
        match self {
            Self::Ready(lead) | Self::InsufficientLead(lead) => Some(lead),
            Self::NoMapping | Self::InvalidAge => None,
        }
    }
}

pub(super) fn record_avc_lead_bucket(buckets: &mut [u64; 5], lead_ns: i128) {
    let bucket = match lead_ns {
        ..8_000_000 => 0,
        8_000_000..10_000_000 => 1,
        10_000_000..12_000_000 => 2,
        12_000_000..16_000_000 => 3,
        _ => 4,
    };
    buckets[bucket] = buckets[bucket].saturating_add(1);
}

pub(super) fn is_recovery_churn_loss_frame(frame_id: u64, frame_count: u32) -> bool {
    frame_id >= 5
        && (frame_id - 5).is_multiple_of(8)
        && frame_id.saturating_add(2) <= u64::from(frame_count)
}

pub(super) fn is_recovery_retry_loss_frame(frame_id: u64) -> bool {
    frame_id == 5 || (7..=15).contains(&frame_id) && frame_id % 2 == 1
}

pub(super) fn recovery_retry_unit_index(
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

pub(super) fn record_keyframe_request(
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

pub(super) fn avc_tracking_admission(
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
