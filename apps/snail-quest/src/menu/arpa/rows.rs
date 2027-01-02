//! The themes of the «Arpa» column, their pages and their rows: what each
//! setting shows and what a press or a drag on it does. Pure: no drawing and
//! no geometry, so every setting is tested without a canvas.
//!
//! A row never disappears because its PC is away or too old: it stays where
//! the hand knows it, unusable, and the foot says why.

use snail_protocol::{
    BodyPart, BodyRequest, ClipCodec, ProportionSource, SettingApply, SettingEntry, SettingId,
    SettingRange, SettingValue, SlimeLink, SlimeReset, TrackerEntry, TrackerHealth,
    TrackingRequest, BODY_FLOOR_ZERO_MM, CLIP_SECONDS_DEFAULT_INDEX, CLIP_SECONDS_OPTIONS,
    DESKTOP_BITRATE_DEFAULT_KBPS,
};
use snail_sleep::{AlarmTrigger, FpsCap, SleepPhase};
use snail_ui::{Icon, Language, TextId};

use super::super::model::{
    resample_choice, ConnectRequest, MenuModel, RemoteAvailability, ScreenActions, PRESETS,
    RESAMPLE_VALUES,
};
use super::super::screen::{describe, established, MenuStatus, Message, Tone};
use super::super::streamers_face::estimated_ram_mb;
use super::super::tracking_face::{part_text, place_text, RESET_DELAYS};
use super::{games, languages, ArpaState, BAD_LATENCY_MS, BAD_ROUND_TRIP_MS, REFRESH_SLACK};
use crate::pairing::PairingCommand;
use crate::settings::{Brightness, MenuHold, PassthroughSettings, RoomMode, WireframeColor};
use crate::sleep::SleepSettings;

/// Rows of a page.
pub(crate) const ROWS: usize = 5;
/// Smallest change a proportion takes, in millimetres.
const PART_STEP_MM: i32 = 5;
/// How far from its starting value a proportion can be dragged.
const PART_SPAN_MM: i32 = 200;

/// A bubble of the column. They never change places.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Section {
    Pc,
    Image,
    Desktop,
    Audio,
    Tracking,
    Settings,
}

impl Section {
    pub(crate) const ALL: [Self; 6] = [
        Self::Pc,
        Self::Image,
        Self::Desktop,
        Self::Audio,
        Self::Tracking,
        Self::Settings,
    ];

    pub(crate) const fn index(self) -> usize {
        self as usize
    }

    pub(crate) const fn icon(self) -> Icon {
        match self {
            Self::Pc => Icon::Pc,
            Self::Image => Icon::Image,
            Self::Desktop => Icon::Desktop,
            Self::Audio => Icon::Audio,
            Self::Tracking => Icon::Body,
            Self::Settings => Icon::Settings,
        }
    }

    pub(crate) const fn name(self) -> TextId {
        match self {
            Self::Pc => TextId::ArpaTabConnection,
            Self::Image => TextId::DropImage,
            Self::Desktop => TextId::TabDesktop,
            Self::Audio => TextId::TabAudio,
            Self::Tracking => TextId::ArpaTabBody,
            Self::Settings => TextId::ArpaTabSystem,
        }
    }
}

/// One setting, figure or action.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RowId {
    // PC
    /// Index into the PCs found on the network.
    Server(u8),
    Searching,
    MorePcs,
    Session,
    AutoConnect,
    ManualIp,
    UsbCable,
    Pairing,
    // Image
    Quality,
    Bitrate,
    AdaptiveBitrate,
    Codec,
    TenBit,
    RenderScale,
    AutoDrs,
    Resample,
    Foveation,
    Sharpness,
    Brightness,
    Refresh,
    Optics,
    PassthroughMode,
    PassthroughMix,
    WindowWidth,
    WindowDistance,
    WindowHeight,
    WireframeShow,
    WireframeEdge,
    WireframeSquares,
    WireframeColor,
    WireframeBg,
    WireframeLowLight,
    CompositorFilter,
    ColorSpace,
    SinglePass,
    // Desktop
    InVr,
    ScreenSize,
    ScreenDistance,
    ScreenCurved,
    Recenter,
    Monitor,
    DesktopResolution,
    DesktopBitrate,
    Keyboard,
    // Audio
    Audio,
    Volume,
    Microphone,
    MicGain,
    // Pulse
    Latency,
    Frames,
    RoundTrip,
    Late,
    Received,
    // Tracking
    Source,
    AutoReal,
    TrackerSet,
    /// Standing or seated, each with its own floor.
    Profile,
    Trackers,
    MetaSupervisor,
    LegLock,
    MetaReset,
    PauseTracking,
    Calibrate,
    Floor,
    Feet,
    Smoothing,
    StepLength,
    SlimeReset(u8),
    ResetDelay,
    Height,
    Part(BodyPart),
    ResetMeasures,
    /// The way into the measures of each part of the body.
    BodyParts,
    // Streamers
    Clips,
    ClipLength,
    SaveClip,
    ClipVoice,
    ClipBuffer,
    ClipQuality,
    ClipCodec,
    Mirror,
    MirrorSize,
    MirrorView,
    // Settings
    MenuHold,
    Language,
    Safeguards,
    SpaceDrag,
    SleepMode,
    ZenMode,
    Alarm,
    SleepBrightness,
    SleepFps,
    SleepScale,
    WatchMode,
    WatchHand,
    Clock,
    WatchLayout,
    GlassBlur,
    Haptics,
    Dwell,
    DwellDelay,
    ReduceMotion,
    WorkspaceDock,
    WorkspaceDockDwell,
    GamesOnConnect,
    GamepadMode,
    ControllerTour,
    Version,
}

/// A page of a theme.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Page {
    pub name: TextId,
    pub rows: Vec<RowId>,
    /// The page is inside another one: its own name, next to the way back.
    pub back: Option<TextId>,
}

/// What the right half of a row is.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Control {
    /// How much: `stop` of `0..=last`.
    Range {
        stop: u32,
        last: u32,
        /// The factory value.
        usual: Option<u32>,
        /// Stops that `−` and `+` move.
        nudge: u32,
        /// Stops from zero to the first one: `−` and `+` land on multiples of
        /// `nudge` counted from zero, not from the minimum.
        phase: u32,
        value: String,
        unit: &'static str,
    },
    /// Which one. `allowed` has a bit per option that can be chosen.
    Options {
        names: Vec<String>,
        selected: Option<usize>,
        allowed: u16,
    },
    Toggle {
        on: bool,
    },
    /// Inline slider paired with a toggle switch on the same row (e.g. Space Drag speed + enable).
    ToggleRange {
        on: bool,
        range_enabled: bool,
        stop: u32,
        last: u32,
        usual: Option<u32>,
        nudge: u32,
        phase: u32,
        value: String,
        unit: &'static str,
    },
    /// Do it. `progress` fills the button while it works; `done` keeps it
    /// full (the PC in use).
    Action {
        label: String,
        progress: Option<f32>,
        done: bool,
    },
    /// How it goes, over the last 45 s.
    Read {
        value: String,
        unit: &'static str,
        bad: bool,
        samples: Vec<Option<f32>>,
        limit: Option<f32>,
        /// A good value stays under the limit.
        below: bool,
    },
    /// A fact, without a control.
    Fact {
        value: String,
        warn: bool,
    },
}

/// A row as shown.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct RowView {
    pub id: RowId,
    pub name: String,
    pub sub: String,
    /// The line under the name says something is wrong.
    pub sub_warn: bool,
    pub help: String,
    pub enabled: bool,
    pub control: Control,
    /// Its options are cards with a picture and a second line, not pills.
    pub cards: Vec<(Icon, String)>,
    /// Before its name.
    pub icon: Option<Icon>,
}

/// What the user did on a row.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Edit {
    Stop(u32),
    Choice(usize),
    Flip,
    Press,
}

/// How to put back the last change.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Back {
    Edit(Edit),
    /// Several settings of the PC at once (the quality preset).
    Entries(Vec<SettingEntry>),
}

/// Ends of the window setting `row`.
fn window_limits(row: RowId) -> (i16, i16) {
    use PassthroughSettings as P;
    match row {
        RowId::WindowWidth => (P::MIN_WIDTH_CM.into(), P::MAX_WIDTH_CM.into()),
        RowId::WindowDistance => (P::MIN_DISTANCE_CM.into(), P::MAX_DISTANCE_CM.into()),
        _ => (P::MIN_HEIGHT_DEG.into(), P::MAX_HEIGHT_DEG.into()),
    }
}

/// The slider of the window setting `row`, now at `value`.
fn window_range(row: RowId, value: i16, unit: &'static str) -> Control {
    let (min, max) = window_limits(row);
    let stop = |value: i16| {
        u32::try_from((value - min) / i16::from(PassthroughSettings::WINDOW_STEP)).unwrap_or(0)
    };
    let usual = PassthroughSettings::default();
    let usual = match row {
        RowId::WindowWidth => i16::from(usual.window_width_cm),
        RowId::WindowDistance => i16::from(usual.window_distance_cm),
        _ => i16::from(usual.window_height_deg),
    };
    Control::Range {
        stop: stop(value),
        last: stop(max),
        usual: Some(stop(usual)),
        nudge: 1,
        phase: 0,
        value: value.to_string(),
        unit,
    }
}

// -------------------------------------------------------------------- Pages

/// The source the PC gives the game: 0 off, 1 estimated, 2 SlimeVR, 3 Standable,
/// 4 the headset (Meta or PICO).
fn body_source(model: &MenuModel) -> u8 {
    model.remote.choice(SettingId::BODY_SOURCE).unwrap_or(0)
}

/// Rows of the page of the PCs: its games take the place of one.
fn pc_rows(model: &MenuModel) -> usize {
    if games::offered(model) {
        games::ROWS_ABOVE
    } else {
        ROWS
    }
}

/// Pages and rows of `section`.
pub(crate) fn pages(model: &MenuModel, state: &ArpaState, section: Section) -> Vec<Page> {
    use RowId as R;
    let page = |name, rows: &[RowId]| Page {
        name,
        rows: rows.to_vec(),
        back: None,
    };
    match section {
        Section::Pc => {
            let found = model.connect.servers.len();
            let mut rows = Vec::new();
            let room = pc_rows(model);
            if found == 0 {
                rows.push(R::Searching);
            } else if found <= room {
                rows.extend((0..found).map(|index| R::Server(index as u8)));
            } else {
                let each = room - 1;
                let from = (state.first_server / each * each).min(found - 1);
                rows.extend((from..found.min(from + each)).map(|i| R::Server(i as u8)));
                rows.push(R::MorePcs);
            }
            vec![
                Page {
                    name: TextId::ArpaPagePcs,
                    rows,
                    back: None,
                },
                page(
                    TextId::ArpaPageLink,
                    &[
                        R::Session,
                        R::AutoConnect,
                        R::UsbCable,
                        R::ManualIp,
                        R::Pairing,
                    ],
                ),
                page(
                    TextId::DropPulse,
                    &[R::Latency, R::Frames, R::RoundTrip, R::Late, R::Received],
                ),
            ]
        }
        Section::Image => {
            let mut image_pages = vec![
                page(
                    TextId::ArpaPageGeneral,
                    match model.passthrough.mode {
                        RoomMode::Mix => &[
                            R::Quality,
                            R::Brightness,
                            R::Refresh,
                            R::PassthroughMode,
                            R::PassthroughMix,
                        ],
                        RoomMode::Window => {
                            &[R::Quality, R::Brightness, R::Refresh, R::PassthroughMode]
                        }
                        RoomMode::Wireframe => &[
                            R::Quality,
                            R::Brightness,
                            R::Refresh,
                            R::PassthroughMode,
                            R::WireframeEdge,
                        ],
                    },
                ),
                page(
                    TextId::ArpaPageVideo,
                    &[
                        R::Bitrate,
                        R::AdaptiveBitrate,
                        R::Codec,
                        R::RenderScale,
                        R::AutoDrs,
                    ],
                ),
                page(
                    TextId::ArpaPageScale,
                    &[R::Resample, R::Sharpness, R::Foveation, R::Optics],
                ),
                page(
                    TextId::ArpaPageAdvanced,
                    &[R::TenBit, R::ColorSpace, R::CompositorFilter, R::SinglePass],
                ),
            ];
            if model.passthrough.mode == RoomMode::Window {
                image_pages.push(page(
                    TextId::ArpaPagePassthrough,
                    &[
                        R::PassthroughMode,
                        R::WindowWidth,
                        R::WindowDistance,
                        R::WindowHeight,
                    ],
                ));
            } else if model.passthrough.mode == RoomMode::Wireframe {
                image_pages.push(page(
                    TextId::ArpaPagePassthrough,
                    if model.room_depth {
                        &[
                            R::WireframeShow,
                            R::WireframeEdge,
                            R::WireframeSquares,
                            R::WireframeColor,
                            R::WireframeBg,
                        ]
                    } else {
                        // The edges the cameras see: no squares to draw.
                        &[
                            R::WireframeEdge,
                            R::WireframeColor,
                            R::WireframeBg,
                            R::WireframeLowLight,
                        ]
                    },
                ));
            }
            image_pages
        }
        Section::Desktop => vec![
            page(
                TextId::ArpaPageScreen,
                &[
                    R::InVr,
                    R::ScreenSize,
                    R::ScreenDistance,
                    R::ScreenCurved,
                    R::Recenter,
                ],
            ),
            page(
                TextId::ArpaPageVideo,
                &[
                    R::Monitor,
                    R::DesktopResolution,
                    R::DesktopBitrate,
                    R::WorkspaceDock,
                    R::WorkspaceDockDwell,
                ],
            ),
            page(
                TextId::ArpaPageKeyboard,
                &[R::Keyboard, R::Dwell, R::DwellDelay, R::GamepadMode],
            ),
        ],
        Section::Audio => vec![page(
            TextId::TabAudio,
            &[R::Audio, R::Volume, R::Microphone, R::MicGain],
        )],
        Section::Tracking => {
            let mut pages = tracking_pages(body_source(model), state.part);
            if model.pico_body && body_source(model) == 4 {
                // PICO measures the user in its own calibration.
                for page in &mut pages {
                    page.rows.retain(|row| *row != RowId::Height);
                }
            }
            pages
        }
        Section::Settings => vec![
            page(
                TextId::ArpaPageInterface,
                &[
                    R::GlassBlur,
                    R::MenuHold,
                    R::Haptics,
                    R::ReduceMotion,
                    R::Language,
                ],
            ),
            page(
                TextId::ArpaPageWatch,
                &[R::WatchMode, R::WatchHand, R::Clock, R::WatchLayout],
            ),
            page(
                TextId::ArpaPageSleep,
                &[
                    R::SleepMode,
                    R::Alarm,
                    R::SleepBrightness,
                    R::SleepFps,
                    R::SleepScale,
                ],
            ),
            page(
                TextId::ArpaPageClips,
                &[
                    R::Clips,
                    R::ClipLength,
                    R::SaveClip,
                    R::ClipVoice,
                    R::ClipBuffer,
                ],
            ),
            page(
                TextId::ArpaPageObs,
                &[
                    R::Mirror,
                    R::MirrorSize,
                    R::MirrorView,
                    R::ClipQuality,
                    R::ClipCodec,
                ],
            ),
            page(
                TextId::ArpaPageControllers,
                &[R::ControllerTour, R::SpaceDrag, R::Safeguards],
            ),
            page(
                TextId::ArpaPageHeadset,
                &[R::GamesOnConnect, R::ZenMode, R::Version],
            ),
        ],
    }
}

