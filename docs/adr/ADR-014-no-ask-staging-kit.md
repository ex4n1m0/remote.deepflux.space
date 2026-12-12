# ADR-014: The no-ask staging kit — a test-only build that skips the consent prompt

- Status: Accepted (owner request, 2026-11-24)
- Deciders: the user (owner), 2026-11-24 — "can you build another kit that
  doesn't require pressing 'Always allow this machine'?", with the standing
  design guideline "near no questions to the user, very few text, just
  buttons that do actions".
- Relates to: ADR-006 (the consent click as pairing ceremony, the
  prompt-flood defenses), ADR-008 (the updater), ADR-009 (every untrusted
  session hits the prompt), ADR-011 (admin posture and autostart, no
  per-command ceremony), ADR-013 (the P2 staging kit).

## Context

The 2026-11-23/24 live runs of the staging kit (ADR-013 P2) could not
complete a single session. The kit exe ran on both machines, the host
showed its consent prompt every time, and every prompt expired unclicked:
the controller abandons a request after 10 s (`request_timeout_ms`) while
the host keeps the prompt for 30 s (`consent_timeout_ms`), and nobody was
at the host inside that 10 s window. The two prompt-free paths that exist
— a proven pairing ("Always allow this machine") and account trust — both
begin with exactly one such click, so an owner who cannot reach the host
has no way to test.

## Decision

A **compile-time, test-only build**: `DEEPFLUX_STAGING_KIT=1` at build
time sets `cfg(deepflux_staging_kit)`, and with it the host answers every
unproven consent request itself, as "Allow once" would (`commands.rs`, the
`ConsentRequested` arm; `build.rs`). Nothing in the request is inspected —
remote agent sessions (`AI_SESSION`) are accepted too.

Revised 2026-11-28 (owner request: "we should see all machines that are
currently sharing … in all 3 machines, so that we can give instructions
to each independently or to all at once"; the account directory is
deferred): the kit now answers as **"Always allow this machine"** would —
`remember: true` — for a machine it has no pairing with yet. The session
pairs the two machines, so each keeps the other in its trusted list with
online status, reconnects silently, and can reach it through the sealed
inbox — which is what `fleet_run` ("to all machines") needs. Until this
revision the kit answered with `remember: false` and created no trust; a
first connection between two kit machines now does, and it outlives the
session — on test machines only, as the window title says.

The security review of that revision (same day) left three things to
know:

- **The kit's trust is durable, unconditional, and kept in the ordinary
  build's store** (`pairings.json` under the ordinary app identifier).
  A machine that ran the kit keeps host-role rows — silent full control —
  and the standing intents of whoever connected while it ran. **Before an
  ordinary build runs on such a machine, remove its Trusted machines
  there** (Config → Trusted machines, or delete `pairings.json` while
  the app is stopped). Declining nothing is possible in the kit, so a
  pairing ends only by being forgotten — and forgetting is per side: it
  does not propagate, and it does not stop the kit from trusting the same
  machine again on its next connect.
- **A machine the host is already paired with, but could not prove it, is
  accepted without remembering** (`remember: !paired`): its offer must
  not replace the pairing it failed to prove (a claimed device id, or a
  stale reconnect, would break the link the real machines have). To
  re-pair a machine that lost its own row, forget it on this one first.
- **The pairing is completed by the controller's build.** A controller
  that owes no offer (a build older than the ADR-006 addendum of
  2026-11-28, starting the session through its assistant or the bridge)
  leaves the kit's intent armed; nothing is recorded until a session that
  does owe one.

Later the same day (the review of the review, with the feature branch the
kit is built on): the engine normalizes a request's device code when the
request arrives and the pairing lookup compares codes as one spelling, so
a claimed upper-case spelling of a trusted machine's code no longer reads
as a stranger's at the lookup — until then such a request could, on a kit
host, replace the trusted machine's secret even with `remember: !paired`
whenever a standing intent existed. And a pairing completed the other way
round (this machine connected out and was acked) consumes its standing
intent now (ADR-006, second addendum).

Under the same cfg the kit differs from an ordinary build in three more
ways, so a test run stays bounded and recognizable:

