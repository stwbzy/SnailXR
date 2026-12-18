//! v0.17 tracking control (`TRACKING_V1`, plan `TRACKING_BUBBLE_PLAN.md`):
//! the headset's «Tracking» bubble drives physical trackers through SlimeVR
//! (resets, pause, tracker list) and edits body proportions of either source.
//! Which source feeds the game is setting 38 (`BODY_SOURCE`).

use crate::types::Sequence;

/// Where a physical tracker is strapped ([`TrackerEntry::role`]). SnailXR's
/// own ids, mapped from SlimeVR's body parts by the PC.
pub mod tracker_place {
    pub const NONE: u8 = 0;
    pub const HEAD: u8 = 1;
    pub const NECK: u8 = 2;
    pub const UPPER_CHEST: u8 = 3;
    pub const CHEST: u8 = 4;
    pub const WAIST: u8 = 5;
    pub const HIP: u8 = 6;
    pub const LEFT_UPPER_LEG: u8 = 7;
    pub const RIGHT_UPPER_LEG: u8 = 8;
    pub const LEFT_LOWER_LEG: u8 = 9;
    pub const RIGHT_LOWER_LEG: u8 = 10;
    pub const LEFT_FOOT: u8 = 11;
    pub const RIGHT_FOOT: u8 = 12;
    pub const LEFT_UPPER_ARM: u8 = 13;
    pub const RIGHT_UPPER_ARM: u8 = 14;
    pub const LEFT_LOWER_ARM: u8 = 15;
    pub const RIGHT_LOWER_ARM: u8 = 16;
    pub const LEFT_HAND: u8 = 17;
    pub const RIGHT_HAND: u8 = 18;
    pub const LEFT_SHOULDER: u8 = 19;
    pub const RIGHT_SHOULDER: u8 = 20;
    /// Largest valid id.
    pub const MAX: u8 = 20;
}

/// Most trackers a [`TrackingStatus`] lists.
pub const MAX_TRACKING_ENTRIES: usize = 16;

/// Most parts a [`BodyProportions`] carries.
pub const MAX_PROPORTION_PARTS: usize = 24;

/// Largest proportion value in millimetres (either sign).
pub const MAX_PROPORTION_MM: i16 = 3_000;

/// Body source a proportion message is about (wire values of setting 38).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum ProportionSource {
    /// The PC's estimator (`snail-body`).
    Estimated = 1,
    /// SlimeVR's skeleton (it keeps them; the headset only edits them).
    SlimeVr = 2,
}

impl ProportionSource {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::Estimated),
            2 => Some(Self::SlimeVr),
            _ => None,
        }
    }
}

/// A body measurement. SnailXR's own ids: the PC maps them to SlimeVR's
/// `SkeletonBone` and to the estimator's proportions, so neither enum leaks
/// onto the wire.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u8)]
pub enum BodyPart {
    Head = 1,
    Neck = 2,
    UpperChest = 3,
    Chest = 4,
    Waist = 5,
    Hip = 6,
    HipsWidth = 7,
    UpperLeg = 8,
    LowerLeg = 9,
    FootLength = 10,
    FootShift = 11,
    SkeletonOffset = 12,
    ShouldersDistance = 13,
    ShouldersWidth = 14,
    UpperArm = 15,
    LowerArm = 16,
    HandY = 17,
    HandZ = 18,
    ElbowOffset = 19,
    ChestOffset = 20,
    HipOffset = 21,
    /// Estimator only: neck base to hips along the spine.
    Spine = 22,
    /// Estimator only: where the chest tracker sits along the spine.
    ChestAlongSpine = 23,
    /// Estimator only: ankle joint above the floor.
    AnkleHeight = 24,
    /// Estimator only: shoulder joints below the neck base.
    ShoulderDrop = 25,
}

