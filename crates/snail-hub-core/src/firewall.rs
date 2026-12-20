//! Firewalls the app knows how to read and to configure. Reading never needs root; when a
//! rule list needs root to be read the answer is "unknown", never a guess.

use crate::net::{lan_from_ip_route, Ipv4Cidr};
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
    /// Rules allow all three ports with their expected protocols.
    Open,
    /// It cannot be told without root.
    Unknown,
    /// Rules were readable and one or more ports are missing.
    Missing(Vec<u16>),
}

const PORT_SPECS: [(u16, &str); 3] = [
    (DISCOVERY_PORT, "udp"),
    (CONTROL_PORT, "tcp"),
    (REALTIME_PORT, "udp"),
];

/// Returns `true` when `zone` is a safe firewalld zone name for `--zone=<zone>`.
pub fn is_valid_zone_name(zone: &str) -> bool {
    !zone.is_empty()
        && zone.len() <= 64
        && zone != "."
        && zone != ".."
        && zone
            .as_bytes()
            .first()
            .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
        && zone
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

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

fn default_interface_from_route(output: &str) -> Option<String> {
    let mut best: Option<(u32, &str)> = None;
    for line in output.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        if words.first() != Some(&"default") {
            continue;
        }
        let Some(dev) = words
            .iter()
            .position(|w| *w == "dev")
            .and_then(|i| words.get(i + 1))
            .copied()
        else {
            continue;
        };
        if dev.is_empty() {
            continue;
        }
        let metric = words
            .iter()
            .position(|w| *w == "metric")
            .and_then(|i| words.get(i + 1))
            .and_then(|m| m.parse::<u32>().ok())
            .unwrap_or(0);
        let better = match best {
            None => true,
            Some((best_metric, _)) => metric < best_metric,
        };
        if better {
            best = Some((metric, dev));
        }
    }
    best.map(|(_, dev)| dev.to_owned())
}

fn detect_default_interface(system: &dyn System) -> Option<String> {
    if let Some(iface) = system
        .run("ip", &["-o", "route", "show", "default"])
        .filter(|o| o.success)
        .and_then(|o| default_interface_from_route(&o.stdout))
    {
        return Some(iface);
    }
    system
        .run("ip", &["-4", "route"])
        .filter(|o| o.success)
        .and_then(|o| {
            default_interface_from_route(&o.stdout)
                .or_else(|| lan_from_ip_route(&o.stdout).map(|l| l.interface))
        })
        .filter(|iface| !iface.is_empty())
}

fn zone_for_interface(active_zones_output: &str, iface: &str) -> Option<String> {
    let mut current_zone: Option<&str> = None;
    for line in active_zones_output.lines() {
        let line = line.trim_end_matches('\r');
        if line.trim().is_empty() {
            continue;
        }
        if !line.starts_with(|c: char| c.is_ascii_whitespace()) {
            let zone = line.split_whitespace().next()?;
            current_zone = is_valid_zone_name(zone).then_some(zone);
            continue;
        }
        let rest = line.trim_start();
        if let Some(ifaces) = rest.strip_prefix("interfaces:") {
            if ifaces.split_whitespace().any(|name| name == iface) {
                return current_zone.map(str::to_owned);
            }
        }
    }
    None
}

/// Active firewalld zone for the default LAN route interface, falling back to
/// `firewall-cmd --get-default-zone`.
pub fn active_zone(system: &dyn System) -> Option<String> {
    if let Some(iface) = detect_default_interface(system) {
        if let Some(zone) = system
            .run("firewall-cmd", &["--get-active-zones"])
            .filter(|o| o.success)
            .and_then(|o| zone_for_interface(&o.stdout, &iface))
        {
            return Some(zone);
        }
    }
    system
        .run("firewall-cmd", &["--get-default-zone"])
        .filter(|o| o.success)
        .and_then(|o| {
            let zone = o.stdout.lines().next()?.trim();
            is_valid_zone_name(zone).then(|| zone.to_owned())
        })
}

