/** The room-word gate (ADR-019 step 2, jsdom + testing-library): the card
 * on its own (one field, one verb, the blank-word rule, the busy state, the
 * error line, the quiet "Checking…" card), and the App-level gate — signed
 * in with no room word, the app is not rendered at all, only this card;
 * typing a word reaches api.roomsJoin(word) and nothing else; the state
 * event that says the word is saved opens the app ON the room's
 * conversation. In a room already, the conversation's two verbs reach the
 * same two commands: Change room word… opens the word modal over it (the
 * typed word replaces the saved one), and Leave asks before api.roomsLeave.
 * With no bridge the app renders as before (jsdom). The ipc
 * and app modules are mocked: the swarm state, the room state and the
 * verbs are set per test.
 *
 * The doubles are the account-gate.test ones (see that file's note for why
 * both the event-bus mock and Tauri's own test bridge are needed, and why
 * "Enter submits" is covered through the form's submit event). */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { RoomGate } from "../components/RoomGate";
import { api } from "../ipc";
import type { HumanRoomState, SwarmState } from "../types";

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
const notJoined: SwarmState = { status: "not_joined" };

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

/** Signed in, no room word saved: the room gate is closed. */
const roomUnset = room();
/** The one sentence under the gate's verb (ADR-019: the word is admission
 * material — strong, secret, and unrecoverable). */
const GATE_NOTE =
  "The word groups the machines of your account that type it. Remember it: it cannot be recovered.";
/** The word "studio" saved (Rust derives the id at once), the node
 * connecting. */
