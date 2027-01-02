/** A talk with a machine's agent, on the machine's view (ADR-019 step 3;
 * the owner's design of 2026-12-26, jsdom + testing-library). A machine of
 * the account answers its agent box over this machine's room chat: the
 * message travels as a direct message between the two chat nodes. So the
 * view of such a machine is its name and state, the private chat with its
 * person (private-chat.test holds that pane's own), and — the right pane —
 * its Arzak box whenever the room chat is up, one line in the column's
 * place while it is not; nothing else (ADR-020: the remote-control engine
 * is gone, so no Control, no "Show screen", no Agent dial, no code). A
 * message that could not be sent says so under the box and comes back.
 * And the room pane never shows a line of another room — a direct message
 * is not the room's.
 *
 * The doubles are the account-gate.test ones (see that file's note). */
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
import { isOfMachine, useChat, withLine } from "../hooks/useChat";
import { api } from "../ipc";
import type { ChatBinding } from "../hooks/useChat";
import type { ChatLine } from "../ipc";
import { useHumanRooms } from "../hooks/useHumanRooms";
import type { AccountMachine, HumanRoomState, SwarmState } from "../types";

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
    agentStatus: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    // 0.21.0: the verbs this release added — Stop here, Stop on another
    // computer, Remove a computer, and the reset a sign-out is followed by.
    agentStop: vi.fn(async () => {}),
    agentRemoteStop: vi.fn(async () => {}),
    agentReset: vi.fn(async () => {}),
    accountRemoveMachine: vi.fn(async () => {}),
    accountDirectoryMachines: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    updateState: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    roomsState: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    roomsSend: vi.fn(async () => {}),
    roomsRotate: vi.fn(async () => {}),
    chatHistory: vi.fn(async (_code: string): Promise<ChatLine[]> => []),
    chatSend: vi.fn(async () => {}),
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(async () => {}),
    accountSignup: vi.fn(async () => {}),
    accountLogout: vi.fn(async () => {}),
    // ADR-025: no bridge — no jobs, no peers (the App-level hook pulls).
    commanderJobs: vi.fn(async () => []),
    commanderPeers: vi.fn(async () => []),
    commanderScreenshot: vi.fn(async () => {}),
    accountOrderUpdate: vi.fn(async () => {}),
  },
  EVENT: { info: "engine://info" },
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
  CHAT_EVENT: "engine://chat",
  AGENT_PROGRESS_EVENT: "engine://agent-progress",
  UPDATE_EVENT: "update://state",
  SWARM_EVENT: "swarm://state",
  ACCOUNT_DIRECTORY_EVENT: "app://account-directory",
  HUMAN_ROOM_STATE_EVENT: "human-chat://state",
  HUMAN_ROOM_MESSAGE_EVENT: "human-chat://message",
  HUMAN_ROOM_LOG_EVENT: "human-chat://log",
  COMMANDER_EVENT: {
    jobs: "commander://jobs",
    peer: "commander://peer",
    remoteActive: "commander://remote-active",
  },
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

/** The agent box on LAPTOP's REAL thread (useChat) — the one hook, as the
 *  app holds it — for the tests of what that thread remembers. */
function LiveBox() {
  const chat = useChat(laptop.signaling_device_id);
  return <AgentChat name="LAPTOP" chat={chat} />;
}

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.roomsSend).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.roomsRotate).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountLogin).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountSignup).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountLogout).mockReset().mockResolvedValue(undefined);
  // 0.21.0: the machine's talk and its Stop start clean in every test —
  // no history, no stop of the one before.
  vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
  vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.agentRemoteStop).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
  // A test that fakes the clock puts it back itself; a test that got stuck
  // mid-way must not leave it faked for the ones after.
  vi.useRealTimers();
});

