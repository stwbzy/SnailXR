//! Validation, encoding and decoding of the v0.16 messages (estimated body
//! tracking control).

use crate::body::{
    BodyCommand, BodyPosture, BodyRequest, BodyResult, BodyStatus, BODY_TRACKER_SETS,
};
use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::Message;
use crate::types::Sequence;
use crate::wire::{MessageType, BODY_COMMAND_LEN, BODY_STATUS_LEN};

const FLAG_CALIBRATED: u8 = 1 << 0;
const FLAG_CALIBRATING: u8 = 1 << 1;
const KNOWN_FLAGS: u8 = FLAG_CALIBRATED | FLAG_CALIBRATING;

fn command_valid(value: &BodyCommand) -> Result<(), &'static str> {
    if value.sequence.get() == 0 {
        return Err("body_command.sequence");
    }
    Ok(())
}

fn status_valid(value: &BodyStatus) -> Result<(), &'static str> {
    if !BODY_TRACKER_SETS.contains(&value.trackers) {
        return Err("body_status.trackers");
    }
    if usize::from(value.publishing) > 8 {
        return Err("body_status.publishing");
    }
    if value.calibrating_percent.is_some_and(|p| p > 100) {
        return Err("body_status.calibrating");
    }
    Ok(())
}

/// Validates a v0.16 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    match message {
        Message::BodyCommand(value) => {
            command_valid(value).map_err(EncodeError::InvalidField)?;
            Ok(BODY_COMMAND_LEN)
        }
        Message::BodyStatus(value) => {
            status_valid(value).map_err(EncodeError::InvalidField)?;
            Ok(BODY_STATUS_LEN)
        }
        _ => Err(EncodeError::InvalidField("message")),
    }
}

/// Writes the payload of a v0.16 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::BodyCommand(value) => {
            writer.write_u32(value.sequence.get());
            writer.write_u8(value.request as u8);
            writer.write_bytes(&[0; 3]);
        }
        Message::BodyStatus(value) => {
            let mut flags = 0;
            if value.calibrated {
                flags |= FLAG_CALIBRATED;
            }
            if value.calibrating_percent.is_some() {
                flags |= FLAG_CALIBRATING;
            }
            writer.write_u32(value.sequence.get());
            writer.write_u8(value.result as u8);
            writer.write_u8(flags);
            writer.write_u8(value.posture as u8);
            writer.write_u8(value.trackers);
            writer.write_u8(value.publishing);
            writer.write_u8(value.calibrating_percent.unwrap_or(0));
            writer.write_u16(value.height_mm);
        }
        _ => debug_assert!(false, "not a v0.16 message"),
    }
}

/// Reads and validates the payload of a v0.16 message.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    match message_type {
        MessageType::BodyCommand => Ok(Message::BodyCommand(read_command(reader)?)),
        MessageType::BodyStatus => Ok(Message::BodyStatus(read_status(reader)?)),
        _ => Err(DecodeError::UnknownMessageType(message_type as u8)),
    }
}

fn read_command(reader: &mut Reader<'_>) -> Result<BodyCommand, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let request = BodyRequest::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_command.request"))?;
    if reader.read_array::<3>()? != [0; 3] {
        return Err(DecodeError::InvalidField("body_command.reserved"));
    }
    let value = BodyCommand { sequence, request };
    command_valid(&value).map_err(DecodeError::InvalidField)?;
    Ok(value)
}

fn read_status(reader: &mut Reader<'_>) -> Result<BodyStatus, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let result = BodyResult::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_status.result"))?;
    let flags = reader.read_u8()?;
    if flags & !KNOWN_FLAGS != 0 {
        return Err(DecodeError::InvalidField("body_status.flags"));
    }
    let posture = BodyPosture::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_status.posture"))?;
    let trackers = reader.read_u8()?;
    let publishing = reader.read_u8()?;
    let percent = reader.read_u8()?;
    let height_mm = reader.read_u16()?;
    if flags & FLAG_CALIBRATING == 0 && percent != 0 {
        return Err(DecodeError::InvalidField("body_status.calibrating"));
    }
    let value = BodyStatus {
        sequence,
        result,
        calibrated: flags & FLAG_CALIBRATED != 0,
        calibrating_percent: (flags & FLAG_CALIBRATING != 0).then_some(percent),
        posture,
        trackers,
        publishing,
        height_mm,
    };
    status_valid(&value).map_err(DecodeError::InvalidField)?;
    Ok(value)
}
