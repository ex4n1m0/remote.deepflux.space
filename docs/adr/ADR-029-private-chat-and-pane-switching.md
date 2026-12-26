# ADR-029 — The private chat per machine, and the two views

Status: **built and reviewed (2026-12-26); released with 0.19.0 — the record
is the last section.** Follows ADR-019 step 3 (the machine page and its
agent box), ADR-013 D4 (the humans-only wall) and ADR-020 (the app's
release practice).

## The owner's words (2026-12-26)

> "make a plan for deeparzak change of UI and humans chat function, after
> the change when we press on the computer name on the left side menu, the
> middle window becomes the private direct chat to that computer ( not the
> agent as we see today ) and the local agent on the right side becomes
> that computer agent, meaning once the change is done and when we press on
> a computer name on the left side many we just see the other computer human
> chat ( not the group chat ) and the other machine agent ( not the local ).
> if we want to see the group chat and the local agent we need to press the
> top button on the computers list on the left."

> "can you check the other session … and build these two in one go ? the
> 'Direct Path' copy and the 'UI Redesign' ?"

> "once complete you can release i will test on my computers"

## What it is

One press picks BOTH panes together — "I am now at that machine's desk":

* **The group view** (the rail's top chat tile): the middle pane is the
  account's group "Only Humans Chat" and the right pane is THIS machine's
  Arzak — exactly the app as it was. The app opens here every start; no
  machine is picked by landing (the old auto-pick of the first machine is
  gone).
* **A machine's view** (its name pressed in the rail): the middle pane is
  the machine's head — name, online state, version, Screenshot, Update,
  kept exactly as they were — and under it the **private chat with the
  person at that machine**; the right pane is THAT machine's Arzak (the
  agent box the middle pane carried since ADR-019 step 3, moved over,
  titled "Arzak on ‹name›").

The panes stay MOUNTED while hidden (the Commander-tab precedent): a
switch of view never resets the group chat, its draft, or the local Arzak.
A picked machine that leaves the account returns the window to the group
view. This machine's own rail box stays a name and a switch — there is no
private chat with yourself.

### The private chat, v1 (the owner's defaults, stated with the plan)

* **Text and emoji only** — the group chat's own picker, inserted at the
  caret. Files and pictures stay group-chat features for now.
* **Live delivery only**: a line goes once both machines' chats are up,
  waiting no longer than any direct message (`DM_PENDING_MAX`); one that
  could not go out is closed in its pane by the honest "was not sent"
  line — nothing is queued for later.
* No unread badges.

## The wire

A person's line rides the SAME two-party direct channel an agent ask
rides — the chat node's direct conversations, the invite sealed for its
recipient, the frames end to end — under a kind of its own:

    {"kind":"DeepMulti-human-v1","id":"humandm-…","text":"…"}

`id` names the line end to end: it closes the honest "was not sent" line
under, and a frame the hub delivers twice is recognised by it (kept once).
A build that does not know the kind drops the line silently — an older
Deeparzak never sees it as anything — and this build drops the agent's
lines just the same: the two talks never read each other (pinned both
directions by test).

Lines live in the machine's EXISTING conversation file, beside the
agent's, each pane showing its own: ours going out as `user`, theirs
arriving as `peer-user`, a line that never went out as `human-unsent`
(the ask path's `agent-unsent` words, in the private chat's own sender —
so a person's failure line never lands in the agent's box).

## The wall, both ways (ADR-013 D4's rule, extended to the pair)

* **No agent reads them:** `chat_read` renders the agent's traffic only
  (`agent_readable_lines` — `user`, `peer-user`, `human-unsent` are never
  handed to the model). Legacy pre-ADR-020 `user`/`peer-user` lines in old
  conversations were readable before and are filtered now — the same wall,
  applied to old data too.
* **No agent posts them:** the person's arm of the agent's own
  `chat_send` refuses, as it always has.
* **The channel module names neither the agent layer nor the room**
  (`human_dm.rs` keeps its own copies of the three tiny helpers it shares
  a rule with the ask path's, so the wall is structural, not conventional)
  — walked by `tests/agent_room_isolation.rs` in both directions.

A person's line wakes NO assistant, draws no reply, and has no ask-window
or rate machinery: it is person-to-person, like a room line.

## Trust

The arrival gate is the ask path's own: the node has already proven the
frame's chat identity is a machine of this room, and `machine_of_chat`
resolves it before anything is kept. Nothing but an exact line of ours is
ever read — never an instruction, never an ask. `key` addresses a machine
as the ask path addresses one (its device code, or its installation id
while it shares no screen), and only a machine of the room. Text is
clipped on a character boundary at the channel's own bound (8 KiB); a key
echoed back in an error is clipped to 80 characters.

## What is deliberately NOT here

Files and pictures in the private chat (the file path is group-chat
built); unread badges; offline queueing. Each is a follow-up on the
owner's word.

## The release record (0.19.0, 2026-12-26)

Released with the direct path (ADR-027) in one version, on the owner's
"build these two in one go … once complete you can release". Two
independent reviews (correctness + security) before the release; their
findings fixed in the same pass: arrivals are ONE at a time (a frame the
hub delivers again can never land twice — the ask path's own lock), a
machine's person lines are bounded (60 in ten minutes; a machine gone
wrong cannot make this one rewrite its conversations at wire speed), a
line's id carries this module's prefix (a line of the ask path can never
be mistaken for a person's by its id alone), and each machine's pane is
keyed by its machine (a draft is one person's words to one machine's
person — switching machines starts the next pane empty, never carrying
words across; the group chat keeps its draft because it is ONE
conversation). The person's pane also says its waiting line in its own
words, not the agent's verb. Gates on the final tree: rust fmt/clippy
clean, 674 tests 0 failed; window typecheck/eslint clean, 385 tests 0
failed — all run by the integrator, logs in `gate-logs/`.

Not verified: the private chat live between two of the owner's real
machines (the owner's own test after the release), and no end-to-end
test drives `send_person` against a store (the crate has no Tauri
mock-app precedent; the pure cores and the shared pending machinery are
pinned — the same shape the ask path's own tests take).
