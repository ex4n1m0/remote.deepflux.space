//! The network node: a libp2p swarm speaking the room protocol over
//! request-response, plus address-hub registration and dialing.
//!
//! M1 scope: direct connections (QUIC + TCP, noise-encrypted). Circuit
//! relay v2 + DCUtR hole-punching are staged for the connectivity pass
//! (see README) — the swarm composition keeps a slot for them.

// The NetworkBehaviour derive's expansion trips rustc's unreachable-code
// lint (macro artifact of this libp2p version); unreachable by construction.
// Module-scoped: the diagnostic is attributed to the derive attribute, which
// an item-level allow on the struct does not cover.
#![allow(unreachable_code)]

use crate::hub::{HubClient, PushOutcome};
use crate::identity::Identity;
use crate::rooms::{Envelope, RoomEvent, Rooms};
use crate::store::Store;
use futures::prelude::*;
use libp2p::request_response::{self, ProtocolSupport};
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId, Swarm, dcutr, identify, multiaddr::Protocol, ping, relay};
use std::collections::{HashMap, HashSet, VecDeque};
use std::str::FromStr;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const ROOM_PROTOCOL: &str = "/onlyhumans/room/1";

// ---------------------------------------------------------------------------
// Wire codec: 4-byte big-endian length + JSON
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, Default)]
pub struct EnvelopeCodec;

impl request_response::Codec for EnvelopeCodec {
    type Protocol = String;
    type Request = Envelope;
    type Response = Envelope;

    async fn read_request<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
    ) -> std::io::Result<Self::Request>
    where
        T: futures::AsyncRead + Unpin + Send,
    {
        read_json(io).await
    }

    async fn read_response<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
    ) -> std::io::Result<Self::Response>
    where
        T: futures::AsyncRead + Unpin + Send,
    {
        read_json(io).await
    }

    async fn write_request<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
        req: Self::Request,
    ) -> std::io::Result<()>
    where
        T: futures::AsyncWrite + Unpin + Send,
    {
        write_json(io, &req).await
    }

    async fn write_response<T>(
        &mut self,
        _protocol: &Self::Protocol,
        io: &mut T,
        res: Self::Response,
    ) -> std::io::Result<()>
    where
        T: futures::AsyncWrite + Unpin + Send,
    {
        write_json(io, &res).await
    }
}

async fn read_json<T: futures::AsyncRead + Unpin + Send>(io: &mut T) -> std::io::Result<Envelope> {
    let mut len = [0u8; 4];
    io.read_exact(&mut len).await?;
    let n = u32::from_be_bytes(len) as usize;
    if n > 4 * 1024 * 1024 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "frame too large",
        ));
    }
    let mut buf = vec![0u8; n];
    io.read_exact(&mut buf).await?;
    let env: Envelope = serde_json::from_slice(&buf)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    tracing::info!(
        "codec read ok: {} bytes: {}",
        buf.len(),
        String::from_utf8_lossy(&buf[..buf.len().min(90)])
    );
    Ok(env)
}

async fn write_json<T: futures::AsyncWrite + Unpin + Send>(
    io: &mut T,
    env: &Envelope,
) -> std::io::Result<()> {
    let bytes = serde_json::to_vec(env)
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::InvalidData, e))?;
    tracing::info!(
        "codec write: {} bytes: {}",
        bytes.len(),
        String::from_utf8_lossy(&bytes[..bytes.len().min(90)])
    );
    io.write_all(&(bytes.len() as u32).to_be_bytes()).await?;
    io.write_all(&bytes).await?;
    io.close().await?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Behaviour
// ---------------------------------------------------------------------------

#[derive(NetworkBehaviour)]
pub struct Behaviour {
    identify: identify::Behaviour,
    ping: ping::Behaviour,
    relay_client: relay::client::Behaviour,
    /// Relay service for other peers (any reachable node offers it).
    relay: relay::Behaviour,
    /// Hole-punching: upgrades relayed connections to direct when possible.
    dcutr: dcutr::Behaviour,
    rooms: request_response::Behaviour<EnvelopeCodec>,
}

// ---------------------------------------------------------------------------
// Node
// ---------------------------------------------------------------------------

#[derive(Debug)]
pub enum Command {
    /// Direct dial by multiaddr (tests).
    Dial { addr: Multiaddr },
    /// Send a chat message to a room (main room hex or a DM hex).
    SendMessage { room: String, text: String },
    /// Open (or re-open) a private two-person room with `peer`.
    OpenDm { peer: String },
    /// Host-side key rotation.
    Rotate,
    /// Wipe the room's message history on every participant.
    ClearHistory,
    /// Forget this window's room state (key, epoch, host row) and
    /// rediscover the room from the hub — manual recovery for a
    /// split-brained or stuck room.
    ResetRoom,
    /// Explicitly reserve a relay circuit; `addr` is the relay's full
    /// address ending in /p2p/<relay_id> (tests, port-forwarded hosts).
    ReserveWith { addr: Multiaddr },
    /// Ask the node to re-emit a state snapshot (UI startup).
    RequestState,
    /// Pin deviation #12 (DeepMulti, the browser client): `peer` (base58)
    /// is no longer one of the room's — the shell's list of the room no
    /// longer has it. Its seat is dropped here ([`crate::rooms::Rooms::evict`]),
    /// its saved contact with it, and so is anything still queued for it.
    Evict { peer: String },
    /// Pin deviation #12: put the envelopes the node HELD for senders its
    /// DM gate did not admit — direct messages, and lines of the room —
    /// through the gate again; the shell asks whenever its list of the room
    /// changed ([`crate::rooms::Rooms::replay_held`]).
    Recheck,
    /// Pin deviation #12: every member the DM gate does not admit is put
    /// out, each as [`Command::Evict`] does
    /// ([`crate::rooms::Rooms::unadmitted_members`]). The shell sends it
    /// once per node start, off the first read of the account's list after
    /// the node has been up a minute: the members are rebuilt from the saved
    /// contacts, and a peer unlisted while this computer was off is still
    /// among them. Never off a read from the node's own start — a machine
    /// whose app is starting says no chat identity for a few seconds, and
    /// the gate would not admit it.
    Reconcile,
    /// Stop the node task (releases ports + DB so a restart can rebind).
    Shutdown,
}

#[derive(Debug, Clone, serde::Serialize)]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum NodeEvent {
    Listening {
        addr: String,
    },
    /// Progress of the automatic join flow, for the UI status line.
    JoinStatus {
        status: String,
    },
    RoomReady {
        room: String,
        peer: String,
        we_are_host: bool,
        epoch: u64,
    },
    Message {
        room: String,
        sender: String,
        body: String,
        epoch: u64,
        via_site: bool,
    },
    MembersChanged {
        room: String,
        members: Vec<crate::rooms::MemberInfo>,
    },
    MessagesCleared {
        room: String,
    },
    Rotated {
        room: String,
        new_epoch: u64,
    },
    ConnectionStateChanged {
        peer: String,
        connected: bool,
    },
    /// Site link: our anonymous presence beacon landed (the site's public
    /// counter now includes us) or failed. `online` is the count the hub
    /// reported (0 when unknown/rate-limited — still linked).
    Presence {
        linked: bool,
        online: u64,
    },
    Log {
        message: String,
    },
}

#[derive(Clone)]
pub struct NodeHandle {
    pub cmd_tx: mpsc::Sender<Command>,
    pub peer_id: PeerId,
}

/// Pin deviation #12 (DeepMulti, the browser client): is a listed browser
/// AROUND? A browser re-reads its session every half minute and the server
/// keeps advancing its `seen_at`, so an open tab stays around and a closed
/// one stops within about a minute; the shell measures that on the
/// computer's own clock, never against the server's.
pub type BrowserAround = std::sync::Arc<dyn Fn() -> bool + Send + Sync>;

/// Pin deviation #12: does the chat identity `peer` (base58) answer ONLY
/// through the site mailbox — a listed browser? It publishes no address a
/// computer could dial, so dialling it and looking it up are pure hub
/// traffic ([`dial_peer`]) — under the hub's per-address request limit.
pub type MailOnlyPeer = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Pin deviation #12 (D5b): does the shell know whether the chat identity
/// `peer` (base58) is ONLINE? The shell reads it off the account's
/// directory; this node asks every time, and forgets nothing — a peer that
/// comes back is dialled at the first tick after the shell says so.
pub type PeerOnline = std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>;

pub struct NodeConfig {
    pub data_dir: std::path::PathBuf,
    pub hub_base: Option<String>,
    pub listen_quic: Option<u16>,
    pub listen_tcp: Option<u16>,
    /// Offline mode: skip all hub traffic (tests).
    pub offline: bool,
    /// Offer relay service and reserve with reachable peers (default true).
    pub relay_enabled: bool,
    /// Force this node to accept relay reservations even without detected
    /// external addresses (port-forwarded hosts, tests).
    pub force_relay_hop: bool,
    /// Tests/offline: host the room immediately instead of consulting the
    /// hub (the founding member's shortcut).
    pub assume_host: bool,
    /// Tests/offline: this peer is known to host the room; join it once
    /// connected (skips hub room-record discovery).
    pub room_host: Option<String>,
    /// Display name shared with the room on join.
    pub username: Option<String>,
    /// Optional room passcode: when set (non-blank), the node derives a
    /// parallel room universe from (GK, word) instead of joining the
    /// main room. Same word + same binary -> same room.
    pub passcode: Option<String>,
    /// Pin deviation #7 (DeepMulti, ADR-019): the base key the room word is
    /// stretched with, in place of the public global key. `None` keeps the
    /// OnlyHumans rule (same word + same binary -> same room); `Some(key)`
    /// is a room universe of that key's own — DeepMulti passes an account's
    /// key, so a word opens a room only inside its account.
    pub gk: Option<crate::crypto::Key>,
    /// Pin deviation #8 (DeepMulti, ADR-019): the headers every room-route
    /// request to the hub carries ([`crate::hub::RoomRouteHeaders`]). `None`
    /// is the source's behaviour.
    pub room_route_headers: Option<crate::hub::RoomRouteHeaders>,
    /// Pin deviation #9 (DeepMulti, ADR-019): with a join gate, only a Join
    /// vouched by a device the shell allows gets past the first line
    /// ([`crate::rooms::JoinGate`]); a signer vouches this node's own Joins
    /// ([`crate::rooms::VoucherSigner`]). Both `None` is the source's rule.
    pub join_gate: Option<crate::rooms::JoinGate>,
    pub voucher_signer: Option<crate::rooms::VoucherSigner>,
    /// Pin deviation #11 (DeepMulti, ADR-019 step 3): with a DM gate, only
    /// a chat identity the shell allows may talk to this node in a direct
    /// message — invite or frame ([`crate::rooms::DmGate`]). Pin deviation
    /// #12: nor into its room — a line or a clear of the room is taken from
    /// an admitted sender only — and nothing of the room is mailed to a
    /// seated member it does not admit ([`mailed_members`]: fail closed on
    /// the way out, as on the way in). `None` is the source's behaviour.
    pub dm_gate: Option<crate::rooms::DmGate>,
    /// Pin deviation #12: with a hook, whether a listed browser is AROUND
    /// right now ([`BrowserAround`]). While one is, the site mailbox is
    /// drained every [`MAIL_FAST`] instead of [`MAIL_SLOW`]. `None` is the
    /// source's cadence.
    pub browser_around: Option<BrowserAround>,
    /// Pin deviation #12: with a hook, which chat identities answer only
    /// through the site mailbox ([`MailOnlyPeer`]). `None`: nobody — the
    /// source's behaviour.
    pub mail_only_peer: Option<MailOnlyPeer>,
    /// Pin deviation #12 (D5b): with a hook, which chat identities the
    /// shell knows to be off ([`PeerOnline`]). A peer it says is off is
    /// not dialled — nor looked up — while nothing is queued for the peer:
    /// a computer that is off costs nothing. `None`, or `true`: the node
    /// does not know, and warms the mesh as before.
    pub peer_online: Option<PeerOnline>,
    /// Pin deviation #12: with a hook, who is told that an envelope — a
    /// direct message's, or a line of the room's — was held for a sender the
    /// DM gate did not admit ([`crate::rooms::DmHeld`]). `None`: nobody.
    pub on_dm_held: Option<crate::rooms::DmHeld>,
    /// Mailbox-only member (what the web portal is): register with NO
    /// direct addresses and deliver exclusively through the site
    /// mailbox. Hosts still hold the room record; joiners reach them by
    /// mailing the Join. Also lets the live interop test stand in for a
    /// browser tab.
    pub mailbox_only: bool,
    /// Public address (IP or DNS name) to publish FIRST for port-forwarded
    /// hosts — the one address peers behind other NATs can dial.
    pub public_addr: Option<String>,
    /// Anonymous site-presence token (random per process start). Owned by
    /// the SHELL so it can drop the token on exit even if this task is
    /// busy mid-dial; the shell also passes it here for the heartbeats.
    pub presence_token: String,
}

impl Default for NodeConfig {
    fn default() -> Self {
        Self {
            data_dir: std::env::temp_dir().join("onlyhumans"),
            hub_base: None,
            listen_quic: Some(0),
            listen_tcp: Some(0),
            offline: false,
            relay_enabled: true,
            force_relay_hop: false,
            assume_host: false,
            room_host: None,
            username: None,
            passcode: None,
            gk: None,
            room_route_headers: None,
            join_gate: None,
            voucher_signer: None,
            dm_gate: None,
            browser_around: None,
            mail_only_peer: None,
            peer_online: None,
            on_dm_held: None,
            mailbox_only: false,
            public_addr: None,
            presence_token: {
                use rand::RngCore;
                let mut b = [0u8; 16];
                rand::thread_rng().fill_bytes(&mut b);
                hex::encode(b)
            },
        }
    }
}

