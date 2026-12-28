// SPDX-License-Identifier: GPL-3.0-or-later

//! A small HTTP/1.1 server for one trusted user and untrusted requests.
//!
//! One request per connection, GET and HEAD only, no bodies. Everything a client can
//! influence has a limit: the size of the request, the time, the number of connections.

use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

/// Most bytes of the request line and headers together.
const MAX_HEAD: usize = 16 * 1024;
/// Further clients wait in the queue of the system until one of these is done.
const MAX_CONNECTIONS: usize = 32;
/// Time that running requests get when the server ends.
const STOP_WAIT: Duration = Duration::from_millis(500);
/// Pause after the system could not give us a connection, for example without free files.
const ACCEPT_RETRY: Duration = Duration::from_millis(100);
const CHUNK: usize = 64 * 1024;

/// Time for a whole request. A slow client cannot extend it by sending byte after byte.
#[derive(Debug, Clone, Copy)]
pub struct Timing {
    pub read: Duration,
    pub write: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            read: Duration::from_secs(5),
            write: Duration::from_secs(30),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub struct Request {
    pub method: String,
    /// Path and query as sent.
    pub target: String,
    hosts: Vec<String>,
}

impl Request {
    /// The `Host` header, if there is exactly one.
    pub fn host(&self) -> Option<&str> {
        match self.hosts.as_slice() {
            [host] => Some(host),
            _ => None,
        }
    }
}

/// A request that never reaches the program: status and reason.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Refusal(pub u16, pub &'static str);

pub struct Response {
    pub status: u16,
    pub headers: Vec<(&'static str, &'static str)>,
    pub body: std::borrow::Cow<'static, [u8]>,
}

/// A running server.
pub struct Server {
    pub address: SocketAddr,
    shared: Arc<Shared>,
}

impl Server {
    /// Listens on 127.0.0.1. Port 0 takes any free port.
    pub fn start<H>(port: u16, timing: Timing, handler: H) -> io::Result<Self>
    where
        H: Fn(Result<Request, Refusal>) -> Response + Send + Sync + 'static,
    {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let address = listener.local_addr()?;
        let shared = Arc::new(Shared::default());
        shared.state().listening = true;
        let of_thread = shared.clone();
        thread::spawn(move || {
            let accept = || listener.accept().map(|(stream, _)| stream);
            accept_loop(&of_thread, accept, timing, &Arc::new(handler));
            // The port must be free before anybody hears that we are done.
            drop(listener);
            of_thread.state().listening = false;
            of_thread.changed.notify_all();
        });
        Ok(Self { address, shared })
    }

    /// Frees the port. Gives running requests a moment, but does not wait for slow clients.
    pub fn stop(self) {
        self.shared.state().stopping = true;
        self.shared.changed.notify_all();
        // Wakes up the thread that waits for a client.
        let _ = TcpStream::connect_timeout(&self.address, STOP_WAIT);
        let busy = |state: &mut State| state.listening || state.open > 0;
        drop(
            self.shared
                .changed
                .wait_timeout_while(self.shared.state(), STOP_WAIT, busy),
        );
    }
}

#[derive(Default)]
struct State {
    stopping: bool,
    listening: bool,
    open: usize,
}

#[derive(Default)]
struct Shared {
    state: Mutex<State>,
    changed: Condvar,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a free place. `None` when the server ends.
    fn enter(self: &Arc<Self>) -> Option<Place> {
        let full = |state: &mut State| !state.stopping && state.open >= MAX_CONNECTIONS;
        let mut state = self
            .changed
            .wait_while(self.state(), full)
            .unwrap_or_else(PoisonError::into_inner);
        if state.stopping {
            return None;
        }
        state.open += 1;
        Some(Place(self.clone()))
    }

    fn pause(&self, time: Duration) {
        let going_on = |state: &mut State| !state.stopping;
        drop(
            self.changed
                .wait_timeout_while(self.state(), time, going_on),
        );
    }
}

/// One of the `MAX_CONNECTIONS`. Free again when dropped, also after a panic.
struct Place(Arc<Shared>);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.state().open -= 1;
        self.0.changed.notify_all();
    }
}

