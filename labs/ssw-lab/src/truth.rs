//! Geometric score (SSW-16): how far each method puts things from where they
//! belong, in encoded pixels, against [`Sequence::true_point`]. PSNR barely
//! notices a straight line bent by half a pixel; the eye does.
//!
//! One sample at the center of every 8×8 stored pixels. Samples whose cell
//! lies on a single static surface give:
//!
//! - **error**: distance to the right displacement;
//! - **bend**: change of that error between neighboring samples of a surface
//!   (what makes straight lines wavy);
//! - **flicker**: change from one synthesized frame to the next;
//! - **stereo**: horizontal difference between both eyes at the same point
//!   (trembling depth).
//!
//! Cells across two surfaces count in **edge** and the ones on moving objects
//! in **moving**, both errors. **tear** is the bend of the moving ones: how much
//! an object is torn when only part of it follows.

use snail_ssw::{EyeMesh, MeshVertex};

use crate::metrics::quantile;
use crate::sequence::{Sequence, TruePoint};

/// Side of a sample cell, stored px.
const CELL: usize = 8;
/// Cells ignored around the image: the outermost blocks never move.
const BORDER: usize = 2;

/// Root mean square that can be pooled over frames.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rms {
    sum: f64,
    count: u64,
}

impl Rms {
    fn push(&mut self, value: f64) {
        self.sum += value * value;
        self.count += 1;
    }

    fn merge(&mut self, other: Self) {
        self.sum += other.sum;
        self.count += other.count;
    }

    /// The value, `NaN` without samples.
    pub fn value(self) -> f64 {
        (self.sum / self.count as f64).sqrt()
    }
}

/// Geometric score of one method, in encoded pixels (see the module docs).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Geometry {
    /// Error over static surfaces.
    pub error: Rms,
    /// 95th percentile of that error in each frame.
    pub error_p95: Rms,
    /// Difference between neighbors of the same surface.
    pub bend: Rms,
    /// Difference with the previous synthesized frame.
    pub flicker: Rms,
    /// Horizontal difference between the eyes.
    pub stereo: Rms,
    /// Error where two surfaces meet.
    pub edge: Rms,
    /// Error on moving objects.
    pub moving: Rms,
    /// Difference between neighbors of the same moving object.
    pub tear: Rms,
}

impl Geometry {
    /// Adds another frame.
    pub fn merge(&mut self, o: &Self) {
        self.error.merge(o.error);
        self.error_p95.merge(o.error_p95);
        self.bend.merge(o.bend);
        self.flicker.merge(o.flicker);
        self.stereo.merge(o.stereo);
        self.edge.merge(o.edge);
        self.moving.merge(o.moving);
        self.tear.merge(o.tear);
    }

    /// Names of [`Self::values`].
    pub const NAMES: [&'static str; 8] = [
        "error", "p95", "bend", "flicker", "stereo", "edge", "moving", "tear",
    ];

    /// Every value, in [`Self::NAMES`] order.
    pub fn values(&self) -> [f64; 8] {
        [
            self.error,
            self.error_p95,
            self.bend,
            self.flicker,
            self.stereo,
            self.edge,
            self.moving,
            self.tear,
        ]
        .map(Rms::value)
    }
}

#[derive(Clone, Copy, Debug)]
enum Kind {
    Static,
    Edge,
    Moving,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    at: [f32; 2],
    truth: TruePoint,
    kind: Kind,
}

/// The samples of one synthesized frame, both eyes.
#[derive(Clone, Debug)]
pub struct Samples {
    columns: usize,
    rows: usize,
    scale: f64,
    list: Vec<Option<Sample>>,
}

/// Surface and error vector of one method at each static sample of a frame.
pub type Errors = Vec<Option<(u16, [f64; 2])>>;

impl Samples {
    /// Samples for frame `index` synthesized from `shown`; `None` if the
    /// sequence has no geometry.
    pub fn new(sequence: &dyn Sequence, shown: usize, index: usize) -> Option<Self> {
        let eyes = sequence.eyes();
        let (columns, rows) = (eyes[0].width / CELL, eyes[0].height / CELL);
        let half = CELL as f32 / 2.0;
        let sample = |eye: usize, cx: usize, cy: usize| {
            if !(BORDER..columns.saturating_sub(BORDER)).contains(&cx)
                || !(BORDER..rows.saturating_sub(BORDER)).contains(&cy)
            {
                return None;
            }
            let at = [(cx * CELL) as f32 + half, (cy * CELL) as f32 + half];
            let truth = sequence.true_point(shown, index, eye, at)?;
            let whole = [(-half, -half), (half, -half), (-half, half), (half, half)]
                .iter()
                .all(|&(dx, dy)| {
                    sequence
                        .true_point(shown, index, eye, [at[0] + dx, at[1] + dy])
                        .is_some_and(|p| p.surface == truth.surface)
                });
            let kind = match (whole, truth.moving) {
                (false, _) => Kind::Edge,
                (true, true) => Kind::Moving,
                (true, false) => Kind::Static,
            };
            Some(Sample { at, truth, kind })
        };
        let list: Vec<_> = (0..eyes.len() * columns * rows)
            .map(|i| {
                let cell = i % (columns * rows);
                sample(i / (columns * rows), cell % columns, cell / columns)
            })
            .collect();
        list.iter().any(Option::is_some).then_some(Self {
            columns,
            rows,
            scale: f64::from(sequence.plane_scale()),
            list,
        })
    }

