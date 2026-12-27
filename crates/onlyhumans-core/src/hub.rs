//! Address-hub client. The hub (Vercel + Upstash) is a dumb, signed
//! {peer_id -> addresses} directory with TTL; clients verify every record
//! they fetch and trust nothing beyond reachability hints.

use crate::identity::Identity;
use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Registration {
    pub peer_id: String,
    pub public_key_b64: String,
    pub addrs: Vec<String>,
    pub ts_ms: u64,
    pub sig_b64: String,
}

/// Pin deviation #11: the largest mailbox answer that is parsed (64 items
/// of the hub's own bound, with room to spare).
const MAIL_DRAIN_MAX_BYTES: usize = 8 * 1024 * 1024;

/// Who currently hosts a room: a signed, TTL-scoped pointer so joiners can
/// find the host through the hub. First writer wins (the endpoint stores
/// with NX), which is the room-creation election.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RoomHostRecord {
    pub room_id: String,
    pub host_peer_id: String,
    pub host_public_key_b64: String,
    pub ts_ms: u64,
    pub sig_b64: String,
}

#[derive(Debug, Serialize)]
struct PresencePing<'a> {
    token: &'a str,
    leave: bool,
}

#[derive(Debug, Default, Deserialize)]
struct PresenceResp {
    #[serde(default)]
    online: u64,
}

/// One queued envelope in the site mailbox: an opaque, end-to-end sealed
/// Envelope JSON plus the sender's signature. The hub verifies the
/// signature before storing; the recipient verifies it AGAIN and checks
/// that the included key derives the claimed sender id, so the hub
/// remains untrusted storage for mail exactly as for addresses.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MailItem {
    pub to: String,
    pub from: String,
    pub public_key_b64: String,
    pub env_json: String,
    pub ts_ms: u64,
    pub sig_b64: String,
}

/// Canonical bytes a sender signs for one mailbox item.
pub fn mail_canonical(from: &str, to: &str, ts_ms: u64, env_json: &str) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"OH1-mail-v1|");
    v.extend_from_slice(from.as_bytes());
    v.push(b'|');
    v.extend_from_slice(to.as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v.push(b'|');
    v.extend_from_slice(env_json.as_bytes());
    v
}

/// Canonical bytes a peer signs to authorize draining its own inbox.
fn drain_canonical(peer: &str, ts_ms: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"OH1-drain-v1|");
    v.extend_from_slice(peer.as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

/// Pin deviation #12 (D13c, DeepMulti, the browser client): how the hub
/// took a mailbox push — said by kind, not as an error text. A refusal for
/// asking too often is not a failure; it is only after a failure that the
/// node's run loop leaves the hub alone for a while (net.rs, its mailbox
/// handoff).
#[derive(Debug)]
pub enum PushOutcome {
    /// Stored.
    Pushed,
    /// Refused for asking too often (429) — which is not a failure. Ask
    /// again no sooner than the hub said: `retry_after_ms` is its
    /// Retry-After in milliseconds, at most [`RETRY_AFTER_MAX_MS`]; `None`
    /// when it sent none, or sent the header's date form (not read: the
    /// hub sends no Retry-After today, and the next tick is soon enough).
    Throttled { retry_after_ms: Option<u64> },
    /// Anything else that went wrong: the hub's own error, or no answer.
    Failed { error: anyhow::Error },
}

/// Pin deviation #12 (D13c): the longest wait a Retry-After may ask for —
/// the browser client's own bound (its `RETRY_AFTER_MAX_MS`). A proxy's
/// own header (an hour, a maintenance window) must not park a node.
pub const RETRY_AFTER_MAX_MS: u64 = 5 * 60 * 1000;

/// Retry-After's delay-seconds form, in milliseconds and capped; `None`
/// for no header, its date form, or nonsense.
fn retry_after_ms(header: Option<&reqwest::header::HeaderValue>) -> Option<u64> {
    let text = header?.to_str().ok()?.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    // More digits than a u64 of seconds holds is a wait longer than any:
    // the cap.
    let seconds = text.parse().unwrap_or(u64::MAX);
    Some(seconds.saturating_mul(1000).min(RETRY_AFTER_MAX_MS))
}

/// Full recipient-side verification of a drained item: the signature must
/// verify under the included libp2p public key, and that key must derive
/// exactly the claimed sender peer id. Returns the verified sender.
pub fn verify_mail_item(item: &MailItem) -> anyhow::Result<libp2p::PeerId> {
    let pub_bytes = crate::crypto::base64_decode(&item.public_key_b64)?;
    let sig = crate::crypto::base64_decode(&item.sig_b64)?;
    let key = libp2p::identity::PublicKey::try_decode_protobuf(&pub_bytes)
        .map_err(|_| anyhow::anyhow!("mail item: bad public key protobuf"))?;
    let derived = key.to_peer_id();
    if derived.to_string() != item.from {
        anyhow::bail!("mail item: key does not derive the claimed sender");
    }
    let canon = mail_canonical(&item.from, &item.to, item.ts_ms, &item.env_json);
    if !Identity::verify(&pub_bytes, &canon, &sig) {
        anyhow::bail!("mail item: signature verification failed");
    }
    Ok(derived)
}

fn room_canonical(room_id: &str, host: &str, pub_b64: &str, ts_ms: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"OH1-room|");
    v.extend_from_slice(room_id.as_bytes());
    v.push(b'|');
    v.extend_from_slice(host.as_bytes());
    v.push(b'|');
    v.extend_from_slice(pub_b64.as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

/// Canonical bytes that get signed for registration.
fn canonical(peer_id: &str, pub_b64: &str, addrs: &[String], ts_ms: u64) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"OH1-reg|");
    v.extend_from_slice(peer_id.as_bytes());
    v.push(b'|');
    v.extend_from_slice(pub_b64.as_bytes());
    v.push(b'|');
    v.extend_from_slice(addrs.join(",").as_bytes());
    v.push(b'|');
    v.extend_from_slice(ts_ms.to_string().as_bytes());
    v
}

