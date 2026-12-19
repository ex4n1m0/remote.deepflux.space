/** A talk with a machine's agent, on the machine's page (ADR-019 step 3,
 * jsdom + testing-library). A machine of THIS room answers its agent box
 * with no screen session: the message travels as a direct message between
 * the two chat nodes, over this machine's room chat. So the page of such a
 * machine shows the agent box whenever the room chat is up, one line while
 * it is not, and neither the session-only "Agent" verb nor the pairing-based
 * human conversation. A message that could not be sent says so under the
 * box and comes back. And the room pane never shows a line of another room
 * — a direct message is not the room's.
 *
 * The doubles are the room-gate.test ones (see that file's note). */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import {
  AgentChat,
  WAITING_ANSWER,
  agentLineWho,
  waitingForAnswer,
} from "../components/AgentChat";
import { machineTalk, TALK_WAITING } from "../components/machineTalk";
import { isOfMachine, withLine } from "../hooks/useChat";
import { api } from "../ipc";
import type { ChatBinding } from "../hooks/useChat";
import type { ChatLine } from "../ipc";
import { useHumanRooms } from "../hooks/useHumanRooms";
import type { AccountMachine, HumanRoomState, PairingInfo, SwarmState } from "../types";

// A controllable event bus (the human-rooms.test doctrine): every listener
// the hooks install lands here, so a test can push a state the way the Rust
// side does.
const { listeners, emit } = vi.hoisted(() => {
  // ADR-019 step 4: every listener of a name is kept, and an unlisten
  // removes only its own — as the real bridge does. (Keyed by name alone,
  // the re-subscription of a hook deleted the new listener with the old.)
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

vi.mock("@tauri-apps/api/app", () => ({
  getVersion: vi.fn(async () => {
    throw new Error("no bridge");
  }),
}));

vi.mock("../ipc", () => ({
  api: {
    // No bridge: the mount-time pulls reject and every hook keeps its
    // empty state. The swarm state, the room state and the verbs are set
    // per test.
    getIdentity: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    getSettings: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    engineStatus: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    agentStatus: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    // ADR-020 "Agent Listens": no machine listens unless a test says so.
    agentListenList: vi.fn(async () => []),
    agentListenSet: vi.fn(async () => []),
    accountDirectoryMachines: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    updateState: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    roomsState: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    roomsJoin: vi.fn(async () => {}),
    roomsLeave: vi.fn(async () => {}),
    roomsSend: vi.fn(async () => {}),
    roomsRotate: vi.fn(async () => {}),
    chatHistory: vi.fn(async () => []),
    chatSend: vi.fn(async () => {}),
    pairingsList: vi.fn(async () => []),
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(async () => {}),
    accountSignup: vi.fn(async () => {}),
    accountLogout: vi.fn(async () => {}),
  },
  EVENT: {
    state: "engine://state",
    consent: "engine://consent",
    sessionEstablished: "engine://session-established",
    sessionEnded: "engine://session-ended",
    peer: "engine://peer",
    caps: "engine://caps",
    diagnostics: "engine://diagnostics",
    error: "engine://error",
    info: "engine://info",
  },
  ASSISTANT_EVENT: {
    message: "assistant://message",
    tool: "assistant://tool",
    busy: "assistant://busy",
    done: "assistant://done",
    error: "assistant://error",
    confirm: "assistant://confirm",
    confirmDone: "assistant://confirm-done",
  },
  CHAT_EVENT: "engine://chat",
  UPDATE_EVENT: "update://state",
  SWARM_EVENT: "swarm://state",
  ACCOUNT_DIRECTORY_EVENT: "app://account-directory",
  HUMAN_ROOM_STATE_EVENT: "human-chat://state",
  HUMAN_ROOM_MESSAGE_EVENT: "human-chat://message",
  HUMAN_ROOM_LOG_EVENT: "human-chat://log",
}));
const joined: SwarmState = {
  status: "joined",
  installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2",
  session_expires_at_ms: Date.now() + 12 * 60 * 60 * 1000,
  account: { user_name: "someone", display_name: "Someone" },
};

/** A room state as the Rust side reports it. */
const room = (over: Partial<HumanRoomState> = {}): HumanRoomState => ({
  joined: false,
  room: null,
  epoch: 0,
  we_are_host: false,
  status: "idle",
  peers: [],
  my_peer: null,
  presence_linked: false,
  online: 0,
  error: null,
  room_set: false,
  room_id: null,
  ...over,
});

/** In the room, hosting it. */
const roomJoined = room({
  room_set: true,
  room_id: "ab".repeat(32),
  joined: true,
  status: "hosting",
  room: "ab".repeat(32),
  epoch: 1,
  we_are_host: true,
  my_peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS",
});

/** Tauri's test bridge: `window.__TAURI_INTERNALS__` with the event plugin
 * answered in-page (see the account-gate.test note for why both doubles
 * are needed). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.roomsJoin).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.roomsLeave).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.roomsSend).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.roomsRotate).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountLogin).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountSignup).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountLogout).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});


const self: AccountMachine = {
  installation_id: "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1",
  label: "ZRTZ3080",
  last_seen_at_ms: 1,
  signaling_device_id: "02375c66e2ac993d",
  is_self: true,
};
const laptop: AccountMachine = {
  installation_id: "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq",
  label: "LAPTOP",
  last_seen_at_ms: Date.now(),
  signaling_device_id: "11275e319b21a48c",
  is_self: false,
};

describe("machineTalk — what a machine's page carries", () => {
  const of = (inRoom: boolean | undefined, sessionLive: boolean, roomChatUp: boolean) =>
    machineTalk({ inRoom, sessionLive, roomChatUp });

  it("a machine of this room: the agent box over the room's chat, with no session", () => {
    expect(of(true, false, true)).toEqual({ kind: "agent", over: "room" });
  });

  it("the same machine in a live session: the agent box rides the session", () => {
    expect(of(true, true, true)).toEqual({ kind: "agent", over: "session" });
    expect(of(true, true, false)).toEqual({ kind: "agent", over: "session" });
  });

  it("a machine of this room while this machine's room chat is not up: one line, and no human conversation", () => {
    expect(of(true, false, false)).toEqual({ kind: "waiting" });
    expect(TALK_WAITING).toBe("answers once this room's chat is up.");
  });

  it("a machine of this room that is PAIRED too (the usual case after one Control) is a machine of this room", () => {
    expect(of(true, false, true)).toEqual({ kind: "agent", over: "room" });
  });

  it("any other machine: the human conversation, and the agent box only in a session", () => {
    expect(of(false, false, true)).toEqual({ kind: "conversation" });
    expect(of(undefined, false, true)).toEqual({ kind: "conversation" });
    expect(of(false, true, false)).toEqual({ kind: "agent", over: "session" });
  });
});

describe("AgentChat — a message that could not be sent", () => {
  const binding = (send: (text: string, toAgent?: boolean) => Promise<void>) => ({
    lines: [],
    sending: false,
    send,
    refresh: vi.fn(async () => {}),
  });
  const type = (text: string) => {
    const input = screen.getByLabelText("Instruction for their assistant") as HTMLInputElement;
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };

  it("says why under the box, keeps the text, and clears on the next try", async () => {
    const send = vi.fn(async (_text: string, _toAgent?: boolean): Promise<void> => {
      throw new Error("that machine has not joined this room's chat yet — try again in a minute");
    });
    render(<AgentChat name="LAPTOP" chat={binding(send)} />);
    type("open Notepad");
    const line = await screen.findByRole("alert");
    expect(line.textContent).toBe(
      "that machine has not joined this room's chat yet — try again in a minute",
    );
    // The text came back, to send again.
    const input = screen.getByLabelText("Instruction for their assistant") as HTMLInputElement;
    expect(input.value).toBe("open Notepad");
    expect(screen.queryByText("open Notepad")).toBeNull();
    // The next try that goes out clears it.
    send.mockImplementationOnce(async () => {});
    type("open Notepad");
    await waitFor(() => expect(screen.queryByRole("alert")).toBeNull());
  });

  it("a rejection that is not an Error is shown as its text", async () => {
    render(
      <AgentChat
        name="LAPTOP"
        chat={binding(vi.fn(async () => Promise.reject("their assistant only answers during a session")))}
      />,
    );
    type("run this");
    expect((await screen.findByRole("alert")).textContent).toBe(
      "their assistant only answers during a session",
    );
  });
});

describe("a machine's page in the app (ADR-019 step 3)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const agentBox = () => screen.queryByLabelText("Assistant on the remote machine");
  const humanBox = () => screen.queryByLabelText("Chat message");
  const waitingLine = () => screen.queryByText(`LAPTOP ${TALK_WAITING}`);

  /** Signed in, in a room, with LAPTOP in the room's machine list; its page is open. */
  const roomApp = async (roomState: HumanRoomState = roomJoined) => {
    vi.mocked(api.roomsState).mockResolvedValue(roomState);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue([self, laptop]);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
  };

  it("a machine of this room: its agent box is on its page with no session — no Agent verb, no human conversation", async () => {
    await roomApp();
    expect(agentBox()).toBeTruthy();
    expect(screen.getByText("LAPTOP's assistant")).toBeTruthy();
    expect(screen.getByText("Tell LAPTOP's assistant what to do.")).toBeTruthy();
    const actions = document.querySelector(".machine-actions") as HTMLElement;
    // The session-only verb is gone: the box is right there. Control stays.
    expect(within(actions).queryByRole("button", { name: "Agent" })).toBeNull();
    expect(within(actions).getByRole("button", { name: "Control" })).toBeTruthy();
    // People in a room talk in the room: no pairing-based conversation here.
    expect(humanBox()).toBeNull();
    expect(waitingLine()).toBeNull();
  });

  it("a machine of this room that is paired too (after one Control) has the box with no session", async () => {
    vi.mocked(api.pairingsList).mockResolvedValue([
      { code: "11275e319b21a48c", created_ms: 1, pending_ack: false, role: "controller", name: "LAPTOP" },
    ]);
    try {
      await roomApp();
      expect(agentBox()).toBeTruthy();
      expect(humanBox()).toBeNull();
      const actions = document.querySelector(".machine-actions") as HTMLElement;
      expect(within(actions).queryByRole("button", { name: "Agent" })).toBeNull();
      expect(within(actions).getByRole("button", { name: "Control" })).toBeTruthy();
    } finally {
      vi.mocked(api.pairingsList).mockResolvedValue([]);
    }
  });

  it("typing in that box reaches chat_send with the agent flag — the direct message", async () => {
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
    await roomApp();
    const input = within(agentBox()!).getByLabelText("Instruction for their assistant");
    fireEvent.change(input, { target: { value: "empty the recycle bin" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(api.chatSend).toHaveBeenCalledWith("11275e319b21a48c", "empty the recycle bin", true),
    );
    expect(within(agentBox()!).queryByRole("alert")).toBeNull();
    expect(within(agentBox()!).getByText("you → their assistant")).toBeTruthy();
  });

  it("a refusal is said in the box, and the text stays", async () => {
    vi.mocked(api.chatSend)
      .mockReset()
      .mockRejectedValue(new Error("that machine has not joined this room's chat yet — try again in a minute"));
    await roomApp();
    const input = within(agentBox()!).getByLabelText("Instruction for their assistant");
    fireEvent.change(input, { target: { value: "hello" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect((await within(agentBox()!).findByRole("alert")).textContent).toBe(
      "that machine has not joined this room's chat yet — try again in a minute",
    );
  });

  it("while this machine's room chat is not up, the page says so in one line and has no box", async () => {
    await roomApp({ ...roomJoined, room: null, status: "connecting" });
    expect(agentBox()).toBeNull();
    expect(humanBox()).toBeNull();
    const line = waitingLine();
    expect(line).toHaveProperty("tagName", "P");
    expect(line?.getAttribute("role")).toBe("status");
  });

  it("when the room chat comes up, the box appears by itself", async () => {
    await roomApp({ ...roomJoined, room: null, status: "connecting" });
    expect(agentBox()).toBeNull();
    expect(waitingLine()).toBeTruthy();
    act(() => emit("human-chat://state", roomJoined));
    expect(agentBox()).toBeTruthy();
    expect(waitingLine()).toBeNull();
  });
});

// ADR-019 step 4 — the owner's ruling of 2026-12-12: sharing is about the
// screen only. A machine of this room that shares no screen is a machine of
// the room like any other: one row, a page with the agent box, and no
// Control. It is addressed by its installation id.
describe("a machine of this room that shares no screen (ADR-019 step 4)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const agentBox = () => screen.queryByLabelText("Assistant on the remote machine");
  /** Its key: an installation id with an L in it — base58 keeps its case. */
  const key = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
  const bare: AccountMachine = {
    installation_id: key,
    label: "STUDY-PC",
    last_seen_at_ms: Date.now(),
    signaling_device_id: null,
    is_self: false,
  };
  const type = (text: string) => {
    const input = within(agentBox()!).getByLabelText("Instruction for their assistant");
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };
  /** Signed in, in the room, with STUDY-PC in the room's machine list; its
   * page is opened from the rail. */
  const open = async (pairings: PairingInfo[] = []) => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue([self, bare]);
    vi.mocked(api.pairingsList).mockResolvedValue(pairings);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: "STUDY-PC" }));
    await screen.findByRole("heading", { name: "STUDY-PC" });
  };

  beforeEach(() => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
  });

  it("has a row and a page with the agent box — and no Control and no code", async () => {
    await open();
    expect(within(rail()).getByText("STUDY-PC")).toBeTruthy();
    expect(within(rail()).queryByRole("button", { name: "Control STUDY-PC" })).toBeNull();
    expect(agentBox()).toBeTruthy();
    expect(screen.getByText("STUDY-PC's assistant")).toBeTruthy();
    // In place of the code chip: said that it shares no screen.
    expect(screen.getByText("no screen")).toBeTruthy();
    expect(document.querySelector(".machine-head .code-chip")).toBeNull();
    const actions = document.querySelector(".machine-actions") as HTMLElement;
    expect(within(actions).queryByRole("button", { name: "Control" })).toBeNull();
    expect(within(actions).queryByRole("button", { name: "Agent" })).toBeNull();
  });

  it("its talk goes by its installation id, as the machine spells it", async () => {
    await open();
    expect(api.chatHistory).toHaveBeenCalledWith(key);
    type("what is your uptime");
    await waitFor(() => expect(api.chatSend).toHaveBeenCalledWith(key, "what is your uptime", true));
    expect(within(agentBox()!).queryByRole("alert")).toBeNull();
  });

  it("a machine that STOPPED sharing keeps its pairing's row: one row, trusted, no Control, Forget kept", async () => {
    await open([
      {
        code: "11275e319b21a48c",
        created_ms: 1,
        pending_ack: false,
        role: "controller",
        name: "STUDY-PC",
        account_installation: key,
      },
    ]);
    expect(await within(rail()).findAllByRole("button", { name: "STUDY-PC" })).toHaveLength(1);
    expect(within(rail()).queryByRole("button", { name: "Control STUDY-PC" })).toBeNull();
    expect(rail().querySelector(".trusted-shield")).toBeTruthy();
    // …and said to share no screen: the assistant is the way to it.
    expect(rail().querySelector('.dir-tag[title^="Shares no screen"]')).toBeTruthy();
    // The code it no longer shares is not shown; the pairing can still be forgotten.
    expect(document.querySelector(".machine-head .code-chip")).toBeNull();
    expect(within(rail()).queryByText("11275e319b21a48c")).toBeNull();
    expect(screen.getByRole("button", { name: "Forget STUDY-PC" })).toBeTruthy();
    expect(agentBox()).toBeTruthy();
  });

  it("their assistant's ask to ours is in the box, said to be the assistant's; our own ask is never shown twice", async () => {
    const peer = key.toLowerCase(); // the backend names the machine in lower case
    vi.mocked(api.chatSend).mockImplementationOnce(async () => {
      // The backend tells the window about our own line as the command
      // returns — it can land before or after the box's own copy.
      act(() =>
        emit("engine://chat", { peer, id: 501, ts_ms: 1, sender: "to-agent", body: "ping", own: true }),
      );
    });
    await open();
    type("ping");
    await waitFor(() => expect(within(agentBox()!).getAllByText("ping")).toHaveLength(1));
    expect(within(agentBox()!).getByText("you → their assistant")).toBeTruthy();
    act(() =>
      emit("engine://chat", { peer, id: 502, ts_ms: 2, sender: "agent-ask", body: "and you — uptime?" }),
    );
    expect(within(agentBox()!).getByText("their assistant → your assistant")).toBeTruthy();
    expect(within(agentBox()!).getByText("and you — uptime?")).toBeTruthy();
    // Another machine's line is not this page's.
    act(() =>
      emit("engine://chat", { peer: "11275e319b21a48c", id: 503, ts_ms: 3, sender: "agent", body: "theirs" }),
    );
    expect(within(agentBox()!).queryByText("theirs")).toBeNull();
  });
});

