//! Payload codec of RFC-0007 §2.1: the decoded layout plus `encoding = 1`
//! (horizontal delta + zero-run). The chunk header itself belongs to
//! `snail-protocol`; this module only turns a [`MotionField`] into the
//! concatenated payload bytes and back, alone, with its depth (§2.3), or with
//! depth and hands (§2.4).

use crate::depth::DepthField;
use crate::depth_wire::WireDepth;
use crate::field::{FieldShape, MotionField, MAX_CONFIDENCE};
use crate::hands::HandField;

/// Payload encoding byte.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Encoding {
    /// Decoded layout as is.
    Raw = 0,
    /// Horizontal delta over the vector section, then zero-run tokens.
    DeltaZeroRun = 1,
}

impl Encoding {
    /// Parses the wire byte.
    pub const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Raw),
            1 => Some(Self::DeltaZeroRun),
            _ => None,
        }
    }
}

/// Why a payload could not be decoded.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodecError {
    /// Raw payload or decoded result does not have exactly the decoded size.
    WrongSize,
    /// A literal token runs past the end of the input.
    TruncatedLiteral,
    /// Tokens produce more bytes than the shape allows.
    Overflow,
    /// Padding bits after the last confidence or head bit are not zero.
    NonZeroPadding,
    /// A depth level is above [`crate::WIRE_DEPTH_TOP`].
    DepthRange,
    /// A hand that cannot be, or a block of one that is not there.
    HandRange,
}

/// Encodes `field` as payload bytes.
pub fn encode_payload(field: &MotionField, encoding: Encoding) -> Vec<u8> {
    encode(field, None, None, encoding)
}

/// Encodes `field` followed by its depth, which must have been rounded for the
/// same shape.
pub fn encode_with_depth(field: &MotionField, depth: &WireDepth, encoding: Encoding) -> Vec<u8> {
    encode(field, Some(depth), None, encoding)
}

/// `hands` only go behind a depth.
fn encode(
    field: &MotionField,
    depth: Option<&WireDepth>,
    hands: Option<&HandField>,
    encoding: Encoding,
) -> Vec<u8> {
    let mut decoded = layout(field);
    if encoding == Encoding::DeltaZeroRun {
        delta_forward(field.shape(), &mut decoded);
    }
    if let Some(depth) = depth {
        depth.write(&mut decoded);
        if let Some(hands) = hands {
            hands.write(&mut decoded);
            if hands.has_panels() {
                hands.write_panels(&mut decoded);
            }
        }
    }
    match encoding {
        Encoding::Raw => decoded,
        Encoding::DeltaZeroRun => zero_run_encode(&decoded),
    }
}

/// Decodes payload bytes for a known `shape` (taken from the chunk header).
pub fn decode_payload(
    shape: FieldShape,
    encoding: Encoding,
    payload: &[u8],
) -> Result<MotionField, CodecError> {
    motion(
        shape,
        encoding,
        expand(encoding, payload, shape.decoded_len())?,
    )
}

/// Decodes the payload of a field that carries depth.
pub fn decode_with_depth(
    shape: FieldShape,
    encoding: Encoding,
    payload: &[u8],
) -> Result<(MotionField, WireDepth), CodecError> {
    let motion_len = shape.decoded_len();
    let total = motion_len + WireDepth::decoded_len(shape);
    let mut decoded = expand(encoding, payload, total)?;
    let depth = WireDepth::read(shape, &decoded[motion_len..])?;
    decoded.truncate(motion_len);
    Ok((motion(shape, encoding, decoded)?, depth))
}

