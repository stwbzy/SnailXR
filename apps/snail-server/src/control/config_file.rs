//! `server.conf`: the server settings as `key=value` lines.
//!
//! - `version=` says which format wrote the file. A newer version is read
//!   anyway: keys this server does not know are ignored, and kept verbatim
//!   when saving, so an older and a newer server can share one file.
//! - A bad value is reported and skipped; it never stops the server.
//! - `#` starts a comment line.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use super::command::{format_value, parse_value};
use super::settings::{
    default_bitrate_kbps_for_eye, ServerSettings, SettingChange, SettingKey, SettingRange,
    SettingValue, BODY_TRACKING_OPTIONS, SCALE_PERCENT_MAX, SCALE_PERCENT_MIN,
};

/// Format version written by this server.
pub const SERVER_CONF_VERSION: u32 = 1;

/// See [`ServerConf::hsaa_jitter`].
const HSAA_JITTER_KEY: &str = "hsaa_jitter";

const HEADER: &str = "\
# SnailXR server settings. Written by snail-server ('save'); safe to edit.
# Unknown keys are ignored and kept, so older and newer servers can share it.";

/// `$XDG_CONFIG_HOME/snailxr/server.conf`, else `~/.config/snailxr/server.conf`.
pub fn default_server_conf_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))?;
    Some(base.join("snailxr").join("server.conf"))
}

/// A parsed `server.conf`.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServerConf {
    /// `version=` from the file, if present and valid.
    pub version: Option<u32>,
    /// Known settings, in file order (a repeated key: the last one wins).
    pub changes: Vec<SettingChange>,
    /// `hsaa_jitter=on|off`: experimental sub-pixel jitter for HSAA. Not a
    /// headset setting; `save` keeps the line as written.
    pub hsaa_jitter: Option<bool>,
    /// Keys this server does not know.
    pub unknown_keys: Vec<String>,
    /// Problems found, one line each, ready to print.
    pub warnings: Vec<String>,
}

fn strip_comment(line: &str) -> &str {
    line.split('#').next().unwrap_or("")
}

/// Parses `server.conf` text. Never fails: problems become warnings.
pub fn parse_server_conf(text: &str) -> ServerConf {
    let mut conf = ServerConf::default();
    for (index, raw) in text.lines().enumerate() {
        let line = strip_comment(raw).trim();
        if line.is_empty() {
            continue;
        }
        let number = index + 1;
        let Some((name, value)) = line.split_once('=') else {
            conf.warnings
                .push(format!("server.conf:{number}: ignored, expected key=value"));
            continue;
        };
        let (name, value) = (name.trim(), value.trim());
        if name == "version" {
            match value.parse::<u32>() {
                Ok(version) => {
                    if version > SERVER_CONF_VERSION {
                        conf.warnings.push(format!(
                            "server.conf: written by a newer server (version {version}); unknown keys are ignored"
                        ));
                    }
                    conf.version = Some(version);
                }
                Err(_) => conf
                    .warnings
                    .push(format!("server.conf:{number}: invalid version '{value}'")),
            }
            continue;
        }
        if name == HSAA_JITTER_KEY {
            match value {
                "on" => conf.hsaa_jitter = Some(true),
                "off" => conf.hsaa_jitter = Some(false),
                _ => conf.warnings.push(format!(
                    "server.conf:{number}: ignored {name}='{value}' (expected on or off)"
                )),
            }
            continue;
        }
        let Some(key) = SettingKey::from_name(name) else {
            if !conf.unknown_keys.iter().any(|existing| existing == name) {
                conf.unknown_keys.push(name.to_owned());
            }
            continue;
        };
        if key.session_only() {
            conf.warnings.push(format!(
                "server.conf:{number}: ignored {name}, it only lasts while a headset sleeps"
            ));
            continue;
        }
        match parse_value(key, value) {
            Some(value) => conf.changes.push(SettingChange::new(key, value)),
            None => conf.warnings.push(format!(
                "server.conf:{number}: ignored {name}='{value}' (invalid value)"
            )),
        }
    }
    conf
}

