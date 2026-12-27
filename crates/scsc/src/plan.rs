// SPDX-License-Identifier: GPL-3.0-or-later

//! What the next check will do. Built at random so that no two checks look alike.

use std::time::Duration;

/// A public speed-test server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Server {
    /// Short stable name, stored with each result.
    pub name: String,
    /// Host for the latency test.
    pub host: String,
    pub port: u16,
    pub kind: ServerKind,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerKind {
    /// GET, with `{bytes}` in the URL replaced by the wanted size.
    DownloadSized { url: String },
    /// GET of a part of a static file, `Range: bytes=A-B`, from a random place in the file.
    /// `file_bytes` is its size.
    DownloadRange { url: String, file_bytes: u64 },
    /// POST of random bytes, at most `max_request` in one request.
    Upload { url: String, max_request: u64 },
}

/// Limits for one transfer. It ends at whichever comes first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Transfer {
    pub server: Server,
    /// Other servers for the same job, in random order. The first one is used when `server`
    /// gives no result.
    pub spares: Vec<Server>,
    pub max_duration: Duration,
    /// Total over all streams.
    pub max_bytes: u64,
    /// Parallel connections.
    pub streams: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub download: Transfer,
    pub upload: Transfer,
    pub upload_first: bool,
    /// Pause between the phases.
    pub pause: Duration,
    pub ping_count: usize,
    /// Ask a public service for the provider name. Off: provider stays unknown.
    pub lookup_isp: bool,
}

/// 1 MiB, the unit of the caps on the command line.
pub const MIB: u64 = 1_048_576;
/// Largest allowed cap.
pub const MAX_CAP_MIB: u64 = 1_000;
/// Largest single request. Some servers refuse more.
pub const MAX_REQUEST: u64 = 25_000_000;

/// What the user allows a check to use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Limits {
    pub max_down_bytes: u64,
    pub max_up_bytes: u64,
    pub lookup_isp: bool,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_down_bytes: 10 * MIB,
            max_up_bytes: 20 * MIB,
            lookup_isp: true,
        }
    }
}

impl Plan {
    pub fn random(rng: &mut fastrand::Rng, limits: &Limits) -> Self {
        Self {
            download: transfer(rng, download_servers(), limits.max_down_bytes),
            upload: transfer(rng, upload_servers(), limits.max_up_bytes),
            upload_first: rng.bool(),
            pause: Duration::from_millis(rng.u64(1_000..=8_000)),
            ping_count: rng.usize(30..=40),
            lookup_isp: limits.lookup_isp,
        }
    }
}

fn transfer(rng: &mut fastrand::Rng, mut servers: Vec<Server>, cap: u64) -> Transfer {
    let server = servers.swap_remove(rng.usize(..servers.len()));
    rng.shuffle(&mut servers);
    Transfer {
        server,
        spares: servers,
        max_duration: Duration::from_millis(rng.u64(7_000..=11_000)),
        // Not less than 75 %: small transfers measure less exactly.
        max_bytes: rng.u64((cap - cap / 4)..=cap),
        streams: rng.usize(3..=6),
    }
}

fn server(name: &str, host: &str, kind: ServerKind) -> Server {
    Server {
        name: name.into(),
        host: host.into(),
        port: 443,
        kind,
    }
}

pub(crate) fn download_servers() -> Vec<Server> {
    let range = |name, host, path, file_bytes| {
        let url = format!("https://{host}{path}");
        server(name, host, ServerKind::DownloadRange { url, file_bytes })
    };
    vec![
        server(
            "cloudflare",
            "speed.cloudflare.com",
            ServerKind::DownloadSized {
                url: "https://speed.cloudflare.com/__down?bytes={bytes}".into(),
            },
        ),
        range(
            "wtnet",
            "speedtest.wtnet.de",
            "/files/1000mb.bin",
            1_048_576_000,
        ),
        range(
            "vultr-fra",
            "fra-de-ping.vultr.com",
            "/vultr.com.100MB.bin",
            104_857_600,
        ),
        range(
            "core-backbone-fra",
            "fra.lg.core-backbone.com",
            "/files/100MB.test",
            100_000_000,
        ),
        range(
            "scaleway",
            "scaleway.testdebit.info",
            "/100M.iso",
            100_000_000,
        ),
    ]
}

