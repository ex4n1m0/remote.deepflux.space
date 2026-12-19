/** Window tests of the machine list and the assistant panel (jsdom +
 * testing-library): the rail — the account's machines, one row each
 * (ADR-020: the pairing list, the connection-code box and the Control verbs
 * went with the remote-control engine) — and the assistant panel with the
 * agent box. Components receive data via props and report via callbacks. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MachinesRail, filterMachines, machinesFromAccount } from "../components/MachinesRail";
import { AssistantPanel } from "../components/AssistantPanel";
import { AgentChat } from "../components/AgentChat";
import type { AssistantBinding } from "../hooks/useAssistant";
import type { MachineRow } from "../components/MachinesRail";
import type { AccountMachine } from "../types";

afterEach(cleanup);

describe("machinesFromAccount (the account's machines, one row each)", () => {
  const NOW = 1_800_000_000_000;
  // ADR-019 step 4: the key of a machine the account's list names no code
  // for — its installation id, as the machine spells it.
  const ID = "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1";
  const ID2 = "LeAMpVF5rNPLbCkWdKJhYtgxXsUeZaQvRfMEnIcDpSq";
  const acct = (
    installationId: string,
    signaling: string | null,
    over: Partial<AccountMachine> = {},
  ): AccountMachine => ({
    installation_id: installationId,
    label: null,
    last_seen_at_ms: NOW - 30_000,
    signaling_device_id: signaling,
    is_self: false,
    ...over,
  });
  const rows = (account: AccountMachine[], selectedKey: string | null = null) =>
    machinesFromAccount(account, selectedKey, null, NOW);

  it("one row per machine: named by the account label, online while last seen inside the window", () => {
    const out = rows([
      acct("inst-a", "aaaaaaaaaaaaaaaa", { label: "Mom's PC" }),
      acct("inst-b", "bbbbbbbbbbbbbbbb", { label: null, last_seen_at_ms: NOW - 10 * 60_000 }),
    ]);
    expect(out).toEqual([
      {
        key: "aaaaaaaaaaaaaaaa",
        name: "Mom's PC",
        online: true,
        active: false,
        installation: "inst-a",
      },
      // Unnamed: the short installation id; last seen ten minutes ago: offline.
      {
        key: "bbbbbbbbbbbbbbbb",
        name: "inst-b…",
        online: false,
        active: false,
        installation: "inst-b",
      },
    ]);
  });

  it("online is the last-seen flag: never seen reads offline, and the window is the heartbeat's two ticks", () => {
    const seen = (lastSeenAtMs: number | null) =>
      rows([acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: lastSeenAtMs })])[0].online;
    expect(seen(null)).toBe(false);
    expect(seen(NOW - 119_999)).toBe(true);
    expect(seen(NOW - 120_000)).toBe(false);
  });

  it("marks the selected machine's row, by its key", () => {
    const account = [
      acct("inst-aaaaaaaaaaaaaaaa", "aaaaaaaaaaaaaaaa"),
      acct("inst-bbbbbbbbbbbbbbbb", "bbbbbbbbbbbbbbbb"),
    ];
    expect(rows(account, "bbbbbbbbbbbbbbbb").map((r) => r.active)).toEqual([false, true]);
    expect(rows(account).map((r) => r.active)).toEqual([false, false]);
  });

  // ADR-019 step 4 (the owner's ruling of 2026-12-12: sharing is about the
  // screen only): a machine the list names no code for is a machine of the
  // account like any other — a row, under its installation id.
  it("a machine the list names no code for is a row under its installation id", () => {
    const out = rows([acct("inst-a", "aaaaaaaaaaaaaaaa"), acct(ID, null, { label: "Study PC" }), acct(ID2, null)]);
    expect(out.map((r) => r.key)).toEqual(["aaaaaaaaaaaaaaaa", ID, ID2]);
    expect(out[1]).toEqual({
      key: ID,
      name: "Study PC",
      online: true,
      active: false,
      installation: ID,
    });
    expect(out[2].name).toContain("…");
  });

  it("a machine whose installation id is no usable key stays out — nothing here can address it", () => {
    // The backend's one rule (a review of step 4 found the window with a
    // second, wider one): 40 to 48 letters and digits without a zero.
    const out = rows([
      acct("has-a-dash", null),
      acct("", null),
      acct("x".repeat(65), null),
      acct("fineid0", null),
      acct("x".repeat(39), null),
      acct("x".repeat(40), null),
      acct("x".repeat(48), null),
      acct("x".repeat(49), null),
      acct(ID, null),
    ]);
    expect(out.map((r) => r.key)).toEqual(["x".repeat(40), "x".repeat(48), ID]);
    expect(out.map((r) => r.installation)).toEqual(["x".repeat(40), "x".repeat(48), ID]);
  });

  it("this machine's own row never becomes a contact — by the flag, and by the installation id", () => {
    const out = machinesFromAccount(
      [
        acct("inst-a", "aaaaaaaaaaaaaaaa"),
        acct("inst-flag", "bbbbbbbbbbbbbbbb", { is_self: true }),
        acct("inst-id", "cccccccccccccccc"),
        acct("inst-c", "dddddddddddddddd"),
      ],
      null,
      "inst-id",
      NOW,
    );
    expect(out.map((r) => r.installation)).toEqual(["inst-a", "inst-c"]);
  });
});

describe("MachinesRail", () => {
  const base = {
    thisName: "Office PC",
    onPick: vi.fn(),
  };
  const machines: MachineRow[] = [
    { key: "aa", name: "Mom's PC", online: true, active: true, installation: "inst-aa" },
    { key: "bb", name: "Office", online: false, active: false, installation: "inst-bb" },
  ];

  it("lists the account's machines, marks the selection, and a pick reports the machine's key", () => {
    render(<MachinesRail {...base} machines={machines} />);
    const list = screen.getByRole("list");
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((row) => within(row).getByRole("button", { name: /Mom's PC|Office/ }).textContent)).toEqual([
      "Mom's PC",
      "Office",
    ]);
    expect(within(rows[0]).getByRole("button", { name: "Mom's PC" }).className).toContain("active");
    expect(within(rows[1]).getByRole("button", { name: "Office" }).className).not.toContain("active");
    fireEvent.click(within(rows[1]).getByRole("button", { name: "Office" }));
    expect(base.onPick).toHaveBeenCalledWith("bb");
    expect(screen.getByText("This machine")).toBeTruthy();
  });

  it("shows no connection code, no sharing verbs and no per-row Control button (ADR-020)", () => {
    const { container } = render(<MachinesRail {...base} machines={machines} />);
    // No connection-code box, and no code to copy anywhere.
    expect(screen.queryByLabelText("Connection code")).toBeNull();
    expect(screen.queryByPlaceholderText("Connection code")).toBeNull();
    expect(screen.queryByRole("button", { name: /Copy code/ })).toBeNull();
    expect(container.querySelector(".code, .code-chip")).toBeNull();
    // No sharing of this machine: no verb, no status chip.
    expect(screen.queryByRole("button", { name: /Share this machine/ })).toBeNull();
    expect(screen.queryByRole("button", { name: /Stop sharing/ })).toBeNull();
    expect(screen.queryByText(/Sharing off/)).toBeNull();
    // No remote control of another one: not per row, not anywhere.
    expect(screen.queryByRole("button", { name: /Control/ })).toBeNull();
    // This machine is one plain line: its name.
    expect(screen.getByText("Office PC")).toBeTruthy();
  });

  it("empty state is one line, and no caption explains the list", () => {
    render(<MachinesRail {...base} machines={[]} />);
    expect(screen.getByText(/No other machines yet/i)).toBeTruthy();
    // 2026-11-27 simplicity pass: the how-it-works sentences moved onto
    // the controls themselves (title tooltips) or went away.
    expect(screen.queryByText(/message or control/i)).toBeNull();
    expect(screen.queryByText(/appear here on their own/i)).toBeNull();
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
    expect(screen.getByText("Tell another machine's assistant what to do")).toBeTruthy();
    expect(screen.getByText("Show me what's running on this machine")).toBeTruthy();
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

  it("tool lines say what the assistant did, in plain words", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "tool", name: "local_screenshot", summary: "1600x900 px", id: 1 },
            { kind: "tool", name: "run_shell", summary: "exit code 0", id: 3 },
            { kind: "tool", name: "chat_wait", summary: "answer…", id: 4 },
            { kind: "tool", name: "fleet_run", summary: "3 machines", id: 5 },
          ],
        })}
      />,
    );
    expect(screen.getByText("Looks at this screen")).toBeTruthy();
    expect(screen.getByText("Runs a command")).toBeTruthy();
    expect(screen.getByText("Waits for the other assistant's answer")).toBeTruthy();
    expect(screen.getByText("Sends a task to several machines")).toBeTruthy();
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
    { key: "aaaaaaaaaaaaaaaa", name: "Mom's PC", online: true, active: false, installation: "inst-a" },
    { key: "bbbbbbbbbbbbbbbb", name: "Lab", online: false, active: false, installation: "inst-b" },
  ];
  it("matches name case-insensitively, key substrings, and clears on empty", () => {
    expect(filterMachines(rows, "mom")).toHaveLength(1);
    expect(filterMachines(rows, "BBBB")).toHaveLength(1);
    expect(filterMachines(rows, "")).toHaveLength(2);
    expect(filterMachines(rows, "zzz")).toHaveLength(0);
  });
});

/** The agent box: the one box of a machine's page (ADR-020: the human
 * machine Conversation went with the engine). It carries the assistant
 * traffic only, and always sends with the agent flag. */
describe("AgentChat", () => {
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
  ];

  const type = (text: string) => {
    const input = screen.getByLabelText("Instruction for their assistant") as HTMLInputElement;
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };

  it("carries only the assistant traffic and always sends with the agent flag", () => {
    const chat = chatBinding(mixed);
    render(<AgentChat name="Office" chat={chat} />);
    expect(screen.getByText("Office's assistant")).toBeTruthy();
    expect(screen.getByText("you → their assistant")).toBeTruthy();
    expect(screen.getByText("their assistant")).toBeTruthy();
    expect(screen.getByText("done, freed 3 GB")).toBeTruthy();
    // A person's lines are not the box's (they have no box any more).
    expect(screen.queryByText("hi mom")).toBeNull();
    expect(screen.queryByText("hello dear")).toBeNull();
    type("empty the recycle bin");
    expect(chat.send).toHaveBeenLastCalledWith("empty the recycle bin", true);
  });

  it("says its purpose in one short line when empty", () => {
    render(<AgentChat name="Office" chat={chatBinding()} />);
    expect(screen.getByText(/Tell Office's assistant what to do/i)).toBeTruthy();
  });
});
