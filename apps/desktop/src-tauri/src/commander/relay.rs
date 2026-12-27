//! The path between two computers (ADR-025): the account server's ticket,
//! and the relay's streams.
//!
//! Both computers connect OUT to the relay — one long-lived download
//! stream, and short uploads carrying what this computer sends — and show
//! a ticket at the door. The relay pairs two computers of one account and
//! forwards bytes it cannot read: everything that means anything is
//! sealed by [`super::seal`] first, and each computer checks the other's
//! key against the ticket the account server signed for it.
//!
//! Nothing here trusts the relay for anything but carrying bytes: a
//! hostile relay can only cut a connection, never stand in for a computer.

use super::direct::Direct;
use super::engine::link_error;
use super::seal::Sealed;
use super::service::{FileService, RemoteEndpoint};
use super::wire::Rpc;
use base64::Engine;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::io::{Read, Write};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// A ticket's length in bytes.
pub const TICKET_LEN: usize = 144;
/// The bytes of a ticket that are signed.
const SIGNED: usize = 80;
/// The relay's frame header: a type, a connection id, a length.
const FRAME_HEAD: usize = 7;
/// The most one frame carries.
const FRAME_MAX: usize = 60_000;
/// What one upload is filled to, kept well under the relay's four
/// megabyte body limit on purpose. The relay forwards nothing of a body
/// until it has all of it, and while a body uploads nothing comes back —
/// not even a ping's reply, which sits behind it in the queue. A full
/// four megabyte batch was away for minutes on a line under about half a
/// megabit, past SILENT_MAX, and the link was given up on: every large
/// file, forever. Half a megabyte is back inside a quarter of that on
/// the slowest line worth serving.
const BATCH_SOFT: usize = 512 * 1024;
/// The most one queued item: a sealed record in a relay frame.
const ITEM_MAX: usize = FRAME_HEAD + 2 + super::seal::PIECE + super::seal::TAG;
/// The relay's stream brings nothing for this long: it is pinged. Brings
/// nothing for [`SILENT_MAX`]: it is given up on. Whatever it brings
/// counts as a sign of life — a transfer that keeps the stream busy means
/// a live relay. (When only a ping's reply counted, every link that was
/// busy sending was given up on at 75 s.)
const PING_EVERY: Duration = Duration::from_secs(20);
const SILENT_MAX: Duration = Duration::from_secs(75);
/// The ticket is asked for again well before its ten minutes are over;
/// when that fails, again after a wait that doubles up to the second
/// number (an account server that is down for a minute must not leave
/// this computer unreachable for seven).
const TICKET_EVERY: Duration = Duration::from_secs(7 * 60);
const TICKET_RETRY_MAX: Duration = Duration::from_secs(60);
/// A ticket with less than this left is not handed out: a fresh one is
/// asked for first.
const TICKET_MARGIN_MS: u64 = 60_000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The sealed handshake is given this long on either side: three round
/// trips, with room.
const HANDSHAKE_DEADLINE: Duration = Duration::from_secs(30);
/// A session that lived this long is a steady one: the next reconnect is
/// immediate. One that died younger is retried on the backoff ladder, so
/// a relay that drops every stream at once is not asked a ticket for
/// twice a second.
const SESSION_STEADY: Duration = Duration::from_secs(30);
/// How long the direct path's negotiator waits before proposing again
/// (ADR-027): a refusal or an unreachable list is tried once more on this
/// cadence while the relay's connection lives — at most one proposal per
/// computer per minute, as the trust section says.
const NEGOTIATE_EVERY: Duration = Duration::from_secs(60);
/// This computer's own connection ids start here. The relay numbers the
/// connections it hands out from 1, and it does not answer a call on an
/// id it already has: the caller would wait out its whole timeout.
const FIRST_CONN: u32 = 0x8000_0001;

/// How patient the link is with the relay. The defaults are the product's;
/// the tests shorten them.
#[derive(Clone, Copy, Debug)]
pub struct Patience {
    /// Nothing brought for this long: a ping goes out.
    pub ping_every: Duration,
    /// Nothing brought for this long: the relay is given up on.
    pub silent_max: Duration,
}

impl Default for Patience {
    fn default() -> Self {
        Self {
            ping_every: PING_EVERY,
            silent_max: SILENT_MAX,
        }
    }
}
const USER_AGENT: &str = "deeparzak-commander";

/// The account server's ticket-signing keys this app trusts, by key id:
/// the public halves only. (ADR-025, "Deployment"; ADR-033.) Key id 2,
/// made on the account server's own machine on 2026-12-27: key id 1 (the
/// 0.17.0 release, 2026-12-21) had its private half only in the account
/// server's retired Vercel environment, which gives no stored secret back
/// — nothing can sign with key id 1 any more, so this app no longer
/// trusts it. The private half of key id 2 lives only in the account
/// server's environment on that machine. Never a key of zero bytes:
/// against such a "key" a signature made of zeros passes the curve's
/// ordinary check for about one ticket in four, so [`Ticket::verify`]
/// refuses one first.
pub const TICKET_KEYS: &[(u8, [u8; 32])] = &[(
    2,
    [
        0x25, 0x8f, 0x4c, 0x2d, 0x19, 0x3e, 0x17, 0x94, 0x51, 0x52, 0x44, 0x6a, 0xe6, 0x06, 0xee,
        0x9f, 0x91, 0xb3, 0x19, 0x64, 0xbb, 0x27, 0x6b, 0xf2, 0x29, 0x11, 0x31, 0x1b, 0x03, 0x58,
        0x22, 0xff,
    ],
)];

/// A ticket the account server signed for one installation (144 bytes).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ticket {
    pub key_id: u8,
    /// The first 16 bytes of SHA-256 of the account's id: the same for
    /// every computer of one account, and nothing anyone can read back.
    pub account: [u8; 16],
    /// The installation's Ed25519 public key.
    pub public_key: [u8; 32],
    pub expires_ms: u64,
    bytes: [u8; TICKET_LEN],
}

impl Ticket {
    pub fn from_bytes(bytes: &[u8]) -> Result<Self, String> {
        let bytes: [u8; TICKET_LEN] = bytes
            .try_into()
            .map_err(|_| "The ticket is not 144 bytes".to_owned())?;
        if &bytes[..4] != b"DZT1" || bytes[5] != 0 || bytes[6..8] != [0, 0] {
            return Err("The ticket is not of a kind this app knows".to_owned());
        }
        Ok(Self {
            key_id: bytes[4],
            account: bytes[8..24].try_into().expect("16 bytes"),
            public_key: bytes[24..56].try_into().expect("32 bytes"),
            expires_ms: u64::from_le_bytes(bytes[56..64].try_into().expect("8 bytes")),
            bytes,
        })
    }

    pub fn bytes(&self) -> &[u8; TICKET_LEN] {
        &self.bytes
    }

    /// Whether the account server signed it, with a key this app has, and
    /// it has not run out.
    pub fn verify(&self, keys: &[(u8, [u8; 32])], now_ms: u64) -> Result<(), String> {
        let key = keys
            .iter()
            .find(|(id, _)| *id == self.key_id)
            .map(|(_, key)| *key)
            .ok_or("The ticket was signed with a key this app does not have")?;
        if key == [0u8; 32] {
            // An all-zero signature would pass for any message: not a key.
            return Err("The ticket's signing key is not a key this app can check".to_owned());
        }
        let key = VerifyingKey::from_bytes(&key)
            .map_err(|_| "The ticket's signing key is not a key this app can check".to_owned())?;
        let signature = Signature::from_slice(&self.bytes[SIGNED..])
            .map_err(|_| "The ticket's signature is not one".to_owned())?;
        key.verify_strict(&self.bytes[..SIGNED], &signature)
            .map_err(|_| "The ticket is not the account server's".to_owned())?;
        if self.expires_ms <= now_ms {
            return Err("The ticket has run out".to_owned());
        }
        Ok(())
    }

    /// SHA-256 of the installation's public key: what the relay knows a
    /// computer by (the account directory's `installation_id`, in bytes).
    pub fn install_id(&self) -> [u8; 32] {
        Sha256::digest(self.public_key).into()
    }
}

/// The Bitcoin alphabet, as the account server writes ids.
const B58: &[u8; 58] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

pub fn b58_encode(bytes: &[u8]) -> String {
    let mut digits: Vec<u8> = Vec::new();
    for byte in bytes {
        let mut carry = *byte as u32;
        for digit in digits.iter_mut() {
            carry += (*digit as u32) << 8;
            *digit = (carry % 58) as u8;
            carry /= 58;
        }
        while carry > 0 {
            digits.push((carry % 58) as u8);
            carry /= 58;
        }
    }
    let mut out: String = bytes.iter().take_while(|b| **b == 0).map(|_| '1').collect();
    out.extend(digits.iter().rev().map(|d| B58[*d as usize] as char));
    out
}

pub fn b58_decode(text: &str) -> Option<Vec<u8>> {
    let mut bytes: Vec<u8> = Vec::new();
    for c in text.chars() {
        let value = B58.iter().position(|b| *b as char == c)? as u32;
        let mut carry = value;
        for byte in bytes.iter_mut() {
            carry += (*byte as u32) * 58;
            *byte = carry as u8;
            carry >>= 8;
        }
        while carry > 0 {
            bytes.push(carry as u8);
            carry >>= 8;
        }
    }
    let mut out: Vec<u8> = text.chars().take_while(|c| *c == '1').map(|_| 0).collect();
    out.extend(bytes.into_iter().rev());
    Some(out)
}

// ---------------------------------------------------------------------------
// frames
// ---------------------------------------------------------------------------

const PING: u8 = 1;
const PONG: u8 = 2;
const CALL: u8 = 3;
const OFFER: u8 = 4;
const ACCEPT: u8 = 5;
const REFUSE: u8 = 6;
const CONNECTED: u8 = 7;
const DATA: u8 = 8;
const CLOSE: u8 = 9;
const NO_ROUTE: u8 = 10;
/// This computer is done with its session (it was signed out): the relay
/// ends it at once, and tells the computers connected to this one.
const BYE: u8 = 11;

/// What the relay says of a computer it could not reach.
fn no_route_word(reason: u8) -> String {
    match reason {
        1 => "is not connected to the relay right now".to_owned(),
        2 => "is not in the same account".to_owned(),
        3 => "was asked for with a ticket that ran out".to_owned(),
        _ => "could not be reached through the relay".to_owned(),
    }
}

fn refuse_word(reason: u8) -> String {
    match reason {
        1 => "has file access from other computers switched off".to_owned(),
        2 => "is busy; try again in a moment".to_owned(),
        // 4: its own ticket ran out and it could not get another yet.
        4 => "is not ready to be connected to yet; try again in a moment".to_owned(),
        _ => "refused the connection".to_owned(),
    }
}

/// The relay's reason, said of the other computer: with the link's error
/// when waiting for it is worthwhile, as it is when it is not.
fn unreachable(word: &str, worth_waiting: bool) -> String {
    if worth_waiting {
        link_error(&format!("That computer {word}"))
    } else {
        format!("That computer {word}")
    }
}

fn frame(kind: u8, conn: u32, payload: &[u8]) -> Vec<u8> {
    let len = u16::try_from(payload.len()).unwrap_or(u16::MAX);
    let mut out = Vec::with_capacity(FRAME_HEAD + payload.len());
    out.push(kind);
    out.extend_from_slice(&conn.to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(payload);
    out
}

/// Parses frames out of a byte stream.
struct FrameReader {
    buffer: Vec<u8>,
}

impl FrameReader {
    fn new() -> Self {
        Self { buffer: Vec::new() }
    }

    /// Adds bytes; answers the whole frames among them, or says the
    /// stream is not speaking the protocol.
    fn push(&mut self, bytes: &[u8]) -> Result<Vec<(u8, u32, Vec<u8>)>, String> {
        self.buffer.extend_from_slice(bytes);
        let mut frames = Vec::new();
        loop {
            if self.buffer.len() < FRAME_HEAD {
                break;
            }
            let conn = u32::from_le_bytes(self.buffer[1..5].try_into().expect("four bytes"));
            let len = u16::from_le_bytes(self.buffer[5..7].try_into().expect("two bytes")) as usize;
            if len > FRAME_MAX {
                return Err("The relay sent a frame longer than the protocol has".to_owned());
            }
            if self.buffer.len() < FRAME_HEAD + len {
                break;
            }
            let kind = self.buffer[0];
            let payload = self.buffer[FRAME_HEAD..FRAME_HEAD + len].to_vec();
            self.buffer.drain(..FRAME_HEAD + len);
            frames.push((kind, conn, payload));
        }
        Ok(frames)
    }
}

// ---------------------------------------------------------------------------
// the link
// ---------------------------------------------------------------------------

/// This installation, for the link.
#[derive(Clone)]
pub struct Identity {
    /// Its Noise static key ([`super::seal::static_key`]).
    pub static_key: [u8; 32],
    /// Its Ed25519 public key.
    pub public_key: [u8; 32],
}

/// Never the private half: a derived Debug would print it.
impl std::fmt::Debug for Identity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Identity")
            .field("static_key", &"<private>")
            .field("public_key", &self.public_key)
            .finish()
    }
}

