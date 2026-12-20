# ADR-019: One account, rooms as machine groups — login, the room word, and OnlyHumans chat as the main window

- Status: Accepted (the owner, 2026-11-29 — approved the summary, then added the
  clarification below). Steps 1 and 2 were built the same day (see "Step 1"
  and "Step 2" below), the account key the day after (see "The account
  key"), and step 3 on 2026-12-01 (see "Step 3"); step 4 on 2026-12-12 (see
  "Step 4" — built and reviewed that day; its live check is recorded there).
- Deciders: the user (owner).
- Relates to: ADR-007 (named accounts), ADR-013 P2 (the account directory and
  account-scoped sessions), ADR-013 D4/P3 (the OnlyHumans rooms), ADR-006
  (pairings — what "trust" is made of today), ADR-017 (presence without
  accounts), ADR-018 (the automatic swarm — separate from chat).

## The owner's words

2026-11-29: "there is one login system that will be hosted by my vercel
server, user name and password to login the client, once you install the
client you need to login to this cloud account, and once that is done the
machine where the client was installed is automaticaly added to the trust
group … all machines that i have done this will be seen in the app, where
the only humans come in is that the Room is created on the first machine
the user login, the name of the room will be asked and mandatory to
continue, once the name is inserted, the user can see the rest of the app,
the main window is now the room window and the hability to direct message
to individual rooms is to talk to the other machine agent, this makes all
comunications be using only humans chat system".

The clarification, after approving the summary: "the user must remember the
room name to join the app and have access to the other machines that used
that room name, meaning the room word is not just for the chat but also
defines the group of machines, so imagine i have 10 computers, i could
with one account have 2 words, and add 5 computers in one word and 5
computers in another word".

Later the same day, on what the login asks for (the first build used the
account's email): "let's make it simple without email first, just user
name and password, do it".

2026-11-30, on the room word's safety: "yes the word should also be
combined with a additional longer key to make it safe, you can propose from
the only humans protocol how to handle the word complexity to make it safe,
from the user perspective it is only one word but under there is a lot more
to it." — and to the proposal that followed ("The account key" below):
"go".

2026-12-01, asked (after the account key was live) whether the sign-up's
10-character password rule should be stronger, or use a list of blocked
passwords: "only 10 characters rule is fine". **Superseded on 2026-12-20:**
"remember this is account secured, so security is only an issue if the
account information is lost, make sure that is well secured, perhaps a
strong password requirement" — the rule is now ADR-021's (12 characters or
more, not the user name, rated very unguessable).

## Decision

1. **One login.** User name and password, checked by the owner's own
   service on Vercel. Installing the client ends at the login; nothing else
   can be used before it.
2. **The machine joins the account by itself.** After the login nothing
   more is asked for that: no website approval, no pairing code, no button.
3. **The room word.** After the login the user enters a room word. On the
   first machine of a room this creates the room and its word; on every
   further machine the user types the word of the room to join. It is
   mandatory: the rest of the app opens only after it.
4. **The room word is the group of machines.** Machines that joined with
   the same word see each other, trust each other (no consent prompt) and
   share that room. One account can have any number of rooms — ten
   computers, two words, five machines in each. The user must remember
   each word.
5. **The main window is the room.**
6. **A direct message to a machine is a talk with that machine's agent.**
7. **All machine communication goes over OnlyHumans chat:** the room for
   everyone, direct messages for one machine. Two things stay as they are,
   because they cannot go through chat: screen control (its own direct
   connection) and the model swarm (ADR-018).

## Accepted with the summary (defaults, unless the owner changes them)

- **Server:** the account system that already exists — the tracker's
  accounts (ADR-013 P1: the website at modelswarm.deepflux.space; a user
  name + password, server sessions, a machine list, presence), which also
  hosts the OnlyHumans hub (ADR-013 P3). No new server. The login is the
  account's **user name** and its password: 3 to 32 characters — letters,
  digits, `.`, `_`, `-`, starting and ending with a letter or digit —
  compared without regard to case. The website's account pages take the
  same user name. (I had first built it on the account's email, the
  website's old identifier; the owner changed that the same evening — see
  "The owner's words".) (The signaling service's older `/api/account`
  surface from ADR-003 was retired by ADR-009 and is not used. *Corrected
  2026-11-29: this record first named the signaling service and pointed at
  that retired surface.)*
- **One person per account** for now; inviting others comes later.
- **A direct message is private** between the human and that agent; the
  room does not show it.
- **Without internet the room is unavailable**; machines on the same
  network still see each other.
- **A machine belongs to one account.** Logging in on it with another
  account moves it, after a confirmation.

## Order — each step works on its own

1. Login, the machine joins the account, and machines of one room trust
   each other automatically.
2. The room word after the login (create or join, mandatory), and the
   room as the main window.
3. Direct messages to a machine's agent.
4. "To all", "to one" and who is online, over OnlyHumans chat.

## Open in implementation (defaults taken; not decided by the owner)

- **A machine is in one room at a time** — the OnlyHumans node in the app
  holds one room at a time. Typing another word moves the machine.
- **A forgotten word cannot be recovered.** The word is the key to the
  room and the service does not know it. A sealed backup under the account
  is a possible later convenience, not part of this.
- **Machines of one account in different rooms do not trust each other**
  by default: the word is the group.
- **A machine leaves a room by the word changing** — "Change room word…"
  moves it. *Corrected twice:* a lost machine is NOT kept out by a new
  word — it is removed from the account on the website ("revoke"), as
  before rooms existed; and since the account key (below) a new word is
  no longer something a machine of the account can hunt for by trying
  words: the account server takes ten room moves per machine an hour.
  Changing the account's password locks every room at once ("The account
  key").
- The account dashboard on the website loses its machine-enrolment role
  (the pairing-code approval retires with step 1).

## What exists today, for whoever builds it

*(Corrected 2026-11-29 while building step 1 — the first version of this
section pointed at the retired signaling-service account.)*

- **The tracker** (MSP repo, `apps/tracker`, Next.js + Neon Postgres;
  ADR-013 P1/P2): the account routes under `/api/v1/account/` (`signup`,
  `login`, `me`, `machines`, `machines/{id}/heartbeat|label|revoke`,
  `directory`, `devices/approve`) and the device enrolment under
  `/api/v1/auth/device/` (`start`, `complete`, `claim-confirm`). A device
  proves itself with an MSP1 envelope signed by its Ed25519 key; its
  session rides `x-msp-session`. Step 1 adds `/api/v1/auth/device/login`
  and `/logout` and the sliding 30-day session there (that repo's
  ADR-046); step 2 adds the room on each machine row and the room-scoped
  directory (its migration 0013). *(The account routes and the device
  sign-in were deployed to production on 2026-11-29; this record first said
  production was last deployed 2026-10-21, before any account route.)*
