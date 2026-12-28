//! The «SnailXR (VR view)» OBS source, installed from the app with one button.
//!
//! The release carries the plugin already built (`obs/snailxr-source.so`, compiled in CI against
//! the libobs headers), so the user needs neither a compiler nor OBS's development files. This
//! module copies it where OBS looks for user plugins, for every OBS it finds:
//!
//! * native OBS: `~/.config/obs-studio/plugins/snailxr-source/bin/64bit/`;
//! * the OBS Flatpak: the same path under `~/.var/app/com.obsproject.Studio/config/`, plus a
//!   `flatpak override` so the sandbox can reach the server's socket directory
//!   (`~/.local/share/snailxr/run`). Connecting to a Unix socket needs write access, so it is not
//!   read-only.
//!
//! The same `.so` carries «VRChat camera (SnailXR)» (`crates/snail-spout-obs`), which reads the
//! Spout camera from `snail-spout-bridge`. So that it works without starting anything by hand,
//! the button also writes two user units of systemd (docs/plans/SPOUT_CAMERA_OBS_PLAN.md §5):
//!
//! * `snail-spout.socket` listens on `~/.local/share/snailxr/run/spout.sock`;
//! * `snail-spout.service` runs the bridge when OBS connects. It leaves by itself a minute after
//!   OBS stops asking, so nothing stays running in between.
//!
//! Both carry the installer marker; only units with it are ever replaced or removed. Without a
//! systemd user manager the units are skipped and the bridge is started by hand.
//!
//! Same result as `tools/install_obs_plugin.sh`, which stays for builds from the repository.
//! Files are written for real (tests use a temporary `$HOME`); commands go through [`System`].
//! Nothing needs root, and the plugin directory is SnailXR's own name, so removing it never
//! touches another plugin.

use std::path::{Path, PathBuf};

use crate::autostart::{check_path, MARKER};
use crate::paths::Paths;
use crate::store::write_atomic;
use crate::system::System;

/// Flathub's id of OBS Studio.
pub const FLATPAK_APP: &str = "com.obsproject.Studio";
/// The plugin's directory under `obs-studio/plugins`.
pub const PLUGIN_DIR: &str = "snailxr-source";
/// The plugin's file name.
pub const FILE: &str = "snailxr-source.so";
/// Where the release keeps it, relative to the release root.
pub const IN_RELEASE: &str = "obs/snailxr-source.so";
/// The user unit that listens for the VRChat camera source.
pub const SPOUT_SOCKET_UNIT: &str = "snail-spout.socket";
/// The user unit that runs the bridge when the source connects.
pub const SPOUT_SERVICE_UNIT: &str = "snail-spout.service";
/// The bridge's socket in the socket directory.
pub const SPOUT_SOCKET: &str = "spout.sock";
/// The bridge, in a release's `bin/`.
pub const BRIDGE: &str = "snail-spout-bridge";
/// The Windows helper the bridge starts next to the game, beside the bridge in a release.
pub const HELPER: &str = "snail-spout-helper.exe";

/// The bridge of the VRChat camera and its helper.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bridge {
    /// `snail-spout-bridge`.
    pub bin: PathBuf,
    /// `snail-spout-helper.exe`.
    pub helper: PathBuf,
}

impl Bridge {
    fn in_release(root: &Path) -> Self {
        Self {
            bin: root.join("bin").join(BRIDGE),
            helper: root.join("bin").join(HELPER),
        }
    }

    /// Built in a checkout: the workspace's `target/` and the helper's own.
    fn in_checkout(root: &Path) -> Self {
        Self {
            bin: root.join("target/release").join(BRIDGE),
            helper: root
                .join("apps/snail-spout-helper/target/x86_64-pc-windows-gnu/release")
                .join(HELPER),
        }
    }

    fn exists(&self) -> bool {
        self.bin.is_file() && self.helper.is_file()
    }
}

/// Where OBS and its pieces live on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// `~/.config/obs-studio` (follows `XDG_CONFIG_HOME`): native OBS has run here.
    pub native_config: PathBuf,
    /// `~/.var/app/com.obsproject.Studio/config/obs-studio`.
    pub flatpak_config: PathBuf,
    /// Installations of the Flatpak (user and system); any of them existing means it is there.
    pub flatpak_apps: Vec<PathBuf>,
    /// The user's override file of the OBS Flatpak.
    pub flatpak_override: PathBuf,
    /// The server's socket directory, which the Flatpak must reach.
    pub socket_dir: PathBuf,
    /// `PATH`, to find the native `obs`.
    pub bin_dirs: Vec<PathBuf>,
    /// `/proc`, to tell whether OBS is running.
    pub proc: PathBuf,
    /// `~/.config/systemd/user` (follows `XDG_CONFIG_HOME`).
    pub unit_dir: PathBuf,
    /// The systemd user manager's private socket: it exists while the manager runs.
    pub systemd_user: Option<PathBuf>,
    /// Where the bridge may be, best first. The units point at the first one found, so the
    /// installed release (`current`, the same path across updates) goes before a checkout.
    pub bridges: Vec<Bridge>,
}

fn absolute(value: Option<String>) -> Option<PathBuf> {
    value
        .filter(|v| v.starts_with('/'))
        .map(|v| PathBuf::from(v.trim_end_matches('/')))
}

