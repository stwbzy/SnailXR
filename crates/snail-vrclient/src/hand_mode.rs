//! Per-hand input mode (physical Touch Plus controller vs. optical hand) and the OpenVR
//! controller profile each mode is served with (plan FT-1).
//!
//! With a physical controller the hand stays `oculus_touch`. When the user puts the controller
//! down and the Quest tracks the bare hand, a game that ships a pure hand-tracking binding
//! (`svl_hand_interaction_augmented` from Steam Link, `vd_hand_controller` from Virtual
//! Desktop: VRChat ships both) sees that controller type instead. Those bindings carry no
//! `sources`, only pose, skeleton and haptics, so the game drives the fingers from the 31-bone
//! skeleton (`VRSkeletalTracking_Full`) and no `gesture_*` action fires from synthetic pinches.
//!
//! `SNAILXR_HAND_PROFILE` (read once): `auto` (default) switches per hand, `optical` serves the
//! optical profile from the first frame (for games that cache the controller type per device
//! index), `touch` keeps the legacy `oculus_touch` behaviour.

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use snail_core::{HandTrackingHand, HAND_FLAG_TRACKED};
use snail_local_ipc::TouchPlusControllerState;

use crate::abi::{
    EVREventType, VREvent_Input_BindingsLoaded, VREvent_TrackedDeviceActivated,
    VREvent_TrackedDeviceDeactivated, VREvent_TrackedDeviceUpdated,
};

/// How a hand reaches the runtime right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum ControllerInputMode {
    Disconnected = 0,
    PhysicalTouch = 1,
    OpticalHand = 2,
}

impl ControllerInputMode {
    pub const fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::PhysicalTouch,
            2 => Self::OpticalHand,
            _ => Self::Disconnected,
        }
    }

    pub const fn is_connected(self) -> bool {
        !matches!(self, Self::Disconnected)
    }
}

/// A physical controller wins; otherwise a tracked, well-formed optical hand; otherwise nothing.
pub fn classify(
    ctrl: &TouchPlusControllerState,
    hand: Option<HandTrackingHand>,
) -> ControllerInputMode {
    if ctrl.connected {
        ControllerInputMode::PhysicalTouch
    } else if hand.is_some_and(|h| (h.flags & HAND_FLAG_TRACKED) != 0 && h.is_well_formed()) {
        ControllerInputMode::OpticalHand
    } else {
        ControllerInputMode::Disconnected
    }
}

/// Pure hand-tracking controller profile declared by the game's action manifest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum OpticalProfile {
    /// Steam Link hand tracking.
    SteamLink = 1,
    /// Virtual Desktop hand tracking.
    VirtualDesktop = 2,
}

impl OpticalProfile {
    /// Preference order when a manifest declares both.
    pub const PREFERENCE: [Self; 2] = [Self::SteamLink, Self::VirtualDesktop];

    pub const fn controller_type(self) -> &'static str {
        match self {
            Self::SteamLink => "svl_hand_interaction_augmented",
            Self::VirtualDesktop => "vd_hand_controller",
        }
    }

    pub const fn input_profile_path(self) -> &'static str {
        match self {
            Self::SteamLink => "{steamlink}/input/svl_hand_interaction_augmented_profile.json",
            Self::VirtualDesktop => "{virtualdesktop}/input/vd_hand_controller_profile.json",
        }
    }

    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::SteamLink),
            2 => Some(Self::VirtualDesktop),
            _ => None,
        }
    }

    pub fn from_controller_type(ctype: &str) -> Option<Self> {
        Self::PREFERENCE
            .into_iter()
            .find(|p| p.controller_type() == ctype)
    }
}

/// `SNAILXR_HAND_PROFILE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandProfilePolicy {
    Auto,
    Optical,
    Touch,
}

impl HandProfilePolicy {
    pub fn parse(raw: Option<&str>) -> Self {
        match raw.map(|s| s.trim().to_ascii_lowercase()).as_deref() {
            Some("optical" | "hand" | "hands") => Self::Optical,
            Some("touch" | "oculus_touch" | "legacy") => Self::Touch,
            Some("" | "auto") | None => Self::Auto,
            Some(other) => {
                eprintln!(
                    "[snail-vrclient] SNAILXR_HAND_PROFILE={other:?} is not auto|optical|touch; using auto"
                );
                Self::Auto
            }
        }
    }

