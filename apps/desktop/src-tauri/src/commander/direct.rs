//! The direct path between two computers of one account (ADR-027,
//! Phase 1): a QUIC connection over the same network or IPv6, dialled
//! after the two computers swapped their addresses over the relay's
//! sealed channel. The relay stays the path that always works: every
//! failure here — nothing dialled, a connection that died, a computer
//! too old to know the proposal — lands there silently.
//!
//! **THE QUIC LAYER'S TLS IS TRANSPORT SEALING ONLY, NEVER IDENTITY.**
//! The certificate a listener shows is a throwaway this process made the
//! moment it started, and a dialer accepts any certificate at all,
//! because the identity is the Noise handshake of [`super::seal`] plus
//! the account server's tickets, exactly as over the relay: the same
//! prologue ([`super::relay::prologue`], the two tickets, the caller's
//! first), the same check of the other side's static key against the
//! public key in the ticket the account server signed for it. Nothing
//! here trusts the QUIC handshake for anything but carrying bytes.

use super::relay::{
    self, Peer, RemoteActive, Resolve, ServiceFor, SessionEnded, TICKET_LEN, Ticket,
};
use super::seal::Sealed;
use super::wire::Rpc;
use std::collections::HashMap;
use std::io::{self, Read, Write};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::runtime::Runtime;
use tokio::time::timeout;

/// What both ends of the QUIC layer speak (and the throwaway certificate
/// is made out to): one more thing a connection that is not a Deeparzak
/// direct path will not say.
const ALPN: &str = "deeparzak-direct";
/// The most addresses one computer offers the other: a proposal is small
/// by design, and a hostile computer of the account cannot make this one
/// send packets to a list of its choosing beyond this bound (ADR-027,
/// "Trust"). The file service checks a proposal against the same bound,
/// so one number rules both ends.
pub(crate) const DIRECT_ADDR_CAP: usize = 8;
/// How long one candidate address is given to answer a dial. Same-network
/// and IPv6 paths answer in a fraction of this; a black-holed address is
/// skipped without eating the whole attempt.
const CONNECT_EACH: Duration = Duration::from_secs(3);
/// How long the whole dial may take, whatever the number of candidates.
const CONNECT_ALL: Duration = Duration::from_secs(10);
/// The sealed handshake is given this long on either side, for the
/// relay's own reason: a caller that stops halfway must not leave a
/// thread waiting for good.
const HANDSHAKE_WAIT: Duration = Duration::from_secs(30);
/// How long a dialer is given to present its ticket once connected.
const CALLER_WAIT: Duration = Duration::from_secs(10);
/// The listener's wait between looks at `stop`, so a stopping Direct is
/// seen without a connection arriving.
const ACCEPT_POLL: Duration = Duration::from_millis(500);
/// The most connections the listener answers at once — its unanswered
/// ones, from the first packet to the moment a connection is answered or
/// refused (ADR-027, "Trust": the listener is rate-limited per address).
/// Beyond this a connection is dropped at once, and its dialer falls
/// back to the relay.
const ANSWER_AT_MOST: usize = 8;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// What the direct path needs from the app — the same sources the relay's
/// [`super::relay::LinkOptions`] uses, so both paths answer the same
/// tickets, the same Settings switch and the same file service.
pub struct DirectOptions {
    pub keys: Vec<(u8, [u8; 32])>,
    pub identity: relay::Identity,
    /// A fresh ticket from the account server (the relay's origin in the
    /// pair is the relay's business, not this path's).
    pub ticket: Arc<dyn Fn() -> Result<(String, Ticket), String> + Send + Sync>,
    pub resolve: Resolve,
    pub handler: ServiceFor,
    /// Whether a computer may use this one's files now (the Settings
    /// switch, asked when a direct connection is offered — the same
    /// switch the relay's incoming calls obey).
    pub accepts: Arc<dyn Fn(&Peer) -> bool + Send + Sync>,
    /// Another computer started using this one's files over a direct
    /// connection (and stopped: `None`) — the same sign the relay's
    /// connections drive (ADR-025).
    pub remote_active: RemoteActive,
    /// A direct session ended, with what it did — the same audit line
    /// the relay's connections give (ADR-025).
    pub session_ended: SessionEnded,
    /// Whether this computer is signed in to an account: the direct path
    /// follows the account session exactly as the relay's does — signed
    /// out, no call is taken (the door, and every call a live connection
    /// carries), because no ticket of this account can be had to check a
    /// caller against.
    pub signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
}

/// The direct path's process-wide endpoint: one QUIC listener for this
/// computer, and the direct connections it holds, one per computer of the
/// account. The app holds one beside its relay [`super::relay::Link`] for
/// as long as the Commander lives.
pub struct Direct {
    /// quinn is async and the app is threaded: this runtime drives it,
    /// and the sealed channel and the Rpc read and write through it a
    /// call at a time.
    runtime: Arc<Runtime>,
    /// IPv6, and IPv4 below: a socket (and a port) per family. The design
    /// wanted one dual-stack socket first, but making one needs
    /// IPV6_V6ONLY set before the bind, which std cannot do on Windows
    /// (measured: once std's bind has happened the option answers
    /// WSAEINVAL), so the design's own fallback — two sockets, each
    /// candidate carrying the port that serves its family — is the
    /// standing shape. `v6` is absent where the machine's stack offers no
    /// IPv6 socket at all; `v4` where it offers no IPv4 one.
    v6: Option<quinn::Endpoint>,
    v4: Option<quinn::Endpoint>,
    options: Arc<DirectOptions>,
    /// The listener's unanswered connections at once, at most
    /// [`ANSWER_AT_MOST`].
    answering: Mutex<usize>,
    /// The live connection to each computer dialled or answered: one per
    /// computer, a new live one replacing what died.
    direct: Mutex<HashMap<[u8; 32], Arc<Rpc>>>,
    keep: AtomicBool,
}

