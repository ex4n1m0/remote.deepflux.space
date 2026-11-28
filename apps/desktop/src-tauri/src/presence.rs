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
//! a pairing send under different tags, so someone watching only the
//! broadcast cannot match their beacons as one relationship (someone who
//! sees the unicast copies can — they are addressed to each other).
//!
//! A trusted machine is online from its first beacon until
//! [`ONLINE_FOR_MS`] after its last one; the beacon also says whether the
//! machine allows being controlled. A machine that was never heard in this
//! run says nothing — the panel keeps showing no state for it rather than
//! "offline", because silent and unreachable look the same from here (off,
//! another network, or a firewall letting no beacon in). A machine with a
//! live session is online by the session's word, whatever its beacons do.
//! Presence is advisory only: no trust decision ever reads it. The panel
//! needs no change: the listener raises the same `engine://peer`
//! online/offline event a live session does — and repeats "online" with
//! every round, so a panel that attached its listener late catches up.
//! Windows' firewall must let UDP in on [`PRESENCE_PORT`] for beacons to
//! arrive (the script that installs the test kit adds that rule); a
//! machine that cannot listen still sends.

use std::collections::{HashMap, HashSet};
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
/// Binding the port is retried while a previous instance of the app is
/// still letting go of it (an update relaunch).
const BIND_ATTEMPTS: usize = 20;
const BIND_RETRY: Duration = Duration::from_millis(500);
/// After any socket error that is not the idle timeout, so a persistent
/// error (or a flood of oversize datagrams) cannot spin the core.
const ERROR_BACKOFF: Duration = Duration::from_millis(100);

/// What a beacon says. Sealed; only its format is public.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Beacon {
    v: u8,
    ts_ms: u64,
    /// The machine allows being controlled (its "share this machine"
    /// setting), not that a session is live.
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
/// list, with what a beacon FROM that machine needs already hashed. No
/// `Debug` — the secret is a full-control trust grant.
struct Peer {
    code: String,
    secret: [u8; 32],
    tag: [u8; TAG_LEN],
    key: [u8; 32],
}

/// Latest-wins table of the trusted machines whose beacons were heard.
#[derive(Default)]
pub struct Presence {
    seen: Mutex<HashMap<String, Seen>>,
    /// Machines with a live session on this machine: the session says they
    /// are there, and no silent beacon contradicts it while it lasts.
    sessions: Mutex<HashSet<String>>,
    /// The machine that last asked to control this one, from the request
    /// until the host is back at rest — the request reports it online, and
    /// a request that is declined, times out or is cancelled needs that
    /// taken back.
    consent: Mutex<Option<String>>,
}

impl Presence {
    /// True while `code` is known to be there: a session with it is live on
    /// this machine (the session's word), or its beacons are fresh.
    pub fn is_online(&self, code: &str, now_ms: u64) -> bool {
        self.in_session(code) || self.fresh(code, now_ms).is_some()
    }

    /// Whether `code` allows being controlled; `None` while it is not heard.
    pub fn sharing(&self, code: &str, now_ms: u64) -> Option<bool> {
        self.fresh(code, now_ms).map(|entry| entry.sharing)
    }

    /// `code` asked to control this machine.
    pub fn consent_requested(&self, code: &str) {
        if let Ok(mut consent) = self.consent.lock() {
            *consent = Some(crate::store::normalize_machine_code(code));
        }
    }

    /// The machine that last asked to control this one — handed back once.
    pub fn take_consent(&self) -> Option<String> {
        self.consent.lock().ok()?.take()
    }

    /// A session with `code` established.
    pub fn session_started(&self, code: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.insert(crate::store::normalize_machine_code(code));
        }
    }

    /// The session with `code` ended.
    pub fn session_ended(&self, code: &str) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.remove(&crate::store::normalize_machine_code(code));
        }
    }

    /// No session is live any more — the engine that owned them was
    /// replaced. Left behind, a machine stayed "in session" for good and
    /// was never reported gone.
    pub fn sessions_ended(&self) {
        if let Ok(mut sessions) = self.sessions.lock() {
            sessions.clear();
        }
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

    fn in_session(&self, code: &str) -> bool {
        self.sessions
            .lock()
            .is_ok_and(|sessions| sessions.contains(code))
    }
}

