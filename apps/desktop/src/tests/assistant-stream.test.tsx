/** ADR-030 window tests of the assistant event stream: what the Rust
 *  worker emits lands in the pane's log AS IT HAPPENS — the model's
 *  thinking as its own block, its words while working as normal messages,
 *  and each tool call as ONE row that opens with the model's real input
 *  (`tool_start`) and closes in place with the real output (`tool_call`,
 *  the same call number). The bus is controllable (the human-rooms.test
 *  doctrine): events are pushed the way the worker pushes them.
 *
 *  0.21.0 (the owner: every chat window has a Stop): the hook's own Stop —
 *  one call, "stopping" until the turn ends, a refusal an error card. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render, renderHook } from "@testing-library/react";
import { useAssistant } from "../hooks/useAssistant";
import type { AssistantMessage } from "../hooks/useAssistant";
import { api } from "../ipc";

const { listeners, emit } = vi.hoisted(() => {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  return {
    listeners,
    emit: (name: string, payload: unknown) => listeners.get(name)?.({ payload }),
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, cb: (event: { payload: unknown }) => void) => {
    listeners.set(name, cb);
    return () => {
      listeners.delete(name);
    };
  }),
}));

vi.mock("../ipc", () => ({
  api: {
    agentStatus: vi.fn(async () => ({ configured: true, busy: false })),
    agentSend: vi.fn(async () => {}),
    agentStop: vi.fn(async () => {}),
    agentReset: vi.fn(async () => {}),
    agentConfirm: vi.fn(async () => {}),
  },
  ASSISTANT_EVENT: {
    message: "assistant://message",
    thinking: "assistant://thinking",
    tool: "assistant://tool",
    busy: "assistant://busy",
    done: "assistant://done",
    error: "assistant://error",
    confirm: "assistant://confirm",
    confirmDone: "assistant://confirm-done",
  },
}));

afterEach(cleanup);

/** Exposes the hook's log as JSON, the way the pane renders it. */
function Probe() {
  const a = useAssistant();
  return <div data-testid="probe" data-log={JSON.stringify(a.messages)} />;
}

const mount = async () => {
  const view = render(<Probe />);
  // The listeners install on the listen() microtask.
  await act(async () => {});
  return view;
};

const log = (view: ReturnType<typeof render>): AssistantMessage[] =>
  JSON.parse(view.container.querySelector('[data-testid="probe"]')?.getAttribute("data-log") ?? "[]");