/// Decodes the payload of a field that carries depth and hands, and `panels` too if the
/// header says so.
pub fn decode_with_hands(
    shape: FieldShape,
    encoding: Encoding,
    payload: &[u8],
    panels: bool,
) -> Result<(MotionField, WireDepth, HandField), CodecError> {
    let depth_at = shape.decoded_len();
    let hands_at = depth_at + WireDepth::decoded_len(shape);
    let panels_at = hands_at + HandField::decoded_len(shape);
    let total = panels_at
        + if panels {
            HandField::panels_len(shape)
        } else {
            0
        };
    let mut decoded = expand(encoding, payload, total)?;
    let depth = WireDepth::read(shape, &decoded[depth_at..hands_at])?;
    let mut hands = HandField::read(shape, &decoded[hands_at..panels_at])?;
    if panels {
        hands.read_panels(&decoded[panels_at..])?;
    }
    decoded.truncate(depth_at);
    Ok((motion(shape, encoding, decoded)?, depth, hands))
}

fn expand(encoding: Encoding, payload: &[u8], expected: usize) -> Result<Vec<u8>, CodecError> {
    match encoding {
        Encoding::Raw if payload.len() != expected => Err(CodecError::WrongSize),
        Encoding::Raw => Ok(payload.to_vec()),
        Encoding::DeltaZeroRun => zero_run_decode(payload, expected),
    }
}

/// Field from its section of the decoded payload, still with deltas if
/// `encoding` has them.
fn motion(
    shape: FieldShape,
    encoding: Encoding,
    mut decoded: Vec<u8>,
) -> Result<MotionField, CodecError> {
    if encoding == Encoding::DeltaZeroRun {
        delta_inverse(shape, &mut decoded);
    }
    let blocks = shape.blocks();
    let (vectors, packed) = decoded.split_at(2 * blocks);
    let vectors = vectors
        .as_chunks::<2>()
        .0
        .iter()
        .map(|v| v.map(|b| b as i8))
        .collect();
    let confidence = (0..blocks)
        .map(|i| (packed[i / 4] >> ((i % 4) * 2)) & MAX_CONFIDENCE)
        .collect();
    let used_bits = (blocks % 4) * 2;
    if used_bits != 0 && packed[packed.len() - 1] >> used_bits != 0 {
        return Err(CodecError::NonZeroPadding);
    }
    // `from_parts` cannot fail: lengths come from `shape` and values are masked.
    Ok(MotionField::from_parts(shape, vectors, confidence).expect("shape-derived field"))
}

/// Decoded layout: `B` (dx, dy) pairs, then confidence packed 4 per byte, low bits first.
fn layout(field: &MotionField) -> Vec<u8> {
    let shape = field.shape();
    let blocks = shape.blocks();
    let mut out = Vec::with_capacity(shape.decoded_len());
    for v in field.vectors() {
        out.push(v[0] as u8);
        out.push(v[1] as u8);
    }
    let mut packed = vec![0u8; blocks.div_ceil(4)];
    for (i, &c) in field.confidence().iter().enumerate() {
        packed[i / 4] |= (c & MAX_CONFIDENCE) << ((i % 4) * 2);
    }
    out.extend_from_slice(&packed);
    out
}

/// Replaces each vector component by its wrapping difference with the block
/// to its left (the first block of every row stays literal), and each packed
/// confidence byte by its wrapping difference with the previous one (the first
/// stays literal).
fn delta_forward(shape: FieldShape, bytes: &mut [u8]) {
    let w = usize::from(shape.grid_w());
    let rows = usize::from(shape.eyes()) * usize::from(shape.grid_h());
    let confidence_start = 2 * shape.blocks();
    for i in (confidence_start + 1..bytes.len()).rev() {
        bytes[i] = bytes[i].wrapping_sub(bytes[i - 1]);
    }
    for row in 0..rows {
        let base = row * w * 2;
        for bx in (1..w).rev() {
            for c in 0..2 {
                let i = base + bx * 2 + c;
                bytes[i] = bytes[i].wrapping_sub(bytes[i - 2]);
            }
        }
    }
}

