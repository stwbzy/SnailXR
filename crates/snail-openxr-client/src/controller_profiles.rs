//! Additional OpenXR controller interaction profiles beyond Meta Touch / Touch
//! Plus and PICO. Each entry carries the exact binding subset verified against
//! the Khronos OpenXR registry (`xr.xml`), because a single unsupported
//! component path makes `xrSuggestInteractionProfileBindings` reject the whole
//! profile.

/// Which subset of `ActionProbe`'s actions matches the interaction profile's
/// supported component paths in `xr.xml`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BindingLayout {
    /// Same component paths as `/interaction_profiles/oculus/touch_controller`
    /// (including `thumbrest/touch`).
    FullTouch,
    /// HTC Vive Focus 3 / XR Elite / Focus Vision: Touch components except
    /// capacitive face-button touch (`a/b/x/y/touch`).
    ViveFocus3,
    /// Play For Dream / YVR: Touch components except `thumbrest/touch` and
    /// analog `squeeze/value` (uses boolean `squeeze/click` instead).
    YvrTouch,
    /// Khronos cross-vendor generic controller (`XR_KHR_generic_controller`):
    /// `primary/click`, `secondary/click`, `trigger/value`, `squeeze/value`,
    /// `thumbstick`, `thumbstick/click`, `grip/pose`, `aim/pose`, `haptic`.
    KhrGeneric,
}

/// Extension flags queried from `xrEnumerateInstanceExtensionProperties` that
/// gate extra controller profiles.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub(crate) struct ExtraControllerExtensions {
    pub meta_touch_plus: bool,
    pub fb_touch_pro: bool,
    pub htc_vive_focus3: bool,
    pub yvr_controller: bool,
    pub khr_generic: bool,
}

/// One extra controller interaction profile to suggest to the OpenXR runtime.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ExtraControllerProfile {
    pub path: &'static str,
    pub label: &'static str,
    pub layout: BindingLayout,
}

const TOUCH_PRO: ExtraControllerProfile = ExtraControllerProfile {
    path: "/interaction_profiles/facebook/touch_controller_pro",
    label: "Meta Touch Pro full controller + haptics",
    layout: BindingLayout::FullTouch,
};

const VIVE_FOCUS3: ExtraControllerProfile = ExtraControllerProfile {
    path: "/interaction_profiles/htc/vive_focus3_controller",
    label: "HTC Vive Focus 3 / XR Elite / Vision controller",
    layout: BindingLayout::ViveFocus3,
};

const YVR_TOUCH: ExtraControllerProfile = ExtraControllerProfile {
    path: "/interaction_profiles/yvr/touch_controller_yvr",
    label: "Play For Dream / YVR Touch controller",
    layout: BindingLayout::YvrTouch,
};

const KHR_GENERIC: ExtraControllerProfile = ExtraControllerProfile {
    path: "/interaction_profiles/khr/generic_controller",
    label: "Khronos generic controller",
    layout: BindingLayout::KhrGeneric,
};

/// Returns the extra controller profiles to suggest for this runtime.
///
/// Meta Quest runtimes (`meta_touch_plus || fb_touch_pro`) only receive Meta's
/// own Touch Pro profile so Quest keeps its verified bindings untouched.
/// Non-Meta runtimes receive whichever vendor/Khronos profiles their extension
/// list advertises.
pub(crate) fn extra_profiles_to_suggest(
    ext: ExtraControllerExtensions,
) -> Vec<ExtraControllerProfile> {
    let mut profiles = Vec::new();
    if ext.fb_touch_pro {
        profiles.push(TOUCH_PRO);
    }
    let meta_runtime = ext.meta_touch_plus || ext.fb_touch_pro;
    if meta_runtime {
        return profiles;
    }
    if ext.htc_vive_focus3 {
        profiles.push(VIVE_FOCUS3);
    }
    if ext.yvr_controller {
        profiles.push(YVR_TOUCH);
    }
    if ext.khr_generic {
        profiles.push(KHR_GENERIC);
    }
    profiles
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meta_quest_only_adds_touch_pro_when_advertised() {
        let quest_plus_only = ExtraControllerExtensions {
            meta_touch_plus: true,
            htc_vive_focus3: true,
            khr_generic: true,
            ..Default::default()
        };
        assert!(extra_profiles_to_suggest(quest_plus_only).is_empty());

        let quest_pro = ExtraControllerExtensions {
            meta_touch_plus: true,
            fb_touch_pro: true,
            htc_vive_focus3: true,
            khr_generic: true,
            ..Default::default()
        };
        assert_eq!(extra_profiles_to_suggest(quest_pro), vec![TOUCH_PRO]);
    }

    #[test]
    fn non_meta_runtimes_get_their_advertised_profiles() {
        let vive = ExtraControllerExtensions {
            htc_vive_focus3: true,
            ..Default::default()
        };
        assert_eq!(extra_profiles_to_suggest(vive), vec![VIVE_FOCUS3]);

        let yvr = ExtraControllerExtensions {
            yvr_controller: true,
            ..Default::default()
        };
        assert_eq!(extra_profiles_to_suggest(yvr), vec![YVR_TOUCH]);

        let steam_frame = ExtraControllerExtensions {
            htc_vive_focus3: true,
            khr_generic: true,
            ..Default::default()
        };
        assert_eq!(
            extra_profiles_to_suggest(steam_frame),
            vec![VIVE_FOCUS3, KHR_GENERIC]
        );
    }

    #[test]
    fn all_profile_paths_are_valid_and_distinct() {
        let all = [TOUCH_PRO, VIVE_FOCUS3, YVR_TOUCH, KHR_GENERIC];
        for (idx, profile) in all.iter().enumerate() {
            let tail = profile
                .path
                .strip_prefix("/interaction_profiles/")
                .expect("interaction profile prefix");
            assert!(tail.contains('/'), "vendor/device path expected: {tail}");
            assert!(tail
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'/'));
            assert!(all[..idx].iter().all(|other| other.path != profile.path));
        }
    }
}