/// The parts of the estimated body: their icon, their name and what is inside.
const BODY_PARTS: [(Icon, TextId, TextId); 3] = [
    (
        Icon::Torso,
        TextId::TrackingGroupTorso,
        TextId::ArpaPartTorsoSub,
    ),
    (
        Icon::Leg,
        TextId::TrackingGroupLegs,
        TextId::ArpaPartLegsSub,
    ),
    (
        Icon::Arm,
        TextId::TrackingGroupArms,
        TextId::ArpaPartArmsSub,
    ),
];

/// The three parts of the body, or the measures of the one that is open.
fn body_page(part: Option<u8>) -> Page {
    use BodyPart as P;
    use RowId as R;
    let part = part.map(usize::from).filter(|p| *p < BODY_PARTS.len());
    Page {
        name: TextId::ArpaPageBody,
        rows: match part {
            None => vec![R::BodyParts],
            Some(0) => vec![
                R::Height,
                R::Part(P::Neck),
                R::Part(P::Spine),
                R::Part(P::ChestAlongSpine),
                R::ResetMeasures,
            ],
            Some(1) => vec![
                R::Part(P::HipsWidth),
                R::Part(P::UpperLeg),
                R::Part(P::LowerLeg),
                R::Part(P::AnkleHeight),
                R::Part(P::FootLength),
            ],
            Some(_) => vec![
                R::Part(P::ShouldersWidth),
                R::Part(P::ShoulderDrop),
                R::Part(P::UpperArm),
                R::Part(P::LowerArm),
            ],
        },
        back: part.map(|part| BODY_PARTS[part].1),
    }
}

fn tracking_pages(source: u8, part: Option<u8>) -> Vec<Page> {
    use BodyPart as P;
    use RowId as R;
    let parts = |name, parts: &[BodyPart], rest: &[RowId]| Page {
        name,
        rows: parts
            .iter()
            .map(|part| R::Part(*part))
            .chain(rest.iter().copied())
            .collect(),
        back: None,
    };
    let page = |name, rows: &[RowId]| Page {
        name,
        rows: rows.to_vec(),
        back: None,
    };
    match source {
        1 => vec![
            page(
                TextId::ArpaPageSource,
                &[R::Source, R::TrackerSet, R::Profile, R::Floor],
            ),
            page(
                TextId::ArpaPageCalibrate,
                &[R::Calibrate, R::Feet, R::Smoothing, R::StepLength],
            ),
            body_page(part),
        ],
        2 => vec![
            page(
                TextId::ArpaPageSource,
                &[R::Source, R::AutoReal, R::Trackers, R::PauseTracking],
            ),
            page(
                TextId::ArpaPageResets,
                &[
                    R::SlimeReset(0),
                    R::SlimeReset(1),
                    R::SlimeReset(2),
                    R::ResetDelay,
                ],
            ),
            parts(
                TextId::TrackingGroupTorso,
                &[P::Head, P::Neck, P::UpperChest, P::Chest, P::Waist],
                &[],
            ),
            parts(
                TextId::TrackingGroupLegs,
                &[
                    P::Hip,
                    P::HipsWidth,
                    P::UpperLeg,
                    P::LowerLeg,
                    P::FootLength,
                ],
                &[],
            ),
            parts(
                TextId::TrackingGroupArms,
                &[
                    P::ShouldersWidth,
                    P::ShouldersDistance,
                    P::UpperArm,
                    P::LowerArm,
                    P::ElbowOffset,
                ],
                &[],
            ),
            parts(
                TextId::ArpaPageOffsets,
                &[
                    P::ChestOffset,
                    P::HipOffset,
                    P::SkeletonOffset,
                    P::FootShift,
                ],
                &[],
            ),
            parts(
                TextId::ArpaPageHands,
                &[P::HandY, P::HandZ],
                &[R::ResetMeasures],
            ),
        ],
        3 => vec![page(TextId::ArpaPageSource, &[R::Source])],
        4 => vec![
            page(
                TextId::ArpaPageSource,
                &[R::Source, R::AutoReal, R::TrackerSet, R::Trackers],
            ),
            page(
                TextId::ArpaPageStability,
                &[R::LegLock, R::MetaSupervisor, R::Height, R::MetaReset],
            ),
        ],
        _ => vec![page(TextId::ArpaPageSource, &[R::Source, R::AutoReal])],
    }
}

// -------------------------------------------------------------------- Views

/// An integer setting of the PC as stops.
#[derive(Clone, Copy)]
struct Amount {
    id: SettingId,
    /// Range shown while the PC has not said its own.
    fallback: (u32, u32, u32),
    /// Shown value = setting / `divisor`.
    divisor: u32,
    unit: &'static str,
    usual: Option<u32>,
    /// What `−` and `+` change, in the setting's units.
    nudge: u32,
}

const BITRATE: Amount = Amount {
    id: SettingId::BITRATE_KBPS,
    fallback: (10_000, 500_000, 1_000),
    divisor: 1_000,
    unit: "Mbps",
    usual: None,
    nudge: 5_000,
};

const fn percent(id: SettingId, max: u32, usual: u32) -> Amount {
    Amount {
        id,
        fallback: (0, max, 5),
        divisor: 1,
        unit: "%",
        usual: Some(usual),
        nudge: 5,
    }
}

fn amount_of(row: RowId) -> Option<Amount> {
    Some(match row {
        RowId::Bitrate => BITRATE,
        RowId::RenderScale => Amount {
            fallback: (20, 150, 5),
            ..percent(SettingId::RENDER_SCALE_PERCENT, 150, 100)
        },
        RowId::Sharpness => percent(SettingId::SHARPNESS_PERCENT, 100, 0),
        RowId::Foveation => percent(SettingId::FOVEATION_PERCENT, 80, 50),
        RowId::DesktopBitrate => Amount {
            id: SettingId::DESKTOP_BITRATE_KBPS,
            usual: Some(DESKTOP_BITRATE_DEFAULT_KBPS),
            fallback: (2_000, 40_000, 1_000),
            nudge: 1_000,
            ..BITRATE
        },
        RowId::Volume => percent(SettingId::AUDIO_VOLUME_PERCENT, 100, 100),
        RowId::MicGain => percent(SettingId::MIC_GAIN_PERCENT, 200, 100),
        RowId::Smoothing => percent(SettingId::BODY_SMOOTHING_PERCENT, 100, 50),
        RowId::StepLength => percent(SettingId::BODY_STEP_LENGTH_PERCENT, 150, 100),
        _ => return None,
    })
}

/// A switch of the PC.
fn flag_of(row: RowId) -> Option<SettingId> {
    Some(match row {
        RowId::AdaptiveBitrate => SettingId::ABR,
        RowId::AutoDrs => SettingId::AUTO_DRS,
        RowId::TenBit => SettingId::TEN_BIT_COLOR,
        RowId::Audio => SettingId::AUDIO_ENABLED,
        RowId::Microphone => SettingId::MIC_ENABLED,
        RowId::AutoReal => SettingId::BODY_AUTO_REAL,
        RowId::Clips => SettingId::CLIPS_ENABLED,
        RowId::ClipVoice => SettingId::CLIP_MIC,
        RowId::Mirror => SettingId::MIRROR_ENABLED,
        RowId::Safeguards => SettingId::CONTROLLER_SAFEGUARDS,
        _ => return None,
    })
}

/// A list of the PC: the setting, its names and how much to add to the index
/// to get the value.
fn list_of(row: RowId, language: Language) -> Option<(SettingId, Vec<String>, u8)> {
    let fixed = |names: &[&str]| names.iter().map(|n| (*n).to_owned()).collect::<Vec<_>>();
    let texts = |ids: &[TextId]| {
        ids.iter()
            .map(|id| id.text(language).to_owned())
            .collect::<Vec<_>>()
    };
    use TextId as T;
    Some(match row {
        RowId::Resample => (
            SettingId::RESAMPLE,
            [texts(&[T::ResampleNormal]), fixed(&["HSAA"])].concat(),
            0,
        ),
        RowId::Codec => (
            SettingId::CODEC,
            fixed(&["Auto", "H.264", "HEVC", "AV1"]),
            0,
        ),
        RowId::DesktopResolution => (
            SettingId::DESKTOP_RESOLUTION,
            [
                texts(&[T::DesktopResolutionNative]),
                fixed(&["900p", "720p", "540p"]),
            ]
            .concat(),
            0,
        ),
        RowId::Source => (
            SettingId::BODY_SOURCE,
            texts(&[
                T::TrackingOff,
                T::TrackingEstimated,
                T::TrackingSlimeVr,
                T::TrackingStandable,
                T::TrackingMeta,
            ]),
            0,
        ),
        RowId::MetaSupervisor => (
            SettingId::BODY_META_SUPERVISOR,
            texts(&[
                T::TrackingOff,
                T::MetaSupervisorStable,
                T::MetaSupervisorBalanced,
                T::MetaSupervisorFast,
            ]),
            0,
        ),
        RowId::LegLock => (
            SettingId::BODY_META_LEG_LOCK,
            texts(&[T::TrackingOff, T::LegLockLying, T::LegLockAlways]),
            0,
        ),
        RowId::TrackerSet => (SettingId::BODY_TRACKING, fixed(&["3", "6", "8"]), 1),
        RowId::Profile => (
            SettingId::BODY_PROFILE,
            texts(&[T::ArpaProfileStanding, T::ArpaProfileSeated]),
            0,
        ),
        RowId::ClipQuality => (
            SettingId::CLIP_QUALITY,
            texts(&[T::QualityNormal, T::QualityHigh, T::QualityMax]),
            0,
        ),
        RowId::ClipCodec => (SettingId::CLIP_CODEC, fixed(&["H.264", "HEVC", "AV1"]), 0),
        RowId::MirrorSize => (
            SettingId::SPECTATOR_RESOLUTION,
            fixed(&["720p", "1080p", "1440p"]),
            0,
        ),
        RowId::MirrorView => (
            SettingId::SPECTATOR_VIEW,
            [fixed(&["16:9"]), texts(&[T::ViewEye])].concat(),
            0,
        ),
        _ => return None,
    })
}

/// Why the PC's settings cannot be changed now, if they cannot.
fn remote_away(model: &MenuModel) -> Option<TextId> {
    match model.remote.availability(&model.status) {
        RemoteAvailability::Ready => None,
        RemoteAvailability::NotConnected => Some(TextId::ConnectToChangeSettings),
        RemoteAvailability::PcTooOld => Some(TextId::PcTooOldForSettings),
        RemoteAvailability::Loading => Some(TextId::LoadingSettings),
    }
}

fn watch_layouts() -> [TextId; 4] {
    [
        TextId::WatchLayoutStandard,
        TextId::WatchLayoutMusic,
        TextId::WatchLayoutRecording,
        TextId::WatchLayoutCompact,
    ]
}

/// `30 s`, `2 min`, `1.5 min`.
fn clip_length(seconds: u32) -> (String, &'static str) {
    match seconds {
        0..60 => (seconds.to_string(), "s"),
        _ if seconds.is_multiple_of(60) => ((seconds / 60).to_string(), "min"),
        _ => (format!("{:.1}", seconds as f32 / 60.0), "min"),
    }
}

/// Integer stops of a local amount in steps of `step`.
fn stops(value: f32, min: f32, max: f32, step: f32) -> (u32, u32) {
    let last = ((max - min) / step).round().max(0.0) as u32;
    let stop = ((value - min) / step).round().max(0.0) as u32;
    (stop.min(last), last)
}

fn stop_value(stop: u32, min: f32, max: f32, step: f32) -> f32 {
    // Written so that 2.3 does not become 2.3000002.
    let value = ((min + stop as f32 * step) / step).round() * step;
    ((value * 100.0).round() / 100.0).clamp(min, max)
}

