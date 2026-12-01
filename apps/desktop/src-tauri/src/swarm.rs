//! Swarm enrollment, app side (ADR-013 P1): the tracker-side account
//! system already owns users, device-code enrollment and machine binding;
//! this module is the app's half. One persistent Ed25519 device identity
//! (the `machine-identity` anchor precedent: seed in the Windows
//! Credential Manager, so it survives reinstalls), a "Join a swarm" flow
//! (`/auth/device/start` → 8-char userCode for the website dashboard →
//! `/auth/device/complete` polling), the resulting session (bearer in the
//! Credential Manager, never in settings/IPC), and a liveness heartbeat.
//!
//! Wire discipline: the `deviceCode` and the session bearer live in Rust
//! state + credstore ONLY — they never cross IPC (the ipc_surface walk
//! asserts this). Background work follows the directory/chat poller
//! pattern: named std::thread loops with an AtomicBool cancel flag plus a
//! cycle counter, so a stale poller can never overwrite a newer join's
//! state.
//!
//! Sign-in (ADR-019, 2026-11-29) is the way into an account now: the user
//! types the account's user name + password in the window, this module proves
//! both sides to the tracker in one signed request (`/auth/device/login`:
//! the password in a body signed by the device key), and the machine joins
//! the account by itself — no pairing code, nothing on the website. The
//! password is a command argument held on the sign-in thread's stack for
//! the one request; it is never stored, logged, or put in a state. The
//! pairing-code flow below it stays for a session that already came from
//! it.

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

/// Where the tracker lives. Override for dev/tests with the
/// `DEEPFLUX_TRACKER_URL` env var (the updater's `DEEPFLUX_UPDATE_MANIFEST`
/// pattern — e.g. a loopback server; https required outside loopback, see
/// [`allow_tracker_url`]).
pub const DEFAULT_TRACKER_URL: &str = "https://modelswarm.deepflux.space";

/// Credential-manager synthetic user for the 32-byte device seed (hex).
const SEED_USER: &str = "swarm-device-seed";
/// Credential-manager synthetic user for the tracker session (a JSON
/// [`SessionDoc`]; the bearer only ever moves between here and the
/// `x-msp-session` header).
const SESSION_USER: &str = "swarm-session";

/// Join-poll cadence. The tracker's enroll rate bucket is 10 req/min per
/// IP, SHARED between `/start` and every `/complete` poll — a faster poll
/// self-trips it. 10 s = start + ~5 polls/min, safely under the bucket
/// even single-instance.
const JOIN_POLL_PERIOD: Duration = Duration::from_secs(10);

/// How often the join thread checks for the user's ConfirmClaim answer
/// ([`SwarmService::claim_answer`]) — short, so the Allow/Deny click feels
/// immediate while staying a poll (no new sync primitives on the UI path).
const CLAIM_ANSWER_POLL: Duration = Duration::from_millis(400);
/// Heartbeat cadence (liveness only — the tracker needs "machine is up").
/// Account-directory poll cadence (the heartbeat rides every other tick —
/// the P1 60 s liveness cadence is unchanged).
const DIRECTORY_POLL_PERIOD: Duration = Duration::from_secs(30);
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
    host == "localhost" || host == "::1" || host.starts_with("127.")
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

