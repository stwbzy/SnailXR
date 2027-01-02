//! Validation, encoding and decoding of the v0.33 `VideoNackMap` message
//! (`FAST_NACK_V2`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::{Message, VideoNackMap, MAX_NACK_MAP_BYTES};
use crate::types::{Sequence, StreamId};
use snail_core::FrameId;

const HEADER_LEN: usize = 4 + 4 + 8 + 2 + 1;

/// One way only to write each request: see [`VideoNackMap::map`].
fn validate(nack: &VideoNackMap<'_>) -> Result<(), &'static str> {
    let (Some(first), Some(last)) = (nack.map.first(), nack.map.last()) else {
        return Err("video_nack_map.map");
    };
    if nack.map.len() > MAX_NACK_MAP_BYTES || first & 1 == 0 || *last == 0 {
        return Err("video_nack_map.map");
    }
    Ok(())
}

/// Validates the message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let Message::VideoNackMap(nack) = message else {
        return Err(EncodeError::InvalidField("message"));
    };
    validate(nack).map_err(EncodeError::InvalidField)?;
    Ok(HEADER_LEN + nack.map.len())
}

/// Writes a message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    let Message::VideoNackMap(nack) = message else {
        return;
    };
    writer.write_u32(nack.sequence.get());
    writer.write_u32(nack.stream_id.get());
    writer.write_u64(nack.frame_id.get());
    writer.write_u16(nack.first_shard);
    writer.write_u8(nack.map.len() as u8);
    writer.write_bytes(nack.map);
}

/// Reads the payload of the message.
pub(crate) fn read<'a>(reader: &mut Reader<'a>) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let stream_id = StreamId::new(reader.read_u32()?)
        .ok_or(DecodeError::InvalidField("video_nack_map.stream_id"))?;
    let frame_id = FrameId::new(reader.read_u64()?);
    let first_shard = reader.read_u16()?;
    let length = reader.read_u8()?;
    let nack = VideoNackMap {
        sequence,
        stream_id,
        frame_id,
        first_shard,
        map: reader.read_bytes(usize::from(length))?,
    };
    validate(&nack).map_err(DecodeError::InvalidField)?;
    Ok(Message::VideoNackMap(nack))
}