/// What the PC does not know how to do while the headset sleeps.
fn pc_without_sleep(model: &MenuModel) -> bool {
    remote_away(model).is_none() && model.remote.value(SettingId::SLEEP_FPS_CAP).is_none()
}

/// `7 h 32 min`, `45 min`, `3 d 2 h`.
pub(super) fn duration_text(minutes: u32) -> String {
    let (days, hours, rest) = (minutes / 1_440, minutes / 60 % 24, minutes % 60);
    match (days, hours, rest) {
        (0, 0, rest) => format!("{rest} min"),
        (0, hours, 0) => format!("{hours} h"),
        (0, hours, rest) => format!("{hours} h {rest} min"),
        (days, 0, _) => format!("{days} d"),
        (days, hours, _) => format!("{days} d {hours} h"),
    }
}

/// A minute of the day as the watch writes it.
pub(super) fn clock_text(model: &MenuModel, minute: u16) -> String {
    let (hour, minute) = (minute / 60, minute % 60);
    if model.clock == 0 {
        return format!("{hour:02}:{minute:02}");
    }
    let half = if hour < 12 { "AM" } else { "PM" };
    format!("{}:{minute:02} {half}", (hour + 11) % 12 + 1)
}

/// Percent asleep, from and to.
const SLEEP_BRIGHTNESS: (u32, u32) = (
    *snail_sleep::BRIGHTNESS_RANGE_PERCENT.start() as u32,
    *snail_sleep::BRIGHTNESS_RANGE_PERCENT.end() as u32,
);
const SLEEP_SCALE: (u32, u32) = (
    *snail_sleep::RESOLUTION_RANGE_PERCENT.start() as u32,
    *snail_sleep::RESOLUTION_RANGE_PERCENT.end() as u32,
);
/// Lowest cap, step, and the stop after the highest one: without a cap.
const SLEEP_FPS: (u32, u32, u32) = (10, 5, 17);
/// Dwell delay: lowest ms, ms per stop, last stop (100–400 ms).
const DWELL_MS: (u32, u32, u32) = (100, 20, 15);

fn fps_stop(cap: Option<FpsCap>) -> u32 {
    let (from, step, free) = SLEEP_FPS;
    cap.map_or(free, |cap| {
        ((u32::from(cap.hz()).saturating_sub(from)) / step).min(free - 1)
    })
}

const HEIGHT_FROM_CM: u32 = 120;
const HEIGHT_TO_CM: u32 = 220;

/// Proportions of the active source, with the step already sent.
fn proportion(model: &MenuModel, state: &ArpaState, part: BodyPart) -> Option<(i32, bool)> {
    let tracking = &model.remote.settings.tracking;
    let (source, known) = if body_source(model) == 2 {
        (ProportionSource::SlimeVr, &tracking.slimevr)
    } else {
        (ProportionSource::Estimated, &tracking.estimated)
    };
    if let Some((from, sent, mm)) = state.sent_part {
        if from == source && sent == part {
            return Some((i32::from(mm), false));
        }
    }
    let entry = known.as_ref()?.get(part)?;
    Some((i32::from(entry.mm), entry.derived))
}

/// Stops of a proportion: its value sits in the middle the first time it is
/// seen, and stays where the hand takes it.
fn part_range(state: &ArpaState, part: BodyPart, mm: i32) -> (i32, u32) {
    let middle = state
        .part_middle
        .iter()
        .find(|(other, _)| *other == part)
        .map_or(mm, |(_, middle)| *middle);
    let mut low = middle - PART_SPAN_MM;
    if !part.signed() {
        low = low.max(0);
    }
    (low, ((middle + PART_SPAN_MM - low) / PART_STEP_MM) as u32)
}

impl RowId {
    /// Rows of the page it takes.
    pub(crate) const fn slots(self) -> usize {
        match self {
            Self::Profile => 2,
            Self::BodyParts => ROWS,
            _ => 1,
        }
    }