impl Identity {
    pub fn from_seed(seed: &[u8; 32]) -> Self {
        let identity = modelswarm_identity::InstallationIdentity::from_bytes(seed);
        Self {
            static_key: super::seal::static_key(seed),
            public_key: identity.public_key_bytes(),
        }
    }

    /// SHA-256 of the public key: what the relay knows this computer by.
    pub fn install_id(&self) -> [u8; 32] {
        Sha256::digest(self.public_key).into()
    }
}

/// Who is on the other end of a connection, as far as this app can name them.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Peer {
    /// SHA-256 of the computer's public key (the relay's name for it).
    pub install_id: [u8; 32],
    /// Its key in the account directory, when it is in there.
    pub machine: Option<String>,
    pub label: Option<String>,
}

/// Names a computer the relay introduced (by the text of its id): its
/// machine key and its label.
pub type Resolve = Arc<dyn Fn(&str) -> Option<(String, Option<String>)> + Send + Sync>;
/// The file service a new connection answers with, for the computer at its
/// other end.
pub type ServiceFor = Arc<dyn Fn(&Peer) -> Arc<FileService> + Send + Sync>;
/// Another computer started using this one's files (and stopped: `None`).
pub type RemoteActive = Arc<dyn Fn(Option<&Peer>) + Send + Sync>;
/// A session with another computer ended, with what it did.
pub type SessionEnded = Arc<dyn Fn(&Peer, &str) + Send + Sync>;
/// A computer's reachability changed: its machine key, a state
/// (`ready`, `offline`, `refused`), and a line saying why.
pub type PeerState = Arc<dyn Fn(&str, &str, &str) + Send + Sync>;

/// What the link needs from the app. None of it is handed a path or a byte
/// of a file: names and counts only.
pub struct LinkOptions {
    pub keys: Vec<(u8, [u8; 32])>,
    pub identity: Identity,
    /// A fresh ticket, and the relay's origin: asked at the start, on
    /// every reconnect, and every few minutes.
    pub ticket: Arc<dyn Fn() -> Result<(String, Ticket), String> + Send + Sync>,
    pub resolve: Resolve,
    /// Whether a computer may use this one's files now (the Settings switch).
    pub accepts: Arc<dyn Fn(&Peer) -> bool + Send + Sync>,
    pub handler: ServiceFor,
    pub remote_active: RemoteActive,
    pub session_ended: SessionEnded,
    pub peer_state: PeerState,
    pub patience: Patience,
    /// Whether this computer is signed in to an account now. The relay
    /// session follows it: signed out, the session ends, with every
    /// connection through it.
    pub signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
}

fn http_word(error: ureq::Error) -> String {
    match error {
        ureq::Error::Status(code, response) => {
            let mut body = String::new();
            let _ = response.into_reader().take(512).read_to_string(&mut body);
            format!("The relay answered {code}: {}", body.trim())
        }
        other => other.to_string(),
    }
}

/// What a call through the relay waits for: the other computer's ticket, or
/// why it could not be had.
type RelayAnswer = Result<Vec<u8>, String>;

