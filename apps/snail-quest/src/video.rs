//! Bounded frame assembly owned by the Quest application; no codec parsing.

use std::collections::VecDeque;

use snail_core::{ClockDomain, DurationNs, FrameId, TimestampNs};
use snail_protocol::{
    decode_frame_metadata, fec, fec_rs, FrameFlags, FrameMetadata, StreamId, VideoPacket,
    VideoShardPacket, FRAME_METADATA_LEN, HEADER_LEN, LAN_DATAGRAM_BYTES, MAX_LATE_FRAME_SHOW_NS,
    MAX_NACK_SHARDS, MAX_VIDEO_DATA_BYTES, MAX_VIDEO_PACKETS_PER_FRAME, MAX_VIDEO_PAYLOAD_BYTES,
    MAX_VIDEO_SHARDS_PER_FRAME, MAX_VIDEO_SHARD_BYTES,
};

pub(crate) const SYNTHETIC_FRAME_BYTES: usize = 4_096;
pub(crate) const APPLICATION_DATAGRAM_BYTES: usize = LAN_DATAGRAM_BYTES;
pub(crate) const MAX_INCOMPLETE_FRAMES: usize = 4;
/// Fast NACK: a frame short of a few shards is asked for and waited for,
/// holding newer finished frames so the decoder still gets them in order. With
/// `FAST_NACK_V1` that is [`MAX_NACK_SHARDS`] data shards, once; with
/// `FAST_NACK_V2`, up to a quarter of the frame, twice if there is time.
const NACK_MAX_HELD: usize = 3;
/// Quiet time after the tail of a frame before its gaps count as lost.
const NACK_TAIL_QUIET_NS: u64 = 500_000;
/// Quiet time that counts as lost even when the tail never arrived.
const NACK_QUIET_NS: u64 = 2_000_000;
/// Longest wait for the answer (`2.5 × rtt` below this), `FAST_NACK_V1`.
const NACK_MAX_WAIT_NS: u64 = 8_000_000;
/// Wait for the answer on top of `1.5 × rtt`, `FAST_NACK_V2`. One that cannot
/// come in time is not asked for.
const NACK_MAP_MARGIN_NS: u64 = 3_000_000;
/// Time every frame gets to arrive whole, even one sent after its display time.
const LATE_ASSEMBLY_NS: u64 = 30_000_000;
/// A keyframe weighs several frames and nothing after it can be shown without
/// it: it is waited for while its packets keep coming, up to this long.
const KEYFRAME_ASSEMBLY_NS: u64 = 250_000_000;
/// Silence that means the rest of a keyframe is not coming.
const KEYFRAME_QUIET_NS: u64 = 60_000_000;
pub(crate) const MAX_PCVR_FRAME_BYTES: usize = 4 * 1_024 * 1_024;
pub(crate) const MAX_ASSEMBLY_STORAGE_BYTES: usize = MAX_PCVR_FRAME_BYTES * MAX_INCOMPLETE_FRAMES;
const MAX_ASSEMBLY_FRAGMENTS: usize = 4_096;
const FRAGMENT_MASK_WORDS: usize = MAX_ASSEMBLY_FRAGMENTS / 64;
/// What a slot reserves up front. Larger frames grow it once and it stays.
const INITIAL_SLOT_BYTES: usize = 1_024 * 1_024;
const LEGACY_DATAGRAM_BYTES: usize = 1_200;
const VIDEO_FIXED_BYTES: usize = HEADER_LEN + MAX_VIDEO_PAYLOAD_BYTES - MAX_VIDEO_DATA_BYTES;
const FRAGMENT_DATA_BYTES: usize = LEGACY_DATAGRAM_BYTES - VIDEO_FIXED_BYTES;
#[cfg(test)]
pub(crate) const LEGACY_FRAGMENT_DATA_BYTES: usize = FRAGMENT_DATA_BYTES;
#[cfg(test)]
const SYNTHETIC_PACKET_COUNT: usize = SYNTHETIC_FRAME_BYTES.div_ceil(FRAGMENT_DATA_BYTES);

