/** The tab strip and the views it switches (ADR-025, jsdom + testing-library):
 * Arzak first, then `Commander · This PC`, then one tab per machine of the
 * account (the rail's rows, the rail's names); a Commander tab takes the
 * whole content area while the Arzak page stays mounted but hidden, so the
 * chats keep their state; the choice is kept on this machine (`deeparzak.view`,
 * the theme's storage rule); the remote-active sign shows on both views.
 *
 * The REAL ipc module is used — nothing mocks it; Tauri's `invoke` is
 * answered in-page (`mockIPC`, the account-gate.test doctrine) and every
 * command it records, the asserts read. `@tauri-apps/api/event` is mocked
 * with a controllable bus, so a test pushes commander:// events the way
 * Rust does. jsdom has no storage: an in-memory one, as theme.test gives.
 */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act, cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import App from "../App";
import { VIEW_STORAGE_KEY, parseViewTab, sameTab, viewTabId, writeViewTab } from "../viewTab";
import type { AccountMachine, CommanderJob, HumanRoomState, Settings, SwarmState } from "../types";

// A controllable event bus (the machine-talk doctrine): every listener the
// hooks install lands here, so a test can push a commander:// event the way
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

// Every command the window invokes, answered here; the answers are set per
// test (answers), every call is recorded (calls).
const calls: Array<{ cmd: string; args: Record<string, unknown> }> = [];
let answers: Record<string, (args: Record<string, unknown>) => unknown> = {};
const installBridge = () =>
  mockIPC((cmd, payload) => {
    const args = (payload ?? {}) as Record<string, unknown>;
    calls.push({ cmd, args });
    const answer = answers[cmd];
    if (!answer) throw new Error("no bridge for " + cmd);
    return answer(args);
  }, { shouldMockEvents: true });

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => {
      map.delete(key);
    },
    setItem: (key: string, value: string) => {
      map.set(key, String(value));
    },
  } satisfies Storage;
}
const giveStorage = (storage: Storage | undefined) =>
  Object.defineProperty(window, "localStorage", { value: storage, configurable: true, writable: true });

const settings: Settings = {
  device_id: "0011223344556677",
  device_name: "ZRTZ3080",
  launch_at_login: true,
  host_sharing: false,
  agent_admin: true,
  allow_remote_agent_instructions: false,
  room_agent_instructions: true,
  auto_update: true,
  file_service: true,
};
const identity = { device_id: "0011223344556677", device_name: "ZRTZ3080", connection_code: "CODE" };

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

/** One drive, as commander_roots answers — both panes start here. */
const C_ROOT = { path: "C:\\", label: "Windows (C:)", freeBytes: 1073741824, totalBytes: 2147483648 };
const C_LISTING = {
  path: "C:\\",
  entries: [
    { name: "Documents", path: "C:\\Documents", kind: "dir", sizeBytes: null, modifiedMs: 1000, hidden: false, system: false },
    { name: "alpha.txt", path: "C:\\alpha.txt", kind: "file", sizeBytes: 10, modifiedMs: 2000, hidden: false, system: false },
  ],
};

beforeEach(() => {
  giveStorage(memoryStorage());
  calls.length = 0;
  answers = {
    swarm_status: () => joined,
    get_identity: () => identity,
    get_settings: () => settings,
    agent_status: () => ({ configured: true, busy: false }),
    // 0.21.0: a sign-out is followed by the Arzak conversation's reset.
    agent_reset: () => undefined,
    rooms_state: () => roomJoined,
    account_directory_machines: () => [self, laptop],
    chat_history: () => [],
    commander_jobs: () => [],
    commander_peers: () => [],
    commander_roots: () => [C_ROOT],
    commander_list: (args) => (args.path === "C:\\" ? C_LISTING : { path: String(args.path), entries: [] }),
  };
  installBridge();
});

afterEach(() => {
  cleanup();
  listeners.clear();
});

/** Render the open app and wait for the strip. (Not the chat heading: a
 * kept Commander view has the chat hidden inside the Arzak page, and a
 * hidden page is no accessible element.) */
const openApp = async () => {
  render(<App />);
  await screen.findByRole("tablist", { name: "Views" });
};

