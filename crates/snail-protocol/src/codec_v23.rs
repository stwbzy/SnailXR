//! Validation, encoding and decoding of the v0.23 messages (Meta body
//! tracking, `META_BODY_V1`).

use snail_core::ClockDomain;

use crate::body::BodyRequest;
use crate::codec::{
    ensure_domain, read_timestamp, write_timestamp, DecodeError, EncodeError, Reader, Writer,
};
use crate::messages::Message;
use crate::meta_body::{
    BodyCalibration, BodyFidelity, BodyJoint, BodyJointsPacket, BodySkeleton, BodySkeletonJoint,
    PackedQuat, META_BODY_JOINT_COUNT,
};
use crate::tracking::TrackerHealth;
use crate::types::Sequence;
use crate::wire::{MessageType, BODY_JOINTS_LEN, BODY_SKELETON_LEN, META_BODY_MINOR};

const FLAG_ACTIVE: u8 = 1 << 0;
const FLAG_PAUSED: u8 = 1 << 1;

fn joints_valid(packet: &BodyJointsPacket) -> Result<(), &'static str> {
    if packet.pose_time.domain() != ClockDomain::Headset {
        return Err("body_joints.pose_time");
    }
    if packet.reference_space_generation == 0 {
        return Err("body_joints.reference_space_generation");
    }
    if packet.active && packet.paused {
        return Err("body_joints.flags");
    }
    if packet.confidence > 100 {
        return Err("body_joints.confidence");
    }
    if !packet.joints.iter().all(BodyJoint::is_well_formed) {
        return Err("body_joints.joint");
    }
    Ok(())
}

fn skeleton_valid(skeleton: &BodySkeleton) -> Result<(), &'static str> {
    if skeleton.sequence.get() == 0 {
        return Err("body_skeleton.sequence");
    }
    if skeleton
        .joints
        .iter()
        .any(|j| j.position.iter().any(|c| !c.is_finite()))
    {
        return Err("body_skeleton.joint");
    }
    Ok(())
}

/// Validates a v0.23 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    match message {
        Message::BodyJoints(packet) => {
            joints_valid(packet).map_err(EncodeError::InvalidField)?;
            Ok(BODY_JOINTS_LEN)
        }
        Message::BodySkeleton(skeleton) => {
            skeleton_valid(skeleton).map_err(EncodeError::InvalidField)?;
            Ok(BODY_SKELETON_LEN)
        }
        _ => Err(EncodeError::InvalidField("message")),
    }
}

fn write_vec3(writer: &mut Writer<'_>, v: [f32; 3]) {
    for c in v {
        writer.write_f32(c);
    }
}

/// Writes the payload of a v0.23 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::BodyJoints(packet) => {
            writer.write_u32(packet.sequence.get());
            write_timestamp(writer, packet.pose_time);
            writer.write_u32(packet.reference_space_generation);
            let active = if packet.active { FLAG_ACTIVE } else { 0 };
            let paused = if packet.paused { FLAG_PAUSED } else { 0 };
            writer.write_u8(active | paused);
            writer.write_u8(packet.confidence);
            writer.write_u32(packet.skeleton_changed_count);
            writer.write_u8(packet.fidelity as u8);
            writer.write_u8(packet.calibration as u8);
            for joint in &packet.joints {
                write_vec3(writer, joint.position);
                writer.write_u32(joint.orientation.bits());
                writer.write_u8(joint.flags);
            }
        }
        Message::BodySkeleton(skeleton) => {
            writer.write_u32(skeleton.sequence.get());
            writer.write_u32(skeleton.skeleton_changed_count);
            for joint in &skeleton.joints {
                write_vec3(writer, joint.position);
                writer.write_u32(joint.orientation.bits());
            }
        }
        _ => debug_assert!(false, "not a v0.23 message"),
    }
}

