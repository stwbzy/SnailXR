//! Local thumbstick smooth-turn late-warp (Phase R4: VR equivalent of NVIDIA
//! Reflex 2 mouse-camera warp).
//!
//! When a user pushes the right thumbstick to smooth-turn in a VR game, the
//! headset already knows the live stick deflection with 0 ms network latency,
//! whereas the rendered video frame reflects stick state from ~45–60 ms ago.
//!
//! - [`StickHistory`] records timestamped stick deflections on the headset and
//!   integrates `∫ stick_x(t) dt` over `[t_render, t_display]`.
//! - [`estimate_field_yaw_rad`] extracts the robust median horizontal camera
//!   yaw observed in the head-compensated SSW motion field (ignoring head-attached
//!   HUD/body blocks and moving hands).
//! - [`StickTurnCalibrator`] learns the active game's smooth-turn angular rate
//!   `ω (rad/s)` online via forgetting least squares, automatically disables
//!   itself on snap-turn games or right-stick menu scrolling, and emits a
//!   gravity-aligned Rodrigues rotation vector for `ssw_warp.vert`.

use crate::depth_wire::WireDepth;
use crate::field::MotionField;
use crate::geometry::{EyeIntrinsics, Quat};

/// Ring capacity (~0.9 s at 72 Hz, ~0.7 s at 90 Hz).
const HISTORY_LEN: usize = 64;

/// One timestamped right-thumbstick horizontal sample (`[-1.0, 1.0]`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct StickSample {
    time_ns: u64,
    axis_x: f32,
}

/// Bounded headset-local history of thumbstick horizontal axis samples.
#[derive(Clone, Debug)]
pub struct StickHistory {
    samples: [StickSample; HISTORY_LEN],
    head: usize,
    len: usize,
    deadzone: f32,
}

impl Default for StickHistory {
    fn default() -> Self {
        Self::new(0.12)
    }
}

impl StickHistory {
    /// Creates an empty history with the given radial deadzone (`0.0..0.9`).
    pub fn new(deadzone: f32) -> Self {
        Self {
            samples: [StickSample::default(); HISTORY_LEN],
            head: 0,
            len: 0,
            deadzone: deadzone.clamp(0.0, 0.9),
        }
    }

    /// Forgets all recorded samples.
    pub fn clear(&mut self) {
        self.head = 0;
        self.len = 0;
    }

    /// Appends a live thumbstick X reading at `time_ns` (headset clock).
    pub fn push(&mut self, time_ns: u64, raw_axis_x: f32) {
        if !raw_axis_x.is_finite() {
            return;
        }
        let filtered = if raw_axis_x.abs() <= self.deadzone {
            0.0
        } else {
            let sign = raw_axis_x.signum();
            let mag = ((raw_axis_x.abs() - self.deadzone) / (1.0 - self.deadzone)).clamp(0.0, 1.0);
            sign * mag
        };
        if self.len > 0 {
            let last_idx = (self.head + self.len - 1) % HISTORY_LEN;
            if time_ns <= self.samples[last_idx].time_ns {
                self.samples[last_idx].axis_x = filtered;
                return;
            }
        }
        if self.len == HISTORY_LEN {
            self.samples[self.head] = StickSample {
                time_ns,
                axis_x: filtered,
            };
            self.head = (self.head + 1) % HISTORY_LEN;
        } else {
            let idx = (self.head + self.len) % HISTORY_LEN;
            self.samples[idx] = StickSample {
                time_ns,
                axis_x: filtered,
            };
            self.len += 1;
        }
    }

    /// Integrates `stick_x(t) dt` over `[from_ns, to_ns]` in stick-seconds using
    /// piecewise-constant hold between recorded samples.
    pub fn integrate(&self, from_ns: u64, to_ns: u64) -> f32 {
        if self.len == 0 || to_ns <= from_ns {
            return 0.0;
        }
        let sample = |i: usize| self.samples[(self.head + i) % HISTORY_LEN];
        let mut integral = 0.0_f64;
        for i in 0..self.len {
            let cur = sample(i);
            let seg_start = if i == 0 {
                from_ns.min(cur.time_ns)
            } else {
                cur.time_ns
            };
            let seg_end = if i + 1 < self.len {
                sample(i + 1).time_ns
            } else {
                to_ns.max(cur.time_ns)
            };
            let lo = seg_start.max(from_ns);
            let hi = seg_end.min(to_ns);
            if hi > lo {
                let dt_s = (hi - lo) as f64 * 1e-9;
                integral += f64::from(cur.axis_x) * dt_s;
            }
        }
        integral as f32
    }

