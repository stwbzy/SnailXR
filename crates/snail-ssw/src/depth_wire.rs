//! Depth as it travels beside the vectors (RFC-0007 §2.3): one 7-bit inverse
//! depth per 32-px block, however fine the vectors are, and one bit per vector
//! block for what goes with the head ([`crate::attach_to_head`]).
//!
//! Depth only feeds the parallax between two refreshes, a few pixels at most:
//! on real recordings neither the coarser grid nor the fewer bits change the
//! picture, and they take a quarter of the bytes.

use crate::codec::CodecError;
use crate::depth::DepthField;
use crate::field::FieldShape;

/// Largest inverse depth on the wire, 1/m; anything nearer saturates.
pub const WIRE_MAX_INVERSE: f32 = 4.0;
/// Level of [`WIRE_MAX_INVERSE`]; level 0 is infinitely far.
pub const WIRE_DEPTH_TOP: u8 = 127;
/// Side of a depth block in encoded pixels.
pub const WIRE_DEPTH_BLOCK_PX: u8 = 32;

/// Depth of a field as the headset receives it.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WireDepth {
    /// Grid of the vectors.
    shape: FieldShape,
    /// One level per depth block, eye-major then row-major.
    levels: Vec<u8>,
    /// One per vector block.
    attached: Vec<bool>,
}

/// Vector blocks per depth block side, and depth blocks per row and column.
fn grid(shape: FieldShape) -> (usize, usize, usize) {
    let finer = usize::from(WIRE_DEPTH_BLOCK_PX / shape.block_px());
    (
        finer,
        usize::from(shape.grid_w()).div_ceil(finer),
        usize::from(shape.grid_h()).div_ceil(finer),
    )
}

fn level_count(shape: FieldShape) -> usize {
    let (_, w, h) = grid(shape);
    usize::from(shape.eyes()) * w * h
}

impl WireDepth {
    /// `depth` rounded for a field of `shape`, whose blocks are as large as
    /// those of `depth` or a multiple (the field may have been coarsened).
    ///
    /// # Panics
    ///
    /// If `depth` does not cover `shape`.
    pub fn new(depth: &DepthField, shape: FieldShape) -> Self {
        let fine = depth.shape();
        let ratio = usize::from(shape.block_px() / fine.block_px());
        let covers = |n: u8, m: u8| ratio > 0 && usize::from(m).div_ceil(ratio) == usize::from(n);
        assert!(
            fine.eyes() == shape.eyes()
                && covers(shape.grid_w(), fine.grid_w())
                && covers(shape.grid_h(), fine.grid_h()),
            "depth grid {fine:?} for a field {shape:?}"
        );
        let (fw, fh) = (usize::from(fine.grid_w()), usize::from(fine.grid_h()));
        // Mean over the `side × side` fine blocks of coarse block `(x, y)`.
        let mean = |eye: usize, x: usize, y: usize, side: usize, value: &dyn Fn(usize) -> f32| {
            let (mut sum, mut n) = (0.0, 0.0);
            for by in y * side..((y + 1) * side).min(fh) {
                for bx in x * side..((x + 1) * side).min(fw) {
                    sum += value(fine.index(eye, bx, by));
                    n += 1.0;
                }
            }
            sum / n
        };
        let top = f32::from(WIRE_DEPTH_TOP);
        let (finer, w, h) = grid(shape);
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        let mut levels = Vec::with_capacity(level_count(shape));
        let mut attached = Vec::with_capacity(shape.blocks());
        for eye in 0..usize::from(shape.eyes()) {
            for i in 0..w * h {
                let inverse = mean(eye, i % w, i / w, finer * ratio, &|b| depth.inverse()[b]);
                levels.push((inverse / WIRE_MAX_INVERSE * top).round().min(top) as u8);
            }
            for i in 0..gw * gh {
                let share = mean(eye, i % gw, i / gw, ratio, &|b| {
                    f32::from(u8::from(depth.attached()[b]))
                });
                attached.push(share > 0.5);
            }
        }
        Self {
            shape,
            levels,
            attached,
        }
    }

    /// Bytes of the depth section before compression: one per depth block
    /// and `ceil(B / 8)` of head bits.
    pub fn decoded_len(shape: FieldShape) -> usize {
        level_count(shape) + shape.blocks().div_ceil(8)
    }

