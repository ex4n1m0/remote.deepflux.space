# ADR-028 — Small files, pictures and emoji in the Only Humans Chat

Status: **built and reviewed (2026-12-22); release 0.18.0 was in flight when
this was committed — the record at the end says how it ended.** Follows
ADR-013 D4 (the humans-only wall) and ADR-020 (the app's release practice).

## The owner's words (2026-12-22)

> "do a deep study if we could have a deeparzak folder created by default in
> the Windows User documents location, and if people would drop a file larger
> than what Only Humans Protocol can share, it would be a direct sharing to
> all via the commander, you can also take a look at other chat features that
> only humans have besides small files sharing there is also emoji"

> "let's ignore the large file sharing, the commander works, we can just
> bring the small file sharing and emojis"

> "execute with the emoji and small text addition to the only humans chat"

So: the large-file drop folder is not built (the Commander already carries
large files, ADR-025), and what landed is the small half — files, pictures
and emoji — in the humans' chat. "Small text addition" was read as the
small-**file** sharing and said so to the owner.

## What it is

A file or a picture rides ONE ordinary sealed chat line, as a text
convention in Only Humans' own shapes — so a line reads the same in Deeparzak
and in Only Humans:

    {"ohfile":{d,n,m,s},"t":caption}   a file: standard base64, name, mime, size
    {"ohimg":{d,w,h,m},"t":caption}    a picture shrunk on the sending machine

The protocol crate is untouched and the humans-only wall stands: a file a
PERSON shares is a person's line, and no agent tool can write one.

### The line, and why it is 24 KB

Across the internet a chat line rides the account server's sealed mailbox,
and the core pads every line to the next 16 KiB step before sealing it — so
the most a line's body may be is **32,764 bytes** of UTF-8 (a Rust test
compares this figure with the real sealing). A file of **24,000 bytes** is
32,000 base64 characters and, with its wrapper, stays under it with room for
a long name. Only Humans' own line is 30 KB; raising this chat to 30 would
need a core change, and the owner ruled on 2026-12-22: **24 KB is fine.** A
portal-sent 30 KB file still renders in Deeparzak (the portal's parser reads
up to 48,000 base64 characters; ours reads the same).

A line over the bound is refused twice: in the window before it is sent, and
in Rust (`chat_files.rs`, `rooms_send`) before anything is sealed — so a
refused line can never sit in the mailbox queue forever.

### Sharing

Beside the writing field: an **emoji button** (Only Humans' own 662 glyphs in
ten groups, inserted at the caret, with recents) and a **paperclip** — pick a
file or paste one. One file at a time; a file over the budget is not sent and
the pane says the limit in the Commander's own words ("23.4 KB") and where
larger files go. A paste of words stays in the field.

### Pictures

A picture picked to share is shrunk on the sending machine until it fits one
line — Only Humans' own ladder (seven edges from 1,280 down, four qualities
from 0.75 down, the first fit winning; WebP where the encoder makes it, else
JPEG laid on the chat bubble's own colour), so a small picture goes out
nearly as it came and a phone photo lands near a thousand pixels. What the
other people see is a preview by design; anything larger goes through the
Commander.

**Nothing is decoded to learn a size.** A line's bytes are a stranger's, and
a few kilobytes can claim twenty thousand pixels a side — decoding that
takes the window with it. So the size is read from the bytes' own headers
(`pictureHeader.ts`: the JPEG marker walk the way libjpeg walks it, PNG's
IHDR, a WebP's three first chunks with the larger of canvas and inner
picture a side at a time, a GIF's screen), before anything decodes, on both
sides:

- **Drawn** (receive): only JPEG and WebP, only when the bytes really are
  the kind the line claims, of at most four megapixels — two and a half
  times the largest picture the chat makes. What the bytes say is the size
  drawn; the line's own w/h are not read.
- **Decoded** (send): at most a hundred megapixels (about 12,000 × 8,000 —
  more than any camera saves), read from the first megabyte of the file; a
  file that names one of these formats and will not say its size is not
  decoded either — what it keeps quiet is its size. An animated WebP is not
  made into a still: it goes as a file if it fits.

Wherever this walk could part company with a real decoder's, it says nothing
(`null`) and the line shows as its raw text: the rule of the reader is
**never say a size smaller than a decoder would read.**

### Saving

A file's chip shows its name, its size (the bytes' own count, no one's
word) and — where the file would run or open as a web page when opened — one
word of caution, `program` or `web page`, by mime or by ending. Nothing is
blocked: every machine of an account is one owner's (ADR-026); it is only
not a surprise.

