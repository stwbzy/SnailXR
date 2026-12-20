//! Validation, encoding and decoding of the v0.15 messages (`OVERLAY_EX_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::messages::{
    ChatboxText, DesktopLayerState, DesktopLayerStatus, HostTelemetry, MediaAction, MediaCommand,
    Message, VrNotification, CHATBOX_FLAG_PLAY_SFX, CHATBOX_FLAG_SEND_IMMEDIATELY,
    CHATBOX_FLAG_TYPING_OFF, CHATBOX_FLAG_TYPING_ON, MEDIA_FLAG_CAN_CONTROL, MEDIA_FLAG_HAS_MEDIA,
    MEDIA_FLAG_MUTED, MEDIA_FLAG_PLAYING,
};
use crate::types::{ProtocolVersion, Sequence};
use crate::wire::{
    MessageType, DESKTOP_LAYER_STATUS_LEN, MAX_CHATBOX_BYTES, MAX_MEDIA_APP_BYTES,
    MAX_MEDIA_ARTIST_BYTES, MAX_MEDIA_TITLE_BYTES, MAX_NOTIFY_APP_BYTES, MAX_NOTIFY_BODY_BYTES,
    MAX_NOTIFY_TITLE_BYTES, MEDIA_COMMAND_LEN, PERF_TELEMETRY_MINOR,
};

const KNOWN_MEDIA_FLAGS: u8 =
    MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_PLAYING | MEDIA_FLAG_MUTED | MEDIA_FLAG_CAN_CONTROL;
const KNOWN_CHATBOX_FLAGS: u8 = CHATBOX_FLAG_SEND_IMMEDIATELY
    | CHATBOX_FLAG_PLAY_SFX
    | CHATBOX_FLAG_TYPING_ON
    | CHATBOX_FLAG_TYPING_OFF;

const HOST_TELEMETRY_FIXED_LEN: usize = 4 + 1 + 1 + 2 + 2 + 2 + 1 + 1 + 1 + 3;
const HOST_TELEMETRY_PERF_SUFFIX_LEN: usize = 2 + 2 + 4;
const UNKNOWN_MS_TENTHS: u16 = u16::MAX;
const UNKNOWN_BITRATE_KBPS: u32 = u32::MAX;
const VR_NOTIFICATION_FIXED_LEN: usize = 4 + 4 + 2 + 1 + 3;
const CHATBOX_FIXED_LEN: usize = 4 + 1 + 1;

fn valid_pct(v: u8) -> bool {
    v <= 100 || v == 255
}

/// Validates a v0.15 message and returns its payload length.
pub(crate) fn payload_len(
    message: &Message<'_>,
    version: ProtocolVersion,
) -> Result<usize, EncodeError> {
    match message {
        Message::HostTelemetry(t) => {
            if !valid_pct(t.cpu_percent) {
                return Err(EncodeError::InvalidField("host_telemetry.cpu_percent"));
            }
            if !valid_pct(t.gpu_percent) {
                return Err(EncodeError::InvalidField("host_telemetry.gpu_percent"));
            }
            if t.media_flags & !KNOWN_MEDIA_FLAGS != 0 {
                return Err(EncodeError::InvalidField("host_telemetry.media_flags"));
            }
            if !valid_pct(t.media_volume_pct) {
                return Err(EncodeError::InvalidField("host_telemetry.media_volume_pct"));
            }
            if t.media_title.len() > MAX_MEDIA_TITLE_BYTES {
                return Err(EncodeError::InvalidField("host_telemetry.media_title"));
            }
            if t.media_artist.len() > MAX_MEDIA_ARTIST_BYTES {
                return Err(EncodeError::InvalidField("host_telemetry.media_artist"));
            }
            if t.media_app.len() > MAX_MEDIA_APP_BYTES {
                return Err(EncodeError::InvalidField("host_telemetry.media_app"));
            }
            let has_perf = version.minor >= PERF_TELEMETRY_MINOR;
            if !has_perf {
                if t.render_ms_tenths.is_some()
                    || t.encode_ms_tenths.is_some()
                    || t.effective_bitrate_kbps.is_some()
                {
                    return Err(EncodeError::InvalidField("host_telemetry.perf"));
                }
            } else {
                if t.render_ms_tenths == Some(UNKNOWN_MS_TENTHS) {
                    return Err(EncodeError::InvalidField("host_telemetry.render_ms_tenths"));
                }
                if t.encode_ms_tenths == Some(UNKNOWN_MS_TENTHS) {
                    return Err(EncodeError::InvalidField("host_telemetry.encode_ms_tenths"));
                }
                if t.effective_bitrate_kbps == Some(UNKNOWN_BITRATE_KBPS) {
                    return Err(EncodeError::InvalidField(
                        "host_telemetry.effective_bitrate_kbps",
                    ));
                }
            }
            Ok(HOST_TELEMETRY_FIXED_LEN
                + t.media_title.len()
                + t.media_artist.len()
                + t.media_app.len()
                + usize::from(has_perf) * HOST_TELEMETRY_PERF_SUFFIX_LEN)
        }
        Message::MediaCommand(_) => Ok(MEDIA_COMMAND_LEN),
        Message::VrNotification(n) => {
            if n.urgency > 2 {
                return Err(EncodeError::InvalidField("vr_notification.urgency"));
            }
            if n.app_name.len() > MAX_NOTIFY_APP_BYTES {
                return Err(EncodeError::InvalidField("vr_notification.app_name"));
            }
            if n.title.len() > MAX_NOTIFY_TITLE_BYTES {
                return Err(EncodeError::InvalidField("vr_notification.title"));
            }
            if n.body.len() > MAX_NOTIFY_BODY_BYTES {
                return Err(EncodeError::InvalidField("vr_notification.body"));
            }
            Ok(VR_NOTIFICATION_FIXED_LEN + n.app_name.len() + n.title.len() + n.body.len())
        }
        Message::ChatboxText(c) => {
            if c.flags & !KNOWN_CHATBOX_FLAGS != 0 {
                return Err(EncodeError::InvalidField("chatbox_text.flags"));
            }
            if c.text.len() > MAX_CHATBOX_BYTES {
                return Err(EncodeError::InvalidField("chatbox_text.text"));
            }
            Ok(CHATBOX_FIXED_LEN + c.text.len())
        }
        Message::DesktopLayerStatus(_) => Ok(DESKTOP_LAYER_STATUS_LEN),
        _ => Err(EncodeError::InvalidField("message")),
    }
}

