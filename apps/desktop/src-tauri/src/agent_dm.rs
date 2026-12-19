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
//! - **Sharing is about the screen only** (ADR-019 step 4, the owner's
//!   ruling of 2026-12-12): whether the machine that asks, or the one asked,
//!   shares its screen does not matter. A machine that shares none is
//!   addressed by its installation id ([`Address::key`]), and has no code.
//! - **Who sends:** a person at that machine, in the machine's box — or that
//!   machine's assistant, on its user's behalf (`fleet_run`, `chat_send`;
//!   [`ask`]). Only a turn that started at this machine may ask; one that was
//!   started from another machine may not (the tools are refused there).
//! - **What travels** is one line of JSON ([`Wire`]). Only an exact `ask`
//!   wakes the assistant of the receiving machine — as an ask from this room
//!   ([`crate::agent::AssistantInput::RoomAsk`]: it acts on its own machine
//!   only, and opens no session to a third machine); one that is old, or
//!   from the future, is refused (a mailbox can keep a message for days);
//!   one that was taken before is not taken again. And an ask is good only
//!   while its caller waits ([`Wire::good_ms`], a review finding of step 4):
//!   the fleet's for as long as the fleet collects, so a machine that comes
//!   back an hour later runs nothing nobody waits for. A `reply` and a
//!   `not-taken` are kept and shown — for an ask this machine made to the
//!   machine that answers, under the key it was made under, and once — and
//!   wake nothing. Anything else is dropped.
//! - **The switch:** a machine takes an ask while its
//!   `room_agent_instructions` setting is on ([`crate::agent::takes_remote_instructions`];
//!   on by default); off, the ask is answered at once with that reason and
//!   runs nothing. The machine-wide emergency stop of the assistant applies,
//!   and a machine may ask at most [`ASKS_PER_PEER`] times in ten minutes; a
//!   busier one is answered `not-taken`.
//! - **The conversation** is the machine's existing one, under its key.

use std::collections::{HashMap, VecDeque};
use std::string::String;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::agent::By;
use crate::agent::tools::TurnOrigin;
use crate::commands::AppServices;
use crate::human_chat::Ctrl;

type AskList = std::sync::Mutex<VecDeque<(String, String)>>;

/// An ask this machine MADE (ADR-019 step 4): to which chat identity, and
/// under which key — the machine may have changed the one it is known by
/// since (its sharing was turned off), and its answer belongs with the line
/// of the ask.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Made {
    call: String,
    peer: String,
    key: String,
}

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
/// How long the far side takes an ask for, when the ask does not say: as
/// long as an ask ever is. What a person's box sends.
pub(crate) const GOOD_FOR_ASK: Duration = Duration::from_millis(ASK_MAX_AGE_MS);
/// …nor one from further ahead than this (clocks differ).
const ASK_MAX_AHEAD_MS: u64 = 5 * 60_000;
/// How much older than it is good for an ask may look when it arrives
/// (clocks differ): a machine whose clock runs a little behind the others'
/// must not have every ask dropped as old. The ask then runs up to a minute
/// after its caller stopped waiting — a review note of step 4.
const ASK_CLOCK_GRACE_MS: u64 = 60_000;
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
    /// Who sent it. Absent on a build before step 4 — and then it reads as
    /// a person's, as it always was; a word this build does not know too.
    pub(crate) by: By,
    /// How long the far side takes an ASK for, from `ts_ms` — only as long as
    /// its caller waits for the answer ([`fresh`]). Absent: [`ASK_MAX_AGE_MS`]
    /// — what a build before step 4 sends, and always so for a reply.
    pub(crate) good_ms: Option<u64>,
}

#[derive(Serialize, Deserialize)]
struct OnTheWire {
    kind: String,
    role: String,
    call: String,
    text: String,
    ts_ms: u64,
    #[serde(default)]
    by: Option<String>,
    #[serde(default)]
    good_ms: Option<u64>,
}

/// A direct message as one line of JSON.
pub(crate) fn pack(message: &Wire) -> String {
    let on_the_wire = OnTheWire {
        kind: KIND.to_owned(),
        role: message.role.as_str().to_owned(),
        call: message.call.clone(),
        text: message.text.clone(),
        ts_ms: message.ts_ms,
        by: Some(message.by.as_str().to_owned()),
        good_ms: message.good_ms,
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
        by: w.by.as_deref().and_then(By::from).unwrap_or_default(),
        good_ms: w.good_ms,
    })
}

/// Whether an ask sent at `ts_ms` is still one for now: no older than it is
/// good for — and whatever the ask says, never longer than [`ASK_MAX_AGE_MS`]
/// (an ask may say less, never more; the far side decides).
pub(crate) fn fresh(ts_ms: u64, good_ms: Option<u64>, now_ms: u64) -> bool {
    let good = good_ms.unwrap_or(ASK_MAX_AGE_MS).min(ASK_MAX_AGE_MS);
    // An ask good for nothing is one for no moment — not even its own.
    good > 0
        && now_ms.saturating_sub(ts_ms) <= good.saturating_add(ASK_CLOCK_GRACE_MS)
        && ts_ms.saturating_sub(now_ms) <= ASK_MAX_AHEAD_MS
}

