//! Pin deviation #12 (DeepMulti, the browser client): the core's known
//! answers, as a test that can fail.
//!
//! The browser client carries its own port of the room protocol, and the
//! site checks that port against LITERALS — the `KAT` object of its
//! `tests/browser-protocol.test.ts` (lines 64–90 on 2026-12-27) — copied
//! from what `examples/kat.rs` prints. A literal is a photograph: were a
//! derivation to move here, every other test of this crate could still
//! pass while the browser, holding the photograph, quietly parted company
//! with the computers. So the photograph is pinned on this side too, field
//! for field — the crate that made it is the first to see a change.
//!
//! What is derived rather than random is checked both ways: sealed here to
//! the browser's bytes, and sealed by the browser's recipe, opened here.

use libp2p::identity::Keypair;
use onlyhumans_core::crypto::{self, RoomCrypto, Sealed, kinds};
use onlyhumans_core::hub::mail_canonical;
use onlyhumans_core::identity::{Identity, peer_id_of};
use onlyhumans_core::rooms::{effective_gk, global_room_hex};
use sha2::{Digest, Sha256};

/// The site's `KAT`, as it stands there.
mod kat {
    pub const ADMISSION_PROOF_HEX: &str =
        "4c0c703ecb695cfc531a4b8eebbc7b3283e0b57b69eae104cb4f33b20ed8d92c";
    pub const CHAT_PLAINTEXT: &str = "hello from rust";
    pub const EARTH_GK_HEX: &str =
        "a7772354ba5664ac672a83137a1751f24bd07f4f85f9e1fbbd7d6c2fc655dd8d";
    pub const GK_HEX: &str = "4544e3ed1c48e35f25260764a6c067b1667d098cb28d35a093e4fb70ac090ff0";
    pub const KEY_CT_B64: &str = "i2xtAuJD8n-taolaC0COV9tK6E9kzjyOwAMD_qqOowXzyjE76bYu6WFO65UwQ86J";
    pub const KEY_CT_EPOCH: u64 = 1;
    pub const MAIL_MSG: &str = r#"OH1-mail-v1|12D3KooWRY1NBdfrXxw1kZ1dMNL12jvoKXQAfRZiQGDWv1aXQFRr|recipient|1700000000001|{"Ack":{}}"#;
    pub const MAIL_SIG_B64: &str =
        "zI3YRXClEmpDqk7EUqrLoo4mfGWux5ypMoCyNE5KYkSwmN_bL8N0DSVh2UY8SNMJTBUw9JAAwAslNo2X9VTyBA";
    pub const PEER_ID: &str = "12D3KooWRY1NBdfrXxw1kZ1dMNL12jvoKXQAfRZiQGDWv1aXQFRr";
    pub const PROOF_NONCE_HEX: &str = "43d85b9ad9a82a7ed896c0e9e17817db";
    pub const PUBLIC_KEY_B64: &str = "CAESIOmKLRXxUCU2teCAfkSYOzyFJM52FaeZRmoffTkWrW4x";
    pub const ROOM_HEX: &str = "594c1adef834af0a1d3c5e8190f5cc6b";
    pub const ROOM_KEY_HEX: &str =
        "e36ed52f49947288606bd676d4732530e9a63a080008665559cde768920fc334";
    pub const SEALED_CT_B64: &str = "vWaj-_JSThEJKz-JgnQoFsljCgS0FntzofSYx4QuuzJ8ILKGEpubyuHCJdw0vbA4ipPzYszfJCIWEbsG5llNF1ixby-ZWU7M_a60Gmz-2VrBjfxmH509hVf6maCWyOEiQL4z4unSQvNp32Lg442288WL7J0FFYEG3U7cVhvfGL7psq3g-c3MP8rhhIn1j-nm";
    pub const SEALED_EPOCH: u64 = 1;
    pub const SEALED_NONCE_B64: &str = "uMpelCId9duZyfrR1OCZfB6K0tcdf1um";
    pub const SEALED_SEQ: u64 = 1_700_000_000_000;
    pub const SECRET_GK_HEX: &str =
        "b9a08843e47ffe6f8230bede9afcb70ad3b4908bd9f0e5c0a0099d9aca3a4aa0";
}

/// Where `examples/kat.rs` starts: fixed, and tied to the literals by the
/// tests' first assertions.
fn gk() -> crypto::Key {
    Sha256::digest(b"kat-gk-v1").into()
}

