//! IPv4 networks. A CIDR is pasted into `sudo` commands, so parsing is strict and the
//! only way to build one is through [`Ipv4Cidr::from_str`] or [`lan_from_ip_route`].

use std::fmt;
use std::str::FromStr;

/// An IPv4 network such as `192.168.1.0/24` (host bits are cleared).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ipv4Cidr {
    octets: [u8; 4],
    prefix: u8,
}

/// Why a CIDR was rejected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CidrError(pub String);

impl fmt::Display for CidrError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "invalid network '{}': expected like 192.168.1.0/24",
            self.0
        )
    }
}

impl std::error::Error for CidrError {}

fn parse_octets(text: &str) -> Option<[u8; 4]> {
    let mut octets = [0_u8; 4];
    let mut parts = text.split('.');
    for slot in &mut octets {
        let part = parts.next()?;
        if part.is_empty() || part.len() > 3 || !part.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        *slot = part.parse().ok()?;
    }
    parts.next().is_none().then_some(octets)
}

impl Ipv4Cidr {
    /// The network address.
    pub fn octets(&self) -> [u8; 4] {
        self.octets
    }

    /// Prefix length, 0..=32.
    pub fn prefix(&self) -> u8 {
        self.prefix
    }

    /// True for 10/8, 172.16/12 and 192.168/16 networks.
    pub fn is_private(&self) -> bool {
        match self.octets {
            [10, ..] => self.prefix >= 8,
            [172, second, ..] => (16..32).contains(&second) && self.prefix >= 12,
            [192, 168, ..] => self.prefix >= 16,
            _ => false,
        }
    }
}

impl FromStr for Ipv4Cidr {
    type Err = CidrError;

    fn from_str(text: &str) -> Result<Self, CidrError> {
        let bad = || CidrError(text.chars().take(40).collect());
        let (address, prefix) = text.split_once('/').ok_or_else(bad)?;
        let octets = parse_octets(address).ok_or_else(bad)?;
        if prefix.is_empty() || prefix.len() > 2 || !prefix.bytes().all(|b| b.is_ascii_digit()) {
            return Err(bad());
        }
        let prefix: u8 = prefix.parse().map_err(|_| bad())?;
        if prefix > 32 {
            return Err(bad());
        }
        let mask = if prefix == 0 {
            0
        } else {
            u32::MAX << (32 - prefix)
        };
        let network = (u32::from_be_bytes(octets) & mask).to_be_bytes();
        Ok(Self {
            octets: network,
            prefix,
        })
    }
}

impl fmt::Display for Ipv4Cidr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [a, b, c, d] = self.octets;
        write!(f, "{a}.{b}.{c}.{d}/{}", self.prefix)
    }
}

/// The local network and this PC's address on it, read from `ip -4 route` output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lan {
    /// The connected private network.
    pub network: Ipv4Cidr,
    /// This PC's address on it, when the route says.
    pub address: Option<String>,
    /// The interface.
    pub interface: String,
}

fn field<'a>(words: &[&'a str], name: &str) -> Option<&'a str> {
    words
        .iter()
        .position(|w| *w == name)
        .and_then(|i| words.get(i + 1))
        .copied()
}

fn is_virtual_or_tunnel_iface(name: &str) -> bool {
    name == "lo"
        || [
            "docker",
            "br-",
            "veth",
            "virbr",
            "podman",
            "waydroid",
            "wg",
            "tun",
            "tap",
            "tailscale",
            "zt",
            "cni",
            "flannel",
        ]
        .iter()
        .any(|prefix| name.starts_with(prefix))
}

