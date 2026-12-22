# ADR-026: update orders between the machines of an account

**Status**: accepted — released 2026-12-22 as 0.17.2, on the owner's
"deploy"; the record is the last section.
**Date**: 2026-12-22.

## The owner's words

> "something i notice is that when we update to a new version, after
> pressing the button to restart and update the app doesn't launch, also we
> should be able to send the update order to other machines somehow"

And, asked how the other machine should act on an order:

> "the other machine should update immediately, remember these are all
> machines of one owner"

So: any machine of the account may order an update for any other, and that
machine updates at once, with nobody at it. There is no switch to opt in on
the receiving machine and no prompt there — the account is one owner's.

## What it is

On the page of another machine of the account, beside Screenshot, an
**Update** button. Pressed, it sends the order to the account server. The
other machine takes the order from the machines list it already reads
every 30 s, and runs the same steps the two presses run — fetch the
manifest, download the installer, check its size and SHA-256, install,
relaunch. The machine's app version shows under its name, and the page says
what became of the order — the machine's own word, as the server holds it:

| what the server holds                            | what the page says                                             | the press   |
| ------------------------------------------------- | -------------------------------------------------------------- | ----------- |
| nothing                                           | —                                                              | **Update**  |
| ordered, no word yet, under two minutes           | Update ordered — waiting for it to answer                      | none        |
| ordered, no word yet, two minutes or more         | Update ordered — it updates as soon as this computer is back on | none        |
| taken / downloading / installing, word under 20 min old | Updating…                                                | none        |
| taken / downloading / installing, word 20 min old or more | No word from this computer for a while — order it again | **Update**  |
| done                                              | Updated to X (for half an hour, then quiet)                     | **Update**  |
| current                                           | Already on X (for half an hour, then quiet)                     | **Update**  |
| failed                                            | Didn't update — the reason (for half an hour, then quiet)       | **Update**  |
| a Deeparzak from before the orders (no version said) | This computer's Deeparzak is from before update orders — it updates from its own banner | none |

The machine's own page is unchanged: it keeps its banner with its two
presses. A machine never orders itself.

**Not built, on purpose:** an order for a chosen version (a machine always
takes the newest the manifest names); an order for later; one button for
every machine at once; a way to cancel an order; anything an order may
carry. An order is four things — who, for which machine, when, and the
version the ordering machine had seen — and none of them is executed
anywhere.

## The wire

Everything below is machine-authenticated exactly as the heartbeat is
(MSP1 envelope + `x-msp-session`, `guardPeerRequest`), and rate-limited by
the house per-installation bucket.

**`POST /api/v1/account/machines/{target}/update`** — body
`{ "version"?: "0.17.2" }` (dotted-numeric, at most 32 characters; shown,
never used).

* 200 `{ ordered: true, target, orderedBy, version }`.
* 400 `invalid_body` — the body, or a machine ordering itself.
* 404 `unknown_machine` — the target is unknown, not active, or of another
  account; the caller has no active binding; no existence oracle.
* 429 `order_too_soon` — that machine had an order inside the last minute
  ("The order is the binding's", below).
* 503 `orders_unavailable` — the order could not be written (a database the
  migration has not reached).
* An account server from before this change answers 404 with a page, not
  the tracker's JSON (measured on the live site, 2026-12-22, before the
  deploy); the app words any 404 that is not `unknown_machine` as "the
  account server does not take update orders yet".

**The heartbeat's body** gains two optional fields, said only by an app
whose last read of the directory said `updateOrders: true` — a server from
before this change never sees them, so its strict schema never refuses a
heartbeat for them (and the tick after a server rolled back, the app has
stopped saying them):

* `appVersion` — the app's version, stored with the machine. Said only
  while the version string is one the server's rule takes.
* `update: { state, note?, order? }` — `taken` | `downloading` | `installing`
  | `done` | `failed` | `current`; `note` at most 200 UTF-16 units (the
  version reached, or why it stopped), cut to that by the app before it is
  said — a note the server would refuse is a heartbeat refused, and a
  machine that looks offline. An empty note is not sent at all. `order` is
  the moment of the order the word is about (its `orderedAt`, in epoch
  milliseconds), so that a word about an order that was made again is not
  laid on the new one; the app that came back after an install names none.
  The word is kept until the heartbeat that carried *that* word was taken
  (200) — a newer word said meanwhile stays for the next.