    /// Latest filtered stick X value, or `0.0` if empty.
    pub fn latest(&self) -> f32 {
        if self.len == 0 {
            return 0.0;
        }
        self.samples[(self.head + self.len - 1) % HISTORY_LEN].axis_x
    }
}

/// Configuration for [`StickTurnCalibrator`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StickCalibratorConfig {
    /// Forgetting factor per active calibration frame (`0.8..0.99`).
    pub forgetting: f32,
    /// Minimum correlation confidence `[0..1]` before emitting non-zero warp.
    pub min_confidence: f32,
    /// Smallest believable smooth-turn rate (rad/s, default ~15 deg/s).
    pub min_omega_rad_s: f32,
    /// Largest believable smooth-turn rate (rad/s, default ~360 deg/s).
    pub max_omega_rad_s: f32,
    /// Hard safety clamp on a single-frame late-warp yaw angle (rad, default 12°).
    pub max_warp_rad: f32,
    /// Single-frame yaw jump threshold indicating snap-turn (rad, default 15°).
    pub snap_turn_rad: f32,
}

impl Default for StickCalibratorConfig {
    fn default() -> Self {
        Self {
            forgetting: 0.90,
            min_confidence: 0.70,
            min_omega_rad_s: 15.0_f32.to_radians(),
            max_omega_rad_s: 360.0_f32.to_radians(),
            max_warp_rad: 12.0_f32.to_radians(),
            snap_turn_rad: 15.0_f32.to_radians(),
        }
    }
}

/// Online smooth-turn calibrator with snap-turn and menu-scroll rejection.
#[derive(Clone, Debug)]
pub struct StickTurnCalibrator {
    config: StickCalibratorConfig,
    s_xx: f32,
    s_xy: f32,
    omega_rad_s: f32,
    confidence: f32,
    snap_turn_cooldown: u8,
    active_samples: u32,
}

impl Default for StickTurnCalibrator {
    fn default() -> Self {
        Self::new(StickCalibratorConfig::default())
    }
}

impl StickTurnCalibrator {
    /// Creates a new calibrator.
    pub fn new(config: StickCalibratorConfig) -> Self {
        Self {
            config,
            s_xx: 0.0,
            s_xy: 0.0,
            omega_rad_s: 0.0,
            confidence: 0.0,
            snap_turn_cooldown: 0,
            active_samples: 0,
        }
    }

    /// Resets learned turn rate (session / game switch).
    pub fn reset(&mut self) {
        self.s_xx = 0.0;
        self.s_xy = 0.0;
        self.omega_rad_s = 0.0;
        self.confidence = 0.0;
        self.snap_turn_cooldown = 0;
        self.active_samples = 0;
    }

    /// Learned signed camera yaw rate in rad/s (`positive` = camera turns CCW
    /// about +Y / left; `negative` = camera turns CW / right when `stick_x > 0`).
    pub const fn omega_rad_s(&self) -> f32 {
        self.omega_rad_s
    }

    /// Current calibration confidence in `[0.0, 1.0]`.
    pub const fn confidence(&self) -> f32 {
        self.confidence
    }

    /// Whether the calibrator has locked onto a trustworthy smooth-turn rate.
    pub fn is_locked(&self) -> bool {
        self.snap_turn_cooldown == 0
            && self.confidence >= self.config.min_confidence
            && self.omega_rad_s.abs() >= self.config.min_omega_rad_s
            && self.omega_rad_s.abs() <= self.config.max_omega_rad_s
    }