/// Reads `path`. `Ok(None)` when the file does not exist yet.
pub fn load_server_conf(path: &Path) -> io::Result<Option<ServerConf>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(parse_server_conf(&text))),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// `server.conf` text for `settings`. Lines of `previous` with keys this
/// server does not know are carried over unchanged (keeping the last value
/// when an unknown key appears more than once).
pub fn render_server_conf(settings: &ServerSettings, previous: Option<&str>) -> String {
    let mut text = format!("{HEADER}\nversion={SERVER_CONF_VERSION}\n");
    for key in SettingKey::ALL {
        if !key.session_only() {
            text.push_str(&format!("{}={}\n", key.name(), format_value(settings, key)));
        }
    }
    let mut kept: Vec<(&str, &str)> = Vec::new();
    for raw in previous.unwrap_or_default().lines() {
        let stripped = strip_comment(raw).trim();
        let Some((name, _)) = stripped.split_once('=') else {
            continue;
        };
        let name = name.trim();
        if name.is_empty() || name == "version" || SettingKey::from_name(name).is_some() {
            continue;
        }
        let line = raw.trim();
        match kept.iter_mut().find(|(existing, _)| *existing == name) {
            Some((_, saved_line)) => *saved_line = line,
            None => kept.push((name, line)),
        }
    }
    if !kept.is_empty() {
        text.push_str("# Kept from a newer server:\n");
        for (_, line) in kept {
            text.push_str(line);
            text.push('\n');
        }
    }
    text
}

/// Writes `settings` to `path` atomically (temporary file + rename),
/// creating the parent directory if needed.
pub fn save_server_conf(path: &Path, settings: &ServerSettings) -> io::Result<()> {
    let previous = read_previous(path)?;
    replace_file(path, &render_server_conf(settings, previous.as_deref()))
}

/// Changes one setting in `path` and leaves every other line as it is, so saving an option from
/// the desktop app does not freeze the defaults of all the others. The value must already be
/// valid ([`ServerSettings::check`]).
pub fn save_setting(path: &Path, change: SettingChange) -> io::Result<()> {
    save_settings(path, &[change])
}

/// Applies `changes` to `path` in a single atomic write while leaving comments,
/// unknown keys, and untouched defaults intact. Session-only keys are ignored.
pub fn save_settings(path: &Path, changes: &[SettingChange]) -> io::Result<()> {
    let persisted: Vec<SettingChange> = changes
        .iter()
        .copied()
        .filter(|change| !change.key.session_only())
        .collect();
    if persisted.is_empty() {
        return Ok(());
    }
    let mut text = read_previous(path)?;
    for change in persisted {
        text = Some(with_setting(text.as_deref(), change));
    }
    if let Some(updated) = text {
        replace_file(path, &updated)?;
    }
    Ok(())
}

fn format_change_value(change: SettingChange) -> String {
    match (change.key, change.value) {
        (SettingKey::BodyTracking, SettingValue::Choice(index)) => BODY_TRACKING_OPTIONS
            .get(usize::from(index))
            .copied()
            .unwrap_or("off")
            .to_owned(),
        _ => {
            let mut settings = ServerSettings::default();
            settings.store(change);
            format_value(&settings, change.key)
        }
    }
}

/// `previous` with the last line of `change.key` replaced (the one that counts), or added.
fn with_setting(previous: Option<&str>, change: SettingChange) -> String {
    let name = change.key.name();
    let line = format!("{name}={}", format_change_value(change));
    let Some(previous) = previous.filter(|text| !text.trim().is_empty()) else {
        return format!("{HEADER}\nversion={SERVER_CONF_VERSION}\n{line}\n");
    };
    let mut lines: Vec<&str> = previous.lines().collect();
    let found = lines.iter().rposition(|raw| {
        strip_comment(raw)
            .split_once('=')
            .is_some_and(|(key, _)| key.trim() == name)
    });
    match found {
        Some(index) => lines[index] = &line,
        None => lines.push(&line),
    }
    let mut text = lines.join("\n");
    text.push('\n');
    text
}