impl Places {
    /// From the app's paths and any key lookup (tests pass a map).
    pub fn from_lookup(paths: &Paths, get: impl Fn(&str) -> Option<String>) -> Self {
        let home = paths.home();
        let data_home = paths
            .data
            .parent()
            .map_or_else(|| home.join(".local/share"), Path::to_path_buf);
        let user_flatpak =
            absolute(get("FLATPAK_USER_DIR")).unwrap_or_else(|| data_home.join("flatpak"));
        let system_flatpak = absolute(get("FLATPAK_SYSTEM_DIR"))
            .unwrap_or_else(|| PathBuf::from("/var/lib/flatpak"));
        let bin_dirs = get("PATH")
            .unwrap_or_default()
            .split(':')
            .filter(|d| d.starts_with('/'))
            .map(PathBuf::from)
            .collect();
        Self {
            native_config: paths.config_home().join("obs-studio"),
            flatpak_config: home
                .join(".var/app")
                .join(FLATPAK_APP)
                .join("config/obs-studio"),
            flatpak_apps: vec![
                user_flatpak.join("app").join(FLATPAK_APP),
                system_flatpak.join("app").join(FLATPAK_APP),
            ],
            flatpak_override: user_flatpak.join("overrides").join(FLATPAK_APP),
            socket_dir: paths.ipc_dir.clone(),
            bin_dirs,
            proc: PathBuf::from("/proc"),
            unit_dir: paths.config_home().join("systemd/user"),
            systemd_user: paths
                .runtime_dir
                .as_ref()
                .map(|dir| dir.join("systemd/private")),
            bridges: vec![Bridge::in_release(&paths.current())],
        }
    }

    /// From the process environment. A build from the repository also looks for the bridge
    /// built in that checkout.
    pub fn from_process(paths: &Paths) -> Self {
        let mut places = Self::from_lookup(paths, |key| std::env::var(key).ok());
        if let Ok(exe) = std::env::current_exe() {
            if let Some(root) = exe.parent().and_then(Path::parent) {
                let release_bridge = Bridge::in_release(root);
                if !places.bridges.contains(&release_bridge) {
                    places.bridges.push(release_bridge);
                }
            }
            places.add_checkout_bridges(&exe);
        }
        places
    }

    /// `apps/snailxr-hub/target/<profile>/snailxr-hub` in a checkout: the bridge of that
    /// checkout comes after the installed one.
    pub fn add_checkout_bridges(&mut self, exe: &Path) {
        self.bridges.extend(
            exe.ancestors()
                .skip(1)
                .take(6)
                .filter(|dir| dir.join("apps/snail-spout-bridge").is_dir())
                .map(Bridge::in_checkout),
        );
    }

    /// The first bridge that is really there.
    pub fn bridge(&self) -> Option<&Bridge> {
        self.bridges.iter().find(|b| b.exists())
    }

    fn socket_unit(&self) -> PathBuf {
        self.unit_dir.join(SPOUT_SOCKET_UNIT)
    }

    fn service_unit(&self) -> PathBuf {
        self.unit_dir.join(SPOUT_SERVICE_UNIT)
    }

    /// The link `systemctl enable` makes for the socket.
    fn socket_wanted(&self) -> PathBuf {
        self.unit_dir
            .join("sockets.target.wants")
            .join(SPOUT_SOCKET_UNIT)
    }

    fn plugin(config: &Path) -> PathBuf {
        config
            .join("plugins")
            .join(PLUGIN_DIR)
            .join("bin/64bit")
            .join(FILE)
    }

    /// Where native OBS loads the plugin from.
    pub fn native_plugin(&self) -> PathBuf {
        Self::plugin(&self.native_config)
    }

    /// Where the OBS Flatpak loads the plugin from.
    pub fn flatpak_plugin(&self) -> PathBuf {
        Self::plugin(&self.flatpak_config)
    }
}

/// The plugin file to install: the running release's, else the installed one, else a build from
/// the repository (development). `None` when this build has none.
pub fn find_source(paths: &Paths, exe: &Path) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    // `<release>/bin/snailxr-hub`: the release this app came in, the newest it knows.
    if let Some(root) = exe.parent().and_then(Path::parent) {
        candidates.push(root.join(IN_RELEASE));
    }
    candidates.push(paths.current().join(IN_RELEASE));
    // `apps/snailxr-hub/target/<profile>/snailxr-hub` in a checkout.
    candidates.extend(
        exe.ancestors()
            .skip(1)
            .take(6)
            .map(|dir| dir.join("integrations/obs-snailxr/build").join(FILE)),
    );
    candidates.into_iter().find(|c| c.is_file())
}

/// One OBS: native or the Flatpak.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    /// This OBS is on the machine.
    pub found: bool,
    /// The plugin is in its plugin directory.
    pub installed: bool,
    /// What is installed is the plugin this release carries.
    pub current: bool,
    /// Where it goes.
    pub file: PathBuf,
}

/// What the app can say about the OBS plugin right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// The plugin this build carries; `None`: nothing to install.
    pub source: Option<PathBuf>,
    /// Native OBS.
    pub native: Target,
    /// The OBS Flatpak.
    pub flatpak: Target,
    /// The Flatpak may reach the socket directory.
    pub flatpak_access: bool,
    /// OBS is running: it loads plugins only when it starts.
    pub obs_running: bool,
    /// The bridge of the VRChat camera source and its units.
    pub camera: Camera,
}

