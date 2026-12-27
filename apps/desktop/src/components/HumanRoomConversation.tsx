/** Human-room conversation pane (ADR-013 D4/P3): the center column's
 * humans-only E2E chat. Reuses the machine Conversation styling (the
 * `.conversation` / `.chat-msg` / `.conversation-compose` tokens) but is a
 * SEPARATE surface — room messages never mix with machine chat, and no agent
 * tool reads or posts here (D4). The key epoch is tracked in the state (it
 * keys the lines) and bumps on a rotation; only the host can rotate — and
 * since the owner's design of 2026-12-19 neither it nor the node's stage
 * word ("founding", "hosting") is shown: a person reading them learns
 * nothing. Nor is a member count (their review the same day): it counted
 * the chat layer's peers, which read "3 members" for an account with one
 * machine. ADR-020: the chat is the account's own room, started by the
 * sign-in — there is no word to type, no other room to move to, and
 * nothing to leave (it ends with the account). A chat node that could not
 * start on this machine says so in one sentence, with the node's reason as
 * the smaller line under it; so does a server without the chat hub, at
 * once; and a chat that stays not ready for another reason says so once
 * the wait is long (ADR-019).
 *
 * Small files and emoji (2026-12-22, the owner: "we can just bring the
 * small file sharing and emojis"): a file up to `FILE_LIMIT` rides ONE
 * ordinary sealed line, in Only Humans' own shape (chatShare.ts), and a
 * picture is shrunk to fit on this machine first (chatImage.ts). A person
 * on an older Deeparzak would see that line as its raw text, so the
 * paperclip waits for a machine of the account that is behind. A received
 * file is saved to Downloads on its Save — and only saved: nothing opens
 * by itself, because this app runs with the machine's full rights. An
 * emoji is text, so it needs nothing from the protocol. */

import { useCallback, useEffect, useRef, useState, type ClipboardEvent } from "react";
import type { AssistantBinding } from "../hooks/useAssistant";
import type { HumanRoomsBinding } from "../hooks/useHumanRooms";
import { Icon } from "./Icon";
import { EmojiPicker } from "./EmojiPicker";
import { rememberRecent } from "./chatEmoji";
import { shrinkImage } from "./chatImage";
import {
  CHAT_BODY_MAX_BYTES,
  FILE_BUDGET_BYTES,
  blobToBase64,
  fileCaution,
  fileLine,
  imageLine,
  isShrunkImage,
  parseChatBody,
  utf8Length,
  type ChatBody,
  type FileBody,
} from "./chatShare";
import { formatBytes } from "./commanderFormat";
import type { HumanRoomMessage } from "../types";

/** The one sentence for `status: "failed"` — the chat node could not be
 * STARTED on this machine (ADR-019) — the room itself stands, the machines
 * are grouped by the account. */
const ROOM_CHAT_FAILED = "Room chat couldn't start on this machine.";

/** The one sentence for `status: "unavailable"` (ADR-019): the account server
 * has no chat hub. The Rust side finds that out before it would start a node
 * and says so at once — the room itself stands. */
const ROOM_CHAT_UNAVAILABLE = "Room chat is not available on this server yet.";

/** The smaller line under it: the Rust side looks at the server again on its
 * own (`HUB_RECHECK`, ten minutes). */
const ROOM_CHAT_UNAVAILABLE_HINT =
  "The app looks again on its own; your machines are still grouped by your account.";

/** The one sentence for `status: "deferred"` (ADR-019): the account
 * server takes at most ten room moves per machine an hour and left this
 * one for later; the chat starts by itself once it is taken. True for a
 * first entry too — where the machine was is then no room. */
const ROOM_CHAT_DEFERRED =
  "The account server takes this room change a little later — room changes are limited to ten an hour. The chat starts by itself once it is taken; until then this machine stays where it was (its previous room, or none).";

/** How long a joined room may stay not ready before the pane says so: a new
 * room takes about a minute to found even on a working server, and a join
 * that does not finish for another reason is never reported as a failure.
 * (A server without the chat hub is not this — it says so at once.) 0.22.0:
 * two and a half minutes, because a newcomer's Join is refused until each
 * host has read the account's list again, and that list is read every
 * sixty seconds. */
