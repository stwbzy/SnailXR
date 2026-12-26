//! Hands as they travel behind the depth (RFC-0007 §2.4): how each one goes on, and
//! which blocks are theirs.

use crate::codec::CodecError;
use crate::depth::DepthField;
use crate::depth_wire::WIRE_DEPTH_BLOCK_PX;
use crate::field::FieldShape;
use crate::hands::{HandField, HandMove, PanelMove, MOST_PANELS, PANELS};
use crate::panels::Map;

/// `inverse`, `arm`, `shift`, `bend` and `grips`.
const MOVE_FLOATS: usize = 15;
/// `own`, `plane`, `arm` and the hand that carries it.
const PANEL_FLOATS: usize = 18;
/// Milliseconds the hands lag, then both hands.
const HEADER: usize = 1 + 2 * 4 * MOVE_FLOATS;
/// All the panels.
const PANELS_HEADER: usize = 4 * MOST_PANELS * PANEL_FLOATS;
/// Bits of the panel of a block.
const PANEL_BITS: usize = 3;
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

fn panel_floats(p: &PanelMove) -> [f32; PANEL_FLOATS] {
    let mut out = [0.0; PANEL_FLOATS];
    out[..8].copy_from_slice(&p.own.h);
    out[8..10].copy_from_slice(&p.own.center);
    out[10..13].copy_from_slice(&p.plane);
    out[13..17].copy_from_slice(&p.arm);
    out[17] = f32::from(p.hand);
    out
}

/// A panel as [`panel_floats`] wrote it, if it can be one.
fn panel(v: [f32; PANEL_FLOATS]) -> Option<PanelMove> {
    let within = |v: &[f32], limit: f32| v.iter().all(|v| v.abs() <= limit);
    let sane = within(&v[..6], 4_000.0)
        && within(&v[6..8], 1.0)
        && within(&v[8..10], 20_000.0)
        && within(&v[10..13], 100.0)
        && within(&v[13..17], 2.0)
        && [0.0, 1.0, 2.0].contains(&v[17]);
    let part = |from: usize| std::array::from_fn(|i| v[from + i]);
    sane.then(|| PanelMove {
        own: Map {
            h: std::array::from_fn(|i| v[i]),
            center: [v[8], v[9]],
        },
        plane: [v[10], v[11], v[12]],
        arm: part(13),
        hand: v[17] as u8,
    })
}

impl PanelMove {
    /// Whether it can travel: nothing real comes near the limits.
    pub(crate) fn is_sane(&self) -> bool {
        panel(panel_floats(self)).is_some()
    }
}

impl HandField {
    /// Bytes of the section before compression.
    pub fn decoded_len(shape: FieldShape) -> usize {
        HEADER + 2 * shape.blocks().div_ceil(8)
    }

    /// Bytes of the section of the panels, which goes behind if there are any.
    pub fn panels_len(shape: FieldShape) -> usize {
        PANELS_HEADER + PANEL_BITS * shape.blocks().div_ceil(8)
    }

    /// Whether any panel moves.
    pub fn has_panels(&self) -> bool {
        self.panels.iter().any(Option::is_some)
    }

    /// The same hands on another grid (the field may have been coarsened): a block
    /// goes with a hand or a panel when half of it does.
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
            let mut count = [0usize; PANELS as usize + MOST_PANELS];
            for by in y..(y + ratio).min(fh) {
                for bx in x..(x + ratio).min(fw) {
                    count[usize::from(self.owner[self.shape.index(eye, bx, by)])] += 1;
                }
            }
            let most = (1..count.len()).max_by_key(|&o| (count[o], count.len() - o));
            let most = most.unwrap_or(1);
            if count[most] > 0 && 2 * count[most] >= count.iter().sum() {
                most as u8
            } else {
                0
            }
        };
        Self {
            shape,
            owner: (0..shape.blocks()).map(owner).collect(),
            moves: self.moves,
            panels: self.panels,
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
                    let own = depth.inverse()[index];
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
        self.write_bits(out, |o| o > 0 && o < PANELS);
        self.write_bits(out, |o| o == 2);
    }

    /// Appends the panels (zeros for a missing one), then the panel of every block plus
    /// one, a plane of bits after another from the lowest.
    pub(crate) fn write_panels(&self, out: &mut Vec<u8>) {
        for panel in &self.panels {
            let values = panel.as_ref().map_or([0.0; PANEL_FLOATS], panel_floats);
            out.extend(values.iter().flat_map(|v| v.to_le_bytes()));
        }
        for bit in 0..PANEL_BITS {
            self.write_bits(out, |o| o >= PANELS && (o - PANELS + 1) >> bit & 1 == 1);
        }
    }

    fn write_bits(&self, out: &mut Vec<u8>, wanted: impl Fn(u8) -> bool) {
        let start = out.len();
        out.resize(start + self.owner.len().div_ceil(8), 0);
        for (i, _) in self.owner.iter().enumerate().filter(|(_, &o)| wanted(o)) {
            out[start + i / 8] |= 1 << (i % 8);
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
        let bits = planes(shape, blocks)?;
        let owner = (0..shape.blocks())
            .map(|i| match (bits(0, i), bits(1, i)) {
                (false, false) => Ok(0),
                (true, right) if moves[usize::from(right)].is_some() => Ok(1 + u8::from(right)),
                _ => Err(CodecError::HandRange),
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            shape,
            owner,
            moves,
            panels: [None; MOST_PANELS],
            lag_ms: f32::from(header[0]),
        })
    }

    /// Reads what [`Self::write_panels`] appended; `bytes` is exactly the section.
    pub(crate) fn read_panels(&mut self, bytes: &[u8]) -> Result<(), CodecError> {
        if bytes.len() != Self::panels_len(self.shape) {
            return Err(CodecError::WrongSize);
        }
        let (header, blocks) = bytes.split_at(PANELS_HEADER);
        let (values, _) = header.as_chunks::<4>();
        for (out, values) in self.panels.iter_mut().zip(values.chunks(PANEL_FLOATS)) {
            let v: [f32; PANEL_FLOATS] = std::array::from_fn(|i| f32::from_le_bytes(values[i]));
            if v != [0.0; PANEL_FLOATS] {
                *out = Some(panel(v).ok_or(CodecError::HandRange)?);
            }
        }
        let bits = planes(self.shape, blocks)?;
        for (i, owner) in self.owner.iter_mut().enumerate() {
            let slot = (0..PANEL_BITS).map(|b| usize::from(bits(b, i)) << b).sum();
            let Some(slot) = usize::checked_sub(slot, 1) else {
                continue;
            };
            // One that is there, on a block that no hand has.
            if *owner != 0 || !self.panels.get(slot).is_some_and(Option::is_some) {
                return Err(CodecError::HandRange);
            }
            *owner = PANELS + slot as u8;
        }
        Ok(())
    }
}