pub async fn spawn(
    cfg: NodeConfig,
    event_tx: mpsc::UnboundedSender<NodeEvent>,
) -> anyhow::Result<NodeHandle> {
    let identity = Identity::load_or_create(&cfg.data_dir)?;
    let store = Store::open(&cfg.data_dir)?;
    let peer_id = identity.peer_id();
    let hub = HubClient::new(cfg.hub_base.as_deref().unwrap_or(crate::hub::DEFAULT_HUB))
        .with_room_headers(cfg.room_route_headers.clone());

    let mut swarm = libp2p::SwarmBuilder::with_existing_identity(identity.keypair().clone())
        .with_tokio()
        .with_tcp(
            libp2p::tcp::Config::default().nodelay(true),
            libp2p::noise::Config::new,
            libp2p::yamux::Config::default,
        )?
        .with_quic()
        .with_relay_client(libp2p::noise::Config::new, libp2p::yamux::Config::default)?
        .with_behaviour(|key, relay_client| {
            let identify = identify::Behaviour::new(identify::Config::new(
                "onlyhumans/1".to_string(),
                key.public(),
            ));
            let ping = ping::Behaviour::new(ping::Config::new());
            let relay = relay::Behaviour::new(key.public().to_peer_id(), relay::Config::default());
            let dcutr = dcutr::Behaviour::new(key.public().to_peer_id());
            let rooms = request_response::Behaviour::with_codec(
                EnvelopeCodec,
                [(ROOM_PROTOCOL.to_string(), ProtocolSupport::Full)],
                request_response::Config::default()
                    .with_request_timeout(Duration::from_secs(30))
                    .with_max_concurrent_streams(64),
            );
            Behaviour {
                identify,
                ping,
                relay_client,
                relay,
                dcutr,
                rooms,
            }
        })?
        .with_swarm_config(|c| c.with_idle_connection_timeout(Duration::from_secs(600)))
        .build();

    if let Some(port) = cfg.listen_quic {
        swarm.listen_on(
            Multiaddr::empty()
                .with(Protocol::from(
                    "0.0.0.0".parse::<std::net::Ipv4Addr>().unwrap(),
                ))
                .with(Protocol::Udp(port))
                .with(Protocol::QuicV1),
        )?;
    }
    if cfg.force_relay_hop {
        swarm
            .behaviour_mut()
            .relay
            .set_status(Some(relay::Status::Enable));
    }
    if let Some(port) = cfg.listen_tcp {
        swarm.listen_on(
            Multiaddr::empty()
                .with(Protocol::from(
                    "0.0.0.0".parse::<std::net::Ipv4Addr>().unwrap(),
                ))
                .with(Protocol::Tcp(port)),
        )?;
    }

    let (cmd_tx, mut cmd_rx) = mpsc::channel::<Command>(64);

    // 1.1.0: every room is a word room. A blank word means Earth — the
    // public room the site names — so there is no GK-only room anymore
    // and a leaked/extracted GK alone never admits anyone to anything.
    let room_word = cfg
        .passcode
        .as_deref()
        .map(crate::rooms::normalize_passcode)
        .filter(|w| !w.is_empty())
        .unwrap_or_else(|| "earth".to_string());

    let mut rooms = Rooms::new(
        crate::rooms::effective_gk(
            &cfg.gk.unwrap_or_else(crate::global_key),
            Some(room_word.as_str()),
        ),
        identity.id_string(),
        cfg.username.clone().unwrap_or_default(),
    );
    // Pin deviation #9: the account's word for a join, both ways.
    rooms.set_join_hooks(cfg.join_gate.clone(), cfg.voucher_signer.clone());
    // Pin deviation #11: who may talk to us in a direct message.
    rooms.set_dm_gate(cfg.dm_gate.clone());
    // Pin deviation #12: who is told that a direct-message envelope was
    // held for a sender not admitted (yet).
    rooms.set_dm_held_hook(cfg.on_dm_held.clone());
    let room_hex = rooms.room_hex().to_string();

    // Restore the room so chats and the key survive restarts.
    if let Ok(convs) = store.conversations()
        && let Some(c) = convs.iter().find(|c| c.room_id_hex == room_hex)
        && let Ok(host) = libp2p::PeerId::from_str(&c.peer_id)
    {
        let role = if c.is_host {
            crate::rooms::Role::Host
        } else {
            crate::rooms::Role::Guest
        };
        if let Ok(Some((key, epoch))) = store.room_state(&c.room_id_hex) {
            rooms.restore(host, role, key, epoch);
            // Rehydrate the member mesh from contacts so fan-out
            // works immediately; the host's list re-converges as
            // members re-join.
            if let Ok(cs) = store.contacts() {
                rooms.restore_members(cs.into_iter().map(|c| (c.peer_id, c.name)).collect());
            }
        }
    }

    // Direct addresses of peers we can potentially reserve with.
    let mut relay_candidates: HashMap<PeerId, Multiaddr> = HashMap::new();
    // Full circuit addresses from accepted reservations.
    let mut circuit_addrs: Vec<Multiaddr> = Vec::new();
    let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
    let mut connected: HashMap<PeerId, bool> = HashMap::new();
    // Consecutive ticks a peer's outbox went undelivered while offline;
    // after two, the queue moves to the site mailbox.
    let mut mail_wait: HashMap<PeerId, u32> = HashMap::new();
    // Shadow of envelopes handed to send_request (see track_inflight).
    let mut inflight: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
    // Pin deviation #12: what the node remembers of its hub traffic, so that
    // an outage is not paid for many times over.
    let mut traffic = HubTraffic::default();

    // Automatic join orchestration.
    let mut join_target: Option<PeerId> = None;
    // Host we last queued a Join envelope for, and when. The fresh-guest
    // path must also MAIL Joins (a mailbox-only host such as the web
    // portal publishes no addresses and can never be dialed) — the latch
    // keeps the 5 s tick from queueing one on every pass.
    let mut join_mail: Option<(PeerId, std::time::Instant)> = None;
    // When the room-sealed latch flipped (re-arms discovery after 5 min:
    // sealed rooms die with their hosts and get re-founded).
    let mut sealed_since: Option<std::time::Instant> = None;
    // Ready-guest record check: (last check, consecutive empty lookups).
    let mut guest_check: Option<(std::time::Instant, u32)> = None;
    let mut host_record_ok = false;
    let mut grace_left: Option<u32> = if cfg.assume_host { Some(0) } else { Some(12) };
    let mut announced = false;
    // Public IP the hub observed for us (mini-STUN); captured on one
    // registration cycle, published as a same-port guess on the next.
    let mut observed_ip: Option<std::net::Ipv4Addr> = None;

    // The interval's first tick races listener binding, so retry fast until
    // the first successful registration, then refresh on the slow cadence.
    let mut hub_fast = tokio::time::interval(Duration::from_secs(2));
    hub_fast.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut hub_interval = tokio::time::interval(HUB_REFRESH);
    hub_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let mut hub_registered = false;
    // Pin deviation #12 (D13): a registration that keeps failing asks at
    // every second tick only REGISTER_FAST_TRIES times, then at most every
    // REGISTER_RETRY. While the hub is down a starting computer would
    // otherwise be a server invocation every two seconds, for as long as
    // the outage lasts — and every one of those is on the hub's bill.
    let mut hub_failures: u32 = 0;
    let mut hub_tried: Option<Instant> = None;
    let mut room_tick = tokio::time::interval(Duration::from_secs(5));
    // Pin deviation #12 (D1): the mailbox drain rides the room tick, first
    // in it (see that arm). The last drain is remembered by the tick it ran
    // in — `drain_due` says when the next is due — and a drain that FAILED
    // holds the slow cadence until one succeeds, so a hub that is down is
    // asked once a minute, not twelve times.
    let mut last_drain: Option<Instant> = None;
    let mut drain_failed = false;
    // Presence beacon token from the config (shell-owned so exit cleanup
    // can't race this task): random per app start, never derived from the
    // identity — the site's counter learns "an app", nothing more.
    let presence_token = cfg.presence_token.clone();

    // rusqlite's Connection is !Sync; a std Mutex makes the task Send.
    let store = std::sync::Mutex::new(store);
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(cmd) = cmd_rx.recv() => {
                    if matches!(cmd, Command::Shutdown) {
                        // Drop our presence token so the site's counter
                        // forgets us immediately instead of at TTL expiry.
                        if !cfg.offline {
                            let _ = hub.presence_leave(&presence_token).await;
                        }
                        break;
                    }
                    if matches!(cmd, Command::ResetRoom) {
                        // Needs the run-loop latches, so it lives here
                        // instead of handle_command: drop the room and
                        // every discovery latch so the next tick starts
                        // the join/found flow over from scratch.
                        rooms.reset();
                        rooms.sealed = false;
                        let _ = store.lock().unwrap().clear_conversation(&room_hex);
                        announced = false;
                        host_record_ok = false;
                        grace_left = None;
                        join_target = None;
                        join_mail = None;
                        sealed_since = None;
                        guest_check = None;
                        let _ = event_tx.send(NodeEvent::JoinStatus { status: "connecting".into() });
                        let _ = event_tx.send(NodeEvent::Log {
                            message: "room state reset — rediscovering the room".into(),
                        });
                        continue;
                    }
                    handle_command(
                        &mut swarm,
                        &mut rooms,
                        &store,
                        &mut relay_candidates,
                        &mut circuit_addrs,
                        &cmd,
                        &identity,
                        &hub,
                        &mut outbox,
                        &mut inflight,
                        &mut mail_wait,
                        &mut traffic,
                        &cfg,
                        &event_tx,
                    ).await;
                }
                _ = hub_fast.tick(), if !cfg.offline && !hub_registered => {
                    // Pin deviation #12 (D13): the tick still comes every two
                    // seconds; only the asking waits (see hub_failures).
                    if !register_due(hub_failures, hub_tried) {
                        continue;
                    }
                    hub_tried = Some(Instant::now());
                    match register_with_hub(&mut swarm, &identity, &hub, &circuit_addrs, cfg.public_addr.as_deref(), cfg.mailbox_only, &mut observed_ip).await {
                        Ok(()) => {
                            hub_registered = true;
                            hub_failures = 0;
                            // The slow interval's immediate first tick would
                            // re-register within the hub's 30s per-peer
                            // rate limit; reset pushes the next refresh a
                            // full period out.
                            hub_interval.reset();
                            beat_presence(&hub, &presence_token, &event_tx).await;
                            // Fresh start: pick up anything that queued
                            // for us while we were away.
                            drain_failed = !drain_mailbox(&mut swarm, &mut rooms, &store, &mut outbox, &mut inflight, &identity, &hub, &event_tx).await;
                            last_drain = Some(Instant::now());
                        }
                        Err(e) => {
                            hub_failures = hub_failures.saturating_add(1);
                            let _ = event_tx.send(NodeEvent::Log { message: format!("hub register: {e}") });
                        }
                    }
                }
                _ = hub_interval.tick(), if !cfg.offline && hub_registered => {
                    tracing::debug!("tick: hub interval (register + presence + record refresh)");
                    let registered = register_with_hub(&mut swarm, &identity, &hub, &circuit_addrs, cfg.public_addr.as_deref(), cfg.mailbox_only, &mut observed_ip).await;
                    let mut record_failed = false;
                    if let Err(e) = &registered {
                        let _ = event_tx.send(NodeEvent::Log { message: format!("hub register: {e}") });
                    } else {
                        beat_presence(&hub, &presence_token, &event_tx).await;
                        // Hosts refresh their room record alongside addresses
                        // so the election pointer never silently expires while
                        // they are alive.
                        if rooms.is_host() {
                            // The record is NX-owned: a restored host cannot
                            // steal a LIVE record from its current holder. If
                            // one is held by someone else, yield our (stale)
                            // room state and rejoin through normal discovery —
                            // otherwise two computers each host their own copy
                            // of the room forever.
                            let foreign_live = match hub.lookup_room(&room_hex).await {
                                Ok(Some(rec)) => rec.host_peer_id != identity.peer_id().to_string(),
                                _ => false,
                            };
                            if foreign_live {
                                rooms.reset();
                                let _ = store.lock().unwrap().clear_conversation(&room_hex);
                                announced = false;
                                host_record_ok = false;
                                grace_left = None;
                                join_target = None;
                                join_mail = None;
                                let _ = event_tx.send(NodeEvent::Log {
                                    message: "another live host holds the room record — yielding, rejoining".into(),
                                });
                            } else if may_retry(traffic.room_write_failed, ROOM_WRITE_RETRY) {
                                // Pin deviation #12 (D13): a write that failed
                                // is not tried again for a minute.
                                match hub.register_room(&identity, &room_hex).await {
                                    Ok(_) => traffic.room_write_failed = None,
                                    Err(e) => {
                                        traffic.room_write_failed = Some(Instant::now());
                                        record_failed = true;
                                        let _ = event_tx.send(NodeEvent::Log { message: format!("room record: {e}") });
                                    }
                                }
                            }
                        }
                    }
                    // Pin deviation #12 (D13, D15): when the next cycle
                    // comes. One that failed comes back after the failed
                    // call's own wait, and is then the registration alone —
                    // presence and the record follow a registration that
                    // succeeds — so a hub that is down is asked as rarely
                    // as by the starting path (hub_fast).
                    let period = next_cycle_period(registered.is_err(), record_failed);
                    if hub_interval.period() != period {
                        hub_interval = tokio::time::interval(period);
                        hub_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                        // A new interval's first tick is at once: it stands
                        // for the one this cycle was.
                        hub_interval.tick().await;
                    }
                }
                tick_at = room_tick.tick() => {
                    tracing::debug!("tick: room orchestration");
                    traffic.dialed.clear();
                    // Pin deviation #12 (D1): the mailbox drain rides this
                    // tick and goes FIRST in it — a mailbox-only peer (the
                    // web portal, a browser) answers only through the site,
                    // and what a drained envelope makes is handed to the
                    // site below in this same tick. While a listed browser
                    // is AROUND the drain is due every MAIL_FAST, otherwise
                    // every MAIL_SLOW — the source's cadence, which is
                    // also what keeps the hub's bill down: a drain is a
                    // signed GET of an usually empty inbox, and the store
                    // behind the hub bills per command (at 30 s an
                    // always-on app burned half the hub's free monthly
                    // quota on empty drains alone). A drain that FAILED
                    // holds that slow cadence until one succeeds. The last
                    // drain is remembered by the tick it ran in (`tick_at`),
                    // not by the moment it finished: spaced from its finish,
                    // the next tick — one MAIL_FAST after the last — would
                    // always fall a few milliseconds short, and every other
                    // tick would be skipped.
                    if !cfg.offline && hub_registered {
                        let around = cfg.browser_around.as_ref().is_some_and(|is| is());
                        if drain_due(around && !drain_failed, last_drain) {
                            drain_failed = !drain_mailbox(&mut swarm, &mut rooms, &store, &mut outbox, &mut inflight, &identity, &hub, &event_tx).await;
                            last_drain = Some(tick_at.into());
                        }
                    }
                    room_orchestration(
                        &mut swarm,
                        &mut rooms,
                        &hub,
                        &identity,
                        &cfg,
                        &room_hex,
                        &mut join_target,
                        &mut join_mail,
                        &mut sealed_since,
                        &mut guest_check,
                        &mut host_record_ok,
                        &mut grace_left,
                        &mut announced,
                        &mut outbox,
                        &mut inflight,
                        &store,
                        &mut traffic,
                        &event_tx,
                    ).await;
                    // Hand what is still queued for unreachable peers to the
                    // site mailbox (hand_off_mail).
                    if !cfg.offline {
                        hand_off_mail(
                            &mut swarm,
                            &hub,
                            &identity,
                            &cfg,
                            &event_tx,
                            &mut outbox,
                            &mut mail_wait,
                            &mut traffic,
                        ).await;
                    }
                }
                ev = swarm.select_next_some() => {
                    handle_swarm_event(
                        &mut swarm,
                        &mut rooms,
                        ev,
                        &store,
                        &mut outbox,
                        &mut inflight,
                        &mut connected,
                        &mut relay_candidates,
                        &mut circuit_addrs,
                        &mut traffic.dials,
                        cfg.relay_enabled,
                        &event_tx,
                    );
                }
            }
        }
    });

    Ok(NodeHandle { cmd_tx, peer_id })
}

