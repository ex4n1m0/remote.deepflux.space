/** Small files and pictures in the Only Humans Chat (the owner, 2026-12-22:
 *  "we can just bring the small file sharing"). A file rides ONE ordinary
 *  sealed chat line as a text convention — Only Humans' own shapes, so a
 *  line reads the same in both places:
 *
 *    {"ohfile":{d,n,m,s},"t":caption}   a file: standard base64, name, mime, size
 *    {"ohimg":{d,w,h,m},"t":caption}    a picture shrunk on the sending machine
 *
 *  The protocol crate is untouched and the humans-only wall stands
 *  (ADR-013 D4): a file a PERSON shares is a person's line.
 *
 *  THE LINE. Across the internet a chat line rides the account server's
 *  sealed mailbox, and the chat pads every line to the next 16 KiB step
 *  before sealing it — so the most a line's body may be is 32,764 bytes
 *  (Rust holds the same figure: `chat_files.rs`, `ROOM_BODY_MAX_BYTES`, and
 *  a test there compares it with the real sealing). A file of 24,000 bytes
 *  is 32,000 characters of base64, and with its wrapper stays under it
 *  with room for a long name. Only Humans' own line is 30 KB: it pads
 *  exactly where this chat pads in steps. A picture is shrunk to the same
 *  budget, so it arrives as a preview; anything larger goes through the
 *  Commander.
 *
 *  WHAT IS DRAWN. A line's bytes are a stranger's. So a file's bytes are
 *  never drawn — only saved, on a press — and a picture is drawn only
 *  once its own first bytes say it is the picture its line claims, of a
 *  size this window will draw (`pictureHeader.ts`): nothing is decoded to
 *  find that out, here or before a picked picture is shrunk. */

import type { AccountMachine } from "../types";
import { codedPicture } from "./pictureHeader";

/** The most a shared file may hold, in bytes. */
export const FILE_BUDGET_BYTES = 24_000;

/** The most a chat line's body may be, in bytes of UTF-8 — the Rust
 *  `ROOM_BODY_MAX_BYTES`; a line over it is refused there before anything
 *  is sealed, and here before it is sent. */
export const CHAT_BODY_MAX_BYTES = 32_764;

/** The most pixels a picture in a line may hold for this window to draw
 *  it: four megapixels, two and a half times the largest picture the chat
 *  makes (1,280 pixels a side). More is no picture the chat sent. */
export const PICTURE_DRAWN_PIXELS_MAX = 4_000_000;

/** The most pixels a picked picture may hold for this window to shrink
 *  it: a hundred megapixels, about 12,000 × 8,000 — more than any camera
 *  saves but a few phone modes. Decoding more would take the window's
 *  memory for a preview. */
export const PICTURE_DECODED_PIXELS_MAX = 100_000_000;

/** The most base64 a file's line may carry (Only Humans' parser's own
 *  bound — 36,000 bytes decoded). */
const DATA_MAX_CHARS = 48_000;

/** The least a picture's base64 may have (Only Humans' rule): nothing
 *  smaller is drawn, here or there — so nothing smaller is sent. */
export const IMG_DATA_MIN_CHARS = 100;

/** A line is parsed only this long: a longer string is shown as text. */
const PARSE_MAX_CHARS = 200_000;

/** The most units (UTF-16) a shared file's name may have. */
const NAME_MAX_UNITS = 80;

/** The first Deeparzak that draws a file line. A machine on an OLDER one
 *  shows the line as its raw text, so the paperclip waits for it. It must
 *  name the release that first carries this feature — and a machine on
 *  this machine's own version is never waited for, whatever the number
 *  (`filesBlockedBy`): a build numbered below this floor does not shut
 *  its own paperclip. */
export const CHAT_FILES_SINCE = "0.18.0";

/** How long the account server keeps a chat line for a machine that is
 *  offline. A machine silent for longer than that never sees this line,
 *  so it does not hold the paperclip back. */
export const MAIL_KEPT_MS = 24 * 60 * 60_000;

export interface FileBody {
  kind: "file";
  /** Standard base64 of the file's bytes, padded as an encoder pads it. */
  data: string;
  /** The name as it will be saved — the rule Rust saves by. */
  name: string;
  mime: string;
  /** The file's bytes, counted here. */
  size: number;
  text: string;
}

export interface ImageBody {
  kind: "img";
  /** A `data:` URL of the picture — built here from a checked mime and
   *  base64, never taken from the line as it came. */
  src: string;
  /** The picture's own size, as its bytes say. */
  width: number;
  height: number;
  text: string;
}

