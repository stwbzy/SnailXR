//! Read-only checks of this PC, the Rust twin of `tools/dist/snailxr-doctor`. Each check
//! says what is wrong and which piece of the wizard fixes it. Nothing here needs root.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::firewall::{self, PortState};
use crate::json::Value;
use crate::net::{lan_from_ip_route, Lan};
use crate::paths::Paths;
use crate::system::System;
use crate::{CONTROL_PORT, DISCOVERY_PORT, REALTIME_PORT};

/// How bad a finding is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Status {
    /// Fine.
    Ok,
    /// Information, nothing to do.
    Note,
    /// Works, but something may not.
    Warn,
    /// SnailXR will not work until it is fixed.
    Fail,
}

/// Standable FBE's fixed loopback TCP ports (driver 39741, window 39742).
pub const STANDABLE_PORTS: &str = "39741-39742";

/// Merges, sorts and deduplicates comma/whitespace-separated port or `A-B` range entries.
pub fn merge_port_ranges(existing: &str, extra: &str) -> String {
    let mut intervals: Vec<(u16, u16)> = Vec::new();
    for source in [existing, extra] {
        for raw in source.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
            let token = raw.trim();
            if token.is_empty() {
                continue;
            }
            let parsed = match token.split_once('-') {
                Some((a, b)) => a.parse::<u16>().ok().zip(b.parse::<u16>().ok()),
                None => token.parse::<u16>().ok().map(|p| (p, p)),
            };
            if let Some((a, b)) = parsed.filter(|&(a, b)| a >= 1 && a <= b) {
                intervals.push((a, b));
            }
        }
    }
    if intervals.is_empty() {
        return String::new();
    }
    intervals.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::with_capacity(intervals.len());
    for (a, b) in intervals {
        if let Some((_, last_b)) = merged.last_mut() {
            if u32::from(a) <= u32::from(*last_b) + 1 {
                *last_b = (*last_b).max(b);
                continue;
            }
        }
        merged.push((a, b));
    }
    merged
        .into_iter()
        .map(|(a, b)| {
            if a == b {
                a.to_string()
            } else {
                format!("{a}-{b}")
            }
        })
        .collect::<Vec<_>>()
        .join(",")
}

/// True when both Standable FBE fixed ports (`39741` and `39742`) are covered by `text`.
pub fn standable_ports_reserved(text: &str) -> bool {
    let mut has_39741 = false;
    let mut has_39742 = false;
    for raw in text.split(|c: char| c == ',' || c.is_ascii_whitespace()) {
        let token = raw.trim();
        let parsed = match token.split_once('-') {
            Some((a, b)) => a.parse::<u16>().ok().zip(b.parse::<u16>().ok()),
            None => token.parse::<u16>().ok().map(|p| (p, p)),
        };
        if let Some((a, b)) = parsed.filter(|&(a, b)| a <= b) {
            if (a..=b).contains(&39741) {
                has_39741 = true;
            }
            if (a..=b).contains(&39742) {
                has_39742 = true;
            }
        }
    }
    has_39741 && has_39742
}

/// The wizard piece that fixes a finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Piece {
    /// Install the runtime for this user.
    Runtime,
    /// Open the ports.
    Firewall,
    /// Install the capture helper.
    Capture,
    /// Let the session create virtual input devices.
    Uinput,
    /// Reserve Standable FBE's fixed loopback ports via sysctl.
    StandablePorts,
}

/// One finding.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Check {
    /// Stable identifier for the UI and tests.
    pub id: &'static str,
    /// Severity.
    pub status: Status,
    /// What was found.
    pub message: String,
    /// What to do, in words or as a command.
    pub fix: Option<String>,
    /// The wizard piece that does it for the user.
    pub piece: Option<Piece>,
}

/// All findings.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    /// In display order.
    pub checks: Vec<Check>,
    /// The detected local network, when there is one.
    pub lan: Option<Lan>,
}

impl Report {
    fn add(&mut self, id: &'static str, status: Status, message: impl Into<String>) -> &mut Check {
        self.checks.push(Check {
            id,
            status,
            message: message.into(),
            fix: None,
            piece: None,
        });
        self.checks.last_mut().expect("just pushed")
    }

    /// Worst status found.
    pub fn worst(&self) -> Status {
        self.checks
            .iter()
            .map(|c| c.status)
            .max()
            .unwrap_or(Status::Ok)
    }

