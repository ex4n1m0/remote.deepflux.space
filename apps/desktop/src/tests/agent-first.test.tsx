/** Agent-first UI tests (ADR-005, simplified by ADR-009): the
 * trusted-host rail (pairings + connect box) + assistant panel. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import {
  MachinesRail,
  RemoveMachineButton,
  excludeSelfAccount,
  filterMachines,
  identityAfter,
  machinesFromPairings,
  selectedRow,
  unifiedMachines,
} from "../components/MachinesRail";
import { AssistantPanel } from "../components/AssistantPanel";
import { AgentChat } from "../components/AgentChat";
import { Conversation } from "../components/Conversation";
import type { AssistantBinding } from "../hooks/useAssistant";
import type { MachineIdentity, MachineRow } from "../components/MachinesRail";
import type { PairingInfo } from "../types";

afterEach(cleanup);

describe("machinesFromPairings (the trusted-host list, ADR-009)", () => {
  const pairing = (over: Partial<PairingInfo>): PairingInfo => ({
    code: "abcdef0123456789",
    created_ms: 1,
    pending_ack: false,
    role: "host",
    name: null,
    ...over,
  });

  it("names rows from the cached wire name, falls back to the code", () => {
    const rows = machinesFromPairings(
      [
        pairing({ name: "MOMS-PC", code: "aaaaaaaaaaaaaaaa" }),
        pairing({ code: "bbbbbbbbbbbbbbbb" }),
      ],
      { bbbbbbbbbbbbbbbb: true },
      "bbbbbbbbbbbbbbbb",
    );
    expect(rows.map((r) => r.name)).toEqual(["MOMS-PC", "bbbbbbbbbbbbbbbb"]);
    // Online only while a session with the machine is live.
    expect(rows[0].online).toBeNull();
    expect(rows[1].online).toBe(true);
    expect(rows[1].active).toBe(true);
  });

  it("pending offers are untrusted and flagged", () => {
    const rows = machinesFromPairings(
      [pairing({ code: "cccccccccccccccc", pending_ack: true })],
      {},
      null,
    );
    expect(rows[0].trusted).toBe(false);
    expect(rows[0].pending).toBe(true);
  });
});

describe("unifiedMachines (ADR-013 P2: trusted + account directory, one row per machine)", () => {
  const pairing = (over: Partial<PairingInfo>): PairingInfo => ({
    code: "abcdef0123456789",
    created_ms: 1,
    pending_ack: false,
    role: "host",
    name: null,
    ...over,
  });
  const NOW = 1_800_000_000_000;
  // ADR-019 step 4: the key of a machine that shares no screen — its
  // installation id, as the machine spells it.
  const ID = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
  const ID2 = "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq";
  // Account rows: online = lastSeenAt within the 120 s window (the
  // heartbeat cadence), name = the account label.
  const acct = (
    installationId: string,
    signaling: string | null,
    over: Partial<import("../types").AccountMachine> = {},
  ): import("../types").AccountMachine => ({
    installation_id: installationId,
    label: null,
    last_seen_at_ms: NOW - 30_000,
    signaling_device_id: signaling,
    is_self: false,
    ...over,
  });

  it("a machine in BOTH lists is ONE row — never a duplicate", () => {
    const rows = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa", name: "MOMS-PC" })],
      {},
      null,
      [acct("inst-aaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaa", { label: "Mom's PC" })],
      NOW,
    );
    expect(rows).toHaveLength(1);
    expect(rows[0].code).toBe("aaaaaaaaaaaaaaaa");
    expect(rows[0].trusted).toBe(true);
    // The paired (wire-cached) name wins over the account label.
    expect(rows[0].name).toBe("MOMS-PC");
  });

  it("a placeholder pairing name (the bare code) adopts the account label", () => {
    const rows = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa", name: null })],
      {},
      null,
      [acct("inst-aaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaa", { label: "Mom's PC" })],
      NOW,
    );
    expect(rows).toHaveLength(1);
    expect(rows[0].name).toBe("Mom's PC");
  });

  it("a paired row's presence upgrades from the directory when no session is live", () => {
    const rows = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa" })],
      {},
      null,
      [acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: NOW - 10 * 60_000 })],
      NOW,
    );
    expect(rows[0].online).toBe(false); // stale lastSeen, honest offline
    // A live session still wins over the poll flag.
    const live = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa" })],
      { aaaaaaaaaaaaaaaa: true },
      null,
      [acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: NOW - 10 * 60_000 })],
      NOW,
    );
    expect(live[0].online).toBe(true);
  });

  it("a stale session-scoped offline never shadows the account row's live flag", () => {
    const rows = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa" })],
      { aaaaaaaaaaaaaaaa: false },
      null,
      [acct("inst-a", "aaaaaaaaaaaaaaaa")],
      NOW,
    );
    expect(rows[0].online).toBe(true);
    // Both honest-false paths still show false.
    const both = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa" })],
      { aaaaaaaaaaaaaaaa: false },
      null,
      [acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: NOW - 10 * 60_000 })],
      NOW,
    );
    expect(both[0].online).toBe(false);
  });

  it("account-only machines appear as untrusted discovered rows; unlabeled ones show the short installation id", () => {
    const rows = unifiedMachines([], {}, null, [
      acct("inst-aaaaaaaaaaaaaaaa0123456789abcdef", "aaaaaaaaaaaaaaaa", { label: "Mom's PC" }),
      acct("inst-bbbbbbbbbbbbbbbb0123456789abcdef", "bbbbbbbbbbbbbbbb", {
        label: null,
        last_seen_at_ms: NOW - 10 * 60_000,
      }),
    ], NOW);
    expect(rows).toHaveLength(2);
    expect(rows.every((r) => r.fromDirectory && !r.trusted && !r.pending)).toBe(true);
    expect(rows.find((r) => r.name === "Mom's PC")?.online).toBe(true);
    const unlabeled = rows.find((r) => r.code === "bbbbbbbbbbbbbbbb");
    expect(unlabeled?.name).toContain("…");
    expect(unlabeled?.online).toBe(false);
  });

  // ADR-019 step 4 (the owner's ruling of 2026-12-12: sharing is about the
  // screen only): a machine that shares none is still a machine of the room —
  // a row, under its installation id, with no code and so no Control.
  it("a machine that shares no screen is a row under its installation id — no code", () => {
    const rows = unifiedMachines([], {}, ID, [
      acct("inst-a", "aaaaaaaaaaaaaaaa"),
      acct(ID, null, { label: "Study PC" }),
      acct(ID2, null), // unlabeled: the short id
    ], NOW);
    expect(rows.map((r) => r.key)).toEqual(["aaaaaaaaaaaaaaaa", ID, ID2]);
    expect(rows.map((r) => r.code)).toEqual(["aaaaaaaaaaaaaaaa", null, null]);
    expect(rows[0].pairingCode).toBeNull();
    expect(rows[1]).toMatchObject({
      name: "Study PC",
      code: null,
      inRoom: true,
      active: true,
      online: true,
      trusted: false,
      pending: false,
      fromDirectory: true,
      pairingCode: null,
    });
    expect(rows[2].name).toContain("…");
    expect(rows[2].active).toBe(false);
  });

  it("a machine that STOPPED sharing its screen keeps its pairing's row — one row, trusted, under its id", () => {
    const paired = [pairing({ code: "aaaaaaaaaaaaaaaa", name: "Mom's PC", account_installation: ID })];
    const rows = unifiedMachines(paired, {}, null, [acct(ID, null)], NOW);
    expect(rows).toHaveLength(1);
    expect(rows[0]).toMatchObject({
      key: ID,
      code: null,
      name: "Mom's PC",
      trusted: true,
      inRoom: true,
      pairingCode: "aaaaaaaaaaaaaaaa",
      active: false,
    });
    // Selected under the machine's own spelling of its id.
    const selected = unifiedMachines(paired, {}, ID, [acct(ID, null)], NOW);
    expect(selected[0].active).toBe(true);
    // A placeholder pairing name adopts the account label, as with a code.
    const bare = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa", account_installation: ID })],
      {},
      null,
      [acct(ID, null, { label: "Mom's PC" })],
      NOW,
    );
    expect(bare[0].name).toBe("Mom's PC");
    // Sharing again: the same row is back under its code.
    const again = unifiedMachines(
      [pairing({ code: "aaaaaaaaaaaaaaaa", account_installation: ID })],
      {},
      null,
      [acct(ID, "aaaaaaaaaaaaaaaa")],
      NOW,
    );
    expect(again).toHaveLength(1);
    expect(again[0]).toMatchObject({ key: "aaaaaaaaaaaaaaaa", code: "aaaaaaaaaaaaaaaa" });
  });

  it("a machine whose installation id is no usable key stays out — nothing here can address it", () => {
    // The backend's one rule (a review of step 4 found the window with a
    // second, wider one): 40 to 48 letters and digits without a zero.
    const rows = unifiedMachines([], {}, null, [
      acct("has-a-dash", null),
      acct("", null),
      acct("x".repeat(65), null),
      acct("fineid0", null),
      acct("x".repeat(39), null),
      acct("x".repeat(40), null),
      acct("x".repeat(48), null),
      acct("x".repeat(49), null),
      acct(ID, null),
    ], NOW);
    expect(rows.map((r) => r.key)).toEqual(["x".repeat(40), "x".repeat(48), ID]);
    // Every row says which installation it is: what stays the same when its
    // key changes with its sharing.
    expect(rows.map((r) => r.installation)).toEqual(["x".repeat(40), "x".repeat(48), ID]);
    expect(unifiedMachines([pairing({})], {}, null, null)[0].installation).toBeNull();
  });

  it("a machine's page stays open when it starts or stops sharing — its key changes, its row is found again", () => {
    const code = "aaaaaaaaaaaaaaaa";
    const paired = [pairing({ code, name: "Mom's PC", account_installation: ID })];
    // Sharing: one row under its code; the page is on it.
    const before = unifiedMachines(paired, {}, code, [acct(ID, code)], NOW);
    expect(before.map((r) => r.key)).toEqual([code]);
    expect(selectedRow(before, code, null)).toBe(before[0]);
    const seen: MachineIdentity = { key: code, installation: ID };
    // It stopped sharing: the same row under its installation id.
    const after = unifiedMachines(paired, {}, code, [acct(ID, null)], NOW);
    expect(after.map((r) => r.key)).toEqual([ID]);
    expect(selectedRow(after, code, seen)).toBe(after[0]);
    expect(selectedRow(after, code, null)).toBeNull();
    // …with no pairing at all: the installation is the only thing that
    // stayed, and it is enough.
    const unmarked = unifiedMachines([], {}, code, [acct(ID, null)], NOW);
    expect(selectedRow(unmarked, code, seen)).toBe(unmarked[0]);
    // The other way: a machine only the account listed, under its id, starts
    // sharing — its row is under its code now.
    const bare = unifiedMachines([], {}, ID, [acct(ID, null)], NOW);
    expect(selectedRow(bare, ID, null)).toBe(bare[0]);
    const sharing = unifiedMachines([], {}, ID, [acct(ID, code)], NOW);
    expect(sharing.map((r) => r.key)).toEqual([code]);
    expect(selectedRow(sharing, ID, { key: ID, installation: ID })).toBe(sharing[0]);
    // What was selected under ANOTHER key is not "the same machine"…
    expect(selectedRow(sharing, ID, { key: "ffffffffffffffff", installation: null })).toBeNull();
    // …and gone is gone.
    expect(selectedRow([], code, seen)).toBeNull();
    expect(selectedRow(sharing, null, seen)).toBeNull();
  });

  it("a machine's installation is carried over only from that same machine", () => {
    // ADR-019 step 4 (a review of the fixes): the page keeps what the
    // machine was while its row loses the installation — never what
    // ANOTHER machine was, or that one's page would open by itself.
    const code = "aaaaaaaaaaaaaaaa";
    const row = machinesFromPairings([pairing({ code })], {}, null)[0];
    expect(row.installation).toBeNull();
    const seen: MachineIdentity = { key: code, installation: ID };
    expect(identityAfter(row, seen)).toEqual({ key: code, installation: ID });
    // The row's own wins.
    expect(identityAfter({ ...row, installation: ID2 }, seen)).toEqual({
      key: code,
      installation: ID2,
    });
    // Another machine's row, and nothing selected before: none is carried.
    const other = machinesFromPairings([pairing({ code: "bbbbbbbbbbbbbbbb" })], {}, null)[0];
    expect(identityAfter(other, seen)).toEqual({ key: "bbbbbbbbbbbbbbbb", installation: null });
    expect(identityAfter(row, null)).toEqual({ key: code, installation: null });
  });

  it("this machine's own account row never becomes a contact", () => {
    const rows = unifiedMachines([], {}, null, [
      acct("inst-a", "aaaaaaaaaaaaaaaa"),
      acct("inst-self", "dddddddddddddddd", { is_self: true }),
    ], NOW);
    expect(rows.map((r) => r.code)).toEqual(["aaaaaaaaaaaaaaaa"]);
  });
});

describe("excludeSelfAccount (ADR-013 P2)", () => {
  it("drops this machine's own row by flag and by installation id", () => {
    const rows = excludeSelfAccount(
      [
        { installation_id: "inst-a", label: null, last_seen_at_ms: null, signaling_device_id: "aaaaaaaaaaaaaaaa", is_self: false },
        { installation_id: "inst-self", label: null, last_seen_at_ms: null, signaling_device_id: "bbbbbbbbbbbbbbbb", is_self: true },
        { installation_id: "inst-c", label: null, last_seen_at_ms: null, signaling_device_id: "cccccccccccccccc", is_self: false },
      ],
      "inst-c",
    );
    expect(rows.map((r) => r.installation_id)).toEqual(["inst-a"]);
  });
});

describe("MachinesRail", () => {
  const base = {
    thisCode: "abcd1234efgh5678",
    thisName: "Office PC",
    hostState: "Idle" as const,
    sharing: false,
    onPick: vi.fn(),
    onConnect: vi.fn(),
    onShare: vi.fn(),
    onStopShare: vi.fn(),
  };
  const machines: MachineRow[] = [
    { key: "aa", name: "Mom's PC", code: "aa", online: true, active: true, trusted: true, pending: false, fromDirectory: false, inRoom: false, pairingCode: "aa" , installation: null },
    { key: "bb", name: "Office", code: "bb", online: null, active: false, trusted: false, pending: true, fromDirectory: false, inRoom: false, pairingCode: "bb" , installation: null },
  ];

  it("lists machines, marks selection, exposes one-step per-row control", () => {
    render(<MachinesRail {...base} machines={machines} />);
    expect(screen.getByText("Mom's PC")).toBeTruthy();
    expect(screen.getByText("This machine")).toBeTruthy();
    expect(screen.getByText("abcd1234efgh5678")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Control Mom's PC" }));
    expect(base.onConnect).toHaveBeenCalledWith("aa", false);
    expect(screen.getByRole("button", { name: "Share this machine" })).toBeTruthy();
  });

  it("empty state is one line, and no caption explains the list", () => {
    render(<MachinesRail {...base} machines={[]} />);
    expect(screen.getByText(/No machines yet/i)).toBeTruthy();
    // 2026-11-27 simplicity pass: the how-it-works sentences moved onto
    // the controls themselves (title tooltips) or went away.
    expect(screen.queryByText(/message or control/i)).toBeNull();
    expect(screen.queryByText(/appear here on their own/i)).toBeNull();
    // The one fact a newcomer needs is where the code lives — on the box.
    expect(screen.getByLabelText("Connection code").getAttribute("title")).toMatch(
      /other machine/i,
    );
  });

  it("connect box: Control and Agent dial the entered code (ADR-009)", () => {
    render(<MachinesRail {...base} machines={[]} />);
    const input = screen.getByLabelText("Connection code");
    fireEvent.change(input, { target: { value: "ccccdddd11112222" } });
    fireEvent.click(screen.getByRole("button", { name: "Agent" }));
    expect(base.onConnect).toHaveBeenCalledWith("ccccdddd11112222", true);
    fireEvent.change(input, { target: { value: "eeeeffff33334444" } });
    fireEvent.click(screen.getByRole("button", { name: "Control" }));
    expect(base.onConnect).toHaveBeenCalledWith("eeeeffff33334444", false);
    // Enter in the box is the visual verb.
    fireEvent.change(input, { target: { value: "aaaabbbb55556666" } });
    fireEvent.keyDown(input, { key: "Enter" });
    expect(base.onConnect).toHaveBeenLastCalledWith("aaaabbbb55556666", false);
  });

  it("connect box: a mistyped code is caught HERE, not blamed on the other machine (0.10.2)", () => {
    const onConnect = vi.fn();
    render(<MachinesRail {...base} onConnect={onConnect} machines={[]} />);
    const input = screen.getByLabelText("Connection code");
    fireEvent.change(input, { target: { value: "moms pc" } });
    fireEvent.click(screen.getByRole("button", { name: "Control" }));
    expect(onConnect).not.toHaveBeenCalled();
    expect(screen.getByRole("alert").textContent).toContain(
      "not a connection code",
    );
    // A corrected code clears the error and dials.
    fireEvent.change(input, { target: { value: "ccccdddd11112222" } });
    expect(screen.queryByRole("alert")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Control" }));
    expect(onConnect).toHaveBeenCalledWith("ccccdddd11112222", false);
  });

  it("This-machine card shows this machine's name, the code, and a copy button", () => {
    render(<MachinesRail {...base} machines={[]} />);
    expect(screen.getByText("Office PC")).toBeTruthy();
    expect(screen.queryByText(/family enter this code/i)).toBeNull();
    expect(screen.getByRole("button", { name: "Copy code" })).toBeTruthy();
  });

  it("pending rows sit under the waiting hint; trusted rows carry the shield", () => {
    render(<MachinesRail {...base} machines={machines} />);
    expect(screen.getByText(/Waiting for their approval/i)).toBeTruthy();
    expect(screen.getByTitle("Trusted — connects without asking again")).toBeTruthy();
  });

  it("labels the This-machine chip with the friendly host status, not the state name", () => {
    render(<MachinesRail {...base} hostState="ConsentPrompted" machines={[]} />);
    expect(screen.getByText("Connection request")).toBeTruthy();
    expect(screen.queryByText("ConsentPrompted")).toBeNull();
  });

  it("never claims connecting is unavailable (every Connect auto-starts)", () => {
    render(<MachinesRail {...base} machines={[]} />);
    expect(screen.queryByText(/connecting unavailable/i)).toBeNull();
  });
});

describe("AssistantPanel", () => {
  const makeAssistant = (over: Partial<AssistantBinding> = {}): AssistantBinding => ({
    messages: [],
    // ADR-020: `configured` means signed in — the model key is the account
    // server's, so the status carries no provider URL or model name.
    status: { configured: true, busy: false },
    busy: false,
    confirm: null,
    answerConfirm: vi.fn(async () => {}),
    send: vi.fn(async () => {}),
    reset: vi.fn(async () => {}),
    ...over,
  });

  it("shows prompt starters when configured and idle", () => {
    render(<AssistantPanel assistant={makeAssistant()} />);
    expect(screen.getByText("Connect me to another machine")).toBeTruthy();
    expect(screen.getByPlaceholderText(/ask anything/i)).toBeTruthy();
  });

  it("offers no key field anywhere: readiness is the sign-in", () => {
    render(<AssistantPanel assistant={makeAssistant()} />);
    // ADR-020: no API-key input, no provider setup button, no model name.
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(screen.queryByLabelText("Setup")).toBeNull();
    expect(screen.getByText("ready")).toBeTruthy();
  });

  it("asks for a sign-in when not configured and disables the composer", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          status: { configured: false, busy: false },
        })}
      />,
    );
    expect(screen.getByText(/Sign in to your account/)).toBeTruthy();
    expect(screen.queryByText(/API key/i)).toBeNull();
    expect(screen.getByLabelText("Message the assistant")).toHaveProperty("disabled", true);
  });

  it("renders the download-confirmation card with the three answers", () => {
    const answerConfirm = vi.fn(async () => {});
    render(
      <AssistantPanel
        assistant={makeAssistant({
          confirm: {
            id: 7,
            question: "Allow downloading from example.com?",
            detail: "The assistant wants to download https://example.com/a.zip",
          },
          answerConfirm,
        })}
      />,
    );
    expect(screen.getByText("Allow downloading from example.com?")).toBeTruthy();
    expect(screen.getByText(/No answer in 5 minutes/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Always allow this site" }));
    expect(answerConfirm).toHaveBeenCalledWith(true, true);
    fireEvent.click(screen.getByRole("button", { name: "Allow once" }));
    expect(answerConfirm).toHaveBeenCalledWith(true, false);
    fireEvent.click(screen.getByRole("button", { name: "Deny" }));
    expect(answerConfirm).toHaveBeenCalledWith(false, false);
  });

  it("renders user, assistant, tool, and error messages", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "user", content: "list my machines", id: 1 },
            { kind: "tool", name: "machines_list", summary: "1 trusted machine", id: 2 },
            { kind: "assistant", content: "One: Mom's PC.", id: 3 },
            { kind: "error", message: "provider down", id: 4 },
          ],
        })}
      />,
    );
    expect(screen.getByText("list my machines")).toBeTruthy();
    // A tool call reads as a plain-English line; the raw name and the
    // result stay on the row's tooltip (2026-11-27 simplicity pass).
    const tool = screen.getByText("machines list");
    expect(tool.closest(".tool-msg")?.getAttribute("title")).toBe(
      "machines_list: 1 trusted machine",
    );
    expect(screen.getByText("One: Mom's PC.")).toBeTruthy();
    expect(screen.getByText("provider down")).toBeTruthy();
  });

  it("tool lines say which screen they act on, in plain words", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "tool", name: "local_screenshot", summary: "1600x900 px", id: 1 },
            { kind: "tool", name: "screenshot", summary: "1600x900 px", id: 2 },
            { kind: "tool", name: "run_shell", summary: "exit code 0", id: 3 },
            { kind: "tool", name: "chat_wait", summary: "answer…", id: 4 },
          ],
        })}
      />,
    );
    expect(screen.getByText("Looks at this screen")).toBeTruthy();
    expect(screen.getByText("Looks at the other screen")).toBeTruthy();
    expect(screen.getByText("Runs a command")).toBeTruthy();
    expect(screen.getByText("Waits for the other assistant's answer")).toBeTruthy();
    // The raw result text is not printed as a second line.
    expect(screen.queryByText("exit code 0")).toBeNull();
  });

  it("error cards are loud: alert role, heading, and the message", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [{ kind: "error", message: "provider request failed", id: 1 }],
        })}
      />,
    );
    const alert = screen.getByRole("alert");
    expect(alert.textContent).toContain("Something went wrong");
    expect(alert.textContent).toContain("provider request failed");
  });
});

describe("filterMachines (search)", () => {
  const rows: MachineRow[] = [
    { key: "aaaaaaaaaaaaaaaa", name: "Mom's PC", code: "aaaaaaaaaaaaaaaa", online: true, active: false, trusted: true, pending: false, fromDirectory: false, inRoom: false, pairingCode: "aaaaaaaaaaaaaaaa" , installation: null },
    { key: "bbbbbbbbbbbbbbbb", name: "Lab", code: "bbbbbbbbbbbbbbbb", online: null, active: false, trusted: false, pending: true, fromDirectory: false, inRoom: false, pairingCode: "bbbbbbbbbbbbbbbb" , installation: null },
  ];
  it("matches name case-insensitively, code substrings, and clears on empty", () => {
    expect(filterMachines(rows, "mom")).toHaveLength(1);
    expect(filterMachines(rows, "BBBB")).toHaveLength(1);
    expect(filterMachines(rows, "")).toHaveLength(2);
    expect(filterMachines(rows, "zzz")).toHaveLength(0);
  });
});

describe("RemoveMachineButton (machine-page removal)", () => {
  it("two-step confirm: Forget Office → Forget fires, Cancel does not", () => {
    const onRemove = vi.fn();
    render(<RemoveMachineButton name="Office" onRemove={onRemove} />);
    // Nothing fires on the first click — it only arms the confirm.
    fireEvent.click(screen.getByRole("button", { name: "Forget Office" }));
    expect(onRemove).not.toHaveBeenCalled();
    expect(screen.getByRole("alertdialog", { name: "Forget machine" })).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Forget" }));
    expect(onRemove).toHaveBeenCalledTimes(1);
  });

  it("cancel disarms without removing", () => {
    const onRemove = vi.fn();
    render(<RemoveMachineButton name="Office" onRemove={onRemove} />);
    fireEvent.click(screen.getByRole("button", { name: "Forget Office" }));
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onRemove).not.toHaveBeenCalled();
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });
});

/** Two chat boxes (2026-10-28): the human Conversation is always there;
 * the peer machine's assistant gets its OWN box (AgentChat) rendered by
 * App only while a live session with that machine exists. Each box
 * filters the shared history to its own senders. */
