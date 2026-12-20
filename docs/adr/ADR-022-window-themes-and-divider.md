# ADR-022 — The window's two themes and the divider (owner's direction, 2026-12-20)

Status: **implemented** on branch `feat/deepclaw`, released as 0.16.2; the
divider fix and the panes' names ("After the release", below) as 0.16.3.
Extends ADR-020 (Deeparzak, the simple agent app) — its window only. Nothing
here changes what the agent can do.

## The owner's words (2026-12-20)

> "looking good, let's make it so the user can adjust the size between
> human chat and agent chat, so that window size is shared depending how
> the user drags it, initial sizes can be the current ones"

> "great, now i want the app the use the website and logo colors but keep
> the current theme as the dark theme, and now make the light theme that
> uses the website backgroud color and black and brown as the other colors"

> "make light theme default"

## The divider (`components/PaneDivider.tsx`)

A grip in the gap between the human chat and the agent. The person drags it,
and the two panes share the width by where it is left. What is kept is the
agent pane's width; the chat takes what is left.

- It starts at 340 px — the fixed width the window had — so nothing moves
  until the divider is dragged.
- Neither pane can be dragged shut: the agent stops at 280 px, the chat at
  320 px (`AGENT_WIDTH_MIN`, `CHAT_WIDTH_MIN`).
- The keys move it too: Tab to the divider, ←/→ by 16 px, Home/End to the two
  ends.
- A drag writes the width straight to the grid (the `--agent-w` of
  `.workspace`), with no render per pointer event; the state and the storage
  get it once, where the drag ends. A pointer let go where the divider does
  not hear it, or a capture lost, ends the drag with the boundary where it
  was last put.
