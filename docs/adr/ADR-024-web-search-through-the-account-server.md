# ADR-024 — The agent's web search goes through the account server, on the owner's Z.ai key (owner's choice, 2026-12-21)

Status: **released as 0.16.6** (2026-12-21). The server side: tracker
`bd7c16e`, production `tracker-36kyrjyau`. The app: `445c4f6` + `37ce82d`,
tag `v0.16.6`, on `feat/deepclaw`; manifest `f53e212`, production
`tracker-9uc1rhkg9`. Extends ADR-020 (the account server holds the owner's
key) and ADR-021 (the web tools); it supersedes the `web_search` part of
ADR-021, and changes one rule of the model-call route: who keeps the unit of
an abandoned call (live since the first deployment).

## The owner's words (2026-12-21)

> "the agent don't have web access ?"

> "what does a proper search API key cost"

> "can we use the Z.ai with my account ? i don't like to have many accounts"

## What was wrong

ADR-021 left it as the owner's decision: `web_search` read DuckDuckGo's
HTML page — no account, no key — and DuckDuckGo answers a long run of
searches from one address with a picture puzzle. After a burst of test
searches this machine's address was held back for at least 72 minutes
(ADR-021, measured 2026-12-20). The agent was told to say so and stop, and
there was no second source.

Z.ai — the provider of the model the app already uses — has a search API
of its own (docs.z.ai/api-reference/tools/web-search): `POST
https://api.z.ai/api/paas/v4/web_search`, the same key as the model, a
plain JSON reply of results (title, address, summary, site name, date), one
cent a search on the account's balance and no free allowance. So the owner's
one account covers both, and no second account is needed. The other
providers' prices, read the same day: Tavily 1 000 a month free, then $8 per
1 000; Brave Search $5 per 1 000 prepaid; Serper $1 per 1 000 in packs.
Google's own search API is closed to new customers.

## How it works now

**The key is on the server, as the model's is.** The app asks the account
server; the server calls Z.ai with the owner's key.

On the server (tracker): `POST /api/v1/account/agent/search`, behind the
same gates as the model proxy — a JSON body under the default 64 KiB cap,
the signed envelope and the machine's session, a strict body of `query`
(trimmed, at most 500 UTF-16 code units) and an optional `max_results`
(1–20, 8 by default), and a machine that is bound to an account (else the
same 404 `unknown_machine`).

- *Offered only while the model is on Z.ai.* The key sent to the search
  address is the model key (`MODEL_API_KEY`). It is a Z.ai key only while
  the model upstream's origin is exactly `https://api.z.ai` — production's
  is `https://api.z.ai/api/paas/v4/chat/completions`. On the code's default
  upstream (another provider) or any other origin the route answers 503
  `search_not_configured` before any allowance is taken, and `fetch` is
  never called: another provider's key must never travel to Z.ai. No new
  environment variable; nothing to misconfigure. The paid call follows no
  redirect (`redirect: "error"`), so a redirect can never carry the key on.
- *One allowance for both.* A search takes one unit of the account's
  per-day allowance — the same durable counter the model calls draw on
  (`agent_allowance`, 300 a day by default). A search bills one cent, a
  model call about as much, so the cap on the owner's cost per account and
  day stays what it was. Exhausted is the same 429 with `retry-after`.
- *Who ended a failed call decides the unit.* The unit goes back when the
  call failed on its own: a fetch error, a non-OK status, a body that is
  not JSON or has no `search_result`, or the server's own 25 s deadline. A
  call the CALLER abandoned — it hung up while the server was still
  waiting — keeps it: the upstream may already have billed the owner for a
  search nobody waited for, and a refund would let a client search for
  free, outside the day's cap (sign, let the server call, hang up, repeat —
  found by this change's security review). The server's deadline is kept
  apart from the caller's signal on purpose: the app's own timeout starts
  a little before the server's, so on a slow upstream the caller is always
  the one who closes first, and without that distinction an upstream outage
  would drain the day's allowance call by call — the very thing the refund
  exists to prevent. **The model-call route, live since 2026-12-19, had the
  same hole and now follows the same rule.** That is the one change this
  record makes to shipped behaviour: an abandoned model call costs its unit
  (one of 300); a failed one still gives it back.
