//! Causal, single-swing gait planner. A change of world origin is handled
//! by BodyEstimator, never inferred from the distance to a stale ankle.
use super::*;
use crate::pelvis::FLOOR_HIPS_MAX_SPINE;
use crate::rhythm::{Rhythm, RhythmSample};

#[derive(Clone, Debug, Default)]
pub(super) struct Planner {
    pub(super) mode: GaitMode,
    pub(super) hands: [Option<Vec3>; 2],
    pub(super) head: Option<(Transform, crate::MotionHints)>,
    calibrating: bool,
    observer: Rhythm,
    moving: f32,
    speed_envelope: f32,
    pub(super) period: f32,
    correction: f32,
    needed: f32,
    velocity: Vec3,
    acceleration: Vec3,
    pub(super) locked: bool,
    pub(super) limited: bool,
}

#[derive(Clone, Copy)]
pub(super) struct Proposal {
    pub(super) side: usize,
    pub(super) reason: GaitReason,
    velocity: Vec3,
    pub(super) period: f32,
    duration: f32,
    narrow: bool,
}

const MIN_SWING: f32 = 0.125;
const MAX_MEAN_SPEED: f32 = 3.48;
const REACH_TOLERANCE: f32 = 1.05;
/// How fast the hips follow what the legs need to reach, how long they
/// remember it and the share they keep of it meanwhile.
const DROP_TAU_S: f32 = 0.07;
const WALK_LOW_TAU_S: f32 = 0.60;
const WALK_LOW: f32 = 0.60;
/// The leg gives this much (pelvis tilt, heel) before the hips go down.
const LEG_GIVE: f32 = 1.015;

impl Locomotion {
    pub(crate) fn prepare_gait(
        &mut self,
        mode: GaitMode,
        hands: [Option<Vec3>; 2],
        calibrating: bool,
        head: Option<(Transform, crate::MotionHints)>,
    ) {
        self.dynamic.mode = mode;
        self.dynamic.head = head;
        // The rhythm observer and the GRU must agree on hand availability.
        self.dynamic.hands = if let Some((_, hints)) = head {
            [0, 1].map(|i| hands[i].filter(|_| hints.tracked_hands[i]))
        } else {
            hands
        };
        self.dynamic.calibrating = calibrating;
    }

    pub(crate) fn interrupt_gait(&mut self) {
        self.hybrid = None;
        self.last_neck = None;
        self.last_c1_y = None;
        self.vertical = 0.0;
        self.velocity = Vec3::ZERO;
        self.dynamic.observer = Rhythm::default();
        self.dynamic.moving = 0.0;
        self.dynamic.speed_envelope = 0.0;
        self.dynamic.velocity = Vec3::ZERO;
        self.dynamic.acceleration = Vec3::ZERO;
        self.diagnostics = GaitDiagnostics {
            reason: GaitReason::Reset,
            ..Default::default()
        };
    }

