//! Hands as they travel behind the depth (RFC-0007 §2.4): how each one goes on, and
//! which blocks are theirs.

use crate::codec::CodecError;
use crate::depth::DepthField;
use crate::depth_wire::WIRE_DEPTH_BLOCK_PX;
use crate::field::FieldShape;
use crate::hands::{HandField, HandMove};

/// `inverse`, `arm`, `shift`, `bend` and `grips`.
const MOVE_FLOATS: usize = 15;
/// Milliseconds the hands lag, then both hands.
const HEADER: usize = 1 + 2 * 4 * MOVE_FLOATS;
/// Largest value of each [`HandMove`] float: nothing real comes near.
const LIMITS: [f32; MOVE_FLOATS] = [
    20.0, 1.0, 1.0, 1.0, 2.0, 2_000.0, 2_000.0, 4.0, 4.0, 4.0, 4.0, 20_000.0, 20_000.0, 20_000.0,
    20_000.0,
];

fn floats(m: &HandMove) -> [f32; MOVE_FLOATS] {
    let [[lx, ly], [rx, ry]] = m.grips;
    let ([a, b, c, d], [sx, sy], [e, f, g, h]) = (m.arm, m.shift, m.bend);
    [m.inverse, a, b, c, d, sx, sy, e, f, g, h, lx, ly, rx, ry]
}

impl HandField {
    /// Bytes of the section before compression.
    pub fn decoded_len(shape: FieldShape) -> usize {
        HEADER + 2 * shape.blocks().div_ceil(8)
    }

    /// The same hands on another grid (the field may have been coarsened): a block
    /// goes with a hand when half of it does.
    pub(crate) fn on(&self, shape: FieldShape) -> Self {
        let ratio = usize::from(shape.block_px() / self.shape.block_px()).max(1);
        let finer = usize::from(self.shape.block_px() / shape.block_px()).max(1);
        let (gw, fw) = (
            usize::from(shape.grid_w()),
            usize::from(self.shape.grid_w()),
        );
        let fh = usize::from(self.shape.grid_h());
        let owner = |index: usize| {
            let (eye, i) = (
                index / shape.blocks_per_eye(),
                index % shape.blocks_per_eye(),
            );
            let (x, y) = (i % gw * ratio / finer, i / gw * ratio / finer);
            let mut count = [0usize; 3];
            for by in y..(y + ratio).min(fh) {
                for bx in x..(x + ratio).min(fw) {
                    count[usize::from(self.owner[self.shape.index(eye, bx, by)])] += 1;
                }
            }
            let hand = if count[1] >= count[2] { 1 } else { 2 };
            if count[hand] > 0 && 2 * count[hand] >= count.iter().sum() {
                hand as u8
            } else {
                0
            }
        };
        Self {
            shape,
            owner: (0..shape.blocks()).map(owner).collect(),
            moves: self.moves,
            lag_ms: self.lag_ms,
        }
    }

    /// Takes the hands out of a measured `depth`, whose blocks travel many to one:
    /// what is left is how far the rest is. The hands know their own.
    pub fn make_room(&self, depth: &mut DepthField) {
        let shape = self.shape;
        if depth.shape() != shape {
            return;
        }
        let side = usize::from(WIRE_DEPTH_BLOCK_PX / shape.block_px());
        let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
        for eye in 0..usize::from(shape.eyes()) {
            for i in 0..gw.div_ceil(side) * gh.div_ceil(side) {
                let (x, y) = (i % gw.div_ceil(side) * side, i / gw.div_ceil(side) * side);
                let blocks = || {
                    (y..(y + side).min(gh))
                        .flat_map(move |by| (x..(x + side).min(gw)).map(move |bx| (bx, by)))
                        .map(|(bx, by)| shape.index(eye, bx, by))
                };
                let (mut sum, mut n) = (0.0, 0.0);
                for index in blocks().filter(|&i| self.owner[i] == 0) {
                    sum += depth.inverse()[index];
                    n += 1.0;
                }
                for index in blocks().filter(|&i| self.owner[i] > 0) {
                    let hand = self.moves[usize::from(self.owner[index]) - 1];
                    let own = hand.map_or(0.0, |hand| hand.inverse);
                    depth.put(index, if n > 0.0 { sum / n } else { own });
                }
            }
        }
    }