/// Pin deviation #8 (DeepMulti, ADR-019, 2026-11-30): the headers the hub's
/// ROOM routes (`lookup_room`, `register_room`) are sent with — a function
/// of (method, path, body). On DeepMulti the hub sits inside the account
/// server, which answers a room only to a machine it knows to be in that
/// room; the shell proves that with a signed request, made per call so that
/// every request carries its own timestamp and nonce. `None` is the source's
/// behaviour: no extra headers.
pub type RoomRouteHeaders = std::sync::Arc<
    dyn Fn(&str, &str, &[u8]) -> Result<Vec<(String, String)>, String> + Send + Sync,
>;

pub struct HubClient {
    base: String,
    http: reqwest::Client,
    room_headers: Option<RoomRouteHeaders>,
}

/// Pin deviation #6 (ADR-013 D4/P3, DeepMulti): the standalone product
/// mounts these routes at `/api/*` on onlyhumans.deepflux.space; DeepMulti's
/// combined tracker mounts the SAME hub contract under `/api/hub/*` (the
/// merged `app/api/hub/{reg,lookup,room,inbox,presence}` routes). Every path
/// below carries the `/api/hub` prefix to match those routes exactly; the
/// canonical preimages and crypto are unchanged. The base stays configurable
/// via `NodeConfig.hub_base` — the app sets it at runtime from its tracker URL
/// (`swarm::tracker_url`), so this default is only a fallback.
pub const DEFAULT_HUB: &str = "https://modelswarm.deepflux.space";

impl HubClient {
    pub fn new(base: impl Into<String>) -> Self {
        Self {
            base: base.into().trim_end_matches('/').to_string(),
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                // Pin deviation #8: the room requests carry the account's
                // session; a redirect must not forward it elsewhere.
                .redirect(reqwest::redirect::Policy::none())
                .build()
                .expect("reqwest client"),
            room_headers: None,
        }
    }

    /// Pin deviation #8: carry these headers on every room-route request.
    pub fn with_room_headers(mut self, headers: Option<RoomRouteHeaders>) -> Self {
        self.room_headers = headers;
        self
    }

    /// The room-route request with the shell's headers (deviation #8). The
    /// path is the URL path the server verifies, the body the exact bytes
    /// sent — a signer is given both.
    fn room_request(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Vec<u8>,
    ) -> anyhow::Result<reqwest::RequestBuilder> {
        let headers = match &self.room_headers {
            Some(sign) => Some(
                sign(method.as_str(), path, &body)
                    .map_err(|e| anyhow::anyhow!("room route headers: {e}"))?,
            ),
            None => None,
        };
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some(headers) = headers {
            for (name, value) in headers {
                request = request.header(name, value);
            }
        }
        Ok(request.body(body))
    }

