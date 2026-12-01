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
import { AgentChat } from "../components/AgentChat";
import { machineTalk, TALK_WAITING } from "../components/machineTalk";
import { api } from "../ipc";
import { useHumanRooms } from "../hooks/useHumanRooms";
import type { AccountMachine, HumanRoomState, SwarmState } from "../types";

// A controllable event bus (the human-rooms.test doctrine): every listener
// the hooks install lands here, so a test can push a state the way the Rust
// side does.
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
