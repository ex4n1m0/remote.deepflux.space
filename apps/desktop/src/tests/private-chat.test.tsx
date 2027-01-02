/** The private chat (the owner's design of 2026-12-26, jsdom +
 * testing-library): a machine pressed in the rail makes the middle the
 * private chat with that machine's PERSON — text and emoji only, live
 * delivery only — and the right that machine's Arzak; the rail's top tile
 * brings the group chat and the local Arzak back. The app opens on the
 * group chat and auto-picks no machine; this machine's own box is a name
 * and never a press, never a chat; and the panes a switch hides stay
 * mounted, so nothing resets — the group chat keeps its draft, the local
 * Arzak its conversation. A person's line arrives as theirs on both sides,
 * and an agent's traffic is never this pane's.
 *
 * 0.21.0 (the owner: every chat window has a Clear and a Stop): each of a
 * machine's two panes has both in its head — Clear for THAT pane's view
 * alone, Stop for the task this window handed that machine.
 *
 * 2026-12-27 (the website client): a BROWSER of the account — the owner on
 * the website, a tile after the machines — opens the same pane as its
 * website view: titled "‹name› · website", with Clear and no Stop, and the
 * local Arzak staying on the right. A browser is never a machine: no
 * Commander tab, no press on its head, no ask or stop to it. (This file's
 * ipc mock names the browsers' verb and event only because these tests
 * LIST browsers — the pane and the machines' tests need nothing of them.)
 *
 * The doubles are the machine-talk.test ones (see the account-gate.test
 * note for why both the event-bus mock and Tauri's own test bridge are
 * needed). */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { AgentChat } from "../components/AgentChat";
