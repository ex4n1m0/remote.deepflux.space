/** The private chat (the owner's design of 2026-12-26, jsdom +
 * testing-library): a machine pressed in the rail makes the middle the
 * private chat with that machine's PERSON — text and emoji only, live
 * delivery only — and the right that machine's Arzak; the rail's top tile
 * brings the group chat and the local Arzak back. The app opens on the
 * group chat and auto-picks no machine; this machine's own box is a name
 * and a switch, never a chat; and the panes a switch hides stay mounted,
 * so nothing resets — the group chat keeps its draft, the local Arzak its
 * conversation. A person's line arrives as theirs on both sides, and an
 * agent's traffic is never this pane's.
 *
 * The doubles are the machine-talk.test ones (see the account-gate.test
 * note for why both the event-bus mock and Tauri's own test bridge are
 * needed). */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { PrivateChat, privateLineWho } from "../components/PrivateChat";
import { withLine } from "../hooks/useChat";
import { api } from "../ipc";
import type { ChatBinding } from "../hooks/useChat";
import type { AccountMachine, HumanRoomState, SwarmState } from "../types";

// A controllable event bus (the machine-talk.test doctrine): every listener
// the hooks install lands here, kept by name, so a test can push state the
// way the Rust side does.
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
    roomsSend: vi.fn(async () => {}),
    roomsRotate: vi.fn(async () => {}),
    chatHistory: vi.fn(async () => []),
    chatSend: vi.fn(async () => {}),
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(async () => {}),
    accountSignup: vi.fn(async () => {}),
    accountLogout: vi.fn(async () => {}),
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

/** In the room, hosting it — this machine's chat carries a direct line. */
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
const phone: AccountMachine = {
  installation_id: "Ph0nePh0nePh0nePh0nePh0nePh0nePh0nePh0nePh0n",
  label: "PHONE",
  last_seen_at_ms: Date.now(),
  signaling_device_id: "21175e319b21a48d",
  is_self: false,
  app_version: null,
  update_order: null,
};