    /// Keep the measured neck fixed. Spend only the available spine slack
    /// and filter the correction before solving knees. Never move a stance foot.
    pub(crate) fn finish_gait(
        &mut self,
        torso: &mut Torso,
        feet: &Feet,
        cal: &Calibration,
        dt: f32,
    ) {
        let p = &cal.proportions;
        let leg = p.leg_length().max(0.1);
        if self.dynamic.mode == GaitMode::Hybrid {
            if let Some(state) = &self.hybrid {
                state.align_pelvis(torso);
            }
        }
        if self.dynamic.mode != GaitMode::Original {
            let mut drop = 0.0f32;
            if !self.dynamic.locked {
                for (i, foot) in feet.iter().enumerate() {
                    let d = hip_joint(torso, cal, i) - foot.transform.position;
                    let leg = leg * LEG_GIVE;
                    let vertical = (leg * leg - d.horizontal().length_squared())
                        .max(0.0)
                        .sqrt();
                    drop = drop.max(d.y - vertical);
                }
            }
            let available = spine_slack(torso, cal);
            let target = drop.min(available);
            // Walkers keep their knees a little bent all along: straightening
            // up between two long reaches would bob twice as much as they do.
            let needed = &mut self.dynamic.needed;
            *needed = target.max(*needed * (-dt / WALK_LOW_TAU_S).exp());
            let target = target.max(*needed * WALK_LOW);
            let c = &mut self.dynamic.correction;
            *c += (target - *c) * (1.0 - (-dt / DROP_TAU_S).exp());
            *c = c.min(available);
            if *c > 0.0 {
                torso.pelvis.position.y -= *c;
                let spine = torso.neck_base - torso.pelvis.position;
                torso.chest.position = torso.pelvis.position + spine * p.chest_along_spine;
                torso.spine_up = spine.normalize_or(torso.spine_up);
            }
        }
        let d = &mut self.diagnostics;
        d.reach =
            [0, 1].map(|i| hip_joint(torso, cal, i).distance(feet[i].transform.position) / leg);
        d.lag = ((feet[0].transform.position + feet[1].transform.position) * 0.5 - torso.support)
            .horizontal()
            .length();
        d.speed = self.velocity.length();
        d.weight_right = torso.weight_right;
        d.infeasible = (self.dynamic.mode != GaitMode::Original && self.dynamic.limited)
            || d.reach.iter().any(|&reach| reach > REACH_TOLERANCE);
    }

    pub(super) fn advance_dynamic(&mut self, frame: &Frame, posture: &PostureState, dt: f32) {
        let p = &frame.cal.proportions;
        let leg = p.leg_length();
        let torso = frame.torso;
        let speed = self.velocity.length();
        if dt == 0.0 {
            self.since_descent = DESCENT_LATCH_S;
        }
        let upright = posture.current == Posture::Standing
            && posture.is_settled()
            && !self.hold
            && !self.dynamic.calibrating
            && torso.hinge < 0.1
            && self.since_descent >= DESCENT_LATCH_S;

        // A runner ducking under an obstacle can still be travelling quickly.
        // Keep the feet moving if the neck has actually left the support area.
        let travelling = self.dynamic.mode == GaitMode::Hybrid
            && matches!(posture.current, Posture::Standing | Posture::Crouching)
            && posture.height_ratio > 0.62
            && !self.hold
            && !self.dynamic.calibrating
            && speed > 0.72 * leg
            && self.feet.is_some_and(|feet| {
                let centre = (feet[0].planted.position + feet[1].planted.position) * 0.5;
                speed > 1.50 * leg || (torso.c1 - centre).horizontal().length() > 0.34 * leg
            });
        let upright = upright || travelling;
        self.dynamic.locked = !upright;
        let cue = if upright && dt > 0.0 {
            self.dynamic
                .observer
                .update(torso.c1, self.dynamic.hands, frame.right(), leg, dt)
        } else {
            self.dynamic.observer = Rhythm::default();
            RhythmSample::default()
        };
        self.diagnostics.cadence_hz = cue.cadence_hz;
        self.diagnostics.rhythm_confidence = cue.rhythm_confidence;
        self.diagnostics.side_confidence = cue.side_confidence;
        if self.dynamic.mode == GaitMode::Hybrid {
            self.advance_hybrid(frame, posture, cue, upright, dt);
            return;
        }
        if dt == 0.0 {
            self.diagnostics.reason = GaitReason::Reset;
            return;
        }

        let motion = self.track_motion(frame, dt);
        if self.swing(frame, motion, dt) {
            return;
        }
        self.dynamic.limited = false;
        self.diagnostics.reason = GaitReason::Idle;
        // Always publish a frame in double support. At high speeds shorten
        // the exchange instead of stretching the stationary leg.
        let gap = LANDING_GAP_S * (1.0 - 0.74 * smoothstep((speed - 0.94) / 0.28));
        if !upright || self.since_landing < gap {
            return;
        }

        let feet = self
            .feet
            .expect("feet initialised in update")
            .map(|f| f.planted);
        let Some(plan) = self.propose(frame, posture, cue, motion, feet) else {
            return;
        };
        let (step, limited) = plan.choose(frame, feet, motion.braking);
        self.dynamic.period = plan.period;
        self.dynamic.limited = limited;
        self.diagnostics.reason = plan.reason;
        if let Some(feet) = self.feet.as_mut() {
            feet[plan.side].step = Some(step);
        }
        self.still_for = 0.0;
    }

