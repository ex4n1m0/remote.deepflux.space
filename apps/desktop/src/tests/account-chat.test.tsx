/** ADR-020: the room word is gone — a room is the ACCOUNT's own, so the
 * sign-in is the only gate (jsdom + testing-library). Signed in, the app
 * opens straight on the account's chat: no room card, no word to type, no
 * join verb anywhere. The chat view still closes for a machine page and
 * comes back from the rail; a chat node that could not start, or a server
 * without the chat hub, is said in the view while the app stays open; and a
 * state that says "no account" closes the chat view (the chat ends with the
 * account). The ipc and app modules are mocked: the swarm state and the
 * chat state are set per test.
 *
 * The doubles are the account-gate.test ones (see that file's note for why
 * both the event-bus mock and Tauri's own test bridge are needed). */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import App from "../App";
import { api } from "../ipc";
import { CHAT_FILES_SINCE, MAIL_KEPT_MS } from "../components/chatShare";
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
    // empty state. The swarm state, the chat state and the verbs are set
    // per test. ADR-020: there is no roomsJoin / roomsLeave verb at all.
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
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(async () => {}),
    accountSignup: vi.fn(async () => {}),
    accountLogout: vi.fn(async () => {}),
    // ADR-025: no bridge — no jobs, no peers (the App-level hook pulls).
    commanderJobs: vi.fn(async () => []),
    commanderPeers: vi.fn(async () => []),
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
const notJoined: SwarmState = { status: "not_joined" };

/** A chat state as the Rust side reports it. `room_set` is true from the
 * sign-in on (ADR-020: the room is the account's — nobody joins it). */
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
  room_set: true,
  room_id: "ab".repeat(32),
  ...over,
});

/** The account's room, the node connecting. */
const roomStarting = room({ joined: true, status: "connecting" });
/** In the room, hosting it. */
const roomJoined = room({
  joined: true,
  status: "hosting",
  room: "ab".repeat(32),
  epoch: 1,
  we_are_host: true,
  my_peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS",
});
/** The chat node could not start on this machine (its listen port is
 * taken) — the shape the Rust side sends when the node fails to spawn:
 * not joined, the reason under it. A server without the chat hub is never
 * this — that is `roomUnavailable`, never a failure. */
const roomFailed = room({ status: "failed", error: "listen: address in use" });
/** The account server has no chat hub. The Rust side says so at once
 * (joined, the room never reported, no node started) and looks again ten
 * minutes later. The room itself stands. */
const roomUnavailable = room({ ...roomStarting, status: "unavailable" });
/** Nobody signed in: no account, so no room (the chat ended with it). */
const roomNone = room({ room_set: false, room_id: null });

/** The sentence while the chat has not started yet. */
const STARTING = /chat is starting/i;
/** The one sentence for a chat node that could not be started here. */
const NODE_FAILED = "Room chat couldn't start on this machine.";
const SERVER_SENTENCE = "Room chat is not available on this server yet.";
const SERVER_HINT =
  "The app looks again on its own; your machines are still grouped by your account.";

