// SPDX-License-Identifier: GPL-3.0-or-later
//! A headless browser with its own empty profile, controlled over the DevTools protocol.

use std::env;
use std::ffi::OsString;
use std::io::{BufRead, BufReader};
use std::net::TcpStream;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tungstenite::{Message, WebSocket};

const PROGRAMS: [&str; 3] = ["chromium", "google-chrome-stable", "google-chrome"];
const START: Duration = Duration::from_secs(20);
const ANSWER: Duration = Duration::from_secs(30);
const FLAGS: [&str; 11] = [
    "--headless=new",
    "--remote-debugging-port=0",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-sync",
    "--disable-extensions",
    "--hide-scrollbars",
    "--force-color-profile=srgb",
    // Nothing but this computer can be reached, not even by the browser itself.
    "--host-resolver-rules=MAP * ~NOTFOUND , EXCLUDE 127.0.0.1",
];

pub struct Browser {
    child: Child,
    socket: WebSocket<TcpStream>,
    last_id: u64,
    /// Sessions of all tabs, in the order in which they were opened.
    tabs: Vec<String>,
    /// The tab that gets the commands. `None`: the browser itself.
    session: Option<String>,
    events: Vec<Value>,
    folder: TempDir,
}

impl Browser {
    /// Uses `CHROME`, or else the first known browser that starts.
    pub fn start() -> Self {
        let programs: Vec<OsString> = match env::var_os("CHROME") {
            Some(path) => vec![path],
            None => PROGRAMS.iter().map(OsString::from).collect(),
        };
        let mut problems = Vec::new();
        for program in &programs {
            match Self::launch(program) {
                Ok(browser) => return browser,
                Err(e) => problems.push(format!("{}: {e}", program.display())),
            }
        }
        panic!(
            "no browser starts; install Chrome or Chromium, or set CHROME\n{}",
            problems.join("\n")
        );
    }

    fn launch(program: &OsString) -> Result<Self, String> {
        let folder = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut child = Command::new(program)
            .args(FLAGS)
            .arg(format!("--user-data-dir={}", folder.path().display()))
            .arg("about:blank")
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| e.to_string())?;
        let socket = match address(&mut child).and_then(|url| connect(&url)) {
            Ok(socket) => socket,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
        };
        let mut browser = Self {
            child,
            socket,
            last_id: 0,
            tabs: Vec::new(),
            session: None,
            events: Vec::new(),
            folder,
        };
        browser.open_tab();
        let folder = browser.downloads();
        std::fs::create_dir(&folder).expect("a folder for downloads");
        let rule = json!({
            "behavior": "allow", "downloadPath": folder, "eventsEnabled": true
        });
        browser.call("Browser.setDownloadBehavior", rule);
        Ok(browser)
    }

    /// Opens an empty tab in the same profile. It comes to the front and gets the commands.
    pub fn open_tab(&mut self) {
        // A tab may not open others, only the browser may.
        self.session = None;
        let target = self.call("Target.createTarget", json!({"url": "about:blank"}));
        let attach = json!({"targetId": target["targetId"], "flatten": true});
        let session = self.call("Target.attachToTarget", attach);
        let session = session["sessionId"].as_str().expect("a session");
        self.tabs.push(session.to_string());
        self.show_tab(self.tabs.len() - 1);
        for domain in ["Page", "Runtime", "Log", "Network"] {
            self.call(&format!("{domain}.enable"), json!({}));
        }
    }

    /// Brings a tab to the front and sends it the commands from now on. 0 is the first one.
    /// A tab behind another one draws no frames, so nobody may wait for them there.
    pub fn show_tab(&mut self, number: usize) {
        self.session = Some(self.tabs[number].clone());
        self.call("Page.bringToFront", json!({}));
    }

    /// Fetches the events that all tabs have reported so far.
    pub fn collect(&mut self) {
        let front = self.session.clone();
        for tab in self.tabs.clone() {
            self.session = Some(tab);
            self.call("Runtime.evaluate", json!({"expression": "true"}));
        }
        self.session = front;
    }

    pub fn downloads(&self) -> std::path::PathBuf {
        self.folder.path().join("downloads")
    }

    /// Sends a command and waits for its answer. Events that come before it are kept.
    #[track_caller]
    pub fn call(&mut self, method: &str, params: Value) -> Value {
        self.last_id += 1;
        let id = self.last_id;
        let mut command = json!({"id": id, "method": method, "params": params});
        if let Some(session) = &self.session {
            command["sessionId"] = json!(session);
        }
        self.socket
            .send(Message::text(command.to_string()))
            .unwrap_or_else(|e| panic!("{method}: {e}"));
        let end = Instant::now() + ANSWER;
        while Instant::now() < end {
            let message = self
                .socket
                .read()
                .unwrap_or_else(|e| panic!("{method}: {e}"));
            let Message::Text(text) = message else {
                continue;
            };
            let mut answer: Value = serde_json::from_str(&text).expect("JSON from the browser");
            if answer["id"] == json!(id) {
                assert!(answer["error"].is_null(), "{method}: {}", answer["error"]);
                return answer["result"].take();
            }
            if answer["method"].is_string() {
                self.events.push(answer);
            }
        }
        panic!("{method}: no answer from the browser");
    }

    /// All events so far with this name, from all tabs, as their parameters.
    pub fn events<'a>(&'a self, name: &'a str) -> impl Iterator<Item = &'a Value> {
        self.events
            .iter()
            .filter(move |e| e["method"] == name)
            .map(|e| &e["params"])
    }

    fn ended(&mut self) -> bool {
        !matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Browser {
    /// Asks the browser to end, so that it also ends its helpers and frees its folder.
    fn drop(&mut self) {
        let close = json!({"id": self.last_id + 1, "method": "Browser.close"});
        let _ = self.socket.send(Message::text(close.to_string()));
        let end = Instant::now() + Duration::from_secs(5);
        while !self.ended() && Instant::now() < end {
            thread::sleep(Duration::from_millis(20));
        }
        if !self.ended() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

/// The browser writes its address to stderr. The thread reads on, because a full pipe would
/// stop the browser.
fn address(child: &mut Child) -> Result<String, String> {
    let stderr = child.stderr.take().ok_or("no error output")?;
    let (send, receive) = mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(url) = line.strip_prefix("DevTools listening on ") {
                let _ = send.send(url.to_string());
            }
        }
    });
    receive
        .recv_timeout(START)
        .map_err(|_| "it gave no DevTools address".to_string())
}

fn connect(url: &str) -> Result<WebSocket<TcpStream>, String> {
    let host = url
        .strip_prefix("ws://")
        .and_then(|rest| rest.split('/').next())
        .ok_or_else(|| format!("odd address {url}"))?;
    let stream = TcpStream::connect(host).map_err(|e| e.to_string())?;
    stream
        .set_read_timeout(Some(ANSWER))
        .map_err(|e| e.to_string())?;
    let (socket, _) = tungstenite::client(url, stream).map_err(|e| e.to_string())?;
    Ok(socket)
}