/// Writes the payload of a v0.15 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>, version: ProtocolVersion) {
    match message {
        Message::HostTelemetry(t) => {
            writer.write_u32(t.sequence.get());
            writer.write_u8(t.cpu_percent);
            writer.write_u8(t.gpu_percent);
            writer.write_u16(t.vram_used_mb);
            writer.write_u16(t.vram_total_mb);
            writer.write_u16(t.host_fps_tenths);
            writer.write_u8(t.media_flags);
            writer.write_u8(t.media_volume_pct);
            writer.write_u8(t.tracker_count);
            write_str_u8(writer, t.media_title);
            write_str_u8(writer, t.media_artist);
            write_str_u8(writer, t.media_app);
            if version.minor >= PERF_TELEMETRY_MINOR {
                writer.write_u16(t.render_ms_tenths.unwrap_or(UNKNOWN_MS_TENTHS));
                writer.write_u16(t.encode_ms_tenths.unwrap_or(UNKNOWN_MS_TENTHS));
                writer.write_u32(t.effective_bitrate_kbps.unwrap_or(UNKNOWN_BITRATE_KBPS));
            }
        }
        Message::MediaCommand(cmd) => {
            writer.write_u32(cmd.sequence.get());
            writer.write_u8(cmd.action as u8);
            writer.write_u8(cmd.value);
        }
        Message::VrNotification(n) => {
            writer.write_u32(n.sequence.get());
            writer.write_u32(n.id);
            writer.write_u16(n.timeout_ms);
            writer.write_u8(n.urgency);
            write_str_u8(writer, n.app_name);
            write_str_u8(writer, n.title);
            write_str_u8(writer, n.body);
        }
        Message::ChatboxText(c) => {
            writer.write_u32(c.sequence.get());
            writer.write_u8(c.flags);
            write_str_u8(writer, c.text);
        }
        Message::DesktopLayerStatus(s) => {
            writer.write_u32(s.sequence.get());
            writer.write_u32(s.stream_id);
            writer.write_u8(s.state as u8);
        }
        _ => debug_assert!(false, "not a v0.15 message"),
    }
}

/// Reads and validates the payload of a v0.15 message.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
    version: ProtocolVersion,
) -> Result<Message<'a>, DecodeError> {
    match message_type {
        MessageType::HostTelemetry => Ok(Message::HostTelemetry(read_host_telemetry(
            reader, version,
        )?)),
        MessageType::MediaCommand => Ok(Message::MediaCommand(read_media_command(reader)?)),
        MessageType::VrNotification => Ok(Message::VrNotification(read_vr_notification(reader)?)),
        MessageType::ChatboxText => Ok(Message::ChatboxText(read_chatbox_text(reader)?)),
        MessageType::DesktopLayerStatus => Ok(Message::DesktopLayerStatus(
            read_desktop_layer_status(reader)?,
        )),
        _ => Err(DecodeError::UnknownMessageType(message_type as u8)),
    }
}