fn enqueue(outbox: &mut HashMap<PeerId, VecDeque<Envelope>>, peer: PeerId, env: Envelope) {
    let q = outbox.entry(peer).or_default();
    // Bound queues for peers that are gone: stale member entries would
    // otherwise accumulate undelivered frames forever.
    if q.len() > 64 {
        q.pop_front();
    }
    q.push_back(env);
}

/// Envelopes handed to send_request but not yet proven delivered. A
/// send_request onto a connection that dies mid-flight FAILS silently
/// after popping from the outbox — the shadow lets us put failed sends
/// back (recipients' replay guards make the resulting duplicates
/// harmless). Bounded like the outbox itself.
fn track_inflight(inflight: &mut HashMap<PeerId, VecDeque<Envelope>>, peer: PeerId, env: Envelope) {
    let q = inflight.entry(peer).or_default();
    if q.len() > 64 {
        q.pop_front();
    }
    q.push_back(env);
}

fn flush_outbox(
    swarm: &mut Swarm<Behaviour>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    peer: PeerId,
) {
    if !swarm.is_connected(&peer) {
        return;
    }
    if let Some(q) = outbox.get_mut(&peer) {
        while let Some(env) = q.pop_front() {
            track_inflight(inflight, peer, env.clone());
            swarm.behaviour_mut().rooms.send_request(&peer, env);
        }
    }
}

/// Flush pending envelopes to `peer` — or, when we are not connected,
/// start a hub-based redial immediately instead of letting them sit in
/// the outbox until the 90 s tick. Reconnection flushes via
/// ConnectionEstablished.
#[allow(clippy::too_many_arguments)]
async fn flush_or_redial(
    swarm: &mut Swarm<Behaviour>,
    hub: &HubClient,
    identity: &Identity,
    cfg: &NodeConfig,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    traffic: &mut HubTraffic,
    peer: PeerId,
) {
    if swarm.is_connected(&peer) {
        flush_outbox(swarm, outbox, inflight, peer);
    } else {
        dial_peer(swarm, hub, identity, peer, cfg, event_tx, traffic).await;
    }
}

// ---------------------------------------------------------------------------
// Hub traffic
// ---------------------------------------------------------------------------
//
// Pin deviation #12 (DeepMulti, the browser client). The hub bills per
// request, and its store answers with an error once the month's allowance
// is used — for every client at once. So the node asks less: rarely for
// what is idle, and never again soon for what just failed. Each rule is a
// decision over a remembered instant, so it can be read and tested on its
// own.

/// Pin deviation #12 (D1): how often the site mailbox is drained while a
/// listed browser is AROUND ([`NodeConfig::browser_around`]) — a browser
/// answers only through the site, so how fast a computer sees it is how
/// often it drains.
pub const MAIL_FAST: Duration = Duration::from_secs(5);
/// Pin deviation #12 (D1): … and otherwise: the source's cadence. Also
/// what a drain that FAILED gets until one succeeds.
pub const MAIL_SLOW: Duration = Duration::from_secs(60);

/// Pin deviation #12 (D5): how often a member that is not connected — and
/// has NOTHING queued for it — is looked up on the hub, to warm the mesh.
/// A browser is never connected, so at the source's pace (every tick) it
/// cost 720 lookups an hour per computer; this is one a minute.
pub const DIAL_IDLE: Duration = Duration::from_secs(60);

/// Pin deviation #12 (D15): the registration cycle — registration, the
/// presence beat, and the host's room-record refresh. The hub keeps a
/// peer's record and a room's for five minutes, so four keeps them live
/// with a minute to spare; a cycle that fails comes back long before that
/// minute is up ([`next_cycle_period`]). (The source's was half of this;
/// every request to the hub is counted now.)
pub const HUB_REFRESH: Duration = Duration::from_secs(240);

/// Pin deviation #12 (D15b): how often a seated guest reads the room
/// record to see that it still names its host. (Doubled with D15: it was
/// the source's minute.)
pub const GUEST_CHECK: Duration = Duration::from_secs(120);

/// Pin deviation #12 (D13, D15): when the next registration cycle comes.
/// Four minutes after one that went well. After one that did not, no
/// sooner than the failed call's own wait (D13) — which is also what keeps
/// D15 safe: the hub holds a registration, and a room's record, for five
/// minutes, and a cycle that failed and then waited a whole HUB_REFRESH
/// would let both lapse under a running computer.
fn next_cycle_period(registration_failed: bool, record_failed: bool) -> Duration {
    if registration_failed {
        REGISTER_RETRY
    } else if record_failed {
        ROOM_WRITE_RETRY
    } else {
        HUB_REFRESH
    }
}

/// Pin deviation #12 (D13): how long a lookup of a peer's registration
/// that FAILED is left alone, by every caller alike.
pub const LOOKUP_RETRY: Duration = Duration::from_secs(30);
/// Pin deviation #12 (D13): … a read of the room record that failed.
pub const ROOM_READ_RETRY: Duration = Duration::from_secs(30);
/// Pin deviation #12 (D13): … and a write of it that failed (the host's
/// founding write is otherwise retried by the very next tick).
pub const ROOM_WRITE_RETRY: Duration = Duration::from_secs(60);

/// Pin deviation #12 (D13): the attempts a registration may make two
/// seconds apart before it has to wait.
pub const REGISTER_FAST_TRIES: u32 = 5;
/// Pin deviation #12 (D13): how long a registration that keeps failing
/// waits before it asks again. A starting computer behind a dead hub would
/// otherwise be a request every two seconds for the whole outage.
pub const REGISTER_RETRY: Duration = Duration::from_secs(30);

/// Pin deviation #12 (D13c): how long a mailbox push that FAILED — the
/// hub's own error, or no answer — is left alone.
pub const PUSH_RETRY: Duration = Duration::from_secs(30);
/// Pin deviation #12 (D13c): … and from this many failures in a row on.
pub const PUSH_RETRY_SLOW_AFTER: u32 = 3;
pub const PUSH_RETRY_SLOW: Duration = Duration::from_secs(60);

/// Is `wait` over since `since` — or was there never one?
fn waited_long_enough(since: Option<Instant>, wait: Duration) -> bool {
    since.is_none_or(|at| at.elapsed() >= wait)
}

/// Pin deviation #12 (D1): is a drain due, the last one having run in the
/// tick at `since` (never: due now)? Every [`MAIL_FAST`] while a listed
/// browser is around (`fast`), else every [`MAIL_SLOW`]. A drain that
/// failed holds `fast` back, which is the slow cadence.
pub fn drain_due(fast: bool, since: Option<Instant>) -> bool {
    waited_long_enough(since, if fast { MAIL_FAST } else { MAIL_SLOW })
}

/// Pin deviation #12 (D5): may a member with nothing queued for it be
/// looked up on the hub, the last lookup of it being `since_last_attempt`
/// (never: at once — the moment it becomes a member, or loses its
/// connection)?
pub fn dial_due(since_last_attempt: Option<Instant>) -> bool {
    waited_long_enough(since_last_attempt, DIAL_IDLE)
}

/// Pin deviation #12 (D5, D5b, D6): may a dial of a peer be ATTEMPTED at
/// all? In one line: nothing queued for it — never a mail-only peer, never
/// one the shell knows is off, otherwise once a minute ([`dial_due`]);
/// envelopes queued — every tick, whoever it is, but never a mail-only
/// peer, which cannot be dialled at all. `online` is what the shell said
/// (`None`: it does not know).
fn dial_wanted(
    mail_only: bool,
    online: Option<bool>,
    queued: bool,
    since_last_attempt: Option<Instant>,
) -> bool {
    if mail_only {
        return false;
    }
    if queued {
        return true;
    }
    online != Some(false) && dial_due(since_last_attempt)
}

/// The same, for `peer` as this node knows it.
fn wants_dial(cfg: &NodeConfig, traffic: &HubTraffic, peer: &PeerId, queued: bool) -> bool {
    dial_wanted(
        is_mail_only(cfg, peer),
        cfg.peer_online
            .as_ref()
            .map(|online| online(&peer.to_string())),
        queued,
        traffic.last_dial(peer),
    )
}

/// Pin deviation #12 (D13): may a hub call that FAILED at `since_failed`
/// be made again — it never failed, or `wait` is over? (Never: yes.)
pub fn may_retry(since_failed: Option<Instant>, wait: Duration) -> bool {
    waited_long_enough(since_failed, wait)
}

/// Pin deviation #12 (D13): may the registration be attempted again? Its
/// first [`REGISTER_FAST_TRIES`] attempts come two seconds apart (the
/// tick's own pace, as the source's did for all of them); once that many
/// have failed in a row, not before [`REGISTER_RETRY`] has passed since
/// the last one.
pub fn register_due(failures_in_a_row: u32, since_last_attempt: Option<Instant>) -> bool {
    failures_in_a_row < REGISTER_FAST_TRIES
        || waited_long_enough(since_last_attempt, REGISTER_RETRY)
}

/// Pin deviation #12 (D13c): why the last mailbox push did not go
/// through, and when.
#[derive(Debug, Clone, Copy)]
enum PushWait {
    /// The hub refused it for asking too often (429) — not a failure. Ask
    /// again no sooner than it said (`not_before`), and never sooner than
    /// the next tick anyway.
    Throttled { not_before: Option<Instant> },
    /// It failed: `failures` in a row so far, the last of them at `at`.
    Failed { failures: u32, at: Instant },
}

impl PushWait {
    /// What to remember of a push the hub refused with `retry_after_ms` of
    /// Retry-After (`None`: it said nothing).
    fn throttled(retry_after_ms: Option<u64>, now: Instant) -> Self {
        Self::Throttled {
            not_before: retry_after_ms.and_then(|ms| now.checked_add(Duration::from_millis(ms))),
        }
    }

    /// … and of one that failed after `previous`.
    fn failed(previous: Option<&Self>, now: Instant) -> Self {
        let failures = match previous {
            Some(Self::Failed { failures, .. }) => failures.saturating_add(1),
            _ => 1,
        };
        Self::Failed { failures, at: now }
    }

    /// Pin deviation #12 (D13c): may a push be attempted at `now`? A
    /// refusal for asking too often waits only for what the hub asked (the
    /// next tick at the least); a failure waits [`PUSH_RETRY`], and
    /// [`PUSH_RETRY_SLOW`] from the third in a row; a push that went
    /// through is remembered as nothing.
    fn due(&self, now: Instant) -> bool {
        match *self {
            Self::Throttled { not_before } => not_before.is_none_or(|t| now >= t),
            Self::Failed { failures, at } => {
                now.saturating_duration_since(at)
                    >= if failures >= PUSH_RETRY_SLOW_AFTER {
                        PUSH_RETRY_SLOW
                    } else {
                        PUSH_RETRY
                    }
            }
        }
    }
}

/// Pin deviation #12 (D13): is a mailbox push due at `now`, nothing
/// standing in the way (`None`: none failed or was refused)?
fn push_due(wait: Option<&PushWait>, now: Instant) -> bool {
    wait.is_none_or(|wait| wait.due(now))
}

/// One peer's dial clock: when it was last looked up to be dialled, and
/// when such a lookup last failed.
#[derive(Debug, Default, Clone, Copy)]
struct DialTry {
    at: Option<Instant>,
    failed: Option<Instant>,
}

/// Pin deviation #12: what the node remembers of its hub traffic (the
/// section's head).
#[derive(Default)]
struct HubTraffic {
    /// Per peer looked up for a dial.
    dials: HashMap<PeerId, DialTry>,
    /// The peers an attempt was made for earlier in the room tick being
    /// run — one attempt per tick per peer is enough for every caller.
    dialed: Vec<PeerId>,
    /// When the join flow's read of the room record last failed.
    room_read_failed: Option<Instant>,
    /// When the founding write of the room record last failed.
    room_write_failed: Option<Instant>,
    /// What stands in the way of the next mailbox push.
    push_wait: Option<PushWait>,
}

impl HubTraffic {
    /// When `peer` was last looked up for a dial, if ever.
    fn last_dial(&self, peer: &PeerId) -> Option<Instant> {
        self.dials.get(peer).and_then(|tried| tried.at)
    }
}

/// Pin deviation #12 (D6): does `peer` answer only through the site
/// mailbox ([`NodeConfig::mail_only_peer`])? Such a peer is never dialed
/// and never looked up: it publishes no address, so both would be a hub
/// request for nothing.
fn is_mail_only(cfg: &NodeConfig, peer: &PeerId) -> bool {
    cfg.mail_only_peer
        .as_ref()
        .is_some_and(|is| is(&peer.to_string()))
}

/// One presence beat: tell the site "a running app exists" and surface the
/// result as a Presence event for the UI's site-link indicator. Rides the
/// registration cadence (the beacon is meaningless if we can't reach the
/// hub at all).
async fn beat_presence(hub: &HubClient, token: &str, event_tx: &mpsc::UnboundedSender<NodeEvent>) {
    match hub.presence(token).await {
        Ok(n) => {
            let _ = event_tx.send(NodeEvent::Presence {
                linked: true,
                online: n,
            });
        }
        Err(e) => {
            let _ = event_tx.send(NodeEvent::Presence {
                linked: false,
                online: 0,
            });
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("presence: {e}"),
            });
        }
    }
}

/// Drain our site mailbox and process every verified item exactly like a
/// direct request. Outgoing replies land in the outbox; the tick's mailbox
/// handoff delivers them the same way (join-over-mailbox completes end to
/// end). Pin deviation #12 (D1): says whether the HUB ANSWERED — a drain
/// that did not is what holds the slow cadence until one does.
/// Pin deviation #11: how much of its mailbox one drain takes in.
const MAIL_ITEMS_MAX: usize = 64;
/// The hub's own bound on one envelope, with room to spare.
const MAIL_ITEM_MAX_JSON: usize = 70 * 1024;