const ROOM_SLOW_MS = 150_000;

/** The one extra sentence for a room still not ready after `ROOM_SLOW_MS`
 * (ADR-019): the room itself stands, the machines are grouped by the
 * account. */
const ROOM_CHAT_SLOW =
  "Still not connected. A new room takes about a minute; if this stays, the chat service is not answering — your machines are still grouped by your account.";

/** The one sentence while the account's chat has not started yet (ADR-020):
 * the first moment after a sign-in, before the node's first state. */
const CHAT_STARTING =
  "Your account's chat is starting — people signed in to the same account talk here, end to end.";

/** The smaller line under a failure (ADR-020): nobody can join by hand, so
 * the node thread starts the chat again by itself (soon, then further out). */
const CHAT_RETRY_HINT = "The app tries again by itself.";

/** The most a shared file may hold, in the words the Commander and the
 *  machine's own folders say sizes in: the paperclip says it before a
 *  pick, the pane after one that is too big. Anything larger is the
 *  Commander's. */
const FILE_LIMIT = formatBytes(FILE_BUDGET_BYTES);
const TOO_BIG = `Too big for the chat (the most is ${FILE_LIMIT}) — send it with the Commander.`;
const FILE_EMPTY = "That file is empty — there is nothing to send.";
const PICTURE_AS_FILE = "That picture goes as a file — this window could not shrink it.";
const ONE_AT_A_TIME = "One file at a time — the first is still going.";
const ONE_PASTED = "Files go one at a time — only the first one was taken.";
const NOT_SENT = "It could not be sent.";

/** How long the pane's own sentence about a file stays, then goes by
 *  itself — nothing to dismiss. */
const NOTICE_MS = 6_000;

/** How many lines the pane keeps read (see `lineOf` in the pane). */
const LINES_READ_MAX = 1_000;

/** What became of a shared file's Save — the pane's memory of it, kept by
 *  the line, so it follows the file and not its place in the list. */
type Save = { state: "saving" } | { state: "saved"; path: string } | { state: "failed"; why: string };

/** A file inside a line: its name as it will be saved (what a line shows
 *  is what its file is called — `safeFileName`), its caption, its size as
 *  the Commander says it, one word when opening the saved file would run a
 *  program or a web page, and Save — which writes it to Downloads and
 *  does nothing more. A file this machine sent itself has no Save: it is
 *  already here. */
function SharedFile({
  file,
  save,
  onSave,
}: {
  file: FileBody;
  save: Save | undefined;
  onSave: (() => void) | null;
}) {
  const caution = fileCaution(file.name, file.mime);
  return (
    <span className="chat-file">
      <span className="chat-file-name">
        <Icon name="file" size={14} /> {file.name}
      </span>
      <span className="chat-file-meta">
        {formatBytes(file.size)}
        {caution ? ` · ${caution}` : ""}
      </span>
      {file.text ? <span className="chat-file-text">{file.text}</span> : null}
      {onSave ? (
        <button
          type="button"
          className="ghost small"
          onClick={onSave}
          disabled={save?.state === "saving" || save?.state === "saved"}
          title={save?.state === "saved" ? save.path : "Save to Downloads"}
        >
          {save?.state === "saving" ? "Saving…" : save?.state === "saved" ? "Saved" : "Save"}
        </button>
      ) : null}
      {/* The whole path, said: Downloads may be another Windows account's
          folder when the app was started with its administrator's
          credentials, and the person should see where the file went. */}
      {save?.state === "saved" ? (
        <span className="chat-file-meta chat-file-saved">{`Saved to ${save.path}`}</span>
      ) : save?.state === "failed" ? (
        <span className="chat-file-meta" role="status">
          {save.why}
        </span>
      ) : null}
    </span>
  );
}

/** What a failure said: a Tauri command's error is its text, and anything
 *  else that carries a message (a file that could not be read) says that. */
const reason = (err: unknown): string => {
  const said = typeof err === "string" ? err : err instanceof Error ? err.message : "";
  return said.trim();
};

