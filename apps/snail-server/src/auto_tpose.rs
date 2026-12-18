//! T-pose for VRChat's full-body calibration with the estimated trackers.
//!
//! When the user presses «Calibrate FBT» ([`crate::vrchat_log`]), VRChat hangs
//! the avatar in T-pose from the headset and waits for the user to copy it and
//! pull both triggers. The estimated trackers are ours, so nobody has to pose:
//!
//! 1. the trackers move to the estimator's own T-pose under the headset
//!    ([`snail_body::BodyEstimator::t_pose`]), following it like the avatar;
//! 2. both triggers are pulled for the game (that also covers «One Handed
//!    Calibration»), until its log shows that it bound the trackers;
//! 3. the trackers go back to the live estimate.
//!
//! The headset and the controller poses are never touched, only the triggers.
//! If VRChat does not answer after [`MAX_PRESSES`], everything is released and
//! the user can still confirm by hand.

use snail_body::math::smoothstep;
use snail_body::{Quat, TrackerPose, Transform, Vec3};
use snail_local_ipc::{touch_plus_buttons, TouchPlusControllerState};

/// Trackers in T-pose, triggers released, before the first pull.
const SETTLE_S: f64 = 0.8;
const PRESS_S: f64 = 0.25;
/// Wait for VRChat's log after each pull.
const ANSWER_S: f64 = 1.2;
pub const MAX_PRESSES: u8 = 3;
const BLEND_IN_S: f64 = 0.3;
const BLEND_OUT_S: f64 = 0.4;
/// A real trigger below this counts as released.
const RELEASED: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Phase {
    Settle,
    Press,
    Answer,
    Return,
}

/// How a run ended.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TPoseOutcome {
    /// VRChat bound its avatar to the T-pose.
    Calibrated,
    /// VRChat never answered.
    NoAnswer,
}

#[derive(Debug)]
struct Run {
    /// Tracker poses relative to the eyes, facing -Z.
    template: Vec<TrackerPose>,
    started_s: f64,
    phase: Phase,
    phase_since_s: f64,
    presses: u8,
    measured: bool,
}

/// The sequence; driven once per head sample.
#[derive(Debug, Default)]
pub struct AutoTPose {
    run: Option<Run>,
    /// Triggers still held from before: hidden from the game until released,
    /// so handing them back never clicks.
    hidden: [bool; 2],
}

impl AutoTPose {
    pub fn start(&mut self, template: Vec<TrackerPose>, time_s: f64) {
        if template.is_empty() {
            return;
        }
        self.run = Some(Run {
            template,
            started_s: time_s,
            phase: Phase::Settle,
            phase_since_s: time_s,
            presses: 0,
            measured: false,
        });
    }

    /// VRChat measured an avatar: the confirm, once the triggers were pulled.
    pub fn measured(&mut self) {
        if let Some(run) = &mut self.run {
            run.measured |= run.presses > 0;
        }
    }

    /// Back to the live estimate at once.
    pub fn cancel(&mut self) {
        self.run = None;
    }

    pub fn is_running(&self) -> bool {
        self.run.is_some()
    }

    /// Advances the sequence; the outcome is returned once.
    pub fn update(&mut self, time_s: f64) -> Option<TPoseOutcome> {
        let run = self.run.as_mut()?;
        let elapsed = time_s - run.phase_since_s;
        if !elapsed.is_finite() || elapsed < 0.0 {
            self.run = None;
            return None;
        }
        let (next, outcome) = match run.phase {
            Phase::Settle if elapsed >= SETTLE_S => (Phase::Press, None),
            Phase::Press if elapsed >= PRESS_S => (Phase::Answer, None),
            Phase::Answer if run.measured => (Phase::Return, Some(TPoseOutcome::Calibrated)),
            Phase::Answer if elapsed >= ANSWER_S && run.presses < MAX_PRESSES => {
                (Phase::Press, None)
            }
            Phase::Answer if elapsed >= ANSWER_S => (Phase::Return, Some(TPoseOutcome::NoAnswer)),
            Phase::Return if elapsed >= BLEND_OUT_S => {
                self.run = None;
                return None;
            }
            _ => return None,
        };
        if next == Phase::Press {
            run.presses += 1;
        }
        run.phase = next;
        run.phase_since_s = time_s;
        outcome
    }

