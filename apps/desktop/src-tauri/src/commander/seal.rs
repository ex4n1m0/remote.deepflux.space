//! The sealed channel between two computers (ADR-025): the Noise protocol
//! (`Noise_XX_25519_ChaChaPoly_SHA256`, through the `snow` crate). Each
//! side uses its installation key as its static key, and checks the other
//! side's static key against the public key in the ticket the account
//! server signed for it — so a hostile relay can neither stand in for a
//! computer nor read or alter a byte undetected.
//!
//! Over the raw streams a message is `[u16 length][ciphertext]` records of
//! at most [`PIECE`] plaintext bytes each. The relay carries one record per
//! frame; nothing on the relay's side sees a length or a boundary that
//! means anything. A record that fails its check leaves the two sides out
//! of step, so the next one fails too: a connection with one failed record
//! is ended, never resumed.

use sha2::{Digest, Sha512};
use snow::{Builder, HandshakeState, TransportState};
use std::io::{Read, Write};
use std::sync::Mutex;

/// The authentication tag of every record.
pub const TAG: usize = 16;
/// The most plaintext one record carries: with its two length bytes and
/// its tag, a record fits the relay's 60,000-byte frame.
pub const PIECE: usize = 59_980;

const PATTERN: &str = "Noise_XX_25519_ChaChaPoly_SHA256";
const HANDSHAKE_MAX: usize = 1_024;

fn word(error: snow::Error) -> String {
    format!("The sealed channel's cipher said: {error}")
}

/// An installation's Noise static key: the X25519 half of its Ed25519 key
/// (the clamped first 32 bytes of SHA-512 of the seed), whose public part
/// is the Montgomery form of the Ed25519 public key.
pub fn static_key(seed: &[u8; 32]) -> [u8; 32] {
    let hashed = Sha512::digest(seed);
    let mut key = [0u8; 32];
    key.copy_from_slice(&hashed[..32]);
    key[0] &= 248;
    key[31] &= 127;
    key[31] |= 64;
    key
}

/// The static key to expect from the computer whose Ed25519 public key is
/// `public`.
pub fn expected_static(public: &[u8; 32]) -> Result<[u8; 32], String> {
    ed25519_dalek::VerifyingKey::from_bytes(public)
        .map(|key| *key.to_montgomery().as_bytes())
        .map_err(|_| "The public key is not a valid Ed25519 key".to_owned())
}

/// Reads exactly `len` bytes, or says the stream ended.
fn take(reader: &mut dyn Read, len: usize) -> Result<Vec<u8>, String> {
    let mut out = vec![0u8; len];
    reader
        .read_exact(&mut out)
        .map_err(|e| format!("The connection ended before a sealed message arrived ({e})"))?;
    Ok(out)
}

/// One record: `[u16 length][ciphertext]`, no longer than a record can be.
fn read_record(reader: &mut dyn Read, cap: usize) -> Result<Vec<u8>, String> {
    let prefix = take(reader, 2)?;
    let len = u16::from_le_bytes([prefix[0], prefix[1]]) as usize;
    if len == 0 || len > cap + TAG {
        return Err("A sealed message had a length the channel never sends".to_owned());
    }
    take(reader, len)
}

fn write_record(writer: &mut dyn Write, record: &[u8]) -> Result<(), String> {
    let len = u16::try_from(record.len())
        .map_err(|_| "A sealed message is too long".to_owned())?
        .to_le_bytes();
    writer
        .write_all(&len)
        .and_then(|()| writer.write_all(record))
        .map_err(|e| e.to_string())
}

/// Both ends of a finished handshake.
pub struct Sealed {
    state: Mutex<TransportState>,
}

