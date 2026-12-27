//! A direct message to a machine is also a PERSON's talk with the person
//! at that machine (the owner's design of 2026-12-26): the private chat.
//!
//! It travels the same two-party direct channel an agent ask does (the
//! chat node's direct conversations, the invite sealed for its recipient,
//! the frames end to end — [`crate::human_chat`]), under a kind of its
//! own so the two talks never read each other: a person's line is
//! person-to-person, like a room's — it wakes NO assistant, draws no
//! reply, and has no ask-window or rate machinery. A build that does not
//! know the kind drops the line silently ([`unpack`]'s rule, pinned by
//! test), so a machine on an older Deeparzak never sees it as anything.
//!
//! The wall is structural, both ways (`tests/agent_room_isolation.rs`):
//! no agent tool names this module, reads its lines or posts one (the
//! person's arm of the agent's own `chat_send` refuses, as it always has;
//! its `chat_read` filters the person's lines out); and this module names
//! neither the agent layer nor the room — the helpers it shares a rule
//! with the ask path's are kept here as its own.
//!
//! - **Who may send:** a person at this machine, in the private chat pane
//!   (`chat_send`, the person's arm). `key` is that machine's own (its
//!   device code, or its installation id while it shares no screen), and
//!   only a machine of this room: the same identities an ask trusts. Since
//!   0.22.0 (the website client) also a BROWSER of this room — the owner on
//!   the website, by its peer id: the same identity an ask trusts, read
//!   off the account's list by the one rule for both
//!   ([`crate::account_directory::AccountDirectory::talker_of_chat`]).
//! - **A frame proves its machine, not the hand at it:** the seal and the
//!   room's proven identity name the machine a line came from — whether a
//!   person or that machine's agent typed it, nothing here can tell. The
//!   room chat's own trust, stated plainly.
//! - **Delivery is live only:** the line goes once both machines' chats
//!   are up, waiting no longer than [`WAIT`] for the direct conversation
//!   to open; one that could not go out is closed in its conversation by
//!   the honest "was not sent" line ([`not_sent`]) — nothing is queued
//!   for later.
//! - **Arrivals** are kept in the machine's existing conversation, as the
//!   person's (`peer-user`, [`crate::chat::record_line`]) and told to the
//!   window the way every arrival is — the private chat's pane shows the
//!   line on both machines.
//! - **The conversation** is the machine's existing one, under its key:
//!   the private chat's lines live beside the agent's in one file, each
//!   pane showing its own. A browser's is its own, under its peer id in
//!   lower case.

use std::sync::atomic::{AtomicU64, Ordering};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};

use crate::account_directory::Talker;
use crate::commands::AppServices;
use crate::human_chat::Ctrl;

/// The mark of what this module sends — the agent ask's own kind
/// (`crate::agent_dm`) is the pattern: a reader that does not know it
/// drops the line, and a line of the other kind is never read here.
const KIND: &str = "DeepMulti-human-v1";
/// A person's direct line carries this prefix in its id — how the close of
/// one that never went out, and the redelivery of one that arrived, are
/// told apart.
const LINE_PREFIX: &str = "humandm-";
/// One direct line carries at most this much text — the agent line's own
/// bound, kept the same: one channel, one size. (The node's own frame cap
/// is far larger, 4 MiB; this bound is what a line may STORE, and what a
/// hostile frame still costs to parse is the channel's business, bounded
/// there.)
const MAX_TEXT: usize = 8 * 1024;
/// How long a person's line may wait for its direct conversation to open —
/// as long as any direct message may ([`crate::human_chat::DM_PENDING_MAX`],
/// which also ceilings it): the invite is out and the person waits at
/// their pane; a line that could not go out by then is closed honestly,
/// never delivered later.
const WAIT: std::time::Duration = crate::human_chat::DM_PENDING_MAX;

/// One person's direct line, as it travels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Wire {
    /// Names the line: the honest "was not sent" line on this side closes
    /// under it, and a frame the hub delivers again is recognised by it.
    pub(crate) id: String,
    pub(crate) text: String,
}