- *Only the validated query and the count go upstream* (`search_engine:
  "search-prime"`, `search_query`, `count`), inside 25 s.
- *The reply is reduced before it leaves.* `{results: [...], dropped:
  n}`. Each result is `title`, `url`, `snippet`, `site`, `published` — the
  four text fields bounded (300 / 1 500 / 120 / 40 characters, cut on a
  character edge, control characters as spaces) — and icons, `refer` and
  every other upstream field are not forwarded. `dropped` says how many of
  the results the server considered it could not forward: a count, no
  content, so that the app can tell "nothing found" from "found, and
  nothing readable". A result is dropped — never passed on, and never cut —
  unless its link is a plain http(s) address: it must parse, carry no user
  name or password, no backslash, nothing invisible (no whitespace, control
  or format character: a tab inside the host, a zero-width mark, a bidi
  override), at most 2 000 characters, and be well-formed UTF-16. Text cut
  inside an emoji pair arrives as an unpaired surrogate; in a text field it
  is replaced with U+FFFD before it leaves — a strict client refuses a
  whole reply over one.
- *Nothing of the content is logged*: codes and statuses only — not the
  key, the query or either body.

In the app: `web_search` signs one request the way the model call is signed
(`swarm::agent_search`: the same stored session, system-validated TLS, no
redirect followed, 35 s at most — five past the server's ceiling, since the
app's clock starts first — and at most 1 MiB of the reply is read) and
reads the reply into the same three-line blocks as before — title (its site
and date after it when it has them), address, snippet — each text field
cleaned the way every outside text is (nothing invisible, no brackets) and
bounded (a snippet now 1 000 characters: the new source returns summaries,
not keyword snippets).

- *The address is shown as the server gave it, brackets included* — an IPv6
  host, a query like `?a[]=1`. The cleaning that keeps a page from forging
  the prompt's bracketed notices would turn them into spaces and make it
  another address; an address begins with its scheme, so it forges no
  notice. An address with anything invisible or any whitespace in it, or
  past 300 characters, skips its result whole — cleaned or cut, it would
  lead somewhere else.
- *A site's name found in the date field is the site.* Z.ai's documentation
  puts the site in one field and the date in another; live, the site came
  empty and the date held either a date ("Oct 5, 2026") or the site's name
  ("DeepFlux"). A value with a four-digit year in it is shown as the date,
  any other as the site, when the site is empty.
- *"No results" is said only when the server's list is empty and it dropped
  nothing.* Results found and not one of them readable is an error ("the
  search answer listed no readable address"), never an empty answer; so is
  a reply that is not the search's answer.
- *The query's length is counted as the server counts it* (UTF-16 code
  units), so a long query of emoji is refused here, before any request.
- *A 3xx answer is a refusal by its status*, for the search and for the
  model call alike — nothing is followed, and before it read as "unreadable
  reply".
- *What a failed search tells the model is cleaned like any outside text*:
  one line, no brackets, nothing invisible, at most 320 characters — the
  reason is the account server's words as often as the app's own. (What a
  failed model call tells the person does not change.)

DuckDuckGo and its page parser are gone — one source, no fallback: when Z.ai
is down the model is down with it, so a second search source would buy
nothing. What the model is told changed with it: each search is one call on
the account's day allowance, the one its own calls draw on; when the tool
answers that the allowance is reached, say so and go on without searching.

The two helpers the completions route kept for its env (`agentDailyLimit`,
`agentUpstreamUrl`) moved as they were into `lib/agent-upstream.ts`, read by
both agent routes.

## Decisions taken (the owner was told of each)

1. **Z.ai's search API, not its in-chat search tool.** The in-chat tool
   would need no app change, but the model would answer with `ref_n` marks
   the window cannot show, and neither the count nor the spend would be the
   app's to bound.
2. **No new environment variable** — search is tied to the model's provider
   by the upstream's origin, so the key cannot be sent to a provider it does
   not belong to.
3. **One allowance** — a search is one paid call, like a model call. No new
   table, no migration: the Postgres path of the allowance is the one
   completions already uses in production.
4. **One source.** DuckDuckGo is removed, not kept as a fallback.
5. **The abandon rule goes into the model-call route too.** It was found
   while reviewing the search route. What it costs a user whose connection
   drops mid-call is one unit of 300; what the loop cost was the owner's
   money and nobody's allowance.
6. **A result's address is shown whole**, brackets included; before, the
   cleaning made certain addresses into others.
7. **No cap per turn on searches.** The server's day allowance and the
   turn's step limit are the bounds (300 paid calls a day per account at
   the worst). A per-turn counter is a possible follow-up.
