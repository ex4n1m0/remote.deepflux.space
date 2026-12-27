/** Window tests of the machine list and the assistant panel (jsdom +
 * testing-library): the rail — the account's machines, one row each
 * (ADR-020: the pairing list, the connection-code box and the Control verbs
 * went with the remote-control engine; 0.21.0: online first, each group by
 * name) — and the assistant panel with the
 * agent box. Components receive data via props and report via callbacks. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MachinesRail, machinesFromAccount } from "../components/MachinesRail";
import { AssistantPanel } from "../components/AssistantPanel";
import { AgentChat } from "../components/AgentChat";
import type { AssistantBinding } from "../hooks/useAssistant";
import type { MachineRow } from "../components/MachinesRail";
import type { AccountMachine } from "../types";
import toolsSource from "../../src-tauri/src/agent/tools.rs?raw";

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
    app_version: null,
    update_order: null,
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
        lastSeenAtMs: NOW - 30_000,
        online: true,
        active: false,
        installation: "inst-a",
      },
      // Unnamed: the short installation id; last seen ten minutes ago: offline
      // — and after the online one (0.21.0, the owner: online first).
      {
        key: "bbbbbbbbbbbbbbbb",
        name: "inst-b…",
        lastSeenAtMs: NOW - 10 * 60_000,
        online: false,
        active: false,
        installation: "inst-b",
      },
    ]);
  });

  it("a row keeps when the list last saw the machine — what `online` is read off — and null until it ever did (0.21.0)", () => {
    const seen = (lastSeenAtMs: number | null) =>
      rows([acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: lastSeenAtMs })])[0];
    expect(seen(NOW - 30_000).lastSeenAtMs).toBe(NOW - 30_000);
    expect(seen(null)).toMatchObject({ lastSeenAtMs: null, online: false });
  });

  it("online is the last-seen flag: never seen reads offline, and the window is two heartbeats and one read of the list", () => {
    const seen = (lastSeenAtMs: number | null) =>
      rows([acct("inst-a", "aaaaaaaaaaaaaaaa", { last_seen_at_ms: lastSeenAtMs })])[0].online;
    expect(seen(null)).toBe(false);
    expect(seen(NOW - 149_999)).toBe(true);
    expect(seen(NOW - 150_000)).toBe(false);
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
    // All online: by name (0.21.0) — "inst-a…", "LeAMpVF5…" (unnamed: the
    // short id), "Study PC".
    expect(out.map((r) => r.key)).toEqual(["aaaaaaaaaaaaaaaa", ID2, ID]);
    const study = out.find((r) => r.key === ID)!;
    expect(study).toEqual({
      key: ID,
      name: "Study PC",
      lastSeenAtMs: NOW - 30_000,
      online: true,
      active: false,
      installation: ID,
    });
    expect(out.find((r) => r.key === ID2)!.name).toContain("…");
  });

  it("a machine whose installation id is no usable key stays out — nothing here can address it", () => {
    // The backend's one rule (a review of step 4 found the window with a
    // second, wider one): 40 to 48 letters and digits without a zero.
    // The three that stay are all online and all unnamed: by name, the
    // digit-led "7Qz2yBhr…" before the two "xxxxxxxx…", which tie and keep
    // the list's order.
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
    expect(out.map((r) => r.key)).toEqual([ID, "x".repeat(40), "x".repeat(48)]);
    expect(out.map((r) => r.installation)).toEqual([ID, "x".repeat(40), "x".repeat(48)]);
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
    onPick: vi.fn(),
  };
  const machines: MachineRow[] = [
    { key: "aa", name: "Mom's PC", lastSeenAtMs: 1, online: true, active: true, installation: "inst-aa" },
    { key: "bb", name: "Office", lastSeenAtMs: 1, online: false, active: false, installation: "inst-bb" },
  ];
  /** This machine's own box: keyed by its installation id, as the app passes it. */
  const THIS_MACHINE: MachineRow = {
    key: "install-self",
    name: "Office PC",
    lastSeenAtMs: null,
    online: true,
    active: false,
    installation: "install-self",
  };

  it("lists the account's machines top to bottom, marks the selection, and a pick reports the machine's key", () => {
    render(<MachinesRail {...base} machines={machines} />);
    const list = screen.getByRole("list");
    const rows = within(list).getAllByRole("listitem");
    expect(rows.map((row) => within(row).getByRole("button").textContent)).toEqual([
      "Mom's PC",
      "Office",
    ]);
    expect(rows[0]!.className).toContain("active");
    expect(rows[1]!.className).not.toContain("active");
    fireEvent.click(within(rows[1]!).getByRole("button", { name: "Office" }));
    expect(base.onPick).toHaveBeenCalledWith("bb");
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
  });

  it("the rail is the machine names and nothing else — no header, no search, no caption (the owner's design, 2026-12-19)", () => {
    const { container } = render(<MachinesRail {...base} machines={machines} />);
    expect(container.querySelector("input")).toBeNull();
    expect(screen.queryByLabelText("Search machines")).toBeNull();
    // Every word a person can read in it is a machine's name.
    expect(container.textContent).toBe("Mom's PCOffice");
  });

  it("this machine is the first box — a name and never a press (the owner's review of 2026-12-19; 0.21.0: the switch went)", () => {
    render(<MachinesRail {...base} machines={machines} thisMachine={THIS_MACHINE} />);
    const rows = within(screen.getByRole("list")).getAllByRole("listitem");
    expect(rows.map((row) => row.querySelector(".rail-name")?.textContent)).toEqual([
      "Office PC",
      "Mom's PC",
      "Office",
    ]);
    // Its name is a label — this machine has no page — and no second
    // control: the box's one control would be a button, and it has none.
    expect(within(rows[0]!).queryByRole("button", { name: "Office PC" })).toBeNull();
    expect(within(rows[0]!).queryByRole("button")).toBeNull();
    // The others' are presses — and they are the rail's only controls: no
    // switch anywhere in it any more (0.21.0, the owner).
    expect(within(rows[1]!).getByRole("button", { name: "Mom's PC" })).toBeTruthy();
    expect(
      within(screen.getByRole("list")).getAllByRole("button").map((button) => button.textContent),
    ).toEqual(["Mom's PC", "Office"]);
    expect(document.querySelector(".rail-switch")).toBeNull();
  });

  it("with no other machine in the account the rail is this machine's box — never an empty list", () => {
    render(<MachinesRail {...base} machines={[]} thisMachine={THIS_MACHINE} />);
    expect(screen.getByRole("list").textContent).toBe("Office PC");
  });

  it("empty: nothing is drawn, and no caption explains the list", () => {
    const { container } = render(<MachinesRail {...base} machines={[]} />);
    expect(container.querySelectorAll("li")).toHaveLength(0);
    expect(container.textContent).toBe("");
    expect(screen.queryByText(/No other machines yet/i)).toBeNull();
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
    stopping: false,
    confirm: null,
    answerConfirm: vi.fn(async () => {}),
    send: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    reset: vi.fn(async () => {}),
    ...over,
  });
  const head = () => document.querySelector(".assistant-head") as HTMLElement;

  it("idle: the panel is its title and the composer — no tips, no status chip (the owner's design, 2026-12-19)", () => {
    const { container } = render(<AssistantPanel assistant={makeAssistant()} />);
    expect(screen.getByRole("complementary", { name: "Arzak" })).toBeTruthy();
    expect(screen.getByText("Arzak")).toBeTruthy();
    // Nothing is in the log before the first message, and nothing asks to
    // be pressed: no starters, no ready chip.
    expect(container.querySelector(".assistant-log")?.textContent).toBe("");
    expect(container.querySelector(".starter, .chip")).toBeNull();
    expect(screen.getByRole("button", { name: "Clear" })).toBeTruthy();
    expect(screen.getByPlaceholderText(/ask anything/i)).toBeTruthy();
  });

  it("the head carries Clear and Stop: the pane's ONE Clear (the composer's ✕ went), and Stop pressed only while the agent works (0.21.0, the owner)", () => {
    const reset = vi.fn(async () => {});
    const stopVerb = vi.fn(async () => {});
    const { container } = render(<AssistantPanel assistant={makeAssistant({ reset, stop: stopVerb })} />);
    expect(within(head()).getAllByRole("button").map((button) => button.textContent)).toEqual(["Clear", "Stop"]);
    // Exactly one Clear in the pane, and it is the conversation's reset.
    expect(within(container).getAllByRole("button", { name: /^Clear/ })).toHaveLength(1);
    expect(screen.queryByLabelText("Clear the conversation")).toBeNull();
    const clear = within(head()).getByRole("button", { name: "Clear" }) as HTMLButtonElement;
    const stop = within(head()).getByRole("button", { name: "Stop" }) as HTMLButtonElement;
    expect(clear.disabled).toBe(false);
    fireEvent.click(clear);
    expect(reset).toHaveBeenCalledTimes(1);
    // Idle: nothing runs, so there is nothing to stop.
    expect(stop.disabled).toBe(true);
    fireEvent.click(stop);
    expect(stopVerb).not.toHaveBeenCalled();
  });

  it("while the agent works Stop is pressed and calls the stop; from then the button says \"stopping…\" until the turn ends", () => {
    const stopVerb = vi.fn(async () => {});
    const show = (over: Partial<AssistantBinding>) => <AssistantPanel assistant={makeAssistant(over)} />;
    const { rerender } = render(show({ busy: true, stop: stopVerb }));
    expect((within(head()).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(false);
    fireEvent.click(within(head()).getByRole("button", { name: "Stop" }));
    expect(stopVerb).toHaveBeenCalledTimes(1);
    // The press was taken (the hook says so): the button says it is
    // stopping, cannot be pressed again, and no second Stop is on offer.
    rerender(show({ busy: true, stopping: true, stop: stopVerb }));
    const stopping = within(head()).getByRole("button", { name: "stopping…" }) as HTMLButtonElement;
    expect(stopping.textContent).toBe("stopping…");
    expect(stopping.disabled).toBe(true);
    expect(within(head()).queryByRole("button", { name: "Stop" })).toBeNull();
    fireEvent.click(stopping);
    expect(stopVerb).toHaveBeenCalledTimes(1);
    // The turn ended: the word goes with it — and Stop is idle again,
    // waiting for the next turn.
    rerender(show({ stop: stopVerb }));
    expect(within(head()).queryByRole("button", { name: "stopping…" })).toBeNull();
    expect((within(head()).getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("the agent is Arzak by name — its pane above, and the opening of its own instructions (the owner, 2026-12-20)", () => {
    // What the model is told, on the Rust side, read as text: building it
    // needs the app itself.
    expect(toolsSource).toContain('"You are Arzak, the Deeparzak assistant inside a Windows app');
    expect(toolsSource).not.toContain('"You are the Deeparzak assistant');
  });

  it("downloads are not gated: what the model is told names no approval and no site list (the owner, 2026-12-20)", () => {
    // The tool's own description and the instructions above it, read as
    // text — the gate itself is gone from the Rust side; these words would
    // have the model promise an approval that never comes.
    expect(toolsSource).toContain('"download_file",');
    for (const gone of ["approve a new domain", "allow the domain", "one-time approval", "download sites"]) {
      expect(toolsSource).not.toContain(gone);
    }
  });

  it("offers no key field anywhere: readiness is the sign-in", () => {
    render(<AssistantPanel assistant={makeAssistant()} />);
    // ADR-020: no API-key input, no provider setup button, no model name.
    expect(document.querySelector('input[type="password"]')).toBeNull();
    expect(screen.queryByLabelText("Setup")).toBeNull();
    expect(screen.getByLabelText("Message the agent")).toHaveProperty("disabled", false);
  });

  it("asks for a sign-in when not configured and disables the composer", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          status: { configured: false, busy: false },
        })}
      />,
    );
    expect(screen.queryByText(/API key/i)).toBeNull();
    const composer = screen.getByLabelText("Message the agent");
    expect(composer).toHaveProperty("disabled", true);
    expect(composer).toHaveProperty("placeholder", "sign in to your account first");
  });

  it("shows the agent's question as a plain yes/no card — Yes and No, nothing else", () => {
    const answerConfirm = vi.fn(async () => {});
    render(
      <AssistantPanel
        assistant={makeAssistant({
          confirm: {
            id: 7,
            question: "Delete the old backup folder?",
            detail: "It holds 12 GB and nothing uses it",
          },
          answerConfirm,
        })}
      />,
    );
    const card = screen.getByRole("alertdialog", { name: "Delete the old backup folder?" });
    expect(within(card).getByText("It holds 12 GB and nothing uses it")).toBeTruthy();
    expect(within(card).getByText(/No answer in 5 minutes counts as no/)).toBeTruthy();
    // A question, not a permission: two answers, and nothing to "always" remember.
    expect(within(card).getAllByRole("button")).toHaveLength(2);
    fireEvent.click(within(card).getByRole("button", { name: "Yes" }));
    expect(answerConfirm).toHaveBeenCalledWith(true);
    fireEvent.click(within(card).getByRole("button", { name: "No" }));
    expect(answerConfirm).toHaveBeenCalledWith(false);
  });

  it("renders user, assistant, tool, and error messages", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "user", content: "list my machines", id: 1 },
            { kind: "tool", name: "machines_list", summary: "1 trusted machine", args: "", call: 1, done: true, id: 2 },
            { kind: "assistant", content: "One: Mom's PC.", id: 3 },
            { kind: "error", message: "provider down", id: 4 },
          ],
        })}
      />,
    );
    expect(screen.getByText("list my machines")).toBeTruthy();
    // A tool call reads as a plain-English head line; the raw name is the
    // card's tooltip (ADR-030: the real input and output are in the card).
    const tool = screen.getByText("Lists the account's machines");
    expect(tool.closest(".tool-msg")?.getAttribute("title")).toBe("machines_list");
    expect(screen.getByText("One: Mom's PC.")).toBeTruthy();
    expect(screen.getByText("provider down")).toBeTruthy();
  });

  it("tool cards say what the agent did, and show what it really did (ADR-030)", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "tool", name: "local_screenshot", summary: "1600x900 px", args: "", call: 1, done: true, id: 1 },
            { kind: "tool", name: "run_shell", summary: "exit code 0", args: '{\n  "command": "dir"\n}', call: 2, done: true, id: 3 },
            { kind: "tool", name: "chat_wait", summary: "answer…", args: "", call: 3, done: true, id: 4 },
            { kind: "tool", name: "fleet_run", summary: "3 machines", args: "", call: 4, done: true, id: 5 },
          ],
        })}
      />,
    );
    expect(screen.getByText("Looks at this screen")).toBeTruthy();
    expect(screen.getByText("Runs a command")).toBeTruthy();
    expect(screen.getByText("Waits for the other agent's answer")).toBeTruthy();
    expect(screen.getByText("Sends a task to several machines")).toBeTruthy();
    // The owner's ruling of 2026-12-26: everything is posted — the model's
    // real input and the tool's real output are printed in the card, not
    // held on a tooltip. (The input rides a <pre>: assert on the card's
    // text, not getByText, which collapses its newlines.)
    const shellCard = screen.getByText("exit code 0").closest(".tool-msg");
    expect(shellCard?.textContent).toContain('"command": "dir"');
  });

  it("a running tool shows it is running; the model's thinking is posted muted", () => {
    render(
      <AssistantPanel
        assistant={makeAssistant({
          messages: [
            { kind: "thinking", text: "the user wants the machines — I will list them", id: 1 },
            { kind: "tool", name: "run_shell", summary: "", args: '{\n  "command": "dir"\n}', call: 1, done: false, id: 2 },
            { kind: "tool", name: "fs_read", summary: "", args: "{}", call: 2, done: true, abandoned: true, id: 3 },
          ],
        })}
      />,
    );
    const thought = screen.getByText(/the user wants the machines/);
    expect(thought.closest(".thinking-msg")).toBeTruthy();
    const card = screen.getByText("Runs a command").closest(".tool-msg");
    expect(card?.querySelector(".tool-pending")?.textContent).toBe("running…");
    // A tool whose turn died says so — it never reads "running…" forever.
    const abandoned = screen.getByText("Reads a file").closest(".tool-msg");
    expect(abandoned?.querySelector(".tool-pending")?.textContent).toBe("no result — the turn ended");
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

/** The agent box: the one box of a machine's page (ADR-020: the human
 * machine Conversation went with the engine). It carries the agent
 * traffic only, and always sends with the agent flag. */
describe("AgentChat", () => {
  const chatBinding = (
    lines: Array<{ id: number; ts_ms: number; sender: string; body: string }> = [],
  ) => ({
    lines,
    sending: false,
    send: vi.fn(async () => {}),
    refresh: vi.fn(async () => {}),
    stop: vi.fn(async () => {}),
    stopState: "idle" as const,
    stopLost: false,
    cleared: new Set<number>(),
    clearView: vi.fn(),
  });

  const mixed = [
    { id: 1, ts_ms: 0, sender: "user", body: "hi mom" },
    { id: 2, ts_ms: 1, sender: "peer-user", body: "hello dear" },
    { id: 3, ts_ms: 2, sender: "to-agent", body: "clean temp files" },
    { id: 4, ts_ms: 3, sender: "peer-agent", body: "done, freed 3 GB" },
  ];

  const type = (text: string) => {
    const input = screen.getByLabelText("Instruction for their agent") as HTMLInputElement;
    fireEvent.change(input, { target: { value: text } });
    fireEvent.keyDown(input, { key: "Enter" });
  };

  it("carries only the agent traffic and always sends with the agent flag", () => {
    const chat = chatBinding(mixed);
    render(<AgentChat name="Office" chat={chat} />);
    // The owner's title for the pane (2026-12-26): the machine's own Arzak.
    expect(screen.getByText("Arzak on Office")).toBeTruthy();
    expect(screen.getByText("you → their agent")).toBeTruthy();
    expect(screen.getByText("their agent")).toBeTruthy();
    expect(screen.getByText("done, freed 3 GB")).toBeTruthy();
    // A person's lines are not the box's (they have their own pane).
    expect(screen.queryByText("hi mom")).toBeNull();
    expect(screen.queryByText("hello dear")).toBeNull();
    type("empty the recycle bin");
    expect(chat.send).toHaveBeenLastCalledWith("empty the recycle bin", true);
  });

  it("says its purpose in one short line when empty", () => {
    render(<AgentChat name="Office" chat={chatBinding()} />);
    expect(screen.getByText(/Tell Office's agent what to do/i)).toBeTruthy();
  });
});