fn peer() -> Keypair {
    let seed: [u8; 32] = Sha256::digest(b"kat-peer-seed").into();
    Keypair::ed25519_from_bytes(seed).expect("a fixed seed is a key")
}

fn proof_nonce() -> [u8; 16] {
    Sha256::digest(b"kat-nonce")[..16].try_into().unwrap()
}

fn room_key() -> crypto::Key {
    Sha256::digest(b"kat-room-key").into()
}

fn room() -> crypto::RoomId {
    hex::decode(kat::ROOM_HEX).unwrap().try_into().unwrap()
}

/// The frame the site's `KAT.sealed` is, field for field.
fn sealed_by_the_site() -> Sealed {
    Sealed {
        room_id_hex: kat::ROOM_HEX.to_owned(),
        epoch: kat::SEALED_EPOCH,
        sender: kat::PEER_ID.to_owned(),
        seq: kat::SEALED_SEQ,
        nonce_b64: kat::SEALED_NONCE_B64.to_owned(),
        ct_b64: kat::SEALED_CT_B64.to_owned(),
    }
}

/// The room word's stretch (Argon2id — its parameters are implied by the
/// answers, since any other one gives other bytes), the room id, and the
/// admission proof.
#[test]
fn a_room_word_stretches_to_the_key_the_browser_derives() {
    assert_eq!(
        hex::encode(gk()),
        kat::GK_HEX,
        "the example's key is the site's"
    );
    let earth = effective_gk(&gk(), Some("earth"));
    assert_eq!(hex::encode(earth), kat::EARTH_GK_HEX);
    // "Secret" folds to lowercase — and loses its spaces — before it is
    // stretched.
    assert_eq!(
        hex::encode(effective_gk(&gk(), Some("Secret"))),
        kat::SECRET_GK_HEX
    );
    assert_eq!(
        hex::encode(effective_gk(&gk(), Some(" secret "))),
        kat::SECRET_GK_HEX
    );
    assert_eq!(global_room_hex(&earth), kat::ROOM_HEX);
    assert_eq!(hex::encode(proof_nonce()), kat::PROOF_NONCE_HEX);
    let proof = crypto::admission_proof(&earth, kat::PEER_ID, &proof_nonce());
    assert_eq!(hex::encode(proof), kat::ADMISSION_PROOF_HEX);
    // And for that room's key alone.
    assert!(!crypto::verify_admission_proof(
        &effective_gk(&gk(), Some("mars")),
        kat::PEER_ID,
        &proof_nonce(),
        &proof
    ));
}

/// The KAT's identity: its peer id, its key in the form a registration
/// carries — and the id the key's raw bytes name, which is how a Join's
/// voucher is read.
#[test]
fn the_kat_peer_and_its_key_read_back_from_each_other() {
    let peer = peer();
    assert_eq!(
        libp2p::PeerId::from(peer.public()).to_string(),
        kat::PEER_ID
    );
    assert_eq!(
        crypto::base64_encode(&peer.public().encode_protobuf()),
        kat::PUBLIC_KEY_B64
    );
    // The protobuf form: a 4-byte head, then the 32 raw bytes.
    let public = crypto::base64_decode(kat::PUBLIC_KEY_B64).unwrap();
    assert_eq!(public.len(), 36);
    let raw: [u8; 32] = public[4..].try_into().unwrap();
    assert_eq!(
        peer_id_of(&raw).map(|id| id.to_string()),
        Some(kat::PEER_ID.to_owned())
    );
    assert_eq!(
        kat::PEER_ID
            .parse::<libp2p::PeerId>()
            .ok()
            .and_then(|id| Identity::public_key_of(&id))
            .and_then(|key| key.try_into_ed25519().ok())
            .map(|key| key.to_bytes()),
        Some(raw)
    );
}

/// A peer id of the site's own golden (its test's "seed 9"): what the raw
/// key names through `peer_id_of`.
#[test]
fn a_raw_key_names_the_peer_id_the_site_derives_from_it() {
    let nine = Keypair::ed25519_from_bytes([9u8; 32]).unwrap();
    let raw = nine.public().try_into_ed25519().unwrap().to_bytes();
    assert_eq!(
        peer_id_of(&raw).map(|id| id.to_string()),
        Some("12D3KooWSrKnMZUcSxK8G7wmBbXdU8nFEfWGhLu6H8xjn8LmCSJb".to_owned())
    );
}

