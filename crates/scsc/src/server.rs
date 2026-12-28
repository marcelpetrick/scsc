// SPDX-License-Identifier: GPL-3.0-or-later

//! The dashboard server: read-only, for this computer only.

use std::borrow::Cow;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use scsc_core::{ApiInfo, ApiMeasurements};
use serde::Serialize;

use crate::http::{Refusal, Request, Response, Server, Timing};
use crate::store::{DEFAULT_MAX_BYTES, Db, StoreError, no_pulses};

include!(concat!(env!("OUT_DIR"), "/assets.rs"));

pub const DEFAULT_PORT: u16 = 8737;
const CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'";
const JSON: &str = "application/json";

/// A running dashboard.
pub struct Dashboard {
    server: Server,
}

impl Dashboard {
    /// Port 0 takes any free port.
    pub fn start(db: PathBuf, port: u16) -> Result<Self, String> {
        let handler = move |request: Result<Request, Refusal>| {
            let reply = match request {
                Ok(request) => answer(&request, &db),
                Err(Refusal(status, reason)) => Reply::error(status, reason),
            };
            reply.into_response()
        };
        let server = Server::start(port, Timing::default(), handler).map_err(|e| {
            if e.kind() == ErrorKind::AddrInUse {
                format!("port {port} is in use, maybe by another scsc; choose one with --port")
            } else {
                format!("cannot listen on 127.0.0.1:{port}: {e}")
            }
        })?;
        Ok(Self { server })
    }

    pub fn url(&self) -> String {
        format!("http://{}/", self.server.address)
    }

    /// Frees the port; waits only a moment for requests that are under way.
    pub fn stop(self) {
        self.server.stop();
    }
}

struct Reply {
    status: u16,
    content_type: &'static str,
    body: Cow<'static, [u8]>,
}

impl Reply {
    fn json<T: Serialize>(value: &T) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self {
                status: 200,
                content_type: JSON,
                body: body.into(),
            },
            Err(e) => Self::error(500, &e.to_string()),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        let body = serde_json::json!({ "error": message }).to_string();
        Self {
            status,
            content_type: JSON,
            body: body.into_bytes().into(),
        }
    }

    fn into_response(self) -> Response {
        // Files: ask again each time, so that a new version shows at once.
        let cache = if self.content_type == JSON {
            "no-store"
        } else {
            "no-cache"
        };
        let mut headers = vec![
            ("Content-Type", self.content_type),
            ("Content-Security-Policy", CSP),
            ("X-Content-Type-Options", "nosniff"),
            ("Cache-Control", cache),
        ];
        if self.status == 405 {
            headers.push(("Allow", "GET, HEAD"));
        }
        Response {
            status: self.status,
            headers,
            body: self.body,
        }
    }
}

fn answer(request: &Request, db: &Path) -> Reply {
    if !request.host().is_some_and(is_loopback) {
        return Reply::error(
            403,
            "open the dashboard as http://localhost or http://127.0.0.1",
        );
    }
    if !matches!(request.method.as_str(), "GET" | "HEAD") {
        return Reply::error(405, "only GET and HEAD are possible");
    }
    let target = request.target.as_str();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    route(path, query, db).unwrap_or_else(|e| Reply::error(500, &e.to_string()))
}