fn write_str_u8(writer: &mut Writer<'_>, s: &str) {
    writer.write_u8(s.len() as u8);
    writer.write_bytes(s.as_bytes());
}

fn read_str_u8<'a>(
    reader: &mut Reader<'a>,
    max_len: usize,
    field: &'static str,
) -> Result<&'a str, DecodeError> {
    let len = usize::from(reader.read_u8()?);
    if len > max_len {
        return Err(DecodeError::InvalidField(field));
    }
    let bytes = reader.read_bytes(len)?;
    std::str::from_utf8(bytes).map_err(|_| DecodeError::InvalidUtf8)
}

fn read_host_telemetry<'a>(
    reader: &mut Reader<'a>,
    version: ProtocolVersion,
) -> Result<HostTelemetry<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let cpu_percent = reader.read_u8()?;
    let gpu_percent = reader.read_u8()?;
    let vram_used_mb = reader.read_u16()?;
    let vram_total_mb = reader.read_u16()?;
    let host_fps_tenths = reader.read_u16()?;
    let media_flags = reader.read_u8()?;
    let media_volume_pct = reader.read_u8()?;
    let tracker_count = reader.read_u8()?;
    if !valid_pct(cpu_percent) {
        return Err(DecodeError::InvalidField("host_telemetry.cpu_percent"));
    }
    if !valid_pct(gpu_percent) {
        return Err(DecodeError::InvalidField("host_telemetry.gpu_percent"));
    }
    if media_flags & !KNOWN_MEDIA_FLAGS != 0 {
        return Err(DecodeError::InvalidField("host_telemetry.media_flags"));
    }
    if !valid_pct(media_volume_pct) {
        return Err(DecodeError::InvalidField("host_telemetry.media_volume_pct"));
    }
    let media_title = read_str_u8(reader, MAX_MEDIA_TITLE_BYTES, "host_telemetry.media_title")?;
    let media_artist = read_str_u8(
        reader,
        MAX_MEDIA_ARTIST_BYTES,
        "host_telemetry.media_artist",
    )?;
    let media_app = read_str_u8(reader, MAX_MEDIA_APP_BYTES, "host_telemetry.media_app")?;
    let (render_ms_tenths, encode_ms_tenths, effective_bitrate_kbps) =
        if version.minor >= PERF_TELEMETRY_MINOR {
            let r = reader.read_u16()?;
            let e = reader.read_u16()?;
            let b = reader.read_u32()?;
            (
                (r != UNKNOWN_MS_TENTHS).then_some(r),
                (e != UNKNOWN_MS_TENTHS).then_some(e),
                (b != UNKNOWN_BITRATE_KBPS).then_some(b),
            )
        } else {
            (None, None, None)
        };
    Ok(HostTelemetry {
        sequence,
        cpu_percent,
        gpu_percent,
        vram_used_mb,
        vram_total_mb,
        host_fps_tenths,
        media_flags,
        media_volume_pct,
        tracker_count,
        media_title,
        media_artist,
        media_app,
        render_ms_tenths,
        encode_ms_tenths,
        effective_bitrate_kbps,
    })
}

fn read_media_command(reader: &mut Reader<'_>) -> Result<MediaCommand, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let action = MediaAction::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("media_command.action"))?;
    let value = reader.read_u8()?;
    Ok(MediaCommand {
        sequence,
        action,
        value,
    })
}

fn read_vr_notification<'a>(reader: &mut Reader<'a>) -> Result<VrNotification<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let id = reader.read_u32()?;
    let timeout_ms = reader.read_u16()?;
    let urgency = reader.read_u8()?;
    if urgency > 2 {
        return Err(DecodeError::InvalidField("vr_notification.urgency"));
    }
    let app_name = read_str_u8(reader, MAX_NOTIFY_APP_BYTES, "vr_notification.app_name")?;
    let title = read_str_u8(reader, MAX_NOTIFY_TITLE_BYTES, "vr_notification.title")?;
    let body = read_str_u8(reader, MAX_NOTIFY_BODY_BYTES, "vr_notification.body")?;
    Ok(VrNotification {
        sequence,
        id,
        timeout_ms,
        urgency,
        app_name,
        title,
        body,
    })
}

fn read_chatbox_text<'a>(reader: &mut Reader<'a>) -> Result<ChatboxText<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let flags = reader.read_u8()?;
    if flags & !KNOWN_CHATBOX_FLAGS != 0 {
        return Err(DecodeError::InvalidField("chatbox_text.flags"));
    }
    let text = read_str_u8(reader, MAX_CHATBOX_BYTES, "chatbox_text.text")?;
    Ok(ChatboxText {
        sequence,
        flags,
        text,
    })
}