#[allow(clippy::too_many_arguments)]
async fn drain_mailbox(
    swarm: &mut Swarm<Behaviour>,
    rooms: &mut Rooms,
    store: &std::sync::Mutex<Store>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    identity: &Identity,
    hub: &HubClient,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) -> bool {
    let items = match hub.mail_drain(identity).await {
        Ok(items) => items,
        Err(e) => {
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("mailbox drain: {e}"),
            });
            return false;
        }
    };
    // Pin deviation #11: only what is addressed to this node, a bounded
    // number of items, each bounded in size (the site is untrusted storage).
    let me = identity.id_string();
    let items: Vec<crate::hub::MailItem> = items
        .into_iter()
        .filter(|item| item.to == me && item.env_json.len() <= MAIL_ITEM_MAX_JSON)
        .take(MAIL_ITEMS_MAX)
        .collect();
    if items.is_empty() {
        return true;
    }
    let _ = event_tx.send(NodeEvent::Log {
        message: format!("mailbox: drained {} item(s) from the site", items.len()),
    });
    for item in items {
        let from = match crate::hub::verify_mail_item(&item) {
            Ok(p) => p,
            Err(e) => {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("mailbox item rejected: {e}"),
                });
                continue;
            }
        };
        let env: Envelope = match serde_json::from_str(&item.env_json) {
            Ok(e) => e,
            Err(e) => {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("mailbox item unparsable: {e}"),
                });
                continue;
            }
        };
        tracing::info!(
            "mailbox item from {from}: {}",
            // Pin deviation #11: never a slice inside a character.
            item.env_json.chars().take(60).collect::<String>()
        );
        let events = rooms.handle(from, env);
        process_room_events(rooms, store, &from, &events, event_tx);
        for ev in events {
            dispatch_room_event(swarm, outbox, inflight, &from, ev, true, event_tx);
        }
    }
    true
}

// ---------------------------------------------------------------------------
// The room tick's mailbox handoff
// ---------------------------------------------------------------------------

/// The hub caps one mailbox push at this many items.
const MAIL_BATCH_MAX: usize = 16;
/// A peer that is still not connected gets its queue handed to the site
/// mailbox after this many ticks in a row.
const MAIL_HANDOFF_TICKS: u32 = 2;

/// Pin deviation #12: how a peer with queued envelopes stands in this
/// tick, after the one attempt made to reach it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Connected: its queue goes down the wire, never by mail.
    Connected,
    /// Not connected, though an attempt was made this tick.
    Unreached,
    /// Answers only through the site (D6): never dialed — its mail goes now.
    MailOnly,
}

/// The one attempt of this tick to reach `peer`: none when it is already
/// connected, and none when an attempt was made for it earlier in this
/// very tick (the join flow, the member loop) — a second one a moment
/// later cannot learn what the first did not.
#[allow(clippy::too_many_arguments)]
async fn reach_of(
    swarm: &mut Swarm<Behaviour>,
    hub: &HubClient,
    identity: &Identity,
    cfg: &NodeConfig,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
    traffic: &mut HubTraffic,
    peer: PeerId,
) -> Reach {
    if is_mail_only(cfg, &peer) {
        return Reach::MailOnly;
    }
    if swarm.is_connected(&peer) {
        return Reach::Connected;
    }
    if !traffic.dialed.contains(&peer) {
        dial_peer(swarm, hub, identity, peer, cfg, event_tx, traffic).await;
    }
    if swarm.is_connected(&peer) {
        Reach::Connected
    } else {
        Reach::Unreached
    }
}

/// Pin deviation #12: what this tick does with `peer`'s queue, given how
/// the peer stands. A mail-only peer's mail goes NOW — the tick it was
/// queued in: the peer is never dialed, so there is nothing to wait for
/// (the source's two ticks stood for two failed dials). Anyone else keeps
/// the source's rule.
fn hand_off(
    peer: PeerId,
    reach: Reach,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    mail_wait: &mut HashMap<PeerId, u32>,
    batch: &mut Vec<(PeerId, Envelope)>,
) {
    let mail = match reach {
        Reach::Connected => {
            mail_wait.remove(&peer);
            false
        }
        Reach::MailOnly => true,
        Reach::Unreached => {
            let waited = mail_wait.entry(peer).or_insert(0);
            *waited += 1;
            *waited >= MAIL_HANDOFF_TICKS
        }
    };
    if !mail {
        return;
    }
    if let Some(q) = outbox.get_mut(&peer) {
        while batch.len() < MAIL_BATCH_MAX {
            match q.pop_front() {
                Some(env) => batch.push((peer, env)),
                None => break,
            }
        }
    }
}

/// Retry hub-based dials for peers with undelivered envelopes (messages
/// queue up while a member is offline). A peer still unreachable after a
/// couple of ticks gets its queue handed to the site mailbox instead —
/// sealed envelopes wait there until its next drain, so delivery no longer
/// depends on both sides being simultaneously reachable.
///
/// All due peers ship as ONE batched push per tick (mixed recipients,
/// capped at the hub's 16-item limit): the hub throttles per SENDER to one
/// push every 4 s, so per-peer requests would 429 each other, and a queue
/// over 16 items could never drain. Leftovers stay queued for the next
/// tick.
///
/// Pin deviation #12 (D13c): a push that FAILED is not retried soon
/// (`push_wait`) — while the hub is down this is the one call that would
/// otherwise run on every tick.
#[allow(clippy::too_many_arguments)]
async fn hand_off_mail(
    swarm: &mut Swarm<Behaviour>,
    hub: &HubClient,
    identity: &Identity,
    cfg: &NodeConfig,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    mail_wait: &mut HashMap<PeerId, u32>,
    traffic: &mut HubTraffic,
) {
    // Nothing leaves the queues while a push must wait.
    if !push_due(traffic.push_wait.as_ref(), Instant::now()) {
        return;
    }
    let mut batch: Vec<(PeerId, Envelope)> = Vec::new();
    for peer in outbox.keys().copied().collect::<Vec<_>>() {
        if batch.len() >= MAIL_BATCH_MAX {
            break;
        }
        // Nothing queued: nothing to hand off — and nothing to dial for. (A
        // peer's entry outlives its queue; walked regardless, it was looked
        // up on every tick whatever `dial_wanted` said of it.)
        if outbox.get(&peer).is_none_or(|q| q.is_empty()) {
            continue;
        }
        let reach = reach_of(swarm, hub, identity, cfg, event_tx, traffic, peer).await;
        hand_off(peer, reach, outbox, mail_wait, &mut batch);
    }
    if batch.is_empty() {
        return;
    }
    let n = batch.len();
    let peers_n = batch.iter().map(|(p, _)| *p).collect::<HashSet<_>>().len();
    let items: Vec<(String, Envelope)> = batch
        .iter()
        .map(|(p, e)| (p.to_string(), e.clone()))
        .collect();
    match hub.mail_push_many(identity, &items).await {
        PushOutcome::Pushed => {
            traffic.push_wait = None;
            let pushed: HashSet<PeerId> = batch.iter().map(|(p, _)| *p).collect();
            for peer in pushed {
                let empty = outbox.get(&peer).is_none_or(|q| q.is_empty());
                if empty {
                    mail_wait.remove(&peer);
                }
            }
            let _ = event_tx.send(NodeEvent::Log {
                message: format!(
                    "mailbox: {n} sealed envelope(s) queued via site for {peers_n} peer(s)"
                ),
            });
        }
        PushOutcome::Throttled { retry_after_ms } => {
            requeue_front(outbox, batch, event_tx);
            // Not a failure: the hub limits how often it is pushed, and
            // said when to come back (the next tick at the earliest).
            traffic.push_wait = Some(PushWait::throttled(retry_after_ms, Instant::now()));
            let _ = event_tx.send(NodeEvent::Log {
                message: format!(
                    "mailbox push: the hub asked to wait ({n} envelope(s) stay queued)"
                ),
            });
        }
        PushOutcome::Failed { error } => {
            requeue_front(outbox, batch, event_tx);
            traffic.push_wait = Some(PushWait::failed(traffic.push_wait.as_ref(), Instant::now()));
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("mailbox push: {error}"),
            });
        }
    }
}

/// A push that did not go through puts its batch back WHERE IT WAS: at the
/// front of each peer's queue, in its order. The batch is the oldest of what
/// was queued — put at the back instead, as it was once, the oldest sixteen
/// went out behind the four that had stayed. A queue the put-back leaves
/// over 64 loses its NEWEST envelopes, the oldest being the ones waited for;
/// that is said once.
fn requeue_front(
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    batch: Vec<(PeerId, Envelope)>,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    let mut touched: Vec<PeerId> = Vec::new();
    for (peer, env) in batch.into_iter().rev() {
        outbox.entry(peer).or_default().push_front(env);
        if !touched.contains(&peer) {
            touched.push(peer);
        }
    }
    let mut lost: Vec<(PeerId, usize)> = Vec::new();
    for peer in touched {
        let q = outbox.entry(peer).or_default();
        let mut over = 0;
        while q.len() > 64 {
            q.pop_back();
            over += 1;
        }
        if over > 0 {
            lost.push((peer, over));
        }
    }
    if !lost.is_empty() {
        let envelopes: usize = lost.iter().map(|(_, n)| n).sum();
        let queues: Vec<String> = lost.iter().map(|(peer, _)| peer.to_string()).collect();
        let _ = event_tx.send(NodeEvent::Log {
            message: format!(
                "outbox: {envelopes} newest envelope(s) dropped from {} — over 64 after a mailbox push was kept back",
                queues.join(", ")
            ),
        });
    }
}

async fn register_with_hub(
    swarm: &mut Swarm<Behaviour>,
    identity: &Identity,
    hub: &HubClient,
    circuit_addrs: &[Multiaddr],
    public_addr: Option<&str>,
    mailbox_only: bool,
    observed_ip: &mut Option<std::net::Ipv4Addr>,
) -> anyhow::Result<()> {
    let my_ip = default_route_ip();
    let mut addrs: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    fn push(addrs: &mut Vec<String>, seen: &mut std::collections::HashSet<String>, ma: Multiaddr) {
        let s = ma.to_string();
        if seen.insert(s.clone()) {
            addrs.push(s);
        }
    }
    // Ports of our QUIC/TCP listeners, reused for the public guesses below.
    let mut quic_port: Option<u16> = None;
    let mut tcp_port: Option<u16> = None;
    let mut local: Vec<Multiaddr> = Vec::new();
    for l in swarm.listeners() {
        // Rewrite 0.0.0.0 placeholders to our best local address; skip
        // loopback entirely — a remote peer can never dial it.
        let components: Vec<libp2p::multiaddr::Protocol<'_>> = l.iter().collect();
        let mut ma = Multiaddr::empty();
        let mut skip = false;
        for c in components {
            match c {
                Protocol::Ip4(ip) if ip.is_unspecified() => {
                    ma.push(Protocol::from(my_ip));
                }
                Protocol::Ip4(ip) if ip.is_loopback() => skip = true,
                Protocol::Udp(p) => {
                    quic_port = Some(p);
                    ma.push(Protocol::Udp(p));
                }
                Protocol::Tcp(p) => {
                    tcp_port = Some(p);
                    ma.push(Protocol::Tcp(p));
                }
                other => ma.push(other),
            }
        }
        if !skip {
            local.push(ma);
        }
    }

    // Explicit public address (port-forwarded hosts) goes FIRST — it is
    // the one address a peer behind another NAT can actually dial.
    if let Some(pa) = public_addr.map(str::trim).filter(|s| !s.is_empty()) {
        let host = pa
            .trim_start_matches("//")
            .split(':')
            .next()
            .unwrap_or("")
            .to_string();
        if !host.is_empty() {
            let host_proto = host
                .parse::<std::net::Ipv4Addr>()
                .ok()
                .map(Protocol::from)
                .unwrap_or_else(|| Protocol::Dns4(host.clone().into()));
            if let Some(p) = quic_port {
                push(
                    &mut addrs,
                    &mut seen,
                    Multiaddr::empty()
                        .with(host_proto.clone())
                        .with(Protocol::Udp(p))
                        .with(Protocol::QuicV1),
                );
            }
            if let Some(p) = tcp_port {
                push(
                    &mut addrs,
                    &mut seen,
                    Multiaddr::empty().with(host_proto).with(Protocol::Tcp(p)),
                );
            }
        }
    }
    for ma in local {
        push(&mut addrs, &mut seen, ma);
    }
    for c in circuit_addrs {
        push(&mut addrs, &mut seen, c.clone());
    }
    // Mini-STUN: on a PREVIOUS registration the hub told us the public IP
    // our HTTPS socket came from. That socket is not our QUIC/TCP
    // listener, so the port mapping through the NAT is a GUESS (same
    // port) — full-cone NATs accept inbound on an existing mapping and
    // peers re-dial every few seconds, so it is worth publishing and
    // costs nothing when wrong. The reg endpoint rate-limits to one
    // write per 30s, so the guess rides the NEXT registration cycle
    // (HUB_REFRESH) rather than an immediate second PUT.
    if let Some(ip) = *observed_ip {
        if let Some(p) = quic_port {
            push(
                &mut addrs,
                &mut seen,
                Multiaddr::empty()
                    .with(Protocol::from(ip))
                    .with(Protocol::Udp(p))
                    .with(Protocol::QuicV1),
            );
        }
        if let Some(p) = tcp_port {
            push(
                &mut addrs,
                &mut seen,
                Multiaddr::empty()
                    .with(Protocol::from(ip))
                    .with(Protocol::Tcp(p)),
            );
        }
    }
    if addrs.is_empty() && !mailbox_only {
        anyhow::bail!("no listening addresses yet");
    }
    let observed = hub.register(identity, addrs).await?;
    if let Some(ip) = observed
        .as_deref()
        .and_then(|s| s.trim().parse::<std::net::Ipv4Addr>().ok())
    {
        let o = ip.octets();
        let link_local = o[0] == 169 && o[1] == 254; // 169.254.0.0/16
        if !ip.is_private() && !ip.is_loopback() && !link_local {
            *observed_ip = Some(ip);
        }
    }
    Ok(())
}

fn circuit_addrs_contain(list: &[Multiaddr], addr: &Multiaddr) -> bool {
    list.iter().any(|a| a == addr)
}

fn default_route_ip() -> std::net::Ipv4Addr {
    std::net::UdpSocket::bind("0.0.0.0:0")
        .and_then(|s| {
            s.connect("8.8.8.8:80")?;
            s.local_addr()
        })
        .map(|a| match a.ip() {
            std::net::IpAddr::V4(v4) => v4,
            std::net::IpAddr::V6(_) => "127.0.0.1".parse().unwrap(),
        })
        .unwrap_or_else(|_| "127.0.0.1".parse().unwrap())
}

