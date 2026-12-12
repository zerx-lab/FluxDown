//! End-to-end relay tests: the built relay talks to a stand-in App endpoint (a Unix socket under
//! a private `HOME`), driven through stdin/stdout like a browser would.

#![cfg(unix)]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::io::{ErrorKind, Read, Write};
use std::net::Shutdown;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

const REPLY_TIMEOUT: Duration = Duration::from_secs(10);
const EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// A private home directory. Kept short and under `/tmp`: the socket path below it must fit
/// `sun_path` (104 bytes on macOS), which the per-user temp dir already nearly fills.
struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        let path = PathBuf::from(format!(
            "/tmp/fdnmh-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::SeqCst)
        ));
        std::fs::create_dir_all(&path).expect("create home");
        Self(path)
    }

    /// Same location as the relay's `socket_path_under`.
    fn socket(&self) -> PathBuf {
        let data_dir = if cfg!(target_os = "macos") {
            self.0.join("Library/Application Support/fluxdown")
        } else {
            self.0.join(".local/share/fluxdown")
        };
        data_dir.join("ipc").join("fluxdown.sock")
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != ErrorKind::NotFound
        {
            eprintln!("best-effort test directory cleanup: {error}");
        }
    }
}

fn read_frame(reader: &mut impl Read) -> Option<Vec<u8>> {
    let mut length = [0_u8; 4];
    reader.read_exact(&mut length).ok()?;
    let mut payload = vec![0_u8; u32::from_le_bytes(length) as usize];
    reader.read_exact(&mut payload).ok()?;
    Some(payload)
}

fn write_frame(writer: &mut impl Write, value: &Value) -> std::io::Result<()> {
    let payload = serde_json::to_vec(value).expect("serialize frame");
    writer.write_all(&(payload.len() as u32).to_le_bytes())?;
    writer.write_all(&payload)?;
    writer.flush()
}

/// Stand-in for the agent's NMH endpoint: answers pings but closes the request connection
/// without answering downloads. Dropping it closes the listener and every connection, like
/// the App's process exiting (the socket file stays behind, as after a crash).
struct FakeApp {
    stop: Arc<AtomicBool>,
    connections: Arc<Mutex<Vec<UnixStream>>>,
    accept: Option<JoinHandle<()>>,
    received_downloads: Arc<AtomicUsize>,
}

impl FakeApp {
    fn start(home: &Home) -> Self {
        let socket = home.socket();
        std::fs::create_dir_all(socket.parent().expect("socket dir")).expect("create ipc dir");
        let listener = UnixListener::bind(&socket).expect("bind endpoint");
        listener.set_nonblocking(true).expect("nonblocking accept");
        let stop = Arc::new(AtomicBool::new(false));
        let connections = Arc::new(Mutex::new(Vec::new()));
        let received_downloads = Arc::new(AtomicUsize::new(0));
        let accept = thread::spawn({
            let stop = Arc::clone(&stop);
            let connections = Arc::clone(&connections);
            let received_downloads = Arc::clone(&received_downloads);
            move || {
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            stream.set_nonblocking(false).expect("blocking connection");
                            connections
                                .lock()
                                .expect("connections")
                                .push(stream.try_clone().expect("clone connection"));
                            let received_downloads = Arc::clone(&received_downloads);
                            thread::spawn(move || serve_connection(stream, &received_downloads));
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("accept failed: {error}"),
                    }
                }
            }
        });
        Self {
            stop,
            connections,
            accept: Some(accept),
            received_downloads,
        }
    }

    /// Wait until the relay holds `count` connections (its request connection, then its watch).
    fn wait_for_connections(&self, count: usize) {
        let deadline = Instant::now() + REPLY_TIMEOUT;
        while self.connections.lock().expect("connections").len() < count {
            assert!(
                Instant::now() < deadline,
                "the relay never opened connection #{count}"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// Close one accepted connection (in accept order) while the endpoint keeps listening.
    fn close_connection(&self, index: usize) {
        self.connections.lock().expect("connections")[index]
            .shutdown(Shutdown::Both)
            .expect("close connection");
    }
}

impl Drop for FakeApp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(accept) = self.accept.take()
            && accept.join().is_err()
        {
            eprintln!("the stand-in App's accept loop panicked");
        }
        let Ok(mut connections) = self.connections.lock() else {
            eprintln!("the stand-in App's connection list is poisoned");
            return;
        };
        for connection in connections.drain(..) {
            if let Err(error) = connection.shutdown(Shutdown::Both)
                && error.kind() != ErrorKind::NotConnected
            {
                eprintln!("closing a stand-in App connection failed: {error}");
            }
        }
    }
}

fn serve_connection(mut stream: UnixStream, received_downloads: &AtomicUsize) {
    while let Some(frame) = read_frame(&mut stream) {
        let request: Value = serde_json::from_slice(&frame).expect("request is JSON");
        if matches!(
            request["action"].as_str(),
            Some("download" | "batch_download")
        ) {
            received_downloads.fetch_add(1, Ordering::SeqCst);
            stream
                .shutdown(Shutdown::Both)
                .expect("lose download reply");
            return;
        }
        let reply = json!({ "success": true, "message": "pong", "msg_id": request["msg_id"] });
        if write_frame(&mut stream, &reply).is_err() {
            return;
        }
    }
}

/// The relay under test, launched the way a browser launches it.
struct Relay {
    child: Child,
    stdin: Option<ChildStdin>,
    replies: mpsc::Receiver<Value>,
}

