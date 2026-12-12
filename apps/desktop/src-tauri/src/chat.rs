//! Machine chat + pairing (ADR-005 §3–§5, RD-022/RD-023).
//!
//! Responsibilities:
//! - **Pairing store** (`pairings.json`): peer code → 32-byte secret hex,
//!   established automatically on the first session (controller offers,
//!   host acks; the session's consent click was the trust ceremony).
//! - **Standing remember-intent** (ADR-006 amendment, 2026-10-28): the
//!   "Always allow" click is durable from the moment it happens — if the
//!   controller's `PairOffer` was lost to a short session, the intent
//!   completes the pairing in the next accepted session instead of
//!   silently voiding the click.
//! - **Chat history** (`chat/<code>.json`): bounded per-peer message log.
//! - **Out-of-session inbox** (`/api/chat` on the signaling service):
//!   envelopes sealed with AES-256-GCM under the pairing secret — the
//!   service stores ciphertext only (invariant 2, ADR-003's widened
//!   reading). A slow poller drains the inbox while the app runs.
//! - **Silent reconnect** (user decision, 2026-10-24): a consent prompt
//!   from a paired controller auto-accepts — full control once connected.
//!
//! Invariant 6: chat bodies are user text — never logged; the pairing
//! secret never appears in logs or events.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tauri::{AppHandle, Emitter, Manager};

/// A pairing secret in transit (ADR-006): `Debug` is redacted so the
/// secret can ride `EngineCmd` without becoming loggable (invariant 6).
#[derive(Clone)]
pub struct PairingSecret(pub String);

impl core::fmt::Debug for PairingSecret {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("PairingSecret(<redacted>)")
    }
}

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

/// Host-side pairing-ceremony state (ADR-006). The consent click happens
/// BEFORE the controller's PairOffer arrives (the offer is sent on session
/// establishment), so the host records its DECISION at click time and
/// applies it when the offer lands: persist + ack only on an
/// accept-with-remember; otherwise the offer is dropped un-acked. Nothing
/// touches `pairings.json` before the owner's explicit choice. Also
/// carries the prompt-flood cooldowns (explicit reject: 5 min; timeout:
/// 60 s; in-memory, cleared on restart, bounded server-side by the
/// send-path rate limits).
#[derive(Default)]
pub struct TrustState {
    /// The recorded consent decision for the current session:
    /// (controller code, remember?, wire requester name). The name
    /// (ADR-009) is cached onto the host-role pairing row when the
    /// controller's PairOffer lands.
    pub decision: Option<(String, bool, Option<String>)>,
    /// ADR-019: (controller code, proven account installation) of the
    /// request this host just accepted because the requester is a machine
    /// of the account. Consumed with the offer, so the pairing row is marked
    /// as account-made and lives only while that machine is in the account
    /// (security review, B1).
    pub accepted_account: Option<(String, String)>,
    /// The consent prompt currently (or last) shown: (controller, accepted,
    /// rejected) — resolved by the accept command, the reject command, or
    /// host-state inference for the timeout.
    pub prompt: Option<(String, bool, bool)>,
    /// When the prompt on screen went up (epoch ms). The timeout cooldown
    /// has to tell an expired prompt from one the requester cancelled.
    pub prompt_shown_ms: u64,
    /// controller code -> blocked-until epoch ms.
    pub block_until: std::collections::HashMap<String, u64>,
    /// The outbound pairing offer our own `connect` owes this peer
    /// (ADR-006 amendment, 2026-10-28). Set by every connect this machine
    /// starts — the window's Control, the assistant's `connect` tool, the
    /// `--mcp` bridge ([`owe_pair_offer`]) — and consumed at session
    /// establishment, by the CONTROLLER side only
    /// ([`owed_offer_applies`]); dropped when the controller is back at
    /// rest. Without it the establish handler could not tell its role
    /// apart and the host minted spurious offers toward its controller,
    /// cross-wiring the two sides' secrets.
    pub owed_pair_offer: Option<String>,
    /// Prompt-flood follow-up (post-0.10.2 security review): timestamps
    /// of prompts shown to UNVERIFIED requesters (unpaired AND
    /// paired-without-valid-proof — both land on the prompt path), pruned
    /// to the flood window. The per-controller cooldowns above key on
    /// device ids an attacker freely rotates; this bounds the aggregate
    /// no matter how many fresh ids arrive.
    pub untrusted_prompt_times: std::collections::VecDeque<u64>,
    /// ADR-013 P2: when the prompt on screen is an ACCOUNT-scope proof
    /// prompt, the proven installation id (set with the prompt, consumed
    /// by the accept/decline commands to remember/revoke the account
    /// intent). `None` on ordinary pairing prompts.
    pub prompt_account: Option<String>,
}

/// Prompt-flood cooldown after an explicit user reject (ADR-006 B3).
pub const REJECT_COOLDOWN_MS: u64 = 5 * 60 * 1000;
/// Cooldown after a consent timeout (the prompt expired unanswered).
pub const TIMEOUT_COOLDOWN_MS: u64 = 60 * 1000;
/// How long the host keeps a consent prompt up (the session machines'
/// default `consent_timeout_ms`, mirrored here for the cooldown below).
const CONSENT_PROMPT_WINDOW_MS: u64 = 30_000;
/// An unanswered prompt counts as a TIMEOUT once it has been up this long.
/// A request cancelled or cut short before that is not a timeout and must
/// not put its requester on the cooldown.
const CONSENT_TIMEOUT_MIN_AGE_MS: u64 = CONSENT_PROMPT_WINDOW_MS - 2_000;
/// How long an unanswered ask to a peer's assistant keeps expecting its
/// reply. Past it the ask is presumed lost, and a later agent-authored
/// arrival from that machine is an instruction again — it must wake.
pub const ASK_REPLY_WINDOW_MS: u64 = 10 * 60 * 1000;
/// Controller-side pending offers older than this are purged on read.
pub const PENDING_PAIRING_MAX_AGE_MS: u64 = 24 * 60 * 60 * 1000;
/// Global prompt budget (prompt-flood follow-up, post-0.10.2): at most
/// this many prompts for UNVERIFIED requesters per hour, across ALL ids — beyond it the
/// host quietly auto-rejects instead of flashing the window. Generous
/// for a family (a couple of machines, a few retries), fatal for an
/// id-rotating flood: one pending prompt at a time means the attacker's
/// ceiling is LIMIT prompts per hour either way.
pub const PROMPT_FLOOD_GLOBAL_LIMIT: usize = 10;
/// The budget's sliding window (1 hour).
pub const PROMPT_FLOOD_WINDOW_MS: u64 = 60 * 60 * 1000;
/// Hard memory cap on the timestamp deque (invariant-3 paranoia: the
/// window prune already bounds it; this is the belt to those braces).
const PROMPT_FLOOD_TIMES_CAP: usize = 64;

impl TrustState {
    pub fn blocked(&self, controller: &str, now: u64) -> bool {
        self.block_until
            .get(controller)
            .is_some_and(|until| *until > now)
    }

    pub fn block(&mut self, controller: &str, until_ms: u64) {
        self.block_until.insert(controller.to_owned(), until_ms);
    }

    /// Forget expired blocks (bounded memory).
    pub fn sweep(&mut self, now: u64) {
        self.block_until.retain(|_, until| *until > now);
    }

    /// A consent prompt is on screen and nobody has answered it. (The
    /// assistant's own-screen tools refuse to act while this is true:
    /// consent is the human's decision, ADR-015.)
    pub fn consent_unanswered(&self) -> bool {
        self.prompt
            .as_ref()
            .is_some_and(|(_, accepted, rejected)| !accepted && !rejected)
    }

    /// ADR-006 B3, the timeout half, as a pure step: the host left
    /// `ConsentPrompted` without an accept or an explicit reject. Only a
    /// prompt that had been up for (almost) the whole consent window
    /// expired — that requester goes on the timeout cooldown so it cannot
    /// re-spam prompts. A prompt the requester cancelled, or one cut short
    /// by "Stop sharing" or a collision, cools nobody down: the next
    /// attempt is a legitimate one. The prompt's account claim dies with
    /// the prompt either way (ADR-013 P2: a later accept for a different
    /// machine must never arm an intent the user never answered). Returns
    /// the controller that was put on cooldown, if any.
    ///
    /// Until 2026-11-27 this never ran: the engine names the machine
    /// `"host"` (lowercase, `MachineKind::name`) and the caller compared
    /// against `"Host"`.
    pub fn note_host_back_online(&mut self, now: u64) -> Option<String> {
        self.sweep(now);
        self.prompt_account = None;
        let (controller, accepted, rejected) = self.prompt.take()?;
        let expired = now.saturating_sub(self.prompt_shown_ms) >= CONSENT_TIMEOUT_MIN_AGE_MS;
        if accepted || rejected || !expired || self.blocked(&controller, now) {
            return None;
        }
        self.block(&controller, now + TIMEOUT_COOLDOWN_MS);
        Some(controller)
    }

    /// Global prompt budget: call before showing a prompt to an
    /// UNPAIRED controller. Records the prompt and returns true while
    /// the last-hour count is under the limit; false means the budget is
    /// spent — auto-reject without prompting (the same silent path as
    /// the per-controller cooldown). Paired-and-proven reconnects never
    /// prompt and never touch this.
    pub fn prompt_budget_ok(&mut self, now: u64) -> bool {
        let window_start = now.saturating_sub(PROMPT_FLOOD_WINDOW_MS);
        while self
            .untrusted_prompt_times
            .front()
            .is_some_and(|t| *t < window_start)
        {
            self.untrusted_prompt_times.pop_front();
        }
        if self.untrusted_prompt_times.len() >= PROMPT_FLOOD_GLOBAL_LIMIT {
            return false;
        }
        self.untrusted_prompt_times.push_back(now);
        if self.untrusted_prompt_times.len() > PROMPT_FLOOD_TIMES_CAP {
            self.untrusted_prompt_times.pop_front();
        }
        true
    }
}