/// Pin deviation #12: whom a room line, a key rotation or a clear is
/// mailed to — every seated member but this node's own that the DM gate
/// admits right now ([`Rooms::gate_admits`]: the rule `unadmitted_members`
/// puts members out by). Fail closed on the way out, as on the way in: the
/// members are rebuilt from the saved contacts at every start, so a browser
/// the account put out while this computer was off — or while the account
/// server could not say — is seated again until a reconcile, and a list
/// nobody could re-read names no browser. Until then it is mailed nothing
/// of the room. Nothing is evicted here: the seat is the reconcile's to
/// take. The gate is asked of every peer before the caller awaits
/// anything, so no lock is held across an await.
fn mailed_members(rooms: &Rooms, me: &PeerId) -> Vec<PeerId> {
    rooms
        .member_peers()
        .into_iter()
        .filter(|peer| peer != me && rooms.gate_admits(peer))
        .collect()
}

#[allow(clippy::too_many_arguments)]
async fn handle_command(
    swarm: &mut Swarm<Behaviour>,
    rooms: &mut Rooms,
    store: &std::sync::Mutex<Store>,
    relay_candidates: &mut HashMap<PeerId, Multiaddr>,
    circuit_addrs: &mut Vec<Multiaddr>,
    cmd: &Command,
    identity: &Identity,
    hub: &HubClient,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    mail_wait: &mut HashMap<PeerId, u32>,
    traffic: &mut HubTraffic,
    cfg: &NodeConfig,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    match cmd {
        // Handled by the run loop (breaks the select); unreachable here.
        Command::Shutdown => {}
        // Intercepted in the run loop (needs the discovery latches).
        Command::ResetRoom => {}
        Command::Evict { peer } => {
            let Ok(evicted) = PeerId::from_str(peer) else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("invalid peer id: {peer}"),
                });
                return;
            };
            evict_peer(
                swarm, rooms, store, outbox, inflight, mail_wait, event_tx, evicted,
            );
        }
        Command::Reconcile => {
            // Pin deviation #12: every member the gate does not admit, each
            // the way an eviction goes.
            for peer in rooms.unadmitted_members() {
                evict_peer(
                    swarm, rooms, store, outbox, inflight, mail_wait, event_tx, peer,
                );
            }
        }
        Command::Recheck => {
            // Pin deviation #12 (D4): held envelopes, through the gate
            // again. Each is its sender's: the events are handled exactly
            // where the envelope's own handling would have made them. (The
            // flag says `via_site` of them all: a held envelope is a direct
            // conversation's, where the shell does not read it — or a line of
            // the room's from a sender not admitted yet, mostly a browser's,
            // and a browser answers only through the site.)
            for (from, events) in rooms.replay_held(Instant::now()) {
                process_room_events(rooms, store, &from, &events, event_tx);
                for ev in events {
                    dispatch_room_event(swarm, outbox, inflight, &from, ev, true, event_tx);
                }
            }
        }
        Command::Dial { addr } => {
            if let Err(e) = swarm.dial(addr.clone()) {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("dial failed: {e}"),
                });
            }
        }
        Command::SendMessage { room, text } => {
            if let Some(frame) = rooms.seal_chat(room, text.as_bytes()) {
                // The main room persists history; DMs are memory-only.
                if room == rooms.room_hex() {
                    let epoch = rooms.state().map(|st| st.crypto.epoch).unwrap_or(1);
                    let _ = store.lock().unwrap().append_message(
                        room,
                        &identity.id_string(),
                        text.as_str(),
                        epoch,
                        true,
                    );
                }
                // DM frames go only to the peer; main room fans out — to
                // the members the gate admits only (`mailed_members`).
                if let Some(dm) = rooms.dm(room) {
                    let peer = dm.peer;
                    enqueue(outbox, peer, Envelope::Chat { frame });
                    flush_or_redial(
                        swarm, hub, identity, cfg, event_tx, outbox, inflight, traffic, peer,
                    )
                    .await;
                    return;
                }
                for peer in mailed_members(rooms, &identity.peer_id()) {
                    enqueue(
                        outbox,
                        peer,
                        Envelope::Chat {
                            frame: frame.clone(),
                        },
                    );
                    flush_or_redial(
                        swarm, hub, identity, cfg, event_tx, outbox, inflight, traffic, peer,
                    )
                    .await;
                }
            } else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: "cannot send: still joining the room".into(),
                });
            }
        }
        Command::Rotate => {
            if let Some(frame) = rooms.rotate() {
                persist_room(rooms, store);
                // The host is a participant too: apply its own rotation to
                // its UI (epoch display) like everyone else.
                if let Some(st) = rooms.state() {
                    let _ = event_tx.send(NodeEvent::Rotated {
                        room: rooms.room_hex().to_string(),
                        new_epoch: st.crypto.epoch,
                    });
                }
                for peer in mailed_members(rooms, &identity.peer_id()) {
                    enqueue(
                        outbox,
                        peer,
                        Envelope::Rotate {
                            frame: frame.clone(),
                        },
                    );
                    flush_or_redial(
                        swarm, hub, identity, cfg, event_tx, outbox, inflight, traffic, peer,
                    )
                    .await;
                }
            } else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: "only the host can rotate".into(),
                });
            }
        }
        Command::OpenDm { peer } => {
            let Ok(pid) = PeerId::from_str(peer) else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("invalid peer id: {peer}"),
                });
                return;
            };
            // Pin deviation #11: only the lower peer id mints. When this
            // node is the higher and holds nothing, it asks the party for the
            // conversation and NOTHING is ready here until the invite comes
            // (no RoomReady now): what waits for it is not sent under a key
            // the other side has dropped.
            let (hex, envelope, ready) = rooms.start_dm(pid);
            if ready {
                let _ = event_tx.send(NodeEvent::RoomReady {
                    room: hex.clone(),
                    peer: pid.to_string(),
                    we_are_host: true,
                    epoch: 1,
                });
            } else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("dm: asked the party for the conversation ({hex})"),
                });
            }
            enqueue(outbox, pid, envelope);
            flush_or_redial(
                swarm, hub, identity, cfg, event_tx, outbox, inflight, traffic, pid,
            )
            .await;
        }
        Command::ClearHistory => {
            if let Some(frame) = rooms.clear_envelope() {
                // Local wipe first, then fan the sealed request out.
                let room = rooms.room_hex().to_string();
                let _ = store.lock().unwrap().clear_messages(&room);
                let _ = event_tx.send(NodeEvent::MessagesCleared { room: room.clone() });
                for peer in mailed_members(rooms, &identity.peer_id()) {
                    enqueue(
                        outbox,
                        peer,
                        Envelope::Clear {
                            frame: frame.clone(),
                        },
                    );
                    flush_or_redial(
                        swarm, hub, identity, cfg, event_tx, outbox, inflight, traffic, peer,
                    )
                    .await;
                }
            } else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: "cannot clear: still joining the room".into(),
                });
            }
        }
        Command::ReserveWith { addr } => {
            if let Some(Protocol::P2p(relay_id)) = addr.iter().last() {
                let mut base = addr.clone();
                base.pop(); // drop /p2p/<relay>
                try_reserve(swarm, relay_candidates, circuit_addrs, relay_id, base);
            } else {
                let _ = event_tx.send(NodeEvent::Log {
                    message: "ReserveWith requires an address ending in /p2p/<relay_id>".into(),
                });
            }
        }
        Command::RequestState => {
            let status = if rooms.is_host() {
                "hosting"
            } else if rooms.is_ready() {
                "connected"
            } else if join_status_hint(cfg) {
                "founding"
            } else {
                "searching"
            };
            let _ = event_tx.send(NodeEvent::JoinStatus {
                status: status.to_string(),
            });
            if rooms.is_ready() {
                let st = rooms.state().expect("ready implies state");
                let _ = event_tx.send(NodeEvent::RoomReady {
                    room: rooms.room_hex().to_string(),
                    peer: st.host.to_string(),
                    we_are_host: rooms.is_host(),
                    epoch: st.crypto.epoch,
                });
                let _ = event_tx.send(NodeEvent::MembersChanged {
                    room: rooms.room_hex().to_string(),
                    members: rooms.members(),
                });
            }
        }
    }
}

/// Pin deviation #12: `peer` is no member any more — its seat
/// ([`Rooms::evict`]; the others are told by what comes back), its saved
/// contact, and anything still on its way to it: nothing more is sent to it,
/// by wire or by mail. The contact goes with the seat because the members
/// are rebuilt from the contacts at every start: without this an evicted
/// peer came back as a member after any restart.
#[allow(clippy::too_many_arguments)]
fn evict_peer(
    swarm: &mut Swarm<Behaviour>,
    rooms: &mut Rooms,
    store: &std::sync::Mutex<Store>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    mail_wait: &mut HashMap<PeerId, u32>,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
    evicted: PeerId,
) {
    let events = rooms.evict(evicted);
    process_room_events(rooms, store, &evicted, &events, event_tx);
    for ev in events {
        dispatch_room_event(swarm, outbox, inflight, &evicted, ev, false, event_tx);
    }
    outbox.remove(&evicted);
    inflight.remove(&evicted);
    mail_wait.remove(&evicted);
    if let Err(e) = store.lock().unwrap().remove_contact(&evicted.to_string()) {
        let _ = event_tx.send(NodeEvent::Log {
            message: format!("evict: the contact of {evicted} stays: {e}"),
        });
    }
}

fn join_status_hint(cfg: &NodeConfig) -> bool {
    cfg.assume_host
}

/// How long the online join flow waits before it queues the same Join for
/// the same host again — a fallback for a Join that got no answer. By mail
/// an answer takes its time: the Join is handed to the site within
/// [`MAIL_HANDOFF_TICKS`] ticks and read at the host's next drain, and the
/// answer comes back the same way — each drain up to [`MAIL_SLOW`] after
/// the last ([`MAIL_FAST`] only while a browser is around) — so some
/// 130 s at the very worst. At that worst, ONE duplicate Join goes out
/// just before the answer lands; never a flood.
const JOIN_RESEND: Duration = Duration::from_secs(120);
/// Pin deviation #9: the same, once the host REFUSED the Join. The shell
/// that vouches a Join goes by a list of the room it reads every sixty
/// seconds (0.22.0; thirty before), so a newcomer's first Join is usually
/// refused until each host has read that list again; the Join is then sent
/// again from one tick to the next, at most [`JOIN_FAST_TRIES`] times —
/// long enough to outlast one whole read of the list — after that the
/// usual cadence, which is what anyone gets in the source.
const JOIN_RESEND_SOON: Duration = Duration::from_secs(5);
const JOIN_FAST_TRIES: u32 = 24;

/// Pin deviation #9: is the Join for `host` due to be queued again?
/// Never sent, or last sent to another host: yes. Last sent to this
/// host: once [`JOIN_RESEND`] has passed — or, while that host keeps
/// answering [`crate::rooms::JOIN_REFUSED`] (up to [`JOIN_FAST_TRIES`]
/// times), once [`JOIN_RESEND_SOON`] has.
fn join_due(
    sent: Option<(PeerId, std::time::Instant)>,
    host: PeerId,
    refusals: u32,
    now: std::time::Instant,
) -> bool {
    let Some((sent_to, at)) = sent else {
        return true;
    };
    sent_to != host
        || now.duration_since(at)
            >= if refusals > 0 && refusals <= JOIN_FAST_TRIES {
                JOIN_RESEND_SOON
            } else {
                JOIN_RESEND
            }
}