- **It never registers itself for logon** — no autostart default, no
  elevated-task refresh (`lib.rs`) — and it leaves an existing entry
  (the ordinary app's) exactly as it is. Closing the kit ends the exposure;
  a reboot does not bring it back.
- **It says what it is**: the window title reads
  "Remote Desktop — NO-ASK TEST KIT" and the tray tooltip says the same.
- **A failed accept falls back to the ordinary prompt path** (window
  raised, prompt recorded, flood defenses), as for any unproven request.

Boundaries:

1. **No runtime switch.** An installed app can never be talked into
   skipping consent — not by a setting, an env var, or a file.
2. **Ordinary builds are unchanged, and a test pins it.** `cargo test`
   refuses to pass in a kit build (`ordinary_builds_keep_the_consent_prompt`).
   That certifies the build the test runs in; CI never builds an installer.
3. **The public installer refuses the combination.** `build.rs` panics when
   `DEEPFLUX_STAGING_KIT=1` meets `DEEPFLUX_FAMILY_BUILD=1`. This closes the
   accidental route — a stray variable in a `scripts/build-family.sh` run.
   It does not stop a deliberate act: setting the variable while building
   an installer without the family flag, or passing the cfg by hand through
   `RUSTFLAGS`. A build script cannot prevent that. Possible hardening, not
   done: a build marker that `scripts/publish-landing.sh` refuses to publish.

The kit is built by `.github/workflows/staging-kit.yml` (push to `kit/**`
or by hand), keyless and without the NSIS bundle, by the same
`pnpm tauri build` entry point as `scripts/build-family.sh`.

## Failure analysis

- **Anyone holding a connection code can control a kit machine** — that
  is the accepted property of this build, and why the artifact is for the
  owner's test machines only. It must never be published on the landing
  (`scripts/publish-landing.sh` and `apps/landing/download/` are for
  installer builds).
- **A stray env var cannot leak the behavior into a release**: the family
  build refuses it (3), and a build without the variable cannot enable it
  (`rerun-if-env-changed` recompiles the crate when the variable changes;
  `cargo:rustc-cfg` applies to this package's own targets only).
- **The kit does not persist.** It never writes a logon entry. The one
  exception is a deliberate act from inside the kit: turning "launch at
  login" on in its own Settings registers the kit exe — do not.
- **A failed accept degrades to the ordinary prompt**, never to a silent
  refusal: the prompt path runs as for any unproven request.
- **Flood defenses are not exercised while the kit is accepting**: nothing
  prompts, so nothing is blocked. The kit is therefore not a valid build
  for testing the consent or flood paths themselves.
- **The update check still runs** in a kit; accepting an update installs
  the ordinary build over it — the safe direction.

## Consequences

- The live acceptance runs (two-NAT, account directory, fleet, agent
  control) can proceed without a human at the host.
- Machines running the kit must be test machines. The exposure lasts
  exactly as long as the kit is running.
- Found by the same runs, **not fixed here** (each is its own change):
  (a) the 60 s cooldown after an unanswered prompt never fires —
  `forward_event` compares `machine == "Host"` while the engine emits
  lowercase `"host"`, so only the 10-per-hour budget bounds an unanswered
  requester; (b) the 10 s controller wait against the 30 s host prompt
  leaves a stale prompt that a late click cannot satisfy.
- Reviewed independently (security review, 2026-11-24): no blocker, no
  major finding. Its findings — the logon-autostart hazard, the
  failed-accept fallback, and the over-strong claims in the first draft of
  this record — are what the three "differs" bullets and boundary 3 above
  now state.

## Addendum — the kit signs itself in and joins a room for the live test (2026-11-29)

For the live test of the account sign-in and the room word (ADR-019) a kit
with `DEEPFLUX_TEST_ACCOUNT` and `DEEPFLUX_TEST_PASSWORD` in its environment
signs itself in at start, with `DEEPFLUX_TEST_MOVE=1` it confirms a move out
of another account, and with `DEEPFLUX_TEST_ROOM` it joins that room word —
because the test driver cannot type into the window's cards. With
`DEEPFLUX_TEST_ROOM_FILE` a thread of the kit reads that file every second:
its text is the room word the machine must be in, so writing another word
moves a RUNNING machine (the road the window's "Change room word…" takes)
and an empty file leaves the room. With `DEEPFLUX_TEST_DM_FILE` a thread of
the kit reads that file every second: each new line, `<device code><TAB><text>`,
is sent to that machine's assistant as if typed into its box (ADR-019 step
3 — a talk with a machine's agent over the room's chat). Kit only
(`cfg(deepflux_staging_kit)`): an ordinary build reads no such variable.