pub(crate) fn upload_servers() -> Vec<Server> {
    let upload = |name, host, path, max_request| {
        let url = format!("https://{host}{path}");
        server(name, host, ServerKind::Upload { url, max_request })
    };
    vec![
        upload("cloudflare", "speed.cloudflare.com", "/__up", MAX_REQUEST),
        upload(
            "wtnet",
            "speedtest.wtnet.de",
            "/backend/empty.php",
            MAX_REQUEST,
        ),
        // Answers 8 MiB with HTTP 413.
        upload(
            "clouvider-fra",
            "fra.speedtest.clouvider.net",
            "/backend/empty.php",
            4 * MIB,
        ),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn plans(limits: &Limits) -> Vec<Plan> {
        let mut rng = fastrand::Rng::with_seed(7);
        (0..2_000).map(|_| Plan::random(&mut rng, limits)).collect()
    }

    #[test]
    fn plans_stay_within_the_limits_and_use_them() {
        let limits = Limits {
            max_down_bytes: 1_001,
            max_up_bytes: 11,
            lookup_isp: false,
        };
        let plans = plans(&limits);
        let spread = |f: &dyn Fn(&Plan) -> u64| {
            let values: BTreeSet<u64> = plans.iter().map(f).collect();
            (*values.first().unwrap(), *values.last().unwrap())
        };
        assert_eq!(spread(&|p| p.upload.max_bytes), (9, 11));
        let (low, high) = spread(&|p| p.download.max_bytes);
        assert!((751..760).contains(&low) && (990..=1_001).contains(&high));
        for part in [|p: &Plan| p.download.clone(), |p: &Plan| p.upload.clone()] {
            let (low, high) = spread(&|p| part(p).max_duration.as_millis() as u64);
            assert!((7_000..7_100).contains(&low) && (10_900..=11_000).contains(&high));
            assert_eq!(spread(&|p| part(p).streams as u64), (3, 6));
        }
        let (low, high) = spread(&|p| p.pause.as_millis() as u64);
        assert!((1_000..1_100).contains(&low) && (7_900..=8_000).contains(&high));
        assert_eq!(spread(&|p| p.ping_count as u64), (30, 40));
        assert_eq!(spread(&|p| p.upload_first.into()), (0, 1));
        assert!(plans.iter().all(|p| !p.lookup_isp));
    }

    #[test]
    fn all_other_servers_are_spares_in_random_order() {
        let plans = plans(&Limits::default());
        for (part, all) in [
            (
                (|p| &p.download) as fn(&Plan) -> &Transfer,
                download_servers(),
            ),
            (|p| &p.upload, upload_servers()),
        ] {
            let mut orders = BTreeSet::new();
            for t in plans.iter().map(part) {
                let names: Vec<_> = std::iter::once(&t.server)
                    .chain(&t.spares)
                    .map(|s| s.name.clone())
                    .collect();
                assert_eq!(names.iter().collect::<BTreeSet<_>>().len(), all.len());
                orders.insert(names);
            }
            let possible: usize = (1..=all.len()).product();
            assert_eq!(orders.len(), possible);
        }
    }

    #[test]
    fn default_caps_are_10_and_20_mib() {
        let limits = Limits::default();
        assert_eq!(limits.max_down_bytes, 10_485_760);
        assert_eq!(limits.max_up_bytes, 20_971_520);
    }

    #[test]
    fn all_servers_are_used_and_fit_their_phase() {
        let plans = plans(&Limits::default());
        let downloads: BTreeSet<_> = plans
            .iter()
            .map(|p| p.download.server.name.as_str())
            .collect();
        let uploads: BTreeSet<_> = plans
            .iter()
            .map(|p| p.upload.server.name.as_str())
            .collect();
        let expected = [
            "cloudflare",
            "core-backbone-fra",
            "scaleway",
            "vultr-fra",
            "wtnet",
        ];
        assert_eq!(downloads, expected.into());
        assert_eq!(uploads, ["cloudflare", "clouvider-fra", "wtnet"].into());
        for server in download_servers().into_iter().chain(upload_servers()) {
            let url = match &server.kind {
                ServerKind::DownloadSized { url } => {
                    assert!(url.contains("{bytes}"));
                    url
                }
                ServerKind::DownloadRange { url, file_bytes } => {
                    assert!(*file_bytes >= MAX_REQUEST);
                    url
                }
                ServerKind::Upload { url, max_request } => {
                    let small = server.name == "clouvider-fra";
                    assert_eq!(*max_request, if small { 4 * MIB } else { MAX_REQUEST });
                    url
                }
            };
            assert!(
                url.starts_with(&format!("https://{}/", server.host)),
                "{url}"
            );
        }
        assert!(
            download_servers()
                .iter()
                .all(|s| !matches!(s.kind, ServerKind::Upload { .. }))
        );
        assert!(
            upload_servers()
                .iter()
                .all(|s| matches!(s.kind, ServerKind::Upload { .. }))
        );
    }
}
