//! Reflex-2 Unified Late-Warp state machine for SnailXR SSW (Phase R3).
//!
//! Warping *only* synthesized SSW frames to the live headset pose while leaving
//! real frames unwarped produces a severe sawtooth oscillation (30–45 ms jumps
//! every refresh). [`UnifiedLateWarp`] solves this by applying late 6DoF head
//! parallax, live measured hand steering, and optional local stick-turn warp on
//! **both** real frames (`ratio = 0`) and SSW frames (`ratio > 0`), measured
//! from the frame's true `render_pose`.
//!
//! When `field(N)` arrives after real frame `N` decodes (for example while PC
//! CPU hand search is still finishing), it falls back to `field(N-1)`'s depth
//! for head-only/stick-only warp (never applying stale hand masks) and applies
//! a smooth slew-rate ramp so transitions never pop visually.

use crate::decision::{decide, Decision, FieldInfo, PresentedFrame, RefreshContext};
use crate::geometry::Quat;
use crate::pacing::SswMode;

/// Configuration for [`UnifiedLateWarp`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnifiedLateWarpConfig {
    /// Maximum frame-ID gap allowed when falling back to a previous depth field
    /// on a real frame whose own field has not arrived yet.
    pub max_fallback_frame_gap: u64,
    /// Maximum slew-rate change of the warp blend factor `[0..1]` per refresh.
    /// `0.35` ramps smoothly over ~3 refreshes (~35–42 ms) without popping.
    pub slew_rate_per_refresh: f32,
    /// Maximum eye translation between consecutive refreshes (m) before a
    /// tracking jump disables parallax until the next real frame.
    pub max_eye_step_m: f32,
    /// Distance (m) up to which head translation follows 1:1 before soft-clamping
    /// smoothly toward `2 * head_reach_m`.
    pub head_reach_m: f32,
    /// Farthest in time (ns) a hand is moved to where its controller is.
    pub max_live_hand_age_ns: i64,
    /// How much of the way from where the frame shows a hand to where its
    /// controller is now it goes, `[0..1]`: 0 leaves the hands of real frames
    /// as they are and moves the ones of synthesized frames one interval.
    ///
    /// The whole object moves ([`crate::HandConfig::grow_m`]), and equally in
    /// real and synthesized frames, so nothing tears nor trembles between them.
    pub live_hands: f32,
}

impl Default for UnifiedLateWarpConfig {
    fn default() -> Self {
        Self {
            max_fallback_frame_gap: 2,
            slew_rate_per_refresh: 0.35,
            max_eye_step_m: 0.15,
            head_reach_m: 0.12,
            max_live_hand_age_ns: 150_000_000,
            live_hands: 1.0,
        }
    }
}

/// Which depth/motion field source [`UnifiedLateWarp::decide_refresh`] chose.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FieldChoice {
    /// Exact field belonging to the presented frame `N`.
    Exact,
    /// Recent previous frame's depth field (`N-1` / `N-2`) used for head-only
    /// late-warp while waiting for `field(N)` to finish arriving.
    FallbackDepthOnly,
}

/// Output of one [`UnifiedLateWarp::decide_refresh`] call.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LateWarpDecision {
    /// Underlying SSW decision (`PresentReal` on real frames, `Synthesize` /
    /// `FollowHead` / `Repeat` on repeated refreshes).
    pub base_decision: Decision,
    /// Extrapolation ratio for optical-flow scene vectors (`0.0` on real frames
    /// and `FollowHead`; `> 0.0` on SSW synthesized frames).
    pub ratio: f32,
    /// Whether this refresh should run the GPU warp pass (true on BOTH real and
    /// SSW frames when Reflex-2 has a valid depth field).
    pub should_warp: bool,
    /// Which field (`Exact` vs `FallbackDepthOnly`) to feed into the GPU warp.
    pub field_choice: Option<FieldChoice>,
    /// True when head parallax should be measured from `render_pose` (Reflex-2
    /// unified mode) rather than from the first refresh that showed the frame.
    pub use_render_pose_origin: bool,
    /// True when `HandField` should steer directly to live `ControllerPath` at
    /// `display_ns` (`grips_ago = [age, 0]`).
    pub live_hand_target: bool,
    /// Slew-rate smoothed warp blend factor in `[0.0, 1.0]`.
    pub blend: f32,
}