**`GET /api/v1/account/directory`** — the reply gains `updateOrders`, and
each row `appVersion` and `updateOrder`:

```
updateOrder: null | {
  orderedAt, orderedBy, version,      // who, when, and the version they had seen
  takenAt,                            // null until the machine reports "taken"
  state, note, reportedAt             // the machine's last report
}
```

`updateOrders` is `true` only when the server could read the orders' rows:
without the table — a database the migration has not reached — the list is
still answered, without versions and orders, and no app sends the heartbeat
fields that would be written to that table. The heartbeat's two new writes
are guarded for the same reason: if they fail, the event is logged and the
heartbeat still answers 200 (a heartbeat refused here would end every
session within a day).

**A machine reads its own row.** An order waits for it while no word was
said of it and it was never taken — and again while its last word is
`taken` or `downloading`: the app may have been closed behind that word,
and its memory of the order went with it, so the machine that comes back
takes the order up again, from where its updater is. While the app lives it
holds the order it is acting on (the same one starts nothing twice), and it
remembers the one it answered: read again before the server has the answer,
it is not taken up a second time. Made again while the machine acts on it,
the work goes on under the new stamp. Every other word ends an order: by
`installing` the install is the scheduler's, and `done`, `failed` and
`current` are answers.

**A report is heard** only while the order is open (no word yet, or
`taken`, `downloading`, `installing`), or when it is exactly the report
already kept (the same one sent twice); and only for the order it names. An
answer is never rewritten: the `done` that an update the person starts by
hand says days later does not turn an order that ended another way into one
that succeeded. The rule lives in one function (`reportIsHeard`) and in the
Postgres `UPDATE`'s `WHERE`, case for case; the machine's version is kept
whatever becomes of the word.

**The order is the binding's**, and it is not made again inside the minute:

* An order belongs to the binding it was made under. When the machine's
  binding ends — signed out, revoked by the owner, every device of the
  account ended by a password reset — or is made anew, its order goes with
  it (the version stays). An order made under one account can so never fire
  on a machine that has since joined another.
* An order made again for a machine inside sixty seconds of its last one is
  refused (`429`), whatever became of that one. An order sets work off on a
  machine that is signed in — a manifest read, a download, the app closing,
  a line on its screen — so a machine of the account cannot set it off
  again and again. The minute is per machine.

**A machine that leaves, or is removed from, the account lets its order go**
(sign-out; the account ended by itself): nothing more is checked,
downloaded or installed for it, and no word is said of it. An install
already scheduled runs its course, as the person's own would.

## Trust and failure analysis

* **What moved, said plainly.** The order is an instruction to do what the
  machine would offer its own person: install what the site's manifest
  names, checked by size and SHA-256 against that manifest, over HTTPS to
  the same host. Nothing in an order is a path, a program, or an argument;
  a forged or replayed order can make a machine install the owner's newest
  release, nothing else. What is new is who can *start* that without a
  press: before, the person at the machine (two presses); now also the
  account server — a forged order on a machine's own row is enough, on
  every signed-in machine within one tick. The server and the manifest are
  the same host, so that is one trust to hold, and the app holds it with
  TLS alone (no certificate pinning, no signature on the installer): the
  integrity of the tracker and of the manifest is the whole of this
  feature's security. It was already the integrity every update rested on;
  an order only removes the press.
* **Who may order.** Both machines must be *active* rows of one account;
  the check is inside the one statement that writes the order, so no read
  could go stale between the check and the write. A machine of another
  account, a revoked machine and an unknown id all answer the same 404.
  The cooldown is read with the same authorization as the write: a caller
  who may not order for a machine never learns that it was ordered.
* **What a machine of the account can do** (the owner accepts that
  account = owner): order an update for any other machine of it, at most
  one a minute per machine — each one an unannounced close and update to
  the newest release at a moment of its choosing, overriding "Not now" and
  the automatic-checks setting; put plain text on other machines' pages
  through its own name (one line, 64 characters) and its notes (200); and
  leave a machine without its app where the relaunch fails (below). It
  cannot choose what runs.
* **The part that is not in this design's hands: the relaunch.** An order
  closes the app on the other machine, and the relaunch after an update is
  the one thing not understood on one of the owner's machines (ADR-025's
  0.17.1 addendum). On a machine where the app does not come back, an
  ordered update leaves it without the app until someone starts it, or
  until the next sign-in. So the ordering side is never shown a silent
  wait: a machine that has not answered says so after two minutes, and a
  machine that went quiet while updating says so. Until the relaunch is
  understood, an order is safest on a machine whose last update came back
  by itself.
