//! Closed-loop swing control for estimated trackers. The network never
//! writes a planted foot. At most one swing can be in progress.
use super::predictor::{Estimate, Predictor};
use super::*;
use crate::rhythm::RhythmSample;

/// Least distance ahead of the hips a moving foot lands, leg lengths.
const LAND_AHEAD: f32 = 0.12;
/// The swinging foot is no further behind than this at its start, and has
/// passed the hips after this long.
const LATE_FROM: f32 = -0.52;
const LATE_SWING_S: f32 = 0.66;
/// Above this speed (leg lengths per second) with less than this share of it
/// forwards, the walk is oblique.
const OBLIQUE_SPEED: f32 = 0.35;
const OBLIQUE_SHARE: f32 = 0.87;
const OBLIQUE_S: f32 = 0.45;
/// Still this long, a foot further off than this (metres at the reference
/// height) or turned more than this goes home.
const SETTLE_QUIET_S: f32 = 0.40;
const SETTLE_AWAY_M: f32 = 0.13;
const SETTLE_TURN: f32 = 26.0 * DEG;
/// Feet closer together than this do too.
const SETTLE_GAP_M: f32 = 0.10;

#[derive(Clone, Debug)]
pub(super) struct Controller {
    predictor: Predictor,
    since: [f32; 2],
    turn_time: f32,
    yaw_offset: f32,
    quiet: f32,
    traverse: f32,
    /// Seconds walking obliquely.
    oblique: f32,
    /// Signed speed at lift-off of the preceding rhythmic side step.
    last_lateral: f32,
    bob: f32,
    pitch: f32,
    nod: f32,
    loading: f32,
    filtered: [Vec3; 2],
}

/// What the walk is doing in this frame.
#[derive(Clone, Copy)]
struct Pace {
    velocity: Vec3,
    cue: RhythmSample,
    dt: f32,
}

fn velocity_share(velocity: Vec3, along: Vec3) -> f32 {
    velocity.normalize_or(along).dot(along)
}

impl Controller {
    fn new() -> Self {
        Self {
            predictor: Predictor::new(),
            since: [1.0; 2],
            turn_time: 0.0,
            yaw_offset: 0.0,
            quiet: 0.0,
            traverse: 0.0,
            oblique: 0.0,
            last_lateral: 0.0,
            bob: 0.0,
            pitch: 0.0,
            nod: 0.0,
            loading: 0.0,
            filtered: [Vec3::ZERO; 2],
        }
    }

    fn observe(
        &mut self,
        frame: &Frame,
        yaw: f32,
        measured: [Option<Vec3>; 2],
        upright: bool,
        dt: f32,
    ) {
        if !upright || dt > 0.10 {
            self.predictor = Predictor::new();
            self.turn_time = 0.0;
            self.bob = 0.0;
            self.loading = 0.0;
            self.traverse = 0.0;
            self.last_lateral = 0.0;
        } else {
            self.predictor.observe(frame, yaw, measured, dt);
        }
        for (i, p) in self.predictor.feet.iter().enumerate() {
            self.since[i] += dt;
            let mut prediction = p.now.lerp(p.ahead, 0.46);
            // The forecast contains a landing position on the floor,
            // not a second measurement of current ankle height.
            prediction.y = p.now.y;
            self.filtered[i] = if self.predictor.age <= dt {
                prediction
            } else {
                self.filtered[i].lerp(prediction, 1.0 - (-dt / 0.024).exp())
            };
        }
    }