/// Another web page can point its own name at 127.0.0.1 and then read our answers. The
/// browser still sends that name as `Host`, so only our own names are accepted.
fn is_loopback(host: &str) -> bool {
    let name = match host.rsplit_once(':') {
        Some((name, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => name,
        _ => host,
    };
    name.eq_ignore_ascii_case("localhost") || matches!(name, "127.0.0.1" | "[::1]")
}

fn route(path: &str, query: &str, db_path: &Path) -> Result<Reply, StoreError> {
    let Some(api) = path.strip_prefix("/api/") else {
        return Ok(static_file(path));
    };
    let ranged = matches!(api, "measurements" | "pulses");
    let (from, to) = match range(query) {
        Ok(range) => range,
        Err(message) if ranged => return Ok(Reply::error(400, &message)),
        Err(_) => (None, None),
    };
    let db = Db::open_read_only(db_path)?;
    match api {
        "info" => Ok(Reply::json(&info(db.as_ref(), db_path)?)),
        "measurements" => {
            let measurements = db.map_or(Ok(Vec::new()), |db| db.range(from, to))?;
            Ok(Reply::json(&ApiMeasurements { measurements }))
        }
        "pulses" => {
            let pulses = db.map_or(Ok(no_pulses()), |db| db.pulses(from, to))?;
            Ok(Reply::json(&pulses))
        }
        _ => samples(api, db.as_ref()),
    }
}

fn samples(api: &str, db: Option<&Db>) -> Result<Reply, StoreError> {
    let id = api
        .strip_prefix("measurements/")
        .and_then(|rest| rest.strip_suffix("/samples"));
    let Some(id) = id else {
        return Ok(Reply::error(404, "no such address"));
    };
    let Ok(id) = id.parse::<i64>() else {
        return Ok(Reply::error(400, "the id must be a whole number"));
    };
    let found = db.map_or(Ok(None), |db| db.samples(id))?;
    Ok(found.map_or_else(
        || Reply::error(404, "no check with this id"),
        |samples| Reply::json(&samples),
    ))
}

fn info(db: Option<&Db>, path: &Path) -> Result<ApiInfo, StoreError> {
    let info = db.map(Db::info).transpose()?;
    let totals = db.map(Db::totals).transpose()?;
    Ok(ApiInfo {
        version: env!("CARGO_PKG_VERSION").into(),
        db_path: path.display().to_string(),
        db_size_bytes: info.as_ref().map_or(0, |i| i.size_bytes),
        db_max_bytes: info.as_ref().map_or(DEFAULT_MAX_BYTES, |i| i.max_bytes),
        measurement_count: info.as_ref().map_or(0, |i| i.count),
        first_ms: info.as_ref().and_then(|i| i.first_ms),
        last_ms: info.as_ref().and_then(|i| i.last_ms),
        totals: totals.unwrap_or_default(),
    })
}

type Range = (Option<i64>, Option<i64>);

fn range(query: &str) -> Result<Range, String> {
    let (mut from, mut to) = (None, None);
    for pair in query.split('&') {
        let (name, value) = pair.split_once('=').unwrap_or((pair, ""));
        let target = match name {
            "from" => &mut from,
            "to" => &mut to,
            _ => continue,
        };
        let ms = value.parse::<i64>();
        *target = Some(ms.map_err(|_| format!("{name} must be a time in milliseconds"))?);
    }
    Ok((from, to))
}

fn static_file(path: &str) -> Reply {
    let name = match path.trim_start_matches('/') {
        "" => "index.html",
        name => name,
    };
    match ASSETS.iter().find(|(asset, _)| *asset == name) {
        Some((_, body)) => Reply {
            status: 200,
            content_type: content_type(name),
            body: Cow::Borrowed(body),
        },
        None => Reply::error(404, "no such address"),
    }
}

fn content_type(name: &str) -> &'static str {
    match name.rsplit_once('.').map(|(_, end)| end) {
        Some("html") => "text/html; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("js") => "text/javascript; charset=utf-8",
        Some("wasm") => "application/wasm",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;
    use crate::testutil::full;
    use scsc_core::{ApiPulses, ApiSamples, Pulse, PulseReply, Totals};
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::thread;
    use std::time::Duration;

    struct Answer {
        status: u16,
        head: String,
        body: Vec<u8>,
    }

    impl Answer {
        fn json<T: serde::de::DeserializeOwned>(&self) -> T {
            serde_json::from_slice(&self.body).unwrap()
        }
        fn error(&self) -> String {
            let json: serde_json::Value = self.json();
            json["error"].as_str().unwrap().into()
        }
        fn has(&self, header: &str) -> bool {
            self.head.to_lowercase().contains(&header.to_lowercase())
        }
    }

    struct Site {
        dir: tempfile::TempDir,
        dashboard: Dashboard,
    }

    impl Site {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let dashboard = Dashboard::start(dir.path().join("t.db"), 0).unwrap();
            Self { dir, dashboard }
        }

        fn store(&self) -> Store {
            Store::open(&self.dir.path().join("t.db"), Some(7_000_000)).unwrap()
        }

        fn send(&self, method: &str, path: &str, host_lines: &str) -> Answer {
            let mut stream = TcpStream::connect(self.dashboard.server.address).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            let request =
                format!("{method} {path} HTTP/1.1\r\n{host_lines}Connection: close\r\n\r\n");
            stream.write_all(request.as_bytes()).unwrap();
            let mut answer = Vec::new();
            stream.read_to_end(&mut answer).unwrap();
            let split = answer.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
            let head = String::from_utf8(answer[..split].to_vec()).unwrap();
            Answer {
                status: head.split(' ').nth(1).unwrap().parse().unwrap(),
                head,
                body: answer[split + 4..].to_vec(),
            }
        }

        fn get(&self, path: &str) -> Answer {
            self.send("GET", path, "Host: localhost\r\n")
        }
    }

    #[test]
    fn without_a_database_everything_is_empty() {
        let site = Site::new();
        let info: ApiInfo = site.get("/api/info").json();
        assert_eq!((info.measurement_count, info.db_size_bytes), (0, 0));
        assert_eq!((info.db_max_bytes, info.first_ms), (100_000_000, None));
        assert_eq!(info.totals, Totals::default());
        let list: ApiMeasurements = site.get("/api/measurements").json();
        assert!(list.measurements.is_empty());
        let pulses: ApiPulses = site.get("/api/pulses?from=1").json();
        assert_eq!(pulses, no_pulses());
        assert_eq!(site.get("/api/measurements/1/samples").status, 404);
        assert!(!site.dir.path().join("t.db").exists());
    }

    #[test]
    fn api_returns_the_stored_data_while_the_store_is_open() {
        let site = Site::new();
        let mut store = site.store();
        store.insert_all(&[full(10), full(20), full(30)]).unwrap();
        let lost = |at_ms| Pulse {
            at_ms,
            gateway: PulseReply::Ms(1.0),
            isp_hop: PulseReply::Lost,
            internet: PulseReply::Lost,
            computer: scsc_core::Computer::default(),
        };
        store
            .insert_pulses(&[lost(10), lost(20), lost(30)])
            .unwrap();

        let answer = site.get("/api/measurements?from=20&to=30");
        assert_eq!(answer.status, 200);
        assert!(answer.has("Content-Type: application/json"));
        assert!(answer.has("Cache-Control: no-store"));
        let list: ApiMeasurements = answer.json();
        assert_eq!(list.measurements, store.range(Some(20), Some(30)).unwrap());
        assert_eq!(list.measurements.len(), 2);

        let samples: ApiSamples = site.get("/api/measurements/2/samples").json();
        assert_eq!(
            (samples.samples, samples.pings),
            (full(20).samples, full(20).pings)
        );
        let pulses: ApiPulses = site.get("/api/pulses?to=20").json();
        assert_eq!(pulses.buckets[0].internet.lost, 2);
        // The outage goes on after the range.
        assert_eq!(pulses.outages[0].lost_pings, 3);
        assert_eq!(pulses.outages[0].gateway_lost, Some(false));
        let info: ApiInfo = site.get("/api/info").json();
        assert_eq!((info.measurement_count, info.last_ms), (3, Some(30)));
        assert!(info.db_size_bytes > 0);
        assert_eq!(info.db_max_bytes, 7_000_000);
        let done = Totals {
            checks: 3,
            download_bytes: 27,
            upload_bytes: 39,
            pings_sent: 279,
            pings_lost: 15,
            watched_minutes: 3,
            since_ms: Some(10),
        };
        assert_eq!(info.totals, done);
        // Deleted checks still count, but only here.
        store.set_limit(1).unwrap();
        store.insert(&full(40)).unwrap();
        let info: ApiInfo = site.get("/api/info").json();
        assert_eq!((info.measurement_count, info.totals.checks), (3, 4));
    }

    #[test]
    fn bad_requests_get_json_errors() {
        let site = Site::new();
        site.store().insert(&full(1)).unwrap();
        for (path, status) in [
            ("/api/measurements/abc/samples", 400),
            ("/api/measurements/1%20/samples", 400),
            ("/api/measurements//samples", 400),
            ("/api/measurements/99999999999999999999/samples", 400),
            ("/api/measurements/2/samples", 404),
            ("/api/measurements/-1/samples", 404),
            ("/api/measurements/1", 404),
            ("/api/measurements?from=yesterday", 400),
            ("/api/other?from=yesterday", 404),
            ("/api/pulses?to=", 400),
            ("/api/", 404),
            ("/api/other", 404),
            ("/../Cargo.toml", 404),
            ("/nothing.html", 404),
        ] {
            let answer = site.get(path);
            assert_eq!(answer.status, status, "{path}");
            assert!(!answer.error().is_empty(), "{path}");
        }
        for method in ["POST", "PUT", "DELETE", "OPTIONS"] {
            let answer = site.send(method, "/api/info", "Host: localhost\r\n");
            assert_eq!(answer.status, 405, "{method}");
            assert!(answer.has("Allow: GET, HEAD"));
        }
    }

    #[test]
    fn foreign_database_is_an_error_not_an_empty_list() {
        let site = Site::new();
        std::fs::write(site.dir.path().join("t.db"), "something else").unwrap();
        let answer = site.get("/api/measurements");
        assert_eq!(answer.status, 500);
        assert!(answer.error().contains("not an scsc database"));
    }

    #[test]
    fn only_loopback_names_are_accepted() {
        let site = Site::new();
        let status = |lines: &str| site.send("GET", "/api/info", lines).status;
        for host in [
            "localhost",
            "LocalHost:8737",
            "127.0.0.1",
            "127.0.0.1:1",
            "[::1]",
            "[::1]:80",
        ] {
            assert_eq!(status(&format!("Host: {host}\r\n")), 200, "{host}");
        }
        for host in [
            "evil.example",
            "localhost.evil.example",
            "evil.example:8737",
            "127.0.0.1.evil.example",
            "localhost:80@evil.example",
            "localhost:",
            "192.168.0.1",
            "",
        ] {
            assert_eq!(status(&format!("Host: {host}\r\n")), 403, "{host}");
        }
        assert_eq!(status(""), 403);
        assert_eq!(status("Host: localhost\r\nHost: evil.example\r\n"), 403);
        // The page itself is protected too.
        assert_eq!(site.send("GET", "/", "Host: evil.example\r\n").status, 403);
    }

    #[test]
    fn page_has_the_security_headers_and_head_has_no_body() {
        let site = Site::new();
        let page = site.get("/");
        assert_eq!(page.status, 200);
        assert!(page.has("Content-Type: text/html"));
        assert!(page.has(&format!("Content-Security-Policy: {CSP}")));
        assert!(page.has("X-Content-Type-Options: nosniff"));
        assert_eq!(page.body, site.get("/index.html").body);
        assert!(page.body.starts_with(b"<!") && !page.body.is_empty());
        let head = site.send("HEAD", "/", "Host: localhost\r\n");
        assert_eq!((head.status, head.body.len()), (200, 0));
        assert!(head.has("Content-Type: text/html"));
    }

    #[test]
    fn broken_requests_do_not_stop_the_server() {
        let site = Site::new();
        for garbage in [
            &b"\0\xff\xfe nonsense\r\n\r\n"[..],
            b"GET\r\n\r\n",
            b"GET / HTTP/9.9\r\nHost: localhost\r\n\r\n",
            b"GET /api/info HTTP/1.1\r\nHost: \xff\r\n\r\n",
            b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99999\r\n\r\nshort",
            b"GET / HT",
        ] {
            for _ in 0..5 {
                let mut stream = TcpStream::connect(site.dashboard.server.address).unwrap();
                stream.write_all(garbage).unwrap();
            }
        }
        assert_eq!(site.get("/api/info").status, 200);
    }

    #[test]
    fn content_types_fit_the_four_files() {
        assert_eq!(content_type("scsc_web_bg.wasm"), "application/wasm");
        assert!(content_type("scsc_web.js").starts_with("text/javascript"));
        assert!(content_type("style.css").starts_with("text/css"));
        assert!(content_type("index.html").starts_with("text/html"));
        assert_eq!(content_type("other"), "application/octet-stream");
    }

    #[test]
    fn busy_port_is_explained() {
        let site = Site::new();
        let address = site.dashboard.server.address;
        assert!(address.ip().is_loopback());
        let error = Dashboard::start(PathBuf::new(), address.port())
            .err()
            .unwrap();
        assert!(
            error.contains("is in use") && error.contains("--port"),
            "{error}"
        );
    }

    /// Ends the server in a thread, so that a hanging stop fails the test.
    fn stop_in_time(dashboard: Dashboard) {
        let (done, wait) = std::sync::mpsc::channel();
        thread::spawn(move || {
            dashboard.stop();
            done.send(()).unwrap();
        });
        assert!(
            wait.recv_timeout(Duration::from_millis(900)).is_ok(),
            "stop() hangs"
        );
    }

    #[test]
    fn announced_body_of_any_size_is_ignored() {
        let site = Site::new();
        let huge = "Host: localhost\r\nContent-Length: 1000000000000000\r\n";
        assert_eq!(site.send("GET", "/api/info", huge).status, 200);
        assert_eq!(site.send("POST", "/api/info", huge).status, 405);
        assert_eq!(site.get("/api/info").status, 200);
    }

    #[test]
    fn endless_request_is_cut_off() {
        let site = Site::new();
        let mut stream = TcpStream::connect(site.dashboard.server.address).unwrap();
        let time = Some(Duration::from_secs(5));
        stream.set_write_timeout(time).unwrap();
        stream.write_all(b"GET /").unwrap();
        let part = vec![b'a'; 1 << 20];
        let sent = (0..64)
            .take_while(|_| stream.write_all(&part).is_ok())
            .count();
        assert!(sent < 64, "all of it was accepted");
        assert_eq!(site.get("/api/info").status, 200);
    }

    #[test]
    fn stop_does_not_wait_for_slow_clients_and_frees_the_port() {
        let site = Site::new();
        let address = site.dashboard.server.address;
        let clients: Vec<TcpStream> = [
            &b""[..],
            b"GET / HT",
            b"POST / HTTP/1.1\r\nHost: localhost\r\nContent-Length: 99\r\n\r\nshort",
        ]
        .into_iter()
        .cycle()
        .take(45)
        .map(|text| {
            let mut stream = TcpStream::connect(address).unwrap();
            stream.write_all(text).unwrap();
            stream
        })
        .collect();
        thread::sleep(Duration::from_millis(100));
        stop_in_time(site.dashboard);
        TcpListener::bind(address).unwrap();
        drop(clients);
    }
}
