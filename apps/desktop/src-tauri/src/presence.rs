//! Machine presence without accounts (2026-11-28, owner request: "we
//! should see all machines that are currently sharing"): whether a TRUSTED
//! machine is on and sharing right now, learned from the machines
//! themselves — no server, no account.
//!
//! The app sends a small beacon for each of its pairings every few
//! seconds, to the local network and to the address that pairing's
//! beacons last came from. A beacon is sealed with AES-256-GCM under a key
//! derived from that pairing's secret AND from who sends it, so only the
//! paired machine can open it — and a listener only ever tries the keys it
//! already holds, for beacons from the machine each pairing names. Nothing
//! is learned about machines that are not paired, and nothing readable
//! leaves the machine: a beacon starts with an 8-byte tag, a hash of the
//! pairing secret and the sender's id (neither is recoverable from it),
//! which only lets the right listener pick the right key. The two ends of
//! a pairing send under different tags, so the network cannot tell their
//! beacons apart as one relationship.
//!
//! A trusted machine is online from its first beacon until
//! [`ONLINE_FOR_MS`] after its last one; the beacon also says whether it
//! is sharing its screen. A machine that was never heard says nothing —
//! the panel keeps showing no state for it rather than "offline", because
//! silent and unreachable look the same from here (off, another network,
//! or a firewall letting no beacon in). Presence is advisory only: no
//! trust decision ever reads it. The panel needs no change: the listener
//! raises the same `engine://peer` online/offline event a live session
//! does. Windows' firewall must let UDP in on [`PRESENCE_PORT`] for
//! beacons to arrive (the test kit's deploy script adds that rule); a
//! machine that cannot listen still sends.

use std::collections::HashMap;
use std::net::{SocketAddr, UdpSocket};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Key, Nonce};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tauri::{AppHandle, Emitter, Manager};

/// The UDP port every app listens on for beacons.
pub const PRESENCE_PORT: u16 = 48_537;
/// How often the beacons go out, and how often the pairing list is re-read.
const BEACON_PERIOD: Duration = Duration::from_secs(5);
/// A machine counts as online until this long after its last beacon
/// (three missed beacons, at a period of five to six seconds).
const ONLINE_FOR_MS: u64 = 20_000;
/// A beacon's clock may differ from ours by this much.
const CLOCK_SKEW_MS: u64 = 90_000;
/// The largest packet that is even looked at.
const MAX_PACKET: usize = 256;
const TAG_LEN: usize = 8;
const NONCE_LEN: usize = 12;
/// The sealed part is at least the GCM tag.
const MIN_PACKET: usize = TAG_LEN + NONCE_LEN + 16;

/// What a beacon says. Sealed; only its format is public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Beacon {
    v: u8,
    ts_ms: u64,
    name: String,
    sharing: bool,
}

/// What the listener knows about one trusted machine right now.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Seen {
    expires_at_ms: u64,
    /// The newest beacon time accepted: older or repeated beacons are dropped.
    last_ts_ms: u64,
    sharing: bool,
    /// Where its beacons came from: unicast beacons go there too.
    addr: SocketAddr,
}

/// One pairing as the beacon thread holds it between two reads of the
/// list: no `Debug` — the secret is a full-control trust grant.
struct Peer {
    code: String,
    secret: [u8; 32],
}

/// Latest-wins table of the trusted machines whose beacons were heard.
#[derive(Default)]
pub struct Presence {
    seen: Mutex<HashMap<String, Seen>>,
}

impl Presence {
    /// True while `code`'s beacons are fresh.
    pub fn is_online(&self, code: &str, now_ms: u64) -> bool {
        self.fresh(code, now_ms).is_some()
    }

    /// Whether `code` is sharing its screen; `None` while it is not online.
    pub fn sharing(&self, code: &str, now_ms: u64) -> Option<bool> {
        self.fresh(code, now_ms).map(|entry| entry.sharing)
    }