    pub fn from_env() -> Self {
        static POLICY: OnceLock<HandProfilePolicy> = OnceLock::new();
        *POLICY.get_or_init(|| Self::parse(std::env::var("SNAILXR_HAND_PROFILE").ok().as_deref()))
    }
}

/// `true` when the hand is served with the optical profile (controller type, properties and
/// the optical binding's sources).
pub fn uses_optical_profile(
    policy: HandProfilePolicy,
    mode: ControllerInputMode,
    optical: Option<OpticalProfile>,
) -> bool {
    optical.is_some()
        && match policy {
            HandProfilePolicy::Touch => false,
            HandProfilePolicy::Optical => true,
            HandProfilePolicy::Auto => mode == ControllerInputMode::OpticalHand,
        }
}

/// `true` when synthetic Touch inputs from pinches must not reach the game: the game has an
/// optical profile and the policy may use it. Covers the debounce window before the profile
/// switches, so a pinch while the controller is being put down never fires a gesture.
pub fn suppress_synthetic_inputs(
    policy: HandProfilePolicy,
    optical: Option<OpticalProfile>,
) -> bool {
    optical.is_some() && policy != HandProfilePolicy::Touch
}

/// OpenVR events for a hand that changes mode. A physical↔optical swap re-announces the device
/// so the game reads its controller type, skeletal level and bindings again.
pub fn transition_events(
    prev: ControllerInputMode,
    next: ControllerInputMode,
    profile_swaps: bool,
) -> &'static [EVREventType] {
    use ControllerInputMode::{Disconnected, OpticalHand, PhysicalTouch};
    const ACTIVATED: &[EVREventType] = &[VREvent_TrackedDeviceActivated];
    const DEACTIVATED: &[EVREventType] = &[VREvent_TrackedDeviceDeactivated];
    const SWAP: &[EVREventType] = &[
        VREvent_TrackedDeviceDeactivated,
        VREvent_TrackedDeviceActivated,
        VREvent_TrackedDeviceUpdated,
        VREvent_Input_BindingsLoaded,
    ];
    match (prev, next) {
        (Disconnected, PhysicalTouch | OpticalHand) => ACTIVATED,
        (PhysicalTouch | OpticalHand, Disconnected) => DEACTIVATED,
        (PhysicalTouch, OpticalHand) | (OpticalHand, PhysicalTouch) if profile_swaps => SWAP,
        _ => &[],
    }
}

/// Physical↔optical swaps must hold this long before they count, so a controller that blinks
/// while it is being put down does not re-announce the device twice.
pub const SWAP_DEBOUNCE: Duration = Duration::from_millis(200);

/// Debounces physical↔optical swaps per hand; connects and disconnects pass through at once,
/// as before.
#[derive(Clone, Copy, Debug)]
pub struct ModeDebouncer {
    stable: [ControllerInputMode; 2],
    pending: [Option<(ControllerInputMode, Instant)>; 2],
}

impl Default for ModeDebouncer {
    fn default() -> Self {
        Self {
            stable: [ControllerInputMode::Disconnected; 2],
            pending: [None; 2],
        }
    }
}

impl ModeDebouncer {
    pub fn stable(&self) -> [ControllerInputMode; 2] {
        self.stable
    }

