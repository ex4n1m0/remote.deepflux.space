//! Room protocol: ONE global community room per global key.
//!
//! - The room id is deterministic: SHA256("OH1-room-v1" | gk). Dev and
//!   production global keys therefore address separate rooms.
//! - The first member HOSTS: it mints a random room key and registers a
//!   signed, TTL'd host record on the hub (`/api/room`). Membership is
//!   granted to anyone proving knowledge of the GK — that is the entire
//!   admission ceremony.
//! - The host delivers the room key (GK-sealed per guest) plus the member
//!   list, broadcasts membership updates on join/leave, and is the only
//!   role that can rotate the key.
//! - Delivery is a mesh: every member seals one frame and the transport
//!   sends it to each member directly. The host going offline pauses new
//!   joins (until a key-holding member takes the record over) but not
//!   chat between connected members.

use crate::crypto::{self, Key, RoomCrypto, RoomId, Sealed};
use libp2p::PeerId;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub enum Envelope {
    /// Guest -> host: admission request with GK proof for the global room.
    Join {
        room_id_hex: String,
        guest_id: String,
        guest_nonce_b64: String,
        guest_proof_b64: String,
        /// Display name the joiner wants to be known by.
        name: String,
        /// Pin deviation #9 (DeepMulti, ADR-019): the account's word for
        /// this joiner ([`JoinVoucher`]). Absent where the source's rule
        /// holds — whoever proves the room key may join.
        #[serde(default)]
        voucher: Option<JoinVoucher>,
    },
    /// Host -> guest: the room key GK-sealed for the recipient, plus the
    /// current member list (peer ids, including the recipient).
    KeyDelivery {
        room_id_hex: String,
        epoch: u64,
        key_ct_b64: String,
        members: Vec<MemberInfo>,
    },
    /// Host -> members: the current member list, sealed under the room key
    /// (only members may learn membership).
    Members {
        frame: Sealed,
    },
    /// Any member: a sealed chat frame (main room: sent to every member;
    /// DMs: sent only to the peer).
    Chat {
        frame: Sealed,
    },
    /// Peer -> peer: open (or re-open) a private two-person room. The key
    /// is GK-sealed for the recipient only; delivered directly, never
    /// fanned out, so other members learn nothing.
    DmInvite {
        room_id_hex: String,
        key_ct_b64: String,
    },
    /// Host -> members: rotation payload sealed under the current key.
    Rotate {
        frame: Sealed,
    },
    /// Any member: request that everyone wipes their local message history
    /// for this room. Sealed like a chat frame (kind `clear`) so only room
    /// members can issue it.
    Clear {
        frame: Sealed,
    },
    /// Member -> members: leaving the room.
    Leave {
        room_id_hex: String,
    },
    Ack,
    Error {
        message: String,
    },
}

/// Pin deviation #9 (DeepMulti, ADR-019): the account's word for a joiner.
/// With a join gate set ([`Rooms::set_join_hooks`]) the host lets a Join
/// through only when it carries this — the account DEVICE's Ed25519
/// signature over [`join_voucher_message`] — and the shell says that
/// device is a machine of the room. A Join without one, with a bad one,
/// or from a device the shell does not allow gets ONE answer, before
/// anything else about the room is looked at: the reply says nothing
/// about whether this node is in that room (a different refusal for
/// "not my room" and "wrong proof" is a way to try room words against
/// a known member, at the speed of the slow hash and past every server
/// limit).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct JoinVoucher {
    /// The device key's 32 raw bytes, base64.
    pub device_pub_key_b64: String,
    /// The device key's signature over [`join_voucher_message`], base64.
    pub sig_b64: String,
}

/// Pin deviation #9: the one answer a host gives a Join that is not vouched.
pub const JOIN_REFUSED: &str = "join refused";

/// Pin deviation #9: what a join voucher signs.
pub fn join_voucher_message(room_id_hex: &str, guest_id: &str, guest_nonce_b64: &str) -> Vec<u8> {
    let mut v = b"OH1-join-voucher-v1|".to_vec();
    v.extend_from_slice(room_id_hex.as_bytes());
    v.push(b'|');
    v.extend_from_slice(guest_id.as_bytes());
    v.push(b'|');
    v.extend_from_slice(guest_nonce_b64.as_bytes());
    v
}

/// Pin deviation #9: the host asks whether a device (its public key)
/// is a machine of the room. The shell knows: it derives the installation
/// from the key and looks it up in the account's list.
///
/// Pin deviation #12 (DeepMulti, the browser client): the gate also hears
/// which guest the Join claims to be (`guest_id`). A browser's chat key IS
/// its identity and vouches its own Join, so the shell admits one only when
/// [`crate::identity::peer_id_of`] of the key is that guest and the guest is
/// a listed browser of this room — and for every join the voucher's key must
/// belong to the guest it vouches, which the source never compared: a listed
/// key could vouch a join under another guest id.
pub type JoinGate = std::sync::Arc<dyn Fn(&[u8; 32], &str) -> bool + Send + Sync>;

/// Pin deviation #11 (DeepMulti, ADR-019 step 3): whether the chat identity
/// `peer` may talk to this node in a DIRECT message at all. The shell
/// decides (a machine of its room, vouched when it joined); it is asked
/// before an invite or a frame is looked at, so anyone else is answered
/// nothing at all. Pin deviation #12: it is asked of a line or a clear of
/// the ROOM too, and of every member's seat after a start
/// ([`Rooms::unadmitted_members`]).
pub type DmGate = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Pin deviation #12: told, on the node's own task, each time an envelope —
/// a direct message's, or a line of the room's — of an identity the DM gate
/// does not admit is HELD rather than dropped ([`Rooms::replay_held`]) — with
/// that chat identity, base58. The shell reads its directory again when it
/// hears this: the sender is usually one its list has not caught up with yet.
/// It must not block.
pub type DmHeld = std::sync::Arc<dyn Fn(&str) + Send + Sync>;

/// Pin deviation #11: the largest direct-message frame this node opens, as
/// base64 (the shell sends at most 8 KiB of text in one).
pub const DM_FRAME_MAX_B64: usize = 64 * 1024;

/// Pin deviation #12: how long a held envelope waits for its
/// sender to be admitted, from the moment it arrived.
pub const DM_HOLD: Duration = Duration::from_secs(90);
/// Pin deviation #12: at most this many envelopes are held for one sender —
/// its oldest gives way.
pub const DM_HELD_PER_PEER: usize = 16;
/// Pin deviation #12: … and for at most this many senders — the oldest
/// envelope held gives way, whoever sent it.
pub const DM_HELD_PEERS: usize = 32;
/// Pin deviation #12: … and at most this many evicted senders are remembered;
/// the longest-ago eviction gives way.
pub const EVICTED_MAX: usize = 64;

/// Pin deviation #9: the voucher for a Join this node is about to send —
/// (room id hex, this node's peer id, the Join's nonce).
pub type VoucherSigner =
    std::sync::Arc<dyn Fn(&str, &str, &[u8; 16]) -> Option<JoinVoucher> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Role {
    Host,
    Guest,
}

pub struct RoomState {
    pub crypto: RoomCrypto,
    pub role: Role,
    /// Who currently hosts the room (ourselves when we host).
    pub host: PeerId,
    /// Known members: peer id -> display name (including ourselves).
    /// Maintained by the host authoritatively; guests apply host-sent
    /// lists.
    pub members: HashMap<String, String>,
    /// Outgoing sequence numbers are wall-clock seeded so they survive
    /// restarts without persistence (receiver replay guard).
    pub my_seq: u64,
    /// Highest sequence seen per sender (anti-replay).
    seen_seq: HashMap<String, u64>,
    /// A real room key has been installed (vs. the pre-join placeholder).
    has_key: bool,
}

