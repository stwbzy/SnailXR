//! Firewalls the app knows how to read and to configure. Reading never needs root; when a
//! rule list needs root to be read the answer is "unknown", never a guess.

use crate::net::Ipv4Cidr;
use crate::paths::Paths;
use crate::system::System;
use crate::{CONTROL_PORT, DISCOVERY_PORT, REALTIME_PORT};

/// A firewall that is active on this PC.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirewallKind {
    /// Uncomplicated Firewall.
    Ufw,
    /// firewalld.
    Firewalld,
}

impl FirewallKind {
    /// Name shown to the user.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ufw => "ufw",
            Self::Firewalld => "firewalld",
        }
    }
}

/// Whether SnailXR's three ports are reachable through one firewall.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PortState {
    /// The rules mention all three ports.
    Open,
    /// It cannot be told without root.
    Unknown,
    /// Rules were readable and one or more ports are missing.
    Missing(Vec<u16>),
}

const PORTS: [u16; 3] = [DISCOVERY_PORT, CONTROL_PORT, REALTIME_PORT];

/// Active firewalls (nftables/iptables rules that are not managed by these two are not seen).
pub fn detect(system: &dyn System, paths: &Paths) -> Vec<FirewallKind> {
    let mut found = Vec::new();
    let ufw_enabled = system.read(&paths.ufw_conf()).is_some_and(|conf| {
        conf.lines()
            .any(|l| l.trim().eq_ignore_ascii_case("ENABLED=yes"))
    });
    if ufw_enabled {
        found.push(FirewallKind::Ufw);
    }
    if system
        .run("firewall-cmd", &["--state"])
        .is_some_and(|o| o.success)
    {
        found.push(FirewallKind::Firewalld);
    }
    found
}

fn missing(text: &str) -> Vec<u16> {
    PORTS
        .into_iter()
        .filter(|port| !text.contains(&port.to_string()))
        .collect()
}

/// State of the ports in `kind`, as far as can be read without root.
pub fn status(kind: FirewallKind, system: &dyn System, paths: &Paths) -> PortState {
    let rules = match kind {
        FirewallKind::Ufw => system.read(&paths.ufw_rules()),
        FirewallKind::Firewalld => system
            .run("firewall-cmd", &["--list-all"])
            .filter(|o| o.success)
            .map(|o| o.stdout),
    };
    match rules {
        None => PortState::Unknown,
        Some(text) => match missing(&text).as_slice() {
            [] => PortState::Open,
            // ufw keeps rules in the file only when it is readable; a readable file without
            // our ports is a real "missing".
            ports => PortState::Missing(ports.to_vec()),
        },
    }
}

/// The commands that open the three ports to `lan` only, one per line.
pub fn commands(kind: FirewallKind, lan: &Ipv4Cidr) -> Vec<String> {
    match kind {
        FirewallKind::Ufw => [
            (DISCOVERY_PORT, "udp"),
            (CONTROL_PORT, "tcp"),
            (REALTIME_PORT, "udp"),
        ]
        .map(|(port, proto)| format!("sudo ufw allow from {lan} to any port {port} proto {proto}"))
        .to_vec(),
        FirewallKind::Firewalld => {
            let mut lines: Vec<String> = [
                (DISCOVERY_PORT, "udp"),
                (CONTROL_PORT, "tcp"),
                (REALTIME_PORT, "udp"),
            ]
            .map(|(port, proto)| {
                format!(
                    "sudo firewall-cmd --permanent --add-rich-rule='rule family=\"ipv4\" source address=\"{lan}\" port port=\"{port}\" protocol=\"{proto}\" accept'"
                )
            })
            .to_vec();
            lines.push("sudo firewall-cmd --reload".to_owned());
            lines
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::system::fake::FakeSystem;

    fn paths() -> Paths {
        Paths::from_lookup(|k| (k == "HOME").then(|| "/home/ana".to_owned())).unwrap()
    }

    #[test]
    fn detects_only_active_firewalls() {
        let paths = paths();
        assert!(detect(&FakeSystem::new(), &paths).is_empty());
        let ufw_off = FakeSystem::new().file("/etc/ufw/ufw.conf", "ENABLED=no\n");
        assert!(detect(&ufw_off, &paths).is_empty());
        let both = FakeSystem::new()
            .file("/etc/ufw/ufw.conf", "# x\nENABLED=yes\n")
            .command("firewall-cmd --state", true, "running\n");
        assert_eq!(
            detect(&both, &paths),
            [FirewallKind::Ufw, FirewallKind::Firewalld]
        );
        let stopped = FakeSystem::new().command("firewall-cmd --state", false, "not running\n");
        assert!(detect(&stopped, &paths).is_empty());
    }

    #[test]
    fn ufw_rules_unreadable_is_unknown_not_missing() {
        let paths = paths();
        assert_eq!(
            status(FirewallKind::Ufw, &FakeSystem::new(), &paths),
            PortState::Unknown
        );
        let open = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "-A ufw-user-input -p udp --dport 39450\n39451 39452",
        );
        assert_eq!(status(FirewallKind::Ufw, &open, &paths), PortState::Open);
        let partial = FakeSystem::new().file("/etc/ufw/user.rules", "39450 39452");
        assert_eq!(
            status(FirewallKind::Ufw, &partial, &paths),
            PortState::Missing(vec![39451])
        );
    }

    #[test]
    fn firewalld_status_reads_ports_and_rich_rules() {
        let paths = paths();
        let listing = "public\n  ports: 39450/udp 39451/tcp 39452/udp\n";
        let sys = FakeSystem::new().command("firewall-cmd --list-all", true, listing);
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Open
        );
        let denied = FakeSystem::new().command("firewall-cmd --list-all", false, "");
        assert_eq!(
            status(FirewallKind::Firewalld, &denied, &paths),
            PortState::Unknown
        );
    }

    #[test]
    fn commands_are_limited_to_the_network() {
        let lan: Ipv4Cidr = "192.168.1.0/24".parse().unwrap();
        let ufw = commands(FirewallKind::Ufw, &lan);
        assert_eq!(ufw.len(), 3);
        assert!(ufw.iter().all(|c| c.contains("from 192.168.1.0/24")));
        assert!(commands(FirewallKind::Firewalld, &lan)
            .last()
            .unwrap()
            .ends_with("--reload"));
    }
}