/// ADR-019 (2026-11-30): the account key of the saved session — what the room
/// word is stretched with (`human_chat`). None when nobody is signed in, or
/// the session has no key; then there is no room.
pub(crate) fn saved_account_key() -> Option<[u8; 32]> {
    load_session(&crate::credstore::WindowsCredStore)?
        .account_key
        .as_deref()
        .and_then(parse_hex32)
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

    /// Gate (d) recovery: OVERWRITE the stored seed with a fresh one. The
    /// returned identity has a new installation id — the old one is dead
    /// locally the moment this returns (its server row must be revoked on
    /// the dashboard). Caller must also clear the session.
    pub fn rekey(creds: &dyn SessionStore) -> Result<Self, String> {
        let fresh = InstallationIdentity::generate();
        creds
            .save(SEED_USER, &hex_lower(&fresh.to_bytes()))
            .map_err(|e| format!("swarm rekey: {e}"))?;
        Ok(Self { identity: fresh })
    }

    /// ADR-013 P2: the controller-side account-proof signer handed to the
    /// engine at connect (the private key stays inside the closure — and
    /// inside this process's Credential Manager).
    pub fn account_prover(&self) -> node_runtime::account_proof::AccountProver {
        let signing = self.identity.clone();
        node_runtime::account_proof::AccountProver::new(
            self.installation_id(),
            self.pub_key_b58(),
            std::sync::Arc::new(move |domain: &str| {
                let signature = signing.sign_raw(domain.as_bytes());
                Ok(hex_lower(&signature.to_bytes()))
            }),
        )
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

/// The account-proof signer for a connect THIS machine starts, when it is
/// signed in (ADR-013 P2; ADR-019 made it the way agents reach account
/// machines): a host of the same account that knows this installation in
/// its directory accepts the request with no prompt. Every connect path
/// uses it — the window's command, the assistant's `connect` tool, the
/// `--mcp` bridge. None when not signed in (the field stays absent, as on
/// pre-P2 controllers).
pub fn account_prover(
    app: &AppHandle,
) -> Option<std::sync::Arc<node_runtime::account_proof::AccountProver>> {
    let services = app.state::<crate::commands::AppServices>();
    let prover = match services.swarm.current() {
        SwarmState::Joined { .. } => {
            SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
                .ok()
                .map(|identity| std::sync::Arc::new(identity.account_prover()))
        }
        _ => None,
    };
    // One line per connect: whether the request will carry the account
    // proof is otherwise invisible on a real machine.
    eprintln!(
        "[connect] the account proof is {}",
        if prover.is_some() {
            "attached"
        } else {
            "not attached — this machine is not signed in"
        }
    );
    prover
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
    /// Pairing code shown; the user approves on the website dashboard.
    Joining {
        user_code: String,
        expires_at_ms: u64,
    },
    /// An account claimed this machine's pairing code (gate (a) handshake):
    /// the dashboard approve no longer binds directly — the person AT this
    /// machine decides. `claimed_by` is the tracker's masked claimer (its user name).
    /// `swarm_claim_answer` resolves it (Allow → binding + enrollment;
    /// Deny → the code returns to pending for the right owner).
    ConfirmClaim {
        claimed_by: String,
        expires_at_ms: u64,
    },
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

/// Managed state + lifecycle flags for the join/heartbeat threads.
pub struct SwarmService {
    state: Mutex<SwarmState>,
    /// Cancels an in-flight join poller (checked every tick).
    join_cancel: AtomicBool,
    /// The user's answer to a pending [`SwarmState::ConfirmClaim`] — set by
    /// `swarm_claim_answer`, drained by the join thread (which owns the
    /// deviceCode, so only it can POST the confirm). `None` = no answer yet.
    claim_answer: Mutex<Option<bool>>,
    /// The tracker-side sign-out still in flight, if any (ADR-019). A
    /// sign-in waits for it: the tracker's logout is unconditional, and one
    /// that lands after a fresh sign-in would revoke the new binding
    /// (security review, N5).
    sign_out: Mutex<Option<std::thread::JoinHandle<()>>>,
    /// ADR-019: the heartbeat loop's wake-up for a saved or cleared room
    /// word ([`room_word_changed`]) — the latest cycle's sender.
    room_wake: Mutex<Option<std::sync::mpsc::Sender<()>>>,
    /// Monotonic lifecycle counter: every begin (join / startup restore /
    /// cancel / leave) bumps it, and poller/heartbeat state writes are
    /// only applied while the cycle they were spawned for is still
    /// current — a stale thread can never clobber a newer cycle's state.
    cycle: AtomicU64,
}

impl Default for SwarmService {
    fn default() -> Self {
        Self {
            state: Mutex::new(SwarmState::NotJoined),
            join_cancel: AtomicBool::new(false),
            claim_answer: Mutex::new(None),
            sign_out: Mutex::new(None),
            room_wake: Mutex::new(None),
            cycle: AtomicU64::new(0),
        }
    }
}

impl SwarmService {
    /// Begin a new lifecycle (a join attempt or the startup restore).
    /// Returns the cycle token every later state write must carry.
    fn begin_cycle(&self) -> u64 {
        let cycle = self.cycle.fetch_add(1, Ordering::SeqCst) + 1;
        self.join_cancel.store(false, Ordering::SeqCst);
        *self.claim_answer.lock().expect("swarm claim answer") = None;
        cycle
    }

    /// Record the user's answer to a pending claim prompt (the join thread
    /// drains it on its next tick). True iff a ConfirmClaim is on screen.
    fn answer_claim(&self, accept: bool) -> bool {
        let mut guard = self.claim_answer.lock().expect("swarm claim answer");
        match *self.state.lock().expect("swarm state") {
            SwarmState::ConfirmClaim { .. } => {
                *guard = Some(accept);
                true
            }
            _ => false,
        }
    }

    /// Take the pending claim answer, if any (join thread only).
    fn take_claim_answer(&self) -> Option<bool> {
        self.claim_answer.lock().expect("swarm claim answer").take()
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

    /// Cancel any in-flight join: bumps the cycle (a late start/poll
    /// result for the old cycle is discarded by [`Self::try_apply`]) and
    /// returns to NotJoined — an established membership (Joined) is NOT
    /// touched; leaving is `swarm_leave`'s job. Returns the DTO to emit.
    fn cancel_local(&self) -> SwarmState {
        let mut guard = self.state.lock().expect("swarm state");
        self.cycle.fetch_add(1, Ordering::SeqCst);
        self.join_cancel.store(true, Ordering::SeqCst);
        if !matches!(*guard, SwarmState::Joined { .. }) {
            *guard = SwarmState::NotJoined;
        }
        guard.clone()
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

/// True when the pairing-code window is over (the tracker's deviceCode
/// TTL; a poll past this point can only ever answer 401).
fn join_expired(expires_at_ms: u64, now_ms: u64) -> bool {
    now_ms >= expires_at_ms
}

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

/// Classification of one `/auth/device/complete` poll. 2xx never reaches
/// [`complete_outcome`] (ureq only returns Ok for success — the caller
/// parses that body directly); this classifies the ERROR statuses, body
/// included (the tracker answers `{error:{code,message,retryable}}`).
#[derive(Clone, PartialEq, Eq)]
enum CompleteOutcome {
    /// 200 — the dashboard approved; carry the session.
    Approved { token: String, expires_at_ms: u64 },
    /// 200 with `{status:"claim_pending"}` — an account claimed the code;
    /// surface the masked claimer and wait for this machine's answer.
    ClaimPending { claimed_by: String },
    /// 403 — awaiting the user's approval; keep polling.
    Pending,
    /// 429 / 5xx / transport error — the enroll rate bucket tripped or the
    /// server/network blipped; keep polling until the join window ends.
    Retry,
    /// 401 (unknown/expired code), a stale timestamp, or any other 4xx —
    /// retrying cannot change the answer; stop and say why.
    Denied(String),
}

/// `Debug` redacts the session bearer (invariant-6 discipline).
impl core::fmt::Debug for CompleteOutcome {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Approved {
                token: _,
                expires_at_ms,
            } => f
                .debug_struct("Approved")
                .field("token", &"<redacted>")
                .field("expires_at_ms", expires_at_ms)
                .finish(),
            Self::ClaimPending { claimed_by } => f
                .debug_struct("ClaimPending")
                .field("claimed_by", claimed_by)
                .finish(),
            Self::Pending => f.write_str("Pending"),
            Self::Retry => f.write_str("Retry"),
            Self::Denied(reason) => f.debug_tuple("Denied").field(reason).finish(),
        }
    }
}

/// True when a tracker error body parses and its `error.code` equals
/// `code` (e.g. `stale_timestamp`) — the body decides some 400s.
fn tracker_error_code_is(body: &str, code: &str) -> bool {
    serde_json::from_str::<serde_json::Value>(body)
        .ok()
        .as_ref()
        .and_then(|value| value.get("error"))
        .and_then(|error| error.get("code"))
        .and_then(serde_json::Value::as_str)
        == Some(code)
}

fn complete_outcome(status: u16, body: &str) -> CompleteOutcome {
    match status {
        403 => CompleteOutcome::Pending,
        401 => CompleteOutcome::Denied(
            "The pairing code wasn't recognized — it may have expired. Start again.".to_owned(),
        ),
        429 => CompleteOutcome::Retry,
        500..=599 => CompleteOutcome::Retry,
        // A stale envelope timestamp means THIS machine's clock is off —
        // polling cannot fix it, but the user can.
        400 if tracker_error_code_is(body, "stale_timestamp") => CompleteOutcome::Denied(
            "This PC's clock is off, so the tracker rejected the request as too old — sync your computer's time and try again.".to_owned(),
        ),
        other => CompleteOutcome::Denied(format!("swarm enroll: HTTP {other}")),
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
            "The account server refused the sign-in ({code})."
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
    /// Anything else (400: the user name, a password under 10 characters, or
    /// the name did not pass).
    Denied(String),
}

fn signup_outcome(status: u16, body: &str) -> SignupOutcome {
    let (code, _) = tracker_error(body);
    match (status, code.as_deref()) {
        (409, Some("name_taken")) => SignupOutcome::Taken,
        (403, Some("signup_closed")) => SignupOutcome::Closed,
        (429, _) => SignupOutcome::Busy,
        (400, _) => SignupOutcome::Denied(
            "The account was not created — check the user name (3 to 32 letters, digits or . _ -), the password (at least 10 characters) and the name."
                .to_owned(),
        ),
        (_, Some(code)) => SignupOutcome::Denied(format!(
            "The account server refused the sign-up ({code})."
        )),
        (_, None) => SignupOutcome::Denied(format!(
            "The account server answered HTTP {status} to the sign-up."
        )),
    }
}

// ---------------------------------------------------------------------------
// Tracker client (thin; schannel TLS via the node-runtime connector, and
// redirects DISABLED — the MSP1 Authorization header must never be
// re-sent cross-host by a 3xx)
// ---------------------------------------------------------------------------

struct StartReply {
    /// SECRET (256-bit hex) — Rust state only, never IPC.
    device_code: String,
    user_code: String,
    expires_at_ms: u64,
}

/// `Debug` redacts the deviceCode (it is the enrollment bearer).
impl core::fmt::Debug for StartReply {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("StartReply")
            .field("device_code", &"<redacted>")
            .field("user_code", &self.user_code)
            .field("expires_at_ms", &self.expires_at_ms)
            .finish()
    }
}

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

#[derive(Clone)]
struct TrackerClient {
    base: String,
    agent: ureq::Agent,
    /// ADR-019 step 3: this machine's chat identity and its proof, said in
    /// each heartbeat while the chat node is up.
    chat_identity: Option<(String, String)>,
}

impl TrackerClient {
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

    fn new() -> Self {
        Self {
            base: tracker_url().trim_end_matches('/').to_owned(),
            chat_identity: None,
            // Same schannel connector + timeout + UA as
            // `node_runtime::http::https_agent` (the workspace TLS rule),
            // built here because enrollment must also pin `redirects(0)`:
            // a 3xx must surface as an error, never be followed with the
            // MSP1 Authorization header re-sent to another host.
            agent: ureq::AgentBuilder::new()
                .tls_connector(std::sync::Arc::new(
                    native_tls::TlsConnector::new().expect("schannel TlsConnector"),
                ))
                .redirects(0)
                .timeout(HTTP_TIMEOUT)
                .user_agent(ENROLL_UA)
                .build(),
        }
    }

    /// POST /api/v1/auth/device/start — plain JSON (unsigned; the
    /// "enroll" rate bucket on the server).
    fn device_start(&self, identity: &SwarmIdentity) -> Result<StartReply, String> {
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
        let value: serde_json::Value = resp
            .into_json()
            .map_err(|e| format!("swarm enroll: bad reply: {e}"))?;
        let field = |name: &str| -> Result<String, String> {
            value
                .get(name)
                .and_then(|v| v.as_str())
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("swarm enroll: reply missing {name}"))
        };
        let expires_at_ms = parse_iso_ms(&field("expiresAt")?)
            .ok_or_else(|| "swarm enroll: reply expiresAt is not an ISO timestamp".to_owned())?;
        Ok(StartReply {
            device_code: field("deviceCode")?,
            user_code: field("userCode")?,
            expires_at_ms,
        })
    }

    /// POST /api/v1/auth/device/complete — MSP1-signed (no session yet:
    /// the tracker's `sessionRequired: false` for this route). Transport
    /// errors are surfaced as `Err` — the poller treats them as Retry.
    fn device_complete(
        &self,
        identity: &SwarmIdentity,
        device_code: &str,
    ) -> Result<CompleteOutcome, String> {
        let path = "/api/v1/auth/device/complete";
        let body = canonical_json(&json!({ "deviceCode": device_code }))
            .ok_or_else(|| "swarm enroll: canonical body".to_owned())?;
        let auth = msp1_authorization(&identity.identity, "POST", path, &body)?;
        let resp = self
            .agent
            .post(&format!("{}{path}", self.base))
            .set("content-type", "application/json")
            .set("authorization", &auth)
            .send_string(&body);
        match resp {
            Ok(resp) if resp.status() == 200 => {
                let value: serde_json::Value = resp
                    .into_json()
                    .map_err(|e| format!("swarm enroll: bad reply: {e}"))?;
                // Gate (a) handshake: a claimed-but-unconfirmed code answers
                // claim_pending INSTEAD of a session — the claimer's masked
                // user name (masked) rides along for the ConfirmClaim prompt.
                if value.get("status").and_then(|v| v.as_str()) == Some("claim_pending") {
                    let claimed_by = value
                        .get("claimedBy")
                        .and_then(|v| v.as_str())
                        .filter(|s| !s.trim().is_empty())
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            "swarm enroll: claim_pending without claimedBy".to_owned()
                        })?;
                    return Ok(CompleteOutcome::ClaimPending { claimed_by });
                }
                let token = value
                    .get("token")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| "swarm enroll: reply missing token".to_owned())?;
                let expires_at_ms = parse_iso_ms(
                    value
                        .get("expiresAt")
                        .and_then(|v| v.as_str())
                        .ok_or("swarm enroll: reply missing expiresAt")?,
                )
                .ok_or_else(|| {
                    "swarm enroll: reply expiresAt is not an ISO timestamp".to_owned()
                })?;
                Ok(CompleteOutcome::Approved {
                    token,
                    expires_at_ms,
                })
            }
            Ok(resp) => Err(format!("swarm enroll: HTTP {}", resp.status())),
            Err(ureq::Error::Status(status, resp)) => {
                // The body decides: 400 stale_timestamp is THIS machine's
                // clock, not a bad code.
                let body = read_error_body(resp);
                Ok(complete_outcome(status, &body))
            }
            Err(e) => Err(format!("swarm enroll: {e}")),
        }
    }

    /// POST /api/v1/auth/device/claim-confirm — MSP1-signed exactly like
    /// `device_complete` (no session yet). `accept` answers a pending
    /// account claim: the tracker binds on accept and frees the code on
    /// deny. Returns the HTTP status; the caller treats anything but 200
    /// as "keep polling" (a transient failure resolves on the next
    /// complete poll either way).
    fn claim_confirm(
        &self,
        identity: &SwarmIdentity,
        device_code: &str,
        accept: bool,
    ) -> Result<u16, String> {
        let path = "/api/v1/auth/device/claim-confirm";
        let body = canonical_json(&json!({ "deviceCode": device_code, "accept": accept }))
            .ok_or_else(|| "swarm enroll: canonical body".to_owned())?;
        let auth = msp1_authorization(&identity.identity, "POST", path, &body)?;
        match self
            .agent
            .post(&format!("{}{path}", self.base))
            .set("content-type", "application/json")
            .set("authorization", &auth)
            .send_string(&body)
        {
            Ok(_) => Ok(200),
            Err(ureq::Error::Status(status, _)) => Ok(status),
            Err(e) => Err(format!("swarm enroll: {e}")),
        }
    }

    /// POST /api/v1/auth/device/login (ADR-019 / tracker ADR-046) —
    /// MSP1-signed exactly like `device_complete` (no session yet): the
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
    ) -> Result<Vec<crate::account_directory::AccountMachineDto>, Option<u16>> {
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
            machines.push(crate::account_directory::AccountMachineDto {
                installation_id,
                label,
                last_seen_at_ms,
                signaling_device_id,
                is_self: false,
                room_id,
                chat_peer_id,
                chat_peer_proof,
            });
        }
        Ok(machines)
    }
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