impl RoomState {
    fn new(crypto: RoomCrypto, role: Role, host: PeerId, my_id: &str, has_key: bool) -> Self {
        let mut members = HashMap::new();
        members.insert(my_id.to_string(), String::new());
        Self {
            crypto,
            role,
            host,
            members,
            my_seq: now_seed(),
            seen_seq: HashMap::new(),
            has_key,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct MemberInfo {
    pub peer: String,
    pub name: String,
}

/// An ephemeral two-person room. Memory-only by design: never persisted,
/// so it disappears when both sides are offline.
pub struct DmRoom {
    pub peer: PeerId,
    pub crypto: RoomCrypto,
    pub my_seq: u64,
    seen_seq: u64,
}

/// Pin deviation #12: an envelope — a direct message's, or a line of the
/// room's — that arrived from an identity the DM gate did not admit, kept for
/// [`Rooms::replay_held`] in the order everything was held.
struct HeldDm {
    from: PeerId,
    envelope: Envelope,
    at: Instant,
}

pub struct Rooms {
    gk: Key,
    my_id: String,
    my_name: String,
    room_hex: String,
    room: Option<RoomState>,
    dms: HashMap<String, DmRoom>,
    /// The host we last sent a Join to. A FIRST KeyDelivery is only
    /// accepted from this peer: the GK (public for the earth room) lets
    /// anyone seal a key, so an unrestricted handler would let a stranger
    /// hand us their own room key and hijack the session.
    expect_host: Option<PeerId>,
    /// Our join was refused because the room is sealed (rotated under a
    /// key we never held). Session latch: stops the join retry loop and
    /// tells the UI the door is closed.
    pub sealed: bool,
    /// Pin deviation #9: how many times the host we asked answered our
    /// Join with the one refusal since this join began — the shell did not
    /// (yet) have us in its list of the room. The join flow reads it and
    /// sends again sooner (net.rs), a bounded number of times.
    join_refusals: u32,
    /// Pin deviation #9: with a gate, a Join needs a voucher the shell
    /// allows; with a signer, the Joins we send carry one. Both `None` is
    /// the source's rule.
    join_gate: Option<JoinGate>,
    voucher_signer: Option<VoucherSigner>,
    /// Pin deviation #11: with a gate, only a chat identity the shell
    /// allows may talk to this node in a direct message.
    dm_gate: Option<DmGate>,
    /// Pin deviation #12: the chat identities the shell evicted, oldest
    /// first — no longer of the room by its list ([`Rooms::evict`]). Their
    /// later chat frames are dropped; bounded at [`EVICTED_MAX`].
    evicted: VecDeque<String>,
    /// Pin deviation #12: envelopes held for senders the DM gate did not
    /// admit when they arrived — direct messages', and lines of the room's
    /// ([`Rooms::replay_held`]).
    held: Vec<HeldDm>,
    dm_held: Option<DmHeld>,
}

#[derive(Debug, Clone)]
pub enum RoomEvent {
    /// Outgoing envelope for the transport to deliver to `peer`.
    Send {
        peer: PeerId,
        envelope: Envelope,
    },
    /// The room became usable (key installed / minted).
    RoomReady {
        room_id_hex: String,
        host: PeerId,
        role: Role,
        epoch: u64,
    },
    /// Plaintext chat message received.
    Message {
        room_id_hex: String,
        sender: String,
        body: Vec<u8>,
        epoch: u64,
    },
    /// The member list changed.
    MembersChanged {
        room_id_hex: String,
        members: Vec<MemberInfo>,
    },
    /// Every participant should wipe its local message history.
    MessagesCleared {
        room_id_hex: String,
    },
    /// A key rotation was applied.
    Rotated {
        room_id_hex: String,
        new_epoch: u64,
    },
    /// The host refused our join: the room was sealed by a key rotation
    /// and we are not one of its members.
    Sealed,
    ProtocolError {
        context: String,
    },
}

/// Deterministic room id for a global key: hex(SHA256("OH1-room-v1" | gk)
/// truncated to the 16-byte RoomId).
pub fn global_room_hex(gk: &Key) -> String {
    let mut h = Sha256::new();
    h.update(b"OH1-room-v1|");
    h.update(gk);
    hex::encode(&h.finalize()[..16])
}

/// Canonical form of a passcode word: surrounding whitespace stripped,
/// Unicode-lowercased, so "Secret" and "secret " address the same room.
pub fn normalize_passcode(word: &str) -> String {
    word.trim().to_lowercase()
}

/// Effective community key for an optional room word.
///
/// Empty/blank word -> the GK unchanged. A word mixes into the
/// derivation, producing a parallel room universe: same word + same
/// binary -> same room, different word -> different room, and the word
/// itself never crosses the network (only hashes of it do). Since 1.1.0
/// the stretch is Argon2id (64 MiB, t=3, p=1) — memory-hard, so GPU/ASIC
/// dictionary scanning pays orders of magnitude more per candidate than
/// the old chained-SHA256 loop. Still convenience isolation rather than
/// strong access control: pick long random words (the app generates
/// them). The web portal mirrors these exact parameters.
pub fn effective_gk(gk: &Key, word: Option<&str>) -> Key {
    let Some(word) = word else { return *gk };
    let word = normalize_passcode(word);
    if word.is_empty() {
        return *gk;
    }
    let mut h = Sha256::new();
    h.update(b"OH1-pass-v2|");
    h.update(gk);
    h.update(word.as_bytes());
    let salt = h.finalize();
    let params = argon2::Params::new(65_536, 3, 1, Some(32)).expect("valid Argon2id parameters");
    let argon = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut out = Key::default();
    argon
        .hash_password_into(word.as_bytes(), &salt, &mut out)
        .expect("argon2 derives 32 bytes");
    out
}

#[derive(Serialize, Deserialize)]
struct MembersPayload {
    members: Vec<MemberInfo>,
}

impl Rooms {
    pub fn new(gk: Key, my_id: String, my_name: String) -> Self {
        let my_name = sanitize_name(&my_name);
        let room_hex = global_room_hex(&gk);
        Self {
            gk,
            my_id,
            my_name,
            room_hex,
            room: None,
            dms: HashMap::new(),
            expect_host: None,
            sealed: false,
            join_refusals: 0,
            join_gate: None,
            voucher_signer: None,
            dm_gate: None,
            evicted: VecDeque::new(),
            held: Vec::new(),
            dm_held: None,
        }
    }

    /// Pin deviation #9: who may join us (`gate` — the host asks the shell
    /// about the device behind a voucher, and (pin deviation #12) the guest
    /// it claims to be) and how our own Joins are vouched (`signer`).
    pub fn set_join_hooks(&mut self, gate: Option<JoinGate>, signer: Option<VoucherSigner>) {
        self.join_gate = gate;
        self.voucher_signer = signer;
    }

    /// Pin deviation #11: who may talk to this node in a direct message.
    pub fn set_dm_gate(&mut self, gate: Option<DmGate>) {
        self.dm_gate = gate;
    }

    /// Pin deviation #12: who is told that a direct-message envelope was
    /// held ([`DmHeld`]).
    pub fn set_dm_held_hook(&mut self, hook: Option<DmHeld>) {
        self.dm_held = hook;
    }

    /// Pin deviation #11: may this chat identity talk to us in a direct
    /// message? Pin deviation #12: may it talk to us AT ALL — a line or a
    /// clear of the room is admitted by it too, and a member's seat is
    /// weighed by it ([`Rooms::unadmitted_members`]). Without a gate (the
    /// source's rule): anyone.
    fn dm_allowed(&self, peer: &PeerId) -> bool {
        self.dm_gate
            .as_ref()
            .is_none_or(|gate| gate(&peer.to_string()))
    }

    /// Pin deviation #11: a direct-message frame is the conversation's
    /// only if it came from that conversation's other party AND names
    /// that party: the transport's peer is what counts, the frame's own
    /// name is the sealer's claim.
    fn dm_frame_is_from_the_party(&self, room_id_hex: &str, from: &PeerId, sender: &str) -> bool {
        self.dms
            .get(room_id_hex)
            .is_some_and(|dm| dm.peer == *from && dm.peer.to_string() == sender)
    }

    /// Pin deviation #9: does this Join carry a voucher the gate allows?
    /// The signature is checked over the join's own room, guest and
    /// nonce, so a voucher cannot be moved to another join. Pin deviation
    /// #12: the gate is asked about the key AND the guest the join claims.
    fn voucher_allows(
        gate: &JoinGate,
        voucher: Option<&JoinVoucher>,
        room_id_hex: &str,
        guest_id: &str,
        guest_nonce_b64: &str,
    ) -> bool {
        let Some(voucher) = voucher else {
            return false;
        };
        let (Ok(public_key), Ok(signature)) = (
            crypto::base64_decode(&voucher.device_pub_key_b64),
            crypto::base64_decode(&voucher.sig_b64),
        ) else {
            return false;
        };
        let Ok(device_key) = public_key.as_slice().try_into() else {
            return false;
        };
        let Ok(public_key) = libp2p::identity::ed25519::PublicKey::try_from_bytes(&public_key)
        else {
            return false;
        };
        public_key.verify(
            &join_voucher_message(room_id_hex, guest_id, guest_nonce_b64),
            &signature,
        ) && gate(&device_key, guest_id)
    }

    /// Record the host a Join envelope is being sent to (gates the first
    /// KeyDelivery we accept).
    pub fn set_join_target(&mut self, host: &PeerId) {
        // Pin deviation #9: a refusal of another host does not count against
        // this one — the room's record moved, and this join begins again.
        if self.expect_host != Some(*host) {
            self.join_refusals = 0;
        }
        self.expect_host = Some(*host);
    }

    pub fn my_id(&self) -> &str {
        &self.my_id
    }

    pub fn room_hex(&self) -> &str {
        &self.room_hex
    }

    /// Deterministic private-room id for a pair: both sides compute the
    /// same hex without coordination.
    pub fn dm_hex(&self, other: &str) -> String {
        let (a, b) = if self.my_id.as_str() < other {
            (self.my_id.as_str(), other)
        } else {
            (other, self.my_id.as_str())
        };
        let mut h = Sha256::new();
        h.update(b"OH1-dm-v1|");
        h.update(self.gk);
        h.update(a.as_bytes());
        h.update(b"|");
        h.update(b.as_bytes());
        hex::encode(&h.finalize()[..16])
    }

    pub fn dm(&self, room_hex: &str) -> Option<&DmRoom> {
        self.dms.get(room_hex)
    }

    pub fn dm_peers(&self) -> Vec<PeerId> {
        self.dms.values().map(|d| d.peer).collect()
    }

    pub fn state(&self) -> Option<&RoomState> {
        self.room.as_ref()
    }

    pub fn is_ready(&self) -> bool {
        self.room.as_ref().map(|st| st.has_key).unwrap_or(false)
    }

    pub fn is_host(&self) -> bool {
        self.room
            .as_ref()
            .map(|st| st.role == Role::Host)
            .unwrap_or(false)
    }

    pub fn members(&self) -> Vec<MemberInfo> {
        self.room
            .as_ref()
            .map(|st| {
                st.members
                    .iter()
                    .map(|(peer, name)| MemberInfo {
                        peer: peer.clone(),
                        // Our own entry always carries OUR name.
                        name: if peer == &self.my_id {
                            self.my_name.clone()
                        } else {
                            name.clone()
                        },
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Founding (or takeover): mint a random key for the fixed room id and
    /// host it. Takeover passes the existing key so members keep history.
    pub fn become_host(&mut self, existing_key: Option<Key>, epoch: u64) {
        let room_id: RoomId = match hex::decode(&self.room_hex)
            .ok()
            .and_then(|v| v.try_into().ok())
        {
            Some(r) => r,
            None => return,
        };
        let key = existing_key.unwrap_or_else(|| {
            let mut k = Key::default();
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut k);
            k
        });
        let mut crypto = RoomCrypto::from_delivered(room_id, key);
        crypto.epoch = epoch.max(1);
        let host_id = self
            .my_id
            .parse::<PeerId>()
            .expect("my_id is a valid peer id");
        self.room = Some(RoomState::new(
            crypto,
            Role::Host,
            host_id,
            &self.my_id,
            true,
        ));
    }

    /// Restore a member list (from the contacts store) into a restored
    /// room, so fan-out works immediately after a restart. The host's
    /// authoritative list re-converges as guests re-join.
    pub fn restore_members(&mut self, peers: Vec<(String, String)>) {
        if let Some(st) = self.room.as_mut() {
            for (p, name) in peers {
                if p.parse::<PeerId>().is_ok() {
                    st.members.insert(p, name);
                }
            }
        }
    }

    /// Drop in-memory room state (e.g. we minted a key but lost the
    /// host-record race before anyone joined us).
    pub fn reset(&mut self) {
        self.room = None;
        self.expect_host = None;
        self.join_refusals = 0;
    }

    /// Pin deviation #9: the refusals of the Join we are waiting on — the
    /// host we asked answered [`JOIN_REFUSED`] that many times. The join
    /// flow sends again sooner while this grows (net.rs).
    pub fn join_refusals(&self) -> u32 {
        self.join_refusals
    }

    /// Open (or re-open) a private room with `peer`. Returns the room hex
    /// and the DmInvite envelope to deliver directly to them. Creating is
    /// idempotent: an existing room keeps its key; the invite is resent
    /// anyway so a peer that lost it (restart) re-syncs.
    pub fn open_dm(&mut self, peer: PeerId) -> (String, Envelope) {
        let hex = self.dm_hex(&peer.to_string());
        if !self.dms.contains_key(&hex) {
            let room_id: RoomId = hex::decode(&hex)
                .ok()
                .and_then(|v| v.try_into().ok())
                .expect("dm hex");
            let mut key = Key::default();
            rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut key);
            self.dms.insert(
                hex.clone(),
                DmRoom {
                    peer,
                    crypto: RoomCrypto::from_delivered(room_id, key),
                    my_seq: now_seed(),
                    seen_seq: 0,
                },
            );
        }
        let dm = &self.dms[&hex];
        // DM rooms never rotate and the DmInvite envelope carries no epoch
        // field, so the delivery seal is pinned to epoch 1 on both sides.
        let ct = crypto::seal_room_key(
            &self.gk,
            &dm.crypto.room_id,
            1,
            &peer.to_string(),
            dm.crypto.room_key(),
        );
        (
            hex.clone(),
            Envelope::DmInvite {
                room_id_hex: hex,
                key_ct_b64: crypto::base64_encode(&ct),
            },
        )
    }

    /// Pin deviation #11: start (or resume) the direct conversation with
    /// `peer` for a message this node is about to send. Only the LOWER peer
    /// id mints the conversation's key. When this node holds the
    /// conversation, or is the lower id, its invite goes out and the
    /// conversation is ready (the third value is `true`). When this node is
    /// the higher id and holds nothing, it ASKS the lower for the
    /// conversation instead — an `unknown-room` envelope, and `false`:
    /// nothing is ready here until that invite arrives, so a frame is never
    /// sent under a key the other side has dropped. (The first cut let both
    /// mint and settled it afterwards; by then the higher's first frame,
    /// after a restart, was lost — found by review.)
    pub fn start_dm(&mut self, peer: PeerId) -> (String, Envelope, bool) {
        let hex = self.dm_hex(&peer.to_string());
        if !self.dms.contains_key(&hex) && peer.to_string() < self.my_id {
            let ask = Envelope::Error {
                message: format!("unknown-room:{hex}"),
            };
            return (hex, ask, false);
        }
        let (hex, invite) = self.open_dm(peer);
        (hex, invite, true)
    }

    /// Build the Join envelope with a fresh GK proof.
    pub fn join_envelope(&self) -> Envelope {
        let mut gnonce = [0u8; 16];
        rand::RngCore::fill_bytes(&mut rand::thread_rng(), &mut gnonce);
        let gproof = crypto::admission_proof(&self.gk, &self.my_id, &gnonce);
        // Pin deviation #9: the account's word for this join.
        let voucher = self
            .voucher_signer
            .as_ref()
            .and_then(|signer| signer(&self.room_hex, &self.my_id, &gnonce));
        Envelope::Join {
            room_id_hex: self.room_hex.clone(),
            guest_id: self.my_id.clone(),
            guest_nonce_b64: crypto::base64_encode(&gnonce),
            guest_proof_b64: crypto::base64_encode(&gproof),
            name: self.my_name.clone(),
            voucher,
        }
    }

    /// Seal a chat message for a room we are in (one frame; the transport
    /// decides fan-out: members for the main room, the peer for DMs).
    pub fn seal_chat(&mut self, room_hex: &str, body: &[u8]) -> Option<Sealed> {
        if room_hex == self.room_hex {
            let st = self.room.as_mut()?;
            if !st.has_key {
                return None; // still joining
            }
            st.my_seq += 1;
            return Some(
                st.crypto
                    .seal(&self.my_id, st.my_seq, crypto::kinds::CHAT, body),
            );
        }
        let dm = self.dms.get_mut(room_hex)?;
        dm.my_seq += 1;
        Some(
            dm.crypto
                .seal(&self.my_id, dm.my_seq, crypto::kinds::CHAT, body),
        )
    }

    /// Build the sealed clear-history frame (one per member fan-out).
    pub fn clear_envelope(&mut self) -> Option<Sealed> {
        let st = self.room.as_mut()?;
        if !st.has_key {
            return None;
        }
        st.my_seq += 1;
        Some(
            st.crypto
                .seal(&self.my_id, st.my_seq, crypto::kinds::CLEAR, b""),
        )
    }

    /// Host: rotate the room key. Returns the sealed rotation frame (to
    /// send to every member) after committing our own state.
    pub fn rotate(&mut self) -> Option<Sealed> {
        let st = self.room.as_mut()?;
        if st.role != Role::Host || !st.has_key {
            return None;
        }
        let secret = st.crypto.prepare_rotation();
        let payload = serde_json::to_vec(&secret).expect("serialize rotation");
        st.my_seq += 1;
        let frame = st
            .crypto
            .seal(&self.my_id, st.my_seq, crypto::kinds::ROTATE, &payload);
        st.crypto.commit_rotation(&secret).ok()?;
        Some(frame)
    }

    /// Restore a persisted room (startup). Guests re-join to resync.
    pub fn restore(&mut self, host: PeerId, role: Role, key: Key, epoch: u64) {
        if self.room.is_some() {
            return;
        }
        let room_id: RoomId = match hex::decode(&self.room_hex)
            .ok()
            .and_then(|v| v.try_into().ok())
        {
            Some(r) => r,
            None => return,
        };
        let mut crypto = RoomCrypto::from_delivered(room_id, key);
        crypto.epoch = epoch.max(1);
        self.room = Some(RoomState::new(crypto, role, host, &self.my_id, true));
    }

    /// Process an incoming envelope from `from`.
    pub fn handle(&mut self, from: PeerId, env: Envelope) -> Vec<RoomEvent> {
        let mut out = Vec::new();
        // Pin deviation #12 (D8): while a peer stays evicted, EVERY
        // main-room envelope of it is ignored — a chat frame, a member
        // list, a rotation, a clear, a leaving, a key delivery — under its
        // own hand or sealed in its name. The room key is shared: whoever
        // holds it may seal any of these, and its seat is gone, so nothing
        // of it moves the room any more. A Join is the gate's to answer
        // (what the gate admits again is seated again, and that ends the
        // eviction), and a direct message the DM gate's.
        if self.is_evicted_speaking_in_main_room(&from, &env) {
            return out;
        }
        match env {
            Envelope::Join {
                room_id_hex,
                guest_id,
                guest_nonce_b64,
                guest_proof_b64,
                name,
                voucher,
            } => {
                // Pin deviation #9: with a gate, everything about the
                // joiner is settled FIRST and with one answer — a Join
                // that is not vouched learns nothing below.
                if let Some(gate) = self.join_gate.clone()
                    && !Self::voucher_allows(
                        &gate,
                        voucher.as_ref(),
                        &room_id_hex,
                        &guest_id,
                        &guest_nonce_b64,
                    )
                {
                    // A REPLY, like the source's own refusals — one text for
                    // every unvouched join.
                    out.push(RoomEvent::Send {
                        peer: from,
                        envelope: Envelope::Error {
                            message: JOIN_REFUSED.into(),
                        },
                    });
                    return out;
                }
                if room_id_hex != self.room_hex {
                    out.push(RoomEvent::Send {
                        peer: from,
                        envelope: Envelope::Error {
                            message: "unknown room".into(),
                        },
                    });
                    return out;
                }
                let is_host = self
                    .room
                    .as_ref()
                    .map(|st| st.role == Role::Host)
                    .unwrap_or(false);
                if !is_host {
                    out.push(RoomEvent::Send {
                        peer: from,
                        envelope: Envelope::Error {
                            message: "not the host (record expired?)".into(),
                        },
                    });
                    return out;
                }
                let nonce: [u8; 16] = match crypto::base64_decode(&guest_nonce_b64)
                    .ok()
                    .and_then(|v| v.try_into().ok())
                {
                    Some(n) => n,
                    None => {
                        out.push(err("malformed join nonce"));
                        return out;
                    }
                };
                let proof: Key = match crypto::base64_decode(&guest_proof_b64)
                    .ok()
                    .and_then(|v| v.try_into().ok())
                {
                    Some(p) => p,
                    None => {
                        out.push(err("malformed join proof"));
                        return out;
                    }
                };
                if guest_id != from.to_string() {
                    out.push(err("join guest id does not match connection"));
                    return out;
                }
                if !crypto::verify_admission_proof(&self.gk, &guest_id, &nonce, &proof) {
                    out.push(err(&format!("join GK proof failed from {from}")));
                    return out;
                }
                // The first rotation seals the room. Rotation frames travel
                // only under the current key, so from epoch 2 onward the
                // membership is closed: a valid GK proof no longer mints a
                // seat. People already on the member list (restarts,
                // returns after a missed rotation) still re-join freely.
                if let Some(st) = self.room.as_ref()
                    && st.crypto.epoch > 1
                    && !st.members.contains_key(&from.to_string())
                {
                    out.push(RoomEvent::Send {
                        peer: from,
                        envelope: Envelope::Error {
                            message: "room-sealed: the room key was rotated — only current members keep access".into(),
                        },
                    });
                    return out;
                }
                out.extend(self.admit(from, &name));
            }
            Envelope::KeyDelivery {
                room_id_hex,
                epoch,
                key_ct_b64,
                members,
            } => {
                if room_id_hex != self.room_hex {
                    out.push(err("key delivery for unknown room"));
                    return out;
                }
                // Only the host we deliberately contacted may seat or
                // re-key us. Seated: our recorded host. First delivery:
                // the peer we mailed our Join to. Anything else (a GK
                // holder racing the real host) is ignored.
                if let Some(st) = self.room.as_ref() {
                    if st.has_key && st.host != from {
                        out.push(err("key delivery from a peer that is not our host"));
                        return out;
                    }
                } else if self.expect_host != Some(from) {
                    out.push(err("key delivery from an unexpected host"));
                    return out;
                }
                if epoch < 1 {
                    out.push(err("key delivery with invalid epoch"));
                    return out;
                }
                let ct = match crypto::base64_decode(&key_ct_b64) {
                    Ok(c) => c,
                    Err(_) => {
                        out.push(err("malformed key delivery"));
                        return out;
                    }
                };
                let room_id: RoomId = match hex::decode(&room_id_hex)
                    .ok()
                    .and_then(|v| v.try_into().ok())
                {
                    Some(r) => r,
                    None => {
                        out.push(err("bad room id in delivery"));
                        return out;
                    }
                };
                // The seal was made for OUR id — we are the joiner here.
                let key = match crypto::open_room_key(&self.gk, &room_id, epoch, &self.my_id, &ct) {
                    Ok(k) => k,
                    Err(e) => {
                        out.push(err(&format!("key delivery failed: {e}")));
                        return out;
                    }
                };
                // Re-delivery to a seated member: the host is
                // authoritative — adopt a newer epoch or a changed key
                // (missed rotation, takeover fork) and always apply the
                // fresh member list; never regress.
                if let Some(st) = self.room.as_mut()
                    && st.has_key
                {
                    let current_key = *st.crypto.room_key();
                    if epoch > st.crypto.epoch || key != current_key {
                        st.crypto = RoomCrypto::from_delivered(room_id, key);
                        st.crypto.epoch = epoch.max(1);
                    }
                    let members = sanitize_members(members, &self.my_id);
                    seat_again(&mut self.evicted, &members);
                    st.members = members;
                    out.push(RoomEvent::MembersChanged {
                        room_id_hex: room_id_hex.clone(),
                        members: self.members(),
                    });
                    return out;
                }
                self.room = Some(RoomState::new(
                    RoomCrypto::from_delivered(room_id, key),
                    Role::Guest,
                    from,
                    &self.my_id,
                    true,
                ));
                if let Some(st) = self.room.as_mut() {
                    st.crypto.epoch = epoch.max(1);
                    st.members = sanitize_members(members, &self.my_id);
                }
                out.push(RoomEvent::RoomReady {
                    room_id_hex: room_id_hex.clone(),
                    host: from,
                    role: Role::Guest,
                    epoch,
                });
                out.push(RoomEvent::MembersChanged {
                    room_id_hex,
                    members: self.members(),
                });
            }
            Envelope::Members { frame } => {
                // Pin deviation #11: these frames are the main room's — a
                // direct-message peer must not reach this node's room.
                if frame.room_id_hex != self.room_hex {
                    return out;
                }
                // Pin deviation #12: the list is the host's to tell, and by
                // the transport's peer — not by the seal. The room key is
                // shared and a browser holds it now, so any member may seal
                // a list. Not seated, there is no list of ours to move.
                // Asked before the frame is opened: a list refused claims
                // no sequence number of the host's.
                if self.room.as_ref().is_none_or(|st| st.host != from) {
                    return out;
                }
                let room_hex = frame.room_id_hex.clone();
                match self.open_frame(&frame, crypto::kinds::MEMBERS) {
                    Ok((body, _, _)) => match serde_json::from_slice::<MembersPayload>(&body) {
                        Ok(p) => {
                            let members = sanitize_members(p.members, &self.my_id);
                            // Pin deviation #12: a peer the host's list names
                            // again is seated again.
                            seat_again(&mut self.evicted, &members);
                            if let Some(st) = self.room.as_mut() {
                                st.members = members;
                            }
                            out.push(RoomEvent::MembersChanged {
                                room_id_hex: room_hex,
                                members: self.members(),
                            });
                        }
                        Err(e) => out.push(err(&format!("bad members payload: {e}"))),
                    },
                    Err(e) => out.push(err(&format!("members: {e}"))),
                }
            }
            Envelope::Chat { frame } => {
                let room_hex = frame.room_id_hex.clone();
                let is_dm = room_hex != self.room_hex;
                // Pin deviation #11: a direct message from an identity the
                // shell does not allow is not looked at — and not answered.
                // Pin deviation #12: a line of the ROOM from one neither —
                // the room key is shared and a browser holds it now, and the
                // gate is what the account's list says.
                if !self.dm_allowed(&from) {
                    // Pin deviation #12: HELD, not dropped, when it is a frame
                    // of THIS pair's conversation — or of this node's room —
                    // within the bound: the sender is usually one the shell's
                    // list has not caught up with yet ([`Rooms::replay_held`]),
                    // and its first line must not be lost to that. Anything
                    // else is dropped as before.
                    let ours = !is_dm || room_hex == self.dm_hex(&from.to_string());
                    if ours && frame.ct_b64.len() <= DM_FRAME_MAX_B64 {
                        self.hold(from, Envelope::Chat { frame });
                    }
                    return out;
                }
                // Pin deviation #11: a direct message is bounded (the codec
                // would take four mebibytes; a talk with an agent needs
                // a few kibibytes).
                if is_dm && frame.ct_b64.len() > DM_FRAME_MAX_B64 {
                    out.push(err("dm frame too large"));
                    return out;
                }
                // Pin deviation #12: a line of the room is its sealer's own —
                // no member relays another's line, so the transport's peer IS
                // the sender, whatever name the frame carries. The key is
                // shared, so one member may seal a line in another's name.
                // Asked before the frame is opened: a refused line claims no
                // sequence number of the name it borrowed.
                if !is_dm && frame.sender != from.to_string() {
                    out.push(err("chat frame not from its sender"));
                    return out;
                }
                match self.open_frame(&frame, crypto::kinds::CHAT) {
                    Ok((body, epoch, sender)) => {
                        // Pin deviation #11: in a direct message the sender
                        // is the transport's peer, and the frame must name
                        // that party — not whoever sealed it.
                        if is_dm && !self.dm_frame_is_from_the_party(&room_hex, &from, &sender) {
                            out.push(err("dm frame not from the other party"));
                            return out;
                        }
                        out.push(RoomEvent::Message {
                            room_id_hex: room_hex,
                            sender,
                            body,
                            epoch,
                        })
                    }
                    Err(e) => {
                        let why = e.to_string();
                        let unknown = why.contains("unknown room") || why.contains("no room state");
                        if is_dm {
                            // Pin deviation #11: a direct frame that does not
                            // open reunites the two keys. A conversation we
                            // don't hold: ask for its invite (the source's
                            // path). The party's frame with another key: the
                            // LOWER peer id's key is the conversation's, so
                            // the lower sends its invite again and the higher
                            // asks for it. A replayed frame is answered
                            // nothing. Anyone but the party: nothing.
                            let ask_invite = |peer: &PeerId| RoomEvent::Send {
                                peer: *peer,
                                envelope: Envelope::Error {
                                    message: format!("unknown-room:{room_hex}"),
                                },
                            };
                            match self.dms.get(&room_hex) {
                                None if unknown => out.push(ask_invite(&from)),
                                None => {}
                                Some(dm) if dm.peer != from => {}
                                Some(_) if why.contains("replayed") => {}
                                Some(_) if from.to_string() < self.my_id => {
                                    out.push(ask_invite(&from));
                                }
                                Some(dm) => {
                                    let ct = crypto::seal_room_key(
                                        &self.gk,
                                        &dm.crypto.room_id,
                                        1, // DM deliveries pin epoch 1
                                        &from.to_string(),
                                        dm.crypto.room_key(),
                                    );
                                    out.push(RoomEvent::Send {
                                        peer: from,
                                        envelope: Envelope::DmInvite {
                                            room_id_hex: room_hex.clone(),
                                            key_ct_b64: crypto::base64_encode(&ct),
                                        },
                                    });
                                }
                            }
                        } else if unknown {
                            out.push(RoomEvent::Send {
                                peer: from,
                                envelope: Envelope::Error {
                                    message: format!("unknown-room:{room_hex}"),
                                },
                            });
                        }
                        out.push(err(&format!("chat: {e}")));
                    }
                }
            }
            Envelope::DmInvite {
                room_id_hex,
                key_ct_b64,
            } => {
                if room_id_hex == self.room_hex {
                    return out; // never via DM mechanics
                }
                // Pin deviation #11: only from an identity the shell allows,
                // and only for the two-party room of THIS node and the sender
                // — the source took any id from any holder of the room key.
                let ours = room_id_hex == self.dm_hex(&from.to_string());
                if !self.dm_allowed(&from) {
                    // Pin deviation #12: HELD, not dropped, when it is this
                    // pair's invite and its seal opens under the GK — all an
                    // invite checks short of sitting down with it, so nothing
                    // is kept that would only be refused later.
                    // ([`Rooms::replay_held`]; the rest is dropped as before.)
                    if ours && invite_opens(&self.gk, &self.my_id, &room_id_hex, &key_ct_b64) {
                        self.hold(
                            from,
                            Envelope::DmInvite {
                                room_id_hex,
                                key_ct_b64,
                            },
                        );
                    }
                    return out;
                }
                if !ours {
                    return out;
                }
                let ct = match crypto::base64_decode(&key_ct_b64) {
                    Ok(c) => c,
                    Err(_) => return out,
                };
                let room_id: RoomId = match hex::decode(&room_id_hex)
                    .ok()
                    .and_then(|v| v.try_into().ok())
                {
                    Some(r) => r,
                    None => return out,
                };
                // The seal was made for OUR id — only the intended peer
                // can open it. DMs pin epoch 1 (see the invite builder).
                let key = match crypto::open_room_key(&self.gk, &room_id, 1, &self.my_id, &ct) {
                    Ok(k) => k,
                    Err(_) => {
                        out.push(err("dm invite failed GK authentication"));
                        return out;
                    }
                };
                // Pin deviation #11: both sides may open this conversation on
                // their own, each minting a key. The source kept whichever key
                // it held first, so the two ended with different keys and
                // nothing opened. One rule: the key of the LOWER peer id (as
                // base58 text, the same order on both sides) is the
                // conversation's. An invite from below replaces what this node
                // holds; one from above never does.
                if let Some(dm) = self.dms.get_mut(&room_id_hex) {
                    if from.to_string() >= self.my_id {
                        return out; // ours is the conversation's
                    }
                    if dm.crypto.room_key() == &key {
                        // The same key again (the sender invites before every
                        // frame): nothing to adopt — and the replay window
                        // must stay, or a re-sent frame would run twice.
                        return out;
                    }
                    dm.crypto = crypto::RoomCrypto::from_delivered(room_id, key);
                    dm.seen_seq = 0; // a new key: frames start over
                    out.push(RoomEvent::RoomReady {
                        room_id_hex,
                        host: from,
                        role: Role::Guest,
                        epoch: 1,
                    });
                    return out;
                }
                self.dms.insert(
                    room_id_hex.clone(),
                    DmRoom {
                        peer: from,
                        crypto: RoomCrypto::from_delivered(room_id, key),
                        my_seq: now_seed(),
                        seen_seq: 0,
                    },
                );
                out.push(RoomEvent::RoomReady {
                    room_id_hex,
                    host: from,
                    role: Role::Guest,
                    epoch: 1,
                });
            }
            Envelope::Rotate { frame } => {
                if frame.room_id_hex != self.room_hex {
                    return out; // the main room's only (pin deviation #11)
                }
                // Pin deviation #12: the transport's peer must be the host
                // too — the room key is shared and a browser holds it now, so
                // a seal in the host's name proves nothing. Asked before the
                // frame is opened: a refused rotation claims no sequence
                // number of the host's.
                if let Some(st) = self.room.as_ref()
                    && st.host != from
                {
                    out.push(err("rotation from non-host rejected"));
                    return out;
                }
                let room_hex = frame.room_id_hex.clone();
                match self.open_frame(&frame, crypto::kinds::ROTATE) {
                    Ok((body, _, sender)) => {
                        // Only the host may rotate.
                        if let Some(st) = self.room.as_ref()
                            && sender != st.host.to_string()
                        {
                            out.push(err("rotation from non-host rejected"));
                            return out;
                        }
                        match serde_json::from_slice::<crypto::RotationSecret>(&body) {
                            Ok(secret) => {
                                if let Some(st) = self.room.as_mut() {
                                    let new_epoch = secret.next_epoch;
                                    if st.crypto.apply_rotation(&secret).is_ok() {
                                        out.push(RoomEvent::Rotated {
                                            room_id_hex: room_hex,
                                            new_epoch,
                                        });
                                    } else {
                                        out.push(err("rotation rejected (epoch mismatch?)"));
                                    }
                                }
                            }
                            Err(e) => out.push(err(&format!("bad rotation payload: {e}"))),
                        }
                    }
                    Err(e) => out.push(err(&format!("rotate: {e}"))),
                }
            }
            Envelope::Clear { frame } => {
                if frame.room_id_hex != self.room_hex {
                    return out; // the main room's only (pin deviation #11)
                }
                // Pin deviation #12: from a sender the gate admits only — the
                // room key is shared and a browser holds it now. One it does
                // not admit wipes nothing here, and is answered nothing.
                if !self.dm_allowed(&from) {
                    return out;
                }
                // Pin deviation #12: and the host's alone, by TRANSPORT PEER,
                // as a rotation is — a node seated in no room refuses the
                // same way. The gate admits any listed talker, a browser
                // included, and the key is shared: seated, any of them could
                // seal a Clear under its own name and wipe the history on
                // every machine. Asked before the frame is opened: a refused
                // wipe claims no sequence number.
                if self.room.as_ref().is_none_or(|st| st.host != from) {
                    out.push(err("clear from non-host rejected"));
                    return out;
                }
                // Pin deviation #12: and its sealer's own, as a line of the
                // room is — no member wipes the room in another's name,
                // whatever name the frame carries. Asked before the frame is
                // opened: a refused wipe claims no sequence number of the
                // name it borrowed (a huge one there made every later list
                // and line of that name read as replayed, until a restart).
                if frame.sender != from.to_string() {
                    out.push(err("clear frame not from its sender"));
                    return out;
                }
                let room_hex = frame.room_id_hex.clone();
                match self.open_frame(&frame, crypto::kinds::CLEAR) {
                    Ok(_) => out.push(RoomEvent::MessagesCleared {
                        room_id_hex: room_hex,
                    }),
                    Err(e) => out.push(err(&format!("clear: {e}"))),
                }
            }
            Envelope::Leave { room_id_hex } => {
                if room_id_hex == self.room_hex {
                    if let Some(st) = self.room.as_mut() {
                        st.members.remove(&from.to_string());
                    }
                    if self.is_host() {
                        out.extend(self.broadcast_members());
                    }
                    out.push(RoomEvent::MembersChanged {
                        room_id_hex,
                        members: self.members(),
                    });
                }
            }
            Envelope::Ack => {}
            Envelope::Error { message } => {
                // Pin deviation #9: the host we asked does not have us in
                // its list of the room YET (the app reads that list every
                // sixty seconds) — or never will. Counted, so the join
                // flow sends the Join again sooner instead of after the
                // whole cadence. Only the host we asked counts: a refusal
                // from anyone else is not an answer to our Join.
                if message == JOIN_REFUSED && self.expect_host == Some(from) {
                    self.join_refusals = self.join_refusals.saturating_add(1);
                }
                // A peer could not decrypt a DM frame (they lost the room
                // to a restart): re-invite them with our existing key.
                // Pin deviation #11: only to the conversation's OWN other
                // party. The source re-sealed the key for whoever asked by
                // name, so any member of the room could obtain the key of
                // two other machines' private conversation.
                // Pin deviation #12: the party asks for the conversation
                // before this node's list has it — HELD, not dropped, and
                // answered once it is listed ([`Rooms::replay_held`]). What
                // follows in this arm is about our own join, which this is
                // not.
                if let Some(hex) = message.strip_prefix("unknown-room:")
                    && hex == self.dm_hex(&from.to_string())
                    && !self.dm_allowed(&from)
                {
                    self.hold(from, Envelope::Error { message });
                    return out;
                }
                // Pin deviation #11: for the conversation of THIS node and
                // the sender, from an identity the shell allows. Held: the
                // key goes to the conversation's own party only (the source
                // re-sealed it for whoever asked by name). Not held, and the
                // sender is the LOWER peer id — the only one that mints: it
                // asks for the conversation on first contact, so mint it
                // here and send the invite. Otherwise nothing.
                if let Some(hex) = message.strip_prefix("unknown-room:")
                    && hex == self.dm_hex(&from.to_string())
                    && self.dm_allowed(&from)
                {
                    let held = self
                        .dms
                        .get(hex)
                        .map(|dm| (dm.peer, dm.crypto.room_id, *dm.crypto.room_key()));
                    match held {
                        Some((party, room_id, key)) if party == from => {
                            let ct = crypto::seal_room_key(
                                &self.gk,
                                &room_id,
                                1,
                                &from.to_string(),
                                &key,
                            );
                            out.push(RoomEvent::Send {
                                peer: from,
                                envelope: Envelope::DmInvite {
                                    room_id_hex: hex.to_string(),
                                    key_ct_b64: crypto::base64_encode(&ct),
                                },
                            });
                        }
                        Some(_) => {}
                        None if from.to_string() >= self.my_id => {
                            let (room_hex, invite) = self.open_dm(from);
                            out.push(RoomEvent::Send {
                                peer: from,
                                envelope: invite,
                            });
                            out.push(RoomEvent::RoomReady {
                                room_id_hex: room_hex,
                                host: from,
                                role: Role::Host,
                                epoch: 1,
                            });
                        }
                        None => {}
                    }
                }
                // Our join was refused because the room rotated under a key
                // we never held: latch it so the join retry loop stops and
                // the UI can say why.
                // Pin deviation #11: only the host we asked may seal the room
                // for us — the source took it from any peer, and any peer can
                // reach a node.
                if message.starts_with("room-sealed") && self.expect_host == Some(from) {
                    self.sealed = true;
                    out.push(RoomEvent::Sealed);
                }
            }
        }
        out
    }

    /// Host: admit `guest` — record membership (with their display
    /// name), deliver the key + member list, and tell existing members
    /// about the newcomer.
    fn admit(&mut self, guest: PeerId, name: &str) -> Vec<RoomEvent> {
        let Some(st) = self.room.as_ref() else {
            return vec![err("admit: no room")];
        };
        if st.role != Role::Host {
            return vec![err("admit: not host")];
        }
        let key = *st.crypto.room_key();
        let room_id: RoomId = st.crypto.room_id;
        let epoch = st.crypto.epoch;
        let guest_id = guest.to_string();
        // Pin deviation #12: seated again — an eviction is not a ban. The
        // gate that let this join through read the shell's live list.
        self.evicted.retain(|peer| peer != &guest_id);
        let members: Vec<MemberInfo> = {
            let st = self.room.as_mut().unwrap();
            st.members.insert(guest_id, sanitize_name(name));
            self.members()
        };
        let ct = crypto::seal_room_key(&self.gk, &room_id, epoch, &guest.to_string(), &key);
        let mut out = vec![
            RoomEvent::Send {
                peer: guest,
                envelope: Envelope::KeyDelivery {
                    room_id_hex: self.room_hex.clone(),
                    epoch,
                    key_ct_b64: crypto::base64_encode(&ct),
                    members: members.clone(),
                },
            },
            RoomEvent::MembersChanged {
                room_id_hex: self.room_hex.clone(),
                members: members.clone(),
            },
        ];
        out.extend(self.broadcast_members());
        out
    }

    /// Host: seal the current member list for every member (the freshly
    /// admitted guest gets the list in KeyDelivery already, but a single
    /// uniform broadcast keeps everyone in sync).
    fn broadcast_members(&mut self) -> Vec<RoomEvent> {
        let Some(st) = self.room.as_ref() else {
            return vec![];
        };
        if st.role != Role::Host || !st.has_key {
            return vec![];
        }
        let _ = st;
        let payload = MembersPayload {
            members: self.members(),
        };
        let body = serde_json::to_vec(&payload).expect("serialize members");
        // borrow gymnastics: seal needs &self.crypto, events need member ids
        let frame = {
            let st = self.room.as_mut().unwrap();
            st.my_seq += 1;
            st.crypto
                .seal(&self.my_id, st.my_seq, crypto::kinds::MEMBERS, &body)
        };
        let peers: Vec<PeerId> = self
            .room
            .as_ref()
            .unwrap()
            .members
            .keys()
            // Never address ourselves: a self-addressed broadcast would
            // queue forever offline (and, via the site mailbox, be mailed
            // back to our own inbox).
            .filter(|m| m.as_str() != self.my_id())
            .filter_map(|m| m.parse().ok())
            .collect();
        peers
            .into_iter()
            .map(|peer| RoomEvent::Send {
                peer,
                envelope: Envelope::Members {
                    frame: frame.clone(),
                },
            })
            .collect()
    }

    /// The mesh send set: every member's PeerId.
    pub fn member_peers(&self) -> Vec<PeerId> {
        self.members()
            .iter()
            .filter_map(|m| m.peer.parse().ok())
            .collect()
    }

    fn open_frame(
        &mut self,
        frame: &Sealed,
        kind: &[u8; 8],
    ) -> anyhow::Result<(Vec<u8>, u64, String)> {
        if frame.room_id_hex != self.room_hex {
            // Private room frame.
            let dm = self
                .dms
                .get_mut(&frame.room_id_hex)
                .ok_or_else(|| anyhow::anyhow!("frame for unknown room"))?;
            let sender = frame.sender.clone();
            let seq = frame.seq;
            let epoch = frame.epoch;
            let body = dm.crypto.open(frame, kind)?;
            if seq <= dm.seen_seq {
                anyhow::bail!("replayed sequence {seq} from {sender}");
            }
            dm.seen_seq = seq;
            return Ok((body, epoch, sender));
        }
        let st = self
            .room
            .as_mut()
            .ok_or_else(|| anyhow::anyhow!("no room state"))?;
        let sender = frame.sender.clone();
        let seq = frame.seq;
        let epoch = frame.epoch;
        let body = st.crypto.open(frame, kind)?;
        let last = st.seen_seq.get(&sender).copied().unwrap_or(0);
        if seq <= last {
            anyhow::bail!("replayed sequence {seq} from {sender}");
        }
        st.seen_seq.insert(sender.clone(), seq);
        Ok((body, epoch, sender))
    }

    /// Pin deviation #12: did the shell evict `peer` ([`Rooms::evict`])?
    fn is_evicted(&self, peer: &PeerId) -> bool {
        self.evicted.iter().any(|p| p == &peer.to_string())
    }

    /// The same, by the base58 text of an id — a sealed frame names its
    /// sealer as text.
    fn is_evicted_id(&self, peer: &str) -> bool {
        self.evicted.iter().any(|p| p == peer)
    }

    /// Pin deviation #12 (D8): is this a MAIN-ROOM envelope of an evicted
    /// peer — sent by it, or a frame sealed in its name? Not a Join (the
    /// gate's to answer), not a direct message (the DM gate's), and not
    /// what carries no room (an Ack, an answer).
    fn is_evicted_speaking_in_main_room(&self, from: &PeerId, env: &Envelope) -> bool {
        let here = self.room_hex.as_str();
        let (in_main_room, sealed_by) = match env {
            Envelope::Members { frame }
            | Envelope::Chat { frame }
            | Envelope::Rotate { frame }
            | Envelope::Clear { frame } => (frame.room_id_hex == here, Some(frame.sender.as_str())),
            Envelope::KeyDelivery { room_id_hex, .. } | Envelope::Leave { room_id_hex } => {
                (room_id_hex == here, None)
            }
            Envelope::Join { .. }
            | Envelope::DmInvite { .. }
            | Envelope::Ack
            | Envelope::Error { .. } => return false,
        };
        in_main_room
            && (self.is_evicted(from) || sealed_by.is_some_and(|name| self.is_evicted_id(name)))
    }

    /// Pin deviation #12 (DeepMulti, the browser client): `peer` is no
    /// longer one of the room's — the shell's list of the room no longer
    /// has it. From now on every MAIN-ROOM envelope of it is ignored
    /// ([`Rooms::handle`]), its direct conversations with this node are
    /// forgotten, and it leaves the member list; when this node hosts, the
    /// others are told, so that no computer mails it again. What comes back
    /// is for the OTHERS and for this node's own UI: nothing is addressed
    /// to the peer, and never a Leave — a browser retires its room key when
    /// it is unseated and refuses that key afterwards, so a Leave mailed in
    /// its name would only kill a conversation it may re-open. Evicting a
    /// peer that was no member still remembers it. What ends an eviction is
    /// admission: a Join of the peer's that the gate lets through seats it
    /// again (`admit`), as the host's list naming it does (`seat_again`).
    pub fn evict(&mut self, peer: PeerId) -> Vec<RoomEvent> {
        let id = peer.to_string();
        if !self.evicted.contains(&id) {
            if self.evicted.len() >= EVICTED_MAX {
                self.evicted.pop_front();
            }
            self.evicted.push_back(id);
        }
        self.dms.retain(|_, dm| dm.peer != peer);
        let mut out = Vec::new();
        let left = self
            .room
            .as_mut()
            .is_some_and(|st| st.members.remove(&peer.to_string()).is_some());
        if left {
            // The host's broadcast; a guest's own list is the host's to tell.
            out.extend(self.broadcast_members());
            out.push(RoomEvent::MembersChanged {
                room_id_hex: self.room_hex.clone(),
                members: self.members(),
            });
        }
        out
    }

    /// Pin deviation #12: the members the DM gate does not admit right now —
    /// what `Command::Reconcile` (net.rs) puts out, each as [`Rooms::evict`]
    /// does. The members are rebuilt from the saved contacts at every start,
    /// so a peer the account stopped listing while this computer was off is
    /// still among them; the gate reads the account's list. Never this node
    /// itself, never the host it is seated with, and nobody without a gate
    /// or without a seat.
    pub fn unadmitted_members(&self) -> Vec<PeerId> {
        let Some(st) = self.room.as_ref() else {
            return Vec::new();
        };
        st.members
            .keys()
            .filter(|peer| peer.as_str() != self.my_id())
            .filter_map(|peer| peer.parse::<PeerId>().ok())
            .filter(|peer| *peer != st.host && !self.dm_allowed(peer))
            .collect()
    }

    /// Pin deviation #12: does the DM gate admit the chat identity `peer`
    /// right now — [`Self::unadmitted_members`]'s own rule, asked of the
    /// node's fan-out too (`net.rs`): a room line, a key rotation and a
    /// clear are mailed to a seated member the gate admits only. Without a
    /// gate (the source's rule): anyone.
    pub(crate) fn gate_admits(&self, peer: &PeerId) -> bool {
        self.dm_allowed(peer)
    }

    /// Pin deviation #12: how many envelopes are held right now, for senders
    /// the DM gate did not admit.
    pub fn held_count(&self) -> usize {
        self.held.len()
    }

    /// Pin deviation #12: put the held envelopes through the DM gate again,
    /// as of `now`. Those held longer than [`DM_HOLD`] are dropped, whoever
    /// sent them. The rest are handled exactly as if they had arrived now,
    /// in the order they did — but only from a sender the gate admits NOW;
    /// the others are kept for the rest of their time. What comes back is,
    /// per envelope handled, its sender and what handling it made (nothing
    /// is returned for an envelope that was itself dropped: the sender is
    /// admitted by now, so it is answered as anyone's is).
    pub fn replay_held(&mut self, now: Instant) -> Vec<(PeerId, Vec<RoomEvent>)> {
        self.held.retain(|held| !held_expired(held, now));
        let mut out = Vec::new();
        for held in std::mem::take(&mut self.held) {
            if self.dm_allowed(&held.from) {
                out.push((held.from, self.handle(held.from, held.envelope)));
            } else {
                self.held.push(held);
            }
        }
        out
    }

    /// Pin deviation #12: keep a direct-message envelope — or a line of the
    /// room's — of a sender the DM gate does not admit, for
    /// [`Rooms::replay_held`], instead of dropping it as the source does:
    /// the sender is usually one the shell's list has not caught up with yet
    /// (a browser seated a moment ago), and its first line must not be lost
    /// to that. Nothing older than
    /// [`DM_HOLD`] is kept, nor more than [`DM_HELD_PER_PEER`] for one
    /// sender or [`DM_HELD_PEERS`] senders — the oldest goes first. The
    /// shell is told ([`DmHeld`]), once per envelope.
    fn hold(&mut self, from: PeerId, envelope: Envelope) {
        let now = Instant::now();
        self.held.retain(|held| !held_expired(held, now));
        // This sender's oldest gives way first …
        while self.held.iter().filter(|held| held.from == from).count() >= DM_HELD_PER_PEER
            && let Some(oldest) = self.held.iter().position(|held| held.from == from)
        {
            self.held.remove(oldest);
        }
        // … and a NEW sender costs the oldest envelope held, whoever sent it.
        if self.held.iter().all(|held| held.from != from) {
            while self.held_senders() >= DM_HELD_PEERS {
                self.held.remove(0);
            }
        }
        self.held.push(HeldDm {
            from,
            envelope,
            at: now,
        });
        if let Some(tell) = self.dm_held.as_ref() {
            tell(&from.to_string());
        }
    }

    /// Pin deviation #12: how many senders have an envelope held.
    fn held_senders(&self) -> usize {
        self.held
            .iter()
            .map(|held| held.from)
            .collect::<HashSet<_>>()
            .len()
    }
}

/// Pin deviation #12: a peer the host's list names is seated again — an
/// eviction ends when the host seats the peer, as it does when a browser
/// that was unlisted comes back and joins.
fn seat_again(evicted: &mut VecDeque<String>, members: &HashMap<String, String>) {
    evicted.retain(|peer| !members.contains_key(peer));
}

/// Pin deviation #12: does this invite's seal open for `my_id` under the
/// GK? (DM deliveries pin epoch 1.) What is checked of an invite before it
/// is held for a sender the shell does not admit yet — so that nothing is
/// kept that would only be refused later.
fn invite_opens(gk: &Key, my_id: &str, room_id_hex: &str, key_ct_b64: &str) -> bool {
    let (Ok(ct), Ok(room_id)) = (crypto::base64_decode(key_ct_b64), hex::decode(room_id_hex))
    else {
        return false;
    };
    let Ok(room_id) = <[u8; 16]>::try_from(room_id.as_slice()) else {
        return false;
    };
    crypto::open_room_key(gk, &room_id, 1, my_id, &ct).is_ok()
}

fn held_expired(held: &HeldDm, now: Instant) -> bool {
    now.saturating_duration_since(held.at) >= DM_HOLD
}

/// Keep the list sane: dedup, always include ourselves, parseable peers
/// only, sanitized names.
fn sanitize_members(list: Vec<MemberInfo>, my_id: &str) -> HashMap<String, String> {
    let mut map: HashMap<String, String> = list
        .into_iter()
        .filter(|m| m.peer.parse::<PeerId>().is_ok() && m.peer != my_id)
        .map(|m| (m.peer, sanitize_name(&m.name)))
        .collect();
    map.insert(my_id.to_string(), String::new());
    map
}

/// Display names: trimmed, 32 chars max, no control characters, no invisible
/// ones.
fn sanitize_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control() && !is_invisible(*c))
        .take(32)
        .collect::<String>()
        .trim()
        .to_string()
}

/// Pin deviation #12 (DeepMulti, the browser client): a character that shows
/// nothing of itself — a soft hyphen, a zero-width space or joiner, a
/// text-direction control, the byte order mark. In a name it makes two names
/// look one. (`char::is_invisible_char` is not on the stable toolchain,
/// 1.100; these are the code points.)
fn is_invisible(c: char) -> bool {
    matches!(
        c,
        '\u{00AD}'
            | '\u{200B}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{2069}'
            | '\u{FEFF}'
    )
}

/// Wall-clock seed for outgoing sequence numbers: strictly increasing
/// across restarts without persistence.
fn now_seed() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn err(context: &str) -> RoomEvent {
    RoomEvent::ProtocolError {
        context: context.to_string(),
    }
}

#[cfg(test)]
mod passcode_tests {
    use super::*;

    fn gk() -> Key {
        [7u8; 32]
    }

    #[test]
    fn empty_word_is_the_untouched_gk() {
        assert_eq!(effective_gk(&gk(), None), gk());
        assert_eq!(effective_gk(&gk(), Some("")), gk());
        assert_eq!(effective_gk(&gk(), Some("   \t ")), gk());
    }

    #[test]
    fn normalization_folds_case_and_whitespace() {
        assert_eq!(normalize_passcode("  Secret "), "secret");
        assert_eq!(normalize_passcode("SECRET"), "secret");
        assert_eq!(normalize_passcode("ÜBER"), normalize_passcode("über"));
        assert_eq!(
            effective_gk(&gk(), Some("Secret")),
            effective_gk(&gk(), Some(" secret\t"))
        );
    }

    #[test]
    fn words_partition_the_room_universe() {
        let base = gk();
        // Determinism.
        assert_eq!(
            effective_gk(&base, Some("lair")),
            effective_gk(&base, Some("lair"))
        );
        // Different words, different keys and room ids; neither is the
        // main room.
        let lair = effective_gk(&base, Some("lair"));
        let cave = effective_gk(&base, Some("cave"));
        assert_ne!(lair, cave);
        assert_ne!(lair, base);
        assert_ne!(cave, base);
        assert_ne!(global_room_hex(&lair), global_room_hex(&cave));
        assert_ne!(global_room_hex(&lair), global_room_hex(&base));
        // A different binary (GK) with the same word is a different
        // universe: per-clone isolation holds inside passcode rooms.
        let other_base = [8u8; 32];
        assert_ne!(
            effective_gk(&other_base, Some("lair")),
            effective_gk(&base, Some("lair"))
        );
    }
}

#[cfg(test)]
mod seal_tests {
    use super::*;
    use libp2p::identity::Keypair;
    use std::str::FromStr;

    fn gk() -> Key {
        [7u8; 32]
    }

    fn node(name: &str) -> (Rooms, PeerId) {
        let pid = Keypair::generate_ed25519().public().to_peer_id();
        (Rooms::new(gk(), pid.to_string(), name.into()), pid)
    }

    /// First Error envelope the host would send back, if any.
    fn sent_error(events: &[RoomEvent]) -> Option<String> {
        events.iter().find_map(|ev| match ev {
            RoomEvent::Send {
                envelope: Envelope::Error { message },
                ..
            } => Some(message.clone()),
            _ => None,
        })
    }

    fn delivered_key(events: &[RoomEvent]) -> Option<u64> {
        events.iter().find_map(|ev| match ev {
            RoomEvent::Send {
                envelope: Envelope::KeyDelivery { epoch, .. },
                ..
            } => Some(*epoch),
            _ => None,
        })
    }

    #[test]
    fn rotation_seals_the_room_to_strangers() {
        let (mut host, _hpid) = node("host");
        host.become_host(None, 1);
        assert!(host.rotate().is_some()); // epoch 2 — the door closes

        let (stranger, spid) = node("stranger");
        let events = host.handle(spid, stranger.join_envelope());
        let err = sent_error(&events).expect("stranger must be refused");
        assert!(err.starts_with("room-sealed"), "got: {err}");
        assert!(
            delivered_key(&events).is_none(),
            "no key may leak to a stranger"
        );
        assert!(!stranger.sealed); // latch flips on the GUEST side, below
    }

    #[test]
    fn sealed_guest_latches_on_refusal() {
        let (mut host, _hpid) = node("host");
        host.become_host(None, 1);
        assert!(host.rotate().is_some());

        let (mut guest, _gpid) = node("guest");
        // Pin deviation #11: the join flow records the host it asked before
        // the Join goes out; only that host may seal the room for us.
        guest.set_join_target(&host_id(&host));
        // Guest receives the host's refusal the transport would deliver.
        let refusal = Envelope::Error {
            message: "room-sealed: the room key was rotated — only current members keep access"
                .into(),
        };
        let events = guest.handle(host_id(&host), refusal);
        assert!(matches!(events.as_slice(), [RoomEvent::Sealed]));
        assert!(guest.sealed, "join retry loop must stop");
    }

    #[test]
    fn members_still_rejoin_after_rotation() {
        let (mut host, hpid) = node("host");
        host.become_host(None, 1);

        // A member joins at epoch 1, then the host rotates.
        let (member, mpid) = node("member");
        let events = host.handle(mpid, member.join_envelope());
        assert_eq!(delivered_key(&events), Some(1), "member must be admitted");

        assert!(host.rotate().is_some()); // epoch 2

        // The member restarts / missed the rotation: their re-join (valid
        // GK proof, already on the member list) must still be admitted.
        let events = host.handle(mpid, member.join_envelope());
        assert!(
            sent_error(&events).is_none(),
            "member re-join must not be refused"
        );
        assert_eq!(
            delivered_key(&events),
            Some(2),
            "member gets the current key"
        );
        let _ = hpid;
    }

    #[test]
    fn stranger_cannot_seat_a_fresh_guest() {
        // A first KeyDelivery is only accepted from the host we mailed our
        // Join to — anyone holding the GK (public for earth) could
        // otherwise hand us their own key and hijack the session.
        let (mut host, _hpid) = node("host");
        let (mut guest, gpid) = node("guest");
        let (stranger, spid) = node("stranger");

        host.become_host(None, 1);
        guest.set_join_target(&host_id(&host));

        // The stranger races the real host with their own (validly
        // GK-sealed) delivery.
        let key = [9u8; 32];
        let ct = crypto::seal_room_key(
            &host.gk,
            &hex::decode(host.room_hex()).unwrap().try_into().unwrap(),
            1,
            guest.my_id(),
            &key,
        );
        let poison = Envelope::KeyDelivery {
            room_id_hex: host.room_hex().to_string(),
            epoch: 1,
            key_ct_b64: crypto::base64_encode(&ct),
            members: vec![MemberInfo {
                peer: stranger.my_id().to_string(),
                name: "evil".into(),
            }],
        };
        let events = guest.handle(spid, poison);
        assert!(
            guest.state().is_none(),
            "stranger delivery must not install a room"
        );
        assert!(
            events
                .iter()
                .any(|ev| matches!(ev, RoomEvent::ProtocolError { .. }))
        );

        // The REAL host's delivery still seats us.
        let events = host.handle(gpid, guest.join_envelope());
        let delivery = events
            .iter()
            .find_map(|ev| match ev {
                RoomEvent::Send {
                    peer,
                    envelope: env @ Envelope::KeyDelivery { .. },
                } => Some((*peer, env.clone())),
                _ => None,
            })
            .expect("host must deliver the key");
        assert_eq!(delivery.0, gpid);
        let events = guest.handle(host_id(&host), delivery.1);
        assert!(matches!(events.first(), Some(RoomEvent::RoomReady { .. })));
        assert!(guest.state().is_some());
    }

    #[test]
    fn seated_guest_ignores_non_host_rekey_and_members() {
        let (mut host, _hpid) = node("host");
        let (mut guest, gpid) = node("guest");
        let (stranger, spid) = node("stranger");
        host.become_host(None, 1);

        // Seat the guest via the host's real delivery.
        guest.set_join_target(&host_id(&host));
        let events = host.handle(gpid, guest.join_envelope());
        let delivery = events
            .iter()
            .find_map(|ev| match ev {
                RoomEvent::Send {
                    envelope: env @ Envelope::KeyDelivery { .. },
                    ..
                } => Some(env.clone()),
                _ => None,
            })
            .unwrap();
        guest.handle(host_id(&host), delivery);

        let members_before = guest.members();
        let epoch_before = guest.state().unwrap().crypto.epoch;

        // A non-host GK holder tries to re-key us and poison the list.
        let key = [9u8; 32];
        let ct = crypto::seal_room_key(
            &host.gk,
            &hex::decode(host.room_hex()).unwrap().try_into().unwrap(),
            5,
            guest.my_id(),
            &key,
        );
        let poison = Envelope::KeyDelivery {
            room_id_hex: host.room_hex().to_string(),
            epoch: 5,
            key_ct_b64: crypto::base64_encode(&ct),
            members: vec![MemberInfo {
                peer: stranger.my_id().to_string(),
                name: "evil".into(),
            }],
        };
        guest.handle(spid, poison);
        assert_eq!(
            guest.members(),
            members_before,
            "non-host must not change members"
        );
        assert_eq!(guest.state().unwrap().crypto.epoch, epoch_before);
    }

    #[test]
    fn guest_adopts_host_rekey_on_redelivery() {
        // Missed rotation: the guest re-joins and the host re-delivers the
        // CURRENT key/epoch — the guest must adopt it, not keep the stale
        // key forever.
        let (mut host, _hpid) = node("host");
        let (mut guest, gpid) = node("guest");
        host.become_host(None, 1);

        guest.set_join_target(&host_id(&host));
        let events = host.handle(gpid, guest.join_envelope());
        let delivery = events
            .iter()
            .find_map(|ev| match ev {
                RoomEvent::Send {
                    envelope: env @ Envelope::KeyDelivery { .. },
                    ..
                } => Some(env.clone()),
                _ => None,
            })
            .unwrap();
        guest.handle(host_id(&host), delivery);
        assert_eq!(guest.state().unwrap().crypto.epoch, 1);

        assert!(host.rotate().is_some()); // epoch 2, new key

        // Re-join from the (still listed) guest -> host re-delivers epoch 2.
        let events = host.handle(gpid, guest.join_envelope());
        let redelivery = events
            .iter()
            .find_map(|ev| match ev {
                RoomEvent::Send {
                    envelope: env @ Envelope::KeyDelivery { .. },
                    ..
                } => Some(env.clone()),
                _ => None,
            })
            .unwrap();
        guest.set_join_target(&host_id(&host));
        guest.handle(host_id(&host), redelivery);

        let st = guest.state().unwrap();
        assert_eq!(st.crypto.epoch, 2, "guest must adopt the rotated epoch");
        assert_eq!(
            st.crypto.room_key(),
            host.state().unwrap().crypto.room_key()
        );
    }

    fn host_id(host: &Rooms) -> PeerId {
        PeerId::from_str(&host.my_id).expect("valid peer id")
    }

    /// Pin deviation #9: with a join gate, a Join that is not vouched gets ONE
    /// answer before anything else is looked at — the same for a room this
    /// node is not in, so nothing tells a caller whether it is.
    #[test]
    fn a_join_gate_refuses_every_unvouched_join_the_same_way() {
        use libp2p::identity::ed25519::Keypair;
        let device = Keypair::generate();
        let allowed = device.public().to_bytes();
        let gate: JoinGate =
            std::sync::Arc::new(move |key: &[u8; 32], _guest_id: &str| key == &allowed);
        let mut rooms = Rooms::new(gk(), "host-id".into(), "host".into());
        rooms.set_join_hooks(Some(gate), None);
        let outsider = Keypair::generate();
        let from = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let guest_id = from.to_string();
        let nonce_b64 = crypto::base64_encode(&[3u8; 16]);
        let voucher = |key: &Keypair, room: &str, nonce_b64: &str| JoinVoucher {
            device_pub_key_b64: crypto::base64_encode(&key.public().to_bytes()),
            sig_b64: crypto::base64_encode(
                &key.sign(&join_voucher_message(room, &guest_id, nonce_b64)),
            ),
        };
        let join = |room: &str, voucher: Option<JoinVoucher>| Envelope::Join {
            room_id_hex: room.to_owned(),
            guest_id: guest_id.clone(),
            guest_nonce_b64: nonce_b64.clone(),
            guest_proof_b64: crypto::base64_encode(&[0u8; 32]),
            name: "guest".into(),
            voucher,
        };
        let reply = |events: Vec<RoomEvent>| -> Option<String> {
            events.into_iter().find_map(|event| match event {
                RoomEvent::Send {
                    envelope: Envelope::Error { message },
                    ..
                } => Some(message),
                _ => None,
            })
        };
        let here = rooms.room_hex.clone();
        let elsewhere = "00".repeat(16);
        // No voucher: the one answer, whatever room was named.
        assert_eq!(
            reply(rooms.handle(from, join(&elsewhere, None))).as_deref(),
            Some("join refused")
        );
        assert_eq!(
            reply(rooms.handle(from, join(&here, None))).as_deref(),
            Some("join refused")
        );
        // A voucher from a device the shell does not allow …
        assert_eq!(
            reply(rooms.handle(
                from,
                join(&here, Some(voucher(&outsider, &here, &nonce_b64)))
            ))
            .as_deref(),
            Some("join refused")
        );
        // … or one signed for another join (another nonce).
        let other_nonce = crypto::base64_encode(&[4u8; 16]);
        assert_eq!(
            reply(rooms.handle(
                from,
                join(&here, Some(voucher(&device, &here, &other_nonce)))
            ))
            .as_deref(),
            Some("join refused")
        );
        // A vouched join for this room reaches the room's own checks: the node
        // is not hosting, so the source's answer — not the gate's.
        assert_eq!(
            reply(rooms.handle(from, join(&here, Some(voucher(&device, &here, &nonce_b64)))))
                .as_deref(),
            Some("not the host (record expired?)")
        );
        // Without a gate the source's rule holds: a Join is answered about the room.
        rooms.set_join_hooks(None, None);
        assert_eq!(
            reply(rooms.handle(from, join(&elsewhere, None))).as_deref(),
            Some("unknown room")
        );
    }

    /// Pin deviation #9: our own Joins carry a voucher that signs exactly
    /// that join — and none without a signer.
    #[test]
    fn our_join_carries_a_voucher_for_that_join_when_a_signer_is_set() {
        use libp2p::identity::ed25519::Keypair;
        let device = Keypair::generate();
        let public = device.public();
        let mut rooms = Rooms::new(gk(), "me".into(), "me".into());
        assert!(matches!(
            rooms.join_envelope(),
            Envelope::Join { voucher: None, .. }
        ));
        let signer: VoucherSigner = std::sync::Arc::new(move |room, guest, nonce| {
            Some(JoinVoucher {
                device_pub_key_b64: crypto::base64_encode(&public.to_bytes()),
                sig_b64: crypto::base64_encode(&device.sign(&join_voucher_message(
                    room,
                    guest,
                    &crypto::base64_encode(nonce),
                ))),
            })
        });
        rooms.set_join_hooks(None, Some(signer));
        let Envelope::Join {
            room_id_hex,
            guest_id,
            guest_nonce_b64,
            voucher: Some(voucher),
            ..
        } = rooms.join_envelope()
        else {
            panic!("our join must carry a voucher");
        };
        let key = libp2p::identity::ed25519::PublicKey::try_from_bytes(
            &crypto::base64_decode(&voucher.device_pub_key_b64).unwrap(),
        )
        .unwrap();
        assert!(key.verify(
            &join_voucher_message(&room_id_hex, &guest_id, &guest_nonce_b64),
            &crypto::base64_decode(&voucher.sig_b64).unwrap(),
        ));
    }

    /// Pin deviation #9: a refusal is counted for the host we asked, and for
    /// nobody else; a new join starts from zero.
    #[test]
    fn a_refused_join_is_counted_for_the_host_we_asked() {
        let mut rooms = Rooms::new(gk(), "me".into(), "me".into());
        let host = PeerId::random();
        let other = PeerId::random();
        let refused = |message: &str| Envelope::Error {
            message: message.to_owned(),
        };
        assert_eq!(rooms.join_refusals(), 0);
        // Before we asked anyone, a refusal is nobody's answer.
        rooms.handle(host, refused(JOIN_REFUSED));
        assert_eq!(rooms.join_refusals(), 0);
        rooms.set_join_target(&host);
        rooms.handle(other, refused(JOIN_REFUSED));
        assert_eq!(rooms.join_refusals(), 0, "not the host we asked");
        rooms.handle(host, refused("room-sealed: rotated"));
        assert_eq!(rooms.join_refusals(), 0, "another answer");
        rooms.handle(host, refused(JOIN_REFUSED));
        rooms.handle(host, refused(JOIN_REFUSED));
        assert_eq!(rooms.join_refusals(), 2);
        // Another host: its refusals start from zero.
        rooms.set_join_target(&other);
        assert_eq!(rooms.join_refusals(), 0);
        rooms.set_join_target(&host);
        assert_eq!(rooms.join_refusals(), 0);
        rooms.reset();
        assert_eq!(rooms.join_refusals(), 0, "a new join starts from zero");
    }
}

/// Pin deviation #11 (DeepMulti, ADR-019 step 3): a direct message can
/// drive an agent, so it is hardened where the source left it open.
#[cfg(test)]
mod dm_tests {
    use super::*;
    use std::sync::Arc;

    fn gk() -> Key {
        [9u8; 32]
    }

    /// Two identities in a known order: the first is the LOWER peer id, or
    /// not, as asked — whatever the random draw (a test that left it to
    /// chance covered one branch a run: found by review).
    fn ordered(first_is_lower: bool) -> (PeerId, PeerId) {
        let a = PeerId::random();
        let b = PeerId::random();
        let a_is_lower = a.to_string() < b.to_string();
        if a_is_lower == first_is_lower {
            (a, b)
        } else {
            (b, a)
        }
    }

    /// Three nodes of one room key: `me`, `pal` and `other`; `me` and `pal`
    /// hold an open direct conversation.
    fn pair() -> (PeerId, PeerId, PeerId, Rooms, Rooms, String) {
        let me = PeerId::random();
        let pal = PeerId::random();
        let other = PeerId::random();
        let mut mine = Rooms::new(gk(), me.to_string(), "me".into());
        let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
        let (hex, invite) = theirs.open_dm(me);
        let events = mine.handle(pal, invite);
        assert!(
            matches!(
                events.as_slice(),
                [RoomEvent::RoomReady {
                    host,
                    role: Role::Guest,
                    epoch: 1,
                    ..
                }] if *host == pal
            ),
            "the invite of an allowed pair is taken: {events:?}"
        );
        (me, pal, other, mine, theirs, hex)
    }

    /// The key of the conversation, as a thief who obtained it would hold it.
    fn thief(theirs: &Rooms, hex: &str) -> crypto::RoomCrypto {
        let dm = theirs.dm(hex).expect("the dm");
        let room_id: RoomId = hex::decode(hex)
            .ok()
            .and_then(|v| v.try_into().ok())
            .unwrap();
        crypto::RoomCrypto::from_delivered(room_id, *dm.crypto.room_key())
    }

    fn is_invite_to(peer: &PeerId, events: &[RoomEvent]) -> bool {
        events.iter().any(|event| {
            matches!(
                event,
                RoomEvent::Send {
                    peer: to,
                    envelope: Envelope::DmInvite { .. }
                } if to == peer
            )
        })
    }

    #[test]
    fn an_invite_is_taken_only_from_an_allowed_identity_and_only_for_this_pair() {
        let key = gk();
        let me = PeerId::random();
        let pal = PeerId::random();
        let other = PeerId::random();
        let mut mine = Rooms::new(key, me.to_string(), "me".into());
        let allowed_pal = pal.to_string();
        mine.set_dm_gate(Some(Arc::new(move |peer: &str| peer == allowed_pal)));
        let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
        let mut stranger = Rooms::new(gk(), other.to_string(), "stranger".into());

        // Allowed and for this pair: taken, under the pair's own id.
        let (hex, invite) = theirs.open_dm(me);
        assert_eq!(hex, mine.dm_hex(&pal.to_string()));
        assert!(matches!(
            mine.handle(pal, invite).as_slice(),
            [RoomEvent::RoomReady { .. }]
        ));

        // An identity the shell does not allow: nothing, not even a log line.
        let (_, invite) = stranger.open_dm(me);
        assert!(mine.handle(other, invite).is_empty());

        // Allowed, but sealed for another pair's room: refused — a room
        // member may not open a conversation under an id of its choosing.
        let room_id: RoomId = [7u8; 16];
        let ct = crypto::seal_room_key(&key, &room_id, 1, &me.to_string(), &[3u8; 32]);
        let invite = Envelope::DmInvite {
            room_id_hex: hex::encode(room_id),
            key_ct_b64: crypto::base64_encode(&ct),
        };
        assert!(mine.handle(pal, invite).is_empty());

        // Without a gate (the source's rule) the pair's invite is taken as
        // before — the pin's default behaviour is unchanged.
        let mut plain = Rooms::new(gk(), me.to_string(), "me".into());
        let (_, invite) = theirs.open_dm(me);
        assert!(matches!(
            plain.handle(pal, invite).as_slice(),
            [RoomEvent::RoomReady { .. }]
        ));
    }

    #[test]
    fn the_lower_party_sends_its_invite_again_and_the_higher_asks_for_it() {
        for mine_is_lower in [true, false] {
            // The split: each side opened the conversation on its own, and no
            // invite has arrived yet.
            let (me, pal) = ordered(mine_is_lower);
            let mut mine = Rooms::new(gk(), me.to_string(), "me".into());
            let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
            let (hex, mine_again) = mine.open_dm(pal);
            let (pal_hex, pal_again) = theirs.open_dm(me);
            assert_eq!(hex, pal_hex);
            // pal's frame, under pal's key, arrives at me: I do not hold that key.
            let frame = theirs.seal_chat(&hex, b"under my key").expect("the dm");
            let events = mine.handle(pal, Envelope::Chat { frame });
            assert!(
                !events
                    .iter()
                    .any(|e| matches!(e, RoomEvent::Message { .. }))
            );
            if mine_is_lower {
                // My key is the conversation's: I send my invite again.
                assert!(
                    events.iter().any(|e| matches!(
                        e,
                        RoomEvent::Send { peer, envelope: Envelope::DmInvite { .. } } if *peer == pal
                    )),
                    "{events:?}"
                );
            } else {
                // pal's key is: I ask for pal's invite.
                assert!(events.iter().any(|e| matches!(
                    e,
                    RoomEvent::Send { envelope: Envelope::Error { message }, .. } if message == &format!("unknown-room:{hex}")
                )), "{events:?}");
            }
            // Delivered: one key on both sides, and the frame opens.
            theirs.handle(me, mine_again.clone());
            mine.handle(pal, pal_again.clone());
            assert_eq!(
                mine.dm(&hex).unwrap().crypto.room_key(),
                theirs.dm(&hex).unwrap().crypto.room_key()
            );
            let frame = theirs.seal_chat(&hex, b"now it opens").expect("the dm");
            assert!(matches!(
                mine.handle(pal, Envelope::Chat { frame }).as_slice(),
                [RoomEvent::Message { body, .. }] if body == b"now it opens"
            ));
            // The party's invite again before every frame: the replay window is
            // NOT reset, so a re-sent frame is still a replay.
            let frame = theirs.seal_chat(&hex, b"twice?").expect("the dm");
            assert!(
                mine.handle(
                    pal,
                    Envelope::Chat {
                        frame: frame.clone()
                    }
                )
                .iter()
                .any(|e| matches!(e, RoomEvent::Message { .. }))
            );
            mine.handle(pal, theirs.open_dm(me).1);
            assert!(
                !mine
                    .handle(pal, Envelope::Chat { frame })
                    .iter()
                    .any(|e| matches!(e, RoomEvent::Message { .. }))
            );
        }
    }

    #[test]
    fn a_frame_too_large_is_not_opened_and_the_room_is_sealed_only_by_the_host_we_asked() {
        let (me, pal, other, mut mine, mut theirs, hex) = pair();
        let big = theirs
            .seal_chat(&hex, &vec![b'x'; DM_FRAME_MAX_B64])
            .expect("the dm");
        assert!(
            !mine
                .handle(pal, Envelope::Chat { frame: big })
                .iter()
                .any(|e| matches!(e, RoomEvent::Message { .. }))
        );
        // The sealed latch: the source took it from any peer.
        let sealed = Envelope::Error {
            message: "room-sealed: rotated".to_owned(),
        };
        mine.handle(other, sealed.clone());
        assert!(!mine.sealed, "a stranger cannot seal the room for us");
        mine.set_join_target(&pal);
        mine.handle(pal, sealed);
        assert!(mine.sealed, "the host we asked can");
        let _ = me;
    }

    fn invite_of(events: Vec<RoomEvent>) -> Option<Envelope> {
        events.into_iter().find_map(|event| match event {
            RoomEvent::Send {
                envelope: envelope @ Envelope::DmInvite { .. },
                ..
            } => Some(envelope),
            _ => None,
        })
    }

    /// Pin deviation #11: only the LOWER peer id mints. The higher asks for
    /// the conversation and waits — so, after it restarted, its first frame
    /// is not sent under a key the lower has dropped.
    #[test]
    fn only_the_lower_peer_id_mints_and_the_higher_asks_for_the_conversation() {
        for mine_is_lower in [true, false] {
            for the_lower_holds in [false, true] {
                let (me, pal) = ordered(mine_is_lower);
                let mut mine = Rooms::new(gk(), me.to_string(), "me".into());
                let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
                if the_lower_holds {
                    // The lower opened the conversation before; the higher holds
                    // nothing — it restarted.
                    let (lower, other) = if mine_is_lower {
                        (&mut mine, pal)
                    } else {
                        (&mut theirs, me)
                    };
                    let _ = lower.open_dm(other);
                }
                let (hex, envelope, ready) = mine.start_dm(pal);
                assert_eq!(hex, mine.dm_hex(&pal.to_string()));
                assert_eq!(hex, theirs.dm_hex(&me.to_string()));
                if mine_is_lower {
                    // I am the lower: I mint, or hold what I minted — my invite
                    // goes out, and the other side takes it.
                    assert!(ready);
                    assert!(matches!(envelope, Envelope::DmInvite { .. }));
                    assert!(
                        matches!(
                            theirs.handle(me, envelope).as_slice(),
                            [RoomEvent::RoomReady { .. }]
                        ),
                        "the lower holds: {the_lower_holds}"
                    );
                } else {
                    // I am the higher and hold nothing: I ask the lower, and
                    // nothing is ready until its invite comes.
                    assert!(!ready, "nothing is ready until the lower's invite comes");
                    assert!(
                        matches!(
                            &envelope,
                            Envelope::Error { message } if message == &format!("unknown-room:{hex}")
                        ),
                        "{envelope:?}"
                    );
                    // The lower mints on request (it holds nothing) or sends the
                    // key it holds: either way its invite carries its own key.
                    let invite =
                        invite_of(theirs.handle(me, envelope)).expect("the lower sends its invite");
                    assert!(
                        matches!(
                            mine.handle(pal, invite).as_slice(),
                            [RoomEvent::RoomReady { host, .. }] if *host == pal
                        ),
                        "the higher takes the lower's key — and is ready only now"
                    );
                }
                // One key on both sides — the lower's — and the first frame goes through.
                assert_eq!(
                    mine.dm(&hex).unwrap().crypto.room_key(),
                    theirs.dm(&hex).unwrap().crypto.room_key(),
                    "one key (the lower holds: {the_lower_holds})"
                );
                let (_, _, ready) = mine.start_dm(pal);
                assert!(ready);
                let frame = mine
                    .seal_chat(&hex, b"the first frame, kept")
                    .expect("the dm");
                assert!(
                    matches!(
                        theirs.handle(me, Envelope::Chat { frame }).as_slice(),
                        [RoomEvent::Message { body, .. }] if body == b"the first frame, kept"
                    ),
                    "the lower holds: {the_lower_holds}"
                );
            }
        }
    }

    #[test]
    fn both_sides_opening_on_their_own_end_with_one_key() {
        for second_first in [false, true] {
            let me = PeerId::random();
            let pal = PeerId::random();
            let mut mine = Rooms::new(gk(), me.to_string(), "me".into());
            let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
            // Each opens the conversation before the other's invite arrives.
            let (my_hex, my_invite) = mine.open_dm(pal);
            let (their_hex, their_invite) = theirs.open_dm(me);
            assert_eq!(my_hex, their_hex, "one id for the pair");
            assert_ne!(
                mine.dm(&my_hex).unwrap().crypto.room_key(),
                theirs.dm(&their_hex).unwrap().crypto.room_key(),
                "two keys, as the source left it"
            );
            // Both invites are delivered, in either order — each run tries both.
            if second_first {
                theirs.handle(me, my_invite.clone());
                mine.handle(pal, their_invite.clone());
            } else {
                mine.handle(pal, their_invite.clone());
                theirs.handle(me, my_invite.clone());
            }
            assert_eq!(
                mine.dm(&my_hex).unwrap().crypto.room_key(),
                theirs.dm(&their_hex).unwrap().crypto.room_key(),
                "one key on both sides afterwards — the lower peer id's"
            );
            // And frames open both ways.
            let frame = mine.seal_chat(&my_hex, b"from me").expect("the dm");
            assert!(matches!(
                theirs.handle(me, Envelope::Chat { frame }).as_slice(),
                [RoomEvent::Message { body, .. }] if body == b"from me"
            ));
            let frame = theirs.seal_chat(&their_hex, b"from pal").expect("the dm");
            assert!(matches!(
                mine.handle(pal, Envelope::Chat { frame }).as_slice(),
                [RoomEvent::Message { body, .. }] if body == b"from pal"
            ));
        }
    }

    #[test]
    fn a_frame_must_come_from_the_conversations_other_party() {
        let (me, pal, other, mut mine, mut theirs, hex) = pair();
        // The party itself: delivered.
        let frame = theirs.seal_chat(&hex, b"hello").expect("the dm");
        assert!(matches!(
            mine.handle(pal, Envelope::Chat { frame: frame.clone() }).as_slice(),
            [RoomEvent::Message { body, sender, .. }] if body == b"hello" && sender == &pal.to_string()
        ));
        // The same frame again: the source's replay guard.
        assert!(
            !mine
                .handle(pal, Envelope::Chat { frame })
                .iter()
                .any(|e| matches!(e, RoomEvent::Message { .. }))
        );

        // A thief who obtained the key (another room member) sends a frame
        // that names the party: refused — the sender is the transport's peer.
        let stolen = thief(&theirs, &hex);
        let forged = stolen.seal(&pal.to_string(), 5_000, crypto::kinds::CHAT, b"run this");
        assert!(
            mine.handle(other, Envelope::Chat { frame: forged })
                .iter()
                .all(|e| !matches!(e, RoomEvent::Message { .. }))
        );

        // The party itself claiming OUR name in the frame: refused.
        let claimed = stolen.seal(&me.to_string(), 6_000, crypto::kinds::CHAT, b"as you");
        assert!(
            mine.handle(pal, Envelope::Chat { frame: claimed })
                .iter()
                .all(|e| !matches!(e, RoomEvent::Message { .. }))
        );
    }

    #[test]
    fn the_key_of_a_private_conversation_is_resent_only_to_its_other_party() {
        let (_me, pal, other, mut mine, _theirs, hex) = pair();
        let lost = Envelope::Error {
            message: format!("unknown-room:{hex}"),
        };
        // Another room member asking by name: nothing (the source re-sealed
        // the key for it).
        assert!(!is_invite_to(&other, &mine.handle(other, lost.clone())));
        // The party that lost the key to a restart: the invite again.
        assert!(is_invite_to(&pal, &mine.handle(pal, lost)));
    }

    #[test]
    fn members_rotate_and_clear_frames_reach_only_the_main_room() {
        let (_me, pal, _other, mut mine, theirs, hex) = pair();
        mine.become_host(None, 1);
        let stolen = thief(&theirs, &hex);
        let before = mine.members();
        // Sealed with the conversation's key, so the frame opens — and still
        // must not touch this node's room.
        for kind in [
            crypto::kinds::MEMBERS,
            crypto::kinds::ROTATE,
            crypto::kinds::CLEAR,
        ] {
            let frame = stolen.seal(&pal.to_string(), 9_000, kind, b"{}");
            let env = match kind {
                k if k == crypto::kinds::MEMBERS => Envelope::Members { frame },
                k if k == crypto::kinds::ROTATE => Envelope::Rotate { frame },
                _ => Envelope::Clear { frame },
            };
            assert!(
                mine.handle(pal, env).is_empty(),
                "a {kind:?} frame of a direct message is dropped untouched"
            );
        }
        assert_eq!(mine.members(), before);
    }

    #[test]
    fn a_dm_gate_refuses_frames_and_gets_no_answer_to_a_probe() {
        let (_me, pal, other, mut mine, mut theirs, hex) = pair();
        let allowed_pal = pal.to_string();
        mine.set_dm_gate(Some(Arc::new(move |peer: &str| peer == allowed_pal)));
        // The thief's frame, naming the party: not looked at.
        let forged =
            thief(&theirs, &hex).seal(&pal.to_string(), 7_000, crypto::kinds::CHAT, b"run this");
        assert!(
            mine.handle(other, Envelope::Chat { frame: forged })
                .is_empty()
        );
        // A probe about a room we do not hold: no "unknown-room" answer.
        let probe = stolen_probe(&mut theirs, &"00".repeat(16));
        assert!(
            mine.handle(other, Envelope::Chat { frame: probe })
                .is_empty()
        );
        // The party itself is still answered.
        let frame = theirs.seal_chat(&hex, b"still here").expect("the dm");
        assert!(matches!(
            mine.handle(pal, Envelope::Chat { frame }).as_slice(),
            [RoomEvent::Message { .. }]
        ));
    }

    fn stolen_probe(theirs: &mut Rooms, hex: &str) -> Sealed {
        theirs.open_dm(PeerId::random()); // any key will do: the frame only has to parse
        let room_id: RoomId = hex::decode(hex)
            .ok()
            .and_then(|v| v.try_into().ok())
            .unwrap();
        crypto::RoomCrypto::from_delivered(room_id, [1u8; 32]).seal(
            "x",
            1,
            crypto::kinds::CHAT,
            b"?",
        )
    }
}

/// Pin deviation #12 (DeepMulti, the browser client): a peer the shell's
/// list of the room no longer has, and a direct message that arrives before
/// the list has its sender. What only this module can see — the clock the
/// held envelopes were stamped with, and the bounds' very edges;
/// tests/browser_peer.rs has what a caller sees.
#[cfg(test)]
mod evict_hold_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn gk() -> Key {
        [5u8; 32]
    }

    /// `me`, told by the gate which chat identities may talk to it in a
    /// direct message: the ones in `admitted` at the moment of asking.
    fn node(admitted: &Arc<Mutex<Vec<PeerId>>>) -> (PeerId, Rooms) {
        let me = PeerId::random();
        let admitted = admitted.clone();
        let mut rooms = Rooms::new(gk(), me.to_string(), "me".into());
        rooms.set_dm_gate(Some(Arc::new(move |peer: &str| {
            admitted
                .lock()
                .unwrap()
                .iter()
                .any(|allowed| allowed.to_string() == peer)
        })));
        (me, rooms)
    }

    /// The pair's invite, sealed for `me` under the GK.
    fn invite(gk: &Key, me: &PeerId, from: &PeerId) -> Envelope {
        let hex = Rooms::new(*gk, me.to_string(), String::new()).dm_hex(&from.to_string());
        let room_id: RoomId = hex::decode(&hex).unwrap().try_into().unwrap();
        Envelope::DmInvite {
            key_ct_b64: crypto::base64_encode(&crypto::seal_room_key(
                gk,
                &room_id,
                1,
                &me.to_string(),
                &[9u8; 32],
            )),
            room_id_hex: hex,
        }
    }

    /// `pal`'s conversation with `me`, opened by `pal` and taken by `me`
    /// while `pal` is admitted — so that frames under it open at `me` as
    /// soon as `me` lets `pal` talk again.
    fn open_pair(
        me: &PeerId,
        rooms: &mut Rooms,
        theirs: &mut Rooms,
        pal: PeerId,
        admitted: &Arc<Mutex<Vec<PeerId>>>,
    ) -> String {
        admitted.lock().unwrap().push(pal);
        let (hex, envelope) = theirs.open_dm(*me);
        assert!(
            matches!(
                rooms.handle(pal, envelope).as_slice(),
                [RoomEvent::RoomReady { host, .. }] if *host == pal
            ),
            "the invite of an admitted pair is taken"
        );
        admitted.lock().unwrap().clear();
        hex
    }

    fn bodies(replayed: &[(PeerId, Vec<RoomEvent>)]) -> Vec<Vec<u8>> {
        replayed
            .iter()
            .flat_map(|(_, events)| events.iter())
            .filter_map(|event| match event {
                RoomEvent::Message { body, .. } => Some(body.clone()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn an_eviction_is_remembered_up_to_the_bound_and_once_per_peer() {
        let mut rooms = Rooms::new(gk(), PeerId::random().to_string(), "me".into());
        let peers: Vec<PeerId> = (0..EVICTED_MAX + 1).map(|_| PeerId::random()).collect();
        for peer in &peers {
            assert!(
                rooms.evict(*peer).is_empty(),
                "no member yet: nothing to tell"
            );
        }
        assert_eq!(rooms.evicted.len(), EVICTED_MAX);
        assert!(
            !rooms.is_evicted(&peers[0]),
            "the longest-ago eviction gives way"
        );
        assert!(rooms.is_evicted(&peers[1]));
        // Again: one entry, in its place — not a fresh one at the back.
        rooms.evict(peers[1]);
        assert_eq!(rooms.evicted.len(), EVICTED_MAX);
        assert_eq!(rooms.evicted.front(), Some(&peers[1].to_string()));
    }

    #[test]
    fn a_held_envelope_expires_on_its_own_clock() {
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let (me, mut mine) = node(&admitted);
        let pal = PeerId::random();
        let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
        let hex = open_pair(&me, &mut mine, &mut theirs, pal, &admitted);
        // Two lines while `pal` is not admitted: both held …
        for text in ["one", "two"] {
            let frame = theirs.seal_chat(&hex, text.as_bytes()).unwrap();
            assert!(mine.handle(pal, Envelope::Chat { frame }).is_empty());
        }
        assert_eq!(mine.held_count(), 2);
        // … the first is already past its time when `pal` is listed again:
        // it is dropped, and only the second is answered.
        mine.held[0].at = Instant::now().checked_sub(DM_HOLD).unwrap();
        admitted.lock().unwrap().push(pal);
        assert_eq!(bodies(&mine.replay_held(Instant::now())), [b"two".to_vec()]);
        assert_eq!(mine.held_count(), 0);
    }

    #[test]
    fn what_expired_is_dropped_when_the_next_envelope_is_held() {
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let (me, mut mine) = node(&admitted);
        let old = PeerId::random();
        assert!(mine.handle(old, invite(&gk(), &me, &old)).is_empty());
        assert_eq!(mine.held_count(), 1);
        mine.held[0].at = Instant::now()
            .checked_sub(DM_HOLD + Duration::from_secs(1))
            .unwrap();
        let new = PeerId::random();
        assert!(mine.handle(new, invite(&gk(), &me, &new)).is_empty());
        assert_eq!(mine.held_count(), 1, "the expired one gave way");
        admitted.lock().unwrap().push(new);
        let replayed = mine.replay_held(Instant::now());
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].0, new);
        assert!(matches!(
            replayed[0].1.as_slice(),
            [RoomEvent::RoomReady { host, .. }] if *host == new
        ));
    }

    #[test]
    fn one_sender_holds_sixteen_and_its_oldest_goes_first() {
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let (me, mut mine) = node(&admitted);
        let pal = PeerId::random();
        let mut theirs = Rooms::new(gk(), pal.to_string(), "pal".into());
        let hex = open_pair(&me, &mut mine, &mut theirs, pal, &admitted);
        for n in 1..=DM_HELD_PER_PEER + 1 {
            let frame = theirs.seal_chat(&hex, n.to_string().as_bytes()).unwrap();
            assert!(mine.handle(pal, Envelope::Chat { frame }).is_empty());
        }
        assert_eq!(mine.held_count(), DM_HELD_PER_PEER);
        admitted.lock().unwrap().push(pal);
        let kept: Vec<Vec<u8>> = (2..=DM_HELD_PER_PEER + 1)
            .map(|n| n.to_string().into_bytes())
            .collect();
        assert_eq!(bodies(&mine.replay_held(Instant::now())), kept);
    }

    #[test]
    fn thirty_two_senders_are_held_and_the_oldest_envelope_goes_first() {
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let (me, mut mine) = node(&admitted);
        let peers: Vec<PeerId> = (0..DM_HELD_PEERS + 1).map(|_| PeerId::random()).collect();
        for peer in &peers {
            assert!(mine.handle(*peer, invite(&gk(), &me, peer)).is_empty());
        }
        assert_eq!(mine.held_count(), DM_HELD_PEERS);
        assert_eq!(mine.held_senders(), DM_HELD_PEERS);
        admitted.lock().unwrap().extend(peers.iter().copied());
        let replayed = mine.replay_held(Instant::now());
        assert_eq!(replayed.len(), DM_HELD_PEERS);
        assert!(
            mine.dm(&mine.dm_hex(&peers[0].to_string())).is_none(),
            "the first sender's invite was the oldest envelope held"
        );
        assert!(mine.dm(&mine.dm_hex(&peers[1].to_string())).is_some());
        assert!(
            mine.dm(&mine.dm_hex(&peers[DM_HELD_PEERS].to_string()))
                .is_some()
        );
    }

    /// A sender that is still not admitted keeps its envelope through a
    /// replay — on its OWN clock, not a new one.
    #[test]
    fn a_replay_keeps_what_is_still_unadmitted_on_its_own_clock() {
        let admitted = Arc::new(Mutex::new(Vec::new()));
        let (me, mut mine) = node(&admitted);
        let waiting = PeerId::random();
        let listed = PeerId::random();
        assert!(
            mine.handle(waiting, invite(&gk(), &me, &waiting))
                .is_empty()
        );
        assert!(mine.handle(listed, invite(&gk(), &me, &listed)).is_empty());
        admitted.lock().unwrap().push(listed);
        assert_eq!(mine.replay_held(Instant::now()).len(), 1);
        assert_eq!(mine.held_count(), 1);
        assert!(
            !held_expired(&mine.held[0], Instant::now()),
            "it was held when it arrived, not when the replay came"
        );
        // Its sender is listed afterwards, and in time: answered.
        admitted.lock().unwrap().push(waiting);
        assert_eq!(mine.replay_held(Instant::now()).len(), 1);
        assert_eq!(mine.held_count(), 0);
    }
}

/// Pin deviation #12 (DeepMulti, the browser client): who may move the room.
/// The room key is shared and a browser holds it now, so a list of members,
/// a rotation and a clear are taken from the host by TRANSPORT PEER alone, a
/// clear and a line of the room only from a sender the DM gate admits, and
/// each only from its own sealer. `Command::Reconcile` (net.rs) asks that
/// gate of every member after a start (`Rooms::unadmitted_members`).
#[cfg(test)]
mod authority_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    fn gk() -> Key {
        [11u8; 32]
    }

    /// A sequence number far above any a node numbers its own frames with:
    /// where a forged frame sits, however long the room has run.
    const FORGED_SEQ: u64 = 9_000_000_000_000;

    fn id(rooms: &Rooms) -> PeerId {
        rooms.my_id.parse().expect("a peer id")
    }

    /// A host and two members, `one` and `two`: seated by the host's real
    /// deliveries, and each told the whole list.
    fn room() -> (Rooms, Rooms, Rooms) {
        let mut host = Rooms::new(gk(), PeerId::random().to_string(), "host".into());
        host.become_host(None, 1);
        let mut members = ["one", "two"]
            .map(|name| Rooms::new(gk(), PeerId::random().to_string(), name.to_owned()));
        for joining in 0..members.len() {
            members[joining].set_join_target(&id(&host));
            for event in host.handle(id(&members[joining]), members[joining].join_envelope()) {
                if let RoomEvent::Send { peer, envelope } = event {
                    for member in members.iter_mut() {
                        if id(member) == peer {
                            member.handle(id(&host), envelope);
                            break;
                        }
                    }
                }
            }
        }
        for rooms in [&host, &members[0], &members[1]] {
            assert_eq!(rooms.members().len(), 3, "everyone holds the whole list");
        }
        let [one, two] = members;
        (host, one, two)
    }

    /// The room's key in a test's hand: what any member holds, and so what
    /// it may seal.
    fn key_holder(rooms: &Rooms) -> RoomCrypto {
        let st = rooms.state().expect("seated");
        let mut holder = RoomCrypto::from_delivered(st.crypto.room_id, *st.crypto.room_key());
        holder.epoch = st.crypto.epoch;
        holder
    }

    /// What handling said of itself: the contexts of its refusals.
    fn said(events: &[RoomEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                RoomEvent::ProtocolError { context } => Some(context.clone()),
                _ => None,
            })
            .collect()
    }

    /// Ids as sorted text — a list has no order of its own.
    fn listed<T: ToString>(peers: impl IntoIterator<Item = T>) -> Vec<String> {
        let mut ids: Vec<String> = peers.into_iter().map(|peer| peer.to_string()).collect();
        ids.sort();
        ids
    }

    /// Its member list, sorted.
    fn roster(rooms: &Rooms) -> Vec<String> {
        listed(rooms.members().into_iter().map(|member| member.peer))
    }

    /// `rooms` asks a gate that admits exactly the identities in `admitted`
    /// at the moment of asking — as the shell's reads its live directory.
    fn admit_only(rooms: &mut Rooms, admitted: &Arc<Mutex<Vec<PeerId>>>) {
        let admitted = admitted.clone();
        rooms.set_dm_gate(Some(Arc::new(move |peer: &str| {
            admitted
                .lock()
                .unwrap()
                .iter()
                .any(|allowed| allowed.to_string() == peer)
        })));
    }

    /// The list of members is the host's to tell — by the transport's peer,
    /// not by the seal. A list a member sends, sealed under the room key in
    /// the host's name or in its own, moves nothing and is answered nothing,
    /// and — never opened — claims no sequence number of the host's: the very
    /// frame, come from the host, is applied.
    #[test]
    fn a_member_list_is_taken_from_the_host_by_transport_peer_alone() {
        let (host, mut one, two) = room();
        let (host_id, one_id, two_id) = (id(&host), id(&one), id(&two));
        let holder = key_holder(&host);
        let stranger = PeerId::random();
        let list = serde_json::to_vec(&MembersPayload {
            members: [&host_id, &one_id, &stranger]
                .map(|peer| MemberInfo {
                    peer: peer.to_string(),
                    name: String::new(),
                })
                .to_vec(),
        })
        .unwrap();
        let seal = |name: &str| holder.seal(name, FORGED_SEQ, crypto::kinds::MEMBERS, &list);
        let as_host = seal(&host_id.to_string());
        let as_two = seal(&two_id.to_string());
        let before = roster(&one);

        // From a member — in the host's name, and in its own: nothing.
        for frame in [as_host.clone(), as_two] {
            let events = one.handle(two_id, Envelope::Members { frame });
            assert!(events.is_empty(), "answered nothing: {events:?}");
            assert_eq!(roster(&one), before, "its list is not moved");
        }
        // The very frame, come from the host: the list.
        let events = one.handle(host_id, Envelope::Members { frame: as_host });
        assert!(
            matches!(events.as_slice(), [RoomEvent::MembersChanged { .. }]),
            "{events:?}"
        );
        assert_eq!(roster(&one), listed([host_id, one_id, stranger]));
    }

    /// A rotation is the host's by transport peer too. The host's real
    /// frame, sent by a member, gets the answer it always got and turns no
    /// epoch — and, never opened, claims no sequence number of the host's:
    /// come from the host, the same frame turns it.
    #[test]
    fn a_rotation_is_taken_from_the_host_by_transport_peer_alone() {
        let (mut host, mut one, two) = room();
        let (host_id, two_id) = (id(&host), id(&two));
        let frame = host.rotate().expect("the host rotates");
        let epoch = one.state().unwrap().crypto.epoch;

        let events = one.handle(
            two_id,
            Envelope::Rotate {
                frame: frame.clone(),
            },
        );
        assert_eq!(said(&events), ["rotation from non-host rejected"]);
        assert_eq!(
            one.state().unwrap().crypto.epoch,
            epoch,
            "no rotation of a member's sending lands"
        );

        let events = one.handle(host_id, Envelope::Rotate { frame });
        assert!(
            matches!(
                events.as_slice(),
                [RoomEvent::Rotated { new_epoch, .. }] if *new_epoch == epoch + 1
            ),
            "{events:?}"
        );
        assert_eq!(
            one.state().unwrap().crypto.room_key(),
            host.state().unwrap().crypto.room_key(),
            "the host's key"
        );
    }

    /// A clear of the room is taken from an admitted sender only. Whom the
    /// gate does not admit — the host itself, its list not read yet — wipes
    /// nothing here, and is answered nothing; listed, its clear wipes.
    #[test]
    fn a_clear_is_taken_from_an_admitted_sender_only() {
        let (mut host, mut one, mut two) = room();
        let (host_id, two_id) = (id(&host), id(&two));
        let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
        admit_only(&mut one, &admitted);
        let clear = host.clear_envelope().expect("hosting");

        assert!(
            one.handle(
                host_id,
                Envelope::Clear {
                    frame: clear.clone()
                }
            )
            .is_empty(),
            "not admitted: nothing"
        );
        admitted.lock().unwrap().push(host_id);
        assert!(
            matches!(
                one.handle(host_id, Envelope::Clear { frame: clear })
                    .as_slice(),
                [RoomEvent::MessagesCleared { .. }]
            ),
            "listed: its clear wipes"
        );
        let clear = two.clear_envelope().expect("seated");
        assert!(
            one.handle(two_id, Envelope::Clear { frame: clear })
                .is_empty(),
            "a member the list does not have: nothing"
        );
    }

    /// A wipe of the room is its sealer's own, as a line is. The HOST
    /// sending a Clear sealed in ANOTHER member's name — the key is shared,
    /// so the host may seal any name too — is refused with a log line, wipes
    /// nothing, and, never opened, claims no sequence number of the name it
    /// borrowed. Sealed in a member's name with a huge number, it would have
    /// made every later line of that member's read as replayed here until
    /// the node restarted: the member's own next line is still shown. (No
    /// gate set: only this is at play.)
    #[test]
    fn a_clear_must_come_from_its_sender() {
        let (host, mut one, mut two) = room();
        let (host_id, one_id, two_id) = (id(&host), id(&one), id(&two));
        let room_hex = host.room_hex().to_owned();
        let wipe_as = |name: &PeerId| Envelope::Clear {
            frame: key_holder(&host).seal(&name.to_string(), FORGED_SEQ, crypto::kinds::CLEAR, b""),
        };
        fn seen(rooms: &Rooms, name: &PeerId) -> Option<u64> {
            rooms
                .state()
                .unwrap()
                .seen_seq
                .get(&name.to_string())
                .copied()
        }
        // In the other member's name, and in this node's own: the same
        // refusal. (A number may be here already, from the seating; the
        // forged wipe must leave it where it is.)
        for borrowed in [&one_id, &two_id] {
            let before = seen(&one, borrowed);
            let events = one.handle(host_id, wipe_as(borrowed));
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event, RoomEvent::MessagesCleared { .. })),
                "wipes nothing: {events:?}"
            );
            assert_eq!(said(&events), ["clear frame not from its sender"]);
            assert_eq!(
                seen(&one, borrowed),
                before,
                "claimed no number of {borrowed}'s"
            );
        }
        // The other member's very next line — numbered far below the forged
        // wipe.
        let own = two.seal_chat(&room_hex, b"two's own").expect("seated");
        assert!(
            matches!(
                one.handle(two_id, Envelope::Chat { frame: own }).as_slice(),
                [RoomEvent::Message { sender, body, .. }]
                    if sender == &two_id.to_string() && body == b"two's own"
            ),
            "a line numbered below the forged wipe: the forged one claimed no number"
        );
    }

