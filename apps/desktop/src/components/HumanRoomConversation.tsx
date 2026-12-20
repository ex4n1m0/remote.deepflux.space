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
 * the wait is long (ADR-019). */

import { useEffect, useRef, useState } from "react";
import type { HumanRoomsBinding } from "../hooks/useHumanRooms";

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
 * (A server without the chat hub is not this — it says so at once.) */
const ROOM_SLOW_MS = 90_000;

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

/** Short, readable label for a peer id (the room's member names ride the
 * state's peers list; a bare id is the fallback). */
function peerLabel(peer: string, names: Map<string, string>): string {
  const name = names.get(peer);
  if (name && name.trim()) return name;
  return `${peer.slice(0, 8)}…`;
}

export function HumanRoomConversation({
  rooms,
  onClose,
}: {
  rooms: HumanRoomsBinding;
  onClose: () => void;
}) {
  const [draft, setDraft] = useState("");
  const logRef = useRef<HTMLDivElement | null>(null);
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

  const submit = async () => {
    const text = draft.trim();
    if (!text || !ready) return;
    setDraft("");
    await rooms.send(text);
  };

  const lastLog = rooms.logs.length > 0 ? rooms.logs[rooms.logs.length - 1] : null;

  return (
    <div className="conversation human-conversation">
      <div className="human-room-head">
        <div className="human-room-title">
          <h2>Only Humans Chat</h2>
        </div>
        {/* The header's verbs: the host's key rotation, Clear for the
            lines this window shows (2026-12-20, the owner — the view only;
            the room and its history on each machine are untouched), and
            Close (the chat ends with the account — ADR-020: nothing to
            leave). */}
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
          rooms.messages.map((m, i) => (
            <div
              key={`${m.epoch}-${m.sender}-${i}`}
              className={`chat-msg ${m.mine ? "outgoing" : "incoming"}`}
            >
              <span className="chat-who">
                {m.mine ? "you" : peerLabel(m.sender, names)}
                {m.via_site ? " · via site" : ""}
              </span>
              {m.body}
            </div>
          ))
        )}
      </div>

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
          value={draft}
          placeholder={ready ? "message the room…" : "the chat is connecting…"}
          disabled={!ready}
          onChange={(e) => setDraft(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey) {
              e.preventDefault();
              void submit();
            }
          }}
          aria-label="Room message"
        />
        <button
          type="button"
          className="primary"
          disabled={!draft.trim() || !ready}
          onClick={() => void submit()}
        >
          Send
        </button>
      </div>
    </div>
  );
}