/// ADR-019: how many ticks (30 s each) the heartbeat goes out WITHOUT the
/// room field after the tracker refused it, before it is tried again — a
/// tracker rolled back and then forward must not leave the machines
/// ungrouped until a restart.
const ROOM_RETRY_TICKS: u32 = 20;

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

/// Start the join flow: mint a cycle, hand the work to the join thread,
/// return immediately. The command itself does NO network I/O — a sync
/// Tauri command runs on the WebView dispatch thread, and the start POST
/// can take up to the 15 s timeout.
#[tauri::command]
pub fn swarm_join(app: AppHandle) -> CmdResult<()> {
    let cycle = {
        let services = app.state::<crate::commands::AppServices>();
        services.swarm.begin_cycle()
    };
    spawn_join(app, cycle)
}

/// Abandon an in-flight join (the modal's Cancel). Works in every join
/// phase — including while the start POST is still in flight: the cycle
/// bump makes the join thread's late result a no-op.
#[tauri::command]
pub fn swarm_cancel_join(app: AppHandle) -> CmdResult<()> {
    let dto = app
        .state::<crate::commands::AppServices>()
        .swarm
        .cancel_local();
    let _ = app.emit(crate::commands::events::SWARM, dto);
    Ok(())
}

/// Leave the swarm locally. NOTE: this clears the local membership (state
/// + the credstore session) only — the DASHBOARD-side revoke remains
/// authoritative for the account binding. The server keeps this machine's
/// row until the account owner revokes it there; local leave just stops
/// the app from presenting (and heartbeating) a session it no longer wants.
#[tauri::command]
pub fn swarm_leave(app: AppHandle) -> CmdResult<()> {
    let dto = {
        let services = app.state::<crate::commands::AppServices>();
        let swarm = &services.swarm;
        let mut guard = swarm.state.lock().expect("swarm state");
        swarm.cycle.fetch_add(1, Ordering::SeqCst);
        swarm.join_cancel.store(true, Ordering::SeqCst);
        *guard = SwarmState::NotJoined;
        guard.clone()
    };
    clear_session(&crate::credstore::WindowsCredStore);
    // The account ended for this machine: its trust and its chat end with
    // it, as on every other way out (review, 2026-11-30).
    forget_account_trust(&app);
    // No membership, no account view (security review finding 2).
    app.state::<crate::commands::AppServices>()
        .account_directory
        .clear();
    let _ = app.emit(crate::commands::events::SWARM, dto);
    Ok(())
}

/// Answer a pending account claim ([`SwarmState::ConfirmClaim`]): the join
/// thread picks the answer up and POSTs the signed confirm (only it holds
/// the deviceCode). Errors when no claim prompt is on screen.
#[tauri::command]
pub fn swarm_claim_answer(app: AppHandle, accept: bool) -> CmdResult<()> {
    let services = app.state::<crate::commands::AppServices>();
    if !services.swarm.answer_claim(accept) {
        return Err("no claim is waiting for an answer".to_owned());
    }
    Ok(())
}