/// One session with the relay: its streams and the connections through it.
struct Inner {
    base: String,
    out: SyncSender<Vec<u8>>,
    /// Bytes arrived for each open connection, incoming and outgoing alike.
    conns: Mutex<HashMap<u32, SyncSender<Vec<u8>>>>,
    /// Calls waiting for the relay's answer.
    pending: Mutex<HashMap<u32, SyncSender<RelayAnswer>>>,
    live: AtomicBool,
    /// When the relay's stream last brought a frame, of any kind.
    heard: Mutex<Instant>,
    patience: Patience,
    next: AtomicU32,
    /// This computer's ticket, as handed to the other computers.
    ticket: Mutex<Ticket>,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl Inner {
    fn send(&self, bytes: Vec<u8>) -> Result<(), String> {
        if !self.live.load(Ordering::SeqCst) {
            return Err(link_error("The connection to the relay is gone"));
        }
        self.out
            .send(bytes)
            .map_err(|_| link_error("The connection to the relay is gone"))
    }

    fn close(&self, conn: u32, reason: u8) {
        lock(&self.conns).remove(&conn);
        let _ = self.send(frame(CLOSE, conn, &[reason]));
    }

    /// The relay's stream ended: every connection through it ends with
    /// the link's error.
    fn down(&self) {
        self.live.store(false, Ordering::SeqCst);
        lock(&self.conns).clear();
        lock(&self.pending).clear();
    }

    /// The session is over by this computer's choice. The streams go down
    /// first — a Bye queued behind a full upload line would leave the file
    /// service answering for as long as the line takes — and the relay
    /// ends the session either way, told or by the download stream's end,
    /// telling the computers connected to this one.
    fn leave(&self) {
        self.down();
        let _ = self.out.send(frame(BYE, 0, &[]));
    }
}

/// One connection's arrived bytes, as the relay hands them over: shared
/// between the handshake's reader and the connection's own (one reads at
/// a time).
type Queue = Arc<Mutex<Receiver<Vec<u8>>>>;

/// Reads one connection's bytes; ends when the connection or the relay does.
struct ConnReader {
    rx: Queue,
    held: Vec<u8>,
    at: usize,
}

impl ConnReader {
    fn new(rx: Queue) -> Self {
        Self {
            rx,
            held: Vec::new(),
            at: 0,
        }
    }
}

impl Read for ConnReader {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        if self.at >= self.held.len() {
            match lock(&self.rx).recv() {
                Ok(bytes) => {
                    self.held = bytes;
                    self.at = 0;
                }
                // The connection was closed, on either side.
                Err(_) => return Ok(0),
            }
        }
        let n = out.len().min(self.held.len() - self.at);
        out[..n].copy_from_slice(&self.held[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Writes one connection's bytes to the relay, a frame each time.
struct ConnWriter {
    inner: Arc<Inner>,
    conn: u32,
}

impl Write for ConnWriter {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        if bytes.len() > FRAME_MAX {
            return Err(std::io::Error::other(
                "a sealed record is longer than the relay's frame",
            ));
        }
        self.inner
            .send(frame(DATA, self.conn, bytes))
            .map_err(std::io::Error::other)?;
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// What both sides bind the handshake to: the two tickets, the caller's
/// first — the same bytes on both sides, whichever end is computing them.
/// The direct path binds its handshakes to the same two tickets by
/// construction, through this same function.
pub(crate) fn prologue(caller: &Ticket, answerer: &Ticket) -> Vec<u8> {
    Sha256::digest([caller.bytes().as_slice(), answerer.bytes().as_slice()].concat()).to_vec()
}

/// The relay's session for this computer, kept up for as long as the app
/// wants it.
pub struct Link {
    current: Mutex<Option<Arc<Inner>>>,
    options: Arc<LinkOptions>,
    keep: AtomicBool,
    /// The ticket of every computer a connection was made to, exactly the
    /// bytes the relay answered with: the direct path's dial pre-checks
    /// the account against the one the relay connection proved (ADR-027).
    /// The handshake itself binds to the two tickets that cross the
    /// direct stream, so a stale one here never blocks a dial.
    tickets: Mutex<HashMap<[u8; 32], Ticket>>,
}

impl Link {
    /// Asks for a ticket and the relay's origin, and opens a session with them.
    fn open(options: &Arc<LinkOptions>) -> Result<Arc<Inner>, String> {
        let (base, ticket) = (options.ticket)()?;
        let local_test =
            base.starts_with("http://127.0.0.1:") || base.starts_with("http://localhost:");
        if !base.starts_with("https://") && !local_test {
            return Err(
                "The account server named a relay this app will not talk to (it has to be https)"
                    .to_owned(),
            );
        }
        let base = base.trim_end_matches('/').to_owned();
        let agent = crate::http::https_agent_pinned(Duration::from_secs(30), USER_AGENT);
        let hello = agent
            .post(&format!("{base}/v1/hello"))
            .set(
                "x-deeparzak-ticket",
                &base64::engine::general_purpose::STANDARD.encode(ticket.bytes()),
            )
            .call()
            .map_err(http_word)?;
        // The reply is a few dozen bytes; a relay that streams more of it
        // than this is not read, whatever it is.
        let session: serde_json::Value = {
            use std::io::Read;
            let mut body = Vec::new();
            hello
                .into_reader()
                .take(16 * 1024)
                .read_to_end(&mut body)
                .map_err(|e| e.to_string())?;
            serde_json::from_slice(&body).map_err(|e| e.to_string())?
        };
        let session = session["session"]
            .as_str()
            .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or("The relay did not open a session".to_owned())?
            .to_ascii_lowercase();
        let (tx, rx) = mpsc::sync_channel::<Vec<u8>>(64);
        let inner = Arc::new(Inner {
            base: base.clone(),
            out: tx,
            conns: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            live: AtomicBool::new(true),
            heard: Mutex::new(Instant::now()),
            patience: options.patience,
            next: AtomicU32::new(FIRST_CONN),
            ticket: Mutex::new(ticket),
        });
        // The uploads: one at a time, so the relay sees this computer's
        // frames in order.
        {
            let inner = Arc::clone(&inner);
            let session = session.clone();
            std::thread::spawn(move || {
                // Per-I/O timeouts only: a batch may take minutes on a slow
                // line, and a whole-request cap turned that into a session
                // torn down.
                let agent = crate::http::https_agent_pinned_io(
                    Duration::from_secs(20),
                    inner.patience.silent_max.max(Duration::from_secs(60)),
                    USER_AGENT,
                );
                // The queue is waited on a second at a time: a session that
                // ended lets this thread go. (Waiting for good, it kept the
                // session alive with it — one thread for every session that
                // ever ended.)
                loop {
                    let mut batch = match rx.recv_timeout(Duration::from_secs(1)) {
                        Ok(batch) => batch,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if !inner.live.load(Ordering::SeqCst) {
                                break;
                            }
                            continue;
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    };
                    let mut size = batch.len();
                    // Only what leaves room for one more, and only up to
                    // what a slow line uploads well inside SILENT_MAX
                    // (BATCH_SOFT): the relay refuses a body over its own
                    // four megabyte limit, and a refused upload ends the
                    // session.
                    while size + ITEM_MAX <= BATCH_SOFT {
                        match rx.try_recv() {
                            Ok(next) => {
                                size += next.len();
                                batch.extend_from_slice(&next);
                            }
                            Err(TryRecvError::Empty) | Err(TryRecvError::Disconnected) => break,
                        }
                    }
                    let sent = agent
                        .post(&format!("{}/v1/send", inner.base))
                        .set("x-deeparzak-session", &session)
                        .set("Content-Type", "application/octet-stream")
                        .send_bytes(&batch);
                    if sent.is_err() {
                        inner.down();
                        // What is still queued is drained, so no writer waits on it.
                        while rx.recv_timeout(Duration::from_millis(50)).is_ok() {}
                        break;
                    }
                }
            });
        }
        // The download stream is opened here, before the session counts as
        // live: from now on the relay holds it, and this computer can be
        // reached.
        let stream = crate::http::https_agent_io(
            Duration::from_secs(20),
            options.patience.silent_max,
            USER_AGENT,
        )
        .get(&format!("{base}/v1/dl"))
        .set("x-deeparzak-session", &session)
        .call()
        .map_err(|_| "The relay did not open its stream to this computer".to_owned())?
        .into_reader();
        // The download stream, and what arrives on it.
        {
            let inner = Arc::clone(&inner);
            let options = Arc::clone(options);
            std::thread::spawn(move || {
                let mut stream = stream;
                let mut bytes = [0u8; 64 * 1024];
                let mut reader = FrameReader::new();
                loop {
                    let got = match stream.read(&mut bytes) {
                        Ok(0) | Err(_) => break,
                        Ok(got) => got,
                    };
                    let frames = match reader.push(&bytes[..got]) {
                        Ok(frames) => frames,
                        Err(_) => break,
                    };
                    // The relay brought something: it is alive.
                    *lock(&inner.heard) = Instant::now();
                    for (kind, conn, payload) in frames {
                        if Link::dispatch(&inner, &options, kind, conn, payload).is_err() {
                            inner.down();
                            return;
                        }
                    }
                }
                inner.down();
            });
        }
        // The keep-alive: a ping when the relay brought nothing for a
        // while, at most one a while; a relay that brings nothing for as
        // long as this computer waits is given up on.
        {
            let inner = Arc::clone(&inner);
            std::thread::spawn(move || {
                let (ping_every, silent_max) =
                    (inner.patience.ping_every, inner.patience.silent_max);
                let step =
                    (ping_every / 4).clamp(Duration::from_millis(100), Duration::from_secs(5));
                let mut pinged: Option<Instant> = None;
                while inner.live.load(Ordering::SeqCst) {
                    std::thread::sleep(step);
                    let now = Instant::now();
                    let quiet = now.duration_since(*lock(&inner.heard));
                    if quiet >= silent_max {
                        inner.down();
                        break;
                    }
                    let asked = pinged.is_none_or(|at| now.duration_since(at) >= ping_every);
                    if quiet >= ping_every && asked {
                        if inner.send(frame(PING, 0, &[])).is_err() {
                            break;
                        }
                        pinged = Some(now);
                    }
                }
            });
        }
        Ok(inner)
    }

    /// One frame from the relay. An error says the relay is not speaking
    /// the protocol: the session ends.
    fn dispatch(
        inner: &Arc<Inner>,
        options: &Arc<LinkOptions>,
        kind: u8,
        conn: u32,
        payload: Vec<u8>,
    ) -> Result<(), String> {
        match kind {
            PONG => {}
            PING => {
                if inner.send(frame(PONG, 0, &[])).is_err() {
                    return Err("gone".to_owned());
                }
            }
            CONNECTED => Link::answer(
                inner,
                conn,
                Ok(payload.get(32..).ok_or("a frame was cut short")?.to_vec()),
            ),
            // Why a computer could not be reached, as the job sees it: worth
            // waiting for (the link's error: the job waits and says why), or
            // not (anything else: the job fails the file with the reason).
            REFUSE => {
                let reason = payload.first().copied().unwrap_or(0);
                // 1: file access switched off there. 2: busy. 4: not ready
                // yet (its ticket ran out). All pass.
                Link::answer(
                    inner,
                    conn,
                    Err(unreachable(
                        &refuse_word(reason),
                        matches!(reason, 1 | 2 | 4),
                    )),
                );
            }
            NO_ROUTE => {
                let reason = payload.first().copied().unwrap_or(0);
                // 1: not online. 3: its ticket ran out. 4: the relay is full.
                // All pass. 2 (another account) does not.
                Link::answer(
                    inner,
                    conn,
                    Err(unreachable(&no_route_word(reason), reason != 2)),
                );
            }
            OFFER => return Link::offered(inner, options, conn, payload),
            DATA => {
                let sender = lock(&inner.conns).get(&conn).cloned();
                match sender {
                    // A full queue waits: that is the back-pressure to the other side.
                    Some(sender) => {
                        if sender.send(payload).is_err() {
                            inner.close(conn, 0);
                        }
                    }
                    None => inner.close(conn, 0),
                }
            }
            CLOSE => {
                lock(&inner.conns).remove(&conn);
                Link::answer(
                    inner,
                    conn,
                    Err(link_error("The relay lost the connection")),
                );
            }
            _ => return Err("a frame of a kind the protocol does not have".to_owned()),
        }
        Ok(())
    }

    fn answer(inner: &Arc<Inner>, conn: u32, answer: Result<Vec<u8>, String>) {
        if let Some(sender) = lock(&inner.pending).remove(&conn) {
            let _ = sender.send(answer);
        }
    }

    /// Another computer asks to connect: its ticket is checked (the
    /// account server's signature, not run out, this account) and the
    /// Settings switch; then the handshake runs on the connection.
    fn offered(
        inner: &Arc<Inner>,
        options: &Arc<LinkOptions>,
        conn: u32,
        payload: Vec<u8>,
    ) -> Result<(), String> {
        let Some((from, ticket)) = payload.split_at_checked(32) else {
            return Err("an offer was cut short".to_owned());
        };
        let from: [u8; 32] = from.try_into().expect("32 bytes");
        let caller = Ticket::from_bytes(ticket)
            .ok()
            // The account server's, not run out — and for the very key
            // whose id the relay named: one computer, or nothing.
            .filter(|t| t.install_id() == from && t.verify(&options.keys, super::now_ms()).is_ok());
        let mine = *lock(&inner.ticket);
        let same_account = caller.is_some_and(|t| t.account == mine.account);
        let peer = Peer {
            install_id: from,
            ..Link::peer(options, from)
        };
        let allowed = same_account && (options.accepts)(&peer);
        if !allowed {
            // Nothing is recorded here about the caller: the state of the
            // OTHER computer — this one switched off — is the caller's to
            // note when its call comes back refused.
            return inner
                .send(frame(REFUSE, conn, &[if same_account { 1 } else { 3 }]))
                .map_err(|_| "gone".to_owned());
        }
        let caller = caller.expect("checked above");
        let (tx, rx) = mpsc::sync_channel(128);
        let (inner, options) = (Arc::clone(inner), Arc::clone(options));
        std::thread::spawn(move || {
            // Seen to off the relay's reading thread, which must keep
            // bringing the frames of every other connection: a fresh
            // ticket is asked for over the network.
            let mine = Link::ticket_now(&inner, &options);
            if mine.expires_ms <= super::now_ms() {
                // Nothing fresh could be had. Said as "not yet", which the
                // caller waits out.
                let _ = inner.send(frame(REFUSE, conn, &[4]));
                return;
            }
            if mine.account != caller.account {
                // Signed in to another account in the meantime.
                let _ = inner.send(frame(REFUSE, conn, &[3]));
                return;
            }
            lock(&inner.conns).insert(conn, tx);
            if inner.send(frame(ACCEPT, conn, mine.bytes())).is_err() {
                lock(&inner.conns).remove(&conn);
                return;
            }
            Link::serve(
                inner,
                options,
                conn,
                peer,
                caller,
                mine,
                Arc::new(Mutex::new(rx)),
            );
        });
        Ok(())
    }

    /// This computer's ticket for the connection at hand, asked for again
    /// first when the one it has is nearly run out. One that ran out is
    /// refused at the relay without a word, and the caller left waiting.
    fn ticket_now(inner: &Arc<Inner>, options: &Arc<LinkOptions>) -> Ticket {
        let nearly_out =
            |ticket: &Ticket| ticket.expires_ms.saturating_sub(super::now_ms()) < TICKET_MARGIN_MS;
        if nearly_out(&lock(&inner.ticket))
            && let Ok((_, fresh)) = (options.ticket)()
        {
            *lock(&inner.ticket) = fresh;
        }
        *lock(&inner.ticket)
    }

    /// Names a computer, when the account directory has it.
    fn peer(options: &Arc<LinkOptions>, install_id: [u8; 32]) -> Peer {
        let (machine, label) = (options.resolve)(&b58_encode(&install_id))
            .map(|(machine, label)| (Some(machine), label))
            .unwrap_or_default();
        Peer {
            install_id,
            machine,
            label: label.filter(|l| !l.trim().is_empty()),
        }
    }

    fn peer_state(options: &Arc<LinkOptions>, install_id: &[u8], state: &str, detail: &str) {
        if let Some((machine, _)) = (options.resolve)(&b58_encode(install_id)) {
            (options.peer_state)(&machine, state, detail);
        }
    }

    /// The answering side of a connection: the handshake, then the file
    /// service for as long as the other computer keeps it.
    fn serve(
        inner: Arc<Inner>,
        options: Arc<LinkOptions>,
        conn: u32,
        peer: Peer,
        caller: Ticket,
        mine: Ticket,
        rx: Queue,
    ) {
        let (static_key, expect) = (
            options.identity.static_key,
            super::seal::expected_static(&caller.public_key),
        );
        let expect = match expect {
            Ok(expect) => expect,
            Err(_) => return inner.close(conn, 0),
        };
        // The caller's ticket first, on both sides. The handshake waits
        // only so long: a caller that stops halfway (or a relay pair that
        // is not really open) must not leave a thread waiting for good.
        let (tx, done) = mpsc::sync_channel(1);
        {
            let (inner, rx) = (Arc::clone(&inner), Arc::clone(&rx));
            std::thread::spawn(move || {
                let (mut reader, mut writer) = (ConnReader::new(rx), ConnWriter { inner, conn });
                let sealed = Sealed::responder(
                    &mut reader,
                    &mut writer,
                    &static_key,
                    &expect,
                    &prologue(&caller, &mine),
                );
                let _ = tx.send(sealed.map(Arc::new));
            });
        }
        // Ending the connection here lets go of the handshake's reading
        // end, so a thread still in the handshake ends too.
        let sealed = match done.recv_timeout(HANDSHAKE_DEADLINE) {
            Ok(Ok(sealed)) => sealed,
            Ok(Err(why)) => {
                // A connection that simply went is not a failed proof.
                if !why.starts_with("The connection ended") {
                    // It had the account server's ticket, and could not
                    // prove the key the ticket names: said in the audit,
                    // never the reason's detail.
                    (options.session_ended)(&peer, "the sealed handshake failed");
                }
                return inner.close(conn, 0);
            }
            Err(_) => return inner.close(conn, 0),
        };
        let service = (options.handler)(&peer);
        let rpc = Rpc::start(
            sealed,
            Box::new(ConnReader::new(rx)),
            Box::new(ConnWriter {
                inner: Arc::clone(&inner),
                conn,
            }),
            service.clone(),
        );
        (options.remote_active)(Some(&peer));
        while rpc.is_live() && inner.live.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(250));
        }
        lock(&inner.conns).remove(&conn);
        rpc.close();
        inner.close(conn, 0);
        (options.remote_active)(None);
        let (read, received, changed) = service.tally();
        (options.session_ended)(
            &peer,
            &format!("{read} files read, {received} received, {changed} changes"),
        );
    }

    /// Keeps a session with the relay up for as long as the app wants it
    /// and a ticket can be had. Answers once the first one is up, or at
    /// once with why it could not be.
    pub fn start(options: Arc<LinkOptions>) -> Result<Arc<Self>, String> {
        let first = Self::open(&options)?;
        let link = Arc::new(Self {
            current: Mutex::new(Some(first)),
            options,
            keep: AtomicBool::new(true),
            tickets: Mutex::new(HashMap::new()),
        });
        let (me, options) = (Arc::clone(&link), Arc::clone(&link.options));
        std::thread::spawn(move || {
            let mut backoff = Duration::from_secs(2);
            let mut opened_at = Instant::now();
            // One poll that says signed out can be a read that failed for
            // a moment; two in a row are a sign-out.
            let mut signed_out_polls = 0u8;
            let (mut last_ticket, mut ticket_wait, mut ticket_retry) =
                (Instant::now(), TICKET_EVERY, Duration::from_secs(10));
            while me.keep.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(500));
                let current = lock(&me.current).clone();
                // Signed out: nothing of this computer is reachable from
                // here on. The session ends, with every connection through
                // it; it is asked for again once there is an account.
                if !(options.signed_in)() {
                    signed_out_polls = signed_out_polls.saturating_add(1);
                    if signed_out_polls >= 2 {
                        signed_out_polls = 0;
                        if let Some(inner) = current
                            .as_ref()
                            .filter(|inner| inner.live.load(Ordering::SeqCst))
                        {
                            inner.leave();
                        }
                        backoff = Duration::from_secs(2);
                        last_ticket = Instant::now();
                        ticket_wait = TICKET_EVERY;
                        std::thread::sleep(Duration::from_secs(4));
                    }
                    continue;
                }
                signed_out_polls = 0;
                if current
                    .as_ref()
                    .is_none_or(|inner| !inner.live.load(Ordering::SeqCst))
                {
                    let died_young = opened_at.elapsed() < SESSION_STEADY;
                    match Self::open(&options) {
                        Ok(inner) => {
                            *lock(&me.current) = Some(Arc::clone(&inner));
                            opened_at = Instant::now();
                            last_ticket = Instant::now();
                            ticket_wait = TICKET_EVERY;
                            // A relay that takes every session and drops it
                            // at once would otherwise have this computer
                            // ask the account server for a ticket twice a
                            // second for as long as it lasts: a session
                            // that died young waits on the ladder too.
                            if died_young {
                                std::thread::sleep(backoff);
                                backoff = (backoff * 2).min(Duration::from_secs(60));
                            } else {
                                backoff = Duration::from_secs(2);
                            }
                        }
                        Err(_) => {
                            std::thread::sleep(backoff);
                            backoff = (backoff * 2).min(Duration::from_secs(60));
                        }
                    }
                    continue;
                }
                // A fresh ticket well before the old one runs out: it is
                // what the other computers check on every new connection.
                // Asked for again soon when it cannot be had, and less
                // often each time.
                if last_ticket.elapsed() >= ticket_wait {
                    last_ticket = Instant::now();
                    match (options.ticket)() {
                        Ok((_, ticket)) => {
                            *lock(&current.expect("live").ticket) = ticket;
                            ticket_wait = TICKET_EVERY;
                            ticket_retry = Duration::from_secs(10);
                        }
                        Err(_) => {
                            ticket_wait = ticket_retry;
                            ticket_retry = (ticket_retry * 2).min(TICKET_RETRY_MAX);
                        }
                    }
                }
            }
        });
        Ok(link)
    }

    pub fn stop(&self) {
        self.keep.store(false, Ordering::SeqCst);
        if let Some(inner) = lock(&self.current).take() {
            inner.down();
        }
    }

    pub fn is_live(&self) -> bool {
        lock(&self.current)
            .as_ref()
            .is_some_and(|inner| inner.live.load(Ordering::SeqCst))
    }

    /// The ticket the relay last answered for one computer, as the direct
    /// path's dial pre-checks the account with (ADR-027).
    pub fn ticket_of(&self, target: [u8; 32]) -> Option<Ticket> {
        lock(&self.tickets).get(&target).copied()
    }

