//! Server settings model: stable keys, typed values, ranges and snapshots.
//!
//! Keys are numbered once and never reused (RFC-0006). The same numbers go on
//! the wire in v0.7 (`SettingsSnapshot` / `SettingsUpdate`), so a key that is
//! retired keeps its number reserved.

use snail_core::{FOVEATION_PERCENT_DEFAULT, FOVEATION_PERCENT_MAX};
use snail_gpu::ResampleQuality;

use crate::ssw_send::{
    SswMode, SSW_BUDGET_KBPS_DEFAULT, SSW_BUDGET_KBPS_MAX, SSW_BUDGET_KBPS_MIN,
    SSW_BUDGET_KBPS_STEP,
};

/// One server setting. The discriminant is the stable wire id.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[repr(u16)]
pub enum SettingKey {
    /// Target encoder bitrate in kbit/s (the ceiling ABR steps down from).
    BitrateKbps = 1,
    /// Manual render scale in percent, inside the Auto-DRS bounds.
    RenderScalePercent = 2,
    /// Encoded width of one eye in pixels.
    EyeWidth = 3,
    /// Encoded height of one eye in pixels.
    EyeHeight = 4,
    /// Stream refresh rate in Hz.
    RefreshHz = 5,
    /// Preferred video codec.
    Codec = 6,
    /// Adaptive bitrate on/off.
    Abr = 7,
    /// Automatic render scale (Auto-DRS) on/off.
    AutoDrs = 8,
    /// Lowest render scale Auto-DRS may pick, in percent.
    DrsMinPercent = 9,
    /// Highest render scale Auto-DRS may pick, in percent.
    DrsMaxPercent = 10,
    /// Resampling filter applied before encoding.
    Resample = 11,
    // 12 FEC mode, 13 capture FPS and 14 desktop source are reserved by
    // RFC-0006 and arrive with the PRs that implement them.
    /// Synchronous spacewarp mode (RFC-0007). Listed only to SSW_V1 sessions.
    SswMode = 15,
    /// Motion-field bitrate budget in kbps (RFC-0007).
    SswMotionBudgetKbps = 16,
    /// Where motion is estimated: PC (headset is reserved for PR-12).
    SswEstimator = 17,
    /// PC-to-headset audio downlink on/off (RFC-0008). Listed only to AUDIO_V1 sessions.
    AudioEnabled = 18,
    /// PC-to-headset audio playback volume in percent (RFC-0008).
    AudioVolumePercent = 19,
    /// Headset-to-PC microphone uplink on/off (RFC-0008). Listed only to MIC_V1 sessions.
    MicEnabled = 20,
    /// Headset-to-PC microphone uplink gain in percent (RFC-0008).
    MicGainPercent = 21,
    /// Encoded size of the desktop video (native or a lower height). Listed
    /// only to DESKTOP_LAYER_V1 sessions.
    DesktopResolution = 22,
    /// Bitrate of the desktop video in kbit/s.
    DesktopBitrateKbps = 23,
    /// Estimated full-body trackers: off, 3, 6 or 8. Listed only to
    /// `BODY_V1` sessions (FBT plan, stage 5).
    BodyTracking = 24,
    /// Body height in cm; 0 derives it from the calibration.
    BodyHeightCm = 25,
    /// Body tracker smoothing in percent.
    BodySmoothingPercent = 26,
    /// Step length in percent of the natural one.
    BodyStepLengthPercent = 27,
    /// Sitting detection: auto, always sitting, never sitting.
    BodySitMode = 28,
    /// Clip replay buffer on/off (RFC-0010). Listed only to STREAMERS_V1 sessions.
    ClipsEnabled = 29,
    /// Clip window (index into `snail_protocol::CLIP_SECONDS_OPTIONS`).
    ClipSeconds = 30,
    /// Clip quality preset.
    ClipQuality = 31,
    /// Headset microphone as a second clip audio track.
    ClipMic = 32,
    /// OBS mirror socket on/off.
    MirrorEnabled = 33,
    /// Spectator output height.
    SpectatorResolution = 34,
    /// Spectator framing (16:9 or full eye).
    SpectatorView = 35,
    /// Clip video codec.
    ClipCodec = 36,
    /// Hold controllers the headset loses sight of instead of letting the game
    /// extrapolate them (MB-4). No capability bit.
    ControllerSafeguards = 37,
    /// Source of the body trackers: off, estimated or SlimeVR (tracking plan).
    BodySource = 38,
    /// Switch to SlimeVR when physical trackers appear.
    BodyAutoReal = 39,
    /// Explicit Contrast Adaptive Sharpening (CAS) strength in percent (`0..=100`).
    SharpnessPercent = 40,
    /// Render scale while the headset sleeps, in percent; 0 is off. Lasts as
    /// long as the headset's session and is never saved.
    SleepScalePercent = 41,
    /// Frame cap of VR games while the headset sleeps; 0 is off. Same life as
    /// [`Self::SleepScalePercent`].
    SleepFpsCap = 42,
    /// Forward optical hand tracking (XR_EXT_hand_tracking) into SteamVR, off
    /// by default.
    HandTracking = 43,
    /// Ask the headset for Meta's high-fidelity body tracking. Listed only to
    /// `META_BODY_V1` sessions; the headset reads it, nothing to apply here.
    BodyMetaFidelity = 45,
    /// Per-tracker supervisor of the Meta body source. Listed only to
    /// `META_BODY_V1` sessions.
    BodyMetaSupervisor = 46,
    /// When the legs of the Meta body are locked. Listed only to
    /// `META_BODY_V1` sessions.
    BodyMetaLegLock = 47,
    /// Foveated encoding in percent (NQ-4); 0 is off. Listed only to
    /// `FOVEATED_ENCODING_V1` sessions.
    FoveationPercent = 48,
    /// Floor profile of the estimator: standing or seated (bed, chair).
    BodyProfile = 49,
    /// Floor of the standing profile, in millimetres plus
    /// `snail_protocol::BODY_FLOOR_ZERO_MM`.
    BodyFloorStanding = 50,
    /// Floor of the seated profile, encoded alike.
    BodyFloorSeated = 51,
    /// Reflex-2 SSW (V3 depth-cut/inpainting, Unified Late-Warp on real & SSW
    /// frames, local stick-turn warp). Listed with SSW settings (`SSW_V1`).
    SswReflex2 = 52,
    /// Line the game's frames up with the headset. Paces the PC only: never
    /// listed to a headset.
    PhaseSync = 53,
    /// How much the hands follow their controllers with Reflex-2, per cent.
    SswReflex2Hands = 54,
    /// 10-bit video when the codec, the GPU and the headset allow it. Listed
    /// only to sessions that negotiated a 10-bit codec.
    TenBitColor = 55,
    /// Space Drag movement speed multiplier in percent (`100..=1000`, step 50, default `100` = `1.0x`).
    SpaceDragSpeedPercent = 56,
}

impl SettingKey {
    /// Every key this server implements, in snapshot order.
    pub const ALL: [Self; 52] = [
        Self::BitrateKbps,
        Self::RenderScalePercent,
        Self::EyeWidth,
        Self::EyeHeight,
        Self::RefreshHz,
        Self::Codec,
        Self::Abr,
        Self::AutoDrs,
        Self::DrsMinPercent,
        Self::DrsMaxPercent,
        Self::Resample,
        Self::SswMode,
        Self::SswMotionBudgetKbps,
        Self::SswEstimator,
        Self::AudioEnabled,
        Self::AudioVolumePercent,
        Self::MicEnabled,
        Self::MicGainPercent,
        Self::DesktopResolution,
        Self::DesktopBitrateKbps,
        Self::BodyTracking,
        Self::BodyHeightCm,
        Self::BodySmoothingPercent,
        Self::BodyStepLengthPercent,
        Self::BodySitMode,
        Self::ClipsEnabled,
        Self::ClipSeconds,
        Self::ClipQuality,
        Self::ClipMic,
        Self::MirrorEnabled,
        Self::SpectatorResolution,
        Self::SpectatorView,
        Self::ClipCodec,
        Self::ControllerSafeguards,
        Self::BodySource,
        Self::BodyAutoReal,
        Self::SharpnessPercent,
        Self::SleepScalePercent,
        Self::SleepFpsCap,
        Self::HandTracking,
        Self::BodyMetaFidelity,
        Self::BodyMetaSupervisor,
        Self::BodyMetaLegLock,
        Self::FoveationPercent,
        Self::BodyProfile,
        Self::BodyFloorStanding,
        Self::BodyFloorSeated,
        Self::SswReflex2,
        Self::PhaseSync,
        Self::SswReflex2Hands,
        Self::TenBitColor,
        Self::SpaceDragSpeedPercent,
    ];

    /// Belongs to the headset's session: never read from a file or saved, and
    /// back to its default when the session ends.
    pub const fn session_only(self) -> bool {
        matches!(self, Self::SleepScalePercent | Self::SleepFpsCap)
    }

    /// Stable wire id.
    pub const fn id(self) -> u16 {
        self as u16
    }

