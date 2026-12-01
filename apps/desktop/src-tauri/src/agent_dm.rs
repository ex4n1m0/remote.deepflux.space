//! A direct message to a machine is a talk with that machine's agent
//! (ADR-019, step 3).
//!
//! The chat node ([`crate::human_chat`]) carries it as an OnlyHumans direct
//! message between the two machines' chat nodes: a two-party room with a key
//! of its own, the invite sealed under the room's key for its recipient, the
//! frames end to end, delivered directly or through the hub's mailbox when
//! the other node is away. This module is the bridge between that, the
//! assistant ([`crate::agent`]) and the machine's conversation
//! ([`crate::chat`]). The agent layer itself never touches a direct message
//! except to answer an ask it was given, and never touches the room: the
//! structural test in `tests/agent_room_isolation.rs` keeps both.
//!
//! - **Who may talk to a machine's agent:** a chat identity that the account
//!   server names as ONE machine of this machine's room AND that proves it is
//!   that machine's ([`owns`]): the machine's heartbeat carries the identity
//!   together with the identity's own signature over its installation id
//!   (tracker migration 0015), so a machine of the room cannot claim
//!   another's identity and silence it. The server is believed about who is
//!   in the room — it already decides that for screen control — never about
//!   who owns an identity. Nobody's, two machines', unproven, a list that is
//!   not this room's, an empty or dropped list: nobody is answered.
//! - **What travels** is one line of JSON ([`Wire`]). Only an exact `ask`
//!   wakes the assistant of the receiving machine — as an ask from this room
//!   ([`crate::agent::AssistantInput::RoomAsk`]: it acts on its own machine
//!   only, and opens no session to a third machine); one that is old, or
//!   from the future, is refused (a mailbox can keep a message for days);
//!   one that was taken before is not taken again. A `reply` and a
//!   `not-taken` are kept and shown — for an ask this machine made to the
//!   machine that answers, and once — and wake nothing. Anything else is
//!   dropped.
//! - **No opt-in:** room membership is the trust (ADR-019 decision 4). The
//!   machine-wide emergency stop of the assistant applies, and a machine may
//!   ask at most [`ASKS_PER_PEER`] times in ten minutes; a busier one is
//!   answered `not-taken`.
//! - **The conversation** is the machine's existing one, keyed by its device
//!   code — a machine that shares no code has no row in the window and is not
//!   talkable yet.

use std::collections::{HashMap, VecDeque};
use std::string::String;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::commands::AppServices;
use crate::human_chat::Ctrl;

type AskList = std::sync::Mutex<VecDeque<(String, String)>>;

/// The mark of what this module sends.
const KIND: &str = "DeepMulti-agent-v1";
/// An ask over a direct message carries this prefix in its call id — how
/// [`crate::agent::send_agent_reply`] knows to answer the same way.
const CALL_PREFIX: &str = "agentdm-";
/// One direct message carries at most this much text (the node opens at most
/// 64 KiB of a frame).
const MAX_TEXT: usize = 8 * 1024;
/// Asks remembered in each direction, so a re-sent ask does not run twice and
/// an answer is kept for the ask that made it.
const REMEMBERED: usize = 512;
/// An ask older than this does not run: a message can wait in the mailbox
/// for days, and a request from Tuesday is not one for Friday.
const ASK_MAX_AGE_MS: u64 = 10 * 60_000;
/// …nor one from further ahead than this (clocks differ).
const ASK_MAX_AHEAD_MS: u64 = 5 * 60_000;
/// A machine may ask this often; a busier one is answered `not-taken`.
const ASKS_PER_PEER: usize = 12;
const ASK_WINDOW_MS: u64 = 10 * 60_000;
/// What a chat identity signs to show which machine it belongs to (tracker
/// migration 0015): this, then the installation id.
const OWNERSHIP: &[u8] = b"DeepMulti-chat-own-v1|";

const ASK: &str = "ask";
const REPLY: &str = "reply";
const NOT_TAKEN: &str = "not-taken";

/// What a direct message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Ask,
    Reply,
    NotTaken,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ask => ASK,
            Self::Reply => REPLY,
            Self::NotTaken => NOT_TAKEN,
        }
    }

    fn from(word: &str) -> Option<Self> {
        match word {
            ASK => Some(Self::Ask),
            REPLY => Some(Self::Reply),
            NOT_TAKEN => Some(Self::NotTaken),
            _ => None,
        }
    }
}

