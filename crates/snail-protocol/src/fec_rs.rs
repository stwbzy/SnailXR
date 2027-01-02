//! Reed-Solomon parity for video shards (`v0.33`, `REED_SOLOMON_VIDEO_FEC`).
//!
//! With XOR parity a group survives one lost shard, so at 1 % loss a big frame
//! fails about one time in ten however much parity travels. Here any parity
//! shard of a block replaces any of its data shards.
//!
//! The shards of a frame are dealt to blocks in turns (`index % blocks`, data
//! and parity alike), so a burst is shared among them. Parity `row` of a block
//! is the sum of its data shards, each times [`coefficient`], in GF(2^8) with
//! the polynomial `0x11d`; a short last shard counts as padded with zeros. The
//! coefficients form a Cauchy matrix: every square part of it can be inverted.

/// Data shards a block aims for: more protects better and costs more.
const BLOCK_DATA_SHARDS: u16 = 64;
/// Shards of each kind that the coefficients can tell apart.
const MAX_BLOCK_SHARDS: u16 = 128;
/// `x^8` in the field.
const POLYNOMIAL: u8 = 0x1d;

/// Blocks of a frame, or `None` when its parity cannot be Reed-Solomon.
pub const fn blocks(data_shards: u16, parity_shards: u16) -> Option<u16> {
    if data_shards == 0 || parity_shards == 0 {
        return None;
    }
    let wanted = data_shards.div_ceil(BLOCK_DATA_SHARDS);
    let blocks = if wanted < parity_shards {
        wanted
    } else {
        parity_shards
    };
    if data_shards.div_ceil(blocks) > MAX_BLOCK_SHARDS
        || parity_shards.div_ceil(blocks) > MAX_BLOCK_SHARDS
    {
        return None;
    }
    Some(blocks)
}

/// Parity shards so that, at this loss, about one frame in ten thousand
/// cannot be repaired. Never fewer than `at_least`.
pub fn parity_count_for(data_shards: u16, loss_permille: u16, at_least: u16) -> u16 {
    if loss_permille == 0 || data_shards == 0 {
        return at_least;
    }
    let blocks = data_shards.div_ceil(BLOCK_DATA_SHARDS);
    let lost = f32::from(data_shards) / f32::from(blocks) * f32::from(loss_permille) / 1_000.0;
    let wanted = (lost + 3.7 * lost.sqrt() + 0.5).ceil() as u16 * blocks;
    // Small frames need a larger share, and it is still little data.
    let most = (data_shards * 3).div_ceil(10).max(3).min(data_shards);
    wanted
        .min(most)
        .min(crate::fec::MAX_PARITY_SHARDS_PER_FRAME)
        .max(at_least)
}

const fn double(value: u8) -> u8 {
    (value << 1) ^ (((value as i8) >> 7) as u8 & POLYNOMIAL)
}

const fn multiply(mut a: u8, mut b: u8) -> u8 {
    let mut product = 0;
    while b != 0 {
        if b & 1 != 0 {
            product ^= a;
        }
        a = double(a);
        b >>= 1;
    }
    product
}

const INVERSES: [u8; 256] = {
    let mut table = [0; 256];
    let mut value = 1;
    while value < 256 {
        // value^254 = value^-1.
        let (mut power, mut inverse, mut bit) = (value as u8, 1, 1);
        while bit < 8 {
            power = multiply(power, power);
            inverse = multiply(inverse, power);
            bit += 1;
        }
        table[value] = inverse;
        value += 1;
    }
    table
};

/// What data shard `column` of a block counts for in its parity `row`.
const fn coefficient(row: u16, column: u16) -> u8 {
    INVERSES[((MAX_BLOCK_SHARDS + row) ^ column) as usize]
}

const LANES: usize = 32;