const self: AccountMachine = {
  installation_id: "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1",
  label: "ZRTZ3080",
  last_seen_at_ms: 1,
  signaling_device_id: "02375c66e2ac993d",
  is_self: true,
  app_version: null,
  update_order: null,
};
const laptop: AccountMachine = {
  installation_id: "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq",
  label: "LAPTOP",
  last_seen_at_ms: Date.now(),
  signaling_device_id: "11275e319b21a48c",
  is_self: false,
  app_version: null,
  update_order: null,
};

describe("machineTalk — what a machine's page carries", () => {
  const of = (roomChatUp: boolean) => machineTalk({ roomChatUp });

  it("this machine's room chat up: the agent box, over the room's chat", () => {
    expect(of(true)).toEqual({ kind: "agent" });
  });

  it("while this machine's room chat is not up: one line, and no box", () => {
    expect(of(false)).toEqual({ kind: "waiting" });
    expect(TALK_WAITING).toBe("answers once this room's chat is up.");
  });
});

describe("AgentChat — a message that could not be sent", () => {
  const binding = (send: (text: string, toAgent?: boolean) => Promise<void>) => ({
    lines: [],
    sending: false,
    send,
    refresh: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    stopState: "idle" as const,
    stopLost: false,
    cleared: new Set<number>(),
    clearView: vi.fn(),
  });
  const type = (text: string) => {
    const input = screen.getByLabelText("Instruction for their agent") as HTMLInputElement;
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
    const input = screen.getByLabelText("Instruction for their agent") as HTMLInputElement;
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
        chat={binding(vi.fn(async () => Promise.reject("their agent only answers during a session")))}
      />,
    );
    type("run this");
    expect((await screen.findByRole("alert")).textContent).toBe(
      "their agent only answers during a session",
    );
  });
});

