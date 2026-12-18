//! Per-tracker pose supervisor: spots anomalous poses of one tracker and
//! replaces them with its last good pose, leaving the other trackers alone.
//!
//! Rust port of the FBT-E supervisor (`fbt_supervisor`, by the same author),
//! with the same state machine, limits and profiles:
//!
//! ```text
//! warming_up ── valid sample ──▶ tracking
//! tracking ── anomaly/no data ─▶ holding ── hard loss ─▶ lost
//! lost ── valid sample ────────▶ recovering ── N valid ──▶ tracking
//! ```
//!
//! What differs from FBT-E:
//! - after the first good sample there is always a pose to publish: FBT-E
//!   drops the joint when the hold expires, but VRChat loses its calibration
//!   when a tracker disappears;
//! - coming back from a long hold or a loss, the tracker glides from the held
//!   pose to the live one ([`SupervisorConfig::return_ns`]) instead of
//!   jumping;
//! - apparent speeds are measured between accepted samples as they came, not
//!   from the smoothed pose, whose lag would make fast kicks look faster;
//! - the caller can flag a sample as implausible (skeleton checks).
//!
//! There is no clock in here: every time is the sample's, in nanoseconds.

use snail_core::{
    BODY_JOINT_KNOWN_FLAGS, BODY_JOINT_ORIENTATION_TRACKED, BODY_JOINT_ORIENTATION_VALID,
    BODY_JOINT_POSITION_TRACKED, BODY_JOINT_POSITION_VALID,
};

use crate::math::{smoothstep, Quat, Transform, Vec3};

const MS: u64 = 1_000_000;
const EPSILON: f32 = 1.0e-6;
/// Silence between samples that [`Supervisor::tick`] takes as normal (a few
/// frames), so ticking between two packets does not report a hold.
const TICK_GRACE_NS: u64 = 35 * MS;

/// Lifecycle of one tracker.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum SupervisorState {
    /// No good sample yet: nothing to publish.
    #[default]
    WarmingUp,
    /// Live.
    Tracking,
    /// The last good pose stands in for an anomaly or a gap.
    Holding,
    /// The anomaly lasted: the last good pose still stands in, and coming
    /// back takes several good samples in a row.
    Lost,
    /// Counting those good samples.
    Recovering,
}

/// Why a sample was taken or refused.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum SupervisorReason {
    #[default]
    None = 0,
    Accepted,
    /// Not newer than the previous sample; ignored.
    Reordered,
    /// Position or orientation missing, or incoherent flags.
    InvalidFlags,
    NonFinite,
    InvalidQuaternion,
    InvalidConfidence,
    LowConfidence,
    ExcessiveLinearVelocity,
    ExcessiveAngularVelocity,
    /// Further from the waist than the skeleton allows.
    OutOfReach,
    /// Through the floor.
    BelowFloor,
    /// No samples arrived.
    Dropout,
    /// Good sample, still counting towards the recovery.
    RecoveryPending,
    /// Live again.
    Recovered,
}

impl SupervisorReason {
    const COUNT: usize = Self::Recovered as usize + 1;
}

/// Limits of a [`Supervisor`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SupervisorConfig {
    /// Samples with less confidence are refused, `0..=1`.
    pub min_confidence: f32,
    /// A hold up to this long is a blip: it is not reported as
    /// [`Supervised::stale`] and ends without the glide back.
    pub hold_ns: u64,
    /// A hold this long is a loss.
    pub hard_loss_ns: u64,
    /// Good samples in a row that end a loss.
    pub recovery_samples: u32,
    /// Fastest believable motion, m/s and rad/s.
    pub max_linear_speed: f32,
    pub max_angular_speed: f32,
    /// Accepted distance of the quaternion norm from one.
    pub quaternion_tolerance: f32,
    /// Exponential smoothing: share of the new sample at rest. Motion raises
    /// it (less lag), low confidence lowers it.
    pub alpha: f32,
    pub min_alpha: f32,
    pub max_alpha: f32,
    pub motion_gain: f32,
    /// Glide from the held pose to the live one; `0` jumps.
    pub return_ns: u64,
}