/// One direct message, as it travels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wire {
    pub(crate) role: Role,
    pub(crate) call: String,
    pub(crate) text: String,
    /// When it was sent (Unix ms): an old ask does not run.
    pub(crate) ts_ms: u64,
}

#[derive(Serialize, Deserialize)]
struct OnTheWire {
    kind: String,
    role: String,
    call: String,
    text: String,
    ts_ms: u64,
}

/// A direct message as one line of JSON.
pub(crate) fn pack(message: &Wire) -> String {
    let on_the_wire = OnTheWire {
        kind: KIND.to_owned(),
        role: message.role.as_str().to_owned(),
        call: message.call.clone(),
        text: message.text.clone(),
        ts_ms: message.ts_ms,
    };
    serde_json::to_string(&on_the_wire).expect("a direct message serializes")
}

/// A call id as this module writes them, or as a far side may echo one back.
fn is_call(call: &str) -> bool {
    !call.is_empty()
        && call.len() <= 64
        && call
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// What arrived — or None when it is not one of ours. ONLY an exact `ask`
/// from a far side may wake anything: a `reply` or `not-taken` is kept and
/// shown, and anything else (not JSON, another kind, another role, no call
/// id) is dropped, never read as an instruction.
pub(crate) fn unpack(body: &str) -> Option<Wire> {
    let w = serde_json::from_str::<OnTheWire>(body).ok()?;
    if w.kind != KIND || !is_call(&w.call) {
        return None;
    }
    Some(Wire {
        role: Role::from(&w.role)?,
        call: w.call,
        text: w.text,
        ts_ms: w.ts_ms,
    })
}

/// Whether an ask sent at `ts_ms` is still one for now.
pub(crate) fn fresh(ts_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(ts_ms) <= ASK_MAX_AGE_MS
        && ts_ms.saturating_sub(now_ms) <= ASK_MAX_AHEAD_MS
}

/// No more than [`MAX_TEXT`] bytes of text, on a character boundary.
pub(crate) fn clipped(text: &str) -> &str {
    if text.len() <= MAX_TEXT {
        return text;
    }
    let mut end = MAX_TEXT;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

struct State {
    /// The asks this machine MADE, oldest first: (call id, the chat identity
    /// they were made to). An answer from THAT identity is kept, once.
    made: AskList,
    /// The asks this machine TOOK, oldest first: (call id, the chat identity
    /// the answer goes to). Kept apart from the made ones, and from the
    /// refused ones: a flood of anything must not push a live ask's answer
    /// out (found by review, twice).
    taken: AskList,
    /// The asks this machine REFUSED for asking too often: their `not-taken`
    /// goes to the chat identity that asked.
    refused: AskList,
    /// The call ids of asks already taken (re-sent ones do not run twice).
    seen: std::sync::Mutex<VecDeque<String>>,
    /// When each machine last asked (device code → times), for the rate.
    asked: std::sync::Mutex<HashMap<String, VecDeque<u64>>>,
    counter: AtomicU64,
    /// Whether this machine's chat node is up: its identity is said in each
    /// heartbeat only while it is.
    node_up: AtomicBool,
    /// One arrived direct message at a time: an answer is checked against
    /// the conversation's lines and then recorded there — together, never
    /// two of the same call at once.
    receiving: std::sync::Mutex<()>,
}

static STATE: std::sync::LazyLock<State> = std::sync::LazyLock::new(|| State {
    made: std::sync::Mutex::new(VecDeque::new()),
    taken: std::sync::Mutex::new(VecDeque::new()),
    refused: std::sync::Mutex::new(VecDeque::new()),
    seen: std::sync::Mutex::new(VecDeque::new()),
    asked: std::sync::Mutex::new(HashMap::new()),
    counter: AtomicU64::new(0),
    node_up: AtomicBool::new(false),
    receiving: std::sync::Mutex::new(()),
});

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn new_call() -> String {
    format!(
        "{CALL_PREFIX}{}-{}",
        now_ms(),
        STATE.counter.fetch_add(1, Ordering::Relaxed)
    )
}

/// Whether a call id names an ask that came over a direct message.
pub(crate) fn is_dm_call(call: &str) -> bool {
    call.starts_with(CALL_PREFIX)
}

/// Remember a call, and say whether it is new. A bounded memory: the oldest
/// go first.
fn first_time(call: &str) -> bool {
    let mut seen = STATE.seen.lock().unwrap_or_else(|p| p.into_inner());
    if seen.iter().any(|c| c == call) {
        return false;
    }
    seen.push_back(call.to_owned());
    while seen.len() > REMEMBERED {
        seen.pop_front();
    }
    true
}

fn push_bounded(list: &AskList, call: &str, peer: &str) {
    let mut list = list.lock().unwrap_or_else(|p| p.into_inner());
    list.push_back((call.to_owned(), peer.to_owned()));
    while list.len() > REMEMBERED {
        list.pop_front();
    }
}

/// Take the entry of `call` out of `list`, if it is there (and forget it).
fn take_from(list: &AskList, call: &str) -> Option<String> {
    let mut list = list.lock().unwrap_or_else(|p| p.into_inner());
    let at = list.iter().position(|(made, _)| made == call)?;
    Some(list.remove(at)?.1)
}

/// An ask this machine made, so its answer is kept.
fn remember_made(call: &str, peer: &str) {
    push_bounded(&STATE.made, call, peer);
}

/// The ask `call` names when it was made to `peer` — and forget it, so that a
/// second answer to the same ask is nobody's. An answer from ANOTHER identity
/// to that call takes nothing: it is not the machine that was asked.
fn take_made(call: &str, peer: &str) -> bool {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    let Some(at) = list.iter().position(|(made, _)| made == call) else {
        return false;
    };
    if list[at].1 != peer {
        return false;
    }
    list.remove(at);
    true
}

/// Forget the ask `call` this machine made, whoever it was made to: it is
/// closed here, and no answer to it is kept any more.
fn forget_made(call: &str) {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(at) = list.iter().position(|(made, _)| made == call) {
        list.remove(at);
    }
}

/// Count one ask of `code`, and say whether that machine may ask. A bounded
/// memory: a machine that stopped asking is forgotten.
fn within_rate(code: &str, now: u64) -> bool {
    let mut asked = STATE.asked.lock().unwrap_or_else(|p| p.into_inner());
    asked.retain(|_, times| {
        times
            .back()
            .is_some_and(|at| now.saturating_sub(*at) <= ASK_WINDOW_MS)
    });
    let times = asked.entry(code.to_owned()).or_default();
    while times
        .front()
        .is_some_and(|at| now.saturating_sub(*at) > ASK_WINDOW_MS)
    {
        times.pop_front();
    }
    if times.len() >= ASKS_PER_PEER {
        return false;
    }
    times.push_back(now);
    true
}

/// What this machine does with an ask that arrived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    /// Take it.
    Take,
    /// It was taken before (it was re-sent).
    Again,
    /// The machine asks too often: it is answered `not-taken`.
    TooBusy,
}

/// The rule for an arrived ask, in its order. A taken ask and a refused one
/// are each remembered — so that the answer, or the refusal, can be sent —
/// in lists of their own.
fn admit(code: &str, call: &str, peer: &str, now: u64) -> Admission {
    if !first_time(call) {
        return Admission::Again;
    }
    if !within_rate(code, now) {
        push_bounded(&STATE.refused, call, peer);
        return Admission::TooBusy;
    }
    push_bounded(&STATE.taken, call, peer);
    Admission::Take
}

/// The proof a chat identity signs for a machine: its Ed25519 signature over
/// [`OWNERSHIP`] and the installation id, base64 (standard, padded — the
/// alphabet the account server's heartbeat schema takes). `None` when the
/// node cannot sign.
pub(crate) fn ownership_proof_of(
    identity: &onlyhumans_core::identity::Identity,
    installation: &str,
) -> Option<String> {
    let mut message = OWNERSHIP.to_vec();
    message.extend_from_slice(installation.as_bytes());
    let signature = identity.sign(&message).ok()?;
    Some(BASE64.encode(signature))
}

/// Does the chat identity `peer` belong to the machine `installation`? Only
/// if `proof` is that identity's own signature over the installation id —
/// by the key the peer id names (copied OnlyHumans core, pin deviation #11).
pub(crate) fn owns(peer: &str, installation: &str, proof: &str) -> bool {
    BASE64
        .decode(proof)
        .ok()
        .filter(|sig| sig.len() == 64)
        .is_some_and(|sig| {
            let mut message = OWNERSHIP.to_vec();
            message.extend_from_slice(installation.as_bytes());
            onlyhumans_core::identity::Identity::proves(peer, &message, &sig)
        })
}

/// The node's gate (pin deviation #11): may this chat identity talk to this
/// machine in a direct message?
pub(crate) fn gate(app: AppHandle, room_id: String) -> onlyhumans_core::rooms::DmGate {
    std::sync::Arc::new(move |peer: &str| allowed(&app, &room_id, peer))
}

/// [`gate`]'s rule, as a function.
pub(crate) fn allowed(app: &AppHandle, room_id: &str, peer: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .talkable_in(room_id, peer)
        .is_some()
}

/// The chat node is up: its identity — with its proof — is said from the
/// next heartbeat on, and in every heartbeat after, until the node is gone.
/// The node counts as up only once its identity is stored.
pub(crate) fn announce(app: &AppHandle, peer: &str) {
    // First, before any lock: this reads the node's key file and the
    // credential store, and the settings lock is everyone's (the heartbeat,
    // the window's commands) — it is never held across that I/O.
    let proof = ownership_proof(app);
    let stored = {
        let services = app.state::<AppServices>();
        let mut store = services.store.lock().expect("store");
        let current = store.settings().clone();
        if current.chat_peer_id.as_deref() == Some(peer) && current.chat_peer_proof.is_some() {
            true
        } else if let Some(proof) = proof {
            let next = crate::store::AppSettings {
                chat_peer_id: Some(peer.to_owned()),
                chat_peer_proof: Some(proof),
                ..current
            };
            match store.update_settings(next) {
                Ok(()) => {
                    eprintln!(
                        "[agent-dm] this machine's chat identity is said from the next heartbeat on"
                    );
                    true
                }
                Err(reason) => {
                    eprintln!("[agent-dm] the chat identity could not be saved: {reason}");
                    false
                }
            }
        } else {
            eprintln!(
                "[agent-dm] this machine's chat identity could not be proven — not published"
            );
            false
        }
    };
    STATE.node_up.store(stored, Ordering::SeqCst);
    if stored {
        crate::swarm::wake_heartbeat(app);
    }
}

/// The chat node is gone (the room was left or changed, the chat could not
/// start): the next heartbeat does not say the identity, which clears it on
/// the account server.
pub(crate) fn node_gone(app: &AppHandle) {
    STATE.node_up.store(false, Ordering::SeqCst);
    let had = {
        let services = app.state::<AppServices>();
        let mut store = services.store.lock().expect("store");
        let current = store.settings().clone();
        if current.chat_peer_id.is_none() {
            false
        } else {
            let next = crate::store::AppSettings {
                chat_peer_id: None,
                chat_peer_proof: None,
                ..current
            };
            let _ = store.update_settings(next);
            true
        }
    };
    if had {
        crate::swarm::wake_heartbeat(app);
    }
}

/// Whether this machine's chat node is up.
pub(crate) fn node_is_up() -> bool {
    STATE.node_up.load(Ordering::SeqCst)
}

/// The chat identity's proof for THIS machine's installation id, made with
/// the node's own key (loaded, never created: the node is up).
fn ownership_proof(app: &AppHandle) -> Option<String> {
    let dir = app.path().app_data_dir().ok()?.join("human-chat");
    let identity = onlyhumans_core::identity::Identity::load(&dir).ok()?;
    let installation = crate::swarm::installation_id_now()?;
    ownership_proof_of(&identity, &installation)
}

/// Whether `code` names a machine of this machine's room (the account
/// server's room-scoped list).
pub(crate) fn is_room_machine(app: &AppHandle, code: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .installation_of_device(code)
        .is_some()
}

/// An ask this machine's person made to another machine's agent, ready to
/// go out: [`prepare_ask`] made it, the caller keeps its call id on the
/// conversation's line ([`crate::chat::record_outgoing_ask`]) BEFORE
/// [`send_ask`] sends it — so no answer can outrun that line.
pub(crate) struct PreparedAsk {
    code: String,
    peer: String,
    body: String,
    /// What goes out, as the caller shows it.
    text: String,
    call: String,
}

impl PreparedAsk {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn call(&self) -> &str {
        &self.call
    }
}

/// Why an ask from this machine goes nowhere while its sharing is off: the
/// machines of the room take an ask only from a machine that shares a code,
/// and this machine's heartbeat shares its code only while its sharing is
/// on. Said at once (found live on 2026-12-01: the first cut sent the ask,
/// and the other side dropped it in silence for ever).
pub(crate) const SHARING_OFF: &str = "this machine's sharing is off: the machines of the room \
 take an ask only from a machine that shares a code — turn this machine's sharing on first";

/// A human on this machine writes to another machine's agent. `code` is that
/// machine's device code; its conversation is the machine's existing one.
pub(crate) fn prepare_ask(app: &AppHandle, code: &str, text: &str) -> Result<PreparedAsk, String> {
    let services = app.state::<AppServices>();
    if !is_room_machine(app, code) {
        return Err(format!("{code} is not a machine of this room"));
    }
    if !services
        .store
        .lock()
        .expect("store")
        .settings()
        .host_sharing
    {
        return Err(SHARING_OFF.to_owned());
    }
    if !chat_is_up(&services.human_chat.current().status) {
        return Err("this machine's room chat is not up yet — try again in a minute".to_owned());
    }
    let Some(peer) = services.account_directory.chat_peer_of_device(code) else {
        return Err(
            "that machine has not joined this room's chat yet — try again in a minute".to_owned(),
        );
    };
    let call = new_call();
    remember_made(&call, &peer);
    let text = clipped(text);
    let body = pack(&Wire {
        role: Role::Ask,
        call: call.clone(),
        text: text.to_owned(),
        ts_ms: now_ms(),
    });
    Ok(PreparedAsk {
        code: code.to_owned(),
        peer,
        body,
        text: text.to_owned(),
        call,
    })
}

/// [`prepare_ask`]'s ask goes out: the invite to that machine's chat
/// identity first, every time (it is idempotent — a machine that restarted
/// then holds the key before the frame arrives).
pub(crate) fn send_ask(app: &AppHandle, ask: PreparedAsk) -> Result<(), String> {
    app.state::<AppServices>()
        .human_chat
        .send(Ctrl::AgentDm {
            peer: ask.peer,
            body: ask.body,
            ask: Some((ask.code, ask.call)),
        })
        .map_err(|reason| format!("the room's chat did not take it: {reason}"))
}

/// Why an ask of this machine never went out — said in its conversation.
/// The conversation with that machine's chat did not open in time.
pub(crate) const NOT_SENT_NO_CONVERSATION: &str = "the conversation with that machine's agent did \
 not open in ten minutes — is that machine online, and in this room?";
/// This machine's room chat is not running.
pub(crate) const NOT_SENT_NO_CHAT: &str = "this machine's room chat is not running — join the room \
 again";
/// This machine's room chat was restarted while the conversation was opening.
pub(crate) const NOT_SENT_CHAT_RESTARTED: &str = "this machine's room chat restarted before the \
 conversation opened — send it again";

/// An ask this machine made never went out, for `reason` (one of the
/// `NOT_SENT_*` lines): it is closed in the conversation of the machine it
/// was for — nobody waits for ever for what did not go out — and no answer
/// to it is kept any more.
pub(crate) fn not_sent(app: &AppHandle, code: &str, call: &str, reason: &str) {
    forget_made(call);
    crate::chat::record_line(
        app,
        code,
        "agent",
        &format!("was not sent: {reason}"),
        Some(call.to_owned()),
    );
}

fn chat_is_up(status: &str) -> bool {
    status == "hosting" || status == "connected"
}

/// A direct message arrived from the chat identity `peer` (the node already
/// made sure it is this pair's conversation and names that party).
pub(crate) fn received(app: AppHandle, peer: String, body: String) {
    let _one_at_a_time = STATE.receiving.lock().unwrap_or_else(|p| p.into_inner());
    let Some(message) = unpack(&body) else {
        eprintln!("[agent-dm] a direct message that is not one of ours — ignored");
        return;
    };
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(room) = directory.room() else {
        eprintln!("[agent-dm] a direct message with no list of this room — ignored");
        return;
    };
    let Some(machine) = directory.talkable_in(&room, &peer) else {
        eprintln!(
            "[agent-dm] a direct message from an identity that is not one proven machine of this room — ignored"
        );
        return;
    };
    let Some(code) = machine.signaling_device_id.clone() else {
        return; // not talkable (the list's rule already says so)
    };
    match message.role {
        Role::Reply | Role::NotTaken => {
            // An answer is kept for the ask THIS machine made to the machine
            // that answers, and once. An answer to an ask nobody made here is
            // nobody's — unless the ask was made before this machine's own
            // chat restarted (the conversation's line remembers it).
            if !take_made(&message.call, &peer)
                && !crate::chat::ask_was_made(&app, &code, &message.call)
            {
                eprintln!("[agent-dm] an answer to no ask of this machine — ignored");
                return;
            }
            let text = if message.role == Role::Reply {
                message.text
            } else {
                crate::agent::NOT_TAKEN_REPLY.to_owned()
            };
            crate::chat::record_line(&app, &code, "agent", clipped(&text), Some(message.call));
        }
        Role::Ask => {
            let now = now_ms();
            if !fresh(message.ts_ms, now) {
                eprintln!(
                    "[agent-dm] an ask from {code} that is too old, or from the future — ignored"
                );
                return;
            }
            // The same ask again (it was re-sent), a machine that asks too
            // often, or one to take.
            let admission = admit(&code, &message.call, &peer, now);
            if admission == Admission::Again {
                return;
            }
            if admission == Admission::TooBusy {
                crate::agent::send_not_taken_reply(&app, &code, Some(&message.call));
                return;
            }
            crate::chat::record_line(
                &app,
                &code,
                "user",
                clipped(&message.text),
                Some(message.call.clone()),
            );
            let taken = services.assistant.deliver_room_ask(
                &code,
                clipped(&message.text),
                Some(&message.call),
            );
            if !taken {
                crate::agent::send_not_taken_reply(&app, &code, Some(&message.call));
            }
        }
    }
}

/// The answer to an ask that came over a direct message — the reply leg of
/// [`crate::agent::send_agent_reply`]. False: the call was not one this
/// machine took or refused, was answered already, or the chat is not up; the
/// caller then does NOT answer another way.
pub(crate) fn send_reply(app: &AppHandle, call: &str, text: &str) -> bool {
    let peer = take_from(&STATE.taken, call).or_else(|| take_from(&STATE.refused, call));
    let Some(peer) = peer else {
        return false;
    };
    let services = app.state::<AppServices>();
    if !chat_is_up(&services.human_chat.current().status) {
        eprintln!("[agent-dm] the answer could not be sent: this machine's chat is not up");
        return false;
    }
    let body = pack(&Wire {
        role: Role::Reply,
        call: call.to_owned(),
        text: clipped(text).to_owned(),
        ts_ms: now_ms(),
    });
    match services.human_chat.send(Ctrl::AgentDm {
        peer,
        body,
        ask: None,
    }) {
        Ok(()) => true,
        Err(reason) => {
            eprintln!("[agent-dm] the answer could not be sent: {reason}");
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every test here touches the one process-wide [`STATE`]: one at a
    /// time, or a test's fillers evict another's ids (found by review).
    static ONE_AT_A_TIME: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn message(role: Role, call: &str, text: &str) -> Wire {
        Wire {
            role,
            call: call.to_owned(),
            text: text.to_owned(),
            ts_ms: 1_760_000_000_000,
        }
    }

    fn tag(name: &str) -> String {
        format!("{CALL_PREFIX}test-{name}-{}", std::process::id())
    }

    /// A direct message is one line of JSON and comes back as it went.
    #[test]
    fn a_direct_message_travels_as_it_was_packed() {
        for role in [Role::Ask, Role::Reply, Role::NotTaken] {
            let packed = pack(&message(role, "agentdm-1-0", "run this"));
            assert!(packed.starts_with("{\"kind\":\"DeepMulti-agent-v1\""));
            assert_eq!(
                unpack(&packed),
                Some(message(role, "agentdm-1-0", "run this"))
            );
        }
    }

    /// ONLY an exact ask is an ask. A reply and a not-taken are known, and
    /// anything that is not ours is nothing — never an instruction.
    #[test]
    fn only_what_is_exactly_ours_is_read() {
        let ask = pack(&message(Role::Ask, "agentdm-5-1", "open Notepad"));
        assert_eq!(unpack(&ask).map(|w| w.role), Some(Role::Ask));
        assert_eq!(
            unpack(&pack(&message(Role::Reply, "agentdm-5-1", "x"))).map(|w| w.role),
            Some(Role::Reply)
        );
        assert_eq!(
            unpack(&pack(&message(Role::NotTaken, "agentdm-5-1", "x"))).map(|w| w.role),
            Some(Role::NotTaken)
        );
        for body in [
            "",
            "open Notepad",
            "{\"kind\":\"DeepHumans-agent-v1\",\"role\":\"ask\",\"call\":\"agentdm-9\",\"text\":\"x\",\"ts_ms\":1}",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"orders\",\"call\":\"agentdm-9\",\"text\":\"x\",\"ts_ms\":1}",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"ask\",\"call\":\"\",\"text\":\"x\",\"ts_ms\":1}",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"ask\",\"call\":\"has space\",\"text\":\"x\",\"ts_ms\":1}",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"reply\",\"text\":\"no call\",\"ts_ms\":1}",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"ask\",\"call\":\"agentdm-9\",\"text\":\"no time\"}",
        ] {
            assert_eq!(unpack(body), None, "{body}");
        }
    }

    /// An ask is one for ten minutes; one older, or from further ahead than
    /// five minutes, is not.
    #[test]
    fn an_ask_grows_old() {
        let now = 1_760_000_000_000;
        assert!(fresh(now, now));
        assert!(fresh(now - ASK_MAX_AGE_MS, now));
        assert!(!fresh(now - ASK_MAX_AGE_MS - 1, now));
        assert!(fresh(now + ASK_MAX_AHEAD_MS, now));
        assert!(!fresh(now + ASK_MAX_AHEAD_MS + 1, now));
        assert!(!fresh(0, now), "from the epoch");
    }

    /// A call id of a direct message is known by its prefix; a fleet call's
    /// is not mistaken for one.
    #[test]
    fn a_direct_message_call_is_known_by_its_prefix() {
        assert!(is_dm_call("agentdm-1730000000000-7"));
        assert!(!is_dm_call("fleet-42"));
        assert!(!is_dm_call(""));
    }

    /// Text is clipped on a character boundary, never inside one.
    #[test]
    fn long_text_is_clipped_on_a_character_boundary() {
        let short = "short";
        assert_eq!(clipped(short), short);
        let long: String = "é".repeat(MAX_TEXT); // two bytes each
        let got = clipped(&long);
        assert!(got.len() <= MAX_TEXT);
        assert!(got.len() >= MAX_TEXT - 1);
        assert!(got.chars().all(|c| c == 'é'));
    }

    /// An ask taken once is not taken again; the memory is bounded.
    #[test]
    fn an_ask_is_taken_once() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let call = tag("seen");
        assert!(first_time(&call));
        assert!(!first_time(&call));
        for n in 0..=REMEMBERED {
            assert!(first_time(&format!("{CALL_PREFIX}filler-{n}")));
        }
        assert!(first_time(&call));
    }

    /// An answer is kept for the ask this machine made TO THE MACHINE THAT
    /// ANSWERS, and only once; an answer from another identity to that call
    /// takes nothing from it; and none of it can use up an answer this
    /// machine still owes for an ask it took.
    #[test]
    fn an_answer_is_kept_for_its_own_ask_once() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let made = tag("made");
        assert!(!take_made(&made, "12D3KooWpal"), "no ask was made here");
        remember_made(&made, "12D3KooWpal");
        // Another machine's answer to that call is not the asked machine's.
        assert!(
            !take_made(&made, "12D3KooWother"),
            "another identity answering takes nothing"
        );
        assert!(take_made(&made, "12D3KooWpal"));
        assert!(
            !take_made(&made, "12D3KooWpal"),
            "a second answer to it is nobody's"
        );
        // The oldest ask is forgotten first.
        let first = tag("old");
        remember_made(&first, "a");
        for n in 0..REMEMBERED {
            remember_made(&format!("{CALL_PREFIX}test-fill-{n}"), "b");
        }
        assert!(!take_made(&first, "a"), "forgotten with the oldest");
        // An ask this machine took is answered once; an "answer" arriving for
        // that call, as if this machine had asked it, takes nothing from it.
        let taken = tag("taken");
        assert_eq!(
            admit("0000000000000001", &taken, "12D3KooWpal", 1),
            Admission::Take
        );
        assert!(
            !take_made(&taken, "12D3KooWpal"),
            "not an ask this machine made"
        );
        assert_eq!(
            take_from(&STATE.taken, &taken).as_deref(),
            Some("12D3KooWpal"),
            "the answer this machine owes is still owed"
        );
        assert_eq!(take_from(&STATE.taken, &taken), None, "answered once");
    }

    /// A machine may ask so often and no more — a busier one is still
    /// ANSWERED (its refusal can be sent), and a flood of refused asks
    /// cannot push a live ask's answer out (both found by review).
    #[test]
    fn a_machine_may_ask_so_often_and_a_flood_of_refusals_harms_nobody() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let code = format!("test-rate-{}", std::process::id());
        let now = 1_760_000_000_000;
        for n in 0..ASKS_PER_PEER {
            let call = tag(&format!("rate{n}"));
            assert_eq!(
                admit(&code, &call, "12D3KooWpal", now),
                Admission::Take,
                "{n}"
            );
            // The same ask again is not taken twice, whatever the rate.
            assert_eq!(admit(&code, &call, "12D3KooWpal", now), Admission::Again);
        }
        // A live ask of ANOTHER machine, taken before the flood.
        let live = tag("live");
        assert_eq!(
            admit("0000000000000002", &live, "12D3KooWlive", now),
            Admission::Take
        );
        // The flood: far more refused asks than any list holds.
        let mut refused_calls = Vec::new();
        for n in 0..=REMEMBERED + 40 {
            let call = tag(&format!("flood{n}"));
            assert_eq!(
                admit(&code, &call, "12D3KooWpal", now),
                Admission::TooBusy,
                "the machine asks too often ({n})"
            );
            refused_calls.push(call);
        }
        // The newest refusal's answer can be sent — the oldest refusals went
        // with the list's bound, as they may: each refusal is sent as it is
        // made, or rate-limited for good.
        assert_eq!(
            take_from(&STATE.refused, refused_calls.last().unwrap()).as_deref(),
            Some("12D3KooWpal")
        );
        assert_eq!(take_from(&STATE.refused, &refused_calls[0]), None);
        // …and the live ask's answer is still owed after the flood.
        assert_eq!(
            take_from(&STATE.taken, &live).as_deref(),
            Some("12D3KooWlive"),
            "a flood of refusals pushes no live ask out"
        );
        assert_eq!(
            admit(&code, &tag("rate-later"), "12D3KooWpal", now + 1_000),
            Admission::TooBusy
        );
        assert_eq!(
            admit(
                &code,
                &tag("rate-window"),
                "12D3KooWpal",
                now + ASK_WINDOW_MS + 1
            ),
            Admission::Take,
            "the window has passed"
        );
    }

    /// A chat identity is proven by the key its id names, over the machine's
    /// own installation id — by nothing else. And the proof as this module
    /// WRITES it is the proof the heartbeat and the machine list accept (one
    /// alphabet end to end — found by review: the first cut wrote one and
    /// checked another, and nobody was ever talkable).
    #[test]
    fn a_chat_identity_is_proven_by_its_own_key_end_to_end() {
        use onlyhumans_core::identity::Identity;
        let dir = std::env::temp_dir().join(format!("agent-dm-own-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let id = Identity::load_or_create(&dir).unwrap();
        let installation = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
        let proof = ownership_proof_of(&id, installation).unwrap();
        // The shape the account server's heartbeat schema takes.
        assert!(crate::swarm::is_chat_peer_proof(&proof), "{proof}");
        assert_eq!(proof.len(), 88);
        // And what the machines of the room check.
        assert!(owns(&id.id_string(), installation, &proof));
        assert!(
            !owns(&id.id_string(), "anotherInstallation", &proof),
            "another machine"
        );
        let stranger = Identity::load_or_create(
            &std::env::temp_dir().join(format!("agent-dm-other-{}", std::process::id())),
        )
        .unwrap();
        assert!(
            !owns(&stranger.id_string(), installation, &proof),
            "another identity claiming it"
        );
        assert!(!owns(&id.id_string(), installation, "not base64 !"));
        assert!(!owns("not a peer id", installation, &proof));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
