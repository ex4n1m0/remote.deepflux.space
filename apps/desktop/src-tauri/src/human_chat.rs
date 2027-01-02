//! Humans-only E2E chat (ADR-013 D4/P3, slice 6): the app's half of the
//! pinned OnlyHumans protocol (v1.2.0). A dedicated background thread owns
//! a tokio runtime and ONE `onlyhumans_core::net` node at a time; the
//! account's chat (re)spawns the node for the account's room, and ending the
//! account tears it down. The node speaks the room protocol over QUIC/TCP
//! (noise) with relay v2 + DCUtR, and registers/dials through the tracker
//! hub mounted at `/api/hub/*` (pin deviation #6 — see `onlyhumans_core::hub`).
//!
//! Humans only, never agents (D4): this is a separate USER surface. No agent
//! tool reads or posts into rooms — the agent tool layer is untouched (slice
//! 7 enforces the wall structurally). ADR-019 step 3 lifts that for ONE
//! thing, outside the room: a direct message to a machine is a talk with
//! that machine's agent — carried by this node, handed to `agent_dm` by
//! `translate` (an event of any room but this one never reaches the room's
//! state), and the agent layer only hands its answer back. ADR-020: there
//! is no typed room word any more — a room is the account's own
//! ([`ACCOUNT_ROOM_WORD`]), so there is no admission material to keep.
//!
//! 0.22.0 (the website client): beside the machines, the account's BROWSERS
//! sit in the room — the owner on the website, each with a chat identity
//! the account's list names. This file is where the node learns of them:
//! the join gate seats one only when its own key vouches its own identity
//! ([`join_admitted`]); four hooks on the node read the live account
//! directory ([`spawn_node`]) — whether a browser is around (the mailbox
//! is read fast while one is), who answers only by mail, who is known to
//! be off, and when a direct message was held for a sender the list does
//! not name yet; and the heartbeat's word of the list puts a browser the
//! account no longer names out of the room ([`evict`]) and has what the
//! node held looked at again ([`recheck`]).
//!
//! Background-service shape follows the mcp.rs precedent (named thread + a
//! dedicated tokio runtime) and the swarm.rs state discipline (a mirrored
//! DTO pushed on `human-chat://state`, pull via `rooms_state`). The node's
//! own `NodeEvent` stream is translated into three Tauri events the UI
//! subscribes to: state, message, log.

use std::io::Read as _;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use onlyhumans_core::net::{self, Command, NodeConfig, NodeEvent, NodeHandle};
use onlyhumans_core::rooms::{DmHeld, MemberInfo, normalize_passcode};
use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::account_directory::{AccountDirectory, Talker};
use crate::commands::{AppServices, events};

// ---------------------------------------------------------------------------
// IPC DTOs (metadata only — walked by the ipc_surface test)
// ---------------------------------------------------------------------------

/// One room member as the node reports it (peer id + shared display name).
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HumanMember {
    pub peer: String,
    pub name: String,
}

impl From<MemberInfo> for HumanMember {
    fn from(m: MemberInfo) -> Self {
        // 0.22.0 (a review's finding): the core trims a name, cuts it at
        // thirty-two and takes ITS invisible characters out — but the
        // Hangul fillers, the variation selectors and the tag characters
        // get through its filter, and in the window's list they make two
        // names look one. So the shell's own rule goes over it too, as it
        // does where a name is registered. (Trimmed again: a filler at the
        // edge may have kept a blank in place of it.)
        Self {
            peer: m.peer,
            name: m
                .name
                .chars()
                .filter(|c| !crate::chat::is_invisible_char(*c))
                .collect::<String>()
                .trim()
                .to_owned(),
        }
    }
}

/// The human-chat room state for the webview, emitted on
/// `human-chat://state` and returned by `rooms_state`. The room WORD is
/// structurally absent (Rust state + settings only); `room` is the derived
/// room id hex, `epoch` the current key epoch.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HumanRoomState {
    /// The account's chat is joined: true from the join on — also while the
    /// node is still starting, and on a server without the chat hub, where
    /// no node runs (false before the sign-in's join / after the account
    /// ended).
    pub joined: bool,
    /// The derived room id hex (None until the node reports RoomReady).
    pub room: Option<String>,
    /// Current key epoch (0 until ready; bumps on Rotated).
    pub epoch: u64,
    /// Whether this machine hosts the room (the only role that can rotate).
    pub we_are_host: bool,
    /// Join-flow status line: idle | connecting | searching | joining |
    /// founding | hosting | connected | sealed | failed | unavailable (the
    /// server has no chat hub — ADR-019, see [`HubProbe`]) | deferred (the
    /// server has the room move waiting — ADR-019, [`crate::swarm`]).
    pub status: String,
    /// Room members (peer id + display name).
    pub peers: Vec<HumanMember>,
    /// This machine's peer id in the room (None until the node spawns).
    pub my_peer: Option<String>,
    /// Hub presence link + the site's live online count (advisory).
    pub presence_linked: bool,
    pub online: u64,
    /// Last fatal error (spawn failure), cleared on the next join.
    pub error: Option<String>,
    /// ADR-019, ADR-020: this machine has an account, so it has a room — the
    /// account's own (there is no word any more, ADR-020). True from the
    /// moment of the sign-in, before the chat node is up.
    pub room_set: bool,
    /// ADR-019: the id of the account's room — known once this machine is
    /// signed in (one slow derivation), before the chat node is up and where
    /// the server has no chat hub. The account heartbeat derives the same id
    /// on its own (swarm.rs) and reports it, so the machines of one account
    /// find each other. None while nobody is signed in.
    pub room_id: Option<String>,
}

impl Default for HumanRoomState {
    fn default() -> Self {
        Self {
            joined: false,
            room: None,
            epoch: 0,
            we_are_host: false,
            status: "idle".to_owned(),
            peers: Vec::new(),
            my_peer: None,
            presence_linked: false,
            online: 0,
            error: None,
            room_set: false,
            room_id: None,
        }
    }
}

/// ADR-019 (2026-11-30): the id of the room a WORD names — for the
/// machines' grouping AND the chat, one room. The word is stretched with the
/// ACCOUNT's key by OnlyHumans' own derivation (`effective_gk`, the account
/// key standing in for its public global key) and hashed as OnlyHumans does
/// (`global_room_hex`): the same word in another account is another room,
/// and nobody outside the account can find it, even with the word. Empty for
/// a blank word. The word itself never leaves this process. Costs one
/// Argon2id (64 MiB): call it off the WebView thread.
pub fn room_id_for_word(word: &str, account_key: &[u8; 32]) -> String {
    let word = normalize_passcode(word);
    if word.is_empty() {
        return String::new();
    }
    let key = onlyhumans_core::rooms::effective_gk(account_key, Some(&word));
    onlyhumans_core::rooms::global_room_hex(&key)
}

/// ADR-020: the one room word there is. A room is the ACCOUNT's — every
/// machine of an account lands in one room, found from the account key alone
/// — so nobody types a word and the app never shows one. Read in two places
/// that must agree: [`account_room_id`] (what the heartbeat names) and the
/// chat node's own passcode (the node derives that very room from it and
/// the account key). Like the derivation, this constant must never change:
/// every machine of every account would move to another room. It followed
/// the product's name twice (deepclaw → deepfleet → deeparzak, 2026-12-19,
/// while no account existed anywhere) — that was the last time: from here
/// the word is FROZEN, whatever the product is called.
pub const ACCOUNT_ROOM_WORD: &str = "deeparzak";

/// ADR-020: the id of the account's room — the fixed word stretched with the
/// account key ([`room_id_for_word`]). The account heartbeat names this room,
/// and the chat node opens this very room. Costs one Argon2id (64 MiB): call
/// it off the WebView thread.
pub fn account_room_id(account_key: &[u8; 32]) -> String {
    room_id_for_word(ACCOUNT_ROOM_WORD, account_key)
}

/// One decrypted room message (the `human-chat://message` payload). `mine`
/// marks this machine's own lines so the UI can right-align them.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HumanRoomMessage {
    pub room: String,
    pub sender: String,
    pub body: String,
    pub epoch: u64,
    pub mine: bool,
    /// Delivered through the site mailbox rather than a direct connection.
    pub via_site: bool,
}

/// A non-fatal node log line (the `human-chat://log` payload): join
/// progress, hub/mailbox notes, protocol errors.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HumanRoomLog {
    pub message: String,
}

// ---------------------------------------------------------------------------
// Managed service + control channel
// ---------------------------------------------------------------------------

/// Control requests from the (sync) Tauri commands to the node thread. An
/// unbounded tokio channel: `send` is a sync method (no async context needed
/// on the command side), and the volume is user-driven (a few presses), so
/// it cannot grow without bound in practice.
pub(crate) enum Ctrl {
    /// Start (or restart) the account's chat — the one room there is, named
    /// by the account key of the saved session (ADR-020).
    Join,
    Send {
        text: String,
    },
    Rotate,
    Leave,
    /// 2026-12-20: this machine goes by `name` where the others read it —
    /// the account server's word ([`chat_name`]). A node shares its name
    /// when it joins, and reads it once — at that: a chat that is up under
    /// another name starts again under this one; one that is not reads it
    /// when it next starts.
    Rename(String),
    /// ADR-019 step 3: a direct message to a machine's agent — `body` is
    /// what [`crate::agent_dm`] packs; the invite to that chat identity
    /// goes out first, every time. `ask` is Some for an ask — the machine's
    /// key (its device code, or its installation id while it shares no
    /// screen) and the ask's call id — so that its person is told in the
    /// conversation when it never goes out; an answer carries None. `wait`
    /// is how long it may wait for its conversation to open: as long as the
    /// far side takes it for (step 4), never more than [`DM_PENDING_MAX`].
    AgentDm {
        peer: String,
        body: String,
        ask: Option<(String, String)>,
        wait: Duration,
    },
    /// 2026-12-26 (the owner): a PERSON's direct line to the person at the
    /// machine `peer`'s chat identity — the private chat. `body` is what
    /// [`crate::human_dm`] packs; `line` is the machine's key and the line's
    /// id, for the honest "was not sent" line in its conversation when it
    /// never goes out. `wait` is how long it may wait for its conversation
    /// to open — never more than [`DM_PENDING_MAX`].
    HumanDm {
        peer: String,
        body: String,
        line: (String, String),
        wait: Duration,
    },
    /// 0.22.0 (the website client): `peer` (a chat identity, base58) is no
    /// longer one of the room's — the account's list does not name it. The
    /// node puts it out ([`Command::Evict`]), and its conversation is
    /// forgotten here. Sent by the heartbeat after each read of the list
    /// ([`evict`]).
    Evict {
        peer: String,
    },
    /// 0.22.0: the account's list was read again — what the node HELD for a
    /// sender its gate did not admit goes through the gate once more
    /// ([`Command::Recheck`]). Sent after every read and every clear of the
    /// list ([`recheck`]).
    Recheck,
    /// 0.22.0 (a review's finding): the account's list was read — the node
    /// asks its gate of every member it has and puts out each one the gate
    /// does not admit ([`Command::Reconcile`]). A node is built from the
    /// saved contacts, and a contact may be a browser the account put out while this
    /// computer was off. Sent after every read ([`reconcile`]); the node
    /// thread asks the node off the first of them that comes once the node
    /// has been up a minute ([`RECONCILE_NODE_AGE`]), and once per node.
    Reconcile,
}

/// ADR-019 step 3 (2026-12-26, the private chat): what a direct message
/// that never goes out is — an agent's ask or a person's line — so its
/// conversation is closed by the side that sent it, in its own words. Both
/// hold the machine's key and the line's id.
#[derive(Debug, Clone, PartialEq, Eq)]
enum DueClose {
    /// An ask of the machine `key`'s agent, under its call id — closed by
    /// [`crate::agent_dm::not_sent`].
    AgentAsk { key: String, call: String },
    /// A person's private line to the machine `key`, under its id — closed
    /// by [`crate::human_dm::not_sent`], in the private chat's words.
    PersonLine { key: String, call: String },
}

/// Why a direct message that never went out did not. The machinery is the
/// one channel's; the WORDS are the sending side's own, per kind
/// ([`never_sent_words`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum NeverWhy {
    /// The direct conversation never opened while the message was good to
    /// wait.
    NoConversation,
    /// This machine's chat node was not running.
    NoChat,
    /// The room chat restarted while the conversation was opening.
    ChatRestarted,
    /// This machine left the room's chat.
    Left,
}

/// The words that close a direct message which never went out — the
/// sender's own, per kind.
fn never_sent_words(what: &DueClose, why: NeverWhy) -> &'static str {
    match what {
        DueClose::AgentAsk { .. } => match why {
            NeverWhy::NoConversation => crate::agent_dm::NOT_SENT_NO_CONVERSATION,
            NeverWhy::NoChat => crate::agent_dm::NOT_SENT_NO_CHAT,
            NeverWhy::ChatRestarted => crate::agent_dm::NOT_SENT_CHAT_RESTARTED,
            NeverWhy::Left => crate::agent_dm::NOT_SENT_LEFT,
        },
        DueClose::PersonLine { .. } => match why {
            // (0.22.0: said in a browser's own word by `human_dm::not_sent`
            // when the line was for one.)
            NeverWhy::NoConversation => crate::human_dm::NOT_SENT_NO_CONVERSATION,
            NeverWhy::NoChat => crate::human_dm::NOT_SENT_NO_CHAT,
            NeverWhy::ChatRestarted => crate::human_dm::NOT_SENT_CHAT_RESTARTED,
            NeverWhy::Left => crate::human_dm::NOT_SENT_LEFT,
        },
    }
}