    /// Updates calibration from one real frame's observed camera yaw delta
    /// (`observed_camera_yaw_rad`, right-hand rule around +Y: positive = turned
    /// left, negative = turned right) over `[prev_render_ns, cur_render_ns]`.
    pub fn observe_frame(
        &mut self,
        prev_render_ns: u64,
        cur_render_ns: u64,
        observed_camera_yaw_rad: f32,
        history: &StickHistory,
    ) {
        if !observed_camera_yaw_rad.is_finite() || cur_render_ns <= prev_render_ns {
            return;
        }
        let u = history.integrate(prev_render_ns, cur_render_ns);
        let y = observed_camera_yaw_rad;

        // 1. Snap-turn detector: huge single-frame yaw with small stick integral
        // (or >2.5x predicted smooth turn + 10 deg).
        let predicted = self.omega_rad_s * u;
        let is_snap = (y.abs() >= self.config.snap_turn_rad && u.abs() < 0.06)
            || (self.active_samples >= 4
                && y.abs() >= self.config.snap_turn_rad
                && (y - predicted).abs() > 0.18);
        if is_snap {
            self.confidence = 0.0;
            self.s_xx *= 0.2;
            self.s_xy *= 0.2;
            self.snap_turn_cooldown = 45;
            return;
        }

        if u.abs() < 0.004 {
            // Stick is centered; decay cooldown slowly without touching omega.
            self.snap_turn_cooldown = self.snap_turn_cooldown.saturating_sub(1);
            return;
        }

        // 2. Menu / no-turn detector: substantial stick deflection produced almost
        // zero world yaw (e.g. scrolling a VRChat menu or walking in a non-turn mode).
        if u.abs() >= 0.02 && y.abs() < 0.005 {
            self.confidence *= 0.35;
            self.s_xx *= 0.6;
            self.s_xy *= 0.6;
            return;
        }

        if self.snap_turn_cooldown > 0 {
            self.snap_turn_cooldown -= 1;
            return;
        }

        // 3. Forgetting RLS update.
        let lambda = self.config.forgetting;
        self.s_xx = lambda * self.s_xx + u * u;
        self.s_xy = lambda * self.s_xy + u * y;
        if self.s_xx > 1e-6 {
            let candidate = (self.s_xy / self.s_xx)
                .clamp(-self.config.max_omega_rad_s, self.config.max_omega_rad_s);
            let pred_y = candidate * u;
            let rel_err = (y - pred_y).abs() / y.abs().max(0.015);
            self.omega_rad_s = candidate;
            self.active_samples = self.active_samples.saturating_add(1);
            if rel_err < 0.25 && candidate.abs() >= self.config.min_omega_rad_s {
                self.confidence = (self.confidence + 0.18).min(1.0);
            } else if rel_err > 0.55 {
                self.confidence = (self.confidence * 0.65).max(0.0);
            }
        }
    }

    /// Computes the view-space Rodrigues rotation vector (`axis * angle`) to
    /// pass to `ssw_warp.vert` / `EyeMesh::new_v3` for `[render_ns, display_ns]`.
    ///
    /// Gravity-up `[0, 1, 0]` is rotated into `render_eye_orientation`'s view
    /// axes so head roll/pitch never tilts the smooth-turn horizon.
    pub fn predict_view_rotation(
        &self,
        render_ns: u64,
        display_ns: u64,
        render_eye_orientation: Quat,
        history: &StickHistory,
        blend: f32,
    ) -> [f32; 3] {
        if !self.is_locked() || display_ns <= render_ns || blend <= 1e-4 {
            return [0.0; 3];
        }
        let u = history.integrate(render_ns, display_ns);
        let delta_camera_yaw = (self.omega_rad_s * u * blend.clamp(0.0, 1.0))
            .clamp(-self.config.max_warp_rad, self.config.max_warp_rad);
        if delta_camera_yaw.abs() < 1e-5 {
            return [0.0; 3];
        }
        // Camera turned by `+delta_camera_yaw` around world +Y, so world rays
        // rotate by `-delta_camera_yaw` around world +Y expressed in view axes.
        let up_in_view = render_eye_orientation.conjugate().rotate([0.0, 1.0, 0.0]);
        up_in_view.map(|c| c * (-delta_camera_yaw))
    }
}

