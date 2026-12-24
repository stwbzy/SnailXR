//! Host telemetry sampler and MPRIS / player-volume controller (`OVERLAY_EX_V1`).
//!
//! Runs a low-rate background poller so the real-time PCVR video and tracking
//! loops never block on `/proc/stat`, `nvidia-smi`, `playerctl`, or `gdbus`.
//! Media volume controls exclusively target the active MPRIS media player,
//! never the global system audio sink.

use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use snail_protocol::{
    MediaAction, MediaCommand, MAX_MEDIA_APP_BYTES, MAX_MEDIA_ARTIST_BYTES, MAX_MEDIA_TITLE_BYTES,
    MEDIA_FLAG_CAN_CONTROL, MEDIA_FLAG_HAS_MEDIA, MEDIA_FLAG_MUTED, MEDIA_FLAG_PLAYING,
};

const POLL_INTERVAL: Duration = Duration::from_secs(1);
const UNKNOWN_PERCENT: u8 = 255;

/// Latest sampled host stats, media metadata, and active FBT tracker count.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostTelemetrySnapshot {
    pub cpu_percent: u8,
    pub gpu_percent: u8,
    pub vram_used_mb: u16,
    pub vram_total_mb: u16,
    pub media_flags: u8,
    pub media_volume_pct: u8,
    pub tracker_count: u8,
    pub media_title: String,
    pub media_artist: String,
    pub media_app: String,
}

impl Default for HostTelemetrySnapshot {
    fn default() -> Self {
        Self {
            cpu_percent: UNKNOWN_PERCENT,
            gpu_percent: UNKNOWN_PERCENT,
            vram_used_mb: 0,
            vram_total_mb: 0,
            media_flags: 0,
            media_volume_pct: UNKNOWN_PERCENT,
            tracker_count: 0,
            media_title: String::new(),
            media_artist: String::new(),
            media_app: String::new(),
        }
    }
}