    /// Register our addresses. Returns the public IP the hub OBSERVED on
    /// its HTTPS socket (mini-STUN) when it reports one — advisory data
    /// from the response, never stored server-side.
    pub async fn register(
        &self,
        id: &Identity,
        addrs: Vec<String>,
    ) -> anyhow::Result<Option<String>> {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let pub_b64 = crate::crypto::base64_encode(&id.public_key_bytes());
        let canon = canonical(&id.id_string(), &pub_b64, &addrs, ts_ms);
        let sig = id.sign(&canon)?;
        let reg = Registration {
            peer_id: id.id_string(),
            public_key_b64: pub_b64,
            addrs,
            ts_ms,
            sig_b64: crate::crypto::base64_encode(&sig),
        };
        let resp = self
            .http
            .put(format!("{}/api/hub/reg", self.base))
            .json(&reg)
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!(
                "hub register failed: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        #[derive(serde::Deserialize, Default)]
        struct RegResp {
            #[serde(default)]
            observed_ip: Option<String>,
            #[serde(rename = "observedIp", default)]
            observed_ip_camel: Option<String>,
        }
        let r: RegResp = resp.json().await.unwrap_or_default();
        Ok(r.observed_ip
            .or(r.observed_ip_camel)
            .filter(|s| !s.trim().is_empty()))
    }

    /// Anonymous presence beacon for the site's live counter. The token is
    /// random per app start — deliberately NOT the peer id — so the hub can
    /// count running apps but never tie a count to an identity. Returns the
    /// current online count (including us).
    pub async fn presence(&self, token: &str) -> anyhow::Result<u64> {
        let resp = self
            .http
            .post(format!("{}/api/hub/presence", self.base))
            .json(&PresencePing {
                token,
                leave: false,
            })
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            // We beat at most every ~240s (net.rs: HUB_REFRESH); a 429
            // means a beat landed <30s ago, so the site still counts us.
            return Ok(0);
        }
        if !resp.status().is_success() {
            anyhow::bail!(
                "presence failed: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        let r: PresenceResp = resp.json().await.unwrap_or_default();
        Ok(r.online)
    }

    /// Remove our presence token (best-effort graceful exit; the entry
    /// also expires on its own).
    pub async fn presence_leave(&self, token: &str) -> anyhow::Result<()> {
        let resp = self
            .http
            .post(format!("{}/api/hub/presence", self.base))
            .json(&PresencePing { token, leave: true })
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!("presence leave failed: {}", resp.status());
        }
        Ok(())
    }

    /// Queue sealed envelopes for peers we cannot reach directly, as ONE
    /// batched request carrying mixed recipients (the hub throttles per
    /// SENDER to one push every 4 s and caps a push at 16 items — callers
    /// pass at most 16 envelopes and at most one batch per few seconds).
    /// Items are signed by us; peers drain them on their next hub cycle.
    ///
    /// Pin deviation #12 (D13c): the answer is said by kind
    /// ([`PushOutcome`]), not as an error text — a refusal for asking too
    /// often is not a failure, and the caller leaves the hub alone for a
    /// while only after a failure.
    pub async fn mail_push_many(
        &self,
        id: &Identity,
        items: &[(String, crate::rooms::Envelope)],
    ) -> PushOutcome {
        assert!(items.len() <= 16, "the hub caps a mail push at 16 items");
        let out = match self.mail_items(id, items) {
            Ok(out) => out,
            Err(error) => return PushOutcome::Failed { error },
        };
        let resp = match self
            .http
            .post(format!("{}/api/hub/inbox", self.base))
            .json(&serde_json::json!({ "items": out }))
            .send()
            .await
        {
            Ok(resp) => resp,
            Err(error) => {
                return PushOutcome::Failed {
                    error: error.into(),
                };
            }
        };
        if resp.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return PushOutcome::Throttled {
                retry_after_ms: retry_after_ms(resp.headers().get(reqwest::header::RETRY_AFTER)),
            };
        }
        if !resp.status().is_success() {
            let status = resp.status();
            return PushOutcome::Failed {
                error: anyhow::anyhow!(
                    "mail push failed: {} {}",
                    status,
                    resp.text().await.unwrap_or_default()
                ),
            };
        }
        PushOutcome::Pushed
    }

    /// The signed items of one push (everything in it that can fail before
    /// anything is sent).
    fn mail_items(
        &self,
        id: &Identity,
        items: &[(String, crate::rooms::Envelope)],
    ) -> anyhow::Result<Vec<MailItem>> {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let pub_b64 = crate::crypto::base64_encode(&id.public_key_bytes());
        let from = id.id_string();
        items
            .iter()
            .map(|(to, env)| {
                let env_json = serde_json::to_string(env)?;
                let sig = id.sign(&mail_canonical(&from, to, ts_ms, &env_json))?;
                Ok(MailItem {
                    to: to.clone(),
                    from: from.clone(),
                    public_key_b64: pub_b64.clone(),
                    env_json,
                    ts_ms,
                    sig_b64: crate::crypto::base64_encode(&sig),
                })
            })
            .collect()
    }

