/** The Update press on another machine's page (ADR-026, jsdom +
 * testing-library). Every machine of an account is one owner's (the
 * owner's ruling, 2026-12-22): from here the person may order an update for
 * any other machine, and that machine updates at once, with nobody at it.
 * The press sends one signed request naming that machine and nothing to
 * run; what the page then says is that machine's own word, read off the
 * account's machines list — and, between words, how long the order stood.
 *
 * The doubles are the machine-talk.test ones (see that file's note): the
 * ipc module is answered per test, Tauri's bridge in-page, the event bus
 * controllable. */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { api } from "../ipc";
import { ANSWER_SHOWN_MS, ORDER_WAIT_MS, WORD_STALE_MS, updateView } from "../machineUpdate";
import { PRESS_STAND_IN_MS, sameOrder } from "../hooks/useMachineUpdate";
import type { AccountMachine, HumanRoomState, MachineUpdateOrder, SwarmState } from "../types";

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
    chatHistory: vi.fn(async () => []),
    chatSend: vi.fn(async () => {}),
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(async () => {}),
    accountSignup: vi.fn(async () => {}),
    accountLogout: vi.fn(async () => {}),
    accountOrderUpdate: vi.fn(async () => {}),
    commanderJobs: vi.fn(async () => []),
    commanderPeers: vi.fn(async () => []),
    commanderScreenshot: vi.fn(async () => {}),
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
  last_seen_at_ms: Date.now(),
  signaling_device_id: "02375c66e2ac993d",
  is_self: true,
  app_version: "0.17.2",
  update_order: null,
};

const LAPTOP = "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq";
const DESKTOP = "ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW21";
const laptopWith = (over: Partial<AccountMachine> = {}): AccountMachine => ({
  installation_id: LAPTOP,
  label: "LAPTOP",
  last_seen_at_ms: Date.now(),
  signaling_device_id: "11275e319b21a48c",
  is_self: false,
  app_version: "0.17.1",
  update_order: null,
  ...over,
});

/** A second machine of the account, as the rail lists it. */
const desktopWith = (over: Partial<AccountMachine> = {}): AccountMachine => ({
  ...laptopWith(),
  installation_id: DESKTOP,
  label: "DESKTOP",
  signaling_device_id: "21275e319b21a48c",
  ...over,
});

const NOW = 1_800_000_000_000;
/** An order made `agoMs` before NOW, with the machine's word on it. */
const orderWith = (over: Partial<MachineUpdateOrder> = {}): MachineUpdateOrder => ({
  ordered_at_ms: NOW - 60_000,
  ordered_by: self.installation_id,
  version: "0.17.2",
  taken_at_ms: null,
  state: null,
  note: null,
  reported_at_ms: null,
  ...over,
});

const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockResolvedValue(roomJoined);
  vi.mocked(api.roomsSend).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.roomsRotate).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountOrderUpdate).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});

describe("updateView — what an order says on the page", () => {
  const order = (state: MachineUpdateOrder["state"], agoMs: number, note: string | null = null) =>
    orderWith({ state, note, taken_at_ms: state === null ? null : NOW - 50_000, reported_at_ms: agoMs < 0 ? null : NOW - agoMs });

  it("no order: the press, and nothing to say", () => {
    expect(updateView(null, "0.17.1", NOW)).toEqual({ press: true, line: null, tone: null });
  });

  it("a Deeparzak from before update orders (no version said) has no press; one line says why — whatever the list says of an order", () => {
    const old = updateView(null, null, NOW);
    expect(old.press).toBe(false);
    expect(old.tone).toBe("info");
    expect(old.line).toMatch(/from before update orders/);
    expect(updateView(order("downloading", 1000), null, NOW)).toEqual(old);
  });

  it("ordered, no word yet: two minutes of waiting, then it is said to update when it is back on — and never pressed again meanwhile", () => {
    expect(updateView(orderWith({ ordered_at_ms: NOW - ORDER_WAIT_MS + 1 }), "0.17.1", NOW)).toEqual({
      press: false,
      line: "Update ordered — waiting for it to answer",
      tone: "info",
    });
    expect(updateView(orderWith({ ordered_at_ms: NOW - ORDER_WAIT_MS }), "0.17.1", NOW)).toEqual({
      press: false,
      line: "Update ordered — it updates as soon as this computer is back on",
      tone: "info",
    });
  });

  it("taken, downloading, installing: 'Updating…' — and after twenty minutes without a word, the press is back with a line", () => {
    for (const state of ["taken", "downloading", "installing"] as const) {
      expect(updateView(order(state, WORD_STALE_MS - 1), "0.17.1", NOW), state).toEqual({
        press: false,
        line: "Updating…",
        tone: "info",
      });
      expect(updateView(order(state, WORD_STALE_MS), "0.17.1", NOW), state).toEqual({
        press: true,
        line: "No word from this computer for a while — order it again",
        tone: "error",
      });
    }
  });

  it("the three answers, in the machine's own words: the version it reached or was on, or why it stopped — each for half an hour, then quiet", () => {
    expect(updateView(order("done", 1000, "0.17.2"), "0.17.1", NOW)).toEqual({
      press: true,
      line: "Updated to 0.17.2",
      tone: "ok",
    });
    expect(updateView(order("current", 1000, "0.17.2"), "0.17.2", NOW)).toEqual({
      press: true,
      line: "Already on 0.17.2",
      tone: "info",
    });
    expect(updateView(order("failed", 1000, "the network is down"), "0.17.1", NOW)).toEqual({
      press: true,
      line: "Didn't update — the network is down",
      tone: "error",
    });
    // An answer with no note still says what it was.
    expect(updateView(order("failed", 1000), "0.17.1", NOW).line).toBe("Didn't update");
    expect(updateView(order("done", 1000), "0.17.1", NOW).line).toBe("Updated");
    // …and each is quiet again half an hour after it was said.
    for (const state of ["done", "current", "failed"] as const) {
      expect(updateView(order(state, ANSWER_SHOWN_MS, "x"), "0.17.1", NOW), state).toEqual({
        press: true,
        line: null,
        tone: null,
      });
    }
  });
});

