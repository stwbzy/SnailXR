//! Optional Roblox VR companion bridge (`integrations/roblox-vr`).
//!
//! Detects whether Sober, the companion tarball (`~/.local/share/snailxr/roblox-vr`),
//! Bubblewrap, Python 3, SnailXR's native OpenXR runtime, and an approved Roblox payload
//! are present; can download/verify the companion package, import + approve Sober's
//! read-only APKs in one click, launch Roblox VR detached, or uninstall the companion
//! package cleanly.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::json::Value;
use crate::paths::Paths;
use crate::sha256::sha256_file;
use crate::system::System;

/// Valid VR quality presets forwarded to `roblox-vr.sh vr --quality`.
pub const VALID_QUALITIES: &[&str] = &["balanced", "quality", "performance", "legacy"];
/// Flathub application ID for Sober (inspected read-only for APKs, never modified).
pub const SOBER_FLATPAK_APP: &str = "org.vinegarhq.Sober";
/// Official Sober website opened when the user clicks "Install Sober".
pub const SOBER_WEBSITE: &str = "https://sober.vinegarhq.org/";
/// Official GitHub releases base URL for the optional Roblox VR companion tarball.
pub const RELEASES_BASE: &str = "https://github.com/stwbzy/SnailXR/releases";

const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(180);
const SETUP_TIMEOUT: Duration = Duration::from_secs(420);
const INSTALL_SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);
const STRIP_APPIMAGE_VARS: &[&str] = &["APPDIR", "APPIMAGE", "ARGV0", "OWD"];

/// Progress stages reported during the one-click Roblox VR setup flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStage {
    /// Downloading the companion tarball and SHA-256 checksum from GitHub Releases.
    Downloading,
    /// Verifying SHA-256 and installing into `~/.local/share/snailxr/roblox-vr`.
    InstallingBridge,
    /// Importing Sober's APKs read-only and approving them via the sandboxed canary.
    PreparingRoblox,
}

/// Where the Roblox VR bridge and its prerequisites live on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// Installed companion package directory (`~/.local/share/snailxr/roblox-vr`).
    pub installed_dir: PathBuf,
    /// Private state directory for installed packages (`~/.local/state/snailxr/roblox-vr`).
    pub state_dir: PathBuf,
    /// Sober's Flatpak Roblox APK folder (read-only; cookies/config are never touched).
    pub sober_apk_dir: PathBuf,
    /// Flatpak installation paths for Sober (user and system).
    pub sober_flatpak_apps: Vec<PathBuf>,
    /// SnailXR's bundled native OpenXR runtime manifest.
    pub openxr_manifest: PathBuf,
    /// SnailXR's bundled native OpenXR runtime library.
    pub openxr_lib: PathBuf,
    /// Optional explicit OpenXR manifest override (`SNAILXR_OPENXR_MANIFEST`).
    pub openxr_override: Option<PathBuf>,
    /// Optional explicit bridge root override (`SNAILXR_ROBLOX_VR_DIR`).
    pub bridge_override: Option<PathBuf>,
    /// Candidate repository checkout directories discovered from the running executable.
    pub checkout_dirs: Vec<PathBuf>,
    /// Directories from `PATH`, used to find `bwrap`, `python3`, `curl`, `tar`, `flatpak`.
    pub bin_dirs: Vec<PathBuf>,
    /// Current SnailXR release version (from installed `VERSION` or crate version).
    pub release_version: Option<String>,
    /// Optional override URL base for companion downloads (`SNAILXR_ROBLOX_DOWNLOAD_BASE`).
    pub download_base_override: Option<String>,
}

fn absolute(value: Option<String>) -> Option<PathBuf> {
    value
        .filter(|v| v.starts_with('/'))
        .map(|v| PathBuf::from(v.trim_end_matches('/')))
}

fn read_release_version(paths: &Paths) -> Option<String> {
    if let Ok(raw) = std::fs::read_to_string(paths.current().join("VERSION")) {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(trimmed.to_owned());
        }
    }
    let fallback = env!("CARGO_PKG_VERSION").trim();
    (!fallback.is_empty()).then(|| fallback.to_owned())
}

impl Places {
    /// From the app's paths and any environment lookup (tests pass a closure).
    pub fn from_lookup(paths: &Paths, get: impl Fn(&str) -> Option<String>) -> Self {
        let home = paths.home();
        let bin_dirs = get("PATH")
            .unwrap_or_default()
            .split(':')
            .filter(|d| d.starts_with('/'))
            .map(PathBuf::from)
            .collect();
        let state_dir = absolute(get("SNAILXR_ROBLOX_STATE_DIR"))
            .unwrap_or_else(|| paths.roblox_vr_state_dir());
        let data_home = absolute(get("XDG_DATA_HOME")).unwrap_or_else(|| home.join(".local/share"));
        let sober_flatpak_apps = vec![
            data_home.join("flatpak/app").join(SOBER_FLATPAK_APP),
            PathBuf::from("/var/lib/flatpak/app").join(SOBER_FLATPAK_APP),
        ];
        let download_base_override = get("SNAILXR_ROBLOX_DOWNLOAD_BASE")
            .map(|v| v.trim().trim_end_matches('/').to_owned())
            .filter(|v| !v.is_empty());
        Self {
            installed_dir: paths.roblox_vr_dir(),
            state_dir,
            sober_apk_dir: home
                .join(".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client"),
            sober_flatpak_apps,
            openxr_manifest: paths.openxr_manifest(),
            openxr_lib: paths.openxr_lib(),
            openxr_override: absolute(get("SNAILXR_OPENXR_MANIFEST")),
            bridge_override: absolute(get("SNAILXR_ROBLOX_VR_DIR")),
            checkout_dirs: Vec::new(),
            bin_dirs,
            release_version: read_release_version(paths),
            download_base_override,
        }
    }