fn delta_inverse(shape: FieldShape, bytes: &mut [u8]) {
    let w = usize::from(shape.grid_w());
    let rows = usize::from(shape.eyes()) * usize::from(shape.grid_h());
    let confidence_start = 2 * shape.blocks();
    for i in confidence_start + 1..bytes.len() {
        bytes[i] = bytes[i].wrapping_add(bytes[i - 1]);
    }
    for row in 0..rows {
        let base = row * w * 2;
        for bx in 1..w {
            for c in 0..2 {
                let i = base + bx * 2 + c;
                bytes[i] = bytes[i].wrapping_add(bytes[i - 2]);
            }
        }
    }
}

/// Token `0x00..=0x7F`: `t + 1` literal bytes follow. Token `0x80..=0xFF`:
/// `(t & 0x7F) + 1` zero bytes. Runs of two or more zeros become zero tokens;
/// a lone zero stays inside the literal run.
fn zero_run_encode(input: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(input.len() / 4 + 8);
    let mut literal_start: Option<usize> = None;
    let mut i = 0;
    let flush = |out: &mut Vec<u8>, start: usize, end: usize| {
        let mut s = start;
        while s < end {
            let n = (end - s).min(128);
            out.push((n - 1) as u8);
            out.extend_from_slice(&input[s..s + n]);
            s += n;
        }
    };
    while i < input.len() {
        let zeros = input[i..].iter().take_while(|&&b| b == 0).count();
        if zeros >= 2 {
            if let Some(start) = literal_start.take() {
                flush(&mut out, start, i);
            }
            let mut left = zeros;
            while left > 0 {
                let n = left.min(128);
                out.push(0x80 | (n - 1) as u8);
                left -= n;
            }
            i += zeros;
        } else {
            literal_start.get_or_insert(i);
            i += 1;
        }
    }
    if let Some(start) = literal_start {
        flush(&mut out, start, input.len());
    }
    out
}

fn zero_run_decode(input: &[u8], expected: usize) -> Result<Vec<u8>, CodecError> {
    let mut out = Vec::with_capacity(expected);
    let mut i = 0;
    while i < input.len() {
        let token = input[i];
        i += 1;
        if token & 0x80 != 0 {
            let n = usize::from(token & 0x7F) + 1;
            if out.len() + n > expected {
                return Err(CodecError::Overflow);
            }
            out.resize(out.len() + n, 0);
        } else {
            let n = usize::from(token) + 1;
            if i + n > input.len() {
                return Err(CodecError::TruncatedLiteral);
            }
            if out.len() + n > expected {
                return Err(CodecError::Overflow);
            }
            out.extend_from_slice(&input[i..i + n]);
            i += n;
        }
    }
    if out.len() != expected {
        return Err(CodecError::WrongSize);
    }
    Ok(out)
}

/// Bytes per field allowed by a bitrate budget at a given source interval.
pub fn budget_bytes_per_field(budget_kbps: u32, source_interval_ns: u32) -> usize {
    let bits = u64::from(budget_kbps) * 1_000 * u64::from(source_interval_ns) / 1_000_000_000;
    (bits / 8) as usize
}

/// Payload bytes of one chunk except the last (RFC-0007 §2.1).
pub const MOTION_CHUNK_BYTES: usize = 1_352;
/// Most chunks a sender may use for one field.
pub const MAX_MOTION_CHUNKS: usize = 48;
/// Largest compressed payload a sender may emit: 48 × 1 352 bytes.
pub const MAX_FIELD_PAYLOAD: usize = MOTION_CHUNK_BYTES * MAX_MOTION_CHUNKS;

/// A field ready for the wire.
#[derive(Clone, Debug, PartialEq)]
pub struct FittedField {
    /// The field that was encoded (coarser than the input if it was halved).
    pub field: MotionField,
    /// Its depth, if it carries any.
    pub depth: Option<WireDepth>,
    /// Its hands, if it carries any.
    pub hands: Option<HandField>,
    /// `encoding = 1` payload.
    pub payload: Vec<u8>,
    /// Times the grid was halved to fit (0 or 1 with 16-px blocks).
    pub coarsened: u8,
}

/// Largest budget [`field_budget_kbps`] gives, kbps.
pub const MAX_BUDGET_KBPS: u32 = 10_000;

