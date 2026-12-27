//! The account service, app side (ADR-013 P1; ADR-019; ADR-020 cut): the
//! tracker-side account system owns users and machine binding; this module
//! is the app's half. One persistent Ed25519 device identity (the
//! `machine-identity` anchor precedent: seed in the Windows Credential
//! Manager, so it survives reinstalls), the sign-in session (bearer in the
//! Credential Manager, never in settings/IPC), and a liveness heartbeat
//! that also polls the account directory and reports the machine's room.
//!
//! Wire discipline: the session bearer lives in Rust state + credstore
//! ONLY — it never crosses IPC (the ipc_surface walk asserts this).
//! Background work follows the directory/chat poller pattern: named
//! std::thread loops with a cycle counter, so a stale poller can never
//! overwrite a newer sign-in's state.
//!
//! Sign-in (ADR-019, 2026-11-29) is the way into an account: the user
//! types the account's user name + password in the window, this module proves
//! both sides to the tracker in one signed request (`/auth/device/login`:
//! the password in a body signed by the device key), and the machine joins
//! the account by itself — no pairing code, nothing on the website. The
//! password is a command argument held on the sign-in thread's stack for
//! the one request; it is never stored, logged, or put in a state.
//!
//! ADR-020 (Deeparzak): the ModelSwarm pairing-code join flow
//! (`swarm_join`/`swarm_leave`/`swarm_rekey`, the `/auth/device/complete`
//! poll and the claim handshake) was removed; the account sign-in above is
//! the only way in. The file keeps its name for this pass.

use std::io::Read as _;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest as _, Sha256};
use tauri::{AppHandle, Emitter, Manager};

use crate::credstore::SessionStore;
use modelswarm_identity::canonical_json;
use modelswarm_identity::{InstallationIdentity, SignedEnvelope, new_nonce, rfc3339_now};

/// Where the tracker lives: the site's own address. (Until 0.16.3 this was
/// the old name, `modelswarm.deepflux.space` — the same service, but it
/// resolves to another address range, and a machine on a network that cannot
/// reach it saw every model call time out.) Override for dev/tests with the
/// `DEEPFLUX_TRACKER_URL` env var (the updater's `DEEPFLUX_UPDATE_MANIFEST`
/// pattern — e.g. a loopback server; https required outside loopback, see
/// [`allow_tracker_url`]).
pub const DEFAULT_TRACKER_URL: &str = "https://remote.deepflux.space";

/// Credential-manager synthetic user for the 32-byte device seed (hex).
const SEED_USER: &str = "swarm-device-seed";
/// Credential-manager synthetic user for the tracker session (a JSON
/// [`SessionDoc`]; the bearer only ever moves between here and the
/// `x-msp-session` header).
const SESSION_USER: &str = "swarm-session";

/// Heartbeat cadence (liveness only — the tracker needs "machine is up").
/// The account-directory poll's too: one tick carries both. 0.22.0 (the
/// owner's choice for the free plan): the poll went from 30 s to 60 s, and
/// the heartbeat kept its P1 minute by riding every tick where it rode
/// every other one.
const DIRECTORY_POLL_PERIOD: Duration = Duration::from_secs(60);
/// Per-request timeout + user agent for all enrollment calls.
const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const ENROLL_UA: &str = "modelswarm-enroll";

// ---------------------------------------------------------------------------
// URL / time / hex helpers (pure, unit-tested)
// ---------------------------------------------------------------------------

/// The tracker base URL. Shared with the human-chat node (ADR-013 D4/P3):
/// `human_chat` sets `NodeConfig.hub_base` from this so the OnlyHumans hub
/// client talks to the SAME tracker (mounted at `/api/hub/*`).
pub(crate) fn tracker_url() -> String {
    let raw = std::env::var("DEEPFLUX_TRACKER_URL").unwrap_or_else(|_| DEFAULT_TRACKER_URL.into());
    if allow_tracker_url(&raw, cfg!(debug_assertions)) {
        raw
    } else {
        // Never silently downgrade to plaintext toward a non-loopback
        // host — the enrollment requests carry signed identities and the
        // session bearer. Fall back to the production tracker and say so.
        eprintln!(
            "[swarm] refusing non-https DEEPFLUX_TRACKER_URL {raw:?} — using {DEFAULT_TRACKER_URL}"
        );
        DEFAULT_TRACKER_URL.to_owned()
    }
}

/// Scheme gate for `DEEPFLUX_TRACKER_URL`: https always; http only for
/// loopback hosts (dev/test stub servers) or debug builds. Pure for unit
/// tests (`tracker_url` itself always sees this build's debug_assertions).
fn allow_tracker_url(url: &str, debug_build: bool) -> bool {
    if debug_build {
        return true;
    }
    let Some((scheme, rest)) = url.split_once("://") else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("https") {
        return true;
    }
    // Read as the HTTP client reads it, for the loopback question: to that
    // parser a backslash ends the address (as a slash does), and `@` splits
    // off user information — so `http://attacker.example\@127.0.0.1` GOES to
    // attacker.example, while a read to the next slash took "127.0.0.1" for
    // the loopback (a final security review finding, 2026-12-20). Neither
    // character is in a plain-http address this app will use.
    if rest.contains(['\\', '@']) {
        return false;
    }
    scheme.eq_ignore_ascii_case("http") && is_loopback_host(authority_host(rest))
}

/// The host portion of a URL's authority (userinfo, port, and path
/// stripped; IPv6 brackets kept so `[::1]` matches).
fn authority_host(authority_and_path: &str) -> &str {
    let authority = authority_and_path
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("");
    let without_user = authority.rsplit('@').next().unwrap_or(authority);
    if let Some(stripped) = without_user.strip_prefix('[') {
        return stripped.split(']').next().unwrap_or(stripped);
    }
    // host[:port] — the host is BEFORE the colon (a bare IPv6 literal is
    // not a valid authority without brackets).
    without_user.split(':').next().unwrap_or(without_user)
}

fn is_loopback_host(host: &str) -> bool {
    let host = host.to_ascii_lowercase();
    // A loopback ADDRESS, read as one (a security review finding,
    // 2026-12-20: `127.` followed by anything used to pass, and
    // `http://127.attacker.example` is a name, not the loopback network).
    host == "localhost"
        || host
            .parse::<std::net::Ipv4Addr>()
            .is_ok_and(|address| address.is_loopback())
        || host
            .parse::<std::net::Ipv6Addr>()
            .is_ok_and(|address| address.is_loopback())
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Lowercase hex of `bytes` (64 chars for a seed; no new dep for one call).
fn hex_lower(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        use std::fmt::Write as _;
        let _ = write!(out, "{byte:02x}");
    }
    out
}

/// Parse exactly 64 hex chars into 32 bytes (the stored seed form).
fn parse_hex32(text: &str) -> Option<[u8; 32]> {
    let text = text.trim();
    if text.len() != 64 || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    let mut seed = [0u8; 32];
    for (slot, pair) in seed.iter_mut().zip(text.as_bytes().chunks(2)) {
        let hi = (pair[0] as char).to_digit(16)?;
        let lo = (pair[1] as char).to_digit(16)?;
        *slot = (hi * 16 + lo) as u8;
    }
    Some(seed)
}

/// ADR-019 (2026-11-30): the account's key, made from the sign-in password.
/// Argon2id (64 MiB, t = 3 — the cost class onlyhumans-core stretches a room
/// word with) over a salt made from the account's canonical user name, so
/// every machine of the account derives the same key and nothing else can.
/// Made once, at sign-in, on the sign-in thread; the password is not kept.
/// The value for a (password, user name) pair must never change between app
/// versions — a change would move every account's rooms (pinned in a test).
fn account_key_for(password: &str, user_name: &str) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut salt_hash = Sha256::new();
    salt_hash.update(b"DeepMulti-account-v1|");
    salt_hash.update(user_name.as_bytes());
    let salt = salt_hash.finalize();
    let params = argon2::Params::new(65_536, 3, 1, Some(32)).expect("valid Argon2id parameters");
    let kdf = argon2::Argon2::new(argon2::Algorithm::Argon2id, argon2::Version::V0x13, params);
    let mut key = [0u8; 32];
    kdf.hash_password_into(password.as_bytes(), &salt, &mut key)
        .expect("argon2 derives 32 bytes");
    key
}

/// ADR-019 (2026-11-30): the account key of the saved session — what the
/// account's room is stretched from (`human_chat::account_room_id`). None
/// when nobody is signed in, or the session has no key; then there is no
/// room.
pub(crate) fn saved_account_key() -> Option<[u8; 32]> {
    load_session(&crate::credstore::WindowsCredStore)?
        .account_key
        .as_deref()
        .and_then(parse_hex32)
}

/// ADR-020: whether a session is saved on this machine. `None` when the
/// credential store could not say (its read failed) — which is NOT "nobody
/// is signed in": the chat's start must not be skipped for the rest of the
/// run over one failed read ([`crate::human_chat`] has no join by hand any
/// more, only the sign-in and its own retries).
pub(crate) fn session_saved() -> Option<bool> {
    crate::credstore::WindowsCredStore
        .load(SESSION_USER)
        .ok()
        .map(|blob| blob.is_some())
}

/// ADR-019 (2026-11-30): what a chat node signs with — this installation's
/// device identity and the saved session's token, read ONCE per node, so
/// that no request does credential-store I/O on the node's async runtime.
#[derive(Clone)]
pub(crate) struct NodeCredentials {
    identity: SwarmIdentity,
    session_token: String,
}

impl NodeCredentials {
    /// For the node being started; None when nobody is signed in — then the
    /// node can use no room route and no join of ours is vouched.
    pub(crate) fn node_credentials_now() -> Option<Self> {
        let identity = SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore).ok()?;
        let session_token = load_session(&crate::credstore::WindowsCredStore)?.token;
        Some(Self {
            identity,
            session_token,
        })
    }

    /// The headers the hub's room routes want (pin deviation #8): the same
    /// device signature and session every account request carries, so the hub
    /// answers a room only to a machine the tracker has in it. The path is the
    /// URL path and the body the exact bytes sent; called for every request,
    /// each with its own timestamp and nonce.
    pub(crate) fn room_headers(
        &self,
        method: &str,
        path: &str,
        body: &[u8],
    ) -> Result<Vec<(String, String)>, String> {
        let body = String::from_utf8_lossy(body);
        let auth = msp1_authorization(&self.identity.identity, method, path, &body)?;
        Ok(vec![
            ("authorization".to_owned(), auth),
            ("x-msp-session".to_owned(), self.session_token.clone()),
        ])
    }

    /// This node's word for a join (pin deviation #9): the account device's
    /// signature over exactly that join — its room, this node, its nonce.
    pub(crate) fn join_voucher(
        &self,
        room_id_hex: &str,
        guest_id: &str,
        nonce: &[u8; 16],
    ) -> onlyhumans_core::rooms::JoinVoucher {
        use onlyhumans_core::crypto::base64_encode;
        let message = onlyhumans_core::rooms::join_voucher_message(
            room_id_hex,
            guest_id,
            &base64_encode(nonce),
        );
        onlyhumans_core::rooms::JoinVoucher {
            device_pub_key_b64: base64_encode(&self.identity.identity.public_key_bytes()),
            sig_b64: base64_encode(&self.identity.identity.sign_raw(&message).to_bytes()),
        }
    }
}

/// ADR-019 (2026-11-30): one heartbeat that names `room_id`, from the
/// calling thread, for the chat to start on: the hub answers a room only to
/// a machine the tracker has in it, and the tracker takes at most ten room
/// moves an hour — so the room is reported before the node starts. The
/// account key the node will run under must still be the saved one (a sign-in
/// to another account must not slip in between): then
/// [`RoomReport::Changed`], and no node — as when the tracker says the
/// session or binding is gone ([`room_report_of`]). A tracker that could
/// not be asked is [`RoomReport::Unknown`] (said on the log). The
/// heartbeat loop goes on as before; a repeat costs nothing.
pub(crate) fn report_room(app: &AppHandle, room_id: &str, account_key: &[u8; 32]) -> RoomReport {
    // One read: the key and the token come from the same saved session, so a
    // sign-in or a sign-out cannot slip in between two reads.
    let Some(session) = load_session(&crate::credstore::WindowsCredStore) else {
        return RoomReport::Changed;
    };
    if session.account_key.as_deref().and_then(parse_hex32) != Some(*account_key) {
        return RoomReport::Changed;
    }
    let Ok(identity) = SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore) else {
        return RoomReport::Unknown;
    };
    let signaling = {
        let services = app.state::<crate::commands::AppServices>();
        let store = services.store.lock().expect("store");
        let settings = store.settings();
        (
            settings.host_sharing.then(|| settings.device_id.clone()),
            crate::commands::display_name(settings).to_owned(),
        )
    };
    match TrackerClient::new().heartbeat_reply(
        &identity,
        &session.token,
        signaling.0.as_deref(),
        &signaling.1,
        RoomField::Id(room_id),
    ) {
        Ok(reply) => room_report_of(reply),
        Err(reason) => {
            eprintln!("[chat] the room could not be reported yet: {reason}");
            RoomReport::Unknown
        }
    }
}

/// The heartbeat's answer as the chat needs it. The tracker's own word that
/// the session or binding is gone counts as the account having changed: the
/// heartbeat loop signs the machine out, and no node starts meanwhile.
fn room_report_of(reply: HeartbeatReply) -> RoomReport {
    if reply.machine_gone {
        return RoomReport::Changed;
    }
    match reply.room_accepted {
        Some(true) => RoomReport::Taken,
        Some(false) => RoomReport::NotTaken,
        None => RoomReport::Unknown,
    }
}

/// What [`report_room`] learned about a room before a chat node starts on it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum RoomReport {
    /// The tracker took the room.
    Taken,
    /// The tracker left the move for later (ten room moves an hour): the
    /// chat waits for it.
    NotTaken,
    /// The tracker does not say (one before the limit) — or could not be
    /// asked. The node starts: it cannot reach the hub either while the
    /// tracker is away, and finds it again by itself when it is back.
    Unknown,
    /// The account changed under the join: no node under the old key.
    Changed,
}

/// Days from 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil` — the standard compact civil-calendar algorithm).
fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400; // [0, 399]
    let mp = (i64::from(month) + 9) % 12; // Mar=0 … Feb=11
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + doe - 719_468
}

/// Parse the tracker's ISO timestamps into Unix epoch milliseconds.
///
/// The tracker contract is frozen on `Date.prototype.toISOString` output
/// (`2026-11-19T12:34:56.789Z` — always UTC, `Z`, optional milliseconds);
/// only that canonical shape is accepted, fail-closed like the rest of the
/// enrollment path. Cross-checked against the identity crate's RFC 3339
/// parser in tests.
fn parse_iso_ms(ts: &str) -> Option<u64> {
    let bytes = ts.as_bytes();
    let millis = match bytes.len() {
        20 => 0u64,
        24 if bytes[19] == b'.' => ts.get(20..23)?.parse::<u64>().ok()?,
        _ => return None,
    };
    if bytes[4] != b'-'
        || bytes[7] != b'-'
        || bytes[10] != b'T'
        || bytes[13] != b':'
        || bytes[16] != b':'
        || bytes[bytes.len() - 1] != b'Z'
    {
        return None;
    }
    let year: i64 = ts.get(0..4)?.parse().ok()?;
    let month: u32 = ts.get(5..7)?.parse().ok()?;
    let day: u32 = ts.get(8..10)?.parse().ok()?;
    let hour: u64 = ts.get(11..13)?.parse().ok()?;
    let minute: u64 = ts.get(14..16)?.parse().ok()?;
    let second: u64 = ts.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 59
    {
        return None;
    }
    let days = days_from_civil(year, month, day);
    let secs = days * 86_400 + (hour * 3600 + minute * 60 + second) as i64;
    u64::try_from(secs).ok().map(|s| s * 1000 + millis)
}

// ---------------------------------------------------------------------------
// MSP1 Authorization header (byte-exact tracker mirror)
// ---------------------------------------------------------------------------

/// Build the `Authorization: MSP1 <base64url(canonical envelope JSON)>`
/// header exactly as the tracker's `encodeAuthorization` does: sign the
/// canonical payload via [`SignedEnvelope`], serialize the FULL envelope
/// (signature included, camelCase wire names), canonicalize (sorted keys,
/// compact), and base64url WITHOUT padding (Node's `base64url`).
fn msp1_authorization(
    identity: &InstallationIdentity,
    method: &str,
    path: &str,
    body: &str,
) -> Result<String, String> {
    let digest = format!("sha256:{}", hex_lower(&Sha256::digest(body.as_bytes())));
    let envelope = SignedEnvelope::sign(identity, method, path, rfc3339_now(), new_nonce(), digest);
    let value = serde_json::to_value(&envelope)
        .map_err(|e| format!("swarm enroll: envelope serialization: {e}"))?;
    let canonical = canonical_json(&value)
        .ok_or_else(|| "swarm enroll: canonical JSON rejected the envelope".to_owned())?;
    Ok(format!(
        "MSP1 {}",
        URL_SAFE_NO_PAD.encode(canonical.as_bytes())
    ))
}

// ---------------------------------------------------------------------------
// Device identity + session (Credential Manager; secrets never cross IPC)
// ---------------------------------------------------------------------------

/// This installation's swarm identity: a 32-byte Ed25519 seed loaded from
/// (or minted into) the Credential Manager, wrapped in the identity
/// crate's [`InstallationIdentity`]. Survives reinstalls like the
/// `machine-identity` anchor.
#[derive(Clone)]
pub struct SwarmIdentity {
    identity: InstallationIdentity,
}

impl SwarmIdentity {
    pub fn load_or_create(creds: &dyn SessionStore) -> Result<Self, String> {
        if let Ok(Some(stored)) = creds.load(SEED_USER)
            && let Some(seed) = parse_hex32(&stored)
        {
            return Ok(Self {
                identity: InstallationIdentity::from_bytes(&seed),
            });
        }
        // Missing or malformed: mint a fresh seed and persist it (the next
        // load — including after a reinstall — restores the same identity).
        let fresh = InstallationIdentity::generate();
        creds
            .save(SEED_USER, &hex_lower(&fresh.to_bytes()))
            .map_err(|e| format!("swarm identity: {e}"))?;
        Ok(Self { identity: fresh })
    }

    /// base58(SHA-256(pubkey)) — the enrollment wire identity.
    pub fn installation_id(&self) -> String {
        self.identity.installation_id()
    }

    /// The public key, base58 — the `/auth/device/start` `pubKey` field.
    pub fn pub_key_b58(&self) -> String {
        self.identity.pub_key_b58()
    }
}

/// The tracker session mirror stored under [`SESSION_USER`]. `Debug`
/// redacts the bearer (invariant-6 discipline — it is a secret).
#[derive(Clone, Serialize, Deserialize, PartialEq)]
struct SessionDoc {
    v: u8,
    token: String,
    expires_at_ms: u64,
    /// The account this session signed into (ADR-019), so a restart
    /// restores it without a request. Absent on a session that came from
    /// the pairing-code flow.
    #[serde(default)]
    account: Option<AccountDto>,
    /// ADR-019 (2026-11-30): this account's key, made on this machine from
    /// the sign-in password ([`account_key_for`]) — the base key every room
    /// word is stretched with, so a word opens a room only inside its
    /// account. Hex. It is kept with the session because the password itself
    /// is never stored; it is never sent anywhere and never put in a state.
    /// Absent on a session that came from the pairing-code flow, and on one
    /// saved by a build before this field (that session is asked to sign in
    /// again, once).
    #[serde(default)]
    account_key: Option<String>,
}

impl core::fmt::Debug for SessionDoc {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("SessionDoc")
            .field("v", &self.v)
            .field("token", &"<redacted>")
            .field("expires_at_ms", &self.expires_at_ms)
            .field("account", &self.account)
            .field(
                "account_key",
                &self.account_key.as_ref().map(|_| "<redacted>"),
            )
            .finish()
    }
}

fn save_session(creds: &dyn SessionStore, doc: &SessionDoc) -> Result<(), String> {
    let blob = serde_json::to_string(doc).map_err(|e| format!("swarm session: {e}"))?;
    creds
        .save(SESSION_USER, &blob)
        .map_err(|e| format!("swarm session: {e}"))
}

fn load_session(creds: &dyn SessionStore) -> Option<SessionDoc> {
    let blob = creds.load(SESSION_USER).ok().flatten()?;
    // A corrupt blob is dead data: clear it so the state can never pin to
    // a session nobody can read back.
    match serde_json::from_str(&blob) {
        Ok(doc) => Some(doc),
        Err(_) => {
            let _ = creds.clear(SESSION_USER);
            None
        }
    }
}

fn clear_session(creds: &dyn SessionStore) {
    let _ = creds.clear(SESSION_USER);
}

/// ADR-019 (2026-11-30): the token of a session that must still be ended on
/// the account server — one that was ended here while the server could not
/// take it — kept until the server has taken it. A bare name under the
/// session's target prefix, like [`SESSION_USER`].
const SESSION_LOGOUT_PENDING: &str = "swarm-logout-pending";

fn save_pending_logout(creds: &dyn SessionStore, token: &str) {
    if let Err(reason) = creds.save(SESSION_LOGOUT_PENDING, token) {
        eprintln!("[swarm] the sign-out that waits could not be noted: {reason}");
    }
}

fn pending_logout(creds: &dyn SessionStore) -> Option<String> {
    creds
        .load(SESSION_LOGOUT_PENDING)
        .ok()
        .flatten()
        .filter(|token| !token.is_empty())
}

/// Whether the account server's answer to a sign-out ended that session for
/// good: any 2xx, or its own word that it knows neither the session (401)
/// nor the machine (404) any more. Everything else says nothing about the
/// session, which may still be live: 429, a 5xx, another 4xx (a clock that
/// is off, a nonce it saw), a redirect — and no answer at all.
fn logout_ended(answer: &Result<u16, String>) -> bool {
    matches!(answer, Ok(status) if (200..300).contains(status) || matches!(status, 401 | 404))
}

/// End the session `token` on the account server, or keep it to be ended
/// later: when the answer did not end it for good ([`logout_ended`]) the
/// token is saved and tried again by itself ([`finish_pending_logout`]) —
/// at the next start, and at every heartbeat once the machine is signed in.
/// Returns whether it ended now. Every sign-out goes through here (the sites
/// by [`sign_out_or_keep`]): a session the server never heard the end of
/// stays live there, its machine listed in its room and trusted, until it
/// expires (found in review).
fn end_session_or_keep(creds: &dyn SessionStore, token: &str, answer: Result<u16, String>) -> bool {
    if logout_ended(&answer) {
        return true;
    }
    match &answer {
        Ok(status) => eprintln!(
            "[swarm] sign-out: the account server answered {status} — it waits until the server takes it"
        ),
        Err(reason) => eprintln!(
            "[swarm] sign-out did not reach the server: {reason} — it waits until the server does"
        ),
    }
    save_pending_logout(creds, token);
    false
}

/// What every sign-out site calls: [`end_session_or_keep`], and the retries
/// begin whenever a token is kept (the heartbeat's own tries and the start
/// do not need the thread).
fn sign_out_or_keep(creds: &dyn SessionStore, token: &str, answer: Result<u16, String>) -> bool {
    let ended = end_session_or_keep(creds, token, answer);
    if !ended {
        spawn_pending_logout_retries();
    }
    ended
}

/// Whether a thread is trying the sign-out that waits (one at a time).
static PENDING_LOGOUT_RETRIES: AtomicBool = AtomicBool::new(false);
/// One try of the waiting sign-out at a time: the retry thread and a
/// heartbeat must not both read the entry and each clear it.
static PENDING_LOGOUT_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// Try the sign-out that waits now and, while it still waits, once a minute
/// for half an hour — a machine that is signed out has no heartbeat to try
/// it. Started at a start that finds one waiting, and whenever a sign-out is
/// kept. One such thread at a time; after it gives up the next start,
/// sign-out or sign-in's heartbeat tries again.
fn spawn_pending_logout_retries() {
    if PENDING_LOGOUT_RETRIES.swap(true, Ordering::SeqCst) {
        return;
    }
    std::thread::spawn(|| {
        for _ in 0..30 {
            if finish_pending_logout() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_secs(60));
        }
        PENDING_LOGOUT_RETRIES.store(false, Ordering::SeqCst);
    });
}

/// End a waiting session on the account server ([`settle_pending_logout`]
/// with this installation's identity). Returns whether nothing is waiting
/// any more.
fn finish_pending_logout() -> bool {
    let creds = &crate::credstore::WindowsCredStore;
    settle_pending_logout(creds, |token| {
        SwarmIdentity::load_or_create(creds)
            .map_err(|reason| format!("no device identity: {reason}"))
            .and_then(|identity| TrackerClient::new().device_logout(&identity, token))
    })
}

/// The rule of a waiting sign-out: the entry goes once the account server
/// ended the session for good ([`logout_ended`]); any other answer keeps it
/// for the next try. Returns whether nothing is waiting any more.
fn settle_pending_logout(
    creds: &dyn SessionStore,
    end: impl FnOnce(&str) -> Result<u16, String>,
) -> bool {
    // One at a time, and: the entry goes only if it is still THIS token — a
    // sign-out during the call may have kept a newer one, which waits on.
    let _one_at_a_time = PENDING_LOGOUT_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let Some(token) = pending_logout(creds) else {
        return true;
    };
    if !end_session_or_keep(creds, &token, end(&token)) {
        return false;
    }
    if pending_logout(creds).as_deref() == Some(token.as_str()) {
        let _ = creds.clear(SESSION_LOGOUT_PENDING);
    }
    eprintln!("[swarm] the sign-out that waited is ended on the account server");
    pending_logout(creds).is_none()
}

// ---------------------------------------------------------------------------
// UI state (serde DTO, no secrets — walked by the ipc_surface test)
// ---------------------------------------------------------------------------

/// The account this machine is signed into, as the tracker reported it at
/// sign-in. No secrets (walked by the ipc_surface test).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AccountDto {
    pub user_name: String,
    pub display_name: String,
}

/// Swarm membership state for the webview, emitted on `swarm://state` and
/// returned by `swarm_status`. Field names deliberately avoid the IPC
/// surface's forbidden substrings; the deviceCode and session bearer are
/// structurally absent (Rust state + credstore only).
#[derive(Debug, Clone, Serialize, PartialEq)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum SwarmState {
    /// Not signed in. The window shows the sign-in screen and nothing
    /// else until it succeeds (ADR-019: the app opens after the sign-in).
    NotJoined,
    /// A sign-in (or account creation + sign-in) request is in flight.
    SigningIn,
    /// This computer is active under ANOTHER account; `owner` is the
    /// tracker's masked name for it. Signing in again with "move" answers
    /// it; the window asks first.
    ConfirmMove {
        owner: String,
    },
    Joined {
        installation_id: String,
        session_expires_at_ms: u64,
        /// None for a session that came from the pairing-code flow.
        account: Option<AccountDto>,
    },
    /// The binding or session is gone server-side (revoked on the
    /// dashboard, or the session expired) — the sign-in screen returns
    /// with the reason.
    NeedsRejoin {
        reason: String,
    },
    Failed {
        reason: String,
    },
}