    /// Eye 0 as four grey maps side by side, one pixel per sample cell: the
    /// horizontal motion `motion` gives and the true one, then the vertical
    /// ones. Mid-grey is still, 16 levels are one encoded pixel.
    pub fn map(&self, motion: impl Fn(usize, [f32; 2]) -> [f32; 2]) -> (usize, usize, Vec<u8>) {
        let mut out = vec![0u8; 4 * self.columns * self.rows];
        for (i, sample) in self.list.iter().take(self.columns * self.rows).enumerate() {
            let Some(s) = sample else { continue };
            let got = motion(0, s.at);
            let values = [
                got[0],
                s.truth.displacement[0],
                got[1],
                s.truth.displacement[1],
            ];
            let (x, y) = (i % self.columns, i / self.columns);
            for (k, v) in values.iter().enumerate() {
                out[y * 4 * self.columns + k * self.columns + x] =
                    (128.0 + f64::from(*v) * self.scale * 16.0).clamp(1.0, 255.0) as u8;
            }
        }
        (4 * self.columns, self.rows, out)
    }

    /// Scores `motion(eye, at)`, the displacement in stored pixels a method
    /// gives to a point. `last` are the errors this returned for the
    /// previous synthesized frame.
    pub fn score(
        &self,
        motion: impl Fn(usize, [f32; 2]) -> [f32; 2],
        last: Option<&Errors>,
    ) -> (Geometry, Errors) {
        let per_eye = self.columns * self.rows;
        let mut g = Geometry::default();
        let mut sizes = Vec::new();
        let mut errors: Errors = vec![None; self.list.len()];
        let mut moving: Errors = vec![None; self.list.len()];
        for (i, sample) in self.list.iter().enumerate() {
            let Some(s) = sample else { continue };
            let got = motion(i / per_eye, s.at);
            let e: [f64; 2] =
                std::array::from_fn(|a| f64::from(got[a] - s.truth.displacement[a]) * self.scale);
            let size = e[0].hypot(e[1]);
            match s.kind {
                Kind::Edge => g.edge.push(size),
                Kind::Moving => {
                    g.moving.push(size);
                    moving[i] = Some((s.truth.surface, e));
                }
                Kind::Static => {
                    g.error.push(size);
                    sizes.push(size);
                    errors[i] = Some((s.truth.surface, e));
                }
            }
        }
        if let Some(p95) = quantile(&sizes, 0.95) {
            g.error_p95.push(p95);
        }
        let on = |list: &Errors, i: usize, surface: u16| {
            list.get(i)
                .copied()
                .flatten()
                .filter(|(s, _)| *s == surface)
                .map(|(_, e)| e)
        };
        let distance = |a: [f64; 2], b: [f64; 2]| (a[0] - b[0]).hypot(a[1] - b[1]);
        for (i, error) in moving.iter().enumerate() {
            let Some((surface, e)) = *error else { continue };
            for neighbor in [i + 1, i + self.columns] {
                if let Some(n) = on(&moving, neighbor, surface) {
                    g.tear.push(distance(e, n));
                }
            }
        }
        for (i, error) in errors.iter().enumerate() {
            let Some((surface, e)) = *error else { continue };
            // The empty border keeps neighbors in the same row and eye.
            for neighbor in [i + 1, i + self.columns] {
                if let Some(n) = on(&errors, neighbor, surface) {
                    g.bend.push(distance(e, n));
                }
            }
            if let Some(before) = last.and_then(|l| on(l, i, surface)) {
                g.flicker.push(distance(e, before));
            }
            if let Some(o) = self.in_right_eye(i).and_then(|j| on(&errors, j, surface)) {
                g.stereo.push(e[0] - o[0]);
            }
        }
        (g, errors)
    }

    /// Sample of the right eye nearest to what left-eye sample `i` shows.
    fn in_right_eye(&self, i: usize) -> Option<usize> {
        let per_eye = self.columns * self.rows;
        if i >= per_eye {
            return None;
        }
        let [x, y] = self.list[i].as_ref()?.truth.other_eye?;
        let (cx, cy) = (x / CELL as f32, y / CELL as f32);
        let inside =
            (0.0..self.columns as f32).contains(&cx) && (0.0..self.rows as f32).contains(&cy);
        inside.then(|| per_eye + cy as usize * self.columns + cx as usize)
    }
}

