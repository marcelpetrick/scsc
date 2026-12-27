// SPDX-License-Identifier: GPL-3.0-or-later
//! A tiny HTTP server on 127.0.0.1 that can also misbehave.

use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy)]
pub enum Mode {
    Normal,
    Text(&'static str),
    Status(u16),
    /// Answers this many requests, HEAD not counted, and refuses the others.
    StatusAfter(usize, u16),
    /// Refuses all requests: the first one when this many are there, the others after this time.
    LateRefusal(usize, Duration, u16),
    /// Ignores the wanted range and sends 200 with much data.
    WholeFile,
    /// Accepts the request, then nothing.
    Hang,
    /// Promises everything, closes after this many bytes.
    EarlyEnd(u64),
    /// Reads a part of an upload, then closes without an answer.
    CutUpload,
    /// Bytes per 10 ms.
    Slow(usize),
    /// Takes an upload at this many bytes per second on each connection.
    Steady(u64),
    SlowHead(Duration),
    /// Answers an upload later.
    LateAnswer(Duration),
}

#[derive(Default)]
struct Seen {
    sent: AtomicU64,
    received: AtomicU64,
    /// Requests without HEAD.
    orders: AtomicUsize,
    /// Heads of the requests in lower case.
    requests: Mutex<Vec<String>>,
}

pub struct TestServer {
    address: SocketAddr,
    seen: Arc<Seen>,
}

impl TestServer {
    pub fn start(mode: Mode) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind to localhost");
        let address = listener.local_addr().expect("address");
        let seen = Arc::new(Seen::default());
        let shared = Arc::clone(&seen);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let seen = Arc::clone(&shared);
                thread::spawn(move || while serve(&stream, mode, &seen).is_some() {});
            }
        });
        TestServer { address, seen }
    }

    pub fn url(&self, path: &str) -> String {
        format!("http://{}{path}", self.address)
    }

    pub fn port(&self) -> u16 {
        self.address.port()
    }

    pub fn sent(&self) -> u64 {
        self.seen.sent.load(Ordering::SeqCst)
    }

    /// Runs the work while a file below `root` plays the counter of the network interface: all
    /// bytes that this server took, with 5 % for headers.
    pub fn while_counted<T>(&self, root: &Path, interface: &str, work: impl FnOnce() -> T) -> T {
        let folder = root.join(format!("sys/class/net/{interface}/statistics"));
        fs::create_dir_all(&folder).unwrap();
        let count = || {
            fs::write(
                folder.join("new"),
                (self.received() * 105 / 100).to_string(),
            )
            .unwrap();
            fs::rename(folder.join("new"), folder.join("tx_bytes")).unwrap();
        };
        count();
        thread::scope(|scope| {
            let (sender, done) = mpsc::channel::<()>();
            scope.spawn(move || {
                let tick = Duration::from_millis(2);
                while done.recv_timeout(tick) == Err(RecvTimeoutError::Timeout) {
                    count();
                }
            });
            // Dropped at the end, also when the work panics.
            let _sender = sender;
            work()
        })
    }

    pub fn received(&self) -> u64 {
        self.seen.received.load(Ordering::SeqCst)
    }

    pub fn requests(&self) -> Vec<String> {
        self.seen.requests.lock().expect("lock").clone()
    }
}