/// Cap on standing remember-intents (ADR-006 amendment, 2026-10-28).
/// Each intent is one 16-hex device id armed by an explicit "Always
/// allow" click; the cap is pure paranoia (invariant-3 discipline), the
/// real bound is how many machines the owner clicks Always for.
const REMEMBERED_CAP: usize = 32;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
struct PairingsDoc {
    pairings: Vec<Pairing>,
    /// Device ids with a standing "Always allow" whose pairing offer has
    /// not completed yet (ADR-006 amendment, 2026-10-28 — see
    /// [`remember_intent`]). The click is durable from the moment it
    /// happens; the secret lands only when the controller's `PairOffer`
    /// finally arrives in an accepted session.
    #[serde(default)]
    remembered: Vec<String>,
    /// ADR-013 P2: installation ids with a standing "Always allow" for
    /// their ACCOUNT-scope proofs (account-scoped remote control's
    /// consent-once). Keyed by the proof's self-certifying installation
    /// id — not the claimable signaling device id — so a re-keyed or
    /// revoked installation loses trust by construction (its id can never
    /// be re-earned by a different key).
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

// ADR-006 §7 (code-review B1): the chat-inbox envelope contract is owned
// by `crates/protocol::chat` — this module re-exports it so the historical
// call sites keep working while the duplicate definition is gone.
// ADR-013 P3 slice 2 adds the v2 sealed payload (the authoritative agent
// bit + fleet correlation id ride INSIDE the ciphertext).
pub use protocol::chat::{
    CHAT_PAYLOAD_KIND, CHAT_PAYLOAD_VERSION_V2, CHAT_PROTOCOL_VERSION, ChatEnvelope, ChatPayload,
};

// ---------------------------------------------------------------------------
// Storage (locks: take the store lock only; never inside the engine lock)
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

pub fn pairing_for(app: &AppHandle, code: &str) -> Option<Pairing> {
    purge_stale_pending(app);
    established_pairing(&read_pairings(app).pairings, code)
}

/// The established pairing for `code`, compared as one spelling of the
/// code (rows are stored normalized). Until 2026-11-28 the comparison was
/// exact: a controller that spelled a trusted machine's id in another case
/// read as a stranger here, while everything after it — the intent, the
/// rows — normalized, so on a no-ask host its offer replaced the trusted
/// machine's secret (security review, F1).
fn established_pairing(pairings: &[Pairing], code: &str) -> Option<Pairing> {
    let code = crate::store::normalize_machine_code(code);
    pairings
        .iter()
        .find(|p| p.code == code && !p.pending_ack)
        .cloned()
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

/// Host side: store a pairing offered by a controller — but only on the
/// owner's explicit "remember" choice (ADR-006). An ESTABLISHED (non-
/// pending) pairing is never *silently* overwritten: re-pairing is either
/// an explicit removal (Trusted machines) or — since the 2026-10-28
/// amendment — a fresh human "Always allow" click for this machine
/// (`human_backed`), which replaces a stale secret so a controller
/// reinstall or a lost `PairAck` cannot strand both sides at endless
/// consent prompts. A squatter holding the id gains nothing: their fresh
/// secret reaches this path only after a human clicked Allow for this
/// very device id in that session. Returns whether the OFFERED secret is
/// the live stored one — the caller acks the offer only when true (acking
/// a secret we refused to store would desync both sides' "trusted"
/// forever).
pub fn record_pairing(
    app: &AppHandle,
    code: &str,
    secret_hex: &str,
    human_backed: bool,
    account: Option<&str>,
) -> bool {
    let mut doc = read_pairings(app);
    let recorded = record_pairing_in_doc(&mut doc, code, secret_hex, now_ms(), human_backed);
    // ADR-019: an offer the host accepted because the controller is a
    // machine of the account marks the row with that installation.
    if recorded && let Some(installation) = account {
        stamp_account_pairing_in_doc(&mut doc, code, installation);
    }
    if recorded {
        write_pairings(app, &doc);
    }
    recorded
}

/// ADR-019: mark the pairing `code` as made with the account machine
/// `installation` (see [`Pairing::account_installation`]). Only a row that
/// carries no mark yet is marked — a mark is never moved to another
/// installation (security review: two installations can list one code, and
/// a newcomer must not inherit the trust made with the older one). False
/// when there is no such row or no mark was added.
fn stamp_account_pairing_in_doc(doc: &mut PairingsDoc, code: &str, installation: &str) -> bool {
    let code = code.trim().to_lowercase();
    match doc.pairings.iter_mut().find(|p| p.code == code) {
        Some(pairing) if pairing.account_installation.is_none() => {
            pairing.account_installation = Some(installation.to_owned());
            true
        }
        _ => false,
    }
}

/// Mark an existing pairing as made with the account machine `installation`
/// (a verified reconnect that also proved a current membership).
pub fn mark_pairing_account(app: &AppHandle, code: &str, installation: &str) {
    let mut doc = read_pairings(app);
    if stamp_account_pairing_in_doc(&mut doc, code, installation) {
        write_pairings(app, &doc);
    }
}

/// ADR-019 (security review, S2): may a request be accepted on account
/// trust, proven by `proven` (the installation that signed a valid account
/// proof and asks with its listed code)? Only when this machine holds no
/// pairing for that code, or holds one that is that very installation's
/// own. Never over a row another installation made, nor over one a human
/// made before the account (an unmarked row) — those keep their meaning.
pub fn account_path_allowed(pairing: Option<&Pairing>, proven: Option<&str>) -> bool {
    match (pairing, proven) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(row), Some(installation)) => {
            row.account_installation.as_deref() == Some(installation)
        }
    }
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

/// ADR-019: may this pairing still vouch for a connect from `code`? A
/// pairing a human made outside the account always may. One made with a
/// machine of the account only while that machine is in our directory
/// snapshot and asks with the code the directory lists for it (a machine
/// with sharing off lists none, and then its code is not checked).
pub fn pairing_still_trusted(app: &AppHandle, pairing: &Pairing, code: &str) -> bool {
    match pairing.account_installation.as_deref() {
        None => true,
        Some(installation) => app
            .state::<crate::commands::AppServices>()
            .account_directory
            .member_asks_as(installation, code),
    }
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

/// Pure core of [`record_pairing`] (testable without an app handle).
/// Consumes the standing remember-intent for `code` on every success.
fn record_pairing_in_doc(
    doc: &mut PairingsDoc,
    code: &str,
    secret_hex: &str,
    now: u64,
    human_backed: bool,
) -> bool {
    let code = code.trim().to_lowercase();
    let valid = secret_hex.len() == 64 && secret_hex.chars().all(|c| c.is_ascii_hexdigit());
    if !valid {
        return false; // malformed offers are ignored, never stored
    }
    match doc.pairings.iter_mut().find(|p| p.code == code) {
        Some(existing) => {
            if !existing.pending_ack {
                if existing.secret_hex == secret_hex {
                    // Same secret re-offered: live, nothing to change.
                } else if human_backed {
                    // Fresh human "Always allow" backs the new secret —
                    // replace the stale one (controller reinstall / lost
                    // ack); refusing here is what stranded pairings at
                    // endless prompts before the amendment.
                    existing.secret_hex = secret_hex.to_owned();
                    existing.role = "host".to_owned();
                } else {
                    // Established pairing + unbacked different secret:
                    // refuse (the existing trust stands; re-pairing needs
                    // an explicit remove or a fresh Always-allow click).
                    return false;
                }
            } else {
                existing.secret_hex = secret_hex.to_owned();
                existing.pending_ack = false;
                existing.role = "host".to_owned();
                existing.created_ms = now;
            }
        }
        None => doc.pairings.push(Pairing {
            code: code.clone(),
            secret_hex: secret_hex.to_owned(),
            created_ms: now,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }),
    }
    doc.remembered.retain(|c| c != &code);
    true
}

/// Control (Cc) AND invisible-format (Cf) characters — zero-width spaces,
/// bidi overrides (U+202E etc.), BOM — the visual-spoofing class the
/// service schema rejects on the wire and local names must match.
pub(crate) fn is_invisible_char(c: char) -> bool {
    if c.is_control() {
        return true;
    }
    matches!(c as u32,
        0x00AD            // soft hyphen
        | 0x200B..=0x200F // zero-width + LRM/RLM
        | 0x2028..=0x202E // line/para sep + bidi overrides
        | 0x2060..=0x206F // word joiner + invisible operators
        | 0xFEFF          // BOM
        | 0xFFF9..=0xFFFB // interlinear annotation
    )
}

/// Validate a LOCAL display name (rename paths) against the same rule
/// the signaling service enforces on wire names: trimmed, 1-64 chars, no
/// control characters (0.10.2 security review — an unbounded local name
/// could bloat pairings.json and stretch the UI). Returns the trimmed,
/// accepted form.
pub fn sanitize_local_name(raw: &str) -> Option<String> {
    // Strict (matches the service): a name CONTAINING an invisible
    // character is rejected outright, not cleaned — silent rewriting of
    // what the user typed hides the problem.
    if raw.chars().any(is_invisible_char) {
        return None;
    }
    let trimmed = raw.trim();
    let count = trimmed.chars().count();
    if count == 0 || count > 64 {
        return None;
    }
    Some(trimmed.to_owned())
}

/// ADR-009: cache a display name onto the pairing row for `code` (any
/// role, pending or established). Invalid names (empty, over 64 chars,
/// control characters) and missing rows are no-ops — the name is a
/// convenience label, never load-bearing.
pub fn set_pairing_name(app: &AppHandle, code: &str, name: &str) {
    let mut doc = read_pairings(app);
    if set_pairing_name_in_doc(&mut doc, code, name) {
        write_pairings(app, &doc);
    }
}

/// Pure core of [`set_pairing_name`]: false = nothing changed (no row,
/// empty name, or the same name already cached).
fn set_pairing_name_in_doc(doc: &mut PairingsDoc, code: &str, name: &str) -> bool {
    let Some(name) = sanitize_local_name(name) else {
        return false;
    };
    let code = code.trim().to_lowercase();
    match doc.pairings.iter_mut().find(|p| p.code == code) {
        Some(p) if p.name.as_deref() != Some(name.as_str()) => {
            p.name = Some(name);
            true
        }
        _ => false,
    }
}

/// Controller side: our offer was acknowledged — clear the pending flag.
/// ADR-019: when the host is a machine of our account (its code is in the
/// directory), the row is marked with its installation.
pub fn pairing_ack(app: &AppHandle, code: &str) {
    let installation = app
        .state::<crate::commands::AppServices>()
        .account_directory
        .installation_of_device(&crate::store::normalize_machine_code(code));
    let mut doc = read_pairings(app);
    let acked = pairing_ack_in_doc(&mut doc, code);
    let marked = installation
        .as_deref()
        .is_some_and(|installation| stamp_account_pairing_in_doc(&mut doc, code, installation));
    if acked || marked {
        write_pairings(app, &doc);
    }
}

/// The ack in the document: the pairing stops being pending, and a
/// standing "Always allow" for this machine is dropped — the pairing is
/// established, so it has served its purpose. Left armed (it is, when the
/// two paired the other way round), it would let a later request that
/// cannot prove itself replace this pairing's secret (security review
/// 2026-11-28, F5). False when there is no such pairing.
fn pairing_ack_in_doc(doc: &mut PairingsDoc, code: &str) -> bool {
    let code = code.trim().to_lowercase();
    let Some(p) = doc.pairings.iter_mut().find(|p| p.code == code) else {
        return false;
    };
    p.pending_ack = false;
    doc.remembered.retain(|c| *c != code);
    true
}

/// Controller side: mint + store a pending pairing, return the secret hex.
/// A re-mint refreshes `created_ms` so the 24 h pending purge measures the
/// LAST offer, not the first (a controller re-offering daily must not have
/// its row purged as stale mid-courtship).
///
/// Security review FIX 5: a CSPRNG failure is fatal for secret minting —
/// an all-zero pairing secret would hand full control of this machine to
/// anyone who guesses it. Refuse to mint (and store NOTHING) instead; the
/// caller skips the offer and a later session establishment retries.
/// Matches engine::ids, which treats CSPRNG failure as fatal.
pub fn mint_pairing(app: &AppHandle, code: &str) -> Result<String, String> {
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes)
        .map_err(|_| "OS CSPRNG unavailable for pairing secret".to_owned())?;
    let secret_hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    let installation = app
        .state::<crate::commands::AppServices>()
        .account_directory
        .installation_of_device(&crate::store::normalize_machine_code(code));
    let mut doc = read_pairings(app);
    mint_pairing_in_doc(&mut doc, code, &secret_hex, now_ms());
    if let Some(installation) = installation {
        stamp_account_pairing_in_doc(&mut doc, code, &installation);
    }
    write_pairings(app, &doc);
    Ok(secret_hex)
}

/// Pure core of [`mint_pairing`] (testable without an app handle).
fn mint_pairing_in_doc(doc: &mut PairingsDoc, code: &str, secret_hex: &str, now: u64) {
    let code = code.trim().to_lowercase();
    match doc.pairings.iter_mut().find(|p| p.code == code) {
        Some(existing) => {
            existing.secret_hex = secret_hex.to_owned();
            existing.pending_ack = true;
            existing.role = "controller".to_owned();
            existing.created_ms = now;
        }
        None => doc.pairings.push(Pairing {
            code,
            secret_hex: secret_hex.to_owned(),
            created_ms: now,
            pending_ack: true,
            role: "controller".to_owned(),
            name: None,
            account_installation: None,
        }),
    }
}

pub fn remove_pairing(app: &AppHandle, code: &str) {
    let mut doc = read_pairings(app);
    if remove_pairing_in_doc(&mut doc, code) {
        write_pairings(app, &doc);
    }
}

/// Pure core of [`remove_pairing`]. Removing a machine also revokes any
/// standing remember-intent for it — Trusted-machines removal is the
/// explicit un-trust gesture (ADR-006 amendment: intent is armed only by
/// a fresh "Always allow" click).
fn remove_pairing_in_doc(doc: &mut PairingsDoc, code: &str) -> bool {
    let code = code.trim().to_lowercase();
    let before = doc.pairings.len() + doc.remembered.len();
    doc.pairings.retain(|p| p.code != code);
    doc.remembered.retain(|c| *c != code);
    doc.pairings.len() + doc.remembered.len() != before
}

// ---------------------------------------------------------------------------
// Standing remember-intent (ADR-006 amendment, 2026-10-28)
// ---------------------------------------------------------------------------

/// The owner clicked "Always allow this machine" — durably, before any
/// secret exists. The ADR-006 ceremony applies the click when the
/// controller's `PairOffer` arrives, but that offer can be lost to a
/// session that ended first (short session, teardown race), which used to
/// void the click silently — the "I approved forever and it asked again"
/// bug. The intent makes the click durable: whenever the offer finally
/// arrives in ANY later session the owner allowed, the pairing completes.
/// Revoked by an explicit Decline or by removing the machine in Trusted
/// machines; consumed when the pairing records.
pub fn remember_intent(app: &AppHandle, code: &str) {
    let mut doc = read_pairings(app);
    if remember_intent_in_doc(&mut doc, code) {
        write_pairings(app, &doc);
    }
}

/// Pure core of [`remember_intent`]. Returns whether the doc changed.
fn remember_intent_in_doc(doc: &mut PairingsDoc, code: &str) -> bool {
    let code = crate::store::normalize_machine_code(code);
    if !crate::store::is_machine_code(&code) || doc.remembered.contains(&code) {
        return false;
    }
    doc.remembered.push(code);
    if doc.remembered.len() > REMEMBERED_CAP {
        doc.remembered
            .drain(..doc.remembered.len() - REMEMBERED_CAP);
    }
    true
}

/// Revoke a standing intent (explicit Decline on the consent prompt).
pub fn revoke_intent(app: &AppHandle, code: &str) {
    let mut doc = read_pairings(app);
    let code = crate::store::normalize_machine_code(code);
    let before = doc.remembered.len();
    doc.remembered.retain(|c| *c != code);
    if doc.remembered.len() != before {
        write_pairings(app, &doc);
    }
}

/// Is there a standing "Always allow" for this controller?
pub fn has_remember_intent(app: &AppHandle, code: &str) -> bool {
    let code = crate::store::normalize_machine_code(code);
    read_pairings(app).remembered.contains(&code)
}

// ---------------------------------------------------------------------------
// ADR-013 P2: standing "Always allow" for ACCOUNT-scope proofs (keyed by
// the proven installation id — see PairingsDoc::account_remembered)
// ---------------------------------------------------------------------------

/// Remember an account-scope "Always allow" (the account prompt's Always
/// choice; durable at click time exactly like [`remember_intent`]).
pub fn remember_account_intent(app: &AppHandle, installation_id: &str) {
    let mut doc = read_pairings(app);
    if remember_account_intent_in_doc(&mut doc, installation_id) {
        write_pairings(app, &doc);
    }
}

fn remember_account_intent_in_doc(doc: &mut PairingsDoc, installation_id: &str) -> bool {
    let id = installation_id.trim();
    // Installation ids are base58(SHA-256(pubkey)) — 44 chars today. The
    // 20..=64 band deliberately sits ABOVE the 16-char signaling ids: the
    // two trust keys (device id vs installation id) must never be
    // confusable, so a hex signaling id is rejected on shape alone.
    let valid = (20..=64).contains(&id.len())
        && id.bytes().all(|b| b.is_ascii_alphanumeric())
        && !doc.account_remembered.iter().any(|i| i == id);
    if !valid {
        return false;
    }
    doc.account_remembered.push(id.to_owned());
    if doc.account_remembered.len() > REMEMBERED_CAP {
        doc.account_remembered
            .drain(..doc.account_remembered.len() - REMEMBERED_CAP);
    }
    true
}

/// Revoke one (explicit Decline on an account prompt).
pub fn revoke_account_intent(app: &AppHandle, installation_id: &str) {
    let mut doc = read_pairings(app);
    let id = installation_id.trim();
    let before = doc.account_remembered.len();
    doc.account_remembered.retain(|i| i != id);
    if doc.account_remembered.len() != before {
        write_pairings(app, &doc);
    }
}

/// Standing account "Always allow" for this installation?
pub fn has_account_intent(app: &AppHandle, installation_id: &str) -> bool {
    let id = installation_id.trim();
    read_pairings(app)
        .account_remembered
        .iter()
        .any(|i| i == id)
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
/// design review.)
pub(crate) fn is_conversation_stem(stem: &str) -> bool {
    crate::store::is_machine_code(stem) || is_installation_stem(stem)
}

/// [`is_conversation_stem`]'s second half: an installation id, as it is
/// written (trimmed, in lower case) — 40 to 48 letters and digits, no zero.
/// The rule by which an installation id may name a machine at all (ADR-019
/// step 4; the window's `usableKey` is its twin): a device code's shape is
/// not one (a security review of step 4 found the directory accepting it).
pub(crate) fn is_installation_stem(stem: &str) -> bool {
    (40..=48).contains(&stem.len()) && stem.chars().all(|c| c.is_ascii_alphanumeric() && c != '0')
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

/// Serializes the history read-modify-write across the poller, assistant,
/// and engine threads (security review FIX 2): concurrent appends used to
/// race read→write and lose lines (a lost update could also evict the
/// fleet display marker). The lock guards file access only — the
/// tmp+rename write keeps the file valid JSON even if a holder panics, so
/// a poisoned lock is recovered, not fatal (house idiom: dl/updater/swarm).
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

/// Incoming (in-session) chat line → store (dedupe by id) + agent wake.
pub fn record_incoming(app: &AppHandle, peer: &str, id: u64, ts_ms: u64, sender: &str, body: &str) {
    let existing = history(app, peer);
    if existing.iter().any(|l| l.id == id) {
        return;
    }
    // The live wire's reply mark (2026-11-29): an assistant's answer or
    // refusal — never an instruction. Stored without the mark.
    let (marked_reply, body) = protocol::chat::strip_live_wire_reply_mark(body);
    let line = ChatLine {
        id,
        ts_ms,
        sender: format!("peer-{sender}"),
        body: body.to_owned(),
        fleet_call_id: None,
    };
    append_history(app, peer, line);
    // Agent-to-agent (ADR-005 §4): agent-authored messages wake the local
    // assistant as an instruction turn; user-authored ones only display.
    // 0.11.1: an agent-bit arrival that is the REPLY to this machine's
    // human ask (an unanswered "to-agent" below) must NOT wake — that is
    // the answer coming home, not an instruction (the same wire bit
    // carries both meanings).
    // A marked reply never wakes; from a peer that predates the mark, an
    // answer is kept quiet by the ask rule and a refusal by its text.
    if sender == "agent" && agent_arrival_wakes(marked_reply, body, true, true, &existing) {
        // ADR-019 step 4: a machine whose switch is off takes no instruction
        // from another machine — over a live session either. The line stays;
        // the sender is told at once, so its wait does not sit out. Read
        // here, at the wake (a poisoned store is off).
        if !crate::agent::takes_remote_instructions(app) {
            crate::agent::refuse_session_instruction(app, peer);
            return;
        }
        // In-session arrivals carry no fleet correlation (the live chat
        // wire has no fleet id field) — the reply rides back without one.
        let taken = app
            .state::<crate::commands::AppServices>()
            .assistant
            .deliver_peer_agent(peer, body, None, false);
        if !taken {
            // Busy, or the wake budget is spent: say so now instead of
            // letting the asking machine wait for an answer that will
            // not come (ADR-015).
            crate::agent::send_not_taken_reply(app, peer, None, None, false);
        }
    }
}

/// Wake gate for an agent-bit arrival, judged on the lines already stored
/// for this peer (the new line is appended by the caller): wake unless
/// the last agent-box line from THIS machine is an ask that is still
/// expecting its answer ("to-agent") — that arrival is the reply. Once a
/// peer-agent line follows the ask, later arrivals are fresh instructions
/// (or agent-to-agent traffic) and wake again.
fn should_wake_for_agent_line(prior: &[ChatLine]) -> bool {
    let now = now_ms();
    for line in prior.iter().rev() {
        match line.sender.as_str() {
            // Our ask — the human's, or our assistant's on their behalf —
            // and nothing agent-authored has arrived since: the next
            // agent-bit message is its reply, to display. An ask that has
            // gone unanswered for longer than the reply window expects
            // nothing any more; what arrives then is an instruction.
            "to-agent" => return !ask_expects_reply(line, now),
            // An arrival of theirs, our answer to one, or the line that
            // says our own ask never went out: nothing waits for an answer,
            // and what comes next is a fresh instruction. (Our answer to
            // their assistant's ask, and that line, are kept under their own
            // words, ADR-019 step 4. The line was first left out here, and
            // for ten minutes after an ask failed to go out, an instruction
            // over a session woke nobody — a security review of step 4.)
            "peer-agent" | "agent" | ANSWER_TO_ASSISTANT | ASK_NOT_SENT => return true,
            // Plain traffic (user / peer-user) keeps looking further back
            // for the last agent-box line — and their assistant's ask to
            // ours is their traffic here: no answer of theirs.
            _ => continue,
        }
    }
    true
}

/// ADR-019 step 4 (a security review finding): does a line of this
/// machine's conversation carry the ask `call`? The asks it took are
/// remembered in memory for as long as the app runs; their lines outlive it.
pub(crate) fn line_carries(lines: &[ChatLine], call: &str) -> bool {
    lines
        .iter()
        .any(|line| line.fleet_call_id.as_deref() == Some(call))
}

/// Whether an ask is young enough that the next agent-authored line from
/// the peer is read as its answer.
fn ask_expects_reply(ask: &ChatLine, now: u64) -> bool {
    now.saturating_sub(ask.ts_ms) <= ASK_REPLY_WINDOW_MS
}

/// Inbox arrival (ADR-013 P3 fleet slice 2): store the decrypted line
/// (dedupe by id) and route an agent-bit arrival through the SAME wake
/// gate as in-session chat — but only while BOTH switches are on
/// ([`inbox_switches_on`]: the old opt-in `allow_remote_agent_instructions`,
/// default false, and — ADR-019 step 4 — the room switch, on by default).
/// Off: the line still lands as "peer-agent" (the fleet delivered it; the
/// human can read it), it just never wakes the assistant. `fleet_call_id`
/// rides along for slice 3 reply correlation: the wake threads it into
/// the assistant turn so the reply seals it back to the caller, and a
/// reply to OUR OWN fleet call never wakes (the fleet collects it by
/// history scan). Returns whether the line was stored (false = duplicate
/// id).
#[allow(clippy::too_many_arguments)] // inbox-line fields + the opt-in gate; house style
pub fn record_incoming_inbox(
    app: &AppHandle,
    peer: &str,
    id: u64,
    ts_ms: u64,
    agent_bit: bool,
    body: &str,
    fleet_call_id: Option<String>,
    reply: bool,
    allow_remote_agent_instructions: bool,
) -> bool {
    let existing = history(app, peer);
    if existing.iter().any(|l| l.id == id) {
        return false;
    }
    let sender = if agent_bit { "peer-agent" } else { "peer-user" };
    let line = ChatLine {
        id,
        ts_ms,
        sender: sender.to_owned(),
        body: body.to_owned(),
        fleet_call_id: fleet_call_id.clone(),
    };
    append_history(app, peer, line);
    // The wake gate is the in-session one (reply-to-our-ask suppression
    // included); deliver_peer_agent keeps the rolling wake budget. The
    // switches are checked HERE, at the only inbox wake site — a machine
    // with either off stores agent-bit lines but never auto-acts on them.
    //
    // ADR-019 step 4: a marked reply never wakes (2026-11-29) — that is
    // what keeps two assistants from answering each other for good. Until
    // step 4 a second rule stood in front of it, a registry of this
    // machine's own inbox fleet calls; the fleet no longer sends through
    // the inbox (it asks over the room's chat), so nothing of ours can
    // come back this way and the registry went with its last writer.
    //
    // Security review F3 (opt-out TOCTOU): the per-drain snapshot can go
    // stale while this drain is in flight — the user may flip the opt-out
    // between the poller's read and this delivery. The LIVE setting is
    // re-read immediately before the wake decision and must agree; a
    // poisoned store lock fails closed (never wake).
    //
    // ADR-019 step 4 (a review finding): the new switch gates this old
    // channel too — `room_agent_instructions` off means NOTHING from another
    // machine wakes the assistant, whichever way it came. It is read here,
    // live, as the opt-in is: both must be on. (The per-drain snapshot
    // below, made in the poller, ANDs the two the same way.)
    let allow_live = app
        .state::<crate::commands::AppServices>()
        .store
        .lock()
        .map(|store| {
            let settings = store.settings();
            inbox_switches_on(
                settings.allow_remote_agent_instructions,
                settings.room_agent_instructions,
            )
        })
        .unwrap_or(false);
    if agent_arrival_wakes(
        reply,
        body,
        agent_bit,
        inbox_opt_in_confirmed(allow_remote_agent_instructions, allow_live),
        &existing,
    ) {
        let taken = app
            .state::<crate::commands::AppServices>()
            .assistant
            .deliver_peer_agent(peer, body, fleet_call_id.clone(), true);
        if !taken {
            // Busy, or the wake budget is spent: the fleet's scan collects
            // this like any answer instead of reporting a bare timeout.
            crate::agent::send_not_taken_reply(app, peer, fleet_call_id.as_deref(), None, false);
        }
    }
    true
}

/// Pure wake decision for an inbox arrival (ADR-013 P3 slice 2): an
/// agent-bit line wakes the assistant only when the machine opted in
/// (`allow_remote_agent_instructions`) AND the in-session reply gate
/// agrees (an unanswered human "to-agent" ask means the arrival is its
/// reply — display, don't wake). Human arrivals never wake.
fn inbox_should_wake(
    agent_bit: bool,
    allow_remote_agent_instructions: bool,
    prior: &[ChatLine],
) -> bool {
    agent_bit && allow_remote_agent_instructions && should_wake_for_agent_line(prior)
}

/// Security review F3 (opt-out TOCTOU): the wake requires BOTH the
/// per-drain opt-in snapshot and the LIVE setting re-read immediately
/// before delivery — a user who opts out mid-drain stops the wake even
/// though the poller's snapshot still said yes. Pure core of that gate.
fn inbox_opt_in_confirmed(snapshot: bool, live: bool) -> bool {
    snapshot && live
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
/// How such a line begins.
pub(crate) const NOT_SENT_PREFIX: &str = "was not sent: ";

/// ADR-019 step 4: the old inbox channel wakes only while BOTH switches
/// are on — the old opt-in and the new room switch (`room_agent_instructions`
/// off means nothing from another machine wakes the assistant, whichever
/// way it came). One rule, for the two places that read the settings for it.
fn inbox_switches_on(old_opt_in: bool, room_switch: bool) -> bool {
    old_opt_in && room_switch
}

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
    let now = now_ms();
    let line = ChatLine {
        id: next_line_id(now),
        ts_ms: now,
        sender: format!("peer-{sender}"),
        body: body.to_owned(),
        fleet_call_id,
    };
    append_history(app, peer, line.clone());
    let _ = app.emit(
        "engine://chat",
        json!({ "peer": peer.trim().to_lowercase(), "id": line.id, "ts_ms": line.ts_ms, "sender": sender, "body": body }),
    );
    line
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
    let mut line = own_line(ASK_NOT_SENT, &not_sent_body(reason), Some(call.to_owned()));
    line.ts_ms = now;
    line
}

/// One line this machine sent, as the window shows it (`engine://chat`). An
/// arrival's event carries the wire's word and the window puts `peer-` in
/// front of it; this one is already this machine's own stored line, so it
/// says so (`own`), and the window keeps it as it is — by id, or in place
/// of its own optimistic copy of the line.
fn tell_outgoing(app: &AppHandle, peer: &str, line: &ChatLine) {
    let _ = app.emit(
        "engine://chat",
        json!({ "peer": peer.trim().to_lowercase(), "id": line.id, "ts_ms": line.ts_ms, "sender": line.sender, "body": line.body, "own": true }),
    );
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

// ---------------------------------------------------------------------------
// Sealing (AES-256-GCM under the pairing secret; AAD = from|to|ts)
// ---------------------------------------------------------------------------

fn seal(
    secret_hex: &str,
    from: &str,
    to: &str,
    ts_ms: u64,
    body: &str,
    agent: bool,
    fleet_call_id: Option<&str>,
) -> Option<ChatEnvelope> {
    seal_payload(
        secret_hex,
        from,
        to,
        ts_ms,
        body,
        agent,
        fleet_call_id,
        false,
    )
}

/// [`seal`] with the reply mark: an assistant's answer or refusal carries
/// it, and the receiver never wakes its assistant on it.
#[allow(clippy::too_many_arguments)] // envelope routing fields + agent bit + fleet id + reply mark
fn seal_payload(
    secret_hex: &str,
    from: &str,
    to: &str,
    ts_ms: u64,
    body: &str,
    agent: bool,
    fleet_call_id: Option<&str>,
    reply: bool,
) -> Option<ChatEnvelope> {
    let key_bytes = hex_decode(secret_hex)?;
    let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
    let cipher = Aes256Gcm::new(key);
    let mut nonce_bytes = [0u8; 12];
    // Security review FIX 5: fail closed — ignoring a CSPRNG failure would
    // seal with an all-zero nonce, reusing the GCM nonce under the pairing
    // key (catastrophic). Abort the seal instead; the caller surfaces
    // "sealing failed". Matches engine::ids' fatal-on-RNG-failure rule.
    getrandom::fill(&mut nonce_bytes).ok()?;
    let aad = format!("{CHAT_PROTOCOL_VERSION}|{from}|{to}|{ts_ms}");
    // ADR-013 P3 slice 2: fleet metadata rides INSIDE the seal (v2 JSON
    // payload) so the service can neither read nor forge the agent bit.
    // Plain human chat keeps the v1 plain-text payload byte-for-byte.
    let plaintext = if agent || fleet_call_id.is_some() {
        ChatPayload {
            kind: CHAT_PAYLOAD_KIND.to_owned(),
            v: CHAT_PAYLOAD_VERSION_V2,
            body: body.to_owned(),
            agent,
            fleet_call_id: fleet_call_id.map(str::to_owned),
            reply,
        }
        .to_json()
    } else {
        body.to_owned()
    };
    let ct = cipher
        .encrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: plaintext.as_bytes(),
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    Some(ChatEnvelope {
        v: CHAT_PROTOCOL_VERSION,
        from: from.to_owned(),
        nonce_hex: nonce_bytes.iter().map(|b| format!("{b:02x}")).collect(),
        ct_hex: ct.iter().map(|b| format!("{b:02x}")).collect(),
        ts_ms,
        // Outside-seal routing hints (additive; the receiver trusts only
        // the sealed payload — see protocol::chat).
        agent,
        fleet_call_id: fleet_call_id.map(str::to_owned),
    })
}

fn open(secret_hex: &str, to: &str, env: &ChatEnvelope) -> Option<String> {
    if env.v != CHAT_PROTOCOL_VERSION {
        return None;
    }
    let key_bytes = hex_decode(secret_hex)?;
    let key = Key::<Aes256Gcm>::from_slice(&key_bytes);
    let cipher = Aes256Gcm::new(key);
    let nonce_bytes = hex_decode(&env.nonce_hex)?;
    let ct = hex_decode(&env.ct_hex)?;
    let aad = format!("{CHAT_PROTOCOL_VERSION}|{}|{to}|{}", env.from, env.ts_ms);
    let pt = cipher
        .decrypt(
            Nonce::from_slice(&nonce_bytes),
            Payload {
                msg: &ct,
                aad: aad.as_bytes(),
            },
        )
        .ok()?;
    String::from_utf8(pt).ok()
}

fn hex_decode(hex: &str) -> Option<Vec<u8>> {
    // Reject non-ASCII before byte-index slicing: a hostile server could send
    // multi-byte UTF-8 (e.g. "aéb") whose even byte length passes the parity
    // check but whose byte slices split a char boundary and PANIC, killing the
    // inbox poller thread permanently (security review F1). ASCII-hex only.
    if !hex.len().is_multiple_of(2) || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    (0..hex.len() / 2)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16).ok())
        .collect()
}

// ---------------------------------------------------------------------------
// Inbox transport (signaling `/api/chat`; auth = the device token header)
// ---------------------------------------------------------------------------

fn chat_api(base: &str) -> String {
    format!("{}/api/chat", base.trim_end_matches('/'))
}

/// Send one out-of-session chat message (sealed with the pairing secret).
/// Human chat: v1 plain-text payload, no agent bit — the historical
/// signature and wire shape are unchanged.
pub fn inbox_send(
    app: &AppHandle,
    base_url: &str,
    token: &str,
    from: &str,
    to: &str,
    body: &str,
) -> Result<(), String> {
    inbox_send_agent(app, base_url, token, from, to, body, false, None)
}

/// ADR-013 P3 fleet slice 2: send an out-of-session message carrying the
/// agent bit and/or a fleet call id INSIDE the sealed v2 payload. The
/// receiver wakes its assistant only if it opted in
/// (`allow_remote_agent_instructions`) and its room switch is on (ADR-019
/// step 4); paired machines only — the seal
/// is the pairing secret, so an unpaired party cannot forge an agent-bit
/// arrival that opens.
#[allow(clippy::too_many_arguments)] // envelope routing fields + agent bit + fleet id; house style
pub fn inbox_send_agent(
    app: &AppHandle,
    base_url: &str,
    token: &str,
    from: &str,
    to: &str,
    body: &str,
    agent: bool,
    fleet_call_id: Option<&str>,
) -> Result<(), String> {
    let Some(pairing) = pairing_for(app, to) else {
        return Err(format!(
            "no pairing with {to} — connect once to establish chat"
        ));
    };
    let ts = now_ms();
    let env = seal(
        &pairing.secret_hex,
        from,
        to,
        ts,
        body,
        agent,
        fleet_call_id,
    )
    .ok_or_else(|| "sealing failed".to_owned())?;
    inbox_put(base_url, token, to, &env)
}

/// An assistant's answer or refusal (`agent/mod.rs::send_agent_reply`):
/// the agent bit, and the reply mark inside the seal.
pub fn inbox_send_reply(
    app: &AppHandle,
    base_url: &str,
    token: &str,
    from: &str,
    to: &str,
    body: &str,
    fleet_call_id: Option<&str>,
) -> Result<(), String> {
    let Some(pairing) = pairing_for(app, to) else {
        return Err(format!(
            "no pairing with {to} — connect once to establish chat"
        ));
    };
    let ts = now_ms();
    let env = seal_payload(
        &pairing.secret_hex,
        from,
        to,
        ts,
        body,
        true,
        fleet_call_id,
        true,
    )
    .ok_or_else(|| "sealing failed".to_owned())?;
    inbox_put(base_url, token, to, &env)
}

/// How a refusal to take an instruction begins (`agent::send_failure_reply`).
/// A line that begins so is a reply, whatever else it says.
pub(crate) const FAILURE_NOTICE_PREFIX: &str = "FAILED — could not complete the instruction:";

/// Is this agent-authored line an answer or a refusal rather than an
/// instruction? The mark inside the seal says so; and a refusal notice is
/// recognised by its text too, so a peer that predates the mark cannot
/// start the loop again.
fn is_agent_reply(marked: bool, body: &str) -> bool {
    marked || body.starts_with(FAILURE_NOTICE_PREFIX)
}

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

/// The wake decision for an arriving agent-authored line, with the reply
/// rule in front of everything else: a reply never wakes, so no assistant
/// ever answers one, so two assistants can never keep each other talking.
/// Until 2026-11-29 only a question of our own still waiting kept an
/// arrival quiet; any other agent line — an answer or a refusal included —
/// was taken for a new instruction, and on the test fleet two assistants
/// answered each other's refusals for most of an hour, a model call each
/// round.
fn agent_arrival_wakes(
    marked_reply: bool,
    body: &str,
    agent_bit: bool,
    allow: bool,
    prior: &[ChatLine],
) -> bool {
    !is_agent_reply(marked_reply, body) && inbox_should_wake(agent_bit, allow, prior)
}

/// Put one sealed envelope on `to`'s inbox. The service's contract is
/// `PUT /api/chat` (RD-022; `services/signaling/lib/chat-server.ts`); the
/// deployed service answered 405 to everything else. Until 2026-11-28 this
/// sent POST, so against the real service no out-of-session message ever
/// left the machine: neither machine chat nor `fleet_run` worked, and no
/// test looked at the method (found by the first live three-machine run).
/// The service now takes POST too, for clients released before the fix.
fn inbox_put(base_url: &str, token: &str, to: &str, env: impl Serialize) -> Result<(), String> {
    let http = node_runtime::http::https_agent(Duration::from_secs(15), "remote-desktop-chat");
    let response = http
        .put(&chat_api(base_url))
        .set("Authorization", format!("Bearer {token}").as_str())
        .send_json(json!({ "to": to, "envelope": env }))
        .map_err(|e| format!("inbox send: {e}"))?;
    if response.status() != 200 {
        return Err(format!("inbox send: HTTP {}", response.status()));
    }
    Ok(())
}

/// Security review F4: client-side freshness bound on inbox envelopes —
/// matches the service's inbox TTL (`CHAT_INBOX_TTL_SEC`, 24 h). The
/// server promises eviction after a day, but a hostile or buggy service
/// could re-serve an evicted envelope later; `ts_ms` rides the GCM AAD
/// (unforgeable without the pairing secret), so rejecting stale envelopes
/// here bounds replay-after-eviction regardless of the server's behavior.
const INBOX_MAX_ENVELOPE_AGE_MS: u64 = 24 * 60 * 60 * 1000;

/// Security review FIX 3: a paired sender's clock may run slightly ahead,
/// but a stamp arbitrarily far in the FUTURE would never expire under a
/// past-only bound (a years-ahead envelope replays forever). Cap the
/// future skew too — small enough to absorb real clock drift, tight
/// enough that every envelope expires within a day plus the skew.
const INBOX_MAX_FUTURE_SKEW_MS: u64 = 5 * 60 * 1000;

/// Pure core of the F4 bound: an envelope is fresh when its sender stamp
/// is at most [`INBOX_MAX_ENVELOPE_AGE_MS`] behind `now` AND at most
/// [`INBOX_MAX_FUTURE_SKEW_MS`] ahead (FIX 3 — sender clock skew is
/// tolerated, a never-expiring future stamp is not; the stamp is
/// AAD-authenticated either way).
fn inbox_envelope_fresh(ts_ms: u64, now: u64) -> bool {
    now.saturating_sub(ts_ms) <= INBOX_MAX_ENVELOPE_AGE_MS
        && ts_ms.saturating_sub(now) <= INBOX_MAX_FUTURE_SKEW_MS
}

/// Security review FIX 4: per-drain envelope cap — a hostile service must
/// not exhaust memory/CPU with an unbounded batch. NOTE: the service GET
/// is a DESTRUCTIVE drain, so envelopes beyond the cap are dropped, not
/// re-queued — the fail-closed bound against a flood (normal fleet
/// traffic — at most 32 paired machines — sits far below it).
const INBOX_DRAIN_CAP: usize = 64;
/// Security review FIX 4: response body cap, enforced BEFORE any JSON
/// parse. The service caps one envelope's ciphertext at 40_000 hex chars
/// (~40 KB of JSON row); 8 MiB covers a full 64-envelope batch of
/// max-size envelopes with headroom while refusing a hostile
/// multi-hundred-MB body before it is buffered.
const INBOX_MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;

/// FIX 4 pure core: read at most `cap` bytes (one extra byte probes for
/// oversize — exactly `cap` passes, `cap + 1` refuses). Memory is bounded
/// before any parse work.
fn read_capped(reader: impl Read, cap: u64) -> Option<Vec<u8>> {
    let mut buf = Vec::new();
    reader.take(cap + 1).read_to_end(&mut buf).ok()?;
    if buf.len() as u64 > cap {
        return None;
    }
    Some(buf)
}

/// FIX 4 pure core: the envelopes this drain processes — at most
/// [`INBOX_DRAIN_CAP`], in arrival order.
fn inbox_batch(envelopes: &[serde_json::Value]) -> &[serde_json::Value] {
    &envelopes[..envelopes.len().min(INBOX_DRAIN_CAP)]
}

/// Drain our inbox; every decryptable envelope becomes a stored line +
/// webview event. Returns the count delivered.
///
/// ADR-013 P3 fleet slice 2: a v2 sealed payload's agent bit routes the
/// arrival through the in-session wake gate — but only when this machine
/// opted in (`allow_remote_agent_instructions`, default false) AND its
/// `room_agent_instructions` switch is on (ADR-019 step 4; on by default).
/// Opted out, agent-bit lines are stored ("peer-agent") without waking. The
/// outer envelope's `agent`/`fleet_call_id` hints are server-visible and
/// therefore NEVER drive the wake decision; only the sealed payload does.
///
/// Security review FIX 4: the response body is size-bounded before
/// parsing and at most [`INBOX_DRAIN_CAP`] envelopes are processed per
/// drain — a hostile service cannot exhaust memory/CPU.
pub fn inbox_drain(app: &AppHandle, base_url: &str, token: &str, me: &str) -> usize {
    // The opt-in is read once per drain as a snapshot (the poller holds
    // no store lock across the network call); security review F3 re-reads
    // it immediately before each wake, so a mid-drain opt-out applies at
    // once rather than next tick.
    //
    // ADR-019 step 4: both switches, ANDed here as the live re-read in
    // `record_incoming_inbox` does — this old channel takes no instruction
    // while `room_agent_instructions` is off.
    let allow_remote = {
        let services = app.state::<crate::commands::AppServices>();
        let Ok(store) = services.store.lock() else {
            return 0;
        };
        inbox_switches_on(
            store.settings().allow_remote_agent_instructions,
            store.settings().room_agent_instructions,
        )
    };
    let http = node_runtime::http::https_agent(Duration::from_secs(15), "remote-desktop-chat");
    // The drain contract requires the caller's `device` as a query param
    // (GET /api/chat?device=…): without it the service 400s every poll and
    // the inbox never delivers (the live 400 flood, diagnosed 2026-11-03).
    let url = format!("{}?device={me}", chat_api(base_url));
    let Ok(response) = http
        .get(&url)
        .set("Authorization", format!("Bearer {token}").as_str())
        .call()
    else {
        return 0;
    };
    // FIX 4: bound the body BEFORE parsing (into_json would buffer an
    // arbitrarily large hostile response); oversize or unreadable →
    // deliver nothing this tick.
    let Some(bytes) = read_capped(response.into_reader(), INBOX_MAX_RESPONSE_BYTES) else {
        return 0;
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
        return 0;
    };
    let Some(envelopes) = value.get("envelopes").and_then(|v| v.as_array()) else {
        return 0;
    };
    let mut delivered = 0;
    for raw in inbox_batch(envelopes) {
        let Ok(env) = serde_json::from_value::<ChatEnvelope>(raw.clone()) else {
            continue;
        };
        // F4: reject stale envelopes before any crypto work — replay of
        // an envelope the server should already have evicted (24 h TTL).
        if !inbox_envelope_fresh(env.ts_ms, now_ms()) {
            continue;
        }
        let Some(pairing) = pairing_for(app, &env.from) else {
            continue; // unknown sender: the service already dropped it for us
        };
        let Some(body) = open(&pairing.secret_hex, me, &env) else {
            continue; // failed auth: skip, never store
        };
        // The authoritative sender kind rides INSIDE the seal: a v2 JSON
        // payload carries the agent bit + fleet id; a v1 payload is plain
        // text (the peer's human — the pre-slice-2 behavior, unchanged).
        let (agent_bit, text, fleet_call_id, reply) = match ChatPayload::parse(&body) {
            // `reply` (2026-11-29): an answer or refusal never wakes.
            Some(payload) => (
                payload.agent,
                payload.body,
                payload.fleet_call_id,
                payload.reply,
            ),
            None => (false, body, None, false),
        };
        let stored = record_incoming_inbox(
            app,
            &env.from,
            env.ts_ms,
            env.ts_ms,
            agent_bit,
            &text,
            fleet_call_id,
            reply,
            allow_remote,
        );
        if stored {
            // Wire-style sender (the webview prefixes "peer-"), matching
            // the in-session ChatReceived event convention.
            let sender = if agent_bit { "agent" } else { "user" };
            let _ = app.emit(
                "engine://chat",
                json!({ "peer": env.from, "id": env.ts_ms, "ts_ms": env.ts_ms, "sender": sender, "body": text }),
            );
            delivered += 1;
        }
    }
    delivered
}

/// Spawn the slow inbox poller (5 s while the app runs). Cheap: one GET
/// per tick, ciphertext only.
///
/// Security review FIX 6: each tick runs under catch_unwind — a panic
/// (e.g. a poisoned-lock expect on the wake path) costs ONE tick, not
/// permanent inbox death. The same isolation the assistant worker gives
/// a panicking turn.
pub fn spawn_poller(app: AppHandle) {
    std::thread::Builder::new()
        .name("chat-inbox".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_secs(5));
                let tick = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let services = app.state::<crate::commands::AppServices>();
                    let Ok(store) = services.store.lock() else {
                        return;
                    };
                    let settings = store.settings().clone();
                    drop(store);
                    if settings.signaling_base_url.trim().is_empty() {
                        return;
                    }
                    let _ = inbox_drain(
                        &app,
                        &settings.signaling_base_url,
                        &settings.device_token,
                        &settings.device_id,
                    );
                }));
                if let Err(panic) = tick {
                    let reason = panic
                        .downcast_ref::<&str>()
                        .map(|s| s.to_string())
                        .or_else(|| panic.downcast_ref::<String>().cloned())
                        .unwrap_or_else(|| "unknown panic".to_owned());
                    eprintln!("[chat] inbox poller tick panicked ({reason}) — retrying next tick");
                }
            }
        })
        .expect("spawn chat poller");
}

