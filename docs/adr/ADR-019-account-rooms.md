# ADR-019: One account, rooms as machine groups — login, the room word, and OnlyHumans chat as the main window

- Status: Accepted (the owner, 2026-11-29 — approved the summary, then added the
  clarification below). Not built. It is the next piece of work.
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

- **Server:** the existing signaling service for the account — it already
  has sign-up, login, a machine list and presence, and never sees the
  password — and the OnlyHumans hub for chat. No new server.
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
- **A machine leaves a room only by the word changing** — a lost machine
  means a new word for that room.
- The account dashboard on the website loses its machine-enrolment role
  (the pairing-code approval retires with step 1).

## What exists today, for whoever builds it

- **Signaling service, account API** (`services/signaling/lib/account-schema.ts`):
  `register`, `login_pre`/`login`, `logout`, `roster_get`/`roster_put`,
  `presence`. The service stores scrypt verifiers, never passwords.
- **Tracker-side account enrolment** (`swarm_join`: a pairing code approved
  on the website dashboard; `Config → Advanced` in the window). This is
  what step 1 retires.
- **Account-scoped sessions:** an Ed25519 account proof on the connect
  request (`account_proof`, checked against the account directory), and
  "consent once" for a remembered account machine. Step 1 makes both
  automatic inside a room.
- **The account directory** (`account_directory.rs`): the account's
  machines, fed by the swarm heartbeat thread. Step 1 feeds it from the
  login and scopes it by room.
- **OnlyHumans chat in the app** (`human_chat.rs`): one word room at a
  time; humans only; agents are kept out of rooms by a test
  (`tests/agent_room_isolation.rs`). This ADR lifts that on purpose, for
  direct messages to agents and for machine talk.
- **Machine channels today:** the sealed signaling inbox (`fleet_run`,
  out of session), the chat of a live screen session, and the LAN
  presence beacons (ADR-017). Step 4 moves the first two onto OnlyHumans
  chat; the beacons stay for machines on one network without internet.

## Consequences

- A new machine needs the account and the room word, nothing else.
- Machines in different rooms of one account do not see each other until
  one of them is moved with the other word.
- Losing a room word means losing the group: the machines still have
  their pairings until their word changes, but a new machine cannot join.
- The humans-only rule of the chat is reversed; the tests that enforce it
  are rewritten with step 3.
