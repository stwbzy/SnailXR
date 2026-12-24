//! Sitting down on something, being seated and getting up.
//!
//! One rule does most of the work: nothing holds the body up on the way down
//! or up, so its weight stays over the feet. The neck is then *ahead* of the
//! ankles and the hips behind them, the lower the further, with the trunk
//! leaning forward in between. Once the neck is *behind* the ankles, there
//! is a seat under the hips. On real people the two do not overlap: from 3 %
//! of the body height behind to 11 % ahead while moving, 14 to 30 % behind
//! when seated (from where the neck is standing).
//!
//! So the trunk follows where the head is, not a timer: a person who stops
//! half way stops the avatar half way. Once still on the seat the hips are
//! kept there, and leaning or looking around turns the trunk about them.

use crate::math::{smoothstep, Vec3};

/// Forward lean of the trunk without support, as the sine of its angle:
/// `NECK * neck ahead of the ankles + DEPTH * drop of the neck + BASE`, both
/// lengths over the body height and the standing neck height. Fitted on ten
/// recordings of people sitting down and getting up (5 degrees RMS).
const LEAN_NECK: f32 = 2.12;
const LEAN_DEPTH: f32 = 1.01;
const LEAN_BASE: f32 = 0.17;
const LEAN_SIN: (f32, f32) = (0.0, 0.82);
/// The rule phases in over this drop of the neck (looking at the floor
/// lowers it by less).
const DEPTH: (f32, f32) = (0.03, 0.17);
/// Neck behind the ankles (over the height) that means support, and the drop
/// it takes for that to be a seat rather than swaying back.
const BEHIND: (f32, f32) = (0.06, 0.13);
/// The trunk is straight again this far behind: later, or the hips would
/// dip forward while the neck comes back over them.
const STRAIGHT: (f32, f32) = (0.06, 0.20);
/// Further ahead than this the feet are lagging (walking), not balancing.
const AHEAD: (f32, f32) = (0.12, 0.18);
/// The lean fades out while a foot is in the air, and back in after.
const STEP_TAU_S: f32 = 0.08;
const LANDED_TAU_S: f32 = 0.16;
/// Shares of the lean per second.
const LEAN_RATE: f32 = 4.5;
const SEAT_DEPTH: (f32, f32) = (0.10, 0.18);
/// Trunk lean on a seat until the hips are kept there, radians.
const SEATED_LEAN: f32 = 0.035;
/// The hips are kept once the neck has been this slow for this long.
const STILL_MPS: f32 = 0.12;
const STILL_S: f32 = 0.12;
/// The neck stays within this many trunk lengths of hips on a seat: further
/// off they are dragged along (scooting), nearer they slide out (slouching).
const TRUNK: (f32, f32) = (0.80, 1.04);
/// Lower than this over them, they were not on a seat.
const SUNK: f32 = 0.45;
const SCOOT_MPS: f32 = 1.2;
const SLOUCH_MPS: f32 = 0.3;
const RESEAT_TAU_S: f32 = 0.3;
/// The neck going up this fast with the trunk stretched is getting up.
const RISE_MPS: f32 = 0.12;
/// How fast the seat takes and lets go of the hips.
const HOLD_TAU_S: f32 = 0.12;
const SPEED_TAU_S: f32 = 0.06;
/// Feet stay put while the head goes up or down this fast with the neck
/// within this distance of the ankles, over the height.
const MOVING_MPS: f32 = 0.10;
const FEET_REACH: f32 = 0.22;

/// What the body does about a seat, for the posture and the feet.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SeatCue {
    /// How sure it is that something holds the hips up, `0..=1`.
    pub supported: f32,
    /// The hips are kept on a seat.
    pub seated: bool,
    /// Sitting down or getting up: the feet do not step.
    pub feet_still: bool,
}

/// Measurements of one update.
#[derive(Clone, Copy, Debug)]
pub struct SeatInput {
    /// Neck pivot.
    pub neck: Vec3,
    /// Midpoint of the ankles.
    pub ankles: Option<Vec3>,
    /// Both feet on the ground.
    pub planted: bool,
    /// Horizontal body facing.
    pub forward: Vec3,
    /// Drop of the neck pivot over its standing height.
    pub depth: f32,
    /// Body height, metres.
    pub height: f32,
    /// How high the base of the neck is over hips on straight legs, in trunk
    /// lengths: leaning further would lift the feet.
    pub straight: f32,
}

#[derive(Clone, Copy, Debug)]
struct Kept {
    at: Vec3,
    /// `0..=1`.
    held: f32,
    leaving: bool,
    /// Dragged along: the hips go back under the neck until it is still.
    moving: bool,
}