    /// A wipe of the room is the host's alone, by TRANSPORT PEER — as a
    /// rotation is. The gate admits any listed talker, a browser included,
    /// and the room key is shared: seated, any of them could seal a Clear
    /// under its own name and wipe the history on every machine. A seated
    /// member's own Clear is refused with a log line and wipes nothing — at
    /// the host, at another member, and with the gate admitting the sender
    /// too — and claims no number of the sender's, whose next line is still
    /// shown. A node seated in no room wipes nothing either. (Nothing
    /// legitimately sends a Clear but the host.)
    #[test]
    fn a_clear_is_the_host_s_alone_whatever_the_gate_says() {
        let (mut host, mut one, mut two) = room();
        let (host_id, two_id) = (id(&host), id(&two));
        let room_hex = host.room_hex().to_owned();
        let is_wipe = |event: &RoomEvent| matches!(event, RoomEvent::MessagesCleared { .. });
        let wipe = two.clear_envelope().expect("seated");
        for (where_, listener) in [("the host", &mut host), ("the other member", &mut one)] {
            let events = listener.handle(
                two_id,
                Envelope::Clear {
                    frame: wipe.clone(),
                },
            );
            assert!(!events.iter().any(is_wipe), "at {where_}: {events:?}");
            assert_eq!(
                said(&events),
                ["clear from non-host rejected"],
                "at {where_}"
            );
        }
        // Admitted by the gate — as a listed browser is: the same refusal.
        admit_only(&mut one, &Arc::new(Mutex::new(vec![host_id, two_id])));
        let wipe = two.clear_envelope().expect("seated");
        let events = one.handle(two_id, Envelope::Clear { frame: wipe });
        assert!(!events.iter().any(is_wipe), "{events:?}");
        assert_eq!(said(&events), ["clear from non-host rejected"]);
        // The refusal claimed no number of the sender's: its next line is shown.
        let own = two.seal_chat(&room_hex, b"two's own").expect("seated");
        assert!(
            matches!(
                one.handle(two_id, Envelope::Chat { frame: own }).as_slice(),
                [RoomEvent::Message { sender, body, .. }]
                    if sender == &two_id.to_string() && body == b"two's own"
            ),
            "the member's next line, numbered past the refused wipe"
        );
        // Seated in no room: the host's own wipe wipes nothing here either.
        let mut loose = Rooms::new(gk(), PeerId::random().to_string(), "loose".into());
        let wipe = host.clear_envelope().expect("hosting");
        let events = loose.handle(host_id, Envelope::Clear { frame: wipe });
        assert!(!events.iter().any(is_wipe), "{events:?}");
        assert_eq!(said(&events), ["clear from non-host rejected"]);
    }