    /// Blend only after the history warms up. Use the same heading for
    /// swing clearance and for the actual hip joints used by knee IK.
    fn track_pelvis(&mut self, frame: &Frame, across: Vec3, planted: bool, speed: f32, dt: f32) {
        let leg = frame.cal.proportions.leg_length();
        let pelvis_yaw = frame.torso.pelvis.rotation.robust_yaw();
        let offset = self.predictor.pelvis_yaw.map_or(0.0, |yaw| {
            let delta = angle_diff(pelvis_yaw, yaw);
            let weight =
                smoothstep((speed / leg - 0.10) / 0.45) * smoothstep(self.predictor.age / 0.25);
            weight * delta.clamp(-0.78, 0.78)
        });
        // With two supports the pelvis cannot follow a glance so far
        // that it rotates through the line between the ankles.
        // When tracking pauses, decay the last correction at the same
        // bounded rate instead of snapping the waist back to the torso.
        let offset = if self.predictor.age > 0.0 && planted && across.length() > leg * 0.07 {
            let axis = (-across.z).atan2(across.x);
            let twist = angle_diff(axis, pelvis_yaw + offset);
            let bound = (0.045 * leg / across.length()).acos();
            (offset + twist.clamp(-bound, bound) - twist).clamp(-0.78, 0.78)
        } else {
            offset
        };
        let change = (offset - self.yaw_offset) * (1.0 - (-dt / 0.08).exp());
        self.yaw_offset += change.clamp(-dt * 2.40, dt * 2.40);
    }

    pub(super) fn align_pelvis(&self, torso: &mut Torso) {
        torso.pelvis.rotation = Quat::from_yaw(self.yaw_offset) * torso.pelvis.rotation;
        torso.yaw = angle_diff(0.0, torso.yaw + self.yaw_offset);
    }

    fn in_place(
        &mut self,
        transfer: f32,
        [lateral, vertical]: [f32; 2],
        arm_swing: Option<f32>,
        cue: RhythmSample,
        since_landing: f32,
        dt: f32,
    ) -> Option<(usize, f32)> {
        // Arm reversal corroborates the very first transfer, before the
        // rhythm observer can see a complete rise and fall. Track the signed
        // time loading the stance side. A hand loss cancels this hint.
        let sign = transfer.signum();
        let arms = arm_swing.unwrap_or(0.0);
        self.loading = if transfer.abs() < 0.01 || arm_swing.is_none() {
            0.0
        } else if self.loading * sign > 0.0 || (arms * sign > 0.07 && lateral * sign > 0.0) {
            sign * ((sign * self.loading).max(0.0) + dt)
        } else {
            0.0
        };
        let first = since_landing > 0.85
            && cue.rhythm_confidence < 0.45
            && (0.12..0.45).contains(&self.loading.abs())
            && sign * arms < -0.06
            && sign * lateral < 0.0
            && vertical < -0.025;
        // Only accept a provisional beat when the measured weight shift
        // agrees with its predicted side. Returning to neutral is not a step.
        let early = (0.30..0.45).contains(&cue.rhythm_confidence);
        let timed = (transfer < 0.0) == cue.next_right
            && (early || (cue.in_place && cue.rhythm_confidence >= 0.60))
            && cue.side_confidence >= 0.45
            && cue.until_contact > 0.14
            && cue.until_contact < 0.55;
        if self.nod < 1.4 && transfer.abs() > 0.015 && (first || timed) {
            let i = usize::from(transfer < 0.0);
            if self.since[i] > 0.55 {
                let duration = if timed {
                    cue.until_contact
                } else {
                    // The filtered lateral velocity reverses after the peak.
                    (self.loading.abs() - 0.5 * VELOCITY_TAU_S).clamp(0.14, 0.32)
                };
                return Some((i, duration));
            }
        }
        None
    }