fn read_vec3(reader: &mut Reader<'_>) -> Result<[f32; 3], DecodeError> {
    Ok([reader.read_f32()?, reader.read_f32()?, reader.read_f32()?])
}

fn read_quat(reader: &mut Reader<'_>, field: &'static str) -> Result<PackedQuat, DecodeError> {
    PackedQuat::from_bits(reader.read_u32()?).ok_or(DecodeError::InvalidField(field))
}

/// Reads and validates the payload of a v0.23 message.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    match message_type {
        MessageType::BodyJoints => Ok(Message::BodyJoints(read_joints(reader)?)),
        MessageType::BodySkeleton => Ok(Message::BodySkeleton(read_skeleton(reader)?)),
        _ => Err(DecodeError::UnknownMessageType(message_type as u8)),
    }
}

fn read_joints(reader: &mut Reader<'_>) -> Result<BodyJointsPacket, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let pose_time = read_timestamp(reader)?;
    ensure_domain(pose_time, ClockDomain::Headset, "body_joints.pose_time")?;
    let reference_space_generation = reader.read_u32()?;
    let flags = reader.read_u8()?;
    if flags & !(FLAG_ACTIVE | FLAG_PAUSED) != 0 {
        return Err(DecodeError::InvalidField("body_joints.flags"));
    }
    let confidence = reader.read_u8()?;
    let skeleton_changed_count = reader.read_u32()?;
    let fidelity = BodyFidelity::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_joints.fidelity"))?;
    let calibration = BodyCalibration::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_joints.calibration"))?;
    let mut joints = [BodyJoint::MISSING; META_BODY_JOINT_COUNT];
    for joint in &mut joints {
        joint.position = read_vec3(reader)?;
        joint.orientation = read_quat(reader, "body_joints.orientation")?;
        joint.flags = reader.read_u8()?;
    }
    let packet = BodyJointsPacket {
        sequence,
        pose_time,
        reference_space_generation,
        active: flags & FLAG_ACTIVE != 0,
        paused: flags & FLAG_PAUSED != 0,
        confidence,
        skeleton_changed_count,
        fidelity,
        calibration,
        joints,
    };
    joints_valid(&packet).map_err(DecodeError::InvalidField)?;
    Ok(packet)
}

fn read_skeleton(reader: &mut Reader<'_>) -> Result<BodySkeleton, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let skeleton_changed_count = reader.read_u32()?;
    let mut joints = [BodySkeletonJoint {
        position: [0.0; 3],
        orientation: PackedQuat::IDENTITY,
    }; META_BODY_JOINT_COUNT];
    for joint in &mut joints {
        joint.position = read_vec3(reader)?;
        joint.orientation = read_quat(reader, "body_skeleton.orientation")?;
    }
    let skeleton = BodySkeleton {
        sequence,
        skeleton_changed_count,
        joints,
    };
    skeleton_valid(&skeleton).map_err(DecodeError::InvalidField)?;
    Ok(skeleton)
}

/// Values that v0.23 adds to older messages: `BodyRequest::ResetCalibration`,
/// Meta (4) as `TrackingStatus::source` and `TrackerHealth::Held`. Returns the
/// offending field when `minor` is older than [`META_BODY_MINOR`].
pub(crate) fn older_message_field(message: &Message<'_>, minor: u16) -> Option<&'static str> {
    if minor >= META_BODY_MINOR {
        return None;
    }
    match message {
        Message::BodyCommand(command) if command.request == BodyRequest::ResetCalibration => {
            Some("body_command.request")
        }
        Message::TrackingStatus(status) if status.source == META_SOURCE => {
            Some("tracking_status.source")
        }
        Message::TrackingStatus(status)
            if status
                .entries()
                .iter()
                .any(|t| t.health == TrackerHealth::Held) =>
        {
            Some("tracking_status.health")
        }
        _ => None,
    }
}

/// Setting 38 value of the Meta source.
const META_SOURCE: u8 = 4;
