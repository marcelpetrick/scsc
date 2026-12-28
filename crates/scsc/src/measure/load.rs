// SPDX-License-Identifier: GPL-3.0-or-later
//! What the computer was doing: load just before the test, and network trouble during it.

use std::time::{Duration, Instant};

use scsc_core::Computer;

use super::maths;
use super::system::System;

const WINDOW: Duration = Duration::from_secs(1);

const MAX_CPU_PCT: f64 = 70.0;
const MAX_LOAD_PER_CPU: f64 = 1.0;
const MAX_MEM_PCT: f64 = 92.0;
/// As many tasks again as there are processors.
const MAX_WAITING_PER_CPU: f64 = 1.0;
const MAX_MEM_WAIT_PCT: f64 = 5.0;
const MAX_BACKGROUND_MBPS: f64 = 5.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Load {
    pub computer: Computer,
    pub load1: Option<f64>,
    pub cpu_count: Option<u32>,
    pub rx_mbps: Option<f64>,
    pub tx_mbps: Option<f64>,
}

/// Watches the computer for about a second. Call it before causing any traffic.
pub fn observe(system: &System, interface: &str) -> Load {
    let read = |path: &str| system.read(path).unwrap_or_default();
    let count = |name: &str| statistic(system, interface, name);
    let traffic = || (count("rx_bytes"), count("tx_bytes"));

    let (begin, stat, bytes) = (Instant::now(), read("proc/stat"), traffic());
    system.sleep(WINDOW);
    let (stat_end, bytes_end, time) = (read("proc/stat"), traffic(), begin.elapsed());

    let mut computer = computer(system, &stat, &stat_end, "avg10=");
    // The lower of both readings: a crowd that is gone after a second is no busy computer.
    computer.tasks_waiting = computer
        .tasks_waiting
        .zip(tasks_waiting(&stat))
        .map(|(end, begin)| end.min(begin));
    Load {
        computer,
        load1: read("proc/loadavg")
            .split_whitespace()
            .next()
            .and_then(maths::parse),
        cpu_count: cpu_count(&stat),
        rx_mbps: rate_mbps(bytes.0, bytes_end.0, time),
        tx_mbps: rate_mbps(bytes.1, bytes_end.1, time),
    }
}

/// Reads the state of the computer once a minute.
#[derive(Default)]
pub struct Meter {
    /// `/proc/stat` of the reading before.
    stat: Option<String>,
}

impl Meter {
    /// The first reading has no processor use yet, because there is nothing to compare with.
    pub fn read(&mut self, system: &System) -> Computer {
        let stat = system.read("proc/stat").unwrap_or_default();
        let before = self.stat.replace(stat.clone()).unwrap_or_default();
        computer(system, &before, &stat, "avg60=")
    }
}

/// `mean` is the time over which the kernel has averaged the waiting.
fn computer(system: &System, stat_before: &str, stat: &str, mean: &str) -> Computer {
    let read = |path: &str| system.read(path).unwrap_or_default();
    let memory = read("proc/meminfo");
    Computer {
        cpu_pct: cpu_pct(stat_before, stat),
        mem_used_pct: mem_used_pct(&memory),
        swap_used_mb: swap_used_mb(&memory),
        tasks_waiting: tasks_waiting(stat),
        tasks_blocked: task_count(stat, "procs_blocked "),
        cpu_wait_pct: wait_pct(&read("proc/pressure/cpu"), mean),
        mem_wait_pct: wait_pct(&read("proc/pressure/memory"), mean),
    }
}

/// Readable reasons why the computer was too busy for a fair test. Empty when it was not.
pub fn reasons(load: &Load) -> Vec<String> {
    let mut found = Vec::new();
    let computer = &load.computer;
    if let Some(cpu) = computer.cpu_pct.filter(|v| *v > MAX_CPU_PCT) {
        found.push(format!("CPU {cpu:.0} %"));
    }
    if let (Some(load1), Some(cpus)) = (load.load1, load.cpu_count)
        && load1 > MAX_LOAD_PER_CPU * f64::from(cpus)
    {
        found.push(format!("load {load1:.1} on {cpus} CPUs"));
    }
    if let (Some(waiting), Some(cpus)) = (computer.tasks_waiting, load.cpu_count)
        && f64::from(waiting) > MAX_WAITING_PER_CPU * f64::from(cpus)
    {
        found.push(format!("{waiting} tasks waiting for a processor"));
    }
    if let Some(mem) = computer.mem_used_pct.filter(|v| *v > MAX_MEM_PCT) {
        found.push(format!("memory {mem:.0} %"));
    }
    if let Some(wait) = computer.mem_wait_pct.filter(|v| *v > MAX_MEM_WAIT_PCT) {
        found.push(format!("waiting for memory {wait:.0} % of the time"));
    }
    for (name, rate) in [("download", load.rx_mbps), ("upload", load.tx_mbps)] {
        if let Some(rate) = rate.filter(|v| *v > MAX_BACKGROUND_MBPS) {
            found.push(format!("background {name} {rate:.1} Mbit/s"));
        }
    }
    found
}