    /// Note a beacon that opened for `code`. True when the machine just
    /// came online (it was not online a moment ago).
    fn note(&self, code: &str, beacon: &Beacon, now_ms: u64, from: SocketAddr) -> bool {
        let Ok(mut seen) = self.seen.lock() else {
            return false;
        };
        let was_online = entry(&seen, code, now_ms).is_some();
        if let Some(current) = entry(&seen, code, now_ms)
            && beacon.ts_ms <= current.last_ts_ms
        {
            // A replay, or a beacon older than the last one accepted.
            return false;
        }
        seen.insert(
            code.to_owned(),
            Seen {
                expires_at_ms: now_ms + ONLINE_FOR_MS,
                last_ts_ms: beacon.ts_ms,
                sharing: beacon.sharing,
                addr: from,
            },
        );
        !was_online
    }

    /// Drop the machines whose beacons stopped; returns their codes.
    fn expire(&self, now_ms: u64) -> Vec<String> {
        let Ok(mut seen) = self.seen.lock() else {
            return Vec::new();
        };
        let gone: Vec<String> = seen
            .iter()
            .filter(|(_, entry)| entry.expires_at_ms <= now_ms)
            .map(|(code, _)| code.clone())
            .collect();
        for code in &gone {
            seen.remove(code);
        }
        gone
    }

    /// Where to send `code`'s beacons besides the network broadcast.
    fn address_of(&self, code: &str, now_ms: u64) -> Option<SocketAddr> {
        let seen = self.seen.lock().ok()?;
        entry(&seen, code, now_ms).map(|current| current.addr)
    }

    fn fresh(&self, code: &str, now_ms: u64) -> Option<Seen> {
        let seen = self.seen.lock().ok()?;
        entry(&seen, code, now_ms).cloned()
    }
}

/// The not-yet-expired entry for `code`, if any.
fn entry(seen: &HashMap<String, Seen>, code: &str, now_ms: u64) -> Option<&Seen> {
    seen.get(code)
        .filter(|current| current.expires_at_ms > now_ms)
}

fn hashed(domain: &[u8], secret: &[u8], sender: &[u8]) -> [u8; 32] {
    let digest = Sha256::new()
        .chain_update(domain)
        .chain_update(secret)
        // Length-prefixed, so no two (secret, sender) pairs fold into one input.
        .chain_update(
            u32::try_from(sender.len())
                .unwrap_or(u32::MAX)
                .to_le_bytes(),
        )
        .chain_update(sender)
        .finalize();
    let mut out = [0u8; 32];
    out.copy_from_slice(&digest);
    out
}

/// The public tag of a pairing's beacons from `sender`: the first bytes of
/// a hash of the pairing secret and the sender's device id.
fn tag(secret: &[u8], sender: &[u8]) -> [u8; TAG_LEN] {
    let digest = hashed(b"deepflux-presence-tag-v1", secret, sender);
    let mut out = [0u8; TAG_LEN];
    out.copy_from_slice(&digest[..TAG_LEN]);
    out
}

/// The key a pairing's beacons from `sender` are sealed under.
fn key(secret: &[u8], sender: &[u8]) -> [u8; 32] {
    hashed(b"deepflux-presence-key-v1", secret, sender)
}

/// `tag ‖ nonce ‖ ciphertext`: the tag as associated data, so a beacon
/// cannot be moved from one pairing — or one sender — to another.
fn pack(secret: &[u8], sender: &[u8], beacon: &Beacon, nonce: &[u8; NONCE_LEN]) -> Option<Vec<u8>> {
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key(secret, sender)));
    let plain = serde_json::to_vec(beacon).ok()?;
    let the_tag = tag(secret, sender);
    let sealed = cipher
        .encrypt(
            Nonce::from_slice(nonce),
            Payload {
                msg: &plain,
                aad: &the_tag,
            },
        )
        .ok()?;
    let mut packet = Vec::with_capacity(TAG_LEN + NONCE_LEN + sealed.len());
    packet.extend_from_slice(&the_tag);
    packet.extend_from_slice(nonce);
    packet.extend_from_slice(&sealed);
    Some(packet)
}

