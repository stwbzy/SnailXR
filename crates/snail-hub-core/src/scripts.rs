//! The one administrator script the user runs (D6 of the plan): firewall, capture helper
//! and uinput as pieces of a single `bash` file.
//!
//! The app never runs `sudo`. It shows this text, writes it to the staging directory, and
//! hands out a one-liner that refuses to run the file if it changed after the user saw it.
//! The one-liner (not the heredoc-bearing script) is what fits every login shell, fish included.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use crate::firewall::{self, FirewallKind};
use crate::net::Ipv4Cidr;
use crate::paths::{sh_quote, Paths};
use crate::preflight::{self, Piece, Report};
use crate::sha256::{sha256_file, sha256_hex};
use crate::store::write_atomic;
use crate::system::System;

/// Which pieces go into the script.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection {
    /// Open the three ports to the local network.
    pub firewall: bool,
    /// Install the capture helper with `cap_sys_admin`.
    pub capture: bool,
    /// Let the session user create virtual input devices.
    pub uinput: bool,
    /// Reserve Standable FBE's fixed TCP ports (`39741-39742`) via sysctl.
    pub standable_ports: bool,
}

/// What the script is generated from.
pub struct Inputs<'a> {
    /// Locations.
    pub paths: &'a Paths,
    /// Active firewalls; empty means nothing to open.
    pub firewalls: Vec<FirewallKind>,
    /// The network the firewall rules are limited to.
    pub lan: Option<Ipv4Cidr>,
    /// Active firewalld zone to target when generating `firewall-cmd` commands.
    pub firewalld_zone: Option<String>,
    /// SHA-256 of the staged helper (see [`stage_capture`]).
    pub helper_sha256: Option<String>,
}

/// Why no script could be generated.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScriptError {
    /// No piece was selected.
    NothingSelected,
    /// A firewall is active but the local network is unknown; the app will not open ports to everyone.
    LanRequired,
    /// The helper has not been staged yet.
    HelperNotStaged,
}

impl std::fmt::Display for ScriptError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NothingSelected => "nothing selected",
            Self::LanRequired => {
                "a firewall is active but your local network is unknown (pass --lan 192.168.x.0/24)"
            }
            Self::HelperNotStaged => {
                "the capture helper is not staged yet (run: snailxr-hub-cli stage)"
            }
        })
    }
}

impl std::error::Error for ScriptError {}

/// A generated script and its hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdminScript {
    /// The full text, starting with a shebang.
    pub text: String,
    /// SHA-256 of `text`.
    pub sha256: String,
}

impl AdminScript {
    /// A single line that runs `path` only if it still hashes to what was shown.
    /// Valid in bash, zsh and fish.
    pub fn one_liner(&self, path: &Path) -> String {
        let quoted = sh_quote(path);
        format!(
            "printf '%s  %s\\n' {} {quoted} | sha256sum -c - >/dev/null && bash {quoted}",
            self.sha256
        )
    }
}

fn section(out: &mut String, title: &str) {
    let _ = write!(out, "\n# --- {title} ---\n");
}

fn firewall_piece(out: &mut String, inputs: &Inputs<'_>) -> Result<(), ScriptError> {
    if inputs.firewalls.is_empty() {
        section(out, "Firewall");
        out.push_str("# No active ufw or firewalld was found, so there is nothing to open.\n");
        out.push_str(
            "# (Rules of nftables or iptables that other tools manage are not checked.)\n",
        );
        return Ok(());
    }
    let lan = inputs.lan.as_ref().ok_or(ScriptError::LanRequired)?;
    for kind in &inputs.firewalls {
        let zone_label = match kind {
            FirewallKind::Firewalld => inputs
                .firewalld_zone
                .as_deref()
                .filter(|z| firewall::is_valid_zone_name(z))
                .map(|z| format!(", zone {z}"))
                .unwrap_or_default(),
            FirewallKind::Ufw => String::new(),
        };
        section(
            out,
            &format!(
                "Firewall ({}{zone_label}): ports 39450/udp, 39451/tcp, 39452/udp, only from {lan}",
                kind.name()
            ),
        );
        for command in firewall::commands_in_zone(*kind, lan, inputs.firewalld_zone.as_deref()) {
            out.push_str(&command);
            out.push('\n');
        }
    }
    Ok(())
}

