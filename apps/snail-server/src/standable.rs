//! Standable FBE (v3.1+) native Linux bridge (`driver_standable.so`).
//!
//! Spawns the out-of-process `snail-standable-host` OpenVR driver sidecar only
//! while [`BodySource::Standable`] is selected, then streams head/controller
//! poses and receives proxy body trackers over a Unix socket using the shared
//! framing session loop in [`crate::slimevr`].

use std::fs;
use std::io;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use snail_core::PoseSample;
use snail_local_ipc::{effective_uid, BodySnapshot, LatestPoseInputSlot, TouchPlusControllerState};

use crate::body_source::{BodySource, BodySourceGate};
use crate::dashboard_overlay::DashboardOverlayHub;
use crate::desktop::DesktopLink;
use crate::games::steam::{steam_roots, SteamKind};
use crate::slimevr::{
    publish_body, run_connected_session, BodyOut, SlimeVrInputHandle, SlimeVrInputState,
};

const START_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const AUDIO_SINK_WAIT_TIMEOUT: Duration = Duration::from_secs(10);
const AUDIO_SINK_POLL_INTERVAL: Duration = Duration::from_millis(500);
const HOST_READY_TIMEOUT: Duration = Duration::from_secs(10);
const HOST_STOP_TIMEOUT: Duration = Duration::from_millis(1500);
const STANDABLE_FOLDER: &str = "Standable Full Body Estimation";
const DRIVER_REL_PATH: &str = "bin/linux64/driver_standable.so";
const HOST_BIN_NAME: &str = "snail-standable-host";
/// Loopback TCP port hard-coded in `driver_standable.so`. It falls inside the
/// default Linux ephemeral range (32768-60999), so any program may be handed it.
/// The driver aborts the whole host process when it cannot bind it.
const DRIVER_PORT: u16 = 39741;
/// Loopback TCP port bound by Standable's UI application (`Standable.exe`).
const UI_PORT: u16 = 39742;
/// Steam AppID of Standable: Full Body Estimation.
pub const STANDABLE_STEAM_APP_ID: u32 = 2_370_570;
const UI_LAUNCH_COOLDOWN: Duration = Duration::from_secs(8);
const UI_QUIT_GRACE: Duration = Duration::from_millis(2500);

static LAST_UI_LAUNCH: OnceLock<Mutex<Option<Instant>>> = OnceLock::new();

/// Whether auto-launching / auto-closing Standable's UI is enabled (`SNAILXR_STANDABLE_UI=0` disables it).
pub fn standable_ui_auto_enabled() -> bool {
    std::env::var("SNAILXR_STANDABLE_UI")
        .map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false"))
}

fn is_standable_exe_argv0(argv0: &str) -> bool {
    let normalized = argv0.trim().replace('\\', "/");
    normalized
        .rsplit('/')
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("standable.exe"))
}

/// Finds same-user PIDs running `Standable.exe` (never matching Steam or Proton wrapper processes).
pub fn find_standable_ui_pids() -> Vec<u32> {
    let uid = effective_uid();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };
    let mut pids = Vec::new();
    for entry in entries.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let path = entry.path();
        let Ok(meta) = fs::metadata(&path) else {
            continue;
        };
        if meta.uid() != uid {
            continue;
        }
        let Ok(cmdline) = fs::read(path.join("cmdline")) else {
            continue;
        };
        let Some(argv0_bytes) = cmdline.split(|&b| b == 0).next() else {
            continue;
        };
        let argv0 = String::from_utf8_lossy(argv0_bytes);
        if is_standable_exe_argv0(&argv0) {
            pids.push(pid);
        }
    }
    pids
}

/// Returns true when Standable's UI application is already running.
pub fn is_standable_ui_running(hub: Option<&DashboardOverlayHub>) -> bool {
    hub.is_some_and(DashboardOverlayHub::is_connected)
        || !find_standable_ui_pids().is_empty()
        || loopback_port_in_use(UI_PORT)
}