    /// Drain our mailbox (requires our signature, so only we can read it).
    pub async fn mail_drain(&self, id: &Identity) -> anyhow::Result<Vec<MailItem>> {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let peer = id.id_string();
        let sig = crate::crypto::base64_encode(&id.sign(&drain_canonical(&peer, ts_ms))?);
        let resp = self
            .http
            .get(format!(
                "{}/api/hub/inbox/{peer}?ts_ms={ts_ms}&sig_b64={sig}",
                self.base
            ))
            .send()
            .await?;
        if !resp.status().is_success() {
            anyhow::bail!(
                "mail drain failed: {} {}",
                resp.status(),
                resp.text().await.unwrap_or_default()
            );
        }
        // Pin deviation #11: the answer is bounded before it is parsed (the
        // site is untrusted storage).
        let bytes = resp.bytes().await?;
        if bytes.len() > MAIL_DRAIN_MAX_BYTES {
            anyhow::bail!("mail drain answer too large: {} bytes", bytes.len());
        }
        #[derive(serde::Deserialize, Default)]
        struct DrainResp {
            #[serde(default)]
            items: Vec<MailItem>,
        }
        let r: DrainResp = serde_json::from_slice(&bytes).unwrap_or_default();
        Ok(r.items)
    }

    /// Look up a peer; returns None if unknown/expired. Signatures are
    /// verified locally before returning (the hub is untrusted storage).
    pub async fn lookup(&self, peer_id: &str) -> anyhow::Result<Option<Registration>> {
        let resp = self
            .http
            .get(format!("{}/api/hub/lookup/{peer_id}", self.base))
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            anyhow::bail!("hub lookup failed: {}", resp.status());
        }
        let reg: Registration = resp.json().await?;
        let pub_bytes = crate::crypto::base64_decode(&reg.public_key_b64)?;
        let sig = crate::crypto::base64_decode(&reg.sig_b64)?;
        let canon = canonical(&reg.peer_id, &reg.public_key_b64, &reg.addrs, reg.ts_ms);
        if reg.peer_id != peer_id {
            anyhow::bail!("hub returned a different peer id than requested");
        }
        if !Identity::verify(&pub_bytes, &canon, &sig) {
            anyhow::bail!("hub record failed signature verification");
        }
        // The key must derive the claimed peer id — the hub is untrusted
        // storage, so the binding the server enforces is enforced here too.
        let key = libp2p::identity::PublicKey::try_decode_protobuf(&pub_bytes)
            .map_err(|_| anyhow::anyhow!("peer record: bad public key protobuf"))?;
        if key.to_peer_id().to_string() != reg.peer_id {
            anyhow::bail!("peer record: key does not derive the claimed peer id");
        }
        Ok(Some(reg))
    }

    /// Publish ourselves as the host of `room_id`. Returns false when the
    /// record already exists (someone else hosts — first-writer-wins
    /// election lost, so join them instead).
    pub async fn register_room(&self, id: &Identity, room_id: &str) -> anyhow::Result<bool> {
        let ts_ms = SystemTime::now().duration_since(UNIX_EPOCH)?.as_millis() as u64;
        let pub_b64 = crate::crypto::base64_encode(&id.public_key_bytes());
        let canon = room_canonical(room_id, &id.id_string(), &pub_b64, ts_ms);
        let sig = id.sign(&canon)?;
        let rec = RoomHostRecord {
            room_id: room_id.to_string(),
            host_peer_id: id.id_string(),
            host_public_key_b64: pub_b64,
            ts_ms,
            sig_b64: crate::crypto::base64_encode(&sig),
        };
        let resp = self
            .room_request(
                reqwest::Method::PUT,
                "/api/hub/room",
                serde_json::to_vec(&rec)?,
            )?
            .send()
            .await?;
        match resp.status() {
            s if s.is_success() => Ok(true),
            reqwest::StatusCode::CONFLICT => Ok(false),
            s => anyhow::bail!(
                "room register failed: {} {}",
                s,
                resp.text().await.unwrap_or_default()
            ),
        }
    }

    /// Fetch (and verify) the current host record of a room.
    pub async fn lookup_room(&self, room_id: &str) -> anyhow::Result<Option<RoomHostRecord>> {
        let path = format!("/api/hub/room/{room_id}");
        let resp = self
            .room_request(reqwest::Method::GET, &path, Vec::new())?
            .send()
            .await?;
        if resp.status() == reqwest::StatusCode::NOT_FOUND {
            return Ok(None);
        }
        if !resp.status().is_success() {
            anyhow::bail!("room lookup failed: {}", resp.status());
        }
        let rec: RoomHostRecord = resp.json().await?;
        let pub_bytes = crate::crypto::base64_decode(&rec.host_public_key_b64)?;
        let sig = crate::crypto::base64_decode(&rec.sig_b64)?;
        let canon = room_canonical(
            &rec.room_id,
            &rec.host_peer_id,
            &rec.host_public_key_b64,
            rec.ts_ms,
        );
        if rec.room_id != room_id {
            anyhow::bail!("hub returned a different room id than requested");
        }
        if !Identity::verify(&pub_bytes, &canon, &sig) {
            anyhow::bail!("room record failed signature verification");
        }
        // The key must derive the claimed host peer id (the server checks
        // this too; we don't take the hub's word for it).
        let key = libp2p::identity::PublicKey::try_decode_protobuf(&pub_bytes)
            .map_err(|_| anyhow::anyhow!("room record: bad public key protobuf"))?;
        if key.to_peer_id().to_string() != rec.host_peer_id {
            anyhow::bail!("room record: key does not derive the claimed host");
        }
        Ok(Some(rec))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registration_signing_is_verifiable() {
        // Exercise canonical()+verify without a network.
        let dir = std::env::temp_dir().join(format!("oh-hub-{}", std::process::id()));
        let id = Identity::load_or_create(&dir).unwrap();
        let pub_b64 = crate::crypto::base64_encode(&id.public_key_bytes());
        let addrs = vec!["/ip4/1.2.3.4/udp/4001/quic-v1".to_string()];
        let ts = 1234567890u64;
        let canon = canonical(&id.id_string(), &pub_b64, &addrs, ts);
        let sig = id.sign(&canon).unwrap();
        assert!(Identity::verify(&id.public_key_bytes(), &canon, &sig));
        // Tampered addrs must fail
        let canon2 = canonical(&id.id_string(), &pub_b64, &["/ip4/9.9.9.9".to_string()], ts);
        assert!(!Identity::verify(&id.public_key_bytes(), &canon2, &sig));
        let _ = std::fs::remove_dir_all(&dir);
    }
}

