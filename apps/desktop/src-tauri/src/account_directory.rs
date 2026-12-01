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
    /// the rail's connect key. Null = online-but-not-controllable.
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
    /// with a machine's agent ([`AccountDirectory::talkable_in`]); never
    /// sent to the window.
    #[serde(skip)]
    pub chat_peer_id: Option<String>,
    #[serde(skip)]
    pub chat_peer_proof: Option<String>,
}

/// One read of the directory: the rows, and the room they belong to.
#[derive(Default)]
struct Snapshot {
    machines: Vec<AccountMachineDto>,
    room: Option<String>,
}

impl AccountMachineDto {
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
    /// stale "same account" view immediately). ADR-019: a changed room word
    /// drops it too, so the previous room's list never vouches for the new
    /// one.
    pub fn clear(&self) {
        *self.snapshot.lock().expect("account directory") = Snapshot::default();
    }

    /// ADR-019 step 3: the machine of this room whose chat node is `peer` —
    /// the one this machine may talk to the agent of. The list must be
    /// `room`'s; the machine must prove the identity is its own, must share
    /// a device code (no code, no conversation in the window), and must be
    /// the only one that proves it. Fail closed: an empty or dropped list, a
    /// list of another room, an unproven or a doubled claim — nobody.
    pub fn talkable_in(&self, room: &str, peer: &str) -> Option<AccountMachineDto> {
        let guard = self.snapshot.lock().expect("account directory");
        if guard.room.as_deref() != Some(room) {
            return None;
        }
        let mut found: Option<&AccountMachineDto> = None;
        for machine in guard
            .machines
            .iter()
            .filter(|m| !m.is_self && m.chat_peer_id.as_deref() == Some(peer))
        {
            if !machine.proves_its_chat_identity() || machine.signaling_device_id.is_none() {
                continue; // a claim that does not prove itself is not a claim
            }
            if found.is_some() {
                return None; // two machines prove one identity: nobody's
            }
            found = Some(machine);
        }
        found.cloned()
    }

    /// ADR-019 step 3: the chat identity to talk to the agent of the machine
    /// with the signaling code `device` — only when that machine is
    /// talkable (see [`Self::talkable_in`]). The list's lock is let go before
    /// that is asked: it takes the same lock.
    pub fn chat_peer_of_device(&self, device: &str) -> Option<String> {
        let (room, peer) = {
            let guard = self.snapshot.lock().expect("account directory");
            let machine = guard
                .machines
                .iter()
                .find(|m| !m.is_self && m.signaling_device_id.as_deref() == Some(device))?;
            (guard.room.clone(), machine.chat_peer_id.clone())
        };
        let peer = peer?;
        self.talkable_in(&room?, &peer).map(|_| peer)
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
        }
    }

    /// `chat_peer_of_device` on its own thread, under a time limit: its first
    /// cut took the list's lock and then asked for it again — and never
    /// returned.
    fn identity_of(directory: &std::sync::Arc<AccountDirectory>, device: &str) -> Option<String> {
        let (tx, rx) = std::sync::mpsc::channel();
        let directory = directory.clone();
        let device = device.to_owned();
        std::thread::spawn(move || {
            let _ = tx.send(directory.chat_peer_of_device(&device));
        });
        rx.recv_timeout(std::time::Duration::from_secs(5))
            .expect("the lookup returns — it must not wait on the list's lock")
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
            let installation = "pal"; // the row's own installation id
            (
                crate::agent_dm::ownership_proof_of(&id, installation).unwrap(),
                id.id_string(),
            )
        };
        let mut pal_row = row("pal", Some("ab"));
        pal_row.signaling_device_id = Some("0000000000000001".to_owned());
        pal_row.chat_peer_id = Some(id.clone());
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone()]);
        // Claimed, not proven: nobody.
        assert_eq!(directory.talkable_in("ab", &id), None);
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        pal_row.chat_peer_proof = Some(proof_of.clone());
        directory.update("me", vec![row("me", Some("ab")), pal_row.clone()]);
        assert_eq!(
            directory.talkable_in("ab", &id).map(|m| m.installation_id),
            Some("pal".to_owned())
        );
        assert_eq!(
            identity_of(&directory, "0000000000000001"),
            Some(id.clone())
        );
        // Another room's list: nobody — even for the proven machine.
        assert_eq!(directory.talkable_in("cd", &id), None);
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
                .talkable_in("ab", &stranger.id_string())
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
            directory.talkable_in("ab", &id),
            None,
            "two provers: nobody's"
        );
        assert_eq!(identity_of(&directory, "0000000000000001"), None);
        // A machine that proves the identity but shares no code is not talkable.
        pal_row.signaling_device_id = None;
        directory.update("me", vec![row("me", Some("ab")), pal_row]);
        assert_eq!(directory.talkable_in("ab", &id), None);

        // The window never sees the room of a row.
        let json = serde_json::to_string(&row("me", Some("ROOM-OF-THE-ROW"))).unwrap();
        assert!(json.contains("\"installation_id\":\"me\""), "{json}");
        assert!(!json.contains("ROOM-OF-THE-ROW"), "{json}");
    }
}
