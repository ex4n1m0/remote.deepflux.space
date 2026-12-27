/**
 * useAssistant: the in-app agent chat binding (ADR-005). Listens to the
 * `assistant://*` events the Rust worker emits, exposes the message log
 * (user / assistant / tool cards), busy state, readiness, and the
 * send/reset actions. ADR-020: the one model key lives on the account
 * server, never in the app — `configured` means "signed in to an account".
 * ADR-030: a turn posts everything — the model's thinking (`thinking`),
 * its words while working (assistant messages), and each tool call as ONE
 * row that fills in place: `tool_start` opens it with the model's real
 * input, the matching `tool_call` (same call number) closes it with the
 * real output. 0.21.0 (the owner, 2026-12-26: every chat window has a
 * Stop): `stop` ends the turn that is running, and `stopping` says it was
 * asked and the turn has not ended yet.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { api, ASSISTANT_EVENT } from "../ipc";
import { listen } from "@tauri-apps/api/event";

export type AssistantMessage =
  | { kind: "user"; content: string; id: number }
  | { kind: "assistant"; content: string; id: number }
  /** ADR-030: the model's own chain of thought for one step, when the
   * upstream returns it. Display-only — it never goes back to the model. */
  | { kind: "thinking"; text: string; id: number }
  /** A tool call. `call` numbers it within the turn; `args` is the model's
   * real input; `summary` is the real (bounded) output once it ended —
   * which `done` says, because an empty output is a result too (the
   * card's "running…" must not outlive the tool). */
  | {
      kind: "tool";
      name: string;
      summary: string;
      args: string;
      call: number;
      done: boolean;
      /** Set when the TURN ended while the row was still open — its tool
       * never returned (it panicked). The card then says so, instead of
       * "running…" forever; a late end event for the same call replaces
       * that line with the real result. */
      abandoned?: true;
      id: number;
    }
  | { kind: "error"; message: string; id: number };

export interface AssistantStatus {
  configured: boolean;
  busy: boolean;
}

/** A pending human-confirmation request from the assistant. */
export interface AssistantConfirm {
  id: number;
  question: string;
  detail: string;
}

export interface AssistantBinding {
  messages: AssistantMessage[];
  status: AssistantStatus | null;
  busy: boolean;
  /** 0.21.0 (the owner, 2026-12-26: every chat window has a Stop): a Stop
   * was asked and the turn is still running — the panes' button says
   * "stopping…" until `busy` ends. */
  stopping: boolean;
  confirm: AssistantConfirm | null;
  /** Answer the pending question card (Yes / No). */
  answerConfirm: (allow: boolean) => Promise<void>;
  send: (text: string) => Promise<void>;
  /** Stop the turn that is running. A refusal is an error card in the log,
   * as a failed send is — and nothing then says it is stopping. */
  stop: () => Promise<void>;
  /** Clear the conversation — and with it the question card and the
   * running turn (0.21.0: a reset stops the turn on the Rust side, and the
   * window says so at once rather than waiting for the worker's event). */
  reset: () => Promise<void>;
}

/** Distributive Omit so each union member keeps its own fields. */
type WithoutId<T> = T extends { id: number } ? Omit<T, "id"> : never;