    /// A Clear from the host, under the host's own name, is handled as ever
    /// — with no gate set (with a gate that lists the host: the test above).
    /// Opened, it claims the host's number, so the same frame again is a
    /// replay, as any re-sent frame is.
    #[test]
    fn a_clear_from_its_own_sender_is_handled() {
        let (mut host, mut one, _two) = room();
        let host_id = id(&host);
        let room_hex = host.room_hex().to_owned();
        let wipe = host.clear_envelope().expect("hosting");
        let seq = wipe.seq;
        assert!(
            matches!(
                one.handle(host_id, Envelope::Clear { frame: wipe.clone() })
                    .as_slice(),
                [RoomEvent::MessagesCleared { room_id_hex }] if room_id_hex == &room_hex
            ),
            "the host's own wipe, from the host"
        );
        assert_eq!(
            one.state().unwrap().seen_seq.get(&host_id.to_string()),
            Some(&seq),
            "opened: it claimed the host's number"
        );
        // The same frame again: a replay, said so — and nothing wipes twice.
        let again = one.handle(host_id, Envelope::Clear { frame: wipe });
        assert_eq!(
            said(&again),
            [format!("clear: replayed sequence {seq} from {host_id}")]
        );
        assert!(
            !again
                .iter()
                .any(|event| matches!(event, RoomEvent::MessagesCleared { .. })),
            "{again:?}"
        );
    }

