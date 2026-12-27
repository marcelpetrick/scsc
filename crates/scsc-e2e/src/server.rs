// SPDX-License-Identifier: GPL-3.0-or-later
//! The program under test, with its own database and port.

use std::env;
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use scsc_core::{ApiMeasurements, Measurement};
use serde_json::Value;
use tempfile::TempDir;

const START: Duration = Duration::from_secs(20);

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
        let mut child = Command::new(&self.program)
            .arg("--db")
            .arg(&self.db)
            .args(["serve", "--port", &self.port.to_string()])
            .stdout(Stdio::null())
            .spawn()
            .expect("scsc serve starts");
        let end = Instant::now() + START;
        while TcpStream::connect(("127.0.0.1", self.port)).is_err() {
            let ended = child.try_wait().expect("the state of the server");
            if ended.is_some() {
                return false;
            }
            assert!(Instant::now() < end, "the server does not answer");
            thread::sleep(Duration::from_millis(20));
        }
        self.server = Some(child);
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
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).expect("a connection");
        let host = format!("127.0.0.1:{}", self.port);
        // HTTP/1.0: the answer ends with the connection and has no chunks.
        write!(stream, "GET {path} HTTP/1.0\r\nHost: {host}\r\n\r\n").expect("a request");
        let mut answer = String::new();
        stream.read_to_string(&mut answer).expect("an answer");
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

fn free_port() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a free port");
    listener.local_addr().expect("its address").port()
}