/// Bit of a block in one of several planes, whose padding must be zero.
fn planes(
    shape: FieldShape,
    bytes: &[u8],
) -> Result<impl Fn(usize, usize) -> bool + '_, CodecError> {
    let n = shape.blocks();
    let len = n.div_ceil(8);
    let padded = |plane: &[u8]| !n.is_multiple_of(8) && plane[len - 1] >> (n % 8) != 0;
    if bytes.chunks(len).any(padded) {
        return Err(CodecError::NonZeroPadding);
    }
    Ok(move |plane: usize, i: usize| bytes[plane * len + i / 8] >> (i % 8) & 1 == 1)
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
            panels: [None; MOST_PANELS],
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
            let (got, far, read) =
                decode_with_hands(shape, encoding, &sent.payload, false).unwrap();
            assert_eq!((&got, Some(&far)), (&field, sent.depth.as_ref()));
            assert_eq!(read, hands);
            assert!(decode_with_depth(shape, encoding, &sent.payload).is_err());
            assert!(decode_with_hands(shape, encoding, &alone.payload, false).is_err());
        }
    }

    const BOARD: PanelMove = PanelMove {
        own: Map {
            h: [0.01, 0.0, 12.0, -0.02, 0.0, -300.5, 0.001, 0.0],
            center: [800.0, 700.0],
        },
        plane: [0.1, -0.2, -1.5],
        hand: 2,
        arm: [0.0; 4],
    };

    #[test]
    fn panels_travel_behind_the_hands() {
        let shape = FieldShape::new(2, 101, 113, 16, 2).unwrap();
        let field = MotionField::zeroed(shape);
        let depth = DepthField::from_parts(shape, vec![0.5; shape.blocks()]).unwrap();
        let mut hands = hands(shape, 1);
        let alone = fit_to_budget(&field, Some(&depth), Some(&hands), 100_000).unwrap();
        for slot in [0, 3] {
            hands.panels[slot] = Some(BOARD);
            let first = shape.index(slot / 2, 40, 30 + slot);
            hands.owner[first..first + 20].fill(PANELS + slot as u8);
        }
        assert!(hands.has_panels());
        let sent = fit_to_budget(&field, Some(&depth), Some(&hands), 100_000).unwrap();
        assert!(sent.payload.len() < alone.payload.len() + 400);
        let encoding = Encoding::DeltaZeroRun;
        let (.., read) = decode_with_hands(shape, encoding, &sent.payload, true).unwrap();
        assert_eq!(read, hands);
        // Each says what it carries: neither can be taken for the other.
        assert!(decode_with_hands(shape, encoding, &sent.payload, false).is_err());
        assert!(decode_with_hands(shape, encoding, &alone.payload, true).is_err());
    }

    #[test]
    fn malformed_panels_are_rejected() {
        let shape = FieldShape::new(2, 13, 13, 16, 2).unwrap();
        let bare = hands(shape, 1);
        let mut hands = bare.clone();
        hands.panels[1] = Some(BOARD);
        hands.owner[0] = PANELS + 1;
        let mut good = Vec::new();
        hands.write_panels(&mut good);
        let read = |bytes: &[u8]| bare.clone().read_panels(bytes);
        assert_eq!(read(&good), Ok(()));
        assert_eq!(read(&good[1..]), Err(CodecError::WrongSize));
        let with = |at: usize, bytes: &[u8]| {
            let mut bad = good.clone();
            bad[at..at + bytes.len()].copy_from_slice(bytes);
            read(&bad)
        };
        let second = 4 * PANEL_FLOATS;
        let nan = f32::NAN.to_le_bytes();
        assert_eq!(with(second, &nan), Err(CodecError::HandRange));
        assert_eq!(
            with(second + 17 * 4, &3f32.to_le_bytes()),
            Err(CodecError::HandRange)
        );
        // A block of the first panel, which is not there, and one of a hand.
        assert_eq!(with(PANELS_HEADER, &[2]), Err(CodecError::HandRange));
        let plane = shape.blocks().div_ceil(8);
        let of_hand = 5 * 13 + 4;
        assert_eq!(
            with(PANELS_HEADER + plane + of_hand / 8, &[1 << (of_hand % 8)]),
            Err(CodecError::HandRange)
        );
        assert_eq!(
            with(good.len() - 1, &[0x80]),
            Err(CodecError::NonZeroPadding)
        );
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
        assert_eq!(depth.inverse()[7 * 20 + 6], 3.0);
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