    /// From the process environment, also checking a repository checkout near `exe`.
    pub fn from_process(paths: &Paths, exe: &Path) -> Self {
        let mut places = Self::from_lookup(paths, |key| std::env::var(key).ok());
        places.add_checkout_dirs(exe);
        places
    }

    /// Adds `integrations/roblox-vr` directories found above `exe` in a checkout.
    pub fn add_checkout_dirs(&mut self, exe: &Path) {
        self.checkout_dirs.extend(
            exe.ancestors()
                .skip(1)
                .take(6)
                .map(|dir| dir.join("integrations/roblox-vr"))
                .filter(|dir| dir.join("tools/roblox-vr.sh").is_file()),
        );
    }

    fn find_program(&self, name: &str) -> Option<PathBuf> {
        self.bin_dirs
            .iter()
            .map(|dir| dir.join(name))
            .find(|candidate| candidate.is_file())
    }

    fn has_program(&self, name: &str) -> bool {
        self.find_program(name).is_some()
    }
}

/// A built Roblox VR bridge ready to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    /// Bridge root (`~/.local/share/snailxr/roblox-vr` or checkout `integrations/roblox-vr`).
    pub root: PathBuf,
    /// Entry-point shell wrapper (`tools/roblox-vr.sh`).
    pub launcher: PathBuf,
    /// Host runtime binary (`bin/mocktail` or `build-roblox-launcher/mocktail`).
    pub binary: PathBuf,
    /// Private state root holding `data/current.json` and payloads.
    pub state_dir: PathBuf,
    /// Packaged companion version from `release-info`, if installed from a release tarball.
    pub version: Option<String>,
}

fn read_bridge_version(root: &Path) -> Option<String> {
    let raw = std::fs::read_to_string(root.join("release-info")).ok()?;
    for line in raw.lines() {
        if let Some(rest) = line.trim().strip_prefix("version=") {
            let trimmed = rest.trim();
            if !trimmed.is_empty() {
                return Some(trimmed.to_owned());
            }
        }
    }
    None
}

impl Bridge {
    fn from_root(root: &Path, installed_state: &Path) -> Option<Self> {
        let launcher = root.join("tools/roblox-vr.sh");
        if !launcher.is_file() {
            return None;
        }
        let installed_bin = root.join("bin/mocktail");
        if installed_bin.is_file() && root.join("config/roblox_compatibility.json").is_file() {
            return Some(Self {
                root: root.to_path_buf(),
                launcher,
                binary: installed_bin,
                state_dir: installed_state.to_path_buf(),
                version: read_bridge_version(root),
            });
        }
        let checkout_bin = root.join("build-roblox-launcher/mocktail");
        if checkout_bin.is_file() {
            return Some(Self {
                root: root.to_path_buf(),
                launcher,
                binary: checkout_bin,
                state_dir: root.join("build-roblox-launcher-state"),
                version: None,
            });
        }
        None
    }
}

/// Active verified Roblox payload metadata read from `data/current.json`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivePayload {
    /// Payload identifier (`<versionCode>-<elfBuildId>`).
    pub payload_id: String,
    /// Human-readable Roblox version name (e.g. `2.742.1059`).
    pub version_name: String,
}

/// What SnailXR can report about the Roblox VR bridge right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// Discovered bridge installation, if any.
    pub bridge: Option<Bridge>,
    /// `bubblewrap` (`bwrap`) is available on `PATH`.
    pub bwrap_found: bool,
    /// `python3` is available on `PATH`.
    pub python3_found: bool,
    /// `curl` is available on `PATH` (used for one-click companion download).
    pub curl_found: bool,
    /// `tar` is available on `PATH` (used for one-click companion unpack).
    pub tar_found: bool,
    /// `flatpak` is available on `PATH` (used to launch Sober when needed).
    pub flatpak_found: bool,
    /// SnailXR's native OpenXR runtime manifest and library are ready.
    pub openxr_ready: bool,
    /// Resolved OpenXR manifest path (if ready).
    pub openxr_manifest: Option<PathBuf>,
    /// Sober Flatpak is installed (or its APK folder already exists).
    pub sober_installed: bool,
    /// Sober's `base.apk` and `split_config.x86_64.apk` are present (read-only check).
    pub sober_apks_found: bool,
    /// Sober's APKs changed since the active payload was last set up.
    pub sober_update_available: bool,
    /// The installed companion package is older than the running SnailXR release.
    pub bridge_stale: bool,
    /// The bridge is installed in the per-user companion directory and can be removed from UI.
    pub removable: bool,
    /// Active verified payload in the bridge's private store, if any.
    pub active_payload: Option<ActivePayload>,
}

impl Status {
    /// The companion bridge binaries are installed or built.
    pub fn installed(&self) -> bool {
        self.bridge.is_some()
    }

    /// Everything needed to launch Roblox VR directly is present.
    pub fn ready(&self) -> bool {
        self.bridge.is_some()
            && self.bwrap_found
            && self.python3_found
            && self.openxr_ready
            && self.active_payload.is_some()
    }

    /// Bridge is installed and Sober APKs exist, so the user can import/stage them.
    pub fn can_import_sober(&self) -> bool {
        self.bridge.is_some() && self.python3_found && self.sober_apks_found
    }

