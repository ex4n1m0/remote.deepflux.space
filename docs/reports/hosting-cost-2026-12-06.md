# Hosting cost review and the signaling move to the VM

Date: 2026-12-06 · Author: agent session, at the owner's request · Inputs:
Vercel dashboard and CLI (team `timedivision`), Upstash console, this repo,
the `msp-relay` VM over SSH · Related: `services/signaling/README.md`
("VM deployment"), `AGENTS.md` invariant 2. Once the cut-over in §3 is done
this report supersedes the hosting statements in
`docs/adr/ADR-001-architecture.md` ("services/signaling (M3) Vercel control
plane") and `docs/adr/ADR-013-modelswarm-merge.md` ("Signaling on Vercel");
those ADRs are left as written.

## 0. Summary

- **Where the money went.** One project, `remote-signaling`, was 83 % of the
  team's metered usage in the cycle to date: Observability Plus events about
  half of it, Fluid memory over a third, Fluid CPU the rest. The cause is a
  client that polls `/api/chat` every ~2.5 s around the clock, which keeps a
  2 GB Fluid instance provisioned. Upstash bills the same polling separately,
  as pay-as-you-go Redis commands.
- **Changed on Vercel.** Observability Plus is off for `remote-signaling`;
  the Vercel Agent's chat and automatic investigations are off.
- **VM deployment: in place and verified, cut-over pending.** The same
  `services/signaling` code runs as one Node process behind Caddy on the
  `msp-relay` VM. The whole contract matrix passes through it on Node
  22.23.5 — the VM's runtime — and the service is checked on the VM itself,
  but it listens on the VM's loopback only: `signaling.deepflux.space` still
  resolves to Vercel. Flipping the record needs an interactive confirmation
  that Vercel's CLI demands from a person (§3.2), so production and its
  charges are unchanged until the owner gives it.
- **Found on the way.** Putting every surface into one process turned a
  latent bug into a total-outage bug: one unauthenticated oversized POST to
  `/api/chat` crashed the process. Found by an independent review before any
  traffic moved, reproduced, fixed, and covered by tests (§3.3).
- **Left to the owner** (§4): the cut-over itself, the Upstash plan, deleting
  leftover stores, and deleting the Vercel project once the VM has soaked.

## 1. Where the money went

This report keeps proportions, not amounts: the invoices are in the owner's
billing history on each platform (Neon and Upstash are separate
subscriptions, billed by them rather than by Vercel).

Cycle 18 Nov – 18 Dec 2026, read on 2026-12-06 (18 days in): metered usage
was above the $20 included with the Pro seat, and one project accounted for
nearly all of it.

| Project | Share of metered usage | Made of |
|---------|------------------------|---------|
| `remote-signaling` | 83 % | Observability Plus events ≈ 51 % of it; Fluid memory ≈ 38 % (2 GB allocated, 225 MB average); Fluid CPU ≈ 9 % |
| everything else | 17 % | mostly build minutes on one other project |

The previous cycle was build-dominated.

**Cause.** Of 18,000 function invocations in a 12-hour window, 17,000 were
`GET /api/chat` from user agent `remote-desktop-chat` (every ~2.2–5 s); the
rest were `/api/signal` from `remote-desktop-app`. That traffic keeps a
Fluid instance provisioned about 21 hours a day, and Fluid bills provisioned
memory by the hour at the 2 GB or 4 GB tier only — so "lower the memory to
1 GB" is not available on Vercel; the choice was to stop the polling or to
leave the platform. The client is the Remote Desktop app on one of the
owner's other devices.

**Upstash.** The Redis database behind `remote-signaling` is on Pay As You
Go at $0.20 per 100K commands, so the same polling is billed a second time
there. A fixed plan is $10 a month per database with unlimited commands
(250 MB limit), so it pays for itself above roughly 5 million commands a
month.

## 2. Changes made on Vercel (2026-12-06)

1. **Observability Plus: `remote-signaling` excluded** (Billing shows "1
   project excluded"). It stays on for the other projects because the
   error-anomaly alert on `tracker` depends on it.
2. **Team Settings → Agent:** "Enable Chat" and "Investigate anomalies
   automatically" are off.

Consequence: Vercel no longer collects request logs or metrics for
`remote-signaling`. On the VM the service's own logs are in journald
(`sudo journalctl -u signaling`).

## 3. The VM deployment

### 3.1 What is in place

| Piece | On Vercel (production today) | On the VM (verified, loopback only) |
|-------|------------------------------|-------------------------------------|
| Process | five Vercel Functions (`@vercel/node`, Node 24 runtime) | one Node process, `signaling.service` (`deploy/signaling.service`), Node 22.23.5 LTS |
| Entry | `api/*.ts`, bundled per function | `tools/standalone-server.mjs`, bundled to one file (`pnpm build:standalone`) |
| Listener | Vercel's router | `127.0.0.1:38016`, every `/api/*` surface on one port |
| TLS | Vercel's edge | Caddy on the VM (site block staged in `deploy/Caddyfile.site`; not enabled until the hostname resolves there) |
| Store | Upstash `remote-signaling-redis` | the same, same credentials |
| Redeploy | `pnpm deploy:prod` | `services/signaling/deploy/deploy-vm.sh` |

The runner mounts the same `lib/` servers the functions export onto one
listener; no request handling is reimplemented and the wire contract is
untouched. `AGENTS.md` invariant 2 (the control plane carries signaling
only) is unchanged in meaning; only the word "Vercel" was removed from it.

### 3.2 How it was done (all times UTC, 2026-12-06)

1. 08:26 — private Node 22.23.5 in `/opt/signaling/node` (tarball checked
   against `SHASUMS256.txt`); system user `signaling`. The system Node 20
   that the staging tracker uses was not touched.
2. 08:36:41 — DNS stage: `vercel dns add deepflux.space signaling A
   216.150.16.1`, an explicit record (TTL 60 s) to a Vercel edge address. The
   hostname had been resolving through the zone's `*` ALIAS wildcard with a
   1800 s TTL; this step changes no destination, it only replaces that
   long-lived answer with a short-lived one.
3. 08:38 — `/etc/signaling/signaling.env` (`root:root 0600`) with
   `KV_REST_API_URL`, `KV_REST_API_TOKEN`,
   `SIGNALING_TTL_DIRECTORY_SECONDS`, taken from the Vercel project with
   `vercel env pull` and reduced to those three keys without being printed.
4. 08:39 — first bundle installed as `/opt/signaling/standalone.cjs`, unit
   enabled and started on loopback.
5. ~08:50 — two independent reviews started (security, correctness). Both
   reported the crash of §3.3 from reading the code; it was reproduced with
   a failing test before any traffic was moved.
6. 09:27 — the reviewed build deployed: bundle `a5d149b8…`, built on a clean
   `pnpm install --frozen-lockfile` of this branch, plus the final unit file.
7. 09:28 — the flip was attempted and refused: `vercel dns update
   rec_81d50dde3c4c218af4e0013e --value 136.67.243.194` answers "This
   command must be run interactively to confirm overwriting the DNS record".
   The CLI has no non-interactive form for it, by design; the session did not
   work around that. **DNS is unchanged and production is still on Vercel.**

What remains, in order: flip the record (the owner, in an interactive
terminal); about a minute later append the Caddy site block and reload Caddy
(Let's Encrypt validates over HTTP-01, so an earlier attempt would fail and
count against its rate limit); verify HTTPS and WebSocket end to end; remove
the hostname from the Vercel project. A baseline of the current answers was
captured for the before/after comparison.

### 3.3 What the reviews changed

| Finding | Verdict | Done |
|---------|---------|------|
| An oversized unauthenticated POST to `/api/chat` crashes the process: the handler answered 413 on every chunk past the cap and again at `end`, and the second `writeHead` throws | Confirmed: `ERR_HTTP_HEADERS_SENT`, next health check refused | `lib/chat-server.ts` answers once and drains bounded, plus a one-answer-per-request guard; regression tests in the standalone and contract suites |
| The shipped artifact was untested: the matrix ran against `tools/dev-server.mjs`, nothing ran the bundle | Confirmed gap | `CONTRACT_TARGET=runner\|bundle` (`tests/one-port.ts`); the whole matrix now runs through the runner and the built bundle, locally, in the deploy script and in CI |
| A deploy could pass with an unreachable store: `/api/health` never touches it | Confirmed | the deploy script probes a store round-trip (401, not 503) |
| A bad bundle left production crash-looping with the previous one gone | Confirmed | previous bundle kept and put back automatically when the probes fail |
| The upload landed under a fixed name in world-writable `/tmp` | Confirmed | private upload directory, SHA-256 verified before `sudo install` |
| The store token might be readable by other local users (`systemctl show`) | Not reproduced: only `HOST`/`PORT` were shown, `/proc/<pid>/environ` is denied, the env directory is not listable | none needed |
| No timeout on store calls since `maxDuration` stopped applying | Confirmed | 10 s round-trip timeout in `lib/upstash.ts`, unit tests |
| Dependency drift: the local tree had `ws` 8.23.0 where `pnpm-lock.yaml` pins 8.21.3, and the bundle embeds `node_modules` | Confirmed | the build refuses a tree that differs from the lockfile; production was built from a clean frozen install |
| Unit hardening; loopback bind could be overridden by an env-file key | Done | bind fixed on the command line; `CPUQuota=100%`, `TasksMax=64`, `PrivateDevices=true` |
| Keep-alive race with the proxy (idle pool outlives the service's 5 s) | Confirmed against Caddy's documentation | service keeps idle connections 125 s, longer than Caddy's 2 minutes; regression test |
| README inaccuracies (provisioning order, off-path upgrade reply, missing detach step) | Fixed | — |
| Pre-auth body buffering can exhaust memory | Real, now bounded | request timeout 300 s → 30 s, `MemoryMax=384M`. Residual, see below |

### 3.4 Verification

Service gate, on Node 22.23.5 — the VM's version — in a clean
`pnpm install --frozen-lockfile` copy of this branch (`ws` 8.21.3 as locked):

| Suite | Against `dev-server` (as before) | Through the production runner | Through the built bundle |
|-------|----------------------------------|-------------------------------|--------------------------|
| `tsc --noEmit` / `validate-wires` | clean / 50 passed | — | — |
| `tests/unit` | 31 / 31 | — | — |
| `tests/account` | 16 / 16 | 16 / 16 | 16 / 16 |
| `tests/directory` | 13 / 13 | 13 / 13 | 13 / 13 |
| `tests/contract` | 28 / 28 | 28 / 28 | 28 / 28 |
| `tests/standalone` (always the runner) | — | 8 pass, 1 skipped | 8 pass, 1 skipped |

The one skip is the SIGTERM test, which cannot run on Windows; it is
verified on the VM instead (below). Through the runner and the bundle that is
65 cases against the artifact the VM runs, none failing.

On the VM, after the 09:27 deploy (loopback only — no traffic has been
switched to it):

- Running as `signaling`; listener `127.0.0.1:38016` only; bind fixed on the
  command line, no environment overrides. `MemoryMax=384M`,
  `CPUQuota=100%`, `TasksMax=64`, `PrivateDevices=yes`, `ProtectSystem=strict`.
- Bundle on the VM is byte-identical to the clean build (`a5d149b8…`); the
  previous one is kept as `standalone.cjs.prev`.
- Store round-trip: an unknown bearer token gets 401 `unauthorized`. That
  answer requires Upstash to have accepted the credentials (a rejected call
  throws and becomes 503 `store_unavailable`).
- The blocker of §3.3, on the real host: a 2 MiB PUT to `/api/chat` gets
  `413 too_large` and the next health check is 200.
- `systemctl stop` sends SIGTERM: exit status 0, "Deactivated successfully".
- `deploy-vm.sh` ran its matrix (28 / 16 / 13 / 8 against the bundle),
  uploaded into a private directory, verified the upload, installed,
  restarted and passed both probes.
- The staging tracker, the MSP relay and Caddy stayed `active` throughout.

Not yet verified, because they need the cut-over: TLS from Caddy with a
Let's Encrypt certificate for the name, WebSocket through Caddy, the
before/after comparison of the answers, and real traffic on the VM.

### 3.5 Behaviour differences once the VM serves the hostname

- Unknown paths get the service's typed 404 JSON; Vercel answers with its own
  404 page. A WebSocket upgrade to anything but `/api/signal` gets 404
  (Vercel's chat function answers an upgrade on `/api/chat` with 401).
- Vercel's `maxDuration` no longer applies. The service's own bounds replace
  it: a WebSocket is still closed at `SIGNALING_MAX_CONNECTION_SECONDS`
  (default 290) with a bye frame, and each store round trip gives up after
  10 s.
- No CDN or DDoS shield in front. Containment is the service's own per-IP
  limits, the request timeout and the unit's caps; the two neighbouring
  services sit outside that cgroup. This is the one real trade of the move.
- Logs live in journald on the VM.

## 4. Not done — the owner's decisions

- **The cut-over.** In an interactive terminal, in `services/signaling`:
  `vercel dns update rec_81d50dde3c4c218af4e0013e --value 136.67.243.194`.
  The staged record has TTL 60 s. Then, on the VM, `deploy/finish-cutover.sh`
  (already installed there as `/opt/signaling/finish-cutover.sh`): it waits
  until the name resolves to the VM, adds the Caddy site block, validates,
  reloads and waits for the certificate; it does nothing before the flip.
  Devices may fail to reach signaling for a minute or two while the
  certificate is issued; sessions already running are not affected. Do not
  flip the record without running the script: the VM has no TLS for the name
  until it does.
- **Upstash plan.** The poller keeps polling, so the command volume and its
  pay-as-you-go bill are the same wherever the service runs. Switching that
  database (and a second one of the owner's on the same plan) to a fixed
  plan is a console action.
- **The poller** was left running by the owner's choice.
- **Leftover stores**, verified empty and unconnected but not deleted
  (deletion needs an interactive confirmation): seven blob stores and two
  Neon databases on the paid Launch plan, all belonging to other projects of
  the owner. The list is with the owner, not in this report.
- **The Vercel project** `remote-signaling` is kept: it is the rollback
  path. Delete it once the VM has soaked (`vercel project rm
  remote-signaling`, irreversible). It has no git connection, so pushes to
  `master` do not deploy it.
- **Static pages** (`apps/landing`, Vercel project `remote-landing`) are
  unchanged, by the owner's choice: this report is the only note.

## 5. Rollback

Until the cut-over there is nothing to roll back to: production never left
Vercel. After it, to serve from Vercel again (the last Vercel production
deployment is untouched):

```bash
vercel dns update rec_81d50dde3c4c218af4e0013e --value 216.150.16.1   # interactive; <= 60 s to take effect
vercel domains add signaling.deepflux.space remote-signaling
# on the VM: restore the Caddyfile backup taken when the site block was
# appended (/etc/caddy/Caddyfile.bak-before-signaling) and reload Caddy
```

A bad VM build: check out the previous commit and run `deploy-vm.sh` again.