fn split_tokens_quoted(line: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut quote: Option<char> = None;
    let mut escaped = false;
    let mut in_token = false;

    for ch in line.chars() {
        if escaped {
            current.push(ch);
            escaped = false;
            in_token = true;
            continue;
        }
        match quote {
            Some(q) => {
                if ch == '\\' && q == '"' {
                    escaped = true;
                } else if ch == q {
                    quote = None;
                    current.push(ch);
                } else {
                    current.push(ch);
                }
                in_token = true;
            }
            None => match ch {
                '"' | '\'' => {
                    quote = Some(ch);
                    current.push(ch);
                    in_token = true;
                }
                c if c.is_ascii_whitespace() => {
                    if in_token {
                        tokens.push(std::mem::take(&mut current));
                        in_token = false;
                    }
                }
                c => {
                    current.push(c);
                    in_token = true;
                }
            },
        }
    }
    if in_token {
        tokens.push(current);
    }
    tokens
}

fn strip_matching_quotes(value: &str) -> &str {
    if value.len() >= 2 {
        let bytes = value.as_bytes();
        if (bytes[0] == b'"' && bytes[bytes.len() - 1] == b'"')
            || (bytes[0] == b'\'' && bytes[bytes.len() - 1] == b'\'')
        {
            return &value[1..value.len() - 1];
        }
    }
    value
}

fn parse_port_u16(text: &str) -> Option<u16> {
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = text.parse().ok()?;
    (port > 0).then_some(port)
}

fn parse_port_range(spec: &str, sep: char) -> Option<(u16, u16)> {
    if let Some((start_s, end_s)) = spec.split_once(sep) {
        let start = parse_port_u16(start_s)?;
        let end = parse_port_u16(end_s)?;
        (start <= end).then_some((start, end))
    } else {
        let port = parse_port_u16(spec)?;
        Some((port, port))
    }
}

fn mark_open(open: &mut [bool; 3], range: (u16, u16), proto: &str) {
    let proto = proto.to_ascii_lowercase();
    for (idx, (req_port, req_proto)) in PORT_SPECS.iter().enumerate() {
        if proto == *req_proto && range.0 <= *req_port && *req_port <= range.1 {
            open[idx] = true;
        }
    }
}

fn collect_missing(open: [bool; 3]) -> Vec<u16> {
    PORT_SPECS
        .iter()
        .enumerate()
        .filter_map(|(idx, (port, _))| (!open[idx]).then_some(*port))
        .collect()
}

fn parse_firewalld_ports_line(open: &mut [bool; 3], text: &str) {
    for token in text.split_whitespace() {
        let Some((port_part, proto)) = token.split_once('/') else {
            continue;
        };
        if let Some(range) = parse_port_range(port_part, '-') {
            mark_open(open, range, proto);
        }
    }
}

fn parse_firewalld_rich_rule(open: &mut [bool; 3], line: &str) {
    let tokens = split_tokens_quoted(line);
    if tokens.len() < 2 || tokens[0] != "rule" {
        return;
    }
    // Reject explicit IPv6-only rich rules when checking IPv4 LAN ports.
    for token in &tokens[1..] {
        if let Some((key, raw_val)) = token.split_once('=') {
            if key == "family" && !strip_matching_quotes(raw_val).eq_ignore_ascii_case("ipv4") {
                return;
            }
        }
    }
    // Only rules whose action is `accept` (optionally followed by `limit value="..."`)
    // open traffic. Reject `drop`, `reject`, `mark`, etc.
    let accept_ok = match tokens
        .iter()
        .rposition(|t| matches!(t.as_str(), "accept" | "drop" | "reject" | "mark"))
    {
        Some(idx) if tokens[idx] == "accept" => {
            let tail = &tokens[idx + 1..];
            tail.is_empty()
                || (tail[0] == "limit"
                    && tail.len() >= 2
                    && tail[1..].iter().all(|t| t.contains('=')))
        }
        _ => false,
    };
    if !accept_ok {
        return;
    }
    let mut i = 1;
    while i < tokens.len() {
        // Match only the exact `port` element (never `source-port` or `forward-port`).
        if tokens[i] == "port" {
            let mut port_val: Option<&str> = None;
            let mut proto_val: Option<&str> = None;
            let mut j = i + 1;
            while j < tokens.len() {
                let Some((key, raw_val)) = tokens[j].split_once('=') else {
                    break;
                };
                let val = strip_matching_quotes(raw_val);
                match key {
                    "port" => port_val = Some(val),
                    "protocol" => proto_val = Some(val),
                    _ => {}
                }
                j += 1;
            }
            if let (Some(p), Some(pr)) = (port_val, proto_val) {
                if let Some(range) = parse_port_range(p, '-') {
                    mark_open(open, range, pr);
                }
            }
            i = j;
            continue;
        }
        i += 1;
    }
}

