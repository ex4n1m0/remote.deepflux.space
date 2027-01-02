/** Remove a computer from the account (0.21.0 — the owner, 2026-12-26:
 *  "add the ability to remove computers from the list of linked computers,
 *  once removed the computers, they can be added again as soon as the user
 *  login with the same user name and password"; jsdom + testing-library).
 *  The press sits in the head of the selected computer's page. An OFFLINE
 *  computer goes at once. An ONLINE one is signed out by the removal, so
 *  one line asks first — Remove or Keep. On success the row leaves the
 *  window's list at once, until the account's list confirms it (one list
 *  that still names it is borne, a second brings the row back); on a
 *  refusal the server's sentence is on that page. This computer's own box
 *  has no page, so it has no Remove.
 *
 *  The doubles are the machine-talk.test ones (see that file's note): the
 *  ipc module is answered per test, Tauri's bridge in-page, the event bus
 *  controllable. */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { api } from "../ipc";
import type { AccountMachine, HumanRoomState, SwarmState } from "../types";

// A controllable event bus (the machine-talk.test doctrine): every listener
// the hooks install lands here, so a test can push the account's list the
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

/** The account's room, up and hosting — the app opens on its chat. */
const roomJoined: HumanRoomState = {
  joined: true,
  room: "ab".repeat(32),
  epoch: 1,
  we_are_host: true,
  status: "hosting",
  peers: [],
  my_peer: "12D3KooWSelf",
  presence_linked: false,
  online: 1,
  error: null,
  room_set: true,
  room_id: "ab".repeat(32),
};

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
/** LAPTOP, last seen long ago: offline. */
const laptopOffline: AccountMachine = { ...laptop, last_seen_at_ms: 1 };
const phone: AccountMachine = {
  installation_id: "Ph0nePh0nePh0nePh0nePh0nePh0nePh0nePh0nePh0n",
  label: "PHONE",
  last_seen_at_ms: Date.now(),
  signaling_device_id: "21175e319b21a48d",
  is_self: false,
  app_version: null,
  update_order: null,
};