/// Whether a frame is so late that it is no longer worth decoding or showing.
/// Until then it is newer than the one on screen, and dropping it would also
/// break the reference chain of the next ones.
pub(crate) fn too_late_to_show(target_display_time: TimestampNs, now: TimestampNs) -> bool {
    now.as_nanos()
        >= target_display_time
            .as_nanos()
            .saturating_add(MAX_LATE_FRAME_SHOW_NS)
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct AssemblerConfig {
    pub maximum_frame_bytes: usize,
    pub exact_frame_bytes: Option<usize>,
    pub stream_id: StreamId,
    pub config_revision: u32,
    pub initial_frame_id: FrameId,
    pub maximum_incomplete_age: DurationNs,
    pub presentation_safety_margin: DurationNs,
}

impl AssemblerConfig {
    pub(crate) fn validate(self) -> Result<Self, AssemblyError> {
        if self.config_revision == 0 {
            return Err(AssemblyError::InvalidConfiguration("config_revision"));
        }
        if self.maximum_incomplete_age == DurationNs::ZERO {
            return Err(AssemblyError::InvalidConfiguration(
                "maximum_incomplete_age",
            ));
        }
        if self.maximum_frame_bytes == 0
            || self.maximum_frame_bytes > MAX_ASSEMBLY_STORAGE_BYTES / MAX_INCOMPLETE_FRAMES
            || self.maximum_frame_bytes.div_ceil(FRAGMENT_DATA_BYTES)
                > usize::from(MAX_VIDEO_PACKETS_PER_FRAME).min(MAX_ASSEMBLY_FRAGMENTS)
            || self
                .exact_frame_bytes
                .is_some_and(|length| length == 0 || length > self.maximum_frame_bytes)
        {
            return Err(AssemblyError::InvalidConfiguration("assembly storage"));
        }
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct CompleteVideoFrame {
    pub metadata: FrameMetadata,
    pub bytes: Box<[u8]>,
}

// Keep the M7 composition API compatible while M8 decoder wiring is staged.
pub(crate) type CompleteSyntheticFrame = CompleteVideoFrame;

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct AssemblyReport {
    pub fragments_accepted: u64,
    pub duplicate_fragments: u64,
    pub invalid_fragments: u64,
    pub late_fragments: u64,
    /// Novel accepted fragments by time remaining to deadline: <2, 2–5, 5–10, >=10 ms.
    pub accepted_deadline_slack_buckets: [u64; 4],
    /// Completed frames by final-fragment time remaining: <2, 2–5, 5–10, >=10 ms.
    pub completed_deadline_slack_buckets: [u64; 4],
    /// Rejected late fragments by time past deadline: <2, 2–5, 5–10, >=10 ms.
    pub late_deadline_overrun_buckets: [u64; 4],
    pub stale_fragments: u64,
    pub frames_completed: u64,
    pub incomplete_frames_expired: u64,
    pub incomplete_frames_evicted: u64,
    pub incomplete_frames_dropped_after_completion: u64,
    pub fec_recovered_shards: u64,
    pub fec_recovered_frames: u64,
    pub nack_requests: u64,
    /// Frames completed after asking for some of their shards again.
    pub nack_recovered_frames: u64,
    /// Parity shards discarded because interleaved FEC was not negotiated (RFC-0006).
    pub fec_parity_ignored: u64,
    pub late_reference_frames: u64,
    pub reference_loss_events: u64,
    pub peak_incomplete_frames: usize,
    pub peak_storage_bytes: usize,
    pub retained_incomplete_frames: usize,
    pub retained_storage_bytes: usize,
    pub last_completed_frame_id: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct AssemblyUpdate {
    pub completed: Option<CompleteSyntheticFrame>,
    pub disposition: FragmentDisposition,
    pub reassembly_ns: Option<u64>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum FragmentDisposition {
    Accepted,
    Duplicate,
    DroppedLate,
    DroppedStale,
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum SlotKind {
    Empty,
    Legacy {
        metadata: FrameMetadata,
        encoded_frame_len: usize,
    },
    Compact {
        frame_id: FrameId,
        config_revision: u32,
        target_display_time: TimestampNs,
        flags: FrameFlags,
        payload_total_len: usize,
        shard_bytes: usize,
        data_shards: u16,
        parity_shards: u16,
        group_size: u8,
    },
}

impl SlotKind {
    const fn is_active(self) -> bool {
        !matches!(self, Self::Empty)
    }

    const fn frame_id(self) -> FrameId {
        match self {
            Self::Empty => FrameId::new(0),
            Self::Legacy { metadata, .. } => metadata.frame_id,
            Self::Compact { frame_id, .. } => frame_id,
        }
    }

    const fn target_display_time(self) -> TimestampNs {
        match self {
            Self::Empty => TimestampNs::new(ClockDomain::Headset, 0),
            Self::Legacy { metadata, .. } => metadata.target_display_time,
            Self::Compact {
                target_display_time,
                ..
            } => target_display_time,
        }
    }

    const fn flags(self) -> FrameFlags {
        match self {
            Self::Empty => FrameFlags::DISCARDABLE,
            Self::Legacy { metadata, .. } => metadata.flags,
            Self::Compact { flags, .. } => flags,
        }
    }
}

/// A finished frame waiting behind an older one that was asked for again.
#[derive(Debug)]
struct HeldFrame {
    frame: CompleteSyntheticFrame,
    reassembly_ns: u64,
    slack: DurationNs,
    recovered_by_fec: bool,
    recovered_by_nack: bool,
}

#[derive(Debug)]
struct FrameSlot {
    kind: SlotKind,
    first_seen: TimestampNs,
    last_packet_at: TimestampNs,
    /// The last data shard or a parity shard has arrived.
    tail_seen: bool,
    /// Set once this frame was asked for again: how long to wait for it.
    nack_until: Option<TimestampNs>,
    nack_requests: u8,
    /// Reed-Solomon blocks of this frame; `None` is XOR parity, or none.
    blocks: Option<u16>,
    received_mask: [u64; FRAGMENT_MASK_WORDS],
    parity_mask: [u64; FRAGMENT_MASK_WORDS],
    received_count: usize,
    recovered_any_shard: bool,
    bytes: Vec<u8>,
    parity_bytes: Box<[u8]>,
}

impl FrameSlot {
    fn new(maximum_frame_bytes: usize) -> Self {
        let max_data_shards = (FRAME_METADATA_LEN + maximum_frame_bytes)
            .div_ceil(MAX_VIDEO_SHARD_BYTES)
            .max(1);
        let max_parity_shards = max_data_shards
            .min(usize::from(fec::MAX_PARITY_SHARDS_PER_FRAME))
            .clamp(8, MAX_ASSEMBLY_FRAGMENTS);
        Self {
            kind: SlotKind::Empty,
            first_seen: TimestampNs::new(ClockDomain::Headset, 0),
            last_packet_at: TimestampNs::new(ClockDomain::Headset, 0),
            tail_seen: false,
            nack_until: None,
            nack_requests: 0,
            blocks: None,
            received_mask: [0; FRAGMENT_MASK_WORDS],
            parity_mask: [0; FRAGMENT_MASK_WORDS],
            received_count: 0,
            recovered_any_shard: false,
            bytes: vec![0; (FRAME_METADATA_LEN + maximum_frame_bytes).min(INITIAL_SLOT_BYTES)],
            parity_bytes: vec![0; max_parity_shards * MAX_VIDEO_SHARD_BYTES].into_boxed_slice(),
        }
    }

    fn reset(&mut self) {
        self.kind = SlotKind::Empty;
        self.received_mask = [0; FRAGMENT_MASK_WORDS];
        self.parity_mask = [0; FRAGMENT_MASK_WORDS];
        self.received_count = 0;
        self.recovered_any_shard = false;
        self.tail_seen = false;
        self.nack_until = None;
        self.nack_requests = 0;
        self.blocks = None;
    }

    /// A keyframe, or a frame that recovers like one, whose packets keep
    /// coming (see [`KEYFRAME_ASSEMBLY_NS`]).
    fn awaits_keyframe(&self, now: TimestampNs) -> bool {
        let since = |then: TimestampNs| now.as_nanos().saturating_sub(then.as_nanos());
        let flags = self.kind.flags();
        (flags.contains(FrameFlags::KEYFRAME) || flags.contains(FrameFlags::RECOVERY))
            && since(self.first_seen) <= KEYFRAME_ASSEMBLY_NS
            && since(self.last_packet_at) <= KEYFRAME_QUIET_NS
    }

    /// The data shards to ask for, one list per Reed-Solomon block: what its
    /// parity cannot replace. Without blocks, all that are missing.
    fn short_of(&self) -> impl Iterator<Item = (usize, impl Iterator<Item = u16> + '_)> + '_ {
        let (data_shards, parity_shards) = match self.kind {
            SlotKind::Compact {
                data_shards,
                parity_shards,
                ..
            } => (data_shards, parity_shards),
            _ => (0, 0),
        };
        let every = usize::from(self.blocks.unwrap_or(1));
        (0..every as u16).map(move |block| {
            let missing = (block..data_shards)
                .step_by(every)
                .filter(move |&index| !self.has_fragment(index));
            let spare = if self.blocks.is_some() {
                (block..parity_shards)
                    .step_by(every)
                    .filter(|&index| self.has_parity(index))
                    .count()
            } else {
                0
            };
            (missing.clone().count().saturating_sub(spare), missing)
        })
    }

    /// Whether the frame can be completed by asking for a few shards.
    fn can_ask(&self, mode: NackMode) -> bool {
        let SlotKind::Compact { data_shards, .. } = self.kind else {
            return false;
        };
        let most = match mode {
            NackMode::List => MAX_NACK_SHARDS,
            NackMode::Map => (usize::from(data_shards) / 4).max(MAX_NACK_SHARDS),
        };
        let short: usize = self.short_of().map(|(count, _)| count).sum();
        (1..=most).contains(&short)
    }

    fn nack_shards(&self) -> Vec<u16> {
        let mut shards: Vec<u16> = self
            .short_of()
            .flat_map(|(count, missing)| missing.take(count))
            .collect();
        shards.sort_unstable();
        shards
    }

    /// Grows the slot to hold `length` bytes, which the caller has already
    /// checked against the configured maximum. It never shrinks.
    fn ensure_length(&mut self, length: usize) {
        if length > self.bytes.len() {
            self.bytes.resize(length, 0);
        }
    }

    fn has_fragment(&self, index: u16) -> bool {
        let word = usize::from(index) / 64;
        let bit = usize::from(index) % 64;
        (self.received_mask[word] & (1_u64 << bit)) != 0
    }

    fn mark_fragment(&mut self, index: u16) {
        let word = usize::from(index) / 64;
        let bit = usize::from(index) % 64;
        self.received_mask[word] |= 1_u64 << bit;
    }

    fn has_parity(&self, group: u16) -> bool {
        let word = usize::from(group) / 64;
        let bit = usize::from(group) % 64;
        (self.parity_mask[word] & (1_u64 << bit)) != 0
    }

    fn mark_parity(&mut self, group: u16) {
        let word = usize::from(group) / 64;
        let bit = usize::from(group) % 64;
        self.parity_mask[word] |= 1_u64 << bit;
    }

    /// Repairs what the arrival of shard `index` (data or parity) allows, and
    /// returns how many shards that gave.
    fn try_recover(&mut self, index: u16) -> u64 {
        let SlotKind::Compact {
            payload_total_len,
            shard_bytes,
            data_shards,
            parity_shards,
            ..
        } = self.kind
        else {
            return 0;
        };
        let Some(blocks) = self.blocks else {
            return if parity_shards > 0 {
                u64::from(self.try_recover_group(fec::parity_group(index, parity_shards)))
            } else {
                0
            };
        };
        let (received, parity) = (self.received_mask, self.parity_mask);
        let has = |mask: &[u64], index: u16| mask[usize::from(index) / 64] >> (index % 64) & 1 != 0;
        let repaired = fec_rs::repair_block(
            index % blocks,
            (blocks, data_shards, parity_shards),
            shard_bytes,
            &mut self.bytes[..payload_total_len],
            &self.parity_bytes,
            |index| has(&received, index),
            |index| has(&parity, index),
        );
        for &index in &repaired {
            self.mark_fragment(index);
        }
        self.received_count += repaired.len();
        self.recovered_any_shard |= !repaired.is_empty();
        repaired.len() as u64
    }

    fn try_recover_group(&mut self, group: u16) -> bool {
        let SlotKind::Compact {
            payload_total_len,
            shard_bytes,
            data_shards,
            parity_shards,
            ..
        } = self.kind
        else {
            return false;
        };
        if parity_shards == 0 || group >= parity_shards || !self.has_parity(group) {
            return false;
        }
        let mut missing = None;
        let mut idx = group;
        while idx < data_shards {
            if !self.has_fragment(idx) {
                if missing.is_some() {
                    return false;
                }
                missing = Some(idx);
            }
            let Some(next) = idx.checked_add(parity_shards) else {
                break;
            };
            idx = next;
        }
        let Some(missing_idx) = missing else {
            return false;
        };
        let parity_offset = usize::from(group) * shard_bytes;
        let mut recovered = [0_u8; MAX_VIDEO_SHARD_BYTES];
        let bytes_ref = &self.bytes;
        let parity_ref = &self.parity_bytes[parity_offset..parity_offset + shard_bytes];
        let ok = fec::recover_single_missing_shard(
            group,
            data_shards,
            parity_shards,
            missing_idx,
            shard_bytes,
            parity_ref,
            &mut recovered[..shard_bytes],
            |idx| {
                let off = usize::from(idx) * shard_bytes;
                let len = shard_bytes.min(payload_total_len - off);
                Some(&bytes_ref[off..off + len])
            },
        );
        if !ok {
            return false;
        }
        let dst_off = usize::from(missing_idx) * shard_bytes;
        let dst_len = shard_bytes.min(payload_total_len - dst_off);
        self.bytes[dst_off..dst_off + dst_len].copy_from_slice(&recovered[..dst_len]);
        self.mark_fragment(missing_idx);
        self.received_count += 1;
        self.recovered_any_shard = true;
        true
    }
}

/// The message that asks for lost shards again.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum NackMode {
    /// `VideoNack`, `FAST_NACK_V1`.
    List,
    /// `VideoNackMap`, `FAST_NACK_V2`.
    Map,
}

#[derive(Debug)]
pub(crate) struct VideoAssembler {
    config: AssemblerConfig,
    slots: [FrameSlot; MAX_INCOMPLETE_FRAMES],
    last_completed: Option<FrameId>,
    reference_loss_window: ReferenceLossWindow,
    report: AssemblyReport,
    /// Whether parity shards may be stored and used for recovery.
    parity_recovery: bool,
    /// Whether that parity is Reed-Solomon.
    reed_solomon: bool,
    /// Round trip to the PC when fast NACK was negotiated.
    nack: Option<(NackMode, u64)>,
    /// Newest frame any shard was seen for.
    newest_seen: FrameId,
    /// Time of the last [`Self::expire`].
    checked_at: TimestampNs,
    /// Finished frames waiting for an older one, ascending.
    held: VecDeque<HeldFrame>,
}

const REFERENCE_LOSS_WINDOW_BITS: u64 = 64;

#[derive(Debug, Default)]
struct ReferenceLossWindow {
    newest_frame: Option<FrameId>,
    seen: u64,
}

impl ReferenceLossWindow {
    fn insert(&mut self, frame_id: FrameId) -> bool {
        let Some(newest_frame) = self.newest_frame else {
            self.newest_frame = Some(frame_id);
            self.seen = 1;
            return true;
        };

        if frame_id > newest_frame {
            let advance = frame_id.get() - newest_frame.get();
            self.seen = if advance >= REFERENCE_LOSS_WINDOW_BITS {
                0
            } else {
                self.seen << advance
            };
            self.newest_frame = Some(frame_id);
            self.seen |= 1;
            return true;
        }

        let age = newest_frame.get() - frame_id.get();
        if age >= REFERENCE_LOSS_WINDOW_BITS {
            return false;
        }
        let bit = 1_u64 << age;
        if self.seen & bit != 0 {
            return false;
        }
        self.seen |= bit;
        true
    }
}

pub(crate) type SyntheticAssembler = VideoAssembler;

impl VideoAssembler {
    pub(crate) fn new(config: AssemblerConfig) -> Result<Self, AssemblyError> {
        let config = config.validate()?;
        Ok(Self {
            config,
            slots: std::array::from_fn(|_| FrameSlot::new(config.maximum_frame_bytes)),
            last_completed: None,
            reference_loss_window: ReferenceLossWindow::default(),
            report: AssemblyReport::default(),
            parity_recovery: true,
            reed_solomon: false,
            nack: None,
            newest_seen: FrameId::new(0),
            checked_at: TimestampNs::new(ClockDomain::Headset, 0),
            held: VecDeque::with_capacity(NACK_MAX_HELD),
        })
    }

    /// Discards parity shards instead of using them for recovery.
    ///
    /// Required unless the session negotiated v0.6 interleaved FEC: a v0.5
    /// sender may use either the contiguous or the interleaved grouping rule
    /// under identical headers, so its parity cannot be interpreted safely.
    pub(crate) fn disable_parity_recovery(&mut self) {
        self.parity_recovery = false;
    }

    /// The parity of this session is Reed-Solomon (`REED_SOLOMON_VIDEO_FEC`).
    pub(crate) fn use_reed_solomon(&mut self) {
        self.reed_solomon = true;
    }

    /// Enables fast NACK with the current round-trip estimate, or updates it.
    pub(crate) fn set_nack(&mut self, mode: NackMode, rtt_ns: u64) {
        self.nack = Some((mode, rtt_ns));
    }

    fn nack_wait_ns(mode: NackMode, rtt_ns: u64) -> u64 {
        match mode {
            NackMode::List => (rtt_ns.saturating_mul(5) / 2).min(NACK_MAX_WAIT_NS),
            NackMode::Map => (rtt_ns.saturating_mul(3) / 2).saturating_add(NACK_MAP_MARGIN_NS),
        }
    }

    /// Until when the packets of a frame are taken: its display time, or
    /// [`LATE_ASSEMBLY_NS`] after its first packet (`first_seen`, `None` when
    /// this is it) if that is later. The frames of a game that lags leave the
    /// PC after their display time and still replace an older one.
    fn deadline(
        &self,
        target_display_time: TimestampNs,
        first_seen: Option<TimestampNs>,
        now: TimestampNs,
    ) -> Result<TimestampNs, AssemblyError> {
        let deadline = target_display_time
            .checked_sub(self.config.presentation_safety_margin)
            .ok_or(AssemblyError::InvalidDeadline)?;
        let first_seen = first_seen.unwrap_or(now);
        if too_late_to_show(target_display_time, first_seen) {
            return Ok(deadline);
        }
        let grace = first_seen.as_nanos().saturating_add(LATE_ASSEMBLY_NS);
        Ok(TimestampNs::new(
            deadline.domain(),
            deadline.as_nanos().max(grace),
        ))
    }

    /// Whether a keyframe is on its way: asking for another would only make
    /// both later.
    pub(crate) fn keyframe_arriving(&self) -> bool {
        self.slots
            .iter()
            .any(|slot| slot.awaits_keyframe(self.checked_at))
    }

    /// The slot where `frame_id` is being assembled.
    fn slot_of(&self, frame_id: FrameId) -> Option<&FrameSlot> {
        self.slots
            .iter()
            .find(|slot| slot.kind.is_active() && slot.kind.frame_id() == frame_id)
    }

    /// Whether newer frames must still wait for the frame in `slot`: its
    /// answer is pending, or it can still be asked for with time to spare.
    fn awaits_nack(&self, slot: &FrameSlot, now: TimestampNs) -> bool {
        let Some((mode, rtt_ns)) = self.nack else {
            return false;
        };
        if !slot.kind.is_active() {
            return false;
        }
        let Ok(deadline) =
            self.deadline(slot.kind.target_display_time(), Some(slot.first_seen), now)
        else {
            return false;
        };
        let answer_pending = slot.nack_until.is_some_and(|until| now <= until);
        let most = match mode {
            NackMode::List => 1,
            NackMode::Map => 2,
        };
        let wait = Self::nack_wait_ns(mode, rtt_ns);
        let in_time = if answer_pending {
            now <= deadline
        } else {
            slot.nack_requests < most && now.as_nanos().saturating_add(wait) <= deadline.as_nanos()
        };
        in_time && slot.can_ask(mode)
    }

    /// The next request to send: a frame and its shards, ascending.
    pub(crate) fn poll_nack(&mut self, now: TimestampNs) -> Option<(FrameId, Vec<u16>)> {
        let (mode, rtt_ns) = self.nack?;
        let index = self.slots.iter().position(|slot| {
            let quiet = now
                .as_nanos()
                .saturating_sub(slot.last_packet_at.as_nanos());
            let due = match slot.nack_until {
                Some(until) => now > until,
                None => {
                    self.newest_seen > slot.kind.frame_id()
                        || quiet >= NACK_QUIET_NS
                        || (slot.tail_seen && quiet >= NACK_TAIL_QUIET_NS)
                }
            };
            due && self.awaits_nack(slot, now)
        })?;
        let slot = &mut self.slots[index];
        let wait = Self::nack_wait_ns(mode, rtt_ns);
        slot.nack_until = Some(TimestampNs::new(
            now.domain(),
            now.as_nanos().saturating_add(wait),
        ));
        slot.nack_requests += 1;
        self.report.nack_requests = self.report.nack_requests.saturating_add(1);
        Some((slot.kind.frame_id(), slot.nack_shards()))
    }

    /// The oldest held frame once nothing older is being waited for. Call it
    /// every loop iteration. `sink_ready` spaces the releases so one held
    /// frame does not overwrite another that the decoder has not read; a full
    /// queue releases regardless.
    pub(crate) fn take_released(
        &mut self,
        now: TimestampNs,
        sink_ready: bool,
    ) -> Option<AssemblyUpdate> {
        let next = self.held.front()?.frame.metadata.frame_id;
        let blocked = self
            .slots
            .iter()
            .any(|slot| slot.kind.frame_id() < next && self.awaits_nack(slot, now));
        if (blocked || !sink_ready) && self.held.len() < NACK_MAX_HELD {
            return None;
        }
        let held = self.held.pop_front()?;
        Some(self.finish_frame(held))
    }

    pub(crate) fn push(
        &mut self,
        packet: VideoPacket<'_>,
        now: TimestampNs,
    ) -> Result<AssemblyUpdate, AssemblyError> {
        self.expire(now)?;
        self.validate_packet(packet, now)?;
        if let Some(early) = self.check_stale_or_late(
            packet.metadata.frame_id,
            packet.metadata.target_display_time,
            packet.metadata.flags,
            now,
        )? {
            return Ok(early);
        }
        let deadline = packet
            .metadata
            .target_display_time
            .checked_sub(self.config.presentation_safety_margin)
            .ok_or(AssemblyError::InvalidDeadline)?;

        let slot_index = self.slot_for(packet.metadata.frame_id, now);
        let slot = &mut self.slots[slot_index];
        match slot.kind {
            SlotKind::Empty => {
                slot.kind = SlotKind::Legacy {
                    metadata: packet.metadata,
                    encoded_frame_len: packet.encoded_frame_len as usize,
                };
                slot.first_seen = now;
                slot.received_mask = [0; FRAGMENT_MASK_WORDS];
                slot.parity_mask = [0; FRAGMENT_MASK_WORDS];
                slot.received_count = 0;
                slot.recovered_any_shard = false;
            }
            SlotKind::Legacy {
                metadata,
                encoded_frame_len,
            } if metadata == packet.metadata
                && encoded_frame_len == packet.encoded_frame_len as usize => {}
            _ => {
                self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
                return Err(AssemblyError::MetadataMismatch);
            }
        }

        slot.ensure_length(packet.encoded_frame_len as usize);
        slot.last_packet_at = now;
        let offset = packet.fragment_offset as usize;
        let end = offset + packet.payload.len();
        if slot.has_fragment(packet.packet_index) {
            if slot.bytes[offset..end] != *packet.payload {
                self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
                return Err(AssemblyError::ConflictingDuplicate);
            }
            self.report.duplicate_fragments = self.report.duplicate_fragments.saturating_add(1);
            return Ok(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::Duplicate,
                reassembly_ns: None,
            });
        }
        slot.bytes[offset..end].copy_from_slice(packet.payload);
        slot.mark_fragment(packet.packet_index);
        slot.received_count += 1;
        let received_count = slot.received_count;
        let slack = self.record_fragment_accepted(deadline, now)?;

        let expected_packets = (packet.encoded_frame_len as usize).div_ceil(FRAGMENT_DATA_BYTES);
        if received_count != expected_packets {
            self.update_retained_metrics();
            return Ok(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::Accepted,
                reassembly_ns: None,
            });
        }

        let slot = &mut self.slots[slot_index];
        let metadata = packet.metadata;
        let encoded_len = packet.encoded_frame_len as usize;
        let reassembly_ns = now.as_nanos().saturating_sub(slot.first_seen.as_nanos());
        let bytes: Box<[u8]> = slot.bytes[..encoded_len].into();
        slot.reset();
        Ok(self.complete_frame(
            HeldFrame {
                frame: CompleteSyntheticFrame { metadata, bytes },
                reassembly_ns,
                slack,
                recovered_by_fec: false,
                recovered_by_nack: false,
            },
            now,
        ))
    }

    pub(crate) fn push_shard(
        &mut self,
        packet: VideoShardPacket<'_>,
        now: TimestampNs,
    ) -> Result<AssemblyUpdate, AssemblyError> {
        self.expire(now)?;
        self.validate_shard(&packet, now)?;
        if let Some(early) = self.check_stale_or_late(
            packet.frame_id,
            packet.target_display_time,
            packet.flags,
            now,
        )? {
            return Ok(early);
        }
        if packet.is_parity() && !self.parity_recovery {
            self.report.fec_parity_ignored = self.report.fec_parity_ignored.saturating_add(1);
            return Ok(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::Accepted,
                reassembly_ns: None,
            });
        }
        let deadline = packet
            .target_display_time
            .checked_sub(self.config.presentation_safety_margin)
            .ok_or(AssemblyError::InvalidDeadline)?;

        self.newest_seen = self.newest_seen.max(packet.frame_id);
        let payload_total_len = packet.payload_total_len as usize;
        let shard_bytes = usize::from(packet.shard_bytes);
        let slot_index = self.slot_for(packet.frame_id, now);
        let slot = &mut self.slots[slot_index];
        match slot.kind {
            SlotKind::Empty => {
                slot.kind = SlotKind::Compact {
                    frame_id: packet.frame_id,
                    config_revision: packet.config_revision,
                    target_display_time: packet.target_display_time,
                    flags: packet.flags,
                    payload_total_len,
                    shard_bytes,
                    data_shards: packet.data_shards,
                    parity_shards: packet.parity_shards,
                    group_size: packet.group_size,
                };
                slot.blocks = (self.reed_solomon && self.parity_recovery)
                    .then(|| fec_rs::blocks(packet.data_shards, packet.parity_shards))
                    .flatten();
                slot.first_seen = now;
                slot.received_mask = [0; FRAGMENT_MASK_WORDS];
                slot.parity_mask = [0; FRAGMENT_MASK_WORDS];
                slot.received_count = 0;
                slot.recovered_any_shard = false;
            }
            SlotKind::Compact {
                frame_id,
                config_revision,
                target_display_time,
                flags,
                payload_total_len: existing_total,
                shard_bytes: existing_stride,
                data_shards,
                parity_shards,
                group_size,
            } if frame_id == packet.frame_id
                && config_revision == packet.config_revision
                && target_display_time == packet.target_display_time
                && flags == packet.flags
                && existing_total == payload_total_len
                && existing_stride == shard_bytes
                && data_shards == packet.data_shards
                && parity_shards == packet.parity_shards
                && group_size == packet.group_size => {}
            _ => {
                self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
                return Err(AssemblyError::MetadataMismatch);
            }
        }

        slot.ensure_length(payload_total_len);
        slot.last_packet_at = now;
        slot.tail_seen |= packet.shard_index.saturating_add(1) >= packet.data_shards;
        let fec_recovered_delta = if packet.is_parity() {
            let group = packet.shard_index - packet.data_shards;
            let p_off = usize::from(group) * shard_bytes;
            let p_end = p_off + shard_bytes;
            if slot.has_parity(group) {
                if slot.parity_bytes[p_off..p_end] != *packet.payload {
                    self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
                    return Err(AssemblyError::ConflictingDuplicate);
                }
                self.report.duplicate_fragments = self.report.duplicate_fragments.saturating_add(1);
                return Ok(AssemblyUpdate {
                    completed: None,
                    disposition: FragmentDisposition::Duplicate,
                    reassembly_ns: None,
                });
            }
            slot.parity_bytes[p_off..p_end].copy_from_slice(packet.payload);
            slot.mark_parity(group);
            slot.try_recover(group)
        } else {
            let offset = usize::from(packet.shard_index) * shard_bytes;
            let end = offset + packet.payload.len();
            if slot.has_fragment(packet.shard_index) {
                if slot.bytes[offset..end] != *packet.payload {
                    self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
                    return Err(AssemblyError::ConflictingDuplicate);
                }
                self.report.duplicate_fragments = self.report.duplicate_fragments.saturating_add(1);
                return Ok(AssemblyUpdate {
                    completed: None,
                    disposition: FragmentDisposition::Duplicate,
                    reassembly_ns: None,
                });
            }
            slot.bytes[offset..end].copy_from_slice(packet.payload);
            slot.mark_fragment(packet.shard_index);
            slot.received_count += 1;
            if self.parity_recovery {
                slot.try_recover(packet.shard_index)
            } else {
                0
            }
        };
        let received_count = slot.received_count;
        self.report.fec_recovered_shards = self
            .report
            .fec_recovered_shards
            .saturating_add(fec_recovered_delta);
        let slack = self.record_fragment_accepted(deadline, now)?;

        if received_count != usize::from(packet.data_shards) {
            self.update_retained_metrics();
            return Ok(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::Accepted,
                reassembly_ns: None,
            });
        }

        let slot = &mut self.slots[slot_index];
        let reassembly_ns = now.as_nanos().saturating_sub(slot.first_seen.as_nanos());
        let recovered_by_fec = slot.recovered_any_shard;
        let recovered_by_nack = slot.nack_until.is_some();
        let meta_decode = decode_frame_metadata(&slot.bytes[..FRAME_METADATA_LEN]);
        let Ok(metadata) = meta_decode else {
            slot.reset();
            self.update_retained_metrics();
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::MetadataMismatch);
        };
        if metadata.frame_id != packet.frame_id
            || metadata.config_revision != packet.config_revision
            || metadata.target_display_time != packet.target_display_time
            || metadata.flags != packet.flags
        {
            slot.reset();
            self.update_retained_metrics();
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::MetadataMismatch);
        }
        let bytes: Box<[u8]> = slot.bytes[FRAME_METADATA_LEN..payload_total_len].into();
        slot.reset();
        Ok(self.complete_frame(
            HeldFrame {
                frame: CompleteSyntheticFrame { metadata, bytes },
                reassembly_ns,
                slack,
                recovered_by_fec,
                recovered_by_nack,
            },
            now,
        ))
    }

    fn check_stale_or_late(
        &mut self,
        frame_id: FrameId,
        target_display_time: TimestampNs,
        flags: FrameFlags,
        now: TimestampNs,
    ) -> Result<Option<AssemblyUpdate>, AssemblyError> {
        if self
            .last_completed
            .is_some_and(|completed| frame_id <= completed)
            || self
                .held
                .iter()
                .any(|held| held.frame.metadata.frame_id == frame_id)
        {
            self.report.stale_fragments = self.report.stale_fragments.saturating_add(1);
            return Ok(Some(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::DroppedStale,
                reassembly_ns: None,
            }));
        }
        let slot = self.slot_of(frame_id);
        let deadline = self.deadline(target_display_time, slot.map(|slot| slot.first_seen), now)?;
        if now > deadline && !slot.is_some_and(|slot| slot.awaits_keyframe(now)) {
            self.report.late_fragments = self.report.late_fragments.saturating_add(1);
            let overrun = now
                .checked_duration_since(deadline)
                .map_err(|_| AssemblyError::NonMonotonicTime)?;
            record_deadline_bucket(&mut self.report.late_deadline_overrun_buckets, overrun);
            if is_reference(flags) {
                record_reference_loss(
                    &mut self.report,
                    &mut self.reference_loss_window,
                    frame_id,
                    true,
                );
            }
            return Ok(Some(AssemblyUpdate {
                completed: None,
                disposition: FragmentDisposition::DroppedLate,
                reassembly_ns: None,
            }));
        }
        Ok(None)
    }

    fn record_fragment_accepted(
        &mut self,
        deadline: TimestampNs,
        now: TimestampNs,
    ) -> Result<DurationNs, AssemblyError> {
        self.report.fragments_accepted = self.report.fragments_accepted.saturating_add(1);
        // Against the display time; a late frame has none left.
        let slack = DurationNs::new(deadline.as_nanos().saturating_sub(now.as_nanos()));
        record_deadline_bucket(&mut self.report.accepted_deadline_slack_buckets, slack);
        Ok(slack)
    }

    /// Delivers a finished frame, or holds it behind an older one that may
    /// still arrive through a NACK.
    fn complete_frame(&mut self, held: HeldFrame, now: TimestampNs) -> AssemblyUpdate {
        let frame_id = held.frame.metadata.frame_id;
        let wait = self
            .held
            .front()
            .is_some_and(|oldest| oldest.frame.metadata.frame_id < frame_id)
            || self
                .slots
                .iter()
                .any(|slot| slot.kind.frame_id() < frame_id && self.awaits_nack(slot, now));
        if !wait {
            return self.finish_frame(held);
        }
        let position = self
            .held
            .partition_point(|other| other.frame.metadata.frame_id < frame_id);
        self.held.insert(position, held);
        self.update_retained_metrics();
        AssemblyUpdate {
            completed: None,
            disposition: FragmentDisposition::Accepted,
            reassembly_ns: None,
        }
    }

    fn finish_frame(&mut self, held: HeldFrame) -> AssemblyUpdate {
        let HeldFrame {
            frame,
            reassembly_ns,
            slack,
            recovered_by_fec,
            recovered_by_nack,
        } = held;
        let frame_id = frame.metadata.frame_id;
        self.last_completed = Some(frame_id);
        self.report.frames_completed = self.report.frames_completed.saturating_add(1);
        if recovered_by_fec {
            self.report.fec_recovered_frames = self.report.fec_recovered_frames.saturating_add(1);
        }
        if recovered_by_nack {
            self.report.nack_recovered_frames = self.report.nack_recovered_frames.saturating_add(1);
        }
        record_deadline_bucket(&mut self.report.completed_deadline_slack_buckets, slack);
        self.report.last_completed_frame_id = Some(frame_id.get());
        for candidate in &mut self.slots {
            if candidate.kind.is_active() && candidate.kind.frame_id() < frame_id {
                if is_reference(candidate.kind.flags()) {
                    record_reference_loss(
                        &mut self.report,
                        &mut self.reference_loss_window,
                        candidate.kind.frame_id(),
                        false,
                    );
                }
                candidate.reset();
                self.report.incomplete_frames_dropped_after_completion = self
                    .report
                    .incomplete_frames_dropped_after_completion
                    .saturating_add(1);
            }
        }
        self.update_retained_metrics();
        AssemblyUpdate {
            completed: Some(frame),
            disposition: FragmentDisposition::Accepted,
            reassembly_ns: Some(reassembly_ns),
        }
    }

    pub(crate) fn expire(&mut self, now: TimestampNs) -> Result<(), AssemblyError> {
        ensure_headset_time(now)?;
        self.checked_at = now;
        for index in 0..self.slots.len() {
            let slot = &self.slots[index];
            if !slot.kind.is_active() {
                continue;
            }
            let age = now
                .checked_duration_since(slot.first_seen)
                .map_err(|_| AssemblyError::NonMonotonicTime)?;
            let deadline =
                self.deadline(slot.kind.target_display_time(), Some(slot.first_seen), now)?;
            let expired = age > self.config.maximum_incomplete_age || now > deadline;
            let slot = &mut self.slots[index];
            if expired && !slot.awaits_keyframe(now) {
                if is_reference(slot.kind.flags()) {
                    record_reference_loss(
                        &mut self.report,
                        &mut self.reference_loss_window,
                        slot.kind.frame_id(),
                        false,
                    );
                }
                slot.reset();
                self.report.incomplete_frames_expired =
                    self.report.incomplete_frames_expired.saturating_add(1);
            }
        }
        self.update_retained_metrics();
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        self.held.clear();
        for slot in &mut self.slots {
            slot.reset();
        }
        self.update_retained_metrics();
    }

    pub(crate) const fn report(&self) -> AssemblyReport {
        self.report
    }

    fn validate_shard(
        &mut self,
        packet: &VideoShardPacket<'_>,
        now: TimestampNs,
    ) -> Result<(), AssemblyError> {
        ensure_headset_time(now)?;
        let encoded_len = (packet.payload_total_len as usize).saturating_sub(FRAME_METADATA_LEN);
        let max_parity_bytes = self.slots[0].parity_bytes.len();
        let total_shards = usize::from(packet.data_shards) + usize::from(packet.parity_shards);
        let invalid = packet.stream_id != self.config.stream_id
            || packet.config_revision != self.config.config_revision
            || packet.frame_id < self.config.initial_frame_id
            || packet.target_display_time.domain() != ClockDomain::Headset
            || packet.payload_total_len as usize <= FRAME_METADATA_LEN
            || encoded_len > self.config.maximum_frame_bytes
            || self
                .config
                .exact_frame_bytes
                .is_some_and(|length| length != encoded_len)
            || packet.shard_bytes == 0
            || usize::from(packet.shard_bytes) > MAX_VIDEO_SHARD_BYTES
            || packet.data_shards == 0
            || usize::from(packet.data_shards)
                != (packet.payload_total_len as usize).div_ceil(usize::from(packet.shard_bytes))
            || total_shards > usize::from(MAX_VIDEO_SHARDS_PER_FRAME)
            || total_shards > MAX_ASSEMBLY_FRAGMENTS
            || packet.shard_index as usize >= total_shards
            || (packet.parity_shards == 0 && packet.group_size != 0)
            || (packet.parity_shards > 0
                && self.reed_solomon
                && fec_rs::blocks(packet.data_shards, packet.parity_shards).is_none())
            || (packet.parity_shards > 0
                && (packet.parity_shards > packet.data_shards
                    || packet.parity_shards > fec::MAX_PARITY_SHARDS_PER_FRAME
                    // Without negotiated interleaved FEC, parity is discarded and
                    // the codec already validated the v0.5 shape (RFC-0006).
                    || (self.parity_recovery
                        && packet.group_size
                            != fec::max_group_size(packet.data_shards, packet.parity_shards))))
            || usize::from(packet.parity_shards) * usize::from(packet.shard_bytes)
                > max_parity_bytes
            || packet.payload.is_empty()
            || packet.payload.len() > usize::from(packet.shard_bytes);
        if invalid {
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::InvalidFragment);
        }
        let expected_len = if packet.is_parity() || packet.shard_index + 1 < packet.data_shards {
            usize::from(packet.shard_bytes)
        } else {
            (packet.payload_total_len as usize)
                - usize::from(packet.shard_index) * usize::from(packet.shard_bytes)
        };
        if packet.payload.len() != expected_len {
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::InvalidFragmentLayout);
        }
        Ok(())
    }

    fn validate_packet(
        &mut self,
        packet: VideoPacket<'_>,
        now: TimestampNs,
    ) -> Result<(), AssemblyError> {
        let invalid = packet.stream_id != self.config.stream_id
            || packet.metadata.config_revision != self.config.config_revision
            || packet.metadata.frame_id < self.config.initial_frame_id
            || packet.metadata.source_time.domain() != ClockDomain::Pc
            || packet.metadata.target_display_time.domain() != ClockDomain::Headset
            || packet.metadata.render_pose_time.domain() != ClockDomain::Headset
            || packet.encoded_frame_len == 0
            || packet.encoded_frame_len as usize > self.config.maximum_frame_bytes
            || self
                .config
                .exact_frame_bytes
                .is_some_and(|length| length != packet.encoded_frame_len as usize)
            || usize::from(packet.packet_count)
                != (packet.encoded_frame_len as usize).div_ceil(FRAGMENT_DATA_BYTES)
            || usize::from(packet.packet_count) > usize::from(MAX_VIDEO_PACKETS_PER_FRAME)
            || usize::from(packet.packet_count) > MAX_ASSEMBLY_FRAGMENTS
            || packet.packet_index >= packet.packet_count
            || packet.payload.is_empty()
            || packet.payload.len() > FRAGMENT_DATA_BYTES;
        ensure_headset_time(now)?;
        if invalid {
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::InvalidFragment);
        }
        let expected_offset = usize::from(packet.packet_index) * FRAGMENT_DATA_BYTES;
        let expected_len =
            FRAGMENT_DATA_BYTES.min(packet.encoded_frame_len as usize - expected_offset);
        if packet.fragment_offset as usize != expected_offset
            || packet.payload.len() != expected_len
        {
            self.report.invalid_fragments = self.report.invalid_fragments.saturating_add(1);
            return Err(AssemblyError::InvalidFragmentLayout);
        }
        Ok(())
    }

    fn slot_for(&mut self, frame_id: FrameId, now: TimestampNs) -> usize {
        if let Some(index) = self
            .slots
            .iter()
            .position(|slot| slot.kind.is_active() && slot.kind.frame_id() == frame_id)
        {
            return index;
        }
        if let Some(index) = self.slots.iter().position(|slot| !slot.kind.is_active()) {
            return index;
        }
        let index = self
            .slots
            .iter()
            .enumerate()
            .min_by_key(|(_, slot)| (slot.kind.frame_id(), slot.first_seen.as_nanos()))
            .map_or(0, |(index, _)| index);
        if is_reference(self.slots[index].kind.flags()) {
            record_reference_loss(
                &mut self.report,
                &mut self.reference_loss_window,
                self.slots[index].kind.frame_id(),
                false,
            );
        }
        self.slots[index].reset();
        self.report.incomplete_frames_evicted =
            self.report.incomplete_frames_evicted.saturating_add(1);
        self.slots[index].first_seen = now;
        index
    }

    fn update_retained_metrics(&mut self) {
        let count = self
            .slots
            .iter()
            .filter(|slot| slot.kind.is_active())
            .count();
        let bytes = count * self.config.maximum_frame_bytes;
        self.report.retained_incomplete_frames = count;
        self.report.retained_storage_bytes = bytes;
        self.report.peak_incomplete_frames = self.report.peak_incomplete_frames.max(count);
        self.report.peak_storage_bytes = self.report.peak_storage_bytes.max(bytes);
    }
}

