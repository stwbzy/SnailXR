//! Start SnailXR Server when the user logs in, on as many desktops as possible.
//!
//! "When the PC turns on" really means "when the session starts": the desktop capture, the
//! audio and the games all need the user's session, and starting earlier (`loginctl
//! enable-linger`) needs an administrator for nothing.
//!
//! What starts is the **daemon** (`snailxr-hub --daemon --idle-exit 0`), not a window: it
//! supervises `snail-capture` and `snail-server`, and the window attaches to it later. Three
//! methods, chosen from what this session can really do ([`choose`]):
//!
//! * [`Method::Xdg`]: a `.desktop` in `~/.config/autostart/`. KDE, GNOME, Xfce, Cinnamon, MATE,
//!   LXQt and friends run it themselves, with the full session environment.
//! * [`Method::Systemd`]: a user unit wanted by `graphical-session.target` when the session brings
//!   it up. It starts after the compositor and audio stack are ready — never before the display
//!   manager even when `loginctl enable-linger` is enabled.
//! * [`Method::Manual`]: neither works (no desktop autostart, and no active
//!   `graphical-session.target` in systemd). The app shows the exact line for the user's
//!   compositor; it never edits somebody else's config.
//!
//! Files are written for real (tests use a temporary `$HOME`); commands go through [`System`].
//! Both files carry the installer marker so `uninstall.sh` and this module only ever remove what
//! SnailXR wrote.

use std::path::{Path, PathBuf};

use crate::paths::{sh_quote, Paths};
use crate::store::write_atomic;
use crate::system::System;

/// The user unit written by the systemd method.
pub const UNIT: &str = "snailxr-hub.service";
/// Unit of the tarball install that starts a second server at login. (`snailxr-capture.service`
/// is wanted by `snailxr.service`, never by `graphical-session.target` or `default.target` on its
/// own.)
pub const LEGACY_UNIT: &str = "snailxr.service";
/// First words of the line `uninstall.sh` looks for before removing a file.
pub const MARKER: &str = "Installed by SnailXR";
const DAEMON_ARGS: &str = "--daemon --idle-exit 0";

/// How the daemon gets started at login.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `~/.config/autostart/snailxr-hub.desktop`.
    Xdg,
    /// `~/.config/systemd/user/snailxr-hub.service`.
    Systemd,
    /// Nothing the app can set up: show the line to add.
    Manual,
}

/// Window managers that start nothing by themselves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compositor {
    /// Hyprland.
    Hyprland,
    /// Sway.
    Sway,
    /// i3.
    I3,
    /// niri.
    Niri,
}

/// What the session says about itself, read once.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Env {
    desktops: Vec<String>,
    hyprland: bool,
    sway: bool,
    i3: bool,
    niri: bool,
}

/// Desktops whose session manager runs `~/.config/autostart` on its own.
const NATIVE_AUTOSTART: [&str; 14] = [
    "kde",
    "plasma",
    "gnome",
    "x-cinnamon",
    "cinnamon",
    "xfce",
    "mate",
    "lxqt",
    "lxde",
    "budgie",
    "cosmic",
    "deepin",
    "pantheon",
    "ukui",
];

impl Env {
    /// From any key lookup (tests pass a map).
    pub fn from_lookup(get: impl Fn(&str) -> Option<String>) -> Self {
        let set = |key: &str| get(key).is_some_and(|v| !v.is_empty());
        let parse_desktops = |raw: &str| -> Vec<String> {
            raw.split(':')
                .map(|d| d.trim().to_ascii_lowercase())
                .filter(|d| !d.is_empty())
                .collect()
        };
        let mut desktops = get("XDG_CURRENT_DESKTOP")
            .map(|v| parse_desktops(&v))
            .unwrap_or_default();
        if desktops.is_empty() {
            if let Some(session) = get("XDG_SESSION_DESKTOP") {
                desktops = parse_desktops(&session);
            }
        }
        Self {
            desktops,
            hyprland: set("HYPRLAND_INSTANCE_SIGNATURE"),
            sway: set("SWAYSOCK"),
            i3: set("I3SOCK"),
            niri: set("NIRI_SOCKET"),
        }
    }

    /// From the process environment.
    pub fn from_process() -> Self {
        Self::from_lookup(|key| std::env::var(key).ok())
    }

    fn is(&self, name: &str) -> bool {
        self.desktops.iter().any(|d| d == name)
    }

    /// The desktop runs `~/.config/autostart` itself.
    pub fn has_native_autostart(&self) -> bool {
        self.desktops
            .iter()
            .any(|d| NATIVE_AUTOSTART.contains(&d.as_str()))
    }

