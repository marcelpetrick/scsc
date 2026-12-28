// SPDX-License-Identifier: GPL-3.0-or-later
//! Finds the first public router after the own one: the edge of the provider's network.

use std::net::{IpAddr, Ipv4Addr};
use std::thread;
use std::time::Duration;

use super::system::{System, gather};

const MAX_HOPS: u8 = 8;

/// Packets with a small hop limit die on the way, and the router where that happens reports
/// itself. All limits are tried at once. The address stays in memory: never store or print it.
pub fn find(
    system: &System,
    target: IpAddr,
    gateway_known: bool,
    limit: Duration,
) -> Option<IpAddr> {
    // The first hop is the own router. It can have a public address, with IPv6 it mostly does.
    let first = if gateway_known { 2 } else { 1 };
    let target = target.to_string();
    let hops: Vec<Option<IpAddr>> = thread::scope(|scope| {
        let threads: Vec<_> = (first..=MAX_HOPS)
            .map(|hops| {
                let target = &target;
                thread::Builder::new()
                    .spawn_scoped(scope, move || router_at(system, target, hops, limit))
            })
            .collect();
        threads.into_iter().map(gather).collect()
    });
    first_public(&hops)
}

fn router_at(system: &System, target: &str, hops: u8, limit: Duration) -> Option<IpAddr> {
    let hops = hops.to_string();
    let args = ["-n", "-c", "1", "-t", &hops, "-W", "1", target];
    parse_router(&system.ask("ping", &args, limit)?)
}

fn first_public(hops: &[Option<IpAddr>]) -> Option<IpAddr> {
    hops.iter().flatten().copied().find(is_public)
}

/// From a line such as "From 192.0.2.1 icmp_seq=1 Time to live exceeded".
fn parse_router(text: &str) -> Option<IpAddr> {
    let line = text.lines().find(|l| {
        l.starts_with("From ") && (l.contains("Time to live exceeded") || l.contains("Hop limit"))
    })?;
    let word = line.split_whitespace().nth(1)?;
    word.strip_suffix(':')
        .unwrap_or(word)
        .split('%')
        .next()?
        .parse()
        .ok()
}

fn is_public(address: &IpAddr) -> bool {
    match address {
        IpAddr::V4(a) => {
            let first = a.octets()[0];
            let special =
                a.is_private() || a.is_link_local() || a.is_loopback() || is_carrier_nat(*a);
            !special && first != 0 && first < 224
        }
        // 2000::/3 holds all public addresses.
        IpAddr::V6(a) => a.segments()[0] >> 13 == 1,
    }
}

/// 100.64.0.0/10, used inside provider networks.
fn is_carrier_nat(a: Ipv4Addr) -> bool {
    a.octets()[0] == 100 && a.octets()[1] >> 6 == 1
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn reads_the_router() {
        let text = "PING 1.1.1.1 (1.1.1.1) 56(84) bytes of data.\nFrom 192.0.2.9 icmp_seq=1 Time to live exceeded\n";
        assert_eq!(parse_router(text), Some("192.0.2.9".parse().unwrap()));
        let v6 = "From 2001:db8::1 icmp_seq=1 Time exceeded: Hop limit\n";
        assert_eq!(parse_router(v6), Some("2001:db8::1".parse().unwrap()));
        assert_eq!(
            parse_router("From 192.0.2.9 icmp_seq=1 Destination Host Unreachable\n"),
            None
        );
        assert_eq!(
            parse_router("64 bytes from 1.1.1.1: icmp_seq=1 ttl=57 time=9 ms\n"),
            None
        );
    }

    #[test]
    fn first_public_router_wins() {
        let hops = [
            "192.168.0.1",
            "10.0.0.1",
            "172.16.3.4",
            "100.64.0.1",
            "100.127.9.9",
            "169.254.1.1",
            "127.0.0.1",
            "0.1.2.3",
            "224.0.0.1",
        ];
        let mut hops: Vec<Option<IpAddr>> = hops.iter().map(|a| a.parse().ok()).collect();
        assert_eq!(first_public(&hops), None);
        let public: IpAddr = "100.128.0.1".parse().unwrap();
        hops.extend([None, Some(public), "8.8.8.8".parse().ok()]);
        assert_eq!(first_public(&hops), Some(public));
    }

    #[test]
    fn own_router_never_counts_as_the_provider() {
        let never = AtomicBool::new(false);
        let system = System::fake(Path::new("/"), &never, |_, args| {
            // Hop limit 1 is a public own router, as usual with IPv6; 3 stays silent.
            let router = match args[4] {
                "1" => "2a02::1",
                "2" => "fd00::2",
                "3" => return None,
                _ => "2a02::4",
            };
            Some(format!(
                "From {router} icmp_seq=1 Time exceeded: Hop limit\n"
            ))
        });
        let target = "2606:4700::1".parse().unwrap();
        let find = |known| find(&system, target, known, Duration::from_secs(1));
        assert_eq!(find(true), "2a02::4".parse().ok());
        assert_eq!(
            find(false),
            "2a02::1".parse().ok(),
            "without a router the first hop counts"
        );
    }

    #[test]
    fn ipv6_ranges() {
        for (address, public) in [
            ("fe80::1", false),
            ("fd00::1", false),
            ("2a02:8100::1", true),
            ("::1", false),
        ] {
            assert_eq!(is_public(&address.parse().unwrap()), public, "{address}");
        }
    }
}
