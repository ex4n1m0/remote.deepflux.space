/** ADR-030 window tests of the assistant event stream: what the Rust
 * worker emits lands in the pane's log AS IT HAPPENS — the model's
 * thinking as its own block, its words while working as normal messages,
 * and each tool call as ONE row that opens with the model's real input
 * (`tool_start`) and closes in place with the real output (`tool_call`,
 * the same call number). The bus is controllable (the human-rooms.test
 * doctrine): events are pushed the way the worker pushes them. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, render } from "@testing-library/react";
import { useAssistant } from "../hooks/useAssistant";
import type { AssistantMessage } from "../hooks/useAssistant";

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
