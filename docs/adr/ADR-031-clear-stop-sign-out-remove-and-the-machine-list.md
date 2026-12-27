# ADR-031 — Clear and Stop in every pane, Sign out, removing computers,
# and the machine list without its switch

Status: **built and reviewed (2026-12-27); the release record is the last
section.** Follows ADR-019 (accounts and rooms), ADR-021 (the tool surface
and the stop key), ADR-026 (update orders between machines) and ADR-029
(private chat and the panes). The seventh item the owner ordered that night
— signing in on the website to use Arzak from any browser — is a phase of
its own and gets its own record.

## The owner's words (2026-12-26)

> "- make sure every chat window, group, private, my agent, others agents,
> have a button to clear the chat and a button to stop the agent.
> - add the ability to log off and login with different user name and
> passwords,
> - add the ability to remove computers from the list of linked computers ,
> once removed the computers, they can be added again as soon as the user
> login with the same user name and password, the ability to remove is for
> situations where that machine will never be online again.
> - sort machines by online / offline status on the left side menu
> - on / off button can be removed, we just need to make sure the agent knows
> if the order is for all computers or just one, remove this button, make it
> be a online / offline indicator.
> - noted that the 3x ESQ key didn't work to make the agent stop."

## What it was

* **Clear** existed in two places only: the group chat (the view) and the
  local Arzak pane (an icon in its composer). No pane had a Stop button, and
  nothing could stop a turn running on another computer.
* **Sign out** was three levels deep: Config → Settings… → Account → Sign
  out.
* **A computer stayed in the list for good.** The website's revoke existed
  (the security tool: the row is revoked and the computer is freed for
  another account) but nothing in the app took a computer out.
* **The rail** showed the computers in the server's order, each with an
  on/off switch — this window's agent's scope — and a second, hidden
  per-computer setting decided whether a computer took the others' asks.
* **The stop key** (ADR-021) is the physical Esc key, on that computer's own
  keyboard. The owner reported it did not stop the agent. The report was not
  reproduced — which turn, which computer and how fast the presses were is
  unknown — so this release does not claim a fix for a cause it could not
  find; it gives the key three things it lacked (below) and a Stop button
  beside it.

## What it is now

### 1. Clear and Stop in every pane

| Pane | Clear | Stop |
|---|---|---|
| Only Humans Chat (the group) | empties the view, as before | **this computer's agent** |
| A computer's private chat with this computer | empties the view | **that computer's agent** |
| "Arzak on ‹computer›" | empties the view | **that computer's agent** |
| This computer's Arzak pane | stops the running turn, empties the pane | **this computer's agent** |

* Clear and Stop are words in the pane's head — no icon to guess at.
* **Clear** is the view only, everywhere: the stored history is untouched
  and a line that arrives afterwards shows. In this computer's Arzak pane a
  Clear also stops the running turn and forgets the conversation.
* **Clear in a computer's panes outlives a switch of computer**: the lines
  cleared are kept by machine, in one place, for the app's run.
* **A Clear and a sign-out close the pane's yes/no question** and its
  "thinking…" line. Before, both could outlive the turn that asked, and the
  next person found the last one's question with buttons that did nothing.

### 2. A Stop reaches another computer

A new sealed control message over the room's chat, the same envelope as an
ask (ADR-019 step 3):

```json
{"kind":"DeepMulti-agent-v1","role":"stop","call":"agentdm-<ms>-<n>","text":"",
 "ts_ms":<now>,"by":"assistant"|"person","good_ms":60000,"for_call":"agentdm-<ms>-<n>"}
```

**A stop names the one task it stops** (`for_call`: the id of the ask). The
sender remembers every ask it sends — the person's typed instruction, the
agent's `chat_send`, its `fleet_run` — until its answer comes or ten
minutes pass. Pressing Stop in a computer's panes sends one stop for each
of that computer's outstanding tasks of this window; with none it says so:

* `‹name› is not running a task of yours`
* `‹name› still runs Deeparzak ‹version› — it needs 0.21.0 or later to be
  stopped from here` (a build from before drops the role silently; nothing
  is sent)

