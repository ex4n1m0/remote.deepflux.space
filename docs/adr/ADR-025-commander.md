# ADR-025 — The Commander: a dual-pane file manager for the account's computers, with sealed, resumable transfers

Status: **being built (2026-12-21), not released.** Target release 0.17.0 on
`feat/deepclaw`. Extends ADR-020 (Deeparzak: one public app, an account, a
server-proxied model) and ADR-021 (the agent's tools — the Commander's
remote file service sits beside them, under the same trust: the account).

## The owner's words (2026-12-21)

> "we are going to add a dual pane file management tool commader style like
> the deepflux https://deepflux.space/deepflux/ have, however there is one
> catch, the commander will be a new tab that takes the whole page, so the
> current page is the Arzak Tab and the new Tab is the commander, the first
> commander tab will only show the local machine, however once the user adds
> more computers to the list, new tabs appear, each new commander tab is a
> remote machine, the two panes will not be local, the left side is the local
> machine and the right side is the remote machine, meaning if we have 3
> machines, we will have 3 commander tabs, local commander with 2 pnaes,
> remote comander 1 with 2 panes, and remote commander 2 with 2 panes. as for
> the communication protocol you can suggest what is safe and reliable for
> direct file exchange, what we need is a secure and able to continue in case
> of failure, more important to complete than speed. this will be version
> 0.17.0"

Two questions were put to the owner the same afternoon. Answered: where the
computers are — "anywhere in the world, internet"; what the Commander may do
on the other computer — full file management (browse, copy both ways, move,
new folder, rename, delete to the Recycle Bin). Not answered (the owner was
away): which transfer path, and whether the relay service may be set up on
the GCP machine with its DNS record. The design below is the recommended
path; **nothing is deployed, on the GCP machine, in DNS, on the account
server or as a release, until the owner says so.**

## What it is

A tab strip across the top of the window. **Arzak** is today's page, whole
and unchanged. **Commander** is one tab per computer of the account: the
first is this computer (two panes, both local), then one per other computer
(left pane this computer, right pane that one). Three computers give three
Commander tabs.

Each pane is a commander-style file pane after the owner's DeepFlux
reference (a local-only PySide6 dual-pane manager): drive list, back /
forward / up / refresh, an editable path, a name filter, a hidden-files
switch, columns Name / Size / Modified, and the function keys — **F5 copy
to the other pane, F6 move, F7 new folder, F8 to the Recycle Bin, F2
rename**. Copy and move are queued, journaled and resumable. Nothing
overwrites silently: a name that exists on the destination asks —
overwrite, keep both, or skip — with "apply to all".

The reference disables the operating system's own drag and drop on purpose
(a dropped folder must not start a move by accident); 0.17.0 does the same.

## The transfer path

Found by reading the code (2026-12-21): nothing carries files between two
machines today. The chat node's own channel (libp2p, noise) has no relay
configured, so across the internet it falls back to the account server's
sealed mailbox — at most 64 KiB per item, 32 items per inbox. The account
API takes 64 KiB per request. Routing files through the account server
would be thousands of small requests: the burst that had Vercel's flood
protection answer 403 to this machine for ten minutes on 2026-12-20 — and
that would stop the agent's model calls too.

So: **a relay service, and bytes sealed end to end by the two apps.**

1. **Introductions.** The account server signs a short-lived ticket for a
   signed-in machine (`POST /api/v1/account/relay/ticket`): the account, the
   installation, the machine's public key, an expiry (10 minutes) and a
   nonce, signed with an Ed25519 key that lives only in the account server's
   environment (`RELAY_TICKET_PRIVATE_KEY`). The relay holds the public
   half only.
