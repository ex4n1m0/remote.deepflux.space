/**
 * useChat: conversation state for one machine (RD-022). Loads persisted
 * history, appends live `engine://chat` events for that machine, and sends
 * through `chat_send` (ADR-020: over the account's chat — the session wire
 * and the sealed inbox are gone).
 *
 * ADR-019 step 4: a machine is named by its KEY — its device code, or the
 * installation id of one that shares no screen. The backend matches a key
 * without regard to case and keeps the conversation under the lower-cased
 * one, so the event's `peer` (always lower-cased) is compared that way.
 *
 * 0.21.0 (the owner, 2026-12-26: every chat window has a Clear and a
 * Stop): the machine's two panes share this history, so what belongs to
 * the one thread lives here too — the Stop of the task this window handed
 * the machine (`stopState`, and `stopLost` once it ran out of time), and
 * the memory of what a pane Cleared, kept by machine for the app's run.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { AGENT_PROGRESS_EVENT, api, CHAT_EVENT } from "../ipc";
import type { AgentProgressEvent, AgentProgressEventPayload, ChatLine } from "../ipc";
import { listen } from "@tauri-apps/api/event";
import { emptyProgress, withProgress, type ProgressStore } from "../components/agentProgress";

/** What the backend sends with `engine://chat`. */
export interface ChatEventPayload {
  peer: string;
  sender: string;
  body: string;
  id: number;
  ts_ms: number;
  /** Present on a line THIS machine sent: `sender` is then the stored word
   * (`to-agent`…). An arrival carries the wire's word and gets `peer-`. */
  own?: boolean;
  /** The ask's id on an ask to a machine's agent and on its answer (from a
   * history read or — 0.23.0 — as the backend tells the window its own
   * ask): what a trail of progress is kept under. */
  fleet_call_id?: string;
}

/** One event as a stored line. */
export function lineOf(payload: ChatEventPayload): ChatLine {
  const line: ChatLine = {
    id: payload.id,
    ts_ms: payload.ts_ms,
    sender: payload.own === true ? payload.sender : `peer-${payload.sender}`,
    body: payload.body,
  };
  if (payload.fleet_call_id !== undefined) line.fleet_call_id = payload.fleet_call_id;
  return line;
}

/** The id of the copy the box keeps while its line is on its way: negative,
 * so it is never the id of a line the backend kept (a review finding of
 * step 4: dated by the millisecond, such a copy could land on one). */
let OPTIMISTIC_SEQ = 0;
const nextOptimisticId = () => --OPTIMISTIC_SEQ;

/** Where in `lines` is the copy that a line takes the place of: among the
 * ids of those copies (`typed`), the first that `matches`; null for none. */
function typedAt(
  lines: ChatLine[],
  typed: number[],
  matches: (copy: ChatLine) => boolean,
): number | null {
  for (const id of typed) {
    const at = lines.findIndex((l) => l.id === id);
    if (at >= 0 && matches(lines[at])) return at;
  }
  return null;
}

/** Fold one arrived line into the list (pure): a line kept by id stays as it
 * is; this machine's own line (`own`) takes the place of the copy the box
 * typed — one of `typed`, the ids of those copies, and only one with the
 * same sender and text; anything else is a line of its own. Never by text
 * alone: two identical sends are two lines (a review finding of step 4: the
 * second took the first's place). A copy that says MORE than the kept line
 * is still its copy — the backend kept less of the text than was typed (a
 * review of step 4) — but a copy that says exactly the text wins. */
export function withLine(
  lines: ChatLine[],
  payload: ChatEventPayload,
  typed: number[] = [],
): ChatLine[] {
  if (lines.some((l) => l.id === payload.id)) return lines;
  const line = lineOf(payload);
  if (payload.own === true) {
    const same = (copy: ChatLine) => copy.sender === line.sender && copy.body === line.body;
    const cut = (copy: ChatLine) =>
      copy.sender === line.sender && line.body !== "" && copy.body.startsWith(line.body);
    const at = typedAt(lines, typed, same) ?? typedAt(lines, typed, cut);
    if (at !== null) {
      const next = lines.slice();
      next[at] = line;
      return next;
    }
  }
  return [...lines, line];
}

