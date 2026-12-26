//! v0.8 synchronous spacewarp values carried by `MotionFieldChunk` and the
//! settings 15–17 (RFC-0007, capability `SSW_V1`).
//!
//! This crate validates chunk headers and sizes only. Decompressing and
//! interpreting the motion field belongs to `snail-ssw`.

use crate::settings::SettingRange;
use crate::wire::{MAX_MOTION_FIELD_DECODED, SSW_DEPTH_MINOR, SSW_HANDS_MINOR, SSW_PANELS_MINOR};

/// Processing bits of a motion field.
///
/// [`Self::HEAD_COMPENSATED`] is mandatory. [`Self::HAS_DEPTH`] was reserved
/// until v0.28 and [`Self::HAS_HANDS`] until v0.29: a chunk of an older version
/// that sets them is rejected. Unknown bits are rejected.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(transparent)]
pub struct MotionFieldFlags(u8);

impl MotionFieldFlags {
    /// No flags.
    pub const NONE: Self = Self(0);
    /// The previous frame was warped to this frame's render pose before
    /// estimation, so vectors describe scene motion only. Mandatory in v1.
    pub const HEAD_COMPENSATED: Self = Self(1 << 0);
    /// The frame starts a new scene; the headset must not synthesize from it.
    pub const SCENE_CUT: Self = Self(1 << 1);
    /// The payload also carries depth (RFC-0007 §2.3), and the previous frame
    /// was moved as well as turned to this frame's pose: vectors hold only what
    /// the parallax of a static world leaves. `v0.28`, `SSW_DEPTH_V1`.
    pub const HAS_DEPTH: Self = Self(1 << 2);
    /// After the depth, which it needs, the payload says which blocks go with a
    /// controller and how (RFC-0007 §2.4). `v0.29`, `SSW_HANDS_V1`.
    pub const HAS_HANDS: Self = Self(1 << 3);
    /// After the hands, which it needs, the payload says which blocks are of a flat
    /// piece and how it moves whole (RFC-0007 §2.5). `v0.31`, `SSW_PANELS_V1`.
    pub const HAS_PANELS: Self = Self(1 << 4);

    pub(crate) const KNOWN_BITS: u8 = (1 << 5) - 1;

    /// Creates flags only when all bits are defined through v0.8.
    pub const fn from_bits(bits: u8) -> Option<Self> {
        if bits & !Self::KNOWN_BITS == 0 {
            Some(Self(bits))
        } else {
            None
        }
    }

    /// Returns the wire bits.
    pub const fn bits(self) -> u8 {
        self.0
    }

    /// Combines flags.
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Returns whether all bits from `required` are present.
    pub const fn contains(self, required: Self) -> bool {
        self.0 & required.0 == required.0
    }

    /// Whether a sender may emit these flags in a session of `minor`:
    /// `HEAD_COMPENSATED` always, `HAS_DEPTH` from v0.28, `HAS_HANDS` with it
    /// from v0.29, and `HAS_PANELS` with both from v0.31.
    pub(crate) const fn is_valid_for(self, minor: u16) -> bool {
        self.contains(Self::HEAD_COMPENSATED)
            && (minor >= SSW_DEPTH_MINOR || !self.contains(Self::HAS_DEPTH))
            && (minor >= SSW_HANDS_MINOR && self.contains(Self::HAS_DEPTH)
                || !self.contains(Self::HAS_HANDS))
            && (minor >= SSW_PANELS_MINOR && self.contains(Self::HAS_HANDS)
                || !self.contains(Self::HAS_PANELS))
    }
}

/// How the payload bytes of a motion field are compressed.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum MotionFieldEncoding {
    /// The decoded field itself; `payload_total` equals its decoded size.
    Raw = 0,
    /// Horizontal delta on the vector section, then zero-run tokens (v1).
    DeltaZeroRun = 1,
}

impl MotionFieldEncoding {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Raw),
            1 => Some(Self::DeltaZeroRun),
            _ => None,
        }
    }
}

/// Exact decompressed size of a motion field: `2B + ceil(B / 4)` bytes with
/// `B = eyes * grid_w * grid_h` (one `(dx, dy)` pair and two confidence bits
/// per block).
///
/// Does not apply [`MAX_MOTION_FIELD_DECODED`]; see
/// [`motion_field_decoded_len_checked`].
pub const fn motion_field_decoded_len(eyes: u8, grid_w: u8, grid_h: u8) -> usize {
    let blocks = eyes as usize * grid_w as usize * grid_h as usize;
    2 * blocks + blocks.div_ceil(4)
}

/// [`motion_field_decoded_len`], or `None` when it is zero or exceeds
/// [`MAX_MOTION_FIELD_DECODED`].
pub const fn motion_field_decoded_len_checked(eyes: u8, grid_w: u8, grid_h: u8) -> Option<usize> {
    let len = motion_field_decoded_len(eyes, grid_w, grid_h);
    if len == 0 || len > MAX_MOTION_FIELD_DECODED {
        None
    } else {
        Some(len)
    }
}

/// Decompressed bytes the depth of a field adds (RFC-0007 §2.3): one per 32-px
/// block and one bit per vector block. `block_px` is 8, 16 or 32.
pub const fn motion_field_depth_len(eyes: u8, grid_w: u8, grid_h: u8, block_px: u8) -> usize {
    let finer = 32 / block_px as usize;
    let depth_blocks =
        eyes as usize * (grid_w as usize).div_ceil(finer) * (grid_h as usize).div_ceil(finer);
    let blocks = eyes as usize * grid_w as usize * grid_h as usize;
    depth_blocks + blocks.div_ceil(8)
}

