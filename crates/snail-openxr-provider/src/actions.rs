//! OpenXR path interning, action sets, interaction profile bindings
//! (Meta Touch Plus, Oculus Touch, KHR Simple), action state sync,
//! action spaces, and nonblocking haptic feedback dispatch.

use std::collections::HashMap;
use std::ffi::{c_char, CStr};

use openxr_sys::{self as xr, Handle};
use snail_core::{Pose, PoseSample};
use snail_local_ipc::{touch_plus_buttons, HapticPulseCmd, TouchPlusControllerState};
use snail_runtime::RigidTransform;

use super::*;

pub(crate) const MAX_ACTION_SPACES: usize = 64;
pub(crate) const MAX_ACTION_SETS: usize = 32;
pub(crate) const MAX_ACTIONS: usize = 256;

pub(crate) const USER_HAND_LEFT: &str = "/user/hand/left";
pub(crate) const USER_HAND_RIGHT: &str = "/user/hand/right";

pub(crate) const PROFILE_META_TOUCH_PLUS: &str = "/interaction_profiles/meta/touch_controller_plus";
pub(crate) const PROFILE_OCULUS_TOUCH: &str = "/interaction_profiles/oculus/touch_controller";
pub(crate) const PROFILE_KHR_SIMPLE: &str = "/interaction_profiles/khr/simple_controller";

