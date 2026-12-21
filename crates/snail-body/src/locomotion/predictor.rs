//! Causal contact predictor. One 64-unit GRU followed by a 64-unit tanh
//! projection. No allocation, file I/O or external inference runtime.
//! Training and input conventions are documented in the crate README.
use super::*;

const HIDDEN: usize = 64;
const PERIOD: f32 = 1.0 / 30.0;
const WEIGHTS: &[u8; 25344] = include_bytes!("contact.bin");

/// Rows store signed coefficients. Each matrix is prefixed by its bias
/// vector and per-row scales, both little-endian IEEE 754 binary32.
fn affine<const N: usize, const M: usize>(data: &mut &[u8], x: &[f32; N]) -> [f32; M] {
    let (matrix, rest) = data.split_at(M * (N + 8));
    *data = rest;
    let number = |i: usize| {
        f32::from_le_bytes([
            matrix[i * 4],
            matrix[i * 4 + 1],
            matrix[i * 4 + 2],
            matrix[i * 4 + 3],
        ])
    };
    core::array::from_fn(|i| {
        let start = 8 * M + N * i;
        let row = &matrix[start..start + N];
        let mut dot = 0.0;
        for (&a, &b) in row.iter().zip(x) {
            dot += f32::from(a as i8) * b;
        }
        number(i) + number(i + M) * dot
    })
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

fn infer(state: &mut [f32; HIDDEN], input: &[f32; 22]) -> [f32; 16] {
    let mut data = WEIGHTS.as_slice();
    let a: [f32; 3 * HIDDEN] = affine(&mut data, input);
    let b: [f32; 3 * HIDDEN] = affine(&mut data, state);
    for (i, h) in state.iter_mut().enumerate() {
        let reset = sigmoid(a[i] + b[i]);
        let keep = sigmoid(a[HIDDEN + i] + b[HIDDEN + i]);
        let next = (a[2 * HIDDEN + i] + reset * b[2 * HIDDEN + i]).tanh();
        *h = next + keep * (*h - next);
    }
    let projection: [f32; HIDDEN] = affine(&mut data, state);
    let out = affine(&mut data, &projection.map(f32::tanh));
    debug_assert!(data.is_empty());
    out
}

/// Reuse the recurrent states to estimate the pelvis relative to the
/// head. Regress a direction to avoid discontinuities at the yaw wrap.
fn pelvis(state: &[f32; HIDDEN], input: &[f32; 22]) -> [f32; 2] {
    const PELVIS: &[u8; 3088] = include_bytes!("pelvis.bin");
    let mut data = PELVIS.as_slice();
    let mut x = [0.0; HIDDEN + 22];
    x[..HIDDEN].copy_from_slice(state);
    x[HIDDEN..].copy_from_slice(input);
    let hidden: [f32; 32] = affine(&mut data, &x);
    affine(&mut data, &hidden.map(f32::tanh))
}

#[derive(Clone, Copy, Debug, Default)]
struct Sample {
    neck: Vec3,
    yaw: f32,
    arms: Option<[Vec3; 2]>,
}

impl Sample {
    fn between(self, end: Self, t: f32) -> Self {
        Self {
            neck: self.neck.lerp(end.neck, t),
            yaw: self.yaw + angle_diff(self.yaw, end.yaw) * t,
            arms: self
                .arms
                .zip(end.arms)
                .map(|(a, b)| [0, 1].map(|i| a[i].lerp(b[i], t))),
        }
    }

    // Express velocities in the current view basis, not in the basis of
    // each earlier sample. A moving head must not rotate the whole history.
    fn features(self, near: Self, far: Self, floor: f32, height: f32) -> [f32; 22] {
        let forward = Vec3::from_yaw(self.yaw);
        let right = forward.cross(Vec3::UP);
        let mut x = [0.0; 22];
        x[0] = ((self.neck.y - floor) / height - 0.89) * 13.0;
        for (i, (past, hz)) in [(near, 15.0), (far, 5.0)].into_iter().enumerate() {
            let v = (self.neck - past.neck) * (hz / height);
            let k = 1 + 3 * i;
            x[k] = v.dot(right) * 4.0;
            x[k + 1] = v.y * 9.0;
            x[k + 2] = v.dot(forward) * 2.0;
            x[7 + i] = (self.yaw - past.yaw).sin() * (hz * 0.5);
        }
        if let Some((arms, old)) = self.arms.zip(near.arms) {
            for i in 0..2 {
                let d = arms[i] / height;
                let v = (arms[i] - old[i]) * (30.0 / height);
                let k = 9 + 6 * i;
                x[k..k + 6].copy_from_slice(&[
                    d.dot(right) * 5.0,
                    d.y * 3.0 + 0.9,
                    d.dot(forward) * 4.0,
                    v.dot(right),
                    v.y,
                    v.dot(forward),
                ]);
            }
            x[21] = 1.0;
        }
        x.map(|a| a.clamp(-4.0, 4.0))
    }
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Estimate {
    pub now: Vec3,
    pub ahead: Vec3,
    /// Probability of support now and in 100 ms, then of landing
    /// between one sample ago and 100 ms from now.
    pub contact: [f32; 3],
}

#[derive(Clone, Debug)]
pub(super) struct Predictor {
    state: [f32; HIDDEN],
    mirrored: [f32; HIDDEN],
    history: [Sample; 6],
    last: Sample,
    remaining: f32,
    pub age: f32,
    pub pelvis_yaw: Option<f32>,
    pub feet: [Estimate; 2],
}

impl Predictor {
    pub fn new() -> Self {
        Self {
            state: [0.0; HIDDEN],
            mirrored: [0.0; HIDDEN],
            history: [Sample::default(); 6],
            last: Sample::default(),
            remaining: 0.0,
            age: 0.0,
            pelvis_yaw: None,
            feet: [Estimate::default(); 2],
        }
    }

    /// Resample *inputs* at model cadence, including fractional frames at
    /// 72 and 90 Hz. The actuator continues to run at the headset rate.
    pub fn observe(&mut self, frame: &Frame, yaw: f32, hands: [Option<Vec3>; 2], dt: f32) {
        let neck = frame.torso.c1;
        let height = frame.cal.proportions.height;
        let arms = hands[0]
            .zip(hands[1])
            .map(|(l, r)| [l - neck, r - neck])
            .filter(|a| {
                a.iter().all(|p| p.length() < height * 0.8) && a[0].y + a[1].y < -0.4 * height
            });
        let current = Sample { neck, yaw, arms };
        if self.remaining == 0.0 || dt > 0.1 {
            self.state.fill(0.0);
            self.mirrored.fill(0.0);
            self.history.fill(current);
            self.last = current;
            self.remaining = dt;
            self.age = 0.0;
        }
        self.age += dt;
        while self.remaining <= dt {
            let sample = if dt > 0.0 {
                self.last.between(current, self.remaining / dt)
            } else {
                current
            };
            let features =
                sample.features(self.history[1], self.history[5], frame.cal.floor_y, height);
            let mut y = infer(&mut self.state, &features);
            // Also evaluate a mirrored history with separate GRU state,
            // then reflect ankle offsets and swap the outputs back.
            let mut mirror = features;
            for i in 9..15 {
                mirror.swap(i, i + 6);
            }
            for k in [1, 4, 7, 8, 9, 12, 15, 18] {
                mirror[k] = -mirror[k];
            }
            let reflected = infer(&mut self.mirrored, &mirror);
            let [s, c] = pelvis(&self.state, &features);
            let [ms, mc] = pelvis(&self.mirrored, &mirror);
            let (s, c) = ((s - ms) * 0.5, (c + mc) * 0.5);
            self.pelvis_yaw = (s * s + c * c > 0.49).then(|| sample.yaw + s.atan2(c));
            for (j, v) in y.iter_mut().enumerate() {
                let sign = if matches!(j % 8, 0 | 3) { -1.0 } else { 1.0 };
                *v = (*v + sign * reflected[j ^ 8]) * 0.5;
            }
            let forward = Vec3::from_yaw(sample.yaw);
            let right = forward.cross(Vec3::UP);
            self.feet = [0, 1].map(|s| {
                let p = &y[8 * s..];
                let pos = |x: f32, z: f32| {
                    sample.neck.horizontal() + (right * (x / 8.0) + forward * (z / 6.0)) * height
                };
                let rise = ((p[1] * 0.05 + 0.043) * height - frame.cal.proportions.ankle_height)
                    .clamp(0.0, height * 0.10);
                Estimate {
                    now: pos(p[0], p[2]) + Vec3::UP * (frame.ankle_y() + rise),
                    ahead: pos(p[3], p[4]) + Vec3::UP * frame.ankle_y(),
                    contact: [sigmoid(p[5]), sigmoid(p[6]), sigmoid(p[7])],
                }
            });
            self.history.rotate_right(1);
            self.history[0] = sample;
            self.remaining += PERIOD;
        }
        self.remaining -= dt;
        self.last = current;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampling_takes_the_short_arc_across_pi() {
        let start = Sample {
            yaw: 179.0 * DEG,
            ..Default::default()
        };
        let end = Sample {
            yaw: -179.0 * DEG,
            ..Default::default()
        };
        assert!(angle_diff(start.between(end, 0.5).yaw, PI).abs() < 1e-5);
        assert!(angle_diff(start.between(end, 1.0).yaw, end.yaw).abs() < 1e-5);
    }

    #[test]
    fn pelvis_direction_matches_quantized_export() {
        let h = core::array::from_fn(|i| i as f32 / 50.0 - 0.8);
        let x = core::array::from_fn(|i| (i + HIDDEN) as f32 / 50.0 - 0.8);
        let [s, c] = pelvis(&h, &x);
        assert!((s + 0.397552).abs() < 0.0001);
        assert!((c - 0.070477).abs() < 0.0001);
    }

    #[test]
    fn quantized_gru_matches_export_after_three_ticks() {
        let mut h = [0.0; HIDDEN];
        let x = core::array::from_fn(|i| (i as f32 - 10.0) / 12.0);
        infer(&mut h, &x);
        infer(&mut h, &x);
        let y = infer(&mut h, &x);
        for (i, want) in [
            (0, 0.10835),
            (5, 2.1117063),
            (10, 0.58255553),
            (15, -4.8962812),
        ] {
            assert!((y[i] - want).abs() < 0.0001, "output {i}: {}", y[i]);
        }
    }
}
