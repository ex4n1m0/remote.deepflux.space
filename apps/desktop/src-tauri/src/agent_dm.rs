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
//! - **Since 0.22.0 (the website client): also a BROWSER of this room** —
//!   the owner on the website, a chat identity the account's list names with
//!   a proof it holds its own key. One rule for both
//!   ([`crate::account_directory::AccountDirectory::talker_of_chat`]): the
//!   proven identity of one machine or of one listed browser of this room,
//!   and nobody else's. A browser's ask is read as a PERSON's, whatever it
//!   says — a browser has no assistant — and runs as an ask from this room,
//!   with the same restricted powers; its answer goes back the same way,
//!   and only while it is still listed. This machine never asks a browser
//!   and never stops one: every way OUT goes through the machines' own
//!   lookup, so a browser's key names nobody there.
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
//! - **A stop** (0.21.0, the owner: "the 3x ESC key didn't work to make the
//!   agent stop"): a direct message of its own role that NAMES the ask it is
//!   for ([`Wire::for_call`]). It brakes, at the machine that receives it,
//!   the turn that ask started there — and nothing else: not the sender's
//!   next turn, nor a turn another machine asked for, never a person's own.
//!   An ask it names that has not come up for its turn does not run when it
//!   does. It never wakes an assistant, draws no reply and is kept in no
//!   conversation; it is good for as long as an ask is, by the receiver's
//!   own clock ([`stop_fresh`]) — it may travel by the mailbox; at most ten
//!   a minute are heeded from one machine. One that names no ask, is stale,
//!   or is over the rate is dropped with no trace.
//! - **Progress** (0.23.0; the owner, 2027-01-02: "when i make a question
//!   directly into the remote pc we don't get any progress indication …
//!   even if it's just updated every 5 seconds will be better than
//!   nothing"): the machine that was asked tells the one that asked what
//!   happens in the turn as it happens — that it began, the model's
//!   thinking and words, each tool call's start and result
//!   ([`crate::agent::ProgressEvent`]) — in direct messages of the role
//!   `progress`, each naming the ask ([`Wire::call`]), at most one every
//!   five seconds while the turn runs and the rest once more before the
//!   answer ([`crate::agent`]'s turn keeps them; [`send_progress`] sends
//!   them). Such a message wakes nothing and is kept in no conversation: the
//!   window holds it in memory under the ask it belongs to, as the local
//!   pane holds its own cards. It is shown only for an ask THIS machine
//!   made to the chat identity that sends it, while that ask is still open
//!   ([`progress_arrived`]) — its answer closes it — and at most
//!   [`PROGRESS_PER_MINUTE`] a minute from one machine. A build from before
//!   drops the role as nothing.
//! - **No switch** (0.21.0): every computer of an account takes the others'
//!   asks — the per-machine switch and the room's are both gone. The
//!   machine-wide emergency stop of the assistant applies, and a machine may
//!   ask at most [`ASKS_PER_PEER`] times in ten minutes; a busier one is
//!   answered `not-taken`.
//! - **The conversation** is the machine's existing one, under its key.

use std::collections::{HashMap, VecDeque};
use std::string::String;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager};

use crate::account_directory::Talker;
use crate::agent::tools::TurnOrigin;
use crate::agent::{By, ProgressEvent, StopLanding, Went};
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
    /// When it went out from here (Unix ms): an ask is outstanding — a task
    /// of this machine still running there — until its answer comes, and no
    /// longer than [`OUTSTANDING_MS`] (0.21.0).
    sent_at: u64,
}

/// An ask this machine made that may still be running on the machine it was
/// made to: its call id, and under which key to stop it (0.21.0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Outstanding {
    pub(crate) call: String,
    pub(crate) key: String,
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
/// 0.21.0 (the owner's bound, 2026-12-26): a machine may send at most this
/// many stops a minute. Beyond it they are ignored — a stop brakes nothing
/// by flood. The bound is the machine's (its installation id), whatever key
/// or chat identity it goes by.
const STOPS_PER_MINUTE: usize = 10;
const STOP_WINDOW_MS: u64 = 60_000;
/// What a stop's frame says of how long it is for: a minute, for a stop is
/// for a turn that runs now. Said as every stop is, and read by no one —
/// the receiver goes by its own clock and its own rule ([`stop_fresh`]).
/// Before 0.21.0's review a frame's figure was what decided, and one that
/// claimed sixteen minutes was honoured for them.
const STOP_GOOD_MS: u64 = 60_000;
/// How long an ask stays outstanding — a task of this machine still running
/// elsewhere — when no answer came to close it.
const OUTSTANDING_MS: u64 = 10 * 60_000;
/// The app version from which a machine's agent can be stopped from here: a
/// stop names its ask ([`Wire::for_call`]), and a build from before carries
/// no such field and knows no such role.
const STOP_SINCE: (u64, u64, u64) = (0, 21, 0);
/// How long a stop may wait for its conversation to open before it is
/// dropped (nothing is closed: a stop is no ask). Short, for the same
/// reason as [`STOP_GOOD_MS`].
const STOP_WAIT: Duration = Duration::from_secs(30);
/// What a chat identity signs to show which machine it belongs to (tracker
/// migration 0015): this, then the installation id.
const OWNERSHIP: &[u8] = b"DeepMulti-chat-own-v1|";

const ASK: &str = "ask";
const REPLY: &str = "reply";
const NOT_TAKEN: &str = "not-taken";
/// 0.21.0: a stop of the turn the sender asked for. A build from before it
/// knows three roles and no more, and drops this one as nothing.
const STOP: &str = "stop";
/// 0.23.0: what happened so far in the turn an ask started here, for the
/// machine that asked. A build from before knows four roles and no more,
/// and drops this one as nothing.
const PROGRESS: &str = "progress";
/// 0.23.0: a machine may send at most this many progress messages a minute;
/// beyond it they are dropped — nothing is shown by flood. The sender's
/// pace is one send every five seconds, and a send is as many messages as
/// its events need — two or three for a tool-heavy turn — and a few more
/// back to back as its turn ends; the rest of this is room (a second review:
/// at thirty a brisk turn's own batches were dropped, the last one among
/// them).
const PROGRESS_PER_MINUTE: usize = 60;
const PROGRESS_WINDOW_MS: u64 = 60_000;
/// …and at most this many events in one message (the sender's five seconds
/// are a handful).
const PROGRESS_EVENTS_MAX: usize = 64;
/// How long a progress message waits for its conversation to open, and no
/// longer: it says what happens NOW, and the answer is coming the same way.
const PROGRESS_WAIT: Duration = Duration::from_secs(10);
/// The text of one progress message is packed to this many bytes — under
/// [`MAX_TEXT`], with room for the frame's own sealing.
const PROGRESS_BYTES: usize = MAX_TEXT - 512;
/// The window event that carries a batch to the pane: the machine's key
/// (lower-cased, as `engine://chat` names a peer), the ask's call id, and
/// the events.
const PROGRESS_EVENT: &str = "engine://agent-progress";
/// 0.23.0: the first build that reads the progress role AND empties the
/// site's mailbox every five seconds while it waits for an answer
/// ([`asks_outstanding`]). By mail, progress goes only to a machine on this
/// build or later ([`build_takes_progress`]): one from before drops the
/// role as nothing, and would have nothing of it but its other mail pushed
/// out of a mailbox it empties once a minute.
const PROGRESS_SINCE: (u64, u64, u64) = (0, 23, 0);
/// 0.23.0: how far apart two progress messages that travel BY MAIL are, at
/// the least ([`mail_slot_at`]). Each takes two items of the asker's mailbox
/// — the invite, then the frame — and that mailbox keeps but its newest
/// thirty-two, which only the asker empties. Over an open connection
/// nothing is in the way, and the pace is the owner's five seconds; by
/// mail, a slower one: an asker that went dark after asking (a lid shut)
/// then finds no flood behind it.
const PROGRESS_MAIL_EVERY_MS: u64 = 15_000;
/// …except for the turn's LAST batch, the one right before the answer: by
/// mail too its first [`PROGRESS_MAIL_LAST`] messages go whatever the slot
/// (each counted) — as an answer does. It is the batch the trail's open rows
/// wait for; without it they would read "no result" to the end.
const PROGRESS_MAIL_LAST: usize = 2;
/// 0.23.0: by mail, progress travels only while the ask is YOUNGER than
/// this — the turn's last batch besides. At the pace by mail that is eight
/// messages at the most, four of them in a minute; and an asker that went
/// dark right after asking (a lid shut) is said off by the account's list
/// only within its 150-second window and a read of it, so without this a
/// dark asker's mailbox had the whole of its thirty-two items of one ask.
const PROGRESS_MAIL_SPAN_MS: u64 = 120_000;
/// 0.23.0: how long after an ask's answer was kept here the last of its
/// progress is still taken ([`answered_lately`]). The two travel the same
/// road microseconds apart, and each arrives on a task of its own: which is
/// handled first here is not ordered. A few seconds — enough for a busy
/// pool of tasks — and no more; it is asked of (call, asker) alone, and a
/// frame the transports deliver again is dropped before either handler.
const ANSWERED_GRACE_MS: u64 = 5_000;
const ANSWERED_KEPT: usize = 32;
/// 0.23.0: for how long an ask that just arrived vouches for the machine
/// that made it ([`ask_is_new`]) — BY MAIL, where the account's list is
/// asked: a computer that came online and asked at once is not in a list
/// read a minute ago. Twenty seconds, and by mail at most one message goes
/// in them ([`PROGRESS_MAIL_EVERY`]): too few to fill any mailbox, should
/// the asker have gone dark at once.
const ASK_NEW_MS: u64 = 20_000;

/// What a direct message is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Role {
    Ask,
    Reply,
    NotTaken,
    /// 0.21.0: the sender stops the turn its ask started here.
    Stop,
    /// 0.23.0: what happened so far in the turn the sender's ask started
    /// here — shown to the one who asked, and nothing more.
    Progress,
}

impl Role {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ask => ASK,
            Self::Reply => REPLY,
            Self::NotTaken => NOT_TAKEN,
            Self::Stop => STOP,
            Self::Progress => PROGRESS,
        }
    }

    /// A role is read by its exact word; any other is no role of ours — the
    /// whole message is dropped, never read as an instruction.
    fn from(word: &str) -> Option<Self> {
        match word {
            ASK => Some(Self::Ask),
            REPLY => Some(Self::Reply),
            NOT_TAKEN => Some(Self::NotTaken),
            STOP => Some(Self::Stop),
            PROGRESS => Some(Self::Progress),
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
    /// The call id of the ask a stop is FOR (0.21.0): the turn that ask
    /// started on the machine the stop goes to, and no other. A stop carries
    /// it always; nothing else does.
    pub(crate) for_call: Option<String>,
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
    /// Absent on everything but a stop, and then written; nothing else's
    /// shape changes with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    for_call: Option<String>,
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
        for_call: message.for_call.clone(),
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
/// shown, a `stop` brakes the turn its sender asked for, and anything else
/// (not JSON, another kind, another role, no call id) is dropped, never
/// read as an instruction.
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
        for_call: w.for_call,
    })
}

