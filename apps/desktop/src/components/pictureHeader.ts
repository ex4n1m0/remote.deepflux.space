/** The size a picture says it has, read from its first bytes — before
 *  anything decodes it. A file of a few kilobytes can say it is twenty
 *  thousand pixels a side; decoding that takes a gigabyte and, in a
 *  window, the window with it. So the size is read here, from the JPEG,
 *  PNG, WebP and GIF headers, and judged first (`chatShare.ts`). No
 *  decoding anywhere: bytes in, a size out.
 *
 *  The bytes are a stranger's, so the rule of this file is: never say a
 *  size SMALLER than a decoder would read. Each layout is the format's
 *  own, read where its decoder reads it (libjpeg's marker walk; libwebp's
 *  `ParseVP8X` and `VP8LGetInfo`; the VP8 frame header; PNG's IHDR), and
 *  wherever this walk could part company with a decoder's, it stops and
 *  says nothing: `null` — not a picture this can vouch for. A reader of
 *  a line draws nothing then; a picked file is treated as no picture. */

export interface CodedPicture {
  format: "jpeg" | "png" | "webp" | "gif";
  width: number;
  height: number;
}

const u16be = (b: Uint8Array, at: number): number => ((b[at]! << 8) | b[at + 1]!) >>> 0;
const u16le = (b: Uint8Array, at: number): number => (b[at]! | (b[at + 1]! << 8)) >>> 0;
const u24le = (b: Uint8Array, at: number): number => (b[at]! | (b[at + 1]! << 8) | (b[at + 2]! << 16)) >>> 0;
const u32be = (b: Uint8Array, at: number): number =>
  ((b[at]! << 24) | (b[at + 1]! << 16) | (b[at + 2]! << 8) | b[at + 3]!) >>> 0;
const u32le = (b: Uint8Array, at: number): number =>
  (b[at]! | (b[at + 1]! << 8) | (b[at + 2]! << 16) | (b[at + 3]! << 24)) >>> 0;

const says = (b: Uint8Array, at: number, text: string): boolean => {
  for (let i = 0; i < text.length; i++) if (b[at + i] !== text.charCodeAt(i)) return false;
  return true;
};

const picture = (format: CodedPicture["format"], width: number, height: number): CodedPicture | null =>
  width > 0 && height > 0 ? { format, width, height } : null;

/** JPEG: its markers are walked to the first SOF, the one that says the
 *  size, the way libjpeg walks them — fill bytes swallowed, the markers
 *  that carry no length stepped over, every other segment skipped by its
 *  length. Stopped, saying nothing, at the scan (where the pixels begin),
 *  at the end of the image, at a second start of the image, and at a
 *  stuffed zero where a marker should be: libjpeg discards that and looks
 *  on for the next marker, so from there the two would not be reading the
 *  same file. */
function jpeg(b: Uint8Array): CodedPicture | null {
  if (!says(b, 0, "\u00ff\u00d8")) return null;
  let at = 2;
  while (at + 4 <= b.length) {
    if (b[at] !== 0xff) return null;
    const marker = b[at + 1]!;
    if (marker === 0xff) {
      // A fill byte before a marker.
      at += 1;
      continue;
    }
    // A second start of the image, or a stuffed zero: no file libjpeg reads on.
    if (marker === 0xd8 || marker === 0x00) return null;
    // Markers that carry no length: a restart, TEM.
    if (marker === 0x01 || (marker >= 0xd0 && marker <= 0xd7)) {
      at += 2;
      continue;
    }
    // The pixels begin, or the image ends, before any size was read.
    if (marker === 0xda || marker === 0xd9) return null;
    const length = u16be(b, at + 2);
    const isSize = marker >= 0xc0 && marker <= 0xcf && marker !== 0xc4 && marker !== 0xc8 && marker !== 0xcc;
    if (isSize) {
      // The marker (2), its length (2), the sample precision (1): then
      // the height and the width.
      if (at + 9 > b.length) return null;
      return picture("jpeg", u16be(b, at + 7), u16be(b, at + 5));
    }
    if (length < 2) return null;
    at += 2 + length;
  }
  return null;
}

/** PNG: its signature, then IHDR — the first chunk, always — with the
 *  width and the height. */
function png(b: Uint8Array): CodedPicture | null {
  if (b.length < 24 || !says(b, 0, "\u0089PNG\r\n\u001a\n") || !says(b, 12, "IHDR")) return null;
  return picture("png", u32be(b, 16), u32be(b, 20));
}

