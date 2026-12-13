//! Canal A v3 body block: the virtual trackers estimated by the server.
//!
//! A v3 response is the v2 response, byte for byte, followed by a fixed
//! [`BODY_BLOCK_LEN`] block:
//!
//! | Offset | Size | Field |
//! | ---: | ---: | --- |
//! | 0 | 4 | `revision` (bumped on calibration and settings changes) |
//! | 4 | 4 | `source_sequence` (head sample the body was solved from) |
//! | 8 | 8 | `pose_time_pc_ns` of that sample |
//! | 16 | 1 | `calibrated` (0/1) |
//! | 17 | 1 | `count` (0..=8 valid entries, at the front) |
//! | 18 | 1 | `posture` (0 unknown, 1 standing, 2 crouching, 3 sitting, 4 lying) |
//! | 19 | 1 | reserved, zero |
//! | 20 | 4 | `world_y_offset_m` (`f32`, little-endian, vertical world shift) |
//! | 24 | 8 × 64 | tracker entries |
//!
//! Tracker entry (64 B): `role u8`, `flags u8`, reserved `u16`, pose as 13
//! `f32` (position, orientation `[x,y,z,w]`, linear and angular velocity),
//! `confidence f32`, 4 reserved bytes. Unused entries are all zero.
//!
//! The layout is frozen: new fields go in reserved bytes or a new version.

use std::io;

use snail_core::Pose;

use crate::wire::{get_u32, get_u64, invalid_data, is_zero, put_u32, put_u64};

/// Most trackers one body block carries.
pub const MAX_BODY_TRACKERS: usize = 8;
/// Bytes of one tracker entry.
pub const BODY_TRACKER_WIRE_LEN: usize = 64;
const BODY_HEADER_LEN: usize = 24;
/// Bytes of the whole body block appended to a v3 response.
pub const BODY_BLOCK_LEN: usize = BODY_HEADER_LEN + MAX_BODY_TRACKERS * BODY_TRACKER_WIRE_LEN;

/// Tracker roles on the wire (same ids as `snail_body::TrackerRole`).
pub mod body_roles {
    pub const WAIST: u8 = 1;
    pub const LEFT_FOOT: u8 = 2;
    pub const RIGHT_FOOT: u8 = 3;
    pub const LEFT_KNEE: u8 = 4;
    pub const RIGHT_KNEE: u8 = 5;
    pub const CHEST: u8 = 6;
    pub const LEFT_ELBOW: u8 = 7;
    pub const RIGHT_ELBOW: u8 = 8;
    /// Highest known role id.
    pub const MAX: u8 = RIGHT_ELBOW;
}

/// Per-tracker flags.
pub mod body_flags {
    /// The pose is a live estimate (always set on published entries).
    pub const VALID: u8 = 1 << 0;
    /// A foot on the ground: its velocity is exactly zero.
    pub const PLANTED: u8 = 1 << 1;
    /// The headset was lost; this is the last body, held (no velocity).
    pub const HELD: u8 = 1 << 2;
    pub const ALL: u8 = VALID | PLANTED | HELD;
}

/// One virtual tracker.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodyTrackerState {
    /// [`body_roles`] id.
    pub role: u8,
    /// [`body_flags`] bits.
    pub flags: u8,
    pub pose: Pose,
    /// `1` fresh, decays to `0` while held.
    pub confidence: f32,
}

impl BodyTrackerState {
    const EMPTY: Self = Self {
        role: 0,
        flags: 0,
        pose: Pose {
            position: [0.0; 3],
            orientation: [0.0; 4],
            linear_velocity: [0.0; 3],
            angular_velocity: [0.0; 3],
        },
        confidence: 0.0,
    };

    pub fn is_well_formed(&self) -> bool {
        (1..=body_roles::MAX).contains(&self.role)
            && self.flags & !body_flags::ALL == 0
            && self.flags & body_flags::VALID != 0
            && self.pose.is_finite()
            && self.pose.has_normalized_orientation(0.01)
            && self.confidence.is_finite()
            && (0.0..=1.0).contains(&self.confidence)
    }
}