    /// Replaces the trackers of `frame` with the T-pose under `head`.
    pub fn apply(&self, trackers: &mut Vec<TrackerPose>, head: &Transform, time_s: f64) {
        let Some(run) = &self.run else { return };
        let t_pose = match run.phase {
            Phase::Return => 1.0 - (time_s - run.phase_since_s) / BLEND_OUT_S,
            _ => (time_s - run.started_s) / BLEND_IN_S,
        };
        let weight = smoothstep(t_pose as f32);
        // Upright under the headset, as the avatar hangs from it.
        let under = Transform::new(head.position, Quat::from_yaw(head.rotation.robust_yaw()));
        *trackers = run
            .template
            .iter()
            .map(|t| {
                let target = under * t.pose;
                let pose =
                    trackers
                        .iter()
                        .find(|live| live.role == t.role)
                        .map_or(target, |live| {
                            Transform::new(
                                live.pose.position.lerp(target.position, weight),
                                live.pose.rotation.slerp(target.rotation, weight),
                            )
                        });
                TrackerPose {
                    role: t.role,
                    pose,
                    linear_velocity: Vec3::ZERO,
                    angular_velocity: Vec3::ZERO,
                    confidence: 1.0,
                    planted: false,
                }
            })
            .collect();
    }

    /// Takes the triggers over in what the game gets.
    pub fn filter_controllers(&mut self, controllers: &mut [TouchPlusControllerState; 2]) {
        let phase = self.run.as_ref().map(|run| run.phase);
        for (controller, hidden) in controllers.iter_mut().zip(&mut self.hidden) {
            match phase {
                Some(Phase::Press) => {
                    *hidden = true;
                    set_trigger(controller, true);
                }
                Some(Phase::Settle | Phase::Answer) => {
                    *hidden = true;
                    set_trigger(controller, false);
                }
                Some(Phase::Return) | None => {
                    *hidden &= controller.connected && controller.trigger >= RELEASED;
                    if *hidden {
                        set_trigger(controller, false);
                    }
                }
            }
        }
    }
}

fn set_trigger(controller: &mut TouchPlusControllerState, pulled: bool) {
    if !controller.connected {
        return;
    }
    let bit = touch_plus_buttons::TRIGGER_CLICK;
    if pulled {
        controller.trigger = 1.0;
        controller.buttons_pressed |= bit;
        controller.buttons_touched |= bit;
    } else {
        controller.trigger = 0.0;
        controller.buttons_pressed &= !bit;
        controller.buttons_touched &= !bit;
    }
}

#[cfg(test)]
mod tests {
    use snail_body::{BodyConfig, BodyEstimator, BodyInput, TrackerRole};

    use super::*;

    const DT: f64 = 1.0 / 90.0;

    fn controllers(trigger: f32) -> [TouchPlusControllerState; 2] {
        [TouchPlusControllerState {
            connected: true,
            trigger,
            grip: 0.4,
            ..TouchPlusControllerState::DISCONNECTED
        }; 2]
    }

    fn sent(auto: &mut AutoTPose, real: f32) -> [f32; 2] {
        let mut c = controllers(real);
        auto.filter_controllers(&mut c);
        assert!(c.iter().all(|c| c.grip == 0.4));
        c.map(|c| c.trigger)
    }

    /// Runs for `seconds`; returns the outcome and how many pulls were sent.
    fn run(auto: &mut AutoTPose, t: &mut f64, seconds: f64) -> (Option<TPoseOutcome>, u32) {
        let end = *t + seconds;
        let (mut outcome, mut pulls, mut down) = (None, 0, false);
        while *t < end {
            *t += DT;
            outcome = auto.update(*t).or(outcome);
            let now_down = sent(auto, 0.0) == [1.0; 2];
            pulls += u32::from(now_down && !down);
            down = now_down;
        }
        (outcome, pulls)
    }

