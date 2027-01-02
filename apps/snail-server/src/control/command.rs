//! Typed operator commands and the stdin text grammar.
//!
//! Every way of changing the stream (stdin today, the Quest menu over the
//! control channel in v0.7) becomes a [`ControlCommand`] and goes through the
//! same applier, so the rules and messages are identical.

use std::path::PathBuf;

use crate::frame_host::{HsaaRecordAction, JitterAction, SswRecordAction};
use crate::hsaa_record::{HsaaRecordRequest, DEFAULT_HSAA_RECORD_SECONDS};
use crate::ssw_record::{SswRecordRequest, DEFAULT_SSW_RECORD_SECONDS};
use snail_local_ipc::JitterMode;

use super::settings::{
    offered_resample, parse_mbps, parse_resample, resample_name, CodecPreference, ServerSettings,
    SettingChange, SettingKey, SettingValue, SswEstimator, BODY_SIT_MODE_OPTIONS,
    BODY_TRACKING_OPTIONS, RESAMPLE_OPTIONS,
};
use crate::ssw_send::SswMode;

/// One operator request.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ControlCommand {
    /// Apply these changes together: at most one stream restart, and the
    /// Auto-DRS bounds are checked after the whole batch.
    Set(Vec<SettingChange>),
    /// Print the stream state and telemetry.
    Status,
    /// The same state as one line of JSON (`ctl status --json`): readiness, headset, monitors
    /// and stream, for the desktop app. The pairing code is never in it.
    StatusJson,
    /// Print every setting with its range.
    Settings,
    /// The same list as one line of JSON (`ctl settings --json`), for the desktop app.
    SettingsJson,
    /// Write the current settings to `server.conf`.
    Save,
    /// Print the command list.
    Help,
    /// End the session cleanly and stop the server.
    Quit,
    /// Start, stop or report the SSW frame recorder.
    SswRecord(SswRecordAction),
    /// Start, stop or report the HSAA raw stereo eye recorder.
    HsaaRecord(HsaaRecordAction),
    /// Turn the per-frame byte budget on or off (`None` prints its state).
    FrameBudget(Option<bool>),
    /// Turn fine colour (VQ-2) on or off.
    FineChroma(bool),
    /// `ssw-depth on|off`: motion fields with depth (SSW V2).
    SswDepth(bool),
    /// `ssw-hands on|off`: hands that follow the controllers in those fields (SSW V4).
    SswHands(bool),
    /// `late-frames on|off`: send game frames after their display time.
    LateFrames(bool),
    /// Inspect or toggle HSAA-1 sub-pixel jitter (`off | projection | rotation`).
    Jitter(JitterAction),
    /// Write the clip replay buffer to a file (RFC-0010).
    ClipSave,
    /// The last VR games played and how the last launch went.
    Games,
    /// Open one of those games in VR, by its Steam app id.
    LaunchGame(u32),
    /// Estimated body trackers: calibrate, reset or report.
    Body(BodyAction),
    /// Start or stop recording the body estimator input for `body-lab`.
    BodyRecord(BodyRecordAction),
}

/// `body record`: what to do with the body input recorder.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum BodyRecordAction {
    /// Record into this file (it must not exist yet).
    Start(PathBuf),
    Stop,
}

/// One-shot body tracking actions (the same as the Quest menu buttons).
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BodyAction {
    /// Stand straight and look ahead for a second: measures height and facing.
    Calibrate,
    /// Set the floor from the lower controller resting on the ground.
    RecenterFloor,
    /// Put the feet back under the body.
    ResetFeet,
    /// Print the body tracking state.
    Status,
}

/// Stdin command reference, printed by `help`.
pub const COMMAND_HELP: &str = "\
commands:
  r <w> <h> [hz] [bps]      resize the stream per eye (new StreamStart + IDR)
  bitrate <mbps>            target bitrate, 1..500 (over 250 only on USB)
  abr on|off                adaptive bitrate
  scale <pct>               manual render scale, 20..150 (turns Auto-DRS off)
  drs on|off                automatic render scale
  drs <min%> <max%>         Auto-DRS bounds, 20..150
  resample lanczos|hsaa
  set foveated_encoding 0..80 (percent, in steps of 5)
  budget [on|off]           bytes per frame from the game's real fps, capped by the headset's
                            decode time (on by default; not saved)
  chroma fine|off           small coloured lights and edges closer to the game (on by
                            default; not saved)
  jitter [off|projection|rotation]   HSAA sub-pixel jitter mode (default off)
  hsaa_jitter <on|off>      same, on = projection (also `hsaa_jitter=` in server.conf)
  codec auto|avc|hevc       used the next time the server starts
  set <name> <value>        any setting by its server.conf name
  settings [--json]         list settings, ranges and how they apply (--json: one JSON line)
  save                      write the settings to server.conf
  status [--json]           stream state and telemetry (--json: one JSON line for apps)
  ssw off|auto|locked-half|adaptive   synchronous spacewarp mode (fields need an SSW_V1 headset)
  ssw-depth on|off          fields with depth: walls and furniture follow the real head
                            (on by default; not saved; needs an SSW_DEPTH_V1 headset)
  ssw-hands on|off          your hands follow the real controllers between frames
                            (on by default; not saved; needs an SSW_HANDS_V1 headset)
  ssw-reflex2 on|off        Reflex-2 SSW: V3 depth-cut/inpainting, unified late-warp on real
                            & SSW frames, and local stick-turn warp (on by default)
  ssw-reflex2-hands <0..100>  how much your hands follow the controllers with it, in per cent
                            (saved; 0 = only the head, 100 by default)
  phase-sync on|off         have frames ready just before the headset picks one (saved; off by default)
  late-frames on|off        send the frames of a lagging game even when they are late
                            (on by default; not saved)
  audio on|off|<0..150>     PC -> headset audio streaming or volume percent (snailXR (Audio))
  mic on|off|<0..200>       headset -> PC microphone uplink or gain percent (snailXR (Microphone))
  ssw-record <dir> [s] [delay]  record s seconds (default 10) of the stream for ssw-lab,
                            starting delay seconds after the next game frame
  ssw-record [stop]         recording progress, or end it early
  hsaa-record <dir> [s] [delay]  record s seconds (default 5) of raw eyes for hsaa-lab,
                            starting delay seconds after the next game frame
  hsaa-record [stop]        HSAA recording progress, or end it early
  fbt off|3|6|8             estimated full-body trackers (6 = waist, feet, knees, chest)
  tracking off|estimated|slimevr   who feeds the body trackers (saved in tracking.conf)
  body calibrate|floor|reset|status   stand straight to calibrate; floor = lower controller
                            on the ground; reset = feet back under the body
  body record [file]|stop   record headset+controllers and body events for body-lab replay
                            (default file: body-<unix time>.rec in the current directory)
  clips on|off              clip replay buffer (off by default; RAM only)
  clip save                 write the last clip to ~/Videos/SnailXR
  clip <seconds>            clip length: 10 15 20 30 45 60 90 120 180 240 300 (30 recommended)
  mirror on|off             OBS mirror socket (off by default)
  games                     the last VR games played (Steam), as the headset gets them
  launch <app id>           open one of them in VR
  help                      this list
  quit                      end the session cleanly and stop the server";

