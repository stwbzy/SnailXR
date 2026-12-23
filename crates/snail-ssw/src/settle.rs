//! Which blocks really move (SSW v2, V1). Block matching always returns the
//! cheapest vector, and on a bare wall the cheapest one is whatever flatters
//! the image grain: still walls crawl. Here motion must be **proven**: a
//! vector has to beat standing still by more than the grain of the image
//! explains.
//!
//! Blocks that prove nothing (flat) take the motion of the blocks around them
//! that do, so a bare wall follows its corners when the head moves and stays
//! put when nothing does.
//!
//! Plain logic over what the CPU reference and the GPU estimator both measure,
//! so it runs once, on the CPU, for either.

use crate::estimate::{EstimatorConfig, EyeRaw};

/// Costs of one block at full resolution (mean absolute differences).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BlockEvidence {
    /// With the chosen vector.
    pub residual: f32,
    /// Standard deviation of the current frame.
    pub texture: f32,
    /// Without moving.
    pub zero_cost: f32,
    /// With only the vertical and only the horizontal part of the chosen
    /// vector: what dropping each axis costs.
    pub without_axis: [f32; 2],
    /// Mean absolute difference between horizontal and between vertical
    /// neighbors: a horizontal line says nothing about horizontal motion.
    pub gradient: [f32; 2],
    /// Confidence the block has if it does not move.
    pub still_confidence: u8,
}

/// Tunables of [`settle`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SettleConfig {
    /// Off keeps every vector as measured.
    pub enabled: bool,
    /// Cost a vector must save over standing still, in grey levels…
    pub margin: f32,
    /// …plus this many times the grain of the image.
    pub margin_grain: f32,
    /// …plus this fraction of the texture of the block: a pattern that
    /// repeats fits one period away about as well as in place.
    pub margin_texture: f32,
    /// Gradient along an axis above which the block measures that axis, in
    /// grey levels…
    pub gradient: f32,
    /// …plus this many times the grain.
    pub gradient_grain: f32,
    /// How far, in blocks, proven motion spreads over blocks that prove
    /// nothing.
    pub reach: u8,
}

impl SettleConfig {
    /// For fields over a depth-compensated previous frame
    /// ([`crate::estimate_compensated`]): there standing still already
    /// includes the head's parallax, so it deserves more credit. Without
    /// depth the same margin would freeze things the head really moves.
    #[must_use]
    pub const fn over_depth(self) -> Self {
        Self {
            margin_texture: 0.1,
            ..self
        }
    }
}

impl Default for SettleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            margin: 0.1,
            margin_grain: 0.6,
            margin_texture: 0.0,
            gradient: 0.5,
            gradient_grain: 1.5,
            reach: 16,
        }
    }
}

/// Grain of the image: a low quantile of the residuals, which are nearly all
/// noise where the match is right.
fn grain(eye: &EyeRaw) -> f32 {
    let mut residuals: Vec<f32> = eye
        .evidence
        .iter()
        .zip(&eye.confidence)
        .filter(|(_, &c)| c > 0)
        .map(|(e, _)| e.residual)
        .collect();
    if residuals.is_empty() {
        return 0.0;
    }
    let rank = residuals.len() / 4;
    *residuals.select_nth_unstable_by(rank, f32::total_cmp).1
}

/// One axis of a block's motion.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Axis {
    /// Measured (moving or still).
    Known(i32),
    /// Too flat along this axis to tell.
    Unknown,
    /// Confidence 0: not used at all.
    Excluded,
}

/// Vectors (qpel) and confidences of one eye once unproven motion is dropped.
pub fn settle(eye: &EyeRaw, grid_w: usize, config: &EstimatorConfig) -> (Vec<[i32; 2]>, Vec<u8>) {
    let s = &config.settle;
    let (mut vectors, mut confidence) = (eye.vectors.clone(), eye.confidence.clone());
    if !s.enabled {
        return (vectors, confidence);
    }
    let grain = grain(eye);
    let margin = s.margin + s.margin_grain * grain;
    let steep = s.gradient + s.gradient_grain * grain;
    for a in 0..2 {
        let mut axis: Vec<Axis> = (0..vectors.len())
            .map(|i| {
                let e = &eye.evidence[i];
                let margin = margin + s.margin_texture * e.texture;
                let moves = e.zero_cost - e.residual > margin;
                if eye.confidence[i] == 0 {
                    Axis::Excluded
                } else if moves && e.without_axis[a] - e.residual > margin {
                    Axis::Known(eye.vectors[i][a])
                } else if e.gradient[a] > steep {
                    Axis::Known(0)
                } else {
                    Axis::Unknown
                }
            })
            .collect();
        spread(&mut axis, grid_w, usize::from(s.reach));
        for (v, axis) in vectors.iter_mut().zip(&axis) {
            match *axis {
                Axis::Known(value) => v[a] = value,
                Axis::Unknown => v[a] = 0,
                Axis::Excluded => {}
            }
        }
    }
    for (i, v) in vectors.iter().enumerate() {
        if *v == [0, 0] && confidence[i] > 0 {
            confidence[i] = eye.evidence[i].still_confidence;
        }
    }
    (vectors, confidence)
}