fn is_firewalld_field_header(trimmed: &str) -> bool {
    if trimmed.starts_with("rule ") {
        return false;
    }
    let Some((key, _)) = trimmed.split_once(':') else {
        return false;
    };
    !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b' ')
}

fn missing_in_firewalld(text: &str) -> Vec<u16> {
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Section {
        None,
        Ports,
        RichRules,
        Other,
    }

    let mut open = [false; 3];
    let mut section = Section::None;

    for raw in text.lines() {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("ports:") {
            section = Section::Ports;
            parse_firewalld_ports_line(&mut open, rest);
        } else if let Some(rest) = trimmed.strip_prefix("rich rules:") {
            section = Section::RichRules;
            let rest = rest.trim();
            if !rest.is_empty() {
                parse_firewalld_rich_rule(&mut open, rest);
            }
        } else if is_firewalld_field_header(trimmed) {
            section = Section::Other;
        } else {
            match section {
                Section::Ports => parse_firewalld_ports_line(&mut open, trimmed),
                Section::RichRules => parse_firewalld_rich_rule(&mut open, trimmed),
                Section::None | Section::Other => {}
            }
        }
    }

    collect_missing(open)
}

fn parse_ufw_user_rule(open: &mut [bool; 3], line: &str) {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with('#') {
        return;
    }
    let tokens = split_tokens_quoted(trimmed);
    if tokens.len() < 4 || tokens[0] != "-A" || tokens[1] != "ufw-user-input" {
        return;
    }

    let mut proto: Option<String> = None;
    let mut dports: Option<String> = None;
    let mut target: Option<String> = None;
    let mut bad_proto = false;
    let mut bad_dport = false;
    let mut negated = false;
    let mut i = 2;

    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if tok == "!" {
            negated = true;
            i += 1;
            continue;
        }
        match tok {
            "-p" | "--protocol" => {
                if let Some(val) = tokens.get(i + 1) {
                    if negated {
                        bad_proto = true;
                    } else {
                        proto = Some(val.to_ascii_lowercase());
                    }
                    i += 2;
                    negated = false;
                    continue;
                }
            }
            "--dport" | "--destination-port" | "--dports" | "--destination-ports" => {
                if let Some(val) = tokens.get(i + 1) {
                    if negated {
                        bad_dport = true;
                    } else {
                        dports = Some(val.clone());
                    }
                    i += 2;
                    negated = false;
                    continue;
                }
            }
            "-j" | "--jump" => {
                if let Some(val) = tokens.get(i + 1) {
                    if !negated {
                        target = Some(val.clone());
                    }
                    i += 2;
                    negated = false;
                    continue;
                }
            }
            _ => {
                if let Some(val) = tok.strip_prefix("--protocol=") {
                    if negated {
                        bad_proto = true;
                    } else {
                        proto = Some(val.to_ascii_lowercase());
                    }
                } else if let Some(val) = tok
                    .strip_prefix("--dport=")
                    .or_else(|| tok.strip_prefix("--destination-port="))
                    .or_else(|| tok.strip_prefix("--dports="))
                    .or_else(|| tok.strip_prefix("--destination-ports="))
                {
                    if negated {
                        bad_dport = true;
                    } else {
                        dports = Some(val.to_owned());
                    }
                } else if let Some(val) = tok.strip_prefix("--jump=") {
                    if !negated {
                        target = Some(val.to_owned());
                    }
                }
            }
        }
        negated = false;
        i += 1;
    }

    if bad_proto || bad_dport || target.as_deref() != Some("ACCEPT") {
        return;
    }
    let (Some(proto), Some(dports)) = (proto, dports) else {
        return;
    };
    for part in dports.split(',') {
        if let Some(range) = parse_port_range(part, ':') {
            mark_open(open, range, &proto);
        }
    }
}