/// ADR-019 step 3: what waits for a direct conversation to open — and until
/// when. What could not go out while it was good for is closed in its
/// conversation ([`close_one`]): never sent an hour late, when the far
/// side refuses a message that old anyway (nothing bounded this list
/// before — found by review).
struct PendingDm {
    peer: String,
    body: String,
    /// What this message closes in its conversation when it never goes out
    /// — the ask's or the person's, by who sent it. An answer carries None
    /// — one that never goes out is simply dropped.
    close: Option<DueClose>,
    until: Instant,
}

/// The longest a direct message may wait for its conversation to open — as
/// long as the far side takes an ask. [`Ctrl::AgentDm::wait`] may say less:
/// the fleet's ask waits only while the fleet collects its answer (ADR-019
/// step 4), and is closed when that is over.
pub(crate) const DM_PENDING_MAX: Duration = Duration::from_secs(10 * 60);

/// When a message that may wait `wait` stops being good to go out.
fn until_from(wait: Duration) -> Instant {
    Instant::now() + wait.min(DM_PENDING_MAX)
}

/// ADR-019 step 3: the direct conversations of the CURRENT node — which
/// conversation (by its room hex) is open with which chat identity, and
/// what waits for one to open. Tied to the node's generation: a new node
/// starts empty.
#[derive(Default)]
struct DmChannels {
    generation: u64,
    rooms: std::collections::HashMap<String, String>,
    pending: Vec<PendingDm>,
    /// The app this bookkeeping tells which conversations are open
    /// ([`tell`](Self::tell)); None in tests.
    told: Option<AppHandle>,
}

impl DmChannels {
    /// ADR-019 step 4 (a security review finding): which direct
    /// conversations are open, told to the service as they change — the
    /// routing rule reads them ([`HumanChatService::direct_open`]), and this
    /// bookkeeping lives in the run loop.
    fn tell(&self) {
        if let Some(app) = &self.told {
            app.state::<AppServices>()
                .human_chat
                .note_direct(self.rooms.keys().cloned().collect());
        }
    }

    /// A new node starts empty: what waited for the old one is handed back.
    fn sync(&mut self, generation: u64) -> Vec<PendingDm> {
        if self.generation != generation {
            self.generation = generation;
            self.rooms.clear();
            self.tell();
            std::mem::take(&mut self.pending)
        } else {
            Vec::new()
        }
    }

    /// Whether anything waits for a conversation to open.
    fn waiting(&self) -> bool {
        !self.pending.is_empty()
    }

    /// When the first of what waits is no longer good to go out (ADR-019
    /// step 4): the run loop wakes then, and closes what is past — an ask
    /// is closed as soon as its caller stopped waiting, not ten minutes on.
    fn next_deadline(&self) -> Option<Instant> {
        self.pending.iter().map(|p| p.until).min()
    }

    /// The node says the conversation with `peer` is open under `room`:
    /// it is remembered, and what waited for it goes out now.
    fn ready(&mut self, peer: &str, room: &str) -> Vec<(String, String)> {
        self.rooms.insert(peer.to_owned(), room.to_owned());
        self.tell();
        let waiting = std::mem::take(&mut self.pending);
        let (now, later): (Vec<_>, Vec<_>) = waiting.into_iter().partition(|p| p.peer == peer);
        self.pending = later;
        now.into_iter().map(|p| (room.to_owned(), p.body)).collect()
    }

    /// What waited too long for a conversation that never opened — taken
    /// out, each once.
    fn expired(&mut self) -> Vec<PendingDm> {
        let now = Instant::now();
        let (gone, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|p| p.until <= now);
        self.pending = rest;
        gone
    }

    /// 0.22.0: the conversation with `peer` is gone from the node — it was
    /// put out of the room ([`Ctrl::Evict`]) — so it is gone here: the
    /// service is told, and what waited for a conversation that will not
    /// open now is handed back once, to be closed and never sent.
    fn forget(&mut self, peer: &str) -> Vec<PendingDm> {
        self.rooms.remove(peer);
        self.tell();
        let (gone, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.pending)
            .into_iter()
            .partition(|pending| pending.peer == peer);
        self.pending = rest;
        gone
    }
}

/// ADR-019 step 3: what never goes out is closed in the conversation of
/// the machine it was for — nobody waits for ever for it — by the side that
/// sent it, in its own words. What carries nothing to close (an answer) is
/// simply dropped (a limit of the ADR).
fn close_one(app: &AppHandle, close: Option<DueClose>, why: NeverWhy) {
    let Some(what) = close else { return };
    let reason = never_sent_words(&what, why);
    let app = app.clone();
    tokio::task::spawn_blocking(move || match &what {
        DueClose::AgentAsk { key, call } => crate::agent_dm::not_sent(&app, key, call, reason),
        DueClose::PersonLine { key, call } => crate::human_dm::not_sent(&app, key, call, reason),
    });
}

/// Every one of what never went out, each in its own conversation's words.
fn close_never_sent(app: &AppHandle, gone: impl IntoIterator<Item = PendingDm>, why: NeverWhy) {
    for gone in gone {
        close_one(app, gone.close, why);
    }
}

/// What waited for its conversation longer than it was good to is closed:
/// it never goes out that late.
fn close_expired(app: &AppHandle, dm: &mut DmChannels) {
    close_never_sent(app, dm.expired(), NeverWhy::NoConversation);
}

/// Managed state: the control channel to the node thread (None until
/// [`spawn`] runs) plus the mirrored room state the commands read.
pub struct HumanChatService {
    ctrl: Mutex<Option<mpsc::UnboundedSender<Ctrl>>>,
    state: Mutex<HumanRoomState>,
    /// ADR-019 step 4: the chat identities whose direct conversation is open
    /// with the current node (see [`DmChannels::ready`]) — its key is
    /// known. Says nothing of whether the party is connected now.
    direct: Mutex<Vec<String>>,
    /// 0.23.0: the chat identities CONNECTED to the current node right now,
    /// as its own events last said. Over a connection a frame goes straight
    /// to its party; without one it travels through the site's mailbox.
    connected: Mutex<Vec<String>>,
}

impl Default for HumanChatService {
    fn default() -> Self {
        Self {
            ctrl: Mutex::new(None),
            state: Mutex::new(HumanRoomState::default()),
            direct: Mutex::new(Vec::new()),
            connected: Mutex::new(Vec::new()),
        }
    }
}

impl HumanChatService {
    /// Send a control request to the node thread. Errors when the runtime
    /// is absent (before [`spawn`]) or the thread has exited.
    pub(crate) fn send(&self, ctrl: Ctrl) -> Result<(), String> {
        let guard = self.ctrl.lock().expect("human-chat ctrl");
        let tx = guard
            .as_ref()
            .ok_or_else(|| "human chat is not running yet".to_owned())?;
        tx.send(ctrl).map_err(|_| "human chat stopped".to_owned())
    }

    /// The current mirrored state (pull; the `human-chat://state` push
    /// mirrors it).
    pub fn current(&self) -> HumanRoomState {
        self.state.lock().expect("human-chat state").clone()
    }

    /// Replace the mirror (node thread only).
    fn set_state(&self, next: HumanRoomState) {
        *self.state.lock().expect("human-chat state") = next;
    }

    /// ADR-019 step 4: the direct conversations that are open now, as the
    /// run loop last said (run loop only).
    fn note_direct(&self, peers: Vec<String>) {
        *self
            .direct
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = peers;
    }

    /// ADR-019 step 4 (a security review finding): is the direct
    /// conversation with the chat identity `peer` open with this machine's
    /// chat node? Over a live session, an ask goes by the room's chat only to
    /// a conversation that is open — one that has to open first would hold it
    /// until its window ends — else the session carries it at once
    /// (`agent_dm::by_the_chat`).
    pub(crate) fn direct_open(&self, peer: &str) -> bool {
        self.direct
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|open| open == peer)
    }

    /// 0.23.0: the node said that its connection with the chat identity
    /// `peer` opened, or closed (run loop only — the node's own
    /// `ConnectionStateChanged`).
    fn note_connected(&self, peer: String, on: bool) {
        let mut connected = self
            .connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        connected.retain(|held| held != &peer);
        if on {
            connected.push(peer);
        }
    }

    /// 0.23.0: a new node is up — it holds no connection yet (run loop
    /// only).
    fn forget_connected(&self) {
        self.connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
    }

    /// 0.23.0: is the chat identity `peer` connected to this machine's chat
    /// node RIGHT NOW — so that what is sent to it goes straight there and
    /// through nobody's mailbox? What the run loop was last told; nothing is
    /// asked of the node. (A direct conversation whose key is known
    /// ([`Self::direct_open`]) may be had with a party that is not
    /// connected.)
    pub(crate) fn is_connected(&self, peer: &str) -> bool {
        self.connected
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .any(|held| held == peer)
    }
}

/// Apply + emit a state snapshot: the mirror is updated under its lock, the
/// emit happens outside it (the swarm.rs `apply_state` discipline).
fn push_state(app: &AppHandle, next: HumanRoomState) {
    app.state::<AppServices>()
        .human_chat
        .set_state(next.clone());
    let _ = app.emit(events::HUMAN_ROOM_STATE, next);
}

// ---------------------------------------------------------------------------
// Commands (sync; no network I/O on the WebView dispatch thread)
// ---------------------------------------------------------------------------

type CmdResult<T> = Result<T, String>;

/// Current human-chat room state (pull; the `human-chat://state` push
/// mirrors it). ADR-020: the room is the account's own — it is set from the
/// moment of the sign-in, and nobody joins it by hand.
#[tauri::command]
pub fn rooms_state(app: AppHandle) -> CmdResult<HumanRoomState> {
    let mut state = app.state::<AppServices>().human_chat.current();
    state.room_set = crate::swarm::saved_account_key().is_some();
    Ok(state)
}

/// Send a text message to the joined room. Errors before join. A line is
/// text — which, since 2026-12-22, includes a small file or a picture in
/// Only Humans' text convention (`chat_files`); nothing here reads it.
#[tauri::command]
pub fn rooms_send(app: AppHandle, text: String) -> CmdResult<()> {
    let text = text.trim().to_owned();
    if text.is_empty() {
        return Err("nothing to send".to_owned());
    }
    let services = app.state::<AppServices>();
    if !services.human_chat.current().joined {
        return Err("join a room first".to_owned());
    }
    // A line the account server's mailbox cannot take would be retried
    // there for good, behind the lines batched with it — so it is refused
    // here, before anything is sealed (`chat_files`, the size guard).
    if !crate::chat_files::body_fits(text.len()) {
        return Err(crate::chat_files::TOO_LARGE.to_owned());
    }
    services.human_chat.send(Ctrl::Send { text })
}

/// Rotate the room key (host only — the node refuses for guests and logs
/// why). Errors before join.
#[tauri::command]
pub fn rooms_rotate(app: AppHandle) -> CmdResult<()> {
    let services = app.state::<AppServices>();
    if !services.human_chat.current().joined {
        return Err("join a room first".to_owned());
    }
    services.human_chat.send(Ctrl::Rotate)
}

/// ADR-019 (2026-11-30): the account ended for this machine (sign-out, a
/// move, the tracker saying so) — the room is the account's, so its chat
/// ends too. The node is torn down; a sign-in starts it again
/// ([`join_account_room`]).
pub(crate) fn suspend_room(app: &AppHandle) {
    let _ = app.state::<AppServices>().human_chat.send(Ctrl::Leave);
}

/// ADR-019 (2026-11-30): is the chat waiting for the account server to take
/// the room (`status: "deferred"`)? The heartbeat loop asks before it sends
/// the join again.
pub(crate) fn room_is_deferred(app: &AppHandle) -> bool {
    app.state::<AppServices>().human_chat.current().status == "deferred"
}

/// Start (or restart) the account's chat: the node thread joins the one room
/// there is under the account key of the saved session. Sent by the sign-in,
/// and by the heartbeat loop once the server has taken a room it had to
/// wait for.
pub(crate) fn join_account_room(app: &AppHandle) {
    let _ = app.state::<AppServices>().human_chat.send(Ctrl::Join);
}

/// 2026-12-20: the name this machine goes by in the chat — the account
/// server's word for it, which every machine's list reads there, else the
/// name it keeps for itself.
pub(crate) fn chat_name(app: &AppHandle) -> String {
    let services = app.state::<AppServices>();
    let local = {
        let store = services.store.lock().expect("store");
        crate::commands::display_name(store.settings())
    };
    let on_server = services
        .account_directory
        .machines()
        .iter()
        .find(|machine| machine.is_self)
        .and_then(|machine| machine.label.clone());
    crate::swarm::shown_name(&local, on_server.as_deref())
}

/// 2026-12-20: the chat goes by `name` ([`chat_name`]). A node that is up
/// under another name starts again under it ([`Ctrl::Rename`]).
pub(crate) fn rename_node(app: &AppHandle, name: &str) {
    let _ = app
        .state::<AppServices>()
        .human_chat
        .send(Ctrl::Rename(name.to_owned()));
}

/// 0.22.0 (the website client): `peer` (a chat identity) is no longer one
/// of the room's — the account's list does not name it any more
/// ([`crate::account_directory::AccountDirectory::take_evicted`]). The node
/// drops its seat, shows no more of its room frames, forgets its direct
/// conversations and mails it nothing more — and never a Leave in its name:
/// a browser retires its room key when it is unseated, so a Leave would
/// only kill a conversation it may open again. A Join the gate lets through
/// seats it again. Sent by the heartbeat after each read of the list.
pub(crate) fn evict(app: &AppHandle, peer: &str) {
    let _ = app.state::<AppServices>().human_chat.send(Ctrl::Evict {
        peer: peer.to_owned(),
    });
}

/// 0.22.0: the account's list was read or dropped — what the node HELD for
/// a sender its gate did not admit goes through the gate again, so a
/// browser the list has caught up with has its first line now instead of
/// losing it. Nothing to do while nothing is held. Sent by the heartbeat
/// after every read of the list.
pub(crate) fn recheck(app: &AppHandle) {
    let _ = app.state::<AppServices>().human_chat.send(Ctrl::Recheck);
}