2. **Bytes.** Both apps connect OUT to the relay and present a ticket at
   the door: one long-lived HTTPS download stream, and short HTTPS uploads
   for what each sends — through the machine's existing Caddy. (The app's
   HTTP client sends a whole request before it reads any answer, so an
   open-ended upload stream is not possible with it; the uploads are sent
   one at a time, so the relay sees each computer's frames in order.) To
   connect two machines, one asks the relay for the other by installation
   id; the relay checks that both are signed in to the same account,
   offers the connection to the target with the caller's ticket, and then
   forwards bytes it cannot read. No port is opened on any computer; it
   works from behind any router. A ping every twenty seconds keeps the
   streams alive through routers; a relay that brings nothing for
   seventy-five is given up on and found again — and *anything it brings*
   counts, since a transfer that keeps the stream busy is a live relay.
   (Found in review: when only a ping's reply counted, and a ping went out
   only when nothing had been *sent* for twenty seconds, every link that
   was busy sending was given up on at seventy-five seconds — every
   transfer longer than that, on any network.) At most about a megabyte
   waits in the relay for one computer; a frame that would go beyond it
   waits until that computer takes what is there, so the sender is slowed
   to the receiver. Nothing is ever dropped for a computer that keeps
   taking its bytes, however slowly; one that takes nothing for thirty
   seconds while a megabyte waits loses that connection (the job then
   waits for the computer and goes on).
3. **Sealing.** Over the relayed stream the two apps run the Noise protocol
   (`Noise_XX_25519_ChaChaPoly_SHA256`, the `snow` crate), each with its
   installation key as its static key, and the two tickets as the
   handshake's prologue — the caller's first, the same bytes on both sides.
   Each side checks the other's static key against the public key in the
   tracker-signed ticket — so a hostile relay cannot impersonate a machine,
   and cannot read or alter a byte undetected. (The handshake's first
   message carries no seal of its own; Noise XX is so. The binding shows
   from the second: the caller refuses at the second message, the answerer
   at the third — and a caller that gives up ends its stream, so the
   answerer is not left waiting.) A record that fails its check leaves the
   two sides out of step, so the connection is ended, never resumed.
4. **Completing over speed.** Files move in 512 KiB chunks. On the
   receiving side every chunk is hashed as it arrives, and its hash noted
   in a journal beside the partial file; nothing before the seal says a
   length. After a drop, a restart, a reboot or either computer going
   offline, the copy resumes: what is on disk is hashed again against the
   journal, and only what is missing or no longer matches is asked for. A
   file whose source changed meanwhile (another size or date) is begun
   again. A partial file only ever exists under
   `<name>.deeparzak-<job>.part` and gets its final name — the source's
   date kept — once every chunk is on disk and matches; an existing name
   is replaced only when the user said so. Four chunks are read at once,
   eight are in flight to the receiving side.

0.17.0 always goes through the relay (one path, guaranteed). A direct fast
path for computers that can reach each other is the same protocol over a
direct stream, and is left for later.

One sealed connection per other computer, kept while it lives: every
listing, every verb and every job to that computer go over it, and it is
made again when it ends. (Found in review, 2026-12-21: a connection per
call had been built — a handshake each time, and a pair left open at the
relay each time, sixteen of them to a computer that could not be reached
any more.)

What the two independent reviews found in that path, and what is built
now in its place:

* A computer's own connection ids start high: the relay numbers the ones
  it hands out from 1, and does not answer a call on an id it already has.
  The first call a computer made *after* taking one used to wait out its
  whole timeout (thirty seconds) on every fresh pair of sessions.
* Nothing waits for good. A call through the relay waits thirty seconds
  for its answer and the sealed handshake thirty more; a call on an open
  connection waits three minutes — and past it the connection is ended
  and made again. A connect that fails closes its connection at the relay
  (a pair left pending there used to be kept for good, toward its limit).
  The relay sweeps what should not still be there: a pair pending for
  sixty seconds, or open for sixty with nothing carried.
* A ticket nearly out is replaced before it is handed out — asked for off
  the thread that reads the relay's frames — and a computer that cannot
  get another answers *not ready yet* (refuse 4), which a caller waits
  out. A failed refresh is retried after ten seconds, doubling to a
  minute. An offer is honoured only for the very key whose id the relay
  named.