fn accept_loop<H>(
    shared: &Arc<Shared>,
    mut accept: impl FnMut() -> io::Result<TcpStream>,
    timing: Timing,
    handler: &Arc<H>,
) where
    H: Fn(Result<Request, Refusal>) -> Response + Send + Sync + 'static,
{
    let mut trouble = false;
    while let Some(place) = shared.enter() {
        let served = accept().and_then(|stream| {
            let handler = handler.clone();
            thread::Builder::new().spawn(move || {
                let _place = place;
                serve(stream, timing, &*handler);
            })
        });
        match served {
            Ok(_) => trouble = false,
            Err(e) => {
                // One message, not ten per second.
                if !std::mem::replace(&mut trouble, true) {
                    let _ = writeln!(
                        io::stderr(),
                        "scsc: the dashboard cannot take a connection ({e}); will try again"
                    );
                }
                shared.pause(ACCEPT_RETRY);
            }
        }
    }
}

fn serve(
    mut stream: TcpStream,
    timing: Timing,
    handler: &impl Fn(Result<Request, Refusal>) -> Response,
) {
    // No answer for a client that has gone.
    let Some(request) = read_request(&mut stream, Instant::now() + timing.read) else {
        return;
    };
    let head_only = request.as_ref().is_ok_and(|r| r.method == "HEAD");
    // A crash while answering is told to the client and hurts nobody else.
    let response = catch_unwind(AssertUnwindSafe(|| handler(request))).unwrap_or_else(|_| {
        let crashed = Refusal(500, "the request crashed; see the terminal");
        handler(Err(crashed))
    });
    let deadline = Instant::now() + timing.write;
    let _ = send(&mut stream, &response, head_only, deadline);
}

/// `None`: the client went away.
fn read_request(stream: &mut TcpStream, deadline: Instant) -> Option<Result<Request, Refusal>> {
    let mut head = Vec::new();
    let mut part = [0; 2_048];
    loop {
        if head.len() >= MAX_HEAD {
            return Some(Err(Refusal(431, "the request is too long")));
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Some(Err(Refusal(408, "the request took too long")));
        }
        stream.set_read_timeout(Some(left)).ok()?;
        match stream.read(&mut part) {
            Ok(0) => return None,
            Ok(n) => {
                // The end mark may be split between two parts.
                let from = head.len().saturating_sub(3);
                head.extend(part.iter().take(n));
                if let Some(end) = head[from..].windows(4).position(|w| w == b"\r\n\r\n") {
                    return Some(parse(&head[..from + end]));
                }
            }
            Err(e) if is_timeout(&e) || e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

fn parse(head: &[u8]) -> Result<Request, Refusal> {
    const BAD: Refusal = Refusal(400, "this is not a valid request");
    let text = str::from_utf8(head).map_err(|_| BAD)?;
    let mut lines = text.split("\r\n");
    let words: Vec<&str> = lines.next().unwrap_or_default().split(' ').collect();
    let [method, target, version] = words[..] else {
        return Err(BAD);
    };
    if !matches!(version, "HTTP/1.1" | "HTTP/1.0") {
        return Err(Refusal(505, "only HTTP/1.1 is possible"));
    }
    if method.is_empty() || !target.starts_with('/') {
        return Err(BAD);
    }
    let mut hosts = Vec::new();
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(BAD)?;
        if name.is_empty() || name.contains(char::is_whitespace) {
            return Err(BAD);
        }
        if name.eq_ignore_ascii_case("host") {
            hosts.push(value.trim().to_string());
        }
    }
    Ok(Request {
        method: method.into(),
        target: target.into(),
        hosts,
    })
}

fn send(
    stream: &mut TcpStream,
    response: &Response,
    head_only: bool,
    deadline: Instant,
) -> io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\n",
        response.status,
        phrase(response.status)
    );
    for (name, value) in &response.headers {
        head += &format!("{name}: {value}\r\n");
    }
    head += &format!(
        "Content-Length: {}\r\nConnection: close\r\n\r\n",
        response.body.len()
    );
    write_until(stream, head.as_bytes(), deadline)?;
    if !head_only {
        write_until(stream, &response.body, deadline)?;
    }
    Ok(())
}

fn write_until(stream: &mut TcpStream, data: &[u8], deadline: Instant) -> io::Result<()> {
    for mut part in data.chunks(CHUNK) {
        while !part.is_empty() {
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Err(ErrorKind::TimedOut.into());
            }
            stream.set_write_timeout(Some(left))?;
            let sent = stream.write(part)?;
            part = part.get(sent..).unwrap_or_default();
        }
    }
    Ok(())
}

