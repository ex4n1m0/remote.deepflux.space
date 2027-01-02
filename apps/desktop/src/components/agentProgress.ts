/** What happened so far in a task this window handed another computer's
 * agent (0.23.0; the owner, 2027-01-02: "when i make a question directly
 * into the remote pc we don't get any progress indication … even if it's
 * just updated every 5 seconds will be better than nothing").
 *
 * The machine that was asked posts to its own pane as it works (ADR-030)
 * and sends the same on, in batches, while its turn runs. The backend hands
 * each batch to the window as `engine://agent-progress`; this module keeps
 * them — by machine, and by the ask each belongs to — in memory alone,
 * never in the conversation's file, as the local Arzak pane keeps its own
 * cards: they are the work moving, not lines of the talk, and nothing of
 * them is left over after a restart. And it folds a trail into the rows a
 * pane draws under the ask's line. */
import type { AgentProgressEvent, AgentProgressEventPayload } from "../ipc";

/** One machine's trails: by the ask's call id, oldest first. */
export type MachineTrails = ReadonlyMap<string, readonly AgentProgressEvent[]>;
/** Every machine's trails: by the machine's key, lower-cased — as
 * `engine://chat` names a peer. */
export type ProgressStore = ReadonlyMap<string, MachineTrails>;

/** How much is kept, so a long task (or a machine that talks too much —
 * the backend drops most of a flood before here) grows nothing without
 * end: events kept for one ask, and asks kept for one machine. */
export const TRAIL_MAX = 200;
export const TRAILS_KEPT = 20;

export const emptyProgress = (): ProgressStore => new Map();

/** Fold one batch into the store (pure): appended to its ask's trail under
 * its machine, newest last, each within its bound — past which the OLDEST
 * go, for the newest is what the person watches. A batch with no machine or
 * no ask is nothing: a trail must hang under a line. */
export function withProgress(
  store: ProgressStore,
  payload: AgentProgressEventPayload,
): ProgressStore {
  const peer = payload.peer.trim().toLowerCase();
  if (peer === "" || payload.call === "" || payload.events.length === 0) return store;
  const before = store.get(peer) ?? new Map<string, readonly AgentProgressEvent[]>();
  const trails = new Map(before);
  // The ask asked of latest is the newest of its machine: past TRAILS_KEPT
  // the one least recently asked of gives way (the trails object is rebuilt
  // either way, so the log's effect sees a change).
  const kept = before.get(payload.call);
  trails.delete(payload.call);
  trails.set(payload.call, [...(kept ?? []), ...payload.events].slice(-TRAIL_MAX));
  while (trails.size > TRAILS_KEPT) {
    const oldest = trails.keys().next().value;
    if (oldest === undefined) break;
    trails.delete(oldest);
  }
  return new Map(store).set(peer, trails);
}

/** One row of a trail as a pane draws it. A tool call is one row that fills
 * in place — the start opens it with the model's real input, the matching
 * end (same call number) closes it with the real output — as in the local
 * Arzak pane. */
export type TrailRow =
  | { kind: "words"; text: string }
  | { kind: "thinking"; text: string }
  | {
      kind: "tool";
      call: number;
      name: string;
      args: string;
      summary: string;
      /** `running`: begun, no result yet, and the ask is still open.
       * `done`: the result came. `ended`: the answer came first — the tool
       * never reported back, and nothing may say "running…" past it. */
      state: "running" | "done" | "ended";
    };

/** A trail's rows (pure): the model's words and thinking as they came, each
 * tool call as one row filled in by its result. `open` says whether the ask
 * is still waited on: once it is not — the answer, or the line that says
 * the ask never went out, came — a row still open is closed as `ended`. The
 * `started` event draws no row: a pane says "working…" in its own words
 * while the trail is open. */
export function foldTrail(events: readonly AgentProgressEvent[], open: boolean): TrailRow[] {
  const rows: TrailRow[] = [];
  for (const event of events) {
    switch (event.kind) {
      case "started":
        break;
      case "words":
        rows.push({ kind: "words", text: event.text });
        break;
      case "thinking":
        rows.push({ kind: "thinking", text: event.text });
        break;
      case "tool_start":
        rows.push({
          kind: "tool",
          call: event.call,
          name: event.name,
          args: event.args,
          summary: "",
          state: "running",
        });
        break;
      case "tool_done": {
        // The newest row of that call number still open; one whose start
        // never came (a batch lost on the way) stands on its own, complete.
        let found = -1;
        for (let i = rows.length - 1; i >= 0; i--) {
          const row = rows[i];
          if (row.kind === "tool" && row.call === event.call && row.state === "running") {
            found = i;
            break;
          }
        }
        if (found >= 0) {
          const row = rows[found];
          if (row.kind === "tool") {
            rows[found] = { ...row, summary: event.summary, state: "done" };
          }
        } else {
          rows.push({
            kind: "tool",
            call: event.call,
            name: event.name,
            args: "",
            summary: event.summary,
            state: "done",
          });
        }
        break;
      }
    }
  }
  if (open) return rows;
  return rows.map((row) => (row.kind === "tool" && row.state === "running" ? { ...row, state: "ended" } : row));
}

/** The words a tool row ends with: its result while it has one, and what
 * stands in for one it never got. */
export function toolRowStatus(row: Extract<TrailRow, { kind: "tool" }>): string {
  if (row.state === "done") return row.summary;
  if (row.state === "ended") return "no result — the answer came first";
  return "running…";
}
