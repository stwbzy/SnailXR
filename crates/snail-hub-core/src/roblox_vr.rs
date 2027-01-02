//! Optional Roblox VR companion bridge (`integrations/roblox-vr`).
//!
//! Detects whether the companion tarball (`~/.local/share/snailxr/roblox-vr`) or a built
//! repository checkout is present, checks Bubblewrap, Python 3, SnailXR's native OpenXR
//! runtime, Sober's read-only APK directory, and whether an approved Roblox payload is
//! active, and can stage Sober APKs or launch Roblox VR detached.

use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::json::Value;
use crate::paths::Paths;
use crate::system::System;

/// Valid VR quality presets forwarded to `roblox-vr.sh vr --quality`.
pub const VALID_QUALITIES: &[&str] = &["balanced", "quality", "performance", "legacy"];

/// Where the Roblox VR bridge and its prerequisites live on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// Installed companion package directory (`~/.local/share/snailxr/roblox-vr`).
    pub installed_dir: PathBuf,
    /// Private state directory for installed packages (`~/.local/state/snailxr/roblox-vr`).
    pub state_dir: PathBuf,
    /// Sober's Flatpak Roblox APK folder (read-only; cookies/config are never touched).
    pub sober_apk_dir: PathBuf,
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
    /// Directories from `PATH`, used to find `bwrap` and `python3`.
    pub bin_dirs: Vec<PathBuf>,
}

fn absolute(value: Option<String>) -> Option<PathBuf> {
    value
        .filter(|v| v.starts_with('/'))
        .map(|v| PathBuf::from(v.trim_end_matches('/')))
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
        Self {
            installed_dir: paths.roblox_vr_dir(),
            state_dir,
            sober_apk_dir: home
                .join(".var/app/org.vinegarhq.Sober/data/sober/packages/x86_64/com.roblox.client"),
            openxr_manifest: paths.openxr_manifest(),
            openxr_lib: paths.openxr_lib(),
            openxr_override: absolute(get("SNAILXR_OPENXR_MANIFEST")),
            bridge_override: absolute(get("SNAILXR_ROBLOX_VR_DIR")),
            checkout_dirs: Vec::new(),
            bin_dirs,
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

    fn has_program(&self, name: &str) -> bool {
        self.bin_dirs.iter().any(|dir| dir.join(name).is_file())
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
            });
        }
        let checkout_bin = root.join("build-roblox-launcher/mocktail");
        if checkout_bin.is_file() {
            return Some(Self {
                root: root.to_path_buf(),
                launcher,
                binary: checkout_bin,
                state_dir: root.join("build-roblox-launcher-state"),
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
    /// SnailXR's native OpenXR runtime manifest and library are ready.
    pub openxr_ready: bool,
    /// Resolved OpenXR manifest path (if ready).
    pub openxr_manifest: Option<PathBuf>,
    /// Sober's `base.apk` and `split_config.x86_64.apk` are present (read-only check).
    pub sober_apks_found: bool,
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
    Status {
        bridge,
        bwrap_found: places.has_program("bwrap"),
        python3_found: places.has_program("python3"),
        openxr_ready: openxr_manifest.is_some(),
        openxr_manifest,
        sober_apks_found,
        active_payload,
    }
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
            "no verified Roblox payload is active yet (run import-sober + canary first)".to_owned(),
        );
    }

    let mut command = Command::new(&bridge.launcher);
    command
        .args(["vr", "--quality", quality])
        .env("SNAILXR_OPENXR_MANIFEST", &openxr_manifest)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0);
    for name in ["APPDIR", "APPIMAGE", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("could not start {}: {e}", bridge.launcher.display()))?;
    let _ = std::thread::Builder::new()
        .name("roblox-vr-launch".into())
        .spawn(move || {
            let _ = child.wait();
        });
    Ok(())
}

/// Human-readable summary printed by `snailxr-hub-cli roblox status`.
pub fn describe(status: &Status) -> String {
    let mut out = String::new();
    match &status.bridge {
        Some(bridge) => out += &format!("bridge: {}\n", bridge.root.display()),
        None => out += "bridge: not installed (install snailxr-roblox-vr companion package)\n",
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
        "sober apks: {}\n",
        if status.sober_apks_found {
            "found (read-only)"
        } else {
            "not found"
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
        None => out += "active payload: none (stage and verify with import-sober + canary)\n",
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
        let places = Places::from_lookup(&paths, |k| (k == "PATH").then(|| bin.clone()));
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
        std::fs::write(bin.join("bwrap"), b"").unwrap();
        std::fs::write(bin.join("python3"), b"").unwrap();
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

    #[test]
    fn reports_missing_bridge_and_prereqs_cleanly() {
        let m = machine("empty");
        let st = status(&m.places);
        assert!(!st.installed());
        assert!(!st.ready());
        assert!(!st.bwrap_found);
        assert!(!st.openxr_ready);
        let text = describe(&st);
        assert!(text.contains("bridge: not installed"));
        assert!(text.contains("ready: no"));
    }

    #[test]
    fn reports_ready_when_bridge_prereqs_and_payload_exist() {
        let m = machine("ready");
        install_fake_bridge(&m);
        install_fake_prereqs(&m);
        install_fake_payload(&m);
        std::fs::create_dir_all(&m.places.sober_apk_dir).unwrap();
        std::fs::write(m.places.sober_apk_dir.join("base.apk"), b"").unwrap();
        std::fs::write(m.places.sober_apk_dir.join("split_config.x86_64.apk"), b"").unwrap();

        let st = status(&m.places);
        assert!(st.installed());
        assert!(st.ready());
        assert!(st.can_import_sober());
        assert_eq!(
            st.active_payload.as_ref().map(|p| p.version_name.as_str()),
            Some("2.742.1059")
        );
        let text = describe(&st);
        assert!(text.contains("ready: yes"));
        assert!(text.contains("Roblox 2.742.1059"));
    }

    #[test]
    fn import_sober_invokes_launcher_and_rejects_invalid_quality() {
        let m = machine("import");
        install_fake_bridge(&m);
        install_fake_prereqs(&m);
        std::fs::create_dir_all(&m.places.sober_apk_dir).unwrap();
        std::fs::write(m.places.sober_apk_dir.join("base.apk"), b"").unwrap();
        std::fs::write(m.places.sober_apk_dir.join("split_config.x86_64.apk"), b"").unwrap();

        let launcher = m.places.installed_dir.join("tools/roblox-vr.sh");
        let cmd = format!("{} import-sober", launcher.display());
        let sys = FakeSystem::new().command(&cmd, true, "3222-abc\n");
        let out = import_sober(&sys, &m.places).unwrap();
        assert_eq!(out, "3222-abc");
        assert!(launch_vr(&m.places, "invalid").is_err());
        assert!(launch_vr(&m.places, "balanced").is_err()); // no active payload yet
    }
}