describe("the agent box names who each line is from (ADR-019 step 4)", () => {
  const lines = [
    { id: 1, ts_ms: 1, sender: "to-agent", body: "free some disk space" },
    { id: 2, ts_ms: 2, sender: "peer-agent", body: "done: freed 2 GB" },
    { id: 3, ts_ms: 3, sender: "peer-agent-ask", body: "and my printer?" },
    { id: 4, ts_ms: 4, sender: "agent-answer", body: "it is offline" },
    // A person's ask and our assistant's answer to it: the human
    // conversation's, not the box's.
    { id: 5, ts_ms: 5, sender: "peer-user", body: "open Notepad" },
    { id: 6, ts_ms: 6, sender: "agent", body: "opened it" },
  ];
  const chat = { lines, sending: false, send: vi.fn(async () => {}), refresh: vi.fn(async () => {}) };

  it("the assistants' exchange is the box's, each line said to be whose it is", () => {
    const { container } = render(<AgentChat name="STUDY-PC" chat={chat} />);
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual([
      "you → their assistant",
      "their assistant",
      "their assistant → your assistant",
      "your assistant → theirs",
    ]);
    expect(screen.queryByText("open Notepad")).toBeNull();
    expect(screen.queryByText("opened it")).toBeNull();
    // Arrivals come in, our lines go out.
    expect([...container.querySelectorAll(".chat-msg")].map((m) => m.className)).toEqual([
      "chat-msg outgoing agent",
      "chat-msg incoming agent",
      "chat-msg incoming agent",
      "chat-msg outgoing agent",
    ]);
  });

  it("every word of the box has its name, and one it does not know reads as their assistant's", () => {
    expect(agentLineWho("to-agent")).toBe("you → their assistant");
    expect(agentLineWho("peer-agent")).toBe("their assistant");
    expect(agentLineWho("peer-agent-ask")).toBe("their assistant → your assistant");
    expect(agentLineWho("agent-answer")).toBe("your assistant → theirs");
    expect(agentLineWho("agent-unsent")).toBe("not sent");
    expect(agentLineWho("something-new")).toBe("their assistant");
  });

  it("an ask of this machine's that never went out is in the box, said so — and is no answer", () => {
    // ADR-019 step 4 (a review finding): the first cut showed that line in
    // no pane, and the ask above it looked open for ever.
    const closed = {
      lines: [
        { id: 1, ts_ms: 1, sender: "to-agent", body: "check the printer" },
        {
          id: 2,
          ts_ms: 2,
          sender: "agent-unsent",
          body: "was not sent: that machine's agent was not reached while the ask was good for",
        },
      ],
      sending: false,
      send: vi.fn(async () => {}),
      refresh: vi.fn(async () => {}),
    };
    const { container } = render(<AgentChat name="STUDY-PC" chat={closed} />);
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual([
      "you → their assistant",
      "not sent",
    ]);
    expect(container.querySelectorAll(".chat-msg.unsent")).toHaveLength(1);
    expect(within(container).getByText(/was not sent: that machine's agent/)).toBeTruthy();
  });
});

describe("the box says while this machine waits for an answer (ADR-019 step 4)", () => {
  const ask: ChatLine = { id: 1, ts_ms: 1, sender: "to-agent", body: "free some disk space" };
  const line = (id: number, sender: string, body: string): ChatLine => ({ id, ts_ms: id, sender, body });
  const box = (lines: ChatLine[]): ChatBinding => ({
    lines,
    sending: false,
    send: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
  });

  it("from this machine's own ask until their assistant's answer", () => {
    expect(waitingForAnswer([])).toBe(false);
    expect(waitingForAnswer([ask])).toBe(true);
    expect(waitingForAnswer([ask, line(2, "peer-agent", "done: freed 2 GB")])).toBe(false);
    // Their assistant's "not taken" is an answer too.
    expect(waitingForAnswer([ask, line(2, "peer-agent", "this machine's assistant is busy…")])).toBe(
      false,
    );
    // The assistants' own exchange in between is neither.
    expect(
      waitingForAnswer([
        ask,
        line(3, "peer-agent-ask", "and my printer?"),
        line(4, "agent-answer", "it is offline"),
      ]),
    ).toBe(true);
    // An ask that never went out waits for nothing.
    expect(waitingForAnswer([ask, line(5, "agent-unsent", "was not sent: x")])).toBe(false);
    // A person's line is not the box's.
    expect(waitingForAnswer([ask, line(6, "user", "hello"), line(7, "peer-user", "hi")])).toBe(true);
  });

  it("is one line under the box, and it goes when the answer comes", () => {
    const { rerender } = render(<AgentChat name="STUDY-PC" chat={box([ask])} />);
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
    rerender(
      <AgentChat name="STUDY-PC" chat={box([ask, line(2, "peer-agent", "done: freed 2 GB")])} />,
    );
    expect(screen.queryByText(WAITING_ANSWER)).toBeNull();
  });
});

describe("a conversation line that arrives (useChat)", () => {
  const own = { peer: "abcd", id: 2, ts_ms: 2, sender: "to-agent", body: "ping", own: true };

  it("is of the machine when the key matches either spelling of it", () => {
    const key = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
    expect(isOfMachine({ peer: key.toLowerCase(), id: 1, ts_ms: 1, sender: "user", body: "x" }, key)).toBe(true);
    expect(isOfMachine({ peer: key, id: 1, ts_ms: 1, sender: "user", body: "x" }, ` ${key.toLowerCase()} `)).toBe(true);
    expect(isOfMachine({ peer: "11275e319b21a48c", id: 1, ts_ms: 1, sender: "user", body: "x" }, key)).toBe(false);
    expect(isOfMachine({ peer: key.slice(0, 20), id: 1, ts_ms: 1, sender: "user", body: "x" }, key)).toBe(false);
  });

  it("an arrival is kept as theirs, a line of ours as ours, the same line only once", () => {
    const arrival = withLine([], { peer: "abcd", id: 1, ts_ms: 1, sender: "agent-ask", body: "and you?" });
    expect(arrival).toEqual([{ id: 1, ts_ms: 1, sender: "peer-agent-ask", body: "and you?" }]);
    expect(withLine(arrival, { peer: "abcd", id: 1, ts_ms: 1, sender: "agent-ask", body: "and you?" })).toBe(arrival);
    expect(withLine(arrival, own, [])).toEqual([
      { id: 1, ts_ms: 1, sender: "peer-agent-ask", body: "and you?" },
      { id: 2, ts_ms: 2, sender: "to-agent", body: "ping" },
    ]);
  });

  it("this machine's own line replaces the copy the box typed — that copy, by its id, and no other", () => {
    const typed = [{ id: -1, ts_ms: 1, sender: "to-agent", body: "ping" }];
    expect(withLine(typed, own, [-1])).toEqual([{ id: 2, ts_ms: 2, sender: "to-agent", body: "ping" }]);
    // The same text in a person's line is no copy of it.
    const persons = [{ id: -1, ts_ms: 1, sender: "user", body: "ping" }];
    expect(withLine(persons, own, [-1])).toHaveLength(2);
    // A copy that is not named is no copy: the line stands beside it.
    expect(withLine(typed, own)).toHaveLength(2);
    // ADR-019 step 4 (a review of the fixes): the backend kept less of the
    // text than was typed — the copy that says more is still its copy…
    const long = { id: -7, ts_ms: 1, sender: "user", body: "a long instruction, of which the backend kept a part" };
    const part = long.body.slice(0, 20);
    expect(withLine([long], { peer: "abcd", id: 6, ts_ms: 2, sender: "user", body: part, own: true }, [-7])).toEqual([
      { id: 6, ts_ms: 2, sender: "user", body: part },
    ]);
    // …but a copy that says exactly the text wins over one that says more.
    const exact = { id: -8, ts_ms: 1, sender: "user", body: "run ls" };
    expect(
      withLine([long, exact], { peer: "abcd", id: 7, ts_ms: 2, sender: "user", body: "run ls", own: true }, [-7, -8]),
    ).toEqual([long, { id: 7, ts_ms: 2, sender: "user", body: "run ls" }]);
    // An empty line takes the place of no copy.
    expect(
      withLine([long], { peer: "abcd", id: 8, ts_ms: 2, sender: "user", body: "", own: true }, [-7]),
    ).toHaveLength(2);
    // Two identical sends are two lines (a review finding of step 4): the
    // second's own line takes the second copy's place, never the first's.
    const twice = [
      { id: 7, ts_ms: 1, sender: "to-agent", body: "ping" },
      { id: -2, ts_ms: 2, sender: "to-agent", body: "ping" },
    ];
    expect(withLine(twice, { ...own, id: 8 }, [-1, -2])).toEqual([
      { id: 7, ts_ms: 1, sender: "to-agent", body: "ping" },
      { id: 8, ts_ms: 2, sender: "to-agent", body: "ping" },
    ]);
    // A line of ours that is no ask — the one that says an ask never went
    // out — is a line of its own, whatever copy is waiting.
    const closed = withLine(
      twice,
      { ...own, id: 9, sender: "agent-unsent", body: "was not sent: x" },
      [-2],
    );
    expect(closed).toHaveLength(3);
    expect(closed[2].sender).toBe("agent-unsent");
  });
});

describe("the room pane shows only the room's lines", () => {
  it("useHumanRooms drops a message of another room — a direct message is never the room's", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.room).toBe(roomJoined.room));
    act(() => {
      emit("human-chat://message", {
        room: roomJoined.room,
        sender: "12D3KooWSomeone",
        body: "in the room",
        mine: false,
        epoch: 1,
        via_site: false,
      });
      emit("human-chat://message", {
        room: "00".repeat(16),
        sender: "12D3KooWSomeone",
        body: "a direct message",
        mine: false,
        epoch: 1,
        via_site: false,
      });
    });
    expect(result.current.messages.map((m) => m.body)).toEqual(["in the room"]);
  });
});