- Below 980 px the layout stacks as before and the divider is hidden. Where
  the window is too narrow for the kept width, the agent gives way (the
  stylesheet's `--agent-w-now`) and has its width back when the window grows.

## The two themes (`theme.ts`, `hooks/useTheme.ts`, `styles.css`)

The dark theme is the window's own colors, unchanged. The light theme is the
website's: the paper `#EAE2D4` that is the logo's own background, the ink
`#1A292E` and the brown `#965C18`, with the landing page's rule — the ink
carries the text and the primary button, the brown the labels, the secondary
text, the links and the borders (the border is the brown at 42 %); a pane is
the paper itself, outlined, as the website's cards are.

- Every color a rule uses is a token of one of two blocks: `:root` (dark) and
  `:root[data-theme="light"]`. A test (`tests/theme.test.tsx`) holds the two
  sets equal, lets no color into the rules outside them, and pins the values
  of both themes.
- Light only: the text area takes the other fields' colors; checkboxes take
  the brown; the primary button turns brown on hover, as the website's does.
  The dark theme's rules are untouched.
- The Config menu carries the choice — "Dark theme" and "Light theme", one
  group, the current one checked (`menuitemradio`). The choice goes on the
  root at once and is kept on this machine; `main.tsx` puts the kept theme on
  the root before the first draw, so the window never flashes the other one.
- **A machine that has not chosen starts with the light theme** (the owner's
  last ruling of the day; it was the dark one until then). A choice already
  kept stays.

## Decisions taken (the owner was told of each)

- The kept width and the theme are this machine's own, in the window's
  storage (`state/machineStore.ts`) — view preferences, not account
  settings: nothing of them goes to the account server, and the agent's
  `settings_get` does not see them.
- The theme does not follow the Windows system setting.
- In the light theme the person's own messages are tinted brown, to tell
  them from the others' (ink over the paper); the status colors are darker
  than the dark theme's, to read on paper; the switch pills keep their green
  and red.

## Verification

All on the dev machine, 2026-12-20.

| Gate | Result |
| --- | --- |
| Window | `npm run typecheck`, `eslint .`, `npx vitest run` — pass, pass, 16 files / 200 tests (16 of the divider, 15 of the theme) |
| Real engine | the real window code in headless Edge: the default layout is unchanged (240 · 544 · 340); a drag moves both panes; each least width holds; the narrow-window cases; the width is there after a reload. Pictures of both themes, of the open Config menu, and of a sheet of every styled part |
| The window itself | the built app starts in the theme it kept |
| Rust | `cargo fmt --all --check`, `cargo clippy --release --workspace --all-targets -- -D warnings`, `cargo test --release --workspace` on the released tree (`34e41ba`): clean, exit 0, **527 passed, 0 failed** |
| One real agent turn | `live_the_model_call_is_answered_with_no_redirect_followed` on the released tree, against production: 69 tools offered, the model answered |
| The release (0.16.2) | installer `Deeparzak_0.16.2_x64-setup.exe`, 7 032 415 bytes, SHA-256 `8f899b6b5a4ec1b77736196f7c1270bc3b0f5b273f01ba27a6df5fa3c6336c59`; tracker manifest `6a761c8`; production `tracker-31n14z398-timedivision.vercel.app`; checked from the site: the manifest says 0.16.2, the installer downloads with the manifest's size and hash, the 0.16.1 installer is a 404, the landing page names 0.16.2. Neither repository was pushed when this was written |
| The in-app update, for real | the owner asked that it be checked. The 0.16.0 installed on the dev machine, started without elevation: 40 s after its start the banner offered 0.16.2 by itself; "Update now" — the download was verified within seconds ("Restart & update" offered); pressed — the app closed, the installer task had replaced the program by +25 s (file version 0.16.2), the launch task reopened the app at +100 s (the admin posture's Windows prompt was answered by the owner), both one-shot tasks were gone afterwards, and the confirmation marker was consumed. So the check is automatic and the two presses are the person's, as ADR-008 has it |
| The release (0.16.3) | app `d23cd69`, tag `v0.16.3` (`d0be821` the fix and the names, `6051b9b` the version, `d23cd69` the address); installer `Deeparzak_0.16.3_x64-setup.exe`, 7 034 355 bytes, SHA-256 `f1a37f819ef8846798fd2b1c216dbc8510598552ae1d80f222849cad6d53b1da`; tracker manifest `09d5d57`; production `tracker-96vabf7dc-timedivision.vercel.app` — its installer sat under a misspelled name (see below; superseded by `tracker-gxxbu5zhq`). Gates on the tagged tree: window typecheck, lint, 16 files / 214 tests; Rust fmt, clippy, 527 passed / 0 failed; one real agent turn with the 69 tools through the new address. Checked from the site: the manifest says 0.16.3, the installer downloads whole with the manifest's size and hash, the 0.16.2 installer is a 404, the landing page names 0.16.3. Neither repository was pushed when this was written |
| The in-app update to 0.16.3 | run on the dev machine by the agent after the repair: offered by itself, downloaded and verified in about six seconds, installed, the app reopened by the launch task, both one-shot tasks gone, the updater's log "update 0.16.2 -> 0.16.3 confirmed". The owner updated the second machine the same evening (their report, not verified by the agent) |
| The release (0.16.4) | app `1936bf6`, tag `v0.16.4` (`f9383f4` the owner's three findings, `1936bf6` the version); installer `Deeparzak_0.16.4_x64-setup.exe`, 7 034 842 bytes, SHA-256 `7e5b2833e20ec4732127c35460fe27e00866de5abcd7626a58024d8bd93638f5`; tracker manifest `b57dbf0`; production `tracker-k0y29lf7x`. Gates on the tagged tree: window typecheck, lint, 16 files / 214 tests; Rust fmt, clippy, the full suite green (app lib 414 passed, 37 live held back); one real agent turn with the 69 tools. Checked from the site: the manifest says 0.16.4 and its url is the counted route, a whole download at that address with the manifest's size and hash, the 0.16.3 installer a 404 on both its paths, the landing names 0.16.4 and its button is the counted route — this release's own downloads are counted. Neither repository was pushed when this was written |

**A dev-machine oddity, recorded because it cost an hour (2026-12-20, from
about 16:28):** the built installer files became intermittently unreachable
by their long names — listed by the folder, "not found" when opened, for
PowerShell as for the shell, while their short names opened them; Defender's
log stayed empty and the disk reported healthy. The cause was not found. The
first deployment of 0.16.3 (`tracker-l9hubftac`) went out WITHOUT the
installer because the upload could not read it, so for about ninety seconds
the manifest named an installer that answered 404; a second deployment
carried it. The copy into the site's folder was made through a short name
and held against the build's hash, and what the site serves was checked by a
whole download. Lesson: after a deploy, fetch the installer itself, not only
the manifest.

**The misnamed installer, found and repaired the same evening.** The 0.16.3
installer had been published under a misspelled name —
`Deearzak-0.16.3-x64-setup.exe` — while the manifest and the landing page
pointed at `Deeparzak-0.16.3-x64-setup.exe`; from 16:53 to 19:52 the
manifest's address was a 404. The in-app update on the dev machine failed
twice with "the downloaded update was incomplete": for a file the site does
not have, the edge answers a ranged request with `206` over the error page,
so the engine's probe trusts a size that is not the installer's, saves the
error page, and the updater's size-and-hash gate deletes it — nothing wrong
was ever installed, but the message blames the download instead of the
missing file. The release check had passed because it typed the same wrong
spelling; the repair check takes the address from the manifest itself. The
file was renamed in the tracker's download folder (its content held against
the manifest's hash) and deployed (`tracker-gxxbu5zhq`, 19:52); verified from
the site: a whole download at the manifest's own address with its size and
hash, and the landing page's link. On the way, a second finding: Vercel's
automatic DDoS protection had challenged the dev machine's address for ten
minutes (19:28–19:38) after the burst of test downloads — every request
from it to the site was 403 until the challenge expired by itself; no
setting of the project was changed.

Not done by the agent, left to the owner's review: a drag and the menu click
by a person in the real app; the light theme with an account signed in.

## After the release (2026-12-20, the same evening)

**Found by an independent review of the released diff, reproduced in a real
engine, fixed on `feat/deepclaw` and released as 0.16.3 the same evening):** the
divider started every drag and every key press from the KEPT width, not the
width the pane was drawn at. With a kept width wider than the window had room
for (900 kept; an 1180 window draws the pane at 564), a drag to the right
moved nothing for the first 336 px while the kept width changed under it — an
8 px drag left 892 kept: nothing had moved on screen, and the pane came back
wider on the next large window — and the right arrow did the same, 16 px a
press. Now a drag and the keys start from the drawn width (`paneRoom`; the
pane is measured through `AssistantPanel`'s `ref`): the boundary follows the
pointer from its first pixel, a key moves it from where it is, and a drag or
a key that cannot move it keeps what was kept. The range assistive technology
reads (`aria-valuenow` / `aria-valuemax`) is the drawn width and its room,
from the first draw and on a window resize — in that state it used to read
900 of at most 340.

Checked on the fix: the real window code in headless Edge, before and after
(the numbers below); the window gates — typecheck, lint, 16 files / 214 tests
(9 of the divider, 4 of the theme and 1 of the agent's name added: the
narrow-window cases, a storage that throws, every value of both themes pinned,
named colors and the newer color functions refused outside the two blocks,
the opening of the agent's instructions). Also proven
mechanically against the stylesheet before the themes (`e341879`): the 11
tokens the old `:root` defined keep their values in the dark block, and all
120 declarations that carried a color then read the same with the dark tokens
put back.

| Case (kept · window) | 0.16.2 as released | with the fix |
| --- | --- | --- |
| 900 · 1180, a drag 8 px to the right | pane stays 564; 892 kept | pane 556; 556 kept |
| 900 · 1180, the right arrow | pane stays 564; 884 kept | pane 548; 548 kept |
| 900 · 1180, a drag 100 px to the left | no move; 900 kept | no move; 900 kept |
| 340 · 1180, drags past either least width | 380 / 280 / 564 | the same |
| what the divider reads on load (now / max) | 900 / 340 | 564 / 564 |

**The owner's two renames (the same evening):** the human chat is **Only
Humans Chat** in the window — its heading, the rail button's name, the Close
button's name — and the agent pane is **Arzak** (its label and its accessible
name; the divider reads "Resize chat and Arzak"; and the opening of what the
model is told names it too — "You are Arzak, the Deeparzak assistant inside a
Windows app…", so it does not introduce itself by another name). The code
keeps its own names (`AssistantPanel`, `human_chat`). **The app keeps its
name, Deeparzak** — the owner weighed "Arzak" for the app and ruled it stays,
to match the other apps; only the agent is Arzak.

**The owner's three findings, the same evening (released as 0.16.4):**
Help → "Open website" is gone — `window.open` opens nothing inside the
app's WebView, so the item was dead in the real window (the owner met it);
the one-item Advanced category is gone too ("this is ridiculous") — its
account block (the status line and Sign out) sits under Settings in the
one Configuration dialog, and the Config menu carries Settings… and the
two looks alone; and Only Humans Chat gained a **Clear** button that
empties the lines this window shows — the view only: the room, its key
and each machine's own history are untouched, and new lines still arrive
(it is disabled with nothing shown). The dashboard button went with
"Open website": it opened the browser through the same dead
`window.open`; the website's account page is one address away in any
browser.

**The app talks to the site at its own address (0.16.3).** Right after the
release of 0.16.2 the owner's agent on a second machine could not reach the
model: every call went to `https://modelswarm.deepflux.space` — the same
service under its old name — and timed out (`os error 10060`). That name
resolves to another address range than `remote.deepflux.space`, which that
machine's network apparently could not reach (from the dev machine both
answered in about 70 ms at the time). `DEFAULT_TRACKER_URL` and the window's
dashboard link now say `https://remote.deepflux.space`; the updater always
did. Nothing is stored per install: the update moves every machine at once.

**The owner's ruling the same evening:** the brown stays — it is the logo's
own. (It is 4.25:1 on the paper and 3.75:1 on the tinted panel, where WCAG AA
asks 4.5:1 for text; the owner chose it knowing.) The dark theme's agent box
types in the browser's monospace font, as it always has; the light one uses
the app's font.