* **Nobody there, and administrator rights.** The installer installs for
  the current user and needs no administrator (`installMode:
  currentUser`), so the install itself is unattended either way. With the
  admin setting on and an app that was *not* running elevated, the app
  that comes back asks for administrator rights as every launch does —
  a prompt nobody answers. From the code (not measured): that prompt holds
  the launch while it waits, the app then goes on without the rights, and
  its word `done` is said after that. An app that was running elevated
  (the usual case: the logon task starts it so) relaunches elevated with
  no prompt.
* **Known before this, and not made worse — for the owner's list.** These
  were found by the security review, read from the code and from this
  machine, and are left as they are (they are decisions about the app's
  install and admin posture, not about orders): (1) the app is installed
  per user, in a folder the user may write without elevation, and the
  logon task `DeepFluxHostAdmin` starts it from there at the highest run
  level — so a program already running as that user, unelevated, can
  already replace the app and be run elevated at the next logon, with no
  order and no env variable; (2) the staged installer is checked in
  `install()` and run by a task twenty seconds later from that same
  user-writable place; (3) `DEEPFLUX_TRACKER_URL` (any https host) and
  `DEEPFLUX_UPDATE_MANIFEST` (any address) are honoured by release builds.
  The first of these covers what the other two could give an attacker, and
  none of them needs an update order.
* **The server's store.** A new table, `account_machine_updates`, one row
  per machine (its version and its order). The migration is additive; its
  rollback drops the table, and the tracker that keeps orders tolerates
  the table being gone (above). The machines list — the query every
  machine's window depends on — is **not changed**: the order and the
  version are read by a second query and joined in the route.
* **What the receiving machine does when things fail.** The manifest
  cannot be fetched, or the download breaks: three tries in all — the
  second twenty seconds after the first failure, the third two minutes
  after the second (a machine that has just come on may not have its
  network yet) — resuming where the download stopped; then the order is
  answered `failed` with the reason. An order that has not started its
  download within fifteen minutes is answered `failed`; a download in
  flight is left to finish or fail on its own (a stalled one errors out by
  its read timeout). The machine is waiting for a restart to finish an
  earlier update: answered `failed`, saying so. The machine is already on
  the newest version: answered `current`. An installer the person's own
  presses already downloaded and verified is installed as it is. The
  manifest is read *before* the order is stored, so nothing is ever done
  on the strength of a status from before the order. The app's own setting
  that turns the automatic *checks* off does not stand in an order's way —
  someone asked.
* **A report that is lost.** The app exits to install, so its last report
  may not leave; the word `installing` is given two seconds to go first,
  and the install is not started if the order was let go meanwhile. The app
  that comes back reports `done` itself (it reads the marker the updater
  already writes), and until then the ordering side sees the machine go
  quiet, and twenty minutes later says so. A word that never landed does
  not make the machine act twice.
* **Input.** Every field is validated where it enters (the schemas): the
  version is dotted-numeric and short, the state is one of six words, the
  note is bounded, the order's moment is a number. On the app, the ordering
  machine must be named as a machine is, and its name reaches a log line or
  a notice as one line of at most 64 characters. The note is another
  machine's text, shown as text.
* **Audit.** The server logs `account_machine_update_ordered` and
  `account_machine_update_refused` (by whom, for whom, why); the receiving
  machine's `updates.log` says who ordered it and each step, and its
  window shows one line ("Update ordered from …").

## Verification

Run by the session that built it, 2026-12-22, on the uncommitted trees.

* **Tracker** — typecheck clean; the whole suite on the memory store, 514
  passed and 18 skipped (the Postgres files, run separately below); a
  production build. Against a real Postgres (a throwaway local engine,
  Postgres 19): the update-order statements 6 of 6 (the cooldown inside
  the write and its authorized read, the word's order, the order that goes
  with the binding), enrollment 5 of 5, the schema's privacy walk 7 of 7;
  the account store's own file 5 of 7 — the two that fail do so on the
  harness (a connection reset under concurrency) and failed the same way
  before this change.