    /// Grid of the vectors it goes with.
    pub const fn shape(&self) -> FieldShape {
        self.shape
    }

    /// Level and head bit of every vector block, in [`FieldShape::index`] order.
    pub fn blocks(&self) -> impl Iterator<Item = (u8, bool)> + '_ {
        let (finer, w, h) = grid(self.shape);
        let gw = usize::from(self.shape.grid_w());
        let per_eye = self.shape.blocks_per_eye();
        self.attached.iter().enumerate().map(move |(i, &attached)| {
            let (eye, i) = (i / per_eye, i % per_eye);
            let level = self.levels[eye * w * h + i / gw / finer * w + i % gw / finer];
            (level, attached)
        })
    }

    /// Depth of every vector block, as [`crate::EyeMesh`] takes it.
    pub fn field(&self) -> DepthField {
        let inverse = self
            .blocks()
            .map(|(level, _)| f32::from(level) / f32::from(WIRE_DEPTH_TOP) * WIRE_MAX_INVERSE)
            .collect();
        DepthField::with_attached(self.shape, inverse, self.attached.clone())
    }

    /// Levels rounded to multiples of `step`, for budgets nothing fits.
    pub(crate) fn rounded(mut self, step: u8) -> Self {
        for level in &mut self.levels {
            *level = ((*level + step / 2) / step * step).min(WIRE_DEPTH_TOP);
        }
        self
    }

    /// Appends the section: every level minus its prediction from the blocks
    /// already sent, then the head bits, low bits first.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        let (_, w, h) = grid(self.shape);
        for eye in self.levels.chunks(w * h) {
            out.extend(
                eye.iter()
                    .enumerate()
                    .map(|(i, level)| level.wrapping_sub(predicted(eye, w, i))),
            );
        }
        let start = out.len();
        out.resize(start + self.attached.len().div_ceil(8), 0);
        for (i, _) in self.attached.iter().enumerate().filter(|(_, &a)| a) {
            out[start + i / 8] |= 1 << (i % 8);
        }
    }

    /// Reads what [`Self::write`] appended; `bytes` is exactly the section.
    pub(crate) fn read(shape: FieldShape, bytes: &[u8]) -> Result<Self, CodecError> {
        if bytes.len() != Self::decoded_len(shape) {
            return Err(CodecError::WrongSize);
        }
        let (_, w, h) = grid(shape);
        let (levels, bits) = bytes.split_at(level_count(shape));
        let mut levels = levels.to_vec();
        for eye in levels.chunks_mut(w * h) {
            for i in 0..eye.len() {
                eye[i] = eye[i].wrapping_add(predicted(eye, w, i));
                if eye[i] > WIRE_DEPTH_TOP {
                    return Err(CodecError::DepthRange);
                }
            }
        }
        let blocks = shape.blocks();
        if !blocks.is_multiple_of(8) && bits[bits.len() - 1] >> (blocks % 8) != 0 {
            return Err(CodecError::NonZeroPadding);
        }
        Ok(Self {
            shape,
            levels,
            attached: (0..blocks)
                .map(|i| bits[i / 8] >> (i % 8) & 1 != 0)
                .collect(),
        })
    }
}

