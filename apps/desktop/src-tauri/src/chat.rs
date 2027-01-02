//! Conversation storage + the legacy pairing store (ADR-005 §3–§5,
//! RD-022/RD-023; ADR-020 cut).
//!
//! Responsibilities that SURVIVE the Deeparzak cut:
//! - **Chat history** (`chat/<key>.json`): bounded per-machine message log
//!   — the conversation the agent's asks/replies (`agent_dm`) and the
//!   window's machine box read and write.
//! - **Pairing store** (`pairings.json`): the rows older builds made. No
//!   new pairings are created any more (the session ceremony went with the
//!   engine), but the account lifecycle still tends the surviving rows:
//!   the heartbeat marks/retires them with the membership
//!   ([`sync_account_pairings`]), sign-out forgets them
//!   ([`forget_all_pairings`]), and `machines_list` lists them.
//! - **Startup sweep** ([`purge_dead_data`]): dead pairing rows and dead
//!   chat threads out, once per launch.
//!
//! Removed with the engine (ADR-020): the sealed `/api/chat` inbox client
//! (send/drain/poller, AES-GCM sealing under pairing keys), the in-session
//! incoming path and its reply marks, the consent/pairing-ceremony state
//! (`TrustState`), and the remember-intent machinery.
//!
//! Invariant 6: chat bodies are user text — never logged; the pairing
//! secret never appears in logs or events.

use std::path::{Path, PathBuf};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tauri::{AppHandle, Emitter, Manager};

/// One established pairing (RD-023). `code` is the peer's device id.
/// `Debug` is manual and redacts `secret_hex` (invariant 6 — the pairing
/// secret is a full-control trust grant for the other machine).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
pub struct Pairing {
    pub code: String,
    pub secret_hex: String,
    pub created_ms: u64,
    /// Controller-side offers keep `pending_ack` until the host's PairAck.
    #[serde(default)]
    pub pending_ack: bool,
    /// ADR-006: which side recorded it — "host" (they may connect without
    /// asking) or "controller" (we may connect/chat with them). Entries
    /// from before the field existed load as "legacy".
    #[serde(default = "legacy_role")]
    pub role: String,
    /// ADR-009: cached display name of the peer machine (learned from the
    /// wire — `accept.host_name` controller-side, `connect_request.
    /// requester_name` host-side; editable in Trusted machines). Absent on
    /// pre-0.10 rows and until the first session supplies it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// ADR-019: the ACCOUNT installation this peer is, when the pairing was
    /// made or last seen with a machine of our account directory (its
    /// signaling code is `code`). Such a pairing lives only while that
    /// machine is in the account: it vouches only against the directory
    /// snapshot and is removed when the machine leaves. Absent for a
    /// pairing a human made with a machine outside the account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account_installation: Option<String>,
}

impl core::fmt::Debug for Pairing {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Pairing")
            .field("code", &self.code)
            .field("secret_hex", &"<redacted>")
            .field("created_ms", &self.created_ms)
            .field("pending_ack", &self.pending_ack)
            .field("role", &self.role)
            .field("name", &self.name)
            .field("account_installation", &self.account_installation)
            .finish()
    }
}

fn legacy_role() -> String {
    "legacy".to_owned()
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PairingsDoc {
    pairings: Vec<Pairing>,
    /// Device ids with a standing "Always allow" whose pairing offer has
    /// not completed yet (ADR-006 amendment, 2026-10-28). ADR-020: nothing
    /// arms these any more; the field stays so older files load and the
    /// account lifecycle can clear what they left.
    #[serde(default)]
    remembered: Vec<String>,
    /// ADR-013 P2: installation ids with a standing "Always allow" for
    /// their ACCOUNT-scope proofs. ADR-020: nothing arms these any more;
    /// the heartbeat still prunes what older builds left
    /// ([`prune_account_intents`]).
    #[serde(default)]
    account_remembered: Vec<String>,
}

/// One stored chat line. `sender`: "user" | "agent" (this machine's
/// assistant speaking) | "peer-user" | "peer-agent" (perspective: this
/// machine's store) — plus "to-agent": an instruction addressed to the
/// peer's assistant, typed by this machine's human in the Conversation
/// or sent by this machine's assistant on the human's behalf (the wire
/// carries the agent bit either way, so the peer labels the same line
/// "peer-agent" on its side).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ChatLine {
    pub id: u64,
    pub ts_ms: u64,
    pub sender: String,
    pub body: String,
    /// ADR-013 P3 slice 2 (additive): fleet call correlation id from the
    /// sealed v2 payload, kept for slice 3 reply routing. Absent on v1
    /// lines and ordinary chat — pre-slice-2 history loads unchanged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fleet_call_id: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct ChatDoc {
    lines: Vec<ChatLine>,
}

/// Per-peer history cap (bounded stores — invariant 3 discipline).
const HISTORY_CAP: usize = 500;

/// How long an unanswered ask to a peer's assistant keeps expecting its
/// reply. Past it the ask is presumed lost, and a later agent-authored
/// arrival from that machine is an instruction again — it must wake.
pub const ASK_REPLY_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Controller-side pending offers older than this are purged on read.
pub const PENDING_PAIRING_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;

// ---------------------------------------------------------------------------
// Storage (locks: take the store lock only; never inside another lock)
// ---------------------------------------------------------------------------

fn pairings_path(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir());
    dir.join("pairings.json")
}

fn chat_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| std::env::temp_dir());
    let d = dir.join("chat");
    let _ = std::fs::create_dir_all(&d);
    d
}

fn read_pairings(app: &AppHandle) -> PairingsDoc {
    std::fs::read_to_string(pairings_path(app))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .unwrap_or_default()
}

fn write_pairings(app: &AppHandle, doc: &PairingsDoc) {
    let path = pairings_path(app);
    let tmp = path.with_extension("tmp");
    if let Ok(text) = serde_json::to_string(doc)
        && std::fs::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, &path);
    }
}

pub fn pairings(app: &AppHandle) -> Vec<Pairing> {
    purge_stale_pending(app);
    read_pairings(app).pairings
}

/// Controller-side housekeeping: un-acked offers expire — the host chose
/// not to remember (or crashed); a stale `pending_ack` row must not linger
/// forever (ADR-006).
fn purge_stale_pending(app: &AppHandle) {
    let mut doc = read_pairings(app);
    if purge_stale_pending_in_doc(&mut doc, now_ms()) {
        write_pairings(app, &doc);
    }
}

/// Pure core of [`purge_stale_pending`]. Returns whether the doc changed.
fn purge_stale_pending_in_doc(doc: &mut PairingsDoc, now: u64) -> bool {
    let before = doc.pairings.len();
    doc.pairings.retain(|p| {
        !p.pending_ack || now.saturating_sub(p.created_ms) < PENDING_PAIRING_MAX_AGE_MS
    });
    doc.pairings.len() != before
}