/// Validates OpenXR §6.2 well-formed path strings.
pub(crate) fn validate_xr_path(path: &str) -> bool {
    if path.is_empty() || path.len() >= xr::MAX_PATH_LENGTH {
        return false;
    }
    if !path.starts_with('/') || path.ends_with('/') || path.contains("//") {
        return false;
    }
    if !path.bytes().all(|b| {
        b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.' | b'/')
    }) {
        return false;
    }
    path.split('/')
        .skip(1)
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// Bi-directional OpenXR `XrPath` interning table scoped to an `XrInstance`.
#[derive(Default)]
pub(crate) struct PathTable {
    strings: Vec<String>,
    by_str: HashMap<String, u64>,
}

impl PathTable {
    pub(crate) fn intern(&mut self, s: &str) -> Result<xr::Path, xr::Result> {
        if !validate_xr_path(s) {
            return Err(xr::Result::ERROR_PATH_FORMAT_INVALID);
        }
        if let Some(&id) = self.by_str.get(s) {
            return Ok(xr::Path::from_raw(id));
        }
        let id = (self.strings.len() as u64)
            .checked_add(1)
            .ok_or(xr::Result::ERROR_LIMIT_REACHED)?;
        self.strings.push(s.to_owned());
        self.by_str.insert(s.to_owned(), id);
        Ok(xr::Path::from_raw(id))
    }

    pub(crate) fn resolve(&self, path: xr::Path) -> Option<&str> {
        let raw = path.into_raw();
        if raw == 0 {
            return None;
        }
        self.strings.get((raw - 1) as usize).map(String::as_str)
    }

    pub(crate) fn lookup(&self, s: &str) -> Option<xr::Path> {
        self.by_str.get(s).copied().map(xr::Path::from_raw)
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum HandSide {
    Left = 0,
    Right = 1,
}

impl HandSide {
    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    #[allow(dead_code)]
    pub(crate) const fn user_path(self) -> &'static str {
        match self {
            Self::Left => USER_HAND_LEFT,
            Self::Right => USER_HAND_RIGHT,
        }
    }

    pub(crate) const fn localized_user_name(self) -> &'static str {
        match self {
            Self::Left => "Left Hand",
            Self::Right => "Right Hand",
        }
    }

    pub(crate) fn from_user_path(path: &str) -> Option<Self> {
        match path {
            USER_HAND_LEFT => Some(Self::Left),
            USER_HAND_RIGHT => Some(Self::Right),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash, Ord, PartialOrd)]
pub(crate) enum InteractionProfileKind {
    KhrSimpleController = 1,
    OculusTouchController = 2,
    MetaTouchControllerPlus = 3,
}

impl InteractionProfileKind {
    pub(crate) fn from_path(path: &str) -> Option<Self> {
        match path {
            PROFILE_META_TOUCH_PLUS => Some(Self::MetaTouchControllerPlus),
            PROFILE_OCULUS_TOUCH => Some(Self::OculusTouchController),
            PROFILE_KHR_SIMPLE => Some(Self::KhrSimpleController),
            _ => None,
        }
    }

    pub(crate) const fn path_str(self) -> &'static str {
        match self {
            Self::MetaTouchControllerPlus => PROFILE_META_TOUCH_PLUS,
            Self::OculusTouchController => PROFILE_OCULUS_TOUCH,
            Self::KhrSimpleController => PROFILE_KHR_SIMPLE,
        }
    }

    pub(crate) const fn localized_name(self) -> &'static str {
        match self {
            Self::MetaTouchControllerPlus => "Meta Quest Touch Plus Controller",
            Self::OculusTouchController => "Oculus Touch Controller",
            Self::KhrSimpleController => "Simple Controller",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum InputComponent {
    GripPose,
    AimPose,
    TriggerValue,
    TriggerClick,
    TriggerTouch,
    SqueezeValue,
    SqueezeClick,
    ThumbstickVec2,
    ThumbstickX,
    ThumbstickY,
    ThumbstickClick,
    ThumbstickTouch,
    ButtonA,
    ButtonATouch,
    ButtonB,
    ButtonBTouch,
    ButtonX,
    ButtonXTouch,
    ButtonY,
    ButtonYTouch,
    MenuClick,
    SystemClick,
    ThumbrestTouch,
    HapticOutput,
}

impl InputComponent {
    fn localized_name(self) -> &'static str {
        match self {
            Self::GripPose => "Grip Pose",
            Self::AimPose => "Aim Pose",
            Self::TriggerValue => "Trigger",
            Self::TriggerClick => "Trigger Click",
            Self::TriggerTouch => "Trigger Touch",
            Self::SqueezeValue => "Squeeze",
            Self::SqueezeClick => "Squeeze Click",
            Self::ThumbstickVec2 => "Thumbstick",
            Self::ThumbstickX => "Thumbstick X",
            Self::ThumbstickY => "Thumbstick Y",
            Self::ThumbstickClick => "Thumbstick Click",
            Self::ThumbstickTouch => "Thumbstick Touch",
            Self::ButtonA => "A Button",
            Self::ButtonATouch => "A Touch",
            Self::ButtonB => "B Button",
            Self::ButtonBTouch => "B Touch",
            Self::ButtonX => "X Button",
            Self::ButtonXTouch => "X Touch",
            Self::ButtonY => "Y Button",
            Self::ButtonYTouch => "Y Touch",
            Self::MenuClick => "Menu Button",
            Self::SystemClick => "System Button",
            Self::ThumbrestTouch => "Thumbrest Touch",
            Self::HapticOutput => "Haptic Output",
        }
    }

    fn compatible_with(self, action_type: xr::ActionType) -> bool {
        match self {
            Self::GripPose | Self::AimPose => action_type == xr::ActionType::POSE_INPUT,
            Self::HapticOutput => action_type == xr::ActionType::VIBRATION_OUTPUT,
            Self::ThumbstickVec2 => action_type == xr::ActionType::VECTOR2F_INPUT,
            Self::TriggerValue | Self::SqueezeValue | Self::ThumbstickX | Self::ThumbstickY => {
                matches!(
                    action_type,
                    xr::ActionType::FLOAT_INPUT | xr::ActionType::BOOLEAN_INPUT
                )
            }
            Self::TriggerClick
            | Self::TriggerTouch
            | Self::SqueezeClick
            | Self::ThumbstickClick
            | Self::ThumbstickTouch
            | Self::ButtonA
            | Self::ButtonATouch
            | Self::ButtonB
            | Self::ButtonBTouch
            | Self::ButtonX
            | Self::ButtonXTouch
            | Self::ButtonY
            | Self::ButtonYTouch
            | Self::MenuClick
            | Self::SystemClick
            | Self::ThumbrestTouch => matches!(
                action_type,
                xr::ActionType::BOOLEAN_INPUT | xr::ActionType::FLOAT_INPUT
            ),
        }
    }

    fn eval_bool(self, ctrl: &TouchPlusControllerState) -> bool {
        match self {
            Self::ButtonA => ctrl.buttons_pressed & touch_plus_buttons::A != 0,
            Self::ButtonATouch => ctrl.buttons_touched & touch_plus_buttons::A != 0,
            Self::ButtonB => ctrl.buttons_pressed & touch_plus_buttons::B != 0,
            Self::ButtonBTouch => ctrl.buttons_touched & touch_plus_buttons::B != 0,
            Self::ButtonX => ctrl.buttons_pressed & touch_plus_buttons::X != 0,
            Self::ButtonXTouch => ctrl.buttons_touched & touch_plus_buttons::X != 0,
            Self::ButtonY => ctrl.buttons_pressed & touch_plus_buttons::Y != 0,
            Self::ButtonYTouch => ctrl.buttons_touched & touch_plus_buttons::Y != 0,
            Self::MenuClick => ctrl.buttons_pressed & touch_plus_buttons::MENU != 0,
            Self::SystemClick => ctrl.buttons_pressed & touch_plus_buttons::SYSTEM != 0,
            Self::TriggerClick => {
                (ctrl.buttons_pressed & touch_plus_buttons::TRIGGER_CLICK != 0)
                    || ctrl.trigger >= 0.75
            }
            Self::TriggerValue => ctrl.trigger >= 0.5,
            Self::TriggerTouch => {
                (ctrl.buttons_touched & touch_plus_buttons::TRIGGER_CLICK != 0)
                    || ctrl.trigger > 0.05
            }
            Self::SqueezeClick => {
                (ctrl.buttons_pressed & touch_plus_buttons::GRIP_CLICK != 0) || ctrl.grip >= 0.75
            }
            Self::SqueezeValue => ctrl.grip >= 0.5,
            Self::ThumbstickClick => {
                ctrl.buttons_pressed & touch_plus_buttons::THUMBSTICK_CLICK != 0
            }
            Self::ThumbstickTouch => {
                ctrl.buttons_touched & touch_plus_buttons::THUMBSTICK_CLICK != 0
            }
            Self::ThumbrestTouch => {
                (ctrl.buttons_touched & touch_plus_buttons::THUMBREST != 0)
                    || (ctrl.buttons_pressed & touch_plus_buttons::THUMBREST != 0)
            }
            Self::ThumbstickX => ctrl.thumbstick[0].abs() >= 0.5,
            Self::ThumbstickY => ctrl.thumbstick[1].abs() >= 0.5,
            Self::GripPose | Self::AimPose | Self::ThumbstickVec2 | Self::HapticOutput => false,
        }
    }

    fn eval_float(self, ctrl: &TouchPlusControllerState) -> f32 {
        match self {
            Self::TriggerValue => ctrl.trigger.clamp(0.0, 1.0),
            Self::SqueezeValue => ctrl.grip.clamp(0.0, 1.0),
            Self::ThumbstickX => ctrl.thumbstick[0].clamp(-1.0, 1.0),
            Self::ThumbstickY => ctrl.thumbstick[1].clamp(-1.0, 1.0),
            other => {
                if other.eval_bool(ctrl) {
                    1.0
                } else {
                    0.0
                }
            }
        }
    }

    fn eval_vec2(self, ctrl: &TouchPlusControllerState) -> [f32; 2] {
        match self {
            Self::ThumbstickVec2 => [
                ctrl.thumbstick[0].clamp(-1.0, 1.0),
                ctrl.thumbstick[1].clamp(-1.0, 1.0),
            ],
            _ => [0.0, 0.0],
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct ParsedBinding {
    pub hand: HandSide,
    pub component: InputComponent,
    pub raw_path: xr::Path,
}

/// Parses an OpenXR binding path under the given interaction profile.
pub(crate) fn parse_binding_path(
    profile: InteractionProfileKind,
    path: &str,
    raw_path: xr::Path,
) -> Option<ParsedBinding> {
    let (hand, suffix) = if let Some(rest) = path.strip_prefix(USER_HAND_LEFT) {
        (HandSide::Left, rest)
    } else {
        let rest = path.strip_prefix(USER_HAND_RIGHT)?;
        (HandSide::Right, rest)
    };

    let component = match (profile, hand, suffix) {
        // Common poses and haptics across all three profiles.
        (_, _, "/input/grip/pose") => InputComponent::GripPose,
        (_, _, "/input/aim/pose") => InputComponent::AimPose,
        (_, _, "/output/haptic") => InputComponent::HapticOutput,

        // KHR Simple Controller
        (InteractionProfileKind::KhrSimpleController, _, "/input/select/click") => {
            InputComponent::TriggerClick
        }
        (InteractionProfileKind::KhrSimpleController, _, "/input/menu/click") => {
            InputComponent::MenuClick
        }

        // Oculus Touch + Meta Touch Controller Plus shared bindings
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Left,
            "/input/x/click",
        ) => InputComponent::ButtonX,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Left,
            "/input/x/touch",
        ) => InputComponent::ButtonXTouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Left,
            "/input/y/click",
        ) => InputComponent::ButtonY,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Left,
            "/input/y/touch",
        ) => InputComponent::ButtonYTouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Left,
            "/input/menu/click",
        ) => InputComponent::MenuClick,

        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Right,
            "/input/a/click",
        ) => InputComponent::ButtonA,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Right,
            "/input/a/touch",
        ) => InputComponent::ButtonATouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Right,
            "/input/b/click",
        ) => InputComponent::ButtonB,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Right,
            "/input/b/touch",
        ) => InputComponent::ButtonBTouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            HandSide::Right,
            "/input/system/click",
        ) => InputComponent::SystemClick,

        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/squeeze/value",
        ) => InputComponent::SqueezeValue,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/squeeze/click",
        ) => InputComponent::SqueezeClick,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/trigger/value",
        ) => InputComponent::TriggerValue,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/trigger/click",
        ) => InputComponent::TriggerClick,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/trigger/touch",
        ) => InputComponent::TriggerTouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbstick",
        ) => InputComponent::ThumbstickVec2,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbstick/x",
        ) => InputComponent::ThumbstickX,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbstick/y",
        ) => InputComponent::ThumbstickY,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbstick/click",
        ) => InputComponent::ThumbstickClick,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbstick/touch",
        ) => InputComponent::ThumbstickTouch,
        (
            InteractionProfileKind::OculusTouchController
            | InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbrest/touch",
        ) => InputComponent::ThumbrestTouch,

        // Meta Touch Controller Plus extended proximity / force / curl / slide paths
        (
            InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/trigger/proximity"
            | "/input/trigger/curl_meta"
            | "/input/trigger/slide_meta"
            | "/input/thumb_meta/proximity_meta",
        ) => InputComponent::TriggerTouch,
        (InteractionProfileKind::MetaTouchControllerPlus, _, "/input/trigger/force") => {
            InputComponent::TriggerValue
        }
        (
            InteractionProfileKind::MetaTouchControllerPlus,
            _,
            "/input/thumbrest/force" | "/input/thumb_resting_surfaces/proximity",
        ) => InputComponent::ThumbrestTouch,

        _ => return None,
    };

    Some(ParsedBinding {
        hand,
        component,
        raw_path,
    })
}

