//! Validation, encoding and decoding of the v0.14 messages (`OPTICS_V1`).

use snail_core::HeadsetOptics;

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::{HeadsetOpticsUpdate, Message};
use crate::types::Sequence;
use crate::wire::{MessageType, HEADSET_OPTICS_LEN};

/// Validates a v0.14 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    match message {
        Message::HeadsetOptics(update) => {
            if !update.optics.is_valid() {
                return Err(EncodeError::InvalidField("headset_optics"));
            }
            Ok(HEADSET_OPTICS_LEN)
        }
        _ => Err(EncodeError::InvalidField("message")),
    }
}

/// Writes the payload of a v0.14 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::HeadsetOptics(update) => {
            writer.write_u32(update.sequence.get());
            writer.write_u32(update.optics.ipd_meters.to_bits());
            for angle in update.optics.left_fov_rad {
                writer.write_u32(angle.to_bits());
            }
            for angle in update.optics.right_fov_rad {
                writer.write_u32(angle.to_bits());
            }
        }
        _ => debug_assert!(false, "not a v0.14 message"),
    }
}

/// Reads and validates the payload of a v0.14 message.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    match message_type {
        MessageType::HeadsetOptics => Ok(Message::HeadsetOptics(read_headset_optics(reader)?)),
        _ => Err(DecodeError::UnknownMessageType(message_type as u8)),
    }
}

fn read_headset_optics(reader: &mut Reader<'_>) -> Result<HeadsetOpticsUpdate, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let ipd_meters = f32::from_bits(reader.read_u32()?);
    let mut left_fov_rad = [0.0_f32; 4];
    for angle in &mut left_fov_rad {
        *angle = f32::from_bits(reader.read_u32()?);
    }
    let mut right_fov_rad = [0.0_f32; 4];
    for angle in &mut right_fov_rad {
        *angle = f32::from_bits(reader.read_u32()?);
    }
    let optics = HeadsetOptics {
        ipd_meters,
        left_fov_rad,
        right_fov_rad,
    };
    if !optics.is_valid() {
        return Err(DecodeError::InvalidField("headset_optics"));
    }
    Ok(HeadsetOpticsUpdate { sequence, optics })
}

#[cfg(test)]
mod tests {
    use snail_core::{HeadsetOptics, SessionId};

    use crate::{
        decode_message, encode_message, CapabilityFlags, Envelope, HeadsetOpticsUpdate, Message,
        ProtocolVersion, Sequence, OPTICS_MINOR, PROTOCOL_MAJOR,
    };

    #[test]
    fn headset_optics_roundtrips_in_v014() {
        let optics = HeadsetOptics {
            ipd_meters: 0.068,
            left_fov_rad: [-0.733, 0.785, 0.838, -0.873],
            right_fov_rad: [-0.785, 0.733, 0.838, -0.873],
        };
        let env = Envelope {
            version: ProtocolVersion::new(PROTOCOL_MAJOR, OPTICS_MINOR),
            session_id: SessionId::new(42),
            message: Message::HeadsetOptics(HeadsetOpticsUpdate {
                sequence: Sequence::new(7),
                optics,
            }),
        };
        let mut buf = [0_u8; 128];
        let written = encode_message(&env, &mut buf).unwrap();
        let decoded = decode_message(&buf[..written]).unwrap();
        assert_eq!(decoded, env);
        assert!(crate::message_permitted(
            env.version,
            CapabilityFlags::OPTICS_V1,
            &env.message
        ));
        assert!(!crate::message_permitted(
            ProtocolVersion::new(PROTOCOL_MAJOR, OPTICS_MINOR - 1),
            CapabilityFlags::OPTICS_V1,
            &env.message
        ));
    }
}
