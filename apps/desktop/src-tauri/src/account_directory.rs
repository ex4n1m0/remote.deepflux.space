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

use std::sync::Mutex;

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

/// One read of the directory: the rows, and the room they belong to.
#[derive(Default)]
struct Snapshot {
    machines: Vec<AccountMachineDto>,
    room: Option<String>,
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

/// Latest-wins snapshot of the account's machines.
#[derive(Default)]
pub struct AccountDirectory {
    snapshot: Mutex<Snapshot>,
}

impl AccountDirectory {
    /// Replace the snapshot (poller only). `own_installation_id` marks the
    /// self row for the rail. The room is the server's word from the rows
    /// ([`AccountMachineDto::room_id`]); an empty list is in no room.
    pub fn update(&self, own_installation_id: &str, rows: Vec<AccountMachineDto>) {
        let room = rows.iter().find_map(|m| m.room_id.clone());
        let mut rows = rows;
        for row in &mut rows {
            row.is_self = row.installation_id == own_installation_id;
        }
        let mut snapshot = self.snapshot.lock().expect("account directory");
        snapshot.machines = rows;
        snapshot.room = room;
    }

    /// Current rows (the rail command).
    pub fn machines(&self) -> Vec<AccountMachineDto> {
        self.snapshot
            .lock()
            .expect("account directory")
            .machines
            .clone()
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
    /// vouches for it, whenever it was read.
    pub fn clear(&self) {
        *self.snapshot.lock().expect("account directory") = Snapshot::default();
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
    /// another room, an unproven or a doubled claim — nobody.
    pub fn machine_of_chat(&self, room: &str, peer: &str) -> Option<AccountMachineDto> {
        let guard = self.snapshot.lock().expect("account directory");
        if guard.room.as_deref() != Some(room) {
            return None;
        }
        let mut found: Option<&AccountMachineDto> = None;
        for machine in guard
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
        found.cloned()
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
        let key = key.trim();
        if key.is_empty() {
            return None;
        }
        let guard = self.snapshot.lock().expect("account directory");
        let mut found = guard
            .machines
            .iter()
            .filter(|m| !m.is_self && m.addressable() && m.is_key(key));
        let machine = found.next()?;
        found.next().is_none().then(|| machine.clone())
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
        directory.update(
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
        directory.update("Me", vec![row("Me", Some("ab")), bare, twin]);
        assert!(
            directory.machine_by_key(BARE).is_none(),
            "the id and its lower-case twin differ in case alone"
        );
        assert!(directory.machine_by_key(&BARE.to_lowercase()).is_none());
        // The other machines of the room, and only those.
        directory.update("Me", vec![row("Me", Some("ab")), with_code]);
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
            directory.update("Me", vec![row("Me", Some("ab")), row(id, Some("ab"))]);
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
        directory.update("Me", vec![row("Me", Some("ab")), too_long]);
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
        directory.update("Me", vec![row("Me", Some("ab")), odd]);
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
        directory.update("me", vec![row("me", Some("ab")), row("other", Some("ab"))]);
        assert_eq!(directory.room().as_deref(), Some("ab"));
        assert!(directory.lookup("other").is_some());
        // Another room's answer replaces both together.
        directory.update("me", vec![row("me", Some("cd"))]);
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
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone()]);
        // Claimed, not proven: nobody.
        assert_eq!(directory.machine_of_chat("ab", &id), None);
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        pal_row.chat_peer_proof = Some(proof_of.clone());
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone()]);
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
        directory.update(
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
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone(), twin]);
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
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone()]);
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
}