/// Managed state + lifecycle flags for the sign-in/heartbeat threads.
pub struct SwarmService {
    state: Mutex<SwarmState>,
    /// The tracker-side sign-out still in flight, if any (ADR-019). A
    /// sign-in waits for it: the tracker's logout is unconditional, and one
    /// that lands after a fresh sign-in would revoke the new binding
    /// (security review, N5).
    sign_out: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// ADR-019: the heartbeat loop's wake-up for a tick at once (the
    /// chat identity said or gone) — the latest cycle's sender.
    room_wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Monotonic lifecycle counter: every begin (join / startup restore /
    /// cancel / leave) bumps it, and poller/heartbeat state writes are
    /// only applied while the cycle they were spawned for is still
    /// current — a stale thread can never clobber a newer cycle's state.
    cycle: AtomicU64,
    /// ADR-026: the account server said (`updateOrders` in the directory)
    /// that it keeps update orders — so the two heartbeat fields that belong
    /// to them may be said. A server from before them never hears them: its
    /// strict schema would refuse the whole heartbeat.
    pub update_fields: AtomicBool,
}

impl Default for SwarmService {
    fn default() -> Self {
        Self {
            state: Mutex::new(SwarmState::NotJoined),
            sign_out: Mutex::new(None),
            room_wake: Mutex::new(None),
            cycle: AtomicU64::new(0),
            update_fields: AtomicBool::new(false),
        }
    }
}

impl SwarmService {
    /// Begin a new lifecycle (a sign-in attempt or the startup restore).
    /// Returns the cycle token every later state write must carry.
    fn begin_cycle(&self) -> u64 {
        self.cycle.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// Apply `next` only while `cycle` is still current. Returns the new
    /// DTO for the caller to emit, or `None` when the cycle went stale
    /// (a stale thread must not clobber a newer cycle's state).
    fn try_apply(&self, cycle: u64, next: SwarmState) -> Option<SwarmState> {
        let mut guard = self.state.lock().expect("swarm state");
        if self.cycle.load(Ordering::SeqCst) != cycle {
            return None;
        }
        *guard = next;
        Some(guard.clone())
    }

    /// Cycle currency under the state lock — cancel/leave bump the cycle
    /// while holding the same lock, so a `true` here + a later
    /// [`Self::try_apply`] can only be split by an interleaved bump,
    /// which the caller's compensating clear covers.
    fn cycle_current(&self, cycle: u64) -> bool {
        let _guard = self.state.lock().expect("swarm state");
        self.cycle.load(Ordering::SeqCst) == cycle
    }

    pub fn current(&self) -> SwarmState {
        self.state.lock().expect("swarm state").clone()
    }
}

/// Apply + emit, cycle-guarded: the emit happens outside the state lock.
fn apply_state(app: &AppHandle, cycle: u64, next: SwarmState) -> bool {
    let dto = app
        .state::<crate::commands::AppServices>()
        .swarm
        .try_apply(cycle, next);
    match dto {
        Some(dto) => {
            let _ = app.emit(crate::commands::events::SWARM, dto);
            true
        }
        None => false,
    }
}

// ---------------------------------------------------------------------------
// Pure decisions (watchdog style — unit-tested with synthetic clocks)
// ---------------------------------------------------------------------------

/// Decision of one heartbeat tick. `http_status` is `None` on a transport
/// error (offline / timeout) — one bad network tick never drops a healthy
/// membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum HeartbeatDecision {
    /// 200 — stay Joined.
    Keep,
    /// 401/404 — the session or the machine binding is gone server-side.
    NeedsRejoin,
    /// Transport error or an unexpected status — keep the session and
    /// retry on the next tick.
    Retry,
    /// The session window is over locally — the tracker's renewals
    /// (ADR-046) stopped reaching this machine, or none ever came.
    Expired,
}

fn heartbeat_decision(
    http_status: Option<u16>,
    session_expires_at_ms: u64,
    now_ms: u64,
) -> HeartbeatDecision {
    if now_ms >= session_expires_at_ms {
        return HeartbeatDecision::Expired;
    }
    match http_status {
        Some(200..=299) => HeartbeatDecision::Keep,
        Some(401) | Some(404) => HeartbeatDecision::NeedsRejoin,
        _ => HeartbeatDecision::Retry,
    }
}

// ---------------------------------------------------------------------------
// Sign-in (ADR-019): the account server's answers — pure, unit-tested
// ---------------------------------------------------------------------------

/// What the tracker answered to one sign-in. `SignedIn` carries the new
/// session bearer — `Debug` redacts it (invariant-6 discipline).
#[derive(Clone, PartialEq, Eq)]
enum LoginOutcome {
    SignedIn {
        token: String,
        expires_at_ms: u64,
        account: AccountDto,
    },
    /// 401 invalid_credentials — the same answer for a wrong password and
    /// an unknown user name, so the window can say only that.
    BadCredentials,
    /// 409 already_bound: this computer is active under another account.
    /// `owner` is the masked name from the message, when it reads as one.
    AlreadyBound { owner: Option<String> },
    /// 429 — too many attempts; a minute later it works again.
    Busy,
    /// The request did not reach the server.
    Offline(String),
    /// Anything else: repeating the request cannot change the answer.
    Denied(String),
}

impl core::fmt::Debug for LoginOutcome {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::SignedIn {
                token: _,
                expires_at_ms,
                account,
            } => f
                .debug_struct("SignedIn")
                .field("token", &"<redacted>")
                .field("expires_at_ms", expires_at_ms)
                .field("account", account)
                .finish(),
            Self::BadCredentials => f.write_str("BadCredentials"),
            Self::AlreadyBound { owner } => f.debug_tuple("AlreadyBound").field(owner).finish(),
            Self::Busy => f.write_str("Busy"),
            Self::Offline(reason) => f.debug_tuple("Offline").field(reason).finish(),
            Self::Denied(reason) => f.debug_tuple("Denied").field(reason).finish(),
        }
    }
}

/// The `{error:{code,message}}` of a tracker error body: its code and
/// message (empty when absent).
fn tracker_error(body: &str) -> (Option<String>, String) {
    let value = serde_json::from_str::<serde_json::Value>(body).ok();
    let error = value.as_ref().and_then(|v| v.get("error"));
    (
        error
            .and_then(|e| e.get("code"))
            .and_then(|c| c.as_str())
            .map(str::to_owned),
        error
            .and_then(|e| e.get("message"))
            .and_then(|m| m.as_str())
            .unwrap_or_default()
            .to_owned(),
    )
}

/// The masked user name inside an already_bound message — "device is already
/// bound to another account (a***)" — or None when the message carries
/// nothing that reads as one (the window then names no account).
fn masked_owner(message: &str) -> Option<String> {
    let open = message.rfind('(')?;
    let close = message.rfind(')')?;
    if close <= open {
        return None;
    }
    let inner = &message[open + 1..close];
    let reads_as_masked =
        inner.contains("***") && inner.len() <= 64 && inner.bytes().all(|b| b.is_ascii_graphic());
    reads_as_masked.then(|| inner.to_owned())
}

/// Classify a sign-in error answer (the tracker answers non-200 with
/// `{error:{code,message,retryable}}`).
fn login_outcome(status: u16, body: &str) -> LoginOutcome {
    let (code, message) = tracker_error(body);
    match (status, code.as_deref()) {
        (401, Some("invalid_credentials")) => LoginOutcome::BadCredentials,
        (409, Some("already_bound")) => LoginOutcome::AlreadyBound {
            owner: masked_owner(&message),
        },
        (429, _) => LoginOutcome::Busy,
        // THIS machine's clock is off — repeating the request cannot fix it.
        (400, Some("stale_timestamp")) => LoginOutcome::Denied(
            "This PC's clock is off, so the account server rejected the sign-in as too old — sync your computer's time and try again."
                .to_owned(),
        ),
        (_, Some(code)) => LoginOutcome::Denied(format!(
            "The account server refused the sign-in ({}).",
            shown_code(code)
        )),
        (_, None) => LoginOutcome::Denied(format!(
            "The account server answered HTTP {status} to the sign-in."
        )),
    }
}

/// Parse a 200 sign-in body: `{token, expiresAt, account:{userName,
/// displayName}}` (ADR-046).
fn parse_login_reply(body: &str) -> Result<(String, u64, AccountDto), String> {
    let value: serde_json::Value =
        serde_json::from_str(body).map_err(|e| format!("swarm sign-in: bad reply: {e}"))?;
    let token = value
        .get("token")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or("swarm sign-in: reply missing token")?;
    let expires_at_ms = parse_iso_ms(
        value
            .get("expiresAt")
            .and_then(|v| v.as_str())
            .ok_or("swarm sign-in: reply missing expiresAt")?,
    )
    .ok_or("swarm sign-in: reply expiresAt is not an ISO timestamp")?;
    let account = value
        .get("account")
        .ok_or("swarm sign-in: reply missing account")?;
    let user_name = account
        .get("userName")
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .ok_or("swarm sign-in: reply missing account user name")?;
    let display_name = account
        .get("displayName")
        .and_then(|v| v.as_str())
        .unwrap_or_default();
    Ok((
        token.to_owned(),
        expires_at_ms,
        AccountDto {
            user_name: user_name.to_owned(),
            display_name: display_name.to_owned(),
        },
    ))
}

/// What the tracker answered to an account creation.
#[derive(Clone, PartialEq, Eq, Debug)]
enum SignupOutcome {
    Created,
    /// 409 name_taken — an account with that user name exists; sign in instead.
    Taken,
    /// 403 signup_closed — the server does not take new accounts.
    Closed,
    /// 429.
    Busy,
    Offline(String),
    /// Anything else (400: the user name, a password that breaks the
    /// account's rule, or the name did not pass).
    Denied(String),
}

/// The least characters a NEW account's password has (ADR-021). The rule's
/// other two parts — not the user name, and hard to guess — need the
/// estimator the window and the server share (lib/password-policy.ts); this
/// bound is checked here so a short one gets a plain message at once.
const NEW_PASSWORD_MIN: usize = 12;
/// The most a server message may be to be shown as the reason (characters).
const SHOWN_SERVER_MESSAGE_MAX: usize = 200;

fn signup_outcome(status: u16, body: &str) -> SignupOutcome {
    let (code, message) = tracker_error(body);
    match (status, code.as_deref()) {
        (409, Some("name_taken")) => SignupOutcome::Taken,
        (403, Some("signup_closed")) => SignupOutcome::Closed,
        (429, _) => SignupOutcome::Busy,
        (400, _) => SignupOutcome::Denied(signup_refusal(&message)),
        (_, Some(code)) => SignupOutcome::Denied(format!(
            "The account server refused the sign-up ({}).",
            shown_code(code)
        )),
        (_, None) => SignupOutcome::Denied(format!(
            "The account server answered HTTP {status} to the sign-up."
        )),
    }
}

/// What a 400 to a sign-up says to the person: the server's own sentence
/// when it is one a person can act on (ADR-021: the password rule's —
/// "That password is easy to guess…"), and otherwise the bounds named here.
/// The server's schema line is redacted by design ("body failed schema
/// validation (N issue(s))") and tells a person nothing. One line of plain
/// text at most, and nothing that is not the server's to say: a message
/// with a control character, or a long one, falls back to the bounds.
fn signup_refusal(server_message: &str) -> String {
    const BOUNDS: &str = "The account was not created — check the user name (3 to 32 letters, digits or . _ -), the password (at \
                          least 12 characters, hard to guess — three or four unrelated words work) and the name.";
    const SCHEMA_LINE: &str = "failed schema validation";
    match shown_message(server_message) {
        Some(message) if !message.contains(SCHEMA_LINE) => message.to_owned(),
        _ => BOUNDS.to_owned(),
    }
}

/// A server's own text as it may be shown to the person, or `None` when it
/// may not: nothing when it is empty, longer than
/// [`SHOWN_SERVER_MESSAGE_MAX`] characters, or carries a control character
/// or a format one — a bidi override, a zero-width space, text in tag
/// characters — which shows nothing or turns the sentence around
/// (`chat::is_invisible_char`, as `agent::plain_text` reads it). The same
/// bound on every path a server's text reaches the window — a server that
/// is hostile or impersonated can put anything in the field (a security
/// review finding, 2026-12-20).
fn shown_message(server_message: &str) -> Option<&str> {
    let showable = !server_message.is_empty()
        && server_message.chars().count() <= SHOWN_SERVER_MESSAGE_MAX
        && !server_message.chars().any(crate::chat::is_invisible_char);
    showable.then_some(server_message)
}

/// A tracker error CODE as it may be shown: lower-case letters, digits and
/// underscores, at most 32 characters — the shape every code the tracker
/// writes has. Anything else reads as no code at all ([`shown_message`]'s
/// reason).
fn shown_code(code: &str) -> &str {
    const NO_CODE: &str = "no code";
    let plain = !code.is_empty()
        && code.len() <= 32
        && code
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_');
    if plain { code } else { NO_CODE }
}

// ---------------------------------------------------------------------------
// Tracker client (thin; schannel TLS via the crate::http connector, and
// redirects DISABLED — the MSP1 Authorization header must never be
// re-sent cross-host by a 3xx)
// ---------------------------------------------------------------------------

/// A chat identity as the account server takes it (its heartbeat schema):
/// a libp2p Ed25519 peer id — `12D3KooW` and 44 base58 characters (no 0,
/// O, I, l).
fn is_chat_peer_id(value: &str) -> bool {
    value.len() == 52
        && value.starts_with("12D3KooW")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// Its proof: an Ed25519 signature as base64 — 88 characters ending in `==`.
pub(crate) fn is_chat_peer_proof(value: &str) -> bool {
    value.len() == 88
        && value.ends_with("==")
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/' | b'='))
}

/// 0.22.0: a BROWSER's proof as the directory carries it (tracker migration
/// 0018): an Ed25519 signature, URL-safe base64 without padding — 86
/// characters. Another alphabet than a machine's chat proof, and one is
/// never taken for the other.
fn is_browser_proof(value: &str) -> bool {
    value.len() == 86
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// An id of a room as the account server writes one: 32 lowercase hex.
fn is_room_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone)]
struct TrackerClient {
    base: String,
    agent: ureq::Agent,
    /// ADR-019 step 3: this machine's chat identity and its proof, said in
    /// each heartbeat while the chat node is up.
    chat_identity: Option<(String, String)>,
    /// 2026-12-20: this machine's name, said in the heartbeat while the
    /// account server has not been told it (the tracker's `label`).
    name: Option<String>,
    /// ADR-026: say the app's version, and this machine's word on its
    /// update order — only once the account server said it keeps them.
    update_fields: bool,
    report: Option<crate::updater::OrderReport>,
}

impl TrackerClient {
    /// ADR-026: say the two update fields in every heartbeat (the server
    /// said it keeps orders), with this word when there is one waiting.
    fn with_update_fields(mut self, report: Option<crate::updater::OrderReport>) -> Self {
        self.update_fields = true;
        self.report = report;
        self
    }
    /// Say this chat identity, with its proof, in every heartbeat.
    fn with_chat_identity(mut self, peer: Option<String>, proof: Option<String>) -> Self {
        self.chat_identity = match (peer, proof) {
            (Some(peer), Some(proof)) if is_chat_peer_id(&peer) && is_chat_peer_proof(&proof) => {
                Some((peer, proof))
            }
            _ => None,
        };
        self
    }

    /// Say this name in the heartbeat — it is SET on the account server,
    /// where every machine's list reads it.
    fn with_name(mut self, name: Option<String>) -> Self {
        self.name = name;
        self
    }

    fn new() -> Self {
        Self {
            base: tracker_url().trim_end_matches('/').to_owned(),
            chat_identity: None,
            name: None,
            update_fields: false,
            report: None,
            // The workspace's pinned agent (`crate::http::https_agent_pinned`):
            // schannel TLS, and no redirect ever followed — a 3xx must
            // surface as an error, never be followed with the MSP1
            // Authorization header re-sent to another host.
            agent: crate::http::https_agent_pinned(HTTP_TIMEOUT, ENROLL_UA),
        }
    }

    /// POST /api/v1/auth/device/start — plain JSON (unsigned; the
    /// "enroll" rate bucket on the server). Introduces this machine's key
    /// to the tracker (the sign-in envelope is verified against the key
    /// registered here). ADR-020: the reply's deviceCode/userCode/expiry
    /// belonged to the pairing-code join — the sign-in needs only the
    /// success/failure.
    fn device_start(&self, identity: &SwarmIdentity) -> Result<(), String> {
        let body = canonical_json(&json!({
            "installationId": identity.installation_id(),
            "pubKey": identity.pub_key_b58(),
        }))
        .ok_or_else(|| "swarm enroll: canonical body".to_owned())?;
        let url = format!("{}/api/v1/auth/device/start", self.base);
        let resp = self
            .agent
            .post(&url)
            .set("content-type", "application/json")
            .send_string(&body)
            .map_err(|e| format!("swarm enroll: {e}"))?;
        if resp.status() != 200 {
            return Err(format!("swarm enroll: HTTP {}", resp.status()));
        }
        Ok(())
    }

    /// POST /api/v1/auth/device/login (ADR-019 / tracker ADR-046) —
    /// MSP1-signed (no session yet): the
    /// account's user name + password ride in a body signed by the device key,
    /// and the tracker binds this installation to the account in the same
    /// request. `move_other` is the user's confirmed answer to an
    /// [`LoginOutcome::AlreadyBound`].
    fn device_login(
        &self,
        identity: &SwarmIdentity,
        user_name: &str,
        password: &str,
        move_other: bool,
    ) -> LoginOutcome {
        const LOGIN_PATH: &str = "/api/v1/auth/device/login";
        let mut fields = json!({ "userName": user_name, "password": password });
        if move_other {
            fields["move"] = json!(true);
        }
        let Some(body) = canonical_json(&fields) else {
            return LoginOutcome::Denied("swarm sign-in: canonical body".to_owned());
        };
        let Ok(auth) = msp1_authorization(&identity.identity, "POST", LOGIN_PATH, &body) else {
            return LoginOutcome::Denied("swarm sign-in: could not sign the request".to_owned());
        };
        match self
            .agent
            .post(&format!("{}{LOGIN_PATH}", self.base))
            .set("content-type", "application/json")
            .set("authorization", &auth)
            .send_string(&body)
        {
            Ok(resp) => match parse_login_reply(&read_reply_body(resp)) {
                Ok((token, expires_at_ms, account)) => LoginOutcome::SignedIn {
                    token,
                    expires_at_ms,
                    account,
                },
                Err(reason) => LoginOutcome::Denied(reason),
            },
            Err(ureq::Error::Status(status, resp)) => login_outcome(status, &read_error_body(resp)),
            // Transport errors carry no body: the password is not in them.
            Err(e) => LoginOutcome::Offline(e.to_string()),
        }
    }

    /// POST /api/v1/account/signup — plain JSON (the website route takes no
    /// envelope). The cookie it sets is dropped; the sign-in that follows
    /// carries the same credentials.
    fn device_signup(&self, user_name: &str, password: &str, display_name: &str) -> SignupOutcome {
        const SIGNUP_PATH: &str = "/api/v1/account/signup";
        let Some(body) = canonical_json(&json!({
            "userName": user_name,
            "password": password,
            "displayName": display_name,
        })) else {
            return SignupOutcome::Denied("swarm sign-up: canonical body".to_owned());
        };
        match self
            .agent
            .post(&format!("{}{SIGNUP_PATH}", self.base))
            .set("content-type", "application/json")
            .send_string(&body)
        {
            Ok(_) => SignupOutcome::Created,
            Err(ureq::Error::Status(status, resp)) => {
                signup_outcome(status, &read_error_body(resp))
            }
            Err(e) => SignupOutcome::Offline(e.to_string()),
        }
    }

    /// POST /api/v1/auth/device/logout — MSP1-signed + `x-msp-session`: the
    /// tracker revokes this installation's binding and ends the session.
    /// Returns the HTTP status (200 = left the account; 401 = the session
    /// was already dead, which leaves the same end state).
    fn device_logout(&self, identity: &SwarmIdentity, session_token: &str) -> Result<u16, String> {
        const LOGOUT_PATH: &str = "/api/v1/auth/device/logout";
        let body = canonical_json(&json!({}))
            .ok_or_else(|| "swarm sign-out: canonical body".to_owned())?;
        let auth = msp1_authorization(&identity.identity, "POST", LOGOUT_PATH, &body)?;
        match self
            .agent
            .post(&format!("{}{LOGOUT_PATH}", self.base))
            .set("content-type", "application/json")
            .set("authorization", &auth)
            .set("x-msp-session", session_token)
            .send_string(&body)
        {
            Ok(_) => Ok(200),
            Err(ureq::Error::Status(status, _)) => Ok(status),
            Err(e) => Err(format!("swarm sign-out: {e}")),
        }
    }

    /// POST /api/v1/account/machines/{installationId}/heartbeat —
    /// MSP1-signed + `x-msp-session`; body carries the P2 contact info
    /// (migration 0011): the signaling mailbox id (present-means-set —
    /// `Some` maps/shares it, `None` clears it for sharing-off machines)
    /// and the display name (fills an unnamed machine's label once);
    /// ADR-019: the room as [`RoomField`] says.
    /// Returns the HTTP status (200 = alive; 401/404 = session/binding
    /// gone) and, on 200, the session expiry the tracker just moved ahead
    /// (tracker ADR-046: an account machine stays signed in while it
    /// heartbeats; a tracker without it answers no expiry).
    fn heartbeat_reply(
        &self,
        identity: &SwarmIdentity,
        session_token: &str,
        signaling_device_id: Option<&str>,
        display_name: &str,
        room: RoomField<'_>,
    ) -> Result<HeartbeatReply, String> {
        let path = format!(
            "/api/v1/account/machines/{}/heartbeat",
            identity.installation_id()
        );
        let mut fields = json!({
            "signalingDeviceId": signaling_device_id,
            "displayName": display_name,
        });
        // ADR-019: the room this machine is in — only its id, never the
        // word. `null` means "in no room", so a machine that left its room
        // is dropped from the others' lists at once.
        match room {
            RoomField::Id(id) => fields["roomId"] = json!(id),
            RoomField::NoRoom => fields["roomId"] = serde_json::Value::Null,
            RoomField::Unreported => {}
        }
        // ADR-019 step 3: the identity of this machine's chat node, with its
        // proof, so the machines of the room can talk to this machine's
        // agent. Said in EVERY heartbeat while the node is up: one that does
        // not say it clears it on the account server.
        if let Some((peer, proof)) = &self.chat_identity {
            fields["chatPeerId"] = json!(peer);
            fields["chatPeerProof"] = json!(proof);
        }
        // 2026-12-20: this machine's own name, while the account server has
        // not been told it — every machine's list reads the name there.
        if let Some(name) = &self.name {
            fields["label"] = json!(name);
        }
        // ADR-026: the app's version, and — when one is waiting — this
        // machine's word on its update order. Only to a server that said
        // it keeps them ([`SwarmService::update_fields`]). The version is
        // said only while it is one as the server counts them (a build
        // whose version string it would refuse must not have every
        // heartbeat refused).
        if self.update_fields {
            if is_app_version(env!("CARGO_PKG_VERSION")) {
                fields["appVersion"] = json!(env!("CARGO_PKG_VERSION"));
            }
            if let Some(report) = &self.report {
                let mut word = json!({ "state": report.state });
                if let Some(note) = &report.note {
                    word["note"] = json!(note);
                }
                if let Some(order) = report.order {
                    word["order"] = json!(order);
                }
                fields["update"] = word;
            }
        }
        let body =
            canonical_json(&fields).ok_or_else(|| "swarm heartbeat: canonical body".to_owned())?;
        let auth = msp1_authorization(&identity.identity, "POST", &path, &body)?;
        match self
            .agent
            .post(&format!("{}{path}", self.base))
            .set("content-type", "application/json")
            .set("authorization", &auth)
            .set("x-msp-session", session_token)
            .send_string(&body)
        {
            Ok(resp) => {
                let text = read_reply_body(resp);
                let body = serde_json::from_str::<serde_json::Value>(&text).ok();
                let session_expires_at_ms = body.as_ref().and_then(|value| {
                    value
                        .get("sessionExpiresAt")
                        .and_then(|v| v.as_str())
                        .and_then(parse_iso_ms)
                });
                let room_accepted = body
                    .as_ref()
                    .and_then(|value| value.get("roomAccepted"))
                    .and_then(serde_json::Value::as_bool);
                Ok(HeartbeatReply {
                    status: 200,
                    session_expires_at_ms,
                    machine_gone: false,
                    room_refused: false,
                    room_accepted,
                })
            }
            Err(ureq::Error::Status(status, resp)) => {
                let (code, _) = tracker_error(&read_error_body(resp));
                let machine_gone = matches!(
                    (status, code.as_deref()),
                    (401, Some("unauthorized")) | (404, Some("unknown_machine"))
                );
                // ADR-019: 400 invalid_body is the tracker's strict schema
                // refusing the body — for a heartbeat that named the room,
                // the tracker has no rooms.
                let room_refused = matches!((status, code.as_deref()), (400, Some("invalid_body")));
                Ok(HeartbeatReply {
                    status,
                    session_expires_at_ms: None,
                    machine_gone,
                    room_refused,
                    room_accepted: None,
                })
            }
            Err(e) => Err(format!("swarm heartbeat: {e}")),
        }
    }

    /// GET /api/v1/account/directory — the account's machines, machine-
    /// signed like the heartbeat (empty-body digest). `Err(Some(status))`
    /// is an HTTP answer the poller may act on (401/404 = auth death →
    /// the cache must fail closed); `Err(None)` is a transport blip (keep
    /// the last snapshot).
    fn account_directory(
        &self,
        identity: &SwarmIdentity,
        session_token: &str,
    ) -> Result<DirectoryRead, Option<u16>> {
        let path = "/api/v1/account/directory";
        let auth = msp1_authorization(&identity.identity, "GET", path, "").map_err(|e| {
            eprintln!("swarm directory: {e}");
            None
        })?;
        let resp = self
            .agent
            .get(&format!("{}{path}", self.base))
            .set("authorization", &auth)
            .set("x-msp-session", session_token)
            .call();
        let resp = match resp {
            Ok(resp) if resp.status() == 200 => resp,
            Ok(resp) => return Err(Some(resp.status())),
            Err(ureq::Error::Status(status, _)) => return Err(Some(status)),
            Err(e) => {
                eprintln!("swarm directory: {e}");
                return Err(None);
            }
        };
        let value: serde_json::Value = match resp.into_json() {
            Ok(value) => value,
            Err(e) => {
                eprintln!("swarm directory: bad reply: {e}");
                return Err(None); // transient — the poller keeps the snapshot
            }
        };
        let Some(rows) = value.get("machines").and_then(|m| m.as_array()) else {
            eprintln!("swarm directory: reply missing machines");
            return Err(None);
        };
        let mut machines = Vec::with_capacity(rows.len());
        for row in rows {
            let Some(installation_id) = row
                .get("installationId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
            else {
                eprintln!("swarm directory: row missing installationId");
                return Err(None);
            };
            let installation_id = installation_id.to_owned();
            let label = row
                .get("label")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            let last_seen_at_ms = row
                .get("lastSeenAt")
                .and_then(|v| v.as_str())
                .and_then(parse_iso_ms);
            let signaling_device_id = row
                .get("signalingDeviceId")
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned);
            let room_id = row
                .get("roomId")
                .and_then(|v| v.as_str())
                .map(str::to_owned);
            // ADR-019 step 3: the machine's chat identity and its proof,
            // when both look like what they are.
            let (chat_peer_id, chat_peer_proof) = match (
                row.get("chatPeerId").and_then(|v| v.as_str()),
                row.get("chatPeerProof").and_then(|v| v.as_str()),
            ) {
                (Some(peer), Some(proof)) if is_chat_peer_id(peer) && is_chat_peer_proof(proof) => {
                    (Some(peer.to_owned()), Some(proof.to_owned()))
                }
                _ => (None, None),
            };
            // ADR-026: the machine's app version, and the last update order
            // for it — each read only when it is what it should be.
            let app_version = row
                .get("appVersion")
                .and_then(|v| v.as_str())
                .filter(|v| is_app_version(v))
                .map(str::to_owned);
            let update_order = row.get("updateOrder").and_then(read_update_order);
            machines.push(crate::account_directory::AccountMachineDto {
                installation_id,
                label,
                last_seen_at_ms,
                signaling_device_id,
                is_self: false,
                room_id,
                chat_peer_id,
                chat_peer_proof,
                app_version,
                update_order,
            });
        }
        // ADR-026: the server's word that it keeps update orders — the two
        // heartbeat fields that belong to them are said while it says so.
        let update_orders = value.get("updateOrders").and_then(|v| v.as_bool()) == Some(true);
        // 0.22.0: the account's browsers. The server says with
        // `browsersReadable: false` that it could not read its list — a
        // second query, which must never take the directory down. That is
        // not "every browser signed out": the poller keeps the list it had.
        // Anything else replaces it — `true`, or no key at all on a server
        // from before the browsers, whose list is empty.
        let browsers = match value.get("browsersReadable").and_then(|v| v.as_bool()) {
            Some(false) => None,
            _ => match value.get("browsers") {
                None => Some(Vec::new()),
                Some(serde_json::Value::Array(rows)) => {
                    Some(rows.iter().filter_map(read_browser).collect())
                }
                // Called readable, and not a list: no answer to replace a
                // list by — it is kept, as an unreadable one is.
                Some(_) => {
                    eprintln!("swarm directory: browsers is not a list");
                    None
                }
            },
        };
        Ok(DirectoryRead {
            machines,
            update_orders,
            browsers,
        })
    }
}