/// Prediction of level `i` of one eye from the ones before it (median edge
/// detector): follows slanted planes and stops at depth edges.
fn predicted(eye: &[u8], w: usize, i: usize) -> u8 {
    let (x, y) = (i % w, i / w);
    match (x, y) {
        (0, 0) => 0,
        (_, 0) => eye[i - 1],
        (0, _) => eye[i - w],
        _ => {
            let (left, up, corner) = (eye[i - 1], eye[i - w], eye[i - w - 1]);
            let (low, high) = (left.min(up), left.max(up));
            // Between the two: `left + up - corner`, which cannot overflow.
            if corner >= high {
                low
            } else if corner <= low {
                high
            } else {
                low + (high - corner)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::Encoding;
    use crate::codec::{decode_with_depth, encode_payload, encode_with_depth, fit_to_budget};
    use crate::field::MotionField;

    /// A wall seen at an angle with something near in front that goes with
    /// the head.
    fn scene(shape: FieldShape) -> DepthField {
        let (gw, blocks) = (usize::from(shape.grid_w()), shape.blocks());
        let near = |i: usize| i % gw < gw / 4;
        DepthField::with_attached(
            shape,
            (0..blocks)
                .map(|i| {
                    if near(i) {
                        2.0
                    } else {
                        0.2 + (i % gw) as f32 * 0.01
                    }
                })
                .collect(),
            (0..blocks).map(near).collect(),
        )
    }

    #[test]
    fn the_section_is_bit_exact() {
        // 3 × 1 blocks of 16 px: two depth blocks, the second half covered.
        let shape = FieldShape::new(1, 3, 1, 16, 2).unwrap();
        let depth = DepthField::with_attached(shape, vec![1.0, 2.0, 0.5], vec![false, true, true]);
        let wire = WireDepth::new(&depth, shape);
        let mut bytes = Vec::new();
        wire.write(&mut bytes);
        // 1.5 and 0.5 of 4 over 127 levels, the second minus the first.
        assert_eq!(bytes, vec![48, 16u8.wrapping_sub(48), 0b110]);
        assert_eq!(WireDepth::decoded_len(shape), 3);
        assert_eq!(WireDepth::read(shape, &bytes), Ok(wire));
    }

    #[test]
    fn depth_round_trips_with_its_field() {
        for (w, h, block) in [
            (80, 90, 16),
            (100, 112, 16),
            (115, 120, 16),
            (41, 7, 32),
            (9, 5, 8),
        ] {
            let shape = FieldShape::new(2, w, h, block, 2).unwrap();
            let depth = scene(shape);
            let wire = WireDepth::new(&depth, shape);
            let mut field = MotionField::zeroed(shape);
            field.set(1, 3, 2, [-7, 9], 3);
            for encoding in [Encoding::Raw, Encoding::DeltaZeroRun] {
                let bytes = encode_with_depth(&field, &wire, encoding);
                let (got, read) = decode_with_depth(shape, encoding, &bytes).unwrap();
                assert_eq!((&got, &read), (&field, &wire));
            }
            let read = wire.field();
            assert_eq!(read.attached(), depth.attached());
            // Rounding again changes nothing: both ends hold the same depth.
            assert_eq!(WireDepth::new(&read, shape), wire);
        }
    }

    #[test]
    fn a_coarsened_field_takes_its_depth_along() {
        let shape = FieldShape::new(2, 81, 90, 16, 2).unwrap();
        let depth = scene(shape);
        let coarse = MotionField::zeroed(shape).coarsen().unwrap().shape();
        let (fine, coarse) = (
            WireDepth::new(&depth, shape),
            WireDepth::new(&depth, coarse),
        );
        assert_eq!(fine.levels, coarse.levels);
        assert_eq!(coarse.attached.len(), 2 * 41 * 45);
        assert!(coarse.attached[5] && !coarse.attached[20]);
    }

    #[test]
    fn depth_is_cheap_and_counts_against_the_budget() {
        let shape = FieldShape::covering(2, 1600, 1792, 16, 2).unwrap();
        let (field, depth) = (MotionField::zeroed(shape), scene(shape));
        let alone = encode_payload(&field, Encoding::DeltaZeroRun).len();
        let fitted = fit_to_budget(&field, Some(&depth), None, 100_000).unwrap();
        assert!(
            fitted.payload.len() < alone + 2_000,
            "{}",
            fitted.payload.len()
        );
        let full = fitted.payload.len();
        for budget in [full - 1, 1_000] {
            let less = fit_to_budget(&field, Some(&depth), None, budget).unwrap();
            assert!(less.payload.len() <= budget);
            assert!(less.depth.is_some(), "depth is never dropped");
        }
    }

    #[test]
    fn malformed_depth_is_rejected() {
        let shape = FieldShape::new(1, 3, 1, 16, 2).unwrap();
        assert_eq!(
            WireDepth::read(shape, &[128, 0, 0]),
            Err(CodecError::DepthRange)
        );
        assert_eq!(
            WireDepth::read(shape, &[0, 0, 0b1000]),
            Err(CodecError::NonZeroPadding)
        );
        // Motion alone is not a field with depth, nor the other way round.
        let field = MotionField::zeroed(shape);
        let wire = WireDepth::new(&scene(shape), shape);
        let motion = encode_payload(&field, Encoding::Raw);
        let both = encode_with_depth(&field, &wire, Encoding::Raw);
        assert!(decode_with_depth(shape, Encoding::Raw, &motion).is_err());
        assert!(crate::decode_payload(shape, Encoding::Raw, &both).is_err());
    }
}