fn capture_piece(out: &mut String, inputs: &Inputs<'_>) -> Result<(), ScriptError> {
    let sha = inputs
        .helper_sha256
        .as_ref()
        .ok_or(ScriptError::HelperNotStaged)?;
    let paths = inputs.paths;
    let state = sh_quote(&paths.install_state());
    let (staged, prefix, helper) = (
        sh_quote(&paths.staged_capture()),
        sh_quote(&paths.capture_prefix),
        sh_quote(&paths.capture_helper()),
    );
    section(out, "Desktop capture helper");
    let _ = write!(
        out,
        concat!(
            "# Installs snail-capture (sha256 {sha}) owned by root and gives it\n",
            "# cap_sys_admin, which the kernel requires to read the monitor (DRM GETFB2).\n",
            "# snail-server itself never gets the capability.\n",
            "SETCAP=$(command -v setcap || true)\n",
            "if [ -z \"$SETCAP\" ]; then\n",
            "    for dir in ${{SNAILXR_SBIN_DIRS-/usr/sbin /sbin}}; do\n",
            "        [ -x \"$dir/setcap\" ] && SETCAP=\"$dir/setcap\" && break\n",
            "    done\n",
            "fi\n",
            "if [ -z \"$SETCAP\" ]; then\n",
            "    echo \"snailxr-admin: error [missing_setcap]: 'setcap' not found (install libcap / libcap2-bin) before installing snail-capture\" >&2\n",
            "    exit 1\n",
            "fi\n",
            "mkdir -p {state}\n",
            "printf '%s\\n' {prefix} >{state}/root-capture  # for snailxr-uninstall\n",
            "sudo install -d -o root -g root -m 0755 {prefix}\n",
            "sudo install -o root -g root -m 0755 {staged} {helper}\n",
            "printf '%s  %s\\n' {sha} {helper} | sudo sha256sum -c -\n",
            "sudo \"$SETCAP\" cap_sys_admin+ep {helper}\n",
        ),
        sha = sha,
        state = state,
        prefix = prefix,
        staged = staged,
        helper = helper,
    );
    Ok(())
}

fn standable_ports_piece(out: &mut String, paths: &Paths) {
    let state = sh_quote(&paths.install_state());
    let ports_conf = sh_quote(&paths.standable_ports_conf());
    let reserved = sh_quote(&paths.reserved_ports);
    section(out, "Standable FBE ports (39741-39742)");
    let _ = write!(
        out,
        concat!(
            "# Reserves Standable FBE's fixed loopback ports out of the ephemeral range,\n",
            "# merging and deduplicating with any existing kernel reservations.\n",
            "SYSCTL=$(command -v sysctl || true)\n",
            "if [ -z \"$SYSCTL\" ]; then\n",
            "    for dir in ${{SNAILXR_SBIN_DIRS-/usr/sbin /sbin}}; do\n",
            "        [ -x \"$dir/sysctl\" ] && SYSCTL=\"$dir/sysctl\" && break\n",
            "    done\n",
            "fi\n",
            "if [ -z \"$SYSCTL\" ]; then\n",
            "    echo \"snailxr-admin: error [missing_sysctl]: 'sysctl' not found (install procps) before reserving Standable ports\" >&2\n",
            "    exit 1\n",
            "fi\n",
            "RESERVED=$(printf '%s\\n39741-39742\\n' \"$(cat {reserved} 2>/dev/null || true)\" | tr ',[:space:]' '\\n' | LC_ALL=C awk '\n",
            "    /^[0-9]+(-[0-9]+)?$/ {{\n",
            "        n = split($0, p, \"-\")\n",
            "        a = p[1] + 0; b = (n > 1 ? p[2] : p[1]) + 0\n",
            "        if (a < 1 || b > 65535 || a > b) next\n",
            "        s[++c] = a; e[c] = b\n",
            "    }}\n",
            "    END {{\n",
            "        for (i = 2; i <= c; i++) {{\n",
            "            ks = s[i]; ke = e[i]; j = i - 1\n",
            "            while (j >= 1 && (s[j] > ks || (s[j] == ks && e[j] > ke))) {{ s[j + 1] = s[j]; e[j + 1] = e[j]; j-- }}\n",
            "            s[j + 1] = ks; e[j + 1] = ke\n",
            "        }}\n",
            "        ms = s[1]; me = e[1]; out = \"\"\n",
            "        for (i = 2; i <= c; i++) {{\n",
            "            if (s[i] <= me + 1) {{ if (e[i] > me) me = e[i] }}\n",
            "            else {{ seg = (ms == me) ? ms : ms \"-\" me; out = (out == \"\" ? seg : out \",\" seg); ms = s[i]; me = e[i] }}\n",
            "        }}\n",
            "        seg = (ms == me) ? ms : ms \"-\" me\n",
            "        print (out == \"\" ? seg : out \",\" seg)\n",
            "    }}\n",
            "')\n",
            "mkdir -p {state}\n",
            ": >{state}/root-standable-ports  # for snailxr-uninstall\n",
            "sudo mkdir -p \"$(dirname {ports_conf})\"\n",
            "printf '# Installed by SnailXR: keeps Standable FBE'\\''s fixed ports out of the ephemeral range.\\nnet.ipv4.ip_local_reserved_ports = %s\\n' \"$RESERVED\" | sudo tee {ports_conf} >/dev/null\n",
            "sudo \"$SYSCTL\" -p {ports_conf}\n",
        ),
        reserved = reserved,
        state = state,
        ports_conf = ports_conf,
    );
}

