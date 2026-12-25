//! Fixed byte vectors and validation tests for v0.30 `GAME_LAUNCHER_V1`.

use snail_core::SessionId;
use snail_protocol::{
    decode_message, encode_message, game_icon_hash, message_permitted, CapabilityFlags, Envelope,
    GameAction, GameEntry, GameIcon, GameLaunchFailure, GameLaunchState, GameLaunchStatus,
    GameList, GameRequest, Message, MessageType, ProtocolVersion, Sequence, GAME_ICON_CHUNK_BYTES,
    GAME_LAUNCHER_MINOR, HEADER_LEN, MAX_GAMES, MAX_GAME_NAME_BYTES, PROTOCOL_MAJOR,
    PROTOCOL_MINOR,
};

const SEQ: Sequence = Sequence::new(1);

fn envelope(message: Message<'_>) -> Envelope<'_> {
    Envelope {
        version: ProtocolVersion::new(PROTOCOL_MAJOR, GAME_LAUNCHER_MINOR),
        session_id: SessionId::new(7),
        message,
    }
}

fn game(app_id: u32, name: &str) -> GameEntry<'_> {
    GameEntry {
        app_id,
        icon: 0,
        minutes_ago: 5,
        name,
    }
}

fn list<'a>(games: &[GameEntry<'a>]) -> GameList<'a> {
    let mut entries = [GameEntry::default(); MAX_GAMES];
    entries[..games.len()].copy_from_slice(games);
    GameList {
        sequence: SEQ,
        vr_active: false,
        count: games.len() as u8,
        entries,
    }
}

fn icon(total_bytes: u32, offset: u32, data: &[u8]) -> Message<'_> {
    Message::GameIcon(GameIcon {
        sequence: SEQ,
        icon: 9,
        total_bytes,
        offset,
        data,
    })
}

fn status(state: GameLaunchState) -> Message<'static> {
    Message::GameLaunchStatus(GameLaunchStatus {
        sequence: SEQ,
        state,
    })
}

fn request(action: GameAction) -> Message<'static> {
    Message::GameRequest(GameRequest {
        sequence: SEQ,
        action,
    })
}

/// Encodes to exactly `payload` and decodes back.
#[track_caller]
fn check(message: Message<'_>, payload: &[u8]) {
    let mut buf = [0_u8; 1024];
    let sent = envelope(message);
    let n = encode_message(&sent, &mut buf).unwrap();
    assert_eq!(&buf[HEADER_LEN..n], payload);
    assert_eq!(decode_message(&buf[..n]).unwrap(), sent);
}

#[test]
fn v030_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= GAME_LAUNCHER_MINOR) };
    assert_eq!(GAME_LAUNCHER_MINOR, 30);
    assert_eq!(MessageType::GameList as u8, 55);
    assert_eq!(MessageType::GameIcon as u8, 56);
    assert_eq!(MessageType::GameRequest as u8, 57);
    assert_eq!(MessageType::GameLaunchStatus as u8, 58);
    assert_eq!(CapabilityFlags::GAME_LAUNCHER_V1.bits(), 1 << 33);
    assert_eq!(game_icon_hash(b"a"), 0xaf63_dc4c_8601_ec8c);
}

#[test]
fn messages_have_fixed_bytes_and_round_trip() {
    let mut with_icon = game(438_100, "VR");
    with_icon.icon = 0x0102_0304_0506_0708;
    let mut active = list(&[with_icon]);
    active.vr_active = true;
    check(
        Message::GameList(active),
        &[
            1, 0, 0, 0, 1, 1, 0x54, 0xaf, 6, 0, 8, 7, 6, 5, 4, 3, 2, 1, 5, 0, 0, 0, 2, b'V', b'R',
        ],
    );
    check(Message::GameList(list(&[])), &[1, 0, 0, 0, 0, 0]);
    check(
        icon(3, 0, &[7, 8, 9]),
        &[
            1, 0, 0, 0, 9, 0, 0, 0, 0, 0, 0, 0, 3, 0, 0, 0, 0, 0, 0, 0, 3, 0, 7, 8, 9,
        ],
    );
    check(
        request(GameAction::Icon(9)),
        &[1, 0, 0, 0, 1, 9, 0, 0, 0, 0, 0, 0, 0],
    );
    check(
        request(GameAction::Launch(258)),
        &[1, 0, 0, 0, 2, 2, 1, 0, 0, 0, 0, 0, 0],
    );
    for (state, bytes) in [
        (GameLaunchState::Idle, [0, 0, 0, 0, 0, 0]),
        (GameLaunchState::Opening(3), [1, 3, 0, 0, 0, 0]),
        (GameLaunchState::Open(3), [2, 3, 0, 0, 0, 0]),
        (
            GameLaunchState::Failed(3, GameLaunchFailure::NotInVr),
            [3, 3, 0, 0, 0, 3],
        ),
    ] {
        check(status(state), &[&[1, 0, 0, 0][..], &bytes].concat());
    }
}