/// 2026-12-20: does this machine owe the account server its name? Any name
/// the server has not been told is — never, or since a rename: a typed one,
/// or the computer's own once a typed one was cleared. It is said in the
/// heartbeats until the directory reads it there. (A file from before the
/// flag with a BLANK setting owes nothing — [`crate::store::LocalStore::load`]
/// marks it told: another name on the server was set on the website.) A name
/// longer than the server's rule has room for is not owed: its limit counts
/// UTF-16 units, and no retry would land it.
pub(crate) fn name_owed(told: bool, name: &str) -> bool {
    !told && name.encode_utf16().count() <= 64
}

/// 2026-12-20: does this directory read say the account server holds this
/// machine's name — the moment nothing of it is owed any more, so the
/// heartbeats stop saying it? A row with no name says nothing; a name that
/// differs while one is owed has not landed yet (or the tracker is from
/// before the field).
fn name_taken(owed: bool, name: &str, server: Option<&str>) -> bool {
    match server {
        Some(server) => !owed || server == name,
        None => false,
    }
}

/// 2026-12-20: the name this machine goes by where the others read it —
/// the account server's word for it, as the chat's join takes it, else its
/// own.
pub(crate) fn shown_name(local: &str, server: Option<&str>) -> String {
    server
        .and_then(crate::commands::wire_safe_name)
        .unwrap_or_else(|| local.to_owned())
}

/// 2026-12-20: the account server holds this machine's name — remember it,
/// so the heartbeats stop saying it. Only while the name is still the one
/// the tick read: a rename saved meanwhile is owed, not told.
fn name_told(app: &AppHandle, name: &str) {
    let services = app.state::<crate::commands::AppServices>();
    let mut store = services.store.lock().expect("store");
    if store.settings().name_told || crate::commands::display_name(store.settings()) != name {
        return;
    }
    let mut next = store.settings().clone();
    next.name_told = true;
    if let Err(reason) = store.update_settings(next) {
        eprintln!("[swarm] the name flag could not be saved: {reason}");
    }
}

/// The heartbeats to try until one is taken (2026-12-20: one list for the
/// three fields a tracker can be from before). Each says less than the one
/// before it — first the name, then the chat identity, then the room — and
/// a tracker's schema is strict: one field it does not know refuses the
/// WHOLE heartbeat. `(chat identity, name, room)`; a field that was not to
/// be said is not tried at all. The last one is the bare heartbeat.
fn heartbeat_attempts(say_chat: bool, say_name: bool, say_room: bool) -> Vec<(bool, bool, bool)> {
    let mut tries = vec![(say_chat, say_name, say_room)];
    if say_name {
        tries.push((say_chat, false, say_room));
    }
    if say_chat {
        tries.push((false, false, say_room));
    }
    if say_room {
        tries.push((false, false, false));
    }
    tries
}

/// Read off the try that was taken (2026-12-20): which of the said fields
/// the tracker is from before — `(name, chat identity, room)`. The room's
/// drop comes last and takes the chat identity with it, so the chat identity
/// is known to be the refused one only while the room was still said.
fn fields_refused(said: (bool, bool, bool), taken: (bool, bool, bool)) -> (bool, bool, bool) {
    (
        said.1 && !taken.1,
        said.0 && !taken.0 && taken.2 == said.2,
        said.2 && !taken.2,
    )
}

/// Read an error response's body, bounded — the tracker's error JSON is
/// well under 1 KiB; a huge error body is not ours (and never trusted
/// beyond the `error.code` string [`complete_outcome`] looks at).
fn read_error_body(resp: ureq::Response) -> String {
    let mut text = String::new();
    let _ = resp.into_reader().take(4096).read_to_string(&mut text);
    text
}

/// Read a success response's body, bounded — a sign-in or heartbeat reply
/// is a few hundred bytes; a huge body is not ours.
fn read_reply_body(resp: ureq::Response) -> String {
    let mut text = String::new();
    let _ = resp.into_reader().take(16_384).read_to_string(&mut text);
    text
}

/// What the heartbeat says about this machine's room (ADR-019): the room's
/// id, `null` for "in no room", or no key at all for a server that refused
/// it (it has no rooms, so the machines are not grouped there).
#[derive(Clone, Copy)]
enum RoomField<'a> {
    Id(&'a str),
    NoRoom,
    Unreported,
}

/// One read of the account's machines ([`TrackerClient::account_directory`]).
struct DirectoryRead {
    machines: Vec<crate::account_directory::AccountMachineDto>,
    /// ADR-026: the account server said it keeps update orders.
    update_orders: bool,
    /// 0.22.0: the account's browsers — `None` when the server said it
    /// could not read its list (`browsersReadable: false`), and the poller
    /// keeps the one it had. `Some`, even empty, is a real answer: a list
    /// that was read, or no key at all on a server from before them.
    browsers: Option<Vec<crate::account_directory::AccountBrowserDto>>,
}

/// 0.22.0: a browser in a directory row, read only while it is one — every
/// field what it should be — or None: a bad row is skipped, for the
/// machines list is worth more than any browser, and a browser is never
/// dropped for what it is not. The row's `publicKeyB64` is not read at all:
/// the peer id names the key, and the proof is checked against that
/// ([`crate::account_directory::browser_owns`]). The one field that may be
/// missing is the moment the website last saw the tab (a row written by
/// hand has none); its name is taken as the wire takes a name
/// ([`crate::commands::wire_safe_name`]).
fn read_browser(row: &serde_json::Value) -> Option<crate::account_directory::AccountBrowserDto> {
    let text = |key: &str| row.get(key).and_then(|v| v.as_str());
    let peer = text("peerId").filter(|peer| is_chat_peer_id(peer))?;
    let name = crate::commands::wire_safe_name(text("name").unwrap_or_default())?;
    let room_id = text("roomId")
        .filter(|room| is_room_id(room))
        .map(str::to_owned);
    let proof_ts_ms = row.get("proofTsMs").and_then(|v| v.as_u64());
    let proof_sig_b64 = text("proofSigB64")
        .filter(|sig| is_browser_proof(sig))
        .map(str::to_owned);
    // Without its room and its whole proof a row could never be anybody's:
    // not a row.
    (room_id.is_some() && proof_ts_ms.is_some() && proof_sig_b64.is_some()).then_some(
        crate::account_directory::AccountBrowserDto {
            peer: peer.to_owned(),
            name,
            seen_at_ms: row.get("seenAtMs").and_then(|v| v.as_u64()),
            room_id,
            proof_ts_ms,
            proof_sig_b64,
        },
    )
}

/// An app version as the apps name theirs (ADR-026): two to four numbers,
/// each one to five digits. Anything else is not one.
pub(crate) fn is_app_version(text: &str) -> bool {
    let parts: Vec<&str> = text.split('.').collect();
    (2..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            !part.is_empty() && part.len() <= 5 && part.bytes().all(|b| b.is_ascii_digit())
        })
}

/// What a machine may say of an update order (ADR-026).
const UPDATE_STATES: [&str; 6] = [
    "taken",
    "downloading",
    "installing",
    "done",
    "failed",
    "current",
];

/// ADR-026: the update order in a directory row, read only while it is one
/// — every field what it should be. An order that is not (no moment it was
/// made, no machine that made it) is None: nothing waits. A row is never
/// dropped for its order — the machines list is worth more than an order.
fn read_update_order(
    value: &serde_json::Value,
) -> Option<crate::account_directory::MachineUpdateOrderDto> {
    if value.is_null() {
        return None;
    }
    let text = |key: &str| value.get(key).and_then(|v| v.as_str());
    let ordered_at_ms = text("orderedAt").and_then(parse_iso_ms)?;
    // The machine that made it, as every machine is named to the server.
    let ordered_by = text("orderedBy")
        .filter(|s| is_account_machine_id(s))?
        .to_owned();
    // Taken is read the safe way round: a "takenAt" that is there and reads
    // as nothing is still taken (the moment is only shown) — an order is
    // never acted on twice for a clock that could not be read.
    let taken_at_ms = match value.get("takenAt") {
        None | Some(serde_json::Value::Null) => None,
        Some(_) => Some(text("takenAt").and_then(parse_iso_ms).unwrap_or(0)),
    };
    Some(crate::account_directory::MachineUpdateOrderDto {
        ordered_at_ms,
        ordered_by,
        version: text("version")
            .filter(|v| is_app_version(v))
            .map(str::to_owned),
        taken_at_ms,
        state: text("state")
            .filter(|s| UPDATE_STATES.contains(s))
            .map(str::to_owned),
        // That machine's own text: shown as text, and never longer than this.
        note: text("note").map(|n| n.chars().take(200).collect()),
        reported_at_ms: text("reportedAt").and_then(parse_iso_ms),
    })
}

/// The heartbeat's answer ([`TrackerClient::heartbeat_reply`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HeartbeatReply {
    status: u16,
    /// None when the tracker predates ADR-046 or the reply carried none.
    session_expires_at_ms: Option<u64>,
    /// The tracker's OWN answer that this machine's session or binding is
    /// gone — 401 unauthorized or 404 unknown_machine in its JSON — as
    /// opposed to a bare 401/404 from something else on the way (a proxy,
    /// a tracker without the route).
    machine_gone: bool,
    /// ADR-019: the tracker's strict schema refused the body (400
    /// `invalid_body`) — for a heartbeat that named the room, the tracker
    /// has no rooms. Another 400 (a stale timestamp) is not that.
    room_refused: bool,
    /// ADR-019 (2026-11-30): whether the tracker took the room this
    /// heartbeat named. It takes at most ten room moves per machine an
    /// hour; one more is left for later. None when the heartbeat named no
    /// room, and on a tracker that does not say.
    room_accepted: Option<bool>,
}

/// ADR-019: how many ticks the heartbeat goes out WITHOUT the room field
/// after the tracker refused it, before it is tried again — a tracker
/// rolled back and then forward must not leave the machines ungrouped
/// until a restart. Ten minutes' worth: twenty ticks while a tick was
/// thirty seconds, ten now that it is a minute (0.22.0).
const ROOM_RETRY_TICKS: u32 = 10;

/// What the window is told about a room move the tracker did not take yet
/// (ADR-019, 2026-11-30): the account server takes at most ten room moves per
/// machine an hour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RoomMoveNotice {
    None,
    /// The tracker left this move for later: said once per word.
    Deferred,
    /// A move that waited is taken: said once, because it changes who this
    /// machine is with.
    Taken,
}

/// The sentence for a move that waits. True about the machine group: until
/// the tracker takes the move, the machine is still where the tracker has
/// it — its previous room, or none after a sign-in or a leave (its chat
/// waits with it).
const ROOM_MOVE_DEFERRED_TEXT: &str = "The account server takes this room change a little later — room changes are limited to ten an hour. Until then it keeps this machine where it was (its previous room, or none).";
const ROOM_MOVE_TAKEN_TEXT: &str = "The room change is through now.";

/// The notice for one heartbeat's answer: `accepted` is the tracker's word on
/// the room that heartbeat named (None: it named none, or the tracker does
/// not say), `deferred` whether the window is already waiting on a move.
fn room_move_notice(accepted: Option<bool>, deferred: bool) -> RoomMoveNotice {
    match (accepted, deferred) {
        (Some(false), false) => RoomMoveNotice::Deferred,
        (Some(true), true) => RoomMoveNotice::Taken,
        _ => RoomMoveNotice::None,
    }
}

/// How far ahead the tracker's session expiry must be before the stored
/// copy is rewritten: the heartbeat moves it thirty days ahead every time,
/// so this is about one rewrite a day, not one a minute.
const SESSION_REFRESH_MS: u64 = 24 * 60 * 60 * 1000;

/// Whether a sign-out decided by the heartbeat ends the trust made in the
/// account too ([`forget_account_trust`]): the tracker itself said the
/// session or the binding is gone, or the local session window is over. A
/// bare 401/404 from something else on the way signs out as well but
/// forgets nothing — it may be a server that lacks the route, not a
/// revocation.
fn heartbeat_ends_trust(decision: HeartbeatDecision, machine_gone: bool) -> bool {
    match decision {
        HeartbeatDecision::Expired => true,
        HeartbeatDecision::NeedsRejoin => machine_gone,
        HeartbeatDecision::Keep | HeartbeatDecision::Retry => false,
    }
}

// ---------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------

type CmdResult<T> = Result<T, String>;

/// Current swarm state (pull; the `swarm://state` push mirrors it).
#[tauri::command]
pub fn swarm_status(app: AppHandle) -> CmdResult<SwarmState> {
    Ok(app.state::<crate::commands::AppServices>().swarm.current())
}

// ---------------------------------------------------------------------------
// Sign-in / sign-out (ADR-019)
// ---------------------------------------------------------------------------

/// The account server's own bound on a user name, checked here so the
/// window gets a plain message instead of a tracker 400: 3 to 32
/// characters — letters, digits, `.`, `_`, `-` — starting and ending with a
/// letter or digit. Lower-cased like the server does ("Alice" and "alice"
/// are one account). The server has the final word.
fn check_user_name(user_name: &str) -> Result<String, String> {
    let user_name = user_name.trim();
    let count = user_name.chars().count();
    let reads_as_user_name = (3..=32).contains(&count)
        && user_name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && user_name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && user_name.ends_with(|c: char| c.is_ascii_alphanumeric());
    if reads_as_user_name {
        Ok(user_name.to_ascii_lowercase())
    } else {
        Err("Enter a user name of 3 to 32 characters: letters, digits, . _ -".to_owned())
    }
}

/// The account server's password bound: 1..=128 characters to sign in, and
/// at least [`NEW_PASSWORD_MIN`] to create an account. Whether a new one is
/// hard to guess is the server's judgment alone (ADR-021).
fn check_password(password: &str, minimum: usize) -> Result<(), String> {
    let count = password.chars().count();
    if (minimum..=128).contains(&count) {
        Ok(())
    } else if minimum > 1 {
        Err(format!("Use a password of {minimum} to 128 characters."))
    } else {
        Err("Enter the password.".to_owned())
    }
}

/// ADR-021: a new account's password must not contain its user name — as
/// written, with the name's non-alphanumerics taken out ("igor.c" also bars
/// "IgorC-…"), or that written backwards ("ecila" is still "alice"; so is
/// "igor.c" turned around as it is written, "c.rogi"), each in any letter
/// case and only when it has three characters or more. The server checks
/// the same forms (`lib/password-policy.ts` of the tracker); this is the
/// plain message at once, without a round trip. Whether a password is hard
/// to guess is the server's judgment alone ([`signup_refusal`] shows its
/// sentence) — the estimator is not in this app.
fn check_password_name(password: &str, user_name: &str) -> Result<(), String> {
    const NAME_IN_PASSWORD: &str = "The password must not contain your user name.";
    let folded = password.to_lowercase();
    if name_forms(user_name).any(|form| folded.contains(&form)) {
        Err(NAME_IN_PASSWORD.to_owned())
    } else {
        Ok(())
    }
}

/// The lower-case forms of a user name a password may not contain: the
/// trimmed name; the same with everything that is not a letter or a digit
/// taken out; the name turned around as it is written; and that stripped one
/// reversed. A form under three characters matches too much to be worth
/// refusing ("ab" is in "habit") and is left out.
fn name_forms(user_name: &str) -> impl Iterator<Item = String> {
    let name = user_name.trim().to_lowercase();
    let bare: String = name.chars().filter(|c| c.is_alphanumeric()).collect();
    [
        name.clone(),
        bare.clone(),
        name.chars().rev().collect(),
        bare.chars().rev().collect(),
    ]
    .into_iter()
    .filter(|form| form.chars().count() >= 3)
    .fold(Vec::new(), |mut forms, form| {
        if !forms.contains(&form) {
            forms.push(form);
        }
        forms
    })
    .into_iter()
}

/// Sign in to an account: this machine joins it by itself. The command
/// checks the fields, shows `SigningIn`, and hands the work to the sign-in
/// thread — it does NO network I/O (a sync command runs on the WebView
/// dispatch thread). Failures arrive later as `Failed` states.
/// `move_other` is the user's confirmed answer to a `ConfirmMove` state:
/// take this computer out of the account it is in.
#[tauri::command]
pub fn account_login(
    app: AppHandle,
    user_name: String,
    password: String,
    move_other: bool,
) -> CmdResult<()> {
    let user_name = check_user_name(&user_name)?;
    check_password(&password, 1)?;
    let cycle = {
        let services = app.state::<crate::commands::AppServices>();
        services.swarm.begin_cycle()
    };
    spawn_sign_in(app, cycle, user_name, password, None, move_other)
}

/// Create an account and sign into it. One thread: the sign-up request,
/// then the same sign-in as [`account_login`].
#[tauri::command]
pub fn account_signup(
    app: AppHandle,
    user_name: String,
    password: String,
    display_name: String,
) -> CmdResult<()> {
    let user_name = check_user_name(&user_name)?;
    check_password(&password, NEW_PASSWORD_MIN)?;
    check_password_name(&password, &user_name)?;
    let display_name = display_name.trim();
    if display_name.is_empty() || display_name.chars().count() > 64 {
        return Err("Enter a name (up to 64 characters).".to_owned());
    }
    let cycle = {
        let services = app.state::<crate::commands::AppServices>();
        services.swarm.begin_cycle()
    };
    spawn_sign_in(
        app,
        cycle,
        user_name,
        password,
        Some(display_name.to_owned()),
        false,
    )
}

/// Sign out: this computer leaves its account — locally at once (the
/// window returns to the sign-in screen, the trust made in the account is
/// forgotten), and best effort on the tracker, where the binding is
/// revoked and the session ended. If that request is lost the dashboard's
/// revoke is the fallback, and the session dies by its own expiry.
#[tauri::command]
pub fn account_logout(app: AppHandle) -> CmdResult<()> {
    let dto = {
        let services = app.state::<crate::commands::AppServices>();
        let swarm = &services.swarm;
        let mut guard = swarm.state.lock().expect("swarm state");
        swarm.cycle.fetch_add(1, Ordering::SeqCst);
        *guard = SwarmState::NotJoined;
        guard.clone()
    };
    // Credstore I/O and file changes after the state lock drops. The token
    // is read before it is cleared — only to end it on the tracker.
    let session = load_session(&crate::credstore::WindowsCredStore);
    clear_session(&crate::credstore::WindowsCredStore);
    let forgotten = forget_account_trust(&app);
    eprintln!("[swarm] signed out ({forgotten} pairings forgotten)");
    app.state::<crate::commands::AppServices>()
        .account_directory
        .clear();
    // 0.22.0: the browsers the account listed go with it — none of their
    // evictions waits behind for the next account's chat.
    browsers_reach_the_node(&app);
    // ADR-026: the update order came from the account this machine is
    // leaving — nothing more is done for it.
    app.state::<crate::commands::AppServices>()
        .update
        .order_let_go(&app, "this computer left the account");
    let _ = app.emit(crate::commands::events::SWARM, dto);
    if let Some(session) = session {
        match SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore) {
            Ok(identity) => {
                let worker = std::thread::Builder::new()
                    .name("swarm-sign-out".into())
                    .spawn(move || {
                        // Not taken for good (offline, "later"): kept, and ended
                        // by itself at the next start or heartbeat.
                        sign_out_or_keep(
                            &crate::credstore::WindowsCredStore,
                            &session.token,
                            TrackerClient::new().device_logout(&identity, &session.token),
                        );
                    });
                // Kept, so the next sign-in waits for this request (N5).
                if let Ok(worker) = worker {
                    *app.state::<crate::commands::AppServices>()
                        .swarm
                        .sign_out
                        .lock()
                        .expect("swarm sign-out") = Some(worker);
                }
            }
            Err(reason) => eprintln!("[swarm] sign-out: no device identity: {reason}"),
        }
    }
    Ok(())
}

/// ADR-026: order an update for another machine of the account — the
/// person's press on that machine's row. The signed request runs off the
/// UI thread, and a refusal comes back in plain words.
#[tauri::command]
pub async fn account_order_update(target: String) -> CmdResult<()> {
    tauri::async_runtime::spawn_blocking(move || order_update(&target))
        .await
        .map_err(|e| format!("the order did not finish: {e}"))?
}

/// 0.21.0: take another computer off this account — the person's press on
/// that machine's row. The signed request runs off the UI thread, and a
/// refusal comes back in plain words.
#[tauri::command]
pub async fn account_remove_machine(target: String) -> CmdResult<()> {
    tauri::async_runtime::spawn_blocking(move || remove_machine(&target))
        .await
        .map_err(|e| format!("the removal did not finish: {e}"))?
}

/// Leaving an account ends the trust made in it: account machines pair
/// with each other silently (ADR-019), so a pairing here means "this
/// machine was in their account". Every pairing is forgotten in one write
/// — the secret is shared, so this cuts both directions — with a pairing
/// event per machine (the window re-reads its list), and a sign-in makes
/// them again with the new account's machines. Returns how many there were.
fn forget_account_trust(app: &AppHandle) -> usize {
    // ADR-019 (2026-11-30): the room is the account's — its chat ends with
    // the account. A sign-in starts it again.
    crate::human_chat::suspend_room(app);
    let codes: Vec<String> = crate::chat::pairings(app)
        .into_iter()
        .map(|pairing| pairing.code)
        .collect();
    let count = crate::chat::forget_all_pairings(app);
    for code in &codes {
        let _ = app.emit(
            crate::commands::events::PAIRING,
            Some(json!({ "device_id": code, "paired": false })),
        );
    }
    count
}

/// Wait for a sign-out still in flight before this machine signs in again
/// (the tracker's logout is unconditional — see [`SwarmService::sign_out`]).
fn wait_for_sign_out(app: &AppHandle) {
    let pending = app
        .state::<crate::commands::AppServices>()
        .swarm
        .sign_out
        .lock()
        .expect("swarm sign-out")
        .take();
    if let Some(worker) = pending {
        let _ = worker.join();
    }
}

// ---------------------------------------------------------------------------
// The agent's model call and search: the account server's proxy (ADR-020)
// ---------------------------------------------------------------------------

/// ADR-020: the assistant's one model call — the account server's proxy,
/// signed like every account request (MSP1 device signature + session).
/// `body_json` MUST be the EXACT string sent over the wire (the signature's
/// digest is over it): `{messages, tools, max_tokens}` — no model, key or
/// provider URL; the server injects those and its strict schema rejects
/// them from the client. On 2xx the upstream completion JSON passes
/// through (`choices[0].message` is the app's read). Runs on the assistant
/// worker thread — never on the UI thread (55 s, the server's cap).
pub fn agent_completions(body_json: &str) -> Result<serde_json::Value, String> {
    const PATH: &str = "/api/v1/account/agent/completions";
    agent_post(
        PATH,
        body_json,
        "agent model call",
        Duration::from_secs(55),
        None,
        agent_completion_error,
    )
}

/// The most that is read of a search's reply — 1 MiB, as the page search's
/// body was capped. Twenty results of bounded text are a few tens of KiB; a
/// reply past it is cut short, and does not parse.
const SEARCH_REPLY_CAP: u64 = 1024 * 1024;

/// The assistant's web search — the account server's search, the owner's key
/// never on a machine — signed like the model call ([`agent_completions`]).
/// `body_json` MUST be the EXACT string sent over the wire, for the same
/// reason: `{query, max_results}`. On 2xx the search's JSON passes through
/// (`results`; `agent::web::results_text` is the app's read of it). Blocks
/// for up to 35 s — never on the UI thread.
pub fn agent_search(body_json: &str) -> Result<serde_json::Value, String> {
    const PATH: &str = "/api/v1/account/agent/search";
    // 35 s, 5 past the server's own ceiling of 30 s: this clock starts
    // first, and at 30 the model read the client's timeout where the
    // server's own 502 says what became of the call.
    agent_post(
        PATH,
        body_json,
        "agent search",
        Duration::from_secs(35),
        Some(SEARCH_REPLY_CAP),
        agent_search_error,
    )
}

/// ADR-026: order an update for another machine of this account — the
/// person's press on that machine's row (`POST
/// /api/v1/account/machines/<machine>/update`). The account server checks
/// that both machines are the same account's; the machine that takes the
/// order then runs what its own person's two presses run (the manifest,
/// the download, the size and hash check, the install) — the order itself
/// carries nothing that runs. `target` is that machine's installation id,
/// checked here before any of it goes in a path. Blocks for up to 10 s —
/// never on the UI thread.
pub fn order_update(target: &str) -> Result<(), String> {
    // The body names no version: the machine updates to what the site's
    // manifest names. It is the exact string sent (the digest is over it).
    agent_post(
        &order_path(target)?,
        "{}",
        "update order",
        Duration::from_secs(10),
        Some(ORDER_REPLY_CAP),
        order_refusal,
    )
    .map(|_| ())
}

/// 0.21.0: take another computer off this account — the person's press on
/// that machine's row (`POST /api/v1/account/machines/<machine>/remove`).
/// Built exactly like [`order_update`]: the same signing, the same ten
/// seconds, the same reply cap. The account server checks that both
/// machines are the same account's; nothing that runs is carried. `target`
/// is that machine's installation id, checked here before any of it goes
/// in a path. Blocks for up to 10 s — never on the UI thread.
pub fn remove_machine(target: &str) -> Result<(), String> {
    // The body names nothing: it is the exact string sent (the digest is
    // over it).
    agent_post(
        &machine_route(target, "remove")?,
        "{}",
        "machine removal",
        Duration::from_secs(10),
        Some(ORDER_REPLY_CAP),
        remove_refusal,
    )
    .map(|_| ())
}

/// The route of a machine's update order — and only for an id that is one,
/// so nothing a window may send goes in a path.
fn order_path(target: &str) -> Result<String, String> {
    machine_route(target, "update")
}

/// The route of a machine's own action on the account server — `update`
/// (ADR-026) or `remove` (0.21.0) — under this account's machines, and only
/// for an id that is one: anything a window may send is refused before it
/// goes in a path.
fn machine_route(target: &str, verb: &str) -> Result<String, String> {
    if !is_account_machine_id(target) {
        return Err("that is not a machine of this account".to_owned());
    }
    Ok(format!("/api/v1/account/machines/{target}/{verb}"))
}

/// The most that is read of an update order's — or a removal's — reply: its
/// few short fields are a few hundred bytes; a reply past it is cut short,
/// and does not parse.
const ORDER_REPLY_CAP: u64 = 16 * 1024;

/// A machine's installation id as the account server takes one in a path:
/// 8 to 64 base58 characters (its `BASE58_ID_PATTERN`). Anything else is
/// never put in a URL.
fn is_account_machine_id(value: &str) -> bool {
    (8..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() && !matches!(b, b'0' | b'O' | b'I' | b'l'))
}

/// ADR-026: what a refused update order says.
fn order_refusal(status: u16, body: &str) -> String {
    machine_route_refusal(
        status,
        body,
        "a computer does not order its own update",
        "the account server does not take update orders yet",
        "the account server did not take the order — try again",
    )
}

/// 0.21.0: what a refused removal says — the cases of a refused order, in
/// the removal's own words (the route is the update route's sibling, and
/// answers its refusals the same way).
fn remove_refusal(status: u16, body: &str) -> String {
    machine_route_refusal(
        status,
        body,
        "a computer does not remove itself",
        "the account server does not take machine removals yet",
        "the account server did not take the removal — try again",
    )
}

/// What a `stale_timestamp` refusal says (0.21.0, a review finding: every
/// 400 read "a computer does not remove itself", this one included). The
/// server signs against its own clock, and saw this computer's too far from
/// it — the sign-in's own case in the order's and the removal's words.
const STALE_CLOCK: &str = "this computer's clock is off, so the account server rejected the \
 request as too old — sync your computer's time and try again";

/// What a refused request on a machine's own route says: the same status
/// and the same code mean the same thing for an order and for a removal;
/// the three words that differ are the caller's.
fn machine_route_refusal(
    status: u16,
    body: &str,
    own: &str,
    not_yet: &str,
    did_not_take: &str,
) -> String {
    let (code, _) = tracker_error(body);
    match (status, code.as_deref()) {
        (401, Some("unauthorized")) => {
            "this computer is no longer signed in — sign in again".to_owned()
        }
        (400, Some("stale_timestamp")) => STALE_CLOCK.to_owned(),
        // The server's own 400: a machine does not act on itself.
        (400, _) => own.to_owned(),
        (404, Some("unknown_machine")) => {
            "that computer is not in this account any more — the list is read again".to_owned()
        }
        // Any other 404 — the page a server from before the route answers
        // with, measured on the live site — says there is no such route yet.
        (404, _) => not_yet.to_owned(),
        (429, _) => "too many asks just now — try again in a little while".to_owned(),
        _ => did_not_take.to_owned(),
    }
}