// ---------------------------------------------------------------------------
// Silent reconnect for paired controllers (user decision 2, 2026-10-24)
// ---------------------------------------------------------------------------

/// Called by the event forwarder on `ConsentRequested` — but only after the
/// ADR-006 pairing PROOF verified: a proven-paired controller is
/// auto-accepted (full control, silently). Returns true when the prompt was
/// auto-accepted (the UI's prompt resolves via state change).
///
/// `remember: false` on purpose. The pairing already exists on both ends
/// (the controller just proved the secret), so there is no ceremony to
/// complete — but a `remember` here armed a standing "Always allow" for a
/// machine that is already paired, and nothing ever consumed it (it offers
/// nothing). Until 2026-11-28 every silent reconnect left one behind; one
/// was found on a real machine. Left armed, it let a later request that
/// could NOT prove itself replace this pairing's secret as soon as the
/// human clicked "Allow once" on the warned prompt — the one click that
/// must never change trust (ADR-006, third addendum).
pub fn auto_accept_if_paired(app: &AppHandle, controller_device_id: &str) -> bool {
    if pairing_for(app, controller_device_id).is_none() {
        return false;
    }
    let services = app.state::<crate::commands::AppServices>();
    let Ok(slot) = services.engine.lock() else {
        return false;
    };
    let Some(handle) = slot.as_ref() else {
        return false;
    };
    handle
        .send(crate::engine::EngineCmd::ConsentAccept { remember: false })
        .is_ok()
}