    /// A sealed connection to another computer's file service, made now.
    /// A refusal that starts with the link's error means "not now" (the
    /// relay is not reached, or that computer is not online).
    pub fn connect_to(&self, target: [u8; 32]) -> Result<Arc<Rpc>, String> {
        let inner = lock(&self.current)
            .clone()
            .filter(|inner| inner.live.load(Ordering::SeqCst))
            .ok_or_else(|| link_error("Not connected to the relay yet"))?;
        let conn = inner.next.fetch_add(1, Ordering::SeqCst);
        let mine = Self::ticket_now(&inner, &self.options);
        let made = self.call_through(&inner, conn, target, mine);
        if made.is_err() {
            // The relay is told the call is off: a pair left pending there
            // is kept for good, toward its limit.
            lock(&inner.pending).remove(&conn);
            inner.close(conn, 0);
        }
        made
    }

    /// [`Link::connect_to`] once its connection id and ticket are had.
    fn call_through(
        &self,
        inner: &Arc<Inner>,
        conn: u32,
        target: [u8; 32],
        mine: Ticket,
    ) -> Result<Arc<Rpc>, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        lock(&inner.pending).insert(conn, tx);
        let mut payload = target.to_vec();
        payload.extend_from_slice(mine.bytes());
        inner.send(frame(CALL, conn, &payload))?;
        let answer = rx
            .recv_timeout(CONNECT_TIMEOUT)
            .map_err(|_| link_error("The relay did not answer in time"))?;
        // Why the other computer could not be reached is said of it, for
        // the window: a refusal because file access is off there is the
        // "refused" state, not "offline" — the machine is there, and it
        // said no.
        if let Err(why) = &answer {
            let word = why.trim_start_matches(super::engine::LINK);
            let state = if word.contains(&refuse_word(1)) {
                "refused"
            } else {
                "offline"
            };
            Self::peer_state(&self.options, &target, state, word);
        }
        let ticket = answer?;
        let theirs = Ticket::from_bytes(&ticket)?;
        theirs.verify(&self.options.keys, super::now_ms())?;
        if theirs.install_id() != target {
            return Err(
                "The relay connected to a computer other than the one asked for".to_owned(),
            );
        }
        if theirs.account != mine.account {
            return Err("That computer is not in this account".to_owned());
        }
        // The ticket, remembered for the direct path's pre-check (see the
        // field's doc): exactly the bytes this connection proved.
        lock(&self.tickets).insert(target, theirs);
        let (static_key, expect, prologue) = (
            self.options.identity.static_key,
            super::seal::expected_static(&theirs.public_key)?,
            prologue(&mine, &theirs),
        );
        let (tx, rx) = mpsc::sync_channel(128);
        let rx: Queue = Arc::new(Mutex::new(rx));
        lock(&inner.conns).insert(conn, tx);
        let (tx, done) = mpsc::sync_channel(1);
        {
            let (inner, rx) = (Arc::clone(inner), Arc::clone(&rx));
            std::thread::spawn(move || {
                let (mut reader, mut writer) = (
                    ConnReader::new(rx),
                    ConnWriter {
                        inner: Arc::clone(&inner),
                        conn,
                    },
                );
                let sealed =
                    Sealed::initiator(&mut reader, &mut writer, &static_key, &expect, &prologue);
                let _ = tx.send(sealed.map(Arc::new));
            });
        }
        // `connect_to` closes the connection whichever way this goes: that
        // ends a handshake that is still reading, too.
        let sealed = match done.recv_timeout(HANDSHAKE_DEADLINE) {
            Ok(Ok(sealed)) => sealed,
            // A stream that ended is the connection going (wait for the
            // machine); anything else is that computer not being the one
            // its ticket names, which no amount of waiting mends.
            Ok(Err(why)) => {
                return Err(if why.starts_with("The connection ended") {
                    link_error(&why)
                } else {
                    format!(
                        "That computer did not prove it is the one the account server named ({why})"
                    )
                });
            }
            Err(_) => {
                return Err(link_error(
                    "The other computer did not answer the sealed handshake",
                ));
            }
        };
        let peer = Self::peer(&self.options, target);
        if let Some(machine) = &peer.machine {
            (self.options.peer_state)(machine, "ready", "");
        }
        let rpc = Rpc::start(
            sealed,
            Box::new(ConnReader::new(rx)),
            Box::new(ConnWriter {
                inner: Arc::clone(inner),
                conn,
            }),
            (self.options.handler)(&peer),
        );
        let (inner, options) = (Arc::clone(inner), Arc::clone(&self.options));
        let watched = Arc::clone(&rpc);
        std::thread::spawn(move || {
            while watched.is_live() && inner.live.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(250));
            }
            // The connection is over: its stream is let go here, which ends
            // the reader's wait, and the other computer is told.
            lock(&inner.conns).remove(&conn);
            inner.close(conn, 0);
            if let Some(machine) = &peer.machine {
                (options.peer_state)(machine, "offline", "the connection ended");
            }
        });
        Ok(rpc)
    }
}

/// Another computer's files, over whichever path carries them (ADR-027):
/// a live direct connection first, the relay's connection behind it —
/// made and made again as ever, and the one path that always works. One
/// per computer, kept for as long as it is used: every listing, verb and
/// job to that computer go over one of its connections.
///
/// The swap is per call, so a file in flight finishes on the path it
/// began on; the next call takes the better path that exists by then.
/// While the relay's connection serves and no direct one is live, one
/// background thread looks for a direct path; when a direct one dies,
/// everything falls back to the relay silently, and the next relay call
/// starts the looking again.
pub struct PeerEndpoint {
    pub link: Arc<Link>,
    pub direct: Arc<Direct>,
    pub target: [u8; 32],
    rpc: Mutex<Option<Arc<Rpc>>>,
    /// Whether the one negotiator thread for this endpoint runs: shared
    /// with the thread, which gives the place back however it ends.
    negotiating: Arc<Mutex<bool>>,
    /// Whether the window was last told "direct" for this computer, so it
    /// is told "ready" again when the direct connection dies and the
    /// relay's serves.
    said_direct: AtomicBool,
}

impl Drop for PeerEndpoint {
    /// Nothing uses the relay's connection any more: it ends here, and the
    /// other computer is told (rather than left open at the relay). A
    /// direct connection this computer holds is the direct endpoint's own
    /// to keep — a later endpoint to the same computer reuses it.
    fn drop(&mut self) {
        if let Some(rpc) = lock(&self.rpc).as_ref() {
            rpc.close();
        }
    }
}

impl PeerEndpoint {
    pub fn new(link: Arc<Link>, direct: Arc<Direct>, target: [u8; 32]) -> Arc<Self> {
        Arc::new(Self {
            link,
            direct,
            target,
            rpc: Mutex::new(None),
            negotiating: Arc::new(Mutex::new(false)),
            said_direct: AtomicBool::new(false),
        })
    }

    /// The connection, whichever path: a live direct one first (the relay
    /// is the fallback, not the other way), else the relay's, kept while
    /// it lives and made again when it does not. When the relay's serves
    /// and no direct one is live, one background thread negotiates a
    /// direct path for this computer.
    pub fn rpc(&self) -> Result<Arc<Rpc>, String> {
        if let Some(direct) = self.direct.rpc_of(self.target) {
            self.say(true);
            return Ok(direct);
        }
        let mut held = lock(&self.rpc);
        let relay = if let Some(rpc) = held.as_ref().filter(|rpc| rpc.is_live()) {
            Arc::clone(rpc)
        } else {
            let made = self.link.connect_to(self.target)?;
            *held = Some(Arc::clone(&made));
            made
        };
        drop(held);
        self.say(false);
        self.ensure_negotiator(Arc::clone(&relay));
        Ok(relay)
    }

    /// Tells the window which path serves this computer, through the same
    /// callback the relay uses: "direct" while a live direct connection
    /// serves it, "ready" again once the relay's does (the relay's own
    /// word for a connection it made).
    fn say(&self, direct: bool) {
        if self.said_direct.swap(direct, Ordering::SeqCst) != direct {
            let state = if direct { "direct" } else { "ready" };
            Link::peer_state(&self.link.options, &self.target, state, "");
        }
    }

    /// One background thread per endpoint looks for a direct path while
    /// the relay's connection serves; one at a time.
    fn ensure_negotiator(&self, relay: Arc<Rpc>) {
        let mut held = lock(&self.negotiating);
        if *held {
            return;
        }
        *held = true;
        let (negotiating, link, direct, target) = (
            Arc::clone(&self.negotiating),
            Arc::clone(&self.link),
            Arc::clone(&self.direct),
            self.target,
        );
        std::thread::spawn(move || {
            let _place = GiveBack(&negotiating);
            negotiate(link, direct, target, relay);
        });
    }

    fn with<T>(
        &self,
        call: impl FnOnce(&RemoteEndpoint) -> Result<T, String>,
    ) -> Result<T, String> {
        call(&RemoteEndpoint { rpc: self.rpc()? })
    }
}

/// Gives the endpoint's negotiator place back however the thread ends (a
/// panicked one included): the place is the one thing a later call must
/// be able to take.
struct GiveBack<'a>(&'a Arc<Mutex<bool>>);

impl Drop for GiveBack<'_> {
    fn drop(&mut self) {
        *lock(self.0) = false;
    }
}

/// Whether this side is the one that dials: the side whose installation
/// id is lexicographically lower. Both sides know both ids from the
/// tickets, so exactly one side dials; the other's accept loop takes the
/// dial when it arrives.
fn dials(ours: [u8; 32], theirs: [u8; 32]) -> bool {
    ours < theirs
}