describe("the assistant stream (ADR-030)", () => {
  it("posts the model's thinking and its words while working", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://message", { kind: "message", role: "user", content: "what version?" });
      emit("assistant://thinking", { kind: "thinking", text: "the version is in settings_get" });
      emit("assistant://message", { kind: "message", role: "assistant", content: "I'll check the settings." });
    });
    expect(log(view)).toEqual([
      { kind: "user", content: "what version?", id: 1 },
      { kind: "thinking", text: "the version is in settings_get", id: 2 },
      { kind: "assistant", content: "I'll check the settings.", id: 3 },
    ]);
  });

  it("a tool call is one row that opens with the input and closes with the output", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://tool", {
        kind: "tool_start",
        call: 1,
        name: "run_shell",
        args: '{\n  "command": "dir"\n}',
      });
    });
    // Open: the model's real input, not done yet.
    expect(log(view)).toEqual([
      {
        kind: "tool",
        name: "run_shell",
        summary: "",
        args: '{\n  "command": "dir"\n}',
        call: 1,
        done: false,
        id: 1,
      },
    ]);
    act(() => {
      emit("assistant://tool", {
        kind: "tool_call",
        call: 1,
        name: "run_shell",
        args: '{\n  "command": "dir"\n}',
        summary: "exit code 0",
      });
    });
    // Closed IN PLACE — still one row, now with the real output.
    expect(log(view)).toEqual([
      {
        kind: "tool",
        name: "run_shell",
        summary: "exit code 0",
        args: '{\n  "command": "dir"\n}',
        call: 1,
        done: true,
        id: 1,
      },
    ]);
  });

  it("an empty output still closes the row — a result, not a hang", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "run_shell", args: "a" });
      emit("assistant://tool", { kind: "tool_call", call: 1, name: "run_shell", args: "a", summary: "" });
    });
    expect(log(view)).toEqual([
      { kind: "tool", name: "run_shell", summary: "", args: "a", call: 1, done: true, id: 1 },
    ]);
  });

  it("a turn that ends with a tool still open closes the row and says so", async () => {
    // A tool that panics never sends its end: the turn's own `done` is
    // what closes the row — "running…" must not outlive the turn.
    const view = await mount();
    act(() => {
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "run_shell", args: "a" });
    });
    act(() => {
      emit("assistant://error", { kind: "error", message: "internal error: agent turn panicked" });
      emit("assistant://done", { kind: "done", ok: false });
    });
    expect(log(view)).toEqual([
      {
        kind: "tool",
        name: "run_shell",
        summary: "",
        args: "a",
        call: 1,
        done: true,
        abandoned: true,
        id: 1,
      },
      { kind: "error", message: "internal error: agent turn panicked", id: 2 },
    ]);
  });

  it("an end that lands after that close replaces the 'no result' line", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "run_shell", args: "a" });
      emit("assistant://done", { kind: "done", ok: true });
      emit("assistant://tool", { kind: "tool_call", call: 1, name: "run_shell", args: "a", summary: "late" });
    });
    // Still ONE row, and the real result — not a second card.
    expect(log(view)).toEqual([
      { kind: "tool", name: "run_shell", summary: "late", args: "a", call: 1, done: true, id: 1 },
    ]);
  });

  it("a second call gets its own row; a stray end stands on its own", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "run_shell", args: "a" });
      emit("assistant://tool", { kind: "tool_call", call: 1, name: "run_shell", args: "a", summary: "one" });
      emit("assistant://tool", { kind: "tool_start", call: 2, name: "fs_read", args: "b" });
      emit("assistant://tool", { kind: "tool_call", call: 2, name: "fs_read", args: "b", summary: "two" });
      // No start ever came for 7 (the panel was cleared, or an old build
      // emitted it): the end is not dropped.
      emit("assistant://tool", { kind: "tool_call", call: 7, name: "ps", args: "", summary: "three" });
    });
    // Ids only need to be unique — they are drawn outside the state
    // updater (it must be pure), so numbers may skip. Checked apart.
    const rows = log(view);
    const ids = rows.map((m) => m.id);
    expect(new Set(ids).size).toBe(ids.length);
    expect(rows.map(({ id: _id, ...rest }) => rest)).toEqual([
      { kind: "tool", name: "run_shell", summary: "one", args: "a", call: 1, done: true },
      { kind: "tool", name: "fs_read", summary: "two", args: "b", call: 2, done: true },
      { kind: "tool", name: "ps", summary: "three", args: "", call: 7, done: true },
    ]);
  });

  it("the end event fills the NEWEST open row of its call number", async () => {
    // A stopped turn can leave an older row open with the same number; a
    // new turn's end must not close the ghost.
    const view = await mount();
    act(() => {
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "run_shell", args: "old" });
      // The turn died here — row 1 stays open. The next turn reuses the
      // number from 1.
      emit("assistant://tool", { kind: "tool_start", call: 1, name: "fs_read", args: "new" });
      emit("assistant://tool", { kind: "tool_call", call: 1, name: "fs_read", args: "new", summary: "done" });
    });
    expect(log(view)).toEqual([
      { kind: "tool", name: "run_shell", summary: "", args: "old", call: 1, done: false, id: 1 },
      { kind: "tool", name: "fs_read", summary: "done", args: "new", call: 1, done: true, id: 2 },
    ]);
  });

  it("errors are still errors; a turn's end with nothing open changes nothing", async () => {
    const view = await mount();
    act(() => {
      emit("assistant://error", { kind: "error", message: "provider down" });
      emit("assistant://done", { kind: "done", ok: false });
    });
    expect(log(view)).toEqual([{ kind: "error", message: "provider down", id: 1 }]);
  });
});