    /// The window manager, when it is one that needs a line in its own configuration.
    pub fn compositor(&self) -> Option<Compositor> {
        if self.is("hyprland") || self.hyprland {
            Some(Compositor::Hyprland)
        } else if self.is("sway") || self.sway {
            Some(Compositor::Sway)
        } else if self.is("niri") || self.niri {
            Some(Compositor::Niri)
        } else if self.is("i3") || self.i3 {
            Some(Compositor::I3)
        } else {
            None
        }
    }
}

/// Is there a systemd user manager to talk to? `degraded` still is one (a failed unit of the
/// user must not turn this off).
pub fn systemd_available(system: &dyn System) -> bool {
    system
        .run("systemctl", &["--user", "is-system-running"])
        .is_some_and(|out| {
            matches!(
                out.stdout.trim(),
                "running" | "degraded" | "starting" | "initializing"
            )
        })
}

/// Does this session bring up `graphical-session.target`?
///
/// A unit wanted by `graphical-session.target` never runs on bare window managers that do not
/// activate it (for example Sway or i3 started without UWSM); those sessions fall back to
/// [`Method::Manual`] instead of silently installing a unit that never starts. Targeting
/// `default.target` is avoided because with `loginctl enable-linger` it starts before the display
/// manager.
pub fn graphical_session_active(system: &dyn System) -> bool {
    system
        .run(
            "systemctl",
            &["--user", "is-active", "graphical-session.target"],
        )
        .is_some_and(|out| matches!(out.stdout.trim(), "active" | "activating"))
}

/// The method for this session. The desktop's own autostart wins where it exists (full session
/// environment: monitors are detected with `kscreen-doctor`/`xrandr`, which a unit started before
/// the desktop imported its variables may not find); the user unit covers compositors whose
/// session brings up `graphical-session.target`.
pub fn choose(env: &Env, systemd: bool, graphical_session: bool) -> Method {
    if env.has_native_autostart() {
        Method::Xdg
    } else if systemd && graphical_session {
        Method::Systemd
    } else {
        Method::Manual
    }
}

/// A line to paste into a compositor's configuration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManualLine {
    /// Which file it goes into (`None` when the session is unknown).
    pub file: Option<String>,
    /// The text of the line.
    pub line: String,
}

fn quote_double(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            _ => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// The lines for `compositor` (`None` = unknown: the bare command).
pub fn manual_lines(compositor: Option<Compositor>, hub: &Path) -> Vec<ManualLine> {
    let command = format!("{} {DAEMON_ARGS}", sh_quote(hub));
    let line = |file: Option<&str>, line: String| ManualLine {
        file: file.map(str::to_owned),
        line,
    };
    match compositor {
        Some(Compositor::Hyprland) => vec![
            line(
                Some("~/.config/hypr/hyprland.conf"),
                format!("exec-once = {command}"),
            ),
            line(
                Some("~/.config/hypr/hyprland.lua"),
                format!("hl.exec_cmd({})", quote_double(&command)),
            ),
        ],
        Some(Compositor::Sway) => vec![line(
            Some("~/.config/sway/config"),
            format!("exec {command}"),
        )],
        Some(Compositor::I3) => vec![line(
            Some("~/.config/i3/config"),
            format!("exec --no-startup-id {command}"),
        )],
        Some(Compositor::Niri) => {
            let words: Vec<String> = std::iter::once(hub.to_string_lossy().into_owned())
                .chain(DAEMON_ARGS.split(' ').map(str::to_owned))
                .map(|w| quote_double(&w))
                .collect();
            vec![line(
                Some("~/.config/niri/config.kdl"),
                format!("spawn-at-startup {}", words.join(" ")),
            )]
        }
        None => vec![line(None, command)],
    }
}

/// The installed daemon is quoted inside a unit and a `.desktop`; characters that would need a
/// second level of escaping are refused instead of guessed.
pub(crate) fn check_path(hub: &Path) -> Result<String, String> {
    let text = hub
        .to_str()
        .ok_or("the installed app path is not valid UTF-8")?;
    if text.chars().any(|c| c.is_control() || "\"\\`$".contains(c)) {
        return Err(format!(
            "the installed app path has characters that cannot be quoted safely: {text}"
        ));
    }
    Ok(text.replace('%', "%%"))
}

fn render_unit(hub: &Path) -> Result<String, String> {
    let hub = check_path(hub)?;
    Ok(format!(
        "# {MARKER}. Rewritten by the app: do not edit.\n\
         [Unit]\n\
         Description=SnailXR Server: desktop capture helper and streaming server\n\
         Documentation=https://github.com/stwbzy/SnailXR\n\
         After=graphical-session.target pipewire-pulse.socket pipewire-pulse.service wireplumber.service pulseaudio.socket pulseaudio.service\n\
         PartOf=graphical-session.target\n\
         StartLimitIntervalSec=60\n\
         StartLimitBurst=3\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart=\"{hub}\" {DAEMON_ARGS}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         # SIGTERM stops the server in order and restores the audio defaults.\n\
         TimeoutStopSec=20\n\
         \n\
         [Install]\n\
         WantedBy=graphical-session.target\n"
    ))
}

fn render_desktop(hub: &Path) -> Result<String, String> {
    let hub = check_path(hub)?;
    Ok(format!(
        "[Desktop Entry]\n\
         # {MARKER}. Rewritten by the app: do not edit.\n\
         Type=Application\n\
         Name=SnailXR Server (background)\n\
         Comment=Starts the SnailXR streaming server when you log in\n\
         Exec=\"{hub}\" {DAEMON_ARGS}\n\
         Icon=io.github.stwbzy.snailxr.server\n\
         Terminal=false\n\
         X-GNOME-Autostart-enabled=true\n"
    ))
}

/// What the app can say about autostart right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    /// What this session supports.
    pub method: Method,
    /// The installed daemon exists; without it there is nothing to start.
    pub installed: bool,
    /// The daemon starts at login (by either method).
    pub enabled: bool,
    /// Enabled, but the file differs from what this version would write (moved app, old text,
    /// or the other method).
    pub stale: bool,
    /// Units of the tarball install that are enabled and would start a second server.
    pub conflicts: Vec<String>,
    /// A file in our place was not written by SnailXR: it is never replaced.
    pub foreign: bool,
    /// The daemon the entries point to.
    pub hub: PathBuf,
    /// For [`Method::Manual`]: what to add and where.
    pub manual: Vec<ManualLine>,
}