/// Fills unknown blocks with the mean of their known neighbors, one ring per
/// step, up to `reach` rings.
fn spread(blocks: &mut [Axis], grid_w: usize, reach: usize) {
    let (gw, gh) = (grid_w, blocks.len() / grid_w);
    // Sum and count of the known neighbors each unknown block has gathered.
    let mut gathered = vec![(0i32, 0i32); blocks.len()];
    let mut ring: Vec<(usize, i32)> = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, b)| match b {
            Axis::Known(v) => Some((i, *v)),
            _ => None,
        })
        .collect();
    for _ in 0..reach {
        let mut touched = Vec::new();
        for &(i, v) in &ring {
            let (bx, by) = (i % gw, i / gw);
            for y in by.saturating_sub(1)..(by + 2).min(gh) {
                for x in bx.saturating_sub(1)..(bx + 2).min(gw) {
                    let j = y * gw + x;
                    if blocks[j] == Axis::Unknown {
                        let (sum, n) = &mut gathered[j];
                        if *n == 0 {
                            touched.push(j);
                        }
                        *sum += v;
                        *n += 1;
                    }
                }
            }
        }
        ring = touched
            .into_iter()
            .map(|j| {
                let (sum, n) = gathered[j];
                let v = (sum as f32 / n as f32).round() as i32;
                blocks[j] = Axis::Known(v);
                (j, v)
            })
            .collect();
        if ring.is_empty() {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOISE: f32 = 0.8;

    /// A 9 × 5 grid of flat, still blocks full of grain, with whatever vector
    /// flattered it.
    fn wall() -> EyeRaw {
        let flat = BlockEvidence {
            residual: NOISE,
            texture: 1.0,
            zero_cost: NOISE + 0.3,
            without_axis: [NOISE + 0.2; 2],
            gradient: [0.9; 2],
            still_confidence: 1,
        };
        EyeRaw {
            vectors: (0..45).map(|i| [i % 5 - 2, i % 3 - 1]).collect(),
            confidence: vec![1; 45],
            evidence: vec![flat; 45],
            mean_residual: NOISE,
            mean_texture: 1.0,
            luma_delta: 0.0,
        }
    }

    fn settled(eye: &EyeRaw) -> (Vec<[i32; 2]>, Vec<u8>) {
        settle(eye, 9, &EstimatorConfig::default())
    }

    #[test]
    fn grain_does_not_move_a_bare_wall() {
        let (vectors, confidence) = settled(&wall());
        assert!(vectors.iter().all(|v| *v == [0, 0]), "{vectors:?}");
        assert_eq!(confidence, vec![1; 45]);
    }

    #[test]
    fn a_bare_wall_follows_the_corner_that_proves_motion() {
        let mut eye = wall();
        eye.vectors[22] = [12, -8];
        eye.evidence[22] = BlockEvidence {
            zero_cost: 20.0,
            without_axis: [15.0, 12.0],
            gradient: [9.0; 2],
            ..eye.evidence[22]
        };
        eye.confidence[0] = 0;
        let (vectors, _) = settled(&eye);
        assert!(vectors[1..].iter().all(|v| *v == [12, -8]), "{vectors:?}");
        assert_eq!(
            vectors[0], eye.vectors[0],
            "excluded blocks are not touched"
        );
    }

    #[test]
    fn a_line_only_measures_the_axis_it_crosses() {
        let mut eye = wall();
        // A horizontal line moving down whose match also slid along it, and a
        // still corner two blocks away.
        eye.vectors[20] = [30, 6];
        eye.evidence[20] = BlockEvidence {
            zero_cost: 20.0,
            without_axis: [NOISE, 20.0],
            gradient: [0.9, 12.0],
            ..eye.evidence[20]
        };
        eye.vectors[22] = [0, 0];
        eye.evidence[22] = BlockEvidence {
            residual: NOISE,
            zero_cost: NOISE,
            gradient: [9.0; 2],
            still_confidence: 3,
            ..eye.evidence[22]
        };
        let (vectors, confidence) = settled(&eye);
        assert_eq!(vectors[20], [0, 6]);
        assert_eq!((vectors[22], confidence[22]), ([0, 0], 3));
    }

    #[test]
    fn it_can_be_switched_off() {
        let eye = wall();
        let mut config = EstimatorConfig::default();
        config.settle.enabled = false;
        assert_eq!(settle(&eye, 9, &config).0, eye.vectors);
    }

    /// `cargo test --release -p snail-ssw settle -- --ignored --nocapture`
    #[test]
    #[ignore = "timing; this runs on the frame thread of the server"]
    fn time_for_one_eye() {
        let tile = wall();
        let mut eye = tile.clone();
        let blocks = 100 * 112;
        eye.vectors = (0..blocks).map(|i| tile.vectors[i % 45]).collect();
        eye.confidence = vec![1; blocks];
        eye.evidence = vec![tile.evidence[0]; blocks];
        // Few blocks prove anything, so motion has to spread far.
        for i in (0..blocks).step_by(311) {
            eye.evidence[i].zero_cost = 20.0;
            eye.evidence[i].without_axis = [20.0; 2];
        }
        let config = EstimatorConfig::default();
        let start = std::time::Instant::now();
        for _ in 0..100 {
            std::hint::black_box(settle(std::hint::black_box(&eye), 100, &config));
        }
        println!("{:.0} us per eye", start.elapsed().as_secs_f64() * 1e4);
    }
}