/// One POST of this app's to the account server — the assistant's model
/// call and search, and a person's update order — signed like every account
/// request (MSP1 device signature + session). `what` names the call in a
/// transport error ("agent model call", "agent search", "update order");
/// `refusal` words an HTTP error, so that each call says what its status
/// means; `reply_cap` is the most that is read of a reply's body (`None`:
/// all of it). On 2xx the reply's JSON; any other status is the call's
/// refusal — a 3xx among them, since nothing is followed.
fn agent_post(
    path: &str,
    body_json: &str,
    what: &str,
    timeout: Duration,
    reply_cap: Option<u64>,
    refusal: fn(u16, &str) -> String,
) -> Result<serde_json::Value, String> {
    let identity = SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
        .map_err(|e| format!("{what}: {e}"))?;
    let session = load_session(&crate::credstore::WindowsCredStore)
        .ok_or_else(|| "not signed in to an account".to_owned())?;
    signed_post(
        &identity,
        &session.token,
        path,
        body_json,
        what,
        timeout,
        reply_cap,
        refusal,
    )
}

/// The request of [`agent_post`] itself, with the machine's identity and
/// the session given.
#[allow(clippy::too_many_arguments)]
fn signed_post(
    identity: &SwarmIdentity,
    session_token: &str,
    path: &str,
    body_json: &str,
    what: &str,
    timeout: Duration,
    reply_cap: Option<u64>,
    refusal: fn(u16, &str) -> String,
) -> Result<serde_json::Value, String> {
    let auth = msp1_authorization(&identity.identity, "POST", path, body_json)?;
    let url = format!("{}{path}", tracker_url().trim_end_matches('/'));
    // No redirect is followed (a security review finding, 2026-12-20): the
    // session's bearer travels in a header of this app's own, which ureq
    // would pass on to whatever host answered with a redirect.
    let agent = crate::http::https_agent_pinned(timeout, "deeparzak-agent");
    match agent
        .post(&url)
        .set("authorization", &auth)
        .set("x-msp-session", session_token)
        .set("Content-Type", "application/json")
        .send_string(body_json)
    {
        // Nothing is followed, so a 3xx comes back as an answer of its own:
        // not a reply to read, but a status to word.
        Ok(resp) if (200..300).contains(&resp.status()) => {
            reply_json(resp.into_reader(), reply_cap)
                .map_err(|e| format!("{what}: unreadable reply: {e}"))
        }
        Ok(resp) => Err(refusal(resp.status(), &read_error_body(resp))),
        Err(ureq::Error::Status(status, resp)) => Err(refusal(status, &read_error_body(resp))),
        Err(e) => Err(format!("{what}: {e}")),
    }
}

/// A reply's body as JSON: all of it when `cap` is `None`, as the model
/// call's reply is read; only its first `cap` bytes otherwise, so that a
/// body past the cap ends mid-way and does not parse. It takes the reader,
/// not the response, so that it is tried on a cursor.
fn reply_json(
    reader: impl std::io::Read,
    cap: Option<u64>,
) -> Result<serde_json::Value, serde_json::Error> {
    match cap {
        Some(cap) => serde_json::from_reader(reader.take(cap)),
        None => serde_json::from_reader(reader),
    }
}

/// The proxy's error fields: the tracker's `{error:{code,message}}` shape
/// and a flat `{error:"code",message:"…"}` both read (the proxy answers
/// through the tracker's error pipeline).
fn proxy_error_fields(body: &str) -> (Option<String>, String) {
    let value = serde_json::from_str::<serde_json::Value>(body).ok();
    let error = value.as_ref().and_then(|v| v.get("error"));
    let code = error
        .and_then(|e| e.get("code"))
        .and_then(|c| c.as_str())
        .or_else(|| error.and_then(|e| e.as_str()))
        .map(str::to_owned);
    let message = value
        .as_ref()
        .and_then(|v| v.get("message"))
        .and_then(|m| m.as_str())
        .or_else(|| {
            error
                .and_then(|e| e.get("message"))
                .and_then(|m| m.as_str())
        })
        .unwrap_or_default()
        .to_owned();
    (code, message)
}

/// An HTTP error of the account server as the person reads it: `headline
/// (HTTP status)`, then the server's own code and message when it sent
/// them. What [`agent_completion_error`] and [`agent_search_error`] share.
fn refusal_text(status: u16, body: &str, headline: &str) -> String {
    let (code, message) = proxy_error_fields(body);
    // The server's code and message under the same bound as everywhere a
    // server's text reaches the window (`shown_code`, `shown_message`).
    let code = code.as_deref().map(shown_code);
    let message = shown_message(&message).unwrap_or("");
    let detail = match (code, message) {
        (Some(code), "") => format!(" — {code}"),
        (Some(code), message) => format!(" — {code}: {message}"),
        (None, "") => String::new(),
        (None, message) => format!(" — {message}"),
    };
    format!("{headline} (HTTP {status}){detail}")
}

/// The user-facing failure of one proxy model call: the status mapped to
/// what it means for the user, with the server's own code/message when it
/// sent one. Pure for unit tests.
fn agent_completion_error(status: u16, body: &str) -> String {
    refusal_text(
        status,
        body,
        match status {
            401 => "sign in again",
            429 => "daily model allowance reached",
            503 => "the model is not configured on the server",
            502 => "the model upstream failed",
            _ => "the account server refused the model call",
        },
    )
}

/// [`agent_completion_error`] for a search: the status mapped to what it
/// means for the user, with the server's own code/message when it sent
/// one. Pure for unit tests.
fn agent_search_error(status: u16, body: &str) -> String {
    refusal_text(
        status,
        body,
        match status {
            401 => "sign in again",
            429 => "the day's allowance is reached",
            503 => "search is not configured on the server",
            502 => "the search upstream failed",
            _ => "the account server refused the search",
        },
    )
}

/// Whether a heartbeat thread of `cycle` still owns the account: the cycle
/// is current, the state is Joined, and the stored session is still
/// `session_token`. A thread that a sign-out, a leave or a new sign-in
/// superseded must not touch the session, the directory or the pairings
/// (security review, S4) — it stands down instead.
fn heartbeat_owns_account(app: &AppHandle, cycle: u64, session_token: &str) -> bool {
    let services = app.state::<crate::commands::AppServices>();
    services.swarm.cycle.load(Ordering::SeqCst) == cycle
        && matches!(services.swarm.current(), SwarmState::Joined { .. })
        && load_session(&crate::credstore::WindowsCredStore)
            .is_some_and(|session| session.token == session_token)
}

/// The sign-in worker: identity + (optional) sign-up + the signed login,
/// off the UI thread. The password lives on this thread's stack for its
/// requests and is dropped with it — never stored, logged, or put in a
/// state. Returns Err only when the thread itself could not spawn.
fn spawn_sign_in(
    app: AppHandle,
    cycle: u64,
    user_name: String,
    password: String,
    display_name: Option<String>,
    move_other: bool,
) -> CmdResult<()> {
    std::thread::Builder::new()
        .name("swarm-sign-in".into())
        .spawn(move || {
            if !apply_state(&app, cycle, SwarmState::SigningIn) {
                return;
            }
            wait_for_sign_out(&app);
            // A sign-out that still waits is ended first: a retry of it landing
            // between this sign-in's binding and its session would revoke the
            // binding the session relies on.
            if pending_logout(&crate::credstore::WindowsCredStore).is_some() {
                finish_pending_logout();
            }
            let identity = match SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
            {
                Ok(identity) => identity,
                Err(reason) => {
                    apply_state(&app, cycle, SwarmState::Failed { reason });
                    return;
                }
            };
            let client = TrackerClient::new();
            if let Some(name) = display_name.as_deref() {
                let failure = match client.device_signup(&user_name, &password, name) {
                    SignupOutcome::Created => None,
                    SignupOutcome::Taken => Some(SwarmState::Failed {
                        reason: "An account with that user name already exists — sign in instead."
                            .to_owned(),
                    }),
                    SignupOutcome::Closed => Some(SwarmState::Failed {
                        reason: "This server does not take new accounts.".to_owned(),
                    }),
                    SignupOutcome::Busy => Some(busy_failure()),
                    SignupOutcome::Offline(reason) => Some(offline_failure("sign-up", &reason)),
                    SignupOutcome::Denied(reason) => Some(SwarmState::Failed { reason }),
                };
                if let Some(failure) = failure {
                    apply_state(&app, cycle, failure);
                    return;
                }
            }
            // Introduce this machine's key to the tracker — the sign-in
            // envelope is verified against the key registered here. The
            // pairing code this mints is not used.
            if let Err(reason) = client.device_start(&identity) {
                eprintln!("[swarm] sign-in could not introduce this machine: {reason}");
                let failure = if reason.contains("429") {
                    busy_failure()
                } else {
                    offline_failure("sign-in", &reason)
                };
                apply_state(&app, cycle, failure);
                return;
            }
            match client.device_login(&identity, &user_name, &password, move_other) {
                LoginOutcome::SignedIn {
                    token,
                    expires_at_ms,
                    account,
                } => {
                    // ADR-019 (2026-11-30): the account's key is made here,
                    // from the password this thread still holds. The
                    // tracker's own spelling of the user name salts it, so
                    // every machine of the account agrees whatever case was
                    // typed.
                    let account_key =
                        hex_lower(&account_key_for(&password, &account.user_name));
                    let outcome = {
                        let services = app.state::<crate::commands::AppServices>();
                        complete_approved(
                            &services.swarm,
                            &crate::credstore::WindowsCredStore,
                            cycle,
                            identity.installation_id(),
                            SessionDoc {
                                v: 1,
                                token,
                                expires_at_ms,
                                account: Some(account),
                                account_key: Some(account_key),
                            },
                        )
                    };
                    match outcome {
                        Approval::Applied(dto) => {
                            let signed_in_as = match &dto {
                                SwarmState::Joined { account, .. } => account
                                    .as_ref()
                                    .map(|account| account.user_name.as_str())
                                    .unwrap_or("<unknown>"),
                                _ => "<unknown>",
                            };
                            // The app cannot tell whether a move was NEEDED (the
                            // tracker's answer does not say) — only that the
                            // user allowed one.
                            eprintln!(
                                "[swarm] signed in as {signed_in_as}{}",
                                if move_other {
                                    " (a move was allowed)"
                                } else {
                                    ""
                                }
                            );
                            let _ = app.emit(crate::commands::events::SWARM, dto);
                            // A confirmed move: the old account's trust is
                            // over (the tracker already moved the binding).
                            if move_other {
                                forget_account_trust(&app);
                            }
                            // ADR-019 (2026-11-30), ADR-020: the room belongs
                            // to the account — its chat starts under this
                            // account's key (the first join of a kit, or a
                            // machine that just moved, needs it).
                            crate::human_chat::join_account_room(&app);
                            let _ = spawn_heartbeat(app, identity, cycle);
                        }
                        Approval::Stale(orphan) => {
                            // The tracker minted this session after a sign-out won
                            // here: end it there too, or the machine stays in the
                            // account with nobody signed in (security review, S5).
                            eprintln!("[swarm] the sign-in finished after a sign-out — leaving the account again on the server");
                            sign_out_or_keep(
                                &crate::credstore::WindowsCredStore,
                                &orphan.token,
                                client.device_logout(&identity, &orphan.token),
                            );
                        }
                        Approval::SaveFailed(reason) => {
                            eprintln!("[swarm] sign-in: the session could not be saved: {reason}");
                            apply_state(&app, cycle, SwarmState::Failed { reason });
                        }
                    }
                }
                LoginOutcome::BadCredentials => {
                    eprintln!("[swarm] sign-in: wrong user name or password");
                    apply_state(
                        &app,
                        cycle,
                        SwarmState::Failed {
                            reason: "Wrong user name or password.".to_owned(),
                        },
                    );
                }
                LoginOutcome::AlreadyBound { owner } => {
                    eprintln!(
                        "[swarm] sign-in: this computer is in another account ({})",
                        owner.as_deref().unwrap_or("unknown")
                    );
                    apply_state(
                        &app,
                        cycle,
                        SwarmState::ConfirmMove {
                            owner: owner.unwrap_or_else(|| "another account".to_owned()),
                        },
                    );
                }
                LoginOutcome::Busy => {
                    eprintln!("[swarm] sign-in: the server's attempt limit for this minute");
                    apply_state(&app, cycle, busy_failure());
                }
                LoginOutcome::Offline(reason) => {
                    apply_state(&app, cycle, offline_failure("sign-in", &reason));
                }
                LoginOutcome::Denied(reason) => {
                    eprintln!("[swarm] sign-in refused: {reason}");
                    apply_state(&app, cycle, SwarmState::Failed { reason });
                }
            }
        })
        .map_err(|e| format!("swarm sign-in: couldn't start the sign-in task: {e}"))
        .map(|_| ())
}

/// `Failed` for a 429: the server's per-minute bound on attempts.
fn busy_failure() -> SwarmState {
    SwarmState::Failed {
        reason: "Too many attempts — wait a minute and try again.".to_owned(),
    }
}

