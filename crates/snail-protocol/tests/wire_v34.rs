//! v0.34: `FRAME_RECOVERY_V1` and the recovery bit of `FrameFlags`.

use snail_protocol::{
    capability_negotiated, CapabilityFlags, FrameFlags, ProtocolVersion, FRAME_RECOVERY_MINOR,
    PROTOCOL_MAJOR, PROTOCOL_MINOR,
};

#[test]
fn v034_constants_are_stable() {
    const { assert!(PROTOCOL_MINOR >= FRAME_RECOVERY_MINOR) };
    assert_eq!(FRAME_RECOVERY_MINOR, 34);
    assert_eq!(CapabilityFlags::FRAME_RECOVERY_V1.bits(), 1 << 39);
    assert_eq!(FrameFlags::RECOVERY.bits(), 1 << 5);
    assert_eq!(FrameFlags::from_bits(1 << 5), Some(FrameFlags::RECOVERY));
    assert_eq!(FrameFlags::from_bits(1 << 6), None);
}

#[test]
fn recovery_needs_both_ends_at_v034() {
    let capability = CapabilityFlags::FRAME_RECOVERY_V1;
    let at = |minor| ProtocolVersion::new(PROTOCOL_MAJOR, minor);
    assert!(!capability_negotiated(at(33), capability, capability));
    assert!(capability_negotiated(at(34), capability, capability));
}