fn missing_in_ufw_rules(text: &str) -> Vec<u16> {
    let mut open = [false; 3];
    for line in text.lines() {
        parse_ufw_user_rule(&mut open, line);
    }
    collect_missing(open)
}

/// State of the ports in `kind`, as far as can be read without root.
pub fn status(kind: FirewallKind, system: &dyn System, paths: &Paths) -> PortState {
    let missing_ports = match kind {
        FirewallKind::Ufw => system
            .read(&paths.ufw_rules())
            .map(|text| missing_in_ufw_rules(&text)),
        FirewallKind::Firewalld => {
            let zone = active_zone(system);
            let output = match zone.as_deref().filter(|z| is_valid_zone_name(z)) {
                Some(z) => {
                    let flag = format!("--zone={z}");
                    system
                        .run("firewall-cmd", &["--list-all", &flag])
                        .filter(|o| o.success)
                        .map(|o| o.stdout)
                }
                None => system
                    .run("firewall-cmd", &["--list-all"])
                    .filter(|o| o.success)
                    .map(|o| o.stdout),
            };
            output.map(|text| missing_in_firewalld(&text))
        }
    };
    match missing_ports {
        None => PortState::Unknown,
        Some(ports) if ports.is_empty() => PortState::Open,
        Some(ports) => PortState::Missing(ports),
    }
}

/// The commands that open the three ports to `lan` only, one per line.
///
/// When `zone` is a valid firewalld zone name, `--zone=<zone>` is added to each
/// `firewall-cmd --permanent` rule command.
pub fn commands_in_zone(kind: FirewallKind, lan: &Ipv4Cidr, zone: Option<&str>) -> Vec<String> {
    match kind {
        FirewallKind::Ufw => PORT_SPECS
            .map(|(port, proto)| {
                format!("sudo ufw allow from {lan} to any port {port} proto {proto}")
            })
            .to_vec(),
        FirewallKind::Firewalld => {
            let zone_flag = zone
                .filter(|z| is_valid_zone_name(z))
                .map(|z| format!(" --zone={z}"))
                .unwrap_or_default();
            let mut lines: Vec<String> = PORT_SPECS
                .map(|(port, proto)| {
                    format!(
                        "sudo firewall-cmd --permanent{zone_flag} --add-rich-rule='rule family=\"ipv4\" source address=\"{lan}\" port port=\"{port}\" protocol=\"{proto}\" accept'"
                    )
                })
                .to_vec();
            lines.push("sudo firewall-cmd --reload".to_owned());
            lines
        }
    }
}

/// The commands that open the three ports to `lan` only, one per line.
pub fn commands(kind: FirewallKind, lan: &Ipv4Cidr) -> Vec<String> {
    commands_in_zone(kind, lan, None)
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
    fn validates_zone_names() {
        for good in [
            "public",
            "FedoraWorkstation",
            "home",
            "internal-1.0",
            "dmz_2",
        ] {
            assert!(is_valid_zone_name(good), "{good:?} should be valid");
        }
        for bad in ["", "-public", "a b", "home;rm", "zone'x", "zone\nfoo"] {
            assert!(!is_valid_zone_name(bad), "{bad:?} should be rejected");
        }
    }

    #[test]
    fn discovers_active_zone_for_default_route_interface() {
        let routes = "\
default via 192.168.1.1 dev wlp4s0 proto dhcp metric 600
default via 192.168.1.1 dev enp5s0 proto dhcp metric 100
";
        assert_eq!(
            default_interface_from_route(routes).as_deref(),
            Some("enp5s0")
        );

        let zones = "\
docker
  interfaces: docker0
FedoraWorkstation (default)
  interfaces: enp5s0 wlp4s0
trusted
  sources: 10.0.0.0/8
";
        assert_eq!(
            zone_for_interface(zones, "enp5s0").as_deref(),
            Some("FedoraWorkstation")
        );
        assert_eq!(
            zone_for_interface(zones, "docker0").as_deref(),
            Some("docker")
        );
        assert_eq!(zone_for_interface(zones, "eth9"), None);

        let sys = FakeSystem::new()
            .command("ip -o route show default", true, routes)
            .command("firewall-cmd --get-active-zones", true, zones);
        assert_eq!(active_zone(&sys).as_deref(), Some("FedoraWorkstation"));

        // Falls back to default zone when interface is not matched.
        let fallback = FakeSystem::new()
            .command(
                "ip -o route show default",
                true,
                "default via 10.0.0.1 dev eth9\n",
            )
            .command("firewall-cmd --get-active-zones", true, zones)
            .command("firewall-cmd --get-default-zone", true, "home\n");
        assert_eq!(active_zone(&fallback).as_deref(), Some("home"));

        // Falls back to `ip -4 route` when `ip -o route show default` is unavailable.
        let ip4 = FakeSystem::new()
            .command(
                "ip -4 route",
                true,
                "default via 192.168.1.1 dev enp5s0 proto dhcp\n",
            )
            .command("firewall-cmd --get-active-zones", true, zones);
        assert_eq!(active_zone(&ip4).as_deref(), Some("FedoraWorkstation"));
    }

    #[test]
    fn firewalld_ports_section_is_strict() {
        let paths = paths();
        let exact = "\
public
  ports: 39450/udp 39451/tcp 39452/udp
";
        let sys = FakeSystem::new().command("firewall-cmd --list-all", true, exact);
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Open
        );

        let ranged = "\
public
  ports: 39450-39452/udp 39451/tcp
";
        let sys = FakeSystem::new().command("firewall-cmd --list-all", true, ranged);
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Open
        );

        let wrong_proto_and_substring = "\
public
  ports: 39450/tcp 394510/tcp 139452/udp
  forward-ports: port=39450:proto=udp:toport=39450
  source-ports: 39451/tcp 39452/udp
