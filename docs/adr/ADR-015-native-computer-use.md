# ADR-015: Native computer use — the assistant operates its own screen

- Status: Accepted (owner request, 2026-11-27); revised the same day after
  an independent security review and a correctness review.
- Deciders: the user (owner) — 2026-11-27 "give it power, agent computer
  use"; the direction behind it, 2026-11-25: "the idea is that the agent
  takes the prompt from the human, send the prompt already re formated to
  the other agent … and the other agent executes the request, this is why
  the app needs native computer use".
- Relates to: ADR-004 (agent control, the remote `screenshot`/`click` tap),
  ADR-005 (the assistant loop), ADR-011 (the powerful agent — admin
  posture, full-machine tools), ADR-013 (P3 agent-to-agent routing).

## Context

Until now the assistant's eyes and hands were for the *other* machine
only: `screenshot`, `click`, `type_text`, `press_key`, `scroll` ride a
live remote session and address the peer's screen. On its own machine the
assistant had window tools, shell, files, processes — but could not see
its own desktop or click on it.

That is the wrong way round for the product's core flow (human → local
assistant → remote assistant executes on its own machine). The first live
agent-to-agent test on 2026-11-25 proved it: a shell task passed, and the
desktop task ("open Notepad and type") failed because the instructed
machine's assistant had no native way to operate its own screen. It fell
back to `run_shell` plus PowerShell `AppActivate`/`SendKeys`, got stuck
on a modal dialog its own attempt had raised, and both assistants ran out
of steps.

## Decision

1. **Seven own-screen tools**, named with a `local_` prefix so no model
   can confuse them with the session tools:
   `local_screenshot`, `local_click` (single / double / triple, three
   buttons), `local_type_text` (Unicode, newline = Enter, at most 100
   lines / 4000 characters per call), `local_press_key` (named keys, one
   letter or digit, `modifiers` for shortcuts, `count` 1–3),
   `local_scroll` (notches, at a point or at the pointer), `local_drag`,
   `local_wait` (≤ 30 s). The unprefixed tools keep meaning "the OTHER
   machine in the live session"; every description of either set says
   which screen it acts on.
2. **Seeing = a GDI copy of the primary monitor**, converted by the pure
   helpers in `node_runtime::screenshot` (downscale to a 1600 px long
   edge, JPEG q80 — the same limits as the remote screenshot, so both
   address a comparable pixel space). Every call is a fresh picture; the
   result also names the pointer position. It is a one-shot copy for the
   model, not a `CaptureSource`, and never touches the real-time pipeline.
3. **Acting = the product's own injector.** Input goes through
   `input_windows::SendInputSink`, the invariant-7 trait implementation
   the host role already uses for remote control: wire-normalized
   coordinates, held-state tracking and the release-all safety path are
   the product's, not a second implementation. A fresh sink per tool call
   sits inside a drop guard that calls `release_all` — up to three times,
   since a key left down outlives the sink.
4. **The assistant never operates its own app.** Three guards, all inside
   the tool layer, all re-evaluated before every group of events a plan
   sends (the desktop can change under a running plan):
   - no click, drag or scroll aims inside a window of this process — its
     top-level windows and the popups owned by them (`WindowFromPoint`
     → `GA_ROOT` / `GA_ROOTOWNER` → owning pid); for a drag both ends
     count. The guard tests the pixel the sink will actually hit
     (`normalized_to_px`), not a rounded neighbour;
   - no typing and no keys while this app's window is in the foreground —
     except the chords that hand control to Windows itself (the bare Win
     key and Win chords, `ctrl+escape`, `alt+tab`), because that is how a
     task starts right after the human typed it into this app;
   - nothing at all while a consent prompt is on screen unanswered. The
     engine says whether a prompt is up (`host_state ==
     ConsentPrompted`); the trust state says whether it was answered.
   The window tools (`windows_list`, `window_focus`, `window_minimize`,
   `window_close`) no longer see this app's own windows either.
5. **Available to every turn, including remotely-woken ones.** Acting on
   THIS machine is what an instructed assistant is for; the origin guard
   (ADR-013 P3 FIX 1) is unchanged — `fleet_run` and `schedule` stay
   forbidden on Remote turns.
6. **A turn that can finish a desktop task.** Step budget 16 → 40; one
   extra request past the budget asks for a report instead of ending the
   turn with nothing to say; only the three newest screenshots stay as
   images in the replayed log; nothing is trimmed mid-turn, and a trimmed
   log restarts on a turn boundary. An instructed assistant that fails,
   that ends without an answer, that has no key, or whose turn could not
   even start (busy, wake budget spent) answers the machine that asked;
   the requester collects the answer with one blocking `chat_wait`
   instead of polling. `Clear` no longer waits on the UI thread for a
   running turn to end. The assistant's Base URL must be `https://` (or
   `http://` to this machine): every request carries the key and, now,
   pictures of the screen.

## Non-goals

- The `--mcp` stdio bridge does not gain own-screen tools. It is a second,
  external-agent surface; widening it is a separate decision.