/// Adds `src`, times a factor of its own, to each of several shards: number
/// `n` starts at `places.0 + n * places.1` in `dst`. The products of `src` are
/// worked out once for all of them, and the loops are written so that the
/// compiler turns them into vector instructions; time a change on the headset.
fn add_products(
    dst: &mut [u8],
    places: (usize, usize),
    src: &[u8],
    factors: impl Iterator<Item = u8>,
) {
    let mut masks = [[0_u8; 8]; MAX_BLOCK_SHARDS as usize];
    let mut count = 0;
    for (masks, factor) in masks.iter_mut().zip(factors) {
        *masks = std::array::from_fn(|bit| 0_u8.wrapping_sub(factor >> bit & 1));
        count += 1;
    }
    for (chunk, part) in src.chunks(LANES).enumerate() {
        let mut powers = [[0_u8; LANES]; 8];
        powers[0][..part.len()].copy_from_slice(part);
        for bit in 1..8 {
            let mut power = powers[bit - 1];
            for lane in &mut power {
                *lane = double(*lane);
            }
            powers[bit] = power;
        }
        for (n, masks) in masks[..count].iter().enumerate() {
            let mut sum = [0_u8; LANES];
            for (power, mask) in powers.iter().zip(masks) {
                for lane in 0..LANES {
                    sum[lane] ^= power[lane] & mask;
                }
            }
            let start = places.0 + n * places.1 + chunk * LANES;
            crate::fec::xor_into(&mut dst[start..start + part.len()], &sum);
        }
    }
}

fn add_row(dst: &mut [u8], src: &[u8], factor: u8) {
    for (dst, src) in dst.iter_mut().zip(src) {
        *dst ^= multiply(*src, factor);
    }
}

/// Adds data shard `index` to the parity shards of its frame, which lie one
/// after another in `parity` and start as zeros.
pub fn add_to_parity(
    parity: &mut [u8],
    shard_bytes: usize,
    (blocks, parity_shards): (u16, u16),
    index: u16,
    shard: &[u8],
) {
    let (block, column) = (index % blocks, index / blocks);
    let rows = (block..parity_shards).step_by(usize::from(blocks)).len() as u16;
    add_products(
        parity,
        (
            usize::from(block) * shard_bytes,
            usize::from(blocks) * shard_bytes,
        ),
        shard,
        (0..rows).map(|row| coefficient(row, column)),
    );
}

/// Repairs `block` of a frame. `data` holds its `data_shards` shards one after
/// another (the last may be short) and `parity` its parity; `has` and
/// `has_parity` tell which ones arrived. Returns the repaired shards, or
/// nothing while too many are missing.
pub fn repair_block(
    block: u16,
    (blocks, data_shards, parity_shards): (u16, u16, u16),
    shard_bytes: usize,
    data: &mut [u8],
    parity: &[u8],
    has: impl Fn(u16) -> bool,
    has_parity: impl Fn(u16) -> bool,
) -> Vec<u16> {
    let every = usize::from(blocks);
    let missing: Vec<u16> = (block..data_shards)
        .step_by(every)
        .filter(|&index| !has(index))
        .collect();
    let rows: Vec<u16> = (block..parity_shards)
        .step_by(every)
        .filter(|&index| has_parity(index))
        .take(missing.len())
        .collect();
    if missing.is_empty() || rows.len() < missing.len() {
        return Vec::new();
    }
    let count = missing.len();
    // What each parity shard says about the missing ones alone.
    let mut sums = vec![0_u8; count * shard_bytes];
    for (sum, &row) in sums.chunks_exact_mut(shard_bytes).zip(&rows) {
        let start = usize::from(row) * shard_bytes;
        sum.copy_from_slice(&parity[start..start + shard_bytes]);
    }
    for index in (block..data_shards).step_by(every).filter(|&i| has(i)) {
        let start = usize::from(index) * shard_bytes;
        let end = data.len().min(start + shard_bytes);
        add_products(
            &mut sums,
            (0, shard_bytes),
            &data[start..end],
            rows.iter()
                .map(|row| coefficient(row / blocks, index / blocks)),
        );
    }
    let Some(inverse) = invert(count, |row, column| {
        coefficient(rows[row] / blocks, missing[column] / blocks)
    }) else {
        return Vec::new();
    };
    let mut repaired = vec![0_u8; count * shard_bytes];
    for (from, sum) in sums.chunks_exact(shard_bytes).enumerate() {
        add_products(
            &mut repaired,
            (0, shard_bytes),
            sum,
            (0..count).map(|of| inverse[of * count + from]),
        );
    }
    for (shard, &index) in repaired.chunks_exact(shard_bytes).zip(&missing) {
        let start = usize::from(index) * shard_bytes;
        let end = data.len().min(start + shard_bytes);
        data[start..end].copy_from_slice(&shard[..end - start]);
    }
    missing
}

