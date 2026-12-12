# ADR-006: Family circle — shared machine directory and owner-approved trust

- Status: Partially superseded by ADR-009 (2026-10-29) — §§1–2 (circle
  key, sealed directory, `/api/directory`) and the distribution addendum
  are retired along with the client; §§3–4 (pairing ceremony, pairing
  proofs) and the 2026-10-28 "Always allow is durable" addendum survive
  and become the core of ADR-009's trusted-host list
- Deciders: main session (integrator), on the user's 2026-10-26 request
  (family/friends machine directory with owner-gated connection and
  favorites), reviewed by the architecture, security, signaling, and UI
  seats before acceptance.
- Sources: `crates/protocol/src/directory.rs` (the contract),
  `services/signaling` `/api/directory`, `apps/desktop/src-tauri/src/directory.rs`
  (client composition), ADR-003 (control-plane widening precedent),
  ADR-005 §5 (the consent "remember this device" this ADR completes).

## Context

The product is used by one family and their friends. Today every machine
is an island: discovery is a 16-hex connection code read out over the
phone, favorites are a local nickname map, and ADR-003's roster is
private per account. The user asked for a centralized list: machines
appear in it on install, are searchable by nickname, any member can send
a connection request, and the machine's **owner** approves — both the
connection and the requester's ability to favorite the machine.

Two pre-existing weaknesses matter here. First, RD-023 shipped pairing
as an automatic post-consent handshake: the host stores and acks every
pairing offer unconditionally, and `auto_accept_if_paired` then grants
silent full control **on device id alone** — and device ids are
re-claimable through the documented presence-tombstone window roughly
three minutes after a machine goes offline. A directory that publishes
member device ids would turn that into a takeover primitive, so this ADR
fixes it rather than amplifying it. Second, ADR-005 §5 specified a
"remember this device" choice in the consent dialog plus revocation from
the machines list; the implementation skipped both (auto-ack, dormant
revocation commands). This ADR completes that decision.

## Decision

### 1. A circle of machines, keyed by a shared secret, listed on the control plane

Membership unit is the **machine**, not the account (family machines run
accountless via "skip for now"). A circle is a 32-byte random key; the
invite code is the key itself; `circle_id = sha256("deepflux-circle:" +
key_hex)` is the only circle identifier the server ever sees. The family
installer embeds the key at build time (`DEEPFLUX_CIRCLE_KEY`, the
`build.rs` mechanism ADR-005 uses for the agent key, with a build guard
that refuses an embedded key without an explicit family-build flag); the
public build joins by pasting the invite once in Settings, and any
member can create a fresh circle locally.

Each circle member registers exactly one sealed directory entry for its
own device id. The server is an opaque blob store plus a presence join:
it never sees nicknames, and invariant 2 is widened the same way ADR-003
and ADR-005 widened it — the control plane now also carries sealed
directory entries and circle-id hashes, never plaintext user data.

### 2. Wire surface: `POST /api/directory`, owned by `crates/protocol::directory`

Fourth service surface (signaling, account, chat, directory — see §7 on
the chat surface reconciliation). `DIRECTORY_PROTOCOL_VERSION = 1`,
action-dispatched flat snake_case JSON, 1 MiB body cap, header-only
bearer auth where the `(device, token)` pair is validated against
signaling presence exactly like `/api/chat`. Three actions:

- **put** `{device, circle_id, ciphertext_hex, nonce_hex}` — registers or
  refreshes the caller's own sealed entry. Timestamps are server-minted
  (client-supplied times are never trusted; house rule from
  `roster_put`). Storage is a single ZSET `sg1:dir:{circle_id}` of JSON
  members scored by server time, TTL 30 days, pruned on write, capped at
  128 members (`circle_full` 409; a refresh by an existing member is
  always allowed; no silent eviction).
- **list** `{device, circle_id}` — all live entries plus a server-joined
  `online` flag read from `sg1:p:{device}` presence keys in one pipeline
  (`Store.mget`, added for this purpose). Search is client-side over the
  decrypted ≤128 entries; there is deliberately no server-side search.
- **remove** `{device, circle_id}` — deletes the caller's own entry;
  idempotent.

Entry plaintext: `DirectoryEntryDoc {v:1, name (1..64 chars), joined_ms}`
sealed AES-256-GCM under the circle key with AAD
`"dir-entry:v1:{circle_id}|{device_id}"`. The machine id is **not**
inside the sealed blob — the server-attested device id is the entry's
identity, which removes the cross-member code-spoofing class entirely.
The circle key lives in the Windows Credential Manager (the
`credstore::SessionStore` seam); `circle.json` under the app data dir
holds only `circle_id` and flags. `CircleKey`'s Debug is redacted
(invariant 6 discipline).