/// The FBT-E profiles (setting 46).
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub enum SupervisorProfile {
    /// Strictest and smoothest.
    Stable,
    #[default]
    Balanced,
    /// Least lag, most permissive.
    Responsive,
}

impl SupervisorProfile {
    pub const fn config(self) -> SupervisorConfig {
        let (min_confidence, hold_ms, loss_ms, recovery_samples, linear, angular, alpha) =
            match self {
                Self::Stable => (0.60, 180, 700, 5, 6.0, 15.0, 0.22),
                Self::Balanced => (0.50, 100, 500, 3, 8.0, 20.0, 0.35),
                Self::Responsive => (0.35, 60, 350, 2, 12.0, 30.0, 0.65),
            };
        SupervisorConfig {
            min_confidence,
            hold_ns: hold_ms * MS,
            hard_loss_ns: loss_ms * MS,
            recovery_samples,
            max_linear_speed: linear,
            max_angular_speed: angular,
            quaternion_tolerance: 0.1,
            alpha,
            min_alpha: 0.12,
            max_alpha: 0.90,
            motion_gain: 0.75,
            return_ns: 150 * MS,
        }
    }
}

/// One raw tracker sample.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SupervisorSample {
    pub pose: Transform,
    /// `BODY_JOINT_*` bits.
    pub flags: u8,
    /// `0..=1`.
    pub confidence: f32,
    /// Set by the caller when the pose cannot be right for this body.
    pub implausible: Option<SupervisorReason>,
}

/// What to publish for the tracker now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Supervised {
    pub state: SupervisorState,
    pub reason: SupervisorReason,
    /// `None` only until the first good sample.
    pub pose: Option<Transform>,
    /// `pose` is the last good one standing in for the live one.
    pub held: bool,
    /// Held for longer than a blip.
    pub stale: bool,
}

/// Counters since the last [`Supervisor::reset`].
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SupervisorMetrics {
    pub accepted: u64,
    /// Refused samples, the reordered ones aside.
    pub rejected: u64,
    pub hard_losses: u64,
    pub recoveries: u64,
    reasons: [u64; SupervisorReason::COUNT],
}

impl SupervisorMetrics {
    /// Times a sample or a gap ended in `reason`.
    pub const fn count(&self, reason: SupervisorReason) -> u64 {
        self.reasons[reason as usize]
    }
}

/// A pose and the time of its sample.
#[derive(Clone, Copy, Debug)]
struct Stamped {
    pose: Transform,
    time_ns: u64,
}

/// The way back from the held pose: an offset on the live pose that fades.
#[derive(Clone, Copy, Debug)]
struct Return {
    position: Vec3,
    rotation: Quat,
    start_ns: u64,
}

/// Supervises one tracker. See the module documentation.
#[derive(Clone, Debug)]
pub struct Supervisor {
    config: SupervisorConfig,
    state: SupervisorState,
    metrics: SupervisorMetrics,
    /// Newest sample: older ones are ignored.
    last_sample_ns: Option<u64>,
    /// Latest time seen by `update` or `tick`.
    now_ns: u64,
    /// Last accepted sample as it came (speed checks).
    raw: Option<Stamped>,
    /// Last good pose, smoothed.
    filtered: Option<Stamped>,
    dropout_start_ns: u64,
    recovery: Option<Stamped>,
    recovery_count: u32,
    returning: Option<Return>,
}

impl Supervisor {
    pub fn new(config: SupervisorConfig) -> Self {
        Self {
            config,
            state: SupervisorState::WarmingUp,
            metrics: SupervisorMetrics::default(),
            last_sample_ns: None,
            now_ns: 0,
            raw: None,
            filtered: None,
            dropout_start_ns: 0,
            recovery: None,
            recovery_count: 0,
            returning: None,
        }
    }