impl BodyPart {
    pub const ALL: [Self; 25] = [
        Self::Head,
        Self::Neck,
        Self::UpperChest,
        Self::Chest,
        Self::Waist,
        Self::Hip,
        Self::HipsWidth,
        Self::UpperLeg,
        Self::LowerLeg,
        Self::FootLength,
        Self::FootShift,
        Self::SkeletonOffset,
        Self::ShouldersDistance,
        Self::ShouldersWidth,
        Self::UpperArm,
        Self::LowerArm,
        Self::HandY,
        Self::HandZ,
        Self::ElbowOffset,
        Self::ChestOffset,
        Self::HipOffset,
        Self::Spine,
        Self::ChestAlongSpine,
        Self::AnkleHeight,
        Self::ShoulderDrop,
    ];

    pub const fn from_wire(value: u8) -> Option<Self> {
        if value == 0 || value as usize > Self::ALL.len() {
            None
        } else {
            Some(Self::ALL[value as usize - 1])
        }
    }

    /// Offsets may be negative; lengths may not.
    pub const fn signed(self) -> bool {
        matches!(
            self,
            Self::FootShift
                | Self::SkeletonOffset
                | Self::HandY
                | Self::HandZ
                | Self::ElbowOffset
                | Self::ChestOffset
                | Self::HipOffset
        )
    }
}

/// SlimeVR reset kinds (its keybinds).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum SlimeReset {
    /// Quick: heading only.
    Yaw = 0,
    /// Full: stand straight, look ahead.
    Full = 1,
    /// Mounting: ski pose, finds how trackers are strapped.
    Mounting = 2,
}

impl SlimeReset {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Yaw),
            1 => Some(Self::Full),
            2 => Some(Self::Mounting),
            _ => None,
        }
    }
}

/// What a [`TrackingCommand`] asks for.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum TrackingRequest {
    /// Reset SlimeVR trackers after `delay_s` seconds (0–10).
    SlimeReset { kind: SlimeReset, delay_s: u8 },
    /// Pause (`true`) or resume SlimeVR's skeleton.
    SlimePause(bool),
    /// Send the proportions of `source` (answered with [`BodyProportions`]).
    ProportionsGet(ProportionSource),
    /// Set one proportion of `source`, in millimetres.
    ProportionSet {
        source: ProportionSource,
        part: BodyPart,
        mm: i16,
    },
    /// Back to defaults: from the height (estimated) or SlimeVR's reset.
    ProportionsReset(ProportionSource),
    /// Only report the state.
    Status,
}

/// Headset to PC, reliable (`v0.17`, `TRACKING_V1`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TrackingCommand {
    /// Nonzero; echoed by the answer.
    pub sequence: Sequence,
    pub request: TrackingRequest,
}

/// Outcome carried by a [`TrackingStatus`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum TrackingResult {
    /// A state report, an accepted request still running, or unsolicited.
    Report = 0,
    Done = 1,
    Failed = 2,
    /// SlimeVR is not reachable (no server, or its GUI port is closed).
    Unavailable = 3,
    /// Another request is still running.
    Busy = 4,
    /// This SlimeVR version does not answer that request.
    Unsupported = 5,
}

impl TrackingResult {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Report),
            1 => Some(Self::Done),
            2 => Some(Self::Failed),
            3 => Some(Self::Unavailable),
            4 => Some(Self::Busy),
            5 => Some(Self::Unsupported),
            _ => None,
        }
    }
}

/// How far the PC reaches SlimeVR.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum SlimeLink {
    /// The bridge is switched off on the PC (`SNAILXR_SLIMEVR=0`).
    #[default]
    Disabled = 0,
    /// No SlimeVR server found.
    NoServer = 1,
    /// Poses flow (driver socket), but the control port is closed: trackers
    /// work, resets and proportions do not.
    DriverOnly = 2,
    /// Poses and control.
    Connected = 3,
}

impl SlimeLink {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Disabled),
            1 => Some(Self::NoServer),
            2 => Some(Self::DriverOnly),
            3 => Some(Self::Connected),
            _ => None,
        }
    }
}

/// State of one physical tracker.
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
#[repr(u8)]
pub enum TrackerHealth {
    #[default]
    Disconnected = 0,
    Ok = 1,
    Busy = 2,
    Error = 3,
    Occluded = 4,
    TimedOut = 5,
    /// The supervisor found its pose anomalous and the game gets the last
    /// good one (`v0.23`, Meta source only).
    Held = 6,
}