    /// The key with wire id `id`, or `None` for ids this server does not know
    /// (reported as `Unsupported`, never an error).
    pub fn from_id(id: u16) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.id() == id)
    }

    /// Name used in `server.conf` and in the stdin `settings` listing.
    pub const fn name(self) -> &'static str {
        match self {
            Self::BitrateKbps => "bitrate_mbps",
            Self::RenderScalePercent => "render_scale",
            Self::EyeWidth => "eye_width",
            Self::EyeHeight => "eye_height",
            Self::RefreshHz => "refresh_hz",
            Self::Codec => "codec",
            Self::Abr => "abr",
            Self::AutoDrs => "auto_drs",
            Self::DrsMinPercent => "drs_min_scale",
            Self::DrsMaxPercent => "drs_max_scale",
            Self::Resample => "resample",
            Self::SharpnessPercent => "sharpness",
            Self::SswMode => "ssw_mode",
            Self::SswMotionBudgetKbps => "ssw_budget_kbps",
            Self::SswEstimator => "ssw_estimator",
            Self::AudioEnabled => "audio",
            Self::AudioVolumePercent => "audio_volume",
            Self::MicEnabled => "mic",
            Self::MicGainPercent => "mic_gain",
            Self::DesktopResolution => "desktop_resolution",
            Self::DesktopBitrateKbps => "desktop_bitrate_mbps",
            Self::BodyTracking => "body_tracking",
            Self::BodyHeightCm => "body_height_cm",
            Self::BodySmoothingPercent => "body_smoothing",
            Self::BodyStepLengthPercent => "body_step_length",
            Self::BodySitMode => "body_sit_mode",
            Self::ClipsEnabled => "clips",
            Self::ClipSeconds => "clip_seconds",
            Self::ClipQuality => "clip_quality",
            Self::ClipMic => "clip_mic",
            Self::MirrorEnabled => "mirror",
            Self::SpectatorResolution => "spectator_resolution",
            Self::SpectatorView => "spectator_view",
            Self::ClipCodec => "clip_codec",
            Self::ControllerSafeguards => "controller_safeguards",
            Self::BodySource => "body_source",
            Self::BodyAutoReal => "body_auto_real",
            Self::SleepScalePercent => "sleep_scale",
            Self::SleepFpsCap => "sleep_fps_cap",
            Self::HandTracking => "hand_tracking",
            Self::FoveationPercent => "foveated_encoding",
            Self::BodyMetaFidelity => "body_meta_fidelity",
            Self::BodyMetaSupervisor => "body_meta_supervisor",
            Self::BodyMetaLegLock => "body_meta_leg_lock",
            Self::BodyProfile => "body_profile",
            Self::BodyFloorStanding => "body_floor_standing",
            Self::BodyFloorSeated => "body_floor_seated",
            Self::SswReflex2 => "ssw_reflex2",
            Self::PhaseSync => "phase_sync",
            Self::SswReflex2Hands => "ssw_reflex2_hands",
            Self::TenBitColor => "ten_bit_color",
            Self::SpaceDragSpeedPercent => "space_drag_speed",
        }
    }

    /// The key named `name` in `server.conf`.
    pub fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|key| key.name() == name)
    }

    /// How a change to this key takes effect.
    pub const fn apply_class(self) -> ApplyClass {
        match self {
            Self::BitrateKbps
            | Self::RenderScalePercent
            | Self::Abr
            | Self::AutoDrs
            | Self::DrsMinPercent
            | Self::DrsMaxPercent
            | Self::Resample
            | Self::SharpnessPercent
            | Self::SswMode
            | Self::SswMotionBudgetKbps
            | Self::SswEstimator
            | Self::AudioEnabled
            | Self::AudioVolumePercent
            | Self::MicEnabled
            | Self::MicGainPercent
            | Self::DesktopResolution
            | Self::DesktopBitrateKbps
            | Self::BodyTracking
            | Self::BodyHeightCm
            | Self::BodySmoothingPercent
            | Self::BodyStepLengthPercent
            | Self::BodySitMode => ApplyClass::Live,
            Self::ClipsEnabled
            | Self::ClipSeconds
            | Self::ClipQuality
            | Self::ClipMic
            | Self::MirrorEnabled
            | Self::SpectatorResolution
            | Self::SpectatorView
            | Self::ClipCodec
            | Self::ControllerSafeguards
            | Self::BodySource
            | Self::BodyAutoReal
            | Self::SleepScalePercent
            | Self::SleepFpsCap
            | Self::HandTracking
            | Self::BodyMetaFidelity
            | Self::BodyMetaSupervisor
            | Self::BodyMetaLegLock
            | Self::BodyProfile
            | Self::BodyFloorStanding
            | Self::BodyFloorSeated
            | Self::SswReflex2
            | Self::PhaseSync
            | Self::SswReflex2Hands
            | Self::SpaceDragSpeedPercent => ApplyClass::Live,
            Self::EyeWidth
            | Self::EyeHeight
            | Self::RefreshHz
            | Self::Codec
            | Self::FoveationPercent
            | Self::TenBitColor => ApplyClass::RestartsStream,
        }
    }
}

/// How a setting change takes effect.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ApplyClass {
    /// Immediately, without interrupting the stream.
    Live,
    /// Immediately, with a new `StreamStart` and one IDR.
    RestartsStream,
    /// Stored (and saved by `save`), used the next time the server starts.
    NextLaunch,
}

/// A typed setting value.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingValue {
    Bool(bool),
    U32(u32),
    /// Index into [`SettingRange::Choice::options`].
    Choice(u8),
}

/// Valid values of one setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum SettingRange {
    Bool,
    /// Inclusive bounds. `step` is a hint for sliders; any value inside the
    /// bounds is accepted.
    U32 {
        min: u32,
        max: u32,
        step: u32,
    },
    /// Option names, indexed by [`SettingValue::Choice`].
    Choice {
        options: &'static [&'static str],
    },
}

impl SettingRange {
    pub fn check(self, value: SettingValue) -> Result<(), RejectReason> {
        match (self, value) {
            (Self::Bool, SettingValue::Bool(_)) => Ok(()),
            (Self::U32 { min, max, .. }, SettingValue::U32(value)) => {
                if (min..=max).contains(&value) {
                    Ok(())
                } else {
                    Err(RejectReason::OutOfRange)
                }
            }
            (Self::Choice { options }, SettingValue::Choice(index)) => {
                if usize::from(index) < options.len() {
                    Ok(())
                } else {
                    Err(RejectReason::OutOfRange)
                }
            }
            _ => Err(RejectReason::WrongKind),
        }
    }
}

/// Why a setting change was not applied.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RejectReason {
    /// The value kind does not match the key (e.g. a bool for the bitrate).
    WrongKind,
    /// Outside the advertised range.
    OutOfRange,
    /// Inconsistent with another setting (Auto-DRS minimum above maximum).
    Conflict,
    /// The stream pipeline refused it (details in the operator log).
    Failed,
}

impl RejectReason {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::WrongKind => "wrong value type",
            Self::OutOfRange => "out of range",
            Self::Conflict => "conflicts with another setting",
            Self::Failed => "the stream rejected it",
        }
    }
}

/// One requested change.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingChange {
    pub key: SettingKey,
    pub value: SettingValue,
}

impl SettingChange {
    pub const fn new(key: SettingKey, value: SettingValue) -> Self {
        Self { key, value }
    }
}

/// One entry of a [`SettingsSnapshot`].
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct SettingEntry {
    pub key: SettingKey,
    pub value: SettingValue,
    pub range: SettingRange,
    pub apply: ApplyClass,
}

/// Every setting with its current value and valid range. `revision` grows
/// by one each time a change is applied; a client edits on top of a revision.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SettingsSnapshot {
    pub revision: u32,
    pub entries: Vec<SettingEntry>,
}

impl SettingsSnapshot {
    pub fn get(&self, key: SettingKey) -> Option<&SettingEntry> {
        self.entries.iter().find(|entry| entry.key == key)
    }
}

/// Codec the server prefers when the Quest supports it.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum CodecPreference {
    /// HEVC when VA-API supports it, otherwise H.264.
    #[default]
    Auto,
    Avc,
    Hevc,
    Av1,
}

impl CodecPreference {
    pub const OPTIONS: &'static [&'static str] = &["auto", "avc", "hevc", "av1"];

    pub fn parse(text: &str) -> Option<Self> {
        match text {
            "auto" => Some(Self::Auto),
            "avc" | "h264" => Some(Self::Avc),
            "hevc" | "h265" => Some(Self::Hevc),
            "av1" => Some(Self::Av1),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        Self::OPTIONS[self.index() as usize]
    }

    const fn index(self) -> u8 {
        match self {
            Self::Auto => 0,
            Self::Avc => 1,
            Self::Hevc => 2,
            Self::Av1 => 3,
        }
    }

    const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Auto),
            1 => Some(Self::Avc),
            2 => Some(Self::Hevc),
            3 => Some(Self::Av1),
            _ => None,
        }
    }
}

/// Setting 17 choices, in wire order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum SswEstimator {
    /// On the PC GPU (`snail_gpu::GpuMotionEstimator`).
    #[default]
    Pc,
    /// On the headset: reserved for PR-12, rejected for now.
    Headset,
}

impl SswEstimator {
    pub const OPTIONS: &'static [&'static str] = &["pc", "headset"];

    pub const fn index(self) -> u8 {
        match self {
            Self::Pc => 0,
            Self::Headset => 1,
        }
    }

    pub const fn from_index(index: u8) -> Option<Self> {
        match index {
            0 => Some(Self::Pc),
            1 => Some(Self::Headset),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        Self::OPTIONS[self.index() as usize]
    }
}

/// Setting 22 choices, in wire order (heights from
/// `snail_protocol::DESKTOP_RESOLUTION_HEIGHTS`).
pub const DESKTOP_RESOLUTION_OPTIONS: &[&str] = &["native", "900p", "720p", "540p"];

/// Output height of desktop resolution choice `index`; `None` keeps the
/// monitor's own size.
pub fn desktop_resolution_height(index: u8) -> Option<u32> {
    snail_protocol::DESKTOP_RESOLUTION_HEIGHTS
        .get(usize::from(index))
        .copied()
        .flatten()
}

/// Setting 24 choices, in wire order: tracker count or off.
pub const BODY_TRACKING_OPTIONS: &[&str] = &["off", "3", "6", "8"];
/// Setting 25 range: 0 (from calibration) or these bounds, in cm.
pub const BODY_HEIGHT_CM_MIN: u32 = 120;
pub const BODY_HEIGHT_CM_MAX: u32 = 220;
/// Setting 27 bounds, percent.
pub const BODY_STEP_LENGTH_PERCENT_MIN: u32 = 50;
pub const BODY_STEP_LENGTH_PERCENT_MAX: u32 = 150;
/// Setting 28 choices, in wire order.
pub const BODY_SIT_MODE_OPTIONS: &[&str] = &["auto", "sitting", "standing"];
/// Setting 38 choices, in wire order ([`crate::body_source::BodySource`]).
pub const BODY_SOURCE_OPTIONS: &[&str] = &["off", "estimated", "slimevr", "standable", "meta"];