";
        let sys =
            FakeSystem::new().command("firewall-cmd --list-all", true, wrong_proto_and_substring);
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Missing(vec![39450, 39451, 39452])
        );
    }

    #[test]
    fn firewalld_rich_rules_are_strict() {
        let paths = paths();
        let listing = "\
FedoraWorkstation (active)
  interfaces: enp5s0
  ports:
  rich rules:
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39451\" protocol=\"tcp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39452\" protocol=\"udp\" accept
";
        let sys = FakeSystem::new()
            .command(
                "ip -o route show default",
                true,
                "default via 192.168.1.1 dev enp5s0\n",
            )
            .command(
                "firewall-cmd --get-active-zones",
                true,
                "FedoraWorkstation\n  interfaces: enp5s0\n",
            )
            .command(
                "firewall-cmd --list-all --zone=FedoraWorkstation",
                true,
                listing,
            );
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Open
        );

        let traps = "\
public
  ports:
  rich rules:
\t# rule family=\"ipv4\" port port=\"39450\" protocol=\"udp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"udp\" reject
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39451\" protocol=\"tcp\" drop
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39452\" protocol=\"udp\" mark set=\"1\"
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450\" protocol=\"tcp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"394500\" protocol=\"udp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" source-port port=\"39451\" protocol=\"tcp\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" forward-port port=\"39452\" protocol=\"udp\" to-port=\"9999\" accept
\trule family=\"ipv6\" port port=\"39450\" protocol=\"udp\" accept
\trule family=\"ipv6\" port port=\"39451\" protocol=\"tcp\" accept
\trule family=\"ipv6\" port port=\"39452\" protocol=\"udp\" accept
";
        let sys = FakeSystem::new().command("firewall-cmd --list-all", true, traps);
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Missing(vec![39450, 39451, 39452])
        );

        // Rich rule with port range and extra modifiers (log before accept, limit after accept).
        let ranged = "\
public
  ports:
  rich rules:
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39450-39452\" protocol=\"udp\" log prefix=\"snailxr\" accept
\trule family=\"ipv4\" source address=\"192.168.1.0/24\" port port=\"39451\" protocol=\"tcp\" accept limit value=\"30/s\"
";
        let sys = FakeSystem::new().command("firewall-cmd --list-all", true, ranged);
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
    fn firewalld_generated_commands_roundtrip_through_parser() {
        let paths = paths();
        let lan: Ipv4Cidr = "192.168.1.0/24".parse().unwrap();
        let cmds = commands_in_zone(FirewallKind::Firewalld, &lan, Some("FedoraWorkstation"));
        assert_eq!(cmds.len(), 4);
        assert!(cmds[..3]
            .iter()
            .all(|c| c.contains("--zone=FedoraWorkstation")));
        assert!(cmds[3].ends_with("--reload"));

        let mut listing = String::from("FedoraWorkstation (active)\n  ports:\n  rich rules:\n");
        for cmd in &cmds[..3] {
            let start = cmd.find("--add-rich-rule='").unwrap() + "--add-rich-rule='".len();
            let rule = cmd[start..].strip_suffix('\'').unwrap();
            listing.push('\t');
            listing.push_str(rule);
            listing.push('\n');
        }
        let sys = FakeSystem::new()
            .command(
                "ip -o route show default",
                true,
                "default via 192.168.1.1 dev enp5s0\n",
            )
            .command(
                "firewall-cmd --get-active-zones",
                true,
                "FedoraWorkstation\n  interfaces: enp5s0\n",
            )
            .command(
                "firewall-cmd --list-all --zone=FedoraWorkstation",
                true,
                &listing,
            );
        assert_eq!(
            status(FirewallKind::Firewalld, &sys, &paths),
            PortState::Open
        );
    }

    #[test]
    fn ufw_rules_unreadable_is_unknown_and_parsing_is_strict() {
        let paths = paths();
        assert_eq!(
            status(FirewallKind::Ufw, &FakeSystem::new(), &paths),
            PortState::Unknown
        );

        let open = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "\
*filter
:ufw-user-input - [0:0]
### tuple ### allow udp 39450 0.0.0.0/0 any 192.168.1.0/24 in
-A ufw-user-input -p udp --dport 39450 -s 192.168.1.0/24 -j ACCEPT
-A ufw-user-input -p tcp --dport 39451 -s 192.168.1.0/24 -j ACCEPT
-A ufw-user-input -p udp --dport 39452 -s 192.168.1.0/24 -j ACCEPT
",
        );
        assert_eq!(status(FirewallKind::Ufw, &open, &paths), PortState::Open);

        let multiport = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "\
-A ufw-user-input -p udp -m multiport --dports 39450,39452 -j ACCEPT
-A ufw-user-input -p tcp --dport 39451 -j ACCEPT
",
        );
        assert_eq!(
            status(FirewallKind::Ufw, &multiport, &paths),
            PortState::Open
        );

        let ranged = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "\
-A ufw-user-input -p udp --dport 39450:39452 -j ACCEPT
-A ufw-user-input --protocol=tcp --dport=39451 --jump=ACCEPT
",
        );
        assert_eq!(status(FirewallKind::Ufw, &ranged, &paths), PortState::Open);

        let traps = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "\
# -A ufw-user-input -p udp --dport 39450 -j ACCEPT
-A ufw-user-input -p udp --dport 39450 -j DROP
-A ufw-user-input -p tcp --dport 39451 -j REJECT --reject-with tcp-reset
-A ufw-user-input -p udp --dport 39452 -j RETURN
-A ufw-user-input -p udp --dport 394501 -j ACCEPT
-A ufw-user-input -p tcp --dport 39450 -j ACCEPT
-A ufw-user-output -p udp --dport 39452 -j ACCEPT
-A ufw-user-input -p udp -m comment --comment \"-p udp --dport 39450 -j ACCEPT\" --dport 80 -j ACCEPT
-A ufw-user-input ! -p udp --dport 39452 -j ACCEPT
-A ufw-user-input -p udp ! --dport 39452 -j ACCEPT
",
        );
        assert_eq!(
            status(FirewallKind::Ufw, &traps, &paths),
            PortState::Missing(vec![39450, 39451, 39452])
        );

        let partial = FakeSystem::new().file(
            "/etc/ufw/user.rules",
            "\
-A ufw-user-input -p udp --dport 39450 -j ACCEPT
-A ufw-user-input -p udp --dport 39452 -j ACCEPT
",
        );
        assert_eq!(
            status(FirewallKind::Ufw, &partial, &paths),
            PortState::Missing(vec![39451])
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
        // Invalid zone names are dropped instead of reaching sudo commands.
        let injected = commands_in_zone(FirewallKind::Firewalld, &lan, Some("home;id"));
        assert!(injected.iter().all(|c| !c.contains("--zone=")));
    }
}