    /// Changes the limits; the pose and the state carry on.
    pub fn reconfigure(&mut self, config: SupervisorConfig) {
        self.config = config;
    }

    /// Forgets everything (new session, new reference space).
    pub fn reset(&mut self) {
        *self = Self::new(self.config);
    }

    pub const fn state(&self) -> SupervisorState {
        self.state
    }

    pub const fn metrics(&self) -> &SupervisorMetrics {
        &self.metrics
    }

    /// Takes the sample located at `time_ns`.
    pub fn update(&mut self, time_ns: u64, sample: &SupervisorSample) -> Supervised {
        if self.last_sample_ns.is_some_and(|last| time_ns <= last) {
            return self.report(SupervisorReason::Reordered);
        }
        self.last_sample_ns = Some(time_ns);
        self.now_ns = self.now_ns.max(time_ns);
        // A stopped stream sends no bad sample to start the hold: find the
        // gap before comparing this sample with a pose from before it.
        if self.silence_ns(time_ns) >= self.config.hard_loss_ns {
            self.expire(time_ns);
        }
        match self.check(time_ns, sample) {
            Ok(()) => self.accept(time_ns, sample),
            Err(reason) => self.refuse(time_ns, reason),
        }
    }

    /// Advances the time without a sample. Samples may still arrive for an
    /// earlier time.
    pub fn tick(&mut self, time_ns: u64) -> Supervised {
        self.now_ns = self.now_ns.max(time_ns);
        let now = self.now_ns;
        let silence = self.silence_ns(now);
        if silence == 0 || (self.state == SupervisorState::Tracking && silence <= TICK_GRACE_NS) {
            return self.report(SupervisorReason::None);
        }
        self.expire(now);
        self.report(SupervisorReason::Dropout)
    }

    /// Time without the good samples the current state needs.
    fn silence_ns(&self, now: u64) -> u64 {
        let since = match self.state {
            SupervisorState::WarmingUp => return 0,
            SupervisorState::Tracking => self.raw.map(|r| r.time_ns),
            SupervisorState::Holding | SupervisorState::Lost => Some(self.dropout_start_ns),
            SupervisorState::Recovering => self.recovery.map(|r| r.time_ns),
        };
        since.map_or(0, |t| now.saturating_sub(t))
    }

    /// Moves the state on after a silence that ends at `now`.
    fn expire(&mut self, now: u64) {
        let silence = self.silence_ns(now);
        let since = now.saturating_sub(silence);
        match self.state {
            SupervisorState::Tracking => {
                self.state = SupervisorState::Holding;
                self.dropout_start_ns = since;
            }
            SupervisorState::Recovering if silence >= self.config.hard_loss_ns => {
                self.dropout_start_ns = since;
            }
            SupervisorState::Holding => {}
            _ => return,
        }
        if silence >= self.config.hard_loss_ns {
            self.lose();
        }
    }

    fn lose(&mut self) {
        self.state = SupervisorState::Lost;
        self.recovery = None;
        self.recovery_count = 0;
        self.metrics.hard_losses += 1;
    }