describe("the Update press on a machine's page", () => {
  const press = () => screen.queryByRole("button", { name: "Update" });
  const rail = () => screen.getByRole("navigation", { name: "Machines" });
  const statusLine = () => document.querySelector(".center p[role='status']")?.textContent ?? null;
  const alertLine = () => document.querySelector(".center p[role='alert']")?.textContent ?? null;

  /** Signed in, the account's chat up, LAPTOP picked, with these machines. */
  const openOn = async (machines: AccountMachine[] = [self, laptopWith()], pick = "LAPTOP") => {
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue(machines);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(await within(rail()).findByRole("button", { name: pick }));
    await screen.findByRole("heading", { name: pick });
  };
  /** Another machine picked from the rail. */
  const pick = async (name: string) => {
    fireEvent.click(within(rail()).getByRole("button", { name }));
    await screen.findByRole("heading", { name });
  };
  /** The account's list says something new, the way Rust pushes it. */
  const listSays = (laptop: AccountMachine) =>
    act(async () => {
      emit("app://account-directory", [self, laptop]);
    });

  it("sits beside Screenshot on another machine's page, with that machine's version under its name", async () => {
    await openOn();
    expect(press()).toBeTruthy();
    expect(screen.getByRole("button", { name: "Screenshot" })).toBeTruthy();
    expect(screen.getByText("v0.17.1")).toBeTruthy();
    expect(statusLine()).toBeNull();
    expect(api.accountOrderUpdate).not.toHaveBeenCalled();
  });

  it("a press orders the update for THAT machine — by its installation id — and the page waits for its answer", async () => {
    await openOn();
    fireEvent.click(press()!);
    await waitFor(() => expect(api.accountOrderUpdate).toHaveBeenCalledWith(LAPTOP));
    expect(vi.mocked(api.accountOrderUpdate).mock.calls[0]!.length).toBe(1);
    // Taken: no second press while the answer is waited for.
    await waitFor(() => expect(statusLine()).toBe("Update ordered — waiting for it to answer"));
    expect(press()).toBeNull();
  });

  it("after a press, the list's word is the page's — by the server's stamp of the order, even where that stamp is older than this machine's clock said", async () => {
    await openOn();
    fireEvent.click(press()!);
    await waitFor(() => expect(statusLine()).toBe("Update ordered — waiting for it to answer"));
    // The server stamps the order before its answer comes back, so its
    // stamp is always older than the moment this machine saw the press
    // taken — by more when this clock runs ahead of the server's.
    const stamped = Date.now() - 300;
    await listSays(
      laptopWith({
        update_order: orderWith({ ordered_at_ms: stamped, state: "downloading", taken_at_ms: stamped + 100, reported_at_ms: Date.now() }),
      }),
    );
    await waitFor(() => expect(statusLine()).toBe("Updating…"));
    expect(press()).toBeNull();
    await listSays(
      laptopWith({
        app_version: "0.17.2",
        update_order: orderWith({ ordered_at_ms: stamped, state: "done", note: "0.17.2", taken_at_ms: stamped + 100, reported_at_ms: Date.now() }),
      }),
    );
    await waitFor(() => expect(statusLine()).toBe("Updated to 0.17.2"));
    expect(press()).toBeTruthy();
    expect(alertLine()).toBeNull();
  });

  it("an answer that lands after another machine was picked is no other machine's — not its order, not its refusal", async () => {
    let settle!: () => void;
    vi.mocked(api.accountOrderUpdate).mockImplementation(
      () => new Promise<void>((resolve) => { settle = resolve; }),
    );
    await openOn([self, laptopWith(), desktopWith()]);
    fireEvent.click(press()!);
    await waitFor(() => expect(statusLine()).toBe("Ordering…"));
    await pick("DESKTOP");
    await act(async () => { settle(); });
    // DESKTOP's page says nothing of LAPTOP's order, and its own press is there.
    expect(statusLine()).toBeNull();
    expect(alertLine()).toBeNull();
    expect(press()).toBeTruthy();

    // And a refusal that lands there is no page's either.
    let refuse!: (e: unknown) => void;
    vi.mocked(api.accountOrderUpdate).mockImplementation(
      () => new Promise<void>((_resolve, reject) => { refuse = reject; }),
    );
    fireEvent.click(press()!);
    await waitFor(() => expect(statusLine()).toBe("Ordering…"));
    await pick("LAPTOP");
    await act(async () => { refuse(new Error("that computer is not in this account any more — the list is read again")); });
    expect(alertLine()).toBeNull();
    expect(statusLine()).toBeNull();
    expect(press()).toBeTruthy();
    // The press on LAPTOP is free again (the one on its way was DESKTOP's).
    fireEvent.click(press()!);
    await waitFor(() => expect(vi.mocked(api.accountOrderUpdate).mock.calls.length).toBe(3));
    expect(vi.mocked(api.accountOrderUpdate).mock.calls[2]![0]).toBe(LAPTOP);
  });

  it("sameOrder reads the server's stamp of an order, never this machine's clock", () => {
    expect(sameOrder(null, null)).toBe(true);
    expect(sameOrder(orderWith(), null)).toBe(false);
    expect(sameOrder(null, orderWith())).toBe(false);
    // The same order with a later word on it is the same order.
    expect(sameOrder(orderWith({ ordered_at_ms: 5, state: "done" }), orderWith({ ordered_at_ms: 5 }))).toBe(true);
    // An order made again is another.
    expect(sameOrder(orderWith({ ordered_at_ms: 6 }), orderWith({ ordered_at_ms: 5 }))).toBe(false);
    // A press stands in for the list for two minutes — one whole refresh of
    // the list and more — and no longer.
    expect(PRESS_STAND_IN_MS).toBe(120_000);
  });

  it("a refused press says why, in the server's words, and the press is back", async () => {
    vi.mocked(api.accountOrderUpdate).mockRejectedValue(
      new Error("that computer is not in this account any more — the list is read again"),
    );
    await openOn();
    fireEvent.click(press()!);
    await waitFor(() =>
      expect(alertLine()).toBe("that computer is not in this account any more — the list is read again"),
    );
    expect(press()).toBeTruthy();
  });

  it("the list's word is the page's: taken and lost behind, then its answer", async () => {
    await openOn();
    await listSays(laptopWith({ update_order: orderWith({ state: "downloading", taken_at_ms: NOW, reported_at_ms: Date.now() }) }));
    await waitFor(() => expect(statusLine()).toBe("Updating…"));
    expect(press()).toBeNull();

    await listSays(laptopWith({ app_version: "0.17.2", update_order: orderWith({ state: "done", note: "0.17.2", taken_at_ms: NOW, reported_at_ms: Date.now() }) }));
    await waitFor(() => expect(statusLine()).toBe("Updated to 0.17.2"));
    expect(screen.getByText("v0.17.2")).toBeTruthy();
    expect(press()).toBeTruthy();
    expect(alertLine()).toBeNull();
  });

  it("a machine that did not update says why, and the press is there to order it again", async () => {
    await openOn([self, laptopWith({ update_order: orderWith({ state: "failed", note: "the network is down", taken_at_ms: NOW, reported_at_ms: Date.now() }) })]);
    await waitFor(() => expect(document.querySelector(".center p[role='alert']")?.textContent).toBe("Didn't update — the network is down"));
    expect(press()).toBeTruthy();
  });

  it("a machine whose Deeparzak is from before update orders has no press, and one line says why", async () => {
    await openOn([self, laptopWith({ app_version: null })]);
    expect(press()).toBeNull();
    expect(statusLine()).toBe(
      "This computer's Deeparzak is from before update orders — it updates from its own banner",
    );
  });
});