    /// The finding with `id`.
    pub fn get(&self, id: &str) -> Option<&Check> {
        self.checks.iter().find(|c| c.id == id)
    }

    /// A SnailXR server is already listening (started by systemd, by hand, or by another hub).
    pub fn server_already_running(&self) -> bool {
        self.get("server_running")
            .is_some_and(|c| c.status == Status::Warn)
    }

    /// Plain text for a terminal or for "Copy report".
    pub fn to_text(&self) -> String {
        let mut out = String::new();
        for check in &self.checks {
            let tag = match check.status {
                Status::Ok => " ok ",
                Status::Note => "note",
                Status::Warn => "warn",
                Status::Fail => "FAIL",
            };
            let _ = writeln!(out, "[{tag}] {}", check.message);
            if let Some(fix) = &check.fix {
                let _ = writeln!(out, "       fix: {fix}");
            }
        }
        out
    }
}

/// The local network from `ip -4 route`.
pub fn detect_lan(system: &dyn System) -> Option<Lan> {
    system
        .run("ip", &["-4", "route"])
        .filter(|o| o.success)
        .and_then(|o| lan_from_ip_route(&o.stdout))
}

/// Something already listens on the control port: a second server would fail to bind.
pub fn server_listening(system: &dyn System) -> bool {
    system
        .run("ss", &["-H", "-ltn"])
        .is_some_and(|o| listening(&o.stdout, CONTROL_PORT))
}

fn listening(output: &str, port: u16) -> bool {
    let needle = format!(":{port}");
    output
        .lines()
        .any(|line| line.split_whitespace().any(|word| word.ends_with(&needle)))
}

fn check_runtime(report: &mut Report, system: &dyn System, paths: &Paths) {
    let server = paths.server_bin();
    if system.exists(&server) {
        let version = system.read(&paths.current().join("VERSION"));
        let version = version.as_deref().unwrap_or("(unknown)").trim();
        report.add(
            "runtime",
            Status::Ok,
            format!("version {version} installed"),
        );
        check_openvr(report, system, paths);
    } else {
        let check = report.add(
            "runtime",
            Status::Fail,
            format!(
                "SnailXR is not installed for this user ({} is missing)",
                server.display()
            ),
        );
        check.piece = Some(Piece::Runtime);
    }
}

/// Steam's games load the first runtime of the list.
fn check_openvr(report: &mut Report, system: &dyn System, paths: &Paths) {
    let first = system
        .read(&paths.openvr_paths())
        .and_then(|text| Value::parse(&text).ok())
        .and_then(|value| {
            let list = value.get("runtime")?.as_array()?;
            Some(list.first()?.as_str()?.trim_end_matches('/').to_owned())
        });
    if first.map(PathBuf::from) == Some(paths.openvr_runtime()) {
        report.add("openvr", Status::Ok, "Steam games use SnailXR");
    } else {
        let check = report.add(
            "openvr",
            Status::Warn,
            "Steam games use another VR program, not SnailXR",
        );
        check.piece = Some(Piece::Runtime);
    }
}

fn check_gpu(report: &mut Report, system: &dyn System, paths: &Paths) -> Option<String> {
    let dri = paths.dri();
    let nodes: Vec<String> = system
        .list(&dri)
        .into_iter()
        .filter(|n| n.starts_with("renderD"))
        .collect();
    let usable = nodes
        .iter()
        .find(|n| system.writable(&dri.join(n)))
        .cloned();
    match (&usable, nodes.is_empty()) {
        (Some(node), _) => {
            report.add(
                "gpu",
                Status::Ok,
                format!("render node {} is accessible", dri.join(node).display()),
            );
        }
        (None, true) => {
            report.add(
                "gpu",
                Status::Fail,
                format!("no render node in {}", dri.display()),
            );
        }
        (None, false) => {
            let check = report.add(
                "gpu",
                Status::Fail,
                "no render node is accessible by your user",
            );
            check.fix = Some("add your user to the 'render' group, then log out and in".into());
        }
    }
    usable.map(|node| dri.join(node).to_string_lossy().into_owned())
}

/// NVIDIA's driver with its encoder: the server uses it directly, and its VA-API only decodes.
fn has_nvenc(system: &dyn System) -> bool {
    system.exists(Path::new("/proc/driver/nvidia/version"))
        && system
            .run("ldconfig", &["-p"])
            .is_some_and(|out| out.stdout.contains("libnvidia-encode.so.1"))
}