At the receiving computer the stop is judged against the turn that runs at
that moment, under the lock a turn begins by, and the brake is taken in the
same step:

* the running turn **is** that ask, asked by that sender → it is braked;
* that ask has not come up for its turn → the stop is remembered, and the
  ask is **refused before it starts**, its asker answered `stopped — you
  stopped it before it started`;
* anything else — another machine's ask, the person's own turn, a
  scheduled task's, an ask the sender never made, a stop already handled —
  changes nothing and leaves no trace.

So authorization is the ask's own: **a computer can stop only the tasks it
gave**, exactly as it could refuse them; nobody can stop a person's own
turn from another computer.

**When the local turn is stopped here — key, Stop, Clear — the tasks it
handed to other computers are stopped at once** (within 50 ms, not when the
model call ends), each by name. A machine the turn only waited on is not
touched.

Other rules, each by the receiver's own clock and judgement:

* **Freshness:** a stop is good for as long as an ask is — ten minutes and
  a minute's grace, and up to five minutes ahead for clocks that differ —
  whatever the frame claims (the field is written, read by no one). It must
  be: between two computers on different networks a stop travels through the
  server's mailbox, which a computer empties every thirty seconds, and its
  answer comes back the same way. A stop good for one minute with no
  tolerance was dropped as old on the way. A late or replayed stop brakes
  nothing else, because it names its ask and is handled once.
* **Rate:** ten stops a minute from one computer; beyond, ignored.
* **Audit:** a row only for a stop that braked a turn, and for a task
  refused before it started. Ignored stops write nothing (one computer
  could otherwise turn the 2,000-row audit file over in an afternoon).

**What the person reads.** At the computer that pressed: `stopping…` in
both panes, ended by the machine's next line. A refused stop shows its
sentence in the pane that pressed and never says `stopping…`. With no
answer for two and a half minutes, one line in each pane — `‹name› did not
answer the stop.` — and Stop can be pressed again. On the computer that ran
the task: `stopped: ‹name› stopped it from another computer`. On a computer
whose own turn was stopped here while it asked another: `stopped — you
stopped it from another computer`.

### 3. Stop and what waits

**Stop (key or button) and Clear cancel every input that was already
queued at that moment** — a remote ask gets its not-taken reply, a
scheduled task its "not run" line. Inputs that arrive afterwards run. Before,
an ask queued behind the person's own turn ran next after a Stop. The Stop
button is also taken while an input merely waits to begin its turn.

### 4. Sign out

The Config menu's last item, under a line: **Sign out ‹user name›**. It is
the sign-out that was three levels deep, unchanged; the flow after it —
the sign-in card, signing in as someone else, the machine list, the chats
and the Commander all following the new account — is the same road it
always was. The assistant is reset when the gate closes, and its running
turn says `stopped — this computer left its account`.

### 5. Removing a computer

**In the app:** Remove sits in the head of another computer's page. This
computer's own box has no page and no Remove. *An offline computer goes at
once.* An online one is signed out by the removal, so the page asks first,
in one line — `Remove ‹name›? It is on, so it signs out. It comes back when
someone signs in on it.` — with Remove and Keep. A refusal is the server's
own sentence on that page.

**On the server:** `POST /api/v1/account/machines/[installationId]/remove`,
signed exactly as an update order is (the MSP1 envelope and the session).
The target and the signing computer must both be active rows of one
account; a computer does not remove itself; three removals per account per
minute. An unknown target, another account's computer and an unbound caller
answer the same 404.

The writes go in one order, so that no failure leaves a session outliving
its binding — the shadow 0.20.0 fixed for sign-out:

1. **its sessions end**, but only while its row is still that account's
   active one (the condition is inside the write);
2. **its name is dropped**, so that the sign-in brings the same row back
   unnamed (the owner, 2026-12-23: a returning computer does not keep its
   custom name);
3. **its row is revoked, last** — the change everyone sees; the website's
   revoke's own write, which clears its pending update order with it.

