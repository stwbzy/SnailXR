//! Where SnailXR keeps its files. Same rules and test overrides as `tools/dist/lib/common.sh`.

use std::path::{Path, PathBuf};

/// Every location the app reads or writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Paths {
    /// `~/.local/share/snailxr` (follows `XDG_DATA_HOME`).
    pub data: PathBuf,
    /// `~/.config/snailxr` (follows `XDG_CONFIG_HOME`).
    pub config: PathBuf,
    /// `~/.local/state/snailxr/hub` (follows `XDG_STATE_HOME`): rotated logs.
    pub state: PathBuf,
    /// Fixed by the server and `vrclient`: `~/.local/share/snailxr/run`, it ignores `XDG_DATA_HOME`.
    pub ipc_dir: PathBuf,
    /// `$XDG_RUNTIME_DIR`, when set and absolute.
    pub runtime_dir: Option<PathBuf>,
    /// Where the root-owned capture helper lives (`SNAILXR_CAPTURE_PREFIX`).
    pub capture_prefix: PathBuf,
    /// System configuration root (`SNAILXR_SYSCONF_DIR`, default `/etc`).
    pub sysconf: PathBuf,
    /// Device root (`SNAILXR_DEV_DIR`, default `/dev`).
    pub dev: PathBuf,
    /// Reserved ephemeral ports file (`SNAILXR_RESERVED_PORTS_FILE`).
    pub reserved_ports: PathBuf,
}

fn absolute(value: Option<String>) -> Option<PathBuf> {
    value
        .filter(|v| v.starts_with('/'))
        .map(|v| PathBuf::from(v.trim_end_matches('/')))
}

impl Paths {
    /// Reads the process environment.
    pub fn from_env() -> Result<Self, String> {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    /// Builds the paths from any key lookup (tests pass a map).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Result<Self, String> {
        let home = absolute(get("HOME")).ok_or("HOME must be an absolute path")?;
        let xdg =
            |key: &str, fallback: &str| absolute(get(key)).unwrap_or_else(|| home.join(fallback));
        Ok(Self {
            data: xdg("XDG_DATA_HOME", ".local/share").join("snailxr"),
            config: xdg("XDG_CONFIG_HOME", ".config").join("snailxr"),
            state: xdg("XDG_STATE_HOME", ".local/state")
                .join("snailxr")
                .join("hub"),
            ipc_dir: home.join(".local/share/snailxr/run"),
            runtime_dir: absolute(get("XDG_RUNTIME_DIR")),
            capture_prefix: absolute(get("SNAILXR_CAPTURE_PREFIX"))
                .unwrap_or_else(|| PathBuf::from("/usr/local/libexec/snailxr")),
            sysconf: absolute(get("SNAILXR_SYSCONF_DIR")).unwrap_or_else(|| PathBuf::from("/etc")),
            dev: absolute(get("SNAILXR_DEV_DIR")).unwrap_or_else(|| PathBuf::from("/dev")),
            reserved_ports: absolute(get("SNAILXR_RESERVED_PORTS_FILE"))
                .unwrap_or_else(|| PathBuf::from("/proc/sys/net/ipv4/ip_local_reserved_ports")),
        })
    }

    /// The user's home directory (the root of [`Paths::ipc_dir`], which ignores `XDG_*`).
    pub fn home(&self) -> PathBuf {
        self.ipc_dir
            .ancestors()
            .nth(4)
            .map_or_else(|| PathBuf::from("/"), Path::to_path_buf)
    }

    /// The active payload (`versions/<ver>` through the `current` symlink).
    pub fn current(&self) -> PathBuf {
        self.data.join("current")
    }

    /// `snail-server` of the active payload.
    pub fn server_bin(&self) -> PathBuf {
        self.current().join("bin/snail-server")
    }

    /// This app in the active payload: what runs as the daemon, since an AppImage goes away.
    pub fn hub_bin(&self) -> PathBuf {
        self.current().join("bin/snailxr-hub")
    }

    /// The OpenVR runtime the games load.
    pub fn openvr_runtime(&self) -> PathBuf {
        self.current().join("openvr")
    }

    /// Where Steam's games look for the OpenVR runtime to load.
    pub fn openvr_paths(&self) -> PathBuf {
        self.config
            .with_file_name("openvr")
            .join("openvrpaths.vrpath")
    }

    /// Directory containing the bundled native OpenXR runtime and manifest.
    pub fn openxr_dir(&self) -> PathBuf {
        self.current().join("openxr")
    }

    /// Native OpenXR runtime shared library (`libsnailxr_openxr.so`).
    pub fn openxr_lib(&self) -> PathBuf {
        self.openxr_dir().join("libsnailxr_openxr.so")
    }

    /// Per-user OpenXR runtime manifest pointing at [`Paths::openxr_lib`].
    pub fn openxr_manifest(&self) -> PathBuf {
        self.openxr_dir().join("snailxr_openxr.json")
    }