import { PrivateChat, privateLineWho } from "../components/PrivateChat";
import { STOP_REACH_MS, useChat, withLine } from "../hooks/useChat";
import { api } from "../ipc";
import type { ChatBinding } from "../hooks/useChat";
import type { ChatLine } from "../ipc";
import type { AccountBrowser, AccountMachine, HumanRoomState, SwarmState } from "../types";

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
    // 0.21.0: the verbs this release added — Stop here, Stop on another
    // computer, Remove a computer, and the reset a sign-out is followed by.
    agentStop: vi.fn(async () => {}),
    agentRemoteStop: vi.fn(async () => {}),
    agentReset: vi.fn(async () => {}),
    accountRemoveMachine: vi.fn(async () => {}),
    accountDirectoryMachines: vi.fn(async () => {
      throw new Error("no bridge");
    }),
    // 2026-12-27 (the website client): the account's browsers — the machines'
    // own pull, for a list of their own.
    accountDirectoryBrowsers: vi.fn(async () => {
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
  ACCOUNT_BROWSERS_EVENT: "app://account-browsers",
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

/** 2026-12-27 (the website client): a browser of the account — the owner on
 *  the website, named by the directory "<user> (browser)" and addressed by
 *  a chat peer id (52 characters, as every id of an Ed25519 key). Seen just
 *  now. In the window it is called "someone · website". */
const site: AccountBrowser = {
  peer: "12D3KooWCvneWQs8ikxsnenK2WF3oX7vDeLsXC4y3YcceCm8qahf",
  name: "someone (browser)",
  seen_at_ms: Date.now(),
};
const SITE_LABEL = "someone · website";

/** Tauri's test bridge (see the account-gate.test note). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.accountDirectoryMachines).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.accountDirectoryBrowsers).mockReset().mockRejectedValue(new Error("no bridge"));
  vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
  vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
  // A test that fakes the clock puts it back itself; one that got stuck
  // mid-way must not leave it faked for the tests after.
  vi.useRealTimers();
});

describe("the app's views (the owner's design of 2026-12-26)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const groupPane = () => document.querySelector(".human-conversation")?.closest(".pane-slot") ?? null;
  const machinePane = () => document.querySelector(".private-conversation")?.closest(".pane-slot") ?? null;
  const localArzak = () => document.querySelector("aside.assistant");
  const machineArzak = () => document.querySelector(".agent-box");

  /** Signed in, the account's chat up, the account's machines listed — and
   *  its browsers (none, unless a test lists them). */
  const openApp = async (machines: AccountMachine[] = [self, laptop], browsers: AccountBrowser[] = []) => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue(machines);
    vi.mocked(api.accountDirectoryBrowsers).mockResolvedValue(browsers);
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

  it("this machine's own box is a name, never a press or a switch — no private chat with yourself (the owner's review of 2026-12-19; 0.21.0)", async () => {
    await openApp();
    const own = within(rail()).getByText("ZRTZ3080").closest("li") as HTMLElement;
    // The own row is not a press, and it carries no switch either: nothing
    // in it is a button. The other machines' rows are presses.
    expect(within(own).queryByRole("button")).toBeNull();
    expect(within(own).getByText("ZRTZ3080").tagName).toBe("SPAN");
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

  // 2026-12-27 (the website client): the owner on the website is a browser
  // of the account — a tile after the machines, a private pane of its own,
  // and never a machine.
  it("a browser's tile comes after the machines — pressed, the middle is the private chat with the owner at the website, its head the name and the sign only", async () => {
    await openApp([self, laptop], [site]);
    // After this computer and the machines: another list.
    expect([...rail().querySelectorAll(".rail-name")].map((el) => el.textContent)).toEqual([
      "ZRTZ3080",
      "LAPTOP",
      SITE_LABEL,
    ]);
    fireEvent.click(within(rail()).getByRole("button", { name: SITE_LABEL }));
    const pane = await screen.findByLabelText(`Private chat with ${SITE_LABEL}`);
    // Picked, like a machine: the accent edge.
    expect(within(rail()).getByRole("button", { name: SITE_LABEL }).closest("li")?.className).toBe("rail-box active");
    // The head: the label and the online mark — and NOT ONE press. A browser
    // is no computer: no Screenshot, no Update, no Remove.
    const head = document.querySelector(".machine-head") as HTMLElement;
    expect(within(head).getByRole("heading").textContent).toBe(SITE_LABEL);
    expect(within(head).getByText("online")).toBeTruthy();
    expect(within(head).queryAllByRole("button")).toEqual([]);
    // The middle under it: the private pane, titled by the same label.
    expect(pane.querySelector("header .agent-box-title")?.textContent).toBe(SITE_LABEL);
    expect(within(pane).getByText("Nothing yet — say hello to the person at the website.")).toBeTruthy();
    // The right: the LOCAL Arzak, exactly as in the group view — a browser
    // has no agent here to talk to.
    expect(screen.getByRole("complementary", { name: "Arzak" })).toBeTruthy();
    expect(screen.queryByLabelText("Agent on the remote machine")).toBeNull();
    expect(screen.queryByText(/answers once this room's chat is up/)).toBeNull();
    // And the group chat, as in a machine's view: hidden, not gone.
    expect(groupPane()?.hasAttribute("hidden")).toBe(true);
  });

  it("a browser is never a machine: no Commander tab of its own", async () => {
    await openApp([self, laptop], [site]);
    expect(
      within(screen.getByRole("tablist", { name: "Views" })).getAllByRole("tab").map((tab) => tab.textContent),
    ).toEqual(["Arzak", "Commander · This PC", "Commander · LAPTOP"]);
  });

  it("a line typed there reaches chat_send by the browser's own peer id — and their line arrives as theirs", async () => {
    await openApp([self, laptop], [site]);
    fireEvent.click(within(rail()).getByRole("button", { name: SITE_LABEL }));
    const pane = await screen.findByLabelText(`Private chat with ${SITE_LABEL}`);
    const input = within(pane).getByLabelText("Private message") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "hi from the computer" } });
    fireEvent.keyDown(input, { key: "Enter" });
    // The browser's peer id, exactly as the directory gives it — made into
    // nothing here — and person to person: never the agent's flag.
    await waitFor(() => expect(api.chatSend).toHaveBeenCalledWith(site.peer, "hi from the computer", false));
    expect(vi.mocked(api.chatSend).mock.calls.every((call) => call[2] === false)).toBe(true);
    expect(within(pane).getAllByText("hi from the computer")).toHaveLength(1);
    // Their line arrives under the same key (the backend says `user`; the
    // window reads it as theirs), said by the label.
    act(() =>
      emit("engine://chat", { peer: site.peer.toLowerCase(), id: 701, ts_ms: 2, sender: "user", body: "hello dear" }),
    );
    const line = within(pane).getByText("hello dear").closest(".chat-msg") as HTMLElement;
    expect(line.className).toBe("chat-msg incoming");
    expect(line.querySelector(".chat-who")?.textContent).toBe(SITE_LABEL);
    expect(api.agentRemoteStop).not.toHaveBeenCalled();
  });

  it("a picked browser that goes off the list: back to the group view — its tile gone, nothing picked", async () => {
    await openApp([self, laptop], [site]);
    fireEvent.click(within(rail()).getByRole("button", { name: SITE_LABEL }));
    await screen.findByLabelText(`Private chat with ${SITE_LABEL}`);
    await waitFor(() => expect(listeners.has("app://account-browsers")).toBe(true));
    // The account's list no longer has it (the tab closed, the owner left
    // the website): its view is nobody's to show.
    act(() => emit("app://account-browsers", []));
    await waitFor(() => expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy());
    expect(screen.queryByRole("button", { name: SITE_LABEL })).toBeNull();
    expect(screen.queryByRole("heading", { name: SITE_LABEL })).toBeNull();
    expect(document.querySelector(".private-conversation")).toBeNull();
    expect([...rail().querySelectorAll(".rail-name")].map((el) => el.textContent)).toEqual(["ZRTZ3080", "LAPTOP"]);
  });

  it("the list is the push's too: a browser that comes on while the window is open shows by itself", async () => {
    await openApp([self, laptop]);
    expect(screen.queryByRole("button", { name: /website/ })).toBeNull();
    await waitFor(() => expect(listeners.has("app://account-browsers")).toBe(true));
    act(() => emit("app://account-browsers", [site]));
    expect(await within(rail()).findByRole("button", { name: SITE_LABEL })).toBeTruthy();
  });

  it("a browser seen long ago is offline, as a computer is: its name dimmed, and its head says so", async () => {
    await openApp([self, laptop], [{ ...site, seen_at_ms: Date.now() - 10 * 60_000 }]);
    const tile = await within(rail()).findByRole("button", { name: SITE_LABEL });
    expect(tile.className).toBe("rail-name offline");
    fireEvent.click(tile);
    await screen.findByLabelText(`Private chat with ${SITE_LABEL}`);
    expect(screen.getByText("offline")).toBeTruthy();
  });
});

describe("PrivateChat", () => {
  const binding = (over: Partial<ChatBinding> = {}): ChatBinding => ({
    lines: [],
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

/** 2026-12-27 (the website client): the pane of a BROWSER of the account —
 *  the owner on the website, its tile picked in the rail. The same pane (a
 *  private chat, the same composer, the same Clear), titled by the
 *  browser's label "‹name› · website" — as its tile and its head are — and
 *  with no Stop: a browser runs no asks, so this window hands it no task
 *  to end. */
describe("PrivateChat — the website view (2026-12-27)", () => {
  const LABEL = SITE_LABEL;
  /** The browser's peer id, as the directory gives it — as cased. */
  const PEER = site.peer;
  const history: ChatLine[] = [
    { id: 1, ts_ms: 1, sender: "user", body: "hi from the computer" },
    { id: 2, ts_ms: 2, sender: "peer-user", body: "hello dear" },
  ];
  const binding = (over: Partial<ChatBinding> = {}): ChatBinding => ({
    lines: [],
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
  const pane = () => screen.getByLabelText(`Private chat with ${LABEL}`);
  const title = () => pane().querySelector("header .agent-box-title")?.textContent;
  const headButtons = () => [...pane().querySelectorAll("header button")].map((button) => button.textContent);

  it("is titled by the browser's label, and an incoming line is theirs under the same — never \"the person at …\"", () => {
    const { container } = render(
      <PrivateChat name={LABEL} website chat={binding({ lines: history })} roomChatUp />,
    );
    expect(title()).toBe(LABEL);
    expect([...container.querySelectorAll(".chat-who")].map((who) => who.textContent)).toEqual(["you", LABEL]);
    // Arrivals come in, ours go out — as in a machine's pane.
    expect([...container.querySelectorAll(".chat-msg")].map((m) => m.className)).toEqual([
      "chat-msg outgoing",
      "chat-msg incoming",
    ]);
  });

  it("carries Clear, as every pane — and no Stop, nor a word of one: a browser runs no asks", () => {
    const chat = binding({ lines: history });
    render(<PrivateChat name={LABEL} website chat={chat} roomChatUp />);
    expect(headButtons()).toEqual(["Clear"]);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    // Clear is the Clear of every pane: THIS view alone, and no verb spent.
    fireEvent.click(within(pane()).getByRole("button", { name: "Clear" }));
    expect(chat.clearView).toHaveBeenCalledWith(history);
    expect(chat.send).not.toHaveBeenCalled();
    expect(chat.stop).not.toHaveBeenCalled();
  });

  it("whatever the thread holds — an ask awaited, a stop lost — the website view offers no Stop and says nothing of one", () => {
    render(
      <PrivateChat
        name={LABEL}
        website
        chat={binding({
          lines: [{ id: 1, ts_ms: 1, sender: "to-agent", body: "clean temp files" }],
          stopState: "stopping",
          stopLost: true,
        })}
        roomChatUp
      />,
    );
    expect(headButtons()).toEqual(["Clear"]);
    expect(screen.queryByRole("button", { name: /stop/i })).toBeNull();
    expect(screen.queryByText(/did not answer the stop/)).toBeNull();
  });

  it("a line sends as the person's — to the browser's peer id, exactly as the directory gives it", async () => {
    // On its REAL thread (useChat), keyed by the peer id as the rail gives it.
    function Site() {
      const chat = useChat(PEER);
      return <PrivateChat name={LABEL} website chat={chat} roomChatUp />;
    }
    render(<Site />);
    await waitFor(() => expect(api.chatHistory).toHaveBeenCalledWith(PEER));
    const input = within(pane()).getByLabelText("Private message") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "hello there" } });
    fireEvent.keyDown(input, { key: "Enter" });
    // Person to person: no agent flag — and the key as cased, for the
    // backend to pass through as it is.
    await waitFor(() => expect(api.chatSend).toHaveBeenCalledWith(PEER, "hello there", false));
    expect(within(pane()).getAllByText("hello there")).toHaveLength(1);
    // Their line arrives under the same key (the backend says `user`; the
    // window reads it as theirs)…
    act(() => emit("engine://chat", { peer: PEER.toLowerCase(), id: 702, ts_ms: 2, sender: "user", body: "hello dear" }));
    const line = within(pane()).getByText("hello dear").closest(".chat-msg") as HTMLElement;
    expect(line.className).toBe("chat-msg incoming");
    expect(line.querySelector(".chat-who")?.textContent).toBe(LABEL);
    expect(api.agentRemoteStop).not.toHaveBeenCalled();
  });

  it("empty, it says hello to the person at the website; not up, it waits for them in the person's own words", () => {
    const view = render(<PrivateChat name={LABEL} website chat={binding()} roomChatUp />);
    expect(pane().querySelector(".conversation-log")?.textContent).toBe(
      "Nothing yet — say hello to the person at the website.",
    );
    expect((within(pane()).getByLabelText("Private message") as HTMLInputElement).placeholder).toBe(`message ${LABEL}…`);
    view.rerender(<PrivateChat name={LABEL} website chat={binding()} roomChatUp={false} />);
    expect(
      within(pane()).getByText(
        "The person at the website is reachable once this room's chat is up — it starts by itself.",
      ),
    ).toBeTruthy();
    // The pane of a browser never speaks of a machine.
    expect(within(pane()).queryByText(/machine/)).toBeNull();
  });
});

/** 0.21.0 (the owner: every chat window has a Clear and a Stop): the two
 *  panes of a machine's view read ONE history — each has its own Clear (its
 *  view alone), and both carry the one Stop (the thread's). What belongs to
 *  the thread — the Clears, the Stop's state — lives in useChat, so the
 *  tests of THAT run the panes on the real hook, held once as the app holds
 *  it; the rest hand the panes a binding. */
describe("a machine's two panes — Clear for one's own view, Stop for the one thread (0.21.0)", () => {
  /** A binding backed by spies, as the PrivateChat ones are. */
  const binding = (over: Partial<ChatBinding> = {}): ChatBinding => ({
    lines: [],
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
  const line = (id: number, sender: string, body: string): ChatLine => ({ id, ts_ms: id, sender, body });
  const history = [
    line(1, "user", "hi mom"),
    line(2, "peer-user", "hello dear"),
    line(3, "to-agent", "clean temp files"),
    line(4, "peer-agent", "done, freed 3 GB"),
  ];
  const KEY = laptop.signaling_device_id!;
  /** Both panes of one machine on its REAL thread (useChat), held once and
   *  outliving the panes, which are keyed by the machine — as App does it. */
  function Stand({ k }: { k: string }) {
    const chat = useChat(k);
    const name = k === KEY ? "LAPTOP" : "PHONE";
    return (
      <>
        <PrivateChat key={`person-${k}`} name={name} chat={chat} roomChatUp />
        <AgentChat key={`agent-${k}`} name={name} chat={chat} />
      </>
    );
  }
  /** Both panes of LAPTOP on a binding, as the app shows them: one history. */
  const show = (chat: ChatBinding) => (
    <>
      <PrivateChat name="LAPTOP" chat={chat} roomChatUp />
      <AgentChat name="LAPTOP" chat={chat} />
    </>
  );
  const privatePane = () => screen.getByLabelText("Private chat with LAPTOP");
  const agentBox = () => screen.getByLabelText("Agent on the remote machine");
  const headButtons = (pane: HTMLElement) =>
    [...pane.querySelectorAll("header button")].map((button) => button.textContent);
  /** LAPTOP's panes on its real thread, its history what the test says. */
  const openLive = async (lines: ChatLine[]) => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue(lines);
    const view = render(<Stand k={KEY} />);
    await screen.findByText(lines[0]!.body);
    return view;
  };

  it("each head carries Clear and Stop, and nothing else", () => {
    render(show(binding({ lines: history })));
    expect(headButtons(privatePane())).toEqual(["Clear", "Stop"]);
    expect(headButtons(agentBox())).toEqual(["Clear", "Stop"]);
  });

  it("Clear empties THAT pane's view alone: no verb spent, the history not read again, the other pane keeps its lines", async () => {
    await openLive(history);
    fireEvent.click(within(privatePane()).getByRole("button", { name: "Clear" }));
    // The person's lines are gone from the private pane — its empty line
    // is back…
    expect(privatePane().querySelector(".conversation-log")?.textContent).toBe(
      "Nothing yet — say hello to the person at LAPTOP.",
    );
    // …and the agent's pane still shows its own.
    expect(within(agentBox()).getByText("clean temp files")).toBeTruthy();
    expect(within(agentBox()).getByText("done, freed 3 GB")).toBeTruthy();
    // The view only: nothing was asked of the backend, and the history was
    // not so much as read again.
    expect(api.chatSend).not.toHaveBeenCalled();
    expect(api.agentRemoteStop).not.toHaveBeenCalled();
    expect(api.chatHistory).toHaveBeenCalledTimes(1);
    // Nothing left to clear: the press waits.
    expect((within(privatePane()).getByRole("button", { name: "Clear" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("after a Clear a line that arrives still shows — and the cleared ones stay gone", async () => {
    await openLive(history);
    fireEvent.click(within(privatePane()).getByRole("button", { name: "Clear" }));
    act(() => emit("engine://chat", { peer: KEY, id: 5, ts_ms: 5, sender: "user", body: "still there?" }));
    await waitFor(() => expect(within(privatePane()).getByText("still there?")).toBeTruthy());
    expect(privatePane().querySelectorAll(".chat-msg")).toHaveLength(1);
  });

  it("a Clear outlives a switch of computer: the panes go and come back, the history is read again in full — and the pane is still empty", async () => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue(history);
    const view = render(<Stand k={KEY} />);
    await screen.findByText("hi mom");
    fireEvent.click(within(privatePane()).getByRole("button", { name: "Clear" }));
    expect(within(privatePane()).queryByText("hi mom")).toBeNull();
    // Another computer: these panes are gone (keyed by the machine, as in
    // App) and other ones come up on the same thread…
    view.rerender(<Stand k={phone.signaling_device_id!} />);
    await screen.findByLabelText("Private chat with PHONE");
    // …and back: new panes, the history read once more.
    view.rerender(<Stand k={KEY} />);
    await waitFor(() => expect(api.chatHistory).toHaveBeenCalledTimes(3));
    await act(async () => {});
    // It did come back in full — the box beside it, never cleared, shows
    // its lines again…
    expect(within(agentBox()).getByText("clean temp files")).toBeTruthy();
    // …and the Clear still stands: the memory is the machine's, not the pane's.
    expect(within(privatePane()).queryByText("hi mom")).toBeNull();
    expect(privatePane().querySelector(".conversation-log")?.textContent).toBe(
      "Nothing yet — say hello to the person at LAPTOP.",
    );
  });

  it("the other way round: the agent pane's Clear leaves the person's lines alone", async () => {
    await openLive(history);
    fireEvent.click(within(agentBox()).getByRole("button", { name: "Clear" }));
    expect(agentBox().querySelector(".conversation-log")?.textContent).toBe("Tell LAPTOP's agent what to do.");
    expect(within(privatePane()).getByText("hi mom")).toBeTruthy();
    expect(within(privatePane()).getByText("hello dear")).toBeTruthy();
  });

  it("Stop waits in both panes until their agent's answer is awaited — and then it is the thread's stop, from either", () => {
    const stop = vi.fn(async () => {});
    const { rerender } = render(show(binding({ lines: history, stop })));
    // Answered: nothing is awaited, in either pane.
    for (const pane of [privatePane(), agentBox()]) {
      expect((within(pane).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(true);
    }
    // An ask of this machine's is open: both panes offer the same stop.
    rerender(show(binding({ lines: [...history, line(5, "to-agent", "and the printer?")], stop })));
    for (const pane of [privatePane(), agentBox()]) {
      expect((within(pane).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
    }
    fireEvent.click(within(agentBox()).getByRole("button", { name: "Stop" }));
    expect(stop).toHaveBeenCalledTimes(1);
    // A person's line is no answer: the ask is still awaited.
    rerender(show(binding({ lines: [...history, line(5, "to-agent", "and the printer?"), line(6, "peer-user", "hi")], stop })));
    expect((within(privatePane()).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
  });

  it("from the press both panes say \"stopping…\" — until the thread moves: their answer, or the line that closes the ask", () => {
    const ask = line(1, "to-agent", "clean temp files");
    const stopping = () => screen.queryAllByRole("button", { name: "stopping…" });
    const { rerender } = render(show(binding({ lines: [ask], stopState: "stopping" })));
    expect(stopping()).toHaveLength(2);
    for (const button of stopping()) expect((button as HTMLButtonElement).disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    // Their answer lands: the word goes with the wait.
    rerender(show(binding({ lines: [ask, line(2, "peer-agent", "done, freed 3 GB")] })));
    expect(stopping()).toHaveLength(0);
    for (const pane of [privatePane(), agentBox()]) {
      expect((within(pane).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(true);
    }
    // …and so does the line that says the ask never went out.
    rerender(show(binding({ lines: [ask], stopState: "stopping" })));
    expect(stopping()).toHaveLength(2);
    rerender(show(binding({ lines: [ask, line(2, "agent-unsent", "was not sent: x")] })));
    expect(stopping()).toHaveLength(0);
  });

  it("taken by the backend, a stop that ran out of time is over: no pane says \"stopping…\", each says \"LAPTOP did not answer the stop.\" in one line, and Stop can be pressed again", () => {
    const ask = line(1, "to-agent", "clean temp files");
    const state = (over: Partial<ChatBinding>) => show(binding({ lines: [ask], ...over }));
    const { rerender } = render(state({ stopState: "stopping" }));
    expect(screen.getAllByRole("button", { name: "stopping…" })).toHaveLength(2);
    expect(screen.queryByText(/did not answer/)).toBeNull();
    rerender(state({ stopLost: true }));
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    // One line in each pane — exactly those words, with the machine's name.
    const said = screen.getAllByText("LAPTOP did not answer the stop.");
    expect(said).toHaveLength(2);
    expect(within(privatePane()).queryByText("LAPTOP did not answer the stop.")).toBeTruthy();
    expect(within(agentBox()).queryByText("LAPTOP did not answer the stop.")).toBeTruthy();
    // The ask is still awaited: the press is back, in both panes.
    for (const pane of [privatePane(), agentBox()]) {
      expect((within(pane).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
    }
    // …and the line goes when the thread moves.
    rerender(show(binding({ lines: [ask, line(2, "peer-agent", "done, freed 3 GB")] })));
    expect(screen.queryByText(/did not answer/)).toBeNull();
  });

  it("a Stop the backend refused is said in the pane that pressed — and nothing says it is stopping", async () => {
    const stop = vi.fn(async (): Promise<void> => {
      throw new Error("that machine is not reachable");
    });
    render(show(binding({ lines: [line(1, "to-agent", "clean temp files")], stop })));
    fireEvent.click(within(privatePane()).getByRole("button", { name: "Stop" }));
    expect((await within(privatePane()).findByRole("alert")).textContent).toBe("that machine is not reachable");
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    // Only the pane that pressed says it.
    expect(within(agentBox()).queryByRole("alert")).toBeNull();
    // The ask is still open: the press is back.
    expect((within(privatePane()).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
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

/** 0.21.0: what the machine's thread keeps in useChat — a Stop's states and
 *  its clock, and the Clears, by machine. The hook alone, on the bus. */
describe("what the machine's thread keeps (useChat, 0.21.0)", () => {
  const KEY = laptop.signaling_device_id!;
  const OTHER = phone.signaling_device_id!;
  const ask = { peer: KEY, id: 1, ts_ms: 1, sender: "to-agent", body: "clean temp files" };
  const mount = async (k: string | null = KEY) => {
    const hook = renderHook(({ key }: { key: string | null }) => useChat(key), { initialProps: { key: k } });
    // The history pull lands.
    await act(async () => {});
    return hook;
  };
  /** Their answer to the ask. */
  const answer = () =>
    act(() => emit("engine://chat", { peer: KEY, id: 2, ts_ms: 2, sender: "agent", body: "done, freed 3 GB" }));

  beforeEach(() => {
    vi.mocked(api.chatHistory).mockReset().mockResolvedValue([]);
    vi.mocked(api.chatSend).mockReset().mockResolvedValue(undefined);
    vi.mocked(api.agentRemoteStop).mockReset().mockResolvedValue(undefined);
  });

  it("a stop is \"pending\" on its way — a second press spends nothing — and \"stopping\" only once the backend took it", async () => {
    let settle!: () => void;
    vi.mocked(api.agentRemoteStop).mockImplementation(
      () => new Promise<void>((resolve) => { settle = resolve; }),
    );
    const { result } = await mount();
    act(() => emit("engine://chat", ask));
    let press!: Promise<void>;
    act(() => {
      press = result.current.stop();
    });
    await act(async () => {});
    expect(api.agentRemoteStop).toHaveBeenCalledTimes(1);
    expect(api.agentRemoteStop).toHaveBeenCalledWith(KEY);
    expect(result.current.stopState).toBe("pending");
    // Nothing says it is stopping yet — and a second press is not a second call.
    await act(async () => {
      await result.current.stop();
    });
    expect(api.agentRemoteStop).toHaveBeenCalledTimes(1);
    expect(result.current.stopState).toBe("pending");
    await act(async () => {
      settle();
      await press;
    });
    expect(result.current.stopState).toBe("stopping");
    expect(result.current.stopLost).toBe(false);
  });

  it("a stop the backend refused is never \"stopping\": idle again, with nothing lost", async () => {
    vi.mocked(api.agentRemoteStop).mockRejectedValue(new Error("LAPTOP is not running a task of yours"));
    const { result } = await mount();
    act(() => emit("engine://chat", ask));
    let said = "";
    await act(async () => {
      await result.current.stop().catch((e: Error) => {
        said = e.message;
      });
    });
    // The sentence is the caller's to show — and the thread never said it was stopping.
    expect(said).toBe("LAPTOP is not running a task of yours");
    expect(result.current.stopState).toBe("idle");
    expect(result.current.stopLost).toBe(false);
  });

  it("a line of that machine ends \"stopping\" — and with it anything about a stop that machine did not answer", async () => {
    const { result } = await mount();
    act(() => emit("engine://chat", ask));
    await act(async () => {
      await result.current.stop();
    });
    expect(result.current.stopState).toBe("stopping");
    await answer();
    expect(result.current.stopState).toBe("idle");
    expect(result.current.stopLost).toBe(false);
  });

  it("taken, and that machine saying nothing: \"stopping\" ends by itself at 150 s — then it is over, and the thread says the stop was lost", async () => {
    expect(STOP_REACH_MS).toBe(150_000);
    // Only the stop's own clock is faked; it keeps step with the real one so
    // nothing else is held up, and the test jumps it ahead.
    vi.useFakeTimers({ toFake: ["setTimeout", "clearTimeout"], shouldAdvanceTime: true });
    const { result } = await mount();
    act(() => emit("engine://chat", ask));
    await act(async () => {
      await result.current.stop();
    });
    expect(result.current.stopState).toBe("stopping");
    // Press Stop, emit nothing, advance two minutes: still stopping — the
    // stop and its answer can both travel by the mailbox, emptied every 60 s.
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(result.current.stopState).toBe("stopping");
    expect(result.current.stopLost).toBe(false);
    // …and 31 s more: past 150 s.
    act(() => {
      vi.advanceTimersByTime(31_000);
    });
    expect(result.current.stopState).toBe("idle");
    expect(result.current.stopLost).toBe(true);
    // It stays so — for good — with the thread still.
    act(() => {
      vi.advanceTimersByTime(150_000);
    });
    expect(result.current.stopState).toBe("idle");
    expect(result.current.stopLost).toBe(true);
    // Their answer at last: even the word that it was lost goes.
    await answer();
    expect(result.current.stopLost).toBe(false);
  });

  it("a stop taken for a machine is not carried to another: picked anew, the thread starts idle", async () => {
    const { result, rerender } = await mount();
    act(() => emit("engine://chat", ask));
    await act(async () => {
      await result.current.stop();
    });
    expect(result.current.stopState).toBe("stopping");
    rerender({ key: OTHER });
    await act(async () => {});
    expect(result.current.stopState).toBe("idle");
    expect(result.current.stopLost).toBe(false);
  });

  it("keeps the Clears by machine: another computer's lines are not cleared, and the ones that were stay so across a switch", async () => {
    const mine: ChatLine[] = [
      { id: 1, ts_ms: 1, sender: "user", body: "hi mom" },
      { id: 2, ts_ms: 2, sender: "to-agent", body: "clean temp files" },
    ];
    const theirs: ChatLine[] = [{ id: 1, ts_ms: 1, sender: "user", body: "hi other" }];
    vi.mocked(api.chatHistory).mockImplementation(async (code) => (code === KEY ? mine : theirs));
    const { result, rerender } = await mount();
    expect(result.current.lines).toEqual(mine);
    expect(result.current.cleared.size).toBe(0);
    act(() => result.current.clearView(result.current.lines));
    // The view only: the history the hook holds is as it was.
    expect(result.current.lines).toEqual(mine);
    expect([...result.current.cleared]).toEqual([1, 2]);
    // Another computer — the same line ids there are nobody's cleared lines.
    rerender({ key: OTHER });
    await act(async () => {});
    expect(result.current.lines).toEqual(theirs);
    expect(result.current.cleared.size).toBe(0);
    // And back, the history read again: the Clear still stands.
    rerender({ key: KEY });
    await act(async () => {});
    expect(result.current.lines).toEqual(mine);
    expect([...result.current.cleared]).toEqual([1, 2]);
    // With no machine, there is nothing to clear and nothing cleared.
    rerender({ key: null });
    await act(async () => {});
    expect(result.current.cleared.size).toBe(0);
    act(() => result.current.clearView([]));
    rerender({ key: KEY });
    await act(async () => {});
    expect([...result.current.cleared]).toEqual([1, 2]);
  });
});
