//! Validation, encoding and decoding of the v0.32 in-VR text input messages
//! (`TEXT_INPUT_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::Message;
use crate::text_input::{
    TextInputAction, TextInputEvent, TextInputState, MAX_TEXT_INPUT_BYTES, TEXT_INPUT_KNOWN_FLAGS,
};
use crate::types::Sequence;
use crate::wire::MessageType;

const HEADER_LEN: usize = 4 + 4 + 1 + 2;

fn validate_state(state: &TextInputState<'_>) -> Result<(), &'static str> {
    if state.flags & !TEXT_INPUT_KNOWN_FLAGS != 0 {
        return Err("text_input_state.flags");
    }
    if state.text.len() > MAX_TEXT_INPUT_BYTES {
        return Err("text_input_state.text");
    }
    if !state.is_open() && !state.text.is_empty() {
        return Err("text_input_state.closed_text");
    }
    Ok(())
}

fn validate_event(event: &TextInputEvent<'_>) -> Result<(), &'static str> {
    if event.text.len() > MAX_TEXT_INPUT_BYTES {
        return Err("text_input_event.text");
    }
    match event.action {
        TextInputAction::Insert => {
            if event.text.is_empty() {
                return Err("text_input_event.insert_empty");
            }
        }
        TextInputAction::Backspace
        | TextInputAction::Submit
        | TextInputAction::Dismiss
        | TextInputAction::Clear => {
            if !event.text.is_empty() {
                return Err("text_input_event.unexpected_text");
            }
        }
    }
    Ok(())
}

/// Validates a v0.32 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let (valid, len) = match message {
        Message::TextInputState(state) => (validate_state(state), HEADER_LEN + state.text.len()),
        Message::TextInputEvent(event) => (validate_event(event), HEADER_LEN + event.text.len()),
        _ => (Err("message"), 0),
    };
    valid.map(|()| len).map_err(EncodeError::InvalidField)
}

/// Writes the payload of a v0.32 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::TextInputState(state) => {
            writer.write_u32(state.sequence.get());
            writer.write_u32(state.session_id);
            writer.write_u8(state.flags);
            writer.write_u16(state.text.len() as u16);
            writer.write_bytes(state.text.as_bytes());
        }
        Message::TextInputEvent(event) => {
            writer.write_u32(event.sequence.get());
            writer.write_u32(event.session_id);
            writer.write_u8(event.action as u8);
            writer.write_u16(event.text.len() as u16);
            writer.write_bytes(event.text.as_bytes());
        }
        _ => {}
    }
}

/// Reads a v0.32 payload.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let session_id = reader.read_u32()?;
    let byte = reader.read_u8()?;
    let text_len = usize::from(reader.read_u16()?);
    if text_len > MAX_TEXT_INPUT_BYTES {
        return Err(DecodeError::InvalidField("text_input.text_len"));
    }
    let text =
        core::str::from_utf8(reader.read_bytes(text_len)?).map_err(|_| DecodeError::InvalidUtf8)?;
    match message_type {
        MessageType::TextInputState => {
            let state = TextInputState {
                sequence,
                session_id,
                flags: byte,
                text,
            };
            validate_state(&state).map_err(DecodeError::InvalidField)?;
            Ok(Message::TextInputState(state))
        }
        MessageType::TextInputEvent => {
            let action = TextInputAction::from_wire(byte)
                .ok_or(DecodeError::InvalidField("text_input_event.action"))?;
            let event = TextInputEvent {
                sequence,
                session_id,
                action,
                text,
            };
            validate_event(&event).map_err(DecodeError::InvalidField)?;
            Ok(Message::TextInputEvent(event))
        }
        _ => Err(DecodeError::InvalidField("message")),
    }
}

#[cfg(test)]
mod tests {
    use snail_core::SessionId;

    use super::*;
    use crate::codec::{decode_message, encode_message};
    use crate::messages::Envelope;
    use crate::text_input::{
        TEXT_INPUT_FLAG_MULTILINE, TEXT_INPUT_FLAG_OPEN, TEXT_INPUT_FLAG_PASSWORD,
    };
    use crate::types::{CapabilityFlags, ProtocolVersion};
    use crate::version::message_permitted;
    use crate::wire::{PROTOCOL_MAJOR, TEXT_INPUT_MINOR};

    #[test]
    fn text_input_state_and_event_round_trip() {
        let ver = ProtocolVersion::new(PROTOCOL_MAJOR, TEXT_INPUT_MINOR);
        let sid = SessionId::new(42);
        let state_msg = Message::TextInputState(TextInputState {
            sequence: Sequence::new(7),
            session_id: 3,
            flags: TEXT_INPUT_FLAG_OPEN | TEXT_INPUT_FLAG_MULTILINE,
            text: "hola niño",
        });
        assert!(message_permitted(
            ver,
            CapabilityFlags::TEXT_INPUT_V1,
            &state_msg
        ));
        assert!(!message_permitted(ver, CapabilityFlags::NONE, &state_msg));
        let mut buf = [0_u8; 640];
        let len = encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: state_msg,
            },
            &mut buf,
        )
        .unwrap();
        let decoded = decode_message(&buf[..len]).unwrap();
        assert_eq!(decoded.message, state_msg);

        let event_msg = Message::TextInputEvent(TextInputEvent {
            sequence: Sequence::new(8),
            session_id: 3,
            action: TextInputAction::Insert,
            text: "ñ",
        });
        let len = encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: event_msg,
            },
            &mut buf,
        )
        .unwrap();
        assert_eq!(decode_message(&buf[..len]).unwrap().message, event_msg);

        let submit_msg = Message::TextInputEvent(TextInputEvent {
            sequence: Sequence::new(9),
            session_id: 3,
            action: TextInputAction::Submit,
            text: "",
        });
        let len = encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: submit_msg,
            },
            &mut buf,
        )
        .unwrap();
        assert_eq!(decode_message(&buf[..len]).unwrap().message, submit_msg);
    }

    #[test]
    fn invalid_text_input_fields_are_rejected() {
        let ver = ProtocolVersion::new(PROTOCOL_MAJOR, TEXT_INPUT_MINOR);
        let sid = SessionId::new(1);
        let mut buf = [0_u8; 640];
        // Closed state must not carry text.
        assert!(encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: Message::TextInputState(TextInputState {
                    sequence: Sequence::new(1),
                    session_id: 0,
                    flags: 0,
                    text: "stale",
                }),
            },
            &mut buf,
        )
        .is_err());
        // Insert with empty text is rejected.
        assert!(encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: Message::TextInputEvent(TextInputEvent {
                    sequence: Sequence::new(2),
                    session_id: 1,
                    action: TextInputAction::Insert,
                    text: "",
                }),
            },
            &mut buf,
        )
        .is_err());
        // Password open state with empty text is allowed.
        assert!(encode_message(
            &Envelope {
                version: ver,
                session_id: sid,
                message: Message::TextInputState(TextInputState {
                    sequence: Sequence::new(3),
                    session_id: 1,
                    flags: TEXT_INPUT_FLAG_OPEN | TEXT_INPUT_FLAG_PASSWORD,
                    text: "",
                }),
            },
            &mut buf,
        )
        .is_ok());
    }
}