/// Busy share of all processors between two readings of `/proc/stat`.
fn cpu_pct(before: &str, after: &str) -> Option<f64> {
    let (total_a, idle_a) = cpu_times(before)?;
    let (total_b, idle_b) = cpu_times(after)?;
    let total = total_b.checked_sub(total_a).filter(|t| *t > 0)? as f64;
    // Waiting time can step back a little on some kernels.
    let idle = idle_b.saturating_sub(idle_a) as f64;
    Some(((total - idle) / total * 100.0).clamp(0.0, 100.0))
}

fn cpu_times(stat: &str) -> Option<(u64, u64)> {
    let line = stat.lines().find_map(|l| l.strip_prefix("cpu "))?;
    // Guest time, after the eighth value, is already part of user time.
    let times: Vec<u64> = line
        .split_whitespace()
        .take(8)
        .map_while(|v| v.parse().ok())
        .collect();
    let idle = times.get(3)?.saturating_add(*times.get(4).unwrap_or(&0));
    Some((times.iter().fold(0, |sum, t| sum.saturating_add(*t)), idle))
}

fn cpu_count(stat: &str) -> Option<u32> {
    let is_cpu =
        |l: &&str| l.starts_with("cpu") && l.as_bytes().get(3).is_some_and(u8::is_ascii_digit);
    u32::try_from(stat.lines().filter(is_cpu).count())
        .ok()
        .filter(|n| *n > 0)
}

/// Tasks that could run but have no processor.
fn tasks_waiting(stat: &str) -> Option<u32> {
    let running = task_count(stat, "procs_running ")?;
    Some(running.saturating_sub(cpu_count(stat)?))
}

/// A line of `/proc/stat` such as `procs_running 7`.
fn task_count(stat: &str, name: &str) -> Option<u32> {
    let rest = stat.lines().find_map(|l| l.strip_prefix(name))?;
    rest.trim().parse().ok()
}

/// A line of `/proc/meminfo`, in units of 1024 bytes.
fn memory_kib(meminfo: &str, key: &str) -> Option<f64> {
    let rest = meminfo.lines().find_map(|l| l.strip_prefix(key))?;
    maths::parse(rest.split_whitespace().next()?)
}

fn mem_used_pct(meminfo: &str) -> Option<f64> {
    let total = memory_kib(meminfo, "MemTotal:").filter(|t| *t > 0.0)?;
    Some((total - memory_kib(meminfo, "MemAvailable:")?) / total * 100.0)
}

fn swap_used_mb(meminfo: &str) -> Option<u32> {
    let used = memory_kib(meminfo, "SwapTotal:")? - memory_kib(meminfo, "SwapFree:")?;
    Some((used * 1024.0 / 1e6).round() as u32)
}

/// From a file in `/proc/pressure`: the share of the time in which some task had to wait.
/// Kernels without these files give no value.
fn wait_pct(pressure: &str, mean: &str) -> Option<f64> {
    let some = pressure.lines().find_map(|l| l.strip_prefix("some "))?;
    maths::parse(some.split_whitespace().find_map(|v| v.strip_prefix(mean))?)
}

fn rate_mbps(before: Option<u64>, after: Option<u64>, time: Duration) -> Option<f64> {
    let bytes = after?.checked_sub(before?)?;
    Some(maths::mbps(bytes, time))
}

pub fn statistic(system: &System, interface: &str, name: &str) -> Option<u64> {
    let path = format!("sys/class/net/{interface}/statistics/{name}");
    system.read(&path)?.trim().parse().ok()
}

/// Counters of lost or damaged packets at one moment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trouble {
    tcp: Option<TcpCounters>,
    interface: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct TcpCounters {
    sent: u64,
    repeated: u64,
}

pub fn trouble(system: &System, interface: &str) -> Trouble {
    let names = ["rx_errors", "tx_errors", "rx_dropped", "tx_dropped"];
    Trouble {
        tcp: system.read("proc/net/snmp").and_then(|t| parse_snmp(&t)),
        interface: names.iter().try_fold(0_u64, |sum, n| {
            Some(sum.saturating_add(statistic(system, interface, n)?))
        }),
    }
}

/// TCP segments sent again, in percent of the segments sent.
pub fn tcp_retrans_pct(before: &Trouble, after: &Trouble) -> Option<f64> {
    let (before, after) = (before.tcp?, after.tcp?);
    let sent = after.sent.checked_sub(before.sent).filter(|n| *n > 0)?;
    let repeated = after.repeated.checked_sub(before.repeated)?;
    Some((repeated as f64 / sent as f64 * 100.0).min(100.0))
}