const roomSaved = room({
  room_set: true,
  room_id: "ab".repeat(32),
  joined: true,
  status: "connecting",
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
/** The word is saved but the chat node could not start on this machine (its
 * listen port is taken) — the shape the Rust side sends when the node fails
 * to spawn: not joined, the reason under it. A server without the chat hub
 * is never this — that is `roomUnavailable`, never a failure. */
const roomFailed = room({
  room_set: true,
  room_id: "ab".repeat(32),
  status: "failed",
  error: "listen: address in use",
});
/** ADR-019: the word is saved, but the account server has no chat hub. The
 * Rust side says so at once (joined, the room never reported, no node
 * started) and looks again ten minutes later. The room itself stands. */
const roomUnavailable = room({ ...roomSaved, status: "unavailable" });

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

const type = (label: string, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });
/** jsdom writes the autocomplete attribute but has no `autoComplete` property. */
const autocomplete = (label: string) => screen.getByLabelText(label).getAttribute("autocomplete");

describe("RoomGate (the card on its own)", () => {
  const card = (onJoin = vi.fn(async () => {}), state: HumanRoomState | null = roomUnset) => ({
    onJoin,
    view: render(<RoomGate state={state} onJoin={onJoin} />),
  });
  const verb = () => screen.getByRole("button", { name: "Enter the room" });
  const form = () => verb().closest("form")!;

  it("no room yet: the brand, a Join a room heading, one field, one primary verb, the one line", () => {
    card();
    expect(screen.getByRole("heading", { name: "DeepFlux" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Join a room" })).toBeTruthy();
    const field = screen.getByLabelText("Room word");
    expect(field).toHaveProperty("type", "text");
    expect(autocomplete("Room word")).toBe("off");
    expect(field.getAttribute("spellcheck")).toBe("false");
    // The word field has focus as soon as the card shows.
    expect(document.activeElement).toBe(field);
    expect(document.querySelectorAll(".gate-card input")).toHaveLength(1);
    expect(verb()).toHaveProperty("type", "submit");
    // Nothing else to press: no cancel, no second verb, no way around.
    expect(document.querySelectorAll(".gate-card button")).toHaveLength(1);
    // Blank: the verb waits for a word.
    expect(verb()).toHaveProperty("disabled", true);
    expect(screen.getByText(GATE_NOTE)).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("the card carries the one allowed sentence and no other paragraph — in the actions, as the note", () => {
    card();
    const paragraphs = [...document.querySelectorAll(".gate-card p")].map((p) => p.textContent);
    expect(paragraphs).toEqual([GATE_NOTE]);
    // Still the note under the verb, and the only paragraph there.
    const notes = document.querySelectorAll(".gate-actions p");
    expect(notes).toHaveLength(1);
    expect(notes[0].className).toBe("hint gate-note");
  });

  it("typing + Enter the room joins with the trimmed word, once", async () => {
    const { onJoin } = card();
    type("Room word", "  studio ");
    expect(verb()).toHaveProperty("disabled", false);
    fireEvent.click(verb());
    await waitFor(() => expect(onJoin).toHaveBeenCalledTimes(1));
    expect(onJoin).toHaveBeenCalledWith("studio");
  });

  it("submitting the form from the field (the Enter path) joins", async () => {
    const { onJoin } = card();
    type("Room word", "studio");
    // A real form with a submit button: Enter in a field submits it.
    expect(form()).not.toBeNull();
    fireEvent.submit(form());
    await waitFor(() => expect(onJoin).toHaveBeenCalledWith("studio"));
  });

  it("a blank word never reaches the join verb — disabled, and a stray submit does nothing", () => {
    const { onJoin } = card();
    type("Room word", "   ");
    expect(verb()).toHaveProperty("disabled", true);
    fireEvent.submit(form());
    expect(onJoin).not.toHaveBeenCalled();
  });

  it("an invalid-word rejection lands in the error line and clears on the next edit", async () => {
    // Tauri's invoke rejects with the Rust error string, not an Error.
    const onJoin = vi.fn(async () => {
      throw "enter a room word to join";
    });
    card(onJoin);
    type("Room word", "studio");
    fireEvent.click(verb());
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe("enter a room word to join"),
    );
    // The field is marked, the typed word is kept, and the verb is free again.
    expect(screen.getByLabelText("Room word").getAttribute("aria-invalid")).toBe("true");
    expect((screen.getByLabelText("Room word") as HTMLInputElement).value).toBe("studio");
    expect(verb()).toHaveProperty("disabled", false);
    type("Room word", "garage");
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByLabelText("Room word").getAttribute("aria-invalid")).toBeNull();
  });

  it("the rejection's message is shown as it is, also when it is an Error", async () => {
    const onJoin = vi.fn(async () => {
      throw new Error("settings: write refused");
    });
    card(onJoin);
    type("Room word", "studio");
    fireEvent.click(verb());
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe("settings: write refused"),
    );
  });

  it("entering: the verb is disabled and says so, the field is locked, a second press cannot restart the join", async () => {
    let finish: () => void = () => {};
    const onJoin = vi.fn(
      () =>
        new Promise<void>((resolve) => {
          finish = resolve;
        }),
    );
    card(onJoin);
    type("Room word", "studio");
    fireEvent.click(verb());
    const busy = screen.getByRole("button", { name: "Entering…" }) as HTMLButtonElement;
    expect(busy.disabled).toBe(true);
    expect(screen.getByLabelText("Room word")).toHaveProperty("disabled", true);
    expect(screen.queryByRole("alert")).toBeNull();
    fireEvent.submit(busy.closest("form")!);
    expect(onJoin).toHaveBeenCalledTimes(1);
    // Accepted: the verb stays busy until the state event opens the app —
    // a press in between would restart the join.
    await act(async () => {
      finish();
    });
    expect(screen.getByRole("button", { name: "Entering…" })).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("a rejection frees the verb for the next word", async () => {
    const onJoin = vi.fn().mockRejectedValueOnce("settings: write refused");
    card(onJoin);
    type("Room word", "studio");
    fireEvent.click(verb());
    await waitFor(() => expect(screen.getByRole("alert").textContent).toBe("settings: write refused"));
    expect(verb()).toHaveProperty("disabled", false);
    fireEvent.click(verb());
    expect(onJoin).toHaveBeenCalledTimes(2);
    expect(onJoin).toHaveBeenLastCalledWith("studio");
  });

  it("no state yet: the quiet card only says it is checking", () => {
    card(vi.fn(async () => {}), null);
    expect(screen.getByRole("status").textContent).toBe("Checking…");
    expect(screen.getByRole("heading", { name: "DeepFlux" })).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByLabelText("Room word")).toBeNull();
  });

  it("the first state turns the quiet card into the form, the field focused", () => {
    const onJoin = vi.fn(async () => {});
    const { view } = card(onJoin, null);
    view.rerender(<RoomGate state={roomUnset} onJoin={onJoin} />);
    expect(screen.getByRole("heading", { name: "Join a room" })).toBeTruthy();
    expect(screen.queryByText("Checking…")).toBeNull();
    expect(document.activeElement).toBe(screen.getByLabelText("Room word"));
  });
});

describe("App behind the room gate", () => {
  /** The rail: part of the app, so it exists only while the gate is open. */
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
  const roomHeading = () => screen.queryByRole("heading", { name: "Human chat" });
  const verb = () => screen.getByRole("button", { name: "Enter the room" });

  /** Signed in with no room word: the room card, once the state arrived. */
  const roomGateApp = async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomUnset);
    render(<App />);
    await screen.findByRole("heading", { name: "Join a room" });
  };

  /** Signed in, in a room: the app opens on the room's conversation. */
  const roomApp = async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
  };
  /** The conversation header's verb that opens the word modal over it. */
  const changeRoomVerb = () => screen.getByRole("button", { name: "Change room word…" });
  /** The word modal, open over the app. */
  const joinDialog = () => screen.getByRole("dialog", { name: "Join a human chat room" });
  const leaveVerb = () => screen.getByRole("button", { name: "Leave" });

  it("signed in with no room word: only the room card renders — no menu bar, no rail, no assistant", async () => {
    await roomGateApp();
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(screen.queryByText("Checking…")).toBeNull();
    expect(rail()).toBeNull();
    expect(screen.queryByRole("menubar", { name: "Application menu" })).toBeNull();
    expect(screen.queryByRole("button", { name: "File" })).toBeNull();
    // The app's own inputs (connect box, assistant) are not on the page.
    expect(screen.queryByLabelText("Connection code")).toBeNull();
    expect(screen.queryByLabelText("Message the assistant")).toBeNull();
    expect(screen.queryByLabelText("Room message")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    // The card's one verb is the only button on the page.
    expect(screen.getAllByRole("button")).toHaveLength(1);
  });

  it("signed out: the sign-in card comes first — the room card waits behind it", async () => {
    vi.mocked(api.swarmStatus).mockResolvedValue(notJoined);
    vi.mocked(api.roomsState).mockResolvedValue(roomUnset);
    render(<App />);
    await screen.findByRole("heading", { name: "Sign in" });
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
    expect(screen.queryByLabelText("Room word")).toBeNull();
  });

  it("typing + submit reaches api.roomsJoin(word) and nothing else", async () => {
    await roomGateApp();
    type("Room word", "  studio ");
    fireEvent.click(verb());
    await waitFor(() => expect(api.roomsJoin).toHaveBeenCalledWith("studio"));
    expect(api.roomsJoin).toHaveBeenCalledTimes(1);
    // The word goes to the one verb: no other room verb, no account verb.
    expect(api.roomsLeave).not.toHaveBeenCalled();
    expect(api.roomsSend).not.toHaveBeenCalled();
    expect(api.roomsRotate).not.toHaveBeenCalled();
    expect(api.accountLogin).not.toHaveBeenCalled();
    expect(api.accountSignup).not.toHaveBeenCalled();
    expect(api.accountLogout).not.toHaveBeenCalled();
  });

  it("a rejected join shows Rust's message on the card — the app is still not rendered", async () => {
    vi.mocked(api.roomsJoin).mockRejectedValue("enter a room word to join");
    await roomGateApp();
    type("Room word", "studio");
    fireEvent.click(verb());
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe("enter a room word to join"),
    );
    expect(rail()).toBeNull();
    expect(screen.getByRole("heading", { name: "Join a room" })).toBeTruthy();
  });

  it("once the word is saved the state event alone opens the app — on the room's conversation", async () => {
    await roomGateApp();
    await roomListenerArmed();
    type("Room word", "studio");
    fireEvent.click(verb());
    await waitFor(() => expect(api.roomsJoin).toHaveBeenCalledWith("studio"));
    expect(rail()).toBeNull();
    // Rust saved the word: its state event opens the gate.
    pushRoom(roomSaved);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
    // The room is the main view: its conversation is open, not a machine page.
    expect(roomHeading()).toBeTruthy();
    expect(screen.getByRole("button", { name: "Close human chat" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Pick a machine" })).toBeNull();
  });

  it("a saved word opens the app on the room at launch too (restored, no gate shown)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
    expect(roomHeading()).toBeTruthy();
    // The pane carries the room's epoch (the rail's card shows it too).
    const pane = document.querySelector(".human-conversation") as HTMLElement;
    expect(within(pane).getByText("epoch 1")).toBeTruthy();
  });

  it("Close hides the room for the machine page; the rail's Open room brings it back", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    fireEvent.click(screen.getByRole("button", { name: "Close human chat" }));
    expect(roomHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "Pick a machine" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Open room" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Open room" }));
    expect(roomHeading()).toBeTruthy();
  });

  it("picking a machine in the rail leaves the room for that machine's page", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    vi.mocked(api.pairingsList).mockResolvedValue([
      {
        code: "0123456789abcdef",
        created_ms: 1,
        pending_ack: false,
        role: "host",
        name: "MOMS-PC",
      },
    ]);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    // The rail row is the machine's name.
    fireEvent.click(screen.getByRole("button", { name: "MOMS-PC" }));
    expect(roomHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "MOMS-PC" })).toBeTruthy();
  });

  it("a room whose chat node failed to start keeps the app open: the room view says so — about this machine, not the server", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomUnset);
    render(<App />);
    await screen.findByRole("heading", { name: "Join a room" });
    await roomListenerArmed();
    pushRoom(roomFailed);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(roomHeading()).toBeTruthy();
    expect(screen.getByText("Room chat couldn't start on this machine.")).toBeTruthy();
    expect(screen.getByText("listen: address in use")).toBeTruthy();
    // Neither server sentence — the missing hub's, the slow room's — is a
    // failure's.
    expect(screen.queryByText(/not available on this server/i)).toBeNull();
  });

  it("a server without the chat hub keeps the app open: the room view says so at once", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomUnavailable);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    expect(screen.getByText("Room chat is not available on this server yet.")).toBeTruthy();
    expect(
      screen.getByText(
        "The app looks again on its own; your machines are still grouped by the word.",
      ),
    ).toBeTruthy();
    // Not the generic line of a room that is merely not ready.
    expect(screen.queryByText(/Room is unavailable…/)).toBeNull();
    // The machine is in its room either way: the header's verbs are there.
    expect(changeRoomVerb()).toBeTruthy();
    expect(leaveVerb()).toBeTruthy();
    expect(rail()).toBeTruthy();
  });

  it("when the word goes (Leave, once confirmed) the app closes back onto the room card, and a dialog open at the time stays closed", async () => {
    // jsdom has no layout: the Config dialog scrolls to its section on open.
    Element.prototype.scrollIntoView = vi.fn();
    try {
      vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
      render(<App />);
      await screen.findByRole("heading", { name: "Human chat" });
      await roomListenerArmed();
      fireEvent.click(screen.getByRole("button", { name: "Config" }));
      fireEvent.click(screen.getByRole("menuitem", { name: "Advanced…" }));
      expect(screen.getByRole("dialog", { name: "Configuration" })).toBeTruthy();
      // Leave asks first: the first press only raises the question.
      fireEvent.click(leaveVerb());
      expect(api.roomsLeave).not.toHaveBeenCalled();
      // The answer does it: Rust clears the word and says so.
      fireEvent.click(leaveVerb());
      expect(api.roomsLeave).toHaveBeenCalledTimes(1);
      pushRoom(roomUnset);
      await screen.findByRole("heading", { name: "Join a room" });
      expect(screen.queryByRole("dialog", { name: "Configuration" })).toBeNull();
      expect(rail()).toBeNull();
      // Typing a word opens the app again — on the room, with no dialog.
      type("Room word", "garage");
      fireEvent.click(verb());
      pushRoom({ ...roomSaved, room_id: "cd".repeat(32) });
      await waitFor(() => expect(rail()).toBeTruthy());
      expect(screen.queryByRole("dialog", { name: "Configuration" })).toBeNull();
      expect(roomHeading()).toBeTruthy();
    } finally {
      Reflect.deleteProperty(Element.prototype, "scrollIntoView");
    }
  });

  it("Leave asks first: the first press leaves nothing, and Stay keeps the room", async () => {
    await roomApp();
    fireEvent.click(leaveVerb());
    expect(api.roomsLeave).not.toHaveBeenCalled();
    expect(screen.getByRole("alertdialog", { name: "Leave the room" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Stay" }));
    expect(api.roomsLeave).not.toHaveBeenCalled();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    // The app is still here, in its room — on the conversation.
    expect(roomHeading()).toBeTruthy();
    expect(changeRoomVerb()).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
  });

  it("in a room already: Change room word… opens the word modal over the conversation — and being in a room does not close it", async () => {
    await roomApp();
    await roomListenerArmed();
    fireEvent.click(changeRoomVerb());
    expect(within(joinDialog()).getByRole("heading", { name: "Join a room" })).toBeTruthy();
    expect(roomHeading()).toBeTruthy();
    // The machine is in a room the whole time, and room states keep
    // arriving: none of that closes the modal — only a submit or Cancel.
    pushRoom(roomJoined);
    await act(async () => {
      await Promise.resolve();
    });
    expect(joinDialog()).toBeTruthy();
    expect(api.roomsJoin).not.toHaveBeenCalled();
    fireEvent.click(within(joinDialog()).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(roomHeading()).toBeTruthy();
    expect(api.roomsJoin).not.toHaveBeenCalled();
  });

  it("typing another word moves the machine: the join verb gets it, the modal closes, the conversation is still there", async () => {
    await roomApp();
    fireEvent.click(changeRoomVerb());
    type("Room word", "  garage ");
    fireEvent.click(within(joinDialog()).getByRole("button", { name: "Join room" }));
    await waitFor(() => expect(api.roomsJoin).toHaveBeenCalledWith("garage"));
    await waitFor(() => expect(api.roomsJoin).toHaveBeenCalledTimes(1));
    // The command's own promise closed the modal; the room view stays open.
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(roomHeading()).toBeTruthy();
    expect(screen.getByRole("button", { name: "Close human chat" })).toBeTruthy();
    expect(rail()).toBeTruthy();
    // A move is not a leave: the word is replaced, nothing is cleared.
    expect(api.roomsLeave).not.toHaveBeenCalled();
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
  });

  it("a rejected join keeps the modal open with its reason — the machine stays in its room", async () => {
    vi.mocked(api.roomsJoin).mockRejectedValue("settings: write refused");
    await roomApp();
    fireEvent.click(changeRoomVerb());
    type("Room word", "garage");
    fireEvent.click(within(joinDialog()).getByRole("button", { name: "Join room" }));
    // Asked of the modal alone: the doubles' rejecting hooks also put the
    // app's own error banner on the page.
    await waitFor(() =>
      expect(within(joinDialog()).getByRole("alert").textContent).toBe("settings: write refused"),
    );
    // Still up, the conversation behind it, and no gate: nothing moved.
    expect(within(joinDialog()).getByRole("heading", { name: "Join a room" })).toBeTruthy();
    expect(roomHeading()).toBeTruthy();
    expect(rail()).toBeTruthy();
    // Cancel is the way out; the room is as it was.
    fireEvent.click(within(joinDialog()).getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("dialog")).toBeNull();
    expect(roomHeading()).toBeTruthy();
    expect(api.roomsLeave).not.toHaveBeenCalled();
  });

  it("after the room was closed, the next time the app opens it opens on the room again", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(roomJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Human chat" });
    fireEvent.click(screen.getByRole("button", { name: "Close human chat" }));
    expect(roomHeading()).toBeNull();
    // Sign out (the state event), then sign in again: the app opens on the room.
    await swarmListenerArmed();
    pushSwarm(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    pushSwarm(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(roomHeading()).toBeTruthy();
  });

  it("the bridge present with no room state yet (signed in): the window only says Checking…", async () => {
    vi.mocked(api.roomsState).mockImplementation(() => new Promise<HumanRoomState>(() => {}));
    render(<App />);
    // The sign-in state arrives (signed in): the room state never does.
    await swarmListenerArmed();
    expect(screen.getByRole("status").textContent).toBe("Checking…");
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(rail()).toBeNull();
    expect(screen.queryByRole("menubar")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByLabelText("Room word")).toBeNull();
  });

  it("with no bridge and no state the app renders (jsdom) — the first paint, as before", () => {
    // No bridge object at all: nothing will ever answer, so no state ever
    // arrives. The first paint is the app — not a gate card, and on the
    // machine page, since no room is known.
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    vi.mocked(api.swarmStatus).mockRejectedValue(new Error("no bridge"));
    const view = render(<App />);
    expect(rail()).toBeTruthy();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Join a room" })).toBeNull();
    expect(screen.queryByText("Checking…")).toBeNull();
    expect(roomHeading()).toBeNull();
    expect(screen.getByRole("heading", { name: "Pick a machine" })).toBeTruthy();
    // The app's hooks keep settling after unmount, and useEngine's late
    // listeners need the bridge object (the account-gate.test note) — put
    // it back now that the first paint is on record.
    view.unmount();
    installBridge();
  });
});
