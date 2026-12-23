//! Per-refresh synthesis rules of RFC-0007 §4.1 and the headset counters
//! that feed `SswTelemetry`.

use crate::pacing::SswMode;

/// The real frame currently on screen (the last one presented).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct PresentedFrame {
    /// Its `FrameId`.
    pub frame_id: u64,
    /// The real frame presented before it, if any.
    pub previous_real_frame_id: Option<u64>,
    /// `render_pose_time` in the headset clock.
    pub render_pose_time_ns: u64,
    /// `FrameMetadata::config_revision`.
    pub config_revision: u32,
    /// `FrameMetadata::reference_space_generation`.
    pub reference_space_generation: u32,
    /// `FrameFlags::KEYFRAME`.
    pub keyframe: bool,
    /// `FrameFlags::CONFIG_CHANGED`.
    pub config_changed: bool,
}

/// What the headset knows about a received, complete motion field.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FieldInfo {
    /// Frame the field belongs to.
    pub frame_id: u64,
    /// Frame it measures motion from.
    pub prev_frame_id: u64,
    /// Configuration revision of the field.
    pub config_revision: u32,
    /// `SCENE_CUT` flag.
    pub scene_cut: bool,
    /// Source interval in nanoseconds.
    pub source_interval_ns: u32,
    /// The field carries the depth of its frame (`HAS_DEPTH`).
    pub has_depth: bool,
}

/// Inputs for one display refresh.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct RefreshContext {
    /// Active mode.
    pub mode: SswMode,
    /// A newer real frame is decoded and ready for this refresh.
    pub new_real_frame_ready: bool,
    /// Frame on screen, if any.
    pub presented: Option<PresentedFrame>,
    /// Field for the frame on screen, if complete.
    pub field: Option<FieldInfo>,
    /// Current stream configuration revision.
    pub current_config_revision: u32,
    /// Current reference-space generation.
    pub current_reference_space_generation: u32,
    /// `predicted_display_time` of this refresh, headset clock.
    pub predicted_display_time_ns: u64,
}

/// Outcome for one refresh.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Decision {
    /// Present the new real frame.
    PresentReal,
    /// Mesh-warp the frame on screen by `ratio` source intervals.
    Synthesize {
        /// `r` of RFC-0007 §1 after [`extrapolation_ratio`], in
        /// `(0, 1 + EXTRAPOLATION_HEADROOM]`.
        ratio: f32,
    },
    /// The vectors say nothing now, but the frame has depth: move the still
    /// world with the real head and nothing else (`r = 0`).
    FollowHead(SkipReason),
    /// Re-submit the frame on screen (runtime ATW only), as before SSW.
    Repeat(SkipReason),
}

/// Why a refresh repeats instead of synthesizing.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipReason {
    /// Mode is `off`.
    Disabled,
    /// Nothing has been presented yet.
    NothingPresented,
    /// No complete field for the frame on screen.
    NoField,
    /// The field measures motion from a frame other than the previous real one.
    PrevMismatch,
    /// `SCENE_CUT`.
    SceneCut,
    /// The frame on screen is a keyframe.
    Keyframe,
    /// The frame on screen changes the codec configuration.
    ConfigChanged,
    /// Field, frame and stream configuration revisions disagree.
    Revision,
    /// Recentering changed the reference space.
    ReferenceSpace,
    /// The frame is not older than the display time, or it is so old
    /// ([`DEAD_FRAME_NS`]) that nothing is extrapolated any more.
    Ratio,
}

/// Telemetry counter a skip reason is reported under (RFC-0007 §2.2).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SkipBucket {
    /// `skip_no_field`.
    NoField,
    /// `skip_scene_cut`.
    SceneCut,
    /// `skip_revision` (keyframes, config changes, revisions, recentering).
    Revision,
    /// `skip_ratio`.
    Ratio,
    /// `skip_prev_mismatch`.
    PrevMismatch,
}

impl SkipReason {
    /// Counter bucket; `None` for reasons that are not failures.
    pub const fn bucket(self) -> Option<SkipBucket> {
        match self {
            Self::Disabled | Self::NothingPresented => None,
            Self::NoField => Some(SkipBucket::NoField),
            Self::PrevMismatch => Some(SkipBucket::PrevMismatch),
            Self::SceneCut => Some(SkipBucket::SceneCut),
            Self::Keyframe | Self::ConfigChanged | Self::Revision | Self::ReferenceSpace => {
                Some(SkipBucket::Revision)
            }
            Self::Ratio => Some(SkipBucket::Ratio),
        }
    }
}

