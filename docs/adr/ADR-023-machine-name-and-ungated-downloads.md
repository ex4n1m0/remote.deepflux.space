# ADR-023 — The machine's name reaches every list and the chat; the agent's downloads are not gated (owner's findings, 2026-12-20)

Status: **released as 0.16.5** (the owner's word, 2026-12-20 23:30), on
branch `feat/deepclaw`. The one change it needs on the account server went
out first (tracker `865d7aa` + `c24380e`), then the release's own manifest
(`8e3219a`).
Extends ADR-019 (the account's machines and its chat) and ADR-020.

## The owner's words (2026-12-20)

> "on the application i noticed there is a option to change the display name
> of the machines, i did that but it didn't change anywhere, not the the
> machines list on the left and not on the only humans chat, check that. also
> the agents downloads sites settings, not sure why we need this so remove it,
> the agent should have power to do anything the human ask for inside the app."

## The name: what was wrong

Settings' field ("This machine's display name — the name the others in this
account see for this machine") saved the name in this machine's settings
file, and nothing more. Three readers, none told:

- the rail on every machine shows the account server's own word for each
  machine (`label`), and the server fills that word ONCE — from the first
  heartbeat's `displayName` (`label = COALESCE(label, displayName)`) — never
  from a later one;
- a machine's own box fell back to its local name only while the server had
  none for it;
- the chat node reads its member name once, when it joins
  (`human_chat::spawn_node`), and the room has no rename.

**The first fix of the evening was wrong, and is recorded for how it was
caught.** It wired the app to the server's rename route
(`POST /api/v1/account/machines/{id}/label`). That route is the WEBSITE's:
it takes a browser's user session (a cookie or a Bearer token, the table
`user_sessions`). The app's sign-in is a machine session (the table
`sessions`, sent as `x-msp-session` with a signed envelope) — another record,
so the route would have answered 401 to every request an app can make. A
stub server in a test answered what it was told to, the Rust gates were
green, and it was found by reading the route's code against the client
before anything was built or shipped. Lesson: a stub proves what the client
sends, not what the server takes — read the route.

## The name: how it works now

**One word for a machine: the account server's.** Every list reads it there;
the chat goes by it; Settings is where it is changed in the app.

On the server (tracker, branch `feat/account-password-rule`): the heartbeat's
body may carry `label` (1–64 characters). A present one is SET — through the
same store write the website's own rename uses, for the account the machine
is bound to. The guard has already proved that the session and the signed
envelope belong to the installation in the path, so a machine can name only
itself. An absent `label` keeps the stored one, and `displayName` still
fills an unnamed row. No SQL changed: both stores use the methods the
website's rename and the directory already use. An older app sends no
`label` and is unchanged.

In the app:

- `AppSettings::name_told` — persisted. **The name is owed while the flag is
  false** — a typed one, or the computer's own once a typed one was cleared
  (a rename either way). A settings file from before the flag loads with a
  typed name owed and a blank setting told: a machine that never had a typed
  name does not override what the website gave it. A name the server's rule
  has no room for (its limit counts UTF-16 units) is not asked for.
- While owed, every heartbeat carries `label` = the name this machine goes
  by — at once on the tick a rename wakes it, then with every heartbeat
  until the directory reads it there.
- After each directory read: when the server holds this machine's name (or
  nothing is owed and it holds any), the flag is set — only while the local
  name is still the one the tick read, so a rename saved meanwhile stays
  owed.
- A rename in Settings, or by the agent's `settings_set`, sets the flag back
  and wakes the heartbeat (`commands::machine_renamed`).
- The chat node's name is the server's word for this machine's own row
  (under the wire rule the join takes), else the local name — still read
  once, at join. The chat loop remembers the name its node joined under;
  every tick the heartbeat asks it to go by the name the directory shows,
  and it starts again only under a different one (`Ctrl::Rename(name)`).
- **A tracker from before the field** (its schema is strict) refuses the
  whole heartbeat: it is sent again at once without the name, and the name
  is not offered for ten minutes — so a machine stays online on an older
  server, and the name lands when the server has the field. The three "a
  tracker can be from before this" retries (the name, the chat identity, the
  room) are one list now (`heartbeat_attempts`), each try saying less than
  the one before it.

What a person sees: a rename in Settings shows in this machine's rail and in
the chat within a second or two, and in every other machine's rail and chat
within its next poll (30 s). A rename made on the WEBSITE is not undone by
any heartbeat: every rail shows it at its next poll, and that machine's chat
starts again under it at its next tick.

## Decisions taken (the owner was told of each)

- **The account server's word is the name** — one for the lists and the
  chat. The Settings field keeps what was typed there; after a rename made
  on the website it differs from what the lists show until the next change
  in the app. Saving it unchanged changes nothing.