    fn check(&self, time_ns: u64, sample: &SupervisorSample) -> Result<(), SupervisorReason> {
        use SupervisorReason as R;
        let c = &self.config;
        let has = |bit: u8| sample.flags & bit != 0;
        if !has(BODY_JOINT_ORIENTATION_VALID)
            || !has(BODY_JOINT_POSITION_VALID)
            || sample.flags & !BODY_JOINT_KNOWN_FLAGS != 0
        {
            return Err(R::InvalidFlags);
        }
        if !sample.pose.is_finite() || !sample.confidence.is_finite() {
            return Err(R::NonFinite);
        }
        let norm = sample.pose.rotation.length();
        if !norm.is_finite() || (norm - 1.0).abs() > c.quaternion_tolerance {
            return Err(R::InvalidQuaternion);
        }
        if !(0.0..=1.0).contains(&sample.confidence) {
            return Err(R::InvalidConfidence);
        }
        if sample.confidence < c.min_confidence {
            return Err(R::LowConfidence);
        }
        if let Some(reason) = sample.implausible {
            return Err(reason);
        }
        // Meta gives no velocities: a teleport only shows between samples.
        // After a loss the tracker may come back anywhere.
        if matches!(
            self.state,
            SupervisorState::Tracking | SupervisorState::Holding
        ) {
            if let Some(raw) = &self.raw {
                let (linear, angular) = speeds(raw, &sample.pose, time_ns);
                if linear > c.max_linear_speed {
                    return Err(R::ExcessiveLinearVelocity);
                }
                if angular > c.max_angular_speed {
                    return Err(R::ExcessiveAngularVelocity);
                }
            }
        }
        Ok(())
    }

    fn refuse(&mut self, time_ns: u64, reason: SupervisorReason) -> Supervised {
        self.metrics.rejected += 1;
        match self.state {
            SupervisorState::Tracking => {
                self.state = SupervisorState::Holding;
                self.dropout_start_ns = time_ns;
            }
            SupervisorState::Recovering => {
                // Not a new loss, the same one goes on.
                self.state = SupervisorState::Lost;
                self.recovery = None;
                self.recovery_count = 0;
                self.dropout_start_ns = time_ns;
            }
            SupervisorState::Holding => self.expire(time_ns),
            SupervisorState::WarmingUp | SupervisorState::Lost => {}
        }
        self.report(reason)
    }

    fn accept(&mut self, time_ns: u64, sample: &SupervisorSample) -> Supervised {
        self.metrics.accepted += 1;
        let live = Transform::new(sample.pose.position, sample.pose.rotation.normalize());
        // An inferred pose weighs less in the smoothing, but is not refused
        // for it: the legs of the Meta body are rarely seen by the cameras.
        let tracked = BODY_JOINT_ORIENTATION_TRACKED | BODY_JOINT_POSITION_TRACKED;
        let confidence = if sample.flags & tracked == tracked {
            sample.confidence
        } else {
            sample.confidence * 0.8
        };
        let published = self.published(time_ns);
        self.raw = Some(Stamped {
            pose: live,
            time_ns,
        });

        let reason = match self.state {
            SupervisorState::Lost | SupervisorState::Recovering => {
                let next = self.smooth(self.recovery, live, confidence, time_ns);
                self.recovery = Some(next);
                self.recovery_count += 1;
                if self.recovery_count < self.config.recovery_samples {
                    self.state = SupervisorState::Recovering;
                    return self.report(SupervisorReason::RecoveryPending);
                }
                self.filtered = Some(next);
                self.recovery = None;
                self.recovery_count = 0;
                self.glide_from(published, time_ns);
                SupervisorReason::Recovered
            }
            SupervisorState::Holding => {
                let long = self.silence_ns(time_ns) > self.config.hold_ns;
                self.filtered = Some(self.smooth(self.filtered, live, confidence, time_ns));
                if long {
                    self.glide_from(published, time_ns);
                }
                SupervisorReason::Recovered
            }
            SupervisorState::WarmingUp | SupervisorState::Tracking => {
                self.filtered = Some(self.smooth(self.filtered, live, confidence, time_ns));
                SupervisorReason::Accepted
            }
        };
        if reason == SupervisorReason::Recovered {
            self.metrics.recoveries += 1;
        }
        self.state = SupervisorState::Tracking;
        self.report(reason)
    }