/// 0.22.0 (a review's finding): the account's list was read — the chat node
/// asks its gate of every member it has and puts out each one the gate does
/// not admit ([`Ctrl::Reconcile`]). A node is built from the saved
/// contacts, and a contact may be a browser the account put out while this
/// computer was off, or before a restart: no change of the list told this
/// process of it. Only off a list that is the node's own room and young
/// enough that the gate seats a browser ([`the_list_speaks_of`]) — an
/// unread or an empty list, one of another room, or one nobody could
/// re-read for ten minutes, names nobody to put out. The node thread asks
/// the node off the first read that comes once the node has been up
/// [`RECONCILE_NODE_AGE`], never off a read from the node's own start, and
/// once per node ([`reconcile_is_due`]). Sent by the heartbeat after every
/// read.
pub(crate) fn reconcile(app: &AppHandle) {
    let services = app.state::<AppServices>();
    let room = services.human_chat.current().room_id;
    if !the_list_speaks_of(room.as_deref(), &services.account_directory) {
        return;
    }
    let _ = services.human_chat.send(Ctrl::Reconcile);
}

/// [`reconcile`]'s rule, as a function: may the account's list be asked
/// about the members of the node of `room`? Only a list that is `room`'s by
/// the account server's own word ([`AccountDirectory::room`]) AND young
/// enough that the gate still seats a browser
/// ([`AccountDirectory::browsers_admitted`]: read inside ten minutes by
/// this computer's clock — which says a list was read since it was last
/// cleared, its age counting from that read alone). An unread or an empty
/// list, or one of another room, names nobody OF THAT ROOM: asked off
/// either, the node would put out every member but the host. And a list
/// nobody could re-read for ten minutes — an outage of the account server
/// — names no browser, though it still names the machines: a node that came
/// up late in the outage, asked off it, put out every browser of the room
/// (a review's finding), and one put out does not sit down again while its
/// target is unchanged.
fn the_list_speaks_of(room: Option<&str>, directory: &AccountDirectory) -> bool {
    directory.browsers_admitted() && room.is_some() && directory.room().as_deref() == room
}

/// 0.22.0 (two reviews' findings): how long a node must be up before it is
/// asked about its members ([`reconcile_is_due`]). The ask is only as good
/// as the account's list it reads, and for a few seconds after a machine's
/// app starts that list says no chat identity of its own: the shell says
/// the identity only once its chat node is up, and the server clears the
/// field on any heartbeat that leaves it out. Asked off a list read inside
/// that window, a node puts the starting machine out of its room. Counting
/// reads did not stay out of it — the reads there are the node start's own
/// wake-ups (putting the old node away wakes one, announcing the new one
/// wakes another), so the ask went a second or two after the node was up,
/// off a list read at its start — and the ORDER of two starts then decided
/// who stayed. When two computers' nodes come up within a second or two of
/// each other, as they do in a fleet-wide app restart, the earlier one's
/// Join is seated first and then put out, for the list does not carry its
/// republished identity yet — and nothing seats it again until ITS node
/// restarts. So the node's AGE is what is waited for. Every machine that
/// started alongside it republishes its identity within seconds of its own
/// node, and the ask comes a whole minute after this node came up — off
/// the first read of the list after that: the minute holds the two
/// instants, the starts and the ask, far enough apart that one no longer
/// lands on the other. The cost: a browser the account put out while this
/// computer was off stays seated about a minute longer than it did — the
/// accepted cost.
const RECONCILE_NODE_AGE: Duration = Duration::from_secs(60);

/// [`RECONCILE_NODE_AGE`]'s rule, as a function: may the node that came up
/// at `node_up_at` be asked about its members at `now`? Only a node that
/// is up (`None`: none is), has been up for [`RECONCILE_NODE_AGE`], and was
/// not asked yet (`reconciled` — once per node). Whether the list itself
/// may be asked is [`the_list_speaks_of`]'s to say.
fn reconcile_is_due(
    node_up_at: Option<tokio::time::Instant>,
    now: tokio::time::Instant,
    reconciled: bool,
) -> bool {
    !reconciled
        && node_up_at.is_some_and(|up| now.saturating_duration_since(up) >= RECONCILE_NODE_AGE)
}

// ---------------------------------------------------------------------------
// Background thread (mcp.rs precedent: named thread + dedicated runtime)
// ---------------------------------------------------------------------------

/// Spawn the human-chat node thread and, for a machine that is signed in,
/// start the account's chat. Idempotent-ish: called once from setup; a
/// second call would replace the control channel (the old thread exits when
/// its receiver drops).
pub fn spawn(app: AppHandle) {
    // ADR-019 step 3: a chat identity saved by an earlier run is not said
    // until this run's chat node is up and has proven it.
    crate::agent_dm::node_gone(&app);
    let (ctrl_tx, ctrl_rx) = mpsc::unbounded_channel::<Ctrl>();
    *app.state::<AppServices>()
        .human_chat
        .ctrl
        .lock()
        .expect("human-chat ctrl") = Some(ctrl_tx);

    let handle = app.clone();
    std::thread::Builder::new()
        .name("human-chat".into())
        .spawn(move || {
            let rt = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .expect("human-chat tokio runtime");
            rt.block_on(run_loop(handle, ctrl_rx));
        })
        .expect("spawn human-chat thread");

    // The chat of a machine that is signed in starts with the app (the
    // swarm spawn_startup precedent); nobody signed in — the sign-in starts
    // it. Only a credential store that SAYS "no session" keeps this quiet:
    // one that could not answer is not "signed out", so the join goes out
    // anyway and the node thread looks again (it retries by itself).
    if crate::swarm::session_saved() != Some(false) {
        join_account_room(&app);
    }
}

/// The wait of the run loop's "look at the server again" branch (ADR-019):
/// until `at`, or ready at once when there is none — the branch's own
/// precondition keeps that case from ever being polled. `select!` builds
/// EVERY branch's future before it looks at any precondition, so the
/// deadline must not be unwrapped in the branch itself (that killed this
/// thread on every start, once).
fn recheck_sleep(at: Option<tokio::time::Instant>) -> tokio::time::Sleep {
    tokio::time::sleep_until(at.unwrap_or_else(tokio::time::Instant::now))
}

/// The same for the first direct message that stops being good to go out
/// ([`DmChannels::next_deadline`]; ready at once when nothing waits, and the
/// branch's precondition keeps that from ever being polled).
fn pending_sleep(at: Option<Instant>) -> tokio::time::Sleep {
    tokio::time::sleep_until(
        at.map_or_else(tokio::time::Instant::now, tokio::time::Instant::from_std),
    )
}