/// Measured Quest 3S Touch Plus relation `grip⁻¹ · aim`:
/// `Rx(-60°)` with translation `[0.0, -67.3, -73.5] mm` (identical to `snail-vrclient::touch_geometry`).
pub(crate) fn touch_plus_aim_in_grip() -> RigidTransform {
    // q_x(-60 deg) = [sin(-30 deg), 0, 0, cos(-30 deg)] = [-0.5, 0, 0, sqrt(3)/2]
    RigidTransform::new([0.0, -0.0673, -0.0735], [-0.5, 0.0, 0.0, 0.866_025_4])
        .expect("fixed unit quaternion for Touch Plus aim offset")
}

/// Evaluates an OpenXR pose sample for either `GripPose` or `AimPose` from the
/// raw Quest `TouchPlusControllerState` (which stores OpenXR `grip/pose` in STAGE).
pub(crate) fn controller_pose_for_component(
    ctrl: &TouchPlusControllerState,
    component: InputComponent,
) -> Option<PoseSample> {
    if !ctrl.connected {
        return None;
    }
    let grip = ctrl.sample;
    if !grip.validity.orientation.is_valid() && !grip.validity.position.is_valid() {
        return None;
    }
    match component {
        InputComponent::GripPose => Some(grip),
        InputComponent::AimPose => {
            let grip_xf = RigidTransform::from_pose(grip.pose).ok()?;
            let aim_xf = grip_xf.compose(touch_plus_aim_in_grip()).ok()?;
            let aim_pose = aim_xf.to_pose().ok()?;
            Some(PoseSample {
                pose: Pose {
                    position: aim_pose.position,
                    orientation: aim_pose.orientation,
                    linear_velocity: grip.pose.linear_velocity,
                    angular_velocity: grip.pose.angular_velocity,
                },
                validity: grip.validity,
                predicted: grip.predicted,
            })
        }
        _ => None,
    }
}