/// The automatic join/host election state machine, ticked every 5 s.
#[allow(clippy::too_many_arguments)]
async fn room_orchestration(
    swarm: &mut Swarm<Behaviour>,
    rooms: &mut Rooms,
    hub: &HubClient,
    identity: &Identity,
    cfg: &NodeConfig,
    room_hex: &str,
    join_target: &mut Option<PeerId>,
    join_mail: &mut Option<(PeerId, std::time::Instant)>,
    sealed_since: &mut Option<std::time::Instant>,
    guest_check: &mut Option<(std::time::Instant, u32)>,
    host_record_ok: &mut bool,
    grace_left: &mut Option<u32>,
    announced: &mut bool,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    store: &std::sync::Mutex<Store>,
    traffic: &mut HubTraffic,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    // Ready nodes announce themselves once (founding, joining, or restored
    // from the store), then maintain the mesh: stay connected to every
    // member so fan-out delivery works.
    if rooms.is_ready() {
        if !*announced {
            // A restored host must not blindly re-announce: if a LIVE
            // record names a different host, the election already chose
            // them — yield immediately instead of hosting a fork.
            if rooms.is_host()
                && !cfg.offline
                && let Ok(Some(rec)) = hub.lookup_room(room_hex).await
                && rec.host_peer_id != identity.peer_id().to_string()
            {
                rooms.reset();
                *join_mail = None;
                let _ = store.lock().unwrap().clear_conversation(room_hex);
                let _ = event_tx.send(NodeEvent::Log {
                    message: "another live host holds the room record — yielding, rejoining".into(),
                });
                return;
            }
            *announced = true;
            let st = rooms.state().expect("ready implies state");
            let _ = event_tx.send(NodeEvent::JoinStatus {
                status: if rooms.is_host() {
                    "hosting".into()
                } else {
                    "connected".into()
                },
            });
            let _ = event_tx.send(NodeEvent::RoomReady {
                room: room_hex.to_string(),
                peer: st.host.to_string(),
                we_are_host: rooms.is_host(),
                epoch: st.crypto.epoch,
            });
            let _ = event_tx.send(NodeEvent::MembersChanged {
                room: room_hex.to_string(),
                members: rooms.members(),
            });
            // A restored guest re-joins once per start: the host
            // re-delivers the key with a fresh member list (display
            // names otherwise drift after restarts) and any missed
            // rotation is healed.
            if !rooms.is_host() {
                let host = st.host;
                rooms.set_join_target(&host);
                enqueue(outbox, host, rooms.join_envelope());
                flush_outbox(swarm, outbox, inflight, host);
            }
        }
        // A seated guest never re-enters the join flow below — but its
        // host can die or lose the record to a successor. Periodically
        // verify the record still names OUR host; if it names another
        // live host (takeover/fork) or has been gone for two consecutive
        // checks, drop our state and rejoin through normal discovery so
        // we adopt the live room instead of stranding in a dead one.
        // (One empty lookup alone can be a lapse window; two GUEST_CHECK
        // apart means the host is really gone.)
        if !rooms.is_host() && !cfg.offline {
            let due = guest_check.is_none_or(|(at, _)| at.elapsed() >= GUEST_CHECK);
            if due {
                *guest_check = Some((std::time::Instant::now(), guest_check.map_or(0, |(_, m)| m)));
                let st_host = rooms.state().expect("ready implies state").host;
                let mut rejoin = false;
                match hub.lookup_room(room_hex).await {
                    Ok(Some(rec)) => {
                        if matches!(PeerId::from_str(&rec.host_peer_id), Ok(h) if h == st_host) {
                            if let Some((_, missing)) = guest_check.as_mut() {
                                *missing = 0;
                            }
                        } else {
                            rejoin = true;
                        }
                    }
                    Ok(None) => {
                        if let Some((_, missing)) = guest_check.as_mut() {
                            *missing += 1;
                            rejoin = *missing >= 2;
                        }
                    }
                    Err(_) => {} // transient hub error: check again next cycle
                }
                if rejoin {
                    if let Some((_, missing)) = guest_check.as_mut() {
                        *missing = 0;
                    }
                    rooms.reset();
                    let _ = store.lock().unwrap().clear_conversation(room_hex);
                    *announced = false;
                    *host_record_ok = false;
                    *grace_left = None;
                    *join_target = None;
                    *join_mail = None;
                    let _ = event_tx.send(NodeEvent::Log {
                        message: "the room record moved on — rejoining through discovery".into(),
                    });
                    return;
                }
            }
        }
        // Stay connected to every member so fan-out delivery works. The
        // rule per member is `dial_wanted`'s, and it is the hub's bill that
        // it keeps: a member with NOTHING queued for it is looked up at
        // most once a minute — the first time at once, and again at once
        // when its connection drops; one the shell knows is off is not
        // looked up at all; a mail-only one never is. A member with
        // envelopes queued keeps the source's pace: every tick.
        if !cfg.offline {
            for peer in rooms.member_peers() {
                if peer == identity.peer_id() || swarm.is_connected(&peer) {
                    continue;
                }
                let queued = outbox.get(&peer).is_some_and(|q| !q.is_empty());
                if !wants_dial(cfg, traffic, &peer, queued) {
                    continue;
                }
                dial_peer(swarm, hub, identity, peer, cfg, event_tx, traffic).await;
            }
        }
        return;
    }

    // Offline (tests): static topology knobs instead of hub discovery.
    if cfg.offline {
        if cfg.assume_host {
            rooms.become_host(None, 1);
            persist_room(rooms, store);
        }
        if let Some(host) = &cfg.room_host
            && let Ok(host) = PeerId::from_str(host)
        {
            *join_target = Some(host);
            rooms.set_join_target(&host);
            if swarm.is_connected(&host) {
                enqueue(outbox, host, rooms.join_envelope());
                flush_outbox(swarm, outbox, inflight, host);
            }
        }
        return;
    }

    // Sealed: the host told us the room rotated under a key we never held.
    // Don't re-attempt joins (or found a fork) — the UI shows why. Sealed
    // rooms die with their hosts and get re-founded, so re-arm discovery
    // after 5 minutes instead of staying locked out for the process
    // lifetime.
    if rooms.sealed {
        if sealed_since.is_none() {
            *sealed_since = Some(std::time::Instant::now());
        } else if sealed_since.unwrap().elapsed() >= Duration::from_secs(300) {
            rooms.sealed = false;
            *sealed_since = None;
            let _ = event_tx.send(NodeEvent::Log {
                message: "sealed-room latch expired — rediscovering the room".into(),
            });
        }
        if rooms.sealed {
            return;
        }
    }

    // Online: consult the room record. This is both join discovery and
    // the "first to join creates the room" election.
    //
    // Pin deviation #12 (D13): this flow runs on every tick, and the hub
    // bills every request — a read that FAILED is not repeated before
    // ROOM_READ_RETRY, nor the founding write before ROOM_WRITE_RETRY.
    // While the hub is down an unseated node would otherwise be a request
    // every tick, for as long as the outage lasts.
    if !may_retry(traffic.room_read_failed, ROOM_READ_RETRY)
        || !may_retry(traffic.room_write_failed, ROOM_WRITE_RETRY)
    {
        return;
    }
    match hub.lookup_room(room_hex).await {
        Ok(Some(rec)) => {
            traffic.room_read_failed = None;
            let _ = event_tx.send(NodeEvent::JoinStatus {
                status: "joining".into(),
            });
            if let Ok(host) = PeerId::from_str(&rec.host_peer_id) {
                *join_target = Some(host);
                // Always queue the Join for this host, not only when we
                // are already connected: a mailbox-only host (the web
                // portal registers no addresses) can never be dialed, so
                // the outbox's handoff to the site mailbox is the only
                // way in. Connected hosts flush immediately; otherwise
                // the mail handoff delivers it after a couple of failed
                // dial ticks. A Join that got no answer is sent again
                // after JOIN_RESEND ([`join_due`]): by mail its answer's
                // round trip runs to some 130 s at the very worst — two
                // hand-offs of a tick or two, and a drain of up to
                // MAIL_SLOW on each side — so at that worst one duplicate
                // re-admit reaches the host before the first answer lands,
                // and never a flood.
                // Pin deviation #9: a refused Join is sent again soon.
                let retry_due = join_due(
                    *join_mail,
                    host,
                    rooms.join_refusals(),
                    std::time::Instant::now(),
                );
                if retry_due {
                    rooms.set_join_target(&host);
                    enqueue(outbox, host, rooms.join_envelope());
                    *join_mail = Some((host, std::time::Instant::now()));
                }
                if swarm.is_connected(&host) {
                    flush_outbox(swarm, outbox, inflight, host);
                } else {
                    // Dial via the host's published addresses; retries on
                    // later ticks until the record or connection lands. The
                    // rule is `dial_wanted`'s, as for any member: while
                    // the Join itself is queued for the host, every tick as
                    // before; once it has gone by mail and nothing is
                    // waiting, at most one lookup a minute — an unreachable
                    // host is otherwise 720 lookups an hour — and none at
                    // all for a host the shell knows is off.
                    let queued = outbox.get(&host).is_some_and(|q| !q.is_empty());
                    if wants_dial(cfg, traffic, &host, queued) {
                        dial_peer(swarm, hub, identity, host, cfg, event_tx, traffic).await;
                    }
                }
            }
        }
        Ok(None) => {
            traffic.room_read_failed = None;
            let left = grace_left.get_or_insert(12);
            if *left == 0 {
                // Nobody hosts: found the room. NX on the hub makes a
                // concurrent founding race resolve to one winner.
                let _ = event_tx.send(NodeEvent::JoinStatus {
                    status: "founding".into(),
                });
                rooms.become_host(None, 1);
                match hub.register_room(identity, room_hex).await {
                    Ok(true) => {
                        traffic.room_write_failed = None;
                        // Persist only after winning the election; a losing
                        // row would brand us a phantom host across restarts.
                        persist_room(rooms, store);
                        *host_record_ok = true;
                    }
                    Ok(false) => {
                        traffic.room_write_failed = None;
                        // Lost the race: someone else founded a moment
                        // earlier. Drop our mint and join them.
                        let _ = event_tx.send(NodeEvent::Log {
                            message: "room record taken by another peer; joining them".into(),
                        });
                        rooms.reset();
                        return;
                    }
                    Err(e) => {
                        // Could not publish: also drop the mint and retry
                        // the whole election — but no sooner than
                        // ROOM_WRITE_RETRY (pin deviation #12, D13).
                        traffic.room_write_failed = Some(Instant::now());
                        let _ = event_tx.send(NodeEvent::Log {
                            message: format!("room register: {e}"),
                        });
                        rooms.reset();
                        return;
                    }
                }
                let st = rooms.state().expect("hosted");
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("founding room, epoch {}", st.crypto.epoch),
                });
            } else {
                *left -= 1;
                let _ = event_tx.send(NodeEvent::JoinStatus {
                    status: "searching".into(),
                });
            }
        }
        Err(e) => {
            traffic.room_read_failed = Some(Instant::now());
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("room lookup: {e}"),
            });
        }
    }
}

/// Attempt a relay reservation with `relay_id` reachable at `base` (no /p2p suffix).
fn try_reserve(
    swarm: &mut Swarm<Behaviour>,
    relay_candidates: &mut HashMap<PeerId, Multiaddr>,
    circuit_addrs: &mut Vec<Multiaddr>,
    relay_id: PeerId,
    base: Multiaddr,
) {
    let circuit = base
        .clone()
        .with(Protocol::P2p(relay_id))
        .with(Protocol::P2pCircuit);
    // circuit_addrs doubles as the "attempted" set: a second listen_on for
    // the same circuit aborts the first reservation's in-flight request.
    if circuit_addrs_contain(circuit_addrs, &circuit) {
        return;
    }
    circuit_addrs.push(circuit.clone());
    relay_candidates.insert(relay_id, base);
    if let Err(e) = swarm.listen_on(circuit.clone()) {
        eprintln!("[onlyhumans] relay reservation not started: {e}");
    }
}

/// Pin deviation #10 (DeepMulti, ADR-019): how many of a looked-up peer's
/// published addresses are dialled at once. DeepMulti's hub takes 128
/// addresses in a record (the source's took 16: a node behind chains of
/// relays was refused, and its record lapsed). A node looks a peer up to
/// answer that peer's mail, so a stranger's record would turn one mail into
/// a fan-out over every address in it; the first 32 are dialled — twice what
/// the source's hub took in a record.
const MAX_DIALS_PER_LOOKUP: usize = 32;

/// The addresses to dial for `pid` from its published record: the ones that
/// parse, a bare circuit address completed with the peer, and at most
/// [`MAX_DIALS_PER_LOOKUP`] of them.
fn dial_addresses(addrs: &[String], pid: PeerId) -> Vec<Multiaddr> {
    addrs
        .iter()
        .filter_map(|a| a.parse::<Multiaddr>().ok())
        .map(|mut ma| {
            // A peer's published circuit address is
            // .../p2p/<relay>/p2p-circuit; dialing THEM through it
            // requires appending /p2p/<target>.
            if ma.iter().last() == Some(Protocol::P2pCircuit) {
                ma = ma.with(Protocol::P2p(pid));
            }
            ma
        })
        .take(MAX_DIALS_PER_LOOKUP)
        .collect()
}

/// Look `pid` up on the hub and dial the addresses of its record — THE
/// place a peer is looked up to be dialled, so every rule about such
/// lookups is kept here, for every caller alike.
async fn dial_peer(
    swarm: &mut Swarm<Behaviour>,
    hub: &HubClient,
    identity: &Identity,
    pid: PeerId,
    cfg: &NodeConfig,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
    traffic: &mut HubTraffic,
) {
    if swarm.is_connected(&pid) {
        return;
    }
    // Pin deviation #12 (D6): a mail-only peer is never dialed — nor
    // looked up to be: it publishes no address.
    if is_mail_only(cfg, &pid) {
        return;
    }
    // Pin deviation #12: ONE attempt per tick per peer, for every caller
    // alike — a second, a moment after the first, cannot learn what the
    // first did not (its dial is still under way), and costs a lookup.
    if traffic.dialed.contains(&pid) {
        return;
    }
    traffic.dialed.push(pid);
    if !cfg.offline {
        let tried = traffic.dials.entry(pid).or_default();
        // Pin deviation #12 (D13): a lookup that FAILED is not repeated
        // before LOOKUP_RETRY, whoever asks — while the hub is down the
        // dials alone were a request every tick.
        if !may_retry(tried.failed, LOOKUP_RETRY) {
            return;
        }
        tried.at = Some(Instant::now());
        match hub.lookup(&pid.to_string()).await {
            Ok(Some(reg)) => {
                // Pin deviation #10: the first [`MAX_DIALS_PER_LOOKUP`] of them.
                for ma in dial_addresses(&reg.addrs, pid) {
                    let _ = swarm.dial(ma);
                }
                tried.failed = None;
                // signature already verified inside lookup
                let _ = identity;
            }
            Ok(None) => tried.failed = None,
            Err(_) => tried.failed = Some(Instant::now()),
        }
    }
    let _ = event_tx;
}

#[allow(clippy::too_many_arguments)]
fn handle_swarm_event(
    swarm: &mut Swarm<Behaviour>,
    rooms: &mut Rooms,
    ev: SwarmEvent<BehaviourEvent>,
    store: &std::sync::Mutex<Store>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    connected: &mut HashMap<PeerId, bool>,
    relay_candidates: &mut HashMap<PeerId, Multiaddr>,
    circuit_addrs: &mut Vec<Multiaddr>,
    dials: &mut HashMap<PeerId, DialTry>,
    relay_enabled: bool,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    match ev {
        SwarmEvent::NewListenAddr { address, .. } => {
            if address.iter().any(|p| matches!(p, Protocol::P2pCircuit)) {
                eprintln!("[onlyhumans] circuit listener up: {address}");
            }
            let _ = event_tx.send(NodeEvent::Listening {
                addr: address.to_string(),
            });
        }
        SwarmEvent::ConnectionEstablished {
            peer_id, endpoint, ..
        } => {
            tracing::info!("connection established: {peer_id} via {endpoint:?}");
            connected.insert(peer_id, true);
            // Pin deviation #12 (D5): a peer that is connected owes no dial.
            // Its clock starts afresh, so the first lookup after it drops
            // is immediate.
            dials.remove(&peer_id);
            let _ = event_tx.send(NodeEvent::ConnectionStateChanged {
                peer: peer_id.to_string(),
                connected: true,
            });
            flush_outbox(swarm, outbox, inflight, peer_id);
        }
        SwarmEvent::ConnectionClosed {
            peer_id,
            endpoint,
            num_established,
            cause,
            ..
        } => {
            tracing::info!(
                "connection closed: {peer_id} via {endpoint:?} (remaining {num_established}) cause {cause:?}"
            );
            // One of this peer's connections closed: the peer is connected
            // no more only when none is left — another may have taken the
            // closed one's place (a re-dial). The shell reads this event to
            // know what goes straight to a peer and what by mail (0.23.0 of
            // the app), so it must say "connected" while one remains.
            let still = num_established != 0;
            connected.insert(peer_id, still);
            let _ = event_tx.send(NodeEvent::ConnectionStateChanged {
                peer: peer_id.to_string(),
                connected: still,
            });
        }
        SwarmEvent::Behaviour(BehaviourEvent::RelayClient(
            relay::client::Event::ReservationReqAccepted { relay_peer_id, .. },
        )) => {
            // Record the full dialable circuit address for the hub.
            // circuit_addrs already contains the attempted circuit from
            // try_reserve; nothing to add — just log the confirmation.
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("relay reservation accepted via {relay_peer_id}"),
            });
        }
        SwarmEvent::Behaviour(BehaviourEvent::Relay(relay::Event::ReservationReqAccepted {
            src_peer_id,
            ..
        })) => {
            let _ = event_tx.send(NodeEvent::Log {
                message: format!("now relaying for {src_peer_id}"),
            });
        }
        SwarmEvent::Behaviour(BehaviourEvent::Relay(relay::Event::ReservationReqDenied {
            src_peer_id,
            status,
        })) => {
            eprintln!(
                "[onlyhumans] relay server: reservation DENIED from {src_peer_id}, status {status:?}"
            );
        }
        SwarmEvent::Behaviour(BehaviourEvent::Rooms(rr_ev)) => match rr_ev {
            request_response::Event::Message { peer, message, .. } => {
                match message {
                    request_response::Message::Request {
                        request, channel, ..
                    } => {
                        let events = rooms.handle(peer, request);
                        process_room_events(rooms, store, &peer, &events, event_tx);
                        for ev in events {
                            dispatch_room_event(
                                swarm, outbox, inflight, &peer, ev, false, event_tx,
                            );
                        }
                        // Always acknowledge requests.
                        let _ = swarm
                            .behaviour_mut()
                            .rooms
                            .send_response(channel, Envelope::Ack);
                    }
                    request_response::Message::Response { response, .. } => {
                        let events = rooms.handle(peer, response);
                        process_room_events(rooms, store, &peer, &events, event_tx);
                        for ev in events {
                            dispatch_room_event(
                                swarm, outbox, inflight, &peer, ev, false, event_tx,
                            );
                        }
                    }
                }
            }
            request_response::Event::OutboundFailure { peer, error, .. } => {
                // The failed request consumed its envelope when it left
                // the outbox — put the shadowed copies back so the tick
                // retries (directly, or via the site mailbox while the
                // peer is unreachable). Recipients dedupe by sequence.
                if let Some(q) = inflight.remove(&peer) {
                    requeue_inflight(outbox, peer, q);
                }
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("outbound to {peer} failed: {error}"),
                });
            }
            request_response::Event::InboundFailure { peer, error, .. } => {
                let _ = event_tx.send(NodeEvent::Log {
                    message: format!("inbound from {peer} failed: {error}"),
                });
            }
            _ => {}
        },
        SwarmEvent::Behaviour(BehaviourEvent::Identify(identify::Event::Received {
            peer_id,
            info,
            ..
        })) => {
            // Learning our own observed address is what auto-enables our
            // relay service (HOP) once we are publicly reachable — the
            // official relay-server pattern.
            let observed = info.observed_addr.clone();
            if swarm.external_addresses().all(|a| a != &observed) {
                swarm.add_external_address(observed);
            }
            // Learn addresses for future dials and relay reservations.
            for ma in info.listen_addrs {
                let usable = ma.iter().any(
                    |p| matches!(p, Protocol::Ip4(ip) if !ip.is_loopback() && !ip.is_unspecified()),
                );
                if !usable {
                    continue;
                }
                if !swarm.is_connected(&peer_id) {
                    let _ = swarm.dial(ma.clone().with(Protocol::P2p(peer_id)));
                }
                if relay_enabled {
                    try_reserve(swarm, relay_candidates, circuit_addrs, peer_id, ma);
                }
            }
        }
        _ => {}
    }
}