Nothing is deleted: the row stays as history. A failure in any of the three
is one error line (ids only) and a 500; every refusal leaves one warn line
(ids only). **A removed computer that is on** gets a sign-in card the next
time its app talks to the server; until someone signs in on it, it is
nobody's computer.

The website's revoke took the same order.

### 6. The machine list

* **Online first, then by name; offline next, then by name; this computer
  always first.** "Online" is one rule read in one place: seen by the
  server in the last two minutes.
* **The switch is gone.** Each computer shows a dot — on or off — and the
  word online or offline.
* **Every computer of the account takes tasks from the others.** The
  per-computer switch is gone, and so is the hidden per-computer setting
  (`room_agent_instructions`): an old settings file carrying it still loads.
* **The agent is told all-or-one** (the owner: "we just need to make sure
  the agent knows if the order is for all computers or just one"): an
  instruction that names one computer is for that computer alone; "all" or
  "every computer" is for every computer of the account that is online now,
  this one included — its own part here, the others' sent on; an
  instruction that names no computer is for this one. It is never to ask
  whether the person meant all or one, and it says which computers it could
  not reach.

### 7. The stop key

The key is ADR-021's and did not change. Three things around it did:

* **a Stop button in every pane** — on that computer's own keyboard the key
  works, and from every pane the button does; the landing says both now;
* **the strip counts down**: `Deeparzak's agent is working on this computer
  — press Esc 2 more times to stop it`, so a person sees that the presses
  land;
* **where the key could not be installed**, the strip says so — `Esc is
  unavailable here: use the app's Stop button` — instead of promising a key
  that does nothing.

What was NOT found: a cause for the owner's report. An Esc sent by a
remote-desktop tool is ignored on purpose (the hook takes the physical key),
which is one way the key "does not work" from elsewhere; the Stop button is
not bound to that.

## Decisions taken by default

The owner may overrule any of these; none was asked.

* The Stop of a view stops that view's agent (the group and this computer's
  Arzak pane → this computer; a computer's two panes → that computer).
* An offline computer is removed on one press; an online one is asked. The
  owner's words — "for situations where that machine will never be online
  again" — and the removal is undone by a sign-in.
* "All computers" means the online ones now; an offline one is left out and
  named.
* A stop waits two and a half minutes for an answer before the pane says so.
* Sign out has no confirmation, as no action in the app does.

## Security, in short

* A remote stop is authorized by the ask it names: the receiver brakes a
  turn only if that turn's ask was sent by the sender of the stop. A person's
  own turn and a scheduled task can never be stopped from another computer.
* The receiver decides a stop's age by its own clock; the frame's own figure
  is not read; ten a minute per computer; a handled stop is nothing the
  second time.
* A computer name is the machine's own claim and reaches the pane through
  the same short, one-line, escaped path every name does.
* Remove: both rows read first, the first write carries its own condition,
  no existence oracle across the refusals, logs with ids only.

## Verification

Commands, each with its own exit code, run by the orchestrator on the
integrated tree after the last fix (2026-12-27):

* Rust — `cargo fmt --all -- --check` 0; `cargo clippy --workspace
  --all-targets -- -D warnings` 0; `cargo test --workspace` 0: **712 passed,
  0 failed, 45 ignored** in 19 suites, with the Commander relay script set.
* Window — `tsc --noEmit` 0; `eslint src` 0; `vitest run` 0: **451 passed**
  in 24 files.
* Server — `tsc --noEmit` 0; `vitest run` 0: **530 passed, 19 skipped**.

Two rounds of independent review. The first (correctness and security, no
blocker) found: a stop that named no task; "stopping…" with no end; the
yes/no card outliving Clear; Clear undone by a switch of computer; a
remove step that could leave a session outliving its binding; two false
landing sentences. All were fixed.

The second round (2026-12-27) reviewed the fixes and the changes made after
the first — a stop's life, the stop's memory, the window's wait — and
verified every item above by reading the code, with no regression found.
It asked for four small things, all done: the task a stop names must be a
whole call id (a stranger's frame-sized string no longer sits in the stop's
memory); when that memory is full a sender's own oldest entry goes first,
so one computer cannot push another's out; a stop goes out under the
computer's key as it is now, not as it was when the ask was made; and two
stale wordings were corrected. It also asked that the build's own version
be tied to the lowest version a stop can be sent to: that test is added in
the release commit together with the version bump, because it can only
pass after it.

## Known limits

* **A stop is matched to its task by the asking computer's key as it was
  when the ask arrived.** If that computer comes to share a device code, or
  stops sharing one, while its task runs elsewhere, the stop is not
  applied: the pane says the computer did not answer, and the task can
  still be stopped at the computer running it.
* **A stop whose direct conversation does not open within thirty seconds is
  dropped**, never sent late; the pane says so after its wait.
* An ask stopped before it starts keeps its "taken" audit row, with the
  refusal's row after it — the trail of what happened, in order.
* The remove route reads the caller's binding before its writes (the
  update order decides inside its own statement). Unreachable today: a
  binding's sessions end with it.

