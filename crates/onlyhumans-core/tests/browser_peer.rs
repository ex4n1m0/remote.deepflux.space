//! Pin deviation #12 (DeepMulti, the browser client): a listed BROWSER in
//! the account's room, and what the core does for one.
//!
//! The first five tests are the room's own logic, with no node and no wire
//! (`Rooms` asked directly): the join of a browser that vouches itself with
//! its chat key (D7), a peer the shell evicts (D8), and a direct message
//! that arrives before the shell's list has its sender (D4). The last six
//! run real nodes over loopback, offline as the other suites are, to see
//! each of those through the wire and the commands.

use libp2p::PeerId;
use libp2p::identity::ed25519::Keypair;
use onlyhumans_core::crypto::{self, Key, RoomCrypto, Sealed};
use onlyhumans_core::identity::peer_id_of;
use onlyhumans_core::net::{Command, NodeConfig, NodeEvent, NodeHandle, spawn};
use onlyhumans_core::rooms::{
    DM_FRAME_MAX_B64, DM_HOLD, DmGate, DmHeld, Envelope, JOIN_REFUSED, JoinGate, JoinVoucher, Role,
    RoomEvent, Rooms, VoucherSigner, effective_gk, join_voucher_message,
};
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

/// The room key of the tests that ask `Rooms` directly.
fn gk() -> Key {
    [21u8; 32]
}

/// The room key of the nodes below (their word under their base key).
fn node_gk() -> Key {
    effective_gk(&[31u8; 32], Some("studio"))
}

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A chat key from a FIXED seed — the identity a browser goes by, and the
/// key it vouches its own Join with (a browser has one key for both; there
/// is no separate device).
fn chat_key(seed: u8) -> Keypair {
    libp2p::identity::Keypair::ed25519_from_bytes([seed; 32])
        .unwrap()
        .try_into_ed25519()
        .unwrap()
}

fn id_of(key: &Keypair) -> PeerId {
    peer_id_of(&key.public().to_bytes()).expect("a key")
}

/// The first `n` keys of the seeds whose id is LOWER than `than`'s — the
/// side that opens a conversation between the two. Whoever the seeds give,
/// the order is the test's to choose, not chance's.
fn keys_lower_than(than: &PeerId, n: usize) -> Vec<Keypair> {
    let keys: Vec<Keypair> = (1u8..=255)
        .map(chat_key)
        .filter(|key| id_of(key) < *than)
        .take(n)
        .collect();
    assert_eq!(keys.len(), n, "the seeds give that many lower keys");
    keys
}

/// The first key of the seeds whose id is HIGHER than `than`'s — the side
/// that asks for the conversation.
fn key_higher_than(than: &PeerId) -> Keypair {
    (1u8..=255)
        .map(chat_key)
        .find(|key| id_of(key) > *than)
        .expect("the seeds give a higher key")
}

/// The Join `key` sends vouched by that same key, claiming to be `guest`:
/// a browser's Join when `guest` is the id the key derives — and, when it
/// is not, a key speaking for someone else.
fn self_join_as(key: &Keypair, guest: &str, room: &str) -> (PeerId, Envelope) {
    let nonce = [3u8; 16];
    let nonce_b64 = crypto::base64_encode(&nonce);
    (
        guest.parse().expect("a peer id"),
        Envelope::Join {
            room_id_hex: room.to_owned(),
            guest_id: guest.to_owned(),
            guest_nonce_b64: nonce_b64.clone(),
            guest_proof_b64: crypto::base64_encode(&crypto::admission_proof(&gk(), guest, &nonce)),
            name: "alice (browser)".to_owned(),
            voucher: Some(JoinVoucher {
                device_pub_key_b64: crypto::base64_encode(&key.public().to_bytes()),
                sig_b64: crypto::base64_encode(
                    &key.sign(&join_voucher_message(room, guest, &nonce_b64)),
                ),
            }),
        },
    )
}

fn self_join(key: &Keypair, room: &str) -> (PeerId, Envelope) {
    self_join_as(key, &id_of(key).to_string(), room)
}

/// A voucher signer for `key` — the browser's own.
fn self_vouching(key: Keypair) -> VoucherSigner {
    let public = key.public();
    Arc::new(move |room, guest, nonce| {
        Some(JoinVoucher {
            device_pub_key_b64: crypto::base64_encode(&public.to_bytes()),
            sig_b64: crypto::base64_encode(&key.sign(&join_voucher_message(
                room,
                guest,
                &crypto::base64_encode(nonce),
            ))),
        })
    })
}

/// The shell's list of ONE room's browsers — the ones the account server
/// verified a proof of. (A list is this room's or it vouches nobody.)
#[derive(Default)]
struct Browsers {
    room: String,
    guests: Vec<String>,
}

/// The shell's join gate as decision D7 has it, in miniature: a Join is
/// vouched only by a key that DERIVES the guest the Join claims, where that
/// guest is a listed browser of this room. The core's part is to hand the
/// gate both (pin deviation #12); the comparing is the shell's.
fn d7_gate(browsers: Arc<Mutex<Browsers>>, room: &str) -> JoinGate {
    let room = room.to_owned();
    Arc::new(move |key: &[u8; 32], guest: &str| {
        let listed = browsers.lock().unwrap();
        listed.room == room
            && listed.guests.iter().any(|g| g == guest)
            && peer_id_of(key).is_some_and(|peer| peer.to_string() == guest)
    })
}

/// A DM gate that admits exactly the identities in `admitted` at the moment
/// of asking — as the shell's reads its live directory.
fn dm_gate_of(admitted: Arc<Mutex<Vec<PeerId>>>) -> DmGate {
    Arc::new(move |peer: &str| {
        admitted
            .lock()
            .unwrap()
            .iter()
            .any(|allowed| allowed.to_string() == peer)
    })
}

fn admitting(peers: &[PeerId]) -> DmGate {
    dm_gate_of(Arc::new(Mutex::new(peers.to_vec())))
}

/// The first error a host's answer carries, if any.
fn reply(events: Vec<RoomEvent>) -> Option<String> {
    events.into_iter().find_map(|event| match event {
        RoomEvent::Send {
            envelope: Envelope::Error { message },
            ..
        } => Some(message),
        _ => None,
    })
}

/// Whom a host's answer delivers the key to, if anyone.
fn delivered(events: &[RoomEvent]) -> Option<PeerId> {
    events.iter().find_map(|event| match event {
        RoomEvent::Send {
            peer,
            envelope: Envelope::KeyDelivery { .. },
        } => Some(*peer),
        _ => None,
    })
}

/// The chat line an answer carries, if a frame got through.
fn line(events: &[RoomEvent]) -> Option<String> {
    events.iter().find_map(|event| match event {
        RoomEvent::Message { body, .. } => Some(String::from_utf8_lossy(body).into_owned()),
        _ => None,
    })
}

fn id(rooms: &Rooms) -> PeerId {
    rooms.my_id().parse().expect("a peer id")
}