impl Direct {
    /// Starts the endpoint: binds the sockets, makes the throwaway
    /// certificate, and begins answering what other computers dial. Fails
    /// where no socket can be bound or no ticket of this account can be
    /// had — the relay path carries on regardless; this is only the fast
    /// path.
    pub fn start(options: DirectOptions) -> Result<Arc<Self>, String> {
        let options = Arc::new(options);
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|why| format!("The direct path's threads could not be started: {why}"))?,
        );
        // A ticket of our own can be had before anything listens: a
        // computer that is not signed in should not listen at all (the
        // asking starts again with the next attempt). None is kept —
        // every connection asks for its own ticket, so the account
        // spoken for is the one held NOW, and a computer that changed
        // accounts refuses the old one's callers at once.
        (options.ticket)().map_err(|why| format!("The direct path has no ticket yet: {why}"))?;
        let (v6, v4) = Self::bind(&runtime)?;
        let me = Arc::new(Self {
            runtime,
            v6,
            v4,
            options,
            answering: Mutex::new(0),
            direct: Mutex::new(HashMap::new()),
            keep: AtomicBool::new(true),
        });
        for endpoint in [&me.v6, &me.v4].into_iter().flatten() {
            Self::listen(&me, endpoint);
        }
        Ok(me)
    }

    /// Binds the sockets and makes the endpoints (a family each — see the
    /// field's doc for why not one dual-stack socket).
    fn bind(
        runtime: &Arc<Runtime>,
    ) -> Result<(Option<quinn::Endpoint>, Option<quinn::Endpoint>), String> {
        let made = |bind: &str| -> Result<quinn::Endpoint, String> {
            let socket = std::net::UdpSocket::bind(bind).map_err(|why| {
                format!("The direct path's socket on {bind} could not be bound: {why}")
            })?;
            // quinn wraps the socket onto the runtime, so the endpoint is
            // asked for inside it.
            runtime.block_on(async {
                let mut endpoint = quinn::Endpoint::new(
                    quinn::EndpointConfig::default(),
                    Some(server_config()?),
                    socket,
                    Arc::new(quinn::TokioRuntime),
                )
                .map_err(|why| format!("The direct path's endpoint could not be made: {why}"))?;
                endpoint.set_default_client_config(client_config()?);
                Ok(endpoint)
            })
        };
        // A machine with no IPv6 socket at all still gets its IPv4 one,
        // and the other way around.
        let v6 = made("[::]:0");
        let v4 = made("0.0.0.0:0");
        match (v6, v4) {
            (v6, Ok(v4)) => Ok((v6.ok(), Some(v4))),
            (Ok(v6), Err(_)) => Ok((Some(v6), None)),
            (Err(why), Err(_)) => Err(why),
        }
    }

    /// Serves what other computers dial at one socket: one thread for the
    /// socket, one for each connection.
    fn listen(me: &Arc<Self>, endpoint: &quinn::Endpoint) {
        let (me, endpoint) = (Arc::clone(me), endpoint.clone());
        std::thread::spawn(move || {
            while me.keep.load(Ordering::SeqCst) {
                // The timeout is made inside the runtime's context (its
                // clock is the runtime's); the accept is bounded so a
                // stopping Direct is seen without a connection arriving.
                let incoming = match me
                    .runtime
                    .block_on(async { timeout(ACCEPT_POLL, endpoint.accept()).await })
                {
                    Ok(Some(incoming)) => incoming,
                    // The socket is gone: nothing more can arrive on it.
                    Ok(None) => break,
                    Err(_) => continue,
                };
                let connection = match me.runtime.block_on(async { incoming.await }) {
                    Ok(connection) => connection,
                    Err(_) => continue,
                };
                let me = Arc::clone(&me);
                std::thread::spawn(move || me.answer(connection));
            }
        });
    }

    /// One dialled connection. The caller's ticket is checked at the door
    /// exactly as the relay checks an offer — the account server's
    /// signature, not run out, this account, another computer — then the
    /// Settings switch, and only then is our own ticket sent back and
    /// the sealed handshake run: a caller that cannot prove a computer
    /// of this account is told nothing (ours names this account to
    /// whoever reads it) and gets a closed connection, whose dialer then
    /// stays on the relay. The door takes at most [`ANSWER_AT_MOST`]
    /// connections at once; a connection that is answered is served for
    /// as long as its caller keeps it, with the same sign and the same
    /// audit line the relay's connections give.
    fn answer(&self, connection: quinn::Connection) {
        // The account session guards the door, as it guards the relay's,
        // and a stopped endpoint takes no call either: the door refuses
        // at once, before anything of ours crosses, while its listeners
        // wind down on their own and the sockets go with the endpoint.
        if !(self.options.signed_in)() || !self.keep.load(Ordering::SeqCst) {
            shut(&connection);
            return;
        }
        // One place among the listener's unanswered connections, given up
        // once this one is answered or refused: beyond the cap the
        // connection is dropped at once, and its dialer falls back to the
        // relay.
        {
            let mut held = lock(&self.answering);
            if *held >= ANSWER_AT_MOST {
                shut(&connection);
                return;
            }
            *held += 1;
        }
        let _place = Answering(self);
        // The caller's ticket first, bounded: a dialer that stops halfway
        // must not leave a thread waiting for good (the relay answers the
        // same with its handshake deadline).
        let (theirs, recv, send) = match self.runtime.block_on(async {
            timeout(CALLER_WAIT, async {
                // quinn hands the writing half first.
                let (send, mut recv) = connection
                    .accept_bi()
                    .await
                    .map_err(|why| why.to_string())?;
                let mut bytes = [0u8; TICKET_LEN];
                recv.read_exact(&mut bytes)
                    .await
                    .map_err(|_| "The caller did not present its ticket".to_owned())?;
                Ok::<_, String>((bytes, recv, send))
            })
            .await
        }) {
            Ok(Ok(made)) => made,
            Ok(Err(_)) | Err(_) => {
                shut(&connection);
                return;
            }
        };
        // The door, in the order that hands an unproven caller the least:
        // the shape and the account server's signature first — nothing of
        // ours has crossed yet — then this computer's own ticket, asked
        // for fresh (none is kept, so the account spoken for is the one
        // held now), then the account itself and this computer's own key.
        let theirs = match Ticket::from_bytes(&theirs)
            .ok()
            .filter(|ticket| ticket.verify(&self.options.keys, super::now_ms()).is_ok())
        {
            Some(ticket) => ticket,
            None => {
                shut(&connection);
                return;
            }
        };
        let mine = match (self.options.ticket)() {
            Ok((_, ticket)) if ticket.expires_ms > super::now_ms() => ticket,
            _ => {
                shut(&connection);
                return;
            }
        };
        if theirs.account != mine.account || theirs.install_id() == mine.install_id() {
            shut(&connection);
            return;
        }
        let peer = self.peer_of(theirs.install_id());
        if !(self.options.accepts)(&peer) {
            // The Settings switch is off: the connection is closed, the
            // dialer's handshake fails, and it stays on the relay —
            // nothing is said.
            shut(&connection);
            return;
        }
        let expect = match super::seal::expected_static(&theirs.public_key) {
            Ok(expect) => expect,
            Err(_) => {
                shut(&connection);
                return;
            }
        };
        // Ours crosses only now that the caller has proved itself. The
        // handshake binds to the exact bytes of BOTH tickets (the relay's
        // frames carry each side's the same way), and only this side
        // knows the one it will use.
        let send = match self.runtime.block_on(async {
            timeout(CALLER_WAIT, async move {
                let mut send = send;
                send.write_all(mine.bytes())
                    .await
                    .map_err(|why| why.to_string())?;
                Ok::<_, String>(send)
            })
            .await
        }) {
            Ok(Ok(send)) => send,
            Ok(Err(_)) | Err(_) => {
                shut(&connection);
                return;
            }
        };
        let (static_key, prologue) = (
            self.options.identity.static_key,
            relay::prologue(&theirs, &mine),
        );
        // The handshake runs on a thread of its own so it can be bounded.
        let (done, answered) = mpsc::channel();
        let runtime = Arc::clone(&self.runtime);
        std::thread::spawn(move || {
            let (mut reader, mut writer) = (
                RecvHalf {
                    runtime: Arc::clone(&runtime),
                    stream: recv,
                },
                SendHalf {
                    runtime,
                    stream: send,
                },
            );
            let sealed =
                Sealed::responder(&mut reader, &mut writer, &static_key, &expect, &prologue);
            let _ = done.send(sealed.map(|sealed| (sealed, reader, writer)));
        });
        let (sealed, reader, writer) = match answered.recv_timeout(HANDSHAKE_WAIT) {
            Ok(Ok(made)) => made,
            // It had the account server's ticket and could not prove the
            // key the ticket names, or stopped halfway: the connection is
            // ended here, which ends the thread's reads too.
            Ok(Err(_)) | Err(_) => {
                shut(&connection);
                return;
            }
        };
        let service = (self.options.handler)(&peer);
        let rpc = Rpc::start(
            Arc::new(sealed),
            Box::new(reader),
            Box::new(writer),
            service.clone(),
        );
        let kept = self.hold(theirs.install_id(), Arc::clone(&rpc));
        if !Arc::ptr_eq(&kept, &rpc) {
            // A live connection to this computer was already kept, and
            // this one is closed (`hold` did it): it never served, so it
            // says nothing — no sign, no audit line.
            return;
        }
        // Answered: the listener's place goes back, and the connection is
        // watched to its end beyond it.
        drop(_place);
        (self.options.remote_active)(Some(&peer));
        while rpc.is_live() {
            std::thread::sleep(Duration::from_millis(250));
        }
        rpc.close();
        (self.options.remote_active)(None);
        let (read, received, changed) = service.tally();
        (self.options.session_ended)(
            &peer,
            &format!("{read} files read, {received} received, {changed} changes"),
        );
    }

    /// This computer's installation id, for the direct path's tie-break
    /// (the lower id dials).
    pub fn install_id(&self) -> [u8; 32] {
        self.options.identity.install_id()
    }

    /// Names a computer the way the relay does (the account directory's
    /// machine key and label), for the file service and the Settings
    /// switch.
    fn peer_of(&self, install_id: [u8; 32]) -> Peer {
        let (machine, label) = (self.options.resolve)(&relay::b58_encode(&install_id))
            .map(|(machine, label)| (Some(machine), label))
            .unwrap_or_default();
        Peer {
            install_id,
            machine,
            label: label.filter(|label| !label.trim().is_empty()),
        }
    }

    /// Keeps the connection in the map: one per computer. A live one is
    /// kept and the incoming one is closed (one owner per connection); a
    /// dead one is replaced.
    fn hold(&self, target: [u8; 32], rpc: Arc<Rpc>) -> Arc<Rpc> {
        let mut held = lock(&self.direct);
        match held.get(&target).filter(|old| old.is_live()) {
            Some(live) => {
                rpc.close();
                Arc::clone(live)
            }
            None => {
                held.insert(target, Arc::clone(&rpc));
                rpc
            }
        }
    }

    /// The live direct connection to one computer, if there is one.
    pub fn rpc_of(&self, target: [u8; 32]) -> Option<Arc<Rpc>> {
        lock(&self.direct)
            .get(&target)
            .cloned()
            .filter(|rpc| rpc.is_live())
    }

    /// This machine's candidate list, offered to another computer over
    /// the relay's sealed channel: the adapter addresses it could be
    /// dialled on ([`candidates`]'s rules), each with the port that
    /// serves its family.
    pub fn addresses(&self) -> Vec<SocketAddr> {
        let ips: Vec<IpAddr> = if_addrs::get_if_addrs()
            .map(|list| list.iter().map(|one| one.ip()).collect())
            .unwrap_or_default();
        candidates(
            &ips,
            self.v6.as_ref().and_then(port_of),
            self.v4.as_ref().and_then(port_of),
        )
    }

    /// Dials one computer of this account at the addresses it offered:
    /// the first that answers carries the connection. Both tickets cross
    /// the stream first (each side checks the other's at the door, the
    /// handshake binds to the exact bytes of both), then the sealed
    /// handshake over the same stream, then the calls — the connection is
    /// kept for every later call to that computer, and when it dies the
    /// relay serves again, as ever.
    pub fn connect(&self, theirs: &Ticket, candidates: &[SocketAddr]) -> Result<Arc<Rpc>, String> {
        // A fresh ticket for the dial, none kept (the same rule as the
        // listener's door: the account spoken for is the one held now,
        // so a computer that changed accounts dials — and answers —
        // under its new name only). A dial is rare enough that the
        // asking is cheap.
        let mine = (self.options.ticket)()
            .map(|(_, ticket)| ticket)
            .map_err(|why| format!("This computer has no ticket for the direct path yet: {why}"))?;
        // A list from another account is never dialled. The negotiation
        // that brought it ran over a connection that had proved the same
        // account, but the check is cheap and the account is the one
        // thing that makes the addresses ours to dial.
        if theirs.account != mine.account {
            return Err("That computer is not in this account".to_owned());
        }
        // The account is the whole of the pre-check (as designed): the
        // freshness and the signature of the ticket that the connection
        // will actually use are checked when it crosses the stream below.
        // The ticket here is the one the relay connection proved, and a
        // stale one must not keep a live path from being dialled.
        let peer = self.peer_of(theirs.install_id());
        let static_key = self.options.identity.static_key;
        let deadline = Instant::now() + CONNECT_ALL;
        let mut why = "no address was offered".to_owned();
        for at in candidates {
            if Instant::now() > deadline {
                why = "the whole attempt ran out of time".to_owned();
                break;
            }
            // The socket that serves the address's family; without one the
            // candidate is not this machine's to reach.
            let endpoint = match at {
                SocketAddr::V4(_) => self.v4.as_ref(),
                SocketAddr::V6(_) => self.v6.as_ref(),
            };
            let Some(endpoint) = endpoint else {
                why = format!("this computer has no socket for {at}");
                continue;
            };
            // Both tickets cross before the handshake: ours out, the other
            // computer's back. The handshake binds to the exact bytes of
            // both, and the ticket the other side currently holds is
            // knowable only from the other side.
            let opened = self.runtime.block_on(async {
                timeout(CONNECT_EACH, async {
                    let connection = endpoint
                        .connect(*at, ALPN)
                        .map_err(|why| why.to_string())?
                        .await
                        .map_err(|why| why.to_string())?;
                    // quinn hands the writing half first; ours crosses it.
                    let (mut send, mut recv) =
                        connection.open_bi().await.map_err(|why| why.to_string())?;
                    send.write_all(mine.bytes())
                        .await
                        .map_err(|why| why.to_string())?;
                    let mut answered = [0u8; TICKET_LEN];
                    recv.read_exact(&mut answered)
                        .await
                        .map_err(|_| "The computer did not present its ticket".to_owned())?;
                    Ok((connection, recv, send, answered))
                })
                .await
            });
            let (connection, recv, send, answered) = match opened {
                Ok(Ok(opened)) => opened,
                Ok(Err(said)) => {
                    why = said;
                    continue;
                }
                Err(_) => {
                    why = format!("{at} did not answer in time");
                    continue;
                }
            };
            // The same door the listener keeps, on the ticket that crossed:
            // the account server's, this account, the very computer the
            // candidates belong to (another computer of the account
            // answering at that address would not do).
            let answered = match Ticket::from_bytes(&answered)
                .ok()
                .filter(|ticket| ticket.verify(&self.options.keys, super::now_ms()).is_ok())
            {
                Some(ticket) => ticket,
                None => {
                    why = format!("{at} answered with a ticket this app does not take");
                    connection.close(quinn::VarInt::from_u32(0), b"");
                    continue;
                }
            };
            if answered.account != mine.account || answered.install_id() != theirs.install_id() {
                why =
                    "the computer that answered is not the one the addresses belong to".to_owned();
                connection.close(quinn::VarInt::from_u32(0), b"");
                continue;
            }
            let expect = match super::seal::expected_static(&answered.public_key) {
                Ok(expect) => expect,
                Err(said) => {
                    why = said;
                    connection.close(quinn::VarInt::from_u32(0), b"");
                    continue;
                }
            };
            let prologue = relay::prologue(&mine, &answered);
            // The sealed handshake, bounded like the listener's, bound to
            // the two tickets that crossed the stream (the same prologue
            // the relay uses, so a connection that is not the one the
            // tickets name cannot finish it).
            let (done, handshook) = mpsc::channel();
            let runtime = Arc::clone(&self.runtime);
            std::thread::spawn(move || {
                let (mut reader, mut writer) = (
                    RecvHalf {
                        runtime: Arc::clone(&runtime),
                        stream: recv,
                    },
                    SendHalf {
                        runtime,
                        stream: send,
                    },
                );
                let sealed =
                    Sealed::initiator(&mut reader, &mut writer, &static_key, &expect, &prologue);
                let _ = done.send(sealed.map(|sealed| (sealed, reader, writer)));
            });
            match handshook.recv_timeout(HANDSHAKE_WAIT) {
                Ok(Ok((sealed, reader, writer))) => {
                    let rpc = Rpc::start(
                        Arc::new(sealed),
                        Box::new(reader),
                        Box::new(writer),
                        (self.options.handler)(&peer),
                    );
                    return Ok(self.hold(theirs.install_id(), rpc));
                }
                Ok(Err(said)) => {
                    why = said;
                }
                Err(_) => {
                    why = format!("{at} did not finish the handshake in time");
                }
            }
            // The candidate is done for: its connection is closed, which
            // also ends a handshake thread still reading on it.
            connection.close(quinn::VarInt::from_u32(0), b"");
        }
        Err(format!(
            "No direct connection could be made to that computer: {why}"
        ))
    }

    /// Stops answering dials: the door refuses at once, the listeners
    /// leave on their next look, and the sockets go with the endpoint
    /// when the last of it is dropped.
    pub fn stop(&self) {
        self.keep.store(false, Ordering::SeqCst);
    }
}