/// How the VRChat camera's bridge stands.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Camera {
    /// The bridge this build has; `None`: a build without it.
    pub bridge: Option<Bridge>,
    /// A systemd user manager is running.
    pub systemd: bool,
    /// Both units are SnailXR's and say what this build would write.
    pub units: bool,
    /// The socket is enabled (starts at login).
    pub enabled: bool,
    /// A unit with our name that SnailXR did not write: it is never replaced.
    pub foreign: bool,
    /// SnailXR's own camera units exist on disk, but point at a missing bridge/helper
    /// while this build carries no bridge to replace them.
    pub broken: bool,
}

impl Camera {
    /// Nothing for the app to do: set up, or nothing it can set up.
    pub fn settled(&self) -> bool {
        if !self.systemd || self.foreign {
            return true;
        }
        if self.bridge.is_none() {
            return !self.broken;
        }
        self.units && self.enabled
    }
}

impl Status {
    /// Some OBS is on the machine.
    pub fn obs_found(&self) -> bool {
        self.native.found || self.flatpak.found
    }

    /// Installed in every OBS found, the plugin of this release, and reachable.
    pub fn ready(&self) -> bool {
        self.obs_found()
            && [&self.native, &self.flatpak]
                .iter()
                .all(|t| !t.found || (t.installed && t.current))
            && (!self.flatpak.found || self.flatpak_access)
            && self.camera.settled()
    }

    /// Installed in some OBS (maybe an older build, maybe not in all of them).
    pub fn installed(&self) -> bool {
        self.native.installed || self.flatpak.installed
    }

    /// Installed, but something is behind: another build, an OBS without it, no socket access.
    pub fn stale(&self) -> bool {
        self.installed() && !self.ready()
    }
}