* The relay answers a ping at most twice a second per computer and never
  into a stream that is backed up (answered one for one, a computer
  posting nothing but pings and reading nothing grew its memory without
  end); it takes sixty calls in ten seconds from one computer, answering
  "full" past that; an Accept whose ticket ran out closes the pair, telling
  both sides, instead of leaving it pending.
* The relay session follows the account session: signed out, the computer
  says goodbye (frame 11) and the relay ends its session at once, telling
  the computers connected to it. Nothing of its files is reachable from
  that moment.
* An ended session lets its threads go (the upload thread used to wait
  for good — one thread per session that ever ended); uploads have
  per-I/O timeouts only (a whole-request cap of sixty seconds dropped
  every batch on a line under about half a megabit).
* A send batch is filled to half a megabyte, not the relay's four: the
  relay forwards nothing of a body until it has all of it, and while a
  body uploads nothing comes back — not even a ping's reply, which sits
  behind it in the queue. A full batch was away for minutes on a slow
  line, past the liveness line, and the link was given up on: every
  large file, forever (found in the second review round).
* The relay holds at most four send bodies of one computer from before
  their reading until their frames are done being carried (released when
  the reading ended, a sender whose receiver trickled could park any
  number of them), and it sweeps a seat whose stream has a queueful
  waiting while nothing of it leaves: a computer that stopped reading,
  whatever the frames are.
* A session that died young is retried on the backoff ladder, like a
  failed open: a relay that takes every session and drops it at once is
  not asked a ticket twice a second for as long as it lasts.

Rejected, with the reason: SSH/SFTP (every computer would need an SSH
server and key exchange, and it still has no path across the internet);
relaying through the account server (above); a third-party relay network
such as iroh (somebody else's free relays, no guarantee, and nothing here
can test its router behaviour).

## Trust

Full file management means whoever holds the account password has every
computer's files — true before this change, through the agent. What is new
on the computer being browsed: a visible sign while another machine is
browsing its files; audit lines that carry the **name of each operation
and how it went — never a path, a byte or a key** (an earlier draft of
this record said file names; that was wrong and is not what is built) —
each under the acting computer (`peer-commander:<its key>`), a session's
start and end with what it did, and `the sealed handshake failed` for a
computer that had the account server's ticket and could not prove the key
the ticket names; and a switch in Settings — "File access from other
computers", on by default (the owner's account-secured direction) — that
turns the file service off (a computer with it off refuses every offer;
a lock that cannot be read says off). The switch crosses the IPC as
`file_service`, snake_case like every other setting. (Found in review:
the window sent it as `fileService` while Rust read `file_service` — the
switch did nothing, in either direction, and always showed as on.)