/// The node thread's run loop: owns the current node + its event forwarder,
/// pumps control requests out and translated node events in. A generation
/// counter tags every forwarded event so a torn-down node's late events can
/// never clobber a newer room's state (the swarm cycle discipline).
async fn run_loop(app: AppHandle, mut ctrl_rx: mpsc::UnboundedReceiver<Ctrl>) {
    let (event_tx, mut event_rx) = mpsc::unbounded_channel::<(u64, NodeEvent)>();
    let mut node: Option<NodeHandle> = None;
    // 2026-12-20: the name the node that is up joined under.
    let mut node_name: Option<String> = None;
    let mut forward: Option<JoinHandle<()>> = None;
    let mut generation: u64 = 0;
    // 0.22.0: whether the current node was asked about its members yet
    // ([`Ctrl::Reconcile`]) — once per node.
    let mut reconciled = false;
    // 0.22.0: when the current node came up. The ask waits for the node's
    // age, not for a number of reads ([`RECONCILE_NODE_AGE`]). None while
    // no node is up.
    let mut node_up_at: Option<tokio::time::Instant> = None;
    let mut snap = HumanRoomState::default();
    // ADR-019: when to look again at a server that has no chat hub.
    let mut hub_recheck_at: Option<tokio::time::Instant> = None;
    // ADR-020: when to start the chat again after an attempt that failed,
    // and how long the wait after the next one is.
    let mut retry_at: Option<tokio::time::Instant> = None;
    let mut retry_wait = CHAT_RETRY_FIRST;
    // ADR-019 step 3: the direct conversations of the current node — told
    // to the service as they open (step 4).
    let mut dm = DmChannels {
        told: Some(app.clone()),
        ..DmChannels::default()
    };

    'run: loop {
        tokio::select! {
            _ = recheck_sleep(hub_recheck_at), if hub_recheck_at.is_some() => {
                // The join arm looks at the server again. The room is the
                // account's own (ADR-020), so there is nothing to re-read
                // first; a leave clears the recheck, so this never runs for
                // an account that ended.
                hub_recheck_at = None;
                join_account_room(&app);
            }
            _ = recheck_sleep(retry_at), if retry_at.is_some() => {
                // ADR-020: the last attempt failed — the chat is started
                // again by itself (nobody can join it by hand). Only while a
                // session is still saved here, or the credential store cannot
                // say: a sign-out ended the account meanwhile.
                retry_at = None;
                if crate::swarm::session_saved() != Some(false) {
                    join_account_room(&app);
                }
            }
            _ = pending_sleep(dm.next_deadline()), if dm.waiting() => {
                // ADR-019 step 4: an ask whose caller stopped waiting, and
                // whose conversation never opened, is closed now — it never
                // goes out that late.
                close_expired(&app, &mut dm);
            }
            ctrl = ctrl_rx.recv() => {
                let Some(ctrl) = ctrl else { break };
                match ctrl {
                    Ctrl::Join => {
                        // A new attempt — the sign-in's, the heartbeat's or
                        // this loop's own retry: no other retry is pending.
                        retry_at = None;
                        teardown(&app, &mut node, &mut forward).await;
                        node_name = None;
                        // ADR-019 step 3: this machine's chat node is gone until a new one is up.
                        crate::agent_dm::node_gone(&app);
                        generation += 1;
                        reconciled = false;
                        node_up_at = None;
                        // What waited for the old node never goes out: said
                        // so at once, where it was typed — not at the next
                        // event of the new one.
                        close_never_sent(&app, dm.sync(generation), NeverWhy::ChatRestarted);
                        // ADR-019 (2026-11-30): the room is the account's — the
                        // word is stretched with the account key of the saved
                        // session. Without one (the account ended) there is no
                        // room; the sign-in sends this join again.
                        let Some(account_key) = crate::swarm::saved_account_key() else {
                            snap = HumanRoomState {
                                joined: false,
                                status: "failed".to_owned(),
                                error: Some("Sign in again to use chat.".to_owned()),
                                ..HumanRoomState::default()
                            };
                            push_state(&app, snap.clone());
                            // ADR-020: a credential store that could not say is
                            // not "signed out" — one more attempt follows,
                            // further out each time. One that says there is no
                            // session (or none with a key) is answered: the
                            // sign-in sends the next join.
                            if crate::swarm::session_saved().is_none() {
                                retry_at = Some(tokio::time::Instant::now() + retry_wait);
                                retry_wait = next_retry_wait(retry_wait);
                            }
                            continue 'run;
                        };
                        // Said at once, before the id is derived (one
                        // Argon2id): "not in a room" must not show in between.
                        snap = HumanRoomState {
                            joined: true,
                            room_set: true,
                            status: "connecting".to_owned(),
                            ..HumanRoomState::default()
                        };
                        push_state(&app, snap.clone());
                        // The id follows from the account key alone — known
                        // before, and independently of, the chat node (which
                        // needs the server's chat hub).
                        let key_for_id = account_key;
                        let room_id = tokio::task::spawn_blocking(move || account_room_id(&key_for_id))
                            .await
                            .unwrap_or_default();
                        snap.room_id = (!room_id.is_empty()).then_some(room_id);
                        // ADR-019 (2026-11-30): the hub answers a room only to a
                        // machine the account server has in it, and the server
                        // takes at most ten room moves an hour. So the room is
                        // reported first, and the node starts only once it is
                        // taken. A server that does not say — one before the
                        // limit, or one that could not be asked — counts as
                        // taken (the node finds the hub again by itself). When
                        // the move waits, the heartbeat loop's next answer that
                        // says "taken" sends this join again (its Keep arm).
                        let room_to_report = snap.room_id.clone().unwrap_or_default();
                        let app_for_report = app.clone();
                        let key_for_report = account_key;
                        let reported = tokio::task::spawn_blocking(move || {
                            crate::swarm::report_room(&app_for_report, &room_to_report, &key_for_report)
                        })
                        .await
                        .unwrap_or(crate::swarm::RoomReport::Unknown);
                        // The account changed under this join: no node under the
                        // old account's key (the sign-in sends this join again).
                        if reported == crate::swarm::RoomReport::Changed {
                            eprintln!("[chat] the account changed under this join — no node");
                            snap.joined = false;
                            crate::agent_dm::node_gone(&app); // ADR-019 step 3: no chat node now
                            snap.status = "failed".to_owned();
                            snap.error =
                                Some("The account changed — sign in again to use chat.".to_owned());
                            push_state(&app, snap.clone());
                            continue 'run;
                        }
                        if reported == crate::swarm::RoomReport::NotTaken {
                            eprintln!(
                                "[chat] the account server did not take this room yet — the chat starts when it does"
                            );
                            crate::agent_dm::node_gone(&app); // ADR-019 step 3: no chat node now
                            snap.status = "deferred".to_owned();
                            push_state(&app, snap.clone());
                            continue 'run;
                        }
                        push_state(&app, snap.clone());
                        // ADR-019: a server without the chat hub says so
                        // here, at once — and no node is started for it (see
                        // [`HubProbe`]).
                        let probe = {
                            let (base, room) = (
                                crate::swarm::tracker_url(),
                                snap.room_id.clone().unwrap_or_default(),
                            );
                            tokio::task::spawn_blocking(move || probe_hub(&base, &room)).await
                        }
                        .unwrap_or(HubProbe::Available);
                        if probe == HubProbe::NotConfigured {
                            hub_recheck_at = Some(tokio::time::Instant::now() + HUB_RECHECK);
                            crate::agent_dm::node_gone(&app); // ADR-019 step 3: no chat node now
                            snap.status = "unavailable".to_owned();
                            push_state(&app, snap.clone());
                            continue 'run;
                        }
                        hub_recheck_at = None;
                        let room_for_node = snap.room_id.clone().unwrap_or_default();
                        // 2026-12-20: the name this node shares — the account
                        // server's word for this machine, else its own.
                        let name_for_node = chat_name(&app);
                        match spawn_node(
                            &app,
                            &name_for_node,
                            &account_key,
                            &room_for_node,
                            generation,
                            &event_tx,
                        )
                        .await
                        {
                            Ok((handle, fwd)) => {
                                snap.my_peer = Some(handle.peer_id.to_string());
                                // ADR-019 step 3: the machines of the room
                                // address this node by its identity.
                                crate::agent_dm::announce(&app, &handle.peer_id.to_string());
                                // 0.23.0: a new node holds no connection yet.
                                app.state::<AppServices>()
                                    .human_chat
                                    .forget_connected();
                                node = Some(handle);
                                node_name = Some(name_for_node);
                                forward = Some(fwd);
                                push_state(&app, snap.clone());
                                // 0.22.0 (two reviews' findings): the node
                                // was built from the saved contacts — but it
                                // is NOT asked about its members here, nor
                                // off the reads right after: those are this
                                // start's own wake-ups, and the list they
                                // read may carry no chat identity of a
                                // machine that started at the same moment
                                // ([`RECONCILE_NODE_AGE`]). [`Ctrl::Reconcile`]
                                // asks once the node has been up a minute,
                                // and only once.
                                reconciled = false;
                                node_up_at = Some(tokio::time::Instant::now());
                                // The chat is up: a later failure starts from
                                // the first wait again.
                                retry_wait = CHAT_RETRY_FIRST;
                            }
                            Err(reason) => {
                                snap.joined = false;
                                crate::agent_dm::node_gone(&app); // ADR-019 step 3: no chat node now
                                snap.status = "failed".to_owned();
                                snap.error = Some(reason);
                                push_state(&app, snap.clone());
                                // ADR-020: nobody can join by hand — the chat
                                // is started again by itself, further out each
                                // time.
                                eprintln!("[chat] the chat node could not start — tried again by itself");
                                retry_at = Some(tokio::time::Instant::now() + retry_wait);
                                retry_wait = next_retry_wait(retry_wait);
                            }
                        }
                    }
                    Ctrl::AgentDm {
                        peer,
                        body,
                        ask,
                        wait,
                    } => {
                        // ADR-019 step 3: a direct message to a machine's
                        // agent. The invite goes first EVERY time — it is
                        // idempotent, and a machine that restarted then
                        // holds the key before the frame arrives.
                        let Some(handle) = &node else {
                            eprintln!("[agent-dm] no chat node is running — not sent");
                            close_one(
                                &app,
                                ask.map(|(key, call)| DueClose::AgentAsk { key, call }),
                                NeverWhy::NoChat,
                            );
                            continue 'run;
                        };
                        dm_out(
                            &app,
                            handle,
                            &mut dm,
                            generation,
                            OutDm {
                                peer,
                                body,
                                close: ask
                                    .map(|(key, call)| DueClose::AgentAsk { key, call }),
                                wait,
                            },
                        )
                        .await;
                    }
                    Ctrl::HumanDm {
                        peer,
                        body,
                        line,
                        wait,
                    } => {
                        // 2026-12-26 (the owner): a person's direct line —
                        // the private chat, out the same way an ask goes:
                        // the invite, the frame when the conversation is
                        // open, and the honest close in the conversation,
                        // the private chat's own words, when neither
                        // happened while the line was good to wait.
                        let Some(handle) = &node else {
                            eprintln!("[human-dm] no chat node is running — not sent");
                            close_one(
                                &app,
                                Some(DueClose::PersonLine {
                                    key: line.0,
                                    call: line.1,
                                }),
                                NeverWhy::NoChat,
                            );
                            continue 'run;
                        };
                        dm_out(
                            &app,
                            handle,
                            &mut dm,
                            generation,
                            OutDm {
                                peer,
                                body,
                                close: Some(DueClose::PersonLine {
                                    key: line.0,
                                    call: line.1,
                                }),
                                wait,
                            },
                        )
                        .await;
                    }
                    Ctrl::Send { text } => {
                        if let Some(handle) = &node {
                            // ADR-019 step 3: the ROOM's id, never whatever a
                            // direct conversation might have left in the state.
                            let room = snap.room_id.clone().unwrap_or_default();
                            let _ = handle
                                .cmd_tx
                                .send(Command::SendMessage { room, text })
                                .await;
                        }
                    }
                    Ctrl::Rotate => {
                        if let Some(handle) = &node {
                            let _ = handle.cmd_tx.send(Command::Rotate).await;
                        }
                    }
                    Ctrl::Leave => {
                        teardown(&app, &mut node, &mut forward).await;
                        // A torn-down node's late events are dropped by
                        // generation: this arm must move it too, or a late
                        // event of the room would be read as a direct
                        // message (review).
                        generation += 1;
                        // This machine left the room's chat: what waited for
                        // a conversation never goes out — said so at once, in
                        // its own words (a review note of step 4: it was said
                        // ten minutes later, as "not reached").
                        close_never_sent(&app, dm.sync(generation), NeverWhy::Left);
                        // ADR-019 step 3: this machine's chat node is gone until a new one is up.
                        crate::agent_dm::node_gone(&app);
                        hub_recheck_at = None;
                        // ADR-020: the account ended — nothing is started again
                        // until a sign-in says so.
                        retry_at = None;
                        retry_wait = CHAT_RETRY_FIRST;
                        snap = HumanRoomState::default();
                        push_state(&app, snap.clone());
                    }
                    Ctrl::Rename(name) => {
                        // Only a chat that is up under another name takes
                        // the name now. One that is not — nobody signed in,
                        // no hub, a failure being retried — reads it when it
                        // next starts.
                        if node.is_some() && node_name.as_deref() != Some(name.as_str()) {
                            join_account_room(&app);
                        }
                    }
                    Ctrl::Evict { peer } => {
                        // 0.22.0: no longer one of the room's. The node puts
                        // it out and forgets its conversations with it; what
                        // waited HERE for one to open never goes out now —
                        // closed at once, where it was typed, and not ten
                        // minutes on.
                        close_never_sent(&app, dm.forget(&peer), NeverWhy::NoConversation);
                        if let Some(handle) = &node {
                            let _ = handle.cmd_tx.send(Command::Evict { peer }).await;
                        }
                    }
                    Ctrl::Recheck => {
                        // 0.22.0: the account's list was read again — the
                        // node asks its gate of each sender it held a direct
                        // message for, and handles what it may.
                        if let Some(handle) = &node {
                            let _ = handle.cmd_tx.send(Command::Recheck).await;
                        }
                    }
                    Ctrl::Reconcile => {
                        // 0.22.0 (two reviews' findings): the account's list
                        // was read — the node asks its gate of every member
                        // it has, and puts out each one the gate does not
                        // admit (a node is built from the saved contacts, and
                        // a contact may be one the account put out while
                        // this computer was off, or before a restart). This
                        // comes after every read, and the first one after
                        // the node has been up a minute carries the ask
                        // ([`reconcile_is_due`]) — never a read from the
                        // node's own start, when a machine starting at the
                        // same moment says no chat identity yet. Once per
                        // node, and only off a list that speaks of the
                        // node's room.
                        if let Some(handle) = &node
                            && reconcile_is_due(
                                node_up_at,
                                tokio::time::Instant::now(),
                                reconciled,
                            )
                            && the_list_speaks_of(
                                snap.room_id.as_deref(),
                                &app.state::<AppServices>().account_directory,
                            )
                        {
                            reconciled = true;
                            let _ = handle.cmd_tx.send(Command::Reconcile).await;
                        }
                    }
                }
            }
            ev = event_rx.recv() => {
                let Some((g, ev)) = ev else { continue };
                if g != generation {
                    continue; // a torn-down node's late event — drop it
                }
                // ADR-019 step 3: a direct conversation that just opened
                // sends what waited for it.
                for (room, text) in translate(&app, &mut snap, &mut dm, g, ev) {
                    if let Some(handle) = &node {
                        let _ = handle
                            .cmd_tx
                            .send(Command::SendMessage { room, text })
                            .await;
                    }
                }
            }
        }
    }
}

/// Stop the current node (best-effort graceful Shutdown so it drops its
/// presence token) and abort its event forwarder. 0.23.0: a node that is
/// gone holds no connection — whoever was connected to the old one is
/// nobody's now ([`HumanChatService::is_connected`]), whether a new one
/// comes or none does.
async fn teardown(
    app: &AppHandle,
    node: &mut Option<NodeHandle>,
    forward: &mut Option<JoinHandle<()>>,
) {
    if let Some(handle) = node.take() {
        let _ = handle.cmd_tx.send(Command::Shutdown).await;
    }
    if let Some(fwd) = forward.take() {
        fwd.abort();
    }
    app.state::<AppServices>().human_chat.forget_connected();
}

/// One direct message on its way out, either kind: to which chat identity,
/// what body, what closes in its conversation when it never goes out, and
/// how long it may wait for that conversation to open.
struct OutDm {
    peer: String,
    body: String,
    close: Option<DueClose>,
    wait: Duration,
}

/// The way out of a direct message, either kind (ADR-019 step 3; the
/// private chat, 2026-12-26): the invite to that chat identity first —
/// every time, it is idempotent — then the frame when the conversation is
/// open; what is not out by its wait's end waits in [`DmChannels`] and is
/// closed in its conversation by the side that sent it.
async fn dm_out(
    app: &AppHandle,
    handle: &NodeHandle,
    dm: &mut DmChannels,
    generation: u64,
    out: OutDm,
) {
    close_never_sent(app, dm.sync(generation), NeverWhy::ChatRestarted);
    close_expired(app, dm);
    let _ = handle
        .cmd_tx
        .send(Command::OpenDm {
            peer: out.peer.clone(),
        })
        .await;
    match dm.rooms.get(&out.peer).cloned() {
        Some(room) => {
            let _ = handle
                .cmd_tx
                .send(Command::SendMessage {
                    room,
                    text: out.body,
                })
                .await;
        }
        None => dm.pending.push(PendingDm {
            peer: out.peer,
            body: out.body,
            close: out.close,
            until: until_from(out.wait),
        }),
    }
}

/// ADR-019: what the account server said about its chat hub when the room
/// was joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HubProbe {
    /// The hub is there — or something else answered: the chat node starts
    /// as it always did.
    Available,
    /// The server answered `503 hub storage not configured`: it has no chat
    /// hub. No node is started for it — it would retry its registration
    /// every two seconds for the rest of the run — and the room is looked
    /// at again later ([`HUB_RECHECK`]). The room itself stands: the
    /// machines are grouped by the account whatever the chat does.
    NotConfigured,
}

/// ADR-019 step 3: the node's log lines that start with this are about a
/// direct conversation, not about the room.
const NODE_LOG_NOT_OF_THE_ROOM: &str = "dm:";

/// How long to wait before looking again at a server that has no chat hub.
const HUB_RECHECK: Duration = Duration::from_secs(600);

/// ADR-020: how long the node thread waits before it starts the account's
/// chat again after an attempt that failed — nobody can join it by hand any
/// more, so a chat that could not start must recover by itself. The wait
/// doubles with each failure in a row, up to [`CHAT_RETRY_MAX`]; a chat that
/// comes up puts it back to the first wait.
const CHAT_RETRY_FIRST: Duration = Duration::from_secs(10);
const CHAT_RETRY_MAX: Duration = Duration::from_secs(5 * 60);

/// The wait after one more failed attempt ([`CHAT_RETRY_FIRST`], doubling,
/// never past [`CHAT_RETRY_MAX`]).
fn next_retry_wait(current: Duration) -> Duration {
    (current * 2).min(CHAT_RETRY_MAX)
}

/// [`HubProbe`] from the server's answer to `GET /api/hub/room/{id}`.
fn hub_probe(status: u16, body: &str) -> HubProbe {
    if status == 503 && body.contains("hub storage not configured") {
        HubProbe::NotConfigured
    } else {
        HubProbe::Available
    }
}

/// Ask the server's chat hub about the room once. A request that does not
/// arrive says nothing: the node starts.
fn probe_hub(hub_base: &str, room_id: &str) -> HubProbe {
    let agent = ureq::AgentBuilder::new()
        .timeout(Duration::from_secs(5))
        .build();
    let url = format!("{hub_base}/api/hub/room/{room_id}");
    let answer = agent.get(&url).call();
    let read = |resp: ureq::Response| {
        let mut body = String::new();
        let _ = resp.into_reader().take(4096).read_to_string(&mut body);
        body
    };
    match answer {
        Ok(resp) => hub_probe(200, &read(resp)),
        Err(ureq::Error::Status(status, resp)) => hub_probe(status, &read(resp)),
        Err(_) => HubProbe::Available,
    }
}

