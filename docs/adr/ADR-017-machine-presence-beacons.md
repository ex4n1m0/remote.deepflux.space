# ADR-017: Machine presence without accounts — sealed LAN beacons

- Status: Accepted (owner request, 2026-11-28). First implementation the
  same day; an independent security review of it (same day) found no
  blocker and its findings are folded in below. Live validation: see the
  end.
- Deciders: the user (owner) — "we should see all machines that are
  currently sharing, so for the tests we should see this computer plus the
  2 laptops in all 3 machines"; and "the user account system we can work
  later, for now let's get the basics working".
- Relates to: ADR-006 (pairings — the secret this builds on), ADR-009 (the
  trusted-host list IS the machine list; "no roster presence — honest and
  minimal"), ADR-013 P2 (the account directory — the designed presence
  source, deferred), ADR-014 (the no-ask staging kit).

## Context

The list showed a trusted machine as online only while a session with it
was live: `PeerOnline` is raised on a consent request and `PeerOffline` at
session end, and nothing else reported presence. The account directory
(ADR-013 P2) carries last-seen times, but accounts are deferred. So three
paired machines on one desk showed no state for each other until someone
connected.

The signaling service has no presence query; adding one is a server
change and a protocol version bump.

## Decision

The machines tell each other, on the local network, with no server
(`presence.rs`):

1. **One beacon per established pairing, every 5 seconds**, to the
   broadcast address and to the address that pairing's beacons last came
   from. UDP port 48537, on every machine.
2. **Sealed with AES-256-GCM** under a key derived from the pairing
   secret and the sender's device id:
   `key = SHA-256("deepflux-presence-key-v1" ‖ secret ‖ len(sender) ‖ sender)`.
   The packet is `tag ‖ nonce(12, random) ‖ ciphertext`, with the tag as
   associated data, where
   `tag = SHA-256("deepflux-presence-tag-v1" ‖ secret ‖ len(sender) ‖ sender)[..8]`.
   The plaintext is `{ v: 1, ts_ms, sharing }` — no name, no id.
3. **A listener only tries what it holds, for beacons from the machine
   each pairing names** (`chat::presence_keys`: established pairings,
   never pending offers). Each pairing's tag and key are hashed once per
   round, not per packet; a packet whose first 8 bytes match none is
   dropped after a length check and one comparison per pairing.
4. **Online from the first beacon until 20 seconds after the last one**
   (three missed at a five-to-six-second period). A machine with a live
   session is online by the session's word until the session ends,
   whatever its beacons do. A machine that was never heard in this run
   says nothing.
5. **The panel is told through the existing `engine://peer` event**:
   `online: true` when a machine is first heard, `false` when it goes
   silent — and `true` again for every machine online at each round, so a
   panel that attached its listener after the first beacon (the last
   machine to start) catches up. A session's end reports what presence
   knows instead of always "offline", and so does a consent request that
   is declined, times out or is cancelled — until now that requester
   stayed "online". The panel's reducer ignores a repeated state.
6. **`machines_list` and the bridge's `deepflux_machines` carry `online`
   and `sharing`** per trusted machine (null when nothing was heard).
   `sharing` is the machine's "share this machine" setting, not a live
   session.
7. **Advisory only.** No consent, pairing or auto-accept decision reads
   presence. A beacon cannot authorize anything.

A beacon that fails the clock window (`ts_ms` within ±90 s), is not
version 1, or repeats a time already accepted, is dropped. A nonce that
cannot be generated is never replaced: no beacon goes out. Binding the
port is retried for ten seconds (an update relaunch); a socket error that
is not the idle timeout backs off 100 ms, so a persistent error or a
flood of oversize datagrams cannot spin the core; a poisoned store lock
does not kill the thread.

## What it means on a machine