fn check_encoder(report: &mut Report, system: &dyn System, node: Option<&str>) {
    let Some(node) = node else { return };
    if has_nvenc(system) {
        report.add(
            "encoder",
            Status::Ok,
            "NVENC can encode on this NVIDIA card",
        );
        return;
    }
    let Some(out) = system.run("vainfo", &["--display", "drm", "--device", node]) else {
        report
            .add(
                "encoder",
                Status::Warn,
                "cannot check VA-API encoding: vainfo is not installed",
            )
            .fix = Some("install libva-utils".into());
        return;
    };
    let encodes = |codec: &str| {
        out.stdout
            .lines()
            .any(|l| l.contains(codec) && l.contains("EncSlice"))
    };
    if !out.success {
        report.add(
            "encoder",
            Status::Fail,
            format!("vainfo cannot open {node}: no working VA-API driver"),
        );
    } else if encodes("HEVC") {
        let label = if encodes("AV1") {
            "VA-API can encode HEVC and AV1"
        } else {
            "VA-API can encode HEVC"
        };
        report.add("encoder", Status::Ok, label);
    } else if encodes("H264") {
        let label = if encodes("AV1") {
            "VA-API encodes H.264 and AV1 but not HEVC (the default codec)"
        } else {
            "VA-API encodes H.264 but not HEVC (the default codec)"
        };
        report.add("encoder", Status::Warn, label);
    } else {
        report.add(
            "encoder",
            Status::Fail,
            format!("VA-API has no H.264/HEVC encoder on {node}"),
        );
    }
}

fn check_libs_and_audio(report: &mut Report, system: &dyn System) {
    match system.run("ldconfig", &["-p"]) {
        Some(out) if out.stdout.contains("libvulkan.so.1") => {
            report.add("vulkan", Status::Ok, "libvulkan.so.1 found");
        }
        Some(_) => {
            report
                .add("vulkan", Status::Fail, "libvulkan.so.1 not found")
                .fix = Some(
                "install your distribution's Vulkan loader (vulkan-icd-loader / libvulkan1)".into(),
            );
        }
        None => {
            report.add(
                "vulkan",
                Status::Warn,
                "cannot check libvulkan: ldconfig is not available",
            );
        }
    }
    match system.run("pactl", &["info"]) {
        None => {
            report
                .add(
                    "audio",
                    Status::Fail,
                    "pactl not found: no audio or microphone",
                )
                .fix = Some("install pipewire-pulse or pulseaudio-utils".into());
        }
        Some(out) if out.success => {
            report.add("audio", Status::Ok, "the sound server answers");
        }
        Some(_) => {
            report.add(
                "audio",
                Status::Warn,
                "pactl cannot reach the sound server (PipeWire-Pulse or PulseAudio)",
            );
        }
    }
}