/// Truncates `text` to at most `max_bytes` UTF-8 bytes without splitting a char.
pub(crate) fn truncate_utf8(text: &str, max_bytes: usize) -> String {
    if text.len() <= max_bytes {
        return text.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !text.is_char_boundary(end) {
        end -= 1;
    }
    text[..end].to_owned()
}

/// Extracts `(total_jiffies, idle_jiffies)` from the aggregate `cpu ` line in `/proc/stat`.
pub(crate) fn parse_proc_stat_totals(contents: &str) -> Option<(u64, u64)> {
    let cpu_line = contents
        .lines()
        .find(|line| line.starts_with("cpu ") || line.starts_with("cpu\t"))?;
    let mut cols = cpu_line
        .split_whitespace()
        .skip(1)
        .filter_map(|v| v.parse::<u64>().ok());
    let user = cols.next()?;
    let nice = cols.next()?;
    let system = cols.next()?;
    let idle = cols.next()?;
    let iowait = cols.next().unwrap_or(0);
    let irq = cols.next().unwrap_or(0);
    let softirq = cols.next().unwrap_or(0);
    let steal = cols.next().unwrap_or(0);
    let total = user
        .saturating_add(nice)
        .saturating_add(system)
        .saturating_add(idle)
        .saturating_add(iowait)
        .saturating_add(irq)
        .saturating_add(softirq)
        .saturating_add(steal);
    let idle_all = idle.saturating_add(iowait);
    Some((total, idle_all))
}

/// Computes CPU utilization `0..=100` from two `/proc/stat` samples.
pub(crate) fn cpu_percent_from_deltas(prev: (u64, u64), curr: (u64, u64)) -> u8 {
    let dt = curr.0.saturating_sub(prev.0);
    let di = curr.1.saturating_sub(prev.1);
    if dt == 0 {
        return 0;
    }
    let busy = dt.saturating_sub(di);
    ((busy.saturating_mul(100)) / dt).min(100) as u8
}

/// Parses `nvidia-smi --query-gpu=utilization.gpu,memory.used,memory.total --format=csv,noheader,nounits`.
pub(crate) fn parse_nvidia_smi_csv(output: &str) -> Option<(u8, u16, u16)> {
    let line = output.lines().find(|l| !l.trim().is_empty())?;
    let mut parts = line.split(',').map(str::trim);
    let gpu = parts
        .next()?
        .parse::<f32>()
        .ok()
        .map(|v| v.round().clamp(0.0, 100.0) as u8)
        .unwrap_or(UNKNOWN_PERCENT);
    let used = parts
        .next()?
        .parse::<f32>()
        .ok()
        .map(|v| v.round().clamp(0.0, f32::from(u16::MAX)) as u16)
        .unwrap_or(0);
    let total = parts
        .next()?
        .parse::<f32>()
        .ok()
        .map(|v| v.round().clamp(0.0, f32::from(u16::MAX)) as u16)
        .unwrap_or(0);
    Some((gpu, used, total))
}

/// Reads AMD sysfs GPU busy percent and VRAM MiB from `drm_root` (`/sys/class/drm`).
pub(crate) fn read_amd_sysfs_in(drm_root: &Path) -> Option<(u8, u16, u16)> {
    let entries = fs::read_dir(drm_root).ok()?;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with("card") || name.contains('-') {
            continue;
        }
        let dev = entry.path().join("device");
        let busy_path = dev.join("gpu_busy_percent");
        if let Ok(busy_str) = fs::read_to_string(&busy_path) {
            let gpu = busy_str
                .trim()
                .parse::<u8>()
                .map(|v| v.min(100))
                .unwrap_or(UNKNOWN_PERCENT);
            let used_bytes = fs::read_to_string(dev.join("mem_info_vram_used"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let total_bytes = fs::read_to_string(dev.join("mem_info_vram_total"))
                .ok()
                .and_then(|s| s.trim().parse::<u64>().ok())
                .unwrap_or(0);
            let used_mb = (used_bytes / (1024 * 1024)).min(u64::from(u16::MAX)) as u16;
            let total_mb = (total_bytes / (1024 * 1024)).min(u64::from(u16::MAX)) as u16;
            return Some((gpu, used_mb, total_mb));
        }
    }
    None
}

/// Parses `playerctl metadata --format '{{status}}\t{{playerName}}\t{{title}}\t{{artist}}'`.
#[allow(dead_code)]
pub(crate) fn parse_playerctl_metadata(output: &str) -> (u8, String, String, String) {
    let (flags, _, title, artist, app) = parse_playerctl_metadata_with_volume(
        &output
            .lines()
            .filter_map(|line| {
                let t = line.trim();
                if t.is_empty() {
                    return None;
                }
                let mut f = t.splitn(4, '\t');
                let status = f.next().unwrap_or("");
                let player = f.next().unwrap_or("");
                let title = f.next().unwrap_or("");
                let artist = f.next().unwrap_or("");
                Some(format!("{status}\t{player}\t\t{title}\t{artist}"))
            })
            .collect::<Vec<_>>()
            .join("\n"),
    );
    (flags, title, artist, app)
}

/// Parses `playerctl --all-players metadata --format '{{status}}\t{{playerName}}\t{{volume}}\t{{title}}\t{{artist}}'`.
/// Returns `(media_flags, media_volume_pct, title, artist, player_name)`, preferring the first
/// `Playing` player over paused players.
pub(crate) fn parse_playerctl_metadata_with_volume(
    output: &str,
) -> (u8, u8, String, String, String) {
    let mut best: Option<(u8, u8, String, String, String)> = None;
    for line in output.lines() {
        let trimmed = line.trim_end_matches(&['\r', '\n'][..]);
        if trimmed.trim().is_empty() {
            continue;
        }
        let mut fields = trimmed.splitn(5, '\t');
        let status = fields.next().unwrap_or("").trim();
        let player = fields.next().unwrap_or("").trim();
        let vol_str = fields.next().unwrap_or("").trim();
        let title = fields.next().unwrap_or("").trim();
        let artist = fields.next().unwrap_or("").trim();
        if status.is_empty() && player.is_empty() && title.is_empty() {
            continue;
        }
        let vol_pct = vol_str
            .parse::<f32>()
            .ok()
            .filter(|v| v.is_finite() && *v >= 0.0)
            .map_or(UNKNOWN_PERCENT, |v| {
                (v * 100.0).round().clamp(0.0, 100.0) as u8
            });
        let playing = status.eq_ignore_ascii_case("Playing");
        let mut flags = MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL;
        if playing {
            flags |= MEDIA_FLAG_PLAYING;
        }
        if vol_pct == 0 {
            flags |= MEDIA_FLAG_MUTED;
        }
        let candidate = (
            flags,
            vol_pct,
            truncate_utf8(title, MAX_MEDIA_TITLE_BYTES),
            truncate_utf8(artist, MAX_MEDIA_ARTIST_BYTES),
            truncate_utf8(player, MAX_MEDIA_APP_BYTES),
        );
        if playing {
            return candidate;
        }
        if best.is_none() {
            best = Some(candidate);
        }
    }
    best.unwrap_or_else(|| {
        (
            0,
            UNKNOWN_PERCENT,
            String::new(),
            String::new(),
            String::new(),
        )
    })
}

/// Parses `playerctl volume` (`0.0..=1.0+`) into `0..=100` percent.
pub(crate) fn parse_playerctl_volume_float(output: &str) -> Option<f32> {
    output
        .lines()
        .find_map(|l| l.trim().parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.clamp(0.0, 1.0))
}

/// Computes `(target_volume_0_to_1, updated_last_nonzero)` for an MPRIS per-player mute toggle.
pub(crate) fn compute_toggle_mute_target(current_vol: f32, last_nonzero_vol: f32) -> (f32, f32) {
    if current_vol > 0.005 {
        (0.0, current_vol.clamp(0.05, 1.0))
    } else {
        let restored = if last_nonzero_vol > 0.005 {
            last_nonzero_vol.clamp(0.05, 1.0)
        } else {
            0.75
        };
        (restored, restored)
    }
}

/// Parses `wpctl get-volume @DEFAULT_AUDIO_SINK@`, e.g. `"Volume: 0.65"` or `"Volume: 0.50 [MUTED]"`.
#[cfg(test)]
pub(crate) fn parse_wpctl_volume(output: &str) -> Option<(u8, bool)> {
    let line = output.lines().find(|l| l.contains("Volume:"))?;
    let muted = line.contains("[MUTED]");
    let after = line.split("Volume:").nth(1)?.trim();
    let num_str = after.split_whitespace().next()?;
    let val = num_str.parse::<f32>().ok()?;
    let pct = (val * 100.0).round().clamp(0.0, 100.0) as u8;
    Some((pct, muted))
}

/// Parses `pactl get-sink-volume` + `pactl get-sink-mute` outputs.
#[cfg(test)]
pub(crate) fn parse_pactl_volume(volume_out: &str, mute_out: &str) -> Option<(u8, bool)> {
    let pct = volume_out
        .split('%')
        .next()?
        .split_whitespace()
        .last()?
        .parse::<u16>()
        .ok()
        .map(|v| v.min(100) as u8)?;
    let muted = mute_out.to_ascii_lowercase().contains("yes");
    Some((pct, muted))
}

fn run_command_stdout(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    String::from_utf8(out.stdout).ok()
}

fn sample_gpu() -> (u8, u16, u16) {
    if let Some(out) = run_command_stdout(
        "nvidia-smi",
        &[
            "--query-gpu=utilization.gpu,memory.used,memory.total",
            "--format=csv,noheader,nounits",
        ],
    ) {
        if let Some(parsed) = parse_nvidia_smi_csv(&out) {
            return parsed;
        }
    }
    if let Some(parsed) = read_amd_sysfs_in(Path::new("/sys/class/drm")) {
        return parsed;
    }
    (UNKNOWN_PERCENT, 0, 0)
}

#[derive(Clone, Debug)]
struct MediaControlState {
    active_player: String,
    active_bus_name: String,
    last_nonzero_vol: f32,
}

impl Default for MediaControlState {
    fn default() -> Self {
        Self {
            active_player: String::new(),
            active_bus_name: String::new(),
            last_nonzero_vol: 0.75,
        }
    }
}

const MPRIS_PREFIX: &str = "org.mpris.MediaPlayer2.";
const MPRIS_PATH: &str = "/org/mpris/MediaPlayer2";
const MPRIS_PLAYER_IFACE: &str = "org.mpris.MediaPlayer2.Player";

fn playerctl_available() -> bool {
    static AVAILABLE: OnceLock<bool> = OnceLock::new();
    *AVAILABLE.get_or_init(|| {
        env::var_os("PATH").is_some_and(|paths| {
            env::split_paths(&paths).any(|dir| {
                let candidate = dir.join("playerctl");
                fs::metadata(&candidate)
                    .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
            })
        })
    })
}

/// Reads a single- or double-quoted GVariant string literal, handling backslash escapes.
fn read_gvariant_string(input: &str) -> Option<(String, &str)> {
    let trimmed = input.trim_start();
    let mut chars = trimmed.char_indices();
    let (_, quote) = chars.next()?;
    if quote != '\'' && quote != '"' {
        return None;
    }
    let mut out = String::new();
    let mut escaped = false;
    for (idx, ch) in chars {
        if escaped {
            let mapped = match ch {
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                other => other,
            };
            out.push(mapped);
            escaped = false;
            continue;
        }
        if ch == '\\' {
            escaped = true;
            continue;
        }
        if ch == quote {
            return Some((out, &trimmed[idx + ch.len_utf8()..]));
        }
        out.push(ch);
    }
    None
}

/// Parses `org.freedesktop.DBus.ListNames` output from `gdbus` and returns MPRIS bus names.
pub(crate) fn parse_gdbus_mpris_bus_names(output: &str) -> Vec<String> {
    let mut names = Vec::new();
    let mut rest = output;
    while !rest.is_empty() {
        let Some(pos) = rest.find(&['\'', '"'][..]) else {
            break;
        };
        let slice = &rest[pos..];
        if let Some((value, after)) = read_gvariant_string(slice) {
            if value.starts_with(MPRIS_PREFIX) {
                names.push(value);
            }
            rest = after;
        } else {
            rest = &slice[1..];
        }
    }
    names
}

/// Converts `org.mpris.MediaPlayer2.firefox.instance_1_274` into `"firefox"`.
pub(crate) fn mpris_friendly_app_name(bus_name: &str) -> String {
    let stripped = bus_name.strip_prefix(MPRIS_PREFIX).unwrap_or(bus_name);
    let short = stripped.split('.').next().unwrap_or(stripped);
    truncate_utf8(short, MAX_MEDIA_APP_BYTES)
}

/// Finds the value slice immediately following `'key': <` inside a GVariant dict string.
fn gvariant_dict_value<'a>(dict: &'a str, key: &str) -> Option<&'a str> {
    for quote in ['\'', '"'] {
        let pattern = format!("{quote}{key}{quote}: <");
        if let Some(pos) = dict.find(&pattern) {
            return Some(&dict[pos + pattern.len()..]);
        }
    }
    None
}

