//! Host telemetry sampler and MPRIS / player-volume controller (`OVERLAY_EX_V1`).
//!
//! Runs a low-rate background poller so the real-time PCVR video and tracking
//! loops never block on `/proc/stat`, `nvidia-smi`, or `playerctl`.
//! Media volume controls exclusively target the active MPRIS media player
//! (`playerctl volume`), never the global system audio sink.

use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{mpsc, Arc, Mutex};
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
    last_nonzero_vol: f32,
}

impl Default for MediaControlState {
    fn default() -> Self {
        Self {
            active_player: String::new(),
            last_nonzero_vol: 0.75,
        }
    }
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

fn sample_media_and_volume(ctrl: &Mutex<MediaControlState>) -> (u8, u8, String, String, String) {
    let (mut flags, vol_pct, title, artist, app) = if let Some(out) = run_command_stdout(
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

    if vol_pct == 0 && (flags & MEDIA_FLAG_HAS_MEDIA != 0) {
        flags |= MEDIA_FLAG_MUTED;
    }

    if let Ok(mut guard) = ctrl.lock() {
        if !app.is_empty() {
            guard.active_player = app.clone();
        }
        if vol_pct <= 100 && vol_pct > 0 {
            guard.last_nonzero_vol = (f32::from(vol_pct) / 100.0).clamp(0.05, 1.0);
        }
    }

    (flags, vol_pct, title, artist, app)
}

fn execute_media_command(cmd: MediaCommand, ctrl: &Mutex<MediaControlState>) {
    let (player, last_nonzero) = ctrl.lock().map_or_else(
        |_| (String::new(), 0.75),
        |g| (g.active_player.clone(), g.last_nonzero_vol),
    );

    let read_player_vol = || -> Option<f32> {
        run_playerctl_stdout(&player, &["volume"]).and_then(|s| parse_playerctl_volume_float(&s))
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
    if !ok {
        eprintln!(
            "snail-server: media command {:?} failed or no MPRIS player active (player={player:?})",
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
}
