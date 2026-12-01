//! Hand-set body proportions of the estimator (plan `TRACKING_BUBBLE_PLAN.md`
//! §4): stored in millimetres (the server settings are `Eq`), turned into
//! [`snail_body::ProportionOverrides`] for the estimator and into the
//! protocol's [`snail_protocol::BodyProportions`] for the headset.
//!
//! The spine is never stored: the head and the floor pin the vertical chain,
//! so it takes what the neck and the legs leave (always reported as derived).

use snail_protocol::{BodyPart, ProportionEntry, ProportionSource, Sequence, TrackingResult};

/// The estimator parts that can be set, in storage order, with their
/// `tracking.conf` names.
pub const PARTS: [(BodyPart, &str); 11] = [
    (BodyPart::Neck, "neck"),
    (BodyPart::ChestAlongSpine, "chest_from_hips"),
    (BodyPart::HipsWidth, "hips_width"),
    (BodyPart::UpperLeg, "upper_leg"),
    (BodyPart::LowerLeg, "lower_leg"),
    (BodyPart::AnkleHeight, "ankle_height"),
    (BodyPart::FootLength, "foot_length"),
    (BodyPart::ShouldersWidth, "shoulders_width"),
    (BodyPart::ShoulderDrop, "shoulder_drop"),
    (BodyPart::UpperArm, "upper_arm"),
    (BodyPart::LowerArm, "lower_arm"),
];

/// Overrides in millimetres; 0 = derived from the height.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct BodyProportionsMm(pub [u16; PARTS.len()]);

fn index_of(part: BodyPart) -> Option<usize> {
    PARTS.iter().position(|(p, _)| *p == part)
}

impl BodyProportionsMm {
    pub fn is_empty(&self) -> bool {
        self.0.iter().all(|v| *v == 0)
    }

    pub fn get(&self, part: BodyPart) -> Option<u16> {
        index_of(part).map(|i| self.0[i]).filter(|v| *v != 0)
    }

    /// Sets (`Some`) or clears `part`; `false` for a part the estimator does
    /// not take by hand (the spine, SlimeVR-only parts).
    pub fn set(&mut self, part: BodyPart, mm: Option<u16>) -> bool {
        match index_of(part) {
            Some(i) => {
                self.0[i] = mm.unwrap_or(0);
                true
            }
            None => false,
        }
    }

    /// For the estimator.
    pub fn to_overrides(&self) -> snail_body::ProportionOverrides {
        let m = |part| self.get(part).map(|mm| f32::from(mm) / 1000.0);
        snail_body::ProportionOverrides {
            neck: m(BodyPart::Neck),
            chest_from_hips: m(BodyPart::ChestAlongSpine),
            hips_width: m(BodyPart::HipsWidth),
            thigh: m(BodyPart::UpperLeg),
            shin: m(BodyPart::LowerLeg),
            ankle_height: m(BodyPart::AnkleHeight),
            foot_length: m(BodyPart::FootLength),
            shoulders_width: m(BodyPart::ShouldersWidth),
            shoulder_drop: m(BodyPart::ShoulderDrop),
            upper_arm: m(BodyPart::UpperArm),
            forearm: m(BodyPart::LowerArm),
        }
    }

    /// Whether these overrides give a valid body at `height_m`.
    pub fn fits(&self, height_m: f32) -> bool {
        snail_body::BodyProportions::from_height(height_m)
            .with_overrides(&self.to_overrides())
            .is_some()
    }

    /// `tracking.conf` text: `neck:120,upper_leg:450` (empty when none).
    pub fn format(&self) -> String {
        PARTS
            .iter()
            .zip(self.0)
            .filter(|(_, mm)| *mm != 0)
            .map(|((_, name), mm)| format!("{name}:{mm}"))
            .collect::<Vec<_>>()
            .join(",")
    }

    /// Parses [`Self::format`]; unknown names are skipped, bad numbers fail.
    pub fn parse(text: &str) -> Option<Self> {
        let mut out = Self::default();
        for item in text.split(',').map(str::trim).filter(|s| !s.is_empty()) {
            let (name, mm) = item.split_once(':')?;
            let mm: u16 = mm.trim().parse().ok()?;
            if let Some(i) = PARTS.iter().position(|(_, n)| *n == name.trim()) {
                out.0[i] = mm;
            }
        }
        out.to_overrides().in_range().then_some(out)
    }
}

