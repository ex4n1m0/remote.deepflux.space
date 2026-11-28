# ADR-017: Machine presence without accounts — sealed LAN beacons

- Status: Accepted (owner request, 2026-11-28); first implementation, live
  validation recorded below when done.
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
session end, and nothing else reports presence. The account directory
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
   The plaintext is `{ v: 1, ts_ms, name, sharing }`.
3. **A listener only tries keys it holds, for beacons from the machine
   each pairing names** (`chat::presence_keys`: established pairings,
   never pending offers). A packet whose first 8 bytes match none is
   dropped without further work.
4. **Online from the first beacon until 20 seconds after the last one**
   (three missed at a five-to-six-second period). A machine that was
   never heard in this run says nothing.
5. **The panel is told through the existing `engine://peer` event**
   (`online: true` on the first beacon, `false` when they stop). A
   session's end no longer reports a machine offline while its beacons
   still arrive. No panel change.
6. **`machines_list` and the bridge's `deepflux_machines` carry `online`
   and `sharing`** per trusted machine (null when nothing was heard).
7. **Advisory only.** No consent, pairing or auto-accept decision reads
   presence. A beacon cannot authorize anything.

A beacon that fails the clock window (`ts_ms` within ±90 s), is not
version 1, or repeats a time already accepted, is dropped. A nonce that
cannot be generated is never replaced: no beacon goes out.

## What it means on a machine

- **The firewall decides whether the machine HEARS anything.** Windows
  lets no inbound UDP through on its own: without a rule for the program
  on that port, the machine sends beacons and hears none, and its list
  shows no state for the others (not "offline" — see 4). The test kit's
  deploy script adds the rule (local network only, that program only).
  **The ordinary installer does not add one yet** — a follow-up, listed
  below.
- Local network only. Machines on different networks do not see each
  other this way; internet presence waits for accounts (the directory's
  last-seen times) or the tailnet.
- Port 48537 taken by another program: the thread does not start, a line
  goes to stderr, nothing else changes.

## Threat model and limits

- **An observer on the network** sees when a machine beacons and how
  often, and an 8-byte tag per beacon. The two ends of a pairing send
  under different tags (the sender's id is in both the tag and the key),
  so their beacons cannot be matched as one relationship by equality;
  timing correlation between two machines is still possible. Names,
  sharing state and device ids are sealed.
- **Replay**: a captured beacon can be replayed only while inside the
  clock window and only with a newer time than the last one accepted — a
  listener that recorded a machine's beacons can keep it "online" for at
  most about 90 seconds after it left. Presence is a dot, not a gate.
- **Forgery** needs the pairing secret: 64 tag bits pick the key, and the
  body is authenticated.
- **Flood**: the pairing keys are read once per period, not per packet;
  a packet costs a length check and one 8-byte comparison per pairing.
- **Clocks** may differ by 90 seconds. A machine whose clock is further
  off is never shown online by the others (and shows none of them).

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

- An inbound rule for UDP 48537 in the ordinary installer (or at first
  run, elevated) — until then presence stays silent on installed builds.
- Presence across networks when accounts come (directory last-seen).
