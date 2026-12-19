# ADR-020 — Deeparzak: the simple agent app (owner's redesign, 2026-12-18/19)

> Name revisions (2026-12-19, all the same day): the working name DeepClaw
> became **DeepFleet** ("we need a better name"), and DeepFleet became
> **Deeparzak** ("seems deepfleet already exists at amazon, let's use
> deeparzak") — the shipped name is **Deeparzak**. The owner also ruled the
> address stays **remote.deepflux.space** ("maybe we keep the
> remote.deepflux.space domain") — the tracker project takes that domain
> over from the old remote-desktop landing, and no new alias is created.
> Everything below that says DeepClaw or DeepFleet records the earlier
> rulings. The internal room word followed the name twice (deepclaw →
> deepfleet → **deeparzak**, pinned anew each time, all before the account
> system was ever deployed — the last free moment) and is now **frozen**:
> it no longer follows product renames.

Status: **in progress** on branch `feat/deepclaw` (from `feat/agent-fleet-chat`
= `c4bb34b`, ADR-019 step 4). Supersedes the product direction of ADR-013
(the ModelSwarm merge) and the remote-desktop product of ADR-001…ADR-012.
ADR-019's account system survives and becomes the whole grouping; its step 4
(PR #11) is the base and its tool semantics are the spec for "Agent Listens".

## The owner's words (2026-12-18)

> "remove the visual mouse and keyboard completely, this will only be a app
> with user name and password, all machines that login with the same user
> name and password add to a list of machines automaticaly, remove the local
> models and the modelswarm, make it simple we just use API, one single API
> that i will provide, users are not able to add their own API, this is a
> super simple application, the function is still talk to an agent, this
> agent talks to other machines agents, so the comunication can be done using
> onlyhumans protocol or not you can study if this works. the list machines
> could have a button to turn on 'Agent Listens' meaning when we press that
> button, the prompts we give to our local agent can reach that machine, if
> the button is off it will not. the app still have computer and internet
> tools as before … old code can be deleted if not needed"

Answers to the four questions put to the owner (2026-12-19):

1. **Public app.** It goes to a website like the owner's other projects,
   named **DeepClaw**, domain **deepclaw.deepflux.space**. Other people make
   their own user name and password and add their machines; "the key is
   mine". Mid-turn: **"use the same key as solaris"** — the model API is
   **Venice AI** with Solaris's key (the OnlyHumans Vercel project's
   `MODEL_API_KEY`; Solaris's model `deepseek-v4-1-flash-uncensored`).
2. **The room word is gone.** The account is the machine group (one group
   per account).
3. **"Agent Listens"** is a sender-side per-target toggle on my own machine
   list: on = prompts I give my local agent may reach that machine's agent;
   off = never. Default off, remembered on my machine. The receiving machine
   keeps a hidden off-switch (the existing `room_agent_instructions`
   setting) as a safety valve.
4. **The human-to-human chat stays.** Layout: **left banner = machines,
   center = human-to-human chat, right = agent.**

Consequences the owner's answers force (stated, not asked):

- A public download means the API key can never ship inside the exe (anyone
  could extract it and spend the owner's budget). So the **account server
  proxies the model call**: the app sends its turn to the server with the
  machine's account signature; the server holds `MODEL_API_KEY`, calls
  Venice, returns the completion. Solaris's `api/chat.ts` is the template
  (60 s function cap, 55 s upstream timeout, rate limits, abort on client
  disconnect). A **per-account allowance** bounds what strangers can spend.
- Keeping the human chat keeps the OnlyHumans node anyway, so **agent asks
  keep riding OnlyHumans** (one transport; ADR-019 steps 3–4 as built). The
  studied alternative (a sealed mailbox on the account server) is parked:
  it would mean two transports while the chat stays.
- Verified 2026-12-19 against Venice's live `/models`:
  `deepseek-v4-1-flash-uncensored` has `supportsFunctionCalling: true`,
  `supportsVision: true`, `supportsWebSearch: true`, 1M context, 131k max
  completion tokens. The tool-driven agent works on it. (Solaris itself is
  pure chat and never exercised tools.)

## What DeepClaw is

One Windows app. Sign in with user name + password → the machine joins the
account and appears in every other machine's list automatically (ADR-019
step 1, unchanged). One window, three panes: machines (left), the account's
human chat (center), the agent box (right). You talk to your agent; it acts
on its own machine (computer + shell + files + apps + internet tools) and
hands work to other machines' agents **only where "Agent Listens" is on**.
One model API (Venice, the owner's key, server-side). No screen viewing, no
remote mouse/keyboard, no sessions, no pairing codes, no consent prompts, no
ModelSwarm, no local models, no per-user API key.

## What is deleted (and what survives the cut)

**Crates removed from the workspace:** `capture-windows`, `codec-windows`,
`render-windows`, `transport-webrtc`, `session`, `frame-surface`,
`diagnostics`, `node-runtime`, `fork/rtc` (the `[patch.crates-io]` goes with
it), and the fifteen `modelswarm-*` crates **except `modelswarm-identity`**
(the installation identity + request signing the account system needs; it
may be renamed later). `crates/protocol` goes too: its only kept-looking consumers are the two
live-wire reply marks, and both sit on the session wire (`EngineCmd::ChatSend`,
`record_incoming`) — they die with the engine, so nothing is lifted from it.
The sealed inbox envelope contract (`ChatEnvelope`/`ChatPayload`) dies with
the old inbox.
`input-windows` **stays** (the agent's own-screen tools use
`SendInputSink` + `normalized_to_px`). `onlyhumans-core` and `secrets` stay.

**Utilities lifted into the app crate before `node-runtime` goes:**
`http::{https_agent, https_agent_io}` → `src/http.rs`; the pure JPEG helpers
`{bgra_to_rgb, scale_dims, resize_rgb_bilinear, encode_jpeg}` from
`node_runtime::screenshot` → `src/image.rs` (the frame-tap machinery around
them dies with the engine). `account_proof` is NOT lifted: its only users
are the connect/consent path (gone); the hub room-route signing uses
`msp1_authorization` + `InstallationIdentity::sign_raw` directly and stays
in the account service.

**App crate:** `src/engine/` (6.2k lines), `src/bin/e2e_child.rs`,
`presence.rs` (LAN UDP beacon — superseded by the account list),
`directory.rs` (the old sealed circle directory — superseded), the
signaling client wiring (`RemoteSignaling` in `commands.rs`, the device
token mint in `store.rs`), the remote tools (`status`, `connect`,
`disconnect`, `wait_connected`, `screenshot`, `click`, `type_text`,
`press_key`, `scroll`, `host_start`, `host_stop`, `this_machine_code`,
`machine_remove`, `machine_rename`), the engine commands/events in
`commands.rs`/`lib.rs`/`ipc.rs`, the engine parts of `mcp.rs`, the old
sealed inbox (`chat::inbox_send*` and the `/api/chat` client), the
ModelSwarm join in `swarm.rs` (`swarm_join/cancel/leave/rekey`,
`spawn_join`, `Approval`/`complete_approved`) and the window's swarm panel.
`swarm.rs` becomes `account.rs` (it is mostly the account service already:
sign-in, session, heartbeat 60 s, directory poll 30 s, tracker client, room
reporting, startup).

**Window:** `ControllerPanel`, `ConsentDialog`, `DiagnosticsOverlay`,
`IdentityCard`, the swarm join UI (`useSwarm`'s swarm half; `state/swarm.ts`
keeps `signInGate`/`roomGate` logic, renamed), `RoomGate` (the room word is
gone), the viewer/quality/scale settings. `MachinesRail` keeps the account
rows and gains the per-machine **Agent Listens** toggle; the center pane is
`HumanRoomConversation`; the right pane is the agent box
(`AssistantPanel`/`AgentChat`).

**Services:** `services/signaling` loses its last client. The folder itself
is left in place for now — another session's VM cut-over work has untracked
build output there (`services/signaling/dist/`); deleting it is a separate
decision. The Vercel project can be retired once nothing calls it.

**Server (MSP repo `apps/tracker`):** the account routes
(`/api/v1/account/*`) and the hub (`/api/hub/*`) stay. New: the model proxy
route + a per-account allowance (migration). The dormant ModelSwarm routes
(peers, rendezvous, catalog, accounting, …) are untouched — they are the
MSP product's, not this app's. `deepclaw.deepflux.space` becomes an alias of
the tracker project (the old `modelswarm.deepflux.space` alias keeps
working); the app's default tracker URL moves to the new domain. The
DeepClaw landing page is served by the same project (one site + one API,
like onlyhumans.deepflux.space).

## The one API (design)

- App: `run_turn` POSTs `{tracker}/api/v1/account/agent/completions` with
  the same device signature + session headers every account request carries
  (`msp1_authorization`, `x-msp-session`). Body: `{messages, tools,
  max_tokens}` (the model is the server's choice, not the client's). The
  tool loop, step budget and origins are unchanged. Timeout comes down from
  120 s to ~55 s (the server's cap).
- Server: verifies the device signature + session (as the heartbeat does),
  takes the account's allowance, forwards to
  `https://api.venice.ai/api/v1/chat/completions` with `MODEL_API_KEY` and
  the server's `MODEL_ID` (default `deepseek-v4-1-flash-uncensored`),
  returns the completion JSON. Non-streaming (the app's call is
  non-streaming). `maxDuration: 60`, upstream timeout 55 s, abort when the
  client disconnects. No key, no provider URL and no model name ever reach
  the client.
- The key UI (`agent_config`, the Credential Manager agent-key entry, the
  embedded-key build path, `acceptable_base_url`'s loopback door) is
  deleted. `DEEPFLUX_AGENT_KEY`/`EMBEDDED_KEY` go with it.
- Allowance: a per-account daily cap on completions (tunable; the owner
  said "no problem" to others using the key, but an uncapped public proxy
  to a paid API is a financial hole — the cap is the guard, removable by
  the owner). Rate shape follows Solaris's `_ratelimit.ts`.

### Server implementation constraints (verified in `apps/tracker`, 2026-12-19)

- **Auth reuse:** `guardPeerRequest(req, schema)` already runs the full
  pipeline (size cap → MSP1 device signature → `x-msp-session` → ts → nonce
  → digest → per-installation rate → strict zod). The proxy reuses it.
  `getActiveAccountForInstallation(installationId) → {userId}` resolves the
  account for the spend cap. Both `MemoryStore` and `PgStore` implement
  `TrackerStore`; a new allowance method goes on the interface + both.
- **Body cap:** the signed-envelope cap is `MAX_BODY_BYTES = 64 KiB`
  (`lib/envelope.ts`). An agent turn (history + tool specs + base64
  screenshots) exceeds it, so the proxy reads the body under a LARGER
  route-specific cap (e.g. 4 MiB) and calls `verifySignedRequest(req, text,
  ctx, …)` + `parseJsonBody` directly — same signature pipeline, bigger
  ceiling. The cap stays a DoS guard, not unlimited.
- **Durable spend cap:** the house `RateLimiter` is in-memory PER WARM
  LAMBDA (its own docs: "not for exact quota accounting"). A financial cap
  must be durable across serverless instances → a Postgres counter (the
  existing `rate_counters` table + `Store.bumpRateCounter` seam, or a new
  `agent_allowance` migration), keyed by account + UTC day. The in-memory
  per-installation peer bucket stays as the abuse-shaping layer.
- **Upstream:** `https://api.venice.ai/api/v1/chat/completions`,
  `MODEL_API_KEY` + `MODEL_ID` (default `deepseek-v4-1-flash-uncensored`)
  from the tracker project's Vercel env (copy the value from the OnlyHumans
  project, never print it). Non-streaming, `maxDuration: 60`, 55 s upstream
  timeout, abort on client disconnect. The client never sends or receives a
  model name, provider URL or key.

## Grouping, keys and the room

- The account is the group. The chat room is the account's single room:
  `room_id_for_word(FIXED_WORD, account_key)` with a fixed internal word
  (the derivation is pinned — never change `effective_gk`/`global_room_hex`
  or existing rooms split). The heartbeat reports that room; the RoomGate
  and the "Change room word…" UI go. Ten-moves-an-hour stays harmless.
  - *As built (2026-12-19):* the fixed word is `human_chat::ACCOUNT_ROOM_WORD`
    (`"deepclaw"`), read where the room must agree: `account_room_id(account_key)`
    (what the heartbeat names) and the chat node's own passcode (the node
    derives that very room). It is
    not a secret — the room is found from the account key alone, so nobody
    outside an account can compute it, with or without the word. The chat
    starts by itself: at start-up when a session is saved, and at every
    sign-in (`join_account_room`); it ends with the account. Nobody can
    join it by hand, so it recovers by itself: a node that could not start
    is started again after 10 s, then further out each time (capped at five
    minutes), and a credential store that could not answer at start-up does
    not keep the chat unstarted. The
    `rooms_join` / `rooms_leave` commands, the `human_room_word` setting and
    the window's join, change and leave verbs are gone (an old settings file's
    leftover key is ignored and dropped at the next write). The room id
    under a fixed key is pinned by a test — a different value would split
    every account's machines between two rooms.
- A machine's key is its **installation id** (no device codes exist without
  screen sharing — step 4's fallback becomes the only rule).
- "Agent Listens": a per-target bool on the sender, persisted in settings
  (a map installation-id → bool, default false). `fleet_run`/`chat_send`
  target only machines whose toggle is on; `machines_list` shows the state.
  The receiver-side `room_agent_instructions` stays as the hidden safety
  valve (off = refuses, as built in step 4).

## Security notes (stated, not asked)

- The password is the only barrier to code execution on every machine of
  an account (same as ADR-019's room trust). Public sign-up
  (`ACCOUNT_SIGNUP_OPEN`) should be closed once the owner's account exists;
  strangers sign up to get their OWN account, not the owner's.
- The server sees prompts (it proxies the model) — it is the owner's
  server, and the chat/asks themselves stay sealed end-to-end as before.
- Tool arguments from the model stay untrusted input (Venice's own docs say
  so); the existing origin guards, step budget and emergency stop stay.

## Verification plan

1. Local gates after every stage: `cargo fmt --all -- --check`,
   `cargo clippy --workspace --all-targets -- -D warnings`,
   `cargo test --workspace`; window `tsc --noEmit`, `eslint .`, `vitest run`
   (run eslint as `node node_modules/eslint/bin/eslint.js .`).
2. Push the branch → confirm CI actually creates a run (none has been
   created since 2026-12-06 despite pushes on 2026-12-12 — cause unknown;
   this push is the test). The kit build needs CI.
3. Server: tracker typecheck + vitest + the Postgres suite in CI; deploy to
   a preview URL first, probe the proxy with a real signed-in machine.
4. Live: three machines (this computer + the two laptops) on one account —
   sign-in auto-lists, human chat, agent ask with Agent Listens on/off,
   fleet run, the proxy answering a real turn. Then the cross-network case
   (never run for the chat transport — a stated gap).
5. Independent correctness + security review of the integrated diff before
   merge (the ask path carries code execution; the proxy carries the key).

## Limits left (said plainly)

- Cross-NAT agent delivery rides the OnlyHumans mailbox fallback (~40–70 s
  per direction when no direct path or relay exists); never live-tested.
- An ask is live-only (good-for windows); an offline machine's toggle state
  is remembered but nothing is queued for it.
- The proxy is non-streaming; a turn shows nothing until it completes.
- `services/signaling` and the dormant MSP tracker routes are not deleted
  in this change.