/// ADR-019 (security review, B1): pairings with the account's machines
/// live as long as the membership. Called ONLY with a fresh, successful
/// directory snapshot (never an emptied cache) — and since rooms (ADR-019
/// step 2) an EMPTY one counts too: it says this machine is in no room,
/// hence in no group, and every pairing made in the account goes with it
/// (security review, S1). One read-modify-write. Returns the codes removed.
pub fn sync_account_pairings(
    app: &AppHandle,
    machines: &[crate::account_directory::AccountMachineDto],
) -> Vec<String> {
    let listed: Vec<(String, Option<String>)> = machines
        .iter()
        .filter(|m| !m.is_self)
        .map(|m| (m.installation_id.clone(), m.signaling_device_id.clone()))
        .collect();
    let mut doc = read_pairings(app);
    let (removed, marked) = sync_account_pairings_in_doc(&mut doc, &listed);
    if !removed.is_empty() || marked {
        write_pairings(app, &doc);
    }
    removed
}

/// Pure core of [`sync_account_pairings`]; `listed` is the account's other
/// machines as (installation, signaling code). Every UNMARKED pairing whose
/// code is a listed machine's code is marked with that machine (a mark is
/// never moved); every pairing marked with an installation that is no
/// longer listed is removed, with its standing "Always allow" note.
/// Returns (codes removed, anything marked).
fn sync_account_pairings_in_doc(
    doc: &mut PairingsDoc,
    listed: &[(String, Option<String>)],
) -> (Vec<String>, bool) {
    let mut removed: Vec<String> = Vec::new();
    doc.pairings.retain(|pairing| {
        // A pairing goes with the machine that left, even when another
        // installation of the account lists the same code now: that
        // machine's first session pairs again.
        let left = pairing
            .account_installation
            .as_deref()
            .is_some_and(|installation| !listed.iter().any(|(id, _)| id == installation));
        if left {
            removed.push(pairing.code.clone());
        }
        !left
    });
    if !removed.is_empty() {
        doc.remembered.retain(|code| !removed.contains(code));
    }
    let mut marked = false;
    for pairing in doc.pairings.iter_mut() {
        if pairing.account_installation.is_some() {
            continue;
        }
        let Some((installation, _)) = listed
            .iter()
            .find(|(_, code)| code.as_deref() == Some(pairing.code.as_str()))
        else {
            continue;
        };
        pairing.account_installation = Some(installation.clone());
        marked = true;
    }
    (removed, marked)
}

/// Every pairing and every standing note, in one write (ADR-019: leaving an
/// account ends the trust made in it). Returns how many pairings there were.
pub fn forget_all_pairings(app: &AppHandle) -> usize {
    let mut doc = read_pairings(app);
    let count = forget_all_pairings_in_doc(&mut doc);
    if count > 0 || !doc.remembered.is_empty() {
        write_pairings(app, &doc);
    }
    count
}

/// Pure core of [`forget_all_pairings`].
fn forget_all_pairings_in_doc(doc: &mut PairingsDoc) -> usize {
    let count = doc.pairings.len();
    doc.pairings.clear();
    doc.remembered.clear();
    count
}

/// Security review finding 3: armed account intents are revocable after
/// all — a machine removed from the account (dashboard revoke) vanishes
/// from every directory snapshot, and the next successful poll prunes its
/// intent here. Called ONLY with a fresh, successful snapshot (an empty cache
/// from a failed poll must never prune). Since rooms (ADR-019 step 2) an
/// EMPTY snapshot is a real answer too — this machine is in no room, so
/// no account "Always allow" stands. Returns whether the doc changed.
pub fn prune_account_intents(app: &AppHandle, present: &[String]) -> bool {
    let mut doc = read_pairings(app);
    let before = doc.account_remembered.len();
    doc.account_remembered
        .retain(|id| present.iter().any(|p| p == id));
    if doc.account_remembered.len() != before {
        write_pairings(app, &doc);
        true
    } else {
        false
    }
}

// ---------------------------------------------------------------------------
// Dead-key purge (2026-10-27 duplicate-list fix)
// ---------------------------------------------------------------------------

/// Pairing rows keyed by anything but a device id can never match a live
/// machine (connect, chat, and the trust lookups all key by device id) —
/// drop them from the doc.
fn purge_dead_pairings_in_doc(doc: &mut PairingsDoc) -> bool {
    let before = doc.pairings.len();
    doc.pairings
        .retain(|p| crate::store::is_machine_code(&p.code));
    doc.pairings.len() != before
}

/// ADR-019 step 4: what may name a conversation's file — a device code, or
/// the installation id of a machine that shares no screen, AS IT IS WRITTEN
/// ([`thread_file`]: trimmed and in lower case). Base58 has no `0`, and
/// what it leaves out in one case it has in another (`L` folds to `l`): a
/// folded id is letters and digits without a zero. Anything else was never
/// a machine's. (The first cut kept base58's own four out, and would have
/// deleted the talks of every second machine at every start — found by the
/// design review.) 0.22.0 (the website client): a browser's peer id is the
/// third — its conversation is a person's private chat, and must live.
pub(crate) fn is_conversation_stem(stem: &str) -> bool {
    crate::store::is_machine_code(stem) || is_installation_stem(stem) || is_browser_stem(stem)
}

/// [`is_conversation_stem`]'s second half: an installation id, as it is
/// written (trimmed, in lower case) — 40 to 48 letters and digits, no zero.
/// The rule by which an installation id may name a machine at all (ADR-019
/// step 4; the window's `usableKey` is its twin): a device code's shape is
/// not one (a security review of step 4 found the directory accepting it).
pub(crate) fn is_installation_stem(stem: &str) -> bool {
    (40..=48).contains(&stem.len()) && stem.chars().all(|c| c.is_ascii_alphanumeric() && c != '0')
}

/// [`is_conversation_stem`]'s third arm (0.22.0, the website client): a
/// browser's chat identity, as it is written (in lower case) — 52 letters
/// and digits beginning `12d3koow`, the shape of every peer id of an
/// Ed25519 key. The prefix is what tells it from a 52-character name that
/// was never anybody's: the first six characters alone are the same on
/// every peer id there is.
pub(crate) fn is_browser_stem(stem: &str) -> bool {
    stem.len() == 52
        && stem.starts_with("12d3koow")
        && stem.chars().all(|c| c.is_ascii_alphanumeric())
}

/// Whether a file of the conversation folder is a dead thread — no machine
/// names it; a file with no name too. Pure core of
/// [`purge_dead_data`]'s sweep.
fn dead_thread(stem: Option<&str>) -> bool {
    !stem.is_some_and(is_conversation_stem)
}