    /// The row as `model` is now.
    pub(crate) fn view(self, model: &MenuModel, state: &ArpaState, language: Language) -> RowView {
        use TextId as T;
        let tr = |id: TextId| id.text(language).to_owned();
        let remote = &model.remote;
        let mut view = RowView {
            id: self,
            name: String::new(),
            sub: String::new(),
            sub_warn: false,
            help: String::new(),
            enabled: true,
            control: Control::Toggle { on: false },
            cards: Vec::new(),
            icon: None,
        };
        let name = |name, sub, help| (tr(name), tr(sub), tr(help));

        // The selector, when the PC's settings say it all.
        let mut missing = false;
        if let Some(amount) = amount_of(self) {
            let value = remote.u32(amount.id);
            let (min, max, step) = remote.u32_range(amount.id).unwrap_or(amount.fallback);
            let step = step.max(1);
            let last = max.saturating_sub(min) / step;
            let to_stop = |value: u32| (value.saturating_sub(min) / step).min(last);
            missing = value.is_none();
            view.control = Control::Range {
                stop: value.map_or(0, to_stop),
                last: last.max(1),
                usual: amount
                    .usual
                    .filter(|usual| (min..=max).contains(usual))
                    .map(to_stop),
                nudge: (amount.nudge / step).max(1),
                phase: min / step,
                value: value.map_or_else(
                    || "-".to_owned(),
                    |value| (value as f32 / amount.divisor as f32).round().to_string(),
                ),
                unit: if missing { "" } else { amount.unit },
            };
        } else if let Some(id) = flag_of(self) {
            let value = remote.bool(id);
            missing = value.is_none();
            view.control = Control::Toggle {
                on: value.unwrap_or(false),
            };
        } else if let Some((id, mut names, first)) = list_of(self, language) {
            let value = remote.choice(id);
            missing = value.is_none();
            let options = match remote.descriptor(id).map(|d| d.range) {
                Some(SettingRange::Enum { options }) => options.saturating_sub(first),
                _ => names.len() as u8,
            };
            let mut allowed = (1_u16 << u16::from(options).min(15)) - 1;
            // A PC without the Meta source offers one option less.
            if self == Self::Source && model.pico_body {
                names[4] = tr(T::TrackingPico);
            }
            if matches!(self, Self::Codec | Self::Source) {
                names.truncate(usize::from(options).min(names.len()));
            }
            if self == Self::Codec && !model.av1_decode_supported {
                allowed &= !(1 << 3);
            }
            if self == Self::ClipCodec {
                let codecs = remote
                    .settings
                    .streamers
                    .status
                    .map_or(ClipCodec::H264.bit(), |status| status.codecs);
                allowed &= u16::from(codecs);
            }
            if self == Self::Resample {
                // An older PC may not have HSAA.
                allowed = 1 | u16::from(options > RESAMPLE_VALUES[1]) << 1;
            }
            view.control = Control::Options {
                selected: match self {
                    Self::Resample => value.map(resample_choice),
                    _ => value
                        .and_then(|value| value.checked_sub(first))
                        .map(usize::from),
                },
                names,
                allowed,
            };
        }
        let from_pc = amount_of(self).is_some()
            || flag_of(self).is_some()
            || list_of(self, language).is_some();

        (view.name, view.sub, view.help) = match self {
            Self::Server(index) => {
                server_row(&mut view, model, usize::from(index), language);
                return view;
            }
            Self::Searching => {
                view.control = Control::Fact {
                    value: String::new(),
                    warn: false,
                };
                name(T::StateSearching, T::ArpaSearchingSub, T::NoPcsFound)
            }
            Self::MorePcs => {
                view.control = action(tr(T::ArpaMorePcs));
                let mut texts = name(T::OtherPcs, T::ArpaSearchingSub, T::ArpaMorePcsHelp);
                texts.1 = format!(
                    "{} {}",
                    model.connect.servers.len(),
                    tr(T::ArpaPcUnitPlural)
                );
                texts
            }
            Self::Session => {
                session_row(&mut view, model, language);
                return view;
            }
            Self::AutoConnect => {
                view.control = Control::Toggle {
                    on: model.connect.autoconnect,
                };
                name(
                    T::AutoConnect,
                    T::ArpaAutoConnectSub,
                    T::ArpaAutoConnectHelp,
                )
            }
            Self::ManualIp => {
                view.control = action(tr(T::ArpaOpenPad));
                name(T::ManualIp, T::ArpaManualIpSub, T::ArpaManualIpHelp)
            }
            Self::UsbCable => {
                view.control = action(tr(T::Connect));
                view.enabled = model
                    .connect
                    .target
                    .is_none_or(|target| !target.control.ip().is_loopback());
                name(T::UsbCable, T::ArpaUsbSub, T::ArpaUsbHelp)
            }
            Self::Pairing => {
                let wanted = model.pairing.view.phase.needs_attention();
                let stored = model.pairing.view.stored;
                view.enabled = wanted || stored;
                view.sub_warn = wanted;
                view.control = action(tr(if wanted {
                    T::Pair
                } else if model.pairing.confirm_forget {
                    T::ForgetConfirm
                } else {
                    T::ArpaForgetLabel
                }));
                let (sub, help) = match (wanted, stored) {
                    (true, _) => (T::StateNotPaired, T::ArpaPairHelp),
                    (false, true) => (T::PairedWithPc, T::ArpaForgetHelp),
                    (false, false) => (T::StateNotPaired, T::ArpaNoPcHelp),
                };
                name(T::ArpaPairing, sub, help)
            }
            Self::Quality => {
                let custom = PRESETS.len();
                missing = remote.u32(SettingId::EYE_WIDTH).is_none();
                let selected = (!missing).then(|| remote.preset().unwrap_or(custom));
                view.control = Control::Options {
                    names: PRESETS
                        .iter()
                        .map(|preset| tr(preset.name))
                        .chain([tr(T::ArpaCustom)])
                        .collect(),
                    selected,
                    // «Own» is what results of touching the others.
                    allowed: 0b1111,
                };
                let mut texts = name(T::QualityPreset, T::ResolutionPerEye, T::ArpaQualityHelp);
                if let (Some(w), Some(h)) = (
                    remote.u32(SettingId::EYE_WIDTH),
                    remote.u32(SettingId::EYE_HEIGHT),
                ) {
                    texts.1 = format!("{w} × {h} {}", tr(T::PerEye));
                }
                texts
            }
            Self::Bitrate => {
                // The ring is what the preset of this resolution sends.
                let preset = PRESETS
                    .iter()
                    .find(|p| remote.u32(SettingId::EYE_WIDTH) == Some(p.eye_width));
                if let (Control::Range { usual, .. }, Some(preset), Some((min, max, step))) = (
                    &mut view.control,
                    preset,
                    remote.u32_range(SettingId::BITRATE_KBPS),
                ) {
                    *usual = (min..=max)
                        .contains(&preset.bitrate_kbps)
                        .then(|| (preset.bitrate_kbps - min) / step.max(1));
                }
                name(T::Bitrate, T::ArpaBitrateSub, T::ArpaBitrateHelp)
            }
            Self::RenderScale => {
                let auto = remote.bool(SettingId::AUTO_DRS) == Some(true);
                if let (true, Control::Range { value, unit, .. }) = (auto, &mut view.control) {
                    view.enabled = false;
                    *value = tr(T::Auto);
                    *unit = "";
                }
                let help = if auto {
                    T::ArpaScaleAutoHelp
                } else {
                    T::ArpaScaleHelp
                };
                let mut texts = name(T::RenderScale, T::ArpaScaleSub, help);
                // What the game renders, which is what costs.
                if let (false, Some(scale), Some(w), Some(h)) = (
                    auto,
                    remote.u32(SettingId::RENDER_SCALE_PERCENT),
                    remote.u32(SettingId::EYE_WIDTH),
                    remote.u32(SettingId::EYE_HEIGHT),
                ) {
                    let (w, h) = (w * scale / 100, h * scale / 100);
                    texts.1 = format!("{w} × {h} {}", tr(T::PerEye));
                    // The percentage is per axis; the cost follows the area.
                    if scale != 100 {
                        let area = (scale * scale + 50) / 100;
                        texts.1 = format!("{} · {area} % {}", texts.1, tr(T::OfTheArea));
                    }
                }
                texts
            }
            Self::Sharpness => name(T::Sharpness, T::ArpaSharpnessSub, T::ArpaSharpnessHelp),
            Self::AdaptiveBitrate => {
                name(T::AdaptiveBitrate, T::ArpaAdaptiveSub, T::ArpaAdaptiveHelp)
            }
            Self::Refresh => {
                let supported = model.display_refresh.supported();
                let current = model.display_refresh.current_hz;
                view.enabled = !supported.is_empty();
                view.control = Control::Options {
                    names: supported
                        .iter()
                        .map(|hz| format!("{:.0} Hz", hz.round()))
                        .collect(),
                    selected: supported.iter().position(|hz| (hz - current).abs() < 0.5),
                    allowed: u16::MAX,
                };
                let help = if view.enabled {
                    T::ArpaRefreshHelp
                } else {
                    T::RefreshUnavailable
                };
                name(T::RefreshRate, T::ArpaRefreshSub, help)
            }
            Self::Optics => {
                view.control = Control::Options {
                    names: vec![tr(T::OpticsNominal), tr(T::OpticsHeadset)],
                    selected: Some(model.optics),
                    allowed: 0b11,
                };
                view.sub_warn = model.optics != model.startup_optics;
                name(T::Optics, T::OnReopen, T::ArpaOpticsHelp)
            }
            Self::CompositorFilter => {
                view.control = Control::Toggle {
                    on: model.compositor.sharpen,
                };
                let sharpens_twice = model.compositor.sharpen
                    && remote
                        .u32(SettingId::SHARPNESS_PERCENT)
                        .is_some_and(|percent| percent > 0);
                view.sub_warn = sharpens_twice;
                let sub = if sharpens_twice {
                    T::ArpaFilterDouble
                } else {
                    T::ArpaFilterSub
                };
                name(T::ArpaFilter, sub, T::ArpaFilterHelp)
            }
            Self::SinglePass => {
                view.control = Control::Toggle {
                    on: model.compositor.single_pass,
                };
                name(
                    T::ArpaSinglePass,
                    T::ArpaSinglePassSub,
                    T::ArpaSinglePassHelp,
                )
            }
            Self::ColorSpace => {
                view.control = Control::Options {
                    names: vec![
                        tr(T::ArpaColorSpaceAuto),
                        "Rec.709".to_owned(),
                        "Quest".to_owned(),
                        tr(T::ArpaColorSpaceRaw),
                    ],
                    selected: Some(usize::from(model.compositor.color_space)),
                    allowed: u16::MAX,
                };
                name(
                    T::ArpaColorSpace,
                    T::ArpaColorSpaceSub,
                    T::ArpaColorSpaceHelp,
                )
            }
            Self::Resample => name(T::Resampling, T::ArpaResampleSub, T::ArpaResampleHelp),
            Self::Foveation => name(T::Foveation, T::ArpaFoveationSub, T::ArpaFoveationHelp),
            Self::Codec => name(T::Codec, T::OnServerRestart, T::ArpaCodecHelp),
            Self::TenBit => {
                // What the stream carries, not only what was asked for: with
                // H.264 it stays at 8 bits.
                let on = remote.bool(SettingId::TEN_BIT_COLOR) == Some(true);
                let streaming = model.stats.codec.is_some();
                view.sub_warn = on && streaming && !model.stats.ten_bit;
                let sub = match (on && streaming, model.stats.ten_bit) {
                    (true, true) => T::TenBitActive,
                    (true, false) => T::TenBitInactive,
                    _ => T::TenBitOffSub,
                };
                name(T::TenBitColor, sub, T::ArpaTenBitHelp)
            }
            Self::AutoDrs => name(T::AutoDrs, T::ArpaDrsSub, T::ArpaDrsHelp),
            Self::InVr => {
                let desktop = &model.desktop.view;
                view.enabled = desktop.overlay_available && desktop.showing.is_none();
                view.control = action(tr(T::ArpaShowHide));
                let help = if !desktop.available {
                    T::DesktopUnavailable
                } else if desktop.showing.is_some() {
                    T::ArpaDesktopShapeHelp
                } else {
                    T::ArpaInVrHelp
                };
                name(T::ArpaInVr, T::ArpaInVrSub, help)
            }
            Self::ScreenSize => {
                let (min, max) = snail_openxr_client::DESKTOP_WIDTH_RANGE;
                let usual = snail_openxr_client::DesktopLayout::default().width_m;
                view.control = metres(model.desktop.layout.width_m, usual, min, max);
                name(T::ScreenSize, T::ArpaSizeSub, T::ArpaDesktopShapeHelp)
            }
            Self::ScreenDistance => {
                let (min, max) = snail_openxr_client::DESKTOP_DISTANCE_RANGE;
                let usual = snail_openxr_client::DesktopLayout::default().distance_m;
                view.control = metres(model.desktop.layout.distance_m, usual, min, max);
                name(T::Distance, T::ArpaDistanceSub, T::ArpaDistanceHelp)
            }
            Self::ScreenCurved => {
                view.control = Control::Toggle {
                    on: model.desktop.layout.curved,
                };
                name(T::CurvedScreen, T::ArpaCurvedSub, T::ArpaCurvedHelp)
            }
            Self::Recenter => {
                view.control = action(tr(T::ArpaRecenter));
                name(T::Recenter, T::ArpaRecenterSub, T::ArpaRecenterHelp)
            }
            Self::Monitor => {
                let desktop = &model.desktop.view;
                let shown = desktop.showing.or(desktop.active_source);
                view.enabled = !desktop.monitors.is_empty();
                view.control = Control::Options {
                    names: desktop
                        .monitors
                        .iter()
                        .take(5)
                        .map(|monitor| monitor.name.clone())
                        .collect(),
                    selected: shown.and_then(|id| desktop.monitors.iter().position(|m| m.id == id)),
                    allowed: u16::MAX,
                };
                let help = match (desktop.available, view.enabled) {
                    (false, _) => T::DesktopUnavailable,
                    (true, false) => T::DesktopNoMonitors,
                    (true, true) => T::ArpaMonitorHelp,
                };
                name(T::Monitor, T::ArpaMonitorSub, help)
            }
            Self::DesktopResolution => name(
                T::SpectatorResolution,
                T::ArpaDeskResolutionSub,
                T::DesktopVideoHint,
            ),
            Self::DesktopBitrate => name(T::Bitrate, T::ArpaDeskBitrateSub, T::ArpaDeskBitrateHelp),
            Self::Keyboard => {
                view.enabled = model.desktop.view.keyboard_available;
                view.control = action(tr(T::ArpaShowHide));
                let help = if view.enabled {
                    T::ArpaKeyboardHelp
                } else {
                    T::DesktopUnavailable
                };
                name(T::ToolbarKeyboard, T::ArpaKeyboardSub, help)
            }
            Self::Audio => name(T::Audio, T::ArpaAudioSub, T::ArpaAudioHelp),
            Self::Volume => {
                view.enabled = remote.bool(SettingId::AUDIO_ENABLED) != Some(false);
                name(T::WhatYouHear, T::ArpaVolumeSub, T::ArpaVolumeHelp)
            }
            Self::Microphone => name(T::Microphone, T::ArpaMicSub, T::ArpaMicHelp),
            Self::MicGain => {
                view.enabled = remote.bool(SettingId::MIC_ENABLED) != Some(false);
                name(T::WhatYouSay, T::ArpaGainSub, T::ArpaGainHelp)
            }
            Self::Latency | Self::Frames | Self::RoundTrip | Self::Late | Self::Received => {
                pulse_row(&mut view, model, state, language);
                return view;
            }
            Self::Source => name(T::TrackingSource, T::ArpaSourceSub, T::ArpaSourceHelp),
            Self::AutoReal => name(T::ArpaAutoReal, T::ArpaAutoRealSub, T::ArpaAutoRealHelp),
            Self::TrackerSet => name(T::TrackingTrackers, T::ArpaSetSub, T::ArpaSetHelp),
            Self::Profile => {
                view.cards = [
                    (Icon::FigureStanding, SettingId::BODY_FLOOR_STANDING),
                    (Icon::FigureOnBed, SettingId::BODY_FLOOR_SEATED),
                ]
                .into_iter()
                .map(|(icon, floor)| (icon, floor_text(remote.u32(floor))))
                .collect();
                name(T::ArpaProfile, T::ArpaProfileSub, T::ArpaProfileHelp)
            }
            Self::BodyParts => {
                view.control = Control::Options {
                    names: BODY_PARTS.map(|(_, name, _)| tr(name)).to_vec(),
                    selected: None,
                    allowed: 0b111,
                };
                view.cards = BODY_PARTS.map(|(icon, _, sub)| (icon, tr(sub))).to_vec();
                name(T::ArpaBodyParts, T::ArpaBodyPartsSub, T::ArpaBodyPartsHelp)
            }
            Self::LegLock => name(T::LegLock, T::ArpaLegLockSub, T::ArpaLegLockHelp),
            Self::MetaSupervisor => name(
                T::MetaSupervisor,
                T::ArpaMetaSupervisorSub,
                T::ArpaMetaSupervisorHelp,
            ),
            Self::MetaReset if model.pico_body => {
                view.control = action(tr(T::ArpaPicoCalibrateAction));
                name(
                    T::ArpaPicoCalibrate,
                    T::ArpaPicoCalibrateSub,
                    T::ArpaPicoCalibrateHelp,
                )
            }
            Self::MetaReset => {
                view.control = action(tr(T::ArpaMetaResetAction));
                name(T::ArpaMetaReset, T::ArpaMetaResetSub, T::ArpaMetaResetHelp)
            }
            Self::Trackers if body_source(model) == 4 => {
                let status = remote.settings.tracking.status;
                let entries = status.as_ref().map_or(&[][..], |status| status.entries());
                let held = entries
                    .iter()
                    .filter(|tracker| tracker.health != TrackerHealth::Ok)
                    .count();
                view.control = Control::Fact {
                    value: entries.len().to_string(),
                    warn: entries.is_empty() || held > 0,
                };
                let help = if entries.is_empty() && model.pico_body {
                    tr(T::ArpaPicoWaiting)
                } else if entries.is_empty() {
                    tr(T::ArpaMetaWaiting)
                } else {
                    trackers_text(entries, language)
                };
                (tr(T::ArpaMetaState), tr(T::ArpaMetaTrackersSub), help)
            }
            Self::Trackers => {
                let status = remote.settings.tracking.status;
                let link = status.map(|status| status.link).unwrap_or_default();
                let entries = status.as_ref().map_or(&[][..], |status| status.entries());
                let help = match link {
                    SlimeLink::Disabled => tr(T::TrackingLinkDisabled),
                    SlimeLink::NoServer => tr(T::TrackingLinkNoServer),
                    _ if entries.is_empty() => tr(T::TrackingNoTrackers),
                    _ => trackers_text(entries, language),
                };
                let healthy = entries
                    .iter()
                    .all(|tracker| tracker.health == TrackerHealth::Ok);
                view.control = Control::Fact {
                    value: entries.len().to_string(),
                    warn: entries.is_empty() || !healthy || link != SlimeLink::Connected,
                };
                let sub = if link == SlimeLink::DriverOnly {
                    T::ArpaTrackersDriver
                } else {
                    T::ArpaTrackersSub
                };
                (tr(T::TrackingTrackers), tr(sub), help)
            }
            Self::PauseTracking => {
                let status = remote.settings.tracking.status;
                view.enabled = status.is_some_and(|s| s.link == SlimeLink::Connected);
                view.control = Control::Toggle {
                    on: status.is_some_and(|status| status.paused),
                };
                let help = if view.enabled {
                    T::ArpaPauseHelp
                } else {
                    T::TrackingUnavailable
                };
                name(T::TrackingPause, T::ArpaPauseSub, help)
            }
            Self::Calibrate => {
                let running = remote
                    .settings
                    .body
                    .status
                    .and_then(|body| body.calibrating_percent);
                let (label, progress) = match (model.body_countdown, running) {
                    (Some(countdown), _) => (
                        format!("{}: {}", tr(T::ArpaStill), countdown.shown),
                        Some(1.0 - countdown.shown as f32 / 4.0),
                    ),
                    (None, Some(_)) => (tr(T::BodyCalibrating), Some(1.0)),
                    (None, None) => (tr(T::BodyCalibrate), None),
                };
                view.control = Control::Action {
                    label,
                    progress,
                    done: false,
                };
                let mut texts = name(
                    T::ArpaCalibrateName,
                    T::ArpaCalibrateSub,
                    T::BodyCalibrateHint,
                );
                texts.2 = format!("{} {}", texts.2, tr(T::BodyGestureHint));
                texts
            }
            Self::Floor => {
                view.control = action(tr(T::ArpaFloorLabel));
                let sub = if remote.choice(SettingId::BODY_PROFILE) == Some(1) {
                    T::ArpaFloorSeatedSub
                } else {
                    T::ArpaFloorSub
                };
                name(T::ArpaFloor, sub, T::ArpaFloorHelp)
            }
            Self::Feet => {
                view.control = action(tr(T::ArpaFeetLabel));
                name(T::BodyResetFeet, T::ArpaFeetSub, T::ArpaFeetHelp)
            }
            Self::Smoothing => name(T::BodySmoothing, T::ArpaSmoothingSub, T::ArpaSmoothingHelp),
            Self::StepLength => name(T::BodyStepLength, T::ArpaStepSub, T::ArpaStepHelp),
            Self::SlimeReset(kind) => {
                let status = remote.settings.tracking.status;
                view.enabled = status.is_some_and(|s| s.link == SlimeLink::Connected);
                let running = status
                    .and_then(|status| status.resetting)
                    .filter(|(running, _)| *running == slime_reset(kind));
                view.control = Control::Action {
                    label: tr(if running.is_some() {
                        T::ArpaStill
                    } else {
                        T::ArpaResetLabel
                    }),
                    progress: running.map(|(_, percent)| f32::from(percent) / 100.0),
                    done: false,
                };
                let mut texts = match kind {
                    0 => name(T::ArpaYaw, T::ArpaYawSub, T::ArpaYawHelp),
                    1 => name(T::ArpaFull, T::ArpaFullSub, T::ArpaFullHelp),
                    _ => name(T::ArpaMounting, T::ArpaMountingSub, T::ArpaMountingHelp),
                };
                if !view.enabled {
                    texts.2 = tr(T::TrackingLinkDriverOnly);
                }
                texts
            }
            Self::ResetDelay => {
                view.control = Control::Options {
                    names: RESET_DELAYS.map(|s| format!("{s} s")).to_vec(),
                    selected: Some(usize::from(state.reset_delay)),
                    allowed: 0b111,
                };
                name(T::TrackingDelay, T::ArpaDelaySub, T::ArpaDelayHelp)
            }
            Self::Height => {
                let height = remote.u32(SettingId::BODY_HEIGHT_CM);
                missing = height.is_none();
                let height = height.unwrap_or(0);
                view.control = Control::Range {
                    stop: height.saturating_sub(HEIGHT_FROM_CM - 1),
                    last: HEIGHT_TO_CM - HEIGHT_FROM_CM + 1,
                    usual: Some(0),
                    nudge: 1,
                    phase: 0,
                    value: if height == 0 {
                        tr(T::Auto)
                    } else {
                        height.to_string()
                    },
                    unit: if height == 0 { "" } else { "cm" },
                };
                let (sub, help) = if body_source(model) == 4 {
                    (T::ArpaHeightHeadsetSub, T::ArpaHeightHeadsetHelp)
                } else {
                    (T::ArpaHeightSub, T::ArpaHeightHelp)
                };
                name(T::BodyHeight, sub, help)
            }
            Self::Part(part) => {
                let known = proportion(model, state, part);
                let slime = body_source(model) == 2;
                let (mm, derived) = known.unwrap_or((0, true));
                let fixed = part == BodyPart::Spine && !slime;
                view.enabled = known.is_some();
                let centimetres = format!("{:.1}", mm as f32 / 10.0);
                view.control = if fixed {
                    Control::Fact {
                        value: format!("{centimetres} cm"),
                        warn: false,
                    }
                } else {
                    let (low, last) = part_range(state, part, mm);
                    Control::Range {
                        stop: ((mm - low) / PART_STEP_MM).max(0) as u32,
                        last,
                        usual: None,
                        nudge: 1,
                        phase: 0,
                        value: if known.is_some() {
                            centimetres
                        } else {
                            "-".to_owned()
                        },
                        unit: if known.is_some() { "cm" } else { "" },
                    }
                };
                let sub = if slime {
                    T::TrackingSlimeVr
                } else if derived {
                    T::ArpaFromHeight
                } else {
                    T::ArpaByHand
                };
                let help = if known.is_none() {
                    T::LoadingSettings
                } else if fixed {
                    T::ArpaPartReadHelp
                } else if slime {
                    T::TrackingSlimeKeeps
                } else {
                    T::ArpaPartHelp
                };
                name(part_text(part), sub, help)
            }
            Self::ResetMeasures => {
                view.control = action(tr(T::ResetBrightness));
                name(
                    T::ArpaResetMeasures,
                    T::ArpaResetMeasuresSub,
                    T::ArpaResetMeasuresHelp,
                )
            }
            Self::Clips => name(T::ClipsTitle, T::ArpaClipsSub, T::ArpaClipsHelp),
            Self::ClipLength => {
                let index = remote.choice(SettingId::CLIP_SECONDS);
                missing = index.is_none();
                let seconds = index
                    .and_then(|index| CLIP_SECONDS_OPTIONS.get(usize::from(index)))
                    .copied();
                let (value, unit) = seconds.map_or_else(|| ("-".to_owned(), "s"), clip_length);
                view.control = Control::Range {
                    stop: u32::from(index.unwrap_or(0)),
                    last: CLIP_SECONDS_OPTIONS.len() as u32 - 1,
                    usual: Some(u32::from(CLIP_SECONDS_DEFAULT_INDEX)),
                    nudge: 1,
                    phase: 0,
                    value,
                    unit,
                };
                let mut texts = name(T::ClipLength, T::ArpaLengthSub, T::ArpaLengthHelp);
                if let Some(seconds) = seconds {
                    let quality = remote.choice(SettingId::CLIP_QUALITY).unwrap_or(1);
                    let ram = estimated_ram_mb(seconds, quality);
                    texts.1 = format!("{}: {ram} MB", tr(T::ClipRam));
                }
                texts
            }
            Self::SaveClip => {
                let saving = remote
                    .settings
                    .streamers
                    .save
                    .is_some_and(|save| Some(save.request) == state.clip_request);
                view.enabled = remote.bool(SettingId::CLIPS_ENABLED) == Some(true);
                view.control = Control::Action {
                    label: tr(if saving { T::ClipSaving } else { T::SaveClip }),
                    progress: saving.then_some(1.0),
                    done: false,
                };
                let help = if view.enabled {
                    T::ArpaSaveHelp
                } else {
                    T::ClipsOffStatus
                };
                name(T::ArpaSaveName, T::ClipFolder, help)
            }
            Self::ClipVoice => name(T::ClipMic, T::ArpaVoiceSub, T::ArpaVoiceHelp),
            Self::ClipBuffer => {
                let status = remote.settings.streamers.status;
                let on = remote.bool(SettingId::CLIPS_ENABLED) == Some(true);
                let seconds = status.map_or(0, |status| status.buffered_ms / 1_000);
                let megabytes = status.map_or(0, |status| status.ram_kib / 1_024);
                let paused = status
                    .is_some_and(|s| s.flags.contains(snail_protocol::StreamersFlags::PAUSED));
                view.control = Control::Fact {
                    value: if on {
                        format!("{seconds} s · {megabytes} MB")
                    } else {
                        tr(T::ArpaOff)
                    },
                    warn: on && paused,
                };
                let sub = match (on, paused) {
                    (false, _) => T::ClipsOffStatus,
                    (true, true) => T::ClipPaused,
                    (true, false) => T::ClipRecording,
                };
                name(T::ArpaBuffer, sub, T::ArpaBufferHelp)
            }
            Self::ClipQuality => name(
                T::ClipQuality,
                T::ArpaClipQualitySub,
                T::ArpaClipQualityHelp,
            ),
            Self::ClipCodec => name(T::ClipCodec, T::ArpaClipQualitySub, T::ArpaClipCodecHelp),
            Self::Mirror => name(T::MirrorTitle, T::ArpaMirrorSub, T::ArpaMirrorHelp),
            Self::MirrorSize => name(
                T::SpectatorResolution,
                T::ArpaMirrorSizeSub,
                T::ArpaMirrorSizeHelp,
            ),
            Self::MirrorView => name(
                T::SpectatorView,
                T::ArpaMirrorViewSub,
                T::ArpaMirrorViewHelp,
            ),
            Self::Brightness => {
                let (min, max) = (Brightness::MIN_PERCENT, Brightness::MAX_PERCENT);
                let (stop, last) = stops(model.brightness, min, max, Brightness::STEP_PERCENT);
                view.control = Control::Range {
                    stop,
                    last,
                    usual: Some(last),
                    nudge: 1,
                    phase: 0,
                    value: format!("{:.0}", model.brightness),
                    unit: "%",
                };
                name(T::VrBrightness, T::VrBrightnessHelp, T::BrightnessKeepsMenu)
            }
            Self::PassthroughMode => {
                view.control = Control::Options {
                    names: vec![
                        tr(T::ArpaRoomModeMix),
                        tr(T::ArpaRoomWindow),
                        tr(T::ArpaRoomModeWireframe),
                    ],
                    selected: RoomMode::ALL
                        .into_iter()
                        .position(|mode| mode == model.passthrough.mode),
                    allowed: 0b111,
                };
                name(T::ArpaRoomMode, T::ArpaRoomModeSub, T::ArpaRoomMixHelp)
            }
            Self::WindowWidth => {
                let value = i16::from(model.passthrough.window_width_cm);
                view.control = window_range(self, value, "cm");
                name(T::ArpaWindowWidth, T::ArpaWindowSub, T::ArpaWindowHelp)
            }
            Self::WindowDistance => {
                let value = i16::from(model.passthrough.window_distance_cm);
                view.control = window_range(self, value, "cm");
                name(T::ArpaWindowDistance, T::ArpaWindowSub, T::ArpaWindowHelp)
            }
            Self::WindowHeight => {
                let value = i16::from(model.passthrough.window_height_deg);
                view.control = window_range(self, value, "°");
                name(T::ArpaWindowHeight, T::ArpaWindowSub, T::ArpaWindowHelp)
            }
            Self::PassthroughMix => {
                let step = PassthroughSettings::MIX_STEP;
                let min = PassthroughSettings::MIN_MIX;
                let stop = |percent: u8| u32::from(percent.saturating_sub(min) / step);
                view.control = Control::Range {
                    stop: stop(model.passthrough.mix_percent),
                    last: stop(PassthroughSettings::MAX_MIX),
                    usual: Some(stop(PassthroughSettings::default().mix_percent)),
                    nudge: 1,
                    phase: 0,
                    value: model.passthrough.mix_percent.to_string(),
                    unit: "%",
                };
                name(T::ArpaRoomMix, T::ArpaRoomMixSub, T::ArpaRoomMixHelp)
            }
            Self::WireframeShow => {
                view.control = Control::Options {
                    names: vec![tr(T::ArpaWireframeAlways), tr(T::ArpaWireframeNear)],
                    selected: Some(usize::from(model.passthrough.wireframe_near_only)),
                    allowed: 0b11,
                };
                name(
                    T::ArpaWireframeShow,
                    T::ArpaWireframeShowSub,
                    T::ArpaWireframeShowHelp,
                )
            }
            Self::WireframeEdge => {
                let step = PassthroughSettings::WIREFRAME_STEP;
                let min = PassthroughSettings::MIN_WIREFRAME_EDGE;
                let stop = |percent: u8| u32::from(percent.saturating_sub(min) / step);
                view.control = Control::Range {
                    stop: stop(model.passthrough.wireframe_edge_percent),
                    last: stop(PassthroughSettings::MAX_WIREFRAME_EDGE),
                    usual: Some(stop(PassthroughSettings::default().wireframe_edge_percent)),
                    nudge: 1,
                    phase: 0,
                    value: model.passthrough.wireframe_edge_percent.to_string(),
                    unit: "%",
                };
                name(
                    T::ArpaWireframeEdge,
                    T::ArpaWireframeEdgeSub,
                    T::ArpaWireframeEdgeHelp,
                )
            }
            Self::WireframeSquares => {
                let stop = |percent: u8| u32::from(percent / PassthroughSettings::WIREFRAME_STEP);
                view.control = Control::Range {
                    stop: stop(model.passthrough.wireframe_squares_percent),
                    last: stop(PassthroughSettings::MAX_WIREFRAME_SQUARES),
                    usual: Some(stop(
                        PassthroughSettings::default().wireframe_squares_percent,
                    )),
                    nudge: 1,
                    phase: 0,
                    value: model.passthrough.wireframe_squares_percent.to_string(),
                    unit: "%",
                };
                name(
                    T::ArpaWireframeSquares,
                    T::ArpaWireframeSquaresSub,
                    T::ArpaWireframeSquaresHelp,
                )
            }
            Self::WireframeColor => {
                view.control = Control::Options {
                    names: vec![
                        tr(T::ArpaWireframeColorCyan),
                        tr(T::ArpaWireframeColorWhite),
                        tr(T::ArpaWireframeColorAmber),
                        tr(T::ArpaWireframeColorGreen),
                        tr(T::ArpaWireframeColorPink),
                    ],
                    selected: WireframeColor::ALL
                        .into_iter()
                        .position(|color| color == model.passthrough.wireframe_color),
                    allowed: 0b1_1111,
                };
                name(
                    T::ArpaWireframeColor,
                    T::ArpaWireframeColorSub,
                    T::ArpaWireframeEdgeHelp,
                )
            }
            Self::WireframeBg => {
                let step = PassthroughSettings::WIREFRAME_STEP;
                let min = PassthroughSettings::MIN_WIREFRAME_BG;
                let stop = |percent: u8| u32::from(percent.saturating_sub(min) / step);
                view.control = Control::Range {
                    stop: stop(model.passthrough.wireframe_bg_percent),
                    last: stop(PassthroughSettings::MAX_WIREFRAME_BG),
                    usual: Some(stop(PassthroughSettings::default().wireframe_bg_percent)),
                    nudge: 1,
                    phase: 0,
                    value: model.passthrough.wireframe_bg_percent.to_string(),
                    unit: "%",
                };
                name(
                    T::ArpaWireframeBg,
                    T::ArpaWireframeBgSub,
                    T::ArpaWireframeBgHelp,
                )
            }
            Self::WireframeLowLight => {
                view.control = Control::Toggle {
                    on: model.passthrough.wireframe_low_light,
                };
                name(
                    T::ArpaWireframeLowLight,
                    T::ArpaWireframeLowLightSub,
                    T::ArpaWireframeLowLightHelp,
                )
            }
            Self::MenuHold => {
                let (min, max) = (MenuHold::MIN_SECONDS, MenuHold::MAX_SECONDS);
                let (stop, last) = stops(model.hold_seconds, min, max, 0.5);
                let (usual, _) = stops(MenuHold::default().seconds(), min, max, 0.5);
                view.control = Control::Range {
                    stop,
                    last,
                    usual: Some(usual),
                    nudge: 1,
                    phase: 0,
                    value: format!("{:.1}", model.hold_seconds),
                    unit: "s",
                };
                name(T::ArpaHoldName, T::ArpaHoldSub, T::ArpaHoldHelp)
            }
            Self::Language => {
                // Understood in any language, for who cannot read this one.
                view.icon = Some(Icon::Globe);
                view.control = action(format!("{} ›", model.language.native_name()));
                let sub = if model.language_auto {
                    T::LanguageAuto
                } else {
                    T::ArpaLanguageSub
                };
                name(T::Language, sub, T::ArpaLanguageHelp)
            }
            Self::Safeguards => name(
                T::ArpaSafeguards,
                T::ArpaSafeguardsSub,
                T::ArpaSafeguardsHelp,
            ),
            Self::SpaceDrag => {
                view.enabled = remote.settings.streamers.space_drag;
                if let Some((min, max, step)) =
                    remote.u32_range(SettingId::SPACE_DRAG_SPEED_PERCENT)
                {
                    let step = step.max(1);
                    let last = max.saturating_sub(min) / step;
                    let pct = remote
                        .u32(SettingId::SPACE_DRAG_SPEED_PERCENT)
                        .unwrap_or(snail_protocol::SPACE_DRAG_SPEED_DEFAULT_PERCENT)
                        .clamp(min, max);
                    let stop = (pct.saturating_sub(min) / step).min(last);
                    let usual_pct =
                        snail_protocol::SPACE_DRAG_SPEED_DEFAULT_PERCENT.clamp(min, max);
                    let usual = Some((usual_pct.saturating_sub(min) / step).min(last));
                    view.control = Control::ToggleRange {
                        on: model.space_drag,
                        range_enabled: view.enabled && model.space_drag,
                        stop,
                        last,
                        usual,
                        nudge: 1,
                        phase: 0,
                        value: format!("{:.1}", pct as f32 / 100.0),
                        unit: "×",
                    };
                } else {
                    view.control = Control::Toggle {
                        on: model.space_drag,
                    };
                }
                let help = if view.enabled || remote_away(model).is_some() {
                    T::ArpaSpaceHelp
                } else {
                    T::SpaceDragUnavailable
                };
                name(T::SpaceDragTitle, T::ArpaSpaceSub, help)
            }
            Self::SleepMode => {
                let running = model.night.running();
                view.control = action(tr(if running {
                    T::ArpaWakeUp
                } else {
                    T::ArpaSleepNow
                }));
                let sub = match model.night.phase {
                    SleepPhase::Awake => T::ArpaSleepSub,
                    SleepPhase::FadingIn => T::ArpaSleepDimming,
                    SleepPhase::Asleep => T::ArpaSleepAsleep,
                    SleepPhase::Ringing | SleepPhase::Waking => T::ArpaSleepWaking,
                };
                name(T::ArpaSleepMode, sub, T::ArpaSleepHelp)
            }
            Self::ZenMode => {
                view.control = Control::Toggle {
                    on: model.zen_enabled,
                };
                name(T::ArpaZenMode, T::ArpaZenSub, T::ArpaZenHelp)
            }
            Self::Alarm => {
                let any = model.sleep.alarms().next().is_some();
                view.control = action(tr(if any {
                    T::ArpaAlarmChange
                } else {
                    T::ArpaAlarmSet
                }));
                let mut texts = name(T::ArpaAlarm, T::ArpaAlarmNone, T::ArpaAlarmHelp);
                if let Some((alarm, minutes)) = model.sleep.next_alarm(model.night.wall) {
                    let left = duration_text(minutes);
                    texts.1 = match alarm.trigger {
                        AlarmTrigger::TimeOfDay { time, .. } => {
                            let time = clock_text(model, time.minute_of_day());
                            format!("{time} · {}", T::ArpaAlarmIn.with(language, left))
                        }
                        AlarmTrigger::After { .. } => T::ArpaAlarmAfter.with(language, left),
                    };
                }
                texts
            }
            Self::SleepBrightness => {
                let (from, to) = SLEEP_BRIGHTNESS;
                let usual = SleepSettings::default().brightness_percent;
                view.control = Control::Range {
                    stop: u32::from(model.sleep.brightness_percent).saturating_sub(from),
                    last: to - from,
                    usual: Some(u32::from(usual) - from),
                    nudge: 5,
                    phase: from,
                    value: model.sleep.brightness_percent.to_string(),
                    unit: "%",
                };
                name(
                    T::ArpaSleepBrightness,
                    T::ArpaSleepBrightnessSub,
                    T::BrightnessKeepsMenu,
                )
            }
            Self::SleepFps => {
                let cap = model.sleep.fps_cap;
                let usual = SleepSettings::default().fps_cap;
                view.control = Control::Range {
                    stop: fps_stop(cap),
                    last: SLEEP_FPS.2,
                    usual: Some(fps_stop(usual)),
                    nudge: 1,
                    phase: 0,
                    value: cap.map_or_else(|| tr(T::ArpaSleepFpsFree), |cap| cap.hz().to_string()),
                    unit: if cap.is_some() { "fps" } else { "" },
                };
                let mut texts = name(T::ArpaSleepFps, T::ArpaSleepFpsSub, T::ArpaSleepFpsHelp);
                // A game runs at a whole part of the refresh rate.
                let hz = model.display_refresh.current_hz.round() as u16;
                if let Some(cap) = cap.filter(|_| hz > 0) {
                    let real = cap.effective_hz(hz);
                    if real != cap.hz() {
                        texts.1 = format!("{real} fps · {hz} Hz");
                    }
                }
                if pc_without_sleep(model) {
                    texts.2 = tr(T::ArpaSleepOldPc);
                }
                texts
            }
            Self::SleepScale => {
                let (from, to) = SLEEP_SCALE;
                let usual = SleepSettings::default().scale_percent;
                view.control = Control::Range {
                    stop: u32::from(model.sleep.scale_percent).saturating_sub(from) / 5,
                    last: (to - from) / 5,
                    usual: Some((u32::from(usual) - from) / 5),
                    nudge: 1,
                    phase: 0,
                    value: model.sleep.scale_percent.to_string(),
                    unit: "%",
                };
                let help = if pc_without_sleep(model) {
                    T::ArpaSleepOldPc
                } else {
                    T::ArpaSleepScaleHelp
                };
                name(T::ArpaSleepScale, T::ArpaSleepScaleSub, help)
            }
            Self::WatchMode => {
                view.control = choices(
                    &[T::WatchOnLook, T::WatchAlways, T::WatchNever],
                    model.watch_mode,
                    language,
                );
                name(T::WatchShow, T::ArpaWatchSub, T::ArpaWatchHelp)
            }
            Self::WatchHand => {
                view.control = choices(&[T::HandLeft, T::HandRight], model.watch_hand, language);
                name(T::WatchHand, T::ArpaWatchHandSub, T::ArpaWatchHandHelp)
            }
            Self::Clock => {
                view.control = Control::Options {
                    names: vec!["24 h".to_owned(), "12 h".to_owned()],
                    selected: Some(model.clock),
                    allowed: 0b11,
                };
                name(T::ClockFormat, T::ArpaClockSub, T::ArpaClockHelp)
            }
            Self::WatchLayout => {
                view.control = choices(&watch_layouts(), model.watch_layout, language);
                name(
                    T::WatchLayout,
                    T::ArpaWatchLayoutSub,
                    T::ArpaWatchLayoutHelp,
                )
            }
            Self::GlassBlur => {
                view.control = Control::Options {
                    names: vec![tr(T::ArpaGlassBlurOff), tr(T::ArpaGlassBlurOn)],
                    selected: Some(usize::from(model.glass_blur)),
                    allowed: 0b11,
                };
                let ms = model.glass_blur_gpu_us as f32 / 1000.0;
                let sub = match (model.glass_blur, model.glass_blur_gpu_us > 0) {
                    (false, _) => tr(T::ArpaGlassBlurSubOff),
                    (true, false) if !model.glass_blur_live => tr(T::ArpaGlassBlurSubSolid),
                    (true, true) => format!("{} · {ms:.2} ms GPU", tr(T::ArpaGlassBlurSubLive)),
                    (true, false) => tr(T::ArpaGlassBlurSubActive),
                };
                (tr(T::ArpaGlassBlur), sub, tr(T::ArpaGlassBlurHelp))
            }
            Self::Haptics => {
                view.control = Control::Toggle { on: model.haptics };
                name(T::ArpaHaptics, T::ArpaHapticsSub, T::ArpaHapticsHelp)
            }
            Self::Dwell => {
                view.control = Control::Toggle {
                    on: model.keyboard_dwell,
                };
                name(T::ArpaDwell, T::ArpaDwellSub, T::ArpaDwellHelp)
            }
            Self::DwellDelay => {
                let (from, step, last) = DWELL_MS;
                let ms = u32::from(model.keyboard_dwell_ms);
                let usual = u32::from(crate::settings::KEYBOARD_DWELL_MS_DEFAULT);
                view.control = Control::Range {
                    stop: (ms.saturating_sub(from) + step / 2) / step,
                    last,
                    usual: Some((usual - from) / step),
                    nudge: 1,
                    phase: 0,
                    value: ms.to_string(),
                    unit: "ms",
                };
                name(
                    T::ArpaDwellDelay,
                    T::ArpaDwellDelaySub,
                    T::ArpaDwellDelayHelp,
                )
            }
            Self::ReduceMotion => {
                view.control = Control::Toggle {
                    on: model.reduce_motion,
                };
                name(T::ReduceMotion, T::ArpaMotionSub, T::ArpaMotionHelp)
            }
            Self::WorkspaceDock => {
                view.control = Control::Toggle {
                    on: model.workspace_dock,
                };
                let help = if model.desktop.view.workspaces_available {
                    T::ArpaWorkspaceDockHelp
                } else {
                    T::ArpaWorkspaceDockUnavailable
                };
                name(T::ArpaWorkspaceDock, T::ArpaWorkspaceDockSub, help)
            }
            Self::GamesOnConnect => {
                view.control = Control::Toggle {
                    on: model.games_on_connect,
                };
                name(T::ArpaGames, T::ArpaGamesSub, T::ArpaGamesHelp)
            }
            Self::WorkspaceDockDwell => {
                view.control = Control::Toggle {
                    on: model.workspace_dock_dwell,
                };
                let help = if model.desktop.view.workspaces_available {
                    T::ArpaWorkspaceDockDwellHelp
                } else {
                    T::ArpaWorkspaceDockUnavailable
                };
                name(
                    T::ArpaWorkspaceDockDwell,
                    T::ArpaWorkspaceDockDwellSub,
                    help,
                )
            }
            Self::GamepadMode => {
                view.control = Control::Toggle {
                    on: model.gamepad_mode,
                };
                name(
                    T::ArpaGamepadMode,
                    T::ArpaGamepadModeSub,
                    T::ArpaGamepadModeHelp,
                )
            }
            Self::ControllerTour => {
                view.control = action(tr(T::ArpaTourStart));
                name(T::ArpaTour, T::ArpaTourSub, T::ArpaTourHelp)
            }
            Self::Version => {
                view.control = Control::Fact {
                    value: env!("CARGO_PKG_VERSION").to_owned(),
                    warn: false,
                };
                name(T::Version, T::ArpaVersionSub, T::ArpaVersionHelp)
            }
        };

        // A setting of the PC that is not here to be set.
        if from_pc || missing || self.needs_pc() {
            if let Some(reason) = remote_away(model) {
                view.enabled = false;
                view.help = tr(reason);
            } else if missing {
                view.enabled = false;
                view.sub = tr(T::NotSupportedByPc);
                view.sub_warn = true;
            }
        }
        let applies = self
            .setting()
            .and_then(|id| remote.descriptor(id))
            .map(|descriptor| descriptor.apply);
        if view.enabled && applies == Some(SettingApply::RestartsStream) {
            view.help = language.sentences(&view.help, T::RestartsStream.text(language));
        }
        view
    }

