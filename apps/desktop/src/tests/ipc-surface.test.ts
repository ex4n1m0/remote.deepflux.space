/** ADR-020: the window's IPC surface is exactly what Rust registers. The
 * remote-control engine's commands are gone from Rust; none of the wrappers
 * that invoked them is left in `ipc.ts`, so no call from the window can land
 * on a command that would only answer "not found". The real ipc module is
 * imported here — nothing mocks it; only Tauri's `invoke` is stubbed (the
 * no-room-word.test way). The Rust crate holds the same surface from its
 * own side (`src-tauri/tests/window_ipc_parity.rs`).
 *
 * The dead wrappers are named as the window spelled them, in camelCase: a
 * wrapper's name is its Rust command in camelCase — which is what
 * `Object.keys(api)` would show.
 *
 * 0.21.0: three verbs joined (Stop here, Stop on another computer, Remove a
 * computer) and the "Agent Listens" switch's two went with the switch.
 * 2026-12-27 (the website client): one verb joined — the account's
 * browsers, a list of their own beside the machines' (a browser is a
 * private-chat partner and never a machine).
 * The two Rust tests that read `ipc.ts` as text (`window_ipc_parity.rs`,
 * `command_args_wire.rs`) take these names and argument keys from it. */
import { describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { api } from "../ipc";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
}));

/** Every window source that is not a test, as text — each .ts and .tsx
 *  under `src`, minus the tests. (A raw import hands over a file's own
 *  text.) */
const windowSource = import.meta.glob<string>(
  ["../**/*.ts", "../**/*.tsx", "!../tests/**", "!../**/*.test.ts", "!../**/*.test.tsx"],
  { eager: true, query: "?raw", import: "default" },
);

/** Every command Rust registers (`generate_handler!` in src-tauri/src/lib.rs),
 * as the window's wrapper names. */
const LIVE_VERBS = [
  "accountDirectoryBrowsers",
  "accountDirectoryMachines",
  "accountLogin",
  "accountLogout",
  "accountOrderUpdate",
  "accountRemoveMachine",
  "accountSignup",
  "agentConfirm",
  "agentRemoteStop",
  "agentReset",
  "agentSend",
  "agentStatus",
  "agentStop",
  "chatHistory",
  "chatSend",
  "commanderCopy",
  "commanderJobAction",
  "commanderJobs",
  "commanderList",
  "commanderMkdir",
  "commanderMove",
  "commanderOpen",
  "commanderPeers",
  "commanderRename",
  "commanderResolve",
  "commanderRoots",
  "commanderScreenshot",
  "commanderTrash",
  "commanderTrashPlan",
  "getIdentity",
  "getSettings",
  "quitApp",
  "roomsFileSave",
  "roomsRotate",
  "roomsSend",
  "roomsState",
  "setSettings",
  "swarmStatus",
  "updateCheck",
  "updateDismiss",
  "updateDownload",
  "updateInstall",
  "updateState",
];

/** The wrappers that invoked the engine's commands — gone with the engine.
 * None of their commands is registered any more. */
const DEAD_WRAPPERS = [
  "cancelConnect",
  "connect",
  "consentAccept",
  "consentReject",
  "controllerStart",
  "controllerStop",
  "directoryMachines",
  "directoryRefresh",
  "disconnect",
  "engineStart",
  "engineStatus",
  "hostStart",
  "hostStop",
  "listMonitors",
  "pairingRemove",
  "pairingRename",
  "pairingsList",
  "selectMonitor",
  "setQuality",
  "swarmCancelJoin",
  "swarmClaimAnswer",
  "swarmJoin",
  "swarmLeave",
  "swarmRekey",
  "viewerHide",
  "viewerSetScale",
  "viewerShow",
  "viewerToggleFullscreen",
];

describe("the window's ipc surface (ADR-020)", () => {
  it("wraps exactly the live verbs — every command Rust registers, and nothing else", () => {
    expect(Object.keys(api).sort()).toEqual([...LIVE_VERBS].sort());
  });

  it("none of the engine's 28 wrappers is left", () => {
    expect(DEAD_WRAPPERS).toHaveLength(28);
    const keys = Object.keys(api);
    expect(keys.filter((key) => DEAD_WRAPPERS.includes(key))).toEqual([]);
    for (const dead of DEAD_WRAPPERS) {
      expect(keys, `${dead} must not be wrapped`).not.toContain(dead);
    }
  });
});

describe("the three verbs of 0.21.0, on the wire (the owner, 2026-12-26)", () => {
  it("Stop here, Stop on another computer, Remove a computer — one call each, under the argument key Rust takes", async () => {
    vi.mocked(invoke).mockClear();
    await api.agentStop();
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenLastCalledWith("agent_stop");
    // `peer` is the machine's key — the one its chat goes by.
    await api.agentRemoteStop("11275e319b21a48c");
    expect(invoke).toHaveBeenLastCalledWith("agent_remote_stop", { peer: "11275e319b21a48c" });
    // `target` is the computer's installation id, as the update order's is.
    await api.accountRemoveMachine("LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq");
    expect(invoke).toHaveBeenLastCalledWith("account_remove_machine", {
      target: "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq",
    });
    expect(vi.mocked(invoke).mock.calls).toHaveLength(3);
  });

  it("no window source names the \"Agent Listens\" switch's commands any more — no wrapper, and no stray call outside `api`", () => {
    // The first test of this file holds `api`'s keys to the letter. This
    // walks every OTHER window file as text, for a call the key set could
    // not see — the walk the Rust parity test makes from its side
    // (window_ipc_parity.rs, over these files' `invoke(`).
    const files = Object.entries(windowSource);
    // The walk found the window, and left the tests out.
    expect(files.map(([path]) => path)).toEqual(
      expect.arrayContaining(["../ipc.ts", "../App.tsx", "../components/MachinesRail.tsx", "../hooks/useChat.ts"]),
    );
    expect(files.length).toBeGreaterThan(30);
    expect(files.some(([path]) => path.includes("/tests/") || /\.test\./.test(path))).toBe(false);
    for (const [path, text] of files) {
      expect(text, `${path}: no agent_listen command`).not.toMatch(/agent_listen/);
      expect(text, `${path}: no agentListen wrapper`).not.toMatch(/agentListen/);
    }
  });
});

describe("the browsers verb (2026-12-27, the website client), on the wire", () => {
  it("asks for the account's browsers — the command by name, and no argument at all", async () => {
    vi.mocked(invoke).mockClear();
    await api.accountDirectoryBrowsers();
    // One call, one word: `invoke("account_directory_browsers")`, as the
    // machines command is invoked — the list is Rust's to answer, and
    // there is no argument for the two sides to disagree on.
    expect(invoke).toHaveBeenCalledTimes(1);
    expect(invoke).toHaveBeenCalledWith("account_directory_browsers");
  });
});