    /// Appends the section: lag, both hands (zeros for a missing one), which blocks
    /// are a hand's and which of those the right one's, low bits first.
    pub(crate) fn write(&self, out: &mut Vec<u8>) {
        out.push(self.lag_ms.round().clamp(0.0, 255.0) as u8);
        for hand in &self.moves {
            let values = hand.as_ref().map_or([0.0; MOVE_FLOATS], floats);
            out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        }
        for wanted in [|o: u8| o > 0, |o: u8| o == 2] {
            let start = out.len();
            out.resize(start + self.owner.len().div_ceil(8), 0);
            for (i, _) in self.owner.iter().enumerate().filter(|(_, &o)| wanted(o)) {
                out[start + i / 8] |= 1 << (i % 8);
            }
        }
    }

    /// Reads what [`Self::write`] appended; `bytes` is exactly the section.
    pub(crate) fn read(shape: FieldShape, bytes: &[u8]) -> Result<Self, CodecError> {
        if bytes.len() != Self::decoded_len(shape) {
            return Err(CodecError::WrongSize);
        }
        let (header, blocks) = bytes.split_at(HEADER);
        let mut moves = [None; 2];
        let (values, _) = header[1..].as_chunks::<4>();
        for (hand, values) in moves.iter_mut().zip(values.chunks(MOVE_FLOATS)) {
            let v: [f32; MOVE_FLOATS] = std::array::from_fn(|i| f32::from_le_bytes(values[i]));
            if v == [0.0; MOVE_FLOATS] {
                continue;
            }
            let sane = |(v, limit): (&f32, f32)| v.abs() <= limit;
            if v[0] <= 0.0 || !v.iter().zip(LIMITS).all(sane) {
                return Err(CodecError::HandRange);
            }
            *hand = Some(HandMove {
                inverse: v[0],
                arm: [v[1], v[2], v[3], v[4]],
                shift: [v[5], v[6]],
                bend: [v[7], v[8], v[9], v[10]],
                grips: [[v[11], v[12]], [v[13], v[14]]],
            });
        }
        let n = shape.blocks();
        let (any, right) = blocks.split_at(n.div_ceil(8));
        for bits in [any, right] {
            if !n.is_multiple_of(8) && bits[bits.len() - 1] >> (n % 8) != 0 {
                return Err(CodecError::NonZeroPadding);
            }
        }
        let owner = (0..n)
            .map(|i| {
                let bit = |bits: &[u8]| bits[i / 8] >> (i % 8) & 1;
                let hand = match (bit(any), bit(right)) {
                    (0, 0) => return Ok(0),
                    (0, _) => return Err(CodecError::HandRange),
                    (_, right) => right,
                };
                // A block of a hand that is not there.
                moves[usize::from(hand)].ok_or(CodecError::HandRange)?;
                Ok(hand + 1)
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            shape,
            owner,
            moves,
            lag_ms: f32::from(header[0]),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{decode_with_depth, decode_with_hands, fit_to_budget, Encoding};
    use crate::field::MotionField;

    const GOING: HandMove = HandMove {
        inverse: 2.5,
        arm: [0.01, -0.07, 0.0, 0.2],
        shift: [-4.0, 1.5],
        bend: [0.1, 0.0, -0.01, 0.0],
        grips: [[700.5, 800.0], [610.0, 801.0]],
    };

    /// A hand of 6 × 6 blocks from `(4, 5)` in both eyes.
    fn hands(shape: FieldShape, hand: u8) -> HandField {
        let gw = usize::from(shape.grid_w());
        let mut moves = [None; 2];
        moves[usize::from(hand) - 1] = Some(GOING);
        let owner = (0..shape.blocks())
            .map(|i| {
                let i = i % shape.blocks_per_eye();
                let inside = (4..10).contains(&(i % gw)) && (5..11).contains(&(i / gw));
                if inside {
                    hand
                } else {
                    0
                }
            })
            .collect();
        HandField {
            shape,
            owner,
            moves,
            lag_ms: 14.0,
        }
    }

    #[test]
    fn hands_travel_behind_the_depth() {
        let shape = FieldShape::new(2, 100, 112, 16, 2).unwrap();
        let field = MotionField::zeroed(shape);
        let depth = DepthField::from_parts(shape, vec![0.5; shape.blocks()]).unwrap();
        for hand in [1, 2] {
            let hands = hands(shape, hand);
            let alone = fit_to_budget(&field, Some(&depth), None, 100_000).unwrap();
            let sent = fit_to_budget(&field, Some(&depth), Some(&hands), 100_000).unwrap();
            assert!(sent.payload.len() < alone.payload.len() + 200);
            let encoding = Encoding::DeltaZeroRun;
            let (got, far, read) = decode_with_hands(shape, encoding, &sent.payload).unwrap();
            assert_eq!((&got, Some(&far)), (&field, sent.depth.as_ref()));
            assert_eq!(read, hands);
            assert!(decode_with_depth(shape, encoding, &sent.payload).is_err());
            assert!(decode_with_hands(shape, encoding, &alone.payload).is_err());
        }
    }

    #[test]
    fn a_coarser_grid_takes_the_hands_along() {
        let shape = FieldShape::new(2, 41, 30, 16, 2).unwrap();
        let coarse = FieldShape::new(2, 21, 15, 32, 2).unwrap();
        let hands = hands(shape, 2);
        assert_eq!(hands.on(shape), hands);
        let owner = hands.on(coarse).owner;
        // 6 × 6 from (4, 5): whole blocks from (2, 3) and half ones above and below.
        let rows: Vec<usize> = (0..15)
            .map(|y| (0..21).filter(|x| owner[y * 21 + x] == 2).count())
            .collect();
        assert_eq!(rows[..7], [0, 0, 3, 3, 3, 3, 0]);
    }

    #[test]
    fn what_is_around_a_hand_keeps_its_depth() {
        let shape = FieldShape::new(2, 20, 20, 16, 2).unwrap();
        let hands = hands(shape, 1);
        let mut depth = DepthField::from_parts(
            shape,
            hands
                .owner
                .iter()
                .map(|&o| if o > 0 { 3.0 } else { 0.5 })
                .collect(),
        )
        .unwrap();
        hands.make_room(&mut depth);
        // The row of 32 px blocks that is half hand and half wall is wall.
        assert_eq!(depth.inverse()[5 * 20 + 6], 0.5);
        assert_eq!(depth.inverse()[7 * 20 + 6], GOING.inverse);
        assert_eq!(depth.inverse()[0], 0.5);
    }

    #[test]
    fn malformed_hands_are_rejected() {
        let shape = FieldShape::new(2, 13, 13, 16, 2).unwrap();
        let mut good = Vec::new();
        hands(shape, 1).write(&mut good);
        assert!(HandField::read(shape, &good).is_ok());
        let with = |at: usize, bytes: &[u8]| {
            let mut bad = good.clone();
            bad[at..at + bytes.len()].copy_from_slice(bytes);
            HandField::read(shape, &bad)
        };
        let nan = f32::NAN.to_le_bytes();
        assert_eq!(with(1 + 5 * 4, &nan), Err(CodecError::HandRange));
        assert_eq!(with(1, &(-1f32).to_le_bytes()), Err(CodecError::HandRange));
        assert_eq!(with(1 + 4, &9f32.to_le_bytes()), Err(CodecError::HandRange));
        // The right hand's block, without a right hand.
        let right = HEADER + shape.blocks().div_ceil(8);
        assert_eq!(with(right + 8, &[0xFF]), Err(CodecError::HandRange));
        assert_eq!(
            with(good.len() - 1, &[0x80]),
            Err(CodecError::NonZeroPadding)
        );
        assert_eq!(
            HandField::read(shape, &good[1..]),
            Err(CodecError::WrongSize)
        );
    }
}