impl Sealed {
    /// The side that starts the handshake: writes, reads, writes. `mine`
    /// is this installation's static key ([`static_key`]), `expect` the
    /// other computer's ([`expected_static`]), `prologue` what both sides
    /// bind the handshake to (their two tickets).
    pub fn initiator(
        reader: &mut dyn Read,
        writer: &mut dyn Write,
        mine: &[u8; 32],
        expect: &[u8; 32],
        prologue: &[u8],
    ) -> Result<Self, String> {
        let mut handshake = Builder::new(PATTERN.parse().map_err(word)?)
            .prologue(prologue)
            .map_err(word)?
            .local_private_key(mine)
            .map_err(word)?
            .build_initiator()
            .map_err(word)?;
        let mut buffer = [0u8; HANDSHAKE_MAX];
        let len = handshake.write_message(&[], &mut buffer).map_err(word)?;
        write_record(writer, &buffer[..len])?;
        let second = read_record(reader, HANDSHAKE_MAX)?;
        let mut payload = [0u8; HANDSHAKE_MAX];
        handshake
            .read_message(&second, &mut payload)
            .map_err(|_| "The other computer's handshake was not understood".to_owned())?;
        let len = handshake.write_message(&[], &mut buffer).map_err(word)?;
        write_record(writer, &buffer[..len])?;
        Self::finish(handshake, expect)
    }

    /// The side that answers: reads, writes, reads.
    pub fn responder(
        reader: &mut dyn Read,
        writer: &mut dyn Write,
        mine: &[u8; 32],
        expect: &[u8; 32],
        prologue: &[u8],
    ) -> Result<Self, String> {
        let mut handshake = Builder::new(PATTERN.parse().map_err(word)?)
            .prologue(prologue)
            .map_err(word)?
            .local_private_key(mine)
            .map_err(word)?
            .build_responder()
            .map_err(word)?;
        let first = read_record(reader, HANDSHAKE_MAX)?;
        let mut payload = [0u8; HANDSHAKE_MAX];
        handshake
            .read_message(&first, &mut payload)
            .map_err(|_| "The other computer's handshake was not understood".to_owned())?;
        let mut buffer = [0u8; HANDSHAKE_MAX];
        let len = handshake.write_message(&[], &mut buffer).map_err(word)?;
        write_record(writer, &buffer[..len])?;
        let third = read_record(reader, HANDSHAKE_MAX)?;
        handshake
            .read_message(&third, &mut payload)
            .map_err(|_| "The other computer's handshake was not understood".to_owned())?;
        Self::finish(handshake, expect)
    }

    fn finish(handshake: HandshakeState, expect: &[u8; 32]) -> Result<Self, String> {
        let remote = handshake
            .get_remote_static()
            .ok_or("The handshake did not name the other computer".to_owned())?;
        if remote != expect {
            // Nothing is said about which key was seen.
            return Err("The other computer is not the one the account server named".to_owned());
        }
        let state = handshake.into_transport_mode().map_err(word)?;
        Ok(Self {
            state: Mutex::new(state),
        })
    }

    /// Seals `message` and writes it, one record per [`PIECE`] bytes (an
    /// empty message is one empty record).
    pub fn send(&self, writer: &mut dyn Write, message: &[u8]) -> Result<(), String> {
        if message.is_empty() {
            return self.send_piece(writer, &[]);
        }
        for piece in message.chunks(PIECE) {
            self.send_piece(writer, piece)?;
        }
        Ok(())
    }

    fn send_piece(&self, writer: &mut dyn Write, piece: &[u8]) -> Result<(), String> {
        let sealed = {
            let mut state = self
                .state
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let mut out = vec![0u8; 2 + piece.len() + TAG];
            let len = state.write_message(piece, &mut out[2..]).map_err(word)?;
            out.truncate(2 + len);
            out[..2].copy_from_slice(&(len as u16).to_le_bytes());
            out
        };
        writer.write_all(&sealed).map_err(|e| e.to_string())
    }

