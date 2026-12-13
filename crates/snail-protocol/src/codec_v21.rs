//! Validation, encoding and decoding of the v0.21 `VideoNack` message
//! (`FAST_NACK_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::{Message, VideoNack, MAX_NACK_SHARDS};
use crate::types::{Sequence, StreamId};
use crate::wire::VIDEO_NACK_HEADER_LEN;
use snail_core::FrameId;

/// The listed shards must be `1..=MAX_NACK_SHARDS` strictly ascending
/// indices, and the unused slots zero so equal requests compare equal.
fn validate(nack: &VideoNack) -> Result<(), &'static str> {
    let count = usize::from(nack.count);
    if count == 0 || count > MAX_NACK_SHARDS {
        return Err("video_nack.count");
    }
    if nack.shard_indices[..count].windows(2).any(|w| w[0] >= w[1])
        || nack.shard_indices[count..].iter().any(|&i| i != 0)
    {
        return Err("video_nack.shard_indices");
    }
    Ok(())
}

/// Validates a v0.21 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let Message::VideoNack(nack) = message else {
        return Err(EncodeError::InvalidField("message"));
    };
    validate(nack).map_err(EncodeError::InvalidField)?;
    Ok(VIDEO_NACK_HEADER_LEN + usize::from(nack.count) * 2)
}

/// Writes the payload of a v0.21 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    let Message::VideoNack(nack) = message else {
        return;
    };
    writer.write_u32(nack.sequence.get());
    writer.write_u32(nack.stream_id.get());
    writer.write_u64(nack.frame_id.get());
    writer.write_u8(nack.count);
    for &index in nack.shards() {
        writer.write_u16(index);
    }
}

/// Reads a v0.21 `VideoNack` message payload.
pub(crate) fn read<'a>(reader: &mut Reader<'a>) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let stream_id = StreamId::new(reader.read_u32()?)
        .ok_or(DecodeError::InvalidField("video_nack.stream_id"))?;
    let frame_id = FrameId::new(reader.read_u64()?);
    let count = reader.read_u8()?;
    if usize::from(count) > MAX_NACK_SHARDS {
        return Err(DecodeError::InvalidField("video_nack.count"));
    }
    let mut shard_indices = [0; MAX_NACK_SHARDS];
    for slot in shard_indices.iter_mut().take(usize::from(count)) {
        *slot = reader.read_u16()?;
    }
    let nack = VideoNack {
        sequence,
        stream_id,
        frame_id,
        count,
        shard_indices,
    };
    validate(&nack).map_err(DecodeError::InvalidField)?;
    Ok(Message::VideoNack(nack))
}