describe("the tab strip (ADR-025)", () => {
  it("is Arzak, this computer, then one tab per machine of the account", async () => {
    await openApp();
    const strip = screen.getByRole("tablist", { name: "Views" });
    const tabs = within(strip).getAllByRole("tab");
    expect(tabs.map((tab) => tab.textContent)).toEqual(["Arzak", "Commander · This PC", "Commander · LAPTOP"]);
    expect(tabs[0].getAttribute("aria-selected")).toBe("true");
    expect(tabs[1].getAttribute("aria-selected")).toBe("false");
    expect(tabs[2].getAttribute("aria-selected")).toBe("false");
  });

  it("the machine tabs take the rail's order — this computer, then the online by name, then the offline by name (0.21.0, the owner)", async () => {
    // Listed in neither order: DESKTOP offline, the other two online.
    const phone: AccountMachine = {
      ...laptop,
      installation_id: "Ph0nePh0nePh0nePh0nePh0nePh0nePh0nePh0nePh0n",
      label: "PHONE",
      signaling_device_id: "21175e319b21a48d",
    };
    const desktop: AccountMachine = {
      ...laptop,
      installation_id: "ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW21",
      label: "DESKTOP",
      signaling_device_id: "21275e319b21a48c",
      last_seen_at_ms: 1,
    };
    answers.account_directory_machines = () => [self, desktop, phone, laptop];
    await openApp();
    await screen.findByRole("tab", { name: "Commander · DESKTOP" });
    // One list for both: the rail reads it top to bottom…
    expect([...document.querySelectorAll(".rail-list .rail-name")].map((el) => el.textContent)).toEqual([
      "ZRTZ3080",
      "LAPTOP",
      "PHONE",
      "DESKTOP",
    ]);
    // …and the strip takes the machines in that order.
    expect(
      within(screen.getByRole("tablist", { name: "Views" })).getAllByRole("tab").map((tab) => tab.textContent),
    ).toEqual(["Arzak", "Commander · This PC", "Commander · LAPTOP", "Commander · PHONE", "Commander · DESKTOP"]);
  });

  it("a Commander tab takes the whole area; the Arzak page stays mounted but hidden, and comes back whole", async () => {
    await openApp();
    // On the machine's page first (the rail pick closes the account chat).
    fireEvent.click(await within(screen.getByRole("navigation", { name: "Machines" })).findByRole("button", { name: "LAPTOP" }));
    await screen.findByRole("heading", { name: "LAPTOP" });
    fireEvent.click(screen.getByRole("tab", { name: "Commander · LAPTOP" }));
    // The Commander surface is up: this machine on the left, LAPTOP on the right.
    const lists = await screen.findAllByRole("listbox");
    expect(lists).toHaveLength(2);
    const paneNames = [...document.querySelectorAll(".commander .fpane-name")].map((el) => el.textContent);
    expect(paneNames).toContain("LAPTOP");
    // The workspace is hidden — there, not unmounted.
    const workspace = document.querySelector("main.workspace") as HTMLElement;
    expect(workspace.hasAttribute("hidden")).toBe(true);
    // …and the person comes back to the page they left.
    fireEvent.click(screen.getByRole("tab", { name: "Arzak" }));
    await waitFor(() => expect(workspace.hasAttribute("hidden")).toBe(false));
    expect(screen.queryByRole("listbox")).toBeNull();
    expect(screen.getByRole("heading", { name: "LAPTOP" })).toBeTruthy();
    expect(screen.getByRole("navigation", { name: "Machines" })).toBeTruthy();
  });

  it("the machine tab's right pane browses that machine — the key rides every call", async () => {
    await openApp();
    fireEvent.click(screen.getByRole("tab", { name: "Commander · LAPTOP" }));
    await screen.findAllByRole("listbox");
    const listCalls = calls.filter((c) => c.cmd === "commander_list");
    expect(listCalls.some((c) => c.args.machine === "11275e319b21a48c" && c.args.path === "C:\\")).toBe(true);
    // The left pane is this computer: no machine on its calls at all.
    expect(listCalls.some((c) => c.args.machine === undefined && c.args.path === "C:\\")).toBe(true);
    const rootCalls = calls.filter((c) => c.cmd === "commander_roots");
    expect(rootCalls.some((c) => c.args.machine === "11275e319b21a48c")).toBe(true);
    expect(rootCalls.some((c) => c.args.machine === undefined)).toBe(true);
  });

  it("the local tab is two local panes", async () => {
    await openApp();
    fireEvent.click(screen.getByRole("tab", { name: "Commander · This PC" }));
    await screen.findAllByRole("listbox");
    const listCalls = calls.filter((c) => c.cmd === "commander_list");
    expect(listCalls.length).toBeGreaterThanOrEqual(2);
    for (const call of listCalls) expect(call.args.machine).toBeUndefined();
  });

  it("Left and Right move between tabs; Ctrl+2 picks the second", async () => {
    await openApp();
    const strip = screen.getByRole("tablist", { name: "Views" });
    fireEvent.keyDown(strip, { key: "ArrowRight" });
    expect(within(strip).getByRole("tab", { name: "Commander · This PC" }).getAttribute("aria-selected")).toBe("true");
    expect(document.querySelector("main.workspace")!.hasAttribute("hidden")).toBe(true);
    fireEvent.keyDown(strip, { key: "ArrowLeft" });
    expect(within(strip).getByRole("tab", { name: "Arzak" }).getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(window, { key: "2", ctrlKey: true });
    expect(within(strip).getByRole("tab", { name: "Commander · This PC" }).getAttribute("aria-selected")).toBe("true");
    expect(document.querySelectorAll(".commander")).toHaveLength(1);
  });
});

describe("the kept view (deeparzak.view)", () => {
  it("the Commander tab it kept is the one it starts on", async () => {
    window.localStorage.setItem(VIEW_STORAGE_KEY, "commander:11275e319b21a48c");
    await openApp();
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "Commander · LAPTOP" }).getAttribute("aria-selected")).toBe("true"),
    );
    expect(await screen.findAllByRole("listbox")).toHaveLength(2);
    expect(document.querySelector("main.workspace")!.hasAttribute("hidden")).toBe(true);
  });

  it("a kept value that names no view starts Arzak", async () => {
    window.localStorage.setItem(VIEW_STORAGE_KEY, "the-old-control-page");
    await openApp();
    expect(screen.getByRole("tab", { name: "Arzak" }).getAttribute("aria-selected")).toBe("true");
    expect(document.querySelector("main.workspace")!.hasAttribute("hidden")).toBe(false);
  });

  it("a kept machine that has left the account falls back to Arzak once the list is in", async () => {
    window.localStorage.setItem(VIEW_STORAGE_KEY, "commander:gone-machine-key");
    await openApp();
    await waitFor(() =>
      expect(screen.getByRole("tab", { name: "Arzak" }).getAttribute("aria-selected")).toBe("true"),
    );
    expect(document.querySelector("main.workspace")!.hasAttribute("hidden")).toBe(false);
  });

  it("a choice is kept in the machine's storage; junk parses as Arzak", () => {
    expect(parseViewTab("arzak")).toEqual({ view: "arzak" });
    expect(parseViewTab("commander:")).toEqual({ view: "commander", machine: null });
    expect(parseViewTab("commander:abc")).toEqual({ view: "commander", machine: "abc" });
    for (const junk of [null, "", "commander", "COMMANDER:x", "arzak "]) {
      expect(parseViewTab(junk)).toEqual({ view: "arzak" });
    }
    writeViewTab({ view: "commander", machine: "abc" });
    expect(window.localStorage.getItem(VIEW_STORAGE_KEY)).toBe("commander:abc");
    expect(sameTab(parseViewTab("commander:abc"), { view: "commander", machine: "abc" })).toBe(true);
    expect(sameTab({ view: "commander", machine: null }, { view: "commander", machine: "abc" })).toBe(false);
    expect(viewTabId({ view: "commander", machine: null })).toBe("commander:");
  });

  it("signing out (the gate closing) leaves the window on Arzak", async () => {
    window.localStorage.setItem(VIEW_STORAGE_KEY, "commander:11275e319b21a48c");
    await openApp();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Settings…" }));
    fireEvent.click(screen.getByRole("button", { name: "Sign out" }));
    // The gate is back, so the app is not; signing in again, Arzak shows.
    answers.swarm_status = () => ({ status: "not_joined" });
    act(() => emit("swarm://state", { status: "not_joined" }));
    await screen.findByRole("heading", { name: "Sign in" });
    expect(screen.queryByRole("tablist", { name: "Views" })).toBeNull();
    expect(window.localStorage.getItem(VIEW_STORAGE_KEY)).toBe("arzak");
  });
});