/// Startup sweep: dead pairing rows out of `pairings.json`, dead chat
/// threads (`chat/<key>.json` for a key that names no machine) deleted.
/// Idempotent; mirrors the favorite purge in `LocalStore::load` so every
/// store that keys machines by code agrees on which keys are real. ADR-019
/// step 4: a conversation under a machine's installation id is a live one
/// (a machine that shares no screen) — it must survive this sweep.
pub fn purge_dead_data(app: &AppHandle) {
    let mut doc = read_pairings(app);
    if purge_dead_pairings_in_doc(&mut doc) {
        write_pairings(app, &doc);
    }
    if let Ok(entries) = std::fs::read_dir(chat_dir(app)) {
        for entry in entries.flatten() {
            if dead_thread(entry.path().file_stem().and_then(|s| s.to_str())) {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }
}

// ---------------------------------------------------------------------------
// History
// ---------------------------------------------------------------------------

/// A conversation's lines with the machine `key` addresses. The file is
/// named by the key in lower case, whatever case it is spelled in here
/// ([`thread_file`], the one rule for reading and for writing): a device
/// code is hex, and an installation id (ADR-019 step 4) is base58, two of
/// which never differ in case alone for machines of one room (the list
/// refuses so ambiguous a key).
pub fn history(app: &AppHandle, key: &str) -> Vec<ChatLine> {
    let path = chat_dir(app).join(thread_file(key));
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<ChatDoc>(&t).ok())
        .map(|d| d.lines)
        .unwrap_or_default()
}

/// The file a conversation with `key` lives in: the key trimmed and in
/// lower case — read and written through this one function, so a key
/// spelled in another case always finds the same lines.
fn thread_file(key: &str) -> String {
    safe_code(&key.trim().to_lowercase())
}

/// Serializes the history read-modify-write across the assistant and chat
/// threads (security review FIX 2): concurrent appends used to race
/// read→write and lose lines (a lost update could also evict the fleet
/// display marker). The lock guards file access only — the tmp+rename
/// write keeps the file valid JSON even if a holder panics, so a poisoned
/// lock is recovered, not fatal (house idiom: dl/updater/swarm).
static HISTORY_LOCK: Mutex<()> = Mutex::new(());

fn append_history(app: &AppHandle, code: &str, line: ChatLine) {
    let path = chat_dir(app).join(thread_file(code));
    append_history_at(&path, line);
}

/// Path-based core of [`append_history`] (testable without an app handle —
/// the concurrency test appends through here).
fn append_history_at(path: &Path, line: ChatLine) {
    let _guard = HISTORY_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut doc = std::fs::read_to_string(path)
        .ok()
        .and_then(|t| serde_json::from_str::<ChatDoc>(&t).ok())
        .unwrap_or_default();
    doc.lines.push(line);
    if doc.lines.len() > HISTORY_CAP {
        let drop = doc.lines.len() - HISTORY_CAP;
        doc.lines.drain(..drop);
    }
    let tmp = path.with_extension("tmp");
    if let Ok(text) = serde_json::to_string(&doc)
        && std::fs::write(&tmp, text).is_ok()
    {
        let _ = std::fs::rename(&tmp, path);
    }
}

fn safe_code(code: &str) -> String {
    code.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .take(64)
        .collect::<String>()
        + ".json"
}

/// ADR-019 step 4 (a security review finding): does a line of this
/// machine's conversation carry the ask `call`? The asks it took are
/// remembered in memory for as long as the app runs; their lines outlive it.
pub(crate) fn line_carries(lines: &[ChatLine], call: &str) -> bool {
    lines
        .iter()
        .any(|line| line.fleet_call_id.as_deref() == Some(call))
}

/// ADR-019 step 4: the words of the conversation for an ask of a machine's
/// ASSISTANT, and for this machine's answer to one. An ask arrives as
/// `peer-` plus this ([`record_line`]) and shows in the agent box, said to
/// be the assistant's — never as a person's message (a review finding of
/// step 4); the answer is kept beside it, not in the human conversation.
pub(crate) const ASK_BY_ASSISTANT: &str = "agent-ask";
pub(crate) const ANSWER_TO_ASSISTANT: &str = "agent-answer";
/// ADR-019 step 4: the line that closes an ask of THIS machine's which never
/// went out — our own line, kept under the ask's id. The fleet and
/// `chat_wait` read it as "not sent", never as the machine's answer (found by
/// review: the first cut kept it as an ARRIVAL of theirs, and a fleet read
/// its own "was not sent" back as an answer — status `ok`).
pub(crate) const ASK_NOT_SENT: &str = "agent-unsent";
/// 2026-12-26 (the private chat): the line that closes a PERSON's direct
/// line to a machine's person which never went out — the same honest
/// words as an ask's ([`NOT_SENT_PREFIX`]), under the line's id, shown in
/// the pane it was typed in. The agent's box shows its own closes; this
/// one is the private chat's, and no agent tool may read it.
pub(crate) const HUMAN_NOT_SENT: &str = "human-unsent";
/// How such a line begins.
pub(crate) const NOT_SENT_PREFIX: &str = "was not sent: ";

/// The id of the next conversation line: never less than the last id plus
/// one, so two lines of one millisecond never share an id (the window keeps
/// lines by id). One generator for every line, ours or theirs (found by
/// review: ours were numbered by the millisecond alone, and could land on
/// the id an arrival had just taken).
fn next_line_id(now: u64) -> u64 {
    static LAST_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let mut last = LAST_ID.load(std::sync::atomic::Ordering::Relaxed);
    loop {
        let next = last.max(now) + 1;
        match LAST_ID.compare_exchange_weak(
            last,
            next,
            std::sync::atomic::Ordering::Relaxed,
            std::sync::atomic::Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// One line of THIS machine's, as it is stored.
fn own_line(sender: &str, body: &str, fleet_call_id: Option<String>) -> ChatLine {
    let now = now_ms();
    ChatLine {
        id: next_line_id(now),
        ts_ms: now,
        sender: sender.to_owned(),
        body: body.to_owned(),
        fleet_call_id,
    }
}

/// An ARRIVAL over a direct message → store, and show at once. For lines of
/// the FAR side only: `sender` is the wire's word ("user", "agent",
/// "agent-ask") and is stored as `peer-<sender>`, as every incoming line is.
/// A line of THIS machine's never goes through here (see [`own_line`]).
/// No wake logic lives here: the direct-message module decides what wakes
/// the assistant.
pub fn record_line(
    app: &AppHandle,
    peer: &str,
    sender: &str,
    body: &str,
    fleet_call_id: Option<String>,
) -> ChatLine {
    let line = arrival_line(sender, body, fleet_call_id, now_ms());
    append_history(app, peer, line.clone());
    let _ = app.emit(
        "engine://chat",
        line_event(peer, &line, sender, body, false),
    );
    line
}

/// One line as the window is told of it (`engine://chat`): an arrival's —
/// the wire's word, which the window prefixes with `peer-` — or this
/// machine's own (`own`, said as it is stored: [`tell_outgoing`]).
/// 0.23.0: the ask's id travels with a line that carries one, as it does
/// with a history read — what a trail of progress is kept under.
fn line_event(peer: &str, line: &ChatLine, sender: &str, body: &str, own: bool) -> Value {
    let mut event = json!({
        "peer": peer.trim().to_lowercase(),
        "id": line.id,
        "ts_ms": line.ts_ms,
        "sender": sender,
        "body": body,
    });
    if let Some(call) = &line.fleet_call_id {
        event["fleet_call_id"] = json!(call);
    }
    if own {
        event["own"] = json!(true);
    }
    event
}

/// [`record_line`]'s line as it is stored (pure core): the wire's word
/// with `peer-` in front — the one perspective rule for every arrival, an
/// agent's answer and a person's private line alike.
pub(crate) fn arrival_line(
    sender: &str,
    body: &str,
    fleet_call_id: Option<String>,
    now: u64,
) -> ChatLine {
    ChatLine {
        id: next_line_id(now),
        ts_ms: now,
        sender: format!("peer-{sender}"),
        body: body.to_owned(),
        fleet_call_id,
    }
}

/// Outgoing line (this machine's user or agent) → store.
pub fn record_outgoing(app: &AppHandle, peer: &str, sender: &str, body: &str) -> ChatLine {
    let line = own_line(sender, body, None);
    append_history(app, peer, line.clone());
    line
}

/// ADR-019 step 4: [`record_outgoing`], and the line told to the window as
/// it is kept ([`tell_outgoing`]) — for this machine's assistant's answer to
/// a machine's assistant, which the machine's box shows beside the ask at
/// once, not at its next refresh.
pub fn record_outgoing_told(app: &AppHandle, peer: &str, sender: &str, body: &str) -> ChatLine {
    let line = own_line(sender, body, None);
    append_history(app, peer, line.clone());
    tell_outgoing(app, peer, &line);
    line
}

/// ADR-019 step 3: an ask to a machine's agent over a direct message — a
/// "to-agent" line carrying the ask's call id. Recorded BEFORE the ask goes
/// out: the direct-message module keeps its own memory of the asks this
/// machine made, but that memory does not outlive the app — a restart empties
/// it — and this file does, so the answer to an ask made before is recognised
/// by this line (found by review). Bounded like every conversation: 500 lines
/// on, it is gone.
///
/// ADR-019 step 4: the assistant's own asks are recorded the same way
/// (`fleet_run`, `chat_send`), and the line is told to the window as it is
/// kept — an ask the assistant sends shows at once in the machine's box,
/// not at the next refresh.
pub fn record_outgoing_ask(app: &AppHandle, peer: &str, body: &str, call: &str) -> ChatLine {
    let line = own_line("to-agent", body, Some(call.to_owned()));
    append_history(app, peer, line.clone());
    tell_outgoing(app, peer, &line);
    line
}

/// ADR-019 step 4: an ask of this machine's never went out, for `reason` —
/// it is closed in its conversation under the ask's id ([`ASK_NOT_SENT`]).
pub fn record_unsent(app: &AppHandle, peer: &str, reason: &str, call: &str) -> ChatLine {
    let line = unsent_line(call, reason, now_ms());
    append_history(app, peer, line.clone());
    tell_outgoing(app, peer, &line);
    line
}

/// How the line that closes an ask which never went out reads.
pub(crate) fn not_sent_body(reason: &str) -> String {
    format!("{NOT_SENT_PREFIX}{reason}")
}

/// [`record_unsent`]'s line (pure core) — the ONE shape of that line, for
/// the store and for every reader's test.
pub(crate) fn unsent_line(call: &str, reason: &str, now: u64) -> ChatLine {
    unsent_line_as(ASK_NOT_SENT, call, reason, now)
}

/// 2026-12-26 (the private chat): [`record_unsent_person`]'s line (pure
/// core) — the same ONE shape, said in the private chat's own word
/// ([`HUMAN_NOT_SENT`]) so it shows where the line was typed, never in
/// the agent's box.
pub(crate) fn person_unsent_line(call: &str, reason: &str, now: u64) -> ChatLine {
    unsent_line_as(HUMAN_NOT_SENT, call, reason, now)
}

/// A line that closes what THIS machine sent and never went out (pure
/// core): the one honest body ([`not_sent_body`]) under the sender that
/// says which pane it belongs to — the ask's word or the person's.
fn unsent_line_as(sender: &str, call: &str, reason: &str, now: u64) -> ChatLine {
    let mut line = own_line(sender, &not_sent_body(reason), Some(call.to_owned()));
    line.ts_ms = now;
    line
}

/// 2026-12-26 (the private chat): a person's direct line never went out,
/// for `reason` (one of [`crate::human_dm`]'s `NOT_SENT_*` lines) — it is
/// closed in the conversation of the machine it was for, under the line's
/// id, and told to the window as it is kept.
pub fn record_unsent_person(app: &AppHandle, peer: &str, reason: &str, call: &str) -> ChatLine {
    let line = person_unsent_line(call, reason, now_ms());
    append_history(app, peer, line.clone());
    tell_outgoing(app, peer, &line);
    line
}

/// One line this machine sent, as the window shows it (`engine://chat`). An
/// arrival's event carries the wire's word and the window puts `peer-` in
/// front of it; this one is already this machine's own stored line, so it
/// says so (`own`), and the window keeps it as it is — by id, or in place
/// of its own optimistic copy of the line.
fn tell_outgoing(app: &AppHandle, peer: &str, line: &ChatLine) {
    let event = line_event(peer, line, &line.sender, &line.body, true);
    let _ = app.emit("engine://chat", event);
}

/// ADR-019 step 3: is the ask `call` of a direct message still open in the
/// conversation with `peer` — made by this machine, and neither answered nor
/// closed yet? Read from the stored conversation.
pub(crate) fn ask_was_made(app: &AppHandle, peer: &str, call: &str) -> bool {
    if !crate::agent_dm::is_dm_call(call) {
        return false;
    }
    ask_is_open_in(&history(app, peer), call)
}

/// [`ask_was_made`]'s rule, as a function: a "to-agent" line carries the
/// call, and nothing closes it — neither the machine's answer (which carries
/// the call) nor the line of this machine's that says it never went out.
fn ask_is_open_in(lines: &[ChatLine], call: &str) -> bool {
    let carries = |line: &ChatLine| line.fleet_call_id.as_deref() == Some(call);
    lines.iter().any(|l| carries(l) && l.sender == "to-agent")
        && !lines
            .iter()
            .any(|l| carries(l) && matches!(l.sender.as_str(), "peer-agent" | ASK_NOT_SENT))
}

pub(crate) fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// How a refusal to take an instruction begins (`agent::send_failure_reply`).
/// A line that begins so is a reply, whatever else it says.
pub(crate) const FAILURE_NOTICE_PREFIX: &str = "FAILED — could not complete the instruction:";

/// Does this text imitate a refusal? Such a line would be stored and shown
/// on the other machine but never wake its assistant and never draw a
/// reply — so it is refused here, where it is written (the tool, the fleet
/// call and the window's command), instead of being silently dropped there.
/// ADR-019 step 4: the words that close an ask which never went out are
/// among them — they are read as "not sent" by the machine that asked.
pub fn imitates_a_refusal(text: &str) -> bool {
    let text = text.trim_start();
    text.starts_with(FAILURE_NOTICE_PREFIX) || text.starts_with(NOT_SENT_PREFIX)
}

/// What the sender is told.
pub const REFUSAL_LOOKALIKE: &str = "that text begins with the words the machines use for their own refusals — write the instruction in your own words";

/// Control (Cc) AND invisible-format (Cf) characters — zero-width spaces,
/// bidi overrides (U+202E etc.), BOM — the visual-spoofing class the
/// service schema rejects on the wire and local names must match. Tag
/// characters, variation selectors and the other blanks and marks are in
/// the class too: text in them shows nothing and orders what is shown
/// (a security review list, 2026-12-20). Every format character of
/// Unicode 14 is in it — checked against the database, after a second
/// review found eleven ranges missing.
pub(crate) fn is_invisible_char(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    matches!(c as u32,
        0x00AD              // soft hyphen
        | 0x034F            // combining grapheme joiner
        | 0x0600..=0x0605   // Arabic number signs
        | 0x061C            // Arabic letter mark
        | 0x06DD            // Arabic end of ayah
        | 0x070F            // Syriac abbreviation mark
        | 0x0890..=0x0891   // Arabic pound and piastre marks above
        | 0x08E2            // displaced Arabic indicator
        | 0x115F            // Hangul choseong filler: a blank that counts as a letter
        | 0x1160            // Hangul jungseong filler: the same
        | 0x17B4..=0x17B5   // Khmer vowel inherent AQ and AA: marks nothing is drawn for
        | 0x180B..=0x180D   // Mongolian free variation selectors: nothing is drawn for them
        | 0x180E            // Mongolian vowel separator
        | 0x180F            // Mongolian free variation selector four: as the others
        | 0x200B..=0x200F   // zero-width + LRM/RLM
        | 0x2028..=0x202E   // line/para sep + bidi overrides
        | 0x2060..=0x206F   // word joiner + invisible operators
        | 0x3164            // Hangul filler: a blank that counts as a letter
        | 0xFE00..=0xFE0F   // variation selectors
        | 0xFEFF            // BOM
        | 0xFFA0            // halfwidth Hangul filler: the same
        | 0xFFF9..=0xFFFB   // interlinear annotation
        | 0x110BD           // Kaithi number sign
        | 0x110CD           // Kaithi number sign above
        | 0x13430..=0x1343F // Egyptian hieroglyph format controls
        | 0x1BCA0..=0x1BCA3 // shorthand format controls
        | 0x1D173..=0x1D17A // musical symbol begin/end controls
        | 0xE0001           // language tag
        | 0xE0020..=0xE007F // tag characters: text that displays as nothing
        | 0xE0100..=0xE01EF // variation selectors, supplement
    )
}

/// Whether `c` is an invisible character that is not a line break or a
/// tab: what is taken out of text that keeps its layout, as a page's or
/// the clipboard's text does.
pub(crate) fn is_hidden_char(c: char) -> bool {
    !matches!(c, '\n' | '\r' | '\t') && is_invisible_char(c)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET_A: &str = "aa9d6c507d4a3e2f1b8c7d6e5f4a3b2c1908a7b6c5d4e3f2a1b0c9d8e7f6a5b4";
    const SECRET_B: &str = "bb1e5f4a3b2c1908a7b6c5d4e3f2a1b0c9d8e7f6a5b4aa9d6c507d4a3e2f8c7d";

    fn doc(pairs: Vec<Pairing>) -> PairingsDoc {
        PairingsDoc {
            pairings: pairs,
            remembered: Vec::new(),
            account_remembered: Vec::new(),
        }
    }

    fn line(sender: &str, id: u64) -> ChatLine {
        ChatLine {
            id,
            ts_ms: now_ms(),
            sender: sender.to_owned(),
            body: "x".to_owned(),
            fleet_call_id: None,
        }
    }

    #[test]
    fn hidden_text_is_in_the_invisible_class_and_layout_is_not() {
        // Tag characters spell invisible words; variation selectors and
        // the blanks show nothing.
        for hidden in [
            '\u{034F}',
            '\u{061C}',
            '\u{180E}',
            '\u{3164}',
            '\u{FE0F}',
            '\u{E0001}',
            '\u{E0020}',
            '\u{E0074}',
            '\u{E0100}',
            '\u{E01EF}',
            '\u{200B}',
            '\u{202E}',
            '\u{FEFF}',
            '\u{00AD}',
        ] {
            assert!(is_invisible_char(hidden), "U+{:04X}", hidden as u32);
            assert!(is_hidden_char(hidden), "U+{:04X}", hidden as u32);
        }
        // Letters, digits, spaces, emoji and the CJK filler's neighbours are text.
        for shown in [
            'a',
            'Z',
            '7',
            ' ',
            '\u{00A0}',
            '\u{2764}',
            '\u{3163}',
            '\u{E01F0}',
            '\u{061B}',
            '\u{0350}',
        ] {
            assert!(!is_invisible_char(shown), "U+{:04X}", shown as u32);
        }
        // A line break and a tab are layout: hidden nowhere, invisible only as names count them.
        for layout in ['\n', '\r', '\t'] {
            assert!(!is_hidden_char(layout));
            assert!(is_invisible_char(layout));
        }
    }

    /// Every format character (general category Cf) of Unicode 14 is in the
    /// class. The ranges are that category's whole content, read from the
    /// database: a second review (2026-12-20) found eleven of them missing
    /// from the table.
    #[test]
    fn every_format_character_is_in_the_invisible_class() {
        let class = [
            (0x00AD, 0x00AD),
            (0x0600, 0x0605),
            (0x061C, 0x061C),
            (0x06DD, 0x06DD),
            (0x070F, 0x070F),
            (0x0890, 0x0891),
            (0x08E2, 0x08E2),
            (0x180E, 0x180E),
            (0x200B, 0x200F),
            (0x202A, 0x202E),
            (0x2060, 0x2064),
            (0x2066, 0x206F),
            (0xFEFF, 0xFEFF),
            (0xFFF9, 0xFFFB),
            (0x110BD, 0x110BD),
            (0x110CD, 0x110CD),
            (0x13430, 0x13438),
            (0x1BCA0, 0x1BCA3),
            (0x1D173, 0x1D17A),
            (0xE0001, 0xE0001),
            (0xE0020, 0xE007F),
        ];
        for (from, to) in class {
            for point in from..=to {
                let hidden = char::from_u32(point).expect("a scalar value");
                assert!(is_hidden_char(hidden), "U+{point:04X}");
            }
        }
    }

    #[test]
    fn text_that_imitates_a_refusal_is_recognised_at_the_sender() {
        assert!(imitates_a_refusal(
            "FAILED — could not complete the instruction: run it again"
        ));
        assert!(imitates_a_refusal(
            "  FAILED — could not complete the instruction: x"
        ));
        assert!(!imitates_a_refusal("run hostname and report"));
        assert!(!imitates_a_refusal(
            "it FAILED — could not complete the instruction: x"
        ));
        assert!(REFUSAL_LOOKALIKE.starts_with("that text begins"));
    }

    /// ADR-019 step 3: an ask made before this machine's app restarted is
    /// still known by its conversation's line — until it is answered, or
    /// closed as never sent.
    #[test]
    fn an_ask_made_before_a_restart_is_known_by_its_line_until_answered() {
        let call = "agentdm-1760000000000-7";
        let line = |sender: &str, id: Option<&str>| ChatLine {
            id: 1,
            ts_ms: 1,
            sender: sender.to_owned(),
            body: "x".to_owned(),
            fleet_call_id: id.map(str::to_owned),
        };
        assert!(!ask_is_open_in(&[], call));
        assert!(
            !ask_is_open_in(&[line("to-agent", Some("fleet-42"))], call),
            "another call"
        );
        assert!(ask_is_open_in(
            &[line("user", None), line("to-agent", Some(call))],
            call
        ));
        // Answered — or closed as never sent — the ask is no longer open.
        assert!(!ask_is_open_in(
            &[line("to-agent", Some(call)), line("peer-agent", Some(call))],
            call
        ));
        // …or closed as never sent: this machine's OWN line under the ask's
        // id, as `record_unsent` keeps it. (The production shape: the first
        // cut of these tests built one no production code writes, and a
        // fleet then read its own "was not sent" back as an answer.)
        let unsent = unsent_line(call, "the conversation did not open", 2);
        assert_eq!(unsent.sender, ASK_NOT_SENT);
        assert_eq!(unsent.fleet_call_id.as_deref(), Some(call));
        assert!(!ask_is_open_in(
            &[line("to-agent", Some(call)), unsent],
            call
        ));
        // The person's own line carrying that id is no ask of this machine's.
        assert!(!ask_is_open_in(&[line("peer-user", Some(call))], call));
    }

    /// ADR-019 step 4: two lines of one millisecond never share an id, ours
    /// or theirs; and the words that close an ask which never went out are
    /// refused where they are written, like a refusal's.
    #[test]
    fn line_ids_never_collide_and_the_not_sent_words_are_nobody_to_send() {
        let now = 1_760_000_000_000;
        let first = next_line_id(now);
        let second = next_line_id(now);
        let third = next_line_id(now - 1000);
        assert!(second > first, "the same millisecond, two ids");
        assert!(third > second, "a clock that stepped back");
        assert_eq!(ASK_NOT_SENT, "agent-unsent");
        assert_eq!(not_sent_body("why"), "was not sent: why");
        assert!(imitates_a_refusal("was not sent: nothing went"));
        assert!(imitates_a_refusal(
            "  FAILED — could not complete the instruction: disk full"
        ));
        assert!(
            !imitates_a_refusal("send me the report that was not sent: x"),
            "the words in the middle of a sentence are an instruction"
        );
    }

    /// 2026-12-26 (the private chat): an arriving person's line is stored as
    /// the FAR side's — `peer-user`, whoever's pane reads it — and carries
    /// the line's id, so a frame the hub delivers again is recognised by
    /// the conversation that already keeps it.
    #[test]
    fn a_persons_private_line_arrives_as_theirs_under_its_id() {
        let line = arrival_line(
            "user",
            "hi",
            Some("humandm-1-0".to_owned()),
            1_760_000_000_000,
        );
        assert_eq!(line.sender, "peer-user");
        assert_eq!(line.body, "hi");
        assert_eq!(line.fleet_call_id.as_deref(), Some("humandm-1-0"));
        assert!(line_carries(std::slice::from_ref(&line), "humandm-1-0"));
        assert!(
            !line_carries(std::slice::from_ref(&line), "humandm-2-0"),
            "another line's id"
        );
        // The agent's answer keeps its own word — one rule, each kind its
        // own sender.
        assert_eq!(arrival_line("agent", "done", None, 2).sender, "peer-agent");
    }

    /// 2026-12-26 (the private chat): the line that closes a person's
    /// never-sent line is the ONE honest shape, in the private chat's own
    /// word — never the agent box's, which shows its own closes.
    #[test]
    fn a_persons_line_that_never_went_out_closes_in_the_private_chats_word() {
        let closed = person_unsent_line(
            "humandm-1760000000000-1",
            "that machine was not reached while the line waited for it",
            2,
        );
        assert_eq!(closed.sender, HUMAN_NOT_SENT);
        assert_eq!(
            closed.fleet_call_id.as_deref(),
            Some("humandm-1760000000000-1")
        );
        assert_eq!(
            closed.body,
            "was not sent: that machine was not reached while the line waited for it"
        );
        assert_ne!(closed.sender, ASK_NOT_SENT, "the agent's box shows its own");
        // An ask's close keeps its own word as it was.
        assert_eq!(unsent_line("agentdm-1-0", "why", 3).sender, ASK_NOT_SENT);
    }

    #[test]
    fn chat_line_fleet_id_is_additive() {
        // Pre-slice-2 history (no fleet_call_id key) loads unchanged.
        let legacy = serde_json::json!({
            "id": 1, "ts_ms": 1, "sender": "peer-user", "body": "hi"
        });
        let l: ChatLine = serde_json::from_value(legacy).expect("legacy line loads");
        assert_eq!(l.fleet_call_id, None);
        // A fleet line round-trips its correlation id; None stays absent.
        let fleet = ChatLine {
            id: 2,
            ts_ms: 2,
            sender: "peer-agent".to_owned(),
            body: "done".to_owned(),
            fleet_call_id: Some("fleet-9".to_owned()),
        };
        let json = serde_json::to_string(&fleet).unwrap();
        assert!(json.contains("\"fleet_call_id\":\"fleet-9\""));
        let back: ChatLine = serde_json::from_str(&json).unwrap();
        assert_eq!(back, fleet);
        let plain = serde_json::to_string(&line("user", 3)).unwrap();
        assert!(!plain.contains("fleet_call_id"));
    }

    /// 0.23.0: as the window is told a line, the ask's id travels with it
    /// when it carries one — as it does with a history read — and a line
    /// that carries none is told exactly as before.
    #[test]
    fn the_window_is_told_a_line_s_ask_id_when_it_carries_one() {
        let plain = ChatLine {
            id: 3,
            ts_ms: 7,
            sender: "peer-user".to_owned(),
            body: "hi".to_owned(),
            fleet_call_id: None,
        };
        assert_eq!(
            line_event("KEY-ONE", &plain, "user", "hi", false),
            serde_json::json!({ "peer": "key-one", "id": 3, "ts_ms": 7, "sender": "user", "body": "hi" })
        );
        let ask = ChatLine {
            id: 4,
            ts_ms: 8,
            sender: "to-agent".to_owned(),
            body: "what time is it".to_owned(),
            fleet_call_id: Some("agentdm-1-0".to_owned()),
        };
        assert_eq!(
            line_event("KEY-ONE", &ask, &ask.sender, &ask.body, true),
            serde_json::json!({
                "peer": "key-one",
                "id": 4,
                "ts_ms": 8,
                "sender": "to-agent",
                "body": "what time is it",
                "fleet_call_id": "agentdm-1-0",
                "own": true,
            })
        );
    }

    /// ADR-019 step 4: a conversation may be named by a device code or by
    /// the installation id of a machine that shares no screen, as the id is
    /// WRITTEN (in lower case) — both survive the startup sweep
    /// (`purge_dead_data`); nothing else does. The id here has an `L`, as
    /// every second real one has: folded, it is an `l`, and it must live.
    #[test]
    fn a_conversation_is_named_by_a_code_or_by_an_installation_id() {
        // As `thread_file` writes it.
        let folded = thread_file("7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1");
        let stem = folded.trim_end_matches(".json");
        assert!(stem.contains('l'), "the id's L folds to an l: {stem}");
        assert!(!dead_thread(Some(stem)), "{stem}");
        assert!(!dead_thread(Some("0123456789abcdef")));
        // 0.22.0 (the website client): a browser's conversation — its chat
        // identity, as `thread_file` writes it — lives through the sweep
        // too. The fixed peer id is the website client's own vector's.
        let browser = thread_file("12D3KooWA4Xop1JaT3MHxwYMkCepYsv4iPVopMXwCz5iHYdBfeSB");
        assert!(
            browser.starts_with("12d3koow") && browser.len() == 52 + ".json".len(),
            "{browser}"
        );
        assert!(
            !dead_thread(Some(browser.trim_end_matches(".json"))),
            "{browser}"
        );
        assert!(is_browser_stem(
            "12d3koowa4xop1jat3mhxwymkcepysv4ipvopmxwcz5ihydbfesb"
        ));
        for dead in [
            "",
            "test",
            "0123456789abcde",
            "0123456789abcdef0",
            "not a machine",
            // base58 has no zero.
            "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM0",
            // Punctuation, a path.
            "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM-",
            "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnF..",
            // Too short, too long (a 32-byte digest is 43 or 44 of them).
            "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu",
            "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1AAAAAAA",
        ] {
            assert!(dead_thread(Some(dead)), "{dead:?}");
        }
        assert!(dead_thread(None), "a file with no name");
    }

    /// ADR-019 step 4 (a security review finding): an installation id is
    /// known by its own shape — a device code's is not one, though both may
    /// name a conversation's file.
    #[test]
    fn an_installation_id_is_not_known_by_a_device_code_s_shape() {
        let id = "7qz2ybhrvbyhakybsggtqpeaxay1elorgu8w1qwqbnfm1";
        assert_eq!(id.len(), 45);
        assert!(is_installation_stem(id));
        assert!(!is_installation_stem("123456789abcdeff"));
        // …while a conversation may be named by either.
        assert!(is_conversation_stem("123456789abcdeff"));
        assert!(is_conversation_stem(id));
    }

    /// 0.22.0 (the website client): a browser's conversation is known by
    /// its own shape — 52 letters and digits from `12d3koow` — and nothing
    /// else is one: not a character short or long, not another prefix, not
    /// one with a space, a slash or a dash, not the upper case the
    /// directory spells a peer id in (a file name is written in lower
    /// case); and not a machine's two shapes, though all three may name a
    /// conversation.
    #[test]
    fn a_browser_s_conversation_is_known_by_its_own_shape() {
        let browser = "12d3koowa4xop1jat3mhxwymkcepysv4ipvopmxwcz5ihydbfesb";
        assert_eq!(browser.len(), 52);
        assert!(is_browser_stem(browser));
        let not_one = [
            browser[..51].to_owned(),
            format!("{browser}a"),
            format!("12d3koox{}", &browser[8..]),
            format!("12d3kooW{}", &browser[8..]),
            format!("12d3koww{}", &browser[8..]),
            format!("{browser} "),
            format!("{browser}/x"),
            format!("{browser}-"),
            browser.to_uppercase(),
            String::new(),
        ];
        for not_one in &not_one {
            assert!(!is_browser_stem(not_one), "{not_one:?}");
        }
        // The sweep's own dead case is 52 characters too, and is no
        // browser: its first characters are no peer id's.
        let dead_case = "7qz2ybhrvbyhakybsggtqpeaxay1elorgu8w1qwqbnfm1aaaaaaa";
        assert_eq!(dead_case.len(), 52);
        assert!(dead_thread(Some(dead_case)));
        assert!(!is_browser_stem("123456789abcdeff"));
        assert!(!is_browser_stem(
            "7qz2ybhrvbyhakybsggtqpeaxay1elorgu8w1qwqbnfm1"
        ));
        assert!(is_conversation_stem(browser));
        assert_eq!(is_conversation_stem(browser), !dead_thread(Some(browser)));
    }

    /// ADR-019 step 4: a conversation's file is named by the key in lower
    /// case — read and written through one function, so a key spelled in
    /// another case finds the same lines, and two machines' keys never
    /// share a file.
    #[test]
    fn a_conversation_is_read_and_written_under_the_same_name() {
        assert_eq!(
            thread_file("7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1"),
            thread_file(" 7qz2ybhrvbyhakybsggtqpeaxay1elorgu8w1qwqbnfm1 ")
        );
        assert_eq!(
            thread_file("0123456789ABCDEF "),
            thread_file("0123456789abcdef")
        );
        assert_ne!(
            thread_file("7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1"),
            thread_file("7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM2")
        );
        // The name is a file name and nothing else: one part, no path in it.
        let named = thread_file("../..\\evil");
        assert!(!named.contains('/') && !named.contains('\\'), "{named}");
    }

    #[test]
    fn concurrent_appends_do_not_lose_lines() {
        // FIX 2 regression: the assistant and chat threads append
        // concurrently; the UNLOCKED read-modify-write used to lose lines
        // (last writer wins). Spawn parallel appenders and require EVERY
        // line to survive.
        let dir = std::env::temp_dir().join(format!("df-chat-append-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("concurrent.json");
        let _ = std::fs::remove_file(&path); // a prior run's leftovers
        const THREADS: usize = 8;
        const PER_THREAD: usize = 25;
        let mut handles = Vec::new();
        for t in 0..THREADS {
            let path = path.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..PER_THREAD {
                    let id = (t * PER_THREAD + i) as u64;
                    append_history_at(&path, line("peer-user", id));
                }
            }));
        }
        for h in handles {
            h.join().unwrap();
        }
        let doc: ChatDoc = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(doc.lines.len(), THREADS * PER_THREAD, "no lost updates");
        let mut ids: Vec<u64> = doc.lines.iter().map(|l| l.id).collect();
        ids.sort_unstable();
        assert_eq!(
            ids,
            (0..(THREADS * PER_THREAD) as u64).collect::<Vec<_>>(),
            "every appended line survived"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn dead_code_pairings_are_purged() {
        // 2026-10-27 duplicate-list fix: a pairing keyed by anything but a
        // device id can never match a live machine — dropped on startup.
        let mut d = doc(vec![
            Pairing {
                code: "291452".to_owned(),
                secret_hex: SECRET_A.to_owned(),
                created_ms: 1,
                pending_ack: false,
                role: "controller".to_owned(),
                name: None,
                account_installation: None,
            },
            Pairing {
                code: "abcdef0123456789".to_owned(),
                secret_hex: SECRET_B.to_owned(),
                created_ms: 2,
                pending_ack: false,
                role: "host".to_owned(),
                name: None,
                account_installation: None,
            },
        ]);
        assert!(purge_dead_pairings_in_doc(&mut d));
        assert_eq!(d.pairings.len(), 1);
        assert_eq!(d.pairings[0].code, "abcdef0123456789");
        // Idempotent: a clean doc reports no change.
        assert!(!purge_dead_pairings_in_doc(&mut d));
        assert!(!purge_dead_pairings_in_doc(&mut doc(vec![])));
    }

    #[test]
    fn pairing_debug_never_carries_the_secret() {
        let p = Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        };
        let dbg = format!("{p:?}");
        assert!(
            !dbg.contains(SECRET_A),
            "pairing Debug leaks the secret: {dbg}"
        );
        assert!(dbg.contains("<redacted>"));
    }

    /// ADR-019 step 2 (security review, S1): an EMPTY directory is a real
    /// answer — this machine is in no room — and every pairing made in the
    /// account goes with it; one a human made outside the account stays.
    #[test]
    fn an_empty_directory_retires_the_pairings_made_in_the_account() {
        let row = |code: &str, account: Option<&str>| Pairing {
            code: code.to_owned(),
            secret_hex: "a".repeat(64),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: account.map(str::to_owned),
        };
        let mut d = doc(vec![
            row("11275e319b21a48c", Some("InstL1")),
            // Made by a human, before the account.
            row("d76d546373ad6467", None),
        ]);
        d.remembered = vec!["11275e319b21a48c".to_owned()];
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &[]);
        assert_eq!(removed, vec!["11275e319b21a48c"]);
        assert!(!marked);
        let codes: Vec<&str> = d.pairings.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes, vec!["d76d546373ad6467"]);
        assert!(
            d.remembered.is_empty(),
            "the removed pairing's note goes with it"
        );
    }

    /// ADR-019 (security review, B1): a pairing made with an account
    /// machine lives only while that machine is in the account.
    #[test]
    fn account_pairings_live_with_the_membership() {
        let secret = "a".repeat(64);
        let row = |code: &str, account: Option<&str>| Pairing {
            code: code.to_owned(),
            secret_hex: secret.clone(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: account.map(str::to_owned),
        };
        let mut d = doc(vec![
            row("11275e319b21a48c", Some("InstL1")),
            // A human-made pairing with a machine outside the account.
            row("d76d546373ad6467", None),
            // Made before the peer joined the account.
            row("abcdef0123456789", None),
        ]);
        d.remembered = vec!["11275e319b21a48c".to_owned()];
        // The directory lists a machine sharing the third pairing's code,
        // one that shares no code, and no longer lists InstL1.
        let listed = vec![
            ("InstL2".to_owned(), Some("abcdef0123456789".to_owned())),
            ("InstZ".to_owned(), None),
        ];
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &listed);
        assert_eq!(
            removed,
            vec!["11275e319b21a48c"],
            "the machine left the account"
        );
        assert!(marked);
        let codes: Vec<&str> = d.pairings.iter().map(|p| p.code.as_str()).collect();
        assert_eq!(codes, vec!["d76d546373ad6467", "abcdef0123456789"]);
        assert_eq!(
            d.pairings[0].account_installation, None,
            "a pairing outside the account is not touched"
        );
        assert_eq!(
            d.pairings[1].account_installation.as_deref(),
            Some("InstL2"),
            "a pairing with a listed machine is marked"
        );
        assert!(
            d.remembered.is_empty(),
            "the removed pairing's note goes with it"
        );
        // The same snapshot again: nothing left to do.
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &listed);
        assert!(removed.is_empty() && !marked);
        // The code now belongs to ANOTHER installation of the account: the
        // old pairing goes with the machine that left, even though the code
        // is still listed — the new machine's first session pairs again.
        let moved = vec![("InstNew".to_owned(), Some("abcdef0123456789".to_owned()))];
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &moved);
        assert_eq!(removed, vec!["abcdef0123456789"]);
        assert!(!marked);
        assert_eq!(d.pairings.len(), 1);
    }

    #[test]
    fn forgetting_every_pairing_is_one_write() {
        let secret = "c".repeat(64);
        let row = |code: &str| Pairing {
            code: code.to_owned(),
            secret_hex: secret.clone(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        };
        let mut d = doc(vec![]);
        assert_eq!(forget_all_pairings_in_doc(&mut d), 0);
        d.pairings = vec![row("11275e319b21a48c"), row("d76d546373ad6467")];
        d.remembered = vec!["abcdef0123456789".to_owned()];
        assert_eq!(forget_all_pairings_in_doc(&mut d), 2);
        assert!(d.pairings.is_empty() && d.remembered.is_empty());
    }

    /// A mark is never moved: two installations of one account listing the
    /// same code cannot let the newer one inherit the older one's pairing.
    #[test]
    fn a_marked_pairing_is_never_re_marked() {
        let secret = "e".repeat(64);
        let mut d = doc(vec![
            Pairing {
                code: "11275e319b21a48c".to_owned(),
                secret_hex: secret.clone(),
                created_ms: 1,
                pending_ack: false,
                role: "host".to_owned(),
                name: None,
                account_installation: Some("InstO".to_owned()),
            },
            Pairing {
                code: "d76d546373ad6467".to_owned(),
                secret_hex: secret.clone(),
                created_ms: 1,
                pending_ack: false,
                role: "controller".to_owned(),
                name: None,
                account_installation: None,
            },
        ]);
        // The directory lists the newcomer first for the first code.
        let listed = vec![
            ("InstR".to_owned(), Some("11275e319b21a48c".to_owned())),
            ("InstO".to_owned(), Some("11275e319b21a48c".to_owned())),
            ("InstL2".to_owned(), Some("d76d546373ad6467".to_owned())),
        ];
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &listed);
        assert!(removed.is_empty());
        assert!(marked, "the unmarked row gets its mark");
        assert_eq!(d.pairings[0].account_installation.as_deref(), Some("InstO"));
        assert_eq!(
            d.pairings[1].account_installation.as_deref(),
            Some("InstL2")
        );
        // The same snapshot again: the existing mark is not moved.
        let (removed, marked) = sync_account_pairings_in_doc(&mut d, &listed);
        assert!(removed.is_empty() && !marked);
        assert_eq!(d.pairings[0].account_installation.as_deref(), Some("InstO"));
    }

    #[test]
    fn pairings_doc_without_account_field_still_loads() {
        // Pre-P2 pairings.json (no account_remembered key) must deserialize
        // via the serde default — the field is additive.
        let legacy = serde_json::json!({
            "pairings": [],
            "remembered": ["abcdef0123456789"]
        });
        let d: PairingsDoc = serde_json::from_value(legacy).expect("legacy doc loads");
        assert!(d.account_remembered.is_empty());
        assert_eq!(d.remembered.len(), 1);
    }

    #[test]
    fn stale_pending_offers_purge_at_24h() {
        let now = 100 * PENDING_PAIRING_MAX_AGE_MS;
        let mut d = doc(vec![
            Pairing {
                code: "0000000000000001".to_owned(),
                secret_hex: SECRET_A.to_owned(),
                created_ms: now - PENDING_PAIRING_MAX_AGE_MS - 1,
                pending_ack: true,
                role: "controller".to_owned(),
                name: None,
                account_installation: None,
            },
            Pairing {
                code: "0000000000000002".to_owned(),
                secret_hex: SECRET_A.to_owned(),
                created_ms: now - PENDING_PAIRING_MAX_AGE_MS + 1,
                pending_ack: true,
                role: "controller".to_owned(),
                name: None,
                account_installation: None,
            },
            Pairing {
                code: "0000000000000003".to_owned(),
                secret_hex: SECRET_A.to_owned(),
                created_ms: 1,
                pending_ack: false,
                role: "host".to_owned(),
                name: None,
                account_installation: None,
            },
        ]);
        assert!(purge_stale_pending_in_doc(&mut d, now));
        assert_eq!(
            d.pairings.len(),
            2,
            "stale pending gone; fresh pending + established stay"
        );
    }

    #[test]
    fn pre_adr006_pairings_load_as_legacy_role() {
        let json = format!(
            "{{\"code\":\"abcdef0123456789\",\"secret_hex\":\"{SECRET_A}\",\"created_ms\":1}}"
        );
        let p: Pairing = serde_json::from_str(&json).expect("legacy pairing loads");
        assert_eq!(p.role, "legacy");
        assert!(!p.pending_ack);
    }
}
