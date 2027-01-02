//! Account directory (ADR-013 P2): the website account's machine list,
//! polled from the tracker (`GET /api/v1/account/directory`, machine-
//! signed like the heartbeat) by the swarm heartbeat thread. Replaces the
//! ADR-010 circle directory as the rail's discovery source: the rows are
//! connectable WITHOUT a pairing-code exchange because the controller
//! stamps an Ed25519 account proof on `connect_request` and the host
//! checks the installation against THIS cache before trusting it.
//!
//! Latest-wins cache, never queue-shaped (the circle directory's
//! discipline): one snapshot under a lock, refreshed every poll tick, read
//! by the rail command and the consent verification path. No secrets —
//! the session bearer stays in the credstore/heartbeat thread.
//!
//! 0.22.0 (the website client): beside the machines, the account's
//! BROWSERS — the owner signed in on the website, each a chat identity
//! its session lists with a proof that it holds the identity's own key.
//! A browser is a private-chat partner of this computer and never a
//! machine: it is in a list of its own ([`AccountBrowserDto`]), in no
//! machines list, and no ask or stop goes to it. Every gate that used to
//! ask for a machine alone now asks who may talk
//! ([`AccountDirectory::talker_of_chat`]).

use std::collections::HashMap;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;

/// One machine of the account, as the tracker reports it. Field names
/// avoid the IPC surface's forbidden substrings (walked by the
/// ipc_surface test).
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct AccountMachineDto {
    pub installation_id: String,
    /// The owner-set (or heartbeat auto-filled) label; null while unnamed.
    pub label: Option<String>,
    pub last_seen_at_ms: Option<u64>,
    /// The machine's signaling mailbox id (16 hex) when it shares one —
    /// the rail's connect key. Null = online-but-not-controllable; since
    /// ADR-019 step 4 such a machine is still in the list, with its agent:
    /// it is then addressed by its installation id ([`Self::key`]).
    pub signaling_device_id: Option<String>,
    /// True for this machine's own row.
    pub is_self: bool,
    /// ADR-019 (2026-11-30): the room the account server says this machine
    /// is in — the server scopes the whole list to the caller's room, so
    /// every row names the same one. Kept here for the chat's join gate
    /// ([`AccountDirectory::room`]); never sent to the window.
    #[serde(skip)]
    pub room_id: Option<String>,
    /// ADR-019 step 3: the identity of this machine's chat node (a libp2p
    /// peer id) as its heartbeat published it, and that identity's own
    /// signature over the machine's installation id — what proves the
    /// machine owns the identity. None until it did. Kept for the talk
    /// with a machine's agent ([`AccountDirectory::machine_of_chat`]); never
    /// sent to the window.
    #[serde(skip)]
    pub chat_peer_id: Option<String>,
    #[serde(skip)]
    pub chat_peer_proof: Option<String>,
    /// ADR-026: the app version this machine's heartbeat last named. None
    /// until it did (a machine on a build from before the orders).
    pub app_version: Option<String>,
    /// ADR-026: the last update order for this machine — None until one was
    /// made. It waits while [`MachineUpdateOrderDto::taken_at_ms`] is None:
    /// the machine it is for reads it off its own row and acts on it.
    pub update_order: Option<MachineUpdateOrderDto>,
}

/// An update order for one machine of the account (ADR-026), as the account
/// server keeps it: who ordered it, when, and the version they had seen —
/// shown, never used — then the machine's own words on it.
#[derive(Debug, Clone, serde::Serialize, PartialEq, Eq)]
pub struct MachineUpdateOrderDto {
    /// Unix time in milliseconds.
    pub ordered_at_ms: u64,
    /// The ordering machine's installation id.
    pub ordered_by: String,
    /// The version the ordering machine had seen. None when it said none.
    pub version: Option<String>,
    /// When the machine said it took the order; None while it waits.
    pub taken_at_ms: Option<u64>,
    /// The machine's last word: taken | downloading | installing | done |
    /// failed | current. None until it said one.
    pub state: Option<String>,
    /// The version it reached, or why it stopped: that machine's own text.
    pub note: Option<String>,
    /// Unix time in milliseconds; None until it said one.
    pub reported_at_ms: Option<u64>,
}

impl MachineUpdateOrderDto {
    /// Waiting for the machine it is for. An order no word was said of
    /// waits while it was never taken. One left at "taken" or "downloading"
    /// waits again: the app may have been closed behind that word, and its
    /// memory of the order went with it — the machine takes it again and
    /// goes on from where its updater is (while the app lives, the same
    /// order starts nothing twice). Any other word ends it: by "installing"
    /// the install is the scheduler's, and an answer is an answer.
    pub fn waiting(&self) -> bool {
        match self.state.as_deref() {
            None => self.taken_at_ms.is_none(),
            Some("taken" | "downloading") => true,
            Some(_) => false,
        }
    }
}

/// What a browser's chat identity signs to show it holds its own key
/// (0.22.0, tracker migration 0018): this, then its peer id, the room it
/// registered for and the moment of the proof — the sibling of a machine's
/// [`crate::agent_dm`] `OWNERSHIP` line. The proof binds the identity, not
/// an account: the account server checked it when the browser registered.
const BROWSER_OWNERSHIP: &[u8] = b"DeepMulti-browser-own-v1|";

/// How lately a browser's `seen_at` must have ADVANCED for the browser to
/// be around (0.22.0) — the site mailbox is read every five seconds while
/// one is. An open tab re-reads its session every half minute and the
/// server stamps it at most once a minute, so an open tab keeps advancing
/// and a closed one stops inside about a minute.
const BROWSER_AROUND_WINDOW: Duration = Duration::from_secs(3 * 60);

/// How old the account's browser list may be and still admit a browser
/// (0.22.0), by this computer's own clock from the moment the list was
/// READ. A transport blip keeps the last snapshot, and for machines that
/// is right — but a browser is seated by a JOIN, which a list that no
/// longer names it must refuse, so a list nobody could re-read for this
/// long says nothing. Browsers only: machines keep the snapshot.
const BROWSER_LIST_MAX_AGE: Duration = Duration::from_secs(10 * 60);

/// How lately the account server must have heard from a machine for it to
/// count as on (0.22.0): the rail's own rule for the online sign — two
/// heartbeats and one read of the list, which carries the stamp and is read
/// every sixty seconds (the agent's figure, `ACCOUNT_ONLINE_WINDOW_MS`, is
/// the same number for the same reason).
const ONLINE_WINDOW_MS: u64 = 150_000;

/// [`AccountDirectory::any_browser_around`]'s rule, as a function: is one
/// whose `seen_at` last grew at `advanced_at` around at `now`?
fn around_since(advanced_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(advanced_at) <= BROWSER_AROUND_WINDOW
}

/// How far apart this computer's clock and the server's may be for a
/// browser's FIRST listing to count by its stamp
/// ([`first_listing_is_fresh`]) — generous on purpose. A computer whose
/// clock is further out than that starts its fast drains later (the first
/// growth still counts, by its own clock alone), never wrongly for good.
const BROWSER_FRESH_TOLERANCE: Duration = Duration::from_secs(15 * 60);

/// [`Snapshot::set_browsers`]'s rule for a FIRST listing, as a function: is
/// the server's stamp `seen_at_ms` fresh at `now_ms`, this computer's wall
/// clock — inside the around window, give or take
/// [`BROWSER_FRESH_TOLERANCE`]? No stamp is not fresh. The one place the two
/// clocks are compared, and for this only: a browser whose tab closed days
/// ago stays listed as long as its sign-in stands (fourteen days), and must
/// not open three minutes of fast drains at every start of every computer
/// (a review's finding, 2026-12-27).
fn first_listing_is_fresh(seen_at_ms: Option<u64>, now_ms: u64) -> bool {
    let fresh_for = u64::try_from(BROWSER_AROUND_WINDOW.as_millis()).unwrap_or(u64::MAX)
        + u64::try_from(BROWSER_FRESH_TOLERANCE.as_millis()).unwrap_or(u64::MAX);
    seen_at_ms.is_some_and(|seen| now_ms.abs_diff(seen) <= fresh_for)
}

/// [`AccountDirectory::peer_online`]'s rule, as a function: was a machine
/// last heard from at `last_seen_at_ms` (the server's stamp) inside
/// [`ONLINE_WINDOW_MS`] of `now_ms`? No stamp is not "off".
fn heard_lately(last_seen_at_ms: Option<u64>, now_ms: u64) -> bool {
    last_seen_at_ms.is_none_or(|seen| now_ms.saturating_sub(seen) < ONLINE_WINDOW_MS)
}

/// Does the chat identity `peer` hold its own key — for a BROWSER of the
/// account? Only if `proof` is the key the peer id names signing its peer
/// id, `room` and `proof_ts_ms`, base64 URL-safe and unpadded (86
/// characters: the alphabet the browser client and the account server's
/// schema take — a machine's proof is the padded standard one).
pub(crate) fn browser_owns(peer: &str, room: &str, proof_ts_ms: u64, proof: &str) -> bool {
    URL_SAFE_NO_PAD
        .decode(proof)
        .ok()
        .filter(|sig| sig.len() == 64)
        .is_some_and(|sig| {
            let mut message = BROWSER_OWNERSHIP.to_vec();
            message.extend_from_slice(format!("{peer}|{room}|{proof_ts_ms}").as_bytes());
            onlyhumans_core::identity::Identity::proves(peer, &message, &sig)
        })
}

/// One browser of the account — the owner signed in on the website
/// (0.22.0, the website client) — as the tracker reports it in the
/// directory's `browsers`. A private-chat partner of this computer and
/// never a machine: it is in no machines list, and no ask or stop goes to
/// it. The proof fields follow the machines' and never cross IPC.
#[derive(Debug, Clone, serde::Serialize, PartialEq)]
pub struct AccountBrowserDto {
    /// Its chat identity (a libp2p peer id): what addresses it, everywhere.
    pub peer: String,
    /// The directory's own name for it — "<user> (browser)".
    pub name: String,
    /// When the website last saw the tab (Unix ms); None until it ever did.
    pub seen_at_ms: Option<u64>,
    /// The room it registered for — in a list of another room it is
    /// nobody's ([`AccountDirectory::browser_of_chat`]). Kept for the
    /// gates; never sent to the window.
    #[serde(skip)]
    pub room_id: Option<String>,
    /// Its proof that it holds the identity's key: the moment the proof
    /// names (Unix ms), and its signature over that moment with the peer
    /// id and the room ([`browser_owns`]). Kept for the gates; never sent
    /// to the window. (The directory's `publicKeyB64` is not kept: the
    /// peer id names the key, and the proof is checked against that.)
    #[serde(skip)]
    pub proof_ts_ms: Option<u64>,
    #[serde(skip)]
    pub proof_sig_b64: Option<String>,
}

impl AccountBrowserDto {
    /// The key of a browser — its peer id in lower case: what its
    /// conversation is kept under (as [`crate::chat`] names a file), what
    /// the window's pane is keyed by, and what it is known by here.
    pub fn key(&self) -> String {
        self.peer.to_lowercase()
    }

    /// Whether `key` addresses this browser: its peer id, in any case of
    /// letter (the window sends the directory's spelling; a conversation
    /// is kept in lower case).
    fn is_key(&self, key: &str) -> bool {
        self.peer.eq_ignore_ascii_case(key)
    }

