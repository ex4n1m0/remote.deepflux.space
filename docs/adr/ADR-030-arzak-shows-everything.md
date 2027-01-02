# ADR-030 — Arzak posts everything: the thinking, the words, the tools

Status: **built and reviewed (2026-12-26); the release record is the
last section.** Follows ADR-005 §1 (the agent panel), ADR-020 (the account server holds the model key) and
ADR-021 (the tool surface and the stop key).

**Note, 2027-01-03 (0.23.0, ADR-034):** what a turn posts to its own pane
now also travels — bounded, and at most once every five seconds — to the
machine, or the owner's browser, that asked for it over a direct message,
and is drawn under the ask there. The pane itself is unchanged.

## The owner's words (2026-12-26)

> "i want arzak to show all the thinking, processing, everything, all
> that happens is posted, not the current behaviour of just showing
> generic titles about what the agent is doing"

## What it was

A turn showed: the person's words, a canned one-line title per tool call
("Looks at this screen", "Runs a command" — the raw name and the first
160 characters of the result on a tooltip), then the final answer. Three
things the model actually produced never reached the pane at all:

* its **chain of thought**, where the upstream sends one — a reasoning
  model (Venice/DeepSeek) puts the thought in `reasoning_content` on the
  message, the proxy passes the whole completion JSON back, and the app
  read only `content` and `tool_calls`. Whether the current model sends
  one at all is a separate question, measured live below: as configured
  on 2026-12-26, it does not;
* its **words written while working** — text the model writes alongside
  tool calls ("I'll look at the screen first") was logged for the model
  but never emitted to the pane;
* its **real tool input** — what the model actually asked for (the
  command, the text to type, the file path) was shown to no one.

## What it is now

Everything a turn does is posted to the pane as it happens:

* **`Thinking`** (`assistant://thinking`) — the model's own chain of
  thought for one step, when the upstream returns one, in a muted
  italic block. Display-only: it never enters the conversation history.
  What is sent back to the model is byte-for-byte the shape that
  upstream verifiably accepts (`content` + `tool_calls`) — this change
  touches no request.
* **Its words while working** — text written alongside tool calls is
  emitted as a normal assistant message, the same bubble as an answer.
* **One card per tool call, filled in place** — `tool_start` opens it
  live with the model's real input (pretty-printed JSON) and a
  `running…` line; the matching `tool_call` (the same `call` number,
  numbered per turn) closes the same card with the tool's real output.
  A long tool — a shell command, a wait for another machine's answer —
  shows what it is doing while it runs. The plain-English head line
  stays (the owner's 2026-11-27 simplicity pass kept its words); the
  raw tool name is the card's tooltip; the old 160-character summary
  and its tooltip are gone because the full text is now in the card.

Nothing else in a turn changed: the model call is still ONE
non-streaming request through the account server (ADR-020) — during the
call itself the pane shows `thinking…`, and the thought, the words and
the calls land when the response lands. Streaming the call
token-by-token is a server-side change (the proxy forces
`stream: false`) and is deliberately not part of this ADR.

### Bounds — honest, not silent

The MODEL always receives the full text of every tool result; only what
the pane (and the bridge's bounded transcript) carries is sliced, each
slice with its true counts: a reasoning block at 8,000 characters, a
tool's input at 600, a tool's output at 2,000
(`[… cut here — first N of M characters]`). A `ui_tree` dump or an
`fs_read` of a large file is not made readable by posting it whole; the
model still sees every byte. The MCP bridge's transcript cap rises with
the denser stream (200 → 400 entries, a whole maximum turn). Two
channels stay unbounded as they always were: the model's ANSWERS and
its narration — they are the model's own words, bounded upstream by
`max_tokens`, never sliced by this app. And the bridge's read-back is
now deeper than its old 160-character summaries — up to these same
slices per event, readable by the same-user `--mcp` process that already
holds the person's own authority (`deepflux_prompt` runs turns with
local-user powers); it stays a local, in-memory, panel-cleared channel.

### The wire

`AssistantEvent` gains `Thinking { text }` and `ToolStart { call, name,
args }`, and `ToolCall` gains `call` and `args`. The serde shape is
internally tagged as before — old readers (the `--mcp` bridge's
`deepflux_assistant`, its drivers) see additive fields and two new
`kind`s, nothing renamed or removed. The pane matches a call's two
moments by `call` number, newest open row first, so a stopped turn's
dangling row is never filled by a later turn's end.

### A row never outlives its turn (a review finding, fixed)

A tool that panics sends no end event, so its row would have read
`running…` forever beside the turn's error card. The turn's own `done`
now closes every row still open, and such a card says `no result — the
turn ended`; should that call's end arrive after the close (events of
one worker thread are ordered, so this is a guard, not an expected
path), it replaces that line with the real result — still one card.
The state updater that fills rows draws its ids outside its body (an
updater must be pure; under StrictMode it runs twice), so row ids may
skip numbers and only their uniqueness is held — by the tests.

## What this ADR does not change

* No model, key, upstream, request body or history shape changes —
  `reasoning_content` is read where it already arrives, not asked for.
  Turning reasoning ON for a model that returns none (the proxy would
  have to pass an effort parameter) is the owner's call, not this ADR's.
* The audit rail keeps its invariant: a tool's NAME only, never its
  arguments (invariant 6). The pane is the person's own screen on their
  own machine; the rail is the record.