/// Spawn a node for the account's room and a forwarder that tags its events
/// with `generation`. The hub base is the app's tracker URL (the same
/// `DEEPFLUX_TRACKER_URL` mechanism swarm enrollment uses); the data dir is
/// `<app-data>/human-chat` so the identity + room store survive restarts.
/// `room_id` is the room the node is about (the id the account key gives):
/// the gate answers only for a list of that very room. `name` is the name
/// the node shares when it joins ([`chat_name`]) — read once, here.
async fn spawn_node(
    app: &AppHandle,
    name: &str,
    account_key: &[u8; 32],
    room_id: &str,
    generation: u64,
    event_tx: &mpsc::UnboundedSender<(u64, NodeEvent)>,
) -> Result<(NodeHandle, JoinHandle<()>), String> {
    let data_dir = app
        .path()
        .app_data_dir()
        .map_err(|e| e.to_string())?
        .join("human-chat");
    let username = name.to_owned();
    // ADR-019 (2026-11-30): what this node signs with — the account's device
    // and session, read once — and who may join it.
    let Some(credentials) = crate::swarm::NodeCredentials::node_credentials_now() else {
        return Err("Sign in again to use chat.".to_owned());
    };
    // The hub's room routes want the proof that this machine is signed in
    // (pin deviation #8).
    let signing = credentials.clone();
    let room_route_headers: onlyhumans_core::hub::RoomRouteHeaders =
        std::sync::Arc::new(move |method: &str, path: &str, body: &[u8]| {
            signing.room_headers(method, path, body)
        });
    let signing = credentials;
    let voucher_signer: onlyhumans_core::rooms::VoucherSigner =
        std::sync::Arc::new(move |room: &str, guest: &str, nonce: &[u8; 16]| {
            Some(signing.join_voucher(room, guest, nonce))
        });
    // A join is vouched by the account's device (pin deviation #9), and the
    // host lets a joiner in only on the account's word about THIS machine's
    // room: someone who merely knows a member's chat address learns nothing
    // about any room. Two ways in since 0.22.0 — a machine of the account,
    // by its device; a browser of the room, by its own chat key
    // ([`join_admitted`]). The list must BE this room's, by the account
    // server's own word — a list read for the previous room (one still in
    // flight, or one not yet replaced when a deferred move is taken)
    // vouches nobody, whenever it was read.
    let app_for_gate = app.clone();
    let room_for_gate = room_id.to_owned();
    let join_gate: onlyhumans_core::rooms::JoinGate =
        std::sync::Arc::new(move |device_key: &[u8; 32], guest: &str| {
            join_admitted(
                &app_for_gate.state::<AppServices>().account_directory,
                &room_for_gate,
                device_key,
                guest,
            )
        });
    // 0.22.0: what the node asks about the account's browsers. Each reads
    // the LIVE list on each call — nothing is read once at the start — and
    // each answers from a lock that is never held across I/O: the node asks
    // on its own task, and a hook must not block it.
    // 0.23.0: the node asks this ONE hook for ONE thing — how often to drain
    // the site's mailbox (net.rs, the room tick: every MAIL_FAST while it
    // answers yes, otherwise every MAIL_SLOW). So it answers yes for one
    // more reason than a listed browser being around: while this machine
    // waits for the answer to an ask it made TO A MACHINE IT IS NOT
    // CONNECTED TO. The machine that was asked then mails its progress
    // (agent_dm), and the mailbox keeps but its newest thirty-two items:
    // drained slowly, a long task's progress would push older mail out — an
    // answer among it. Over an open connection the progress comes straight,
    // the mailbox is not in its road, and the drain keeps its slow pace.
    let browser_around: net::BrowserAround = {
        let app = app.clone();
        std::sync::Arc::new(move || {
            let services = app.state::<AppServices>();
            crate::agent_dm::asks_outstanding(|peer| services.human_chat.is_connected(peer))
                || services.account_directory.any_browser_around()
        })
    };
    let mail_only_peer: net::MailOnlyPeer = {
        let app = app.clone();
        std::sync::Arc::new(move |peer: &str| {
            app.state::<AppServices>()
                .account_directory
                .browser_listed(peer)
        })
    };
    let peer_online: net::PeerOnline = {
        let app = app.clone();
        std::sync::Arc::new(move |peer: &str| {
            app.state::<AppServices>()
                .account_directory
                .peer_online(peer)
        })
    };
    let on_dm_held: DmHeld = {
        let (app, room) = (app.clone(), room_id.to_owned());
        std::sync::Arc::new(move |peer: &str| held_dm_wakes_the_list(&app, &room, peer))
    };
    let cfg = NodeConfig {
        data_dir,
        hub_base: Some(crate::swarm::tracker_url()),
        room_route_headers: Some(room_route_headers),
        join_gate: Some(join_gate),
        voucher_signer: Some(voucher_signer),
        username: Some(username),
        passcode: Some(ACCOUNT_ROOM_WORD.to_owned()),
        // ADR-019 (2026-11-30): the room is the account's — the word is
        // stretched with the account key, not with the build's public one
        // (pin deviation #7), so this is the same room the account
        // heartbeat names (`account_room_id`).
        gk: Some(*account_key),
        // ADR-019 step 3: only a chat identity the account server names as a
        // machine of this room — and that proves it is that machine's — may
        // talk to this node in a direct message; 0.22.0: or as a browser of
        // this room, proving the same.
        dm_gate: Some(crate::agent_dm::gate(app.clone(), room_id.to_owned())),
        browser_around: Some(browser_around),
        mail_only_peer: Some(mail_only_peer),
        peer_online: Some(peer_online),
        on_dm_held: Some(on_dm_held),
        ..NodeConfig::default()
    };
    let (node_tx, mut node_rx) = mpsc::unbounded_channel::<NodeEvent>();
    let handle = net::spawn(cfg, node_tx).await.map_err(|e| e.to_string())?;
    let fwd_tx = event_tx.clone();
    let fwd = tokio::spawn(async move {
        while let Some(ev) = node_rx.recv().await {
            if fwd_tx.send((generation, ev)).is_err() {
                break;
            }
        }
    });
    Ok((handle, fwd))
}

/// 0.22.0 (the website client): who may sit down in `room` — the join
/// gate's rule, as a function. `device_key` is the key behind a Join's
/// voucher and `guest` the chat identity the Join claims to be; the core
/// has already checked that key's signature over the join itself (room,
/// guest, nonce), and that the joiner IS that guest. Two ways in, each
/// bound to the guest it vouches:
///
/// - a MACHINE of the account, as ever (ADR-019, pin deviation #9): the
///   installation its account DEVICE key derives is in the list;
/// - a BROWSER of this room: its chat key IS its identity and vouches its
///   own Join — so the key must derive the very guest id the Join claims
///   ([`onlyhumans_core::identity::peer_id_of`]), and that guest must be a
///   listed browser of THIS room whose proof verifies
///   ([`AccountDirectory::talker_of_chat`]). The comparison is one the
///   source never made: without it a listed key could vouch a join under
///   another guest id.
///
/// The list must be this room's, by the account server's own word, for
/// both — a list read for the previous room vouches nobody, whenever it was
/// read — and a list nobody could re-read for ten minutes seats no browser.
/// Fail closed throughout.
fn join_admitted(
    directory: &AccountDirectory,
    room: &str,
    device_key: &[u8; 32],
    guest: &str,
) -> bool {
    directory.room().as_deref() == Some(room)
        && (directory
            .lookup(&modelswarm_identity::installation_id_for(device_key))
            .is_some()
            || (onlyhumans_core::identity::peer_id_of(device_key)
                .is_some_and(|peer| peer.to_string() == guest)
                && matches!(
                    directory.talker_of_chat(room, guest),
                    Some(Talker::Browser(_))
                )))
}

/// 0.22.0: how often a held direct message may wake the reading of the
/// account's list at the most — whatever comes, and from however many
/// senders: the read is a signed request to the account server, and a
/// sender the gates refuse can make the node hold one envelope after
/// another. Never two inside [`HELD_WAKE_EVERY`], and at most
/// [`HELD_WAKE_BURST`] in any [`HELD_WAKE_WINDOW`] (a review's finding:
/// twelve wakes a minute could be kept up for good by anyone holding the
/// account's key — on the plan that counts every request).
const HELD_WAKE_EVERY: Duration = Duration::from_secs(5);
const HELD_WAKE_WINDOW: Duration = Duration::from_secs(3 * 60);
const HELD_WAKE_BURST: usize = 3;

/// When held direct messages last woke the reading of the list — this
/// process's own clock, the ones inside [`HELD_WAKE_WINDOW`]. One chat node
/// runs at a time, so one memory serves.
static HELD_WOKE_AT: Mutex<Vec<Instant>> = Mutex::new(Vec::new());

/// [`held_dm_wakes_the_list`]'s rule, as a function: may the list be read
/// again now — the first wake at once, never two inside
/// [`HELD_WAKE_EVERY`], and never more than [`HELD_WAKE_BURST`] inside
/// [`HELD_WAKE_WINDOW`]. `recent` is when the last wakes went out, oldest
/// first; older than the window does not count.
fn held_wake_due(recent: &[Instant], now: Instant) -> bool {
    let recent: Vec<Instant> = recent
        .iter()
        .copied()
        .filter(|at| now.saturating_duration_since(*at) < HELD_WAKE_WINDOW)
        .collect();
    recent.len() < HELD_WAKE_BURST
        && recent
            .last()
            .is_none_or(|last| now.saturating_duration_since(*last) >= HELD_WAKE_EVERY)
}

/// 0.22.0 (the website client): the chat node HELD a direct message from
/// `peer` — an envelope of this pair's conversation whose sender the DM
/// gate did not admit, kept instead of dropped, so the first private line
/// of a browser that just sat down is not lost to a list a moment behind.
/// The sender is usually one the account's list has not caught up with
/// yet: the list is read again at once ([`crate::swarm::wake_heartbeat`])
/// — for a sender that is neither a listed machine nor a listed browser by
/// now, never two inside [`HELD_WAKE_EVERY`] and at most
/// [`HELD_WAKE_BURST`] in [`HELD_WAKE_WINDOW`]. Told on the node's own
/// task: it must not block, and it takes two locks that are never held
/// across anything.
fn held_dm_wakes_the_list(app: &AppHandle, room: &str, peer: &str) {
    if app
        .state::<AppServices>()
        .account_directory
        .talker_of_chat(room, peer)
        .is_some()
    {
        return; // listed by now — the gate read a list a moment older
    }
    let now = Instant::now();
    let mut woke = HELD_WOKE_AT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if !held_wake_due(&woke, now) {
        return;
    }
    woke.retain(|at| now.saturating_duration_since(*at) < HELD_WAKE_WINDOW);
    woke.push(now);
    drop(woke);
    crate::swarm::wake_heartbeat(app);
}

/// ADR-019 step 3 (the private chat, 2026-12-26): a direct message arrived —
/// its body's `kind` decides who reads it. A person's line goes to the
/// human side; anything else to the ask path's module, which drops what is
/// not its own. A build that knows one kind alone drops the other's lines
/// silently, on either side of this — the pin is in each module's tests.
fn dm_arrived(app: AppHandle, peer: String, body: String) {
    if crate::human_dm::is_ours(&body) {
        crate::human_dm::received(app, peer, body);
    } else {
        crate::agent_dm::received(app, peer, body);
    }
}