/// See the module documentation.
#[derive(Clone, Debug, Default)]
pub struct Seat {
    last_neck: Option<Vec3>,
    velocity: Vec3,
    still_for: f32,
    kept: Option<Kept>,
    /// Low enough over known feet for a seat to be under the hips.
    low: bool,
    /// Share of the lean let through, `0..=1` (see [`STEP_TAU_S`]).
    balance: Option<f32>,
    weight: Option<f32>,
    cue: SeatCue,
}

impl Seat {
    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn cue(&self) -> SeatCue {
        self.cue
    }

    /// Forward trunk lean (radians) and how much it counts, `0..=1`.
    pub fn lean(&mut self, input: &SeatInput, dt: f32) -> (f32, f32) {
        if let (Some(last), true) = (self.last_neck, dt > 0.0) {
            let raw = ((input.neck - last) / dt).clamp_length(5.0);
            let a = 1.0 - (-dt / SPEED_TAU_S).exp();
            self.velocity = self.velocity.lerp(raw, a);
        }
        self.last_neck = Some(input.neck);
        if self.velocity.length() < STILL_MPS {
            self.still_for += dt.max(0.0);
        } else {
            self.still_for = 0.0;
        }
        let seated = self.kept.is_some_and(|k| !k.leaving);
        self.cue = SeatCue {
            seated,
            ..SeatCue::default()
        };
        self.low = input.ankles.is_some() && input.depth > SEAT_DEPTH.0;
        let Some(ankles) = input.ankles else {
            return (0.0, 0.0);
        };
        let away = (input.neck - ankles).horizontal() / input.height.max(0.5);
        let ahead = away.dot(input.forward);
        let depth = input.depth;
        let ramp = |(from, to): (f32, f32), v: f32| smoothstep((v - from) / (to - from));
        let supported = ramp(BEHIND, -ahead) * ramp(SEAT_DEPTH, depth);
        self.cue.supported = supported;
        self.cue.feet_still = depth > DEPTH.0
            && (supported > 0.0
                || (away.length() < FEET_REACH && self.velocity.y.abs() > MOVING_MPS));
        let balance = f32::from(input.planted) * (1.0 - ramp(AHEAD, ahead));
        let last = self.balance.unwrap_or(balance);
        let tau = if balance > last {
            LANDED_TAU_S
        } else {
            STEP_TAU_S
        };
        let balance = last + (balance - last) * (1.0 - (-dt / tau).exp());
        self.balance = Some(balance);
        let free = (LEAN_NECK * ahead + LEAN_DEPTH * depth + LEAN_BASE)
            .clamp(LEAN_SIN.0, LEAN_SIN.1)
            .asin()
            .min(input.straight.clamp(0.0, 1.0).acos());
        (
            free + (SEATED_LEAN - free) * ramp(STRAIGHT, -ahead) * ramp(SEAT_DEPTH, depth),
            self.weight(ramp(DEPTH, depth) * balance, dt),
        )
    }

    /// The weight of the lean, let in and out no faster than [`LEAN_RATE`].
    fn weight(&mut self, to: f32, dt: f32) -> f32 {
        let from = self.weight.unwrap_or(to);
        let step = LEAN_RATE * dt.max(0.0);
        let weight = from + (to - from).clamp(-step, step);
        self.weight = Some(weight);
        weight
    }