export type ChatBody = { kind: "text"; text: string } | FileBody | ImageBody;

/** Everything a line may carry in `d`: the standard alphabet, padded. */
const BASE64 = /^[A-Za-z0-9+/]+={0,2}$/;

/** The characters that draw nothing and turn the text after them — the
 *  embeddings and overrides (U+202A–U+202E), the isolates (U+2066–U+2069),
 *  the two direction marks (U+200E, U+200F) and the Arabic letter mark
 *  (U+061C): the set the Commander marks when it shows such a name
 *  (`shownName`). "invoice\u202Efdp.exe" reads "invoiceexe.pdf". */
const TURNING = new Set([0x202a, 0x202b, 0x202c, 0x202d, 0x202e, 0x2066, 0x2067, 0x2068, 0x2069, 0x200e, 0x200f, 0x061c]);

/** A character no name keeps: a control one — the C0 range, DEL and the C1
 *  range, as Rust's `is_control` counts them; the zero-width no-break space
 *  (U+FEFF), which draws nothing and which JavaScript's `trim` would take
 *  off a name's ends where Rust's leaves it — so the two would show one
 *  name and save another; and one that turns the text after it. */
const isInvisible = (ch: string): boolean => {
  const point = ch.codePointAt(0) ?? 0;
  return point <= 0x1f || (point >= 0x7f && point <= 0x9f) || point === 0xfeff || TURNING.has(point);
};

/** A character Windows refuses in a name — the nine the Commander's
 *  `check_name` lists. Dropped as Rust drops it when it saves, so the name
 *  a line shows is the name its file is saved under, ending included
 *  (`.e:xe` would otherwise show no ending and save as one). */
const isRefused = (ch: string): boolean => '<>:"|?*/\\'.includes(ch);

/** A shared file's name, as it will be saved: the last path segment, no
 *  invisible character ([`isInvisible`]) and none Windows refuses
 *  ([`isRefused`]), no leading dots, no dot or space last, bounded. The
 *  rest of the rule — a name Windows keeps for a device — is Rust's, on
 *  the same starting point (`chat_files.rs`, `save_name`). */
export function safeFileName(s: unknown): string {
  if (typeof s !== "string") return "";
  const last = s.replace(/\\/g, "/").split("/").pop() ?? "";
  // Space off the ends first, then the leading dots: " .hidden" comes out
  // "hidden", as it does when it is saved.
  const whole = [...last]
    .filter((ch) => !isInvisible(ch) && !isRefused(ch))
    .join("")
    .trim()
    .replace(/^\.+/, "")
    .trim();
  // At most the bound — and neither a dot nor a space last, as Windows takes neither.
  const cut = whole.slice(0, NAME_MAX_UNITS).replace(/[. ]+$/, "");
  // A cut must not halve a surrogate pair (an emoji in a name).
  const end = cut.charCodeAt(cut.length - 1);
  return end >= 0xd800 && end <= 0xdbff ? cut.slice(0, -1) : cut;
}

/** The mime is only a hint for the label; anything but a well-formed
 *  type/subtype pair reads as no type. */