/// D7: a Join vouched by a key that derives a listed browser of this room
/// is seated. It gets today's one refusal when unlisted, listed for another
/// room, claiming a guest the key does not derive, or carrying no voucher —
/// so nothing that is neither a directory machine nor a directory browser
/// gets an answer it did not get before.
#[test]
fn a_self_vouched_join_is_seated_only_when_listed_and_guest_bound() {
    let browsers: Arc<Mutex<Browsers>> = Default::default();
    let mut host = Rooms::new(gk(), PeerId::random().to_string(), "host".into());
    host.set_join_hooks(Some(d7_gate(browsers.clone(), host.room_hex())), None);
    host.become_host(None, 1);
    let here = host.room_hex().to_owned();
    let (guest, join) = self_join(&chat_key(1), &here);
    let refused = |events: Vec<RoomEvent>| assert_eq!(reply(events).as_deref(), Some(JOIN_REFUSED));

    // Not listed: the one refusal — for this room, for another, with no
    // voucher at all.
    refused(host.handle(guest, join.clone()));
    let (_, elsewhere) = self_join(&chat_key(1), &"00".repeat(16));
    refused(host.handle(guest, elsewhere));
    let Envelope::Join {
        room_id_hex,
        guest_id,
        guest_nonce_b64,
        guest_proof_b64,
        name,
        ..
    } = join.clone()
    else {
        panic!("a Join")
    };
    refused(host.handle(
        guest,
        Envelope::Join {
            room_id_hex,
            guest_id,
            guest_nonce_b64,
            guest_proof_b64,
            name,
            voucher: None,
        },
    ));
    assert!(
        host.members().iter().all(|m| m.peer != guest.to_string()),
        "nobody was seated"
    );

    // Listed — but as a browser of ANOTHER room's list.
    {
        let mut listed = browsers.lock().unwrap();
        listed.room = "00".repeat(16);
        listed.guests.push(guest.to_string());
    }
    refused(host.handle(guest, join.clone()));

    // This room's list, under a guest id the key does NOT derive: a key
    // listed for one guest speaks for no other.
    let other = id_of(&chat_key(2));
    {
        let mut listed = browsers.lock().unwrap();
        listed.room = here.clone();
        listed.guests.push(other.to_string());
    }
    let (_, as_other) = self_join_as(&chat_key(1), &other.to_string(), &here);
    refused(host.handle(other, as_other));

    // This room's list, the guest the key derives: seated.
    let events = host.handle(guest, join);
    assert_eq!(
        delivered(&events),
        Some(guest),
        "the key is delivered to the browser"
    );
    assert!(host.members().iter().any(|m| m.peer == guest.to_string()));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, RoomEvent::MembersChanged { .. })),
        "the room is told"
    );
}

/// D8: a peer the shell evicts is no member any more. Its later chat frames
/// in the main room are dropped — its own, and one sent in its name — its
/// direct conversation with this node is forgotten, the host tells the
/// others, nothing is addressed to it, and never a Leave. Seating it again
/// ends that.
#[test]
fn an_evicted_peer_s_room_frames_are_dropped_and_it_leaves_the_room() {
    // The source's rule — whoever proves the room key — so that only the
    // eviction is at play.
    let mut host = Rooms::new(gk(), PeerId::random().to_string(), "host".into());
    host.become_host(None, 1);
    let host_id = id(&host);
    let room = host.room_hex().to_owned();
    // Two members, seated by the host's real deliveries.
    let mut members: Vec<Rooms> = ["one", "two"]
        .iter()
        .map(|name| Rooms::new(gk(), PeerId::random().to_string(), (*name).to_owned()))
        .collect();
    for member in &mut members {
        let events = host.handle(id(member), member.join_envelope());
        let delivery = events
            .into_iter()
            .find_map(|event| match event {
                RoomEvent::Send {
                    envelope: envelope @ Envelope::KeyDelivery { .. },
                    ..
                } => Some(envelope),
                _ => None,
            })
            .expect("seated");
        member.set_join_target(&host_id);
        member.handle(host_id, delivery);
    }
    let (first, second) = members.split_at_mut(1);
    let (one, two) = (&mut first[0], &mut second[0]);
    let (one_id, two_id) = (id(one), id(two));
    assert_eq!(host.members().len(), 3);

    // A direct conversation with the host, to be forgotten.
    let (dm_hex, invite) = host.open_dm(one_id);
    assert!(matches!(
        one.handle(host_id, invite).as_slice(),
        [RoomEvent::RoomReady { .. }]
    ));

    // The member's line in the room is shown …
    let before = one.seal_chat(&room, b"before").unwrap();
    assert_eq!(
        line(&host.handle(
            one_id,
            Envelope::Chat {
                frame: before.clone()
            }
        ))
        .as_deref(),
        Some("before")
    );

    // … until the shell evicts it.
    let events = host.evict(one_id);
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, RoomEvent::Send { peer, .. } if *peer == one_id)),
        "nothing is addressed to the evicted peer: {events:?}"
    );
    assert!(
        events.iter().all(|event| !matches!(
            event,
            RoomEvent::Send {
                envelope: Envelope::Leave { .. },
                ..
            }
        )),
        "never a Leave: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            RoomEvent::Send {
                peer,
                envelope: Envelope::Members { .. }
            } if *peer == two_id
        )),
        "the host tells the other member: {events:?}"
    );
    assert!(
        events.iter().any(|event| matches!(
            event,
            RoomEvent::MembersChanged { members, .. }
                if members.len() == 2 && members.iter().all(|m| m.peer != one_id.to_string())
        )),
        "and its own list: {events:?}"
    );
    assert!(
        host.dm(&dm_hex).is_none(),
        "the direct conversation is forgotten"
    );

    // Its later frames are dropped: its own next one …
    let after = one.seal_chat(&room, b"after").unwrap();
    assert!(
        host.handle(one_id, Envelope::Chat { frame: after })
            .is_empty()
    );
    // … and one sent in its name by another member (the room key is shared:
    // whoever holds it may seal any name).
    let shared = {
        let st = host.state().expect("hosting");
        let mut shared = RoomCrypto::from_delivered(st.crypto.room_id, *st.crypto.room_key());
        shared.epoch = st.crypto.epoch;
        shared
    };
    let named = shared.seal(
        &one_id.to_string(),
        // Just past the evicted peer's own last frame: where its next would be.
        before.seq + 1,
        crypto::kinds::CHAT,
        b"in its name",
    );
    assert!(
        host.handle(two_id, Envelope::Chat { frame: named })
            .is_empty()
    );
    // The same sealer under its own name is shown, as ever.
    let own = shared.seal(
        &two_id.to_string(),
        9_000_000_000_000,
        crypto::kinds::CHAT,
        b"two",
    );
    assert_eq!(
        line(&host.handle(two_id, Envelope::Chat { frame: own })).as_deref(),
        Some("two")
    );

    // A GUEST evicting drops the peer from its own list and tells nobody:
    // the list is the host's to tell.
    let events = two.evict(one_id);
    assert_eq!(events.len(), 1, "{events:?}");
    assert!(matches!(
        events.as_slice(),
        [RoomEvent::MembersChanged { members, .. }]
            if members.len() == 2 && members.iter().all(|m| m.peer != one_id.to_string())
    ));

    // Seated again — its frames are shown again.
    let events = host.handle(one_id, one.join_envelope());
    assert_eq!(delivered(&events), Some(one_id));
    let back = one.seal_chat(&room, b"back").unwrap();
    assert_eq!(
        line(&host.handle(one_id, Envelope::Chat { frame: back })).as_deref(),
        Some("back")
    );
}

