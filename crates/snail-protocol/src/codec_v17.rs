//! Validation, encoding and decoding of the v0.17 messages (tracking
//! control, `TRACKING_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::Message;
use crate::tracking::{
    BodyPart, BodyProportions, ProportionEntry, ProportionSource, SlimeLink, SlimeReset,
    TrackerEntry, TrackerHealth, TrackingCommand, TrackingRequest, TrackingResult, TrackingStatus,
    MAX_PROPORTION_MM, MAX_PROPORTION_PARTS, MAX_TRACKING_ENTRIES,
};
use crate::types::Sequence;
use crate::wire::{
    MessageType, BODY_PROPORTIONS_HEADER_LEN, PROPORTION_ENTRY_LEN, TRACKER_ENTRY_LEN,
    TRACKING_COMMAND_LEN, TRACKING_STATUS_HEADER_LEN,
};

const KIND_SLIME_RESET: u8 = 1;
const KIND_SLIME_PAUSE: u8 = 2;
const KIND_PROPORTIONS_GET: u8 = 3;
const KIND_PROPORTION_SET: u8 = 4;
const KIND_PROPORTIONS_RESET: u8 = 5;
const KIND_STATUS: u8 = 6;

/// Longest reset delay a headset may ask for, seconds.
const MAX_RESET_DELAY_S: u8 = 10;

const STATUS_PAUSED: u8 = 1 << 0;
const STATUS_RESETTING: u8 = 1 << 1;
const STATUS_KNOWN: u8 = STATUS_PAUSED | STATUS_RESETTING;

const PART_DERIVED: u8 = 1 << 0;

const BATTERY_UNKNOWN: u8 = 0xff;

fn proportion_valid(part: BodyPart, mm: i16) -> bool {
    mm.unsigned_abs() <= MAX_PROPORTION_MM.unsigned_abs() && (part.signed() || mm >= 0)
}

fn command_valid(value: &TrackingCommand) -> Result<(), &'static str> {
    if value.sequence.get() == 0 {
        return Err("tracking_command.sequence");
    }
    match value.request {
        TrackingRequest::SlimeReset { delay_s, .. } if delay_s > MAX_RESET_DELAY_S => {
            Err("tracking_command.delay")
        }
        TrackingRequest::ProportionSet { part, mm, .. } if !proportion_valid(part, mm) => {
            Err("tracking_command.mm")
        }
        _ => Ok(()),
    }
}

fn status_valid(value: &TrackingStatus) -> Result<(), &'static str> {
    if value.source > 2 {
        return Err("tracking_status.source");
    }
    if usize::from(value.count) > MAX_TRACKING_ENTRIES {
        return Err("tracking_status.count");
    }
    if value.resetting.is_some_and(|(_, percent)| percent > 100) {
        return Err("tracking_status.reset_percent");
    }
    for entry in value.entries() {
        if entry.role > crate::tracking::tracker_place::MAX {
            return Err("tracking_status.role");
        }
        if entry.battery_percent.is_some_and(|b| b > 100) {
            return Err("tracking_status.battery");
        }
    }
    Ok(())
}

fn proportions_valid(value: &BodyProportions) -> Result<(), &'static str> {
    if usize::from(value.count) > MAX_PROPORTION_PARTS {
        return Err("body_proportions.count");
    }
    let mut seen = 0_u32;
    for entry in value.entries() {
        let bit = 1_u32 << (entry.part as u8);
        if seen & bit != 0 {
            return Err("body_proportions.duplicate");
        }
        seen |= bit;
        if !proportion_valid(entry.part, entry.mm) {
            return Err("body_proportions.mm");
        }
    }
    Ok(())
}

/// Validates a v0.17 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    match message {
        Message::TrackingCommand(value) => {
            command_valid(value).map_err(EncodeError::InvalidField)?;
            Ok(TRACKING_COMMAND_LEN)
        }
        Message::TrackingStatus(value) => {
            status_valid(value).map_err(EncodeError::InvalidField)?;
            Ok(TRACKING_STATUS_HEADER_LEN + usize::from(value.count) * TRACKER_ENTRY_LEN)
        }
        Message::BodyProportions(value) => {
            proportions_valid(value).map_err(EncodeError::InvalidField)?;
            Ok(BODY_PROPORTIONS_HEADER_LEN + usize::from(value.count) * PROPORTION_ENTRY_LEN)
        }
        _ => Err(EncodeError::InvalidField("message")),
    }
}