/// Reads a GVariant string array like `['Artist A', "Artist B"]`.
fn read_gvariant_string_array(input: &str) -> Vec<String> {
    let Some(mut rest) = input.trim_start().strip_prefix('[') else {
        return Vec::new();
    };
    let mut items = Vec::new();
    loop {
        rest = rest.trim_start();
        if rest.is_empty() || rest.starts_with(']') || rest.starts_with('>') {
            break;
        }
        if let Some((item, after)) = read_gvariant_string(rest) {
            if !item.is_empty() {
                items.push(item);
            }
            rest = after.trim_start().strip_prefix(',').unwrap_or(after);
        } else {
            break;
        }
    }
    items
}

/// Parses `gdbus` `Properties.Get org.mpris.MediaPlayer2.Player Volume` output (`(<0.50>,)` or `(<double 0.50>,)`).
pub(crate) fn parse_gdbus_volume(output: &str) -> Option<f32> {
    let inner = output.split('<').nth(1)?.split('>').next()?.trim();
    let num = inner.strip_prefix("double ").unwrap_or(inner).trim();
    num.parse::<f32>()
        .ok()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map(|v| v.clamp(0.0, 1.0))
}

/// Parses `gdbus` `Properties.GetAll org.mpris.MediaPlayer2.Player` output.
pub(crate) fn parse_gdbus_player_props(
    bus_name: &str,
    output: &str,
) -> Option<(u8, u8, String, String, String)> {
    let status = gvariant_dict_value(output, "PlaybackStatus")
        .and_then(read_gvariant_string)
        .map(|(s, _)| s)
        .unwrap_or_default();

    let title = gvariant_dict_value(output, "xesam:title")
        .and_then(read_gvariant_string)
        .map(|(s, _)| s.trim().to_owned())
        .unwrap_or_default();

    if status.eq_ignore_ascii_case("Stopped") && title.is_empty() {
        return None;
    }

    let artist = gvariant_dict_value(output, "xesam:artist")
        .map(read_gvariant_string_array)
        .filter(|list| !list.is_empty())
        .map(|list| list.join(", "))
        .unwrap_or_default();

    let vol_pct = gvariant_dict_value(output, "Volume")
        .and_then(|s| s.split('>').next())
        .map(|raw| {
            raw.trim()
                .strip_prefix("double ")
                .unwrap_or(raw.trim())
                .trim()
        })
        .and_then(|num| num.parse::<f32>().ok())
        .filter(|v| v.is_finite() && *v >= 0.0)
        .map_or(UNKNOWN_PERCENT, |v| {
            (v * 100.0).round().clamp(0.0, 100.0) as u8
        });

    let can_control = gvariant_dict_value(output, "CanControl")
        .and_then(|s| s.split('>').next())
        .map(str::trim)
        .is_none_or(|raw| !raw.eq_ignore_ascii_case("false"));

    let mut flags = MEDIA_FLAG_HAS_MEDIA;
    if can_control {
        flags |= MEDIA_FLAG_CAN_CONTROL;
    }
    if status.eq_ignore_ascii_case("Playing") {
        flags |= MEDIA_FLAG_PLAYING;
    }
    if vol_pct == 0 {
        flags |= MEDIA_FLAG_MUTED;
    }

    Some((
        flags,
        vol_pct,
        truncate_utf8(&title, MAX_MEDIA_TITLE_BYTES),
        truncate_utf8(&artist, MAX_MEDIA_ARTIST_BYTES),
        mpris_friendly_app_name(bus_name),
    ))
}