/// Setting 46 choices, in wire order.
pub const BODY_META_SUPERVISOR_OPTIONS: &[&str] = &snail_protocol::BODY_META_SUPERVISOR_PROFILES;
/// Setting 47 choices, in wire order.
pub const BODY_META_LEG_LOCK_OPTIONS: &[&str] = &snail_protocol::BODY_META_LEG_LOCK_MODES;
/// Values of [`SettingKey::BodyProfile`], in wire order.
pub const BODY_PROFILE_OPTIONS: &[&str] = &snail_protocol::BODY_PROFILES;
/// Setting 30 choices: the clip window in seconds.
pub const CLIP_SECONDS_NAMES: &[&str] = &[
    "10", "15", "20", "30", "45", "60", "90", "120", "180", "240", "300",
];
/// Setting 31 choices, in wire order.
pub const CLIP_QUALITY_OPTIONS: &[&str] = &["normal", "high", "max"];
/// Setting 34 choices, in wire order.
pub const SPECTATOR_RESOLUTION_OPTIONS: &[&str] = &["720p", "1080p", "1440p"];
/// Setting 35 choices, in wire order.
pub const SPECTATOR_VIEW_OPTIONS: &[&str] = &["16:9", "eye"];
/// Setting 36 choices, in wire order.
pub const CLIP_CODEC_OPTIONS: &[&str] = &["h264", "hevc", "av1"];

/// Percent of the foveation presets that `server.conf` had up to v0.2.0, with
/// about the same density at the edges.
const FOVEATION_PRESETS: [(&str, u8); 4] = [
    ("off", 0),
    ("subtle", 30),
    ("balanced", 50),
    ("aggressive", 60),
];

/// Parses `foveated_encoding`: a percent or the name of an old preset.
pub fn parse_foveation(text: &str) -> Option<u32> {
    let preset = FOVEATION_PRESETS.iter().find(|(name, _)| *name == text);
    match preset {
        Some((_, percent)) => Some(u32::from(*percent)),
        None => text.strip_suffix('%').unwrap_or(text).trim().parse().ok(),
    }
}

/// Resampling choices, in wire order. Only Lanczos and HSAA are offered now
/// ([`offered_resample`]).
pub const RESAMPLE_OPTIONS: &[&str] = &["lanczos", "bilinear-cas", "bilinear", "sgsr", "hsaa"];

/// Parses a `--resample` / `resample` / `server.conf` filter name.
pub fn parse_resample(text: &str) -> Option<ResampleQuality> {
    match text {
        "lanczos" | "lanczos2" | "lanczos-cas" => Some(ResampleQuality::Lanczos2Cas),
        "bilinear-cas" => Some(ResampleQuality::BilinearCas),
        "bilinear" => Some(ResampleQuality::Bilinear),
        "sgsr" => Some(ResampleQuality::Sgsr),
        "hsaa" => Some(ResampleQuality::Hsaa),
        _ => None,
    }
}

const fn resample_index(quality: ResampleQuality) -> u8 {
    match quality {
        ResampleQuality::Lanczos2Cas => 0,
        ResampleQuality::BilinearCas => 1,
        ResampleQuality::Bilinear => 2,
        ResampleQuality::Sgsr => 3,
        ResampleQuality::Hsaa => 4,
    }
}

const fn resample_from_index(index: u8) -> Option<ResampleQuality> {
    match index {
        0 => Some(ResampleQuality::Lanczos2Cas),
        1 => Some(ResampleQuality::BilinearCas),
        2 => Some(ResampleQuality::Bilinear),
        3 => Some(ResampleQuality::Sgsr),
        4 => Some(ResampleQuality::Hsaa),
        _ => None,
    }
}

/// The filter that stands for `quality`. Only Lanczos and HSAA are left to
/// choose; the others looked the same as Lanczos in the headset.
pub const fn offered_resample(quality: ResampleQuality) -> ResampleQuality {
    match quality {
        ResampleQuality::Hsaa => ResampleQuality::Hsaa,
        _ => ResampleQuality::Lanczos2Cas,
    }
}

/// Name of a resampling filter as accepted by [`parse_resample`].
pub const fn resample_name(quality: ResampleQuality) -> &'static str {
    RESAMPLE_OPTIONS[resample_index(quality) as usize]
}

pub const BITRATE_KBPS_MIN: u32 = 1_000;
/// The top of the range only reaches a headset on the USB cable: over Wi-Fi it
/// advertises 250 Mbps and the stream is limited to that.
pub const BITRATE_KBPS_MAX: u32 = 500_000;
pub const EYE_EXTENT_MIN: u32 = 256;
pub const EYE_EXTENT_MAX: u32 = 2_560;
pub const REFRESH_HZ_MIN: u32 = 60;
pub const REFRESH_HZ_MAX: u32 = 120;
/// Render scale bounds in percent (`RenderScaleMille` 200..=1500). The manual
/// scale and the Auto-DRS bounds both range over all of it.
pub const SCALE_PERCENT_MIN: u16 = 20;
pub const SCALE_PERCENT_MAX: u16 = 150;
/// Least bitrate of the stream while the headset sleeps.
const SLEEP_BITRATE_KBPS_MIN: u32 = 4_000;
/// Highest scale sleep mode may ask for: it only lowers the render.
pub const SLEEP_SCALE_PERCENT_MAX: u16 = 100;
/// Frame caps sleep mode may ask for, besides 0 (off).
pub const SLEEP_FPS_CAP_MIN: u16 = 10;
pub const SLEEP_FPS_CAP_MAX: u16 = 144;
pub const AUDIO_VOLUME_PERCENT_MIN: u16 = 0;
pub const AUDIO_VOLUME_PERCENT_MAX: u16 = 150;
pub const MIC_GAIN_PERCENT_MIN: u16 = 0;
pub const MIC_GAIN_PERCENT_MAX: u16 = 200;
pub const DESKTOP_BITRATE_KBPS_MIN: u32 = 2_000;
pub const DESKTOP_BITRATE_KBPS_MAX: u32 = 50_000;
pub const DESKTOP_BITRATE_KBPS_DEFAULT: u32 = snail_protocol::DESKTOP_BITRATE_DEFAULT_KBPS;

/// Default bitrate for an eye size when none is configured.
pub fn default_bitrate_kbps_for_eye(eye_width: u32, eye_height: u32) -> u32 {
    let pixels = u64::from(eye_width).saturating_mul(u64::from(eye_height));
    if pixels >= 1_800 * 1_800 {
        80_000
    } else if pixels >= 1_500 * 1_500 {
        70_000
    } else if pixels >= 1_280 * 1_280 {
        60_000
    } else if pixels >= 1_280 * 720 {
        50_000
    } else if pixels >= 640 * 720 {
        25_000
    } else {
        8_000
    }
}

/// Current value of every server setting.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ServerSettings {
    pub eye_width: u32,
    pub eye_height: u32,
    pub refresh_hz: u32,
    pub bitrate_kbps: u32,
    pub abr: bool,
    pub auto_drs: bool,
    /// Last manual scale. While Auto-DRS is on the live scale moves on its own.
    pub render_scale_percent: u16,
    pub drs_min_percent: u16,
    pub drs_max_percent: u16,
    pub resample: ResampleQuality,
    /// Explicit CAS sharpening strength in percent (`0..=100`, step 5, default 0).
    pub sharpness_percent: u8,
    pub codec: CodecPreference,
    pub ssw_mode: SswMode,
    pub ssw_budget_kbps: u32,
    pub ssw_estimator: SswEstimator,
    /// Reflex-2 low-latency SSW on the headset (setting 52), off by default.
    pub ssw_reflex2: bool,
    /// Phase Sync (off until it has been compared on the headset).
    pub phase_sync: bool,
    /// Setting 54.
    pub ssw_reflex2_hands: u8,
    pub audio_enabled: bool,
    pub audio_volume_percent: u16,
    pub mic_enabled: bool,
    pub mic_gain_percent: u16,
    /// Index into [`DESKTOP_RESOLUTION_OPTIONS`].
    pub desktop_resolution: u8,
    pub desktop_bitrate_kbps: u32,
    /// Tracker set of the estimator: index into [`BODY_TRACKING_OPTIONS`],
    /// 1..=3 (an old `server.conf` may hold 0, read as six). Whether the
    /// estimator runs at all is [`Self::body_source`].
    pub body_tracking: u8,
    /// 0 = from calibration.
    pub body_height_cm: u16,
    pub body_smoothing_percent: u16,
    pub body_step_length_percent: u16,
    /// Index into [`BODY_SIT_MODE_OPTIONS`].
    pub body_sit_mode: u8,
    /// Clips and OBS mirror (settings 29–36), off by default.
    pub streamers: crate::streamers::StreamersSettings,
    /// Controller tracking-loss safeguards (setting 37), off by default.
    pub controller_safeguards: bool,
    /// Who feeds the body trackers (setting 38), off by default.
    pub body_source: crate::body_source::BodySource,
    /// Switch to SlimeVR when physical trackers appear (setting 39), on by default.
    pub body_auto_real: bool,
    /// High-fidelity Meta body tracking (setting 45), on by default.
    pub body_meta_fidelity: bool,
    /// Supervisor of the Meta trackers (setting 46), index into
    /// [`BODY_META_SUPERVISOR_OPTIONS`].
    pub body_meta_supervisor: u8,
    /// Leg lock of the Meta body (setting 47), index into
    /// [`BODY_META_LEG_LOCK_OPTIONS`], off by default.
    pub body_meta_leg_lock: u8,
    /// Floor profile (setting 49), index into [`BODY_PROFILE_OPTIONS`].
    pub body_profile: u8,
    /// Floor of each profile over the tracking floor, millimetres (settings
    /// 50 and 51).
    pub body_floor_mm: [i16; 2],
    /// Estimator segments set by hand in the Tracking bubble (`tracking.conf`).
    pub body_proportions: crate::body_proportions::BodyProportionsMm,
    /// Scale asked for by a sleeping headset (setting 41); 0 is off.
    pub sleep_scale_percent: u16,
    /// Frame cap asked for by a sleeping headset (setting 42); 0 is off.
    pub sleep_fps_cap: u16,
    /// Forward optical hand tracking into SteamVR (setting 43), off by default.
    pub hand_tracking: bool,
    /// Foveated encoding in percent; 0 is off.
    pub foveation_percent: u8,
    /// 10-bit video where the codec, the GPU and the headset allow it.
    pub ten_bit_color: bool,
    /// Space Drag movement speed multiplier in percent (`100..=1000`, step 50; `100` = `1.0x`).
    pub space_drag_speed_percent: u16,
}

