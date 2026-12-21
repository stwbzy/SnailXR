//! Fixed byte vector and validation tests for v0.26 `WORKSPACES_V1`.

use snail_core::SessionId;
use snail_protocol::{
    decode_message, encode_message, message_permitted, CapabilityFlags, Envelope, Message,
    MessageType, ProtocolVersion, Sequence, WorkspaceEntry, WorkspaceList, HEADER_LEN,
    MAX_WORKSPACES, PROTOCOL_MAJOR, PROTOCOL_MINOR, WORKSPACES_MINOR, WORKSPACE_FLAG_FOCUSED,
    WORKSPACE_FLAG_VISIBLE,
};

fn entry(id: u8, windows: u8, flags: u8) -> WorkspaceEntry {
    WorkspaceEntry { id, windows, flags }
}

fn list(used: &[WorkspaceEntry]) -> Envelope<'static> {
    let mut entries = [WorkspaceEntry::default(); MAX_WORKSPACES];
    entries[..used.len()].copy_from_slice(used);
    Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, WORKSPACES_MINOR),
        session_id: SessionId::new(7),
        message: Message::WorkspaceList(WorkspaceList {
            sequence: Sequence::new(1),
            count: used.len() as u8,
            entries,
        }),
    }
}

const SHOWN: u8 = WORKSPACE_FLAG_VISIBLE | WORKSPACE_FLAG_FOCUSED;

#[test]
fn v026_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= WORKSPACES_MINOR) };
    assert_eq!(WORKSPACES_MINOR, 26);
    assert_eq!(MessageType::WorkspaceList as u8, 53);
    assert_eq!(CapabilityFlags::WORKSPACES_V1.bits(), 1 << 29);
}

#[test]
fn list_has_fixed_bytes_and_round_trips() {
    let envelope = list(&[entry(1, 3, SHOWN), entry(4, 0, WORKSPACE_FLAG_VISIBLE)]);
    let mut buf = [0_u8; 128];
    let n = encode_message(&envelope, &mut buf).unwrap();
    assert_eq!(&buf[HEADER_LEN..n], &[1, 0, 0, 0, 2, 1, 3, 3, 4, 0, 1]);
    assert_eq!(decode_message(&buf[..n]).unwrap(), envelope);

    let empty = list(&[]);
    let n = encode_message(&empty, &mut buf).unwrap();
    assert_eq!(&buf[HEADER_LEN..n], &[1, 0, 0, 0, 0]);
    assert_eq!(decode_message(&buf[..n]).unwrap(), empty);
}

#[test]
fn full_list_fits_a_control_frame() {
    let all: Vec<_> = (1..=MAX_WORKSPACES as u8)
        .map(|id| entry(id, 255, 0))
        .collect();
    let mut buf = [0_u8; 256];
    let n = encode_message(&list(&all), &mut buf).unwrap();
    assert_eq!(n, HEADER_LEN + 5 + 3 * MAX_WORKSPACES);
}

#[test]
fn list_rejects_bad_ids_order_flags_and_dirty_slots() {
    let mut buf = [0_u8; 128];
    let mut dirty = list(&[entry(1, 0, 0)]);
    if let Message::WorkspaceList(value) = &mut dirty.message {
        value.entries[3] = entry(9, 0, 0);
    }
    for bad in [
        list(&[entry(0, 0, 0)]),
        list(&[entry(17, 0, 0)]),
        list(&[entry(2, 0, 0), entry(2, 0, 0)]),
        list(&[entry(3, 0, 0), entry(2, 0, 0)]),
        list(&[entry(1, 0, 1 << 5)]),
        list(&[entry(1, 0, WORKSPACE_FLAG_FOCUSED)]),
        list(&[entry(1, 0, SHOWN), entry(2, 0, SHOWN)]),
        dirty,
    ] {
        assert!(encode_message(&bad, &mut buf).is_err(), "{bad:?}");
    }
}

#[test]
fn list_needs_the_negotiated_capability() {
    let envelope = list(&[entry(1, 0, 0)]);
    let v26 = ProtocolVersion::new(PROTOCOL_MAJOR, WORKSPACES_MINOR);
    let v25 = ProtocolVersion::new(PROTOCOL_MAJOR, 25);
    let offered = CapabilityFlags::WORKSPACES_V1;
    assert!(message_permitted(v26, offered, &envelope.message));
    assert!(!message_permitted(v25, offered, &envelope.message));
    assert!(!message_permitted(
        v26,
        CapabilityFlags::NONE,
        &envelope.message
    ));
}