fn sample_media_via_gdbus() -> (u8, u8, String, String, String, String) {
    let Some(list_out) = run_command_stdout(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            "org.freedesktop.DBus",
            "--object-path",
            "/org/freedesktop/DBus",
            "--method",
            "org.freedesktop.DBus.ListNames",
        ],
    ) else {
        return (
            0,
            UNKNOWN_PERCENT,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        );
    };

    let mut best_paused: Option<(u8, u8, String, String, String, String)> = None;
    for bus_name in parse_gdbus_mpris_bus_names(&list_out) {
        let Some(props_out) = run_command_stdout(
            "gdbus",
            &[
                "call",
                "--session",
                "--dest",
                &bus_name,
                "--object-path",
                MPRIS_PATH,
                "--method",
                "org.freedesktop.DBus.Properties.GetAll",
                MPRIS_PLAYER_IFACE,
            ],
        ) else {
            continue;
        };
        let Some((flags, vol_pct, title, artist, app)) =
            parse_gdbus_player_props(&bus_name, &props_out)
        else {
            continue;
        };
        if flags & MEDIA_FLAG_PLAYING != 0 {
            return (flags, vol_pct, title, artist, app, bus_name);
        }
        let has_title = !title.is_empty();
        let replace = match &best_paused {
            None => true,
            Some((_, _, existing_title, _, _, _)) => has_title && existing_title.is_empty(),
        };
        if replace {
            best_paused = Some((flags, vol_pct, title, artist, app, bus_name));
        }
    }

    best_paused.unwrap_or_else(|| {
        (
            0,
            UNKNOWN_PERCENT,
            String::new(),
            String::new(),
            String::new(),
            String::new(),
        )
    })
}

fn run_playerctl_stdout(player: &str, args: &[&str]) -> Option<String> {
    let player_arg = (!player.is_empty()).then(|| format!("--player={player}"));
    let mut cmd_args: Vec<&str> = Vec::with_capacity(args.len() + 1);
    if let Some(p) = &player_arg {
        cmd_args.push(p.as_str());
    }
    cmd_args.extend_from_slice(args);
    run_command_stdout("playerctl", &cmd_args)
}

fn run_playerctl_status(player: &str, args: &[&str]) -> bool {
    let player_arg = (!player.is_empty()).then(|| format!("--player={player}"));
    let mut cmd_args: Vec<&str> = Vec::with_capacity(args.len() + 1);
    if let Some(p) = &player_arg {
        cmd_args.push(p.as_str());
    }
    cmd_args.extend_from_slice(args);
    run_status("playerctl", &cmd_args)
}