/// Gate (d) re-key: mint a FRESH Ed25519 device seed (new installation id)
/// and drop the local session. The old identity is gone for good — its
/// server row dies with the dashboard-side revoke (heartbeats already
/// stopped here), and the new identity must enroll from scratch (fresh
/// pairing code, fresh claim confirm, fresh consent on every other
/// machine). This is the owner's recovery path when the never-rotating
/// seed is suspected stolen: docs/security/device-seed-theft.md.
#[tauri::command]
pub fn swarm_rekey(app: AppHandle) -> CmdResult<String> {
    let dto = {
        let services = app.state::<crate::commands::AppServices>();
        let swarm = &services.swarm;
        let mut guard = swarm.state.lock().expect("swarm state");
        swarm.cycle.fetch_add(1, Ordering::SeqCst);
        swarm.join_cancel.store(true, Ordering::SeqCst);
        *guard = SwarmState::NotJoined;
        guard.clone()
    };
    // Mint the new seed FIRST (security review note): a credstore failure
    // then leaves everything untouched instead of a cleared session with
    // the suspected-stolen identity still installed.
    let identity = SwarmIdentity::rekey(&crate::credstore::WindowsCredStore)?;
    clear_session(&crate::credstore::WindowsCredStore);
    // The account ended for this machine: its trust and its chat end with
    // it (review, 2026-11-30).
    forget_account_trust(&app);
    // The old identity's account view is dead (finding 2).
    app.state::<crate::commands::AppServices>()
        .account_directory
        .clear();
    let _ = app.emit(crate::commands::events::SWARM, dto);
    Ok(identity.installation_id())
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

/// The account server's password bound: 1..=128 characters to sign in, at
/// least 10 to create an account.
fn check_password(password: &str, minimum: usize) -> Result<(), String> {
    let count = password.chars().count();
    if (minimum..=128).contains(&count) {
        Ok(())
    } else if minimum > 1 {
        Err("Use a password of 10 to 128 characters.".to_owned())
    } else {
        Err("Enter the password.".to_owned())
    }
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
    check_password(&password, 10)?;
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
        swarm.join_cancel.store(true, Ordering::SeqCst);
        *guard = SwarmState::NotJoined;
        guard.clone()
    };
    // Credstore I/O and file changes after the state lock drops (the
    // swarm_leave ordering). The token is read before it is cleared — only
    // to end it on the tracker.
    let session = load_session(&crate::credstore::WindowsCredStore);
    clear_session(&crate::credstore::WindowsCredStore);
    let forgotten = forget_account_trust(&app);
    eprintln!("[swarm] signed out ({forgotten} pairings forgotten)");
    app.state::<crate::commands::AppServices>()
        .account_directory
        .clear();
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

/// Leaving an account ends the trust made in it: account machines pair
/// with each other silently (ADR-019), so a pairing here means "this
/// machine was in their account". Every pairing is forgotten in one write
/// — the secret is shared, so this cuts both directions — with a pairing
/// event per machine (the window re-reads its list), and a sign-in makes
/// them again with the new account's machines. Returns how many there were.
fn forget_account_trust(app: &AppHandle) -> usize {
    // ADR-019 (2026-11-30): the room is the account's — its chat ends with
    // the account. The word stays saved: a sign-in joins it again.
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
                            // ADR-019 (2026-11-30): the room belongs to the
                            // account — a saved word joins its chat again,
                            // under this account's key (the first join of a
                            // kit, or a machine that just moved, needs it).
                            crate::human_chat::rejoin_saved_room(&app);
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

/// Handle one Approved `/complete` outcome for the credstore + state:
/// cycle currency is checked BEFORE the session is written (a stale
/// poller must not resurrect a session the user just cleared), and a
/// cycle that goes stale between that check and the apply gets a
/// compensating clear of the just-written session.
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

/// The join worker: identity + start POST + the approval poll, all off
/// the UI thread. The deviceCode never leaves this thread's stack.
/// Returns Err only when the thread itself could not spawn.
fn spawn_join(app: AppHandle, cycle: u64) -> CmdResult<()> {
    std::thread::Builder::new()
        .name("swarm-join".into())
        .spawn(move || {
            let identity = match SwarmIdentity::load_or_create(&crate::credstore::WindowsCredStore)
            {
                Ok(identity) => identity,
                Err(reason) => {
                    apply_state(&app, cycle, SwarmState::Failed { reason });
                    return;
                }
            };
            let client = TrackerClient::new();
            let start = match client.device_start(&identity) {
                Ok(start) => start,
                Err(reason) => {
                    apply_state(&app, cycle, SwarmState::Failed { reason });
                    return;
                }
            };
            // Cancelled while the start POST was in flight: the cycle
            // bump already returned the user to NotJoined — stand down.
            let user_code = start.user_code.clone();
            if !apply_state(
                &app,
                cycle,
                SwarmState::Joining {
                    user_code: start.user_code,
                    expires_at_ms: start.expires_at_ms,
                },
            ) {
                return;
            }
            let device_code = start.device_code; // never leaves this thread
            let expires_at_ms = start.expires_at_ms;
            loop {
                std::thread::sleep(JOIN_POLL_PERIOD);
                {
                    let services = app.state::<crate::commands::AppServices>();
                    if services.swarm.join_cancel.load(Ordering::SeqCst)
                        || services.swarm.cycle.load(Ordering::SeqCst) != cycle
                    {
                        return;
                    }
                }
                if join_expired(expires_at_ms, now_ms()) {
                    apply_state(
                        &app,
                        cycle,
                        SwarmState::Failed {
                            reason:
                                "The pairing code expired before it was approved — start again."
                                    .to_owned(),
                        },
                    );
                    return;
                }
                match client.device_complete(&identity, &device_code) {
                    Ok(CompleteOutcome::Approved {
                        token,
                        expires_at_ms: session_expires,
                    }) => {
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
                                    expires_at_ms: session_expires,
                                    account: None,
                                    account_key: None,
                                },
                            )
                        };
                        match outcome {
                            Approval::Applied(dto) => {
                                let _ = app.emit(crate::commands::events::SWARM, dto);
                                let _ = spawn_heartbeat(app, identity, cycle);
                            }
                            Approval::Stale(orphan) => {
                                // Like the sign-in worker: the tracker minted
                                // this session after a sign-out won here.
                                eprintln!(
                                    "[swarm] the enrolment finished after a sign-out — leaving \
                                     the account again on the server"
                                );
                                sign_out_or_keep(
                                    &crate::credstore::WindowsCredStore,
                                    &orphan.token,
                                    client.device_logout(&identity, &orphan.token),
                                );
                            }
                            Approval::SaveFailed(reason) => {
                                apply_state(&app, cycle, SwarmState::Failed { reason });
                            }
                        }
                        return;
                    }
                    Ok(CompleteOutcome::ClaimPending { claimed_by }) => {
                        // Gate (a): the machine asks its own user before any
                        // account binding sticks. Show the claimer and wait.
                        if !apply_state(
                            &app,
                            cycle,
                            SwarmState::ConfirmClaim {
                                claimed_by,
                                expires_at_ms,
                            },
                        ) {
                            return;
                        }
                        let accept = loop {
                            std::thread::sleep(CLAIM_ANSWER_POLL);
                            let services = app.state::<crate::commands::AppServices>();
                            if services.swarm.join_cancel.load(Ordering::SeqCst)
                                || services.swarm.cycle.load(Ordering::SeqCst) != cycle
                            {
                                return;
                            }
                            if let Some(answer) = services.swarm.take_claim_answer() {
                                break answer;
                            }
                            if join_expired(expires_at_ms, now_ms()) {
                                apply_state(
                                    &app,
                                    cycle,
                                    SwarmState::Failed {
                                        reason: "The pairing code expired before the claim was \
                                                 confirmed — start again."
                                            .to_owned(),
                                    },
                                );
                                return;
                            }
                        };
                        // Best-effort confirm: on a transport blip the next
                        // complete poll re-reports claim_pending and the
                        // prompt waits for another click.
                        let _ = client.claim_confirm(&identity, &device_code, accept);
                        if !accept {
                            // Denied: the code is pending again — back to the
                            // pairing-code screen for the right owner (a
                            // deny can repeat — the next claim may be
                            // someone else's).
                            if !apply_state(
                                &app,
                                cycle,
                                SwarmState::Joining {
                                    user_code: user_code.clone(),
                                    expires_at_ms,
                                },
                            ) {
                                return;
                            }
                        }
                        continue;
                    }
                    // Pending (403), rate-limited (429), server errors
                    // (5xx), and transport blips all keep polling until
                    // the join-window expiry above stops the loop.
                    Ok(CompleteOutcome::Pending | CompleteOutcome::Retry) | Err(_) => continue,
                    Ok(CompleteOutcome::Denied(reason)) => {
                        apply_state(&app, cycle, SwarmState::Failed { reason });
                        return;
                    }
                }
            }
        })
        .map_err(|e| format!("swarm enroll: couldn't start the join task: {e}"))
        .map(|_| ())
}