describe("a machine's page in the app (ADR-019 step 3)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const agentBox = () => screen.queryByLabelText("Agent on the remote machine");
  const waitingLine = () => screen.queryByText(`LAPTOP ${TALK_WAITING}`);

  /** Signed in, the account's chat up, with LAPTOP in the account's machine list. */
  const accountApp = async (roomState: HumanRoomState = roomJoined, machines = [self, laptop]) => {
    vi.mocked(api.roomsState).mockResolvedValue(roomState);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue(machines);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
  };
  const roomApp = async (roomState: HumanRoomState = roomJoined) => accountApp(roomState);

  it("a picked machine's view is its name and state, the private chat with its person, and its Arzak on the right (the owner, 2026-12-26)", async () => {
    await roomApp();
    expect(screen.getByRole("heading", { name: "LAPTOP" })).toBeTruthy();
    // Online: the account's list saw it now.
    expect(screen.getByText("online")).toBeTruthy();
    // The middle: the private chat with the person at it — the agent's
    // traffic is not this pane's.
    expect(screen.getByLabelText("Private chat with LAPTOP")).toBeTruthy();
    expect(screen.getByText("the person at LAPTOP")).toBeTruthy();
    // The right: that machine's Arzak (moved over from the page).
    expect(agentBox()).toBeTruthy();
    expect(screen.getByText("Arzak on LAPTOP")).toBeTruthy();
    expect(screen.getByText("Tell LAPTOP's agent what to do.")).toBeTruthy();
    // The engine's verbs are gone from the page…
    expect(screen.queryByRole("button", { name: "Control" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Show screen" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Agent" })).toBeNull();
    expect(screen.queryByRole("button", { name: /^Forget/ })).toBeNull();
    // …and so is everything that addressed a screen: no machine code, no
    // copy chip, no "no screen" chip — not even an action block.
    expect(document.querySelector(".machine-actions")).toBeNull();
    expect(document.querySelector(".machine-head .code, .machine-head .code-chip")).toBeNull();
    expect(screen.queryByLabelText("Copy machine code")).toBeNull();
    expect(screen.queryByText("no screen")).toBeNull();
    expect(screen.queryByText(laptop.signaling_device_id!)).toBeNull();
    expect(waitingLine()).toBeNull();
  });

  it("a machine the account has not seen for a while is said to be offline", async () => {
    await accountApp(roomJoined, [self, { ...laptop, last_seen_at_ms: 1 }]);
    expect(screen.getByText("offline")).toBeTruthy();
    expect(screen.queryByText("online")).toBeNull();
    expect(agentBox()).toBeTruthy();
  });

  it("the screenshot button asks THAT machine for its picture; a failure is one line (the owner, 2026-12-21)", async () => {
    await accountApp();
    const shot = vi.fn(async () => {
      throw new Error("That computer is not answering");
    });
    vi.mocked(api.commanderScreenshot).mockReset().mockImplementation(shot);
    fireEvent.click(screen.getByRole("button", { name: "Screenshot" }));
    await waitFor(() => expect(shot).toHaveBeenCalledWith(laptop.signaling_device_id));
    await screen.findByText(/not answering/);
    // The failure leaves the button as it was: another press is possible.
    expect(screen.getByRole("button", { name: "Screenshot" })).toBeTruthy();
  });

  it("each pane's head carries Clear and Stop (0.21.0, the owner: every chat window has both)", async () => {
    await roomApp();
    const heads = [...document.querySelectorAll(".private-conversation header, .agent-box header")];
    expect(heads).toHaveLength(2);
    expect(heads.map((head) => [...head.querySelectorAll("button")].map((button) => button.textContent))).toEqual([
      ["Clear", "Stop"],
      ["Clear", "Stop"],
    ]);
    // …and nothing else on the page grew: the head's own presses are the
    // three it had, and Remove.
    expect(
      within(document.querySelector(".machine-head") as HTMLElement)
        .getAllByRole("button")
        .map((button) => button.textContent),
    ).toEqual(["Screenshot", "Remove"]);
  });

  it("Stop on a machine's page reaches agent_remote_stop with THAT machine's key, from either pane — and both say \"stopping…\" until their answer lands (0.21.0)", async () => {
    vi.mocked(api.agentRemoteStop).mockClear();
    await roomApp();
    const privatePane = () => screen.getByLabelText("Private chat with LAPTOP");
    const boxStop = () => within(agentBox()!).getByRole("button", { name: /^Stop$|stopping/ }) as HTMLButtonElement;
    const personStop = () => within(privatePane()).getByRole("button", { name: /^Stop$|stopping/ }) as HTMLButtonElement;
    // Nothing asked of that machine: nothing to stop, in either pane.
    expect(boxStop().disabled).toBe(true);
    expect(personStop().disabled).toBe(true);
    // An ask goes out — the direct message to their agent…
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: "empty the recycle bin" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(api.chatSend).toHaveBeenCalledWith("11275e319b21a48c", "empty the recycle bin", true));
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
    expect(boxStop().disabled).toBe(false);
    expect(personStop().disabled).toBe(false);
    // …and Stop, pressed in the PRIVATE chat, ends THAT task: one call, by
    // the machine's key — the one its chat goes by.
    fireEvent.click(personStop());
    await waitFor(() => expect(api.agentRemoteStop).toHaveBeenCalledWith("11275e319b21a48c"));
    expect(vi.mocked(api.agentRemoteStop).mock.calls).toHaveLength(1);
    expect(vi.mocked(api.agentRemoteStop).mock.calls[0]!.length).toBe(1);
    // The task is still running: both panes say it is stopping, and
    // neither offers a second press.
    await waitFor(() => expect(screen.getAllByRole("button", { name: "stopping…" })).toHaveLength(2));
    for (const button of screen.getAllByRole("button", { name: "stopping…" })) {
      expect((button as HTMLButtonElement).disabled).toBe(true);
    }
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(within(agentBox()!).queryByRole("alert")).toBeNull();
    // Their answer lands: the word goes with the wait.
    const peer = laptop.signaling_device_id!.toLowerCase();
    act(() => emit("engine://chat", { peer, id: 701, ts_ms: 3, sender: "agent", body: "done: freed 3 GB" }));
    await waitFor(() => expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull());
    expect(screen.queryByText(WAITING_ANSWER)).toBeNull();
    expect(within(agentBox()!).getByText("done: freed 3 GB")).toBeTruthy();
    expect(boxStop().disabled).toBe(true);
    expect(api.agentRemoteStop).toHaveBeenCalledTimes(1);
  });

  it("a Stop the backend refuses is never \"stopping…\": on its way the press only waits, and then the pane that pressed says the backend's sentence (0.21.0)", async () => {
    let refuse!: (e: unknown) => void;
    vi.mocked(api.agentRemoteStop).mockReset().mockImplementation(
      () => new Promise<void>((_resolve, reject) => { refuse = reject; }),
    );
    await roomApp();
    const personStop = () =>
      within(screen.getByLabelText("Private chat with LAPTOP")).getByRole("button", { name: "Stop" }) as HTMLButtonElement;
    const boxStop = () => within(agentBox()!).getByRole("button", { name: "Stop" }) as HTMLButtonElement;
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: "open Notepad" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(screen.getByText(WAITING_ANSWER)).toBeTruthy());
    fireEvent.click(boxStop());
    await waitFor(() => expect(api.agentRemoteStop).toHaveBeenCalledTimes(1));
    // On its way: neither pane offers a press — and neither says it is
    // stopping, for the backend has not taken it.
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    expect(boxStop().disabled).toBe(true);
    expect(personStop().disabled).toBe(true);
    // The backend's own sentence — a machine with nothing of ours to stop.
    await act(async () => { refuse(new Error("LAPTOP is not running a task of yours")); });
    expect((await within(agentBox()!).findByRole("alert")).textContent).toBe(
      "LAPTOP is not running a task of yours",
    );
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    expect(screen.queryByText(/did not answer/)).toBeNull();
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
    // The press is back, in both panes — the ask is still awaited.
    expect(boxStop().disabled).toBe(false);
    expect(personStop().disabled).toBe(false);
  });

  it("a stop the backend took, and that machine answers nothing: \"stopping…\" ends by itself, and one line in each pane says \"LAPTOP did not answer the stop.\" (0.21.0)", async () => {
    let settle!: () => void;
    vi.mocked(api.agentRemoteStop).mockReset().mockImplementation(
      () => new Promise<void>((resolve) => { settle = resolve; }),
    );
    await roomApp();
    const personStop = () =>
      within(screen.getByLabelText("Private chat with LAPTOP")).getByRole("button", { name: /^Stop$|stopping/ }) as HTMLButtonElement;
    const boxStop = () => within(agentBox()!).getByRole("button", { name: /^Stop$|stopping/ }) as HTMLButtonElement;
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: "open Notepad" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(screen.getByText(WAITING_ANSWER)).toBeTruthy());
    fireEvent.click(boxStop());
    await waitFor(() => expect(api.agentRemoteStop).toHaveBeenCalledTimes(1));
    // The app is up and the ask is out under the real clock; from here only
    // the stop's own clock runs (it is armed when the backend takes the
    // stop). It keeps step with the real one, so nothing else in the app
    // is held up — and the test jumps it ahead.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
    try {
      await act(async () => { settle(); });
      await waitFor(() => expect(screen.getAllByRole("button", { name: "stopping…" })).toHaveLength(2));
      // Two minutes on, and that machine has said nothing: still stopping —
      // the stop and its answer can both travel by the mailbox.
      act(() => { vi.advanceTimersByTime(120_000); });
      expect(screen.getAllByRole("button", { name: "stopping…" })).toHaveLength(2);
      expect(screen.queryByText(/did not answer/)).toBeNull();
      // Half a minute more, past STOP_REACH_MS: the word is gone by itself,
      // Stop can be pressed again (the ask is still awaited), and each pane
      // says it in one line.
      act(() => { vi.advanceTimersByTime(31_000); });
      expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
      expect(screen.getAllByText("LAPTOP did not answer the stop.")).toHaveLength(2);
      expect(within(screen.getByLabelText("Private chat with LAPTOP")).getByText("LAPTOP did not answer the stop.")).toBeTruthy();
      expect(within(agentBox()!).getByText("LAPTOP did not answer the stop.")).toBeTruthy();
      expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
      expect(boxStop().textContent).toBe("Stop");
      expect(boxStop().disabled).toBe(false);
      expect(personStop().disabled).toBe(false);
      expect(api.agentRemoteStop).toHaveBeenCalledTimes(1);
    } finally {
      vi.useRealTimers();
    }
  });

  it("a Clear outlives a switch of computer — pick LAPTOP, Clear, pick PHONE, pick LAPTOP: still empty (0.21.0)", async () => {
    const phonePeer = "21175e319b21a48d";
    const phone: AccountMachine = {
      ...laptop,
      installation_id: "Ph0nePh0nePh0nePh0nePh0nePh0nePh0nePh0nePh0n",
      label: "PHONE",
      signaling_device_id: phonePeer,
    };
    // LAPTOP's stored history, the same ids every time it is read.
    vi.mocked(api.chatHistory).mockReset().mockImplementation(async (code) =>
      code === laptop.signaling_device_id
        ? [
            { id: 901, ts_ms: 1, sender: "user", body: "hi mom" },
            { id: 902, ts_ms: 2, sender: "to-agent", body: "clean temp files" },
          ]
        : [],
    );
    await accountApp(roomJoined, [self, laptop, phone]);
    const pane = () => screen.getByLabelText("Private chat with LAPTOP");
    const log = () => pane().querySelector(".conversation-log")?.textContent;
    expect(within(pane()).getByText("hi mom")).toBeTruthy();
    fireEvent.click(within(pane()).getByRole("button", { name: "Clear" }));
    expect(log()).toBe("Nothing yet — say hello to the person at LAPTOP.");
    // Another computer, and back: the history is read again in full…
    fireEvent.click(within(rail()).getByRole("button", { name: "PHONE" }));
    await screen.findByRole("heading", { name: "PHONE" });
    fireEvent.click(within(rail()).getByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    expect(api.chatHistory).toHaveBeenCalledTimes(3);
    // …and the Clear still stands: the memory is the machine's, not the pane's.
    expect(within(pane()).queryByText("hi mom")).toBeNull();
    expect(log()).toBe("Nothing yet — say hello to the person at LAPTOP.");
    // …while the box beside it, never cleared, shows its own lines again.
    expect(within(agentBox()!).getByText("clean temp files")).toBeTruthy();
  });

  it("typing in that box reaches chat_send with the agent flag — the direct message", async () => {
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
    await roomApp();
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: "empty the recycle bin" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(api.chatSend).toHaveBeenCalledWith("11275e319b21a48c", "empty the recycle bin", true),
    );
    expect(within(agentBox()!).queryByRole("alert")).toBeNull();
    expect(within(agentBox()!).getByText("you → their agent")).toBeTruthy();
  });

  it("a refusal is said in the box, and the text stays", async () => {
    vi.mocked(api.chatSend)
      .mockReset()
      .mockRejectedValue(new Error("that machine has not joined this room's chat yet — try again in a minute"));
    await roomApp();
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: "hello" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect((await within(agentBox()!).findByRole("alert")).textContent).toBe(
      "that machine has not joined this room's chat yet — try again in a minute",
    );
  });

  it("while this machine's room chat is not up, each pane says so in one line — and no box anywhere", async () => {
    await roomApp({ ...roomJoined, room: null, status: "connecting" });
    expect(agentBox()).toBeNull();
    // Both panes of the machine's view wait on the same chat, each in its
    // own words (a review finding of 2026-12-26: the agent's verb never
    // speaks for the person's pane): the private chat's person's line…
    const privateLine = screen.getByText(
      "The person at LAPTOP is reachable once this room's chat is up — it starts by itself.",
    );
    expect(privateLine).toHaveProperty("tagName", "P");
    expect(privateLine.getAttribute("role")).toBe("status");
    // …and the column's, where the Arzak box would be.
    const columnLine = screen.getByText(`LAPTOP ${TALK_WAITING}`);
    expect(columnLine).toHaveProperty("tagName", "P");
    expect(columnLine.getAttribute("role")).toBe("status");
  });

  it("when the room chat comes up, the box appears by itself", async () => {
    await roomApp({ ...roomJoined, room: null, status: "connecting" });
    expect(agentBox()).toBeNull();
    expect(screen.getByText(`LAPTOP ${TALK_WAITING}`)).toBeTruthy();
    expect(
      screen.getByText(
        "The person at LAPTOP is reachable once this room's chat is up — it starts by itself.",
      ),
    ).toBeTruthy();
    act(() => emit("human-chat://state", roomJoined));
    expect(agentBox()).toBeTruthy();
    expect(waitingLine()).toBeNull();
  });
});