/// Field budget for a video stream of `video_bps`: at least `floor_kbps`
/// (setting 16) and up to an eighth of the video. A fixed budget starves the
/// field exactly when the whole view moves.
pub fn field_budget_kbps(floor_kbps: u32, video_bps: u32) -> u32 {
    floor_kbps.max((video_bps / 8_000).min(MAX_BUDGET_KBPS))
}

/// RFC-0007 budget rule: `encoding = 1`; if the payload exceeds `budget`
/// bytes (or [`MAX_FIELD_PAYLOAD`]), halve the grid up to 32-px blocks. If it
/// still does not fit, give up precision a little at a time: a field that is
/// off by a pixel is far better than none, which switches SSW off just when
/// the view moves most. `None` only for budgets no field fits (tens of bytes).
///
/// `depth` (as estimated, same grid as `field`) travels in the same payload and
/// counts against the same budget. It is never dropped to make room: the
/// vectors are only what it leaves unexplained. `hands` (same grid) go with it.
pub fn fit_to_budget(
    field: &MotionField,
    depth: Option<&DepthField>,
    hands: Option<&HandField>,
    budget: usize,
) -> Option<FittedField> {
    let budget = budget.min(MAX_FIELD_PAYLOAD);
    let fits = |field: MotionField, depth: Option<WireDepth>, coarsened| {
        let hands = hands
            .filter(|_| depth.is_some())
            .map(|h| h.on(field.shape()));
        let payload = encode(
            &field,
            depth.as_ref(),
            hands.as_ref(),
            Encoding::DeltaZeroRun,
        );
        if payload.is_empty() || payload.len() > budget {
            return Err(field);
        }
        Ok(FittedField {
            field,
            depth,
            hands,
            payload,
            coarsened,
        })
    };
    let wire = |shape| depth.map(|d| WireDepth::new(d, shape));
    let mut current = field.clone();
    let mut coarsened = 0;
    loop {
        let depth = wire(current.shape());
        match fits(current, depth, coarsened) {
            Ok(fitted) => return Some(fitted),
            Err(field) => current = field,
        }
        let Some(coarser) = current.coarsen() else {
            break;
        };
        current = coarser;
        coarsened += 1;
    }
    let depth = wire(current.shape());
    (0..8u8).find_map(|step| {
        // Depth gives way last, once the vectors are off by several pixels.
        let depth = depth
            .clone()
            .map(|d| d.rounded(1 << step.saturating_sub(3)));
        fits(simplified(&current, 1 << step), depth, coarsened).ok()
    })
}