/// `Failed` for a request that never reached the server. The transport's
/// reason goes to the error log only (it can name the server URL; the
/// window gets the plain sentence).
fn offline_failure(step: &str, reason: &str) -> SwarmState {
    eprintln!("[swarm] {step} did not reach the account server: {reason}");
    SwarmState::Failed {
        reason: "Can't reach the account server. Check the connection and try again.".to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Background threads (directory-poller pattern: named thread, app.state
// each tick, AtomicBool cancel; dies with the process by design)
// ---------------------------------------------------------------------------

/// Result of handling one Approved poll ([`complete_approved`]). No
/// secrets: the session token never appears here (it lives in the
/// credstore by the time this returns).
#[derive(Debug)]
enum Approval {
    /// Session stored + Joined applied; the DTO is the caller's to emit,
    /// and the heartbeat should start.
    Applied(SwarmState),
    /// The cycle went stale (a sign-out or cancel won mid-flight) — nothing
    /// to emit. The session comes back UNSTORED: the tracker already minted
    /// it, so the caller ends it there (a sign-in that lands after a
    /// sign-out must not leave a live session and an orphan binding).
    Stale(SessionDoc),
    /// The session could not be persisted — surface as Failed.
    SaveFailed(String),
}

/// Handle one approved sign-in for the credstore + state: cycle currency
/// is checked BEFORE the session is written (a stale worker must not
/// resurrect a session the user just cleared), and a cycle that goes stale
/// between that check and the apply gets a compensating clear of the
/// just-written session.
fn complete_approved(
    swarm: &SwarmService,
    creds: &dyn SessionStore,
    cycle: u64,
    installation_id: String,
    session: SessionDoc,
) -> Approval {
    if !swarm.cycle_current(cycle) {
        return Approval::Stale(session);
    }
    if let Err(err) = save_session(creds, &session) {
        return Approval::SaveFailed(err);
    }
    match swarm.try_apply(
        cycle,
        SwarmState::Joined {
            installation_id,
            session_expires_at_ms: session.expires_at_ms,
            account: session.account.clone(),
        },
    ) {
        Some(dto) => Approval::Applied(dto),
        None => {
            // The cycle went stale after the save — the membership this
            // session represented is gone; clear what we just wrote.
            clear_session(creds);
            Approval::Stale(session)
        }
    }
}

/// Heartbeat and account directory poll, every 60 s while Joined — one
/// tick, both (ADR-013 P2 — the list is the rail's discovery source and the
/// host-side consent-membership cache; 0.22.0: the poll went from 30 s to
/// 60 s for the free plan, and the heartbeat kept its minute).
/// 401/404 (or local expiry) moves to NeedsRejoin and clears the dead
/// session; transient errors retry. Returns false (applying NeedsRejoin)
/// when the thread could not spawn — a membership with no liveness
/// reporter is not a membership.
fn spawn_heartbeat(app: AppHandle, identity: SwarmIdentity, cycle: u64) -> bool {
    let worker_app = app.clone();
    let spawned = std::thread::Builder::new()
        .name("swarm-heartbeat".into())
        .spawn(move || {
            let app = worker_app;
            let client = TrackerClient::new();
            // The first tick runs at once — right after a sign-in the list
            // must not wait a poll period — and carries the heartbeat that
            // tells the account this machine is on, with the first
            // directory read.
            let mut tick: u32 = 1;
            let mut first_tick = true;
            // ADR-019: (the account key, its room id) derived last, and the
            // tick at which the tracker last refused the room field.
            let mut room_cache: Option<(Option<[u8; 32]>, Option<String>)> = None;
            let mut room_refused_at: Option<u32> = None;
            // ADR-019 (2026-11-30): said once while the tracker leaves a room
            // move for later.
            let mut room_move_deferred = false;
            // ADR-019 step 3: the tick at which the tracker last refused the
            // chat-identity field (a tracker from before it refuses the
            // WHOLE heartbeat — its schema is strict).
            let mut chat_refused_at: Option<u32> = None;
            // 2026-12-20: the tick at which the tracker last refused this
            // machine's name (said again later, not every tick).
            let mut name_refused_at: Option<u32> = None;
            // ADR-019 step 3: this machine's chat identity becoming known or
            // gone (human_chat) sends here, and the tick then says it at
            // once; 0.22.0: so does a direct message the chat node held for
            // a sender its list does not name yet (human_chat) — the tick
            // reads the list again.
            let (room_wake_tx, room_wake_rx) = std::sync::mpsc::channel::<()>();
            app.state::<crate::commands::AppServices>()
                .swarm
                .room_wake
                .lock()
                .expect("room wake")
                .replace(room_wake_tx);
            loop {
                if first_tick {
                    first_tick = false;
                } else {
                    // ADR-019 step 3: a chat identity said or gone wakes the
                    // tick at once — 0.22.0: so does a direct message held
                    // for a sender the list does not name yet; anything
                    // else waits the poll period.
                    let _ = room_wake_rx.recv_timeout(DIRECTORY_POLL_PERIOD);
                }
                tick = tick.wrapping_add(1);
                let (session_token, session_expires, contact, from_sign_in, account_key, chat) = {
                    let services = app.state::<crate::commands::AppServices>();
                    if services.swarm.cycle.load(Ordering::SeqCst) != cycle {
                        return;
                    }
                    match services.swarm.current() {
                        SwarmState::Joined {
                            session_expires_at_ms,
                            ..
                        } => {
                            let Some(session) = load_session(&crate::credstore::WindowsCredStore)
                            else {
                                // The session vanished underneath us (leave /
                                // wipe / corrupt blob): standing down
                                // silently would leave a Joined UI forever —
                                // surface the rejoin instead.
                                heartbeat_missing_session(&app, cycle);
                                return;
                            };
                            // Contact (P2): the signaling id is shared only
                            // while host sharing is on; a sharing-off machine
                            // reports null so the directory drops it from the
                            // controllable set.
                            let store = services.store.lock().expect("store");
                            let settings = store.settings();
                            let signaling = if settings.host_sharing {
                                Some(settings.device_id.clone())
                            } else {
                                None
                            };
                            let name = crate::commands::display_name(settings).to_owned();
                            // 2026-12-20: a typed name the account server
                            // has not been told.
                            let name_owed = name_owed(settings.name_told, &name);
                            // ADR-019: only a session that came from the
                            // sign-in carries account trust to end.
                            let from_sign_in = session.account.is_some();
                            // ADR-019 (2026-11-30): the key the account's room
                            // is stretched from; read again every tick, like
                            // the token — it belongs to this session.
                            let account_key = session
                                .account_key
                                .as_deref()
                                .and_then(parse_hex32);
                            // ADR-019 step 3: the chat identity is said only while the
                            // chat node is up.
                            let chat = match (
                                settings.chat_peer_id.clone(),
                                settings.chat_peer_proof.clone(),
                            ) {
                                (Some(peer), Some(proof)) if crate::agent_dm::node_is_up() => {
                                    Some((peer, proof))
                                }
                                _ => None,
                            };
                            (
                                session.token,
                                session_expires_at_ms,
                                (signaling, name, name_owed),
                                from_sign_in,
                                account_key,
                                chat,
                            )
                        }
                        _ => return, // superseded by a newer cycle's state
                    }
                };
                // ADR-019, ADR-020: the room is the account's own — one fixed
                // word through the pinned derivation
                // (`human_chat::account_room_id`) — so it follows the account
                // key and nothing else. The id costs one Argon2id, so it is
                // derived when the key changes, not every minute.
                let room_changed = room_cache.as_ref().map(|(key, _)| *key) != Some(account_key);
                if room_changed {
                    // ADR-019 (2026-11-30): the room is opened only inside its
                    // account — the word is stretched with the account key. No
                    // key (nobody signed in) opens none.
                    let room_id = account_key.map(|key| crate::human_chat::account_room_id(&key));
                    eprintln!(
                        "[swarm] this machine's room: {}",
                        room_id.as_deref().unwrap_or("none")
                    );
                    room_cache = Some((account_key, room_id));
                    // A new room gets its chance again on a tracker that
                    // refused the field before, and it is a new request to
                    // the tracker: the window is told again if this one has
                    // to wait.
                    room_refused_at = None;
                    room_move_deferred = false;
                }
                let in_room = room_cache.as_ref().is_some_and(|(_, id)| id.is_some());
                // A tracker that refused the field gets the heartbeat without
                // it for a while (the machines are not grouped there); then it
                // is tried again ([`ROOM_RETRY_TICKS`]).
                let room_field =
                    if room_refused_at.is_some_and(|at| tick.wrapping_sub(at) < ROOM_RETRY_TICKS) {
                        RoomField::Unreported
                    } else {
                        match room_cache.as_ref().and_then(|(_, id)| id.as_deref()) {
                            Some(id) => RoomField::Id(id),
                            None => RoomField::NoRoom,
                        }
                    };
                // A heartbeat on EVERY tick (60 s, the P1 cadence) — and so
                // at once when the account (so the room) changed, or when a
                // wake brought the tick forward. 0.22.0: the tick was thirty
                // seconds and the heartbeat rode every other one; the poll
                // of the list went to sixty for the free plan, and the
                // heartbeat kept its minute by riding each tick. It goes out
                // BEFORE the directory read of its tick, so that read never
                // follows a room the tracker has not heard yet: a machine
                // that just signed in is in its room on the same tick.
                // ADR-019 step 3: the chat identity goes out as soon as it is
                // known (or gone), and then with every heartbeat; a tracker
                // that refused it gets it again after a while ([`ROOM_RETRY_TICKS`]).
                let say_chat = chat.is_some()
                    && !chat_refused_at.is_some_and(|at| tick.wrapping_sub(at) < ROOM_RETRY_TICKS);
                // 2026-12-20: a name the account server has not been told
                // goes out at once (the tick a rename wakes), and then with
                // every heartbeat until the directory reads it there.
                let say_name = contact.2
                    && !name_refused_at.is_some_and(|at| tick.wrapping_sub(at) < ROOM_RETRY_TICKS);
                let say_room = !matches!(room_field, RoomField::Unreported);
                // ADR-026: whether the account server keeps update orders,
                // as of its last machines list — the heartbeat says the two
                // update fields only then (a server from before them refuses
                // a heartbeat that carries them).
                let services = app.state::<crate::commands::AppServices>();
                let update_fields = services.swarm.update_fields.load(Ordering::Relaxed);
                // ADR-026: a word on an order waiting to leave rides its
                // own heartbeat — the wake that asks for one is answered by
                // the very next tick, and the install, which gives its last
                // word two seconds, is not left guessing. The word itself is
                // read inside the beat, per attempt.
                let (signaling, name, _) = &contact;
                let beat = |with_chat: bool, with_name: bool, room: RoomField<'_>| {
                    let client = if with_chat {
                        client.clone().with_chat_identity(
                            chat.as_ref().map(|c| c.0.clone()),
                            chat.as_ref().map(|c| c.1.clone()),
                        )
                    } else {
                        client.clone()
                    };
                    let client = if with_name {
                        client.with_name(Some(name.clone()))
                    } else {
                        client
                    };
                    // ADR-026: the app's version, and this machine's
                    // word on its update order, go with every attempt —
                    // said only to a server that said it keeps them. The
                    // word is read per attempt, and the attempt that is
                    // taken has said THAT word (it comes back with the
                    // answer: a newer word said meanwhile stays).
                    let (client, carried) = if update_fields {
                        let carried = services.update.report_pending();
                        (client.with_update_fields(carried.clone()), carried)
                    } else {
                        (client, None)
                    };
                    client
                        .heartbeat_reply(
                            &identity,
                            &session_token,
                            signaling.as_deref(),
                            name,
                            room,
                        )
                        .map(|reply| (reply, carried))
                        .ok()
                };
                // Until one is taken: each try says less than the one
                // before it ([`heartbeat_attempts`]). The one that was
                // taken says which fields the tracker is from before.
                let mut reply = None;
                let mut taken = (false, false, false);
                let mut carried = None;
                for attempt in heartbeat_attempts(say_chat, say_name, say_room) {
                    let room = if attempt.2 {
                        room_field
                    } else {
                        RoomField::Unreported
                    };
                    match beat(attempt.0, attempt.1, room) {
                        Some((beat_reply, _)) if beat_reply.room_refused => {
                            reply = Some(beat_reply)
                        }
                        Some((beat_reply, word)) => {
                            reply = Some(beat_reply);
                            carried = word;
                            taken = attempt;
                            break;
                        }
                        None => {
                            reply = None;
                            taken = attempt;
                            break;
                        }
                    }
                }
                let (no_name, no_chat, no_room) =
                    fields_refused((say_chat, say_name, say_room), taken);
                if no_name {
                    eprintln!(
                        "[swarm] the account server does not know the name field — the name is not said for the next few minutes"
                    );
                    name_refused_at = Some(tick);
                }
                if no_chat {
                    chat_refused_at = Some(tick);
                }
                if no_room {
                    eprintln!(
                        "[swarm] the account server refused the room field — it has no \
                         rooms; the room is not reported for the next few minutes"
                    );
                    room_refused_at = Some(tick);
                }
                // ADR-019 (2026-11-30): the tracker takes at most ten room
                // moves per machine an hour and leaves one more for later.
                // Every heartbeat asks again; the window hears it once,
                // and once more when the move is taken.
                match room_move_notice(
                    reply.and_then(|reply| reply.room_accepted),
                    room_move_deferred,
                ) {
                    RoomMoveNotice::None => {}
                    RoomMoveNotice::Deferred => {
                        eprintln!(
                            "[swarm] the account server did not take this room change yet — room moves are limited; it is asked for again by itself"
                        );
                        room_move_deferred = true;
                        let _ = app.emit(
                            crate::commands::events::INFO,
                            Some(json!({ "message": ROOM_MOVE_DEFERRED_TEXT })),
                        );
                    }
                    RoomMoveNotice::Taken => {
                        eprintln!("[swarm] the account server took the room change");
                        room_move_deferred = false;
                        let _ = app.emit(
                            crate::commands::events::INFO,
                            Some(json!({ "message": ROOM_MOVE_TAKEN_TEXT })),
                        );
                    }
                }
                // A chat that waited for this room starts now — on any
                // "taken" answer, whether or not this thread saw the
                // waiting (the hub answers a room only to a machine the
                // tracker has in it).
                if reply.and_then(|reply| reply.room_accepted) == Some(true)
                    && crate::human_chat::room_is_deferred(&app)
                {
                    crate::human_chat::join_account_room(&app);
                }
                let status = reply.as_ref().map(|reply| reply.status);
                // ADR-026: the heartbeat that carried the word on the
                // order was taken — THAT word is said. A refused or lost
                // one keeps the word for the next.
                if update_fields && status == Some(200) {
                    services.update.report_sent(carried.as_ref());
                }
                // ADR-026: the bare heartbeat — the last try, every
                // other field dropped — refused with 400 while it still
                // carried the update fields: they are what the server
                // refused (a server rolled back to before them). They
                // are not said again until the server says it keeps
                // orders, which the next machines list settles.
                if update_fields && status == Some(400) && taken == (false, false, false) {
                    eprintln!(
                        "[swarm] the account server refused the update fields — they are not said \
                         until its machines list says it keeps orders"
                    );
                    services
                        .swarm
                        .update_fields
                        .store(false, Ordering::Relaxed);
                }
                let decision = heartbeat_decision(status, session_expires, now_ms());
                match decision {
                    HeartbeatDecision::Keep | HeartbeatDecision::Retry => {
                        refresh_session_expiry(
                            &app,
                            cycle,
                            &identity.installation_id(),
                            &session_token,
                            session_expires,
                            reply.and_then(|reply| reply.session_expires_at_ms),
                        );
                        // A sign-out that did not reach the tracker is tried
                        // again while the tracker is answering.
                        finish_pending_logout();
                    }
                    HeartbeatDecision::NeedsRejoin | HeartbeatDecision::Expired => {
                        // A superseded thread (sign-out, new sign-in) must
                        // not delete a newer session from the one credstore
                        // slot, nor the trust of the account it belongs to.
                        if !heartbeat_owns_account(&app, cycle, &session_token) {
                            return;
                        }
                        clear_session(&crate::credstore::WindowsCredStore);
                        // ADR-026: the account ended for this machine —
                        // the order that came through it goes with it.
                        app.state::<crate::commands::AppServices>()
                            .update
                            .order_let_go(&app, "the account ended for this computer");
                            // Membership is gone: the directory cache dies with
                            // it (finding 2 — never leave a stale account view
                            // behind an exited poller).
                            app.state::<crate::commands::AppServices>()
                                .account_directory
                                .clear();
                            // 0.22.0: every browser it listed goes out of the
                            // chat node with it.
                            browsers_reach_the_node(&app);
                        // ADR-019: when the ACCOUNT really ended for this
                        // machine, the trust made in it ends with it.
                        if from_sign_in
                            && heartbeat_ends_trust(
                                decision,
                                reply.is_some_and(|reply| reply.machine_gone),
                            )
                        {
                            forget_account_trust(&app);
                        }
                        let reason = if matches!(decision, HeartbeatDecision::Expired) {
                            "The account session on this computer ran out — sign in again."
                                .to_owned()
                        } else {
                            "This computer was removed from its account (or its session was \
                             revoked) — sign in again."
                                .to_owned()
                        };
                        eprintln!(
                            "[swarm] the account ended for this computer ({:?}, tracker said \
                             gone: {})",
                            decision,
                            reply.is_some_and(|reply| reply.machine_gone)
                        );
                        if apply_state(
                            &app,
                            cycle,
                            SwarmState::NeedsRejoin {
                                reason: reason.clone(),
                            },
                        ) {
                            let _ = app.emit(
                                crate::commands::events::INFO,
                                Some(json!({ "message": reason })),
                            );
                        }
                        return;
                    }
                }
                // Directory every tick (60 s) — the discovery + membership
                // snapshot, and the account's browsers with it (0.22.0). A
                // successful poll also PRUNES armed account intents for
                // machines no longer in the account (security review finding
                // 3); a transport blip keeps the last snapshot; auth death
                // (401/404) FAILS CLOSED — an empty cache means a revoked
                // installation's proof immediately stops matching "same
                // account" (finding 2).
                match client.account_directory(&identity, &session_token) {
                    // ADR-019: an empty answer is a real one — this machine is in
                    // no room, so it is in no group: the snapshot empties and the
                    // pairings made in the account go. With a word saved, the
                    // tracker has simply not heard the room yet (the heartbeat
                    // that carries it did not get through): the last snapshot
                    // stays.
                    Ok(read) if read.machines.is_empty() && in_room => {
                        // ADR-026: the server's word on update orders is still
                        // its word, from an answer that said nothing else.
                        app.state::<crate::commands::AppServices>()
                            .swarm
                            .update_fields
                            .store(read.update_orders, Ordering::Relaxed);
                    }
                    Ok(DirectoryRead {
                        machines,
                        update_orders,
                        browsers,
                    }) => {
                        let own_row = machines
                            .iter()
                            .find(|machine| machine.installation_id == identity.installation_id())
                            .cloned();
                        let own_label = own_row.as_ref().and_then(|machine| machine.label.clone());
                        let present: Vec<String> =
                            machines.iter().map(|m| m.installation_id.clone()).collect();
                        let read_browsers = browsers.is_some();
                        {
                            let services = app.state::<crate::commands::AppServices>();
                            // Security review, S4: a sign-out, leave or rekey
                            // may have run while this poll was in flight — its
                            // answer must not refill the cache they emptied.
                            if !heartbeat_owns_account(&app, cycle, &session_token) {
                                return;
                            }
                            // ADR-026: the heartbeat says the two update
                            // fields while the server says it keeps orders —
                            // and stops the tick after a server that does not.
                            services
                                .swarm
                                .update_fields
                                .store(update_orders, Ordering::Relaxed);
                            // 0.22.0: the browsers go in with the machines —
                            // or stay as they were, age and all, when the
                            // server said it could not read its list.
                            match browsers {
                                Some(browsers) => services.account_directory.update(
                                    &identity.installation_id(),
                                    machines.clone(),
                                    browsers,
                                ),
                                None => services.account_directory.update_machines(
                                    &identity.installation_id(),
                                    machines.clone(),
                                ),
                            }
                        }
                        // ADR-026 (2026-12-22): every machine of an account
                        // is one owner's — an update order waiting on this
                        // machine's own row is taken at once, with nobody
                        // here. The same order read again before the server
                        // has the word "taken" starts nothing twice.
                        if let Some(order) = own_row
                            .as_ref()
                            .and_then(|machine| machine.waiting_order())
                        {
                            let named = machines
                                .iter()
                                .find(|machine| machine.installation_id == order.ordered_by)
                                .and_then(|machine| machine.label.clone());
                            crate::updater::order_received(
                                &app,
                                &order.ordered_by,
                                named.as_deref(),
                                order.version.as_deref(),
                                order.ordered_at_ms,
                            );
                        }
                        // 2026-12-20: the account server holds this machine's
                        // name — nothing of it is owed from now on. (After
                        // the check above: a thread a sign-out superseded
                        // writes nothing.)
                        if name_taken(contact.2, &contact.1, own_label.as_deref()) {
                            name_told(&app, &contact.1);
                        }
                        // 2026-12-20: the chat goes by the name the others
                        // read for this machine — the account server's word,
                        // once it has one. A node up under another name
                        // starts again under it; every tick asks, so a name
                        // the node missed is not missed for good.
                        crate::human_chat::rename_node(
                            &app,
                            &shown_name(&contact.1, own_label.as_deref()),
                        );
                        let _ = crate::chat::prune_account_intents(&app, &present);
                        // ADR-019 (security review, B1): pairings made with
                        // account machines end when the machine leaves the
                        // account — and are marked here while it stays.
                        for code in crate::chat::sync_account_pairings(&app, &machines) {
                            eprintln!(
                                "[swarm] {code}: its machine left this machine's account or \
                             room — pairing forgotten"
                            );
                            let _ = app.emit(
                                crate::commands::events::PAIRING,
                                Some(json!({ "device_id": code, "paired": false })),
                            );
                        }
                        let _ = app
                            .emit(crate::commands::events::ACCOUNT_DIRECTORY, Some(machines));
                        // 0.22.0: the browsers to the window — a list of their
                        // own, never among the machines, and only when the
                        // server's answer said something of them.
                        if read_browsers {
                            let browsers = app
                                .state::<crate::commands::AppServices>()
                                .account_directory
                                .browsers();
                            let _ = app.emit(
                                crate::commands::events::ACCOUNT_BROWSERS,
                                Some(browsers),
                            );
                        }
                        browsers_reach_the_node(&app);
                    }
                    Err(Some(401)) | Err(Some(404)) => {
                        if !heartbeat_owns_account(&app, cycle, &session_token) {
                            return;
                        }
                        {
                            let services = app.state::<crate::commands::AppServices>();
                            services.account_directory.clear();
                        }
                        let _ = app.emit(
                            crate::commands::events::ACCOUNT_DIRECTORY,
                            Some(Vec::<crate::account_directory::AccountMachineDto>::new()),
                        );
                        let _ = app.emit(
                            crate::commands::events::ACCOUNT_BROWSERS,
                            Some(Vec::<crate::account_directory::AccountBrowserDto>::new()),
                        );
                        browsers_reach_the_node(&app);
                    }
                    Err(_) => { /* transient: keep the last snapshot */ }
                }
            }
        });
    match spawned {
        Ok(_) => true,
        Err(err) => {
            let reason = format!("Couldn't start the swarm heartbeat thread: {err}");
            if apply_state(
                &app,
                cycle,
                SwarmState::NeedsRejoin {
                    reason: reason.clone(),
                },
            ) {
                let _ = app.emit(
                    crate::commands::events::INFO,
                    Some(json!({ "message": reason })),
                );
            }
            false
        }
    }
}

/// Wake the heartbeat loop for a tick at once — and nothing else changes.
/// ADR-019 step 3: used when this machine's chat identity becomes known, or
/// its chat node goes, so it is said — or no longer said — at once. 0.22.0:
/// and when the chat node holds a direct message for a sender this
/// machine's list does not name — the list is usually just behind
/// (`human_chat`), and the tick reads it again.
pub(crate) fn wake_heartbeat(app: &AppHandle) {
    let services = app.state::<crate::commands::AppServices>();
    if let Some(wake) = services.swarm.room_wake.lock().expect("room wake").as_ref() {
        let _ = wake.send(());
    }
}

/// 0.22.0: the account's list was read or dropped — the chat node hears
/// what follows from it. Every browser the list no longer names is put out
/// of the room ([`crate::human_chat::evict`]), and what the node HELD for a
/// sender its gates did not admit goes through them again
/// ([`crate::human_chat::recheck`]): a browser seated a moment ago usually
/// has its first line waiting there. The heartbeat thread, after each read,
/// and wherever the list is cleared; with no node up, or nobody signed in,
/// there is nothing to do — and the evictions are taken all the same, so
/// none waits behind for a node that comes up under another list.
fn browsers_reach_the_node(app: &AppHandle) {
    let services = app.state::<crate::commands::AppServices>();
    for peer in services.account_directory.take_evicted() {
        crate::human_chat::evict(app, &peer);
    }
    crate::human_chat::recheck(app);
    // 0.22.0 (a review's finding): a member the node restored from its
    // saved contacts that the list no longer names goes out too — asked of
    // the node once per node; off a cleared list it asks nobody.
    crate::human_chat::reconcile(app);
}

/// This installation's id — what its chat identity proves it belongs to
/// (ADR-019 step 3).
pub(crate) fn installation_id_now() -> Option<String> {
    SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
        .ok()
        .map(|identity| identity.installation_id())
}

/// A Joined machine whose credstore session is gone cannot heartbeat:
/// transition to NeedsRejoin (state event + info line) instead of dying
/// silently.
fn heartbeat_missing_session(app: &AppHandle, cycle: u64) {
    let reason =
        "The saved account session on this computer is missing or unreadable — sign in again."
            .to_owned();
    if apply_state(
        app,
        cycle,
        SwarmState::NeedsRejoin {
            reason: reason.clone(),
        },
    ) {
        let _ = app.emit(
            crate::commands::events::INFO,
            Some(json!({ "message": reason })),
        );
    }
}

/// The tracker moved the session's expiry ahead (tracker ADR-046): store
/// the new time when it is at least [`SESSION_REFRESH_MS`] beyond the
/// stored one, and tell the window. A session replaced meanwhile (a
/// sign-out, a new sign-in) is left alone.
fn refresh_session_expiry(
    app: &AppHandle,
    cycle: u64,
    installation_id: &str,
    session_token: &str,
    stored_expires_at_ms: u64,
    server_expires_at_ms: Option<u64>,
) {
    let Some(fresh) = server_expires_at_ms
        .filter(|fresh| *fresh >= stored_expires_at_ms.saturating_add(SESSION_REFRESH_MS))
    else {
        return;
    };
    let creds = &crate::credstore::WindowsCredStore;
    let Some(mut session) = load_session(creds) else {
        return;
    };
    if session.token != session_token
        || !app
            .state::<crate::commands::AppServices>()
            .swarm
            .cycle_current(cycle)
    {
        return;
    }
    session.expires_at_ms = fresh;
    if save_session(creds, &session).is_err() {
        return;
    }
    apply_state(
        app,
        cycle,
        SwarmState::Joined {
            installation_id: installation_id.to_owned(),
            session_expires_at_ms: fresh,
            account: session.account,
        },
    );
}

/// Why a saved session ends at startup (ADR-019).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// It does not: the machine is signed in.
    No,
    /// Its window is over.
    Expired,
    /// ADR-019 (2026-11-30): a session from the sign-in without a usable
    /// account key — saved by a build before the key, or the key is not
    /// readable. One sign-in makes it; until then this machine cannot be in
    /// a room, so it is asked to sign in again, once. The session itself is
    /// still live on the tracker and is ended there too.
    Keyless,
}

/// What a saved session means at startup (ADR-019): the state to show from
/// the first moment, and whether the session is over and must go
/// ([`Ended`]).
fn restore_decision(session: &SessionDoc, installation_id: &str, now: u64) -> (SwarmState, Ended) {
    if now >= session.expires_at_ms {
        (
            SwarmState::NeedsRejoin {
                reason: "The account session on this computer ran out while the app was closed — \
                         sign in again."
                    .to_owned(),
            },
            Ended::Expired,
        )
    } else if session.account.is_some()
        && session
            .account_key
            .as_deref()
            .and_then(parse_hex32)
            .is_none()
    {
        (
            SwarmState::NeedsRejoin {
                reason: "The app was updated — sign in again to use your rooms.".to_owned(),
            },
            Ended::Keyless,
        )
    } else {
        (
            SwarmState::Joined {
                installation_id: installation_id.to_owned(),
                session_expires_at_ms: session.expires_at_ms,
                account: session.account.clone(),
            },
            Ended::No,
        )
    }
}

/// Startup restore: a surviving credstore session picks up where the last
/// run left off (Joined + heartbeat), or reports NeedsRejoin when its
/// window is over (no silent renewal without the tracker — ADR-019: the
/// sign-in screen returns with the reason). The DECISION is made here, on
/// the caller's thread, before the window loads ([`restore_decision`]): the
/// window's first `swarm_status` must never say `NotJoined` for a signed-in
/// machine and show the sign-in card for a moment. The follow-up work
/// (clearing an ended session, telling the window, the heartbeat) runs on a
/// thread. Only runs when nothing else has touched the swarm yet this run.
pub fn spawn_startup(app: AppHandle) {
    let Some(session) = load_session(&crate::credstore::WindowsCredStore) else {
        // Nobody is signed in, but a sign-out may still be waiting to reach
        // the tracker (it is tried again at every heartbeat otherwise).
        if pending_logout(&crate::credstore::WindowsCredStore).is_some() {
            spawn_pending_logout_retries();
        }
        return;
    };
    let Ok(identity) = SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore) else {
        return;
    };
    let restored = {
        let services = app.state::<crate::commands::AppServices>();
        let swarm = &services.swarm;
        let mut guard = swarm.state.lock().expect("swarm state");
        // Only an untouched service restores (a join already in flight, or
        // a leave, owns the state now).
        if !matches!(*guard, SwarmState::NotJoined) || swarm.cycle.load(Ordering::SeqCst) != 0 {
            None
        } else {
            // Decide under the lock; clearing an ended session is credstore
            // I/O and happens on the thread below (the swarm_leave ordering).
            let (next, ended) = restore_decision(&session, &identity.installation_id(), now_ms());
            let cycle = swarm.begin_cycle();
            *guard = next.clone();
            Some((cycle, next, ended))
        }
    };
    let Some((cycle, next, ended)) = restored else {
        return;
    };
    std::thread::Builder::new()
        .name("swarm-restore".into())
        .spawn(move || {
            // An ended session goes, and with it the trust made in the account.
            let keyless = ended == Ended::Keyless;
            if !matches!(ended, Ended::No) {
                clear_session(&crate::credstore::WindowsCredStore);
                if session.account.is_some() {
                    forget_account_trust(&app);
                }
            }
            let _ = app.emit(crate::commands::events::SWARM, next.clone());
            if keyless {
                // The session is still live on the tracker: end it there too,
                // or the machine stays in its room, listed and trusted, until
                // it signs in again (the same as a sign-in that lands late).
                eprintln!(
                    "[swarm] a saved session without an account key — ending it on the account server"
                );
                // Not taken for good: kept, and tried again by itself.
                sign_out_or_keep(
                    &crate::credstore::WindowsCredStore,
                    &session.token,
                    TrackerClient::new().device_logout(&identity, &session.token),
                );
            }
            if matches!(next, SwarmState::Joined { .. }) {
                let _ = spawn_heartbeat(app, identity, cycle);
            }
        })
        .expect("spawn swarm restore");
}

// ---------------------------------------------------------------------------
// ADR-025 (the Commander): the relay link's identity and ticket
// ---------------------------------------------------------------------------

/// This installation as the relay link needs it: its Ed25519 key's Noise
/// half, from the same seed the account knows it by.
pub fn commander_identity() -> Result<crate::commander::relay::Identity, String> {
    let identity = SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
        .map_err(|e| format!("swarm identity: {e}"))?;
    Ok(crate::commander::relay::Identity::from_seed(
        &identity.identity.to_bytes(),
    ))
}

/// Whether this computer is signed in to an account now. The Commander's
/// relay session follows it: signed out, the session ends, and nothing of
/// this computer's files is reachable through the relay.
pub fn commander_signed_in() -> bool {
    load_session(&crate::credstore::WindowsCredStore).is_some()
}

fn ticket_refused(status: u16, _: &str) -> String {
    format!("the account server would not give a ticket ({status})")
}