/** Tauri's test bridge: `window.__TAURI_INTERNALS__` with the event plugin
 * answered in-page (see the account-gate.test note). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.accountRemoveMachine).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});

describe("Remove a computer from the account (0.21.0, the owner, 2026-12-26)", () => {
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  /** The rail's boxes, top to bottom. */
  const names = () => [...rail().querySelectorAll(".rail-name")].map((el) => el.textContent);
  const head = () => document.querySelector(".machine-head") as HTMLElement;
  /** The head's press. */
  const remove = () => within(head()).getByRole("button", { name: /^Remove|Removing/ }) as HTMLButtonElement;
  /** The one line an online computer is asked. */
  const question = () => document.querySelector(".machine-remove") as HTMLElement | null;
  const SENTENCE =
    "Remove LAPTOP? It is on, so it signs out. It comes back when someone signs in on it.";
  const alertLine = () => document.querySelector(".center p[role='alert']")?.textContent ?? null;

  /** Signed in, the account's chat up, with these machines — `pick`'s page opened. */
  const openOn = async (machines: AccountMachine[], pick = "LAPTOP") => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue(machines);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: pick }));
    await screen.findByRole("heading", { name: pick });
  };

  it("the selected computer's page carries Remove beside Screenshot — and nothing is asked before the press", async () => {
    await openOn([self, laptop]);
    expect(remove().textContent).toBe("Remove");
    expect(within(head().querySelector(".machine-presses")!).getAllByRole("button").map((b) => b.textContent)).toEqual([
      "Screenshot",
      "Remove",
    ]);
    expect(question()).toBeNull();
    expect(api.accountRemoveMachine).not.toHaveBeenCalled();
  });

  it("Remove on a computer's page takes THAT computer out — never another one, never this computer", async () => {
    // Two other computers, both offline (each goes at once). PHONE's page is
    // open, and its removal is held on the way.
    let settle!: () => void;
    vi.mocked(api.accountRemoveMachine).mockImplementationOnce(
      () => new Promise<void>((resolve) => { settle = resolve; }),
    );
    await openOn([self, laptopOffline, { ...phone, last_seen_at_ms: 1 }], "PHONE");
    fireEvent.click(remove());
    await waitFor(() => expect(api.accountRemoveMachine).toHaveBeenCalledTimes(1));
    // The page's own computer — not the other offline one.
    expect(vi.mocked(api.accountRemoveMachine).mock.calls).toEqual([[phone.installation_id]]);
    expect(names()).toEqual(["ZRTZ3080", "LAPTOP", "PHONE"]);
    // LAPTOP's page meanwhile: its Remove is its own — to press, and not
    // "Removing…" for a removal that is not its.
    fireEvent.click(within(rail()).getByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    const laptopRemove = within(head()).getByRole("button", { name: "Remove" });
    expect(laptopRemove).toHaveProperty("disabled", false);
    fireEvent.click(laptopRemove);
    await waitFor(() => expect(api.accountRemoveMachine).toHaveBeenCalledTimes(2));
    expect(vi.mocked(api.accountRemoveMachine).mock.calls).toEqual([
      [phone.installation_id],
      [laptop.installation_id],
    ]);
    // LAPTOP's row leaves at once; PHONE's waits for its own answer.
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE"]));
    await act(async () => { settle(); });
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080"]));
    // No page is left to carry a Remove: the group view has no head.
    expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: /^Remove/ })).toBeNull();
    // And this computer's own box is no page at all — nothing named it.
    expect(within(rail()).queryByRole("button", { name: "ZRTZ3080" })).toBeNull();
    expect(vi.mocked(api.accountRemoveMachine).mock.calls.flat()).not.toContain(self.installation_id);
  });

  it("an OFFLINE computer is removed at once — one call, by its installation id — and its row and its page leave at once", async () => {
    await openOn([self, phone, laptopOffline]);
    expect(screen.getByText("offline")).toBeTruthy();
    expect(names()).toEqual(["ZRTZ3080", "PHONE", "LAPTOP"]);
    fireEvent.click(remove());
    // No question: nothing asks.
    expect(question()).toBeNull();
    await waitFor(() => expect(api.accountRemoveMachine).toHaveBeenCalledTimes(1));
    expect(vi.mocked(api.accountRemoveMachine).mock.calls).toEqual([[laptop.installation_id]]);
    // The row is gone at once — before the account's list says so (the
    // list still names it; nothing was pushed)…
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE"]));
    expect(within(rail()).queryByRole("button", { name: "LAPTOP" })).toBeNull();
    expect(screen.queryByRole("tab", { name: "Commander · LAPTOP" })).toBeNull();
    // …and its page with it: nobody's to show, so the group chat is back.
    await waitFor(() => expect(screen.queryByRole("heading", { name: "LAPTOP" })).toBeNull());
    expect(screen.getByRole("heading", { name: "Only Humans Chat" })).toBeTruthy();
    expect(api.accountRemoveMachine).toHaveBeenCalledTimes(1);
  });

  it("an ONLINE computer is asked first — one line, exactly, with Remove and Keep — and nothing goes out until Remove", async () => {
    await openOn([self, laptop, phone]);
    expect(screen.getByText("online")).toBeTruthy();
    fireEvent.click(remove());
    await waitFor(() => expect(question()).not.toBeNull());
    const line = question()!;
    // One line: the sentence, then the two buttons.
    expect(line.textContent).toBe(`${SENTENCE}RemoveKeep`);
    expect(within(line).getAllByRole("button").map((button) => button.textContent)).toEqual(["Remove", "Keep"]);
    expect(line.querySelector("[role='status']")?.textContent).toBe(SENTENCE);
    // Nothing has gone out yet — and the head's own Remove waits while the
    // line is up.
    expect(api.accountRemoveMachine).not.toHaveBeenCalled();
    expect(within(head()).getByRole("button", { name: "Remove" })).toHaveProperty("disabled", true);
    // Keep: the line goes, and nothing is removed.
    fireEvent.click(within(line).getByRole("button", { name: "Keep" }));
    expect(question()).toBeNull();
    expect(api.accountRemoveMachine).not.toHaveBeenCalled();
    expect(names()).toEqual(["ZRTZ3080", "LAPTOP", "PHONE"]);
    expect(within(head()).getByRole("button", { name: "Remove" })).toHaveProperty("disabled", false);
    // Asked again, and Remove: one call, by its installation id.
    fireEvent.click(within(head()).getByRole("button", { name: "Remove" }));
    fireEvent.click(within(question()!).getByRole("button", { name: "Remove" }));
    await waitFor(() => expect(api.accountRemoveMachine).toHaveBeenCalledTimes(1));
    expect(vi.mocked(api.accountRemoveMachine).mock.calls).toEqual([[laptop.installation_id]]);
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE"]));
  });

  it("while the command is on its way the head says \"Removing…\" and nothing can be pressed twice", async () => {
    let settle!: () => void;
    vi.mocked(api.accountRemoveMachine).mockImplementation(
      () => new Promise<void>((resolve) => { settle = resolve; }),
    );
    await openOn([self, laptopOffline]);
    fireEvent.click(remove());
    expect(remove().textContent).toBe("Removing…");
    expect(remove().disabled).toBe(true);
    expect(question()).toBeNull();
    fireEvent.click(remove());
    expect(api.accountRemoveMachine).toHaveBeenCalledTimes(1);
    await act(async () => { settle(); });
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080"]));
  });

  it("a refusal is the account server's own sentence, on that page — and the press is back, the row still there", async () => {
    const REFUSED = "the account server did not take it — try again from the website";
    vi.mocked(api.accountRemoveMachine).mockReset().mockRejectedValue(new Error(REFUSED));
    await openOn([self, laptopOffline, phone]);
    fireEvent.click(remove());
    await waitFor(() => expect(alertLine()).toBe(REFUSED));
    expect(remove().textContent).toBe("Remove");
    expect(remove().disabled).toBe(false);
    expect(names()).toEqual(["ZRTZ3080", "PHONE", "LAPTOP"]);
    expect(question()).toBeNull();
  });

  it("an answer that lands after another computer was picked is no other computer's — not its refusal, not its question", async () => {
    let refuse!: (e: unknown) => void;
    vi.mocked(api.accountRemoveMachine).mockImplementation(
      () => new Promise<void>((_resolve, reject) => { refuse = reject; }),
    );
    await openOn([self, laptop, phone]);
    // LAPTOP is online: the line asks, Remove is pressed, the command
    // goes — and meanwhile PHONE is picked.
    fireEvent.click(remove());
    fireEvent.click(within(question()!).getByRole("button", { name: "Remove" }));
    fireEvent.click(within(rail()).getByRole("button", { name: "PHONE" }));
    await screen.findByRole("heading", { name: "PHONE" });
    expect(question()).toBeNull();
    await act(async () => { refuse(new Error("not this computer's to hear")); });
    expect(alertLine()).toBeNull();
    expect(within(head()).getByRole("button", { name: "Remove" })).toHaveProperty("disabled", false);
    // And LAPTOP's page, come back to, says nothing of the press that was
    // refused there: that was asked and answered while it was away.
    fireEvent.click(within(rail()).getByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    expect(alertLine()).toBeNull();
    expect(question()).toBeNull();
  });

  it("the account's next list confirms it: one that still names the computer does not bring its row back — and one without it lets it come back", async () => {
    await openOn([self, laptopOffline, phone]);
    fireEvent.click(remove());
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE"]));
    await waitFor(() => expect(listeners.has("app://account-directory")).toBe(true));
    // The poll's list a moment later — the server not done yet: it still
    // names LAPTOP. The row does not pop back.
    act(() => emit("app://account-directory", [self, laptopOffline, phone]));
    expect(names()).toEqual(["ZRTZ3080", "PHONE"]);
    // The next one, without it, confirms the removal: nothing moves.
    act(() => emit("app://account-directory", [self, phone]));
    expect(names()).toEqual(["ZRTZ3080", "PHONE"]);
    // And it can be added again — someone signs in on it, and the list
    // names it once more: it is a computer of the account like any other.
    act(() => emit("app://account-directory", [self, laptop, phone]));
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "LAPTOP", "PHONE"]));
  });

  it("the hold-out does not last the run: a later list that names the computer again brings its row back", async () => {
    await openOn([self, laptopOffline, phone]);
    fireEvent.click(remove());
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE"]));
    await waitFor(() => expect(listeners.has("app://account-directory")).toBe(true));
    // The first list after the removal still names it: borne (the test above).
    act(() => emit("app://account-directory", [self, laptopOffline, phone]));
    expect(names()).toEqual(["ZRTZ3080", "PHONE"]);
    // The next one names it still — it signed in again, or was never taken
    // out: believed. It is a computer of the account again, like any other
    // (offline still, so after PHONE).
    act(() => emit("app://account-directory", [self, laptopOffline, phone]));
    await waitFor(() => expect(names()).toEqual(["ZRTZ3080", "PHONE", "LAPTOP"]));
  });
});
