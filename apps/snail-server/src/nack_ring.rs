//! The data shards of the last few eye frames, kept so a `VideoNack` or a
//! `VideoNackMap` can be answered with the very same datagrams.
//!
//! Buffers are reused frame after frame; after the first few frames nothing
//! is allocated on the send path.

use snail_core::{FrameId, TimestampNs};
use snail_protocol::{Sequence, StreamId};

/// Frames kept. A request older than this is past its display time anyway.
const FRAMES: usize = 3;
/// The headset asks at most this many times for one frame.
const MAX_ANSWERS: u8 = 2;

/// What a headset asks for, in either message.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct NackRequest {
    pub stream_id: StreamId,
    pub frame_id: FrameId,
    pub shards: Vec<u16>,
}

#[derive(Default)]
struct Slot {
    frame: Option<(StreamId, FrameId, TimestampNs)>,
    answers: u8,
    bytes: Vec<u8>,
    /// `(start in bytes, length, sequence)` of data shard `index`.
    shards: Vec<(usize, usize, Sequence)>,
}

#[derive(Default)]
pub(crate) struct NackRing {
    slots: [Slot; FRAMES],
    current: usize,
}

/// One datagram to send again.
pub(crate) struct Resend<'a> {
    pub deadline: TimestampNs,
    pub frame_id: FrameId,
    pub sequence: Sequence,
    pub datagram: &'a [u8],
}

impl NackRing {
    /// Starts a frame, dropping the oldest one kept.
    pub(crate) fn begin(&mut self, stream_id: StreamId, frame_id: FrameId, deadline: TimestampNs) {
        self.current = (self.current + 1) % FRAMES;
        let slot = &mut self.slots[self.current];
        slot.frame = Some((stream_id, frame_id, deadline));
        slot.answers = 0;
        slot.bytes.clear();
        slot.shards.clear();
    }

    /// Keeps the next data shard of the frame given to [`Self::begin`];
    /// calls go in ascending shard index.
    pub(crate) fn push(&mut self, sequence: Sequence, datagram: &[u8]) {
        let slot = &mut self.slots[self.current];
        slot.shards
            .push((slot.bytes.len(), datagram.len(), sequence));
        slot.bytes.extend_from_slice(datagram);
    }

    pub(crate) fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.frame = None;
        }
    }

    /// The datagrams answering `nack`; nothing if the frame is gone or was
    /// resent often enough.
    pub(crate) fn answer<'a>(
        &'a mut self,
        nack: &'a NackRequest,
    ) -> impl Iterator<Item = Resend<'a>> {
        let slot = self.slots.iter_mut().find(|slot| {
            slot.answers < MAX_ANSWERS
                && slot.frame.is_some_and(|(stream, frame, _)| {
                    stream == nack.stream_id && frame == nack.frame_id
                })
        });
        let slot = slot.map(|slot| {
            slot.answers += 1;
            &*slot
        });
        slot.into_iter().flat_map(move |slot| {
            nack.shards.iter().filter_map(move |&index| {
                let (start, len, sequence) = *slot.shards.get(usize::from(index))?;
                let (_, frame_id, deadline) = slot.frame?;
                Some(Resend {
                    deadline,
                    frame_id,
                    sequence,
                    datagram: &slot.bytes[start..start + len],
                })
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use snail_core::ClockDomain;

    fn nack(frame: u64, shards: &[u16]) -> NackRequest {
        NackRequest {
            stream_id: StreamId::new(1).unwrap(),
            frame_id: FrameId::new(frame),
            shards: shards.to_vec(),
        }
    }

    fn keep(ring: &mut NackRing, frame: u64) {
        let deadline = TimestampNs::new(ClockDomain::Pc, 10);
        ring.begin(StreamId::new(1).unwrap(), FrameId::new(frame), deadline);
        for shard in 0..3_u8 {
            ring.push(Sequence::new(u32::from(shard)), &[frame as u8, shard]);
        }
    }

    fn answered(ring: &mut NackRing, request: NackRequest) -> Vec<Vec<u8>> {
        ring.answer(&request).map(|r| r.datagram.to_vec()).collect()
    }

    #[test]
    fn answers_twice_with_the_stored_datagrams() {
        let mut ring = NackRing::default();
        keep(&mut ring, 5);
        // Index 9 is not a data shard of this frame.
        assert_eq!(
            answered(&mut ring, nack(5, &[0, 2, 9])),
            [vec![5, 0], vec![5, 2]]
        );
        assert_eq!(answered(&mut ring, nack(5, &[2])), [vec![5, 2]]);
        assert!(answered(&mut ring, nack(5, &[1])).is_empty());
    }

    #[test]
    fn forgets_old_and_cleared_frames() {
        let mut ring = NackRing::default();
        for frame in 1..=4 {
            keep(&mut ring, frame);
        }
        assert!(answered(&mut ring, nack(1, &[0])).is_empty());
        assert_eq!(answered(&mut ring, nack(2, &[0])), [vec![2, 0]]);
        ring.clear();
        assert!(answered(&mut ring, nack(4, &[0])).is_empty());
    }
}