- **The firewall decides whether the machine HEARS anything.** Windows
  lets no inbound UDP through on its own: without a rule for the program
  on that port, the machine sends beacons and hears none, and its list
  shows no state for the others (not "offline" — see 4). With administrator
  rights the app makes the rule itself, once, before it binds the port —
  inbound, UDP 48537, its own program, the local network only, on every
  network profile (home networks usually count as "Public", and the
  listener is sealed and never answers) — so Windows never has to ask.
  Without them it does nothing, and Windows asks the user the first time
  the port is listened on. A machine whose inbound is blocked was still
  seen to hear the others (this computer, with Windows' own block rule for
  the kit); the natural explanation — those packets are replies to its own
  beacons — was not verified. The script that installs the test kit adds
  the same kind of rule, for a kit that does not run with administrator
  rights.
- Local network only, and the broadcast leaves through one interface (the
  default route's): a machine with several networks, or under a full-tunnel
  VPN, is not heard on the others. There is no switch to turn beacons off.
- Port 48537 taken by another program for good: the thread does not
  start, a line goes to stderr, nothing else changes. The port is bound
  on that thread, so app start never waits for it. The thread is not
  supervised after it starts; when the engine is replaced, every session
  mark is dropped with it (no machine stays "in session" for good).
- **Clocks** may differ by 90 seconds. A machine whose clock is further
  off is never shown online by the others (and shows none of them).

## Threat model and limits

- **An observer on the network** sees when a machine beacons and how
  often, an 8-byte tag per beacon, and how many beacons go out (one per
  pairing). The two ends of a pairing send under different tags (the
  sender's id is in both the tag and the key), so someone watching only
  the broadcast cannot match their beacons as one relationship by
  equality — timing correlation is still possible. Someone who sees the
  unicast copies can pair them up directly: they are addressed to each
  other. Names, ids and secrets are not in the packet.
- **Replay**: a recorded beacon is dropped while its time is not newer
  than the last accepted one and outside the clock window. A listener
  that recorded a machine can keep it "online" for at most about 110
  seconds after it left (the 90-second window, plus the 20 seconds of
  online time) — and never past a session's word. Presence is a dot, not
  a gate.
- **Forgery** needs the pairing secret: 64 tag bits pick the key, and the
  body is authenticated.
- **Flood**: per packet, a length check and one 8-byte comparison per
  pairing; a matching tag costs one authenticated decryption. The listener
  never replies, so nothing is reflected at a victim.

## Alternatives considered

- **Presence on the signaling service**: the right long-term answer, but
  a server change, a protocol version, and a place that learns who is
  online. Not for "the basics, now".
- **The account directory**: deferred with accounts.
- **Plain-text or mDNS beacons**: announce machine names and pairings to
  the whole network, unauthenticated.
- **A status command instead of events**: the panel would have to poll
  and change; the event path already exists.

## Follow-ups

- A rule from the ordinary installer, for installs that do not run with
  administrator rights — until then those machines depend on the user
  answering Windows' prompt, on a Private network.
- A switch to turn beacons off, for people who do not want their machine
  announced to its own network.
- The session's peer on the session's own actions
  (`Action::SessionEstablished` / `Action::SessionEnded`): with both roles
  live at once, whichever session ends now writes the other's row.
- Presence across networks when accounts come (directory last-seen).

## Living with the rule

The rule is looked for by name at every start that has administrator
rights, corrected when it points at another program or is disabled, and
made again when it is missing — an administrator who wants it gone has to
block it, and the app then says so in its log instead of "added". It is not
removed when the app is uninstalled. Until there is a switch for presence
(the follow-up above), there is none for the rule.

## Live validation

2026-11-28/29, three machines on one LAN (this computer and two test
laptops), no-ask kit builds c7f866e and 076c01a, gates green:

- All three pairs paired; each machine's app lists the other two as
  online, with whether they allow control. Laptop 1's own window was
  captured over a session and shows both.
- "To all" from each of the three machines reached the other two
  (8-17 s); "To one" reached only the named machine — both read back from
  the receivers' audit logs.
- The app-made rule: on laptop 2 the install script's rule was removed
  first; at its next start (with administrator rights) the app made its
  own — its log says `firewall rule DeepMulti-Presence-In-UDP: added`,
  the rule is Allow, profile Any — and the lists stayed complete.
- This computer, on a "Public" network with Windows' own block rules for
  the kit, still heard both laptops (the explanation offered above is not
  verified).
- Not looked at: the windows of this computer and of laptop 2.
