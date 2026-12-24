use snail_core::SessionId;
use snail_protocol::{
    decode_message, encode_message, CapabilityFlags, DecodeError, EncodeError, Envelope,
    GamepadState, Message, ProtocolVersion, Sequence, GAMEPAD_BTN_A, GAMEPAD_BTN_DPAD_RIGHT,
    GAMEPAD_BTN_GUIDE, GAMEPAD_BTN_L3, GAMEPAD_BTN_LB, GAMEPAD_BTN_R3, GAMEPAD_BTN_RB,
    GAMEPAD_BTN_START, GAMEPAD_MINOR, GAMEPAD_STATE_LEN, PROTOCOL_MAJOR,
};

#[test]
fn gamepad_state_round_trips_and_rejects_reserved_bits() {
    let version = ProtocolVersion::new(PROTOCOL_MAJOR, GAMEPAD_MINOR);
    let session = SessionId::new(42);
    let state = GamepadState {
        sequence: Sequence::new(9),
        buttons: GAMEPAD_BTN_A
            | GAMEPAD_BTN_LB
            | GAMEPAD_BTN_RB
            | GAMEPAD_BTN_START
            | GAMEPAD_BTN_GUIDE
            | GAMEPAD_BTN_L3
            | GAMEPAD_BTN_R3
            | GAMEPAD_BTN_DPAD_RIGHT,
        lt: 180,
        rt: 255,
        lx: -32_768,
        ly: 12_345,
        rx: 32_767,
        ry: -1,
    };
    assert!(!state.is_neutral());
    assert!(GamepadState::default().is_neutral());

    let env = Envelope {
        version,
        session_id: session,
        message: Message::GamepadState(state),
    };
    let mut buf = [0_u8; 128];
    let n = encode_message(&env, &mut buf).unwrap();
    assert_eq!(n, snail_protocol::HEADER_LEN + GAMEPAD_STATE_LEN);
    let decoded = decode_message(&buf[..n]).unwrap();
    assert_eq!(decoded, env);

    let bad = Envelope {
        version,
        session_id: session,
        message: Message::GamepadState(GamepadState {
            buttons: 1 << 15,
            ..GamepadState::default()
        }),
    };
    assert_eq!(
        encode_message(&bad, &mut buf),
        Err(EncodeError::InvalidField("gamepad_state.buttons"))
    );

    // Corrupt bit 15 on the wire and confirm decode rejects it too.
    buf[snail_protocol::HEADER_LEN + 5] |= 0x80;
    assert_eq!(
        decode_message(&buf[..n]),
        Err(DecodeError::InvalidField("gamepad_state.buttons"))
    );

    assert!(snail_protocol::capability_negotiated(
        version,
        CapabilityFlags::GAMEPAD_V1,
        CapabilityFlags::GAMEPAD_V1
    ));
}