    /// Reads one message of any length: record by record, the first one
    /// saying how long the whole is. Nothing before the seal says a length.
    pub fn receive_message(&self, reader: &mut dyn Read, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        let mut plain = vec![0u8; PIECE + TAG];
        let mut total: Option<usize> = None;
        loop {
            let record = read_record(reader, PIECE)?;
            let got = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state
                    .read_message(&record, &mut plain)
                    .map_err(|_| "A message from the other computer failed its check".to_owned())?
            };
            out.extend_from_slice(&plain[..got]);
            if total.is_none() {
                let Some(head) = out.first_chunk::<4>() else {
                    return Err("A message from the other computer was cut short".to_owned());
                };
                let said = u32::from_le_bytes(*head) as usize;
                // What `wire::decode` would take: a head and a chunk at most.
                if !(17..=17 + super::wire::HEAD_CAP + super::wire::DATA_CAP).contains(&said) {
                    return Err(
                        "A message from the other computer says a length the channel never sends"
                            .to_owned(),
                    );
                }
                total = Some(4 + said);
            }
            match out.len().cmp(&total.unwrap_or(0)) {
                std::cmp::Ordering::Equal => return Ok(()),
                std::cmp::Ordering::Greater => {
                    return Err(
                        "A message from the other computer was longer than it said".to_owned()
                    );
                }
                std::cmp::Ordering::Less => {}
            }
        }
    }

    /// Reads one message of `len` plaintext bytes into `out`.
    pub fn receive(
        &self,
        reader: &mut dyn Read,
        len: usize,
        out: &mut Vec<u8>,
    ) -> Result<(), String> {
        out.clear();
        let mut plain = vec![0u8; PIECE + TAG];
        while out.len() < len {
            let record = read_record(reader, PIECE)?;
            let got = {
                let mut state = self
                    .state
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                state
                    .read_message(&record, &mut plain)
                    .map_err(|_| "A message from the other computer failed its check".to_owned())?
            };
            out.extend_from_slice(&plain[..got]);
        }
        if out.len() != len {
            return Err("A message from the other computer was not the length it said".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::testkit::{End, pair, pattern, shake_parts};
    use modelswarm_identity::InstallationIdentity;

    fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
        mutex
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn identity(seed: u8) -> ([u8; 32], [u8; 32]) {
        let identity = InstallationIdentity::from_bytes(&[seed; 32]);
        (static_key(&[seed; 32]), identity.public_key_bytes())
    }

    /// Shakes hands between two identities over an in-memory pair, with
    /// each side checking the other's key as told; answers both ends.
    fn shake(
        a_seed: u8,
        b_seed: u8,
        a_expects_b: bool,
        b_expects_a: bool,
    ) -> (Result<Sealed, String>, Result<Sealed, String>) {
        let (a_static, a_public) = identity(a_seed);
        let (b_static, b_public) = identity(b_seed);
        let (mut a, _b, other) = shake_parts(
            b_static,
            if b_expects_a {
                expected_static(&a_public).expect("a's key")
            } else {
                [7; 32]
            },
            b"the prologue",
        );
        let mine = Sealed::initiator(
            &mut a.clone(),
            &mut a,
            &a_static,
            &if a_expects_b {
                expected_static(&b_public).expect("b's key")
            } else {
                [7; 32]
            },
            b"the prologue",
        );
        if mine.is_err() {
            // As a transport does when this side gives up.
            a.close();
        }
        (mine, other.join().expect("the responder thread"))
    }

    #[test]
    fn the_static_key_is_the_montgomery_half_of_the_installation_key() {
        let (a_static, a_public) = identity(1);
        let (_b_static, b_public) = identity(2);
        assert_ne!(a_static, a_public);
        // The handshake only finishes when each side's static key is the one
        // the other expects from its Ed25519 public key.
        let (a, b) = shake(1, 2, true, true);
        assert!(a.is_ok(), "{:?}", a.err());
        assert!(b.is_ok(), "{:?}", b.err());
        let (a_static_again, _) = identity(1);
        assert_eq!(a_static, a_static_again, "the same seed gives the same key");
        assert_ne!(static_key(&[3; 32]), static_key(&[4; 32]));
        assert_ne!(
            expected_static(&a_public).unwrap(),
            expected_static(&b_public).unwrap()
        );
    }

    #[test]
    fn a_computer_that_is_not_the_expected_one_is_refused() {
        // The key is checked once the handshake is complete (the third
        // message is written before it): the side told the wrong key refuses,
        // and the other side, told the right one, has nothing to complain of.
        let (a, b) = shake(1, 2, false, true);
        assert!(
            a.err()
                .unwrap()
                .contains("not the one the account server named")
        );
        assert!(b.is_ok(), "B checked A against A's true key");
        let (a, b) = shake(1, 2, true, false);
        assert!(
            b.err()
                .unwrap()
                .contains("not the one the account server named")
        );
        assert!(a.is_ok(), "A checked B against B's true key");
    }

    #[test]
    fn a_prologue_only_both_sides_share_works() {
        let (a_static, a_public) = identity(5);
        let (b_static, b_public) = identity(6);
        let (mut a, _b, other) = shake_parts(
            b_static,
            expected_static(&a_public).unwrap(),
            b"a different prologue",
        );
        let mine = Sealed::initiator(
            &mut a.clone(),
            &mut a,
            &a_static,
            &expected_static(&b_public).unwrap(),
            b"one prologue",
        );
        assert!(
            mine.is_err(),
            "a different prologue fails the second message's check: {:?}",
            mine.err()
        );
        // The first message of the handshake carries no seal of its own, so
        // the answering side is waiting for a third: as a transport does
        // when this side gives up, its end of the stream ends.
        a.close();
        assert!(other.join().unwrap().is_err());
    }

    #[test]
    fn messages_travel_whole_in_pieces_and_a_changed_byte_is_caught() {
        let (a, b) = shake(1, 2, true, true);
        let (a, b) = (a.unwrap(), b.unwrap());
        let message = pattern(200_001, 3);
        // How many records a message takes, measured on a handshake of its
        // own: a record counted here would leave the receiver a record ahead.
        let (measured, _other) = shake(1, 2, true, true);
        let mut sink = End::sink();
        measured.unwrap().send(&mut sink, &message).expect("send");
        assert_eq!(sink.len(), 4 * (2 + TAG) + message.len(), "four records");
        let (mut slow_left, mut slow_right) = pair();
        let closer = slow_left.clone();
        // A pair of their own for the end of the test.
        let (c, d) = shake(3, 4, true, true);
        let (c, d) = (c.unwrap(), d.unwrap());
        std::thread::scope(|scope| {
            let (mut left, mut right) = pair();
            {
                let (sealed, bytes) = (&a, message.as_slice());
                scope.spawn(move || sealed.send(&mut left, bytes));
            }
            let mut out = Vec::new();
            b.receive(&mut right, message.len(), &mut out)
                .expect("receive");
            assert_eq!(out, message);
            // An empty message is one empty record.
            let (mut left, mut right) = pair();
            {
                let sealed = &a;
                scope.spawn(move || sealed.send(&mut left, &[]));
            }
            b.receive(&mut right, 0, &mut out).expect("receive empty");
            assert!(out.is_empty());
            // One flipped byte on the way: the record fails its check.
            let (mut left, mut right) = pair();
            {
                let sealed = &a;
                scope.spawn(move || sealed.send(&mut left, b"a secret"));
            }
            let queue = &right.incoming.queue;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
            while lock(queue).len() < 6 {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the record never arrived"
                );
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            if let Some(byte) = lock(queue).iter_mut().nth(5) {
                *byte ^= 1;
            }
            assert!(
                b.receive(&mut right, 8, &mut out)
                    .unwrap_err()
                    .contains("failed its check")
            );
            // A record that failed leaves the two sides out of step (each
            // spends a record number as it goes), so the next fails too — in
            // the app that is what ends the connection.
            let (mut after_left, mut after_right) = pair();
            {
                let sealed = &a;
                scope.spawn(move || sealed.send(&mut after_left, b"after"));
            }
            assert!(
                b.receive(&mut after_right, 5, &mut out)
                    .unwrap_err()
                    .contains("failed its check"),
                "after a failed record the next one fails too"
            );
            // On a fresh pair (the old one is out of step for good): a length
            // that says more than what comes, and a stream that ends —
            // refused, said in words, never hung.
            {
                let sealed = &c;
                scope.spawn(move || sealed.send(&mut slow_left, b"short"));
            }
            let receiver = {
                let (sealed, right) = (&d, &mut slow_right);
                scope.spawn(move || sealed.receive(right, 100, &mut Vec::new()))
            };
            std::thread::sleep(std::time::Duration::from_millis(300));
            closer.close();
            let ended = receiver.join().unwrap();
            assert!(
                matches!(&ended, Err(why) if why.contains("ended before a sealed message")),
                "a stream that ends mid-message says so: {ended:?}"
            );
        });
        let (left, mut right) = pair();
        left.close();
        let (_c, d) = shake(3, 4, true, true);
        assert!(
            d.unwrap()
                .receive(&mut right, 8, &mut Vec::new())
                .unwrap_err()
                .contains("ended before")
        );
    }
}