impl Relay {
    fn spawn(home: &Home) -> Self {
        let mut child = Command::new(env!("CARGO_BIN_EXE_fluxdown_nmh"))
            .arg("chrome-extension://relay-test/")
            .env("HOME", &home.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn relay");
        let stdin = child.stdin.take();
        let mut stdout = child.stdout.take().expect("relay stdout");
        let (sender, replies) = mpsc::channel();
        thread::spawn(move || {
            while let Some(frame) = read_frame(&mut stdout) {
                let reply = serde_json::from_slice(&frame).expect("reply is JSON");
                if sender.send(reply).is_err() {
                    return;
                }
            }
        });
        Self {
            child,
            stdin,
            replies,
        }
    }

    fn ping(&mut self, msg_id: u64) -> Value {
        self.request(json!({ "action": "ping", "msg_id": msg_id }))
    }

    fn request(&mut self, frame: Value) -> Value {
        let stdin = self.stdin.as_mut().expect("relay stdin is open");
        write_frame(stdin, &frame).expect("send request");
        self.replies
            .recv_timeout(REPLY_TIMEOUT)
            .expect("the relay answers every request")
    }

    fn is_running(&mut self) -> bool {
        self.child.try_wait().expect("poll relay").is_none()
    }

    fn wait_exit(&mut self, limit: Duration) -> Option<ExitStatus> {
        let deadline = Instant::now() + limit;
        loop {
            if let Some(status) = self.child.try_wait().expect("poll relay") {
                return Some(status);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Drop for Relay {
    fn drop(&mut self) {
        if matches!(self.child.try_wait(), Ok(None))
            && let Err(error) = self.child.kill()
        {
            eprintln!("killing the relay failed: {error}");
        }
        if let Err(error) = self.child.wait() {
            eprintln!("reaping the relay failed: {error}");
        }
    }
}

fn pong(msg_id: u64) -> Value {
    json!({ "success": true, "message": "pong", "msg_id": msg_id })
}

fn app_not_running(msg_id: u64) -> Value {
    json!({ "success": false, "message": "app_not_running", "msg_id": msg_id })
}

/// Scoop refuses to update while `fluxdown_nmh` still runs from the install directory, and the
/// browser keeps its port (and so the relay) open for as long as it likes: the relay has to go
/// when the App does.
#[test]
fn an_idle_relay_exits_as_soon_as_the_app_does() {
    let home = Home::new();
    let app = FakeApp::start(&home);
    let mut relay = Relay::spawn(&home);

    assert_eq!(relay.ping(1), pong(1));
    app.wait_for_connections(2);
    // The watch is a connection of its own: requests keep flowing next to it.
    assert_eq!(relay.ping(2), pong(2));
    assert!(relay.is_running());

    drop(app);
    let status = relay
        .wait_exit(EXIT_TIMEOUT)
        .expect("the relay outlived the App with its port still open");
    assert!(status.success(), "{status}");
}

/// Losing the watch connection alone says nothing about the App: the relay re-checks the
/// endpoint and keeps serving.
#[test]
fn a_relay_stays_while_the_app_is_still_reachable() {
    let home = Home::new();
    let app = FakeApp::start(&home);
    let mut relay = Relay::spawn(&home);

    assert_eq!(relay.ping(1), pong(1));
    app.wait_for_connections(2);
    app.close_connection(1);
    // The re-check replaces the request connection.
    app.wait_for_connections(3);

    assert_eq!(relay.ping(2), pong(2));
    assert!(relay.is_running());
}

#[test]
fn a_missing_batch_receipt_is_uncertain_even_if_the_agent_remains_available() {
    let home = Home::new();
    let app = FakeApp::start(&home);
    let mut relay = Relay::spawn(&home);

    assert_eq!(
        relay.request(json!({ "action": "batch_download", "msg_id": 1, "items": [] })),
        app_not_running(1)
    );
    assert_eq!(relay.ping(2), pong(2));
    assert_eq!(app.received_downloads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_download_with_a_lost_reply_is_not_reported_unsent_or_replayed() {
    let home = Home::new();
    let app = FakeApp::start(&home);
    let mut relay = Relay::spawn(&home);

    assert_eq!(relay.ping(1), pong(1));
    assert_eq!(
        relay.request(json!({ "action": "download", "msg_id": 2 })),
        app_not_running(2)
    );
    assert_eq!(relay.ping(3), pong(3));
    assert_eq!(app.received_downloads.load(Ordering::SeqCst), 1);
}

#[test]
fn a_relay_exits_when_the_extension_closes_the_port() {
    let home = Home::new();
    let _app = FakeApp::start(&home);
    let mut relay = Relay::spawn(&home);

    assert_eq!(relay.ping(1), pong(1));
    relay.stdin = None;
    let status = relay
        .wait_exit(EXIT_TIMEOUT)
        .expect("the relay ignored a closed port");
    assert!(status.success(), "{status}");
}

/// A relay launched by a status poll while the App is not running must not stay forever either.
#[test]
#[ignore = "waits out the relay's 60 s quiet period"]
fn a_relay_without_an_app_exits_after_a_quiet_minute() {
    let home = Home::new();
    let mut relay = Relay::spawn(&home);

    assert_eq!(relay.ping(1), app_not_running(1));
    thread::sleep(Duration::from_secs(5));
    assert!(relay.is_running(), "a poll must not cost a relay launch");

    let status = relay
        .wait_exit(Duration::from_secs(70))
        .expect("the relay kept running without an App");
    assert!(status.success(), "{status}");
}
