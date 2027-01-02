# ADR-034 — The agent works in silence, and an ask shows its work

Status: **released as 0.23.0 (2027-01-03).** Two rulings of the owner's,
2027-01-02, in one release. Follows ADR-021 (the brake) and ADR-030 (Arzak
posts everything).

## The owner's words

> "i want to remove the yellow bar at the remote desktops, this is not
> needed, work silently is better"

> "also noticed that when i make a question directly into the remote pc we
> don't get any progress indication, see if we can get the thinking text
> back to the user so that we can see progress, even if its just updated
> every 5 secconds will be better than nothing"

## 1. The strip is gone; the brake stays

From ADR-021 (2026-12-20) to 0.22.1 a small always-on-top amber strip sat at
the top of the primary monitor while a turn ran: "Deeparzak's agent is
working on this computer — press Esc 3 times to stop it", counting the key's
presses down (0.21.0) and turning red for four seconds after a stop. It was
the one visible sign that an agent which can drive the whole computer is at
work.

The owner ruled it away. `agent/stop.rs` now holds the brake and nothing
else: the low-level keyboard hook on its own thread (a low-level hook needs
a message loop on the thread that installed it), three Escape presses within
two seconds, the brake with its reason (`StopReason`), `begin_turn`, and
`working(on)`. No window class, no window, no painting. A test reads the
module's own source and fails if a window call comes back.

What does not change: Esc ×3, the Stop button, Clear, and a stop sent from
another computer of the account brake exactly as before, and every stop
still says what stopped the turn — in this machine's pane, and in the reply
to the machine that asked. A run whose keyboard hook could not be installed
still promises no key (the model's instructions name it only while it is
armed) and the Stop button works all the same.

What is lost, by the ruling: the person at the keyboard of a machine whose
agent is working gets no sign of it on the screen and no count of their
presses. The turn ends at the third press all the same, and the pane in the
app says what stopped it. One behaviour differs in a run without a hook:
that thread now ends instead of waiting on a window's message loop — there
is no window to serve.

One thing mended on the way (found by review, there since 0.21.0): a worker
that died with a turn's flag still up left the brake armed for a turn that
was not running — three Esc presses with nothing running armed it, and the
next turn was refused as stopped. The stuck flag's light was its visible
sign; with nothing drawn it would have been silent. `BusyGuard` now gives
the flag back as the worker goes.

## 2. An ask shows its work

Until now a direct ask (ADR-019 step 3) travelled as one sealed message and
only the final answer came back. The machine that was asked showed
everything in its own pane (ADR-030: the model's words, each tool call's
start and result); the one that asked saw a line that waits.

### On the wire