    /// Rows without a setting of their own that only work with a PC.
    fn needs_pc(self) -> bool {
        matches!(
            self,
            Self::Trackers
                | Self::PauseTracking
                | Self::Calibrate
                | Self::Floor
                | Self::Feet
                | Self::SlimeReset(_)
                | Self::Height
                | Self::Part(_)
                | Self::ResetMeasures
                | Self::ClipLength
                | Self::SaveClip
                | Self::ClipBuffer
                | Self::SpaceDrag
                | Self::Quality
        )
    }

    /// The setting of the PC behind the row, when it is only one.
    fn setting(self) -> Option<SettingId> {
        amount_of(self)
            .map(|amount| amount.id)
            .or(flag_of(self))
            .or_else(|| list_of(self, Language::English).map(|(id, ..)| id))
            .or(match self {
                Self::Quality => Some(SettingId::EYE_WIDTH),
                Self::Height => Some(SettingId::BODY_HEIGHT_CM),
                Self::ClipLength => Some(SettingId::CLIP_SECONDS),
                _ => None,
            })
    }
}

/// Height of a floor over the one of the headset, as the PC keeps it.
fn floor_text(value: Option<u32>) -> String {
    value.map_or_else(
        || "-".to_owned(),
        |value| {
            let mm = i64::from(value) - i64::from(BODY_FLOOR_ZERO_MM);
            format!("{:.1} cm", mm as f32 / 10.0)
        },
    )
}