fn detect_standable_steam_kind() -> Option<SteamKind> {
    if let Some(home) = std::env::var_os("HOME").filter(|h| !h.is_empty()) {
        let manifest = format!("steamapps/appmanifest_{STANDABLE_STEAM_APP_ID}.acf");
        for root in steam_roots(&PathBuf::from(home)) {
            for lib in root.libraries() {
                if lib.join(&manifest).is_file() {
                    return Some(root.kind);
                }
            }
        }
    }
    if in_path("steam") {
        Some(SteamKind::Native)
    } else if in_path("flatpak") {
        Some(SteamKind::Flatpak)
    } else {
        None
    }
}

fn in_path(program: &str) -> bool {
    std::env::var_os("PATH")
        .is_some_and(|path| std::env::split_paths(&path).any(|dir| dir.join(program).is_file()))
}

/// Launches Standable's UI through Steam if it is not already running (cooldown-protected).
pub fn launch_standable_ui_if_needed(hub: Option<&DashboardOverlayHub>) {
    if !standable_ui_auto_enabled() || is_standable_ui_running(hub) {
        return;
    }
    let lock = LAST_UI_LAUNCH.get_or_init(|| Mutex::new(None));
    {
        let mut last = lock.lock().unwrap_or_else(|p| p.into_inner());
        if last.is_some_and(|at| at.elapsed() < UI_LAUNCH_COOLDOWN) {
            return;
        }
        *last = Some(Instant::now());
    }
    let Some(kind) = detect_standable_steam_kind() else {
        eprintln!("snail-server: cannot auto-launch Standable UI: Steam was not found");
        return;
    };
    let use_scope = in_path("systemd-run") && std::env::var_os("XDG_RUNTIME_DIR").is_some();
    let mut args: Vec<String> = Vec::new();
    if use_scope {
        args.extend(
            ["systemd-run", "--user", "--scope", "--quiet", "--collect"]
                .into_iter()
                .map(str::to_owned),
        );
    }
    match kind {
        SteamKind::Native => args.push("steam".into()),
        SteamKind::Flatpak => {
            args.extend(
                ["flatpak", "run", "com.valvesoftware.Steam"]
                    .into_iter()
                    .map(str::to_owned),
            );
        }
    }
    args.push(format!("steam://rungameid/{STANDABLE_STEAM_APP_ID}"));

    let mut cmd = Command::new(&args[0]);
    cmd.args(&args[1..])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        cmd.env_remove(name);
    }
    match cmd.spawn() {
        Ok(mut child) => {
            println!("STANDABLE launching UI via Steam (AppID {STANDABLE_STEAM_APP_ID})");
            let _ = thread::Builder::new()
                .name("standable-ui-launch".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(err) => {
            eprintln!("snail-server: failed to auto-launch Standable UI via Steam: {err}");
        }
    }
}

/// Gracefully closes Standable's UI when leaving Standable tracking: first sends
/// OpenVR `VREvent_Quit`, then falls back to `SIGTERM` on `Standable.exe` only.
pub fn stop_standable_ui(hub: Option<&DashboardOverlayHub>) {
    if !standable_ui_auto_enabled() {
        return;
    }
    let initial_pids = find_standable_ui_pids();
    if initial_pids.is_empty() && !hub.is_some_and(DashboardOverlayHub::is_connected) {
        return;
    }
    if let Some(hub) = hub {
        if hub.is_connected() {
            println!("STANDABLE sending graceful OpenVR quit to UI");
            hub.request_quit();
        }
    }
    let deadline = Instant::now() + UI_QUIT_GRACE;
    while Instant::now() < deadline {
        if find_standable_ui_pids().is_empty() {
            println!("STANDABLE UI closed cleanly");
            return;
        }
        thread::sleep(Duration::from_millis(100));
    }
    let remaining = find_standable_ui_pids();
    if remaining.is_empty() {
        return;
    }
    println!(
        "STANDABLE UI still running after graceful quit; sending SIGTERM to {:?}",
        remaining
    );
    for pid in remaining {
        let _ = Command::new("kill")
            .args(["-TERM", &pid.to_string()])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
}

/// Whether the native Standable bridge is enabled (`SNAILXR_STANDABLE=0` disables it).
pub fn standable_enabled() -> bool {
    std::env::var("SNAILXR_STANDABLE")
        .map_or(true, |v| v != "0" && !v.eq_ignore_ascii_case("false"))
}

pub fn has_native_driver(dir: &Path) -> bool {
    dir.join(DRIVER_REL_PATH).is_file()
}

/// Discovers the Standable FBE v3.1+ install directory containing `bin/linux64/driver_standable.so`.
pub fn discover_standable_dir() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("SNAILXR_STANDABLE_DIR") {
        let dir = PathBuf::from(explicit);
        if !dir.as_os_str().is_empty() && has_native_driver(&dir) {
            return Some(dir);
        }
    }

    if let Some(vrpath) = openvrpaths_file() {
        for candidate in external_drivers_from_vrpath(&vrpath) {
            if has_native_driver(&candidate) {
                return Some(candidate);
            }
        }
    }

    default_steam_standable_dirs()
        .into_iter()
        .find(|candidate| has_native_driver(candidate))
}

/// Discovers the `snail-standable-host` sidecar executable.
pub fn discover_host_binary() -> Option<PathBuf> {
    if let Some(explicit) = std::env::var_os("SNAILXR_STANDABLE_HOST") {
        let path = PathBuf::from(explicit);
        if path.is_file() {
            return Some(path);
        }
    }

    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            let sibling = dir.join(HOST_BIN_NAME);
            if sibling.is_file() {
                return Some(sibling);
            }
        }
    }

    if let Some(home) = std::env::var_os("HOME") {
        let installed = PathBuf::from(home)
            .join(".local/share/snailxr/current/bin")
            .join(HOST_BIN_NAME);
        if installed.is_file() {
            return Some(installed);
        }
    }

    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let candidate = dir.join(HOST_BIN_NAME);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn openvrpaths_file() -> Option<PathBuf> {
    if let Some(xdg) = std::env::var_os("XDG_CONFIG_HOME") {
        if !xdg.is_empty() {
            return Some(PathBuf::from(xdg).join("openvr/openvrpaths.vrpath"));
        }
    }
    let home = std::env::var_os("HOME")?;
    if home.is_empty() {
        return None;
    }
    Some(PathBuf::from(home).join(".config/openvr/openvrpaths.vrpath"))
}