/// Translate one node event into the mirrored state + the Tauri events the
/// UI subscribes to. State-shaped events update the snapshot and push it;
/// messages and logs ride their own channels. ADR-019 step 3: what is not of
/// the room is a direct conversation — handed to [`crate::agent_dm`] — and
/// the return value is what may go out in a conversation that just opened.
fn translate(
    app: &AppHandle,
    snap: &mut HumanRoomState,
    dm: &mut DmChannels,
    generation: u64,
    ev: NodeEvent,
) -> Vec<(String, String)> {
    // ADR-019 step 3: an event of any room but THIS one is a direct
    // conversation with a machine's agent. It never touches the room's
    // state, and the human never sees it in the room.
    let is_dm = |room: &str| snap.room_id.as_deref() != Some(room);
    // ADR-019 step 3: a new node starts empty — what waited for the old one
    // never goes out, and is said so where it was typed.
    close_never_sent(app, dm.sync(generation), NeverWhy::ChatRestarted);
    match ev {
        NodeEvent::RoomReady {
            room,
            peer,
            we_are_host,
            epoch,
        } => {
            if is_dm(&room) {
                // What waited too long is closed first: it never goes out late.
                close_expired(app, dm);
                return dm.ready(&peer, &room);
            }
            snap.room = Some(room);
            snap.we_are_host = we_are_host;
            snap.epoch = epoch;
            snap.status = if we_are_host { "hosting" } else { "connected" }.to_owned();
            push_state(app, snap.clone());
            Vec::new()
        }
        NodeEvent::JoinStatus { status } => {
            snap.status = status;
            push_state(app, snap.clone());
            Vec::new()
        }
        NodeEvent::MembersChanged { room, members } => {
            if is_dm(&room) {
                return Vec::new();
            }
            snap.peers = members.into_iter().map(HumanMember::from).collect();
            push_state(app, snap.clone());
            Vec::new()
        }
        NodeEvent::Rotated { room, new_epoch } => {
            if is_dm(&room) {
                return Vec::new();
            }
            snap.epoch = new_epoch;
            push_state(app, snap.clone());
            Vec::new()
        }
        NodeEvent::Presence { linked, online } => {
            snap.presence_linked = linked;
            snap.online = online;
            push_state(app, snap.clone());
            Vec::new()
        }
        NodeEvent::Message {
            room,
            sender,
            body,
            epoch,
            via_site,
        } => {
            if is_dm(&room) {
                let app = app.clone();
                tokio::task::spawn_blocking(move || dm_arrived(app, sender, body));
                return Vec::new();
            }
            let mine = snap.my_peer.as_deref() == Some(sender.as_str());
            let _ = app.emit(
                events::HUMAN_ROOM_MESSAGE,
                HumanRoomMessage {
                    room,
                    sender,
                    body,
                    epoch,
                    mine,
                    via_site,
                },
            );
            Vec::new()
        }
        NodeEvent::MessagesCleared { room } => {
            if is_dm(&room) {
                return Vec::new();
            }
            // The node wiped history; tell the UI to drop its log.
            let _ = app.emit(
                events::HUMAN_ROOM_LOG,
                HumanRoomLog {
                    message: "history cleared".to_owned(),
                },
            );
            Vec::new()
        }
        NodeEvent::Log { message } => {
            // ADR-019 step 3: the node's lines about a direct conversation
            // are not the room's (they name a machine's conversation).
            if message.starts_with(NODE_LOG_NOT_OF_THE_ROOM) {
                return Vec::new();
            }
            let _ = app.emit(events::HUMAN_ROOM_LOG, HumanRoomLog { message });
            Vec::new()
        }
        // 0.23.0: WHO IS CONNECTED is what decides what may travel by mail
        // (agent_dm `send_progress`) and how fast the mailbox is drained
        // (`asks_outstanding`): the room's UI does not surface it, the chat
        // service remembers it.
        NodeEvent::ConnectionStateChanged { peer, connected } => {
            app.state::<AppServices>()
                .human_chat
                .note_connected(peer, connected);
            Vec::new()
        }
        // Listening is transport detail the room UI does not surface.
        NodeEvent::Listening { .. } => Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// ADR-019 step 3: what waits for a direct conversation goes out when it
    /// opens — unless it waited too long: then it is handed back once, to be
    /// closed, and never sent late. A new node hands back all of it. Step 4:
    /// an ask waits only as long as its caller does — never past the most.
    /// 2026-12-26: a person's private line waits the same way, and what
    /// closes it says which side sent it.
    #[test]
    fn a_direct_message_waits_for_its_conversation_only_so_long() {
        let fresh = |peer: &str, body: &str| PendingDm {
            peer: peer.to_owned(),
            body: body.to_owned(),
            close: Some(DueClose::AgentAsk {
                key: "11275e319b21a48c".to_owned(),
                call: "agentdm-1-0".to_owned(),
            }),
            until: until_from(DM_PENDING_MAX),
        };
        let late = |peer: &str, body: &str| PendingDm {
            until: Instant::now() - Duration::from_secs(1),
            ..fresh(peer, body)
        };
        let mut dm = DmChannels::default();
        assert!(dm.sync(7).is_empty(), "nothing waited for the node before");
        dm.pending.push(fresh("12D3KooWpal", "the ask"));
        dm.pending.push(fresh("12D3KooWother", "someone else's"));
        assert!(dm.expired().is_empty(), "nothing waited too long yet");
        // The conversation with pal opens: the ask goes out, the other
        // machine's keeps waiting.
        let out = dm.ready("12D3KooWpal", "abcd");
        assert_eq!(out, vec![("abcd".to_owned(), "the ask".to_owned())]);
        assert_eq!(dm.pending.len(), 1);
        assert_eq!(dm.pending[0].peer, "12D3KooWother");
        // The same conversation again: nothing is sent twice.
        assert!(dm.ready("12D3KooWpal", "abcd").is_empty());
        // What waited too long is handed back once — to be closed, never sent.
        dm.pending.push(late("12D3KooWother", "an hour ago"));
        let gone = dm.expired();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].body, "an hour ago");
        assert_eq!(
            gone[0].close,
            Some(DueClose::AgentAsk {
                key: "11275e319b21a48c".to_owned(),
                call: "agentdm-1-0".to_owned()
            })
        );
        assert_eq!(dm.pending.len(), 1);
        assert!(dm.expired().is_empty());
        // The node is replaced: what waited for it is handed back, and the
        // conversations it had opened are forgotten.
        dm.pending.push(fresh("12D3KooWpal", "a second ask"));
        assert_eq!(dm.rooms.len(), 1);
        let dropped = dm.sync(8);
        assert_eq!(dropped.len(), 2);
        assert!(dm.rooms.is_empty());
        assert!(dm.pending.is_empty());
        assert!(dm.sync(8).is_empty(), "only once");
    }

    /// 2026-12-26 (the private chat): a person's line waits for its
    /// conversation exactly as an ask does — handed back once when it
    /// waited too long, and closed as a PERSON's, so the private chat's
    /// pane hears it and no agent does. The words each side closes in are
    /// their own ([`never_sent_words`]); the machinery is the one
    /// channel's.
    #[test]
    fn a_persons_line_waits_like_an_ask_and_closes_as_the_persons() {
        let line = PendingDm {
            peer: "12D3KooWpal".to_owned(),
            body: "are you there".to_owned(),
            close: Some(DueClose::PersonLine {
                key: "11275e319b21a48c".to_owned(),
                call: "humandm-1760000000000-1".to_owned(),
            }),
            until: Instant::now() - Duration::from_secs(1),
        };
        let mut dm = DmChannels::default();
        dm.pending.push(line);
        let gone = dm.expired();
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].body, "are you there");
        assert_eq!(
            gone[0].close,
            Some(DueClose::PersonLine {
                key: "11275e319b21a48c".to_owned(),
                call: "humandm-1760000000000-1".to_owned()
            })
        );
        // The close of each kind says it in its own words — the person's
        // never the agent's, and neither the other's.
        let person = DueClose::PersonLine {
            key: "11275e319b21a48c".to_owned(),
            call: "humandm-1".to_owned(),
        };
        let ask = DueClose::AgentAsk {
            key: "11275e319b21a48c".to_owned(),
            call: "agentdm-1".to_owned(),
        };
        for why in [
            NeverWhy::NoConversation,
            NeverWhy::NoChat,
            NeverWhy::ChatRestarted,
            NeverWhy::Left,
        ] {
            let persons = never_sent_words(&person, why);
            let agents = never_sent_words(&ask, why);
            assert_ne!(persons, agents, "{why:?}");
            assert!(persons.contains("line"), "{persons}");
            assert!(agents.contains("chat"), "{agents}");
        }
    }

    /// ADR-019 step 4: an ask waits for its conversation only as long as its
    /// caller waits for the answer — the fleet's for its collecting window —
    /// and never past the most; the run loop wakes when the FIRST of what
    /// waits runs out.
    #[test]
    fn an_ask_waits_for_its_conversation_only_while_its_caller_waits() {
        // What is left of a wait, measured the moment after it was set.
        let left = |wait: Duration| until_from(wait).saturating_duration_since(Instant::now());
        let second = Duration::from_secs(1);
        // A short wait is kept as it is, less the moment that passed.
        let short = left(Duration::from_secs(90));
        assert!(short <= Duration::from_secs(90));
        assert!(short > Duration::from_secs(90) - second, "{short:?}");
        // The most is a ceiling, however long the caller asks. (Measured
        // against the ceiling, never against another measurement: two
        // readings of a clock an instant apart differ — found by a test
        // run that failed on exactly that.)
        let capped = left(Duration::MAX);
        assert!(capped <= DM_PENDING_MAX, "{capped:?}");
        assert!(capped > DM_PENDING_MAX - second, "{capped:?}");
        assert!(left(Duration::ZERO) <= second);
        let waiting = |peer: &str, in_: Duration| PendingDm {
            peer: peer.to_owned(),
            body: String::new(),
            close: None,
            until: Instant::now() + in_,
        };
        let mut dm = DmChannels::default();
        assert!(!dm.waiting());
        assert_eq!(dm.next_deadline(), None);
        dm.pending.push(waiting("a", Duration::from_secs(600)));
        dm.pending.push(waiting("b", Duration::from_secs(30)));
        assert!(dm.waiting());
        assert_eq!(dm.next_deadline(), Some(dm.pending[1].until));
    }

    /// ADR-019 step 4 (a security review finding): the service knows which
    /// direct conversations are open — what the run loop last said, and no
    /// more.
    #[test]
    fn the_service_knows_which_direct_conversations_are_open() {
        let service = HumanChatService::default();
        assert!(!service.direct_open("12D3KooWpal"), "none opened yet");
        service.note_direct(vec!["12D3KooWpal".to_owned()]);
        assert!(service.direct_open("12D3KooWpal"));
        assert!(!service.direct_open("12D3KooWother"));
        // A new node: none.
        service.note_direct(Vec::new());
        assert!(!service.direct_open("12D3KooWpal"));
    }

    /// 0.22.0 (a review's finding): what a member is called reaches the
    /// window with nothing that shows no character of itself. The core
    /// filters a name its own way, and the Hangul fillers, the variation
    /// selectors and the tag characters get through it; here they go too,
    /// by the rule a name is registered under
    /// ([`crate::chat::is_invisible_char`]) — in a list, they make two names
    /// look one.
    #[test]
    fn a_members_name_reaches_the_window_without_what_shows_nothing() {
        let member = |name: &str| {
            HumanMember::from(MemberInfo {
                peer: "12D3KooWpal".to_owned(),
                name: name.to_owned(),
            })
        };
        for hidden in [
            '\u{115F}',  // Hangul choseong filler: a blank that counts as a letter
            '\u{3164}',  // Hangul filler: the same
            '\u{FE0F}',  // variation selector
            '\u{E0020}', // a tag character: text that displays as nothing
            '\u{202E}',  // a text-direction override — the core's own filter takes these too
            '\u{00AD}',  // a soft hyphen: the same
        ] {
            assert_eq!(
                member(&format!("Ig{hidden}or")).name,
                "Igor",
                "U+{:04X}",
                hidden as u32
            );
        }
        // A blank at the edge leaves no blank of the ordinary kind behind.
        assert_eq!(member("Igor \u{E0100}").name, "Igor");
        assert_eq!(member("Zoë").name, "Zoë", "a letter is a letter");
        assert_eq!(
            member("Ig\u{3164}or").peer,
            "12D3KooWpal",
            "the id is not a name"
        );
    }

    /// ADR-019: `select!` builds every branch's future before it checks the
    /// precondition — a branch that is off must still be safe to build. (The
    /// live run of 2026-11-29 found the recheck branch unwrapping a deadline
    /// that was not set: the chat thread died on every start.)
    #[test]
    fn a_recheck_branch_without_a_deadline_is_safe_to_build() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .expect("test runtime");
        rt.block_on(async {
            let (tx, mut rx) = mpsc::unbounded_channel::<()>();
            tx.send(()).expect("the other branch's event");
            let at: Option<tokio::time::Instant> = None;
            tokio::select! {
                _ = recheck_sleep(at), if at.is_some() => panic!("a disabled branch fired"),
                _ = rx.recv() => {}
            }
        });
    }

    /// ADR-019: only the server's own "hub storage not configured" (503)
    /// means it has no chat hub; anything else — the hub answering, another
    /// error, a server without the route — starts the node as always.
    #[test]
    fn only_the_servers_own_refusal_says_it_has_no_chat_hub() {
        assert_eq!(
            hub_probe(503, r#"{"error":"hub storage not configured"}"#),
            HubProbe::NotConfigured
        );
        for (status, body) in [
            (200, r#"{"hostPeerId":"12D3"}"#),
            (404, r#"{"error":"no such room"}"#),
            (503, r#"{"error":"upstash: timeout"}"#),
            (500, "internal"),
            (404, "<html>Not Found</html>"),
        ] {
            assert_eq!(
                hub_probe(status, body),
                HubProbe::Available,
                "{status} {body}"
            );
        }
    }

    /// ADR-019 (2026-11-30): the room id is the word stretched with the
    /// ACCOUNT key, the way OnlyHumans derives a room — pinned here, because
    /// the account heartbeat sends this id to the tracker and every machine
    /// of an account must land in the same room on every build and version. A
    /// change of the pinned value would split every room.
    #[test]
    fn the_room_id_is_the_word_stretched_with_the_account_key() {
        let key = [7u8; 32];
        let studio = room_id_for_word("Studio", &key);
        assert_eq!(
            studio, "ab135ba19597312735f1914e16810a3c",
            "must never change between versions"
        );
        assert_eq!(studio.len(), 32);
        assert!(
            studio
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        );
        // It IS OnlyHumans' derivation with our key in place of its public
        // one — the chat node, given the same key and word (pin deviation
        // #7), opens this very room.
        assert_eq!(
            studio,
            onlyhumans_core::rooms::global_room_hex(&onlyhumans_core::rooms::effective_gk(
                &key,
                Some("studio"),
            ))
        );
        // Another account, another room; the word alone computes nothing.
        assert_ne!(room_id_for_word("Studio", &[8u8; 32]), studio);
        assert_ne!(
            studio,
            onlyhumans_core::rooms::global_room_hex(&onlyhumans_core::rooms::effective_gk(
                &onlyhumans_core::global_key(),
                Some("studio"),
            ))
        );
        // Case and surrounding space do not matter; another word is another room.
        assert_eq!(room_id_for_word("  studio ", &key), studio);
        assert_ne!(room_id_for_word("garage", &key), studio);
        assert_eq!(room_id_for_word("   ", &key), "");
    }

    /// ADR-020: there is one room word, and it never changes — a machine's
    /// room follows from its account key alone, so every machine of an
    /// account lands in the same room on every build. The id under a fixed
    /// key is pinned: another value would split every account's machines
    /// between two rooms.
    #[test]
    fn the_account_room_is_one_fixed_word_stretched_with_the_account_key() {
        let key = [7u8; 32];
        let room = account_room_id(&key);
        assert_eq!(
            room,
            // Pinned 2026-12-19 for "deeparzak" — the word followed the
            // product's name twice (deepclaw → deepfleet → deeparzak), all on
            // the same day and all before the account system was ever
            // deployed (no room existed anywhere). From here it is frozen.
            "5490a55a13ee8130a5486602172d889f",
            "must never change between versions"
        );
        // It is the pinned derivation on that one word — the chat node,
        // given the same key and word (pin deviation #7), opens this very
        // room.
        assert_eq!(
            room,
            onlyhumans_core::rooms::global_room_hex(&onlyhumans_core::rooms::effective_gk(
                &key,
                Some(ACCOUNT_ROOM_WORD),
            ))
        );
        // Another account, another room; the public OnlyHumans room of the
        // same word is not it.
        assert_ne!(account_room_id(&[8u8; 32]), room);
        assert_ne!(
            room,
            onlyhumans_core::rooms::global_room_hex(&onlyhumans_core::rooms::effective_gk(
                &onlyhumans_core::global_key(),
                Some(ACCOUNT_ROOM_WORD),
            ))
        );
    }

    /// ADR-020: a chat that could not start is tried again by itself —
    /// soon, then further and further out, and never past the cap (a
    /// permanent failure costs one attempt every few minutes, no more).
    #[test]
    fn a_failed_chat_is_tried_again_soon_then_further_out_up_to_a_cap() {
        assert_eq!(CHAT_RETRY_FIRST, Duration::from_secs(10));
        let mut wait = next_retry_wait(CHAT_RETRY_FIRST);
        assert_eq!(wait, Duration::from_secs(20));
        for _ in 0..10 {
            let next = next_retry_wait(wait);
            assert!(next >= wait, "the wait never shrinks");
            wait = next;
        }
        assert_eq!(wait, CHAT_RETRY_MAX);
        assert_eq!(next_retry_wait(CHAT_RETRY_MAX), CHAT_RETRY_MAX);
        assert!(
            CHAT_RETRY_MAX <= HUB_RECHECK,
            "a failing start is looked at more often than a missing hub"
        );
    }

    /// 0.22.0: a peer put out of the room is forgotten here too — its
    /// conversation is no longer one this machine holds open, and a line
    /// that waited for that conversation is handed back once, to be closed
    /// where it was typed; nobody else's wait moves.
    #[test]
    fn an_evicted_peer_is_forgotten_and_what_waited_for_it_is_handed_back_once() {
        let waiting = |peer: &str, body: &str| PendingDm {
            peer: peer.to_owned(),
            body: body.to_owned(),
            close: Some(DueClose::PersonLine {
                key: peer.to_lowercase(),
                call: format!("humandm-1-{body}"),
            }),
            until: until_from(DM_PENDING_MAX),
        };
        let mut dm = DmChannels::default();
        dm.rooms
            .insert("12D3KooWgone".to_owned(), "abcd".to_owned());
        dm.rooms.insert("12D3KooWpal".to_owned(), "ef01".to_owned());
        dm.pending.push(waiting("12D3KooWgone", "first"));
        dm.pending.push(waiting("12D3KooWpal", "theirs"));
        dm.pending.push(waiting("12D3KooWgone", "second"));
        let gone = dm.forget("12D3KooWgone");
        assert_eq!(
            gone.iter()
                .map(|pending| pending.body.as_str())
                .collect::<Vec<_>>(),
            vec!["first", "second"],
            "what waited for that conversation, each once"
        );
        assert_eq!(
            gone[0].close,
            Some(DueClose::PersonLine {
                key: "12d3koowgone".to_owned(),
                call: "humandm-1-first".to_owned(),
            }),
            "each handed back as what it is — the person's line, by its id"
        );
        assert!(
            !dm.rooms.contains_key("12D3KooWgone"),
            "the conversation is gone"
        );
        assert_eq!(
            dm.rooms.get("12D3KooWpal").map(String::as_str),
            Some("ef01"),
            "nobody else's conversation moves"
        );
        assert_eq!(dm.pending.len(), 1);
        assert_eq!(dm.pending[0].body, "theirs", "nor anybody else's wait");
        assert!(dm.forget("12D3KooWgone").is_empty(), "once");
        // A peer nothing was held for is nothing to forget.
        assert!(dm.forget("12D3KooWnobody").is_empty());
        assert_eq!(dm.pending.len(), 1);
    }

    /// 0.22.0: a held direct message wakes the reading of the account's
    /// list at once — the first one, then never two inside five seconds,
    /// and never more than three in three minutes, whatever comes (a
    /// review's finding: twelve a minute could be kept up for good).
    #[test]
    fn a_held_direct_message_wakes_the_list_at_once_never_twice_in_five_seconds_and_three_a_window_at_the_most()
     {
        assert_eq!(HELD_WAKE_EVERY, Duration::from_secs(5));
        assert_eq!(HELD_WAKE_BURST, 3);
        assert_eq!(HELD_WAKE_WINDOW, Duration::from_secs(3 * 60));
        let now = Instant::now();
        let s = |secs: u64| Duration::from_secs(secs);
        assert!(held_wake_due(&[], now), "the first, at once");
        assert!(!held_wake_due(&[now], now));
        assert!(!held_wake_due(
            &[now],
            now + s(5) - Duration::from_millis(1)
        ));
        assert!(
            held_wake_due(&[now], now + s(5)),
            "five seconds, to the millisecond"
        );
        // Three in the window: the fourth waits for the first to grow older
        // than the window — to the millisecond.
        let three = [now, now + s(5), now + s(10)];
        assert!(
            !held_wake_due(&three, now + s(15)),
            "three went out: the fourth waits"
        );
        assert!(!held_wake_due(
            &three,
            now + s(180) - Duration::from_millis(1)
        ));
        assert!(
            held_wake_due(&three, now + s(180)),
            "the first is three minutes old: one more may go"
        );
        assert!(
            held_wake_due(&three, now + s(600)),
            "long after: a first one again"
        );
    }

    /// 0.22.0 (two reviews' findings): the node is asked about its members
    /// once per node, only once it has been up a minute
    /// ([`RECONCILE_NODE_AGE`]; the rule itself is
    /// `the_ask_waits_for_the_node_to_have_been_up_a_minute`'s), and only
    /// off a list that speaks of the node's room — never off a read, nor
    /// off a number of reads. The ask is the arm's alone: a node's
    /// coming-up asks nothing.
    #[test]
    fn the_node_is_asked_about_its_members_once_per_node_and_only_after_a_read() {
        let code = include_str!("human_chat.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        let ask = "let _ = handle.cmd_tx.send(Command::Reconcile).await;";
        for said in [
            "pub(crate) fn reconcile(app: &AppHandle) {",
            "if !the_list_speaks_of(room.as_deref(), &services.account_directory) {",
            "let _ = services.human_chat.send(Ctrl::Reconcile);",
        ] {
            assert!(
                code.contains(said),
                "the chat's own code no longer says: {said}"
            );
        }
        // The node is asked in ONE place — the arm — and nowhere before it:
        // a node's coming-up asks nothing.
        let (before, arm) = code.split_once("Ctrl::Reconcile => {").expect("the arm");
        assert_eq!(code.matches(ask).count(), 1, "asked in one place");
        assert_eq!(arm.matches(ask).count(), 1, "and it is the arm's");
        assert!(
            !before.contains(ask),
            "asked nowhere before the arm: not at a node's coming-up"
        );
        // Off the node's AGE, by the pure rule — never off a count of reads;
        // only off a list that speaks of the node's room.
        assert!(arm.contains("&& reconcile_is_due("));
        assert!(arm.contains("&& the_list_speaks_of("));
        assert!(code.contains("now.saturating_duration_since(up) >= RECONCILE_NODE_AGE"));
        assert!(
            !code.contains("reconcile_reads") && !code.contains("RECONCILE_AFTER_READS"),
            "no count of reads is kept any more"
        );
        // Once per node: asked is set in one place alone, and both it and
        // the coming-up start over at a join (the two together) and again
        // at a node's coming-up, where the coming-up itself is written down.
        assert_eq!(code.matches("reconciled = true;").count(), 1);
        assert_eq!(code.matches("reconciled = false;").count(), 3);
        assert_eq!(code.matches("node_up_at = None;").count(), 1);
        assert_eq!(
            code.matches("node_up_at = Some(tokio::time::Instant::now());")
                .count(),
            1
        );
        let join = code.split_once("Ctrl::Join => {").expect("the join arm").1;
        assert!(
            join.contains("reconciled = false;\n                        node_up_at = None;"),
            "a join starts both over"
        );
        assert!(
            code.contains(
                "reconciled = false;\n                                \
                 node_up_at = Some(tokio::time::Instant::now());"
            ),
            "a node's coming-up starts both over"
        );
    }

    /// 0.23.0: the node asks ONE hook how often to drain the site's mailbox
    /// (net.rs, every MAIL_FAST while it answers yes), and the hook answers
    /// yes for one reason more than a listed browser being around: while
    /// this machine waits for the answer to an ask it made to a machine it
    /// is NOT connected to. Without it, the progress the machine that was
    /// asked mails would push older mail out of a mailbox that keeps
    /// thirty-two items and is drained once a minute — an answer among it.
    /// Over an open connection nothing of it is mailed, and the drain keeps
    /// its slow pace (a second review's finding: it ran needlessly).
    #[test]
    fn the_mailbox_is_drained_fast_while_this_machine_waits_for_an_answer() {
        let code = include_str!("human_chat.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .unwrap();
        let hook = code
            .split_once("let browser_around: net::BrowserAround = {")
            .expect("the hook")
            .1
            .split_once("let mail_only_peer:")
            .expect("what is built after it")
            .0;
        assert!(
            hook.contains(
                "crate::agent_dm::asks_outstanding(|peer| services.human_chat.is_connected(peer))"
            ),
            "an ask of this machine outstanding at a machine it is not connected to drains fast"
        );
        assert!(
            hook.contains(".any_browser_around()"),
            "a listed browser around still does"
        );
        assert!(hook.contains("||"), "one reason or the other");
        assert_eq!(
            code.matches("asks_outstanding(").count(),
            1,
            "asked here alone: the node's cadence is the one thing it is for"
        );
        // Who is connected: the node says, the service remembers — at its
        // own event, in one place; and a new node holds none.
        let said = code
            .split_once("NodeEvent::ConnectionStateChanged { peer, connected } => {")
            .expect("the node's word is taken")
            .1;
        let said = said
            .split_once("NodeEvent::Listening")
            .expect("what follows")
            .0;
        assert!(said.contains(".note_connected(peer, connected);"));
        assert_eq!(
            code.matches(".note_connected(").count(),
            1,
            "said in that one place"
        );
        assert!(
            code.contains("fn note_connected(&self, peer: String, on: bool) {"),
            "and defined once for it"
        );
        let start = code
            .split_once("crate::agent_dm::announce(&app, &handle.peer_id.to_string());")
            .expect("a node is up")
            .1;
        let start = start
            .split_once("node = Some(handle);")
            .expect("it is kept")
            .0;
        assert!(
            start.contains(".forget_connected();"),
            "a new node holds none"
        );
        // And a node that is torn down — left, or another coming — holds
        // none from that moment (a review: only the new one's start did).
        let torn = code
            .split_once("async fn teardown(")
            .expect("the teardown")
            .1;
        let torn = torn.split_once("\n}\n").expect("it ends").0;
        assert!(
            torn.contains(".forget_connected();"),
            "gone: none connected"
        );
        assert_eq!(
            code.matches("teardown(&app, &mut node, &mut forward).await;")
                .count(),
            2,
            "both ways a node goes call it with the app"
        );
    }

    /// 0.23.0: the service knows who is CONNECTED to the node right now —
    /// what the run loop was last told, and no more. (A direct conversation
    /// being open says its key is known; connected says a frame goes
    /// straight there.)
    #[test]
    fn the_service_knows_who_is_connected_right_now() {
        let service = HumanChatService::default();
        assert!(!service.is_connected("12D3KooWpal"), "none connected yet");
        service.note_connected("12D3KooWpal".to_owned(), true);
        assert!(service.is_connected("12D3KooWpal"));
        assert!(!service.is_connected("12D3KooWother"));
        // Closed: no more — and said twice over, still the one it is.
        service.note_connected("12D3KooWpal".to_owned(), false);
        assert!(!service.is_connected("12D3KooWpal"));
        service.note_connected("12D3KooWpal".to_owned(), true);
        service.note_connected("12D3KooWpal".to_owned(), true);
        service.note_connected("12D3KooWpal".to_owned(), false);
        assert!(!service.is_connected("12D3KooWpal"));
        // A new node: none.
        service.note_connected("12D3KooWpal".to_owned(), true);
        service.forget_connected();
        assert!(!service.is_connected("12D3KooWpal"));
        // Known apart from an open conversation: neither says the other.
        service.note_direct(vec!["12D3KooWopen".to_owned()]);
        assert!(service.direct_open("12D3KooWopen"));
        assert!(!service.is_connected("12D3KooWopen"));
    }

    /// 0.22.0 (two reviews' findings): the ask waits for the node's AGE —
    /// no node up: never; up for less than a minute: not yet; up for the
    /// minute: due; asked already: never again for that node.
    #[test]
    fn the_ask_waits_for_the_node_to_have_been_up_a_minute() {
        assert_eq!(RECONCILE_NODE_AGE, Duration::from_secs(60));
        let up = tokio::time::Instant::now();
        assert!(!reconcile_is_due(None, up, false), "no node is up");
        assert!(
            !reconcile_is_due(Some(up), up, false),
            "the instant it came up"
        );
        assert!(
            !reconcile_is_due(Some(up), up + Duration::from_millis(59_999), false),
            "up 59.999 s: not yet"
        );
        assert!(
            reconcile_is_due(Some(up), up + Duration::from_secs(60), false),
            "up 60 s: due"
        );
        assert!(
            reconcile_is_due(Some(up), up + Duration::from_secs(600), false),
            "long after: still due, nobody asked"
        );
        assert!(
            !reconcile_is_due(Some(up), up + Duration::from_secs(60), true),
            "already asked: once per node"
        );
        // Asked of a moment before the node came up (a clock that moved):
        // not yet, and no panic.
        assert!(!reconcile_is_due(
            Some(up + Duration::from_secs(1)),
            up,
            false
        ));
    }

    /// 0.22.0 (a review's finding): the list is asked of a node's members
    /// only while it is young enough to SEAT A BROWSER — read inside ten
    /// minutes, by this computer's own clock, which is the gate's own rule.
    /// Through an outage of the account server the last list stays read,
    /// but past that age it admits no browser: a node that came up late in
    /// the outage, asked off it, put out every browser of the room — and one
    /// put out does not sit down again while its target is unchanged.
    #[test]
    fn the_list_is_asked_of_a_nodes_members_only_while_it_is_young_enough_for_a_browser() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let room = ACCOUNT_ROOM;
        let row = |room: &str| crate::account_directory::AccountMachineDto {
            installation_id: "a-machine".to_owned(),
            label: None,
            last_seen_at_ms: None,
            signaling_device_id: Some("0000000000000001".to_owned()),
            is_self: false,
            room_id: Some(room.to_owned()),
            chat_peer_id: None,
            chat_peer_proof: None,
            app_version: None,
            update_order: None,
        };
        // A directory on a clock the test turns.
        let ms = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let told = ms.clone();
        let directory = AccountDirectory::with_clock(Arc::new(move || {
            start + Duration::from_millis(told.load(Ordering::SeqCst))
        }));
        fn minutes_on(clock: &AtomicU64, minutes: u64, ms_past: u64) {
            clock.store(minutes * 60_000 + ms_past, Ordering::SeqCst);
        }
        assert!(
            !the_list_speaks_of(Some(room), &directory),
            "no list read: nobody is put out"
        );
        directory.update("me", vec![row(room)], Vec::new());
        assert!(
            the_list_speaks_of(Some(room), &directory),
            "a fresh read speaks of the room"
        );
        // Nine minutes and fifty-nine seconds on, still — and ten minutes,
        // to the millisecond: the gate's own bound.
        minutes_on(&ms, 9, 59_000);
        assert!(the_list_speaks_of(Some(room), &directory));
        minutes_on(&ms, 10, 0);
        assert!(
            the_list_speaks_of(Some(room), &directory),
            "ten minutes, to the millisecond"
        );
        // Eleven minutes past the read: the list seats no browser, so it
        // names nobody to put out — though nobody cleared it.
        minutes_on(&ms, 11, 0);
        assert!(
            !the_list_speaks_of(Some(room), &directory),
            "eleven minutes past the read"
        );
        assert!(directory.read_since_clear(), "still a list that was read");
        // An answer that could not read the browsers is no re-read: the
        // list keeps the age it had.
        directory.update_machines("me", vec![row(room)]);
        assert!(
            !the_list_speaks_of(Some(room), &directory),
            "kept is not re-read"
        );
        // Read again: young again.
        directory.update("me", vec![row(room)], Vec::new());
        assert!(
            the_list_speaks_of(Some(room), &directory),
            "young again after a read"
        );
    }

    /// 0.22.0 (the core's implementer, on the first cut): the list is asked
    /// of a node's members only when it is THAT node's room's — read since
    /// the last clear, and the server's own word for the room. An empty
    /// list, one of another room, or none read: nobody is put out.
    #[test]
    fn the_list_is_asked_of_a_nodes_members_only_when_it_is_that_nodes_room() {
        let room = ACCOUNT_ROOM;
        let row = |room: &str| crate::account_directory::AccountMachineDto {
            installation_id: "a-machine".to_owned(),
            label: None,
            last_seen_at_ms: None,
            signaling_device_id: Some("0000000000000001".to_owned()),
            is_self: false,
            room_id: Some(room.to_owned()),
            chat_peer_id: None,
            chat_peer_proof: None,
            app_version: None,
            update_order: None,
        };
        let directory = AccountDirectory::with_clock(std::sync::Arc::new(Instant::now));
        assert!(
            !the_list_speaks_of(None, &directory),
            "nothing read, no room"
        );
        assert!(
            !the_list_speaks_of(Some(room), &directory),
            "a room, and no list read"
        );
        directory.update("me", vec![row(room)], Vec::new());
        assert!(the_list_speaks_of(Some(room), &directory));
        assert!(!the_list_speaks_of(Some("another-room"), &directory));
        assert!(!the_list_speaks_of(None, &directory));
        directory.clear();
        assert!(!the_list_speaks_of(Some(room), &directory), "cleared");
        // A list that names no room (nobody in it) is no list to ask.
        directory.update("me", Vec::new(), Vec::new());
        assert!(!the_list_speaks_of(Some(room), &directory));
    }

    /// A chat identity made for a test, in a folder of its own.
    fn identity(tag: &str) -> onlyhumans_core::identity::Identity {
        let dir = std::env::temp_dir().join(format!("chat-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        onlyhumans_core::identity::Identity::load_or_create(&dir).unwrap()
    }

    /// The raw 32 bytes of a chat identity's key — what a Join's voucher
    /// carries for a browser.
    fn raw_key_of(who: &onlyhumans_core::identity::Identity) -> [u8; 32] {
        who.keypair()
            .public()
            .try_into_ed25519()
            .expect("an Ed25519 identity")
            .to_bytes()
    }

    /// The website client's account and room, as its own tests pin them:
    /// the account key of ("correct-horse-battery", "fleetowner"), the
    /// effective key the one room word stretches it to, and the room's id.
    const ACCOUNT_KEY_HEX: &str =
        "e62b8172cc6c15971169e4c823b8d72d0080bffb43d751fa26eeca5c3bd6bc1c";
    const EFFECTIVE_GK_HEX: &str =
        "6c498d09b875315bdd0449b7c95b70aa2ed4903f16d8967560caee2b1a20ba0e";
    const ACCOUNT_ROOM: &str = "ad5e4088e5e287fafde30a58e9515097";

    fn from_hex(hex: &str) -> [u8; 32] {
        let key: Vec<u8> = (0..32)
            .map(|at| u8::from_str_radix(&hex[at * 2..at * 2 + 2], 16).expect("hex"))
            .collect();
        key.try_into().expect("32 bytes")
    }

    /// 0.22.0 (the website client): the account's room is derived as the
    /// website client derives it — the account key (pinned in swarm.rs for
    /// that password and name), stretched with the one room word and hashed
    /// as OnlyHumans does. A known answer the two sides share: another value
    /// would put the owner's browser in another room than their computers.
    #[test]
    fn the_account_room_is_derived_as_the_website_derives_it() {
        let account_key = from_hex(ACCOUNT_KEY_HEX);
        let effective = onlyhumans_core::rooms::effective_gk(&account_key, Some(ACCOUNT_ROOM_WORD));
        let hex_of = |key: &[u8; 32]| {
            key.iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>()
        };
        assert_eq!(hex_of(&effective), EFFECTIVE_GK_HEX);
        assert_eq!(account_room_id(&account_key), ACCOUNT_ROOM);
        assert_eq!(
            onlyhumans_core::rooms::global_room_hex(&effective),
            ACCOUNT_ROOM
        );
        // And it is the room the word alone never finds: the public OnlyHumans
        // room of the same word is another.
        assert_ne!(
            room_id_for_word(ACCOUNT_ROOM_WORD, &from_hex(ACCOUNT_KEY_HEX)),
            onlyhumans_core::rooms::global_room_hex(&onlyhumans_core::rooms::effective_gk(
                &onlyhumans_core::global_key(),
                Some(ACCOUNT_ROOM_WORD),
            ))
        );
    }

    /// 0.22.0 (the website client): the join gate. A machine of the account
    /// is vouched by its device, as ever. A browser is vouched by its OWN
    /// chat key — only when that key derives the very identity the Join
    /// claims, and that identity is a listed browser of THIS room whose
    /// proof verifies; nothing else seats one: another key under a listed
    /// identity, an identity not listed, a proof that does not verify, a
    /// machine's identity, another room, a list nobody re-read for ten
    /// minutes.
    #[test]
    fn a_join_is_vouched_by_the_account_for_a_machine_and_by_its_own_key_for_a_browser() {
        use crate::account_directory::{AccountBrowserDto, AccountMachineDto};
        use base64::Engine as _;
        use base64::engine::general_purpose::URL_SAFE_NO_PAD;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicU64, Ordering};
        let (web, other, node) = (
            identity("gate-web"),
            identity("gate-other"),
            identity("gate-node"),
        );
        let (web_peer, other_peer, node_peer) =
            (web.id_string(), other.id_string(), node.id_string());
        let (web_key, other_key, node_key) =
            (raw_key_of(&web), raw_key_of(&other), raw_key_of(&node));
        // A directory on a clock the test turns.
        let ms = Arc::new(AtomicU64::new(0));
        let start = Instant::now();
        let told = ms.clone();
        let directory = AccountDirectory::with_clock(Arc::new(move || {
            start + Duration::from_millis(told.load(Ordering::SeqCst))
        }));
        let browser_row = |who: &onlyhumans_core::identity::Identity,
                           signer: &onlyhumans_core::identity::Identity,
                           room: &str| {
            let peer = who.id_string();
            let mut message = b"DeepMulti-browser-own-v1|".to_vec();
            message.extend_from_slice(format!("{peer}|{room}|1800000000000").as_bytes());
            AccountBrowserDto {
                peer,
                name: "alice (browser)".to_owned(),
                seen_at_ms: None,
                room_id: Some(room.to_owned()),
                proof_ts_ms: Some(1_800_000_000_000),
                proof_sig_b64: Some(URL_SAFE_NO_PAD.encode(signer.sign(&message).unwrap())),
            }
        };
        let device_key = [7u8; 32];
        let machine_row = AccountMachineDto {
            installation_id: modelswarm_identity::installation_id_for(&device_key),
            label: None,
            last_seen_at_ms: None,
            signaling_device_id: Some("0000000000000001".to_owned()),
            is_self: false,
            room_id: Some(ACCOUNT_ROOM.to_owned()),
            chat_peer_id: Some(node_peer.clone()),
            chat_peer_proof: Some(
                crate::agent_dm::ownership_proof_of(
                    &node,
                    &modelswarm_identity::installation_id_for(&device_key),
                )
                .unwrap(),
            ),
            app_version: None,
            update_order: None,
        };
        let machines = vec![machine_row.clone()];
        let web_row = browser_row(&web, &web, ACCOUNT_ROOM);
        // Nothing listed: nobody sits down, however true the key.
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &device_key,
            &node_peer
        ));
        // The machine, by the account's device key. (Its guest is not
        // compared with anything: a chat key and an account's device key
        // are two keys, and nothing derives one from the other — the
        // account's word about the DEVICE is the whole of a machine's
        // vouching, as it was before the browsers.)
        directory.update("me", machines.clone(), Vec::new());
        assert!(join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &device_key,
            &node_peer
        ));
        assert!(join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &device_key,
            "12D3KooWwhoever"
        ));
        // A browser, by its own chat key and its own identity.
        directory.update("me", machines.clone(), vec![web_row.clone()]);
        assert!(
            join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer),
            "listed, proven, its own key"
        );
        // Another key under a listed identity: that is the gap, and it is shut.
        assert!(
            !join_admitted(&directory, ACCOUNT_ROOM, &other_key, &web_peer),
            "another key vouching a listed browser"
        );
        // Its own key, vouching another guest: a listed browser cannot seat a second identity of its own.
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &other_peer
        ));
        // An identity that is not listed.
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &other_key,
            &other_peer
        ));
        // A proof that does not verify — signed by another key.
        directory.update(
            "me",
            machines.clone(),
            vec![browser_row(&web, &other, ACCOUNT_ROOM)],
        );
        assert!(
            !join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer),
            "a proof by another key"
        );
        // No proof at all.
        directory.update(
            "me",
            machines.clone(),
            vec![AccountBrowserDto {
                proof_ts_ms: None,
                proof_sig_b64: None,
                ..web_row.clone()
            }],
        );
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        // A machine's chat identity is no browser: the machine's node key vouching itself seats nobody — it is not a listed browser, and a chat key derives no installation the account knows.
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &node_key,
            &node_peer
        ));
        assert!(
            !join_admitted(&directory, ACCOUNT_ROOM, &[0xff; 32], &web_peer),
            "bytes that are no key"
        );
        directory.update("me", machines.clone(), vec![web_row.clone()]);
        // Claimed by a machine AND a browser: nobody's, for a join as for a direct message.
        let mut claimed = machine_row.clone();
        claimed.chat_peer_id = Some(web_peer.clone());
        claimed.chat_peer_proof =
            Some(crate::agent_dm::ownership_proof_of(&web, &claimed.installation_id).unwrap());
        directory.update("me", vec![claimed], vec![web_row.clone()]);
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        // Another room's list — even for a proven browser, and for the machine.
        directory.update(
            "me",
            vec![AccountMachineDto {
                room_id: Some("cd".repeat(16)),
                ..machine_row.clone()
            }],
            vec![web_row.clone()],
        );
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &device_key,
            &node_peer
        ));
        // A row that registered for another room.
        directory.update(
            "me",
            machines.clone(),
            vec![browser_row(&web, &web, &"cd".repeat(16))],
        );
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        // A list nobody re-read for ten minutes seats no browser — the machine's rule is unchanged, it keeps the snapshot.
        directory.update("me", machines.clone(), vec![web_row.clone()]);
        assert!(join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer));
        ms.store(10 * 60_000, Ordering::SeqCst);
        assert!(
            join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer),
            "ten minutes, to the millisecond"
        );
        ms.store(10 * 60_000 + 1, Ordering::SeqCst);
        assert!(
            !join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer),
            "and past it"
        );
        assert!(
            join_admitted(&directory, ACCOUNT_ROOM, &device_key, &node_peer),
            "a machine keeps the last snapshot"
        );
        // Read again: young again.
        directory.update("me", machines.clone(), vec![web_row]);
        assert!(join_admitted(&directory, ACCOUNT_ROOM, &web_key, &web_peer));
        // The list dropped (the account ended): nobody, no more.
        directory.clear();
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &web_key,
            &web_peer
        ));
        assert!(!join_admitted(
            &directory,
            ACCOUNT_ROOM,
            &device_key,
            &node_peer
        ));
    }
}