fn is_reference(flags: FrameFlags) -> bool {
    flags.contains(FrameFlags::REFERENCE_FRAME) || flags.contains(FrameFlags::KEYFRAME)
}

fn record_deadline_bucket(buckets: &mut [u64; 4], distance: DurationNs) {
    let bucket = match distance.as_nanos() {
        0..2_000_000 => 0,
        2_000_000..5_000_000 => 1,
        5_000_000..10_000_000 => 2,
        _ => 3,
    };
    buckets[bucket] = buckets[bucket].saturating_add(1);
}

fn record_reference_loss(
    report: &mut AssemblyReport,
    reference_loss_window: &mut ReferenceLossWindow,
    frame_id: FrameId,
    late: bool,
) {
    if !reference_loss_window.insert(frame_id) {
        return;
    }
    report.reference_loss_events = report.reference_loss_events.saturating_add(1);
    if late {
        report.late_reference_frames = report.late_reference_frames.saturating_add(1);
    }
}

impl AssemblyReport {
    pub(crate) fn accumulate(&mut self, completed: Self) {
        self.nack_requests = self.nack_requests.saturating_add(completed.nack_requests);
        self.nack_recovered_frames = self
            .nack_recovered_frames
            .saturating_add(completed.nack_recovered_frames);
        self.fragments_accepted = self
            .fragments_accepted
            .saturating_add(completed.fragments_accepted);
        self.duplicate_fragments = self
            .duplicate_fragments
            .saturating_add(completed.duplicate_fragments);
        self.invalid_fragments = self
            .invalid_fragments
            .saturating_add(completed.invalid_fragments);
        self.late_fragments = self.late_fragments.saturating_add(completed.late_fragments);
        for (total, value) in self
            .accepted_deadline_slack_buckets
            .iter_mut()
            .zip(completed.accepted_deadline_slack_buckets)
        {
            *total = total.saturating_add(value);
        }
        for (total, value) in self
            .completed_deadline_slack_buckets
            .iter_mut()
            .zip(completed.completed_deadline_slack_buckets)
        {
            *total = total.saturating_add(value);
        }
        for (total, value) in self
            .late_deadline_overrun_buckets
            .iter_mut()
            .zip(completed.late_deadline_overrun_buckets)
        {
            *total = total.saturating_add(value);
        }
        self.stale_fragments = self
            .stale_fragments
            .saturating_add(completed.stale_fragments);
        self.frames_completed = self
            .frames_completed
            .saturating_add(completed.frames_completed);
        self.incomplete_frames_expired = self
            .incomplete_frames_expired
            .saturating_add(completed.incomplete_frames_expired);
        self.incomplete_frames_evicted = self
            .incomplete_frames_evicted
            .saturating_add(completed.incomplete_frames_evicted);
        self.incomplete_frames_dropped_after_completion = self
            .incomplete_frames_dropped_after_completion
            .saturating_add(completed.incomplete_frames_dropped_after_completion);
        self.fec_recovered_shards = self
            .fec_recovered_shards
            .saturating_add(completed.fec_recovered_shards);
        self.fec_recovered_frames = self
            .fec_recovered_frames
            .saturating_add(completed.fec_recovered_frames);
        self.fec_parity_ignored = self
            .fec_parity_ignored
            .saturating_add(completed.fec_parity_ignored);
        self.late_reference_frames = self
            .late_reference_frames
            .saturating_add(completed.late_reference_frames);
        self.reference_loss_events = self
            .reference_loss_events
            .saturating_add(completed.reference_loss_events);
        self.peak_incomplete_frames = self
            .peak_incomplete_frames
            .max(completed.peak_incomplete_frames);
        self.peak_storage_bytes = self.peak_storage_bytes.max(completed.peak_storage_bytes);
        self.retained_incomplete_frames = completed.retained_incomplete_frames;
        self.retained_storage_bytes = completed.retained_storage_bytes;
        if completed.last_completed_frame_id.is_some() {
            self.last_completed_frame_id = completed.last_completed_frame_id;
        }
    }
}

