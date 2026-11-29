/** The room-word rule (ADR-013 D4/P3): pure, no transport. The two places a
 * word is typed — the room gate (ADR-019) and the rail's join modal — both
 * go through it, so they agree on what a word is and what reaches the join
 * verb. */

/** The word as the join verb takes it: the typed text, trimmed. Empty when
 * nothing but space was typed — no join is attempted. The Rust side does
 * the rest of the normalising (lower-case) and refuses a blank word with
 * "enter a room word to join". */
export function normalizeRoomWord(raw: string): string {
  return raw.trim();
}