* **App (Rust)** — the gate: format, clippy with warnings denied, every
  test in release mode — 519 library tests passed, 39 live ones held back,
  every integration crate green. New: the order's decisions by status, tries and
  time; the retry waits; the note's cut; another machine's text as one
  line; the version rule; the order parsed from a row (every malformed
  case); the heartbeat's fields only when asked for, and the word's order;
  the directory's new rows; the order request (signed over its path and
  body, the session header, every refusal worded, a target that is not a
  machine's id refused before any request); the IPC walk of the machines
  list.
* **Window** — typecheck, eslint, 290 tests in 19 files: the page's words for each
  state and threshold, the press, a refusal, a press then the list's word
  (by the server's stamp, older than this machine's clock), an answer that
  lands after another machine was picked, a Deeparzak from before the
  orders.
* **Two independent reviews of the whole diff** (correctness, and
  security; both read the working trees — neither had a shell). Every
  finding is fixed and tested: the page never showing the word after a
  press (a clock comparison); a word dropped while a heartbeat was in
  flight; the version sent unchecked; the order kept after the account
  ended by itself; the manifest read after the order was stored; an order
  taken up again after it was answered; an answer landing on another
  machine's page; an order outliving its binding; the server advertising
  orders without their table; the heartbeat failing on that table; no
  cooldown on re-orders; a word laid on an order made again; and the
  smaller ones.
* **Not verified, and only the owner's machines can:** a real order between
  two real machines; the unattended install and relaunch (the app leaving
  from the poller's thread, as the person's press leaves it); the
  administrator prompt nobody answers; the migration applied to production
  (the deploy's build runs it).

## 0.17.2 — released 2026-12-22 (the owner: "deploy")

- **App** `feat/deepclaw`: `e774790` (the update order: Rust and the
  window), **`67f4410` "release 0.17.2"**, tag **`v0.17.2`**; this record
  follows the tag. Pushed.
- **Tracker** `feat/account-password-rule`: **`4454a75`** (the server half
  and migration 0017) on `c8cdf59` — the landing's mark and account note,
  another session's commit of the same day, already live as
  `tracker-2dqtf8rjl` — then **`4612b4a`** (the manifest). Not pushed: the
  branch sits four commits ahead of origin — two another session's (the
  landing's title and mark), two this release's; publishing them is the
  owner's word.
- **Installer** `Deeparzak-0.17.2-x64-setup.exe` — **7,349,486 bytes,
  sha256 `6b1bd62820926399d8110f3c818db45648aac656173d47005307d6fae7f832bf`**
  — at the counted route, beside the 0.17.1, 0.17.0 and 0.16.6 installers,
  which stay served.
- **Production `tracker-6vxrrrmxk`**, aliased to remote.deepflux.space, over
  `tracker-2dqtf8rjl`. Its build ran `npm run db:migrate && next build` and
  its log says `apply 0017_machine_updates.sql` after sixteen skips: the
  table is on production.
- **Read back from production, spaced**: `/latest.json` served byte for byte
  as committed (1,580 bytes); a whole download at the manifest's own url —
  the counted route, one redirect — with exactly its size and its SHA-256,
  and identical to the built file; an unsigned order on
  `/api/v1/account/machines/<id>/update` answered 401 JSON
  `unsigned_request` (before this deploy that address was the HTML 404
  page), as did an unsigned heartbeat; the landing is the same page as
  before the deploy — 112 of its 116 visible sentences word for word, the
  other four carrying only the version, the installer's size and its hash;
  the whole-site check 34 of 34 (every installer, the legacy files, every
  picture, the font).
- **Gates on the released trees**: tracker — typecheck, 514 passed and 18
  skipped, a production build; the release commit after its bump — 69
  updater, heartbeat and directory tests in release mode; the rest as under
  Verification above.
- **What a machine does with it**: a machine still on 0.17.1 cannot take an
  order — it updates once from its own banner. From 0.17.2 on, the Update
  press on another computer's page orders its update, and that computer
  updates at once with nobody at it. The relaunch after an update is as in
  0.17.1 and is still not fixed: where the app does not come back on its
  own, an ordered update leaves that machine without the app until someone
  starts it or the next sign-in — and the ordering page then says that the
  computer went quiet.
- **Still not verified, and only the owner's machines can**: a real order
  between two real machines; the unattended install and relaunch; the
  administrator prompt nobody answers (the case in the trust section).
- **Left as it was**: the landing still says an update is "installed only
  on your press" — true of a machine's own banner, no longer the whole of
  it. The copy is the owner's.