/// How far past one whole source interval the extrapolation goes when the
/// next real frame is late: `r` saturates at `1 + EXTRAPOLATION_HEADROOM`.
/// 0 would freeze everything at `r = 1`.
pub const EXTRAPOLATION_HEADROOM: f64 = 0.5;
/// Longest time things are believed to keep moving as they did, two refreshes
/// at 72 Hz. The headroom comes after it, or after one source interval if that
/// is shorter: a game at 10 fps measures motion over 100 ms, and a hand that
/// goes on for that long lands far from where it is.
pub const MAX_LINEAR_NS: u32 = 28_000_000;
/// Age at which a frame with no successor starts returning to its unwarped
/// position: this is no longer a slow frame but a stall.
pub const STALE_FRAME_NS: u64 = 250_000_000;
/// Age at which it is back there and synthesis stops.
pub const DEAD_FRAME_NS: u64 = 500_000_000;

/// Applies RFC-0007 §4.1.
pub fn decide(ctx: &RefreshContext) -> Decision {
    if ctx.new_real_frame_ready {
        return Decision::PresentReal;
    }
    if ctx.mode == SswMode::Off {
        return Decision::Repeat(SkipReason::Disabled);
    }
    let Some(frame) = ctx.presented else {
        return Decision::Repeat(SkipReason::NothingPresented);
    };
    let Some(field) = ctx.field.filter(|f| f.frame_id == frame.frame_id) else {
        return Decision::Repeat(SkipReason::NoField);
    };
    match vectors(ctx, &frame, &field) {
        Ok(ratio) => Decision::Synthesize { ratio },
        // Depth belongs to the frame alone: neither the previous one nor its
        // age matter, only that this is still the same stream and space.
        Err(reason)
            if field.has_depth
                && !frame.config_changed
                && field.config_revision == frame.config_revision
                && frame.config_revision == ctx.current_config_revision
                && frame.reference_space_generation == ctx.current_reference_space_generation =>
        {
            Decision::FollowHead(reason)
        }
        Err(reason) => Decision::Repeat(reason),
    }
}

/// How far to follow the vectors of `field`, or why not.
fn vectors(
    ctx: &RefreshContext,
    frame: &PresentedFrame,
    field: &FieldInfo,
) -> Result<f32, SkipReason> {
    if frame.previous_real_frame_id != Some(field.prev_frame_id) {
        return Err(SkipReason::PrevMismatch);
    }
    if field.scene_cut {
        return Err(SkipReason::SceneCut);
    }
    if frame.keyframe {
        return Err(SkipReason::Keyframe);
    }
    if frame.config_changed {
        return Err(SkipReason::ConfigChanged);
    }
    if field.config_revision != frame.config_revision
        || frame.config_revision != ctx.current_config_revision
    {
        return Err(SkipReason::Revision);
    }
    if frame.reference_space_generation != ctx.current_reference_space_generation {
        return Err(SkipReason::ReferenceSpace);
    }
    extrapolation_ratio(
        ctx.predicted_display_time_ns,
        frame.render_pose_time_ns,
        field.source_interval_ns,
    )
    .ok_or(SkipReason::Ratio)
}

/// Extrapolation to apply at `display_ns`, in source intervals, or `None`
/// when nothing should be synthesized (see [`SkipReason::Ratio`]).
///
/// With `L = min(interval, MAX_LINEAR_NS)` and `x = (t_display − t_render) / L`,
/// it is `x·L / interval` up to `x = 1` and then saturates smoothly:
/// `(1 + H·(1 − e^(−(x−1)/H)))·L / interval`. It is a continuous function
/// of the display time with no exception (SSW-10): when the game misses
/// frames, moving content slows down and stops instead of jumping back a whole
/// interval. After [`STALE_FRAME_NS`] it returns to 0 just as smoothly.
pub fn extrapolation_ratio(display_ns: u64, render_ns: u64, interval_ns: u32) -> Option<f32> {
    if interval_ns == 0 || display_ns <= render_ns {
        return None;
    }
    let age = display_ns - render_ns;
    if age >= DEAD_FRAME_NS {
        return None;
    }
    let linear = interval_ns.min(MAX_LINEAR_NS);
    let x = age as f64 / f64::from(linear);
    let saturated = if x <= 1.0 {
        x
    } else {
        1.0 + EXTRAPOLATION_HEADROOM * (1.0 - (-(x - 1.0) / EXTRAPOLATION_HEADROOM).exp())
    } * f64::from(linear)
        / f64::from(interval_ns);
    let t = age.saturating_sub(STALE_FRAME_NS) as f64 / (DEAD_FRAME_NS - STALE_FRAME_NS) as f64;
    let keep = 1.0 - t * t * (3.0 - 2.0 * t);
    Some((saturated * keep) as f32)
}