/// The port an endpoint bound, where it will say: its socket never
/// changes once made, and an endpoint that cannot say is skipped rather
/// than panicked over.
fn port_of(endpoint: &quinn::Endpoint) -> Option<u16> {
    endpoint.local_addr().ok().map(|at| at.port())
}

/// Ends a connection at the door: refused and unanswered connections are
/// closed explicitly (their dialer's handshake fails at once), never
/// left to quinn's idle timeout.
fn shut(connection: &quinn::Connection) {
    connection.close(quinn::VarInt::from_u32(0), b"");
}

/// One place among the listener's unanswered connections, given back
/// however the answering ends (a panicked one included: the place is the
/// one thing the next connection must be able to take).
struct Answering<'a>(&'a Direct);

impl Drop for Answering<'_> {
    fn drop(&mut self) {
        *lock(&self.0.answering) -= 1;
    }
}

/// The candidate list from a machine's adapter addresses, each paired
/// with the port that serves its family: global IPv6 first (a phone
/// network's addresses need no hole punching — Phase 0's finding), then
/// private IPv4, then the rest of the IPv4; loopback, link-local and
/// unspecified addresses are never offered, unique-local ones (fc00::/7)
/// are — a VPN's addresses work inside the VPN. The list is
/// deduplicated and capped. A pure function of the list, so the
/// filtering is tested without the live machine.
fn candidates(ips: &[IpAddr], v6: Option<u16>, v4: Option<u16>) -> Vec<SocketAddr> {
    let v4_private = |ip: &IpAddr| matches!(ip, IpAddr::V4(ip) if ip.is_private());
    let mut out: Vec<SocketAddr> = Vec::new();
    let mut offer = |at: SocketAddr| {
        if !out.contains(&at) {
            out.push(at);
        }
    };
    if let Some(port) = v6 {
        for ip in ips
            .iter()
            .filter(|ip| worth_dialling_ip(ip) && matches!(ip, IpAddr::V6(_)))
        {
            offer(SocketAddr::new(*ip, port));
        }
    }
    if let Some(port) = v4 {
        // Private IPv4 first (the same network is where a direct path is
        // surest), then whatever public IPv4 the adapter has — both
        // already limited to what is worth dialling at all.
        for ip in ips
            .iter()
            .filter(|ip| worth_dialling_ip(ip) && v4_private(ip))
        {
            offer(SocketAddr::new(*ip, port));
        }
        for ip in ips
            .iter()
            .filter(|ip| worth_dialling_ip(ip) && matches!(ip, IpAddr::V4(_)) && !v4_private(ip))
        {
            offer(SocketAddr::new(*ip, port));
        }
    }
    out.truncate(DIRECT_ADDR_CAP);
    out
}