fn read(path: &Path) -> Option<String> {
    std::fs::read_to_string(path).ok()
}

fn ours(text: &Option<String>) -> bool {
    text.as_deref().is_some_and(|t| t.contains(MARKER))
}

fn unit_enabled(system: &dyn System, unit: &str) -> bool {
    system
        .run("systemctl", &["--user", "is-enabled", unit])
        .is_some_and(|out| matches!(out.stdout.trim(), "enabled" | "enabled-runtime"))
}

fn desktop_disabled(text: &str) -> bool {
    text.lines().any(|line| {
        let trimmed = line.trim();
        if trimmed.starts_with('#') || trimmed.starts_with('[') {
            return false;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            return false;
        };
        let (key, value) = (key.trim(), value.trim());
        (key.eq_ignore_ascii_case("Hidden") && value.eq_ignore_ascii_case("true"))
            || (key.eq_ignore_ascii_case("X-GNOME-Autostart-enabled")
                && value.eq_ignore_ascii_case("false"))
    })
}

fn legacy_default_wants_link(paths: &Paths) -> PathBuf {
    paths
        .config_home()
        .join("systemd/user/default.target.wants")
        .join(UNIT)
}

/// Reads the machine; changes nothing.
pub fn status(system: &dyn System, paths: &Paths, env: &Env) -> Status {
    let systemd = systemd_available(system);
    let graphical = systemd && graphical_session_active(system);
    let method = choose(env, systemd, graphical);
    let hub = paths.hub_bin();
    let unit_path = paths.autostart_unit();
    let desktop_path = paths.autostart_desktop();
    let unit_exists = unit_path.symlink_metadata().is_ok();
    let desktop_exists = desktop_path.symlink_metadata().is_ok();
    let unit_text = read(&unit_path);
    let desktop_text = read(&desktop_path);
    let unit_ours = ours(&unit_text);
    let desktop_ours = ours(&desktop_text);
    let unit_on = unit_ours && systemd && unit_enabled(system, UNIT);
    let desktop_on = desktop_ours && !desktop_text.as_deref().is_some_and(desktop_disabled);
    let enabled = match method {
        Method::Manual => false,
        Method::Systemd | Method::Xdg => unit_on || desktop_on,
    };
    let expected = match method {
        Method::Systemd => render_unit(&hub).ok(),
        Method::Xdg => render_desktop(&hub).ok(),
        Method::Manual => None,
    };
    let current = match method {
        Method::Systemd => &unit_text,
        _ => &desktop_text,
    };
    let other_present = match method {
        Method::Systemd => desktop_ours,
        Method::Xdg => unit_ours,
        Method::Manual => unit_ours || desktop_ours,
    };
    // Older releases linked the unit into `default.target.wants/`; mark stale
    // even if the unit file was already updated so `enable()` runs `reenable`.
    let stale_default_wants =
        method == Method::Systemd && legacy_default_wants_link(paths).symlink_metadata().is_ok();
    let stale = enabled
        && (other_present || stale_default_wants || expected.as_deref() != current.as_deref());
    let foreign = match method {
        Method::Systemd => unit_exists && !unit_ours,
        Method::Xdg => desktop_exists && !desktop_ours,
        Method::Manual => false,
    };
    let conflicts = if systemd && unit_enabled(system, LEGACY_UNIT) {
        vec![LEGACY_UNIT.to_owned()]
    } else {
        Vec::new()
    };
    Status {
        method,
        installed: hub.is_file(),
        enabled,
        stale,
        conflicts,
        foreign,
        manual: if method == Method::Manual {
            manual_lines(env.compositor(), &hub)
        } else {
            Vec::new()
        },
        hub,
    }
}

