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
 * `Object.keys(api)` would show. */
import { describe, expect, it, vi } from "vitest";
import { api } from "../ipc";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
}));

/** Every command Rust registers (`generate_handler!` in src-tauri/src/lib.rs),
 * as the window's wrapper names. */
const LIVE_VERBS = [
  "accountDirectoryMachines",
  "accountLogin",
  "accountLogout",
  "accountOrderUpdate",
  "accountSignup",
  "agentConfirm",
  "agentListenList",
  "agentListenSet",
  "agentReset",
  "agentSend",
  "agentStatus",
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
