# ADR-022 — The window's two themes and the divider (owner's direction, 2026-12-20)

Status: **implemented** on branch `feat/deepclaw`, released as 0.16.2.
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

Not done by the agent, left to the owner's review: a drag and the menu click
by a person in the real app; the light theme with an account signed in.