fn remove_ours(path: &Path) -> Result<(), String> {
    if !ours(&read(path)) {
        return Ok(());
    }
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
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

/// Sets it up with the method this session supports, replacing what an older version or the
/// other method wrote. Never starts anything now (the daemon may already be running, and a
/// second one is refused); it starts at the next login.
pub fn enable(system: &dyn System, paths: &Paths, env: &Env) -> Result<Status, String> {
    let before = status(system, paths, env);
    if !before.installed {
        return Err(format!(
            "SnailXR Server is not installed for this user yet ({} is missing): finish the setup first",
            before.hub.display()
        ));
    }
    if before.foreign {
        return Err("a file of another program is in the way; remove it by hand first".to_owned());
    }
    match before.method {
        Method::Manual => {
            return Err(
                "this session has no autostart the app can set up: add the line shown to its configuration"
                    .to_owned(),
            )
        }
        Method::Systemd => {
            let unit = paths.autostart_unit();
            write_atomic(&unit, render_unit(&before.hub)?.as_bytes(), 0o644)
                .map_err(|e| format!("{}: {e}", unit.display()))?;
            systemctl(system, &["daemon-reload"])?;
            // `reenable` removes stale symlinks from older `[Install]` targets
            // (such as `default.target.wants/`) and recreates only the current
            // `graphical-session.target.wants/` link.
            systemctl(system, &["reenable", UNIT])?;
            remove_ours(&paths.autostart_desktop())?;
        }
        Method::Xdg => {
            let entry = paths.autostart_desktop();
            write_atomic(&entry, render_desktop(&before.hub)?.as_bytes(), 0o644)
                .map_err(|e| format!("{}: {e}", entry.display()))?;
            drop_unit(system, paths)?;
        }
    }
    Ok(status(system, paths, env))
}

/// Removes the unit this module wrote (disabling it first).
fn drop_unit(system: &dyn System, paths: &Paths) -> Result<(), String> {
    let unit = paths.autostart_unit();
    if !ours(&read(&unit)) {
        return Ok(());
    }
    if systemd_available(system)
        && (unit_enabled(system, UNIT)
            || legacy_default_wants_link(paths).symlink_metadata().is_ok())
    {
        systemctl(system, &["disable", UNIT])?;
    }
    match std::fs::remove_file(&unit) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(format!("{}: {e}", unit.display())),
    }
    if systemd_available(system) {
        let _ = systemctl(system, &["daemon-reload"]);
    }
    Ok(())
}

/// Removes whatever this module wrote, by either method. A running daemon is left alone: the
/// switch controls the next login, not the session in progress.
pub fn disable(system: &dyn System, paths: &Paths, env: &Env) -> Result<Status, String> {
    drop_unit(system, paths)?;
    remove_ours(&paths.autostart_desktop())?;
    Ok(status(system, paths, env))
}

/// Disables the tarball install's units so only one server starts at login. Their running
/// processes are not touched.
pub fn resolve_conflicts(system: &dyn System, paths: &Paths, env: &Env) -> Result<Status, String> {
    let before = status(system, paths, env);
    for unit in &before.conflicts {
        systemctl(system, &["disable", unit])?;
    }
    Ok(status(system, paths, env))
}