fn default_steam_standable_dirs() -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    let Some(home) = std::env::var_os("HOME") else {
        return dirs;
    };
    if home.is_empty() {
        return dirs;
    }
    let home = PathBuf::from(home);
    for rel in [
        ".local/share/Steam/steamapps/common",
        ".steam/steam/steamapps/common",
        ".steam/root/steamapps/common",
        ".var/app/com.valvesoftware.Steam/.local/share/Steam/steamapps/common",
    ] {
        dirs.push(home.join(rel).join(STANDABLE_FOLDER));
    }
    dirs
}

fn external_drivers_from_vrpath(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    parse_external_drivers_json(&text)
        .into_iter()
        .map(PathBuf::from)
        .collect()
}

/// Extracts quoted strings inside `"external_drivers": [ ... ]` using pure `std`.
fn parse_external_drivers_json(json: &str) -> Vec<String> {
    let Some(key_pos) = json.find("\"external_drivers\"") else {
        return Vec::new();
    };
    let rest = &json[key_pos + "\"external_drivers\"".len()..];
    let Some(colon_pos) = rest.find(':') else {
        return Vec::new();
    };
    let after_colon = rest[colon_pos + 1..].trim_start();
    if !after_colon.starts_with('[') {
        return Vec::new();
    }
    let mut out = Vec::new();
    let mut chars = after_colon[1..].chars();
    while let Some(c) = chars.next() {
        match c {
            ']' => break,
            '"' => {
                let mut item = String::new();
                while let Some(sc) = chars.next() {
                    match sc {
                        '"' => break,
                        '\\' => {
                            if let Some(esc) = chars.next() {
                                match esc {
                                    '\\' | '"' | '/' => item.push(esc),
                                    'n' => item.push('\n'),
                                    'r' => item.push('\r'),
                                    't' => item.push('\t'),
                                    other => {
                                        item.push('\\');
                                        item.push(other);
                                    }
                                }
                            }
                        }
                        other => item.push(other),
                    }
                }
                if !item.is_empty() {
                    out.push(item);
                }
            }
            _ => {}
        }
    }
    out
}