/// stdin is not a shell: `~/x` would otherwise create a directory named `~`.
fn expand_home(path: &str, home: Option<std::ffi::OsString>) -> PathBuf {
    match (path.strip_prefix("~/"), home) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(path),
    }
}

/// Parses one stdin line. `Ok(None)` for a blank line.
pub fn parse_command(line: &str) -> Result<Option<ControlCommand>, String> {
    let words: Vec<&str> = line.split_whitespace().collect();
    let Some((&verb, args)) = words.split_first() else {
        return Ok(None);
    };
    let set = |changes: Vec<SettingChange>| Ok(Some(ControlCommand::Set(changes)));
    let one = |key: SettingKey, text: Option<&&str>| -> Result<Option<ControlCommand>, String> {
        let text = text.ok_or_else(|| format!("{verb}: missing value"))?;
        let value = parse_value(key, text).ok_or_else(|| invalid(key, text))?;
        set(vec![SettingChange::new(key, value)])
    };
    match (verb, args) {
        ("r", [width, height, rest @ ..]) if rest.len() <= 2 => {
            let mut changes = vec![
                u32_change(SettingKey::EyeWidth, width)?,
                u32_change(SettingKey::EyeHeight, height)?,
            ];
            if let Some(hz) = rest.first() {
                changes.push(u32_change(SettingKey::RefreshHz, hz)?);
            }
            if let Some(bps) = rest.get(1) {
                let bps: u32 = bps
                    .parse()
                    .map_err(|_| format!("r: invalid bitrate '{bps}' (bits per second)"))?;
                changes.push(SettingChange::new(
                    SettingKey::BitrateKbps,
                    SettingValue::U32(bps / 1_000),
                ));
            }
            set(changes)
        }
        ("r", _) => Err("usage: r <w> <h> [hz] [bps]".to_owned()),
        ("bitrate", [_]) => one(SettingKey::BitrateKbps, args.first()),
        ("abr", [_]) => one(SettingKey::Abr, args.first()),
        ("scale", [_]) => one(SettingKey::RenderScalePercent, args.first()),
        ("drs", [_]) => one(SettingKey::AutoDrs, args.first()),
        ("drs", [min, max]) => set(vec![
            u32_change(SettingKey::DrsMinPercent, min)?,
            u32_change(SettingKey::DrsMaxPercent, max)?,
        ]),
        ("resample", [_]) => one(SettingKey::Resample, args.first()),
        ("sharpness", [_]) => one(SettingKey::SharpnessPercent, args.first()),
        ("codec", [_]) => one(SettingKey::Codec, args.first()),
        ("ssw", [_]) => one(SettingKey::SswMode, args.first()),
        ("fbt", [_]) => one(SettingKey::BodyTracking, args.first()),
        ("tracking", [_]) => one(SettingKey::BodySource, args.first()),
        ("body", ["record"]) => {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            Ok(Some(ControlCommand::BodyRecord(BodyRecordAction::Start(
                PathBuf::from(format!("body-{secs}.rec")),
            ))))
        }
        ("body", ["record", "stop"]) => {
            Ok(Some(ControlCommand::BodyRecord(BodyRecordAction::Stop)))
        }
        ("body", ["record", file]) => Ok(Some(ControlCommand::BodyRecord(
            BodyRecordAction::Start(expand_home(file, std::env::var_os("HOME"))),
        ))),
        ("body", [action]) => Ok(Some(ControlCommand::Body(match *action {
            "calibrate" | "cal" => BodyAction::Calibrate,
            "floor" => BodyAction::RecenterFloor,
            "reset" => BodyAction::ResetFeet,
            "status" => BodyAction::Status,
            other => {
                return Err(format!(
                    "body: unknown action '{other}' (calibrate, floor, reset, status, record)"
                ))
            }
        }))),
        ("audio", [arg]) => match arg.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" => set(vec![SettingChange::new(
                SettingKey::AudioEnabled,
                SettingValue::Bool(true),
            )]),
            "off" | "false" | "no" => set(vec![SettingChange::new(
                SettingKey::AudioEnabled,
                SettingValue::Bool(false),
            )]),
            _ => one(SettingKey::AudioVolumePercent, Some(arg)),
        },
        ("mic", [arg]) => match arg.to_ascii_lowercase().as_str() {
            "on" | "true" | "yes" => set(vec![SettingChange::new(
                SettingKey::MicEnabled,
                SettingValue::Bool(true),
            )]),
            "off" | "false" | "no" => set(vec![SettingChange::new(
                SettingKey::MicEnabled,
                SettingValue::Bool(false),
            )]),
            _ => one(SettingKey::MicGainPercent, Some(arg)),
        },
        ("set", [name, value]) => {
            let key = SettingKey::from_name(name)
                .ok_or_else(|| format!("set: unknown setting '{name}' (see 'settings')"))?;
            one(key, Some(value))
        }
        ("clips", [_]) => one(SettingKey::ClipsEnabled, args.first()),
        ("clip", ["save"]) => Ok(Some(ControlCommand::ClipSave)),
        ("games", []) => Ok(Some(ControlCommand::Games)),
        ("launch", [app_id]) => app_id
            .parse()
            .map(|app_id| Some(ControlCommand::LaunchGame(app_id)))
            .map_err(|_| format!("launch: '{app_id}' is not a Steam app id (see 'games')")),
        ("clip", [_]) => one(SettingKey::ClipSeconds, args.first()),
        ("mirror", [_]) => one(SettingKey::MirrorEnabled, args.first()),
        ("settings", []) => Ok(Some(ControlCommand::Settings)),
        ("settings", ["--json" | "json"]) => Ok(Some(ControlCommand::SettingsJson)),
        ("status", []) => Ok(Some(ControlCommand::Status)),
        ("status", ["--json" | "json"]) => Ok(Some(ControlCommand::StatusJson)),
        ("save", []) => Ok(Some(ControlCommand::Save)),
        ("help" | "?", []) => Ok(Some(ControlCommand::Help)),
        ("quit" | "exit", []) => Ok(Some(ControlCommand::Quit)),
        ("ssw-record", []) => Ok(Some(ControlCommand::SswRecord(SswRecordAction::Status))),
        ("ssw-record", ["stop"]) => Ok(Some(ControlCommand::SswRecord(SswRecordAction::Stop))),
        ("hsaa-record", []) => Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Status))),
        ("hsaa-record", ["stop"]) => Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Stop))),
        ("budget", [] | ["status"]) => Ok(Some(ControlCommand::FrameBudget(None))),
        ("budget", ["on"]) => Ok(Some(ControlCommand::FrameBudget(Some(true)))),
        ("budget", ["off"]) => Ok(Some(ControlCommand::FrameBudget(Some(false)))),
        ("chroma", ["fine" | "on"]) => Ok(Some(ControlCommand::FineChroma(true))),
        ("ssw-depth", ["on"]) => Ok(Some(ControlCommand::SswDepth(true))),
        ("ssw-depth", ["off"]) => Ok(Some(ControlCommand::SswDepth(false))),
        ("ssw-hands", ["on"]) => Ok(Some(ControlCommand::SswHands(true))),
        ("ssw-hands", ["off"]) => Ok(Some(ControlCommand::SswHands(false))),
        ("ssw-reflex2", [_]) => one(SettingKey::SswReflex2, args.first()),
        ("ssw-reflex2-hands", [_]) => one(SettingKey::SswReflex2Hands, args.first()),
        ("space-drag-speed", [_]) => one(SettingKey::SpaceDragSpeedPercent, args.first()),
        ("phase-sync", [_]) => one(SettingKey::PhaseSync, args.first()),
        ("late-frames", ["on"]) => Ok(Some(ControlCommand::LateFrames(true))),
        ("late-frames", ["off"]) => Ok(Some(ControlCommand::LateFrames(false))),
        ("chroma", ["off"]) => Ok(Some(ControlCommand::FineChroma(false))),
        ("jitter", []) | ("jitter", ["status"]) => {
            Ok(Some(ControlCommand::Jitter(JitterAction::Status)))
        }
        // Same switch under the name of the `server.conf` key.
        ("hsaa_jitter", ["on"]) => Ok(Some(ControlCommand::Jitter(JitterAction::Set(
            JitterMode::Projection,
        )))),
        ("hsaa_jitter", ["off"]) => Ok(Some(ControlCommand::Jitter(JitterAction::Set(
            JitterMode::Off,
        )))),
        ("jitter", [mode]) => {
            let parsed = JitterMode::parse(mode).ok_or_else(|| {
                format!("jitter: invalid mode '{mode}' (expected off, projection, or rotation)")
            })?;
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(parsed))))
        }
        ("ssw-record", [dir, rest @ ..]) if rest.len() <= 2 => {
            let number = |text: Option<&&str>, default: u32, what: &str| {
                text.map_or(Ok(default), |t| {
                    t.parse::<u32>()
                        .map_err(|_| format!("ssw-record: invalid {what} '{t}'"))
                })
            };
            let request = SswRecordRequest {
                dir: expand_home(dir, std::env::var_os("HOME")),
                seconds: number(rest.first(), DEFAULT_SSW_RECORD_SECONDS, "seconds")?,
                delay_seconds: number(rest.get(1), 0, "delay")?,
            };
            request.validate()?;
            Ok(Some(ControlCommand::SswRecord(SswRecordAction::Start(
                request,
            ))))
        }
        ("hsaa-record", [dir, rest @ ..]) if rest.len() <= 2 => {
            let number = |text: Option<&&str>, default: u32, what: &str| {
                text.map_or(Ok(default), |t| {
                    t.parse::<u32>()
                        .map_err(|_| format!("hsaa-record: invalid {what} '{t}'"))
                })
            };
            let request = HsaaRecordRequest {
                dir: expand_home(dir, std::env::var_os("HOME")),
                seconds: number(rest.first(), DEFAULT_HSAA_RECORD_SECONDS, "seconds")?,
                delay_seconds: number(rest.get(1), 0, "delay")?,
            };
            request.validate()?;
            Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Start(
                request,
            ))))
        }
        (
            "bitrate" | "abr" | "scale" | "drs" | "resample" | "budget" | "chroma" | "jitter"
            | "codec" | "ssw" | "ssw-depth" | "ssw-hands" | "ssw-reflex2" | "ssw-reflex2-hands"
            | "space-drag-speed" | "phase-sync" | "late-frames" | "audio" | "mic" | "set"
            | "settings" | "status" | "save" | "help" | "quit" | "exit" | "ssw-record"
            | "hsaa-record" | "fbt" | "tracking" | "body" | "clips" | "clip" | "mirror" | "games"
            | "launch",
            _,
        ) => Err(format!("{verb}: wrong number of arguments (see 'help')")),
        _ => Err(format!("unknown command '{verb}' (see 'help')")),
    }
}