* The `--mcp` bridge is untouched: its transcript just gets denser.

## Known and left alone (the two reviews' remaining notes)

* The `thinking…` line and the busy state come from the 2-second status
  poll: the `assistant://busy` handler has never updated state (it
  closes over the mount-time status), so busy can show up to ~2 s late
  at a turn's start and end. Pre-existing.
* Clearing the conversation mid-turn does not stop the running turn
  (the old worker is joined, not killed): the cleared pane keeps
  receiving that turn's events until it ends. Pre-existing; more
  visible now that those events carry thinking, input and output.
* The stream is visual: no live region announces a card filling in or a
  thinking block arriving to a screen reader.
* Arguments the model sends as something other than valid JSON show as
  `{}` — which is what the tool itself then received.
* The card's English head line is monospace in a wide window and the
  app's font in a narrow one — the tool line's styling before this
  ADR, untouched.

## Verification

Window, on the final tree: `tsc --noEmit` clean; `eslint src` clean;
`vitest run` **394/394** in 23 files (the new `assistant-stream.test.tsx`
pins the stream — thinking, narration, open-and-close in place, an
empty output closing its row, the turn's end closing an abandoned row
and a late end replacing that line, a stray end standing on its own —
and `agent-first.test.tsx` pins the card: input and output printed,
thinking muted, `running…` while a tool works, `no result — the turn
ended` on an abandoned one). Rust, on the final tree: `cargo fmt --all -- --check` clean;
`cargo clippy --workspace --all-targets -- -D warnings` clean;
`cargo test --workspace` **676 passed / 0 failed / 43 ignored** across
20 test binaries (new unit tests pin the bounded cut's honesty,
`reasoning_of`, and the two new wire shapes). The Commander's
relay-backed tests count as passed in that run only because they skip
themselves without a relay script, so they were run again for real with
`DEEPARZAK_RELAY_JS` naming the relay service (the tracker repository's
`services/deeparzak-relay/relay.js`): `commander::` **94 / 94**, 17 of
17 relay tests.

(Clashes: clippy and the 558 app tests above ran on this tree before a
whitespace-only rustfmt of the live test's new lines.)

**Measured live (2026-12-26, the live model test on the release tree):**
one real call through the account server — this machine's stored
session, the whole tool list (69 tools) — was answered in 2 s, and the
message carried the fields `audio, content, function_call, refusal,
role` and NO `reasoning_content`. So with the model as configured that
day (Venice `deepseek-v4-1-flash-1214`, the proxy sending no reasoning
parameter) the thinking blocks do not appear: the pane posts everything
the model sends, and the model sends no thinking. The words while
working and the tool cards do not depend on it.

**What turning the thinking on would take (the owner's call; not built):**
the account server's proxy would have to ask the model to think (Venice:
`reasoning_effort`, or `reasoning.effort`). Because this model reasons
in tool-call turns too, the app would most likely also have to send each
turn's `reasoning_content` back with its assistant message (DeepSeek's
own API requires it; unverified through Venice) — a change to what goes
TO the model, of which this ADR deliberately made none. And it is paid
for in time and tokens: reasoning counts against `max_tokens` (the app
sends 4096) and against the owner's key. A follow-up of its own, with
its own live test.

## The release record (0.20.0)

Released 2026-12-26, 23:18 (+08:00), on the owner's word "release".

* **App repo, `feat/deepclaw`:** `64bea2b` (the feature, 16 files) and
  `b5c8094` (`release 0.20.0`), the tag `v0.20.0` on it.
* **Installer `Deeparzak-0.20.0-x64-setup.exe`: 7,484,862 bytes, sha256
  `bea0a589d868f369fc51afb818eb1104c195c5ec56d561fd7e0cd704269d2344`**
  — built locally with `deeparzak-installer-build.sh`; the release binary
  and the window bundle were checked to carry the new strings before
  anything was published.
* **Tracker:** the manifest is `1c1f09c` on the release line, deployed
  from the linked worktree. **Production
  `tracker-f5eltw3ct-timedivision.vercel.app`**, aliased to
  `remote.deepflux.space` and `modelswarm.deepflux.space`. **Rollback
  point: `tracker-ersovvps6-timedivision.vercel.app`** (0.19.1) — `npx
  vercel rollback tracker-ersovvps6-timedivision.vercel.app --scope
  timedivision`; a 0.20.0 app works on it, since nothing server-side
  changed. The deploy's own log: 17 migrations, every one skipped as
  already applied.
* **Verified from production:** `latest.json` byte-identical to the
  committed file; one whole download of the installer at the manifest's
  own address, hash and size equal to the manifest's; the landing names
  0.20.0 and links its installer; the 0.19.0 installer a 404 on both of
  its paths, the 0.19.1 one still served.
* **Gates on the released tree:** window type check and lint clean,
  vitest 394/394; Rust format and lint clean, `cargo test --workspace`
  676/0, the Commander group 94/94 with the relay service, the app's own
  558/0 after the live test's new lines; tracker type check clean,
  vitest 514 passed (18 Postgres ones skipped without the database).
* **Not verified:** the owner's own screen after the in-app update. And
  the thinking blocks will not appear with the model as configured — the
  live measurement above — which is the follow-up this record ends on.
