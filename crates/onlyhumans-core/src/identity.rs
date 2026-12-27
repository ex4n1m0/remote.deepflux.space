//! Device identity: a libp2p Ed25519 keypair persisted in the app data
//! directory. The derived PeerId is the user's public address-book ID.

use libp2p::PeerId;
use libp2p::identity::Keypair;
use std::path::Path;

/// Pin deviation #12 (DeepMulti, the browser client): the chat identity a
/// raw Ed25519 public key names — its 32 bytes, as a Join voucher carries
/// them ([`crate::rooms::JoinVoucher`]). A browser's chat key IS its identity
/// and vouches its own Join, so this is how the shell tells whether the key
/// behind a voucher derives the guest id the Join claims. `None` for 32 bytes
/// that are not a key. The inverse of [`Identity::public_key_of`].
pub fn peer_id_of(raw: &[u8; 32]) -> Option<PeerId> {
    libp2p::identity::ed25519::PublicKey::try_from_bytes(raw)
        .ok()
        .map(|key| PeerId::from(libp2p::identity::PublicKey::from(key)))
}

#[derive(Clone)]
pub struct Identity {
    keypair: Keypair,
}

impl Identity {
    /// Load `identity.key` from `dir`, creating it on first run.
    pub fn load_or_create(dir: &Path) -> anyhow::Result<Self> {
        std::fs::create_dir_all(dir)?;
        let file = dir.join("identity.key");
        if file.exists() {
            let bytes = std::fs::read(&file)?;
            let keypair = Keypair::from_protobuf_encoding(&bytes)
                .map_err(|e| anyhow::anyhow!("corrupt identity file: {e}"))?;
            Ok(Self { keypair })
        } else {
            let keypair = Keypair::generate_ed25519();
            let bytes = keypair
                .to_protobuf_encoding()
                .map_err(|e| anyhow::anyhow!("serialize identity: {e}"))?;
            std::fs::write(&file, &bytes)?;
            Ok(Self { keypair })
        }
    }

    /// Pin deviation #11: load `identity.key` from `dir` WITHOUT creating
    /// it — for a caller that runs beside a node and must never mint a
    /// second identity.
    pub fn load(dir: &Path) -> anyhow::Result<Self> {
        let bytes = std::fs::read(dir.join("identity.key"))?;
        let keypair = Keypair::from_protobuf_encoding(&bytes)
            .map_err(|e| anyhow::anyhow!("corrupt identity file: {e}"))?;
        Ok(Self { keypair })
    }

    /// Pin deviation #11: the public key a peer id names. Every peer id of
    /// an Ed25519 identity is the identity multihash of the key's protobuf
    /// encoding: `0x00 0x24`, then the 36 bytes.
    pub fn public_key_of(peer: &PeerId) -> Option<libp2p::identity::PublicKey> {
        let bytes = peer.to_bytes();
        let key = bytes.strip_prefix(&[0x00, 0x24])?;
        libp2p::identity::PublicKey::try_decode_protobuf(key).ok()
    }

    /// Pin deviation #11: did the chat identity `peer` (base58) — the key
    /// its id names — sign `msg`? What a shell checks before it believes a
    /// machine that says that identity is its own.
    pub fn proves(peer: &str, msg: &[u8], sig: &[u8]) -> bool {
        peer.parse::<PeerId>()
            .ok()
            .and_then(|id| Self::public_key_of(&id))
            .is_some_and(|key| key.verify(msg, sig))
    }

    pub fn peer_id(&self) -> PeerId {
        PeerId::from(self.keypair.public())
    }

    /// Human-facing ID string (base58 PeerId).
    pub fn id_string(&self) -> String {
        self.peer_id().to_string()
    }

    /// Public key in protobuf encoding, for hub registration payloads.
    pub fn public_key_bytes(&self) -> Vec<u8> {
        self.keypair.public().encode_protobuf()
    }