/// `field` with every vector held along its row while it stays within
/// `tolerance` wire units of the last one sent: runs that compress to nothing.
/// Large tolerances also flatten the confidence.
fn simplified(field: &MotionField, tolerance: u8) -> MotionField {
    let shape = field.shape();
    let gw = usize::from(shape.grid_w());
    let mut vectors = field.vectors().to_vec();
    let mut confidence = field.confidence().to_vec();
    for (row, conf) in vectors.chunks_mut(gw).zip(confidence.chunks_mut(gw)) {
        let mut held = [0i8; 2];
        for (v, c) in row.iter_mut().zip(conf.iter_mut()) {
            // Without confidence the vector is not used: any value will do.
            let near = v.iter().zip(held).all(|(a, b)| a.abs_diff(b) <= tolerance);
            if *c == 0 || near {
                *v = held;
            } else {
                held = *v;
            }
            if tolerance >= 8 {
                *c = (*c).min(1);
            }
        }
    }
    MotionField::from_parts(shape, vectors, confidence).expect("same shape")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::field::FieldShape;

    struct XorShift(u64);
    impl XorShift {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }
    }

    fn random_field(shape: FieldShape, rng: &mut XorShift, sparsity: u64) -> MotionField {
        let mut field = MotionField::zeroed(shape);
        for eye in 0..usize::from(shape.eyes()) {
            for by in 0..usize::from(shape.grid_h()) {
                for bx in 0..usize::from(shape.grid_w()) {
                    if rng.next().is_multiple_of(sparsity) {
                        let r = rng.next();
                        field.set(eye, bx, by, [r as i8, (r >> 8) as i8], (r >> 16) as u8 & 3);
                    }
                }
            }
        }
        field
    }

    #[test]
    fn raw_layout_is_bit_exact() {
        let shape = FieldShape::new(1, 5, 1, 16, 2).unwrap();
        let field = MotionField::from_parts(
            shape,
            vec![[1, -1], [0, 0], [-128, 127], [2, 3], [0, 5]],
            vec![3, 0, 1, 2, 1],
        )
        .unwrap();
        let raw = encode_payload(&field, Encoding::Raw);
        assert_eq!(
            raw,
            vec![
                1,
                0xFF,
                0,
                0,
                0x80,
                0x7F,
                2,
                3,
                0,
                5,
                0b1001_0011,
                0b0000_0001
            ]
        );
        assert_eq!(decode_payload(shape, Encoding::Raw, &raw).unwrap(), field);
        let delta = encode_payload(&field, Encoding::DeltaZeroRun);
        // Vector deltas: (1,-1) (-1,1) (-128,127) (130→-126,-124) (-2,2);
        // confidence bytes 0x93, 0x01-0x93 = 0x6E.
        assert_eq!(
            delta,
            vec![11, 1, 0xFF, 0xFF, 1, 0x80, 0x7F, 0x82, 0x84, 0xFE, 2, 0x93, 0x6E]
        );
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &delta).unwrap(),
            field
        );
    }

    #[test]
    fn random_fields_roundtrip_in_both_encodings() {
        let mut rng = XorShift(0x5EED_1234_ABCD_0001);
        for (eyes, w, h) in [
            (2, 80, 90),
            (2, 115, 120),
            (1, 1, 1),
            (2, 3, 7),
            (1, 160, 100),
        ] {
            let shape = FieldShape::new(eyes, w, h, 16, 2).unwrap();
            for sparsity in [1, 3, 50] {
                let field = random_field(shape, &mut rng, sparsity);
                for encoding in [Encoding::Raw, Encoding::DeltaZeroRun] {
                    let bytes = encode_payload(&field, encoding);
                    assert_eq!(decode_payload(shape, encoding, &bytes).unwrap(), field);
                }
            }
        }
    }

    #[test]
    fn static_and_uniform_scenes_compress_to_a_few_bytes() {
        let shape = FieldShape::covering(2, 1280, 1440, 16, 2).unwrap();
        let zero = MotionField::zeroed(shape);
        let bytes = encode_payload(&zero, Encoding::DeltaZeroRun);
        assert!(bytes.len() <= 260, "{}", bytes.len());
        let mut pan = MotionField::zeroed(shape);
        for eye in 0..2 {
            for by in 0..90 {
                for bx in 0..80 {
                    pan.set(eye, bx, by, [-12, 3], 3);
                }
            }
        }
        let bytes = encode_payload(&pan, Encoding::DeltaZeroRun);
        // 180 rows × (literal pair + zero tokens) plus a few confidence tokens.
        assert!(bytes.len() <= 1_000, "{}", bytes.len());
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &bytes).unwrap(),
            pan
        );
    }

    #[test]
    fn malformed_payloads_are_rejected() {
        let shape = FieldShape::new(1, 2, 1, 16, 2).unwrap(); // 4 + 1 bytes
        assert_eq!(
            decode_payload(shape, Encoding::Raw, &[0; 4]),
            Err(CodecError::WrongSize)
        );
        assert_eq!(
            decode_payload(shape, Encoding::Raw, &[0; 6]),
            Err(CodecError::WrongSize)
        );
        assert_eq!(
            decode_payload(shape, Encoding::Raw, &[0, 0, 0, 0, 0b0001_0000]),
            Err(CodecError::NonZeroPadding)
        );
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &[0x05, 1, 2]),
            Err(CodecError::TruncatedLiteral)
        );
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &[0x85]),
            Err(CodecError::Overflow)
        );
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &[0x82]),
            Err(CodecError::WrongSize)
        );
        assert_eq!(
            decode_payload(shape, Encoding::DeltaZeroRun, &[]),
            Err(CodecError::WrongSize)
        );
        assert!(decode_payload(shape, Encoding::DeltaZeroRun, &[0x84]).is_ok());
        assert_eq!(Encoding::from_wire(2), None);
    }

    #[test]
    fn budget_matches_rfc_example() {
        // 2 000 kbps at 36 Hz real frames ≈ 6.9 KB per field.
        assert_eq!(budget_bytes_per_field(2_000, 27_777_778), 6_944);
        assert_eq!(budget_bytes_per_field(0, 27_777_778), 0);
    }

    #[test]
    fn the_budget_grows_with_the_video_from_a_floor() {
        assert_eq!(field_budget_kbps(2_000, 0), 2_000);
        assert_eq!(field_budget_kbps(2_000, 10_000_000), 2_000);
        assert_eq!(field_budget_kbps(2_000, 64_000_000), 8_000);
        assert_eq!(field_budget_kbps(2_000, 240_000_000), MAX_BUDGET_KBPS);
    }

    /// Walking with the stick: every block moves and nothing repeats. The
    /// field used to be dropped here, which switched SSW off.
    #[test]
    fn a_busy_field_loses_precision_instead_of_being_dropped() {
        let shape = FieldShape::new(2, 80, 90, 16, 2).unwrap();
        let mut rng = XorShift(9);
        let mut field = MotionField::zeroed(shape);
        for eye in 0..2 {
            for by in 0..90 {
                for bx in 0..80 {
                    let v = [bx, by].map(|b| b as i8 - 40 + (rng.next() % 3) as i8);
                    field.set(eye, bx, by, v, 1 + (rng.next() % 3) as u8);
                }
            }
        }
        let error = |budget: usize| {
            let fitted = fit_to_budget(&field, None, None, budget).unwrap();
            assert!(fitted.payload.len() <= budget);
            assert_eq!(fitted.field.shape().block_px(), 32);
            let (coarse, sent) = (field.coarsen().unwrap(), fitted.field);
            coarse
                .vectors()
                .iter()
                .zip(sent.vectors())
                .flat_map(|(a, b)| [a[0].abs_diff(b[0]), a[1].abs_diff(b[1])])
                .max()
                .unwrap()
        };
        assert_eq!(error(16_000), 0);
        // The default floor at half rate, then the smallest setting at 72 Hz.
        assert!(error(6_944) <= 4, "two pixels at most");
        assert!(error(434) <= 64);
    }

    #[test]
    fn budget_rule_coarsens_then_gives_up() {
        let shape = FieldShape::new(2, 40, 30, 16, 2).unwrap();
        let mut rng = XorShift(7);
        let mut field = MotionField::zeroed(shape);
        for eye in 0..2 {
            for by in 0..30 {
                for bx in 0..40 {
                    let v = [(rng.next() % 64) as i8 - 32, (rng.next() % 64) as i8 - 32];
                    field.set(eye, bx, by, v, 3);
                }
            }
        }
        let full = encode_payload(&field, Encoding::DeltaZeroRun).len();
        let fitted = fit_to_budget(&field, None, None, full).unwrap();
        assert_eq!((fitted.coarsened, fitted.payload.len()), (0, full));
        let fitted = fit_to_budget(&field, None, None, full - 1).unwrap();
        assert_eq!(fitted.coarsened, 1);
        assert_eq!(fitted.field.shape().block_px(), 32);
        assert_eq!(
            decode_payload(
                fitted.field.shape(),
                Encoding::DeltaZeroRun,
                &fitted.payload
            )
            .unwrap(),
            fitted.field
        );
        assert!(fit_to_budget(&field, None, None, 10).is_none());
        assert_eq!(MAX_FIELD_PAYLOAD, 64_896);
    }
}
