// SPDX-License-Identifier: GPL-3.0-or-later
//! Name of the internet provider, from a public lookup service.

use std::sync::mpsc;
use std::time::Duration;

use serde::Deserialize;
use ureq::Agent;

use super::system::{System, spawn};

const LIMIT: Duration = Duration::from_secs(5);
const MAX_REPLY: u64 = 64 * 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Provider {
    pub isp: Option<String>,
    pub asn: Option<u32>,
    pub country: Option<String>,
}

/// Only the fields we keep. The reply also has the public address and the place;
/// they are dropped while reading.
#[derive(Deserialize)]
struct Reply {
    org: Option<String>,
    country: Option<String>,
}

/// Any problem gives an empty result: the provider name is nice to have.
/// Nothing is reported, because an error text could contain parts of the reply.
pub fn lookup(system: &System) -> Provider {
    if system.stopped() {
        return Provider::default();
    }
    let agent = super::http_agent(LIMIT);
    let (sender, receiver) = mpsc::channel();
    let (worker, url) = (agent.clone(), system.lookup_url.clone());
    spawn(move || {
        let _ = sender.send(fetch(&worker, &url));
    });
    let text = system.receive(&receiver, LIMIT * 2).flatten();
    // Ends the request if it still runs.
    agent.shutdown();
    text.map(|t| parse(&t)).unwrap_or_default()
}

fn fetch(agent: &Agent, url: &str) -> Option<String> {
    let mut response = agent.get(url).call().ok()?;
    response
        .body_mut()
        .with_config()
        .limit(MAX_REPLY)
        .read_to_string()
        .ok()
}

fn parse(text: &str) -> Provider {
    let Ok(reply) = serde_json::from_str::<Reply>(text) else {
        return Provider::default();
    };
    let (asn, isp) = split_org(reply.org.as_deref().unwrap_or("").trim());
    let country = reply
        .country
        .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()));
    Provider { isp, asn, country }
}

/// "AS3209 Vodafone GmbH" gives 3209 and "Vodafone GmbH".
fn split_org(org: &str) -> (Option<u32>, Option<String>) {
    let (first, rest) = org.split_once(' ').unwrap_or((org, ""));
    let asn = first.strip_prefix("AS").and_then(|n| n.parse().ok());
    let name = if asn.is_some() { rest.trim() } else { org };
    (asn, (!name.is_empty()).then(|| name.to_string()))
}

#[cfg(test)]
mod tests {
    use std::path::Path;
    use std::sync::atomic::AtomicBool;
    use std::thread;
    use std::time::Instant;

    use super::super::testserver::{Mode, TestServer};
    use super::*;

    const REPLY: &str = r#"{"ip":"192.0.2.7","hostname":"dyn.example","city":"Berlin","region":"Berlin",
        "country":"DE","loc":"52.5,13.4","org":"AS3209 Vodafone GmbH","postal":"10115"}"#;

    #[test]
    fn keeps_only_provider_and_country() {
        let provider = parse(REPLY);
        assert_eq!(provider.isp.as_deref(), Some("Vodafone GmbH"));
        assert_eq!(provider.asn, Some(3209));
        assert_eq!(provider.country.as_deref(), Some("DE"));
        let shown = format!("{provider:?}");
        for private in ["192.0.2.7", "dyn.example", "Berlin", "52.5", "10115"] {
            assert!(!shown.contains(private), "{private}");
        }
    }

    #[test]
    fn odd_replies() {
        assert_eq!(split_org("Example Net"), (None, Some("Example Net".into())));
        assert_eq!(split_org("ASTRA Net"), (None, Some("ASTRA Net".into())));
        assert_eq!(split_org("AS64500"), (Some(64500), None));
        assert_eq!(split_org(""), (None, None));
        assert_eq!(parse("<html>"), Provider::default());
        assert_eq!(parse(r#"{"country":"Berlin"}"#), Provider::default());
    }

    #[test]
    fn asks_over_http_and_survives_errors() {
        let good = TestServer::start(Mode::Text(REPLY));
        assert_eq!(ask(&good, &AtomicBool::new(false)).asn, Some(3209));
        let bad = TestServer::start(Mode::Status(500));
        assert_eq!(ask(&bad, &AtomicBool::new(false)), Provider::default());
    }

    fn ask(server: &TestServer, stop: &AtomicBool) -> Provider {
        let mut system = System::fake(Path::new("/"), stop, |_, _| None);
        system.lookup_url = server.url("/json");
        lookup(&system)
    }

    #[test]
    fn nothing_is_asked_after_a_stop() {
        let server = TestServer::start(Mode::Text(REPLY));
        assert_eq!(ask(&server, &AtomicBool::new(true)), Provider::default());
        thread::sleep(Duration::from_millis(100));
        assert!(server.requests().is_empty());
    }

    #[test]
    fn a_stop_ends_the_lookup() {
        let server = TestServer::start(Mode::Hang);
        let stop = AtomicBool::new(false);
        let begin = Instant::now();
        thread::scope(|scope| {
            let provider = scope.spawn(|| ask(&server, &stop));
            thread::sleep(Duration::from_millis(100));
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert_eq!(provider.join().unwrap(), Provider::default());
        });
        assert!(begin.elapsed() < Duration::from_secs(2));
    }
}