/// A room key delivered under the effective GK: sealed here to the one
/// right ciphertext (its nonce is derived), and it opens to the browser's
/// key — for its epoch and its recipient only.
#[test]
fn a_delivered_room_key_is_the_same_bytes_on_both_sides() {
    let earth = effective_gk(&gk(), Some("earth"));
    let ct = crypto::seal_room_key(
        &earth,
        &room(),
        kat::KEY_CT_EPOCH,
        kat::PEER_ID,
        &room_key(),
    );
    assert_eq!(crypto::base64_encode(&ct), kat::KEY_CT_B64);
    let opened =
        crypto::open_room_key(&earth, &room(), kat::KEY_CT_EPOCH, kat::PEER_ID, &ct).unwrap();
    assert_eq!(hex::encode(opened), kat::ROOM_KEY_HEX);
    assert!(
        crypto::open_room_key(&earth, &room(), kat::KEY_CT_EPOCH + 1, kat::PEER_ID, &ct).is_err()
    );
    assert!(
        crypto::open_room_key(
            &earth,
            &room(),
            kat::KEY_CT_EPOCH,
            "12D3KooWSomeoneElse",
            &ct
        )
        .is_err()
    );
}

/// A chat frame: the sealed one the browser opens, field for field; and
/// one sealed now under the same key — the same head, a nonce of its own,
/// and JSON in the shape the browser's reader takes.
#[test]
fn a_chat_frame_opens_to_the_plaintext_the_browser_reads() {
    let rc = RoomCrypto::from_delivered(room(), room_key());
    let sealed = sealed_by_the_site();
    assert_eq!(
        rc.open(&sealed, kinds::CHAT).unwrap(),
        kat::CHAT_PLAINTEXT.as_bytes()
    );
    // It is its own kind.
    assert!(rc.open(&sealed, kinds::ROTATE).is_err());

    let now = rc.seal(
        kat::PEER_ID,
        kat::SEALED_SEQ,
        kinds::CHAT,
        kat::CHAT_PLAINTEXT.as_bytes(),
    );
    assert_eq!(
        rc.open(&now, kinds::CHAT).unwrap(),
        kat::CHAT_PLAINTEXT.as_bytes()
    );
    let json = serde_json::to_string(&now).unwrap();
    // With the site's own nonce and ciphertext in their place, it is the
    // site's frame, written out.
    assert_eq!(
        json.replace(&now.nonce_b64, kat::SEALED_NONCE_B64)
            .replace(&now.ct_b64, kat::SEALED_CT_B64),
        serde_json::to_string(&sealed).unwrap()
    );
    assert_eq!(
        serde_json::to_value(&sealed).unwrap(),
        serde_json::json!({
            "room_id_hex": kat::ROOM_HEX,
            "epoch": kat::SEALED_EPOCH,
            "sender": kat::PEER_ID,
            "seq": kat::SEALED_SEQ,
            "nonce_b64": kat::SEALED_NONCE_B64,
            "ct_b64": kat::SEALED_CT_B64,
        }),
        "a sealed frame's fields, by the names the browser reads"
    );
}

/// A mailbox signature the browser verifies: over exactly
/// `mail_canonical`, made again from the fixed seed to the same bytes, and
/// by the key the peer id names — and by no other.
#[test]
fn a_mailbox_signature_is_over_the_canonical_bytes() {
    let mail_msg = String::from_utf8(mail_canonical(
        kat::PEER_ID,
        "recipient",
        1_700_000_000_001,
        r#"{"Ack":{}}"#,
    ))
    .unwrap();
    assert_eq!(mail_msg, kat::MAIL_MSG);
    let sig = crypto::base64_encode(&peer().sign(mail_msg.as_bytes()).unwrap());
    assert_eq!(sig, kat::MAIL_SIG_B64);
    let sig = crypto::base64_decode(&sig).unwrap();
    assert!(Identity::proves(kat::PEER_ID, mail_msg.as_bytes(), &sig));
    assert!(!Identity::proves(kat::PEER_ID, b"OH1-mail-v1|x", &sig));
    assert!(!Identity::proves(
        "12D3KooWSrKnMZUcSxK8G7wmBbXdU8nFEfWGhLu6H8xjn8LmCSJb",
        mail_msg.as_bytes(),
        &sig
    ));
}