    /// One-click setup (download/update bridge if needed + prepare verified Roblox payload) can run.
    pub fn can_setup(&self) -> bool {
        let can_get_bridge = self.bridge.is_some() || (self.curl_found && self.tar_found);
        self.bwrap_found && self.python3_found && self.openxr_ready && can_get_bridge
    }

    /// The companion bridge has a newer SnailXR release available.
    pub fn needs_update(&self) -> bool {
        self.ready() && self.bridge_stale && self.curl_found && self.tar_found
    }

    /// Whether the bridge lives in the user-installed companion directory and can be removed.
    pub fn can_uninstall(&self, places: &Places) -> bool {
        self.bridge
            .as_ref()
            .is_some_and(|b| b.root == places.installed_dir)
    }
}

fn find_bridge(places: &Places) -> Option<Bridge> {
    let mut candidates = Vec::new();
    if let Some(dir) = &places.bridge_override {
        candidates.push(dir.clone());
    }
    candidates.push(places.installed_dir.clone());
    candidates.extend(places.checkout_dirs.iter().cloned());
    candidates
        .into_iter()
        .find_map(|root| Bridge::from_root(&root, &places.state_dir))
}

fn read_active_payload(state_dir: &Path) -> Option<ActivePayload> {
    let raw = std::fs::read_to_string(state_dir.join("data/current.json")).ok()?;
    let value = Value::parse(&raw).ok()?;
    let payload_id = value.get("payload_id")?.as_str()?.trim();
    if payload_id.is_empty() {
        return None;
    }
    let payload_dir = state_dir.join("data/payloads").join(payload_id);
    if !payload_dir.is_dir() {
        return None;
    }
    let version_name = value
        .get("version_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_owned();
    Some(ActivePayload {
        payload_id: payload_id.to_owned(),
        version_name,
    })
}

fn file_fingerprint(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    let modified = meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    Some(format!("{} {}", meta.len(), modified.as_secs()))
}

fn sober_synced_path(state_dir: &Path) -> PathBuf {
    state_dir.join("sober_synced")
}

fn record_sober_synced(places: &Places, state_dir: &Path) {
    let split = places.sober_apk_dir.join("split_config.x86_64.apk");
    if let Some(stamp) = file_fingerprint(&split) {
        let _ = std::fs::create_dir_all(state_dir);
        let _ = std::fs::write(sober_synced_path(state_dir), format!("{stamp}\n"));
    }
}

fn is_sober_update_available(places: &Places, bridge: Option<&Bridge>, has_active: bool) -> bool {
    if !has_active {
        return false;
    }
    let Some(bridge) = bridge else {
        return false;
    };
    let split = places.sober_apk_dir.join("split_config.x86_64.apk");
    let Some(current_stamp) = file_fingerprint(&split) else {
        return false;
    };
    if let Ok(saved) = std::fs::read_to_string(sober_synced_path(&bridge.state_dir)) {
        return saved.trim() != current_stamp;
    }
    // No stamp yet (e.g. set up manually via CLI): compare split APK mtime to current.json.
    let split_mtime = std::fs::metadata(&split).and_then(|m| m.modified()).ok();
    let active_mtime = std::fs::metadata(bridge.state_dir.join("data/current.json"))
        .and_then(|m| m.modified())
        .ok();
    matches!((split_mtime, active_mtime), (Some(s), Some(a)) if s > a)
}

fn is_stable_release_version(version: &str) -> bool {
    !version.is_empty()
        && !version.contains("-dev")
        && !version.contains("-dirty")
        && !version.contains("-local")
        && version
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-' || c == '_')
}

fn is_bridge_stale(bridge: Option<&Bridge>, release_version: Option<&str>) -> bool {
    let (Some(bridge), Some(release)) = (bridge, release_version) else {
        return false;
    };
    if !is_stable_release_version(release) {
        return false;
    }
    match bridge.version.as_deref() {
        Some(installed) if is_stable_release_version(installed) => installed != release,
        _ => false, // repository checkout or dev/local build
    }
}

fn resolve_openxr(places: &Places) -> Option<PathBuf> {
    if let Some(override_path) = &places.openxr_override {
        if override_path.is_file() {
            return Some(override_path.clone());
        }
    }
    if places.openxr_manifest.is_file() && places.openxr_lib.is_file() {
        return Some(places.openxr_manifest.clone());
    }
    None
}

/// Reads local state without modifying anything.
pub fn status(places: &Places) -> Status {
    let bridge = find_bridge(places);
    let active_payload = bridge
        .as_ref()
        .and_then(|b| read_active_payload(&b.state_dir));
    let openxr_manifest = resolve_openxr(places);
    let sober_apks_found = places.sober_apk_dir.join("base.apk").is_file()
        && places
            .sober_apk_dir
            .join("split_config.x86_64.apk")
            .is_file();
    let sober_installed =
        sober_apks_found || places.sober_flatpak_apps.iter().any(|path| path.exists());
    let sober_update_available =
        is_sober_update_available(places, bridge.as_ref(), active_payload.is_some());
    let bridge_stale = is_bridge_stale(bridge.as_ref(), places.release_version.as_deref());
    let removable = bridge
        .as_ref()
        .is_some_and(|b| b.root == places.installed_dir);
    Status {
        bridge,
        bwrap_found: places.has_program("bwrap"),
        python3_found: places.has_program("python3"),
        curl_found: places.has_program("curl"),
        tar_found: places.has_program("tar"),
        flatpak_found: places.has_program("flatpak"),
        openxr_ready: openxr_manifest.is_some(),
        openxr_manifest,
        sober_installed,
        sober_apks_found,
        sober_update_available,
        bridge_stale,
        removable,
        active_payload,
    }
}

struct CommandResult {
    success: bool,
    stdout: String,
    stderr: String,
}

fn run_with_timeout(
    program: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    timeout: Duration,
) -> Result<CommandResult, String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for name in STRIP_APPIMAGE_VARS {
        command.env_remove(name);
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not run {}: {e}", program.display()))?;
    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();
    let out_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stdout_pipe {
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
        }
        buf
    });
    let err_reader = std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(mut pipe) = stderr_pipe {
            let _ = std::io::Read::read_to_end(&mut pipe, &mut buf);
        }
        buf
    });

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Ok(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err("operation timed out".to_owned());
            }
            Err(e) => break Err(format!("wait failed: {e}")),
        }
    };
    let stdout = String::from_utf8_lossy(&out_reader.join().unwrap_or_default()).into_owned();
    let stderr = String::from_utf8_lossy(&err_reader.join().unwrap_or_default()).into_owned();
    let status = status?;
    Ok(CommandResult {
        success: status.success(),
        stdout,
        stderr,
    })
}

