/** The account sign-in gate (ADR-019, jsdom + testing-library): the card
 * on its own (sign in, create account, the confirm_move prompt, the
 * problem line, the busy state), and the App-level gate — signed out, the
 * app is not rendered at all; with no bridge the app renders as before
 * (jsdom); the bridge present with no state yet shows "Checking…"; Sign
 * out from the open app brings the card back. The ipc and app modules are
 * mocked: the swarm state and the account verbs are set per test.
 *
 * Two doubles stand in for the Tauri event bridge. `@tauri-apps/api/event`
 * is mocked with a controllable bus — every listener the hooks install
 * lands there, the lazily imported ones included (the notice line's and
 * useSwarm's: no two of those imports are ever in flight at once, so
 * vitest hands each the mock). Each test also puts Tauri's own test bridge
 * on `window` (`mockIPC`, events on — all the real `listen` would need,
 * should a lazy import ever miss the mock). That object is also what App
 * takes for "the bridge is present", so a settled mount always reads as
 * bridge present; the no-bridge case is asserted on the first paint only.
 *
 * jsdom does not perform a form's implicit submission on Enter (probed),
 * so "Enter submits" is covered through the form's submit event — the
 * same handler the browser's Enter path fires.
 *
 * ADR-020: there is no room gate any more — a room is the account's own —
 * so the sign-in state alone opens the app; the tests here that need the
 * open app give the machine its account's room (`inRoom`). The chat view's
 * own tests are in account-chat.test.tsx. */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { AccountGate } from "../components/AccountGate";
import { api } from "../ipc";
import type { HumanRoomState, SwarmState } from "../types";

// A controllable event bus (the human-rooms.test doctrine): every listener
// the hooks install lands here, so a test can push a swarm://state the way
// the Rust side does.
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
    // empty state. The swarm state and the account verbs are set per test.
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

const notJoined: SwarmState = { status: "not_joined" };
const joined: SwarmState = {
  status: "joined",
  installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2",
  session_expires_at_ms: Date.now() + 12 * 60 * 60 * 1000,
  account: { user_name: "someone", display_name: "Someone" },
};
const otherAccount: SwarmState = { status: "confirm_move", owner: "a***@example.com" };

/** ADR-020: the machine's account has its room — as the Rust side reports
 * it from the sign-in on (no gate any more: the sign-in state alone
 * decides here). */
const roomSet: HumanRoomState = {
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
};
const inRoom = () => vi.mocked(api.roomsState).mockResolvedValue(roomSet);

/** Tauri's test bridge: `window.__TAURI_INTERNALS__` with the event plugin
 * answered in-page (see the file note for why both doubles are needed). */
const installBridge = () => mockIPC(() => null, { shouldMockEvents: true });

beforeEach(() => {
  vi.mocked(api.swarmStatus).mockReset();
  vi.mocked(api.accountLogin).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountSignup).mockReset().mockResolvedValue(undefined);
  vi.mocked(api.accountLogout).mockReset().mockResolvedValue(undefined);
  // 0.21.0: each test counts the reset a sign-out is followed by.
  vi.mocked(api.agentReset).mockReset().mockResolvedValue(undefined);
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});

const type = (label: string, value: string) =>
  fireEvent.change(screen.getByLabelText(label), { target: { value } });
const value = (label: string) => (screen.getByLabelText(label) as HTMLInputElement).value;
/** jsdom writes the autocomplete attribute but has no `autoComplete` property. */
const autocomplete = (label: string) => screen.getByLabelText(label).getAttribute("autocomplete");