fn gdbus_player_call(bus_name: &str, method: &str) -> bool {
    let full_method = format!("{MPRIS_PLAYER_IFACE}.{method}");
    run_status(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            bus_name,
            "--object-path",
            MPRIS_PATH,
            "--method",
            &full_method,
        ],
    )
}

fn gdbus_get_volume(bus_name: &str) -> Option<f32> {
    let out = run_command_stdout(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            bus_name,
            "--object-path",
            MPRIS_PATH,
            "--method",
            "org.freedesktop.DBus.Properties.Get",
            MPRIS_PLAYER_IFACE,
            "Volume",
        ],
    )?;
    parse_gdbus_volume(&out)
}

fn gdbus_set_volume(bus_name: &str, target: f32) -> bool {
    let val = format!("<double {target:.4}>");
    run_status(
        "gdbus",
        &[
            "call",
            "--session",
            "--dest",
            bus_name,
            "--object-path",
            MPRIS_PATH,
            "--method",
            "org.freedesktop.DBus.Properties.Set",
            MPRIS_PLAYER_IFACE,
            "Volume",
            &val,
        ],
    )
}

fn sample_media_and_volume(ctrl: &Mutex<MediaControlState>) -> (u8, u8, String, String, String) {
    let (mut flags, vol_pct, title, artist, app, bus_name) = if playerctl_available() {
        let from_playerctl = if let Some(out) = run_command_stdout(
            "playerctl",
            &[
                "--all-players",
                "metadata",
                "--format",
                "{{status}}\t{{playerName}}\t{{volume}}\t{{title}}\t{{artist}}",
            ],
        ) {
            parse_playerctl_metadata_with_volume(&out)
        } else if let Some(out) = run_command_stdout(
            "playerctl",
            &[
                "--all-players",
                "metadata",
                "--format",
                "{{status}}\t{{playerName}}\t{{title}}\t{{artist}}",
            ],
        ) {
            let (flags, title, artist, app) = parse_playerctl_metadata(&out);
            let vol_pct = if !app.is_empty() {
                run_playerctl_stdout(&app, &["volume"])
                    .and_then(|v| parse_playerctl_volume_float(&v))
                    .map_or(UNKNOWN_PERCENT, |v| {
                        (v * 100.0).round().clamp(0.0, 100.0) as u8
                    })
            } else {
                UNKNOWN_PERCENT
            };
            (flags, vol_pct, title, artist, app)
        } else {
            (
                0,
                UNKNOWN_PERCENT,
                String::new(),
                String::new(),
                String::new(),
            )
        };
        if from_playerctl.0 & MEDIA_FLAG_HAS_MEDIA != 0 {
            (
                from_playerctl.0,
                from_playerctl.1,
                from_playerctl.2,
                from_playerctl.3,
                from_playerctl.4,
                String::new(),
            )
        } else {
            sample_media_via_gdbus()
        }
    } else {
        sample_media_via_gdbus()
    };

    if vol_pct == 0 && (flags & MEDIA_FLAG_HAS_MEDIA != 0) {
        flags |= MEDIA_FLAG_MUTED;
    }

    if let Ok(mut guard) = ctrl.lock() {
        if !app.is_empty() {
            guard.active_player = app.clone();
        }
        guard.active_bus_name = bus_name;
        if vol_pct <= 100 && vol_pct > 0 {
            guard.last_nonzero_vol = (f32::from(vol_pct) / 100.0).clamp(0.05, 1.0);
        }
    }

    (flags, vol_pct, title, artist, app)
}