Rate limits bound both per-device abuse (ids are free) and per-circle
aggregate abuse (keys leak): put 10/min/device + 60/min/IP + 5
new-members/day/circle; list 60/min/device + 300/min/circle; remove
10/min/device. Fixed-window buckets via the existing `rl:`/`rlt:` seam.

### 3. Trust: the owner's click is the pairing ceremony (completes ADR-005 §5)

The consent dialog gains a **"remember this machine"** checkbox and
shows the requester's directory nickname with the device code always
visible beside it (`Mom's PC · a41f…`) — nicknames are self-chosen, so
the code is the identity that cannot be impersonated within the prompt.
`EngineCmd::ConsentAccept` gains `remember: bool`:

- **remember ON** → the host acks the pending `PairOffer` and persists
  the pairing; the controller auto-saves a favorite (directory nickname,
  code as placeholder). This click is the owner approval that gates
  favoriting; directory rows offer saving only once paired.
- **remember OFF** → no ack, nothing persisted; the controller's pending
  offer expires at session end. Host silence is the refusal signal —
  no `PairNack` variant and no `WIRE_VERSION` bump: an un-acked
  controller correctly shows as untrusted (it *will* be prompted next
  time). Established pairings are never silently overwritten; re-pairing
  requires explicit removal in Trusted machines.
- Additive `FeatureFlags::PAIRING_REMEMBER = 1<<5` lets 0.5 controllers
  distinguish deliberate trust from a legacy 0.4 host's unconditional
  auto-ack (transitional residual: old hosts keep auto-acking).

The AI-session variant (`AI_SESSION`) defaults the checkbox **off** with
blunt copy — remembering means an agent can start controlling the
machine without asking.

### 4. Pairing proof: silent accept must prove the secret

`connect_request` gains an additive optional `pairing_proof_hex` =
HMAC-SHA256(pairing_secret, `"pair-proof:v1|{controller_id}|{host_id}|{session_id}"`).
Host rule: pairing exists **and** proof verifies → silent accept;
pairing exists but the proof is missing/invalid → the consent prompt
with "claimed to be a trusted machine but could not prove it" copy
(fail open to the human, never to accept); no pairing → unchanged.
Controllers send the proof whenever they hold a pairing. Old hosts
ignore the field; they remain vulnerable to the id-squat until updated,
which the rollout notes state plainly. The `record_pairing` overwrite
path is closed at the same time.

### 5. Always-ready reachability, behind explicit consent moments

When a circle is joined, the app auto-starts the engine and host
presence at launch, so family machines are reachable; "launch at Windows
login" (tauri autostart, default ON only in the family build) implies a
tray mode with close-to-tray, plus a single-instance guard. Two consent
moments keep this honest: sharing this machine in the circle is asked
once at first run/join (the toggle in Settings thereafter), and every
untrusted session still hits the consent prompt. Prompt-flood defense
lands with it: the host auto-rejects repeat requests from an unpaired
controller for 60 s after a timeout and 5 min after an explicit reject,
and the signaling send path gains fixed-window rate limits (60
envelopes/min/sender, 5 connect_request/min per sender+target) — the
M3-audit gap that until now only the account surface had closed.

*0.8.0 note (ADR-007 release):* the first-run circle notice is a
PASSIVE toast now — it self-dismisses and has no OK button (the user's
"no button presses that can be avoided" rule). Visibility stays
user-controlled from the start via Config → Circle's "Show this machine
in the circle" toggle; nothing about the consent model above changes.

### 6. Desktop composition

`node-runtime::directory_remote` (ureq, mirrors `account_remote`:
version gates both directions, typed errors, redacted logs) behind
`apps/desktop/src-tauri/src/directory.rs`, which owns the circle state,
a single-flight latest-wins 60 s list poller, the auto-`put` on engine
Online and on display-name change, and engine-off-capable commands
(`circle_status/create/join/leave/set_shared`, `directory_list`) on the
account-command pattern. The UI event is app-layer (`app://directory`),
not `engine://`. The machine rail stays one merged contact list
(`unifiedMachines` union favorites ∪ roster ∪ circle, name precedence
roster > favorite > circle > code) with client-side search; favorites
gain a local `source` field (`manual` | `directory`); the login
roster write-back becomes merge-by-code instead of wholesale replace
(today it would wipe directory favorites). The consent payload is
enriched at emit time in Rust (`requester_name`, `paired`,
`pairing_proof_ok`, `ai_session`) so a paired-and-proven reconnect
renders a passive status card, never a dialog.