/// Whether another program holds `port` on loopback. Other bind errors are left
/// for the driver itself to report.
fn loopback_port_in_use(port: u16) -> bool {
    matches!(
        TcpListener::bind((Ipv4Addr::LOCALHOST, port)),
        Err(err) if err.kind() == io::ErrorKind::AddrInUse
    )
}

/// Whether `pactl list short sinks` reports at least one sink with a nonzero
/// channel count. `driver_standable.so` initializes miniaudio against
/// PulseAudio/PipeWire-Pulse and aborts in `pa_channel_map_init_extend` when
/// the server is reachable yet exposes no usable sinks.
fn pulse_sinks_ready(short_sinks_stdout: &str) -> bool {
    short_sinks_stdout.lines().any(|line| {
        let mut fields = line.split_whitespace();
        let (Some(_idx), Some(name)) = (fields.next(), fields.next()) else {
            return false;
        };
        !name.is_empty() && !fields.any(|token| token == "0ch")
    })
}

/// Returns `true` only when PulseAudio/PipeWire-Pulse responds to `pactl list
/// short sinks` successfully yet lists no usable sink. If `pactl` is missing
/// or the daemon is unreachable, returns `false` so startup is never blocked.
fn pulse_audio_missing_sinks() -> bool {
    let Ok(output) = Command::new("pactl")
        .args(["list", "short", "sinks"])
        .env("LC_ALL", "C")
        .stdin(Stdio::null())
        .output()
    else {
        return false;
    };
    if !output.status.success() {
        return false;
    }
    !pulse_sinks_ready(&String::from_utf8_lossy(&output.stdout))
}

/// Socket inodes bound to local `port` in the contents of `/proc/net/tcp`.
fn tcp_inodes_for_port(table: &str, port: u16) -> Vec<u64> {
    table
        .lines()
        .skip(1)
        .filter_map(|line| {
            let fields: Vec<&str> = line.split_whitespace().collect();
            let (_, local_port) = fields.get(1)?.rsplit_once(':')?;
            if u16::from_str_radix(local_port, 16).ok()? != port {
                return None;
            }
            // Sockets without an owner (TIME_WAIT) report inode 0.
            fields.get(9)?.parse().ok().filter(|inode| *inode != 0)
        })
        .collect()
}

/// Best-effort `name (pid N)` of the process using local TCP `port`. Only
/// processes of the same user can be identified.
fn port_owner(port: u16) -> Option<String> {
    let table = fs::read_to_string("/proc/net/tcp").ok()?;
    let targets: Vec<PathBuf> = tcp_inodes_for_port(&table, port)
        .into_iter()
        .map(|inode| PathBuf::from(format!("socket:[{inode}]")))
        .collect();
    if targets.is_empty() {
        return None;
    }
    for entry in fs::read_dir("/proc").ok()?.flatten() {
        let Some(pid) = entry
            .file_name()
            .to_str()
            .and_then(|name| name.parse::<u32>().ok())
        else {
            continue;
        };
        let Ok(fds) = fs::read_dir(entry.path().join("fd")) else {
            continue;
        };
        let owns_port = fds
            .flatten()
            .any(|fd| fs::read_link(fd.path()).is_ok_and(|link| targets.contains(&link)));
        if owns_port {
            let name = fs::read_to_string(entry.path().join("comm")).unwrap_or_default();
            return Some(format!("{} (pid {pid})", name.trim()));
        }
    }
    None
}