/** Tauri's test bridge (see the account-gate.test note). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.accountDirectoryMachines).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
  vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});

describe("the app's views (the owner's design of 2026-12-26)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const groupPane = () => document.querySelector(".human-conversation")?.closest(".pane-slot") ?? null;
  const machinePane = () => document.querySelector(".private-conversation")?.closest(".pane-slot") ?? null;
  const localArzak = () => document.querySelector("aside.assistant");
  const machineArzak = () => document.querySelector(".agent-box");

  /** Signed in, the account's chat up, the account's machines listed. */
  const openApp = async (machines: AccountMachine[] = [self, laptop]) => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue(machines);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
  };

  it("the app opens on the group chat and auto-picks no machine — machines listed or none", async () => {
    await openApp();
    expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy();
    // The local Arzak is the right pane of the group view.
    expect(screen.getByRole("complementary", { name: "Arzak" })).toBeTruthy();
    // No machine was picked by landing: no machine view anywhere.
    expect(screen.queryByRole("heading", { name: "LAPTOP" })).toBeNull();
    expect(screen.queryByLabelText("Private chat with LAPTOP")).toBeNull();
    expect(screen.queryByText("Arzak on LAPTOP")).toBeNull();
    // …and the same with no other machine in the account at all.
    await cleanup();
    await openApp([self]);
    expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Pick a machine" })).toBeNull();
  });

  it("a machine press: the private chat with its person in the middle, its Arzak on the right", async () => {
    await openApp();
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    // The middle: the machine's head exactly as it was, then the private
    // chat with the person at it.
    expect(screen.getByText("online")).toBeTruthy();
    expect(screen.getByLabelText("Private chat with LAPTOP")).toBeTruthy();
    expect(screen.getByText("the person at LAPTOP")).toBeTruthy();
    // The right: that machine's Arzak — and not the local one.
    expect(screen.getByText("Arzak on LAPTOP")).toBeTruthy();
    expect(screen.queryByRole("complementary", { name: "Arzak" })).toBeNull();
    // The panes switched away from stay mounted, hidden.
    expect(groupPane()?.hasAttribute("hidden")).toBe(true);
    expect(localArzak()).toBeTruthy();
    expect(localArzak()?.closest(".pane-slot")?.hasAttribute("hidden")).toBe(true);
    expect(machinePane()?.hasAttribute("hidden")).toBe(false);
  });

  it("the rail's top tile: the group chat and the local Arzak back, the machine's panes hidden", async () => {
    await openApp();
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    // Back by the top tile.
    fireEvent.click(screen.getByRole("button", { name: "Only Humans Chat" }));
    expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy();
    expect(screen.getByRole("complementary", { name: "Arzak" })).toBeTruthy();
    // The machine's panes went — hidden, not unmounted: a press brings
    // them back whole.
    expect(screen.queryByRole("heading", { name: "LAPTOP" })).toBeNull();
    expect(machinePane()?.hasAttribute("hidden")).toBe(true);
    expect(machineArzak()?.closest(".pane-slot")?.hasAttribute("hidden")).toBe(true);
    expect(groupPane()?.hasAttribute("hidden")).toBe(false);
    expect(localArzak()?.closest(".pane-slot")?.hasAttribute("hidden")).toBe(false);
  });

  it("this machine's own box is a name and a switch — no private chat with yourself", async () => {
    await openApp();
    // The own row is not a press; the other machines' are.
    expect(screen.queryByRole("button", { name: "ZRTZ3080" })).toBeNull();
    expect(screen.getByRole("button", { name: "LAPTOP" })).toBeTruthy();
    expect(screen.queryByLabelText("Private chat with ZRTZ3080")).toBeNull();
  });

  it("switching views keeps the group chat mounted — its lines and its draft with it", async () => {
    await openApp();
    fireEvent.change(screen.getByLabelText("Room message"), { target: { value: "hello room" } });
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    // The group chat is hidden, not unmounted: its composer still holds
    // what was typed, and no verb was spent on re-joining anything.
    const pane = groupPane();
    expect(pane?.hasAttribute("hidden")).toBe(true);
    expect(pane?.querySelector("input")?.value).toBe("hello room");
    expect(api.roomsSend).not.toHaveBeenCalled();
    // …and back, the draft is where it was.
    fireEvent.click(screen.getByRole("button", { name: "Only Humans Chat" }));
    expect((screen.getByLabelText("Room message") as HTMLInputElement).value).toBe("hello room");
  });

  it("a draft in one machine's private chat never carries into another's (a review finding of 2026-12-26)", async () => {
    await openApp([self, laptop, phone]);
    // A half-typed line to LAPTOP's person…
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    const toLaptop = await screen.findByLabelText("Private chat with LAPTOP");
    fireEvent.change(within(toLaptop).getByLabelText("Private message"), {
      target: { value: "hi mom" },
    });
    // …switching to PHONE's pane starts its own, empty: Enter there must
    // never send one person's words to another machine's person.
    fireEvent.click(within(rail()).getByRole("button", { name: "PHONE" }));
    const toPhone = await screen.findByLabelText("Private chat with PHONE");
    expect(
      (within(toPhone).getByLabelText("Private message") as HTMLInputElement).value,
    ).toBe("");
    // …and LAPTOP's pane, come back to, carries nothing over either — each
    // machine's pane is its own (the group chat keeps its draft because it
    // is ONE conversation; these are several).
    fireEvent.click(within(rail()).getByRole("button", { name: "LAPTOP" }));
    const backToLaptop = await screen.findByLabelText("Private chat with LAPTOP");
    expect(
      (within(backToLaptop).getByLabelText("Private message") as HTMLInputElement).value,
    ).toBe("");
  });

  it("a picked machine that leaves the account: back to the group view", async () => {
    await openApp();
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    await waitFor(() => expect(listeners.has("app://account-directory")).toBe(true));
    // The account's list no longer has it (removed on the website, its
    // record gone): its view is nobody's to show.
    act(() => emit("app://account-directory", [self]));
    await waitFor(() => expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy());
    expect(screen.queryByRole("heading", { name: "LAPTOP" })).toBeNull();
    // Nothing is picked any more: the machine's panes went with it.
    expect(machinePane()).toBeNull();
  });

  it("typing in the private chat reaches chat_send's person arm — and an arrival shows as theirs", async () => {
    await openApp();
    fireEvent.click(await within(rail()).findByRole("button", { name: "LAPTOP" }));
    const pane = await screen.findByLabelText("Private chat with LAPTOP");
    const input = within(pane).getByLabelText("Private message") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "hi mom" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() =>
      expect(api.chatSend).toHaveBeenCalledWith(laptop.signaling_device_id, "hi mom", false),
    );
    // The backend's own line takes the pane's copy's place.
    expect(within(pane).getAllByText("hi mom")).toHaveLength(1);
    expect(within(pane).getByText("you")).toBeTruthy();
    // Their person's line arrives (the backend says `user`; the window
    // reads it as theirs) — and it is not the agent box's.
    const peer = laptop.signaling_device_id!.toLowerCase();
    act(() =>
      emit("engine://chat", { peer, id: 601, ts_ms: 2, sender: "user", body: "hello dear" }),
    );
    expect(within(pane).getByText("hello dear")).toBeTruthy();
    expect(within(pane).getAllByText("LAPTOP").length).toBeGreaterThan(0);
    const arzak = screen.getByLabelText("Agent on the remote machine");
    expect(within(arzak).queryByText("hello dear")).toBeNull();
  });
});

