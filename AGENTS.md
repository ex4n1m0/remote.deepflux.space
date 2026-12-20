# AGENTS.md — P2P Remote Desktop (Windows-first, one binary, two roles)

Standing contract for every agent (human or AI) working in this repository.
Read before proposing code. The operational plan is `PLAN.md`; the source
plan (requirements, backlog IDs `RD-0xx`, budgets) is
`C:\Users\igorc\Downloads\P2P Remote Desktop Development Plan.md`. Where they
disagree, `PLAN.md`'s deltas (D1–D7) win.

## Architecture summary

One Windows 10/11 application with two runtime roles (Host / Controller).
Tauri 2 + React/TypeScript shell (M4) around a Rust native engine. Vercel is
the signaling/control plane only; after SDP/ICE exchange everything flows
over a direct WebRTC peer connection (STUN, TURN disabled in MVP). H.264 GPU
pipeline, native rendering, `SendInput` injection. No relay, one controlled
machine per session. Identity is the machine's display name
(`device_name` setting, hostname fallback) — no accounts, no login
(ADR-009, 2026-10-29, retired ADR-003's accounts/roster and ADR-007's
control gate). The machine list merges the trusted-host list
(`pairings.json` — "Always allow" entries with cached display names)
with the restored discovery list (ADR-010, 2026-10-29: the sealed
circle directory, one row per machine, no new trust — discovered
machines connect through the ordinary consent prompt); the one-time
connection code (a machine's device id) still reaches any machine. An
automatic-update engine (ADR-008, 2026-10-28) reads a published
`latest.json` from the landing (same origin), downloads and SHA-256
verifies the installer via the existing segmented download engine
(`apps/desktop` `updater.rs`), and installs silently on two explicit user
presses; releases stage it with `scripts/publish-landing.sh`, which mints
the manifest and patches the landing page in lockstep — never hand-copy an
installer or hand-edit the version strings.

Module map (source-plan layout, verbatim):

| Path                     | Role                                        | Milestone |
|--------------------------|---------------------------------------------|-----------|
| `apps/desktop/`          | Tauri + React shell; typed commands only    | M4 (D1)   |
| `services/signaling/`    | Vercel control plane (JSON schema = `protocol`) | M3 (D5) |
| `crates/protocol/`       | Versioned wire messages + capability negotiation | M0 ✓  |
| `crates/session/`        | Host/controller state machines (pure, deterministic) | M0 ✓ |
| `crates/transport-webrtc/`| `Transport` trait + webrtc-rs implementation (ADR-002) | M2 |
| `crates/capture-windows/`| `CaptureSource` trait + DXGI duplication    | M1        |
| `crates/codec-windows/`  | `VideoEncoder`/`VideoDecoder` + Media Foundation | M1   |
| `crates/input-windows/`  | `InputSink` + `SendInput`, 0–65535 normalized coords | M2 |
| `crates/render-windows/` | `FrameRenderer` + D3D11 presentation (D4)   | M1/M2     |
| `crates/diagnostics/`    | Perf-counter schema + sinks (`docs/perf-counter-schema.md`) | M0 ✓ |
| `docs/adr/`, `docs/protocol/` | Decision records, state machines      | living    |

Dependency rules (ADR-001): `protocol` and `diagnostics` are leaves;
`session` depends only on `protocol` and stays pure (no clocks, no network,
no platform traits — events in, `Action`s out); platform crates never depend
on each other (the node runtime composes them); nothing depends on
`apps/desktop`. Specialists return small reviewable patches or evidence
reports; the main session integrates.

Key docs: `docs/adr/ADR-001-architecture.md`,
`docs/adr/ADR-002-webrtc-rs-behind-transport-trait.md`,
`docs/adr/ADR-009-machine-name-identity-trusted-host-list.md`,
`docs/adr/ADR-010-directory-discovery-restored.md`,
`docs/adr/ADR-011-agent-admin-power.md`,
`docs/adr/ADR-008-automatic-updates.md`,
`docs/adr/ADR-016-ssh-run.md`,
`docs/protocol/state-machines.md`, `docs/perf-counter-schema.md`.

## Non-negotiable invariants

1. No frame bytes through Tauri IPC, React state, JSON, or canvas — ever.
   **Sanctioned exception (ADR-004, 2026-10-21):** the controller-side
   agent frame tap (`node_runtime::screenshot` → `ShotSlot` → the local
   MCP bridge in `apps/desktop` `--mcp` mode) turns a decoded frame into a
   downscaled JPEG served **only** to the local, explicitly authorized
   stdio MCP client, at agent rates (≤ 2 fps), opt-in per session — never
   through Tauri IPC, never on the real-time video path. ADR-004 §4 is the
   gate; code claiming this exception must cite it.
2. Vercel is control plane only: IDs, presence, SDP/ICE envelopes,
   sealed chat envelopes (ADR-005, AES-256-GCM under the pairing
   secret), and sealed circle-directory entries (ADR-010: AES-256-GCM
   under the circle key — the server stores ciphertext only). Never
   frame, input, or cursor bytes; never plaintext user data. (ADR-009
   retired the ADR-003 account surface; `/api/account` remains
   deployed, untouched, only until the 0.10.0 client has soaked — old
   0.9.x clients hard-depend on it. Do not extend it. `/api/directory`
   is a LIVE surface again per ADR-010 — same contract, do not extend
   without a version bump.)
3. Every queue is bounded; under pressure drop obsolete frames, never queue latency.
4. TURN/relay forbidden in MVP.
5. No undocumented wire-format changes; `protocolVersion` bumps are explicit.
6. Input never logged; SDP secrets never logged.
7. Narrow traits at every platform boundary: `CaptureSource`, `VideoEncoder`, `VideoDecoder`, `Transport`, `InputSink`, `FrameRenderer`.
8. Specialists return small reviewable patches or evidence reports; the main session integrates. No subagent redesigns another subsystem.

## Performance budgets (acceptance targets, not promises)

- 1080p60 on a modern hardware encoder/decoder; graceful fallback to 1080p30
  (software MF encoder is a first-class fallback, delta D3).
- Input-to-visible median **≤ 80 ms LAN**, **≤ 150 ms WAN** when network RTT
  permits.
- Capture-to-encode queue depth **≤ 1 frame** steady state.
- Connection setup **< 5 s** on a warm client when direct ICE succeeds.
- No unbounded queue growth during 5% packet loss or bandwidth collapse.
- **60-minute soak**: no crash, runaway memory, stuck input, or progressive
  latency.
- Instrument per stage (capture/encode/send/recv/decode/present per
  `docs/perf-counter-schema.md`); optimize the measured stage, never
  aggregate FPS. Every perf-relevant patch ships a number or a benchmark.

## Commands

From the workspace root (Git Bash):

```bash
scripts/fmt.sh     # cargo fmt --all
scripts/check.sh   # cargo clippy --workspace --all-targets -- -D warnings
scripts/test.sh    # cargo test --workspace
```

Merge gate (all three green, every merge, every milestone):

```bash
cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

CI (`.github/workflows/ci.yml`, windows-latest) runs the same three steps;
it executes in the cloud only after a remote exists (delta D6).

## Wire-format & versioning policy

Three live surfaces, all owned by `crates/protocol` (ADR-009 retired the
account and directory surfaces below; both endpoints stay deployed
unchanged until the 0.10.0 client soaks, then get deleted with their
schemas/fixtures — do not extend them):

1. **Signaling envelopes = JSON**, stable **snake_case** field names,
   flattened `type` discriminant. The TypeScript signaling service (M3) is
   generated against exactly these keys — renaming a field is a breaking
   change. `protocol_version` is currently **1**
   (`SIGNALING_PROTOCOL_VERSION`; bumped 0→1 in the M0 QA patch —
   `ice_candidate.sdp_mid` changed `Option<u16>` → `Option<String>` because
   JSEP mids are strings; the first bump is the precedent for the policy
   below). JSON is self-describing, so *additive optional fields* may appear
   within a version (serde ignores unknown keys); anything else — type
   change, rename, removal — requires a bump.
2. **Data-channel/control messages = compact versioned binary**:
   `[version byte][bincode payload]` (bincode 1.x default options:
   little-endian, varint, trailing bytes rejected, 1 MiB decode limit).
   `WIRE_VERSION` is currently **1** (bumped 0→1 by ADR-005: the `chat`
   channel plus `Chat`/`PairOffer`/`PairAck` messages). Bincode is **not**
   self-describing: any layout change — field reorder, type change,
   variant insertion — requires a version bump.
3. **Account & roster API — RETIRED client-side by ADR-009 (2026-10-29)**:
   the Rust contract (`protocol::account`), client crypto, UI, and the
   `account_fixtures` export are deleted; `POST /api/account` plus its TS
   mirror/fixtures stay deployed untouched until the 0.10.0 client soaks,
   then are deleted server-side in a follow-up deploy.
4. **Chat inbox envelopes = sealed JSON** (`PUT/GET /api/chat`, POST taken
   for the send too; ADR-005):
   `ChatEnvelope {v, from, nonce_hex, ct_hex, ts_ms}`, AES-256-GCM sealed
   client-side under the pairing secret; the server stores ciphertext
   only. `CHAT_PROTOCOL_VERSION` is currently **1**; the contract lives in
   `crates/protocol::chat` (folded in from `apps/desktop` by ADR-006).
5. **Circle directory API — RESTORED by ADR-010 (2026-10-29, 0.11.0)**
   after the ADR-009 retirement: the sealed-entry surface
   (`POST /api/directory`, put/list/remove, `DIRECTORY_PROTOCOL_VERSION`
   currently **1**), contract-identical to what stayed deployed for
   0.9.x clients. Contract lives in `crates/protocol::directory` +
   `node-runtime::directory_remote`; entries are AES-256-GCM sealed
   under the embedded circle key (nicknames never reach the server in
   plaintext). ADR-009's delete-after-soak plan for this endpoint is
   CANCELLED.

Capability flags (`protocol::capabilities::FeatureFlags`, a JSON u32
bitmask re-negotiated in binary on the direct path) are additive: a peer
that predates a bit parses and ignores it. Current bits: trickle-ice,
cursor-channel, input-fast, h264-hardware, `AI_SESSION = 1<<4`
(ADR-004: changes only the host consent prompt's wording — an
agent-driven controller), `PAIRING_REMEMBER = 1<<5` (ADR-006: the
host gates pairing acks on the consent dialog's "remember" choice),
and `VIDEO_SUPPRESSED = 1<<6` (agent sessions, 0.9.4: the controller
runs chat-only; the host keeps its capture/encode/stream pipeline
down until the bit clears — the controller re-sends the direct-path
`Hello` mid-session to toggle it when attaching/detaching the
monitoring viewer).

Rules:

- A version bump is an explicit, reviewed contract change and must ship with
  an updated compatibility test in `crates/protocol` (unknown version →
  typed `DecodeError::UnsupportedVersion` / `SignalingVersionError`, never
  garbage).
- Never log SDP bodies, the one-time session secret (`SessionSecret`'s
  Debug is redacted — keep it that way), pairing secrets
  (`pairings.json` stays unlogged), or input event contents —
  `InputEvent`'s `Debug` is redacted too (QA F3), and new input-carrying
  types must follow that pattern.
- Cursor shape pixels travel on the direct `cursor` data channel (bounded
  binary). They never appear in signaling, Tauri IPC, or logs. Video frames
  are an RTP track, not messages (invariant 1).

## Session state machines

`crates/session`: `Idle → Registering → Online → … → Connected →
Disconnected` for both roles; deterministic, event-injected, clock-injected.
Illegal transitions return typed `IllegalTransition` errors; duplicate
`message_id` delivery is a no-op; simultaneous-call collisions resolve by
device-id tie-break (smaller id keeps the controller role); late session
traffic in `Disconnected` is dropped. Full diagrams and legal-transition
tables: `docs/protocol/state-machines.md`. The M2 node runtime must behave
like `crates/session/tests/two_peers.rs` (the executable reference model).

## Conventions

- **Edition 2024** (deliberate: toolchain is Rust 1.98; no legacy reason to
  stay on 2021; 2024's stricter unsafe/lifetime rules fit new code). MSRV
  **1.88**: edition-2024's floor is 1.85, but the transport dep tree (`rtc`
  0.21) uses let-chains, raising the effective MSRV. Recorded in
  `[workspace.package]`.
- Workspace versioning/lints come from the root `Cargo.toml`
  (`clippy::all = warn` + `rust_2018_idioms = warn`, escalated to deny by the
  gate). Crate dependencies go through `[workspace.dependencies]`.
- Crate names are unprefixed (`protocol`, `session`, ...); this workspace is
  local-only and never published.
- Formatting: rustfmt defaults; no `rustfmt.toml` by design. Line endings LF
  (`.gitattributes` enforces; scripts are bash).
- Every queue in new code is bounded with an explicit drop policy (invariant
  3) — reviewers reject unbounded channels.
- Git: local only until the user provides a remote (D6). Phase gates are
  tagged (`m0-contract`, `m1-local-loop`, ...). Secrets/tokens: environment
  variables only, never committed, never printed.
- Windows API surface stays inside the `*-windows` crates behind the
  invariant-7 traits; unsafe code is confined to those crates and always
  reviewed with its failure handling (device loss, display change, UIPI).
  **Sanctioned exception (M2 QA F33, 2026-09-25): `node-runtime`** — the
  composition crate — may contain reviewed unsafe for exactly three
  process-level concerns the invariant-7 traits deliberately do not cover:
  high-resolution waitable-timer pacing (`pacing.rs`), process
  introspection for the resource sampler (`GetProcessTimes`/
  `GetProcessMemoryInfo`, `metrics.rs`), and diagnostic windows in its
  example binaries (stimulus/viewer). Anything beyond that list still
  belongs in a `*-windows` crate. **CR-2 landed (M5, 2026-09-25):** the
  last app-side Win32 unsafe (viewer input capture: window subclass proc,
  focus-loss, destination-rect mapping) moved from
  `apps/desktop`/`engine/viewer.rs` into `input-windows::capture` behind
  the narrow `PresenterInput` trait; the fullscreen window-style toggle
  moved into `render-windows::PresenterWindow::toggle_borderless_fullscreen`.
  Scope note (M6 QA F66): `engine/viewer.rs` itself is unsafe-free, but
  `apps/desktop` is **not** a blanket unsafe-free zone —
  `engine/displays.rs` (monitor enumeration; CR-3, still open), the
  `bin/e2e_child.rs` test binary, and (ADR-012) `agent/apps.rs`
  (Uninstall-hive registry reads) and `agent/startup.rs` (Run-key
  enumerate/disable/restore) still contain reviewed Win32 unsafe.
  The placement split is documented in `input-windows/src/capture.rs`'s
  module docs. Added 2026-11-27 (ADR-015, owner request; independently
  reviewed): `agent/winctl.rs` (window enumerate / focus / minimize /
  close — listed here retroactively, it dates from ADR-012) and
  `agent/localdesktop.rs` (a one-shot GDI still capture of the primary
  monitor for the assistant's own screen, plus the own-window and
  foreground guards). Input itself still goes through
  `input-windows::SendInputSink`. The still capture is deliberately not a
  `CaptureSource`: it is a single copy made for the model, never the
  real-time pipeline. **Added 2026-12-20 (ADR-021, owner request; see
  `docs/adr/ADR-021-more-computer-control.md`):** `agent/localdesktop.rs`
  grew from the one-shot still to monitor / region / window capture
  (`EnumDisplayMonitors`, `PrintWindow` on a time-limited thread),
  modifiers on clicks, key holds, horizontal scroll, drag buttons and
  pointer moves; `agent/winctl.rs` gained window rectangles, process names
  and arranging; and the new modules `agent/uia.rs` (UI Automation: tree,
  find, press, set text), `agent/launch.rs` (open a file, app or address),
  `agent/clipboard.rs`, `agent/displaysound.rs` (volume, DDC/CI brightness,
  display mode, gamma-ramp warmth), `agent/presence.rs`, `agent/sysctl.rs`
  (services, netsh Wi-Fi, Windows.Devices.Radios Bluetooth, status, and
  the interface, address and route tables behind the radio guard),
  `agent/web.rs` and `agent/stop.rs` (the working-light window and the
  `WH_KEYBOARD_LL` stop key) contain reviewed Win32 unsafe. Each module's
  doc comment says what it touches and why; the crate features each needs
  are listed with a reason in `apps/desktop/src-tauri/Cargo.toml`.

## Workflow for agents

Before proposing code: read this file, `PLAN.md` §4 for your milestone, and
the affected modules. Return: decision, affected files/symbols, contract
changes, risks, tests, and the smallest next patch. Do not expand MVP scope,
restructure another subsystem, or change wire formats silently — request a
contract change from the architecture owner instead.