/// The body of one estimator update. `count == 0` means no trackers (body
/// tracking off, not started yet, or lost for too long).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodySnapshot {
    pub revision: u32,
    pub source_sequence: u32,
    pub pose_time_pc_ns: u64,
    pub calibrated: bool,
    /// 0 unknown, 1 standing, 2 crouching, 3 sitting, 4 lying.
    pub posture: u8,
    pub count: u8,
    pub world_y_offset_m: f32,
    pub trackers: [BodyTrackerState; MAX_BODY_TRACKERS],
}

impl BodySnapshot {
    pub const EMPTY: Self = Self {
        revision: 0,
        source_sequence: 0,
        pose_time_pc_ns: 0,
        calibrated: false,
        posture: 0,
        count: 0,
        world_y_offset_m: 0.0,
        trackers: [BodyTrackerState::EMPTY; MAX_BODY_TRACKERS],
    };

    /// The valid entries.
    pub fn trackers(&self) -> &[BodyTrackerState] {
        &self.trackers[..usize::from(self.count).min(MAX_BODY_TRACKERS)]
    }

    pub fn tracker(&self, role: u8) -> Option<&BodyTrackerState> {
        self.trackers().iter().find(|t| t.role == role)
    }

    /// Valid counts, finite bounded world Y offset, and well-formed entries.
    pub fn is_well_formed(&self) -> bool {
        let count = usize::from(self.count);
        if count > MAX_BODY_TRACKERS
            || self.posture > 4
            || !self.world_y_offset_m.is_finite()
            || self.world_y_offset_m.abs() > 10.0
        {
            return false;
        }
        let used = &self.trackers[..count];
        used.iter().all(BodyTrackerState::is_well_formed)
            && used
                .iter()
                .enumerate()
                .all(|(i, t)| used[..i].iter().all(|u| u.role != t.role))
            && self.trackers[count..]
                .iter()
                .all(|t| *t == BodyTrackerState::EMPTY)
    }
}

impl Default for BodySnapshot {
    fn default() -> Self {
        Self::EMPTY
    }
}

pub(crate) fn encode_body(dst: &mut [u8], body: &BodySnapshot) {
    debug_assert_eq!(dst.len(), BODY_BLOCK_LEN);
    dst.fill(0);
    put_u32(dst, 0, body.revision);
    put_u32(dst, 4, body.source_sequence);
    put_u64(dst, 8, body.pose_time_pc_ns);
    dst[16] = u8::from(body.calibrated);
    dst[17] = body.count;
    dst[18] = body.posture;
    put_u32(dst, 20, body.world_y_offset_m.to_bits());
    for (i, t) in body.trackers().iter().enumerate() {
        let e = &mut dst[BODY_HEADER_LEN + i * BODY_TRACKER_WIRE_LEN..][..BODY_TRACKER_WIRE_LEN];
        e[0] = t.role;
        e[1] = t.flags;
        crate::wire::encode_pose_floats(e, 4, t.pose);
        put_u32(e, 56, t.confidence.to_bits());
    }
}

pub(crate) fn decode_body(src: &[u8]) -> io::Result<BodySnapshot> {
    if src.len() != BODY_BLOCK_LEN || src[16] > 1 || src[19] != 0 {
        return Err(invalid_data("invalid body block header"));
    }
    let mut body = BodySnapshot {
        revision: get_u32(src, 0),
        source_sequence: get_u32(src, 4),
        pose_time_pc_ns: get_u64(src, 8),
        calibrated: src[16] == 1,
        count: src[17],
        posture: src[18],
        world_y_offset_m: f32::from_bits(get_u32(src, 20)),
        ..BodySnapshot::EMPTY
    };
    if usize::from(body.count) > MAX_BODY_TRACKERS {
        return Err(invalid_data("body block tracker count out of range"));
    }
    for (i, slot) in body.trackers.iter_mut().enumerate() {
        let e = &src[BODY_HEADER_LEN + i * BODY_TRACKER_WIRE_LEN..][..BODY_TRACKER_WIRE_LEN];
        if i >= usize::from(body.count) {
            if !is_zero(e) {
                return Err(invalid_data("unused body tracker entry is not zero"));
            }
            continue;
        }
        if !is_zero(&e[2..4]) || !is_zero(&e[60..]) {
            return Err(invalid_data("body tracker reserved bytes set"));
        }
        let f = |k: usize| f32::from_bits(get_u32(e, 4 + k * 4));
        *slot = BodyTrackerState {
            role: e[0],
            flags: e[1],
            pose: Pose {
                position: [f(0), f(1), f(2)],
                orientation: [f(3), f(4), f(5), f(6)],
                linear_velocity: [f(7), f(8), f(9)],
                angular_velocity: [f(10), f(11), f(12)],
            },
            confidence: f32::from_bits(get_u32(e, 56)),
        };
    }
    if !body.is_well_formed() {
        return Err(invalid_data("malformed body block"));
    }
    Ok(body)
}