fn uinput_piece(out: &mut String, paths: &Paths) {
    let state = sh_quote(&paths.install_state());
    let (rule, modules) = (
        sh_quote(&paths.uinput_rule()),
        sh_quote(&paths.uinput_modules()),
    );
    section(out, "Mouse and keyboard from VR (/dev/uinput)");
    let _ = write!(
        out,
        "# After this, ANY program of the logged-in user can inject keyboard and mouse input.\n\
         mkdir -p {state}\n\
         : >{state}/root-uinput  # for snailxr-uninstall\n\
         sudo mkdir -p \"$(dirname {rule})\" \"$(dirname {modules})\"\n\
         sudo tee {rule} >/dev/null <<'SNAILXR_RULE'\n\
         # Installed by SnailXR: lets the user of the active session create virtual input devices.\n\
         KERNEL==\"uinput\", SUBSYSTEM==\"misc\", TAG+=\"uaccess\", OPTIONS+=\"static_node=uinput\"\n\
         SNAILXR_RULE\n\
         sudo tee {modules} >/dev/null <<'SNAILXR_MODULES'\n\
         # Installed by SnailXR\n\
         uinput\n\
         SNAILXR_MODULES\n\
         sudo modprobe uinput || echo 'modprobe uinput failed (it may be built into the kernel)'\n\
         sudo udevadm control --reload-rules\n\
         sudo udevadm trigger --subsystem-match=misc --sysname-match=uinput\n"
    );
}

/// Everything the user needs to run the administrator steps: the text to read and the line to
/// paste in a terminal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prepared {
    /// The script, for reading.
    pub script: AdminScript,
    /// Where it was written.
    pub path: PathBuf,
    /// The line that runs exactly that text.
    pub one_liner: String,
}

/// The pieces that would fix what `report` found.
pub fn selection_for(report: &Report) -> Selection {
    let mut selection = Selection::default();
    for check in &report.checks {
        match check.piece {
            Some(Piece::Firewall) => selection.firewall = true,
            Some(Piece::Capture) => selection.capture = true,
            Some(Piece::Uinput) => selection.uinput = true,
            Some(Piece::StandablePorts) => selection.standable_ports = true,
            Some(Piece::Runtime) | None => {}
        }
    }
    selection
}

/// Stages what the script installs, writes the script to the user's directory and returns both
/// texts. Nothing here needs root and nothing is run.
pub fn prepare(
    system: &dyn System,
    paths: &Paths,
    selection: Selection,
    lan: Option<Ipv4Cidr>,
) -> Result<Prepared, String> {
    let helper_sha256 = if selection.capture {
        Some(stage_capture(paths, None).map_err(|e| e.to_string())?)
    } else {
        None
    };
    let firewalls = firewall::detect(system, paths);
    let firewalld_zone = if firewalls.contains(&FirewallKind::Firewalld) {
        firewall::active_zone(system)
    } else {
        None
    };
    let inputs = Inputs {
        paths,
        firewalls,
        lan: lan.or_else(|| preflight::detect_lan(system).map(|l| l.network)),
        firewalld_zone,
        helper_sha256,
    };
    let script = build(selection, &inputs).map_err(|e| e.to_string())?;
    let path = write_script(paths, &script).map_err(|e| e.to_string())?;
    let one_liner = script.one_liner(&path);
    Ok(Prepared {
        script,
        path,
        one_liner,
    })
}

/// Generates the script for the selected pieces.
pub fn build(selection: Selection, inputs: &Inputs<'_>) -> Result<AdminScript, ScriptError> {
    if selection == Selection::default() {
        return Err(ScriptError::NothingSelected);
    }
    let mut text = String::from(
        "#!/usr/bin/env bash\n\
         # SnailXR Server: administrator steps. Generated by snailxr-hub: read it before you run it.\n\
         # Every privileged command goes through sudo, which asks for your password.\n\
         set -euo pipefail\n",
    );
    if selection.firewall {
        firewall_piece(&mut text, inputs)?;
    }
    if selection.capture {
        capture_piece(&mut text, inputs)?;
    }
    if selection.uinput {
        uinput_piece(&mut text, inputs.paths);
    }
    if selection.standable_ports {
        standable_ports_piece(&mut text, inputs.paths);
    }
    text.push_str(
        "\necho 'SnailXR: administrator steps finished. The app notices by itself in a few seconds.'\n",
    );
    let sha256 = sha256_hex(text.as_bytes());
    Ok(AdminScript { text, sha256 })
}

/// Copies the helper from the payload to the staging directory (mode 0755, atomically) and
/// returns its SHA-256. `from` defaults to the active payload's `snail-capture`.
pub fn stage_capture(paths: &Paths, from: Option<&Path>) -> std::io::Result<String> {
    let source = from.map_or_else(|| paths.payload_capture_bin(), Path::to_path_buf);
    let bytes = std::fs::read(&source)
        .map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", source.display())))?;
    write_atomic(&paths.staged_capture(), &bytes, 0o755)?;
    sha256_file(&paths.staged_capture())
}

/// Writes the script to the staging directory and returns where.
pub fn write_script(paths: &Paths, script: &AdminScript) -> std::io::Result<PathBuf> {
    let path = paths.staged_script();
    write_atomic(&path, script.text.as_bytes(), 0o600)?;
    Ok(path)
}
