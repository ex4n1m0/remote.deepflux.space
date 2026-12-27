/** The machines rail's list and sign (0.21.0 — the owner, 2026-12-26: "on
 *  / off button can be removed … make it be a online / offline indicator"
 *  and "sort machines by online / offline status on the left side menu";
 *  jsdom + testing-library). The order is this computer first, then the
 *  online computers by name, then the offline ones by name; the sign is a
 *  small dot by each name — green while the account's list saw the
 *  computer inside the heartbeat window, grey outside it — and it is read
 *  in ONE place, `seenLately`. Components receive data via props and report
 *  via callbacks. (The switch these boxes carried went with them:
 *  agent-first.test holds what a box still is.)
 *
 *  2026-12-27 (the website client): after the computers come the account's
 *  browsers — the owner on the website, a private-chat partner and never a
 *  machine — from a list of their own (`browserRows`), one tile each:
 *  "‹name› · website". */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import {
  MachinesRail,
  browserRows,
  machinesFromAccount,
  seenLately,
  type BrowserRow,
  type MachineRow,
} from "../components/MachinesRail";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountBrowser, AccountMachine } from "../types";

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
    expect(ACCOUNT_ONLINE_WINDOW_MS).toBe(150_000);
    expect(seenLately(NOW, NOW)).toBe(true);
    expect(seenLately(NOW - 149_999, NOW)).toBe(true);
    expect(seenLately(NOW - 150_000, NOW)).toBe(false);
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
    const laptop = machine("LAPTOP", 140_000);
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

/** 2026-12-27 (the website client): the owner signed in on the website is a
 *  browser of the account — a private-chat partner of this computer, and
 *  never a machine. The rail draws them AFTER the machines' boxes, from a
 *  list of their own (`browserRows`), one tile each: "‹name› · website". */
describe("browserRows — the account's browsers as rail rows (2026-12-27)", () => {
  /** Two peer ids of this chat, as the directory lists them: 52 characters,
   *  and — like every peer id of an Ed25519 key — both beginning
   *  "12D3KooW". */
  const ALICE = "12D3KooWCvneWQs8ikxsnenK2WF3oX7vDeLsXC4y3YcceCm8qahf";
  const OTHER = "12D3KooWRV4AtmcR2BqwjdNVvnkBYDu8Bq8SyNLga9c3nugk8i42";
  /** A browser as the directory lists it — "<user> (browser)" — seen
   *  `agoMs` before NOW (null: never). */
  const browser = (name: string, agoMs: number | null, peer: string = ALICE): AccountBrowser => ({
    peer,
    name,
    seen_at_ms: agoMs === null ? null : NOW - agoMs,
  });
  /** The browsers as rail rows, read at NOW. */
  const rows = (browsers: AccountBrowser[], selectedKey: string | null = null) =>
    browserRows(browsers, selectedKey, NOW);

  it("is called \"‹name› · website\": the directory's own \" (browser)\" comes off — exactly that, and only at the end", () => {
    expect(rows([browser("alice (browser)", 10_000)])[0].name).toBe("alice · website");
    // A name that merely carries the word — in another case, inside the
    // name, or with more after it — is the name, and stays whole.
    expect(rows([browser("Tablet (Browser)", 1_000)])[0].name).toBe("Tablet (Browser) · website");
    expect(rows([browser("my (browser) profile", 1_000)])[0].name).toBe("my (browser) profile · website");
    // One ending: the last one comes off, and the one before it is still
    // the name's to keep.
    expect(rows([browser("bob (browser) (browser)", 1_000)])[0].name).toBe("bob (browser) · website");
    // A name the directory wrote without it is shown as it is.
    expect(rows([browser("alice", 1_000)])[0].name).toBe("alice · website");
  });

  it("two browsers with one name — two tabs of one account — each says the LAST six characters of its peer id", () => {
    // Why the last six, and not the first: every peer id of this chat is
    // the id of an Ed25519 key, and every one of those begins "12D3KooW" —
    // so the first six characters are "12D3Ko" for every browser alike,
    // and could tell none from another. The last six are the id's own.
    expect([ALICE.slice(0, 6), OTHER.slice(0, 6)]).toEqual(["12D3Ko", "12D3Ko"]);
    const [a, b] = rows([
      browser("alice (browser)", 10_000, ALICE),
      browser("alice (browser)", 20_000, OTHER),
    ]);
    expect(a.name).toBe("alice m8qahf · website");
    expect(b.name).toBe("alice gk8i42 · website");
    // One name as SHOWN: a listing that writes one of them without the
    // directory's suffix says the same name, so both still say their id…
    expect(
      rows([browser("alice (browser)", 1_000, ALICE), browser("alice", 1_000, OTHER)]).map((r) => r.name),
    ).toEqual(["alice m8qahf · website", "alice gk8i42 · website"]);
    // …and a browser whose name is its own says nothing more, whoever else
    // shares a name.
    expect(
      rows([
        browser("alice (browser)", 1_000, ALICE),
        browser("alice (browser)", 1_000, OTHER),
        browser("bob (browser)", 1_000),
      ]).map((r) => r.name),
    ).toEqual(["alice m8qahf · website", "alice gk8i42 · website", "bob · website"]);
  });

  it("is addressed by its peer id, as the directory gives it — whole, and as cased", () => {
    expect(rows([browser("alice (browser)", 1_000)])[0].key).toBe(ALICE);
  });

  it("online by the rail's one rule: seen inside the heartbeat window — not on its edge, not outside it, never when never seen", () => {
    expect(ACCOUNT_ONLINE_WINDOW_MS).toBe(150_000);
    const out = rows([
      browser("a (browser)", 149_999),
      browser("b (browser)", 150_000),
      browser("c (browser)", 600_000),
      browser("d (browser)", null),
    ]);
    expect(out.map((r) => r.online)).toEqual([true, false, false, false]);
    // Read again later, with nothing kept: one that went quiet is offline
    // by itself.
    const tab = browser("a (browser)", 140_000);
    expect(browserRows([tab], null, NOW)[0].online).toBe(true);
    expect(browserRows([tab], null, NOW + 20_000)[0].online).toBe(false);
  });

  it("marks the picked browser — by its peer id — and only it", () => {
    const out = rows([browser("a (browser)", 1_000, ALICE), browser("b (browser)", 1_000, OTHER)], OTHER);
    expect(out.map((r) => r.active)).toEqual([false, true]);
    // A machine's key picks no browser.
    expect(rows([browser("a (browser)", 1_000, ALICE)], "11275e319b21a48c")[0].active).toBe(false);
  });

  it("keeps the directory's own order, and is no machine's row: nothing on it names an installation", () => {
    const out = rows([browser("zed (browser)", 600_000), browser("amy (browser)", 1_000)]);
    // Not the machines' order (online first, then by name): the owner asked
    // that of computers.
    expect(out.map((r) => r.name)).toEqual(["zed · website", "amy · website"]);
    // A machine's row IS an installation of the account — what its Update
    // and its Remove name. A browser's row has none, so neither can take it.
    for (const r of out) expect("installation" in r).toBe(false);
  });
});