describe("AccountGate (the card on its own)", () => {
  const verbs = () => ({ onSignIn: vi.fn(async () => {}), onSignUp: vi.fn(async () => {}) });
  const card = (state: SwarmState | null, v = verbs()) => ({
    ...v,
    view: render(<AccountGate state={state} onSignIn={v.onSignIn} onSignUp={v.onSignUp} />),
  });

  it("signed out: the brand, a Sign in heading, user name + password, one primary verb, the create switch", () => {
    card(notJoined);
    expect(screen.getByRole("heading", { name: "Deeparzak" })).toBeTruthy();
    expect(screen.getByRole("heading", { name: "Sign in" })).toBeTruthy();
    const userName = screen.getByLabelText("User name");
    const password = screen.getByLabelText("Password");
    expect(userName).toHaveProperty("type", "text");
    expect(autocomplete("User name")).toBe("username");
    expect(password).toHaveProperty("type", "password");
    expect(autocomplete("Password")).toBe("current-password");
    // The user name field has focus as soon as the card shows.
    expect(document.activeElement).toBe(userName);
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Create account" })).toBeTruthy();
    expect(screen.queryByLabelText("Name")).toBeNull();
    expect(screen.queryByRole("alert")).toBeNull();
    // Nothing to explain: the card carries no paragraph.
    expect(document.querySelectorAll(".gate-card p")).toHaveLength(0);
  });

  it("typing + Sign in submits the user name and the password (no move)", async () => {
    const { onSignIn, onSignUp } = card(notJoined);
    type("User name", "someone");
    type("Password", "secret");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() =>
      expect(onSignIn).toHaveBeenCalledWith("someone", "secret", false),
    );
    expect(onSignUp).not.toHaveBeenCalled();
  });

  it("submitting the form from a field (the Enter path) signs in", async () => {
    const { onSignIn } = card(notJoined);
    type("User name", "  someone ");
    type("Password", "secret");
    // A real form with a submit button: Enter in a field submits it.
    const button = screen.getByRole("button", { name: "Sign in" }) as HTMLButtonElement;
    const form = button.closest("form");
    expect(button.type).toBe("submit");
    expect(form).not.toBeNull();
    fireEvent.submit(form!);
    await waitFor(() =>
      // The user name is trimmed; the password is not touched.
      expect(onSignIn).toHaveBeenCalledWith("someone", "secret", false),
    );
  });

  it("Create account switches the card to creation mode, and its verb signs up", async () => {
    const { onSignIn, onSignUp } = card(notJoined);
    type("User name", "someone");
    type("Password", "secret-secret");
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    expect(screen.getByRole("heading", { name: "Create account" })).toBeTruthy();
    expect(screen.getByLabelText("Name")).toBeTruthy();
    // The typed user name and password carry over; a new account gets the
    // browser's "new password" hint.
    expect(value("User name")).toBe("someone");
    expect(value("Password")).toBe("secret-secret");
    expect(autocomplete("Password")).toBe("new-password");
    expect(screen.getByRole("button", { name: "Create account and sign in" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Sign in instead" })).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull();
    type("Name", " Someone ");
    fireEvent.click(screen.getByRole("button", { name: "Create account and sign in" }));
    await waitFor(() =>
      expect(onSignUp).toHaveBeenCalledWith("someone", "secret-secret", "Someone"),
    );
    expect(onSignIn).not.toHaveBeenCalled();
  });

  it("Create account says the server's password rule under the field; sign-in says nothing about a rule", () => {
    card(notJoined);
    expect(document.getElementById("gate-password-rule")).toBeNull();
    expect(screen.getByLabelText("Password").getAttribute("aria-describedby")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    expect(document.getElementById("gate-password-rule")?.textContent).toBe(
      "At least 12 characters, and not your user name — three or four unrelated words, or a long random one.",
    );
    // The rule is the field's description, never part of its name.
    expect(screen.getByLabelText("Password").getAttribute("aria-describedby")).toBe("gate-password-rule");
    fireEvent.click(screen.getByRole("button", { name: "Sign in instead" }));
    expect(document.getElementById("gate-password-rule")).toBeNull();
  });

  it("Sign in instead returns to the sign-in form", () => {
    card(notJoined);
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    fireEvent.click(screen.getByRole("button", { name: "Sign in instead" }));
    expect(screen.getByRole("heading", { name: "Sign in" })).toBeTruthy();
    expect(screen.queryByLabelText("Name")).toBeNull();
    expect(autocomplete("Password")).toBe("current-password");
    expect(screen.getByRole("button", { name: "Create account" })).toBeTruthy();
  });

  it("confirm_move: names the other account, and Move it to <user name> signs in with the move answer", async () => {
    const { onSignIn, view, onSignUp } = card(notJoined);
    type("User name", "someone");
    type("Password", "secret");
    view.rerender(<AccountGate state={otherAccount} onSignIn={onSignIn} onSignUp={onSignUp} />);
    expect(
      screen.getByText("This computer is in the account", { exact: false }).textContent,
    ).toBe("This computer is in the account a***@example.com.");
    // The form is away while the prompt is up; the verb names the target.
    expect(screen.queryByLabelText("Password")).toBeNull();
    expect(screen.queryByRole("button", { name: "Sign in" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Move it to someone" }));
    await waitFor(() =>
      expect(onSignIn).toHaveBeenCalledWith("someone", "secret", true),
    );
  });

  it("confirm_move: Cancel returns to the form with the password cleared and nothing sent", () => {
    const { onSignIn, view, onSignUp } = card(notJoined);
    type("User name", "someone");
    type("Password", "secret");
    view.rerender(<AccountGate state={otherAccount} onSignIn={onSignIn} onSignUp={onSignUp} />);
    // A stray Enter lands on Cancel, never on the move.
    expect(document.activeElement).toBe(screen.getByRole("button", { name: "Cancel" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.getByRole("heading", { name: "Sign in" })).toBeTruthy();
    expect(value("User name")).toBe("someone");
    expect(value("Password")).toBe("");
    expect(screen.queryByRole("button", { name: /Move it to/ })).toBeNull();
    expect(onSignIn).not.toHaveBeenCalled();
  });

  it("a cancelled prompt returns when the tracker asks again", () => {
    const { onSignIn, view, onSignUp } = card(notJoined);
    type("User name", "someone");
    type("Password", "secret");
    view.rerender(<AccountGate state={otherAccount} onSignIn={onSignIn} onSignUp={onSignUp} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(screen.queryByRole("button", { name: /Move it to/ })).toBeNull();
    // The user tries the same account again: signing in → asked once more.
    type("Password", "secret");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    view.rerender(<AccountGate state={{ status: "signing_in" }} onSignIn={onSignIn} onSignUp={onSignUp} />);
    view.rerender(<AccountGate state={otherAccount} onSignIn={onSignIn} onSignUp={onSignUp} />);
    expect(screen.getByRole("button", { name: "Move it to someone" })).toBeTruthy();
  });

  it("a failed attempt shows its reason as the error line", () => {
    card({ status: "failed", reason: "Wrong user name or password." });
    expect(screen.getByRole("alert").textContent).toBe("Wrong user name or password.");
    expect(screen.getByRole("button", { name: "Sign in" })).toBeTruthy();
  });

  it("a session that ran out says why the card is back", () => {
    card({ status: "needs_rejoin", reason: "This machine was removed from the account." });
    expect(screen.getByRole("alert").textContent).toBe(
      "This machine was removed from the account.",
    );
  });

  it("an invalid-field rejection lands in the same error line and clears on the next edit", async () => {
    const onSignIn = vi.fn(async () => {
      throw "Enter a user name of 3 to 32 characters: letters, digits, . _ -";
    });
    card(notJoined, { onSignIn, onSignUp: vi.fn(async () => {}) });
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() =>
      expect(screen.getByRole("alert").textContent).toBe("Enter a user name of 3 to 32 characters: letters, digits, . _ -"),
    );
    type("User name", "s");
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("signing in: the verb is disabled and says so, the fields are locked", () => {
    card({ status: "signing_in" });
    const button = screen.getByRole("button", { name: "Signing in…" }) as HTMLButtonElement;
    expect(button.disabled).toBe(true);
    expect(screen.getByLabelText("User name")).toHaveProperty("disabled", true);
    expect(screen.getByLabelText("Password")).toHaveProperty("disabled", true);
    expect(screen.queryByRole("alert")).toBeNull();
  });

  it("no state yet: the quiet card only says it is checking", () => {
    card(null);
    expect(screen.getByRole("status").textContent).toBe("Checking…");
    expect(screen.getByRole("heading", { name: "Deeparzak" })).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByLabelText("User name")).toBeNull();
  });
});

describe("App behind the gate", () => {
  /** The rail: part of the app, so it exists only while the gate is open. */
  const rail = () => screen.queryByRole("navigation", { name: "Machines" });
  /** useSwarm's listener is armed once its post-listen re-pull ran. */
  const listenerArmed = () => waitFor(() => expect(api.swarmStatus).toHaveBeenCalledTimes(2));
  const pushState = (state: SwarmState) => {
    act(() => emit("swarm://state", state));
  };
  /** Signed out from the first state on: the card, once it has arrived. */
  const signedOutApp = async () => {
    vi.mocked(api.swarmStatus).mockResolvedValue(notJoined);
    render(<App />);
    await screen.findByRole("heading", { name: "Sign in" });
  };

  it("signed out: only the sign-in card renders — no menu bar, no rail, no agent", async () => {
    await signedOutApp();
    expect(rail()).toBeNull();
    expect(screen.queryByRole("menubar", { name: "Application menu" })).toBeNull();
    expect(screen.queryByRole("button", { name: "File" })).toBeNull();
    // The app's own input (the agent) is not on the page.
    expect(screen.queryByLabelText("Message the agent")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("typing + submit reaches api.accountLogin(userName, password, false)", async () => {
    await signedOutApp();
    type("User name", "someone");
    type("Password", "secret");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() =>
      expect(api.accountLogin).toHaveBeenCalledWith("someone", "secret", false),
    );
    expect(api.accountSignup).not.toHaveBeenCalled();
  });

  it("the create-account path reaches api.accountSignup(userName, password, name)", async () => {
    await signedOutApp();
    fireEvent.click(screen.getByRole("button", { name: "Create account" }));
    type("Name", "Someone");
    type("User name", "someone");
    type("Password", "secret-secret");
    fireEvent.click(screen.getByRole("button", { name: "Create account and sign in" }));
    await waitFor(() =>
      expect(api.accountSignup).toHaveBeenCalledWith(
        "someone",
        "secret-secret",
        "Someone",
      ),
    );
    expect(api.accountLogin).not.toHaveBeenCalled();
  });

  it("confirm_move over the state event: the owner shows, Move signs in with the move answer", async () => {
    await signedOutApp();
    await listenerArmed();
    type("User name", "someone");
    type("Password", "secret");
    fireEvent.click(screen.getByRole("button", { name: "Sign in" }));
    await waitFor(() => expect(api.accountLogin).toHaveBeenCalledTimes(1));
    pushState({ status: "signing_in" });
    expect(
      (screen.getByRole("button", { name: "Signing in…" }) as HTMLButtonElement).disabled,
    ).toBe(true);
    pushState(otherAccount);
    expect(screen.getByText("a***@example.com")).toBeTruthy();
    expect(rail()).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Move it to someone" }));
    expect(api.accountLogin).toHaveBeenLastCalledWith("someone", "secret", true);
  });

  it("a failed attempt shows its reason on the card — there is no app banner any more", async () => {
    await signedOutApp();
    await listenerArmed();
    pushState({ status: "failed", reason: "Wrong user name or password." });
    expect(screen.getByRole("alert").textContent).toBe("Wrong user name or password.");
    expect(screen.queryByText("Couldn't link this machine to its account")).toBeNull();
    expect(rail()).toBeNull();
  });

  it("the state event alone opens the app once the sign-in succeeded", async () => {
    // ADR-020: the app needs only the sign-in — the account's room is the
    // machine's from then on.
    inRoom();
    await signedOutApp();
    await listenerArmed();
    pushState({ status: "signing_in" });
    pushState(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
  });

  it("with no bridge and no state the app renders (jsdom) — the first paint", () => {
    // No bridge object at all: nothing will ever answer, so no state ever
    // arrives. The first paint is the app, not a gate card.
    Reflect.deleteProperty(window, "__TAURI_INTERNALS__");
    vi.mocked(api.swarmStatus).mockRejectedValue(new Error("no bridge"));
    const view = render(<App />);
    expect(rail()).toBeTruthy();
    expect(screen.getByRole("menubar", { name: "Application menu" })).toBeTruthy();
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    expect(screen.queryByText("Checking…")).toBeNull();
    // The app's hooks keep settling after unmount, and their late
    // listeners need the bridge object (file note) — put it back now that
    // the first paint is on record.
    view.unmount();
    installBridge();
  });

  it("the bridge present with no state yet: the window only says Checking…", () => {
    vi.mocked(api.swarmStatus).mockImplementation(() => new Promise<SwarmState>(() => {}));
    render(<App />);
    expect(screen.getByRole("status").textContent).toBe("Checking…");
    expect(rail()).toBeNull();
    expect(screen.queryByRole("menubar")).toBeNull();
    expect(screen.queryByRole("button")).toBeNull();
  });

  it("Sign out from the open app calls account_logout; the card returns, and the Config dialog stays closed", async () => {
    vi.mocked(api.swarmStatus).mockResolvedValue(joined);
    // ADR-020: the account's room, as the Rust side reports it once signed in.
    inRoom();
    render(<App />);
    await waitFor(() => expect(rail()).toBeTruthy());
    await listenerArmed();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    // 2026-12-20: one Settings dialog — the account block sits in it.
    fireEvent.click(screen.getByRole("menuitem", { name: "Settings…" }));
    expect(screen.getByText("Signed in as someone")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(api.accountLogout).toHaveBeenCalledTimes(1);
    // Rust answers with the state event: the card replaces the app.
    pushState(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    expect(screen.queryByRole("dialog", { name: "Configuration" })).toBeNull();
    // The next sign-in opens a clean app — the dialog was closed with it.
    pushState(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByRole("dialog", { name: "Configuration" })).toBeNull();
    expect(screen.queryByRole("heading", { name: "Sign in" })).toBeNull();
    // …and, 0.21.0, an empty Arzak conversation: the sign-out was followed
    // by its reset — once, when the card came back.
    expect(api.agentReset).toHaveBeenCalledTimes(1);
  });

  /** The open app with a conversation in Arzak's pane — the last user's. */
  const openWithTalk = async () => {
    vi.mocked(api.swarmStatus).mockResolvedValue(joined);
    inRoom();
    render(<App />);
    await waitFor(() => expect(rail()).toBeTruthy());
    await listenerArmed();
    act(() => emit("assistant://message", { role: "user", content: "the last user's words" }));
    await screen.findByText("the last user's words");
  };

  it("Config → \"Sign out ‹user name›\" signs out with no confirmation — the same logout — and the conversation goes with the account (0.21.0, the owner)", async () => {
    await openWithTalk();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    // It names who is signed in, under a line of its own, last.
    const menu = screen.getByRole("menu");
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual([
      "Settings…",
      "Sign out someone",
    ]);
    expect(within(menu).getAllByRole("separator")).toHaveLength(2);
    // Nothing asks: the press itself is the whole of it.
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Sign out someone" }));
    expect(api.accountLogout).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
    // The sign-out is Rust's to confirm: nothing is reset while the app is
    // still open…
    expect(api.agentReset).not.toHaveBeenCalled();
    expect(screen.getByText("the last user's words")).toBeTruthy();
    // …and when it is — the card comes back — the conversation goes with
    // the account, so the next user starts empty.
    pushState(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    await waitFor(() => expect(api.agentReset).toHaveBeenCalledTimes(1));
    pushState(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByText("the last user's words")).toBeNull();
    expect(document.querySelector(".assistant-log")?.textContent).toBe("");
  });

  it("a sign-out Rust made on its own empties the conversation too — the card is back, whoever signs in next", async () => {
    await openWithTalk();
    pushState({ status: "needs_rejoin", reason: "This machine was removed from the account." });
    await screen.findByRole("heading", { name: "Sign in" });
    await waitFor(() => expect(api.agentReset).toHaveBeenCalledTimes(1));
    expect(api.accountLogout).not.toHaveBeenCalled();
    pushState(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    expect(screen.queryByText("the last user's words")).toBeNull();
  });

  /** The open app with a conversation in Arzak's pane AND its question
   *  card up — the last user left Arzak waiting for an answer. */
  const openWithQuestion = async () => {
    await openWithTalk();
    act(() =>
      emit("assistant://confirm", {
        id: 7,
        question: "Delete the old backup folder?",
        detail: "It holds 12 GB and nothing uses it",
      }),
    );
    const card = await screen.findByRole("alertdialog", { name: "Delete the old backup folder?" });
    expect(card.textContent).toContain("It holds 12 GB and nothing uses it");
  };

  it("the last user's question goes with their conversation: after a sign-out the next user has no card to answer (0.21.0)", async () => {
    await openWithQuestion();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Sign out someone" }));
    pushState(notJoined);
    await screen.findByRole("heading", { name: "Sign in" });
    await waitFor(() => expect(api.agentReset).toHaveBeenCalledTimes(1));
    pushState(joined);
    await waitFor(() => expect(rail()).toBeTruthy());
    // Neither the question nor its detail is left for whoever signs in next.
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByText(/Delete the old backup folder/)).toBeNull();
    expect(screen.queryByText(/It holds 12 GB/)).toBeNull();
  });

  it("Clear in Arzak's pane takes the question card with the conversation — its Yes/No answer nothing afterwards (0.21.0)", async () => {
    await openWithQuestion();
    fireEvent.click(
      within(document.querySelector(".assistant-head") as HTMLElement).getByRole("button", { name: "Clear" }),
    );
    await waitFor(() => expect(screen.queryByRole("alertdialog")).toBeNull());
    expect(screen.queryByText(/It holds 12 GB/)).toBeNull();
    expect(screen.queryByText("the last user's words")).toBeNull();
    expect(api.accountLogout).not.toHaveBeenCalled();
  });
});