/// The shadow of what was sent to `peer` ([`track_inflight`]), put back the
/// way it was queued: oldest first, ahead of whatever was queued after it.
/// (Pushed back in the shadow's own order once, it went newest first.)
fn requeue_inflight(
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    peer: PeerId,
    shadow: VecDeque<Envelope>,
) {
    let o = outbox.entry(peer).or_default();
    for env in shadow.into_iter().rev() {
        o.push_front(env);
    }
}

/// Persist the room (key/epoch/host/role) so it survives restarts.
fn persist_room(rooms: &Rooms, store: &std::sync::Mutex<Store>) {
    let Some(st) = rooms.state() else { return };
    let _ = store.lock().unwrap().upsert_conversation(
        rooms.room_hex(),
        &st.host.to_string(),
        st.role == crate::rooms::Role::Host,
        st.crypto.room_key(),
        st.crypto.epoch,
    );
}

/// Side effects of a batch of room events: persist state transitions and
/// keep the member list mirrored into contacts (so names apply).
fn process_room_events(
    rooms: &mut Rooms,
    store: &std::sync::Mutex<Store>,
    _from: &libp2p::PeerId,
    events: &[RoomEvent],
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    for ev in events {
        match ev {
            RoomEvent::RoomReady { .. } | RoomEvent::Rotated { .. } => persist_room(rooms, store),
            RoomEvent::MessagesCleared { room_id_hex } => {
                let _ = store.lock().unwrap().clear_messages(room_id_hex);
            }
            RoomEvent::Message {
                room_id_hex,
                sender,
                body,
                epoch,
            } => {
                // Persist inbound history in the core (UI-independent);
                // DMs are memory-only by design.
                if room_id_hex == rooms.room_hex() {
                    let outgoing = sender == rooms.my_id();
                    let text = String::from_utf8_lossy(body).into_owned();
                    let _ = store.lock().unwrap().append_message(
                        room_id_hex,
                        sender,
                        &text,
                        *epoch,
                        outgoing,
                    );
                }
            }
            RoomEvent::MembersChanged { members, .. } => {
                let s = store.lock().unwrap();
                for m in members {
                    if m.peer != rooms.my_id() {
                        let _ = s.set_shared_name(&m.peer, &m.name);
                    }
                }
            }
            _ => {}
        }
    }
    let _ = event_tx;
}