fn ensure_headset_time(now: TimestampNs) -> Result<(), AssemblyError> {
    if now.domain() != ClockDomain::Headset {
        return Err(AssemblyError::WrongClockDomain);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum AssemblyError {
    InvalidConfiguration(&'static str),
    WrongClockDomain,
    NonMonotonicTime,
    InvalidDeadline,
    InvalidFragment,
    InvalidFragmentLayout,
    MetadataMismatch,
    ConflictingDuplicate,
}

impl core::fmt::Display for AssemblyError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::InvalidConfiguration(field) => write!(formatter, "invalid assembler {field}"),
            Self::WrongClockDomain => formatter.write_str("expected headset assembly clock"),
            Self::NonMonotonicTime => formatter.write_str("assembly clock moved backwards"),
            Self::InvalidDeadline => formatter.write_str("frame deadline underflowed"),
            Self::InvalidFragment => formatter.write_str("invalid synthetic fragment"),
            Self::InvalidFragmentLayout => formatter.write_str("invalid synthetic fragment layout"),
            Self::MetadataMismatch => formatter.write_str("frame fragment metadata changed"),
            Self::ConflictingDuplicate => formatter.write_str("duplicate fragment bytes changed"),
        }
    }
}

impl std::error::Error for AssemblyError {}

#[cfg(test)]
mod tests {
    use snail_core::{ClockDomain, DurationNs, FrameId, Pose, TimestampNs};
    use snail_protocol::{FrameFlags, FrameMetadata, Sequence, StreamId, VideoPacket};