    fn template() -> Vec<TrackerPose> {
        BodyEstimator::new(BodyConfig::default()).unwrap().t_pose()
    }

    #[test]
    fn pulls_both_triggers_once_and_ends_when_vrchat_answers() {
        let mut auto = AutoTPose::default();
        let mut t = 10.0;
        auto.start(template(), t);
        // Someone else's avatar is measured before the pull: not the confirm.
        assert_eq!(run(&mut auto, &mut t, 0.5), (None, 0));
        auto.measured();
        assert_eq!(run(&mut auto, &mut t, 0.8), (None, 1));
        auto.measured();
        assert_eq!(
            run(&mut auto, &mut t, 0.1),
            (Some(TPoseOutcome::Calibrated), 0)
        );
        assert!(auto.is_running(), "blending back");
        run(&mut auto, &mut t, 0.5);
        assert!(!auto.is_running());
    }

    #[test]
    fn gives_up_after_three_pulls() {
        let mut auto = AutoTPose::default();
        let mut t = 10.0;
        auto.start(template(), t);
        assert_eq!(
            run(&mut auto, &mut t, 6.0),
            (Some(TPoseOutcome::NoAnswer), u32::from(MAX_PRESSES))
        );
        assert!(!auto.is_running());
        assert_eq!(sent(&mut auto, 0.8), [0.8; 2]);
    }

    #[test]
    fn a_trigger_held_through_the_end_never_clicks() {
        let mut auto = AutoTPose::default();
        auto.start(template(), 1.0);
        // The click on «Calibrate» is still down.
        assert_eq!(sent(&mut auto, 1.0), [0.0; 2]);
        auto.cancel();
        assert_eq!(sent(&mut auto, 1.0), [0.0; 2]);
        assert_eq!(sent(&mut auto, 0.0), [0.0; 2]);
        assert_eq!(sent(&mut auto, 1.0), [1.0; 2]);
    }

    #[test]
    fn a_missing_controller_stays_missing() {
        let mut auto = AutoTPose::default();
        auto.start(template(), 1.0);
        let mut c = [TouchPlusControllerState::DISCONNECTED; 2];
        auto.update(1.9);
        auto.filter_controllers(&mut c);
        assert_eq!(c, [TouchPlusControllerState::DISCONNECTED; 2]);
    }

    #[test]
    fn the_t_pose_hangs_from_the_real_head() {
        // Sitting, turned 90° and looking down.
        let yaw = std::f32::consts::FRAC_PI_2;
        let head = Transform::new(
            Vec3::new(0.4, 1.1, -2.0),
            Quat::from_yaw(yaw) * Quat::from_axis_angle(Vec3::new(1.0, 0.0, 0.0), -0.5),
        );
        let mut est = BodyEstimator::new(BodyConfig::default()).unwrap();
        let live = est.update(&BodyInput::head_only(1.0, head)).frame.unwrap();
        let mut auto = AutoTPose::default();
        auto.start(est.t_pose(), 1.0);

        let mut frame = live.clone();
        auto.apply(&mut frame.trackers, &head, 1.0);
        let moved = |frame: &snail_body::BodyFrame, role| {
            frame
                .tracker(role)
                .unwrap()
                .pose
                .position
                .distance(live.tracker(role).unwrap().pose.position)
        };
        assert!(moved(&frame, TrackerRole::Waist) < 1e-5, "starts live");

        let mut frame = live.clone();
        auto.apply(&mut frame.trackers, &head, 2.0);
        assert_eq!(frame.trackers.len(), 6);
        let at = |role| frame.tracker(role).unwrap().pose.position;
        let (l, r) = (at(TrackerRole::LeftFoot), at(TrackerRole::RightFoot));
        // Facing -X: right is -Z. The feet hang a whole body below the eyes.
        assert!(r.z < l.z - 0.06, "{l:?} {r:?}");
        assert!((0.5 * (l.z + r.z) - head.position.z).abs() < 0.01);
        assert!(head.position.y - l.y > 1.4, "{l:?}");
        assert!(frame
            .trackers
            .iter()
            .all(|t| t.linear_velocity == Vec3::ZERO));
    }
}