/// Cumulative headset counters, in `SswTelemetry` order (saturating).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SswCounters {
    /// Synthesized refreshes.
    pub synth_frames: u32,
    /// Those of them more than one source interval past their frame. Only for
    /// the log: `SswTelemetry` does not carry it.
    pub synth_extended: u32,
    /// Those of them with no usable vectors, moved only by the head. Only for
    /// the log too.
    pub synth_head_only: u32,
    /// Refreshes with a new real frame.
    pub real_frames: u32,
    /// See [`SkipBucket::NoField`].
    pub skip_no_field: u32,
    /// See [`SkipBucket::SceneCut`].
    pub skip_scene_cut: u32,
    /// See [`SkipBucket::Revision`].
    pub skip_revision: u32,
    /// See [`SkipBucket::Ratio`].
    pub skip_ratio: u32,
    /// See [`SkipBucket::PrevMismatch`].
    pub skip_prev_mismatch: u32,
    /// Fields completed after their frame was no longer on screen.
    pub late_field: u32,
    /// Chunks rejected by validation or assembly.
    pub chunks_rejected: u32,
}

impl SswCounters {
    /// Counts one refresh decision.
    pub fn record(&mut self, decision: Decision) {
        if matches!(decision, Decision::Synthesize { ratio } if ratio > 1.0) {
            self.synth_extended = self.synth_extended.saturating_add(1);
        }
        if matches!(decision, Decision::FollowHead(_)) {
            self.synth_head_only = self.synth_head_only.saturating_add(1);
        }
        let slot = match decision {
            Decision::PresentReal => &mut self.real_frames,
            Decision::Synthesize { .. } | Decision::FollowHead(_) => &mut self.synth_frames,
            Decision::Repeat(reason) => match reason.bucket() {
                None => return,
                Some(SkipBucket::NoField) => &mut self.skip_no_field,
                Some(SkipBucket::SceneCut) => &mut self.skip_scene_cut,
                Some(SkipBucket::Revision) => &mut self.skip_revision,
                Some(SkipBucket::Ratio) => &mut self.skip_ratio,
                Some(SkipBucket::PrevMismatch) => &mut self.skip_prev_mismatch,
            },
        };
        *slot = slot.saturating_add(1);
    }

    /// Counts a field that completed too late.
    pub fn note_late_field(&mut self) {
        self.late_field = self.late_field.saturating_add(1);
    }