/// Writes the payload of a v0.17 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::TrackingCommand(value) => {
            let (kind, a, b, mm) = match value.request {
                TrackingRequest::SlimeReset { kind, delay_s } => {
                    (KIND_SLIME_RESET, kind as u8, delay_s, 0)
                }
                TrackingRequest::SlimePause(on) => (KIND_SLIME_PAUSE, u8::from(on), 0, 0),
                TrackingRequest::ProportionsGet(source) => {
                    (KIND_PROPORTIONS_GET, source as u8, 0, 0)
                }
                TrackingRequest::ProportionSet { source, part, mm } => {
                    (KIND_PROPORTION_SET, source as u8, part as u8, mm)
                }
                TrackingRequest::ProportionsReset(source) => {
                    (KIND_PROPORTIONS_RESET, source as u8, 0, 0)
                }
                TrackingRequest::Status => (KIND_STATUS, 0, 0, 0),
            };
            writer.write_u32(value.sequence.get());
            writer.write_u8(kind);
            writer.write_u8(a);
            writer.write_u8(b);
            writer.write_u8(0);
            writer.write_u16(mm as u16);
            writer.write_u16(0);
        }
        Message::TrackingStatus(value) => {
            let mut flags = 0;
            if value.paused {
                flags |= STATUS_PAUSED;
            }
            if value.resetting.is_some() {
                flags |= STATUS_RESETTING;
            }
            let (reset_kind, reset_percent) =
                value.resetting.map_or((0, 0), |(kind, p)| (kind as u8, p));
            writer.write_u32(value.sequence.get());
            writer.write_u8(value.result as u8);
            writer.write_u8(value.source);
            writer.write_u8(value.link as u8);
            writer.write_u8(flags);
            writer.write_u8(reset_kind);
            writer.write_u8(reset_percent);
            writer.write_u8(value.count);
            writer.write_u8(0);
            for entry in value.entries() {
                writer.write_u8(entry.role);
                writer.write_u8(entry.health as u8);
                writer.write_u8(entry.battery_percent.unwrap_or(BATTERY_UNKNOWN));
                writer.write_u8(0);
                writer.write_u16(entry.tps);
            }
        }
        Message::BodyProportions(value) => {
            writer.write_u32(value.sequence.get());
            writer.write_u8(value.result as u8);
            writer.write_u8(value.source as u8);
            writer.write_u16(value.height_mm);
            writer.write_u8(value.count);
            writer.write_bytes(&[0; 3]);
            for entry in value.entries() {
                writer.write_u8(entry.part as u8);
                writer.write_u8(if entry.derived { PART_DERIVED } else { 0 });
                writer.write_u16(entry.mm as u16);
            }
        }
        _ => debug_assert!(false, "not a v0.17 message"),
    }
}

/// Reads and validates the payload of a v0.17 message.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    match message_type {
        MessageType::TrackingCommand => Ok(Message::TrackingCommand(read_command(reader)?)),
        MessageType::TrackingStatus => Ok(Message::TrackingStatus(read_status(reader)?)),
        MessageType::BodyProportions => Ok(Message::BodyProportions(read_proportions(reader)?)),
        _ => Err(DecodeError::UnknownMessageType(message_type as u8)),
    }
}

fn source(value: u8, field: &'static str) -> Result<ProportionSource, DecodeError> {
    ProportionSource::from_wire(value).ok_or(DecodeError::InvalidField(field))
}

fn read_command(reader: &mut Reader<'_>) -> Result<TrackingCommand, DecodeError> {
    const FIELD: &str = "tracking_command";
    let sequence = Sequence::new(reader.read_u32()?);
    let kind = reader.read_u8()?;
    let a = reader.read_u8()?;
    let b = reader.read_u8()?;
    let reserved = reader.read_u8()?;
    let mm = reader.read_u16()? as i16;
    let reserved2 = reader.read_u16()?;
    if reserved != 0 || reserved2 != 0 {
        return Err(DecodeError::InvalidField("tracking_command.reserved"));
    }
    let unused = |used_b: bool, used_mm: bool| (!used_b && b != 0) || (!used_mm && mm != 0);
    let request = match kind {
        KIND_SLIME_RESET if !unused(true, false) => TrackingRequest::SlimeReset {
            kind: SlimeReset::from_wire(a).ok_or(DecodeError::InvalidField(FIELD))?,
            delay_s: b,
        },
        KIND_SLIME_PAUSE if a <= 1 && !unused(false, false) => TrackingRequest::SlimePause(a == 1),
        KIND_PROPORTIONS_GET if !unused(false, false) => {
            TrackingRequest::ProportionsGet(source(a, "tracking_command.source")?)
        }
        KIND_PROPORTION_SET => TrackingRequest::ProportionSet {
            source: source(a, "tracking_command.source")?,
            part: BodyPart::from_wire(b)
                .ok_or(DecodeError::InvalidField("tracking_command.part"))?,
            mm,
        },
        KIND_PROPORTIONS_RESET if !unused(false, false) => {
            TrackingRequest::ProportionsReset(source(a, "tracking_command.source")?)
        }
        KIND_STATUS if a == 0 && !unused(false, false) => TrackingRequest::Status,
        _ => return Err(DecodeError::InvalidField("tracking_command.kind")),
    };
    let value = TrackingCommand { sequence, request };
    command_valid(&value).map_err(DecodeError::InvalidField)?;
    Ok(value)
}