fn phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        _ => "Refused",
    }
}

#[cfg(test)]
mod tests {
    use std::os::fd::OwnedFd;

    use super::*;

    const QUICK: Timing = Timing {
        read: Duration::from_millis(300),
        write: Duration::from_millis(300),
    };

    /// Answers with the target, or with the reason of a refusal.
    fn echo(request: Result<Request, Refusal>) -> Response {
        let (status, body) = match request {
            Ok(request) => (200, request.target),
            Err(Refusal(status, reason)) => (status, reason.into()),
        };
        Response {
            status,
            headers: Vec::new(),
            body: body.into_bytes().into(),
        }
    }

    fn connect(address: SocketAddr) -> TcpStream {
        let stream = TcpStream::connect(address).unwrap();
        let time = Some(Duration::from_secs(10));
        stream.set_read_timeout(time).unwrap();
        stream.set_write_timeout(time).unwrap();
        stream
    }

    fn answer(stream: &mut TcpStream) -> String {
        let mut answer = Vec::new();
        // The end may be a reset, if we sent more than was read.
        let _ = stream.read_to_end(&mut answer);
        String::from_utf8(answer).unwrap()
    }

    fn ask(address: SocketAddr, text: &str) -> String {
        let mut stream = connect(address);
        stream.write_all(text.as_bytes()).unwrap();
        answer(&mut stream)
    }

    #[test]
    fn requests_are_read_strictly() {
        let good = parse(b"GET /a?b HTTP/1.1\r\nhOST:  x:1 \r\nA: b:c").unwrap();
        assert_eq!(
            (good.method.as_str(), good.target.as_str()),
            ("GET", "/a?b")
        );
        assert_eq!(good.host(), Some("x:1"));
        assert_eq!(parse(b"GET / HTTP/1.0").unwrap().host(), None);
        let twice = parse(b"GET / HTTP/1.1\r\nHost: a\r\nHost: a").unwrap();
        assert_eq!(twice.host(), None);
        for (text, status) in [
            (&b""[..], 400),
            (b"GET", 400),
            (b"GET /", 400),
            (b"GET  / HTTP/1.1", 400),
            (b" / HTTP/1.1", 400),
            (b"GET http://localhost/ HTTP/1.1", 400),
            (b"GET / HTTP/1.1\r\nno colon", 400),
            (b"GET / HTTP/1.1\r\nHost : a", 400),
            (b"GET / HTTP/1.1\r\n: a", 400),
            (b"GET / HTTP/1.1\r\nHost: \xff", 400),
            (b"GET / HTTP/2", 505),
        ] {
            assert_eq!(parse(text).unwrap_err().0, status, "{text:?}");
        }
    }

    #[test]
    fn end_of_the_request_may_come_in_pieces() {
        let server = Server::start(0, Timing::default(), echo).unwrap();
        let mut stream = connect(server.address);
        for part in ["GET /x HT", "TP/1.1\r", "\n\r", "\n"] {
            stream.write_all(part.as_bytes()).unwrap();
            thread::sleep(Duration::from_millis(10));
        }
        let text = answer(&mut stream);
        assert!(text.starts_with("HTTP/1.1 200 OK\r\n"), "{text}");
        assert!(text.contains("Connection: close\r\n") && text.ends_with("\r\n\r\n/x"));
        server.stop();
    }

    #[test]
    fn long_and_slow_requests_are_refused() {
        let server = Server::start(0, QUICK, echo).unwrap();
        let long = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(20_000));
        assert!(ask(server.address, &long).contains(" 431 "));
        let fits = format!("GET /{} HTTP/1.1\r\n\r\n", "a".repeat(14_000));
        assert!(ask(server.address, &fits).contains(" 200 "));