    /// `live` smoothed from `previous` (adaptive exponential).
    fn smooth(
        &self,
        previous: Option<Stamped>,
        live: Transform,
        confidence: f32,
        time_ns: u64,
    ) -> Stamped {
        let Some(previous) = previous else {
            return Stamped {
                pose: live,
                time_ns,
            };
        };
        let c = &self.config;
        let (linear, angular) = speeds(&previous, &live, time_ns);
        let motion = (linear / c.max_linear_speed.max(EPSILON))
            .max(angular / c.max_angular_speed.max(EPSILON))
            .clamp(0.0, 1.0);
        let base = c.alpha * (0.45 + 0.55 * confidence);
        let alpha = (base + motion * c.motion_gain * (1.0 - base))
            .min(c.max_alpha)
            .max(c.min_alpha);
        Stamped {
            pose: Transform::new(
                previous.pose.position.lerp(live.position, alpha),
                previous.pose.rotation.slerp(live.rotation, alpha),
            ),
            time_ns,
        }
    }

    /// Starts gliding from `held` to the (new) filtered pose.
    fn glide_from(&mut self, held: Option<Transform>, time_ns: u64) {
        self.returning = match (held, &self.filtered) {
            (Some(held), Some(to)) if self.config.return_ns > 0 => Some(Return {
                position: held.position - to.pose.position,
                rotation: held.rotation * to.pose.rotation.conjugate(),
                start_ns: time_ns,
            }),
            _ => None,
        };
    }

    /// The pose to publish at `time_ns`.
    fn published(&self, time_ns: u64) -> Option<Transform> {
        let pose = self.filtered.as_ref()?.pose;
        let Some(back) = &self.returning else {
            return Some(pose);
        };
        let t = time_ns.saturating_sub(back.start_ns) as f32 / self.config.return_ns.max(1) as f32;
        let done = smoothstep(t);
        Some(Transform::new(
            pose.position + back.position * (1.0 - done),
            (back.rotation.slerp(Quat::IDENTITY, done) * pose.rotation).normalize(),
        ))
    }

    fn report(&mut self, reason: SupervisorReason) -> Supervised {
        self.metrics.reasons[reason as usize] += 1;
        let now = self.now_ns;
        if self
            .returning
            .is_some_and(|r| now.saturating_sub(r.start_ns) >= self.config.return_ns)
        {
            self.returning = None;
        }
        let pose = self.published(now);
        let held = pose.is_some() && self.state != SupervisorState::Tracking;
        let stale = held
            && (self.state != SupervisorState::Holding
                || self.silence_ns(now) > self.config.hold_ns);
        Supervised {
            state: self.state,
            reason,
            pose,
            held,
            stale,
        }
    }
}