fn u32_change(key: SettingKey, text: &str) -> Result<SettingChange, String> {
    parse_value(key, text)
        .map(|value| SettingChange::new(key, value))
        .ok_or_else(|| invalid(key, text))
}

fn invalid(key: SettingKey, text: &str) -> String {
    let expected = match key {
        SettingKey::BitrateKbps => "Mbps, e.g. 50 or 37.5".to_owned(),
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
        | SettingKey::PhaseSync => "on or off".to_owned(),
        SettingKey::BodyMetaSupervisor => super::settings::BODY_META_SUPERVISOR_OPTIONS.join(", "),
        SettingKey::BodyMetaLegLock => super::settings::BODY_META_LEG_LOCK_OPTIONS.join(", "),
        SettingKey::BodyProfile => super::settings::BODY_PROFILE_OPTIONS.join(", "),
        SettingKey::BodyFloorStanding | SettingKey::BodyFloorSeated => {
            "-50..150 cm over the tracking floor".to_owned()
        }
        SettingKey::BodySource => super::settings::BODY_SOURCE_OPTIONS.join(", "),
        SettingKey::ClipSeconds => super::settings::CLIP_SECONDS_NAMES.join(", "),
        SettingKey::ClipQuality => super::settings::CLIP_QUALITY_OPTIONS.join(", "),
        SettingKey::SpectatorResolution => super::settings::SPECTATOR_RESOLUTION_OPTIONS.join(", "),
        SettingKey::SpectatorView => super::settings::SPECTATOR_VIEW_OPTIONS.join(", "),
        SettingKey::ClipCodec => super::settings::CLIP_CODEC_OPTIONS.join(", "),
        SettingKey::Codec => CodecPreference::OPTIONS.join(", "),
        SettingKey::Resample => "lanczos, hsaa".to_owned(),
        SettingKey::SswReflex2Hands => "0 to 100 %, in steps of 5".to_owned(),
        SettingKey::SpaceDragSpeedPercent => {
            "100 to 1000 % (1.0x to 10.0x), in steps of 50".to_owned()
        }
        SettingKey::FoveationPercent => "0 (off) to 80 %, in steps of 5".to_owned(),
        SettingKey::BodyTracking => BODY_TRACKING_OPTIONS.join(", "),
        SettingKey::BodySitMode => BODY_SIT_MODE_OPTIONS.join(", "),
        SettingKey::BodyHeightCm => "0 (from calibration) or 120..220 cm".to_owned(),
        _ => "a whole number".to_owned(),
    };
    format!(
        "{}: invalid value '{text}' (expected {expected})",
        key.name()
    )
}