### 7. Surface reconciliation

AGENTS.md's "three surfaces, all owned by `crates/protocol`" was already
stale: RD-022's chat inbox envelope (`ChatEnvelope`,
`CHAT_PROTOCOL_VERSION`) lives only in TypeScript plus a hand-copied
struct in `apps/desktop`. This ADR folds it into `crates/protocol` as
part of slice 1, making the honest count **five** wire surfaces
(signaling, wire, account, chat, directory), all protocol-owned and
golden-fixture-pinned.

## Consequences

- **Residual risks, accepted for a home deployment:** the embedded
  circle key is extractable from the installer (same class as the
  embedded agent API key — revisiting that embedding is separate work);
  a leaked circle key grants directory read (ids, nicknames, online
  patterns) and targeted requests, but with §4 in place no control;
  there is no in-app key rotation or member eviction — operational
  rotation is minting a new key/new installer (the old namespace TTLs
  out in 30 days; pairings survive and are revoked in Trusted machines);
  one circle per machine; host-id squatting against controllers (fake
  host) remains the documented pre-existing residual; legacy plaintext
  secrets (`device_token`, `pairings.json`) stay as they are — new
  secrets (the circle key) use the credential store, old ones are a
  recorded DPAPI follow-up.
- **Behavior change to RD-023:** pairing is no longer automatic; one
  consent click without "remember" grants exactly one session. Existing
  `pairings.json` entries keep working.
- The service gains one function and one Store method (`mget`, one
  pipeline); deploy is purely additive and rollback-safe (clients gate
  on 404; orphaned `sg1:dir*` keys expire within 30 days).
- Deferred: in-app rotation/eviction, multi-circle, deep-link invites,
  offline request queuing, server-side search, DPAPI migration,
  tombstone-authenticated directory writes for engine-off refresh.

## Addendum — distribution collapsed to the family build (2026-10-26)

User decision, recorded verbatim intent: *"i just want the Family
installer, we can delete the other approach from existence"* followed by
*"no, the public version is the family version."* The two-installer model
(private family exe + public keyless exe with invite pasting) is
DISCONTINUED. There is one build — the family build with the embedded
circle key — and it is the public download at remote.deepflux.space.
Everyone installs the same file and auto-joins the circle; the invite/
join-by-paste path remains in the app as an escape hatch but is no
longer the distribution story.

Accepted residuals (supersede §"Consequences" where they conflict):

- Any downloader can extract the circle key from the public artifact:
  directory read (ids, nicknames, online patterns) and auto-join are
  open to anyone who finds the site. Control remains gated per-machine
  (consent prompt; silent reconnect still requires a valid pairing
  proof), and prompt-flood defenses (host cooldowns + signaling rate
  limits) plus the 128-member directory cap bound the abuse surface.
- Rotation blast radius grows: minting a new key now means replacing
  the website's installer; existing installs keep the old key and their
  namespace TTLs out in 30 days — machines must reinstall to rejoin.
- The embedded-key extraction residual and the no-rotation/no-eviction
  items are unchanged; the "never publish the family build" rule is
  explicitly retired by this decision (the key FILE and the git repo
  stay secret; the published artifact intentionally carries the key).

Operational consequences: `scripts/build-family.sh` is THE installer
build; releases copy its artifact to `apps/landing/download/` under the
public filename and deploy the landing. Landing fineprint discloses the
auto-join and the opt-out. v0.6.0 was the first release shipped this
way (SHA-256 `96507d1a4962…`, byte-verified live).

## Addendum — the "Always allow" click is durable (2026-10-28)

Field report: a host owner clicked **Always allow this machine** and was
prompted again by the same controller later. Evidence on the reporting
host: no host-side pairing row existed at all — the ceremony had never
completed, in either direction. Root causes, all in the ceremony glue
(§3), not in the proof (§4):

1. **The click lived only in memory.** `trust.decision` was recorded at
   click time and consumed when the controller's `PairOffer` arrived —
   but the offer is a data-channel message sent once, at the
   controller's session establishment, with no retry. A session that
   ends first (short session, teardown race — the transport's send pump
   drops the in-flight message and exits on a close error) silently
   voided the click. `SessionEnded` wiped the decision. Result: prompt
   every time, exactly the reported symptom.