The file service answers only a Noise peer whose static key matches the
public key of a ticket signed by the account server, for the same account,
and not run out. Tickets never cross the IPC; neither does a byte of any
file (the IPC surface test walks every answer the Commander's commands
give). For another computer the service reaches this computer's own disk
only: a network folder — a share, a mapped drive — is refused, since
reaching one would have this computer sign in to a host of that
computer's choosing. Every path is normalized at the service's door, and
one Windows would not take is refused there — the read of a file was
once the one operation that did not look again (found in the second
review round: a share with a trailing dot in its name reached the
network stack verbatim, and this machine would have signed in to a host
of the caller's choosing). A path whose own links resolve to a share is
refused too: the drive letter says nothing about where a link leads. A
size past four terabytes is refused before anything is made for it, and
so is a file whose missing-parts list cannot fit one message. "Open"
opens the exact path the pane shows: no variable of a file's name is
expanded, and no application is looked up because its name resembles it.

The switch is asked at every call, not only when a connection is offered:
a session that was open when file access went off stops serving at that
moment, not at the next sign-out. And a settings file that is there but
cannot be read back fails the switch safe — a computer whose file access
was off does not come back on because the file broke (a missing file is
a fresh install; the defaults stand). Sign-out itself closes the session
at once: the streams go down first, and a Bye queued behind a slow
upload line is not what the other side waits on.

**The screenshot button** (the owner, 2026-12-21 evening) rides the same
channel: on a machine's page, one press takes that computer's picture —
this computer's at once, another's over the sealed connection the
Commander's files travel — and opens it with the default image viewer
the moment it arrives. The picture is the same one that machine's own
agent takes (JPEG, long edge ≤ 1600 px, well under one message); it is
behind the same switch as everything else, and audited on the machine
being looked at.

**To the Recycle Bin, never gone for good** is the one promise that
needed measuring, and the measurement (2026-12-21) overturned what was
built:

* Windows' shell refuses the long form of a path (`\\?\…`) outright — so
  delete never worked. It is given the path as the pane shows it.
* Asked only to recycle, the same shell call *destroys a file for good
  and reports success* on a drive whose Recycle Bin is turned off (as
  every drive of the machine this was measured on was, until the owner
  switched the Bin on the same day). The flags that were meant to force a
  refusal do not. What holds the promise now is
  the shell's own per-file callback: just before each file goes, it says
  whether that one is on its way to the Bin, and one that is not is
  refused there — the shell then leaves it, and everything after it,
  where it is.
* A file counts as recycled only when the shell had it *and* it is gone
  from the disk; what stayed — or was never there — is named. A network
  folder is refused before anything is asked.

On a drive whose Bin is turned off, then, the Commander deletes nothing
and says so: "Windows was going to delete it for good instead of
recycling it … Nothing was deleted." Where SOME of a selection would go
for good and some would not, the whole call is refused the same way —
and the outcome carries how many were kept, so the line can say why. A
link in the selection goes to the Bin as the link it is (measured by
hand, 2026-12-21, with the Bin on: the junction was recycled, the folder
it pointed to untouched). Whether a computer may delete for good where
its Bin is off is the owner's to decide (not built).

Two more rules a job keeps, found while it was built:

* A **move** removes a source only after its copy is whole and under its
  final name — and only if the source is what it was when the reading
  began (one that changed under the reading is left where it is, and the
  copy is not put under its name). A file at the destination that merely
  looks like a copy (same size and date) is *not* trusted in a move — the
  name waits for a decision. In a copy it is: copying a folder again over
  its own earlier copy asks nothing.
* Two paths are compared as the disk sees them — through every junction
  and symbolic link, whatever the letter case. A destination inside the
  folder being copied is refused; a file that is already at the
  destination under its other name is left alone, in a move answered
  "overwrite" too (it would have been overwritten by itself and removed).
* A job goes on past a file that fails and says which at the end; after
  twenty in a row it stops (something is wrong with the disk or the
  network then, not with one file). Links — not copied, by design — are
  said with them but do not count toward the twenty: a folder of links is
  no reason to give up.
* A job removed takes its partial copies with it, as far as their
  destination can be reached; its record is written at most every two
  seconds while it walks (written twice per file, each time whole, a job
  of ten thousand files had gigabytes of writing ahead of it).

## The contract between Rust and the window

Commands (Tauri default camelCase on the wire; `machine` is a machine key
of the account directory — absent or `null` means this computer):

| command | in | out |
| --- | --- | --- |
| `commander_roots` | `machine?` | `Root[]` — `{ path, label, freeBytes, totalBytes }` |
| `commander_list` | `path`, `machine?` | `{ path, entries: Entry[], truncated }` |
| `commander_mkdir` | `path`, `machine?` | the new path |
| `commander_rename` | `path`, `newName`, `machine?` | the new path |
| `commander_trash` | `paths[]`, `machine?` | `{ trashed: number, failed: string[] }` |
| `commander_open` | `path` | — (this computer only: opens with the shell) |
| `commander_copy` | `args: { srcMachine?, srcPaths[], dstMachine?, dstDir }` | the job id |
| `commander_move` | the same | the job id |
| `commander_jobs` | — | `Job[]` |
| `commander_resolve` | `jobId`, `resolution`, `applyToAll` | — |
| `commander_job_action` | `jobId`, `action` (`pause`…`remove`) | — |
| `commander_peers` | — | `Peer[]` |

`Entry = { name, path, kind: "dir" | "file" | "other", sizeBytes, modifiedMs, hidden, system }`.
A listing answers `{ path, entries, truncated }` (a folder with more than
10,000 rows is cut — or one whose names are so long that the listing
would not fit one message — and `truncated` says so); a drive Windows
would not size answers `freeBytes`/`totalBytes` as `null`.
`Job = { id, kind: "copy" | "move", srcMachine, dstMachine, state, items: string[], dstDir, totalFiles, doneFiles, totalBytes, doneBytes, rateBytesPerSec, current, error, createdMs, conflicts: Conflict[] }`
(`items` is what the job was given and `dstDir` where it goes, so the window
can refresh a pane from them), with `state` one of `queued, connecting,
scanning, transferring, verifying, waiting, paused, done, failed, cancelled`
(`waiting`: a conflict needs a decision; `connecting`: the other computer is
not answering, the job waits for it, and `error` says why meanwhile —
cleared when it goes on), and
`Conflict = { id: string, relPath, sizeBytes, existingBytes, srcModifiedMs, dstModifiedMs }`
(`sizeBytes` the source's; `existingBytes` the size of the file already at
the destination, `null` where it was not had).
`Peer = { machine, state: "idle" | "ready" | "offline" | "old-app" | "refused", detail }`
(`idle`: no connection was asked for yet; `old-app`: the computer is
signed in to the account but not on the relay — a Deeparzak from before
the Commander, most likely). The file-access switch is the setting
`file_service` (above).

Events: `commander://jobs` (the whole `Job[]`, a few times a second at
most), `commander://peer` (`Peer`), `commander://remote-active`
(`{ active, from }` — `from` is the machine's key; on the computer being
browsed).

A failed command is a rejected promise whose text is fit to show.

In the window: the conflict question's focus is on "Keep both" (Enter
alone never overwrites); Esc or "Decide later" puts the question aside —
the job keeps waiting and its row offers the question again — and only
"Cancel job" ends the transfer; and the dialog ignores a press in its
first quarter second, so a double-click's second press cannot answer the
NEXT question. A listing asked for later replaces an earlier one still
on its way; a pane refreshed in place (while a job lands files in the
folder it shows) keeps the selection, the cursor and an open rename box;
a verb's late answer refreshes the folder shown *then* — a rename
answering after the person navigated away once pulled the pane back
(found in review). A move refreshes the pane it came from as well. A
file name is drawn with its bidi control characters replaced by a
visible mark, so one name cannot be made to look like another — in error
lines too. A machine's state chips come from a pull that a push
triggers, so what only a pull can derive (a machine of the account, seen
recently, not on the relay: an app from before the Commander) shows
without a restart. The agent conversation on a machine's page fills the
pane, exactly as the Only Humans Chat does (the owner, 2026-12-21
evening), and the page carries the Screenshot button.