/// Extracts the robust median camera yaw delta (rad, right-hand rule around +Y:
/// positive = camera turned left so pixels moved right) from a head-compensated
/// SSW motion field and its depth map.
///
/// Returns `None` if too few confident world blocks exist or vertical motion
/// dominates (indicating pitch/strafe/menu rather than horizontal turning).
pub fn estimate_field_yaw_rad(
    field: &MotionField,
    depth: Option<&WireDepth>,
    intrinsics: EyeIntrinsics,
) -> Option<f32> {
    let shape = field.shape();
    let (gw, gh) = (usize::from(shape.grid_w()), usize::from(shape.grid_h()));
    let block = f32::from(shape.block_px());
    let span_x = intrinsics.tan_right - intrinsics.tan_left;
    let width = intrinsics.width.max(1) as f32;
    if span_x.abs() < 1e-5 {
        return None;
    }

    let mut yaws = Vec::with_capacity(gw * gh / 2);
    let mut abs_dy_sum = 0.0_f32;
    let mut abs_dx_sum = 0.0_f32;
    let depth_blocks: Option<Vec<(u8, bool)>> = depth
        .filter(|d| d.shape() == shape)
        .map(|d| d.blocks().collect());

    for by in 0..gh {
        for bx in 0..gw {
            let idx = shape.index(0, bx, by);
            if field.confidence()[idx] < 2 {
                continue;
            }
            if let Some(ref db) = depth_blocks {
                if db[idx].1 {
                    // Skip head-attached HUD/body blocks.
                    continue;
                }
            }
            let [dx, dy] = field.effective_px(0, bx, by);
            // Convert horizontal pixel motion to tangent-plane shift:
            // camera yaw +dpsi around +Y moves a ray at tangent tx by
            // dtx ≈ +(1 + tx^2) * dpsi -> dpsi ≈ dtx / (1 + tx^2).
            let u = ((bx as f32 + 0.5) * block / width).clamp(0.0, 1.0);
            let tx = intrinsics.tan_left + u * span_x;
            let dtx = dx / width * span_x;
            let yaw = dtx / (1.0 + tx * tx);
            if yaw.is_finite() {
                yaws.push(yaw);
                abs_dx_sum += dx.abs();
                abs_dy_sum += dy.abs();
            }
        }
    }

    if yaws.len() < 12 {
        return None;
    }
    let n = yaws.len() as f32;
    let mean_dx = abs_dx_sum / n;
    let mean_dy = abs_dy_sum / n;
    // Reject predominantly vertical / non-yaw motion.
    if mean_dy > mean_dx * 0.65 + 1.5 {
        return None;
    }
    yaws.sort_by(|a, b| a.total_cmp(b));
    Some(yaws[yaws.len() / 2])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::depth::DepthField;
    use crate::field::FieldShape;
    use crate::warp::rotate_rodrigues;

    #[test]
    fn calibrator_learns_smooth_turn_and_stops_immediately_without_overshoot() {
        let mut hist = StickHistory::default();
        let mut cal = StickTurnCalibrator::default();
        let true_omega = -120.0_f32.to_radians(); // right stick > 0 turns camera right (-Y)
        let latency_ns = 50_000_000_u64;
        let step_ns = 13_888_889_u64;

        let mut errs_unwarped = Vec::new();
        let mut errs_warped = Vec::new();
        let mut stop_overshoot_deg = 0.0_f32;

        for frame in 0..70u64 {
            let now_ns = 1_000_000_000 + frame * step_ns;
            let t_ms = frame as f32 * (step_ns as f32 * 1e-6);
            // Smooth turn right for 450 ms, hard stop at 450 ms, reverse at 700 ms.
            let stick = if t_ms < 450.0 {
                1.0
            } else if t_ms < 700.0 {
                0.0
            } else {
                -0.8
            };
            hist.push(now_ns, stick);

            if frame >= 4 {
                let prev_render = now_ns - latency_ns - step_ns;
                let cur_render = now_ns - latency_ns;
                let observed_yaw = true_omega * hist.integrate(prev_render, cur_render);
                cal.observe_frame(prev_render, cur_render, observed_yaw, &hist);
            }

            if frame >= 15 {
                let render_ns = now_ns - latency_ns;
                let true_delta = true_omega * hist.integrate(render_ns, now_ns);
                let view_rot =
                    cal.predict_view_rotation(render_ns, now_ns, Quat::IDENTITY, &hist, 1.0);
                // view_rot.y = -pred_delta_camera_yaw
                let pred_delta = -view_rot[1];
                let unwarped_err = true_delta.abs().to_degrees();
                let warped_err = (true_delta - pred_delta).abs().to_degrees();
                errs_unwarped.push(unwarped_err);
                errs_warped.push(warped_err);
                if (450.0..550.0).contains(&t_ms) {
                    stop_overshoot_deg = stop_overshoot_deg.max(warped_err);
                }
            }
        }

        assert!(cal.is_locked(), "calibrator should lock onto 120 deg/s");
        let mean_un = errs_unwarped.iter().sum::<f32>() / errs_unwarped.len() as f32;
        let mean_w = errs_warped.iter().sum::<f32>() / errs_warped.len() as f32;
        assert!(
            mean_un > 2.5 && mean_w < 0.35,
            "expected massive error cut: unwarped={mean_un:.2} deg vs warped={mean_w:.2} deg"
        );
        assert!(
            stop_overshoot_deg < 0.5,
            "stop overshoot too high: {stop_overshoot_deg:.2} deg"
        );
    }

    #[test]
    fn calibrator_disables_on_snap_turn_and_menu_scrolling() {
        let mut hist = StickHistory::default();
        let mut cal = StickTurnCalibrator::default();
        let step_ns = 14_000_000_u64;

        // First lock onto smooth turn
        for i in 0..15u64 {
            let t = 1_000_000_000 + i * step_ns;
            hist.push(t, 1.0);
            if i > 0 {
                let y = -100.0_f32.to_radians() * hist.integrate(t - step_ns, t);
                cal.observe_frame(t - step_ns, t, y, &hist);
            }
        }
        assert!(cal.is_locked());

        // Now user scrolls a menu with the right stick (world yaw = 0).
        for i in 15..25u64 {
            let t = 1_000_000_000 + i * step_ns;
            hist.push(t, 0.9);
            cal.observe_frame(t - step_ns, t, 0.0, &hist);
        }
        assert!(
            !cal.is_locked(),
            "must disable when stick does not turn world"
        );

        // Snap-turn test: sudden 30 deg jump on tiny stick blip
        let mut snap_cal = StickTurnCalibrator::default();
        let mut snap_hist = StickHistory::default();
        snap_hist.push(1_000_000_000, 0.0);
        snap_hist.push(1_014_000_000, 1.0);
        snap_cal.observe_frame(
            1_000_000_000,
            1_014_000_000,
            -30.0_f32.to_radians(),
            &snap_hist,
        );
        assert!(!snap_cal.is_locked());
    }

    #[test]
    fn field_yaw_extractor_recovers_camera_turn_and_ignores_hud() {
        let shape = FieldShape::new(2, 16, 12, 16, 4).unwrap();
        let k = EyeIntrinsics::symmetric(1.0, 256, 192);
        let true_yaw = -0.04_f32; // ~-2.3 deg camera turn right -> pixels move left
        let mut field = MotionField::zeroed(shape);
        let mut attached = vec![false; shape.blocks()];
        for by in 0..12 {
            for bx in 0..16 {
                let u = (bx as f32 + 0.5) / 16.0;
                let tx = k.tan_left + u * (k.tan_right - k.tan_left);
                // Put an attached HUD in the center (zero motion).
                if (5..11).contains(&bx) && (4..8).contains(&by) {
                    attached[shape.index(0, bx, by)] = true;
                    field.set(0, bx, by, [0, 0], 3);
                } else {
                    let dx_px = (1.0 + tx * tx) * true_yaw / (k.tan_right - k.tan_left) * 256.0;
                    let qx = (dx_px * 4.0).round().clamp(-127.0, 127.0) as i8;
                    field.set(0, bx, by, [qx, 0], 3);
                }
            }
        }
        let depth = DepthField::with_attached(shape, vec![0.4; shape.blocks()], attached);
        let wire = WireDepth::new(&depth, shape);
        let got = estimate_field_yaw_rad(&field, Some(&wire), k).expect("yaw extracted");
        assert!(
            (got - true_yaw).abs() < 0.003,
            "expected {true_yaw:.4}, got {got:.4}"
        );
    }

    #[test]
    fn predict_view_rotation_respects_sign_and_gravity_up_convention() {
        let mut hist = StickHistory::default();
        let mut cal = StickTurnCalibrator::default();
        let step_ns = 14_000_000_u64;
        // Camera turns LEFT (+60 deg/s) when stick_x = -1.0 -> omega = -60 deg/s.
        let omega = -60.0_f32.to_radians();
        for i in 0..15u64 {
            let t = 1_000_000_000 + i * step_ns;
            hist.push(t, -1.0);
            if i > 0 {
                let y = omega * hist.integrate(t - step_ns, t);
                cal.observe_frame(t - step_ns, t, y, &hist);
            }
        }
        // Camera turned LEFT (+delta_yaw > 0): a forward ray [0, 0, -1] moves
        // to the RIGHT (+X) in the new camera frame!
        let rot =
            cal.predict_view_rotation(1_000_000_000, 1_050_000_000, Quat::IDENTITY, &hist, 1.0);
        let rotated = rotate_rodrigues([0.0, 0.0, -1.0], rot);
        assert!(
            rotated[0] > 0.03,
            "turning camera left must shift forward ray to +X, got {rotated:?}"
        );
    }
}