/// Decompressed bytes the hands of a field add (RFC-0007 §2.4): how far they lag,
/// 15 floats per hand, and two bits per vector block.
pub const fn motion_field_hands_len(eyes: u8, grid_w: u8, grid_h: u8) -> usize {
    let blocks = eyes as usize * grid_w as usize * grid_h as usize;
    1 + 2 * 15 * 4 + 2 * blocks.div_ceil(8)
}

/// Bytes of the panels section of a field with `HAS_PANELS`, before compression
/// (RFC-0007 §2.5): 18 `f32` for each of four panels and three bitmaps.
pub const fn motion_field_panels_len(eyes: u8, grid_w: u8, grid_h: u8) -> usize {
    let blocks = eyes as usize * grid_w as usize * grid_h as usize;
    4 * 18 * 4 + 3 * blocks.div_ceil(8)
}

/// Range of setting 15, SSW mode: 0 off, 1 auto, 2 locked half, 3 adaptive.
pub const SSW_MODE_RANGE: SettingRange = SettingRange::Enum { options: 4 };

/// Range of setting 16, SSW motion budget: 250–8,000 kbps in steps of 250.
pub const SSW_MOTION_BUDGET_RANGE: SettingRange = SettingRange::U32 {
    minimum: 250,
    maximum: 8_000,
    step: 250,
};

/// Default of setting 16, SSW motion budget, in kbps.
pub const SSW_MOTION_BUDGET_DEFAULT_KBPS: u32 = 2_000;

/// Range of setting 17, SSW estimator: 0 PC, 1 headset (reserved, PR-12).
pub const SSW_ESTIMATOR_RANGE: SettingRange = SettingRange::Enum { options: 2 };

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::SettingValue;

    #[test]
    fn decoded_len_matches_the_rfc_examples() {
        // 1280x1440 per eye, 16 px blocks: 80x90 blocks per eye.
        assert_eq!(motion_field_decoded_len(2, 80, 90), 32_400);
        // 1832x1920 per eye, 16 px blocks: 115x120 blocks per eye.
        assert_eq!(motion_field_decoded_len(2, 115, 120), 62_100);
        assert_eq!(motion_field_decoded_len(2, 1, 1), 5);
        assert_eq!(motion_field_decoded_len(1, 1, 1), 3);
        assert_eq!(motion_field_decoded_len_checked(2, 115, 120), Some(62_100));
        assert_eq!(motion_field_decoded_len_checked(2, 160, 160), None);
        assert_eq!(motion_field_decoded_len_checked(2, 0, 10), None);
        assert_eq!(
            motion_field_decoded_len(2, 160, 160),
            2 * 51_200 + 12_800,
            "the largest grid cannot overflow"
        );
    }

    #[test]
    fn depth_adds_a_byte_per_large_block_and_a_bit_per_block() {
        assert_eq!(motion_field_depth_len(2, 80, 90, 16), 3_600 + 1_800);
        assert_eq!(motion_field_depth_len(2, 115, 120, 16), 6_960 + 3_450);
        assert_eq!(motion_field_depth_len(2, 40, 45, 32), 3_600 + 450);
        assert_eq!(motion_field_depth_len(2, 5, 1, 8), 4 + 2);
    }

    #[test]
    fn flags_reject_unknown_bits_and_need_head_compensation() {
        assert_eq!(MotionFieldFlags::from_bits(1 << 5), None);
        let head = MotionFieldFlags::HEAD_COMPENSATED;
        assert!(head.is_valid_for(8));
        assert!(head.union(MotionFieldFlags::SCENE_CUT).is_valid_for(8));
        assert!(!MotionFieldFlags::SCENE_CUT.is_valid_for(8));
        let depth = head.union(MotionFieldFlags::HAS_DEPTH);
        assert!(!depth.is_valid_for(SSW_DEPTH_MINOR - 1));
        assert!(depth.is_valid_for(SSW_DEPTH_MINOR));
        assert!(!MotionFieldFlags::HAS_DEPTH.is_valid_for(SSW_DEPTH_MINOR));
        let hands = depth.union(MotionFieldFlags::HAS_HANDS);
        assert!(!hands.is_valid_for(SSW_HANDS_MINOR - 1));
        assert!(hands.is_valid_for(SSW_HANDS_MINOR));
        assert!(!head
            .union(MotionFieldFlags::HAS_HANDS)
            .is_valid_for(SSW_HANDS_MINOR));
        let panels = hands.union(MotionFieldFlags::HAS_PANELS);
        assert!(!panels.is_valid_for(SSW_PANELS_MINOR - 1));
        assert!(panels.is_valid_for(SSW_PANELS_MINOR));
        assert!(!depth
            .union(MotionFieldFlags::HAS_PANELS)
            .is_valid_for(SSW_PANELS_MINOR));
    }

    #[test]
    fn setting_ranges_hold_their_defaults() {
        assert!(SSW_MODE_RANGE.is_valid() && SSW_MODE_RANGE.contains(SettingValue::Enum(3)));
        assert!(!SSW_MODE_RANGE.contains(SettingValue::Enum(4)));
        assert!(SSW_MOTION_BUDGET_RANGE.is_valid());
        assert!(SSW_MOTION_BUDGET_RANGE.contains(SettingValue::U32(SSW_MOTION_BUDGET_DEFAULT_KBPS)));
        assert!(!SSW_MOTION_BUDGET_RANGE.contains(SettingValue::U32(8_250)));
        assert!(
            SSW_ESTIMATOR_RANGE.is_valid() && !SSW_ESTIMATOR_RANGE.contains(SettingValue::Enum(2))
        );
    }
}