    /// A line of the ROOM from a sender the gate has not yet is HELD, as a
    /// direct message is — a browser's first line is not lost to the
    /// account's list being behind — within the same bound; a recheck
    /// answers it, as that sender's line, once the list has it.
    #[test]
    fn a_room_line_from_a_sender_not_admitted_yet_is_held_and_answered_by_a_recheck() {
        let (_host, mut one, mut two) = room();
        let two_id = id(&two);
        let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
        admit_only(&mut one, &admitted);
        let room_hex = one.room_hex().to_owned();
        let frame = two.seal_chat(&room_hex, b"the first line").expect("seated");
        assert!(
            one.handle(
                two_id,
                Envelope::Chat {
                    frame: frame.clone()
                }
            )
            .is_empty(),
            "nothing is shown — not yet"
        );
        assert_eq!(one.held_count(), 1);
        // Over the bound: dropped, as a direct message's would be.
        let too_large = Sealed {
            room_id_hex: room_hex.clone(),
            epoch: frame.epoch,
            sender: two_id.to_string(),
            seq: frame.seq + 1,
            nonce_b64: "AA".to_owned(),
            ct_b64: "A".repeat(DM_FRAME_MAX_B64 + 1),
        };
        assert!(
            one.handle(two_id, Envelope::Chat { frame: too_large })
                .is_empty()
        );
        assert_eq!(one.held_count(), 1, "nothing over the bound is kept");

        // A recheck before the list has the sender: nothing yet — nothing
        // lost.
        assert!(one.replay_held(Instant::now()).is_empty());
        assert_eq!(one.held_count(), 1);

        // Listed: answered, as that sender's line in the room.
        admitted.lock().unwrap().push(two_id);
        let replayed = one.replay_held(Instant::now());
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].0, two_id);
        assert!(
            matches!(
                replayed[0].1.as_slice(),
                [RoomEvent::Message { room_id_hex, sender, body, .. }]
                    if room_id_hex == &room_hex
                        && sender == &two_id.to_string()
                        && body == b"the first line"
            ),
            "{replayed:?}"
        );
        assert_eq!(one.held_count(), 0);
    }

    /// A line of the room is its sealer's own. A member sending a frame
    /// sealed in ANOTHER member's name — the key is shared, so anyone may
    /// seal any name — is refused with a log line, shown as nobody's, and,
    /// never opened, claims no sequence number of that name: the member's
    /// own next line is still shown. (No gate set: only this is at play.)
    #[test]
    fn a_room_line_must_come_from_its_sender() {
        let (mut host, mut one, mut two) = room();
        let (one_id, two_id) = (id(&one), id(&two));
        let room_hex = host.room_hex().to_owned();
        let forged = key_holder(&host).seal(
            &one_id.to_string(),
            FORGED_SEQ,
            crypto::kinds::CHAT,
            b"as one",
        );
        let events = host.handle(two_id, Envelope::Chat { frame: forged });
        assert!(
            events
                .iter()
                .all(|event| !matches!(event, RoomEvent::Message { .. })),
            "shown as nobody's line: {events:?}"
        );
        assert_eq!(said(&events), ["chat frame not from its sender"]);

        // `one`'s own next line, under its own name and from itself: shown.
        let own = one.seal_chat(&room_hex, b"one's own").expect("seated");
        assert!(
            matches!(
                host.handle(one_id, Envelope::Chat { frame: own }).as_slice(),
                [RoomEvent::Message { sender, body, .. }]
                    if sender == &one_id.to_string() && body == b"one's own"
            ),
            "a line numbered below the forged one: the forged one claimed no number"
        );
        // And `two`'s, from itself.
        let own = two.seal_chat(&room_hex, b"two's own").expect("seated");
        assert!(matches!(
            host.handle(two_id, Envelope::Chat { frame: own }).as_slice(),
            [RoomEvent::Message { sender, .. }] if sender == &two_id.to_string()
        ));
    }

    /// What `Command::Reconcile` puts out: exactly the members the gate
    /// does not admit — never this node itself, never its host though the
    /// gate refuse it too — and nobody without a gate, or without a seat.
    #[test]
    fn the_unadmitted_members_are_exactly_those_the_gate_refuses() {
        // Without a gate (the source's rule): nobody — at the host, at a
        // member. Unseated: there is nobody to ask of.
        let (mut host, one, mut two) = room();
        assert!(host.unadmitted_members().is_empty());
        assert!(one.unadmitted_members().is_empty());
        let loose = Rooms::new(gk(), PeerId::random().to_string(), "loose".into());
        assert!(loose.unadmitted_members().is_empty());

        let (host_id, one_id, two_id) = (id(&host), id(&one), id(&two));
        // A gate with nobody on it, at a member: the other member — not the
        // host, though it is refused too, and not itself.
        let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
        admit_only(&mut two, &admitted);
        assert_eq!(listed(two.unadmitted_members()), listed([one_id]));
        // The host listed, the other member not: the other member alone.
        admitted.lock().unwrap().push(host_id);
        assert_eq!(listed(two.unadmitted_members()), listed([one_id]));
        // Everyone listed: nobody.
        admitted.lock().unwrap().push(one_id);
        assert!(two.unadmitted_members().is_empty());
        // At the host, a gate with nobody on it: both members.
        let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
        admit_only(&mut host, &admitted);
        assert_eq!(listed(host.unadmitted_members()), listed([one_id, two_id]));
    }
}