#[derive(Clone, Debug)]
pub(crate) struct ActionSetData {
    pub handle: u64,
    pub name: String,
    #[allow(dead_code)]
    pub localized_name: String,
    #[allow(dead_code)]
    pub priority: u32,
    pub attached: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct ActionData {
    pub handle: u64,
    pub action_set: u64,
    pub name: String,
    #[allow(dead_code)]
    pub localized_name: String,
    pub action_type: xr::ActionType,
    pub subaction_paths: Vec<xr::Path>,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct SuggestedBinding {
    pub action: u64,
    pub binding: ParsedBinding,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncedBool {
    pub current: bool,
    pub changed: bool,
    pub last_change_time: i64,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncedFloat {
    pub current: f32,
    pub changed: bool,
    pub last_change_time: i64,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncedVec2 {
    pub current: [f32; 2],
    pub changed: bool,
    pub last_change_time: i64,
    pub active: bool,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct SyncedPose {
    pub active: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum SyncedState {
    Bool(SyncedBool),
    Float(SyncedFloat),
    Vec2(SyncedVec2),
    Pose(SyncedPose),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct ActionSpaceData {
    pub handle: u64,
    pub action: u64,
    pub subaction_path: xr::Path,
    pub pose_in_action_space: RigidTransform,
}

/// Instance-owned action definitions, paths, and suggested profile bindings.
#[derive(Default)]
pub(crate) struct ActionRegistry {
    pub paths: PathTable,
    pub action_sets: Vec<ActionSetData>,
    pub actions: Vec<ActionData>,
    pub suggested: HashMap<InteractionProfileKind, Vec<SuggestedBinding>>,
}

impl ActionRegistry {
    pub(crate) fn action_set(&self, handle: u64) -> Option<&ActionSetData> {
        self.action_sets.iter().find(|s| s.handle == handle)
    }

    pub(crate) fn action_set_mut(&mut self, handle: u64) -> Option<&mut ActionSetData> {
        self.action_sets.iter_mut().find(|s| s.handle == handle)
    }

    pub(crate) fn action(&self, handle: u64) -> Option<&ActionData> {
        self.actions.iter().find(|a| a.handle == handle)
    }

    /// Selects the highest-priority suggested interaction profile for each hand.
    pub(crate) fn select_profiles(&self) -> [Option<InteractionProfileKind>; 2] {
        let pick = |hand: HandSide| {
            self.suggested
                .iter()
                .filter(|(_, bindings)| bindings.iter().any(|b| b.binding.hand == hand))
                .map(|(profile, _)| *profile)
                .max()
                .or_else(|| self.suggested.keys().copied().max())
        };
        [pick(HandSide::Left), pick(HandSide::Right)]
    }

    /// Resolves all active bindings for `action` on a specific `hand` matching
    /// the session's active profiles (does not require `/user/hand/*` to be interned).
    pub(crate) fn active_bindings_for_hand(
        &self,
        action: u64,
        active_profiles: [Option<InteractionProfileKind>; 2],
        hand: HandSide,
    ) -> Vec<ParsedBinding> {
        let mut out = Vec::new();
        let Some(profile) = active_profiles[hand.index()] else {
            return out;
        };
        if let Some(entries) = self.suggested.get(&profile) {
            for entry in entries {
                if entry.action == action && entry.binding.hand == hand {
                    out.push(entry.binding);
                }
            }
        }
        out
    }

    /// Resolves all active bindings for `action` matching the session's active profiles
    /// and optional `subaction_filter` (`Path::NULL` matches both hands).
    pub(crate) fn active_bindings_for(
        &self,
        action: u64,
        active_profiles: [Option<InteractionProfileKind>; 2],
        subaction_filter: xr::Path,
    ) -> Vec<ParsedBinding> {
        let wanted_hand = if subaction_filter == xr::Path::NULL {
            None
        } else {
            self.paths
                .resolve(subaction_filter)
                .and_then(HandSide::from_user_path)
        };
        let mut out = Vec::new();
        for hand in [HandSide::Left, HandSide::Right] {
            if wanted_hand.is_some_and(|w| w != hand) {
                continue;
            }
            out.extend(self.active_bindings_for_hand(action, active_profiles, hand));
        }
        out
    }
}

/// Session-owned attached action state.
#[derive(Default)]
pub(crate) struct SessionActions {
    pub attached_sets: Vec<u64>,
    pub active_profiles: [Option<InteractionProfileKind>; 2],
    /// Keyed by `(action_handle, hand_index)`.
    pub synced: HashMap<(u64, usize), SyncedState>,
    pub action_spaces: Vec<ActionSpaceData>,
}

impl SessionActions {
    pub(crate) fn is_attached(&self) -> bool {
        !self.attached_sets.is_empty()
    }

    pub(crate) fn contains_set(&self, set: u64) -> bool {
        self.attached_sets.contains(&set)
    }

    pub(crate) fn action_space(&self, handle: xr::Space) -> Option<ActionSpaceData> {
        self.action_spaces
            .iter()
            .find(|s| s.handle == handle.into_raw())
            .copied()
    }
}

fn c_char_buf_to_string(buf: &[c_char]) -> Result<String, xr::Result> {
    let len = buf
        .iter()
        .position(|&c| c == 0)
        .ok_or(xr::Result::ERROR_VALIDATION_FAILURE)?;
    let bytes: Vec<u8> = buf[..len].iter().map(|&c| c as u8).collect();
    String::from_utf8(bytes).map_err(|_| xr::Result::ERROR_VALIDATION_FAILURE)
}

fn validate_action_identifier(name: &str) -> bool {
    !name.is_empty()
        && name.bytes().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'-' | b'_' | b'.')
        })
}

fn check_subaction_filter(
    registry: &ActionRegistry,
    action: &ActionData,
    subaction_path: xr::Path,
) -> Result<Option<HandSide>, xr::Result> {
    if subaction_path == xr::Path::NULL {
        return Ok(None);
    }
    if !action.subaction_paths.is_empty() && !action.subaction_paths.contains(&subaction_path) {
        return Err(xr::Result::ERROR_PATH_UNSUPPORTED);
    }
    let path_str = registry
        .paths
        .resolve(subaction_path)
        .ok_or(xr::Result::ERROR_PATH_INVALID)?;
    HandSide::from_user_path(path_str)
        .map(Some)
        .ok_or(xr::Result::ERROR_PATH_UNSUPPORTED)
}

/// Evaluates an `ActionSpaceData` pose in STAGE coordinates from the latest
/// controller tracking snapshot.
pub(crate) fn locate_action_space_in_stage(
    registry: &ActionRegistry,
    session: &SessionData,
    action_space: ActionSpaceData,
) -> Option<PoseSample> {
    let action = registry.action(action_space.action)?;
    if !session.actions.contains_set(action.action_set) {
        return None;
    }
    let tracking = session.ipc.latest_tracking()?;
    let controllers = [tracking.left, tracking.right];
    let bindings = registry.active_bindings_for(
        action.handle,
        session.actions.active_profiles,
        action_space.subaction_path,
    );
    for binding in bindings {
        let ctrl = &controllers[binding.hand.index()];
        if let Some(base_sample) = controller_pose_for_component(ctrl, binding.component) {
            if let Ok(base_xf) = RigidTransform::from_pose(base_sample.pose) {
                if let Ok(composed) = base_xf.compose(action_space.pose_in_action_space) {
                    if let Ok(pose) = composed.to_pose() {
                        let mut position = pose.position;
                        if base_sample.validity.position.is_valid() {
                            for (coord, delta) in
                                position.iter_mut().zip(tracking.space_drag_offset)
                            {
                                *coord += delta;
                            }
                        }
                        return Some(PoseSample {
                            pose: Pose {
                                position,
                                orientation: pose.orientation,
                                linear_velocity: base_sample.pose.linear_velocity,
                                angular_velocity: base_sample.pose.angular_velocity,
                            },
                            validity: base_sample.validity,
                            predicted: base_sample.predicted,
                        });
                    }
                }
            }
        }
    }
    None
}

// ---------------------------------------------------------------------------
// OpenXR C ABI entrypoints (thin FFI wrappers with strict pointer validation)
// ---------------------------------------------------------------------------

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn string_to_path(
    instance: xr::Instance,
    path_string: *const c_char,
    output: *mut xr::Path,
) -> xr::Result {
    if path_string.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: OpenXR valid usage guarantees NUL-terminated ASCII/UTF-8 path string.
    let path_str = match unsafe { CStr::from_ptr(path_string) }.to_str() {
        Ok(s) => s,
        Err(_) => return xr::Result::ERROR_PATH_FORMAT_INVALID,
    };
    let mut state = xr_try!(locked());
    let inst = xr_try!(state.instance_mut(instance));
    let path = xr_try!(inst.actions.paths.intern(path_str));
    // SAFETY: caller owns writable `output` storage for this call.
    unsafe {
        *output = path;
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn path_to_string(
    instance: xr::Instance,
    path: xr::Path,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    let state = xr_try!(locked());
    let inst = xr_try!(state.instance(instance));
    let Some(text) = inst.actions.paths.resolve(path) else {
        return xr::Result::ERROR_PATH_INVALID;
    };
    let mut bytes: Vec<c_char> = text.bytes().map(|b| b as c_char).collect();
    bytes.push(0);
    // SAFETY: `enumerate` validates count/buffer capacity before writing.
    unsafe { enumerate(&bytes, capacity, count, buffer) }
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn create_action_set(
    instance: xr::Instance,
    info: *const xr::ActionSetCreateInfo,
    output: *mut xr::ActionSet,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrActionSetCreateInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::ActionSetCreateInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let name = xr_try!(c_char_buf_to_string(&info.action_set_name));
    let localized_name = xr_try!(c_char_buf_to_string(&info.localized_action_set_name));
    if !validate_action_identifier(&name) {
        return xr::Result::ERROR_NAME_INVALID;
    }
    if localized_name.is_empty() {
        return xr::Result::ERROR_LOCALIZED_NAME_INVALID;
    }
    let mut state = xr_try!(locked());
    {
        let inst = xr_try!(state.instance(instance));
        if inst.actions.action_sets.len() >= MAX_ACTION_SETS {
            return xr::Result::ERROR_LIMIT_REACHED;
        }
        if inst.actions.action_sets.iter().any(|s| s.name == name) {
            return xr::Result::ERROR_NAME_DUPLICATED;
        }
    }
    let handle = xr_try!(state.handle());
    let inst = xr_try!(state.instance_mut(instance));
    inst.actions.action_sets.push(ActionSetData {
        handle,
        name,
        localized_name,
        priority: info.priority,
        attached: false,
    });
    // SAFETY: caller owns writable handle output.
    unsafe {
        *output = xr::ActionSet::from_raw(handle);
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn destroy_action_set(handle: xr::ActionSet) -> xr::Result {
    let mut state = xr_try!(locked());
    let Some(inst) = state.instance.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let raw = handle.into_raw();
    let Some(pos) = inst
        .actions
        .action_sets
        .iter()
        .position(|s| s.handle == raw)
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    inst.actions.action_sets.remove(pos);
    let mut removed_actions = Vec::new();
    inst.actions.actions.retain(|a| {
        if a.action_set == raw {
            removed_actions.push(a.handle);
            false
        } else {
            true
        }
    });
    for bindings in inst.actions.suggested.values_mut() {
        bindings.retain(|b| !removed_actions.contains(&b.action));
    }
    if let Some(session) = state.session.as_mut() {
        session.actions.attached_sets.retain(|&s| s != raw);
        session
            .actions
            .action_spaces
            .retain(|sp| !removed_actions.contains(&sp.action));
        session
            .actions
            .synced
            .retain(|(action_id, _), _| !removed_actions.contains(action_id));
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn create_action(
    action_set: xr::ActionSet,
    info: *const xr::ActionCreateInfo,
    output: *mut xr::Action,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrActionCreateInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::ActionCreateInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !matches!(
        info.action_type,
        xr::ActionType::BOOLEAN_INPUT
            | xr::ActionType::FLOAT_INPUT
            | xr::ActionType::VECTOR2F_INPUT
            | xr::ActionType::POSE_INPUT
            | xr::ActionType::VIBRATION_OUTPUT
    ) {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if info.count_subaction_paths > 0 && info.subaction_paths.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let name = xr_try!(c_char_buf_to_string(&info.action_name));
    let localized_name = xr_try!(c_char_buf_to_string(&info.localized_action_name));
    if !validate_action_identifier(&name) {
        return xr::Result::ERROR_NAME_INVALID;
    }
    if localized_name.is_empty() {
        return xr::Result::ERROR_LOCALIZED_NAME_INVALID;
    }

    let mut subaction_paths = Vec::with_capacity(info.count_subaction_paths as usize);
    for i in 0..info.count_subaction_paths as usize {
        // SAFETY: `count_subaction_paths` bounds caller's readable `subaction_paths` array.
        subaction_paths.push(unsafe { *info.subaction_paths.add(i) });
    }

    let mut state = xr_try!(locked());
    let set_raw = action_set.into_raw();
    {
        let Some(inst) = state.instance.as_ref() else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        let Some(set) = inst.actions.action_set(set_raw) else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        if set.attached {
            return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
        }
        if inst.actions.actions.len() >= MAX_ACTIONS {
            return xr::Result::ERROR_LIMIT_REACHED;
        }
        if inst
            .actions
            .actions
            .iter()
            .any(|a| a.action_set == set_raw && a.name == name)
        {
            return xr::Result::ERROR_NAME_DUPLICATED;
        }
        for &p in &subaction_paths {
            let Some(resolved) = inst.actions.paths.resolve(p) else {
                return xr::Result::ERROR_PATH_INVALID;
            };
            if HandSide::from_user_path(resolved).is_none() {
                return xr::Result::ERROR_PATH_UNSUPPORTED;
            }
        }
    }

    let handle = xr_try!(state.handle());
    let Some(inst) = state.instance.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    inst.actions.actions.push(ActionData {
        handle,
        action_set: set_raw,
        name,
        localized_name,
        action_type: info.action_type,
        subaction_paths,
    });
    // SAFETY: caller owns writable `output` handle storage.
    unsafe {
        *output = xr::Action::from_raw(handle);
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn destroy_action(handle: xr::Action) -> xr::Result {
    let mut state = xr_try!(locked());
    let Some(inst) = state.instance.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let raw = handle.into_raw();
    let Some(pos) = inst.actions.actions.iter().position(|a| a.handle == raw) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    inst.actions.actions.remove(pos);
    for bindings in inst.actions.suggested.values_mut() {
        bindings.retain(|b| b.action != raw);
    }
    if let Some(session) = state.session.as_mut() {
        session.actions.action_spaces.retain(|sp| sp.action != raw);
        session
            .actions
            .synced
            .retain(|(action_id, _), _| *action_id != raw);
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn suggest_interaction_profile_bindings(
    instance: xr::Instance,
    suggested: *const xr::InteractionProfileSuggestedBinding,
) -> xr::Result {
    if suggested.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides initialized `XrInteractionProfileSuggestedBinding`.
    let suggested = unsafe { &*suggested };
    if suggested.ty != xr::InteractionProfileSuggestedBinding::TYPE
        || !suggested.next.is_null()
        || (suggested.count_suggested_bindings > 0 && suggested.suggested_bindings.is_null())
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }

    let mut state = xr_try!(locked());
    let inst = xr_try!(state.instance_mut(instance));
    let Some(profile_str) = inst.actions.paths.resolve(suggested.interaction_profile) else {
        return xr::Result::ERROR_PATH_INVALID;
    };
    let Some(profile) = InteractionProfileKind::from_path(profile_str) else {
        return xr::Result::ERROR_PATH_UNSUPPORTED;
    };

    let mut parsed = Vec::with_capacity(suggested.count_suggested_bindings as usize);
    for i in 0..suggested.count_suggested_bindings as usize {
        // SAFETY: `count_suggested_bindings` bounds caller's readable array.
        let entry = unsafe { *suggested.suggested_bindings.add(i) };
        let Some(action) = inst.actions.action(entry.action.into_raw()) else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        if inst
            .actions
            .action_set(action.action_set)
            .is_some_and(|s| s.attached)
        {
            return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
        }
        let Some(binding_str) = inst.actions.paths.resolve(entry.binding) else {
            return xr::Result::ERROR_PATH_INVALID;
        };
        let Some(binding) = parse_binding_path(profile, binding_str, entry.binding) else {
            return xr::Result::ERROR_PATH_UNSUPPORTED;
        };
        if !binding.component.compatible_with(action.action_type) {
            return xr::Result::ERROR_PATH_UNSUPPORTED;
        }
        parsed.push(SuggestedBinding {
            action: action.handle,
            binding,
        });
    }

    inst.actions.suggested.insert(profile, parsed);
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn attach_session_action_sets(
    handle: xr::Session,
    info: *const xr::SessionActionSetsAttachInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller provides initialized `XrSessionActionSetsAttachInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::SessionActionSetsAttachInfo::TYPE
        || !info.next.is_null()
        || info.count_action_sets == 0
        || info.action_sets.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut set_handles = Vec::with_capacity(info.count_action_sets as usize);
    for i in 0..info.count_action_sets as usize {
        // SAFETY: `count_action_sets` bounds caller's readable slice.
        set_handles.push(unsafe { *info.action_sets.add(i) }.into_raw());
    }

    let mut state = xr_try!(locked());
    {
        let session = xr_try!(state.session(handle));
        if session.actions.is_attached() {
            return xr::Result::ERROR_ACTIONSETS_ALREADY_ATTACHED;
        }
    }
    let Some(inst) = state.instance.as_mut() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    for &set_id in &set_handles {
        if inst.actions.action_set(set_id).is_none() {
            return xr::Result::ERROR_HANDLE_INVALID;
        }
    }
    for &set_id in &set_handles {
        if let Some(set) = inst.actions.action_set_mut(set_id) {
            set.attached = true;
        }
    }
    // Intern profile paths up front so `xrGetCurrentInteractionProfile` always resolves cleanly.
    let active_profiles = inst.actions.select_profiles();
    for profile in active_profiles.into_iter().flatten() {
        let _ = inst.actions.paths.intern(profile.path_str());
    }

    let session_raw = handle.into_raw();
    {
        let session = xr_try!(state.session(handle));
        session.actions.attached_sets = set_handles;
        session.actions.active_profiles = active_profiles;
    }
    // Notify the application that active interaction profiles are ready (best-effort if queue full).
    let _ = state.push_interaction_profile_changed(session_raw);
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_current_interaction_profile(
    handle: xr::Session,
    top_level_user_path: xr::Path,
    output: *mut xr::InteractionProfileState,
) -> xr::Result {
    if output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller owns writable initialized `XrInteractionProfileState`.
    let output = unsafe { &mut *output };
    if output.ty != xr::InteractionProfileState::TYPE || !output.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut state = xr_try!(locked());
    let Some(inst) = state.instance.as_ref() else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    let Some(path_str) = inst.actions.paths.resolve(top_level_user_path) else {
        return xr::Result::ERROR_PATH_INVALID;
    };
    let Some(hand) = HandSide::from_user_path(path_str) else {
        return xr::Result::ERROR_PATH_UNSUPPORTED;
    };
    let profile_opt = {
        let session = xr_try!(state.session(handle));
        if !session.actions.is_attached() {
            return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
        }
        session.actions.active_profiles[hand.index()]
    };
    let inst = state.instance.as_ref().expect("checked above");
    output.interaction_profile = profile_opt
        .and_then(|p| inst.actions.paths.lookup(p.path_str()))
        .unwrap_or(xr::Path::NULL);
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn sync_actions(
    handle: xr::Session,
    info: *const xr::ActionsSyncInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrActionsSyncInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::ActionsSyncInfo::TYPE
        || !info.next.is_null()
        || (info.count_active_action_sets > 0 && info.active_action_sets.is_null())
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let mut active_sets = Vec::with_capacity(info.count_active_action_sets as usize);
    for i in 0..info.count_active_action_sets as usize {
        // SAFETY: `count_active_action_sets` bounds readable active action sets array.
        active_sets.push(unsafe { *info.active_action_sets.add(i) });
    }

    let now_ns = i64::try_from(xr_try!(now()).as_nanos()).unwrap_or(1);
    let mut state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref mut session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    for active in &active_sets {
        if !session.actions.contains_set(active.action_set.into_raw()) {
            return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
        }
        if active.subaction_path != xr::Path::NULL {
            let Some(p) = inst.actions.paths.resolve(active.subaction_path) else {
                return xr::Result::ERROR_PATH_INVALID;
            };
            if HandSide::from_user_path(p).is_none() {
                return xr::Result::ERROR_PATH_UNSUPPORTED;
            }
        }
    }

    if !session.running || session.lifecycle != xr::SessionState::FOCUSED {
        for synced in session.actions.synced.values_mut() {
            match synced {
                SyncedState::Bool(v) => {
                    v.active = false;
                    v.changed = false;
                }
                SyncedState::Float(v) => {
                    v.active = false;
                    v.changed = false;
                }
                SyncedState::Vec2(v) => {
                    v.active = false;
                    v.changed = false;
                }
                SyncedState::Pose(v) => {
                    v.active = false;
                }
            }
        }
        return xr::Result::SESSION_NOT_FOCUSED;
    }

    let tracking = session.ipc.latest_tracking();
    let controllers = tracking
        .map(|t| [t.left, t.right])
        .unwrap_or([TouchPlusControllerState::DISCONNECTED; 2]);

    // First mark all actions inactive; only actions in `active_sets` become active this sync.
    for synced in session.actions.synced.values_mut() {
        match synced {
            SyncedState::Bool(v) => {
                v.active = false;
                v.changed = false;
            }
            SyncedState::Float(v) => {
                v.active = false;
                v.changed = false;
            }
            SyncedState::Vec2(v) => {
                v.active = false;
                v.changed = false;
            }
            SyncedState::Pose(v) => {
                v.active = false;
            }
        }
    }

    for active in &active_sets {
        let set_id = active.action_set.into_raw();
        let set_hand_filter = if active.subaction_path == xr::Path::NULL {
            None
        } else {
            inst.actions
                .paths
                .resolve(active.subaction_path)
                .and_then(HandSide::from_user_path)
        };

        for action in inst
            .actions
            .actions
            .iter()
            .filter(|a| a.action_set == set_id)
        {
            for hand in [HandSide::Left, HandSide::Right] {
                if set_hand_filter.is_some_and(|h| h != hand) {
                    continue;
                }
                let ctrl = &controllers[hand.index()];
                let bindings = inst.actions.active_bindings_for_hand(
                    action.handle,
                    session.actions.active_profiles,
                    hand,
                );
                if bindings.is_empty() {
                    continue;
                }
                let key = (action.handle, hand.index());
                let is_active = ctrl.connected;
                match action.action_type {
                    xr::ActionType::BOOLEAN_INPUT => {
                        let next_val =
                            is_active && bindings.iter().any(|b| b.component.eval_bool(ctrl));
                        let prev = match session.actions.synced.get(&key) {
                            Some(SyncedState::Bool(b)) => *b,
                            _ => SyncedBool::default(),
                        };
                        let changed = prev.current != next_val;
                        let last_change_time = if changed {
                            now_ns
                        } else {
                            prev.last_change_time
                        };
                        session.actions.synced.insert(
                            key,
                            SyncedState::Bool(SyncedBool {
                                current: next_val,
                                changed,
                                last_change_time,
                                active: is_active,
                            }),
                        );
                    }
                    xr::ActionType::FLOAT_INPUT => {
                        let next_val = if is_active {
                            bindings
                                .iter()
                                .map(|b| b.component.eval_float(ctrl))
                                .max_by(|a, b| a.abs().total_cmp(&b.abs()))
                                .unwrap_or(0.0)
                        } else {
                            0.0
                        };
                        let prev = match session.actions.synced.get(&key) {
                            Some(SyncedState::Float(f)) => *f,
                            _ => SyncedFloat::default(),
                        };
                        let changed = (prev.current - next_val).abs() > 1e-5;
                        let last_change_time = if changed {
                            now_ns
                        } else {
                            prev.last_change_time
                        };
                        session.actions.synced.insert(
                            key,
                            SyncedState::Float(SyncedFloat {
                                current: next_val,
                                changed,
                                last_change_time,
                                active: is_active,
                            }),
                        );
                    }
                    xr::ActionType::VECTOR2F_INPUT => {
                        let next_val = if is_active {
                            bindings
                                .iter()
                                .map(|b| b.component.eval_vec2(ctrl))
                                .max_by(|a, b| {
                                    let la = a[0] * a[0] + a[1] * a[1];
                                    let lb = b[0] * b[0] + b[1] * b[1];
                                    la.total_cmp(&lb)
                                })
                                .unwrap_or([0.0, 0.0])
                        } else {
                            [0.0, 0.0]
                        };
                        let prev = match session.actions.synced.get(&key) {
                            Some(SyncedState::Vec2(v)) => *v,
                            _ => SyncedVec2::default(),
                        };
                        let changed = (prev.current[0] - next_val[0]).abs() > 1e-5
                            || (prev.current[1] - next_val[1]).abs() > 1e-5;
                        let last_change_time = if changed {
                            now_ns
                        } else {
                            prev.last_change_time
                        };
                        session.actions.synced.insert(
                            key,
                            SyncedState::Vec2(SyncedVec2 {
                                current: next_val,
                                changed,
                                last_change_time,
                                active: is_active,
                            }),
                        );
                    }
                    xr::ActionType::POSE_INPUT => {
                        let pose_active = is_active
                            && bindings.iter().any(|b| {
                                controller_pose_for_component(ctrl, b.component).is_some()
                            });
                        session.actions.synced.insert(
                            key,
                            SyncedState::Pose(SyncedPose {
                                active: pose_active,
                            }),
                        );
                    }
                    _ => {}
                }
            }
        }
    }

    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_action_state_boolean(
    handle: xr::Session,
    info: *const xr::ActionStateGetInfo,
    output: *mut xr::ActionStateBoolean,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized input and writable output structs.
    let (info, output) = unsafe { (&*info, &mut *output) };
    if info.ty != xr::ActionStateGetInfo::TYPE
        || !info.next.is_null()
        || output.ty != xr::ActionStateBoolean::TYPE
        || !output.next.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if action.action_type != xr::ActionType::BOOLEAN_INPUT {
        return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
    }
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let hand_filter = xr_try!(check_subaction_filter(
        &inst.actions,
        action,
        info.subaction_path
    ));

    let hands: &[HandSide] = match hand_filter {
        Some(HandSide::Left) => &[HandSide::Left],
        Some(HandSide::Right) => &[HandSide::Right],
        None => &[HandSide::Left, HandSide::Right],
    };

    let mut current = false;
    let mut changed = false;
    let mut last_change_time = 0_i64;
    let mut active = false;
    for &hand in hands {
        if let Some(SyncedState::Bool(v)) =
            session.actions.synced.get(&(action.handle, hand.index()))
        {
            if v.active {
                active = true;
                current |= v.current;
                changed |= v.changed;
                last_change_time = last_change_time.max(v.last_change_time);
            }
        }
    }
    output.current_state = if current { xr::TRUE } else { xr::FALSE };
    output.changed_since_last_sync = if changed { xr::TRUE } else { xr::FALSE };
    output.last_change_time = xr::Time::from_nanos(last_change_time);
    output.is_active = if active { xr::TRUE } else { xr::FALSE };
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_action_state_float(
    handle: xr::Session,
    info: *const xr::ActionStateGetInfo,
    output: *mut xr::ActionStateFloat,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized input and writable output structs.
    let (info, output) = unsafe { (&*info, &mut *output) };
    if info.ty != xr::ActionStateGetInfo::TYPE
        || !info.next.is_null()
        || output.ty != xr::ActionStateFloat::TYPE
        || !output.next.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if action.action_type != xr::ActionType::FLOAT_INPUT {
        return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
    }
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let hand_filter = xr_try!(check_subaction_filter(
        &inst.actions,
        action,
        info.subaction_path
    ));

    let hands: &[HandSide] = match hand_filter {
        Some(HandSide::Left) => &[HandSide::Left],
        Some(HandSide::Right) => &[HandSide::Right],
        None => &[HandSide::Left, HandSide::Right],
    };

    let mut current = 0.0_f32;
    let mut changed = false;
    let mut last_change_time = 0_i64;
    let mut active = false;
    for &hand in hands {
        if let Some(SyncedState::Float(v)) =
            session.actions.synced.get(&(action.handle, hand.index()))
        {
            if v.active {
                if !active || v.current.abs() > current.abs() {
                    current = v.current;
                }
                active = true;
                changed |= v.changed;
                last_change_time = last_change_time.max(v.last_change_time);
            }
        }
    }
    output.current_state = current;
    output.changed_since_last_sync = if changed { xr::TRUE } else { xr::FALSE };
    output.last_change_time = xr::Time::from_nanos(last_change_time);
    output.is_active = if active { xr::TRUE } else { xr::FALSE };
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_action_state_vector2f(
    handle: xr::Session,
    info: *const xr::ActionStateGetInfo,
    output: *mut xr::ActionStateVector2f,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized input and writable output structs.
    let (info, output) = unsafe { (&*info, &mut *output) };
    if info.ty != xr::ActionStateGetInfo::TYPE
        || !info.next.is_null()
        || output.ty != xr::ActionStateVector2f::TYPE
        || !output.next.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if action.action_type != xr::ActionType::VECTOR2F_INPUT {
        return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
    }
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let hand_filter = xr_try!(check_subaction_filter(
        &inst.actions,
        action,
        info.subaction_path
    ));

    let hands: &[HandSide] = match hand_filter {
        Some(HandSide::Left) => &[HandSide::Left],
        Some(HandSide::Right) => &[HandSide::Right],
        None => &[HandSide::Left, HandSide::Right],
    };

    let mut current = [0.0_f32, 0.0];
    let mut best_len2 = -1.0_f32;
    let mut changed = false;
    let mut last_change_time = 0_i64;
    let mut active = false;
    for &hand in hands {
        if let Some(SyncedState::Vec2(v)) =
            session.actions.synced.get(&(action.handle, hand.index()))
        {
            if v.active {
                let len2 = v.current[0] * v.current[0] + v.current[1] * v.current[1];
                if len2 > best_len2 {
                    best_len2 = len2;
                    current = v.current;
                }
                active = true;
                changed |= v.changed;
                last_change_time = last_change_time.max(v.last_change_time);
            }
        }
    }
    output.current_state = xr::Vector2f {
        x: current[0],
        y: current[1],
    };
    output.changed_since_last_sync = if changed { xr::TRUE } else { xr::FALSE };
    output.last_change_time = xr::Time::from_nanos(last_change_time);
    output.is_active = if active { xr::TRUE } else { xr::FALSE };
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_action_state_pose(
    handle: xr::Session,
    info: *const xr::ActionStateGetInfo,
    output: *mut xr::ActionStatePose,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized input and writable output structs.
    let (info, output) = unsafe { (&*info, &mut *output) };
    if info.ty != xr::ActionStateGetInfo::TYPE
        || !info.next.is_null()
        || output.ty != xr::ActionStatePose::TYPE
        || !output.next.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if action.action_type != xr::ActionType::POSE_INPUT {
        return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
    }
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let hand_filter = xr_try!(check_subaction_filter(
        &inst.actions,
        action,
        info.subaction_path
    ));

    let hands: &[HandSide] = match hand_filter {
        Some(HandSide::Left) => &[HandSide::Left],
        Some(HandSide::Right) => &[HandSide::Right],
        None => &[HandSide::Left, HandSide::Right],
    };

    let active = hands.iter().any(|hand| {
        matches!(
            session.actions.synced.get(&(action.handle, hand.index())),
            Some(SyncedState::Pose(p)) if p.active
        )
    });
    output.is_active = if active { xr::TRUE } else { xr::FALSE };
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn create_action_space(
    handle: xr::Session,
    info: *const xr::ActionSpaceCreateInfo,
    output: *mut xr::Space,
) -> xr::Result {
    if info.is_null() || output.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrActionSpaceCreateInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::ActionSpaceCreateInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    if !valid_pose(info.pose_in_action_space) {
        return xr::Result::ERROR_POSE_INVALID;
    }
    let p = info.pose_in_action_space.position;
    let q = info.pose_in_action_space.orientation;
    let pose_xf = xr_try!(RigidTransform::new([p.x, p.y, p.z], [q.x, q.y, q.z, q.w])
        .map_err(|_| xr::Result::ERROR_POSE_INVALID));

    let mut state = xr_try!(locked());
    {
        let State {
            instance: Some(ref inst),
            session: Some(ref session),
            ..
        } = *state
        else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        if session.handle != handle.into_raw() {
            return xr::Result::ERROR_HANDLE_INVALID;
        }
        let Some(action) = inst.actions.action(info.action.into_raw()) else {
            return xr::Result::ERROR_HANDLE_INVALID;
        };
        if action.action_type != xr::ActionType::POSE_INPUT {
            return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
        }
        xr_try!(check_subaction_filter(
            &inst.actions,
            action,
            info.subaction_path
        ));
        if session.actions.action_spaces.len() >= MAX_ACTION_SPACES {
            return xr::Result::ERROR_LIMIT_REACHED;
        }
    }

    let id = xr_try!(state.handle());
    let session = xr_try!(state.session(handle));
    session.actions.action_spaces.push(ActionSpaceData {
        handle: id,
        action: info.action.into_raw(),
        subaction_path: info.subaction_path,
        pose_in_action_space: pose_xf,
    });
    // SAFETY: caller owns writable handle output.
    unsafe {
        *output = xr::Space::from_raw(id);
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn enumerate_bound_sources_for_action(
    handle: xr::Session,
    info: *const xr::BoundSourcesForActionEnumerateInfo,
    capacity: u32,
    count: *mut u32,
    sources: *mut xr::Path,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrBoundSourcesForActionEnumerateInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::BoundSourcesForActionEnumerateInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let paths: Vec<xr::Path> = inst
        .actions
        .active_bindings_for(
            action.handle,
            session.actions.active_profiles,
            xr::Path::NULL,
        )
        .into_iter()
        .map(|b| b.raw_path)
        .collect();
    // SAFETY: `enumerate` checks count and capacity before writing.
    unsafe { enumerate(&paths, capacity, count, sources) }
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn get_input_source_localized_name(
    handle: xr::Session,
    info: *const xr::InputSourceLocalizedNameGetInfo,
    capacity: u32,
    count: *mut u32,
    buffer: *mut c_char,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrInputSourceLocalizedNameGetInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::InputSourceLocalizedNameGetInfo::TYPE
        || !info.next.is_null()
        || info.which_components.is_empty()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(path_str) = inst.actions.paths.resolve(info.source_path) else {
        return xr::Result::ERROR_PATH_INVALID;
    };
    let hand = if path_str.starts_with(USER_HAND_LEFT) {
        HandSide::Left
    } else if path_str.starts_with(USER_HAND_RIGHT) {
        HandSide::Right
    } else {
        return xr::Result::ERROR_PATH_UNSUPPORTED;
    };
    let profile = session.actions.active_profiles[hand.index()]
        .unwrap_or(InteractionProfileKind::MetaTouchControllerPlus);
    let parsed = parse_binding_path(profile, path_str, info.source_path);
    let mut parts = Vec::new();
    if info
        .which_components
        .contains(xr::InputSourceLocalizedNameFlags::USER_PATH)
    {
        parts.push(hand.localized_user_name());
    }
    if info
        .which_components
        .contains(xr::InputSourceLocalizedNameFlags::INTERACTION_PROFILE)
    {
        parts.push(profile.localized_name());
    }
    if info
        .which_components
        .contains(xr::InputSourceLocalizedNameFlags::COMPONENT)
    {
        if let Some(p) = parsed {
            parts.push(p.component.localized_name());
        }
    }
    let text = parts.join(" ");
    let mut bytes: Vec<c_char> = text.bytes().map(|b| b as c_char).collect();
    bytes.push(0);
    // SAFETY: `enumerate` checks capacity/count before writing.
    unsafe { enumerate(&bytes, capacity, count, buffer) }
}

fn dispatch_haptics(
    handle: xr::Session,
    info: &xr::HapticActionInfo,
    duration_s: f32,
    frequency_hz: f32,
    amplitude: f32,
) -> xr::Result {
    let mut state = xr_try!(locked());
    let State {
        instance: Some(ref inst),
        session: Some(ref session),
        ref mut report,
        ..
    } = *state
    else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if session.handle != handle.into_raw() {
        return xr::Result::ERROR_HANDLE_INVALID;
    }
    let Some(action) = inst.actions.action(info.action.into_raw()) else {
        return xr::Result::ERROR_HANDLE_INVALID;
    };
    if action.action_type != xr::ActionType::VIBRATION_OUTPUT {
        return xr::Result::ERROR_ACTION_TYPE_MISMATCH;
    }
    if !session.actions.contains_set(action.action_set) {
        return xr::Result::ERROR_ACTIONSET_NOT_ATTACHED;
    }
    let _hand_filter = xr_try!(check_subaction_filter(
        &inst.actions,
        action,
        info.subaction_path
    ));
    if !session.running || session.lifecycle != xr::SessionState::FOCUSED {
        return xr::Result::SESSION_NOT_FOCUSED;
    }

    let bindings = inst.actions.active_bindings_for(
        action.handle,
        session.actions.active_profiles,
        info.subaction_path,
    );
    let mut sent_hands = [false; 2];
    for binding in bindings {
        if binding.component != InputComponent::HapticOutput {
            continue;
        }
        let idx = binding.hand.index();
        if sent_hands[idx] {
            continue;
        }
        sent_hands[idx] = true;
        let cmd = HapticPulseCmd {
            controller: idx as u8,
            start_offset_s: 0.0,
            duration_s,
            frequency_hz,
            amplitude,
        };
        if session.ipc.enqueue_haptic(cmd) {
            report.haptics_sent = report.haptics_sent.saturating_add(1);
        }
    }
    xr::Result::SUCCESS
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn apply_haptic_feedback(
    handle: xr::Session,
    info: *const xr::HapticActionInfo,
    feedback: *const xr::HapticBaseHeader,
) -> xr::Result {
    if info.is_null() || feedback.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrHapticActionInfo` and `XrHapticBaseHeader`.
    let (info, header) = unsafe { (&*info, &*feedback) };
    if info.ty != xr::HapticActionInfo::TYPE
        || !info.next.is_null()
        || header.ty != xr::HapticVibration::TYPE
        || !header.next.is_null()
    {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: checked `HAPTIC_VIBRATION` structure type guarantees valid `XrHapticVibration`.
    let vib = unsafe { &*feedback.cast::<xr::HapticVibration>() };
    if !vib.amplitude.is_finite() || !vib.frequency.is_finite() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    let amplitude = vib.amplitude.clamp(0.0, 1.0);
    let duration_s = if vib.duration == xr::Duration::MIN_HAPTIC || vib.duration.as_nanos() < 0 {
        0.005
    } else {
        (vib.duration.as_nanos() as f64 * 1e-9).clamp(0.0, 10.0) as f32
    };
    let frequency_hz = if vib.frequency <= 0.0 {
        160.0
    } else {
        vib.frequency.clamp(1.0, 1000.0)
    };
    dispatch_haptics(handle, info, duration_s, frequency_hz, amplitude)
}

#[allow(unsafe_code)]
pub(super) unsafe extern "system" fn stop_haptic_feedback(
    handle: xr::Session,
    info: *const xr::HapticActionInfo,
) -> xr::Result {
    if info.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    // SAFETY: caller supplies initialized `XrHapticActionInfo`.
    let info = unsafe { &*info };
    if info.ty != xr::HapticActionInfo::TYPE || !info.next.is_null() {
        return xr::Result::ERROR_VALIDATION_FAILURE;
    }
    dispatch_haptics(handle, info, 0.0, 0.0, 0.0)
}