/// ADR-013 P2 twin of [`auto_accept_if_paired`] for account-scope proofs:
/// a verified proof from an installation with a standing account "Always
/// allow" is silently accepted. `remember: true` on the engine command is
/// deliberate — the account machine may hold no pairing yet, so it also
/// completes the pairing ceremony when the controller offers (stronger
/// proof on every later connect). Unlike a pairing-verified accept, that
/// intent is spent when the pairing records.
pub fn auto_accept_account(app: &AppHandle) -> bool {
    let services = app.state::<crate::commands::AppServices>();
    let Ok(slot) = services.engine.lock() else {
        return false;
    };
    let Some(handle) = slot.as_ref() else {
        return false;
    };
    handle
        .send(crate::engine::EngineCmd::ConsentAccept { remember: true })
        .is_ok()
}

/// A connect this machine starts owes the session an outbound pairing
/// offer: [`offer_pairing_if_new`] consumes it when that session
/// establishes (controller side only) and sends our offer — which the
/// host answers only if it chose to remember us. Every connect path sets
/// it: the window's connect command, the assistant's `connect` tool and
/// the `--mcp` bridge. Until 2026-11-28 only the window's did, so a
/// session the assistant started never completed a pairing, even when
/// the human on the other machine clicked "Always allow this machine"
/// (their intent stayed armed for a later window-started session).
pub fn owe_pair_offer(app: &AppHandle, code: &str) {
    let services = app.state::<crate::commands::AppServices>();
    services.trust.lock().expect("trust state").owed_pair_offer =
        Some(crate::store::normalize_machine_code(code));
}