/// Picks the private connected network of the lowest-metric non-virtual default
/// route's interface; falls back to the first non-virtual private connected
/// network (ignoring `linkdown`, VPN tunnels, Docker/Podman/libvirt bridges).
/// Returns `None` when there is none (never guesses).
pub fn lan_from_ip_route(output: &str) -> Option<Lan> {
    let lines: Vec<Vec<&str>> = output
        .lines()
        .map(|l| l.split_whitespace().collect::<Vec<&str>>())
        .filter(|w| !w.is_empty() && !w.contains(&"linkdown"))
        .collect();
    let default_dev = lines
        .iter()
        .filter(|w| w.first() == Some(&"default"))
        .filter_map(|w| {
            let dev = field(w, "dev")?;
            if is_virtual_or_tunnel_iface(dev) {
                return None;
            }
            let metric = field(w, "metric")
                .and_then(|m| m.parse::<u32>().ok())
                .unwrap_or(0);
            Some((metric, dev))
        })
        .min_by_key(|(metric, _)| *metric)
        .map(|(_, dev)| dev);
    let all: Vec<Lan> = lines
        .iter()
        .filter_map(|words| {
            let network: Ipv4Cidr = words.first()?.parse().ok()?;
            let iface = field(words, "dev").unwrap_or("");
            if iface == "lo" {
                return None;
            }
            (network.is_private()
                && words.contains(&"scope")
                && field(words, "scope") == Some("link"))
            .then(|| Lan {
                network,
                address: field(words, "src")
                    .filter(|a| parse_octets(a).is_some())
                    .map(str::to_owned),
                interface: iface.to_owned(),
            })
        })
        .collect();
    all.iter()
        .find(|lan| Some(lan.interface.as_str()) == default_dev)
        .or_else(|| {
            all.iter()
                .find(|lan| !is_virtual_or_tunnel_iface(&lan.interface))
        })
        .or_else(|| all.first())
        .cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_and_normalizes() {
        let cidr: Ipv4Cidr = "192.168.1.77/24".parse().unwrap();
        assert_eq!(cidr.to_string(), "192.168.1.0/24");
        assert!(cidr.is_private());
        assert_eq!(
            "10.1.2.3/8".parse::<Ipv4Cidr>().unwrap().to_string(),
            "10.0.0.0/8"
        );
        assert_eq!("0.0.0.0/0".parse::<Ipv4Cidr>().unwrap().prefix(), 0);
    }

    #[test]
    fn ignores_vpn_docker_and_linkdown_and_picks_lowest_metric() {
        let routes = "\
default dev wg0 scope link metric 10\n\
default via 192.168.50.1 dev wlan0 proto dhcp src 192.168.50.22 metric 600\n\
default via 192.168.1.1 dev eth0 proto dhcp src 192.168.1.44 metric 100\n\
172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1\n\
192.168.122.0/24 dev virbr0 proto kernel scope link src 192.168.122.1 linkdown\n\
192.168.50.0/24 dev wlan0 proto kernel scope link src 192.168.50.22 metric 600\n\
192.168.1.0/24 dev eth0 proto kernel scope link src 192.168.1.44 metric 100\n";
        let lan = lan_from_ip_route(routes).expect("physical LAN must be chosen");
        assert_eq!(lan.interface, "eth0");
        assert_eq!(lan.network.to_string(), "192.168.1.0/24");
    }

    #[test]
    fn rejects_everything_that_could_reach_a_shell() {
        for bad in [
            "",
            "192.168.1.0",
            "192.168.1.0/",
            "192.168.1.0/33",
            "192.168.1.0/+4",
            "192.168.1/24",
            "192.168.1.0.1/24",
            "256.1.1.1/24",
            "192.168.1.0/24; rm -rf ~",
            "192.168.1.0/24\n",
            " 192.168.1.0/24",
            "$(id)/24",
            "1.1.1.1/24 && true",
            "0x10.0.0.0/8",
        ] {
            assert!(bad.parse::<Ipv4Cidr>().is_err(), "{bad:?} must be rejected");
        }
    }

    #[test]
    fn privacy_classification() {
        for (text, private) in [
            ("10.0.0.0/8", true),
            ("172.16.0.0/12", true),
            ("172.31.5.0/24", true),
            ("172.32.0.0/16", false),
            ("192.168.0.0/16", true),
            ("169.254.0.0/16", false),
            ("8.8.8.0/24", false),
            ("10.0.0.0/7", false),
        ] {
            assert_eq!(
                text.parse::<Ipv4Cidr>().unwrap().is_private(),
                private,
                "{text}"
            );
        }
    }

    const ROUTE: &str = "\
default via 192.168.1.1 dev enp5s0 proto dhcp src 192.168.1.20 metric 100
172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1 linkdown
192.168.1.0/24 dev enp5s0 proto kernel scope link src 192.168.1.20 metric 100
169.254.0.0/16 dev enp5s0 scope link metric 1000
";

    #[test]
    fn picks_the_network_of_the_default_route() {
        let lan = lan_from_ip_route(ROUTE).unwrap();
        assert_eq!(lan.network.to_string(), "192.168.1.0/24");
        assert_eq!(lan.address.as_deref(), Some("192.168.1.20"));
        assert_eq!(lan.interface, "enp5s0");
    }

    #[test]
    fn falls_back_to_the_first_private_link_and_never_invents_one() {
        let only_docker = "172.17.0.0/16 dev docker0 proto kernel scope link src 172.17.0.1\n";
        assert_eq!(lan_from_ip_route(only_docker).unwrap().interface, "docker0");
        assert_eq!(lan_from_ip_route("default via 8.8.8.8 dev ppp0\n"), None);
        assert_eq!(lan_from_ip_route(""), None);
    }
}