fn action(label: String) -> Control {
    Control::Action {
        label,
        progress: None,
        done: false,
    }
}

fn choices(names: &[TextId], selected: usize, language: Language) -> Control {
    Control::Options {
        names: names
            .iter()
            .map(|id| id.text(language).to_owned())
            .collect(),
        selected: Some(selected),
        allowed: u16::MAX,
    }
}

fn metres(value: f32, usual: f32, min: f32, max: f32) -> Control {
    let (stop, last) = stops(value, min, max, 0.1);
    Control::Range {
        stop,
        last,
        usual: Some(stops(usual, min, max, 0.1).0),
        nudge: 1,
        phase: 0,
        value: format!("{value:.1}"),
        unit: "m",
    }
}

/// Each tracker with its battery, and a `!` on the ones that lost signal.
fn trackers_text(entries: &[TrackerEntry], language: Language) -> String {
    let one = |tracker: &TrackerEntry| {
        let mut text = place_text(tracker.role).text(language).to_owned();
        if let Some(percent) = tracker.battery_percent {
            text.push_str(&format!(" {percent} %"));
        }
        if tracker.health != TrackerHealth::Ok {
            text.push_str(" !");
        }
        text
    };
    entries.iter().map(one).collect::<Vec<_>>().join(" · ")
}

const fn slime_reset(kind: u8) -> SlimeReset {
    match kind {
        0 => SlimeReset::Yaw,
        1 => SlimeReset::Full,
        _ => SlimeReset::Mounting,
    }
}