export function safeMime(s: unknown): string {
  return typeof s === "string" &&
    /^[a-z0-9][a-z0-9!#$&^_.+-]{0,99}\/[a-z0-9][a-z0-9!#$&^_.+-]{0,99}$/i.test(s)
    ? s.toLowerCase()
    : "application/octet-stream";
}

/** Types that run code when the saved file is opened — the line says so,
 *  so a small file never hides a web page (Only Humans' own list, and its
 *  only one: it has no word for programs). */
const ACTIVE_TYPES: ReadonlySet<string> = new Set([
  "text/html",
  "image/svg+xml",
  "application/xhtml+xml",
]);

/** The same by ending, for a line that says no type or another one: the
 *  mime is the sender's claim, the ending is on the name. */
const ACTIVE_ENDINGS: ReadonlySet<string> = new Set([
  "html", "htm", "xhtml", "xht", "shtml", "svg", "svgz", "mht", "mhtml",
]);

/** Types that are a program — this window's own word, past Only Humans'.
 *  Nothing is blocked — every machine of an account is one owner's — it
 *  is only not a surprise that a click would run it. */
const PROGRAM_TYPES: ReadonlySet<string> = new Set([
  "application/x-msdownload",
  "application/x-ms-installer",
  "application/x-msi",
  "application/x-executable",
  "application/x-dosexec",
  "application/x-bat",
  "application/x-sh",
  "application/javascript",
  "text/javascript",
  "application/vnd.microsoft.portable-executable",
]);

/** Programs mostly come with no type at all, so the ending says it. */
const PROGRAM_ENDINGS: ReadonlySet<string> = new Set([
  "ade", "adp", "apk", "app", "application", "appref-ms", "appx", "appxbundle", "appinstaller",
  "bat", "chm", "cmd", "com", "cpl", "diagcab", "dll", "exe", "gadget", "hlp", "hta", "inf", "ins",
  "isp", "iso", "jar", "jnlp", "js", "jse", "lnk", "msc", "msh", "msh1", "msh10", "msh2", "mshxml",
  "msh1xml", "msh2xml", "msi", "msix", "msixbundle", "msp", "msu", "mst", "pif", "ps1", "ps1xml",
  "ps2", "ps2xml", "psd1", "psm1", "psc1", "psc2", "py", "pyc", "pyz", "pyzw", "reg", "scf",
  "scr", "shb", "shs", "url", "vbe", "vbs", "vbscript", "vhd", "vhdx", "vsto", "ws", "wsc", "wsf", "wsh",
  "xll",
]);

/** The one word a file's line adds for what would run, or open as a web
 *  page, when the saved file is opened: `program` or `web page`; nothing
 *  for the rest. */
export function fileCaution(name: string, mime: string): "program" | "web page" | null {
  const dot = name.lastIndexOf(".");
  const ending = dot >= 0 ? name.slice(dot + 1).toLowerCase() : "";
  if (ACTIVE_TYPES.has(mime) || ACTIVE_ENDINGS.has(ending)) return "web page";
  if (PROGRAM_TYPES.has(mime) || PROGRAM_ENDINGS.has(ending)) return "program";
  return null;
}

/** The bytes a line's `d` carries — valid base64 by the rule above, so
 *  this decodes; `atob` throws only on a length that is not whole. */
function bytesOfBase64(d: string): Uint8Array {
  const binary = atob(d);
  const bytes = new Uint8Array(binary.length);
  for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i);
  return bytes;
}

/** Reads a chat line: text, a picture, or a file. A line that does not
 *  hold a whole, well-shaped file or picture is text — the Only Humans
 *  rule, so nothing half-made is ever drawn as more than it says. */
export function parseChatBody(body: string): ChatBody {
  if (body.length <= PARSE_MAX_CHARS && body.startsWith('{"ohimg"')) {
    try {
      const j = JSON.parse(body) as { ohimg?: Record<string, unknown>; t?: unknown };
      const im = j.ohimg;
      const mime = im?.m === "image/jpeg" ? "jpeg" : im?.m === "image/webp" ? "webp" : null;
      if (
        im &&
        typeof im.d === "string" &&
        im.d.length > IMG_DATA_MIN_CHARS &&
        im.d.length <= DATA_MAX_CHARS &&
        BASE64.test(im.d) &&
        mime !== null
      ) {
        // The bytes must say what the line says — a picture of that kind,
        // of a size this window will draw — read from its header before
        // anything decodes it. What they say is the size that is drawn.
        const coded = codedPicture(bytesOfBase64(im.d));
        if (coded && coded.format === mime && coded.width * coded.height <= PICTURE_DRAWN_PIXELS_MAX) {
          return {
            kind: "img",
            src: `data:${im.m};base64,${im.d}`,
            width: coded.width,
            height: coded.height,
            text: typeof j.t === "string" ? j.t : "",
          };
        }
      }
    } catch {
      /* not a picture — text */
    }
  }
  if (body.length <= PARSE_MAX_CHARS && body.startsWith('{"ohfile"')) {
    try {
      const j = JSON.parse(body) as { ohfile?: Record<string, unknown>; t?: unknown };
      const fl = j.ohfile;
      if (
        fl &&
        typeof fl.d === "string" &&
        fl.d.length >= 4 &&
        fl.d.length <= DATA_MAX_CHARS &&
        BASE64.test(fl.d)
      ) {
        // The bytes must decode whole (`atob` throws on anything else) and
        // come back as the same text: padded as an encoder pads it, which
        // is the only form Rust saves.
        const decoded = atob(fl.d);
        if (btoa(decoded) !== fl.d) return { kind: "text", text: body };
        return {
          kind: "file",
          data: fl.d,
          name: safeFileName(fl.n) || "file",
          mime: safeMime(fl.m),
          // The size shown is the bytes' own count — exact, and no one's word.
          size: decoded.length,
          text: typeof j.t === "string" ? j.t : "",
        };
      }
    } catch {
      /* not a file — text */
    }
  }
  return { kind: "text", text: body };
}