fn standable_socket_path() -> PathBuf {
    let pid = std::process::id();
    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        if !xdg.is_empty() {
            let dir = PathBuf::from(xdg).join("snailxr");
            if fs::create_dir_all(&dir).is_ok() {
                return dir.join(format!("standable-{pid}.sock"));
            }
        }
    }
    PathBuf::from(format!("/tmp/snailxr-standable-{pid}.sock"))
}

/// Nonblocking handle used by `PoseInputTrackingSink` to feed Quest poses to Standable.
#[derive(Clone)]
pub struct StandableInputHandle(SlimeVrInputHandle);

impl StandableInputHandle {
    pub fn update(
        &self,
        pose_seq: u32,
        pose_time_pc_ns: u64,
        head: PoseSample,
        controllers: [TouchPlusControllerState; 2],
    ) {
        self.0.update(pose_seq, pose_time_pc_ns, head, controllers);
    }

    pub fn clear(&self) {
        self.0.clear();
    }
}

/// Manages `snail-standable-host` lifecycle while [`BodySource::Standable`] is active.
pub struct StandableBridge {
    stop: Arc<AtomicBool>,
    connected: Arc<AtomicBool>,
    handle: StandableInputHandle,
    thread: Option<JoinHandle<()>>,
}

impl StandableBridge {
    /// Starts the Standable bridge gated on `gate.active() == BodySource::Standable`.
    pub fn start_gated(slot: Arc<LatestPoseInputSlot>, gate: Arc<BodySourceGate>) -> Self {
        Self::start_gated_with_ui(slot, gate, None, None)
    }