describe("the hook's Stop (0.21.0 — the owner: every chat window has a Stop)", () => {
  /** A status as the hook's two-second poll reads it. */
  const status = (busy: boolean) => ({ configured: true, busy });

  beforeEach(() => {
    vi.mocked(api.agentStatus).mockReset().mockResolvedValue(status(false));
    vi.mocked(api.agentStop).mockReset().mockResolvedValue(undefined);
    // The turn's comings and goings reach the hook through its status poll.
    vi.useFakeTimers({ toFake: ["setInterval", "clearInterval"] });
  });

  afterEach(() => {
    vi.useRealTimers();
  });

  it("is one call to agent_stop, and from the press the agent is \"stopping\" until the turn ends", async () => {
    vi.mocked(api.agentStatus).mockResolvedValue(status(true));
    const { result } = renderHook(() => useAssistant());
    // The first status pull lands.
    await act(async () => {});
    expect(result.current.busy).toBe(true);
    expect(result.current.stopping).toBe(false);
    await act(async () => {
      await result.current.stop();
    });
    expect(api.agentStop).toHaveBeenCalledTimes(1);
    expect(result.current.stopping).toBe(true);
    // The turn runs on — a poll says so: still stopping.
    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });
    expect(result.current.stopping).toBe(true);
    // The turn ended: the stop is over with it.
    vi.mocked(api.agentStatus).mockResolvedValue(status(false));
    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });
    expect(result.current.busy).toBe(false);
    expect(result.current.stopping).toBe(false);
    // A new turn starts: it is not "stopping" — nobody asked.
    vi.mocked(api.agentStatus).mockResolvedValue(status(true));
    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });
    expect(result.current.busy).toBe(true);
    expect(result.current.stopping).toBe(false);
    expect(api.agentStop).toHaveBeenCalledTimes(1);
  });

  it("a stop the worker refused is an error card in the log — and nothing says it is stopping", async () => {
    vi.mocked(api.agentStatus).mockResolvedValue(status(true));
    vi.mocked(api.agentStop).mockRejectedValue(new Error("the agent is not running"));
    const { result } = renderHook(() => useAssistant());
    await act(async () => {});
    await act(async () => {
      await result.current.stop();
    });
    expect(api.agentStop).toHaveBeenCalledTimes(1);
    expect(result.current.stopping).toBe(false);
    // The turn is still running, and the log says why nothing stopped it.
    expect(result.current.busy).toBe(true);
    expect(JSON.parse(JSON.stringify(result.current.messages))).toEqual([
      { kind: "error", message: "the agent is not running", id: 1 },
    ]);
  });

  it("asked while the agent is idle, it leaves no \"stopping\" behind for the turn that comes next", async () => {
    const { result } = renderHook(() => useAssistant());
    await act(async () => {});
    expect(result.current.busy).toBe(false);
    await act(async () => {
      await result.current.stop();
    });
    expect(result.current.stopping).toBe(false);
    vi.mocked(api.agentStatus).mockResolvedValue(status(true));
    await act(async () => {
      vi.advanceTimersByTime(2_000);
    });
    expect(result.current.stopping).toBe(false);
  });
});

/** 0.21.0: the question card and the running turn go with the conversation a
 *  Clear (and a sign-out) resets — said by the window at once, not left to
 *  the worker's own events. */
describe("the hook's reset (0.21.0)", () => {
  const status = (busy: boolean) => ({ configured: true, busy });
  const QUESTION = { id: 7, question: "Delete the old backup folder?", detail: "It holds 12 GB and nothing uses it" };

  beforeEach(() => {
    vi.mocked(api.agentStatus).mockReset().mockResolvedValue(status(true));
    vi.mocked(api.agentReset).mockReset().mockResolvedValue(undefined);
  });

  it("a reset clears the question card and ends the turn at once — no event waited for", async () => {
    const { result } = renderHook(() => useAssistant());
    await act(async () => {});
    act(() => {
      emit("assistant://message", { kind: "message", role: "user", content: "list my machines" });
      emit("assistant://confirm", { kind: "confirm", ...QUESTION });
    });
    expect(result.current.confirm).toEqual(QUESTION);
    expect(result.current.busy).toBe(true);
    expect(result.current.messages).toHaveLength(1);
    await act(async () => {
      await result.current.reset();
    });
    expect(api.agentReset).toHaveBeenCalledTimes(1);
    // At once: no poll, no ConfirmDone, no Busy off — the clock did not move.
    expect(result.current.confirm).toBeNull();
    expect(result.current.busy).toBe(false);
    expect(result.current.stopping).toBe(false);
    expect(result.current.messages).toEqual([]);
  });

  it("a reset the worker refused keeps the card and the turn, and says why", async () => {
    vi.mocked(api.agentReset).mockRejectedValue(new Error("the agent worker is not running"));
    const { result } = renderHook(() => useAssistant());
    await act(async () => {});
    act(() => emit("assistant://confirm", { kind: "confirm", ...QUESTION }));
    await act(async () => {
      await result.current.reset();
    });
    expect(result.current.confirm).toEqual(QUESTION);
    expect(result.current.busy).toBe(true);
    expect(JSON.parse(JSON.stringify(result.current.messages))).toEqual([
      { kind: "error", message: "the agent worker is not running", id: 1 },
    ]);
  });
});