/// Whether an address is one this machine would ever offer as a candidate
/// of its own: loopback, link-local and unspecified addresses are never
/// diallable from another computer, unique-local ones (fc00::/7) are — a
/// VPN's addresses work inside the VPN. The other side's offered list is
/// held to the same rule (a list from a hostile computer of the account
/// is trimmed to what this side would trust of its own).
pub(crate) fn worth_dialling(at: &SocketAddr) -> bool {
    worth_dialling_ip(&at.ip())
}

/// The same rule at the address level, where [`candidates`] applies it.
/// Global IPv6 is 2000::/3 — std's own "is a global address" is still
/// unstable, and the design's word for it is the range itself, so the
/// range is what is checked.
fn worth_dialling_ip(ip: &IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => !(ip.is_loopback() || ip.is_link_local() || ip.is_unspecified()),
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            (0x2000..=0x3fff).contains(&first) || ip.is_unique_local()
        }
    }
}

/// One half of a direct connection's stream, as the sealed handshake and
/// the Rpc see it: a plain std thread's read or write drives the async
/// stream a call at a time. The Rpc sends a message and waits for its
/// answer, so a block_on per call is the whole of the cost — nothing
/// rides this in a tight loop.
struct RecvHalf {
    runtime: Arc<Runtime>,
    stream: quinn::RecvStream,
}