    /// Starts the Standable bridge wired to the virtual desktop monitor list and
    /// dashboard overlay hub for auto-launching and auto-closing Standable's UI.
    pub fn start_gated_with_ui(
        slot: Arc<LatestPoseInputSlot>,
        gate: Arc<BodySourceGate>,
        desktop_link: Option<Arc<DesktopLink>>,
        dashboard_hub: Option<Arc<DashboardOverlayHub>>,
    ) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (slime_handle, input, tracker_count) = SlimeVrInputHandle::new(
            Arc::clone(&slot),
            Some(Arc::clone(&gate)),
            BodySource::Standable,
        );
        let handle = StandableInputHandle(slime_handle);
        let worker_stop = Arc::clone(&stop);
        let connected = Arc::new(AtomicBool::new(false));
        let worker_connected = Arc::clone(&connected);
        let thread = thread::Builder::new()
            .name("snailxr-standable-bridge".into())
            .spawn(move || {
                run_standable_worker(
                    slot,
                    input,
                    gate,
                    worker_stop,
                    tracker_count,
                    &worker_connected,
                    desktop_link,
                    dashboard_hub,
                )
            })
            .ok();
        Self {
            stop,
            connected,
            handle,
            thread,
        }
    }

    pub fn input_handle(&self) -> StandableInputHandle {
        self.handle.clone()
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Acquire)
    }

    pub fn shutdown(mut self) {
        self.stop_worker();
    }

    fn stop_worker(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for StandableBridge {
    fn drop(&mut self) {
        self.stop_worker();
    }
}

#[allow(clippy::too_many_arguments)]
fn run_standable_worker(
    slot: Arc<LatestPoseInputSlot>,
    input: Arc<Mutex<SlimeVrInputState>>,
    gate: Arc<BodySourceGate>,
    stop: Arc<AtomicBool>,
    tracker_count: Arc<AtomicU8>,
    connected: &AtomicBool,
    desktop_link: Option<Arc<DesktopLink>>,
    dashboard_hub: Option<Arc<DashboardOverlayHub>>,
) {
    let mut next_attempt = Instant::now();
    let mut warned_missing = false;
    let mut warned_port = false;
    let mut warned_audio = false;
    let mut audio_wait_since: Option<Instant> = None;
    let mut body_revision = 0_u32;
    let mut was_selected = false;

    while !stop.load(Ordering::Acquire) {
        let selected = gate.active() == BodySource::Standable;
        if let Some(link) = &desktop_link {
            link.set_standable_available(selected);
        }
        if !selected {
            if was_selected {
                was_selected = false;
                stop_standable_ui(dashboard_hub.as_deref());
            }
            warned_missing = false;
            warned_port = false;
            warned_audio = false;
            audio_wait_since = None;
            thread::sleep(Duration::from_millis(50));
            continue;
        }
        was_selected = true;
        if dashboard_hub
            .as_deref()
            .is_some_and(DashboardOverlayHub::take_standable_launch_request)
        {
            launch_standable_ui_if_needed(dashboard_hub.as_deref());
        }
        if Instant::now() < next_attempt {
            thread::sleep(Duration::from_millis(50));
            continue;
        }

        let Some(host_bin) = discover_host_binary() else {
            if !warned_missing {
                eprintln!(
                    "snail-server: Standable selected, but '{HOST_BIN_NAME}' binary was not found"
                );
                warned_missing = true;
            }
            next_attempt = Instant::now() + START_RETRY_BACKOFF;
            continue;
        };
        let Some(standable_dir) = discover_standable_dir() else {
            if !warned_missing {
                eprintln!(
                    "snail-server: Standable selected, but Standable v3.1+ ({DRIVER_REL_PATH}) was not found"
                );
                warned_missing = true;
            }
            next_attempt = Instant::now() + START_RETRY_BACKOFF;
            continue;
        };
        warned_missing = false;

        // Starting the host now would only abort and dump core on every retry.
        if loopback_port_in_use(DRIVER_PORT) {
            if !warned_port {
                let owner = port_owner(DRIVER_PORT).unwrap_or_else(|| "another program".into());
                eprintln!(
                    "snail-server: Standable cannot start: TCP port {DRIVER_PORT} is in use by {owner}. \
                     Restart that program; to keep the port free, run install.sh --with-standable-ports. \
                     Waiting for the port..."
                );
                warned_port = true;
            }
            next_attempt = Instant::now() + START_RETRY_BACKOFF;
            continue;
        }
        if warned_port {
            println!("STANDABLE port {DRIVER_PORT} is free again; starting host");
            warned_port = false;
        }

        // `driver_standable.so` aborts inside `pa_channel_map_init_extend` if
        // PipeWire-Pulse is reachable before WirePlumber registers any sinks.
        if pulse_audio_missing_sinks() {
            let started = *audio_wait_since.get_or_insert_with(Instant::now);
            if started.elapsed() < AUDIO_SINK_WAIT_TIMEOUT {
                if !warned_audio {
                    eprintln!(
                        "snail-server: Standable waiting for a PulseAudio/PipeWire audio sink before starting host..."
                    );
                    warned_audio = true;
                }
                next_attempt = Instant::now() + AUDIO_SINK_POLL_INTERVAL;
                continue;
            }
            if warned_audio {
                eprintln!(
                    "snail-server: Standable audio sink wait timed out after {}s; starting host anyway",
                    AUDIO_SINK_WAIT_TIMEOUT.as_secs()
                );
                warned_audio = false;
            }
        } else {
            if warned_audio {
                println!("STANDABLE audio sink is ready; starting host");
                warned_audio = false;
            }
            audio_wait_since = None;
        }

        let sock_path = standable_socket_path();
        let _ = fs::remove_file(&sock_path);

        let mut child = match Command::new(&host_bin)
            .arg("--driver-dir")
            .arg(&standable_dir)
            .arg("--socket")
            .arg(&sock_path)
            .arg("--oneshot")
            .stdin(Stdio::null())
            .stdout(Stdio::inherit())
            .stderr(Stdio::inherit())
            .spawn()
        {
            Ok(child) => child,
            Err(err) => {
                eprintln!(
                    "snail-server: failed to start {}: {err}",
                    host_bin.display()
                );
                next_attempt = Instant::now() + START_RETRY_BACKOFF;
                continue;
            }
        };

        let stream = match wait_for_host_socket(&mut child, &sock_path, &gate, &stop) {
            Some(stream) => stream,
            None => {
                // Never connected: `--oneshot` will not see EOF, so stop immediately.
                stop_host_child(&mut child, &sock_path, false);
                next_attempt = Instant::now() + START_RETRY_BACKOFF;
                continue;
            }
        };

        println!(
            "STANDABLE host started ({}) using {}",
            sock_path.display(),
            standable_dir.display()
        );
        connected.store(true, Ordering::Release);
        launch_standable_ui_if_needed(dashboard_hub.as_deref());

        run_connected_session(
            stream,
            &sock_path,
            BodyOut {
                slot: &slot,
                gate: Some(&gate),
                source: BodySource::Standable,
                exit_when_unselected: true,
            },
            &input,
            &stop,
            &tracker_count,
            &mut body_revision,
        );

        connected.store(false, Ordering::Release);
        tracker_count.store(0, Ordering::Relaxed);
        publish_body(
            &slot,
            Some(&gate),
            BodySource::Standable,
            BodySnapshot::EMPTY,
        );
        stop_host_child(&mut child, &sock_path, true);

        if stop.load(Ordering::Acquire) || gate.active() != BodySource::Standable {
            if let Some(link) = &desktop_link {
                link.set_standable_available(false);
            }
            if was_selected {
                was_selected = false;
                stop_standable_ui(dashboard_hub.as_deref());
            }
        } else {
            println!("STANDABLE host disconnected; retrying...");
            next_attempt = Instant::now() + START_RETRY_BACKOFF;
        }
    }
    if let Some(link) = &desktop_link {
        link.set_standable_available(false);
    }
    if was_selected {
        stop_standable_ui(dashboard_hub.as_deref());
    }
}

fn wait_for_host_socket(
    child: &mut Child,
    sock_path: &Path,
    gate: &BodySourceGate,
    stop: &AtomicBool,
) -> Option<UnixStream> {
    let deadline = Instant::now() + HOST_READY_TIMEOUT;
    while Instant::now() < deadline {
        if stop.load(Ordering::Acquire) || gate.active() != BodySource::Standable {
            return None;
        }
        match child.try_wait() {
            Ok(Some(status)) => {
                eprintln!("snail-server: snail-standable-host exited early with {status}");
                return None;
            }
            Ok(None) => {}
            Err(err) => {
                eprintln!("snail-server: failed waiting for snail-standable-host: {err}");
                return None;
            }
        }
        if sock_path.exists() {
            if let Ok(stream) = UnixStream::connect(sock_path) {
                if stream.set_nonblocking(true).is_ok() {
                    return Some(stream);
                }
            }
        }
        thread::sleep(Duration::from_millis(25));
    }
    eprintln!(
        "snail-server: timed out waiting for Standable host socket {}",
        sock_path.display()
    );
    None
}

fn stop_host_child(child: &mut Child, sock_path: &Path, wait_for_eof: bool) {
    // `--oneshot` exits on EOF when the UnixStream drops; wait briefly for
    // graceful Cleanup() before escalating to SIGKILL. If we never connected,
    // skip the 1.5 s wait since no EOF will ever arrive.
    if wait_for_eof {
        let deadline = Instant::now() + HOST_STOP_TIMEOUT;
        while Instant::now() < deadline {
            match child.try_wait() {
                Ok(Some(_)) => {
                    let _ = fs::remove_file(sock_path);
                    return;
                }
                Ok(None) => thread::sleep(Duration::from_millis(20)),
                Err(_) => break,
            }
        }
    }
    let _ = child.kill();
    let _ = child.wait();
    let _ = fs::remove_file(sock_path);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_external_drivers_from_openvrpaths() {
        let json = r#"{
            "runtime": ["/home/u/.local/share/snailxr/current/openvr"],
            "external_drivers": [
                "S:\\steamapps\\common\\Standable Full Body Estimation",
                "/home/u/.local/share/Steam/steamapps/common/Standable Full Body Estimation"
            ],
            "version": 1
        }"#;
        assert_eq!(
            parse_external_drivers_json(json),
            vec![
                "S:\\steamapps\\common\\Standable Full Body Estimation",
                "/home/u/.local/share/Steam/steamapps/common/Standable Full Body Estimation",
            ]
        );
    }

    #[test]
    fn parses_null_external_drivers_as_empty() {
        let json = r#"{"external_drivers": null, "runtime": [], "version": 1}"#;
        assert!(parse_external_drivers_json(json).is_empty());
    }

    #[test]
    fn detects_port_in_use_and_its_owner() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        assert!(loopback_port_in_use(port));
        let owner = port_owner(port).unwrap();
        assert!(owner.ends_with(&format!("(pid {})", std::process::id())));
    }

    #[test]
    fn parses_proc_net_tcp_by_local_port() {
        // 0x9B3D = 39741: a listener, its TIME_WAIT leftover, a client whose
        // *remote* port matches, and an unrelated listener.
        let table = "\
  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode
   0: 0100007F:9B3D 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 111 1 0
   1: 0100007F:9B3D 0100007F:D6F0 06 00000000:00000000 00:00000000 00000000     0        0 0 3 0
   2: 0100007F:D6F0 0100007F:9B3D 01 00000000:00000000 00:00000000 00000000  1000        0 222 1 0
   3: 0100007F:9B3E 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 333 1 0
";
        assert_eq!(tcp_inodes_for_port(table, DRIVER_PORT), vec![111]);
    }

    #[test]
    fn pulse_sinks_ready_requires_a_sink_with_nonzero_channels() {
        assert!(!pulse_sinks_ready(""));
        assert!(!pulse_sinks_ready("   \n\n"));
        assert!(!pulse_sinks_ready(
            "0\tauto_null\tPipeWire\ts16le 0ch 48000Hz\tSUSPENDED\n"
        ));
        assert!(pulse_sinks_ready(
            "101\tsnailxr_audio\tPipeWire\ts16le 2ch 48000Hz\tSUSPENDED\n"
        ));
        assert!(pulse_sinks_ready(
            "0\tauto_null\tPipeWire\ts16le 0ch 48000Hz\tSUSPENDED\n\
             65\talsa_output.pci-0000_00_1f.3.analog-stereo\tPipeWire\ts32le 2ch 48000Hz\tRUNNING\n"
        ));
    }

    #[test]
    fn gated_standable_clear_leaves_estimated_trackers_intact() {
        use crate::body::tests::slot;
        use snail_local_ipc::{body_flags, body_roles, BodyTrackerState};

        let slot = Arc::new(slot());
        let gate = Arc::new(BodySourceGate::new(BodySource::Estimated));
        let mut estimated = BodySnapshot {
            revision: 1,
            count: 1,
            ..BodySnapshot::EMPTY
        };
        estimated.trackers[0] = BodyTrackerState {
            role: body_roles::WAIST,
            flags: body_flags::VALID,
            pose: snail_core::Pose::IDENTITY,
            confidence: 1.0,
        };
        gate.publish(BodySource::Estimated, &slot, estimated)
            .unwrap();

        let bridge = StandableBridge::start_gated(Arc::clone(&slot), Arc::clone(&gate));
        bridge.input_handle().clear();
        assert_eq!(slot.try_snapshot_body().unwrap().count, 1);
        bridge.shutdown();
        assert_eq!(slot.try_snapshot_body().unwrap().count, 1);
    }

    #[test]
    fn matches_only_standable_exe_not_steam_or_proton_wrappers() {
        assert!(is_standable_exe_argv0(
            r"S:\steamapps\common\Standable Full Body Estimation\Standable.exe"
        ));
        assert!(is_standable_exe_argv0("/path/to/Standable.exe"));
        assert!(!is_standable_exe_argv0(r"c:\windows\system32\steam.exe"));
        assert!(!is_standable_exe_argv0("python3"));
        assert!(!is_standable_exe_argv0("/usr/bin/reaper"));
    }
}