/// Cumulative counters for Reflex-2 telemetry and A/B verification.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Reflex2Counters {
    /// Real frames warped to live pose via exact `field(N)`.
    pub real_warped_exact: u64,
    /// Real frames warped head-only via recent `field(N-1)` fallback.
    pub real_warped_fallback: u64,
    /// Real frames presented unwarped (no depth field available or Reflex-2 off).
    pub real_unwarped: u64,
    /// SSW frames warped in unified live-pose mode.
    pub ssw_warped_unified: u64,
}

/// Stateful Reflex-2 Unified Late-Warp planner.
#[derive(Clone, Debug)]
pub struct UnifiedLateWarp {
    config: UnifiedLateWarpConfig,
    blend: f32,
    /// Like `blend`, for the hands.
    hand_blend: f32,
    counters: Reflex2Counters,
}

impl Default for UnifiedLateWarp {
    fn default() -> Self {
        Self::new(UnifiedLateWarpConfig::default())
    }
}

impl UnifiedLateWarp {
    /// Creates a new planner with `config`.
    pub fn new(config: UnifiedLateWarpConfig) -> Self {
        Self {
            config,
            blend: 0.0,
            hand_blend: 0.0,
            counters: Reflex2Counters::default(),
        }
    }

    /// Resets slew state (stream / session / reference-space change).
    pub fn reset(&mut self) {
        self.blend = 0.0;
        self.hand_blend = 0.0;
    }

    /// Sets [`UnifiedLateWarpConfig::live_hands`].
    pub fn set_live_hands(&mut self, strength: f32) {
        self.config.live_hands = strength.clamp(0.0, 1.0);
    }

    /// Notes whether this refresh has hands to move: they come in little by little.
    pub fn note_hands(&mut self, any: bool) {
        let step = self.config.slew_rate_per_refresh.clamp(0.05, 1.0);
        let step = if any { step } else { -step };
        self.hand_blend = (self.hand_blend + step).clamp(0.0, 1.0);
    }

    /// Cumulative Reflex-2 counters.
    pub const fn counters(&self) -> Reflex2Counters {
        self.counters
    }

    /// Current slew-rate blend factor in `[0.0, 1.0]`.
    pub const fn blend(&self) -> f32 {
        self.blend
    }