/// The lines `autostart status` prints (the window shows the same facts).
pub fn describe(status: &Status) -> String {
    let method = match status.method {
        Method::Xdg => "desktop autostart (~/.config/autostart)",
        Method::Systemd => "systemd user unit (snailxr-hub.service)",
        Method::Manual => "manual (nothing the app can set up here)",
    };
    let mut out = format!("method: {method}\n");
    out += &format!(
        "enabled: {}{}\n",
        if status.enabled { "yes" } else { "no" },
        if status.stale {
            " (needs a rewrite)"
        } else {
            ""
        }
    );
    if !status.installed {
        out += &format!("not installed: {} is missing\n", status.hub.display());
    }
    if status.foreign {
        out += "a file of another program is in the way\n";
    }
    for unit in &status.conflicts {
        out += &format!("conflict: {unit} is enabled and would start a second server\n");
    }
    for line in &status.manual {
        let place = line
            .file
            .as_deref()
            .unwrap_or("your session's startup script");
        out += &format!("add to {place}:\n  {}\n", line.line);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    fn temp_paths(tag: &str) -> (Paths, PathBuf) {
        let root = std::env::temp_dir().join(format!("hub-auto-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root).unwrap();
        let home = root.to_string_lossy().into_owned();
        let paths = Paths::from_lookup(|k| (k == "HOME").then(|| home.clone())).unwrap();
        (paths, root)
    }

    fn install(paths: &Paths) {
        let hub = paths.hub_bin();
        std::fs::create_dir_all(hub.parent().unwrap()).unwrap();
        std::fs::write(hub, "#!/bin/sh\n").unwrap();
    }

    fn env(desktop: &str) -> Env {
        let desktop = desktop.to_owned();
        Env::from_lookup(move |k| (k == "XDG_CURRENT_DESKTOP").then(|| desktop.clone()))
    }

    fn with_systemd() -> FakeSystem {
        FakeSystem::new().command("systemctl --user is-system-running", false, "degraded\n")
    }

    fn with_graphical_systemd() -> FakeSystem {
        with_systemd().command(
            "systemctl --user is-active graphical-session.target",
            true,
            "active\n",
        )
    }

    #[test]
    fn the_method_follows_what_the_session_can_do() {
        assert_eq!(choose(&env("KDE"), true, true), Method::Xdg);
        assert_eq!(choose(&env("KDE"), true, false), Method::Xdg);
        assert_eq!(choose(&env("KDE"), false, false), Method::Xdg);
        assert_eq!(choose(&env("GNOME"), true, true), Method::Xdg);
        assert_eq!(choose(&env("ubuntu:GNOME"), true, true), Method::Xdg);
        assert_eq!(choose(&env("X-Cinnamon"), true, true), Method::Xdg);
        let plasma_session =
            Env::from_lookup(|k| (k == "XDG_SESSION_DESKTOP").then(|| "plasma".into()));
        assert_eq!(choose(&plasma_session, true, true), Method::Xdg);
        assert_eq!(choose(&env("Hyprland"), true, true), Method::Systemd);
        assert_eq!(choose(&env("sway"), true, true), Method::Systemd);
        assert_eq!(choose(&Env::default(), true, true), Method::Systemd);
        // Bare window managers without graphical-session.target fall back to manual.
        assert_eq!(choose(&env("Hyprland"), true, false), Method::Manual);
        assert_eq!(choose(&env("sway"), true, false), Method::Manual);
        assert_eq!(choose(&Env::default(), true, false), Method::Manual);
        assert_eq!(choose(&env("Hyprland"), false, false), Method::Manual);
        assert_eq!(choose(&Env::default(), false, false), Method::Manual);
    }

    #[test]
    fn the_compositor_is_read_from_the_name_or_its_variables() {
        assert_eq!(env("Hyprland").compositor(), Some(Compositor::Hyprland));
        assert_eq!(env("sway").compositor(), Some(Compositor::Sway));
        assert_eq!(env("i3").compositor(), Some(Compositor::I3));
        assert_eq!(env("KDE").compositor(), None);
        let by_variable = Env::from_lookup(|k| (k == "NIRI_SOCKET").then(|| "/run/niri".into()));
        assert_eq!(by_variable.compositor(), Some(Compositor::Niri));
        let i3_by_socket = Env::from_lookup(|k| (k == "I3SOCK").then(|| "/run/i3.sock".into()));
        assert_eq!(i3_by_socket.compositor(), Some(Compositor::I3));
        let empty = Env::from_lookup(|k| (k == "SWAYSOCK").then(String::new));
        assert_eq!(empty.compositor(), None);
    }

    #[test]
    fn systemd_counts_when_degraded_but_not_when_absent_or_offline() {
        assert!(systemd_available(&with_systemd()));
        assert!(!systemd_available(&FakeSystem::new()));
        let offline =
            FakeSystem::new().command("systemctl --user is-system-running", false, "offline\n");
        assert!(!systemd_available(&offline));
    }

    #[test]
    fn graphical_session_counts_only_when_active_or_activating() {
        assert!(graphical_session_active(&with_graphical_systemd()));
        let activating = FakeSystem::new().command(
            "systemctl --user is-active graphical-session.target",
            false,
            "activating\n",
        );
        assert!(graphical_session_active(&activating));
        let inactive = FakeSystem::new().command(
            "systemctl --user is-active graphical-session.target",
            false,
            "inactive\n",
        );
        assert!(!graphical_session_active(&inactive));
        assert!(!graphical_session_active(&FakeSystem::new()));
    }

    #[test]
    fn rendered_files_point_to_the_daemon_and_carry_the_marker() {
        let hub = Path::new("/home/ana/.local/share/snailxr/current/bin/snailxr-hub");
        let unit = render_unit(hub).unwrap();
        assert!(unit.contains("ExecStart=\"/home/ana/.local/share/snailxr/current/bin/snailxr-hub\" --daemon --idle-exit 0\n"));
        assert!(
            unit.contains("After=graphical-session.target ")
                && unit.contains("wireplumber.service")
        );
        assert!(unit.contains("PartOf=graphical-session.target"));
        assert!(unit.contains("WantedBy=graphical-session.target") && unit.contains(MARKER));
        let desktop = render_desktop(hub).unwrap();
        assert!(desktop.starts_with("[Desktop Entry]\n") && desktop.contains(MARKER));
        assert!(desktop.contains("Exec=\"/home/ana/.local/share/snailxr/current/bin/snailxr-hub\" --daemon --idle-exit 0\n"));
    }

    #[test]
    fn spaces_and_percent_are_kept_but_unquotable_characters_are_refused() {
        let spaced = render_unit(Path::new("/home/a b/100%/hub")).unwrap();
        assert!(spaced.contains("\"/home/a b/100%%/hub\""));
        for bad in ["/h/\"x", "/h/$x", "/h/`x", "/h/a\\b", "/h/a\nb"] {
            assert!(render_unit(Path::new(bad)).is_err(), "{bad}");
            assert!(render_desktop(Path::new(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn nothing_is_set_up_before_the_app_is_installed() {
        let (paths, root) = temp_paths("noinstall");
        let error = enable(&with_systemd(), &paths, &env("Hyprland")).unwrap_err();
        assert!(error.contains("not installed"), "{error}");
        assert!(!paths.autostart_unit().exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enabling_on_hyprland_writes_the_unit_and_enables_it() {
        let (paths, root) = temp_paths("systemd");
        install(&paths);
        let system = with_graphical_systemd()
            .command("systemctl --user daemon-reload", true, "")
            .command("systemctl --user reenable snailxr-hub.service", true, "")
            .command(
                "systemctl --user is-enabled snailxr-hub.service",
                true,
                "enabled\n",
            );
        let status = enable(&system, &paths, &env("Hyprland")).unwrap();
        assert_eq!(status.method, Method::Systemd);
        assert!(status.enabled && !status.stale && status.installed);
        let text = std::fs::read_to_string(paths.autostart_unit()).unwrap();
        assert!(text.contains(&paths.hub_bin().display().to_string()));
        assert!(text.contains("WantedBy=graphical-session.target"));
        assert!(!paths.autostart_desktop().exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_default_target_symlink_marks_unit_stale_and_reenables() {
        let (paths, root) = temp_paths("legacy-default-wants");
        install(&paths);
        let unit = paths.autostart_unit();
        std::fs::create_dir_all(unit.parent().unwrap()).unwrap();
        std::fs::write(&unit, render_unit(&paths.hub_bin()).unwrap()).unwrap();
        let legacy_link = legacy_default_wants_link(&paths);
        std::fs::create_dir_all(legacy_link.parent().unwrap()).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink(&unit, &legacy_link).unwrap();

        let system = with_graphical_systemd()
            .command("systemctl --user daemon-reload", true, "")
            .command("systemctl --user reenable snailxr-hub.service", true, "")
            .command(
                "systemctl --user is-enabled snailxr-hub.service",
                true,
                "enabled\n",
            );
        let before = status(&system, &paths, &env("Hyprland"));
        assert!(before.enabled && before.stale);
        assert!(enable(&system, &paths, &env("Hyprland")).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn systemd_without_graphical_session_falls_back_to_manual() {
        let (paths, root) = temp_paths("no-graphical-session");
        install(&paths);
        let system = with_systemd().command(
            "systemctl --user is-active graphical-session.target",
            false,
            "inactive\n",
        );
        let current = status(&system, &paths, &env("sway"));
        assert_eq!(current.method, Method::Manual);
        assert!(!current.enabled);
        assert_eq!(current.manual.len(), 1);
        assert!(current.manual[0].line.starts_with("exec "));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_failing_systemctl_is_an_error_not_a_silent_success() {
        let (paths, root) = temp_paths("systemd-fails");
        install(&paths);
        let system = with_graphical_systemd().command("systemctl --user daemon-reload", true, "");
        let error = enable(&system, &paths, &env("Hyprland")).unwrap_err();
        assert!(error.contains("reenable"), "{error}");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enabling_on_kde_writes_the_desktop_entry_and_drops_our_old_unit() {
        let (paths, root) = temp_paths("xdg");
        install(&paths);
        std::fs::create_dir_all(paths.autostart_unit().parent().unwrap()).unwrap();
        std::fs::write(paths.autostart_unit(), format!("# {MARKER}\n[Unit]\n")).unwrap();
        let system = with_systemd()
            .command("systemctl --user disable snailxr-hub.service", true, "")
            .command("systemctl --user daemon-reload", true, "");
        let status = enable(&system, &paths, &env("KDE")).unwrap();
        assert_eq!(status.method, Method::Xdg);
        assert!(status.enabled && !status.stale);
        assert!(paths.autostart_desktop().exists() && !paths.autostart_unit().exists());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn enabling_is_repeatable_and_disabling_removes_both_methods() {
        let (paths, root) = temp_paths("toggle");
        install(&paths);
        let system = FakeSystem::new();
        let kde = env("XFCE");
        enable(&system, &paths, &kde).unwrap();
        assert!(enable(&system, &paths, &kde).unwrap().enabled);
        std::fs::create_dir_all(paths.autostart_unit().parent().unwrap()).unwrap();
        std::fs::write(paths.autostart_unit(), format!("# {MARKER}\n")).unwrap();
        let status = disable(&system, &paths, &kde).unwrap();
        assert!(!status.enabled);
        assert!(!paths.autostart_desktop().exists() && !paths.autostart_unit().exists());
        assert!(disable(&system, &paths, &kde).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_file_we_did_not_write_is_never_replaced_or_removed() {
        let (paths, root) = temp_paths("foreign");
        install(&paths);
        std::fs::create_dir_all(paths.autostart_desktop().parent().unwrap()).unwrap();
        std::fs::write(paths.autostart_desktop(), "[Desktop Entry]\nName=mine\n").unwrap();
        let system = FakeSystem::new();
        let kde = env("KDE");
        assert!(status(&system, &paths, &kde).foreign);
        assert!(enable(&system, &paths, &kde).is_err());
        disable(&system, &paths, &kde).unwrap();
        assert!(std::fs::read_to_string(paths.autostart_desktop())
            .unwrap()
            .contains("mine"));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_hidden_entry_counts_as_disabled_and_an_old_path_as_stale() {
        let (paths, root) = temp_paths("stale");
        install(&paths);
        let system = FakeSystem::new();
        let kde = env("KDE");
        enable(&system, &paths, &kde).unwrap();
        let entry = paths.autostart_desktop();
        let text = std::fs::read_to_string(&entry).unwrap();
        std::fs::write(
            &entry,
            text.replace(&paths.hub_bin().display().to_string(), "/old/hub"),
        )
        .unwrap();
        let moved = status(&system, &paths, &kde);
        assert!(moved.enabled && moved.stale);
        assert!(!enable(&system, &paths, &kde).unwrap().stale);
        std::fs::write(&entry, format!("{text}Hidden=true\n")).unwrap();
        assert!(!status(&system, &paths, &kde).enabled);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_session_with_nothing_to_hook_into_gets_the_line_for_its_compositor() {
        let (paths, root) = temp_paths("manual");
        install(&paths);
        let system = FakeSystem::new();
        let hypr = env("Hyprland");
        let status = status(&system, &paths, &hypr);
        assert_eq!(status.method, Method::Manual);
        assert_eq!(status.manual.len(), 2);
        assert_eq!(
            status.manual[0].file.as_deref(),
            Some("~/.config/hypr/hyprland.conf")
        );
        assert!(status.manual[0].line.starts_with("exec-once = "));
        assert!(status.manual[0].line.contains("--daemon --idle-exit 0"));
        assert_eq!(
            status.manual[1].file.as_deref(),
            Some("~/.config/hypr/hyprland.lua")
        );
        assert!(status.manual[1].line.starts_with("hl.exec_cmd(\""));
        assert!(enable(&system, &paths, &hypr)
            .unwrap_err()
            .contains("line shown"));
        let sway = manual_lines(Some(Compositor::Sway), Path::new("/a b/hub"));
        assert_eq!(sway[0].line, "exec '/a b/hub' --daemon --idle-exit 0");
        let hypr_quoted = manual_lines(Some(Compositor::Hyprland), Path::new("/a'b/hub"));
        assert_eq!(
            hypr_quoted[1].line,
            "hl.exec_cmd(\"'/a'\\\\''b/hub' --daemon --idle-exit 0\")"
        );
        let niri = manual_lines(Some(Compositor::Niri), Path::new("/h/hub"));
        assert_eq!(
            niri[0].line,
            "spawn-at-startup \"/h/hub\" \"--daemon\" \"--idle-exit\" \"0\""
        );
        let niri_quoted = manual_lines(Some(Compositor::Niri), Path::new("/h/\"a\\b\""));
        assert_eq!(
            niri_quoted[0].line,
            "spawn-at-startup \"/h/\\\"a\\\\b\\\"\" \"--daemon\" \"--idle-exit\" \"0\""
        );
        let unknown = manual_lines(None, Path::new("/h/hub"));
        assert_eq!(unknown[0].file, None);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn gnome_disable_broken_symlink_manual_leftover_and_disable_errors() {
        let (paths, root) = temp_paths("edge-cases");
        install(&paths);
        let system = FakeSystem::new();
        let gnome = env("GNOME");
        enable(&system, &paths, &gnome).unwrap();
        let entry = paths.autostart_desktop();
        let enabled_text = std::fs::read_to_string(&entry).unwrap();
        std::fs::write(
            &entry,
            enabled_text.replace(
                "X-GNOME-Autostart-enabled=true",
                "X-GNOME-Autostart-enabled = false",
            ),
        )
        .unwrap();
        assert!(!status(&system, &paths, &gnome).enabled);
        std::fs::write(&entry, format!("{enabled_text}Hidden = TRUE\n")).unwrap();
        assert!(!status(&system, &paths, &gnome).enabled);

        // Leftover XDG file under a Manual session must not show enabled=true.
        std::fs::write(&entry, &enabled_text).unwrap();
        let manual_status = status(&system, &paths, &env("Hyprland"));
        assert_eq!(manual_status.method, Method::Manual);
        assert!(!manual_status.enabled);

        // Disable propagates systemctl disable failures instead of ignoring them.
        std::fs::create_dir_all(paths.autostart_unit().parent().unwrap()).unwrap();
        std::fs::write(paths.autostart_unit(), format!("# {MARKER}\n[Unit]\n")).unwrap();
        let fail_sys = with_systemd().command(
            "systemctl --user is-enabled snailxr-hub.service",
            true,
            "enabled\n",
        );
        assert!(disable(&fail_sys, &paths, &env("Hyprland")).is_err());

        // Broken symlink in place of autostart desktop counts as foreign.
        let _ = std::fs::remove_file(&entry);
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("/does/not/exist/target", &entry).unwrap();
            assert!(status(&system, &paths, &gnome).foreign);
            assert!(enable(&system, &paths, &gnome).is_err());
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn the_tarball_units_are_reported_and_disabled_without_being_stopped() {
        let (paths, root) = temp_paths("conflict");
        install(&paths);
        let capture_only = with_systemd()
            .command(
                "systemctl --user is-enabled snailxr.service",
                true,
                "disabled\n",
            )
            .command(
                "systemctl --user is-enabled snailxr-capture.service",
                true,
                "enabled\n",
            );
        assert!(status(&capture_only, &paths, &env("Hyprland"))
            .conflicts
            .is_empty());

        let system = with_systemd()
            .command(
                "systemctl --user is-enabled snailxr.service",
                true,
                "enabled\n",
            )
            .command(
                "systemctl --user is-enabled snailxr-capture.service",
                true,
                "disabled\n",
            )
            .command("systemctl --user disable snailxr.service", true, "");
        let hypr = env("Hyprland");
        let before = status(&system, &paths, &hypr);
        assert_eq!(before.conflicts, ["snailxr.service"]);
        assert!(describe(&before).contains("conflict: snailxr.service"));
        assert!(resolve_conflicts(&system, &paths, &hypr).is_ok());
        let silent = with_systemd().command(
            "systemctl --user is-enabled snailxr.service",
            true,
            "enabled\n",
        );
        assert!(resolve_conflicts(&silent, &paths, &hypr).is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