    pub(super) fn track_motion(&mut self, frame: &Frame, dt: f32) -> Motion {
        let leg = frame.cal.proportions.leg_length();
        let speed = self.velocity.length();
        let upright = !self.dynamic.locked;
        self.since_landing += dt;
        if speed < STILL_SPEED {
            self.still_for += dt;
        } else {
            self.still_for = 0.0;
        }
        if speed > 0.18 * leg && upright {
            self.dynamic.moving += dt;
        } else {
            self.dynamic.moving = 0.0;
        }
        // The raw side velocity includes periodic transfer. Suppress it
        // during straight travel, but preserve genuine diagonal movement.
        let right = frame.right();
        let lateral = self.velocity.dot(right);
        let suppress = 1.0 - smoothstep((lateral.abs() / speed.max(0.01) - 0.18) / 0.30);
        let v = self.velocity - right * (lateral * suppress);
        let prev_v = self.dynamic.velocity;
        self.dynamic.velocity = v;
        let acceleration = &mut self.dynamic.acceleration;
        *acceleration = acceleration.lerp(
            ((v - prev_v) / dt).clamp_length(3.0),
            1.0 - (-dt / 0.08).exp(),
        );
        // The support velocity lags the ramp at take-off. Predict a short
        // continuation of the measured acceleration, only along travel.
        let direction = v.normalize_or(Vec3::ZERO);
        let boost =
            if self.dynamic.moving < 0.38 && upright && (speed < leg || self.since_landing > 0.6) {
                (acceleration.dot(direction) * 0.19).clamp(0.0, 0.65 * leg)
            } else {
                0.0
            };
        let envelope = &mut self.dynamic.speed_envelope;
        *envelope = speed.max(*envelope * (-dt / 0.75).exp());
        let braking =
            speed < *envelope * 0.93 && (prev_v - v).dot(v.normalize_or(Vec3::ZERO)) > 0.55 * dt;
        let narrow = self.dynamic.moving < 0.32 || (braking && self.dynamic.moving < 0.62);
        Motion {
            velocity: v,
            predicted: v + direction * boost,
            narrow,
            braking,
        }
    }

    /// A swing in progress must finish even if a posture blocks new steps.
    fn swing(&mut self, frame: &Frame, motion: Motion, dt: f32) -> bool {
        let upright = !self.dynamic.locked;
        let Motion {
            narrow, braking, ..
        } = motion;
        let feet = self.feet.as_mut().expect("feet initialised in update");
        let moving = feet
            .iter()
            .enumerate()
            .find_map(|(i, foot)| foot.step.map(|step| (i, step)));
        if let Some((i, mut step)) = moving {
            let reason = self.diagnostics.reason;
            let progress = step.progress();
            if matches!(
                reason,
                GaitReason::Walk | GaitReason::Lateral | GaitReason::Recovery
            ) && progress < if braking { 0.70 } else { RETARGET_UNTIL }
                && upright
            {
                let proposal = Proposal {
                    side: i,
                    reason,
                    velocity: motion.predicted,
                    period: self.dynamic.period,
                    duration: step.duration - step.elapsed,
                    narrow,
                };
                let other = feet[1 - i].planted.position;
                // Aim from the current support and facing each frame. The
                // initial estimate can become stale when rounding a turn.
                let to = proposal.target(frame, other, if braking { 0.16 } else { 0.5 });
                let a = 1.0 - (-dt / RETARGET_TAU_S).exp();
                let change = (to.position - step.to.position) * a;
                let limit = if step.fast { MAX_MEAN_SPEED } else { 2.78 } * step.duration;
                let adjust = if braking && change.dot(step.to.position - step.from.position) < 0.0 {
                    1.6
                } else if step.fast {
                    0.48
                } else {
                    1.4
                };
                step.to.position = step.from.position
                    + (step.to.position + change.clamp_length(dt * adjust) - step.from.position)
                        .clamp_length(limit);
                step.to.rotation = step.to.rotation.slerp(to.rotation, a);
            }
            step.elapsed += dt;
            if step.progress() >= 1.0 {
                feet[i].planted = step.to;
                feet[i].step = None;
                self.last_side = Some(i);
                self.since_landing = 0.0;
                self.steps_taken += 1;
            } else {
                feet[i].step = Some(step);
            }
            return true;
        }
        false
    }

