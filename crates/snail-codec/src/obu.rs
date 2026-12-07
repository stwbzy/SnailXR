//! Allocation-free walking of low-overhead AV1 OBU streams (AV1 specification §5.3).

/// `obu_type` of a sequence header.
pub const AV1_OBU_SEQUENCE_HEADER: u8 = 1;
/// `obu_type` of a temporal delimiter.
pub const AV1_OBU_TEMPORAL_DELIMITER: u8 = 2;
/// `obu_type` of a frame header.
pub const AV1_OBU_FRAME_HEADER: u8 = 3;
/// `obu_type` of a tile group.
pub const AV1_OBU_TILE_GROUP: u8 = 4;
/// `obu_type` of a metadata OBU.
pub const AV1_OBU_METADATA: u8 = 5;
/// `obu_type` of a frame (header and tile group in one OBU).
pub const AV1_OBU_FRAME: u8 = 6;
/// `obu_type` of a padding OBU.
pub const AV1_OBU_PADDING: u8 = 15;

/// `frame_type` of a key frame.
pub const AV1_FRAME_KEY: u8 = 0;
/// `frame_type` of an inter frame.
pub const AV1_FRAME_INTER: u8 = 1;

/// One OBU of a low-overhead stream.
#[derive(Clone, Copy, Debug)]
pub struct Av1Obu<'a> {
    /// `obu_type`.
    pub kind: u8,
    /// The whole OBU, header included.
    pub bytes: &'a [u8],
    /// `obu_payload`.
    pub payload: &'a [u8],
}

/// Iterates over the OBUs of a low-overhead stream (supports `obu_has_size_field = 1`,
/// and a final OBU with `obu_has_size_field = 0` per AV1 §5.3.1).
///
/// The iterator ends at the first malformed OBU. Callers that need the whole buffer to be
/// well formed must check that the yielded OBUs cover it (see [`crate::validate_access_unit`]).
pub fn av1_obus(data: &[u8]) -> impl Iterator<Item = Av1Obu<'_>> {
    let mut at = 0;
    core::iter::from_fn(move || {
        let header = *data.get(at)?;
        // obu_forbidden_bit must be 0.
        if header & 0x80 != 0 {
            return None;
        }
        let extension = header & 0x04 != 0;
        let pos = at + 1 + usize::from(extension);
        if pos > data.len() {
            return None;
        }
        if header & 0x02 == 0 {
            let obu = Av1Obu {
                kind: (header >> 3) & 0x0f,
                bytes: &data[at..],
                payload: &data[pos..],
            };
            at = data.len();
            return Some(obu);
        }
        let mut cur = pos;
        let mut size = 0_u64;
        let mut terminated = false;
        for i in 0..8 {
            let byte = *data.get(cur)?;
            cur += 1;
            size |= u64::from(byte & 0x7f) << (7 * i);
            if byte & 0x80 == 0 {
                terminated = true;
                break;
            }
        }
        if !terminated || size > u64::from(u32::MAX) {
            return None;
        }
        let size = usize::try_from(size).ok()?;
        let end = cur.checked_add(size).filter(|&end| end <= data.len())?;
        let obu = Av1Obu {
            kind: (header >> 3) & 0x0f,
            bytes: &data[at..end],
            payload: &data[cur..end],
        };
        at = end;
        Some(obu)
    })
}

/// First syntax elements of `uncompressed_header()` (AV1 §5.9.2) for a stream whose sequence
/// header has `reduced_still_picture_header = 0`, which every SnailXR encoder guarantees.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Av1FrameHeader {
    /// `show_existing_frame`.
    pub show_existing_frame: bool,
    /// `frame_type` (0 key, 1 inter, 2 intra-only, 3 switch). Meaningless when
    /// `show_existing_frame` is set.
    pub frame_type: u8,
    /// `show_frame`. Meaningless when `show_existing_frame` is set.
    pub show_frame: bool,
}

impl Av1FrameHeader {
    /// Reads the leading bits of a frame header or frame OBU payload.
    pub fn parse(payload: &[u8]) -> Option<Self> {
        let byte = *payload.first()?;
        Some(Self {
            show_existing_frame: byte & 0x80 != 0,
            frame_type: (byte >> 5) & 0x03,
            show_frame: byte & 0x10 != 0,
        })
    }

    /// A newly decoded key frame that is also shown.
    pub const fn is_shown_key_frame(self) -> bool {
        !self.show_existing_frame && self.frame_type == AV1_FRAME_KEY && self.show_frame
    }
}