/// The estimator's body at `height_m` with `stored` overrides, for the
/// headset.
pub fn estimated_wire(
    sequence: u32,
    result: TrackingResult,
    height_m: f32,
    stored: &BodyProportionsMm,
) -> snail_protocol::BodyProportions {
    let p = snail_body::BodyProportions::for_user(height_m, &stored.to_overrides());
    let mut out = snail_protocol::BodyProportions::empty(
        Sequence::new(sequence),
        result,
        ProportionSource::Estimated,
    );
    out.height_mm = (p.height * 1000.0).round() as u16;
    let mm = |m: f32| (m * 1000.0).round().clamp(0.0, 3_000.0) as i16;
    let values = [
        (BodyPart::Neck, p.neck_length),
        (BodyPart::Spine, p.spine_length),
        (
            BodyPart::ChestAlongSpine,
            p.chest_along_spine * p.spine_length,
        ),
        (BodyPart::HipsWidth, p.hip_half_width * 2.0),
        (BodyPart::UpperLeg, p.thigh),
        (BodyPart::LowerLeg, p.shin),
        (BodyPart::AnkleHeight, p.ankle_height),
        (BodyPart::FootLength, p.foot_length),
        (BodyPart::ShouldersWidth, p.shoulder_half_width * 2.0),
        (BodyPart::ShoulderDrop, p.shoulder_drop),
        (BodyPart::UpperArm, p.upper_arm),
        (BodyPart::LowerArm, p.forearm),
    ];
    for (part, meters) in values {
        out.push(ProportionEntry {
            part,
            mm: mm(meters),
            derived: stored.get(part).is_none(),
        });
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_round_trips_and_rejects_nonsense() {
        let mut stored = BodyProportionsMm::default();
        assert!(stored.is_empty());
        assert_eq!(stored.format(), "");
        assert!(stored.set(BodyPart::UpperLeg, Some(470)));
        assert!(stored.set(BodyPart::LowerArm, Some(260)));
        assert!(!stored.set(BodyPart::Spine, Some(500)), "spine is derived");
        assert!(!stored.set(BodyPart::HandZ, Some(10)), "SlimeVR only");
        assert_eq!(stored.format(), "upper_leg:470,lower_arm:260");
        assert_eq!(BodyProportionsMm::parse(&stored.format()), Some(stored));
        assert_eq!(
            BodyProportionsMm::parse("upper_leg:470, wings:3,lower_arm:260"),
            Some(stored)
        );
        assert_eq!(BodyProportionsMm::parse("upper_leg:x"), None);
        assert_eq!(BodyProportionsMm::parse("upper_leg:5000"), None, "range");
        assert!(stored.set(BodyPart::UpperLeg, None));
        assert_eq!(stored.get(BodyPart::UpperLeg), None);
    }

    #[test]
    fn wire_reports_values_and_which_are_derived() {
        let mut stored = BodyProportionsMm::default();
        stored.set(BodyPart::UpperLeg, Some(480));
        assert!(stored.fits(1.75));
        let wire = estimated_wire(3, TrackingResult::Done, 1.75, &stored);
        assert_eq!(wire.source, ProportionSource::Estimated);
        assert_eq!(wire.height_mm, 1_750);
        let leg = wire.get(BodyPart::UpperLeg).unwrap();
        assert_eq!((leg.mm, leg.derived), (480, false));
        let spine = wire.get(BodyPart::Spine).unwrap();
        assert!(spine.derived && spine.mm > 250);
        assert!(wire.get(BodyPart::Neck).unwrap().derived);
        assert_eq!(wire.count, 12);
        // Legs too long for this height do not fit.
        let mut absurd = BodyProportionsMm::default();
        absurd.set(BodyPart::UpperLeg, Some(700));
        absurd.set(BodyPart::LowerLeg, Some(700));
        assert!(!absurd.fits(1.60));
    }
}