    pub(super) fn propose(
        &self,
        frame: &Frame,
        posture: &PostureState,
        cue: RhythmSample,
        motion: Motion,
        feet: [Transform; 2],
    ) -> Option<Proposal> {
        let Motion {
            velocity: v,
            braking,
            narrow,
            ..
        } = motion;
        let torso = frame.torso;
        let leg = frame.cal.proportions.leg_length();
        let speed = self.velocity.length();
        let right = frame.right();
        let lateral = self.velocity.dot(right);
        let mid = (feet[0].position + feet[1].position) * 0.5;
        let drift = (torso.support - mid).horizontal();
        let errors = [0, 1].map(|i| {
            let rest = frame.rest(i, Vec3::ZERO);
            let offset = (rest.position - feet[i].position).horizontal().length();
            let angle = angle_diff(feet[i].rotation.robust_yaw(), rest.rotation.robust_yaw()).abs();
            (offset, angle)
        });
        let turning = errors.iter().any(|(_, a)| *a > TRIGGER_PIVOT_YAW);
        let continued = self.since_landing < 0.16 && self.last_side.is_some();
        let lateral_walk = lateral.abs() > LATERAL_SHARE * speed;
        let on_spot = self.dynamic.mode == GaitMode::DynamicInPlace
            && cue.in_place
            && speed < 0.29 * leg
            && drift.length() < 0.1 * leg
            && !turning;
        let descending = !continued
            && self.vertical < -0.075 * leg
            && self.vertical < -0.28 * speed
            && posture.height_ratio < 0.99;
        let translating = !descending
            && speed > 0.20 * leg
            && ((drift.length() > 0.051 * leg && self.dynamic.moving >= 0.08)
                || (continued && speed > 0.32 * leg && (!braking || drift.dot(v) > 0.0)));
        let reason = if on_spot {
            GaitReason::InPlace
        } else if drift.length() > 0.44 * leg {
            GaitReason::Recovery
        } else if translating {
            if lateral_walk {
                GaitReason::Lateral
            } else {
                GaitReason::Walk
            }
        } else if turning {
            GaitReason::Turn
        } else if self.still_for > SETTLE_AFTER_S
            && self.since_landing > SETTLE_GAP_S
            && errors
                .iter()
                .any(|e| e.0 > SETTLE_M * frame.scale || e.1 > SETTLE_YAW)
        {
            GaitReason::Settle
        } else {
            return None;
        };
        let travel = matches!(
            reason,
            GaitReason::Walk | GaitReason::Lateral | GaitReason::Recovery
        );
        let known = cue.cadence_hz > 0.0 && cue.rhythm_confidence >= 0.45;
        let free_period = (0.39 + 0.115 * speed / leg).min(0.54);
        let nominal = if known {
            cue.cadence_hz.recip()
        } else if cue.cadence_hz > 0.0 && cue.rhythm_confidence > 0.25 {
            // Only a peak has been observed. The first rising half-wave
            // includes the start-up ramp, so bound its influence.
            (0.84 / cue.cadence_hz).clamp(free_period, 0.69)
        } else {
            free_period
        };
        let predicted = if travel { v } else { Vec3::ZERO };
        // A reach-limited rhythm may require two or more contacts in an
        // observed beat. Keep lateral gathers short enough to clear the lead.
        let lateral_limit = 0.35 * leg / predicted.dot(right).abs().max(0.01);
        let stride = 0.96 - 0.19 * smoothstep((speed / leg - 1.72) / 0.37);
        let length_limit = stride * leg / predicted.length().max(0.01);
        let period = nominal
            .min(lateral_limit)
            .min(length_limit)
            .clamp(0.14, 0.80);
        let (i, duration) = if on_spot {
            if !known || cue.until_contact < 0.09 || cue.until_contact > period * 0.91 {
                return None;
            }
            let i = usize::from(cue.next_right);
            if self.last_side == Some(i) && self.since_landing < period * 1.4 {
                return None;
            }
            (i, cue.until_contact)
        } else if !travel {
            let score = |i: usize| errors[i].0 + errors[i].1 * leg * 0.45;
            (usize::from(score(1) > score(0)), 0.26)
        } else {
            let lead = usize::from(lateral > 0.0);
            let width = (feet[1].position - feet[0].position).dot(right);
            let i = if lateral_walk {
                if width > 2.0 * frame.half_width() + 0.03 * leg {
                    1 - lead
                } else {
                    lead
                }
            } else if let (true, Some(last)) = (continued, self.last_side) {
                1 - last
            } else if let Some(right) = self.dynamic.arm_phase(self.velocity, leg, self.vertical) {
                usize::from(right)
            } else if cue.side_confidence >= 0.45 {
                usize::from(cue.next_right)
            } else {
                // Double support only. Unload the foot opposite the weight
                // shift unless the other foot is substantially further behind.
                let load_bias = (0.5 - torso.weight_right) * leg * 0.45;
                usize::from(errors[1].0 + load_bias >= errors[0].0)
            };
            let remaining = if lateral_walk && narrow {
                // A first opening is deliberately narrow. Hand over early
                // while velocity is still catching up with acceleration.
                0.14
            } else if !continued && speed > leg * 0.78 && self.dynamic.moving < 0.2 {
                // Tracking started in motion. Close to mid-stance the next
                // contact is nearer than at the start of a rising half-wave.
                period
                    * if self.vertical > 0.045 * leg {
                        0.77
                    } else {
                        0.49
                    }
            } else if known && period >= nominal * 0.90 {
                let phase = if cue.until_contact < nominal * 0.24 {
                    cue.until_contact + nominal
                } else {
                    cue.until_contact
                };
                let free = period - self.since_landing;
                if continued {
                    free + (phase - free).clamp(-0.10, 0.10) * cue.rhythm_confidence
                } else {
                    phase.min(period)
                }
            } else if continued {
                period - self.since_landing
            } else {
                (period * 0.64).min(0.36)
            };
            (i, remaining.max(MIN_SWING))
        };
        Some(Proposal {
            side: i,
            reason,
            velocity: predicted,
            duration,
            period,
            narrow,
        })
    }
}