    /// Decides whether and how to warp this refresh.
    ///
    /// - When `reflex2_enabled == false`, behaves identically to legacy V2/V4 SSW:
    ///   real frames are never warped and SSW frames measure parallax from their
    ///   first-shown refresh.
    /// - When `reflex2_enabled == true`, both real frames and SSW frames warp
    ///   toward the live pose from `render_pose` whenever a compatible depth
    ///   field (`exact_field` or `fallback_field`) is available.
    pub fn decide_refresh(
        &mut self,
        ctx: &RefreshContext,
        reflex2_enabled: bool,
        fallback_field: Option<FieldInfo>,
    ) -> LateWarpDecision {
        let base_decision = decide(ctx);

        // Legacy V1/V2/V4 mode when Reflex-2 is turned off or SSW is off.
        if !reflex2_enabled || ctx.mode == SswMode::Off {
            self.step_blend(0.0);
            let ratio = match base_decision {
                Decision::Synthesize { ratio } => Some(ratio),
                Decision::FollowHead(_) => Some(0.0),
                _ => None,
            };
            let should_warp = ratio.is_some() && ctx.field.is_some();
            if ctx.new_real_frame_ready {
                self.counters.real_unwarped = self.counters.real_unwarped.saturating_add(1);
            }
            return LateWarpDecision {
                base_decision,
                ratio: ratio.unwrap_or(0.0),
                should_warp,
                field_choice: should_warp.then_some(FieldChoice::Exact),
                use_render_pose_origin: false,
                live_hand_target: false,
                blend: 1.0,
            };
        }

        let Some(frame) = ctx.presented else {
            self.step_blend(0.0);
            return LateWarpDecision {
                base_decision,
                ratio: 0.0,
                should_warp: false,
                field_choice: None,
                use_render_pose_origin: false,
                live_hand_target: false,
                blend: self.blend,
            };
        };

        let space_and_rev_ok = !frame.config_changed
            && frame.config_revision == ctx.current_config_revision
            && frame.reference_space_generation == ctx.current_reference_space_generation;

        if ctx.new_real_frame_ready {
            if !space_and_rev_ok {
                self.step_blend(0.0);
                self.counters.real_unwarped = self.counters.real_unwarped.saturating_add(1);
                return LateWarpDecision {
                    base_decision,
                    ratio: 0.0,
                    should_warp: false,
                    field_choice: None,
                    use_render_pose_origin: false,
                    live_hand_target: false,
                    blend: self.blend,
                };
            }

            let exact_ok = ctx.field.is_some_and(|f| {
                f.frame_id == frame.frame_id
                    && f.has_depth
                    && f.config_revision == frame.config_revision
                    && !f.scene_cut
            });
            if exact_ok {
                let blend = self.step_blend(1.0);
                self.counters.real_warped_exact = self.counters.real_warped_exact.saturating_add(1);
                return LateWarpDecision {
                    base_decision,
                    ratio: 0.0,
                    should_warp: true,
                    field_choice: Some(FieldChoice::Exact),
                    use_render_pose_origin: true,
                    live_hand_target: self.config.live_hands > 0.0,
                    blend,
                };
            }

            let fallback_ok = fallback_field.is_some_and(|f| {
                f.has_depth
                    && !f.scene_cut
                    && f.config_revision == frame.config_revision
                    && f.frame_id < frame.frame_id
                    && frame.frame_id.saturating_sub(f.frame_id)
                        <= self.config.max_fallback_frame_gap
            });
            if fallback_ok {
                let blend = self.step_blend(1.0);
                self.counters.real_warped_fallback =
                    self.counters.real_warped_fallback.saturating_add(1);
                return LateWarpDecision {
                    base_decision,
                    ratio: 0.0,
                    should_warp: true,
                    field_choice: Some(FieldChoice::FallbackDepthOnly),
                    use_render_pose_origin: true,
                    // Never steer frame N's pixels using frame N-1's hand ownership mask.
                    live_hand_target: false,
                    blend,
                };
            }

            self.step_blend(0.0);
            self.counters.real_unwarped = self.counters.real_unwarped.saturating_add(1);
            return LateWarpDecision {
                base_decision,
                ratio: 0.0,
                should_warp: false,
                field_choice: None,
                use_render_pose_origin: false,
                live_hand_target: false,
                blend: self.blend,
            };
        }

        // Synthesized / repeated refresh under Reflex-2 unified mode.
        let exact_depth = ctx
            .field
            .is_some_and(|f| f.frame_id == frame.frame_id && f.has_depth);
        match base_decision {
            Decision::Synthesize { ratio } => {
                let blend = if exact_depth {
                    self.step_blend(1.0)
                } else {
                    self.step_blend(0.0)
                };
                if exact_depth {
                    self.counters.ssw_warped_unified =
                        self.counters.ssw_warped_unified.saturating_add(1);
                }
                LateWarpDecision {
                    base_decision,
                    ratio,
                    should_warp: ctx.field.is_some(),
                    field_choice: ctx.field.map(|_| FieldChoice::Exact),
                    use_render_pose_origin: exact_depth,
                    live_hand_target: exact_depth && self.config.live_hands > 0.0,
                    blend: if exact_depth { blend } else { 1.0 },
                }
            }
            Decision::FollowHead(_) => {
                let blend = self.step_blend(1.0);
                self.counters.ssw_warped_unified =
                    self.counters.ssw_warped_unified.saturating_add(1);
                LateWarpDecision {
                    base_decision,
                    ratio: 0.0,
                    should_warp: ctx.field.is_some(),
                    field_choice: ctx.field.map(|_| FieldChoice::Exact),
                    use_render_pose_origin: exact_depth,
                    live_hand_target: exact_depth && self.config.live_hands > 0.0,
                    blend,
                }
            }
            Decision::Repeat(_) | Decision::PresentReal => {
                // Even if `field(N)` was lost on a repeated refresh, keep head
                // locked via recent depth fallback if available and space matches.
                let fallback_ok = space_and_rev_ok
                    && fallback_field.is_some_and(|f| {
                        f.has_depth
                            && !f.scene_cut
                            && f.config_revision == frame.config_revision
                            && f.frame_id < frame.frame_id
                            && frame.frame_id.saturating_sub(f.frame_id)
                                <= self.config.max_fallback_frame_gap
                    });
                if fallback_ok {
                    let blend = self.step_blend(1.0);
                    self.counters.ssw_warped_unified =
                        self.counters.ssw_warped_unified.saturating_add(1);
                    LateWarpDecision {
                        base_decision,
                        ratio: 0.0,
                        should_warp: true,
                        field_choice: Some(FieldChoice::FallbackDepthOnly),
                        use_render_pose_origin: true,
                        live_hand_target: false,
                        blend,
                    }
                } else {
                    self.step_blend(0.0);
                    LateWarpDecision {
                        base_decision,
                        ratio: 0.0,
                        should_warp: false,
                        field_choice: None,
                        use_render_pose_origin: false,
                        live_hand_target: false,
                        blend: self.blend,
                    }
                }
            }
        }
    }