A fifth role beside `ask`, `reply`, `not-taken` and `stop`: **`progress`**.
Its `call` names the ask; its `text` is a JSON array of events — as many as
fit one message **as it travels**, and never more than sixty-four
(`agent_dm::pack_progress`, under the module's 8 KiB):

| `kind` | carries |
| --- | --- |
| `started` | the machine took the ask up |
| `thinking` | the model's chain of thought, when the upstream sends it |
| `words` | the model's words written while it works |
| `tool_start` | `call` number, the tool's name, the model's real input |
| `tool_done` | the same `call` number, the tool's real output, bounded |

A build from before 0.23.0 reads the role's word as no role of its own and
drops the whole message — the reader's rule since step 3. Nothing wakes, and
nothing is written to a conversation, on either side.

### The machine that was asked

While a turn that a **direct ask** started runs on the worker thread, what
the turn posts to its own pane is kept for the asker (`agent::TurnProgress`):
the four kinds above and nothing else — not the ask as it arrived, not the
busy flag, the end, a failure, a question put to the person here, and not
the final answer (that is the reply).

Each text is bounded for the wire in **bytes** (`agent::progress_of`: 1,000
of words or thinking, 600 of a tool's input, 800 of its output, 120 of a
tool's name; past it the longest start that fits, on a character boundary,
and an honest line about the cut). In bytes on purpose: one event, written
as JSON, must always fit one message whatever its characters — a character
is up to four bytes, one that JSON escapes becomes six, and the batch is
escaped once more as it travels as one text (seven a character, the most a
byte can cost) — so the first event of a batch, which always goes, is never
one too large to send.

The pace is the owner's: **one message every five seconds at the most**,
the first (`started`) sent the moment the turn begins so the asker sees its
ask was taken up, and whatever is still held goes **once more, right before
the answer**. What happens between two messages is not lost — it goes with
the next. The five seconds are kept by a **timer thread of the turn's own**
(`agent::watch_progress`): what waits goes five to five and a half seconds
after the last message went, whether or not anything more happens in the
turn — a long tool posts nothing while it runs, and without the timer its
start, and all kept before it, waited for the tool to end (a review's
finding: "every five seconds" was "at the next event"). The thread holds the
progress weakly; the turn's end takes it, and the thread finds nothing and
ends. All sending is done with the progress held, so two threads never send
the same events and the timer sends nothing after the reply. A send that
fails is not retried on a timer — only past a message that went does the
timer act; the next event tries, as before.

The message takes the answer's own road: the chat identity the ask came
from, looked up without being forgotten (the reply still takes it), and to
a browser of the account only while it is still listed — as `send_reply`
does. It waits ten seconds for its conversation to open and no longer: it
says what happens now, and the answer is coming the same way.

**By which road** (`agent_dm::progress_road`). The chat node says, per
party, when a connection opens and closes — and, since this release, a
close says "connected" while another connection to the same party remains
(a re-dial). The app began listening to that (`human_chat.rs`,
`is_connected`), for over a connection a frame goes straight to its party
and nothing else is asked.

By mail — no open connection — each progress message costs the asker's
mailbox **two items**, the invite and then the frame, and that mailbox
keeps but its newest thirty-two items, which only the asker empties (a
reviewer found the second item: before it the cost was counted as one). So
by mail, progress goes:

* **only to an asker that takes it** — a browser of the room while it is
  around (an open tab reads its mailbox by itself; a closed one never does
  again, and stays listed as long as its sign-in stands:
  `account_directory::browser_around`); the one machine that proves the
  identity only from a build that reads the role and drains fast while it
  waits for an answer (`build_takes_progress`: 0.23.0 or later) and was
  heard from lately (`peer_online`). Either one also in the ask's first
  twenty seconds, when the ask itself vouches for its asker: a computer
  that came online and asked at once is not in a list read a minute ago,
  and a tab reopened just now is "around" only once its stamp has grown. A
  build from before drops the role as nothing and would have nothing of
  it but its other mail pushed out. Anything else is not mailed: here
  "unknown" is not answered on;
* **only while the ask is young** — its first two minutes
  (`PROGRESS_MAIL_SPAN_MS`). At the pace by mail that is eight messages at
  the most, and an asker that went dark right after asking (a lid shut) is
  said off by the list only within its window and a read of it: without
  this bound its mailbox had the whole of its thirty-two items of one ask;
* **no oftener than one message every fifteen seconds** for one ask
  (`PROGRESS_MAIL_EVERY_MS`). A send that meets a busy slot before its
  first message is HELD (`agent::Went`): the batch goes back, whole, and
  goes with the next one — a focused review found it thrown away, and each
  message by mail then carrying a single event. The rest of a batch, past
  its first message, is not kept. The turn's last batch, right before the
  answer, goes whatever the spacing and the ask's age, its first two
  messages (`PROGRESS_MAIL_LAST`), as an answer does: it is the batch the
  trail's open rows wait for.

So the owner's five seconds hold where nothing is in the way — over an open
connection, for as long as the turn runs; by mail it is fifteen, for the
ask's first two minutes and its last batch. The machine that asked, for
its part, drains its mailbox **every five seconds, not once a minute, while
it waits for an answer from a machine it is not connected to**
(`agent_dm::asks_outstanding`, read by the one hook the chat node asks for
its cadence — `human_chat.rs`).

### The machine that asked

A `progress` message is shown only for an ask **this machine made, to the
chat identity that sends it, and while that ask is still open** — its
answer closes it (`agent_dm::progress_arrived`; before a restart by the
asks it remembers, after one by the ask's own line in the conversation).
For five seconds after its answer too: the answer and the last of its
progress travel the same road microseconds apart, each on a task of its
own, and which is handled first is not ordered (`answered_lately`) — a
review found the last batch thrown away behind the answer, and a second one
the two seconds it first had too tight for a busy pool of tasks (it is
asked of call and asker alone, and a frame the transports deliver again is
dropped before either handler). The rate is asked **before** the lookup, so
a stream to no ask of this machine costs no read of a conversation. At most
sixty messages a minute from one machine (a second review: at thirty a
tool-heavy turn's own two or three messages a send were dropped), at most
sixty-four events in a message, and no event with more text than one ever
carries (4,000 characters, a name 200 — far over what a sender writes):
the rest is dropped, for nothing is shown by flood.

The window keeps the trails **in memory alone** — by machine, by ask — as
the local Arzak pane keeps its own cards. They are the work moving, not
lines of the talk: nothing of them is written to a conversation, and nothing
is left over after a restart. Under the ask's line, in "Arzak on ‹machine›":

* while **that ask's** answer is waited on, the trail says **working…** —
  each ask by its own lines (`openAskCalls`: a `to-agent` line's id, until a
  line of the same id — the answer, or the line saying it was not sent —
  closes it). Two asks may be out at once, and one's answer closes its own
  only (a review's finding: the newest ask's state was every trail's);
* the model's words as text, its thinking in italics;
* each tool call as one row that fills in — the start opens it with the
  model's real input, the result closes it; after the answer a row still
  open says "no result — the answer came first";
* after the answer the rows stay, as the record of how it came.

Nothing is drawn until the other machine says something: a machine on an
older build sends none, and the box waits as it always did. A Clear hides
the ask's line, and its trail with it. The log follows a growing trail only
while the person is at its end — scrolled up to read what came, it stays
where they put it.

### The website client

The owner in a browser can ask a computer too (ADR-032), so `/remote` reads
the same role and draws the same trail under the ask (`lib/browser/progress.ts`,
`view.ts`, `node.ts`; `app/remote/chats.tsx`). A batch is read strictly —
the exact fields of each kind, no more text than one carries — and kept only
for an ask of this browser's that is **unanswered**: not for the ten minutes
an ask is good for (an ask's turn may begin minutes after it was made and
then run as long as it does; a review found the trail dropped at minute ten
while the pane still said "working…"). Each trail is open by its own ask,
as in the app; the log follows only at its end; and the list's keys tell an
ask and its answer apart (they share the ask's id — from before this
release, a console warning and an ill-defined row for the trail).
`/remote` keeps its CSP (`style-src 'self'`): the trail's look is classes in
the stylesheet.

## Security, in short

* Who may send a progress message is who may send an ask's answer: a chat
  identity the account server names as a machine of this room, or a listed
  browser, proven by its own key (`talker_of_chat`) — the gate of every
  direct message.
* It wakes no assistant, writes no conversation, and is matched to nothing
  but an ask the receiver made. Its content is drawn as text (React's own
  escaping; no inline style under the site's CSP).
* Bounds on the receiver, each with its own list so one takes none of
  another's room: sixty a minute per machine, asked before any lookup;
  sixty-four events a message; no text longer than a sender of this build
  writes. The window keeps the newest 200 events of an ask and the newest 20
  asks of a machine; the site the same.
* What text now leaves the machine: the model's words and thinking, each
  tool's INPUT (up to 600 bytes — a password an agent types on the asked
  machine is on the asker's screen, as it is on the asked machine's own
  pane since ADR-030), and up to 800 bytes of its output — to the machine
  (or the owner's browser) that asked, over the account's sealed direct
  message. The asker already received the final answer; a tool's output may
  hold file contents a tool read, so this is more of the machine's own data
  reaching the owner's other machine than before. It is the owner's standing
  wish that Arzak shows everything, carried to the one who asked; masking
  what a typing tool sends would be the owner's call, not this release's.
* What may travel by mail is gated at the sender ("By which road", above):
  an asker that does not take the role, or does not read its mailbox, gets
  none — a mailbox is a bounded buffer other mail needs.
* The agent layer reaches the direct-message module through one name more,
  `agent_dm::send_progress` (the structural test's allowlist); it carries a
  batch of the layer's own events and draws no reply.
* The brake: no change to who may stop a turn or what a stop says. The
  strip's removal takes no guard away — the strip showed; the key, the
  button, Clear and the account's stop act.

## Known, and left

* A trail says "working…" for as long as its ask is unanswered — if the
  asked machine restarts or updates mid-turn and no answer ever comes, until
  a Clear. The box's own wait line has always had the same gap; with two
  asks out, the first answer also ends the box's wait and disables its Stop
  while the second trail still says so (the Stop's rule is the thread's,
  from 0.21.0).
* An asker on this build that goes dark right after asking — a lid shut —
  is said off by the account's list only within its 150-second window and a
  read of it. The ask's age bounds what reaches its mailbox first: by mail
  at most eight messages in its two minutes, the last batch's two besides —
  twenty items of thirty-two at the very most, where a focused review
  counted thirty-two before the bound. The answer, the newest item, is never
  pushed out. A computer that came online and asked at once gets no
  progress by mail for up to a minute if the list is stale after its first
  twenty seconds: then the list's word stands.
* A connection that drops between the app's reading "connected" and the
  node's sending puts that send by mail ungated — several messages if the
  batch was large; and a direct frame that fails in flight is handed to the
  mailbox by the node two ticks later, as every frame is. One send's worth
  at the most, and only then.
* The website reads its mailbox at its own pace — eight seconds while the
  tab is visible and active, otherwise thirty — so a trail there moves at
  that pace, whatever the sender's.
* The two receivers differ on input this build never writes: the Rust
  reader ignores a field it does not know, the website refuses the whole
  batch; nothing unsafe is shown either way.
* A machine whose clock runs more than `ONLINE_WINDOW_MS` ahead of the
  account server's is read by every other machine as off, and so gets no
  progress of its asks by mail — as it already got no warmed connection;
  the answers travel all the same (`peer_online`'s own doc says so now).

## Reviews

Two passes, each by two independent reviewers (correctness; security and
reliability), read-only, on the diff and the tree.

**The first pass** found four things worth fixing and they are fixed above:
the five seconds kept only by the next event (the timer thread); more than
sixty-four small events packed into one message that both receivers then
dropped (the packer's cap); the last batch thrown away behind the answer
(the grace); the trail's open state read from the newest ask alone (each ask
by its own lines). Its notes: the website's ten-minute bound; the rate
counted after a file read; a stale list saying a just-arrived asker is off
(the ask's first minute); the wire's double escaping (the byte caps and the
budget measured as it travels); the log jumping to the end at every batch;
the website's shared keys; and the worker's stale brake flag. All taken.

**The second pass** ran on the frozen tree. Both reviewers said "ship";
between them one thing was worth fixing before the release was called done,
and it is: every progress message that travels by mail takes TWO items of
the asker's mailbox (the invite, then the frame), so a long task mailed to
an asker not reading its mail — a closed browser tab, a laptop whose lid
was shut, a computer still on an older release — could push that machine's
other mail out. The road is now read off the node's own word about who is
connected ("By which road", above), and by mail progress goes only to an
asker that takes it, no oftener than one message in fifteen. Its notes,
taken: the grace widened to five seconds; the receiver's cap raised to
sixty; the turn's progress begun outside the thread-local's borrow; the
drain's fast pace kept only for an ask at a machine not connected. Left:
"Known, and left", above.

A third, focused pass by one reviewer read that last change alone — the
road, the slot, the "connected" bookkeeping — and found in it one thing
worth fixing, which is: by mail, a send that met a busy slot threw its
whole batch away, so after `started` each message carried a single event
and the turn's last batch was usually empty. A held send now keeps its
batch (`agent::Went`), and a test runs that rule with a stand-in for the
sender. Taken with it, from its notes: by mail only while the ask is young
(two minutes) — a dark asker's whole mailbox was still in reach; a browser
tab just reopened gets its ask's first moments, as a computer just online
does; a node's close says "connected" while another connection to the same
party remains (the core crate's event, one line); the "connected" set is
cleared wherever a node is torn down, not only where a new one starts.
Left: "Known, and left", above (the ungated race is one send's worth, not
one message).

## Verification

Written from the logs of the gates run on the release's tree, and from the
site after the deploy.

* **Rust** — `cargo fmt --all -- --check` clean; `cargo clippy --workspace
  --all-targets -- -D warnings` clean; `cargo test --workspace` with the
  Commander's relay script behind `DEEPARZAK_RELAY_JS` (the relay-backed
  tests run, not skipped): **810 passed, 48 ignored, 0 failed** — the app's
  633 unit tests and its four integration suites (among them the structural
  isolation test with `send_progress` on its allowlist), the core crate's
  suites, and the relay-backed ones.
* **The window** — `tsc --noEmit` 0, `eslint` 0, `vitest run` **490
  passed** (473 before, 17 new).
* **The site** — `tsc --noEmit` 0; `vitest run` with a real local Postgres
  (a fresh throwaway cluster: a temp cleaner had removed folders from the
  old one): **68 files, 1018 passed, 1 skipped** (the opt-in live store
  probe, as always); `next build` clean.
* **New tests that pin the risky paths** — the brake's chord, the key's
  held-press rule, the silence (a source walk); the role's wire shape and
  that a build before drops it; the batch's budget as it travels and its
  order, its cap at sixty-four, and the largest event a sender writes
  (control characters and four-byte ones, at every cap) fitting one message
  whole; the receiver's ceiling; the sender's filter (thinking, words, tools
  — and none of the rest) and its byte bounds that never split a character;
  the worker's begin/flush order, the timer, and every send under the lock
  (read from the source); the receiver's "only for an ask of this machine,
  and the answer still takes it", its grace after the answer, its rate
  before the lookup, the ask's first moments, the road by mail (who takes
  it, the young ask, the slot, the last batch's two) and the fast mailbox
  drain while an ask is outstanding at a machine not connected — and the
  held batch, RUN with a stand-in for the sender; the trail's rows, each
  ask open by its own lines, two asks in a row, the log that stays where the person scrolled,
  and that nothing is drawn before the first word; the ask's id kept when
  the backend's line takes the typed copy's place; the website's strict
  reader, its trails kept past ten minutes, open by their own ask, and
  drawn under the ask, through the sealed-frame harness and the page's own
  render.
* **Not verified by me:** a live ask between two real machines on 0.23.0
  with the trail seen on the asking machine's screen, and the same from a
  browser. The path is the one the owner's machines already use for the ask
  and its answer; what is new on it is a fifth role the old builds drop.
  The owner tests once it is live.

## The release record (0.23.0)

Released 2027-01-03 (02:14–02:31 +08:00), under the owner's standing
order to ship without asking at each step; the number was the owner's own
choice, asked once (a feature takes the second number: 0.18 to 0.22).

* **The app** — `feat/deepclaw`: `15b9321` (the change, 27 files) and
  `c50a788` (the version, in `Cargo.toml`, `Cargo.lock` and
  `tauri.conf.json`); tag **`v0.23.0`** = `c50a788`; both pushed.
* **The installer** — `Deeparzak_0.23.0_x64-setup.exe`, built by
  `deeparzak-installer-build.sh` from the working tree, which equalled the
  tag on every build path before and after (`git diff v0.23.0 -- crates
  apps/desktop Cargo.toml Cargo.lock` printed nothing): **7,547,316
  bytes**, sha256
  `3c7f6d4d82d9882fee7d4fc7dcc2f7aaab05566ce5e285066d0283ed80fc9610`,
  FileVersion and ProductVersion 0.23.0. The first build of the day, on
  the warm cache, died before any of this change's code compiled: a temp
  cleaner's pass of 2027-01-01 had removed generated files from the
  release cache under `%LOCALAPPDATA%\Temp` (the sqlite bindings'
  `bindgen.rs`, among five folders) while cargo's record still called the
  steps fresh. Nothing wrong was built. The cache's release half was
  removed and the build run cold (cargo: 3 m 52 s); the script now does
  that itself and refuses a tree that is not as committed under the
  build's paths.
* **The site** — the tracker: `42536e0` (the browser client's trail) and
  `f74fa43` (the manifest), on `feat/browser-client`, pushed to
  `feat/account-password-rule`; release **`f74fa43-1`** live since
  2027-01-02 18:30 UTC. Rollback point: `a412b55-1`. The manifest: version
  0.23.0, url `…/api/download/Deeparzak-0.23.0-x64-setup.exe`, the size
  and the checksum above, published 2027-01-03; 0.22.0's installer left
  the download folder, 0.22.1's stays.
* **Read back from the site** (`verify-site-0230.sh`, 38 checks, all
  passed): the served manifest byte-identical to the committed file
  (3,157 bytes) and naming the release's checksum; the landing and
  `/details` naming 0.23.0 and its address, no longer 0.22.0; the counted
  route and the static file answering for the new installer (a HEAD is
  never counted), and ONE whole download through the manifest's own url
  with the manifest's bytes and checksum; a ranged GET, as an updater that
  resumes would make it; 0.22.1 still served and 0.22.0 gone by both
  paths; the machine routes and the browser's refusing a request without a
  session (401); `/remote` with its policy, and its page's bundle carrying
  the trail's words. The other names the shared web server answers were
  the same before and after; the service's journal shows no error since
  the switch. One stumble on the way, mine: the deploy command was first
  sent with its input redirected, which handed the deploy script to bash
  empty — it did nothing and said nothing (exit 0); the VM was read before
  anything was counted as deployed, and the command sent again as the
  recipe says.
* **What this does not say**: nothing of the trail has been seen on a real
  screen. The two machines' live test is the owner's ("Not verified by
  me", above).
