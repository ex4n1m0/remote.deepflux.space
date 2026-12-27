/** The private chat with the person at one machine (the owner's design of
 * 2026-12-26): the center pane of a machine's view, under its head.
 * Text and emoji only — the file path is the room chat's (chatShare is
 * group-chat-built); an emoji is text, so it needs nothing more. Delivery
 * is live: the line goes once both machines' chats are up, and one that
 * cannot land is closed in the conversation by the honest "was not sent"
 * line — nothing is queued for later, and no badge counts what arrived
 * while the pane was away.
 *
 * The conversation is the machine's existing one (useChat): the person's
 * lines live beside the agent's in one history, and each pane shows its
 * own — this one the persons' ("user", "peer-user"), the machine's Arzak
 * pane the agents'. An agent tool reads or posts none of it (the wall
 * the room chat has, pinned on the Rust side).
 *
 * Like the room pane (HumanRoomConversation), the pane keeps its shape
 * while the chat cannot carry a line: the history stays, the composer
 * closes, and one line says what it waits for.
 *
 * 0.21.0 (the owner, 2026-12-26: every chat window has a Clear and a
 * Stop): the head carries both. Clear empties THIS pane's view, as the
 * group chat's does — the stored history is untouched, a line that arrives
 * afterwards shows, and the agent's pane beside it keeps its own lines
 * (the memory is the thread's, kept by machine: useChat). Stop ends the
 * task this window handed that machine: the thread the two panes share
 * (useChat), so it can be pressed while their agent's answer is awaited;
 * taken, it says it is stopping until the thread moves — or STOP_REACH_MS
 * passes, and then one line says that machine did not answer; refused, it
 * says the backend's sentence and never says it is stopping.
 *
 * 2026-12-27 (the website client): the same pane is the private chat with a
 * BROWSER of the account — the owner on the website, its tile picked in the
 * rail (`website`). It is titled by the browser's label, "‹name› · website",
 * as its tile and its head are; and it carries no Stop, for a browser runs
 * no asks: this window hands it no task to end. */

import { useCallback, useEffect, useRef, useState } from "react";
import type { ChatBinding } from "../hooks/useChat";
import { waitingForAnswer } from "./AgentChat";
import { Icon } from "./Icon";
import { EmojiPicker } from "./EmojiPicker";
import { rememberRecent } from "./chatEmoji";

/** Lines that belong to the private chat: yours ("user"), theirs
 *  ("peer-user"), and the line that closes one of yours that never went
 *  out ("human-unsent"). The agent's traffic has its own pane. */
const PERSON_SENDERS = new Set(["user", "peer-user", "human-unsent"]);

/** Who a line of the pane is from: you, the person at that machine, or —
 *  on the line that closes one of yours — nobody, it never went. */
export function privateLineWho(sender: string, name: string | null): string {
  switch (sender) {
    case "user":
      return "you";
    case "human-unsent":
      return "not sent";
    default:
      return name ?? "them";
  }
}