/// Displacement `mesh` gives to the stored pixel `at`, with the triangles of
/// [`snail_ssw::draw_mesh`].
pub fn mesh_motion(mesh: &EyeMesh, at: [f32; 2]) -> [f32; 2] {
    let block = mesh.quad(0, 0)[2].src;
    let bx = ((at[0] / block[0]) as usize).min(mesh.grid_w() - 1);
    let by = ((at[1] / block[1]) as usize).min(mesh.grid_h() - 1);
    let [a, right, c, below] = mesh.quad(bx, by);
    let shift = |v: MeshVertex| [v.dst[0] - v.src[0], v.dst[1] - v.src[1]];
    let u = (at[0] - a.src[0]) / (c.src[0] - a.src[0]).max(1e-6);
    let v = (at[1] - a.src[1]) / (c.src[1] - a.src[1]).max(1e-6);
    // Triangles a-b-c (u ≥ v) and a-c-d share the diagonal.
    let (side, first, second) = if u >= v { (right, u, v) } else { (below, v, u) };
    let (a, b, c) = (shift(a), shift(side), shift(c));
    std::array::from_fn(|i| a[i] + first * (b[i] - a[i]) + second * (c[i] - b[i]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::room::{rooms, RoomSequence};
    use snail_ssw::{FieldShape, MotionField};

    fn samples(name: &str) -> (RoomSequence, Samples) {
        let spec = rooms().into_iter().find(|r| r.name == name).unwrap();
        let seq = RoomSequence::new(spec, 2, 160, 180, 6).unwrap();
        let s = Samples::new(&seq, 2, 3).unwrap();
        (seq, s)
    }

    #[test]
    fn the_truth_scores_zero_and_a_shift_is_only_an_error() {
        let (seq, s) = samples("room-sway");
        let truth = |eye, at| seq.true_point(2, 3, eye, at).unwrap().displacement;
        let (g, errors) = s.score(truth, None);
        for value in [g.error, g.bend, g.stereo, g.edge] {
            assert_eq!(value.value(), 0.0);
        }
        assert!(g.flicker.value().is_nan() && g.moving.value().is_nan());
        // Half a stored pixel to the right: one encoded pixel, bending nothing.
        let shifted = |eye, at| {
            let [x, y] = truth(eye, at);
            [x + 0.5, y]
        };
        let (g, _) = s.score(shifted, Some(&errors));
        for value in [g.error, g.error_p95, g.flicker, g.edge] {
            assert!((value.value() - 1.0).abs() < 1e-3, "{g:?}");
        }
        assert!(g.bend.value() < 1e-3 && g.stereo.value() < 1e-3);
        // In one eye only, it is a depth error.
        let one_eye = |eye, at| {
            if eye == 0 {
                shifted(eye, at)
            } else {
                truth(eye, at)
            }
        };
        assert!((s.score(one_eye, None).0.stereo.value() - 1.0).abs() < 1e-3);
    }

    #[test]
    fn objects_count_apart() {
        let (_, s) = samples("room-hand");
        let (g, _) = s.score(|_, _| [0.0; 2], None);
        assert!(g.moving.value() > g.error.value());
    }

    #[test]
    fn mesh_motion_matches_the_vertices() {
        let shape = FieldShape::new(1, 4, 3, 16, 2).unwrap();
        let mut field = MotionField::zeroed(shape);
        for by in 0..3 {
            for bx in 0..4 {
                field.set(0, bx, by, [4 * bx as i8 + 1, by as i8 * 2 + 1], 1);
            }
        }
        let mesh = EyeMesh::new(&field, 0, [32, 24], 0.5, 0.5, None, None);
        for (bx, by) in (0..12).map(|i| (i % 4, i / 4)) {
            // Just inside the top left corner of the block.
            let [corner, ..] = mesh.quad(bx, by);
            let got = mesh_motion(&mesh, corner.src.map(|c| c + 1e-3));
            let off = |axis: usize| got[axis] - (corner.dst[axis] - corner.src[axis]);
            assert!(off(0).abs() < 1e-2 && off(1).abs() < 1e-2, "{bx} {by}");
        }
        // Certainly static blocks stay put.
        let still = MotionField::from_parts(shape, vec![[0, 0]; 12], vec![3; 12]).unwrap();
        let mesh = EyeMesh::new(&still, 0, [32, 24], 0.5, 0.5, None, None);
        assert_eq!(mesh_motion(&mesh, [9.0, 9.0]), [0.0; 2]);
    }
}