/// Heartbeat every 60 s while Joined (every other 30 s tick), the account
/// directory poll on each tick (ADR-013 P2 — the rail's discovery source
/// and the host-side consent-membership cache, so its freshness bounds how
/// long a freshly-added machine waits before first connect works).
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
            // must not wait a poll period — and is an even one, so the
            // heartbeat that tells the account this machine is on goes out
            // with the first directory read.
            let mut tick: u32 = 1;
            let mut first_tick = true;
            // ADR-019: (the saved room word, its room id) derived last, and
            // the tick at which the tracker last refused the room field.
            let mut room_cache: Option<(Option<String>, Option<String>)> = None;
            let mut room_refused_at: Option<u32> = None;
            // ADR-019 (2026-11-30): said once while the tracker leaves a room
            // move for later.
            let mut room_move_deferred = false;
            // ADR-019 step 3: the chat identity said last, and the tick at
            // which the tracker last refused the field (a tracker from before
            // it refuses the WHOLE heartbeat — its schema is strict).
            let mut chat_cache: Option<Option<(String, String)>> = None;
            let mut chat_refused_at: Option<u32> = None;
            // ADR-019: saving or clearing the room word (human_chat) sends
            // here; the tick then reports the room at once.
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
                    // ADR-019: a room word saved or cleared wakes the tick
                    // at once; anything else waits the poll period.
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
                            // ADR-019: only a session that came from the
                            // sign-in carries account trust to end.
                            let from_sign_in = session.account.is_some();
                            // ADR-019 (2026-11-30): the key the room word is
                            // stretched with; read again every tick, like the
                            // token — it belongs to this session.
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
                                (signaling, name),
                                from_sign_in,
                                account_key,
                                chat,
                            )
                        }
                        _ => return, // superseded by a newer cycle's state
                    }
                };
                // ADR-019: the room follows the saved word, read every tick
                // (a settings read; the id costs one Argon2id, so it is
                // derived when the word changes, not every minute).
                let room_word = crate::human_chat::saved_room_word(&app);
                let room_changed = room_cache.as_ref().map(|(word, _)| word) != Some(&room_word);
                if room_changed {
                    // ADR-019 (2026-11-30): the word opens a room only inside
                    // its account — it is stretched with the account key. A
                    // word without a key (the session is not from the
                    // sign-in) opens none.
                    let room_id = match (room_word.as_deref(), account_key) {
                        (Some(word), Some(key)) => {
                            Some(crate::human_chat::room_id_for_word(word, &key))
                        }
                        (Some(_), None) => {
                            eprintln!(
                                "[swarm] a room word is saved, but this session has no account \
                                 key — this machine is in no room"
                            );
                            None
                        }
                        (None, _) => None,
                    };
                    eprintln!(
                        "[swarm] this machine's room: {}",
                        room_id.as_deref().unwrap_or("none")
                    );
                    room_cache = Some((room_word, room_id));
                    // A new word gets its chance again on a tracker that
                    // refused the field before, and it is a new request
                    // to the tracker: the window is told again if this
                    // one has to wait.
                    room_refused_at = None;
                    room_move_deferred = false;
                }
                let in_room = room_cache.as_ref().is_some_and(|(word, _)| word.is_some());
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
                // Heartbeat every other tick (60 s, the P1 cadence) — and at
                // once when the room word changed. It goes out BEFORE the
                // directory read of its tick, so that read never follows a
                // room the tracker has not heard yet: a machine that just
                // typed its word sees its room on the same tick.
                // ADR-019 step 3: the chat identity goes out as soon as it is
                // known (or gone), and then with every heartbeat; a tracker
                // that refused it gets it again after a while ([`ROOM_RETRY_TICKS`]).
                let chat_changed = chat_cache.as_ref() != Some(&chat);
                chat_cache = Some(chat.clone());
                let say_chat = chat.is_some()
                    && !chat_refused_at.is_some_and(|at| tick.wrapping_sub(at) < ROOM_RETRY_TICKS);
                if tick.is_multiple_of(2) || room_changed || chat_changed {
                    let (signaling, name) = &contact;
                    let beat = |with_chat: bool| {
                        let client = if with_chat {
                            client
                                .clone()
                                .with_chat_identity(chat.as_ref().map(|c| c.0.clone()), chat.as_ref().map(|c| c.1.clone()))
                        } else {
                            client.clone()
                        };
                        client
                            .heartbeat_reply(
                                &identity,
                                &session_token,
                                signaling.as_deref(),
                                name,
                                room_field,
                            )
                            .ok()
                    };
                    let mut reply = beat(say_chat);
                    if say_chat && reply.as_ref().is_some_and(|reply| reply.room_refused) {
                        // Maybe only the chat identity was refused (a tracker
                        // from before it): once more without it.
                        let again = beat(false);
                        if again.as_ref().is_some_and(|again| !again.room_refused) {
                            chat_refused_at = Some(tick);
                            reply = again;
                        }
                    }
                    if !matches!(room_field, RoomField::Unreported)
                        && reply.as_ref().is_some_and(|reply| reply.room_refused)
                    {
                        eprintln!(
                            "[swarm] the account server refused the room field — it has no \
                             rooms; the room is not reported for the next few minutes"
                        );
                        room_refused_at = Some(tick);
                        // The heartbeat itself is not lost: once more, at
                        // once, without the field.
                        reply = client
                            .heartbeat_reply(
                                &identity,
                                &session_token,
                                signaling.as_deref(),
                                name,
                                RoomField::Unreported,
                            )
                            .ok();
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
                        crate::human_chat::rejoin_saved_room(&app);
                    }
                    let status = reply.as_ref().map(|reply| reply.status);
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
                            // Membership is gone: the directory cache dies with
                            // it (finding 2 — never leave a stale account view
                            // behind an exited poller).
                            app.state::<crate::commands::AppServices>()
                                .account_directory
                                .clear();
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
                }
                // Directory every tick (30 s) — the discovery + membership
                // snapshot. A successful poll also PRUNES armed account
                // intents for machines no longer in the account (security
                // review finding 3); a transport blip keeps the last
                // snapshot; auth death (401/404) FAILS CLOSED — an empty
                // cache means a revoked installation's proof immediately
                // stops matching "same account" (finding 2).
                match client.account_directory(&identity, &session_token) {
                    // ADR-019: an empty answer is a real one — this machine is in
                    // no room, so it is in no group: the snapshot empties and the
                    // pairings made in the account go. With a word saved, the
                    // tracker has simply not heard the room yet (the heartbeat
                    // that carries it did not get through): the last snapshot
                    // stays.
                    Ok(machines) if machines.is_empty() && in_room => {}
                    Ok(machines) => {
                        let present: Vec<String> =
                            machines.iter().map(|m| m.installation_id.clone()).collect();
                        {
                            let services = app.state::<crate::commands::AppServices>();
                            // Security review, S4: a sign-out, leave or rekey
                            // may have run while this poll was in flight — its
                            // answer must not refill the cache they emptied.
                            if !heartbeat_owns_account(&app, cycle, &session_token) {
                                return;
                            }
                            services
                                .account_directory
                                .update(&identity.installation_id(), machines.clone());
                        }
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

/// ADR-019: the room word was saved or cleared — the heartbeat loop
/// wakes to report the room at once instead of at its next tick. No
/// loop is running (not signed in): nothing to wake.
pub(crate) fn room_word_changed(app: &AppHandle) {
    // The list of the PREVIOUS room must not vouch a Join for the new one
    // (ADR-019): the chat node can be up in the new room a second later,
    // and the list is read only every thirty seconds. It goes now, and the
    // woken loop reads the new room's list at once (security review).
    app.state::<crate::commands::AppServices>()
        .account_directory
        .clear();
    wake_heartbeat(app);
}

/// Wake the heartbeat loop for a tick at once — and nothing else changes
/// (the room word's own wake, which also drops the machine list, is
/// [`room_word_changed`]). ADR-019 step 3: used when this machine's chat
/// identity becomes known, or its chat node goes, so it is said — or no
/// longer said — at once.
pub(crate) fn wake_heartbeat(app: &AppHandle) {
    let services = app.state::<crate::commands::AppServices>();
    if let Some(wake) = services.swarm.room_wake.lock().expect("room wake").as_ref() {
        let _ = wake.send(());
    }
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
        // Kit only (ADR-019 live test): DEEPFLUX_TEST_ACCOUNT and
        // DEEPFLUX_TEST_PASSWORD sign this test machine in at start —
        // the test driver cannot type into the window's sign-in card.
        // DEEPFLUX_TEST_MOVE=1 confirms a move out of another account.
        #[cfg(deepflux_staging_kit)]
        if let (Ok(email), Ok(password)) = (
            std::env::var("DEEPFLUX_TEST_ACCOUNT"),
            std::env::var("DEEPFLUX_TEST_PASSWORD"),
        ) {
            let move_other = std::env::var("DEEPFLUX_TEST_MOVE").is_ok_and(|value| value == "1");
            let cycle = app
                .state::<crate::commands::AppServices>()
                .swarm
                .begin_cycle();
            let _ = spawn_sign_in(app, cycle, email, password, None, move_other);
        }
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

    #[test]
    fn join_expiry_follows_the_clock() {
        assert!(!join_expired(1_000, 999));
        assert!(join_expired(1_000, 1_000)); // boundary counts as expired
        assert!(join_expired(1_000, 2_000));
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
                SignupOutcome::Denied(reason) if reason.contains("10 characters")
            ),
            "a failed sign-up names the server's bounds"
        );
        assert_eq!(
            signup_outcome(500, ""),
            SignupOutcome::Denied(
                "The account server answered HTTP 500 to the sign-up.".to_owned()
            )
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

    /// The app's real prover (identity from the seed store) makes a proof
    /// that the host-side check accepts for the same request fields — the
    /// live test of 2026-11-29 found the check failing on real machines, and
    /// nothing connected the two sides in a test before.
    #[test]
    fn the_app_account_prover_makes_a_proof_the_host_accepts() {
        let creds = InMemorySessionStore::default();
        let identity = SwarmIdentity::load_or_create(&creds).unwrap();
        let prover = identity.account_prover();
        let now = now_ms();
        let proof = prover
            .prove(
                "0123456789abcdef",
                "fedcba9876543210",
                "sess-1",
                "msg-1",
                now,
            )
            .expect("the signer works");
        assert_eq!(proof.installation_id, identity.installation_id());
        assert!(
            node_runtime::account_proof::verify_account_proof(
                Some(&proof),
                "0123456789abcdef",
                "fedcba9876543210",
                "sess-1",
                "msg-1",
                now,
            ),
            "the same fields must verify"
        );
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
            check_password("123456789", 10),
            Err("Use a password of 10 to 128 characters.".to_owned())
        );
        assert_eq!(
            check_password(&"p".repeat(129), 1),
            Err("Enter the password.".to_owned())
        );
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
    fn complete_outcome_classifies_the_frozen_statuses() {
        let body = |code: &str| format!(r#"{{"error":{{"code":"{code}","message":"x"}}}}"#);
        // 403 pending; 401 terminal with the pairing-code copy.
        assert!(matches!(
            complete_outcome(403, &body("pending")),
            CompleteOutcome::Pending
        ));
        match complete_outcome(401, &body("unauthorized")) {
            CompleteOutcome::Denied(reason) => assert!(reason.contains("pairing code")),
            other => panic!("401 must be terminal, got {other:?}"),
        }
        // 429 (the shared enroll bucket) and 5xx retry — the poller keeps
        // going until the join window expires.
        assert!(matches!(
            complete_outcome(429, &body("rate_limited")),
            CompleteOutcome::Retry
        ));
        assert!(matches!(
            complete_outcome(500, &body("internal")),
            CompleteOutcome::Retry
        ));
        assert!(matches!(
            complete_outcome(503, &body("unavailable")),
            CompleteOutcome::Retry
        ));
        // 400 stale_timestamp is THIS machine's clock — terminal, with
        // copy that names the actual cause.
        match complete_outcome(400, &body("stale_timestamp")) {
            CompleteOutcome::Denied(reason) => {
                assert!(reason.to_lowercase().contains("clock"), "got {reason:?}")
            }
            other => panic!("stale_timestamp must be terminal, got {other:?}"),
        }
        // Any other 4xx is terminal-generic.
        assert!(matches!(
            complete_outcome(400, &body("invalid_body")),
            CompleteOutcome::Denied(_)
        ));
        assert!(matches!(
            complete_outcome(404, "{}"),
            CompleteOutcome::Denied(_)
        ));
        // The body is only trusted for the code comparison — garbage
        // bodies never crash the classifier.
        assert!(matches!(
            complete_outcome(400, "not json"),
            CompleteOutcome::Denied(_)
        ));
    }

    #[test]
    fn tracker_url_gate_allows_https_loopback_and_debug_only() {
        // Release-build rules (the pure decision; tracker_url itself sees
        // this build's cfg!(debug_assertions)).
        assert!(allow_tracker_url(
            "https://modelswarm.deepflux.space",
            false
        ));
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
        assert!(!allow_tracker_url("ftp://modelswarm.deepflux.space", false));
        assert!(!allow_tracker_url("no-schema-here", false));
        // Debug builds keep the escape hatch for any dev target.
        assert!(allow_tracker_url("http://staging.example.com", true));
        // Authority parsing: userinfo and ports stripped, path ignored.
        assert!(is_loopback_host(authority_host("127.0.0.1:9/x?y")));
        assert!(is_loopback_host(authority_host("user@LOCALHOST:80/")));
    }

    #[test]
    fn start_reply_and_complete_outcome_debug_redact_secrets() {
        let start = StartReply {
            device_code: "d".repeat(64),
            user_code: "AB2CDEFG".to_owned(),
            expires_at_ms: 1,
        };
        let dbg = format!("{start:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("dddd"));
        assert!(dbg.contains("AB2CDEFG"), "the userCode is display-safe");

        let approved = CompleteOutcome::Approved {
            token: "t".repeat(64),
            expires_at_ms: 1,
        };
        let dbg = format!("{approved:?}");
        assert!(dbg.contains("<redacted>"));
        assert!(!dbg.contains("tttt"));
        // Panics in earlier match arms printed these via Debug — make sure
        // the non-secret variants still render.
        assert_eq!(format!("{:?}", CompleteOutcome::Pending), "Pending");
        assert_eq!(format!("{:?}", CompleteOutcome::Retry), "Retry");
    }

    /// Cancel while the start POST is still in flight: the cycle bump
    /// must discard the join thread's late result (the old
    /// swarm_cancel_join no-op'd in this window and the Joining state
    /// landed afterwards anyway).
    #[test]
    fn cancel_during_start_discards_the_late_result() {
        let service = SwarmService::default();
        let join_cycle = service.begin_cycle(); // swarm_join spawns, start in flight
        // User cancels now — before any Joining state existed.
        let dto = service.cancel_local();
        assert!(matches!(dto, SwarmState::NotJoined));
        // The start POST succeeds late; the thread tries to apply Joining.
        assert!(
            service
                .try_apply(
                    join_cycle,
                    SwarmState::Joining {
                        user_code: "AB2CDEFG".to_owned(),
                        expires_at_ms: 1,
                    }
                )
                .is_none(),
            "a stale cycle must not apply Joining"
        );
        assert!(matches!(service.current(), SwarmState::NotJoined));
        // Cancel also stands down an in-flight approval poll...
        let join2 = service.begin_cycle();
        assert!(
            service
                .try_apply(
                    join2,
                    SwarmState::Joining {
                        user_code: "AB2CDEFG".to_owned(),
                        expires_at_ms: u64::MAX,
                    }
                )
                .is_some()
        );
        let dto = service.cancel_local();
        assert!(matches!(dto, SwarmState::NotJoined));
        // ...but never tears down an established membership.
        let joined_cycle = service.begin_cycle();
        assert!(
            service
                .try_apply(
                    joined_cycle,
                    SwarmState::Joined {
                        installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".to_owned(),
                        session_expires_at_ms: u64::MAX,
                        account: None,
                    }
                )
                .is_some()
        );
        let dto = service.cancel_local();
        assert!(matches!(dto, SwarmState::Joined { .. }), "cancel ≠ leave");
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

    #[test]
    fn wire_contract_against_a_stub_tracker() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured: std::sync::Arc<Mutex<Vec<CapturedRequest>>> = Default::default();
        let sink = captured.clone();

        // start → 200 userCode; complete: 403 pending → 429 (enroll bucket)
        // → 503 → transport drop → 200 token; heartbeat → 200 seenAt. The
        // retryable middle answers must not stop the sequence.
        std::thread::spawn(move || {
            let start = http_response(
                "200 OK",
                r#"{"deviceCode":"882c895e6a1d4f7bb1c2d3e4f5a6b7c8d9e0f1a2b3c4d5e6f7a8b9c0d1e2f3a4","userCode":"AB2CDEFG","verifyUrl":"https://modelswarm.deepflux.space/account","expiresAt":"2030-01-01T00:00:00.000Z"}"#,
            );
            let pending = http_response("403 Forbidden", r#"{"error":{"code":"pending"}}"#);
            let limited = http_response(
                "429 Too Many Requests",
                r#"{"error":{"code":"rate_limited","retryable":true}}"#,
            );
            let unavailable = http_response(
                "503 Service Unavailable",
                r#"{"error":{"code":"internal","retryable":true}}"#,
            );
            let approved = http_response(
                "200 OK",
                r#"{"token":"77aa11223344556677889900aabbccddeeff00112233445566778899aabbccdd","expiresAt":"2030-01-01T00:00:00.000Z"}"#,
            );
            let heartbeat = http_response("200 OK", r#"{"seenAt":"2026-11-19T00:00:00.000Z"}"#);
            let script: [Option<&str>; 7] = [
                Some(&start),
                Some(&pending),
                Some(&limited),
                Some(&unavailable),
                None, // transport drop
                Some(&approved),
                Some(&heartbeat),
            ];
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
        let start = client.device_start(&identity).unwrap();
        assert_eq!(start.user_code, "AB2CDEFG");
        assert_eq!(start.user_code.len(), 8);
        assert!(
            start.expires_at_ms > now_ms(),
            "stub expiry is in the future"
        );

        // -- complete: pending, rate-limited, unavailable, dropped — then
        //    approved. The retryable answers surface as Retry/Err, not as
        //    terminal failures.
        assert_eq!(
            client
                .device_complete(&identity, &start.device_code)
                .unwrap(),
            CompleteOutcome::Pending
        );
        assert_eq!(
            client
                .device_complete(&identity, &start.device_code)
                .unwrap(),
            CompleteOutcome::Retry,
            "429 must classify as Retry"
        );
        assert_eq!(
            client
                .device_complete(&identity, &start.device_code)
                .unwrap(),
            CompleteOutcome::Retry,
            "5xx must classify as Retry"
        );
        assert!(
            client
                .device_complete(&identity, &start.device_code)
                .is_err(),
            "a transport drop surfaces as Err for the poller to retry"
        );
        let token = match client
            .device_complete(&identity, &start.device_code)
            .unwrap()
        {
            CompleteOutcome::Approved {
                token,
                expires_at_ms,
            } => {
                assert!(expires_at_ms > now_ms());
                token
            }
            other => panic!("expected approval, got {other:?}"),
        };

        // -- heartbeat -------------------------------------------------------
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity,
                    &token,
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
        let requests = recorded(&captured, 7);
        let (
            start_req,
            complete_pending,
            _limited,
            _unavailable,
            _dropped,
            complete_ok,
            heartbeat_req,
        ) = (
            &requests[0],
            &requests[1],
            &requests[2],
            &requests[3],
            &requests[4],
            &requests[5],
            &requests[6],
        );

        // Exact paths.
        assert_eq!(start_req.method, "POST");
        assert_eq!(start_req.path, "/api/v1/auth/device/start");
        assert_eq!(complete_pending.path, "/api/v1/auth/device/complete");
        assert_eq!(complete_ok.path, "/api/v1/auth/device/complete");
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
        assert_eq!(
            complete_ok.body,
            format!("{{\"deviceCode\":\"{}\"}}", start.device_code)
        );
        assert_eq!(complete_pending.body, complete_ok.body);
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

        // complete/heartbeat carry the MSP1 header; decode and verify the
        // envelope exactly as the tracker's decodeAuthorization does.
        for (request, path) in [
            (complete_ok, "/api/v1/auth/device/complete"),
            (heartbeat_req, heartbeat_req.path.as_str()),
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
            assert_eq!(
                envelope.body_digest,
                format!(
                    "sha256:{}",
                    hex_lower(&Sha256::digest(request.body.as_bytes()))
                )
            );
        }

        // The session rides ONLY on the heartbeat's x-msp-session header.
        assert_eq!(complete_ok.header("x-msp-session"), None);
        assert_eq!(heartbeat_req.header("x-msp-session"), Some(token.as_str()));
    }

    /// 401 on /complete is terminal with the pairing-code copy (unknown or
    /// expired device code — the dashboard never approved).
    #[test]
    fn complete_401_is_terminal() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let denied = http_response("401 Unauthorized", r#"{"error":{"code":"unauthorized"}}"#);
            for _ in 0..1 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                serve_exchange(stream, Some(&denied));
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        match client
            .device_complete(&identity, "00".repeat(32).as_str())
            .unwrap()
        {
            CompleteOutcome::Denied(reason) => {
                assert!(reason.contains("pairing code"), "got {reason:?}");
            }
            other => panic!("401 must be terminal, got {other:?}"),
        }
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }

    /// 400 stale_timestamp is terminal with the clock copy — the tracker's
    /// body decides, not the bare status.
    #[test]
    fn complete_400_stale_timestamp_names_the_clock() {
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let stale = http_response(
                "400 Bad Request",
                r#"{"error":{"code":"stale_timestamp","message":"envelope ts outside the ±120 s replay window"}}"#,
            );
            for _ in 0..1 {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                serve_exchange(stream, Some(&stale));
            }
        });
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", format!("http://{addr}")) };
        let identity = SwarmIdentity::load_or_create(&InMemorySessionStore::default()).unwrap();
        let client = TrackerClient::new();
        match client
            .device_complete(&identity, "00".repeat(32).as_str())
            .unwrap()
        {
            CompleteOutcome::Denied(reason) => {
                assert!(reason.to_lowercase().contains("clock"), "got {reason:?}");
            }
            other => panic!("stale_timestamp must be terminal, got {other:?}"),
        }
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }

    /// LIVE P2 smoke (loopback): the full account flow against a REAL
    /// Next.js tracker - run the dev server with
    /// `ACCOUNT_SIGNUP_OPEN=1 MSP_RATE_ENROLL_PER_IP=60 npm run dev
    /// -- --port 3210` (memory store; no DATABASE_URL) and then
    /// `DEEPFLUX_P2_LIVE_TRACKER=http://127.0.0.1:3210 cargo test ...
    /// p2_account_flow -- --nocapture`. Skipped without the env var -
    /// this is the runtime pass the unit suites cannot be (real route
    /// wiring, cookies, the claim UX data flow end to end).
    #[test]
    fn p2_account_flow_against_a_live_tracker() {
        let Ok(base) = std::env::var("DEEPFLUX_P2_LIVE_TRACKER") else {
            eprintln!("SKIP p2 live smoke: DEEPFLUX_P2_LIVE_TRACKER not set");
            return;
        };
        let _guard = ENV_GUARD.lock().unwrap_or_else(|p| p.into_inner());
        unsafe { std::env::set_var("DEEPFLUX_TRACKER_URL", &base) };

        let identity_a = SwarmIdentity {
            identity: modelswarm_identity::InstallationIdentity::generate(),
        };
        let identity_b = SwarmIdentity {
            identity: modelswarm_identity::InstallationIdentity::generate(),
        };
        let client = TrackerClient::new();

        // The website half of the ceremony (the dashboard user): signup ->
        // msw_session cookie, then the claim/revoke verbs with that cookie.
        let web = |method: &str,
                   path: &str,
                   body: Option<&str>,
                   cookie: Option<&str>|
         -> (u16, String, String) {
            let mut request = client.agent.request(method, &format!("{base}{path}"));
            request = request.set("content-type", "application/json");
            if let Some(cookie) = cookie {
                request = request.set("cookie", &format!("msw_session={cookie}"));
            }
            let result = match body {
                Some(body) => request.send_string(body),
                None => request.call(),
            };
            match result {
                Ok(resp) => {
                    let status = resp.status();
                    let set_cookie = resp.header("set-cookie").unwrap_or_default().to_owned();
                    let mut text = String::new();
                    use std::io::Read as _;
                    let _ = resp.into_reader().take(8192).read_to_string(&mut text);
                    (status, text, set_cookie)
                }
                Err(ureq::Error::Status(status, resp)) => {
                    let mut text = String::new();
                    let _ = resp.into_reader().take(8192).read_to_string(&mut text);
                    (status, text, String::new())
                }
                Err(e) => panic!("p2 smoke: {method} {path}: {e}"),
            }
        };
        let json_field = |text: &str, field: &str| -> String {
            serde_json::from_str::<serde_json::Value>(text)
                .ok()
                .and_then(|v| v.get(field).and_then(|f| f.as_str()).map(str::to_owned))
                .unwrap_or_default()
        };

        // -- the website account ------------------------------------------
        let tag = now_ms();
        let user_name = format!("p2smoke-{tag}");
        let (status, _, set_cookie) = web(
            "POST",
            "/api/v1/account/signup",
            Some(&format!(
                "{{\"userName\":\"{user_name}\",\"password\":\"correct-horse-battery\",\"displayName\":\"P2 Smoke\"}}"
            )),
            None,
        );
        assert_eq!(status, 201, "signup failed");
        let cookie = set_cookie
            .split(';')
            .next()
            .unwrap_or_default()
            .strip_prefix("msw_session=")
            .expect("signup set-cookie carries msw_session")
            .to_owned();
        assert!(cookie.bytes().all(|b| b.is_ascii_hexdigit()) && cookie.len() == 64);

        // -- machine A enrolls; the account claims; A confirms ------------
        let start_a = client.device_start(&identity_a).expect("A start");
        let (status, body, _) = web(
            "POST",
            "/api/v1/account/devices/approve",
            Some(&format!(
                "{{\"userCode\":\"{}\",\"label\":\"Smoke A\"}}",
                start_a.user_code
            )),
            Some(&cookie),
        );
        assert_eq!(status, 202, "claim A failed: {body}");
        assert_eq!(json_field(&body, "status"), "claim_pending");
        match client
            .device_complete(&identity_a, &start_a.device_code)
            .unwrap()
        {
            CompleteOutcome::ClaimPending { claimed_by } => {
                // The masked claimer: first char + *** (maskName).
                assert_eq!(claimed_by, "p***", "mask");
            }
            other => panic!("A complete must be claim_pending, got {other:?}"),
        }
        assert_eq!(
            client
                .claim_confirm(&identity_a, &start_a.device_code, true)
                .unwrap(),
            200
        );
        let token_a = match client
            .device_complete(&identity_a, &start_a.device_code)
            .unwrap()
        {
            CompleteOutcome::Approved { token, .. } => token,
            other => panic!("A complete must be approved, got {other:?}"),
        };

        // -- machine B: same handshake -------------------------------------
        let start_b = client.device_start(&identity_b).expect("B start");
        let (status, body, _) = web(
            "POST",
            "/api/v1/account/devices/approve",
            Some(&format!(
                "{{\"userCode\":\"{}\",\"label\":\"Smoke B\"}}",
                start_b.user_code
            )),
            Some(&cookie),
        );
        assert_eq!(status, 202, "claim B failed: {body}");
        match client
            .device_complete(&identity_b, &start_b.device_code)
            .unwrap()
        {
            CompleteOutcome::ClaimPending { .. } => {}
            other => panic!("B complete must be claim_pending, got {other:?}"),
        }
        assert_eq!(
            client
                .claim_confirm(&identity_b, &start_b.device_code, true)
                .unwrap(),
            200
        );
        let token_b = match client
            .device_complete(&identity_b, &start_b.device_code)
            .unwrap()
        {
            CompleteOutcome::Approved { token, .. } => token,
            other => panic!("B complete must be approved, got {other:?}"),
        };

        // -- liveness + the signaling mapping + the room (ADR-019: a tracker
        // without rooms answers 400 to the field) --------------------------
        let sig_a = "a1b2c3d4e5f60718";
        let sig_b = "b1a2c3d4e5f60718";
        let room = "ab".repeat(16);
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity_a,
                    &token_a,
                    Some(sig_a),
                    "Smoke A",
                    RoomField::Id(&room)
                )
                .unwrap()
                .status,
            200
        );
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity_b,
                    &token_b,
                    Some(sig_b),
                    "Smoke B",
                    RoomField::Id(&room)
                )
                .unwrap()
                .status,
            200
        );

        // -- the directory: B sees the account, A controllable -------------
        let directory = client
            .account_directory(&identity_b, &token_b)
            .expect("directory");
        let row_a = directory
            .iter()
            .find(|m| m.installation_id == identity_a.installation_id())
            .expect("A in directory");
        assert_eq!(row_a.signaling_device_id.as_deref(), Some(sig_a));
        assert_eq!(row_a.label.as_deref(), Some("Smoke A"));
        assert!(row_a.last_seen_at_ms.is_some(), "heartbeat touched A's row");
        assert!(
            directory
                .iter()
                .any(|m| m.installation_id == identity_b.installation_id())
        );

        // -- ADR-019: rooms. Both machines named one room, so each sees the
        // other. A leaving the room takes it out of B's list, and A — in no
        // room — sees nobody; back in, it is listed again.
        let list_a = client
            .account_directory(&identity_a, &token_a)
            .expect("A's directory");
        assert!(
            list_a
                .iter()
                .any(|m| m.installation_id == identity_b.installation_id()),
            "A sees B: same room"
        );
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity_a,
                    &token_a,
                    Some(sig_a),
                    "Smoke A",
                    RoomField::NoRoom
                )
                .unwrap()
                .status,
            200
        );
        let list_b = client
            .account_directory(&identity_b, &token_b)
            .expect("B's directory");
        assert!(
            !list_b
                .iter()
                .any(|m| m.installation_id == identity_a.installation_id()),
            "A left the room: B does not see it"
        );
        assert!(
            client
                .account_directory(&identity_a, &token_a)
                .expect("A's directory, no room")
                .is_empty(),
            "a machine in no room sees nobody"
        );
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity_a,
                    &token_a,
                    Some(sig_a),
                    "Smoke A",
                    RoomField::Id(&room)
                )
                .unwrap()
                .status,
            200
        );
        let list_b = client
            .account_directory(&identity_b, &token_b)
            .expect("B's directory again");
        assert!(
            list_b
                .iter()
                .any(|m| m.installation_id == identity_a.installation_id()),
            "A is back in the room"
        );

        // -- dashboard revoke A: the directory drops it, A's liveness dies --
        let (status, body, _) = web(
            "POST",
            &format!(
                "/api/v1/account/machines/{}/revoke",
                identity_a.installation_id()
            ),
            Some("{}"),
            Some(&cookie),
        );
        assert_eq!(status, 200, "revoke A failed: {body}");
        assert_eq!(
            client
                .heartbeat_reply(
                    &identity_a,
                    &token_a,
                    Some(sig_a),
                    "Smoke A",
                    RoomField::Id(&room)
                )
                .unwrap()
                .status,
            404
        );
        let directory = client
            .account_directory(&identity_b, &token_b)
            .expect("directory after revoke");
        assert!(
            !directory
                .iter()
                .any(|m| m.installation_id == identity_a.installation_id()),
            "revoked A must leave the directory"
        );

        eprintln!(
            "p2 live smoke OK: claim handshake, directory mapping, and revoke all verified against {base}"
        );
        unsafe { std::env::remove_var("DEEPFLUX_P2_LIVE_TRACKER") };
        unsafe { std::env::remove_var("DEEPFLUX_TRACKER_URL") };
    }
}