    /// Standing still, brings home the foot that is furthest off or turned
    /// away: the network only knows the steps of people going somewhere.
    fn settle(&self, frame: &Frame, feet: &[Foot; 2], since_landing: f32) -> Option<usize> {
        if self.quiet < SETTLE_QUIET_S || since_landing < SETTLE_GAP_S {
            return None;
        }
        let off = [0, 1].map(|i| {
            let rest = frame.rest(i, Vec3::ZERO);
            let foot = feet[i].planted;
            let away = (rest.position - foot.position).horizontal().length() / frame.scale;
            let turn = angle_diff(foot.rotation.robust_yaw(), rest.rotation.robust_yaw()).abs();
            (away / SETTLE_AWAY_M).max(turn / SETTLE_TURN)
        });
        let i = usize::from(off[1] > off[0]);
        let gap = (feet[1].planted.position - feet[0].planted.position).dot(frame.right());
        (off[i] > 1.0 || gap < SETTLE_GAP_M * frame.scale).then_some(i)
    }

    fn lateral_step(
        &mut self,
        frame: &Frame,
        feet: &[Foot; 2],
        velocity: Vec3,
        since_landing: f32,
        cue: RhythmSample,
    ) -> (usize, Step) {
        let lateral = velocity.dot(frame.right());
        let leg = frame.cal.proportions.leg_length();
        let lead = usize::from(lateral > 0.0);
        // The neck speeds up and slows down over the two weight transfers.
        // Averaging opposite phases avoids shortening every second step.
        let paired = since_landing < 0.24 && self.last_lateral * lateral > 0.0;
        let rhythmic = paired
            || ((self.bob > 0.045 || cue.rhythm_confidence > 0.30) && lateral.abs() > 0.38 * leg);
        let travel = if paired {
            0.5 * (self.last_lateral + lateral)
        } else {
            lateral
        };
        self.last_lateral = if rhythmic { lateral } else { 0.0 };
        let width = (feet[1].planted.position - feet[0].planted.position).dot(frame.right());
        let i = if width > 2.0 * frame.half_width() + 0.03 * leg {
            1 - lead
        } else {
            lead
        };
        let beat = if cue.rhythm_confidence > 0.28 && cue.cadence_hz > 0.0 {
            (1.0 / cue.cadence_hz).clamp(0.35, 0.8)
        } else {
            0.56
        };
        // Reserve double support even when the measured beat would
        // require more than one comfortable leg opening per stride.
        let stride = if rhythmic {
            0.52
        } else if self.bob < 0.10 && cue.rhythm_confidence < 0.30 {
            0.22
        } else {
            0.405
        };
        let period = beat.min(stride * leg / travel.abs()).max(0.15);
        let until =
            if cue.rhythm_confidence >= 0.34 && cue.cadence_hz > 0.0 && beat <= period * 1.20 {
                // Lock to the closest observed beat when cadence first settles.
                // If that beat is already too near, the next one may be a better
                // fit. Bound the change each swing to keep motion continuous.
                let nominal = (period - since_landing).max(0.0);
                let error = cue.until_contact - nominal;
                let phase = if cue.side_confidence > 0.45
                    && cue.next_right == (i == 1)
                    && cue.until_contact > 0.15
                {
                    error
                } else {
                    error - (error / beat).round() * beat
                };
                // The support foot is farther behind when opening. Let the gather
                // absorb positive timing error instead of stretching the stance leg.
                let extra = if i == lead { 0.035 } else { 0.145 };
                nominal + phase.clamp(-0.19, extra)
            } else if since_landing > 0.24 {
                let delay = (self.traverse.abs() - 0.16).clamp(0.0, 0.10);
                (period * if rhythmic { 0.425 } else { 0.50 } - delay).max(0.145)
            } else if cue.rhythm_confidence > 0.28
                && cue.until_contact > period * 0.48
                && cue.until_contact < period * if rhythmic { 1.24 } else { 1.08 }
            {
                cue.until_contact
            } else {
                period - since_landing
            };
        let until = until.max(0.125);
        let from = feet[i].planted;
        let offset = velocity * (until + period * 0.44) * frame.step_scale;
        let mut to = frame.rest(i, offset);
        let outward = frame.right() * SIDES[i];
        if rhythmic {
            // At the opening the lead foot must support another full beat
            // of travel. The gather finishes close to the projected centre.
            // Compensate for velocity filter lag on the initial opening.
            let center = frame.torso.c1 + frame.right() * (travel * until);
            let ahead = if i == lead {
                (travel.abs() * period * frame.step_scale).min(0.515 * leg)
            } else {
                0.0
            };
            let desired = 0.055 * leg
                + ahead
                + if !paired && i == lead {
                    0.115 * leg
                } else {
                    0.0
                };
            to.position += outward * (desired - (to.position - center).dot(outward));
        }
        let width = (to.position - feet[1 - i].planted.position).dot(outward);
        let min = 0.095 * leg;
        let max = if rhythmic { 1.20 } else { 0.93 } * leg;
        to.position += outward * (width.clamp(min, max) - width);
        let duration = until
            .max(from.position.distance(to.position) / 3.34)
            .max(from.rotation.angle_to(to.rotation) / 6.0);

        (
            i,
            Step {
                sample: None,
                from,
                to,
                elapsed: 0.0,
                duration,
                lift: 0.061 * leg,
                fast: true,
            },
        )
    }
}