    /// Counts a rejected chunk.
    pub fn note_chunk_rejected(&mut self) {
        self.chunks_rejected = self.chunks_rejected.saturating_add(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INTERVAL: u32 = 27_777_778; // 36 Hz real frames

    fn ctx() -> RefreshContext {
        RefreshContext {
            mode: SswMode::Auto,
            new_real_frame_ready: false,
            presented: Some(PresentedFrame {
                frame_id: 10,
                previous_real_frame_id: Some(9),
                render_pose_time_ns: 1_000_000_000,
                config_revision: 3,
                reference_space_generation: 1,
                keyframe: false,
                config_changed: false,
            }),
            field: Some(FieldInfo {
                frame_id: 10,
                prev_frame_id: 9,
                config_revision: 3,
                scene_cut: false,
                source_interval_ns: INTERVAL,
                has_depth: false,
            }),
            current_config_revision: 3,
            current_reference_space_generation: 1,
            predicted_display_time_ns: 1_000_000_000 + 13_888_889,
        }
    }

    fn with(f: impl FnOnce(&mut RefreshContext)) -> Decision {
        let mut c = ctx();
        f(&mut c);
        decide(&c)
    }

    #[test]
    fn half_rate_synthesizes_half_a_step() {
        match decide(&ctx()) {
            Decision::Synthesize { ratio } => assert!((ratio - 0.5).abs() < 1e-3),
            other => panic!("{other:?}"),
        }
        // A third of the rate: two synthetic refreshes at r = 1/3 and 2/3.
        let third = with(|c| {
            c.field.as_mut().unwrap().source_interval_ns = 41_666_667;
            c.predicted_display_time_ns = 1_000_000_000 + 27_777_778;
        });
        assert!(
            matches!(third, Decision::Synthesize { ratio } if (ratio - 2.0 / 3.0).abs() < 1e-3)
        );
    }

    #[test]
    fn every_skip_rule() {
        assert_eq!(
            with(|c| c.new_real_frame_ready = true),
            Decision::PresentReal
        );
        assert_eq!(
            with(|c| c.mode = SswMode::Off),
            Decision::Repeat(SkipReason::Disabled)
        );
        assert_eq!(
            with(|c| c.presented = None),
            Decision::Repeat(SkipReason::NothingPresented)
        );
        assert_eq!(
            with(|c| c.field = None),
            Decision::Repeat(SkipReason::NoField)
        );
        assert_eq!(
            with(|c| c.field.as_mut().unwrap().frame_id = 9),
            Decision::Repeat(SkipReason::NoField)
        );
        assert_eq!(
            with(|c| c.field.as_mut().unwrap().prev_frame_id = 8),
            Decision::Repeat(SkipReason::PrevMismatch)
        );
        assert_eq!(
            with(|c| c.presented.as_mut().unwrap().previous_real_frame_id = None),
            Decision::Repeat(SkipReason::PrevMismatch)
        );
        assert_eq!(
            with(|c| c.field.as_mut().unwrap().scene_cut = true),
            Decision::Repeat(SkipReason::SceneCut)
        );
        assert_eq!(
            with(|c| c.presented.as_mut().unwrap().keyframe = true),
            Decision::Repeat(SkipReason::Keyframe)
        );
        assert_eq!(
            with(|c| c.presented.as_mut().unwrap().config_changed = true),
            Decision::Repeat(SkipReason::ConfigChanged)
        );
        assert_eq!(
            with(|c| c.field.as_mut().unwrap().config_revision = 2),
            Decision::Repeat(SkipReason::Revision)
        );
        assert_eq!(
            with(|c| c.current_config_revision = 4),
            Decision::Repeat(SkipReason::Revision)
        );
        assert_eq!(
            with(|c| c.current_reference_space_generation = 2),
            Decision::Repeat(SkipReason::ReferenceSpace)
        );
        assert_eq!(
            with(|c| c.predicted_display_time_ns = 1_000_000_000),
            Decision::Repeat(SkipReason::Ratio)
        );
        // A late successor is extrapolated further; a dead frame is not.
        assert!(matches!(
            with(|c| c.predicted_display_time_ns += 2 * u64::from(INTERVAL)),
            Decision::Synthesize { ratio } if ratio > 1.0
        ));
        assert_eq!(
            with(|c| c.predicted_display_time_ns = 1_000_000_000 + DEAD_FRAME_NS),
            Decision::Repeat(SkipReason::Ratio)
        );
        // `locked_half` and `adaptive` follow the same rules as `auto`.
        assert!(matches!(
            with(|c| c.mode = SswMode::LockedHalf),
            Decision::Synthesize { .. }
        ));
        assert!(matches!(
            with(|c| c.mode = SswMode::Adaptive),
            Decision::Synthesize { .. }
        ));
    }

    #[test]
    fn ratio_is_linear_up_to_one_interval_and_rejects_bad_input() {
        let ms = |ms: u64| ms * 1_000_000;
        assert_eq!(extrapolation_ratio(ms(105), ms(100), 10_000_000), Some(0.5));
        assert_eq!(extrapolation_ratio(ms(110), ms(100), 10_000_000), Some(1.0));
        assert_eq!(extrapolation_ratio(ms(110), ms(100), 0), None);
        assert_eq!(extrapolation_ratio(ms(90), ms(100), 10_000_000), None);
        assert_eq!(extrapolation_ratio(ms(100), ms(100), 10_000_000), None);
    }

    #[test]
    fn with_depth_the_world_follows_the_head_when_the_vectors_are_no_use() {
        let deep = |f: fn(&mut RefreshContext)| {
            with(|c| {
                c.field.as_mut().unwrap().has_depth = true;
                f(c);
            })
        };
        assert!(matches!(deep(|_| ()), Decision::Synthesize { .. }));
        assert_eq!(
            deep(|c| c.field.as_mut().unwrap().prev_frame_id = 8),
            Decision::FollowHead(SkipReason::PrevMismatch)
        );
        assert_eq!(
            deep(|c| c.field.as_mut().unwrap().scene_cut = true),
            Decision::FollowHead(SkipReason::SceneCut)
        );
        // The game stopped: the world stays where it is instead of jumping.
        assert_eq!(
            deep(|c| c.predicted_display_time_ns += 3 * DEAD_FRAME_NS),
            Decision::FollowHead(SkipReason::Ratio)
        );
        // Another stream or another origin: its depth is no use either, even
        // when the vectors were already out for another reason.
        assert_eq!(
            deep(|c| c.current_config_revision = 4),
            Decision::Repeat(SkipReason::Revision)
        );
        assert_eq!(
            deep(|c| {
                c.field.as_mut().unwrap().prev_frame_id = 8;
                c.current_reference_space_generation = 2;
            }),
            Decision::Repeat(SkipReason::PrevMismatch)
        );
    }

    #[test]
    fn long_intervals_do_not_extrapolate_for_as_long() {
        let ms = |ms: u64| ms * 1_000_000;
        // 100 ms between frames: 28 ms in a straight line, 42 at the very most.
        let at = |age: u64| extrapolation_ratio(ms(age), 0, 100_000_000).unwrap();
        assert!((at(14) - 0.14).abs() < 1e-4 && (at(28) - 0.28).abs() < 1e-4);
        assert!(at(100) > 0.40 && at(240) <= 0.42);
        // Up to 28 ms between frames nothing changes.
        assert_eq!(
            extrapolation_ratio(ms(28), 0, 14_000_000),
            Some(1.0 + 0.5 * (1.0 - (-2.0f64).exp()) as f32)
        );
    }

    #[test]
    fn ratio_never_jumps_while_the_next_frame_is_late() {
        for interval_ms in [11u64, 22, 33, 66, 100, 250] {
            let interval = interval_ms * 1_000_000;
            let step = interval / 50;
            let mut last = 0.0f32;
            let mut max = 0.0f32;
            let mut age = step;
            while age < DEAD_FRAME_NS {
                let r = extrapolation_ratio(age, 0, interval as u32).expect("alive");
                // Never faster than real time, forward or (easing back over
                // 250 ms) backward beyond its own slope.
                let limit = 0.0201f32.max(1.5 * 1.5 * step as f32 / 250e6 + 1e-4);
                assert!((r - last).abs() <= limit, "{interval_ms} ms: {last} → {r}");
                if age <= STALE_FRAME_NS {
                    assert!(r >= last, "{interval_ms} ms: went back at {age}");
                }
                max = max.max(r);
                last = r;
                age += step;
            }
            assert!(max <= 1.5, "{interval_ms} ms: {max}");
            assert!(last < 0.05, "{interval_ms} ms: ends at {last}");
            assert_eq!(extrapolation_ratio(DEAD_FRAME_NS, 0, interval as u32), None);
        }
    }

    #[test]
    fn counters_follow_telemetry_buckets() {
        let mut counters = SswCounters::default();
        counters.record(Decision::PresentReal);
        counters.record(Decision::Synthesize { ratio: 0.5 });
        counters.record(Decision::Synthesize { ratio: 1.2 });
        counters.record(Decision::FollowHead(SkipReason::PrevMismatch));
        counters.record(Decision::Repeat(SkipReason::Disabled));
        counters.record(Decision::Repeat(SkipReason::Keyframe));
        counters.record(Decision::Repeat(SkipReason::ReferenceSpace));
        counters.record(Decision::Repeat(SkipReason::NoField));
        counters.note_late_field();
        counters.note_chunk_rejected();
        assert_eq!(
            counters,
            SswCounters {
                synth_frames: 3,
                synth_extended: 1,
                synth_head_only: 1,
                real_frames: 1,
                skip_no_field: 1,
                skip_revision: 2,
                late_field: 1,
                chunks_rejected: 1,
                ..SswCounters::default()
            }
        );
        let mut full = SswCounters {
            real_frames: u32::MAX,
            ..SswCounters::default()
        };
        full.record(Decision::PresentReal);
        assert_eq!(full.real_frames, u32::MAX);
    }
}