fn execute_media_command(cmd: MediaCommand, ctrl: &Mutex<MediaControlState>) {
    let (player, mut bus_name, last_nonzero) = ctrl.lock().map_or_else(
        |_| (String::new(), String::new(), 0.75),
        |g| {
            (
                g.active_player.clone(),
                g.active_bus_name.clone(),
                g.last_nonzero_vol,
            )
        },
    );

    if playerctl_available() {
        let read_player_vol = || -> Option<f32> {
            run_playerctl_stdout(&player, &["volume"])
                .and_then(|s| parse_playerctl_volume_float(&s))
        };

        let ok = match cmd.action {
            MediaAction::PlayPause => run_playerctl_status(&player, &["play-pause"]),
            MediaAction::Next => run_playerctl_status(&player, &["next"]),
            MediaAction::Previous => run_playerctl_status(&player, &["previous"]),
            MediaAction::VolumeUp => {
                if let Some(cur) = read_player_vol() {
                    let next = (cur + 0.05).clamp(0.0, 1.0);
                    if next > 0.005 {
                        if let Ok(mut guard) = ctrl.lock() {
                            guard.last_nonzero_vol = next.clamp(0.05, 1.0);
                        }
                    }
                    let val = format!("{next:.2}");
                    run_playerctl_status(&player, &["volume", &val])
                } else {
                    run_playerctl_status(&player, &["volume", "0.05+"])
                }
            }
            MediaAction::VolumeDown => {
                if let Some(cur) = read_player_vol() {
                    let next = (cur - 0.05).clamp(0.0, 1.0);
                    if next > 0.005 {
                        if let Ok(mut guard) = ctrl.lock() {
                            guard.last_nonzero_vol = next.clamp(0.05, 1.0);
                        }
                    }
                    let val = format!("{next:.2}");
                    run_playerctl_status(&player, &["volume", &val])
                } else {
                    run_playerctl_status(&player, &["volume", "0.05-"])
                }
            }
            MediaAction::ToggleMute => {
                let current = read_player_vol().unwrap_or(last_nonzero);
                let (target, next_saved) = compute_toggle_mute_target(current, last_nonzero);
                if let Ok(mut guard) = ctrl.lock() {
                    guard.last_nonzero_vol = next_saved;
                }
                let val = format!("{target:.2}");
                run_playerctl_status(&player, &["volume", &val])
            }
            MediaAction::SetVolume => {
                let target = (f32::from(cmd.value.min(100)) / 100.0).clamp(0.0, 1.0);
                if target > 0.005 {
                    if let Ok(mut guard) = ctrl.lock() {
                        guard.last_nonzero_vol = target.clamp(0.05, 1.0);
                    }
                }
                let val = format!("{target:.2}");
                run_playerctl_status(&player, &["volume", &val])
            }
            MediaAction::ShareNowPlaying => true,
        };
        if ok {
            return;
        }
    }

    if bus_name.is_empty() {
        let (_, _, _, _, resolved_app, resolved_bus) = sample_media_via_gdbus();
        if !resolved_bus.is_empty() {
            bus_name = resolved_bus.clone();
            if let Ok(mut guard) = ctrl.lock() {
                guard.active_bus_name = resolved_bus;
                if !resolved_app.is_empty() {
                    guard.active_player = resolved_app;
                }
            }
        }
    }

    let ok = if bus_name.is_empty() {
        matches!(cmd.action, MediaAction::ShareNowPlaying)
    } else {
        match cmd.action {
            MediaAction::PlayPause => gdbus_player_call(&bus_name, "PlayPause"),
            MediaAction::Next => gdbus_player_call(&bus_name, "Next"),
            MediaAction::Previous => gdbus_player_call(&bus_name, "Previous"),
            MediaAction::VolumeUp => {
                let cur = gdbus_get_volume(&bus_name).unwrap_or(last_nonzero);
                let next = (cur + 0.05).clamp(0.0, 1.0);
                if next > 0.005 {
                    if let Ok(mut guard) = ctrl.lock() {
                        guard.last_nonzero_vol = next.clamp(0.05, 1.0);
                    }
                }
                gdbus_set_volume(&bus_name, next)
            }
            MediaAction::VolumeDown => {
                let cur = gdbus_get_volume(&bus_name).unwrap_or(last_nonzero);
                let next = (cur - 0.05).clamp(0.0, 1.0);
                if next > 0.005 {
                    if let Ok(mut guard) = ctrl.lock() {
                        guard.last_nonzero_vol = next.clamp(0.05, 1.0);
                    }
                }
                gdbus_set_volume(&bus_name, next)
            }
            MediaAction::ToggleMute => {
                let current = gdbus_get_volume(&bus_name).unwrap_or(last_nonzero);
                let (target, next_saved) = compute_toggle_mute_target(current, last_nonzero);
                if let Ok(mut guard) = ctrl.lock() {
                    guard.last_nonzero_vol = next_saved;
                }
                gdbus_set_volume(&bus_name, target)
            }
            MediaAction::SetVolume => {
                let target = (f32::from(cmd.value.min(100)) / 100.0).clamp(0.0, 1.0);
                if target > 0.005 {
                    if let Ok(mut guard) = ctrl.lock() {
                        guard.last_nonzero_vol = target.clamp(0.05, 1.0);
                    }
                }
                gdbus_set_volume(&bus_name, target)
            }
            MediaAction::ShareNowPlaying => true,
        }
    };
    if !ok {
        eprintln!(
            "snail-server: media command {:?} failed or no MPRIS player active (player={player:?}, bus={bus_name:?})",
            cmd.action
        );
    }
}