/// D8, as the owner completed it: while a peer stays evicted, EVERY
/// main-room envelope of it is ignored — not only chat: a member list it
/// seals, a rotation, a clear, a leaving, a key delivery — at the host and
/// at a guest, under its hand or sealed in its name. What ends that is
/// admission: while it is unlisted its Join is the gate's to refuse, and
/// once the gate lets it through it is seated again everywhere, and its
/// lines land.
#[test]
fn while_a_peer_stays_evicted_nothing_of_its_main_room_is_heard_and_admission_ends_it() {
    let browsers: Arc<Mutex<Browsers>> = Default::default();
    let mut host = Rooms::new(gk(), PeerId::random().to_string(), "host".into());
    host.set_join_hooks(Some(d7_gate(browsers.clone(), host.room_hex())), None);
    host.become_host(None, 1);
    let (host_id, room) = (id(&host), host.room_hex().to_owned());
    // Two members, each vouching its own Join with its chat key, both listed.
    let mut members: Vec<(Keypair, Rooms)> = [(7u8, "one"), (8, "two")]
        .into_iter()
        .map(|(seed, name)| {
            let key = chat_key(seed);
            let mut rooms = Rooms::new(gk(), id_of(&key).to_string(), name.into());
            rooms.set_join_hooks(None, Some(self_vouching(chat_key(seed))));
            (key, rooms)
        })
        .collect();
    {
        let mut listed = browsers.lock().unwrap();
        listed.room = room.clone();
        for (key, _) in &members {
            listed.guests.push(id_of(key).to_string());
        }
    }
    for (key, rooms) in members.iter_mut() {
        rooms.set_join_target(&host_id);
        let events = host.handle(id_of(key), rooms.join_envelope());
        let delivery = events
            .into_iter()
            .find_map(|event| match event {
                RoomEvent::Send {
                    envelope: envelope @ Envelope::KeyDelivery { .. },
                    ..
                } => Some(envelope.clone()),
                _ => None,
            })
            .expect("listed and vouched: seated");
        rooms.handle(host_id, delivery);
    }
    assert_eq!(host.members().len(), 3);
    let split = members.split_at_mut(1);
    let (one, two) = (&mut split.0[0].1, &mut split.1[0].1);
    let (one_id, two_id) = (id_of(&split.0[0].0), id_of(&split.1[0].0));
    let (host_text, one_text, two_text) =
        (host_id.to_string(), one_id.to_string(), two_id.to_string());
    let roster = |rooms: &Rooms| {
        let mut peers: Vec<String> = rooms
            .members()
            .into_iter()
            .map(|member| member.peer)
            .collect();
        peers.sort();
        peers
    };
    let sorted = |mut peers: Vec<String>| {
        peers.sort();
        peers
    };

    // The shell's list loses it, and the computers are told — the list
    // first, as the shell does it.
    browsers
        .lock()
        .unwrap()
        .guests
        .retain(|guest| guest != &one_text);
    let _ = host.evict(one_id);
    let _ = two.evict(one_id);
    let without_one = sorted(vec![host_text.clone(), two_text.clone()]);
    assert_eq!(roster(&host), without_one);
    assert_eq!(roster(two), without_one);

    // What it can still seal: it holds the room key. Each frame is a REAL
    // frame of this room under that key — so that nothing below passes for
    // want of a well-formed frame.
    let holder = {
        let st = one.state().expect("seated");
        let mut holder = RoomCrypto::from_delivered(st.crypto.room_id, *st.crypto.room_key());
        holder.epoch = st.crypto.epoch;
        holder
    };
    let list = serde_json::json!({
        "members": [
            { "peer": host_text, "name": "host" },
            { "peer": one_text, "name": "one" },
        ]
    });
    let rotation = serde_json::json!({
        "room_id_hex": room,
        "next_epoch": 2,
        "next_key_b64": crypto::base64_encode(&[9u8; 32]),
    });
    let mut seq = 5_000_000_000_000u64;
    let mut seal = |kind: &[u8; 8], body: &[u8]| {
        seq += 1;
        holder.seal(&one_text, seq, kind, body)
    };
    let sealed: Vec<Envelope> = vec![
        Envelope::Members {
            frame: seal(crypto::kinds::MEMBERS, &serde_json::to_vec(&list).unwrap()),
        },
        Envelope::Rotate {
            frame: seal(
                crypto::kinds::ROTATE,
                &serde_json::to_vec(&rotation).unwrap(),
            ),
        },
        Envelope::Clear {
            frame: seal(crypto::kinds::CLEAR, b"wipe it all"),
        },
        Envelope::Chat {
            frame: one.seal_chat(&room, b"after").unwrap(),
        },
    ];
    let frames = sealed.iter().map(|env| match env {
        Envelope::Members { frame } => (frame, crypto::kinds::MEMBERS),
        Envelope::Rotate { frame } => (frame, crypto::kinds::ROTATE),
        Envelope::Clear { frame } => (frame, crypto::kinds::CLEAR),
        Envelope::Chat { frame } => (frame, crypto::kinds::CHAT),
        _ => unreachable!("a sealed frame"),
    });
    for (frame, kind) in frames {
        let opened = holder.open(frame, kind);
        assert!(opened.is_ok(), "a real frame of this room: {opened:?}");
    }
    let room_id: [u8; 16] = hex::decode(&room).unwrap().try_into().unwrap();
    let plain: Vec<Envelope> = vec![
        Envelope::Leave {
            room_id_hex: room.clone(),
        },
        Envelope::KeyDelivery {
            room_id_hex: room.clone(),
            epoch: 2,
            key_ct_b64: crypto::base64_encode(&crypto::seal_room_key(
                &gk(),
                &room_id,
                2,
                &two_text,
                &[7u8; 32],
            )),
            members: vec![],
        },
    ];

    // Heard by nobody: at the host and at the guest, sent by the evicted
    // peer — and the sealed ones also when another member sends them in
    // its name. Nothing is answered, no list moves, no epoch turns.
    fn hears_nothing_of(
        listener: &mut Rooms,
        who: &str,
        one_id: &PeerId,
        two_id: &PeerId,
        sealed: &[Envelope],
        plain: &[Envelope],
        without_one: &[String],
    ) {
        let epoch_before = listener.state().map(|st| st.crypto.epoch);
        for env in sealed.iter().chain(plain.iter()) {
            let events = listener.handle(*one_id, env.clone());
            assert!(
                events.is_empty(),
                "{who} answers nothing to an evicted peer's {env:?}: {events:?}"
            );
        }
        for env in sealed {
            let events = listener.handle(*two_id, env.clone());
            assert!(
                events.is_empty(),
                "{who} answers nothing to a frame sealed in an evicted peer's name, {env:?}: {events:?}"
            );
        }
        let mut peers: Vec<String> = listener
            .members()
            .into_iter()
            .map(|member| member.peer)
            .collect();
        peers.sort();
        assert_eq!(peers, without_one, "{who}: its list is not moved");
        assert_eq!(
            listener.state().map(|st| st.crypto.epoch),
            epoch_before,
            "{who}: no rotation of its making lands"
        );
    }
    hears_nothing_of(
        &mut host,
        "the host",
        &one_id,
        &two_id,
        &sealed,
        &plain,
        &without_one,
    );
    hears_nothing_of(
        two,
        "the guest",
        &one_id,
        &two_id,
        &sealed,
        &plain,
        &without_one,
    );

    // While it is unlisted, its Join is the gate's to refuse — and it is.
    let events = host.handle(one_id, one.join_envelope());
    assert_eq!(reply(events).as_deref(), Some(JOIN_REFUSED));
    assert_eq!(roster(&host), without_one);

    // Listed again: its Join seats it again — at the host, and at the guest
    // by the host's telling — and that ends the eviction: its line lands.
    browsers.lock().unwrap().guests.push(one_text.clone());
    let everyone = sorted(vec![host_text, two_text, one_text]);
    let events = host.handle(one_id, one.join_envelope());
    assert_eq!(delivered(&events), Some(one_id));
    assert_eq!(roster(&host), everyone);
    for event in &events {
        if let RoomEvent::Send { peer, envelope } = event {
            if *peer == two_id {
                two.handle(host_id, envelope.clone());
            } else if *peer == one_id {
                one.handle(host_id, envelope.clone());
            }
        }
    }
    assert_eq!(roster(two), everyone);
    for (who, listener) in [("the host", &mut host), ("the guest", two)] {
        let back = one.seal_chat(&room, b"back").unwrap();
        assert_eq!(
            line(&listener.handle(one_id, Envelope::Chat { frame: back })).as_deref(),
            Some("back"),
            "{who} shows an admitted peer's line again"
        );
    }
}

