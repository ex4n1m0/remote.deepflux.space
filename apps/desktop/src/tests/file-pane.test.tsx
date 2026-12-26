/** The Commander's panes, verbs and transfers (ADR-025, jsdom + testing-library):
 * sorting with folders first, the name filter, opening with Enter and a
 * double click, selecting with the keys, F5/F6 from the active pane to the
 * other (the machine key rides the args, in the right direction), F7/F8/F2,
 * the conflict dialog's resolutions, the transfers panel's rows and verbs,
 * a failed listing said in one line — and, found in review (2026-12-21):
 * a refresh of the folder on screen keeps what the person is doing, the
 * conflict dialog's destination size is the file already there, and a name
 * with a bidi control character is shown with a mark.
 *
 * The real api module over Tauri's test bridge (the account-gate doctrine):
 * every commander_* call is answered here and recorded. The Commander is
 * rendered directly — the App-level wiring (tabs, storage, the pushes) is
 * commander.test's subject. */
import { mockIPC } from "@tauri-apps/api/mocks";
import { afterEach, beforeEach, describe, expect, it } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { Commander } from "../components/Commander";
import { FilePane } from "../components/FilePane";
import { formatBytes, formatMs, joinPath, baseName, shownName } from "../components/commanderFormat";
import type { CommanderConflict, CommanderEntry, CommanderJob } from "../types";

const LAPTOP = "11275e319b21a48c";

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

const entry = (name: string, over: Partial<CommanderEntry> = {}): CommanderEntry => ({
  name,
  path: "C:\\" + name,
  kind: "file",
  sizeBytes: 10,
  modifiedMs: 1737600000000,
  hidden: false,
  system: false,
  ...over,
});
const dir = (name: string, over: Partial<CommanderEntry> = {}) =>
  entry(name, { kind: "dir", sizeBytes: null, ...over });

const C_ROOT = { path: "C:\\", label: "Windows (C:)", freeBytes: 1073741824, totalBytes: 2147483648 };

const baseEntries: CommanderEntry[] = [
  dir("Documents", { modifiedMs: 3000 }),
  dir("Zeta", { modifiedMs: 1000 }),
  entry("alpha.txt", { modifiedMs: 2000 }),
  entry("beta.log", { hidden: true, modifiedMs: 500 }),
];

/** The job the fixtures name; `over` bends its state and numbers. */
const job = (id: string, over: Partial<CommanderJob> = {}): CommanderJob => ({
  id,
  kind: "copy",
  srcMachine: null,
  dstMachine: LAPTOP,
  state: "transferring",
  items: ["C:\\big\\file.iso"],
  dstDir: "C:\\big",
  totalFiles: 10,
  doneFiles: 3,
  totalBytes: 5242880,
  doneBytes: 1572864,
  rateBytesPerSec: 262144,
  current: "C:\\big\\file.iso",
  via: null,
  error: null,
  createdMs: 1000,
  conflicts: [],
  ...over,
});

beforeEach(() => {
  calls.length = 0;
  answers = {
    commander_roots: () => [C_ROOT],
    commander_list: (args) => {
      const which = String(args.path);
      if (which === "C:\\") return { path: which, entries: baseEntries, truncated: false };
      return { path: which, entries: [entry("inner.txt", { path: which + "\\inner.txt" })], truncated: false };
    },
    commander_open: () => undefined,
    commander_copy: () => "job-new",
    commander_move: () => "job-new",
    commander_mkdir: (args) => String(args.path),
    commander_rename: (args) => String(args.path),
    commander_trash: () => ({ trashed: 2, destroyed: 0, failed: [] }),
    commander_trash_plan: () => ({ recycle: 2, destroy: 0 }),
    commander_resolve: () => undefined,
    commander_job_action: () => undefined,
  };
  installBridge();
});

afterEach(cleanup);

const mountLocal = () =>
  render(<Commander machine={null} localLabel="This computer" label="This computer" nameOf={(key) => key} jobs={[]} peers={[]} />);

const mountMachine = (jobs: CommanderJob[] = []) =>
  render(
    <Commander
      machine={LAPTOP}
      localLabel="This computer"
      label="LAPTOP"
      nameOf={(key) => (key === LAPTOP ? "LAPTOP" : key)}
      jobs={jobs}
      peers={[{ machine: LAPTOP, state: "ready", detail: null }]}
    />,
  );

const lists = async () => {
  const boxes = await screen.findAllByRole("listbox");
  expect(boxes).toHaveLength(2);
  return boxes;
};

const rowsOf = (box: HTMLElement) => within(box).getAllByRole("option");
/** A row's visible name (the cells together are the accessible name). */
const nameCell = (row: Element) => row.querySelector(".fpane-name-cell")!.textContent;
const rowNamed = (box: HTMLElement, name: string): HTMLElement => {
  const row = rowsOf(box).find((r) => nameCell(r) === name);
  expect(row, "a row named " + name).toBeTruthy();
  return row!;
}