#[cfg(test)]
mod mail_tests {
    use super::*;

    fn tmp_identity(tag: &str) -> (Identity, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("oh-mail-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        (Identity::load_or_create(&dir).unwrap(), dir)
    }

    fn item_from(id: &Identity, to: &str, env_json: &str) -> MailItem {
        let ts = 1234567890u64;
        let from = id.id_string();
        let sig = id.sign(&mail_canonical(&from, to, ts, env_json)).unwrap();
        MailItem {
            to: to.to_string(),
            from,
            public_key_b64: crate::crypto::base64_encode(&id.public_key_bytes()),
            env_json: env_json.to_string(),
            ts_ms: ts,
            sig_b64: crate::crypto::base64_encode(&sig),
        }
    }

    #[test]
    fn mail_item_verifies_and_derives_sender() {
        let (id, dir) = tmp_identity("ok");
        let item = item_from(
            &id,
            "12D3KooWTargetTargetTargetTargetTargetTarge",
            r#"{"Ack":"Ack"}"#,
        );
        let from = verify_mail_item(&item).unwrap();
        assert_eq!(from, id.peer_id());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn tampered_envelope_fails() {
        let (id, dir) = tmp_identity("tamper");
        let mut item = item_from(
            &id,
            "12D3KooWTargetTargetTargetTargetTargetTarge",
            r#"{"Ack":"Ack"}"#,
        );
        item.env_json = r#"{"Join":{}}"#.to_string();
        assert!(verify_mail_item(&item).is_err());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn foreign_key_claiming_an_id_fails() {
        // Signed by A, but claims to be B: the key must derive `from`.
        let (a, da) = tmp_identity("signer");
        let (b, db) = tmp_identity("claimed");
        let mut item = item_from(
            &a,
            "12D3KooWTargetTargetTargetTargetTargetTarge",
            r#"{"Ack":"Ack"}"#,
        );
        item.from = b.id_string();
        assert!(verify_mail_item(&item).is_err());
        let _ = std::fs::remove_dir_all(da);
        let _ = std::fs::remove_dir_all(db);
    }

    #[test]
    fn mail_item_json_field_names_are_snake_case() {
        // The wire contract with api/inbox.ts (Rust->TS field gotcha).
        let (id, dir) = tmp_identity("serde");
        let item = item_from(&id, "peer-x", "{}");
        let j = serde_json::to_string(&item).unwrap();
        for f in [
            "\"to\"",
            "\"from\"",
            "\"public_key_b64\"",
            "\"env_json\"",
            "\"ts_ms\"",
            "\"sig_b64\"",
        ] {
            assert!(j.contains(f), "missing {f} in {j}");
        }
        let _ = std::fs::remove_dir_all(dir);
    }

    /// Pin deviation #12 (D13c): Retry-After is read in its delay-seconds
    /// form and capped; the date form and nonsense are none.
    #[test]
    fn retry_after_is_read_in_seconds_and_capped() {
        use reqwest::header::HeaderValue;
        let ms = |text: &str| retry_after_ms(Some(&HeaderValue::from_str(text).unwrap()));
        assert_eq!(ms("4"), Some(4_000));
        assert_eq!(ms(" 30 "), Some(30_000));
        assert_eq!(ms("300"), Some(300_000), "the bound itself");
        assert_eq!(ms("3600"), Some(300_000), "an hour is cut to the bound");
        assert_eq!(
            ms("99999999999999999999"),
            Some(300_000),
            "no overflow past the bound"
        );
        assert_eq!(
            ms("Wed, 21 Oct 2015 07:28:00 GMT"),
            None,
            "the date form is not read"
        );
        assert_eq!(ms("-1"), None);
        assert_eq!(retry_after_ms(None), None);
    }

    /// Pin deviation #8: the room routes carry the shell's headers, and the
    /// signer sees the exact method, path and bytes that are sent. Without a
    /// signer the request is the source's.
    #[test]
    fn room_routes_carry_the_shell_headers() {
        /// What the signer was asked: method, path, body bytes.
        type Asked = Vec<(String, String, Vec<u8>)>;
        let seen: std::sync::Arc<std::sync::Mutex<Asked>> = Default::default();
        let recorder = seen.clone();
        let headers: RoomRouteHeaders =
            std::sync::Arc::new(move |method: &str, path: &str, body: &[u8]| {
                recorder
                    .lock()
                    .unwrap()
                    .push((method.to_owned(), path.to_owned(), body.to_vec()));
                Ok(vec![("x-shell".to_owned(), format!("{method} {path}"))])
            });
        let hub = HubClient::new("http://127.0.0.1:1").with_room_headers(Some(headers));

        let get = hub
            .room_request(reqwest::Method::GET, "/api/hub/room/ab", Vec::new())
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(get.url().path(), "/api/hub/room/ab");
        assert_eq!(
            get.headers().get("x-shell").unwrap(),
            "GET /api/hub/room/ab"
        );
        assert_eq!(
            get.headers().get("content-type").unwrap(),
            "application/json"
        );

        let body = br#"{"room_id":"ab"}"#.to_vec();
        let put = hub
            .room_request(reqwest::Method::PUT, "/api/hub/room", body.clone())
            .unwrap()
            .build()
            .unwrap();
        assert_eq!(put.headers().get("x-shell").unwrap(), "PUT /api/hub/room");
        assert_eq!(put.body().unwrap().as_bytes().unwrap(), body.as_slice());

        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                ("GET".to_owned(), "/api/hub/room/ab".to_owned(), Vec::new()),
                ("PUT".to_owned(), "/api/hub/room".to_owned(), body),
            ]
        );

        // A signer that refuses makes the request fail before it is sent.
        let refusing: RoomRouteHeaders =
            std::sync::Arc::new(|_: &str, _: &str, _: &[u8]| Err("not signed in".to_owned()));
        assert!(
            HubClient::new("http://127.0.0.1:1")
                .with_room_headers(Some(refusing))
                .room_request(reqwest::Method::GET, "/api/hub/room/ab", Vec::new())
                .is_err()
        );

        // Without a signer: the source's request, no extra header.
        let plain = HubClient::new("http://127.0.0.1:1")
            .room_request(reqwest::Method::GET, "/api/hub/room/ab", Vec::new())
            .unwrap()
            .build()
            .unwrap();
        assert!(plain.headers().get("x-shell").is_none());
    }
}
