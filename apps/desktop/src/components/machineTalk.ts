/** What a machine's page shows under its header (ADR-019, step 3).
 *
 * A direct message to a machine is a talk with that machine's agent. Its
 * agent box is on its page whenever this machine's room chat is up: the
 * message travels as a direct message between the two chat nodes, and the
 * machine's assistant executes it there and answers here. Until the room
 * chat is up the page says so in one line. (ADR-020: there is no screen
 * session any more, and every row is a machine of the account — so there is
 * nothing else a machine's page can carry.) */

export type MachineTalk =
  /** The agent box — a direct message over the room's chat. */
  | { kind: "agent" }
  /** The machine's talk waits for this machine's room chat. */
  | { kind: "waiting" };

export function machineTalk(input: {
  /** This machine's room chat is up (hosting or connected). */
  roomChatUp: boolean;
}): MachineTalk {
  return input.roomChatUp ? { kind: "agent" } : { kind: "waiting" };
}

/** The one line while the talk waits. */
export const TALK_WAITING = "answers once this room's chat is up.";