impl Locomotion {
    pub(super) fn advance_hybrid(
        &mut self,
        frame: &Frame,
        posture: &PostureState,
        cue: RhythmSample,
        upright: bool,
        dt: f32,
    ) {
        let Some((head, hints)) = self.dynamic.head else {
            return;
        };
        let hands = self.dynamic.hands;
        let yaw = head.rotation.robust_yaw();
        let motion_seen = (dt > 0.0).then(|| self.track_motion(frame, dt));
        let feet = self.feet.as_mut().expect("feet initialized");
        let state = self
            .hybrid
            .get_or_insert_with(|| Box::new(Controller::new()));
        let leg = frame.cal.proportions.leg_length();
        let speed = self.velocity.length();
        let moving = speed > 0.22 * leg;
        let motion = hints
            .head_velocity
            .filter(|v| v.is_finite())
            .map_or(speed, |v| v.horizontal().length().min(speed + 0.35 * leg));
        state.observe(frame, yaw, hands, upright, dt);
        let preds = state.predictor.feet;
        let across = (feet[1].planted.position - feet[0].planted.position).horizontal();
        state.track_pelvis(
            frame,
            across,
            feet.iter().all(|f| f.step.is_none()),
            speed,
            dt,
        );
        let mut adjusted = *frame.torso;
        state.align_pelvis(&mut adjusted);
        let frame = &Frame {
            torso: &adjusted,
            ..*frame
        };
        if dt == 0.0 {
            self.diagnostics.reason = GaitReason::Reset;
            return;
        }
        // A vigorous nod can produce a neck dip, even during a weight shift.
        // Reject recent pitch motion, without penalizing a steady downwards gaze.
        let pitch = head.rotation.forward().y;
        state.nod = if state.predictor.age > dt {
            (state.nod * (-dt / 0.24).exp()).max((pitch - state.pitch).abs() / dt)
        } else {
            0.0
        };
        state.pitch = pitch;

        state.quiet = if moving || motion > 0.24 * leg {
            0.0
        } else {
            state.quiet + dt
        };
        let turning = [0, 1].map(|i| {
            let angle = feet[i].planted.rotation.robust_yaw() + SIDES[i] * TOE_OUT;
            angle_diff(angle, yaw)
                .abs()
                .min(angle_diff(angle, frame.torso.stance_yaw).abs())
        });
        let turn = usize::from(turning[1] > turning[0]);
        state.turn_time = if turning[turn] > 45.0 * DEG {
            state.turn_time + dt
        } else {
            0.0
        };
        let ahead = velocity_share(self.velocity, frame.forward());
        state.oblique = if speed > OBLIQUE_SPEED * leg && ahead < OBLIQUE_SHARE {
            (state.oblique + dt).min(2.0 * OBLIQUE_S)
        } else {
            (state.oblique - dt).max(0.0)
        };
        let lateral = self.velocity.dot(frame.right());
        let cross = lateral.abs() > 0.80 * speed;
        state.traverse = if upright && cross && speed > 0.13 * leg {
            if state.traverse * lateral < 0.0 {
                state.last_lateral = 0.0;
                0.0
            } else {
                state.traverse + dt * lateral.signum()
            }
        } else {
            0.0
        };
        state.bob = (state.bob * (-dt / 0.36).exp()).max(self.vertical.abs() / leg);
        if let Some((i, mut step)) = feet
            .iter()
            .enumerate()
            .find_map(|(i, f)| f.step.map(|step| (i, step)))
        {
            if step.sample.is_some() {
                step.fast = speed > (leg * 1.86).max(1.55);
                let trailing = (frame.torso.support - feet[1 - i].planted.position).horizontal();
                if step.fast
                    && step.elapsed > 0.125
                    && trailing.length() > 0.73 * leg
                    && trailing.dot(self.velocity) > 0.0
                {
                    step.duration = step.duration.min(step.elapsed + 0.065);
                }
                // The leg on the floor does not wait for a slow swing either.
                let hurry = smoothstep((speed / leg - 0.6) / 0.9);
                if step.elapsed > 0.20
                    && trailing.length() > (0.46 + 0.27 * hurry) * leg
                    && trailing.dot(self.velocity) > 0.0
                {
                    step.duration = step.duration.min(step.elapsed + 0.10);
                }
            }
            let landing = if step.sample.is_none() {
                step.elapsed += dt;
                step.elapsed >= step.duration
            } else {
                let valid = upright && state.predictor.age > 0.0;
                let target = valid.then_some(Estimate {
                    now: state.filtered[i],
                    ..preds[i]
                });
                step.advance_prediction(
                    frame,
                    i,
                    feet[1 - i].planted.position,
                    target,
                    Pace {
                        velocity: self.velocity,
                        cue,
                        dt,
                    },
                )
            };
            if landing {
                feet[i].step = None;
                feet[i].planted = step.to;
                self.last_side = Some(i);
                self.since_landing = 0.0;
                state.since[i] = 0.0;
                self.steps_taken += 1;
            } else {
                feet[i].step = Some(step);
            }
            return;
        }
        if self.since_landing > 0.24 {
            state.last_lateral = 0.0;
        }
        self.diagnostics.reason = GaitReason::Idle;
        let gap = if speed > leg { 0.014 } else { 0.034 };
        if !upright || state.predictor.age < 0.065 || self.since_landing < gap {
            return;
        }
        let mid = (feet[0].planted.position + feet[1].planted.position) * 0.5;
        let shift = (frame.torso.c1 - mid).horizontal();
        let drift = shift.length() / leg;
        let transfer = shift.dot(frame.right()) / leg;
        let sway = drift < 0.07 && speed < 0.42 * leg && state.traverse.abs() < 0.40;
        let arm_swing = hands[0]
            .zip(hands[1])
            .map(|(l, r)| (l - r).dot(frame.forward()) / leg);
        if let Some((i, duration)) = state.in_place(
            if sway { transfer } else { 0.0 },
            [lateral / leg, self.vertical / leg],
            arm_swing,
            cue,
            self.since_landing,
            dt,
        ) {
            let from = feet[i].planted;
            state.loading = 0.0;
            state.last_lateral = 0.0;
            feet[i].step = Some(Step {
                sample: None,
                from,
                to: from,
                elapsed: 0.0,
                duration,
                lift: 0.08 * leg,
                fast: false,
            });
            self.diagnostics.reason = GaitReason::InPlace;
            return;
        }
        // The network has mostly seen people walk forwards. Across that, the
        // rules place the feet better.
        if state.oblique > OBLIQUE_S {
            let planted = feet.map(|f| f.planted);
            let motion = motion_seen.expect("dt is positive here");
            if let Some(plan) = self.propose(frame, posture, cue, motion, planted) {
                let (step, limited) = plan.choose(frame, planted, motion.braking);
                self.dynamic.period = plan.period;
                self.dynamic.limited = limited;
                self.diagnostics.reason = plan.reason;
                if let Some(feet) = self.feet.as_mut() {
                    feet[plan.side].step = Some(step);
                }
            }
            return;
        }
        let velocity = self.velocity;
        let reach = [0, 1].map(|i| {
            (feet[i].planted.position - frame.torso.support)
                .horizontal()
                .length()
                / leg
        });
        let score = [0, 1].map(|i| {
            let p = preds[i];
            let displacement = (p.ahead - feet[i].planted.position).horizontal().length() / leg;
            let unloaded = if i == 0 {
                frame.torso.weight_right
            } else {
                1.0 - frame.torso.weight_right
            };
            let release = 1.0 - 0.60 * p.contact[1] - 0.40 * p.contact[0];
            release
                + 0.12 * unloaded
                + 0.32 * displacement.min(0.6)
                + 0.6 * (reach[i] - 0.44).max(0.0)
        });
        let side = usize::from(score[1] > score[0]);
        let lag = usize::from(reach[1] > reach[0]);
        let fast = speed > leg * 2.0;
        let recovery_gap = if fast { 0.12 } else { 0.27 };
        // If the support centre also lags, a release on the wrong side
        // would leave both feet behind the torso for a full swing.
        // Slowly nobody lets a leg trail as far as in a long stride.
        let hurry = smoothstep((speed / leg - 0.6) / 0.9);
        let far = 0.56 + 0.16 * hurry;
        let recover = (reach[lag] > far
            || (drift > 0.24 + 0.08 * hurry && reach[lag] > far - 0.14))
            && state.since[lag] > recovery_gap;
        // A single sideways velocity sample during a turn is ambiguous.
        // Require alignment with the hips or a sustained traverse.
        let aligned = lateral.abs() > speed * 0.985 && state.yaw_offset.abs() < 0.18;
        let sideways = state.traverse.abs() > 0.13
            && (aligned || state.traverse.abs() > 0.42)
            && ((speed < 0.90 * leg && (state.bob > 0.13 || cue.rhythm_confidence > 0.45))
                || (speed > 0.55 * leg && lateral.abs() > 0.94 * speed && state.bob > 0.045)
                || (state.last_lateral * lateral > 0.0
                    && self.since_landing < 0.24
                    && cue.rhythm_confidence > 0.28)
                || (state.traverse.abs() > 0.14
                    && lateral.abs() > speed * 0.95
                    && (speed > 0.68 * leg || (state.traverse.abs() > 0.40 && drift > 0.32))));
        // Don't predict another full opening at the end of a traverse.
        let stopping = self.since_landing < 0.24 && state.last_lateral.abs() > 2.8 * lateral.abs();
        if !stopping && !sway && sideways && (self.since_landing < 0.2 || drift > 0.05) {
            let (i, step) = state.lateral_step(frame, feet, velocity, self.since_landing, cue);
            self.diagnostics.reason = GaitReason::Lateral;
            feet[i].step = Some(step);
            return;
        }
        let translate = moving
            && (speed.max(motion) > 0.48 * leg
                || (score[side] > 0.85 && drift > 0.09)
                || drift > 0.25
                || (!sway && self.since_landing < 0.26)
                || (drift > 0.07 && state.bob > 0.125));

        let narrow = across.dot(frame.torso.pelvis.rotation.right()) < leg * 0.075;
        let pivot_needed = (narrow && turning[turn] > 0.45)
            || (state.turn_time > 0.26
                && (preds[turn].contact[1] < 0.55 || drift > 0.32 || turning[turn] > 2.05));
        let (i, reason) = if (translate || (state.quiet > 0.24 && drift > 0.28)) && recover {
            (lag, GaitReason::Recovery)
        } else if translate && score[side] > 0.71 && state.since[side] > 0.30 {
            (
                side,
                if lateral.abs() > speed * 0.72 {
                    GaitReason::Lateral
                } else {
                    GaitReason::Walk
                },
            )
        } else if state.quiet > 0.075 && pivot_needed {
            (turn, GaitReason::Turn)
        } else if let Some(i) = state.settle(frame, feet, self.since_landing) {
            (i, GaitReason::Settle)
        } else {
            return;
        };
        let from = feet[i].planted;
        let mut to = frame.rest(i, Vec3::ZERO);
        state.last_lateral = 0.0;
        state.loading = 0.0;
        let pivot = matches!(reason, GaitReason::Turn | GaitReason::Settle);
        if pivot {
            to = frame.keep_apart(i, to, feet[1 - i].planted.position);
            to.position = from.position + (to.position - from.position).clamp_length(leg * 0.52);
        } else {
            to.position = preds[i].ahead;
        }
        self.diagnostics.reason = reason;
        feet[i].step = Some(Step {
            sample: (!pivot).then_some(from),
            from,
            to,
            elapsed: 0.0,
            duration: if pivot {
                0.30f32.max(from.rotation.angle_to(to.rotation) / 6.0)
            } else {
                0.42
            },
            lift: 0.05 * leg,
            fast: false,
        });
    }
}

