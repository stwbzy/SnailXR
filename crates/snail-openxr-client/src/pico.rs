//! The controllers of PICO headsets. They carry the buttons of a Touch
//! controller except the thumb rest, so they share its actions.

/// An interaction profile of a PICO controller.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct PicoProfile {
    pub path: &'static str,
    pub label: &'static str,
    /// Only with `XR_BD_ultra_controller_interaction`. The others are
    /// suggested even where `XR_BD_controller_interaction` is not listed:
    /// PICO 4 runtimes have taken them without announcing it, and a runtime
    /// that does not know a profile just refuses it.
    pub needs_ultra_extension: bool,
}

const PROFILES: [PicoProfile; 4] = [
    PicoProfile {
        path: "/interaction_profiles/bytedance/pico_neo3_controller",
        label: "PICO Neo3 controller",
        needs_ultra_extension: false,
    },
    PicoProfile {
        path: "/interaction_profiles/bytedance/pico4_controller",
        label: "PICO 4 controller",
        needs_ultra_extension: false,
    },
    // Name the PICO 4 Ultra used before its extension was published.
    PicoProfile {
        path: "/interaction_profiles/bytedance/pico4s_controller",
        label: "PICO 4 Ultra controller (pico4s)",
        needs_ultra_extension: false,
    },
    PicoProfile {
        path: "/interaction_profiles/bytedance/pico_ultra_controller_bd",
        label: "PICO 4 Ultra controller",
        needs_ultra_extension: true,
    },
];

/// The profiles to suggest. None where the runtime has the Meta controllers:
/// a Quest keeps exactly the bindings it had.
pub(crate) fn profiles_to_suggest(
    meta_controllers: bool,
    ultra_extension: bool,
) -> impl Iterator<Item = PicoProfile> {
    PROFILES
        .into_iter()
        .filter(move |_| !meta_controllers)
        .filter(move |profile| ultra_extension || !profile.needs_ultra_extension)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quest_suggests_no_pico_profile() {
        assert_eq!(profiles_to_suggest(true, false).count(), 0);
        assert_eq!(profiles_to_suggest(true, true).count(), 0);
    }

    #[test]
    fn the_ultra_profile_waits_for_its_extension() {
        let paths = |ultra| {
            profiles_to_suggest(false, ultra)
                .map(|profile| profile.path)
                .collect::<Vec<_>>()
        };
        let ultra = "/interaction_profiles/bytedance/pico_ultra_controller_bd";
        assert_eq!(paths(false).len(), 3);
        assert!(!paths(false).contains(&ultra));
        assert_eq!(paths(true).len(), 4);
        assert!(paths(true).contains(&ultra));
    }

    #[test]
    fn every_profile_is_a_distinct_valid_path() {
        for (index, profile) in PROFILES.iter().enumerate() {
            let name = profile
                .path
                .strip_prefix("/interaction_profiles/bytedance/")
                .expect("PICO profiles are ByteDance's");
            assert!(name
                .bytes()
                .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_'));
            assert!(PROFILES[..index]
                .iter()
                .all(|other| other.path != profile.path));
        }
    }
}
