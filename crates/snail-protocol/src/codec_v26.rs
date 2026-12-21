//! Validation, encoding and decoding of the v0.26 `WorkspaceList` message
//! (`WORKSPACES_V1`).

use crate::codec::{DecodeError, EncodeError, Reader, Writer};
use crate::desktop::{
    WorkspaceEntry, WorkspaceList, MAX_WORKSPACES, WORKSPACE_FLAG_FOCUSED, WORKSPACE_FLAG_VISIBLE,
};
use crate::messages::Message;
use crate::types::Sequence;

const HEADER_LEN: usize = 4 + 1;
const ENTRY_LEN: usize = 3;
const KNOWN_FLAGS: u8 = WORKSPACE_FLAG_VISIBLE | WORKSPACE_FLAG_FOCUSED;

/// Ids `1..=MAX_WORKSPACES` strictly ascending, known flags, a focused entry
/// also visible and at most one of them, unused slots zero so equal lists
/// compare equal.
fn validate(list: &WorkspaceList) -> Result<(), &'static str> {
    let count = usize::from(list.count);
    if count > MAX_WORKSPACES {
        return Err("workspace_list.count");
    }
    let used = &list.entries[..count];
    if used.iter().any(|entry| {
        entry.id == 0
            || usize::from(entry.id) > MAX_WORKSPACES
            || entry.flags & !KNOWN_FLAGS != 0
            || (entry.flags & WORKSPACE_FLAG_FOCUSED != 0
                && entry.flags & WORKSPACE_FLAG_VISIBLE == 0)
    }) {
        return Err("workspace_list.entry");
    }
    if used.windows(2).any(|pair| pair[0].id >= pair[1].id) {
        return Err("workspace_list.order");
    }
    if used
        .iter()
        .filter(|entry| entry.flags & WORKSPACE_FLAG_FOCUSED != 0)
        .count()
        > 1
    {
        return Err("workspace_list.focused");
    }
    if list.entries[count..]
        .iter()
        .any(|entry| *entry != WorkspaceEntry::default())
    {
        return Err("workspace_list.unused");
    }
    Ok(())
}

/// Validates a v0.26 message and returns its payload length.
pub(crate) fn payload_len(message: &Message<'_>) -> Result<usize, EncodeError> {
    let Message::WorkspaceList(list) = message else {
        return Err(EncodeError::InvalidField("message"));
    };
    validate(list).map_err(EncodeError::InvalidField)?;
    Ok(HEADER_LEN + usize::from(list.count) * ENTRY_LEN)
}

/// Writes the payload of a v0.26 message already checked by [`payload_len`].
pub(crate) fn write(writer: &mut Writer<'_>, message: &Message<'_>) {
    let Message::WorkspaceList(list) = message else {
        return;
    };
    writer.write_u32(list.sequence.get());
    writer.write_u8(list.count);
    for entry in list.workspaces() {
        writer.write_u8(entry.id);
        writer.write_u8(entry.windows);
        writer.write_u8(entry.flags);
    }
}

/// Reads a v0.26 `WorkspaceList` payload.
pub(crate) fn read<'a>(reader: &mut Reader<'a>) -> Result<Message<'a>, DecodeError> {
    let sequence = Sequence::new(reader.read_u32()?);
    let count = reader.read_u8()?;
    if usize::from(count) > MAX_WORKSPACES {
        return Err(DecodeError::InvalidField("workspace_list.count"));
    }
    let mut entries = [WorkspaceEntry::default(); MAX_WORKSPACES];
    for slot in entries.iter_mut().take(usize::from(count)) {
        *slot = WorkspaceEntry {
            id: reader.read_u8()?,
            windows: reader.read_u8()?,
            flags: reader.read_u8()?,
        };
    }
    let list = WorkspaceList {
        sequence,
        count,
        entries,
    };
    validate(&list).map_err(DecodeError::InvalidField)?;
    Ok(Message::WorkspaceList(list))
}
