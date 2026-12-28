// SPDX-License-Identifier: GPL-3.0-or-later
//! Wifi details from the `iw` tool. Not every driver reports everything; what is missing is `None`.

use std::time::Duration;

use super::maths;
use super::system::System;

const TOOL_LIMIT: Duration = Duration::from_secs(2);

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Link {
    /// Full address of the access point. Only for comparing, never stored.
    bssid: Option<String>,
    pub ssid: Option<String>,
    pub signal_dbm: Option<f64>,
    pub freq_mhz: Option<u32>,
    pub rate_mbps: Option<f64>,
}

impl Link {
    /// Last two bytes of the access point address.
    pub fn access_point(&self) -> Option<String> {
        self.bssid.as_deref()?.get(12..17).map(str::to_string)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Counters {
    /// The part, for example repeated frames.
    part: u64,
    /// The whole it belongs to, for example all frames.
    whole: u64,
    /// Frequency of the channel, for counters that belong to one channel.
    channel_mhz: Option<u32>,
}

/// The state of the wifi at one moment.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub link: Link,
    frames: Option<Counters>,
}

pub fn snapshot(system: &System, interface: &str) -> Snapshot {
    let mut link = iw(system, interface, &["link"])
        .map(|t| parse_link(&t))
        .unwrap_or_default();
    if link.ssid.is_none() {
        link.ssid = network_manager_ssid(system, interface);
    }
    let frames = iw(system, interface, &["station", "dump"]).and_then(|t| parse_station(&t));
    Snapshot { link, frames }
}

pub fn width_mhz(system: &System, interface: &str) -> Option<u32> {
    parse_width(&iw(system, interface, &["info"])?)
}

pub fn power_save(system: &System, interface: &str) -> Option<bool> {
    parse_power_save(&iw(system, interface, &["get", "power_save"])?)
}

/// Busy and total listening time on the channel in use.
pub fn channel_use(system: &System, interface: &str) -> Option<Counters> {
    parse_survey(&iw(system, interface, &["survey", "dump"])?)
}

fn iw(system: &System, interface: &str, command: &[&str]) -> Option<String> {
    system.ask("iw", &[&["dev", interface], command].concat(), TOOL_LIMIT)
}

fn network_manager_ssid(system: &System, interface: &str) -> Option<String> {
    let args = [
        "-t",
        "-f",
        "ACTIVE,SSID",
        "dev",
        "wifi",
        "list",
        "ifname",
        interface,
    ];
    let args = [&args[..], &["--rescan", "no"]].concat();
    parse_nmcli(&system.ask("nmcli", &args, TOOL_LIMIT)?)
}

pub fn roamed(before: &Link, after: &Link) -> Option<bool> {
    Some(before.bssid.as_ref()? != after.bssid.as_ref()?)
}

/// Frames sent again between two moments. Another access point starts its own counters.
pub fn retry_pct(before: &Snapshot, after: &Snapshot) -> Option<f64> {
    if roamed(&before.link, &after.link)? {
        return None;
    }
    share_pct(before.frames, after.frames)
}

/// Growth of the part in percent of the growth of the whole.
/// `None` when nothing was counted, the counters started again or belong to two channels.
pub fn share_pct(before: Option<Counters>, after: Option<Counters>) -> Option<f64> {
    let (before, after) = (before?, after?);
    if before.channel_mhz != after.channel_mhz {
        return None;
    }
    let part = after.part.checked_sub(before.part)?;
    let whole = after.whole.checked_sub(before.whole)?;
    (whole > 0).then(|| (part as f64 / whole as f64 * 100.0).min(100.0))
}

fn parse_link(text: &str) -> Link {
    let value = |key: &str| text.lines().find_map(|l| l.trim_start().strip_prefix(key));
    let number = |key: &str| value(key).and_then(first_number);
    Link {
        bssid: value("Connected to ")
            .and_then(|v| v.split_whitespace().next())
            .filter(|v| v.len() == 17 && v.is_ascii())
            .map(str::to_lowercase),
        ssid: value("SSID: ").and_then(unescape_ssid),
        signal_dbm: number("signal: "),
        freq_mhz: number("freq: ").map(|v| v as u32),
        rate_mbps: number("tx bitrate: ").or_else(|| number("rx bitrate: ")),
    }
}

fn first_number(text: &str) -> Option<f64> {
    maths::parse(text.split_whitespace().next()?)
}

/// `iw` prints every byte that is not plain ASCII as `\xNN`, also a backslash.
fn unescape_ssid(text: &str) -> Option<String> {
    let mut bytes = Vec::with_capacity(text.len());
    let mut rest = text.as_bytes();
    while let Some((&first, tail)) = rest.split_first() {
        let escaped = (first == b'\\' && tail.first() == Some(&b'x'))
            .then(|| std::str::from_utf8(tail.get(1..3)?).ok())
            .flatten()
            .and_then(|hex| u8::from_str_radix(hex, 16).ok());
        bytes.push(escaped.unwrap_or(first));
        rest = if escaped.is_some() { &tail[3..] } else { tail };
    }
    // A hidden network has an empty name or one of zero bytes.
    let hidden = bytes.iter().all(|b| *b == 0);
    (!hidden).then(|| String::from_utf8_lossy(&bytes).into_owned())
}

/// Lines such as `yes:My\:Net`: a backslash protects `:` and `\`.
fn parse_nmcli(text: &str) -> Option<String> {
    let name = text.lines().find_map(|l| l.strip_prefix("yes:"))?;
    let mut ssid = String::new();
    let mut chars = name.chars();
    while let Some(c) = chars.next() {
        ssid.push(if c == '\\' { chars.next()? } else { c });
    }
    (!ssid.is_empty()).then_some(ssid)
}

fn parse_width(text: &str) -> Option<u32> {
    let line = text
        .lines()
        .map(str::trim_start)
        .find(|l| l.starts_with("channel "))?;
    let (_, width) = line.split_once("width: ")?;
    width.split_whitespace().next()?.parse().ok()
}

fn parse_power_save(text: &str) -> Option<bool> {
    match text.trim().strip_prefix("Power save: ")? {
        "on" => Some(true),
        "off" => Some(false),
        _ => None,
    }
}

fn parse_station(text: &str) -> Option<Counters> {
    let count = |key: &str| {
        let value = text
            .lines()
            .find_map(|l| l.trim_start().strip_prefix(key))?;
        value.trim().parse().ok()
    };
    Some(Counters {
        part: count("tx retries:")?,
        whole: count("tx packets:")?,
        channel_mhz: None,
    })
}

fn parse_survey(text: &str) -> Option<Counters> {
    let block = text
        .split("Survey data from")
        .find(|b| b.contains("[in use]"))?;
    let number = |key: &str| -> Option<u64> {
        let value = block
            .lines()
            .find_map(|l| l.trim_start().strip_prefix(key))?;
        first_number(value).map(|v| v as u64)
    };
    Some(Counters {
        part: number("channel busy time:")?,
        whole: number("channel active time:")?,
        channel_mhz: Some(u32::try_from(number("frequency:")?).ok()?),
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;

    const LINK: &str = "Connected to 02:00:5E:00:A1:B2 (on wlp0s20f3)
\tSSID: Caf\\xc3\\xa9: 5\\x5c6 signal: 1\\x20
\tfreq: 2462.0
\tRX: 30547117 bytes (34719 packets)
\tsignal: -59 [-61, -63] dBm
\trx bitrate: 206.4 MBit/s 40MHz HE-MCS 4 HE-NSS 2 HE-GI 0 HE-DCM 0
\ttx bitrate: 219.3 MBit/s 40MHz HE-MCS 10 HE-NSS 1 HE-GI 2 HE-DCM 0
";

    #[test]
    fn reads_the_link_with_an_odd_name() {
        let link = parse_link(LINK);
        assert_eq!(link.ssid.as_deref(), Some("Café: 5\\6 signal: 1 "));
        assert_eq!(link.signal_dbm, Some(-59.0));
        assert_eq!(link.freq_mhz, Some(2462));
        assert_eq!(link.rate_mbps, Some(219.3));
        assert_eq!(link.access_point().as_deref(), Some("a1:b2"));
    }

    #[test]
    fn a_damaged_address_is_no_access_point() {
        // The last one has 17 bytes, but not 17 characters.
        for address in [
            "",
            "02:00:5e:00:a1",
            "02:00:5e:00:a1:b2:c3",
            "02:00:5e:00:a1:é",
        ] {
            let link = parse_link(&format!("Connected to {address} (on wlan0)\n"));
            assert_eq!(link.access_point(), None, "{address}");
            assert_eq!(roamed(&link, &parse_link(LINK)), None, "{address}");
        }
    }

    #[test]
    fn the_name_from_the_driver_comes_first() {
        let never = AtomicBool::new(false);
        let snapshot = |link: &'static str| {
            let system = System::fake(Path::new("/none"), &never, move |program, args| {
                match (program, args) {
                    ("iw", [.., "link"]) => Some(link.into()),
                    ("nmcli", _) => Some("yes:Older name\n".into()),
                    _ => None,
                }
            });
            super::snapshot(&system, "wlan0").link.ssid
        };
        assert_eq!(snapshot(LINK).as_deref(), Some("Café: 5\\6 signal: 1 "));
        assert_eq!(
            snapshot("Connected to 02:00:5e:00:a1:b2 (on wlan0)\n").as_deref(),
            Some("Older name")
        );
    }

    #[test]
    fn no_connection_or_hidden_name() {
        assert_eq!(parse_link("Not connected.\n"), Link::default());
        assert_eq!(unescape_ssid("\\x00\\x00"), None);
        assert_eq!(unescape_ssid(""), None);
        assert_eq!(unescape_ssid("a\\x"), Some("a\\x".into()));
        assert_eq!(unescape_ssid("a\\xé"), Some("a\\xé".into()));
    }

    #[test]
    fn reads_nmcli_names() {
        assert_eq!(
            parse_nmcli("no:Other\nyes:My\\: Net\\\\1\n"),
            Some("My: Net\\1".into())
        );
        assert_eq!(parse_nmcli("no:yes\n"), None);
        assert_eq!(parse_nmcli("yes:\n"), None);
    }

    #[test]
    fn reads_width_and_power_save() {
        let info = "Interface wlan0\n\tssid channel 1, width: 80 MHz\n\
            \tchannel 11 (2462 MHz), width: 40 MHz, center1: 2452 MHz\n";
        assert_eq!(parse_width(info), Some(40));
        assert_eq!(parse_width("Interface wlan0\n"), None);
        assert_eq!(parse_power_save("Power save: on\n"), Some(true));
        assert_eq!(parse_power_save("Power save: off\n"), Some(false));
        assert_eq!(parse_power_save(""), None);
        assert_eq!(parse_power_save("Power save: maybe\n"), None);
    }

    fn snapshot_with(bssid: &str, part: u64, whole: u64) -> Snapshot {
        let link = Link {
            bssid: Some(bssid.into()),
            ..Link::default()
        };
        Snapshot {
            link,
            frames: Some(Counters {
                part,
                whole,
                channel_mhz: None,
            }),
        }
    }

    #[test]
    fn retries_are_the_growth_of_the_counters() {
        let text =
            "Station 02:00:5e:00:a1:b2 (on wlan0)\n\ttx packets:\t23234\n\ttx retries:\t4111\n";
        assert_eq!(
            parse_station(text),
            Some(Counters {
                part: 4111,
                whole: 23234,
                channel_mhz: None
            })
        );
        let before = snapshot_with("a", 100, 1000);
        assert_eq!(
            retry_pct(&before, &snapshot_with("a", 150, 1200)),
            Some(25.0)
        );
        assert_eq!(
            retry_pct(&before, &snapshot_with("a", 900, 1200)),
            Some(100.0)
        );
        assert_eq!(retry_pct(&before, &snapshot_with("a", 5, 1200)), None);
        assert_eq!(retry_pct(&before, &snapshot_with("a", 100, 1000)), None);
        assert_eq!(retry_pct(&before, &snapshot_with("b", 150, 1200)), None);
    }

    #[test]
    fn roaming_needs_both_addresses() {
        let (a, b) = (snapshot_with("a", 0, 0).link, snapshot_with("b", 0, 0).link);
        assert_eq!(roamed(&a, &b), Some(true));
        assert_eq!(roamed(&a, &a), Some(false));
        assert_eq!(roamed(&a, &Link::default()), None);
    }

    #[test]
    fn survey_uses_the_channel_in_use() {
        let text = "Survey data from wlan0\n\tfrequency:\t\t\t2412 MHz\n\
            \tchannel active time:\t\t50 ms\n\tchannel busy time:\t\t9 ms\n\
            Survey data from wlan0\n\tfrequency:\t\t\t2462 MHz [in use]\n\
            \tchannel active time:\t\t1000 ms\n\tchannel busy time:\t\t300 ms\n";
        assert_eq!(
            parse_survey(text),
            Some(Counters {
                part: 300,
                whole: 1000,
                channel_mhz: Some(2462)
            })
        );
        assert_eq!(parse_survey(""), None);
    }

    #[test]
    fn channel_use_needs_the_same_channel() {
        let survey = |mhz, active, busy| {
            parse_survey(&format!(
                "Survey data from wlan0\n\tfrequency:\t\t\t{mhz} MHz [in use]\n\
                \tchannel active time:\t\t{active} ms\n\tchannel busy time:\t\t{busy} ms\n"
            ))
        };
        let before = survey("5180", 1000, 300);
        assert_eq!(share_pct(before, survey("5180", 2000, 550)), Some(25.0));
        // Another access point: the counters of its channel have nothing to do with the first.
        assert_eq!(share_pct(before, survey("5500", 5000, 4000)), None);
        assert_eq!(survey("?", 1000, 300), None, "an unknown channel");
        // As in the output for the link: some versions print a decimal place.
        assert_eq!(survey("5180.0", 1000, 300), before);
    }
}