export function useAssistant(): AssistantBinding {
  const [messages, setMessages] = useState<AssistantMessage[]>([]);
  const [status, setStatus] = useState<AssistantStatus | null>(null);
  const [confirm, setConfirm] = useState<AssistantConfirm | null>(null);
  // 0.21.0: a Stop was asked for the turn that is running (read below, with
  // `busy`).
  const [stopAsked, setStopAsked] = useState(false);
  const idRef = useRef(1);

  const push = useCallback((m: WithoutId<AssistantMessage>) => {
    // The id is drawn OUTSIDE the updater: an updater must be pure (under
    // StrictMode it runs twice), and only one of its results is kept.
    const id = idRef.current++;
    setMessages((prev) => [...prev, { ...m, id } as AssistantMessage]);
  }, []);

  const refreshStatus = useCallback(async () => {
    try {
      setStatus(await api.agentStatus());
    } catch {
      setStatus(null);
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
    let active = true;
    const unbinds: Array<Promise<() => void>> = [];
    const on = (event: string, handler: (payload: unknown) => void) => {
      unbinds.push(
        listen(event, (e) => handler(e.payload)) as unknown as Promise<() => void>,
      );
    };

    on(ASSISTANT_EVENT.message, (payload) => {
      const p = payload as { role: string; content: string };
      if (!active) return;
      if (p.role === "user") {
        push({ kind: "user", content: p.content });
      } else {
        push({ kind: "assistant", content: p.content });
      }
    });
    on(ASSISTANT_EVENT.thinking, (payload) => {
      const p = payload as { text: string };
      if (active) push({ kind: "thinking", text: p.text });
    });
    on(ASSISTANT_EVENT.tool, (payload) => {
      if (!active) return;
      // ADR-030: a call's two moments — `tool_start` opens a row with the
      // model's real input, `tool_call` closes the same row (same call
      // number) with the real output.
      const p = payload as {
        kind: "tool_start" | "tool_call";
        call: number;
        name: string;
        args?: string;
        summary?: string;
      };
      if (p.kind === "tool_start") {
        push({
          kind: "tool",
          name: p.name,
          summary: "",
          args: p.args ?? "",
          call: p.call,
          done: false,
        });
        return;
      }
      const standaloneId = idRef.current++;
      setMessages((prev) => {
        // The row this end belongs to, filled in place: the newest row of
        // its call number that is still open, or that the turn's end
        // closed as abandoned (should this end land after that close).
        for (let i = prev.length - 1; i >= 0; i--) {
          const m = prev[i];
          if (m.kind === "tool" && m.call === p.call && (!m.done || m.abandoned)) {
            const next = prev.slice();
            next[i] = {
              kind: "tool",
              name: m.name,
              summary: p.summary ?? "",
              args: p.args ?? m.args,
              call: m.call,
              done: true,
              id: m.id,
            };
            return next;
          }
        }
        // No such row (the panel was cleared, the start never came): the
        // end stands on its own, complete.
        return [
          ...prev,
          {
            kind: "tool",
            name: p.name,
            summary: p.summary ?? "",
            args: p.args ?? "",
            call: p.call,
            done: true,
            id: standaloneId,
          } as AssistantMessage,
        ];
      });
    });
    on(ASSISTANT_EVENT.done, () => {
      if (!active) return;
      // ADR-030: the turn ended, so nothing is running any more. A tool
      // row still open belongs to a tool that never returned (the turn
      // panicked inside it): it is closed, and says so.
      setMessages((prev) => {
        if (!prev.some((m) => m.kind === "tool" && !m.done)) return prev;
        return prev.map((m) =>
          m.kind === "tool" && !m.done ? { ...m, done: true, abandoned: true } : m,
        );
      });
    });
    on(ASSISTANT_EVENT.error, (payload) => {
      const p = payload as { message: string };
      if (active) push({ kind: "error", message: p.message });
    });
    on(ASSISTANT_EVENT.busy, (payload) => {
      const p = payload as { on: boolean };
      if (active && status) setStatus({ ...status, busy: p.on });
    });
    on(ASSISTANT_EVENT.confirm, (payload) => {
      const p = payload as { id: number; question: string; detail: string };
      if (active) setConfirm({ id: p.id, question: p.question, detail: p.detail });
    });
    on(ASSISTANT_EVENT.confirmDone, () => {
      if (active) setConfirm(null);
    });

    return () => {
      active = false;
      void Promise.all(unbinds).then((fns) => fns.forEach((fn) => fn()));
    };
    // status in deps would rebind listeners each busy flip; bind once.
  }, []);

  // Keep busy in sync via polling status (the push above may race mount).
  useEffect(() => {
    const t = setInterval(() => void refreshStatus(), 2000);
    return () => clearInterval(t);
  }, [refreshStatus]);

  const send = useCallback(
    async (text: string) => {
      // A rejected agent_send (worker stopped / queue full) must surface in
      // the log — nothing else would show it (the 0.4.2 lesson: silent
      // failures read as "no results").
      try {
        await api.agentSend(text);
      } catch (e) {
        push({ kind: "error", message: e instanceof Error ? e.message : String(e) });
      }
    },
    [push],
  );

  const reset = useCallback(async () => {
    try {
      await api.agentReset();
    } catch (e) {
      push({ kind: "error", message: e instanceof Error ? e.message : String(e) });
      return;
    }
    setMessages([]);
    // The question card goes with the conversation — its Yes/No would
    // answer a turn that is over — and the turn IS over: Rust stops it
    // first. Both are said here and now, not left to the worker's own word
    // (ConfirmDone, Busy off), which a worker that went away never sends.
    // After a sign-out that leaves the next user neither the last one's
    // question nor its detail.
    setConfirm(null);
    setStatus((current) => (current ? { ...current, busy: false } : current));
  }, [push]);

  const stop = useCallback(async () => {
    setStopAsked(true);
    try {
      await api.agentStop();
    } catch (e) {
      // The stop did not go: nothing is being stopped, so the pane must not
      // keep saying it is.
      setStopAsked(false);
      push({ kind: "error", message: e instanceof Error ? e.message : String(e) });
    }
  }, [push]);

  const answerConfirm = useCallback(
    async (allow: boolean) => {
      const pending = confirm;
      setConfirm(null);
      if (!pending) return;
      try {
        await api.agentConfirm(pending.id, allow);
      } catch (e) {
        push({ kind: "error", message: e instanceof Error ? e.message : String(e) });
      }
    },
    [confirm, push],
  );

  const busy = status?.busy ?? false;
  // 0.21.0: a Stop belongs to ONE turn. The agent not busy means that turn
  // ended — the ask is over, and the next turn is not "stopping".
  if (stopAsked && !busy) setStopAsked(false);

  return {
    messages,
    status,
    busy,
    stopping: stopAsked && busy,
    confirm,
    answerConfirm,
    send,
    stop,
    reset,
  };
}
