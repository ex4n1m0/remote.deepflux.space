# ADR-027 — The Commander's direct path: same network, hole punching and IPv6, with the relay kept as the fallback

Status: **Phase 0 (the trial) run 2026-12-22/23, its record below; the
owner ruled "do the recommended" (route B) and Phase 1 is BUILT, twice
reviewed and RELEASED as part of 0.19.0 (2026-12-26) — the release
record is the last section.** Extends ADR-025 (the Commander and its
relay).

## The owner's words (2026-12-22)

> "why can't the commander send file via p2p protocols ?"

> "what p2p protocols we could add (not replace) for file sharing"

> "anyway make the plan for 1, 2 and 3 for commander first … the rest we
> can see later"

So: the relay stays, as the one path that is guaranteed to connect
(ADR-025: "0.17.0 always goes through the relay (one path, guaranteed). A
direct fast path for computers that can reach each other is the same
protocol over a direct stream, and is left for later."). This record is
that "later". The three ways of finding a direct route are the first three
of the eight options put to the owner that day; port mapping, a libp2p
relay, WebRTC, iroh and an overlay network were looked at and are left for
later.

## What exists today (read in the code, 2026-12-22)

- **The Commander's sealing does not care how its bytes travel.** A
  message is written to any `Write` and read from any `Read`
  (`commander/seal.rs`, `send` and `receive_message`); only `commander/relay.rs`
  is bound to HTTPS.
- **The app already contains a QUIC stack.** The chat node brings in
  libp2p 0.57.1 with `libp2p-quic` 0.14.0 (which is `quinn` 0.11.12),
  `libp2p-relay` 0.22.0, `libp2p-dcutr` 0.15.0 and `libp2p-identify`
  0.48.0 (`Cargo.lock`).
- **The chat node already listens and already publishes its address.**
  Its default configuration listens on QUIC and TCP (`NodeConfig::default`,
  `listen_quic: Some(0)`, `listen_tcp: Some(0)`), and it registers its
  local address at the account server's hub (`register_with_hub`).
- **…but its hole punching never runs.** libp2p's hole punching starts
  over a relay connection ("The protocol starts with the completion of a
  relay connection from A to B", the DCUtR specification), and no relay is
  configured for Deeparzak's chat node — so across the internet the chat
  falls back to the account server's mailbox (ADR-025, "The transfer
  path").
- **The Commander opens no port on any computer.** Both computers connect
  out to the relay; `commander/` has no listener outside its own tests.
- **The app's HTTP client sends a whole request before it reads any
  answer** (ADR-025), which is why the relay client is one long download
  stream plus short uploads. A direct QUIC stream has no such limit.
- **The relay VM already runs three services**: the Commander's byte relay
  (`deeparzak-relay`, since 2026-12-21), the older libp2p circuit relay of
  the MSP swarm (UDP 4001, the same libp2p 0.57 generation, with the MSP
  tickets' admission), and the staging tracker, behind one Caddy.

## What it is

A copy starts through the relay exactly as today, so it always starts at
once. While it runs, the two computers look for a direct route; when one
is found the rest of the copy goes over it. When none is found, or a
direct route dies, the copy goes on through the relay as it does today.
Nothing else changes: the sealing, the handshake, the journal and the
resume, the verbs and the window's Commander are the same.

The job's row says which way a copy goes: **direct**, or **through the
relay**.

### The three ways a direct route is found

1. **Same network.** Each computer lists its own addresses on every real
   network adapter it has (Ethernet, Wi-Fi, and any virtual private
   network adapter, so two computers that share one also find each other
   over it). The two computers swap their lists over the relay connection
   they already hold — sealed and authenticated, like everything on it —
   and each dials the other's address.
2. **Hole punching.** Each computer also asks the relay VM what it looks
   like from outside (its public address and port), swaps that the same
   way, and both send to each other at an agreed moment.
3. **IPv6.** A computer that has an IPv6 address from its provider needs
   no punching: that address is simply one more in the list of (1).

In all three, **both computers send first**. Windows' firewall lets
outgoing traffic through and keeps track of it, so the answer to a packet
the app sent is let in, while traffic nobody asked for is blocked. So no
port has to be opened on any computer and no firewall rule is added.
(That is the documented behaviour of the firewall, not something measured
on the owner's machines — the verification below measures it.)

### Where it plugs in

- `commander/seal.rs` and `commander/service.rs` do not change: the
  handshake and the verbs run over the direct stream as they run over the
  relay's.
- `commander/relay.rs` gains a second way to carry a connection: today
  `Link` is the relay session (one download stream, sequenced uploads);
  a direct connection is one QUIC stream, read and written both ways, with
  none of the batching the HTTP client forces.
- `commander/engine.rs` does not change: a job only sees the verbs.
- **The negotiation rides the relay connection.** One new sealed control
  message on each side: a proposal (a nonce and a list of candidate
  addresses), its answer (the other computer's list), and a notice when
  the direct stream is up. A computer that does not know the message — a
  Deeparzak from before this — answers nothing, and the copy stays on the
  relay: **old apps keep working, with nothing to configure.**
- **Identity is the same on both paths.** The direct stream runs the same
  Noise handshake with the same account-server tickets as the relay's, so
  each side checks the other's key against a ticket the account server
  signed. No new trust is asked of anyone, and the relay VM still sees
  only ciphertext.

### The VM's one new duty

A tiny reply to "what do I look like to you?", over UDP, so a computer
learns its outside address for (2). It answers only a computer that
presents a valid ticket — so it cannot be used as an open address probe by
anyone else — with a few bytes, and it is rate-limited like the rest of
the relay. It is added to the existing relay service and deployed before
the app release; an app that finds it missing simply never punches.

## The choice inside it: which code does the hole punching

Three routes reach the same behaviour; the trial below decides.

| Route | New in the app | New on the VM | Main risk |
| --- | --- | --- | --- |
| A. Written in the app, on the QUIC it already has | nothing | the address reply | we own the timing details of hole punching |
| B. libp2p's own hole punching, already in the app | nothing | a libp2p relay that admits Deeparzak machines | ties files to the chat's stack; admission work |
| C. iroh | a second QUIC implementation | iroh's relay as the meeting point | two QUIC stacks in one app |

What was checked on 2026-12-22:

- **iroh is stable:** 1.7.0, published 2026-12-10, "p2p quic connections
  dialed by public key". Its documentation says "roughly 9 out of 10
  network configurations allow a direct connection", that it
  "automatically falls back to routing traffic through the relay server"
  when traversal fails, and that the result "is deterministic: if it works
  between two devices once, it will continue to work as long as their
  networking setup stays stable" — their figures, not measurements on the
  owner's machines. It has an optional port-mapping component. A machine
  is known by an Ed25519 public key, as the Commander's installation keys
  are Ed25519. It brings its own QUIC implementation (`noq`, not `quinn`).
  Its relays are the meeting point for hole punching, so the VM would run
  one for Deeparzak; in this design only introductions would cross it.
  One project that self-hosted it reports that it kept asking the maker's
  public servers for addresses until a setting was changed — it would be
  configured to use only ours.
- **Tailscale, who built this for their own network, estimate** "a direct
  connection over 90% of the time, and your relays guarantee some
  connectivity all the time", and note that "home routers tend to be easy
  NATs, and hard NATs tend to be office routers or cloud NAT gateways".

**My lean, for what it is worth:** away from A. The difficulty of hole
punching is in timing details that libraries have already solved. The
trial decides between B and C on evidence; A stays the fallback route if
both libraries disappoint.

## Goals and non-goals

Goals:

- A copy never waits for a direct route: it starts on the relay at once.
- A direct route, when found, carries the rest of the copy at the speed of
  the two connections, with no traffic on the VM.
- No port opened on any computer; no firewall rule; no router setting.
- Old apps unaffected; a copy between a new and an old app is exactly
  today's.
- The relay remains the one guaranteed path, and every failure of the
  direct path lands there silently.

Non-goals (left for later, each with its reason):

- Replacing the relay — the owner's "not replace".
- Port mapping (UPnP, NAT-PMP, PCP): it changes the person's router; the
  owner's call.
- A libp2p relay for Deeparzak machines (route B needs one; it would also
  lift the chat off the mailbox — a separate decision).
- The chat's own transport.
- One file to several computers at once.
- WebRTC, iroh's blob protocol, an overlay network.

## Trust

Everything in ADR-025's "Trust" stands: whoever holds the account password
has every computer's files, and the direct path adds no reach. What is new
on each computer is a **listening UDP socket**. It answers only a QUIC
handshake whose key matches an account-server ticket, for the same
account; it is rate-limited per address; it holds at most one direct
connection per computer of the account; and QUIC's own address validation
stops it from being used to amplify traffic at a third party.

**The one residual this design accepts:** a computer of the account can
propose candidate addresses, and this computer then sends QUIC packets to
them — so a hostile machine of the account could make it send small
packets to an address of its choosing. Bounded: at most eight candidates
per proposal, at most one proposal per computer per minute, and only over
a connection whose ticket already proved the same account. The same
machine can already read and write this computer's disk (ADR-025).

Peers learn each other's local and public addresses. They are one owner's
machines. The VM learns nothing it did not: it sees who talks to whom, as
today, and fewer bytes when direct works.

## Verification — planned

Nothing of this is verified; all of it will be.

1. **Unit tests** (pure): the address list of a computer; the proposal
   and its answer; the state machine relay → direct → relay; every bound
   above; a refusal for a proposal from a computer of another account.
2. **Loopback, two app instances and the real relay service**, as
   ADR-025 was tested: a copy that moves to a direct stream and one that
   never finds one; a direct stream that dies mid-file resumes through the
   relay from its journal; an old app (a build without the message) copies
   as today.
3. **The owner's two machines — the test the relay path itself never
   had.** (a) On one network: direct, and a measured speed against the
   relay's. (b) On two networks (one of them a phone hotspot, if
   possible): direct or relay, recorded either way. (c) A 100 MB file and
   a 1 GB file each way. (d) Both computers left on for an hour with no
   transfer, then one: the direct route is found again or the copy goes on
   through the relay. (e) A laptop that changes networks mid-copy.
4. **Mutation checks:** remove the ticket check on the address reply and
   a test fails; break the fallback and a test fails; send nine candidates
   and a test fails.
5. **Reviews:** one correctness and one security review of the whole
   change before any release (the ADR-025 practice), each finding checked
   against the code before it is fixed.
6. **The window** in both themes: the job row's word for direct and for
   the relay.

## Risks

- **Hole punching fails on some networks by nature** — office gateways,
  some providers, mobile hotspots, networks that block UDP. Expected, and
  the reason the relay stays: such a copy is today's copy.
- **A route that is found once is not found forever.** A laptop that
  moves to another network loses its direct stream; the job falls back
  and asks again.
- **Two ways to carry bytes** are more to test and to secure than one,
  and the direct one only ever runs on real networks — hence (3).
- **The VM's new duty** is small, but it is a change to a production
  service: it goes out before the app, as an addition, with the relay's
  own tests extended.

## Order of work

- **Phase 0 — the trial (route B against route C).** Throwaway builds on
  the owner's two machines: which one finds a direct route on one network
  and which across two; what each adds to the installer and to memory.
  A day of work, and the plan's route follows its result.
- **Phase 1 — same network and IPv6** (ways 1 and 3), the negotiation
  messages, the job's word, the relay kept. The surest gain first.
- **Phase 2 — hole punching** (way 2) and the VM's address reply.
- **Later, each on its own word:** port mapping; a libp2p relay for the
  chat; the chat itself off the mailbox.

## Phase 0 — the trial, run 2026-12-22/23

Three throwaway programs outside the repos (kept in
`%TEMP%\deeparzak-direct-path-trial`): `relay-b`, a circuit relay of the
same libp2p v0.57.1 the app carries; `trial-b`, the DCUtR client (the
upstream dcutr example, pinned to the app's exact stack — libp2p 0.57.1,
relay 0.22, dcutr 0.15, quic 0.14/quinn 0.11); and `trial-c`, an iroh 1.7
echo. The owner's two machines (igor and LED) ran both client sides; the
cross-network case used a relay on the GCP VM (UDP 4002, one additive
firewall rule, removed after).

| Case | Route B (libp2p DCUtR) | Route C (iroh) |
| --- | --- | --- |
| One network (LAN) | relayed → **direct in 0.1 s** (LAN IPv4) | connect by key 0.0–0.8 s, **direct IPv6 selected** |
| Home ↔ phone hotspot | circuit in ~1 s, **punch failed both directions** (`AttemptsExceeded(3)`; relayed only) | connect by key 0.8 s, **direct IPv6 selected** (the hotspot has global IPv6) |
| Standalone size | 10.8 MB (the whole stack is already in the app) | 15.1 MB (a second QUIC stack; the installer delta not measured) |
| Memory (working set) | ~16 MB | ~27 MB |

**The finding that decides the order of work, not the route:** the phone
network is a **symmetric NAT** — the relay saw LED at `113.52.78.124:50763`
while its punch socket mapped to `:51063`, a different port per
destination — so IPv4 hole punching is impossible there for ANY library
(the DCUtR specification itself names symmetric NATs as its limit). The
direct paths that actually worked, on both routes, were **way 1 (same
network)** and **way 3 (IPv6)** — the phone carrier hands out global IPv6,
and the home network has it too. Phase 1 (same network + IPv6 address
exchange) is therefore the sure gain for either route, and Phase 2
(punching) can only help the endpoint-preserving NATs (two different home
networks — a case not yet tested; both machines were on one home network
for the LAN run).

**What the trial says about the route:** iroh won the cross-network case
as shipped — but by IPv6, which route B reaches too once Phase 1's address
exchange lists each machine's own addresses (the trial's B client offered
only the relay-observed IPv4 one; that was the trial's simplification,
not the design's). Route B adds nothing to the app (the stack is in the
Cargo.lock already); route C adds a second QUIC implementation, its relay
and discovery machinery, and its own service on the VM. My lean stands:
route B, Phases 1 then 2, the relay kept as the guaranteed fallback —
which the symmetric-NAT case needs whatever the route. The decision is
the owner's (decision 1).

Also measured: the stock relay's circuit cap (128 KiB / 120 s — a
rendezvous only; a production relay configures its own), and — beside
this trial, on the same night — the first observed end-to-end **update
relaunch** (igor's 0.17.3 → 0.18.0: install scheduled, start,
administrator rights given in 3 s, confirmed — `updates.log`), the
long-standing open question of ADR-025/026.

## Decisions that are the owner's

1. The route, after Phase 0 (B, C, or A).
2. Whether a direct route is tried without asking: the plan has it on by
   default, with no setting. A switch ("Try a direct connection") is one
   small addition, if the owner wants one.
3. The VM's address reply: a change to a production service, so it waits
   for the owner's word.
4. Whether the chat gets the direct path too, and with it larger chat
   lines — a separate decision, after this one.

## Not verified

Phase 0 answered: whether a direct route is found on the owner's own
networks (yes — one network, and across networks over IPv6; the phone
hotspot's symmetric NAT is un-punchable on any route), what route B adds
to the app (nothing — its stack is already in the Cargo.lock), and the
working-set cost of each (~16 MB against ~27 MB; route C's installer
delta was not measured).

Still open: the speed of a direct copy against a relayed one; how long an
idle direct stream survives on a home router; hole punching between two
DIFFERENT home networks (both endpoint-preserving, the case DCUtR exists
for — both machines were on one home network for the LAN run, and the
cross-network run used the hotspot's symmetric NAT); the firewall
behaviour with the app's own signed socket (the trial's unsigned exes
traversed Windows Firewall on both machines — outbound always, inbound
on the private network to the LAN relay); and — as ADR-025 still records
— the relay path itself between two real machines in different places
was measured by nobody but the owner, in ordinary use.

## Phase 1 — the release record (0.19.0, 2026-12-26)

Built per the owner's "do the recommended" (route B, Phase 1 first), on
`commander/direct.rs` and around it: a QUIC endpoint (quinn 0.11, one
socket per family — Windows forces post-bind `IPV6_V6ONLY`) whose
identity is the SAME Noise_XX handshake bound to the exact bytes of both
machines' 144-byte tickets as the relay's connection (`relay::prologue`),
negotiated by a `direct_proposal` op over the relay's sealed channel
(asked again every 60 s while no direct line lives; the tie-break — the
lexicographically lower installation id dials — means a copy started only
from the higher side waits for the other's first call), per call
relay→direct→relay, the window told per job (`via`), candidates offered =
own global IPv6 first, then unique-local, then private IPv4, capped at 8
and deduplicated; an offered list is trimmed by the same rule before any
dial. Two independent reviews (correctness + security), their findings
fixed: the door verifies the caller's ticket BEFORE ours crosses (the
account server's signature names this account to whoever reads it), no
ticket is cached (asked fresh per connection, so a machine that changed
accounts is refused at once and sign-out cuts the path as it cuts the
relay), the listener answers at most 8 unanswered connections, the relay
never waits on the direct (a link that fails stops the direct and the
asking starts both again), and a stopped endpoint's door refuses at
once. Gates on the final tree: rust fmt/clippy clean, 674 tests 0
failed; window typecheck/eslint clean, 385 tests 0 failed — all run by
the integrator, logs in `gate-logs/`.

Not verified, as ever: anything live between two of the owner's real
machines — the owner's own two-computer test after the release. Phase 2
(hole punching, the VM's address reply) waits for the owner's word, as do
the ADR's open decisions 2–4.