fn run_status(program: &str, args: &[&str]) -> bool {
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

/// Nonblocking background host telemetry + MPRIS service.
pub struct HostTelemetryService {
    stop: Arc<AtomicBool>,
    latest: Arc<Mutex<HostTelemetrySnapshot>>,
    tracker_count: Option<Arc<AtomicU8>>,
    cmd_tx: mpsc::SyncSender<MediaCommand>,
    poller: Option<JoinHandle<()>>,
    worker: Option<JoinHandle<()>>,
}

fn update_latest_media(latest: &Mutex<HostTelemetrySnapshot>, ctrl: &Mutex<MediaControlState>) {
    let (media_flags, media_volume_pct, media_title, media_artist, media_app) =
        sample_media_and_volume(ctrl);
    if let Ok(mut guard) = latest.lock() {
        guard.media_flags = media_flags;
        guard.media_volume_pct = media_volume_pct;
        guard.media_title = media_title;
        guard.media_artist = media_artist;
        guard.media_app = media_app;
    }
}

impl HostTelemetryService {
    /// Starts background telemetry polling and asynchronous media command dispatch.
    pub fn start(tracker_count: Option<Arc<AtomicU8>>) -> Arc<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let latest = Arc::new(Mutex::new(HostTelemetrySnapshot::default()));
        let media_ctrl = Arc::new(Mutex::new(MediaControlState::default()));
        let (cmd_tx, cmd_rx) = mpsc::sync_channel::<MediaCommand>(32);

        let poll_stop = Arc::clone(&stop);
        let poll_latest = Arc::clone(&latest);
        let poll_media_ctrl = Arc::clone(&media_ctrl);
        let poller = thread::Builder::new()
            .name("snailxr-host-telemetry".into())
            .spawn(move || {
                let mut prev_cpu: Option<(u64, u64)> = None;
                while !poll_stop.load(Ordering::Acquire) {
                    let curr_cpu = fs::read_to_string("/proc/stat")
                        .ok()
                        .and_then(|s| parse_proc_stat_totals(&s));
                    let cpu_percent = match (prev_cpu, curr_cpu) {
                        (Some(p), Some(c)) => cpu_percent_from_deltas(p, c),
                        _ => UNKNOWN_PERCENT,
                    };
                    if curr_cpu.is_some() {
                        prev_cpu = curr_cpu;
                    }
                    let (gpu_percent, vram_used_mb, vram_total_mb) = sample_gpu();
                    let (media_flags, media_volume_pct, media_title, media_artist, media_app) =
                        sample_media_and_volume(&poll_media_ctrl);
                    if let Ok(mut guard) = poll_latest.lock() {
                        guard.cpu_percent = cpu_percent;
                        guard.gpu_percent = gpu_percent;
                        guard.vram_used_mb = vram_used_mb;
                        guard.vram_total_mb = vram_total_mb;
                        guard.media_flags = media_flags;
                        guard.media_volume_pct = media_volume_pct;
                        guard.media_title = media_title;
                        guard.media_artist = media_artist;
                        guard.media_app = media_app;
                    }
                    // Interruptible 1s sleep so shutdown stays responsive.
                    for _ in 0..10 {
                        if poll_stop.load(Ordering::Acquire) {
                            break;
                        }
                        thread::sleep(POLL_INTERVAL / 10);
                    }
                }
            })
            .ok();

        let cmd_stop = Arc::clone(&stop);
        let cmd_latest = Arc::clone(&latest);
        let cmd_media_ctrl = Arc::clone(&media_ctrl);
        let worker = thread::Builder::new()
            .name("snailxr-media-cmd".into())
            .spawn(move || {
                while !cmd_stop.load(Ordering::Acquire) {
                    match cmd_rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(cmd) => {
                            execute_media_command(cmd, &cmd_media_ctrl);
                            update_latest_media(&cmd_latest, &cmd_media_ctrl);
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => {}
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
            })
            .ok();

        Arc::new(Self {
            stop,
            latest,
            tracker_count,
            cmd_tx,
            poller,
            worker,
        })
    }

    /// Returns the most recently sampled telemetry snapshot plus live FBT count.
    pub fn snapshot(&self) -> HostTelemetrySnapshot {
        let mut snap = self
            .latest
            .lock()
            .map_or_else(|_| HostTelemetrySnapshot::default(), |g| g.clone());
        if let Some(count) = &self.tracker_count {
            snap.tracker_count = count.load(Ordering::Relaxed);
        }
        snap
    }

    /// Queues a `MediaCommand` for asynchronous execution.
    pub fn dispatch_media_command(&self, cmd: MediaCommand) {
        let _ = self.cmd_tx.try_send(cmd);
    }
}

impl Drop for HostTelemetryService {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.poller.take() {
            let _ = h.join();
        }
        if let Some(h) = self.worker.take() {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_and_computes_cpu_percent() {
        let s1 = "cpu  1000 0 200 8800 0 0 0 0 0 0\ncpu0 500 0 100 4400\n";
        let s2 = "cpu  1250 0 250 9500 0 0 0 0 0 0\n";
        let t1 = parse_proc_stat_totals(s1).unwrap();
        let t2 = parse_proc_stat_totals(s2).unwrap();
        assert_eq!(t1, (10_000, 8_800));
        assert_eq!(t2, (11_000, 9_500));
        assert_eq!(cpu_percent_from_deltas(t1, t2), 30);
        assert_eq!(cpu_percent_from_deltas(t1, t1), 0);
    }

    #[test]
    fn parses_nvidia_smi_csv_output() {
        let parsed = parse_nvidia_smi_csv("47, 5120, 8192\n").unwrap();
        assert_eq!(parsed, (47, 5120, 8192));
        assert!(parse_nvidia_smi_csv("").is_none());
    }

    #[test]
    fn parses_playerctl_metadata_prefers_playing() {
        let raw =
            "Paused\tfirefox\tOld Song\tArtist A\nPlaying\tspotify\tCyberbird\tGabriela Robin\n";
        let (flags, title, artist, app) = parse_playerctl_metadata(raw);
        assert_eq!(
            flags,
            MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL | MEDIA_FLAG_PLAYING
        );
        assert_eq!(title, "Cyberbird");
        assert_eq!(artist, "Gabriela Robin");
        assert_eq!(app, "spotify");
    }

    #[test]
    fn parses_playerctl_metadata_with_volume_and_mute_toggle() {
        let raw = "Paused\tfirefox\t1.0\tOld Song\tArtist A\nPlaying\tspotify\t0.75268\tCyberbird\tGabriela Robin\n";
        let (flags, vol, title, artist, app) = parse_playerctl_metadata_with_volume(raw);
        assert_eq!(
            flags,
            MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL | MEDIA_FLAG_PLAYING
        );
        assert_eq!(vol, 75);
        assert_eq!(title, "Cyberbird");
        assert_eq!(artist, "Gabriela Robin");
        assert_eq!(app, "spotify");

        let muted_raw = "Playing\tspotify\t0.0\tCyberbird\tGabriela Robin\n";
        let (flags, vol, ..) = parse_playerctl_metadata_with_volume(muted_raw);
        assert_ne!(flags & MEDIA_FLAG_MUTED, 0);
        assert_eq!(vol, 0);

        let novol_raw = "Paused\tmpv\t\tClip\tAuthor\n";
        let (flags, vol, title, _, app) = parse_playerctl_metadata_with_volume(novol_raw);
        assert_eq!(flags, MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL);
        assert_eq!(vol, UNKNOWN_PERCENT);
        assert_eq!(title, "Clip");
        assert_eq!(app, "mpv");

        assert_eq!(parse_playerctl_volume_float("0.642\n"), Some(0.642));
        // Mute remembers last nonzero volume; unmute restores it.
        let (tgt, saved) = compute_toggle_mute_target(0.65, 0.75);
        assert_eq!(tgt, 0.0);
        assert!((saved - 0.65).abs() < 1e-5);
        let (tgt2, _) = compute_toggle_mute_target(0.0, saved);
        assert!((tgt2 - 0.65).abs() < 1e-5);
    }

    #[test]
    fn parses_wpctl_and_pactl_volumes() {
        assert_eq!(parse_wpctl_volume("Volume: 0.65\n"), Some((65, false)));
        assert_eq!(
            parse_wpctl_volume("Volume: 0.40 [MUTED]\n"),
            Some((40, true))
        );
        assert_eq!(
            parse_pactl_volume("Volume: front-left: 49152 /  75% / -7.49 dB", "Mute: yes\n"),
            Some((75, true))
        );
    }

    #[test]
    fn truncate_utf8_never_splits_multibyte_chars() {
        let s = "Canción ♫ largo";
        let t = truncate_utf8(s, 7);
        assert_eq!(t, "Canció");
    }

    #[test]
    fn parses_gdbus_mpris_names_props_and_volume() {
        let list = "(['org.freedesktop.DBus', 'org.mpris.MediaPlayer2.firefox.instance_1_274', 'org.mpris.MediaPlayer2.spotify'],)";
        let names = parse_gdbus_mpris_bus_names(list);
        assert_eq!(
            names,
            vec![
                "org.mpris.MediaPlayer2.firefox.instance_1_274",
                "org.mpris.MediaPlayer2.spotify",
            ]
        );
        assert_eq!(
            mpris_friendly_app_name("org.mpris.MediaPlayer2.spotify"),
            "spotify"
        );
        assert_eq!(
            mpris_friendly_app_name("org.mpris.MediaPlayer2.firefox.instance_1_274"),
            "firefox"
        );

        let spotify = "({'PlaybackStatus': <'Playing'>, 'LoopStatus': <'Playlist'>, 'Metadata': <{'mpris:trackid': <'/com/spotify/track/2j5'>, 'xesam:artist': <['Nsqk']>, 'xesam:title': <'Dientes De Fierro'>}>, 'Volume': <0.50536354619668877>, 'CanControl': <true>},)";
        let parsed = parse_gdbus_player_props("org.mpris.MediaPlayer2.spotify", spotify).unwrap();
        assert_eq!(
            parsed,
            (
                MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL | MEDIA_FLAG_PLAYING,
                51,
                "Dientes De Fierro".to_owned(),
                "Nsqk".to_owned(),
                "spotify".to_owned(),
            )
        );

        // Double-quoted strings containing apostrophes, multiple artists, and muted volume.
        let tricky = r#"({'PlaybackStatus': <'Paused'>, 'Metadata': <{'xesam:artist': <['A', "O'Neill"]>, 'xesam:title': <"Don't Stop">}>, 'Volume': <double 0.0>, 'CanControl': <true>},)"#;
        let parsed_tricky = parse_gdbus_player_props("org.mpris.MediaPlayer2.vlc", tricky).unwrap();
        assert_eq!(
            parsed_tricky,
            (
                MEDIA_FLAG_HAS_MEDIA | MEDIA_FLAG_CAN_CONTROL | MEDIA_FLAG_MUTED,
                0,
                "Don't Stop".to_owned(),
                "A, O'Neill".to_owned(),
                "vlc".to_owned(),
            )
        );

        let firefox = "({'PlaybackStatus': <'Paused'>, 'Metadata': <{'xesam:title': <'(Impossible Demon) Stalemate by Nox 55%'>, 'xesam:artist': <['SrGuillester']>}>, 'Volume': <1.0>, 'CanControl': <true>},)";
        let parsed_ff =
            parse_gdbus_player_props("org.mpris.MediaPlayer2.firefox.instance_1_274", firefox)
                .unwrap();
        assert_eq!(parsed_ff.4, "firefox");
        assert_eq!(parsed_ff.1, 100);
        assert_eq!(parsed_ff.0 & MEDIA_FLAG_PLAYING, 0);

        let stopped = "({'PlaybackStatus': <'Stopped'>, 'Metadata': <{}>, 'Volume': <0.5>},)";
        assert!(parse_gdbus_player_props("org.mpris.MediaPlayer2.mpv", stopped).is_none());

        assert_eq!(parse_gdbus_volume("(<0.505>,)"), Some(0.505));
        assert_eq!(parse_gdbus_volume("(<double 0.0>,)"), Some(0.0));
        assert_eq!(parse_gdbus_volume("(<1.5>,)"), Some(1.0));
    }
}