    /// Feeds the raw modes; returns `(hand, previous, new)` for each hand whose stable mode
    /// changed.
    pub fn update(
        &mut self,
        raw: [ControllerInputMode; 2],
        now: Instant,
    ) -> Vec<(usize, ControllerInputMode, ControllerInputMode)> {
        let mut out = Vec::new();
        for (i, next) in raw.into_iter().enumerate() {
            let prev = self.stable[i];
            if next == prev {
                self.pending[i] = None;
                continue;
            }
            let swap = prev.is_connected() && next.is_connected();
            let commit = if swap {
                match self.pending[i] {
                    Some((mode, since)) if mode == next => {
                        now.duration_since(since) >= SWAP_DEBOUNCE
                    }
                    _ => {
                        self.pending[i] = Some((next, now));
                        false
                    }
                }
            } else {
                true
            };
            if commit {
                self.stable[i] = next;
                self.pending[i] = None;
                out.push((i, prev, next));
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ControllerInputMode::{Disconnected, OpticalHand, PhysicalTouch};

    fn tracked_hand() -> HandTrackingHand {
        HandTrackingHand {
            flags: HAND_FLAG_TRACKED,
            ..HandTrackingHand::default()
        }
    }

    #[test]
    fn classify_prefers_the_physical_controller() {
        let mut ctrl = TouchPlusControllerState::DISCONNECTED;
        assert_eq!(classify(&ctrl, None), Disconnected);
        assert_eq!(
            classify(&ctrl, Some(HandTrackingHand::default())),
            Disconnected
        );
        assert_eq!(classify(&ctrl, Some(tracked_hand())), OpticalHand);
        ctrl.connected = true;
        assert_eq!(classify(&ctrl, Some(tracked_hand())), PhysicalTouch);
        let mut broken = tracked_hand();
        broken.wrist_orientation = [0.0; 4];
        ctrl.connected = false;
        assert_eq!(classify(&ctrl, Some(broken)), Disconnected);
    }

    #[test]
    fn policy_parses_and_selects_profile() {
        assert_eq!(HandProfilePolicy::parse(None), HandProfilePolicy::Auto);
        assert_eq!(
            HandProfilePolicy::parse(Some("OPTICAL")),
            HandProfilePolicy::Optical
        );
        assert_eq!(
            HandProfilePolicy::parse(Some("touch")),
            HandProfilePolicy::Touch
        );
        assert_eq!(
            HandProfilePolicy::parse(Some("bogus")),
            HandProfilePolicy::Auto
        );

        let svl = Some(OpticalProfile::SteamLink);
        assert!(uses_optical_profile(
            HandProfilePolicy::Auto,
            OpticalHand,
            svl
        ));
        assert!(!uses_optical_profile(
            HandProfilePolicy::Auto,
            PhysicalTouch,
            svl
        ));
        assert!(!uses_optical_profile(
            HandProfilePolicy::Auto,
            OpticalHand,
            None
        ));
        assert!(uses_optical_profile(
            HandProfilePolicy::Optical,
            PhysicalTouch,
            svl
        ));
        assert!(!uses_optical_profile(
            HandProfilePolicy::Touch,
            OpticalHand,
            svl
        ));
        assert!(suppress_synthetic_inputs(HandProfilePolicy::Auto, svl));
        assert!(!suppress_synthetic_inputs(HandProfilePolicy::Touch, svl));
        assert!(!suppress_synthetic_inputs(HandProfilePolicy::Auto, None));
    }

    #[test]
    fn transitions_emit_the_expected_events() {
        assert_eq!(
            transition_events(Disconnected, OpticalHand, true),
            &[VREvent_TrackedDeviceActivated]
        );
        assert_eq!(
            transition_events(PhysicalTouch, Disconnected, true),
            &[VREvent_TrackedDeviceDeactivated]
        );
        assert_eq!(
            transition_events(PhysicalTouch, OpticalHand, true),
            &[
                VREvent_TrackedDeviceDeactivated,
                VREvent_TrackedDeviceActivated,
                VREvent_TrackedDeviceUpdated,
                VREvent_Input_BindingsLoaded,
            ]
        );
        // Legacy behaviour: without a profile swap the device stays as it is.
        assert!(transition_events(OpticalHand, PhysicalTouch, false).is_empty());
        assert!(transition_events(OpticalHand, OpticalHand, true).is_empty());
    }

    #[test]
    fn debouncer_holds_swaps_but_not_connects() {
        let t0 = Instant::now();
        let mut d = ModeDebouncer::default();
        assert_eq!(
            d.update([PhysicalTouch, Disconnected], t0),
            vec![(0, Disconnected, PhysicalTouch)]
        );
        // A swap shorter than the debounce never commits.
        assert!(d.update([OpticalHand, Disconnected], t0).is_empty());
        assert!(d
            .update(
                [PhysicalTouch, Disconnected],
                t0 + Duration::from_millis(50)
            )
            .is_empty());
        assert_eq!(d.stable(), [PhysicalTouch, Disconnected]);
        // A held swap commits once.
        let t1 = t0 + Duration::from_millis(100);
        assert!(d.update([OpticalHand, Disconnected], t1).is_empty());
        assert_eq!(
            d.update([OpticalHand, Disconnected], t1 + SWAP_DEBOUNCE),
            vec![(0, PhysicalTouch, OpticalHand)]
        );
        assert!(d
            .update([OpticalHand, Disconnected], t1 + SWAP_DEBOUNCE * 2)
            .is_empty());
        // Losing the hand deactivates at once.
        assert_eq!(
            d.update([Disconnected, Disconnected], t1 + SWAP_DEBOUNCE * 2),
            vec![(0, OpticalHand, Disconnected)]
        );
    }
}