impl Default for ServerSettings {
    fn default() -> Self {
        Self {
            eye_width: 640,
            eye_height: 360,
            refresh_hz: 90,
            bitrate_kbps: default_bitrate_kbps_for_eye(640, 360),
            abr: true,
            auto_drs: false,
            render_scale_percent: 100,
            drs_min_percent: 70,
            drs_max_percent: 100,
            resample: ResampleQuality::Lanczos2Cas,
            sharpness_percent: 0,
            codec: CodecPreference::Auto,
            // Off by default so lower-spec GPUs/CPUs and Quest 2 keep
            // zero-copy direct present until the user opts into SSW/Reflex-2.
            ssw_mode: SswMode::Off,
            ssw_budget_kbps: SSW_BUDGET_KBPS_DEFAULT,
            ssw_estimator: SswEstimator::Pc,
            ssw_reflex2: false,
            phase_sync: false,
            ssw_reflex2_hands: 100,
            audio_enabled: true,
            audio_volume_percent: 100,
            mic_enabled: true,
            mic_gain_percent: 100,
            desktop_resolution: 0,
            desktop_bitrate_kbps: DESKTOP_BITRATE_KBPS_DEFAULT,
            body_tracking: 2,
            body_height_cm: 0,
            body_smoothing_percent: 50,
            body_step_length_percent: 100,
            body_sit_mode: 0,
            streamers: crate::streamers::StreamersSettings::default(),
            controller_safeguards: false,
            body_source: crate::body_source::BodySource::Off,
            body_auto_real: true,
            body_meta_fidelity: true,
            body_meta_supervisor: snail_protocol::BODY_META_SUPERVISOR_DEFAULT,
            body_meta_leg_lock: 0,
            body_profile: 0,
            body_floor_mm: [0; 2],
            body_proportions: crate::body_proportions::BodyProportionsMm([0; 11]),
            sleep_scale_percent: 0,
            sleep_fps_cap: 0,
            hand_tracking: false,
            foveation_percent: FOVEATION_PERCENT_DEFAULT,
            ten_bit_color: false,
            space_drag_speed_percent: snail_protocol::SPACE_DRAG_SPEED_DEFAULT_PERCENT as u16,
        }
    }
}

impl ServerSettings {
    pub const fn bitrate_bps(&self) -> u32 {
        self.bitrate_kbps.saturating_mul(1_000)
    }

    pub const fn refresh_millihz(&self) -> u32 {
        self.refresh_hz.saturating_mul(1_000)
    }

    pub const fn render_scale_mille(&self) -> u16 {
        self.render_scale_percent.saturating_mul(10)
    }

    /// Size of each eye of the stream.
    pub const fn eye(&self) -> (u32, u32) {
        (self.eye_width, self.eye_height)
    }

    /// The same while the headset sleeps: half, so it decodes and draws a
    /// quarter of the pixels. Not less, so the resampling of the PC still
    /// hides how little the game renders.
    pub fn sleep_eye(&self) -> (u32, u32) {
        let half = |side: u32| {
            (side / 2)
                .next_multiple_of(16)
                .max(EYE_EXTENT_MIN)
                .min(side)
        };
        (half(self.eye_width), half(self.eye_height))
    }

    /// Bitrate for a stream of [`Self::sleep_eye`].
    pub fn sleep_bitrate_bps(&self) -> u32 {
        (self.bitrate_kbps / 4)
            .max(SLEEP_BITRATE_KBPS_MIN)
            .min(self.bitrate_kbps)
            .saturating_mul(1_000)
    }

    /// `mille` of the user's eye as a scale of [`Self::sleep_eye`].
    pub fn scale_of_sleep_eye(&self, mille: u16) -> u16 {
        let (width, _) = self.sleep_eye();
        let scale = u32::from(mille) * self.eye_width / width.max(1);
        scale.clamp(u32::from(mille), 1_000) as u16
    }

    /// Scale to render at while the headset sleeps; `None` when it does not.
    /// Never above what the user has.
    pub fn sleep_scale_mille(&self) -> Option<u16> {
        let own = if self.auto_drs {
            self.drs_max_percent
        } else {
            self.render_scale_percent
        };
        (self.sleep_scale_percent != 0).then(|| self.sleep_scale_percent.min(own) * 10)
    }

    pub const fn drs_min_mille(&self) -> u16 {
        self.drs_min_percent.saturating_mul(10)
    }

    pub const fn drs_max_mille(&self) -> u16 {
        self.drs_max_percent.saturating_mul(10)
    }

    /// Setting 24 as the wire shows it: the tracker set while the estimator
    /// or Meta is the source, else 0 (off).
    pub fn estimated_set(&self) -> u8 {
        use crate::body_source::BodySource;
        if matches!(self.body_source, BodySource::Estimated | BodySource::Meta) {
            match self.body_tracking {
                1..=3 => self.body_tracking,
                _ => 2,
            }
        } else {
            0
        }
    }

    /// Tracker set of the estimator and the Meta source.
    fn tracker_set(&self) -> snail_body::TrackerSet {
        match self.body_tracking {
            1 => snail_body::TrackerSet::Three,
            3 => snail_body::TrackerSet::Eight,
            _ => snail_body::TrackerSet::Six,
        }
    }

    /// Meta body settings, or `None` while another source is active.
    pub fn meta_body_config(&self) -> Option<crate::meta_body::MetaBodyConfig> {
        use snail_body::{LegLockMode, SupervisorProfile};
        (self.body_source == crate::body_source::BodySource::Meta).then(|| {
            crate::meta_body::MetaBodyConfig {
                trackers: self.tracker_set(),
                profile: match self.body_meta_supervisor {
                    0 => None,
                    1 => Some(SupervisorProfile::Stable),
                    3 => Some(SupervisorProfile::Responsive),
                    _ => Some(SupervisorProfile::Balanced),
                },
                leg_lock: match self.body_meta_leg_lock {
                    1 => LegLockMode::Lying,
                    2 => LegLockMode::Always,
                    _ => LegLockMode::Off,
                },
            }
        })
    }

    /// Estimator settings, or `None` while the estimator is not the source.
    pub fn body_config(&self) -> Option<snail_body::BodyConfig> {
        if self.body_source != crate::body_source::BodySource::Estimated {
            return None;
        }
        Some(snail_body::BodyConfig {
            trackers: self.tracker_set(),
            user_height_m: (self.body_height_cm != 0)
                .then(|| f32::from(self.body_height_cm) / 100.0),
            smoothing: f32::from(self.body_smoothing_percent.min(100)) / 100.0,
            step_length_scale: f32::from(self.body_step_length_percent) / 100.0,
            sit_mode: match self.body_sit_mode {
                1 => snail_body::SitMode::ForceSitting,
                2 => snail_body::SitMode::ForceStanding,
                _ => snail_body::SitMode::Auto,
            },
            seated: self.body_profile == 1,
            floor_y: f32::from(self.body_floor_mm[usize::from(self.body_profile.min(1))]) / 1000.0,
            proportions: self.body_proportions.to_overrides(),
        })
    }