8. **A real search is made with the owner's key before the app that depends
   on it is released** — the server change goes out first, as with the name
   sync (ADR-023).

## Verification

All on the dev machine, 2026-12-21, on the trees this record was written
with — the tracker's is its commit `bd7c16e`, and the "Live" row ran
against that commit's deployment.

| Gate | Result |
| --- | --- |
| Tracker | `npm run typecheck` clean; `npx vitest run` — 35 files passed, 2 skipped (the Postgres suite, which runs in CI alone): **467 passed, 12 skipped**. New `tests/agent-search.test.ts`, 78 tests: every gate, a request with no session refused; the strict body; the default 64 KiB cap; fail closed with the key absent and with each of six upstreams that are not Z.ai — `fetch` never called, no allowance burned; the one pool, both ways; the call Z.ai receives (address, key header, the three fields, the count, no redirect); who ended the call — a hang-up mid-call and one during the body keep the unit, the server's deadline gives it back whether or not the caller waited, a non-OK status and a 200 without results refund whoever hung up, and each end is logged for what it was; the reduced reply (five fields only, unsafe and ill-formed links dropped, `dropped` counted among the results asked for, bounds on a character edge, text cut inside an emoji pair repaired, an empty list and an all-dropped list); each upstream failure refunds; the query, the key and both bodies in no console line. `tests/agent-completions.test.ts`, 27 tests (two new, for the same rule on the model route) |
| Tracker build | `npm run build` — exit 0; both agent routes compiled as dynamic |
| Mutation | Break one line, a test must fail, the file restored byte for byte (SHA-256 compared). Reported by the implementers: 28 breaks of the route and schema, 28 caught; 19 of the refund rule in both routes, 19 caught; 9 of the app's fix list, 9 caught. Run by the agent itself: the invisible-character link rule, and the refund rule removed in each route (the hang-up tests fail; 105 green again after the restore) |
| Rust | `cargo fmt --all --check`, `cargo clippy --release --workspace --all-targets -- -D warnings`, `cargo test --release --workspace` — clean, exit 0, **541 passed, 0 failed, 40 ignored** (app lib 428; before this record 534 / 0 / 41). New for the search: the reply as three-line blocks in order; the bound, and a result skipped while the one after it is taken; "no results" only for an empty list with nothing dropped, and "no readable address" when the server found results and dropped them all; a reply that is not the search's answer; an address shown as it was given, brackets and all, and one with anything invisible in it skipped whole; site and date on the title line, and `(no title)` alone; cleaning and bounds; the request body with the count clamped to what the server takes; nothing reaches the account server for an empty query or one too long as the server counts it; why a search failed, on one clean bounded line; the reply read whole or through its cap; a refusal's wording per status; the tag scanner's end-of-tag pins, kept now without the attribute reader; the prompt and the tool's description speak of the day allowance and of no hold-back; a site's name found in the date field is read as the site. One gate run on this tree failed a loopback test the change does not touch (`http.rs`: the first local connection came back a transport error); eight runs of it alone and the next full run passed — a timing flake, on record here, not fixed |
| Window | `npm run typecheck`, `eslint .`, `npx vitest run` — pass, pass, 16 files / 216 tests, unchanged (the tests that read the tool source as text are green with the new wording) |
| Live | through the deployed server, with this machine's stored session (the app's ignored live test, then a temporary probe that was removed after, the file compared byte for byte): **the first real searches on the owner's key**. "deeparzak remote.deepflux.space" — 3 results, none dropped, in 3 s (the site is not in Z.ai's index yet: what came was other pages). "windows 11 release date" — 5 results, Wikipedia and Microsoft's own support page among them, none dropped, in 2 s. A query that finds nothing — 3 entries, every link refused by the server's rule, which the app reports as "no readable address". The documented shape held; the site and date fields did not (above) |
| Independent review | four reviews of the whole diff, by reading (no shell, ran nothing): correctness and security, on the server and on the app — **no blocker**. Taken: the abandon rule above; text made well-formed before it leaves the server; the reply's `dropped` count; the session requirement pinned by a test; the link bound pinned from both sides; an address shown whole; the query counted as the server counts it; the search reply capped at 1 MiB (the old page search had a cap, the swap had lost it); 35 s for the search; a 3xx read as a refusal; a failed search's reason cleaned for the model; stale comments corrected (a count that is forwarded, a 503 that existed, "300 completions" that are calls). Left as they are, known — below |