impl Read for RecvHalf {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        if out.is_empty() {
            return Ok(0);
        }
        match self.runtime.block_on(self.stream.read(out)) {
            Ok(Some(read)) => Ok(read),
            // The stream ended: the reader above says so with a clean zero.
            Ok(None) => Ok(0),
            Err(why) => Err(io::Error::other(why.to_string())),
        }
    }
}

/// The writing half, the same way.
struct SendHalf {
    runtime: Arc<Runtime>,
    stream: quinn::SendStream,
}

impl Write for SendHalf {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.is_empty() {
            return Ok(0);
        }
        self.runtime
            .block_on(self.stream.write_all(bytes))
            .map(|()| bytes.len())
            .map_err(|why| io::Error::other(why.to_string()))
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The server half of the QUIC layer's TLS: a certificate this process
/// threw away the moment it made it. It seals the transport only — the
/// identity work is the Noise handshake over the stream this wraps.
fn server_config() -> Result<quinn::ServerConfig, String> {
    let made = rcgen::generate_simple_self_signed(vec![ALPN.to_owned()]).map_err(|why| {
        format!("The direct path's throwaway certificate could not be made: {why}")
    })?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ServerConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|why| why.to_string())?
        .with_no_client_auth()
        .with_single_cert(
            vec![made.cert.der().clone()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(made.key_pair.serialize_der().into()),
        )
        .map_err(|why| why.to_string())?;
    config.alpn_protocols = vec![ALPN.as_bytes().to_vec()];
    let quic =
        quinn::crypto::rustls::QuicServerConfig::try_from(config).map_err(|why| why.to_string())?;
    Ok(quinn::ServerConfig::with_crypto(Arc::new(quic)))
}

/// The client half: any server certificate is accepted, because the
/// identity work is the Noise handshake that follows over the same
/// stream — a certificate check here would ask the throwaway certificate
/// for a proof it was never made to carry (the module doc says so).
fn client_config() -> Result<quinn::ClientConfig, String> {
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let mut config = rustls::ClientConfig::builder_with_provider(provider)
        .with_protocol_versions(&[&rustls::version::TLS13])
        .map_err(|why| why.to_string())?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(AnyCertificate))
        .with_no_client_auth();
    config.alpn_protocols = vec![ALPN.as_bytes().to_vec()];
    let quic =
        quinn::crypto::rustls::QuicClientConfig::try_from(config).map_err(|why| why.to_string())?;
    Ok(quinn::ClientConfig::new(Arc::new(quic)))
}

