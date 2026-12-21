/** Words and shapes the Commander shows (ADR-025): sizes human-readable,
 * dates short, transfer states as words, and the little path arithmetic
 * the panes agree on (Windows paths — the app is a Windows machine's). */
import type { CommanderJob } from "../types";

/** B, KB, MB, GB, TB — one decimal (plain bytes show none). Null is a
 * dash: the pane's answer for "not known". */
export function formatBytes(bytes: number | null): string {
  if (bytes === null) return "—";
  const units = ["B", "KB", "MB", "GB", "TB"];
  let value = bytes;
  let unit = 0;
  while (value >= 1024 && unit < units.length - 1) {
    value /= 1024;
    unit += 1;
  }
  const text = unit === 0 ? String(Math.round(value)) : value.toFixed(1);
  return text + " " + units[unit];
}

/** `YYYY-MM-DD HH:MM`, the machine's own time. */
export function formatMs(ms: number | null): string {
  if (ms === null) return "—";
  const d = new Date(ms);
  const p = (n: number) => String(n).padStart(2, "0");
  return (
    String(d.getFullYear()) +
    "-" + p(d.getMonth() + 1) +
    "-" + p(d.getDate()) +
    " " + p(d.getHours()) +
    ":" + p(d.getMinutes())
  );
}

/** A transfer rate: `1.2 MB/s`; empty when none is known this tick. */
export function formatRate(bytesPerSec: number | null): string {
  return bytesPerSec === null ? "" : formatBytes(bytesPerSec) + "/s";
}

/** A job's state as words (the transfers panel's column). */
export function jobStateWord(state: CommanderJob["state"]): string {
  switch (state) {
    case "queued":
      return "Queued";
    case "connecting":
      return "Connecting…";
    case "scanning":
      return "Scanning…";
    case "transferring":
      return "Transferring…";
    case "verifying":
      return "Verifying…";
    case "waiting":
      return "Waiting for a decision";
    case "paused":
      return "Paused";
    case "done":
      return "Done";
    case "failed":
      return "Failed";
    case "cancelled":
      return "Cancelled";
  }
}

/** A machine as words on screen: this computer, else its account name. */
export function machineWord(machine: string | null, nameOf: (key: string) => string): string {
  return machine === null ? "This computer" : nameOf(machine);
}

/** The name at the end of a path — `/` too, in case a listing says so. */
export function baseName(path: string): string {
  const cut = Math.max(path.lastIndexOf("\\"), path.lastIndexOf("/"));
  return cut === -1 ? path : path.slice(cut + 1);
}

/** A folder joined with a name, Windows-style. */
export function joinPath(dir: string, name: string): string {
  return dir.endsWith("\\") || dir.endsWith("/") ? dir + name : dir + "\\" + name;
}

/** A name or a path as it is SHOWN. The bidi control characters — the
 * embeddings and overrides (U+202A–U+202E), the isolates (U+2066–U+2069),
 * the two direction marks (U+200E, U+200F) and the Arabic letter mark
 * (U+061C) — draw nothing, and one of them makes what follows read
 * backwards: "invoice\u202Efdp.exe" is on screen "invoiceexe.pdf". Each is
 * shown in its place as U+25D9, a mark that cannot be mistaken for part of
 * a name, so what is read is what is on disk. For text that is drawn only:
 * the real characters are what goes to Rust, and what an edit box (the
 * rename box, the path box) holds — a box that showed the mark would send
 * the mark. */
export function shownName(name: string): string {
  return name.replace(/[\u202A-\u202E\u2066-\u2069\u200E\u200F\u061C]/g, "\u25D9");
}

/** A rejection as one readable line (the contract: a failed command's
 * text is fit to show; anything else is said as it came). */
export function readableError(err: unknown): string {
  return err instanceof Error ? err.message : String(err);
}