describe("a pane's list", () => {
  it("the listing asked for last is the one shown: a slow answer to an earlier folder is dropped", async () => {
    answers.commander_list = (args) => {
      const which = String(args.path);
      if (which.endsWith("Documents")) {
        return new Promise((done) =>
          setTimeout(() => done({ path: which, entries: [entry("stale.txt")], truncated: false }), 150),
        );
      }
      return {
        path: which,
        entries: which === "C:\\" ? baseEntries : [entry("inner.txt", { path: which + "\\inner.txt" })],
        truncated: false,
      };
    };
    mountLocal();
    const [left] = await lists();
    fireEvent.doubleClick(rowNamed(left, "Documents"));
    expect(screen.getByText("Listing…")).toBeTruthy();
    // Somewhere else before that answer comes.
    const path = screen.getAllByLabelText("Path")[0];
    fireEvent.change(path, { target: { value: "C:\\Users" } });
    fireEvent.keyDown(path, { key: "Enter" });
    await waitFor(() => expect(nameCell(rowsOf(left)[0])).toBe("inner.txt"));
    await new Promise((done) => setTimeout(done, 300));
    expect(rowsOf(left).map((row) => nameCell(row))).toEqual(["inner.txt"]);
    expect((screen.getAllByLabelText("Path")[0] as HTMLInputElement).value).toBe("C:\\Users");
    expect(screen.queryByText("stale.txt")).toBeNull();
    expect(screen.queryByText("Listing…")).toBeNull();
  });

  it("a folder with more rows than one listing shows says so", async () => {
    answers.commander_list = (args) => ({ path: String(args.path), entries: baseEntries, truncated: true });
    mountLocal();
    await lists();
    expect(screen.getAllByText("This folder has more items than one listing shows; the rest are not listed.")).toHaveLength(2);
  });

  it("folders first, then files, by the sorted column; hidden rows stay out until the switch", async () => {
    mountLocal();
    const [left] = await lists();
    const names = rowsOf(left).map((row) => nameCell(row));
    expect(names).toEqual(["Documents", "Zeta", "alpha.txt"]);
    // The "Hidden files" switch brings the dimmed rows in.
    fireEvent.click(screen.getAllByLabelText("Hidden files")[0]);
    expect(rowsOf(left).map((row) => nameCell(row))).toEqual(["Documents", "Zeta", "alpha.txt", "beta.log"]);
    expect(rowsOf(left)[3].className).toContain("dim");
  });

  it("clicking a column header sorts by it, folders always first", async () => {
    mountLocal();
    const [left] = await lists();
    const head = left.parentElement!.parentElement as HTMLElement;
    // Modified, ascending: Zeta is the oldest folder, alpha the middle file.
    fireEvent.click(within(head).getByRole("button", { name: /^Modified/ }));
    expect(rowsOf(left).map((row) => nameCell(row))).toEqual(["Zeta", "Documents", "alpha.txt"]);
    // Descending: the folders flip among themselves, still above the files.
    fireEvent.click(within(head).getByRole("button", { name: /^Modified/ }));
    expect(rowsOf(left).map((row) => nameCell(row))).toEqual(["Documents", "Zeta", "alpha.txt"]);
  });

  it("the name filter keeps only the matching rows — and says so when nothing matches", async () => {
    mountLocal();
    const [left] = await lists();
    fireEvent.change(screen.getAllByLabelText("Name filter")[0], { target: { value: "doc" } });
    expect(rowsOf(left).map((row) => nameCell(row))).toEqual(["Documents"]);
    fireEvent.change(screen.getAllByLabelText("Name filter")[0], { target: { value: "zzz" } });
    expect(screen.getAllByText("No matches").length).toBeGreaterThanOrEqual(1);
    expect(within(left).queryByRole("option")).toBeNull();
  });

  it("Enter opens the folder at the cursor, a double click does too; a file on this computer opens with the shell", async () => {
    mountLocal();
    const [left] = await lists();
    fireEvent.click(rowNamed(left, "Documents"));
    fireEvent.keyDown(left, { key: "Enter" });
    await waitFor(() =>
      expect(calls.some((c) => c.cmd === "commander_list" && c.args.path === "C:\\Documents")).toBe(true),
    );
    // Not at a root any more: the `..` row is there and goes up.
    const uprow = await screen.findAllByText("..");
    fireEvent.click(uprow[0]);
    await waitFor(() =>
      expect(calls.some((c) => c.cmd === "commander_list" && c.args.path === "C:\\")).toBe(true),
    );
    // A file: commander_open.
    const boxes = await screen.findAllByRole("listbox");
    fireEvent.dblClick(rowNamed(boxes[0], "alpha.txt"));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_open" && c.args.path === "C:\\alpha.txt")).toBe(true));
  });

  it("the keys select: arrows move, Insert toggles and steps, Esc clears, and the status line counts", async () => {
    mountLocal();
    const [left] = await lists();
    const status = () => screen.getAllByText(/selected/)[0].textContent;
    fireEvent.keyDown(left, { key: "ArrowDown" });
    expect(rowsOf(left)[0].getAttribute("aria-selected")).toBe("true");
    // Insert toggles the row at the cursor OFF and steps down…
    fireEvent.keyDown(left, { key: "Insert" });
    expect(rowsOf(left)[0].getAttribute("aria-selected")).toBe("false");
    // …and the next one ON, keeping what is behind it.
    fireEvent.keyDown(left, { key: "Insert" });
    expect(rowsOf(left)[1].getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(left, { key: "Insert" });
    expect(status()).toBe("2 selected · 1.0 GB free of 2.0 GB");
    fireEvent.keyDown(left, { key: "Home" });
    expect(rowsOf(left)[0].getAttribute("aria-selected")).toBe("true");
    expect(rowsOf(left)[1].getAttribute("aria-selected")).toBe("false");
    fireEvent.keyDown(left, { key: "End" });
    expect(rowsOf(left)[2].getAttribute("aria-selected")).toBe("true");
    fireEvent.keyDown(left, { key: "Escape" });
    expect(status()).toBe("0 selected · 1.0 GB free of 2.0 GB");
    fireEvent.keyDown(left, { key: "a", ctrlKey: true });
    expect(rowsOf(left).every((row) => row.getAttribute("aria-selected") === "true")).toBe(true);
    expect(status()).toBe("3 selected · 1.0 GB free of 2.0 GB");
  });

  it("a listing that fails is one readable line in the pane, not a bare rejection", async () => {
    mountLocal();
    answers.commander_list = () => Promise.reject(new Error("that machine is offline right now"));
    const [left] = await lists();
    expect((await screen.findAllByRole("alert"))[0].textContent).toBe("that machine is offline right now");
    expect(left.querySelectorAll("[role='option']")).toHaveLength(0);
  });

  it("a name with a bidi control character is shown with a visible mark in its place — and the real name is what goes to Rust", async () => {
    // "invoice\u202Efdp.exe" reads as "invoiceexe.pdf" on screen: the
    // control is invisible, and reverses what follows it. With a mark it
    // reads as the name it is.
    const disguised = "invoice\u202Efdp.exe";
    answers.commander_list = (args) => ({
      path: String(args.path),
      entries: [...baseEntries, entry(disguised)],
      truncated: false,
    });
    mountLocal();
    const [left] = await lists();
    const cell = within(left).getByText("invoice\u25D9fdp.exe");
    expect(cell.textContent).not.toContain("\u202E");
    // The rename box holds the real characters — and so does the call.
    fireEvent.click(cell.closest("[role='option']") as HTMLElement);
    fireEvent.keyDown(left, { key: "F2" });
    const input = screen.getByLabelText("New name") as HTMLInputElement;
    expect(input.value).toBe(disguised);
    fireEvent.change(input, { target: { value: "renamed.txt" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_rename")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_rename")!.args).toEqual({
      path: "C:\\" + disguised,
      newName: "renamed.txt",
      machine: undefined,
    });
  });

  it("a path is shown the same way: the crumb of a folder whose name carries one", async () => {
    const folder = "Docs\u202Eswd";
    answers.commander_list = (args) => {
      const which = String(args.path);
      return { path: which, entries: which === "C:\\" ? [dir(folder)] : [], truncated: false };
    };
    mountLocal();
    const [left] = await lists();
    fireEvent.doubleClick(within(left).getByText("Docs\u25D9swd"));
    const pane = left.closest(".fpane") as HTMLElement;
    const crumb = await within(pane).findByRole("button", { name: "Docs\u25D9swd" });
    expect(crumb.title).toBe("C:\\Docs\u25D9swd");
    expect(pane.querySelector(".fpane-crumbs")!.textContent).not.toContain("\u202E");
  });
});

describe("listing the same folder again — the Refresh button, a verb that changed it, a job landing bytes in it", () => {
  // `C:\` answers whatever is on disk, so a test can change what a refresh
  // brings back (the other folders: one file).
  let onDisk: CommanderEntry[];
  const answer = (args: Record<string, unknown>) => {
    const which = String(args.path);
    return which === "C:\\"
      ? { path: which, entries: onDisk, truncated: false }
      : { path: which, entries: [entry("inner.txt", { path: which + "\\inner.txt" })], truncated: false };
  };
  /** The listings asked of `C:\` (both panes show it: two to begin with). */
  const listings = () => calls.filter((c) => c.cmd === "commander_list" && c.args.path === "C:\\").length;
  const selected = (box: HTMLElement) =>
    rowsOf(box).filter((row) => row.getAttribute("aria-selected") === "true").map(nameCell);
  /** The row the cursor is on, or null when it is on none. */
  const cursorOn = (box: HTMLElement) => {
    const row = rowsOf(box).find((r) => r.classList.contains("cursor"));
    return row ? nameCell(row) : null;
  };
  /** The left pane of `C:\`, with alpha.txt selected alone and its rename
   * box open (typed "gamma.txt"), the cursor on Zeta, and a path half-typed
   * in the path box. (A row under rename has no name text — its cell holds
   * the box — so tests reach alpha.txt's row through the box.) */
  const setUp = async () => {
    mountLocal();
    const [left] = await lists();
    fireEvent.click(rowNamed(left, "alpha.txt"));
    // Ctrl+click takes Zeta into the selection and gives it back: alpha.txt
    // is selected alone, and the cursor is on Zeta.
    fireEvent.click(rowNamed(left, "Zeta"), { ctrlKey: true });
    fireEvent.click(rowNamed(left, "Zeta"), { ctrlKey: true });
    fireEvent.keyDown(left, { key: "F2" });
    const rename = screen.getByLabelText("New name") as HTMLInputElement;
    fireEvent.change(rename, { target: { value: "gamma.txt" } });
    const path = screen.getAllByLabelText("Path")[0] as HTMLInputElement;
    fireEvent.change(path, { target: { value: "C:\\Us" } });
    return { left, rename, path };
  };
  /** The left pane's Refresh button: "List this folder again". */
  const refresh = () => fireEvent.click(screen.getAllByRole("button", { name: "Refresh" })[0]);

  beforeEach(() => {
    onDisk = baseEntries;
    answers.commander_list = answer;
  });

  it("keeps what the person is doing: the selection, the cursor on its own row, the rename box with its text, and the half-typed path", async () => {
    const { left, rename, path } = await setUp();
    const alpha = rename.closest(".fpane-row") as HTMLElement;
    expect(alpha.getAttribute("aria-selected")).toBe("true");
    expect(cursorOn(left)).toBe("Zeta");
    // A folder arrives meanwhile (a job's bytes landing here). It sorts
    // above Zeta, so Zeta — the cursor's row, and the Shift+click anchor's —
    // moves down one.
    onDisk = [dir("Aardvark"), ...baseEntries];
    const before = listings();
    refresh();
    // Listed again…
    await waitFor(() => expect(listings()).toBeGreaterThan(before));
    await waitFor(() => expect(rowsOf(left).map(nameCell)).toEqual(["Aardvark", "Documents", "Zeta", ""]));
    // …and what was being done is still being done. The very same rename
    // box, still on its row, with its text — not closed and opened again…
    expect(screen.getByLabelText("New name")).toBe(rename);
    expect(rename.closest(".fpane-row")).toBe(alpha);
    expect(rename.value).toBe("gamma.txt");
    // …which is still the one selected row (the row under rename has no
    // name text, so it shows here as the empty name)…
    expect(selected(left)).toEqual([""]);
    expect(alpha.getAttribute("aria-selected")).toBe("true");
    expect(screen.getAllByText(/^1 selected/)).toHaveLength(1);
    // …with the cursor on Zeta, and the path as it was typed.
    expect(cursorOn(left)).toBe("Zeta");
    expect(path.value).toBe("C:\\Us");
    // The Shift+click anchor followed its row down one. A Shift+click on
    // Aardvark takes the range down to Zeta, now third: three rows. From
    // the anchor's old place (second — Documents now) it would be two.
    fireEvent.click(rowNamed(left, "Aardvark"), { shiftKey: true });
    expect(selected(left)).toEqual(["Aardvark", "Documents", "Zeta"]);
    expect(alpha.getAttribute("aria-selected")).toBe("false");
  });

  it("a row the new listing no longer has goes — out of the selection, from under the cursor, and its rename box with it; the path draft stays", async () => {
    const { left, path } = await setUp();
    // alpha.txt is gone (moved away, renamed elsewhere): its selection and
    // its rename box go with it. The cursor is on another row, and stays.
    onDisk = baseEntries.filter((e) => e.name !== "alpha.txt");
    refresh();
    await waitFor(() => expect(screen.queryByLabelText("New name")).toBeNull());
    expect(selected(left)).toEqual([]);
    expect(cursorOn(left)).toBe("Zeta");
    expect(path.value).toBe("C:\\Us");
    // Then Zeta goes too: nothing is under the cursor.
    onDisk = baseEntries.filter((e) => e.name !== "alpha.txt" && e.name !== "Zeta");
    refresh();
    await waitFor(() => expect(rowsOf(left).map(nameCell)).toEqual(["Documents"]));
    expect(selected(left)).toEqual([]);
    expect(cursorOn(left)).toBeNull();
    expect(screen.queryByLabelText("New name")).toBeNull();
    expect(path.value).toBe("C:\\Us");
    // …and they STAY gone. A row that is back in the listing is a row like
    // any other: not selected from nowhere, no rename box opened on it with
    // its old text (which would also leave the pane's keys and F2 dead).
    onDisk = baseEntries.filter((e) => e.name !== "Zeta");
    refresh();
    await waitFor(() => expect(rowsOf(left).map(nameCell)).toEqual(["Documents", "alpha.txt"]));
    expect(selected(left)).toEqual([]);
    expect(screen.queryByLabelText("New name")).toBeNull();
    expect(cursorOn(left)).toBeNull();
    expect(path.value).toBe("C:\\Us");
  });

  it("where the person moved WHILE the listing was on its way is where the cursor stays — a listing from another computer takes seconds", async () => {
    let slow = false;
    answers.commander_list = (args) => {
      const listing = answer(args);
      return slow ? new Promise((done) => setTimeout(() => done(listing), 150)) : listing;
    };
    mountLocal();
    const [left] = await lists();
    fireEvent.click(rowNamed(left, "alpha.txt"));
    expect(cursorOn(left)).toBe("alpha.txt");
    expect(selected(left)).toEqual(["alpha.txt"]);
    onDisk = [dir("Aardvark"), ...baseEntries];
    slow = true;
    const before = listings();
    refresh();
    await waitFor(() => expect(listings()).toBeGreaterThan(before));
    // Asked for, not yet answered: the person moves up to Zeta.
    fireEvent.keyDown(left, { key: "ArrowUp" });
    expect(cursorOn(left)).toBe("Zeta");
    expect(selected(left)).toEqual(["Zeta"]);
    // The answer lands — with the cursor where the person put it, on its
    // row's new place (third now), not where it was when the list was asked.
    await waitFor(() => expect(rowsOf(left).map(nameCell)).toEqual(["Aardvark", "Documents", "Zeta", "alpha.txt"]));
    slow = false;
    expect(cursorOn(left)).toBe("Zeta");
    expect(selected(left)).toEqual(["Zeta"]);
  });

  it("another folder still starts clean: nothing selected, no cursor, no rename box, and the path box showing that folder", async () => {
    const { left, path } = await setUp();
    fireEvent.doubleClick(rowNamed(left, "Documents"));
    await waitFor(() => expect(nameCell(rowsOf(left)[0])).toBe("inner.txt"));
    expect(selected(left)).toEqual([]);
    expect(cursorOn(left)).toBeNull();
    expect(screen.queryByLabelText("New name")).toBeNull();
    expect(path.value).toBe("C:\\Documents");
  });

  it("a pane that moves to another machine starts clean, at the same path: one machine's rows are not kept as the other's", async () => {
    // The app keys each Commander tab's surface, so a pane does not change
    // machine today — but the pane allows it, and `C:\` is `C:\` on both.
    const OTHER = "0f0f0f0f0f0f0f0f";
    answers.commander_list = (args) => {
      const which = String(args.path);
      const entries = args.machine === OTHER ? baseEntries.filter((e) => e.name !== "Zeta") : baseEntries;
      return { path: which, entries, truncated: false };
    };
    const props = { label: "LAPTOP", active: true, onActivate: () => undefined, onContext: () => undefined, peer: null };
    const { rerender, container } = render(<FilePane machine={LAPTOP} {...props} />);
    const box = () => container.querySelector("[role='listbox']") as HTMLElement;
    await waitFor(() => expect(rowsOf(box()).map(nameCell)).toContain("alpha.txt"));
    fireEvent.click(rowNamed(box(), "alpha.txt"));
    expect(selected(box())).toEqual(["alpha.txt"]);
    expect(cursorOn(box())).toBe("alpha.txt");
    rerender(<FilePane machine={OTHER} {...props} />);
    // The other machine's listing is up (it has no Zeta)…
    await waitFor(() => expect(rowsOf(box()).map(nameCell)).toEqual(["Documents", "alpha.txt"]));
    // …and nothing of the first machine's is kept for it.
    expect(selected(box())).toEqual([]);
    expect(cursorOn(box())).toBeNull();
  });
});

describe("the function keys", () => {
  it("F5 copies FROM the active pane TO the other — local to local", async () => {
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F5" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_copy")).toBe(true));
    const call = calls.find((c) => c.cmd === "commander_copy")!;
    expect(call.args.args).toEqual({
      srcMachine: undefined,
      srcPaths: ["C:\\alpha.txt"],
      dstMachine: undefined,
      dstDir: "C:\\",
    });
  });

  it("F5 from the left pane of a machine tab names the machines in the right direction", async () => {
    mountMachine();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F5" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_copy")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_copy")!.args.args).toEqual({
      srcMachine: undefined,
      srcPaths: ["C:\\alpha.txt"],
      dstMachine: LAPTOP,
      dstDir: "C:\\",
    });
  });

  it("F6 from the right (remote) pane moves back to this computer", async () => {
    mountMachine();
    const boxes = await lists();
    // The remote pane's listing answered: pick its file, make it active, F6.
    await waitFor(() => expect(rowsOf(boxes[1]).length).toBeGreaterThan(0));
    fireEvent.pointerDown(boxes[1].closest(".fpane") as HTMLElement);
    fireEvent.click(rowNamed(boxes[1], "alpha.txt"));
    fireEvent.keyDown(boxes[1], { key: "F6" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_move")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_move")!.args.args).toEqual({
      srcMachine: LAPTOP,
      srcPaths: ["C:\\alpha.txt"],
      dstMachine: undefined,
      dstDir: "C:\\",
    });
  });

  it("a file on another computer does not open from here", async () => {
    mountMachine();
    const boxes = await lists();
    await waitFor(() => expect(rowsOf(boxes[1]).length).toBeGreaterThan(0));
    fireEvent.dblClick(rowNamed(boxes[1], "alpha.txt"));
    expect(calls.some((c) => c.cmd === "commander_open")).toBe(false);
  });

  it("F7 makes a folder in the active pane and refreshes it", async () => {
    mountLocal();
    const boxes = await lists();
    fireEvent.keyDown(boxes[0], { key: "F7" });
    const dialog = screen.getByRole("dialog", { name: "New folder" });
    fireEvent.change(within(dialog).getByLabelText("Name"), { target: { value: "New folder" } });
    fireEvent.click(within(dialog).getByRole("button", { name: "Create" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_mkdir")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_mkdir")!.args).toEqual({
      path: "C:\\New folder",
      machine: undefined,
    });
    // The pane listed again afterwards.
    await waitFor(() =>
      expect(calls.filter((c) => c.cmd === "commander_list" && c.args.path === "C:\\").length).toBeGreaterThanOrEqual(3),
    );
  });

  it("F8 asks first, then moves the selection to the Recycle Bin", async () => {
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    // Ctrl+click adds the folder: two items, in list order.
    fireEvent.click(rowNamed(boxes[0], "Documents"), { ctrlKey: true });
    fireEvent.keyDown(boxes[0], { key: "F8" });
    const dialog = await screen.findByRole("dialog", { name: "Move to the Recycle Bin" });
    expect(within(dialog).getByRole("heading", { name: "Move 2 items to the Recycle Bin?" })).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Move to the Recycle Bin" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_trash")).toBe(true));
    const call = calls.find((c) => c.cmd === "commander_trash")!;
    expect(call.args.paths).toEqual(["C:\\Documents", "C:\\alpha.txt"]);
    expect(call.args.machine).toBeUndefined();
    // The pane listed again afterwards.
    await waitFor(() =>
      expect(calls.filter((c) => c.cmd === "commander_list" && c.args.path === "C:\\").length).toBeGreaterThanOrEqual(3),
    );
  });

  it("where the plan says the Bin is off, the question says deleted for good (owner, 2026-12-22)", async () => {
    answers.commander_trash_plan = () => ({ recycle: 0, destroy: 2 });
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.click(rowNamed(boxes[0], "Documents"), { ctrlKey: true });
    fireEvent.keyDown(boxes[0], { key: "F8" });
    const dialog = await screen.findByRole("dialog", { name: "Delete items" });
    expect(within(dialog).getByRole("heading", { name: "Delete 2 items for good?" })).toBeTruthy();
    expect(within(dialog).getByText(/deleted for good — nothing brings them back/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Delete for good" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_trash")).toBe(true));
  });

  it("a mixed plan says both halves, and one item is said as one item", async () => {
    answers.commander_trash_plan = () => ({ recycle: 1, destroy: 1 });
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.click(rowNamed(boxes[0], "Documents"), { ctrlKey: true });
    fireEvent.keyDown(boxes[0], { key: "F8" });
    const dialog = await screen.findByRole("dialog", { name: "Delete items" });
    expect(
      within(dialog).getByRole("heading", { name: "Move 1 item to the Recycle Bin and delete 1 item for good?" }),
    ).toBeTruthy();
    expect(within(dialog).getByText(/for 1 item of them/)).toBeTruthy();
    fireEvent.click(within(dialog).getByRole("button", { name: "Move and delete" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_trash")).toBe(true));
  });

  it("a computer whose app cannot answer the plan gets the old question", async () => {
    answers.commander_trash_plan = () => {
      throw new Error("unknown op");
    };
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F8" });
    const dialog = await screen.findByRole("dialog", { name: "Move to the Recycle Bin" });
    expect(within(dialog).getByRole("heading", { name: "Move 1 item to the Recycle Bin?" })).toBeTruthy();
  });

  it("a delete Windows took beyond the plan is said after it", async () => {
    answers.commander_trash_plan = () => ({ recycle: 2, destroy: 0 });
    answers.commander_trash = () => ({ trashed: 1, destroyed: 1, failed: [] });
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.click(rowNamed(boxes[0], "Documents"), { ctrlKey: true });
    fireEvent.keyDown(boxes[0], { key: "F8" });
    const dialog = await screen.findByRole("dialog", { name: "Move to the Recycle Bin" });
    fireEvent.click(within(dialog).getByRole("button", { name: "Move to the Recycle Bin" }));
    await waitFor(() =>
      expect(
        screen.getByText(/Windows deleted 1 item for good instead of recycling it/),
      ).toBeTruthy(),
    );
  });

  it("F2 renames the one selected item inline, and the pane lists again", async () => {
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F2" });
    const input = screen.getByLabelText("New name") as HTMLInputElement;
    expect(input.value).toBe("alpha.txt");
    fireEvent.change(input, { target: { value: "gamma.txt" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_rename")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_rename")!.args).toEqual({
      path: "C:\\alpha.txt",
      newName: "gamma.txt",
      machine: undefined,
    });
    await waitFor(() =>
      expect(calls.filter((c) => c.cmd === "commander_list" && c.args.path === "C:\\").length).toBeGreaterThanOrEqual(3),
    );
  });

  it("the right-click menu offers the same verbs, and Copy path", async () => {
    mountLocal();
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.contextMenu(boxes[0]);
    const menu = screen.getByRole("menu", { name: "File actions" });
    expect(within(menu).getByRole("menuitem", { name: "Copy to the other pane (F5)" })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: "Move to the other pane (F6)" })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: "New folder (F7)" })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: "To the Recycle Bin (F8)" })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: "Rename (F2)" })).toBeTruthy();
    expect(within(menu).getByRole("menuitem", { name: "Copy path" })).toBeTruthy();
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Copy to the other pane (F5)" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_copy")).toBe(true));
    expect(screen.queryByRole("menu", { name: "File actions" })).toBeNull();
  });

  it("the pane's chip words the channel, and Retry asks again", async () => {
    mountMachine();
    const boxes = await lists();
    expect(screen.getAllByText("Ready").length).toBe(1);
    const pane = boxes[1].closest(".fpane") as HTMLElement;
    fireEvent.click(within(pane).getByRole("button", { name: "Retry" }));
    await waitFor(() =>
      expect(calls.filter((c) => c.cmd === "commander_list" && c.args.machine === LAPTOP).length).toBeGreaterThanOrEqual(2),
    );
  });
});