fn read_previous(path: &Path) -> io::Result<Option<String>> {
    match fs::read_to_string(path) {
        Ok(text) => Ok(Some(text)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

/// Atomic write: a temporary file next to `path`, then a rename.
fn replace_file(path: &Path, text: &str) -> io::Result<()> {
    static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let pid = std::process::id();
    let seq = TEMP_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut temporary = path.as_os_str().to_owned();
    temporary.push(format!(".{pid}.{seq}.tmp"));
    let temporary = PathBuf::from(temporary);
    fs::write(&temporary, text)?;
    fs::rename(&temporary, path).inspect_err(|_| {
        let _ = fs::remove_file(&temporary);
    })
}

/// Startup settings: defaults, then `server.conf` (lenient: a bad entry is
/// a warning), then command-line flags (strict: a bad flag is an error).
/// Without an explicit bitrate it follows the eye size, as before.
pub fn resolve_startup_settings(
    file: &[SettingChange],
    cli: &[SettingChange],
) -> Result<(ServerSettings, Vec<String>), String> {
    let mut settings = ServerSettings::default();
    let mut warnings = Vec::new();
    let mut explicit_bitrate = false;
    // The manual scale is checked against the final DRS bounds, below.
    let static_check = |settings: &ServerSettings, change: SettingChange| {
        if change.key == SettingKey::RenderScalePercent {
            SettingRange::U32 {
                min: u32::from(SCALE_PERCENT_MIN),
                max: u32::from(SCALE_PERCENT_MAX),
                step: 5,
            }
            .check(change.value)
        } else {
            settings.check(change)
        }
    };
    for &change in file {
        match static_check(&settings, change) {
            Ok(()) => {
                explicit_bitrate |= change.key == SettingKey::BitrateKbps;
                settings.store(change);
            }
            Err(reason) => warnings.push(format!(
                "server.conf: ignored {} ({})",
                change.key.name(),
                reason.as_str()
            )),
        }
    }
    let mut cli_bounds = false;
    for &change in cli {
        static_check(&settings, change)
            .map_err(|reason| format!("{}: {}", change.key.name(), reason.as_str()))?;
        explicit_bitrate |= change.key == SettingKey::BitrateKbps;
        cli_bounds |= matches!(
            change.key,
            SettingKey::DrsMinPercent | SettingKey::DrsMaxPercent
        );
        settings.store(change);
    }
    if settings.drs_min_percent > settings.drs_max_percent {
        if cli_bounds {
            return Err(format!(
                "--min-scale {} is above --max-scale {}",
                settings.drs_min_percent, settings.drs_max_percent
            ));
        }
        let defaults = ServerSettings::default();
        warnings.push(format!(
            "server.conf: drs_min_scale {} is above drs_max_scale {}; using {}..{}",
            settings.drs_min_percent,
            settings.drs_max_percent,
            defaults.drs_min_percent,
            defaults.drs_max_percent
        ));
        settings.drs_min_percent = defaults.drs_min_percent;
        settings.drs_max_percent = defaults.drs_max_percent;
    }
    // Auto-DRS starts at 100 % (clamped into its bounds); a manual scale is
    // kept as saved, since it does not depend on the Auto-DRS bounds.
    if settings.auto_drs {
        settings.render_scale_percent =
            100.clamp(settings.drs_min_percent, settings.drs_max_percent);
    }
    if !explicit_bitrate {
        settings.bitrate_kbps =
            default_bitrate_kbps_for_eye(settings.eye_width, settings.eye_height);
    }
    Ok((settings, warnings))
}

/// Settings the headset's «Tracking» bubble changes, saved on their own as
/// soon as they settle (tracking plan §2) so no `--fbt` flag is needed.
pub const TRACKING_KEYS: [SettingKey; 13] = [
    SettingKey::BodyTracking,
    SettingKey::BodyHeightCm,
    SettingKey::BodySmoothingPercent,
    SettingKey::BodyStepLengthPercent,
    SettingKey::BodySitMode,
    SettingKey::BodySource,
    SettingKey::BodyAutoReal,
    SettingKey::BodyMetaFidelity,
    SettingKey::BodyMetaSupervisor,
    SettingKey::BodyMetaLegLock,
    SettingKey::BodyProfile,
    SettingKey::BodyFloorStanding,
    SettingKey::BodyFloorSeated,
];

/// `tracking.conf` next to `server_conf`: read after it at startup.
pub fn tracking_conf_path(server_conf: &Path) -> PathBuf {
    server_conf.with_file_name("tracking.conf")
}

/// `tracking.conf` text: only [`TRACKING_KEYS`], in `server.conf` syntax.
pub fn render_tracking_conf(settings: &ServerSettings) -> String {
    let mut text = String::from(
        "# SnailXR tracking settings, saved by snail-server when the headset changes them.\n\
         # Read after server.conf; command-line flags still win.\n",
    );
    text.push_str(&format!("version={SERVER_CONF_VERSION}\n"));
    for key in TRACKING_KEYS {
        text.push_str(&format!("{}={}\n", key.name(), format_value(settings, key)));
    }
    text.push_str(&format!(
        "{TRACKING_PROPORTIONS_KEY}={}\n",
        settings.body_proportions.format()
    ));
    text
}

/// `tracking.conf` key of the hand-set estimator proportions (not a wire
/// setting).
pub const TRACKING_PROPORTIONS_KEY: &str = "body_proportions";

/// The proportions line of a `tracking.conf` text, if any (the last one
/// wins; a bad line is ignored with a warning).
pub fn tracking_proportions(
    text: &str,
) -> (
    Option<crate::body_proportions::BodyProportionsMm>,
    Vec<String>,
) {
    let mut found = None;
    let mut warnings = Vec::new();
    for line in text.lines() {
        let line = strip_comment(line).trim();
        let Some((name, value)) = line.split_once('=') else {
            continue;
        };
        if name.trim() != TRACKING_PROPORTIONS_KEY {
            continue;
        }
        match crate::body_proportions::BodyProportionsMm::parse(value.trim()) {
            Some(parsed) => found = Some(parsed),
            None => warnings.push(format!(
                "tracking.conf: ignored {TRACKING_PROPORTIONS_KEY}='{}'",
                value.trim()
            )),
        }
    }
    (found, warnings)
}

/// Writes `tracking.conf` atomically.
pub fn save_tracking_conf(path: &Path, settings: &ServerSettings) -> io::Result<()> {
    replace_file(path, &render_tracking_conf(settings))
}

/// What `tracking.conf` holds, to notice a change.
pub type TrackingValues = (
    [SettingValue; TRACKING_KEYS.len()],
    crate::body_proportions::BodyProportionsMm,
);

/// The [`TRACKING_KEYS`] values and proportions of `settings`.
pub fn tracking_values(settings: &ServerSettings) -> TrackingValues {
    let values = TRACKING_KEYS.map(|key| match key {
        // The stored set, not the wire value that reads 0 while another
        // source is active.
        SettingKey::BodyTracking => SettingValue::Choice(settings.body_tracking),
        _ => settings.value(key),
    });
    (values, settings.body_proportions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::settings::CodecPreference;

    fn u32_setting(key: SettingKey, value: u32) -> SettingChange {
        SettingChange::new(key, SettingValue::U32(value))
    }

    #[test]
    fn hsaa_jitter_is_opt_in_and_survives_a_save() {
        assert_eq!(parse_server_conf("").hsaa_jitter, None);
        let text = "hsaa_jitter=on\n";
        let conf = parse_server_conf(text);
        assert_eq!(conf.hsaa_jitter, Some(true));
        assert!(conf.unknown_keys.is_empty() && conf.warnings.is_empty());
        let saved = render_server_conf(&ServerSettings::default(), Some(text));
        assert_eq!(parse_server_conf(&saved).hsaa_jitter, Some(true));
        let bad = parse_server_conf("hsaa_jitter=yes\n");
        assert_eq!((bad.hsaa_jitter, bad.warnings.len()), (None, 1));
    }

    #[test]
    fn values_from_older_versions_keep_working() {
        let read = |text: &str| {
            let conf = parse_server_conf(text);
            assert!(conf.warnings.is_empty(), "{text}: {:?}", conf.warnings);
            let mut settings = ServerSettings::default();
            for change in conf.changes {
                settings.check(change).unwrap();
                settings.store(change);
            }
            settings
        };
        for (value, percent) in [
            ("off", 0),
            ("subtle", 30),
            ("balanced", 50),
            ("aggressive", 60),
            ("75", 75),
        ] {
            let settings = read(&format!("foveated_encoding={value}\n"));
            assert_eq!(settings.foveation_percent, percent, "{value}");
        }
        for value in ["lanczos", "bilinear-cas", "bilinear", "sgsr"] {
            let settings = read(&format!("resample={value}\n"));
            assert_eq!(settings.resample.as_str(), "lanczos", "{value}");
        }
        assert_eq!(read("resample=hsaa\n").resample.as_str(), "hsaa");
    }

    #[test]
    fn parses_known_keys_and_reports_the_rest() {
        let conf = parse_server_conf(
            "# comment\nversion=1\nbitrate_mbps = 45\ncodec=hevc\nfuture_key=7\nabr=maybe\nnonsense\n",
        );
        assert_eq!(conf.version, Some(1));
        assert_eq!(
            conf.changes,
            [
                u32_setting(SettingKey::BitrateKbps, 45_000),
                SettingChange::new(SettingKey::Codec, SettingValue::Choice(2)),
            ]
        );
        assert_eq!(conf.unknown_keys, ["future_key"]);
        assert_eq!(conf.warnings.len(), 2, "{:?}", conf.warnings);
        assert!(conf.warnings[0].contains("abr='maybe'"));
        assert!(conf.warnings[1].contains(":7: ignored, expected key=value"));
    }

    #[test]
    fn newer_versions_are_read_with_a_warning() {
        let conf = parse_server_conf("version=9\nrefresh_hz=72\n");
        assert_eq!(conf.version, Some(9));
        assert_eq!(conf.changes, [u32_setting(SettingKey::RefreshHz, 72)]);
        assert!(conf.warnings[0].contains("newer server"));
    }

    #[test]
    fn render_round_trips_and_keeps_unknown_lines() {
        let settings = ServerSettings {
            eye_width: 1_600,
            eye_height: 1_792,
            bitrate_kbps: 37_500,
            auto_drs: false,
            render_scale_percent: 85,
            codec: CodecPreference::Avc,
            ..ServerSettings::default()
        };
        let text = render_server_conf(&settings, Some("version=2\nfec_mode=off\nabr=off\n"));
        assert!(text.contains("\nversion=1\n"));
        assert!(text.ends_with("# Kept from a newer server:\nfec_mode=off\n"));
        let conf = parse_server_conf(&text);
        assert_eq!(conf.unknown_keys, ["fec_mode"]);
        let (resolved, warnings) = resolve_startup_settings(&conf.changes, &[]).unwrap();
        assert!(warnings.is_empty());
        assert_eq!(resolved, settings);
    }

    #[test]
    fn save_settings_updates_multiple_keys_preserves_unknowns_and_skips_session_only() {
        let dir =
            std::env::temp_dir().join(format!("snail-server-save-settings-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("server.conf");
        fs::write(
            &path,
            "# keep comment\nversion=1\nbitrate_mbps=50\nfuture_opt=42\n",
        )
        .unwrap();
        save_settings(
            &path,
            &[
                u32_setting(SettingKey::BitrateKbps, 80_000),
                u32_setting(SettingKey::FoveationPercent, 65),
                u32_setting(SettingKey::SleepScalePercent, 30),
                u32_setting(SettingKey::SleepFpsCap, 30),
            ],
        )
        .unwrap();
        let text = fs::read_to_string(&path).unwrap();
        assert!(text.contains("# keep comment\n"), "{text}");
        assert!(text.contains("future_opt=42\n"), "{text}");
        assert!(text.contains("bitrate_mbps=80\n"), "{text}");
        assert!(text.contains("foveated_encoding=65\n"), "{text}");
        assert!(!text.contains("sleep_scale"), "{text}");
        assert!(!text.contains("sleep_fps"), "{text}");
        assert!(
            !text.contains("audio_volume"),
            "untouched defaults stay unfrozen: {text}"
        );
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn controller_safeguards_persist_and_default_to_off() {
        assert!(!ServerSettings::default().controller_safeguards);
        let settings = ServerSettings {
            controller_safeguards: true,
            ..ServerSettings::default()
        };
        let text = render_server_conf(&settings, None);
        assert!(text.contains("\ncontroller_safeguards=on\n"), "{text}");
        let conf = parse_server_conf(&text);
        assert!(conf.warnings.is_empty(), "{:?}", conf.warnings);
        let (resolved, _) = resolve_startup_settings(&conf.changes, &[]).unwrap();
        assert!(resolved.controller_safeguards);
        let off = parse_server_conf("controller_safeguards=off\n");
        let (resolved, _) = resolve_startup_settings(&off.changes, &[]).unwrap();
        assert!(!resolved.controller_safeguards);
    }

    #[test]
    fn flags_override_the_file_and_bitrate_follows_the_eye_size() {
        let file = parse_server_conf("eye_width=1600\neye_height=1792\nabr=off\n");
        let cli = [u32_setting(SettingKey::EyeWidth, 1_832)];
        let (settings, _) = resolve_startup_settings(&file.changes, &cli).unwrap();
        assert_eq!((settings.eye_width, settings.eye_height), (1_832, 1_792));
        assert!(!settings.abr);
        assert_eq!(settings.bitrate_kbps, 80_000, "1832x1792 is above 1800²");
    }

    #[test]
    fn bad_file_values_warn_but_bad_flags_fail() {
        let file = [
            u32_setting(SettingKey::BitrateKbps, 600_000),
            u32_setting(SettingKey::DrsMinPercent, 90),
            u32_setting(SettingKey::DrsMaxPercent, 80),
        ];
        let (settings, warnings) = resolve_startup_settings(&file, &[]).unwrap();
        assert_eq!(warnings.len(), 2, "{warnings:?}");
        assert_eq!(
            (settings.drs_min_percent, settings.drs_max_percent),
            (70, 100)
        );
        assert_eq!(settings.bitrate_kbps, 8_000, "derived from the eye size");

        let crossed = [
            u32_setting(SettingKey::DrsMinPercent, 90),
            u32_setting(SettingKey::DrsMaxPercent, 80),
        ];
        assert!(resolve_startup_settings(&[], &crossed)
            .unwrap_err()
            .contains("--min-scale"));
        assert!(resolve_startup_settings(&[], &[u32_setting(SettingKey::RefreshHz, 0)]).is_err());
    }

    #[test]
    fn manual_scale_ignores_the_bounds_and_auto_starts_at_full() {
        let manual = [
            SettingChange::new(SettingKey::AutoDrs, SettingValue::Bool(false)),
            u32_setting(SettingKey::RenderScalePercent, 140),
        ];
        let (settings, warnings) = resolve_startup_settings(&manual, &[]).unwrap();
        assert!(warnings.is_empty(), "{warnings:?}");
        assert_eq!(settings.render_scale_percent, 140);
        let low = [u32_setting(SettingKey::RenderScalePercent, 20)];
        let (settings, _) = resolve_startup_settings(&low, &[]).unwrap();
        assert_eq!(settings.render_scale_percent, 20);
        // Outside 20..=150 the value is ignored and the default kept.
        let (settings, warnings) =
            resolve_startup_settings(&[u32_setting(SettingKey::RenderScalePercent, 15)], &[])
                .unwrap();
        assert_eq!(settings.render_scale_percent, 100);
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // Default has Auto-DRS off, so a saved manual scale is kept.
        let (settings, _) =
            resolve_startup_settings(&[u32_setting(SettingKey::RenderScalePercent, 80)], &[])
                .unwrap();
        assert!(!settings.auto_drs);
        assert_eq!(settings.render_scale_percent, 80);
        // Enabling Auto-DRS starts at 100 % instead of the manual scale.
        let (settings, _) = resolve_startup_settings(
            &[
                SettingChange::new(SettingKey::AutoDrs, SettingValue::Bool(true)),
                u32_setting(SettingKey::RenderScalePercent, 80),
            ],
            &[],
        )
        .unwrap();
        assert!(settings.auto_drs);
        assert_eq!(
            settings.render_scale_percent, 100,
            "Auto-DRS starts at 100 %"
        );
    }

    #[test]
    fn save_writes_atomically_and_load_reads_back() {
        let directory = std::env::temp_dir().join(format!(
            "snailxr-server-conf-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let path = directory.join("nested").join("server.conf");
        assert_eq!(load_server_conf(&path).unwrap(), None);
        let settings = ServerSettings {
            refresh_hz: 72,
            ..ServerSettings::default()
        };
        save_server_conf(&path, &settings).unwrap();
        let conf = load_server_conf(&path).unwrap().unwrap();
        assert!(conf
            .changes
            .contains(&u32_setting(SettingKey::RefreshHz, 72)));
        assert!(!path.with_extension("conf.tmp").exists());
        fs::remove_dir_all(&directory).unwrap();
    }

    #[test]
    fn inline_comments_and_duplicate_unknown_keys_are_handled_cleanly() {
        let conf = parse_server_conf(
            "version=1 # format\nbitrate_mbps=70 # default for 1600x1792\nfec_mode=auto\nfec_mode=off # override\n",
        );
        assert_eq!(conf.version, Some(1));
        assert_eq!(conf.changes, [u32_setting(SettingKey::BitrateKbps, 70_000)]);
        assert_eq!(conf.unknown_keys, ["fec_mode"]);
        assert!(conf.warnings.is_empty(), "{:?}", conf.warnings);

        let rendered = render_server_conf(
            &ServerSettings::default(),
            Some("# bitrate_mbps=50\nfec_mode=auto\nfec_mode=off\n"),
        );
        assert!(rendered.ends_with("# Kept from a newer server:\nfec_mode=off\n"));
    }

    #[test]
    fn tracking_conf_round_trips_and_wins_over_server_conf() {
        use crate::body_source::BodySource;
        let settings = ServerSettings {
            body_source: BodySource::SlimeVr,
            body_tracking: 3,
            body_height_cm: 178,
            body_auto_real: false,
            body_meta_fidelity: false,
            body_meta_supervisor: 3,
            body_meta_leg_lock: 1,
            body_profile: 1,
            body_floor_mm: [-12, 803],
            ..ServerSettings::default()
        };
        let mut settings = settings;
        settings
            .body_proportions
            .set(snail_protocol::BodyPart::UpperLeg, Some(470));
        let text = render_tracking_conf(&settings);
        assert!(text.contains("body_proportions=upper_leg:470\n"));
        let (proportions, warnings) = tracking_proportions(&text);
        assert!(warnings.is_empty());
        assert_eq!(proportions, Some(settings.body_proportions));
        let (none, warnings) = tracking_proportions("body_proportions=upper_leg:oops\n");
        assert_eq!((none, warnings.len()), (None, 1));
        let conf = parse_server_conf(&text);
        assert!(conf.warnings.is_empty(), "{:?}", conf.warnings);
        assert_eq!(conf.changes.len(), TRACKING_KEYS.len());
        assert!(text.contains("body_source=slimevr"));
        assert!(text.contains("body_tracking=8"));

        // server.conf from an older server turned the estimator on with
        // `body_tracking=6`; tracking.conf, read after it, has the last word.
        let file = parse_server_conf("body_tracking=6\n").changes;
        let startup: Vec<SettingChange> = file.into_iter().chain(conf.changes).collect();
        let (loaded, _) = resolve_startup_settings(&startup, &[]).unwrap();
        assert_eq!(loaded.body_source, BodySource::SlimeVr);
        assert_eq!(loaded.body_tracking, 3);
        assert_eq!(loaded.body_height_cm, 178);
        assert!(!loaded.body_auto_real);
        assert!(!loaded.body_meta_fidelity);
        assert_eq!(loaded.body_meta_supervisor, 3);
        assert_eq!(loaded.body_meta_leg_lock, 1);
        assert_eq!((loaded.body_profile, loaded.body_floor_mm), (1, [-12, 803]));
        // Proportions travel apart from the setting changes.
        assert_eq!(tracking_values(&loaded).0, tracking_values(&settings).0);

        // Without tracking.conf an old `body_tracking=6` still means "on".
        let old = parse_server_conf("body_tracking=6\n").changes;
        let (loaded, _) = resolve_startup_settings(&old, &[]).unwrap();
        assert_eq!(loaded.body_source, BodySource::Estimated);

        assert_eq!(
            tracking_conf_path(Path::new("/x/snailxr/server.conf")),
            Path::new("/x/snailxr/tracking.conf")
        );
        let dir = std::env::temp_dir().join(format!("snailxr-tracking-{}", std::process::id()));
        let path = dir.join("tracking.conf");
        save_tracking_conf(&path, &settings).unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn with_setting_preserves_body_tracking_off() {
        let off = SettingChange::new(SettingKey::BodyTracking, SettingValue::Choice(0));
        let rendered = with_setting(Some("body_tracking=6\n"), off);
        assert_eq!(rendered, "body_tracking=off\n");
    }
}