/// Open a beacon `sender` sealed for this pairing. `None` when it is not
/// one, malformed, not of this version, or too far from our clock.
fn unpack(secret: &[u8], sender: &[u8], packet: &[u8], now_ms: u64) -> Option<Beacon> {
    if !(MIN_PACKET..=MAX_PACKET).contains(&packet.len()) {
        return None;
    }
    let the_tag = tag(secret, sender);
    if packet[..TAG_LEN] != the_tag[..] {
        return None;
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key(secret, sender)));
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&packet[TAG_LEN..TAG_LEN + NONCE_LEN]),
            Payload {
                msg: &packet[TAG_LEN + NONCE_LEN..],
                aad: &the_tag,
            },
        )
        .ok()?;
    let beacon: Beacon = serde_json::from_slice(&plain).ok()?;
    if beacon.v != 1 || beacon.ts_ms.abs_diff(now_ms) > CLOCK_SKEW_MS {
        return None;
    }
    Some(beacon)
}

/// This machine's own beacon, and the device id its beacons are tagged with.
fn own_beacon(app: &AppHandle) -> (Beacon, String) {
    let services = app.state::<crate::commands::AppServices>();
    let store = services.store.lock().expect("store");
    let settings = store.settings();
    (
        Beacon {
            v: 1,
            ts_ms: crate::chat::now_ms(),
            name: crate::commands::display_name(settings),
            sharing: settings.host_sharing,
        },
        crate::store::normalize_machine_code(&settings.device_id),
    )
}

/// One beacon per pairing, to the network and to where that machine's
/// beacons last came from.
fn send_beacons(app: &AppHandle, socket: &UdpSocket, peers: &[Peer]) {
    let (beacon, me) = own_beacon(app);
    if me.is_empty() {
        return; // not registered yet: nobody could open it
    }
    let broadcast = SocketAddr::from(([255, 255, 255, 255], PRESENCE_PORT));
    for peer in peers {
        let mut nonce = [0u8; NONCE_LEN];
        // Fail closed: never seal under a nonce that is not random.
        if getrandom::fill(&mut nonce).is_err() {
            return;
        }
        let Some(packet) = pack(&peer.secret, me.as_bytes(), &beacon, &nonce) else {
            continue;
        };
        let _ = socket.send_to(&packet, broadcast);
        let address = app
            .state::<crate::commands::AppServices>()
            .presence
            .address_of(&peer.code, beacon.ts_ms);
        if let Some(addr) = address {
            let _ = socket.send_to(&packet, addr);
        }
    }
}

/// A packet arrived: find the pairing it is for and note it. Returns the
/// machine that just came online (to tell the panel).
fn accept(app: &AppHandle, packet: &[u8], from: SocketAddr, peers: &[Peer]) -> Option<String> {
    if packet.len() > MAX_PACKET {
        return None;
    }
    let now_ms = crate::chat::now_ms();
    for peer in peers {
        let sender = peer.code.as_bytes();
        if packet.len() <= TAG_LEN || packet[..TAG_LEN] != tag(&peer.secret, sender)[..] {
            continue;
        }
        let beacon = unpack(&peer.secret, sender, packet, now_ms)?;
        let came_online = app
            .state::<crate::commands::AppServices>()
            .presence
            .note(&peer.code, &beacon, now_ms, from);
        return came_online.then_some(peer.code.clone());
    }
    None
}

fn tell(app: &AppHandle, code: &str, online: bool) {
    let _ = app.emit(
        crate::commands::events::PEER,
        serde_json::json!({ "device_id": code, "online": online }),
    );
}

/// The pairings to send to and listen for, as the beacon thread holds them
/// between two reads of the list.
fn peers_of(app: &AppHandle) -> Vec<Peer> {
    crate::chat::presence_keys(app)
        .into_iter()
        .map(|(code, secret)| Peer {
            code: crate::store::normalize_machine_code(&code),
            secret,
        })
        .collect()
}

fn run(app: AppHandle, socket: UdpSocket) {
    // The first beacons go out at once, so a machine that just started is
    // seen without waiting a period.
    let mut last_sent = Instant::now()
        .checked_sub(BEACON_PERIOD)
        .unwrap_or_else(Instant::now);
    let mut peers = peers_of(&app);
    let mut buffer = [0u8; MAX_PACKET];
    loop {
        if last_sent.elapsed() >= BEACON_PERIOD {
            // A pairing made or removed since the last round is picked up here.
            peers = peers_of(&app);
            send_beacons(&app, &socket, &peers);
            last_sent = Instant::now();
        }
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if let Some(code) = accept(&app, &buffer[..len], from, &peers) {
                    tell(&app, &code, true);
                }
            }
            // A timeout (nothing arrived) or a datagram larger than the
            // buffer: neither is a beacon.
            Err(_) => {}
        }
        for code in app
            .state::<crate::commands::AppServices>()
            .presence
            .expire(crate::chat::now_ms())
        {
            tell(&app, &code, false);
        }
    }
}

