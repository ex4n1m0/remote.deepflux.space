//! Pin deviation #12 (DeepMulti, the browser client): known-answer vectors
//! for FIXED inputs, printed for the browser client's own tests.
//!
//!   cargo test -p onlyhumans_core --test vectors -- --nocapture
//!
//! One `VECTOR <name> = <value>` line each; `#` lines say what is not
//! reproducible and why. Nothing is left to chance: the identities come
//! from seeds written out below, the room is the account's own (the site's
//! `ACCOUNT_KEY_VECTOR`), and every stamp is fixed. And what is printed is
//! also checked here, by the function that reads it back — a line cannot be
//! right by accident.

mod common;

use common::stub_hub::{Call, StubHub, is_drain_of, is_push, is_register, is_room_write};
use libp2p::identity::Keypair;
use onlyhumans_core::crypto::{self, RoomCrypto, RotationSecret, Sealed, kinds};
use onlyhumans_core::hub::{
    HubClient, MailItem, PushOutcome, Registration, RoomHostRecord, mail_canonical,
    verify_mail_item,
};
use onlyhumans_core::identity::{Identity, peer_id_of};
use onlyhumans_core::rooms::{
    Envelope, JoinVoucher, MemberInfo, Rooms, effective_gk, global_room_hex, join_voucher_message,
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::mpsc;

/// One line for the file the browser client's tests read.
fn vector(name: &str, value: impl std::fmt::Display) {
    println!("VECTOR {name} = {value}");
}

/// A line for whoever reads that file.
fn note(line: &str) {
    println!("# {line}");
}

// Two seeds, written out: A is the host, B its guest.
fn seed_a() -> [u8; 32] {
    std::array::from_fn(|i| i as u8)
}

fn seed_b() -> [u8; 32] {
    std::array::from_fn(|i| 0x20 + i as u8)
}

/// The identity a node loads from a seed's key file.
fn identity_of(name: &str, seed: [u8; 32]) -> Identity {
    let dir = std::env::temp_dir().join(format!("oh-vectors-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let keypair = Keypair::ed25519_from_bytes(seed).expect("a fixed seed is a key");
    std::fs::write(
        dir.join("identity.key"),
        keypair.to_protobuf_encoding().unwrap(),
    )
    .unwrap();
    let id = Identity::load(&dir).unwrap();
    let _ = std::fs::remove_dir_all(&dir);
    id
}

/// `hub.rs`'s private canonicals, restated for the fixed inputs below — and
/// checked, at the end, against what the client really signs.
fn reg_canonical(peer_id: &str, pub_b64: &str, addrs: &[String], ts_ms: u64) -> Vec<u8> {
    let mut v = b"OH1-reg|".to_vec();
    v.extend_from_slice(peer_id.as_bytes());
    v.push(b'|');
    v.extend_from_slice(pub_b64.as_bytes());
    v.push(b'|');
    v.extend_from_slice(addrs.join(",").as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

fn room_canonical(room_id: &str, host: &str, pub_b64: &str, ts_ms: u64) -> Vec<u8> {
    let mut v = b"OH1-room|".to_vec();
    v.extend_from_slice(room_id.as_bytes());
    v.push(b'|');
    v.extend_from_slice(host.as_bytes());
    v.push(b'|');
    v.extend_from_slice(pub_b64.as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

fn drain_canonical(peer: &str, ts_ms: u64) -> Vec<u8> {
    let mut v = b"OH1-drain-v1|".to_vec();
    v.extend_from_slice(peer.as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

async fn next_call(rx: &mut mpsc::UnboundedReceiver<Call>) -> Call {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("the stub reports the call")
        .expect("the stub is up")
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// An object's keys, in the order it writes them.
fn keys_of(value: &serde_json::Value) -> Vec<String> {
    value
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect()
}

#[tokio::test]
async fn the_browser_client_s_vectors() {
    const TS_MS: u64 = 1_800_000_000_000;
    const NAME: &str = "alice (browser)";

    // ------------------------------------------------- the two identities
    let a = identity_of("a", seed_a());
    let b = identity_of("b", seed_b());
    let raw_key = |id: &Identity| id.keypair().public().try_into_ed25519().unwrap().to_bytes();
    let (raw_a, raw_b) = (raw_key(&a), raw_key(&b));
    let (peer_a, peer_b) = (a.id_string(), b.id_string());
    let (pub_a, pub_b) = (
        crypto::base64_encode(&a.public_key_bytes()),
        crypto::base64_encode(&b.public_key_bytes()),
    );
    // Read back the way the site does: the protobuf is a 4-byte head and
    // the raw key; the raw key names the peer id.
    for ((raw, public), peer) in [((&raw_a, &pub_a), &peer_a), ((&raw_b, &pub_b), &peer_b)] {
        let public = crypto::base64_decode(public).unwrap();
        assert_eq!(public.len(), 36);
        assert_eq!(&public[4..], raw.as_slice());
        assert_eq!(peer_id_of(raw).map(|id| id.to_string()), Some(peer.clone()));
    }
    vector("ts_ms", TS_MS);
    vector("seed_a_hex", hex::encode(seed_a()));
    vector("seed_b_hex", hex::encode(seed_b()));
    vector("peer_a", &peer_a);
    vector("peer_a_public_key_raw_b64", crypto::base64_encode(&raw_a));
    vector("peer_a_public_key_b64", &pub_a);
    vector("peer_b", &peer_b);
    vector("peer_b_public_key_raw_b64", crypto::base64_encode(&raw_b));
    vector("peer_b_public_key_b64", &pub_b);

    // --------------------------------------- the account's room and its pair
    // The site's ACCOUNT_KEY_VECTOR, keyHex: the app's account key for
    // ("correct-horse-battery", "fleetowner"). An INPUT here — that key is
    // the app's to derive (human_chat.rs), not this crate's.
    let account_key: crypto::Key =
        hex::decode("e62b8172cc6c15971169e4c823b8d72d0080bffb43d751fa26eeca5c3bd6bc1c")
            .unwrap()
            .try_into()
            .unwrap();
    let gk = effective_gk(&account_key, Some("deeparzak"));
    let room_hex = global_room_hex(&gk);
    assert_eq!(
        hex::encode(gk),
        "6c498d09b875315bdd0449b7c95b70aa2ed4903f16d8967560caee2b1a20ba0e"
    );
    assert_eq!(room_hex, "ad5e4088e5e287fafde30a58e9515097");
    vector("account_key_hex", hex::encode(account_key));
    vector("account_room_word", "deeparzak");
    vector("account_effective_gk_hex", hex::encode(gk));
    vector("account_room_hex", &room_hex);
    let room: crypto::RoomId = hex::decode(&room_hex).unwrap().try_into().unwrap();

    // One direct room for the pair, the same from both sides.
    let dm_hex = Rooms::new(gk, peer_a.clone(), NAME.into()).dm_hex(&peer_b);
    assert_eq!(
        dm_hex,
        Rooms::new(gk, peer_b.clone(), "bob".into()).dm_hex(&peer_a)
    );
    vector("dm_hex_a_b", &dm_hex);

    // -------------------------------------------------------- a join, vouched
    let join_nonce: [u8; 16] = std::array::from_fn(|i| i as u8);
    let join_nonce_b64 = crypto::base64_encode(&join_nonce);
    let join_proof_b64 = crypto::base64_encode(&crypto::admission_proof(&gk, &peer_a, &join_nonce));
    let voucher_message = join_voucher_message(&room_hex, &peer_a, &join_nonce_b64);
    let voucher_sig_b64 = crypto::base64_encode(&a.sign(&voucher_message).unwrap());
    assert!(Identity::proves(
        &peer_a,
        &voucher_message,
        &crypto::base64_decode(&voucher_sig_b64).unwrap()
    ));
    let join = Envelope::Join {
        room_id_hex: room_hex.clone(),
        guest_id: peer_a.clone(),
        guest_nonce_b64: join_nonce_b64.clone(),
        guest_proof_b64: join_proof_b64.clone(),
        name: NAME.into(),
        voucher: Some(JoinVoucher {
            device_pub_key_b64: crypto::base64_encode(&raw_a),
            sig_b64: voucher_sig_b64.clone(),
        }),
    };
    vector("join_nonce_hex", hex::encode(join_nonce));
    vector("join_nonce_b64", &join_nonce_b64);
    vector("join_proof_b64", &join_proof_b64);
    vector("join_voucher_message", text(&voucher_message));
    vector(
        "join_voucher_device_pub_key_b64",
        crypto::base64_encode(&raw_a),
    );
    vector("join_voucher_sig_b64", &voucher_sig_b64);
    vector("join_envelope_json", serde_json::to_string(&join).unwrap());
    let mut plain = join.clone();
    if let Envelope::Join { voucher, .. } = &mut plain {
        *voucher = None;
    }
    vector(
        "join_envelope_json_no_voucher",
        serde_json::to_string(&plain).unwrap(),
    );

    // The same Join as rooms.rs builds it — for a nonce of its own: the
    // same fields, and a proof and a voucher right for that nonce.
    let mut joining = Rooms::new(gk, peer_a.clone(), NAME.into());
    let vouching = a.clone();
    joining.set_join_hooks(
        None,
        Some(Arc::new(
            move |room: &str, guest: &str, nonce: &[u8; 16]| {
                let nonce = crypto::base64_encode(nonce);
                let sig = vouching
                    .sign(&join_voucher_message(room, guest, &nonce))
                    .ok()?;
                Some(JoinVoucher {
                    device_pub_key_b64: crypto::base64_encode(
                        &vouching
                            .keypair()
                            .public()
                            .try_into_ed25519()
                            .unwrap()
                            .to_bytes(),
                    ),
                    sig_b64: crypto::base64_encode(&sig),
                })
            },
        )),
    );
    let built = serde_json::to_value(joining.join_envelope()).unwrap();
    let fixed = serde_json::to_value(&join).unwrap();
    assert_eq!(keys_of(&built["Join"]), keys_of(&fixed["Join"]));
    for field in ["room_id_hex", "guest_id", "name"] {
        assert_eq!(built["Join"][field], fixed["Join"][field], "{field}");
    }
    let built_nonce_b64 = built["Join"]["guest_nonce_b64"].as_str().unwrap();
    assert_ne!(built_nonce_b64, join_nonce_b64, "a fresh nonce");
    let built_nonce: [u8; 16] = crypto::base64_decode(built_nonce_b64)
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        built["Join"]["guest_proof_b64"],
        crypto::base64_encode(&crypto::admission_proof(&gk, &peer_a, &built_nonce))
    );
    assert_eq!(
        built["Join"]["voucher"]["device_pub_key_b64"],
        crypto::base64_encode(&raw_a)
    );
    assert!(Identity::proves(
        &peer_a,
        &join_voucher_message(&room_hex, &peer_a, built_nonce_b64),
        &crypto::base64_decode(built["Join"]["voucher"]["sig_b64"].as_str().unwrap()).unwrap()
    ));

    // -------------------------------------------- every envelope, in its shape
    // A frame of fixed fields — not one that opens: the SHAPE is the
    // vector. (The two that open are further down.)
    let frame = Sealed {
        room_id_hex: room_hex.clone(),
        epoch: 1,
        sender: peer_a.clone(),
        seq: 5,
        nonce_b64: "AAAA".into(),
        ct_b64: "BBBB".into(),
    };
    vector("frame_json", serde_json::to_string(&frame).unwrap());
    vector(
        "envelope_members_json",
        serde_json::to_string(&Envelope::Members {
            frame: frame.clone(),
        })
        .unwrap(),
    );
    vector(
        "envelope_chat_json",
        serde_json::to_string(&Envelope::Chat {
            frame: frame.clone(),
        })
        .unwrap(),
    );
    vector(
        "envelope_rotate_json",
        serde_json::to_string(&Envelope::Rotate {
            frame: frame.clone(),
        })
        .unwrap(),
    );
    vector(
        "envelope_clear_json",
        serde_json::to_string(&Envelope::Clear { frame }).unwrap(),
    );
    vector(
        "envelope_leave_json",
        serde_json::to_string(&Envelope::Leave {
            room_id_hex: room_hex.clone(),
        })
        .unwrap(),
    );
    vector(
        "envelope_ack_json",
        serde_json::to_string(&Envelope::Ack).unwrap(),
    );
    // Ack is a unit variant: serde WRITES it as the bare JSON string. Which
    // of the forms another side may write for it serde READS is said here,
    // so that neither side has to guess (the site's test writes `null`, the
    // portal's KAT an empty object).
    assert!(serde_json::from_str::<Envelope>(r#""Ack""#).is_ok());
    vector("envelope_ack_bare_string_is_read", true);
    vector(
        "envelope_ack_null_form_is_read",
        serde_json::from_str::<Envelope>(r#"{"Ack":null}"#).is_ok(),
    );
    vector(
        "envelope_ack_empty_object_form_is_read",
        serde_json::from_str::<Envelope>(r#"{"Ack":{}}"#).is_ok(),
    );
    vector(
        "envelope_error_json",
        serde_json::to_string(&Envelope::Error {
            message: "join refused".into(),
        })
        .unwrap(),
    );
    vector(
        "envelope_unknown_room_json",
        serde_json::to_string(&Envelope::Error {
            message: format!("unknown-room:{dm_hex}"),
        })
        .unwrap(),
    );

    // The room's key, delivered to B: its delivery nonce is derived, so
    // this is the one right ciphertext — and it opens, for B and this
    // epoch only.
    let room_key: crypto::Key = Sha256::digest(b"vectors-room-key").into();
    let key_ct = crypto::seal_room_key(&gk, &room, 1, &peer_b, &room_key);
    assert_eq!(
        crypto::open_room_key(&gk, &room, 1, &peer_b, &key_ct).unwrap(),
        room_key
    );
    assert!(crypto::open_room_key(&gk, &room, 1, &peer_a, &key_ct).is_err());
    assert!(crypto::open_room_key(&gk, &room, 2, &peer_b, &key_ct).is_err());
    let key_delivery = Envelope::KeyDelivery {
        room_id_hex: room_hex.clone(),
        epoch: 1,
        key_ct_b64: crypto::base64_encode(&key_ct),
        members: vec![
            MemberInfo {
                peer: peer_a.clone(),
                name: NAME.into(),
            },
            MemberInfo {
                peer: peer_b.clone(),
                name: "bob".into(),
            },
        ],
    };
    vector("key_delivery_room_key_hex", hex::encode(room_key));
    vector(
        "envelope_key_delivery_json",
        serde_json::to_string(&key_delivery).unwrap(),
    );
    // The same for the pair's direct room: sealed for B alone, under that
    // room's id, at epoch 1 (as rooms.rs open_dm does it).
    let dm_room: crypto::RoomId = hex::decode(&dm_hex).unwrap().try_into().unwrap();
    let dm_key: crypto::Key = Sha256::digest(b"vectors-dm-key").into();
    let dm_ct = crypto::seal_room_key(&gk, &dm_room, 1, &peer_b, &dm_key);
    assert_eq!(
        crypto::open_room_key(&gk, &dm_room, 1, &peer_b, &dm_ct).unwrap(),
        dm_key
    );
    let dm_invite = Envelope::DmInvite {
        room_id_hex: dm_hex.clone(),
        key_ct_b64: crypto::base64_encode(&dm_ct),
    };
    vector("dm_key_hex", hex::encode(dm_key));
    vector(
        "envelope_dm_invite_json",
        serde_json::to_string(&dm_invite).unwrap(),
    );

    // ------------------------------------- a rotation, and a frame at epoch 2
    // The host seals the next key under the current one; a member opens
    // that, applies it, and is at epoch 2 — where a frame longer than the
    // first bucket (128 bytes) opens.
    let next_key: crypto::Key = Sha256::digest(b"vectors-epoch-2-key").into();
    let secret = RotationSecret {
        room_id_hex: room_hex.clone(),
        next_epoch: 2,
        next_key_b64: crypto::base64_encode(&next_key),
    };
    let secret_json = serde_json::to_string(&secret).unwrap();
    let host = RoomCrypto::from_delivered(room, room_key);
    let rotate_frame = host.seal(&peer_a, 900, kinds::ROTATE, secret_json.as_bytes());
    let rotate = Envelope::Rotate {
        frame: rotate_frame.clone(),
    };
    let mut member = RoomCrypto::from_delivered(room, room_key);
    assert_eq!(
        member.open(&rotate_frame, kinds::ROTATE).unwrap(),
        secret_json.as_bytes()
    );
    member.apply_rotation(&secret).unwrap();
    let long: Vec<u8> = (0..200u32).map(|i| (i * 7 + 3) as u8).collect();
    let at_two = member.seal(&peer_a, 901, kinds::CHAT, &long);
    assert_eq!(member.open(&at_two, kinds::CHAT).unwrap(), long);
    assert_eq!(at_two.epoch, 2);
    let ct = crypto::base64_decode(&at_two.ct_b64).unwrap();
    // 200 bytes and their 4-byte length pad to the 256 bucket; the 16
    // authentication bytes come on top.
    assert_eq!(ct.len(), 256 + 16);
    vector("rotation_secret_json", &secret_json);
    vector("rotation_frame_sender", &peer_a);
    vector("rotation_frame_seq", 900);
    vector(
        "envelope_rotate_to_epoch_2_json",
        serde_json::to_string(&rotate).unwrap(),
    );
    vector("epoch2_frame_seq", 901);
    vector("epoch2_frame_json", serde_json::to_string(&at_two).unwrap());
    vector("epoch2_plaintext_len", long.len());
    vector("epoch2_plaintext_hex", hex::encode(&long));
    vector("epoch2_ct_bytes", ct.len());
    vector("epoch2_ct_b64_len", at_two.ct_b64.len());
    note(
        "envelope_rotate_to_epoch_2_json and epoch2_frame_json are NOT reproducible: rooms.rs seals every",
    );
    note(
        "frame with a random nonce, so nonce_b64 and ct_b64 differ on every run. They are right to OPEN: the",
    );
    note(
        "rotation with key_delivery_room_key_hex (epoch 1), then the epoch-2 frame with the key named in",
    );
    note(
        "rotation_secret_json — which is what a test should do with them. Every other line is fixed.",
    );

    // ------------------------------------------------------- the room's host
    // The site's roomHost: the host's peer id, and its key as a
    // registration carries it (the protobuf).
    vector("room_host_peer_id", &peer_a);
    vector("room_host_public_key_b64", &pub_a);

    // ------------------------------------------- the browser's own signature
    let own_message = format!("DeepMulti-browser-own-v1|{peer_a}|{room_hex}|{TS_MS}");
    let own_sig = a.sign(own_message.as_bytes()).unwrap();
    assert!(Identity::proves(&peer_a, own_message.as_bytes(), &own_sig));
    assert_eq!(crypto::base64_encode(&own_sig).len(), 86);
    vector("browser_own_message", &own_message);
    vector("browser_own_sig_b64", crypto::base64_encode(&own_sig));

    // -------------------------------------------------------------- mailbox
    let mail_env_json = serde_json::to_string(&Envelope::Leave {
        room_id_hex: room_hex.clone(),
    })
    .unwrap();
    let mail_canonical_text = text(&mail_canonical(&peer_a, &peer_b, TS_MS, &mail_env_json));
    let mail_sig_b64 = crypto::base64_encode(&a.sign(mail_canonical_text.as_bytes()).unwrap());
    let item = MailItem {
        to: peer_b.clone(),
        from: peer_a.clone(),
        public_key_b64: pub_a.clone(),
        env_json: mail_env_json.clone(),
        ts_ms: TS_MS,
        sig_b64: mail_sig_b64.clone(),
    };
    assert_eq!(verify_mail_item(&item).unwrap().to_string(), peer_a);
    vector("mail_canonical", &mail_canonical_text);
    vector("mail_env_json", &mail_env_json);
    vector("mail_sig_b64", &mail_sig_b64);
    vector("mail_item_json", serde_json::to_string(&item).unwrap());
    vector(
        "mail_push_body_json",
        serde_json::json!({ "items": [item.clone()] }).to_string(),
    );

    // ------------------------------------- registration, room record, drain
    let reg_canonical_text = text(&reg_canonical(&peer_a, &pub_a, &[], TS_MS));
    let reg_sig_b64 = crypto::base64_encode(&a.sign(reg_canonical_text.as_bytes()).unwrap());
    let registration = Registration {
        peer_id: peer_a.clone(),
        public_key_b64: pub_a.clone(),
        addrs: vec![],
        ts_ms: TS_MS,
        sig_b64: reg_sig_b64.clone(),
    };
    assert!(Identity::verify(
        &a.public_key_bytes(),
        reg_canonical_text.as_bytes(),
        &crypto::base64_decode(&reg_sig_b64).unwrap()
    ));
    vector("reg_canonical", &reg_canonical_text);
    vector("reg_sig_b64", &reg_sig_b64);
    vector(
        "reg_body_json",
        serde_json::to_string(&registration).unwrap(),
    );
    let addrs = [
        "/ip4/203.0.113.7/udp/443/quic-v1".to_owned(),
        "/ip4/203.0.113.7/tcp/443".to_owned(),
    ];
    vector(
        "reg_canonical_two_addrs",
        text(&reg_canonical(&peer_a, &pub_a, &addrs, TS_MS)),
    );

    let room_canonical_text = text(&room_canonical(&room_hex, &peer_a, &pub_a, TS_MS));
    let room_sig_b64 = crypto::base64_encode(&a.sign(room_canonical_text.as_bytes()).unwrap());
    let record = RoomHostRecord {
        room_id: room_hex.clone(),
        host_peer_id: peer_a.clone(),
        host_public_key_b64: pub_a.clone(),
        ts_ms: TS_MS,
        sig_b64: room_sig_b64.clone(),
    };
    assert!(Identity::verify(
        &a.public_key_bytes(),
        room_canonical_text.as_bytes(),
        &crypto::base64_decode(&room_sig_b64).unwrap()
    ));
    vector("room_canonical", &room_canonical_text);
    vector("room_sig_b64", &room_sig_b64);
    vector(
        "room_record_body_json",
        serde_json::to_string(&record).unwrap(),
    );

    let drain_canonical_text = text(&drain_canonical(&peer_a, TS_MS));
    let drain_sig_b64 = crypto::base64_encode(&a.sign(drain_canonical_text.as_bytes()).unwrap());
    assert!(Identity::proves(
        &peer_a,
        drain_canonical_text.as_bytes(),
        &crypto::base64_decode(&drain_sig_b64).unwrap()
    ));
    vector("drain_canonical", &drain_canonical_text);
    vector("drain_sig_b64", &drain_sig_b64);
    vector(
        "drain_path_and_query",
        format!("/api/hub/inbox/{peer_a}?ts_ms={TS_MS}&sig_b64={drain_sig_b64}"),
    );

    // ----------------------- the restated canonicals, against the real client
    // hub.rs keeps its canonicals private; they are restated above. What the
    // client really signs is read back here, off the stub hub.
    let mut hub = StubHub::start().await.unwrap();
    let client = HubClient::new(hub.base.clone());
    let addr = "/ip4/203.0.113.7/udp/443/quic-v1".to_owned();
    client.register(&a, vec![addr.clone()]).await.unwrap();
    let reg = next_call(&mut hub.calls).await;
    assert!(is_register(&reg));
    let sent: Registration = serde_json::from_str(&reg.body).unwrap();
    assert_eq!(sent.addrs, vec![addr]);
    assert!(
        Identity::verify(
            &a.public_key_bytes(),
            &reg_canonical(&sent.peer_id, &sent.public_key_b64, &sent.addrs, sent.ts_ms),
            &crypto::base64_decode(&sent.sig_b64).unwrap()
        ),
        "reg_canonical is what the client signs"
    );
    assert_eq!(
        keys_of(&serde_json::to_value(&sent).unwrap()),
        keys_of(&serde_json::to_value(&registration).unwrap())
    );

    assert!(client.register_room(&a, &room_hex).await.unwrap());
    let written = next_call(&mut hub.calls).await;
    assert!(is_room_write(&written));
    let sent: RoomHostRecord = serde_json::from_str(&written.body).unwrap();
    assert!(
        Identity::verify(
            &a.public_key_bytes(),
            &room_canonical(
                &sent.room_id,
                &sent.host_peer_id,
                &sent.host_public_key_b64,
                sent.ts_ms
            ),
            &crypto::base64_decode(&sent.sig_b64).unwrap()
        ),
        "room_canonical is what the client signs"
    );

    client.mail_drain(&a).await.unwrap();
    let drained = next_call(&mut hub.calls).await;
    assert!(is_drain_of(&drained, &peer_a));
    let query: Vec<&str> = drained.path.split('?').nth(1).unwrap().split('&').collect();
    let field = |name: &str| {
        query
            .iter()
            .find_map(|pair| pair.strip_prefix(name))
            .expect("the signed query")
    };
    let (ts_ms, sig) = (field("ts_ms="), field("sig_b64="));
    assert!(
        Identity::proves(
            &peer_a,
            &drain_canonical(&peer_a, ts_ms.parse().unwrap()),
            &crypto::base64_decode(sig).unwrap()
        ),
        "drain_canonical is what the client signs"
    );
    assert_eq!(
        drained.path,
        format!("/api/hub/inbox/{peer_a}?ts_ms={ts_ms}&sig_b64={sig}")
    );

    assert!(matches!(
        client
            .mail_push_many(
                &a,
                &[(
                    peer_b.clone(),
                    Envelope::Leave {
                        room_id_hex: room_hex.clone()
                    }
                )]
            )
            .await,
        PushOutcome::Pushed
    ));
    let pushed = next_call(&mut hub.calls).await;
    assert!(is_push(&pushed));
    let body: serde_json::Value = serde_json::from_str(&pushed.body).unwrap();
    let sent: MailItem = serde_json::from_value(body["items"][0].clone()).unwrap();
    // The item the client sends has the printed one's shape and envelope;
    // its stamp — and so its signature — are its own.
    assert_eq!(
        keys_of(&serde_json::to_value(&sent).unwrap()),
        keys_of(&serde_json::to_value(&item).unwrap())
    );
    assert_eq!(sent.env_json, mail_env_json);
    assert_eq!(verify_mail_item(&sent).unwrap().to_string(), peer_a);
}