## Verification — what was run, and what was not

All of it on 2026-12-21, on one machine (Windows 11, build 26300), on the
final code.

**The Commander's own Rust tests** (`cargo test --release -p
remote-desktop-app --lib commander::`): 78 passed, 0 failed, 3 ignored.

- `local` (17): a listing read sorted and cut to one message by bytes,
  however long the names; stat; new folder and rename — a name to its own
  other case too — and a name checked, with the reason it is refused; a
  link shown and not followed; two names for one file known as one place;
  the drive roots named; opening asking for something that is there; a
  date past every clock refused, not a panic; the Recycle Bin guard's
  decision by itself (a delete that would be recycled passes, one that
  would not is refused); a network folder refused before anything is
  asked; a drive's root and the app's own folder refused; a name that was
  never there is said, and nothing is claimed to be recycled.
- `journal` (3) and `transfer` (8): a journal round-trips, and a damaged or
  foreign one is not one; chunks read whole and the last one short; a
  received file lands whole with its date, its side files gone; a chunk of
  the wrong length refused before a byte is written; what was received
  before is kept and asked for only where it fails — one changed byte in a
  received chunk brings that chunk again, a source changed meanwhile brings
  everything again; the final name is never taken before the file is whole
  (a file of that name stays where it is until then); a discarded partial
  is gone and a finished file stays; a size past every disk refused before
  anything is made for it; the side files of a very long name stay names
  Windows takes.
- `engine` (22): a tree copied whole with its dates; the destination
  inside the source refused, in another case too; a junction known as the
  folder it leads to; a name already there waits for a decision, and a
  paused job asks again when resumed; keep both, skip and apply-to-all; a
  conflict says how large the file at the destination is; a move removes
  its sources only once their copies are whole, and leaves a source that
  changed under it where it is; a copy of the same file is not asked
  about, a move onto a namesake is; a file moved onto itself stays; a file
  whose copy cannot be made stays where it was; a cancel removes the
  partial copy; a removed job takes its partial copy with it; a job that
  was running when the app closed is paused after a restart, the bar is
  where the job is, and it resumes; a lost connection is waited for and
  the file goes on from its journal; links left out do not stop a job,
  failures do; a half-written record and a foreign one are not jobs;
  actions on what is not there are refused.
- `seal` (4): a computer that is not the expected one is refused; a
  prologue only both sides share works; the static key is the Montgomery
  half of the installation key; messages travel whole in pieces, and a
  changed byte is caught.
- `service` (7): this computer's files answered; a file read and received
  through the connection; the engine copying both ways through it; a lost
  connection is the link's error and nothing hangs; a network folder not
  reached for another computer; a made-up size and a made-up id refused; a
  job id that is not a name refused, and an unknown call too.
- `relay` (9), against the relay service running on this machine from
  `relay.js` under Node: two apps copy through the relay, and a
  switched-off one refuses; a relay that stops mid-copy is waited for and
  the copy goes on; a link that keeps bringing frames is not given up on,
  and one that hears nothing is; the first call back the other way does
  not wait; a ticket that ran out is replaced, or said as not yet; a
  signed-out computer is not reachable; the ticket vector the account
  server and the relay share; a signing key of zero bytes refused before
  any check. The busy-link test was shown to catch its fault: with the
  keep-alive taken out it fails in under four seconds.
- `host` (2): the Commander's settings patch and request are camelCase on
  the wire; the link's error is said in words.

The three ignored ones put items into the user's Recycle Bin and are run
by hand; all three were, on this machine, with the Bin switched on by the
owner the same evening (and the first also before, with every drive's Bin
off):
`trash_goes_to_the_bin_or_nowhere` — refused with the Bin off and the
file left; the Bin took it with the Bin on.
`trash_puts_a_file_in_the_recycle_bin` — the file moved to the Bin, one
counted, nothing failed, and found in the Bin afterwards with its origin
folder shown.
`trash_of_a_junction_takes_the_link_not_what_it_points_to` — the
junction and a plain file both recycled; the folder the junction pointed
to untouched, byte for byte.
Small test files named `deeparzak-commander-test.txt` and a link sit in
this machine's Bin until it is emptied.

**The whole Rust workspace** (`gates.sh rust`): `cargo fmt --check` clean;
`cargo clippy --release --workspace --all-targets -- -D warnings` with
nothing from the app crate (one manifest warning in `onlyhumans_core`,
there before this change); `cargo test --release --workspace` — the app's
unit tests 500 passed, 0 failed, 38 ignored (the two above and thirty-six
from before this change); its
integration tests `ipc_surface` 9 (two new: the settings switch crosses
under its one name both ways, and every answer the Commander's commands
give is walked for metadata only — no ticket, key or file byte),
`agent_room_isolation` 5, `command_args_wire` 2, `window_ipc_parity` 2;
every other crate's tests pass.

**The relay service** (`node --test relay.test.js`, over real TCP sockets
on 127.0.0.1): 37 passed, 0 failed — the ticket at the door (a bad
signature, truncated, expired, a flag set, a reserved byte, an unknown key;
a body over 64 KiB; the thirty-first hello from one address in a minute;
the table full), one seat per key, call → offer → accept → connected with
exact fields, five hundred frames in order both ways, a computer that keeps
up never cut and one that takes nothing closed, refuse and close
forwarded, no route offline / another account / past the limit, overlapping
sends not scrambled, the size caps, the ping answered once, a pair pending
or silent swept, an Accept whose ticket ran out closing the pair, Bye, the
call limit, a public key of zero bytes refused at start, a stopped reader
holding four bodies and no more whatever the sender posts, and a seat that
stops reading while a queueful waits being swept.

**The account server** (`apps/tracker`): `tsc --noEmit` clean; vitest 502
passed, 12 skipped; `next build` finished, with
`/api/v1/account/relay/ticket` listed. (Run before the second review
round; nothing in `apps/tracker` changed after it.)

**The window** (`gates.sh window`): typecheck, eslint, and vitest — 272
tests in 18 files. These run in jsdom, which draws nothing — so the real
window bundle was also rendered in a real engine (headless Chromium, both
themes, thirty screenshots): every state drew clean, zero console errors,
the bidi mark and the truncation note read well, and the rename box was
watched surviving a refresh that reorders the rows — the one edge jsdom
could not show. That check also found three visual defects (checkboxes
floating above their labels — a gap that had shipped in 0.16.6 — the
Settings dialog cutting its last control, and the two panes of a remote
tab starting at different heights); all three are fixed with the two
additions the owner asked for that evening (the agent conversation
filling the pane like the Only Humans Chat, and the Screenshot button).

**Four independent reviews** — a first correctness and security pair over
the whole feature, then a second pair over the logic the first pair's
fixes added. No finding was taken on faith: each was checked against the
code; what was real is fixed and written where it belongs, above under
"The transfer path" and "Trust". The second pair's worst findings, all
fixed and tested: a share with a name Windows refuses reached the network
stack through the file-read verb; a copy onto another computer's
same-named file "finished" without sending anything (two paths compared
on one disk); a trickling receiver could grow the relay's memory without
end; and a slow uplink tore every large file down at the liveness line.

**Not verified, or not built:**

- *Two real computers in different places.* Everything measured here is
  loopback, with the relay service on the same machine. The relay's sweep
  and stall limits were reasoned about for a line across the world and
  shortened only for tests; a long-distance transfer, behind Caddy, has not
  been run.
- *The real app window.* The bundle was rendered in a browser engine, not
  in the app's own WebView; the shell's own behaviour (its F5, its window
  chrome) was not looked at.
- *Hard links.* Two names for one file are recognised through junctions,
  symbolic links and letter case — not through hard links. A *symbolic*
  link to a share needs an administrator to make and was not measured; a
  junction was (see above).
- *A job between two folders of one other computer* compares their names:
  this computer cannot see that disk the way it does, so a destination
  that reaches the source through a junction there is not noticed.
- *Who sits at the relay.* The relay answers "offline" for a computer that
  is not there and "another account" for one that is there but of another
  account — so a caller that already knows an installation's id can tell
  whether it is at the relay just now (ids are random keys, given by the
  account server to the account's own machines). Its limits are per
  computer and in all, not per account.
- *Opening with the app's rights.* "Open" starts a file with the rights of
  the app: where the app runs elevated, so does what it opens — and a
  screenshot, too, is of whatever that account's session shows.
- *A file over about 400 GB* is refused with its own words (its
  missing-parts list cannot fit one message); the journal cap above it is
  nominal.
- *A listing of the drive roots* on a computer with an offline mapped
  drive can wait on that mapping for Windows' own timeout — one answering
  thread of the sixteen, for that once.
- Not built, for the owner to decide: whether a computer may delete for
  good where its Recycle Bin is turned off.

## Deployment — done, 2026-12-21 (the owner: "commit and deploy")

- **The ticket key** (id 1): an Ed25519 pair made for this release. The
  private half went from its temp file straight into the account server's
  Vercel environment (`RELAY_TICKET_PRIVATE_KEY`, a secret — never printed,
  the temp file deleted) with `RELAY_TICKET_KEY_ID=1` and
  `RELAY_URL=https://relay.deepflux.space`; the public half is in the
  relay's environment and in the app's `TICKET_KEYS`.