/// The not-yet-expired entry for `code`, if any.
fn entry<'a>(seen: &'a HashMap<String, Seen>, code: &str, now_ms: u64) -> Option<&'a Seen> {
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

/// Open a beacon from a pairing's far end, whose tag and key are already
/// hashed. `None` when it is not one, malformed, not of this version, or
/// too far from our clock.
fn unpack(
    the_tag: &[u8; TAG_LEN],
    the_key: &[u8; 32],
    packet: &[u8],
    now_ms: u64,
) -> Option<Beacon> {
    if !(MIN_PACKET..=MAX_PACKET).contains(&packet.len()) || packet[..TAG_LEN] != the_tag[..] {
        return None;
    }
    let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(the_key));
    let plain = cipher
        .decrypt(
            Nonce::from_slice(&packet[TAG_LEN..TAG_LEN + NONCE_LEN]),
            Payload {
                msg: &packet[TAG_LEN + NONCE_LEN..],
                aad: the_tag,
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
    // A poisoned store lock is not a reason to stop telling the fleet this
    // machine is here (house idiom).
    let store = services
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let settings = store.settings();
    (
        Beacon {
            v: 1,
            ts_ms: crate::chat::now_ms(),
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
    let sender = me.as_bytes();
    for peer in peers {
        let mut nonce = [0u8; NONCE_LEN];
        // Fail closed: never seal under a nonce that is not random.
        if getrandom::fill(&mut nonce).is_err() {
            return;
        }
        let Some(packet) = pack(&peer.secret, sender, &beacon, &nonce) else {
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
        let Some(beacon) = unpack(&peer.tag, &peer.key, packet, now_ms) else {
            continue;
        };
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
        .map(|(code, secret)| {
            let code = crate::store::normalize_machine_code(&code);
            let sender = code.as_bytes();
            Peer {
                tag: tag(&secret, sender),
                key: key(&secret, sender),
                secret,
                code,
            }
        })
        .collect()
}

/// Tell the panel, again, who is online right now. It only ever gets
/// pushed "online" when a machine appears: a panel that attached its
/// listener after that moment (the last machine to start) would otherwise
/// show no state for the others until each left and came back.
fn retell(app: &AppHandle, peers: &[Peer]) {
    let now_ms = crate::chat::now_ms();
    let services = app.state::<crate::commands::AppServices>();
    for peer in peers {
        if services.presence.is_online(&peer.code, now_ms) {
            tell(app, &peer.code, true);
        }
    }
}

/// The machines gone silent. A machine with a live session is not
/// reported: the session says it is there, and its going is the session's
/// to report when it ends.
fn gone_silent(app: &AppHandle) -> Vec<String> {
    let services = app.state::<crate::commands::AppServices>();
    services
        .presence
        .expire(crate::chat::now_ms())
        .into_iter()
        .filter(|code| !services.presence.in_session(code))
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
            retell(&app, &peers);
            last_sent = Instant::now();
        }
        match socket.recv_from(&mut buffer) {
            Ok((len, from)) => {
                if let Some(code) = accept(&app, &buffer[..len], from, &peers) {
                    tell(&app, &code, true);
                }
            }
            // The idle tick, an oversize datagram, or a socket error.
            Err(err) => {
                if !matches!(
                    err.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
                ) {
                    std::thread::sleep(ERROR_BACKOFF);
                }
            }
        }
        for code in gone_silent(&app) {
            tell(&app, &code, false);
        }
    }
}

fn bind_listener() -> std::io::Result<UdpSocket> {
    let mut last = std::io::Error::other("port not tried");
    for attempt in 0..BIND_ATTEMPTS {
        match UdpSocket::bind(("0.0.0.0", PRESENCE_PORT)) {
            Ok(socket) => {
                socket.set_broadcast(true)?;
                socket.set_read_timeout(Some(Duration::from_secs(1)))?;
                return Ok(socket);
            }
            Err(err) => {
                last = err;
                if attempt + 1 < BIND_ATTEMPTS {
                    std::thread::sleep(BIND_RETRY);
                }
            }
        }
    }
    Err(last)
}

/// The Windows firewall rule the listener needs, by name, so it is found
/// before it is made again.
const FIREWALL_RULE: &str = "DeepMulti-Presence-In-UDP";
/// CREATE_NO_WINDOW — the check must not flash a console.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// How long the check may take: a hung one must not keep the listener
/// from its port — or this machine from announcing itself.
const FIREWALL_CHECK_TIMEOUT: Duration = Duration::from_secs(20);

/// The PowerShell that makes sure the rule is right for this program:
/// inbound UDP on the presence port, this program only, the local network
/// only, on every network profile (home networks usually count as
/// "Public", and the listener is sealed and never answers). A rule of that
/// name that points at another program, or is disabled, is corrected; a
/// BLOCK rule on this program is reported, since it wins. Locale-independent
/// cmdlets, loaded from PowerShell's own folder; the script prints
/// `present`, `added`, or what is in the way, and fails with the error.
fn firewall_rule_script(exe: &str) -> String {
    // A single quote inside a PowerShell single-quoted string is doubled.
    let exe = exe.replace('\'', "''");
    format!(
        "$ErrorActionPreference = 'Stop'; \
         Import-Module (Join-Path $PSHOME 'Modules\\NetSecurity'); \
         $exe = '{exe}'; \
         $rule = Get-NetFirewallRule -Name '{FIREWALL_RULE}' -ErrorAction SilentlyContinue; \
         if ($rule) {{ \
         if ([string](($rule | Get-NetFirewallApplicationFilter).Program) -ine $exe) {{ \
         Set-NetFirewallRule -Name '{FIREWALL_RULE}' -Program $exe }}; \
         if ([string]$rule.Enabled -ne 'True') {{ \
         Set-NetFirewallRule -Name '{FIREWALL_RULE}' -Enabled True }}; \
         'present' }} else {{ \
         New-NetFirewallRule -Name '{FIREWALL_RULE}' -DisplayName 'DeepMulti - machine presence' \
         -Direction Inbound -Action Allow -Enabled True -Profile Any -Protocol UDP \
         -LocalPort {PRESENCE_PORT} -Program $exe -RemoteAddress LocalSubnet | Out-Null; \
         $block = @(Get-NetFirewallRule -Direction Inbound -Action Block -Enabled True \
         -ErrorAction SilentlyContinue | Where-Object {{ \
         [string](($_ | Get-NetFirewallApplicationFilter).Program) -ieq $exe }} \
         | ForEach-Object {{ $_.Name }}); \
         if ($block.Count -gt 0) {{ \
         'added; a BLOCK rule for this program is in place: ' + ($block -join ', ') }} \
         else {{ 'added' }} }}"
    )
}

/// Let this machine HEAR the fleet when it can. With administrator rights
/// the rule is seen to here, before the port is bound — so Windows never
/// has to ask. Without them nothing is done: Windows asks the user itself
/// the first time the port is listened on. Nothing here may fail the app:
/// the outcome goes to the error output and to `updates.log` (an installed
/// app has no error output). PowerShell is the copy under SystemRoot,
/// never whatever a search path offers, with the module path of this
/// process dropped; the command travels encoded, so no quoting can be read
/// two ways; and the wait for it is bounded.
fn allow_through_firewall(app: &AppHandle) {
    let note = |line: String| {
        eprintln!("[presence] firewall rule {FIREWALL_RULE}: {line}");
        crate::updater::log_update(
            app,
            &format!("presence firewall rule {FIREWALL_RULE}: {line}"),
        );
    };
    if !crate::elevate::is_elevated() {
        return;
    }
    let Ok(exe) = std::env::current_exe() else {
        return;
    };
    let Some(exe) = exe.to_str() else {
        return;
    };
    let root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".to_owned());
    let powershell = format!("{root}\\System32\\WindowsPowerShell\\v1.0\\powershell.exe");
    use base64::Engine as _;
    let utf16: Vec<u8> = firewall_rule_script(exe)
        .encode_utf16()
        .flat_map(u16::to_le_bytes)
        .collect();
    let encoded = base64::engine::general_purpose::STANDARD.encode(utf16);
    use std::os::windows::process::CommandExt;
    let mut child = match std::process::Command::new(powershell)
        .args(["-NoProfile", "-NonInteractive", "-EncodedCommand", &encoded])
        .env_remove("PSModulePath")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW)
        .spawn()
    {
        Ok(child) => child,
        Err(err) => {
            note(format!("not checked: {err}"));
            return;
        }
    };
    let deadline = Instant::now() + FIREWALL_CHECK_TIMEOUT;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                break None;
            }
            Err(err) => {
                note(format!("not checked: {err}"));
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
        }
    };
    let Some(status) = status else {
        note(format!(
            "the check did not finish in {} s; going on without it",
            FIREWALL_CHECK_TIMEOUT.as_secs()
        ));
        return;
    };
    match child.wait_with_output() {
        Ok(output) if status.success() => {
            note(String::from_utf8_lossy(&output.stdout).trim().to_owned());
        }
        Ok(output) => note(format!(
            "not made: {}",
            String::from_utf8_lossy(&output.stderr)
                .lines()
                .next()
                .unwrap_or("no detail")
        )),
        Err(err) => note(format!("not read: {err}")),
    }
}