pub fn interface_errors(before: &Trouble, after: &Trouble) -> Option<i64> {
    i64::try_from(after.interface?.checked_sub(before.interface?)?).ok()
}

/// The names stand in one line and the values in the next.
fn parse_snmp(text: &str) -> Option<TcpCounters> {
    let mut lines = text.lines().filter_map(|l| l.strip_prefix("Tcp: "));
    let names: Vec<&str> = lines.next()?.split_whitespace().collect();
    let values: Vec<&str> = lines.next()?.split_whitespace().collect();
    let value = |name: &str| {
        values
            .get(names.iter().position(|n| *n == name)?)?
            .parse()
            .ok()
    };
    Some(TcpCounters {
        sent: value("OutSegs")?,
        repeated: value("RetransSegs")?,
    })
}

/// A charger that is online means mains power. Batteries of a mouse or headset do not count.
pub fn on_battery(system: &System) -> Option<bool> {
    let mut can_run_on_battery = false;
    for entry in system.list("sys/class/power_supply")? {
        let read = |name: &str| {
            system
                .read(&format!("sys/class/power_supply/{entry}/{name}"))
                .unwrap_or_default()
        };
        let kind = read("type");
        if read("scope").trim() == "Device" {
            continue;
        }
        match kind.trim() {
            // Many laptops charge over USB and have no "Mains" entry.
            "Mains" | "USB" if read("online").trim() == "1" => return Some(false),
            "Mains" | "Battery" => can_run_on_battery = true,
            _ => {}
        }
    }
    Some(can_run_on_battery)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::path::Path;
    use std::sync::atomic::AtomicBool;

    use super::*;

    #[test]
    fn cpu_use_between_two_readings() {
        let before = "cpu  100 0 100 700 100 0 0 0 50 0\ncpu0 1 1 1 1\ncpu1 1 1 1 1\nctxt 5\n";
        let after = "cpu  150 0 125 720 105 0 0 0 99 0\n";
        // 100 ticks passed, 25 of them idle or waiting. Guest time is not counted twice.
        assert_eq!(cpu_pct(before, after), Some(75.0));
        assert_eq!(cpu_pct(before, before), None);
        assert_eq!(cpu_pct("", after), None);
        assert_eq!(cpu_count(before), Some(2));
    }

    #[test]
    fn memory_uses_the_available_value() {
        let text = "MemTotal:       16000000 kB\nMemFree:          100000 kB\nMemAvailable:    4000000 kB\n";
        assert_eq!(mem_used_pct(text), Some(75.0));
        assert_eq!(mem_used_pct("MemTotal: 5 kB\n"), None);
        assert_eq!(swap_used_mb(text), None);
        let swap = "SwapTotal:      34815996 kB\nSwapFree:       31557960 kB\n";
        assert_eq!(swap_used_mb(swap), Some(3336));
    }

    #[test]
    fn waiting_tasks_and_waiting_time() {
        let dir = tempfile::tempdir().unwrap();
        let never = AtomicBool::new(false);
        let system = System::fake(dir.path(), &never, |_, _| None);
        let write = |name: &str, text: &str| {
            let path = dir.path().join("proc").join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, text).unwrap();
        };
        let mut meter = Meter::default();
        assert_eq!(meter.read(&system), Computer::default(), "nothing to read");

        let stat = |busy, idle, running| {
            format!(
                "cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu0 1 1 1 1\ncpu1 1 1 1 1\n\
                 procs_running {running}\nprocs_blocked 3\n"
            )
        };
        write("stat", &stat(100, 100, 7));
        write(
            "pressure/cpu",
            "some avg10=1.50 avg60=2.50 avg300=3.50 total=9\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
        );
        write(
            "pressure/memory",
            "some avg10=11.00 avg60=12.25 avg300=0.04 total=4\n",
        );
        let first = meter.read(&system);
        assert_eq!(first.cpu_pct, None, "nothing to compare with");
        // Two of the seven have a processor.
        assert_eq!(
            (first.tasks_waiting, first.tasks_blocked),
            (Some(5), Some(3))
        );
        assert_eq!(
            (first.cpu_wait_pct, first.mem_wait_pct),
            (Some(2.5), Some(12.25))
        );
        write("stat", &stat(130, 110, 1));
        let second = meter.read(&system);
        assert_eq!(
            (second.cpu_pct, second.tasks_waiting),
            (Some(75.0), Some(0))
        );
        assert_eq!(wait_pct("some avg10=x", "avg10="), None);
    }

    #[test]
    fn a_short_crowd_is_not_a_busy_computer() {
        let dir = tempfile::tempdir().unwrap();
        let never = AtomicBool::new(false);
        let path = dir.path().join("proc/stat");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        let stat = |running| format!("cpu  1 0 0 1\ncpu0 1 1 1 1\nprocs_running {running}\n");
        let system = System::fake(dir.path(), &never, |_, _| None);
        for (first, then, waiting) in [(9, 3, 2), (3, 9, 2), (1, 9, 0)] {
            fs::write(&path, stat(first)).unwrap();
            let load = std::thread::scope(|scope| {
                scope.spawn(|| {
                    std::thread::sleep(WINDOW / 2);
                    fs::write(&path, stat(then)).unwrap();
                });
                observe(&system, "eth0")
            });
            assert_eq!(load.computer.tasks_waiting, Some(waiting));
        }
    }

    #[test]
    fn traffic_rate() {
        let second = Duration::from_secs(1);
        assert_eq!(rate_mbps(Some(0), Some(1_000_000), second), Some(8.0));
        assert_eq!(rate_mbps(Some(10), Some(5), second), None);
        assert_eq!(rate_mbps(None, Some(5), second), None);
    }

    #[test]
    fn reasons_name_every_number() {
        let busy = Load {
            computer: Computer {
                cpu_pct: Some(85.4),
                mem_used_pct: Some(95.0),
                tasks_waiting: Some(9),
                mem_wait_pct: Some(12.5),
                ..Computer::default()
            },
            load1: Some(9.25),
            cpu_count: Some(8),
            rx_mbps: Some(12.0),
            tx_mbps: Some(5.1),
        };
        assert_eq!(
            reasons(&busy).join("; "),
            "CPU 85 %; load 9.2 on 8 CPUs; 9 tasks waiting for a processor; memory 95 %; waiting for memory 12 % of the time; background download 12.0 Mbit/s; background upload 5.1 Mbit/s"
        );
    }

    #[test]
    fn limits_themselves_are_still_fine() {
        let edge = Load {
            computer: Computer {
                cpu_pct: Some(70.0),
                mem_used_pct: Some(92.0),
                tasks_waiting: Some(8),
                mem_wait_pct: Some(5.0),
                ..Computer::default()
            },
            load1: Some(8.0),
            cpu_count: Some(8),
            rx_mbps: Some(5.0),
            tx_mbps: Some(5.0),
        };
        assert!(reasons(&edge).is_empty());
        assert!(reasons(&Load::default()).is_empty());
    }

    #[test]
    fn tcp_and_interface_trouble() {
        let text = "Ip: Forwarding\nIp: 1\nTcp: MaxConn InSegs OutSegs RetransSegs InErrs\nTcp: -1 900702 995288 2239 1\n";
        let tcp = parse_snmp(text);
        assert_eq!(
            tcp,
            Some(TcpCounters {
                sent: 995_288,
                repeated: 2239
            })
        );
        let at = |sent, repeated, errors| Trouble {
            tcp: Some(TcpCounters { sent, repeated }),
            interface: Some(errors),
        };
        assert_eq!(
            tcp_retrans_pct(&at(1000, 10, 0), &at(1200, 15, 0)),
            Some(2.5)
        );
        assert_eq!(tcp_retrans_pct(&at(1000, 10, 0), &at(1000, 10, 0)), None);
        assert_eq!(interface_errors(&at(0, 0, 7), &at(0, 0, 9)), Some(2));
        assert_eq!(interface_errors(&at(0, 0, 7), &at(0, 0, 7)), Some(0));
        assert_eq!(interface_errors(&at(0, 0, 7), &at(0, 0, 1)), None);
    }

    fn supply(dir: &Path, name: &str, files: &[(&str, &str)]) {
        let dir = dir.join("sys/class/power_supply");
        fs::create_dir_all(dir.join(name)).unwrap();
        for (file, text) in files {
            fs::write(dir.join(name).join(file), format!("{text}\n")).unwrap();
        }
    }

    #[test]
    fn battery_or_mains() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        let never = AtomicBool::new(false);
        let system = System::fake(dir, &never, |_, _| None);
        assert_eq!(on_battery(&system), None);
        supply(dir, "mouse", &[("type", "Battery"), ("scope", "Device")]);
        assert_eq!(on_battery(&system), Some(false));
        supply(dir, "pad", &[("type", "Wireless")]);
        supply(dir, "BAT0", &[("type", "Battery")]);
        supply(dir, "AC", &[("type", "Mains"), ("online", "0")]);
        assert_eq!(on_battery(&system), Some(true));
        fs::write(dir.join("sys/class/power_supply/AC/online"), "1\n").unwrap();
        assert_eq!(on_battery(&system), Some(false));
    }
}