fn read_desktop_layer_status(reader: &mut Reader<'_>) -> Result<DesktopLayerStatus, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let stream_id = reader.read_u32()?;
    let state = DesktopLayerState::from_wire(reader.read_u8()?)
        .ok_or(DecodeError::InvalidField("desktop_layer_status.state"))?;
    Ok(DesktopLayerStatus {
        sequence,
        stream_id,
        state,
    })
}

#[cfg(test)]
mod tests {
    use snail_core::SessionId;

    use super::*;
    use crate::{
        decode_message, encode_message, CapabilityFlags, Envelope, ProtocolVersion,
        OVERLAY_EX_MINOR, PROTOCOL_MAJOR,
    };

    fn roundtrip<'a>(msg: Message<'a>, buf: &'a mut [u8]) -> Envelope<'a> {
        let env = Envelope {
            version: ProtocolVersion::new(PROTOCOL_MAJOR, OVERLAY_EX_MINOR),
            session_id: SessionId::new(77),
            message: msg,
        };
        let n = encode_message(&env, buf).unwrap();
        let decoded = decode_message(&buf[..n]).unwrap();
        assert_eq!(decoded, env);
        assert!(crate::message_permitted(
            env.version,
            CapabilityFlags::OVERLAY_EX_V1,
            &env.message
        ));
        assert!(!crate::message_permitted(
            ProtocolVersion::new(PROTOCOL_MAJOR, OVERLAY_EX_MINOR - 1),
            CapabilityFlags::OVERLAY_EX_V1,
            &env.message
        ));
        assert!(!crate::message_permitted(
            env.version,
            CapabilityFlags::NONE,
            &env.message
        ));
        decoded
    }

    #[test]
    fn v015_messages_roundtrip_and_gate_on_capability() {
        let mut buf = [0_u8; 600];
        roundtrip(
            Message::HostTelemetry(HostTelemetry {
                sequence: Sequence::new(1),
                cpu_percent: 34,
                gpu_percent: 78,
                vram_used_mb: 5120,
                vram_total_mb: 8192,
                host_fps_tenths: 720,
                media_flags: MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_PLAYING | MEDIA_FLAG_CAN_CONTROL,
                media_volume_pct: 65,
                tracker_count: 5,
                media_title: "Midnight City",
                media_artist: "M83",
                media_app: "Spotify",
                render_ms_tenths: None,
                encode_ms_tenths: None,
                effective_bitrate_kbps: None,
            }),
            &mut buf,
        );
        let mut buf = [0_u8; 600];
        roundtrip(
            Message::MediaCommand(MediaCommand {
                sequence: Sequence::new(2),
                action: MediaAction::SetVolume,
                value: 80,
            }),
            &mut buf,
        );
        let mut buf = [0_u8; 600];
        roundtrip(
            Message::VrNotification(VrNotification {
                sequence: Sequence::new(3),
                id: 12,
                timeout_ms: 4500,
                urgency: 1,
                app_name: "Discord",
                title: "Alex",
                body: "Te espero en VRChat",
            }),
            &mut buf,
        );
        let mut buf = [0_u8; 600];
        roundtrip(
            Message::ChatboxText(ChatboxText {
                sequence: Sequence::new(4),
                flags: CHATBOX_FLAG_SEND_IMMEDIATELY | CHATBOX_FLAG_PLAY_SFX,
                text: "Hola desde SnailXR!",
            }),
            &mut buf,
        );
        let mut buf = [0_u8; 600];
        roundtrip(
            Message::DesktopLayerStatus(DesktopLayerStatus {
                sequence: Sequence::new(5),
                stream_id: 9,
                state: DesktopLayerState::UnavailableFallback,
            }),
            &mut buf,
        );
    }

    #[test]
    fn v015_rejects_oversized_strings() {
        let mut buf = [0_u8; 600];
        let long = "x".repeat(MAX_NOTIFY_BODY_BYTES + 1);
        let env = Envelope {
            version: ProtocolVersion::new(PROTOCOL_MAJOR, OVERLAY_EX_MINOR),
            session_id: SessionId::new(1),
            message: Message::VrNotification(VrNotification {
                sequence: Sequence::new(1),
                id: 1,
                timeout_ms: 4000,
                urgency: 1,
                app_name: "app",
                title: "title",
                body: &long,
            }),
        };
        assert_eq!(
            encode_message(&env, &mut buf),
            Err(EncodeError::InvalidField("vr_notification.body"))
        );
    }
}