        // A byte now and then does not extend the time.
        let begin = Instant::now();
        let mut stream = connect(server.address);
        while begin.elapsed() < Duration::from_secs(5) && stream.write_all(b"a").is_ok() {
            thread::sleep(Duration::from_millis(20));
        }
        assert!(begin.elapsed() < Duration::from_secs(2));
        let mut silent = connect(server.address);
        assert!(answer(&mut silent).contains(" 408 "));
        server.stop();
    }

    #[test]
    fn a_broken_connection_gets_no_answer() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let client = connect(listener.local_addr().unwrap());
        let (mut stream, _) = listener.accept().unwrap();
        // A client that goes away with an unread byte resets the connection.
        stream.write_all(b"x").unwrap();
        client.peek(&mut [0]).unwrap();
        drop(client);
        let deadline = Instant::now() + QUICK.read;
        assert_eq!(read_request(&mut stream, deadline), None);

        // Reading from a listening socket fails each time. Trying again until the deadline
        // would end with 408.
        let mut broken = TcpStream::from(OwnedFd::from(listener));
        let deadline = Instant::now() + QUICK.read;
        assert_eq!(read_request(&mut broken, deadline), None);
    }

    #[test]
    fn nothing_is_sent_after_the_deadline() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut client = connect(listener.local_addr().unwrap());
        let (mut stream, _) = listener.accept().unwrap();
        let error = write_until(&mut stream, b"late", Instant::now()).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::TimedOut);
        drop(stream);
        assert_eq!(answer(&mut client), "");
    }

    #[test]
    fn client_that_does_not_read_is_dropped() {
        let big = |_| Response {
            status: 200,
            headers: Vec::new(),
            body: vec![b'x'; 64 << 20].into(),
        };
        let server = Server::start(0, QUICK, big).unwrap();
        let mut lazy = connect(server.address);
        lazy.write_all(b"GET / HTTP/1.1\r\n\r\n").unwrap();
        let begin = Instant::now();
        thread::sleep(Duration::from_millis(50));
        while server.shared.state().open > 1 {
            assert!(begin.elapsed() < Duration::from_secs(5), "still busy");
            thread::sleep(Duration::from_millis(10));
        }
        assert!(answer(&mut lazy).len() < 64 << 20);
        server.stop();
    }

    #[test]
    fn more_clients_than_places_wait_for_their_turn() {
        let server = Server::start(0, QUICK, echo).unwrap();
        let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS + 5)
            .map(|_| connect(server.address))
            .collect();
        thread::sleep(Duration::from_millis(50));
        assert!(server.shared.state().open <= MAX_CONNECTIONS);
        assert!(ask(server.address, "GET /me HTTP/1.1\r\n\r\n").ends_with("/me"));
        drop(idle);
        server.stop();
    }

    #[test]
    fn failed_accept_is_not_the_end() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let shared = Arc::new(Shared::default());
        let of_thread = shared.clone();
        let worker = thread::spawn(move || {
            let mut failures = 3;
            let accept = || {
                if failures > 0 {
                    failures -= 1;
                    return Err(io::Error::other("too many open files, on purpose"));
                }
                listener.accept().map(|(stream, _)| stream)
            };
            accept_loop(&of_thread, accept, QUICK, &Arc::new(echo));
        });
        assert!(ask(address, "GET /alive HTTP/1.1\r\n\r\n").ends_with("/alive"));
        shared.state().stopping = true;
        shared.changed.notify_all();
        drop(TcpStream::connect(address));
        worker.join().unwrap();
    }

    #[test]
    fn stop_is_quick_when_all_places_are_taken() {
        let server = Server::start(0, Timing::default(), echo).unwrap();
        let address = server.address;
        let idle: Vec<TcpStream> = (0..MAX_CONNECTIONS * 2).map(|_| connect(address)).collect();
        thread::sleep(Duration::from_millis(100));
        let begin = Instant::now();
        server.stop();
        assert!(begin.elapsed() < Duration::from_millis(900));
        TcpListener::bind(address).unwrap();
        drop(idle);
    }

    #[test]
    fn crash_while_answering_is_an_error_answer_and_nothing_more() {
        let server = Server::start(0, QUICK, |request| {
            let crash = request.as_ref().is_ok_and(|r| r.target == "/crash");
            assert!(!crash, "on purpose");
            echo(request)
        })
        .unwrap();
        for _ in 0..MAX_CONNECTIONS * 2 {
            let text = ask(server.address, "GET /crash HTTP/1.1\r\n\r\n");
            assert!(text.contains(" 500 ") && text.contains("crashed"), "{text}");
        }
        assert!(ask(server.address, "GET /alive HTTP/1.1\r\n\r\n").ends_with("/alive"));
        server.stop();
    }
}