fn check_network(report: &mut Report, system: &dyn System, paths: &Paths) {
    report.lan = detect_lan(system);
    match &report.lan {
        Some(lan) => {
            let address = lan
                .address
                .as_deref()
                .map(|a| format!(", this PC is {a}"))
                .unwrap_or_default();
            let message = format!(
                "local network {} on {}{address}",
                lan.network, lan.interface
            );
            report.add("lan", Status::Note, message);
        }
        None => {
            report.add(
                "lan",
                Status::Warn,
                "no private local network found: connect to the same Wi-Fi/LAN as the headset",
            );
        }
    }
    let tcp = system.run("ss", &["-H", "-ltn"]).map(|o| o.stdout);
    let udp = system.run("ss", &["-H", "-lun"]).map(|o| o.stdout);
    if tcp.as_deref().is_some_and(|t| listening(t, CONTROL_PORT)) {
        report
            .add(
                "server_running",
                Status::Warn,
                format!("a server is already listening on TCP {CONTROL_PORT}"),
            )
            .fix = Some("stop it first (snailxr.service, another terminal, or another hub)".into());
    } else if let Some(udp) = udp.as_deref() {
        let busy: Vec<String> = [DISCOVERY_PORT, REALTIME_PORT]
            .into_iter()
            .filter(|p| listening(udp, *p))
            .map(|p| p.to_string())
            .collect();
        if busy.is_empty() {
            report.add(
                "server_running",
                Status::Note,
                format!("nothing is listening on TCP {CONTROL_PORT}"),
            );
        } else {
            report
                .add(
                    "ports",
                    Status::Warn,
                    format!(
                        "UDP port(s) {} already used by another program",
                        busy.join(", ")
                    ),
                )
                .fix = Some("find it with: ss -lunp".into());
        }
    }

    let firewalls = firewall::detect(system, paths);
    if firewalls.is_empty() {
        report.add(
            "firewall",
            Status::Note,
            "no active ufw or firewalld found (nftables/iptables rules are not checked)",
        );
    }
    for kind in firewalls {
        match firewall::status(kind, system, paths) {
            PortState::Open => {
                report.add(
                    "firewall",
                    Status::Ok,
                    format!("{} has rules for the three ports", kind.name()),
                );
            }
            PortState::Unknown => {
                let check = report.add(
                    "firewall",
                    Status::Warn,
                    format!("{} is active; its rules cannot be read without root, so the ports are unconfirmed", kind.name()),
                );
                check.piece = Some(Piece::Firewall);
            }
            PortState::Missing(ports) => {
                let list: Vec<String> = ports.iter().map(u16::to_string).collect();
                let check = report.add(
                    "firewall",
                    Status::Warn,
                    format!(
                        "{} is active and has no rule for port(s) {}",
                        kind.name(),
                        list.join(", ")
                    ),
                );
                check.piece = Some(Piece::Firewall);
            }
        }
    }
}

fn check_uinput(report: &mut Report, system: &dyn System, paths: &Paths) {
    let uinput = paths.uinput();
    if system.writable(&uinput) {
        report.add(
            "uinput",
            Status::Ok,
            format!("{} is writable", uinput.display()),
        );
        return;
    }
    let message = if system.exists(&uinput) {
        format!(
            "no write access to {}: you cannot control the PC from VR",
            uinput.display()
        )
    } else {
        format!(
            "{} does not exist: you cannot control the PC from VR",
            uinput.display()
        )
    };
    report.add("uinput", Status::Warn, message).piece = Some(Piece::Uinput);
}

fn check_capture(report: &mut Report, system: &dyn System, paths: &Paths) {
    let helper = paths.capture_helper();
    let Some(helper_text) = helper.to_str() else {
        return;
    };
    if !system.exists(&helper) {
        let check = report.add(
            "capture",
            Status::Warn,
            "the capture helper is not installed: the PC monitor will not appear in VR",
        );
        check.piece = Some(Piece::Capture);
        return;
    }
    match system.run("getcap", &[helper_text]) {
        Some(out) if out.stdout.contains("cap_sys_admin") => {
            report.add(
                "capture",
                Status::Ok,
                format!("{} has cap_sys_admin", helper.display()),
            );
            match system.run(helper_text, &["probe"]) {
                Some(probe)
                    if probe
                        .stdout
                        .lines()
                        .last()
                        .is_some_and(|l| l.contains("framebuffer access: yes")) =>
                {
                    report.add(
                        "capture_probe",
                        Status::Ok,
                        "the helper can read the monitor",
                    );
                }
                Some(probe) => {
                    let last = probe
                        .stdout
                        .lines()
                        .last()
                        .unwrap_or("no output")
                        .trim()
                        .to_owned();
                    report.add(
                        "capture_probe",
                        Status::Warn,
                        format!("the helper cannot read the monitor: {last}"),
                    );
                }
                None => {
                    report.add(
                        "capture_probe",
                        Status::Warn,
                        "the helper did not answer `probe`",
                    );
                }
            }
        }
        Some(_) => {
            let check = report.add(
                "capture",
                Status::Fail,
                format!("{} lacks cap_sys_admin", helper.display()),
            );
            check.piece = Some(Piece::Capture);
        }
        None => {
            report.add(
                "capture",
                Status::Warn,
                "getcap not found (libcap): cannot check the capability",
            );
        }
    }
    let (installed, release) = (
        system.digest(&helper),
        system.digest(&paths.payload_capture_bin()),
    );
    if let (Some(installed), Some(release)) = (installed, release) {
        if installed != release {
            let check = report.add(
                "capture_version",
                Status::Warn,
                "the installed helper differs from this release",
            );
            check.piece = Some(Piece::Capture);
        }
    }
    if system.exists(&paths.capture_socket()) {
        report.add(
            "capture_running",
            Status::Note,
            format!(
                "helper socket present: {}",
                paths.capture_socket().display()
            ),
        );
    } else {
        report.add(
            "capture_running",
            Status::Note,
            "the helper is not running yet",
        );
    }
}