    /// Whether this row's chat identity is the browser's own — the key
    /// the peer id names signed its peer id, THIS room and the moment
    /// ([`browser_owns`]; `agent_dm::owns` is the machines' rule). A row
    /// of another room, or with no proof, proves nothing here.
    fn proves_its_chat_identity(&self, room: &str) -> bool {
        self.room_id.as_deref() == Some(room)
            && self
                .proof_ts_ms
                .zip(self.proof_sig_b64.as_deref())
                .is_some_and(|(at, proof)| browser_owns(&self.peer, room, at, proof))
    }
}

/// Who may talk to this machine in a direct message, by chat identity
/// (0.22.0): a machine of this room, or a browser the account's list
/// names — each only while it proves the identity is its own
/// ([`AccountDirectory::talker_of_chat`]).
#[derive(Debug, Clone, PartialEq)]
pub enum Talker {
    Machine(AccountMachineDto),
    Browser(AccountBrowserDto),
}

/// The directory's name for a browser without its " (browser)" — exactly
/// that suffix, and only at the end (the rail's own rule, MachinesRail
/// `withoutBrowserSuffix`).
fn without_browser_suffix(name: &str) -> &str {
    name.strip_suffix(" (browser)").unwrap_or(name)
}

impl Talker {
    /// What the one who talks is known by here — the machine's own key, or
    /// a browser's: its conversation is kept under it.
    pub fn key(&self) -> String {
        match self {
            Self::Machine(machine) => machine.key(),
            Self::Browser(browser) => browser.key(),
        }
    }

    /// Its name as the directory has it: the machine's label, or the
    /// browser's name. A browser always has one; a machine may be unnamed.
    pub fn name(&self) -> Option<&str> {
        match self {
            Self::Machine(machine) => machine.label.as_deref(),
            Self::Browser(browser) => Some(browser.name.as_str()),
        }
    }
}

/// One read of the directory: the rows, and the room they belong to.
#[derive(Default)]
struct Snapshot {
    machines: Vec<AccountMachineDto>,
    room: Option<String>,
    /// The account's browsers as the last answer that could be read named
    /// them (0.22.0). One the server said it could NOT read keeps the list
    /// it had ([`AccountDirectory::update_machines`]).
    browsers: Vec<AccountBrowserDto>,
    /// When that list was last read, by this computer's own clock: past
    /// [`BROWSER_LIST_MAX_AGE`] it admits nobody.
    browsers_at: Option<Instant>,
    /// Per listed browser, when its `seen_at` last grew: the value this
    /// machine saw then, and the moment it saw it grow. The FIRST listing
    /// counts as a growth while its stamp is fresh by this machine's own
    /// clock ([`first_listing_is_fresh`]) — a browser just listed is
    /// around; one listed with an old stamp is not, until its stamp grows.
    seen: HashMap<String, Seen>,
    /// The browsers the last read or clear took OFF the list, each once —
    /// for the heartbeat to put out of the chat node
    /// ([`AccountDirectory::take_evicted`]).
    evicted: Vec<String>,
}

/// A browser's `seen_at` as this machine last saw it grow, and when. No
/// `advanced_at`: listed, and not seen to grow yet — a first listing whose
/// stamp was not fresh ([`first_listing_is_fresh`]).
struct Seen {
    seen_at: Option<u64>,
    advanced_at: Option<Instant>,
}

impl AccountMachineDto {
    /// ADR-026: the update order waiting for this machine — one made and
    /// not yet taken, or one left at a word the app may have died behind
    /// ([`MachineUpdateOrderDto::waiting`]). None once it is installing or
    /// answered: the scheduler has it by then, and an answer is an answer.
    pub fn waiting_order(&self) -> Option<&MachineUpdateOrderDto> {
        self.update_order.as_ref().filter(|order| order.waiting())
    }
    /// ADR-019 step 4: the key of a machine — what addresses it, and what
    /// its conversation is stored under. Its device code while it shares
    /// one; a machine that shares no screen is addressed by its
    /// installation id (44 base58 characters — never equal to a 16-hex
    /// code). The installation id keeps its case: a key is compared with
    /// it exactly, or through [`AccountDirectory::machine_by_key`].
    pub fn key(&self) -> String {
        self.signaling_device_id
            .clone()
            .unwrap_or_else(|| self.installation_id.clone())
    }

    /// ADR-019 step 4 (a review finding): whether the tools may address this
    /// machine at all. Its device code, when it lists a real one; and
    /// otherwise its installation id — only while that names a conversation
    /// the startup sweep KEEPS ([`crate::chat::is_installation_stem`], the
    /// second half of the one rule for both: a review of step 4 found two,
    /// and under them a machine the tools could address lost its talk at
    /// every start). An id shaped like a device code is not one (a security
    /// review of step 4: the first rule here took it). The id
    /// is the machine's own word to the account server: one shaped otherwise
    /// would name that file only in part (two machines could come to share a
    /// conversation), and stands in the assistant's prompt and the window.
    pub fn addressable(&self) -> bool {
        match &self.signaling_device_id {
            Some(code) => crate::store::is_machine_code(code),
            None => Self::usable_id(&self.installation_id),
        }
    }

    fn usable_id(id: &str) -> bool {
        crate::chat::is_installation_stem(id.trim().to_lowercase().as_str())
    }

    /// Whether `key` addresses this machine: its device code, in any case
    /// of letter, or — a machine that shares no code — its installation id.
    /// A key may be typed in any case, so that is compared without regard
    /// to it; [`AccountDirectory::machine_by_key`] then answers the
    /// machine's own spelling, and two machines that differ only in case
    /// are nobody's.
    fn is_key(&self, key: &str) -> bool {
        match &self.signaling_device_id {
            Some(code) => code.eq_ignore_ascii_case(key),
            None => self.installation_id.eq_ignore_ascii_case(key),
        }
    }

    /// ADR-019 step 3: whether this row's chat identity is the machine's own —
    /// the identity's signature over its installation id verifies, by the key
    /// the peer id names.
    fn proves_its_chat_identity(&self) -> bool {
        self.chat_peer_id
            .as_deref()
            .zip(self.chat_peer_proof.as_deref())
            .is_some_and(|(peer, proof)| crate::agent_dm::owns(peer, &self.installation_id, proof))
    }
}

impl Snapshot {
    /// The machines as a read named them ([`AccountDirectory::update`]).
    fn set_machines(&mut self, own_installation_id: &str, mut rows: Vec<AccountMachineDto>) {
        let room = rows.iter().find_map(|m| m.room_id.clone());
        for row in &mut rows {
            row.is_self = row.installation_id == own_installation_id;
        }
        self.machines = rows;
        self.room = room;
    }

    /// The browsers as a read that COULD be read named them: the list
    /// replaces the one before, the clock of its age starts again, and
    /// what went off the list is remembered for the node
    /// ([`Self::evicted`]).
    fn set_browsers(&mut self, browsers: Vec<AccountBrowserDto>, now: Instant, now_ms: u64) {
        self.evicted.extend(
            self.browsers
                .iter()
                .map(|browser| browser.peer.clone())
                .filter(|peer| !browsers.iter().any(|browser| &browser.peer == peer)),
        );
        self.evicted.sort_unstable();
        self.evicted.dedup();
        self.browsers = browsers;
        self.browsers_at = Some(now);
        // Who is around is asked only of who is listed: a browser that went
        // off the list is forgotten, and its next listing is a first one.
        self.seen
            .retain(|peer, _| self.browsers.iter().any(|browser| &browser.peer == peer));
        for browser in &self.browsers {
            match self.seen.get_mut(&browser.peer) {
                None => {
                    self.seen.insert(
                        browser.peer.clone(),
                        Seen {
                            seen_at: browser.seen_at_ms,
                            // The first listing is a growth while its stamp is
                            // fresh ([`first_listing_is_fresh`]); one that is
                            // not is around from its first real growth.
                            advanced_at: first_listing_is_fresh(browser.seen_at_ms, now_ms)
                                .then_some(now),
                        },
                    );
                }
                // Only a value that GREW counts: the same stamp again is
                // the same sighting, and a lesser one (or none) is no
                // sighting at all — never a reason to keep a tab around.
                Some(seen) if browser.seen_at_ms > seen.seen_at => {
                    seen.seen_at = browser.seen_at_ms;
                    seen.advanced_at = Some(now);
                }
                Some(_) => {}
            }
        }
    }

    /// Whether the browser list is young enough to admit anybody.
    fn browsers_admitted(&self, now: Instant) -> bool {
        self.browsers_at
            .is_some_and(|at| now.saturating_duration_since(at) <= BROWSER_LIST_MAX_AGE)
    }

    /// The browser of `room` whose proven chat identity is `peer`
    /// ([`AccountBrowserDto::proves_its_chat_identity`]) — the one browser
    /// that proves it; nobody's while nobody does or two do.
    fn browser_of_chat(&self, room: &str, peer: &str) -> Option<&AccountBrowserDto> {
        if self.room.as_deref() != Some(room) {
            return None;
        }
        let mut found: Option<&AccountBrowserDto> = None;
        for browser in self
            .browsers
            .iter()
            .filter(|browser| browser.peer == peer && browser.proves_its_chat_identity(room))
        {
            if found.is_some() {
                return None; // two browsers prove one identity: nobody's
            }
            found = Some(browser);
        }
        found
    }

    /// The machine of `room` whose proven chat identity is `peer`
    /// ([`AccountDirectory::machine_of_chat`]'s rule, as the list holds it).
    fn machine_of_chat(&self, room: &str, peer: &str) -> Option<&AccountMachineDto> {
        if self.room.as_deref() != Some(room) {
            return None;
        }
        let mut found: Option<&AccountMachineDto> = None;
        for machine in self
            .machines
            .iter()
            .filter(|m| !m.is_self && m.chat_peer_id.as_deref() == Some(peer))
            .filter(|m| m.addressable())
        {
            if !machine.proves_its_chat_identity() {
                continue; // a claim that does not prove itself is not a claim
            }
            if found.is_some() {
                return None; // two machines prove one identity: nobody's
            }
            found = Some(machine);
        }
        found
    }

    /// The machine `key` addresses, as [`AccountDirectory::machine_by_key`]
    /// says of it.
    fn machine_by_key(&self, key: &str) -> Option<&AccountMachineDto> {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        let mut found = self
            .machines
            .iter()
            .filter(|m| !m.is_self && m.addressable() && m.is_key(key));
        let machine = found.next()?;
        found.next().is_none().then_some(machine)
    }

    /// The browser `key` addresses, as [`AccountDirectory::browser_by_key`]
    /// says of it.
    fn browser_by_key(&self, key: &str) -> Option<&AccountBrowserDto> {
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        let mut found = self.browsers.iter().filter(|browser| browser.is_key(key));
        let browser = found.next()?;
        found.next().is_none().then_some(browser)
    }
}

/// Latest-wins snapshot of the account's machines — and, beside them, its
/// browsers (0.22.0).
pub struct AccountDirectory {
    snapshot: Mutex<Snapshot>,
    /// Whether the account's list was READ since it was last cleared
    /// ([`Self::clear`]) — by the server's own answer, whoever it named.
    /// The chat node is asked about its members only after a read (0.22.0):
    /// a list nobody read yet names nobody, and would put everybody out.
    read_since_clear: AtomicBool,
    /// This computer's own monotonic clock, the one the browser rules go
    /// by — all but one ([`first_listing_is_fresh`]), never a comparison of
    /// its clock with the server's. Its own thing so a test can turn it.
    clock: Clock,
    /// This computer's wall clock in milliseconds, for that one rule.
    wall_ms: WallClock,
}

type Clock = std::sync::Arc<dyn Fn() -> Instant + Send + Sync>;
type WallClock = std::sync::Arc<dyn Fn() -> u64 + Send + Sync>;