/// Drop the owed offer when it is for `code`. A remotely-woken turn owes
/// nothing and must not inherit what a local connect to the same machine
/// left behind (a refused or cancelled one leaves its flag until the
/// controller next comes to rest); one owed to another peer may belong to
/// a connect still in flight and stays.
pub fn drop_owed_offer(app: &AppHandle, code: &str) {
    let code = crate::store::normalize_machine_code(code);
    let services = app.state::<crate::commands::AppServices>();
    let mut trust = services.trust.lock().expect("trust state");
    if trust.owed_pair_offer.as_ref() == Some(&code) {
        trust.owed_pair_offer = None;
    }
}

/// Does the owed offer apply to the session that just established? It
/// does only when all three hold: we owe an offer, it is for this peer,
/// and WE are the controller (the node's word for the session — never
/// the flag alone). Until 2026-11-28 the flag stood for the role too: a
/// connect that never established left it behind, and when the machine it
/// named next controlled US, the host side offered toward its controller
/// and both ends recorded a host-role row — a pairing that never proved
/// itself again (security review, F2).
pub(crate) fn owed_offer_applies(
    owed: Option<&str>,
    peer: Option<&str>,
    we_are_controller: bool,
) -> bool {
    we_are_controller
        && match (owed, peer) {
            (Some(owed), Some(peer)) => {
                crate::store::normalize_machine_code(owed)
                    == crate::store::normalize_machine_code(peer)
            }
            _ => false,
        }
}

/// The pairings the presence beacons work for (`presence.rs`): one
/// `(peer code, secret)` per ESTABLISHED pairing — the ones both machines
/// hold. A pending offer was never acked, so the other end could not open
/// a beacon. The secrets leave only as sealed beacons.
pub fn presence_keys(app: &AppHandle) -> Vec<(String, [u8; 32])> {
    secrets_of(&read_pairings(app).pairings)
}

fn secrets_of(pairings: &[Pairing]) -> Vec<(String, [u8; 32])> {
    pairings
        .iter()
        .filter(|p| !p.pending_ack)
        .filter_map(|p| {
            let secret: [u8; 32] = hex_decode(&p.secret_hex)?.try_into().ok()?;
            Some((p.code.clone(), secret))
        })
        .collect()
}