/// Whether an ask may still RUN: [`fresh`] now, and this machine saw it no
/// later than [`ASK_MAX_AGE_MS`] ago — whatever its stamp says. (A stamp may
/// be minutes ahead; an ask admitted when it arrives runs when its turn
/// comes, which may be minutes later. A security review of step 4.)
pub(crate) fn still_fresh(ts_ms: u64, good_ms: Option<u64>, arrived_ms: u64, now_ms: u64) -> bool {
    now_ms.saturating_sub(arrived_ms) <= ASK_MAX_AGE_MS && fresh(ts_ms, good_ms, now_ms)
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
    /// The asks this machine MADE, oldest first ([`Made`]). An answer from
    /// the identity one was made to is kept, once.
    made: std::sync::Mutex<VecDeque<Made>>,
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
    /// When each machine last asked (its installation id → times), for the
    /// rate: the machine's, whatever key or chat identity it goes by.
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

/// An ask this machine made — to `peer`, under `key` — so its answer is kept.
fn remember_made(call: &str, peer: &str, key: &str) {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    list.push_back(Made {
        call: call.to_owned(),
        peer: peer.to_owned(),
        key: key.to_owned(),
    });
    while list.len() > REMEMBERED {
        list.pop_front();
    }
}

/// The key the ask `call` was made under when it was made to `peer` — and
/// forget it, so that a second answer to the same ask is nobody's. An answer
/// from ANOTHER identity to that call takes nothing: it is not the machine
/// that was asked.
fn take_made(call: &str, peer: &str) -> Option<String> {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    let at = list.iter().position(|made| made.call == call)?;
    if list[at].peer != peer {
        return None;
    }
    Some(list.remove(at)?.key)
}

/// Forget the ask `call` this machine made, whoever it was made to: it is
/// closed here, and no answer to it is kept any more.
fn forget_made(call: &str) {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    if let Some(at) = list.iter().position(|made| made.call == call) {
        list.remove(at);
    }
}

/// Count one ask of the machine `machine` (its installation id), and say
/// whether it may ask. A bounded memory: a machine that stopped asking is
/// forgotten.
fn within_rate(machine: &str, now: u64) -> bool {
    let mut asked = STATE.asked.lock().unwrap_or_else(|p| p.into_inner());
    asked.retain(|_, times| {
        times
            .back()
            .is_some_and(|at| now.saturating_sub(*at) <= ASK_WINDOW_MS)
    });
    let times = asked.entry(machine.to_owned()).or_default();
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
/// in lists of their own. `machine` is the asking machine's installation id:
/// the rate is ITS machine's, whatever key it is known by — and whatever
/// chat identity it proves, since a machine can publish a new one and a new
/// identity is no new allowance (a security review of step 4). `peer` is the
/// chat identity that asked: the answer, or the refusal, goes to it.
fn admit(machine: &str, peer: &str, call: &str, now: u64) -> Admission {
    if !first_time(call) {
        return Admission::Again;
    }
    if !within_rate(machine, now) {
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

/// [`gate`]'s rule, as a function: may the chat identity `peer` talk to this
/// machine in a direct message — is it the proven chat identity of one
/// machine of this room, code or no code.
pub(crate) fn allowed(app: &AppHandle, room_id: &str, peer: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .machine_of_chat(room_id, peer)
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

/// Whether `key` addresses a machine of this machine's room (the account
/// server's room-scoped list): its device code, or — a machine that shares
/// no screen — its installation id.
pub(crate) fn is_room_machine(app: &AppHandle, key: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .machine_by_key(key)
        .is_some()
}

/// ADR-019 step 4 (a correctness review finding): can the room's chat
/// carry an ask to the machine `key` NOW — this machine's chat is up, the
/// machine proves a chat identity in this room's list, that identity is
/// in the room's chat, and its direct conversation is open here (a security
/// review of step 4: one that never opens held the ask until its caller's
/// window ended, beside a live session that could have carried it at once).
fn chat_reaches(app: &AppHandle, key: &str) -> bool {
    let services = app.state::<AppServices>();
    let peer = services.account_directory.chat_peer_of(key);
    let members: Vec<String> = services
        .human_chat
        .current()
        .peers
        .into_iter()
        .map(|member| member.peer)
        .collect();
    let open = peer
        .as_deref()
        .is_some_and(|peer| services.human_chat.direct_open(peer));
    reachable(
        &services.human_chat.current().status,
        peer.as_deref(),
        &members,
        open,
    )
}

/// [`chat_reaches`]'s rule, as a function.
fn reachable(status: &str, peer: Option<&str>, members: &[String], open: bool) -> bool {
    chat_is_up(status) && presence_in_chat(peer, members) == Some(true) && open
}

/// Does a direct message carry a call id of its own kind? An ask does by a
/// direct message's prefix ([`is_dm_call`]); what answers it carries whatever
/// the ask did, and is matched against the asks made here — it is not checked
/// here (a security review of step 4).
fn carries_its_own_id(message: &Wire) -> bool {
    message.role != Role::Ask || is_dm_call(&message.call)
}

/// ADR-019 step 4 (a correctness review finding): which way an instruction
/// to a machine's assistant goes — `true` over the room's chat, `false` over
/// the live session's own channel. The chat is THE way to a room machine's
/// agent; the session's channel carries at once what the chat cannot reach
/// — the machine is not in the room's chat, or its direct conversation is
/// not open here — and only when the live session is with that machine. With
/// no session there is no other way: the chat is asked, and its own answer
/// says why the ask did not go. One rule for the person's box and the
/// assistant's tool.
pub(crate) fn by_the_chat(app: &AppHandle, key: &str, session_with_it: bool) -> bool {
    routed_by_the_chat(
        is_room_machine(app, key),
        session_with_it,
        chat_reaches(app, key),
    )
}

/// [`by_the_chat`]'s rule, as a function.
fn routed_by_the_chat(room_machine: bool, session_with_it: bool, chat_reaches_it: bool) -> bool {
    !session_with_it || (room_machine && chat_reaches_it)
}

/// The key to address a machine by, as a command of the window spells it: a
/// machine of this room under its own key
/// (`account_directory::AccountMachineDto::key` — typed in any case);
/// anything else is a device code, as it always was.
pub(crate) fn canonical_key(app: &AppHandle, raw: &str) -> String {
    app.state::<AppServices>()
        .account_directory
        .machine_by_key(raw)
        .map(|machine| machine.key())
        .unwrap_or_else(|| raw.trim().to_lowercase())
}

/// One machine of this room, as the assistant's tools read the list
/// (ADR-019 step 4).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    /// What addresses the machine: its device code, or its installation id
    /// when it shares no screen.
    pub(crate) key: String,
    /// Its device code — `None` while it shares no screen: no Control, then.
    pub(crate) code: Option<String>,
    /// Its installation id.
    pub(crate) id: String,
    pub(crate) label: Option<String>,
    /// When the account server last heard from it (Unix ms).
    pub(crate) last_seen_at_ms: Option<u64>,
    /// Its chat identity, when it proves one in this room's list: only then
    /// can it be asked.
    pub(crate) peer: Option<String>,
    /// True: its chat node is in the room now, as this machine's chat node
    /// holds the room's member list. False: its identity is known and it is
    /// not in the room. None: no proven identity — it cannot be asked.
    pub(crate) in_chat: Option<bool>,
    /// ADR-020 "Agent Listens": whether the person here turned it on for
    /// that machine — prompts given to this machine's assistant may reach
    /// it. Off: no ask goes to it, however it is addressed.
    pub(crate) listens: bool,
}

/// ADR-020: what the person is told, here and in a fleet's row, when the
/// assistant is pointed at a machine whose Agent Listens is off.
pub(crate) const AGENT_LISTENS_OFF: &str = "Agent Listens is off for that machine here — nothing was sent. Turn it on in the machine list to let prompts reach it.";

/// [`Agent Listens`](Address::listens) as a pure rule over the saved map: on
/// only where an entry says so. The map holds the machines that are ON; a
/// machine nobody turned on (and one turned off, whose entry is removed) is
/// not asked.
fn is_listening(saved: &std::collections::BTreeMap<String, bool>, installation: &str) -> bool {
    saved.get(installation).copied().unwrap_or(false)
}

/// Whether this machine's assistant may ask the machine `installation`
/// (ADR-020 "Agent Listens", the person's per-machine switch on THIS
/// machine). Read from the saved settings.
pub(crate) fn listening(app: &AppHandle, installation: &str) -> bool {
    let services = app.state::<AppServices>();
    let saved = services
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .settings()
        .agent_listens
        .clone();
    is_listening(&saved, installation)
}

/// [`Address::in_chat`]'s rule, as a function: nothing to say about a
/// machine whose chat identity is not proven here.
fn presence_in_chat(peer: Option<&str>, members: &[String]) -> Option<bool> {
    let peer = peer?;
    Some(members.iter().any(|member| member == peer))
}

/// The other machines of this room (ADR-019 step 4): the assistant's list of
/// who can be asked, and of who is in the room's chat right now. A machine's
/// chat identity counts only while it proves it is that machine's — the
/// rule of [`machine_of_chat`] (`AccountDirectory`), asked of the list as it
/// is now.
pub(crate) fn address_book(app: &AppHandle) -> Vec<Address> {
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let (room, machines) = (directory.room(), directory.room_machines());
    let members: Vec<String> = services
        .human_chat
        .current()
        .peers
        .into_iter()
        .map(|member| member.peer)
        .collect();
    // ADR-020: the person's Agent Listens switches, read once for the list.
    let listening_for = services
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .settings()
        .agent_listens
        .clone();
    machines
        .into_iter()
        .map(|machine| {
            let peer = machine.chat_peer_id.clone().filter(|peer| {
                room.as_deref()
                    .is_some_and(|room| directory.machine_of_chat(room, peer).is_some())
            });
            let in_chat = presence_in_chat(peer.as_deref(), &members);
            let listens = is_listening(&listening_for, &machine.installation_id);
            Address {
                key: machine.key(),
                code: machine.signaling_device_id.clone(),
                id: machine.installation_id,
                label: machine.label,
                last_seen_at_ms: machine.last_seen_at_ms,
                peer,
                in_chat,
                listens,
            }
        })
        .collect()
}

/// An ask to another machine's agent, ready to go out: [`prepare_ask`] made
/// it, the caller keeps its call id on the conversation's line
/// ([`crate::chat::record_outgoing_ask`]) BEFORE [`send_ask`] sends it — so
/// no answer can outrun that line.
pub(crate) struct PreparedAsk {
    key: String,
    peer: String,
    body: String,
    /// What goes out, as the caller shows it.
    text: String,
    call: String,
    /// How long the far side takes it for — and no longer than that may it
    /// wait here for its conversation to open.
    good: Duration,
}

impl PreparedAsk {
    pub(crate) fn text(&self) -> &str {
        &self.text
    }

    pub(crate) fn call(&self) -> &str {
        &self.call
    }
}

/// An ask to the agent of the machine `key` addresses — a person's, from
/// the machine's box, or the assistant's ([`ask`]). `key` is that machine's
/// own (`account_directory::AccountMachineDto::key`); its conversation is
/// the machine's existing one. Whether THIS machine shares its screen does
/// not matter (ADR-019 step 4: sharing is about the screen only — before
/// it, a machine with sharing off could ask nobody). `good` is how long the
/// far side takes the ask for: only as long as its caller waits for the
/// answer, and never longer than [`GOOD_FOR_ASK`].
pub(crate) fn prepare_ask(
    app: &AppHandle,
    key: &str,
    text: &str,
    by: By,
    good: Duration,
) -> Result<PreparedAsk, String> {
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(machine) = directory.machine_by_key(key) else {
        return Err(format!("{} is not a machine of this room", shown(key)));
    };
    let key = machine.key();
    if !chat_is_up(&services.human_chat.current().status) {
        return Err("this machine's room chat is not up yet — try again in a minute".to_owned());
    }
    let Some(peer) = directory.chat_peer_of(&key) else {
        return Err(
            "that machine has not joined this room's chat yet — try again in a minute".to_owned(),
        );
    };
    let good = good.min(GOOD_FOR_ASK);
    if good.as_millis() == 0 {
        // Nothing waits for its answer: it is not sent (found by the first
        // test run of step 4 — such an ask would have run on the machine
        // asked all the same).
        return Err("no time is left to wait for the answer — not sent".to_owned());
    }
    let call = new_call();
    remember_made(&call, &peer, &key);
    let text = clipped(text);
    let body = pack(&Wire {
        role: Role::Ask,
        call: call.clone(),
        text: text.to_owned(),
        ts_ms: now_ms(),
        by,
        good_ms: Some(good.as_millis() as u64),
    });
    Ok(PreparedAsk {
        key,
        peer,
        body,
        text: text.to_owned(),
        call,
        good,
    })
}

/// A key as a message shows it: what addresses a machine is short, and a
/// longer one is nobody's — never a page of text echoed back.
fn shown(key: &str) -> String {
    key.trim().chars().take(80).collect()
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
            ask: Some((ask.key, ask.call)),
            wait: ask.good,
        })
        .map_err(|reason| format!("the room's chat did not take it: {reason}"))
}

/// ADR-019 step 4: the assistant's own ask to the agent of the machine `key`
/// addresses — `fleet_run`, `chat_send(to_agent)`. The ask a person's box
/// sends, said to be the assistant's; the conversation's line is kept BEFORE
/// the ask goes out, and closed in the same conversation if the chat thread
/// does not take it. `good` is how long this machine waits for the answer —
/// the far side takes the ask no longer (a review finding of step 4: a
/// machine that comes back after the fleet stopped collecting runs nothing).
/// Ok: the ask's call id, which its answer carries.
///
/// Only a turn that started HERE may ask (the tools are refused on a turn
/// that was started from another machine, before this is reached; asked
/// again here, so that a new caller cannot forget to).
pub(crate) fn ask(
    app: &AppHandle,
    origin: TurnOrigin,
    key: &str,
    text: &str,
    good: Duration,
) -> Result<String, String> {
    if origin != TurnOrigin::Local {
        return Err(
            "a turn that was started from another machine may not ask one — it acts on this machine only"
                .to_owned(),
        );
    }
    // Would be shown there, but never wake an assistant and never draw a
    // reply (it looks like a machine's own refusal).
    if crate::chat::imitates_a_refusal(text) {
        return Err(crate::chat::REFUSAL_LOOKALIKE.to_owned());
    }
    // ADR-020 "Agent Listens": the person decides, machine by machine,
    // whether prompts to this assistant may reach it. Asked before anything
    // is made or remembered, so nothing of a refused ask exists anywhere. A
    // key that is no machine of this room is left to `prepare_ask` to say.
    let installation = app
        .state::<AppServices>()
        .account_directory
        .machine_by_key(key)
        .map(|machine| machine.installation_id);
    if installation.is_some_and(|installation| !listening(app, &installation)) {
        return Err(AGENT_LISTENS_OFF.to_owned());
    }
    let prepared = prepare_ask(app, key, text, By::Assistant, good)?;
    let call = prepared.call().to_owned();
    let key = prepared.key.clone();
    crate::chat::record_outgoing_ask(app, &key, prepared.text(), &call);
    if let Err(reason) = send_ask(app, prepared) {
        not_sent(app, &key, &call, &reason);
        return Err(reason);
    }
    Ok(call)
}

/// A person's ask, from the machine's box (ADR-019 step 3): sent by a
/// person, and good for as long as an ask ever is — a person's box does not
/// say how long they will wait. Kept in the conversation before it goes out,
/// and closed there if the chat thread does not take it.
pub(crate) fn ask_person(app: &AppHandle, key: &str, text: &str) -> Result<(), String> {
    let prepared = prepare_ask(app, key, text, By::Person, GOOD_FOR_ASK)?;
    let call = prepared.call().to_owned();
    let key = prepared.key.clone();
    crate::chat::record_outgoing_ask(app, &key, prepared.text(), &call);
    if let Err(reason) = send_ask(app, prepared) {
        not_sent(app, &key, &call, &reason);
        return Err(reason);
    }
    Ok(())
}

/// Why an ask of this machine never went out — said in its conversation.
/// The conversation with that machine's chat did not open while the ask was
/// good for (as long as its caller waited for the answer).
pub(crate) const NOT_SENT_NO_CONVERSATION: &str = "that machine's agent was not reached while the \
 ask was good for — is that machine online, and in this room's chat?";
/// This machine's chat is not running. ADR-020: nobody joins it by hand —
/// it starts with the sign-in and is started again by itself after a failed
/// attempt, so the thing to do is to try again, not to ask for a join.
pub(crate) const NOT_SENT_NO_CHAT: &str = "this machine's chat is not running — it starts by \
 itself with the sign-in and after a failed start; try the ask again in a moment";
/// This machine's room chat was restarted while the conversation was opening.
pub(crate) const NOT_SENT_CHAT_RESTARTED: &str = "this machine's room chat restarted before the \
 conversation opened — send it again";
/// This machine left the room's chat while the conversation was opening.
pub(crate) const NOT_SENT_LEFT: &str = "this machine left the room's chat before the ask could \
 go out — send it again";

/// An ask this machine made never went out, for `reason` (one of the
/// `NOT_SENT_*` lines): it is closed in the conversation of the machine it
/// was for — nobody waits for ever for what did not go out — and no answer
/// to it is kept any more.
pub(crate) fn not_sent(app: &AppHandle, key: &str, call: &str, reason: &str) {
    forget_made(call);
    crate::chat::record_unsent(app, key, reason, call);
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
    // ADR-019 step 4 (a security review finding): an ask that came this way
    // carries a direct message's OWN call id. With another kind — a fleet
    // call's — its answer would look for another way out than the one it
    // came by. Dropped, as one that is not ours.
    if !carries_its_own_id(&message) {
        eprintln!("[agent-dm] a direct message whose ask carries a foreign call id — ignored");
        return;
    }
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(room) = directory.room() else {
        eprintln!("[agent-dm] a direct message with no list of this room — ignored");
        return;
    };
    let Some(machine) = directory.machine_of_chat(&room, &peer) else {
        eprintln!(
            "[agent-dm] a direct message from an identity that is not one proven machine of this room — ignored"
        );
        return;
    };
    // The machine's key — its device code, or its installation id while it
    // shares no screen: what it is known by here, whatever it shares.
    let key = machine.key();
    match message.role {
        Role::Reply | Role::NotTaken => {
            // An answer is kept for the ask THIS machine made to the machine
            // that answers, and once — under the key the ask was made under:
            // the machine may be known by another since (its sharing was
            // turned off), and the answer belongs with the line of the ask.
            // An answer to an ask nobody made here is nobody's — unless the
            // ask was made before this machine's own chat restarted (the
            // conversation's line remembers it, under the key of today).
            let Some(under) = take_made(&message.call, &peer).or_else(|| {
                crate::chat::ask_was_made(&app, &key, &message.call).then(|| key.clone())
            }) else {
                eprintln!("[agent-dm] an answer to no ask of this machine — ignored");
                return;
            };
            let text = if message.role == Role::Reply {
                message.text
            } else {
                crate::agent::NOT_TAKEN_REPLY.to_owned()
            };
            crate::chat::record_line(&app, &under, "agent", clipped(&text), Some(message.call));
        }
        Role::Ask => {
            let now = now_ms();
            if !fresh(message.ts_ms, message.good_ms, now) {
                eprintln!(
                    "[agent-dm] an ask from {key} that is too old (or no longer good for), or from the future — ignored"
                );
                return;
            }
            // Taken before — before a restart of this app, too: the ask's
            // line in the conversation remembers it. (A security review of
            // step 4: the memory in `admit` lives as long as the process, and
            // a frame the hub delivers again after one ran twice.)
            if crate::chat::line_carries(&crate::chat::history(&app, &key), &message.call) {
                eprintln!("[agent-dm] an ask from {key} that was taken before — ignored");
                return;
            }
            // The same ask again (it was re-sent), a machine that asks too
            // often, or one to take.
            let admission = admit(&machine.installation_id, &peer, &message.call, now);
            if admission == Admission::Again {
                return;
            }
            if admission == Admission::TooBusy {
                // Beyond the rate — such asks may come without end, so this
                // one is answered at the old pace (at most one a minute).
                crate::agent::send_not_taken_reply(
                    &app,
                    &key,
                    Some(&message.call),
                    Some(message.by),
                    false,
                );
                return;
            }
            // ADR-019 step 4: the switch. A machine that takes no task from
            // another machine says so at once — every time, so that no ask
            // of the twelve a machine may make in ten minutes is left
            // waiting for an answer that never comes — and runs nothing.
            // The setting is read here, at the wake (a poisoned store is off).
            if !crate::agent::takes_remote_instructions(&app) {
                crate::agent::audit_room_ask(
                    &app,
                    &key,
                    message.by,
                    "denied: this machine takes no task from other machines",
                );
                crate::agent::refuse_instruction(
                    &app,
                    &key,
                    Some(&message.call),
                    crate::agent::INSTRUCTIONS_OFF_REPLY,
                    Some(message.by),
                );
                return;
            }
            // Who sent it is on the line: a person's ask reads as their
            // message, an assistant's as the assistant's — never as a
            // person's (a review finding of step 4).
            crate::chat::record_line(
                &app,
                &key,
                if message.by == By::Assistant {
                    crate::chat::ASK_BY_ASSISTANT
                } else {
                    "user"
                },
                clipped(&message.text),
                Some(message.call.clone()),
            );
            // When it arrived is this machine's own clock: an ask never
            // runs later than ten minutes after that, whatever its stamp.
            let taken = services.assistant.deliver_room_ask(
                &key,
                machine.label.as_deref(),
                clipped(&message.text),
                Some(&message.call),
                message.by,
                crate::agent::AskWindow {
                    sent_at_ms: message.ts_ms,
                    good_ms: message.good_ms,
                    arrived_ms: now,
                },
            );
            if !taken {
                // Within the rate, over a direct message: answered every
                // time, so the machine that asked is not left waiting.
                crate::agent::send_not_taken_reply(
                    &app,
                    &key,
                    Some(&message.call),
                    Some(message.by),
                    true,
                );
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
        // Nothing is sent by a reply; the fields are the ask's.
        by: By::Person,
        good_ms: None,
    });
    match services.human_chat.send(Ctrl::AgentDm {
        peer,
        body,
        ask: None,
        // An answer waits for its conversation as long as it always did:
        // nothing is closed when it does not open, it is simply dropped.
        wait: crate::human_chat::DM_PENDING_MAX,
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

    /// ADR-020 "Agent Listens": off is the absence. A machine nobody turned
    /// on is not listened to — and one turned off (its entry removed) is
    /// not either; a key is matched whole, never by prefix or case.
    #[test]
    fn a_machine_listens_only_where_its_switch_says_so() {
        let saved = std::collections::BTreeMap::new();
        assert!(!is_listening(&saved, "install-1"));
        let saved: std::collections::BTreeMap<String, bool> =
            [("install-1".to_owned(), true)].into_iter().collect();
        assert!(is_listening(&saved, "install-1"));
        assert!(!is_listening(&saved, "install-2"));
        assert!(!is_listening(&saved, "install-"));
        assert!(!is_listening(&saved, "INSTALL-1"));
        // An entry that says false is not listening (the map only ever holds
        // `true`, and the rule must not depend on that).
        let off: std::collections::BTreeMap<String, bool> =
            [("install-1".to_owned(), false)].into_iter().collect();
        assert!(!is_listening(&off, "install-1"));
        // The person is told what to do, in one sentence.
        assert!(AGENT_LISTENS_OFF.starts_with("Agent Listens is off"));
        assert!(AGENT_LISTENS_OFF.contains("machine list"));
    }

    fn message(role: Role, call: &str, text: &str) -> Wire {
        Wire {
            role,
            call: call.to_owned(),
            text: text.to_owned(),
            ts_ms: 1_760_000_000_000,
            by: By::Person,
            good_ms: None,
        }
    }

    fn tag(name: &str) -> String {
        format!("{CALL_PREFIX}test-{name}-{}", std::process::id())
    }

    /// ADR-019 step 4 (a correctness review): which way an instruction to a
    /// machine's assistant goes. The room's chat is THE way to a machine of
    /// the room; a live session's own channel carries at once what the chat
    /// cannot reach — and nothing else.
    #[test]
    fn an_instruction_goes_by_the_chat_unless_a_session_carries_what_it_cannot_reach() {
        // No session: the chat, whatever it can reach — its own answer says
        // why an ask did not go.
        assert!(routed_by_the_chat(true, false, false));
        assert!(routed_by_the_chat(false, false, false));
        // A session, and the chat reaches the machine: the chat.
        assert!(routed_by_the_chat(true, true, true));
        // A session, and the chat cannot reach it now: the session, at once —
        // not ten minutes of waiting for a conversation that will not open.
        assert!(!routed_by_the_chat(true, true, false));
        // …and what the chat reaches is read from the room's own state.
        let members = vec!["12D3KooWpal".to_owned()];
        assert!(reachable("hosting", Some("12D3KooWpal"), &members, true));
        assert!(reachable("connected", Some("12D3KooWpal"), &members, true));
        assert!(
            !reachable("connecting", Some("12D3KooWpal"), &members, true),
            "this machine's chat is not up"
        );
        assert!(
            !reachable("hosting", Some("12D3KooWgone"), &members, true),
            "the machine is not in the room's chat"
        );
        assert!(
            !reachable("hosting", None, &members, true),
            "no proven chat identity"
        );
        // In the room's chat, its direct conversation not open here (a
        // security review of step 4): the chat cannot carry an ask to it.
        assert!(
            !reachable("hosting", Some("12D3KooWpal"), &members, false),
            "the direct conversation with it is not open"
        );
    }

    /// A direct message is one line of JSON and comes back as it was packed.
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
        // ADR-019 step 4: who sent it travels with an ask.
        let mine = Wire {
            by: By::Assistant,
            good_ms: Some(60_000),
            ..message(Role::Ask, "agentdm-1-1", "run that")
        };
        let packed = pack(&mine);
        assert!(packed.contains("\"by\":\"assistant\""), "{packed}");
        assert!(packed.contains("\"good_ms\":60000"), "{packed}");
        assert_eq!(unpack(&packed), Some(mine));
        // A reply carries no window of its own: it is never an ask.
        let reply = unpack(&pack(&message(Role::Reply, "agentdm-1-2", "done"))).expect("a reply");
        assert_eq!(reply.good_ms, None);
    }

    /// ADR-019 step 4: an ask from a build before this step carries no word
    /// for who sent it — it reads as a person's, as it always was; so does
    /// a word this build does not know.
    #[test]
    fn an_ask_with_no_sender_named_is_a_persons() {
        let before = "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"ask\",\"call\":\"agentdm-9\",\
                      \"text\":\"x\",\"ts_ms\":1}";
        assert_eq!(
            unpack(before).map(|w| (w.role, w.by, w.good_ms)),
            Some((Role::Ask, By::Person, None)),
            "and it is good for as long as an ask ever was"
        );
        let later = before.replace("\"ts_ms\":1", "\"ts_ms\":1,\"by\":\"someone-else\"");
        assert_eq!(unpack(&later).map(|w| w.by), Some(By::Person), "{later}");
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

    /// An ask is one for ten minutes and a minute's grace (clocks differ);
    /// one older, or from further ahead than five minutes, is not.
    #[test]
    fn an_ask_grows_old() {
        let now = 1_760_000_000_000;
        assert!(fresh(now, None, now));
        assert!(fresh(now - ASK_MAX_AGE_MS, None, now));
        // A clock that runs a little behind is forgiven…
        assert!(fresh(now - ASK_MAX_AGE_MS - 1, None, now));
        assert!(fresh(now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS, None, now));
        // …and no further.
        assert!(!fresh(
            now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS - 1,
            None,
            now
        ));
        assert!(fresh(now + ASK_MAX_AHEAD_MS, None, now));
        assert!(!fresh(now + ASK_MAX_AHEAD_MS + 1, None, now));
        assert!(!fresh(0, None, now), "from the epoch");
    }

    /// ADR-019 step 4 (a security review finding): whatever its stamp says,
    /// an ask never runs later than ten minutes after this machine first saw
    /// it — a stamp minutes ahead buys no time.
    #[test]
    fn an_ask_never_runs_later_than_ten_minutes_after_it_arrived() {
        let arrived = 1_760_000_000_000;
        let ahead = arrived + ASK_MAX_AHEAD_MS;
        assert!(still_fresh(ahead, None, arrived, arrived + ASK_MAX_AGE_MS));
        assert!(!still_fresh(
            ahead,
            None,
            arrived,
            arrived + ASK_MAX_AGE_MS + 1
        ));
        // By its stamp alone it would be good until fifteen minutes after it
        // arrived; ten is the most. A short one ends by its own window.
        assert!(still_fresh(ahead, Some(1_000), arrived, ahead));
        assert!(!still_fresh(
            ahead,
            Some(1_000),
            arrived,
            ahead + 1_000 + ASK_CLOCK_GRACE_MS + 1
        ));
        assert!(still_fresh(
            arrived,
            Some(60_000),
            arrived,
            arrived + 59_999
        ));
    }

    /// ADR-019 step 4 (a review finding): an ask is good only while its
    /// caller waits — for as long as the ask says, and never longer than an
    /// ask ever is, whatever it says.
    #[test]
    fn an_ask_is_good_only_while_its_caller_waits() {
        let now = 1_760_000_000_000;
        let minute = 60_000;
        assert!(fresh(now, Some(minute), now));
        assert!(fresh(now - minute, Some(minute), now));
        assert!(
            fresh(now - minute - 1, Some(minute), now),
            "a minute of grace: the asking machine's clock may run behind"
        );
        assert!(
            !fresh(now - minute - ASK_CLOCK_GRACE_MS - 1, Some(minute), now),
            "the fleet stopped collecting: the machine runs nothing"
        );
        assert!(!fresh(now, Some(0), now), "good for nothing at all");
        assert!(
            !fresh(0, Some(u64::MAX), now),
            "from the epoch, whatever it says"
        );
        assert!(
            !fresh(
                now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS - 1,
                Some(u64::MAX),
                now
            ),
            "never longer than the most"
        );
        assert!(fresh(now - ASK_MAX_AGE_MS, Some(u64::MAX), now));
        assert_eq!(GOOD_FOR_ASK.as_millis(), ASK_MAX_AGE_MS as u128);
    }

    /// A call id of a direct message is known by its prefix; a fleet call's
    /// is not mistaken for one.
    #[test]
    fn a_direct_message_call_is_known_by_its_prefix() {
        assert!(is_dm_call("agentdm-1730000000000-7"));
        assert!(!is_dm_call("fleet-42"));
        assert!(!is_dm_call(""));
        // ADR-019 step 4 (a security review finding): an ask that came over
        // a direct message must carry one of these.
        assert!(carries_its_own_id(&message(
            Role::Ask,
            "agentdm-1-0",
            "run this"
        )));
        assert!(
            !carries_its_own_id(&message(Role::Ask, "fleet-42", "run this")),
            "an ask with a fleet call's id is not ours"
        );
        // What answers an ask carries whatever the ask did.
        assert!(carries_its_own_id(&message(
            Role::Reply,
            "fleet-42",
            "done"
        )));
        assert!(carries_its_own_id(&message(Role::NotTaken, "", "busy")));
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
        assert_eq!(
            take_made(&made, "12D3KooWmade"),
            None,
            "no ask was made here"
        );
        remember_made(&made, "12D3KooWmade", "11275e319b21a48c");
        // Another machine's answer to that call is not the asked machine's.
        assert_eq!(
            take_made(&made, "12D3KooWother"),
            None,
            "another identity answering takes nothing"
        );
        // …and it is kept under the key the ask was MADE under — not under
        // whatever the machine is known by now (ADR-019 step 4).
        assert_eq!(
            take_made(&made, "12D3KooWmade").as_deref(),
            Some("11275e319b21a48c")
        );
        assert_eq!(
            take_made(&made, "12D3KooWmade"),
            None,
            "a second answer to it is nobody's"
        );
        // The oldest ask is forgotten first.
        let first = tag("old");
        remember_made(&first, "a", "key-a");
        for n in 0..REMEMBERED {
            remember_made(&format!("{CALL_PREFIX}test-fill-{n}"), "b", "key-b");
        }
        assert_eq!(take_made(&first, "a"), None, "forgotten with the oldest");
        // An ask this machine took is answered once; an "answer" arriving for
        // that call, as if this machine had asked it, takes nothing from it.
        let taken = tag("taken");
        assert_eq!(
            admit("inst-taken", "12D3KooWtaken", &taken, 1),
            Admission::Take
        );
        assert_eq!(
            take_made(&taken, "12D3KooWtaken"),
            None,
            "not an ask this machine made"
        );
        assert_eq!(
            take_from(&STATE.taken, &taken).as_deref(),
            Some("12D3KooWtaken"),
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
        // The machine is known by its installation id, whatever key or
        // chat identity it goes by.
        let pal = format!("inst-rate-{}", std::process::id());
        let now = 1_760_000_000_000;
        for n in 0..ASKS_PER_PEER {
            let call = tag(&format!("rate{n}"));
            assert_eq!(
                admit(&pal, "12D3KooWfirst", &call, now),
                Admission::Take,
                "{n}"
            );
            // The same ask again is not taken twice, whatever the rate.
            assert_eq!(admit(&pal, "12D3KooWfirst", &call, now), Admission::Again);
        }
        // A live ask of ANOTHER machine, taken before the flood.
        let live = tag("live");
        assert_eq!(
            admit("inst-live", "12D3KooWlive", &live, now),
            Admission::Take
        );
        // The flood: far more refused asks than any list holds.
        let mut refused_calls = Vec::new();
        for n in 0..=REMEMBERED + 40 {
            let call = tag(&format!("flood{n}"));
            assert_eq!(
                admit(&pal, "12D3KooWfirst", &call, now),
                Admission::TooBusy,
                "the machine asks too often ({n})"
            );
            refused_calls.push(call);
        }
        // A new chat identity is no new allowance (a security review of step
        // 4): the rate is the machine's.
        assert_eq!(
            admit(&pal, "12D3KooWsecond", &tag("other-identity"), now),
            Admission::TooBusy
        );
        // The newest refusal's answer can be sent — the oldest refusals went
        // with the list's bound, as they may: each refusal is sent as it is
        // made, or rate-limited for good.
        assert_eq!(
            take_from(&STATE.refused, refused_calls.last().unwrap()).as_deref(),
            Some("12D3KooWfirst"),
            "the refusal goes to the chat identity that asked"
        );
        assert_eq!(take_from(&STATE.refused, &refused_calls[0]), None);
        // …and the live ask's answer is still owed after the flood.
        assert_eq!(
            take_from(&STATE.taken, &live).as_deref(),
            Some("12D3KooWlive"),
            "a flood of refusals pushes no live ask out"
        );
        assert_eq!(
            admit(&pal, "12D3KooWfirst", &tag("rate-later"), now + 1_000),
            Admission::TooBusy
        );
        assert_eq!(
            admit(
                &pal,
                "12D3KooWfirst",
                &tag("rate-window"),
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

    /// Who is in the room's chat now (ADR-019 step 4): said only of a
    /// machine that proves a chat identity here.
    #[test]
    fn only_a_machine_with_a_proven_chat_identity_is_said_to_be_in_the_room_or_out() {
        let members = vec!["12D3KooWpal".to_owned(), "12D3KooWother".to_owned()];
        assert_eq!(presence_in_chat(Some("12D3KooWpal"), &members), Some(true));
        assert_eq!(
            presence_in_chat(Some("12D3KooWgone"), &members),
            Some(false)
        );
        assert_eq!(presence_in_chat(None, &members), None);
        assert_eq!(presence_in_chat(None, &[]), None);
    }
}