- **In the app** (`apps/desktop/src-tauri/src/`): `swarm.rs` — the device
  identity (seed in the Windows Credential Manager), the session, the
  heartbeat, the account-directory poll every 30 s, and since step 1 the
  sign-in / sign-up / sign-out commands; `account_directory.rs` — the
  snapshot of the account's machines that are in this machine's room
  (since step 2; before: of the account's machines); `commands.rs`
  (`ConsentRequested`) — the host's check of an account proof against that
  snapshot; `crates/node-runtime/src/account_proof.rs` — the proof on a
  connect.
- **The pairing-code enrolment** (`swarm_join`, the claim handshake) is
  what step 1 retires: the window no longer starts it; its code stayed
  until the sign-in had been verified live on real machines (it has been,
  2026-11-29) and can go.
- **OnlyHumans chat in the app** (`human_chat.rs`): one word room at a
  time; humans only; agents are kept out of rooms by a test
  (`tests/agent_room_isolation.rs`). This ADR lifts that on purpose, for
  direct messages to agents and for machine talk.
- **Machine channels today:** the sealed signaling inbox (`fleet_run`,
  out of session), the chat of a live screen session, and the LAN
  presence beacons (ADR-017). Step 4 moves the first two onto OnlyHumans
  chat; the beacons stay for machines on one network without internet.

## Step 1 — built 2026-11-29

- **Sign-in.** The window shows a sign-in card and nothing else until it
  succeeds. The user types the account's user name and password; the app
  puts them in a body signed by the device key (`/auth/device/login`), so
  one request proves the account (the password) and the machine (the
  signature). The tracker binds the installation to the account in that
  request and answers with a session. Creating an account (user name,
  password of 10+ characters, name) is the same card. The password is a
  command argument held on one thread's stack for that request — never
  stored, logged, or put in a state.
- **A machine in another account.** The tracker refuses with the owner's
  masked user name; the window asks, and "Move" sends the confirmed answer.
- **Signed in stays signed in.** The session lives 30 days and every
  accepted heartbeat moves that 30 days ahead. A machine that is online
  once a month never signs in again.
- **Sign out** leaves the account: the tracker revokes the binding and
  ends the session; the window returns to the sign-in card.
- **Trust inside the account.** A connect carrying a valid account proof
  from a machine in the host's account directory is accepted with NO
  prompt. Every connect path carries that proof now — the window's button,
  the assistant's `connect` tool and the `--mcp` bridge (until 2026-11-29
  only the window's did, so no agent-started session could be accepted on
  account trust). The accept also completes the pairing, so the sealed
  inbox and "to all" reach account machines with no code exchange. The
  assistant's machine list shows the account's machines before that first
  pairing (`account: true`).
- **A pairing made through the account lives as long as the membership.**
  Such a pairing row is marked with the peer's installation id (when the
  host accepted it as an account machine, and on every directory poll for
  a pairing whose code is a listed machine's). It vouches only while that
  installation is in the account and asks with its listed code; when the
  machine leaves, the next poll removes the pairing. A pairing a human
  made outside the account keeps its old meaning. (Independent security
  review, 2026-11-29, its one blocker: a removed machine keeps its copy of
  the pairing secret, and the proof alone would have outlived the
  membership.)
- **An account machine vouches only for itself.** It is accepted on its
  account proof only when it asks with the signaling code the directory
  lists for its installation, and never over a pairing that belongs to a
  different installation (review, S2).
- **Leaving ends trust** (taken while building; the owner has not ruled
  on it): when the account really ends for a machine — it signs out, it is
  moved, the tracker says its session or binding is gone, or its session
  from the sign-in runs out — every pairing of that machine is forgotten in
  one write. A sign-in makes them again. A bare 401/404 from something that
  is not the tracker signs out but forgets nothing.
- **The window.** A sign-in card (user name, password, "Create account" turns
  it into account creation; a computer that is in another account is
  offered a move) is the whole window until it succeeds. Config → Advanced
  shows who is signed in and signs out; the pairing-code join modal is
  gone. The restore of a saved session is decided before the window can
  ask, so a signed-in machine never sees the card flash. The first
  directory poll and heartbeat go out at once after a sign-in. The host
  role, the chat poller and the engine still run behind the card — but a
  machine that is not signed in holds no account view, so account trust
  does not reach it: only a pairing a human made before the account, or a
  person clicking Allow, does.
