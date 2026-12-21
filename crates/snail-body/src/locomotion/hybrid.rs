//! Closed-loop swing control for estimated trackers. The network never
//! writes a planted foot. At most one swing can be in progress.
use super::predictor::{Estimate, Predictor};
use super::*;
use crate::rhythm::RhythmSample;

#[derive(Clone, Debug)]
pub(super) struct Controller {
    predictor: Predictor,
    since: [f32; 2],
    turn_time: f32,
    quiet: f32,
    traverse: f32,
    bob: f32,
    filtered: [Vec3; 2],
}

impl Controller {
    fn new() -> Self {
        Self {
            predictor: Predictor::new(),
            since: [1.0; 2],
            turn_time: 0.0,
            quiet: 0.0,
            traverse: 0.0,
            bob: 0.0,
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
            self.traverse = 0.0;
        } else {
            self.predictor.observe(frame, yaw, measured, dt);
        }
        for (i, p) in self.predictor.feet.iter().enumerate() {
            self.since[i] += dt;
            let prediction = p.now.lerp(p.ahead, 0.46);
            self.filtered[i] = if self.predictor.age <= dt {
                prediction
            } else {
                self.filtered[i].lerp(prediction, 1.0 - (-dt / 0.024).exp())
            };
        }
    }

    fn lateral_step(
        &self,
        frame: &Frame,
        feet: &[Foot; 2],
        velocity: Vec3,
        since_landing: f32,
        cue: RhythmSample,
    ) -> (usize, Step) {
        let lateral = velocity.dot(frame.right());
        let leg = frame.cal.proportions.leg_length();
        let lead = usize::from(lateral > 0.0);
        let width = (feet[1].planted.position - feet[0].planted.position).dot(frame.right());
        let i = if width > 2.0 * frame.half_width() + 0.03 * leg {
            1 - lead
        } else {
            lead
        };
        let period = if cue.rhythm_confidence > 0.28 && cue.cadence_hz > 0.0 {
            (1.0 / cue.cadence_hz).clamp(0.35, 0.8)
        } else {
            0.56
        };
        // Reserve double support even when the measured beat would
        // require more than one comfortable leg opening per stride.
        let stride = if self.bob < 0.10 && cue.rhythm_confidence < 0.30 {
            0.22
        } else {
            0.405
        };
        let period = period.min(stride * leg / lateral.abs()).max(0.15);
        let until = if since_landing > 0.24 {
            (period * 0.50).max(0.145)
        } else if cue.rhythm_confidence > 0.28
            && cue.until_contact > period * 0.48
            && cue.until_contact < period * 1.08
        {
            cue.until_contact
        } else {
            period - since_landing
        };
        let from = feet[i].planted;
        let offset = velocity * (until + period * 0.44) * frame.step_scale;
        let mut to = frame.rest(i, offset);
        // The leading foot opens space for the whole next weight
        // transfer. The trailing foot gathers without passing it.
        let outward = frame.right() * SIDES[i];
        let width = (to.position - feet[1 - i].planted.position).dot(outward);
        let min = 0.095 * leg;
        to.position += outward * (width.clamp(min, 0.93 * leg) - width);
        let duration = until
            .max(0.125)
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
        source: Option<(Transform, crate::MotionHints)>,
        hands: [Option<Vec3>; 2],
        cue: RhythmSample,
        upright: bool,
        dt: f32,
    ) {
        let Some((head, hints)) = source else { return };
        let yaw = head.rotation.robust_yaw();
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
        if dt == 0.0 {
            self.diagnostics.reason = GaitReason::Reset;
            return;
        }
        self.since_landing += dt;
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
        state.turn_time = if turning[turn] > 62.0 * DEG {
            state.turn_time + dt
        } else {
            0.0
        };
        let lateral = self.velocity.dot(frame.right());
        let cross = lateral.abs() > 0.80 * speed;
        state.traverse = if upright && cross && speed > 0.13 * leg {
            if state.traverse * lateral < 0.0 {
                0.0
            } else {
                state.traverse + dt * lateral.signum()
            }
        } else {
            0.0
        };
        state.bob = (state.bob * (-dt / 0.36).exp()).max(self.vertical.abs() / leg);
        if let Some(i) = feet.iter().position(|f| f.step.is_some()) {
            let mut step = feet[i].step.unwrap();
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
                step.advance_prediction(frame, i, feet[1 - i].planted.position, target, cue, dt)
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
        self.diagnostics.reason = GaitReason::Idle;
        let gap = if speed > leg { 0.014 } else { 0.034 };
        if !upright || state.predictor.age < 0.065 || self.since_landing < gap {
            return;
        }
        if !moving
            && cue.in_place
            && cue.rhythm_confidence > 0.60
            && cue.side_confidence >= 0.45
            && cue.until_contact > 0.14
            && cue.until_contact < 0.55
        {
            let i = usize::from(cue.next_right);
            if state.since[i] > 0.55 {
                let from = feet[i].planted;
                feet[i].step = Some(Step {
                    sample: None,
                    from,
                    to: from,
                    elapsed: 0.0,
                    duration: cue.until_contact,
                    lift: 0.08 * leg,
                    fast: false,
                });
                self.diagnostics.reason = GaitReason::InPlace;
                return;
            }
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
            let release = 1.0 - 0.72 * p.contact[1] - 0.28 * p.contact[0];
            release
                + 0.12 * unloaded
                + 0.20 * displacement.min(0.6)
                + 0.6 * (reach[i] - 0.44).max(0.0)
        });
        let side = usize::from(score[1] > score[0]);
        let lag = usize::from(reach[1] > reach[0]);
        let fast = speed > leg * 2.0;
        let recovery_gap = if fast { 0.12 } else { 0.27 };
        let recover = reach[lag] > 0.72 && state.since[lag] > recovery_gap;
        let mid = (feet[0].planted.position + feet[1].planted.position) * 0.5;
        let drift = (frame.torso.c1 - mid).horizontal().length() / leg;
        // A lateral opening and gather share a cadence. With little net
        // travel the head can reverse briefly on each weight transfer.
        let sideways = state.traverse.abs() > 0.13
            && ((speed < 0.90 * leg && (state.bob > 0.13 || cue.rhythm_confidence > 0.45))
                || (state.traverse.abs() > 0.14
                    && lateral.abs() > speed * 0.95
                    && (speed > 0.68 * leg || (state.traverse.abs() > 0.40 && drift > 0.32))));
        if sideways && (self.since_landing < 0.2 || drift > 0.05) {
            let (i, step) = state.lateral_step(frame, feet, velocity, self.since_landing, cue);
            self.diagnostics.reason = GaitReason::Lateral;
            feet[i].step = Some(step);
            return;
        }
        let translate = moving
            && (speed.max(motion) > 0.68 * leg
                || drift > 0.32
                || self.since_landing < 0.26
                || (drift > 0.07 && state.bob > 0.125));

        let (i, reason) = if (translate || (state.quiet > 0.24 && drift > 0.28)) && recover {
            (lag, GaitReason::Recovery)
        } else if translate && score[side] > 0.68 && state.since[side] > 0.34 {
            (
                side,
                if velocity.dot(frame.right()).abs() > speed * 0.72 {
                    GaitReason::Lateral
                } else {
                    GaitReason::Walk
                },
            )
        } else if state.turn_time > 0.18 && state.quiet > 0.10 {
            (turn, GaitReason::Turn)
        } else {
            return;
        };
        let from = feet[i].planted;
        let mut to = frame.rest(i, Vec3::ZERO);
        let pivot = reason == GaitReason::Turn;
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
            let mut eta = 0.072;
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
        cue: RhythmSample,
        dt: f32,
    ) -> bool {
        self.elapsed += dt;
        let current = self.sample.unwrap_or(self.from);
        let p = &frame.cal.proportions;
        let leg = p.leg_length();
        let floor = frame.ankle_y();
        let q = target.unwrap_or_default().contact;
        if let Some(estimate) = target {
            let mut aim = estimate.ahead;
            let delta = (aim - frame.torso.support).horizontal();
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
        let remaining = (self.duration - self.elapsed).max(0.0);
        let mut goal = target.map_or(current.position, |p| p.now);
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
        let margin = (0.036 + 0.100 * smoothstep((spread - 0.22) / 0.40)) * leg;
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
