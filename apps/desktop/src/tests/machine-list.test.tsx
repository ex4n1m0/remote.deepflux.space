/** The machines rail's list and sign (0.21.0 — the owner, 2026-12-26: "on
 *  / off button can be removed … make it be a online / offline indicator"
 *  and "sort machines by online / offline status on the left side menu";
 *  jsdom + testing-library). The order is this computer first, then the
 *  online computers by name, then the offline ones by name; the sign is a
 *  small dot by each name — green while the account's list saw the
 *  computer inside the heartbeat window, grey outside it — and it is read
 *  in ONE place, `seenLately`. Components receive data via props and report
 *  via callbacks. (The switch these boxes carried went with them:
 *  agent-first.test holds what a box still is.) */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, render, screen, within } from "@testing-library/react";
import { MachinesRail, machinesFromAccount, seenLately, type MachineRow } from "../components/MachinesRail";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountMachine } from "../types";

afterEach(cleanup);

const NOW = 1_800_000_000_000;
let count = 0;
/** A computer of the account, seen `agoMs` before NOW (null: never). */
const machine = (label: string | null, agoMs: number | null): AccountMachine => ({
  installation_id: `install-${++count}`,
  label,
  last_seen_at_ms: agoMs === null ? null : NOW - agoMs,
  signaling_device_id: `code-${count}`,
  is_self: false,
  app_version: null,
  update_order: null,
});
/** The account's list, read at NOW. */
const rows = (account: AccountMachine[]) => machinesFromAccount(account, null, null, NOW);
const row = (over: Partial<MachineRow> = {}): MachineRow => ({
  key: "key",
  name: "A PC",
  lastSeenAtMs: NOW,
  online: true,
  active: false,
  installation: "install",
  ...over,
});

describe("seenLately — the one place the sign is read", () => {
  it("is online inside the heartbeat window — not on its edge, not outside it, never when never seen", () => {
    expect(ACCOUNT_ONLINE_WINDOW_MS).toBe(120_000);
    expect(seenLately(NOW, NOW)).toBe(true);
    expect(seenLately(NOW - 119_999, NOW)).toBe(true);
    expect(seenLately(NOW - 120_000, NOW)).toBe(false);
    expect(seenLately(null, NOW)).toBe(false);
  });
});

describe("the rail's order (the owner, 2026-12-26)", () => {
  it("the online computers first, then the offline ones — each group by name, whatever order the account lists them in", () => {
    const zed = machine("Zed", 10_000);
    const amy = machine("amy", 20_000);
    const bo = machine("Bo", 5 * 60_000);
    const al = machine("al", 60 * 60_000);
    expect(rows([zed, bo, amy, al]).map((r) => r.name)).toEqual(["amy", "Zed", "al", "Bo"]);
  });

  it("by name without regard to case — and names that tie keep the account's own order", () => {
    const lower = machine("laptop", 1_000);
    const upper = machine("LAPTOP", 1_000);
    expect(rows([upper, lower]).map((r) => r.name)).toEqual(["LAPTOP", "laptop"]);
    expect(rows([lower, upper]).map((r) => r.name)).toEqual(["laptop", "LAPTOP"]);
  });

  it("the selection is marked on the row wherever the sort puts it", () => {
    const [zed, bo] = [machine("Zed", 1_000), machine("Bo", 5 * 60_000)];
    const out = machinesFromAccount([bo, zed], bo.signaling_device_id, null, NOW);
    expect(out.map((r) => r.name)).toEqual(["Zed", "Bo"]);
    expect(out.map((r) => r.active)).toEqual([false, true]);
  });

  it("read again later, a computer that went quiet has moved down by itself — nothing is kept", () => {
    const phone = machine("PHONE", 10_000);
    const laptop = machine("LAPTOP", 110_000);
    const account = [phone, laptop];
    expect(machinesFromAccount(account, null, null, NOW).map((r) => r.name)).toEqual(["LAPTOP", "PHONE"]);
    // Twenty seconds on: the laptop's last sighting is past the window.
    expect(machinesFromAccount(account, null, null, NOW + 20_000).map((r) => [r.name, r.online])).toEqual([
      ["PHONE", true],
      ["LAPTOP", false],
    ]);
  });

  it("a computer the list names no code for is in the order like any other — and one nothing can address is out of it", () => {
    const bare: AccountMachine = {
      ...machine("AAA", 1_000),
      installation_id: "7Qz2yBhrVbYhAKYbSGGtQpEAxaY1eLoRgu8w1qWqBnFM1",
      signaling_device_id: null,
    };
    const lost = { ...machine("000", 1_000), signaling_device_id: null };
    expect(rows([machine("zzz", 1_000), bare, lost]).map((r) => r.name)).toEqual(["AAA", "zzz"]);
  });
});