    /// Keeps `hips` on the seat once they rest on it. `neck_base` and `trunk`
    /// (its length above the hips) limit how far they can be from the neck;
    /// `sitting`: the posture is sitting.
    pub fn keep(
        &mut self,
        hips: Vec3,
        neck_base: Vec3,
        trunk: f32,
        forward: Vec3,
        sitting: bool,
        dt: f32,
    ) -> Vec3 {
        if self.kept.is_none() && sitting && self.low && self.still_for >= STILL_S {
            self.kept = Some(Kept {
                at: hips,
                held: 0.0,
                leaving: false,
                moving: false,
            });
        }
        let Some(mut kept) = self.kept else {
            return hips;
        };
        let up = neck_base - kept.at;
        let far = up.length();
        let reach = trunk * TRUNK.1;
        kept.leaving |= !sitting
            || up.y > reach
            || up.y < trunk * SUNK
            || (self.velocity.y > RISE_MPS && far > trunk);
        if kept.leaving {
            kept.at = neck_base - up.clamp_length(reach);
        } else if far > reach {
            let flat = (reach * reach - up.y * up.y).max(0.0).sqrt();
            let pull = up.horizontal() - up.horizontal().clamp_length(flat);
            kept.at += pull.clamp_length(SCOOT_MPS * dt);
            kept.moving = true;
        } else if far < trunk * TRUNK.0 {
            let away = (-up.horizontal()).normalize_or(forward);
            let gap = trunk * TRUNK.0 - far;
            kept.at += away * gap.min(SLOUCH_MPS * dt);
        }
        if kept.moving && !kept.leaving {
            kept.at = kept.at.lerp(hips, 1.0 - (-dt / RESEAT_TAU_S).exp());
            kept.moving = self.still_for < RESEAT_TAU_S;
        }
        let to = if kept.leaving { 0.0 } else { 1.0 };
        kept.held += (to - kept.held) * (1.0 - (-dt / HOLD_TAU_S).exp());
        self.kept = (!kept.leaving || kept.held > 0.01).then_some(kept);
        hips.lerp(kept.at, kept.held)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DT: f32 = 1.0 / 90.0;
    const TRUNK_M: f32 = 0.53;

    fn input(ahead: f32, depth: f32) -> SeatInput {
        SeatInput {
            neck: Vec3::new(0.0, 1.5 * (1.0 - depth), -ahead),
            ankles: Some(Vec3::new(0.0, 0.07, 0.0)),
            planted: true,
            forward: Vec3::FORWARD,
            depth,
            height: 1.70,
            straight: 1.0 - depth * 1.5 / TRUNK_M,
        }
    }

    #[test]
    fn the_trunk_leans_forward_on_the_way_down_and_straightens_on_the_seat() {
        let mut s = Seat::default();
        let (up, w) = s.lean(&input(0.0, 0.0), DT);
        assert!(w == 0.0 && up.abs() < 0.1);
        let (mut down, mut w) = (0.0, 0.0);
        for _ in 0..40 {
            (down, w) = s.lean(&input(0.10, 0.35), DT);
        }
        assert!(w == 1.0 && (0.45..0.75).contains(&down), "{down}");
        assert_eq!(s.cue().supported, 0.0);
        let (seated, _) = s.lean(&input(-0.30, 0.30), DT);
        assert!(seated < 0.05, "{seated}");
        assert_eq!(s.cue().supported, 1.0);
    }

    #[test]
    fn swaying_back_upright_is_not_a_seat() {
        let mut s = Seat::default();
        s.lean(&input(-0.25, 0.03), DT);
        assert_eq!(s.cue().supported, 0.0);
        assert!(!s.cue().feet_still);
    }

    #[test]
    fn sitting_only_in_name_keeps_no_hips() {
        // The user chose "sitting" while standing.
        let mut s = Seat::default();
        for _ in 0..90 {
            s.lean(&input(0.0, 0.0), DT);
            let hips = Vec3::new(0.0, 0.88, 0.0);
            let neck = hips + Vec3::UP * TRUNK_M;
            assert_eq!(s.keep(hips, neck, TRUNK_M, Vec3::FORWARD, true, DT), hips);
        }
        assert!(!s.cue().seated);
    }

    /// Neck over kept hips, `ahead` metres in front and `drop` metres down.
    fn lean_over(s: &mut Seat, ahead: f32, drop: f32) -> Vec3 {
        let neck = Vec3::new(0.0, 0.45 + TRUNK_M - drop, -ahead);
        s.lean(
            &SeatInput {
                neck,
                ..input(-0.30, 0.30)
            },
            DT,
        );
        let hips = neck - Vec3::UP * TRUNK_M;
        s.keep(hips, neck, TRUNK_M, Vec3::FORWARD, true, DT)
    }

    #[test]
    fn leaning_over_a_desk_keeps_the_hips_and_getting_up_frees_them() {
        let mut s = Seat::default();
        for _ in 0..60 {
            lean_over(&mut s, 0.0, 0.0);
        }
        assert!(s.cue().seated);
        let seat = lean_over(&mut s, 0.0, 0.0);
        for i in 0..90 {
            let u = smoothstep(i as f32 / 89.0);
            let hips = lean_over(&mut s, 0.22 * u, 0.06 * u);
            assert!(hips.distance(seat) < 0.02, "{i}: {hips:?}");
        }
        let mut last = lean_over(&mut s, 0.22, 0.06);
        for i in 0..90 {
            let u = smoothstep(i as f32 / 89.0);
            let hips = lean_over(&mut s, 0.22, 0.06 - 0.45 * u);
            assert!(hips.distance(last) < 0.03, "{i}: {hips:?}");
            last = hips;
        }
        assert!(!s.cue().seated);
        assert!(last.y > seat.y + 0.3);
    }
}
