// SPDX-License-Identifier: GPL-3.0-or-later
//! Which interface carries the internet traffic, and what kind it is.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

use scsc_core::ConnType;
use serde::Deserialize;

use super::maths;
use super::system::System;

/// Short, because the every-minute watch asks up to twice before it can ping.
pub const TOOL_LIMIT: Duration = Duration::from_millis(500);

/// Well-known addresses in the internet, the same service for IPv4 and IPv6.
pub const INTERNET_V4: Ipv4Addr = Ipv4Addr::new(1, 1, 1, 1);
pub const INTERNET_V6: Ipv6Addr = Ipv6Addr::new(0x2606, 0x4700, 0x4700, 0, 0, 0, 0, 0x1111);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Route {
    pub dev: String,
    /// There is no IPv4 route, so only IPv6 addresses can be reached.
    pub ipv6_only: bool,
    pub gateway: Option<IpAddr>,
    metric: u32,
}

impl Route {
    pub fn gateway_target(&self) -> Option<String> {
        self.gateway.map(|address| ping_target(address, &self.dev))
    }
}

/// A link-local IPv6 address is only complete with its interface.
pub fn ping_target(address: IpAddr, dev: &str) -> String {
    match address {
        IpAddr::V6(a) if a.is_unicast_link_local() => format!("{a}%{dev}"),
        _ => address.to_string(),
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Connection {
    pub conn_type: ConnType,
    pub interface: String,
    /// The real interface below a VPN; otherwise the same as `interface`.
    pub lower: String,
    pub gateway: Option<IpAddr>,
    pub vpn_active: bool,
}

/// `None` when there is no default route.
pub fn connection(system: &System) -> Option<Connection> {
    let route = default_route(system)?;
    // Some VPNs keep the normal default route and win by more exact routes or by rules.
    // Asking for the route to a public address shows them. This sends nothing.
    let target = if route.ipv6_only {
        INTERNET_V6.to_string()
    } else {
        INTERNET_V4.to_string()
    };
    let used = ip(system, &["-j", "route", "get", &target])
        .and_then(|text| best_route(&text))
        .map(|r| r.dev)
        .filter(|dev| classify(system, dev) == ConnType::Vpn);
    let interface = used.unwrap_or_else(|| route.dev.clone());
    let conn_type = classify(system, &interface);
    Some(Connection {
        conn_type,
        interface,
        lower: route.dev,
        gateway: route.gateway,
        vpn_active: conn_type == ConnType::Vpn,
    })
}

pub fn default_route(system: &System) -> Option<Route> {
    ip(system, &["-j", "route", "show", "default"])
        .and_then(|text| best_route(&text))
        .or_else(|| proc_route(&system.read("proc/net/route")?))
        .or_else(|| {
            let route = best_route(&ip(system, &["-j", "-6", "route", "show", "default"])?)?;
            Some(Route {
                ipv6_only: true,
                ..route
            })
        })
}

fn ip(system: &System, args: &[&str]) -> Option<String> {
    system.ask("ip", args, TOOL_LIMIT)
}

#[derive(Deserialize)]
struct IpRoute {
    dev: Option<String>,
    gateway: Option<IpAddr>,
    #[serde(default)]
    metric: u32,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    nexthops: Vec<NextHop>,
}

#[derive(Deserialize)]
struct NextHop {
    dev: Option<String>,
    gateway: Option<IpAddr>,
}

/// The usable route with the lowest metric from the JSON output of `ip route`.
fn best_route(json: &str) -> Option<Route> {
    let routes: Vec<IpRoute> = serde_json::from_str(json).ok()?;
    routes
        .into_iter()
        .filter(|r| !r.flags.iter().any(|f| f == "linkdown" || f == "dead"))
        .filter_map(|r| {
            let hop = r.nexthops.into_iter().next();
            let (dev, gateway) = match (r.dev, hop) {
                (Some(dev), _) => (dev, r.gateway),
                (None, Some(hop)) => (hop.dev?, hop.gateway),
                (None, None) => return None,
            };
            Some(Route {
                dev,
                ipv6_only: false,
                gateway,
                metric: r.metric,
            })
        })
        .min_by_key(|r| r.metric)
}

/// The default route from `/proc/net/route`, for systems without the `ip` tool.
fn proc_route(text: &str) -> Option<Route> {
    const UP: u32 = 1;
    const REJECT: u32 = 0x200;
    text.lines()
        .skip(1)
        .filter_map(|line| {
            let f: Vec<&str> = line.split_whitespace().collect();
            let hex = |i: usize| u32::from_str_radix(f.get(i)?, 16).ok();
            let usable = hex(1)? == 0 && hex(7)? == 0 && hex(3)? & (UP | REJECT) == UP;
            // The kernel prints the address bytes in memory order.
            let gateway = Ipv4Addr::from(hex(2)?.swap_bytes());
            usable.then_some(Route {
                dev: (*f.first()?).to_string(),
                ipv6_only: false,
                gateway: (!gateway.is_unspecified()).then_some(IpAddr::V4(gateway)),
                metric: f.get(6)?.parse().ok()?,
            })
        })
        .min_by_key(|r| r.metric)
}

/// Kind of an interface from its directory below `/sys/class/net`.
fn classify(system: &System, name: &str) -> ConnType {
    const ETHERNET: &str = "1";
    const NO_LINK_LAYER: &str = "65534";
    let read = |file: &str| {
        system
            .read(&format!("sys/class/net/{name}/{file}"))
            .unwrap_or_default()
    };
    let has = |entry: &str| system.exists(&format!("sys/class/net/{name}{entry}"));
    let uevent = read("uevent");
    let devtype = uevent
        .lines()
        .find_map(|l| l.strip_prefix("DEVTYPE="))
        .unwrap_or("");
    let arp_type = read("type");
    let starts = |names: &[&str]| names.iter().any(|n| name.starts_with(n));

    if starts(&["wwan", "wwp"]) || devtype == "wwan" {
        ConnType::Cellular
    } else if has("/wireless") {
        ConnType::Wifi
    } else if starts(&["docker", "br-", "veth", "virbr"])
        || matches!(devtype, "bridge" | "vlan" | "bond" | "macvlan" | "team")
    {
        ConnType::Other
    } else if starts(&["tun", "tap", "wg", "ppp"]) || arp_type.trim() == NO_LINK_LAYER {
        ConnType::Vpn
    } else if !has("") {
        ConnType::Other
    } else if !has("/device") {
        ConnType::Vpn
    } else if arp_type.trim() == ETHERNET {
        ConnType::Ethernet
    } else {
        ConnType::Other
    }
}

pub fn is_wifi(system: &System, interface: &str) -> bool {
    classify(system, interface) == ConnType::Wifi
}

/// Link rate of a cable connection. The kernel says -1 when it does not know.
pub fn cable_speed(system: &System, interface: &str) -> Option<f64> {
    parse_speed(&system.read(&format!("sys/class/net/{interface}/speed"))?)
}

fn parse_speed(text: &str) -> Option<f64> {
    maths::parse(text.trim()).filter(|v| *v > 0.0)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;

    static NEVER: AtomicBool = AtomicBool::new(false);

    #[test]
    fn lowest_metric_wins() {
        let json = r#"[{"dst":"default","gateway":"192.168.0.1","dev":"wlp0s20f3","metric":600,"flags":[]},
            {"dst":"default","gateway":"10.0.0.1","dev":"enp3s0","metric":100,"flags":["onlink"]},
            {"dst":"default","gateway":"10.0.9.1","dev":"enp4s0","metric":50,"flags":["linkdown"]},
            {"dst":"default","gateway":"10.0.8.1","dev":"enp5s0","metric":20,"flags":["dead"]}]"#;
        let route = best_route(json).unwrap();
        assert_eq!(route.dev, "enp3s0");
        assert_eq!(route.gateway, Some("10.0.0.1".parse().unwrap()));
    }

    #[test]
    fn missing_metric_means_zero_and_multipath_works() {
        let json = r#"[{"dst":"default","dev":"wlan0","metric":600},
            {"dst":"default","nexthops":[{"gateway":"10.1.1.1","dev":"eth7","weight":1}]}]"#;
        assert_eq!(best_route(json).unwrap().dev, "eth7");
    }

    #[test]
    fn no_route_or_broken_text_is_none() {
        assert_eq!(best_route("[]"), None);
        assert_eq!(best_route(""), None);
        assert_eq!(best_route("[{\"dst\":\"default\"}]"), None);
    }

    #[test]
    fn reads_proc_route() {
        let text = "Iface\tDestination\tGateway \tFlags\tRefCnt\tUse\tMetric\tMask\t\tMTU\tWindow\tIRTT\n\
            docker0\t000011AC\t00000000\t0001\t0\t0\t0\t0000FFFF\t0\t0\t0\n\
            bad0\t00000000\t00000000\t0200\t0\t0\t0\t00000000\t0\t0\t0\n\
            wlp0s20f3\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n";
        let route = proc_route(text).unwrap();
        assert_eq!(route.dev, "wlp0s20f3");
        assert_eq!(route.gateway, Some("192.168.0.1".parse().unwrap()));
        assert_eq!(proc_route("Iface\n"), None);
    }

    #[test]
    fn half_of_all_addresses_is_no_default_route() {
        // Some VPNs add 0.0.0.0/1 and 128.0.0.0/1 beside the default route.
        let text = "Iface\n\
            tun0\t00000000\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0\n\
            tun0\t00000080\t0100080A\t0003\t0\t0\t0\t00000080\t0\t0\t0\n\
            eth0\t00000000\t0100A8C0\t0003\t0\t0\t600\t00000000\t0\t0\t0\n";
        assert_eq!(proc_route(text).unwrap().dev, "eth0");
    }

    fn interface(root: &Path, name: &str, arp_type: &str, uevent: &str, entries: &[&str]) {
        let dir = root.join("sys/class/net").join(name);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("type"), format!("{arp_type}\n")).unwrap();
        fs::write(dir.join("uevent"), uevent).unwrap();
        for entry in entries {
            fs::create_dir(dir.join(entry)).unwrap();
        }
    }

    #[test]
    fn classifies_interfaces() {
        let root = tempfile::tempdir().unwrap();
        let sys = root.path();
        let system = System::fake(sys, &NEVER, |_, _| None);
        interface(
            sys,
            "wlp0s20f3",
            "1",
            "DEVTYPE=wlan\n",
            &["wireless", "device"],
        );
        interface(sys, "enp3s0", "1", "INTERFACE=enp3s0\n", &["device"]);
        interface(sys, "docker0", "1", "DEVTYPE=bridge\n", &[]);
        interface(sys, "br-00b9b61fd647", "1", "DEVTYPE=bridge\n", &[]);
        interface(sys, "lan-bridge", "1", "DEVTYPE=bridge\n", &[]);
        interface(sys, "vethaadd944", "1", "", &[]);
        interface(sys, "wwan0", "65534", "DEVTYPE=wwan\n", &["device"]);
        interface(sys, "modem", "65534", "DEVTYPE=wwan\n", &["device"]);
        interface(sys, "tun0", "65534", "", &[]);
        interface(sys, "tap0", "1", "", &[]);
        interface(sys, "home", "65534", "DEVTYPE=wireguard\n", &[]);
        interface(sys, "dummy0", "1", "", &[]);
        interface(sys, "can0", "280", "", &["device"]);
        for (name, expected) in [
            ("wlp0s20f3", ConnType::Wifi),
            ("enp3s0", ConnType::Ethernet),
            ("docker0", ConnType::Other),
            ("br-00b9b61fd647", ConnType::Other),
            ("lan-bridge", ConnType::Other),
            ("vethaadd944", ConnType::Other),
            ("wwan0", ConnType::Cellular),
            ("modem", ConnType::Cellular),
            ("tun0", ConnType::Vpn),
            ("tap0", ConnType::Vpn),
            ("home", ConnType::Vpn),
            ("dummy0", ConnType::Vpn),
            ("can0", ConnType::Other),
            ("gone0", ConnType::Other),
        ] {
            assert_eq!(classify(&system, name), expected, "{name}");
        }
    }

    const DEFAULT: &str =
        r#"[{"dst":"default","gateway":"192.168.0.1","dev":"wlan0","metric":600}]"#;

    #[test]
    fn a_vpn_beside_the_default_route_is_found() {
        let root = tempfile::tempdir().unwrap();
        interface(
            root.path(),
            "wlan0",
            "1",
            "DEVTYPE=wlan\n",
            &["wireless", "device"],
        );
        interface(root.path(), "wg0", "65534", "DEVTYPE=wireguard\n", &[]);
        for (used, conn_type, interface) in [
            ("wg0", ConnType::Vpn, "wg0"),
            ("wlan0", ConnType::Wifi, "wlan0"),
            ("docker0", ConnType::Wifi, "wlan0"),
        ] {
            let system = System::fake(root.path(), &NEVER, |_, args| {
                let get = format!(r#"[{{"dst":"1.1.1.1","dev":"{used}"}}]"#);
                Some(if args.contains(&"get") {
                    get
                } else {
                    DEFAULT.into()
                })
            });
            let found = connection(&system).unwrap();
            assert_eq!(
                (found.conn_type, found.interface.as_str()),
                (conn_type, interface)
            );
            assert_eq!(found.vpn_active, conn_type == ConnType::Vpn);
            assert_eq!(found.lower, "wlan0");
        }
    }

    #[test]
    fn falls_back_to_proc_and_then_to_ipv6() {
        let root = tempfile::tempdir().unwrap();
        let v6 = |_: &str, args: &[&str]| {
            args.contains(&"-6")
                .then(|| DEFAULT.replace("wlan0", "six0"))
        };
        let system = System::fake(root.path(), &NEVER, v6);
        let route = default_route(&system).unwrap();
        assert_eq!((route.dev.as_str(), route.ipv6_only), ("six0", true));
        fs::create_dir_all(root.path().join("proc/net")).unwrap();
        let line = "Iface\neth0\t00000000\t0100A8C0\t0003\t0\t0\t0\t00000000\n";
        fs::write(root.path().join("proc/net/route"), line).unwrap();
        let route = default_route(&system).unwrap();
        assert_eq!((route.dev.as_str(), route.ipv6_only), ("eth0", false));
        assert_eq!(
            connection(&System::fake(&root.path().join("x"), &NEVER, |_, _| None)),
            None
        );
    }

    #[test]
    fn an_ipv6_only_network_is_asked_for_an_ipv6_route() {
        let root = tempfile::tempdir().unwrap();
        let device = root.path().join("sys/class/net/tun0");
        fs::create_dir_all(&device).unwrap();
        fs::write(device.join("type"), "65534\n").unwrap();
        let never = AtomicBool::new(false);
        let system = System::fake(root.path(), &never, |_, args| match args {
            ["-j", "-6", ..] => Some(r#"[{"dst":"default","dev":"eth0"}]"#.into()),
            [.., "2606:4700:4700::1111"] => Some(r#"[{"dst":"x","dev":"tun0"}]"#.into()),
            _ => None,
        });
        let connection = connection(&system).unwrap();
        assert_eq!(
            (connection.interface.as_str(), connection.vpn_active),
            ("tun0", true)
        );
    }

    #[test]
    fn link_local_gateway_needs_the_interface() {
        assert_eq!(
            ping_target("fe80::1".parse().unwrap(), "wlan0"),
            "fe80::1%wlan0"
        );
        assert_eq!(
            ping_target("2001:db8::1".parse().unwrap(), "wlan0"),
            "2001:db8::1"
        );
        assert_eq!(
            ping_target("192.168.0.1".parse().unwrap(), "wlan0"),
            "192.168.0.1"
        );
    }

    #[test]
    fn unknown_cable_speed_is_none() {
        assert_eq!(parse_speed("1000\n"), Some(1000.0));
        assert_eq!(parse_speed("-1\n"), None);
        assert_eq!(parse_speed(""), None);
        assert_eq!(parse_speed("inf"), None);
    }
}