describe("the file-service switch (ADR-025 Trust)", () => {
  /** The app with Config → Settings… open: the switch's box. */
  const openSwitch = async () => {
    await openApp();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Settings…" }));
    return screen.getByRole("checkbox", { name: /File access from other computers/ }) as HTMLInputElement;
  };

  it("is seeded from `file_service` as Rust sends it: off is a box unchecked", async () => {
    answers.get_settings = () => ({ ...settings, file_service: false });
    expect((await openSwitch()).checked).toBe(false);
  });

  it("unchecking it and saving puts `file_service: false` on the wire — every key as Rust's serde names it", async () => {
    answers.set_settings = (args) => args.patch;
    const box = await openSwitch();
    expect(box.checked).toBe(true);
    fireEvent.click(box);
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "set_settings")).toBe(true));
    const patch = calls.find((c) => c.cmd === "set_settings")!.args.patch as Record<string, unknown>;
    expect(patch.file_service).toBe(false);
    // The settings are snake_case on the wire: a camelCase key (the field's
    // old `fileService`) is one Rust ignores.
    expect(Object.keys(patch).filter((key) => key !== key.toLowerCase())).toEqual([]);
  });
});

describe("the direct path's words (ADR-027)", () => {
  /** A job as Rust names it on the wire, `via` and all. */
  const job = (id: string, via: "direct" | "relay" | null): CommanderJob => ({
    id,
    kind: "copy",
    srcMachine: null,
    dstMachine: "11275e319b21a48c",
    state: "transferring",
    items: ["C:\\from"],
    dstDir: "C:\\to",
    totalFiles: 2,
    doneFiles: 1,
    totalBytes: 200,
    doneBytes: 100,
    rateBytesPerSec: 10,
    current: "big.bin",
    via,
    error: null,
    createdMs: Date.now(),
    conflicts: [],
  });

  it("a transfer's row says which way the copy goes: direct, or through the relay", async () => {
    await openApp();
    fireEvent.click(screen.getByRole("tab", { name: "Commander · This PC" }));
    // Three jobs pushed the way Rust does: one direct, one relayed, one
    // local — the local one's row says nothing of the way.
    act(() =>
      emit("commander://jobs", [job("j1", "direct"), job("j2", "relay"), job("j3", null)]),
    );
    const rows = await screen.findAllByRole("listitem");
    expect(rows).toHaveLength(3);
    expect(within(rows[0]).getByText("direct")).toBeTruthy();
    expect(within(rows[1]).getByText("relay")).toBeTruthy();
    // A local-side job (via null) shows no word at all.
    expect(within(rows[2]).queryByText("direct")).toBeNull();
    expect(within(rows[2]).queryByText("relay")).toBeNull();
  });

  it("a machine served over a live direct connection says so on its pane", async () => {
    answers.commander_peers = () => [
      { machine: "11275e319b21a48c", state: "direct", detail: null },
    ];
    await openApp();
    fireEvent.click(screen.getByRole("tab", { name: "Commander · LAPTOP" }));
    await screen.findAllByRole("listbox");
    const chip = document.querySelector(".fpane .chip") as HTMLElement;
    expect(chip.textContent).toBe("Direct");
  });
});

describe("the remote-active sign (ADR-025 Trust)", () => {
  it("shows while another machine browses this one's files — on both views — and goes", async () => {
    await openApp();
    expect(screen.queryByText(/browsing this computer's files/)).toBeNull();
    act(() => emit("commander://remote-active", { active: true, from: "LAPTOP" }));
    const banner = () => screen.getByText(/browsing this computer's files/).closest(".banner")!.textContent;
    expect(banner()).toContain("LAPTOP");
    fireEvent.click(screen.getByRole("tab", { name: "Commander · This PC" }));
    await screen.findAllByRole("listbox");
    // Still there over the Commander…
    expect(banner()).toContain("LAPTOP");
    act(() => emit("commander://remote-active", { active: false, from: "" }));
    expect(screen.queryByText(/browsing this computer's files/)).toBeNull();
  });
});