#[derive(Serialize, Deserialize)]
struct OnTheWire {
    kind: String,
    id: String,
    text: String,
}

/// A person's direct line as one line of JSON.
pub(crate) fn pack(message: &Wire) -> String {
    let on_the_wire = OnTheWire {
        kind: KIND.to_owned(),
        id: message.id.clone(),
        text: message.text.clone(),
    };
    serde_json::to_string(&on_the_wire).expect("a person's direct line serializes")
}

/// What arrived — or None when it is not one of ours: another kind, no
/// id, an id of another shape than this module writes. Nothing but an
/// exact line of ours is ever read here — never an instruction, never an
/// ask; whoever's it is gets it, and nobody's is dropped twice.
pub(crate) fn unpack(body: &str) -> Option<Wire> {
    let w = serde_json::from_str::<OnTheWire>(body).ok()?;
    if w.kind != KIND || !is_line(&w.id) {
        return None;
    }
    Some(Wire {
        id: w.id,
        text: w.text,
    })
}

/// Whether `id` names a line as this module writes them: the ask path's
/// own rule for its call ids, kept here as this module's — the two share
/// a channel, not a name — PLUS this module's prefix, so a line of the
/// other kind can never be mistaken for one of ours by its id alone (a
/// machine of the room cannot plant this module's name on its own ask,
/// or the ask's name on a person's line).
fn is_line(id: &str) -> bool {
    let Some(rest) = id.strip_prefix(LINE_PREFIX) else {
        return false;
    };
    !rest.is_empty()
        && rest.len() <= 64
        && rest
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// The ids of the lines this machine sends, never two alike.
static COUNTER: AtomicU64 = AtomicU64::new(0);

/// A machine's person may send this many lines in ten minutes. A person
/// typing with a friend does not reach it (six a minute, kept up); a
/// machine gone wrong — or a program pretending to be a person — cannot
/// make this one rewrite its conversation files at wire speed. The ask
/// path bounds the same senders for the same reason ([`crate::agent_dm`]
/// keeps twelve asks; a person talks more than an agent works).
const LINES_PER_MACHINE: usize = 60;
const LINE_WINDOW_MS: u64 = 10 * 60_000;

/// The arrival side's memory: the one-at-a-time lock and the per-machine
/// arrival times the rate bound reads (a bounded memory — a machine that
/// stops sending is forgotten, exactly as the ask path forgets).
struct Arrivals {
    one_at_a_time: std::sync::Mutex<()>,
    from_machine:
        std::sync::Mutex<std::collections::HashMap<String, std::collections::VecDeque<u64>>>,
}
static ARRIVALS: std::sync::LazyLock<Arrivals> = std::sync::LazyLock::new(|| Arrivals {
    one_at_a_time: std::sync::Mutex::new(()),
    from_machine: std::sync::Mutex::new(std::collections::HashMap::new()),
});

/// Count one line of the machine `machine` (its key, as `received` knows
/// it), and say whether it may be kept — the ask path's own `within_rate`
/// shape, with a person's larger bound.
fn within_rate(machine: &str, now: u64) -> bool {
    let mut from = ARRIVALS
        .from_machine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    from.retain(|_, times| {
        times
            .back()
            .is_some_and(|at| now.saturating_sub(*at) <= LINE_WINDOW_MS)
    });
    let times = from.entry(machine.to_owned()).or_default();
    while times
        .front()
        .is_some_and(|at| now.saturating_sub(*at) > LINE_WINDOW_MS)
    {
        times.pop_front();
    }
    if times.len() >= LINES_PER_MACHINE {
        return false;
    }
    times.push_back(now);
    true
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn new_line_id() -> String {
    format!(
        "{LINE_PREFIX}{}-{}",
        now_ms(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

/// No more than [`MAX_TEXT`] bytes of text, on a character boundary — the
/// ask path's own rule, kept here as this module's (the wall is
/// structural: this module does not reach into that one for a helper).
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

/// Whether this machine's room chat carries a direct message now: the
/// statuses that mean the node is in the room, read as the ask path reads
/// them (one status vocabulary; the rule is kept here as this module's).
fn chat_is_up(status: &str) -> bool {
    status == "hosting" || status == "connected"
}

/// A key as a message shows it: what addresses a machine is short, and a
/// longer one is nobody's — never a page of text echoed back.
fn shown(key: &str) -> String {
    key.trim().chars().take(80).collect()
}

/// Whether `body` is one of this module's lines — how the node's one
/// arrival path decides who reads a direct message ([`received`]).
pub(crate) fn is_ours(body: &str) -> bool {
    unpack(body).is_some()
}

/// A person's line to the person at the machine `key` addresses (the
/// owner's design of 2026-12-26): the private chat's send, from its pane
/// (`chat_send`, the person's arm). Since 0.22.0 (the website client) also
/// to a BROWSER of this room, by its peer id — the owner at the website.
/// The line is kept in the conversation and told to the window BEFORE it
/// goes out — the far person may answer at once, and this machine's own
/// line is already where theirs lands beside. One that never goes out is
/// closed there by the honest "was not sent" line ([`not_sent`]): nothing
/// is queued for later than [`WAIT`].
pub(crate) fn send_person(app: &AppHandle, key: &str, text: &str) -> Result<(), String> {
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    // Who the line goes to, and under what key it is kept: a machine of
    // this room by its own key — and the chat identity it proves is its —
    // or a browser of it by its peer id, which must still be one of this
    // room's when the line is typed. A key that names neither is nobody's.
    let (key, peer, why) = match (directory.machine_by_key(key), directory.browser_by_key(key)) {
        (Some(machine), _) => {
            let key = machine.key();
            let peer = directory.chat_peer_of(&key);
            (
                key,
                peer,
                "that machine has not joined this room's chat yet — try again in a minute",
            )
        }
        (None, Some(browser)) => {
            let peer = browser.peer.clone();
            let listed = directory.room().and_then(|room| {
                matches!(
                    directory.talker_of_chat(&room, &peer),
                    Some(Talker::Browser(_))
                )
                .then(|| peer.clone())
            });
            (
                browser.key(),
                listed,
                "that browser is not one of this room's list as this computer last read it — it may \
                 have signed out of the website, or the list is out of date; try again in a minute",
            )
        }
        (None, None) => {
            return Err(format!(
                "{} is not a machine or a browser of this room",
                shown(key)
            ));
        }
    };
    if !chat_is_up(&services.human_chat.current().status) {
        return Err("this machine's room chat is not up yet — try again in a minute".to_owned());
    }
    let Some(peer) = peer else {
        return Err(why.to_owned());
    };
    let id = new_line_id();
    let text = clipped(text);
    crate::chat::record_outgoing_told(app, &key, "user", text);
    let body = pack(&Wire {
        id: id.clone(),
        text: text.to_owned(),
    });
    services
        .human_chat
        .send(Ctrl::HumanDm {
            peer,
            body,
            line: (key.clone(), id.clone()),
            wait: WAIT,
        })
        .map_err(|reason| {
            // The chat thread did not take it: closed at once, where it
            // was typed — never left open for an answer that cannot come.
            let reason = format!("the room's chat did not take it: {reason}");
            not_sent(app, &key, &id, &reason);
            reason
        })
}

/// A person's direct line arrived from the chat identity `peer` (the node
/// already made sure it is this pair's conversation, and that the
/// identity is one this machine talks to — the same gate an ask passes).
/// It wakes nothing: kept in the conversation with that machine — or, since
/// 0.22.0 (the website client), with that browser — as the person's and
/// told to the window, so the private chat's pane shows the line on both
/// sides.
pub(crate) fn received(app: AppHandle, peer: String, body: String) {
    // One line at a time: the kept-before check and the record it guards
    // are one act — a frame the hub delivers again races its first
    // delivery on this road, and both must never land. The ask path holds
    // the same lock for the same reason.
    let _one_at_a_time = ARRIVALS
        .one_at_a_time
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(message) = unpack(&body) else {
        eprintln!("[human-dm] a direct message that is not one of ours — ignored");
        return;
    };
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(room) = directory.room() else {
        eprintln!("[human-dm] a direct message with no list of this room — ignored");
        return;
    };
    // One rule for who talks, read off the account's list: a proven machine
    // of this room, or a listed browser of it.
    let Some(talker) = directory.talker_of_chat(&room, &peer) else {
        eprintln!(
            "[human-dm] a direct message from an identity that is neither a proven machine nor a listed browser of this room — ignored"
        );
        return;
    };
    // What the one who talks is known by here — a machine's key (its device
    // code, or its installation id while it shares no screen), or a
    // browser's: its peer id in lower case. The rate bound comes before the
    // history is even read: one sending past it costs nothing here but the
    // count itself.
    let key = talker.key();
    if !within_rate(&key, now_ms()) {
        eprintln!("[human-dm] one sender's person lines came too often — dropped");
        return;
    }
    // A frame the hub delivers again is not the person's line twice: the
    // first is in the conversation, under the line's id.
    if crate::chat::line_carries(&crate::chat::history(&app, &key), &message.id) {
        eprintln!("[human-dm] a person's line that was kept before — ignored");
        return;
    }
    crate::chat::record_line(&app, &key, "user", clipped(&message.text), Some(message.id));
}

/// Why a person's line never went out — said in its conversation, the
/// pane it was typed in (the ask path's words are the agent's; these are
/// the private chat's own).
pub(crate) const NOT_SENT_NO_CONVERSATION: &str = "that machine was not reached while the line \
 waited for it — is that machine online, and in this room's chat?";
/// 0.22.0 (the website client): the same case for a BROWSER, in its own
/// word — a browser is no machine, and has no screen to be online on; what
/// closes is its tab.
pub(crate) const NOT_SENT_NO_CONVERSATION_BROWSER: &str = "that browser was not reached while the \
 line waited for it — is its tab still open on the website?";
/// This machine's chat is not running (the ask path's own case, in the
/// private chat's words): it starts by itself, so the thing to do is to
/// try the line again.
pub(crate) const NOT_SENT_NO_CHAT: &str = "this machine's chat is not running — it starts by \
 itself with the sign-in and after a failed start; try the line again in a moment";
/// This machine's room chat was restarted while the conversation was opening.
pub(crate) const NOT_SENT_CHAT_RESTARTED: &str = "this machine's room chat restarted before the \
 conversation opened — send the line again";
/// This machine left the room's chat while the conversation was opening.
pub(crate) const NOT_SENT_LEFT: &str = "this machine left the room's chat before the line could \
 go out — send it again";

/// A person's line never went out, for `reason` (one of the
/// `NOT_SENT_*` lines): it is closed in the conversation of the machine
/// it was for, under the line's id — nobody waits for ever for what did
/// not go out, and the pane it was typed in says so.
pub(crate) fn not_sent(app: &AppHandle, key: &str, call: &str, reason: &str) {
    crate::chat::record_unsent_person(app, key, unsent_reason(key, reason), call);
}

/// [`not_sent`]'s one choice, as a function: the sentence is the sender's
/// own, except that the one naming a machine says "browser" when the line
/// was for one (0.22.0) — a browser's conversation is kept under its peer
/// id ([`crate::chat::is_browser_stem`]), and "is that machine online"
/// would send the person looking for a machine that is not there.
fn unsent_reason<'a>(key: &str, reason: &'a str) -> &'a str {
    match reason {
        NOT_SENT_NO_CONVERSATION if crate::chat::is_browser_stem(key) => {
            NOT_SENT_NO_CONVERSATION_BROWSER
        }
        _ => reason,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A person's line travels as it was packed — one kind, one shape —
    /// and nothing else is one of ours.
    #[test]
    fn a_persons_line_travels_as_it_was_packed() {
        let packed = pack(&Wire {
            id: "humandm-1-0".to_owned(),
            text: "hi mom".to_owned(),
        });
        assert!(
            packed.starts_with("{\"kind\":\"DeepMulti-human-v1\""),
            "{packed}"
        );
        assert_eq!(
            unpack(&packed),
            Some(Wire {
                id: "humandm-1-0".to_owned(),
                text: "hi mom".to_owned()
            })
        );
        assert!(is_ours(&packed));
        // 0.22.0 (the website client): the exact bytes — the website client
        // packs and reads this very line, and its own test pins the same
        // string. Rust is the source of truth.
        assert_eq!(
            packed,
            r#"{"kind":"DeepMulti-human-v1","id":"humandm-1-0","text":"hi mom"}"#
        );
        assert_eq!(
            unpack(r#"{"kind":"DeepMulti-human-v1","id":"humandm-9","text":"x"}"#),
            Some(Wire {
                id: "humandm-9".to_owned(),
                text: "x".to_owned()
            }),
            "and what it sends, this build reads as it packed it"
        );
        // Text the JSON must escape — a quote, a newline, a character
        // outside ASCII — is written as serde writes it and reads back whole.
        let tricky = pack(&Wire {
            id: "humandm-1760000000000-1".to_owned(),
            text: "say \"hi\"\n— ça va?".to_owned(),
        });
        assert_eq!(
            tricky,
            r#"{"kind":"DeepMulti-human-v1","id":"humandm-1760000000000-1","text":"say \"hi\"\n— ça va?"}"#
        );
        // Not ours: not JSON, the agent's kind, no id, an id of another
        // shape. Every one of them is nobody's here — left to whoever's
        // it is, dropped if it is nobody's.
        for body in [
            "",
            "hi mom",
            "{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"ask\",\"call\":\"agentdm-9\",\"text\":\"x\",\"ts_ms\":1}",
            "{\"kind\":\"DeepHumans-v1\",\"id\":\"humandm-9\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"has space\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"text\":\"no id\"}",
            // 0.22.0 (the website client): the website's own list of what is
            // nobody's, to the line.
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"agentdm-1-0\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"humandm-\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"humandm/1\",\"text\":\"x\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"humandm-1-0\"}",
            "{\"kind\":\"DeepMulti-human-v1\",\"id\":\"humandm-1-0\",\"text\":7}",
        ] {
            assert_eq!(unpack(body), None, "{body}");
            assert!(!is_ours(body), "{body}");
        }
    }

    /// The property the private chat depends on for its quiet rollout: a
    /// build BEFORE this one — whose reader knows the agent's kind alone —
    /// silently drops a person's line, never reading it as an instruction
    /// or showing it as the agent's. And this build drops the agent's
    /// lines just the same: the two talks never read each other.
    #[test]
    fn a_build_that_does_not_know_the_kind_drops_the_line_silently() {
        let ours = pack(&Wire {
            id: "humandm-1760000000000-1".to_owned(),
            text: "are you there".to_owned(),
        });
        assert!(
            crate::agent_dm::unpack(&ours).is_none(),
            "the ask path's reader takes it for nobody's"
        );
        let theirs = crate::agent_dm::pack(&crate::agent_dm::Wire {
            role: crate::agent_dm::Role::Reply,
            call: "agentdm-1-0".to_owned(),
            text: "done".to_owned(),
            ts_ms: 1,
            by: crate::agent::By::Person,
            good_ms: None,
            for_call: None,
        });
        assert_eq!(unpack(&theirs), None, "the agent's line is not ours");
        assert!(!is_ours(&theirs));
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

    /// A line's id names it end to end: this module's shape, and the
    /// conversation's own rule for one already kept (the redelivery of a
    /// frame the hub may send again).
    #[test]
    fn a_line_is_named_by_its_id_and_kept_once() {
        assert!(is_line("humandm-1760000000000-0"));
        // The other kind's name, and no name at all, are not one of ours —
        // the prefix is part of the name, so a line of the ask path can
        // never be mistaken for a person's by its id alone.
        for id in ["agentdm-1-0", "x", "", "has space", "humandm/1", "humandm-"] {
            assert!(!is_line(id), "{id}");
        }
        let kept = crate::chat::arrival_line(
            "user",
            "hi",
            Some("humandm-1-0".to_owned()),
            1_760_000_000_000,
        );
        assert_eq!(kept.sender, "peer-user", "the far person's, on this side");
        assert!(crate::chat::line_carries(
            std::slice::from_ref(&kept),
            "humandm-1-0"
        ));
        assert!(!crate::chat::line_carries(
            std::slice::from_ref(&kept),
            "humandm-2-0"
        ));
    }

    /// A machine gone wrong cannot flood the private chat: past
    /// [`LINES_PER_MACHINE`] lines in the window its lines are dropped
    /// before anything is read or written, another machine is not bound
    /// by it, and the window passing clears it.
    #[test]
    fn a_machine_may_not_flood_the_private_chat() {
        let machine = "floods-the-room";
        let now = 1_760_000_000_000u64;
        for _ in 0..LINES_PER_MACHINE {
            assert!(within_rate(machine, now));
        }
        assert!(!within_rate(machine, now), "the bound is reached");
        assert!(
            within_rate("talks-like-a-person", now),
            "another machine's person is not bound by it"
        );
        assert!(
            within_rate(machine, now + LINE_WINDOW_MS + 1),
            "the window passing clears it"
        );
    }

    /// The honest close of a person's line that never went out: the one
    /// shape of it ([`crate::chat`]'s own test holds the body), in the
    /// private chat's word — and the ask's close stays the agent's box's.
    #[test]
    fn a_persons_line_closes_in_the_private_chats_word_not_the_agents() {
        let closed = crate::chat::person_unsent_line(
            "humandm-1760000000000-1",
            crate::human_dm::NOT_SENT_NO_CONVERSATION,
            2,
        );
        assert_eq!(closed.sender, crate::chat::HUMAN_NOT_SENT);
        assert_eq!(
            closed.fleet_call_id.as_deref(),
            Some("humandm-1760000000000-1")
        );
        assert!(closed.body.starts_with(crate::chat::NOT_SENT_PREFIX));
        assert_ne!(closed.sender, crate::chat::ASK_NOT_SENT);
        // …and the sentences are the private chat's own words, each naming
        // the line, never the agent.
        for reason in [
            NOT_SENT_NO_CONVERSATION,
            NOT_SENT_NO_CONVERSATION_BROWSER,
            NOT_SENT_NO_CHAT,
            NOT_SENT_CHAT_RESTARTED,
            NOT_SENT_LEFT,
        ] {
            assert!(!reason.contains("agent"), "{reason}");
            assert!(
                crate::chat::imitates_a_refusal(&crate::chat::not_sent_body(reason)),
                "the close reads as the one not-sent shape: {reason}"
            );
        }
    }

    /// 0.22.0 (the website client): a line that was for a BROWSER closes in
    /// the browser's own word where the machine's would ask after a machine
    /// — and only in that one case; every other close is said as it was
    /// given, for whoever the line was for.
    #[test]
    fn a_line_for_a_browser_closes_without_asking_after_a_machine() {
        let browser = "12d3koowa4xop1jat3mhxwymkcepysv4ipvopmxwcz5ihydbfesb";
        let machine = "11275e319b21a48c";
        assert!(
            crate::chat::is_browser_stem(browser) && !crate::chat::is_browser_stem(machine),
            "the test's two keys are one of each kind"
        );
        assert_eq!(
            unsent_reason(browser, NOT_SENT_NO_CONVERSATION),
            NOT_SENT_NO_CONVERSATION_BROWSER
        );
        assert_eq!(
            unsent_reason(machine, NOT_SENT_NO_CONVERSATION),
            NOT_SENT_NO_CONVERSATION
        );
        assert!(NOT_SENT_NO_CONVERSATION_BROWSER.contains("browser"));
        assert!(!NOT_SENT_NO_CONVERSATION_BROWSER.contains("machine"));
        for reason in [NOT_SENT_NO_CHAT, NOT_SENT_CHAT_RESTARTED, NOT_SENT_LEFT] {
            assert_eq!(unsent_reason(browser, reason), reason, "said as given");
        }
    }
}
