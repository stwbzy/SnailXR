//! One admission check for a live encoded access unit, shared by the PC and the headset.
//!
//! The PC validates what its encoder produced before it spends bandwidth on it, and the headset
//! validates what arrived before it spends a decoder input slot on it. Both used to carry their
//! own copy of the NAL masks; this is the single definition.

use crate::obu::{
    av1_obus, Av1FrameHeader, AV1_FRAME_INTER, AV1_FRAME_KEY, AV1_OBU_FRAME, AV1_OBU_FRAME_HEADER,
    AV1_OBU_METADATA, AV1_OBU_PADDING, AV1_OBU_SEQUENCE_HEADER, AV1_OBU_TEMPORAL_DELIMITER,
    AV1_OBU_TILE_GROUP,
};
use crate::{parse_annex_b_access_units_for_codec, VideoCodec};

/// Why an access unit was rejected. The text is for logs, not for matching.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AccessUnitError(&'static str);

impl AccessUnitError {
    /// Human-readable reason.
    pub const fn reason(self) -> &'static str {
        self.0
    }
}

impl core::fmt::Display for AccessUnitError {
    fn fmt(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        formatter.write_str(self.0)
    }
}

impl std::error::Error for AccessUnitError {}

/// Checks that `bytes` is exactly one access unit of `codec` whose contents agree with
/// `is_keyframe`.
///
/// - **AVC / HEVC** (Annex B, AUD-delimited): one access unit; a keyframe carries the parameter
///   sets and an IDR (IRAP for HEVC) slice and nothing else; a dependent frame carries only
///   non-IRAP slices and no parameter sets.
/// - **AV1** (low-overhead OBUs, no Annex B): the OBUs are well formed and cover the whole buffer;
///   there is exactly one shown frame, either one `OBU_FRAME` or one `OBU_FRAME_HEADER` followed by
///   its tile groups. A keyframe carries the sequence header and a `KEY_FRAME`; a dependent frame
///   carries no sequence header and an `INTER_FRAME`.
///
/// Allocation-free. It does not decode anything beyond the first byte of each frame header.
pub fn validate_access_unit(
    codec: VideoCodec,
    is_keyframe: bool,
    bytes: &[u8],
) -> Result<(), AccessUnitError> {
    match codec {
        VideoCodec::Avc | VideoCodec::Hevc => validate_annex_b(codec, is_keyframe, bytes),
        VideoCodec::Av1 => validate_av1(is_keyframe, bytes),
    }
}

fn validate_annex_b(
    codec: VideoCodec,
    is_keyframe: bool,
    bytes: &[u8],
) -> Result<(), AccessUnitError> {
    let units = parse_annex_b_access_units_for_codec::<1>(codec, bytes)
        .map_err(|_| AccessUnitError("Annex B framing is invalid"))?;
    if units.len() != 1 {
        return Err(AccessUnitError("expected exactly one access unit"));
    }
    let mut mask = 0_u64;
    for window in bytes.windows(4) {
        if window[..3] == [0, 0, 1] {
            let nal = match codec {
                VideoCodec::Avc => window[3] & 0x1F,
                VideoCodec::Hevc => (window[3] >> 1) & 0x3F,
                VideoCodec::Av1 => return Err(AccessUnitError("AV1 is not Annex B")),
            };
            mask |= 1_u64 << nal;
        }
    }
    let valid = match codec {
        VideoCodec::Avc => {
            const PARAMETER_SETS_AND_IDR: u64 = (1 << 5) | (1 << 7) | (1 << 8);
            if is_keyframe {
                (mask & PARAMETER_SETS_AND_IDR) == PARAMETER_SETS_AND_IDR && (mask & 0b11110) == 0
            } else {
                (mask & (1 << 1)) != 0
                    && (mask & PARAMETER_SETS_AND_IDR) == 0
                    && (mask & 0b11100) == 0
            }
        }
        VideoCodec::Hevc => {
            const IRAP_MASK: u64 = 0b11_1111 << 16;
            const NON_IRAP_VCL_MASK: u64 = 0x3FF;
            const PARAM_SET_MASK: u64 = (1 << 32) | (1 << 33) | (1 << 34);
            if is_keyframe {
                (mask & PARAM_SET_MASK) == PARAM_SET_MASK
                    && (mask & ((1 << 19) | (1 << 20))) != 0
                    && (mask & NON_IRAP_VCL_MASK) == 0
            } else {
                (mask & (1 << 1)) != 0
                    && (mask & (IRAP_MASK | PARAM_SET_MASK)) == 0
                    && (mask & (NON_IRAP_VCL_MASK & !(1 << 1))) == 0
            }
        }
        VideoCodec::Av1 => false,
    };
    if valid {
        Ok(())
    } else {
        Err(AccessUnitError(
            "NAL unit set does not match the frame kind",
        ))
    }
}