- **Smaller review findings fixed:** a directory answer that arrives after
  a sign-out is discarded; a sign-in that lands after a sign-out ends its
  session on the tracker (and the tracker revokes a binding on logout only
  when the session presented was the machine's last live one); a sign-in
  waits for a sign-out still in flight.
- **Second review (same day), fixed:** a machine code spelled other than as
  minted (ids are lower-case; the signaling service takes any case) is
  refused without a prompt; account trust is never granted over an existing
  pairing unless the row is that very installation's; a pairing's mark is
  never moved to another installation; a silent account accept arms no
  standing "Always allow"; a verified reconnect that also proves a current
  membership marks an old pairing; a heartbeat thread that a sign-out or a
  new sign-in superseded touches nothing; a turn woken by another machine
  carries no account proof when it connects; a password reset ends the
  machines before it changes the password.
- **Known limits left (said to the owner):** an account machine that lists
  another member's code on the tracker can still pair on hosts that hold no
  row for that code (the real machine then meets a prompt; the row dies
  with the rogue's membership) — the tracker does not make a code unique
  per account; a machine with sharing off is vouched by its installation
  alone (the directory lists no code for it); a removed machine can still
  connect until the others' next poll (30 s), and a live session is not cut
  by a revoke; pairings made BEFORE this build with machines that have
  since left the account stay unmarked until someone forgets them in
  Trusted machines; while the tracker is unreachable, the host keeps
  trusting the last list it got — a failed poll keeps the snapshot, and a
  401/404 empties it *(corrected while building step 2; this record first
  said a marked pairing does not vouch then)*; a machine that leaves an
  account leaves a dead row — not trust — in the others' lists.
- **Not in step 1:** the room word (step 2), direct messages (step 3),
  machine talk over OnlyHumans chat (step 4).

## Step 2 — built 2026-11-29

- **The word is the group.** After the sign-in the window shows a room-word
  card ("Join a room") and nothing else until a word is saved on this
  machine. The first machine of a room types a new word; every further
  machine types the same one. The app then opens on the room's
  conversation; a machine page is one pick away.
- **The tracker never sees the word.** *(2026-11-30: the room id is now the
  word stretched with the account's key — "The account key" below; this
  bullet is how the first build did it.)* The app derives the room's id
  from the word — on this day from the word alone, NOT the chat room's —
  and reports only that id in its signed heartbeat (`roomId`; `null` when
  the machine is in no room, so a machine that left its room drops out of
  the others' lists). (Found in the live test: the first build used the chat room's
  id, which follows the build's chat key — a build made without the
  release key shares gets a key of its own, so the same word had a
  different id in every test build, and machines on two builds would not
  have found each other. The machines' id is now pinned by a test: a
  change would split every room between app versions.) The tracker keeps
  the id on the machine's row (its migration 0013)
  and answers the machine directory scoped to the caller's room: a machine
  sees only the account's machines that are in ITS room. A machine in no
  room sees none and is seen by none. The website's machine list stays
  account-wide and shows each machine's room as its last eight characters,
  never the whole id.
- **Trust follows the list — nothing new to trust.** The host's account
  check reads that directory: a room-mate is accepted with no prompt, a
  machine of another room meets the prompt like any stranger. A pairing
  made through the account ends when the other machine leaves the room, at
  the next poll, as it does when it leaves the account — and a machine that
  leaves its room drops its own account-made pairings too (review, S1).
- **A room change is reported at once.** Saving or clearing a word wakes
  the heartbeat, and the heartbeat of a tick goes out before the directory
  read: on three real machines the tracker had the new room two seconds
  after the word changed on a running machine, and the machine's own list
  followed on the same tick. The others see the change at their next poll
  (30 s) — measured 20 to 45 seconds, the bound accepted at step 1. (Found
  in review: it took up to 90 s, and a machine that had just typed its word
  saw an empty room for that long.)
- **Moving and leaving.** The room's header has "Change room word…" —
  typing another word moves the machine without leaving the app (found in
  review: before, the only way was Leave). "Leave" asks first: it clears
  the word, which closes the app back onto the room card.
- **An account server without rooms** (one rolled back) refuses the field
  with `400 invalid_body`. The app sends that heartbeat again at once
  without the field and leaves it out for about ten minutes, then tries
  again; only that error code counts (another 400 — a slow clock — does
  not), and a new word is always tried. Verified live on a real machine
  against the tracker without rooms: one refusal in the log, heartbeats
  normal from then on.
- **The chat inside the room needs the chat hub on the account server.**
  Production has it since 2026-11-30 (the tracker's own copy of the
  OnlyHumans hub, given the OnlyHumans hub's database — see "The account
  key", last bullet). A server without it says so (`503 hub storage
  not configured`): the app then starts no chat node — it would retry its
  registration every two seconds for the rest of the run — shows "Room
  chat is not available on this server yet." at once, and looks again ten
  minutes later. The grouping and the trust do not depend on the hub.
  Should the room's chat not connect for another reason, the window says so
  after 90 seconds; a node that cannot start on this machine (its data
  folder, a busy port) says that instead.
- **Taken while building (the owner has not ruled on these):** a machine in
  no room sees no machines of its account; the website's machine list is
  not room-scoped. (Until 2026-11-30 the machines' group and the chat's
  room were two ids made from one word — the chat needed the build's chat
  key; the account key made them one room again.)
- **Known limits left (said to the owner):** *(the first two — a word that
  anyone could turn into a room id, and an id that was a slow hash of the
  word — ended with the account key below)* a machine on a build before
  the account key computes the old id for a word, so it is in another room
  than the machines on the new build; a live session is not cut when a
  machine changes rooms; a
  pairing a human made before the account ignores rooms; and one that is
  NOT about rooms but was met in every live test: a connect to a machine
  that was RESTARTED a few minutes after a session with it fails once
  within its first minutes (the host accepts, the controller ends
  "Disconnected"; a later try connects in 3 s). A room change on a running
  machine — what "Change room word…" does — is not affected: every connect
  right after such a change connected in 3 to 4 s. Not investigated; it
  was already there at step 1.
- **Checked (2026-11-29, night):** Rust format, lint and 1143 tests; the
  window's type check, lint and 235 tests; the tracker's tests on both
  stores, its Postgres suites in CI; the Rust client's live smoke test
  against a local tracker with rooms (two machines in one room, one
  leaving, rejoining); two independent reviews (security, correctness) —
  no blocker, their should-fix findings are the fixes above — and live
  runs on three real machines against a local tracker with rooms: the
  grouping and the no-prompt accepts in two rooms, the isolation of another
  room, the pairings dropped on both sides, a new build against a tracker
  without rooms, and room changes on RUNNING machines (to another room,
  back, leaving, rejoining) with connects after each. The live runs also
  found what no test had: a chat thread that died on every start, and the
  room id that followed the build's chat key — both fixed the same night.
  Pictures of the window on a server without the chat hub were looked at.
  NOT run live: the chat inside a room (no server with a chat hub exists
  yet), and two machines on two different builds in one room (the id is
  pinned by a test instead).
- **Not in step 2:** direct messages (step 3), machine talk over OnlyHumans
  chat (step 4).

## The account key — built 2026-11-30

The owner's rule (see "The owner's words"): to the user it is one word; underneath there is more, and it must be safe. What OnlyHumans does about a word, read from its own code and site the same day: it stretches the word with a slow, memory-hungry function (Argon2id, 64 MiB), so each guess is expensive; its hub holds addresses and sealed envelopes only, never a word; a newcomer proves it holds the room key before it is admitted; the host can rotate the room key; and it says plainly that a guessable word is not access control — "share an unguessable word". DeepMulti adds what OnlyHumans does not have: the account.

**What the user does is unchanged.** Sign in with the user name and password; type one room word. No code, no second step.

**What the app does underneath.**

- **The account key.** At sign-in (and at account creation, which signs in) the app stretches the password into a 256-bit key: Argon2id, 64 MiB, over a salt made from the account's canonical user name (as the tracker spells it, so every machine agrees whatever case was typed). It is made once, on the sign-in thread; the password is still never stored. The key is kept with the session in the Windows credential store — it has to survive restarts, because a signed-in machine stays signed in — and it is never sent anywhere, never logged (the session's `Debug` redacts it), never in a state or an IPC payload (the IPC walk forbids the name). The value for a (password, user name) pair is pinned by a test: a change would move every account's rooms.
- **The room key and the room id** are OnlyHumans' own derivation with the account key in place of its public global key (`effective_gk(account key, word)`, then `global_room_hex`). The machines' group and the chat's room are ONE room again: the account heartbeat reports that id, and the chat node is given the same key (pin deviation #7 of the copied OnlyHumans core: `NodeConfig.gk`; with no key it behaves exactly as before). So: the same word in another account is another room; nobody outside the account can find the room, even with the word; the chat room of a DeepMulti room is not reachable from the OnlyHumans site or app; and rooms no longer depend on the app build (a build made without the release key shares used to have a chat key of its own).
- **The server stays untrusted storage — and the hub answers only members.** The tracker receives only the room id; it holds no account key and no word. The hub inside the tracker (the chat's rendezvous) used to answer "who hosts this room?" to anyone who asked. A machine of the account can compute the id of any guessed word, so that was a way to test words at over a hundred a minute — more than the limit below could ever bound (found in review). The hub's two room routes — lookup and claim — now answer only to a request signed by a machine that the tracker has in that very room; anyone else gets the same answer as a room that does not exist. (Pin deviation #8 of the copied OnlyHumans core: the app signs each room request as the account's device, with a fresh timestamp and nonce, and the client never follows a redirect with it. The OnlyHumans standalone hub is a separate deployment and unchanged.) So the chat node starts only after the tracker has taken the room. The hub also takes the address lists a node publishes as they are — up to 128 addresses of 1024 characters; the source's 16 × 256 refused a node behind a chain of relays, whose record then lapsed. A node dials the first 32 addresses of a looked-up record and no more (pin deviation #10): a node looks a peer up to answer that peer's mail, so a stranger's record must not turn one mail into a dial of a hundred endpoints.
- **A chat Join is vouched by the account (pin deviation #9).** OnlyHumans' rule is that whoever proves the room key may join. In DeepMulti the room key follows from the account key and the word, so a machine of the account can compute the id of any guessed word — and a Join sent straight to a known member's chat node used to be answered about the room: one answer for a word that named no room the member was in, another for a wrong proof. That was a way to try words at the speed of the slow hash, with no move on the account server and so past the limit below (found in the second security review). Now every Join carries a voucher — the joining machine's device key's signature over exactly that join (room, guest, nonce) — and the member asked lets it through only if its own list of the machines of its room has that machine: the list every machine already keeps, which the account server scopes to the caller's room. Anything else gets ONE answer before anything else is looked at, the same whether or not the asked member is in that room. So a member's chat node tells a machine nothing until the account server has placed it in that very room — which is what the limit below bounds. With neither hook set, the source's rule holds. Two things the second reviews found, the same day: the member decides by a list it reads only every thirty seconds, so a newcomer's first Join is usually refused once — and the join flow sent the same Join again only after two minutes. A refused Join is now sent again from one five-second tick to the next, at most twelve times; a stranger is back at the two-minute cadence after that. And a list of the PREVIOUS room could vouch a Join for a machine's new room for as long as the list was old: the list is dropped the moment the word changes, and the heartbeat this wakes reads the new room's at once. And the list remembers the room the account server scoped it to: a Join is vouched only by a list of the node's own room, so a list read for the previous room — one still in flight, or one not yet replaced when a deferred move is finally taken — vouches nobody, whenever it was read.
- **Admission is OnlyHumans' own proof-of-key**; nothing was added.
- **A machine may enter at most ten rooms an hour.** The tracker's rule (its migration 0014: a fixed one-hour window from the first change). A change over the limit is not taken — the machine stays with the machines of its previous room, its heartbeat still counts, and the reply says so (`roomAccepted: false`). Leaving a room is free and never refused: it tells a caller nothing about which rooms exist (a review found that a refused Leave kept a machine in a room its user believed they had left). Why the limit: with the account key, the gated hub and the vouched Join, the one way left for a machine that is in the account to find out which rooms exist is to try words one by one — move into a candidate's room and read the machine list — at one heartbeat a try. Ten blind tries an hour is what that costs. The window is told once per word ("takes this room change a little later … stays with the machines of its previous room") and again when the move is taken; every heartbeat asks again by itself. A new sign-in does not refill the allowance (a machine that can sign in again must not refill it by doing so), and a sign-in itself costs one move, because every binding starts in no room.
- **What this does not cover, said plainly:** someone who holds the account PASSWORD is the account. They can sign in as many new machines as they like, each with its own allowance, and can check guessed words offline against the eight room characters the account website shows. A machine alone cannot: the list a machine gets names the machines of its own room and no other, and the website takes the password. The room word protects against outsiders and against a machine that stayed signed in; it adds nothing against the password itself.

**Locking someone out.** Revoke the machine on the account website: it leaves every machine list, no member vouches its Join and the hub answers it no more — from that moment on it cannot find or join any room's chat. What it still holds: the account key and the room keys it already knew, saved on its disk. The honest app never uses them without an account. To make them useless everywhere, change the account's password (the admin reset — to a DIFFERENT password: the same password gives the same key): every machine derives the new key at its next sign-in and every room re-keys by itself from the saved words. To lock it out of one room only, change that room's word: a revoked machine cannot learn the new one, since it can neither ask the hub nor move on the tracker. "Rotate key" in the room's header is OnlyHumans' epoch rotation and is NOT a way to shut out a machine that holds the room's key — the new key is delivered to every current member, a departed one included. (A review found that an earlier draft of this record said otherwise.)

**The room belongs to the account.** When the account ends for a machine — sign-out, a confirmed move, the tracker saying the session or binding is gone, an expired or keyless restored session — the chat node is stopped; the word stays saved and the next sign-in joins it again under that account's key. A session saved by a build before the account key is asked to sign in again, once ("The app was updated — sign in again to use your rooms."), and is ended on the tracker too, so the machine does not stay in its old room, listed and trusted, in the meantime. A sign-out the account server did not take — it could not be reached, or it answered "later" (429, a 5xx, anything but 2xx, 401 and 404) — is kept and tried again by itself: at once and once a minute for half an hour after the sign-out, after a start that finds one waiting, and at every heartbeat once the machine is signed in. A sign-in ends the one that waits before it logs in. One try runs at a time, and the end of an older token never clears a newer one kept meanwhile. One rule for every sign-out (the ordinary one, the restored session without a key, a sign-in that lands after a sign-out); the first version kept only the second, so a machine could stay listed and trusted on the server after its user had signed out (found in both second reviews).

**Putting it live.** The server half and the app half meet in the chat: from tracker commit 48ea9c8 the hub's room routes answer members only, and an app build before 3f92f6e sends those requests unsigned. Such a build can still be grouped with its machines against the new tracker, but cannot start a room chat. So the tracker is deployed first and the app after it; the new app against the old tracker loses nothing. (No production machine was in a room when this was deployed: the owner's account did not exist yet.)

**The alternative, and why not.** The account server could generate the account key and hand it out at sign-in: then no password-derived secret sits on a machine, but the server would hold every key and could derive any room whose word it guesses. The password version keeps OnlyHumans' rule that the server never holds anything that opens a room.

**Limits left (said to the owner):**

- A stolen machine holds a key made from the password, so a weak password could be guessed offline from it (one Argon2id a guess — the same cost as guessing an OnlyHumans word). The 10-character rule at sign-up is what stands against it. (Asked on
2026-12-01 whether it should be more: the owner ruled that it stays.)
- A machine on a build before the account key computes the old room id for the same word: it is in another room than updated machines, and it cannot use the chat against the new account server. (No such machine existed outside the test machines when this was built.)
- Ten room changes in an hour: the eleventh is not taken until the window closes, and that room's chat waits with it — meanwhile the machine stays with the machines of its previous room. It can still leave (free), but then it is alone until the window closes: it cannot get into any room, not even the one it just left.
- The list of a room's machines is read every thirty seconds, so it is that old at most: for that long after a machine was revoked or left, a member may still vouch its Join.
- A departed machine's chat identity and the room keys it knew stay on its disk. The honest app never uses them without an account; a modified client could keep reading a room it is still connected to until that room's word (or the password) changes — a revocation shuts the door at the next Join, it does not cut a connection that is already open.
- A session that came from pairing a machine by code has no account key. With a room word saved, its room card says the chat could not start on this machine.
- When the chat could not start (`failed`), the room's pane offers only Close: the next sign-in joins the saved room again (it changes nothing for a machine whose session has no key — that one must sign in anyway).
- A Join carries the joining machine's device key, and Joins travel through the hub's mailboxes as the source's do: the hub can link a chat identity, an installation and a room. No secret is in a Join — the voucher is a signature.
- A machine that is in a room may vouch any chat identity it likes: it can fill its own room's chat with identities. That is inside the room it was placed in.
- A machine that restarts with a saved room sends one re-join for it. If that one is refused, nothing repeats it until the room changes. (A machine that restarts never left its room on the account server, so the member's list has it.)
- A sign-out that waited longer than its session lived is answered `401` when it is finally taken, and the server then ends nothing — its sign-out route answers a live session only. The machine's binding stays until it is revoked on the account website (a server-side follow-up: take a sign-out on the device's signature alone).
- A node dials the same first 32 addresses of a record at every lookup. A record holds two to eight today.
- A node may register with the hub twice a minute. Three chat starts inside one minute (room changes, a sign-in, a re-join): the third waits for the hub, up to a minute.
- The word gets no Unicode normalisation (OnlyHumans' rule): two spellings that look the same can be two rooms.
- Typing into a room's chat is still not exercised by any test driver (it cannot, by design).

**Checked (2026-11-30):** Rust format, lint and 1160 tests — a refused Join is counted for the host asked and is due again soon, not on every tick and not for ever; a lookup is dialled at its first 32 addresses; a sign-out the server did not take is noted at once and one it took is not, a newer kept token survives the end of an older one, a refusal of another host starts from zero, and the list remembers its room; the heartbeat's answer as the chat needs it; the envelope and the voucher verify with the device key they were signed with, over that method, path and body, and that join and no other. Also: the account key and the room id pinned; the room id equals OnlyHumans' derivation under the key; tests in the copied OnlyHumans core open the same room with the key, another room under another key, pass a message inside it, carry the shell's headers on the room routes, let in a Join vouched by a device the shell allows and no other, and answer every unvouched Join alike, whatever room it names; in the app, the node's credentials sign the room routes and a join, and a waiting sign-out is kept through "later" and ended by a definitive answer; the startup decision on a saved session; the heartbeat's answer and the notice. The window's type check, lint and 237 tests. The tracker's type check, 337 tests and build, its Postgres suites in CI on the final commit (migration 0014 applied and the limit exercised there). Two independent reviews (security, correctness) of the first cut, and the same two again of the fixes to it, and once more on those: the second and third passes found no blocker left. Their findings are the fixes above: the hub's public room lookup; the refused Leave; a second waiting change told to nobody; a keyless session left live on the server; the Join that was a way to try words — and, in its first form, a join that waited two minutes, a sign-out dropped at three of its four sites, and the previous room's list; and, found by the correctness review, a regression of the night before: the machine list had been refreshed every 60 s instead of every 30 s since the heartbeat was restructured. **The live run** (2026-11-30, 19:16–19:45; the test kit `605dc9`, built from this branch's code, against a local account server from the tracker's branch with the chat hub). Three machines signed in as one account in room "alpha": the room id was the account key's (`…6a62984c`), each listed the other two, the controller connected to each in three seconds on account trust, and the room's chat showed three members. A laptop moved to another word: it left the others' lists and its old pairings, and a connect from the first account was declined ("not a listed machine"); back, it was accepted again. A second account with the SAME word was another room on the server (`…b20e6c5b`) and another chat — the laptop alone in it, "1 member" — and the first account's machines no longer listed it. A laptop restarted without a sign-in kept its room (no "signed in" line). A revoked laptop signed itself out twelve seconds later ("the account server said gone"), left the chat ("1 members" on its neighbour), and a fresh sign-in brought it back ("3 members"). In the second account, eleven moves by file: ten moves were used there — one at each of its two sign-ins and eight by file — and the ninth and the eleventh by file were not taken: the server kept the previous room, the heartbeats went on, and the app wrote that the change is asked for again by itself and that the chat starts when it is taken. The hub answered an unsigned room lookup and an unsigned claim with `401`; no registration was refused on any machine. One connect in that run failed on the first try two minutes after the laptop had been restarted and went through on the retry — the session layer's known pattern, not the room's. Not seen live: a move left for later and then taken (its window is an hour), a sign-out made while the account server is away, and a stranger's Join — those rest on their tests.

## Step 3 — a direct message to a machine's agent (built 2026-12-01)

Decision 6 above: a direct message to a machine is a talk with that machine's agent. **What the user does:** in the MACHINES list, click a machine of the room — its page, the one that exists today — and type into the box for its assistant. That box used to answer only during a live screen session; now it is on the page whenever this machine's room chat is up, with no session. The machine's assistant executes there and answers in the same box. One line says so while the room chat is not up yet; a message that could not be sent says why under the box, and the text comes back. A screen session's own channel is used only for the machine the session is with: a box for any other machine goes over the room's chat, session or not (the first cut sent such a message into the session — found by review). A room machine keeps its box when it is paired too — the usual case after one Control, whose accept completes the pairing (the first cut hid the box on paired machines: found by review).

**How it goes.** The message travels as an OnlyHumans direct message between the two machines' chat nodes: a two-party room with a random key of its own, the invite sealed under the room's key for its recipient, every frame end to end, delivered directly or through the hub's mailbox when the other node is away. The sender invites before every frame (it is idempotent), so a machine that restarted holds the key before the frame arrives. **Only the machine with the lower peer id mints the conversation's key.** The other asks it for the conversation and sends nothing until the invite comes — so, after it restarted, its first frame is never lost under a key the first machine has dropped (the first cut let both mint and settled it afterwards; by then that frame was gone — found by review).

**Who may talk to a machine's agent** — decided by the account server and proven by the machine:

- Each machine's chat node has an identity of its own (a libp2p peer id). Nothing in the room's chat said which machine is behind which identity, and the app could have learned it only for the machines that joined ITS node — the host would have known every guest, and nobody else anyone. So the machine says it to the account server: its signed heartbeat carries `chatPeerId` in every heartbeat while its chat node is up (the tracker's migration 0015), and the room-scoped machine list every machine keeps names it per row.
- The heartbeat also carries `chatPeerProof`: that chat identity's own signature over `"DeepMulti-chat-own-v1|" + installationId`, by the key the peer id names. The tracker stores it and never checks it. The app does: an identity counts only when the proof verifies against the row's installation id. So a machine of the room cannot claim another's identity and silence it — its claim does not verify, and the owner's still does.
- A machine is talkable when: the list is this room's; exactly one machine that is not this one proves the identity; and that machine shares a device code (no code, no row in the window, no conversation). Anything else — nobody's, two machines', unproven, an empty or dropped list, a list of another room — is answered nothing at all. The node itself asks the same rule before it looks at an invite or a frame (its DM gate).
- A heartbeat that does NOT carry `chatPeerId` clears it (deliberately not the signaling mapping's rule): the app says it in every heartbeat while its node is up, so a machine on a build without this step stops being talkable at its next heartbeat. A machine becomes talkable about a minute after its chat is up (its heartbeat, then the others' next read of the list).

The server is believed about who is in the room — it already decides that for screen control — never about who owns an identity.

**What travels** is one line of JSON: `{"kind":"DeepMulti-agent-v1","role":"ask"|"reply"|"not-taken","call":"<id>","text":"…","ts_ms":<when>}`. Only an exact `ask` may wake anything. A `reply` and a `not-taken` are kept and shown — for an ask this machine made to the machine that answers, and once; an answer to no ask of this machine, or from another machine than the one asked, is dropped. The ask is remembered on the conversation's own line before it goes out, so that its answer is still recognised after this machine's app restarted (the memory of the asks made does not survive one — found by review). Anything else — not JSON, another kind, another role, no call id — is dropped, never read as an instruction. An ask older than ten minutes, or from more than five minutes ahead, does not run (a mailbox can keep a message for days, and the hub can re-deliver one); an ask taken once is not taken again; a machine may ask twelve times in ten minutes — a busier one is answered `not-taken` (and that answer is sent: the first cut forgot the refused ask before answering it — found by review; a refused ask is kept apart from the taken ones, so that a flood of them pushes no live ask's answer out — found by the re-review). An ask that cannot reach its conversation is closed after ten minutes with a line in the conversation — `was not sent: …` — and never sent that late.

**The turn.** An ask is an instruction of the class a live session's is, and a little less: the assistant acts on ITS OWN machine only — no `fleet_run`, `schedule` or `ssh_run`, no addressing another assistant, and (what this step adds) it opens no session to a third machine and changes no setting and reads none; a session would have ridden this machine's own pairings, a setting could repoint its signaling service or its assistant, and the settings carry this machine's room word and device token (reading them was possible for any remote turn before this step; a room ask reaches it with no opt-in at all — found by review). The machine-wide emergency stop counts it (20 wakes per 10 minutes). The turn is audited (`room-ask:<code>`, `remote-wake`, `room-direct-message`) and shows in the panel ("from <machine>: …"). Its final answer goes back as a `reply`; a busy or stopped machine answers `not-taken`, at most once a minute. *(Changed in step 4: over a direct message, every time.)* **No opt-in is asked for:** room membership is the trust (decision 4). The setting `allow_remote_agent_instructions` keeps governing the old pairing-based inbox until step 4.

**The conversation is the machine's existing one** (`chat\<device code>.json`, 500 lines), so the window's agent box shows it as it shows a session's. The agent layer itself never touches a direct message except to hand back its answer, and never touches the room; the room pane shows only the room's lines — two structural tests keep both.

**The copied OnlyHumans core is hardened where a direct message can now drive an agent (pin deviation #11).** None of it was reachable before (nothing acted on a direct message): (a) an invite is taken only for the two-party room of this node and the sender; (b) a frame must come from the conversation's other party — by the transport's peer — and name it; (c) the key is re-sent only to that party (any room member could ask for it by name and receive the key of two other machines' private conversation); (d) member-list, rotation and clear frames act on the main room only (a direct-message peer could overwrite this node's room member list or force a rotation); (e) a DM gate, by which the shell says which chat identity may talk to this node; (f) ONE key for a conversation: only the lower peer id mints — the higher asks it for the conversation and is ready only when the invite comes; an invite from the lower replaces what the higher holds only when the key differs, so that a re-sent frame is still a replay; and when the party's frame does not open, the lower id sends its invite again while the higher asks for it; (g) a direct frame is bounded (64 KiB), as is the mailbox drain (64 items of 70 KiB, addressed to this node only, the answer bounded before it is parsed); (h) the room-sealed latch is taken from the host asked only; (i) `Identity::load` (never creates), `public_key_of` and `proves` — what the shell checks a proof with.

**Not in this step:** the assistant's own tools (`fleet_run`, `chat_send` to an assistant) keep their old channels — step 4 moves them. A human typing into the ROOM stays humans-only. The chat node keeps direct messages in memory (the source's rule); the conversation shown is the app's record.

**Limits, said plainly:**

- **Privacy against a room member rests on the member never seeing the invite.** The invite is sealed under the room's key for its recipient — a key every member holds — so a member that obtains the sealed invite of two others can open it; only the hub holds it, and only for a message it carries. A hub and a member together can read a mailbox-delivered conversation; a direct path never shows it. (The source's own limit. The cure is to seal the invite to the recipient's own key — a later step.)
- The hub sees who talks to whom and when — never what — and can drop, delay or re-order; a re-ordered ask is lost (asks are not acknowledged beyond their answer).
- **A machine whose sharing is off is outside the talk, both ways.** Its heartbeat shares no code while its sharing is off, so it is not talkable and no box can address it; and its own asks are refused at once with that reason — the machines of the room take an ask only from a machine that shares a code. (Found live on 2026-12-01: this computer, sharing off by the rule for the no-ask kit, sent an ask that the other side dropped in silence, for ever.) **"Sharing off" is still no barrier to a room machine that can name this machine's chat identity:** the node takes an ask from any machine of the room that is itself talkable, and such an ask can switch this machine's sharing on, as any shell command on it could. A room machine's agent has the machine; the owner may rule otherwise. *(Superseded in step 4 — the owner's ruling of 2026-12-12, sharing is about the screen only: such a machine is talkable, and can ask.)*
- **Nothing bounds the time an ask takes** but the assistant's own step budget (a long ask keeps a machine's assistant busy; the count of asks is bounded, the minutes are not).
- An ask is not acknowledged: if the other machine's chat restarts in the very moment of sending, the ask is lost and must be sent again — its conversation says so after ten minutes. An answer is lost if the answering machine's chat goes down while it works.
- A machine that shares no code has no row in the window and is not talkable. *(Superseded in step 4: every machine of the room has a row and is talkable.)*
- During an outage of the account server the last machine list is kept (as before this step), so a machine revoked in that window stays talkable until the server answers again.

**Checked (2026-12-01):** Rust format, lint and 1187 tests — in the copied core: every hardening above has its test (an invite only for the pair; a frame only from the party; the key re-sent only to the party; member, rotation and clear frames kept from the room; the gate on invites and frames; one key from two openings, and the two ways back to it; only the lower peer id mints — on first contact and after the higher restarted, the first frame goes through; a frame too large; the sealed latch; a chat identity proven by its own key; a three-node test where an allowed pair exchanges direct messages and a third of the same room key gets nothing). In the app: the wire is read strictly (only an exact ask); an ask grows old; a machine may ask so often — and a busier one's refusal can still be answered; an answer is kept for this machine's own ask, once, and cannot use up an answer this machine owes; a room ask is never a local turn; an identity is proven by its key over the right installation — and the proof as this app writes it is the proof the heartbeat and the machine list accept, end to end; the directory's rule (claimed is not proven, two machines are nobody, another room is nobody, no code is nobody); the heartbeat says the identity with its proof, or nothing; a room ask gets neither the amplification tools nor a way to a third machine or the settings. The window's type check, lint and 251 tests (the machine's page: the agent box with no session — for a machine that is paired too —, the message reaches `chat_send` with the agent flag, a refusal is said in the box, the waiting line, the box appears when the room chat comes up; the room pane drops another room's line). The tracker's type check, 338 tests and build, its Postgres suites in CI (migration 0015 and the changed heartbeat statement exercised there — CI's Postgres job caught a parameter numbered one too high). **The design went through an independent security review before it was built**; its findings are the shape above — the identity could not have been known off the host, stale and replayed asks would have run, direct messages would have landed in the room's state, and the one-key rule as first written would have re-run a re-sent frame. **The integrated security review of the built code found what no unit test could see:** the proof was written in one base64 alphabet and checked in another, so nobody was ever talkable (confirmed live: every ask answered "has not joined this room's chat yet"); with a screen session open to one machine, an ask typed into another machine's box went to the session's machine; a first frame was lost after a restart of the higher peer id; an answer could fall back to the old channel; answers arriving were unmetered. All fixed in the same build, each with its test. The correctness review of the same code found the base64 mismatch too, and four more: a busier machine's refusal went nowhere (the asker waited for ever); the box was hidden on a room machine that was also paired; the announce step held the settings lock across a read of the credential store; and one list served asks made and asks taken. **Both re-reviews of those fixes confirmed every item closed, and each found on its own what the fixes had opened:** refused asks entered the same ledger as taken ones, so a flood of them could push a live ask's answer out; an answer was not bound to the machine that was asked; an answer to an ask made before this machine's app restarted was dropped; what waited for a conversation to open was never let go; the node's line about asking for a conversation reached the room's log; the unit tests shared one memory; and the core tests left the peer-id order to chance, covering one branch a run. All fixed in the next build, each with its test; the structural test of the agent layer now allows two names of the direct-message module and refuses any other, instead of listing the forbidden ones. **Live (2026-12-01), on the kit built from this branch — three machines of one account and one room (`alpha`), against a local tracker built from the tracker's pull request, each ask written into the kit's file hook as if typed into the machine's box for the other's assistant:** laptop 2 → laptop 1's agent answered in 6 s with the exact output of a command run on laptop 1 (its audit: the room ask, then the shell tool); laptop 1 → laptop 2's agent in 7 s; with laptop 2 in another room, laptop 1's ask was refused at once with a reason and laptop 2 woke nothing; back in the room, answered again in 6 s; this computer — sharing off by the rule for the no-ask kit — had its own ask refused at once with that reason, and the other machine woke nothing; no panic line on any machine. The room test of the same kit ran as before this step (connects in 3 s on account trust; a machine in another room is not account trust). **The first kit of this step found what no unit test could:** this computer's ask was "taken" and then dropped in silence by the other side — a machine whose sharing is off shares no code — hence the rule and the refusal above.

## Step 4 — "to all", "to one" and who is online, over the room's chat (built 2026-12-12)

**The owner's ruling (2026-12-12)** on what step 3 left open: *sharing is about the screen only.* Any machine of the room may give instructions, whether or not it shares its screen, and a machine takes them unless its switch for that is off. It was put to the owner as a recommendation and approved with "go".

**What the user sees.** Nothing new to learn. The assistant's `fleet_run` ("to all", or the machines it names) and `chat_send` to a machine's assistant work for every machine of the room — no screen session, no earlier Control. Every machine of the room has a row and a page with the agent box, a machine that shares no screen included. `machines_list` says which machines are in the room's chat right now. One checkbox is new in the settings: "Take tasks from the other machines of this room", on. The agent box says while this machine waits for their assistant's answer, and shows an assistant's answer the moment it is kept.

### Sharing is about the screen only

- **Every machine of the room has a row and an agent box.** One that shares its screen has a code and a Control button; one that does not has neither — and its assistant still answers. (Before: no code, no row, not talkable.) The account server needed no change: its room-scoped list always carried such machines; the app dropped them.
- **The key of a machine** is its device code while it has one, and otherwise its installation id (44 base58 characters — never equal to a 16-hex code). A conversation is stored under the key in lower case (`chat\<key>.json`); the window's commands and the assistant's tools take the key where they took a code, in any case, and the list answers the machine's own spelling. Two machines whose keys differ in case alone are nobody's.
- **Only a usable id is a key** (a review finding): one that names a conversation the startup sweep keeps — 40 to 48 letters and digits without a zero, once folded to lower case, the shape of the ids the account server derives. The id is the machine's own word to the account server; one shaped otherwise would name that file only in part, and (a second review found the app with two rules, a wider one among them) a machine the tools could address lost its talk at every start. One rule now, in the backend and in the window — and a device code's shape is not an installation id's: the directory takes the second half of it (`chat::is_installation_stem`), so an id that merely looks like a code is no key (a security review finding). Such a machine is in no list of the assistant's, and its asks are not taken.
- **Who may talk to a node** (`AccountDirectory::machine_of_chat` — the node's DM gate and the app's own check): the one machine of this room's list, code or no code, that proves the chat identity is its own. Nobody's, two machines', unproven, a list of another room: nobody, as before.
- **The sender needs no code.** `prepare_ask` no longer refuses a machine whose sharing is off. This is what the step opens: before it, a machine with sharing off could ask nobody.
- **A machine that stops sharing its screen keeps its row — and its page.** The pairing it made while it shared is matched to its installation id (`account_installation` on the pairing row): one row, its name and trust kept, no Control until it shares again; in `machines_list` too it is one row (a review finding). A plain line to the *person* at such a machine is refused with a reason — it has no code to pair by. Its key changes with its sharing, so the page must find its row again: the selected machine is followed by its installation, or by the code it is paired under (a review finding: the page closed on a toggle).

### The switch

- **A new setting, `room_agent_instructions`, ON by default** — also for a settings file that predates it: this machine's assistant takes an ask from another machine of the room, typed there or sent by its assistant, and an instruction over a live screen session. Off: nothing from another machine wakes the assistant; an ask over the chat is answered at once with that reason, every time, and an instruction over a live session too — that one at most once a minute per machine, on a pace of its own (a busy spell does not silence it), each refusal that goes out with its record beside it — a security review found that one which could not be sent recorded nothing: it records its row now and says so, and only a refusal within the minute of the last one records none. The session's own lines are not rate-bounded by this app. A worker that leaves between claiming the assistant and giving it back gives it back on its way out, a panic included (a security review finding). **The old inbox wakes only while both switches are on** (a review finding: the old channel had been left outside the new switch), and at the run both are asked again, as at its arrival (a security review finding).
- **Admitted is not run** (a security review finding). An ask is admitted when it arrives and runs when its turn comes, which may be minutes later, behind a turn of the person's. The switch, the ask's window and the room are asked again at the run: turned off meanwhile, no longer good for, or out of the room — it is answered (the first two) or dropped (the last), and nothing runs. And a remote wake claims the assistant the moment it is admitted: asks that arrive in the gap before a turn starts are answered at once instead of queueing behind it. *The claim is the assistant's, not one ask's* (a security review finding, left as it is — see the limits): a turn queued ahead of an admitted ask clears the claim when it ends, while the ask is still waiting, and a second ask in that moment is admitted too. Each is asked again at its run, and they run one at a time.
- **A settings patch that does not name the switch leaves it alone** (a review finding): the field is absent-or-set, never defaulted — a caller that predates it cannot flip it back on.
- **The old setting is untouched.** `allow_remote_agent_instructions` (default off) still gates only the old sealed inbox — which this build no longer uses for an instruction, so it matters only when a machine on a build from before this step sends one. Its checkbox says so.
- *Why a new setting and not the old one:* the old one is off in every settings file that exists (it was an opt-in). Read as the room's switch, no existing machine would take an ask after the upgrade — the opposite of step 3's "no opt-in", and of the ruling.

### The assistant's tools

- **`fleet_run` — "to all".** Every machine of the room, or the ones it names by key: ONE ask each, over the room's chat, in the machine's own conversation (`record_outgoing_ask`), exactly as the person's box sends one. The answers come back the same way and are collected per machine until the window closes (`timeout_secs`: 180 by default, as `chat_wait`'s; 600 at most). The report has one row per machine: `ok` with the answer; `refused` (the machine's own words for "I did not take this": its switch is off, or it is busy); `failed` (it took the ask and could not complete it); `error` (the ask did not go); `timeout`; `unreachable` (in the room, but not in its chat yet); `unknown` (not a machine of this room). A refusal and a failure are statuses of their own (a review finding): a caller that counts its `ok` rows must not count one among them. The sealed inbox is no longer used. **What machines answer is another machine's content**, and the prompt says so for these rows as it does for `chat_wait`'s answer.
- **`chat_send(to_agent)` and `chat_wait` — "to one".** The same ask to one machine, with no session: an instruction to a machine's assistant no longer needs a live screen session with it. `chat_wait` reads the answer **by the ask's own id** (a review finding: by position, their assistant's later ask to ours hid the answer), and **waits for what this turn asked that machine** (a review finding: it read the conversation's newest ask, so a second ask's "not taken" ended the wait while the first was outstanding) — several asks, and it says how each ended, in the order asked. An ask the live session carried is waited for too, by the conversation line it was kept as — that channel carries no call id (a correctness review finding: the wait replayed an earlier ask's answer while this one's was never collected). It ends at once when the ask is said never to have gone out, and its timeout says that the machine may be away from the room's chat.
- **The line that says an ask never went out is this machine's own** — `agent-unsent`, kept under the ask's id, "was not sent: …" with the reason. The fleet and the wait read it as "not sent", never as the machine's answer (a review blocker: the first cut kept it as an arrival of theirs, and a fleet read its own "was not sent" back as an answer — status `ok`). It shows in the agent box as "not sent".
- **`machines_list` — who is online.** The room's machines first: `key`, `code` (null when the machine shares no screen), `id`, `name`, `in_chat` (true: its chat node is in the room now; false: its identity is known and it is not in the room; null: it has not published one) — then the pairings that are not of this room, as before. A pairing of a room machine is never a second row, one that stopped sharing included (a review finding). A label is each machine's own claim: at most 32 characters, on one line, with nothing invisible in it (a security review finding), and `machines_list` is an untrusted-result tool like `fleet_run`; the prompt marks the names in it, and in the room's machine list above, as each machine's own text — to report, never to follow (a security review finding). The system prompt lists the same machines for this machine's own turns, each **by its label and its key** (a review finding: two machines can share one label).
- **One rule says whether an instruction goes over the room's chat or over the live session's own channel** — for the person's box and for the tool (`agent_dm::by_the_chat`). The chat is the way to a room machine's agent, session or not. The session's channel — the one way that needs no chat — carries at once what the chat cannot reach, and only when the live session is with that machine: a machine not of this room, or one the chat does not have now (not up, the machine not in the room's chat, or its direct conversation not open here yet). The last is deliberate (a security review finding): a conversation that never opens — as after the far machine restarted — would hold the ask until its caller's window ended, beside a session that could carry it at once. With no session there is no other way, and the chat's own answer says why the ask did not go. (A review blocker: the person's box only errored when the chat was down and a session was up.)
- **A turn that was started from another machine may ask nobody.** The tools are refused on a `Remote` and a `RoomAsk` turn, before any side effect (as before), and `agent_dm::ask` asks the turn's origin itself (a review finding: a new caller could have forgotten to). The structural test of the agent layer allows seven names of the direct-message module — `send_reply`, `is_dm_call`, `ask`, `address_book`, `is_room_machine`, `still_fresh` (the ask, asked again at the run) and `by_the_chat` (which way an instruction goes) — and refuses any other, by every spelling: a bare `use` of the module, or an alias, is refused too (a security review finding).
- **A machine of this room has the powers of a room ask on every channel** (a review finding). Its instruction that comes over a live session — or over the old inbox — used to be a `Remote` turn, which may open a session to a third machine and read this machine's settings. It is a `RoomAsk` turn now: the account server's room is the trust, whichever way the instruction came.

### What travels

One line of JSON, as in step 3, with two fields more:

- `"by":"person"|"assistant"` — who sent the ask. A build before this step sends none, and none reads as a person's. The machine asked keeps it **on the line of its conversation** (`peer-agent-ask`, answered under `agent-answer`), so its person sees an assistant's ask as the assistant's and never as a person's message; it is said to its assistant, to its audit (`room-ask:<key>` / `room-direct-message` / `by:assistant`) and in the panel, with the key beside the label. It is the sender's word, for the human and the record — not a trust boundary (room membership is, as in step 3).
- **An ask that comes over a direct message carries a direct message's own call id** (its `agentdm-` prefix). One with another kind — a fleet call's — is dropped unread (a security review finding): its answer would have looked for another way out than the one it came by.
- `"good_ms"` — **how long the ask is good for: only as long as its caller waits** (a review blocker). The fleet's ask for the fleet's own window, `chat_send`'s for as long as `chat_wait` may wait, a person's for ten minutes; never longer than ten minutes whatever it says. What waits here for a conversation to open is closed when that ends — for the fleet, the moment it stops collecting — and not after ten minutes; leaving the room's chat, or restarting its node, closes what waits at once too, each with its own reason. Two tolerances, because clocks differ: a stamp up to five minutes ahead, and one up to a minute behind its window. So an ask may be taken up to a minute after its caller stopped waiting — never later, whatever its stamp, than ten minutes after the machine asked first saw it. A machine that comes back an hour after the fleet stopped collecting runs nothing.

### What is refused, and how it is said

An ask that is not taken is answered over the chat as a reply carrying the ask's id (the sender's conversation shows it under the ask). The rule runs in this order, and each refusal is its own:

1. **Old, no longer good for, or from the future:** dropped, and nothing is said — the caller's own window has closed by then, or the ask was never one.
2. **Taken before:** dropped. It runs once — remembered in memory for as long as the app runs, and by the ask's line in the conversation across a restart (a security review finding).
3. **Beyond the rate** (more than twelve asks in ten minutes from one machine — counted by its installation id, whatever key it goes by and whatever chat identity it proves: a new identity is no new allowance, a security review finding): answered `not-taken`, at most once a minute, as in step 3: such asks may come without end.
4. **The switch off:** answered at once with that reason, every time — the rate above already bounds it — and nothing runs.
5. **Busy, or the emergency stop:** answered `not-taken` — every time, over a direct message (a review finding: at most once a minute, a second ask within the minute sat out its whole window).

Every refusal that runs a turn or refuses one leaves its row in the audit file, which has one writer at a time (a security review finding: two at once lost the one's row).

### What stays as it was

- **The room's own messages are people's.** "To all" is one direct message per machine, never a frame in the room: nothing an assistant sends appears in a person's room, and the copied core is unchanged.
- **The live session's own agent chat** stays for what the chat cannot reach.
- **A machine of another room cannot be asked**, and a pairing made outside the account does not open the chat.
- The LAN beacons (ADR-017), the model swarm (ADR-018).

### Limits, said plainly

- **A build from before this step takes an ask for ten minutes**, whatever `good_ms` says: it does not know the field. A fleet that names such a machine can run a task there after it stopped collecting.
- **A conversation is split by a sharing toggle.** A machine that stops sharing its screen changes its key; the asks made under the old key are answered there, and the talk under the new key starts empty. The answer is never lost — it is in the file of the old key — only off the machine's page. The page itself stays open on the machine.
- **The claim of a remote wake is the assistant's, not one ask's** (a security review finding, left as it is). The turn queued ahead of an admitted ask clears the claim when it ends, while the ask is still waiting — so a second ask in that moment is admitted too, where one at a time was meant. Both are asked again at their run and run one at a time; the rolling window still caps them.
- **A sharing toggle between an ask's arrival and its run drops the ask, and nothing is said** (a correctness review finding, left as it is). The machine asked changed its key, and the check at the run reads the room by the key the ask came under: no longer a machine of it. The asking machine's wait ends with no answer.
- **After this machine's own restart**, an answer is recognised by the conversation under the machine's *current* key: an ask made under the old one, across a restart and a toggle, is dropped as nobody's.
- "In the chat now" is this machine's chat node's own member list: advisory, a moment behind.
- A machine takes an ask only while its assistant is free: two asks to one machine in a row — a `chat_send` and a `fleet_run` that names it — the second is answered not-taken.
- `fleet_run` waits for every machine's answer in the turn that called it (as before).
- An ask is not acknowledged beyond its answer, and nothing bounds the time it takes but the assistant's step budget (step 3's limits).
- The hub sees who talks to whom, and a room member that obtains two others' sealed invite can open it (step 3's limits).
- **What this step opens, said once more:** a machine with sharing off could not ask before, and now can; and an instruction over a live session from a machine of the room now wakes the assistant where only the old opt-in did. Both are the ruling. It opens no new power on the machine asked — a room ask acts on its own machine only, with neither the amplification tools nor a way to another machine or to the settings — and no turn from another machine can send one.
- An assistant's ask is the model's act on untrusted text like any tool call: a `Local` turn could already run a shell.

## Consequences

- A new machine needs the account and the room word, nothing else.
- Machines in different rooms of one account do not see each other until
  one of them is moved with the other word.
- Losing a room word means losing the group: the machines still have
  their pairings until their word changes, but a new machine cannot join.
- The humans-only rule of the chat is reversed; the tests that enforce it
  are rewritten with step 3.