fn read_status(reader: &mut Reader<'_>) -> Result<TrackingStatus, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let result = TrackingResult::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("tracking_status.result"))?;
    let source = reader.read_u8()?;
    let link = SlimeLink::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("tracking_status.link"))?;
    let flags = reader.read_u8()?;
    if flags & !STATUS_KNOWN != 0 {
        return Err(DecodeError::InvalidField("tracking_status.flags"));
    }
    let reset_kind = reader.read_u8()?;
    let reset_percent = reader.read_u8()?;
    let count = reader.read_u8()?;
    if reader.read_u8()? != 0 {
        return Err(DecodeError::InvalidField("tracking_status.reserved"));
    }
    let resetting = if flags & STATUS_RESETTING != 0 {
        Some((
            SlimeReset::from_wire(reset_kind)
                .ok_or(DecodeError::InvalidField("tracking_status.reset_kind"))?,
            reset_percent,
        ))
    } else if reset_kind != 0 || reset_percent != 0 {
        return Err(DecodeError::InvalidField("tracking_status.reset_kind"));
    } else {
        None
    };
    if usize::from(count) > MAX_TRACKING_ENTRIES {
        return Err(DecodeError::InvalidField("tracking_status.count"));
    }
    let mut trackers = [TrackerEntry::default(); MAX_TRACKING_ENTRIES];
    for entry in trackers.iter_mut().take(usize::from(count)) {
        let role = reader.read_u8()?;
        let health = TrackerHealth::from_wire(reader.read_u8()?)
            .ok_or(DecodeError::InvalidField("tracking_status.health"))?;
        let battery = reader.read_u8()?;
        if reader.read_u8()? != 0 {
            return Err(DecodeError::InvalidField("tracking_status.reserved"));
        }
        let tps = reader.read_u16()?;
        *entry = TrackerEntry {
            role,
            health,
            battery_percent: (battery != BATTERY_UNKNOWN).then_some(battery),
            tps,
        };
    }
    let value = TrackingStatus {
        sequence,
        result,
        source,
        link,
        paused: flags & STATUS_PAUSED != 0,
        resetting,
        count,
        trackers,
    };
    status_valid(&value).map_err(DecodeError::InvalidField)?;
    Ok(value)
}

fn read_proportions(reader: &mut Reader<'_>) -> Result<BodyProportions, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let result = TrackingResult::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("body_proportions.result"))?;
    let source = source(reader.read_u8()?, "body_proportions.source")?;
    let height_mm = reader.read_u16()?;
    let count = reader.read_u8()?;
    if reader.read_array::<3>()? != [0; 3] {
        return Err(DecodeError::InvalidField("body_proportions.reserved"));
    }
    if usize::from(count) > MAX_PROPORTION_PARTS {
        return Err(DecodeError::InvalidField("body_proportions.count"));
    }
    let mut value = BodyProportions::empty(sequence, result, source);
    value.height_mm = height_mm;
    for _ in 0..count {
        let part = BodyPart::from_wire(reader.read_u8()?)
            .ok_or(DecodeError::InvalidField("body_proportions.part"))?;
        let flags = reader.read_u8()?;
        if flags & !PART_DERIVED != 0 {
            return Err(DecodeError::InvalidField("body_proportions.flags"));
        }
        let mm = reader.read_u16()? as i16;
        value.push(ProportionEntry {
            part,
            mm,
            derived: flags & PART_DERIVED != 0,
        });
    }
    proportions_valid(&value).map_err(DecodeError::InvalidField)?;
    Ok(value)
}
