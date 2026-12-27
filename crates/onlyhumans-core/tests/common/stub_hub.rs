//! A stub of the site's hub, on a loopback port, for the core's own tests.
//!
//! It speaks the routes `hub.rs` speaks — `/api/hub/reg`, `/presence`,
//! `/room`, `/lookup`, `/inbox` — and keeps what it is given the way the
//! real one does: dumb storage, no check of its own. What it is FOR is to
//! let a test see the node's traffic: every request is reported, with the
//! moment it arrived and the answer it got; and a test can make the stub
//! fail a route on purpose, to watch how the node takes a failure.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;

/// One request the stub took.
#[derive(Clone, Debug)]
pub struct Call {
    pub method: String,
    /// The path, with its query.
    pub path: String,
    /// The body that came.
    pub body: String,
    /// The body that went back.
    pub answer: String,
    pub at: Instant,
}

/// A drain of `peer`'s mailbox (`GET /api/hub/inbox/<peer>`).
pub fn is_drain_of(call: &Call, peer: &str) -> bool {
    call.method == "GET" && call.path.starts_with(&format!("/api/hub/inbox/{peer}"))
}

/// Any drain.
pub fn is_drain(call: &Call) -> bool {
    call.method == "GET" && call.path.starts_with("/api/hub/inbox/")
}

/// A mailbox push (`POST /api/hub/inbox`).
pub fn is_push(call: &Call) -> bool {
    call.method == "POST" && call.path == "/api/hub/inbox"
}

/// A push whose body carries `text` (a variant's name, a peer id, …).
pub fn is_push_of(call: &Call, text: &str) -> bool {
    is_push(call) && call.body.contains(text)
}

/// A lookup of `peer`'s registration (`GET /api/hub/lookup/<peer>`).
pub fn is_lookup_of(call: &Call, peer: &str) -> bool {
    call.method == "GET" && call.path.starts_with(&format!("/api/hub/lookup/{peer}"))
}

/// A registration (`PUT /api/hub/reg`).
pub fn is_register(call: &Call) -> bool {
    call.method == "PUT" && call.path == "/api/hub/reg"
}

/// A read of the room record (`GET /api/hub/room/<room>`).
pub fn is_room_read(call: &Call) -> bool {
    call.method == "GET" && call.path.starts_with("/api/hub/room/")
}

/// A write of the room record (`PUT /api/hub/room`).
pub fn is_room_write(call: &Call) -> bool {
    call.method == "PUT" && call.path == "/api/hub/room"
}

/// What the stub holds, and how it answers.
#[derive(Default)]
pub struct HubState {
    /// `PUT /api/hub/room` bodies, by room id.
    pub rooms: HashMap<String, serde_json::Value>,
    /// Bodies to answer `GET /api/hub/lookup/<peer>` with — a peer the
    /// stub has a record of. A peer it has none for gets a 404, as a peer
    /// that never registered or whose record lapsed.
    pub lookups: HashMap<String, serde_json::Value>,
    /// Queued mail, by recipient.
    pub inboxes: HashMap<String, Vec<serde_json::Value>>,
    /// Answer every drain with a 500 while set.
    pub drain_fails: bool,
    /// Answer every registration with a 500 while set.
    pub register_fails: bool,
    /// Answer every read of the room record with a 500 while set.
    pub room_read_fails: bool,
    /// Answer every write of the room record with a 500 while set.
    pub room_write_fails: bool,
    /// Answer every mailbox push with this status while set (429: the
    /// hub's throttle).
    pub push_status: Option<u16>,
    /// Sent with a 429, while set.
    pub retry_after: Option<String>,
    /// Hang up on every mailbox push — close the connection with no answer
    /// at all — while set.
    pub push_hangs_up: bool,
}

pub struct StubHub {
    pub base: String,
    pub state: Arc<Mutex<HubState>>,
    pub calls: mpsc::UnboundedReceiver<Call>,
}

impl StubHub {
    pub async fn start() -> anyhow::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let base = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(Mutex::new(HubState::default()));
        let (calls, calls_rx) = mpsc::unbounded_channel();
        let serving = state.clone();
        tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    return;
                };
                let state = serving.clone();
                let calls = calls.clone();
                tokio::spawn(serve(stream, state, calls));
            }
        });
        Ok(Self {
            base,
            state,
            calls: calls_rx,
        })
    }

    /// The mail queued for `peer` so far.
    pub fn mail_for(&self, peer: &str) -> Vec<serde_json::Value> {
        self.state
            .lock()
            .unwrap()
            .inboxes
            .get(peer)
            .cloned()
            .unwrap_or_default()
    }
}