/// D4: a direct-message envelope from a sender the DM gate does not admit
/// is not dropped while it is well formed. It is held, the shell is told,
/// and one recheck answers everything in order once the sender is listed —
/// the invite, the first line, and the higher peer's ask for the
/// conversation. Past ninety seconds it is dropped, listed or not; what is
/// not well formed is dropped as it always was.
#[test]
fn a_held_direct_message_is_answered_once_its_sender_is_admitted() {
    let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
    let told: Arc<Mutex<Vec<String>>> = Default::default();
    let me_id = id_of(&chat_key(200));
    let mut me = Rooms::new(gk(), me_id.to_string(), "me".into());
    me.set_dm_gate(Some(dm_gate_of(admitted.clone())));
    let hook_for = told.clone();
    me.set_dm_held_hook(Some(Arc::new(move |peer: &str| {
        hook_for.lock().unwrap().push(peer.to_owned())
    }) as DmHeld));

    // A browser that is the LOWER peer id: it opens the conversation and
    // types the first line — before this node's list has it.
    let browser_key = keys_lower_than(&me_id, 1).remove(0);
    let browser = id_of(&browser_key);
    let mut theirs = Rooms::new(gk(), browser.to_string(), "alice (browser)".into());
    let (hex, invite) = theirs.open_dm(me_id);
    assert!(
        me.handle(browser, invite).is_empty(),
        "nothing is answered — not yet"
    );
    let frame = theirs.seal_chat(&hex, b"the first private line").unwrap();
    assert!(me.handle(browser, Envelope::Chat { frame }).is_empty());
    assert_eq!(me.held_count(), 2);
    assert_eq!(
        *told.lock().unwrap(),
        [browser.to_string(), browser.to_string()],
        "the shell is told of each"
    );
    // A recheck before the shell lists the sender: nothing yet — and
    // nothing lost.
    assert!(me.replay_held(Instant::now()).is_empty());
    assert_eq!(me.held_count(), 2);
    // Listed: one recheck answers it all, in the order it came.
    admitted.lock().unwrap().push(browser);
    let replayed = me.replay_held(Instant::now());
    assert_eq!(replayed.len(), 2);
    assert!(replayed.iter().all(|(from, _)| *from == browser));
    assert!(matches!(
        replayed[0].1.as_slice(),
        [RoomEvent::RoomReady { host, role: Role::Guest, .. }] if *host == browser
    ));
    assert!(matches!(
        replayed[1].1.as_slice(),
        [RoomEvent::Message { room_id_hex, sender, body, .. }]
            if room_id_hex == &hex && sender == &browser.to_string() && body == b"the first private line"
    ));
    assert_eq!(me.held_count(), 0);
    // And the conversation carries on without a hold.
    let frame = theirs.seal_chat(&hex, b"and the next").unwrap();
    assert!(matches!(
        me.handle(browser, Envelope::Chat { frame }).as_slice(),
        [RoomEvent::Message { body, .. }] if body == b"and the next"
    ));
    assert_eq!(told.lock().unwrap().len(), 2);

    // Ninety seconds on, a held envelope is dropped — listed or not.
    let late_key = keys_lower_than(&me_id, 2).swap_remove(1);
    let late = id_of(&late_key);
    let mut late_side = Rooms::new(gk(), late.to_string(), String::new());
    let (late_hex, invite) = late_side.open_dm(me_id);
    assert!(me.handle(late, invite).is_empty());
    assert_eq!(me.held_count(), 1);
    admitted.lock().unwrap().push(late);
    assert!(
        me.replay_held(Instant::now() + DM_HOLD).is_empty(),
        "past its time, though its sender is listed now"
    );
    assert_eq!(me.held_count(), 0);
    assert!(me.dm(&late_hex).is_none());
    assert_eq!(told.lock().unwrap().len(), 3);

    // The HIGHER peer id asks for the conversation before it is listed:
    // the ask is held, and a recheck answers it with the invite (this node,
    // the lower, mints).
    let higher = id_of(&key_higher_than(&me_id));
    let ask = Envelope::Error {
        message: format!("unknown-room:{}", me.dm_hex(&higher.to_string())),
    };
    assert!(me.handle(higher, ask.clone()).is_empty());
    assert_eq!(me.held_count(), 1);
    admitted.lock().unwrap().push(higher);
    let replayed = me.replay_held(Instant::now());
    assert_eq!(replayed.len(), 1);
    assert_eq!(replayed[0].0, higher);
    assert!(
        replayed[0].1.iter().any(|event| matches!(
            event,
            RoomEvent::Send { peer, envelope: Envelope::DmInvite { .. } } if *peer == higher
        )),
        "answered with the invite: {:?}",
        replayed[0].1
    );
    assert!(
        me.dm(&me.dm_hex(&higher.to_string())).is_some(),
        "this node minted the conversation"
    );
    assert_eq!(told.lock().unwrap().len(), 4);

    // What is not well formed is dropped as it always was: nothing is held
    // and nobody is told — from a stranger, never listed in this test.
    let stranger_key = keys_lower_than(&me_id, 3).swap_remove(2);
    let stranger = id_of(&stranger_key);
    let mut stranger_side = Rooms::new(gk(), stranger.to_string(), String::new());
    let other_room: crypto::RoomId = [7u8; 16];
    let not_ours = Envelope::DmInvite {
        room_id_hex: hex::encode(other_room),
        key_ct_b64: crypto::base64_encode(&crypto::seal_room_key(
            &gk(),
            &other_room,
            1,
            &me_id.to_string(),
            &[3u8; 32],
        )),
    };
    let (pair_hex, sealed) = stranger_side.open_dm(me_id);
    let Envelope::DmInvite { room_id_hex, .. } = &sealed else {
        panic!("an invite")
    };
    let bad_seal = Envelope::DmInvite {
        room_id_hex: room_id_hex.clone(),
        key_ct_b64: crypto::base64_encode(&[0u8; 48]),
    };
    let elsewhere = RoomCrypto::from_delivered([8u8; 16], [4u8; 32]).seal(
        &stranger.to_string(),
        1,
        crypto::kinds::CHAT,
        b"?",
    );
    let too_large = Sealed {
        room_id_hex: pair_hex,
        epoch: 1,
        sender: stranger.to_string(),
        seq: 1,
        nonce_b64: "AA".to_owned(),
        ct_b64: "A".repeat(DM_FRAME_MAX_B64 + 1),
    };
    let off_target = Envelope::Error {
        message: format!("unknown-room:{}", "00".repeat(16)),
    };
    for envelope in [
        not_ours,
        bad_seal,
        Envelope::Chat { frame: elsewhere },
        Envelope::Chat { frame: too_large },
        off_target,
    ] {
        assert!(me.handle(stranger, envelope).is_empty());
    }
    assert_eq!(me.held_count(), 0, "nothing kept");
    assert_eq!(told.lock().unwrap().len(), 4, "nobody told");
    // … so that, listed afterwards, there is nothing to answer.
    admitted.lock().unwrap().push(stranger);
    assert!(me.replay_held(Instant::now()).is_empty());
}