- Multi-monitor aiming: the primary monitor only, which is what
  `MonitorRect::primary()` confines the injector to as well.
- No OCR, no accessibility-tree reading, no element addressing. Pixels
  and keys, as a person at the keyboard.

## Failure analysis

| What can go wrong | Why it is bounded |
| --- | --- |
| The assistant clicks something destructive by mistake | Same authority it already has through `run_shell` and `fs_delete` (ADR-011): a misclick is not a new class of power. Tool calls stay on the audit rail (name + outcome — refusals as `denied`, failures as `error`). |
| A remote instruction drives this machine's own screen | Already true through shell and files on Remote turns (ADR-013 accepted residual). The guards in decision 4 hold for remote turns identically. What is genuinely new: a Remote turn, and anything on the screen that fools the model (prompt injection in a page or a dialog), can now also work a logged-in browser or mail client through its normal interface. That is the feature. |
| The assistant approves its own consent prompt | The prompt appears with the app window pulled to the front. From then on every further group of a running plan is refused (consent guard), so a queued Enter cannot land on "Allow once"; mouse aims inside the app's windows are refused outright. Residual: a single event group already handed to Windows in the instant the prompt appears. |
| Typing lands in the wrong window | Refused while this app is in front; elsewhere the next `local_screenshot` shows it. |
| Screen content reaches the model provider | Inherent in looking at the screen: a screenshot is sent as an image to the configured provider, as the remote screenshot already is. No image crosses Tauri IPC (invariant 1): the panel receives text only. |
| A locked workstation, the UAC secure desktop | `SendInput` cannot reach the secure desktop from any user process; a still capture shows the user's desktop. Not verified on a live locked machine. |
| A stuck modifier or button after a failed step | The drop guard calls `release_all`, up to three times. If Windows itself keeps refusing the release (secure desktop), the key stays down until a later local input or the session's all-keys-up. |
| A huge or corrupt screen metric, a runaway text | Capture refuses above 8K; the screenshot is capped at a 1600 px long edge; a typed text at 100 lines / 4000 characters per call. |
| A turn loops on GUI steps | 40 steps, then one report-only request; images in context capped at three. |

## Known limits

- **In-session replies are matched by position, not by id.** The live
  chat wire carries no correlation id (the sealed inbox does, for
  `fleet_run`). An ask of ours is read as answered by the next
  agent-authored line from that machine, for ten minutes
  (`ASK_REPLY_WINDOW_MS`); after that it is presumed lost and a later
  arrival is treated as the instruction it probably is. An instruction
  from the peer that arrives while our fresh ask is still unanswered is
  read as its answer. A wire-level marker would remove the ambiguity; it
  is a protocol change and needs its own decision.
- An agent-sent instruction is recorded as `"to-agent"` (like the human's
  own "address their assistant" line), so its answer is read as an
  answer and does not wake a new turn. The panel labels both the same
  way ("you → their assistant").
- `fleet_run` still collects replies for 90 s — short for a desktop task.
- A reply that has to fall back to the plain inbox (the session dropped
  mid-task) lands as a human-visible line; `chat_wait` does not see it.
- Some Win chords do act on the foreground window (Win+arrow snaps it).
  Snapping this app's own window is harmless and not prevented.

## Consequences

- The agent-to-agent desktop task that failed on 2026-11-25 has a direct
  path: look, click, type, look.
- A human asking their own assistant to do something visual on their own
  PC gets the same tools.
- Fixed alongside, from the same live test: command arguments were
  dropped silently unless their keys matched the Rust field names — the
  assistant key and Base URL never saved through the dialog (camelCase
  keys against snake_case fields). `tests/command_args_wire.rs` now reads
  `ipc.ts` and checks every typed command argument against the keys the
  frontend really sends. (Monitor selection was briefly suspected of the
  same bug and cleared: that call is snake_case on both sides.)
- The consent-timeout cooldown never ran (the engine names the role
  `host`, the caller compared with `Host`). It now runs for real timeouts
  only — a prompt the requester cancelled puts nobody on cooldown. The
  controller's request wait outlasts the host's 30 s consent prompt, so
  the whole window is usable and an unanswered prompt comes back as an
  explicit "no one answered".
- Not validated between two real machines at the time of writing: that
  needs the kit build and the owner's laptop.

## Addendum — a machine without a video encoder can still host (2026-11-28)

Found by the three-machine fleet run: laptop 2 (`DESKTOP-3JEQ9R2`) has no
H.264 encoder that starts (Windows without Media Foundation), so the
host's encoder probe failed and the host role never started. Such a
machine could connect out, but could never be the host of a session — and
so could never pair with a machine that was not hosting itself.

Now a failed encoder probe shares the machine anyway, with no picture:
its capabilities carry the displays and no encoder, nothing is captured
or encoded (the pipeline never starts), and control, chat, the assistant,
screenshots and the pairing ceremony run on the data channels. The engine
says so once ("sharing without video: …"). Agent sessions, which ask for
no video anyway, are unaffected. Every start probes again, so a machine
whose encoder recovers streams at its next share.