**Not verified:** a stop between two real computers; the fifty-millisecond
send in a real turn; the reset's events on the real window; and every
Postgres statement of remove and revoke — they need the production database
and run for the first time at the first real removal. The test machine
could not be used: the second computer was off, and this computer runs the
owner's own app.

## The release record (0.21.0)

Released 2026-12-27, 09:31 (+08:00), on the owner's word "Release".

* **App repo, `feat/deepclaw`:** `3e184b9` (the feature, 46 files),
  `3f62883` (the mailbox check every 60 s — another session's change of
  2026-12-26, shipped uncommitted inside 0.19.1 and 0.20.0; the owner chose
  to commit it with this release, so the installer and the pushed source
  agree), `c6ffa70` (`release 0.21.0`), the tag `v0.21.0` on it.
* **Installer `Deeparzak-0.21.0-x64-setup.exe`: 7,495,901 bytes, sha256
  `fb1b51a83576257124e90f6dd931afb7e68bc195027696fb1d76526ffd9d3457`**
  — built locally with `deeparzak-installer-build.sh` from the working
  tree, whose compiled sources (`crates`, `apps/desktop`, `Cargo.toml`,
  `Cargo.lock`) are identical to the tag's. Before anything was
  published: the built program's version resource reads 0.21.0 and it
  carries the new stop sentences; the window bundle carries the stop's
  answer sentence, Sign out and the 150 s wait.
* **Tracker:** `181291c` (the remove route, revoke's order, the landing's
  sentences) and `1c03ada` (the manifest) on the release line. **Production
  `tracker-93mu1h2tn-timedivision.vercel.app`**, aliased to
  `remote.deepflux.space` and `modelswarm.deepflux.space`. **Rollback
  point: `tracker-f5eltw3ct-timedivision.vercel.app`** (0.20.0) — `npx
  vercel rollback tracker-f5eltw3ct-timedivision.vercel.app --scope
  timedivision`. A 0.21.0 app works on it; only Remove would refuse, its
  route being absent there. The deploy's own log: 17 migrations, every one
  skipped as already applied.
* **Verified from production:** `latest.json` byte-identical to the
  committed file (2,770 bytes); one whole download at the manifest's own
  address, 7,495,901 bytes, hash and size equal to the manifest's; the
  landing names 0.21.0, its installer, size and hash, the Stop and Sign
  out sentences, and no longer 0.20.0; the 0.19.1 installer a 404 on both
  of its paths, the 0.20.0 one still served; the remove route refuses an
  unsigned request with 401, as the update route does (a 404 before the
  deploy).
* **Gates on the released tree:** window type check and lint clean,
  vitest 451/451; Rust format and lint clean, `cargo test --workspace`
  713/0 (45 ignored) — one more than the feature: the test that this
  build is new enough to be stopped, which fails a release that forgets
  the version; tracker type check clean, vitest 530 passed (19 Postgres
  ones skipped without the database), `next build` clean.
* **Not verified:** everything the list above the record names — a stop
  between two real computers, the remove and revoke statements on the
  production database — and the owner's own screen after the in-app
  update. On a computer still below 0.21.0 the Stop button says what
  version it needs and sends nothing.