// ADR-019 step 4 — the owner's ruling of 2026-12-12: sharing is about the
// screen only. A machine of this account that the account's list names no
// code for is a machine of the account like any other: one row, and a page
// with the agent box. It is addressed by its installation id.
describe("a machine of this account that the list names no code for (ADR-019 step 4)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const agentBox = () => screen.queryByLabelText("Agent on the remote machine");
  /** Its key: an installation id with an L in it — base58 keeps its case. */
  const key = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
  const bare: AccountMachine = {
    installation_id: key,
    label: "STUDY-PC",
    last_seen_at_ms: Date.now(),
    signaling_device_id: null,
    is_self: false,
    app_version: null,
    update_order: null,
  };
  const type = (text: string) => {
    const input = within(agentBox()!).getByLabelText("Instruction for their agent");
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };
  /** Signed in, the account's chat up, with STUDY-PC in the account's
   * machine list; its page is opened from the rail. */
  const open = async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue([self, bare]);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: "STUDY-PC" }));
    await screen.findByRole("heading", { name: "STUDY-PC" });
  };

  beforeEach(() => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
  });

  it("has a row and a page with the agent box — and no Control, no Forget and no code", async () => {
    await open();
    expect(within(rail()).getByText("STUDY-PC")).toBeTruthy();
    expect(within(rail()).queryByRole("button", { name: "Control STUDY-PC" })).toBeNull();
    expect(within(rail()).queryByRole("button", { name: /^Forget/ })).toBeNull();
    expect(agentBox()).toBeTruthy();
    expect(screen.getByText("Arzak on STUDY-PC")).toBeTruthy();
    // ADR-020: nothing on the page speaks of screens — no code chip, and
    // not the "no screen" chip that stood in its place either.
    expect(document.querySelector(".machine-head .code-chip")).toBeNull();
    expect(screen.queryByText("no screen")).toBeNull();
    expect(document.querySelector(".machine-actions")).toBeNull();
  });

  it("its talk goes by its installation id, as the machine spells it", async () => {
    await open();
    expect(api.chatHistory).toHaveBeenCalledWith(key);
    type("what is your uptime");
    await waitFor(() => expect(api.chatSend).toHaveBeenCalledWith(key, "what is your uptime", true));
    expect(within(agentBox()!).queryByRole("alert")).toBeNull();
  });

  it("their agent's ask to ours is in the box, said to be the agent's; our own ask is never shown twice", async () => {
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
    expect(within(agentBox()!).getByText("you → their agent")).toBeTruthy();
    act(() =>
      emit("engine://chat", { peer, id: 502, ts_ms: 2, sender: "agent-ask", body: "and you — uptime?" }),
    );
    expect(within(agentBox()!).getByText("their agent → your agent")).toBeTruthy();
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
  const chat = {
    lines,
    sending: false,
    send: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    stopState: "idle" as const,
    stopLost: false,
    cleared: new Set<number>(),
    clearView: vi.fn(),
  };

  it("the assistants' exchange is the box's, each line said to be whose it is", () => {
    const { container } = render(<AgentChat name="STUDY-PC" chat={chat} />);
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual([
      "you → their agent",
      "their agent",
      "their agent → your agent",
      "your agent → theirs",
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

  it("every word of the box has its name, and one it does not know reads as their agent's", () => {
    expect(agentLineWho("to-agent")).toBe("you → their agent");
    expect(agentLineWho("peer-agent")).toBe("their agent");
    expect(agentLineWho("peer-agent-ask")).toBe("their agent → your agent");
    expect(agentLineWho("agent-answer")).toBe("your agent → theirs");
    expect(agentLineWho("agent-unsent")).toBe("not sent");
    expect(agentLineWho("something-new")).toBe("their agent");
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
      stop: vi.fn(async () => {}),
      stopState: "idle" as const,
      stopLost: false,
      cleared: new Set<number>(),
      clearView: vi.fn(),
    };
    const { container } = render(<AgentChat name="STUDY-PC" chat={closed} />);
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual([
      "you → their agent",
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
    stop: vi.fn(async () => {}),
    stopState: "idle" as const,
    stopLost: false,
    cleared: new Set<number>(),
    clearView: vi.fn(),
  });

  it("from this machine's own ask until their agent's answer", () => {
    expect(waitingForAnswer([])).toBe(false);
    expect(waitingForAnswer([ask])).toBe(true);
    expect(waitingForAnswer([ask, line(2, "peer-agent", "done: freed 2 GB")])).toBe(false);
    // Their assistant's "not taken" is an answer too.
    expect(waitingForAnswer([ask, line(2, "peer-agent", "this machine's agent is busy…")])).toBe(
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

/** 0.21.0 (the owner: every chat window has a Clear and a Stop). The Stop
 *  the two panes of a machine share, and their Clear beside each other, are
 *  private-chat.test's; these are the box's own Clear — on the REAL thread
 *  (useChat keeps the memory of what was cleared), as the app shows it. */
describe("the agent box's Clear (0.21.0)", () => {
  const line = (id: number, sender: string, body: string): ChatLine => ({ id, ts_ms: id, sender, body });
  const peer = laptop.signaling_device_id!;
  const pane = () => screen.getByLabelText("Agent on the remote machine");
  const ask = line(1, "to-agent", "clean temp files");
  /** The box on LAPTOP's real thread, its history what the test says. */
  const open = async (history: ChatLine[]) => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue(history);
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
    render(<LiveBox />);
    await screen.findByText(history[0]!.body);
  };

  it("empties the box's view alone — no verb spent, the history not read again — and a line that arrives afterwards shows", async () => {
    await open([ask, line(2, "peer-agent", "done: freed 3 GB")]);
    fireEvent.click(within(pane()).getByRole("button", { name: "Clear" }));
    expect(pane().querySelector(".conversation-log")?.textContent).toBe("Tell LAPTOP's agent what to do.");
    // The view only: nothing was sent, nothing stopped, nothing read again.
    expect(api.chatSend).not.toHaveBeenCalled();
    expect(api.agentRemoteStop).not.toHaveBeenCalled();
    expect(api.chatHistory).toHaveBeenCalledTimes(1);
    // Nothing left to clear: the press waits.
    expect((within(pane()).getByRole("button", { name: "Clear" }) as HTMLButtonElement).disabled).toBe(true);
    // A line arrives: it shows — alone.
    act(() => emit("engine://chat", { peer, id: 3, ts_ms: 3, sender: "agent", body: "anything else?" }));
    await waitFor(() => expect(pane().querySelectorAll(".chat-msg")).toHaveLength(1));
    expect(within(pane()).getByText("anything else?")).toBeTruthy();
  });

  it("a Clear hides the ask — and the box still says it waits, with Stop to press: the wait is the thread's, not the view's", async () => {
    await open([ask]);
    fireEvent.click(within(pane()).getByRole("button", { name: "Clear" }));
    expect(within(pane()).queryByText("clean temp files")).toBeNull();
    expect(screen.getByText(WAITING_ANSWER)).toBeTruthy();
    expect((within(pane()).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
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