/// Looks for a direct path to one computer (ADR-027) over the relay
/// connection that already serves it: this machine's candidates are
/// proposed, the answer says the other side's, and the lower installation
/// id dials. Every failure — an app from before the op answering an
/// error, candidates that do not answer, a ticket that cannot be had —
/// is waited out and tried again while the relay's connection lives;
/// when the other side dials, its connection arrives at this machine's
/// accept loop and registers itself, and this ends.
fn negotiate(link: Arc<Link>, direct: Arc<Direct>, target: [u8; 32], relay: Arc<Rpc>) {
    loop {
        if !relay.is_live() || direct.rpc_of(target).is_some() {
            return;
        }
        let ours: Vec<String> = direct.addresses().iter().map(|at| at.to_string()).collect();
        // Any refusal at all says only "stay on the relay", never a fault
        // — an app from before the op, the switch off there, a list that
        // is not a list. So does an answer that is not one.
        let offered: Vec<SocketAddr> = match relay.call("direct_proposal", json!({ "addrs": ours }))
        {
            Ok(answer) => answer["addrs"]
                .as_array()
                .map(|list| {
                    list.iter()
                        .filter_map(|one| one.as_str())
                        .filter_map(|text| text.parse().ok())
                        .collect()
                })
                .unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        // The other side's list as this side dials it: trimmed to the
        // diallable eight before any packet is sent.
        let theirs = diallable(&offered);
        if theirs.is_empty() {
            std::thread::sleep(NEGOTIATE_EVERY);
            continue;
        }
        // The tie-break: not our side to dial — the other side's dial
        // arrives at this machine's accept loop and registers itself.
        if !dials(direct.install_id(), target) {
            return;
        }
        // The dial's pre-check ticket: the one the relay connection
        // proved for this computer.
        let Some(ticket) = link.ticket_of(target) else {
            std::thread::sleep(NEGOTIATE_EVERY);
            continue;
        };
        if direct.connect(&ticket, &theirs).is_ok() {
            return;
        }
        std::thread::sleep(NEGOTIATE_EVERY);
    }
}

/// The other side's offered list as this side will dial it (ADR-027):
/// only the addresses this machine would offer of its own — loopback,
/// link-local and unspecified are never diallable from another computer
/// — and never more than the protocol's eight. A longer list, or a list
/// of its own choosing, from a hostile computer of the account cannot
/// make this one send packets beyond the bound the trust section names.
fn diallable(offered: &[SocketAddr]) -> Vec<SocketAddr> {
    offered
        .iter()
        .filter(|at| super::direct::worth_dialling(at))
        .take(super::direct::DIRECT_ADDR_CAP)
        .copied()
        .collect()
}

impl super::engine::Endpoint for PeerEndpoint {
    fn stat(&self, path: &str) -> Result<Option<super::Stat>, String> {
        self.with(|far| far.stat(path))
    }

    fn list(&self, dir: &str) -> Result<super::Listing, String> {
        self.with(|far| far.list(dir))
    }

    fn ensure_dir(&self, path: &str) -> Result<(), String> {
        self.with(|far| far.ensure_dir(path))
    }

    fn remove_file(&self, path: &str) -> Result<(), String> {
        self.with(|far| far.remove_file(path))
    }

    fn remove_dir_if_empty(&self, path: &str) -> Result<(), String> {
        self.with(|far| far.remove_dir_if_empty(path))
    }

    fn open_read(
        &self,
        path: &str,
    ) -> Result<
        (
            Arc<dyn super::transfer::ChunkReader>,
            super::transfer::OpenedRead,
        ),
        String,
    > {
        self.with(|far| far.open_read(path))
    }

    fn open_write(
        &self,
        path: &str,
        size: u64,
        mtime_ms: u64,
        job: &str,
    ) -> Result<(Arc<dyn super::transfer::Sink>, Vec<usize>), String> {
        self.with(|far| far.open_write(path, size, mtime_ms, job))
    }

    fn discard(&self, path: &str, job: &str) -> Result<(), String> {
        self.with(|far| far.discard(path, job))
    }

    fn ping(&self) -> Result<(), String> {
        self.rpc()
            .and_then(|rpc| rpc.call("ping", json!({})))
            .map(|_| ())
    }

    /// Which path a connection freshly made to this computer uses: a live
    /// direct one, else the relay's.
    fn via(&self) -> Option<&'static str> {
        Some(if self.direct.rpc_of(self.target).is_some() {
            "direct"
        } else {
            "relay"
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::direct::{DIRECT_ADDR_CAP, DirectOptions};
    use crate::commander::engine::Endpoint;
    use crate::commander::engine::{CopyArgs, Engine, LocalEndpoint};
    use crate::commander::engine::{Job, JobKind, JobState, Via};
    use crate::commander::local::SEP;
    use crate::commander::testkit::{Scratch, first_difference, pattern};
    use base64::Engine as _;
    use ed25519_dalek::{Signer, SigningKey};
    use std::process::{Child, Command, Stdio};
    use std::sync::atomic::AtomicUsize;
    use std::time::Instant;

    /// The account server's signing key for the tests, and the list the apps trust.
    fn keys() -> (SigningKey, Vec<(u8, [u8; 32])>) {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let mut public = [0u8; 32];
        public.copy_from_slice(&signing.verifying_key().to_bytes());
        (signing, vec![(1, public)])
    }

    /// A ticket the way the account server makes it, with `left_ms` to go.
    fn ticket_expiring_in(
        signing: &SigningKey,
        public_key: [u8; 32],
        account: [u8; 16],
        left_ms: u64,
    ) -> Ticket {
        let mut head = [0u8; SIGNED];
        head[..4].copy_from_slice(b"DZT1");
        head[4] = 1;
        head[8..24].copy_from_slice(&account);
        head[24..56].copy_from_slice(&public_key);
        head[56..64].copy_from_slice(&((super::super::now_ms() + left_ms).to_le_bytes()));
        head[64..80].copy_from_slice(&[3u8; 16]);
        let mut bytes = head.to_vec();
        bytes.extend_from_slice(&signing.sign(&head).to_bytes());
        Ticket::from_bytes(&bytes).expect("a ticket")
    }

    /// A ticket the way the account server makes it.
    fn ticket(signing: &SigningKey, public_key: [u8; 32], account: [u8; 16]) -> Ticket {
        ticket_expiring_in(signing, public_key, account, 600_000)
    }

    /// A ticket that ran out as it was made.
    fn ticket_run_out(signing: &SigningKey, public_key: [u8; 32], account: [u8; 16]) -> Ticket {
        ticket_expiring_in(signing, public_key, account, 0)
    }

    struct Relay {
        child: Child,
        port: u16,
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0")
            .expect("a port")
            .local_addr()
            .expect("the address")
            .port()
    }

    /// The relay service on this machine, from the tracker repository
    /// (`DEEPARZAK_RELAY_JS` names its file; without it these tests say so
    /// and are skipped).
    fn start_relay(port: u16, public: [u8; 32]) -> Option<Relay> {
        let Ok(script) = std::env::var("DEEPARZAK_RELAY_JS") else {
            eprintln!(
                "SKIPPED: DEEPARZAK_RELAY_JS is not set, so the relay service's file is not known"
            );
            return None;
        };
        let child = Command::new("node")
            .arg(&script)
            .env("PORT", port.to_string())
            .env("HOST", "127.0.0.1")
            .env(
                "RELAY_TICKET_PUBLIC_KEYS",
                format!(
                    "1:{}",
                    base64::engine::general_purpose::STANDARD.encode(public)
                ),
            )
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("node, for the relay");
        let relay = Relay { child, port };
        let deadline = Instant::now() + Duration::from_secs(20);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < deadline, "the relay did not start");
            std::thread::sleep(Duration::from_millis(100));
        }
        Some(relay)
    }

    impl Drop for Relay {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }

    /// What one app's file service answers a direct proposal with
    /// (ADR-027): this machine's real candidates, nothing at all (an old
    /// app's shape, or the app's before the endpoint could start), or a
    /// list nothing can dial — the fallback's case.
    #[derive(Clone)]
    enum Candidates {
        Real,
        None,
        Unreachable,
        /// A list the test names, answered as though it were this
        /// machine's own.
        List(Arc<Vec<SocketAddr>>),
    }

    /// One app, as the Commander starts it.
    struct App {
        link: Arc<Link>,
        /// The direct endpoint (ADR-027), started beside the link.
        direct: Arc<Direct>,
        scratch: Scratch,
        /// Whether another computer is using this one's files now.
        active: Arc<AtomicBool>,
        /// Whether this computer's files may be used (the Settings switch).
        allows: Arc<AtomicBool>,
        /// Connections this one answered (one per connection made to it).
        served: Arc<AtomicUsize>,
        /// The file service this one last built for a connection — the
        /// direct one, once a direct connection is answered.
        last_service: Arc<Mutex<Option<Arc<FileService>>>>,
        /// What this one was told of a computer: machine, state, line.
        states: Arc<Mutex<Vec<(String, String, String)>>>,
        /// Set to make this computer's account server unreachable, so no
        /// fresh ticket can be had.
        ticket_fails: Arc<AtomicBool>,
        /// Whether this computer is signed in to an account.
        signed: Arc<AtomicBool>,
    }

    fn app(
        seed: u8,
        signing: Arc<SigningKey>,
        keys: Vec<(u8, [u8; 32])>,
        port: u16,
        names: Arc<HashMap<String, String>>,
    ) -> App {
        app_planned(
            seed,
            signing,
            keys,
            port,
            names,
            Patience {
                ping_every: PING_EVERY,
                silent_max: SILENT_MAX,
            },
            Candidates::None,
        )
    }

    /// One app with the link's patience set by the test.
    fn app_patient(
        seed: u8,
        signing: Arc<SigningKey>,
        keys: Vec<(u8, [u8; 32])>,
        port: u16,
        names: Arc<HashMap<String, String>>,
        patience: Patience,
    ) -> App {
        app_planned(seed, signing, keys, port, names, patience, Candidates::None)
    }

    /// One app with the link's patience and the direct path's plan set by
    /// the test: the relay link and the direct endpoint side by side
    /// (ADR-027), answering the same ticket source, the same switch and
    /// the same file service.
    fn app_planned(
        seed: u8,
        signing: Arc<SigningKey>,
        keys: Vec<(u8, [u8; 32])>,
        port: u16,
        names: Arc<HashMap<String, String>>,
        patience: Patience,
        candidates: Candidates,
    ) -> App {
        let identity = Identity::from_seed(&[seed; 32]);
        let (scratch, active, allows) = (
            Scratch::new("relay-app"),
            Arc::new(AtomicBool::new(false)),
            Arc::new(AtomicBool::new(true)),
        );
        let served = Arc::new(AtomicUsize::new(0));
        let (last_service, states) = (Arc::new(Mutex::new(None)), Arc::new(Mutex::new(Vec::new())));
        let (ticket_fails, signed) = (AtomicBool::new(false), AtomicBool::new(true));
        let (ticket_fails, signed) = (Arc::new(ticket_fails), Arc::new(signed));
        // The direct endpoint is made after the options are, and the file
        // service answers the direct proposal from it: a holder joins them.
        let direct_made = Arc::new(Mutex::new(None::<Arc<Direct>>));
        let ticket: Arc<dyn Fn() -> Result<(String, Ticket), String> + Send + Sync> = {
            let (fails, signing, identity) = (
                Arc::clone(&ticket_fails),
                Arc::clone(&signing),
                identity.clone(),
            );
            Arc::new(move || {
                if fails.load(Ordering::SeqCst) {
                    return Err("the account server is not answering".to_owned());
                }
                Ok((
                    format!("http://127.0.0.1:{port}"),
                    ticket(&signing, identity.public_key, [5u8; 16]),
                ))
            })
        };
        let accepts: Arc<dyn Fn(&Peer) -> bool + Send + Sync> = {
            let allows = Arc::clone(&allows);
            Arc::new(move |_| allows.load(Ordering::SeqCst))
        };
        let handler: ServiceFor = {
            let (served, last_service, plan, direct_made, allows, signed) = (
                Arc::clone(&served),
                Arc::clone(&last_service),
                candidates,
                Arc::clone(&direct_made),
                Arc::clone(&allows),
                Arc::clone(&signed),
            );
            Arc::new(move |_| {
                served.fetch_add(1, Ordering::SeqCst);
                let addresses = match &plan {
                    Candidates::Real => lock(&direct_made).clone().map(|direct| {
                        Arc::new(move || direct.addresses())
                            as Arc<dyn Fn() -> Vec<SocketAddr> + Send + Sync>
                    }),
                    Candidates::Unreachable => Some(Arc::new(|| {
                        vec![SocketAddr::new(
                            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
                            1,
                        )]
                    })
                        as Arc<dyn Fn() -> Vec<SocketAddr> + Send + Sync>),
                    Candidates::List(list) => {
                        let list = Arc::clone(list);
                        Some(Arc::new(move || (*list).clone())
                            as Arc<dyn Fn() -> Vec<SocketAddr> + Send + Sync>)
                    }
                    Candidates::None => None,
                };
                // The account session stands in front of every call, as
                // the host wires it: a direct connection that was open
                // when the sign-in ended stops serving at that moment,
                // the same as a relayed one.
                let (allows, signed) = (Arc::clone(&allows), Arc::clone(&signed));
                let switch = Arc::new(move || {
                    allows.load(Ordering::SeqCst) && signed.load(Ordering::SeqCst)
                }) as Arc<dyn Fn() -> bool + Send + Sync>;
                let service =
                    FileService::with_addresses(Arc::new(|_, _| {}), Some(switch), None, addresses);
                *lock(&last_service) = Some(Arc::clone(&service));
                service
            })
        };
        let signed_in: Arc<dyn Fn() -> bool + Send + Sync> = {
            let signed = Arc::clone(&signed);
            Arc::new(move || signed.load(Ordering::SeqCst))
        };
        let link = Link::start(Arc::new(LinkOptions {
            keys: keys.clone(),
            identity: identity.clone(),
            ticket: Arc::clone(&ticket),
            resolve: Arc::new(move |id: &str| {
                names
                    .get(id)
                    .map(|key| (key.clone(), Some(format!("the {key} computer"))))
            }),
            accepts: Arc::clone(&accepts),
            handler: Arc::clone(&handler),
            remote_active: Arc::new({
                let active = Arc::clone(&active);
                move |peer| active.store(peer.is_some(), Ordering::SeqCst)
            }),
            session_ended: Arc::new(|_, _| {}),
            peer_state: Arc::new({
                let states = Arc::clone(&states);
                move |machine: &str, state: &str, detail: &str| {
                    lock(&states).push((machine.to_owned(), state.to_owned(), detail.to_owned()));
                }
            }),
            patience,
            signed_in: Arc::clone(&signed_in),
        }))
        .expect("the link");
        let direct = Direct::start(DirectOptions {
            keys,
            identity,
            ticket,
            resolve: Arc::new(|_: &str| None),
            accepts,
            handler,
            remote_active: Arc::new({
                let active = Arc::clone(&active);
                move |peer| active.store(peer.is_some(), Ordering::SeqCst)
            }),
            session_ended: Arc::new(|_, _| {}),
            signed_in,
        })
        .expect("the direct endpoint");
        *lock(&direct_made) = Some(Arc::clone(&direct));
        App {
            link,
            direct,
            scratch,
            active,
            allows,
            served,
            last_service,
            states,
            ticket_fails,
            signed,
        }
    }

    /// A candidate a computer on this same machine can dial at one app's
    /// direct endpoint: its IPv4 port on the loopback address.
    fn loopback_of(direct: &Direct) -> Option<SocketAddr> {
        let port = direct
            .addresses()
            .into_iter()
            .find(|at| at.is_ipv4())?
            .port();
        Some(SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port,
        ))
    }

    fn wait_for(engine: &Engine, id: &str, ready: impl Fn(&Job) -> bool) -> Job {
        let deadline = Instant::now() + Duration::from_secs(180);
        loop {
            let job = engine.job(id).expect("the job");
            if ready(&job) {
                return job;
            }
            assert!(
                Instant::now() < deadline,
                "the job never got further than {job:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn settled(job: &Job) -> bool {
        matches!(
            job.state,
            JobState::Done | JobState::Failed | JobState::Paused | JobState::Cancelled
        )
    }

    #[test]
    fn the_ticket_vector_the_account_server_and_the_relay_share() {
        // Signed by the seed 00..1f for the public key 11 x 32 (ADR-025's
        // shared vector): what the account server's own test pins.
        const VECTOR: &str = "RFpUMQEAAAB+Ne2jBa1Q88ev1ZthUzxTEREREREREREREREREREREREREREREREREREREREREREAaOXPiwEAACAhIiMkJSYnKCkqKywtLi+Qm6BKveBgDJIKMiNLYDTBUJjrTHWEUObVrKBa/TF+gW16v3y5eWGUIHKf+bDluPhmjz2GVWbBC+g+KxXHRcsM";
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(VECTOR)
            .expect("base64");
        let parsed = Ticket::from_bytes(&decoded).expect("the vector's ticket");
        assert_eq!(parsed.key_id, 1);
        assert_eq!(
            parsed
                .account
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "7e35eda305ad50f3c7afd59b61533c53"
        );
        assert_eq!(parsed.public_key, [0x11u8; 32]);
        assert_eq!(parsed.expires_ms, 1_700_000_000_000);
        let signing = SigningKey::from_bytes(&{
            let mut seed = [0u8; 32];
            for (i, slot) in seed.iter_mut().enumerate() {
                *slot = i as u8;
            }
            seed
        });
        let mut public = [0u8; 32];
        public.copy_from_slice(&signing.verifying_key().to_bytes());
        assert_eq!(
            public
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
            "03a107bff3ce10be1d70dd18e74bc09967e4d6309ba50d5f1ddc8664125531b8"
        );
        // The signature is the account server's; the ticket has run out (2023).
        assert_eq!(parsed.verify(&[(1, public)], 1_600_000_000_000), Ok(()));
        assert_eq!(
            parsed.verify(&[(1, public)], super::super::now_ms()),
            Err("The ticket has run out".to_owned())
        );
        // A list holding a key of zero bytes is not a way in: it is refused before any check of the signature.
        assert_eq!(
            parsed.verify(&[(1, [0u8; 32])], 1_600_000_000_000),
            Err("The ticket's signing key is not a key this app can check".to_owned())
        );
        assert!(parsed.verify(&[], 1_600_000_000_000).is_err());
        let mut forged = decoded;
        forged[30] ^= 1;
        assert!(
            Ticket::from_bytes(&forged)
                .expect("still a ticket")
                .verify(&[(1, public)], 1_600_000_000_000)
                .is_err(),
            "a changed key is not signed"
        );
        let mut cut = forged.clone();
        cut.pop();
        assert!(Ticket::from_bytes(&cut).is_err());
        // 43 or 44 characters, by what the digest's first byte is.
        assert!(
            (43..=44).contains(&b58_encode(&parsed.install_id()).len()),
            "{}",
            b58_encode(&parsed.install_id())
        );
        assert_eq!(
            b58_decode(&b58_encode(&parsed.install_id())).as_deref(),
            Some(parsed.install_id().as_slice())
        );
        assert!(
            b58_decode("0OIl").is_none(),
            "the alphabet has no 0, O, I or l"
        );
        assert!(b58_decode("").is_some(), "nothing decodes to nothing");
        assert_eq!(b58_encode(&[0, 0, 1]), "112");
        assert_eq!(b58_decode("112").as_deref(), Some([0u8, 0, 1].as_slice()));
    }

    #[test]
    fn a_signing_key_of_zero_bytes_is_refused_before_any_check() {
        use ed25519_dalek::Verifier;
        // Why such a key is refused by name: the curve takes zero bytes for
        // a key, and against it a signature of zero bytes passes the
        // ordinary check for about one message in four (measured,
        // 2026-12-21) — and the nonce in a ticket is the forger's to pick.
        let zero = VerifyingKey::from_bytes(&[0u8; 32]).expect("the curve takes it");
        let made_of_nothing = Signature::from_slice(&[0u8; 64]).expect("a signature's shape");
        const VECTOR: &str = "RFpUMQEAAAB+Ne2jBa1Q88ev1ZthUzxTEREREREREREREREREREREREREREREREREREREREREREAaOXPiwEAACAhIiMkJSYnKCkqKywtLi+Qm6BKveBgDJIKMiNLYDTBUJjrTHWEUObVrKBa/TF+gW16v3y5eWGUIHKf+bDluPhmjz2GVWbBC+g+KxHDRcsM";
        let mut forged = base64::engine::general_purpose::STANDARD
            .decode(VECTOR)
            .expect("base64");
        let nonces = (0..=200u8).filter(|nonce| {
            forged[64..80].fill(*nonce);
            zero.verify(&forged[..SIGNED], &made_of_nothing).is_ok()
        });
        assert!(
            nonces.count() > 0,
            "some nonces would pass for a key of zeros"
        );
        // So: a list holding the zero key is refused before any check — for
        // the ticket that would have passed, and for any other.
        forged[80..].fill(0);
        let forged = Ticket::from_bytes(&forged).expect("still a ticket's shape");
        assert_eq!(
            forged.verify(&[(1, [0u8; 32])], 1_600_000_000_000),
            Err("The ticket's signing key is not a key this app can check".to_owned())
        );
        // And against a real key the ticket signed with nothing is not signed
        // at all (the strict check, which this app uses, wants no part of it).
        let signing = SigningKey::from_bytes(&[9u8; 32]);
        let real = signing.verifying_key().to_bytes();
        assert!(forged.verify(&[(1, real)], 1_600_000_000_000).is_err());
        assert!(
            TICKET_KEYS.iter().all(|(_, key)| *key != [0u8; 32]),
            "never a zero key in the app's list"
        );
        // And each is one this app can check with, under its own id: a key
        // of the curve (one mis-copied byte can make one that is not).
        let mut ids: Vec<u8> = TICKET_KEYS.iter().map(|(id, _)| *id).collect();
        ids.sort_unstable();
        assert!(
            ids.windows(2).all(|pair| pair[0] != pair[1]),
            "no id twice in the app's list"
        );
        assert!(
            TICKET_KEYS
                .iter()
                .all(|(_, key)| VerifyingKey::from_bytes(key).is_ok()),
            "every key in the app's list is a key of the curve"
        );
    }

    #[test]
    fn two_apps_copy_through_the_relay_and_a_switched_off_one_refuses() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let Some(relay) = start_relay(free_port(), keys[0].1) else {
            return;
        };
        let port = relay.port;
        let a_identity = Identity::from_seed(&[21; 32]);
        let b_identity = Identity::from_seed(&[22; 32]);
        let names = Arc::new(HashMap::from([
            (b58_encode(&a_identity.install_id()), "a".to_owned()),
            (b58_encode(&b_identity.install_id()), "b".to_owned()),
        ]));
        let a = app(
            21,
            Arc::clone(&signing),
            keys.clone(),
            port,
            Arc::clone(&names),
        );
        let b = app(22, Arc::clone(&signing), keys, port, names);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !a.link.is_live() || !b.link.is_live() {
            assert!(Instant::now() < deadline, "the links never came up");
            std::thread::sleep(Duration::from_millis(20));
        }
        // A reads B's folder through the relay.
        let far = PeerEndpoint::new(
            Arc::clone(&a.link),
            Arc::clone(&a.direct),
            b_identity.install_id(),
        );
        far.ping().expect("a ping through the relay");
        assert_eq!(
            far.stat(&b.scratch.root).expect("stat").map(|s| s.kind),
            Some(super::super::Kind::Dir)
        );
        // A copies its tree into B's folder.
        a.scratch.folder(&format!("from{SEP}sub"));
        let len = 3 * super::super::transfer::CHUNK + 11;
        a.scratch
            .write(&format!("from{SEP}big.bin"), &pattern(len, 12));
        a.scratch
            .write(&format!("from{SEP}sub{SEP}note.txt"), b"through the relay");
        b.scratch.folder("to");
        let jobs = Scratch::new("relay-jobs");
        // The app keeps one connection per computer: the job goes over the
        // one the listing used, not over one of its own.
        let kept: Arc<PeerEndpoint> = Arc::clone(&far);
        let engine_far: Arc<dyn super::super::engine::Endpoint> = kept;
        let engine = Engine::new(
            jobs.dir.clone(),
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn super::super::engine::Endpoint>),
                Some("b") => Ok(Arc::clone(&engine_far)),
                _ => Err("not a machine".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine");
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Copy,
                src_machine: None,
                src_paths: vec![a.scratch.path("from")],
                dst_machine: Some("b".to_owned()),
                dst_dir: b.scratch.path("to"),
            })
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        let (from, to) = (
            a.scratch.path(&format!("from{SEP}big.bin")),
            b.scratch.path(&format!("to{SEP}from{SEP}big.bin")),
        );
        assert!(
            super::super::transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
        assert_eq!(
            b.scratch.read(&format!("to{SEP}from{SEP}sub{SEP}note.txt")),
            b"through the relay"
        );
        // B saw that another computer was using its files — over ONE
        // connection: the ping, the listing and the whole job.
        assert!(
            b.active.load(Ordering::SeqCst),
            "B shows the sign while A's connection is open"
        );
        assert_eq!(
            b.served.load(Ordering::SeqCst),
            1,
            "one connection answered all of it"
        );
        // A computer that switched file access off refuses.
        b.allows.store(false, Ordering::SeqCst);
        let again = PeerEndpoint::new(
            Arc::clone(&a.link),
            Arc::clone(&a.direct),
            b_identity.install_id(),
        );
        let why = again.ping().unwrap_err();
        assert!(
            why.contains("switched off") || why.contains("refused"),
            "{why}"
        );
        drop(again);
        // What nothing uses any more is let go: B is told, its sign goes
        // down, and the session is said to have ended.
        drop(engine);
        drop(far);
        let deadline = Instant::now() + Duration::from_secs(10);
        while b.active.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "B was not told the connection ended"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        a.link.stop();
        b.link.stop();
    }

    #[test]
    fn a_relay_that_stops_mid_copy_is_waited_for_and_the_copy_goes_on() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let port = free_port();
        let a_identity = Identity::from_seed(&[31; 32]);
        let b_identity = Identity::from_seed(&[32; 32]);
        let names = Arc::new(HashMap::from([
            (b58_encode(&a_identity.install_id()), "a".to_owned()),
            (b58_encode(&b_identity.install_id()), "b".to_owned()),
        ]));
        let Some(relay) = start_relay(port, keys[0].1) else {
            return;
        };
        let a = app(
            31,
            Arc::clone(&signing),
            keys.clone(),
            port,
            Arc::clone(&names),
        );
        let b = app(32, Arc::clone(&signing), keys.clone(), port, names);
        let deadline = Instant::now() + Duration::from_secs(20);
        while !a.link.is_live() || !b.link.is_live() {
            assert!(Instant::now() < deadline, "the links never came up");
            std::thread::sleep(Duration::from_millis(20));
        }
        let len = 320 * super::super::transfer::CHUNK;
        a.scratch.write("big.bin", &pattern(len, 13));
        b.scratch.folder("to");
        let jobs = Scratch::new("relay-jobs");
        let far = PeerEndpoint::new(
            Arc::clone(&a.link),
            Arc::clone(&a.direct),
            b_identity.install_id(),
        );
        let engine_far: Arc<dyn super::super::engine::Endpoint> = far;
        let engine = Engine::new(
            jobs.dir.clone(),
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn super::super::engine::Endpoint>),
                Some("b") => Ok(Arc::clone(&engine_far) as Arc<dyn super::super::engine::Endpoint>),
                _ => Err("not a machine".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine");
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Copy,
                src_machine: None,
                src_paths: vec![a.scratch.path("big.bin")],
                dst_machine: Some("b".to_owned()),
                dst_dir: b.scratch.path("to"),
            })
            .expect("the job");
        // The relay dies once the copy is under way.
        wait_for(&engine, &id, |job| job.done_bytes > 0);
        drop(relay);
        let part = format!("to{SEP}big.bin.deeparzak-{id}.part");
        let waiting = wait_for(&engine, &id, |job| {
            matches!(
                job.state,
                JobState::Connecting | JobState::Failed | JobState::Done
            ) && job.done_bytes < len as u64
        });
        assert_eq!(waiting.state, JobState::Connecting, "{waiting:?}");
        assert!(
            waiting.done_bytes < len as u64,
            "the copy was cut short: {} of {waiting:?}",
            waiting.done_bytes
        );
        assert!(b.scratch.exists(&part), "what arrived stayed");
        assert!(!b.scratch.exists(&format!("to{SEP}big.bin")));
        // The relay comes back (the same address): both computers find it
        // again, and the copy goes on from what was received.
        let _relay = start_relay(port, keys[0].1).expect("the relay again");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(
            super::super::transfer::same_bytes(
                &a.scratch.path("big.bin"),
                &b.scratch.path(&format!("to{SEP}big.bin"))
            ),
            "{}",
            first_difference(
                &a.scratch.path("big.bin"),
                &b.scratch.path(&format!("to{SEP}big.bin"))
            )
            .unwrap_or_default()
        );
        assert!(!b.scratch.exists(&part));
        a.link.stop();
        b.link.stop();
    }

    /// The relay service, and two computers on it, both live. `None` where
    /// the relay service's file is not named for these tests.
    fn two_apps(patience: Patience) -> Option<(Relay, Arc<SigningKey>, App, App)> {
        two_apps_planned(patience, Candidates::None)
    }

    /// The same, with the two computers' direct-path plan set by the test
    /// (ADR-027).
    fn two_apps_planned(
        patience: Patience,
        candidates: Candidates,
    ) -> Option<(Relay, Arc<SigningKey>, App, App)> {
        let (signing, trusted) = keys();
        let signing = Arc::new(signing);
        let relay = start_relay(free_port(), trusted[0].1)?;
        let port = relay.port;
        let (a_identity, b_identity) = (
            Identity::from_seed(&[21; 32]),
            Identity::from_seed(&[22; 32]),
        );
        let names = Arc::new(HashMap::from([
            (b58_encode(&b_identity.install_id()), "b".to_owned()),
            (b58_encode(&a_identity.install_id()), "a".to_owned()),
        ]));
        let a = app_planned(
            21,
            Arc::clone(&signing),
            trusted.clone(),
            port,
            Arc::clone(&names),
            patience,
            candidates.clone(),
        );
        let b = app_planned(
            22,
            Arc::clone(&signing),
            trusted,
            port,
            names,
            patience,
            candidates,
        );
        let deadline = Instant::now() + Duration::from_secs(20);
        while !a.link.is_live() || !b.link.is_live() {
            assert!(Instant::now() < deadline, "the links never came up");
            std::thread::sleep(Duration::from_millis(20));
        }
        Some((relay, signing, a, b))
    }

    fn b_id() -> [u8; 32] {
        Identity::from_seed(&[22; 32]).install_id()
    }

    /// The endpoint swap (ADR-027): a live direct connection serves first,
    /// and when it dies the relay's serves the next call without a word.
    /// The window is told "direct" while it serves, and "ready" again when
    /// the relay takes over.
    #[test]
    fn a_live_direct_connection_serves_first_and_the_relay_takes_over_when_it_dies() {
        let Some((_relay, signing, a, b)) = two_apps(Patience::default()) else {
            return;
        };
        // The test dials the loopback where production dials the other
        // machine's adapter addresses; without an IPv4 candidate on this
        // machine there is nothing here to dial.
        let Some(at) = loopback_of(&b.direct) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let theirs = ticket(
            &signing,
            Identity::from_seed(&[22; 32]).public_key,
            [5u8; 16],
        );
        let direct = a
            .direct
            .connect(&theirs, &[at])
            .expect("the direct connection");
        // The endpoint serves the direct one first, and says so.
        let endpoint = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        assert!(Arc::ptr_eq(&endpoint.rpc().expect("a connection"), &direct));
        assert_eq!(endpoint.via(), Some("direct"));
        // It dies: the next call falls back to the relay's connection, and
        // the endpoint says that instead.
        direct.close();
        let deadline = Instant::now() + Duration::from_secs(10);
        while a.direct.rpc_of(b_id()).is_some() {
            assert!(Instant::now() < deadline, "the direct connection lived on");
            std::thread::sleep(Duration::from_millis(10));
        }
        let relay = endpoint.rpc().expect("the relay takes over");
        assert!(!Arc::ptr_eq(&relay, &direct));
        assert_eq!(endpoint.via(), Some("relay"));
        // The window was told which path, through the same states the
        // relay reports its own in.
        let said = lock(&a.states).clone();
        assert!(
            said.contains(&("b".to_owned(), "direct".to_owned(), String::new())),
            "{said:?}"
        );
        assert!(
            said.contains(&("b".to_owned(), "ready".to_owned(), String::new())),
            "{said:?}"
        );
    }

    /// The tie-break (ADR-027): the side whose installation id is lower
    /// dials, so of two computers exactly one sends — the other's accept
    /// loop takes the dial when it arrives.
    #[test]
    fn the_lower_installation_id_dials_and_exactly_one_side_does() {
        // The comparison, as the negotiator makes it.
        let (low, high) = ([1u8; 32], [2u8; 32]);
        assert!(dials(low, high));
        assert!(!dials(high, low));
        // Equal ids never happen (a listener refuses its own), and the
        // word is still "no dial".
        assert!(!dials(low, low));
        // And what each side does with it, in one account on this machine:
        // whichever of the two has the lower id dials, and the other side
        // gets the connection from its accept loop.
        let Some((_relay, signing, a, b)) = two_apps(Patience::default()) else {
            return;
        };
        let (a_id, b_id) = (Identity::from_seed(&[21; 32]).install_id(), b_id());
        // The test makes the lower side the dialer rather than assuming
        // the seeds' order, and dials the other side's endpoint.
        let (dialer, answerer, answerer_seed) = if dials(a_id, b_id) {
            (&a, &b, [22u8; 32])
        } else {
            (&b, &a, [21u8; 32])
        };
        let Some(at) = loopback_of(&answerer.direct) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let theirs = ticket(
            &signing,
            Identity::from_seed(&answerer_seed).public_key,
            [5u8; 16],
        );
        dialer
            .direct
            .connect(&theirs, &[at])
            .expect("the lower id dials");
        let dialer_id = if dials(a_id, b_id) { a_id } else { b_id };
        // The answerer's side of the handshake lands moments after the
        // dialer's: the test waits for the accept loop to register it.
        let deadline = Instant::now() + Duration::from_secs(10);
        while !answerer
            .direct
            .rpc_of(dialer_id)
            .is_some_and(|kept| kept.is_live())
        {
            assert!(
                Instant::now() < deadline,
                "the accept loop never took the dial"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// A computer whose app is from before the direct path (or whose
    /// service has none behind it) answers the proposal with an error:
    /// the caller stays on the relay and never dials, trying again only
    /// on the quiet cadence — old apps keep working, nothing to configure.
    #[test]
    fn an_app_without_the_direct_path_is_left_on_the_relay() {
        let Some((_relay, _signing, a, _b)) = two_apps(Patience::default()) else {
            return;
        };
        let endpoint = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        endpoint.ping().expect("the relay serves");
        // The negotiator asked, was refused, and waits: nothing is dialled.
        std::thread::sleep(Duration::from_secs(2));
        assert!(
            a.direct.rpc_of(b_id()).is_none(),
            "no direct connection was made to a computer that refused the proposal"
        );
        assert_eq!(endpoint.via(), Some("relay"));
        // And the relay's connection serves on.
        endpoint.ping().expect("still the relay");
    }

    /// End to end (ADR-027): a copy between two engines of one account.
    /// Where the direct path answers, the job's word says direct and the
    /// bytes go over the direct connection; where the candidates do not
    /// answer, the copy goes on through the relay and the word says
    /// relay — the always-works path is never held up.
    #[test]
    fn a_copy_takes_the_direct_path_where_it_answers_and_the_relay_where_it_does_not() {
        // The reachable case: two computers whose direct path answers.
        let Some((_relay, _signing, a, b)) =
            two_apps_planned(Patience::default(), Candidates::Real)
        else {
            return;
        };
        let (a_id, theirs) = (Identity::from_seed(&[21; 32]).install_id(), b_id());
        // Whichever of the two has the lower id is the side whose endpoint
        // dials (the tie-break); the copy is started from that side, the
        // way a person's Commander starts one from their computer.
        let (from, to, to_id) = if dials(a_id, theirs) {
            (&a, &b, theirs)
        } else {
            (&b, &a, a_id)
        };
        let endpoint = PeerEndpoint::new(Arc::clone(&from.link), Arc::clone(&from.direct), to_id);
        // One call over the relay starts the negotiator; the direct path
        // comes up on its own (this machine's adapters stand in for the
        // two machines').
        endpoint
            .ping()
            .expect("the relay serves while the direct path is looked for");
        let deadline = Instant::now() + Duration::from_secs(20);
        while from.direct.rpc_of(to_id).is_none() {
            assert!(Instant::now() < deadline, "the direct path was never found");
            std::thread::sleep(Duration::from_millis(20));
        }
        let len = 2 * super::super::transfer::CHUNK + 9;
        from.scratch
            .write(&format!("give{SEP}big.bin"), &pattern(len, 14));
        to.scratch.folder("got");
        let jobs = Scratch::new("direct-jobs");
        let engine_far: Arc<dyn super::super::engine::Endpoint> = endpoint;
        let engine = Engine::new(
            jobs.dir.clone(),
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn super::super::engine::Endpoint>),
                Some("b") => Ok(Arc::clone(&engine_far)),
                _ => Err("not a machine".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine");
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Copy,
                src_machine: None,
                src_paths: vec![from.scratch.path("give")],
                dst_machine: Some("b".to_owned()),
                dst_dir: to.scratch.path("got"),
            })
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        // The row's word: direct.
        assert_eq!(job.via, Some(Via("direct")), "{job:?}");
        let (from_path, to_path) = (
            from.scratch.path(&format!("give{SEP}big.bin")),
            to.scratch.path(&format!("got{SEP}give{SEP}big.bin")),
        );
        assert!(
            super::super::transfer::same_bytes(&from_path, &to_path),
            "{}",
            first_difference(&from_path, &to_path).unwrap_or_default()
        );
        // The bytes went over the direct connection: the file service the
        // other side built for it received the file.
        let service = lock(&to.last_service).clone().expect("the last service");
        assert!(
            service.tally().1 >= 1,
            "the file was received over the direct connection's service"
        );
        drop(engine);

        // The unreachable case: another pair, whose offered candidate
        // nothing can dial. The copy goes on through the relay, the row
        // says relay, and nothing was dialled.
        let Some((_relay, _signing, a, b)) =
            two_apps_planned(Patience::default(), Candidates::Unreachable)
        else {
            return;
        };
        let (a_id, theirs) = (Identity::from_seed(&[21; 32]).install_id(), b_id());
        let (from, to, to_id) = if dials(a_id, theirs) {
            (&a, &b, theirs)
        } else {
            (&b, &a, a_id)
        };
        let endpoint = PeerEndpoint::new(Arc::clone(&from.link), Arc::clone(&from.direct), to_id);
        from.scratch
            .write(&format!("give{SEP}big.bin"), &pattern(len, 15));
        to.scratch.folder("got");
        let jobs = Scratch::new("relay-fallback-jobs");
        let engine_far: Arc<dyn super::super::engine::Endpoint> = endpoint;
        let engine = Engine::new(
            jobs.dir.clone(),
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn super::super::engine::Endpoint>),
                Some("b") => Ok(Arc::clone(&engine_far)),
                _ => Err("not a machine".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine");
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Copy,
                src_machine: None,
                src_paths: vec![from.scratch.path("give")],
                dst_machine: Some("b".to_owned()),
                dst_dir: to.scratch.path("got"),
            })
            .expect("the job");
        // The negotiator gets its round in while the copy runs: the
        // candidate is dialled and does not answer.
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(job.via, Some(Via("relay")), "{job:?}");
        let (from_path, to_path) = (
            from.scratch.path(&format!("give{SEP}big.bin")),
            to.scratch.path(&format!("got{SEP}give{SEP}big.bin")),
        );
        assert!(
            super::super::transfer::same_bytes(&from_path, &to_path),
            "{}",
            first_difference(&from_path, &to_path).unwrap_or_default()
        );
        assert!(
            from.direct.rpc_of(to_id).is_none(),
            "no direct connection was made to an unreachable candidate"
        );
    }

    /// Answers like a relay that has gone quiet: the hello is taken and
    /// the stream held open, and then nothing is ever brought — no answer
    /// to a ping either. Its port is returned; it ends when `stop` is set.
    fn start_quiet_relay(stop: Arc<AtomicBool>) -> u16 {
        use std::io::{Read, Write};
        fn head_of(stream: &mut std::net::TcpStream) -> Option<String> {
            let mut text = Vec::new();
            let mut byte = [0u8; 1];
            while stream.read_exact(&mut byte).is_ok() {
                text.push(byte[0]);
                if text.ends_with(b"\r\n\r\n") {
                    return Some(String::from_utf8_lossy(&text).into_owned());
                }
                if text.len() > 16 * 1024 {
                    return None;
                }
            }
            None
        }
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("a port");
        let port = listener.local_addr().expect("the address").port();
        listener.set_nonblocking(true).expect("non-blocking");
        std::thread::spawn(move || {
            while !stop.load(Ordering::SeqCst) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let stop = Arc::clone(&stop);
                        std::thread::spawn(move || {
                            let mut stream = stream;
                            let _ = stream.set_read_timeout(Some(Duration::from_secs(120)));
                            while let Some(head) = head_of(&mut stream) {
                                let asked = head
                                    .lines()
                                    .next()
                                    .and_then(|line| line.split_whitespace().nth(1))
                                    .unwrap_or_default()
                                    .to_owned();
                                let length: usize = head
                                    .lines()
                                    .filter_map(|line| line.split_once(':'))
                                    .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                                    .and_then(|(_, value)| value.trim().parse().ok())
                                    .unwrap_or(0);
                                if asked == "/v1/dl" {
                                    let answer = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nCache-Control: no-store\r\n\r\n";
                                    let _ = stream.write_all(answer);
                                    // Held open, and nothing brought.
                                    while !stop.load(Ordering::SeqCst) {
                                        std::thread::sleep(Duration::from_millis(50));
                                    }
                                    return;
                                }
                                let mut body = vec![0u8; length];
                                if stream.read_exact(&mut body).is_err() {
                                    return;
                                }
                                let text = if asked == "/v1/hello" {
                                    format!("{{\"session\":\"{}\"}}", "ab".repeat(32))
                                } else {
                                    "{}".to_owned()
                                };
                                let answer = format!(
                                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{text}",
                                    text.len()
                                );
                                if stream.write_all(answer.as_bytes()).is_err() {
                                    return;
                                }
                            }
                        });
                    }
                    Err(_) => std::thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        port
    }

    /// A link that keeps bringing frames is a live one. When only a ping's
    /// reply counted as a sign of life, this very loop — one call after
    /// another over one connection, never a quiet moment long enough for a
    /// ping — had the link given up on as soon as its patience ran out:
    /// in the product, at 75 seconds of any transfer.
    #[test]
    fn a_link_that_keeps_bringing_frames_is_not_given_up_on() {
        let patience = Patience {
            ping_every: Duration::from_secs(1),
            silent_max: Duration::from_secs(3),
        };
        let Some((_relay, _signing, a, b)) = two_apps(patience) else {
            return;
        };
        let far = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        let (started, mut asked) = (Instant::now(), 0u32);
        // More than twice the patience, without a pause.
        while started.elapsed() < Duration::from_secs(7) {
            far.ping().expect("the same connection keeps answering");
            asked += 1;
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            a.link.is_live() && b.link.is_live(),
            "a busy link was given up on"
        );
        assert!(asked > 40, "{asked} calls in seven seconds");
    }

    /// A quiet link is given up on: nothing brought for as long as the
    /// patience says ends it.
    #[test]
    fn a_link_that_hears_nothing_is_given_up_on() {
        let stop = Arc::new(AtomicBool::new(false));
        let port = start_quiet_relay(Arc::clone(&stop));
        let (signing, trusted) = keys();
        let a = app_patient(
            21,
            Arc::new(signing),
            trusted,
            port,
            Arc::new(HashMap::new()),
            Patience {
                ping_every: Duration::from_millis(400),
                silent_max: Duration::from_secs(2),
            },
        );
        let deadline = Instant::now() + Duration::from_secs(15);
        while a.link.is_live() {
            assert!(
                Instant::now() < deadline,
                "a silent link was never given up on"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        a.link.stop();
        stop.store(true, Ordering::SeqCst);
    }

    /// The relay numbers the connections it hands out from 1. This
    /// computer's own used to start there too: the first call it made
    /// after taking one was on an id the relay already had, was not
    /// answered at all, and waited out its whole timeout.
    #[test]
    fn the_first_call_back_the_other_way_does_not_wait() {
        let Some((_relay, _signing, a, b)) = two_apps(Patience::default()) else {
            return;
        };
        let a_to_b = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        a_to_b.ping().expect("a to b");
        let b_to_a = PeerEndpoint::new(
            Arc::clone(&b.link),
            Arc::clone(&b.direct),
            Identity::from_seed(&[21; 32]).install_id(),
        );
        let started = Instant::now();
        b_to_a.ping().expect("b to a, at once");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the call back took {:?}: it waited",
            started.elapsed()
        );
        // And back once more on the first connection: it is the same one.
        a_to_b.ping().expect("a to b again");
    }

    /// A computer whose ticket ran out, and cannot get another yet, says
    /// "not yet" in a way the caller waits out — not a silence the caller
    /// sits out for half a minute. With an account server answering, it
    /// gets a fresh one first and takes the call.
    #[test]
    fn a_ticket_that_ran_out_is_replaced_or_said_as_not_yet() {
        let Some((_relay, signing, a, b)) = two_apps(Patience::default()) else {
            return;
        };
        let inner = lock(&b.link.current).clone().expect("live");
        *lock(&inner.ticket) = ticket_run_out(
            &signing,
            Identity::from_seed(&[22; 32]).public_key,
            [5u8; 16],
        );
        std::thread::sleep(Duration::from_millis(20));
        b.ticket_fails.store(true, Ordering::SeqCst);
        let far = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        let (started, refused) = (Instant::now(), far.ping().expect_err("not yet"));
        assert!(
            refused.starts_with(super::super::engine::LINK),
            "not one to wait for: {refused}"
        );
        assert!(refused.contains("not ready"), "{refused}");
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the refusal took {:?}",
            started.elapsed()
        );
        // The account server answers again: the next call goes through.
        b.ticket_fails.store(false, Ordering::SeqCst);
        far.ping().expect("a fresh ticket was had");
        assert!(
            lock(&inner.ticket).expires_ms > super::super::now_ms(),
            "the ticket was not replaced"
        );
    }

    /// Signed out, the session with the relay ends: the computer's files
    /// are not reachable through it, and the computer it was connected to
    /// is told at once.
    #[test]
    fn a_signed_out_computer_is_not_reachable() {
        let Some((_relay, _signing, a, b)) = two_apps(Patience::default()) else {
            return;
        };
        let a_to_b = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id());
        a_to_b.ping().expect("a to b");
        b.signed.store(false, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(15);
        while b.link.is_live() {
            assert!(Instant::now() < deadline, "the signed-out link lived on");
            std::thread::sleep(Duration::from_millis(50));
        }
        // The connection A had is ended by the relay's telling…
        let deadline = Instant::now() + Duration::from_secs(15);
        while a_to_b.ping().is_ok() {
            assert!(
                Instant::now() < deadline,
                "the connection outlived the sign-out"
            );
            std::thread::sleep(Duration::from_millis(50));
        }
        // …and a new call finds no seat to reach.
        let why = PeerEndpoint::new(Arc::clone(&a.link), Arc::clone(&a.direct), b_id())
            .ping()
            .expect_err("nothing to reach");
        assert!(why.starts_with(super::super::engine::LINK), "{why}");
        assert!(why.contains("not connected to the relay"), "{why}");
    }

    /// The other side's offered list as this side dials it (ADR-027):
    /// only what this machine would offer of its own — loopback,
    /// link-local and unspecified are never diallable from another
    /// computer — and never more than the protocol's eight.
    #[test]
    fn an_offered_list_is_trimmed_to_the_diallable_eight() {
        let at = |text: &str| text.parse::<SocketAddr>().expect("an address");
        let offered = vec![
            at("192.168.1.5:7001"),
            at("127.0.0.1:7002"),
            at("169.254.1.9:7003"),
            at("0.0.0.0:7004"),
            at("10.0.0.7:7005"),
            at("[fe80::1]:7006"),
            at("[2600:1:2:3::4]:7007"),
            at("[fd00::5]:7008"),
            at("8.8.8.8:7009"),
            at("192.168.1.6:7010"),
        ];
        assert_eq!(
            diallable(&offered),
            vec![
                at("192.168.1.5:7001"),
                at("10.0.0.7:7005"),
                at("[2600:1:2:3::4]:7007"),
                at("[fd00::5]:7008"),
                at("8.8.8.8:7009"),
                at("192.168.1.6:7010"),
            ]
        );
        // However many diallable ones are offered, eight at most — the
        // ADR's own mutation check: nine candidates, eight dials.
        let nine: Vec<SocketAddr> = (0..9).map(|n| at(&format!("192.168.1.{n}:7"))).collect();
        assert_eq!(diallable(&nine).len(), DIRECT_ADDR_CAP);
    }

    /// Nine candidates offered (ADR-027's own mutation check, end to
    /// end): only the protocol's eight are dialled. The listener that
    /// counts is a third computer of the account whose switch answers
    /// no — every dial reaches its door and is refused there, fast, so
    /// all eight are counted in one round.
    #[test]
    fn nine_offered_candidates_are_trimmed_to_the_protocol_s_eight_dials() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let tally = Arc::new(AtomicUsize::new(0));
        let listener = Direct::start(DirectOptions {
            keys: keys.clone(),
            identity: Identity::from_seed(&[91; 32]),
            ticket: {
                let (signing, identity) = (Arc::clone(&signing), Identity::from_seed(&[91; 32]));
                Arc::new(move || {
                    Ok((
                        "the origin is the relay's business".to_owned(),
                        ticket(&signing, identity.public_key, [5u8; 16]),
                    ))
                })
            },
            resolve: Arc::new(|_: &str| None),
            handler: Arc::new(|_| FileService::new(Arc::new(|_, _| {}))),
            accepts: Arc::new({
                let tally = Arc::clone(&tally);
                move |_| {
                    tally.fetch_add(1, Ordering::SeqCst);
                    false
                }
            }),
            remote_active: Arc::new(|_| {}),
            session_ended: Arc::new(|_, _| {}),
            signed_in: Arc::new(|| true),
        })
        .expect("the tallying listener");
        // Its own candidate — this machine's IPv4, its port — offered
        // nine times over; without an IPv4 candidate on this machine
        // there is nothing here to dial.
        let Some(at) = listener.addresses().into_iter().find(|at| at.is_ipv4()) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let Some((_relay, _signing, a, b)) =
            two_apps_planned(Patience::default(), Candidates::List(Arc::new(vec![at; 9])))
        else {
            return;
        };
        let (a_id, theirs) = (Identity::from_seed(&[21; 32]).install_id(), b_id());
        let from = if dials(a_id, theirs) { &a } else { &b };
        let to_id = if dials(a_id, theirs) { theirs } else { a_id };
        let endpoint = PeerEndpoint::new(Arc::clone(&from.link), Arc::clone(&from.direct), to_id);
        endpoint.ping().expect("the relay serves the round");
        // The round dials at once: nine were offered, and eight were
        // dialled — each refused at the tallying door.
        let deadline = Instant::now() + Duration::from_secs(15);
        while tally.load(Ordering::SeqCst) < 8 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            tally.load(Ordering::SeqCst),
            8,
            "nine candidates were offered; the protocol's eight were dialled"
        );
        assert!(
            from.direct.rpc_of(to_id).is_none(),
            "nothing came of them (the listener switches its files off)"
        );
    }

    /// The negotiator's other arm (ADR-027): the higher installation id
    /// does not dial even when the answer carries real candidates — its
    /// thread ends, and only the lower side's dial would arrive (nothing
    /// else calls here, so no direct connection appears at all).
    #[test]
    fn the_higher_installation_id_does_not_dial_even_with_the_candidates_in_hand() {
        let Some((_relay, _signing, a, b)) =
            two_apps_planned(Patience::default(), Candidates::Real)
        else {
            return;
        };
        let (a_id, theirs) = (Identity::from_seed(&[21; 32]).install_id(), b_id());
        // The endpoint of the HIGHER id to the lower one: its negotiator
        // is the one that must not dial.
        let (higher, lower, lower_id, higher_id) = if dials(a_id, theirs) {
            (&b, &a, a_id, theirs)
        } else {
            (&a, &b, theirs, a_id)
        };
        let endpoint = PeerEndpoint::new(
            Arc::clone(&higher.link),
            Arc::clone(&higher.direct),
            lower_id,
        );
        endpoint.ping().expect("the relay serves");
        // The round happens at once: the answer carries the lower side's
        // real candidates, and the higher side dials none of them.
        std::thread::sleep(Duration::from_secs(2));
        assert!(
            higher.direct.rpc_of(lower_id).is_none(),
            "the higher id dialled nothing"
        );
        assert!(
            lower.direct.rpc_of(higher_id).is_none(),
            "nothing dialled the other way either"
        );
        assert_eq!(endpoint.via(), Some("relay"));
    }

    /// Signed out, the direct path is cut like the relay's (ADR-027's
    /// wiring): the account session stands in front of every call a live
    /// direct connection carries — the next call refuses at once — and
    /// the door is shut to new dials, no ticket of the account being
    /// had to check a caller against.
    #[test]
    fn a_signed_out_computer_refuses_the_calls_of_its_live_direct_connection() {
        let Some((_relay, signing, a, b)) = two_apps_planned(Patience::default(), Candidates::Real)
        else {
            return;
        };
        let Some(at) = loopback_of(&b.direct) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let theirs = ticket(
            &signing,
            Identity::from_seed(&[22; 32]).public_key,
            [5u8; 16],
        );
        let direct = a
            .direct
            .connect(&theirs, &[at])
            .expect("the direct connection");
        direct
            .call("ping", json!({}))
            .expect("a call while it is signed in");
        // Signed out: the next call over the same live connection
        // refuses at once.
        b.signed.store(false, Ordering::SeqCst);
        let why = direct
            .call("stat", json!({ "path": format!("C:{SEP}") }))
            .expect_err("the account session is gone");
        assert!(why.contains("switched off"), "{why}");
        // And the door takes no new dial.
        let why = match a.direct.connect(&theirs, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("a signed-out computer takes no new direct call"),
        };
        assert!(why.contains("No direct connection"), "{why}");
    }
}
