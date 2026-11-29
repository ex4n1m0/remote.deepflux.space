/** Account-membership component, hook, and bridge tests (ADR-013 / ADR-019,
 * jsdom + testing-library): the Config → Advanced section (status line,
 * Sign out, dashboard link), the useSwarm hook (verb forwarding, the state
 * push, the post-listen status re-fetch, the bridge-less fallback), and
 * the account commands as they cross the Tauri bridge. The sign-in card
 * itself, the App-level gate, and Sign out from the open app are covered
 * by account-gate.test.tsx. (The pairing-code join modal, its hook, and
 * the identity-reset UI went with ADR-019.) Components receive state via
 * props and report via callbacks; the ipc module is mocked. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, renderHook, screen, waitFor } from "@testing-library/react";
import { listen } from "@tauri-apps/api/event";
import { invoke } from "@tauri-apps/api/core";
import { SwarmSection } from "../components/ConfigDialog";
import { useSwarm } from "../hooks/useSwarm";
import { SWARM_DASHBOARD_URL } from "../state/swarm";
import { api } from "../ipc";
import type { Mock } from "vitest";
import type { SwarmState } from "../types";

vi.mock("../ipc", () => ({
  api: {
    swarmStatus: vi.fn(),
    accountLogin: vi.fn(),
    accountSignup: vi.fn(),
    accountLogout: vi.fn(),
    pairingsList: vi.fn(async () => []),
  },
  EVENT: {},
  ASSISTANT_EVENT: "assistant://log",
  CHAT_EVENT: "engine://chat",
  UPDATE_EVENT: "update://state",
  SWARM_EVENT: "swarm://state",
}));

// useSwarm lazily imports the event module; stub it so the listener
// installs and the post-listen re-fetch runs in jsdom.
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

// The REAL ipc module is loaded for the bridge test below (importActual);
// its only Tauri import is `invoke`.
vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
}));

const joined: SwarmState = {
  status: "joined",
  installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2",
  session_expires_at_ms: Date.now() + 12 * 60 * 60 * 1000,
  account: { email: "someone@example.com", display_name: "Someone" },
};

afterEach(cleanup);

describe("SwarmSection (Config → Advanced)", () => {
  it("joined: the status line names the account, Sign out fires, no join verb", () => {
    const onSignOut = vi.fn();
    render(<SwarmSection state={joined} onSignOut={onSignOut} />);
    expect(screen.getByText("Signed in as someone@example.com")).toBeTruthy();
    // The session renews itself, so no date is shown; Sign out says what it does.
    expect(screen.queryByText(/Session valid until/i)).toBeNull();
    expect(screen.getByRole("button", { name: "Sign out" }).getAttribute("title")).toContain(
      "forgets the machines paired through it",
    );
    expect(screen.queryByRole("button", { name: /Link this machine to an account/i })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    expect(onSignOut).toHaveBeenCalledTimes(1);
  });

  it("a pairing-code session (no account) keeps the installation text and still signs out", () => {
    render(<SwarmSection state={{ ...joined, account: null }} onSignOut={() => {}} />);
    expect(screen.getByText(/Linked to an account as 9ZkdqFPe/i)).toBeTruthy();
    expect(screen.getByRole("button", { name: "Sign out" })).toBeTruthy();
  });

  it("keeps the dashboard link (MenuBar precedent: default browser)", () => {
    const open = vi.spyOn(window, "open").mockReturnValue(null);
    render(<SwarmSection state={joined} onSignOut={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: /Open the dashboard/i }));
    expect(open).toHaveBeenCalledWith(SWARM_DASHBOARD_URL, "_blank", "noopener");
    open.mockRestore();
  });

  it("not joined or not known yet: the status line only — nothing to sign out of", () => {
    const { rerender } = render(
      <SwarmSection state={{ status: "not_joined" }} onSignOut={() => {}} />,
    );
    expect(screen.getByText(/Not linked to an account/i)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
    rerender(<SwarmSection state={null} onSignOut={() => {}} />);
    expect(screen.getByText(/Checking this machine's account link/i)).toBeTruthy();
    expect(screen.queryByRole("button", { name: "Sign out" })).toBeNull();
  });

  it("needs_rejoin: the reason surfaces verbatim", () => {
    render(
      <SwarmSection
        state={{ status: "needs_rejoin", reason: "removed on the website" }}
        onSignOut={() => {}}
      />,
    );
    expect(screen.getByText(/removed on the website/i)).toBeTruthy();
  });

  it("failed: the reason surfaces verbatim", () => {
    render(
      <SwarmSection
        state={{ status: "failed", reason: "swarm enroll: HTTP 502" }}
        onSignOut={() => {}}
      />,
    );
    expect(screen.getByText(/swarm enroll: HTTP 502/i)).toBeTruthy();
  });
});

describe("useSwarm", () => {
  beforeEach(() => {
    // No bridge unless a test provides one: every pull rejects, so the
    // state stays null. The listener mock keeps its registrations across
    // tests otherwise, and a stale one belongs to an unmounted hook.
    vi.mocked(api.swarmStatus).mockReset().mockRejectedValue(new Error("no bridge"));
    vi.mocked(api.accountLogin).mockReset().mockResolvedValue(undefined);
    vi.mocked(api.accountSignup).mockReset().mockResolvedValue(undefined);
    vi.mocked(api.accountLogout).mockReset().mockResolvedValue(undefined);
    vi.mocked(listen).mockClear();
  });

  it("re-fetches swarm_status once after the listener installs", async () => {
    // The Rust side emitted Joined during the dynamic-import window —
    // the first pull (pre-listener) missed it, the re-pull must not.
    (api.swarmStatus as Mock)
      .mockResolvedValueOnce({ status: "not_joined" })
      .mockResolvedValueOnce(joined);
    const { result } = renderHook(() => useSwarm());
    await waitFor(() => expect(result.current.state?.status).toBe("joined"));
    expect(api.swarmStatus).toHaveBeenCalledTimes(2);
  });

  it("survives a bridge-less environment without state (jsdom fallback)", async () => {
    const { result } = renderHook(() => useSwarm());
    // Give the async effect its ticks; state stays null, nothing throws.
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.state).toBeNull();
  });

  it("mirrors swarm://state pushes", async () => {
    (api.swarmStatus as Mock).mockResolvedValue({ status: "not_joined" });
    const { result } = renderHook(() => useSwarm());
    // Wait for the listener the hook installs (after its first pull).
    await waitFor(() => expect(listen).toHaveBeenCalledWith("swarm://state", expect.any(Function)));
    const handler = vi.mocked(listen).mock.calls.find(([name]) => name === "swarm://state")?.[1] as (
      event: { payload: SwarmState },
    ) => void;
    act(() => handler({ payload: joined }));
    expect(result.current.state).toEqual(joined);
  });

  it("signIn forwards to account_login — no move unless it is the answer", async () => {
    const { result } = renderHook(() => useSwarm());
    await act(async () => {
      await result.current.signIn("someone@example.com", "secret");
    });
    expect(api.accountLogin).toHaveBeenCalledWith("someone@example.com", "secret", false);
    await act(async () => {
      await result.current.signIn("someone@example.com", "secret", true);
    });
    expect(api.accountLogin).toHaveBeenLastCalledWith("someone@example.com", "secret", true);
    expect(api.accountSignup).not.toHaveBeenCalled();
  });

  it("signUp forwards to account_signup", async () => {
    const { result } = renderHook(() => useSwarm());
    await act(async () => {
      await result.current.signUp("someone@example.com", "secret", "Someone");
    });
    expect(api.accountSignup).toHaveBeenCalledWith("someone@example.com", "secret", "Someone");
    expect(api.accountLogin).not.toHaveBeenCalled();
  });

  it("an invalid-field rejection reaches the caller (the sign-in card shows it)", async () => {
    vi.mocked(api.accountLogin).mockImplementationOnce(async () => {
      throw "Enter the account's email address.";
    });
    const { result } = renderHook(() => useSwarm());
    await expect(result.current.signIn("", "x")).rejects.toBe("Enter the account's email address.");
  });

  it("signOut forwards to account_logout and survives its rejection", async () => {
    const { result } = renderHook(() => useSwarm());
    act(() => result.current.signOut());
    expect(api.accountLogout).toHaveBeenCalledTimes(1);
    vi.mocked(api.accountLogout).mockRejectedValueOnce(new Error("ipc down"));
    act(() => result.current.signOut());
    // Rejected and swallowed: no unhandled rejection, nothing to show.
    await act(async () => {
      await Promise.resolve();
    });
    expect(api.accountLogout).toHaveBeenCalledTimes(2);
  });
});

describe("the account commands on the Tauri bridge", () => {
  it("go under their Rust names, with camelCase argument keys", async () => {
    // Tauri derives an argument's key from the Rust parameter name in
    // camelCase (`move_other` → `moveOther`), so the keys are part of the
    // contract with the Rust side; the command bodies are Rust's.
    const { api: real } = await vi.importActual<typeof import("../ipc")>("../ipc");
    await real.accountLogin("someone@example.com", "secret", true);
    expect(invoke).toHaveBeenLastCalledWith("account_login", {
      email: "someone@example.com",
      password: "secret",
      moveOther: true,
    });
    await real.accountSignup("someone@example.com", "secret", "Someone");
    expect(invoke).toHaveBeenLastCalledWith("account_signup", {
      email: "someone@example.com",
      password: "secret",
      displayName: "Someone",
    });
    await real.accountLogout();
    expect(invoke).toHaveBeenLastCalledWith("account_logout");
  });

  it("sign in without a move still states the answer (false, not absent)", async () => {
    const { api: real } = await vi.importActual<typeof import("../ipc")>("../ipc");
    await real.accountLogin("someone@example.com", "secret", false);
    expect(invoke).toHaveBeenLastCalledWith("account_login", {
      email: "someone@example.com",
      password: "secret",
      moveOther: false,
    });
  });
});