/** Whether an event is of the machine `key` names (either spelling). */
export function isOfMachine(payload: ChatEventPayload, key: string): boolean {
  return payload.peer.toLowerCase() === key.trim().toLowerCase();
}

/** 0.21.0: where a Stop of the machine's thread stands. One thread, so
 *  one state for both of its panes. */
export type ChatStopState =
  /** None asked, or the last one is over. */
  | "idle"
  /** On its way to the backend: no second press — and nothing says it is
   *  stopping until the backend has taken it. */
  | "pending"
  /** Taken, and the thread has not moved since nor run out of time
   *  (`STOP_REACH_MS`): both panes say "stopping…". */
  | "stopping";

/** How long a stop the backend took has to reach that machine — and its
 *  answer to come back. Both can travel by the server's mailbox, which a
 *  machine empties every 60 s (0.22.0), so this is minutes, not seconds. A machine
 *  that went off answers nothing at all, and "stopping…" must not outlive
 *  this. */
export const STOP_REACH_MS = 150_000;

const NO_LINES: ReadonlySet<number> = new Set();

export interface ChatBinding {
  lines: ChatLine[];
  sending: boolean;
  /** Send a line to this machine. `toAgent` addresses the peer's
   * assistant (the AgentChat box): as a direct message over the room's
   * chat (ADR-019 step 3). A machine the chat does not reach is refused
   * by the backend, and the reason is thrown. */
  send: (text: string, toAgent?: boolean) => Promise<void>;
  refresh: () => Promise<void>;
  /** 0.21.0 (the owner, 2026-12-26: every chat window has a Stop): end
   * the task this window handed that machine — its agent's answer is still
   * awaited. Rejects with the backend's sentence when it refused, for the
   * pane that pressed to say; a refused stop is never "stopping". */
  stop: () => Promise<void>;
  stopState: ChatStopState;
  /** A taken stop ran out of `STOP_REACH_MS` with the thread not having
   *  moved. Nothing says "stopping…" then, Stop can be pressed again, and
   *  the panes say "‹name› did not answer the stop." — until the thread
   *  moves or Stop is pressed again. */
  stopLost: boolean;
  /** 0.21.0: the ids of the lines this window cleared out of the
   *  machine's panes — the view alone, as the group chat's Clear is. The
   *  stored history is untouched, and a line that arrives afterwards
   *  shows. Kept here, by machine, for the app's run: both panes read one
   *  history (so no pane can empty it), and App keys a pane by its machine
   *  (so a Clear must outlive a switch of computer — the history is read
   *  again on the way back, under the same ids). */
  cleared: ReadonlySet<number>;
  /** Clear these lines — the ones a pane shows now. */
  clearView: (lines: ChatLine[]) => void;
  /** 0.23.0: what happened so far in THIS machine's asks, by the ask's id —
   *  the trail a pane draws under the ask's line, while its answer is
   *  waited on and after it came (`components/agentProgress`). In memory,
   *  for the app's run: never in the conversation's file. */
  progress?: ReadonlyMap<string, readonly AgentProgressEvent[]>;
}

