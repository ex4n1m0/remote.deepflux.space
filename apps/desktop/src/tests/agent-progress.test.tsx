/** What happened on the other machine, under the ask it happened for
 * (0.23.0; the owner, 2027-01-02: "when i make a question directly into
 * the remote pc we don't get any progress indication … get the thinking
 * text back to the user so that we can see progress, even if its just
 * updated every 5 seconds").
 *
 * The machine that was asked posts to its own pane as it works and sends
 * the same on in batches while its turn runs; the backend hands each batch
 * to the window as `engine://agent-progress`. The window keeps them in
 * memory by machine and by ask, never in the conversation's file, and the
 * agent box draws a trail under the ask's line: the model's words and
 * thinking, each tool call as one row that fills in. Here: the store and
 * the rows (pure), the box's drawing, and the real thread (useChat) as the
 * app shows it. jsdom + testing-library, the machine-talk.test doctrine. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, within } from "@testing-library/react";
import {
  AgentChat,
  WAITING_ANSWER,
  openAskCalls,
  waitingForAnswer,
} from "../components/AgentChat";
import {
  TRAILS_KEPT,
  TRAIL_MAX,
  emptyProgress,
  foldTrail,
  toolRowStatus,
  withProgress,
} from "../components/agentProgress";
import { lineOf, useChat } from "../hooks/useChat";
import { AGENT_PROGRESS_EVENT, CHAT_EVENT } from "../ipc";
import type { ChatBinding } from "../hooks/useChat";
import type { AgentProgressEvent, ChatLine } from "../ipc";

// A controllable event bus (the human-rooms.test doctrine): every listener
// the hooks install lands here, so a test can push an event the way the
// Rust side does.
const { listeners, emit } = vi.hoisted(() => {
  const listeners = new Map<string, Set<(event: { payload: unknown }) => void>>();
  return {
    listeners,
    emit: (name: string, payload: unknown) => {
      for (const cb of listeners.get(name) ?? []) cb({ payload });
    },
  };
});

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, cb: (event: { payload: unknown }) => void) => {
    const own = listeners.get(name) ?? new Set();
    own.add(cb);
    listeners.set(name, own);
    return () => {
      own.delete(cb);
    };
  }),
}));

// The real module — its event names and types are what is under test — with
// the two verbs useChat speaks, answered without a bridge.
vi.mock("../ipc", async (importOriginal) => {
  const real = await importOriginal<typeof import("../ipc")>();
  return {
    ...real,
    api: {
      ...real.api,
      chatHistory: vi.fn(async (): Promise<ChatLine[]> => []),
      chatSend: vi.fn(async () => {}),
      agentRemoteStop: vi.fn(async () => {}),
    },
  };
});

const line = (id: number, sender: string, body: string, call?: string): ChatLine => ({
  id,
  ts_ms: id,
  sender,
  body,
  ...(call ? { fleet_call_id: call } : {}),
});

const box = (lines: ChatLine[], over: Partial<ChatBinding> = {}): ChatBinding => ({
  lines,
  sending: false,
  send: vi.fn(async () => {}),
  refresh: vi.fn(async () => {}),
  stop: vi.fn(async () => {}),
  stopState: "idle" as const,
  stopLost: false,
  cleared: new Set<number>(),
  clearView: vi.fn(),
  ...over,
});

const CALL = "agentdm-1759999999000-7";
const ask = line(1, "to-agent", "what's the weather in Lisbon", CALL);
const answer = line(2, "peer-agent", "18°C and sunny.", CALL);

const started: AgentProgressEvent = { kind: "started" };
const words = (text: string): AgentProgressEvent => ({ kind: "words", text });
const toolStart = (call: number, name: string, args = "{}"): AgentProgressEvent => ({
  kind: "tool_start",
  call,
  name,
  args,
});
const toolDone = (call: number, name: string, summary: string): AgentProgressEvent => ({
  kind: "tool_done",
  call,
  name,
  summary,
});

afterEach(cleanup);

describe("the store keeps every machine's trails in memory, by ask (pure)", () => {
  it("a batch joins its ask's trail under its machine, newest last", () => {
    const first = withProgress(emptyProgress(), {
      peer: "KEY-ONE",
      call: CALL,
      events: [started, words("I'll check a weather site.")],
    });
    const second = withProgress(first, {
      peer: "key-one",
      call: CALL,
      events: [toolStart(1, "open")],
    });
    expect([...(first.get("key-one")?.get(CALL) ?? [])]).toEqual([
      started,
      words("I'll check a weather site."),
    ]);
    expect([...(second.get("key-one")?.get(CALL) ?? [])]).toEqual([
      started,
      words("I'll check a weather site."),
      toolStart(1, "open"),
    ]);
    // Another ask, another trail; another machine, its own.
    const another = "agentdm-1759999999100-8";
    const both = withProgress(second, { peer: "KEY-ONE", call: another, events: [started] });
    expect(both.get("key-one")?.size).toBe(2);
    expect(both.get("key-one")?.get(another)).toEqual([started]);
    const elsewhere = withProgress(both, { peer: "KEY-TWO", call: CALL, events: [words("here")] });
    expect(elsewhere.get("key-two")?.get(CALL)).toEqual([words("here")]);
    expect(elsewhere.get("key-one")?.get(CALL)).toEqual(second.get("key-one")?.get(CALL));
  });

  it("a batch with no machine, no ask or nothing in it is nothing", () => {
    const store = emptyProgress();
    expect(withProgress(store, { peer: " ", call: CALL, events: [started] })).toBe(store);
    expect(withProgress(store, { peer: "KEY-ONE", call: "", events: [started] })).toBe(store);
    expect(withProgress(store, { peer: "KEY-ONE", call: CALL, events: [] })).toBe(store);
  });

  it("and it grows without no end: the newest events of one ask, the newest asks of one machine", () => {
    let store = emptyProgress();
    for (let i = 0; i < TRAIL_MAX + 30; i++) {
      store = withProgress(store, { peer: "KEY-ONE", call: CALL, events: [words(`step ${i}`)] });
    }
    const trail = [...(store.get("key-one")?.get(CALL) ?? [])];
    expect(trail).toHaveLength(TRAIL_MAX);
    expect(trail[0]).toEqual(words("step 30"));
    expect(trail.at(-1)).toEqual(words(`step ${TRAIL_MAX + 29}`));
    for (let i = 0; i < TRAILS_KEPT + 4; i++) {
      store = withProgress(store, { peer: "KEY-ONE", call: `agentdm-${i}`, events: [started] });
    }
    expect(store.get("key-one")?.size).toBe(TRAILS_KEPT);
    expect(store.get("key-one")?.has("agentdm-0")).toBe(false);
    expect(store.get("key-one")?.has(`agentdm-${TRAILS_KEPT + 3}`)).toBe(true);
    // The first ask's trail is among those let go.
    expect(store.get("key-one")?.has(CALL)).toBe(false);
    // An older ask asked of again is the newest again: the others give way
    // before it does.
    const revived = withProgress(store, { peer: "KEY-ONE", call: "agentdm-6", events: [words("again")] });
    const after = withProgress(revived, { peer: "KEY-ONE", call: "agentdm-late", events: [started] });
    expect(after.get("key-one")?.has("agentdm-6")).toBe(true);
    expect(after.get("key-one")?.has("agentdm-4")).toBe(false);
    expect([...(after.get("key-one")?.keys() ?? [])].at(-2)).toBe("agentdm-6");
  });
});

describe("a trail's rows (pure)", () => {
  it("the words and the thinking as they came, a tool call as one row that fills in", () => {
    const rows = foldTrail(
      [
        started,
        words("I'll check a weather site."),
        { kind: "thinking", text: "which one answers fastest" },
        toolStart(1, "open", '{"url":"https://weather.example"}'),
        toolDone(1, "open", "the page"),
        toolStart(2, "local_screenshot"),
      ],
      true,
    );
    expect(rows).toEqual([
      { kind: "words", text: "I'll check a weather site." },
      { kind: "thinking", text: "which one answers fastest" },
      {
        kind: "tool",
        call: 1,
        name: "open",
        args: '{"url":"https://weather.example"}',
        summary: "the page",
        state: "done",
      },
      { kind: "tool", call: 2, name: "local_screenshot", args: "{}", summary: "", state: "running" },
    ]);
    // The same call number twice in a turn: the newest open row is the one.
    const twice = foldTrail([toolStart(1, "a"), toolDone(1, "a", "one"), toolStart(1, "b"), toolDone(1, "b", "two")], true);
    expect(twice).toEqual([
      { kind: "tool", call: 1, name: "a", args: "{}", summary: "one", state: "done" },
      { kind: "tool", call: 1, name: "b", args: "{}", summary: "two", state: "done" },
    ]);
  });

  it("a result whose start never came stands on its own, complete", () => {
    expect(foldTrail([toolDone(3, "run_shell", "a.txt")], true)).toEqual([
      { kind: "tool", call: 3, name: "run_shell", args: "", summary: "a.txt", state: "done" },
    ]);
  });

  it("once the answer came, a row still open is closed — nothing says running past it", () => {
    const events = [started, toolStart(1, "local_wait"), toolStart(2, "open"), toolDone(2, "open", "the page")];
    expect(foldTrail(events, true).at(-1)).toMatchObject({ kind: "tool", call: 2, state: "done" });
    const closed = foldTrail(events, false);
    expect(closed[0]).toMatchObject({ kind: "tool", call: 1, state: "ended" });
    expect(closed[1]).toMatchObject({ kind: "tool", call: 2, state: "done" });
    expect(foldTrail([], false)).toEqual([]);
    expect(foldTrail([started], true)).toEqual([]);
  });

  it("what a tool row ends with", () => {
    const base = { kind: "tool" as const, call: 1, name: "x", args: "" };
    expect(toolRowStatus({ ...base, summary: "", state: "running" })).toBe("running…");
    expect(toolRowStatus({ ...base, summary: "a.txt", state: "done" })).toBe("a.txt");
    expect(toolRowStatus({ ...base, summary: "", state: "ended" })).toBe(
      "no result — the answer came first",
    );
    // A result that is nothing is still a result.
    expect(toolRowStatus({ ...base, summary: "", state: "done" })).toBe("");
  });
});

describe("which asks' trails are open", () => {
  it("each ask from its own line until its own answer — two may be out at once, and one's answer closes only its own", () => {
    const first = line(1, "to-agent", "first", "agentdm-1");
    const second = line(3, "to-agent", "second", "agentdm-3");
    expect([...openAskCalls([first, second])]).toEqual(["agentdm-1", "agentdm-3"]);
    expect([...openAskCalls([first, line(2, "peer-agent", "done", "agentdm-1"), second])]).toEqual([
      "agentdm-3",
    ]);
    // The newer one's answer closes the newer one alone — while the box's
    // own wait (the Stop, its sentence) ends with any answer, as before.
    const answered = [first, second, line(4, "peer-agent", "done", "agentdm-3")];
    expect([...openAskCalls(answered)]).toEqual(["agentdm-1"]);
    expect(waitingForAnswer(answered)).toBe(false);
    // Not sent: closed like an answered one.
    expect(openAskCalls([first, line(5, "agent-unsent", "was not sent: no chat", "agentdm-1")]).size).toBe(0);
    // An ask too old to carry an id has no trail to open, and an answer
    // with no id of its own closes nothing by name.
    expect(openAskCalls([line(6, "to-agent", "no id")]).size).toBe(0);
    expect([...openAskCalls([first, line(7, "peer-agent", "done")])]).toEqual(["agentdm-1"]);
  });
});

describe("the agent box draws the trail under the ask (0.23.0)", () => {
  const trails = new Map<string, readonly AgentProgressEvent[]>([
    [
      CALL,
      [
        started,
        words("I'll check a weather site."),
        toolStart(1, "open", '{"url":"https://weather.example"}'),
        toolDone(1, "open", "the page"),
        toolStart(2, "local_screenshot"),
      ],
    ],
  ]);
  const progress = new Map([[CALL, trails.get(CALL)!]]);

  it("while the answer is waited on: working…, the words, each call — the last one running", () => {
    const { container } = render(<AgentChat name="STUDY-PC" chat={box([ask], { progress })} />);
    const trail = screen.getByLabelText("What happens on that machine");
    expect(within(trail).getByText("working…")).toBeTruthy();
    expect(within(trail).getByText("I'll check a weather site.")).toBeTruthy();
    const tools = trail.querySelectorAll("[data-tool]");
    expect([...tools].map((t) => t.getAttribute("data-tool"))).toEqual(["open", "local_screenshot"]);
    expect(within(tools[0] as HTMLElement).getByText("the page")).toBeTruthy();
    expect(within(tools[0] as HTMLElement).getByText('{"url":"https://weather.example"}')).toBeTruthy();
    expect(within(tools[1] as HTMLElement).getByText("running…")).toBeTruthy();
    // After the ask's line, as the log reads top to bottom.
    const order = [...container.querySelectorAll(".chat-msg, .agent-trail")].map((el) =>
      el.classList.contains("agent-trail") ? "trail" : "line",
    );
    expect(order).toEqual(["line", "trail"]);
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
  });

  it("after the answer: the rows stay as the record, nothing says working or running", () => {
    render(<AgentChat name="STUDY-PC" chat={box([ask, answer], { progress })} />);
    const trail = screen.getByLabelText("What happens on that machine");
    expect(within(trail).queryByText("working…")).toBeNull();
    expect(screen.queryByText(WAITING_ANSWER)).toBeNull();
    expect(within(trail).getByText("no result — the answer came first")).toBeTruthy();
    expect(within(trail).queryByText("running…")).toBeNull();
    expect(screen.getByText("18°C and sunny.")).toBeTruthy();
    // The trail stands between the ask and its answer.
    const log = screen
      .getByLabelText("Agent on the remote machine")
      .querySelector(".conversation-log")!;
    const order = [...log.children].map((el) =>
      el.classList.contains("agent-trail") ? "trail" : "line",
    );
    expect(order).toEqual(["line", "trail", "line"]);
  });

  it("a machine that sent nothing — an older build, a short ask — draws no trail, and waits as before", () => {
    render(<AgentChat name="STUDY-PC" chat={box([ask])} />);
    expect(screen.queryByLabelText("What happens on that machine")).toBeNull();
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
    // …and a closed trail with nothing in it is nothing too: only "started"
    // came before the answer.
    cleanup();
    render(
      <AgentChat name="OLD-PC" chat={box([ask, answer], { progress: new Map([[CALL, [started]]]) })} />,
    );
    expect(screen.queryByLabelText("What happens on that machine")).toBeNull();
    expect(screen.getByText("18°C and sunny.")).toBeTruthy();
  });

  it("a Clear hides the ask's line, and its trail with it", () => {
    render(<AgentChat name="STUDY-PC" chat={box([ask], { progress, cleared: new Set([ask.id]) })} />);
    expect(screen.queryByLabelText("What happens on that machine")).toBeNull();
    // The wait is the thread's: still said.
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
  });

  it("two asks out in a row (a review's finding): each trail is open by its own ask", () => {
    const second = line(3, "to-agent", "and tomorrow?", "agentdm-9");
    const both = new Map<string, readonly AgentProgressEvent[]>([
      [CALL, [started, toolStart(1, "open")]],
      ["agentdm-9", [started]],
    ]);
    const trailsOf = (container: HTMLElement) =>
      [...container.querySelectorAll<HTMLElement>(".agent-trail")];
    // The first is still running while the second is out: both say so.
    const { container, rerender } = render(<AgentChat name="STUDY-PC" chat={box([ask, second], { progress: both })} />);
    expect(trailsOf(container).map((t) => within(t).queryByText("working…") !== null)).toEqual([true, true]);
    expect(within(trailsOf(container)[0]!).getByText("running…")).toBeTruthy();
    // The FIRST one's answer comes: its trail closes, the second's does not.
    rerender(
      <AgentChat
        name="STUDY-PC"
        chat={box([ask, second, line(4, "peer-agent", "18°C and sunny.", CALL)], { progress: both })}
      />,
    );
    expect(trailsOf(container).map((t) => within(t).queryByText("working…") !== null)).toEqual([false, true]);
    expect(within(trailsOf(container)[0]!).getByText("no result — the answer came first")).toBeTruthy();
  });

  it("the log follows a growing trail only while the person is at its end", () => {
    const of = (events: AgentProgressEvent[]) => box([ask], { progress: new Map([[CALL, events]]) });
    const { container, rerender } = render(<AgentChat name="STUDY-PC" chat={of([started])} />);
    const log = container.querySelector(".conversation-log") as HTMLElement;
    const scrollTo = vi.fn();
    log.scrollTo = scrollTo;
    // At the end (where a log starts): a new batch is followed.
    rerender(<AgentChat name="STUDY-PC" chat={of([started, words("one")])} />);
    expect(scrollTo).toHaveBeenCalledTimes(1);
    // Scrolled up to read what came: it stays where they put it.
    Object.defineProperty(log, "scrollHeight", { configurable: true, value: 1000 });
    Object.defineProperty(log, "clientHeight", { configurable: true, value: 300 });
    log.scrollTop = 400;
    fireEvent.scroll(log);
    scrollTo.mockClear();
    rerender(<AgentChat name="STUDY-PC" chat={of([started, words("one"), words("two")])} />);
    expect(scrollTo).not.toHaveBeenCalled();
    // Back at the end: followed again.
    log.scrollTop = 705;
    fireEvent.scroll(log);
    rerender(<AgentChat name="STUDY-PC" chat={of([started, words("one"), words("two"), words("three")])} />);
    expect(scrollTo).toHaveBeenCalledTimes(1);
  });
});

describe("the real thread (useChat), as the app shows it", () => {
  it("a line the backend tells the window keeps the ask's id", () => {
    expect(lineOf({ peer: "key-one", sender: "to-agent", body: "x", id: 1, ts_ms: 1, own: true, fleet_call_id: CALL })).toEqual({
      id: 1,
      ts_ms: 1,
      sender: "to-agent",
      body: "x",
      fleet_call_id: CALL,
    });
    // A line without one is as it always was — no empty key.
    expect(Object.keys(lineOf({ peer: "key-one", sender: "user", body: "x", id: 2, ts_ms: 2 }))).toEqual([
      "id",
      "ts_ms",
      "sender",
      "body",
    ]);
  });

  it("what arrives for a machine is that machine's trail, whoever is selected; nothing is asked of a conversation", async () => {
    const { result, rerender } = renderHook(({ key }: { key: string }) => useChat(key), {
      initialProps: { key: "KEY-TWO" },
    });
    expect(result.current.progress).toBeUndefined();
    // A task handed to KEY-ONE goes on while KEY-TWO is looked at.
    act(() => {
      emit(AGENT_PROGRESS_EVENT, { peer: "key-one", call: CALL, events: [started, words("looking")] });
      emit(AGENT_PROGRESS_EVENT, { peer: "KEY-TWO", call: "agentdm-2", events: [toolStart(1, "open")] });
    });
    expect(result.current.progress?.get("agentdm-2")).toEqual([toolStart(1, "open")]);
    expect(result.current.progress?.has(CALL)).toBe(false);
    rerender({ key: "key-one" });
    expect(result.current.progress?.get(CALL)).toEqual([started, words("looking")]);
    // The trail is not a line of the talk: the conversation did not move.
    expect(result.current.lines).toEqual([]);
  });

  it("an ask typed in the box keeps its id when the backend's own line takes the copy's place — the trail hangs under it", async () => {
    const { result } = renderHook(() => useChat("KEY-ONE"));
    // The conversation's lines were read first (as they are when the box
    // opens) — the copy typed after that is nobody's to wipe.
    await act(async () => {
      await result.current.refresh();
    });
    // Typed and sent: the box's copy, which has no id yet.
    await act(async () => {
      await result.current.send("what's the weather in Lisbon", true);
    });
    expect(result.current.lines).toHaveLength(1);
    expect(result.current.lines[0]!.fleet_call_id).toBeUndefined();
    // The backend's own line takes the copy's place, with the ask's id.
    act(() => {
      emit(CHAT_EVENT, {
        peer: "key-one",
        id: 1,
        ts_ms: 1,
        sender: "to-agent",
        body: "what's the weather in Lisbon",
        own: true,
        fleet_call_id: CALL,
      });
    });
    expect(result.current.lines).toEqual([ask]);
    expect(result.current.lines[0]!.id).toBe(1);
    act(() => {
      emit(AGENT_PROGRESS_EVENT, { peer: "key-one", call: CALL, events: [started, words("looking")] });
    });
    render(<AgentChat name="STUDY-PC" chat={result.current} />);
    expect(screen.getByText("looking")).toBeTruthy();
    expect(screen.getByText("working…")).toBeTruthy();
  });
});