    /// Computes `[from_ago_ns, to_ago_ns]` for `WarpHands` (subtracted from `display_ns`).
    ///
    /// The frame shows the hands `raw_age` ago. Without live hands they go on for
    /// `moved_ns`; with them, on towards where the controllers are now, as far as
    /// [`UnifiedLateWarpConfig::live_hands`] and how long there have been hands say.
    pub fn hand_grips_ago(
        &self,
        render_pose_ns: u64,
        display_ns: u64,
        moved_ns: i64,
        lag_ms: f32,
        live_hand_target: bool,
    ) -> [i64; 2] {
        let lag = (f64::from(lag_ms) * 1e6) as i64;
        let raw_age = display_ns.wrapping_sub(render_pose_ns) as i64 + lag;
        if live_hand_target {
            let strength = f64::from(self.config.live_hands * self.hand_blend);
            let rest = raw_age - moved_ns;
            let to = rest - (rest as f64 * strength) as i64;
            [raw_age, to.max(raw_age - self.config.max_live_hand_age_ns)]
        } else {
            [raw_age, raw_age - moved_ns]
        }
    }

    fn step_blend(&mut self, target: f32) -> f32 {
        let step = self.config.slew_rate_per_refresh.clamp(0.05, 1.0);
        if self.blend < target {
            self.blend = (self.blend + step).min(target);
        } else if self.blend > target {
            self.blend = (self.blend - step).max(target);
        }
        self.blend
    }
}

/// Computes eye translation from the frame's true `render_pose` to the live
/// refresh pose, with tracking-jump protection and soft-clamp saturation.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reflex2EyeOrigin {
    last_revision: Option<u64>,
    last_live: Option<[[f32; 3]; 2]>,
    jumped: bool,
}

impl Reflex2EyeOrigin {
    /// Resets jump tracking (stream / space change).
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    /// Returns per-eye translation `E_live - E_render` rotated into
    /// `render_orientations[eye].conjugate()` view axes, soft-clamped at
    /// `reach_m` and scaled by `blend`.
    #[allow(clippy::too_many_arguments)]
    pub fn moved_from_render_pose(
        &mut self,
        revision: u64,
        render_eyes: [[f32; 3]; 2],
        live_eyes: [[f32; 3]; 2],
        render_orientations: [Quat; 2],
        blend: f32,
        max_step_m: f32,
        reach_m: f32,
    ) -> [[f32; 3]; 2] {
        if self.last_revision != Some(revision) {
            self.last_revision = Some(revision);
            self.jumped = false;
        }
        if let Some(prev) = self.last_live {
            let ok = |eye: usize| vec_len(vec_sub(live_eyes[eye], prev[eye])) <= max_step_m;
            if !(ok(0) && ok(1)) {
                self.jumped = true;
            }
        }
        self.last_live = Some(live_eyes);
        if self.jumped || blend <= 1e-4 {
            return [[0.0; 3]; 2];
        }
        let blend = blend.clamp(0.0, 1.0);
        [0, 1].map(|eye| {
            let raw = vec_sub(live_eyes[eye], render_eyes[eye]);
            let clamped = soft_clamp(raw, reach_m).map(|c| c * blend);
            render_orientations[eye].conjugate().rotate(clamped)
        })
    }
}