/// Handles one request. `None` closes the connection.
fn serve(mut stream: &TcpStream, mode: Mode, seen: &Seen) -> Option<()> {
    let head = read_head(stream)?;
    seen.requests.lock().ok()?.push(head.clone());
    if head.starts_with("head ") {
        if let Mode::SlowHead(time) = mode {
            thread::sleep(time);
        }
        return stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n")
            .ok();
    }
    let order = seen.orders.fetch_add(1, Ordering::SeqCst);
    if let Mode::Hang = mode {
        // Until the client gives up and closes.
        thread::sleep(Duration::from_secs(5));
        return None;
    }
    if let Mode::CutUpload = mode {
        stream.read_exact(&mut [0; 50_000]).ok()?;
        return None;
    }
    if let Some(length) = after(&head, "content-length: ") {
        if let Mode::Steady(rate) = mode {
            take_steadily(stream, length, rate, seen)?;
        } else {
            let body = std::io::copy(&mut stream.take(length), &mut std::io::sink()).ok()?;
            seen.received.fetch_add(body, Ordering::SeqCst);
        }
    }
    match mode {
        Mode::StatusAfter(good, code) if order >= good => return refuse(stream, code),
        Mode::Status(code) => return refuse(stream, code),
        Mode::LateRefusal(all, time, code) => {
            let start = Instant::now();
            let enough = || order == 0 && seen.orders.load(Ordering::SeqCst) >= all;
            while start.elapsed() < time && !enough() {
                thread::sleep(Duration::from_millis(1));
            }
            return refuse(stream, code);
        }
        Mode::WholeFile => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5000000\r\n\r\n");
            let _ = stream.write_all(&vec![7; 5_000_000]);
            return None;
        }
        Mode::Text(text) => {
            let text = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{text}",
                text.len()
            );
            return stream.write_all(text.as_bytes()).ok();
        }
        Mode::LateAnswer(time) => thread::sleep(time),
        _ => {}
    }
    let code = if head.contains("range: bytes=") {
        206
    } else {
        200
    };
    send_data(stream, mode, wanted(&head), code, seen)
}

fn refuse(mut stream: &TcpStream, code: u16) -> Option<()> {
    let text = format!("HTTP/1.1 {code} No\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(text.as_bytes()).ok()
}

/// Reads like a line with a fixed rate behind it. A late wake-up is made up for.
fn take_steadily(mut stream: &TcpStream, length: u64, rate: u64, seen: &Seen) -> Option<()> {
    let start = Instant::now();
    let mut buffer = [0; 16 * 1024];
    let mut done = 0;
    while done < length {
        let due = (start.elapsed().as_millis() as u64 * rate / 1000).min(length);
        if due <= done {
            thread::sleep(Duration::from_millis(2));
            continue;
        }
        let most = (due - done).min(buffer.len() as u64) as usize;
        stream.read_exact(&mut buffer[..most]).ok()?;
        done += most as u64;
        seen.received.fetch_add(most as u64, Ordering::SeqCst);
    }
    Some(())
}

fn send_data(
    mut stream: &TcpStream,
    mode: Mode,
    length: u64,
    code: u16,
    seen: &Seen,
) -> Option<()> {
    let head = format!("HTTP/1.1 {code} OK\r\nContent-Length: {length}\r\n\r\n");
    stream.write_all(head.as_bytes()).ok()?;
    let (end, piece) = match mode {
        Mode::EarlyEnd(bytes) => (length.min(bytes), 64 * 1024),
        Mode::Slow(bytes) => (length, bytes),
        _ => (length, 64 * 1024),
    };
    let data = vec![7; piece];
    let mut left = end;
    while left > 0 {
        let count = left.min(piece as u64);
        // Counted first: the client can be done before this thread runs again.
        seen.sent.fetch_add(count, Ordering::SeqCst);
        stream.write_all(&data[..count as usize]).ok()?;
        left -= count;
        if let Mode::Slow(_) = mode {
            thread::sleep(Duration::from_millis(10));
        }
    }
    (end == length).then_some(())
}

fn read_head(mut stream: &TcpStream) -> Option<String> {
    let mut head = Vec::new();
    let mut byte = [0];
    while !head.ends_with(b"\r\n\r\n") {
        stream.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    Some(String::from_utf8_lossy(&head).to_lowercase())
}

fn after(head: &str, key: &str) -> Option<u64> {
    let rest = head.split_once(key)?.1;
    let end = rest
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(rest.len());
    rest[..end].parse().ok()
}

/// Size from `?bytes=` or from the range; an upload gets an empty answer.
fn wanted(head: &str) -> u64 {
    if let Some(range) = head.split_once("range: bytes=").map(|r| r.1) {
        let first = after(head, "range: bytes=").unwrap_or(0);
        let last = after(range, "-").unwrap_or(0);
        return last + 1 - first;
    }
    after(head, "?bytes=").unwrap_or(0)
}