/// A PC found on the network.
fn server_row(view: &mut RowView, model: &MenuModel, index: usize, language: Language) {
    use TextId as T;
    let tr = |id: TextId| id.text(language).to_owned();
    let Some(server) = model.connect.servers.get(index) else {
        view.enabled = false;
        return;
    };
    let target = model.connect.target == Some(server.endpoints);
    let here = target && established(&model.status);
    let address = server.endpoints.control.ip();
    view.name.clone_from(&server.name);
    let (label, sub, help) = if here {
        (T::PcConnectedShort, None, T::ArpaPcHereHelp)
    } else if target {
        (T::StateConnecting, None, T::ArpaPcPickHelp)
    } else if server.protocol.is_none() {
        (
            T::ArpaPcOldLabel,
            Some(T::ServerIncompatible),
            T::ArpaPcOldHelp,
        )
    } else {
        let busy = server.busy.then_some(T::ServerBusy);
        let help = if established(&model.status) {
            T::ArpaPcSwitchHelp
        } else {
            T::ArpaPcPickHelp
        };
        (T::Connect, busy, help)
    };
    view.sub = sub.map_or_else(|| address.to_string(), tr);
    view.sub_warn = sub.is_some();
    view.help = tr(help);
    view.enabled = server.protocol.is_some();
    if target && !here {
        // Why it does not get there, when it is known.
        if let Some((_, message)) = describe(&model.status).notice {
            view.help = message_text(&message, language);
            view.sub_warn = true;
        }
    }
    view.control = Control::Action {
        label: tr(label),
        progress: None,
        done: here,
    };
}

fn message_text(message: &Message, language: Language) -> String {
    match message {
        Message::Text(id) => id.text(language).to_owned(),
        Message::Raw(text) => text.clone(),
    }
}

/// The current PC: cut the connection or bring it back.
fn session_row(view: &mut RowView, model: &MenuModel, language: Language) {
    use TextId as T;
    let tr = |id: TextId| id.text(language).to_owned();
    let pc = model.connect.target.or(model.connect.remembered);
    view.name = tr(T::CurrentPc);
    let Some(endpoints) = pc else {
        view.sub = tr(T::NoPc);
        view.help = tr(T::ArpaNoPcHelp);
        view.enabled = false;
        view.control = action(tr(T::Connect));
        return;
    };
    view.sub = model.connect.name_of(endpoints).map_or_else(
        || endpoints.control.ip().to_string(),
        std::borrow::ToOwned::to_owned,
    );
    let connected = model.connect.target.is_some();
    view.control = action(tr(if connected { T::Disconnect } else { T::Connect }));
    let status = describe(&model.status);
    view.help = match (connected, status.notice) {
        (false, _) => tr(T::ArpaReconnectHelp),
        (true, Some((_, message))) if status.tone == Tone::Warning => {
            message_text(&message, language)
        }
        (true, _) => tr(T::ArpaDisconnectHelp),
    };
}

/// A figure of the stream, over its last 45 s.
fn pulse_row(view: &mut RowView, model: &MenuModel, state: &ArpaState, language: Language) {
    use TextId as T;
    let tr = |id: TextId| id.text(language).to_owned();
    let stats = &model.stats;
    let streaming = stats.resolution.is_some();
    let set = |view: &mut RowView, name, sub, help| {
        view.name = tr(name);
        view.sub = tr(sub);
        view.help = tr(if streaming {
            help
        } else {
            T::PulseWaitsForVideo
        });
    };
    let figure = |value: Option<f32>, decimals: usize| {
        value
            .filter(|_| streaming)
            .map_or_else(|| "-".to_owned(), |value| format!("{value:.decimals$}"))
    };
    let scaled = |samples: Vec<Option<f32>>, full: f32| {
        samples
            .into_iter()
            .map(|sample| sample.map(|value| (value / full).clamp(0.02, 1.0)))
            .collect::<Vec<_>>()
    };
    let hz = model.display_refresh.current_hz.max(60.0);
    let budget_ms = 1_000.0 / hz;
    let stage_opt =
        |value: Option<f32>| value.map_or_else(|| "-".to_owned(), |ms| format!("{ms:.1}"));
    let battery_text = stats.battery_pct.map(|pct| {
        if stats.battery_charging {
            format!("{} {pct}% · {}", tr(T::PerfBattery), tr(T::PerfCharging))
        } else {
            format!("{} {pct}%", tr(T::PerfBattery))
        }
    });
    view.control = match view.id {
        RowId::Latency => {
            set(view, T::Latency, T::ArpaLatencySub, T::ArpaLatencyHelp);
            let value = stats.latency_ms.map(|(p50, _)| p50);
            let stage_total = stats.stage_total_ms();
            if streaming && stage_total.is_some() {
                let total = stage_total.unwrap_or(0.0);
                view.sub = format!(
                    "R {} · E {} · W {} · D {}",
                    stage_opt(stats.render_ms),
                    stage_opt(stats.encode_ms),
                    stage_opt(stats.round_trip_ms),
                    stage_opt(stats.decode_ms),
                );
                view.help = format!(
                    "{} {} · {} {} · {} {} · {} {} · {total:.1}/{budget_ms:.1} ms",
                    tr(T::PerfRender),
                    stage_opt(stats.render_ms),
                    tr(T::PerfEncode),
                    stage_opt(stats.encode_ms),
                    tr(T::PerfWifi),
                    stage_opt(stats.round_trip_ms),
                    tr(T::PerfDecode),
                    stage_opt(stats.decode_ms),
                );
                view.sub_warn = total > budget_ms;
            }
            Control::Read {
                value: figure(value.or(stage_total), 0),
                unit: "ms",
                bad: streaming && value.or(stage_total).is_some_and(|ms| ms > BAD_LATENCY_MS),
                samples: scaled(model.latency_history.samples(), BAD_LATENCY_MS * 1.5),
                limit: Some(1.0 / 1.5),
                below: true,
            }
        }
        RowId::Frames => {
            set(view, T::ArpaFrames, T::ArpaFramesSub, T::ArpaFramesHelp);
            let floor = hz - REFRESH_SLACK;
            Control::Read {
                value: figure(stats.frames_per_second, 0),
                unit: "fps",
                bad: streaming && stats.frames_per_second.is_some_and(|fps| fps < floor),
                samples: scaled(state.history.frames.samples(), hz * 1.1),
                limit: Some(floor / (hz * 1.1)),
                below: false,
            }
        }
        RowId::RoundTrip => {
            set(
                view,
                T::ArpaRoundTrip,
                T::ArpaRoundTripSub,
                T::ArpaRoundTripHelp,
            );
            if streaming {
                if let Some(dec) = stats.decode_ms {
                    view.sub = format!("{} {dec:.1} ms", tr(T::PerfDecode));
                }
            }
            Control::Read {
                value: figure(stats.round_trip_ms, 1),
                unit: "ms",
                bad: streaming && stats.round_trip_ms.is_some_and(|ms| ms > BAD_ROUND_TRIP_MS),
                samples: scaled(state.history.round_trip.samples(), BAD_ROUND_TRIP_MS * 3.0),
                limit: Some(1.0 / 3.0),
                below: true,
            }
        }
        RowId::Late => {
            set(view, T::ArpaLate, T::ArpaLateSub, T::ArpaLateHelp);
            let samples = state.history.late.samples();
            let total: f32 = samples.iter().flatten().sum();
            if streaming && (stats.dropped_frames > 0 || battery_text.is_some()) {
                view.sub = match &battery_text {
                    Some(bat) => {
                        format!("{}: {} · {bat}", tr(T::PerfDropped), stats.dropped_frames)
                    }
                    None => format!("{}: {}", tr(T::PerfDropped), stats.dropped_frames),
                };
                view.sub_warn = stats.dropped_frames > 0;
            }
            Control::Read {
                value: figure(Some(total), 0),
                unit: "",
                bad: streaming && total > 20.0,
                samples: scaled(samples, 8.0),
                limit: None,
                below: true,
            }
        }
        _ => {
            set(
                view,
                T::ArpaReceived,
                T::ArpaReceivedSub,
                T::ArpaReceivedHelp,
            );
            if let Some(bat) = battery_text {
                view.sub = bat;
            }
            let size = stats
                .resolution
                .map_or_else(|| "-".to_owned(), |(w, h)| format!("{w} × {h}"));
            let mut parts = vec![size];
            if streaming {
                if let Some(codec) = stats.codec {
                    parts.push(codec.to_owned());
                    if stats.ten_bit {
                        parts.push("10 bits".to_owned());
                    }
                }
                if let Some(mbps) = stats.effective_bitrate_mbps.filter(|&v| v > 0.05) {
                    parts.push(format!("{mbps:.1} Mbps"));
                }
            }
            Control::Fact {
                value: parts.join(" · "),
                warn: false,
            }
        }
    };
}

/// Something in `section` deserves a look: `Some(true)` is a problem,
/// `Some(false)` something that is running.
pub(crate) fn badge(model: &MenuModel, state: &ArpaState, section: Section) -> Option<bool> {
    match section {
        Section::Pc => {
            let link_broken = model.pairing.view.phase.needs_attention()
                || (model.connect.target.is_some()
                    && describe(&model.status).tone == Tone::Warning);
            let pulse_bad = [RowId::Latency, RowId::Frames, RowId::RoundTrip]
                .into_iter()
                .any(|row| {
                    matches!(
                        row.view(model, state, Language::English).control,
                        Control::Read { bad: true, .. }
                    )
                });
            (link_broken || pulse_bad).then_some(true)
        }
        Section::Settings => {
            let recording = model
                .remote
                .settings
                .streamers
                .status
                .is_some_and(|s| s.flags.contains(snail_protocol::StreamersFlags::RECORDING));
            (model.night.running() || (recording && remote_away(model).is_none())).then_some(false)
        }
        _ => None,
    }
}

// -------------------------------------------------------------------- Edits

/// Applies `edit` to `row`. Returns how to put the old value back; `None`
/// when nothing changed or there is no way back (an action).
pub(crate) fn apply(
    model: &mut MenuModel,
    state: &mut ArpaState,
    actions: &mut ScreenActions,
    row: RowId,
    edit: Edit,
) -> Option<Back> {
    let before = row.view(model, state, Language::English);
    if !before.enabled {
        return None;
    }
    match (&before.control, edit) {
        (Control::Range { stop, last, .. }, Edit::Stop(next)) => {
            let next = next.min(*last);
            if next == *stop {
                return None;
            }
            set_stop(model, state, actions, row, next);
            Some(Back::Edit(Edit::Stop(*stop)))
        }
        (
            Control::Options {
                names,
                selected,
                allowed,
            },
            Edit::Choice(next),
        ) => {
            if *selected == Some(next)
                || next >= names.len()
                || allowed & (1_u16 << next.min(15)) == 0
            {
                return None;
            }
            let back = if row == RowId::Quality {
                let entries = [
                    SettingId::EYE_WIDTH,
                    SettingId::EYE_HEIGHT,
                    SettingId::BITRATE_KBPS,
                ]
                .into_iter()
                .filter_map(|id| {
                    let value = model.remote.value(id)?;
                    Some(SettingEntry { id, value })
                })
                .collect();
                Some(Back::Entries(entries))
            } else {
                selected.map(|selected| Back::Edit(Edit::Choice(selected)))
            };
            set_choice(model, state, actions, row, next);
            back
        }
        (Control::Toggle { on }, Edit::Flip) => {
            set_flag(model, actions, row, !on);
            Some(Back::Edit(Edit::Flip))
        }
        (Control::ToggleRange { on, .. }, Edit::Flip) => {
            set_flag(model, actions, row, !on);
            Some(Back::Edit(Edit::Flip))
        }
        (
            Control::ToggleRange {
                range_enabled: true,
                stop,
                last,
                ..
            },
            Edit::Stop(next),
        ) => {
            let next = next.min(*last);
            if next == *stop {
                return None;
            }
            set_stop(model, state, actions, row, next);
            Some(Back::Edit(Edit::Stop(*stop)))
        }
        (Control::Action { progress, done, .. }, Edit::Press) => {
            // A second press on the countdown stops it.
            if row == RowId::Calibrate && model.body_countdown.is_some() {
                actions.body_cancel = true;
            } else if progress.is_none() && !done {
                press(model, state, actions, row);
            }
            None
        }
        _ => None,
    }
}

/// Puts back what [`apply`] returned.
pub(crate) fn restore(
    model: &mut MenuModel,
    state: &mut ArpaState,
    actions: &mut ScreenActions,
    row: RowId,
    back: Back,
) {
    match back {
        Back::Edit(edit) => {
            apply(model, state, actions, row, edit);
        }
        Back::Entries(entries) => {
            for entry in entries {
                model.remote.edit(entry.id, entry.value);
            }
        }
    }
}