    pub fn value(&self, key: SettingKey) -> SettingValue {
        match key {
            SettingKey::BitrateKbps => SettingValue::U32(self.bitrate_kbps),
            SettingKey::RenderScalePercent => {
                SettingValue::U32(u32::from(self.render_scale_percent))
            }
            SettingKey::EyeWidth => SettingValue::U32(self.eye_width),
            SettingKey::EyeHeight => SettingValue::U32(self.eye_height),
            SettingKey::RefreshHz => SettingValue::U32(self.refresh_hz),
            SettingKey::Codec => SettingValue::Choice(self.codec.index()),
            SettingKey::Abr => SettingValue::Bool(self.abr),
            SettingKey::AutoDrs => SettingValue::Bool(self.auto_drs),
            SettingKey::DrsMinPercent => SettingValue::U32(u32::from(self.drs_min_percent)),
            SettingKey::DrsMaxPercent => SettingValue::U32(u32::from(self.drs_max_percent)),
            SettingKey::Resample => SettingValue::Choice(resample_index(self.resample)),
            SettingKey::SharpnessPercent => SettingValue::U32(u32::from(self.sharpness_percent)),
            SettingKey::SswMode => SettingValue::Choice(self.ssw_mode.index()),
            SettingKey::SswMotionBudgetKbps => SettingValue::U32(self.ssw_budget_kbps),
            SettingKey::SswEstimator => SettingValue::Choice(self.ssw_estimator.index()),
            SettingKey::SswReflex2 => SettingValue::Bool(self.ssw_reflex2),
            SettingKey::PhaseSync => SettingValue::Bool(self.phase_sync),
            SettingKey::SswReflex2Hands => SettingValue::U32(u32::from(self.ssw_reflex2_hands)),
            SettingKey::AudioEnabled => SettingValue::Bool(self.audio_enabled),
            SettingKey::AudioVolumePercent => {
                SettingValue::U32(u32::from(self.audio_volume_percent))
            }
            SettingKey::MicEnabled => SettingValue::Bool(self.mic_enabled),
            SettingKey::MicGainPercent => SettingValue::U32(u32::from(self.mic_gain_percent)),
            SettingKey::DesktopResolution => SettingValue::Choice(self.desktop_resolution),
            SettingKey::DesktopBitrateKbps => SettingValue::U32(self.desktop_bitrate_kbps),
            SettingKey::BodyTracking => SettingValue::Choice(self.estimated_set()),
            SettingKey::BodyHeightCm => SettingValue::U32(u32::from(self.body_height_cm)),
            SettingKey::BodySmoothingPercent => {
                SettingValue::U32(u32::from(self.body_smoothing_percent))
            }
            SettingKey::BodyStepLengthPercent => {
                SettingValue::U32(u32::from(self.body_step_length_percent))
            }
            SettingKey::BodySitMode => SettingValue::Choice(self.body_sit_mode),
            SettingKey::ClipsEnabled => SettingValue::Bool(self.streamers.clips_enabled),
            SettingKey::ClipSeconds => SettingValue::Choice(self.streamers.clip_seconds),
            SettingKey::ClipQuality => SettingValue::Choice(self.streamers.clip_quality as u8),
            SettingKey::ClipMic => SettingValue::Bool(self.streamers.clip_mic),
            SettingKey::MirrorEnabled => SettingValue::Bool(self.streamers.mirror_enabled),
            SettingKey::SpectatorResolution => SettingValue::Choice(self.streamers.resolution),
            SettingKey::SpectatorView => SettingValue::Choice(self.streamers.view as u8),
            SettingKey::ClipCodec => SettingValue::Choice(self.streamers.codec as u8),
            SettingKey::ControllerSafeguards => SettingValue::Bool(self.controller_safeguards),
            SettingKey::BodySource => SettingValue::Choice(self.body_source.index()),
            SettingKey::BodyAutoReal => SettingValue::Bool(self.body_auto_real),
            SettingKey::SleepScalePercent => SettingValue::U32(u32::from(self.sleep_scale_percent)),
            SettingKey::SleepFpsCap => SettingValue::U32(u32::from(self.sleep_fps_cap)),
            SettingKey::HandTracking => SettingValue::Bool(self.hand_tracking),
            SettingKey::FoveationPercent => SettingValue::U32(u32::from(self.foveation_percent)),
            SettingKey::TenBitColor => SettingValue::Bool(self.ten_bit_color),
            SettingKey::BodyMetaFidelity => SettingValue::Bool(self.body_meta_fidelity),
            SettingKey::BodyMetaSupervisor => SettingValue::Choice(self.body_meta_supervisor),
            SettingKey::BodyMetaLegLock => SettingValue::Choice(self.body_meta_leg_lock),
            SettingKey::BodyProfile => SettingValue::Choice(self.body_profile),
            SettingKey::BodyFloorStanding => {
                SettingValue::U32(floor_to_wire(self.body_floor_mm[0]))
            }
            SettingKey::BodyFloorSeated => SettingValue::U32(floor_to_wire(self.body_floor_mm[1])),
            SettingKey::SpaceDragSpeedPercent => {
                SettingValue::U32(u32::from(self.space_drag_speed_percent))
            }
        }
    }

    /// Valid values of `key` given the other current settings. The manual
    /// render scale ranges over the whole `20..=150 %`; it is independent of
    /// the Auto-DRS bounds, which only limit the automatic scale.
    pub fn range(&self, key: SettingKey) -> SettingRange {
        let u32_range = |min: u32, max: u32, step: u32| SettingRange::U32 { min, max, step };
        let scale_range = || {
            u32_range(
                u32::from(SCALE_PERCENT_MIN),
                u32::from(SCALE_PERCENT_MAX),
                5,
            )
        };
        match key {
            SettingKey::BitrateKbps => u32_range(BITRATE_KBPS_MIN, BITRATE_KBPS_MAX, 1_000),
            SettingKey::RenderScalePercent => scale_range(),
            SettingKey::EyeWidth | SettingKey::EyeHeight => {
                u32_range(EYE_EXTENT_MIN, EYE_EXTENT_MAX, 16)
            }
            SettingKey::RefreshHz => u32_range(REFRESH_HZ_MIN, REFRESH_HZ_MAX, 1),
            SettingKey::Codec => SettingRange::Choice {
                options: CodecPreference::OPTIONS,
            },
            SettingKey::Abr
            | SettingKey::AutoDrs
            | SettingKey::AudioEnabled
            | SettingKey::MicEnabled
            | SettingKey::ClipsEnabled
            | SettingKey::ClipMic
            | SettingKey::MirrorEnabled
            | SettingKey::ControllerSafeguards
            | SettingKey::BodyAutoReal
            | SettingKey::HandTracking
            | SettingKey::BodyMetaFidelity
            | SettingKey::SswReflex2
            | SettingKey::TenBitColor
            | SettingKey::PhaseSync => SettingRange::Bool,
            SettingKey::SswReflex2Hands => u32_range(0, 100, 5),
            SettingKey::SpaceDragSpeedPercent => u32_range(
                snail_runtime::SPACE_DRAG_SPEED_MIN_PERCENT,
                snail_runtime::SPACE_DRAG_SPEED_MAX_PERCENT,
                snail_runtime::SPACE_DRAG_SPEED_STEP_PERCENT,
            ),
            SettingKey::BodyMetaSupervisor => SettingRange::Choice {
                options: BODY_META_SUPERVISOR_OPTIONS,
            },
            SettingKey::BodyMetaLegLock => SettingRange::Choice {
                options: BODY_META_LEG_LOCK_OPTIONS,
            },
            SettingKey::FoveationPercent => u32_range(0, u32::from(FOVEATION_PERCENT_MAX), 5),
            SettingKey::BodyProfile => SettingRange::Choice {
                options: BODY_PROFILE_OPTIONS,
            },
            SettingKey::BodyFloorStanding | SettingKey::BodyFloorSeated => {
                u32_range(0, BODY_FLOOR_WIRE_MAX, 1)
            }
            SettingKey::BodySource => SettingRange::Choice {
                options: BODY_SOURCE_OPTIONS,
            },
            SettingKey::ClipSeconds => SettingRange::Choice {
                options: CLIP_SECONDS_NAMES,
            },
            SettingKey::ClipQuality => SettingRange::Choice {
                options: CLIP_QUALITY_OPTIONS,
            },
            SettingKey::SpectatorResolution => SettingRange::Choice {
                options: SPECTATOR_RESOLUTION_OPTIONS,
            },
            SettingKey::SpectatorView => SettingRange::Choice {
                options: SPECTATOR_VIEW_OPTIONS,
            },
            SettingKey::ClipCodec => SettingRange::Choice {
                options: CLIP_CODEC_OPTIONS,
            },
            SettingKey::DrsMinPercent | SettingKey::DrsMaxPercent => scale_range(),
            SettingKey::Resample => SettingRange::Choice {
                options: RESAMPLE_OPTIONS,
            },
            SettingKey::SswMode => SettingRange::Choice {
                options: SswMode::OPTIONS,
            },
            SettingKey::SswMotionBudgetKbps => u32_range(
                SSW_BUDGET_KBPS_MIN,
                SSW_BUDGET_KBPS_MAX,
                SSW_BUDGET_KBPS_STEP,
            ),
            SettingKey::SswEstimator => SettingRange::Choice {
                options: SswEstimator::OPTIONS,
            },
            SettingKey::AudioVolumePercent => u32_range(
                u32::from(AUDIO_VOLUME_PERCENT_MIN),
                u32::from(AUDIO_VOLUME_PERCENT_MAX),
                5,
            ),
            SettingKey::MicGainPercent => u32_range(
                u32::from(MIC_GAIN_PERCENT_MIN),
                u32::from(MIC_GAIN_PERCENT_MAX),
                5,
            ),
            SettingKey::DesktopResolution => SettingRange::Choice {
                options: DESKTOP_RESOLUTION_OPTIONS,
            },
            SettingKey::DesktopBitrateKbps => {
                u32_range(DESKTOP_BITRATE_KBPS_MIN, DESKTOP_BITRATE_KBPS_MAX, 1_000)
            }
            SettingKey::BodyTracking => SettingRange::Choice {
                options: BODY_TRACKING_OPTIONS,
            },
            // 0 means "from calibration"; 1..120 is rejected by `check`.
            SettingKey::BodyHeightCm => u32_range(0, BODY_HEIGHT_CM_MAX, 1),
            SettingKey::BodySmoothingPercent | SettingKey::SharpnessPercent => u32_range(0, 100, 5),
            SettingKey::BodyStepLengthPercent => u32_range(
                BODY_STEP_LENGTH_PERCENT_MIN,
                BODY_STEP_LENGTH_PERCENT_MAX,
                5,
            ),
            SettingKey::BodySitMode => SettingRange::Choice {
                options: BODY_SIT_MODE_OPTIONS,
            },
            // 0 means off; what is between it and the minimum is rejected by
            // `check`.
            SettingKey::SleepScalePercent => u32_range(0, u32::from(SLEEP_SCALE_PERCENT_MAX), 1),
            SettingKey::SleepFpsCap => u32_range(0, u32::from(SLEEP_FPS_CAP_MAX), 1),
        }
    }

    /// Checks `value` against the range of `key` in the current settings.
    pub fn check(&self, change: SettingChange) -> Result<(), RejectReason> {
        self.range(change.key).check(change.value)?;
        match (change.key, change.value) {
            (SettingKey::BodyHeightCm, SettingValue::U32(cm))
                if cm != 0 && cm < BODY_HEIGHT_CM_MIN =>
            {
                Err(RejectReason::OutOfRange)
            }
            (SettingKey::SleepScalePercent, SettingValue::U32(percent))
                if percent != 0 && percent < u32::from(SCALE_PERCENT_MIN) =>
            {
                Err(RejectReason::OutOfRange)
            }
            (SettingKey::SleepFpsCap, SettingValue::U32(fps))
                if fps != 0 && fps < u32::from(SLEEP_FPS_CAP_MIN) =>
            {
                Err(RejectReason::OutOfRange)
            }
            _ => Ok(()),
        }
    }