2. **A lost `PairAck` deadlocked re-pairing.** The host persists before
   acking; if the ack is lost, the controller stays `pending_ack`,
   re-mints a FRESH secret next session, and the host (per §3's
   "never silently overwrite" rule) refused the new secret forever —
   endless prompts until a human found Settings → Trusted machines.
3. **The host also offered pairings.** The establish handler ran
   `offer_pairing_if_new` for BOTH roles, so a host minted a pending
   pairing row toward its own controller and sent it an offer the
   controller always drops — noise in the Trusted list, and a
   cross-wiring hazard once intents (below) could accept such offers.

Amendment (accepted; supersedes the quoted §3 rules where they
conflict, same threat model):

- **Durable remember-intent.** "Always allow" is persisted at click
  time (`pairings.json` → `remembered`, one 16-hex device id per click,
  capped at 32). The pairing still records only when a `PairOffer`
  arrives — but from ANY later session the owner allowed (the intent
  outlives the session that armed it). Nothing touches the pairing
  SECRETS before the owner's explicit choice; the intent IS the choice,
  made durable. Revoked by an explicit **Decline** on the consent
  prompt or by removing the machine in Trusted machines; consumed when
  the pairing records. "Allow once" neither arms nor revokes.
- **Human-backed secret replacement.** `record_pairing` accepts a
  `human_backed` flag: an established pairing's secret may be REPLACED
  when the ceremony carries a human "Always allow" (this session's
  click or a standing intent) — closing the lost-ack/reinstall
  deadlock (one Always-click re-pairs). The silent-overwrite ban stands
  for every non-human path: a squatter's fresh secret still changes
  nothing without a human click for that exact device id in an allowed
  session.
- **Only the controller offers.** The connect command marks the
  outbound offer it owes (`TrustState::owed_pair_offer`); the establish
  handler sends it only when the established session matches — the
  host side of a session never mints or offers pairings.
- Purge fix riding along: a controller re-minting its pending offer
  refreshes `created_ms`, so the 24 h stale-pending purge measures the
  LAST offer, not the first.

No wire changes (`pairings.json` is a client-side file; the signaling
and binary surfaces are untouched — no version bumps). No UI changes:
the dialog's copy ("Always allow remembers this machine") becomes
simply true.

## Addendum — a session the assistant starts owes the pairing offer too (2026-11-28)

Found while making the test fleet list itself (owner request: every
machine should see all machines that are currently sharing; the account
directory is deferred). Only the window's connect command marked the
outbound offer it owes (`TrustState::owed_pair_offer`). The assistant's
`connect` tool and the `--mcp` bridge sent `EngineCmd::Connect` directly,
so a session they started never offered a pairing — and a pairing is only
recorded when the controller's `PairOffer` lands on a host that chose to
remember. An assistant-driven session therefore never completed a
pairing, even when the human on the other machine clicked "Always allow
this machine" (their intent stayed armed for a later window-started
session), and no such machine ever appeared in a list.

Now every connect path calls `chat::owe_pair_offer` (the window's
command, the assistant's tool, the bridge): the same flag, consumed under
the same condition (this machine is the controller of the established
session, for that peer). Nothing else moves — the host still answers an
offer only with a human "Always allow" or a standing intent, and the
host side of a session never offers.

The independent security review of that change (same day) found the flag
standing for more than it is:

- **A stale flag stood for the role.** The flag was set before the
  connect and consumed only at establishment, so a connect that was
  refused, timed out or cancelled left it behind. When the machine it
  named was next the one controlling us, the host side passed the gate,
  minted a pending row and offered toward its controller; with a
  standing intent on the other end both recorded a host-role row and
  neither re-offered — hazard 3 above, reached through the flag instead
  of the handler, and every later connect prompted with the
  "could not prove it" warning. Now the role is the node's word for the
  session: `NodeObserver::session_established` names the machine that
  established it, carried as
  `EngineEvent::SessionEstablished::we_are_controller`; the gate needs it
  (`chat::owed_offer_applies`); a flag owed to another peer is left in
  place (that connect may still be in flight); and the controller back at
  rest (`Disconnected`, where every refused, timed-out, cancelled
  or ended connect lands) drops the flag (`StateChanged`).
- **Only a locally started turn owes an offer.** A remotely-woken turn's
  `connect` still runs, but does not arm the offer — it may act on this
  machine, not leave trust behind on another (the rule behind
  `REMOTE_FORBIDDEN_TOOLS`). The host's "Always allow" then completes at
  a later locally started session.
- The bridge now gives the engine the same normalized code it keys the
  flag with.

Not changed, and recorded as known: an assistant- or bridge-started
session asks the host's human with the plain prompt (those connects send
`agent: false`; only `--mcp` advertises `AI_SESSION`).