describe("Conversation / AgentChat split", () => {
  const chatBinding = (
    lines: Array<{ id: number; ts_ms: number; sender: string; body: string }> = [],
  ) => ({
    lines,
    sending: false,
    send: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
  });

  const mixed = [
    { id: 1, ts_ms: 0, sender: "user", body: "hi mom" },
    { id: 2, ts_ms: 1, sender: "peer-user", body: "hello dear" },
    { id: 3, ts_ms: 2, sender: "to-agent", body: "clean temp files" },
    { id: 4, ts_ms: 3, sender: "peer-agent", body: "done, freed 3 GB" },
    { id: 5, ts_ms: 4, sender: "agent", body: "sent on your behalf" },
  ];

  const type = (text: string) => {
    const input = screen.getByRole("textbox") as HTMLInputElement;
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };

  it("the human box carries the human conversation and sends without the agent flag", () => {
    const chat = chatBinding(mixed);
    render(<Conversation name="Office" chat={chat} />);
    expect(screen.getByText("hi mom")).toBeTruthy();
    expect(screen.getByText("hello dear")).toBeTruthy();
    expect(screen.getByText("sent on your behalf")).toBeTruthy();
    // Agent-traffic lines live in the other box, not here.
    expect(screen.queryByText("clean temp files")).toBeNull();
    expect(screen.queryByText("done, freed 3 GB")).toBeNull();
    type("see you sunday");
    expect(chat.send).toHaveBeenCalledWith("see you sunday", false);
  });

  it("the agent box carries only the assistant traffic and always sends with the agent flag", () => {
    const chat = chatBinding(mixed);
    render(<AgentChat name="Office" chat={chat} />);
    expect(screen.getByText("Office's assistant")).toBeTruthy();
    expect(screen.getByText("you → their assistant")).toBeTruthy();
    expect(screen.getByText("their assistant")).toBeTruthy();
    expect(screen.getByText("done, freed 3 GB")).toBeTruthy();
    expect(screen.queryByText("hi mom")).toBeNull();
    type("empty the recycle bin");
    expect(chat.send).toHaveBeenLastCalledWith("empty the recycle bin", true);
  });

  it("each box says its purpose in one short line when empty", () => {
    render(<Conversation name="Office" chat={chatBinding()} />);
    expect(screen.getByText(/waits for Office to come online/i)).toBeTruthy();
    cleanup();
    render(<AgentChat name="Office" chat={chatBinding()} />);
    expect(screen.getByText(/Tell Office's assistant what to do/i)).toBeTruthy();
  });
});