/// Pin deviation #12 (DeepMulti, the browser client): a display name shows
/// nothing invisible.
#[cfg(test)]
mod name_tests {
    use super::*;

    /// A zero-width or a text-direction character makes two names look one;
    /// none enters a name. An accented letter is a letter.
    #[test]
    fn a_name_carries_no_invisible_character() {
        assert_eq!(sanitize_name("Ig\u{202E}or\u{200B}"), "Igor");
        for invisible in [
            '\u{00AD}', '\u{200B}', '\u{200C}', '\u{200D}', '\u{200E}', '\u{200F}', '\u{202A}',
            '\u{202B}', '\u{202C}', '\u{202D}', '\u{202E}', '\u{2060}', '\u{2061}', '\u{2062}',
            '\u{2063}', '\u{2064}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}', '\u{FEFF}',
        ] {
            assert_eq!(
                sanitize_name(&format!("a{invisible}b")),
                "ab",
                "U+{:04X}",
                invisible as u32
            );
        }
        assert_eq!(sanitize_name("Zoë"), "Zoë");
        assert_eq!(sanitize_name("Ángel"), "Ángel");
        // As before: trimmed, thirty-two at most, no control characters.
        assert_eq!(sanitize_name("  zoë\t  "), "zoë");
        assert_eq!(sanitize_name(&"é".repeat(40)).chars().count(), 32);
    }
}