impl Step {
    // Use the rhythmic prediction only once repeated waves establish a period.
    fn update_landing(&mut self, q: [f32; 3], cue: RhythmSample, valid: bool) {
        if self.elapsed < 0.11
            || (q[1] < 0.54 && q[0] < 0.58 && self.duration > self.elapsed + 0.105)
        {
            self.duration = (self.elapsed + 0.22).min(0.68);
        }
        let steady = cue.rhythm_confidence > 0.78 && cue.until_contact < 0.16;
        if steady
            && self.elapsed > 0.20
            && cue.until_contact < 0.095
            && (q[1] > 0.20 || q[2] > 0.15)
        {
            self.duration = self.duration.min(self.elapsed + cue.until_contact);
        }
        if self.elapsed > 0.12 && (q[1] >= 0.56 || q[2] > 0.48) {
            let mut eta = if self.fast { 0.038 } else { 0.066 };
            if steady {
                eta += 0.84 * (cue.until_contact - eta);
            }
            self.duration = self.duration.min(self.elapsed + eta);
        }
        if !valid
            || (q[0] > 0.54
                && self.elapsed > 0.16
                && (cue.rhythm_confidence < 0.75 || cue.until_contact > 0.10))
        {
            self.duration = self.duration.min(self.elapsed + 0.017);
        }
    }

