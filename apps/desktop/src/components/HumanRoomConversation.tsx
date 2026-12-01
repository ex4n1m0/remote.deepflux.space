/** Human-room conversation pane (ADR-013 D4/P3): the center column's
 * humans-only E2E chat. Reuses the machine Conversation styling (the
 * `.conversation` / `.chat-msg` / `.conversation-compose` tokens) but is a
 * SEPARATE surface — room messages never mix with machine chat, and no agent
 * tool reads or posts here (D4). The epoch indicator shows the current key
 * epoch and bumps on a rotation; only the host can rotate. The header also
 * moves the machine to another room ("Change room word…") and asks before it
 * leaves. A room whose chat node could not start on this machine says so in
 * one sentence, with the node's reason as the smaller line under it; so does
 * a server without the chat hub, at once; and a room that stays not ready
 * for another reason says so once the wait is long (ADR-019). */

import { useEffect, useRef, useState } from "react";
import type { HumanRoomsBinding } from "../hooks/useHumanRooms";

/** The one sentence for `status: "failed"` — the chat node could not be
 * STARTED on this machine (ADR-019) — the room itself stands, the machines
 * are grouped by the word. */
const ROOM_CHAT_FAILED = "Room chat couldn't start on this machine.";

/** The one sentence for `status: "unavailable"` (ADR-019): the account server
 * has no chat hub. The Rust side finds that out before it would start a node
 * and says so at once — the room itself stands. */
const ROOM_CHAT_UNAVAILABLE = "Room chat is not available on this server yet.";

/** The smaller line under it: the Rust side looks at the server again on its
 * own (`HUB_RECHECK`, ten minutes). */
const ROOM_CHAT_UNAVAILABLE_HINT =
  "The app looks again on its own; your machines are still grouped by the word.";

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
 * (ADR-019): the room itself stands, the machines are grouped by the word. */
const ROOM_CHAT_SLOW =
  "Still not connected. A new room takes about a minute; if this stays, the chat service is not answering — your machines are still grouped by the word.";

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
  onChangeRoom,
}: {
  rooms: HumanRoomsBinding;
  onClose: () => void;
  /** Open the word modal: the typed word is saved in place of the current
   * one and the node re-joins — the machine moves to another room. */
  onChangeRoom: () => void;
}) {
  const [draft, setDraft] = useState("");
  const [confirmingLeave, setConfirmingLeave] = useState(false);
  const logRef = useRef<HTMLDivElement | null>(null);
  const state = rooms.state;
  const joined = !!state?.joined;
  // Ready to send once the node has reported the room (RoomReady): before
  // that the node is still searching/joining and would refuse a send.
  const ready = joined && !!state?.room;
  // ADR-019: the chat node could not be STARTED on this machine (a data-dir
  // or listen failure) — never a missing server hub, which is `unavailable`.
  // Keyed on the status alone: the Rust side sends the failure with
  // `joined: false`, but the word stays saved — the machine IS in a room, so
  // the not-in-a-room line would be the wrong one.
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

  // The Leave question never outlives the room: once the machine is not in
  // one, the header is back on its first step.
  useEffect(() => {
    if (joined) return;
    setConfirmingLeave(false);
  }, [joined]);

  // The slow sentence belongs to ONE wait: `waitKey` names it, and the
  // sentence shows only while the wait it fired for is still the current
  // one — so a new wait starts without it, not even for the frame before an
  // effect would run. The key: `room` goes back to null on a re-join, and
  // `room_id` (the saved word's room) is the one sign of a join that arrives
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
          <h2>Human chat</h2>
          <span className="chip chip-neutral human-epoch" title="Current key epoch — bumps when the host rotates the room key">
            epoch {state?.epoch ?? 0}
          </span>
          {joined ? (
            <span className="chip chip-neutral" role="status">
              {state?.status ?? "connecting"}
            </span>
          ) : null}
          {joined ? (
            <span className="muted small">
              {(state?.peers.length ?? 0)} member{(state?.peers.length ?? 0) === 1 ? "" : "s"}
            </span>
          ) : null}
        </div>
        {/* While the Leave question is up it is the whole of the header's
            verbs (ADR-019: the word is the only way back into a room), and
            Stay takes the focus — the safe side. */}
        <div className="row">
          {joined && confirmingLeave ? (
            <span
              className="human-room-leave-confirm"
              role="alertdialog"
              aria-label="Leave the room"
            >
              <span className="hint">Leave the room? You'll need the word to come back.</span>
              <button
                type="button"
                className="ghost small"
                autoFocus
                onClick={() => setConfirmingLeave(false)}
              >
                Stay
              </button>
              <button type="button" className="danger small" onClick={rooms.leave}>
                Leave
              </button>
            </span>
          ) : (
            <>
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
              {joined ? (
                <button
                  type="button"
                  className="ghost small"
                  onClick={onChangeRoom}
                  title="Move this machine to another room — the word you enter replaces the saved one"
                >
                  Change room word…
                </button>
              ) : null}
              {joined ? (
                <button
                  type="button"
                  className="danger small"
                  onClick={() => setConfirmingLeave(true)}
                >
                  Leave
                </button>
              ) : null}
              <button type="button" className="ghost small" onClick={onClose} aria-label="Close human chat">
                Close
              </button>
            </>
          )}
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
          <p className="muted">
            You're not in a room. Join one from the rail to chat
            end-to-end with other people.
          </p>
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
        <p className="hint human-room-status" role="status">
          {state?.error ?? "Couldn't start the room node."}
        </p>
      ) : unavailable ? (
        <p className="hint human-room-status" role="status">
          {ROOM_CHAT_UNAVAILABLE_HINT}
        </p>
      ) : /* a deferred move's sentence sits in the log; nothing else */ deferred ? null : joined &&
        !ready ? (
        <p className="hint human-room-status" role="status">
          {`Room is ${state?.status ?? "connecting"}… messages can be sent once it's ready.`}
        </p>
      ) : lastLog ? (
        <p className="hint human-room-status" role="status">
          {lastLog}
        </p>
      ) : null}
      {/* One extra sentence once the wait is long (ADR-019): the room
          itself stands, the machines are grouped by the word. */}
      {slow ? (
        <p className="hint human-room-status" role="status">
          {ROOM_CHAT_SLOW}
        </p>
      ) : null}

      <div className="conversation-compose">
        <input
          value={draft}
          placeholder={ready ? "message the room…" : "join a room first"}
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