    use super::*;

    const STREAM: StreamId = match StreamId::new(7) {
        Some(value) => value,
        None => panic!("test stream is nonzero"),
    };

    #[test]
    fn reordered_and_duplicate_fragments_complete_exact_bytes() {
        let mut assembler = assembler();
        let now = headset(1_000_000);
        assert_eq!(
            push(&mut assembler, 1, 3, now).disposition,
            FragmentDisposition::Accepted
        );
        assert_eq!(
            push(&mut assembler, 1, 0, now).disposition,
            FragmentDisposition::Accepted
        );
        assert_eq!(
            push(&mut assembler, 1, 0, now).disposition,
            FragmentDisposition::Duplicate
        );
        assert_eq!(
            push(&mut assembler, 1, 2, now).disposition,
            FragmentDisposition::Accepted
        );
        let complete = push(&mut assembler, 1, 1, now)
            .completed
            .expect("four unique fragments complete the frame");
        assert_eq!(complete.metadata.frame_id, FrameId::new(1));
        assert!(complete
            .bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| *byte == synthetic_byte(FrameId::new(1), index)));
        assert_eq!(assembler.report().frames_completed, 1);
        assert_eq!(assembler.report().duplicate_fragments, 1);
        assert_eq!(assembler.report().retained_storage_bytes, 0);
    }

    #[test]
    fn endless_incomplete_frames_remain_four_slot_and_byte_bounded() {
        let mut assembler = assembler();
        for frame in 1..=100 {
            let _ = push(&mut assembler, frame, 0, headset(1_000_000 + frame));
            assert!(assembler.report().retained_incomplete_frames <= MAX_INCOMPLETE_FRAMES);
            assert!(assembler.report().retained_storage_bytes <= MAX_ASSEMBLY_STORAGE_BYTES);
        }
        let report = assembler.report();
        assert_eq!(report.peak_incomplete_frames, MAX_INCOMPLETE_FRAMES);
        assert_eq!(
            report.peak_storage_bytes,
            MAX_INCOMPLETE_FRAMES * SYNTHETIC_FRAME_BYTES
        );
        assert_eq!(
            report.incomplete_frames_evicted,
            (100 - MAX_INCOMPLETE_FRAMES) as u64
        );
    }

    #[test]
    fn newer_completion_releases_older_partial_and_stop_releases_all() {
        let mut assembler = assembler();
        let now = headset(1_000_000);
        let _ = push(&mut assembler, 1, 0, now);
        for packet_index in 0..SYNTHETIC_PACKET_COUNT {
            let update = push(&mut assembler, 2, packet_index, now);
            if packet_index + 1 == SYNTHETIC_PACKET_COUNT {
                assert!(update.completed.is_some());
            }
        }
        assert_eq!(
            assembler
                .report()
                .incomplete_frames_dropped_after_completion,
            1
        );
        let _ = push(&mut assembler, 3, 0, now);
        assembler.stop();
        assert_eq!(assembler.report().retained_incomplete_frames, 0);
        assert_eq!(assembler.report().retained_storage_bytes, 0);
    }

    /// The test frames are due at 100 ms.
    const TOO_LATE_NS: u64 = 100_000_000 + MAX_LATE_FRAME_SHOW_NS;

    /// A game that lags sends every frame after its display time.
    #[test]
    fn a_late_frame_is_assembled_if_it_comes_in_one_go() {
        let mut assembler = assembler();
        let late = 180_000_000;
        for index in 0..SYNTHETIC_PACKET_COUNT {
            let update = push(&mut assembler, 1, index, headset(late + index as u64));
            assembler.expire(headset(late + index as u64)).unwrap();
            assert_eq!(update.disposition, FragmentDisposition::Accepted);
            assert_eq!(
                update.completed.is_some(),
                index + 1 == SYNTHETIC_PACKET_COUNT
            );
        }
        // Another one whose packets stop coming is given up on.
        let _ = push(&mut assembler, 2, 0, headset(late));
        assembler
            .expire(headset(late + LATE_ASSEMBLY_NS + 1))
            .unwrap();
        assert_eq!(assembler.report().incomplete_frames_expired, 1);
        assert_eq!(assembler.report().late_fragments, 0);
    }

    /// Nothing after a keyframe can be shown without it: a slow one is waited
    /// for, one that stopped coming is not.
    #[test]
    fn a_keyframe_is_waited_for_while_it_keeps_coming() {
        let mut assembler = assembler();
        let start = 90_000_000;
        let step = KEYFRAME_QUIET_NS;
        let push = |assembler: &mut SyntheticAssembler, frame, index, flags, now| {
            let payload = payload(FrameId::new(frame), index);
            let mut packet = packet(FrameId::new(frame), index, &payload);
            packet.metadata.flags = flags;
            assembler.push(packet, headset(now)).unwrap()
        };
        let keyframe = FrameFlags::KEYFRAME;
        for index in 0..SYNTHETIC_PACKET_COUNT {
            let now = start + index as u64 * step;
            let update = push(&mut assembler, 1, index, keyframe, now);
            let last = index + 1 == SYNTHETIC_PACKET_COUNT;
            assert_eq!(update.completed.is_some(), last, "packet {index}");
            assert_eq!(assembler.keyframe_arriving(), !last);
        }
        assert_eq!(assembler.report().incomplete_frames_expired, 0);

        // An ordinary frame does not get that long.
        let late = start + KEYFRAME_ASSEMBLY_NS;
        push(&mut assembler, 2, 0, FrameFlags::REFERENCE_FRAME, late);
        assert!(!assembler.keyframe_arriving());
        assembler
            .expire(headset(late + LATE_ASSEMBLY_NS + 1))
            .unwrap();
        assert_eq!(assembler.report().incomplete_frames_expired, 1);

        // Nor does a keyframe whose packets stop.
        push(&mut assembler, 3, 0, keyframe, late);
        assembler.expire(headset(late + KEYFRAME_QUIET_NS)).unwrap();
        assert!(assembler.keyframe_arriving());
        assembler
            .expire(headset(late + KEYFRAME_QUIET_NS + 1))
            .unwrap();
        assert!(!assembler.keyframe_arriving());
        assert_eq!(assembler.report().incomplete_frames_expired, 2);
    }

    #[test]
    fn late_wrong_stream_and_metadata_mismatch_are_rejected_observably() {
        let mut assembler = assembler();
        let late = push(&mut assembler, 1, 0, headset(TOO_LATE_NS));
        assert_eq!(late.disposition, FragmentDisposition::DroppedLate);

        let wrong_payload = payload(FrameId::new(1), 0);
        let mut wrong = packet(FrameId::new(1), 0, &wrong_payload);
        wrong.stream_id = StreamId::new(99).unwrap();
        assert_eq!(
            assembler.push(wrong, headset(1_000_000)),
            Err(AssemblyError::InvalidFragment)
        );

        let _ = push(&mut assembler, 2, 0, headset(1_000_000));
        let changed_payload = payload(FrameId::new(2), 1);
        let mut changed = packet(FrameId::new(2), 1, &changed_payload);
        changed.metadata.render_pose.position[0] = 1.0;
        assert_eq!(
            assembler.push(changed, headset(1_000_000)),
            Err(AssemblyError::MetadataMismatch)
        );
        assert_eq!(assembler.report().late_fragments, 1);
        assert_eq!(assembler.report().invalid_fragments, 2);
    }

    #[test]
    fn reference_loss_is_counted_once_for_late_and_incomplete_frames() {
        let mut assembler = assembler();
        let first_payload = payload(FrameId::new(1), 0);
        let mut late = packet(FrameId::new(1), 0, &first_payload);
        late.metadata.flags = FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME);
        assert_eq!(
            assembler
                .push(late, headset(TOO_LATE_NS))
                .unwrap()
                .disposition,
            FragmentDisposition::DroppedLate
        );
        assert_eq!(
            assembler
                .push(late, headset(TOO_LATE_NS + 1))
                .unwrap()
                .disposition,
            FragmentDisposition::DroppedLate
        );
        assert_eq!(assembler.report().late_reference_frames, 1);
        assert_eq!(assembler.report().reference_loss_events, 1);

        let second_payload = payload(FrameId::new(2), 0);
        let mut incomplete = packet(FrameId::new(2), 0, &second_payload);
        incomplete.metadata.flags = FrameFlags::REFERENCE_FRAME;
        assembler.push(incomplete, headset(1_000_000)).unwrap();
        assembler.expire(headset(52_000_000)).unwrap();
        assert_eq!(assembler.report().incomplete_frames_expired, 1);
        assert_eq!(assembler.report().reference_loss_events, 2);
        assert_eq!(assembler.report().late_reference_frames, 1);
        assert_eq!(assembler.report().retained_incomplete_frames, 0);
    }

    #[test]
    fn reference_loss_window_counts_reordered_ids_once_and_ignores_old_ids() {
        let mut assembler = assembler();
        fn push_late_reference(assembler: &mut SyntheticAssembler, frame: u64) {
            let frame_id = FrameId::new(frame);
            let fragment = payload(frame_id, 0);
            let mut late = packet(frame_id, 0, &fragment);
            late.metadata.flags = FrameFlags::REFERENCE_FRAME;
            assert_eq!(
                assembler
                    .push(late, headset(TOO_LATE_NS))
                    .unwrap()
                    .disposition,
                FragmentDisposition::DroppedLate
            );
        }

        for frame in [10, 8, 9, 8, 10] {
            push_late_reference(&mut assembler, frame);
        }
        assert_eq!(assembler.report().late_reference_frames, 3);
        assert_eq!(assembler.report().reference_loss_events, 3);

        // Advancing by more than the window discards the old bitmap. Frame 36
        // is then 64 IDs behind frame 100; frame 37 remains in the 64-ID window.
        push_late_reference(&mut assembler, 100);
        push_late_reference(&mut assembler, 36);
        push_late_reference(&mut assembler, 37);
        push_late_reference(&mut assembler, 37);
        assert_eq!(assembler.report().late_reference_frames, 5);
        assert_eq!(assembler.report().reference_loss_events, 5);
    }

    #[test]
    fn deadline_histograms_count_novel_fragments_completion_and_lateness() {
        let mut assembler = assembler();
        let before_cutoff = headset(97_000_000);
        for index in 0..SYNTHETIC_PACKET_COUNT {
            let _ = push(&mut assembler, 1, index, before_cutoff);
        }
        let _ = push(&mut assembler, 2, 0, headset(TOO_LATE_NS));
        let report = assembler.report();
        assert_eq!(report.fragments_accepted, SYNTHETIC_PACKET_COUNT as u64);
        assert_eq!(
            report.accepted_deadline_slack_buckets[0],
            report.fragments_accepted
        );
        assert_eq!(report.completed_deadline_slack_buckets, [1, 0, 0, 0]);
        assert_eq!(report.late_deadline_overrun_buckets, [0, 0, 0, 1]);
        let mut accumulated = AssemblyReport::default();
        accumulated.accumulate(report);
        accumulated.accumulate(report);
        assert_eq!(accumulated.completed_deadline_slack_buckets, [2, 0, 0, 0]);
        assert_eq!(accumulated.late_deadline_overrun_buckets, [0, 0, 0, 2]);
    }

    #[test]
    fn deadline_histogram_boundaries_are_disjoint() {
        let mut buckets = [0; 4];
        for distance in [
            0, 1_999_999, 2_000_000, 4_999_999, 5_000_000, 9_999_999, 10_000_000,
        ] {
            record_deadline_bucket(&mut buckets, DurationNs::new(distance));
        }
        assert_eq!(buckets, [2, 2, 2, 1]);
    }

    #[test]
    fn newer_complete_frame_reports_displaced_reference() {
        let mut assembler = assembler();
        let first_payload = payload(FrameId::new(1), 0);
        let mut reference = packet(FrameId::new(1), 0, &first_payload);
        reference.metadata.flags = FrameFlags::REFERENCE_FRAME;
        assembler.push(reference, headset(1_000_000)).unwrap();
        for index in 0..SYNTHETIC_PACKET_COUNT {
            let _ = push(&mut assembler, 2, index, headset(1_000_000));
        }
        assert_eq!(
            assembler
                .report()
                .incomplete_frames_dropped_after_completion,
            1
        );
        assert_eq!(assembler.report().reference_loss_events, 1);
    }

    #[test]
    fn incomplete_age_expires_without_waiting_for_another_fragment() {
        let mut assembler = assembler();
        let _ = push(&mut assembler, 1, 0, headset(1_000_000));
        assembler
            .expire(headset(52_000_000))
            .expect("headset time is monotonic");
        assert_eq!(assembler.report().incomplete_frames_expired, 1);
        assert_eq!(assembler.report().retained_incomplete_frames, 0);
    }

    fn variable_assembler() -> SyntheticAssembler {
        assembler_up_to(64 * 1024)
    }

    fn assembler_up_to(maximum_frame_bytes: usize) -> SyntheticAssembler {
        let mut config = assembler().config;
        config.maximum_frame_bytes = maximum_frame_bytes;
        config.exact_frame_bytes = None;
        SyntheticAssembler::new(config).unwrap()
    }

    fn variable_packet<'a>(frame: u64, bytes: &'a [u8], index: usize) -> VideoPacket<'a> {
        let offset = index * FRAGMENT_DATA_BYTES;
        let end = (offset + FRAGMENT_DATA_BYTES).min(bytes.len());
        let mut value = packet(FrameId::new(frame), index, &bytes[offset..end]);
        value.encoded_frame_len = bytes.len() as u32;
        value.packet_count = bytes.len().div_ceil(FRAGMENT_DATA_BYTES) as u16;
        value
    }

    #[test]
    fn variable_fixture_units_complete_exactly_after_reorder_and_duplicates() {
        let mut assembler = variable_assembler();
        let units = crate::avc_fixture::access_units().unwrap();
        for frame in 0..units.len() {
            let bytes = units.bytes(crate::avc_fixture::BYTES, frame).unwrap();
            let count = bytes.len().div_ceil(FRAGMENT_DATA_BYTES);
            for index in (0..count).rev() {
                let packet = variable_packet(frame as u64 + 1, bytes, index);
                let update = assembler.push(packet, headset(1_000_000)).unwrap();
                if index == 0 {
                    let completed = update.completed.unwrap();
                    assert_eq!(&*completed.bytes, bytes);
                    assert_eq!(completed.metadata, packet.metadata);
                } else {
                    assert!(update.completed.is_none());
                    assert_eq!(
                        assembler
                            .push(packet, headset(1_000_000))
                            .unwrap()
                            .disposition,
                        FragmentDisposition::Duplicate
                    );
                }
            }
        }
        assert_eq!(assembler.report().frames_completed, 8);
        assert_eq!(assembler.report().retained_storage_bytes, 0);
    }

    #[test]
    fn maximum_variable_frame_and_four_slot_pressure_stay_bounded() {
        let mut assembler = variable_assembler();
        let bytes = vec![0x5a; 64 * 1024];
        for frame in 1..=100 {
            assembler
                .push(variable_packet(frame, &bytes, 0), headset(1_000_000))
                .unwrap();
            assert!(assembler.report().retained_storage_bytes <= MAX_ASSEMBLY_STORAGE_BYTES);
        }
        assert_eq!(
            assembler.report().incomplete_frames_evicted,
            (100 - MAX_INCOMPLETE_FRAMES) as u64
        );
        for index in 1..bytes.len().div_ceil(FRAGMENT_DATA_BYTES) {
            let update = assembler
                .push(variable_packet(100, &bytes, index), headset(1_000_000))
                .unwrap();
            if let Some(completed) = update.completed {
                assert_eq!(&*completed.bytes, &bytes);
            }
        }
        assert_eq!(assembler.report().frames_completed, 1);
        assembler.stop();
        assert_eq!(assembler.report().retained_incomplete_frames, 0);
    }

    #[test]
    fn changed_frame_length_and_oversized_layout_are_rejected_before_copy() {
        let mut assembler = variable_assembler();
        let bytes = vec![0x33; FRAGMENT_DATA_BYTES * 2];
        let first = variable_packet(1, &bytes, 0);
        assembler.push(first, headset(1_000_000)).unwrap();
        let mut changed = first;
        changed.encoded_frame_len -= 1;
        assert_eq!(
            assembler.push(changed, headset(1_000_000)),
            Err(AssemblyError::MetadataMismatch)
        );
        for length in [0, 65 * 1024, u32::MAX] {
            let mut invalid = first;
            invalid.encoded_frame_len = length;
            assert_eq!(
                assembler.push(invalid, headset(1_000_000)),
                Err(AssemblyError::InvalidFragment)
            );
        }
        let mut invalid = first;
        invalid.packet_index = MAX_ASSEMBLY_FRAGMENTS as u16;
        invalid.packet_count = (MAX_ASSEMBLY_FRAGMENTS + 1) as u16;
        assert_eq!(
            assembler.push(invalid, headset(1_000_000)),
            Err(AssemblyError::InvalidFragment)
        );
        assert_eq!(assembler.report().fragments_accepted, 1);
    }

    #[test]
    fn compact_shard_xor_fec_recovers_missing_shard_zero_and_tail_out_of_order() {
        let mut assembler = variable_assembler();
        let frame_bytes: Vec<u8> = (0..18_000).map(|i| (i % 247) as u8).collect();
        let meta = FrameMetadata {
            frame_id: FrameId::new(1),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, 123_456),
            target_display_time: TimestampNs::new(ClockDomain::Headset, 100_000_000),
            render_pose_time: TimestampNs::new(ClockDomain::Headset, 1_000),
            render_pose: snail_core::Pose::IDENTITY,
            reference_space_generation: 2,
            flags: FrameFlags::KEYFRAME.union(FrameFlags::REFERENCE_FRAME),
        };
        let mut meta_bytes = [0_u8; FRAME_METADATA_LEN];
        snail_protocol::encode_frame_metadata(meta, &mut meta_bytes).unwrap();
        let mut logical = Vec::with_capacity(FRAME_METADATA_LEN + frame_bytes.len());
        logical.extend_from_slice(&meta_bytes);
        logical.extend_from_slice(&frame_bytes);

        let shard_bytes = MAX_VIDEO_SHARD_BYTES;
        let data_shards = logical.len().div_ceil(shard_bytes) as u16;
        let parity_shards = 3_u16;
        let group_size = fec::max_group_size(data_shards, parity_shards);
        assert!(data_shards >= 10);

        // Emit all interleaved parity shards first (reverse order), then drop a
        // 3-shard consecutive burst: shard 0 (metadata), shard 1, and shard 2.
        for g in (0..parity_shards).rev() {
            let mut parity = vec![0_u8; shard_bytes];
            let mut idx = g;
            while idx < data_shards {
                let off = usize::from(idx) * shard_bytes;
                let end = (off + shard_bytes).min(logical.len());
                fec::xor_into(&mut parity, &logical[off..end]);
                idx += parity_shards;
            }
            let upd = assembler
                .push_shard(
                    VideoShardPacket {
                        sequence: Sequence::new(100 + u32::from(g)),
                        stream_id: STREAM,
                        frame_id: meta.frame_id,
                        config_revision: meta.config_revision,
                        target_display_time: meta.target_display_time,
                        flags: meta.flags,
                        payload_total_len: logical.len() as u32,
                        shard_bytes: shard_bytes as u16,
                        data_shards,
                        parity_shards,
                        group_size,
                        shard_index: data_shards + g,
                        payload: &parity,
                    },
                    headset(1_000_000),
                )
                .unwrap();
            assert!(upd.completed.is_none());
        }

        let mut completed = None;
        for idx in (0..data_shards).rev() {
            if idx < parity_shards {
                continue; // Omit consecutive burst 0, 1, 2 (including FrameMetadata)
            }
            let off = usize::from(idx) * shard_bytes;
            let end = (off + shard_bytes).min(logical.len());
            let upd = assembler
                .push_shard(
                    VideoShardPacket {
                        sequence: Sequence::new(u32::from(idx)),
                        stream_id: STREAM,
                        frame_id: meta.frame_id,
                        config_revision: meta.config_revision,
                        target_display_time: meta.target_display_time,
                        flags: meta.flags,
                        payload_total_len: logical.len() as u32,
                        shard_bytes: shard_bytes as u16,
                        data_shards,
                        parity_shards,
                        group_size,
                        shard_index: idx,
                        payload: &logical[off..end],
                    },
                    headset(1_000_000),
                )
                .unwrap();
            if upd.completed.is_some() {
                completed = upd.completed;
            }
        }
        let complete =
            completed.expect("consecutive burst of parity_shards losses must recover via XOR FEC");
        assert_eq!(complete.metadata, meta);
        assert_eq!(&*complete.bytes, &frame_bytes[..]);
        assert_eq!(
            assembler.report().fec_recovered_shards,
            u64::from(parity_shards)
        );
        assert_eq!(assembler.report().fec_recovered_frames, 1);
    }

    #[test]
    fn pcvr_256kib_multiword_bitset_reassembles_out_of_order() {
        let mut config = assembler().config;
        config.maximum_frame_bytes = MAX_PCVR_FRAME_BYTES;
        config.exact_frame_bytes = None;
        let mut pcvr_assembler = SyntheticAssembler::new(config).unwrap();
        let bytes: Vec<u8> = (0..(256 * 1024)).map(|i| (i % 251) as u8).collect();
        let count = bytes.len().div_ceil(FRAGMENT_DATA_BYTES);
        assert!(count > 64, "PCVR 256 KiB test must span >1 u64 bitset word");
        for index in (0..count).rev() {
            let update = pcvr_assembler
                .push(variable_packet(1, &bytes, index), headset(1_000_000))
                .unwrap();
            if index == 0 {
                let completed = update.completed.expect("final packet completes frame");
                assert_eq!(&*completed.bytes, &bytes[..]);
            } else {
                assert!(update.completed.is_none());
            }
        }
        assert_eq!(pcvr_assembler.report().frames_completed, 1);
    }

    #[test]
    fn a_frame_of_the_maximum_size_grows_the_slot_and_reassembles() {
        let mut config = assembler().config;
        config.maximum_frame_bytes = MAX_PCVR_FRAME_BYTES;
        config.exact_frame_bytes = None;
        let mut assembler = SyntheticAssembler::new(config).unwrap();
        assert_eq!(assembler.slots[0].bytes.len(), INITIAL_SLOT_BYTES);
        let bytes: Vec<u8> = (0..MAX_PCVR_FRAME_BYTES).map(|i| (i % 251) as u8).collect();
        let count = bytes.len().div_ceil(FRAGMENT_DATA_BYTES);
        assert!(count <= MAX_ASSEMBLY_FRAGMENTS);
        let mut completed = None;
        for index in (0..count).rev() {
            completed = assembler
                .push(variable_packet(1, &bytes, index), headset(1_000_000))
                .unwrap()
                .completed;
        }
        assert_eq!(
            &*completed.expect("all fragments arrived").bytes,
            &bytes[..]
        );
    }

    #[test]
    fn invalid_storage_configuration_is_rejected_before_allocation() {
        for maximum_frame_bytes in [0, MAX_ASSEMBLY_STORAGE_BYTES, usize::MAX] {
            let mut config = assembler().config;
            config.maximum_frame_bytes = maximum_frame_bytes;
            config.exact_frame_bytes = None;
            assert!(SyntheticAssembler::new(config).is_err());
        }
        let mut fixed = assembler();
        let bytes = vec![0; 32];
        assert_eq!(
            fixed.push(variable_packet(1, &bytes, 0), headset(1_000_000)),
            Err(AssemblyError::InvalidFragment)
        );
    }

    /// Feeds the given data shards of a three-shard compact frame without
    /// parity, all at `now`.
    fn push_nack_shards(
        assembler: &mut SyntheticAssembler,
        frame: u64,
        shards: &[u16],
        now: TimestampNs,
    ) -> Option<u64> {
        let meta = FrameMetadata {
            frame_id: FrameId::new(frame),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, frame),
            target_display_time: headset(100_000_000),
            render_pose_time: headset(1_000),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: FrameFlags::REFERENCE_FRAME,
        };
        let mut logical = vec![0_u8; FRAME_METADATA_LEN + 2 * MAX_VIDEO_SHARD_BYTES];
        snail_protocol::encode_frame_metadata(meta, &mut logical[..FRAME_METADATA_LEN]).unwrap();
        let mut completed = None;
        for &shard_index in shards {
            let off = usize::from(shard_index) * MAX_VIDEO_SHARD_BYTES;
            let end = (off + MAX_VIDEO_SHARD_BYTES).min(logical.len());
            let update = assembler
                .push_shard(
                    VideoShardPacket {
                        sequence: Sequence::new(u32::from(shard_index)),
                        stream_id: STREAM,
                        frame_id: meta.frame_id,
                        config_revision: 1,
                        target_display_time: meta.target_display_time,
                        flags: meta.flags,
                        payload_total_len: logical.len() as u32,
                        shard_bytes: MAX_VIDEO_SHARD_BYTES as u16,
                        data_shards: 3,
                        parity_shards: 0,
                        group_size: 0,
                        shard_index,
                        payload: &logical[off..end],
                    },
                    now,
                )
                .unwrap();
            completed = completed.or(update.completed.map(|f| f.metadata.frame_id.get()));
        }
        completed
    }

    fn released(assembler: &mut SyntheticAssembler, now: TimestampNs) -> Option<u64> {
        assembler
            .take_released(now, true)
            .and_then(|update| update.completed)
            .map(|frame| frame.metadata.frame_id.get())
    }

    #[test]
    fn nack_holds_the_newer_frame_until_the_older_one_is_repaired() {
        let mut assembler = variable_assembler();
        assembler.set_nack(NackMode::List, 2_000_000);
        let now = headset(1_000_000);
        assert_eq!(push_nack_shards(&mut assembler, 1, &[0, 2], now), None);
        // The tail arrived but has not been quiet long enough.
        assert_eq!(assembler.poll_nack(now), None);
        assert_eq!(push_nack_shards(&mut assembler, 2, &[0, 1, 2], now), None);
        assert_eq!(assembler.poll_nack(now), Some((FrameId::new(1), vec![1])));
        assert_eq!(assembler.poll_nack(now), None, "asked only once");
        assert_eq!(released(&mut assembler, now), None);
        let later = headset(3_000_000);
        assert_eq!(push_nack_shards(&mut assembler, 1, &[1], later), Some(1));
        assert_eq!(released(&mut assembler, later), Some(2));
        let report = assembler.report();
        assert_eq!(report.nack_requests, 1);
        assert_eq!(report.nack_recovered_frames, 1);
        assert_eq!(report.reference_loss_events, 0);
    }

    #[test]
    fn unanswered_nack_releases_the_held_frame_as_a_loss() {
        let mut assembler = variable_assembler();
        assembler.set_nack(NackMode::List, 2_000_000);
        let now = headset(1_000_000);
        push_nack_shards(&mut assembler, 1, &[0, 2], now);
        push_nack_shards(&mut assembler, 2, &[0, 1, 2], now);
        assert!(assembler.poll_nack(now).is_some());
        // Waits 2.5 round trips, 5 ms.
        assert_eq!(released(&mut assembler, headset(6_000_000)), None);
        assert_eq!(released(&mut assembler, headset(6_000_001)), Some(2));
        assert_eq!(assembler.report().reference_loss_events, 1);
        assert_eq!(
            push_nack_shards(&mut assembler, 1, &[1], headset(6_000_002)),
            None
        );
    }

    /// The shards of a frame of 100 data and 12 parity shards in 2 blocks,
    /// but the lost ones.
    fn push_reed_solomon(
        assembler: &mut SyntheticAssembler,
        shards: impl Iterator<Item = u16>,
        now: TimestampNs,
    ) -> Option<CompleteSyntheticFrame> {
        let meta = FrameMetadata {
            frame_id: FrameId::new(1),
            config_revision: 1,
            source_time: TimestampNs::new(ClockDomain::Pc, 1),
            target_display_time: headset(100_000_000),
            render_pose_time: headset(1_000),
            render_pose: Pose::IDENTITY,
            reference_space_generation: 1,
            flags: FrameFlags::REFERENCE_FRAME,
        };
        let mut logical: Vec<u8> = (0..100 * MAX_VIDEO_SHARD_BYTES - 700)
            .map(|i| (i % 251) as u8)
            .collect();
        snail_protocol::encode_frame_metadata(meta, &mut logical[..FRAME_METADATA_LEN]).unwrap();
        let mut parity = vec![0; 12 * MAX_VIDEO_SHARD_BYTES];
        for (index, shard) in (0..).zip(logical.chunks(MAX_VIDEO_SHARD_BYTES)) {
            fec_rs::add_to_parity(&mut parity, MAX_VIDEO_SHARD_BYTES, (2, 12), index, shard);
        }
        let all: Vec<&[u8]> = logical
            .chunks(MAX_VIDEO_SHARD_BYTES)
            .chain(parity.chunks(MAX_VIDEO_SHARD_BYTES))
            .collect();
        let mut completed = None;
        for shard_index in shards {
            let update = assembler
                .push_shard(
                    VideoShardPacket {
                        sequence: Sequence::new(u32::from(shard_index)),
                        stream_id: STREAM,
                        frame_id: meta.frame_id,
                        config_revision: 1,
                        target_display_time: meta.target_display_time,
                        flags: meta.flags,
                        payload_total_len: logical.len() as u32,
                        shard_bytes: MAX_VIDEO_SHARD_BYTES as u16,
                        data_shards: 100,
                        parity_shards: 12,
                        group_size: fec::max_group_size(100, 12),
                        shard_index,
                        payload: all[usize::from(shard_index)],
                    },
                    now,
                )
                .unwrap();
            completed = completed.or(update.completed);
        }
        if let Some(frame) = &completed {
            assert_eq!(*frame.bytes, logical[FRAME_METADATA_LEN..]);
        }
        completed
    }

    #[test]
    fn reed_solomon_repairs_several_losses_of_one_block() {
        let now = headset(1_000_000);
        // Six of the even block, which XOR parity could not repair, and the
        // short last shard; also with everything in the opposite order.
        let arrived = |index: &u16| ![0, 2, 12, 24, 36, 48, 99].contains(index);
        for backwards in [false, true] {
            let mut assembler = assembler_up_to(256 * 1024);
            assembler.use_reed_solomon();
            let shards = (0..112).filter(arrived);
            let frame = if backwards {
                push_reed_solomon(&mut assembler, shards.rev(), now)
            } else {
                push_reed_solomon(&mut assembler, shards, now)
            };
            assert!(frame.is_some());
            // With the parity first it does not wait for the data to come.
            let repaired = if backwards { 12 } else { 7 };
            assert_eq!(assembler.report().fec_recovered_shards, repaired);
        }
    }

    #[test]
    fn a_map_asks_for_what_parity_cannot_repair_and_asks_twice() {
        let mut assembler = assembler_up_to(256 * 1024);
        assembler.use_reed_solomon();
        assembler.set_nack(NackMode::Map, 2_000_000);
        let now = headset(1_000_000);
        // Nine even shards lost for six of parity; two odd ones it repairs.
        let lost = [0, 2, 4, 5, 6, 8, 10, 11, 12, 14, 16];
        let shards = (0..112).filter(|index| !lost.contains(index));
        assert!(push_reed_solomon(&mut assembler, shards, now).is_none());
        assert_eq!(assembler.poll_nack(now), None);
        let asked = headset(1_500_000);
        assert_eq!(
            assembler.poll_nack(asked),
            Some((FrameId::new(1), vec![0, 2, 4]))
        );
        // One of the three answers arrives; 1.5 round trips and 3 ms later the
        // rest is asked for, and nothing more.
        assert!(push_reed_solomon(&mut assembler, [2].into_iter(), headset(3_500_000)).is_none());
        assert_eq!(assembler.poll_nack(headset(7_500_000)), None);
        let again = headset(7_500_001);
        assert_eq!(
            assembler.poll_nack(again),
            Some((FrameId::new(1), vec![0, 4]))
        );
        assert_eq!(assembler.poll_nack(headset(14_000_000)), None);
        let last = headset(14_000_001);
        assert!(push_reed_solomon(&mut assembler, [0, 4].into_iter(), last).is_some());
        assert_eq!(assembler.report().nack_requests, 2);
        assert_eq!(assembler.report().nack_recovered_frames, 1);
    }

    #[test]
    fn without_nack_a_newer_frame_is_delivered_at_once() {
        let mut assembler = variable_assembler();
        let now = headset(1_000_000);
        push_nack_shards(&mut assembler, 1, &[0, 2], now);
        assert_eq!(assembler.poll_nack(now), None);
        assert_eq!(
            push_nack_shards(&mut assembler, 2, &[0, 1, 2], now),
            Some(2)
        );
        assert_eq!(assembler.report().reference_loss_events, 1);
    }

    fn assembler() -> SyntheticAssembler {
        SyntheticAssembler::new(AssemblerConfig {
            maximum_frame_bytes: SYNTHETIC_FRAME_BYTES,
            exact_frame_bytes: Some(SYNTHETIC_FRAME_BYTES),
            stream_id: STREAM,
            config_revision: 1,
            initial_frame_id: FrameId::new(1),
            maximum_incomplete_age: DurationNs::new(50_000_000),
            presentation_safety_margin: DurationNs::new(2_000_000),
        })
        .unwrap()
    }

    fn push(
        assembler: &mut SyntheticAssembler,
        frame: u64,
        packet_index: usize,
        now: TimestampNs,
    ) -> AssemblyUpdate {
        let frame_id = FrameId::new(frame);
        let payload = payload(frame_id, packet_index);
        assembler
            .push(packet(frame_id, packet_index, &payload), now)
            .expect("test fragment is valid")
    }

    fn packet<'a>(frame_id: FrameId, packet_index: usize, payload: &'a [u8]) -> VideoPacket<'a> {
        VideoPacket {
            sequence: Sequence::new(packet_index as u32),
            stream_id: STREAM,
            metadata: FrameMetadata {
                frame_id,
                config_revision: 1,
                source_time: TimestampNs::new(ClockDomain::Pc, frame_id.get()),
                target_display_time: headset(100_000_000),
                render_pose_time: headset(2_000_000),
                render_pose: Pose::IDENTITY,
                reference_space_generation: 1,
                flags: FrameFlags::DISCARDABLE,
            },
            packet_index: packet_index as u16,
            packet_count: SYNTHETIC_PACKET_COUNT as u16,
            fragment_offset: (packet_index * FRAGMENT_DATA_BYTES) as u32,
            encoded_frame_len: SYNTHETIC_FRAME_BYTES as u32,
            payload,
        }
    }

    fn payload(frame_id: FrameId, packet_index: usize) -> Vec<u8> {
        let offset = packet_index * FRAGMENT_DATA_BYTES;
        let length = FRAGMENT_DATA_BYTES.min(SYNTHETIC_FRAME_BYTES - offset);
        (0..length)
            .map(|relative| synthetic_byte(frame_id, offset + relative))
            .collect()
    }

    fn synthetic_byte(frame_id: FrameId, index: usize) -> u8 {
        let frame_term = frame_id.get().wrapping_mul(31);
        let index_term = u64::try_from(index).unwrap().wrapping_mul(17);
        frame_term.wrapping_add(index_term).rem_euclid(251) as u8
    }

    fn headset(nanos: u64) -> TimestampNs {
        TimestampNs::new(ClockDomain::Headset, nanos)
    }
}