- **The account server**: tracker `8f8a554` (the relay service and the
  ticket route), deployed as production `tracker-7mmz5by34`; the route
  answers 401 `unsigned_request` live (503 would have said "not
  configured"). The 0.17.0 manifest on `9f60c79`, deployed as
  `tracker-6x0av1wyk`.
- **The relay**: `relay.js` installed at `/opt/deeparzak-relay` on the GCP
  machine `msp-relay`, as its own `deeparzak-relay.service` (system user
  `deeparzak`, `ProtectSystem=strict`, `ProtectHome=true`, the public key
  in its environment); one Caddy block for `relay.deepflux.space`
  (`flush_interval -1`) appended and reloaded gracefully — the machine's
  three existing services untouched, five active after. DNS: A record
  `relay → 136.67.243.194` (the `staging-tracker` pattern); Let's Encrypt
  certificate (`YE2`) valid to 2027-03-21. `https://relay.deepflux.space/
  v1/hello` answers 400 `{"error":"header"}` from outside, as designed.
  No firewall change was needed — 80/443 were already open.
- **The release**: app `3cb678e` (the Commander) + `1437441`
  ("release 0.17.0"), tag `v0.17.0`, both pushed with the tracker branch.
  Installer `Deeparzak-0.17.0-x64-setup.exe`, **7,330,004 bytes, sha256
  `baca802e5eb43c445863105bdb6816e9332ff59a2f13f27f99bc32358eaa8171`**,
  served at the counted route `/api/download/…`. Verified live from the
  manifest's own addresses: the manifest says 0.17.0 with exactly that
  size and hash, a whole download at its url matches both, the ticket
  route 401, the relay 400, the site 200. (The installer itself is
  deliberately git-ignored — the deploy ships it from disk, the way
  0.16.6 went out.)

The relay service (`services/deeparzak-relay/` in the tracker repo: one Node
file, no packages) on the GCP machine `msp-relay` behind its Caddy as
`relay.deepflux.space` — a DNS record at Vercel, one systemd unit, one
Caddy site block (`flush_interval -1`, so frames are not held back); the
three services already there are not touched. (Read from `vercel dns ls` on
2026-12-21: the domain has a wildcard record to Vercel, so the name already
answers today — with Vercel's addresses. It needs its own A record to the
machine, the way `staging-tracker` already has one; the domain's CAA records
allow Let's Encrypt, which Caddy needs for the certificate.) The account server's ticket
route (`apps/tracker/app/api/v1/account/relay/ticket`, the library
`lib/relay-connect-ticket.ts`) and, in its environment,
`RELAY_TICKET_PRIVATE_KEY`, `RELAY_TICKET_KEY_ID` and `RELAY_URL` — and the
same key's public half in the relay's environment and in the app's
`TICKET_KEYS` (so the key is made before the release is built; until then
the app's list is empty, which trusts nothing — never a key of zero bytes:
against such a "key" a signature made of zeros passes the curve's ordinary
check for about one ticket in four, so the app and the relay both refuse
one by name). Then the release.