#[test]
fn the_largest_list_and_icon_piece_fit_a_control_frame() {
    let name = "x".repeat(MAX_GAME_NAME_BYTES);
    let mut buf = [0_u8; 1024];
    let full = list(&[game(1, &name), game(2, &name), game(3, &name)]);
    encode_message(&envelope(Message::GameList(full)), &mut buf).unwrap();

    let data = [5; GAME_ICON_CHUNK_BYTES];
    let chunk = GAME_ICON_CHUNK_BYTES as u32;
    encode_message(&envelope(icon(chunk + 1, 0, &data)), &mut buf).unwrap();
    encode_message(&envelope(icon(chunk + 1, chunk, &data[..1])), &mut buf).unwrap();
}

#[test]
fn bad_messages_are_rejected() {
    let long = "x".repeat(MAX_GAME_NAME_BYTES + 1);
    let mut dirty = list(&[game(1, "A")]);
    dirty.entries[2] = game(2, "B");
    let data = [5; GAME_ICON_CHUNK_BYTES];
    let chunk = GAME_ICON_CHUNK_BYTES as u32;
    let mut buf = [0_u8; 1024];
    for bad in [
        Message::GameList(list(&[game(0, "A")])),
        Message::GameList(list(&[game(1, "A"), game(1, "B")])),
        Message::GameList(list(&[game(1, "")])),
        Message::GameList(list(&[game(1, "a\nb")])),
        Message::GameList(list(&[game(1, &long)])),
        Message::GameList(dirty),
        icon(0, 0, &[]),
        icon(3, 0, &data[..2]),
        icon(3, 3, &[]),
        icon(chunk + 1, 1, &data),
        icon(65_537, 0, &data),
        request(GameAction::Icon(0)),
        request(GameAction::Launch(0)),
        status(GameLaunchState::Opening(0)),
    ] {
        assert!(encode_message(&envelope(bad), &mut buf).is_err(), "{bad:?}");
    }

    // Values only a broken or hostile peer writes.
    let mut corrupt = |message: Message<'_>, at: usize, value: u8| {
        let n = encode_message(&envelope(message), &mut buf).unwrap();
        buf[HEADER_LEN + at] = value;
        assert!(decode_message(&buf[..n]).is_err(), "{message:?} [{at}]");
    };
    corrupt(Message::GameList(list(&[game(1, "A")])), 4, 2);
    corrupt(Message::GameList(list(&[game(1, "A")])), 5, 4);
    corrupt(Message::GameList(list(&[game(1, "A")])), 23, 0xff);
    corrupt(request(GameAction::Launch(1)), 4, 3);
    corrupt(request(GameAction::Launch(1)), 12, 1);
    corrupt(status(GameLaunchState::Idle), 5, 1);
    corrupt(status(GameLaunchState::Open(1)), 4, 4);
    corrupt(
        status(GameLaunchState::Failed(1, GameLaunchFailure::Steam)),
        9,
        9,
    );
}

#[test]
fn messages_need_the_negotiated_capability() {
    let offered = CapabilityFlags::GAME_LAUNCHER_V1;
    let v = |minor| ProtocolVersion::new(PROTOCOL_MAJOR, minor);
    for message in [
        Message::GameList(list(&[])),
        icon(1, 0, &[1]),
        request(GameAction::Launch(1)),
        status(GameLaunchState::Idle),
    ] {
        assert!(message_permitted(v(30), offered, &message));
        assert!(!message_permitted(v(29), offered, &message));
        assert!(!message_permitted(v(30), CapabilityFlags::NONE, &message));
    }
}