/// A well-formed body with `count` trackers (tests).
#[cfg(test)]
pub(crate) fn sample_body(count: u8) -> BodySnapshot {
    tests::sample_body(count)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(super) fn sample_body(count: u8) -> BodySnapshot {
        let mut body = BodySnapshot {
            revision: 3,
            source_sequence: 77,
            pose_time_pc_ns: 123_456_789,
            calibrated: true,
            posture: 1,
            count,
            ..BodySnapshot::EMPTY
        };
        for i in 0..usize::from(count) {
            body.trackers[i] = BodyTrackerState {
                role: i as u8 + 1,
                flags: body_flags::VALID | if i == 1 { body_flags::PLANTED } else { 0 },
                pose: Pose {
                    position: [0.1 * i as f32, 0.9, -0.2],
                    orientation: [0.0, 0.38268343, 0.0, 0.9238795],
                    linear_velocity: [0.0, 0.0, 0.5],
                    angular_velocity: [0.0, 1.0, 0.0],
                },
                confidence: 1.0,
            };
        }
        body
    }

    #[test]
    fn body_block_round_trips() {
        for count in [0, 3, 6, 8] {
            let mut body = sample_body(count);
            body.world_y_offset_m = if count > 0 { -0.53 } else { 0.0 };
            assert!(body.is_well_formed());
            let mut bytes = [0xAA_u8; BODY_BLOCK_LEN];
            encode_body(&mut bytes, &body);
            assert_eq!(decode_body(&bytes).unwrap(), body);
        }
        assert_eq!(
            decode_body(&[0; BODY_BLOCK_LEN]).unwrap(),
            BodySnapshot::EMPTY
        );
    }

    #[test]
    fn body_block_rejects_malformed_input() {
        let body = sample_body(6);
        let mut good = [0_u8; BODY_BLOCK_LEN];
        encode_body(&mut good, &body);
        let tamper = |at: usize, value: u8| {
            let mut b = good;
            b[at] = value;
            decode_body(&b)
        };
        assert!(tamper(16, 2).is_err(), "calibrated must be 0/1");
        assert!(tamper(17, 9).is_err(), "count > 8");
        assert!(tamper(18, 5).is_err(), "unknown posture");
        assert!(tamper(19, 1).is_err(), "header reserved");
        let mut bad_buf = [0_u8; BODY_BLOCK_LEN];
        let mut bad_offset = body;
        bad_offset.world_y_offset_m = f32::NAN;
        assert!(!bad_offset.is_well_formed());
        encode_body(&mut bad_buf, &bad_offset);
        assert!(decode_body(&bad_buf).is_err(), "NaN world_y_offset_m");
        bad_offset.world_y_offset_m = 15.0;
        assert!(!bad_offset.is_well_formed());
        encode_body(&mut bad_buf, &bad_offset);
        assert!(
            decode_body(&bad_buf).is_err(),
            "out-of-range world_y_offset_m"
        );
        assert!(tamper(BODY_HEADER_LEN, 0).is_err(), "role 0");
        assert!(tamper(BODY_HEADER_LEN + 1, 0).is_err(), "VALID missing");
        assert!(tamper(BODY_HEADER_LEN + 1, 0x80).is_err(), "unknown flag");
        assert!(tamper(BODY_HEADER_LEN + 2, 1).is_err(), "entry reserved");
        assert!(
            tamper(BODY_HEADER_LEN + 6 * BODY_TRACKER_WIRE_LEN, 1).is_err(),
            "unused entry must be zero"
        );
        // Duplicate role.
        assert!(tamper(BODY_HEADER_LEN + BODY_TRACKER_WIRE_LEN, 1).is_err());
        // Non-unit orientation (w = 2).
        let mut b = good;
        put_u32(&mut b, BODY_HEADER_LEN + 4 + 6 * 4, 2.0_f32.to_bits());
        assert!(decode_body(&b).is_err());
        assert!(decode_body(&good[..BODY_BLOCK_LEN - 1]).is_err());
    }
}