export function useChat(key: string | null): ChatBinding {
  const [lines, setLines] = useState<ChatLine[]>([]);
  const [sending, setSending] = useState(false);
  const keyRef = useRef(key);
  keyRef.current = key;
  // The ids of the copies this box typed that may still be on their way (the
  // last few: a copy that was replaced is in no list any more).
  const typedRef = useRef<number[]>([]);

  const refresh = useCallback(async () => {
    typedRef.current = [];
    if (!key) {
      setLines([]);
      return;
    }
    try {
      setLines(await api.chatHistory(key));
    } catch {
      setLines([]);
    }
  }, [key]);

  useEffect(() => {
    void refresh();
    const unbind = listen(CHAT_EVENT, (event) => {
      const payload = event.payload as ChatEventPayload;
      if (keyRef.current && isOfMachine(payload, keyRef.current)) {
        setLines((prev) => withLine(prev, payload, typedRef.current));
      }
    });
    return () => {
      void unbind.then((fn) => fn());
    };
  }, [refresh]);

  // 0.23.0: the trails of EVERY machine's asks, not only the one selected —
  // a task handed to a machine goes on working while another is looked at,
  // and its trail is to be whole on the way back. Bound by
  // `components/agentProgress`; cleared with nothing, for an ask's answer
  // ends its trail and the oldest give way.
  const [progress, setProgress] = useState<ProgressStore>(emptyProgress);
  useEffect(() => {
    const unbind = listen(AGENT_PROGRESS_EVENT, (event) => {
      const payload = event.payload as AgentProgressEventPayload;
      setProgress((prev) => withProgress(prev, payload));
    });
    return () => {
      void unbind.then((fn) => fn());
    };
  }, []);

  const send = useCallback(
    async (text: string, toAgent = false) => {
      const trimmed = text.trim();
      if (!trimmed || !key || sending) return;
      setSending(true);
      const sender = toAgent ? "to-agent" : "user";
      // The copy is kept BEFORE the line goes: the backend tells the window
      // about its own line while the command runs, so the copy is there to
      // take its place — and two identical sends keep a copy each.
      const id = nextOptimisticId();
      typedRef.current = [...typedRef.current.slice(-7), id];
      setLines((prev) => [...prev, { id, ts_ms: Date.now(), sender, body: trimmed }]);
      try {
        await api.chatSend(key, trimmed, toAgent);
      } catch (err) {
        // It did not go: the copy goes with it. What the backend kept of the
        // try — an ask, and the line that says it was not sent — stays.
        setLines((prev) => prev.filter((l) => l.id !== id));
        throw err;
      } finally {
        setSending(false);
      }
    },
    [key, sending],
  );

  // The Clears, by machine (see `cleared` on the binding).
  const [clearedByKey, setClearedByKey] = useState<ReadonlyMap<string, ReadonlySet<number>>>(
    () => new Map(),
  );
  const cleared = (key !== null ? clearedByKey.get(key) : undefined) ?? NO_LINES;
  const clearView = useCallback(
    (lines: ChatLine[]) => {
      if (key === null || lines.length === 0) return;
      setClearedByKey((prev) =>
        new Map(prev).set(key, new Set([...(prev.get(key) ?? []), ...lines.map((line) => line.id)])),
      );
    },
    [key],
  );

  // 0.21.0: the lines a taken Stop was asked against. They are the thread's
  // still (no line came) exactly while the hook holds the same array —
  // every change makes a new one — so "stopping…" lasts until the thread
  // moves. It is entered only once the backend TOOK the stop: refused, the
  // panes say its sentence and never say "stopping…".
  const [stopPending, setStopPending] = useState(false);
  const [takenOn, setTakenOn] = useState<ChatLine[] | null>(null);
  const [stopRanOut, setStopRanOut] = useState(false);
  const taken = takenOn !== null && takenOn === lines;

  // A machine that answers nothing leaves the thread still for good: the
  // word ends by itself, and the panes say the stop did not reach.
  useEffect(() => {
    if (!taken || stopRanOut) return;
    const timer = setTimeout(() => setStopRanOut(true), STOP_REACH_MS);
    return () => clearTimeout(timer);
  }, [taken, stopRanOut]);

  const stop = useCallback(async () => {
    if (!key || stopPending) return;
    const askedOn = lines;
    setStopPending(true);
    try {
      await api.agentRemoteStop(key);
    } finally {
      setStopPending(false);
    }
    setTakenOn(askedOn);
    setStopRanOut(false);
  }, [key, lines, stopPending]);

  const stopState: ChatStopState = stopPending ? "pending" : taken && !stopRanOut ? "stopping" : "idle";

  return {
    lines,
    sending,
    send,
    refresh,
    stop,
    stopState,
    stopLost: taken && stopRanOut,
    cleared,
    clearView,
    progress: key !== null ? progress.get(key.trim().toLowerCase()) : undefined,
  };
}