    /// User-level active OpenXR runtime manifest (`~/.config/openxr/1/active_runtime.json`).
    pub fn openxr_active_runtime(&self) -> PathBuf {
        self.config_home().join("openxr/1/active_runtime.json")
    }

    /// Installed optional Roblox VR companion bridge (`~/.local/share/snailxr/roblox-vr`).
    pub fn roblox_vr_dir(&self) -> PathBuf {
        self.data.join("roblox-vr")
    }

    /// Private isolated state of the installed Roblox VR companion bridge
    /// (`~/.local/state/snailxr/roblox-vr`).
    pub fn roblox_vr_state_dir(&self) -> PathBuf {
        self.state
            .parent()
            .map_or_else(|| self.state.join("roblox-vr"), |p| p.join("roblox-vr"))
    }

    /// What `uninstall.sh` reads to know what was installed.
    pub fn install_state(&self) -> PathBuf {
        self.data.join("state")
    }

    /// `snail-capture` of the active payload (not the privileged copy).
    pub fn payload_capture_bin(&self) -> PathBuf {
        self.current().join("bin/snail-capture")
    }

    /// The root-owned helper with `cap_sys_admin`: the one `serve` must use.
    pub fn capture_helper(&self) -> PathBuf {
        self.capture_prefix.join("snail-capture")
    }

    /// Where the helper is prepared for the administrator script to copy.
    pub fn staging(&self) -> PathBuf {
        self.data.join("staging")
    }

    /// The staged helper.
    pub fn staged_capture(&self) -> PathBuf {
        self.staging().join("snail-capture")
    }

    /// The administrator script written for the user to run.
    pub fn staged_script(&self) -> PathBuf {
        self.staging().join("snailxr-admin.sh")
    }

    /// `~/.config` (follows `XDG_CONFIG_HOME`): the parent of [`Paths::config`].
    pub fn config_home(&self) -> PathBuf {
        self.config
            .parent()
            .map_or_else(|| self.config.clone(), Path::to_path_buf)
    }

    /// The user unit that starts the daemon at login (systemd method).
    pub fn autostart_unit(&self) -> PathBuf {
        self.config_home().join("systemd/user/snailxr-hub.service")
    }

    /// The XDG autostart entry that starts the daemon at login (desktop method).
    pub fn autostart_desktop(&self) -> PathBuf {
        self.config_home().join("autostart/snailxr-hub.desktop")
    }

    /// Settings of this app.
    pub fn hub_conf(&self) -> PathBuf {
        self.config.join("hub.conf")
    }

    /// Where the helper listens: `$XDG_RUNTIME_DIR/snailxr/capture.sock`, else the admin dir.
    pub fn capture_socket(&self) -> PathBuf {
        self.hub_dir().join("capture.sock")
    }

    /// Private directory (`0700`) of administrative sockets (`control.sock`, `hub.sock`,
    /// `capture.sock`, `server-events.sock`): `$XDG_RUNTIME_DIR/snailxr`, else
    /// `$XDG_STATE_HOME/snailxr/admin` (never `~/.local/share/snailxr/run` which is exposed to
    /// Steam `pressure-vessel` containers).
    pub fn hub_dir(&self) -> PathBuf {
        match &self.runtime_dir {
            Some(dir) => dir.join("snailxr"),
            None => self
                .state
                .parent()
                .map_or_else(|| self.state.join("admin"), |p| p.join("admin")),
        }
    }

    /// The daemon's socket: the window and the CLI talk to the supervisor here.
    pub fn hub_socket(&self) -> PathBuf {
        self.hub_dir().join("hub.sock")
    }

    /// Where the daemon asks the server to publish its events (`--events-socket`).
    pub fn server_events_socket(&self) -> PathBuf {
        self.hub_dir().join("server-events.sock")
    }

    /// Control socket of a running server (kept out of the Proton-shared game IPC dir).
    pub fn control_socket(&self) -> PathBuf {
        self.hub_dir().join("control.sock")
    }

    /// `/dev/uinput`.
    pub fn uinput(&self) -> PathBuf {
        self.dev.join("uinput")
    }

    /// Directory of the render nodes.
    pub fn dri(&self) -> PathBuf {
        self.dev.join("dri")
    }

    /// udev rule that lets the session user create virtual input devices.
    pub fn uinput_rule(&self) -> PathBuf {
        self.sysconf.join("udev/rules.d/60-snailxr-uinput.rules")
    }

    /// Makes the `uinput` module load at boot.
    pub fn uinput_modules(&self) -> PathBuf {
        self.sysconf.join("modules-load.d/snailxr-uinput.conf")
    }

    /// `ufw.conf`, readable without root.
    pub fn ufw_conf(&self) -> PathBuf {
        self.sysconf.join("ufw/ufw.conf")
    }

    /// Rules of ufw, usually readable only by root.
    pub fn ufw_rules(&self) -> PathBuf {
        self.sysconf.join("ufw/user.rules")
    }