    /// Stores a value already accepted by [`Self::check`] (or by the caller's
    /// own validation). Values of the wrong kind are ignored.
    pub fn store(&mut self, change: SettingChange) {
        let narrow = |value: u32| u16::try_from(value).unwrap_or(u16::MAX);
        match (change.key, change.value) {
            (SettingKey::BitrateKbps, SettingValue::U32(value)) => self.bitrate_kbps = value,
            (SettingKey::RenderScalePercent, SettingValue::U32(value)) => {
                self.render_scale_percent = narrow(value);
            }
            (SettingKey::EyeWidth, SettingValue::U32(value)) => self.eye_width = value,
            (SettingKey::EyeHeight, SettingValue::U32(value)) => self.eye_height = value,
            (SettingKey::RefreshHz, SettingValue::U32(value)) => self.refresh_hz = value,
            (SettingKey::Codec, SettingValue::Choice(index)) => {
                if let Some(codec) = CodecPreference::from_index(index) {
                    self.codec = codec;
                }
            }
            (SettingKey::Abr, SettingValue::Bool(value)) => self.abr = value,
            (SettingKey::AutoDrs, SettingValue::Bool(value)) => self.auto_drs = value,
            (SettingKey::DrsMinPercent, SettingValue::U32(value)) => {
                self.drs_min_percent = narrow(value);
            }
            (SettingKey::DrsMaxPercent, SettingValue::U32(value)) => {
                self.drs_max_percent = narrow(value);
            }
            (SettingKey::Resample, SettingValue::Choice(index)) => {
                if let Some(quality) = resample_from_index(index) {
                    self.resample = offered_resample(quality);
                }
            }
            (SettingKey::SswMode, SettingValue::Choice(index)) => {
                if let Some(mode) = SswMode::from_index(index) {
                    self.ssw_mode = mode;
                }
            }
            (SettingKey::SswMotionBudgetKbps, SettingValue::U32(value)) => {
                self.ssw_budget_kbps = value;
            }
            (SettingKey::SswEstimator, SettingValue::Choice(index)) => {
                if let Some(estimator) = SswEstimator::from_index(index) {
                    self.ssw_estimator = estimator;
                }
            }
            (SettingKey::SswReflex2, SettingValue::Bool(value)) => {
                self.ssw_reflex2 = value;
            }
            (SettingKey::PhaseSync, SettingValue::Bool(value)) => self.phase_sync = value,
            (SettingKey::SswReflex2Hands, SettingValue::U32(value)) => {
                self.ssw_reflex2_hands = value.min(100) as u8;
            }
            (SettingKey::AudioEnabled, SettingValue::Bool(value)) => self.audio_enabled = value,
            (SettingKey::AudioVolumePercent, SettingValue::U32(value)) => {
                self.audio_volume_percent = narrow(value);
            }
            (SettingKey::MicEnabled, SettingValue::Bool(value)) => self.mic_enabled = value,
            (SettingKey::MicGainPercent, SettingValue::U32(value)) => {
                self.mic_gain_percent = narrow(value);
            }
            (SettingKey::DesktopResolution, SettingValue::Choice(index)) => {
                if usize::from(index) < DESKTOP_RESOLUTION_OPTIONS.len() {
                    self.desktop_resolution = index;
                }
            }
            (SettingKey::DesktopBitrateKbps, SettingValue::U32(value)) => {
                self.desktop_bitrate_kbps = value;
            }
            // Setting 24 as older headsets and `--fbt` use it: off stops
            // the estimator, a set turns it on (tracking plan §2). The Meta
            // source shares the set and stays selected when it changes.
            (SettingKey::BodyTracking, SettingValue::Choice(0)) => {
                if matches!(
                    self.body_source,
                    crate::body_source::BodySource::Estimated
                        | crate::body_source::BodySource::Meta
                ) {
                    self.body_source = crate::body_source::BodySource::Off;
                }
            }
            (SettingKey::BodyTracking, SettingValue::Choice(index))
                if usize::from(index) < BODY_TRACKING_OPTIONS.len() =>
            {
                self.body_tracking = index;
                if self.body_source != crate::body_source::BodySource::Meta {
                    self.body_source = crate::body_source::BodySource::Estimated;
                }
            }
            (SettingKey::BodySource, SettingValue::Choice(index)) => {
                if let Some(source) = crate::body_source::BodySource::from_index(index) {
                    self.body_source = source;
                }
            }
            (SettingKey::BodyAutoReal, SettingValue::Bool(value)) => self.body_auto_real = value,
            (SettingKey::BodyMetaFidelity, SettingValue::Bool(value)) => {
                self.body_meta_fidelity = value;
            }
            (SettingKey::BodyMetaSupervisor, SettingValue::Choice(index)) => {
                if usize::from(index) < BODY_META_SUPERVISOR_OPTIONS.len() {
                    self.body_meta_supervisor = index;
                }
            }
            (SettingKey::BodyMetaLegLock, SettingValue::Choice(index)) => {
                if usize::from(index) < BODY_META_LEG_LOCK_OPTIONS.len() {
                    self.body_meta_leg_lock = index;
                }
            }
            (SettingKey::BodyProfile, SettingValue::Choice(index)) => {
                if usize::from(index) < BODY_PROFILE_OPTIONS.len() {
                    self.body_profile = index;
                }
            }
            (SettingKey::BodyFloorStanding, SettingValue::U32(value)) => {
                self.body_floor_mm[0] = floor_from_wire(value);
            }
            (SettingKey::BodyFloorSeated, SettingValue::U32(value)) => {
                self.body_floor_mm[1] = floor_from_wire(value);
            }
            (SettingKey::BodyHeightCm, SettingValue::U32(value)) => {
                self.body_height_cm = narrow(value);
            }
            (SettingKey::BodySmoothingPercent, SettingValue::U32(value)) => {
                self.body_smoothing_percent = narrow(value);
            }
            (SettingKey::SharpnessPercent, SettingValue::U32(value)) => {
                self.sharpness_percent = u8::try_from(value).unwrap_or(100);
            }
            (SettingKey::BodyStepLengthPercent, SettingValue::U32(value)) => {
                self.body_step_length_percent = narrow(value);
            }
            (SettingKey::BodySitMode, SettingValue::Choice(index))
                if usize::from(index) < BODY_SIT_MODE_OPTIONS.len() =>
            {
                self.body_sit_mode = index;
            }
            (SettingKey::ClipsEnabled, SettingValue::Bool(value)) => {
                self.streamers.clips_enabled = value;
            }
            (SettingKey::ClipSeconds, SettingValue::Choice(index)) => {
                if usize::from(index) < CLIP_SECONDS_NAMES.len() {
                    self.streamers.clip_seconds = index;
                }
            }
            (SettingKey::ClipQuality, SettingValue::Choice(index)) => {
                if let Some(quality) = snail_protocol::ClipQuality::from_index(index) {
                    self.streamers.clip_quality = quality;
                }
            }
            (SettingKey::ClipMic, SettingValue::Bool(value)) => self.streamers.clip_mic = value,
            (SettingKey::MirrorEnabled, SettingValue::Bool(value)) => {
                self.streamers.mirror_enabled = value;
            }
            (SettingKey::SpectatorResolution, SettingValue::Choice(index)) => {
                if usize::from(index) < SPECTATOR_RESOLUTION_OPTIONS.len() {
                    self.streamers.resolution = index;
                }
            }
            (SettingKey::SpectatorView, SettingValue::Choice(index)) => {
                if let Some(view) = snail_protocol::SpectatorView::from_index(index) {
                    self.streamers.view = view;
                }
            }
            (SettingKey::ClipCodec, SettingValue::Choice(index)) => {
                if let Some(codec) = snail_protocol::ClipCodec::from_index(index) {
                    self.streamers.codec = codec;
                }
            }
            (SettingKey::ControllerSafeguards, SettingValue::Bool(value)) => {
                self.controller_safeguards = value;
            }
            (SettingKey::SleepScalePercent, SettingValue::U32(value)) => {
                self.sleep_scale_percent = narrow(value);
            }
            (SettingKey::SleepFpsCap, SettingValue::U32(value)) => {
                self.sleep_fps_cap = narrow(value);
            }
            (SettingKey::HandTracking, SettingValue::Bool(value)) => {
                self.hand_tracking = value;
            }
            (SettingKey::FoveationPercent, SettingValue::U32(value)) => {
                self.foveation_percent = u8::try_from(value).unwrap_or(FOVEATION_PERCENT_MAX);
            }
            (SettingKey::TenBitColor, SettingValue::Bool(value)) => {
                self.ten_bit_color = value;
            }
            (SettingKey::SpaceDragSpeedPercent, SettingValue::U32(value)) => {
                self.space_drag_speed_percent = narrow(value);
            }
            _ => {}
        }
    }

    /// Every setting with its value, range and apply class.
    pub fn snapshot(&self, revision: u32) -> SettingsSnapshot {
        SettingsSnapshot {
            revision,
            entries: SettingKey::ALL
                .into_iter()
                .map(|key| SettingEntry {
                    key,
                    value: self.value(key),
                    range: self.range(key),
                    apply: key.apply_class(),
                })
                .collect(),
        }
    }

