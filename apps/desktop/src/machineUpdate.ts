/** ADR-026: the Update press on another machine's page. Every machine of
 * an account is one owner's (the owner's ruling, 2026-12-22), so from here
 * the person may order an update for any other machine, and that machine
 * updates at once, with nobody at it. The order carries nothing that runs:
 * the machine installs what the site's manifest names and checks it as its
 * own person's two presses do.
 *
 * What the page shows of an order is the machine's own last word, read off
 * the machines list — and, between words, how long it has stood. Pure: the
 * hook (`useMachineUpdate`) keeps the press, this says what it means. */
import type { MachineUpdateOrder } from "./types";

/** How long an order may wait for its machine before the page says so. A
 * machine looks at the list every 60 s (0.22.0): two minutes — two looks —
 * without a word means it is asleep, off, or not signed in. */
export const ORDER_WAIT_MS = 2 * 60_000;
/** How long a machine's "taken / downloading / installing" may stand
 * before the page stops trusting it — the app may have been closed behind
 * that word. Ordering again makes the machine take it up where it is. */
export const WORD_STALE_MS = 20 * 60_000;
/** How long an answer (done, failed, already current) stays on the page
 * before the plain Update press is back. */
export const ANSWER_SHOWN_MS = 30 * 60_000;

export interface UpdateView {
  /** Whether the page offers the press. */
  press: boolean;
  /** The machine's word on its order, as the page says it; null when
   * there is nothing to say. */
  line: string | null;
  tone: "ok" | "error" | "info" | null;
}

const QUIET: UpdateView = { press: true, line: null, tone: null };

/** The order as the page shows it now. `appVersion` null is a Deeparzak
 * from before update orders: it can be updated only from its own banner. */
export function updateView(
  order: MachineUpdateOrder | null,
  appVersion: string | null,
  nowMs: number,
): UpdateView {
  if (appVersion === null) {
    return {
      press: false,
      line: "This computer's Deeparzak is from before update orders — it updates from its own banner",
      tone: "info",
    };
  }
  if (!order) return QUIET;
  const sinceOrdered = nowMs - order.ordered_at_ms;
  const sinceWord = order.reported_at_ms === null ? sinceOrdered : nowMs - order.reported_at_ms;
  const answered = (tone: "ok" | "error" | "info", text: string): UpdateView =>
    sinceWord < ANSWER_SHOWN_MS ? { press: true, line: text, tone } : QUIET;
  switch (order.state) {
    case null:
      return sinceOrdered < ORDER_WAIT_MS
        ? { press: false, line: "Update ordered — waiting for it to answer", tone: "info" }
        : {
            press: false,
            line: "Update ordered — it updates as soon as this computer is back on",
            tone: "info",
          };
    case "taken":
    case "downloading":
    case "installing":
      return sinceWord < WORD_STALE_MS
        ? { press: false, line: "Updating…", tone: "info" }
        : { press: true, line: "No word from this computer for a while — order it again", tone: "error" };
    case "done":
      return answered("ok", order.note ? `Updated to ${order.note}` : "Updated");
    case "current":
      return answered("info", order.note ? `Already on ${order.note}` : "Already up to date");
    case "failed":
      return answered("error", order.note ? `Didn't update — ${order.note}` : "Didn't update");
  }
}