async fn serve(stream: TcpStream, state: Arc<Mutex<HubState>>, calls: mpsc::UnboundedSender<Call>) {
    let (rd, mut wr) = stream.into_split();
    let mut rd = BufReader::new(rd);
    loop {
        let mut line = String::new();
        match rd.read_line(&mut line).await {
            Ok(0) | Err(_) => return, // closed
            Ok(_) => {}
        }
        let mut parts = line.split_whitespace();
        let (Some(method), Some(path)) = (parts.next(), parts.next()) else {
            return;
        };
        let (method, path) = (method.to_owned(), path.to_owned());
        let mut length = 0usize;
        loop {
            let mut header = String::new();
            match rd.read_line(&mut header).await {
                Ok(0) | Err(_) => return,
                Ok(_) => {}
            }
            if header == "\r\n" || header == "\n" {
                break;
            }
            if let Some(value) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
        let mut body = vec![0u8; length];
        if rd.read_exact(&mut body).await.is_err() {
            return;
        }
        let body = String::from_utf8_lossy(&body).into_owned();
        let (status, answer, retry_after, hang_up) = {
            let mut state = state.lock().unwrap();
            route(&mut state, &method, &path, &body)
        };
        let _ = calls.send(Call {
            method,
            path,
            body,
            answer: answer.clone(),
            at: Instant::now(),
        });
        if hang_up {
            return; // no answer at all
        }
        let mut head = format!(
            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: keep-alive\r\n",
            answer.len()
        );
        if let Some(retry_after) = retry_after {
            head.push_str(&format!("retry-after: {retry_after}\r\n"));
        }
        head.push_str("\r\n");
        if wr.write_all(head.as_bytes()).await.is_err()
            || wr.write_all(answer.as_bytes()).await.is_err()
            || wr.flush().await.is_err()
        {
            return;
        }
    }
}

/// The stub's answer to one request: status, body, a Retry-After to send,
/// and whether to hang up instead of answering.
type Answer = (u16, String, Option<String>, bool);

fn route(state: &mut HubState, method: &str, path: &str, body: &str) -> Answer {
    const DOWN: &str = r#"{"error":"the store is out of allowance"}"#;
    let path = path.split('?').next().unwrap_or(path);
    let strip = |prefix: &str| path.strip_prefix(prefix).map(str::to_owned);
    match (method, path) {
        ("PUT", "/api/hub/reg") => {
            if state.register_fails {
                (500, DOWN.into(), None, false)
            } else {
                (200, "{}".into(), None, false)
            }
        }
        ("POST", "/api/hub/presence") => (200, r#"{"online":1}"#.into(), None, false),
        ("PUT", "/api/hub/room") => {
            if state.room_write_fails {
                return (500, DOWN.into(), None, false);
            }
            let record: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            let room = record["room_id"].as_str().unwrap_or_default().to_owned();
            state.rooms.insert(room, record);
            (200, "{}".into(), None, false)
        }
        ("GET", _) if strip("/api/hub/room/").is_some() => {
            if state.room_read_fails {
                return (500, DOWN.into(), None, false);
            }
            let room = strip("/api/hub/room/").unwrap_or_default();
            match state.rooms.get(&room) {
                Some(record) => (200, record.to_string(), None, false),
                None => (404, "{}".into(), None, false),
            }
        }
        ("GET", _) if strip("/api/hub/lookup/").is_some() => {
            let peer = strip("/api/hub/lookup/").unwrap_or_default();
            match state.lookups.get(&peer) {
                Some(record) => (200, record.to_string(), None, false),
                None => (404, "{}".into(), None, false),
            }
        }
        ("GET", _) if strip("/api/hub/inbox/").is_some() => {
            if state.drain_fails {
                return (500, DOWN.into(), None, false);
            }
            let peer = strip("/api/hub/inbox/").unwrap_or_default();
            // A drain takes everything queued, once.
            let items = state.inboxes.remove(&peer).unwrap_or_default();
            (
                200,
                serde_json::json!({ "items": items }).to_string(),
                None,
                false,
            )
        }
        ("POST", "/api/hub/inbox") => {
            if state.push_hangs_up {
                return (0, String::new(), None, true);
            }
            if let Some(status) = state.push_status {
                let retry_after = (status == 429).then(|| state.retry_after.clone()).flatten();
                return (status, DOWN.into(), retry_after, false);
            }
            let push: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
            for item in push["items"].as_array().into_iter().flatten() {
                if let Some(to) = item["to"].as_str() {
                    state
                        .inboxes
                        .entry(to.to_owned())
                        .or_default()
                        .push(item.clone());
                }
            }
            (200, "{}".into(), None, false)
        }
        _ => (404, "{}".into(), None, false),
    }
}

/// Take calls until one matches `what` — which is returned, with every
/// call read along the way appended to `seen` — or give up after `within`
/// (None then; what was read is kept).
pub async fn wait_for_call(
    rx: &mut mpsc::UnboundedReceiver<Call>,
    seen: &mut Vec<Call>,
    within: Duration,
    what: impl Fn(&Call) -> bool,
) -> Option<Call> {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(call)) => {
                let matched = what(&call);
                seen.push(call.clone());
                if matched {
                    return Some(call);
                }
            }
            _ => return None, // the time is up, or the stub is gone
        }
    }
}

/// Take whatever comes within `within`, appended to `seen`.
pub async fn take_calls(
    rx: &mut mpsc::UnboundedReceiver<Call>,
    seen: &mut Vec<Call>,
    within: Duration,
) {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(call)) => seen.push(call),
            _ => return,
        }
    }
}