impl TrackerHealth {
    pub(crate) const fn from_wire(value: u8) -> Option<Self> {
        match value {
            0 => Some(Self::Disconnected),
            1 => Some(Self::Ok),
            2 => Some(Self::Busy),
            3 => Some(Self::Error),
            4 => Some(Self::Occluded),
            5 => Some(Self::TimedOut),
            6 => Some(Self::Held),
            _ => None,
        }
    }
}

/// One physical tracker in a [`TrackingStatus`].
#[derive(Clone, Copy, Debug, Default, Eq, Hash, PartialEq)]
pub struct TrackerEntry {
    /// Where it is strapped: a [`tracker_place`] id, 0 when unassigned.
    pub role: u8,
    pub health: TrackerHealth,
    /// Battery `0..=100`, `None` when unknown.
    pub battery_percent: Option<u8>,
    /// Updates per second.
    pub tps: u16,
}

/// PC to headset, reliable (`v0.17`, `TRACKING_V1`): answers every
/// [`TrackingCommand`] (except [`TrackingRequest::ProportionsGet`]) and is
/// sent unsolicited (`sequence = 0`, at most a few per second) on change.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct TrackingStatus {
    pub sequence: Sequence,
    pub result: TrackingResult,
    /// Active source (setting 38): 0 off, 1 estimated, 2 SlimeVR,
    /// 3 Standable, 4 Meta (`v0.23`).
    pub source: u8,
    pub link: SlimeLink,
    /// SlimeVR's skeleton is paused.
    pub paused: bool,
    /// A reset in progress: kind and `0..=100`.
    pub resetting: Option<(SlimeReset, u8)>,
    /// `0..=MAX_TRACKING_ENTRIES`.
    pub count: u8,
    pub trackers: [TrackerEntry; MAX_TRACKING_ENTRIES],
}

impl TrackingStatus {
    /// The listed trackers.
    pub fn entries(&self) -> &[TrackerEntry] {
        &self.trackers[..usize::from(self.count).min(MAX_TRACKING_ENTRIES)]
    }
}

/// One proportion of a [`BodyProportions`].
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct ProportionEntry {
    pub part: BodyPart,
    /// Millimetres; negative only for [`BodyPart::signed`] parts.
    pub mm: i16,
    /// Derived from the height (estimator default), not set by hand.
    pub derived: bool,
}

impl ProportionEntry {
    const PLACEHOLDER: Self = Self {
        part: BodyPart::Head,
        mm: 0,
        derived: false,
    };
}

/// PC to headset, reliable (`v0.17`, `TRACKING_V1`): the proportions of one
/// source, answering [`TrackingRequest::ProportionsGet`] /
/// [`TrackingRequest::ProportionSet`] / [`TrackingRequest::ProportionsReset`]
/// (same `sequence`) or after they change elsewhere (`sequence = 0`).
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct BodyProportions {
    pub sequence: Sequence,
    pub result: TrackingResult,
    pub source: ProportionSource,
    /// Body height in millimetres, 0 if unknown.
    pub height_mm: u16,
    /// `0..=MAX_PROPORTION_PARTS`, each part at most once.
    pub count: u8,
    pub parts: [ProportionEntry; MAX_PROPORTION_PARTS],
}

impl BodyProportions {
    /// Empty proportions of `source`.
    pub const fn empty(
        sequence: Sequence,
        result: TrackingResult,
        source: ProportionSource,
    ) -> Self {
        Self {
            sequence,
            result,
            source,
            height_mm: 0,
            count: 0,
            parts: [ProportionEntry::PLACEHOLDER; MAX_PROPORTION_PARTS],
        }
    }

    pub fn entries(&self) -> &[ProportionEntry] {
        &self.parts[..usize::from(self.count).min(MAX_PROPORTION_PARTS)]
    }

    /// Appends a part; `false` when full.
    pub fn push(&mut self, entry: ProportionEntry) -> bool {
        let index = usize::from(self.count);
        if index >= MAX_PROPORTION_PARTS {
            return false;
        }
        self.parts[index] = entry;
        self.count += 1;
        true
    }

    pub fn get(&self, part: BodyPart) -> Option<ProportionEntry> {
        self.entries().iter().copied().find(|e| e.part == part)
    }
}