impl Default for AccountDirectory {
    fn default() -> Self {
        Self {
            snapshot: Mutex::new(Snapshot::default()),
            read_since_clear: AtomicBool::new(false),
            clock: std::sync::Arc::new(Instant::now),
            wall_ms: std::sync::Arc::new(crate::chat::now_ms),
        }
    }
}

impl AccountDirectory {
    /// Replace the snapshot (poller only). `own_installation_id` marks the
    /// self row for the rail. The room is the server's word from the rows
    /// ([`AccountMachineDto::room_id`]); an empty list is in no room.
    /// `browsers` is the account's browsers as the server's answer named
    /// them (0.22.0): the list REPLACES the one before, however small —
    /// and none at all is a real answer too.
    pub fn update(
        &self,
        own_installation_id: &str,
        rows: Vec<AccountMachineDto>,
        browsers: Vec<AccountBrowserDto>,
    ) {
        let now = (self.clock)();
        let now_ms = (self.wall_ms)();
        let mut snapshot = self.snapshot.lock().expect("account directory");
        snapshot.set_machines(own_installation_id, rows);
        snapshot.set_browsers(browsers, now, now_ms);
        drop(snapshot);
        self.read_since_clear.store(true, Ordering::SeqCst);
    }

    /// The machines as [`Self::update`] reads them, and the browsers KEPT
    /// as they were (poller only): the account server said it could not
    /// read its browser list, which is not "every browser signed out" —
    /// one failed read must not put them out of the room, for a browser
    /// that is put out cannot seat itself again. The list keeps the age it
    /// had: [`BROWSER_LIST_MAX_AGE`] after it was truly read, it admits
    /// nobody, as any stale list.
    pub fn update_machines(&self, own_installation_id: &str, rows: Vec<AccountMachineDto>) {
        let mut snapshot = self.snapshot.lock().expect("account directory");
        snapshot.set_machines(own_installation_id, rows);
        drop(snapshot);
        self.read_since_clear.store(true, Ordering::SeqCst);
    }

    /// Whether the account's list was read since it was last cleared
    /// (0.22.0) — by the server's own answer, whoever it named, even nobody.
    /// For the tests only: the chat node is asked about its members by
    /// [`Self::browsers_admitted`] (a list young enough to name a browser
    /// was read), and nothing in the app reads this any more.
    #[cfg(test)]
    pub fn read_since_clear(&self) -> bool {
        self.read_since_clear.load(Ordering::SeqCst)
    }

    /// Whether the browser list is young enough to admit anybody (0.22.0):
    /// read from the account server within [`BROWSER_LIST_MAX_AGE`] by this
    /// computer's own clock — the one rule every gate asks before it names
    /// a browser ([`Self::browser_of_chat`], [`Self::talker_of_chat`]).
    /// False until a list was read, and for one that an answer could not
    /// read and so KEPT ([`Self::update_machines`]): kept is not re-read.
    /// Asked of the list before the chat node puts members out of the room
    /// ([`crate::human_chat::the_list_speaks_of`]): past this age a list
    /// names no browser — though it still names the machines — so asked off
    /// it, the node put out every browser of the room (a review's finding).
    pub fn browsers_admitted(&self) -> bool {
        self.snapshot
            .lock()
            .expect("account directory")
            .browsers_admitted((self.clock)())
    }

