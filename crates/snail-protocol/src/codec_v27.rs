//! Validation, encoding and decoding of the v0.27 `GamepadState` message
//! (`GAMEPAD_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::desktop::{GamepadState, GAMEPAD_BUTTONS_MASK, GAMEPAD_STATE_LEN};
use crate::messages::Message;
use crate::types::Sequence;

fn validate(state: &GamepadState) -> Result<(), &'static str> {
    if state.buttons & !GAMEPAD_BUTTONS_MASK != 0 {
        return Err("gamepad_state.buttons");
    }
    Ok(())
}

/// Validates a v0.27 `GamepadState` message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let Message::GamepadState(state) = message else {
        return Err(EncodeError::InvalidField("message"));
    };
    validate(state).map_err(EncodeError::InvalidField)?;
    Ok(GAMEPAD_STATE_LEN)
}

/// Writes the payload of a v0.27 `GamepadState` message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    let Message::GamepadState(state) = message else {
        return;
    };
    writer.write_u32(state.sequence.get());
    writer.write_u16(state.buttons);
    writer.write_u8(state.lt);
    writer.write_u8(state.rt);
    writer.write_u16(state.lx as u16);
    writer.write_u16(state.ly as u16);
    writer.write_u16(state.rx as u16);
    writer.write_u16(state.ry as u16);
}

/// Reads a v0.27 `GamepadState` payload.
pub(crate) fn read<'a>(reader: &mut Reader<'a>) -> Result<Message<'a>, DecodeError> {
    let state = GamepadState {
        sequence: Sequence::new(reader.read_u32()?),
        buttons: reader.read_u16()?,
        lt: reader.read_u8()?,
        rt: reader.read_u8()?,
        lx: reader.read_u16()? as i16,
        ly: reader.read_u16()? as i16,
        rx: reader.read_u16()? as i16,
        ry: reader.read_u16()? as i16,
    };
    validate(&state).map_err(DecodeError::InvalidField)?;
    Ok(Message::GamepadState(state))
}