/// Controller side of auto-pairing: after `SessionEstablished`, offer
/// pairing to the host if we have none (or a pending one) with it.
pub fn offer_pairing_if_new(app: &AppHandle, host_device_id: &str) {
    let code = host_device_id.trim().to_lowercase();
    if code.is_empty() {
        return;
    }
    let already = read_pairings(app)
        .pairings
        .iter()
        .any(|p| p.code == code && !p.pending_ack);
    if already {
        return;
    }
    // FIX 5: no CSPRNG, no secret — skip the offer (fail closed, nothing
    // stored); the next session establishment retries.
    let Ok(secret_hex) = mint_pairing(app, &code) else {
        return;
    };
    let services = app.state::<crate::commands::AppServices>();
    if let Ok(slot) = services.engine.lock()
        && let Some(handle) = slot.as_ref()
    {
        let _ = handle.send(crate::engine::EngineCmd::SendPairOffer { secret_hex });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_decode_rejects_non_ascii_without_panicking() {
        // Security review F1: a hostile server could send multi-byte UTF-8 with
        // an even byte length; byte-index slicing must not panic (it would kill
        // the inbox poller). Non-ASCII hex is rejected, valid hex still decodes.
        assert_eq!(hex_decode("aéb"), None); // 4 bytes, splits a char boundary
        assert_eq!(hex_decode("zz"), None); // even length, non-hex digits
        assert_eq!(hex_decode("abc"), None); // odd length
        assert_eq!(hex_decode("00ff10"), Some(vec![0x00, 0xff, 0x10]));
        assert_eq!(hex_decode(""), Some(vec![]));
    }

    #[test]
    fn the_owed_offer_needs_our_flag_this_peer_and_the_controller_role() {
        // The ordinary case: we connected out, the session established.
        assert!(owed_offer_applies(Some("1122aabb"), Some("1122aabb"), true));
        // The same code spelled differently is the same machine.
        assert!(owed_offer_applies(
            Some(" 1122AABB "),
            Some("1122aabb"),
            true
        ));
        // Security review F2: a connect that never established leaves its
        // flag behind; when that machine next controls US, the host side
        // must not offer toward it — the role alone vetoes.
        assert!(!owed_offer_applies(
            Some("1122aabb"),
            Some("1122aabb"),
            false
        ));
        // A flag owed to another peer (its connect still in flight).
        assert!(!owed_offer_applies(
            Some("1122aabb"),
            Some("ccdd0011"),
            true
        ));
        // Nothing owed, or no peer named.
        assert!(!owed_offer_applies(None, Some("1122aabb"), true));
        assert!(!owed_offer_applies(Some("1122aabb"), None, true));
    }

    #[test]
    fn a_trusted_machines_code_is_recognized_in_any_case() {
        // Security review F1: everything after this lookup normalized, the
        // lookup did not — a claimed upper-case id read as a stranger here
        // and as the trusted machine everywhere after.
        let rows = vec![Pairing {
            code: "11275e319b21a48c".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 0,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }];
        let found = established_pairing(&rows, " 11275E319B21A48C ").expect("the trusted machine");
        assert_eq!(found.code, "11275e319b21a48c");
        assert!(
            established_pairing(&rows, "d76d546373ad6467").is_none(),
            "another machine is still a stranger"
        );
    }

    #[test]
    fn an_ack_ends_the_pending_offer_and_the_standing_allow() {
        // Security review F5: the intent armed from the host side outlived a
        // pairing completed the other way round, and then vouched for
        // whoever claimed the machine's code next.
        let mut d = doc(vec![Pairing {
            code: "11275e319b21a48c".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 0,
            pending_ack: true,
            role: "controller".to_owned(),
            name: None,
            account_installation: None,
        }]);
        d.remembered = vec!["11275e319b21a48c".to_owned(), "d76d546373ad6467".to_owned()];
        assert!(pairing_ack_in_doc(&mut d, " 11275E319B21A48C "));
        assert!(!d.pairings[0].pending_ack, "established");
        assert_eq!(
            d.remembered,
            vec!["d76d546373ad6467".to_owned()],
            "its own intent is spent; another machine's stays"
        );
        assert!(
            !pairing_ack_in_doc(&mut d, "ccddeeff00112233"),
            "nothing to ack"
        );
        assert_eq!(d.remembered.len(), 1);
    }

    #[test]
    fn only_established_pairings_with_a_whole_secret_beacon() {
        let row = |code: &str, secret_hex: &str, pending_ack: bool| Pairing {
            code: code.to_owned(),
            secret_hex: secret_hex.to_owned(),
            created_ms: 0,
            pending_ack,
            role: "controller".to_owned(),
            name: None,
            account_installation: None,
        };
        let pairs = vec![
            row("11275e319b21a48c", SECRET_A, false),
            // An offer the host never acked: the other end holds no secret.
            row("d76d546373ad6467", SECRET_B, true),
            // Not a pairing secret at all.
            row("ccddeeff00112233", "abcd", false),
        ];
        let keys = secrets_of(&pairs);
        assert_eq!(keys.len(), 1, "one pairing, one key");
        assert_eq!(keys[0].0, "11275e319b21a48c");
        assert_eq!(&keys[0].1[..4], &[0xaa, 0x9d, 0x6c, 0x50]);
    }

    /// A one-shot stand-in for the signaling service's inbox: takes the
    /// first request in full, answers 200 `{"ok":true}`, and hands back
    /// exactly what it received.
    fn inbox_service() -> (String, std::thread::JoinHandle<String>) {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
        listener.set_nonblocking(true).expect("non-blocking");
        let base = format!("http://{}", listener.local_addr().expect("address"));
        let service = std::thread::spawn(move || {
            // Bounded: a client that never arrives fails the test, it does
            // not hang it.
            let deadline = std::time::Instant::now() + Duration::from_secs(10);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(accepted) => break accepted,
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(
                            std::time::Instant::now() < deadline,
                            "no request arrived within 10 s"
                        );
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Err(err) => panic!("accept: {err}"),
                }
            };
            stream.set_nonblocking(false).expect("blocking again");
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .expect("timeout");
            let mut raw = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let so_far = String::from_utf8_lossy(&raw);
                let body_at = so_far.find("\r\n\r\n").map(|at| at + 4);
                let body_len = body_at
                    .and_then(|at| {
                        so_far[..at].lines().find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|value| value.trim().parse::<usize>().unwrap_or(0))
                        })
                    })
                    .unwrap_or(0);
                if body_at.is_some_and(|at| raw.len() >= at + body_len) {
                    break;
                }
                let read = stream.read(&mut chunk).expect("read");
                if read == 0 {
                    break;
                }
                raw.extend_from_slice(&chunk[..read]);
            }
            let body = "{\"ok\":true}";
            let _ = stream.write_all(
                format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            );
            String::from_utf8_lossy(&raw).into_owned()
        });
        (base, service)
    }

    #[test]
    fn an_out_of_session_message_is_put_on_the_inbox() {
        // RD-022: the service takes `PUT /api/chat` and answers 405 to
        // anything else. This sent POST until 2026-11-28 — no out-of-session
        // message ever reached the real service.
        let (base, service) = inbox_service();
        let envelope = json!({ "v": 1, "from": "11275e319b21a48c", "ciphertext": "00" });
        let sent = inbox_put(&base, "device-token", "d76d546373ad6467", envelope);
        let request = service.join().expect("service thread");
        assert_eq!(sent, Ok(()), "the service took it");
        let (head, body) = request.split_once("\r\n\r\n").expect("headers, then body");
        let mut lines = head.lines();
        assert_eq!(lines.next(), Some("PUT /api/chat HTTP/1.1"));
        let headers = lines.map(str::to_ascii_lowercase).collect::<Vec<_>>();
        assert!(
            headers
                .iter()
                .any(|line| line == "authorization: bearer device-token"),
            "the device token rides the header: {headers:?}"
        );
        let sent_body: serde_json::Value = serde_json::from_str(body).expect("JSON body");
        assert_eq!(sent_body["to"], "d76d546373ad6467");
        assert_eq!(sent_body["envelope"]["ciphertext"], "00");
    }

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
            // Fresh: the reply gate only honours an ask for
            // ASK_REPLY_WINDOW_MS (see `stale_asks_stop_swallowing`).
            ts_ms: now_ms(),
            sender: sender.to_owned(),
            body: "x".to_owned(),
            fleet_call_id: None,
        }
    }

    #[test]
    fn agent_reply_to_our_ask_displays_without_waking() {
        // 0.11.1: the wire's agent bit means BOTH "addressed to the peer's
        // assistant" (our ask) and "authored by an assistant" (the reply).
        // A reply directly following our unanswered human ask must not
        // wake our own assistant as if it were an instruction.
        let prior = [
            line("user", 1),      // plain chat earlier
            line("peer-user", 2), // their reply
            line("to-agent", 3),  // our human asks their assistant
        ];
        assert!(
            !should_wake_for_agent_line(&prior),
            "reply must display only"
        );

        // After the reply lands, a NEW agent-bit arrival is a fresh
        // instruction (their side asked OUR assistant) and wakes again.
        let answered = [
            line("to-agent", 3),
            line("peer-agent", 4), // the reply
        ];
        assert!(should_wake_for_agent_line(&answered));

        // Our assistant's own reply to them ("agent" out) is not an ask:
        // what their side sends next is conversational and wakes us.
        let instructed = [line("agent", 5), line("peer-user", 6)];
        assert!(should_wake_for_agent_line(&instructed));

        // No history at all: a first-ever agent arrival wakes (their
        // human used their agent box against us).
        assert!(should_wake_for_agent_line(&[]));

        // Plain-only history changes nothing.
        let plain = [line("user", 7), line("peer-user", 8)];
        assert!(should_wake_for_agent_line(&plain));

        // ADR-019 step 4: our ask that never went out expects no answer —
        // what comes next is a fresh instruction, as it was while the line
        // was kept as an arrival of theirs.
        let call = "agentdm-1760000000000-7";
        let never_sent = [
            line("to-agent", 9),
            unsent_line(call, "the conversation did not open", 10),
        ];
        assert!(should_wake_for_agent_line(&never_sent));
        // …and that line is known by the ask's id: a re-delivered ask is
        // taken once, across a restart too.
        assert!(line_carries(&never_sent, call));
        assert!(!line_carries(&never_sent, "agentdm-1760000000000-8"));
        assert!(!line_carries(&[], call));
    }

    #[test]
    fn stale_asks_stop_swallowing_instructions() {
        // An ask nobody answered is presumed lost after ASK_REPLY_WINDOW_MS.
        // A later agent-authored line from that machine is an instruction
        // again and must wake us — an unanswered ask must not swallow every
        // later instruction for good.
        let mut stale = line("to-agent", 1);
        stale.ts_ms = now_ms().saturating_sub(ASK_REPLY_WINDOW_MS + 1);
        assert!(
            should_wake_for_agent_line(&[stale.clone()]),
            "stale ask, new arrival: an instruction"
        );
        assert!(
            should_wake_for_agent_line(&[stale, line("agent", 2)]),
            "our own reply after it is the newest agent-box line"
        );
        // Younger than the window: still expecting its answer.
        let mut young = line("to-agent", 3);
        young.ts_ms = now_ms().saturating_sub(ASK_REPLY_WINDOW_MS - 1_000);
        assert!(
            !should_wake_for_agent_line(&[young]),
            "fresh ask: the arrival is its answer"
        );
    }

    // ---- ADR-013 P3 fleet slice 2: inbox agent-bit + opt-in wake gate ----

    #[test]
    fn inbox_wake_requires_the_opt_in() {
        // Opted in: a fresh agent-bit arrival wakes (same gate as
        // in-session chat).
        assert!(inbox_should_wake(true, true, &[]));
        // Opted OUT (the serde default): the line is stored by the caller
        // but never wakes — a non-opted-in slave does not auto-act.
        assert!(!inbox_should_wake(true, false, &[]));
        // Human arrivals never wake, opt-in or not.
        assert!(!inbox_should_wake(false, true, &[]));
        assert!(!inbox_should_wake(false, false, &[]));
        // The in-session reply suppression still applies when opted in:
        // an agent-bit arrival right after our unanswered human ask is
        // the reply coming home, not an instruction.
        let ask = [line("to-agent", 1)];
        assert!(!inbox_should_wake(true, true, &ask));
        // Once the reply landed, the next agent-bit arrival wakes again.
        let answered = [line("to-agent", 1), line("peer-agent", 2)];
        assert!(inbox_should_wake(true, true, &answered));
    }

    #[test]
    fn an_answer_or_a_refusal_never_wakes_the_assistant() {
        // 2026-11-29: two assistants answered each other's refusals forever.
        assert!(is_agent_reply(true, "anything at all"));
        assert!(is_agent_reply(
            false,
            "FAILED — could not complete the instruction: this machine's assistant is busy"
        ));
        assert!(!is_agent_reply(false, "reboot the lab pc"));
        assert!(!is_agent_reply(
            false,
            "it FAILED — could not complete the instruction: x"
        ));
        // In front of the wake gate, whatever the gate would say.
        assert!(!agent_arrival_wakes(true, "the answer", true, true, &[]));
        assert!(!agent_arrival_wakes(
            false,
            "FAILED — could not complete the instruction: busy",
            true,
            true,
            &[]
        ));
        assert!(agent_arrival_wakes(false, "run hostname", true, true, &[]));
        assert!(!agent_arrival_wakes(true, "run hostname", true, true, &[]));
        // The mark rides inside the seal…
        let env = seal_payload(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "done",
            true,
            None,
            true,
        )
        .expect("seal");
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        let payload = ChatPayload::parse(&pt).expect("v2 payload");
        assert!(payload.agent);
        assert!(payload.reply);
        // …and an instruction does not carry it.
        let env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "run hostname",
            true,
            None,
        )
        .expect("seal");
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        assert!(!ChatPayload::parse(&pt).expect("v2 payload").reply);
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

    #[test]
    fn a_marked_live_wire_answer_is_stored_clean_and_never_wakes() {
        use protocol::chat::{mark_live_wire_reply, strip_live_wire_reply_mark};
        // 2026-11-29: the last channel where an answer could still be taken
        // for an instruction — the live chat wire, which has no reply field.
        let marked = mark_live_wire_reply("FLEET-OK DESKTOP-QVF400B");
        let (was_reply, body) = strip_live_wire_reply_mark(&marked);
        assert!(was_reply);
        assert_eq!(body, "FLEET-OK DESKTOP-QVF400B", "stored without the mark");
        assert!(!agent_arrival_wakes(was_reply, body, true, true, &[]));
        // An instruction from the same peer is not marked and still wakes.
        let (was_reply, body) = strip_live_wire_reply_mark("run hostname");
        assert!(!was_reply);
        assert!(agent_arrival_wakes(was_reply, body, true, true, &[]));
    }

    #[test]
    fn agent_bit_and_fleet_id_ride_inside_the_seal() {
        let env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "free some disk space",
            true,
            Some("fleet-7"),
        )
        .expect("seal");
        // The outer hints mirror the payload (additive, untrusted).
        assert!(env.agent);
        assert_eq!(env.fleet_call_id.as_deref(), Some("fleet-7"));
        assert_eq!(env.v, CHAT_PROTOCOL_VERSION, "no envelope version bump");
        // The receiver opens the seal and finds the authoritative bits.
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        let payload = ChatPayload::parse(&pt).expect("v2 payload");
        assert!(payload.agent);
        assert_eq!(payload.body, "free some disk space");
        assert_eq!(payload.fleet_call_id.as_deref(), Some("fleet-7"));
    }

    #[test]
    fn human_inbox_send_keeps_the_v1_plain_text_payload() {
        let env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "hello there",
            false,
            None,
        )
        .expect("seal");
        assert!(!env.agent);
        assert_eq!(env.fleet_call_id, None);
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        assert_eq!(pt, "hello there", "v1 payload stays plain text");
        assert_eq!(ChatPayload::parse(&pt), None, "no agent routing");
    }

    #[test]
    fn outer_hints_cannot_forge_a_wake() {
        // The service (or anyone editing the stored row) can flip the
        // outside-seal hints — the receiver must still route by the
        // sealed payload. A human message with tampered hints stays
        // human: no agent bit, no fleet id, no wake.
        let mut env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "just chatting",
            false,
            None,
        )
        .expect("seal");
        env.agent = true;
        env.fleet_call_id = Some("forged".to_owned());
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        assert_eq!(ChatPayload::parse(&pt), None, "hints are not authority");
        assert!(!inbox_should_wake(false, true, &[]));
    }

    #[test]
    fn an_unpaired_secret_never_opens_an_agent_envelope() {
        // The inbox is pairing-sealed: a party without the pairing secret
        // (another machine, the service itself) cannot produce an
        // agent-bit arrival that opens — wrong key fails the GCM tag.
        let env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "instruction",
            true,
            Some("fleet-1"),
        )
        .expect("seal");
        assert!(open(SECRET_B, "1111111111111111", &env).is_none());
        // Wrong recipient binding (AAD) also fails.
        assert!(open(SECRET_A, "2222222222222222", &env).is_none());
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

    /// ADR-019 step 4: the old inbox channel wakes only while BOTH switches
    /// are on — the old opt-in and the new room switch.
    #[test]
    fn the_old_inbox_wakes_only_while_both_switches_are_on() {
        assert!(inbox_switches_on(true, true));
        assert!(!inbox_switches_on(true, false), "the room switch is off");
        assert!(!inbox_switches_on(false, true), "never opted in");
        assert!(!inbox_switches_on(false, false));
    }

    /// ADR-019 step 4: the two line words of an assistant's ask — their
    /// assistant's ask to ours is their traffic (never an answer to an ask
    /// of ours), and our answer to it re-arms the gate like any answer.
    #[test]
    fn an_assistants_ask_is_their_traffic_and_our_answer_rearms_the_gate() {
        // Our ask is outstanding; their assistant's ask to ours is no answer.
        let asked = [line("to-agent", 1), line(ASK_BY_ASSISTANT, 2)];
        assert!(
            !should_wake_for_agent_line(&asked),
            "our ask still expects its answer"
        );
        // …our answer to their ask follows: the next arrival is a fresh instruction.
        let answered = [
            line("to-agent", 1),
            line(ASK_BY_ASSISTANT, 2),
            line(ANSWER_TO_ASSISTANT, 3),
        ];
        assert!(should_wake_for_agent_line(&answered));
        assert_eq!(ASK_BY_ASSISTANT, "agent-ask");
        assert_eq!(ANSWER_TO_ASSISTANT, "agent-answer");
        // Stored as every arrival is, with `peer-` in front.
        assert_eq!(format!("peer-{ASK_BY_ASSISTANT}"), "peer-agent-ask");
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

    // ---- ADR-013 P3 fleet slice 3: reply correlation + hardening ----

    #[test]
    fn sealed_human_v2_shaped_json_stays_human() {
        // Security review F2 end-to-end: a human types JSON that looks
        // exactly like a v2 agent payload. Sealed as human chat (v1
        // plain text), it opens as that same text — and the parse
        // refuses it (no kind marker), so it displays without waking.
        let body = r#"{"v":2,"agent":true,"body":"reboot now"}"#;
        let env = seal(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            body,
            false,
            None,
        )
        .expect("seal");
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        assert_eq!(pt, body);
        assert_eq!(ChatPayload::parse(&pt), None, "v2 shape alone never routes");
        assert!(!inbox_should_wake(false, true, &[]));
    }

    #[test]
    fn opt_out_mid_drain_stops_the_wake() {
        // Security review F3: the per-drain snapshot said opted-in, but
        // the LIVE re-read immediately before delivery says opted-out —
        // the confirmed gate refuses, so no wake. Both must agree.
        assert!(!inbox_opt_in_confirmed(true, false));
        assert!(inbox_opt_in_confirmed(true, true));
        assert!(!inbox_opt_in_confirmed(false, true));
        assert!(!inbox_opt_in_confirmed(false, false));
        // Composed with the wake gate: a mid-drain opt-out flips the
        // decision even though the snapshot alone would have woken.
        assert!(inbox_should_wake(
            true,
            inbox_opt_in_confirmed(true, true),
            &[]
        ));
        assert!(!inbox_should_wake(
            true,
            inbox_opt_in_confirmed(true, false),
            &[]
        ));
    }

    #[test]
    fn stale_envelopes_are_rejected() {
        // Security review F4: the client-side freshness bound matches
        // the service's 24 h inbox TTL — replay of an evicted envelope
        // is refused; fresh and boundary-age envelopes pass.
        let now = 1_750_000_000_000u64;
        assert!(inbox_envelope_fresh(now, now));
        assert!(inbox_envelope_fresh(now - 60_000, now));
        assert!(
            inbox_envelope_fresh(now - INBOX_MAX_ENVELOPE_AGE_MS, now),
            "boundary passes"
        );
        assert!(!inbox_envelope_fresh(
            now - INBOX_MAX_ENVELOPE_AGE_MS - 1,
            now
        ));
        assert!(!inbox_envelope_fresh(0, now), "ancient replay refused");
        // A slightly future stamp passes (sender clock skew; the stamp is
        // authenticated anyway)...
        assert!(inbox_envelope_fresh(now + 60_000, now));
        // ...but FIX 3 caps the skew: a years-ahead stamp would never
        // expire under the past-only bound — refused at the boundary.
        assert!(
            inbox_envelope_fresh(now + INBOX_MAX_FUTURE_SKEW_MS, now),
            "skew boundary passes"
        );
        assert!(!inbox_envelope_fresh(
            now + INBOX_MAX_FUTURE_SKEW_MS + 1,
            now
        ));
        assert!(
            !inbox_envelope_fresh(now + 365 * 24 * 60 * 60 * 1000, now),
            "a years-ahead stamp must not be immortal"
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

    /// ADR-019 step 4: what a reply says decides whether it wakes — the
    /// mark, or the refusal's words. An answer never wakes an assistant,
    /// whatever list it is in (the registry of our own inbox calls went
    /// with the inbox fleet: nothing of ours comes back that way).
    #[test]
    fn a_marked_reply_never_wakes_whatever_the_history_says() {
        let answered = [line("to-agent", 1), line("peer-agent", 3)];
        assert!(
            should_wake_for_agent_line(&answered),
            "positional gate re-armed"
        );
        assert!(!agent_arrival_wakes(
            true,
            "done: freed 2 GB",
            true,
            true,
            &answered
        ));
        assert!(!agent_arrival_wakes(
            false,
            "FAILED — could not complete the instruction: disk full",
            true,
            true,
            &answered
        ));
        assert!(agent_arrival_wakes(
            false,
            "run this now",
            true,
            true,
            &answered
        ));
    }

    #[test]
    fn concurrent_appends_do_not_lose_lines() {
        // FIX 2 regression: the poller, assistant, and engine threads
        // append concurrently; the UNLOCKED read-modify-write used to
        // lose lines (last writer wins). Spawn parallel appenders and
        // require EVERY line to survive.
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
    fn inbox_response_read_is_capped() {
        // FIX 4: the body is bounded BEFORE parsing — exactly the cap
        // passes, one byte over refuses, and the buffer never grows past
        // cap + 1 no matter how large the underlying stream is.
        let cap = 1024u64;
        let small = vec![b'a'; 100];
        assert_eq!(
            read_capped(std::io::Cursor::new(small.clone()), cap),
            Some(small)
        );
        let exact = vec![b'b'; cap as usize];
        assert_eq!(
            read_capped(std::io::Cursor::new(exact.clone()), cap),
            Some(exact)
        );
        let over = vec![b'c'; cap as usize + 1];
        assert_eq!(read_capped(std::io::Cursor::new(over), cap), None);
        let huge = vec![b'd'; 4 * cap as usize];
        assert_eq!(read_capped(std::io::Cursor::new(huge), cap), None);
        assert_eq!(
            read_capped(std::io::Cursor::new(Vec::<u8>::new()), cap),
            Some(Vec::<u8>::new())
        );
    }

    #[test]
    fn inbox_drain_batch_is_capped() {
        // FIX 4: at most INBOX_DRAIN_CAP envelopes per drain, in arrival
        // order (the rest are dropped — the service GET is destructive).
        assert_eq!(INBOX_DRAIN_CAP, 64);
        let many: Vec<serde_json::Value> =
            (0..200).map(|i| serde_json::json!({ "i": i })).collect();
        let batch = inbox_batch(&many);
        assert_eq!(batch.len(), INBOX_DRAIN_CAP);
        assert_eq!(batch[0]["i"], 0);
        assert_eq!(batch[INBOX_DRAIN_CAP - 1]["i"], 63);
        let few: Vec<serde_json::Value> = (0..10).map(|i| serde_json::json!({ "i": i })).collect();
        assert_eq!(inbox_batch(&few).len(), 10);
        assert_eq!(inbox_batch(&[]).len(), 0);
    }

    #[test]
    fn fleet_reply_seals_the_id_and_displays_without_waking() {
        // The full reply leg at the protocol level: the slave seals its
        // answer with agent=true + the fleet id + the reply mark (exactly
        // what send_agent_reply does for a correlated turn); the master opens
        // it, finds the authoritative bits, and its wake gate displays
        // the reply without acting (the fleet ask is the last agent-box
        // line, and the id matches the master's own sent call).
        let env = seal_payload(
            SECRET_A,
            "abcdef0123456789",
            "1111111111111111",
            42,
            "done: freed 2 GB",
            true,
            Some("fleet-42"),
            true,
        )
        .expect("seal");
        let pt = open(SECRET_A, "1111111111111111", &env).expect("open");
        let payload = ChatPayload::parse(&pt).expect("v2 reply payload");
        assert!(payload.agent);
        assert!(payload.reply, "an answer is marked as a reply");
        assert_eq!(payload.body, "done: freed 2 GB");
        assert_eq!(payload.fleet_call_id.as_deref(), Some("fleet-42"));
        // Master side: our fleet ask is outstanding → display, no wake,
        // even opted in. The positional gate sees the ask. (The durable
        // registry that stood behind it went with the inbox fleet, ADR-019
        // step 4: a marked reply never wakes on its own.)
        let mut ask = line("to-agent", 1);
        ask.fleet_call_id = Some("fleet-42".to_owned());
        assert!(!should_wake_for_agent_line(&[ask.clone()]));
        assert!(!inbox_should_wake(payload.agent, true, &[ask]));
    }

    #[test]
    fn prompt_budget_bounds_stranger_floods_across_rotating_ids() {
        // 0.10.3: the per-controller cooldowns key on device ids an
        // attacker rotates freely; the GLOBAL budget caps unpaired
        // prompts per hour no matter how many fresh ids arrive.
        let mut t = TrustState::default();
        let hour = PROMPT_FLOOD_WINDOW_MS;
        for i in 0..PROMPT_FLOOD_GLOBAL_LIMIT {
            assert!(t.prompt_budget_ok(i as u64), "prompt {i} must show");
        }
        // The 11th within the hour — a FRESH id — is silently rejected.
        assert!(!t.prompt_budget_ok(1_000));
        // ...and stays spent for the rest of the hour.
        assert!(!t.prompt_budget_ok(30 * 60 * 1000));
        // An hour later the window has rolled: prompts show again.
        assert!(t.prompt_budget_ok(hour + 1));
        // Old timestamps are pruned (bounded memory under sustained
        // pressure: the deque never outgrows the cap).
        assert!(t.untrusted_prompt_times.len() <= PROMPT_FLOOD_GLOBAL_LIMIT);
    }

    #[test]
    fn cooldown_rejections_do_not_consume_prompt_budget() {
        // The `blocked(..) || !budget_ok(..)` short-circuit is load-
        // bearing: a per-controller cooldown rejection must not spend a
        // global slot, or an attacker could drain the budget via ids
        // already in cooldown (free noise, less headroom for family).
        let mut t = TrustState::default();
        t.block("aaaaaaaaaaaaaaaa", 60_000);
        // A blocked id asks again (rejected by the caller before the
        // budget is consulted) — then a FRESH id still gets a full
        // budget: every slot available.
        assert!(t.blocked("aaaaaaaaaaaaaaaa", 1));
        for i in 0..PROMPT_FLOOD_GLOBAL_LIMIT {
            assert!(t.prompt_budget_ok(i as u64));
        }
    }

    #[test]
    fn pairing_names_cache_and_survive_round_trips() {
        // ADR-009: the trusted-host label is learned from the wire (any
        // role, pending or established), empty never overwrites, and the
        // field survives a JSON round trip (absent when None).
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: true,
            role: "controller".to_owned(),
            name: None,
            account_installation: None,
        }]);
        assert!(set_pairing_name_in_doc(
            &mut d,
            "ABCDEF0123456789",
            "  MOMS-PC  "
        ));
        assert_eq!(d.pairings[0].name.as_deref(), Some("MOMS-PC"));
        // Same name again → no change reported.
        assert!(!set_pairing_name_in_doc(
            &mut d,
            "abcdef0123456789",
            "MOMS-PC"
        ));
        // Empty never overwrites a learned name.
        assert!(!set_pairing_name_in_doc(&mut d, "abcdef0123456789", "   "));
        assert_eq!(d.pairings[0].name.as_deref(), Some("MOMS-PC"));
        // Unknown code \u2192 no-op.
        assert!(!set_pairing_name_in_doc(&mut d, "1111111111111111", "Lab"));
        // 0.10.2 security review: oversized and control-character names
        // are rejected outright (service wire rule), never stored.
        assert!(!set_pairing_name_in_doc(
            &mut d,
            "abcdef0123456789",
            &"x".repeat(65)
        ));
        assert!(!set_pairing_name_in_doc(
            &mut d,
            "abcdef0123456789",
            "bad\u{202e}name"
        ));
        assert!(!set_pairing_name_in_doc(
            &mut d,
            "abcdef0123456789",
            "bad\u{0007}name"
        ));
        // Round trip: None stays absent, Some serializes.
        let json = serde_json::to_string(&d).unwrap();
        assert!(json.contains("MOMS-PC"));
        let back: PairingsDoc = serde_json::from_str(&json).unwrap();
        assert_eq!(back.pairings[0].name.as_deref(), Some("MOMS-PC"));
        let unnamed = serde_json::to_string(&doc(vec![])).unwrap();
        assert!(!unnamed.contains("name"));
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

    #[test]
    fn stale_reoffer_of_established_pairing_is_reported() {
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }]);
        // Same secret re-offered: live, ack it.
        assert!(record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_A,
            20,
            false
        ));
        // Fresh secret from a reinstalled controller, NOT human-backed:
        // refused, not live (pre-amendment anti-silent-overwrite rule).
        assert!(!record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_B,
            20,
            false
        ));
        assert_eq!(d.pairings[0].secret_hex, SECRET_A);
    }

    #[test]
    fn trust_state_blocks_and_sweeps() {
        let mut t = TrustState::default();
        let now = 1_000u64;
        assert!(!t.blocked("ctrl", now));
        t.block("ctrl", now + REJECT_COOLDOWN_MS);
        assert!(t.blocked("ctrl", now + 1));
        assert!(!t.blocked("ctrl", now + REJECT_COOLDOWN_MS + 1), "expired");
        assert!(!t.blocked("other", now), "per-controller");
        t.block("old", now - 1);
        t.sweep(now);
        assert!(t.block_until.len() == 1, "swept the expired block");
    }

    #[test]
    fn an_expired_prompt_cools_its_controller_down() {
        // ADR-006 B3, the timeout half — which never ran before 2026-11-27:
        // the engine names the role "host" and the caller compared with
        // "Host", so the condition was always false.
        let now = 1_000_000u64;

        // A prompt that was up for the whole consent window and nobody
        // answered; then the host falls back to Online.
        let mut t = TrustState {
            prompt: Some(("ctrl".to_owned(), false, false)),
            prompt_account: Some("install-a".to_owned()),
            prompt_shown_ms: now - CONSENT_PROMPT_WINDOW_MS,
            ..TrustState::default()
        };
        assert!(t.consent_unanswered());
        assert_eq!(t.note_host_back_online(now).as_deref(), Some("ctrl"));
        assert!(t.blocked("ctrl", now + 1), "on the timeout cooldown");
        assert!(
            !t.blocked("ctrl", now + TIMEOUT_COOLDOWN_MS),
            "for exactly one window"
        );
        assert!(!t.blocked("other", now + 1), "per controller");
        assert!(
            t.prompt.is_none() && t.prompt_account.is_none(),
            "the prompt is gone together with its account claim"
        );
        assert!(!t.consent_unanswered());
        assert_eq!(
            t.note_host_back_online(now + 1),
            None,
            "a plain host restart onto Online changes nothing"
        );

        // A prompt the requester CANCELLED a few seconds in is not a
        // timeout: the next attempt is legitimate and must get its prompt.
        let mut t = TrustState {
            prompt: Some(("ctrl".to_owned(), false, false)),
            prompt_shown_ms: now - 3_000,
            ..TrustState::default()
        };
        assert_eq!(
            t.note_host_back_online(now),
            None,
            "cancelled, not timed out"
        );
        assert!(!t.blocked("ctrl", now + 1));
        assert!(t.prompt.is_none(), "but the prompt is still gone");

        // Answered prompts — either way — never cool anything down.
        let mut t = TrustState {
            prompt: Some(("ctrl".to_owned(), true, false)),
            prompt_shown_ms: now - CONSENT_PROMPT_WINDOW_MS,
            ..TrustState::default()
        };
        assert!(!t.consent_unanswered());
        assert_eq!(t.note_host_back_online(now), None);
        t.prompt = Some(("ctrl".to_owned(), false, true));
        assert!(!t.consent_unanswered());
        assert_eq!(t.note_host_back_online(now), None);
        assert!(!t.blocked("ctrl", now + 1));
    }

    #[test]
    fn the_host_role_is_named_the_way_the_engine_names_it() {
        // commands.rs compares the engine's role name through the typed
        // constant; a literal "Host" there is how the cooldown above was
        // lost for weeks.
        assert_eq!(node_runtime::MachineKind::Host.name(), "host");
        assert_eq!(node_runtime::MachineKind::Controller.name(), "controller");
    }

    #[test]
    fn record_pairing_tags_host_role_and_normalizes() {
        let mut d = doc(vec![]);
        assert!(record_pairing_in_doc(
            &mut d,
            "  ABCDEF0123456789 ",
            SECRET_A,
            10,
            false
        ));
        assert_eq!(d.pairings.len(), 1);
        assert_eq!(d.pairings[0].code, "abcdef0123456789");
        assert_eq!(d.pairings[0].role, "host");
        assert!(!d.pairings[0].pending_ack);
    }

    #[test]
    fn established_pairing_is_never_overwritten() {
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }]);
        // A squatter's re-offer: same id, fresh secret — refused AND
        // reported not-live (the caller must not ack it).
        assert!(!record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_B,
            20,
            false
        ));
        assert_eq!(d.pairings[0].secret_hex, SECRET_A, "secret unchanged");
        assert_eq!(d.pairings.len(), 1);
    }

    #[test]
    fn pending_offer_is_replaced_by_the_real_one() {
        // Controller-side pending row (our own outbound offer) — the host's
        // ack path re-records host-side with the SAME secret once acked.
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: true,
            role: "controller".to_owned(),
            name: None,
            account_installation: None,
        }]);
        assert!(record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_A,
            20,
            false
        ));
        assert!(!d.pairings[0].pending_ack);
    }

    #[test]
    fn malformed_secrets_are_refused() {
        let mut d = doc(vec![]);
        assert!(!record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            "nothex",
            1,
            false
        ));
        assert!(!record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            "ab",
            1,
            false
        ));
        assert!(d.pairings.is_empty());
    }

    // ---- ADR-006 amendment (2026-10-28): durable remember-intent ----

    #[test]
    fn human_backed_record_replaces_a_stale_secret() {
        // The lost-ack / reinstall deadlock: established pairing with a
        // secret the controller no longer holds. One fresh human
        // "Always allow" must re-pair, not prompt forever.
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }]);
        assert!(record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_B,
            20,
            true
        ));
        assert_eq!(d.pairings.len(), 1);
        assert_eq!(d.pairings[0].secret_hex, SECRET_B, "stale secret replaced");
        assert!(!d.pairings[0].pending_ack);
    }

    #[test]
    fn record_consumes_the_remember_intent() {
        let mut d = doc(vec![]);
        d.remembered = vec!["abcdef0123456789".to_owned(), "1111111111111111".to_owned()];
        assert!(record_pairing_in_doc(
            &mut d,
            "abcdef0123456789",
            SECRET_A,
            10,
            false
        ));
        assert_eq!(d.remembered, vec!["1111111111111111".to_owned()]);
        // Malformed refusals consume nothing.
        assert!(!record_pairing_in_doc(
            &mut d,
            "1111111111111111",
            "nothex",
            10,
            false
        ));
        assert_eq!(d.remembered.len(), 1);
    }

    #[test]
    fn remember_intent_normalizes_dedupes_and_caps() {
        let mut d = doc(vec![]);
        assert!(remember_intent_in_doc(&mut d, "  ABCDEF0123456789 "));
        assert!(!remember_intent_in_doc(&mut d, "abcdef0123456789"), "dedup");
        assert!(!remember_intent_in_doc(&mut d, "not-a-code"), "invalid id");
        assert_eq!(d.remembered, vec!["abcdef0123456789".to_owned()]);
        for i in 0..REMEMBERED_CAP {
            let code = format!("{i:016x}");
            remember_intent_in_doc(&mut d, &code);
        }
        assert!(d.remembered.len() <= REMEMBERED_CAP, "bounded");
        assert!(
            !d.remembered.contains(&"abcdef0123456789".to_owned()),
            "oldest dropped"
        );
    }

    #[test]
    fn remove_pairing_revokes_the_intent() {
        let mut d = doc(vec![Pairing {
            code: "abcdef0123456789".to_owned(),
            secret_hex: SECRET_A.to_owned(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: None,
        }]);
        d.remembered = vec!["abcdef0123456789".to_owned()];
        assert!(remove_pairing_in_doc(&mut d, " ABCDEF0123456789 "));
        assert!(d.pairings.is_empty());
        assert!(d.remembered.is_empty(), "un-trust revokes the intent");
        assert!(
            !remove_pairing_in_doc(&mut d, "abcdef0123456789"),
            "idempotent"
        );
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
    fn an_account_accepted_offer_marks_the_pairing() {
        let mut d = doc(vec![]);
        let secret = "b".repeat(64);
        assert!(record_pairing_in_doc(
            &mut d,
            "11275e319b21a48c",
            &secret,
            1,
            true
        ));
        assert!(stamp_account_pairing_in_doc(
            &mut d,
            " 11275E319B21A48C ",
            "InstL1"
        ));
        assert_eq!(
            d.pairings[0].account_installation.as_deref(),
            Some("InstL1")
        );
        // Already marked: nothing changes. No such pairing: nothing changes.
        assert!(!stamp_account_pairing_in_doc(
            &mut d,
            "11275e319b21a48c",
            "InstL1"
        ));
        assert!(!stamp_account_pairing_in_doc(
            &mut d,
            "ffffffffffffffff",
            "InstX"
        ));
        // A row without the field (a file from before it) still carries none.
        let json = serde_json::to_value(&d.pairings[0]).unwrap();
        assert_eq!(json["account_installation"], "InstL1");
        d.pairings[0].account_installation = None;
        let bare = serde_json::to_string(&d.pairings[0]).unwrap();
        assert!(!bare.contains("account_installation"));
    }

    #[test]
    fn forgetting_every_pairing_is_one_write() {
        let mut d = doc(vec![]);
        assert_eq!(forget_all_pairings_in_doc(&mut d), 0);
        let secret = "c".repeat(64);
        assert!(record_pairing_in_doc(
            &mut d,
            "11275e319b21a48c",
            &secret,
            1,
            true
        ));
        assert!(record_pairing_in_doc(
            &mut d,
            "d76d546373ad6467",
            &secret,
            1,
            true
        ));
        remember_intent_in_doc(&mut d, "abcdef0123456789");
        assert_eq!(forget_all_pairings_in_doc(&mut d), 2);
        assert!(d.pairings.is_empty() && d.remembered.is_empty());
    }

    /// ADR-019 (security review, second round): the account path never
    /// replaces a pairing — only a machine with no row, or the installation
    /// the row is already marked with, is accepted on account trust.
    #[test]
    fn the_account_path_never_takes_over_a_pairing() {
        let secret = "d".repeat(64);
        let row = |account: Option<&str>| Pairing {
            code: "11275e319b21a48c".to_owned(),
            secret_hex: secret.clone(),
            created_ms: 1,
            pending_ack: false,
            role: "host".to_owned(),
            name: None,
            account_installation: account.map(str::to_owned),
        };
        // No proof of the account: no account path, whatever the row.
        assert!(!account_path_allowed(None, None));
        assert!(!account_path_allowed(Some(&row(None)), None));
        assert!(!account_path_allowed(Some(&row(Some("InstO"))), None));
        // No row: the proven machine is accepted.
        assert!(account_path_allowed(None, Some("InstR")));
        // The row is that very installation's.
        assert!(account_path_allowed(
            Some(&row(Some("InstR"))),
            Some("InstR")
        ));
        // Another installation's row — even spelled by a machine that now
        // lists the same code — and a row a human made before the account.
        assert!(!account_path_allowed(
            Some(&row(Some("InstO"))),
            Some("InstR")
        ));
        assert!(!account_path_allowed(Some(&row(None)), Some("InstR")));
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
        // Neither the poll nor an explicit stamp moves an existing mark.
        assert!(!stamp_account_pairing_in_doc(
            &mut d,
            "11275e319b21a48c",
            "InstR"
        ));
        assert_eq!(d.pairings[0].account_installation.as_deref(), Some("InstO"));
    }

    #[test]
    fn account_intents_remember_revoke_and_validate() {
        let mut d = doc(vec![]);
        // base58-shaped installation ids land, dedupe, and trim.
        assert!(remember_account_intent_in_doc(
            &mut d,
            " 9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2 "
        ));
        assert!(!remember_account_intent_in_doc(
            &mut d,
            "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2"
        ));
        // A 16-hex SIGNALING id is NOT a valid installation id: the two
        // trust keys must never be confusable.
        assert!(!remember_account_intent_in_doc(&mut d, "abcdef0123456789"));
        assert!(!remember_account_intent_in_doc(&mut d, ""));
        assert!(!remember_account_intent_in_doc(&mut d, &"x".repeat(65)));
        // Bounded like the pairing intents.
        for i in 0..REMEMBERED_CAP {
            remember_account_intent_in_doc(&mut d, &format!("inst{i:05}"));
        }
        assert!(d.account_remembered.len() <= REMEMBERED_CAP);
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
    fn re_mint_refreshes_created_ms() {
        // A controller re-offering daily must not be purged as stale: the
        // 24 h pending purge measures the LAST offer.
        let mut d = doc(vec![]);
        mint_pairing_in_doc(&mut d, "abcdef0123456789", SECRET_A, 100);
        mint_pairing_in_doc(&mut d, "abcdef0123456789", SECRET_B, 200);
        assert_eq!(d.pairings.len(), 1);
        assert_eq!(d.pairings[0].created_ms, 200);
        assert_eq!(d.pairings[0].secret_hex, SECRET_B);
        assert!(d.pairings[0].pending_ack);
        // The refreshed row is not yet purgeable at 100 + MAX_AGE.
        let now = 100 + PENDING_PAIRING_MAX_AGE_MS + 1;
        assert!(!purge_stale_pending_in_doc(&mut d, now));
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
