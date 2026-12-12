/** What a machine's page shows under its header (ADR-019, step 3).
 *
 * A direct message to a machine is a talk with that machine's agent. For a
 * machine of THIS room (a row of the account's room-scoped list) the agent
 * box is on its page whenever this machine's room chat is up — no screen
 * session needed: the message travels as a direct message between the two
 * chat nodes, and the machine's assistant executes it there and answers
 * here. Until the room chat is up the page says so in one line. Any other
 * machine's assistant is reachable only while a live screen session with it
 * exists (the session's own channel); out of a session its page keeps the
 * human conversation, which for a paired machine is the signaling one. */

export type MachineTalk =
  /** The agent box — over a live session, or over the room's chat. */
  | { kind: "agent"; over: "session" | "room" }
  /** A machine of the room whose talk waits for this machine's room chat. */
  | { kind: "waiting" }
  /** The human conversation of a machine that is not of this room. */
  | { kind: "conversation" };

export function machineTalk(input: {
  /** The machine is in this machine's room — the account's room-scoped
   * list — paired or not. (Paired rows used to pass as "not of the room"
   * and lost the box: found by review.) */
  inRoom: boolean | undefined;
  /** A live screen session with that machine, either side. */
  sessionLive: boolean;
  /** This machine's room chat is up (hosting or connected). */
  roomChatUp: boolean;
}): MachineTalk {
  if (input.sessionLive) return { kind: "agent", over: "session" };
  if (!input.inRoom) return { kind: "conversation" };
  if (input.roomChatUp) return { kind: "agent", over: "room" };
  return { kind: "waiting" };
}

/** The one line while the talk waits. */
export const TALK_WAITING = "answers once this room's chat is up.";