/** A file's line, in the shape Only Humans sends: nothing but the name is
 *  changed here, and only by `safeFileName`. */
export function fileLine(file: { data: string; name: string; mime: string; size: number }): string {
  return JSON.stringify({
    ohfile: {
      d: file.data,
      n: safeFileName(file.name),
      m: safeMime(file.mime),
      s: file.size,
    },
    t: "",
  });
}

/** A picture's line, in the shape Only Humans sends. */
export function imageLine(image: { data: string; width: number; height: number; mime: string }): string {
  return JSON.stringify({
    ohimg: { d: image.data, w: image.width, h: image.height, m: image.mime },
    t: "",
  });
}

/** A line's length as the chat counts it — bytes of UTF-8. */
export function utf8Length(text: string): number {
  return new TextEncoder().encode(text).length;
}

/** A file's bytes read through a reader — the one every browser has. */
function readBlob(how: (reader: FileReader) => void): Promise<FileReader> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(reader);
    reader.onerror = () => reject(reader.error ?? new Error("could not read the file"));
    how(reader);
  });
}

/** A file's bytes as the standard base64 a line carries in `d` — read
 *  through a data URL, as Only Humans reads it. */
export async function blobToBase64(blob: Blob): Promise<string> {
  const reader = await readBlob((r) => r.readAsDataURL(blob));
  return String(reader.result).replace(/^data:[^,]*,/, "");
}

/** The first bytes of a file, to read a picture's size from — `null`
 *  when they cannot be read. */
export async function blobBytes(blob: Blob): Promise<Uint8Array | null> {
  try {
    const reader = await readBlob((r) => r.readAsArrayBuffer(blob));
    return new Uint8Array(reader.result as ArrayBuffer);
  } catch {
    return null;
  }
}

/** Whether a picked file is a picture to shrink: an image by its type,
 *  but never a web page in picture's clothes. */
export function isShrunkImage(file: Pick<Blob, "type">): boolean {
  return file.type.startsWith("image/") && file.type !== "image/svg+xml";
}

/** `version` at or past `floor` — up to four numbers (a machine may report
 *  a build number as a fourth), a missing one zero. Anything that is not
 *  a version reads as older, never as newer. */
export function versionAtLeast(version: string | null, floor: string): boolean {
  if (version === null) return false;
  const parts = (s: string): number[] | null => {
    const found = s.trim().split(".").map((part) => (/^\d+$/.test(part) ? Number(part) : NaN));
    return found.length >= 1 && found.length <= 4 && found.every((n) => !Number.isNaN(n))
      ? found
      : null;
  };
  const have = parts(version);
  const want = parts(floor);
  if (!have || !want) return false;
  for (let i = 0; i < 4; i++) {
    const a = have[i] ?? 0;
    const b = want[i] ?? 0;
    if (a !== b) return a > b;
  }
  return true;
}

/** The machine of the account the paperclip waits for, or null when none
 *  does: another computer seen within the time the account server keeps a
 *  line for it, whose Deeparzak is KNOWN to be from before file lines — it
 *  would show the line as its raw text. Its name as the list shows it;
 *  "another computer" when it has none.
 *
 *  Two things are never waited for. This computer. And a computer on this
 *  computer's own version: it runs what this one runs, so it draws file
 *  lines whatever the floor says — a build numbered below `CHAT_FILES_SINCE`
 *  does not shut its own paperclip on every machine of the account.
 *
 *  Nor is a computer whose version is not known. The account server is
 *  told a version only while it keeps the update fields (`swarm.rs`, the
 *  heartbeat), and a machine just signed in has not told it yet: unknown
 *  is not older. On a server that keeps no versions, an older app shows
 *  the line as its raw text — the lesser evil, next to a paperclip that
 *  no update could ever open. */
export function filesBlockedBy(machines: readonly AccountMachine[], nowMs: number): string | null {
  const own = machines.find((m) => m.is_self)?.app_version ?? null;
  const behind = machines.find((m) => {
    if (m.is_self) return false;
    if (m.last_seen_at_ms === null || nowMs - m.last_seen_at_ms >= MAIL_KEPT_MS) return false;
    if (m.app_version === null || m.app_version === own) return false;
    return !versionAtLeast(m.app_version, CHAT_FILES_SINCE);
  });
  if (!behind) return null;
  return behind.label && behind.label.trim() ? behind.label.trim() : "another computer";
}