/** Tauri's test bridge: `window.__TAURI_INTERNALS__` with the event plugin
 * answered in-page (see the account-gate.test note for why both doubles
 * are needed). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset().mockResolvedValue(joined);
  vi.mocked(api.roomsState).mockReset().mockRejectedValue(new Error("no bridge"));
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

describe("the account's chat opens with the sign-in (ADR-020)", () => {
  /** The rail: part of the app, so it exists only while the app is open. */
  const rail = () => screen.queryByRole("navigation", { name: "Machines" });
  /** useHumanRooms' listener is armed once its post-listen re-pull ran. */
  const roomListenerArmed = () => waitFor(() => expect(api.roomsState).toHaveBeenCalledTimes(2));
  /** useSwarm's listener is armed once its post-listen re-pull ran. */
  const swarmListenerArmed = () => waitFor(() => expect(api.swarmStatus).toHaveBeenCalledTimes(2));
  const pushRoom = (state: HumanRoomState) => {
    act(() => emit("human-chat://state", state));
  };
  const pushSwarm = (state: SwarmState) => {
    act(() => emit("swarm://state", state));
  };
  const chatHeading = () => screen.queryByRole("heading", { name: "Only Humans Chat" });

  /** Nothing in the app asks for a room word, and nothing offers a join. */
  const noRoomWordAnywhere = () => {
    expect(screen.queryByLabelText(/room word/i)).toBeNull();
    expect(screen.queryByText(/room word/i)).toBeNull();
    expect(screen.queryByRole("button", { name: /join a room/i })).toBeNull();
    expect(screen.queryByRole("button", { name: /enter the room/i })).toBeNull();
    expect(screen.queryByRole("button", { name: "Leave" })).toBeNull();
  };

  it("signed in: the app opens straight on the account's chat — no room card and no word anywhere", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomStarting);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    expect(rail()).toBeTruthy();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
    expect(screen.getByText(/The chat is connecting…/)).toBeTruthy();
    noRoomWordAnywhere();
    // The chat started by itself: no verb was pressed for it.
    expect(api.roomsRotate).not.toHaveBeenCalled();
    expect(api.roomsSend).not.toHaveBeenCalled();
  });

  it("before the chat's first state arrives the app is already open on the chat — no gate in between", async () => {
    vi.mocked(api.roomsState).mockImplementation(() => new Promise<HumanRoomState>(() => {}));
    render(<App />);
    // The sign-in state arrives (signed in); the chat state never does.
    await swarmListenerArmed();
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(chatHeading()).toBeTruthy();
    expect(screen.getByText(STARTING)).toBeTruthy();
    expect(screen.queryByText("Checking…")).toBeNull();
    noRoomWordAnywhere();
  });

  it("signed out: the sign-in card comes first — the chat waits behind it", async () => {
    vi.mocked(api.swarmStatus).mockResolvedValue(notJoined);
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Sign in" });
    expect(rail()).toBeNull();
    expect(chatHeading()).toBeNull();
  });

  it("a chat state that lags behind the sign-in does not close the chat view: the moment after a sign-in it is open, on the starting sentence", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomNone);
    render(<App />);
    // The sign-in says joined; the chat's own state still says no account —
    // the node's first push is a moment behind, and the machine page must
    // not show in between.
    await swarmListenerArmed();
    await roomListenerArmed();
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(chatHeading()).toBeTruthy();
    expect(screen.getByText(STARTING)).toBeTruthy();
    noRoomWordAnywhere();
  });

  it("the chat ends with the account: signed out, the sign-in card replaces the chat view", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    await swarmListenerArmed();
    pushSwarm(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    expect(chatHeading()).toBeNull();
    expect(rail()).toBeNull();
  });

  it("Close hides the chat for the machine page; the rail's chat icon brings it back", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(screen.getByRole("button", { name: "Close Only Humans Chat" }));
    expect(chatHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "Pick a machine" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Only Humans Chat" }));
    expect(chatHeading()).toBeTruthy();
  });

  it("picking a machine in the rail leaves the chat for that machine's page", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.accountDirectoryMachines).mockResolvedValue([
      {
        installation_id: "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1",
        label: "ZRTZ3080",
        last_seen_at_ms: 1,
        signaling_device_id: "02375c66e2ac993d",
        is_self: true,
        app_version: null,
        update_order: null,
      },
      {
        installation_id: "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq",
        label: "MOMS-PC",
        last_seen_at_ms: 1,
        signaling_device_id: "0123456789abcdef",
        is_self: false,
        app_version: null,
        update_order: null,
      },
    ]);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    // The rail row is the machine's name.
    fireEvent.click(await screen.findByRole("button", { name: "MOMS-PC" }));
    expect(chatHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "MOMS-PC" })).toBeTruthy();
  });

  it("after the chat was closed, the next sign-in opens the app on the chat again", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    fireEvent.click(screen.getByRole("button", { name: "Close Only Humans Chat" }));
    expect(chatHeading()).toBeNull();
    // Sign out (the state event), then sign in again: the app opens on the chat.
    await swarmListenerArmed();
    pushSwarm(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    pushSwarm(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(chatHeading()).toBeTruthy();
  });

  it("a chat node that could not start keeps the app open: the chat view says so — about this machine, not the server", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomStarting);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    await roomListenerArmed();
    pushRoom(roomFailed);
    await screen.findByText(NODE_FAILED);
    expect(chatHeading()).toBeTruthy();
    expect(screen.getByText("listen: address in use")).toBeTruthy();
    // Nobody can join by hand (ADR-020): the view says the app sees to it.
    expect(screen.getByText("The app tries again by itself.")).toBeTruthy();
    // Neither server sentence — the missing hub's, the slow chat's — is a
    // failure's.
    expect(screen.queryByText(/not available on this server/i)).toBeNull();
  });

  it("a server without the chat hub keeps the app open: the chat view says so at once, and nothing offers another room", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomUnavailable);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    expect(screen.getByText(SERVER_SENTENCE)).toBeTruthy();
    expect(screen.getByText(SERVER_HINT)).toBeTruthy();
    // Not the generic line of a chat that is merely not ready.
    expect(screen.queryByText(/The chat is connecting…/)).toBeNull();
    noRoomWordAnywhere();
    expect(rail()).toBeTruthy();
  });

  it("with no bridge and no state the app renders (jsdom) — on the machine page, as before", () => {
    // No bridge object at all: nothing will ever answer, so no state ever
    // arrives. The first paint is the app — not a gate card, and on the
    // machine page, since no account is known.
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    vi.mocked(api.swarmStatus).mockRejectedValue(new Error("no bridge"));
    const view = render(<App />);
    expect(rail()).toBeTruthy();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(screen.queryByText("Checking…")).toBeNull();
    expect(chatHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "Pick a machine" })).toBeTruthy();
    // The app's hooks keep settling after unmount, and their late
    // listeners need the bridge object (the account-gate.test note) — put
    // it back now that the first paint is on record.
    view.unmount();
    installBridge();
  });
});