## Addendum — the second review of the offer flag (2026-11-28)

The review of the role gate above, same day:

- **A controller's code is one spelling from the boundary on.** The
  engine normalizes the controller's device id when the consent request
  arrives (`NodeObserver::prompt_consent`), and the pairing lookup
  compares normalized codes (`chat::established_pairing`, tested). Until
  then the lookup was exact and everything after it normalized: a request
  that spelled a trusted machine's id in another case read as a
  stranger's at the lookup and as the trusted machine everywhere else — on
  a host that remembers automatically, its offer replaced the trusted
  machine's secret.
- **The flag is dropped only when the controller reaches `Disconnected`**
  (the first version also dropped it at `Idle`). A connect queued while
  the role cannot register is still owed when the watchdog drops the role
  to `Idle` and re-drives it; that connect would have established with no
  offer.
- **A pairing established by the host's ack consumes a standing "Always
  allow"** for that machine (`chat::pairing_ack`). Left armed — it is,
  when the two paired the other way round — it let a later request that
  could not prove itself replace the pairing's secret.
- **A remotely-woken turn's `connect` drops a flag left behind for the
  same machine** (`chat::drop_owed_offer`); one owed to another peer
  stays, it may belong to a connect in flight.
- **A request that is declined, times out or is cancelled no longer
  leaves the requester "online"**: the host back at rest reports what
  presence knows about it (ADR-017).

Known, and not fixed here:

- The establish event names the session's peer through the engine's one
  "current peer" slot, which an incoming request overwrites during a
  handshake; with both roles live at once, whichever session ends writes
  the other's row. The proper fix is the peer's id on the session's own
  actions (`Action::SessionEstablished` / `Action::SessionEnded`).
- A `Disconnected` change still in the event queue when the next connect
  is issued clears that connect's flag. The pairing then completes at the
  next locally started connect (the standing intent) — a delay, never an
  unwanted pairing.

## Addendum — a silent reconnect must not arm "Always allow" (2026-11-28)

Found by looking at the three test machines' saved state after the fleet
run: laptop 1 held one standing "Always allow" for a machine it was
already paired with.

Every silent accept of a PROVEN paired controller sent `remember: true`
(`chat::auto_accept_if_paired`), and the accept handler arms a standing
intent on `remember`. The comment called it moot — "the pairing already
exists, so nothing new is persisted" — but the intent is persisted, and
nothing consumes it: a paired controller offers nothing. So every silent
reconnect left one behind, for a machine that already has a pairing.

What that broke: the rule that an established pairing's secret is replaced
only by a human "Always allow" for that machine in that session. With a
standing intent armed, the offer handler takes `remember` as true when the
human clicks **Allow once** on a request that could not prove itself — so
a claimed device id, one "Allow once" on the warned prompt, replaced the
real machine's secret (and the claimant's next connect proved it).

Now the proven-paired accept sends `remember: false`. The account-scope
accept keeps `remember: true`: that machine may hold no pairing yet, and
its intent is spent when the pairing records.

Still by design, and worth knowing: a standing intent from a real "Always
allow" click whose offer never arrived can replace an established
pairing's secret on a later "Allow once" — that is the lost-ack recovery
the 2026-10-28 amendment exists for.

## Addendum — the pairing proof never verified in the real app until 2026-11-29

Found while testing the account sign-in live (ADR-019): the host logged
every account proof as "signature false", and the same defect sat under
the pairing proof. The engine's node clock counts from the node's start;
a proof's timestamp was stamped with it, and the host checks that
timestamp against the wall clock with a ten-minute window. On a real
machine a proof therefore always read as stale. By the code, a trusted
machine's reconnect was asked again on every connect — the "approved
forever, asked again" the 2026-10-28 amendment set out to end; the
standing intent let the next click complete the pairing, which hid it,
and the no-ask test kit (ADR-014) accepted everything, which hid it
again. No test joined the two sides: the unit tests signed and verified
with one clock.

Since 2026-11-29 the node stamps both proofs with wall time
(`node_runtime::Clock::wall_ms`; a settable test clock reports its own
time), and `tests/state_flow.rs` pushes a pairing proof and an account
proof through two real engines, controller command to host event.
