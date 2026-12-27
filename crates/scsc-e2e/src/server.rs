// SPDX-License-Identifier: GPL-3.0-or-later
//! The program under test, with its own database and port.

use std::env;
use std::io::{self, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use scsc_core::{ApiInfo, ApiMeasurements, Measurement};
use serde_json::Value;
use tempfile::TempDir;

const START: Duration = Duration::from_secs(20);
/// The own server is on this computer and answers at once; a foreign one may never do.
const FIRST_ANSWER: Duration = Duration::from_secs(1);

pub struct Scsc {
    program: PathBuf,
    db: PathBuf,
    port: u16,
    server: Option<Child>,
    _folder: TempDir,
}

fn program() -> PathBuf {
    let path = env::var_os("SCSC_BIN").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target/release/scsc"),
        PathBuf::from,
    );
    assert!(
        path.is_file(),
        "{} is missing: run `cargo xtask build` first, or set SCSC_BIN",
        path.display()
    );
    path
}

impl Scsc {
    /// 60 days of made-up data.
    pub fn with_demo() -> Self {
        Self::new(true)
    }

    pub fn empty() -> Self {
        Self::new(false)
    }

    fn new(demo: bool) -> Self {
        let folder = tempfile::tempdir().expect("a temporary folder");
        let mut scsc = Self {
            program: program(),
            db: folder.path().join("demo.db"),
            port: 0,
            server: None,
            _folder: folder,
        };
        if demo {
            let done = Command::new(&scsc.program)
                .arg("demo")
                .arg(&scsc.db)
                .output()
                .expect("scsc demo starts");
            assert!(done.status.success(), "scsc demo: {done:?}");
        }
        // Another program may take the free port before the server does.
        let started = (0..5).any(|_| {
            scsc.port = free_port();
            scsc.start()
        });
        assert!(started, "the server does not start");
        scsc
    }

    /// Starts the server on the same port as before. False if it ended at once.
    pub fn start(&mut self) -> bool {
        assert!(self.server.is_none(), "the server runs already");
        let child = Command::new(&self.program)
            .arg("--db")
            .arg(&self.db)
            .args(["serve", "--port", &self.port.to_string()])
            .stdout(Stdio::null())
            .spawn()
            .expect("scsc serve starts");
        // Kept before the wait: if that panics, the server still ends with this value.
        let server = self.server.insert(child);
        let end = Instant::now() + START;
        while !answers(self.port, &self.db) {
            if server
                .try_wait()
                .expect("the state of the server")
                .is_some()
            {
                self.server = None;
                return false;
            }
            assert!(Instant::now() < end, "the server does not answer");
            thread::sleep(Duration::from_millis(20));
        }
        true
    }

    /// Ends the server without a warning, as a crash would.
    pub fn stop(&mut self) {
        if let Some(mut server) = self.server.take() {
            let _ = server.kill();
            let _ = server.wait();
        }
    }

    pub fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    pub fn db(&self) -> &Path {
        &self.db
    }

    /// Body of an answer, asked for without the browser.
    pub fn get(&self, path: &str) -> Value {
        let answer = ask(self.port, path, START).expect("an answer");
        let (head, body) = answer.split_once("\r\n\r\n").expect("a head and a body");
        assert!(head.contains(" 200 "), "{path}: {head}");
        serde_json::from_str(body).expect("JSON")
    }

    pub fn checks(&self) -> Vec<Measurement> {
        let list: ApiMeasurements =
            serde_json::from_value(self.get("/api/measurements")).expect("measurements");
        list.measurements
    }
}

impl Drop for Scsc {
    fn drop(&mut self) {
        self.stop();
    }
}

/// The whole answer with its head. `patience`: the longest wait for the next part of it.
fn ask(port: u16, path: &str, patience: Duration) -> io::Result<String> {
    let mut stream = TcpStream::connect(("127.0.0.1", port))?;
    stream.set_read_timeout(Some(patience))?;
    // HTTP/1.0: the answer ends with the connection and has no chunks.
    write!(
        stream,
        "GET {path} HTTP/1.0\r\nHost: 127.0.0.1:{port}\r\n\r\n"
    )?;
    let mut answer = String::new();
    stream.read_to_string(&mut answer)?;
    Ok(answer)
}

/// Whether the server with this database answers. A connection alone says little: another
/// program may have taken the port.
fn answers(port: u16, db: &Path) -> bool {
    let Ok(answer) = ask(port, "/api/info", FIRST_ANSWER) else {
        return false;
    };
    let body = answer.split_once("\r\n\r\n").map(|(_, body)| body);
    let info = body.and_then(|b| serde_json::from_str::<ApiInfo>(b).ok());
    info.is_some_and(|i| Path::new(&i.db_path) == db)
}

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    listener.local_addr().expect("its address").port()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_foreign_server_on_the_port_is_not_taken_for_the_own_one() {
        let mut scsc = Scsc::empty();
        scsc.stop();
        // It accepts connections but never answers.
        let foreign = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
        scsc.port = foreign.local_addr().expect("its address").port();
        assert!(!scsc.start(), "the port belongs to another program");
        assert!(scsc.server.is_none(), "nothing is left to end");
        drop(foreign);
        assert!(scsc.start(), "the port is free again");
    }
}
