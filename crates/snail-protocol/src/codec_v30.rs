//! Validation, encoding and decoding of the v0.30 game launcher messages
//! (`GAME_LAUNCHER_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::games::{
    GameAction, GameEntry, GameIcon, GameLaunchFailure, GameLaunchState, GameLaunchStatus,
    GameList, GameRequest, GAME_ICON_CHUNK_BYTES, MAX_GAMES, MAX_GAME_ICON_BYTES,
    MAX_GAME_NAME_BYTES,
};
use crate::messages::Message;
use crate::types::Sequence;
use crate::wire::MessageType;

const LIST_HEADER_LEN: usize = 4 + 1 + 1;
/// Entry without its name.
const ENTRY_LEN: usize = 4 + 8 + 4 + 1;
const ICON_HEADER_LEN: usize = 4 + 8 + 4 + 4 + 2;
const REQUEST_LEN: usize = 4 + 1 + 8;
const STATUS_LEN: usize = 4 + 1 + 4 + 1;

const FLAG_VR_ACTIVE: u8 = 1;

const ACTION_ICON: u8 = 1;
const ACTION_LAUNCH: u8 = 2;

const STATE_IDLE: u8 = 0;
const STATE_OPENING: u8 = 1;
const STATE_OPEN: u8 = 2;
const STATE_FAILED: u8 = 3;

fn validate_list(list: &GameList<'_>) -> Result<(), &'static str> {
    let count = usize::from(list.count);
    if count > MAX_GAMES {
        return Err("game_list.count");
    }
    let (used, unused) = list.entries.split_at(count);
    for (at, game) in used.iter().enumerate() {
        if game.app_id == 0 || used[..at].iter().any(|other| other.app_id == game.app_id) {
            return Err("game_list.app_id");
        }
        if game.name.is_empty()
            || game.name.len() > MAX_GAME_NAME_BYTES
            || game.name.chars().any(char::is_control)
        {
            return Err("game_list.name");
        }
    }
    if unused.iter().any(|game| *game != GameEntry::default()) {
        return Err("game_list.unused");
    }
    Ok(())
}

fn validate_icon(icon: &GameIcon<'_>) -> Result<(), &'static str> {
    if icon.icon == 0 {
        return Err("game_icon.icon");
    }
    let (total, offset) = (icon.total_bytes as usize, icon.offset as usize);
    if total == 0 || total > MAX_GAME_ICON_BYTES {
        return Err("game_icon.total_bytes");
    }
    if offset >= total || !offset.is_multiple_of(GAME_ICON_CHUNK_BYTES) {
        return Err("game_icon.offset");
    }
    if icon.data.len() != (total - offset).min(GAME_ICON_CHUNK_BYTES) {
        return Err("game_icon.data");
    }
    Ok(())
}

fn validate_request(request: &GameRequest) -> Result<(), &'static str> {
    match request.action {
        GameAction::Icon(0) | GameAction::Launch(0) => Err("game_request.value"),
        _ => Ok(()),
    }
}

fn validate_status(status: &GameLaunchStatus) -> Result<(), &'static str> {
    match status.state {
        GameLaunchState::Opening(0) | GameLaunchState::Open(0) | GameLaunchState::Failed(0, _) => {
            Err("game_launch_status.app_id")
        }
        _ => Ok(()),
    }
}

/// Validates a v0.30 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let (valid, len) = match message {
        Message::GameList(list) => (
            validate_list(list),
            LIST_HEADER_LEN
                + list
                    .games()
                    .iter()
                    .map(|game| ENTRY_LEN + game.name.len())
                    .sum::<usize>(),
        ),
        Message::GameIcon(icon) => (validate_icon(icon), ICON_HEADER_LEN + icon.data.len()),
        Message::GameRequest(request) => (validate_request(request), REQUEST_LEN),
        Message::GameLaunchStatus(status) => (validate_status(status), STATUS_LEN),
        _ => (Err("message"), 0),
    };
    valid.map(|()| len).map_err(EncodeError::InvalidField)
}