#[derive(Clone, Copy)]
pub(super) struct Motion {
    velocity: Vec3,
    predicted: Vec3,
    narrow: bool,
    pub(super) braking: bool,
}

impl Planner {
    // With tracking acquired mid-stride the gaze and the travel axis
    // can differ. Project an established arm swing onto the travel axis.
    fn arm_phase(&self, velocity: Vec3, leg: f32, vertical: f32) -> Option<bool> {
        let [Some(left), Some(right)] = self.hands else {
            return None;
        };
        let speed = velocity.length();
        if speed < 0.78 * leg || self.moving > 0.20 {
            return None;
        }
        let swing = (right - left).dot(velocity) / speed;
        (swing.abs() > 0.055 * leg && swing.abs() < 0.8 * leg)
            .then_some((swing > 0.0) == (vertical > 0.045 * leg))
    }
}

fn spine_slack(torso: &Torso, cal: &Calibration) -> f32 {
    let p = &cal.proportions;
    let spine = torso.neck_base - torso.pelvis.position;
    let max = p.spine_length * FLOOR_HIPS_MAX_SPINE;
    ((max * max - spine.horizontal().length_squared())
        .max(0.0)
        .sqrt()
        - spine.y)
        .clamp(0.0, p.leg_length() * 0.085)
}