    /// Human-readable value of `key` (`50 Mbps`, `on`, `lanczos`…).
    pub fn display(&self, key: SettingKey) -> String {
        match key {
            SettingKey::BitrateKbps => format!("{} Mbps", format_mbps(self.bitrate_kbps)),
            SettingKey::RenderScalePercent => format!("{} %", self.render_scale_percent),
            SettingKey::EyeWidth => format!("{} px", self.eye_width),
            SettingKey::EyeHeight => format!("{} px", self.eye_height),
            SettingKey::RefreshHz => format!("{} Hz", self.refresh_hz),
            SettingKey::Codec => self.codec.name().to_owned(),
            SettingKey::Abr => on_off(self.abr).to_owned(),
            SettingKey::AutoDrs => on_off(self.auto_drs).to_owned(),
            SettingKey::DrsMinPercent => format!("{} %", self.drs_min_percent),
            SettingKey::DrsMaxPercent => format!("{} %", self.drs_max_percent),
            SettingKey::Resample => resample_name(self.resample).to_owned(),
            SettingKey::SharpnessPercent => format!("{} %", self.sharpness_percent),
            SettingKey::SswMode => self.ssw_mode.name().to_owned(),
            SettingKey::SswMotionBudgetKbps => format!("{} kbps", self.ssw_budget_kbps),
            SettingKey::SswEstimator => self.ssw_estimator.name().to_owned(),
            SettingKey::SswReflex2 => on_off(self.ssw_reflex2).to_owned(),
            SettingKey::PhaseSync => on_off(self.phase_sync).to_owned(),
            SettingKey::SswReflex2Hands => format!("{} %", self.ssw_reflex2_hands),
            SettingKey::SpaceDragSpeedPercent => {
                format!("{:.1}x", f32::from(self.space_drag_speed_percent) / 100.0)
            }
            SettingKey::AudioEnabled => on_off(self.audio_enabled).to_owned(),
            SettingKey::AudioVolumePercent => format!("{} %", self.audio_volume_percent),
            SettingKey::MicEnabled => on_off(self.mic_enabled).to_owned(),
            SettingKey::MicGainPercent => format!("{} %", self.mic_gain_percent),
            SettingKey::DesktopResolution => DESKTOP_RESOLUTION_OPTIONS
                .get(usize::from(self.desktop_resolution))
                .copied()
                .unwrap_or("native")
                .to_owned(),
            SettingKey::DesktopBitrateKbps => {
                format!("{} Mbps", format_mbps(self.desktop_bitrate_kbps))
            }
            SettingKey::BodyTracking => match self.estimated_set() {
                0 => "off".to_owned(),
                index => format!(
                    "{} trackers",
                    BODY_TRACKING_OPTIONS
                        .get(usize::from(index))
                        .copied()
                        .unwrap_or("?")
                ),
            },
            SettingKey::BodyHeightCm => match self.body_height_cm {
                0 => "from calibration".to_owned(),
                cm => format!("{cm} cm"),
            },
            SettingKey::BodySmoothingPercent => format!("{} %", self.body_smoothing_percent),
            SettingKey::BodyStepLengthPercent => format!("{} %", self.body_step_length_percent),
            SettingKey::BodySitMode => BODY_SIT_MODE_OPTIONS
                .get(usize::from(self.body_sit_mode))
                .copied()
                .unwrap_or("auto")
                .to_owned(),
            SettingKey::ClipsEnabled => on_off(self.streamers.clips_enabled).to_owned(),
            SettingKey::ClipSeconds => format!("{} s", self.streamers.clip_window_s()),
            SettingKey::ClipQuality => {
                choice_name(CLIP_QUALITY_OPTIONS, self.streamers.clip_quality as u8)
            }
            SettingKey::ClipMic => on_off(self.streamers.clip_mic).to_owned(),
            SettingKey::MirrorEnabled => on_off(self.streamers.mirror_enabled).to_owned(),
            SettingKey::SpectatorResolution => {
                choice_name(SPECTATOR_RESOLUTION_OPTIONS, self.streamers.resolution)
            }
            SettingKey::SpectatorView => {
                choice_name(SPECTATOR_VIEW_OPTIONS, self.streamers.view as u8)
            }
            SettingKey::ClipCodec => choice_name(CLIP_CODEC_OPTIONS, self.streamers.codec as u8),
            SettingKey::ControllerSafeguards => on_off(self.controller_safeguards).to_owned(),
            SettingKey::BodySource => self.body_source.name().to_owned(),
            SettingKey::BodyAutoReal => on_off(self.body_auto_real).to_owned(),
            SettingKey::SleepScalePercent => match self.sleep_scale_percent {
                0 => "off".to_owned(),
                percent => format!("{percent} %"),
            },
            SettingKey::SleepFpsCap => match self.sleep_fps_cap {
                0 => "off".to_owned(),
                fps => format!("{fps} fps"),
            },
            SettingKey::HandTracking => on_off(self.hand_tracking).to_owned(),
            SettingKey::TenBitColor => on_off(self.ten_bit_color).to_owned(),
            SettingKey::FoveationPercent => match self.foveation_percent {
                0 => "off".to_owned(),
                percent => format!("{percent} %"),
            },
            SettingKey::BodyMetaFidelity => on_off(self.body_meta_fidelity).to_owned(),
            SettingKey::BodyMetaLegLock => BODY_META_LEG_LOCK_OPTIONS
                .get(usize::from(self.body_meta_leg_lock))
                .copied()
                .unwrap_or("?")
                .to_owned(),
            SettingKey::BodyProfile => choice_name(BODY_PROFILE_OPTIONS, self.body_profile),
            SettingKey::BodyFloorStanding => format_floor(self.body_floor_mm[0]),
            SettingKey::BodyFloorSeated => format_floor(self.body_floor_mm[1]),
            SettingKey::BodyMetaSupervisor => BODY_META_SUPERVISOR_OPTIONS
                .get(usize::from(self.body_meta_supervisor))
                .copied()
                .unwrap_or("?")
                .to_owned(),
        }
    }
}

/// Largest wire value of the floor settings.
const BODY_FLOOR_WIRE_MAX: u32 = match snail_protocol::BODY_FLOOR_RANGE {
    snail_protocol::SettingRange::U32 { maximum, .. } => maximum,
    _ => 0,
};

/// Wire value of a floor `mm` over the tracking floor.
pub fn floor_to_wire(mm: i16) -> u32 {
    let zero = snail_protocol::BODY_FLOOR_ZERO_MM as i32;
    (i32::from(mm) + zero).clamp(0, BODY_FLOOR_WIRE_MAX as i32) as u32
}

fn floor_from_wire(value: u32) -> i16 {
    let zero = snail_protocol::BODY_FLOOR_ZERO_MM as i32;
    (value.min(BODY_FLOOR_WIRE_MAX) as i32 - zero) as i16
}

/// `80.0cm`, readable by `parse_value`.
pub fn format_floor(mm: i16) -> String {
    format!("{:.1}cm", f32::from(mm) / 10.0)
}

fn choice_name(options: &[&str], index: u8) -> String {
    options
        .get(usize::from(index))
        .copied()
        .unwrap_or("?")
        .to_owned()
}

pub(crate) const fn on_off(value: bool) -> &'static str {
    if value {
        "on"
    } else {
        "off"
    }
}

/// `50000` → `50`, `37500` → `37.5`.
pub(crate) fn format_mbps(kbps: u32) -> String {
    let (whole, fraction) = (kbps / 1_000, kbps % 1_000);
    if fraction == 0 {
        whole.to_string()
    } else {
        format!("{whole}.{fraction:03}")
            .trim_end_matches('0')
            .to_owned()
    }
}