    /// sysctl.d file that reserves Standable FBE's fixed loopback ports.
    pub fn standable_ports_conf(&self) -> PathBuf {
        self.sysconf.join("sysctl.d/99-snailxr-standable.conf")
    }

    /// Candidate locations of Standable FBE's Linux OpenVR driver.
    pub fn standable_driver_paths(&self) -> Vec<PathBuf> {
        const REL: &str =
            "steamapps/common/Standable Full Body Estimation/bin/linux64/driver_standable.so";
        let home = self.home();
        let data_home = self
            .data
            .parent()
            .map_or_else(|| home.join(".local/share"), Path::to_path_buf);
        vec![
            data_home.join("Steam").join(REL),
            home.join(".steam/steam").join(REL),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam")
                .join(REL),
        ]
    }
}

/// `path` as a shell-safe single-quoted word.
pub fn sh_quote(path: &Path) -> String {
    let text = path.to_string_lossy();
    format!("'{}'", text.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let pairs: Vec<_> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |key| pairs.iter().find(|(k, _)| k == key).map(|(_, v)| v.clone())
    }

    #[test]
    fn defaults_follow_the_home_directory() {
        let paths = Paths::from_lookup(env(&[("HOME", "/home/ana")])).unwrap();
        assert_eq!(paths.data, Path::new("/home/ana/.local/share/snailxr"));
        assert_eq!(paths.config, Path::new("/home/ana/.config/snailxr"));
        assert_eq!(paths.state, Path::new("/home/ana/.local/state/snailxr/hub"));
        assert_eq!(
            paths.capture_socket(),
            Path::new("/home/ana/.local/state/snailxr/admin/capture.sock")
        );
        assert_eq!(
            paths.control_socket(),
            Path::new("/home/ana/.local/state/snailxr/admin/control.sock")
        );
        assert_eq!(
            paths.capture_helper(),
            Path::new("/usr/local/libexec/snailxr/snail-capture")
        );
    }

    #[test]
    fn xdg_overrides_move_data_but_not_the_ipc_directory() {
        let paths = Paths::from_lookup(env(&[
            ("HOME", "/home/ana"),
            ("XDG_DATA_HOME", "/data/"),
            ("XDG_RUNTIME_DIR", "/run/user/1000"),
        ]))
        .unwrap();
        assert_eq!(paths.data, Path::new("/data/snailxr"));
        assert_eq!(
            paths.ipc_dir,
            Path::new("/home/ana/.local/share/snailxr/run")
        );
        assert_eq!(
            paths.capture_socket(),
            Path::new("/run/user/1000/snailxr/capture.sock")
        );
    }

    #[test]
    fn relative_values_are_ignored_and_a_relative_home_is_an_error() {
        let paths =
            Paths::from_lookup(env(&[("HOME", "/h"), ("XDG_DATA_HOME", "relative")])).unwrap();
        assert_eq!(paths.data, Path::new("/h/.local/share/snailxr"));
        assert!(Paths::from_lookup(env(&[("HOME", "h")])).is_err());
        assert!(Paths::from_lookup(env(&[])).is_err());
    }

    #[test]
    fn autostart_files_follow_the_config_home() {
        let paths = Paths::from_lookup(env(&[("HOME", "/home/ana")])).unwrap();
        assert_eq!(
            paths.autostart_unit(),
            Path::new("/home/ana/.config/systemd/user/snailxr-hub.service")
        );
        assert_eq!(
            paths.autostart_desktop(),
            Path::new("/home/ana/.config/autostart/snailxr-hub.desktop")
        );
        let moved =
            Paths::from_lookup(env(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "/cfg/")])).unwrap();
        assert_eq!(
            moved.autostart_desktop(),
            Path::new("/cfg/autostart/snailxr-hub.desktop")
        );
    }

    #[test]
    fn openxr_paths_follow_data_and_config_homes() {
        let paths = Paths::from_lookup(env(&[
            ("HOME", "/home/ana"),
            ("XDG_DATA_HOME", "/data"),
            ("XDG_CONFIG_HOME", "/cfg"),
        ]))
        .unwrap();
        assert_eq!(
            paths.openxr_lib(),
            Path::new("/data/snailxr/current/openxr/libsnailxr_openxr.so")
        );
        assert_eq!(
            paths.openxr_manifest(),
            Path::new("/data/snailxr/current/openxr/snailxr_openxr.json")
        );
        assert_eq!(
            paths.openxr_active_runtime(),
            Path::new("/cfg/openxr/1/active_runtime.json")
        );
        assert_eq!(paths.roblox_vr_dir(), Path::new("/data/snailxr/roblox-vr"));
        assert_eq!(
            paths.roblox_vr_state_dir(),
            Path::new("/home/ana/.local/state/snailxr/roblox-vr")
        );
    }

    #[test]
    fn quoting_survives_spaces_and_quotes() {
        assert_eq!(sh_quote(Path::new("/a b/c")), "'/a b/c'");
        assert_eq!(sh_quote(Path::new("/it's")), "'/it'\\''s'");
    }
}