/** Short, readable label for a peer id (the room's member names ride the
 * state's peers list; a bare id is the fallback). */
function peerLabel(peer: string, names: Map<string, string>): string {
  const name = names.get(peer);
  if (name && name.trim()) return name;
  return `${peer.slice(0, 8)}…`;
}

export function HumanRoomConversation({
  rooms,
  assistant,
  onClose,
  filesBlockedBy = null,
}: {
  rooms: HumanRoomsBinding;
  /** 0.21.0 (the owner, 2026-12-26: every chat window has a Stop): THIS
   *  machine's Arzak — the head's Stop ends its running turn, the same
   *  press its own pane's is. */
  assistant: AssistantBinding;
  onClose: () => void;
  /** A machine of the account seen lately whose Deeparzak is from before
   *  file lines: it would show a shared file as its raw text, so the
   *  paperclip waits for its update. Null when no machine is. */
  filesBlockedBy?: string | null;
}) {
  const [draft, setDraft] = useState("");
  const logRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const fileInputRef = useRef<HTMLInputElement | null>(null);
  const emojiRef = useRef<HTMLButtonElement | null>(null);
  // The emoji panel and the glyphs picked last — this session only,
  // nothing on disk (as Only Humans keeps them).
  const [emojiOpen, setEmojiOpen] = useState(false);
  const [recents, setRecents] = useState<string[]>([]);
  // The pane's own sentence about a file, and the timer that clears it.
  const [notice, setNotice] = useState<string | null>(null);
  const noticeTimer = useRef<number | null>(null);
  // A file is being read or shrunk: one at a time. The fact is kept in a
  // ref as well as the state, so a second pick in the same moment is
  // turned away before any render could tell the button to wait.
  const [busy, setBusy] = useState(false);
  const busyRef = useRef(false);
  const [saves, setSaves] = useState<Map<string, Save>>(new Map());
  const state = rooms.state;
  const joined = !!state?.joined;
  // Ready to send once the node has reported the room (RoomReady): before
  // that the node is still searching/joining and would refuse a send.
  const ready = joined && !!state?.room;
  // ADR-019: the chat node could not be STARTED on this machine (a data-dir
  // or listen failure) — never a missing server hub, which is `unavailable`.
  // Keyed on the status alone: the Rust side sends the failure with
  // `joined: false`, but the machine IS in its account's room, so the
  // starting line would be the wrong one.
  const failed = state?.status === "failed";
  // ADR-019: the account server has no chat hub. The Rust side finds that
  // out before it would start a node, says so at once, and looks again on
  // its own. Keyed on the status alone, like `failed`.
  const unavailable = state?.status === "unavailable";
  // ADR-019: the account server left this room move for later (ten an
  // hour); no node runs until it is taken. Keyed on the status alone.
  const deferred = state?.status === "deferred";
  // Joined, the node has not reported the room yet, and nothing is known to
  // be wrong: the wait the slow sentence is about.
  const waiting = joined && !ready && !failed && !unavailable && !deferred;
  const room = state?.room;
  const roomId = state?.room_id;
  const names = new Map((state?.peers ?? []).map((p) => [p.peer, p.name]));

  // Each line is read once, when it arrives — a file's line is a few
  // kilobytes of JSON and base64, and the pane draws again on every
  // keystroke — kept by the line itself, which does not change, and gone
  // with the pane. Past `LINES_READ_MAX`, the lines no longer shown are
  // let go (the tail keeps half that many).
  const read = useRef(new Map<HumanRoomMessage, ChatBody>());
  const lineOf = (m: HumanRoomMessage): ChatBody => {
    let line = read.current.get(m);
    if (line === undefined) {
      if (read.current.size > LINES_READ_MAX) {
        const shown = new Set(rooms.messages);
        for (const seen of read.current.keys()) if (!shown.has(seen)) read.current.delete(seen);
      }
      line = parseChatBody(m.body);
      read.current.set(m, line);
    }
    return line;
  };

  // A Clear empties what became of the saves with the lines.
  useEffect(() => {
    if (rooms.messages.length === 0) setSaves(new Map());
  }, [rooms.messages.length]);

  // The emoji panel has no business open on a chat that cannot send: it
  // goes with the composer when the room drops.
  useEffect(() => {
    if (!ready) setEmojiOpen(false);
  }, [ready]);

  useEffect(() => {
    logRef.current?.scrollTo?.({ top: logRef.current.scrollHeight });
  }, [rooms.messages.length]);

  // The slow sentence belongs to ONE wait: `waitKey` names it, and the
  // sentence shows only while the wait it fired for is still the current
  // one — so a new wait starts without it, not even for the frame before an
  // effect would run. The key: `room` goes back to null on a re-join, and
  // `room_id` (the account's room) is the one sign of a join that arrives
  // while `room` is still null. A status change alone is the same wait.
  const waitKey = waiting ? `${room ?? "-"}|${roomId ?? "-"}` : null;
  const [slowFor, setSlowFor] = useState<string | null>(null);
  useEffect(() => {
    if (waitKey === null) {
      // Not waiting: the next wait starts with no sentence, even one under
      // the same key (out of the room, then the same word again).
      setSlowFor(null);
      return;
    }
    const timer = setTimeout(() => setSlowFor(waitKey), ROOM_SLOW_MS);
    return () => clearTimeout(timer);
  }, [waitKey]);
  const slow = waiting && slowFor === waitKey;

  /** The pane's own sentence, for a moment. */
  const say = (sentence: string) => {
    setNotice(sentence);
    if (noticeTimer.current !== null) window.clearTimeout(noticeTimer.current);
    noticeTimer.current = window.setTimeout(() => setNotice(null), NOTICE_MS);
  };
  useEffect(
    () => () => {
      if (noticeTimer.current !== null) window.clearTimeout(noticeTimer.current);
    },
    [],
  );

  const submit = async () => {
    const text = draft.trim();
    if (!text || !ready) return;
    setDraft("");
    try {
      await rooms.send(text);
    } catch (err) {
      // Rust refuses a line too large for the chat's mailbox — sealed and
      // sent, it would be retried forever and never arrive. Say so, and
      // keep the words.
      setDraft((now) => now || text);
      say([NOT_SENT, reason(err)].filter(Boolean).join(" "));
    }
  };

  /** A file goes out as one line: a picture shrunk to fit, anything else
   *  as it is if it fits. Rust holds the second size check, before
   *  anything is sealed; this is the first. */
  const sharePicked = async (file: File) => {
    if (busyRef.current || !ready) return;
    // The paperclip is shut while a machine is behind; a paste is the
    // other door in, and it is told the same thing.
    if (filesBlockedBy !== null) {
      say(`Update ${filesBlockedBy} from its page first — then files can be shared.`);
      return;
    }
    if (file.size === 0) {
      say(FILE_EMPTY);
      return;
    }
    busyRef.current = true;
    setBusy(true);
    try {
      let body: string | null = null;
      if (isShrunkImage(file)) {
        const image = await shrinkImage(file);
        if (image) body = imageLine(image);
      }
      if (body === null) {
        // No picture came of it — not one by type, or none this window
        // could make: its bytes go as a file, if they fit.
        if (file.size > FILE_BUDGET_BYTES) {
          say(TOO_BIG);
          return;
        }
        if (isShrunkImage(file)) say(PICTURE_AS_FILE);
        body = fileLine({
          data: await blobToBase64(file),
          name: file.name,
          mime: file.type,
          size: file.size,
        });
      }
      if (utf8Length(body) > CHAT_BODY_MAX_BYTES) {
        say(TOO_BIG);
        return;
      }
      await rooms.send(body);
    } catch (err) {
      say([NOT_SENT, reason(err)].filter(Boolean).join(" "));
    } finally {
      busyRef.current = false;
      setBusy(false);
    }
  };

  /** A pasted picture or file is shared; pasted words are words. */
  const onPaste = (event: ClipboardEvent<HTMLInputElement>) => {
    const files = event.clipboardData.files;
    const file = files[0];
    if (!file) return;
    event.preventDefault();
    if (files.length > 1) say(ONE_PASTED);
    // Said, not swallowed: the first is still going.
    if (busyRef.current) say(ONE_AT_A_TIME);
    else void sharePicked(file);
  };

  /** A glyph where the caret is — Only Humans' own way, on the field
   *  itself, so it lands right whether or not the field has the focus. */
  const insertEmoji = (glyph: string) => {
    if (!ready) return;
    const input = inputRef.current;
    if (!input) return;
    const at = input.selectionStart ?? input.value.length;
    input.setRangeText(glyph, at, input.selectionEnd ?? at, "end");
    setDraft(input.value);
    setRecents((prev) => rememberRecent(prev, glyph));
  };
  const closeEmoji = useCallback(() => setEmojiOpen(false), []);

  /** The Save of a shared file. Once it is saved there is no second press:
   *  the file is in Downloads (the whole path is on the word). */
  const save = async (key: string, file: FileBody) => {
    setSaves((prev) => new Map(prev).set(key, { state: "saving" }));
    try {
      const path = await rooms.saveFile(file.name, file.data);
      setSaves((prev) => new Map(prev).set(key, { state: "saved", path }));
    } catch (err) {
      const why = reason(err) || "It could not be saved.";
      setSaves((prev) => new Map(prev).set(key, { state: "failed", why }));
    }
  };

  const shareTitle = !ready
    ? "The chat is connecting…"
    : filesBlockedBy !== null
      ? `Update ${filesBlockedBy} from its page first — its Deeparzak cannot show files yet`
      : `Share a file or a picture — up to ${FILE_LIMIT}; a picture is shrunk to fit`;

  const lastLog = rooms.logs.length > 0 ? rooms.logs[rooms.logs.length - 1] : null;

  return (
    <div className="conversation human-conversation">
      <div className="human-room-head">
        <div className="human-room-title">
          <h2>Only Humans Chat</h2>
        </div>
        {/* The header's verbs: the host's key rotation, Clear for the
            lines this window shows (2026-12-20, the owner — the view only;
            the room and its history on each machine are untouched), Stop
            for this machine's own Arzak (0.21.0 — while it works, as on its
            pane), and Close (the chat ends with the account — ADR-020:
            nothing to leave). */}
        <div className="row">
          {state?.we_are_host ? (
            <button
              type="button"
              className="ghost small"
              onClick={rooms.rotate}
              disabled={!ready}
              title="Rotate the room key — everyone re-keys to a new epoch; only the host can do this"
            >
              Rotate key
            </button>
          ) : null}
          <button
            type="button"
            className="ghost small"
            onClick={rooms.clearMessages}
            disabled={rooms.messages.length === 0}
            title="Clear the messages shown in this window — new ones still arrive"
          >
            Clear
          </button>
          <button
            type="button"
            className="ghost small"
            onClick={() => void assistant.stop()}
            disabled={!assistant.busy || assistant.stopping}
            title="Stop Arzak's work"
          >
            {assistant.stopping ? "stopping…" : "Stop"}
          </button>
          <button type="button" className="ghost small" onClick={onClose} aria-label="Close Only Humans Chat">
            Close
          </button>
        </div>
      </div>

      <div className="conversation-log" ref={logRef}>
        {failed ? (
          <p className="muted">{ROOM_CHAT_FAILED}</p>
        ) : unavailable ? (
          <p className="muted">{ROOM_CHAT_UNAVAILABLE}</p>
        ) : deferred ? (
          <p className="muted">{ROOM_CHAT_DEFERRED}</p>
        ) : !joined ? (
          <p className="muted">{CHAT_STARTING}</p>
        ) : rooms.messages.length === 0 ? (
          <p className="muted">
            No messages yet. Say hello — everything here is end-to-end
            encrypted between the people in the room.
          </p>
        ) : (
          rooms.messages.map((m, i) => {
            const line = lineOf(m);
            // Read once: a file's key is its line (the memory of its Save
            // follows the file, not its place in the list).
            const key = line.kind === "file" && !m.mine ? `${m.epoch}|${m.sender}|${m.body}` : "";
            return (
              <div
                key={`${m.epoch}-${m.sender}-${i}`}
                className={`chat-msg ${m.mine ? "outgoing" : "incoming"}`}
              >
                <span className="chat-who">
                  {m.mine ? "you" : peerLabel(m.sender, names)}
                  {m.via_site ? " · via site" : ""}
                </span>
                {line.kind === "img" ? (
                  <>
                    <img
                      className="chat-img"
                      src={line.src}
                      width={line.width}
                      height={line.height}
                      alt={line.text || "A shared picture"}
                    />
                    {line.text}
                  </>
                ) : line.kind === "file" ? (
                  <SharedFile
                    file={line}
                    save={saves.get(key)}
                    onSave={m.mine ? null : () => void save(key, line)}
                  />
                ) : (
                  m.body
                )}
              </div>
            );
          })
        )}
      </div>

      {/* The pane's own sentence about a file, over the node's lines. */}
      {notice ? (
        <p className="hint human-room-status" role="status">
          {notice}
        </p>
      ) : null}

      {/* A failed room's sentence sits in the log above; the node's reason
          stays here as the smaller line. A server without the chat hub has
          its own smaller line there — alone: the room is not in progress, so
          the progress line and the node's log stay out. */}
      {failed ? (
        <>
          <p className="hint human-room-status" role="status">
            {state?.error ?? "Couldn't start the room node."}
          </p>
          {/* ADR-020: nobody can join by hand — say that it is seen to. */}
          <p className="hint human-room-status">{CHAT_RETRY_HINT}</p>
        </>
      ) : unavailable ? (
        <p className="hint human-room-status" role="status">
          {ROOM_CHAT_UNAVAILABLE_HINT}
        </p>
      ) : /* a deferred move's sentence sits in the log; nothing else */ deferred ? null : joined &&
        !ready ? (
        /* One plain sentence while the node is still joining: its stage
         * word (searching, founding…) is on the tooltip, for diagnosis. */
        <p className="hint human-room-status" role="status" title={state?.status}>
          The chat is connecting… messages can be sent once it's ready.
        </p>
      ) : lastLog ? (
        <p className="hint human-room-status" role="status">
          {lastLog}
        </p>
      ) : null}
      {/* One extra sentence once the wait is long (ADR-019): the room
          itself stands, the machines are grouped by the account. */}
      {slow ? (
        <p className="hint human-room-status" role="status">
          {ROOM_CHAT_SLOW}
        </p>
      ) : null}

      <div className="conversation-compose">
        <input
          ref={inputRef}
          value={draft}
          placeholder={ready ? "message the room…" : "the chat is connecting…"}
          disabled={!ready}
          onChange={(e) => setDraft(e.target.value)}
          onPaste={onPaste}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void submit();
            }
          }}
          aria-label="Room message"
        />
        {/* The press must not take the caret out of the message, and the
            panel's own button is its toggle — not a press outside it. */}
        <button
          ref={emojiRef}
          type="button"
          className="ghost icon-btn"
          aria-label="Emoji"
          title="Emoji"
          aria-expanded={emojiOpen}
          disabled={!ready}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => setEmojiOpen((open) => !open)}
        >
          <Icon name="smile" />
        </button>
        <button
          type="button"
          className="ghost icon-btn"
          aria-label="Share a file"
          title={shareTitle}
          disabled={!ready || busy || filesBlockedBy !== null}
          onClick={() => fileInputRef.current?.click()}
        >
          <Icon name="paperclip" />
        </button>
        <button
          type="button"
          className="primary"
          disabled={!draft.trim() || !ready}
          onClick={() => void submit()}
        >
          Send
        </button>
      </div>
      {/* The picker's own field: opened only by the paperclip, never
          shown, and emptied after a pick so the same file can go again. */}
      <input
        ref={fileInputRef}
        type="file"
        hidden
        onChange={(e) => {
          const file = e.target.files?.[0];
          e.target.value = "";
          if (file) void sharePicked(file);
        }}
      />
      {emojiOpen ? (
        <EmojiPicker recents={recents} anchor={emojiRef} onPick={insertEmoji} onClose={closeEmoji} />
      ) : null}
    </div>
  );
}