/// Parses the text form of a value of `key`, as written in `server.conf` and
/// on stdin. Range checks happen later, in the applier.
pub fn parse_value(key: SettingKey, text: &str) -> Option<SettingValue> {
    match key {
        SettingKey::BitrateKbps | SettingKey::DesktopBitrateKbps => {
            parse_mbps(text).map(SettingValue::U32)
        }
        SettingKey::DesktopResolution => super::settings::DESKTOP_RESOLUTION_OPTIONS
            .iter()
            .position(|name| *name == text)
            .and_then(|index| u8::try_from(index).ok())
            .map(SettingValue::Choice),
        SettingKey::RenderScalePercent
        | SettingKey::DrsMinPercent
        | SettingKey::DrsMaxPercent
        | SettingKey::AudioVolumePercent
        | SettingKey::MicGainPercent
        | SettingKey::BodySmoothingPercent
        | SettingKey::BodyStepLengthPercent
        | SettingKey::SharpnessPercent => {
            let digits = text.strip_suffix('%').unwrap_or(text);
            digits.parse().ok().map(SettingValue::U32)
        }
        SettingKey::SleepScalePercent | SettingKey::SleepFpsCap => match text {
            "off" => Some(SettingValue::U32(0)),
            _ => text
                .trim_end_matches(['%', ' '])
                .parse()
                .ok()
                .map(SettingValue::U32),
        },
        SettingKey::BodyHeightCm => match text {
            "auto" => Some(SettingValue::U32(0)),
            _ => text
                .strip_suffix("cm")
                .unwrap_or(text)
                .trim()
                .parse()
                .ok()
                .map(SettingValue::U32),
        },
        SettingKey::BodyTracking => {
            let text = match text {
                "on" => "6",
                "0" => "off",
                other => other,
            };
            BODY_TRACKING_OPTIONS
                .iter()
                .position(|name| *name == text)
                .and_then(|index| u8::try_from(index).ok())
                .map(SettingValue::Choice)
        }
        SettingKey::BodySitMode => BODY_SIT_MODE_OPTIONS
            .iter()
            .position(|name| *name == text)
            .and_then(|index| u8::try_from(index).ok())
            .map(SettingValue::Choice),
        SettingKey::EyeWidth | SettingKey::EyeHeight | SettingKey::RefreshHz => {
            text.parse().ok().map(SettingValue::U32)
        }
        SettingKey::ClipSeconds => choice(
            super::settings::CLIP_SECONDS_NAMES,
            text.strip_suffix('s').unwrap_or(text).trim(),
        ),
        SettingKey::ClipQuality => choice(super::settings::CLIP_QUALITY_OPTIONS, text),
        SettingKey::SpectatorResolution => {
            choice(super::settings::SPECTATOR_RESOLUTION_OPTIONS, text)
        }
        SettingKey::SpectatorView => choice(super::settings::SPECTATOR_VIEW_OPTIONS, text),
        SettingKey::ClipCodec => match text {
            "avc" => choice(super::settings::CLIP_CODEC_OPTIONS, "h264"),
            "h265" => choice(super::settings::CLIP_CODEC_OPTIONS, "hevc"),
            _ => choice(super::settings::CLIP_CODEC_OPTIONS, text),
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
        | SettingKey::PhaseSync => match text {
            "on" | "true" | "yes" | "1" => Some(SettingValue::Bool(true)),
            "off" | "false" | "no" | "0" => Some(SettingValue::Bool(false)),
            _ => None,
        },
        SettingKey::BodySource => {
            let text = match text {
                "estimado" | "estimate" => "estimated",
                "slime" | "real" => "slimevr",
                other => other,
            };
            choice(super::settings::BODY_SOURCE_OPTIONS, text)
        }
        SettingKey::BodyMetaSupervisor => {
            choice(super::settings::BODY_META_SUPERVISOR_OPTIONS, text)
        }
        SettingKey::BodyMetaLegLock => choice(super::settings::BODY_META_LEG_LOCK_OPTIONS, text),
        SettingKey::BodyProfile => choice(super::settings::BODY_PROFILE_OPTIONS, text),
        SettingKey::BodyFloorStanding | SettingKey::BodyFloorSeated => {
            let cm: f32 = text
                .strip_suffix("cm")
                .unwrap_or(text)
                .trim()
                .parse()
                .ok()?;
            (-50.0..=150.0)
                .contains(&cm)
                .then(|| super::settings::floor_to_wire((cm * 10.0).round() as i16))
                .map(SettingValue::U32)
        }
        SettingKey::Codec => {
            let codec = CodecPreference::parse(text)?;
            let index = CodecPreference::OPTIONS
                .iter()
                .position(|name| *name == codec.name())?;
            u8::try_from(index).ok().map(SettingValue::Choice)
        }
        SettingKey::Resample => {
            let name = resample_name(offered_resample(parse_resample(text)?));
            let index = RESAMPLE_OPTIONS.iter().position(|option| *option == name)?;
            u8::try_from(index).ok().map(SettingValue::Choice)
        }
        SettingKey::SswMode => SswMode::parse(text).map(|mode| SettingValue::Choice(mode.index())),
        SettingKey::SswMotionBudgetKbps => text
            .strip_suffix("kbps")
            .unwrap_or(text)
            .trim()
            .parse()
            .ok()
            .map(SettingValue::U32),
        SettingKey::SswReflex2Hands => text
            .trim_end_matches('%')
            .trim()
            .parse()
            .ok()
            .map(SettingValue::U32),
        SettingKey::SpaceDragSpeedPercent => {
            let trimmed = text.trim();
            if let Some(mult) = trimmed
                .strip_suffix('x')
                .or_else(|| trimmed.strip_suffix('X'))
                .or_else(|| trimmed.strip_suffix('×'))
            {
                mult.trim()
                    .parse::<f32>()
                    .ok()
                    .filter(|v| v.is_finite() && *v >= 0.0)
                    .map(|v| SettingValue::U32((v * 100.0).round() as u32))
            } else {
                trimmed
                    .trim_end_matches('%')
                    .trim()
                    .parse()
                    .ok()
                    .map(SettingValue::U32)
            }
        }
        SettingKey::FoveationPercent => {
            super::settings::parse_foveation(text).map(SettingValue::U32)
        }
        SettingKey::SswEstimator => SswEstimator::OPTIONS
            .iter()
            .position(|name| *name == text)
            .and_then(|index| u8::try_from(index).ok())
            .map(SettingValue::Choice),
    }
}

fn choice(options: &[&str], text: &str) -> Option<SettingValue> {
    options
        .iter()
        .position(|name| *name == text)
        .and_then(|index| u8::try_from(index).ok())
        .map(SettingValue::Choice)
}

/// Text form of the current value of `key`, readable by [`parse_value`].
pub fn format_value(settings: &ServerSettings, key: SettingKey) -> String {
    match key {
        SettingKey::BitrateKbps => super::settings::format_mbps(settings.bitrate_kbps),
        SettingKey::RenderScalePercent => settings.render_scale_percent.to_string(),
        SettingKey::EyeWidth => settings.eye_width.to_string(),
        SettingKey::EyeHeight => settings.eye_height.to_string(),
        SettingKey::RefreshHz => settings.refresh_hz.to_string(),
        SettingKey::Codec => settings.codec.name().to_owned(),
        SettingKey::Abr => super::settings::on_off(settings.abr).to_owned(),
        SettingKey::AutoDrs => super::settings::on_off(settings.auto_drs).to_owned(),
        SettingKey::DrsMinPercent => settings.drs_min_percent.to_string(),
        SettingKey::DrsMaxPercent => settings.drs_max_percent.to_string(),
        SettingKey::Resample => resample_name(settings.resample).to_owned(),
        SettingKey::SswMode => settings.ssw_mode.name().to_owned(),
        SettingKey::SswMotionBudgetKbps => settings.ssw_budget_kbps.to_string(),
        SettingKey::SswEstimator => settings.ssw_estimator.name().to_owned(),
        SettingKey::SswReflex2 => super::settings::on_off(settings.ssw_reflex2).to_owned(),
        SettingKey::PhaseSync => super::settings::on_off(settings.phase_sync).to_owned(),
        SettingKey::SswReflex2Hands => settings.ssw_reflex2_hands.to_string(),
        SettingKey::TenBitColor => super::settings::on_off(settings.ten_bit_color).to_owned(),
        SettingKey::SpaceDragSpeedPercent => settings.space_drag_speed_percent.to_string(),
        SettingKey::AudioEnabled => super::settings::on_off(settings.audio_enabled).to_owned(),
        SettingKey::AudioVolumePercent => settings.audio_volume_percent.to_string(),
        SettingKey::MicEnabled => super::settings::on_off(settings.mic_enabled).to_owned(),
        SettingKey::MicGainPercent => settings.mic_gain_percent.to_string(),
        SettingKey::DesktopResolution => settings.display(SettingKey::DesktopResolution),
        SettingKey::DesktopBitrateKbps => {
            super::settings::format_mbps(settings.desktop_bitrate_kbps)
        }
        SettingKey::BodyTracking => BODY_TRACKING_OPTIONS
            .get(usize::from(settings.body_tracking))
            .copied()
            .unwrap_or("off")
            .to_owned(),
        SettingKey::BodyHeightCm => settings.body_height_cm.to_string(),
        SettingKey::BodySmoothingPercent => settings.body_smoothing_percent.to_string(),
        SettingKey::SharpnessPercent => settings.sharpness_percent.to_string(),
        SettingKey::FoveationPercent => settings.foveation_percent.to_string(),
        SettingKey::SleepScalePercent => settings.sleep_scale_percent.to_string(),
        SettingKey::SleepFpsCap => settings.sleep_fps_cap.to_string(),
        SettingKey::BodyStepLengthPercent => settings.body_step_length_percent.to_string(),
        SettingKey::BodySitMode => settings.display(SettingKey::BodySitMode),
        SettingKey::ClipSeconds => settings.streamers.clip_window_s().to_string(),
        SettingKey::ClipsEnabled
        | SettingKey::ClipQuality
        | SettingKey::ClipMic
        | SettingKey::MirrorEnabled
        | SettingKey::SpectatorResolution
        | SettingKey::SpectatorView
        | SettingKey::ClipCodec
        | SettingKey::ControllerSafeguards
        | SettingKey::BodySource
        | SettingKey::BodyAutoReal
        | SettingKey::HandTracking
        | SettingKey::BodyMetaFidelity
        | SettingKey::BodyMetaSupervisor
        | SettingKey::BodyMetaLegLock
        | SettingKey::BodyProfile
        | SettingKey::BodyFloorStanding
        | SettingKey::BodyFloorSeated => settings.display(key),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn body_commands_and_values() {
        assert_eq!(
            parse_command("fbt 6"),
            Ok(set(&[(SettingKey::BodyTracking, SettingValue::Choice(2))]))
        );
        assert_eq!(
            parse_command("fbt off"),
            Ok(set(&[(SettingKey::BodyTracking, SettingValue::Choice(0))]))
        );
        assert_eq!(
            parse_command("tracking slimevr"),
            Ok(set(&[(SettingKey::BodySource, SettingValue::Choice(2))]))
        );
        assert_eq!(
            parse_command("set body_source estimated"),
            Ok(set(&[(SettingKey::BodySource, SettingValue::Choice(1))]))
        );
        assert_eq!(
            parse_command("set body_floor_seated 80.5cm"),
            Ok(set(&[(
                SettingKey::BodyFloorSeated,
                SettingValue::U32(1_305)
            )]))
        );
        assert_eq!(
            parse_command("set body_height_cm 172cm"),
            Ok(set(&[(SettingKey::BodyHeightCm, SettingValue::U32(172))]))
        );
        assert_eq!(
            parse_command("set body_sit_mode standing"),
            Ok(set(&[(SettingKey::BodySitMode, SettingValue::Choice(2))]))
        );
        assert_eq!(
            parse_command("body calibrate"),
            Ok(Some(ControlCommand::Body(BodyAction::Calibrate)))
        );
        assert_eq!(
            parse_command("body floor"),
            Ok(Some(ControlCommand::Body(BodyAction::RecenterFloor)))
        );
        assert!(parse_command("fbt 5").is_err());
        assert!(parse_command("body dance").is_err());
        assert_eq!(
            parse_command("body record /tmp/a.rec"),
            Ok(Some(ControlCommand::BodyRecord(BodyRecordAction::Start(
                PathBuf::from("/tmp/a.rec")
            ))))
        );
        assert_eq!(
            parse_command("body record stop"),
            Ok(Some(ControlCommand::BodyRecord(BodyRecordAction::Stop)))
        );
        assert!(matches!(
            parse_command("body record"),
            Ok(Some(ControlCommand::BodyRecord(BodyRecordAction::Start(p))))
                if p.to_string_lossy().starts_with("body-") && p.extension().is_some_and(|e| e == "rec")
        ));
        assert!(parse_command("body record a b").is_err());
        assert!(parse_command("body").is_err());
        // Every body key round-trips through server.conf text.
        let settings = ServerSettings {
            body_source: crate::body_source::BodySource::Estimated,
            body_tracking: 3,
            body_height_cm: 181,
            body_smoothing_percent: 35,
            body_step_length_percent: 120,
            body_sit_mode: 1,
            ..ServerSettings::default()
        };
        for key in [
            SettingKey::BodyTracking,
            SettingKey::BodyHeightCm,
            SettingKey::BodySmoothingPercent,
            SettingKey::BodyStepLengthPercent,
            SettingKey::BodySitMode,
        ] {
            let text = format_value(&settings, key);
            assert_eq!(
                parse_value(key, &text),
                Some(settings.value(key)),
                "{key:?}"
            );
        }
    }

    #[test]
    fn ssw_mode_command_and_values() {
        assert_eq!(
            parse_command("ssw auto"),
            Ok(set(&[(SettingKey::SswMode, SettingValue::Choice(1))]))
        );
        assert_eq!(
            parse_command("set ssw_budget_kbps 3000"),
            Ok(set(&[(
                SettingKey::SswMotionBudgetKbps,
                SettingValue::U32(3_000)
            )]))
        );
        assert!(parse_command("ssw sometimes").is_err());
        for (text, on) in [("ssw-depth on", true), ("ssw-depth off", false)] {
            assert_eq!(parse_command(text), Ok(Some(ControlCommand::SswDepth(on))));
        }
        assert!(parse_command("ssw-depth").is_err());
        for (text, on) in [("ssw-hands on", true), ("ssw-hands off", false)] {
            assert_eq!(parse_command(text), Ok(Some(ControlCommand::SswHands(on))));
        }
        assert!(parse_command("ssw-hands").is_err());
        for (text, on) in [("late-frames on", true), ("late-frames off", false)] {
            assert_eq!(
                parse_command(text),
                Ok(Some(ControlCommand::LateFrames(on)))
            );
        }
        assert!(parse_command("late-frames").is_err());
        for (text, on) in [("phase-sync on", true), ("phase-sync off", false)] {
            assert_eq!(
                parse_command(text),
                Ok(set(&[(SettingKey::PhaseSync, SettingValue::Bool(on))]))
            );
        }
        assert!(parse_command("phase-sync").is_err());
        for (text, on) in [("ssw-reflex2 on", true), ("ssw-reflex2 off", false)] {
            assert_eq!(
                parse_command(text),
                Ok(set(&[(SettingKey::SswReflex2, SettingValue::Bool(on))]))
            );
        }
        assert!(parse_command("ssw-reflex2").is_err());
        assert_eq!(
            parse_command("ssw-reflex2-hands 50"),
            Ok(set(&[(SettingKey::SswReflex2Hands, SettingValue::U32(50))]))
        );
        assert!(parse_command("ssw-reflex2-hands a").is_err());
        let settings = ServerSettings::default();
        for key in [
            SettingKey::SswMode,
            SettingKey::SswMotionBudgetKbps,
            SettingKey::SswEstimator,
        ] {
            let text = format_value(&settings, key);
            assert_eq!(parse_value(key, &text), Some(settings.value(key)), "{text}");
        }
    }

    #[test]
    fn ssw_record_commands() {
        let start = |dir: &str, seconds, delay_seconds| {
            Ok(Some(ControlCommand::SswRecord(SswRecordAction::Start(
                SswRecordRequest {
                    dir: PathBuf::from(dir),
                    seconds,
                    delay_seconds,
                },
            ))))
        };
        assert_eq!(
            parse_command("ssw-record /tmp/vrc"),
            start("/tmp/vrc", 10, 0)
        );
        assert_eq!(parse_command("ssw-record rec 20 30"), start("rec", 20, 30));
        assert_eq!(
            parse_command("ssw-record"),
            Ok(Some(ControlCommand::SswRecord(SswRecordAction::Status)))
        );
        assert_eq!(
            parse_command("ssw-record stop"),
            Ok(Some(ControlCommand::SswRecord(SswRecordAction::Stop)))
        );
        assert!(parse_command("ssw-record rec 0").is_err());
        assert!(parse_command("ssw-record rec 61").is_err());
        assert!(parse_command("ssw-record rec ten").is_err());
        assert!(parse_command("ssw-record a 1 2 3").is_err());
        assert_eq!(
            expand_home("~/ssw/a", Some("/home/u".into())),
            PathBuf::from("/home/u/ssw/a")
        );
        assert_eq!(expand_home("~/a", None), PathBuf::from("~/a"));
        assert_eq!(
            expand_home("rel/a", Some("/h".into())),
            PathBuf::from("rel/a")
        );
    }

    #[test]
    fn hsaa_record_commands() {
        let start = |dir: &str, seconds, delay_seconds| {
            Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Start(
                HsaaRecordRequest {
                    dir: PathBuf::from(dir),
                    seconds,
                    delay_seconds,
                },
            ))))
        };
        assert_eq!(
            parse_command("hsaa-record /tmp/hsaa"),
            start("/tmp/hsaa", DEFAULT_HSAA_RECORD_SECONDS, 0)
        );
        assert_eq!(parse_command("hsaa-record rec 10 5"), start("rec", 10, 5));
        assert_eq!(
            parse_command("hsaa-record"),
            Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Status)))
        );
        assert_eq!(
            parse_command("hsaa-record stop"),
            Ok(Some(ControlCommand::HsaaRecord(HsaaRecordAction::Stop)))
        );
        assert!(parse_command("hsaa-record /tmp/a 0").is_err());
        assert!(parse_command("hsaa-record /tmp/a 31").is_err());
    }

    fn set(changes: &[(SettingKey, SettingValue)]) -> Option<ControlCommand> {
        Some(ControlCommand::Set(
            changes
                .iter()
                .map(|&(key, value)| SettingChange::new(key, value))
                .collect(),
        ))
    }

    #[test]
    fn legacy_commands_keep_their_meaning() {
        use SettingKey::*;
        use SettingValue::*;
        assert_eq!(
            parse_command("r 1600 1792"),
            Ok(set(&[(EyeWidth, U32(1_600)), (EyeHeight, U32(1_792))]))
        );
        assert_eq!(
            parse_command("r 1600 1792 72 60000000"),
            Ok(set(&[
                (EyeWidth, U32(1_600)),
                (EyeHeight, U32(1_792)),
                (RefreshHz, U32(72)),
                (BitrateKbps, U32(60_000)),
            ]))
        );
        assert_eq!(
            parse_command("scale 85"),
            Ok(set(&[(RenderScalePercent, U32(85))]))
        );
        assert_eq!(parse_command("drs off"), Ok(set(&[(AutoDrs, Bool(false))])));
        assert_eq!(parse_command("abr on"), Ok(set(&[(Abr, Bool(true))])));
        assert_eq!(
            parse_command("bitrate 45"),
            Ok(set(&[(BitrateKbps, U32(45_000))]))
        );
        assert_eq!(parse_command("status"), Ok(Some(ControlCommand::Status)));
        assert_eq!(parse_command("games"), Ok(Some(ControlCommand::Games)));
        assert_eq!(
            parse_command("launch 438100"),
            Ok(Some(ControlCommand::LaunchGame(438_100)))
        );
        for bad in ["launch", "launch steam://x", "launch -1", "games all"] {
            assert!(parse_command(bad).is_err(), "{bad}");
        }
        assert_eq!(
            parse_command("status --json"),
            Ok(Some(ControlCommand::StatusJson))
        );
        assert_eq!(
            parse_command("status json"),
            Ok(Some(ControlCommand::StatusJson))
        );
        assert!(parse_command("status --yaml").is_err());
    }

    #[test]
    fn new_commands() {
        use SettingKey::*;
        use SettingValue::*;
        assert_eq!(
            parse_command("drs 60 110"),
            Ok(set(&[(DrsMinPercent, U32(60)), (DrsMaxPercent, U32(110))]))
        );
        assert_eq!(
            parse_command("resample bilinear-cas"),
            Ok(set(&[(Resample, Choice(0))])),
            "no longer offered"
        );
        assert_eq!(
            parse_command("resample hsaa"),
            Ok(set(&[(Resample, Choice(4))]))
        );
        assert_eq!(
            parse_command("resample hsaa"),
            Ok(set(&[(Resample, Choice(4))]))
        );
        assert_eq!(parse_command("codec h265"), Ok(set(&[(Codec, Choice(2))])));
        assert_eq!(
            parse_command("set bitrate_mbps 37.5"),
            Ok(set(&[(BitrateKbps, U32(37_500))]))
        );
        assert_eq!(parse_command("  "), Ok(None));
        assert_eq!(parse_command("save"), Ok(Some(ControlCommand::Save)));
        assert_eq!(
            parse_command("settings"),
            Ok(Some(ControlCommand::Settings))
        );
        assert_eq!(parse_command("quit"), Ok(Some(ControlCommand::Quit)));
        assert_eq!(parse_command("exit"), Ok(Some(ControlCommand::Quit)));
        assert_eq!(
            parse_command("budget off"),
            Ok(Some(ControlCommand::FrameBudget(Some(false))))
        );
        assert_eq!(
            parse_command("budget"),
            Ok(Some(ControlCommand::FrameBudget(None)))
        );
        assert!(parse_command("budget maybe").is_err());
        assert_eq!(
            parse_command("chroma fine"),
            Ok(Some(ControlCommand::FineChroma(true)))
        );
        assert_eq!(
            parse_command("chroma off"),
            Ok(Some(ControlCommand::FineChroma(false)))
        );
        assert!(parse_command("chroma").is_err());
        assert_eq!(
            parse_command("jitter"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Status)))
        );
        assert_eq!(
            parse_command("jitter status"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Status)))
        );
        assert_eq!(
            parse_command("jitter projection"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(
                JitterMode::Projection
            ))))
        );
        assert_eq!(
            parse_command("jitter rotation"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(
                JitterMode::Rotation
            ))))
        );
        assert_eq!(
            parse_command("hsaa_jitter on"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(
                JitterMode::Projection
            ))))
        );
        assert_eq!(
            parse_command("hsaa_jitter off"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(
                JitterMode::Off
            ))))
        );
        assert_eq!(
            parse_command("jitter off"),
            Ok(Some(ControlCommand::Jitter(JitterAction::Set(
                JitterMode::Off
            ))))
        );
        assert!(parse_command("jitter bogus").is_err());
        assert!(parse_command("jitter a b").is_err());
    }

    #[test]
    fn mistakes_are_explained_instead_of_ignored() {
        let error = |line: &str| parse_command(line).unwrap_err();
        assert!(error("bitrate fast").contains("expected Mbps"));
        assert!(error("drs maybe").contains("on or off"));
        assert!(error("r 1600").starts_with("usage: r"));
        assert!(error("scale").contains("wrong number"));
        assert!(error("set fec off").contains("unknown setting"));
        assert!(error("explode").contains("unknown command"));
        assert!(error("quit now").contains("wrong number"));
    }

    #[test]
    fn every_value_round_trips_through_text() {
        for resample in [
            snail_gpu::ResampleQuality::Lanczos2Cas,
            snail_gpu::ResampleQuality::Hsaa,
        ] {
            let settings = ServerSettings {
                bitrate_kbps: 37_500,
                auto_drs: false,
                codec: CodecPreference::Hevc,
                resample,
                ..ServerSettings::default()
            };
            for key in SettingKey::ALL {
                let text = format_value(&settings, key);
                // server.conf keeps the estimator's tracker set even while
                // another source is active (the wire then reads 0).
                let want = match key {
                    SettingKey::BodyTracking => SettingValue::Choice(settings.body_tracking),
                    _ => settings.value(key),
                };
                assert_eq!(parse_value(key, &text), Some(want), "{key:?}");
            }
        }
    }
}
