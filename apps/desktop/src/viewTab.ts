/** Which of the window's views is showing (ADR-025): today's page (Arzak)
 *  or one of the Commander tabs. Kept on this machine like the theme — a
 *  view preference, not an account setting. The stored form is `arzak`, or
 *  `commander:` for this computer's tab, or `commander:<machine key>` for
 *  another machine's (a machine key is what addresses it everywhere in the
 *  app); anything else kept starts nothing — Arzak. */
import { machineStore } from "./state/machineStore";

/** Where this machine keeps the choice. */
export const VIEW_STORAGE_KEY = "deeparzak.view";

/** A view of the window: `machine` is the Commander tab's other computer
 * (null — absent on the wire and in storage — means this computer). */
export type ViewTab = { view: "arzak" } | { view: "commander"; machine: string | null };

export const ARZAK: ViewTab = { view: "arzak" };
/** This computer's Commander tab: two panes, both local. */
export const THIS_PC: ViewTab = { view: "commander", machine: null };

export function sameTab(a: ViewTab, b: ViewTab): boolean {
  if (a.view !== b.view) return false;
  if (a.view === "commander" && b.view === "commander") return a.machine === b.machine;
  return true;
}

/** The tab's id — its form in storage, and its key in the strip. */
export function viewTabId(tab: ViewTab): string {
  if (tab.view === "arzak") return "arzak";
  return tab.machine === null ? "commander:" : "commander:" + tab.machine;
}

/** A kept value as a view; a value that names no view of this window is
 * Arzak (an unknown machine key is the caller's fallback — the strip knows
 * the account's machines, storage does not). */
export function parseViewTab(raw: string | null): ViewTab {
  if (raw === "arzak") return ARZAK;
  if (raw === "commander:") return THIS_PC;
  if (raw !== null && raw.startsWith("commander:")) {
    return { view: "commander", machine: raw.slice("commander:".length) };
  }
  return ARZAK;
}

/** The view this machine starts with: the one it kept, else Arzak. */
export function readViewTab(): ViewTab {
  let raw: string | null = null;
  try {
    raw = machineStore()?.getItem(VIEW_STORAGE_KEY) ?? null;
  } catch {
    raw = null;
  }
  return parseViewTab(raw);
}

/** Keep the choice on this machine. A storage that refuses it is not an
 *  error the person needs to hear: the choice simply is not kept. */
export function writeViewTab(tab: ViewTab): void {
  try {
    machineStore()?.setItem(VIEW_STORAGE_KEY, viewTabId(tab));
  } catch {
    // Not kept.
  }
}