/// Whether a stop sent at `ts_ms` is one for now (0.21.0): the RECEIVER's
/// rule, from the stop's own stamp — exactly as long as an ask is
/// ([`fresh`], for the longest an ask may be good for), whatever `good_ms`
/// the frame carries, which is not read. As long as an ask's, because a stop
/// names its ask ([`Wire::for_call`]) and is handled once: a late one brakes
/// nothing else, and between two computers on different networks it travels
/// by the server's mailbox — which a machine empties every five seconds
/// while a browser of the account is around, and once a minute otherwise
/// (0.22.0) — with its answer coming back the same way. (Good for a
/// minute, with no tolerance for clocks that differ, a real share of stops
/// was dropped as old on the way.)
pub(crate) fn stop_fresh(ts_ms: u64, now_ms: u64) -> bool {
    fresh(ts_ms, Some(ASK_MAX_AGE_MS), now_ms)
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

/// `events` as the text of one progress message (0.23.0): a JSON array of
/// as many of them, in order, as fit [`PROGRESS_BYTES`] — measured as the
/// text travels, escaped once more as one text of a direct message — and
/// never more than a receiver takes of one message
/// ([`PROGRESS_EVENTS_MAX`]). The first always goes, whatever its size
/// ([`crate::agent`] bounds each one). The count it returns is what the
/// caller takes as sent; the rest go in the next.
pub(crate) fn pack_progress(events: &[ProgressEvent]) -> (String, usize) {
    let mut text = String::from("[");
    let mut took = 0;
    for event in events {
        let one = serde_json::to_string(event).expect("a progress event serializes");
        let with_one = format!("{text}{}{one}", if took > 0 { "," } else { "" });
        // What the text costs as it travels: a direct message's own JSON
        // escapes it again, and every backslash and quote of it doubles.
        let on_the_wire = serde_json::to_string(&with_one)
            .expect("a String serializes")
            .len();
        if took > 0 && (took >= PROGRESS_EVENTS_MAX || on_the_wire + 1 > PROGRESS_BYTES) {
            break;
        }
        text = with_one;
        took += 1;
    }
    text.push(']');
    (text, took)
}

/// The most text one event may carry — far over what a sender of this
/// build writes (`crate::agent` bounds its events in bytes, smaller). An
/// event past it is not from a machine of this app: the whole message reads
/// as not ours, so nothing a machine gone wrong mails is kept or shown.
const PROGRESS_TEXT_MAX: usize = 4_000;
const PROGRESS_NAME_MAX: usize = 200;

/// A progress message's text as it was packed ([`pack_progress`]) — or None
/// when it is not a batch of ours: not JSON, not an array, empty, an event
/// of a kind this build does not know, or one with more text than any
/// sender of this build writes. Nothing of such a one is shown.
pub(crate) fn unpack_progress(text: &str) -> Option<Vec<ProgressEvent>> {
    let events: Vec<ProgressEvent> = serde_json::from_str(text).ok()?;
    (!events.is_empty() && events.iter().all(within_bounds)).then_some(events)
}

/// Whether an event carries no more than a sender of this build writes.
fn within_bounds(event: &ProgressEvent) -> bool {
    let text = |kept: &str| kept.chars().count() <= PROGRESS_TEXT_MAX;
    let name = |kept: &str| kept.chars().count() <= PROGRESS_NAME_MAX;
    match event {
        ProgressEvent::Started => true,
        ProgressEvent::Thinking { text: kept } | ProgressEvent::Words { text: kept } => text(kept),
        ProgressEvent::ToolStart {
            name: tool, args, ..
        } => name(tool) && text(args),
        ProgressEvent::ToolDone {
            name: tool,
            summary,
            ..
        } => name(tool) && text(summary),
    }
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
    /// 0.21.0: when each machine last sent a stop (its installation id →
    /// times), for the stop's own rate — apart from the asks', so that a
    /// flood of stops takes no ask's allowance and no ask takes it.
    stopped: std::sync::Mutex<HashMap<String, VecDeque<u64>>>,
    /// 0.23.0: when each machine last sent a progress message (its
    /// installation id → times) — a list of its own, so a stream of progress
    /// takes no stop's allowance and no ask's.
    progress: std::sync::Mutex<HashMap<String, VecDeque<u64>>>,
    /// 0.23.0: when each ask this machine took last had a progress message
    /// go BY MAIL (its call id → the moments) — one every
    /// [`PROGRESS_MAIL_EVERY_MS`] at the most ([`mail_slot_at`]).
    mailed: std::sync::Mutex<HashMap<String, VecDeque<u64>>>,
    /// 0.22.0: the asks this machine took or refused from a LISTED BROWSER
    /// — (call id, its chat identity), oldest first, bounded like the
    /// others. An ask a browser made is answered only while the browser is
    /// still one of this room's ([`send_reply`]).
    browser_asks: AskList,
    /// 0.23.0: the asks answered here in the last moments — (call id, the
    /// chat identity that asked, when) — so that progress which was on its
    /// way when the answer came is still shown ([`answered_lately`]).
    answered: std::sync::Mutex<VecDeque<(String, String, u64)>>,
    /// 0.23.0: when each ask this machine took arrived — (call id, the
    /// moment) — so that for an ask's first minute its asker is known to be
    /// there, whatever the account's list says of it ([`ask_is_new`]).
    arrived: std::sync::Mutex<VecDeque<(String, u64)>>,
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
    stopped: std::sync::Mutex::new(HashMap::new()),
    progress: std::sync::Mutex::new(HashMap::new()),
    mailed: std::sync::Mutex::new(HashMap::new()),
    browser_asks: std::sync::Mutex::new(VecDeque::new()),
    answered: std::sync::Mutex::new(VecDeque::new()),
    arrived: std::sync::Mutex::new(VecDeque::new()),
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

/// Whether the task a stop NAMES is an id as this module writes them
/// (`for_call`): a direct message's call id, and no longer than one — the
/// field is a stranger's to fill, and a frame-sized string is kept in the
/// stop's memory until it is forgotten (a second security review).
fn is_a_stop_s_call(call: &str) -> bool {
    is_dm_call(call) && is_call(call)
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

/// An ask this machine made — to `peer`, under `key` — so its answer is kept,
/// and so that it can be stopped while it is outstanding.
fn remember_made(call: &str, peer: &str, key: &str) {
    let mut list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    list.push_back(Made {
        call: call.to_owned(),
        peer: peer.to_owned(),
        key: key.to_owned(),
        sent_at: now_ms(),
    });
    while list.len() > REMEMBERED {
        list.pop_front();
    }
}

/// The asks this machine made to the machine `key` addresses (or, since a
/// machine may be known by another key since, to the chat identity `peer`)
/// that may still be running there: unanswered, and sent no longer ago than
/// [`OUTSTANDING_MS`] (0.21.0). An ask that no answer ever closed is one for
/// ten minutes, and then is nobody's task; the list itself is left as it is
/// — an answer to a late ask is still kept for its line.
fn outstanding(key: &str, peer: Option<&str>, now: u64) -> Vec<Outstanding> {
    let list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    list.iter()
        .filter(|made| now.saturating_sub(made.sent_at) <= OUTSTANDING_MS)
        .filter(|made| made.key == key || Some(made.peer.as_str()) == peer)
        .map(|made| Outstanding {
            call: made.call.clone(),
            key: made.key.clone(),
        })
        .collect()
}

/// 0.23.0: does this machine wait, at this moment, for the answer to an ask
/// it made TO A MACHINE IT IS NOT CONNECTED TO — is one still outstanding
/// ([`outstanding`]) whose asker `connected` does not name? The chat node
/// drains the site's mailbox fast while so (`crate::human_chat` hands this
/// answer to the node): the machine that was asked mails its progress when
/// the two have no open connection, each message two items of a mailbox
/// that keeps but its newest thirty-two — drained slowly, a long task's
/// progress would push older mail out, an answer among it. Over an open
/// connection nothing is mailed and the drain keeps its slow pace.
/// `connected` is asked outside the list's own lock: it reads the chat's.
pub(crate) fn asks_outstanding(connected: impl Fn(&str) -> bool) -> bool {
    let waiting: Vec<String> = {
        let made = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
        let now = now_ms();
        made.iter()
            .filter(|made| now.saturating_sub(made.sent_at) <= OUTSTANDING_MS)
            .map(|made| made.peer.clone())
            .collect()
    };
    waiting.iter().any(|peer| !connected(peer))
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

/// The key the ask `call` was made under, to `peer` — WITHOUT forgetting
/// the ask: its answer still takes that memory ([`take_made`]). 0.23.0, for
/// the progress that comes before the answer. None for no such ask, or one
/// made to another identity.
fn made_for(call: &str, peer: &str) -> Option<String> {
    let list = STATE.made.lock().unwrap_or_else(|p| p.into_inner());
    list.iter()
        .find(|made| made.call == call && made.peer == peer)
        .map(|made| made.key.clone())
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
    within_window(&mut asked, machine, now, ASKS_PER_PEER, ASK_WINDOW_MS)
}

/// 0.21.0: count one stop of the machine `machine` (its installation id),
/// and say whether it is heeded — the same rule as [`within_rate`], with
/// the stop's own list and its own bound.
fn stop_within_rate(machine: &str, now: u64) -> bool {
    let mut stopped = STATE.stopped.lock().unwrap_or_else(|p| p.into_inner());
    within_window(&mut stopped, machine, now, STOPS_PER_MINUTE, STOP_WINDOW_MS)
}

/// 0.23.0: count one progress message of the machine `machine` (its
/// installation id, or a browser's key), and say whether it is shown — the
/// same rule again, over a list of its own.
fn progress_within_rate(machine: &str, now: u64) -> bool {
    let mut sent = STATE.progress.lock().unwrap_or_else(|p| p.into_inner());
    within_window(
        &mut sent,
        machine,
        now,
        PROGRESS_PER_MINUTE,
        PROGRESS_WINDOW_MS,
    )
}

/// [`within_rate`]'s rule, over a list of its own: `limit` a `window_ms` at
/// the most, counted as they come — the one too many is refused all the
/// same as the ones before it. A machine that stopped is forgotten.
fn within_window(
    times: &mut HashMap<String, VecDeque<u64>>,
    machine: &str,
    now: u64,
    limit: usize,
    window_ms: u64,
) -> bool {
    times.retain(|_, seen| {
        seen.back()
            .is_some_and(|at| now.saturating_sub(*at) <= window_ms)
    });
    let seen = times.entry(machine.to_owned()).or_default();
    while seen
        .front()
        .is_some_and(|at| now.saturating_sub(*at) > window_ms)
    {
        seen.pop_front();
    }
    if seen.len() >= limit {
        return false;
    }
    seen.push_back(now);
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
    // 0.23.0: when it arrived — for its first moments the ask vouches for
    // its asker ([`ask_is_new`]).
    {
        let mut arrived = STATE.arrived.lock().unwrap_or_else(|p| p.into_inner());
        arrived.push_back((call.to_owned(), now));
        while arrived.len() > REMEMBERED {
            arrived.pop_front();
        }
    }
    Admission::Take
}

/// 0.23.0: did the ask `call` arrive within the last `ms`? When it did is
/// this machine's own clock ([`admit`]).
fn ask_arrived_within(call: &str, ms: u64) -> bool {
    let arrived = STATE.arrived.lock().unwrap_or_else(|p| p.into_inner());
    let now = now_ms();
    arrived
        .iter()
        .any(|(held, at)| held == call && now.saturating_sub(*at) <= ms)
}

/// 0.23.0: did the ask `call` arrive within the last [`ASK_NEW_MS`]? For
/// that long the machine that made it is known to have been there: it just
/// spoke. The account's list, read up to a minute ago, may say otherwise of
/// a computer that came online and asked at once, and BY MAIL the progress
/// of its ask is not held back on the list's word alone for those moments
/// ([`progress_road`]) — one message at the most goes out under the ask's
/// own word ([`PROGRESS_MAIL_EVERY_MS`]): nothing is pushed out of any
/// mailbox, should the asker have gone dark at once.
fn ask_is_new(call: &str) -> bool {
    ask_arrived_within(call, ASK_NEW_MS)
}

/// 0.23.0: is the ask `call` younger than [`PROGRESS_MAIL_SPAN_MS`]? By
/// mail, progress travels only while it is ([`progress_road`]) — the turn's
/// last batch besides.
fn ask_young(call: &str) -> bool {
    ask_arrived_within(call, PROGRESS_MAIL_SPAN_MS)
}

/// 0.23.0: the ask `call` was answered here to `peer` — remembered for a
/// moment ([`ANSWERED_GRACE_MS`]), for the last of its progress.
fn note_answered(call: &str, peer: &str) {
    let mut answered = STATE.answered.lock().unwrap_or_else(|p| p.into_inner());
    answered.push_back((call.to_owned(), peer.to_owned(), now_ms()));
    while answered.len() > ANSWERED_KEPT {
        answered.pop_front();
    }
}

/// 0.23.0: was the ask `call` answered to `peer` within the last moment —
/// so that progress to it is still taken, and shown under the ask it
/// belongs to? ([`note_answered`].)
fn answered_lately(call: &str, peer: &str) -> bool {
    let answered = STATE.answered.lock().unwrap_or_else(|p| p.into_inner());
    let now = now_ms();
    answered.iter().any(|(held, who, at)| {
        held == call && who == peer && now.saturating_sub(*at) <= ANSWERED_GRACE_MS
    })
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
/// machine in a direct message — is it the proven chat identity of ONE
/// machine of this room, code or no code; or (0.22.0) of one listed browser
/// of it. One rule for every envelope of a direct conversation, whoever
/// sits behind it.
pub(crate) fn allowed(app: &AppHandle, room_id: &str, peer: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .talker_of_chat(room_id, peer)
        .is_some()
}

/// 0.22.0: does the one who asked still stand to be answered — is `key`
/// still a machine of this room, or a listed browser of it, each proving
/// its chat identity ([`crate::agent`]'s `still_stands` asks it when the
/// ask's turn comes, minutes after the ask arrived)? `key` is the asker's,
/// as this module knows an asker by: a machine's own, or a browser's peer
/// id in lower case. False for one the account's list no longer names —
/// nothing runs for it then — and for a key that names nobody.
pub(crate) fn asker_stands(app: &AppHandle, key: &str) -> bool {
    app.state::<AppServices>()
        .account_directory
        .talker_of_key(key)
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
/// is now. Every one of them may be asked (0.21.0: the per-machine switch
/// is gone — all machines of an account are one owner's, the owner's ruling
/// of 2026-12-22).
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
    machines
        .into_iter()
        .map(|machine| {
            let peer = machine.chat_peer_id.clone().filter(|peer| {
                room.as_deref()
                    .is_some_and(|room| directory.machine_of_chat(room, peer).is_some())
            });
            let in_chat = presence_in_chat(peer.as_deref(), &members);
            Address {
                key: machine.key(),
                code: machine.signaling_device_id.clone(),
                id: machine.installation_id,
                label: machine.label,
                last_seen_at_ms: machine.last_seen_at_ms,
                peer,
                in_chat,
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
        for_call: None,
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
    // 0.21.0: every machine of the room may be asked — the per-machine
    // switch that stood here is gone (all machines of an account are one
    // owner's, the owner's ruling of 2026-12-22). A key that is no machine
    // of this room is left to `prepare_ask` to say.
    let prepared = prepare_ask(app, key, text, By::Assistant, good)?;
    let call = prepared.call().to_owned();
    let key = prepared.key.clone();
    crate::chat::record_outgoing_ask(app, &key, prepared.text(), &call);
    if let Err(reason) = send_ask(app, prepared) {
        not_sent(app, &key, &call, &reason);
        return Err(reason);
    }
    // 0.21.0: the ask is this turn's — a stop taken here while the turn runs
    // is sent on for it, at once (`crate::agent`'s stop watcher).
    app.state::<AppServices>().assistant.ask_sent(&key, &call);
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

/// 0.21.0 (the owner: "the 3x ESC key didn't work to make the agent stop"):
/// a stop as it travels — the shape of every direct message, under a role of
/// its own, and naming the ask it is for (`for_call`). Its own call id is
/// its own: a stop answers no ask and draws no reply, so nothing is ever
/// matched to it. It carries no text.
fn stop_wire(by: By, now: u64, for_call: &str) -> Wire {
    Wire {
        role: Role::Stop,
        call: new_call(),
        text: String::new(),
        ts_ms: now,
        by,
        // Said as every stop is. The receiver goes by its own clock and
        // that alone ([`stop_fresh`]); the field is read by no one.
        good_ms: Some(STOP_GOOD_MS),
        for_call: Some(for_call.to_owned()),
    }
}

/// 0.21.0: tell the machine `key` to stop the turn THIS machine's ask
/// `call` started there — the same way, and under the same authorization,
/// as an ask: only a machine of this room that proves its chat identity in
/// the room's list ([`AccountDirectory::machine_by_key`],
/// [`AccountDirectory::chat_peer_of`]), over the direct conversation an ask
/// uses. `by` says who stops: a person at this machine (the window's
/// command), or this machine's assistant whose own turn was stopped here
/// (`agent`'s stop watcher). That machine brakes the turn of that one ask,
/// and nothing else — not its next, nor another machine's. Nothing is kept
/// in the conversation and nothing waits for a reply; a stop whose
/// conversation does not open in [`STOP_WAIT`] is dropped, never sent late.
/// Err: what kept it from going out, in words.
pub(crate) fn send_stop(app: &AppHandle, key: &str, call: &str, by: By) -> Result<(), String> {
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(machine) = directory.machine_by_key(key) else {
        return Err(format!("{} is not a machine of this room", shown(key)));
    };
    if !chat_is_up(&services.human_chat.current().status) {
        return Err("this machine's room chat is not up yet — try again in a minute".to_owned());
    }
    let Some(peer) = directory.chat_peer_of(&machine.key()) else {
        return Err(
            "that machine has not joined this room's chat yet — try again in a minute".to_owned(),
        );
    };
    services
        .human_chat
        .send(Ctrl::AgentDm {
            peer,
            body: pack(&stop_wire(by, now_ms(), call)),
            // Not an ask: nothing is closed in a conversation when it never
            // goes out.
            ask: None,
            wait: STOP_WAIT,
        })
        .map_err(|reason| format!("the room's chat did not take it: {reason}"))
}

/// What this machine does with a `stop` that arrived (pure core, in the
/// order it is decided): the bound first — whatever else it is, the
/// eleventh stop of a minute from one machine is ignored, and it is counted
/// — then its age, then whether it names an ask at all, and then, against
/// the turn that runs at this moment, whose ask that is. Only the turn of
/// the ask it names is braked; an ask of that sender that has not come up
/// yet does not run when it does; the same stop again is nothing. A
/// person's own turn and a scheduled task's are nobody's ask, so no machine
/// stops them; nor does one stop the turn another machine asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StopArrival {
    /// The running turn is the ask's: it is braked.
    Braked,
    /// The ask has not come up for its turn: when it does, it is refused.
    BeforeStart,
    /// The same stop, again: it was handled once.
    Silent,
    TooMany,
    Stale,
    /// It names no ask a direct message carries.
    NoAsk,
}

fn stop_arrival(
    within_rate: bool,
    fresh: bool,
    names_an_ask: bool,
    landed: impl FnOnce() -> StopLanding,
) -> StopArrival {
    if !within_rate {
        return StopArrival::TooMany;
    }
    if !fresh {
        return StopArrival::Stale;
    }
    if !names_an_ask {
        return StopArrival::NoAsk;
    }
    match landed() {
        StopLanding::Braked => StopArrival::Braked,
        StopLanding::BeforeStart => StopArrival::BeforeStart,
        StopLanding::Silent => StopArrival::Silent,
    }
}

/// 0.21.0: a `stop` arrived from the machine `key` (its label is `label`,
/// what the person here is told) — or, 0.22.0, from a browser of the
/// account, by its peer id in lower case. It reaches the assistant's brake
/// and nothing else: it wakes no assistant, draws no reply and is kept in
/// no conversation — the turn it ends says itself, in its own error, who
/// stopped it. `message` is the stop as it was read; `sender_id` is who
/// sent it, for the rate — a machine's installation id, a browser's key.
/// Only two stops leave a
/// trace in the audit (a review finding of 0.21.0: every ignored one wrote a
/// row, and one machine could turn the file over in an afternoon): one that
/// braked a turn, here — and one whose ask is refused before it starts,
/// when it comes up ([`crate::agent::still_stands`]).
fn stopped_from(app: &AppHandle, key: &str, label: Option<&str>, sender_id: &str, message: &Wire) {
    let now = now_ms();
    let services = app.state::<AppServices>();
    // A label is the sender's own claim — the directory's, for a browser:
    // short, on one line, nothing invisible — and with none, its key.
    let name = machine_name(key, label);
    let arrival = stop_arrival(
        stop_within_rate(sender_id, now),
        stop_fresh(message.ts_ms, now),
        message.for_call.as_deref().is_some_and(is_a_stop_s_call),
        // Whose turn runs is the assistant's to say — and to brake, in one
        // step: a stop is judged against the turn that runs at this moment,
        // not one read before it.
        || {
            services.assistant.stopped_from(
                key,
                message.for_call.as_deref().unwrap_or_default(),
                &name,
            )
        },
    );
    // Said on the console, never in the audit: such stops may come without
    // end, and a row for each would write the audit out of its bounded file.
    match arrival {
        StopArrival::Braked => crate::agent::audit_room_stop(app, key, message.by, "ok"),
        StopArrival::BeforeStart => {
            eprintln!(
                "[agent-dm] a stop from {key} for an ask of its not yet come up for its turn — it will not run"
            )
        }
        StopArrival::Silent => {}
        StopArrival::TooMany => {
            eprintln!("[agent-dm] a stop from {key} beyond the ten a minute — ignored")
        }
        StopArrival::Stale => {
            eprintln!(
                "[agent-dm] a stop from {key} older than an ask may be, or from further ahead than five minutes — ignored"
            )
        }
        StopArrival::NoAsk => {
            eprintln!("[agent-dm] a stop from {key} that names no ask — ignored")
        }
    }
}

/// 0.21.0: the person at this machine stops the tasks it gave the machine
/// `key` — one stop for every ask of this machine that is still outstanding
/// there ([`outstanding`]), since a stop names its ask and a machine may run
/// more than one (a review finding: a stop that named only the computer
/// braked whatever turn that machine was running). With no ask outstanding
/// nothing is sent and the person is told so. A machine whose build predates
/// the stop's field is told of first ([`too_old_to_stop`]), and nothing is
/// sent to it either.
pub(crate) fn stop_tasks_of(app: &AppHandle, key: &str) -> Result<(), String> {
    let services = app.state::<AppServices>();
    let directory = &services.account_directory;
    let Some(machine) = directory.machine_by_key(key) else {
        return Err(format!("{} is not a machine of this room", shown(key)));
    };
    let name = machine_name(&machine.key(), machine.label.as_deref());
    if let Some(why) = too_old_to_stop(&name, machine.app_version.as_deref()) {
        return Err(why);
    }
    let key = machine.key();
    let peer = directory.chat_peer_of(&key);
    let asks = outstanding(&key, peer.as_deref(), now_ms());
    if asks.is_empty() {
        return Err(format!("{name} is not running a task of yours"));
    }
    let mut not_sent = None;
    for ask in &asks {
        // Under the machine's key as it is NOW, not the one the ask went
        // out under: a machine that came to share a device code since, or
        // stopped sharing one, is found either way (a second review).
        if let Err(why) = send_stop(app, &key, &ask.call, By::Person) {
            eprintln!(
                "[agent-dm] the stop of {} could not be sent: {why}",
                ask.call
            );
            not_sent = Some(why);
        }
    }
    not_sent.map_or(Ok(()), Err)
}

/// What the person reads for a machine: its label, short and on one line —
/// or its key with none.
fn machine_name(key: &str, label: Option<&str>) -> String {
    label
        .map(crate::agent::short_label)
        .filter(|label| !label.is_empty())
        .unwrap_or_else(|| key.to_owned())
}

/// An app version as four numbers to compare by — a part it does not name
/// is nought (`0.21` is `0.21.0`). None for what is not a version as the
/// apps name theirs ([`crate::swarm::is_app_version`]).
fn version_numbers(version: &str) -> Option<[u64; 4]> {
    if !crate::swarm::is_app_version(version) {
        return None;
    }
    let mut numbers = [0u64; 4];
    for (slot, part) in numbers.iter_mut().zip(version.split('.')) {
        *slot = part.parse().ok()?;
    }
    Some(numbers)
}

/// Whether the machine `name` can be stopped from here (0.21.0, pure
/// core): its build must be [`STOP_SINCE`] or later, for a stop names its
/// ask and a build from before drops the role with no effect — so to it a
/// stop would go out and nothing would stop. A machine that named no version
/// is on a build from before the orders, which name none: old. Some: the
/// sentence the person reads; None: it can be.
fn too_old_to_stop(name: &str, version: Option<&str>) -> Option<String> {
    let unknown = "a Deeparzak of an unknown version".to_owned();
    let runs = match version {
        Some(text) => match version_numbers(text) {
            Some(numbers) if numbers >= [STOP_SINCE.0, STOP_SINCE.1, STOP_SINCE.2, 0] => {
                return None;
            }
            Some(_) => format!("Deeparzak {text}"),
            None => unknown,
        },
        None => unknown,
    };
    let since = format!("{}.{}.{}", STOP_SINCE.0, STOP_SINCE.1, STOP_SINCE.2);
    Some(format!(
        "{name} still runs {runs} — it needs {since} or later to be stopped from here"
    ))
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
    let Some(talker) = directory.talker_of_chat(&room, &peer) else {
        eprintln!(
            "[agent-dm] a direct message from an identity that is neither a proven machine nor a listed browser of this room — ignored"
        );
        return;
    };
    // What the one who talks is known by here: a machine's key — its device
    // code, or its installation id while it shares no screen — or a
    // browser's, its peer id in lower case. A browser has no assistant, so
    // its ask is read as a person's, whatever `by` says; and no installation,
    // so its key is its bucket for the rates — a machine's is its
    // installation id, whatever key or chat identity it goes by.
    let from_a_browser = matches!(talker, Talker::Browser(_));
    let key = talker.key();
    let by = if from_a_browser {
        By::Person
    } else {
        message.by
    };
    let bucket = match &talker {
        Talker::Machine(machine) => machine.installation_id.clone(),
        Talker::Browser(_) => key.clone(),
    };
    let label = talker.name();
    match message.role {
        // 0.21.0: a stop reaches the assistant's brake and nothing else — it
        // wakes nothing, so it comes before everything below, which is all
        // about asks.
        Role::Stop => stopped_from(&app, &key, label, &bucket, &message),
        // 0.23.0: what happened so far in an ask of this machine's — shown
        // under the ask, and nothing more: it wakes nothing.
        Role::Progress => progress_arrived(&app, &key, &bucket, &peer, &message),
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
            // 0.23.0: the ask is closed — and for a moment more, progress
            // that was on its way with the answer is still kept.
            note_answered(&message.call, &peer);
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
            let admission = admit(&bucket, &peer, &message.call, now);
            if admission == Admission::Again {
                return;
            }
            // 0.22.0: a browser's ask is remembered as one, so its answer —
            // or its refusal — is sent only while the browser is listed.
            if from_a_browser {
                push_bounded(&STATE.browser_asks, &message.call, &peer);
            }
            if admission == Admission::TooBusy {
                // Beyond the rate — such asks may come without end, so this
                // one is answered at the old pace (at most one a minute).
                crate::agent::send_not_taken_reply(
                    &app,
                    &key,
                    Some(&message.call),
                    Some(by),
                    false,
                );
                return;
            }
            // 0.21.0: every computer of an account takes the others' asks —
            // the room's switch that stood here is gone with the per-machine
            // one (all machines of an account are one owner's, the owner's
            // ruling of 2026-12-22). What still keeps an ask from running is
            // asked when its turn comes (`crate::agent::still_stands`).
            // Who sent it is on the line: a person's ask reads as their
            // message, an assistant's as the assistant's — never as a
            // person's (a review finding of step 4).
            crate::chat::record_line(
                &app,
                &key,
                if by == By::Assistant {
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
                label,
                clipped(&message.text),
                Some(&message.call),
                by,
                crate::agent::AskWindow {
                    sent_at_ms: message.ts_ms,
                    good_ms: message.good_ms,
                    arrived_ms: now,
                },
            );
            if !taken {
                // Within the rate, over a direct message: answered every
                // time, so the machine that asked is not left waiting.
                crate::agent::send_not_taken_reply(&app, &key, Some(&message.call), Some(by), true);
            }
        }
    }
}

/// The answer to an ask that came over a direct message — the reply leg of
/// [`crate::agent::send_agent_reply`]. False: the call was not one this
/// machine took or refused, was answered already, the chat is not up; or —
/// 0.22.0 — the browser that asked is no longer one of this room's. The
/// caller then does NOT answer another way.
pub(crate) fn send_reply(app: &AppHandle, call: &str, text: &str) -> bool {
    let peer = take_from(&STATE.taken, call).or_else(|| take_from(&STATE.refused, call));
    let Some(peer) = peer else {
        return false;
    };
    // 0.22.0: an ask a BROWSER made is answered only while the browser is
    // still one of this room's — the list is read live, as it was when the
    // ask arrived. (A machine's answer goes as it always did.)
    if take_from(&STATE.browser_asks, call).is_some() && !browser_still_listed(app, &peer) {
        eprintln!(
            "[agent-dm] the answer is not sent: the browser that asked is no longer one of this room's"
        );
        return false;
    }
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
        for_call: None,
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

/// 0.22.0, as one step: is the chat identity `peer` a browser this
/// account's list still names? An answer — and a progress message — to a
/// browser goes only while it is.
fn browser_still_listed(app: &AppHandle, peer: &str) -> bool {
    let directory = &app.state::<AppServices>().account_directory;
    directory
        .room()
        .is_some_and(|room| directory.browser_of_chat(&room, peer).is_some())
}

/// The chat identity the answer to the ask `call` goes to — WITHOUT
/// forgetting it: the answer itself takes that memory ([`take_from`]); the
/// progress before it only looks.
fn peer_of_ask(call: &str) -> Option<String> {
    let taken = STATE.taken.lock().unwrap_or_else(|p| p.into_inner());
    taken
        .iter()
        .find(|(taken, _)| taken == call)
        .map(|(_, peer)| peer.clone())
}

/// Whether `list` still holds an entry for `call` — without taking it.
fn listed_in(list: &AskList, call: &str) -> bool {
    list.lock()
        .unwrap_or_else(|p| p.into_inner())
        .iter()
        .any(|(held, _)| held == call)
}

/// 0.23.0: by which road what is sent to the chat identity `peer` travels
/// right now — and so whether the progress of its ask may go at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ProgressRoad {
    /// Connected: the frame goes straight to its party.
    Direct,
    /// No connection: through the site's mailbox, which costs the asker.
    ByMail,
    /// Neither is allowed.
    Nowhere,
}

/// Whether a build reads the progress of an ask and empties the site's
/// mailbox fast while it waits for an answer (0.23.0, pure): its version is
/// [`PROGRESS_SINCE`] or later. A machine that named no version is on a
/// build from before the orders, which name none: old.
fn build_takes_progress(version: Option<&str>) -> bool {
    version
        .and_then(version_numbers)
        .is_some_and(|numbers| numbers >= [PROGRESS_SINCE.0, PROGRESS_SINCE.1, PROGRESS_SINCE.2, 0])
}

/// 0.23.0: the road to the chat identity `peer` ([`ProgressRoad`]), read
/// off the chat — who is connected right now — and, when it is by mail,
/// off the account's list. For what goes by mail costs the asker's mailbox,
/// which keeps but its newest thirty-two items and which only the asker
/// empties:
///
/// * a browser of the room: while it is AROUND — an open tab reads its
///   mailbox by itself; a closed one never does again, and stays listed as
///   long as its sign-in stands — or in the ask's first moments
///   ([`ask_is_new`]): a tab reopened just now is "around" only once its
///   stamp has grown and the list was read again, and its ask's beginning
///   must not be lost to that;
/// * the one machine that proves the identity: only from a build that takes
///   the role and drains fast ([`build_takes_progress`]) and was heard from
///   lately (`peer_online`) — or, again, in the ask's first moments, for a
///   computer that came online and asked at once is not in a list read a
///   minute ago;
/// * either way, only while the ask is YOUNG ([`ask_young`]): at the pace by
///   mail that is eight messages at the most, and an asker that went dark
///   right after asking (a lid shut) is said off by the list only within
///   its window and a read of it. The turn's LAST batch (`last`) goes
///   whatever its age;
/// * anything else — nobody's, unproven, claimed twice, no list — is not
///   mailed. Here "unknown" is NOT answered on, as the node answers it on
///   when it dials.
///
/// Over an open connection none of this is asked: nothing is in the way.
fn progress_road(services: &AppServices, peer: &str, call: &str, last: bool) -> ProgressRoad {
    if services.human_chat.is_connected(peer) {
        return ProgressRoad::Direct;
    }
    let directory = &services.account_directory;
    let Some(room) = directory.room() else {
        return ProgressRoad::Nowhere;
    };
    if !last && !ask_young(call) {
        return ProgressRoad::Nowhere;
    }
    match directory.talker_of_chat(&room, peer) {
        Some(Talker::Browser(_)) if ask_is_new(call) || directory.browser_around(peer) => {
            ProgressRoad::ByMail
        }
        Some(Talker::Machine(machine)) => {
            if build_takes_progress(machine.app_version.as_deref())
                && (ask_is_new(call) || directory.peer_online(peer))
            {
                ProgressRoad::ByMail
            } else {
                ProgressRoad::Nowhere
            }
        }
        _ => ProgressRoad::Nowhere,
    }
}

/// 0.23.0: one more progress message of the ask `call` may go BY MAIL at
/// `now` — and is counted: at most one every [`PROGRESS_MAIL_EVERY_MS`]
/// ([`within_window`]'s rule over a list of its own, which forgets an ask
/// that stopped). `force`: the turn's last batch, which goes whatever the
/// slot ([`PROGRESS_MAIL_LAST`]). A send that then fails has had its slot:
/// nothing is tried again at once.
fn mail_slot_at(call: &str, now: u64, force: bool) -> bool {
    let mut mailed = STATE.mailed.lock().unwrap_or_else(|p| p.into_inner());
    within_window(&mut mailed, call, now, 1, PROGRESS_MAIL_EVERY_MS) || force
}

/// 0.23.0: what happened so far in the turn the ask `call` started here
/// ([`crate::agent`]'s `TurnProgress`]), for the machine that asked —
/// direct messages of the `progress` role, as many as the events need, each
/// within one message's text ([`pack_progress`]). The answer's own way: the
/// chat identity the ask came from, still remembered for its answer, and to
/// a browser only while it is still one of this room's. By which road
/// ([`progress_road`]): over an open connection at the turn's own pace; by
/// mail only while the ask is young, to an asker that takes it, and no
/// oftener than [`PROGRESS_MAIL_EVERY_MS`] a message ([`mail_slot_at`]) —
/// the rest of a batch by mail waits for no slot: it said what happened
/// then. `last` is the turn's own last batch, right before its answer: by
/// mail its first [`PROGRESS_MAIL_LAST`] messages go whatever the slot and
/// the ask's age. It wakes nothing there and draws no reply.
///
/// How it ended ([`Went`]): `Sent` — at least one message is out. `Held` —
/// by mail, the slot was busy before the first: nothing went, and the batch
/// is still the caller's to keep. `Dropped` — nothing went and nothing is
/// to be kept: the call is not one this machine took, its asker is gone or
/// takes nothing by mail, this machine's chat is not up, or the chat thread
/// did not take it. Nothing here waits for another try: the answer is
/// coming the same way.
pub(crate) fn send_progress(
    app: &AppHandle,
    call: &str,
    events: &[ProgressEvent],
    last: bool,
) -> Went {
    let Some(peer) = peer_of_ask(call) else {
        return Went::Dropped;
    };
    if listed_in(&STATE.browser_asks, call) && !browser_still_listed(app, &peer) {
        return Went::Dropped;
    }
    let services = app.state::<AppServices>();
    if !chat_is_up(&services.human_chat.current().status) {
        return Went::Dropped;
    }
    let by_mail = match progress_road(&services, &peer, call, last) {
        ProgressRoad::Direct => false,
        ProgressRoad::ByMail => true,
        ProgressRoad::Nowhere => return Went::Dropped,
    };
    let mut sent = false;
    let mut forced = 0;
    let mut rest = events;
    while !rest.is_empty() {
        let (text, took) = pack_progress(rest);
        rest = &rest[took..];
        if by_mail {
            let force = last && forced < PROGRESS_MAIL_LAST;
            if !mail_slot_at(call, now_ms(), force) {
                // The slot is busy. With nothing out yet, the whole batch is
                // the caller's to keep for the next try; with some out, the
                // rest said what happened then.
                return if sent { Went::Sent } else { Went::Held };
            }
            forced += usize::from(force);
        }
        let body = pack(&Wire {
            role: Role::Progress,
            call: call.to_owned(),
            text,
            ts_ms: now_ms(),
            // Nothing is sent by a progress message; the fields are the ask's.
            by: By::Person,
            good_ms: None,
            for_call: None,
        });
        match services.human_chat.send(Ctrl::AgentDm {
            peer: peer.clone(),
            body,
            ask: None,
            wait: PROGRESS_WAIT,
        }) {
            Ok(()) => sent = true,
            Err(reason) => {
                eprintln!("[agent-dm] the progress could not be sent: {reason}");
                break;
            }
        }
    }
    if sent { Went::Sent } else { Went::Dropped }
}

/// 0.23.0: what happened so far in a turn THIS machine asked a machine
/// for — told to the window, to hold under the ask: in memory, never in the
/// conversation (it is the work moving, not a line of the talk). Only for
/// an ask this machine made to the chat identity that sends it, and while
/// that ask is still open — its answer closes it. Before a restart by
/// [`made_for`]; after one, by the ask's own line in the conversation
/// ([`crate::chat::ask_was_made`]); and for a moment after its answer, by
/// [`answered_lately`] — the two travel together, and which arrives first
/// is not ordered. `bucket` is the sender's (its installation id, or a
/// browser's key) for the rate: at most [`PROGRESS_PER_MINUTE`] a minute
/// from one — asked FIRST, so a stream to no ask of this machine costs no
/// read of a conversation — and at most [`PROGRESS_EVENTS_MAX`] events in a
/// message. The rest is dropped, for nothing is shown by flood.
fn progress_arrived(app: &AppHandle, key: &str, bucket: &str, peer: &str, message: &Wire) {
    let Some(events) = unpack_progress(&message.text) else {
        eprintln!("[agent-dm] a progress message that is not a batch of ours — ignored");
        return;
    };
    if events.len() > PROGRESS_EVENTS_MAX {
        eprintln!("[agent-dm] a progress message with more events than one carries — ignored");
        return;
    }
    if !progress_within_rate(bucket, now_ms()) {
        return;
    }
    let under = made_for(&message.call, peer)
        .or_else(|| crate::chat::ask_was_made(app, key, &message.call).then(|| key.to_owned()))
        .or_else(|| answered_lately(&message.call, peer).then(|| key.to_owned()));
    let Some(under) = under else {
        eprintln!(
            "[agent-dm] progress to no ask of this machine, or to one long answered — ignored"
        );
        return;
    };
    let _ = app.emit(
        PROGRESS_EVENT,
        serde_json::json!({
            "peer": under.trim().to_lowercase(),
            "call": message.call,
            "events": events,
        }),
    );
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
            by: By::Person,
            good_ms: None,
            for_call: None,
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

    /// 0.21.0: a stop is one line of JSON in the shape of every direct
    /// message, under a role of its own — an id of its own, no text, who
    /// sent it, how long it is good for, and the ask it NAMES (`for_call`):
    /// a stop that named only the computer braked the wrong turn (a review
    /// finding). And a build from before the role drops it with no effect:
    /// its reader knows three words as roles and no more, and any other word
    /// is nothing — the same rule that makes this build's reader drop a word
    /// IT does not know.
    #[test]
    fn a_stop_travels_as_it_was_packed_and_a_build_before_it_drops_it() {
        let asked = "agentdm-1759999999000-4";
        let stop = stop_wire(By::Assistant, 1_760_000_000_000, asked);
        assert_eq!(stop.role, Role::Stop);
        assert!(
            is_dm_call(&stop.call),
            "a call id of a direct message's own: it answers no ask"
        );
        assert_ne!(stop.call, asked, "its own id, not the ask's");
        assert!(carries_its_own_id(&stop));
        assert!(stop.text.is_empty(), "a stop carries no text");
        assert_eq!(stop.good_ms, Some(STOP_GOOD_MS));
        assert_eq!(stop.for_call.as_deref(), Some(asked));
        let packed = pack(&stop);
        assert!(
            packed.starts_with("{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"stop\","),
            "{packed}"
        );
        assert!(
            packed.contains(&format!("\"for_call\":\"{asked}\"")),
            "it names its ask: {packed}"
        );
        assert!(packed.contains("\"text\":\"\""), "{packed}");
        assert!(packed.contains("\"by\":\"assistant\""), "{packed}");
        assert!(packed.contains("\"good_ms\":60000"), "{packed}");
        assert_eq!(unpack(&packed), Some(stop));
        // Who stops travels with it, as who sent it travels with an ask.
        let person = unpack(&pack(&stop_wire(By::Person, 7, asked))).expect("a stop");
        assert_eq!(
            (person.role, person.by, person.good_ms),
            (Role::Stop, By::Person, Some(STOP_GOOD_MS))
        );
        // Nothing else carries the field, and a frame without it reads as a
        // stop that names no ask.
        assert!(
            pack(&message(Role::Ask, "agentdm-1-0", "x"))
                .find("for_call")
                .is_none()
        );
        let bare = packed.replace(&format!(",\"for_call\":\"{asked}\""), "");
        assert_eq!(unpack(&bare).and_then(|w| w.for_call), None, "{bare}");
        // The reader of a build from before 0.21.0, over what this build
        // packs: the role's word is not one of its three, so the whole
        // message reads as nothing, before anything is done with it.
        fn before(word: &str) -> Option<&str> {
            matches!(word, ASK | REPLY | NOT_TAKEN).then_some(word)
        }
        let read: OnTheWire = serde_json::from_str(&packed).expect("the shape is the old one");
        assert_eq!(read.role, STOP);
        assert_eq!(before(&read.role), None, "not a role it knows");
        assert_eq!(Role::from(STOP), Some(Role::Stop), "this build knows it");
        // …and that is exactly what this build does with a word it does not
        // know: dropped, never read as an instruction.
        assert_eq!(Role::from("orders"), None);
        assert_eq!(unpack(&packed.replace(STOP, "orders")), None);
        assert_eq!(STOP, "stop");
    }

    /// 0.21.0 (a review finding: a frame that claimed sixteen minutes was
    /// honoured for them): how long a stop is good for is the RECEIVER's
    /// rule, from the stop's own stamp — the frame's `good_ms` is not read.
    /// As long as an ask is, for a stop names its ask and is handled once;
    /// and it must be, for between two computers on different networks a
    /// stop travels by the server's mailbox, which a machine empties every
    /// five seconds while a browser of the account is around and once a
    /// minute otherwise (0.22.0), and its answer comes back the same way.
    #[test]
    fn a_stop_is_good_for_as_long_as_the_ask_it_names_by_the_receivers_clock() {
        const {
            assert!(STOP_GOOD_MS == 60_000);
            assert!(ASK_MAX_AGE_MS == 10 * 60_000);
        }
        let now = 1_760_000_000_000;
        assert!(stop_fresh(now, now), "the moment it was sent");
        // A minute old — the mailbox's own delay — and nine: still one for now.
        assert!(stop_fresh(now - STOP_GOOD_MS, now));
        assert!(stop_fresh(now - 9 * 60_000, now));
        // Ten minutes to the millisecond, and the minute's grace an ask has
        // (clocks differ) — and no more.
        assert!(stop_fresh(now - ASK_MAX_AGE_MS, now));
        assert!(stop_fresh(now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS, now));
        assert!(
            !stop_fresh(now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS - 1, now),
            "ten minutes and a minute's grace, and a millisecond"
        );
        // A sender whose clock runs ahead is tolerated as an ask's is — to
        // five minutes — and no further.
        assert!(stop_fresh(now + 1, now));
        assert!(stop_fresh(now + ASK_MAX_AHEAD_MS, now));
        assert!(
            !stop_fresh(now + ASK_MAX_AHEAD_MS + 1, now),
            "a stamp from further ahead than an ask's buys nothing"
        );
        // The frame's own figure is not what decides: it may say it is good
        // for ten minutes and be too old all the same …
        let claimed = Wire {
            good_ms: Some(u64::MAX),
            ts_ms: now - ASK_MAX_AGE_MS - ASK_CLOCK_GRACE_MS - 1,
            ..stop_wire(By::Person, 0, "agentdm-1-0")
        };
        assert_eq!(
            stop_arrival(true, stop_fresh(claimed.ts_ms, now), true, || {
                StopLanding::Braked
            }),
            StopArrival::Stale
        );
        // … and say a minute, and be taken at nine.
        let modest = Wire {
            good_ms: Some(1),
            ts_ms: now - 9 * 60_000,
            ..stop_wire(By::Person, 0, "agentdm-1-0")
        };
        assert!(stop_fresh(modest.ts_ms, now));
    }

    /// 0.21.0 (the owner's bound): ten stops a minute from one machine are
    /// heeded, and the eleventh is ignored — counted, so the bound does not
    /// slip; a minute on, the machine may stop again.
    #[test]
    fn a_machine_may_stop_ten_times_a_minute_and_no_more() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let pal = format!("inst-stop-{}", std::process::id());
        let now = 1_760_000_000_000;
        for n in 0..STOPS_PER_MINUTE {
            assert!(stop_within_rate(&pal, now + n as u64), "stop {n}");
        }
        assert!(
            !stop_within_rate(&pal, now + STOPS_PER_MINUTE as u64),
            "the eleventh in the minute"
        );
        assert!(
            !stop_within_rate(&pal, now + STOP_WINDOW_MS),
            "the minute is not over"
        );
        assert!(
            stop_within_rate(&pal, now + STOP_WINDOW_MS + 1),
            "the window has passed"
        );
        const {
            assert!(STOPS_PER_MINUTE == 10);
            assert!(STOP_WINDOW_MS == 60_000);
        }
        // The rule itself, over a list of its own: each machine's count is
        // its own, a machine that stopped is forgotten, and the one too
        // many is not counted.
        let mut times = HashMap::new();
        assert!(within_window(&mut times, "a", now, 2, 1_000));
        assert!(within_window(&mut times, "a", now + 1, 2, 1_000));
        assert!(!within_window(&mut times, "a", now + 2, 2, 1_000));
        assert!(
            within_window(&mut times, "a", now + 1_001, 2, 1_000),
            "the first is out"
        );
        assert!(
            within_window(&mut times, "b", now + 2, 2, 1_000),
            "another machine's count is its own"
        );
        assert!(within_window(&mut times, "b", now + 3, 2, 1_000));
        assert_eq!(times["a"].len(), 2, "the refused one was not counted");
        assert!(within_window(&mut times, "a", now + 10_000, 2, 1_000));
        assert_eq!(
            times.keys().collect::<Vec<_>>(),
            ["a"],
            "a machine with no stop left in the window is forgotten"
        );
    }

    /// 0.21.0: what a machine does with a stop, in its order. The bound
    /// first, then the age, then whether it names an ask — none of those
    /// reaches the assistant; then, against the turn that runs at this
    /// moment, whose ask that is. Only the turn of the ask it NAMES is
    /// braked; one that came before its ask is remembered for it; the same
    /// stop again is nothing.
    #[test]
    fn a_stop_is_judged_in_its_order_and_brakes_only_the_ask_it_names() {
        let mut landed = false;
        let braked = || {
            landed = true;
            StopLanding::Braked
        };
        assert_eq!(stop_arrival(true, true, true, braked), StopArrival::Braked);
        assert!(
            landed,
            "the assistant was asked whose turn runs — and braked there"
        );
        assert_eq!(
            stop_arrival(true, true, true, || StopLanding::BeforeStart),
            StopArrival::BeforeStart
        );
        assert_eq!(
            stop_arrival(true, true, true, || StopLanding::Silent),
            StopArrival::Silent
        );
        // Beyond the bound, too old, or naming no ask: no turn is even
        // looked at.
        for (within_rate, is_fresh, names, want) in [
            (false, true, true, StopArrival::TooMany),
            (false, false, true, StopArrival::TooMany),
            (true, false, true, StopArrival::Stale),
            (true, true, false, StopArrival::NoAsk),
        ] {
            let mut reached = false;
            let theirs = || {
                reached = true;
                StopLanding::Braked
            };
            assert_eq!(stop_arrival(within_rate, is_fresh, names, theirs), want);
            assert!(!reached, "no turn is looked at, and none is braked");
        }
        // The rule under it: a running turn is the ask's only when the
        // machine that asked is that one, whole, AND the ask is that one,
        // whole — a stop that named only the computer braked the next turn
        // of that machine (a review finding).
        let (sender, call) = ("11275e319b21a48c", "agentdm-1760000000000-1");
        assert!(crate::agent::remote_stop_applies(
            Some((sender, call)),
            sender,
            call
        ));
        assert!(
            !crate::agent::remote_stop_applies(Some(("abcdef0123456789", call)), sender, call),
            "another machine's ask"
        );
        assert!(
            !crate::agent::remote_stop_applies(
                Some((sender, "agentdm-1760000000000-2")),
                sender,
                call
            ),
            "the same machine's NEXT turn"
        );
        assert!(
            !crate::agent::remote_stop_applies(None, sender, call),
            "the person's own turn, a scheduled task's — or no turn at all"
        );
        assert!(!crate::agent::remote_stop_applies(
            Some((sender, call)),
            "11275E319B21A48C",
            call
        ));
        assert!(!crate::agent::remote_stop_applies(
            Some((sender, call)),
            sender,
            "agentdm-1760000000000-10"
        ));
    }

    /// 0.21.0: an ask this machine made is outstanding — a task of this
    /// machine still running there — until its answer comes, or ten minutes
    /// pass. It is found by the machine's key, or by its chat identity if it
    /// is known by another key since.
    #[test]
    fn an_ask_is_outstanding_until_it_is_answered_or_ten_minutes_pass() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        const {
            assert!(OUTSTANDING_MS == 10 * 60_000);
        }
        let (call, other) = (tag("outstanding-1"), tag("outstanding-2"));
        let (peer, key) = ("12D3KooWoutstanding", "abcdef0123456789");
        let (other_peer, other_key) = ("12D3KooWanother", "11275e319b21a48c");
        // Stamped first: an ask is remembered with the clock as it is THEN
        // ([`remember_made`]), so "now" is read after — a test that read it
        // before passed only while its own next lines ran inside a
        // millisecond.
        remember_made(&call, peer, key);
        remember_made(&other, other_peer, other_key);
        let now = now_ms();
        let mine = || Outstanding {
            call: call.clone(),
            key: key.to_owned(),
        };
        assert_eq!(outstanding(key, None, now), vec![mine()]);
        assert_eq!(
            outstanding(other_key, None, now),
            vec![Outstanding {
                call: other.clone(),
                key: other_key.to_owned()
            }]
        );
        // By its chat identity too: a machine may be known by another key
        // since the ask was made.
        assert_eq!(outstanding("not-a-machine", Some(peer), now), vec![mine()]);
        assert!(outstanding("not-a-machine", None, now).is_empty());
        // Ten minutes to the millisecond, and no longer: then it is nobody's
        // task.
        assert_eq!(outstanding(key, None, now + OUTSTANDING_MS), vec![mine()]);
        assert!(
            outstanding(key, None, now + OUTSTANDING_MS + 1).is_empty(),
            "no answer came for ten minutes"
        );
        // Its answer closes it — from the machine it was made to, not another.
        assert!(take_made(&call, "12D3KooWsomeoneelse").is_none());
        assert_eq!(
            outstanding(key, None, now),
            vec![mine()],
            "still outstanding"
        );
        assert_eq!(take_made(&call, peer).as_deref(), Some(key));
        assert!(
            outstanding(key, Some(peer), now).is_empty(),
            "answered: no task of this machine runs there"
        );
        // An ask that never went out is nobody's.
        remember_made(&call, peer, key);
        forget_made(&call);
        assert!(outstanding(key, Some(peer), now).is_empty());
        // …and a late ask is still in the list for its answer's line: only
        // outstanding-ness ends with the ten minutes.
        let late = tag("outstanding-late");
        remember_made(&late, "12D3KooWlate", key);
        // Read after that stamp too, whatever the clock did meanwhile.
        let later = now_ms() + OUTSTANDING_MS + 1;
        assert!(outstanding(key, None, later).is_empty());
        assert_eq!(take_made(&late, "12D3KooWlate").as_deref(), Some(key));
    }

    /// 0.21.0: a machine can be stopped from here only from the build whose
    /// agent takes a stop that names its ask — 0.21.0. An older one, or one
    /// that named no version (a build from before the orders), is told of in
    /// the sentence the person reads, and nothing is sent to it: a stop to it
    /// would go out and stop nothing.
    #[test]
    fn a_machine_on_an_older_build_cannot_be_stopped_from_here() {
        assert_eq!(STOP_SINCE, (0, 21, 0));
        for current in [
            "0.21.0", "0.21.1", "0.22.0", "1.0", "0.21", "0.21.0.5", "10.0.0.0",
        ] {
            assert_eq!(too_old_to_stop("Laptop", Some(current)), None, "{current}");
        }
        for old in ["0.20.9", "0.9", "0.20.99.99"] {
            assert_eq!(
                too_old_to_stop("Laptop", Some(old)),
                Some(format!(
                    "Laptop still runs Deeparzak {old} — it needs 0.21.0 or later to be \
                     stopped from here"
                ))
            );
        }
        let unknown = "Laptop still runs a Deeparzak of an unknown version — it needs 0.21.0 \
                       or later to be stopped from here";
        for none in [None, Some("nonsense"), Some(""), Some("1.2.3.4.5")] {
            assert_eq!(
                too_old_to_stop("Laptop", none),
                Some(unknown.to_owned()),
                "{none:?}"
            );
        }
        // Numbers compare as versions, not as words.
        assert_eq!(version_numbers("0.21"), Some([0, 21, 0, 0]));
        assert_eq!(version_numbers("1.2.3.4"), Some([1, 2, 3, 4]));
        assert_eq!(version_numbers("abc"), None);
        assert_eq!(version_numbers(""), None);
        assert!(version_numbers("0.9") < version_numbers("0.21"));
        assert!(version_numbers("0.21") > version_numbers("0.20.99"));
        // A machine is named by its label, short — or by its key with none.
        assert_eq!(machine_name("abcdef0123456789", Some("Laptop")), "Laptop");
        assert_eq!(
            machine_name("abcdef0123456789", Some(&"x".repeat(40))),
            "x".repeat(32)
        );
        assert_eq!(machine_name("abcdef0123456789", None), "abcdef0123456789");
        assert_eq!(
            machine_name("abcdef0123456789", Some("")),
            "abcdef0123456789"
        );
    }

    /// This build takes a stop that names its ask, so it can be stopped —
    /// but only if its own number is [`STOP_SINCE`] or later, for every
    /// other computer reads that number. The release raises the version in
    /// the commit this test stands in: a release that forgot the number
    /// fails here, not in the fleet.
    #[test]
    fn this_build_is_new_enough_to_be_stopped() {
        let own = env!("CARGO_PKG_VERSION");
        assert_eq!(
            too_old_to_stop("this computer", Some(own)),
            None,
            "this build is {own}; a stop needs {STOP_SINCE:?} or later"
        );
    }

    /// The file as the app compiles it — everything above its tests.
    fn code_above_the_tests() -> &'static str {
        include_str!("agent_dm.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("the tests are at the end of the file")
    }

    /// A function's own body, its comments left out.
    fn body_of(code: &str, opening: &str) -> String {
        let start = code
            .find(opening)
            .unwrap_or_else(|| panic!("\"{opening}\" is gone"));
        let end = start + code[start..].find("\n}\n").expect("it ends") + 2;
        code[start..end]
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// 0.21.0 (a review finding: a stop that named only the computer braked
    /// the wrong turn): the person's stop of another computer asks the build
    /// first, then sends one stop for every ask of this machine outstanding
    /// there — and with none, the person is told so and nothing is sent. And
    /// every ask this machine's ASSISTANT sends is recorded on its turn, so
    /// a stop taken here is sent on for it. (Read as text: running them
    /// needs the app.)
    #[test]
    fn the_person_s_stop_goes_one_to_every_outstanding_ask_and_only_past_the_version() {
        let code = code_above_the_tests();
        let stop = body_of(code, "fn stop_tasks_of(");
        let at = |what: &str| {
            stop.find(what)
                .unwrap_or_else(|| panic!("\"{what}\" is not in stop_tasks_of"))
        };
        assert!(
            at("too_old_to_stop(") < at("outstanding("),
            "the build is asked before anything is looked up"
        );
        assert!(
            at("outstanding(") < at("for ask in &asks"),
            "and the outstanding asks before any stop goes out"
        );
        assert!(
            at("is not running a task of yours") < at("for ask in &asks"),
            "with none, nothing is sent"
        );
        // Under the machine's key as it is now, not the ask's: a machine
        // that came to share a device code since is found all the same.
        assert!(stop.contains("send_stop(app, &key, &ask.call, By::Person)"));
        assert!(!stop.contains("send_stop(app, &ask.key"));
        assert!(
            !stop.contains("audit_room_stop("),
            "a stop sent is no arrival"
        );
        // Every ask the assistant sends is its turn's, recorded once it went
        // out; a person's box asks for itself and is no turn's.
        let ask = body_of(code, "fn ask(");
        let sent = ask.find("send_ask(app, prepared)").expect("it is sent");
        let recorded = ask.find(".ask_sent(&key, &call)").expect("and recorded");
        assert!(
            sent < recorded,
            "only an ask that went out is the turn's to stop"
        );
        assert!(!body_of(code, "fn ask_person(").contains("ask_sent("));
    }

    /// 0.21.0: a stop wakes nothing and is kept nowhere, and reaches the
    /// audit in ONE case — the turn of the ask it named was braked (a review
    /// finding: every ignored stop wrote a row, and one machine could turn
    /// the 2,000-row file over in an afternoon; an ask refused before it
    /// starts has its row where it is refused, in `agent`). It is good by the
    /// receiver's clock alone, and must name an ask of a direct message. And
    /// no switch is read on the way to an ask. (Read from this file as text:
    /// running them needs the app.)
    #[test]
    fn a_stop_brakes_and_audits_only_the_turn_of_its_ask_and_wakes_nothing() {
        let source = include_str!("agent_dm.rs");
        let without_comments = |text: &str| {
            text.lines()
                .filter(|line| !line.trim_start().starts_with("//"))
                .collect::<Vec<_>>()
                .join("\n")
        };
        let (before, arm_and_rest) = source
            .split_once("Role::Stop =>")
            .expect("the arm that reads a stop");
        assert!(!before.contains("Role::Stop =>"), "one arm, not two");
        let arm = arm_and_rest
            .split("Role::Reply | Role::NotTaken =>")
            .next()
            .expect("the asks' arms follow");
        let arm = without_comments(arm);
        assert_eq!(arm.matches("stopped_from(").count(), 1, "{arm}");
        // The one function it calls: from its own line to the end of it.
        let start = source
            .find("fn stopped_from(")
            .expect("the function the arm calls");
        let end = start + source[start..].find("\n}\n").expect("it ends") + 2;
        let body = without_comments(&source[start..end]);
        assert!(
            body.contains(".stopped_from("),
            "it brakes — or remembers — by the assistant's word"
        );
        assert_eq!(
            body.matches("audit_room_stop(").count(),
            1,
            "one way to a row: {body}"
        );
        let written = body
            .split("StopArrival::Braked =>")
            .nth(1)
            .expect("the case that is audited");
        assert!(
            written
                .trim_start()
                .starts_with("crate::agent::audit_room_stop("),
            "only a stop that braked a turn is written: {written}"
        );
        assert!(
            body.contains("stop_fresh(message.ts_ms, now)"),
            "by the receiver's clock alone: {body}"
        );
        assert!(
            !body.contains("message.good_ms"),
            "the frame's own figure is not what decides: {body}"
        );
        assert!(
            body.contains("message.for_call.as_deref().is_some_and(is_a_stop_s_call)"),
            "and it must name an ask of a direct message, by an id as this module writes them: {body}"
        );
        for wake in [
            "deliver",
            "send_reply",
            "send_ask",
            "prepare_ask",
            "remember_",
            "record_",
            "refuse",
            "admit(",
            "push_bounded",
            "Ctrl::",
        ] {
            assert!(!body.contains(wake), "a stop must not {wake}");
            assert!(!arm.contains(wake), "a stop must not {wake}");
        }
        // 0.21.0: no switch stands on the way to an ask — every computer of
        // an account takes the others' asks.
        let code = source
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("the tests are at the end of the file");
        for gone in [
            "takes_remote_instructions",
            "INSTRUCTIONS_OFF_REPLY",
            "room_agent_instructions",
        ] {
            assert!(
                !code.contains(gone),
                "{gone} is still read on the way to an ask"
            );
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
        // The task a stop names must be an id as this module writes them —
        // the rule every incoming call id already passes ([`is_call`]): a
        // longer-than-one id, or one with what an id never holds, names no
        // ask (a second security review: the field is a stranger's to fill,
        // and it sits in the stop's memory). The bare prefix is a well-formed
        // id of nobody's: it is taken here and matches no turn.
        assert!(is_a_stop_s_call("agentdm-1730000000000-7"));
        assert!(is_a_stop_s_call("agentdm-"));
        assert!(!is_a_stop_s_call(&format!("agentdm-{}", "1".repeat(64))));
        assert!(!is_a_stop_s_call("agentdm-1-2\n"));
        assert!(!is_a_stop_s_call("agentdm-1-2 x"));
        assert!(!is_a_stop_s_call("fleet-42"));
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

    /// 0.22.0 (the website client): what travels is one line of JSON in ONE
    /// order, and the website client packs and reads these very bytes (its
    /// `lib/browser/deepmulti.ts`; its tests pin the same lines). Rust is
    /// the source of truth: each line here is the known answer the website's
    /// tests assert, so the two sides cannot drift apart unnoticed.
    #[test]
    fn a_direct_message_travels_as_the_website_client_reads_it() {
        assert_eq!(KIND, "DeepMulti-agent-v1");
        assert_eq!(CALL_PREFIX, "agentdm-");
        let wire =
            |role: Role, call: &str, text: &str, ts_ms: u64, by: By, good_ms: Option<u64>| Wire {
                role,
                call: call.to_owned(),
                text: text.to_owned(),
                ts_ms,
                by,
                good_ms,
                for_call: None,
            };
        // A plain ask, as a browser sends one: no `for_call` when there is
        // none, and `good_ms` written null when there is none.
        let plain = r#"{"kind":"DeepMulti-agent-v1","role":"ask","call":"agentdm-9","text":"x","ts_ms":1760000000000,"by":"person","good_ms":null}"#;
        let plain_wire = wire(
            Role::Ask,
            "agentdm-9",
            "x",
            1_760_000_000_000,
            By::Person,
            None,
        );
        assert_eq!(pack(&plain_wire), plain);
        assert_eq!(unpack(plain), Some(plain_wire));
        // A person's ask, as a box sends it.
        let ask = r#"{"kind":"DeepMulti-agent-v1","role":"ask","call":"agentdm-5-1","text":"open Notepad","ts_ms":7,"by":"person","good_ms":600000}"#;
        let ask_wire = wire(
            Role::Ask,
            "agentdm-5-1",
            "open Notepad",
            7,
            By::Person,
            Some(600_000),
        );
        assert_eq!(pack(&ask_wire), ask);
        assert_eq!(unpack(ask), Some(ask_wire));
        // A stop, naming its ask — the field comes last, and only when there
        // is one.
        let stop_json = r#"{"kind":"DeepMulti-agent-v1","role":"stop","call":"agentdm-8-2","text":"","ts_ms":9,"by":"person","good_ms":60000,"for_call":"agentdm-5-1"}"#;
        let stop_wire = Wire {
            for_call: Some("agentdm-5-1".to_owned()),
            ..wire(Role::Stop, "agentdm-8-2", "", 9, By::Person, Some(60_000))
        };
        assert_eq!(pack(&stop_wire), stop_json);
        assert_eq!(unpack(stop_json), Some(stop_wire));
        // The answer a machine writes back (`send_reply`): by a person's,
        // no window of its own — and a newline in the text is JSON's escape.
        let reply = r#"{"kind":"DeepMulti-agent-v1","role":"reply","call":"agentdm-1760000000000-3","text":"done\nall good","ts_ms":1760000000001,"by":"person","good_ms":null}"#;
        let reply_wire = wire(
            Role::Reply,
            "agentdm-1760000000000-3",
            "done\nall good",
            1_760_000_000_001,
            By::Person,
            None,
        );
        assert_eq!(pack(&reply_wire), reply);
        assert_eq!(unpack(reply), Some(reply_wire));
        // By a machine's assistant, as it asks.
        let theirs = r#"{"kind":"DeepMulti-agent-v1","role":"ask","call":"agentdm-1-1","text":"run that","ts_ms":1760000000000,"by":"assistant","good_ms":60000}"#;
        let theirs_wire = wire(
            Role::Ask,
            "agentdm-1-1",
            "run that",
            1_760_000_000_000,
            By::Assistant,
            Some(60_000),
        );
        assert_eq!(pack(&theirs_wire), theirs);
        assert_eq!(unpack(theirs), Some(theirs_wire));
        // Every role, in the website client's own order, reads back whole.
        for role in [Role::Ask, Role::Reply, Role::NotTaken, Role::Stop] {
            let packed = pack(&wire(
                role,
                "agentdm-1-0",
                "run this",
                1_760_000_000_000,
                By::Person,
                None,
            ));
            assert!(
                packed.starts_with("{\"kind\":\"DeepMulti-agent-v1\",\"role\":\""),
                "{packed}"
            );
            let field = |name: &str| packed.find(name).expect("every field is written");
            assert!(
                field("\"kind\"") < field("\"role\"")
                    && field("\"role\"") < field("\"call\"")
                    && field("\"call\"") < field("\"text\"")
                    && field("\"text\"") < field("\"ts_ms\"")
                    && field("\"ts_ms\"") < field("\"by\"")
                    && field("\"by\"") < field("\"good_ms\""),
                "{packed}"
            );
        }
    }

    /// 0.23.0 (the owner: "get the thinking text back to the user so that
    /// we can see progress"): a progress message travels as every direct
    /// message does, under a role of its own, and names the ask it is for
    /// — it answers nothing, so it is never matched to anything. A build
    /// from before knows four roles and no more, and drops it as nothing.
    #[test]
    fn a_progress_message_travels_as_it_was_packed_and_a_build_before_it_drops_it() {
        let asked = "agentdm-1759999999000-7";
        let (text, took) = pack_progress(&[
            crate::agent::ProgressEvent::Started,
            crate::agent::ProgressEvent::Words {
                text: "I'll look at the screen first.".to_owned(),
            },
        ]);
        assert_eq!(took, 2);
        let progress = Wire {
            role: Role::Progress,
            call: asked.to_owned(),
            text,
            ts_ms: 1_760_000_000_000,
            by: By::Person,
            good_ms: None,
            for_call: None,
        };
        assert_eq!(Role::Progress.as_str(), "progress");
        assert!(carries_its_own_id(&progress), "it is no ask, and names one");
        let packed = pack(&progress);
        assert!(
            packed.starts_with("{\"kind\":\"DeepMulti-agent-v1\",\"role\":\"progress\","),
            "{packed}"
        );
        assert!(
            packed.contains(&format!("\"call\":\"{asked}\"")),
            "it names its ask: {packed}"
        );
        assert_eq!(unpack(&packed), Some(progress));
        // The reader of a build from before, over what this build packs: the
        // role's word is not one of its four, so the whole message reads as
        // nothing, before anything is done with it — exactly what this build
        // does with a word it does not know.
        fn before(word: &str) -> Option<&str> {
            matches!(word, ASK | REPLY | NOT_TAKEN | STOP).then_some(word)
        }
        let read: OnTheWire = serde_json::from_str(&packed).expect("the shape is the old one");
        assert_eq!(before(&read.role), None, "not a role it knows");
        assert_eq!(
            Role::from(PROGRESS),
            Some(Role::Progress),
            "this build knows it"
        );
        assert_eq!(Role::from("orders"), None);
        assert_eq!(unpack(&packed.replace(PROGRESS, "orders")), None);
    }

    /// A batch is as many events, in order, as one direct message holds —
    /// always the first, whatever its size — and what does not fit goes in
    /// the next. A text that is not a batch of ours, or holds an event of a
    /// kind this build does not know, shows nothing.
    #[test]
    fn a_batch_is_as_many_events_as_one_message_holds_in_order_and_never_nothing() {
        let words = |n: usize| crate::agent::ProgressEvent::Words {
            text: format!("step {n} "),
        };
        let events: Vec<_> = (0..400).map(words).collect();
        let (first, took) = pack_progress(&events);
        assert!(
            took > 1 && took < events.len(),
            "{took} of {}",
            events.len()
        );
        assert!(first.len() <= PROGRESS_BYTES, "{} bytes", first.len());
        assert!(first.len() <= MAX_TEXT, "one message's text");
        // The rest, and the whole is the same events in the same order.
        let (second, took_again) = pack_progress(&events[took..]);
        assert_eq!(
            unpack_progress(&first).and_then(|a| Some((a, unpack_progress(&second)?))),
            Some((
                events[..took].to_vec(),
                events[took..took + took_again].to_vec()
            ))
        );
        // The first always goes, oversized or not: the sender bounds each
        // one, and a message never leaves with nothing. No sender of this
        // build writes such a one — and the other end takes it as nobody's
        // (below).
        let huge = [crate::agent::ProgressEvent::Words {
            text: "x".repeat(MAX_TEXT * 2),
        }];
        let (text, took) = pack_progress(&huge);
        assert_eq!((took, unpack_progress(&text)), (1, None));
        assert!(text.len() > PROGRESS_BYTES);
        assert_eq!(pack_progress(&[]), ("[]".to_owned(), 0));
        // Never more of them than a receiver takes of one message (a review's
        // finding: both ends dropped such a message whole). A turn that
        // posted a hundred small events in its five seconds goes as 64 and
        // 36 — in order, all of them.
        let starts = |n: u64| ProgressEvent::ToolStart {
            call: n,
            name: "t".to_owned(),
            args: String::new(),
        };
        let hundred: Vec<_> = (0..100).map(starts).collect();
        let (first, took) = pack_progress(&hundred);
        assert_eq!(
            (took, unpack_progress(&first).map(|kept| kept.len())),
            (PROGRESS_EVENTS_MAX, Some(PROGRESS_EVENTS_MAX))
        );
        let (second, took_again) = pack_progress(&hundred[took..]);
        assert_eq!(
            (took_again, unpack_progress(&second)),
            (36, Some(hundred[took..].to_vec()))
        );
        // The case is the turn's own: what it keeps for one message's
        // five seconds (crate::agent) is more than one message carries.
        const {
            assert!(crate::agent::PROGRESS_KEPT > PROGRESS_EVENTS_MAX);
        }
        // Nothing of these is shown.
        for not_ours in ["", "not json", "{}", "[]", "[{\"kind\":\"orders\"}]", "[1]"] {
            assert_eq!(unpack_progress(not_ours), None, "{not_ours}");
        }
    }

    /// 0.23.0: progress is shown only for an ask THIS machine made, to the
    /// chat identity that sends it, and while that ask is still open — and
    /// looking it up forgets nothing, for the answer still takes it. A
    /// machine may send thirty a minute and no more.
    #[test]
    fn progress_is_kept_for_an_ask_this_machine_made_and_the_answer_still_takes_it() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let call = tag("progress-made");
        let (peer, other, key) = ("12D3KooWprogressA", "12D3KooWprogressB", "KEY-PROGRESS");
        remember_made(&call, peer, key);
        let before = STATE.made.lock().unwrap_or_else(|p| p.into_inner()).len();
        assert_eq!(made_for(&call, peer).as_deref(), Some(key));
        assert_eq!(
            STATE.made.lock().unwrap_or_else(|p| p.into_inner()).len(),
            before,
            "looking forgets nothing"
        );
        assert_eq!(
            made_for(&call, other),
            None,
            "an ask made to another identity is nobody's here"
        );
        assert_eq!(made_for(&tag("progress-none"), peer), None);
        // …and the answer still takes what the progress only looked at.
        assert_eq!(take_made(&call, peer).as_deref(), Some(key));
        assert_eq!(
            made_for(&call, peer),
            None,
            "answered: no progress is kept for it now"
        );
        // The rate: its own list, thirty a minute from one machine.
        let machine = "install-progress";
        let now = 1_760_000_000_000u64;
        let mut allowed = 0;
        for _ in 0..PROGRESS_PER_MINUTE + 5 {
            if progress_within_rate(machine, now) {
                allowed += 1;
            }
        }
        assert_eq!(allowed, PROGRESS_PER_MINUTE);
        assert!(
            progress_within_rate("install-another", now),
            "one machine's stream takes none of another's room"
        );
        assert!(
            progress_within_rate(machine, now + PROGRESS_WINDOW_MS + 1),
            "the window moved on"
        );
        // Where it goes: the receiver's arm, before the answer's own; and
        // the sender's way, the answer's, with a browser asked again.
        let code = code_above_the_tests();
        let received = body_of(code, "fn received(");
        assert!(
            received.contains(
                "Role::Progress => progress_arrived(&app, &key, &bucket, &peer, &message),"
            )
        );
        let sent = body_of(code, "fn progress_arrived(");
        assert!(sent.contains("unpack_progress(&message.text)"));
        assert!(sent.contains("events.len() > PROGRESS_EVENTS_MAX"));
        assert!(sent.contains("made_for(&message.call, peer)"));
        assert!(sent.contains("crate::chat::ask_was_made(app, key, &message.call)"));
        assert!(sent.contains("answered_lately(&message.call, peer)"));
        assert!(sent.contains("progress_within_rate(bucket, now_ms())"));
        assert!(
            sent.find("progress_within_rate(bucket, now_ms())").unwrap()
                < sent.find("made_for(&message.call, peer)").unwrap(),
            "the rate before the lookup: a stream to no ask of this machine costs no read of a conversation"
        );
        // Told to the window once, under that one event's name — the name
        // as it is passed (`PROGRESS_EVENT,`), which is not the cap's.
        assert_eq!(
            sent.matches("PROGRESS_EVENT,").count(),
            1,
            "told to the window once"
        );
        assert!(!sent.contains("record_line"), "kept in no conversation");
        let send = body_of(code, "fn send_progress(");
        assert!(send.contains("peer_of_ask(call)"));
        assert!(send.contains("listed_in(&STATE.browser_asks, call)"));
        assert!(send.contains("browser_still_listed(app, &peer)"));
        // By which road, asked BEFORE a single message: over an open
        // connection at the turn's own pace; by mail only to an asker that
        // takes it, one message every fifteen seconds at the most.
        assert!(send.contains("let by_mail = match progress_road(&services, &peer, call, last) {"));
        assert!(send.contains("ProgressRoad::Nowhere => return Went::Dropped,"));
        assert!(
            send.find("progress_road(&services, &peer, call, last)")
                .unwrap()
                < send.find("Ctrl::AgentDm").unwrap(),
            "the road before the first message"
        );
        // By mail: the slot before each message — and only the turn's last
        // batch forces its first two past it.
        assert!(send.contains("if by_mail {"));
        assert!(send.contains("let force = last && forced < PROGRESS_MAIL_LAST;"));
        assert!(send.contains("if !mail_slot_at(call, now_ms(), force) {"));
        // A busy slot before the first message HOLDS the whole batch for the
        // next try (a focused review: it was thrown away, and each message by
        // mail then carried one event); past the first, the rest said what
        // happened then.
        assert!(send.contains("return if sent { Went::Sent } else { Went::Held };"));
        assert!(
            send.find("if !mail_slot_at(call, now_ms(), force)")
                .unwrap()
                < send.find("Ctrl::AgentDm").unwrap(),
            "the slot before each message by mail"
        );
        assert!(send.contains("role: Role::Progress,"));
        assert!(send.contains("wait: PROGRESS_WAIT,"));
        assert!(
            send.contains("ask: None,"),
            "nothing is closed in a conversation when it does not go"
        );
    }

    /// 0.23.0 (two reviews' findings: every progress message that travels
    /// by mail takes TWO items of the asker's mailbox — the invite, then the
    /// frame — and a mailbox keeps but its newest thirty-two, which only the
    /// asker empties): what goes by mail is gated, and spaced. The build's
    /// rule and the slot's are run; where the chat and the list are asked is
    /// read as text (running that needs the app).
    #[test]
    fn progress_goes_by_mail_only_to_an_asker_that_takes_it_and_no_faster_than_a_mailbox_bears() {
        // The build: 0.23.0 reads the role and drains fast while it waits.
        assert!(build_takes_progress(Some("0.23.0")));
        assert!(build_takes_progress(Some("0.23.1")));
        assert!(build_takes_progress(Some("1.0")));
        assert!(
            !build_takes_progress(Some("0.22.1")),
            "the build before drops the role, and drains once a minute"
        );
        assert!(!build_takes_progress(Some("0.22.99")));
        assert!(
            !build_takes_progress(None),
            "no version named: a build from before the orders"
        );
        assert!(!build_takes_progress(Some("not a version")));
        // The slot: one message by mail every fifteen seconds, counted as
        // they come, for that ask alone.
        let call = tag("progress-mail");
        let now = 1_760_000_000_000u64;
        assert!(mail_slot_at(&call, now, false), "the first goes");
        assert!(
            !mail_slot_at(&call, now + 1, false),
            "the next moment does not"
        );
        assert!(!mail_slot_at(
            &call,
            now + PROGRESS_MAIL_EVERY_MS - 1,
            false
        ));
        // The window shuts for its whole length, its last millisecond too
        // (`within_window`'s rule): the next goes a moment after.
        assert!(!mail_slot_at(&call, now + PROGRESS_MAIL_EVERY_MS, false));
        assert!(
            mail_slot_at(&call, now + PROGRESS_MAIL_EVERY_MS + 1, false),
            "fifteen seconds and a moment on"
        );
        // The turn's last batch goes whatever the slot — and is no free
        // ride for what follows: its slot is the same one.
        assert!(mail_slot_at(&call, now + PROGRESS_MAIL_EVERY_MS + 2, true));
        assert!(!mail_slot_at(
            &call,
            now + PROGRESS_MAIL_EVERY_MS + 3,
            false
        ));
        assert!(
            mail_slot_at(&tag("progress-another-mail"), now + 1, false),
            "another ask's slot is its own"
        );
        STATE
            .mailed
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        const {
            assert!(PROGRESS_MAIL_EVERY_MS == 15_000);
            assert!(PROGRESS_MAIL_LAST == 2);
            assert!(PROGRESS_MAIL_SPAN_MS == 120_000);
            // Two minutes of that pace: eight messages, sixteen items of a
            // mailbox of thirty-two, the last batch's two besides.
            assert!(PROGRESS_MAIL_SPAN_MS / PROGRESS_MAIL_EVERY_MS <= 8);
            assert!(ASK_NEW_MS < PROGRESS_MAIL_SPAN_MS);
            // At that pace even a whole minute of a dark asker's mailbox is
            // four messages — eight items of thirty-two, the last batch's
            // two besides.
            assert!(60_000 / PROGRESS_MAIL_EVERY_MS <= 4);
        }
        // Where it is asked: the road is read off the chat first — connected
        // is the whole answer — and by mail off the list, never otherwise.
        let code = code_above_the_tests();
        let road = body_of(code, "fn progress_road(");
        assert!(road.contains("if services.human_chat.is_connected(peer) {"));
        assert!(
            road.find("is_connected(peer)").unwrap()
                < road.find("talker_of_chat(&room, peer)").unwrap(),
            "connected first: nothing by mail is asked of a connected asker"
        );
        assert!(
            road.contains("if ask_is_new(call) || directory.browser_around(peer)"),
            "a browser while its tab is open — or in the ask's first moments (a tab just reopened)"
        );
        assert!(
            road.contains("if !last && !ask_young(call) {"),
            "by mail only while the ask is young — the turn's last batch besides"
        );
        assert!(
            road.find("ask_young(call)").unwrap()
                < road.find("talker_of_chat(&room, peer)").unwrap(),
            "the ask's age before anyone is asked"
        );
        assert!(road.contains("if build_takes_progress(machine.app_version.as_deref())"));
        assert!(road.contains("&& (ask_is_new(call) || directory.peer_online(peer))"));
        assert_eq!(
            road.matches("ProgressRoad::ByMail").count(),
            2,
            "a browser around, a machine on the build heard from: no third way by mail"
        );
        // And the asker's side drains fast only for a machine it is not
        // connected to.
        assert!(body_of(code, "fn asks_outstanding(").contains(".any(|peer| !connected(peer))"));
    }

    /// 0.23.0: whatever a turn posts, one event — as `crate::agent` bounds
    /// it — written as JSON always fits one message's budget. So the first
    /// event of a batch is never one too large to send, and "the first
    /// always goes" never sends what cannot travel. The worst is tried for
    /// real: a control character, which JSON writes as six bytes — the most
    /// a byte can cost — at every cap, with the longest tool number and a
    /// name past its own cut; and four-byte characters, cut on their
    /// boundary. And the other end takes each whole: within the receiver's
    /// own ceiling ([`within_bounds`]). For the worst characters a message
    /// holds little more than one event; for ordinary text, several.
    #[test]
    fn the_largest_event_a_sender_of_this_build_writes_fits_one_message() {
        use crate::agent::AssistantEvent;
        let control = "\u{1}".repeat(9_000);
        let wide = "\u{1F600}".repeat(9_000);
        let words = |text: &str| AssistantEvent::Message {
            role: "assistant".to_owned(),
            content: text.to_owned(),
        };
        let mut largest = 0;
        for event in [
            AssistantEvent::Thinking {
                text: control.clone(),
            },
            AssistantEvent::Thinking { text: wide.clone() },
            words(&control),
            words(&wide),
            AssistantEvent::ToolStart {
                call: u64::MAX,
                name: control.clone(),
                args: control.clone(),
            },
            AssistantEvent::ToolStart {
                call: u64::MAX,
                name: wide.clone(),
                args: wide.clone(),
            },
            AssistantEvent::ToolCall {
                call: u64::MAX,
                name: control,
                args: String::new(),
                summary: "\u{1}".repeat(9_000),
            },
            AssistantEvent::ToolCall {
                call: u64::MAX,
                name: wide,
                args: String::new(),
                summary: "\u{1F600}".repeat(9_000),
            },
        ] {
            let event = crate::agent::progress_of(&event).expect("of the asker's");
            let (text, took) = pack_progress(std::slice::from_ref(&event));
            assert_eq!(took, 1, "the one event goes");
            assert!(
                text.len() <= PROGRESS_BYTES,
                "{} bytes, over the budget of {PROGRESS_BYTES}",
                text.len()
            );
            assert_eq!(
                unpack_progress(&text),
                Some(vec![event]),
                "and the other end takes it whole"
            );
            // And as it travels: a direct message's own JSON escapes the
            // batch once more, and every backslash of it doubles. The first
            // event goes whatever its size — so this is the cap's own
            // promise, not the packer's check.
            let on_the_wire = serde_json::to_string(&text)
                .expect("a String serializes")
                .len();
            assert!(
                on_the_wire <= PROGRESS_BYTES,
                "{on_the_wire} bytes on the wire, over the budget of {PROGRESS_BYTES}"
            );
            largest = largest.max(on_the_wire);
        }
        // Ordinary text — a byte a character — in the same caps: a message
        // holds several.
        let plain = words(&"x".repeat(9_000));
        let plain = crate::agent::progress_of(&plain).expect("of the asker's");
        let plain: Vec<_> = std::iter::repeat_n(plain, 8).collect();
        assert!(
            pack_progress(&plain).1 >= 4,
            "of 8, {} bytes is the largest",
            largest
        );
    }

    /// 0.23.0: the receiver's own ceiling, far over anything a sender of
    /// this build writes — a message past it is not from a machine of this
    /// app, and nothing of it is shown (not its other events either).
    /// Counted in characters, as the sender bounds in bytes.
    #[test]
    fn a_message_past_the_receiver_s_ceiling_is_nobody_s() {
        let words = |text: String| ProgressEvent::Words { text };
        let tool = |name: String, args: String| ProgressEvent::ToolStart {
            call: 7,
            name,
            args,
        };
        let done = |name: String, summary: String| ProgressEvent::ToolDone {
            call: 7,
            name,
            summary,
        };
        let xs = |n: usize| "x".repeat(n);
        for fine in [
            words(xs(PROGRESS_TEXT_MAX)),
            tool(xs(PROGRESS_NAME_MAX), xs(PROGRESS_TEXT_MAX)),
            done(xs(PROGRESS_NAME_MAX), xs(PROGRESS_TEXT_MAX)),
            words("\u{1F600}".repeat(PROGRESS_TEXT_MAX)),
            ProgressEvent::Started,
        ] {
            assert_eq!(
                unpack_progress(&pack_progress(std::slice::from_ref(&fine)).0),
                Some(vec![fine])
            );
        }
        for over in [
            words(xs(PROGRESS_TEXT_MAX + 1)),
            tool(xs(PROGRESS_NAME_MAX + 1), xs(0)),
            tool(xs(0), xs(PROGRESS_TEXT_MAX + 1)),
            done(xs(PROGRESS_NAME_MAX + 1), xs(0)),
            done(xs(0), xs(PROGRESS_TEXT_MAX + 1)),
            words("\u{1F600}".repeat(PROGRESS_TEXT_MAX + 1)),
        ] {
            assert_eq!(
                unpack_progress(&pack_progress(std::slice::from_ref(&over)).0),
                None,
                "{over:?}"
            );
            // One past the ceiling spoils the whole message — written as
            // one message, whatever its size on the wire.
            let one = serde_json::to_string(&over).expect("serializes");
            assert_eq!(
                unpack_progress(&format!("[{{\"kind\":\"started\"}},{one}]")),
                None,
                "{over:?}"
            );
        }
        // Far over what a sender of this build writes: 1,000 bytes of text
        // and its line about the cut, 120 bytes of a tool's name.
        const {
            assert!(PROGRESS_TEXT_MAX >= 2_000 && PROGRESS_NAME_MAX >= 200);
        }
    }

    /// 0.23.0: while this machine waits for the answer to an ask it made to
    /// a machine it is NOT connected to, its chat node drains the site's
    /// mailbox fast (asked through [`asks_outstanding`]; `crate::human_chat`
    /// hands it the answer): the machine that was asked mails its progress
    /// then, each message two items of a mailbox that keeps but its newest
    /// thirty-two. Connected, nothing is mailed and the drain keeps its slow
    /// pace. With no ask of this machine outstanding — none made, its answer
    /// come, or ten minutes past — it is not so either way.
    #[test]
    fn the_mailbox_is_drained_fast_while_an_ask_of_this_machine_is_outstanding() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        STATE.made.lock().unwrap_or_else(|p| p.into_inner()).clear();
        let apart = |_: &str| false;
        let together = |peer: &str| peer == "12D3KooWprogressA";
        assert!(
            !asks_outstanding(apart),
            "nothing asked: nothing waited for"
        );
        let call = tag("progress-outstanding");
        remember_made(&call, "12D3KooWprogressA", "KEY-OUTSTANDING");
        assert!(
            asks_outstanding(apart),
            "an ask is outstanding at a machine this one is not connected to"
        );
        assert!(
            !asks_outstanding(together),
            "connected: the progress comes straight, and the drain keeps its slow pace"
        );
        assert_eq!(
            take_made(&call, "12D3KooWprogressA").as_deref(),
            Some("KEY-OUTSTANDING")
        );
        assert!(!asks_outstanding(apart), "the answer took it");
        STATE
            .made
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .push_back(Made {
                call: tag("progress-stale"),
                peer: "12D3KooWprogressA".to_owned(),
                key: "KEY-STALE".to_owned(),
                sent_at: now_ms() - OUTSTANDING_MS - 1,
            });
        assert!(
            !asks_outstanding(apart),
            "an ask ten minutes old is nobody's wait"
        );
        STATE.made.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }

    /// 0.23.0 (a review's finding: the last of an ask's progress could be
    /// thrown away): the answer and that last travel the same road
    /// microseconds apart, each on a task of its own, and which is handled
    /// first here is not ordered. So an answer remembers the ask for a
    /// moment, and progress to it — from the identity that asked, and for
    /// that moment only — is still taken. Where it is asked is read as
    /// text: running that needs the app.
    #[test]
    fn progress_that_comes_right_after_its_answer_is_still_taken() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        let call = tag("progress-answered");
        let (peer, other) = ("12D3KooWprogressA", "12D3KooWprogressB");
        STATE
            .answered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        assert!(
            !answered_lately(&call, peer),
            "nothing answered: nothing is taken late"
        );
        note_answered(&call, peer);
        assert!(answered_lately(&call, peer), "just answered");
        assert!(
            !answered_lately(&call, other),
            "another identity's progress is nobody's, late or not"
        );
        assert!(!answered_lately(&tag("progress-never"), peer));
        STATE
            .answered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .back_mut()
            .expect("one is kept")
            .2 = now_ms() - ANSWERED_GRACE_MS - 1;
        assert!(
            !answered_lately(&call, peer),
            "a moment, no more: to an ask answered long ago, progress is nobody's — as a second answer is"
        );
        // Kept bounded: thirty-two answered asks, the oldest giving way.
        for _ in 0..ANSWERED_KEPT + 5 {
            note_answered(&tag("progress-many"), peer);
        }
        assert_eq!(
            STATE
                .answered
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .len(),
            ANSWERED_KEPT
        );
        STATE
            .answered
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        // Where: the answer's arm remembers, and the progress's arm asks.
        let code = code_above_the_tests();
        let answer = code
            .split_once("Role::Reply | Role::NotTaken => {")
            .expect("the answer's arm")
            .1;
        let answer = answer
            .split_once("Role::Ask => {")
            .expect("the ask's arm")
            .0;
        assert!(answer.contains("note_answered(&message.call, &peer);"));
        assert!(
            answer.find("note_answered(&message.call, &peer);").unwrap()
                < answer.find("crate::chat::record_line(").unwrap(),
            "remembered before the answer's line is written"
        );
        assert_eq!(
            code.matches("note_answered(").count(),
            2,
            "its own definition and the answer's arm — nowhere else"
        );
        assert!(
            body_of(code, "fn progress_arrived(")
                .contains(".or_else(|| answered_lately(&message.call, peer)"),
            "the progress's arm asks last of all: an open ask is better than a just-answered one"
        );
    }

    /// 0.23.0 (a review's finding: a computer that came online and asked at
    /// once got no progress for its first minute): the account's list, read
    /// up to a minute ago, may still say the asker is off. For the ask's
    /// first moments the ask itself vouches for it — by mail, where the list
    /// is asked, and at a pace that fills no mailbox — then not, and the
    /// list's word stands.
    #[test]
    fn an_ask_vouches_for_its_asker_for_its_first_moments() {
        let _one = ONE_AT_A_TIME.lock().unwrap_or_else(|p| p.into_inner());
        STATE
            .arrived
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
        let call = tag("progress-new");
        assert!(!ask_is_new(&call), "no ask arrived: no word");
        assert_eq!(
            admit("install-progress-new", "12D3KooWprogressA", &call, now_ms()),
            Admission::Take
        );
        assert!(ask_is_new(&call), "it just arrived");
        assert!(!ask_is_new(&tag("progress-none")));
        STATE
            .arrived
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .back_mut()
            .expect("one is kept")
            .1 = now_ms() - ASK_NEW_MS - 1;
        assert!(
            !ask_is_new(&call),
            "its moments past, the list's word stands"
        );
        // …and younger than the mail's span it still is: its progress goes by
        // mail for two minutes, its last batch besides; then not.
        assert!(ask_young(&call), "twenty seconds in: young");
        STATE
            .arrived
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .back_mut()
            .expect("one is kept")
            .1 = now_ms() - PROGRESS_MAIL_SPAN_MS - 1;
        assert!(
            !ask_young(&call),
            "two minutes past: nothing more by mail until the last batch"
        );
        const {
            assert!(
                ASK_NEW_MS < 2 * PROGRESS_MAIL_EVERY_MS,
                "no more than TWO messages go by mail under the ask's own word"
            );
        }
        STATE
            .arrived
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clear();
    }

    /// 0.22.0 (the website client): a browser is never the target of an ask
    /// or a stop. Nothing this machine SENDS goes to one: an ask from a
    /// person's box, the assistant's own ask, a stop, the stop of all one's
    /// tasks — each goes through the machines' own lookup before anything
    /// goes out, and the assistant's list of who may be asked is the
    /// machines'; none of them names a browser's. And an ask that ARRIVES
    /// from a browser is a person's, whatever it says. (Read as text:
    /// running them needs the app.)
    #[test]
    fn no_ask_or_stop_of_this_machine_names_a_browser() {
        let code = code_above_the_tests();
        for (opening, lookup) in [
            ("fn prepare_ask(", "machine_by_key("),
            ("fn send_stop(", "machine_by_key("),
            ("fn stop_tasks_of(", "machine_by_key("),
            ("fn address_book(", "room_machines()"),
        ] {
            let body = body_of(code, opening);
            assert!(
                body.contains(lookup),
                "{opening}: the machines' own lookup, {lookup}"
            );
            for never in [
                "browser_by_key",
                "browser_of_chat",
                "browser_listed",
                "talker_of_chat",
                "talker_of_key",
                "browsers()",
            ] {
                assert!(
                    !body.contains(never),
                    "{opening} must not name {never}: a browser is never asked, never stopped"
                );
            }
        }
        // The arrival: one rule for who talks, the browser's ask read as a
        // person's, its key its bucket, and the ask remembered as a
        // browser's — before any answer could go out for it.
        let received = body_of(code, "fn received(");
        assert!(received.contains(".talker_of_chat(&room, &peer)"));
        assert!(received.contains("let by = if from_a_browser {"));
        assert!(received.contains("push_bounded(&STATE.browser_asks, &message.call, &peer);"));
        assert!(
            received.find("push_bounded(&STATE.browser_asks").unwrap()
                < received.find("send_not_taken_reply(").unwrap()
                && received.find("push_bounded(&STATE.browser_asks").unwrap()
                    < received.find(".deliver_room_ask(").unwrap(),
            "remembered as a browser's before any answer goes out for it"
        );
        // The reply leg asks the list again for a browser's ask, and only
        // for one (0.23.0: the lookup is one step, `browser_still_listed`,
        // which the progress before an answer reads the same way).
        let reply = body_of(code, "fn send_reply(");
        assert!(reply.contains("take_from(&STATE.browser_asks, call).is_some()"));
        assert!(reply.contains("browser_still_listed(app, &peer)"));
        let listed = body_of(code, "fn browser_still_listed(");
        assert!(listed.contains(".browser_of_chat(&room, peer).is_some()"));
    }
}
