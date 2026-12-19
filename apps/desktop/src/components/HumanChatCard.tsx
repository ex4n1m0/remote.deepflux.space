/** Human-chat rail card (ADR-013 D4/P3, ADR-020): the humans-only E2E chat
 * of the account — its entry in the machine rail. The chat is the account's
 * own room and starts by itself with the sign-in, so there is nothing to
 * join: the card shows the chat's status (+ epoch once it is up) and an
 * Open verb for the center pane's conversation. A separate user surface
 * from the machine list above it — no agent tool reads or posts into rooms
 * (D4). */

import type { HumanRoomState } from "../types";

export function HumanChatCard({
  room,
  active,
  onOpen,
}: {
  room: HumanRoomState | null;
  /** The center pane is currently showing this chat's conversation. */
  active: boolean;
  onOpen: () => void;
}) {
  const joined = !!room?.joined;
  // "idle" is the state before the sign-in's join arrives: the chat is
  // then starting, which is what the person should read.
  const status = room && room.status !== "idle" ? room.status : "connecting";
  return (
    <div className={`rail-this rail-human${active ? " active" : ""}`}>
      <div className="rail-head">
        <span>Human chat</span>
        <span className={`dot ${joined ? "on" : "off"}`} aria-hidden="true" />
      </div>
      <span className="chip chip-neutral" role="status">
        {status}
      </span>{" "}
      {joined ? (
        <>
          <span className="chip chip-neutral human-epoch" title="Current key epoch">
            epoch {room?.epoch ?? 0}
          </span>
          <p className="hint">
            encrypted · {room?.peers.length ?? 0} member
            {(room?.peers.length ?? 0) === 1 ? "" : "s"}
          </p>
        </>
      ) : null}
      <button type="button" className="primary small" onClick={onOpen}>
        {active ? "Viewing chat" : "Open chat"}
      </button>
    </div>
  );
}
