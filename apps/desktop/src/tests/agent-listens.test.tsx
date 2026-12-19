/** ADR-020 "Agent Listens": the person's per-machine switch — in the rail,
 *  and on the wire. Off is the default; a click is one call with the
 *  machine's key and the new state; the assistant itself is refused (on the
 *  Rust side, `agent_dm::ask`) for every machine that is not on. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { invoke } from "@tauri-apps/api/core";
import { MachinesRail, type MachineRow } from "../components/MachinesRail";
import { api } from "../ipc";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
}));

afterEach(() => {
  cleanup();
  vi.mocked(invoke).mockClear();
});

const row = (over: Partial<MachineRow> = {}): MachineRow => ({
  key: "laptop",
  name: "Laptop",
  code: null,
  online: true,
  active: false,
  trusted: false,
  pending: false,
  fromDirectory: true,
  inRoom: true,
  pairingCode: null,
  installation: "install-laptop",
  ...over,
});

/** The rail with the switch wired (`wired` false: a caller that passes no
 *  verb — nothing must be drawn for it). Returns the verb. */
function rail(machines: MachineRow[], listening: ReadonlySet<string> = new Set(), wired = true) {
  const onToggleListen = vi.fn();
  render(
    <MachinesRail
      machines={machines}
      thisCode="0000000000000000"
      thisName="This PC"
      hostState="Idle"
      sharing={false}
      onPick={() => {}}
      onConnect={() => {}}
      onShare={() => {}}
      onStopShare={() => {}}
      listening={listening}
      onToggleListen={wired ? onToggleListen : undefined}
    />,
  );
  return onToggleListen;
}

/** Every switch, in the order the rows are drawn. */
const switches = () => screen.queryAllByRole("button", { name: "Agent listens" });

/** A switch's state, as the assistive technology reads it. */
const pressed = (button: HTMLElement) => button.getAttribute("aria-pressed");

describe("Agent Listens (ADR-020)", () => {
  it("a machine of the account has one switch, off until the person turns it on", () => {
    const onToggle = rail([row()]);
    const all = switches();
    expect(all).toHaveLength(1);
    expect(pressed(all[0]!)).toBe("false");
    fireEvent.click(all[0]!);
    expect(onToggle).toHaveBeenCalledTimes(1);
    // The key is the machine's own, the one the assistant's tools take.
    expect(onToggle).toHaveBeenCalledWith("laptop", true);
  });

  it("a listening machine shows pressed, and a click turns it off", () => {
    const onToggle = rail([row()], new Set(["install-laptop"]));
    const toggle = switches()[0]!;
    expect(pressed(toggle)).toBe("true");
    fireEvent.click(toggle);
    expect(onToggle).toHaveBeenCalledWith("laptop", false);
  });

  it("each machine has its own switch, by its own installation", () => {
    const onToggle = rail(
      [row(), row({ key: "desk", name: "Desk", installation: "install-desk" })],
      new Set(["install-desk"]),
    );
    const all = switches();
    expect(all).toHaveLength(2);
    const on = all.filter((button) => pressed(button) === "true");
    // Rows are drawn in order: the Laptop is off, the Desk is on.
    expect(pressed(all[0]!)).toBe("false");
    expect(pressed(all[1]!)).toBe("true");
    expect(on).toHaveLength(1);
    fireEvent.click(all[1]!);
    expect(onToggle).toHaveBeenLastCalledWith("desk", false);
    fireEvent.click(all[0]!);
    expect(onToggle).toHaveBeenLastCalledWith("laptop", true);
  });

  it("a machine paired outside the account has no switch: nothing can ask it", () => {
    rail([row({ key: "11275e319b21a48c", code: "11275e319b21a48c", installation: null })]);
    expect(switches()).toHaveLength(0);
  });

  it("without the verb nothing is drawn — other callers of the rail are unchanged", () => {
    rail([row()], new Set(["install-laptop"]), false);
    expect(switches()).toHaveLength(0);
  });
});

describe("Agent Listens on the wire (ADR-020)", () => {
  it("reads the listening machines, and sets one by the key the list shows", async () => {
    vi.mocked(invoke).mockResolvedValue(["install-desk"]);
    expect(await api.agentListenList()).toEqual(["install-desk"]);
    expect(invoke).toHaveBeenLastCalledWith("agent_listen_list");
    // The call returns the list as it is then — the window needs no event.
    expect(await api.agentListenSet("laptop", true)).toEqual(["install-desk"]);
    expect(invoke).toHaveBeenLastCalledWith("agent_listen_set", { key: "laptop", on: true });
    await api.agentListenSet("laptop", false);
    expect(invoke).toHaveBeenLastCalledWith("agent_listen_set", { key: "laptop", on: false });
  });
});