    pub fn sign(&self, msg: &[u8]) -> anyhow::Result<Vec<u8>> {
        self.keypair
            .sign(msg)
            .map_err(|e| anyhow::anyhow!("signing failed: {e}"))
    }

    /// Verify a signature against a protobuf-encoded public key.
    pub fn verify(pub_bytes: &[u8], msg: &[u8], sig: &[u8]) -> bool {
        libp2p::identity::PublicKey::try_decode_protobuf(pub_bytes)
            .map(|pk| pk.verify(msg, sig))
            .unwrap_or(false)
    }

    pub fn keypair(&self) -> &Keypair {
        &self.keypair
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pin deviation #11: a peer id names one key, and only that key's
    /// signature proves the identity; nothing is minted by `load`.
    #[test]
    fn a_peer_id_is_proven_by_the_key_it_names() {
        let dir = std::env::temp_dir().join(format!("oh-id-load-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(
            Identity::load(&dir).is_err(),
            "nothing to load, nothing created"
        );
        assert!(!dir.exists(), "load never creates");
        let id = Identity::load_or_create(&dir).unwrap();
        assert_eq!(Identity::load(&dir).unwrap().id_string(), id.id_string());
        let msg = b"DeepMulti-chat-own-v1|installation";
        let sig = id.sign(msg).unwrap();
        assert!(Identity::proves(&id.id_string(), msg, &sig));
        assert!(
            !Identity::proves(&id.id_string(), b"other", &sig),
            "another message"
        );
        let stranger = Identity::load_or_create(
            &std::env::temp_dir().join(format!("oh-id-other-{}", std::process::id())),
        )
        .unwrap();
        assert!(
            !Identity::proves(&stranger.id_string(), msg, &sig),
            "another identity"
        );
        assert!(!Identity::proves("not a peer id", msg, &sig));
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// Pin deviation #12: a raw key names the peer id it derives — the id
    /// its own keypair goes by, and the key [`Identity::public_key_of`]
    /// reads back for it; bytes that are no key name none.
    #[test]
    fn a_raw_key_names_the_peer_id_it_derives() {
        let dir = std::env::temp_dir().join(format!("oh-id-raw-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let id = Identity::load_or_create(&dir).unwrap();
        let raw = id.keypair().public().try_into_ed25519().unwrap();
        let named = peer_id_of(&raw.to_bytes()).expect("a key names an identity");
        assert_eq!(named, id.peer_id());
        assert_eq!(
            Identity::public_key_of(&named)
                .and_then(|key| key.try_into_ed25519().ok())
                .map(|key| key.to_bytes()),
            Some(raw.to_bytes()),
            "the peer id names that key and no other"
        );
        // A FIXED input gives a FIXED id (this one the test printed before
        // it was pinned).
        assert_eq!(
            peer_id_of(&[0xff; 32]).map(|p| p.to_string()),
            Some("12D3KooWT3gYEvLJyx1FyyHqrmvdy1tMjpgxmu9aSeKMEuafQtyC".to_owned())
        );
        // Not every 32 bytes are a point of the curve — about one byte
        // value in two repeated is none — and those name no identity.
        let rejected = (0u8..=255)
            .filter(|byte| peer_id_of(&[*byte; 32]).is_none())
            .count();
        assert!(
            rejected > 100,
            "bytes that are no key name none ({rejected} of 256 do)"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn roundtrip_and_stability() {
        let dir = std::env::temp_dir().join(format!("oh-id-{}", std::process::id()));
        let a = Identity::load_or_create(&dir).unwrap();
        let b = Identity::load_or_create(&dir).unwrap();
        assert_eq!(a.id_string(), b.id_string(), "same file must give same ID");

        let msg = b"hub registration";
        let sig = a.sign(msg).unwrap();
        assert!(Identity::verify(&a.public_key_bytes(), msg, &sig));
        assert!(!Identity::verify(&a.public_key_bytes(), b"other", &sig));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