/// Start the presence thread. Silently does nothing when the port cannot be
/// bound (another program holds it): presence is a convenience, never a
/// reason to fail.
pub fn spawn(app: AppHandle) {
    let bound = UdpSocket::bind(("0.0.0.0", PRESENCE_PORT)).and_then(|socket| {
        socket.set_broadcast(true)?;
        socket.set_read_timeout(Some(Duration::from_secs(1)))?;
        Ok(socket)
    });
    let socket = match bound {
        Ok(socket) => socket,
        Err(err) => {
            eprintln!("[presence] not started, UDP port {PRESENCE_PORT}: {err}");
            return;
        }
    };
    if let Err(err) = std::thread::Builder::new()
        .name("presence".into())
        .spawn(move || run(app, socket))
    {
        eprintln!("[presence] thread not started: {err}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET_A: [u8; 32] = [0x11; 32];
    const SECRET_B: [u8; 32] = [0x22; 32];
    const LAPTOP: &[u8] = b"11275e319b21a48c";
    const DESKTOP: &[u8] = b"d76d546373ad6467";
    const NONCE: [u8; NONCE_LEN] = [0x05; NONCE_LEN];

    fn sample(ts_ms: u64) -> Beacon {
        Beacon {
            v: 1,
            ts_ms,
            name: "LAPTOP".to_owned(),
            sharing: true,
        }
    }

    fn address(last: u8) -> SocketAddr {
        SocketAddr::from(([192, 168, 100, last], 40_000))
    }

    #[test]
    fn a_beacon_opens_only_for_its_pairing_and_its_sender() {
        let packet = pack(&SECRET_A, LAPTOP, &sample(1_000), &NONCE).expect("packs");
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &packet, 1_000),
            Some(sample(1_000)),
            "the paired machine reads it"
        );
        assert_eq!(
            unpack(&SECRET_B, LAPTOP, &packet, 1_000),
            None,
            "nobody else does"
        );
        // The same pairing's other end sends under another tag, so the two
        // cannot be told apart on the network as one relationship.
        assert_eq!(unpack(&SECRET_A, DESKTOP, &packet, 1_000), None);
        assert_ne!(tag(&SECRET_A, LAPTOP), tag(&SECRET_A, DESKTOP));
        assert_ne!(key(&SECRET_A, LAPTOP), key(&SECRET_A, DESKTOP));
        assert_eq!(&packet[..TAG_LEN], &tag(&SECRET_A, LAPTOP)[..]);
        // Nothing readable: the machine's name is not in the packet.
        assert!(!packet.windows(6).any(|window| window == b"LAPTOP"));
    }

    #[test]
    fn a_sender_id_cannot_be_extended_into_another() {
        // LAPTOP's id plus a suffix is another sender: its key and tag differ
        // (the sender is length-prefixed into the hash).
        let longer = [LAPTOP, &b"00"[..]].concat();
        assert_ne!(tag(&SECRET_A, LAPTOP), tag(&SECRET_A, &longer));
        assert_ne!(key(&SECRET_A, LAPTOP), key(&SECRET_A, &longer));
    }

    #[test]
    fn a_changed_or_replayed_beacon_is_dropped() {
        let packet = pack(&SECRET_A, LAPTOP, &sample(1_000), &NONCE).expect("packs");
        let mut changed = packet.clone();
        let last = changed.len() - 1;
        changed[last] ^= 0x01;
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &changed, 1_000),
            None,
            "one bit flipped"
        );
        let mut other_tag = packet.clone();
        other_tag[0] ^= 0x01;
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &other_tag, 1_000),
            None,
            "tag touched"
        );

        let presence = Presence::default();
        assert!(
            presence.note("a", &sample(2_000), 2_000, address(1)),
            "first beacon"
        );
        assert!(
            !presence.note("a", &sample(2_000), 2_001, address(1)),
            "same time again"
        );
        assert!(
            !presence.note("a", &sample(1_999), 2_002, address(1)),
            "older"
        );
        assert!(
            !presence.note("a", &sample(2_005), 2_003, address(1)),
            "newer, but it was already online"
        );
        assert!(
            presence.is_online("a", 2_003),
            "and the newer one did count"
        );
    }

    #[test]
    fn a_beacon_far_from_our_clock_is_dropped() {
        let now = 10_000_000;
        let fresh = pack(&SECRET_A, LAPTOP, &sample(now + CLOCK_SKEW_MS), &NONCE).expect("packs");
        assert!(
            unpack(&SECRET_A, LAPTOP, &fresh, now).is_some(),
            "just inside the window"
        );
        let late =
            pack(&SECRET_A, LAPTOP, &sample(now + CLOCK_SKEW_MS + 1), &NONCE).expect("packs");
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &late, now),
            None,
            "just outside it"
        );
        let early =
            pack(&SECRET_A, LAPTOP, &sample(now - CLOCK_SKEW_MS - 1), &NONCE).expect("packs");
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &early, now),
            None,
            "from the past"
        );
    }

    #[test]
    fn packets_of_the_wrong_size_or_version_are_dropped() {
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &[0u8; MIN_PACKET - 1], 1_000),
            None,
            "too short"
        );
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &[0u8; MAX_PACKET + 1], 1_000),
            None,
            "too long"
        );
        let mut old = sample(1_000);
        old.v = 2;
        let packet = pack(&SECRET_A, LAPTOP, &old, &NONCE).expect("packs");
        assert_eq!(
            unpack(&SECRET_A, LAPTOP, &packet, 1_000),
            None,
            "another version"
        );
        // Sealed text that is not a beacon.
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key(&SECRET_A, LAPTOP)));
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&NONCE),
                Payload {
                    msg: b"{}",
                    aad: &tag(&SECRET_A, LAPTOP),
                },
            )
            .expect("seals");
        let mut packet = tag(&SECRET_A, LAPTOP).to_vec();
        packet.extend_from_slice(&NONCE);
        packet.extend_from_slice(&sealed);
        assert_eq!(unpack(&SECRET_A, LAPTOP, &packet, 1_000), None);
    }

    #[test]
    fn a_machine_is_online_from_its_first_beacon_until_they_stop() {
        let presence = Presence::default();
        assert!(!presence.is_online("a", 0));
        assert_eq!(presence.sharing("a", 0), None);
        assert_eq!(presence.address_of("a", 0), None, "nowhere to answer yet");
        presence.note("a", &sample(5_000), 5_000, address(1));
        assert!(presence.is_online("a", 5_000));
        assert!(presence.is_online("a", 5_000 + ONLINE_FOR_MS - 1));
        assert_eq!(presence.sharing("a", 5_000), Some(true));
        assert_eq!(
            presence.address_of("a", 5_000),
            Some(address(1)),
            "where to answer"
        );
        assert!(
            !presence.is_online("b", 5_000),
            "another machine is not affected"
        );
        let mut not_sharing = sample(6_000);
        not_sharing.sharing = false;
        presence.note("a", &not_sharing, 6_000, address(1));
        assert_eq!(presence.sharing("a", 6_000), Some(false));

        assert!(presence.expire(5_000 + ONLINE_FOR_MS - 1).is_empty());
        assert_eq!(presence.expire(5_000 + ONLINE_FOR_MS), vec!["a".to_owned()]);
        assert!(!presence.is_online("a", 6_000));
        assert_eq!(
            presence.address_of("a", 6_000),
            None,
            "a stale address is not kept"
        );
    }

    #[test]
    fn a_machine_back_after_a_silence_is_online_again_and_counts_as_coming_online() {
        let presence = Presence::default();
        presence.note("a", &sample(5_000), 5_000, address(1));
        let later = 5_000 + ONLINE_FOR_MS + 500;
        assert!(!presence.is_online("a", later), "expired, not yet swept");
        assert!(
            presence.note("a", &sample(later), later, address(2)),
            "comes online again"
        );
        assert!(presence.is_online("a", later));
        assert_eq!(presence.address_of("a", later), Some(address(2)));
    }
}