/** The size in a WebP chunk's payload: a `VP8 ` key frame's (the frame's
 *  tag, its start code, then 14 bits a side) or a `VP8L` picture's (the
 *  signature, then the first 28 bits: 14 of width less one, 14 of height
 *  less one, least significant bit first). */
function vp8Frame(b: Uint8Array, payload: number): CodedPicture | null {
  // The frame's tag (3), then its start code.
  if (!says(b, payload + 3, "\u009d\u0001*")) return null;
  return picture("webp", u16le(b, payload + 6) & 0x3fff, u16le(b, payload + 8) & 0x3fff);
}

function vp8Lossless(b: Uint8Array, payload: number): CodedPicture | null {
  if (b[payload] !== 0x2f) return null;
  const bits = u32le(b, payload + 1);
  return picture("webp", 1 + (bits & 0x3fff), 1 + ((bits >>> 14) & 0x3fff));
}

/** The size in the first chunk that holds a picture, from `at` on. A
 *  WebP's chunks follow one another — four letters, a size, that many
 *  bytes, a pad byte to an even one — and the two that hold a still
 *  picture are `VP8 ` and `VP8L`. `null` when the bytes end first, or
 *  when a size would reach past them. */
function webpFrame(b: Uint8Array, from: number): CodedPicture | null {
  let at = from;
  while (at + 8 <= b.length) {
    const size = u32le(b, at + 4);
    if (size > b.length) return null;
    const payload = at + 8;
    if (says(b, at, "VP8 ")) return vp8Frame(b, payload);
    if (says(b, at, "VP8L")) return vp8Lossless(b, payload);
    at = payload + size + (size & 1);
  }
  return null;
}

/** WebP: a RIFF file whose first chunk is one of three. `VP8X` says the
 *  canvas (its flags byte first, then three reserved bytes, then the two
 *  sizes, a byte short of each: a 1-based size in 24 bits) — and the
 *  picture after it says its own, so the larger of the two is read, a side
 *  at a time: a canvas is never drawn smaller than what it holds. A `VP8 `
 *  key frame and a `VP8L` picture say their own size. An animation is no
 *  picture here: its `VP8X` flags say so. */
function webp(b: Uint8Array): CodedPicture | null {
  if (b.length < 30 || !says(b, 0, "RIFF") || !says(b, 8, "WEBP")) return null;
  // After the 12-byte RIFF header: the chunk's four letters and its size.
  if (says(b, 12, "VP8X")) {
    // The flags byte's bits, from the least significant: one reserved, the
    // animation, XMP, Exif, alpha and colour-profile flags, two reserved.
    if ((b[20]! & 0x02) !== 0) return null;
    const canvas = picture("webp", 1 + u24le(b, 24), 1 + u24le(b, 27));
    if (!canvas) return null;
    const header = u32le(b, 16);
    if (header < 10) return null;
    const frame = webpFrame(b, 20 + header + (header & 1));
    return {
      format: "webp",
      width: Math.max(canvas.width, frame?.width ?? 0),
      height: Math.max(canvas.height, frame?.height ?? 0),
    };
  }
  if (says(b, 12, "VP8 ")) return vp8Frame(b, 20);
  if (says(b, 12, "VP8L")) return vp8Lossless(b, 20);
  return null;
}

/** GIF: its signature, then the screen's width and height. (Never drawn
 *  from a line — a line may name only JPEG and WebP — but a person may
 *  pick one to shrink.) */
function gif(b: Uint8Array): CodedPicture | null {
  if (b.length < 10 || !says(b, 0, "GIF8")) return null;
  return picture("gif", u16le(b, 6), u16le(b, 8));
}

/** What the first bytes of a file say it is and how big — or `null` when
 *  they do not say. */
export function codedPicture(bytes: Uint8Array): CodedPicture | null {
  return jpeg(bytes) ?? png(bytes) ?? webp(bytes) ?? gif(bytes);
}

/** Whether the first bytes are one of the four formats', whatever they go
 *  on to say — for a file that names a format and will not say a size,
 *  which is then not a picture to decode (`chatImage.ts`). */
export function sniffsPicture(bytes: Uint8Array): boolean {
  return (
    says(bytes, 0, "\u00ff\u00d8") ||
    says(bytes, 0, "\u0089PNG") ||
    (says(bytes, 0, "RIFF") && says(bytes, 8, "WEBP")) ||
    says(bytes, 0, "GIF8")
  );
}