- **Once, on the first run of this build, a typed name wins** — so the names
  typed under 0.16.4 land by themselves, on each machine that runs 0.16.5.
  A machine that never had a typed name never wins: a name given to it on
  the website stays. Clearing a typed name in Settings is a rename like any
  other — the computer's own name goes everywhere (the independent review's
  finding: as first written, a typed name could never be taken back).
- A chat that starts again under a new name closes what waited in it as
  "not sent — the chat restarted", as every restart does. Renames are rare.
- The per-download question goes with the list (it asked about the list).

## The agent's downloads

Gone: the "Agent download sites" setting (`agent_download_domains` — its
store field, its IPC and window field, the Settings row) and the
per-download card (`CONFIRMATION_GATED_TOOLS`, `dl::host_allowed`).
`download_file` runs like every other tool. A settings file that still
carries the old key loads as ever (the key is skipped; a test holds it).

Kept: `ask_the_human` — a question the agent asks, not a gate on a tool. Its
card is Yes / No ("No answer in 5 minutes counts as no."); the IPC names are
unchanged.

What the model is told names neither the list nor an approval: the tool's
description and a line of the agent's instructions still did after the code
was removed — the independent review caught it, and a window test now reads
the Rust source as text and holds it. (Plain-HTTP downloads stay refused, as
before: that rule is not the site list.)

The Config dialog reads the settings again as it opens, and its form is
seeded from each new copy: a name the agent changed meanwhile is shown as it
is, and a later Save does not send the old one back (the same review).

## Verification

All on the dev machine, 2026-12-20, on the tree this record was written
with.

| Gate | Result |
| --- | --- |
| Tracker | `npm run typecheck` clean; `npx vitest run` — 34 files passed, 2 skipped (the Postgres suite, which runs in CI alone): **386 passed, 12 skipped**. New: a heartbeat that carries `label` sets it over a name given on the website, and the directory reads it; absent keeps it; malformed (empty, blank, 65 characters) is 400 `invalid_body` with nothing written; a revoked machine's heartbeat is 404 and names nothing |
| Window | `npm run typecheck`, `eslint .`, `npx vitest run` — pass, pass, 16 files / 216 tests. Two of the review: what the model is told names no approval and no site list (the Rust source read as text); the Settings form is seeded again by each new settings copy |
| Rust | `cargo fmt --all --check`, `cargo clippy --release --workspace --all-targets -- -D warnings`, `cargo test --release --workspace` — clean, exit 0, **534 passed, 0 failed, 41 ignored** (app lib 421). Seven new for the name: when it is owed (a typed one; the computer's own after a cleared one; one too long for the server's rule is not); when the directory says the server holds it; the name shown; the tries of a refused heartbeat, and what the try that was taken says about the tracker; the heartbeat body with the name (signed, to this machine's own route) and without it; a settings file from before the flag, by its name. The direct-message module's isolation test now forbids it `Ctrl::Rename` too |
| Independent review | of the whole diff in both repos, by reading (it had no shell, ran nothing): **no blocker**. Two should-fix, both taken: the model was still told of the download approval (the tool's description and a line of its instructions); a typed name could not be taken back (clearing it is a rename now, and a settings file from before the flag with a blank setting loads told). Taken too: the name flag is written only after the tick's "still this account's thread" check; which fields a refused heartbeat's taken try blames is one tested function (`fields_refused`); `Ctrl::Rename` in the isolation test; the server logs the heartbeat's rename like the website's (`c24380e`); the Config dialog reads the settings again as it opens. Left as they are, known: the flag is not per account (a machine moved back to an account whose row keeps an older name shows that name until its next rename in the app); a chat that joined before the first directory read starts once more if the server's word differs; a name of more than 64 UTF-16 units is refused by the server's rule (the heartbeat's own `displayName` always was) |

Not verified by the agent: the name landing on the owner's machines (it
needs 0.16.5 on both of them) — in the other
machine's rail, and the chat under the new name; the Yes/No card in a live
app; the Postgres store (the two store methods the route reuses are the ones
the website's rename and the directory already use in production).

## The release (0.16.5)

App `abb66fa`, tag `v0.16.5` (`1bf3355` the owner's two findings, `4b7f311`
the review's fixes, `abb66fa` the version); installer
`Deeparzak_0.16.5_x64-setup.exe`, 7 035 726 bytes, SHA-256
`06e34e3fa94ff22c3b21a5f950307d794f666ad325ffcc3d468820600fcafc0b`; tracker
manifest `8e3219a`; production `tracker-kfzbmkfc8` (after `tracker-abo4uw0oh`
and `tracker-oqjbjnt0g`, the server change of this record). One real agent
turn with the 69 tools on the release tree, through the account server.
Checked from the site: the manifest says 0.16.5 and its url is the counted
route; a whole download at that address has the manifest's size and hash
(and is this release's first counted download); the 0.16.4 installer is a
404 on both its paths; the landing names 0.16.5. The server went out first,
so no machine meets a tracker that refuses the name. Neither repository was
pushed when this was written. What is left to the owner's machines: the
update itself (two presses each), and seeing the names already typed land.