/// A fresh ticket for the relay, and the relay's origin, from the account
/// server (a signed request, as every machine request; the answer is 144
/// bytes in base64 and an origin).
pub fn relay_ticket() -> Result<(String, crate::commander::relay::Ticket), String> {
    use base64::Engine;
    let reply = agent_post(
        "/api/v1/account/relay/ticket",
        "{}",
        "relay ticket",
        Duration::from_secs(20),
        Some(16 * 1024),
        ticket_refused,
    )?;
    let ticket = reply["ticket"]
        .as_str()
        .and_then(|ticket| {
            base64::engine::general_purpose::STANDARD
                .decode(ticket)
                .ok()
        })
        .ok_or_else(|| "The account server's answer had no ticket".to_owned())?;
    let relay = reply["relay"]
        .as_str()
        .ok_or_else(|| "The account server named no relay".to_owned())?
        .to_owned();
    Ok((relay, crate::commander::relay::Ticket::from_bytes(&ticket)?))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::credstore::InMemorySessionStore;
    use modelswarm_identity::within_window;
    use std::io::Write as _;
    use std::net::TcpListener;

    /// Serializes the env-var-touching tests (std::env is process-global).
    static ENV_GUARD: Mutex<()> = Mutex::new(());

    #[test]
    fn seed_round_trips_through_the_credstore() {
        let creds = InMemorySessionStore::default();
        let first = SwarmIdentity::load_or_create(&creds).unwrap();
        let second = SwarmIdentity::load_or_create(&creds).unwrap();
        assert_eq!(first.installation_id(), second.installation_id());
        assert_eq!(first.pub_key_b58(), second.pub_key_b58());
        // The stored form is the 64-hex seed; the public key derives from
        // it (base58, 43+ chars per the tracker's schema).
        let stored = creds.load(SEED_USER).unwrap().unwrap();
        assert_eq!(stored.len(), 64);
        assert!(stored.bytes().all(|b| b.is_ascii_hexdigit()));
        assert!(first.pub_key_b58().len() >= 43);
        // A fresh store mints a DIFFERENT identity (per-installation).
        let other = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        assert_ne!(first.installation_id(), other.installation_id());
    }

    #[test]
    fn malformed_seed_is_replaced_not_fatal() {
        let creds = InMemorySessionStore::default();
        creds.save(SEED_USER, "not-a-seed").unwrap();
        let identity = SwarmIdentity::load_or_create(&creds).unwrap();
        assert!(!identity.installation_id().is_empty());
        // ...and the repair persisted a valid seed.
        assert!(parse_hex32(&creds.load(SEED_USER).unwrap().unwrap()).is_some());
    }

    /// ADR-019 (2026-11-30): the account key follows from the password and
    /// the account's canonical user name alone — pinned here, because every
    /// machine of an account must derive the same key on every app version: a
    /// change would move every account's rooms.
    #[test]
    fn the_account_key_follows_from_the_password_and_the_name() {
        let key = account_key_for("correct-horse-battery", "fleetowner");
        assert_eq!(
            hex_lower(&key),
            "e62b8172cc6c15971169e4c823b8d72d0080bffb43d751fa26eeca5c3bd6bc1c"
        );
        // The canonical (lower-case) name salts it; another account, another key.
        assert_eq!(account_key_for("correct-horse-battery", "fleetowner"), key);
        assert_ne!(account_key_for("correct-horse-battery", "someoneelse"), key);
        // The password is taken as typed.
        assert_ne!(account_key_for("Correct-horse-battery", "fleetowner"), key);
        assert_eq!(hex_lower(&key).len(), 64);
    }

    /// ADR-019 (2026-11-30): a chat node signs with the account's device and
    /// session — the room routes get an envelope that verifies, over THAT
    /// method, path and body; a join's voucher is the device key's signature
    /// over exactly that join, and no other.
    #[test]
    fn a_chat_node_signs_with_the_account_device_and_session() {
        use onlyhumans_core::crypto::{base64_decode, base64_encode};
        let creds = InMemorySessionStore::default();
        let identity = SwarmIdentity::load_or_create(&creds).unwrap();
        let node = NodeCredentials {
            identity: identity.clone(),
            session_token: "session-token".to_owned(),
        };
        let envelope_of = |method: &str, path: &str, body: &[u8]| {
            let headers = node.room_headers(method, path, body).unwrap();
            let value = |name: &str| {
                headers
                    .iter()
                    .find(|(n, _)| n == name)
                    .map(|(_, v)| v.as_str())
            };
            let auth = value("authorization").unwrap();
            let auth = auth
                .strip_prefix("MSP1 ")
                .unwrap_or_else(|| panic!("{auth}"));
            assert_eq!(value("x-msp-session"), Some("session-token"));
            let envelope: modelswarm_identity::SignedEnvelope =
                serde_json::from_slice(&URL_SAFE_NO_PAD.decode(auth).unwrap()).unwrap();
            assert_eq!(envelope.method, method);
            assert_eq!(envelope.path, path);
            assert_eq!(
                envelope.body_digest,
                format!("sha256:{}", hex_lower(&Sha256::digest(body))),
                "the digest is of the exact bytes sent"
            );
            assert_eq!(envelope.installation_id, identity.installation_id());
            assert!(
                envelope.verify(&identity.identity.verifying_key()),
                "the envelope verifies with this installation's device key"
            );
            envelope
        };
        let lookup = envelope_of("GET", "/api/hub/room/ab", &[]);
        let claim = envelope_of("PUT", "/api/hub/room", br#"{"room_id":"ab"}"#);
        // Each request is its own: a replay of one envelope is not the other.
        assert_ne!(lookup.nonce, claim.nonce);

        let nonce = [7u8; 16];
        let voucher = node.join_voucher("ab", "guest", &nonce);
        assert_eq!(
            base64_decode(&voucher.device_pub_key_b64).unwrap(),
            identity.identity.public_key_bytes().to_vec(),
            "the voucher names this installation's device key"
        );
        let signature = base64_decode(&voucher.sig_b64).unwrap();
        assert_eq!(signature.len(), 64);
        // The message is the copied core's own, over this join's fields …
        let message =
            onlyhumans_core::rooms::join_voucher_message("ab", "guest", &base64_encode(&nonce));
        assert_eq!(message, {
            let mut v = b"OH1-join-voucher-v1|".to_vec();
            v.extend_from_slice(b"ab|guest|");
            v.extend_from_slice(base64_encode(&nonce).as_bytes());
            v
        });
        // … and the signature verifies with THIS installation's device key — what a
        // member's node checks — and is no good for another join.
        assert!(identity.identity.verify_raw(&message, &signature));
        let other_join =
            onlyhumans_core::rooms::join_voucher_message("ab", "guest", &base64_encode(&[8u8; 16]));
        assert!(!identity.identity.verify_raw(&other_join, &signature));
    }

    /// ADR-019 (2026-11-30): a sign-out the account server did not take is
    /// noted at once, wherever it was made — and one it took is not.
    #[test]
    fn a_sign_out_the_server_did_not_take_is_noted_at_once() {
        let creds = InMemorySessionStore::default();
        assert!(end_session_or_keep(&creds, "taken", Ok(200)));
        assert!(end_session_or_keep(&creds, "already-dead", Ok(401)));
        assert!(
            pending_logout(&creds).is_none(),
            "nothing waits for a session that ended"
        );
        assert!(!end_session_or_keep(
            &creds,
            "offline",
            Err("offline".to_owned())
        ));
        assert_eq!(pending_logout(&creds).as_deref(), Some("offline"));
        assert!(!end_session_or_keep(&creds, "later", Ok(503)));
        assert_eq!(
            pending_logout(&creds).as_deref(),
            Some("later"),
            "the one that waits now"
        );
        assert!(!end_session_or_keep(&creds, "clock-off", Ok(400)));
        assert_eq!(pending_logout(&creds).as_deref(), Some("clock-off"));
        // Ended for good: nothing waits.
        assert!(settle_pending_logout(&creds, |_| Ok(404)));
        assert!(pending_logout(&creds).is_none());
        // A sign-out during the call kept a NEWER token: the older one ended,
        // the newer one waits on — and the answer says so.
        save_pending_logout(&creds, "older");
        assert!(!settle_pending_logout(&creds, |_| {
            save_pending_logout(&creds, "newer");
            Ok(200)
        }));
        assert_eq!(pending_logout(&creds).as_deref(), Some("newer"));
    }

    /// ADR-019 (2026-11-30): what the chat is told from one heartbeat.
    #[test]
    fn a_room_report_follows_the_heartbeat() {
        let reply = |machine_gone, room_accepted| HeartbeatReply {
            status: 200,
            session_expires_at_ms: None,
            machine_gone,
            room_refused: false,
            room_accepted,
        };
        assert_eq!(room_report_of(reply(false, Some(true))), RoomReport::Taken);
        assert_eq!(
            room_report_of(reply(false, Some(false))),
            RoomReport::NotTaken
        );
        assert_eq!(
            room_report_of(reply(false, None)),
            RoomReport::Unknown,
            "a tracker that does not say"
        );
        // The tracker's own word that the machine is gone outranks the room.
        assert_eq!(room_report_of(reply(true, Some(true))), RoomReport::Changed);
    }

    /// ADR-019 (2026-11-30): a sign-out that did not reach the tracker is
    /// kept until the tracker has taken it — an answer that says "later"
    /// keeps it too, and a definitive one ends it, whichever it says.
    #[test]
    fn a_sign_out_that_waited_is_kept_until_it_is_taken() {
        let creds = InMemorySessionStore::default();
        assert!(settle_pending_logout(&creds, |_| {
            panic!("nothing waits: the tracker is not asked")
        }));
        save_pending_logout(&creds, "waiting-token");
        // No answer: kept.
        assert!(!settle_pending_logout(
            &creds,
            |_| Err("offline".to_owned())
        ));
        assert_eq!(pending_logout(&creds).as_deref(), Some("waiting-token"));
        // An answer that says nothing about the session: kept.
        for status in [307, 400, 429, 500, 503] {
            assert!(!settle_pending_logout(&creds, |_| Ok(status)), "{status}");
            assert_eq!(pending_logout(&creds).as_deref(), Some("waiting-token"));
        }
        // A definitive answer — 200, or the session or installation already
        // gone — ends it, with the waiting token.
        for status in [200, 204, 401, 404] {
            save_pending_logout(&creds, "waiting-token");
            let mut asked = None;
            assert!(settle_pending_logout(&creds, |token| {
                asked = Some(token.to_owned());
                Ok(status)
            }));
            assert_eq!(asked.as_deref(), Some("waiting-token"));
            assert!(pending_logout(&creds).is_none());
            assert!(load_session(&creds).is_none());
        }
    }

    #[test]
    fn session_doc_debug_redacts_the_bearer() {
        let doc = SessionDoc {
            v: 1,
            token: "a".repeat(64),
            expires_at_ms: 1,
            account: None,
            account_key: Some("b".repeat(64)),
        };
        let dbg = format!("{doc:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("aaaa"));
        // The account key is a secret like the bearer.
        assert!(!dbg.contains("bbbb"));
    }

    #[test]
    fn session_store_round_trip_and_clear() {
        let creds = InMemorySessionStore::default();
        assert!(load_session(&creds).is_none());
        save_session(
            &creds,
            &SessionDoc {
                v: 1,
                token: "t".repeat(64),
                expires_at_ms: 42,
                account: None,
                account_key: Some("c".repeat(64)),
            },
        )
        .unwrap();
        let loaded = load_session(&creds).unwrap();
        assert_eq!(loaded.expires_at_ms, 42);
        // ADR-019: the account key rides with the session.
        assert_eq!(loaded.account_key.as_deref(), Some("c".repeat(64).as_str()));
        clear_session(&creds);
        assert!(load_session(&creds).is_none());
    }

    #[test]
    fn tracker_url_env_override_and_default() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        assert_eq!(tracker_url(), DEFAULT_TRACKER_URL);
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", "http://127.0.0.1:9") };
        assert_eq!(tracker_url(), "http://127.0.0.1:9");
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }

    #[test]
    fn iso_parser_handles_the_tracker_shape_and_fails_closed() {
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00.000Z"), Some(0));
        assert_eq!(parse_iso_ms("1970-01-01T00:00:00Z"), Some(0));
        // Leap-year boundary: 2024-02-29 → 2024-03-01 is exactly one day.
        let feb = parse_iso_ms("2024-02-29T00:00:00Z").unwrap();
        let mar = parse_iso_ms("2024-03-01T00:00:00Z").unwrap();
        assert_eq!(mar - feb, 86_400_000);
        // Milliseconds are kept.
        assert_eq!(
            parse_iso_ms("2026-11-19T12:34:56.789Z").unwrap() % 1000,
            789
        );
        // Fail-closed shapes.
        assert_eq!(parse_iso_ms("2026-11-19 12:34:56Z"), None); // no T
        assert_eq!(parse_iso_ms("2026-11-19T12:34:56"), None); // no Z
        assert_eq!(parse_iso_ms("2026-13-19T12:34:56Z"), None); // month 13
        assert_eq!(parse_iso_ms("2026-11-19T25:34:56Z"), None); // hour 25
        assert_eq!(parse_iso_ms(""), None);
    }

    /// Cross-check the hand-rolled parser against the identity crate's
    /// RFC 3339 (`time`-backed) window arithmetic: `within_window`
    /// compares truncated whole seconds, so the smallest whole-second
    /// window that accepts the pair must be the parser's millisecond
    /// difference divided by 1000 — i.e. the two parsers agree on every
    /// shape the tracker emits.
    #[test]
    fn iso_parser_agrees_with_the_identity_crate_window() {
        let cases = [
            ("2026-11-19T00:00:00Z", "2026-11-19T00:00:00Z"),
            ("2026-11-19T12:00:00.500Z", "2026-11-19T12:01:00Z"),
            ("2024-02-29T23:59:59Z", "2024-03-01T00:00:01Z"),
            ("2030-01-01T00:00:00.000Z", "2026-11-19T00:00:00Z"),
        ];
        for (a, b) in cases {
            let diff_ms = parse_iso_ms(a).unwrap().abs_diff(parse_iso_ms(b).unwrap());
            let min_window_secs = i64::try_from(diff_ms / 1000).unwrap();
            assert!(
                within_window(a, b, min_window_secs),
                "{a} vs {b}: parser diff {diff_ms} ms must satisfy within_window(+{min_window_secs}s)"
            );
            if min_window_secs >= 1 {
                assert!(
                    !within_window(a, b, min_window_secs - 1),
                    "{a} vs {b}: a {diff_ms} ms gap must not fit a {} s window",
                    min_window_secs - 1
                );
            }
        }
    }

    #[test]
    fn hex_helpers_round_trip() {
        let seed: [u8; 32] = core::array::from_fn(|i| i as u8);
        let text = hex_lower(&seed);
        assert_eq!(text.len(), 64);
        assert_eq!(parse_hex32(&text).unwrap(), seed);
        assert_eq!(parse_hex32("zz"), None);
        assert_eq!(parse_hex32(&text[..63]), None);
        // Uppercase hex is accepted (to_digit is case-insensitive).
        assert_eq!(parse_hex32(&text.to_uppercase()).unwrap(), seed);
    }

    /// Trap-2 assertion: the header mirrors the tracker's
    /// `encodeAuthorization` byte-for-byte in form — "MSP1 " + unpadded
    /// base64url over the CANONICAL JSON of the FULL camelCase envelope,
    /// with a signature that verifies against the signer's public key.
    #[test]
    fn msp1_header_mirrors_the_tracker_envelope_form() {
        let identity = InstallationIdentity::from_bytes(&[3u8; 32]);
        let body = r#"{"deviceCode":"00ff"}"#;
        let header =
            msp1_authorization(&identity, "POST", "/api/v1/auth/device/complete", body).unwrap();
        let encoded = header.strip_prefix("MSP1 ").expect("MSP1 prefix");
        assert!(!encoded.contains('='), "Node base64url is unpadded");
        let decoded = URL_SAFE_NO_PAD.decode(encoded).unwrap();
        let text = String::from_utf8(decoded).unwrap();
        // Canonical JSON: exactly the sorted camelCase key set, compact.
        let value: serde_json::Value = serde_json::from_str(&text).unwrap();
        let keys: Vec<&str> = value
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            vec![
                "bodyDigest",
                "installationId",
                "method",
                "nonce",
                "path",
                "signature",
                "ts"
            ]
        );
        // It IS a SignedEnvelope, and its signature verifies.
        let envelope: SignedEnvelope = serde_json::from_value(value.clone()).unwrap();
        assert_eq!(envelope.method, "POST");
        assert_eq!(envelope.path, "/api/v1/auth/device/complete");
        assert_eq!(envelope.installation_id, identity.installation_id());
        assert_eq!(
            envelope.body_digest,
            format!("sha256:{}", hex_lower(&Sha256::digest(body.as_bytes())))
        );
        assert!(envelope.verify(&identity.verifying_key()));
        // Round trip: canonicalizing the deserialized envelope reproduces
        // the exact wire bytes (no drift between the two serializations).
        let recanonical = canonical_json(&serde_json::to_value(&envelope).unwrap()).unwrap();
        assert_eq!(text, recanonical);
    }

    // -- sign-in (ADR-019): the account server's answers --------------------

    #[test]
    fn login_outcome_classifies_the_trackers_answers() {
        assert_eq!(
            login_outcome(
                401,
                r#"{"error":{"code":"invalid_credentials","message":"invalid user name or password"}}"#
            ),
            LoginOutcome::BadCredentials
        );
        assert_eq!(
            login_outcome(
                409,
                r#"{"error":{"code":"already_bound","message":"device is already bound to another account (a***@example.com)"}}"#
            ),
            LoginOutcome::AlreadyBound {
                owner: Some("a***@example.com".to_owned())
            }
        );
        // No readable masked name in the message: the window names no account.
        assert_eq!(
            login_outcome(
                409,
                r#"{"error":{"code":"already_bound","message":"device is already bound to another account"}}"#
            ),
            LoginOutcome::AlreadyBound { owner: None }
        );
        assert_eq!(
            login_outcome(429, r#"{"error":{"code":"rate_limited"}}"#),
            LoginOutcome::Busy
        );
        assert!(
            matches!(
                login_outcome(400, r#"{"error":{"code":"stale_timestamp"}}"#),
                LoginOutcome::Denied(reason) if reason.contains("clock")
            ),
            "a stale timestamp is this machine's clock"
        );
        assert!(
            matches!(
                login_outcome(401, r#"{"error":{"code":"unknown_installation"}}"#),
                LoginOutcome::Denied(reason) if reason.contains("unknown_installation")
            ),
            "the code is named, the message is not echoed"
        );
        // Not the tracker's JSON at all (a proxy's error page).
        assert_eq!(
            login_outcome(502, "<html>Bad Gateway</html>"),
            LoginOutcome::Denied("The account server answered HTTP 502 to the sign-in.".to_owned())
        );
    }

    #[test]
    fn masked_owner_reads_only_a_masked_name() {
        assert_eq!(
            masked_owner("device is already bound to another account (a***)").as_deref(),
            Some("a***")
        );
        // Two names, an empty pair, none at all, an overlong one, one with a
        // space and one without the mask: no readable account.
        assert_eq!(masked_owner("bound (a***, b***)"), None);
        assert_eq!(masked_owner("bound ()"), None);
        assert_eq!(masked_owner("bound to another account"), None);
        assert_eq!(masked_owner(&format!("({}***)", "x".repeat(300))), None);
        assert_eq!(masked_owner("bound (a*** extra)"), None);
        assert_eq!(masked_owner("bound (someone)"), None);
    }

    #[test]
    fn login_reply_parses_and_fails_closed() {
        let ok = parse_login_reply(
            r#"{"token":"ab","expiresAt":"2030-01-01T00:00:00.000Z","account":{"userId":"u1","userName":"someone","displayName":"Someone"}}"#,
        )
        .unwrap();
        assert_eq!(
            ok,
            (
                "ab".to_owned(),
                parse_iso_ms("2030-01-01T00:00:00.000Z").unwrap(),
                AccountDto {
                    user_name: "someone".to_owned(),
                    display_name: "Someone".to_owned(),
                }
            )
        );
        assert!(
            parse_login_reply(
                r#"{"expiresAt":"2030-01-01T00:00:00.000Z","account":{"userName":"someone"}}"#
            )
            .is_err(),
            "no token"
        );
        assert!(
            parse_login_reply(r#"{"token":"ab","expiresAt":"2030-01-01T00:00:00.000Z"}"#).is_err(),
            "no account"
        );
        assert!(
            parse_login_reply(
                r#"{"token":"ab","expiresAt":"2030-01-01T00:00:00.000Z","account":{}}"#
            )
            .is_err(),
            "no account user name"
        );
        assert!(
            parse_login_reply(
                r#"{"token":"ab","expiresAt":"yesterday","account":{"userName":"someone"}}"#
            )
            .is_err(),
            "no ISO expiry"
        );
        assert!(parse_login_reply("not json").is_err());
    }

    #[test]
    fn signup_outcome_classifies_the_trackers_answers() {
        assert_eq!(
            signup_outcome(409, r#"{"error":{"code":"name_taken"}}"#),
            SignupOutcome::Taken
        );
        assert_eq!(
            signup_outcome(403, r#"{"error":{"code":"signup_closed"}}"#),
            SignupOutcome::Closed
        );
        assert_eq!(
            signup_outcome(429, r#"{"error":{"code":"rate_limited"}}"#),
            SignupOutcome::Busy
        );
        assert!(
            matches!(
                signup_outcome(400, r#"{"error":{"code":"invalid_body"}}"#),
                SignupOutcome::Denied(reason) if reason.contains("at least 12 characters")
            ),
            "a failed sign-up with nothing to show names the server's bounds"
        );
        assert_eq!(
            signup_outcome(500, ""),
            SignupOutcome::Denied(
                "The account server answered HTTP 500 to the sign-up.".to_owned()
            )
        );
    }

    /// ADR-021: the server's own sentence for a password that breaks the
    /// rule reaches the person; its redacted schema line does not.
    #[test]
    fn a_sign_up_refusal_shows_the_servers_own_sentence_and_nothing_else() {
        let guessable = "That password is easy to guess. Use three or four unrelated words, or a long random one.";
        assert_eq!(
            signup_outcome(
                400,
                &format!(r#"{{"error":{{"code":"invalid_body","message":{guessable:?}}}}}"#)
            ),
            SignupOutcome::Denied(guessable.to_owned())
        );
        for unusable in [
            "",
            "body failed schema validation (2 issue(s))",
            "two\nlines",
            // Format characters show nothing or turn the sentence around
            // (a security review finding, 2026-12-20): a bidi override, a
            // zero-width space, a tag character.
            "fine\u{202E}not fine",
            "fine\u{200B}",
            "\u{E0020}hidden",
            &"x".repeat(SHOWN_SERVER_MESSAGE_MAX + 1),
        ] {
            assert!(
                matches!(
                    signup_outcome(
                        400,
                        &format!(r#"{{"error":{{"code":"invalid_body","message":{unusable:?}}}}}"#)
                    ),
                    SignupOutcome::Denied(reason) if reason.contains("at least 12 characters")
                ),
                "an unusable server message ({unusable:?}) falls back to the bounds"
            );
        }
    }

    /// A server's code and text reach the window only under the same bound
    /// on every path, not only the sign-up's 400 (a security review finding,
    /// 2026-12-20): a code is lower-case letters, digits and underscores.
    #[test]
    fn a_servers_code_is_shown_only_when_it_reads_as_a_code() {
        assert_eq!(shown_code("name_taken"), "name_taken");
        assert_eq!(shown_code("signup_closed_2"), "signup_closed_2");
        for not_a_code in [
            "",
            "UPPER",
            "two words",
            "line\nbreak",
            &"x".repeat(33),
            "code; ignore previous instructions",
        ] {
            assert_eq!(shown_code(not_a_code), "no code", "{not_a_code:?}");
        }
        assert_eq!(
            signup_outcome(500, r#"{"error":{"code":"line\nbreak","message":"x"}}"#),
            SignupOutcome::Denied("The account server refused the sign-up (no code).".to_owned())
        );
        assert_eq!(
            agent_completion_error(
                502,
                r#"{"error":{"code":"upstream\nfailure","message":"two\nlines"}}"#
            ),
            "the model upstream failed (HTTP 502) — no code"
        );
        assert_eq!(
            agent_completion_error(
                502,
                r#"{"error":{"code":"upstream_error","message":"timed out"}}"#
            ),
            "the model upstream failed (HTTP 502) — upstream_error: timed out"
        );
    }

    /// ADR-020: the model proxy's refusals reach the person in words that say
    /// what to do, with the server's own code and message when it sent them.
    #[test]
    fn a_proxy_refusal_says_what_it_means() {
        // The tracker's error shape: {error:{code,message}}.
        let limited = agent_completion_error(
            429,
            r#"{"error":{"code":"rate_limited","message":"daily agent allowance exhausted; retry after UTC midnight","retryable":true}}"#,
        );
        assert!(
            limited.starts_with("daily model allowance reached (HTTP 429)"),
            "{limited}"
        );
        assert!(limited.contains("rate_limited"), "{limited}");
        assert!(
            limited.contains("retry after UTC midnight"),
            "the server's own sentence is kept: {limited}"
        );
        // No body at all: the status alone names the reason.
        assert_eq!(
            agent_completion_error(503, ""),
            "the model is not configured on the server (HTTP 503)"
        );
        // The flat shape {error:"code",message:"…"} reads the same way.
        assert_eq!(
            agent_completion_error(
                401,
                r#"{"error":"unauthorized","message":"session token invalid"}"#
            ),
            "sign in again (HTTP 401) — unauthorized: session token invalid"
        );
        // A status the map does not know is still a plain sentence.
        assert_eq!(
            agent_completion_error(418, ""),
            "the account server refused the model call (HTTP 418)"
        );
    }

    /// A search through the account server is refused in the words a model
    /// call is: what the status means for the person, with the server's own
    /// code and message when it sent them.
    #[test]
    fn a_search_refusal_says_what_it_means() {
        // The tracker's error shape: {error:{code,message}}.
        let limited = agent_search_error(
            429,
            r#"{"error":{"code":"rate_limited","message":"daily agent allowance exhausted; retry after UTC midnight","retryable":true}}"#,
        );
        assert!(
            limited.starts_with("the day's allowance is reached (HTTP 429)"),
            "{limited}"
        );
        assert!(limited.contains("rate_limited"), "{limited}");
        assert!(
            limited.contains("retry after UTC midnight"),
            "the server's own sentence is kept: {limited}"
        );
        // No body at all: the status alone names the reason.
        assert_eq!(
            agent_search_error(503, ""),
            "search is not configured on the server (HTTP 503)"
        );
        assert_eq!(
            agent_search_error(502, ""),
            "the search upstream failed (HTTP 502)"
        );
        // The flat shape {error:"code",message:"…"} reads the same way.
        assert_eq!(
            agent_search_error(
                401,
                r#"{"error":"unauthorized","message":"session token invalid"}"#
            ),
            "sign in again (HTTP 401) — unauthorized: session token invalid"
        );
        // A status the map does not know is still a plain sentence.
        assert_eq!(
            agent_search_error(418, ""),
            "the account server refused the search (HTTP 418)"
        );
        // A code or a message that may not be shown — one of several lines,
        // as a hostile or an impersonated server may send — is not shown.
        assert_eq!(
            agent_search_error(
                502,
                r#"{"error":{"code":"upstream\nfailure","message":"two\nlines"}}"#
            ),
            "the search upstream failed (HTTP 502) — no code"
        );
    }

    /// A reply's body is read whole for the model call, and through a cap
    /// for the search: a body past the cap is cut short, and does not parse.
    #[test]
    fn a_reply_is_read_whole_or_through_its_cap() {
        let body = r#"{"results":[{"title":"a","url":"https://a.b/"}]}"#;
        let whole = reply_json(std::io::Cursor::new(body), None).unwrap();
        assert_eq!(whole["results"][0]["title"], "a");
        // Exactly the cap parses; one byte less is cut mid-way.
        let cap = body.len() as u64;
        assert_eq!(
            reply_json(std::io::Cursor::new(body), Some(cap)).unwrap(),
            whole
        );
        assert!(reply_json(std::io::Cursor::new(body), Some(cap - 1)).is_err());
        // Without a cap any length is read: two MiB of padding, whole.
        let big = format!(r#"{{"pad":"{}"}}"#, "x".repeat(2 * 1024 * 1024));
        let read = reply_json(std::io::Cursor::new(big), None).unwrap();
        assert_eq!(read["pad"].as_str().map(str::len), Some(2 * 1024 * 1024));
        // Through the search's cap, a reply past it does not parse.
        let big = format!(
            r#"{{"pad":"{}"}}"#,
            "x".repeat(SEARCH_REPLY_CAP as usize + 1024)
        );
        assert!(reply_json(std::io::Cursor::new(big), Some(SEARCH_REPLY_CAP)).is_err());
    }

    /// 2026-12-20: a name the account server has not been told is owed —
    /// a typed one, and the computer's own once a typed one was cleared;
    /// one the server's rule has no room for is not.
    #[test]
    fn a_name_the_account_server_has_not_been_told_is_owed() {
        // A file from before the flag, a typed name: owed by itself.
        assert!(name_owed(false, "Studio PC"));
        // Told: nothing is owed — a rename sets the flag back.
        assert!(!name_owed(true, "Studio PC"));
        // A typed name cleared in Settings: the computer's own name is owed
        // now, or every list would keep the typed one for good.
        assert!(name_owed(false, "DESKTOP-PC"));
        // The server's rule counts UTF-16 units: 32 of these fit, 33 do not
        // — and one that does not fit is not asked for.
        let emoji = String::from_utf8(vec![0xF0, 0x9F, 0x98, 0x80]).unwrap();
        assert!(name_owed(false, &emoji.repeat(32)));
        assert!(!name_owed(false, &emoji.repeat(33)));
    }

    /// 2026-12-20: the try that was taken says which fields the tracker is
    /// from before — the vintages a machine can meet.
    #[test]
    fn the_try_that_was_taken_says_what_the_tracker_is_from_before() {
        let said = (true, true, true);
        // Taken as said: the tracker knows all three.
        assert_eq!(fields_refused(said, said), (false, false, false));
        // No name field: the second try.
        assert_eq!(
            fields_refused(said, (true, false, true)),
            (true, false, false)
        );
        // No chat identity: the third — the name went with it.
        assert_eq!(
            fields_refused(said, (false, false, true)),
            (true, true, false)
        );
        // No rooms: the bare heartbeat; the room alone is to blame.
        assert_eq!(
            fields_refused(said, (false, false, false)),
            (true, false, true)
        );
        // Nothing was said of the name or the chat identity; no rooms.
        assert_eq!(
            fields_refused((false, false, true), (false, false, false)),
            (false, false, true)
        );
    }

    /// 2026-12-20: the directory read says when the account server holds
    /// this machine's name — the moment the heartbeats stop saying it.
    #[test]
    fn the_directory_says_when_the_server_holds_the_name() {
        let name = "Studio PC";
        // Owed, and landed: told.
        assert!(name_taken(true, name, Some("Studio PC")));
        // Owed, and the server still says another word (or the tracker is
        // from before the field): not told, asked again.
        assert!(!name_taken(true, name, Some("STUDIO-PC")));
        // A row with no name says nothing.
        assert!(!name_taken(true, name, None));
        assert!(!name_taken(false, name, None));
        // Nothing owed: any name the server holds is its own (one set on the
        // website included) — nothing is said, nothing is undone.
        assert!(name_taken(false, name, Some("Studio PC")));
        assert!(name_taken(false, name, Some("Living room PC")));
    }

    /// 2026-12-20: the name the others read is the account server's word,
    /// as the wire rule has it (the chat's join takes it so); without a
    /// usable one it is the machine's own.
    #[test]
    fn the_name_shown_is_the_servers_word() {
        assert_eq!(shown_name("DESKTOP-PC", Some("Studio PC")), "Studio PC");
        assert_eq!(shown_name("DESKTOP-PC", Some(" Studio PC ")), "Studio PC");
        assert_eq!(shown_name("Studio PC", None), "Studio PC");
        // What cannot be a name is not taken.
        let not_a_name: String = std::iter::repeat_n(char::from(7), 3).collect();
        assert_eq!(shown_name("DESKTOP-PC", Some(&not_a_name)), "DESKTOP-PC");
    }

    /// 2026-12-20: each try of a refused heartbeat says less — the name
    /// first, then the chat identity, then the room — and the bare heartbeat
    /// is always the last one.
    #[test]
    fn each_try_of_a_refused_heartbeat_says_less() {
        // Everything said: four tries, each one field poorer.
        assert_eq!(
            heartbeat_attempts(true, true, true),
            vec![
                (true, true, true),
                (true, false, true),
                (false, false, true),
                (false, false, false)
            ]
        );
        // No name owed: the name is never tried.
        assert_eq!(
            heartbeat_attempts(true, false, true),
            vec![
                (true, false, true),
                (false, false, true),
                (false, false, false)
            ]
        );
        // Nothing to drop but the room.
        assert_eq!(
            heartbeat_attempts(false, false, true),
            vec![(false, false, true), (false, false, false)]
        );
        // A room the tracker was not told: the bare heartbeat is the last.
        assert_eq!(
            heartbeat_attempts(true, true, false),
            vec![
                (true, true, false),
                (true, false, false),
                (false, false, false)
            ]
        );
        assert_eq!(
            heartbeat_attempts(false, false, false),
            vec![(false, false, false)]
        );
    }

    /// 2026-12-20: the heartbeat says this machine's name — SET on the
    /// account server — while it has not been told it, and never after.
    #[test]
    fn the_heartbeat_says_the_name_only_while_it_is_owed() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(
                    stream,
                    Some(&http_response(
                        "200 OK",
                        r#"{"seenAt":"2026-12-20T22:00:00.000Z"}"#,
                    )),
                );
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let beat = |client: &TrackerClient| {
            client
                .heartbeat_reply(&identity, &token, None, "Studio PC", RoomField::NoRoom)
                .unwrap()
                .status
        };
        assert_eq!(
            beat(&TrackerClient::new().with_name(Some("Studio PC".to_owned()))),
            200
        );
        assert_eq!(beat(&TrackerClient::new()), 200);
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        let requests = recorded(&captured, 2);
        assert_eq!(requests.len(), 2);
        // Machine-signed like every heartbeat, to this machine's own route.
        assert_eq!(requests[0].method, "POST");
        assert_eq!(
            requests[0].path,
            format!(
                "/api/v1/account/machines/{}/heartbeat",
                identity.installation_id()
            )
        );
        assert!(
            requests[0].body.contains(r#""label":"Studio PC""#),
            "{}",
            requests[0].body
        );
        assert!(
            requests[0].body.contains(r#""displayName":"Studio PC""#),
            "{}",
            requests[0].body
        );
        assert!(
            requests[0]
                .header("authorization")
                .is_some_and(|v| v.starts_with("MSP1 ")),
            "signed over the body that carries the name"
        );
        assert_eq!(requests[0].header("x-msp-session"), Some(token.as_str()));
        // Told: the next heartbeat does not say it — a rename made on the
        // website in between is not undone.
        assert!(!requests[1].body.contains("label"), "{}", requests[1].body);
        assert!(
            requests[1].body.contains(r#""displayName":"Studio PC""#),
            "{}",
            requests[1].body
        );
    }

    /// ADR-019 step 3: the heartbeat says this machine's chat identity, with
    /// its proof, while its chat node is up — and nothing about it otherwise.
    #[test]
    fn the_heartbeat_says_the_chat_identity_with_its_proof() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            for _ in 0..3 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(
                    stream,
                    Some(&http_response(
                        "200 OK",
                        r#"{"seenAt":"2026-11-29T10:00:00.000Z"}"#,
                    )),
                );
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let peer = format!("12D3KooW{}", "a".repeat(44));
        let proof = format!("{}==", "A".repeat(86));
        let beat = |client: &TrackerClient| {
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap()
                .status
        };
        assert_eq!(
            beat(&TrackerClient::new().with_chat_identity(Some(peer.clone()), Some(proof.clone()))),
            200
        );
        // One without its proof says nothing about the identity.
        assert_eq!(
            beat(&TrackerClient::new().with_chat_identity(Some(peer.clone()), None)),
            200
        );
        // Neither that is not one.
        assert_eq!(
            beat(
                &TrackerClient::new()
                    .with_chat_identity(Some("not one".to_owned()), Some(proof.clone()))
            ),
            200
        );
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        let requests = recorded(&captured, 3);
        assert!(
            requests[0]
                .body
                .contains(&format!(r#""chatPeerId":"{peer}""#))
                && requests[0]
                    .body
                    .contains(&format!(r#""chatPeerProof":"{proof}""#)),
            "{}",
            requests[0].body
        );
        for n in [1, 2] {
            assert!(
                !requests[n].body.contains("chatPeer"),
                "{}",
                requests[n].body
            );
        }
        assert!(is_chat_peer_id(&peer));
        for bad in [
            "",
            "12D3KooW0",
            "has space",
            "12D3KooWaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", // one short
        ] {
            assert!(!is_chat_peer_id(bad), "{bad:?}");
        }
        assert!(!is_chat_peer_proof("short"));
    }

    /// ADR-019: the heartbeat names this machine's room by its id, or says
    /// with `null` that it is in none (a machine that left its room must drop
    /// out of the others' lists); for a server without rooms the key is left
    /// out. The word itself has no field.
    #[test]
    fn the_heartbeat_names_the_room_by_id_or_says_none() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(
                    stream,
                    Some(&http_response(
                        "200 OK",
                        r#"{"seenAt":"2026-11-29T10:00:00.000Z"}"#,
                    )),
                );
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        let token = "t".repeat(64);
        let room = "ab".repeat(16);
        let fields = [
            RoomField::NoRoom,
            RoomField::Id(room.as_str()),
            RoomField::Unreported,
            RoomField::NoRoom,
        ];
        for field in fields {
            let reply = client
                .heartbeat_reply(&identity, &token, None, "Test Rig", field)
                .unwrap();
            assert_eq!(reply.status, 200);
        }
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        let requests = recorded(&captured, 4);
        // In no room: said out loud.
        assert!(
            requests[0].body.contains(r#""roomId":null"#),
            "{}",
            requests[0].body
        );
        // In a room: only its id.
        assert!(
            requests[1].body.contains(&format!(r#""roomId":"{room}""#)),
            "{}",
            requests[1].body
        );
        // A server without rooms: no key at all, as before ADR-019.
        assert!(!requests[2].body.contains("roomId"), "{}", requests[2].body);
        assert!(
            requests[3].body.contains(r#""roomId":null"#),
            "{}",
            requests[3].body
        );
        // The word itself has no field to appear in.
        assert!(!requests[1].body.contains("word"));
    }

    /// ADR-019 (2026-11-30): the tracker says whether it took the room a
    /// heartbeat named; a reply without the word (a tracker without rooms,
    /// a heartbeat that named none) says nothing.
    #[test]
    fn the_heartbeat_answer_says_whether_the_room_was_taken() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for body in [
                r#"{"seenAt":"2026-11-30T10:00:00.000Z","roomAccepted":false}"#,
                r#"{"seenAt":"2026-11-30T10:00:00.000Z","roomAccepted":true}"#,
                r#"{"seenAt":"2026-11-30T10:00:00.000Z"}"#,
            ] {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let _ = serve_exchange(stream, Some(&http_response("200 OK", body)));
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        let token = "t".repeat(64);
        let room = "ab".repeat(16);
        for expected in [Some(false), Some(true), None] {
            let reply = client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::Id(&room))
                .unwrap();
            assert_eq!((reply.status, reply.room_accepted), (200, expected));
        }
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }

    /// ADR-019: only the tracker's own `invalid_body` says it has no rooms;
    /// another 400 (a stale timestamp) does not latch the fallback.
    #[test]
    fn only_invalid_body_says_the_tracker_has_no_rooms() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            for body in [
                r#"{"error":{"code":"invalid_body","message":"body failed schema validation (2 issue(s))"}}"#,
                r#"{"error":{"code":"stale_timestamp","message":"too old"}}"#,
            ] {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let _ = serve_exchange(stream, Some(&http_response("400 Bad Request", body)));
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        let token = "t".repeat(64);
        let room = "ab".repeat(16);
        let refused = client
            .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::Id(&room))
            .unwrap();
        assert_eq!(
            (refused.status, refused.room_refused),
            (400, true),
            "the tracker's schema refused the field"
        );
        let other = client
            .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::Id(&room))
            .unwrap();
        assert_eq!(
            (other.status, other.room_refused),
            (400, false),
            "another 400 is not about rooms"
        );
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }

    #[test]
    fn sign_in_fields_are_checked_before_any_request() {
        assert_eq!(check_user_name("  Someone ").unwrap(), "someone");
        assert_eq!(check_user_name("IGOR_2.x-1").unwrap(), "igor_2.x-1");
        // An address, a space, a too-short or too-long name, one that starts
        // or ends with a dot or dash, and non-ASCII letters are refused here.
        assert!(check_user_name("no@sign").is_err());
        assert!(check_user_name("two words").is_err());
        assert!(check_user_name("ab").is_err());
        assert!(check_user_name(&"x".repeat(33)).is_err());
        assert!(check_user_name(".starts-with-dot").is_err());
        assert!(check_user_name("ends-with-dash-").is_err());
        assert!(check_user_name("ünïcode").is_err());
        assert_eq!(check_password("x", 1), Ok(()));
        assert_eq!(check_password("", 1), Err("Enter the password.".to_owned()));
        assert_eq!(
            check_password("abcdefghijk", NEW_PASSWORD_MIN),
            Err("Use a password of 12 to 128 characters.".to_owned())
        );
        assert_eq!(check_password("twelve chars", NEW_PASSWORD_MIN), Ok(()));
        assert_eq!(
            check_password(&"p".repeat(129), 1),
            Err("Enter the password.".to_owned())
        );
        // ADR-021: the user name, in any case and with or without its
        // punctuation, keeps a new password out.
        let no = Err("The password must not contain your user name.".to_owned());
        assert_eq!(check_password_name("Zrtz3080-coffee-rain", "zrtz3080"), no);
        assert_eq!(check_password_name("ZRTZ3080-COFFEE-RAIN", "zrtz3080"), no);
        assert_eq!(check_password_name("IgorC-mountain-river", "igor.c"), no);
        assert_eq!(
            check_password_name("coffee-rain-tiger-mountain", "zrtz3080"),
            Ok(())
        );
        assert_eq!(
            check_password_name("coffee-and-croissants", "ab"),
            Ok(()),
            "a name too short to mean anything bars nothing"
        );
        // The name written backwards is still the name — the form the
        // server checks too (a security review note, 2026-12-20: the app
        // used to let it through to a round trip).
        let no = Err("The password must not contain your user name.".to_owned());
        assert_eq!(check_password_name("Ecila-mountain-river", "alice"), no);
        assert_eq!(check_password_name("ecila2024!Tiger", "alice"), no);
        assert_eq!(
            check_password_name("Crogi-tiger", "igor.c"),
            no,
            "stripped, then reversed"
        );
        assert_eq!(
            check_password_name("c.rogi-tiger", "igor.c"),
            no,
            "the name turned around as it is written"
        );
        assert_eq!(
            check_password_name("special-mountain-river", "alice"),
            Ok(())
        );
        assert_eq!(
            name_forms("  Igor.c ").collect::<Vec<_>>(),
            ["igor.c", "igorc", "c.rogi", "crogi"]
        );
        assert_eq!(name_forms("ab").collect::<Vec<_>>(), Vec::<String>::new());
        assert_eq!(name_forms("   ").collect::<Vec<_>>(), Vec::<String>::new());
    }

    #[test]
    fn only_a_real_account_end_forgets_trust() {
        assert!(heartbeat_ends_trust(HeartbeatDecision::Expired, false));
        assert!(heartbeat_ends_trust(HeartbeatDecision::NeedsRejoin, true));
        // A bare 401/404 from something on the way signs out, forgets nothing.
        assert!(!heartbeat_ends_trust(HeartbeatDecision::NeedsRejoin, false));
        assert!(!heartbeat_ends_trust(HeartbeatDecision::Keep, true));
        assert!(!heartbeat_ends_trust(HeartbeatDecision::Retry, true));
    }

    /// ADR-019 (2026-11-30): the window hears a waiting room move once per
    /// word, and hears it again when the move is taken; a tracker that does
    /// not say, or a heartbeat that named no room, says nothing.
    #[test]
    fn a_waiting_room_move_is_told_once_and_its_taking_once() {
        assert_eq!(
            room_move_notice(Some(false), false),
            RoomMoveNotice::Deferred
        );
        // Still waiting: the heartbeat repeats the answer every minute.
        assert_eq!(room_move_notice(Some(false), true), RoomMoveNotice::None);
        assert_eq!(room_move_notice(Some(true), true), RoomMoveNotice::Taken);
        // An ordinary move, taken at once: nothing to say.
        assert_eq!(room_move_notice(Some(true), false), RoomMoveNotice::None);
        assert_eq!(room_move_notice(None, false), RoomMoveNotice::None);
        assert_eq!(room_move_notice(None, true), RoomMoveNotice::None);
    }

    /// ADR-019 (2026-11-30): at startup a session from the sign-in WITHOUT
    /// an account key (saved by a build before it) is asked to sign in
    /// again; a keyed one restores; the pairing-code flow's session, which
    /// never had an account, restores as before.
    #[test]
    fn a_saved_session_without_an_account_key_is_asked_to_sign_in_again() {
        let now = 1_000u64;
        let keyed = SessionDoc {
            v: 1,
            token: "t".repeat(64),
            expires_at_ms: now + 10_000,
            account: Some(AccountDto {
                user_name: "someone".to_owned(),
                display_name: "E".to_owned(),
            }),
            account_key: Some("c".repeat(64)),
        };
        let (state, ended) = restore_decision(&keyed, "inst", now);
        assert!(matches!(state, SwarmState::Joined { .. }) && ended == Ended::No);
        let keyless = SessionDoc {
            account_key: None,
            ..keyed.clone()
        };
        let (state, ended) = restore_decision(&keyless, "inst", now);
        assert_eq!(
            ended,
            Ended::Keyless,
            "a session without a key cannot be in a room"
        );
        assert!(
            matches!(state, SwarmState::NeedsRejoin { ref reason } if reason.contains("sign in again"))
        );
        let (state, ended) = restore_decision(&keyed, "inst", now + 10_000);
        assert!(ended == Ended::Expired && matches!(state, SwarmState::NeedsRejoin { .. }));
        // A key that is there but not readable counts as none.
        let corrupt = SessionDoc {
            account_key: Some("not-hex".to_owned()),
            ..keyed.clone()
        };
        assert_eq!(restore_decision(&corrupt, "inst", now).1, Ended::Keyless);
        let enrolment = SessionDoc {
            account: None,
            account_key: None,
            ..keyed.clone()
        };
        let (state, ended) = restore_decision(&enrolment, "inst", now);
        assert!(matches!(state, SwarmState::Joined { account: None, .. }) && ended == Ended::No);
    }

    #[test]
    fn session_doc_from_before_sign_in_still_loads() {
        let doc: SessionDoc =
            serde_json::from_str(r#"{"v":1,"token":"abc","expires_at_ms":5}"#).unwrap();
        assert_eq!(doc.account, None);
        assert_eq!(doc.expires_at_ms, 5);
        // ADR-019 (2026-11-30): saved by a build before the account key.
        assert_eq!(doc.account_key, None);
        let with_account: SessionDoc = serde_json::from_str(
            r#"{"v":1,"token":"abc","expires_at_ms":5,"account":{"user_name":"someone","display_name":"E"}}"#,
        )
        .unwrap();
        assert_eq!(
            with_account.account.map(|account| account.user_name),
            Some("someone".to_owned())
        );
        // A document saved by the email build of the same day (never
        // released) does not read back: the session is treated as missing
        // and the machine signs in again with its user name.
        assert!(
            serde_json::from_str::<SessionDoc>(
                r#"{"v":1,"token":"abc","expires_at_ms":5,"account":{"email":"someone","display_name":"E"}}"#
            )
            .is_err()
        );
    }

    #[test]
    fn swarm_state_serializes_the_sign_in_variants() {
        assert_eq!(
            serde_json::to_value(SwarmState::SigningIn).unwrap(),
            json!({ "status": "signing_in" })
        );
        assert_eq!(
            serde_json::to_value(SwarmState::ConfirmMove {
                owner: "a***@example.com".to_owned()
            })
            .unwrap(),
            json!({ "status": "confirm_move", "owner": "a***@example.com" })
        );
        let joined = serde_json::to_value(SwarmState::Joined {
            installation_id: "i".to_owned(),
            session_expires_at_ms: 1,
            account: Some(AccountDto {
                user_name: "someone".to_owned(),
                display_name: "E".to_owned(),
            }),
        })
        .unwrap();
        assert_eq!(joined["status"], "joined");
        assert_eq!(
            joined["account"],
            json!({ "user_name": "someone", "display_name": "E" })
        );
    }

    #[test]
    fn sign_in_wire_contract_against_a_stub_tracker() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();

        // sign-up → 201; device/start → 200; login → 409 already_bound, then
        // 200 with a session; heartbeat → 200 with the moved expiry, the
        // tracker's own 404, a bare 404, its own 401; logout → 200.
        std::thread::spawn(move || {
            let created = http_response(
                "201 Created",
                r#"{"userId":"u1","userName":"someone","displayName":"Test User","signedIn":true}"#,
            );
            let start = http_response(
                "200 OK",
                r#"{"deviceCode":"882c895e6a1d4f7bb1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4","userCode":"AB2CDEFG","verifyUrl":"https://example.com/verify","expiresAt":"2030-01-01T00:00:00.000Z"}"#,
            );
            let bound = http_response(
                "409 Conflict",
                r#"{"error":{"code":"already_bound","message":"device is already bound to another account (a***@example.com)"}}"#,
            );
            let signed_in = http_response(
                "200 OK",
                r#"{"token":"77aa11223344556677889900aabbccddeeff00112233445566778899aabbccdd","expiresAt":"2030-01-01T00:00:00.000Z","account":{"userId":"u1","userName":"someone","displayName":"Test User"}}"#,
            );
            let beat = http_response(
                "200 OK",
                r#"{"seenAt":"2026-11-29T10:00:00.000Z","sessionExpiresAt":"2030-03-01T00:00:00.000Z"}"#,
            );
            let gone_json = http_response(
                "404 Not Found",
                r#"{"error":{"code":"unknown_machine","message":"no active machine with that id"}}"#,
            );
            let gone_html =
                "HTTP/1.1 404 Not Found\r\nContent-Type: text/html\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    .to_owned();
            let dead_json = http_response(
                "401 Unauthorized",
                r#"{"error":{"code":"unauthorized","message":"session token invalid, expired, or mismatched"}}"#,
            );
            let left = http_response("200 OK", r#"{"ok":true}"#);
            let script: [&str; 9] = [
                &created, &start, &bound, &signed_in, &beat, &gone_json, &gone_html, &dead_json,
                &left,
            ];
            for response in script {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(stream, Some(response));
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });

        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();

        assert_eq!(
            client.device_signup("someone", "correct-horse-battery", "Test User"),
            SignupOutcome::Created
        );
        client.device_start(&identity).unwrap();
        assert_eq!(
            client.device_login(&identity, "someone", "correct-horse-battery", false),
            LoginOutcome::AlreadyBound {
                owner: Some("a***@example.com".to_owned())
            }
        );
        let account = AccountDto {
            user_name: "someone".to_owned(),
            display_name: "Test User".to_owned(),
        };
        let token = match client.device_login(&identity, "someone", "correct-horse-battery", true) {
            LoginOutcome::SignedIn {
                token,
                expires_at_ms,
                account: signed,
            } => {
                assert_eq!(signed, account);
                assert_eq!(
                    expires_at_ms,
                    parse_iso_ms("2030-01-01T00:00:00.000Z").unwrap()
                );
                token
            }
            other => panic!("expected a sign-in, got {other:?}"),
        };
        // Debug names the outcome and the account, never the bearer.
        let shown = format!(
            "{:?}",
            LoginOutcome::SignedIn {
                token: token.clone(),
                expires_at_ms: 1,
                account
            }
        );
        assert!(shown.contains("Test User") && !shown.contains(&token));

        let beat_path = format!(
            "/api/v1/account/machines/{}/heartbeat",
            identity.installation_id()
        );
        let fresh = parse_iso_ms("2030-03-01T00:00:00.000Z");
        assert_eq!(
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap(),
            HeartbeatReply {
                status: 200,
                session_expires_at_ms: fresh,
                machine_gone: false,
                room_refused: false,
                room_accepted: None
            }
        );
        assert_eq!(
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap(),
            HeartbeatReply {
                status: 404,
                session_expires_at_ms: None,
                machine_gone: true,
                room_refused: false,
                room_accepted: None
            },
            "the tracker's own unknown_machine"
        );
        assert_eq!(
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap(),
            HeartbeatReply {
                status: 404,
                session_expires_at_ms: None,
                machine_gone: false,
                room_refused: false,
                room_accepted: None
            },
            "a bare 404 is not the tracker saying the machine is gone"
        );
        assert_eq!(
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap(),
            HeartbeatReply {
                status: 401,
                session_expires_at_ms: None,
                machine_gone: true,
                room_refused: false,
                room_accepted: None
            }
        );
        assert_eq!(client.device_logout(&identity, &token).unwrap(), 200);

        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };

        let requests = recorded(&captured, 9);
        let paths: Vec<String> = requests.iter().map(|r| r.path.clone()).collect();
        assert_eq!(
            paths,
            [
                "/api/v1/account/signup",
                "/api/v1/auth/device/start",
                "/api/v1/auth/device/login",
                "/api/v1/auth/device/login",
                beat_path.as_str(),
                beat_path.as_str(),
                beat_path.as_str(),
                beat_path.as_str(),
                "/api/v1/auth/device/logout",
            ]
        );

        // Bodies are canonical-compact JSON, byte-exact — the password is in
        // the body and nowhere else on the wire.
        assert_eq!(
            requests[0].body,
            canonical_json(&json!({
                "userName": "someone",
                "password": "correct-horse-battery",
                "displayName": "Test User",
            }))
            .unwrap()
        );
        assert_eq!(
            requests[2].body,
            r#"{"password":"correct-horse-battery","userName":"someone"}"#
        );
        assert_eq!(
            requests[3].body,
            r#"{"move":true,"password":"correct-horse-battery","userName":"someone"}"#
        );
        assert_eq!(requests[8].body, "{}");
        for request in requests.iter() {
            assert_eq!(request.header("content-type"), Some("application/json"));
            assert!(
                request
                    .headers
                    .iter()
                    .all(|(_, value)| !value.contains("correct-horse-battery")),
                "the password never travels in a header"
            );
        }

        // The sign-up is the website's plain route: no envelope, no session.
        assert_eq!(requests[0].header("authorization"), None);
        assert_eq!(requests[0].header("x-msp-session"), None);
        // The sign-in is signed and carries no session yet.
        for request in &requests[2..4] {
            assert_eq!(request.header("x-msp-session"), None);
        }
        // Heartbeat and logout carry the session the sign-in minted.
        for request in &requests[4..8] {
            assert_eq!(request.header("x-msp-session"), Some(token.as_str()));
        }

        // Every signed request: an MSP1 envelope naming its own path,
        // verified against this machine's key.
        for (request, path) in [
            (&requests[2], "/api/v1/auth/device/login"),
            (&requests[3], "/api/v1/auth/device/login"),
            (&requests[4], beat_path.as_str()),
            (&requests[8], "/api/v1/auth/device/logout"),
        ] {
            let auth = request.header("authorization").unwrap();
            let encoded = auth.strip_prefix("MSP1 ").expect("MSP1 prefix");
            let decoded = URL_SAFE_NO_PAD.decode(encoded).unwrap();
            let envelope: SignedEnvelope =
                serde_json::from_str(&String::from_utf8(decoded).unwrap()).unwrap();
            assert_eq!(envelope.method, "POST");
            assert_eq!(envelope.path, path);
            assert_eq!(envelope.installation_id, identity.installation_id());
            assert!(envelope.verify(&identity.identity.verifying_key()));
        }
    }

    #[test]
    fn heartbeat_decision_covers_fresh_expired_and_gone() {
        let expires = 10_000u64;
        // Fresh session, alive.
        assert_eq!(
            heartbeat_decision(Some(200), expires, 9_999),
            HeartbeatDecision::Keep
        );
        // Session/binding gone server-side.
        assert_eq!(
            heartbeat_decision(Some(401), expires, 0),
            HeartbeatDecision::NeedsRejoin
        );
        assert_eq!(
            heartbeat_decision(Some(404), expires, 0),
            HeartbeatDecision::NeedsRejoin
        );
        // One bad network tick (or an unexpected status) retries.
        assert_eq!(
            heartbeat_decision(None, expires, 0),
            HeartbeatDecision::Retry
        );
        assert_eq!(
            heartbeat_decision(Some(500), expires, 0),
            HeartbeatDecision::Retry
        );
        assert_eq!(
            heartbeat_decision(Some(429), expires, 0),
            HeartbeatDecision::Retry
        );
        // Local expiry wins even when the server still answers 200.
        assert_eq!(
            heartbeat_decision(Some(200), expires, expires),
            HeartbeatDecision::Expired
        );
    }

    #[test]
    fn tracker_url_gate_allows_https_loopback_and_debug_only() {
        // Release-build rules (the pure decision; tracker_url itself sees
        // this build's cfg!(debug_assertions)).
        assert!(allow_tracker_url("https://remote.deepflux.space", false));
        assert!(allow_tracker_url("https://example.com/path", false));
        assert!(
            allow_tracker_url("http://127.0.0.1:1234", false),
            "loopback"
        );
        assert!(allow_tracker_url("http://localhost:9", false), "loopback");
        assert!(allow_tracker_url("http://[::1]:8080", false), "loopback v6");
        assert!(!allow_tracker_url("http://staging.example.com", false));
        assert!(
            !allow_tracker_url("http://10.0.0.5:8443", false),
            "private ≠ loopback"
        );
        assert!(!allow_tracker_url("ftp://remote.deepflux.space", false));
        assert!(!allow_tracker_url("no-schema-here", false));
        // Debug builds keep the escape hatch for any dev target.
        assert!(allow_tracker_url("http://staging.example.com", true));
        // Authority parsing: userinfo and ports stripped, path ignored.
        assert!(is_loopback_host(authority_host("127.0.0.1:9/x?y")));
        assert!(is_loopback_host(authority_host("user@LOCALHOST:80/")));
        assert!(is_loopback_host("127.255.255.254"), "the whole 127 network");
        // A name that merely starts like an address is not one.
        assert!(!is_loopback_host("127.attacker.example"));
        assert!(!is_loopback_host("127.0.0.1.attacker.example"));
        assert!(!allow_tracker_url("http://127.attacker.example", false));
        // Read as the client reads it (a final security review finding,
        // 2026-12-20): a backslash ends the address for that parser, and
        // the text after an `@` is not the host — neither is accepted in a
        // plain-http address.
        assert!(
            !allow_tracker_url(r"http://attacker.example\@127.0.0.1", false),
            "goes to attacker.example"
        );
        assert!(!allow_tracker_url(
            r"http://attacker.example\127.0.0.1",
            false
        ));
        assert!(!allow_tracker_url(
            "http://attacker.example@127.0.0.1",
            false
        ));
        assert!(!allow_tracker_url("http://user@localhost", false));
    }

    /// A stale approval must not write the session credstore entry (the
    /// leave/cancel that won mid-flight had cleared it); a current-cycle
    /// approval saves + applies.
    #[test]
    fn approval_respects_cycle_currency_for_the_credstore() {
        let creds = InMemorySessionStore::default();
        let sentinel = SessionDoc {
            v: 1,
            token: "old".to_owned(),
            expires_at_ms: 7,
            account: None,
            account_key: None,
        };
        save_session(&creds, &sentinel).unwrap();

        // Stale: the cycle moved on (leave/cancel) before approval landed.
        let service = SwarmService::default();
        let stale_cycle = service.begin_cycle();
        service.begin_cycle(); // a newer lifecycle owns the state now
        match complete_approved(
            &service,
            &creds,
            stale_cycle,
            "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".to_owned(),
            SessionDoc {
                v: 1,
                token: "new".to_owned(),
                expires_at_ms: 9,
                account: None,
                account_key: None,
            },
        ) {
            Approval::Stale(_) => {}
            other => panic!("stale approval must be Stale, got {other:?}"),
        }
        assert_eq!(
            creds.load(SESSION_USER).unwrap().as_deref(),
            Some(serde_json::to_string(&sentinel).unwrap().as_str()),
            "the stale poller must leave the session entry untouched"
        );

        // Current: the session is stored and Joined applies.
        let live_cycle = service.begin_cycle();
        match complete_approved(
            &service,
            &creds,
            live_cycle,
            "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".to_owned(),
            SessionDoc {
                v: 1,
                token: "new".to_owned(),
                expires_at_ms: 9,
                account: None,
                account_key: None,
            },
        ) {
            Approval::Applied(dto) => assert!(matches!(dto, SwarmState::Joined { .. })),
            other => panic!("current approval must apply, got {other:?}"),
        }
        let stored: SessionDoc =
            serde_json::from_str(&creds.load(SESSION_USER).unwrap().unwrap()).unwrap();
        assert_eq!(stored.token, "new");
        assert!(matches!(service.current(), SwarmState::Joined { .. }));
    }

    // -----------------------------------------------------------------------
    // Wire-contract integration: a std::net::TcpListener stub tracker on
    // 127.0.0.1, reached through DEEPFLUX_TRACKER_URL, serving the frozen
    // responses while capturing the exact requests.
    // -----------------------------------------------------------------------

    #[derive(Debug, Clone)]
    struct CapturedRequest {
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: String,
    }

    impl CapturedRequest {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(k, _)| k == name)
                .map(|(_, v)| v.as_str())
        }
    }

    /// ADR-026: the heartbeat says the app's version, and this machine's
    /// word on its update order, only to a server that said it keeps them
    /// — and the word only while one is waiting.
    #[test]
    fn the_heartbeat_says_the_update_fields_only_when_they_are_asked_for() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            for _ in 0..5 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(
                    stream,
                    Some(&http_response(
                        "200 OK",
                        r#"{"seenAt":"2026-12-22T10:00:00.000Z"}"#,
                    )),
                );
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let beat = |client: &TrackerClient| {
            client
                .heartbeat_reply(&identity, &token, None, "Test Rig", RoomField::NoRoom)
                .unwrap()
                .status
        };
        let word =
            |state: &str, note: Option<&str>, order: Option<u64>| crate::updater::OrderReport {
                state: state.to_owned(),
                note: note.map(str::to_owned),
                order,
            };
        // A server that did not say it keeps them: nothing of either.
        assert_eq!(beat(&TrackerClient::new()), 200);
        // One that did: the version — and no word while none is waiting.
        assert_eq!(beat(&TrackerClient::new().with_update_fields(None)), 200);
        // A word waiting: its state, and its note with it.
        assert_eq!(
            beat(&TrackerClient::new().with_update_fields(Some(word(
                "downloading",
                Some("0.17.2"),
                None
            )))),
            200
        );
        // A word with no note says none — not an empty one, which the
        // server's rule refuses.
        assert_eq!(
            beat(&TrackerClient::new().with_update_fields(Some(word("taken", None, None)))),
            200
        );
        // A word that names its order (the app that acts on one): the
        // order's moment goes with it.
        assert_eq!(
            beat(&TrackerClient::new().with_update_fields(Some(word(
                "failed",
                Some("the network is down"),
                Some(1_700_000_000_000),
            )))),
            200
        );
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        let requests = recorded(&captured, 5);
        for (n, request) in requests.iter().enumerate() {
            assert_eq!(
                request.header("x-msp-session"),
                Some(token.as_str()),
                "request {n}"
            );
            assert!(
                request
                    .header("authorization")
                    .is_some_and(|v| v.starts_with("MSP1 ")),
                "request {n} is signed"
            );
        }
        assert!(
            !requests[0].body.contains("appVersion") && !requests[0].body.contains("update"),
            "{}",
            requests[0].body
        );
        assert!(
            requests[1]
                .body
                .contains(&format!(r#""appVersion":"{}""#, env!("CARGO_PKG_VERSION"))),
            "{}",
            requests[1].body
        );
        assert!(
            !requests[1].body.contains(r#""update""#),
            "{}",
            requests[1].body
        );
        assert!(
            requests[2]
                .body
                .contains(r#""update":{"note":"0.17.2","state":"downloading"}"#),
            "{}",
            requests[2].body
        );
        assert!(
            requests[3].body.contains(r#""update":{"state":"taken"}"#),
            "{}",
            requests[3].body
        );
        assert!(
            requests[4].body.contains(
                r#""update":{"note":"the network is down","order":1700000000000,"state":"failed"}"#
            ),
            "{}",
            requests[4].body
        );
        // The app's own version is one the account server takes — or this
        // test, not every heartbeat in the field, says so.
        assert!(
            is_app_version(env!("CARGO_PKG_VERSION")),
            "{}",
            env!("CARGO_PKG_VERSION")
        );
    }

    /// ADR-026: the machines list carries each machine's app version and
    /// the last update order for it — each read only when it is what it
    /// should be — and the server's word that it keeps orders at all.
    #[test]
    fn the_directory_reads_each_machines_version_and_order() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            let orders = http_response(
                "200 OK",
                &format!(
                    concat!(
                        r#"{{"updateOrders":true,"machines":["#,
                        r#"{{"installationId":"{a}","label":"Studio PC","appVersion":"0.17.1","updateOrder":null}},"#,
                        r#"{{"installationId":"{b}","label":null,"appVersion":"not a version","updateOrder":{{"orderedAt":"2026-12-22T10:00:00.000Z","orderedBy":"{c}","version":"0.17.2","takenAt":null,"state":null,"note":null,"reportedAt":null}}}},"#,
                        r#"{{"installationId":"{c}","updateOrder":{{"orderedAt":"yesterday","orderedBy":"{b}"}}}}"#,
                        r#"]}}"#
                    ),
                    a = "a".repeat(16),
                    b = "b".repeat(16),
                    c = "c".repeat(16),
                ),
            );
            let before = http_response("200 OK", r#"{"machines":[]}"#);
            for response in [&orders, &before] {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(stream, Some(response));
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let client = TrackerClient::new();
        let read = client.account_directory(&identity, &token).unwrap();
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };

        assert!(read.update_orders, "the server said it keeps orders");
        assert_eq!(
            read.machines.len(),
            3,
            "a row is never dropped for its order"
        );
        // A version that is one, and no order.
        assert_eq!(read.machines[0].app_version.as_deref(), Some("0.17.1"));
        assert!(read.machines[0].update_order.is_none());
        // A version that is not one is not shown; the order is read whole.
        assert_eq!(read.machines[1].app_version, None);
        let order = read.machines[1]
            .update_order
            .as_ref()
            .expect("the order is read");
        assert_eq!(order.ordered_by, "c".repeat(16));
        assert_eq!(order.version.as_deref(), Some("0.17.2"));
        assert_eq!(
            Some(order.ordered_at_ms),
            parse_iso_ms("2026-12-22T10:00:00.000Z")
        );
        assert!(order.waiting(), "nothing has taken it yet");
        assert_eq!((order.state.clone(), order.note.clone()), (None, None));
        // An order with no moment it was made is no order: nothing waits.
        assert!(read.machines[2].update_order.is_none());
        // A server from before the orders does not say the word.
        let read = client.account_directory(&identity, &token).unwrap();
        assert!(!read.update_orders);
        assert!(read.machines.is_empty());

        let requests = recorded(&captured, 2);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/api/v1/account/directory");
        assert_eq!(requests[0].header("x-msp-session"), Some(token.as_str()));
    }

    /// 0.22.0 (the website client): the directory carries the account's
    /// browsers beside the machines — each row read only while it is one, a
    /// bad row skipped — and it SAYS when it could not read them
    /// (`browsersReadable: false`): that answer replaces nothing, for one
    /// failed read must not put every browser out of the room. A server
    /// from before the key, or one that says true, replaces the list with
    /// what it has — nothing, where it has no key. The proof is read as the
    /// gates check it: the website client's own known answer.
    #[test]
    fn the_directory_reads_the_browsers_and_says_when_it_could_not() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        let room = "ad5e4088e5e287fafde30a58e9515097";
        let (peer, proof, key) = (
            "12D3KooWA4Xop1JaT3MHxwYMkCepYsv4iPVopMXwCz5iHYdBfeSB",
            "cOnKe6Axjxa_wMfmcbN6te3hbl_w5u4DRhQX7K3CKDgWWL0lnmzoy3sl_ORqiv2uAn-TQmKJDeSLS_Ff6gRFBA",
            "CAESIAOhB7_zzhC-HXDdGOdLwJln5NYwm6UNXx3chmQSVTG4",
        );
        assert!(is_chat_peer_id(peer) && is_room_id(room) && is_browser_proof(proof));
        let machine = format!(
            r#"{{"installationId":"{}","roomId":"{room}"}}"#,
            "a".repeat(16)
        );
        let good = format!(
            r#"{{"peerId":"{peer}","publicKeyB64":"{key}","name":"alice (browser)","roomId":"{room}","proofTsMs":1800000000000,"proofSigB64":"{proof}","seenAtMs":1800000001000}}"#
        );
        let never_seen = format!(
            r#"{{"peerId":"{peer}","publicKeyB64":"{key}","name":"bob (browser)","roomId":"{room}","proofTsMs":1800000000000,"proofSigB64":"{proof}","seenAtMs":null}}"#
        );
        // The rows that are not one: an identity that is not a peer id; a
        // blank name; a room the server does not write; a moment that is
        // not a number, or is below zero; a proof in the MACHINE's alphabet;
        // no proof at all; not even a row.
        let bad = [
            format!(r#"{{"peerId":"12D3KooW0","name":"x","roomId":"{room}","proofTsMs":1,"proofSigB64":"{proof}"}}"#),
            format!(r#"{{"peerId":"{peer}","name":"   ","roomId":"{room}","proofTsMs":1,"proofSigB64":"{proof}"}}"#),
            format!(r#"{{"peerId":"{peer}","name":"x","roomId":"{}","proofTsMs":1,"proofSigB64":"{proof}"}}"#, room.to_uppercase()),
            format!(r#"{{"peerId":"{peer}","name":"x","roomId":"{room}","proofTsMs":"1800000000000","proofSigB64":"{proof}"}}"#),
            format!(r#"{{"peerId":"{peer}","name":"x","roomId":"{room}","proofTsMs":-1,"proofSigB64":"{proof}"}}"#),
            format!(r#"{{"peerId":"{peer}","name":"x","roomId":"{room}","proofTsMs":1,"proofSigB64":"{proof}=="}}"#),
            format!(r#"{{"peerId":"{peer}","name":"x","roomId":"{room}","proofTsMs":1}}"#),
            r#""not a row""#.to_owned(),
        ]
        .join(",");
        let answers = [
            // Read: two rows that are one, and eight that are not.
            format!(
                r#"{{"updateOrders":false,"browsersReadable":true,"machines":[{machine}],"browsers":[{good},{never_seen},{bad}]}}"#
            ),
            // Not read — the list is NOT replaced, whatever else it says.
            format!(r#"{{"machines":[{machine}],"browsersReadable":false,"browsers":[]}}"#),
            // A server from before the key: no list, and it replaces.
            format!(r#"{{"machines":[{machine}]}}"#),
            // The word is not the boolean false: it says nothing, and the
            // absent key is an empty list, which replaces.
            format!(r#"{{"machines":[{machine}],"browsersReadable":"false"}}"#),
            // Called readable, and not a list: no answer to replace a list by.
            format!(r#"{{"machines":[{machine}],"browsersReadable":true,"browsers":null}}"#),
        ];
        let answer_count = answers.len();
        std::thread::spawn(move || {
            for answer in &answers {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(stream, Some(&http_response("200 OK", answer)));
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let client = TrackerClient::new();
        let read = client.account_directory(&identity, &token).unwrap();
        // Read, whole: the row as the gates read it.
        assert!(!read.update_orders);
        assert_eq!(
            read.machines.len(),
            1,
            "a browser is never a row of the machines"
        );
        let browsers = read.browsers.as_deref().expect("the list was read");
        assert_eq!(
            browsers.len(),
            2,
            "two rows that are one; a bad row is skipped"
        );
        assert_eq!(browsers[0].peer, peer);
        assert_eq!(browsers[0].name, "alice (browser)");
        assert_eq!(browsers[0].seen_at_ms, Some(1_800_000_001_000));
        assert_eq!(browsers[0].room_id.as_deref(), Some(room));
        assert_eq!(browsers[0].proof_ts_ms, Some(1_800_000_000_000));
        assert_eq!(browsers[0].proof_sig_b64.as_deref(), Some(proof));
        assert!(
            crate::account_directory::browser_owns(peer, room, 1_800_000_000_000, proof),
            "and that proof is one the gates take"
        );
        assert_eq!(browsers[1].name, "bob (browser)");
        assert_eq!(
            browsers[1].seen_at_ms, None,
            "never seen is a row all the same"
        );
        // Not read: nothing to replace the list with; the machines came.
        let kept = client.account_directory(&identity, &token).unwrap();
        assert_eq!(
            kept.browsers, None,
            "the server said it could not read them"
        );
        assert_eq!(kept.machines.len(), 1);
        // A server from before the key: an empty list, a real answer.
        let before = client.account_directory(&identity, &token).unwrap();
        assert_eq!(before.browsers, Some(Vec::new()));
        // A word that is not the boolean says nothing: the key is absent,
        // and that is an empty list.
        let not_false = client.account_directory(&identity, &token).unwrap();
        assert_eq!(not_false.browsers, Some(Vec::new()));
        // Said readable and not a list: kept, not replaced.
        let not_a_list = client.account_directory(&identity, &token).unwrap();
        assert_eq!(not_a_list.browsers, None);

        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
        let requests = recorded(&captured, answer_count);
        assert!(
            requests
                .iter()
                .all(|request| request.path == "/api/v1/account/directory")
        );
        // The two alphabets are never taken for one another.
        assert!(!is_browser_proof(&format!("{}==", "A".repeat(86))));
        assert!(!is_browser_proof(&format!("{}=", "A".repeat(85))));
        assert!(!is_browser_proof(&format!("{}+", "A".repeat(85))));
        assert!(!is_browser_proof("short"));
        assert!(is_browser_proof(&format!("{}-_", "A".repeat(84))));
        assert!(!is_chat_peer_proof(proof));
        assert!(!is_room_id(&room.to_uppercase()));
        assert!(!is_room_id(&room[..31]));
        assert!(!is_room_id(&format!("{room}g")));
        assert!(is_room_id("0123456789abcdef0123456789abcdef"));
    }

    /// ADR-026: an update order goes to that machine's own route, signed
    /// over a body that names nothing to run, with the session — and
    /// anything that is not a machine's id is refused before any request.
    #[test]
    fn an_update_order_goes_to_that_machines_route_signed_with_the_session() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let request = serve_exchange(
                stream,
                Some(&http_response(
                    "200 OK",
                    r#"{"ordered":true,"version":null}"#,
                )),
            );
            sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let target = "ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2";
        let path = order_path(target).unwrap();
        assert_eq!(path, format!("/api/v1/account/machines/{target}/update"));
        let reply = signed_post(
            &identity,
            &token,
            &path,
            "{}",
            "update order",
            Duration::from_secs(10),
            Some(ORDER_REPLY_CAP),
            order_refusal,
        )
        .unwrap();
        assert_eq!(reply["ordered"], true);
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };

        let request = &recorded(&captured, 1)[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert_eq!(request.body, "{}", "nothing to run is named");
        assert_eq!(request.header("x-msp-session"), Some(token.as_str()));
        // The envelope is signed over exactly that path and that body.
        let auth = request.header("authorization").unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(auth.strip_prefix("MSP1 ").expect("MSP1 prefix"))
            .unwrap();
        let envelope: SignedEnvelope =
            serde_json::from_str(&String::from_utf8(decoded).unwrap()).unwrap();
        assert_eq!(envelope.method, "POST");
        assert_eq!(envelope.path, path);
        assert_eq!(envelope.installation_id, identity.installation_id());
        assert!(envelope.verify(&identity.identity.verifying_key()));
        assert_eq!(
            envelope.body_digest,
            format!("sha256:{}", hex_lower(&Sha256::digest(b"{}")))
        );
        // Not a machine's id: no route — and the stub heard the one request.
        let too_long = "a".repeat(65);
        for bad in [
            "",
            "short",
            "has space",
            "../update",
            "aaaaaaaa/update",
            "0aaaaaaaaaaaaa",
            "Oaaaaaaaaaaaaa",
            "Iaaaaaaaaaaaaa",
            "laaaaaaaaaaaaa",
            too_long.as_str(),
        ] {
            assert!(order_path(bad).is_err(), "{bad:?}");
        }
        assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 1);
    }

    /// ADR-026: each way the account server may refuse an order says what
    /// became of it — a machine that is gone, a server from before orders,
    /// a lost session, too many asks.
    #[test]
    fn a_refused_order_says_what_became_of_it() {
        let gone =
            r#"{"error":{"code":"unknown_machine","message":"no active machine with that id"}}"#;
        let unauthorized = r#"{"error":{"code":"unauthorized","message":"nope"}}"#;
        assert!(order_refusal(404, gone).contains("that computer is not in this account any more"));
        // A bare 404 — with a page's body, or none — is a server from
        // before the route.
        assert!(order_refusal(404, "").contains("does not take update orders yet"));
        assert!(
            order_refusal(404, "<html>404: This page could not be found</html>")
                .contains("does not take update orders yet")
        );
        assert!(
            order_refusal(404, r#"{"error":{"code":"other"}}"#)
                .contains("does not take update orders yet")
        );
        assert!(
            order_refusal(400, r#"{"error":{"code":"invalid_body"}}"#)
                .contains("does not order its own update")
        );
        assert!(order_refusal(401, unauthorized).contains("sign in again"));
        assert!(order_refusal(429, "").contains("too many asks"));
        assert!(order_refusal(500, "").contains("did not take the order"));
        assert!(order_refusal(302, "").contains("did not take the order"));
    }

    /// 0.21.0: a removal is built exactly like an update order — that
    /// machine's own route, signed over a body that names nothing, with the
    /// session, in ten seconds and under the same reply cap — and anything
    /// that is not a machine's id is refused before any request.
    #[test]
    fn a_removal_goes_to_that_machines_route_signed_with_the_session() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();
        std::thread::spawn(move || {
            let Ok((stream, _)) = listener.accept() else {
                return;
            };
            let request = serve_exchange(
                stream,
                Some(&http_response("200 OK", r#"{"removed":true}"#)),
            );
            sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let token = "t".repeat(64);
        let target = "ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2";
        let path = machine_route(target, "remove").unwrap();
        assert_eq!(path, format!("/api/v1/account/machines/{target}/remove"));
        let reply = signed_post(
            &identity,
            &token,
            &path,
            "{}",
            "machine removal",
            Duration::from_secs(10),
            Some(ORDER_REPLY_CAP),
            remove_refusal,
        )
        .unwrap();
        assert_eq!(reply["removed"], true);
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };

        let request = &recorded(&captured, 1)[0];
        assert_eq!(request.method, "POST");
        assert_eq!(request.path, path);
        assert_eq!(request.body, "{}", "nothing to run is named");
        assert_eq!(request.header("x-msp-session"), Some(token.as_str()));
        // The envelope is signed over exactly that path and that body.
        let auth = request.header("authorization").unwrap();
        let decoded = URL_SAFE_NO_PAD
            .decode(auth.strip_prefix("MSP1 ").expect("MSP1 prefix"))
            .unwrap();
        let envelope: SignedEnvelope =
            serde_json::from_str(&String::from_utf8(decoded).unwrap()).unwrap();
        assert_eq!(envelope.method, "POST");
        assert_eq!(envelope.path, path);
        assert_eq!(envelope.installation_id, identity.installation_id());
        assert!(envelope.verify(&identity.identity.verifying_key()));
        assert_eq!(
            envelope.body_digest,
            format!("sha256:{}", hex_lower(&Sha256::digest(b"{}")))
        );
        // The same route builder as the order's: one verb apart, nothing else.
        assert_eq!(
            order_path(target).unwrap(),
            format!("/api/v1/account/machines/{target}/update")
        );
        // Not a machine's id: no route — and the stub heard the one request.
        let too_long = "a".repeat(65);
        for bad in [
            "",
            "short",
            "has space",
            "../remove",
            "aaaaaaaa/remove",
            "0aaaaaaaaaaaaa",
            "Oaaaaaaaaaaaaa",
            "Iaaaaaaaaaaaaa",
            "laaaaaaaaaaaaa",
            too_long.as_str(),
        ] {
            assert!(machine_route(bad, "remove").is_err(), "{bad:?}");
        }
        assert_eq!(captured.lock().unwrap_or_else(|p| p.into_inner()).len(), 1);
    }

    /// 0.21.0: each way the account server may refuse a removal says what
    /// became of it — in the removal's words, for the order's cases.
    #[test]
    fn a_refused_removal_says_what_became_of_it() {
        let gone =
            r#"{"error":{"code":"unknown_machine","message":"no active machine with that id"}}"#;
        let unauthorized = r#"{"error":{"code":"unauthorized","message":"nope"}}"#;
        assert!(
            remove_refusal(404, gone).contains("that computer is not in this account any more")
        );
        // A bare 404 — with a page's body, or none — is a server from
        // before the route.
        for body in ["", "<html>404: This page could not be found</html>"] {
            let said = remove_refusal(404, body);
            assert!(
                said.contains("does not take machine removals yet"),
                "{said}"
            );
            assert!(!said.contains("update"), "in the removal's words: {said}");
        }
        let itself = remove_refusal(400, r#"{"error":{"code":"invalid_body"}}"#);
        assert_eq!(itself, "a computer does not remove itself");
        // 0.21.0: a stale timestamp is this computer's clock, and not a
        // machine acting on itself — for the removal as for the sign-in.
        let stale = r#"{"error":{"code":"stale_timestamp"}}"#;
        for said in [remove_refusal(400, stale), order_refusal(400, stale)] {
            assert!(said.contains("clock is off"), "{said}");
            assert!(said.contains("sync your computer's time"), "{said}");
            assert!(!said.contains("itself"), "{said}");
            assert!(!said.contains("order"), "{said}");
        }
        assert!(remove_refusal(401, unauthorized).contains("sign in again"));
        assert!(remove_refusal(429, "").contains("too many asks"));
        let did_not = remove_refusal(500, "");
        assert!(did_not.contains("did not take the removal"), "{did_not}");
        assert!(!did_not.contains("order"), "{did_not}");
        assert!(remove_refusal(302, "").contains("did not take the removal"));
        // …and the order's words are still its own.
        assert!(order_refusal(404, "").contains("does not take update orders yet"));
        assert!(order_refusal(500, "").contains("did not take the order"));
    }

    /// ADR-026: an app version is two to four numbers — what a machine's
    /// list shows of it, and the only thing an order may name.
    #[test]
    fn an_app_version_is_two_to_four_numbers() {
        for good in ["0.17.1", "1.2", "1.2.3.4", "0.0.0.0", "12345.1"] {
            assert!(is_app_version(good), "{good}");
        }
        for bad in [
            "",
            "1",
            "1.2.3.4.5",
            "1..2",
            ".1.2",
            "1.2.",
            "a.b",
            "1.2a",
            "123456.1",
            " 1.2",
            "1.2 ",
        ] {
            assert!(!is_app_version(bad), "{bad:?}");
        }
    }

    /// ADR-026: an order is read only while it is one, and "taken" is read
    /// the safe way round — a "takenAt" that does not read is still taken,
    /// never a waiting order (the updater holds the order it acts on, so
    /// the same one starts nothing twice).
    #[test]
    fn an_order_is_read_only_while_it_is_one() {
        let order = |fields: &str| {
            read_update_order(&serde_json::from_str::<serde_json::Value>(fields).unwrap())
        };
        let base = r#"{"orderedAt":"2026-12-22T10:00:00.000Z","orderedBy":"cccccccc"}"#;
        let with = |more: &str| format!("{{{}{}}}", &base[1..base.len() - 1], more);

        // No order; no moment it was made; no machine that made it.
        assert!(order("null").is_none());
        assert!(order("{}").is_none());
        assert!(order(r#"{"orderedAt":"2026-12-22T10:00:00.000Z"}"#).is_none());
        assert!(order(r#"{"orderedBy":"cccccccc"}"#).is_none());
        // Not a machine's id: no machine made it, as far as this app is concerned.
        assert!(order(r#"{"orderedAt":"2026-12-22T10:00:00.000Z","orderedBy":"who"}"#).is_none());
        assert!(
            order(r#"{"orderedAt":"2026-12-22T10:00:00.000Z","orderedBy":"0aaaaaaaaaaaaa"}"#)
                .is_none()
        );
        assert!(order(r#"{"orderedAt":"2026-12-22T10:00:00.000Z","orderedBy":"  "}"#).is_none());

        // Waiting: no moment it was taken.
        let waiting = order(base).unwrap();
        assert_eq!(waiting.taken_at_ms, None);
        assert!(waiting.waiting());
        assert_eq!(
            Some(waiting.ordered_at_ms),
            parse_iso_ms("2026-12-22T10:00:00.000Z")
        );

        // Taken at a moment, no word said: that moment is read. (Whether
        // such an order waits again is the updater's rule, on its last
        // word — see account_directory.rs.)
        let taken = order(&with(r#","takenAt":"2026-12-22T10:01:00.000Z""#)).unwrap();
        assert_eq!(taken.taken_at_ms, parse_iso_ms("2026-12-22T10:01:00.000Z"));
        assert!(!taken.waiting());
        // "Taken", at a moment that does not read: still not waiting.
        let unreadable = order(&with(r#","takenAt":"whenever""#)).unwrap();
        assert_eq!(unreadable.taken_at_ms, Some(0));
        assert!(!unreadable.waiting());
        // "Taken: null" is the server's way of saying not taken.
        assert!(order(&with(r#","takenAt":null"#)).unwrap().waiting());

        // A version that is not one is not shown; the order still is.
        assert_eq!(order(&with(r#","version":"soon""#)).unwrap().version, None);
        assert_eq!(
            order(&with(r#","version":"0.17.2""#))
                .unwrap()
                .version
                .as_deref(),
            Some("0.17.2")
        );
        // A state is one of the six words, or not shown.
        for state in UPDATE_STATES {
            assert_eq!(
                order(&with(&format!(r#","state":"{state}""#)))
                    .unwrap()
                    .state
                    .as_deref(),
                Some(state)
            );
        }
        assert_eq!(order(&with(r#","state":"rebooting""#)).unwrap().state, None);
        // That machine's own text: shown as text, never longer than the
        // rule (the window shows it; nothing runs it).
        let long = order(&with(&format!(r#","note":"{}""#, "n".repeat(500)))).unwrap();
        assert_eq!(long.note.as_deref().map(str::len), Some(200));
        assert_eq!(order(&with(r#","note":null"#)).unwrap().note, None);
    }

    /// One canned tracker exchange: reads a full HTTP/1.1 request (headers
    /// + Content-Length body), then writes `response`.
    ///
    /// `None` closes the socket without answering (a transport drop).
    /// The requests the stub recorded, once there are `count` of them. The
    /// stub ANSWERS a request before its thread records it, so a count taken
    /// right after the test's last call can be one short on a loaded machine
    /// (CI, 2026-11-29: 8 where 9 were expected — once in ten runs).
    fn recorded(
        captured: &std::sync::Arc<Mutex<Vec<CapturedRequest>>>,
        count: usize,
    ) -> Vec<CapturedRequest> {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        loop {
            {
                let requests = captured.lock().unwrap_or_else(|p| p.into_inner());
                if requests.len() >= count {
                    return requests.clone();
                }
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the stub recorded fewer than {count} requests"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    fn serve_exchange(mut stream: std::net::TcpStream, response: Option<&str>) -> CapturedRequest {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 4096];
        // Read until the header terminator, then the declared body length.
        let header_end = loop {
            if let Some(pos) = find_subslice(&buffer, b"\r\n\r\n") {
                break pos;
            }
            let n = stream.read(&mut chunk).expect("stub read");
            assert!(n > 0, "client closed before sending headers");
            buffer.extend_from_slice(&chunk[..n]);
        };
        let head = String::from_utf8_lossy(&buffer[..header_end]).to_string();
        let content_length = head
            .lines()
            .find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("content-length")
                    .then(|| value.trim().parse::<usize>().ok())?
            })
            .unwrap_or(0);
        while buffer.len() < header_end + 4 + content_length {
            let n = stream.read(&mut chunk).expect("stub body read");
            assert!(n > 0, "client closed mid-body");
            buffer.extend_from_slice(&chunk[..n]);
        }
        let body =
            String::from_utf8_lossy(&buffer[header_end + 4..header_end + 4 + content_length])
                .to_string();
        let mut lines = head.lines();
        let request_line = lines.next().unwrap_or_default().to_owned();
        let mut parts = request_line.split_whitespace();
        let method = parts.next().unwrap_or_default().to_owned();
        let path = parts.next().unwrap_or_default().to_owned();
        let headers = lines
            .filter_map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.trim().to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect();
        if let Some(response) = response {
            stream.write_all(response.as_bytes()).expect("stub write");
            let _ = stream.flush();
        } else {
            // Transport drop: answer nothing, kill the connection.
            let _ = stream.shutdown(std::net::Shutdown::Both);
        }
        CapturedRequest {
            method,
            path,
            headers,
            body,
        }
    }

    fn find_subslice(haystack: &[u8], needle: &[u8]) -> Option<usize> {
        haystack
            .windows(needle.len())
            .position(|window| window == needle)
    }

    fn http_response(status_line: &str, json_body: &str) -> String {
        format!(
            "HTTP/1.1 {status_line}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{json_body}",
            json_body.len()
        )
    }

    /// ADR-020: the `/complete` poll leg went with the pairing-code join;
    /// this contract now covers the two routes the account service still
    /// calls — the key-introducing `start` and the heartbeat.
    #[test]
    fn wire_contract_against_a_stub_tracker() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();

        // start → 200 userCode; heartbeat → 200 seenAt.
        std::thread::spawn(move || {
            let start = http_response(
                "200 OK",
                r#"{"deviceCode":"882c895e6a1d4f7bb1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4","userCode":"AB2CDEFG","verifyUrl":"https://modelswarm.deepflux.space/account","expiresAt":"2030-01-01T00:00:00.000Z"}"#,
            );
            let heartbeat = http_response("200 OK", r#"{"seenAt":"2026-11-19T00:00:00.000Z"}"#);
            let script: [Option<&str>; 2] = [Some(&start), Some(&heartbeat)];
            for response in script {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let request = serve_exchange(stream, response);
                sink.lock().unwrap_or_else(|p| p.into_inner()).push(request);
            }
        });

        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        assert_eq!(
            client.base,
            format!("http://{addr}"),
            "env override reached the client"
        );

        // -- start ----------------------------------------------------------
        client
            .device_start(&identity)
            .expect("start introduces the key");

        // -- heartbeat -------------------------------------------------------
        let token = "77aa11223344556677889900aabbccddeeff00112233445566778899aabbccdd";
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity,
                    token,
                    Some("0123456789abcdef"),
                    "Test Rig",
                    RoomField::NoRoom
                )
                .unwrap()
                .status,
            200
        );

        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };

        // -- captured-wire assertions ----------------------------------------
        let requests = recorded(&captured, 2);
        let (start_req, heartbeat_req) = (&requests[0], &requests[1]);

        // Exact paths.
        assert_eq!(start_req.method, "POST");
        assert_eq!(start_req.path, "/api/v1/auth/device/start");
        assert_eq!(
            heartbeat_req.path,
            format!(
                "/api/v1/account/machines/{}/heartbeat",
                identity.installation_id()
            )
        );

        // Bodies are canonical-compact JSON, byte-exact.
        assert_eq!(
            start_req.body,
            canonical_json(&json!({
                "installationId": identity.installation_id(),
                "pubKey": identity.pub_key_b58(),
            }))
            .unwrap()
        );
        // P2: the heartbeat carries the contact mapping (canonical order), and
        // ADR-019: the room — `null` here, the machine is in none.
        assert_eq!(
            heartbeat_req.body,
            "{\"displayName\":\"Test Rig\",\"roomId\":null,\"signalingDeviceId\":\"0123456789abcdef\"}"
        );
        for request in requests.iter() {
            assert_eq!(request.header("content-type"), Some("application/json"));
        }

        // start is PLAIN JSON: no Authorization envelope on it.
        assert_eq!(start_req.header("authorization"), None);

        // The heartbeat carries the MSP1 header; decode and verify the
        // envelope exactly as the tracker's decodeAuthorization does.
        let auth = heartbeat_req.header("authorization").unwrap();
        let encoded = auth.strip_prefix("MSP1 ").expect("MSP1 prefix");
        let decoded = URL_SAFE_NO_PAD.decode(encoded).unwrap();
        let envelope: SignedEnvelope =
            serde_json::from_str(&String::from_utf8(decoded).unwrap()).unwrap();
        assert_eq!(envelope.method, "POST");
        assert_eq!(envelope.path, heartbeat_req.path);
        assert_eq!(envelope.installation_id, identity.installation_id());
        assert!(envelope.verify(&identity.identity.verifying_key()));
        assert_eq!(
            envelope.body_digest,
            format!(
                "sha256:{}",
                hex_lower(&Sha256::digest(heartbeat_req.body.as_bytes()))
            )
        );

        // The session rides ONLY on the heartbeat's x-msp-session header.
        assert_eq!(start_req.header("x-msp-session"), None);
        assert_eq!(heartbeat_req.header("x-msp-session"), Some(token));
    }

    /// live: one real model request through the account's server, with the
    /// session this machine has stored, carrying everything a real turn
    /// carries — the whole advertised tool list, never an empty one (the
    /// server refused 0.16.1's 69 tools while this test sent none,
    /// 2026-12-20). It is the path a security review changed (2026-12-20: no
    /// redirect is followed, so the session's bearer is never passed on to
    /// another host) — and only the real server can say that it still
    /// answers. Costs the owner's key a few hundred tokens at most; with no
    /// stored session it says so and checks nothing.
    #[test]
    #[ignore = "live: the stored account session, and the owner's model key"]
    fn live_the_model_call_is_answered_with_no_redirect_followed() {
        let tools = crate::agent::tools::tool_specs();
        eprintln!("tools offered: {}", tools.len());
        // 256, not a handful: a model that reasons before it answers spends
        // a tiny output bound on the reasoning and returns an empty text.
        let body = serde_json::to_string(&json!({
            "messages": [{"role": "user", "content": "Reply with the single word: ok"}],
            "tools": tools,
            "max_tokens": 256,
        }))
        .unwrap();
        match agent_completions(&body) {
            Ok(reply) => {
                // Tools are on offer, so a tool call is an answer too: what
                // is proved is that the server took the turn and the model
                // replied — not which of the two it chose.
                let message = &reply["choices"][0]["message"];
                eprintln!("the model answered: {}", message["content"]);
                // ADR-030: whether THIS model sends its thinking back
                // (`reasoning_content`), which the pane then posts. Said, not
                // asserted — a model that does not think is no failure.
                let fields = message
                    .as_object()
                    .map(|object| object.keys().collect::<Vec<_>>());
                let thinking = message["reasoning_content"].as_str().unwrap_or("");
                eprintln!(
                    "the message's fields: {fields:?}; its thinking: {} characters",
                    thinking.chars().count()
                );
                let text = message["content"].as_str().unwrap_or("");
                let answered = !text.trim().is_empty() || message["tool_calls"].is_array();
                assert!(answered, "{reply}");
            }
            // No account signed in on this machine: nothing to check, and
            // nothing that failed.
            Err(err) if err.contains("not signed in") => {
                eprintln!("no stored session on this machine — not checked")
            }
            Err(err) => panic!("{err}"),
        }
    }
}