impl Proposal {
    fn target(self, frame: &Frame, other: Vec3, lead: f32) -> Transform {
        let leg = frame.cal.proportions.leg_length();
        let right = frame.right();
        let side = SIDES[self.side];
        let travel = self.velocity.dot(right).abs() * self.period;
        let min = if self.reason == GaitReason::Walk {
            (MIN_FEET_GAP_M * frame.scale).min(frame.half_width() * 1.8)
        } else {
            (0.095 * leg).min(frame.half_width() * 1.3)
        };
        let width = frame.half_width().max((min + travel) * 0.5);
        let forward = self.velocity * (self.duration + self.period * lead * frame.step_scale);
        let mut to = frame.rest(
            self.side,
            forward + right * (side * (width - frame.half_width())),
        );
        let gap = (to.position - other).dot(right) * side;
        let max = if self.narrow {
            2.0 * frame.half_width() + MAX_OPEN_M * frame.scale
        } else {
            2.0 * frame.half_width() + 0.62 * leg
        };
        to.position += right * (side * (gap.clamp(min, max) - gap));
        to
    }

    /// Search a fixed number of alternatives. Score the planted leg through
    /// landing, then the new support through the following weight transfer.
    pub(super) fn choose(self, frame: &Frame, feet: [Transform; 2], braking: bool) -> (Step, bool) {
        let i = self.side;
        let from = feet[i];
        let other = feet[1 - i].position;
        let leg = frame.cal.proportions.leg_length();
        let drop = spine_slack(frame.torso, frame.cal);
        let hips = [0, 1].map(|j| hip_joint(frame.torso, frame.cal, j) - Vec3::UP * drop);
        let mut best = None;
        let lead = if braking { 0.16 } else { 0.5 };
        for (scale, anticipation) in [
            (1.0, lead),
            (0.82, lead),
            (1.0, lead * 0.65),
            (0.72, lead * 0.65),
        ] {
            let duration = (self.duration * scale).max(MIN_SWING);
            let plan = Self { duration, ..self };
            let mut to = plan.target(frame, other, anticipation);
            if self.reason == GaitReason::InPlace {
                to = from;
            }
            let dist = from.position.distance(to.position);
            let duration = duration
                .max(dist / MAX_MEAN_SPEED)
                .max(from.rotation.angle_to(to.rotation) / 7.0);
            let lift = leg
                * if self.reason == GaitReason::InPlace {
                    0.095
                } else {
                    0.045 + 0.049 * (dist / leg).min(1.0)
                };
            let mut step = Step {
                sample: None,
                fast: dist / duration > 2.70 || self.velocity.length() > 1.10,
                from,
                to,
                duration,
                lift,
                elapsed: 0.0,
            };
            let mut excess = 0.0f32;
            // A negative radicand means even a vertical leg cannot reach.
            let error = |j: usize, foot: Vec3, t: f32| {
                let d = hips[j] + self.velocity * t - foot;
                let r2 = leg * leg - d.y * d.y;
                let radial = d.horizontal().length() - r2.max(0.0).sqrt();
                (radial.max(0.0) + (-r2).max(0.0).sqrt()) / leg
            };
            for phase in [0.0, 0.5, 1.0] {
                step.elapsed = duration * phase;
                excess = excess.max(error(1 - i, other, step.elapsed)).max(error(
                    i,
                    step.pose().position,
                    step.elapsed,
                ));
            }
            excess = excess.max(error(i, to.position, duration + self.period));
            step.elapsed = 0.0;
            // Projected reach is uncertain, especially through turns.
            // Penalise excess without forcing a sudden cadence change.
            let cost = 0.6 * excess
                + (duration - self.duration).abs()
                + (lead - anticipation).abs() * 0.22
                + 0.01 * dist / duration;
            if best.is_none_or(|(score, _, _)| cost < score) {
                best = Some((cost, step, excess > 0.0));
            }
            if excess == 0.0 {
                break;
            }
        }
        let (_, step, limited) = best.expect("fixed 4-candidate search always produces a step");
        (step, limited)
    }
}