/// Apparent speeds (m/s, rad/s) from `from` to `to` at `time_ns`.
fn speeds(from: &Stamped, to: &Transform, time_ns: u64) -> (f32, f32) {
    let dt = time_ns.saturating_sub(from.time_ns) as f32 * 1.0e-9;
    if dt <= 0.0 {
        return (0.0, 0.0);
    }
    (
        from.pose.position.distance(to.position) / dt,
        from.pose.rotation.angle_to(to.rotation.normalize()) / dt,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use SupervisorReason as R;
    use SupervisorState as S;

    fn at(x: f32) -> SupervisorSample {
        SupervisorSample {
            pose: Transform::new(Vec3::new(x, 0.0, 0.0), Quat::IDENTITY),
            flags: BODY_JOINT_KNOWN_FLAGS,
            confidence: 1.0,
            implausible: None,
        }
    }

    fn balanced() -> Supervisor {
        Supervisor::new(SupervisorProfile::Balanced.config())
    }

    fn x(s: &Supervised) -> f32 {
        s.pose.unwrap().position.x
    }

    // The FBT-E test, with the held pose still published after the hold.
    #[test]
    fn fbt_e_lifecycle() {
        let mut s = balanced();
        let mut low = at(0.0);
        low.confidence = 0.49;
        let r = s.update(MS / 2, &low);
        assert_eq!((r.state, r.reason), (S::WarmingUp, R::LowConfidence));
        assert_eq!(r.pose, None);
        let r = s.update(MS, &at(0.0));
        assert_eq!(r.state, S::Tracking);
        assert!(r.pose.is_some() && !r.held);

        // Position and rotation spikes.
        let r = s.update(10 * MS, &at(0.2));
        assert_eq!(
            (r.state, r.reason),
            (S::Holding, R::ExcessiveLinearVelocity)
        );
        assert!(r.held && !r.stale && x(&r) == 0.0);
        let mut turned = at(0.0);
        turned.pose.rotation = Quat::from_yaw(1.0);
        let r = s.update(15 * MS, &turned);
        assert_eq!(r.reason, R::ExcessiveAngularVelocity);
        assert_eq!(r.pose.unwrap().rotation, Quat::IDENTITY);
        let r = s.update(20 * MS, &at(f32::NAN));
        assert_eq!(r.reason, R::NonFinite);
        assert!(r.pose.unwrap().is_finite());

        assert!(!s.tick(100 * MS).stale);
        let r = s.tick(120 * MS);
        assert_eq!(r.state, S::Holding);
        assert!(r.stale && r.held && x(&r) == 0.0);
        let r = s.tick(510 * MS);
        assert_eq!((r.state, r.held), (S::Lost, true));
        assert_eq!(x(&r), 0.0);
        assert_eq!(s.metrics().hard_losses, 1);

        // Three good samples in a row, wherever they are.
        let r = s.update(520 * MS, &at(2.0));
        assert_eq!((r.state, r.reason), (S::Recovering, R::RecoveryPending));
        assert!(r.held && x(&r) == 0.0);
        assert_eq!(s.update(530 * MS, &at(2.1)).state, S::Recovering);
        let r = s.update(540 * MS, &at(2.2));
        assert_eq!((r.state, r.reason), (S::Tracking, R::Recovered));
        assert!(!r.held);

        // Old and repeated samples change nothing.
        let before = x(&r);
        for t in [530 * MS, 540 * MS] {
            let r = s.update(t, &at(99.0));
            assert_eq!(r.reason, R::Reordered);
            assert_eq!(x(&r), before);
        }

        s.reset();
        assert_eq!(s.state(), S::WarmingUp);
        assert_eq!(s.metrics(), &SupervisorMetrics::default());
        assert_eq!(s.tick(600 * MS).pose, None);
    }

    #[test]
    fn silence_is_a_dropout_and_a_late_tick_does_not_revive_it() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        assert!(!s.tick(1030 * MS).held);
        assert!(s.tick(1040 * MS).held);
        assert!(s.tick(1101 * MS).stale);
        assert!(s.tick(1010 * MS).stale);
        assert_eq!(s.tick(1500 * MS).state, S::Lost);
        assert_eq!(s.update(1510 * MS, &at(1.0)).state, S::Recovering);
        s.update(1520 * MS, &at(1.0));
        assert_eq!(s.update(1530 * MS, &at(1.0)).state, S::Tracking);
    }

    #[test]
    fn an_unpolled_gap_goes_through_recovery() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        assert_eq!(s.update(2000 * MS, &at(10.0)).state, S::Recovering);
        // Another gap: the count starts again.
        assert_eq!(s.update(3000 * MS, &at(10.0)).state, S::Recovering);
        assert_eq!(s.update(3010 * MS, &at(10.0)).state, S::Recovering);
        assert_eq!(s.update(3020 * MS, &at(10.0)).state, S::Tracking);
    }

    #[test]
    fn a_bad_sample_restarts_the_recovery() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        s.update(2000 * MS, &at(1.0));
        s.update(2010 * MS, &at(1.0));
        let mut bad = at(1.0);
        bad.flags = BODY_JOINT_POSITION_VALID;
        let r = s.update(2020 * MS, &bad);
        assert_eq!((r.state, r.reason), (S::Lost, R::InvalidFlags));
        assert_eq!(s.update(2030 * MS, &at(1.0)).state, S::Recovering);
        assert_eq!(s.update(2040 * MS, &at(1.0)).state, S::Recovering);
        assert_eq!(s.update(2050 * MS, &at(1.0)).state, S::Tracking);
        assert_eq!(s.metrics().hard_losses, 1);
    }

    #[test]
    fn coming_back_glides_without_a_jump() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        let mut last = 0.0;
        let mut biggest = 0.0_f32;
        // Lost, then back half a metre away.
        for i in 0..40 {
            let r = s.update((2000 + i * 11) * MS, &at(0.5));
            biggest = biggest.max((x(&r) - last).abs());
            last = x(&r);
        }
        assert!(biggest < 0.07, "{biggest}");
        assert!((last - 0.5).abs() < 1.0e-3, "{last}");
    }

    #[test]
    fn the_glide_goes_on_through_another_hold() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        for i in 0..3 {
            s.update((2000 + i * 11) * MS, &at(0.5));
        }
        let moving = x(&s.tick(2060 * MS));
        assert!(moving > 0.0 && moving < 0.5, "{moving}");
        let r = s.tick(2300 * MS);
        assert!(r.held);
        assert_eq!(x(&r), 0.5);
    }

    #[test]
    fn a_blip_returns_at_once() {
        let mut s = balanced();
        s.update(1000 * MS, &at(0.0));
        s.update(1011 * MS, &at(3.0));
        let r = s.update(1022 * MS, &at(0.0));
        assert_eq!((r.state, r.reason), (S::Tracking, R::Recovered));
        assert!(s.returning.is_none());
    }

    #[test]
    fn a_fast_kick_under_the_limit_is_not_an_anomaly() {
        for profile in [
            SupervisorProfile::Stable,
            SupervisorProfile::Balanced,
            SupervisorProfile::Responsive,
        ] {
            let config = profile.config();
            let mut s = Supervisor::new(config);
            let speed = config.max_linear_speed * 0.95;
            for i in 0..20_u64 {
                let r = s.update((1 + i * 11) * MS, &at(i as f32 * 0.011 * speed));
                assert_eq!(r.state, S::Tracking, "{profile:?} {i}");
            }
        }
    }

    #[test]
    fn smoothing_calms_jitter_and_settles_on_the_target() {
        let mut s = balanced();
        let (mut lo, mut hi) = (f32::MAX, f32::MIN);
        for i in 0..90_u64 {
            let jitter = if i % 2 == 0 { 0.002 } else { -0.002 };
            let r = s.update((1 + i * 11) * MS, &at(jitter));
            if i > 45 {
                lo = lo.min(x(&r));
                hi = hi.max(x(&r));
            }
        }
        assert!(hi - lo < 0.0025, "{}", hi - lo);
    }

    #[test]
    fn reconfigure_keeps_the_pose_and_implausible_samples_are_held() {
        let mut s = balanced();
        s.update(MS, &at(0.3));
        s.reconfigure(SupervisorProfile::Stable.config());
        let mut bad = at(0.3);
        bad.implausible = Some(R::OutOfReach);
        let r = s.update(12 * MS, &bad);
        assert_eq!((r.state, r.reason), (S::Holding, R::OutOfReach));
        assert_eq!(x(&r), 0.3);
        assert_eq!(s.metrics().count(R::OutOfReach), 1);
        assert_eq!(s.metrics().rejected, 1);
    }

    #[test]
    fn a_slightly_long_quaternion_is_normalized_and_a_broken_one_refused() {
        let mut s = balanced();
        let mut sample = at(0.0);
        sample.pose.rotation = Quat::new(0.0, 0.0, 0.0, 1.05);
        let r = s.update(MS, &sample);
        assert!((r.pose.unwrap().rotation.length() - 1.0).abs() < 1.0e-6);
        sample.pose.rotation = Quat::new(0.0, 0.0, 0.0, 1.2);
        assert_eq!(s.update(12 * MS, &sample).reason, R::InvalidQuaternion);
    }
}