Not verified by the agent: whether Vercel's runtime reports a hung-up
caller to the route promptly — the abandon rule is proven against a
simulated caller only (if it does not, the call runs to its end and the unit
stays spent just the same); the Postgres path of the allowance (unchanged
code, the two methods production already uses); and, on the app's network
path, a real 3xx and the 35 s timeout. Not visible: what the three entries
of a query that finds nothing carry as links — the server drops them
without logging them, as it should.

Known and left:

- the server does not refuse a result link that points at loopback or a
  private address, and page reading never has — the agent reads a LAN page
  if the model asks it to (the owner's direction: the agent has the power
  to do what the person asks);
- the upstream's reply is read whole on the server, as the model reply is,
  with no cap on its size (a fixed provider behind TLS, redirects refused);
- the model route follows a redirect where the search route refuses one —
  a working provider's path was not to be changed blind;
- a refusal's headline is keyed on the status alone, so a 503 from an edge
  in front of the server reads as "not configured" — as the model call's
  does;
- of the allowance counter: a take refused while another call is in flight
  is counted for good, so after that call's refund the day can end one or
  two units short (bounded by the calls in flight; the store's comments
  still say "exactly `limit` takes return ok");
- the stop key is polled between tool calls, so a stop waits out a search
  in flight — up to 35 s where the old page search gave 20; a search
  normally takes seconds;
- a page read's own first line still goes through the cleaning, so reading
  an IPv6 address shows it without its brackets (the request itself uses
  the right address);
- found by the app's security review outside this change: a model reply
  that is a 200 with an error message is shown to the person unbounded and
  uncleaned (`agent/mod.rs`) — the class of the 2026-12-20 server-text
  finding.

## The release (0.16.6)

Released 2026-12-21, on the owner's evident word: "you can commit and
deploy", then — told that the app release was a separate step — "when i
check for updates in the app, still didn't show 0.16.6".

The server went out first, as the order asks: tracker `bd7c16e`, production
`tracker-36kyrjyau` — the new route answers 401 to an unsigned request, the
model route answers as before, the manifest was byte-identical, the 0.16.5
installer still served at its own address — and the first real searches were
made through it the same hour (the "Live" row).

Then the app: `445c4f6` (the work) and `37ce82d` (the version) = tag
`v0.16.6`; installer `Deeparzak_0.16.6_x64-setup.exe`, 7 048 520 bytes,
SHA-256 `ddec84aeaff1ff3468b1c15bf5f66200946856250ab306329ce258446f20b280`;
on the release tree, one real agent turn with the 69 tools and one real
search. Tracker manifest `f53e212`; production `tracker-9uc1rhkg9`. Checked
from the site: the manifest says 0.16.6 and its url is the counted route; a
whole download at that address has the manifest's size and hash; the 0.16.5
installer is a 404 on both its paths; the landing names 0.16.6
(`livecheck.sh` 29 of 29). Within a minute of the deploy the site had
counted two more downloads of the 0.16.6 installer besides my own — who made
them is not recorded (most likely the owner's machines), and the count had
not moved by 13:00. What the live checks cost the owner's key: five
cents. Neither repository was pushed when this was written. Left to the
owner's machines: the update itself (two presses each), and the agent's
first search in the live app.