/// Gauss-Jordan over the field, row after row.
fn invert(size: usize, value: impl Fn(usize, usize) -> u8) -> Option<Vec<u8>> {
    let width = 2 * size;
    let mut rows = vec![0_u8; size * width];
    for row in 0..size {
        for column in 0..size {
            rows[row * width + column] = value(row, column);
        }
        rows[row * width + size + row] = 1;
    }
    for pivot in 0..size {
        let from = (pivot..size).find(|row| rows[row * width + pivot] != 0)?;
        for column in 0..width {
            rows.swap(pivot * width + column, from * width + column);
        }
        let scale = INVERSES[usize::from(rows[pivot * width + pivot])];
        for column in 0..width {
            rows[pivot * width + column] = multiply(rows[pivot * width + column], scale);
        }
        let line = rows[pivot * width..][..width].to_vec();
        for row in (0..size).filter(|&row| row != pivot) {
            let factor = rows[row * width + pivot];
            add_row(&mut rows[row * width..][..width], &line, factor);
        }
    }
    Some(
        (0..size)
            .flat_map(|row| rows[row * width + size..][..size].to_vec())
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(state: &mut u32) -> u32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        *state
    }

    struct Frame {
        data: Vec<u8>,
        parity: Vec<u8>,
        shape: (u16, u16, u16),
    }

    const BYTES: usize = 70;

    fn frame(data_shards: u16, parity_shards: u16, state: &mut u32) -> Frame {
        let blocks = blocks(data_shards, parity_shards).unwrap();
        // The last shard is short.
        let data: Vec<u8> = (0..usize::from(data_shards) * BYTES - 31)
            .map(|_| random(state) as u8)
            .collect();
        let mut parity = vec![0; usize::from(parity_shards) * BYTES];
        for (index, shard) in (0..).zip(data.chunks(BYTES)) {
            add_to_parity(&mut parity, BYTES, (blocks, parity_shards), index, shard);
        }
        Frame {
            data,
            parity,
            shape: (blocks, data_shards, parity_shards),
        }
    }

    /// Loses these shards (`K..K+P` is parity) and repairs every block.
    fn survives(frame: &Frame, lost: &[u16]) -> bool {
        let (blocks, data_shards, _) = frame.shape;
        let mut data = frame.data.clone();
        let mut parity = frame.parity.clone();
        for &index in lost {
            let (all, index) = match index.checked_sub(data_shards) {
                Some(parity_index) => (&mut parity, parity_index),
                None => (&mut data, index),
            };
            let start = usize::from(index) * BYTES;
            let end = all.len().min(start + BYTES);
            all[start..end].fill(0xa5);
        }
        for block in 0..blocks {
            repair_block(
                block,
                frame.shape,
                BYTES,
                &mut data,
                &parity,
                |index| !lost.contains(&index),
                |index| !lost.contains(&(data_shards + index)),
            );
        }
        data == frame.data
    }

    #[test]
    fn the_field_divides() {
        for value in 1..=255_u8 {
            assert_eq!(multiply(value, INVERSES[usize::from(value)]), 1);
        }
        for factor in 0..=255_u8 {
            let src: Vec<u8> = (0..=255).collect();
            let mut fast = vec![7; 256];
            add_products(&mut fast, (0, 0), &src, [factor].into_iter());
            let slow: Vec<u8> = src.iter().map(|&s| 7 ^ multiply(s, factor)).collect();
            assert_eq!(fast, slow);
        }
    }

    #[test]
    fn any_shards_can_be_lost_up_to_the_parity() {
        let mut state = 0x2545_f491;
        // Every way of losing three of ten.
        let small = frame(7, 3, &mut state);
        for a in 0..10 {
            for b in 0..10 {
                for c in 0..10 {
                    assert!(survives(&small, &[a, b, c]), "{a} {b} {c}");
                }
            }
        }
        assert!(!survives(&small, &[0, 1, 2, 3]));
        // Random ones in the largest blocks and in frames of many blocks.
        for (data_shards, parity_shards) in [(1, 1), (64, 20), (128, 1), (64, 64), (300, 45)] {
            let frame = frame(data_shards, parity_shards, &mut state);
            let blocks = frame.shape.0;
            for _ in 0..40 {
                let mut lost = Vec::new();
                for block in 0..blocks {
                    let of_block = |last: u16| (block..last).step_by(usize::from(blocks));
                    let room = of_block(parity_shards).count();
                    let mut all: Vec<u16> = of_block(data_shards)
                        .chain(of_block(parity_shards).map(|index| data_shards + index))
                        .collect();
                    for _ in 0..room {
                        lost.push(all.swap_remove(random(&mut state) as usize % all.len()));
                    }
                }
                assert!(survives(&frame, &lost), "{data_shards}+{parity_shards}");
            }
        }
    }

    #[test]
    fn a_burst_is_shared_among_the_blocks() {
        let frame = frame(300, 45, &mut 99);
        for start in (0..255).step_by(7) {
            let burst: Vec<u16> = (start..start + 45).collect();
            assert!(survives(&frame, &burst), "{start}");
        }
    }

    #[test]
    fn parity_follows_the_loss_within_bounds() {
        assert_eq!(parity_count_for(130, 0, 7), 7);
        assert_eq!(parity_count_for(20, 10, 1), 3);
        assert!((12..=16).contains(&parity_count_for(130, 10, 7)));
        assert!(parity_count_for(130, 50, 7) <= 39);
        for data_shards in 1..=3_000 {
            for loss in [0, 1, 10, 50, 1_000] {
                let floor = crate::fec::parity_count_for(data_shards, 50);
                let parity = parity_count_for(data_shards, loss, floor);
                assert!(parity <= data_shards.min(256), "{data_shards} {loss}");
                assert!(blocks(data_shards, parity).is_some(), "{data_shards}");
            }
        }
        assert_eq!(blocks(300, 1), None);
        assert_eq!(blocks(0, 0), None);
    }

    #[test]
    #[ignore = "prints times; needs --release"]
    fn cost() {
        let bytes = crate::MAX_VIDEO_SHARD_BYTES;
        for (k, p, lost) in [
            (20, 3, 1),
            (65, 6, 2),
            (130, 14, 3),
            (240, 24, 6),
            (240, 72, 24),
        ] {
            let mut data: Vec<u8> = (0..usize::from(k) * bytes)
                .map(|i| (i * 31) as u8)
                .collect();
            let blocks = blocks(k, p).unwrap();
            let mut parity = vec![0; usize::from(p) * bytes];
            let rounds = 200;
            let started = std::time::Instant::now();
            for _ in 0..rounds {
                parity.fill(0);
                for (index, shard) in (0..).zip(data.chunks(bytes)) {
                    add_to_parity(&mut parity, bytes, (blocks, p), index, shard);
                }
            }
            let made = started.elapsed() / rounds;
            let started = std::time::Instant::now();
            let mut repaired = 0;
            for _ in 0..rounds {
                for block in 0..blocks {
                    repaired += repair_block(
                        block,
                        (blocks, k, p),
                        bytes,
                        &mut data,
                        &parity,
                        |index| index >= lost,
                        |_| true,
                    )
                    .len();
                }
            }
            assert_eq!(repaired, usize::from(lost) * rounds as usize);
            let mended = started.elapsed() / rounds;
            println!("{k}+{p}: parity {made:?}, repair of {lost} {mended:?}");
        }
    }
}
