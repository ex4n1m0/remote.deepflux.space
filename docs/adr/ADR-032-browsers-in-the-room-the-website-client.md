# ADR-032 — Browsers in the room: the account from any browser (the
# website client)

Status: **built and reviewed (2026-12-27); the release record is the last
section.** Follows ADR-019 (accounts and rooms), ADR-029 (private chat and
the panes) and ADR-031 (Clear, Stop, the machine list). It is the seventh
item the owner ordered on 2026-12-26 — the one ADR-031 said "gets its own
record".

## The owner's words (2026-12-26 and 2026-12-27)

> "- add the ability to login via website and use the arzak functions of the
> application, the commander tabs are not included in the website version …
> login in any website and remote to any of the machines that are online,
> human chat or azark chats, the online machine is not added to the list of
> machines, this is a full remote function, nothing local."

> "go and do the website after also"

> "1- why is it slow now ? Was it due to costs ? 2 - yes two way, browser to
> computer and computer to browser"

> "You commit and deploy"

> "ok keep going and unless need a decision from me on options, just keep
> commiting, deploying, releasing, shipping, i will test once it is live."

On speed, offered three settings for the hosting plan's monthly allowance
(the owner's Vercel team had been moved to the free plan the same day), the
owner chose **"Moderate"** — the figures under *4. The account has no users
but the owner ("i don't have any users besides myself at the moment"), so a
release may take the site down for a moment.

## What it was

* **The website was the account server, the model's door and the
  download.** A person could sign in there to look at the account, but
  could not *use* it: the people's chat, the private chats and the talks
  with Arzak lived in the app, and the key that seals them was made inside
  the app.
* **A computer took a newcomer's Join only on a machine's word.** The
  voucher had to be signed by a device key the room's list named — and the
  gate never compared the key with the joiner it admitted (a gap older than
  this work).
* **A direct message, an ask, a stop and a run were for machines only.**
  Every gate asked "which machine owns this chat identity?".
* **A computer checked the server's mailbox every 60 s** and looked each
  member of the room up on the hub on most of its 5 s ticks — fine while
  the hub's allowance was paid for, and most of the traffic once it was
  not: the mailbox's store used up its free monthly requests on
  2026-12-27, and address lookups were 57% of them.

## What it is now

### 1. The website half (live since 2026-12-27, 10:12)

`/remote` on this site. A person signs in with the account; **the page
makes the account's chat key itself** — the app's own recipe (Argon2id over
the password), in the browser — so the server's code never derives a key
and the chats stay sealed between the machines and the browser. The page
registers a chat identity on the person's website session (tracker
migration 0018: columns on `user_sessions`, so the registration lives
exactly as long as the session and goes with sign-out, "sign out
everywhere" and a password reset), and joins the account's room as a
**mailbox-only peer**: it never dials a computer and is never dialled; what
it sends goes into the server's mailbox, and what is sent to it waits there.

It offers the list of the machines, the Only Humans Chat, a private chat
with a machine — with the person at it and with its Arzak, both ways — and
a talk with the agents. It has no Commander, no Screenshot, Update or
Remove. A browser is never a machine row.

**It is checked against the computers's own numbers.** The core's test
prints known-answer vectors (`tests/vectors.rs`); the site's
`tests/browser-rust-vectors.test.ts` reads them from a copy and proves the
two agree on the identity a seed makes, the account's room, a
direct-message room, the proof and the voucher a Join carries, every shape
an envelope takes, a room key under delivery, a direct-message key under
invitation and a rotation into a second epoch. The site also reads a
computer's Ack in the bare form its serializer writes (`"Ack"`), which it
dropped before.

### 2. A computer admits a browser (this release)

* **The join gate asks two things**: that the voucher's key derives the
  guest id the Join claims (`identity::peer_id_of`), and — for a browser —
  that the guest is in the account's list of browsers with a proof its own
  key made (`DeepMulti-browser-own-v1|<peer>|<room>|<ts>`). A browser's
  chat key vouches its own Join; no machine's key can vouch for a browser.
* **Every gate asks who may talk** (`talker_of_chat`): a machine of the
  room, or a listed browser of it. The direct-message gate, the ask gate,
  the stop gate, the people's private chat and the run gate all read the
  one answer. A peer id claimed by both a machine and a browser is
  nobody's.
* **A browser's ask runs as a person's ask from another computer** — the
  same restricted powers: no fleet run, no schedule, no remote shell. The
  browser reaches several computers by asking each.
* **A listing nobody could re-read for ten minutes admits no browser**
  (by the computer's own clock). Machines keep the last snapshot, as
  before; a browser is seated by a Join, which a list that no longer names
  it must refuse.
* **Losing admission.** When a browser leaves the list, the shell sends
  `Evict { peer }`: the peer is remembered in a bounded list (64), every
  later main-room envelope of it is ignored — a chat frame, a member list,
  a rotation, a clear, a leave, a key delivery — its direct conversations
  are forgotten, it is taken off the members and the host tells the room,
  so no computer mails it again. **A Leave is never mailed for an evicted
  peer** (a browser retires its room key when it is unseated). A Join the
  gate admits again seats it again.
* **The directory route says when it could not read the browsers**
  (`browsersReadable: false`), and the app keeps the list it had — still
  under the ten-minute bound.
* **An eviction outlives a restart** (found by both reviews of the first
  cut, which lost it). The evicted peer's saved contact goes with it, and
  once per node the node asks its gate about each member it restored from
  the saved contacts, and puts out any the gate does not admit — but only
  once the node has been up a minute, and only off a list read at that
  moment that is the node's own room's and young enough to seat a browser.
  Before, a browser put out while a computer was off, or before a restart,
  came back as a member with the saved contacts and the room's lines were
  mailed to it again. (The minute and the freshness rule came from three
  further looks: see *Verification*.)
* **The room's authority is checked by who carried it, not by the seal
  alone** (a review's finding). The member list, a key rotation and a
  clear are taken from the host alone — its own connection, or its own
  signed mailbox item, and under its own name; a room line only from its
  own sealer and from a sender the account's list admits, a line from a
  sender the list has not caught up with being held like a private one. A
  browser holds the room key too, and a seal says only that its maker is
  a member.
* **Nothing of the room is mailed to a member the account does not admit**
  (a review's finding of the third look). A room line, a key rotation and
  a clear go to seated members the gate admits only: a browser the account
  put out, seated again by a start during an outage of the account server,
  was mailed every room line until a list could be read. Fail closed on
  the way out, as on the way in.

### 3. The first private line is not lost

A direct-message envelope from a sender not admitted *yet* is **held, not
dropped** — 90 s, at most 16 for one sender and 32 senders, the oldest
first — and put through the gate again whenever the shell says the list
changed (`Recheck`). The shell wakes its own refresh of the list when such
an envelope is held for a peer that is neither a listed machine nor a
listed browser — never two wakes inside 5 s, and never more than three in
three minutes (a review's finding: twelve a minute could be kept up for
good by anyone holding the account's key, on the plan that counts every
request). An envelope that fails its own signature or shape is dropped as
before.

### 4. Speed while a browser is around — and a smaller bill when it is not

**While a browser is around, the mailbox is read every 5 s** (`MAIL_FAST`);
otherwise every 60 s (`MAIL_SLOW`). "Around" is measured by the computer
itself, never by comparing its clock with the server's: a browser is
around while its `seen_at` has *advanced* in the last three minutes — and a
browser's **first** listing counts only while its stamp is fresh by the
computer's own clock, give or take a quarter of an hour (a review's
finding: a tab closed days ago stays listed as long as its sign-in stands,
and opened three minutes of fast drains at every start). An open tab
re-reads its session every half minute and the server stamps it at most
once a minute, so an open tab keeps it advancing and a closed one stops
inside about a minute. A failed read keeps the slow cadence until one
succeeds. A mail-only peer is never dialled and never looked up, and what
is queued for it is mailed in the same tick — in order: a push the hub
refused or lost puts its envelopes back at the head of the queue, not
behind the rest (before, the receiver dropped the older ones as replays).

**The hub is asked far less** (the owner's "Moderate"):

| What | Before | Now |
|---|---|---|
| the app reads the account's list | every 30 s | every 60 s |
| registration, presence beat, the host's room record | every 120 s | every 240 s |
| a seated guest re-reads the room record | every 60 s | every 120 s |
| a member with nothing queued is looked up | most 5 s ticks | once in 60 s; never while the list says it is off |
| a failed registration | retried soon | 2 s for five tries, then every 30 s |
| a failed room read / the founding write | retried soon | 30 s / 60 s |
| a failed mailbox push | next tick | 30 s; 60 s from the third in a row (a 429 keeps its Retry-After) |

A push's outcome is a type (`Pushed`, `Throttled`, `Failed`), never a
matched error text. About 255 requests an hour per computer at rest —
about 715,000 a month with four on, about 360,000 with two — against the
free plan's 1,000,000 for all the owner's sites.

**What follows from a list read every 60 s**, each figure chosen so one
whole read fits inside it:

* a newcomer's refused Join is sent again every 5 s, 24 times (was 12);
* a computer counts as online while the server saw it in the last 150 s
  (was 120) — one figure everywhere, the agent's and the window's;
* a pressed Update stands in for the list for 120 s (was 60);
* a joined room may take 150 s to get ready before the pane says so (was
  90); a Stop's wait for an answer stays 150 s.

### 5. The window

* **Browsers come after the computers in the left rail**: `‹name› ·
  website`, online while the website saw the tab inside the same 150 s
  window. Two listed browsers with one name are told apart by the last six
  characters of their peer ids (the first six are the same on every peer
  id).
* **A picked browser opens its private pane**, both ways, titled by the
  browser's label. Its head has the name and the online mark only — no
  Screenshot, Update or Remove — there is no Stop in it (a browser runs no
  ask this computer could stop), and the Arzak pane on the right is this
  computer's own, as in the group view.
* **A browser is never a machine**: it is in no machines list, in no
  Commander tab, never fed to Remove or Update, and never the target of an
  ask or a stop.
* The list reaches the window as the machines' does: one command
  (`account_directory_browsers`) answering a bare array, and one event
  (`app://account-browsers`) carrying the same.
* **A browser's ask is named by the account's list** — `‹name› · website`
  — in the agent's prompt and in the pane, never by the name the message
  carries (a browser chooses that itself, and could choose a machine's);
  and the prompt says it was typed in a browser signed in to the account,
  not at a machine.
* The website says a computer is online by the app's own figure (150 s),
  and re-sends its Join for two minutes (twenty-four sends), not for one.

### 6. The landing

The page said the site was three things and scoped the people's chat to
machines. It now says four, names the browser where it scoped the chat to
machines, tells what the server keeps about a signed-in browser, states the
browser's own limits (no Commander; by the mailbox, never straight to a
machine), and links the client once, under the three steps.

## Decisions taken by default

The owner may overrule any of these; none was asked.

* A browser's ask has the powers of a person's ask from another computer,
  not of a computer's (conservative and consistent; the owner may widen it).
* The first private line is held for the list to catch up, rather than lost.
* Losing admission evicts and never mails a Leave.
* A listing older than ten minutes admits no browser.
* The four figures under *4 that follow from the slower list.
* The landing links the client from one place only — its wording is the
  owner's to rewrite, like all the landing's.
* One app release for the whole computers' half; every computer of an
  account needs it (a 0.21.0 computer refuses a browser's Join).
* After the reviews: a browser's first listing counts as "around" only on
  a fresh stamp; three held-envelope wakes in three minutes; the node is
  asked about its members once per start, only after the list was read;
  the website's sign-in is left as it is (until Sign out, or 14 days) and
  the landing says so.

## Security, in short

* **A browser is admitted by the account server's word and its own key.**
  The registration is tied to a person's website session; the server checks
  the proof before it writes anything; a computer checks it again, and
  checks that the voucher's key is the joiner's.
* **The server never holds the chat key.** The browser derives it in the
  page; what crosses to the server is the password it already received to
  check it (kept as a salted hash) — as at every sign-in.
* **A browser's powers are a person's from another computer.** No fleet
  run, schedule or remote shell through a browser.
* **The registration's proof binds no account** — known and accepted
  (2026-12-27, the register route's own header). A registration body
  captured in transit can be presented again inside its ten minutes by any
  account that is signed in, and the identity then sits on that session.
  That is all it does: the browser's own registration is cleared, and it
  registers again.
* **No retry storms**: every failed hub call waits, a refused push (429)
  obeys the server's own Retry-After, and a held envelope cannot keep a
  computer reading the account's list more than three times in three
  minutes.
* **A member's seal is not a member's word.** The room key is shared, so
  whoever holds it — a browser, a machine, an ex-member not yet put out —
  can seal any frame. The member list, a rotation and a clear are taken
  from the host by transport peer alone, under its own name; a room line
  only from its own sealer and from a sender the account's list admits;
  nothing of the room is mailed to a seated member the list does not
  admit; and an evicted peer's frames are ignored under its hand or sealed
  in its name. Before the third look a listed browser could wipe every
  machine's stored history with a clear sealed in any name — nothing in
  the app or on the website ever sends one.
* **Sign out in the browser is confirmed or said.** The page shows a
  sign-in form only once the site said the session ended (or there was
  none); otherwise it says the sign-out was not confirmed and offers it
  again. Before, a failed request left the session, the registration and
  the cookie behind a sign-in form.
* **Residual, older than this work (not changed here):** for a *machine's*
  voucher the gate still checks only that the key belongs to a listed
  machine of the room; it does not compare that key with the joiner it
  vouches. The two-argument comparison was added for browsers, where it
  closes the gap; for machines the joiner is that machine's own chat node
  in practice, but the gate does not say so.

## Verification

Commands, each with its own exit code, run by the orchestrator on the
integrated tree (2026-12-27):

* Rust — `cargo fmt --all -- --check` 0; `cargo clippy --workspace
  --all-targets -- -D warnings` 0; `cargo test --workspace --no-fail-fast`
  0: **794 passed, 0 failed, 52 ignored** in 23 suites, with the Commander
  relay script set — the last run on the tree this release tags. One
  earlier full run that day, before the fourth round, had one failure in
  a Commander test of code this release does not touch
  (`after_a_restart_the_bar_is_where_the_job_is`); it passed three times
  on its own and in the rerun, on a machine under load. New suites:
  `browser_peer` (a real node against the stub hub, a browser joining,
  writing and being evicted), `kat` and `vectors` (the known-answer
  numbers), `mail_cadence` (the 5 s / 60 s rule on a paused clock); the
  three-node `loopback` lifecycle now pins the clear's rule too.
* Window — `tsc --noEmit` 0; `eslint src` 0; `vitest run` 0: **473
  passed** in 24 files, run again on the tree this release tags.
* Server — `tsc --noEmit` 0; `vitest run` 0: **950 passed, 1 skipped**
  with a real local Postgres; `next build` runs in the release's own
  deploy (the record below).

Three independent reviews of the first cut (2026-12-27) — correctness,
security, and the landing's new sentences — then a second look at every fix.

The first round found, in both reviews, **that an eviction did not outlive
a restart**: the members are rebuilt from the saved contacts at every
start, so a browser the account had put out came back as a member — on a
computer that was off at the time it never left — and the room's lines were
mailed to it again. Fixed twice over: the contact goes with the seat, and
after every start the node asks its gate about each member it restored. The
security review also found that **the room's authority frames were trusted
by the seal alone** — any holder of the room key, a browser now among them,
could replace the member list, rotate the key or wipe the history — and the
correctness review that **a refused mailbox push put its envelopes back
behind the rest**, so a receiver dropped the older lines as replays. Both
fixed. Smaller findings, each fixed or recorded under *Known limits*: a
held envelope could wake the reading of the account's list twelve times a
minute for good; a browser whose tab closed days ago counted as "around"
at every start; the website still said a computer was online for two
minutes against the app's new figure; a browser could name itself like a
machine in an ask; names could carry invisible characters; the website's
Sign out hid a failed request behind a sign-in form; the website re-sent
its Join for one read of the list, to the second; and twenty-four of the
core's vectors were read by no test of the site's. The landing's review had
the sign-in's real length said (until Sign out, or 14 days), the Windows
line scoped to the app, and one stale sentence named.

**The second look** (both reviewers, on the fixes) found one regression in
the first, from two sides: **the reconcile could put out a member the
account still lists.** A machine whose app is starting carries no chat
identity for a few seconds, and a list nobody could re-read for ten
minutes names no browser — and a browser put out does not sit down again
while its target is unchanged. Answered in three steps, as each further
look showed the one before for what it was: a list is asked only while it
is young enough to seat a browser; then only off a second read — which a
third look found to be the node start's own two wake-ups, a second after
the node is up; so finally **only once the node has been up a minute**,
off a list read at that moment. That narrows the wrong instant; it does
not remove it (*Known limits*).

The security review's third look found that **a listed browser could still
wipe every machine's stored history** — nothing in the app or on the
website ever sends a clear — so **a clear is the host's alone**, by
transport peer and under its own name; and that **the room still mailed
lines and key rotations to a seated member the account no longer admits**
during an outage, so **nothing of the room is mailed to a member the gate
refuses**. Smaller findings closed in the same rounds: a browser's name
reached the agent's prompt without the prompt's own text rules; a member's
name reached the window with characters that show nothing; two comments
spoke of timings that were no longer true.

A fourth look confirmed the last three changes and named no blocker.

**Not verified:** a real exchange between a browser and a computer. No live
browser↔computer test was run before the release — the join, a private
line both ways, an ask from a browser, the eviction at sign-out and the
speed-up were proved by tests against stubs and by the two sides agreeing
on fixed numbers, never on the live site. The owner tests it live.

## Known limits

* **Every computer needs 0.22.0.** A 0.21.0 computer refuses a browser's
  Join and never answers it; nothing tells the person on the website which
  computer is too old.
* **A browser is slower than the app.** Everything it sends and receives
  goes through the server's mailbox: up to a few seconds each way while a
  computer reads it fast, up to a minute when it does not, and the first
  minute after a sign-in can be lost while each computer reads the list
  that names the browser. (Figures from the code's own clocks, not
  measured live.)
* **A browser cannot be reached while the account server is unreachable
  for ten minutes** — the list that admits it is older than the bound.
  Machines keep talking.
* **The website's sign-in outlives the tab.** It lasts until Sign out is
  pressed there, or 14 days; a closed tab leaves the browser listed —
  offline — until then, and the same cookie still opens the website's
  account pages. The landing says so. Ending the sign-in when the tab
  closes would also sign the person out of those pages: the owner's call,
  not taken.
* A person's line to a browser whose tab is closed waits the full ten
  minutes before it is said not to have gone out; the computer does not
  yet refuse at once on the website's "last seen".
* The computer does not bound the size of the directory's answer, and
  takes the hub's own timestamps as fresh (the hub is the owner's).
* The account server keeps one expired session row per account as a
  tombstone; since this release it can carry a browser's registration
  columns — never listed, never answered.
* **Not fixed here, older than this work:** a listed machine's device key
  can still vouch a Join under any identity it holds (the machine branch
  of the join gate); and the saved contacts are not scoped per account —
  a computer moved to another account evicts the old account's members at
  its first read, and drops their contacts with them, but keeps their rows
  until then.
* **A reconcile at the wrong instant can silence a machine until its own
  node restarts** (the fourth look). Two computers' nodes coming up in the
  same second or two, or an identity heartbeat lost at the instant another
  computer's node has been up a minute. Narrow since the ask waits a
  minute; the cure that removes it — a guest asks to sit down again when
  the host's list stops naming it — is not built.
* **A computer whose own list is unread, or has not named a machine's
  identity yet, mails that machine nothing of the room** — for the seconds
  after a start, or up to one poll after that machine's restart. A room
  line sent then is dropped, not held; and a key rotation pressed then
  leaves that machine the old key, which opens nothing, until its node
  restarts. The sender is not told.
* **A browser the account put out stays seated about a minute after a
  computer's start**, and receives member lists until then — no line, no
  key, no clear.
* **A node that starts while the account server is unreachable** hears
  nothing of the room and holds what it is sent for 90 s, then drops it;
  and it is never asked about its members until a full read succeeds.
* **Held room lines need only the room id.** An ex-member can fill a
  computer's hold (about 32 MiB for 90 s at the most) and so push out a
  newcomer's first lines while a list lags.
* **Room lines from every member are checked against the account list**,
  so after a node restart of any machine its lines can be held on the
  others for up to one poll.
* **The website's Sign out waits on the site's answer without a timeout**;
  a reload recovers.
* **One duplicate Join** can go out before the first answer lands at the
  worst alignment (a 120 s resend against a round trip of 130 s at the
  very worst).
* Two `AccountDirectory` methods (`read_since_clear`,
  `browser_shown_name`) are kept for the tests only.

## The release record (0.22.0)

Released 2026-12-27, about 11:54 UTC, under the owner's standing order to
commit, deploy, release and ship without waiting for a word each time.

* **App** — `feat/deepclaw` at `286775e`: the feature (`9b5ff7d`), the
  fixes of four review rounds (`27bef03`), a test-only commit (`efc1692`)
  and the release commit (`286775e`), with the tag `v0.22.0` on it; all
  pushed. The tree the installer was built from was proven equal to the
  tag under every path the build reads. `Deeparzak_0.22.0_x64-setup.exe`,
  7,528,728 bytes, sha256
  `3e92079a6129a7dfee4f083a2c027b8351cbd8bc4807eba9c0576451f2b4c4f7`. The app and the installer both carry 0.22.0 in
  their version resources, the binary holds strings that exist in this
  release's source and in no earlier one, and the window bundle it packs
  carries the event its new listener waits for. GitHub Actions ran
  nothing on the push, as it has since December: the gates above are the
  evidence.
* **Site** — release `d2bb39d-1` on the VM, with 0.22.0's installer and
  the manifest that names it (`d2bb39d`; `4c4143b`, the host's 150 s to
  answer a Join, went with it). Its gates on that exact tree: `tsc` 0,
  `vitest` 950 passed / 1 skipped with a real local Postgres, `next
  build` 0. Read back from outside, by the site's own address: the
  manifest served is byte-identical to the file; a whole download through
  the manifest's own url hashes to the manifest's checksum; the updater's
  ranged read answers 206; the redirect comes out right by both of the
  site's names; the account's routes refuse a stranger. The previous
  release, `dfcd521-1`, is kept to go back to.
* **Two tests that blinked, closed** (`efc1692`, tests only). Four full
  runs of the desktop package's suite on one tree failed twice, each time
  another test of the Commander's engine, each passing alone every time.
  Both acted the moment a job read Paused — a moment before its thread
  had written its last record and exited, and while Resume still does
  nothing. The tests now wait for the thread. Four runs after: 617
  passed, 0 failed each. The Commander's own code did not change.
* **Live, by the owner**, the same day, in their words: "installed on two
  machines and tested the only humans chat group, it worked." That is the
  app's own group chat between two computers on 0.22.0.

The web server's block changed with this release: the temporary line that
patched the updater's redirect is gone (the route has built the address
itself since the tracker's 4cfd480), and the site writes an access log.
Putting that log in found a trap in the tool that edits the web server's
configuration on a machine several sessions share — fixed in the tracker's
`98a5d20`, and written up in `apps/tracker/deploy-vm/README.md`.