fn spawn_detached(program: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Result<(), String> {
    let mut command = Command::new(program);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    for name in STRIP_APPIMAGE_VARS {
        command.env_remove(name);
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", program.display()))?;
    let _ = std::thread::Builder::new()
        .name("roblox-vr-detached".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Opens Sober's official website in the user's browser.
pub fn open_sober_website(places: &Places) -> Result<(), String> {
    let opener = places
        .find_program("xdg-open")
        .ok_or_else(|| "could not open browser".to_owned())?;
    spawn_detached(&opener, &[SOBER_WEBSITE], &[]).map_err(|_| "could not open browser".to_owned())
}

/// Launches the installed Sober Flatpak so the user can download Roblox once.
pub fn open_sober(places: &Places) -> Result<(), String> {
    let flatpak = places
        .find_program("flatpak")
        .ok_or_else(|| "could not launch Sober".to_owned())?;
    spawn_detached(&flatpak, &["run", SOBER_FLATPAK_APP], &[])
        .map_err(|_| "could not launch Sober".to_owned())
}

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TempDir(PathBuf);

impl TempDir {
    fn create(parent: &Path, prefix: &str) -> Result<Self, String> {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("could not create temporary directory: {e}"))?;
        let seq = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = parent.join(format!("{prefix}-{}-{seq}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("could not create temporary directory: {e}"))?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn parse_sha256_file(contents: &str) -> Option<String> {
    let token = contents.split_whitespace().next()?;
    if token.len() == 64 && token.bytes().all(|b| b.is_ascii_hexdigit()) {
        Some(token.to_ascii_lowercase())
    } else {
        None
    }
}

fn extract_tag_version(effective_url: &str) -> Option<String> {
    let (_, tail) = effective_url.trim().rsplit_once("/tag/")?;
    let version = tail.strip_prefix('v').unwrap_or(tail).trim();
    if is_stable_release_version(version) {
        Some(version.to_owned())
    } else {
        None
    }
}

fn curl_download(curl: &Path, url: &str, dest: &Path, require_https: bool) -> Result<(), String> {
    let dest_str = dest.to_string_lossy().into_owned();
    let mut args = vec!["-fsSL", "--connect-timeout", "15", "--max-time", "180"];
    if require_https {
        args.extend(["--proto", "=https", "--tlsv1.2"]);
    }
    args.extend(["-o", &dest_str, url]);
    let res = run_with_timeout(curl, &args, &[], DOWNLOAD_TIMEOUT)?;
    if res.success {
        Ok(())
    } else {
        Err("could not download the Roblox VR package".to_owned())
    }
}

fn resolve_latest_release_version(curl: &Path, base: &str) -> Option<String> {
    let latest_url = format!("{base}/latest");
    let res = run_with_timeout(
        curl,
        &[
            "-fsSLI",
            "--proto",
            "=https",
            "--tlsv1.2",
            "--connect-timeout",
            "15",
            "--max-time",
            "20",
            "-o",
            "/dev/null",
            "-w",
            "%{url_effective}",
            &latest_url,
        ],
        &[],
        Duration::from_secs(25),
    )
    .ok()?;
    if !res.success {
        return None;
    }
    extract_tag_version(&res.stdout)
}

fn find_unpacked_installer(extract_root: &Path) -> Option<PathBuf> {
    let direct = extract_root.join("install.sh");
    if direct.is_file() {
        return Some(direct);
    }
    let entries = std::fs::read_dir(extract_root).ok()?;
    for entry in entries.flatten() {
        let candidate = entry.path().join("install.sh");
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

/// Downloads the companion tarball from GitHub Releases, verifies its SHA-256, and
/// installs it into `~/.local/share/snailxr/roblox-vr` without root.
pub fn download_and_install_bridge(
    places: &Places,
    on_stage: &mut dyn FnMut(SetupStage),
) -> Result<Bridge, String> {
    let curl = places
        .find_program("curl")
        .ok_or_else(|| "curl is required to download Roblox VR".to_owned())?;
    let tar = places
        .find_program("tar")
        .ok_or_else(|| "tar is required to unpack Roblox VR".to_owned())?;
    let bash = places
        .find_program("bash")
        .unwrap_or_else(|| PathBuf::from("/bin/bash"));

    on_stage(SetupStage::Downloading);
    let temp = TempDir::create(&places.state_dir.join("cache"), "bridge-download")?;
    let sha_path = temp.path().join("companion.tar.gz.sha256");
    let archive_path = temp.path().join("companion.tar.gz");

    let (base, require_https) = match &places.download_base_override {
        Some(custom) => (custom.as_str(), custom.starts_with("https://")),
        None => (RELEASES_BASE, true),
    };

    let mut candidates: Vec<(String, String)> = Vec::new();
    if let Some(ver) = places.release_version.as_deref() {
        if is_stable_release_version(ver) {
            let name = format!("snailxr-roblox-vr-{ver}-linux-x86_64.tar.gz");
            let prefix = if places.download_base_override.is_some() {
                base.to_owned()
            } else {
                format!("{base}/download/v{ver}")
            };
            candidates.push((
                format!("{prefix}/{name}"),
                format!("{prefix}/{name}.sha256"),
            ));
        }
    }
    if places.download_base_override.is_none() {
        if let Some(latest) = resolve_latest_release_version(&curl, base) {
            let name = format!("snailxr-roblox-vr-{latest}-linux-x86_64.tar.gz");
            let url = format!("{base}/download/v{latest}/{name}");
            let sha_url = format!("{url}.sha256");
            if !candidates.iter().any(|(u, _)| u == &url) {
                candidates.push((url, sha_url));
            }
        }
    }
    if candidates.is_empty() {
        return Err("could not download the Roblox VR package".to_owned());
    }

    let mut downloaded = false;
    for (tar_url, sha_url) in &candidates {
        if curl_download(&curl, sha_url, &sha_path, require_https).is_ok()
            && curl_download(&curl, tar_url, &archive_path, require_https).is_ok()
        {
            downloaded = true;
            break;
        }
    }
    if !downloaded {
        return Err("could not download the Roblox VR package".to_owned());
    }

    on_stage(SetupStage::InstallingBridge);
    let sha_text = std::fs::read_to_string(&sha_path)
        .map_err(|_| "download verification failed (SHA-256 mismatch)".to_owned())?;
    let expected = parse_sha256_file(&sha_text)
        .ok_or_else(|| "download verification failed (SHA-256 mismatch)".to_owned())?;
    let actual = sha256_file(&archive_path)
        .map_err(|_| "download verification failed (SHA-256 mismatch)".to_owned())?;
    if actual != expected {
        return Err("download verification failed (SHA-256 mismatch)".to_owned());
    }

    let extract_dir = temp.path().join("unpacked");
    std::fs::create_dir_all(&extract_dir)
        .map_err(|e| format!("could not unpack Roblox VR: {e}"))?;
    let archive_str = archive_path.to_string_lossy().into_owned();
    let extract_str = extract_dir.to_string_lossy().into_owned();
    let unpack = run_with_timeout(
        &tar,
        &["-xzf", &archive_str, "-C", &extract_str],
        &[],
        INSTALL_SCRIPT_TIMEOUT,
    )?;
    if !unpack.success {
        return Err("could not unpack the Roblox VR package".to_owned());
    }
    let installer = find_unpacked_installer(&extract_dir)
        .ok_or_else(|| "downloaded Roblox VR package is incomplete".to_owned())?;
    let installer_str = installer.to_string_lossy().into_owned();
    let dest_str = places.installed_dir.to_string_lossy().into_owned();
    let install_res = run_with_timeout(
        &bash,
        &[&installer_str],
        &[("SNAILXR_ROBLOX_VR_DIR", &dest_str)],
        INSTALL_SCRIPT_TIMEOUT,
    )?;
    if !install_res.success {
        return Err("could not install the Roblox VR package".to_owned());
    }

    Bridge::from_root(&places.installed_dir, &places.state_dir)
        .ok_or_else(|| "installed Roblox VR package is missing required files".to_owned())
}

fn classify_setup_error(stdout: &str, stderr: &str) -> String {
    let combined = format!("{stderr}\n{stdout}");
    let lower = combined.to_ascii_lowercase();
    if lower.contains("not an exact supported build") || lower.contains("hostabi derivation") {
        return "Roblox updated to a newer build not supported yet".to_owned();
    }
    if lower.contains("sober roblox apks not found") {
        return "Sober Roblox APKs were not found; launch Sober once first".to_owned();
    }
    if lower.contains("bubblewrap is required") {
        return "bubblewrap (bwrap) is required for the Roblox VR sandbox".to_owned();
    }
    if lower.contains("another isolated launcher operation is running") {
        return "another Roblox VR setup is already running".to_owned();
    }
    let line = stderr
        .lines()
        .chain(stdout.lines())
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty());
    match line {
        Some(detail) => detail.to_owned(),
        None => "Roblox VR preparation failed".to_owned(),
    }
}

/// Prepares a verified Roblox payload (reusing exact-supported Sober APKs if present,
/// otherwise downloading the pinned official Roblox APK) and approves it via sandboxed canary.
pub fn setup_sober_payload(places: &Places, bridge: &Bridge) -> Result<String, String> {
    let state_str = bridge.state_dir.to_string_lossy().into_owned();
    let res = run_with_timeout(
        &bridge.launcher,
        &["setup-roblox"],
        &[("SNAILXR_ROBLOX_STATE_DIR", &state_str)],
        SETUP_TIMEOUT,
    )?;
    if res.success {
        record_sober_synced(places, &bridge.state_dir);
        Ok(res.stdout.trim().to_owned())
    } else {
        Err(classify_setup_error(&res.stdout, &res.stderr))
    }
}

/// Full one-click Roblox VR setup: downloads/updates the companion bridge if needed,
/// then prepares and verifies the Roblox payload automatically (no Sober required).
pub fn setup(places: &Places, mut on_stage: impl FnMut(SetupStage)) -> Result<Status, String> {
    let current = status(places);
    if !current.bwrap_found {
        return Err("bubblewrap (bwrap) is required for the Roblox VR sandbox".to_owned());
    }
    if !current.python3_found {
        return Err("python3 is required to run the Roblox VR launcher".to_owned());
    }
    if !current.openxr_ready {
        return Err("SnailXR OpenXR runtime is missing; reinstall SnailXR first".to_owned());
    }

    let bridge = match current.bridge {
        Some(existing) if !current.bridge_stale => existing,
        Some(existing) => download_and_install_bridge(places, &mut on_stage).unwrap_or(existing),
        None => download_and_install_bridge(places, &mut on_stage)?,
    };

    on_stage(SetupStage::PreparingRoblox);
    setup_sober_payload(places, &bridge)?;
    Ok(status(places))
}

/// Removes the user-installed Roblox VR companion bridge (keeps isolated Roblox login state).
pub fn uninstall(places: &Places) -> Result<Status, String> {
    if places.installed_dir.exists() {
        std::fs::remove_dir_all(&places.installed_dir)
            .map_err(|e| format!("could not remove Roblox VR bridge: {e}"))?;
    }
    Ok(status(places))
}

/// Runs `roblox-vr.sh import-sober` (read-only against Sober's Flatpak directory).
pub fn import_sober(system: &dyn System, places: &Places) -> Result<String, String> {
    let current = status(places);
    let Some(bridge) = current.bridge else {
        return Err("Roblox VR bridge is not installed".to_owned());
    };
    if !current.python3_found {
        return Err("python3 is not installed".to_owned());
    }
    if !current.sober_apks_found {
        return Err("Sober Roblox APKs were not found; launch Sober once first".to_owned());
    }
    let launcher = bridge.launcher.to_string_lossy().into_owned();
    match system.run(&launcher, &["import-sober"]) {
        Some(out) if out.success => Ok(out.stdout.trim().to_owned()),
        Some(out) => {
            let detail = out.stdout.trim();
            if detail.is_empty() {
                Err("roblox-vr.sh import-sober failed".to_owned())
            } else {
                Err(detail.to_owned())
            }
        }
        None => Err(format!("could not run {launcher}")),
    }
}

/// Spawns Roblox VR detached over SnailXR's native OpenXR runtime.
pub fn launch_vr(places: &Places, quality: &str) -> Result<(), String> {
    if !VALID_QUALITIES.contains(&quality) {
        return Err(format!(
            "invalid quality '{quality}' (expected one of: {})",
            VALID_QUALITIES.join(", ")
        ));
    }
    let current = status(places);
    let Some(bridge) = current.bridge else {
        return Err("Roblox VR bridge is not installed".to_owned());
    };
    if !current.bwrap_found {
        return Err("bubblewrap (bwrap) is required for the Roblox VR sandbox".to_owned());
    }
    if !current.python3_found {
        return Err("python3 is required to run the Roblox VR launcher".to_owned());
    }
    let Some(openxr_manifest) = current.openxr_manifest else {
        return Err("SnailXR OpenXR runtime is missing; reinstall SnailXR first".to_owned());
    };
    if current.active_payload.is_none() {
        return Err(
            "no verified Roblox payload is active yet (run `snailxr-hub-cli roblox setup` first)"
                .to_owned(),
        );
    }

    let manifest_str = openxr_manifest.to_string_lossy().into_owned();
    spawn_detached(
        &bridge.launcher,
        &["vr", "--quality", quality],
        &[("SNAILXR_OPENXR_MANIFEST", &manifest_str)],
    )
}

/// Human-readable summary printed by `snailxr-hub-cli roblox status`.
pub fn describe(status: &Status) -> String {
    let mut out = String::new();
    match &status.bridge {
        Some(bridge) => match &bridge.version {
            Some(ver) => out += &format!("bridge: {} (v{ver})\n", bridge.root.display()),
            None => out += &format!("bridge: {}\n", bridge.root.display()),
        },
        None => out += "bridge: not installed (run `snailxr-hub-cli roblox setup`)\n",
    }
    out += &format!(
        "bubblewrap: {}\n",
        if status.bwrap_found { "ok" } else { "missing" }
    );
    out += &format!(
        "python3: {}\n",
        if status.python3_found {
            "ok"
        } else {
            "missing"
        }
    );
    match &status.openxr_manifest {
        Some(manifest) => out += &format!("openxr: {}\n", manifest.display()),
        None => out += "openxr: missing (reinstall SnailXR)\n",
    }
    out += &format!(
        "sober: {}\n",
        if status.sober_apks_found {
            "apks found (read-only)"
        } else if status.sober_installed {
            "installed (launch Sober once to download Roblox)"
        } else {
            "not installed"
        }
    );
    match &status.active_payload {
        Some(payload) if !payload.version_name.is_empty() => {
            out += &format!(
                "active payload: {} (Roblox {})\n",
                payload.payload_id, payload.version_name
            );
        }
        Some(payload) => out += &format!("active payload: {}\n", payload.payload_id),
        None => out += "active payload: none (run `snailxr-hub-cli roblox setup`)\n",
    }
    if status.sober_update_available {
        out += "update: newer Roblox APKs detected in Sober\n";
    }
    out += &format!("ready: {}\n", if status.ready() { "yes" } else { "no" });
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    struct Machine {
        root: PathBuf,
        places: Places,
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn machine(tag: &str) -> Machine {
        let root = std::env::temp_dir().join(format!("hub-roblox-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = root.join("home").to_string_lossy().into_owned();
        let bin = root.join("bin").to_string_lossy().into_owned();
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| home.clone())).unwrap();
        let mut places = Places::from_lookup(&paths, |k| (k == "PATH").then(|| bin.clone()));
        // Keep Flatpak probes isolated to the temp machine.
        places.sober_flatpak_apps = vec![root.join("flatpak/app").join(SOBER_FLATPAK_APP)];
        Machine { root, places }
    }

    fn install_fake_bridge(m: &Machine) {
        let dir = &m.places.installed_dir;
        std::fs::create_dir_all(dir.join("bin")).unwrap();
        std::fs::create_dir_all(dir.join("config")).unwrap();
        std::fs::create_dir_all(dir.join("tools")).unwrap();
        std::fs::write(dir.join("bin/mocktail"), b"").unwrap();
        std::fs::write(dir.join("config/roblox_compatibility.json"), b"{}").unwrap();
        std::fs::write(dir.join("tools/roblox-vr.sh"), b"#!/bin/sh\n").unwrap();
    }

    fn install_fake_prereqs(m: &Machine) {
        let bin = m.root.join("bin");
        std::fs::create_dir_all(&bin).unwrap();
        for name in ["bwrap", "python3", "curl", "tar", "flatpak"] {
            std::fs::write(bin.join(name), b"").unwrap();
        }
        std::fs::create_dir_all(m.places.openxr_manifest.parent().unwrap()).unwrap();
        std::fs::write(&m.places.openxr_manifest, b"{}").unwrap();
        std::fs::write(&m.places.openxr_lib, b"").unwrap();
    }

    fn install_fake_payload(m: &Machine) {
        let data = m.places.state_dir.join("data");
        std::fs::create_dir_all(data.join("payloads/3222-abc")).unwrap();
        std::fs::write(
            data.join("current.json"),
            r#"{"payload_id":"3222-abc","version_name":"2.742.1059"}"#,
        )
        .unwrap();
    }

    fn install_fake_sober_apks(m: &Machine, split_bytes: &[u8]) {
        std::fs::create_dir_all(&m.places.sober_apk_dir).unwrap();
        std::fs::write(m.places.sober_apk_dir.join("base.apk"), b"base").unwrap();
        std::fs::write(
            m.places.sober_apk_dir.join("split_config.x86_64.apk"),
            split_bytes,
        )
        .unwrap();
    }

    #[test]
    fn reports_missing_bridge_and_prereqs_cleanly() {
        let m = machine("empty");
        let st = status(&m.places);
        assert!(!st.installed());
        assert!(!st.ready());
        assert!(!st.sober_installed);
        assert!(!st.bwrap_found);
        assert!(!st.openxr_ready);
        let text = describe(&st);
        assert!(text.contains("bridge: not installed"));
        assert!(text.contains("sober: not installed"));
        assert!(text.contains("ready: no"));
    }

    #[test]
    fn detects_installed_sober_before_apks_are_downloaded() {
        let m = machine("sober-only");
        std::fs::create_dir_all(&m.places.sober_flatpak_apps[0]).unwrap();
        let st = status(&m.places);
        assert!(st.sober_installed);
        assert!(!st.sober_apks_found);
        assert!(describe(&st).contains("launch Sober once"));
    }

    #[test]
    fn reports_ready_and_detects_sober_apk_updates() {
        let m = machine("ready");
        install_fake_bridge(&m);
        install_fake_prereqs(&m);
        install_fake_payload(&m);
        install_fake_sober_apks(&m, b"v1");
        record_sober_synced(&m.places, &m.places.state_dir);

        let st = status(&m.places);
        assert!(st.installed());
        assert!(st.ready());
        assert!(st.can_import_sober());
        assert!(st.can_uninstall(&m.places));
        assert!(!st.sober_update_available);
        assert!(!st.needs_update());
        assert_eq!(
            st.active_payload.as_ref().map(|p| p.version_name.as_str()),
            Some("2.742.1059")
        );

        // Changing Sober's split APK is tracked, and a newer SnailXR release marks bridge_stale.
        install_fake_sober_apks(&m, b"v2-longer-apk");
        let updated = status(&m.places);
        assert!(updated.sober_update_available);
        assert!(!updated.needs_update());

        let mut newer_release = m.places.clone();
        newer_release.release_version = Some("0.6.0".to_owned());
        std::fs::write(
            m.places.installed_dir.join("release-info"),
            "version=0.5.0\n",
        )
        .unwrap();
        let stale = status(&newer_release);
        assert!(stale.bridge_stale);
        assert!(stale.needs_update());
    }

    #[test]
    fn import_sober_invokes_launcher_and_rejects_invalid_quality() {
        let m = machine("import");
        install_fake_bridge(&m);
        install_fake_prereqs(&m);
        install_fake_sober_apks(&m, b"v1");

        let launcher = m.places.installed_dir.join("tools/roblox-vr.sh");
        let cmd = format!("{} import-sober", launcher.display());
        let sys = FakeSystem::new().command(&cmd, true, "3222-abc\n");
        let out = import_sober(&sys, &m.places).unwrap();
        assert_eq!(out, "3222-abc");
        assert!(launch_vr(&m.places, "invalid").is_err());
        assert!(launch_vr(&m.places, "balanced").is_err()); // no active payload yet
    }

    #[test]
    fn parses_sha256_and_release_tag_urls() {
        let hash = "a".repeat(64);
        assert_eq!(
            parse_sha256_file(&format!(
                "{hash}  snailxr-roblox-vr-0.5.0-linux-x86_64.tar.gz\n"
            )),
            Some(hash)
        );
        assert_eq!(parse_sha256_file("short"), None);
        assert_eq!(
            extract_tag_version("https://github.com/stwbzy/SnailXR/releases/tag/v0.5.0\n"),
            Some("0.5.0".to_owned())
        );
        assert_eq!(extract_tag_version("https://example.com/nope"), None);
    }

    #[test]
    fn setup_runs_bridge_setup_roblox_without_sober_and_uninstall_removes_installed_dir() {
        use std::os::unix::fs::PermissionsExt;

        let m = machine("setup-e2e");
        install_fake_bridge(&m);
        install_fake_prereqs(&m);

        // Replace launcher script with a small shell stub that writes current.json.
        let launcher = m.places.installed_dir.join("tools/roblox-vr.sh");
        let script = "#!/bin/sh\nset -e\n[ \"$1\" = \"setup-roblox\" ]\nmkdir -p \"$SNAILXR_ROBLOX_STATE_DIR/data/payloads/3222-abc\"\nprintf '{\"payload_id\":\"3222-abc\",\"version_name\":\"2.742.1059\"}' > \"$SNAILXR_ROBLOX_STATE_DIR/data/current.json\"\necho '[roblox-vr-snailxr] Ready: 3222-abc'\n";
        std::fs::write(&launcher, script).unwrap();
        std::fs::set_permissions(&launcher, std::fs::Permissions::from_mode(0o755)).unwrap();

        let before = status(&m.places);
        assert!(
            before.can_setup(),
            "one-click setup should not require Sober"
        );
        let mut stages = Vec::new();
        let st = setup(&m.places, |stage| stages.push(stage)).unwrap();
        assert_eq!(stages, vec![SetupStage::PreparingRoblox]);
        assert!(st.ready());

        let after_remove = uninstall(&m.places).unwrap();
        assert!(!after_remove.installed());
        assert!(!after_remove.ready());
    }

    #[test]
    fn classifies_unsupported_roblox_build_cleanly() {
        let msg = classify_setup_error(
            "",
            "Payload is not an exact supported build; HostAbi derivation required\n",
        );
        assert_eq!(msg, "Roblox updated to a newer build not supported yet");
    }

    #[test]
    fn download_and_install_verifies_sha256_and_rejects_tampered_archives() {
        use std::os::unix::fs::PermissionsExt;

        let m = machine("download-e2e");
        // Use real host /usr/bin and /bin for curl, tar, bash.
        let mut places = m.places.clone();
        places.bin_dirs = vec![PathBuf::from("/usr/bin"), PathBuf::from("/bin")];
        if !places.has_program("curl") || !places.has_program("tar") {
            return;
        }
        places.release_version = Some("0.5.0".to_owned());

        let pkg_src = m.root.join("pkg-src/snailxr-roblox-vr-0.5.0");
        std::fs::create_dir_all(pkg_src.join("bin")).unwrap();
        std::fs::create_dir_all(pkg_src.join("config")).unwrap();
        std::fs::create_dir_all(pkg_src.join("tools")).unwrap();
        std::fs::write(pkg_src.join("bin/mocktail"), b"elf").unwrap();
        std::fs::write(pkg_src.join("config/roblox_compatibility.json"), b"{}").unwrap();
        std::fs::write(pkg_src.join("tools/roblox-vr.sh"), b"#!/bin/sh\n").unwrap();
        std::fs::write(pkg_src.join("release-info"), b"version=0.5.0\n").unwrap();
        let installer = pkg_src.join("install.sh");
        std::fs::write(
            &installer,
            "#!/bin/sh\nset -e\nSRC=$(cd \"$(dirname \"$0\")\" && pwd)\nmkdir -p \"$SNAILXR_ROBLOX_VR_DIR\"\ncp -a \"$SRC/bin\" \"$SRC/config\" \"$SRC/tools\" \"$SRC/release-info\" \"$SNAILXR_ROBLOX_VR_DIR/\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&installer, std::fs::Permissions::from_mode(0o755)).unwrap();

        let mirror = m.root.join("mirror");
        std::fs::create_dir_all(&mirror).unwrap();
        let tar_name = "snailxr-roblox-vr-0.5.0-linux-x86_64.tar.gz";
        let tar_path = mirror.join(tar_name);
        let status_tar = Command::new("tar")
            .args([
                "-C",
                m.root.join("pkg-src").to_str().unwrap(),
                "-czf",
                tar_path.to_str().unwrap(),
                "snailxr-roblox-vr-0.5.0",
            ])
            .status()
            .unwrap();
        assert!(status_tar.success());

        let sha_path = mirror.join(format!("{tar_name}.sha256"));
        places.download_base_override = Some(format!("file://{}", mirror.display()));

        // Wrong checksum must fail before unpacking.
        std::fs::write(&sha_path, format!("{}  {tar_name}\n", "0".repeat(64))).unwrap();
        let err = download_and_install_bridge(&places, &mut |_| {}).unwrap_err();
        assert!(err.contains("SHA-256"), "{err}");
        assert!(!places.installed_dir.exists());

        // Matching checksum installs cleanly.
        let real_hash = sha256_file(&tar_path).unwrap();
        std::fs::write(&sha_path, format!("{real_hash}  {tar_name}\n")).unwrap();
        let mut stages = Vec::new();
        let bridge = download_and_install_bridge(&places, &mut |s| stages.push(s)).unwrap();
        assert_eq!(
            stages,
            vec![SetupStage::Downloading, SetupStage::InstallingBridge]
        );
        assert_eq!(bridge.version.as_deref(), Some("0.5.0"));
        assert!(places.installed_dir.join("bin/mocktail").is_file());
    }
}