/// D4's bounds, as a caller sees them: sixteen envelopes for one sender and
/// thirty-two senders, the oldest giving way.
#[test]
fn what_is_held_stays_within_its_bounds() {
    let me_id = id_of(&chat_key(200));
    let mut me = Rooms::new(gk(), me_id.to_string(), "me".into());

    // The conversation is open before the hold, so that the lines held can
    // be answered: the sender is admitted for the invite, and not after.
    let sender_key = keys_lower_than(&me_id, 1).remove(0);
    let sender = id_of(&sender_key);
    let mut theirs = Rooms::new(gk(), sender.to_string(), String::new());
    me.set_dm_gate(Some(admitting(&[sender])));
    let (hex, invite) = theirs.open_dm(me_id);
    assert!(matches!(
        me.handle(sender, invite).as_slice(),
        [RoomEvent::RoomReady { .. }]
    ));
    // Seventeen lines while the sender is not admitted: sixteen are kept —
    // the first gave way — and answered in order once it is again.
    me.set_dm_gate(Some(admitting(&[])));
    for n in 1..=17 {
        let frame = theirs.seal_chat(&hex, n.to_string().as_bytes()).unwrap();
        assert!(me.handle(sender, Envelope::Chat { frame }).is_empty());
    }
    assert_eq!(me.held_count(), 16);
    me.set_dm_gate(Some(admitting(&[sender])));
    let lines: Vec<String> = me
        .replay_held(Instant::now())
        .iter()
        .filter_map(|(_, events)| line(events))
        .collect();
    let kept: Vec<String> = (2..=17).map(|n| n.to_string()).collect();
    assert_eq!(lines, kept, "the first line gave way, the rest in order");

    // Thirty-three senders, one invite each: thirty-two are kept — the
    // oldest envelope of all, the first sender's, gave way.
    let mut me = Rooms::new(gk(), me_id.to_string(), "me".into());
    me.set_dm_gate(Some(admitting(&[])));
    let senders: Vec<PeerId> = (1..=33).map(|seed| id_of(&chat_key(seed))).collect();
    for peer in &senders {
        let mut side = Rooms::new(gk(), peer.to_string(), String::new());
        let (_, invite) = side.open_dm(me_id);
        assert!(me.handle(*peer, invite).is_empty());
    }
    assert_eq!(me.held_count(), 32);
    me.set_dm_gate(Some(admitting(&[senders[0]])));
    assert!(
        me.replay_held(Instant::now()).is_empty(),
        "the first sender's invite was the oldest envelope held"
    );
    assert_eq!(
        me.held_count(),
        32,
        "the other thirty-two senders' are kept"
    );
    me.set_dm_gate(Some(admitting(&senders[1..])));
    let replayed = me.replay_held(Instant::now());
    assert_eq!(replayed.len(), 32);
    assert!(replayed.iter().all(|(from, events)| {
        matches!(events.as_slice(), [RoomEvent::RoomReady { .. }]) && *from != senders[0]
    }));
    assert_eq!(me.held_count(), 0);
}

// ---------------------------------------------------------------------------
// Through the wire: real nodes, offline, over loopback
// ---------------------------------------------------------------------------

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oh-browser-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// Write the identity of `seed` where the node about to start in `dir`
/// loads it from, and give the key. A node standing in for a browser has
/// to go by a chat key the test knows: it vouches its own Join with it.
fn identity_key(dir: &std::path::Path, seed: u8) -> Keypair {
    std::fs::create_dir_all(dir).unwrap();
    let keypair = libp2p::identity::Keypair::ed25519_from_bytes([seed; 32]).unwrap();
    std::fs::write(
        dir.join("identity.key"),
        keypair.to_protobuf_encoding().unwrap(),
    )
    .unwrap();
    keypair.try_into_ed25519().unwrap()
}

/// An offline node of the "studio" word room, in a data directory of its
/// own. It founds the room when no host is given, and joins `room_host`
/// when one is.
fn offline(name: &str, room_host: Option<String>) -> NodeConfig {
    offline_in(name, temp_dir(name), room_host)
}

/// The same node with its data directory given — one started AGAIN where
/// another stopped.
fn offline_in(name: &str, dir: PathBuf, room_host: Option<String>) -> NodeConfig {
    NodeConfig {
        data_dir: dir,
        offline: true,
        assume_host: room_host.is_none(),
        room_host,
        username: Some(name.to_owned()),
        passcode: Some("studio".into()),
        gk: Some([31u8; 32]),
        ..Default::default()
    }
}

/// Stop a node, and wait until it is gone: its task ended — its events are
/// over — so its ports and its store are released, and it can be started
/// again on the same data.
async fn stop(node: &NodeHandle, rx: &mut mpsc::UnboundedReceiver<NodeEvent>) {
    node.cmd_tx.send(Command::Shutdown).await.unwrap();
    while (rx.recv().await).is_some() {}
}

/// The first member list a node that just started tells, sorted.
async fn first_members(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    within: Duration,
) -> Vec<String> {
    match next_event(rx, within, |event| {
        matches!(event, NodeEvent::MembersChanged { .. })
    })
    .await
    {
        NodeEvent::MembersChanged { members, .. } => {
            let mut peers: Vec<String> = members.into_iter().map(|m| m.peer).collect();
            peers.sort();
            peers
        }
        event => panic!("the member list, got {event:?}"),
    }
}

/// The contacts saved in `dir`, sorted: whom a node started there is a
/// member with again. The node there must have stopped.
fn contacts_in(dir: &std::path::Path) -> Vec<String> {
    let store = onlyhumans_core::store::Store::open(dir).unwrap();
    let mut peers: Vec<String> = store
        .contacts()
        .unwrap()
        .into_iter()
        .map(|contact| contact.peer_id)
        .collect();
    peers.sort();
    peers
}

/// The next event `is` accepts (the others are stepped over).
async fn next_event(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    within: Duration,
    is: impl Fn(&NodeEvent) -> bool,
) -> NodeEvent {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for an event");
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(event)) => {
                if is(&event) {
                    return event;
                }
            }
            Ok(None) => panic!("the node is gone"),
            Err(_) => panic!("timed out waiting for an event"),
        }
    }
}

/// Whether NO event `is` accepts comes within `within`.
async fn none_comes(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    within: Duration,
    is: impl Fn(&NodeEvent) -> bool,
) -> bool {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return true;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(event)) if is(&event) => return false,
            Ok(Some(_)) => {}
            Ok(None) | Err(_) => return true,
        }
    }
}

/// The node's QUIC listening address, as the other offline suites dial it.
async fn listening_quic(rx: &mut mpsc::UnboundedReceiver<NodeEvent>) -> String {
    loop {
        if let NodeEvent::Listening { addr } = next_event(
            rx,
            secs(30),
            |event| matches!(event, NodeEvent::Listening { addr } if addr.contains("quic")),
        )
        .await
        {
            return addr;
        }
    }
}

/// The main room a node says it is in.
async fn main_room(rx: &mut mpsc::UnboundedReceiver<NodeEvent>) -> String {
    loop {
        if let NodeEvent::RoomReady { room, .. } = next_event(rx, secs(30), |event| {
            matches!(event, NodeEvent::RoomReady { .. })
        })
        .await
        {
            return room;
        }
    }
}

/// The next line a node shows: who sent it, and what it says.
async fn next_line(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    within: Duration,
) -> (String, String) {
    match next_event(rx, within, |event| {
        matches!(event, NodeEvent::Message { .. })
    })
    .await
    {
        NodeEvent::Message { sender, body, .. } => (sender, body),
        event => panic!("a line, got {event:?}"),
    }
}

fn is_seated(event: &NodeEvent) -> bool {
    matches!(
        event,
        NodeEvent::RoomReady {
            we_are_host: false,
            ..
        }
    )
}

fn is_message(event: &NodeEvent) -> bool {
    matches!(event, NodeEvent::Message { .. })
}

/// Wait until a node's member list is exactly `expect`.
async fn wait_members(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    expect: &[String],
    within: Duration,
) {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the members never settled at {expect:?}");
        match next_event(rx, left, |event| {
            matches!(event, NodeEvent::MembersChanged { .. })
        })
        .await
        {
            NodeEvent::MembersChanged { members, .. } => {
                let mut got: Vec<String> = members.into_iter().map(|m| m.peer).collect();
                let mut want = expect.to_vec();
                got.sort();
                want.sort();
                if got == want {
                    return;
                }
            }
            event => panic!("the member list, got {event:?}"),
        }
    }
}