/// The "any certificate" of the client half above: the certificate check
/// itself passes everything (the handshake signatures are still checked
/// by the provider's algorithms, as the rustls contract requires).
#[derive(Debug)]
struct AnyCertificate;

impl rustls::client::danger::ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _: &rustls::pki_types::CertificateDer<'_>,
        _: &[rustls::pki_types::CertificateDer<'_>],
        _: &rustls::pki_types::ServerName<'_>,
        _: &[u8],
        _: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            certificate,
            signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        certificate: &rustls::pki_types::CertificateDer<'_>,
        signature: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            certificate,
            signature,
            &rustls::crypto::ring::default_provider().signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        rustls::crypto::ring::default_provider()
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::service::FileService;
    use crate::commander::testkit::Scratch;
    use ed25519_dalek::{Signer, SigningKey};
    use serde_json::json;
    use std::net::Ipv4Addr;

    /// The account server's signing key for the tests, and the list the apps trust.
    fn keys() -> (SigningKey, Vec<(u8, [u8; 32])>) {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let mut public = [0u8; 32];
        public.copy_from_slice(&signing.verifying_key().to_bytes());
        (signing, vec![(1, public)])
    }

    /// A ticket the way the account server makes it, with `left_ms` to go.
    fn ticket_expiring_in(
        signing: &SigningKey,
        public_key: [u8; 32],
        account: [u8; 16],
        left_ms: u64,
    ) -> Ticket {
        let mut head = [0u8; 80];
        head[..4].copy_from_slice(b"DZT1");
        head[4] = 1;
        head[8..24].copy_from_slice(&account);
        head[24..56].copy_from_slice(&public_key);
        head[56..64].copy_from_slice(&((super::super::now_ms() + left_ms).to_le_bytes()));
        head[64..80].copy_from_slice(&[3u8; 16]);
        let mut bytes = head.to_vec();
        bytes.extend_from_slice(&signing.sign(&head).to_bytes());
        Ticket::from_bytes(&bytes).expect("a ticket")
    }

    /// A ticket the way the account server makes it.
    fn ticket(signing: &SigningKey, public_key: [u8; 32], account: [u8; 16]) -> Ticket {
        ticket_expiring_in(signing, public_key, account, 600_000)
    }

    /// A ticket the account server never signed: the real bytes with the
    /// signature broken.
    fn unsigned(signing: &SigningKey, public_key: [u8; 32], account: [u8; 16]) -> Ticket {
        let mut bytes = ticket(signing, public_key, account).bytes().to_vec();
        let at = bytes.len() - 3;
        bytes[at] ^= 1;
        Ticket::from_bytes(&bytes).expect("still a ticket's shape")
    }

    /// One computer's direct endpoint, as the host starts one: the same
    /// kinds of options the relay's link gets. `answers` is this
    /// computer's ticket — the tests make it the way the account server
    /// would, or badly, on purpose.
    fn computer(
        seed: u8,
        keys: Vec<(u8, [u8; 32])>,
        answers: impl Fn() -> Ticket + Send + Sync + 'static,
    ) -> Arc<Direct> {
        let identity = relay::Identity::from_seed(&[seed; 32]);
        Direct::start(DirectOptions {
            keys,
            identity: identity.clone(),
            ticket: Arc::new(move || Ok(("not the direct path's business".to_owned(), answers()))),
            resolve: Arc::new(|_: &str| None),
            handler: Arc::new(|_| FileService::new(Arc::new(|_, _| {}))),
            accepts: Arc::new(|_| true),
            remote_active: Arc::new(|_| {}),
            session_ended: Arc::new(|_, _| {}),
            signed_in: Arc::new(|| true),
        })
        .expect("the direct endpoint")
    }

    /// A candidate a computer on this same machine can dial: the
    /// listener's IPv4 port on the loopback address (its real candidates
    /// are the machine's adapters; the tests run on one machine).
    fn loopback(direct: &Direct) -> Option<SocketAddr> {
        let port = direct
            .addresses()
            .into_iter()
            .find(|at| at.is_ipv4())?
            .port();
        Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))
    }

    #[test]
    fn the_candidate_list_skips_what_is_not_diallable_and_caps_at_eight() {
        let ip = |text: &str| text.parse::<IpAddr>().expect("an address");
        let ips = [
            ip("127.0.0.1"),
            ip("169.254.1.9"),
            ip("0.0.0.0"),
            ip("192.168.1.5"),
            ip("10.0.0.7"),
            ip("8.8.8.8"),
            ip("::1"),
            ip("fe80::1"),
            ip("2600:1:2:3::4"),
            ip("fd00::5"),
            ip("192.168.1.5"),
        ];
        let list = candidates(&ips, Some(60001), Some(60002));
        // Loopback, link-local and unspecified are never offered; the
        // repeat is offered once; global IPv6 first, then unique-local,
        // then private IPv4, then the public one; each family with its
        // own port.
        assert_eq!(
            list,
            vec![
                SocketAddr::new(ip("2600:1:2:3::4"), 60001),
                SocketAddr::new(ip("fd00::5"), 60001),
                SocketAddr::new(ip("192.168.1.5"), 60002),
                SocketAddr::new(ip("10.0.0.7"), 60002),
                SocketAddr::new(ip("8.8.8.8"), 60002),
            ]
        );
        // However many adapters, no more than the cap.
        let many: Vec<IpAddr> = (0..20).map(|n| ip(&format!("192.168.{n}.1"))).collect();
        assert_eq!(candidates(&many, None, Some(7)).len(), DIRECT_ADDR_CAP);
        // A family with no socket offers nothing of its own.
        assert!(candidates(&[ip("2600:1:2:3::4")], None, Some(7)).is_empty());
        assert!(candidates(&[ip("10.0.0.7")], Some(7), None).is_empty());
    }

    #[test]
    fn a_dial_over_the_loopback_answers_ping_and_the_file_service() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let (a_identity, b_identity) = (
            relay::Identity::from_seed(&[61; 32]),
            relay::Identity::from_seed(&[62; 32]),
        );
        let a = computer(61, keys.clone(), {
            let (signing, identity) = (Arc::clone(&signing), a_identity.clone());
            move || ticket(&signing, identity.public_key, [5u8; 16])
        });
        let b = computer(62, keys, {
            let (signing, identity) = (Arc::clone(&signing), b_identity.clone());
            move || ticket(&signing, identity.public_key, [5u8; 16])
        });
        // The test dials the loopback where production dials the other
        // machine's adapter addresses; without an IPv4 candidate on this
        // machine there is nothing here to dial.
        let Some(at) = loopback(&b) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        // B's ticket as A learned it over the relay (the account server
        // made it for B's key, this account).
        let theirs = ticket(&signing, b_identity.public_key, [5u8; 16]);
        let rpc = a.connect(&theirs, &[at]).expect("the direct connection");
        rpc.call("ping", json!({}))
            .expect("a ping over the direct path");
        // The file service answers over the same connection.
        let dir = Scratch::new("direct");
        dir.write("note.txt", b"over the direct path");
        let answer = rpc
            .call("stat", json!({ "path": dir.path("note.txt") }))
            .expect("the file service over the direct path");
        assert_eq!(answer["sizeBytes"], json!(20));
        assert_eq!(answer["kind"], json!("file"));
        // The connection is kept on both sides: one per computer.
        assert!(
            a.rpc_of(theirs.install_id())
                .is_some_and(|kept| kept.is_live()),
            "the dialer kept it"
        );
        assert!(
            b.rpc_of(a_identity.install_id())
                .is_some_and(|kept| kept.is_live()),
            "the listener kept it"
        );
        a.stop();
        b.stop();
    }

    /// The listener refuses, and the dialer's handshake fails in words:
    /// a caller of another account, one whose ticket the account server
    /// did not sign, and one whose ticket ran out. None is kept.
    #[test]
    fn a_listener_refuses_tickets_that_do_not_prove_this_account() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let b = computer(72, keys.clone(), {
            let (signing, identity) = (Arc::clone(&signing), relay::Identity::from_seed(&[72; 32]));
            move || ticket(&signing, identity.public_key, [5u8; 16])
        });
        let Some(at) = loopback(&b) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let caller = relay::Identity::from_seed(&[71; 32]);
        let caller_id = caller.install_id();
        // The other account: a dialer whose own ticket is good, but of an
        // account this listener is not in (it dials because the ticket it
        // learned for B is of its own account — the hostile shape).
        let other = computer(71, keys.clone(), {
            let (signing, identity) = (Arc::clone(&signing), caller.clone());
            move || ticket(&signing, identity.public_key, [6u8; 16])
        });
        let b_of_the_other = ticket(&signing, b_identity_of(72), [6u8; 16]);
        let why = match other.connect(&b_of_the_other, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("another account is refused at the door"),
        };
        assert!(!why.is_empty(), "said in words");
        assert!(b.rpc_of(caller_id).is_none(), "nothing is kept");
        other.stop();
        // Unsigned: the signature is broken, the account server never
        // made this ticket.
        let forged = computer(71, keys.clone(), {
            let (signing, identity) = (Arc::clone(&signing), caller.clone());
            move || unsigned(&signing, identity.public_key, [5u8; 16])
        });
        let theirs = ticket(&signing, b_identity_of(72), [5u8; 16]);
        let why = match forged.connect(&theirs, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("a ticket that was not signed fails the handshake"),
        };
        assert!(why.contains("No direct connection"), "{why}");
        assert!(b.rpc_of(caller_id).is_none(), "nothing is kept");
        forged.stop();
        // Run out: the account server signed it, but its time is over.
        let late = computer(71, keys, {
            let (signing, identity) = (Arc::clone(&signing), caller);
            move || ticket_expiring_in(&signing, identity.public_key, [5u8; 16], 0)
        });
        let why = match late.connect(&theirs, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("a ticket that ran out fails the handshake"),
        };
        assert!(why.contains("No direct connection"), "{why}");
        assert!(b.rpc_of(caller_id).is_none(), "nothing is kept");
        late.stop();
        b.stop();
    }

    /// A computer that changed accounts refuses the old account's caller
    /// at once: no ticket is kept, so the door speaks for the account
    /// this computer holds NOW (a kept one would have gone on answering
    /// the old account's machines for minutes after the switch).
    #[test]
    fn a_computer_that_changed_accounts_refuses_the_old_account_s_caller_at_once() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        let switched = Arc::new(AtomicBool::new(false));
        let b = computer(92, keys.clone(), {
            let (signing, switched) = (Arc::clone(&signing), Arc::clone(&switched));
            let identity = relay::Identity::from_seed(&[92; 32]);
            move || {
                // The account server of account 5 hands out its tickets,
                // until the person signs in to account 6.
                let account = if switched.load(Ordering::SeqCst) {
                    [6u8; 16]
                } else {
                    [5u8; 16]
                };
                ticket(&signing, identity.public_key, account)
            }
        });
        let Some(at) = loopback(&b) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let theirs = ticket(&signing, b_identity_of(92), [5u8; 16]);
        let a = computer(91, keys, {
            let (signing, identity) = (Arc::clone(&signing), relay::Identity::from_seed(&[91; 32]));
            move || ticket(&signing, identity.public_key, [5u8; 16])
        });
        // Before the switch, the old account's caller is taken.
        a.connect(&theirs, &[at])
            .expect("the old account's caller, before the switch");
        // The account changes: the door refuses the old account's caller
        // at once.
        switched.store(true, Ordering::SeqCst);
        let why = match a.connect(&theirs, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("the old account's caller is refused at once"),
        };
        assert!(why.contains("No direct connection"), "{why}");
        a.stop();
        b.stop();
    }

    /// B's public key by its seed, for making its ticket in the tests.
    fn b_identity_of(seed: u8) -> [u8; 32] {
        relay::Identity::from_seed(&[seed; 32]).public_key
    }
}