Save writes the file to **Downloads**, on a press, off the main thread
(`rooms_file_save`): strict padded base64 only, the name under the same rule
the window shows (below), `create_new` — **never over a file that is already
there** — `name (2).ext` when the name is taken, and no half file left on a
failed write.

### The name rule, the same on both sides

What a line shows is what is saved: the last path segment; no invisible
character — the controls (C0, DEL, C1), the characters that turn the text
after them (the embeddings, the isolates, the direction marks, the Arabic
letter mark), and the zero-width no-break space (U+FEFF, found the last
night: JavaScript's `trim` would take it off the ends where Rust's leaves
it, so "\uFEFF.exe" would show as "exe" and save as a runnable one); none of
the nine Windows refuses; no leading dots; no dot or space last; at most 80
UTF-16 units and never an emoji cut in half. The rest — a name Windows keeps
for a device (`NUL`, `COM¹`) — is Rust's, on the same starting point, and
such a name saves as `shared file` under its own ending.

Windows was measured on the release machine (build 26300) to fold no
look-alike letters: neither the long s (U+017F) nor the Kelvin sign reads as
s/k in file names or in the registry's table of endings, so the caution
word's plain case-insensitive comparison is sound.

### The machine the paperclip waits for

A line from before this feature shows as its raw text on an older Deeparzak.
So while a machine of the account seen within the 24 h the server keeps a
line for it runs a **known** version from before `CHAT_FILES_SINCE`
(**0.18.0** — this release), the paperclip waits, and the pane says which
machine. Three machines are never waited for: this one; a machine on this
machine's own version (a build numbered below the floor does not shut its
own paperclip on the account); and a machine whose version is not known —
the server is told a version only while it keeps the update fields, and
unknown is not older.

## What was deliberately not added

- The 30 KB line (a core change; the owner: "24k is fine").
- Reactions, and everything else of Only Humans' chat ("the rest we can see
  later").
- Certificates, a default-deny ending list, or any block on saving: the
  caution word is a label only.
- A gathered "Deeparzak folder" in Documents: small files go to Downloads,
  large ones through the Commander, as the owner ruled.

## Verification

- Gates on the released tree (2026-12-22): window typecheck and ESLint
  clean, **368 tests in 21 files**; Rust fmt and clippy `-D warnings` clean,
  **`cargo test --release --workspace` 648 passed / 0 failed** across 19
  binaries.
- Two independent review rounds (correctness and security, Read/Grep only,
  the diff staged outside the repo); every material finding fixed and pinned
  by tests. The material ones: the WebP lossless size was read two bits off
  (verified against the WebP lossless specification and libwebp's
  `format_constants.h`, fixed with hand-computed byte fixtures); the JPEG
  walk now stops where libjpeg would part company with it (a stuffed zero, a
  second start of image, the scan, the end); an extended WebP reports the
  larger of its canvas and the picture in it, a side at a time; unknown
  versions do not block the paperclip; Save runs off the main thread; the
  name rule shown is the name rule saved.
- Not verified anywhere (no signed-in app, no second machine in the
  session): the native picker and paste, real canvas/WebP encoding in
  WebView2, the emoji popover's look, a real file between two machines, what
  an older machine actually shows, libwebp's canvas-vs-frame behaviour in
  the real engine (spec-read; the reader takes the larger side, safe either
  way), and an elevated process saving to the administrator's Downloads.
  The owner took the two-machine test for themselves ("i will do this
  later").

## Release record — 0.18.0

(To be written when the release is live.)