/// D7 through the wire: a browser's self-vouched Join seats it at a real
/// computer only once the computer's list has it — and a node vouching
/// with a LISTED browser's key, under an id of its own, is never seated.
#[tokio::test]
async fn a_browser_s_join_crosses_the_wire_only_when_listed_and_guest_bound() {
    let browsers: Arc<Mutex<Browsers>> = Default::default();
    // A: the computer, asking the shell's gate (in miniature) about every join.
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("host", None);
    let a_key = identity_key(&cfg.data_dir, 90);
    let room = onlyhumans_core::rooms::global_room_hex(&node_gk());
    browsers.lock().unwrap().room = room.clone();
    cfg.join_gate = Some(d7_gate(browsers.clone(), &room));
    cfg.voucher_signer = Some(self_vouching(a_key));
    let a = spawn(cfg, a_tx).await.unwrap();
    let a_addr = listening_quic(&mut a_rx).await;
    next_event(&mut a_rx, secs(30), |event| {
        matches!(
            event,
            NodeEvent::RoomReady {
                we_are_host: true,
                ..
            }
        )
    })
    .await;

    // The browser: a node going by a chat key the test knows, which
    // vouches its own Join. It is NOT on the computer's list yet.
    let (w_tx, mut w_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("browser", Some(a.peer_id.to_string()));
    let w_key = identity_key(&cfg.data_dir, 1);
    let w_id = id_of(&w_key);
    cfg.voucher_signer = Some(self_vouching(w_key));
    let w = spawn(cfg, w_tx).await.unwrap();
    assert_eq!(w.peer_id, w_id, "the node goes by the key it was given");
    let _ = listening_quic(&mut w_rx).await;
    w.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    // Refused, and sent again, and refused — for as long as it is unlisted.
    assert!(
        none_comes(&mut w_rx, secs(12), is_seated).await,
        "an unlisted browser is not seated"
    );

    // Listed: the next Join goes through.
    browsers.lock().unwrap().guests.push(w_id.to_string());
    match next_event(&mut w_rx, secs(20), is_seated).await {
        NodeEvent::RoomReady { room: joined, .. } => assert_eq!(joined, room),
        event => panic!("seated, got {event:?}"),
    }
    next_event(&mut a_rx, secs(20), |event| {
        matches!(event, NodeEvent::MembersChanged { members, .. }
            if members.iter().any(|m| m.peer == w_id.to_string()))
    })
    .await;

    // A thief: an identity of its own, vouching with the LISTED browser's key.
    let (t_tx, mut t_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("thief", Some(a.peer_id.to_string()));
    cfg.voucher_signer = Some(self_vouching(chat_key(1)));
    let t = spawn(cfg, t_tx).await.unwrap();
    assert_ne!(t.peer_id, w_id);
    let _ = listening_quic(&mut t_rx).await;
    t.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    assert!(
        none_comes(&mut t_rx, secs(12), is_seated).await,
        "a key listed for one guest vouches no other"
    );
}

/// D8 through the wire: the computers are told a peer is evicted; its later
/// room line is shown nowhere, and nothing more is sent to it.
///
/// The host asks a join gate — the shell's, in miniature (D7: the voucher's
/// key derives the guest, and the guest is on the shell's list). That is
/// what keeps an unlisted peer OUT. With no gate the source's rule holds —
/// whoever proves the room key may join — and a guest the node has just
/// seated sends its Join once more at its first announce: arriving after
/// the eviction, that Join seats it again. The shell unlists first and
/// tells the computers after (D8: the gates read the live directory), and
/// so does this.
#[tokio::test]
async fn an_evicted_peer_s_frames_are_dropped_through_the_wire_and_nothing_more_goes_to_it() {
    let listed: Arc<Mutex<Browsers>> = Default::default();
    let room = onlyhumans_core::rooms::global_room_hex(&node_gk());
    // (A list is this room's or it vouches nobody.)
    listed.lock().unwrap().room = room.clone();
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("host", None);
    let a_key = identity_key(&cfg.data_dir, 80);
    cfg.join_gate = Some(d7_gate(listed.clone(), &room));
    cfg.voucher_signer = Some(self_vouching(a_key));
    let a = spawn(cfg, a_tx).await.unwrap();
    let a_addr = listening_quic(&mut a_rx).await;
    assert_eq!(main_room(&mut a_rx).await, room);
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("one", Some(a.peer_id.to_string()));
    let b_key = identity_key(&cfg.data_dir, 81);
    cfg.voucher_signer = Some(self_vouching(b_key));
    let b = spawn(cfg, b_tx).await.unwrap();
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("two", Some(a.peer_id.to_string()));
    let c_key = identity_key(&cfg.data_dir, 82);
    cfg.voucher_signer = Some(self_vouching(c_key));
    let c = spawn(cfg, c_tx).await.unwrap();
    listed.lock().unwrap().guests = [b.peer_id.to_string(), c.peer_id.to_string()].into();
    // Addresses are captured before any waiter steps over the events: a
    // listening event never repeats.
    let c_addr = listening_quic(&mut c_rx).await;
    let _ = listening_quic(&mut b_rx).await;
    for node in [&b, &c] {
        node.cmd_tx
            .send(Command::Dial {
                addr: a_addr.parse().unwrap(),
            })
            .await
            .unwrap();
    }
    // Offline mode has no hub to learn an address from: B and C need one
    // explicit dial to reach each other, as the loopback suite has.
    b.cmd_tx
        .send(Command::Dial {
            addr: format!("{c_addr}/p2p/{}", c.peer_id).parse().unwrap(),
        })
        .await
        .unwrap();
    let mut all: Vec<String> = [a.peer_id, b.peer_id, c.peer_id]
        .iter()
        .map(|peer| peer.to_string())
        .collect();
    all.sort();
    wait_members(&mut a_rx, &all, secs(60)).await;
    wait_members(&mut b_rx, &all, secs(60)).await;
    wait_members(&mut c_rx, &all, secs(60)).await;
    let b_id = b.peer_id.to_string();

    // B's line reaches the room …
    b.cmd_tx
        .send(Command::SendMessage {
            room: room.clone(),
            text: "before".into(),
        })
        .await
        .unwrap();
    for who in ["a", "c"] {
        let (sender, body) =
            next_line(if who == "a" { &mut a_rx } else { &mut c_rx }, secs(30)).await;
        assert_eq!(
            (sender.as_str(), body.as_str()),
            (b_id.as_str(), "before"),
            "{who}"
        );
    }

    // … until the shell's list loses it, and the computers are told — the
    // list first, as the shell does it: from here on no Join of B's is
    // vouched for it either.
    listed.lock().unwrap().guests.retain(|guest| guest != &b_id);
    for node in [&a, &c] {
        node.cmd_tx
            .send(Command::Evict { peer: b_id.clone() })
            .await
            .unwrap();
    }
    let without_b = |members: &[onlyhumans_core::rooms::MemberInfo]| {
        members.len() == 2 && members.iter().all(|m| m.peer != b_id)
    };
    next_event(
        &mut a_rx,
        secs(10),
        |event| matches!(event, NodeEvent::MembersChanged { members, .. } if without_b(members)),
    )
    .await;
    next_event(
        &mut c_rx,
        secs(10),
        |event| matches!(event, NodeEvent::MembersChanged { members, .. } if without_b(members)),
    )
    .await;

    // Its later line is shown nowhere …
    b.cmd_tx
        .send(Command::SendMessage {
            room: room.clone(),
            text: "after".into(),
        })
        .await
        .unwrap();
    assert!(
        none_comes(&mut a_rx, secs(4), is_message).await,
        "not at the host"
    );
    assert!(
        none_comes(&mut c_rx, secs(4), is_message).await,
        "not at the other computer"
    );

    // … and nothing more goes to it: the host's next line reaches C — and
    // not B.
    a.cmd_tx
        .send(Command::SendMessage {
            room: room.clone(),
            text: "still here".into(),
        })
        .await
        .unwrap();
    let (sender, body) = next_line(&mut c_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (a.peer_id.to_string().as_str(), "still here")
    );
    // … and what reached B, had anything reached it, is said here.
    let stray = tokio::time::timeout(secs(4), async {
        loop {
            match b_rx.recv().await {
                Some(event) if is_message(&event) => return Some(event),
                Some(_) => {}
                None => return None,
            }
        }
    })
    .await
    .unwrap_or(None);
    assert!(
        stray.is_none(),
        "an evicted peer is sent nothing — it was sent {stray:?}"
    );
}

/// Pin deviation #12 through the wire: a seated member the computer's DM
/// gate does not admit — a browser the account put out while this computer
/// was off, seated again from its contact until a reconcile — is mailed
/// nothing of the room: no line, no clear, no rotation, while the member the
/// gate admits still is; and the moment the gate admits it again it is
/// mailed again. It keeps its seat throughout — that is the reconcile's to
/// take, and the reconcile takes it as before.
#[tokio::test]
async fn a_seated_member_the_gate_refuses_is_mailed_nothing_of_the_room() {
    let listed: Arc<Mutex<Browsers>> = Default::default();
    let room = onlyhumans_core::rooms::global_room_hex(&node_gk());
    // (A list is this room's or it vouches nobody.)
    listed.lock().unwrap().room = room.clone();
    let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
    // A: the computer. Its join gate is the account's list; its DM gate is
    // the shell's live list in miniature — the gate every fan-out asks.
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("fanout-host", None);
    let a_key = identity_key(&cfg.data_dir, 95);
    cfg.join_gate = Some(d7_gate(listed.clone(), &room));
    cfg.voucher_signer = Some(self_vouching(a_key));
    cfg.dm_gate = Some(dm_gate_of(admitted.clone()));
    let a = spawn(cfg, a_tx).await.unwrap();
    let a_addr = listening_quic(&mut a_rx).await;
    assert_eq!(main_room(&mut a_rx).await, room);
    // B: seated, and refused by A's gate. C: seated, and admitted.
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("fanout-refused", Some(a.peer_id.to_string()));
    let b_key = identity_key(&cfg.data_dir, 96);
    cfg.voucher_signer = Some(self_vouching(b_key));
    let b = spawn(cfg, b_tx).await.unwrap();
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("fanout-admitted", Some(a.peer_id.to_string()));
    let c_key = identity_key(&cfg.data_dir, 97);
    cfg.voucher_signer = Some(self_vouching(c_key));
    let c = spawn(cfg, c_tx).await.unwrap();
    listed.lock().unwrap().guests = [b.peer_id.to_string(), c.peer_id.to_string()].into();
    admitted.lock().unwrap().push(c.peer_id);
    // Addresses are captured before any waiter steps over the events: a
    // listening event never repeats.
    let c_addr = listening_quic(&mut c_rx).await;
    let _ = listening_quic(&mut b_rx).await;
    for node in [&b, &c] {
        node.cmd_tx
            .send(Command::Dial {
                addr: a_addr.parse().unwrap(),
            })
            .await
            .unwrap();
    }
    b.cmd_tx
        .send(Command::Dial {
            addr: format!("{c_addr}/p2p/{}", c.peer_id).parse().unwrap(),
        })
        .await
        .unwrap();
    let mut all: Vec<String> = [a.peer_id, b.peer_id, c.peer_id]
        .iter()
        .map(|peer| peer.to_string())
        .collect();
    all.sort();
    wait_members(&mut a_rx, &all, secs(60)).await;
    wait_members(&mut b_rx, &all, secs(60)).await;
    wait_members(&mut c_rx, &all, secs(60)).await;
    let a_id = a.peer_id.to_string();
    let is_line = |event: &NodeEvent| matches!(event, NodeEvent::Message { .. });
    let is_wipe = |event: &NodeEvent| matches!(event, NodeEvent::MessagesCleared { .. });
    let is_turn = |event: &NodeEvent| matches!(event, NodeEvent::Rotated { .. });
    let line = |text: &str| Command::SendMessage {
        room: room.clone(),
        text: text.to_owned(),
    };

    // A's line reaches C — and not B, seated though B is.
    a.cmd_tx.send(line("first")).await.unwrap();
    let (sender, body) = next_line(&mut c_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (a_id.as_str(), "first"),
        "the admitted member"
    );
    assert!(
        none_comes(&mut b_rx, secs(4), is_line).await,
        "the member the gate refuses is mailed no line"
    );
    // Admitted again: mailed again — the gate is asked anew, and no seat
    // was taken.
    admitted.lock().unwrap().push(b.peer_id);
    a.cmd_tx.send(line("again")).await.unwrap();
    let (sender, body) = next_line(&mut b_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (a_id.as_str(), "again"),
        "mailed again once admitted"
    );
    let _ = next_line(&mut c_rx, secs(30)).await;

    // Refused once more: a clear and a rotation reach C, and not B.
    admitted.lock().unwrap().retain(|peer| peer != &b.peer_id);
    a.cmd_tx.send(Command::ClearHistory).await.unwrap();
    next_event(&mut c_rx, secs(30), is_wipe).await;
    assert!(
        none_comes(&mut b_rx, secs(4), is_wipe).await,
        "the member the gate refuses is mailed no clear"
    );
    a.cmd_tx.send(Command::Rotate).await.unwrap();
    next_event(&mut c_rx, secs(30), is_turn).await;
    assert!(
        none_comes(&mut b_rx, secs(4), is_turn).await,
        "the member the gate refuses is mailed no rotation"
    );

    // All the while B kept its seat at A — and ONE reconcile takes it, as
    // before; C stays, and is still mailed.
    a.cmd_tx.send(Command::RequestState).await.unwrap();
    let seated = |members: &[onlyhumans_core::rooms::MemberInfo]| members.len() == 3;
    next_event(
        &mut a_rx,
        secs(10),
        |event| matches!(event, NodeEvent::MembersChanged { members, .. } if seated(members)),
    )
    .await;
    a.cmd_tx.send(Command::Reconcile).await.unwrap();
    let b_id = b.peer_id.to_string();
    let without_b = |members: &[onlyhumans_core::rooms::MemberInfo]| {
        members.len() == 2 && members.iter().all(|m| m.peer != b_id)
    };
    next_event(
        &mut a_rx,
        secs(10),
        |event| matches!(event, NodeEvent::MembersChanged { members, .. } if without_b(members)),
    )
    .await;
    next_event(
        &mut c_rx,
        secs(10),
        |event| matches!(event, NodeEvent::MembersChanged { members, .. } if without_b(members)),
    )
    .await;
    a.cmd_tx.send(line("still here")).await.unwrap();
    let (sender, body) = next_line(&mut c_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (a_id.as_str(), "still here"),
        "the admitted member is mailed as before"
    );
    stop(&a, &mut a_rx).await;
    stop(&b, &mut b_rx).await;
    stop(&c, &mut c_rx).await;
}

/// D4 through the wire: a browser opens the conversation and types its
/// first line before the computer's list has it. The computer shows
/// nothing yet — and loses nothing: told that an envelope is held, the
/// shell brings its list up to date and sends ONE recheck, and the line is
/// answered. After that the conversation carries on both ways.
#[tokio::test]
async fn a_held_first_private_line_is_answered_by_a_recheck_through_the_wire() {
    // Two identities of a known order: the browser's is the LOWER peer id,
    // the side that opens the conversation.
    let (browser_seed, computer_seed) = if id_of(&chat_key(1)) < id_of(&chat_key(2)) {
        (1u8, 2u8)
    } else {
        (2u8, 1u8)
    };
    let browser_id = id_of(&chat_key(browser_seed));
    let computer_id = id_of(&chat_key(computer_seed));
    let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
    let told: Arc<Mutex<Vec<String>>> = Default::default();

    // The computer: its DM gate reads the shell's list — empty at first —
    // and it is told of every envelope held.
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let mut cfg = offline("computer", None);
    identity_key(&cfg.data_dir, computer_seed);
    cfg.dm_gate = Some(dm_gate_of(admitted.clone()));
    let hook_for = told.clone();
    cfg.on_dm_held = Some(Arc::new(move |peer: &str| {
        hook_for.lock().unwrap().push(peer.to_owned())
    }));
    let c = spawn(cfg, c_tx).await.unwrap();
    assert_eq!(c.peer_id, computer_id);
    let c_addr = listening_quic(&mut c_rx).await;
    let main = main_room(&mut c_rx).await;
    let is_dm_line =
        |event: &NodeEvent| matches!(event, NodeEvent::Message { room, .. } if *room != main);

    // The browser: a node standing in for the website.
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let cfg = offline("browser", Some(c.peer_id.to_string()));
    identity_key(&cfg.data_dir, browser_seed);
    let b = spawn(cfg, b_tx).await.unwrap();
    assert_eq!(b.peer_id, browser_id);
    let _ = listening_quic(&mut b_rx).await;
    b.cmd_tx
        .send(Command::Dial {
            addr: c_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    next_event(&mut b_rx, secs(30), is_seated).await;
    let dm_hex = Rooms::new(node_gk(), browser_id.to_string(), String::new())
        .dm_hex(&computer_id.to_string());

    // It opens the conversation and types — before the computer's list has it.
    b.cmd_tx
        .send(Command::OpenDm {
            peer: c.peer_id.to_string(),
        })
        .await
        .unwrap();
    match next_event(&mut b_rx, secs(10), |event| {
        matches!(
            event,
            NodeEvent::RoomReady {
                we_are_host: true,
                ..
            }
        )
    })
    .await
    {
        NodeEvent::RoomReady { room, .. } => assert_eq!(room, dm_hex),
        event => panic!("the conversation opened, got {event:?}"),
    }
    b.cmd_tx
        .send(Command::SendMessage {
            room: dm_hex.clone(),
            text: "the first private line".into(),
        })
        .await
        .unwrap();
    // Nothing is shown yet …
    assert!(
        none_comes(&mut c_rx, secs(4), is_dm_line).await,
        "nothing is shown of a sender the list does not have"
    );
    // … and nothing is lost: the computer was told of the invite and of the line.
    assert_eq!(
        *told.lock().unwrap(),
        [browser_id.to_string(), browser_id.to_string()],
        "the shell is told of each envelope held"
    );

    // The shell's list catches up; ONE recheck answers it all.
    admitted.lock().unwrap().push(b.peer_id);
    c.cmd_tx.send(Command::Recheck).await.unwrap();
    next_event(
        &mut c_rx,
        secs(10),
        |event| matches!(event, NodeEvent::RoomReady { room, .. } if *room == dm_hex),
    )
    .await;
    let (sender, body) = next_line(&mut c_rx, secs(10)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (browser_id.to_string().as_str(), "the first private line")
    );

    // And the conversation carries on both ways, with nothing more held.
    c.cmd_tx
        .send(Command::SendMessage {
            room: dm_hex.clone(),
            text: "private back".into(),
        })
        .await
        .unwrap();
    let (sender, body) = next_line(&mut b_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (computer_id.to_string().as_str(), "private back")
    );
    b.cmd_tx
        .send(Command::SendMessage {
            room: dm_hex.clone(),
            text: "and again".into(),
        })
        .await
        .unwrap();
    let (sender, body) = next_line(&mut c_rx, secs(30)).await;
    assert_eq!(
        (sender.as_str(), body.as_str()),
        (browser_id.to_string().as_str(), "and again")
    );
    assert_eq!(told.lock().unwrap().len(), 2, "nothing held since");
}

/// An evicted peer does not come back with a restart. The members are
/// rebuilt from the saved contacts at every start, so its contact goes with
/// its seat: the node is stopped and started again from the same data dir,
/// and its list is itself alone.
#[tokio::test]
async fn an_evicted_peer_is_no_member_after_a_restart_from_the_same_data_dir() {
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let cfg = offline("evict-host", None);
    let dir = cfg.data_dir.clone();
    let _ = identity_key(&dir, 70);
    let a = spawn(cfg, a_tx).await.unwrap();
    let a_addr = listening_quic(&mut a_rx).await;
    let room = main_room(&mut a_rx).await;
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let cfg = offline("evict-guest", Some(a.peer_id.to_string()));
    let _ = identity_key(&cfg.data_dir, 71);
    let b = spawn(cfg, b_tx).await.unwrap();
    b.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    next_event(&mut b_rx, secs(30), is_seated).await;
    let (a_id, b_id) = (a.peer_id.to_string(), b.peer_id.to_string());
    wait_members(&mut a_rx, &[a_id.clone(), b_id.clone()], secs(30)).await;

    // Put out — and the node stopped, so its store can be read.
    a.cmd_tx
        .send(Command::Evict { peer: b_id.clone() })
        .await
        .unwrap();
    wait_members(&mut a_rx, std::slice::from_ref(&a_id), secs(10)).await;
    stop(&a, &mut a_rx).await;
    assert!(
        !contacts_in(&dir).contains(&b_id),
        "the contact went with the seat"
    );

    // Started again from the same data dir: itself alone.
    let (a2_tx, mut a2_rx) = mpsc::unbounded_channel();
    let a2 = spawn(offline_in("evict-host", dir, None), a2_tx)
        .await
        .unwrap();
    assert_eq!(
        a2.peer_id, a.peer_id,
        "the same data dir, the same identity"
    );
    assert_eq!(main_room(&mut a2_rx).await, room);
    assert_eq!(
        first_members(&mut a2_rx, secs(30)).await,
        [a_id],
        "the evicted peer is not seated again"
    );
    stop(&a2, &mut a2_rx).await;
    stop(&b, &mut b_rx).await;
}

/// A peer the account unlisted while this computer was off is put out at
/// the start. The members are rebuilt from the saved contacts, so it is
/// seated again by them — until the shell has read the account's list and
/// sends ONE reconcile: the node asks its gate of every member, and the one
/// the gate does not admit leaves, contact and all, and the next start seats
/// it no more.
#[tokio::test]
async fn a_reconcile_after_a_start_puts_out_the_members_the_gate_does_not_admit() {
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let cfg = offline("reconcile-host", None);
    let dir = cfg.data_dir.clone();
    let _ = identity_key(&dir, 72);
    let a = spawn(cfg, a_tx).await.unwrap();
    let a_addr = listening_quic(&mut a_rx).await;
    let room = main_room(&mut a_rx).await;
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let cfg = offline("unlisted", Some(a.peer_id.to_string()));
    let _ = identity_key(&cfg.data_dir, 73);
    let b = spawn(cfg, b_tx).await.unwrap();
    b.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    next_event(&mut b_rx, secs(30), is_seated).await;
    let (a_id, b_id) = (a.peer_id.to_string(), b.peer_id.to_string());
    let mut both = vec![a_id.clone(), b_id.clone()];
    both.sort();
    wait_members(&mut a_rx, &both, secs(30)).await;
    // Both stopped; the account's list loses the peer meanwhile.
    stop(&a, &mut a_rx).await;
    stop(&b, &mut b_rx).await;

    // Started again, the list not read yet — the gate admits nobody: the
    // peer is seated again, from its contact.
    let (a2_tx, mut a2_rx) = mpsc::unbounded_channel();
    let mut cfg = offline_in("reconcile-host", dir.clone(), None);
    cfg.dm_gate = Some(admitting(&[]));
    let a2 = spawn(cfg, a2_tx).await.unwrap();
    assert_eq!(main_room(&mut a2_rx).await, room);
    assert_eq!(
        first_members(&mut a2_rx, secs(30)).await,
        both,
        "seated again from the contacts"
    );

    // The list was read, and has not the peer: ONE reconcile puts it out.
    a2.cmd_tx.send(Command::Reconcile).await.unwrap();
    assert_eq!(
        first_members(&mut a2_rx, secs(10)).await,
        std::slice::from_ref(&a_id),
        "the gate does not admit it"
    );
    stop(&a2, &mut a2_rx).await;
    assert!(
        !contacts_in(&dir).contains(&b_id),
        "its contact went with it"
    );

    // And the next start seats it no more.
    let (a3_tx, mut a3_rx) = mpsc::unbounded_channel();
    let a3 = spawn(offline_in("reconcile-host", dir, None), a3_tx)
        .await
        .unwrap();
    assert_eq!(main_room(&mut a3_rx).await, room);
    assert_eq!(
        first_members(&mut a3_rx, secs(30)).await,
        [a_id],
        "not seated again"
    );
    stop(&a3, &mut a3_rx).await;
}