describe("MachinesRail — the browsers' tiles, after the machines' (2026-12-27)", () => {
  const THIS_PC: MachineRow = row({ key: "self", name: "This PC", installation: "self" });
  const ALICE = "12D3KooWCvneWQs8ikxsnenK2WF3oX7vDeLsXC4y3YcceCm8qahf";
  const OTHER = "12D3KooWRV4AtmcR2BqwjdNVvnkBYDu8Bq8SyNLga9c3nugk8i42";
  const boxes = () => within(screen.getByRole("list")).getAllByRole("listitem");
  const sign = (box: HTMLElement) => box.querySelector(".dot");
  /** Two browsers as rail rows, read at NOW: one seen lately, one long
   *  ago. */
  const browsers = (selectedKey: string | null = null): BrowserRow[] =>
    browserRows(
      [
        { peer: ALICE, name: "alice (browser)", seen_at_ms: NOW - 10_000 },
        { peer: OTHER, name: "bob (browser)", seen_at_ms: NOW - 600_000 },
      ],
      selectedKey,
      NOW,
    );

  it("one tile per browser, after the last machine — the same box: the sign, and a name that opens", () => {
    const onPick = vi.fn();
    render(
      <MachinesRail
        machines={[row({ key: "1", name: "LAPTOP" }), row({ key: "2", name: "PHONE" })]}
        browsers={browsers()}
        thisMachine={THIS_PC}
        onPick={onPick}
      />,
    );
    expect(boxes().map((box) => box.querySelector(".rail-name")?.textContent)).toEqual([
      "This PC",
      "LAPTOP",
      "PHONE",
      "alice · website",
      "bob · website",
    ]);
    // The sign is read by the computer's own rule: on inside the window, off
    // outside it — and an offline name is dimmed, as an offline computer's is.
    expect(boxes().map((box) => sign(box)?.className)).toEqual([
      "dot on",
      "dot on",
      "dot on",
      "dot on",
      "dot off",
    ]);
    expect(boxes()[4].querySelector(".rail-name")?.className).toBe("rail-name offline");
    // The name is the tile's one control, and it opens by the peer id — as
    // the directory gives it.
    const alice = boxes()[3];
    expect(within(alice).getAllByRole("button").map((button) => button.textContent)).toEqual(["alice · website"]);
    fireEvent.click(within(alice).getByRole("button", { name: "alice · website" }));
    expect(onPick).toHaveBeenCalledTimes(1);
    expect(onPick).toHaveBeenCalledWith(ALICE);
  });

  it("the picked browser's box carries the accent edge, as a picked machine's does", () => {
    render(
      <MachinesRail
        machines={[row({ key: "1", name: "LAPTOP" })]}
        browsers={browsers(OTHER)}
        thisMachine={THIS_PC}
        onPick={vi.fn()}
      />,
    );
    // This computer, the machine, then the two browsers — the last of them
    // the picked one.
    expect(boxes().map((box) => box.className)).toEqual([
      "rail-box",
      "rail-box",
      "rail-box",
      "rail-box active",
    ]);
    expect(boxes()[3].querySelector(".rail-name")?.textContent).toBe("bob · website");
  });

  it("a browser's tile never calls itself a machine", () => {
    render(<MachinesRail machines={[]} browsers={browsers()} onPick={vi.fn()} />);
    const button = within(boxes()[0]).getByRole("button");
    // A machine's name says "Open this machine"; a browser's tile says what
    // it is in its name alone — and nothing more.
    expect(button.getAttribute("title") ?? "").not.toMatch(/machine/i);
  });

  it("with no browser listed, the rail is what it was — the machines, and nothing after them", () => {
    const { rerender } = render(
      <MachinesRail machines={[row({ key: "1", name: "LAPTOP" })]} thisMachine={THIS_PC} onPick={vi.fn()} />,
    );
    expect(screen.getByRole("list").textContent).toBe("This PCLAPTOP");
    rerender(
      <MachinesRail machines={[row({ key: "1", name: "LAPTOP" })]} browsers={[]} thisMachine={THIS_PC} onPick={vi.fn()} />,
    );
    expect(screen.getByRole("list").textContent).toBe("This PCLAPTOP");
  });
});
