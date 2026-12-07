//! Validation, encoding and decoding of the v0.18 messages (optical hand
//! tracking, `HAND_TRACKING_V1`).

use snail_core::{ClockDomain, CompactHandJoint, HandTrackingHand, HAND_JOINT_COUNT};

use crate::codec::{
    ensure_domain, read_timestamp, write_timestamp, DecodeError, EncodeError, Reader, Writer,
};
use crate::messages::{HandTrackingPacket, Message};
use crate::types::Sequence;
use crate::wire::{HAND_STATE_WIRE_LEN, HAND_TRACKING_HEADER_LEN};

fn validate_hand_packet(packet: &HandTrackingPacket) -> Result<(), &'static str> {
    if packet.pose_time.domain() != ClockDomain::Headset {
        return Err("hand_tracking.pose_time");
    }
    if packet.reference_space_generation == 0 {
        return Err("hand_tracking.reference_space_generation");
    }
    for hand in packet.hands.iter().flatten() {
        if !hand.is_well_formed() {
            return Err("hand_tracking.hand");
        }
    }
    Ok(())
}

/// Validates a v0.18 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let Message::HandTracking(packet) = message else {
        return Err(EncodeError::InvalidField("message"));
    };
    validate_hand_packet(packet).map_err(EncodeError::InvalidField)?;
    let count = packet.hands.iter().filter(|h| h.is_some()).count();
    Ok(HAND_TRACKING_HEADER_LEN + count * HAND_STATE_WIRE_LEN)
}

/// Writes the payload of a v0.18 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    let Message::HandTracking(packet) = message else {
        return;
    };
    writer.write_u32(packet.sequence.get());
    write_timestamp(writer, packet.pose_time);
    writer.write_u32(packet.reference_space_generation);
    let mask = u8::from(packet.hands[0].is_some()) | (u8::from(packet.hands[1].is_some()) << 1);
    writer.write_u8(mask);
    for hand in packet.hands.iter().flatten() {
        writer.write_u8(hand.flags);
        writer.write_bytes(&hand.pinch_strength);
        for v in hand.wrist_position {
            writer.write_f32(v);
        }
        for v in hand.wrist_orientation {
            writer.write_f32(v);
        }
        writer.write_u32(hand.valid_joint_mask);
        for joint in &hand.joints {
            for c in joint.rel_pos_tenth_mm {
                writer.write_u16(c as u16);
            }
            for q in joint.local_orient_q15 {
                writer.write_u16(q as u16);
            }
        }
    }
}

/// Reads a v0.18 `HandTracking` message payload.
pub(crate) fn read<'a>(reader: &mut Reader<'a>) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let pose_time = read_timestamp(reader)?;
    ensure_domain(pose_time, ClockDomain::Headset, "hand_tracking.pose_time")?;
    let reference_space_generation = reader.read_u32()?;
    if reference_space_generation == 0 {
        return Err(DecodeError::InvalidField(
            "hand_tracking.reference_space_generation",
        ));
    }
    let mask = reader.read_u8()?;
    if mask > 0x03 {
        return Err(DecodeError::InvalidField("hand_tracking.hand_mask"));
    }
    let mut hands = [None, None];
    for (slot_idx, slot) in hands.iter_mut().enumerate() {
        if (mask & (1 << slot_idx)) == 0 {
            continue;
        }
        let flags = reader.read_u8()?;
        let pinch_strength = reader.read_array::<4>()?;
        let wrist_position = [reader.read_f32()?, reader.read_f32()?, reader.read_f32()?];
        let wrist_orientation = [
            reader.read_f32()?,
            reader.read_f32()?,
            reader.read_f32()?,
            reader.read_f32()?,
        ];
        let valid_joint_mask = reader.read_u32()?;
        let mut joints = [CompactHandJoint::IDENTITY; HAND_JOINT_COUNT];
        for joint in &mut joints {
            joint.rel_pos_tenth_mm = [
                reader.read_u16()? as i16,
                reader.read_u16()? as i16,
                reader.read_u16()? as i16,
            ];
            joint.local_orient_q15 = [
                reader.read_u16()? as i16,
                reader.read_u16()? as i16,
                reader.read_u16()? as i16,
                reader.read_u16()? as i16,
            ];
        }
        let hand = HandTrackingHand {
            flags,
            pinch_strength,
            wrist_position,
            wrist_orientation,
            valid_joint_mask,
            joints,
        };
        if !hand.is_well_formed() {
            return Err(DecodeError::InvalidField("hand_tracking.hand"));
        }
        *slot = Some(hand);
    }
    Ok(Message::HandTracking(HandTrackingPacket {
        sequence,
        pose_time,
        reference_space_generation,
        hands,
    }))
}