fn validate_av1(is_keyframe: bool, bytes: &[u8]) -> Result<(), AccessUnitError> {
    if bytes.is_empty() {
        return Err(AccessUnitError("empty AV1 temporal unit"));
    }
    let mut covered = 0_usize;
    let mut sequence_headers = 0_u32;
    let mut frame_headers = 0_u32;
    let mut tile_groups = 0_u32;
    let mut frame_obu = false;
    let mut header = None;
    let mut frame_seen = false;
    for (index, obu) in av1_obus(bytes).enumerate() {
        covered += obu.bytes.len();
        match obu.kind {
            AV1_OBU_TEMPORAL_DELIMITER => {
                if index != 0 {
                    return Err(AccessUnitError("temporal delimiter is not first"));
                }
            }
            AV1_OBU_SEQUENCE_HEADER => {
                if frame_seen || obu.payload.is_empty() {
                    return Err(AccessUnitError("misplaced or empty sequence header"));
                }
                sequence_headers += 1;
            }
            AV1_OBU_FRAME | AV1_OBU_FRAME_HEADER => {
                if frame_seen {
                    return Err(AccessUnitError("more than one frame in the unit"));
                }
                frame_seen = true;
                frame_headers += 1;
                frame_obu = obu.kind == AV1_OBU_FRAME;
                header = Av1FrameHeader::parse(obu.payload);
            }
            AV1_OBU_TILE_GROUP => {
                if !frame_seen || frame_obu {
                    return Err(AccessUnitError("tile group without a frame header"));
                }
                tile_groups += 1;
            }
            AV1_OBU_METADATA | AV1_OBU_PADDING => {}
            _ => return Err(AccessUnitError("unexpected OBU type")),
        }
    }
    if covered != bytes.len() {
        return Err(AccessUnitError("malformed OBU framing"));
    }
    if frame_headers != 1 || (!frame_obu && tile_groups == 0) {
        return Err(AccessUnitError("expected exactly one complete frame"));
    }
    let header = header.ok_or(AccessUnitError("frame header is empty"))?;
    if header.show_existing_frame || !header.show_frame {
        return Err(AccessUnitError("frame is not a newly shown frame"));
    }
    if is_keyframe {
        if sequence_headers != 1 || header.frame_type != AV1_FRAME_KEY {
            return Err(AccessUnitError(
                "keyframe needs one sequence header and a KEY_FRAME",
            ));
        }
    } else if sequence_headers != 0 || header.frame_type != AV1_FRAME_INTER {
        return Err(AccessUnitError(
            "dependent frame needs an INTER_FRAME and no sequence header",
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn obu(kind: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![(kind << 3) | 0x02, payload.len() as u8];
        out.extend_from_slice(payload);
        out
    }

    /// `OBU_FRAME_HEADER` the way the VA-API encoder writes it: a 4-byte `leb128` size.
    fn padded_frame_header(first_byte: u8, extra: usize) -> Vec<u8> {
        let size = 1 + extra;
        let mut out = vec![(AV1_OBU_FRAME_HEADER << 3) | 0x02];
        out.extend_from_slice(&[
            0x80 | (size & 0x7f) as u8,
            0x80 | ((size >> 7) & 0x7f) as u8,
            0x80 | ((size >> 14) & 0x7f) as u8,
            ((size >> 21) & 0x7f) as u8,
        ]);
        out.push(first_byte);
        out.extend(core::iter::repeat_n(0_u8, extra));
        out
    }

    // show_existing_frame = 0, frame_type = KEY, show_frame = 1
    const KEY_HEADER: u8 = 0b0001_0000;
    // show_existing_frame = 0, frame_type = INTER, show_frame = 1
    const INTER_HEADER: u8 = 0b0011_0000;

    fn concat(parts: &[Vec<u8>]) -> Vec<u8> {
        parts.concat()
    }

    fn key_unit() -> Vec<u8> {
        concat(&[
            obu(AV1_OBU_SEQUENCE_HEADER, &[0x00, 0x00, 0x00, 0x2c]),
            padded_frame_header(KEY_HEADER, 5),
            obu(AV1_OBU_TILE_GROUP, &[0xaa; 40]),
        ])
    }

    fn inter_unit() -> Vec<u8> {
        concat(&[
            padded_frame_header(INTER_HEADER, 3),
            obu(AV1_OBU_TILE_GROUP, &[0xbb; 30]),
        ])
    }

    #[test]
    fn av1_encoder_shaped_units_are_accepted() {
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, true, &key_unit()),
            Ok(())
        );
        assert_eq!(
            validate_access_unit(VideoCodec::Av1, false, &inter_unit()),
            Ok(())
        );
    }

    #[test]
    fn av1_single_frame_obu_and_extra_obus_are_accepted() {
        let key = concat(&[
            obu(AV1_OBU_TEMPORAL_DELIMITER, &[]),
            obu(AV1_OBU_SEQUENCE_HEADER, &[1, 2, 3]),
            obu(AV1_OBU_METADATA, &[1, 2]),
            obu(AV1_OBU_FRAME, &[KEY_HEADER, 9, 9, 9]),
            obu(AV1_OBU_PADDING, &[0, 0]),
        ]);
        assert_eq!(validate_access_unit(VideoCodec::Av1, true, &key), Ok(()));
        let inter = obu(AV1_OBU_FRAME, &[INTER_HEADER, 9, 9, 9]);
        assert_eq!(validate_access_unit(VideoCodec::Av1, false, &inter), Ok(()));
    }

    #[test]
    fn av1_last_obu_without_size_field_covers_the_rest() {
        let mut unit = obu(AV1_OBU_SEQUENCE_HEADER, &[1, 2, 3]);
        unit.extend_from_slice(&[AV1_OBU_FRAME << 3, KEY_HEADER, 1, 2, 3]);
        assert_eq!(validate_access_unit(VideoCodec::Av1, true, &unit), Ok(()));
    }

    #[test]
    fn av1_rejects_keyframe_flag_that_disagrees_with_the_bitstream() {
        assert!(validate_access_unit(VideoCodec::Av1, false, &key_unit()).is_err());
        assert!(validate_access_unit(VideoCodec::Av1, true, &inter_unit()).is_err());
    }

    #[test]
    fn av1_rejects_truncated_and_malformed_units() {
        let key = key_unit();
        for cut in 1..key.len() {
            // Cutting inside an OBU, or dropping the tile group, must never be accepted.
            assert!(
                validate_access_unit(VideoCodec::Av1, true, &key[..cut]).is_err(),
                "cut {cut} was accepted"
            );
        }
        assert!(validate_access_unit(VideoCodec::Av1, true, &[]).is_err());
        // leb128 that never terminates.
        let endless = [
            (AV1_OBU_FRAME << 3) | 0x02,
            0x80,
            0x80,
            0x80,
            0x80,
            0x80,
            0x80,
            0x80,
            0x80,
        ];
        assert!(validate_access_unit(VideoCodec::Av1, false, &endless).is_err());
        // obu_forbidden_bit set.
        let mut forbidden = inter_unit();
        forbidden[0] |= 0x80;
        assert!(validate_access_unit(VideoCodec::Av1, false, &forbidden).is_err());
        // OBU size larger than the buffer.
        let oversized = [(AV1_OBU_FRAME << 3) | 0x02, 50, INTER_HEADER];
        assert!(validate_access_unit(VideoCodec::Av1, false, &oversized).is_err());
        // Trailing byte that is not an OBU.
        let mut trailing = inter_unit();
        trailing.push(0x80);
        assert!(validate_access_unit(VideoCodec::Av1, false, &trailing).is_err());
    }

    #[test]
    fn av1_rejects_two_frames_hidden_frames_and_show_existing() {
        let two = concat(&[inter_unit(), inter_unit()]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &two).is_err());
        let hidden = obu(AV1_OBU_FRAME, &[0b0010_0000, 1, 2]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &hidden).is_err());
        let show_existing = obu(AV1_OBU_FRAME, &[0b1000_0000, 1, 2]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &show_existing).is_err());
        let intra_only = obu(AV1_OBU_FRAME, &[0b0101_0000, 1, 2]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &intra_only).is_err());
    }

    #[test]
    fn av1_rejects_misplaced_obus() {
        // Sequence header after the frame; temporal delimiter not first; orphan tile group.
        let late_sequence = concat(&[
            padded_frame_header(KEY_HEADER, 2),
            obu(AV1_OBU_TILE_GROUP, &[1; 8]),
            obu(AV1_OBU_SEQUENCE_HEADER, &[1, 2]),
        ]);
        assert!(validate_access_unit(VideoCodec::Av1, true, &late_sequence).is_err());
        let late_delimiter = concat(&[
            obu(AV1_OBU_SEQUENCE_HEADER, &[1, 2]),
            obu(AV1_OBU_TEMPORAL_DELIMITER, &[]),
            obu(AV1_OBU_FRAME, &[KEY_HEADER, 1]),
        ]);
        assert!(validate_access_unit(VideoCodec::Av1, true, &late_delimiter).is_err());
        assert!(
            validate_access_unit(VideoCodec::Av1, false, &obu(AV1_OBU_TILE_GROUP, &[1; 8]))
                .is_err()
        );
        // A tile group after a self-contained OBU_FRAME.
        let frame_then_tiles = concat(&[
            obu(AV1_OBU_FRAME, &[INTER_HEADER, 1]),
            obu(AV1_OBU_TILE_GROUP, &[1; 8]),
        ]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &frame_then_tiles).is_err());
        // Reserved OBU type.
        let reserved = obu(9, &[1]);
        assert!(validate_access_unit(VideoCodec::Av1, false, &reserved).is_err());
    }

    #[test]
    fn av1_is_not_accepted_as_annex_b_and_annex_b_is_not_accepted_as_av1() {
        let avc_key: &[u8] = &[
            0, 0, 0, 1, 9, 0xf0, // AUD
            0, 0, 0, 1, 0x67, 1, // SPS
            0, 0, 0, 1, 0x68, 1, // PPS
            0, 0, 0, 1, 0x65, 1, // IDR
        ];
        assert_eq!(validate_access_unit(VideoCodec::Avc, true, avc_key), Ok(()));
        assert!(validate_access_unit(VideoCodec::Av1, true, avc_key).is_err());
        assert!(validate_access_unit(VideoCodec::Avc, true, &key_unit()).is_err());
        assert!(validate_access_unit(VideoCodec::Hevc, true, &key_unit()).is_err());
    }

    #[test]
    fn avc_matches_the_previous_server_and_headset_masks() {
        let idr: &[u8] = &[
            0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x68, 1, 0, 0, 0, 1, 0x65, 1,
        ];
        let p: &[u8] = &[0, 0, 0, 1, 9, 0xf0, 0, 0, 0, 1, 0x41, 1];
        assert_eq!(validate_access_unit(VideoCodec::Avc, true, idr), Ok(()));
        assert_eq!(validate_access_unit(VideoCodec::Avc, false, p), Ok(()));
        assert!(validate_access_unit(VideoCodec::Avc, false, idr).is_err());
        assert!(validate_access_unit(VideoCodec::Avc, true, p).is_err());
        // Two access units in one buffer.
        let two = [idr, p].concat();
        assert!(validate_access_unit(VideoCodec::Avc, true, &two).is_err());
    }

    #[test]
    fn hevc_matches_the_previous_server_and_headset_masks() {
        let idr: &[u8] = &[
            0, 0, 0, 1, 0x46, 0x01, 0x50, // AUD
            0, 0, 0, 1, 0x40, 0x01, 0x0c, // VPS
            0, 0, 0, 1, 0x42, 0x01, 0x01, // SPS
            0, 0, 0, 1, 0x44, 0x01, 0xc0, // PPS
            0, 0, 0, 1, 0x26, 0x01, 0xaf, // IDR_W_RADL
        ];
        let p: &[u8] = &[
            0, 0, 0, 1, 0x46, 0x01, 0x50, // AUD
            0, 0, 0, 1, 0x02, 0x01, 0xd0, // TRAIL_R
        ];
        assert_eq!(validate_access_unit(VideoCodec::Hevc, true, idr), Ok(()));
        assert_eq!(validate_access_unit(VideoCodec::Hevc, false, p), Ok(()));
        assert!(validate_access_unit(VideoCodec::Hevc, false, idr).is_err());
        assert!(validate_access_unit(VideoCodec::Hevc, true, p).is_err());
    }
}
