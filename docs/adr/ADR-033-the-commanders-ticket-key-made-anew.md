# ADR-033 — The Commander's ticket key made anew (key id 2)

Status: **released as 0.22.1 (2026-12-27).** Follows ADR-025 (the
Commander) and ADR-027 (the direct path). A record of a fault and its
repair, not a new feature.

## What happened

On 2026-12-27 the account server moved from Vercel to the owner's own
machine (the tracker's ADR-048). Vercel gives no stored secret back, and
the move's list of what the server needs left out the three names of the
Commander's ticket key: `RELAY_TICKET_PRIVATE_KEY`, `RELAY_URL` and
`RELAY_TICKET_KEY_ID`. The ticket route answers 503 `relay-not-configured`
without them — by design, it fails closed — and the owner's computers asked
again and again: 197 times in the nine minutes before it was fixed. So the
Commander could not connect, through the relay or the direct path: both
begin with a ticket the site signs.

It was found at about 15:00 UTC from the site's own access log, by no test:
nothing watched that route. The same log, which begins at 11:53 UTC, shows
nothing but 503 on that route until the switch.

## What could not be done, and what was

The private half of key id 1 existed only in the retired Vercel environment
and was never printed (ADR-025, "Deployment"). It cannot be recovered, so
it could not be carried to the new machine.

So the key was made anew, on the account server's own machine, as **key id
2**:

* The private half was written straight into that server's environment file
  on that machine (root's, 0600): never printed, never on any other
  machine.
* The public half went into the relay's unit there (the relay re-verifies
  every ticket it is handed) and into this app's `TICKET_KEYS`.
* This app **no longer trusts key id 1**. Nothing can sign with it any
  more, and its private half still sits in a Vercel project that is no
  longer in the path: not trusting it closes that.

The server was switched before the release (15:18 UTC). From that moment
the route issues tickets and the relay accepts them, and a computer still
on 0.22.0 or older refuses them at the door ("signed with a key this app
does not have") — the state it was already in. A refused ticket leaves
nothing behind on the host: no count, no block.

## Security, in short

* The list is looked up by key id, as before. Its test now also checks that
  every key is a key of the curve and that no id is in it twice — one
  mis-copied byte would have made a key that is not a key.
* What a ticket carries and how long it lives are unchanged (ADR-025): ten
  minutes at most, the account as a digest, the installation's own
  registered key, a nonce.
* There is no way back to key id 1: a 0.22.1 app would not accept it. If a
  key ever has to change again, it is key id 3 by the same road: the
  server first, then a release.

## Verification

* The Rust gates: `fmt --check`, clippy with warnings denied, and
  `cargo test --workspace` — 794 passed, 0 failed, the 17 relay-backed
  tests run against the real relay script.
* The built program holds the new key's 32 bytes exactly once and the old
  key's bytes not at all (read from the binary itself).
* The server, from its own logs: the ticket route 503 × 197 in the nine
  minutes before the switch, 200 for every call after it; the relay's
  `hello_ok` for the tickets it was handed.
* The site: the manifest byte-identical to the committed file, one whole
  download through the manifest's own url matching its checksum, a ranged
  GET answering 206, the retired installer 404 by both paths.
* **Not verified by me:** two computers on 0.22.1 copying through the
  Commander. The owner's computers are on 0.22.0 until the owner orders
  the update.

## The release record (0.22.1)

* App `c7da288` on `feat/deepclaw`, tag `v0.22.1`. Installer
  `Deeparzak-0.22.1-x64-setup.exe`: 7,525,723 bytes, sha256
  `46f626fbb98925d759538499060cc5a940599ac4fed0444322471cb8491897ad`,
  built from the release commit with the tree equal to it.
* The tracker's `d56ec6a` on `feat/account-password-rule` (the manifest);
  site release `d56ec6a-1` on the VM since about 15:40 UTC, the one before
  it `27164c2-1`.
* The server's half: the three names in `/etc/deeparzak-site/env` and
  `RELAY_TICKET_PUBLIC_KEYS=2:…` in the relay's unit; the two files as
  they were are kept, root only, on that machine.

## Known limits

* Until every computer of the account has 0.22.1, the Commander does not
  work between any of them. The owner orders the update from a machine's
  page.
* Nothing watches the ticket route. An unsigned call is refused before the
  key is read (401, either way), so no probe from outside can tell a
  configured server from one that is not: only a signed call from a real
  computer can, and today that means the access log. The lesson for the
  next move of the server is in the tracker's deploy record: the names a
  route reads are read from the route's own source, never from a list
  written from memory.