export function PrivateChat({
  name,
  website,
  chat,
  roomChatUp,
}: {
  /** The machine's name — the person at it is who the lines are with. */
  name: string | null;
  /** 2026-12-27 (the website client): the one the lines are with is the
   *  owner at the WEBSITE — a browser of the account. `name` is then the
   *  browser's label as the rail shows it, "‹name› · website", and the pane
   *  is titled by it (not "the person at …"); it carries no Stop, for a
   *  browser runs no asks. */
  website?: boolean;
  chat: ChatBinding;
  /** This machine's room chat is up: only then can a line go (live
   *  delivery — the pane says so while it cannot). */
  roomChatUp: boolean;
}) {
  const [draft, setDraft] = useState("");
  const [error, setError] = useState<string | null>(null);
  const logRef = useRef<HTMLDivElement | null>(null);
  const inputRef = useRef<HTMLInputElement | null>(null);
  const emojiRef = useRef<HTMLButtonElement | null>(null);
  // The emoji panel and the glyphs picked last — this session only,
  // nothing on disk (as Only Humans keeps them).
  const [emojiOpen, setEmojiOpen] = useState(false);
  const [recents, setRecents] = useState<string[]>([]);
  // The website view: where the one the lines are with is, in the sentences
  // that say "the person at …" — the place, not the label.
  const at = website ? "the website" : name;

  const lines = chat.lines.filter(
    (line) => PERSON_SENDERS.has(line.sender) && !chat.cleared.has(line.id),
  );

  // 0.21.0: the Stop is the thread's — the one the agent's pane shows the
  // ask of — so it waits for their answer with it.
  const waiting = waitingForAnswer(chat.lines);
  const stopping = chat.stopState === "stopping" && waiting;
  const stopLost = chat.stopLost && waiting;
  const stop = async () => {
    setError(null);
    try {
      await chat.stop();
    } catch (err) {
      // Refused (that machine runs nothing of ours, is on a Deeparzak from
      // before stops…): its sentence is said here, as a line that did not
      // go is — and nothing says it is stopping.
      setError(err instanceof Error ? err.message : String(err));
    }
  };

  useEffect(() => {
    logRef.current?.scrollTo?.({ top: logRef.current.scrollHeight });
  }, [chat.lines.length]);

  // The emoji panel has no business open on a chat that cannot send: it
  // goes with the composer when the room chat drops.
  useEffect(() => {
    if (!roomChatUp) setEmojiOpen(false);
  }, [roomChatUp]);

  const submit = async () => {
    const text = draft.trim();
    if (!text || !roomChatUp || chat.sending) return;
    setDraft("");
    setError(null);
    try {
      await chat.send(text, false);
    } catch (err) {
      // Not sent (this machine's chat is not up, that machine's person is
      // not in the room's chat…): said here, and the words come back. The
      // honest "was not sent" line, when Rust keeps one for a line that
      // waited and never went, arrives on its own.
      setError(err instanceof Error ? err.message : String(err));
      setDraft((current) => current || text);
    }
  };

  /** A glyph where the caret is — Only Humans' own way, on the field
   *  itself, so it lands right whether or not the field has the focus. */
  const insertEmoji = (glyph: string) => {
    if (!roomChatUp) return;
    const input = inputRef.current;
    if (!input) return;
    const at = input.selectionStart ?? input.value.length;
    input.setRangeText(glyph, at, input.selectionEnd ?? at, "end");
    setDraft(input.value);
    setRecents((prev) => rememberRecent(prev, glyph));
  };
  const closeEmoji = useCallback(() => setEmojiOpen(false), []);

  return (
    <div
      className="conversation private-conversation"
      aria-label={`Private chat with ${name ?? "that machine"}`}
    >
      <header className="agent-box-head">
        <span className="agent-box-title" title="Person to person, end to end — it wakes no agent">
          <Icon name="users" />
          {website ? (name ?? "website") : name ? `the person at ${name}` : "the person at that machine"}
        </span>
        <div className="row">
          <button
            type="button"
            className="ghost small"
            onClick={() => chat.clearView(lines)}
            disabled={lines.length === 0}
            title="Clear the messages shown in this pane — new ones still arrive"
          >
            Clear
          </button>
          {/* No Stop in the website view: a browser runs no asks, so this
              window hands it no task to end. */}
          {website ? null : (
            <button
              type="button"
              className="ghost small"
              onClick={() => void stop()}
              disabled={!waiting || chat.stopState !== "idle"}
              title="Stop the task given to their agent"
            >
              {stopping ? "stopping…" : "Stop"}
            </button>
          )}
        </div>
      </header>
      <div className="conversation-log" ref={logRef}>
        {/* While this machine's room chat cannot carry the line, the one
            who waits for it is said in the PERSON's words (the agent's
            own waiting line stays in its pane) — the history stays under
            it, and the say-hello line waits for a chat that can carry
            one. */}
        {!roomChatUp ? (
          <p className="muted" role="status">
            {`${at ? `The person at ${at}` : "That machine"} is reachable once this room's chat is up — it starts by itself.`}
          </p>
        ) : null}
        {lines.length === 0 && roomChatUp ? (
          <p className="muted">
            {at ? `Nothing yet — say hello to the person at ${at}.` : "Nothing yet — say hello."}
          </p>
        ) : (
          lines.map((line) => (
            <div
              key={line.id}
              className={`chat-msg ${
                line.sender.startsWith("peer") ? "incoming" : "outgoing"
              }${line.sender === "human-unsent" ? " unsent" : ""}`}
            >
              <span className="chat-who">{privateLineWho(line.sender, name)}</span>
              {line.body}
            </div>
          ))
        )}
      </div>
      <div className="conversation-compose">
        <input
          ref={inputRef}
          value={draft}
          placeholder={roomChatUp ? `message ${name ?? "them"}…` : "the chat is connecting…"}
          disabled={!roomChatUp}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void submit();
            }
          }}
          aria-label="Private message"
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
          disabled={!roomChatUp}
          onMouseDown={(e) => e.preventDefault()}
          onClick={() => setEmojiOpen((open) => !open)}
        >
          <Icon name="smile" />
        </button>
        <button
          type="button"
          className="primary"
          disabled={!draft.trim() || !roomChatUp || chat.sending}
          onClick={() => void submit()}
        >
          <Icon name="send" />
          Send
        </button>
      </div>
      {/* A stop the backend took that that machine never answered: the word
          "stopping…" went by itself (useChat), and one line says so — until
          the thread moves. (Never in the website view: no stop went.) */}
      {!website && stopLost ? (
        <p className="hint" role="status">
          {`${name ?? "That machine"} did not answer the stop.`}
        </p>
      ) : null}
      {error ? (
        <p className="hint form-error" role="alert">
          {error}
        </p>
      ) : null}
      {emojiOpen ? (
        <EmojiPicker recents={recents} anchor={emojiRef} onPick={insertEmoji} onClose={closeEmoji} />
      ) : null}
    </div>
  );
}
