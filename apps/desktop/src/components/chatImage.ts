/** Pictures in the Only Humans Chat (the owner, 2026-12-22: "we can just
 *  bring the small file sharing"): a picture picked to share is shrunk on
 *  THIS machine until it fits one chat line, and rides the line as an
 *  `ohimg` body (chatShare.ts). The ladder is Only Humans' own — seven
 *  edges by four qualities, the first fit winning — so a small picture
 *  goes out nearly as it came, and a phone photo lands near a thousand
 *  pixels. The picture the other people see is a preview by design:
 *  anything larger goes through the Commander.
 *
 *  Two bounds of this window's own, past the portal's: the file's size is
 *  read from its first bytes BEFORE anything decodes it (a few kilobytes
 *  can claim twenty thousand pixels a side), and an encode too small to
 *  be drawn by a reader of the line is no fit. */

import {
  FILE_BUDGET_BYTES,
  IMG_DATA_MIN_CHARS,
  PICTURE_DECODED_PIXELS_MAX,
  blobBytes,
  blobToBase64,
} from "./chatShare";
import { codedPicture, sniffsPicture } from "./pictureHeader";

/** The longest side a picture is scaled to, tried from the largest down. */
const EDGES = [1280, 1024, 880, 720, 560, 440, 320] as const;

/** The quality tried at each edge, from the best down. */
const QUALITIES = [0.75, 0.62, 0.5, 0.4] as const;

/** The least an encoded picture may weigh for its base64 to be longer
 *  than a reader of the line draws (`IMG_DATA_MIN_CHARS`): 76 bytes make
 *  104 characters. A smaller encode is passed over. */
const MIN_PICTURE_BYTES = Math.floor((IMG_DATA_MIN_CHARS * 3) / 4) + 1;

/** How much of a picked file is read for its size: a JPEG segment is at
 *  most 64 KiB, and a camera's JPEG carries its thumbnail, its colour
 *  profile and more before the marker that says how big the picture is. */
const HEADER_BYTES = 1_048_576;

export interface ShrunkImage {
  /** Standard base64 of the picture as encoded. */
  data: string;
  width: number;
  height: number;
  mime: "image/webp" | "image/jpeg";
  /** The encoded picture's bytes. */
  bytes: number;
}

function canvasToBlob(canvas: HTMLCanvasElement, mime: string, quality: number): Promise<Blob | null> {
  return new Promise((resolve) => canvas.toBlob(resolve, mime, quality));
}

let webp: Promise<boolean> | null = null;

/** Whether this window's encoder really makes WebP (WebView2's does),
 *  asked once: another encoder might answer with a PNG, which at these
 *  sizes would not fit. */
function encodesWebP(): Promise<boolean> {
  webp ??= (async () => {
    const canvas = document.createElement("canvas");
    canvas.width = 1;
    canvas.height = 1;
    const blob = await canvasToBlob(canvas, "image/webp", 0.5);
    return !!blob && blob.type === "image/webp";
  })().catch(() => false);
  return webp;
}

/** A colour token as the stylesheet resolved it. A rule's value may be
 *  another token or a mix of two, so it is not read as text: it is set on
 *  a probe that is gone before anything is painted, and read back
 *  computed. Whether a canvas takes what comes back is the canvas's own
 *  say (in the ladder). White when nothing was resolved. */
function tokenColor(token: string): string {
  const probe = document.createElement("div");
  probe.style.backgroundColor = `var(${token})`;
  document.body.appendChild(probe);
  try {
    return getComputedStyle(probe).backgroundColor || "#ffffff";
  } finally {
    probe.remove();
  }
}

/** `file` as a picture that fits one chat line: at most `budget` bytes
 *  encoded, its sides never enlarged. Null for a file that is no picture
 *  this window can decode; one that claims more pixels than this window
 *  will decode, or names a format it reads and will not say its size (both
 *  read from its first bytes, before anything decodes it); or one that
 *  fits nowhere on the ladder — the caller then sends its bytes as a
 *  file, if they fit. The decoded original is let go as soon as the
 *  picture is made, however this ends. */
export async function shrinkImage(file: Blob, budget: number = FILE_BUDGET_BYTES): Promise<ShrunkImage | null> {
  try {
    // What the file says it is, before anything decodes it. A file whose
    // bytes are no format this reads (something else a decoder knows) is
    // not held back: it was picked by the person at this machine, and the
    // decoder says the rest.
    const head = await blobBytes(file.slice(0, HEADER_BYTES));
    const coded = head ? codedPicture(head) : null;
    if (coded && coded.width * coded.height > PICTURE_DECODED_PIXELS_MAX) return null;
    // One that names one of these formats and will not say how big it is
    // is not decoded either: what such a file keeps quiet is its size.
    if (head && !coded && sniffsPicture(head)) return null;
    const bitmap = await createImageBitmap(file);
    try {
      const mime = (await encodesWebP()) ? "image/webp" : "image/jpeg";
      // JPEG has no transparency, so a transparent picture is laid on the
      // bubble's own colour first, never on black. WebP keeps it.
      const paper = mime === "image/jpeg" ? tokenColor("--panel-2") : null;
      for (const edge of EDGES) {
        const scale = Math.min(1, edge / Math.max(bitmap.width, bitmap.height));
        const width = Math.max(1, Math.round(bitmap.width * scale));
        const height = Math.max(1, Math.round(bitmap.height * scale));
        const canvas = document.createElement("canvas");
        canvas.width = width;
        canvas.height = height;
        const ctx = canvas.getContext("2d");
        if (!ctx) return null;
        ctx.imageSmoothingEnabled = true;
        ctx.imageSmoothingQuality = "high";
        if (paper !== null) {
          // White first, the bubble's colour over it: a canvas keeps what
          // it has when it is handed a colour it does not take (a newer
          // syntax than it reads), so white is what stays — never black.
          ctx.fillStyle = "#ffffff";
          ctx.fillStyle = paper;
          ctx.fillRect(0, 0, width, height);
        }
        ctx.drawImage(bitmap, 0, 0, width, height);
        for (const quality of QUALITIES) {
          const blob = await canvasToBlob(canvas, mime, quality);
          if (blob && blob.type === mime && blob.size >= MIN_PICTURE_BYTES && blob.size <= budget) {
            return { data: await blobToBase64(blob), width, height, mime, bytes: blob.size };
          }
        }
      }
      return null;
    } finally {
      bitmap.close();
    }
  } catch {
    return null;
  }
}