Validated live the same evening (this computer → laptop 2, kit build
c7f866e): the session connects and stays up, laptop 2's assistant runs an
instruction sent over it, and the remote `screenshot` fails — no frame is
ever decoded. A machine like laptop 2 is therefore worked with through its
own assistant, not by looking at its screen from elsewhere.

The other direction had a bug of its own, found by the same run: when
laptop 2 was the CONTROLLER, its viewer window could not be created, and
the engine counted that as "the user closed the window" and disconnected
at once — so a machine that cannot open the viewer could never hold a
session it started. A window that cannot be made is no longer a closed
window:

- the session goes on without the picture — decoding, screenshots and
  chat never needed the window;
- it is raised once, as an error that stays until it is dismissed, with
  the reason; the panel says so where it used to say "Opening the viewer
  window…" until the session ends;
- no input is sent from such a machine: control follows the screen (the
  0.11.2 rule), and no screen is shown;
- `screenshot` against a machine that shares without video says that
  instead of "no live session" (the other machine's capabilities now say
  whether it sends a picture), and so does a chat-only agent session.

Validated live (2026-11-29, kit build 076c01a): laptop 2 as controller
held a session to laptop 1 for its whole length and took a 1600x900
screenshot over it.

A second bug surfaced in the review of that fix: the screenshot slot
handed back the PREVIOUS capture when no new frame arrived — on a timeout
or a failed capture. Against a machine that shares without video, after a
session with one that has video, that was the last machine's picture,
returned as fresh, and a click used its coordinates on the new machine.
A request now gets its own shot or nothing (`ShotSlot::capture`, tested).

## Errata — two assistants answering each other for good (2026-11-29)

Seen live on the three test machines after a night of fleet runs: from
00:56 the assistants kept answering each other, a model call every 5.5
seconds on each side in turn, until the kits were stopped at 01:41. The
stored conversations show it plainly — "Acknowledged — nothing to execute
here either", "Agreed — loop closed on this side too", then
"FAILED — could not complete the instruction…" ping-ponging between
them, 476 times on one pair.

The wake rule was: an agent-written arrival wakes the assistant unless
this machine has a question of its own still waiting for its answer. An
ANSWER is agent-written too, and so is a refusal to take an instruction —
so an answer that arrived where no question was pending (a fleet id that
had expired or belonged to another machine's call) was taken for a new
instruction, answered, the answer was taken for an instruction on the
other side, and so on; once both wake budgets were spent the refusals
kept it going by themselves.

Now:

- an assistant's answer or refusal carries a reply mark inside the sealed
  payload (`ChatPayload::reply`, additive-optional) and never wakes;
- a refusal is recognised by its text as well, so a peer that predates
  the mark cannot start it again (the live chat wire carries no mark);
- a machine sends any one peer at most one "not taken" reply a minute (a
  report about a turn it did take always goes out; a clock that stepped
  back does not silence it);
- the refusal says what stopped it (then "too many instructions in the
  last 10 minutes"; since the emergency stop below, "more than 20
  instructions in the last 10 minutes"), not "try again in a minute";
- text that imitates a refusal is refused where it is written — the
  `chat_send` tool, `fleet_run`, the window's command — because on the
  other side it would be shown but never acted on.

The independent security review of the fix confirmed the endless loop
closed on every channel and build pairing it constructed, and left one
residue: over the live chat wire an answer is kept quiet by the question
rule only (the wire carries no mark), so an answer that arrives more than
ten minutes after its question, or after a second question was sent
without waiting, still woke.

**Closed the same day** — the owner asked for the wake limit to go, and
that is only safe once no channel can take an answer for an instruction.
The session wire's message layout cannot grow without a version bump
(which would stop new and released builds from talking at all), so the
reply mark rides at the very start of the body instead: two invisible
format characters (`protocol::chat::LIVE_WIRE_REPLY_MARK`). A new
receiver strips them and knows the line is a reply; a released build
shows the body as before (format characters print as nothing). Only an
assistant's own replies carry it.

**The wake budget is now an emergency stop, not a usage limit**
(`PEER_AGENT_WAKE_LIMIT` 4 → 20 per 10 minutes, machine-wide). Nothing a
person does reaches it — a fleet call is one wake per machine. It stays
for a pairing with a build that predates the marks, where a late answer
can still wake, and so that a loop of a kind not yet seen cannot run on
the owner's key.

**Verified live the same day** (kit build `1617d85`, which is this change
on the kit branch; three machines, remote instructions on). "To all" from
laptop 1 reached both other machines (15.6 s); "to one" reached laptop 2
only (9.4 s); an in-session ask with laptop 2 as controller got laptop
1's assistant's answer over the session (11.0 s). Laptop 2 took six
instructions within 75 seconds — more than the old limit of 4 in 10
minutes allowed — and answered each. Then five minutes with nothing sent:
no conversation on any of the three machines was written after the last
instruction, and no app logged a "wake budget spent" line. The check read
the time of the newest entry of every stored conversation, not only line
counts: the laptop 2 ↔ this computer conversation sits at its 500-line
cap, where the count stands still while the file changes.