fn dispatch_room_event(
    swarm: &mut Swarm<Behaviour>,
    outbox: &mut HashMap<PeerId, VecDeque<Envelope>>,
    inflight: &mut HashMap<PeerId, VecDeque<Envelope>>,
    from: &PeerId,
    ev: RoomEvent,
    via_site: bool,
    event_tx: &mpsc::UnboundedSender<NodeEvent>,
) {
    match ev {
        RoomEvent::Send { peer, envelope } => {
            enqueue(outbox, peer, envelope);
            flush_outbox(swarm, outbox, inflight, peer);
        }
        RoomEvent::RoomReady {
            room_id_hex,
            host,
            role,
            epoch,
        } => {
            let _ = event_tx.send(NodeEvent::RoomReady {
                room: room_id_hex,
                peer: host.to_string(),
                we_are_host: role == crate::rooms::Role::Host,
                epoch,
            });
        }
        RoomEvent::Message {
            room_id_hex,
            sender,
            body,
            epoch,
        } => {
            let _ = event_tx.send(NodeEvent::Message {
                room: room_id_hex,
                sender,
                body: String::from_utf8_lossy(&body).into_owned(),
                epoch,
                via_site,
            });
        }
        RoomEvent::MembersChanged {
            room_id_hex,
            members,
        } => {
            let _ = event_tx.send(NodeEvent::MembersChanged {
                room: room_id_hex,
                members,
            });
        }
        RoomEvent::MessagesCleared { room_id_hex } => {
            let _ = event_tx.send(NodeEvent::MessagesCleared { room: room_id_hex });
        }
        RoomEvent::Rotated {
            room_id_hex,
            new_epoch,
        } => {
            let _ = event_tx.send(NodeEvent::Rotated {
                room: room_id_hex,
                new_epoch,
            });
        }
        RoomEvent::ProtocolError { context } => {
            let _ = event_tx.send(NodeEvent::Log { message: context });
        }
        RoomEvent::Sealed => {
            let _ = event_tx.send(NodeEvent::JoinStatus {
                status: "sealed".into(),
            });
        }
    }
    let _ = from;
    let _ = (swarm, outbox);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The UI switches on `kind` with camelCase fields (the wire-format
    /// contract); assert the exact JSON shape every consumer sees.
    #[test]
    fn presence_event_serializes_camel_case() {
        let ev = NodeEvent::Presence {
            linked: true,
            online: 3,
        };
        let j = serde_json::to_string(&ev).unwrap();
        assert_eq!(j, r#"{"kind":"presence","linked":true,"online":3}"#);
    }

    /// Pin deviation #9: the Join is sent again soon while the host refuses
    /// it — but not on every tick, not for ever, and not when it was not refused.
    #[test]
    fn a_refused_join_is_due_again_soon_and_a_lost_one_after_the_cadence() {
        let host = PeerId::random();
        let other = PeerId::random();
        let now = std::time::Instant::now();
        let ago = |secs: u64| now - Duration::from_secs(secs);
        // Never sent, or sent to another host: due at once.
        assert!(join_due(None, host, 0, now));
        assert!(join_due(Some((other, ago(1))), host, 0, now));
        // Not refused: the usual cadence.
        assert!(!join_due(Some((host, ago(119))), host, 0, now));
        assert!(join_due(Some((host, ago(121))), host, 0, now));
        // Refused: due again after five seconds, from the first refusal on.
        assert!(!join_due(Some((host, ago(1))), host, 1, now));
        assert!(join_due(Some((host, ago(6))), host, 1, now));
        assert!(join_due(Some((host, ago(6))), host, JOIN_FAST_TRIES, now));
        // Over the cap: the usual cadence again.
        assert!(!join_due(
            Some((host, ago(6))),
            host,
            JOIN_FAST_TRIES + 1,
            now
        ));
        assert!(join_due(
            Some((host, ago(121))),
            host,
            JOIN_FAST_TRIES + 1,
            now
        ));
    }

    /// Pin deviation #12: a room line, a key rotation and a clear are
    /// mailed to every seated member the DM gate admits, and to none it
    /// refuses — though the refused one keeps its seat, which is the
    /// reconcile's to take, and is mailed again the moment the gate admits
    /// it. With no gate, as in the source: everyone but this node.
    #[test]
    fn nothing_of_the_room_is_mailed_to_a_member_the_gate_refuses() {
        use std::sync::{Arc, Mutex};
        fn sorted(peers: &[PeerId]) -> Vec<String> {
            let mut ids: Vec<String> = peers.iter().map(|peer| peer.to_string()).collect();
            ids.sort();
            ids
        }
        let mut host = Rooms::new([11u8; 32], PeerId::random().to_string(), "host".into());
        host.become_host(None, 1);
        let me: PeerId = host.my_id().parse().expect("a peer id");
        let mut members: Vec<Rooms> = ["one", "two"]
            .map(|name| Rooms::new([11u8; 32], PeerId::random().to_string(), name.to_owned()))
            .into_iter()
            .collect();
        let ids: Vec<PeerId> = members
            .iter()
            .map(|member| member.my_id().parse().expect("a peer id"))
            .collect();
        for (member, guest) in members.iter_mut().zip(&ids) {
            let join = member.join_envelope();
            let seated = |list: &[crate::rooms::MemberInfo]| {
                list.iter().any(|seated| seated.peer == guest.to_string())
            };
            assert!(
                host.handle(*guest, join)
                    .iter()
                    .any(|event| matches!(event, RoomEvent::MembersChanged { members, .. } if seated(members))),
                "seated at the host"
            );
        }
        // No gate — the source's rule: everyone but this node.
        assert_eq!(sorted(&mailed_members(&host, &me)), sorted(&ids));
        // A gate admitting one of them: the other is mailed nothing — and
        // keeps its seat, which a reconcile takes as before.
        let admitted: Arc<Mutex<Vec<PeerId>>> = Default::default();
        let gate_of = admitted.clone();
        host.set_dm_gate(Some(Arc::new(move |peer: &str| {
            gate_of
                .lock()
                .unwrap()
                .iter()
                .any(|allowed| allowed.to_string() == peer)
        })));
        admitted.lock().unwrap().push(ids[0]);
        assert_eq!(
            sorted(&mailed_members(&host, &me)),
            sorted(&ids[..1]),
            "the refused member is mailed nothing"
        );
        assert_eq!(host.members().len(), 3, "and keeps its seat");
        assert_eq!(
            sorted(&host.unadmitted_members()),
            sorted(&ids[1..]),
            "the reconcile's to put out, as before"
        );
        // Admitted again: mailed again — the gate is asked anew each time.
        admitted.lock().unwrap().push(ids[1]);
        assert_eq!(sorted(&mailed_members(&host, &me)), sorted(&ids));
        // Put out: not mailed, as an eviction always left it.
        host.evict(ids[1]);
        assert_eq!(sorted(&mailed_members(&host, &me)), sorted(&ids[..1]));
    }

    /// Pin deviation #10: a looked-up record is dialled at its first 32
    /// addresses, not all 128; a bare circuit address is completed with the
    /// peer; what does not parse is skipped.
    #[test]
    fn a_lookup_is_dialled_at_its_first_thirty_two_addresses() {
        let peer = PeerId::random();
        let relay = PeerId::random().to_string();
        let mut addrs: Vec<String> = (0..40)
            .map(|i| format!("/ip4/1.2.3.{i}/udp/4001/quic-v1/p2p/{relay}/p2p-circuit"))
            .collect();
        addrs.push("not an address".to_owned());
        let dialed = dial_addresses(&addrs, peer);
        assert_eq!(dialed.len(), MAX_DIALS_PER_LOOKUP);
        assert_eq!(dialed[0].iter().last(), Some(Protocol::P2p(peer)));
        assert_eq!(
            dialed[0].to_string(),
            format!("/ip4/1.2.3.0/udp/4001/quic-v1/p2p/{relay}/p2p-circuit/p2p/{peer}")
        );
        assert_eq!(
            dialed[MAX_DIALS_PER_LOOKUP - 1].to_string(),
            format!(
                "/ip4/1.2.3.{}/udp/4001/quic-v1/p2p/{relay}/p2p-circuit/p2p/{peer}",
                MAX_DIALS_PER_LOOKUP - 1
            )
        );
        // A short record is dialled whole; junk is skipped.
        let two = dial_addresses(
            &[
                "/ip4/10.0.0.1/udp/4001/quic-v1".to_owned(),
                "junk".to_owned(),
            ],
            peer,
        );
        assert_eq!(two.len(), 1);
        assert_eq!(two[0].to_string(), "/ip4/10.0.0.1/udp/4001/quic-v1");
    }

    /// The moment `secs` before a test's "now" — the tests below decide at
    /// one instant, with remembered instants around it.
    fn secs_ago(secs: u64) -> Instant {
        Instant::now()
            .checked_sub(Duration::from_secs(secs))
            .expect("the clock has been running this long")
    }

    /// Pin deviation #12 (D1): a drain is due five seconds after the last
    /// one while a listed browser is around, sixty otherwise — which is
    /// also what a FAILED drain gets, the run loop holding `fast` back.
    #[test]
    fn a_drain_is_due_every_five_seconds_around_a_browser_and_sixty_otherwise() {
        // Never drained: due now, whatever the cadence.
        assert!(drain_due(true, None));
        assert!(drain_due(false, None));
        // A browser around: one tick's worth, no sooner.
        assert!(!drain_due(true, Some(secs_ago(4))));
        assert!(drain_due(true, Some(secs_ago(5))));
        // Nobody around — or the last one failed: the source's minute.
        assert!(!drain_due(false, Some(secs_ago(59))));
        assert!(drain_due(false, Some(secs_ago(60))));
        assert_eq!(MAIL_FAST, Duration::from_secs(5));
        assert_eq!(MAIL_SLOW, Duration::from_secs(60));
    }

    /// Pin deviation #12 (D5): a member nobody is waiting for is looked
    /// up at once, and then once a minute.
    #[test]
    fn an_idle_member_is_looked_up_at_once_and_then_once_a_minute() {
        assert!(dial_due(None), "a new member, or one that just dropped");
        assert!(!dial_due(Some(secs_ago(59))));
        assert!(dial_due(Some(secs_ago(60))));
        assert_eq!(DIAL_IDLE, Duration::from_secs(60));
    }

    /// Pin deviation #12 (D5b, D6): a mail-only peer is never dialled; one
    /// the shell knows is off is not dialled while nothing is queued for
    /// it, and is while something is; whoever else follows the idle rule.
    #[test]
    fn a_peer_known_to_be_off_is_not_dialled_until_something_is_queued_for_it() {
        let just = Some(secs_ago(1));
        let ago = Some(secs_ago(60));
        // A mail-only peer: never, whatever is queued for it.
        for (online, queued) in [
            (None, false),
            (Some(true), false),
            (Some(false), false),
            (None, true),
            (Some(false), true),
        ] {
            assert!(
                !dial_wanted(true, online, queued, ago),
                "mail-only, {online:?}, queued {queued}"
            );
        }
        // The shell does not know, or says on: the idle rule — at once the
        // first time, then once a minute.
        for online in [None, Some(true)] {
            assert!(dial_wanted(false, online, false, None));
            assert!(!dial_wanted(false, online, false, just));
            assert!(dial_wanted(false, online, false, ago));
        }
        // The shell says off, and nothing is queued: not at all — neither
        // at once nor at the minute. A computer that is off costs nothing.
        assert!(!dial_wanted(false, Some(false), false, None));
        assert!(!dial_wanted(false, Some(false), false, ago));
        // Something queued: every tick, whatever the shell knows.
        for online in [None, Some(true), Some(false)] {
            for since in [None, just, ago] {
                assert!(dial_wanted(false, online, true, since), "{online:?}");
            }
        }
    }

    /// Pin deviation #12 (D15, D15b): the registration cycle is four
    /// minutes, a seated guest reads the room record every two; a cycle
    /// that failed comes back after the failed call's wait, inside the
    /// five minutes the hub keeps what the last good cycle wrote.
    #[test]
    fn the_hub_is_refreshed_every_four_minutes_and_sooner_after_a_failure() {
        assert_eq!(HUB_REFRESH, Duration::from_secs(240));
        assert_eq!(GUEST_CHECK, Duration::from_secs(120));
        assert_eq!(next_cycle_period(false, false), HUB_REFRESH);
        // A failed registration: half a minute, as by the starting path.
        assert_eq!(next_cycle_period(true, false), REGISTER_RETRY);
        assert_eq!(next_cycle_period(true, true), REGISTER_RETRY);
        // A failed room-record write alone: its minute.
        assert_eq!(next_cycle_period(false, true), ROOM_WRITE_RETRY);
        // The hub keeps a registration — and a room's record — for five
        // minutes. The retry lands inside that; a whole cycle would not.
        let kept = Duration::from_secs(300);
        assert!(HUB_REFRESH + REGISTER_RETRY < kept);
        assert!(HUB_REFRESH + HUB_REFRESH > kept);
    }

    /// Pin deviation #12 (D13): a hub call that failed is not made again
    /// before its wait is over — and one that never failed is.
    #[test]
    fn a_failed_hub_call_is_left_alone_for_its_wait() {
        assert!(may_retry(None, LOOKUP_RETRY));
        assert!(!may_retry(Some(secs_ago(29)), LOOKUP_RETRY));
        assert!(may_retry(Some(secs_ago(30)), LOOKUP_RETRY));
        assert!(!may_retry(Some(secs_ago(30)), ROOM_WRITE_RETRY));
        assert!(may_retry(Some(secs_ago(60)), ROOM_WRITE_RETRY));
        assert_eq!(LOOKUP_RETRY, Duration::from_secs(30));
        assert_eq!(ROOM_READ_RETRY, Duration::from_secs(30));
        assert_eq!(ROOM_WRITE_RETRY, Duration::from_secs(60));
    }

    /// Pin deviation #12 (D13): a registration asks at the tick's pace
    /// five times; from the sixth attempt on it waits half a minute.
    #[test]
    fn a_registration_asks_fast_five_times_and_then_waits_half_a_minute() {
        for failures in 0..REGISTER_FAST_TRIES {
            assert!(
                register_due(failures, Some(secs_ago(1))),
                "{failures} failed: still the fast pace"
            );
        }
        // Five have failed in a row: no sooner than thirty seconds later.
        assert!(!register_due(REGISTER_FAST_TRIES, Some(secs_ago(29))));
        assert!(register_due(REGISTER_FAST_TRIES, Some(secs_ago(30))));
        // And for as long as it keeps failing.
        assert!(!register_due(500, Some(secs_ago(29))));
        assert!(register_due(500, Some(secs_ago(31))));
        assert_eq!(REGISTER_FAST_TRIES, 5);
        assert_eq!(REGISTER_RETRY, Duration::from_secs(30));
    }

    /// Pin deviation #12 (D13c): a mailbox push that failed waits thirty
    /// seconds, sixty from the third in a row; one the hub merely refused
    /// waits for what the hub asked, if anything; a success clears it all.
    #[test]
    fn a_failed_push_waits_and_a_refused_one_waits_only_for_what_was_asked() {
        let now = secs_ago(0);
        // Nothing stands in the way.
        assert!(push_due(None, now));
        // 429 without Retry-After: the very next tick.
        let bare = Some(PushWait::throttled(None, now));
        assert!(push_due(bare.as_ref(), now));
        // 429 with Retry-After of ten seconds: no sooner.
        let asked = Some(PushWait::throttled(Some(10_000), now));
        assert!(!push_due(asked.as_ref(), now + Duration::from_secs(9)));
        assert!(push_due(asked.as_ref(), now + Duration::from_secs(10)));
        // A failure: thirty seconds — the first two times …
        let first = Some(PushWait::failed(None, now));
        assert!(!push_due(first.as_ref(), now + Duration::from_secs(29)));
        assert!(push_due(first.as_ref(), now + Duration::from_secs(30)));
        let second = Some(PushWait::failed(first.as_ref(), now));
        assert!(!push_due(second.as_ref(), now + Duration::from_secs(29)));
        assert!(push_due(second.as_ref(), now + Duration::from_secs(30)));
        // … and sixty from the third on.
        let third = Some(PushWait::failed(second.as_ref(), now));
        assert!(!push_due(third.as_ref(), now + Duration::from_secs(59)));
        assert!(push_due(third.as_ref(), now + Duration::from_secs(60)));
        let tenth = Some(PushWait::failed(
            Some(&PushWait::Failed {
                failures: 9,
                at: now,
            }),
            now,
        ));
        assert!(!push_due(tenth.as_ref(), now + Duration::from_secs(59)));
        // A refusal between two failures breaks the row, as a success
        // clears it all (nothing is remembered then).
        assert!(
            matches!(
                PushWait::failed(Some(&PushWait::Throttled { not_before: None }), now),
                PushWait::Failed { failures: 1, .. }
            ),
            "a refusal is not a failure in a row"
        );
        assert!(push_due(None, now));
        assert_eq!(PUSH_RETRY, Duration::from_secs(30));
        assert_eq!(PUSH_RETRY_SLOW_AFTER, 3);
        assert_eq!(PUSH_RETRY_SLOW, Duration::from_secs(60));
    }

    /// A cheap stand-in envelope for the handoff's queues.
    fn queued(room: &str) -> Envelope {
        Envelope::Leave {
            room_id_hex: room.to_owned(),
        }
    }

    /// Pin deviation #12 (D6): a mail-only peer's queue goes to the site
    /// the very tick it was queued in; anyone else's waits the source's two
    /// ticks without a connection, and a peer that connects sends nothing
    /// by mail.
    #[test]
    fn a_mail_only_peer_is_handed_its_mail_at_once_and_anyone_else_waits_two_ticks() {
        let only = PeerId::random();
        let far = PeerId::random();
        let near = PeerId::random();
        let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
        for (peer, room) in [(only, "a"), (far, "b"), (near, "c")] {
            enqueue(&mut outbox, peer, queued(room));
        }
        // An old wait of the peer that is connected now.
        let mut mail_wait: HashMap<PeerId, u32> = HashMap::from([(near, 1)]);
        let mut batch = Vec::new();
        // Tick one.
        hand_off(
            only,
            Reach::MailOnly,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        hand_off(
            far,
            Reach::Unreached,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        hand_off(
            near,
            Reach::Connected,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert_eq!(batch.len(), 1, "only the mail-only peer's goes now");
        assert_eq!(batch[0].0, only);
        assert!(outbox[&only].is_empty());
        assert_eq!(outbox[&far].len(), 1);
        assert_eq!(mail_wait.get(&far), Some(&1));
        assert_eq!(
            mail_wait.get(&near),
            None,
            "connected: its wait is forgotten"
        );
        // Tick two: still no connection — now the rest goes.
        let mut batch = Vec::new();
        hand_off(
            far,
            Reach::Unreached,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert_eq!(batch.len(), 1);
        assert_eq!(batch[0].0, far);
        assert!(outbox[&far].is_empty());
        // What is queued for a peer that connects — however long it
        // waited — goes down the wire, not by mail: its first envelope was
        // never mailed in tick one, and this one is not either.
        enqueue(&mut outbox, near, queued("c"));
        mail_wait.insert(near, 1);
        let mut batch = Vec::new();
        hand_off(
            near,
            Reach::Connected,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert!(batch.is_empty());
        assert_eq!(outbox[&near].len(), 2);
        assert_eq!(mail_wait.get(&near), None);
    }

    /// The hub caps a push at sixteen items: a longer queue is handed over
    /// sixteen at a time, the rest next tick.
    #[test]
    fn a_handoff_takes_sixteen_envelopes_at_a_time() {
        let only = PeerId::random();
        let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
        for n in 0..20 {
            enqueue(&mut outbox, only, queued(&n.to_string()));
        }
        let mut mail_wait = HashMap::new();
        let mut batch = Vec::new();
        hand_off(
            only,
            Reach::MailOnly,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert_eq!(batch.len(), MAIL_BATCH_MAX);
        assert_eq!(
            outbox[&only].len(),
            20 - MAIL_BATCH_MAX,
            "left for the next tick"
        );
        // Order is kept: the oldest go first.
        match &batch[0].1 {
            Envelope::Leave { room_id_hex } => assert_eq!(room_id_hex, "0"),
            other => panic!("a Leave, got {other:?}"),
        }
    }

    /// A queue's envelopes, in their order, each by the name it was queued
    /// under.
    fn order_of(q: &VecDeque<Envelope>) -> Vec<String> {
        q.iter()
            .map(|env| match env {
                Envelope::Leave { room_id_hex } => room_id_hex.clone(),
                other => panic!("a Leave, got {other:?}"),
            })
            .collect()
    }

    /// `0..n`, as text.
    fn counted(n: u64) -> Vec<String> {
        (0..n).map(|k| k.to_string()).collect()
    }

    /// A push that did not go through puts its batch back WHERE IT WAS: a
    /// twenty-deep queue hands its oldest sixteen over, and is the same
    /// twenty afterwards — oldest first, not the sixteen behind the four
    /// that stayed.
    #[test]
    fn a_push_that_did_not_go_through_leaves_the_queue_in_its_order() {
        let only = PeerId::random();
        let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
        for n in 0..20 {
            enqueue(&mut outbox, only, queued(&n.to_string()));
        }
        let mut mail_wait = HashMap::new();
        let mut batch = Vec::new();
        hand_off(
            only,
            Reach::MailOnly,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert_eq!(batch.len(), MAIL_BATCH_MAX);
        assert_eq!(order_of(&outbox[&only]), ["16", "17", "18", "19"]);
        let (tx, _rx) = mpsc::unbounded_channel();
        requeue_front(&mut outbox, batch, &tx);
        assert_eq!(order_of(&outbox[&only]), counted(20));
    }

    /// A direct send that failed puts the shadow of what was sent back the
    /// same way: what was queued after it stays behind it. A twenty-deep
    /// queue flushed whole, four queued while it was out, and the twenty put
    /// back — the same twenty-four, oldest first.
    #[test]
    fn a_failed_send_puts_what_it_took_back_in_its_order() {
        let only = PeerId::random();
        let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
        let mut inflight = HashMap::new();
        for n in 0..20 {
            enqueue(&mut outbox, only, queued(&n.to_string()));
        }
        // What flush_outbox does for a connected peer, the swarm left out:
        // the queue goes into the shadow, oldest first.
        while let Some(env) = outbox.get_mut(&only).unwrap().pop_front() {
            track_inflight(&mut inflight, only, env.clone());
        }
        for n in 20..24 {
            enqueue(&mut outbox, only, queued(&n.to_string()));
        }
        let shadow = inflight.remove(&only).expect("the shadow");
        requeue_inflight(&mut outbox, only, shadow);
        assert_eq!(order_of(&outbox[&only]), counted(24));
    }

    /// The queues stay bounded by a put-back too: the longest a queue can be
    /// (65 — `enqueue` looks before it pushes), handed over and put back,
    /// loses its newest envelope — the oldest are the ones waited for — the
    /// rest in order; and that is said once.
    #[test]
    fn a_put_back_keeps_the_queue_bounded_and_says_what_went() {
        let only = PeerId::random();
        let mut outbox: HashMap<PeerId, VecDeque<Envelope>> = HashMap::new();
        for n in 0..65 {
            enqueue(&mut outbox, only, queued(&n.to_string()));
        }
        assert_eq!(outbox[&only].len(), 65, "the most a queue can be");
        let mut mail_wait = HashMap::new();
        let mut batch = Vec::new();
        hand_off(
            only,
            Reach::MailOnly,
            &mut outbox,
            &mut mail_wait,
            &mut batch,
        );
        assert_eq!(batch.len(), MAIL_BATCH_MAX);
        let (tx, mut rx) = mpsc::unbounded_channel();
        requeue_front(&mut outbox, batch, &tx);
        assert_eq!(
            order_of(&outbox[&only]),
            counted(64),
            "the newest went, the rest in their order"
        );
        let said = rx.try_recv().expect("what the bound took is said");
        assert!(
            matches!(
                &said,
                NodeEvent::Log { message }
                    if message.contains("1 newest envelope(s) dropped from")
                        && message.contains(&only.to_string())
            ),
            "{said:?}"
        );
        assert!(rx.try_recv().is_err(), "said once");
    }
}