    /// Adjust time to contact as evidence arrives. A drop in tracking
    /// quality finishes the swing at the last reachable point.
    fn advance_prediction(
        &mut self,
        frame: &Frame,
        side: usize,
        other: Vec3,
        target: Option<Estimate>,
        Pace { velocity, cue, dt }: Pace,
    ) -> bool {
        self.elapsed += dt;
        let current = self.sample.unwrap_or(self.from);
        let p = &frame.cal.proportions;
        let leg = p.leg_length();
        let floor = frame.ankle_y();
        let q = target.unwrap_or_default().contact;
        let along = velocity.normalize_or(Vec3::ZERO);
        let going = smoothstep((velocity.length() / leg - 0.35) / 0.35);
        if let Some(estimate) = target {
            let mut aim = estimate.ahead;
            let mut delta = (aim - frame.torso.support).horizontal();
            // Going somewhere, a foot lands ahead of the body whatever the
            // direction: the network has mostly seen people walk forwards.
            let ahead = LAND_AHEAD * leg * going;
            delta += along * (ahead - delta.dot(along)).max(0.0);
            aim = frame.torso.support.horizontal()
                + (delta * frame.step_scale).clamp_length(leg * 0.74)
                + Vec3::UP * floor;
            self.to.position = aim;
            self.to.rotation = self.to.rotation.slerp(
                Quat::from_yaw(frame.torso.stance_yaw - SIDES[side] * TOE_OUT),
                1.0 - (-dt / 0.10).exp(),
            );
        }
        self.update_landing(q, cue, target.is_some());
        let mut goal = target.map_or(current.position, |p| p.now);
        // Nor does it hang behind when the network has not noticed the step.
        let late = (self.elapsed / LATE_SWING_S).min(1.0);
        let least = (LATE_FROM + (LAND_AHEAD - LATE_FROM) * smoothstep(late)) * leg;
        let behind = least - (goal - frame.torso.support).dot(along);
        goal += along * (behind * going).max(0.0);
        if late >= 1.0 && going > 0.5 {
            self.duration = self.duration.min(self.elapsed + 0.09);
        }
        let remaining = (self.duration - self.elapsed).max(0.0);
        let blend = 1.0 - smoothstep(remaining / 0.105);
        goal = goal.lerp(self.to.position, blend);
        let right = frame
            .torso
            .pelvis
            .rotation
            .right()
            .horizontal()
            .normalize_or(frame.right());
        let gap = (goal - other).dot(right) * SIDES[side];
        // Allow narrow strides, leaving extra clearance when a long
        // step could cross the pelvis midline as the torso turns.
        let spread = (goal - other).horizontal().length() / leg;
        let margin = (0.080 + 0.056 * smoothstep((spread - 0.22) / 0.40)) * leg;
        goal += right * (SIDES[side] * (margin - gap).max(0.0));
        // One foot stays planted. At running speeds the swinging leg
        // has to travel more than twice as fast as the torso.
        let max_speed = if self.fast { 7.2 } else { 4.18 };
        let horizontal = (goal - current.position)
            .horizontal()
            .clamp_length(dt * max_speed);
        let clearance = (goal.y - floor).clamp(0.044 * leg, 0.18 * leg);
        let elevation = clearance * (self.elapsed / 0.085).min(1.0) * (remaining / 0.09).min(1.0);
        let dy = (floor + elevation - current.position.y).clamp(-dt * 1.5, dt * 1.5);
        let mut position = current.position + horizontal + Vec3::UP * dy;
        let desired = self.to.rotation;
        let angle = current.rotation.angle_to(desired);
        let rotation = current
            .rotation
            .slerp(desired, (dt * 7.0 / angle.max(0.001)).min(1.0));
        if remaining == 0.0 && position.y <= floor + 0.0001 {
            position.y = floor;
            self.to = Transform::new(position, rotation);
            true
        } else {
            self.sample = Some(Transform::new(position, rotation));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_weight_transfer_needs_arm_reversal_without_nodding() {
        for sign in [-1.0, 1.0] {
            let mut state = Controller::new();
            let mut transfer = |arms: Option<f32>, nod: f32, direction: f32| {
                state.nod = nod;
                state.in_place(
                    sign * 0.03,
                    [sign * direction * 0.12, -0.08],
                    arms.map(|a| a * sign),
                    RhythmSample::default(),
                    1.0,
                    0.01,
                )
            };
            for _ in 0..20 {
                assert!(transfer(Some(0.2), 0.0, 1.0).is_none());
            }
            assert!(transfer(Some(0.2), 0.0, -1.0).is_none());
            assert!(transfer(Some(-0.2), 2.0, -1.0).is_none());
            let (swinging, _) = transfer(Some(-0.2), 0.0, -1.0).unwrap();
            assert_eq!(SIDES[swinging], -sign);
            assert!(transfer(None, 0.0, -1.0).is_none());
            assert!(transfer(Some(-0.2), 0.0, -1.0).is_none());
        }
    }
}