/** ADR-020: of the old engine's events one is left — `engine://info`, a
 * plain notice from Rust (a room change the account server takes later, an
 * account problem). The app shows its message as the info line under the
 * header. */
describe("the notice line (engine://info)", () => {
  const rail = () => screen.queryByRole("navigation", { name: "Machines" });
  const infoLine = () => document.querySelector(".info-line");
  /** useSwarm's listener is armed once its post-listen re-pull ran. */
  const swarmListenerArmed = () => waitFor(() => expect(api.swarmStatus).toHaveBeenCalledTimes(2));
  const pushSwarm = (state: SwarmState) => {
    act(() => emit("swarm://state", state));
  };
  const NOTICE = "The account server takes this room change a little later.";
  /** Signed in, the chat up, the notice listener armed. */
  const openApp = async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    await waitFor(() => expect(listeners.has("engine://info")).toBe(true));
  };

  it("the app listens for engine://info and shows its message as the info line", async () => {
    await openApp();
    // Nothing is said before Rust says something.
    expect(infoLine()).toBeNull();
    act(() => emit("engine://info", { message: NOTICE }));
    expect(infoLine()?.textContent).toBe(NOTICE);
    // One line: the newest notice takes the place of the one before it.
    act(() => emit("engine://info", { message: "The account server took the room change." }));
    expect(document.querySelectorAll(".info-line")).toHaveLength(1);
    expect(infoLine()?.textContent).toBe("The account server took the room change.");
  });

  it("the last account's notice does not come back with the next sign-in", async () => {
    await openApp();
    await swarmListenerArmed();
    act(() => emit("engine://info", { message: NOTICE }));
    expect(infoLine()).toBeTruthy();
    pushSwarm(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    pushSwarm(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(infoLine()).toBeNull();
  });
});

/** Small files in the chat (2026-12-22): the App wires the account's
 *  machines to the pane's paperclip — a machine seen lately on a Deeparzak
 *  from before file lines shuts it, by name, and it lets go by itself when
 *  that machine is updated or goes quiet. The rule itself is
 *  chat-files.test's; this is the wiring. */
describe("the chat's paperclip and the account's machines (2026-12-22)", () => {
  let count = 0;
  const machine = (over: Partial<AccountMachine>): AccountMachine => ({
    installation_id: `machine-${++count}`,
    label: null,
    last_seen_at_ms: Date.now(),
    signaling_device_id: null,
    is_self: false,
    app_version: CHAT_FILES_SINCE,
    update_order: null,
    ...over,
  });
  const pushMachines = (machines: AccountMachine[]) => {
    act(() => emit("app://account-directory", machines));
  };
  const share = () => screen.getByRole("button", { name: "Share a file" }) as HTMLButtonElement;

  /** Signed in, the chat up, the machine list's listener armed. */
  const openApp = async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Only Humans Chat" });
    await waitFor(() => expect(listeners.has("app://account-directory")).toBe(true));
    await waitFor(() => expect(share().disabled).toBe(false));
  };

  it("nothing is held back while no machine is listed; a machine behind shuts the paperclip by name until it is updated", async () => {
    await openApp();
    expect(share().title).toContain("Share a file or a picture");
    const self = machine({ is_self: true, label: "THIS-PC" });
    const behind = machine({ label: "MOMS-PC", app_version: "0.17.3" });
    pushMachines([self, behind]);
    await waitFor(() => expect(share().disabled).toBe(true));
    expect(share().title).toBe("Update MOMS-PC from its page first — its Deeparzak cannot show files yet");
    // Updated: the paperclip opens again by itself.
    pushMachines([self, { ...behind, app_version: CHAT_FILES_SINCE }]);
    await waitFor(() => expect(share().disabled).toBe(false));
  });

  it("a machine that goes quiet for as long as the account server keeps a line is not waited for", async () => {
    await openApp();
    const self = machine({ is_self: true, label: "THIS-PC" });
    pushMachines([self, machine({ label: "MOMS-PC", app_version: "0.17.3" })]);
    await waitFor(() => expect(share().disabled).toBe(true));
    const yesterday = machine({ label: "MOMS-PC", app_version: "0.17.3", last_seen_at_ms: Date.now() - MAIL_KEPT_MS - 60_000 });
    pushMachines([self, yesterday]);
    await waitFor(() => expect(share().disabled).toBe(false));
  });

  it("a machine on this computer's own version is never waited for — a build does not shut its own paperclip", async () => {
    await openApp();
    const self = machine({ is_self: true, label: "THIS-PC", app_version: "0.17.3" });
    // That the list is read is seen on a machine that does wait.
    pushMachines([self, machine({ label: "OLD-PC", app_version: "0.17.2" })]);
    await waitFor(() => expect(share().disabled).toBe(true));
    // One on this computer's own version, under the floor as both are.
    pushMachines([self, machine({ label: "MOMS-PC", app_version: "0.17.3" })]);
    await waitFor(() => expect(share().disabled).toBe(false));
  });
});