fn same_bytes(a: &Path, b: &Path) -> bool {
    match (std::fs::read(a), std::fs::read(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

fn target(found: bool, file: PathBuf, source: Option<&Path>) -> Target {
    let installed = file.is_file();
    Target {
        found,
        installed,
        current: installed && source.is_some_and(|s| same_bytes(s, &file)),
        file,
    }
}

/// The override file grants the directory (`filesystems=` holds it, without a later `!`).
fn grants(override_text: &str, dir: &Path) -> bool {
    let dir = dir.to_string_lossy();
    let dir = dir.trim_end_matches('/');
    let mut in_context = false;
    let mut granted = false;
    for line in override_text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_context = line == "[Context]";
            continue;
        }
        let Some(list) = line.strip_prefix("filesystems=").filter(|_| in_context) else {
            continue;
        };
        for entry in list.split(';').filter(|e| !e.is_empty()) {
            let (negated, rest) = match entry.strip_prefix('!') {
                Some(r) => (true, r),
                None => (false, entry),
            };
            let path = rest.rsplit_once(':').map_or(rest, |(p, mode)| {
                if matches!(mode, "rw" | "create") {
                    p
                } else {
                    rest
                }
            });
            if path.trim_end_matches('/') == dir {
                granted = !negated;
            }
        }
    }
    granted
}

fn obs_running(proc: &Path) -> bool {
    let Ok(entries) = std::fs::read_dir(proc) else {
        return false;
    };
    entries.filter_map(Result::ok).any(|entry| {
        let name = entry.file_name();
        let numeric = name.to_string_lossy().bytes().all(|b| b.is_ascii_digit());
        numeric
            && std::fs::read_to_string(entry.path().join("comm"))
                .is_ok_and(|comm| comm.trim_end() == "obs")
    })
}

/// Reads the machine; changes nothing.
pub fn status(places: &Places, source: Option<&Path>) -> Status {
    let native_found = places.native_config.is_dir()
        || places.bin_dirs.iter().any(|dir| dir.join("obs").is_file());
    let flatpak_found = places.flatpak_apps.iter().any(|dir| dir.is_dir());
    let flatpak_access = std::fs::read_to_string(&places.flatpak_override)
        .is_ok_and(|text| grants(&text, &places.socket_dir));
    Status {
        source: source.map(Path::to_path_buf),
        native: target(native_found, places.native_plugin(), source),
        flatpak: target(flatpak_found, places.flatpak_plugin(), source),
        flatpak_access,
        obs_running: obs_running(&places.proc),
        camera: camera(places),
    }
}

fn read_text(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn ours(path: &Path) -> bool {
    read_text(path).is_some_and(|t| t.contains(MARKER))
}

/// Checks that every quoted path on `ExecStart=` in our generated service unit exists.
fn service_exec_exists(service_text: &str) -> bool {
    let Some(line) = service_text
        .lines()
        .find_map(|l| l.trim().strip_prefix("ExecStart="))
    else {
        return false;
    };
    let mut parts = line.split('"');
    let _before = parts.next();
    let mut found = false;
    while let Some(quoted) = parts.next() {
        found = true;
        if !Path::new(quoted).is_file() {
            return false;
        }
        // Skip the unquoted segment between quoted paths.
        let _ = parts.next();
    }
    found
}

fn camera(places: &Places) -> Camera {
    let bridge = places.bridge().cloned();
    let socket_unit = places.socket_unit();
    let service_unit = places.service_unit();
    let foreign = [&socket_unit, &service_unit]
        .iter()
        .any(|u| u.symlink_metadata().is_ok() && !ours(u));
    let expected = bridge.as_ref().and_then(|b| render_units(places, b).ok());
    let units = expected.is_some_and(|(socket, service)| {
        read_text(&socket_unit).as_deref() == Some(socket.as_str())
            && read_text(&service_unit).as_deref() == Some(service.as_str())
    });
    let ours_exist = ours(&socket_unit) || ours(&service_unit);
    let broken = bridge.is_none()
        && !foreign
        && ours_exist
        && !read_text(&service_unit).is_some_and(|text| service_exec_exists(&text));
    Camera {
        bridge,
        systemd: places.systemd_user.as_ref().is_some_and(|p| p.exists()),
        units,
        enabled: places.socket_wanted().symlink_metadata().is_ok(),
        foreign,
        broken,
    }
}

/// The two units, socket then service.
fn render_units(places: &Places, bridge: &Bridge) -> Result<(String, String), String> {
    let socket = check_path(&places.socket_dir.join(SPOUT_SOCKET))?;
    let bin = check_path(&bridge.bin)?;
    let helper = check_path(&bridge.helper)?;
    let socket_unit = format!(
        "# {MARKER}. Rewritten by the app: do not edit.\n\
         [Unit]\n\
         Description=SnailXR: VRChat camera for OBS (socket)\n\
         Documentation=https://github.com/stwbzy/SnailXR\n\
         \n\
         [Socket]\n\
         ListenSequentialPacket={socket}\n\
         SocketMode=0600\n\
         DirectoryMode=0700\n\
         RemoveOnStop=yes\n\
         \n\
         [Install]\n\
         WantedBy=sockets.target\n"
    );
    let service_unit = format!(
        "# {MARKER}. Rewritten by the app: do not edit.\n\
         [Unit]\n\
         Description=SnailXR: VRChat camera for OBS (bridge to the game)\n\
         Documentation=https://github.com/stwbzy/SnailXR\n\
         Requires={SPOUT_SOCKET_UNIT}\n\
         After={SPOUT_SOCKET_UNIT}\n\
         \n\
         [Service]\n\
         Type=simple\n\
         # Started by the socket when OBS shows the source; leaves a minute after OBS stops.\n\
         ExecStart=\"{bin}\" serve --helper \"{helper}\"\n\
         # Stopping ends the helper with it (same control group); this removes its ring files.\n\
         ExecStopPost=\"{bin}\" clean\n\
         TimeoutStopSec=10\n"
    );
    Ok((socket_unit, service_unit))
}

fn systemctl(system: &dyn System, args: &[&str]) -> Result<(), String> {
    let mut full = vec!["--user"];
    full.extend_from_slice(args);
    match system.run("systemctl", &full) {
        Some(out) if out.success => Ok(()),
        Some(_) => Err(format!("systemctl --user {} failed", args.join(" "))),
        None => Err(format!(
            "systemctl --user {} could not run (not installed, or it did not answer)",
            args.join(" ")
        )),
    }
}

/// Writes the units and turns the socket on. Without a bridge or a systemd user manager it
/// does nothing (except cleaning up broken SnailXR camera units left behind by an older build);
/// a unit of another program in the way is an error.
fn install_camera(system: &dyn System, places: &Places, camera: &Camera) -> Result<(), String> {
    let Some(bridge) = &camera.bridge else {
        if camera.broken {
            uninstall_camera(system, places)?;
        }
        return Ok(());
    };
    if !camera.systemd {
        return Ok(());
    }
    if camera.foreign {
        return Err(format!(
            "{} or {} belongs to another program; remove it by hand first",
            places.socket_unit().display(),
            places.service_unit().display()
        ));
    }
    let (socket, service) = render_units(places, bridge)?;
    write_atomic(&places.service_unit(), service.as_bytes(), 0o644)
        .map_err(|e| format!("{}: {e}", places.service_unit().display()))?;
    write_atomic(&places.socket_unit(), socket.as_bytes(), 0o644)
        .map_err(|e| format!("{}: {e}", places.socket_unit().display()))?;
    systemctl(system, &["daemon-reload"])?;
    systemctl(system, &["enable", "--now", SPOUT_SOCKET_UNIT])
}

/// Stops and removes the units SnailXR wrote; leaves anyone else's.
fn uninstall_camera(system: &dyn System, places: &Places) -> Result<(), String> {
    let socket_unit = places.socket_unit();
    let service_unit = places.service_unit();
    let socket_ours = ours(&socket_unit);
    let service_ours = ours(&service_unit);
    if !socket_ours && !service_ours {
        return Ok(());
    }
    let systemd = places.systemd_user.as_ref().is_some_and(|p| p.exists());
    if systemd {
        if socket_ours {
            systemctl(system, &["disable", "--now", SPOUT_SOCKET_UNIT])?;
        }
        if service_ours {
            systemctl(system, &["stop", SPOUT_SERVICE_UNIT])?;
        }
    }
    for (unit, is_ours) in [(&socket_unit, socket_ours), (&service_unit, service_ours)] {
        if !is_ours {
            continue;
        }
        match std::fs::remove_file(unit) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(format!("{}: {e}", unit.display())),
        }
    }
    if systemd {
        systemctl(system, &["daemon-reload"])?;
    }
    Ok(())
}

fn flatpak_override(system: &dyn System, grant: &str, dir: &Path) -> Result<(), String> {
    let flag = format!("--{grant}={}", dir.display());
    match system.run("flatpak", &["override", "--user", &flag, FLATPAK_APP]) {
        Some(out) if out.success => Ok(()),
        Some(_) => Err(format!("flatpak override {flag} {FLATPAK_APP} failed")),
        None => Err(format!(
            "flatpak override {flag} {FLATPAK_APP} could not run (flatpak is missing, or it did not answer)"
        )),
    }
}

/// Copies the plugin into every OBS found and lets the Flatpak reach the socket. A plugin OBS has
/// loaded keeps its old file: the copy is a rename, so a running OBS is never disturbed.
pub fn install(
    system: &dyn System,
    places: &Places,
    source: Option<&Path>,
) -> Result<Status, String> {
    let before = status(places, source);
    let Some(source) = source else {
        return Err("this SnailXR build does not include the OBS plugin".to_owned());
    };
    if !before.obs_found() {
        return Err(
            "OBS Studio was not found: install it (native or Flatpak), then try again".to_owned(),
        );
    }
    let bytes = std::fs::read(source).map_err(|e| format!("{}: {e}", source.display()))?;
    for target in [&before.native, &before.flatpak] {
        if target.found {
            write_atomic(&target.file, &bytes, 0o755)
                .map_err(|e| format!("{}: {e}", target.file.display()))?;
        }
    }
    if before.flatpak.found {
        create_private_dir(&places.socket_dir)?;
        flatpak_override(system, "filesystem", &places.socket_dir)?;
    }
    install_camera(system, places, &before.camera)?;
    Ok(status(places, Some(source)))
}

fn create_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("{}: {e}", dir.display()))
}