fn vec_sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn vec_len(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn soft_clamp(step: [f32; 3], reach: f32) -> [f32; 3] {
    let reach = reach.max(1e-3);
    let far = vec_len(step) / reach;
    if far <= 1.0 {
        return step;
    }
    let scale = (2.0 - (1.0 - far).exp()) / far;
    step.map(|c| c * scale)
}

/// Checks if a [`PresentedFrame`] can legally use Reflex-2 unified warp.
pub fn frame_supports_reflex2(frame: PresentedFrame, current_rev: u32, current_gen: u32) -> bool {
    !frame.config_changed
        && frame.config_revision == current_rev
        && frame.reference_space_generation == current_gen
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mk_frame(id: u64, prev: Option<u64>, first_ns: u64) -> PresentedFrame {
        PresentedFrame {
            frame_id: id,
            previous_real_frame_id: prev,
            render_pose_time_ns: first_ns,
            config_revision: 1,
            reference_space_generation: 1,
            keyframe: false,
            config_changed: false,
        }
    }

    fn mk_field(id: u64, prev: u64, has_depth: bool) -> FieldInfo {
        FieldInfo {
            frame_id: id,
            prev_frame_id: prev,
            config_revision: 1,
            scene_cut: false,
            source_interval_ns: 27_777_778,
            has_depth,
        }
    }

    #[test]
    fn unified_late_warp_warps_both_real_and_ssw_frames_with_zero_sawtooth() {
        let mut planner = UnifiedLateWarp::default();
        let mut origin = Reflex2EyeOrigin::default();
        let refresh = 13_888_889_u64;
        let latency_ns = 45_000_000_u64; // 45 ms PCVR latency
        let vx = 0.6_f32; // 0.6 m/s lateral head motion

        let mut errors_m = Vec::new();
        for step in 0..16u64 {
            let is_real = step.is_multiple_of(2);
            let frame_id = step / 2 + 2;
            let display_ns = 1_000_000_000 + step * refresh;
            let first_display_ns = 1_000_000_000 + (step - (step % 2)) * refresh;
            let render_ns = first_display_ns - latency_ns;

            let decision = planner.decide_refresh(
                &RefreshContext {
                    mode: SswMode::LockedHalf,
                    new_real_frame_ready: is_real,
                    presented: Some(mk_frame(frame_id, Some(frame_id - 1), first_display_ns)),
                    field: Some(mk_field(frame_id, frame_id - 1, true)),
                    current_config_revision: 1,
                    current_reference_space_generation: 1,
                    predicted_display_time_ns: display_ns,
                },
                true,
                Some(mk_field(frame_id - 1, frame_id - 2, true)),
            );
            assert!(decision.should_warp, "step {step} must warp");
            assert!(decision.use_render_pose_origin);
            assert!(
                decision.live_hand_target,
                "the hands go alike in real and synthesized frames"
            );
            if is_real {
                assert_eq!(decision.ratio, 0.0);
            } else {
                assert!(decision.ratio > 0.4 && decision.ratio < 0.6);
            }

            // Steady state after 3-refresh slew ramp
            if step >= 4 {
                let render_x = (render_ns - 900_000_000) as f32 * 1e-9 * vx;
                let live_x = (display_ns - 900_000_000) as f32 * 1e-9 * vx;
                let moved = origin.moved_from_render_pose(
                    frame_id,
                    [[render_x - 0.032, 1.6, 0.0], [render_x + 0.032, 1.6, 0.0]],
                    [[live_x - 0.032, 1.6, 0.0], [live_x + 0.032, 1.6, 0.0]],
                    [Quat::IDENTITY; 2],
                    decision.blend,
                    0.15,
                    0.12,
                );
                let shown_x = render_x + moved[0][0];
                errors_m.push((live_x - shown_x).abs());
            }
        }
        // Every steady-state refresh (real AND SSW) lands exactly on live_x (zero sawtooth!).
        for (i, err) in errors_m.iter().enumerate() {
            assert!(
                *err < 1e-4,
                "step {} had residual error {:.5} m",
                i + 4,
                err
            );
        }
        assert!(planner.counters().real_warped_exact >= 6);
        assert!(planner.counters().ssw_warped_unified >= 6);
    }

    #[test]
    fn late_arriving_field_uses_previous_depth_fallback_without_stale_hands() {
        let mut planner = UnifiedLateWarp::default();
        // Warm up blend to 1.0 on frames 2..5
        for id in 2..=5 {
            let _ = planner.decide_refresh(
                &RefreshContext {
                    mode: SswMode::LockedHalf,
                    new_real_frame_ready: true,
                    presented: Some(mk_frame(id, Some(id - 1), id * 28_000_000)),
                    field: Some(mk_field(id, id - 1, true)),
                    current_config_revision: 1,
                    current_reference_space_generation: 1,
                    predicted_display_time_ns: id * 28_000_000,
                },
                true,
                None,
            );
        }
        assert!((planner.blend() - 1.0).abs() < 1e-5);

        // Real frame 6 decodes BEFORE field(6) arrives; field(5) is available as fallback.
        let dec = planner.decide_refresh(
            &RefreshContext {
                mode: SswMode::LockedHalf,
                new_real_frame_ready: true,
                presented: Some(mk_frame(6, Some(5), 6 * 28_000_000)),
                field: None,
                current_config_revision: 1,
                current_reference_space_generation: 1,
                predicted_display_time_ns: 6 * 28_000_000,
            },
            true,
            Some(mk_field(5, 4, true)),
        );
        assert!(dec.should_warp);
        assert_eq!(dec.field_choice, Some(FieldChoice::FallbackDepthOnly));
        assert!(dec.use_render_pose_origin);
        assert!(!dec.live_hand_target, "must never apply N-1 hand mask to N");
        assert!(
            (dec.blend - 1.0).abs() < 1e-5,
            "must stay smooth without snap"
        );
        assert_eq!(planner.counters().real_warped_fallback, 1);
    }

    #[test]
    fn reflex2_disabled_preserves_legacy_real_unwarped_behavior() {
        let mut planner = UnifiedLateWarp::default();
        let dec = planner.decide_refresh(
            &RefreshContext {
                mode: SswMode::LockedHalf,
                new_real_frame_ready: true,
                presented: Some(mk_frame(3, Some(2), 100_000_000)),
                field: Some(mk_field(3, 2, true)),
                current_config_revision: 1,
                current_reference_space_generation: 1,
                predicted_display_time_ns: 100_000_000,
            },
            false,
            None,
        );
        assert!(!dec.should_warp);
        assert!(!dec.use_render_pose_origin);
        assert!(!dec.live_hand_target);
    }

    #[test]
    fn live_hand_grips_target_zero_age_on_reflex2() {
        let mut planner = UnifiedLateWarp::new(UnifiedLateWarpConfig {
            live_hands: 1.0,
            ..UnifiedLateWarpConfig::default()
        });
        let dec = planner.decide_refresh(
            &RefreshContext {
                mode: SswMode::LockedHalf,
                new_real_frame_ready: true,
                presented: Some(mk_frame(3, Some(2), 1_000_000_000)),
                field: Some(mk_field(3, 2, true)),
                current_config_revision: 1,
                current_reference_space_generation: 1,
                predicted_display_time_ns: 1_045_000_000,
            },
            true,
            None,
        );
        assert!(dec.live_hand_target);
        let mut ago = |any: bool, target: bool| {
            planner.note_hands(any);
            planner.hand_grips_ago(1_000_000_000, 1_045_000_000, 14_000_000, 14.0, target)
        };
        // Little by little, never backwards, and to the controller itself.
        let steps = [(); 4].map(|()| ago(true, true));
        assert!(steps.iter().all(|a| a[0] == 59_000_000));
        assert!(steps[0][1] < 45_000_000 && steps[0][1] > steps[1][1]);
        assert_eq!(steps[3][1], 0);
        assert_eq!(ago(true, false), [59_000_000, 45_000_000]);
        // Half way: from where one interval leaves them.
        planner.set_live_hands(0.5);
        let half = planner.hand_grips_ago(1_000_000_000, 1_045_000_000, 14_000_000, 14.0, true);
        assert_eq!(half, [59_000_000, 22_500_000]);
        // An old frame: not farther than what may be believed.
        planner.set_live_hands(1.0);
        let old = planner.hand_grips_ago(1_000_000_000, 1_300_000_000, 0, 0.0, true);
        assert_eq!(old, [300_000_000, 150_000_000]);
    }

    #[test]
    fn without_strength_the_hands_of_real_frames_stay() {
        let mut planner = UnifiedLateWarp::default();
        planner.set_live_hands(0.0);
        let dec = planner.decide_refresh(
            &RefreshContext {
                mode: SswMode::LockedHalf,
                new_real_frame_ready: true,
                presented: Some(mk_frame(3, Some(2), 1_000_000_000)),
                field: Some(mk_field(3, 2, true)),
                current_config_revision: 1,
                current_reference_space_generation: 1,
                predicted_display_time_ns: 1_045_000_000,
            },
            true,
            None,
        );
        assert!(dec.should_warp && !dec.live_hand_target);
    }
}