describe("MachinesRail — the sign (the switch's place)", () => {
  const THIS_PC: MachineRow = row({ key: "self", name: "This PC", installation: "self" });
  const boxes = () => within(screen.getByRole("list")).getAllByRole("listitem");
  const sign = (box: HTMLElement) => box.querySelector(".dot");

  it("every box carries a small sign before its name: on for a computer seen inside the window, off outside it", () => {
    render(
      <MachinesRail
        machines={[
          row({ key: "on", name: "On PC", online: true }),
          row({ key: "off", name: "Off PC", online: false, lastSeenAtMs: NOW - 600_000 }),
        ]}
        thisMachine={THIS_PC}
        onPick={vi.fn()}
      />,
    );
    expect(boxes().map((box) => sign(box)?.className)).toEqual(["dot on", "dot on", "dot off"]);
    // The rail is still only the names: the sign says no word…
    expect(screen.getByRole("list").textContent).toBe("This PCOn PCOff PC");
    // …and nothing to assistive technology — the machine's page says the
    // state in words, and the name stays the box's one name.
    for (const box of boxes()) expect(sign(box)?.getAttribute("aria-hidden")).toBe("true");
    expect(within(boxes()[1]!).getByRole("button", { name: "On PC" })).toBeTruthy();
    expect(within(boxes()[2]!).getByRole("button", { name: "Off PC" })).toBeTruthy();
  });

  it("the sign is no press: a box's one control is its name, and no switch is left anywhere", () => {
    render(
      <MachinesRail
        machines={[row({ key: "off", name: "Off PC", online: false }), row({ key: "on", name: "On PC" })]}
        thisMachine={THIS_PC}
        onPick={vi.fn()}
      />,
    );
    const [own, off, on] = boxes() as [HTMLElement, HTMLElement, HTMLElement];
    expect(within(own).queryByRole("button")).toBeNull();
    expect(within(off).getAllByRole("button").map((button) => button.textContent)).toEqual(["Off PC"]);
    expect(within(on).getAllByRole("button").map((button) => button.textContent)).toEqual(["On PC"]);
    expect(screen.queryAllByRole("button", { pressed: true })).toEqual([]);
    expect(document.querySelector(".rail-switch")).toBeNull();
    for (const gone of ["on", "off"]) {
      expect(screen.queryByRole("button", { name: gone })).toBeNull();
    }
  });

  it("an offline computer's name stays dimmed, as before — the sign is a second mark, not a replacement", () => {
    render(<MachinesRail machines={[row({ key: "off", name: "Off PC", online: false })]} onPick={vi.fn()} />);
    const off = boxes()[0]!;
    expect(sign(off)?.className).toBe("dot off");
    expect(off.querySelector(".rail-name")?.className).toBe("rail-name offline");
  });

  it("draws the rows in the order it is given — the order is the list's, not the rail's own", () => {
    render(
      <MachinesRail
        machines={[
          row({ key: "1", name: "First" }),
          row({ key: "2", name: "Second", online: false }),
          row({ key: "3", name: "Third" }),
        ]}
        onPick={vi.fn()}
      />,
    );
    expect(boxes().map((box) => box.querySelector(".rail-name")?.textContent)).toEqual(["First", "Second", "Third"]);
  });
});