describe("PrivateChat", () => {
  const binding = (over: Partial<ChatBinding> = {}): ChatBinding => ({
    lines: [],
    sending: false,
    send: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
    ...over,
  });
  const mixed = [
    { id: 1, ts_ms: 1, sender: "user", body: "hi mom" },
    { id: 2, ts_ms: 2, sender: "peer-user", body: "hello dear" },
    { id: 3, ts_ms: 3, sender: "human-unsent", body: "was not sent: that machine was not reached while the line waited for it" },
    { id: 4, ts_ms: 4, sender: "to-agent", body: "clean temp files" },
    { id: 5, ts_ms: 5, sender: "peer-agent", body: "done, freed 3 GB" },
  ];
  const pane = () => document.querySelector(".private-conversation") as HTMLElement;
  const type = (text: string) => {
    const input = screen.getByLabelText("Private message") as HTMLInputElement;
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };

  it("carries the persons' lines only, each said to be whose it is", () => {
    const { container } = render(
      <PrivateChat name="LAPTOP" chat={binding({ lines: mixed })} roomChatUp />,
    );
    expect(screen.getByText("hi mom")).toBeTruthy();
    expect(screen.getByText("hello dear")).toBeTruthy();
    expect(
      screen.getByText("was not sent: that machine was not reached while the line waited for it"),
    ).toBeTruthy();
    // The agent's traffic is the other pane's, never shown here.
    expect(screen.queryByText("clean temp files")).toBeNull();
    expect(screen.queryByText("done, freed 3 GB")).toBeNull();
    // Who: you, them by their machine's name, and the close that never
    // went out as nobody's answer.
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual([
      "you",
      "LAPTOP",
      "not sent",
    ]);
    // Arrivals come in, ours go out, the close is marked.
    expect([...container.querySelectorAll(".chat-msg")].map((m) => m.className)).toEqual([
      "chat-msg outgoing",
      "chat-msg incoming",
      "chat-msg outgoing unsent",
    ]);
  });

  it("every word of the pane has its name, and one it does not know reads as theirs", () => {
    expect(privateLineWho("user", "LAPTOP")).toBe("you");
    expect(privateLineWho("human-unsent", "LAPTOP")).toBe("not sent");
    expect(privateLineWho("peer-user", "LAPTOP")).toBe("LAPTOP");
    expect(privateLineWho("peer-user", null)).toBe("them");
    expect(privateLineWho("something-new", "LAPTOP")).toBe("LAPTOP");
  });

  it("a send goes out as the person's — without the agent flag", async () => {
    const chat = binding();
    render(<PrivateChat name="LAPTOP" chat={chat} roomChatUp />);
    type("are you there");
    await waitFor(() => expect(chat.send).toHaveBeenCalledWith("are you there", false));
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a refusal is said under the pane, and the words come back", async () => {
    const send = vi.fn(async (): Promise<void> => {
      throw new Error("that machine has not joined this room's chat yet — try again in a minute");
    });
    render(<PrivateChat name="LAPTOP" chat={binding({ send })} roomChatUp />);
    type("hi mom");
    const line = await screen.findByRole("alert");
    expect(line.textContent).toBe(
      "that machine has not joined this room's chat yet — try again in a minute",
    );
    expect((screen.getByLabelText("Private message") as HTMLInputElement).value).toBe("hi mom");
    // The pane's copy of what did not go is gone with the refusal.
    expect(screen.queryByText("hi mom")).toBeNull();
  });

  it("while this machine's room chat is not up: one line says so, the composer closed, nothing goes", () => {
    const chat = binding();
    render(<PrivateChat name="LAPTOP" chat={chat} roomChatUp={false} />);
    // The person's own words (a review finding of 2026-12-26): the pane
    // never speaks in the agent's verb.
    expect(
      screen.getByText(
        "The person at LAPTOP is reachable once this room's chat is up — it starts by itself.",
      ),
    ).toBeTruthy();
    const input = screen.getByLabelText("Private message");
    expect(input).toHaveProperty("disabled", true);
    expect(input).toHaveProperty("placeholder", "the chat is connecting…");
    expect(screen.getByRole("button", { name: "Emoji" })).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", true);
    // Nothing can be typed, so nothing goes.
    expect(chat.send).not.toHaveBeenCalled();
  });

  it("an emoji is text in the composer — the room pane's own way", () => {
    render(<PrivateChat name="LAPTOP" chat={binding()} roomChatUp />);
    fireEvent.click(screen.getByRole("button", { name: "Emoji" }));
    fireEvent.click(screen.getByRole("button", { name: "😀" }));
    expect((screen.getByLabelText("Private message") as HTMLInputElement).value).toBe("😀");
    // A pick does not close the panel (as in Only Humans): a second glyph
    // lands after the first.
    fireEvent.click(screen.getByRole("button", { name: "😃" }));
    expect((screen.getByLabelText("Private message") as HTMLInputElement).value).toBe("😀😃");
    // …and the pane keeps the glyphs it picked last.
    expect(pane().querySelectorAll(".emoji-pop").length).toBe(1);
  });
});

describe("a person's line that arrives (useChat)", () => {
  it("is kept as theirs — the same fold the agent box's arrivals take", () => {
    const arrival = withLine([], {
      peer: "11275e319b21a48c",
      id: 1,
      ts_ms: 1,
      sender: "user",
      body: "hello dear",
    });
    expect(arrival).toEqual([
      { id: 1, ts_ms: 1, sender: "peer-user", body: "hello dear" },
    ]);
    // The machine's unsent close of one of ours is an own line, not an
    // arrival — a pane's copy never takes its place.
    const closed = withLine(arrival, {
      peer: "11275e319b21a48c",
      id: 2,
      ts_ms: 2,
      sender: "human-unsent",
      body: "was not sent: x",
      own: true,
    });
    expect(closed).toHaveLength(2);
    expect(closed[1]!.sender).toBe("human-unsent");
  });
});