describe("the transfers panel", () => {
  it("a working job: the ways, the words, the progress by bytes, Pause and Cancel", () => {
    render(<Commander machine={null} localLabel="This computer" label="This computer" nameOf={(key) => (key === LAPTOP ? "LAPTOP" : key)} jobs={[job("job-2")]} peers={[]} />);
    expect(screen.getByText("Copy")).toBeTruthy();
    expect(screen.getByText("This computer → LAPTOP")).toBeTruthy();
    expect(screen.getByText("Transferring…")).toBeTruthy();
    expect(screen.getByText("3/10 files · 1.5 MB of 5.0 MB · 256.0 KB/s · C:\\big\\file.iso")).toBeTruthy();
    expect(screen.getByRole("progressbar").getAttribute("aria-valuenow")).toBe("30");
    fireEvent.click(screen.getByRole("button", { name: "Pause" }));
    expect(calls.some((c) => c.cmd === "commander_job_action" && c.args.jobId === "job-2" && c.args.action === "pause")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(calls.some((c) => c.cmd === "commander_job_action" && c.args.jobId === "job-2" && c.args.action === "cancel")).toBe(true);
  });

  it("a paused job resumes; finished jobs can go; Clear finished removes them", () => {
    const jobs = [
      job("job-p", { state: "paused" }),
      job("job-d", { state: "done", doneFiles: 10, doneBytes: 5242880, rateBytesPerSec: null, current: null }),
      job("job-f", { state: "failed", error: "the relay refused the ticket" }),
    ];
    render(<Commander machine={null} localLabel="This computer" label="This computer" nameOf={(key) => (key === LAPTOP ? "LAPTOP" : key)} jobs={jobs} peers={[]} />);
    fireEvent.click(screen.getByRole("button", { name: "Resume" }));
    expect(calls.some((c) => c.args.jobId === "job-p" && c.args.action === "resume")).toBe(true);
    fireEvent.click(screen.getAllByRole("button", { name: "Retry" })[0]);
    expect(calls.some((c) => c.args.jobId === "job-f" && c.args.action === "retry")).toBe(true);
    expect(screen.getByRole("alert")).toBeTruthy();
    fireEvent.click(screen.getAllByRole("button", { name: "Remove" })[0]);
    expect(calls.some((c) => c.args.jobId === "job-d" && c.args.action === "remove")).toBe(true);
    fireEvent.click(screen.getByRole("button", { name: "Clear finished" }));
    expect(calls.some((c) => c.args.jobId === "job-f" && c.args.action === "remove")).toBe(true);
  });

  it("the panel folds away and back", async () => {
    render(<Commander machine={null} localLabel="This computer" label="This computer" nameOf={(key) => key} jobs={[job("job-2")]} peers={[]} />);
    fireEvent.click(screen.getByRole("button", { name: "Transfers (1)" }));
    expect(screen.queryByText("Transferring…")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Transfers (1)" }));
    expect(screen.getByText("Transferring…")).toBeTruthy();
  });
});

describe("the conflict dialog (a waiting job)", () => {
  const waiting = job("job-1", {
    state: "waiting",
    conflicts: [
      { id: "c1", relPath: "docs\\report.docx", sizeBytes: 2048, srcModifiedMs: 1737600000000, dstModifiedMs: 1737500000000 },
    ],
  });

  it("asks with the name, the destination, the sizes and dates; a decision resolves it — for all, when told", async () => {
    mountMachine([waiting]);
    const dialog = await screen.findByRole("dialog");
    expect(within(dialog).getByRole("heading", { name: "«report.docx» already exists on LAPTOP" })).toBeTruthy();
    // The copy's size and date are said of the copy. This answer does not
    // know the size of the file already there, so none is said of it — only
    // its date.
    expect(within(dialog).getByText("2.0 KB · changed " + formatMs(1737600000000))).toBeTruthy();
    expect(within(dialog).getByText("changed " + formatMs(1737500000000))).toBeTruthy();
    expect(within(dialog).getByLabelText("Do this for all remaining items")).toBeTruthy();
    // The dialog ignores a press in its first moment (a double-click's
    // second press would answer the NEXT question), so a test that means
    // its press waits that moment out.
    await new Promise((resolve) => setTimeout(resolve, 300));
    fireEvent.click(within(dialog).getByLabelText("Do this for all remaining items"));
    fireEvent.click(within(dialog).getByRole("button", { name: "Keep both" }));
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_resolve")).toBe(true));
    expect(calls.find((c) => c.cmd === "commander_resolve")!.args).toEqual({
      jobId: "job-1",
      resolution: "keepBoth",
      applyToAll: true,
    });
  });

  it("focus lands on Keep both, never on Overwrite; Overwrite resolves plain; Tab stays in the dialog", async () => {
    mountMachine([waiting]);
    const dialog = await screen.findByRole("dialog");
    // Enter alone keeps both: the way that loses nothing.
    expect(document.activeElement).toBe(within(dialog).getByRole("button", { name: "Keep both" }));
    expect(within(dialog).getByRole("button", { name: "Overwrite" }).className).toContain("danger");
    // Past the double-click guard (the test above says why).
    await new Promise((resolve) => setTimeout(resolve, 300));
    fireEvent.click(within(dialog).getByRole("button", { name: "Overwrite" }));
    await waitFor(() =>
      expect(calls.some((c) => c.args.jobId === "job-1" && c.args.resolution === "overwrite" && c.args.applyToAll === false)).toBe(true),
    );
    // Focus trapped: Tab from the last control comes back round to the first
    // (the apply-to-all checkbox), Shift+Tab from it goes to the last — none
    // of it leaves the dialog.
    const checkbox = within(dialog).getByLabelText("Do this for all remaining items");
    const buttons = within(dialog).getAllByRole("button");
    const last = buttons[buttons.length - 1];
    last.focus();
    fireEvent.keyDown(last, { key: "Tab" });
    expect(document.activeElement).toBe(checkbox);
    fireEvent.keyDown(checkbox, { key: "Tab", shiftKey: true });
    expect(document.activeElement).toBe(last);
  });

  it("Esc puts the question aside — the job keeps waiting, and its row offers it again; only Cancel job ends it", async () => {
    mountMachine([waiting]);
    const dialog = await screen.findByRole("dialog");
    fireEvent.keyDown(dialog, { key: "Escape" });
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(calls.some((c) => c.cmd === "commander_job_action")).toBe(false);
    expect(screen.getByText("Waiting for a decision")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Decide" }));
    expect(await screen.findByRole("dialog")).toBeTruthy();
    // "Decide later" is the same thing by the button.
    fireEvent.click(within(screen.getByRole("dialog")).getByRole("button", { name: "Decide later" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    expect(calls.some((c) => c.cmd === "commander_job_action")).toBe(false);
    fireEvent.click(screen.getByRole("button", { name: "Decide" }));
    fireEvent.click(within(await screen.findByRole("dialog")).getByRole("button", { name: "Cancel job" }));
    await waitFor(() =>
      expect(calls.some((c) => c.cmd === "commander_job_action" && c.args.jobId === "job-1" && c.args.action === "cancel")).toBe(true),
    );
  });

  it("why a job waits for a machine is a state, said in the muted line — not an error", () => {
    const waitingFor = job("job-w", {
      state: "connecting",
      error: "Waiting for the other computer: That computer is not connected to the relay right now",
      current: null,
      rateBytesPerSec: null,
    });
    render(<Commander machine={null} localLabel="This computer" label="This computer" nameOf={(key) => key} jobs={[waitingFor]} peers={[]} />);
    expect(screen.getByText("Connecting…")).toBeTruthy();
    expect(screen.getByText("Waiting for the other computer: That computer is not connected to the relay right now")).toBeTruthy();
    expect(screen.queryByRole("alert")).toBeNull();
    expect(screen.getByRole("progressbar").getAttribute("aria-label")).toBe("Copy from This computer to 11275e319b21a48c");
  });

  // The size the question is about is the one that would be overwritten.
  // `sizeBytes` is the copy's (the source's); `existingBytes` is the file
  // already at the destination — null when Rust could not read it, and
  // absent from a Rust before the field.
  it.each([
    [20, "20 B · "],
    [0, "0 B · "],
    [null, ""],
    [undefined, ""],
  ])("the size on the destination line is the file already there (existingBytes %s), never the copy's", async (existingBytes, size) => {
    const conflict: CommanderConflict = {
      id: "c1",
      relPath: "docs\\report.docx",
      sizeBytes: 10,
      srcModifiedMs: 1737600000000,
      dstModifiedMs: 1737500000000,
      ...(existingBytes === undefined ? {} : { existingBytes }),
    };
    mountMachine([job("job-1", { state: "waiting", conflicts: [conflict] })]);
    const dialog = await screen.findByRole("dialog");
    const [copy, there] = Array.from(dialog.querySelectorAll("dd"));
    expect(there!.textContent).toBe(size + "changed " + formatMs(1737500000000));
    expect(there!.textContent).not.toContain("10 B");
    expect(copy!.textContent).toBe("10 B · changed " + formatMs(1737600000000));
  });

  it("a name with a bidi control character is asked about with a visible mark — in the heading and in the dialog's name", async () => {
    const disguised = job("job-1", {
      state: "waiting",
      conflicts: [
        { id: "c1", relPath: "docs\\invoice\u202Efdp.exe", sizeBytes: 10, srcModifiedMs: 1737600000000, dstModifiedMs: 1737500000000 },
      ],
    });
    mountMachine([disguised]);
    const dialog = await screen.findByRole("dialog");
    expect(dialog.getAttribute("aria-label")).toBe("A file of that name is already there: invoice\u25D9fdp.exe");
    expect(dialog.textContent).not.toContain("\u202E");
    expect(within(dialog).getByRole("heading", { name: "«invoice\u25D9fdp.exe» already exists on LAPTOP" })).toBeTruthy();
  });
});

describe("the words and shapes the panes show", () => {
  it("sizes, dates, rates and paths", () => {
    expect(formatBytes(null)).toBe("—");
    expect(formatBytes(512)).toBe("512 B");
    expect(formatBytes(1536)).toBe("1.5 KB");
    expect(formatBytes(5242880)).toBe("5.0 MB");
    expect(formatBytes(1073741824)).toBe("1.0 GB");
    expect(formatBytes(1099511627776)).toBe("1.0 TB");
    expect(formatMs(1737600000000)).toMatch(/^\d{4}-\d{2}-\d{2} \d{2}:\d{2}$/);
    expect(joinPath("C:\\", "x")).toBe("C:\\x");
    expect(joinPath("C:\\Users", "x")).toBe("C:\\Users\\x");
    expect(baseName("C:\\a\\b.txt")).toBe("b.txt");
    expect(baseName("report.docx")).toBe("report.docx");
  });

  it("a name or a path with a bidi control character is shown with a mark where each one was; anything else is as it is", () => {
    expect(shownName("invoice\u202Efdp.exe")).toBe("invoice\u25D9fdp.exe");
    // Every control: the embeddings and overrides, the isolates, the two
    // direction marks and the Arabic one.
    expect(shownName("a\u202Ab\u202Bc\u202Cd\u202De\u2066f\u2067g\u2068h\u2069i\u200Ej\u200Fk\u061Cl")).toBe(
      "a\u25D9b\u25D9c\u25D9d\u25D9e\u25D9f\u25D9g\u25D9h\u25D9i\u25D9j\u25D9k\u25D9l",
    );
    expect(shownName("plain.txt")).toBe("plain.txt");
    expect(shownName("C:\\Docs\u2066x")).toBe("C:\\Docs\u25D9x");
  });
});

describe("a job landing bytes in a pane's folder", () => {
  it("refreshes that pane, debounced", async () => {
    const start = (jobs: CommanderJob[]) => (
      <Commander
        machine={null}
        localLabel="This computer"
        label="This computer"
        nameOf={(key) => key}
        jobs={jobs}
        peers={[]}
      />
    );
    const { rerender } = render(start([]));
    const boxes = await lists();
    // The copy starts here, to C:\ on the other pane. The job itself says
    // where it goes (dstDir), so a job taken up after a restart is no
    // different from one this window started.
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F5" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_copy")).toBe(true));
    const localLists = () =>
      calls.filter((c) => c.cmd === "commander_list" && c.args.path === "C:\\" && c.args.machine === undefined).length;
    const before = localLists();
    // First sight of the job at doneFiles 1 refreshes nothing (the pane
    // cannot tell what changed); the next tick of doneFiles does — the
    // debounce is 500 ms.
    const landed = { dstMachine: null, dstDir: "C:\\", current: null };
    rerender(start([job("job-new", { ...landed, doneFiles: 1, doneBytes: 1024 })]));
    rerender(start([job("job-new", { ...landed, doneFiles: 2, doneBytes: 2048 })]));
    await waitFor(() => expect(localLists()).toBeGreaterThan(before), { timeout: 3000 });
  });

  it("…and that refresh keeps what the person selected there: the pane is not wiped while bytes land", async () => {
    const start = (jobs: CommanderJob[]) => (
      <Commander
        machine={null}
        localLabel="This computer"
        label="This computer"
        nameOf={(key) => key}
        jobs={jobs}
        peers={[]}
      />
    );
    // Once the copy is under way, every listing of `C:\` has the file that
    // landed (what the refresh is for).
    const answer = answers.commander_list;
    let underWay = false;
    answers.commander_list = (args) => {
      const which = String(args.path);
      if (underWay && which === "C:\\") {
        return { path: which, entries: [...baseEntries, entry("landed.txt")], truncated: false };
      }
      return answer(args);
    };
    const { rerender } = render(start([]));
    const boxes = await lists();
    fireEvent.click(rowNamed(boxes[0], "alpha.txt"));
    fireEvent.keyDown(boxes[0], { key: "F5" });
    await waitFor(() => expect(calls.some((c) => c.cmd === "commander_copy")).toBe(true));
    underWay = true;
    const landed = { dstMachine: null, dstDir: "C:\\", current: null };
    rerender(start([job("job-new", { ...landed, doneFiles: 1, doneBytes: 1024 })]));
    rerender(start([job("job-new", { ...landed, doneFiles: 2, doneBytes: 2048 })]));
    // The debounced refresh listed the folder again: the file that landed
    // is in the list…
    await waitFor(() => expect(rowsOf(boxes[0]).map(nameCell)).toContain("landed.txt"), { timeout: 3000 });
    // …and the row selected before is still selected.
    expect(rowsOf(boxes[0]).filter((row) => row.getAttribute("aria-selected") === "true").map(nameCell)).toEqual([
      "alpha.txt",
    ]);
  });
});