/// Parses `50`, `37.5` or `12.345` Mbps into kbit/s.
pub(crate) fn parse_mbps(text: &str) -> Option<u32> {
    let (whole, fraction) = text.split_once('.').unwrap_or((text, ""));
    if whole.is_empty()
        || fraction.len() > 3
        || !text.bytes().all(|b| b.is_ascii_digit() || b == b'.')
    {
        return None;
    }
    let whole: u32 = whole.parse().ok()?;
    let fraction: u32 = if fraction.is_empty() {
        0
    } else {
        format!("{fraction:0<3}").parse().ok()?
    };
    whole.checked_mul(1_000)?.checked_add(fraction)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_ids_are_stable() {
        let ids: Vec<u16> = SettingKey::ALL.into_iter().map(SettingKey::id).collect();
        let want: Vec<u16> = (1..=11).chain(15..=43).chain(45..=56).collect();
        assert_eq!(ids, want);
        assert_eq!(SettingKey::from_id(11), Some(SettingKey::Resample));
        assert_eq!(SettingKey::from_id(12), None, "FEC mode is reserved");
        assert_eq!(SettingKey::from_id(14), None, "desktop source is reserved");
        assert_eq!(SettingKey::from_id(24), Some(SettingKey::BodyTracking));
        assert_eq!(SettingKey::from_id(29), Some(SettingKey::ClipsEnabled));
        assert_eq!(SettingKey::from_id(36), Some(SettingKey::ClipCodec));
        assert_eq!(
            SettingKey::from_id(37),
            Some(SettingKey::ControllerSafeguards)
        );
        assert_eq!(SettingKey::from_id(38), Some(SettingKey::BodySource));
        assert_eq!(SettingKey::from_id(39), Some(SettingKey::BodyAutoReal));
        assert_eq!(SettingKey::from_id(40), Some(SettingKey::SharpnessPercent));
        assert_eq!(SettingKey::from_id(41), Some(SettingKey::SleepScalePercent));
        assert_eq!(SettingKey::from_id(42), Some(SettingKey::SleepFpsCap));
        assert_eq!(SettingKey::from_id(43), Some(SettingKey::HandTracking));
        assert_eq!(SettingKey::from_id(44), None, "retired");
        assert_eq!(SettingKey::from_id(45), Some(SettingKey::BodyMetaFidelity));
        assert_eq!(
            SettingKey::from_id(46),
            Some(SettingKey::BodyMetaSupervisor)
        );
        assert_eq!(SettingKey::from_id(47), Some(SettingKey::BodyMetaLegLock));
        assert_eq!(SettingKey::from_id(48), Some(SettingKey::FoveationPercent));
        assert_eq!(SettingKey::from_id(49), Some(SettingKey::BodyProfile));
        assert_eq!(SettingKey::from_id(50), Some(SettingKey::BodyFloorStanding));
        assert_eq!(SettingKey::from_id(51), Some(SettingKey::BodyFloorSeated));
        assert_eq!(SettingKey::from_id(52), Some(SettingKey::SswReflex2));
        assert_eq!(SettingKey::from_id(53), Some(SettingKey::PhaseSync));
        assert_eq!(SettingKey::from_id(54), Some(SettingKey::SswReflex2Hands));
        assert_eq!(SettingKey::from_id(55), Some(SettingKey::TenBitColor));
        assert_eq!(
            SettingKey::from_id(56),
            Some(SettingKey::SpaceDragSpeedPercent)
        );
        assert_eq!(SettingKey::from_id(57), None);
        assert_eq!(SettingKey::from_id(15), Some(SettingKey::SswMode));
        assert_eq!(SettingKey::from_id(18), Some(SettingKey::AudioEnabled));
        assert_eq!(SettingKey::from_id(21), Some(SettingKey::MicGainPercent));
        assert_eq!(SettingKey::from_id(22), Some(SettingKey::DesktopResolution));
        assert_eq!(
            SettingKey::from_id(23),
            Some(SettingKey::DesktopBitrateKbps)
        );
        assert_eq!(SettingKey::from_id(24), Some(SettingKey::BodyTracking));
        assert_eq!(SettingKey::from_id(28), Some(SettingKey::BodySitMode));
        assert_eq!(SettingKey::from_id(0), None);
    }

    #[test]
    fn body_settings_map_to_the_estimator_config() {
        let mut settings = ServerSettings::default();
        assert_eq!(settings.body_config(), None, "off by default");
        settings.store(SettingChange::new(
            SettingKey::BodyTracking,
            SettingValue::Choice(2),
        ));
        let config = settings.body_config().unwrap();
        assert_eq!(config.trackers, snail_body::TrackerSet::Six);
        assert_eq!(config.user_height_m, None);
        assert_eq!(config, snail_body::BodyConfig::default());
        settings.store(SettingChange::new(
            SettingKey::BodyHeightCm,
            SettingValue::U32(172),
        ));
        settings.store(SettingChange::new(
            SettingKey::BodySitMode,
            SettingValue::Choice(1),
        ));
        let config = settings.body_config().unwrap();
        assert_eq!(config.user_height_m, Some(1.72));
        assert_eq!(config.sit_mode, snail_body::SitMode::ForceSitting);
        assert!(config.validate().is_ok());
    }

    #[test]
    fn each_body_profile_keeps_its_own_floor() {
        let mut settings = ServerSettings {
            body_source: crate::body_source::BodySource::Estimated,
            ..ServerSettings::default()
        };
        let set = |settings: &mut ServerSettings, key, value| {
            let change = SettingChange::new(key, value);
            assert_eq!(settings.check(change), Ok(()));
            settings.store(change);
        };
        set(
            &mut settings,
            SettingKey::BodyFloorStanding,
            SettingValue::U32(480),
        );
        set(
            &mut settings,
            SettingKey::BodyFloorSeated,
            SettingValue::U32(1_300),
        );
        let config = settings.body_config().unwrap();
        assert!(!config.seated && config.floor_y == -0.02);
        set(
            &mut settings,
            SettingKey::BodyProfile,
            SettingValue::Choice(1),
        );
        let config = settings.body_config().unwrap();
        assert!(config.seated && config.floor_y == 0.8);
        assert!(config.validate().is_ok());
        assert_eq!(settings.display(SettingKey::BodyFloorSeated), "80.0cm");
        let too_high = SettingChange::new(SettingKey::BodyFloorSeated, SettingValue::U32(2_001));
        assert_eq!(settings.check(too_high), Err(RejectReason::OutOfRange));
    }

    #[test]
    fn body_height_accepts_zero_or_the_human_range() {
        let settings = ServerSettings::default();
        let check = |cm| {
            settings.check(SettingChange::new(
                SettingKey::BodyHeightCm,
                SettingValue::U32(cm),
            ))
        };
        assert_eq!(check(0), Ok(()));
        assert_eq!(check(120), Ok(()));
        assert_eq!(check(220), Ok(()));
        assert_eq!(check(1), Err(RejectReason::OutOfRange));
        assert_eq!(check(119), Err(RejectReason::OutOfRange));
        assert_eq!(check(221), Err(RejectReason::OutOfRange));
    }

    #[test]
    fn names_round_trip_and_are_unique() {
        for key in SettingKey::ALL {
            assert_eq!(SettingKey::from_name(key.name()), Some(key));
        }
        assert_eq!(SettingKey::from_name("fec"), None);
    }

    #[test]
    fn snapshot_lists_every_key_with_its_range() {
        let settings = ServerSettings::default();
        let snapshot = settings.snapshot(7);
        assert_eq!(snapshot.revision, 7);
        assert_eq!(snapshot.entries.len(), SettingKey::ALL.len());
        let scale = snapshot.get(SettingKey::RenderScalePercent).unwrap();
        assert_eq!(
            scale.range,
            SettingRange::U32 {
                min: 20,
                max: 150,
                step: 5
            }
        );
        assert_eq!(scale.apply, ApplyClass::Live);
        assert_eq!(
            snapshot.get(SettingKey::EyeWidth).unwrap().apply,
            ApplyClass::RestartsStream
        );
        assert_eq!(
            snapshot.get(SettingKey::Codec).unwrap().apply,
            ApplyClass::RestartsStream
        );
        assert_eq!(
            snapshot.get(SettingKey::Resample).unwrap().value,
            SettingValue::Choice(0)
        );
        assert_eq!(
            snapshot.get(SettingKey::AutoDrs).unwrap().value,
            SettingValue::Bool(false)
        );
    }

    #[test]
    fn check_rejects_wrong_kind_and_out_of_range() {
        let settings = ServerSettings::default();
        let check = |key, value| settings.check(SettingChange::new(key, value));
        assert_eq!(check(SettingKey::Abr, SettingValue::Bool(false)), Ok(()));
        assert_eq!(
            check(SettingKey::Abr, SettingValue::U32(1)),
            Err(RejectReason::WrongKind)
        );
        assert_eq!(
            check(SettingKey::BitrateKbps, SettingValue::U32(500_001)),
            Err(RejectReason::OutOfRange)
        );
        assert_eq!(
            check(SettingKey::RenderScalePercent, SettingValue::U32(120)),
            Ok(()),
            "the manual scale is independent of the DRS bounds"
        );
        for percent in [20, 150] {
            assert_eq!(
                check(SettingKey::RenderScalePercent, SettingValue::U32(percent)),
                Ok(())
            );
        }
        for percent in [19, 151] {
            assert_eq!(
                check(SettingKey::RenderScalePercent, SettingValue::U32(percent)),
                Err(RejectReason::OutOfRange)
            );
        }
        assert_eq!(CodecPreference::parse("av1"), Some(CodecPreference::Av1));
        assert_eq!(CodecPreference::Av1.name(), "av1");
        assert_eq!(check(SettingKey::Codec, SettingValue::Choice(3)), Ok(()));
        assert_eq!(
            check(SettingKey::Codec, SettingValue::Choice(4)),
            Err(RejectReason::OutOfRange)
        );
        assert_eq!(parse_resample("sgsr"), Some(ResampleQuality::Sgsr));
        assert_eq!(parse_resample("hsaa"), Some(ResampleQuality::Hsaa));
        assert_eq!(resample_name(ResampleQuality::Hsaa), "hsaa");
        assert_eq!(check(SettingKey::Resample, SettingValue::Choice(4)), Ok(()));
        assert_eq!(
            check(SettingKey::Resample, SettingValue::Choice(5)),
            Err(RejectReason::OutOfRange)
        );
    }

    #[test]
    fn store_updates_typed_fields() {
        let mut settings = ServerSettings::default();
        settings.store(SettingChange::new(
            SettingKey::Codec,
            SettingValue::Choice(2),
        ));
        settings.store(SettingChange::new(
            SettingKey::Resample,
            SettingValue::Choice(2),
        ));
        settings.store(SettingChange::new(
            SettingKey::DrsMaxPercent,
            SettingValue::U32(120),
        ));
        assert_eq!(settings.codec, CodecPreference::Hevc);
        assert_eq!(settings.resample, ResampleQuality::Lanczos2Cas, "retired");
        settings.store(SettingChange::new(
            SettingKey::Resample,
            SettingValue::Choice(4),
        ));
        assert_eq!(settings.resample, ResampleQuality::Hsaa);
        assert_eq!(settings.drs_max_mille(), 1_200);
    }

    #[test]
    fn mbps_parsing_and_formatting() {
        assert_eq!(parse_mbps("50"), Some(50_000));
        assert_eq!(parse_mbps("37.5"), Some(37_500));
        assert_eq!(parse_mbps("12.345"), Some(12_345));
        assert_eq!(parse_mbps("1.2345"), None);
        assert_eq!(parse_mbps("-3"), None);
        assert_eq!(parse_mbps(".5"), None);
        assert_eq!(parse_mbps("1.2.3"), None);
        assert_eq!(format_mbps(50_000), "50");
        assert_eq!(format_mbps(37_500), "37.5");
        assert_eq!(format_mbps(12_345), "12.345");
    }

    #[test]
    fn default_bitrate_matches_previous_table() {
        assert_eq!(default_bitrate_kbps_for_eye(640, 360), 8_000);
        assert_eq!(default_bitrate_kbps_for_eye(1_600, 1_792), 70_000);
        assert_eq!(default_bitrate_kbps_for_eye(1_832, 1_920), 80_000);
    }

    #[test]
    fn release_defaults_disable_ssw_reflex2_and_hand_tracking() {
        let defaults = ServerSettings::default();
        assert_eq!(defaults.ssw_mode, SswMode::Off);
        assert!(!defaults.ssw_reflex2);
        assert!(!defaults.hand_tracking);
        assert_eq!(defaults.resample, ResampleQuality::Lanczos2Cas);
        assert!(!defaults.phase_sync);
    }
}