    /// Current rows (the rail command).
    pub fn machines(&self) -> Vec<AccountMachineDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .machines
            .clone()
    }

    /// The account's browsers as the last answer that could be read named
    /// them (the rail command and its event, 0.22.0) — the list as it is
    /// kept, whether or not it still admits anybody
    /// ([`Self::browser_of_chat`]): what the window shows is what the
    /// server said.
    pub fn browsers(&self) -> Vec<AccountBrowserDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .browsers
            .clone()
    }

    /// Is `peer` in the browser list as it is kept — whatever its proof
    /// and its age? The account server says such a peer answers only
    /// through the site mailbox, so the chat node neither dials it nor
    /// looks it up (0.22.0): a hub request for nothing is a hub request
    /// for nothing, whoever sits behind the identity.
    pub fn browser_listed(&self, peer: &str) -> bool {
        self.snapshot
            .lock()
            .expect("account directory")
            .browsers
            .iter()
            .any(|browser| browser.peer == peer)
    }

    /// ADR-019 (2026-11-30): the room this list belongs to, by the account
    /// server's own word — `None` while the list is empty or was dropped
    /// ([`Self::clear`]).
    pub fn room(&self) -> Option<String> {
        self.snapshot
            .lock()
            .expect("account directory")
            .room
            .clone()
    }

    /// Empty the snapshot (security review finding 2: the cache must FAIL
    /// CLOSED — auth death, membership loss, leave, and re-key all drop
    /// every row, so a revoked installation's proof stops matching a
    /// stale "same account" view immediately). ADR-019, ADR-020: a join is
    /// vouched only by a list of that very room ([`Self::room`]), so another
    /// room's list — an earlier account's, one still in flight — never
    /// vouches for it, whenever it was read. 0.22.0: the browsers go with
    /// the machines — each one listed is one the chat node must put out
    /// ([`Self::take_evicted`]).
    pub fn clear(&self) {
        let mut snapshot = self.snapshot.lock().expect("account directory");
        let gone: Vec<String> = snapshot
            .browsers
            .iter()
            .map(|browser| browser.peer.clone())
            .collect();
        let mut evicted = std::mem::take(&mut snapshot.evicted);
        evicted.extend(gone);
        evicted.sort_unstable();
        evicted.dedup();
        // Everything goes but the evictions: they are the last list's word
        // to the node, and wait behind for it.
        *snapshot = Snapshot {
            evicted,
            ..Snapshot::default()
        };
        drop(snapshot);
        self.read_since_clear.store(false, Ordering::SeqCst);
    }

    /// The browsers the last read or clear took OFF the list (0.22.0) —
    /// each once, and only once: taking them forgets them. The heartbeat
    /// hands each to the chat node ([`crate::human_chat::evict`]) after
    /// every read of the account's list, so a browser the account no longer
    /// names is shown no more of the room and is mailed nothing more. An
    /// answer that could not be read names none
    /// ([`Self::update_machines`]): it says nothing about who is listed.
    pub fn take_evicted(&self) -> Vec<String> {
        std::mem::take(&mut self.snapshot.lock().expect("account directory").evicted)
    }

    /// ADR-019 step 3, and step 4's ruling that sharing is about the screen
    /// only: the machine of this room whose chat node is `peer` — the one
    /// this machine may talk to the agent of, and the one an arrived direct
    /// message is from. The list must be `room`'s and the machine must prove
    /// the identity is its own; whether it shares a device code does not
    /// matter (before step 4 it did: a machine with sharing off was nobody's,
    /// both ways). Must be the only one that proves it — and one the tools
    /// may address ([`AccountMachineDto::addressable`]): its asks need a key
    /// to be kept under. Fail closed: an empty or dropped list, a list of
    /// another room, an unproven or a doubled claim — nobody. 0.22.0: a
    /// browser of this room proving the same identity takes it from the
    /// machine — claimed by both, it is nobody's.
    pub fn machine_of_chat(&self, room: &str, peer: &str) -> Option<AccountMachineDto> {
        let snapshot = self.snapshot.lock().expect("account directory");
        snapshot
            .machine_of_chat(room, peer)
            .filter(|_| {
                !snapshot.browsers_admitted((self.clock)())
                    || snapshot.browser_of_chat(room, peer).is_none()
            })
            .cloned()
    }

    /// The browser of this room whose chat identity is `peer` (0.22.0): a
    /// private-chat partner, and — for its own JOIN — the one the account
    /// vouches. Only a list that is `room`'s, a row that says it registered
    /// for `room`, a proof that the key the peer id names signed it, and
    /// only one such row. Fail closed, as for a machine: an empty or kept
    /// list, another room's, an unproven or a doubled claim — nobody's; and
    /// a machine of this room proving the same identity takes it from the
    /// browser, as the browser's claim takes it from the machine. And a
    /// list older than [`BROWSER_LIST_MAX_AGE`] by this computer's own
    /// clock admits nobody, for a browser is seated by a list, and a stale
    /// one may name one the account has put out since.
    pub fn browser_of_chat(&self, room: &str, peer: &str) -> Option<AccountBrowserDto> {
        let snapshot = self.snapshot.lock().expect("account directory");
        snapshot
            .browsers_admitted((self.clock)())
            .then(|| snapshot.browser_of_chat(room, peer))
            .flatten()
            .filter(|_| snapshot.machine_of_chat(room, peer).is_none())
            .cloned()
    }

    /// The browser of the account that `key` addresses (0.22.0): its peer
    /// id, in any case of letter — what the window's pane sends. As
    /// [`Self::machine_by_key`] for a machine: only one, for two rows one
    /// key would name are nobody's. The list as it is kept, whatever its
    /// age and the row's proof — whether it may be TALKED to is
    /// [`Self::talker_of_chat`]'s to say of its peer id.
    pub fn browser_by_key(&self, key: &str) -> Option<AccountBrowserDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .browser_by_key(key)
            .cloned()
    }

    /// What a browser of the account is called where its name is read
    /// outside the rail (0.22.0): the directory's own name without its
    /// " (browser)", then " · website" — and, where two listed browsers
    /// share that name, the LAST six characters of its peer id, as the rail
    /// tells them apart (MachinesRail `browserRows`). None for a peer id the
    /// list does not name. For the tests only: the assistant's prompt reads
    /// [`Self::browser_name`] and puts the name through its own text rules
    /// first ([`crate::agent::ask_shown_name`]).
    #[cfg(test)]
    pub fn browser_shown_name(&self, peer: &str) -> Option<String> {
        let (name, tail) = self.browser_name(peer)?;
        Some(match tail {
            Some(tail) => format!("{name} {tail} · website"),
            None => format!("{name} · website"),
        })
    }

    /// A browser's name in its two parts, for a reader that
    /// puts the name through its own text rules before the " · website"
    /// (0.22.0: the assistant's prompt, [`crate::agent::ask_shown_name`]):
    /// the directory's own name without its " (browser)", and — only where
    /// two listed browsers share that name — the last six characters of its
    /// peer id. The list's own text, unfiltered. None for a peer id the
    /// list does not name.
    pub fn browser_name(&self, peer: &str) -> Option<(String, Option<String>)> {
        let snapshot = self.snapshot.lock().expect("account directory");
        let me = snapshot
            .browsers
            .iter()
            .find(|browser| browser.peer.eq_ignore_ascii_case(peer))?;
        let name = without_browser_suffix(&me.name);
        let shared = snapshot
            .browsers
            .iter()
            .filter(|browser| without_browser_suffix(&browser.name) == name)
            .count()
            > 1;
        let tail = shared.then(|| {
            me.peer
                .get(me.peer.len().saturating_sub(6)..)
                .unwrap_or(&me.peer)
                .to_owned()
        });
        Some((name.to_owned(), tail))
    }

    /// Who may talk to this machine in a direct message — the chat identity
    /// `peer` of `room`, when it is one proven machine's
    /// ([`Self::machine_of_chat`]) or one proven browser's
    /// ([`Self::browser_of_chat`]) and nobody else's (0.22.0: before it, a
    /// machine's alone). One rule for every gate that reads an identity:
    /// the chat node's, an arrived ask's, a person's line's.
    pub fn talker_of_chat(&self, room: &str, peer: &str) -> Option<Talker> {
        let snapshot = self.snapshot.lock().expect("account directory");
        let now = (self.clock)();
        let machine = snapshot.machine_of_chat(room, peer);
        let browser = snapshot
            .browsers_admitted(now)
            .then(|| snapshot.browser_of_chat(room, peer))
            .flatten();
        match (machine, browser) {
            (Some(machine), None) => Some(Talker::Machine(machine.clone())),
            (None, Some(browser)) => Some(Talker::Browser(browser.clone())),
            // Nobody's — or, claimed by a machine AND a browser, nobody's
            // all the same.
            _ => None,
        }
    }

    /// Is a browser of the account AROUND right now (0.22.0) — one whose
    /// `seen_at` this machine saw grow within [`BROWSER_AROUND_WINDOW`], by
    /// its own clock? While one is, the site mailbox is read every five
    /// seconds instead of every sixty, so a browser's line needs no minute
    /// to arrive. By this machine's clock alone and the server's STAMPS,
    /// never by comparing the two clocks: a computer whose clock is wrong
    /// must not drain seventy-two times an hour for good, nor never. A
    /// closed tab stops advancing within about a minute — and a FIRST
    /// listing counts only while its stamp is fresh
    /// ([`first_listing_is_fresh`]): a tab closed days ago stays listed as
    /// long as its sign-in stands.
    pub fn any_browser_around(&self) -> bool {
        let snapshot = self.snapshot.lock().expect("account directory");
        let now = (self.clock)();
        snapshot
            .seen
            .values()
            .filter_map(|seen| seen.advanced_at)
            .any(|at| around_since(at, now))
    }

    /// Is the listed browser — the chat identity `peer` — AROUND right now
    /// (0.23.0)? [`Self::any_browser_around`]'s rule for ONE browser: its
    /// `seen_at` was seen to grow within [`BROWSER_AROUND_WINDOW`], by this
    /// machine's clock. Asked before what goes to it by mail is allowed to
    /// be more than an answer (agent_dm `send_progress`): an open tab reads
    /// its mailbox by itself, and a closed one never does again.
    pub fn browser_around(&self, peer: &str) -> bool {
        let snapshot = self.snapshot.lock().expect("account directory");
        let now = (self.clock)();
        snapshot.browsers_admitted(now)
            && snapshot
                .seen
                .get(peer)
                .is_some_and(|seen| seen.advanced_at.is_some_and(|at| around_since(at, now)))
    }

    /// Is the chat identity `peer` one the account server heard from
    /// lately (0.22.0)? Asked by the chat node before it warms a connection
    /// to a peer nothing is queued for: a computer that is off must cost no
    /// address request at all. Read off the machine's own last heartbeat in
    /// the directory, by the rail's rule for the online sign. False only
    /// for the ONE machine of the list that proves the identity is its own
    /// and was not heard from inside [`ONLINE_WINDOW_MS`]; anything else —
    /// nobody's, unproven, a dropped list, no stamp — is not known to be
    /// off, and is answered on: "unknown" is the node's own default, not
    /// "off". This one compares clocks (the stamp is the server's, by
    /// need), and a wrong clock here once cost no more than the lookups the
    /// node made before it had this answer — a peer with mail queued is
    /// dialled whatever it says. Since 0.23.0 it is asked of one thing more:
    /// whether the PROGRESS of an ask may travel to that machine by mail
    /// (agent_dm `send_progress`) — over an open connection it is not
    /// asked, and nothing else changes: so a clock here more than
    /// [`ONLINE_WINDOW_MS`] ahead of the server's shows no progress of any
    /// ask that goes by mail, and the answers travel all the same.
    pub fn peer_online(&self, peer: &str) -> bool {
        let snapshot = self.snapshot.lock().expect("account directory");
        let mut proving = snapshot.machines.iter().filter(|machine| {
            !machine.is_self
                && machine.chat_peer_id.as_deref() == Some(peer)
                && machine.proves_its_chat_identity()
        });
        match (proving.next(), proving.next()) {
            (Some(machine), None) => heard_lately(machine.last_seen_at_ms, crate::chat::now_ms()),
            _ => true,
        }
    }

    /// A directory told what time it is (tests only): the browser rules go
    /// by the clock it is given, so minutes pass as fast as a test likes.
    #[cfg(test)]
    pub(crate) fn with_clock(clock: Clock) -> Self {
        Self {
            snapshot: Mutex::new(Snapshot::default()),
            read_since_clear: AtomicBool::new(false),
            clock,
            wall_ms: std::sync::Arc::new(|| tests::WALL),
        }
    }

    /// The other machines of this room's list (ADR-019 step 4): the machines
    /// an assistant may ask — code or no code, each addressable by its key.
    /// Empty in no room, or while the list is dropped.
    pub fn room_machines(&self) -> Vec<AccountMachineDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .machines
            .iter()
            .filter(|m| !m.is_self && m.addressable())
            .cloned()
            .collect()
    }

    /// ADR-019 step 4: the machine of this room that `key` addresses (see
    /// [`AccountMachineDto::key`]), in none — never this machine itself,
    /// never one of two that a key spelled in another case would name, and
    /// never one whose key is not usable as one.
    pub fn machine_by_key(&self, key: &str) -> Option<AccountMachineDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .machine_by_key(key)
            .cloned()
    }

    /// Who `key` addresses, when they may talk (0.22.0): a machine by its
    /// own key ([`Self::machine_by_key`]), or a browser by its peer id in
    /// any case of letter ([`Self::browser_by_key`]) — and then the same
    /// rule as for a chat identity ([`Self::talker_of_chat`]), proven and
    /// nobody else's. The list's lock is taken for each step on its own,
    /// never one inside the other (the first cut of `chat_peer_of` held it
    /// twice, and never returned).
    pub fn talker_of_key(&self, key: &str) -> Option<Talker> {
        let (room, peer) = {
            let snapshot = self.snapshot.lock().expect("account directory");
            snapshot
                .machine_by_key(key)
                .map(|machine| (snapshot.room.clone(), machine.chat_peer_id.clone()))
                .or_else(|| {
                    snapshot
                        .browser_by_key(key)
                        .map(|browser| (snapshot.room.clone(), Some(browser.peer.clone())))
                })?
        };
        self.talker_of_chat(&(room?), &(peer?))
    }

    /// ADR-019 step 3: the chat identity to talk to the agent of the machine
    /// `key` addresses — only when that machine proves it is that identity's
    /// (see [`Self::machine_of_chat`]); `None` while it is not in this room's
    /// list, or has not published one.
    pub fn chat_peer_of(&self, key: &str) -> Option<String> {
        let (room, peer) = {
            let guard = self.snapshot.lock().expect("account directory");
            let machine = guard
                .machines
                .iter()
                .find(|m| !m.is_self && m.addressable() && m.is_key(key))?;
            (guard.room.clone(), machine.chat_peer_id.clone())
        };
        let peer = peer?;
        self.machine_of_chat(&room?, &peer).map(|_| peer)
    }

    /// The host-side consent check: is this installation in OUR account?
    /// Returns its label for the prompt when it is.
    pub fn lookup(&self, installation_id: &str) -> Option<Option<String>> {
        let guard = self.snapshot.lock().expect("account directory");
        guard
            .machines
            .iter()
            .find(|m| m.installation_id == installation_id)
            .map(|m| m.label.clone())
    }

    /// ADR-019: the installation of the account machine whose signaling
    /// code is `device_id` (pairings are marked by it). None when no listed
    /// machine shares that code.
    pub fn installation_of_device(&self, device_id: &str) -> Option<String> {
        self.snapshot
            .lock()
            .expect("account directory")
            .machines
            .iter()
            .find(|m| m.signaling_device_id.as_deref() == Some(device_id))
            .map(|m| m.installation_id.clone())
    }

    /// ADR-019 (security review, S2): the account machine `installation_id`
    /// is in the snapshot AND asks with the signaling code the snapshot
    /// lists for it. A machine with sharing off lists no code; it is then
    /// known by its installation alone.
    pub fn member_asks_as(&self, installation_id: &str, device_id: &str) -> bool {
        self.snapshot
            .lock()
            .expect("account directory")
            .machines
            .iter()
            .find(|m| m.installation_id == installation_id)
            .is_some_and(|m| {
                m.signaling_device_id
                    .as_deref()
                    .is_none_or(|code| code == device_id)
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real installation id, as the account server derives them: 43
    /// base58 characters — the shape that names a conversation the startup
    /// sweep keeps (ADR-019 step 4: the one rule for a usable key).
    const BARE: &str = "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq";

    fn row(installation: &str, room: Option<&str>) -> AccountMachineDto {
        AccountMachineDto {
            installation_id: installation.to_owned(),
            label: None,
            last_seen_at_ms: None,
            signaling_device_id: None,
            is_self: false,
            room_id: room.map(str::to_owned),
            chat_peer_id: None,
            chat_peer_proof: None,
            app_version: None,
            update_order: None,
        }
    }

    /// A read of the machines with NO browsers at all — what the tests of
    /// the machines alone need ([`AccountDirectory::update`]'s third word).
    fn listed(directory: &AccountDirectory, own: &str, rows: Vec<AccountMachineDto>) {
        directory.update(own, rows, Vec::new());
    }

    #[test]
    fn an_order_waits_until_it_is_taken_and_is_not_asked_for_again() {
        let waiting = MachineUpdateOrderDto {
            ordered_at_ms: 1,
            ordered_by: "other-machine".to_owned(),
            version: Some("0.17.2".to_owned()),
            taken_at_ms: None,
            state: None,
            note: None,
            reported_at_ms: None,
        };
        let mut mine = row("me", Some("ab"));
        assert!(mine.waiting_order().is_none(), "no order, nothing waits");
        mine.update_order = Some(waiting.clone());
        assert_eq!(mine.waiting_order(), Some(&waiting));
        // Taken, and said so: still one to take up again — the app may have
        // been closed behind that word. (The updater holds the order while
        // the app lives, so the same one starts nothing twice.)
        for state in ["taken", "downloading"] {
            mine.update_order = Some(MachineUpdateOrderDto {
                taken_at_ms: Some(2),
                state: Some(state.to_owned()),
                ..waiting.clone()
            });
            assert_eq!(mine.waiting_order(), mine.update_order.as_ref(), "{state}");
        }
        // Ended — installing is the scheduler's by then, and the other
        // three are answers: none of them is asked for again.
        for state in ["installing", "done", "failed", "current"] {
            mine.update_order = Some(MachineUpdateOrderDto {
                taken_at_ms: Some(2),
                state: Some(state.to_owned()),
                ..waiting.clone()
            });
            assert!(mine.waiting_order().is_none(), "{state}");
        }
        // An answer that landed without the "taken" before it (that one was
        // lost): the order is answered, not waiting.
        mine.update_order = Some(MachineUpdateOrderDto {
            taken_at_ms: None,
            state: Some("current".to_owned()),
            ..waiting.clone()
        });
        assert!(mine.waiting_order().is_none());
    }

    /// `chat_peer_of` on its own thread, under a time limit: its first
    /// cut took the list's lock and then asked for it again — and never
    /// returned.
    fn identity_of(directory: &std::sync::Arc<AccountDirectory>, key: &str) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let directory = directory.clone();
        let key = key.to_owned();
        std::thread::spawn(move || {
            let _ = tx.send(directory.chat_peer_of(&key));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the lookup returns — it must not wait on the list's lock")
    }

    /// ADR-019 step 4: the key of a machine is its device code while it has
    /// one, and otherwise its installation id. A key may be typed in any
    /// case, and answers the machine's own spelling; this machine itself is
    /// nobody's key; and two machines one key would name are nobody's.
    #[test]
    fn a_machine_is_addressed_by_its_code_or_by_its_installation_id() {
        let directory = AccountDirectory::default();
        assert!(
            directory.machine_by_key("0123456789abcdef").is_none(),
            "no list: nobody"
        );
        let pal = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
        let mut with_code = row(pal, Some("ab"));
        with_code.signaling_device_id = Some("0123456789abcdef".to_owned());
        let bare = row(BARE, Some("ab"));
        // Differs from `bare` in case alone — real ids never do; a key typed
        // in another case must not tell them apart the wrong way.
        let twin = row(&BARE.to_lowercase(), Some("ab"));
        listed(
            &directory,
            "Me",
            vec![row("Me", Some("ab")), with_code.clone(), bare.clone()],
        );
        // With a code: by the code, in any case — and by nothing else.
        assert_eq!(
            directory
                .machine_by_key("0123456789abcdef")
                .map(|m| m.key()),
            Some("0123456789abcdef".to_owned())
        );
        assert_eq!(
            directory
                .machine_by_key(" 0123456789ABCDEF ")
                .map(|m| m.key()),
            Some("0123456789abcdef".to_owned())
        );
        assert!(
            directory.machine_by_key(pal).is_none(),
            "the code is its key"
        );
        // Without a code: by its installation id, in any case, answered in
        // its own spelling (base58 keeps its case).
        assert_eq!(BARE.len(), 43);
        assert_eq!(
            directory.machine_by_key(BARE).map(|m| m.key()),
            Some(BARE.to_owned())
        );
        assert_eq!(
            directory
                .machine_by_key(&format!(" {} ", BARE.to_lowercase()))
                .map(|m| m.key()),
            Some(BARE.to_owned())
        );
        // This machine itself is nobody's key; nor is nothing.
        assert!(directory.machine_by_key("Me").is_none());
        assert!(directory.machine_by_key("").is_none());
        assert!(directory.machine_by_key("   ").is_none());
        // Two machines that one key names, spelled in another case: nobody's.
        listed(&directory, "Me", vec![row("Me", Some("ab")), bare, twin]);
        assert!(
            directory.machine_by_key(BARE).is_none(),
            "the id and its lower-case twin differ in case alone"
        );
        assert!(directory.machine_by_key(&BARE.to_lowercase()).is_none());
        // The other machines of the room, and only those.
        listed(&directory, "Me", vec![row("Me", Some("ab")), with_code]);
        assert_eq!(
            directory
                .room_machines()
                .iter()
                .map(|m| m.installation_id.as_str())
                .collect::<Vec<_>>(),
            vec![pal]
        );
        directory.clear();
        assert!(directory.room_machines().is_empty());
        // ADR-019 step 4 (a review finding): an installation id is a key
        // only while it names a conversation the startup sweep keeps — 40 to
        // 48 letters and digits without a zero once folded to lower case, the
        // shape of the ids the account server derives (the ONE rule: a second
        // review found two, and under them a machine the tools could address
        // lost its talk at every start). One shaped otherwise addresses
        // nobody, and is in no list of the assistant's; a real code on the
        // same row makes the row addressable again (the id is then no key).
        let real = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
        assert_eq!(real.len(), 45);
        let upper = real.to_uppercase();
        let (short, least, most, longer, with_zero) = (
            "a".repeat(39),
            "a".repeat(40),
            "a".repeat(48),
            "a".repeat(49),
            format!("{}0", "a".repeat(43)),
        );
        for (id, usable) in [
            (real, true),
            (upper.as_str(), true),
            (least.as_str(), true),
            (most.as_str(), true),
            (short.as_str(), false),
            (longer.as_str(), false),
            (with_zero.as_str(), false),
            // A device code's shape is not an installation id's.
            ("123456789abcdeff", false),
            ("", false),
            ("has-a-dash", false),
            ("with space", false),
            ("dot.slash/..", false),
            ("unicode-é", false),
        ] {
            listed(
                &directory,
                "Me",
                vec![row("Me", Some("ab")), row(id, Some("ab"))],
            );
            assert_eq!(directory.machine_by_key(id).is_some(), usable, "{id:?}");
            assert_eq!(
                directory.room_machines().len(),
                usize::from(usable),
                "{id:?}"
            );
        }
        let mut too_long = row(&"a".repeat(65), Some("ab"));
        assert!(
            directory
                .machine_by_key(&too_long.installation_id)
                .is_none()
        );
        assert!(directory.room_machines().is_empty());
        too_long.signaling_device_id = Some("0123456789abcdef".to_owned());
        listed(&directory, "Me", vec![row("Me", Some("ab")), too_long]);
        assert_eq!(
            directory
                .machine_by_key("0123456789abcdef")
                .map(|m| m.key()),
            Some("0123456789abcdef".to_owned()),
            "a real code is a key whatever the id looks like"
        );
        // A code that is no code addresses nobody either.
        let mut odd = row("FineId", Some("ab"));
        odd.signaling_device_id = Some("not a code".to_owned());
        listed(&directory, "Me", vec![row("Me", Some("ab")), odd]);
        assert!(directory.machine_by_key("not a code").is_none());
        assert!(directory.room_machines().is_empty());
        directory.clear();
    }

    /// ADR-019 (2026-11-30): the list remembers the room the account server
    /// scoped it to; an empty or dropped list belongs to none.
    #[test]
    fn the_list_remembers_the_room_the_server_scoped_it_to() {
        let directory = std::sync::Arc::new(AccountDirectory::default());
        assert_eq!(directory.room(), None);
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), row("other", Some("ab"))],
        );
        assert_eq!(directory.room().as_deref(), Some("ab"));
        assert!(directory.lookup("other").is_some());
        // Another room's answer replaces both together.
        listed(&directory, "me", vec![row("me", Some("cd"))]);
        assert_eq!(directory.room().as_deref(), Some("cd"));
        assert!(directory.lookup("other").is_none());
        // Dropped: no rows and no room — nothing of it can vouch.
        directory.clear();
        assert_eq!(directory.room(), None);
        assert!(directory.lookup("me").is_none());
        // ADR-019 step 3: a chat identity belongs to ONE machine of the room
        // that PROVES it — nothing while nobody does, the machine while one
        // does, nobody while two do or the list is not the room's.
        let (proof_of, id) = {
            use onlyhumans_core::identity::Identity;
            let dir = std::env::temp_dir().join(format!("directory-own-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let id = Identity::load_or_create(&dir).unwrap();
            // The row's own installation id — a real one, since the row
            // ends without a code and is then addressed by it.
            let installation = BARE;
            (
                crate::agent_dm::ownership_proof_of(&id, installation).unwrap(),
                id.id_string(),
            )
        };
        let mut pal_row = row(BARE, Some("ab"));
        pal_row.signaling_device_id = Some("0000000000000001".to_owned());
        pal_row.chat_peer_id = Some(id.clone());
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), pal_row.clone()],
        );
        // Claimed, not proven: nobody.
        assert_eq!(directory.machine_of_chat("ab", &id), None);
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        pal_row.chat_peer_proof = Some(proof_of.clone());
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), pal_row.clone()],
        );
        assert_eq!(
            directory
                .machine_of_chat("ab", &id)
                .map(|m| m.installation_id),
            Some(BARE.to_owned())
        );
        assert_eq!(
            identity_of(&directory, "0000000000000001"),
            Some(id.clone())
        );
        // Another room's list: nobody — even for the proven machine.
        assert_eq!(directory.machine_of_chat("cd", &id), None);
        // Two machines prove one identity: nobody's.
        let mut other_row = row("other", Some("ab"));
        other_row.signaling_device_id = Some("0000000000000002".to_owned());
        use onlyhumans_core::identity::Identity;
        let stranger = Identity::load_or_create(
            &std::env::temp_dir().join(format!("directory-other-{}", std::process::id())),
        )
        .unwrap();
        // `other` proves ITS identity; to double the claim it would have to prove pal's — which it cannot.
        other_row.chat_peer_id = Some(stranger.id_string());
        other_row.chat_peer_proof =
            Some(crate::agent_dm::ownership_proof_of(&stranger, "other").unwrap());
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), pal_row.clone(), other_row.clone()],
        );
        assert_eq!(
            directory
                .machine_of_chat("ab", &stranger.id_string())
                .map(|m| m.installation_id),
            Some("other".to_owned())
        );
        // Two machines proving ONE identity — the same proof under two rows —
        // are nobody's (the list cannot tell which is the machine).
        let twin = AccountMachineDto {
            is_self: false,
            ..pal_row.clone()
        };
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), pal_row.clone(), twin],
        );
        assert_eq!(
            directory.machine_of_chat("ab", &id),
            None,
            "two provers: nobody's"
        );
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        // ADR-019 step 4: a machine that proves the identity but shares no
        // code is still the machine behind that identity (sharing is about
        // the screen only) — and it is then addressed by its installation
        // id, never by a code it no longer lists.
        pal_row.signaling_device_id = None;
        listed(
            &directory,
            "me",
            vec![row("me", Some("ab")), pal_row.clone()],
        );
        assert_eq!(
            directory.machine_of_chat("ab", &id).map(|m| m.key()),
            Some(BARE.to_owned())
        );
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        assert_eq!(identity_of(&directory, BARE), Some(id.clone()));
        // Dropped list: nothing of it answers.
        directory.clear();
        assert_eq!(directory.machine_of_chat("ab", &id), None);
        assert_eq!(identity_of(&directory, BARE), None);

        // The window never sees the room of a row.
        let json = serde_json::to_string(&row("me", Some("ROOM-OF-THE-ROW"))).unwrap();
        assert!(json.contains("\"installation_id\":\"me\""), "{json}");
        assert!(!json.contains("ROOM-OF-THE-ROW"), "{json}");
    }

    /// A chat identity made for a test, in a folder of its own.
    fn identity(tag: &str) -> onlyhumans_core::identity::Identity {
        let dir = std::env::temp_dir().join(format!("directory-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        onlyhumans_core::identity::Identity::load_or_create(&dir).unwrap()
    }

    /// A browser's proof as the website client makes it: the identity's
    /// signature over its peer id, the room and the moment, URL-safe base64
    /// without padding.
    fn browser_proof_of(
        who: &onlyhumans_core::identity::Identity,
        peer: &str,
        room: &str,
        at_ms: u64,
    ) -> String {
        let mut message = BROWSER_OWNERSHIP.to_vec();
        message.extend_from_slice(format!("{peer}|{room}|{at_ms}").as_bytes());
        URL_SAFE_NO_PAD.encode(who.sign(&message).unwrap())
    }

    /// A browser row as the heartbeat reads one: named for the account's
    /// user, proven or not as the test says.
    fn browser(peer: &str, room: &str, seen_at_ms: Option<u64>) -> AccountBrowserDto {
        AccountBrowserDto {
            peer: peer.to_owned(),
            name: "alice (browser)".to_owned(),
            seen_at_ms,
            room_id: Some(room.to_owned()),
            proof_ts_ms: None,
            proof_sig_b64: None,
        }
    }

    /// A proven one: the identity `who` names proves itself over `room` at
    /// `at_ms`.
    fn proven_browser(
        who: &onlyhumans_core::identity::Identity,
        room: &str,
        at_ms: u64,
    ) -> AccountBrowserDto {
        let peer = who.id_string();
        AccountBrowserDto {
            proof_ts_ms: Some(at_ms),
            proof_sig_b64: Some(browser_proof_of(who, &peer, room, at_ms)),
            ..browser(&peer, room, Some(at_ms))
        }
    }

    /// The clock a test turns: the directory reads the instant written in
    /// `ms`; the test moves it forward as it likes.
    struct Hands {
        start: Instant,
        ms: std::sync::atomic::AtomicU64,
    }

    impl Hands {
        fn pass(&self, minutes: u64, extra_ms: u64) {
            self.ms.store(
                minutes * 60_000 + extra_ms,
                std::sync::atomic::Ordering::SeqCst,
            );
        }
    }

    /// A directory on a clock of its own.
    fn timed() -> (AccountDirectory, std::sync::Arc<Hands>) {
        use std::sync::atomic::Ordering;
        let hands = std::sync::Arc::new(Hands {
            start: Instant::now(),
            ms: std::sync::atomic::AtomicU64::new(0),
        });
        let told = hands.clone();
        let directory = AccountDirectory::with_clock(std::sync::Arc::new(move || {
            told.start + Duration::from_millis(told.ms.load(Ordering::SeqCst))
        }));
        (directory, hands)
    }

    const ROOM: &str = "ababababababababababababababababab";
    const OTHER_ROOM: &str = "cdcdcdcdcdcdcdcdcdcdcdcdcdcdcdcd";
    /// The wall clock of a directory on a clock of its own: a stamp near it
    /// is fresh ([`super::first_listing_is_fresh`]), the small stamps the
    /// tests write are not.
    pub(super) const WALL: u64 = 1_800_000_000_000;

    /// 0.22.0: a browser's proof is checked exactly as the website client
    /// and the account server make it — the known answer the two sides
    /// share (a fixed key, peer id, room and moment), and nothing else
    /// passes: another room, another moment, another peer id, the padded
    /// alphabet a machine's proof uses, or a signature that is not one.
    #[test]
    fn a_browser_is_proven_by_its_own_key_and_by_nothing_else() {
        let (peer, room, at_ms) = (
            "12D3KooWA4Xop1JaT3MHxwYMkCepYsv4iPVopMXwCz5iHYdBfeSB",
            "ad5e4088e5e287fafde30a58e9515097",
            1_800_000_000_000u64,
        );
        let proof = "cOnKe6Axjxa_wMfmcbN6te3hbl_w5u4DRhQX7K3CKDgWWL0lnmzoy3sl_ORqiv2uAn-TQmKJDeSLS_Ff6gRFBA";
        assert_eq!(proof.len(), 86, "URL-safe base64, no padding: 64 bytes");
        assert!(
            browser_owns(peer, room, at_ms, proof),
            "the website's own vector"
        );
        assert!(
            !browser_owns(peer, OTHER_ROOM, at_ms, proof),
            "another room"
        );
        assert!(
            !browser_owns(peer, room, at_ms + 1, proof),
            "another moment"
        );
        assert!(
            !browser_owns(
                "12D3KooWCd3eX8r5ihRvzK7P1yPq5aakaBJhG5GNj18YTztPhoCa",
                room,
                at_ms,
                proof
            ),
            "another peer id — the key the id names did not sign it"
        );
        assert!(!browser_owns("not a peer id", room, at_ms, proof));
        assert!(!browser_owns(peer, room, at_ms, "short"));
        assert!(!browser_owns(peer, room, at_ms, ""));
        // 87 and 85 characters are no signature of this alphabet's size.
        assert!(!browser_owns(peer, room, at_ms, &format!("{proof}A")));
        assert!(!browser_owns(peer, room, at_ms, &proof[..85]));
        // A machine's proof shape — padded standard base64, 88 characters —
        // is not a browser's, whatever it says.
        let machine_shape = format!("{}==", "A".repeat(86));
        assert!(!browser_owns(peer, room, at_ms, &machine_shape));
        // And made here, it reads back: what one identity signed, only that
        // identity proves.
        let (web, other) = (identity("browser-web"), identity("browser-other"));
        let mine = browser_proof_of(&web, &web.id_string(), ROOM, 7);
        assert_eq!(mine.len(), 86);
        assert!(browser_owns(&web.id_string(), ROOM, 7, &mine));
        assert!(!browser_owns(&other.id_string(), ROOM, 7, &mine));
        assert!(!browser_owns(&web.id_string(), OTHER_ROOM, 7, &mine));
        assert!(
            !browser_owns(&web.id_string(), ROOM, 8, &mine),
            "the moment is signed too"
        );
    }

    /// 0.22.0: a browser is somebody's to the gates only while the list
    /// that names it is this room's, was read lately, and the row proves
    /// the identity is its own. The window's list is the server's word
    /// whatever the proof — shown, and not talked to.
    #[test]
    fn a_browser_is_somebodys_only_while_it_is_listed_proven_and_fresh() {
        let (web, other) = (identity("listed-web"), identity("listed-other"));
        let directory = AccountDirectory::default();
        let web_peer = web.id_string();
        assert_eq!(directory.browser_of_chat(ROOM, &web_peer), None, "no list");
        assert!(!directory.browser_listed(&web_peer));
        assert_eq!(directory.browsers(), Vec::<AccountBrowserDto>::new());
        // Listed, not proven: the window sees it, nobody talks to it.
        let unproven = browser(&web_peer, ROOM, Some(5));
        directory.update("me", vec![row("me", Some(ROOM))], vec![unproven.clone()]);
        assert_eq!(directory.browsers(), vec![unproven.clone()]);
        assert!(directory.browser_listed(&web_peer));
        assert_eq!(directory.browser_of_chat(ROOM, &web_peer), None);
        assert_eq!(directory.talker_of_chat(ROOM, &web_peer), None);
        // Proven, this room's list, this room's row: the browser of the room.
        let listed = proven_browser(&web, ROOM, 1_800_000_000_000);
        directory.update("me", vec![row("me", Some(ROOM))], vec![listed.clone()]);
        assert_eq!(
            directory.browser_of_chat(ROOM, &web_peer),
            Some(listed.clone())
        );
        assert_eq!(
            directory.talker_of_chat(ROOM, &web_peer),
            Some(Talker::Browser(listed.clone()))
        );
        // Its key is its peer id in lower case — the pane's key, the file's.
        assert_eq!(listed.key(), web_peer.to_lowercase());
        assert_ne!(listed.key(), web_peer, "a real peer id has capitals");
        assert_eq!(
            Talker::Browser(listed.clone()).name(),
            Some("alice (browser)")
        );
        // Another room's list — even for a proven browser: nobody.
        directory.update(
            "me",
            vec![row("me", Some(OTHER_ROOM))],
            vec![proven_browser(&web, ROOM, 1_800_000_000_000)],
        );
        assert_eq!(directory.browser_of_chat(OTHER_ROOM, &web_peer), None);
        assert_eq!(
            directory.browser_of_chat(ROOM, &web_peer),
            None,
            "the list is not that room's"
        );
        // A row that registered for another room proves nothing here.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![proven_browser(&web, OTHER_ROOM, 1_800_000_000_000)],
        );
        assert_eq!(directory.browser_of_chat(ROOM, &web_peer), None);
        // Two rows proving one identity: nobody's.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![listed.clone(), listed.clone()],
        );
        assert_eq!(directory.browser_of_chat(ROOM, &web_peer), None);
        // By key: the pane's spelling (the file's case), any case of letter;
        // the list as kept, whatever the proof and the age — whether it may
        // be talked to is `talker_of_chat`'s. Two rows one key names, or an
        // empty key: nobody's.
        let (directory, _hands) = timed();
        directory.update("me", vec![row("me", Some(ROOM))], vec![unproven.clone()]);
        assert_eq!(directory.browser_by_key(&web_peer), Some(unproven.clone()));
        assert_eq!(
            directory.browser_by_key(&web_peer.to_uppercase()),
            Some(unproven.clone())
        );
        assert_eq!(
            directory.browser_by_key(&web_peer.to_lowercase()),
            Some(unproven.clone())
        );
        assert_eq!(
            directory.browser_by_key(&format!(" {} ", web_peer.to_lowercase())),
            Some(unproven.clone())
        );
        assert!(directory.browser_by_key("").is_none());
        assert!(directory.browser_by_key("  ").is_none());
        assert!(directory.browser_by_key(&other.id_string()).is_none());
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![unproven.clone(), unproven.clone()],
        );
        assert!(
            directory.browser_by_key(&web_peer).is_none(),
            "two rows, one key"
        );
        // A dropped list names nobody.
        directory.clear();
        assert!(directory.browsers().is_empty());
        assert!(!directory.browser_listed(&web_peer));
        assert!(directory.browser_by_key(&web_peer).is_none());
    }

    /// 0.22.0: an identity claimed by BOTH a machine and a browser is
    /// nobody's — as two machines proving one identity are (ADR-019 step 3).
    /// One rule, read the same by every gate: the machine's lookup and the
    /// browser's each say nobody, and so does the one that asks who talks.
    #[test]
    fn an_identity_claimed_by_a_machine_and_a_browser_is_nobodys() {
        let directory = AccountDirectory::default();
        let node = identity("claimed-by-both");
        let peer = node.id_string();
        let mut machine_row = row(BARE, Some(ROOM));
        machine_row.signaling_device_id = Some("0000000000000001".to_owned());
        machine_row.chat_peer_id = Some(peer.clone());
        machine_row.chat_peer_proof =
            Some(crate::agent_dm::ownership_proof_of(&node, BARE).unwrap());
        let browser_row = proven_browser(&node, ROOM, 1_800_000_000_000);
        let machines = vec![row("me", Some(ROOM)), machine_row.clone()];
        // The machine alone, then the browser alone: each is somebody.
        listed(&directory, "me", machines.clone());
        assert!(directory.machine_of_chat(ROOM, &peer).is_some());
        directory.update("me", machines.clone(), vec![browser_row.clone()]);
        assert_eq!(
            directory.machine_of_chat(ROOM, &peer),
            None,
            "claimed by both"
        );
        assert_eq!(
            directory.browser_of_chat(ROOM, &peer),
            None,
            "claimed by both"
        );
        assert_eq!(directory.talker_of_chat(ROOM, &peer), None);
        // The list aging past its bound takes the browser's claim away, and
        // the machine is somebody again.
        let (directory, hands) = timed();
        directory.update("me", machines.clone(), vec![browser_row]);
        assert!(directory.talker_of_chat(ROOM, &peer).is_none());
        hands.pass(10, 1);
        assert_eq!(
            directory
                .talker_of_chat(ROOM, &peer)
                .map(|talker| talker.key()),
            Some("0000000000000001".to_owned()),
            "only the machine claims it now"
        );
    }

    /// 0.22.0: who a KEY addresses, when they may talk — a machine by its
    /// own key (its code, or its installation id while it shares no
    /// screen), a browser by its peer id in any case of letter — and nobody
    /// for a key that names neither, for this machine itself, or for one
    /// the gates refuse.
    #[test]
    fn a_key_addresses_who_may_talk_and_nobody_else() {
        let directory = AccountDirectory::default();
        let (node, web) = (identity("key-node"), identity("key-web"));
        let mut machine_row = row(BARE, Some(ROOM));
        machine_row.signaling_device_id = Some("000000000000abf1".to_owned());
        machine_row.chat_peer_id = Some(node.id_string());
        machine_row.chat_peer_proof =
            Some(crate::agent_dm::ownership_proof_of(&node, BARE).unwrap());
        let browser_row = proven_browser(&web, ROOM, 1_800_000_000_000);
        directory.update(
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
            vec![browser_row.clone()],
        );
        let machine = || Talker::Machine(machine_row.clone());
        let browser = || Talker::Browser(browser_row.clone());
        // A machine with a code: by its code, in any case — and by its
        // installation id never, as `machine_by_key` says.
        assert_eq!(directory.talker_of_key("000000000000abf1"), Some(machine()));
        assert_eq!(
            directory.talker_of_key("000000000000ABF1"),
            Some(machine()),
            "in any case of letter"
        );
        assert!(directory.talker_of_key(" 000000000000ABF1 ").is_some());
        assert_eq!(directory.talker_of_key(BARE), None, "the code is its key");
        // A browser: by its peer id as the directory spells it, as the
        // pane's key spells it (in lower case), and in any case at all.
        assert_eq!(directory.talker_of_key(&web.id_string()), Some(browser()));
        assert_eq!(
            directory.talker_of_key(&web.id_string().to_lowercase()),
            Some(browser())
        );
        assert_eq!(
            directory.talker_of_key(&web.id_string().to_uppercase()),
            Some(browser())
        );
        assert_eq!(
            directory.talker_of_key(&format!(" {} ", web.id_string().to_lowercase())),
            Some(browser())
        );
        // Nobody: this machine itself, an empty key, a stranger.
        assert_eq!(directory.talker_of_key("me"), None);
        assert!(directory.talker_of_key("").is_none());
        assert!(directory.talker_of_key("   ").is_none());
        assert!(directory.talker_of_key("not listed").is_none());
        // A machine listed but unproven: its key names it, but it may not talk.
        let mut unproven = machine_row.clone();
        unproven.chat_peer_proof = None;
        directory.update(
            "me",
            vec![row("me", Some(ROOM)), unproven],
            vec![browser_row.clone()],
        );
        assert_eq!(
            directory.talker_of_key("000000000000abf1"),
            None,
            "listed, not proven: nobody talks"
        );
        assert_eq!(directory.talker_of_key(&web.id_string()), Some(browser()));
        // A machine that shares no screen is addressed by its installation
        // id alone — a talker all the same.
        let mut bare = machine_row.clone();
        bare.signaling_device_id = None;
        directory.update("me", vec![row("me", Some(ROOM)), bare], vec![browser_row]);
        assert_eq!(
            directory.talker_of_key(BARE).map(|talker| talker.key()),
            Some(BARE.to_owned())
        );
        assert!(
            directory.talker_of_key("0000000000000001").is_none(),
            "its code is gone with its sharing"
        );
        directory.clear();
        assert!(directory.talker_of_key(BARE).is_none());
    }

    /// 0.22.0: a browser is AROUND while the website keeps seeing its tab —
    /// by this computer's own clock: a first listing counts while its stamp
    /// is fresh, a stamp that grew counts again, a stamp that stayed is no
    /// new sighting, and three minutes after the last growth the tab is gone.
    #[test]
    fn a_browser_is_around_while_its_seen_at_keeps_growing() {
        let (web, other) = (identity("around-web"), identity("around-other"));
        let (web_peer, other_peer) = (web.id_string(), other.id_string());
        let (directory, hands) = timed();
        assert!(!directory.any_browser_around(), "no list: nobody");
        // The first listing counts while its stamp is fresh by this
        // machine's own clock — the website saw the tab a minute ago. One
        // listed with no stamp is not around until its stamp grows.
        let mine = vec![
            browser(&web_peer, ROOM, Some(WALL - 60_000)),
            browser(&other_peer, ROOM, None),
        ];
        directory.update("me", vec![row("me", Some(ROOM))], mine.clone());
        assert!(directory.any_browser_around());
        // Read again and again with the SAME stamps: no growth, and the
        // first listing's three minutes run out.
        hands.pass(2, 0);
        directory.update("me", vec![row("me", Some(ROOM))], mine.clone());
        assert!(
            directory.any_browser_around(),
            "two minutes since the first listing"
        );
        hands.pass(3, 0);
        assert!(
            directory.any_browser_around(),
            "three minutes, to the millisecond"
        );
        hands.pass(3, 1);
        assert!(
            !directory.any_browser_around(),
            "and a millisecond past: the tab was not seen to grow for three minutes"
        );
        // The website stamps the tab again — a minute of its own clock
        // passed for it: the growth is seen when this machine READS it, and
        // three minutes run from that moment on this machine's clock.
        hands.pass(4, 0);
        let grown = vec![
            browser(&web_peer, ROOM, Some(WALL)),
            browser(&other_peer, ROOM, None),
        ];
        directory.update("me", vec![row("me", Some(ROOM))], grown.clone());
        assert!(directory.any_browser_around(), "web's stamp grew");
        hands.pass(6, 59_999);
        directory.update("me", vec![row("me", Some(ROOM))], grown);
        assert!(
            directory.any_browser_around(),
            "the same stamp again is no growth — and none needed: the last one is not three minutes old"
        );
        hands.pass(7, 1);
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&web_peer, ROOM, Some(WALL))],
        );
        assert!(
            !directory.any_browser_around(),
            "three minutes and a millisecond since the growth this machine saw, the same stamp notwithstanding"
        );
        // A stamp that went backwards is no growth; so is one that came to
        // none. Only the clock of this machine counts, never the stamp's
        // own size.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&web_peer, ROOM, Some(1))],
        );
        assert!(!directory.any_browser_around(), "a lesser stamp");
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&web_peer, ROOM, None)],
        );
        assert!(!directory.any_browser_around(), "no stamp any more");
        // None → a stamp IS a growth: the other's, listed without one (not
        // around for it) and then seen with one.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![
                browser(&web_peer, ROOM, Some(1)),
                browser(&other_peer, ROOM, None),
            ],
        );
        assert!(
            !directory.any_browser_around(),
            "listed without a stamp: not around"
        );
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![
                browser(&web_peer, ROOM, Some(1)),
                browser(&other_peer, ROOM, Some(1)),
            ],
        );
        assert!(
            directory.any_browser_around(),
            "seen with a stamp, where it had none"
        );
        // One browser around is enough, whoever else is not: the other's
        // stamp grows, web's does not.
        hands.pass(10, 0);
        let one = vec![
            browser(&web_peer, ROOM, Some(1)),
            browser(&other_peer, ROOM, Some(500_000)),
        ];
        directory.update("me", vec![row("me", Some(ROOM))], one);
        assert!(
            directory.any_browser_around(),
            "the other's grew, web's did not"
        );
        // A browser that went off the list is forgotten. Back with an OLD
        // stamp — a tab closed days ago, listed as long as its sign-in
        // stands — it is a first listing, and NOT around (a review's
        // finding: it opened three minutes of fast drains at every start);
        // back with a fresh one, it is.
        directory.update("me", vec![row("me", Some(ROOM))], Vec::new());
        assert!(!directory.any_browser_around());
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&other_peer, ROOM, Some(500_000))],
        );
        assert!(
            !directory.any_browser_around(),
            "a first listing with an old stamp is not around"
        );
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&other_peer, ROOM, Some(WALL - 1))],
        );
        assert!(
            directory.any_browser_around(),
            "a first listing with a fresh stamp is"
        );
        // An answer that could not read the list moves nothing: what was
        // around stays as around as the clock says.
        hands.pass(12, 0);
        directory.update_machines("me", vec![row("me", Some(ROOM))]);
        assert!(directory.any_browser_around());
        // A GROWTH is not compared with this machine's clock: a stamp from
        // another era, seen to grow, is a tab around all the same.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&other_peer, ROOM, Some(9_000_000_000_000))],
        );
        assert!(directory.any_browser_around());
        assert_eq!(BROWSER_AROUND_WINDOW, Duration::from_secs(3 * 60));
    }

    /// 0.22.0 (a review's finding): a browser's FIRST listing counts as
    /// "around" only while its stamp is fresh by this machine's own clock,
    /// give or take a quarter of an hour — a tab closed days ago stays
    /// listed as long as its sign-in stands, and must not open three minutes
    /// of fast drains at every start.
    #[test]
    fn a_first_listing_is_around_only_while_its_stamp_is_fresh() {
        const WINDOW_MS: u64 = 3 * 60_000;
        const TOLERANCE_MS: u64 = 15 * 60_000;
        assert_eq!(BROWSER_FRESH_TOLERANCE, Duration::from_secs(15 * 60));
        assert!(first_listing_is_fresh(Some(WALL), WALL), "seen now");
        assert!(
            first_listing_is_fresh(Some(WALL - WINDOW_MS - TOLERANCE_MS), WALL),
            "eighteen minutes ago, to the millisecond"
        );
        assert!(
            !first_listing_is_fresh(Some(WALL - WINDOW_MS - TOLERANCE_MS - 1), WALL),
            "and a millisecond more"
        );
        // The bound is the same on both sides: a stamp ahead of this clock
        // is a clock behind the server's, by as much.
        assert!(
            first_listing_is_fresh(Some(WALL + WINDOW_MS + TOLERANCE_MS), WALL),
            "a clock eighteen minutes behind the server's"
        );
        assert!(
            !first_listing_is_fresh(Some(WALL + WINDOW_MS + TOLERANCE_MS + 1), WALL),
            "and a millisecond further"
        );
        assert!(!first_listing_is_fresh(None, WALL), "no stamp is not fresh");
        let web = identity("fresh-web");
        let (directory, _hands) = timed();
        // Listed with a stamp from another day: listed, and no tab around.
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![browser(&web.id_string(), ROOM, Some(WALL - 86_400_000))],
        );
        assert_eq!(directory.browsers().len(), 1);
        assert!(
            !directory.any_browser_around(),
            "a tab closed a day ago is no tab around"
        );
    }

    /// 0.22.0 (a review's finding): the chat node is asked about its
    /// members only after the account's list was read — never off a list
    /// nobody read, and not again after a clear.
    #[test]
    fn the_list_counts_as_read_only_after_a_read_and_not_after_a_clear() {
        let (directory, _hands) = timed();
        assert!(!directory.read_since_clear(), "no read yet");
        directory.update("me", vec![row("me", Some(ROOM))], Vec::new());
        assert!(directory.read_since_clear());
        directory.update_machines("me", vec![row("me", Some(ROOM))]);
        assert!(
            directory.read_since_clear(),
            "a read that could not read the browsers is a read"
        );
        directory.clear();
        assert!(
            !directory.read_since_clear(),
            "cleared: nobody is named until the next read"
        );
        directory.update("me", vec![row("me", Some(ROOM))], Vec::new());
        assert!(directory.read_since_clear());
        assert!(!AccountDirectory::default().read_since_clear());
    }

    /// 0.22.0: what a browser is called outside the rail — the directory's
    /// name without " (browser)", then " · website"; two of one name are
    /// told apart by the last six characters of their peer ids.
    #[test]
    fn a_browser_is_called_by_its_name_without_the_suffix_then_website() {
        let (a, b, c) = (
            identity("shown-a"),
            identity("shown-b"),
            identity("shown-c"),
        );
        let (pa, pb, pc) = (a.id_string(), b.id_string(), c.id_string());
        let directory = AccountDirectory::default();
        directory.update(
            "me",
            vec![row("me", Some(ROOM))],
            vec![
                AccountBrowserDto {
                    name: "fleetowner (browser)".into(),
                    ..browser(&pa, ROOM, None)
                },
                AccountBrowserDto {
                    name: "fleetowner (browser)".into(),
                    ..browser(&pb, ROOM, None)
                },
                AccountBrowserDto {
                    name: "other (browser) (browser)".into(),
                    ..browser(&pc, ROOM, None)
                },
            ],
        );
        fn tail(peer: &str) -> &str {
            peer.get(peer.len() - 6..).unwrap_or(peer)
        }
        assert_eq!(
            directory.browser_shown_name(&pa),
            Some(format!("fleetowner {} · website", tail(&pa)))
        );
        assert_eq!(
            directory.browser_shown_name(&pb),
            Some(format!("fleetowner {} · website", tail(&pb)))
        );
        assert_eq!(
            directory.browser_shown_name(&pc),
            Some("other (browser) · website".to_owned()),
            "exactly the suffix goes, and only at the end"
        );
        assert_eq!(
            directory.browser_shown_name(&pa.to_uppercase()),
            directory.browser_shown_name(&pa),
            "a peer id in any case of letter"
        );
        assert_eq!(
            directory.browser_shown_name("12D3KooWnobody"),
            None,
            "a peer id the list does not name"
        );
    }

    /// 0.22.0: a browser the list no longer names is handed to the node
    /// once, and a list nobody could read for ten minutes admits nobody.
    #[test]
    fn a_browser_the_list_no_longer_names_is_evicted_once_and_a_stale_list_admits_nobody() {
        let (web, other) = (identity("evict-web"), identity("evict-other"));
        let (web_peer, other_peer) = (web.id_string(), other.id_string());
        let at = 1_800_000_000_000;
        let machines = vec![row("me", Some(ROOM))];
        let (directory, hands) = timed();
        assert!(
            directory.take_evicted().is_empty(),
            "nothing was ever listed"
        );
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert!(
            directory.take_evicted().is_empty(),
            "a first listing puts nobody out"
        );
        assert_eq!(
            directory.browser_of_chat(ROOM, &web_peer).map(|b| b.peer),
            Some(web_peer.clone())
        );
        // Nine minutes and fifty-nine seconds on, the list still admits.
        hands.pass(9, 59_000);
        assert!(directory.browser_of_chat(ROOM, &web_peer).is_some());
        hands.pass(10, 0);
        assert!(
            directory.browser_of_chat(ROOM, &web_peer).is_some(),
            "ten minutes, to the millisecond"
        );
        hands.pass(10, 1);
        assert!(
            directory.browser_of_chat(ROOM, &web_peer).is_none(),
            "past it: a list nobody re-read for ten minutes admits nobody"
        );
        assert_eq!(directory.talker_of_chat(ROOM, &web_peer), None);
        // …and is still the window's list, for the window to mark offline.
        assert_eq!(directory.browsers().len(), 1);
        assert!(directory.browser_listed(&web_peer));
        assert_eq!(
            directory.browser_by_key(&web_peer).map(|b| b.peer),
            Some(web_peer.clone())
        );
        assert!(
            directory.take_evicted().is_empty(),
            "aging out is no eviction: it was not put out"
        );
        // Read again — the same list, the same proof: young again.
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert!(directory.browser_of_chat(ROOM, &web_peer).is_some());
        assert_eq!(BROWSER_LIST_MAX_AGE, Duration::from_secs(10 * 60));
        // An answer that could not read the browsers keeps them AS THEY
        // WERE, age included: it is no re-read, and the clock does not
        // start again for it.
        hands.pass(14, 0);
        directory.update_machines("me", machines.clone());
        assert!(
            directory.browser_of_chat(ROOM, &web_peer).is_some(),
            "four minutes: still young"
        );
        hands.pass(20, 2);
        directory.update_machines("me", machines.clone());
        assert!(
            directory.browser_of_chat(ROOM, &web_peer).is_none(),
            "kept is not re-read: ten minutes after the last READ, and a millisecond"
        );
        assert!(
            directory.take_evicted().is_empty(),
            "an unreadable answer puts nobody out"
        );
        // Two listed; one goes: it is handed over once.
        hands.pass(21, 0);
        directory.update(
            "me",
            machines.clone(),
            vec![
                proven_browser(&web, ROOM, at),
                proven_browser(&other, ROOM, at),
            ],
        );
        assert!(directory.take_evicted().is_empty());
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert_eq!(directory.take_evicted(), vec![other_peer.clone()]);
        assert!(directory.take_evicted().is_empty(), "once");
        // A browser that never came back is not handed over twice.
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert!(directory.take_evicted().is_empty());
        // A row listed twice, then gone: once, not twice.
        directory.update(
            "me",
            machines.clone(),
            vec![
                proven_browser(&web, ROOM, at),
                proven_browser(&other, ROOM, at),
                proven_browser(&other, ROOM, at),
            ],
        );
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert_eq!(directory.take_evicted(), vec![other_peer.clone()]);
        // None listed — a real answer: every browser goes.
        directory.update("me", machines.clone(), Vec::new());
        assert_eq!(directory.take_evicted(), vec![web_peer.clone()]);
        assert!(directory.browsers().is_empty());
        // The list dropped (the account ended): the same.
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        directory.clear();
        assert_eq!(directory.take_evicted(), vec![web_peer.clone()]);
        assert!(!directory.browser_listed(&web_peer));
        // A list of another room replaces the browsers with it: what was
        // this room's goes, whoever that room's list names now.
        directory.update("me", machines.clone(), vec![proven_browser(&web, ROOM, at)]);
        assert!(directory.take_evicted().is_empty());
        directory.update(
            "me",
            vec![row("me", Some(OTHER_ROOM))],
            vec![proven_browser(&other, OTHER_ROOM, at)],
        );
        assert_eq!(directory.take_evicted(), vec![web_peer.clone()]);
        assert!(!directory.browser_listed(&web_peer));
        assert_eq!(
            directory
                .browser_of_chat(OTHER_ROOM, &other_peer)
                .map(|b| b.peer),
            Some(other_peer.clone()),
            "the other room's browser, listed for that room now"
        );
        assert_eq!(
            directory.browser_of_chat(OTHER_ROOM, &web_peer),
            None,
            "and not this one any more"
        );
    }

    /// 0.22.0: a computer that is off costs no address request — the chat
    /// node asks whether the account server heard from a machine lately,
    /// and only a machine that proves the identity is its own is ever said
    /// to be off.
    #[test]
    fn a_machine_is_on_while_the_account_server_heard_from_lately() {
        let directory = AccountDirectory::default();
        let node = identity("online-node");
        let peer = node.id_string();
        // Nobody's, or unproven: not known to be off — answered on, so the
        // node warms the mesh as it always did.
        assert!(directory.peer_online(&peer), "no list");
        let mut machine_row = row(BARE, Some(ROOM));
        machine_row.signaling_device_id = Some("0000000000000001".to_owned());
        machine_row.chat_peer_id = Some(peer.clone());
        machine_row.last_seen_at_ms = Some(0);
        listed(
            &directory,
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
        );
        assert!(
            directory.peer_online(&peer),
            "a claim with no proof says nothing"
        );
        machine_row.chat_peer_proof =
            Some(crate::agent_dm::ownership_proof_of(&node, BARE).unwrap());
        let now = crate::chat::now_ms();
        assert_eq!(
            ONLINE_WINDOW_MS, 150_000,
            "two heartbeats and one read of the list"
        );
        // The rail's one figure — the window's and the agent's — so the
        // three cannot drift apart.
        assert_eq!(
            ONLINE_WINDOW_MS,
            crate::agent::tools::ACCOUNT_ONLINE_WINDOW_MS
        );
        // The rule itself, to the millisecond: heard from just inside the
        // window is on; on its very edge, and past it, off; no stamp at
        // all is not off, nor a stamp from ahead (clocks differ).
        let minute = 60_000;
        assert!(heard_lately(Some(now), now));
        assert!(
            heard_lately(Some(now - ONLINE_WINDOW_MS + 1), now),
            "the window's last millisecond"
        );
        assert!(
            !heard_lately(Some(now - ONLINE_WINDOW_MS), now),
            "on its edge"
        );
        assert!(!heard_lately(Some(1), now), "from another era");
        assert!(heard_lately(None, now), "no stamp is not off");
        assert!(
            heard_lately(Some(now + minute), now),
            "from ahead is not off"
        );
        // And read off the list — with a margin a live clock cannot eat: a
        // minute inside the window is on…
        machine_row.last_seen_at_ms = Some(now - ONLINE_WINDOW_MS + minute);
        listed(
            &directory,
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
        );
        assert!(
            directory.peer_online(&peer),
            "heard from a minute inside the window"
        );
        // …and a minute outside it is off: the one answer that saves a
        // request.
        machine_row.last_seen_at_ms = Some(now - ONLINE_WINDOW_MS - minute);
        listed(
            &directory,
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
        );
        assert!(
            !directory.peer_online(&peer),
            "not heard from for a minute past the window"
        );
        // No stamp at all is not "off": unknown is the node's own default.
        machine_row.last_seen_at_ms = None;
        listed(
            &directory,
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
        );
        assert!(directory.peer_online(&peer));
        // A stamp from ahead (a clock that differs) is not "off" either.
        machine_row.last_seen_at_ms = Some(now + 3_600_000);
        listed(
            &directory,
            "me",
            vec![row("me", Some(ROOM)), machine_row.clone()],
        );
        assert!(directory.peer_online(&peer));
        // Dropped list: nothing is known to be off.
        directory.clear();
        assert!(directory.peer_online(&peer));
    }

    /// 0.22.0: a browser is never a machine. Listed, proven, in the room,
    /// it is in no list the machines have — the rail's, the assistant's,
    /// a key's, a chat identity's — so nothing that works by a machine (an
    /// update order, a removal, a Commander tab, an ask, a stop) can take
    /// it; and the window hears exactly its three words.
    #[test]
    fn a_browser_is_never_a_machine() {
        let web = identity("never-a-machine");
        let (directory, _hands) = timed();
        let listed_browser = proven_browser(&web, ROOM, 1_800_000_000_000);
        let machines = vec![row("me", Some(ROOM)), row(BARE, Some(ROOM))];
        directory.update("me", machines.clone(), vec![listed_browser.clone()]);
        assert_eq!(
            directory
                .machines()
                .iter()
                .map(|machine| machine.installation_id.as_str())
                .collect::<Vec<_>>(),
            vec!["me", BARE],
            "the machines, and only they"
        );
        assert_eq!(
            directory
                .room_machines()
                .iter()
                .map(|machine| machine.installation_id.clone())
                .collect::<Vec<_>>(),
            vec![BARE.to_owned()],
            "the assistant's list of who may be asked"
        );
        let key = listed_browser.key();
        assert!(
            directory.machine_by_key(&key).is_none(),
            "no machine is addressed by it"
        );
        assert!(directory.machine_by_key(&web.id_string()).is_none());
        assert!(
            directory.chat_peer_of(&key).is_none(),
            "no agent is reached through it"
        );
        assert!(
            directory.lookup(&key).is_none(),
            "it vouches no join as a machine"
        );
        assert!(directory.installation_of_device(&key).is_none());
        assert_eq!(
            directory
                .talker_of_chat(ROOM, &web.id_string())
                .map(|talker| talker.key()),
            Some(key.clone()),
            "it is a talker, and only a talker"
        );
        // The window's shape: a bare row of three words — the proof and the
        // room never cross.
        let sent = serde_json::to_value(&listed_browser).unwrap();
        assert_eq!(
            sent,
            serde_json::json!({
                "peer": web.id_string(),
                "name": "alice (browser)",
                "seen_at_ms": 1_800_000_000_000u64,
            })
        );
        let mut unseen = listed_browser.clone();
        unseen.seen_at_ms = None;
        assert_eq!(
            serde_json::to_value(&unseen).unwrap()["seen_at_ms"],
            serde_json::Value::Null
        );
    }
}