fn check_standable(report: &mut Report, system: &dyn System, paths: &Paths) {
    if !paths
        .standable_driver_paths()
        .iter()
        .any(|p| system.exists(p))
    {
        return;
    }
    if system
        .read(&paths.reserved_ports)
        .as_deref()
        .is_some_and(standable_ports_reserved)
    {
        report.add(
            "standable_ports",
            Status::Ok,
            format!("TCP ports {STANDABLE_PORTS} are reserved for Standable FBE"),
        );
    } else {
        let check = report.add(
            "standable_ports",
            Status::Warn,
            format!(
                "TCP ports {STANDABLE_PORTS} are not reserved: another program may take Standable's port"
            ),
        );
        check.piece = Some(Piece::StandablePorts);
    }
}

fn check_service(report: &mut Report, system: &dyn System) {
    for unit in ["snailxr.service", "snailxr-capture.service"] {
        let active = system
            .run("systemctl", &["--user", "is-active", unit])
            .is_some_and(|o| o.stdout.trim() == "active");
        if active {
            report
                .add(
                    "service",
                    Status::Warn,
                    format!("{unit} is running and would conflict with this app"),
                )
                .fix = Some(format!("systemctl --user stop {unit}"));
        }
    }
}

/// Runs every check.
pub fn run(system: &dyn System, paths: &Paths) -> Report {
    let mut report = Report::default();
    check_runtime(&mut report, system, paths);
    let node = check_gpu(&mut report, system, paths);
    check_encoder(&mut report, system, node.as_deref());
    check_libs_and_audio(&mut report, system);
    check_network(&mut report, system, paths);
    check_standable(&mut report, system, paths);
    check_uinput(&mut report, system, paths);
    check_capture(&mut report, system, paths);
    check_service(&mut report, system);
    report
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    fn paths() -> Paths {
        Paths::from_lookup(|k| (k == "HOME").then(|| "/home/ana".to_owned())).unwrap()
    }

    const ROUTE: &str = "default via 192.168.1.1 dev eth0 src 192.168.1.20\n192.168.1.0/24 dev eth0 scope link src 192.168.1.20\n";
    const VAINFO: &str =
        "VAProfileHEVCMain : VAEntrypointEncSlice\nVAProfileH264Main : VAEntrypointEncSlice\n";

    /// A PC where everything is right.
    fn healthy() -> FakeSystem {
        FakeSystem::new()
            .file(
                "/home/ana/.config/openvr/openvrpaths.vrpath",
                "{\"runtime\":[\"/home/ana/.local/share/snailxr/current/openvr/\",\"/opt/SteamVR\"]}",
            )
            .file(
                "/home/ana/.local/share/snailxr/current/bin/snail-server",
                "bin",
            )
            .file(
                "/home/ana/.local/share/snailxr/current/bin/snail-capture",
                "helper",
            )
            .file("/usr/local/libexec/snailxr/snail-capture", "helper")
            .dir("/dev/dri", &["card0", "renderD128"])
            .writable_path("/dev/dri/renderD128")
            .writable_path("/dev/uinput")
            .command(
                "vainfo --display drm --device /dev/dri/renderD128",
                true,
                VAINFO,
            )
            .command(
                "ldconfig -p",
                true,
                "libvulkan.so.1 (libc6,x86-64) => /usr/lib/libvulkan.so.1\n",
            )
            .command("pactl info", true, "Server Name: PipeWire\n")
            .command("ip -4 route", true, ROUTE)
            .command(
                "ss -H -ltn",
                true,
                "LISTEN 0 4096 127.0.0.1:631 0.0.0.0:*\n",
            )
            .command("ss -H -lun", true, "UNCONN 0 0 0.0.0.0:5353 0.0.0.0:*\n")
            .command(
                "getcap /usr/local/libexec/snailxr/snail-capture",
                true,
                "/usr/local/libexec/snailxr/snail-capture cap_sys_admin=ep\n",
            )
            .command(
                "/usr/local/libexec/snailxr/snail-capture probe",
                true,
                "x\nframebuffer access: yes\n",
            )
    }

    #[test]
    fn a_healthy_pc_has_no_warnings_or_failures() {
        let report = run(&healthy(), &paths());
        assert!(report.worst() <= Status::Note, "{}", report.to_text());
        assert_eq!(
            report.lan.as_ref().unwrap().network.to_string(),
            "192.168.1.0/24"
        );
        assert!(!report.server_already_running());
    }

    #[test]
    fn an_empty_pc_fails_runtime_and_gpu_and_points_to_the_wizard() {
        let report = run(&FakeSystem::new(), &paths());
        assert_eq!(report.worst(), Status::Fail);
        assert_eq!(report.get("runtime").unwrap().piece, Some(Piece::Runtime));
        assert_eq!(report.get("gpu").unwrap().status, Status::Fail);
        assert_eq!(report.get("capture").unwrap().piece, Some(Piece::Capture));
        assert_eq!(report.get("uinput").unwrap().piece, Some(Piece::Uinput));
        assert!(report
            .get("audio")
            .unwrap()
            .message
            .contains("pactl not found"));
    }

    #[test]
    fn capture_without_the_capability_fails_and_with_a_blind_probe_warns() {
        let no_cap = healthy().command("getcap /usr/local/libexec/snailxr/snail-capture", true, "");
        let report = run(&no_cap, &paths());
        assert_eq!(report.get("capture").unwrap().status, Status::Fail);
        assert!(report.get("capture_probe").is_none());

        let blind = healthy().command(
            "/usr/local/libexec/snailxr/snail-capture probe",
            true,
            "framebuffer access: no\n",
        );
        let report = run(&blind, &paths());
        assert_eq!(report.get("capture_probe").unwrap().status, Status::Warn);
    }

    #[test]
    fn a_stale_helper_is_flagged_against_the_release() {
        let stale = healthy().file("/usr/local/libexec/snailxr/snail-capture", "old helper");
        assert_eq!(
            run(&stale, &paths()).get("capture_version").unwrap().piece,
            Some(Piece::Capture)
        );
    }

    #[test]
    fn steam_games_must_have_snailxr_first() {
        let list = "/home/ana/.config/openvr/openvrpaths.vrpath";
        for taken in [
            "{\"runtime\":[\"/opt/SteamVR\",\"/home/ana/.local/share/snailxr/current/openvr\"]}",
            "{\"runtime\":[]}",
            "{}",
            "not json",
        ] {
            let report = run(&healthy().file(list, taken), &paths());
            let check = report.get("openvr").unwrap();
            assert_eq!(check.status, Status::Warn, "{taken}");
            assert_eq!(check.piece, Some(Piece::Runtime), "{taken}");
        }
        assert_eq!(
            run(&healthy(), &paths()).get("openvr").unwrap().status,
            Status::Ok
        );
        // Nothing is installed: that is the thing to say.
        assert!(run(&FakeSystem::new(), &paths()).get("openvr").is_none());
    }

    #[test]
    fn firewall_green_and_red() {
        let ufw_open = healthy().file("/etc/ufw/ufw.conf", "ENABLED=yes\n").file(
            "/etc/ufw/user.rules",
            "\
-A ufw-user-input -p udp --dport 39450 -j ACCEPT
-A ufw-user-input -p tcp --dport 39451 -j ACCEPT
-A ufw-user-input -p udp --dport 39452 -j ACCEPT
",
        );
        assert_eq!(
            run(&ufw_open, &paths()).get("firewall").unwrap().status,
            Status::Ok
        );
        let ufw_unreadable = healthy().file("/etc/ufw/ufw.conf", "ENABLED=yes\n");
        let check = run(&ufw_unreadable, &paths())
            .get("firewall")
            .cloned()
            .unwrap();
        assert_eq!(
            (check.status, check.piece),
            (Status::Warn, Some(Piece::Firewall))
        );
        let ufw_partial = healthy().file("/etc/ufw/ufw.conf", "ENABLED=yes\n").file(
            "/etc/ufw/user.rules",
            "-A ufw-user-input -p udp --dport 39450 -j ACCEPT\n",
        );
        assert!(run(&ufw_partial, &paths())
            .get("firewall")
            .unwrap()
            .message
            .contains("39451, 39452"));
    }

    #[test]
    fn a_running_server_or_service_is_reported_so_the_hub_does_not_start_a_second_one() {
        let running = healthy().command(
            "ss -H -ltn",
            true,
            "LISTEN 0 4096 0.0.0.0:39451 0.0.0.0:*\n",
        );
        assert!(run(&running, &paths()).server_already_running());
        let service = healthy().command(
            "systemctl --user is-active snailxr.service",
            true,
            "active\n",
        );
        assert!(run(&service, &paths())
            .get("service")
            .unwrap()
            .message
            .contains("snailxr.service"));
    }

    #[test]
    fn encoder_levels() {
        let h264 = healthy().command(
            "vainfo --display drm --device /dev/dri/renderD128",
            true,
            "VAProfileH264Main : VAEntrypointEncSlice\n",
        );
        assert_eq!(
            run(&h264, &paths()).get("encoder").unwrap().status,
            Status::Warn
        );
        let none = healthy().command(
            "vainfo --display drm --device /dev/dri/renderD128",
            true,
            "VAProfileH264Main : VAEntrypointVLD\n",
        );
        assert_eq!(
            run(&none, &paths()).get("encoder").unwrap().status,
            Status::Fail
        );
        let broken = healthy().command(
            "vainfo --display drm --device /dev/dri/renderD128",
            false,
            "",
        );
        assert_eq!(
            run(&broken, &paths()).get("encoder").unwrap().status,
            Status::Fail
        );
    }

    #[test]
    fn nvidia_encodes_without_va_api() {
        let decodes = healthy()
            .command(
                "vainfo --display drm --device /dev/dri/renderD128",
                true,
                "VAProfileHEVCMain : VAEntrypointVLD\n",
            )
            .command(
                "ldconfig -p",
                true,
                "libvulkan.so.1 => /usr/lib/libvulkan.so.1\nlibnvidia-encode.so.1 => /usr/lib/libnvidia-encode.so.1\n",
            );
        let status = |system| run(&system, &paths()).get("encoder").unwrap().status;
        assert_eq!(
            status(decodes.clone()),
            Status::Fail,
            "left over, no driver"
        );
        let nvidia = decodes.file("/proc/driver/nvidia/version", "NVRM version: 620.85.02\n");
        assert_eq!(status(nvidia), Status::Ok);
    }

    #[test]
    fn a_render_node_you_cannot_open_is_a_fix_with_words_not_a_crash() {
        let locked = FakeSystem::new().dir("/dev/dri", &["renderD128"]);
        let check = run(&locked, &paths()).get("gpu").cloned().unwrap();
        assert_eq!(check.status, Status::Fail);
        assert!(check.fix.unwrap().contains("render"));
    }

    #[test]
    fn port_range_merging_deduplicates_and_merges_overlaps() {
        assert_eq!(merge_port_ranges("", "39741-39742"), "39741-39742");
        assert_eq!(
            merge_port_ranges("8080,9000-9002", "39741-39742"),
            "8080,9000-9002,39741-39742"
        );
        assert_eq!(
            merge_port_ranges("8080,39740-39741", "39741-39742"),
            "8080,39740-39742"
        );
        assert_eq!(
            merge_port_ranges("39742,8080,39741,8080", "39741-39742"),
            "8080,39741-39742"
        );
        assert_eq!(
            merge_port_ranges("39743,39740", "39741-39742"),
            "39740-39743"
        );
        assert!(!standable_ports_reserved("8080,39740-39741"));
        assert!(standable_ports_reserved("8080,39741-39742"));
        assert!(standable_ports_reserved("39742,39741"));
    }

    #[test]
    fn standable_ports_check_only_appears_when_standable_is_installed() {
        let paths = paths();
        assert!(run(&healthy(), &paths).get("standable_ports").is_none());

        let standable = paths.standable_driver_paths()[0].clone();
        let with_standable = healthy().file(&standable, "so");
        let report = run(&with_standable, &paths);
        let check = report.get("standable_ports").unwrap();
        assert_eq!(check.status, Status::Warn);
        assert_eq!(check.piece, Some(Piece::StandablePorts));

        let reserved = with_standable.file(&paths.reserved_ports, "8080,39741-39742\n");
        let report = run(&reserved, &paths);
        let check = report.get("standable_ports").unwrap();
        assert_eq!(check.status, Status::Ok);
        assert_eq!(check.piece, None);
    }
}
