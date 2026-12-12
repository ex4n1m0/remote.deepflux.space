# ADR-018: The swarm is automatic — always on, transparent, fail-safe first

- Status: Direction accepted (the owner, 2026-11-29). Step 1 is in this
  change; steps 2–5 are planned and not built.
- Deciders: the user (owner) — "i want the modelswarm to be automatic and
  transparent, the user doesnt do anything besides adding an API or
  selecting a local model, the swarm should be always on, and the main goal
  is to fail safe if the API that was added is not working well or the local
  model is not working well, the swarm will do his main job of improving
  responses quality by the protocol, that should automaticaly select the
  type of swarm as well, meaning the GUI related should be cleaned".
- Relates to: ADR-013 (the ModelSwarm merge: identity, account directory,
  the planned swarm inference), ADR-005 (the assistant and its one
  provider), ADR-017 (presence), ADR-006 (pairings — who may borrow).

## Decision

1. **Always on.** There is nothing to join and nothing to switch on. The
   window shows no swarm controls.
2. **Transparent.** The user's whole part is adding an API key and/or
   selecting a local model. Which machine or model answers a prompt is
   decided for them.
3. **Fail-safe first.** A model that is not working well — errors, time-
   outs, a refused or exhausted key, a local model that will not load —
   must not leave a machine without a working model. The machine's other
   model steps in, then a paired machine's.
4. **Quality by the protocol, on top.** With a working model guaranteed,
   the swarm does what the ModelSwarm protocol exists for: better answers
   from several models.
5. **The type of swarm is chosen automatically** from what is available
   and what the task needs — one model, a stand-by order, several models
   answering at once, a cheap model first with a stronger one on request.

## What existed

- The assistant has exactly one provider per machine (`agent_base_url`,
  `agent_model`, one key). There is no local-model option in the product
  yet, and no routing between models.
- "Join a swarm" was the account enrolment of ADR-013 P2: a code approved
  on the website binds the machine to an account. That is an account
  action, not a model action, and accounts come later.

## Step 1 — no swarm controls (this change)

- The machines list lost its "Join a swarm" button and its swarm chip.
- The Config section and the menu entry called "Swarm" are "Advanced";
  what they do is link this machine to an account (join, unlink, the
  dashboard, the identity reset), and they say so.

The account link is kept under "Advanced" because it is the only path to
the account directory until accounts are signed in automatically.

## Steps 2–5 — planned, in this order

Each step is usable on its own; each is a separate change with its own
review and live run on the three test machines.

2. **Several models on one machine, with fail-over.** Settings take an API
   key and a local model (the `llama-server` sidecar and weights of the
   P4 notes). The assistant asks its models in a standing order and steps
   around one that is failing, for a cooldown; a failure is a transport
   error, a timeout, a 5xx, a refused key or an empty reply.
3. **Failing over to a paired machine.** When a machine's own models all
   fail, its assistant borrows: a paired machine that has a working model
   answers the completions for it, over the two machines' own paired
   session, so the borrowing assistant keeps its own tools. Paired
   machines only; a machine may decline to lend; requests are bounded in
   size, rate and time. With this, one key or one local model anywhere in
   the fleet is enough for every machine in it.
4. **The protocol's quality work.** The swarm inference of ADR-013 P4:
   several models answer, the protocol selects and reconciles, and the
   swarm type follows from what is available. The borrowing channel of
   step 3 is its first transport.
5. **Across networks, under one account.** The account directory finds the
   machines; the same automatic trust and fail-over apply; the public
   swarm is an option, not a requirement.

## What is not decided here

- Whether a paired machine lends by default. The owner's direction says
  always on; lending spends the lender's key, so step 3 starts with a
  setting that is on for paired machines and says so once.
- Budgets per lender (requests per minute, tokens per day).
- How "not working well" is recognised beyond hard failures — slow
  answers, empty or refusals-only replies, quality signals.

## Consequences

- The window says nothing about the swarm; a user who never opens
  "Advanced" never sees the word.
- Tests that drove "Join a swarm" from the machines list now assert that
  it is not there.