/// Start the presence thread. Silently does nothing when the port cannot be
/// bound (another program holds it): presence is a convenience, never a
/// reason to fail — nor to hold up the app's start, so the firewall rule
/// and the port are seen to on the thread itself, not here on the main one.
pub fn spawn(app: AppHandle) {
    if let Err(err) = std::thread::Builder::new()
        .name("presence".into())
        .spawn(move || {
            allow_through_firewall(&app);
            match bind_listener() {
                Ok(socket) => run(app, socket),
                Err(err) => eprintln!("[presence] not started, UDP port {PRESENCE_PORT}: {err}"),
            }
        })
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
            sharing: true,
        }
    }

    /// What the listener holds for beacons from LAPTOP under pairing A.
    fn listener(secret: &[u8], sender: &[u8]) -> ([u8; TAG_LEN], [u8; 32]) {
        (tag(secret, sender), key(secret, sender))
    }

    fn address(last: u8) -> SocketAddr {
        SocketAddr::from(([192, 168, 100, last], 40_000))
    }

    #[test]
    fn a_beacon_opens_only_for_its_pairing_and_its_sender() {
        let packet = pack(&SECRET_A, LAPTOP, &sample(1_000), &NONCE).expect("packs");
        let (tag_a, key_a) = listener(&SECRET_A, LAPTOP);
        assert_eq!(
            unpack(&tag_a, &key_a, &packet, 1_000),
            Some(sample(1_000)),
            "the paired machine reads it"
        );
        let (tag_b, key_b) = listener(&SECRET_B, LAPTOP);
        assert_eq!(
            unpack(&tag_b, &key_b, &packet, 1_000),
            None,
            "nobody else does"
        );
        // The same pairing's other end sends under another tag, so the two
        // cannot be told apart on the network as one relationship.
        let (tag_other_end, key_other_end) = listener(&SECRET_A, DESKTOP);
        assert_eq!(
            unpack(&tag_other_end, &key_other_end, &packet, 1_000),
            None,
            "not under the other end's key"
        );
        assert_ne!(tag(&SECRET_A, LAPTOP), tag(&SECRET_A, DESKTOP));
        assert_ne!(key(&SECRET_A, LAPTOP), key(&SECRET_A, DESKTOP));
        assert_eq!(&packet[..TAG_LEN], &tag(&SECRET_A, LAPTOP)[..]);
        // Nothing readable: no field name or value shows in the sealed text.
        assert!(!packet.windows(7).any(|window| window == b"sharing"));
        assert!(!packet.windows(5).any(|window| window == b"ts_ms"));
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
        let (tag_a, key_a) = listener(&SECRET_A, LAPTOP);
        let mut changed = packet.clone();
        let last = changed.len() - 1;
        changed[last] ^= 0x01;
        assert_eq!(
            unpack(&tag_a, &key_a, &changed, 1_000),
            None,
            "one bit flipped"
        );
        let mut other_tag = packet.clone();
        other_tag[0] ^= 0x01;
        assert_eq!(
            unpack(&tag_a, &key_a, &other_tag, 1_000),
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
        let (tag_a, key_a) = listener(&SECRET_A, LAPTOP);
        let fresh = pack(&SECRET_A, LAPTOP, &sample(now + CLOCK_SKEW_MS), &NONCE).expect("packs");
        assert!(
            unpack(&tag_a, &key_a, &fresh, now).is_some(),
            "just inside the window"
        );
        let late =
            pack(&SECRET_A, LAPTOP, &sample(now + CLOCK_SKEW_MS + 1), &NONCE).expect("packs");
        assert_eq!(unpack(&tag_a, &key_a, &late, now), None, "just outside it");
        let early =
            pack(&SECRET_A, LAPTOP, &sample(now - CLOCK_SKEW_MS - 1), &NONCE).expect("packs");
        assert_eq!(unpack(&tag_a, &key_a, &early, now), None, "from the past");
    }

    #[test]
    fn packets_of_the_wrong_size_or_version_are_dropped() {
        let (tag_a, key_a) = listener(&SECRET_A, LAPTOP);
        assert_eq!(
            unpack(&tag_a, &key_a, &[0u8; MIN_PACKET - 1], 1_000),
            None,
            "too short"
        );
        assert_eq!(
            unpack(&tag_a, &key_a, &[0u8; MAX_PACKET + 1], 1_000),
            None,
            "too long"
        );
        let mut old = sample(1_000);
        old.v = 2;
        let packet = pack(&SECRET_A, LAPTOP, &old, &NONCE).expect("packs");
        assert_eq!(
            unpack(&tag_a, &key_a, &packet, 1_000),
            None,
            "another version"
        );
        // Sealed text that is not a beacon.
        let cipher = Aes256Gcm::new(Key::<Aes256Gcm>::from_slice(&key_a));
        let sealed = cipher
            .encrypt(
                Nonce::from_slice(&NONCE),
                Payload {
                    msg: b"{}",
                    aad: &tag_a,
                },
            )
            .expect("seals");
        let mut packet = tag_a.to_vec();
        packet.extend_from_slice(&NONCE);
        packet.extend_from_slice(&sealed);
        assert_eq!(unpack(&tag_a, &key_a, &packet, 1_000), None);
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

        // The last beacon was at 6_000: the online time counts from there.
        let gone = 6_000 + ONLINE_FOR_MS;
        assert!(presence.expire(gone - 1).is_empty());
        assert_eq!(presence.expire(gone), vec!["a".to_owned()]);
        assert!(!presence.is_online("a", gone));
        assert_eq!(
            presence.address_of("a", gone),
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

    #[test]
    fn a_live_session_counts_as_online_until_it_ends() {
        let presence = Presence::default();
        assert!(
            !presence.is_online("11275e319b21a48c", 1_000),
            "nothing heard, no session"
        );
        presence.session_started(" 11275E319B21A48C ");
        assert!(
            presence.in_session("11275e319b21a48c"),
            "one spelling of the code"
        );
        assert!(
            presence.is_online("11275e319b21a48c", 1_000),
            "the session's word, with no beacon at all"
        );
        assert!(
            !presence.is_online("d76d546373ad6467", 1_000),
            "another machine is not affected"
        );
        presence.session_ended("11275e319b21a48c");
        assert!(!presence.is_online("11275e319b21a48c", 1_000));
        // All at once, when the engine that owned the sessions is replaced.
        presence.session_started("d76d546373ad6467");
        presence.sessions_ended();
        assert!(!presence.in_session("d76d546373ad6467"));
    }

    #[test]
    fn the_firewall_rule_is_narrow_and_right_for_this_program() {
        let script = firewall_rule_script(r"C:\Users\O'Brien\DeepMulti\DeepMulti.exe");
        assert!(
            script.starts_with(
                "$ErrorActionPreference = 'Stop'; \
                 Import-Module (Join-Path $PSHOME 'Modules\\NetSecurity'); "
            ),
            "from PowerShell's own folder: {script}"
        );
        assert!(
            script.contains("Get-NetFirewallRule -Name 'DeepMulti-Presence-In-UDP'"),
            "found by name before anything is made: {script}"
        );
        assert!(script.contains("$exe = 'C:\\Users\\O''Brien\\DeepMulti\\DeepMulti.exe';"));
        assert!(script.contains("-Protocol UDP -LocalPort 48537 "));
        assert!(script.contains("-RemoteAddress LocalSubnet"));
        assert!(
            script.contains("Get-NetFirewallApplicationFilter).Program) -ine $exe"),
            "a rule of that name for another program is corrected"
        );
        assert!(
            script.contains("-Action Block -Enabled True"),
            "a block rule on this program is reported"
        );
        assert!(
            !script.contains("O'Brien"),
            "an apostrophe in the path is doubled, never left to close the string"
        );
        assert!(!script.contains('"'), "single quotes only");
    }
}