fn remove_dir(dir: &Path) -> Result<(), String> {
    match std::fs::remove_dir_all(dir) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", dir.display())),
    }
}

/// Removes the plugin from both OBS and takes the Flatpak's socket access back.
pub fn uninstall(
    system: &dyn System,
    places: &Places,
    source: Option<&Path>,
) -> Result<Status, String> {
    for config in [&places.native_config, &places.flatpak_config] {
        remove_dir(&config.join("plugins").join(PLUGIN_DIR))?;
    }
    let granted = std::fs::read_to_string(&places.flatpak_override)
        .is_ok_and(|text| grants(&text, &places.socket_dir));
    if granted {
        flatpak_override(system, "nofilesystem", &places.socket_dir)?;
    }
    uninstall_camera(system, places)?;
    Ok(status(places, source))
}

/// The lines `obs status` prints (the window shows the same facts).
pub fn describe(status: &Status) -> String {
    let mut out = String::new();
    match &status.source {
        Some(source) => out += &format!("plugin: {}\n", source.display()),
        None => out += "plugin: not included in this build\n",
    }
    for (name, target) in [
        ("native OBS", &status.native),
        ("OBS Flatpak", &status.flatpak),
    ] {
        let state = match (target.found, target.installed, target.current) {
            (false, false, _) => "not found",
            (_, false, _) => "found, plugin not installed",
            (_, true, true) => "installed",
            (_, true, false) => "installed (another build)",
        };
        out += &format!("{name}: {state}\n");
    }
    if status.flatpak.found {
        let access = if status.flatpak_access { "yes" } else { "no" };
        out += &format!("Flatpak can reach the socket: {access}\n");
    }
    let camera = &status.camera;
    let service = match (&camera.bridge, camera.systemd) {
        (None, _) if camera.broken => {
            "not included in this build (stale units point to a missing bridge; reinstall to clean up)".to_owned()
        }
        (None, _) => {
            "not included in this build (missing snail-spout-bridge / snail-spout-helper.exe)"
                .to_owned()
        }
        (Some(_), _) if camera.foreign => {
            "a unit of another program has its name; not set up".to_owned()
        }
        (Some(b), false) => format!(
            "no systemd user manager: start \"{}\" serve by hand",
            b.bin.display()
        ),
        (Some(_), true) if camera.units && camera.enabled => {
            "on (starts when OBS shows the source)".to_owned()
        }
        (Some(_), true) if camera.units => "set up, but off".to_owned(),
        (Some(_), true) => "not set up".to_owned(),
    };
    out += &format!("VRChat camera bridge: {service}\n");
    if status.obs_running && status.installed() {
        out += "OBS is running: restart it to load the plugin\n";
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    struct Machine {
        root: PathBuf,
        paths: Paths,
        places: Places,
        source: PathBuf,
    }

    impl Drop for Machine {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn machine(tag: &str) -> Machine {
        let root = std::env::temp_dir().join(format!("hub-obs-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = root.join("home").to_string_lossy().into_owned();
        let system_flatpak = root.join("var-lib-flatpak").to_string_lossy().into_owned();
        let bin = root.join("bin").to_string_lossy().into_owned();
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| home.clone())).unwrap();
        let mut places = Places::from_lookup(&paths, |k| match k {
            "FLATPAK_SYSTEM_DIR" => Some(system_flatpak.clone()),
            "PATH" => Some(bin.clone()),
            _ => None,
        });
        places.proc = root.join("proc");
        let source = root.join("release").join(IN_RELEASE);
        std::fs::create_dir_all(source.parent().unwrap()).unwrap();
        std::fs::write(&source, b"\x7fELF plugin v2").unwrap();
        Machine {
            root,
            paths,
            places,
            source,
        }
    }

    fn with_native(m: &Machine) {
        std::fs::create_dir_all(m.root.join("bin")).unwrap();
        std::fs::write(m.root.join("bin/obs"), "").unwrap();
    }

    fn with_flatpak(m: &Machine) {
        std::fs::create_dir_all(&m.places.flatpak_apps[1]).unwrap();
    }

    fn override_ok(m: &Machine, grant: &str) -> FakeSystem {
        let call = format!(
            "flatpak override --user --{grant}={} {FLATPAK_APP}",
            m.places.socket_dir.display()
        );
        FakeSystem::new().command(&call, true, "")
    }

    #[test]
    fn places_follow_the_flatpak_and_xdg_layout() {
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| "/home/ana".into())).unwrap();
        let places = Places::from_lookup(&paths, |_| None);
        assert_eq!(
            places.native_plugin(),
            Path::new(
                "/home/ana/.config/obs-studio/plugins/snailxr-source/bin/64bit/snailxr-source.so"
            )
        );
        assert_eq!(
            places.flatpak_plugin(),
            Path::new("/home/ana/.var/app/com.obsproject.Studio/config/obs-studio/plugins/snailxr-source/bin/64bit/snailxr-source.so")
        );
        assert_eq!(
            places.flatpak_override,
            Path::new("/home/ana/.local/share/flatpak/overrides/com.obsproject.Studio")
        );
        assert_eq!(
            places.socket_dir,
            Path::new("/home/ana/.local/share/snailxr/run")
        );
    }

    #[test]
    fn the_override_file_is_read_like_flatpak_writes_it() {
        let dir = Path::new("/home/ana/.local/share/snailxr/run");
        let granted = "[Context]\nfilesystems=xdg-videos;/home/ana/.local/share/snailxr/run;\n";
        assert!(grants(granted, dir));
        assert!(grants(
            "[Context]\nfilesystems=/home/ana/.local/share/snailxr/run:rw;\n",
            dir
        ));
        assert!(!grants(
            "[Context]\nfilesystems=!/home/ana/.local/share/snailxr/run;\n",
            dir
        ));
        assert!(!grants(
            "[Context]\nfilesystems=/home/ana/.local/share/snailxr/run/x;\n",
            dir
        ));
        assert!(!grants(
            "[Environment]\nfilesystems=/home/ana/.local/share/snailxr/run;\n",
            dir
        ));
        assert!(!grants("", dir));
    }

    #[test]
    fn without_obs_there_is_nothing_to_install_into() {
        let m = machine("none");
        let status = status(&m.places, Some(&m.source));
        assert!(!status.obs_found() && !status.ready() && !status.installed());
        let error = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap_err();
        assert!(error.contains("OBS Studio was not found"), "{error}");
    }

    #[test]
    fn a_build_without_the_plugin_says_so() {
        let m = machine("nosource");
        with_native(&m);
        let error = install(&FakeSystem::new(), &m.places, None).unwrap_err();
        assert!(error.contains("does not include"), "{error}");
        assert!(!m.places.native_plugin().exists());
    }

    #[test]
    fn native_obs_gets_the_plugin_and_no_flatpak_command_runs() {
        let m = machine("native");
        with_native(&m);
        // No command answers: calling flatpak would fail the install.
        let status = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(status.ready() && status.native.installed && status.native.current);
        assert!(!status.flatpak.found && !status.flatpak.installed);
        assert_eq!(
            std::fs::read(m.places.native_plugin()).unwrap(),
            b"\x7fELF plugin v2"
        );
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(m.places.native_plugin())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o755);
    }

    #[test]
    fn a_config_directory_alone_counts_as_native_obs() {
        let m = machine("config");
        std::fs::create_dir_all(&m.places.native_config).unwrap();
        assert!(status(&m.places, Some(&m.source)).native.found);
    }

    #[test]
    fn the_flatpak_gets_the_plugin_and_the_socket_directory() {
        let m = machine("flatpak");
        with_flatpak(&m);
        let system = override_ok(&m, "filesystem");
        let status = install(&system, &m.places, Some(&m.source)).unwrap();
        assert!(status.flatpak.installed && status.flatpak.current && !status.native.found);
        // The fake command writes nothing, so access still reads as missing.
        assert!(!status.flatpak_access && !status.ready() && status.stale());
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&m.places.socket_dir)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
        std::fs::create_dir_all(m.places.flatpak_override.parent().unwrap()).unwrap();
        let text = format!(
            "[Context]\nfilesystems={};\n",
            m.places.socket_dir.display()
        );
        std::fs::write(&m.places.flatpak_override, text).unwrap();
        assert!(super::status(&m.places, Some(&m.source)).ready());
    }

    #[test]
    fn a_failing_flatpak_override_is_an_error() {
        let m = machine("flatpak-fails");
        with_flatpak(&m);
        let error = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap_err();
        assert!(error.contains("flatpak override"), "{error}");
    }

    #[test]
    fn an_older_build_is_stale_and_reinstalling_replaces_it() {
        let m = machine("stale");
        with_native(&m);
        let file = m.places.native_plugin();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, b"\x7fELF plugin v1").unwrap();
        let before = status(&m.places, Some(&m.source));
        assert!(before.native.installed && !before.native.current && before.stale());
        let after = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(after.ready() && !after.stale());
    }

    #[test]
    fn uninstalling_removes_only_our_plugin_and_the_grant() {
        let m = machine("uninstall");
        with_native(&m);
        with_flatpak(&m);
        let other = m
            .places
            .native_config
            .join("plugins/other-plugin/bin/64bit/other.so");
        std::fs::create_dir_all(other.parent().unwrap()).unwrap();
        std::fs::write(&other, "").unwrap();
        install(&override_ok(&m, "filesystem"), &m.places, Some(&m.source)).unwrap();
        std::fs::create_dir_all(m.places.flatpak_override.parent().unwrap()).unwrap();
        let text = format!(
            "[Context]\nfilesystems={};\n",
            m.places.socket_dir.display()
        );
        std::fs::write(&m.places.flatpak_override, text).unwrap();
        let status =
            uninstall(&override_ok(&m, "nofilesystem"), &m.places, Some(&m.source)).unwrap();
        assert!(!status.installed());
        assert!(!m
            .places
            .native_config
            .join("plugins")
            .join(PLUGIN_DIR)
            .exists());
        assert!(!m
            .places
            .flatpak_config
            .join("plugins")
            .join(PLUGIN_DIR)
            .exists());
        assert!(other.is_file());
    }

    #[test]
    fn uninstalling_without_a_grant_runs_no_command() {
        let m = machine("uninstall-plain");
        with_native(&m);
        install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        let status = uninstall(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(!status.installed());
    }

    #[test]
    fn a_running_obs_is_noticed() {
        let m = machine("running");
        let process = m.places.proc.join("4242");
        std::fs::create_dir_all(&process).unwrap();
        std::fs::write(process.join("comm"), "obs\n").unwrap();
        assert!(status(&m.places, None).obs_running);
        std::fs::write(process.join("comm"), "obs-browser-pa\n").unwrap();
        assert!(!status(&m.places, None).obs_running);
    }

    #[test]
    fn the_source_prefers_the_running_release_then_the_installed_one() {
        let m = machine("source");
        let exe = m.root.join("release/bin/snailxr-hub");
        assert_eq!(
            find_source(&m.paths, &exe).as_deref(),
            Some(m.source.as_path())
        );
        let installed = m.paths.current().join(IN_RELEASE);
        std::fs::create_dir_all(installed.parent().unwrap()).unwrap();
        std::fs::write(&installed, "").unwrap();
        let elsewhere = m.root.join("appimage/usr/bin/snailxr-hub");
        assert_eq!(find_source(&m.paths, &elsewhere), Some(installed));
    }

    #[test]
    fn a_checkout_build_is_found_from_the_target_directory() {
        let m = machine("checkout");
        let built = m
            .root
            .join("repo/integrations/obs-snailxr/build")
            .join(FILE);
        std::fs::create_dir_all(built.parent().unwrap()).unwrap();
        std::fs::write(&built, "").unwrap();
        let exe = m
            .root
            .join("repo/apps/snailxr-hub/target/release/snailxr-hub");
        assert_eq!(find_source(&m.paths, &exe), Some(built));
    }

    /// A release with the bridge, and a running systemd user manager.
    fn with_camera(m: &mut Machine) -> Bridge {
        let bridge = Bridge::in_release(&m.paths.current());
        std::fs::create_dir_all(bridge.bin.parent().unwrap()).unwrap();
        std::fs::write(&bridge.bin, "").unwrap();
        std::fs::write(&bridge.helper, "").unwrap();
        let manager = m.root.join("runtime/systemd/private");
        std::fs::create_dir_all(manager.parent().unwrap()).unwrap();
        std::fs::write(&manager, "").unwrap();
        m.places.systemd_user = Some(manager);
        bridge
    }

    fn systemctl_ok(system: FakeSystem, calls: &[&str]) -> FakeSystem {
        calls.iter().fold(system, |s, call| {
            s.command(&format!("systemctl --user {call}"), true, "")
        })
    }

    /// What `systemctl enable` leaves behind.
    fn enable_link(m: &Machine) {
        let link = m.places.socket_wanted();
        std::fs::create_dir_all(link.parent().unwrap()).unwrap();
        std::os::unix::fs::symlink(m.places.socket_unit(), link).unwrap();
    }

    #[test]
    fn the_camera_units_are_written_and_the_socket_turned_on() {
        let mut m = machine("camera");
        with_native(&m);
        let bridge = with_camera(&mut m);
        let before = status(&m.places, Some(&m.source));
        assert!(before.camera.systemd && !before.camera.units && !before.ready());
        let system = systemctl_ok(
            FakeSystem::new(),
            &["daemon-reload", "enable --now snail-spout.socket"],
        );
        let after = install(&system, &m.places, Some(&m.source)).unwrap();
        assert!(after.camera.units && !after.camera.enabled && !after.ready());
        enable_link(&m);
        assert!(status(&m.places, Some(&m.source)).ready());

        let socket = std::fs::read_to_string(m.places.socket_unit()).unwrap();
        assert!(socket.starts_with("# Installed by SnailXR."), "{socket}");
        let listen = format!(
            "ListenSequentialPacket={}\n",
            m.places.socket_dir.join(SPOUT_SOCKET).display()
        );
        assert!(socket.contains(&listen), "{socket}");
        assert!(socket.contains("SocketMode=0600\n") && socket.contains("DirectoryMode=0700\n"));
        let service = std::fs::read_to_string(m.places.service_unit()).unwrap();
        let exec = format!(
            "ExecStart=\"{}\" serve --helper \"{}\"\n",
            bridge.bin.display(),
            bridge.helper.display()
        );
        assert!(service.contains(&exec), "{service}");
        assert!(service.contains("clean\n") && !service.contains("[Install]"));
        let text = describe(&status(&m.places, Some(&m.source)));
        assert!(text.contains("VRChat camera bridge: on"), "{text}");
    }

    #[test]
    fn without_systemd_the_camera_needs_nothing_from_the_app() {
        let mut m = machine("camera-nosystemd");
        with_native(&m);
        with_camera(&mut m);
        m.places.systemd_user = Some(m.root.join("nowhere"));
        // No command answers: calling systemctl would fail the install.
        let status = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(status.ready() && !m.places.socket_unit().exists());
        assert!(
            describe(&status).contains("start \""),
            "{}",
            describe(&status)
        );
    }

    #[test]
    fn a_build_without_the_bridge_skips_the_camera() {
        let mut m = machine("camera-nobridge");
        with_native(&m);
        with_camera(&mut m);
        std::fs::remove_file(Bridge::in_release(&m.paths.current()).helper).unwrap();
        let status = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(status.camera.bridge.is_none() && !status.camera.broken && status.ready());
        assert!(describe(&status).contains("not included"));
    }

    #[test]
    fn stale_camera_units_without_a_bridge_are_detected_and_cleaned() {
        let mut m = machine("camera-broken");
        with_native(&m);
        let bridge = with_camera(&mut m);
        let on = systemctl_ok(
            FakeSystem::new(),
            &["daemon-reload", "enable --now snail-spout.socket"],
        );
        install(&on, &m.places, Some(&m.source)).unwrap();
        enable_link(&m);
        // Simulate deleting the old checkout/build that the unit ExecStart points to.
        std::fs::remove_file(&bridge.bin).unwrap();
        std::fs::remove_file(&bridge.helper).unwrap();
        let before = status(&m.places, Some(&m.source));
        assert!(before.camera.bridge.is_none());
        assert!(before.camera.broken);
        assert!(!before.ready() && before.stale());
        assert!(describe(&before).contains("stale units"));

        let off = systemctl_ok(
            FakeSystem::new(),
            &[
                "disable --now snail-spout.socket",
                "stop snail-spout.service",
                "daemon-reload",
            ],
        );
        let after = install(&off, &m.places, Some(&m.source)).unwrap();
        assert!(!after.camera.broken && after.ready());
        assert!(!m.places.socket_unit().exists() && !m.places.service_unit().exists());
    }

    #[test]
    fn a_foreign_unit_is_never_replaced_or_removed() {
        let mut m = machine("camera-foreign");
        with_native(&m);
        with_camera(&mut m);
        std::fs::create_dir_all(&m.places.unit_dir).unwrap();
        std::fs::write(m.places.service_unit(), "[Service]\nExecStart=/bin/true\n").unwrap();
        let before = status(&m.places, Some(&m.source));
        assert!(before.camera.foreign && before.camera.settled());
        let error = install(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap_err();
        assert!(error.contains("another program"), "{error}");
        uninstall(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap();
        assert!(m.places.service_unit().is_file());
    }

    #[test]
    fn uninstalling_stops_and_removes_the_camera_units() {
        let mut m = machine("camera-uninstall");
        with_native(&m);
        with_camera(&mut m);
        let on = systemctl_ok(
            FakeSystem::new(),
            &["daemon-reload", "enable --now snail-spout.socket"],
        );
        install(&on, &m.places, Some(&m.source)).unwrap();
        // Without the disable command answering, uninstalling fails and keeps the units.
        let error = uninstall(&FakeSystem::new(), &m.places, Some(&m.source)).unwrap_err();
        assert!(error.contains("disable --now"), "{error}");
        assert!(m.places.socket_unit().is_file());
        let off = systemctl_ok(
            FakeSystem::new(),
            &[
                "disable --now snail-spout.socket",
                "stop snail-spout.service",
                "daemon-reload",
            ],
        );
        let status = uninstall(&off, &m.places, Some(&m.source)).unwrap();
        assert!(!m.places.socket_unit().exists() && !m.places.service_unit().exists());
        assert!(!status.camera.units && !status.installed());
    }

    #[test]
    fn the_installed_bridge_goes_before_a_checkout() {
        let mut m = machine("camera-checkout");
        let repo = m.root.join("repo");
        std::fs::create_dir_all(repo.join("apps/snail-spout-bridge")).unwrap();
        let built = Bridge::in_checkout(&repo);
        for file in [&built.bin, &built.helper] {
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(file, "").unwrap();
        }
        m.places
            .add_checkout_bridges(&repo.join("apps/snailxr-hub/target/release/snailxr-hub"));
        assert_eq!(m.places.bridge(), Some(&built));
        let installed = with_camera(&mut m);
        assert_eq!(m.places.bridge(), Some(&installed));
    }

    #[test]
    fn describe_names_each_obs() {
        let m = machine("describe");
        with_native(&m);
        let text = describe(&status(&m.places, Some(&m.source)));
        assert!(
            text.contains("native OBS: found, plugin not installed"),
            "{text}"
        );
        assert!(text.contains("OBS Flatpak: not found"), "{text}");
    }
}