fn set_stop(
    model: &mut MenuModel,
    state: &mut ArpaState,
    actions: &mut ScreenActions,
    row: RowId,
    stop: u32,
) {
    if let Some(amount) = amount_of(row) {
        if let Some((min, _, step)) = model.remote.u32_range(amount.id) {
            let value = min.saturating_add(stop.saturating_mul(step.max(1)));
            model.remote.edit(amount.id, SettingValue::U32(value));
        }
        return;
    }
    match row {
        RowId::ScreenSize => {
            let (min, max) = snail_openxr_client::DESKTOP_WIDTH_RANGE;
            model.desktop.layout.width_m = stop_value(stop, min, max, 0.1);
            actions.desktop_layout_changed = true;
        }
        RowId::ScreenDistance => {
            let (min, max) = snail_openxr_client::DESKTOP_DISTANCE_RANGE;
            model.desktop.layout.distance_m = stop_value(stop, min, max, 0.1);
            actions.desktop_layout_changed = true;
        }
        RowId::Height => {
            let height = if stop == 0 {
                0
            } else {
                HEIGHT_FROM_CM + stop - 1
            };
            model
                .remote
                .edit(SettingId::BODY_HEIGHT_CM, SettingValue::U32(height));
        }
        RowId::Part(part) => {
            let Some((mm, _)) = proportion(model, state, part) else {
                return;
            };
            if !state.part_middle.iter().any(|(other, _)| *other == part) {
                state.part_middle.push((part, mm));
            }
            let (low, _) = part_range(state, part, mm);
            let next = (low + stop as i32 * PART_STEP_MM) as i16;
            let source = if body_source(model) == 2 {
                ProportionSource::SlimeVr
            } else {
                ProportionSource::Estimated
            };
            state.sent_part = Some((source, part, next));
            state.part_unsent = true;
        }
        RowId::ClipLength => {
            model
                .remote
                .edit(SettingId::CLIP_SECONDS, SettingValue::Enum(stop as u8));
        }
        RowId::Brightness => {
            model.brightness = stop_value(
                stop,
                Brightness::MIN_PERCENT,
                Brightness::MAX_PERCENT,
                Brightness::STEP_PERCENT,
            );
            actions.brightness_changed = true;
        }
        RowId::WindowWidth | RowId::WindowDistance | RowId::WindowHeight => {
            let (min, max) = window_limits(row);
            let offset = i16::try_from(stop)
                .unwrap_or(i16::MAX)
                .saturating_mul(i16::from(PassthroughSettings::WINDOW_STEP));
            let value = min.saturating_add(offset).clamp(min, max);
            let room = &mut model.passthrough;
            match row {
                RowId::WindowWidth => room.window_width_cm = value as u8,
                RowId::WindowDistance => room.window_distance_cm = value as u8,
                _ => room.window_height_deg = value as i8,
            }
            actions.passthrough_changed = true;
        }
        RowId::PassthroughMix => {
            let offset = u8::try_from(stop)
                .unwrap_or(u8::MAX)
                .saturating_mul(PassthroughSettings::MIX_STEP);
            model.passthrough.mix_percent = PassthroughSettings::MIN_MIX
                .saturating_add(offset)
                .min(PassthroughSettings::MAX_MIX);
            actions.passthrough_changed = true;
        }
        RowId::WireframeEdge => {
            let offset = u8::try_from(stop)
                .unwrap_or(u8::MAX)
                .saturating_mul(PassthroughSettings::WIREFRAME_STEP);
            model.passthrough.wireframe_edge_percent = PassthroughSettings::MIN_WIREFRAME_EDGE
                .saturating_add(offset)
                .min(PassthroughSettings::MAX_WIREFRAME_EDGE);
            actions.passthrough_changed = true;
        }
        RowId::WireframeSquares => {
            model.passthrough.wireframe_squares_percent = u8::try_from(stop)
                .unwrap_or(u8::MAX)
                .saturating_mul(PassthroughSettings::WIREFRAME_STEP)
                .min(PassthroughSettings::MAX_WIREFRAME_SQUARES);
            actions.passthrough_changed = true;
        }
        RowId::WireframeBg => {
            let offset = u8::try_from(stop)
                .unwrap_or(u8::MAX)
                .saturating_mul(PassthroughSettings::WIREFRAME_STEP);
            model.passthrough.wireframe_bg_percent = PassthroughSettings::MIN_WIREFRAME_BG
                .saturating_add(offset)
                .min(PassthroughSettings::MAX_WIREFRAME_BG);
            actions.passthrough_changed = true;
        }
        RowId::MenuHold => {
            let (min, max) = (MenuHold::MIN_SECONDS, MenuHold::MAX_SECONDS);
            model.hold_seconds = stop_value(stop, min, max, 0.5);
            actions.hold_changed = true;
        }
        RowId::SleepBrightness => {
            model.sleep.brightness_percent = (SLEEP_BRIGHTNESS.0 + stop) as u8;
            actions.sleep_changed = true;
        }
        RowId::SleepFps => {
            let (from, step, free) = SLEEP_FPS;
            model.sleep.fps_cap = (stop < free)
                .then(|| FpsCap::new((from + stop * step) as u16))
                .flatten();
            actions.sleep_changed = true;
        }
        RowId::DwellDelay => {
            let (from, step, _) = DWELL_MS;
            model.keyboard_dwell_ms = (from + stop * step) as u16;
            actions.dwell_changed = true;
        }
        RowId::SleepScale => {
            model.sleep.scale_percent = (SLEEP_SCALE.0 + stop * 5) as u16;
            actions.sleep_changed = true;
        }
        RowId::SpaceDrag => {
            let (min, max, step) = model
                .remote
                .u32_range(SettingId::SPACE_DRAG_SPEED_PERCENT)
                .unwrap_or((100, 1000, 50));
            let value = min
                .saturating_add(stop.saturating_mul(step.max(1)))
                .min(max);
            model.remote.edit(
                SettingId::SPACE_DRAG_SPEED_PERCENT,
                SettingValue::U32(value),
            );
        }
        _ => {}
    }
}

fn set_choice(
    model: &mut MenuModel,
    state: &mut ArpaState,
    actions: &mut ScreenActions,
    row: RowId,
    choice: usize,
) {
    if let Some((id, _, first)) = list_of(row, Language::English) {
        let value = match row {
            RowId::Resample => RESAMPLE_VALUES[choice.min(1)],
            _ => choice as u8 + first,
        };
        if model.remote.edit(id, SettingValue::Enum(value)) && row == RowId::Source {
            actions.source_picked = Some(value);
        }
        return;
    }
    match row {
        RowId::Quality => {
            model.remote.apply_preset(choice);
        }
        RowId::Refresh => {
            if let Some(&hz) = model.display_refresh.supported().get(choice) {
                actions.refresh_hz = Some(hz);
                model.display_refresh.current_hz = hz;
            }
        }
        RowId::ColorSpace => {
            model.compositor.color_space = choice as u8;
            actions.compositor_changed = true;
        }
        RowId::Optics => {
            model.optics = choice;
            actions.optics_changed = true;
        }
        RowId::Monitor => {
            actions.desktop_source = model.desktop.view.monitors.get(choice).map(|m| m.id);
        }
        RowId::ResetDelay => state.reset_delay = choice as u8,
        RowId::WatchMode => {
            model.watch_mode = choice;
            actions.watch_changed = true;
        }
        RowId::PassthroughMode => {
            if let Some(mode) = RoomMode::ALL.get(choice) {
                model.passthrough.mode = *mode;
                actions.passthrough_changed = true;
            }
        }
        RowId::WireframeShow => {
            model.passthrough.wireframe_near_only = choice == 1;
            actions.passthrough_changed = true;
        }
        RowId::WireframeColor => {
            if let Some(color) = WireframeColor::ALL.get(choice) {
                model.passthrough.wireframe_color = *color;
                actions.passthrough_changed = true;
            }
        }
        RowId::WatchHand => {
            model.watch_hand = choice;
            actions.watch_changed = true;
        }
        RowId::Clock => {
            model.clock = choice;
            actions.watch_changed = true;
        }
        RowId::WatchLayout => {
            model.watch_layout = choice;
            actions.watch_changed = true;
        }
        RowId::GlassBlur => {
            model.glass_blur = choice == 1;
            actions.glass_blur_changed = true;
        }
        _ => {}
    }
}

fn set_flag(model: &mut MenuModel, actions: &mut ScreenActions, row: RowId, on: bool) {
    if let Some(id) = flag_of(row) {
        model.remote.edit(id, SettingValue::Bool(on));
        return;
    }
    match row {
        RowId::AutoConnect => {
            model.connect.autoconnect = on;
            actions.autoconnect_changed = true;
        }
        RowId::ScreenCurved => {
            model.desktop.layout.curved = on;
            actions.desktop_layout_changed = true;
        }
        RowId::CompositorFilter => {
            model.compositor.sharpen = on;
            actions.compositor_changed = true;
        }
        RowId::SinglePass => {
            model.compositor.single_pass = on;
            actions.compositor_changed = true;
        }
        RowId::WireframeLowLight => {
            model.passthrough.wireframe_low_light = on;
            actions.passthrough_changed = true;
        }
        RowId::PauseTracking => actions.tracking = Some(TrackingRequest::SlimePause(on)),
        RowId::SpaceDrag => {
            model.space_drag = on;
            actions.space_drag_changed = true;
        }
        RowId::ZenMode => {
            model.zen_enabled = on;
            actions.zen_enabled_changed = true;
        }
        RowId::Haptics => {
            model.haptics = on;
            actions.haptics_changed = true;
        }
        RowId::Dwell => {
            model.keyboard_dwell = on;
            actions.dwell_changed = true;
        }
        RowId::ReduceMotion => {
            model.reduce_motion = on;
            actions.motion_changed = true;
        }
        RowId::WorkspaceDock => {
            model.workspace_dock = on;
            actions.workspace_dock_changed = true;
        }
        RowId::GamesOnConnect => {
            model.games_on_connect = on;
            actions.games_on_connect_changed = true;
        }
        RowId::WorkspaceDockDwell => {
            model.workspace_dock_dwell = on;
            actions.workspace_dock_dwell_changed = true;
        }
        RowId::GamepadMode => {
            model.gamepad_mode = on;
            actions.gamepad_mode_changed = true;
        }
        _ => {}
    }
}

fn press(model: &mut MenuModel, state: &mut ArpaState, actions: &mut ScreenActions, row: RowId) {
    match row {
        RowId::Server(index) => {
            let server = model.connect.servers.get(usize::from(index));
            actions.connect = server
                .filter(|server| model.connect.target != Some(server.endpoints))
                .map(|server| ConnectRequest {
                    endpoints: server.endpoints,
                    server_id: Some(server.server_id),
                });
        }
        RowId::MorePcs => {
            let each = pc_rows(model) - 1;
            let next = state.first_server + each;
            state.first_server = if next < model.connect.servers.len() {
                next
            } else {
                0
            };
        }
        RowId::Session => {
            if model.connect.target.is_some() {
                actions.disconnect = true;
            } else if let Some(endpoints) = model.connect.remembered {
                actions.connect = Some(ConnectRequest {
                    endpoints,
                    server_id: model.connect.remembered_id,
                });
            }
        }
        RowId::ManualIp => {
            model.connect.manual = Some(String::new());
            model.connect.manual_invalid = false;
        }
        RowId::UsbCable => {
            actions.connect = Some(model.connect.usb_request());
        }
        RowId::Pairing => {
            if model.pairing.view.phase.needs_attention() {
                model.pairing.dismissed = false;
            } else if std::mem::take(&mut model.pairing.confirm_forget) {
                actions.pairing = Some(PairingCommand::Forget);
            } else {
                model.pairing.confirm_forget = true;
            }
        }
        RowId::InVr => {
            actions.toggle_vr_desktop = true;
            actions.close = true;
        }
        RowId::Recenter => actions.desktop_recenter = true,
        RowId::ControllerTour => actions.controller_tour = true,
        RowId::Keyboard => {
            actions.toggle_keyboard = true;
            actions.close = true;
        }
        RowId::Calibrate => actions.body_calibrate = true,
        RowId::Floor => actions.body_request = Some(BodyRequest::RecenterFloor),
        RowId::Feet => actions.body_request = Some(BodyRequest::ResetFeet),
        RowId::MetaReset => actions.meta_body_reset = true,
        RowId::SlimeReset(kind) => {
            let delay = usize::from(state.reset_delay).min(RESET_DELAYS.len() - 1);
            actions.tracking = Some(TrackingRequest::SlimeReset {
                kind: slime_reset(kind),
                delay_s: RESET_DELAYS[delay],
            });
        }
        RowId::ResetMeasures => {
            let source = if body_source(model) == 2 {
                ProportionSource::SlimeVr
            } else {
                ProportionSource::Estimated
            };
            state.sent_part = None;
            state.part_middle.clear();
            actions.tracking = Some(TrackingRequest::ProportionsReset(source));
        }
        RowId::SaveClip => actions.save_clip = true,
        RowId::SleepMode => {
            actions.sleep_toggle = true;
            // To sleep without the menu in front; it comes back with B.
            actions.close = !model.night.running();
        }
        RowId::Alarm => state.alarms_open = Some(0),
        RowId::Language => state.languages_open = Some(languages::page_of(model.language)),
        _ => {}
    }
}

/// Asks for the proportions when a page of measures opens.
pub(crate) fn opened(model: &MenuModel, page: &Page, actions: &mut ScreenActions) {
    if page.rows.iter().any(|row| matches!(row, RowId::Part(_))) && remote_away(model).is_none() {
        let source = if body_source(model) == 2 {
            ProportionSource::SlimeVr
        } else {
            ProportionSource::Estimated
        };
        actions.tracking = Some(TrackingRequest::ProportionsGet(source));
    }
}

/// The PC, the latency and the pictures per second for the header.
pub(crate) fn status(model: &MenuModel, language: Language) -> Vec<(String, bool)> {
    let connected = established(&model.status) && model.connect.target.is_some();
    let Some(endpoints) = model.connect.target.filter(|_| connected) else {
        let view = describe(&model.status);
        let text = match (&model.status, view.tone) {
            (MenuStatus::Connection(_), Tone::Neutral) if model.connect.target.is_some() => {
                TextId::StateConnecting
            }
            (_, Tone::Warning) if model.connect.target.is_some() => TextId::NotConnected,
            _ => TextId::ArpaNoPc,
        };
        return vec![(text.text(language).to_owned(), true)];
    };
    let name = model.connect.name_of(endpoints).map_or_else(
        || endpoints.control.ip().to_string(),
        std::borrow::ToOwned::to_owned,
    );
    let mut items = vec![(name, false)];
    let stats = &model.stats;
    if stats.resolution.is_some() {
        if let Some((ms, _)) = stats.latency_ms {
            items.push((format!("{ms:.0} ms"), ms > BAD_LATENCY_MS));
        }
        if let Some(fps) = stats.frames_per_second {
            let floor = model.display_refresh.current_hz.max(60.0) - REFRESH_SLACK;
            items.push((format!("{fps:.0} fps"), fps < floor));
        }
    }
    items
}