/// Writes the payload of a v0.30 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    match message {
        Message::GameList(list) => {
            writer.write_u32(list.sequence.get());
            writer.write_u8(if list.vr_active { FLAG_VR_ACTIVE } else { 0 });
            writer.write_u8(list.count);
            for game in list.games() {
                writer.write_u32(game.app_id);
                writer.write_u64(game.icon);
                writer.write_u32(game.minutes_ago);
                writer.write_u8(game.name.len() as u8);
                writer.write_bytes(game.name.as_bytes());
            }
        }
        Message::GameIcon(icon) => {
            writer.write_u32(icon.sequence.get());
            writer.write_u64(icon.icon);
            writer.write_u32(icon.total_bytes);
            writer.write_u32(icon.offset);
            writer.write_u16(icon.data.len() as u16);
            writer.write_bytes(icon.data);
        }
        Message::GameRequest(request) => {
            let (action, value) = match request.action {
                GameAction::Icon(icon) => (ACTION_ICON, icon),
                GameAction::Launch(app_id) => (ACTION_LAUNCH, u64::from(app_id)),
            };
            writer.write_u32(request.sequence.get());
            writer.write_u8(action);
            writer.write_u64(value);
        }
        Message::GameLaunchStatus(status) => {
            let (state, app_id, reason) = match status.state {
                GameLaunchState::Idle => (STATE_IDLE, 0, 0),
                GameLaunchState::Opening(app_id) => (STATE_OPENING, app_id, 0),
                GameLaunchState::Open(app_id) => (STATE_OPEN, app_id, 0),
                GameLaunchState::Failed(app_id, reason) => (STATE_FAILED, app_id, reason as u8),
            };
            writer.write_u32(status.sequence.get());
            writer.write_u8(state);
            writer.write_u32(app_id);
            writer.write_u8(reason);
        }
        _ => {}
    }
}

/// Reads a v0.30 payload.
pub(crate) fn read<'a>(
    reader: &mut Reader<'a>,
    message_type: MessageType,
) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    match message_type {
        MessageType::GameList => read_list(reader, sequence).map(Message::GameList),
        MessageType::GameIcon => {
            let icon = GameIcon {
                sequence,
                icon: reader.read_u64()?,
                total_bytes: reader.read_u32()?,
                offset: reader.read_u32()?,
                data: {
                    let len = usize::from(reader.read_u16()?);
                    reader.read_bytes(len)?
                },
            };
            validate_icon(&icon).map_err(DecodeError::InvalidField)?;
            Ok(Message::GameIcon(icon))
        }
        MessageType::GameRequest => {
            let action = match (reader.read_u8()?, reader.read_u64()?) {
                (ACTION_ICON, icon) => GameAction::Icon(icon),
                (ACTION_LAUNCH, app_id) => GameAction::Launch(
                    u32::try_from(app_id)
                        .map_err(|_| DecodeError::InvalidField("game_request.value"))?,
                ),
                _ => return Err(DecodeError::InvalidField("game_request.action")),
            };
            let request = GameRequest { sequence, action };
            validate_request(&request).map_err(DecodeError::InvalidField)?;
            Ok(Message::GameRequest(request))
        }
        MessageType::GameLaunchStatus => {
            let fields = (reader.read_u8()?, reader.read_u32()?, reader.read_u8()?);
            let state = match fields {
                (STATE_IDLE, 0, 0) => GameLaunchState::Idle,
                (STATE_OPENING, app_id, 0) => GameLaunchState::Opening(app_id),
                (STATE_OPEN, app_id, 0) => GameLaunchState::Open(app_id),
                (STATE_FAILED, app_id, reason) => GameLaunchState::Failed(
                    app_id,
                    GameLaunchFailure::from_u8(reason)
                        .ok_or(DecodeError::InvalidField("game_launch_status.reason"))?,
                ),
                _ => return Err(DecodeError::InvalidField("game_launch_status.state")),
            };
            let status = GameLaunchStatus { sequence, state };
            validate_status(&status).map_err(DecodeError::InvalidField)?;
            Ok(Message::GameLaunchStatus(status))
        }
        _ => Err(DecodeError::InvalidField("message")),
    }
}

fn read_list<'a>(reader: &mut Reader<'a>, sequence: Sequence) -> Result<GameList<'a>, DecodeError> {
    let flags = reader.read_u8()?;
    if flags & !FLAG_VR_ACTIVE != 0 {
        return Err(DecodeError::InvalidField("game_list.flags"));
    }
    let count = reader.read_u8()?;
    if usize::from(count) > MAX_GAMES {
        return Err(DecodeError::InvalidField("game_list.count"));
    }
    let mut entries = [GameEntry::default(); MAX_GAMES];
    for slot in entries.iter_mut().take(usize::from(count)) {
        *slot = GameEntry {
            app_id: reader.read_u32()?,
            icon: reader.read_u64()?,
            minutes_ago: reader.read_u32()?,
            name: {
                let len = usize::from(reader.read_u8()?);
                core::str::from_utf8(reader.read_bytes(len)?)
                    .map_err(|_| DecodeError::InvalidUtf8)?
            },
        };
    }
    let list = GameList {
        sequence,
        vr_active: flags & FLAG_VR_ACTIVE != 0,
        count,
        entries,
    };
    validate_list(&list).map_err(DecodeError::InvalidField)?;
    Ok(list)
}
