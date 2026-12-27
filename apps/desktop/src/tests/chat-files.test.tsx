/** Small files and pictures in the Only Humans Chat (2026-12-22, the owner:
 *  "we can just bring the small file sharing"). A file rides one ordinary
 *  sealed line in Only Humans' own shape, so: the line's size against the
 *  one Rust takes, how a line is read (and what is never taken from it),
 * the machine the paperclip waits for, the pane's file chip and its Save,
 *  sharing from the composer (pick and paste), and the picture ladder —
 *  the real one over stubbed canvas and bitmap calls, as jsdom has neither.
 *  The picture-shrinking call is stubbed for the pane's tests. */

import { afterEach, describe, expect, it, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
} from "@testing-library/react";
import { HumanRoomConversation } from "../components/HumanRoomConversation";
import { shrinkImage as stubbedShrink } from "../components/chatImage";
import {
  CHAT_BODY_MAX_BYTES,
  CHAT_FILES_SINCE,
  FILE_BUDGET_BYTES,
  MAIL_KEPT_MS,
  blobToBase64,
  fileCaution,
  fileLine,
  filesBlockedBy,
  imageLine,
  isShrunkImage,
  parseChatBody,
  safeFileName,
  safeMime,
  utf8Length,
  versionAtLeast,
  type FileBody,
} from "../components/chatShare";
import { formatBytes } from "../components/commanderFormat";
import { codedPicture, sniffsPicture } from "../components/pictureHeader";
import { useHumanRooms, type HumanRoomsBinding } from "../hooks/useHumanRooms";
import type { AssistantBinding } from "../hooks/useAssistant";
import { api } from "../ipc";
import type { AccountMachine, HumanRoomMessage, HumanRoomState } from "../types";

// The pane's tests never encode a picture: what the ladder would make is
// decided per test. (The real ladder runs further down, over stubs.)
vi.mock("../components/chatImage", () => ({
  shrinkImage: vi.fn(async () => null),
}));

// Only the hook's one test goes near the bridge.
vi.mock("../ipc", () => ({
  api: {
    roomsState: vi.fn(),
    roomsSend: vi.fn(),
    roomsRotate: vi.fn(),
    roomsFileSave: vi.fn(),
  },
  HUMAN_ROOM_STATE_EVENT: "human-chat://state",
  HUMAN_ROOM_MESSAGE_EVENT: "human-chat://message",
  HUMAN_ROOM_LOG_EVENT: "human-chat://log",
}));
vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async () => () => {}),
}));

const NOW = 1_800_000_000_000;

const hosting: HumanRoomState = {
  joined: true,
  room: "ab".repeat(32),
  epoch: 1,
  we_are_host: true,
  status: "hosting",
  peers: [{ peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS", name: "This PC" }],
  my_peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS",
  presence_linked: false,
  online: 1,
  error: null,
  room_set: true,
  room_id: "ab".repeat(32),
};

const binding = (over: Partial<HumanRoomsBinding> = {}): HumanRoomsBinding => ({
  state: hosting,
  messages: [],
  logs: [],
  send: vi.fn(async () => {}),
  saveFile: vi.fn(async () => ""),
  rotate: vi.fn(),
  clearMessages: vi.fn(),
  ...over,
});

/** A send that takes the line it is handed (so a test can read it back). */
const sendOf = () => vi.fn(async (_text: string) => {});

const PEER = "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP";

const message = (over: Partial<HumanRoomMessage>): HumanRoomMessage => ({
  room: "ab".repeat(32),
  sender: PEER,
  body: "hello room",
  epoch: 1,
  mine: false,
  via_site: false,
  ...over,
});

/** Deterministic bytes. */
const bytesOf = (count: number): Uint8Array<ArrayBuffer> => {
  const out = new Uint8Array(count);
  for (let i = 0; i < count; i++) out[i] = (i * 31 + 7) % 256;
  return out;
};

/** Standard base64, as a browser would make it. */
const base64 = (bytes: Uint8Array): string => {
  let text = "";
  for (let i = 0; i < bytes.length; i += 0x8000) {
    text += String.fromCharCode(...bytes.subarray(i, i + 0x8000));
  }
  return btoa(text);
};

const HELLO = base64(new TextEncoder().encode("hello"));

/** A WebP's first bytes, saying a picture of this size (the `VP8X` header
 *  a canvas writes). */
const webpHead = (width: number, height: number): Uint8Array<ArrayBuffer> => {
  const out = new Uint8Array(30);
  const view = new DataView(out.buffer);
  out.set([0x52, 0x49, 0x46, 0x46]); // RIFF
  view.setUint32(4, 22, true);
  out.set([0x57, 0x45, 0x42, 0x50], 8); // WEBP
  out.set([0x56, 0x50, 0x38, 0x58], 12); // VP8X
  view.setUint32(16, 10, true);
  const put = (at: number, value: number) => {
    out[at] = value & 255;
    out[at + 1] = (value >> 8) & 255;
    out[at + 2] = (value >> 16) & 255;
  };
  put(24, width - 1);
  put(27, height - 1);
  return out;
};

/** A JPEG's first bytes: the image's start, as many APP1 segments as
 *  asked for before the size (a camera's thumbnail and profile, each
 *  segment as long as a JPEG allows one to be), then the marker that says
 *  the size. */
const jpegHead = (width: number, height: number, before = 0): Uint8Array<ArrayBuffer> => {
  const two = (n: number) => [(n >> 8) & 255, n & 255];
  const sof = [8, ...two(height), ...two(width), 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1];
  const parts = [0xff, 0xd8];
  for (let left = before; left > 0; ) {
    const segment = Math.min(left, 60_000);
    parts.push(0xff, 0xe1, ...two(segment + 2), ...bytesOf(segment));
    left -= segment;
  }
  parts.push(0xff, 0xc0, ...two(sof.length + 2), ...sof);
  return Uint8Array.from(parts);
};

/** A PNG's first bytes (its signature and IHDR), saying a picture of this size. */
const pngHead = (width: number, height: number): Uint8Array<ArrayBuffer> => {
  const out = new Uint8Array(33);
  out.set([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x48, 0x44, 0x52]);
  const view = new DataView(out.buffer);
  view.setUint32(16, width);
  view.setUint32(20, height);
  return out;
};

/** A GIF's first bytes: its signature, then the screen's size. */
const gifHead = (width: number, height: number): Uint8Array<ArrayBuffer> => {
  const out = new Uint8Array(13);
  out.set([0x47, 0x49, 0x46, 0x38, 0x39, 0x61]);
  out[6] = width & 255;
  out[7] = (width >> 8) & 255;
  out[8] = height & 255;
  out[9] = (height >> 8) & 255;
  return out;
};

/** A picture file of `total` bytes whose first bytes say this size. */
const pictureOf = (head: Uint8Array, total = 300): Uint8Array<ArrayBuffer> => {
  const out = bytesOf(total);
  out.set(head);
  return out;
};

const LIMIT = formatBytes(FILE_BUDGET_BYTES);
const TOO_BIG = `Too big for the chat (the most is ${LIMIT}) — send it with the Commander.`;
const REFUSED = "That message is too large for the chat";

let machineCount = 0;
const machine = (over: Partial<AccountMachine> = {}): AccountMachine => ({
  installation_id: `machine-${++machineCount}`,
  label: null,
  last_seen_at_ms: NOW,
  signaling_device_id: null,
  is_self: false,
  app_version: CHAT_FILES_SINCE,
  update_order: null,
  ...over,
});

/** 0.21.0: the pane's head has a Stop for this machine's own Arzak, so the
 *  pane takes its binding. Idle here — the Stop's own tests are in
 *  human-rooms.test. */
const assistant: AssistantBinding = {
  messages: [],
  status: { configured: true, busy: false },
  busy: false,
  stopping: false,
  confirm: null,
  answerConfirm: vi.fn(async () => {}),
  send: vi.fn(async () => {}),
  stop: vi.fn(async () => {}),
  reset: vi.fn(async () => {}),
};

const pane = (rooms: HumanRoomsBinding, filesBlocked: string | null = null) => (
  <HumanRoomConversation rooms={rooms} assistant={assistant} onClose={() => {}} filesBlockedBy={filesBlocked} />
);

const pickField = () => document.querySelector('input[type="file"]') as HTMLInputElement;
const shareButton = () => screen.getByRole("button", { name: "Share a file" }) as HTMLButtonElement;
const logText = () => document.querySelector(".conversation-log")?.textContent ?? "";

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
  vi.mocked(stubbedShrink).mockReset();
  vi.mocked(stubbedShrink).mockResolvedValue(null);
});

describe("the line", () => {
  it("the budget, and the line Rust takes — the figure chat_files.rs holds and checks against the real sealing", () => {
    expect(FILE_BUDGET_BYTES).toBe(24_000);
    expect(CHAT_BODY_MAX_BYTES).toBe(32_764);
    expect(CHAT_FILES_SINCE).toBe("0.18.0");
  });

  it("the largest file's line, with the longest name and a long type, fits the line Rust takes", () => {
    const data = base64(bytesOf(FILE_BUDGET_BYTES));
    expect(data).toHaveLength(32_000);
    const body = fileLine({
      data,
      name: "名".repeat(80),
      mime: "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
      size: FILE_BUDGET_BYTES,
    });
    const length = utf8Length(body);
    expect(length).toBeGreaterThan(32_000);
    expect(length).toBeLessThanOrEqual(CHAT_BODY_MAX_BYTES);
    // The same picture's size on the other shape.
    expect(utf8Length(imageLine({ data, width: 1280, height: 960, mime: "image/webp" }))).toBeLessThanOrEqual(
      CHAT_BODY_MAX_BYTES,
    );
    // The most the portal's parser reads is well over what is sent.
    expect(parseChatBody(body).kind).toBe("file");
  });

  it("a file's bytes as the line's d — the standard alphabet, as Only Humans reads it", async () => {
    expect(await blobToBase64(new Blob(["hello"]))).toBe("aGVsbG8=");
  });

  it("a picture to shrink is one by its type — never a web page in picture's clothes", () => {
    expect(isShrunkImage({ type: "image/png" })).toBe(true);
    expect(isShrunkImage({ type: "image/jpeg" })).toBe(true);
    // Not one this window can decode either: the ladder decides.
    expect(isShrunkImage({ type: "image/heic" })).toBe(true);
    expect(isShrunkImage({ type: "image/svg+xml" })).toBe(false);
    expect(isShrunkImage({ type: "text/html" })).toBe(false);
    expect(isShrunkImage({ type: "" })).toBe(false);
  });
});

describe("a picture's size, read from its first bytes", () => {
  const size = (bytes: Uint8Array) => codedPicture(bytes);

  /** A WebP file's first bytes, then its first chunk's letters. */
  const webpFile = (chunk: string) => {
    const out = new Uint8Array(30);
    out.set([0x52, 0x49, 0x46, 0x46, 0, 0, 0, 0, 0x57, 0x45, 0x42, 0x50]);
    out.set([...chunk].map((letter) => letter.charCodeAt(0)), 12);
    return out;
  };

  /** A WebP whose first chunk is a lossy key frame (`VP8 `): the frame's
   *  tag, its start code, then 14 bits a side. */
  const keyFrame = (width: number, height: number) => {
    const out = webpFile("VP8 ");
    out.set([0x9d, 0x01, 0x2a], 23);
    out[26] = width & 255;
    out[27] = (width >> 8) & 0x3f;
    out[28] = height & 255;
    out[29] = (height >> 8) & 0x3f;
    return out;
  };

  /** A WebP whose first chunk is an extended header (`VP8X`): its own size
   *  (ten), its flags byte, three reserved bytes, then each side less one
   *  in 24 bits. */
  const extended = (width: number, height: number, flags = 0) => {
    const out = webpFile("VP8X");
    out.set([10, 0, 0, 0], 16);
    out[20] = flags;
    out[24] = (width - 1) & 255;
    out[25] = ((width - 1) >> 8) & 255;
    out[26] = ((width - 1) >> 16) & 255;
    out[27] = (height - 1) & 255;
    out[28] = ((height - 1) >> 8) & 255;
    out[29] = ((height - 1) >> 16) & 255;
    return out;
  };

  /** A WebP whose first chunk is a lossless picture (`VP8L`): the
   *  signature, then 14 bits of width less one and 14 of height less one. */
  const lossless = (width: number, height: number) => {
    const out = webpFile("VP8L");
    out[20] = 0x2f;
    const bits = (width - 1) | ((height - 1) << 14);
    out[21] = bits & 255;
    out[22] = (bits >> 8) & 255;
    out[23] = (bits >> 16) & 255;
    out[24] = (bits >> 24) & 255;
    return out;
  };

  /** Chunks as a WebP file lays them out — four letters, a size in four
   *  bytes least-significant first, that many bytes, a pad byte to an even
   *  one — after an extended header of this canvas. */
  const extendedThen = (width: number, height: number, ...list: Array<[string, number[]]>) => {
    const parts: number[] = [];
    for (const [fourcc, payload] of list) {
      parts.push(...[...fourcc].map((letter) => letter.charCodeAt(0)));
      parts.push(payload.length & 255, (payload.length >> 8) & 255, 0, 0, ...payload);
      if (payload.length % 2 === 1) parts.push(0);
    }
    const out = new Uint8Array(30 + parts.length);
    out.set(extended(width, height));
    out.set(parts, 30);
    return out;
  };

  /** A `VP8L` payload: the signature, then each side less one in 14 bits. */
  const losslessBytes = (width: number, height: number): number[] => {
    const bits = (width - 1) | ((height - 1) << 14);
    return [0x2f, bits & 255, (bits >> 8) & 255, (bits >> 16) & 255, (bits >> 24) & 255];
  };

  /** A `VP8 ` key frame's payload: the frame's tag, its start code, then
   *  each side in 14 bits. */
  const frameBytes = (width: number, height: number): number[] => [
    0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, width & 255, (width >> 8) & 0x3f, height & 255, (height >> 8) & 0x3f,
  ];

  it("says the kind and the size of a JPEG, a PNG, a GIF and each of a WebP's three first chunks", () => {
    expect(size(jpegHead(4_000, 3_000))).toEqual({ format: "jpeg", width: 4_000, height: 3_000 });
    // A camera's JPEG: its thumbnail and colour profile before the size.
    expect(size(jpegHead(4_000, 3_000, 70_000))).toEqual({ format: "jpeg", width: 4_000, height: 3_000 });
    expect(size(pngHead(1_920, 1_080))).toEqual({ format: "png", width: 1_920, height: 1_080 });
    expect(size(extended(1_280, 960))).toEqual({ format: "webp", width: 1_280, height: 960 });
    expect(size(extended(1_280, 960, 0x30))).toEqual({ format: "webp", width: 1_280, height: 960 });
    expect(size(keyFrame(640, 480))).toEqual({ format: "webp", width: 640, height: 480 });
    expect(size(lossless(300, 200))).toEqual({ format: "webp", width: 300, height: 200 });
    expect(size(gifHead(800, 600))).toEqual({ format: "gif", width: 800, height: 600 });
  });

  it("…as the formats write them, from bytes worked out by hand and not by the reader", () => {
    // A 640 × 480 lossless WebP: 0x2f, then 639 and 479 in the first 28
    // bits — 0x0077c27f, least significant byte first.
    const hand = (chunk: string, payload: number[]) => {
      const out = webpFile(chunk);
      out.set(payload, 20);
      return out;
    };
    expect(size(hand("VP8L", [0x2f, 0x7f, 0xc2, 0x77, 0x00]))).toEqual({ format: "webp", width: 640, height: 480 });
    // A 1,280 × 960 one: 1279 and 959 — 0x00efc4ff.
    expect(size(hand("VP8L", [0x2f, 0xff, 0xc4, 0xef, 0x00]))).toEqual({ format: "webp", width: 1_280, height: 960 });
    // A lossy key frame of 1,280 × 960: 1280 is 0x0500 over 14 bits, 960 is 0x03c0.
    expect(size(hand("VP8 ", [0x10, 0x02, 0x00, 0x9d, 0x01, 0x2a, 0x00, 0x05, 0xc0, 0x03]))).toEqual({
      format: "webp",
      width: 1_280,
      height: 960,
    });
  });

  it("walks past what a real JPEG has before its size: fill bytes, stand-alone markers, long segments", () => {
    const two = (n: number) => [(n >> 8) & 255, n & 255];
    const sof = [8, ...two(3_000), ...two(4_000), 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1];
    const parts = [
      0xff, 0xd8,
      0xff, 0xff, // a fill byte before the next marker
      0xff, 0xe0, ...two(16), 0x4a, 0x46, 0x49, 0x46, 0, 1, 1, 0, 0, 1, 0, 1, 0, 0, // JFIF
      0xff, 0x01, // TEM: no length
      0xff, 0xd0, // a restart: no length
      0xff, 0xfe, ...two(6), 1, 2, 3, 4, // a comment
      0xff, 0xdb, ...two(9), 0, 1, 2, 3, 4, 5, 6, // a quantization table
      0xff, 0xc2, ...two(sof.length + 2), ...sof, // progressive: a size all the same
    ];
    expect(codedPicture(pictureOf(Uint8Array.from(parts)))).toEqual({ format: "jpeg", width: 4_000, height: 3_000 });
  });

  it("…and nothing from anything else", () => {
    for (const nothing of [new Uint8Array(0), bytesOf(8), bytesOf(300), bytesOf(1_000)]) {
      expect(codedPicture(nothing)).toBeNull();
    }
    // A JPEG that comes to its pixels, or to its end, before any size was read.
    for (const stop of [0xda, 0xd9]) {
      const stopped = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0xff, stop, 0x00, 0x08, 0, 0, 0, 0, 0, 0];
      expect(codedPicture(pictureOf(Uint8Array.from(stopped))), stop.toString(16)).toBeNull();
    }
    // A WebP whose first chunk is none of the three.
    expect(codedPicture(pictureOf(webpFile("ANIM")))).toBeNull();
    // An animation: its `VP8X` flags say so (the second-least-significant bit).
    expect(codedPicture(pictureOf(extended(640, 480, 0x02)))).toBeNull();
    expect(codedPicture(pictureOf(extended(640, 480, 0x12)))).toBeNull();
    // A WebP too short for its first chunk.
    expect(codedPicture(webpFile("VP8X").slice(0, 29))).toBeNull();
    // A PNG whose first chunk is not IHDR.
    const noHeader = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13, 0x49, 0x44, 0x41, 0x54];
    expect(codedPicture(pictureOf(Uint8Array.from(noHeader)))).toBeNull();
    // A picture that says it has no side.
    expect(codedPicture(pictureOf(pngHead(0, 480)))).toBeNull();
    expect(codedPicture(pictureOf(pngHead(640, 0)))).toBeNull();
    // The most an extended WebP can say: read as said — it is for the one
    // who asked to keep it out of the window, not for the reader.
    expect(codedPicture(pictureOf(extended(1, 1)).map((byte, at) => (at >= 24 ? 255 : byte)))).toEqual({
      format: "webp",
      width: 16_777_216,
      height: 16_777_216,
    });
    // An extended header whose own chunk says less than its ten bytes.
    expect(codedPicture(extended(1_280, 960).map((byte, at) => (at >= 16 && at < 20 ? 0 : byte)))).toBeNull();
  });

  it("an extended WebP says the larger of its canvas and the picture in it, a side at a time: a canvas is never drawn smaller than what it holds", () => {
    // A small canvas around a large lossless picture.
    expect(size(extendedThen(640, 480, ["VP8L", losslessBytes(16_384, 16_384)]))).toEqual({
      format: "webp",
      width: 16_384,
      height: 16_384,
    });
    // A lossy key frame in a canvas of another shape: each side on its own.
    expect(size(extendedThen(1_280, 960, ["VP8 ", frameBytes(300, 2_000)]))).toEqual({
      format: "webp",
      width: 1_280,
      height: 2_000,
    });
    // The picture comes after other chunks, each passed over by its size —
    // a pad byte included.
    expect(size(extendedThen(640, 480, ["ALPH", [0]], ["VP8L", losslessBytes(300, 200)]))).toEqual({
      format: "webp",
      width: 640,
      height: 480,
    });
  });

  it("says which files are one of its four formats before anything else — the ones a file names and keeps its size from are never decoded", () => {
    for (const known of [
      Uint8Array.from([0xff, 0xd8]),
      Uint8Array.from([0xff, 0xd8, 0]),
      pngHead(0, 0).slice(0, 4),
      webpFile("ANIM"),
      gifHead(0, 0).slice(0, 5),
      pictureOf(gifHead(800, 600)),
    ]) {
      expect(sniffsPicture(known)).toBe(true);
    }
    for (const stranger of [new Uint8Array(0), bytesOf(8), bytesOf(300), pngHead(640, 480).slice(0, 3)]) {
      expect(sniffsPicture(stranger)).toBe(false);
    }
  });

  it("from a JPEG cut short, or with a byte a decoder discards, says nothing — never a size it did not read whole", () => {
    const padded = (start: number[]) => Uint8Array.from([...start, ...new Array(100 - start.length).fill(0)]);
    // The start alone; a stuffed zero where a marker should be; a second
    // start of the image.
    for (const start of [[0xff, 0xd8], [0xff, 0xd8, 0xff, 0x00, 0x00, 0x08], [0xff, 0xd8, 0xff, 0xd8]]) {
      expect(codedPicture(padded(start)), start.join(" ")).toBeNull();
    }
    // A size marker cut off before the size is whole — at every byte of it.
    const sof = [0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x7f, 0xff, 0xc2, 0x00, 0x03];
    for (let cut = 2; cut <= 10; cut++) {
      expect(codedPicture(Uint8Array.from(sof.slice(0, cut))), `cut at ${cut}`).toBeNull();
    }
    // Whole, it says what it says: 49,664 by 32,767 — over a gigapixel,
    // which no window here draws or decodes.
    expect(codedPicture(padded(sof))).toEqual({ format: "jpeg", width: 49_664, height: 32_767 });
    // The last byte of its length, which the size is read past, is not read
    // at all: there is no more to read here than the size itself.
    expect(codedPicture(padded(sof.slice(0, 11)))).toEqual({ format: "jpeg", width: 49_664, height: 32_767 });
  });
});

describe("reading a line", () => {
  const json = (value: unknown) => JSON.stringify(value);
  // Pictures as encoders make them: their real header, then bytes.
  const webp = base64(pictureOf(webpHead(640, 480)));
  const jpeg = base64(pictureOf(jpegHead(640, 480)));

  /** The line as a file — the test fails here if it is not one. */
  const readFile = (body: string): FileBody => {
    const read = parseChatBody(body);
    if (read.kind !== "file") throw new Error(`not a file line: ${body.slice(0, 60)}`);
    return read;
  };

  it("words stay words — and so does a line that only looks like a file or a picture", () => {
    for (const text of [
      "hello room",
      "",
      '{"ohfile":{"d":"!!!!","n":"x","m":"","s":4}}',
      '{"ohfile":{"d":"abcde","n":"x","m":"","s":3}}',
      '{"ohfile":{"n":"x"}}',
      '{"ohfile":{"d":"' + "A".repeat(48_001) + '","n":"x","m":"","s":1}}',
      '{"ohfile":' + "[".repeat(10) + "}",
      // Not padded as an encoder pads it — the one form Rust saves.
      json({ ohfile: { d: "aGVsbG8", n: "x", m: "", s: 5 } }),
      json({ ohfile: { d: "aGVsbG8==", n: "x", m: "", s: 5 } }),
      // A kind of picture the line may not name; a picture under the least
      // a reader draws; one over the most a reader takes.
      json({ ohimg: { d: webp, w: 640, h: 480, m: "image/svg+xml" } }),
      json({ ohimg: { d: webp, w: 640, h: 480, m: "image/png" } }),
      json({ ohimg: { d: base64(bytesOf(75)), w: 640, h: 480, m: "image/webp" } }),
      json({ ohimg: { d: base64(bytesOf(36_001)), w: 640, h: 480, m: "image/jpeg" } }),
    ]) {
      expect(parseChatBody(text), text.slice(0, 40)).toEqual({ kind: "text", text });
    }
  });

  it("a file: its bytes whole, its name as it will be saved, its type well-formed, its size the bytes' own count", () => {
    const read = parseChatBody(
      json({ ohfile: { d: "aGVsbG8=", n: "..\\..\\Windows\\system32\\x.dll", m: "TEXT/PLAIN", s: 5 }, t: "" }),
    );
    expect(read).toEqual({
      kind: "file",
      data: "aGVsbG8=",
      name: "x.dll",
      mime: "text/plain",
      size: 5,
      text: "",
    });
    // The size shown is the bytes' own count, whatever the sender said —
    // a huge word, a nonsense one, a low one, or none.
    expect(readFile(json({ ohfile: { d: HELLO, n: "a", m: "", s: 1e9 } })).size).toBe(5);
    expect(readFile(json({ ohfile: { d: HELLO, n: "a", m: "", s: -5 } })).size).toBe(5);
    expect(readFile(json({ ohfile: { d: HELLO, n: "a", m: "", s: 1 } })).size).toBe(5);
    expect(readFile(json({ ohfile: { d: HELLO, n: "a", m: "" } })).size).toBe(5);
    // A caption rides along.
    expect(readFile(json({ ohfile: { d: HELLO, n: "a", m: "", s: 5 }, t: "the notes" })).text).toBe("the notes");
  });

  it("a picture: its bytes say the kind its line names and a size this window draws — and the size they say is the size drawn", () => {
    // The line claims 1 × 1; the picture is 640 × 480.
    const read = parseChatBody(json({ ohimg: { d: webp, w: 1, h: 1, m: "image/webp" }, t: "" }));
    expect(read).toEqual({ kind: "img", src: `data:image/webp;base64,${webp}`, width: 640, height: 480, text: "" });
    expect(parseChatBody(json({ ohimg: { d: jpeg, w: 1, h: 1, m: "image/jpeg" }, t: "" }))).toMatchObject({
      kind: "img",
      width: 640,
      height: 480,
    });
    expect(parseChatBody(json({ ohimg: { d: webp, w: 640, h: 480, m: "image/webp" }, t: "the dog" })).text).toBe(
      "the dog",
    );
  });

  it("a picture is drawn only when its bytes are the picture its line claims", () => {
    const asText = (d: string, m: string) => {
      const line = json({ ohimg: { d, w: 640, h: 480, m }, t: "" });
      expect(parseChatBody(line), line.slice(0, 60)).toEqual({ kind: "text", text: line });
    };
    // Another kind than the one the mime names: a WebP called a JPEG, a PNG
    // called either.
    asText(webp, "image/jpeg");
    asText(jpeg, "image/webp");
    asText(base64(pictureOf(pngHead(640, 480))), "image/webp");
    asText(base64(pictureOf(pngHead(640, 480))), "image/jpeg");
    // Bytes that are no picture at all, or a header that says nothing.
    asText(base64(bytesOf(2_000)), "image/jpeg");
    asText(base64(bytesOf(2_000)), "image/webp");
    const scanFirst = [0xff, 0xd8, 0xff, 0xe0, 0x00, 0x04, 0xff, 0xda, 0x00, 0x08, 0, 0, 0, 0, 0, 0];
    asText(base64(pictureOf(Uint8Array.from(scanFirst))), "image/jpeg");
    // An animation: a few kilobytes whose frames never end are no still
    // picture to draw, however small a first frame says it is.
    const animation = webpHead(640, 480);
    animation[20] = 0x02;
    asText(base64(pictureOf(animation)), "image/webp");
    const animationInside = new Uint8Array(30);
    animationInside.set(webpHead(1, 1));
    animationInside.set([0x41, 0x4e, 0x49, 0x4d], 12);
    asText(base64(pictureOf(animationInside)), "image/webp");
    // A JPEG the reader cannot vouch for: a byte its decoder would throw away.
    asText(base64(pictureOf(Uint8Array.from([0xff, 0xd8, 0xff, 0x00, 0x00, 0x08]))), "image/jpeg");
    // Nothing but base64 reaches the URL: a quote, a bracket, a script.
    for (const bad of ['"', ")", "(", "<script>", " data:text/html,"]) {
      const line = JSON.stringify({ ohimg: { d: webp + bad, w: 640, h: 480, m: "image/webp" }, t: "" });
      expect(parseChatBody(line), bad).toEqual({ kind: "text", text: line });
    }
  });

  it("a picture that claims more pixels than this window draws is no picture: a few kilobytes cannot take the window's memory", () => {
    // The largest the chat makes is 1,280 a side. Twice that still draws.
    const roomy = json({ ohimg: { d: base64(pictureOf(webpHead(2_000, 2_000))), w: 0, h: 0, m: "image/webp" }, t: "" });
    expect(parseChatBody(roomy)).toMatchObject({ kind: "img", width: 2_000, height: 2_000 });
    for (const [d, m] of [
      [base64(pictureOf(webpHead(20_000, 20_000))), "image/webp"],
      [base64(pictureOf(jpegHead(3_000, 3_000))), "image/jpeg"],
    ] as const) {
      const line = json({ ohimg: { d, w: 640, h: 480, m }, t: "" });
      expect(parseChatBody(line)).toEqual({ kind: "text", text: line });
    }
  });
});

describe("names, types and the one word of caution", () => {
  it("a name is the one its file is saved under: one segment, nothing invisible, nothing Windows refuses, bounded — and never an emoji cut in half", () => {
    expect(safeFileName("report.pdf")).toBe("report.pdf");
    expect(safeFileName("C:\\Users\\me\\report.pdf")).toBe("report.pdf");
    expect(safeFileName("../../etc/passwd")).toBe("passwd");
    expect(safeFileName("\u0001\u0002name\u007f")).toBe("name");
    expect(safeFileName(".bashrc")).toBe("bashrc");
    expect(safeFileName("   ")).toBe("");
    expect(safeFileName(null)).toBe("");
    expect(safeFileName(42)).toBe("");
    expect(safeFileName("/")).toBe("");
    expect([...safeFileName("名".repeat(100))]).toHaveLength(80);
    // A character Windows refuses goes, and neither a dot nor a space is last.
    expect(safeFileName("rep:ort.pdf")).toBe("report.pdf");
    expect(safeFileName("9:30 notes.txt")).toBe("930 notes.txt");
    expect(safeFileName("a<b>|?.txt")).toBe("ab.txt");
    expect(safeFileName("name.txt. ")).toBe("name.txt");
    // The characters that turn the text after them are dropped here as Rust
    // drops them when it saves — so a name cannot hide its ending behind a
    // run of them: as it came, this read "family photo 2024" and no more.
    expect(safeFileName("invoice\u202Efdp.exe")).toBe("invoicefdp.exe");
    expect(safeFileName("a\u202Eb\u2066c\u2069d\u200Ee\u200Ff\u061Cg.txt")).toBe("abcdefg.txt");
    expect(safeFileName("family photo 2024" + "\u202E".repeat(63) + ".exe")).toBe("family photo 2024.exe");
    // The controls a key cannot type are dropped the same way — DEL and the
    // C1 range, as Rust's `is_control` counts them, though a name keeps
    // them: with one left in, the cut lands inside a run of them and the
    // ending goes with it.
    expect(safeFileName("\u0001\u007f\u0080\u009f\u0085name")).toBe("name");
    expect(safeFileName("a\u0080b.txt")).toBe("ab.txt");
    expect(safeFileName("a\u009Fb.txt")).toBe("ab.txt");
    expect(safeFileName("family photo 2024" + "\u0080".repeat(63) + ".exe")).toBe("family photo 2024.exe");
    // The zero-width no-break space goes too, and first: JavaScript's trim
    // would take it off the ends alone, and show "exe" with no ending and
    // no word of caution for a file Rust saves as one that runs.
    expect(safeFileName("\uFEFF.exe")).toBe("exe");
    expect(safeFileName("report.pdf\uFEFF")).toBe("report.pdf");
    expect(safeFileName("a\uFEFFb.txt")).toBe("ab.txt");
    expect(safeFileName("\uFEFF")).toBe("");
    expect(fileCaution(safeFileName("\uFEFF.exe"), "application/octet-stream")).toBeNull();
    // Space off the ends before the leading dots go, as when it is saved:
    // " .hidden" is "hidden", not "hidden" with a space left to trim away
    // a letter's worth of the bound. A no-break space is space to both.
    expect(safeFileName(" .hidden")).toBe("hidden");
    expect(safeFileName("\u00a0.hidden")).toBe("hidden");
    expect(safeFileName(" ..hidden ")).toBe("hidden");
    // An emoji is two units: seventy-eight letters and one emoji fill the
    // eighty exactly and stay whole — a letter after it is what the cut
    // takes. Seventy-nine letters, and the emoji would be halved by the
    // cut: it is left out whole, not halved.
    const full = "a".repeat(78) + "😀";
    expect(safeFileName(full)).toBe(full);
    expect(safeFileName(full + "!")).toBe(full);
    expect(safeFileName("a".repeat(79) + "😀")).toBe("a".repeat(79));
  });

  it("a type is a well-formed pair or nothing", () => {
    expect(safeMime("TEXT/PLAIN")).toBe("text/plain");
    expect(safeMime("image/svg+xml")).toBe("image/svg+xml");
    expect(safeMime("text/plain; charset=utf-8")).toBe("application/octet-stream");
    expect(safeMime("")).toBe("application/octet-stream");
    expect(safeMime("<img onerror=alert(1)>")).toBe("application/octet-stream");
    expect(safeMime("a/".repeat(150))).toBe("application/octet-stream");
    expect(safeMime(undefined)).toBe("application/octet-stream");
  });

  it("says program, or web page, for what would run or open as one — by type or by ending, whatever the type claims", () => {
    expect(fileCaution("setup.exe", "application/octet-stream")).toBe("program");
    expect(fileCaution("run.BAT", "")).toBe("program");
    expect(fileCaution("tool", "application/x-msdownload")).toBe("program");
    expect(fileCaution("page.html", "text/html")).toBe("web page");
    expect(fileCaution("drawing.svg", "image/svg+xml")).toBe("web page");
    expect(fileCaution("notes.txt", "text/plain")).toBeNull();
    expect(fileCaution("photo.jpg", "image/jpeg")).toBeNull();
    expect(fileCaution("archive", "application/zip")).toBeNull();
    expect(fileCaution("url", "")).toBeNull();
    // The type is the sender's claim; the ending is on the name.
    expect(fileCaution("invoice.html", "application/octet-stream")).toBe("web page");
    expect(fileCaution("page.HTM", "")).toBe("web page");
    expect(fileCaution("drawing.svgz", "")).toBe("web page");
    expect(fileCaution("setup.EXE", "text/plain")).toBe("program");
    for (const ending of ["url", "msix", "appx", "appinstaller", "msu", "chm", "xll", "ps1", "vhd", "iso"]) {
      expect(fileCaution(`tool.${ending}`, ""), ending).toBe("program");
    }
  });

  it("a version is read as up to four numbers — anything else reads as older, never as newer", () => {
    expect(versionAtLeast("0.18.0", "0.18.0")).toBe(true);
    expect(versionAtLeast("0.18.1", "0.18.0")).toBe(true);
    expect(versionAtLeast("0.19", "0.18.0")).toBe(true);
    expect(versionAtLeast("1.0", "0.18.0")).toBe(true);
    expect(versionAtLeast("0.18", "0.18.0")).toBe(true);
    // A version as a machine pads it is still that version, a build number
    // as a fourth part included (the heartbeat sends two to four).
    expect(versionAtLeast("0.18.0 ", "0.18.0")).toBe(true);
    expect(versionAtLeast("0.18.0.4", "0.18.0")).toBe(true);
    expect(versionAtLeast("0.17.3", "0.18.0")).toBe(false);
    expect(versionAtLeast("0.17.3.9", "0.18.0")).toBe(false);
    expect(versionAtLeast("0.9", "0.18.0")).toBe(false);
    for (const junk of [null, "", "abc", "0.18.0-beta", "0.18.0.1.2"]) {
      expect(versionAtLeast(junk, "0.18.0"), String(junk)).toBe(false);
    }
  });
});

describe("the machine the paperclip waits for", () => {
  it("nobody, when every other machine seen lately draws file lines", () => {
    expect(filesBlockedBy([], NOW)).toBeNull();
    expect(
      filesBlockedBy(
        [machine({ is_self: true, app_version: "0.17.3" }), machine({ label: "MOMS-PC" })],
        NOW,
      ),
    ).toBeNull();
  });

  it("the one seen lately whose Deeparzak is from before file lines — by its name; this machine never counts", () => {
    const behind = machine({ label: "MOMS-PC", app_version: "0.17.3" });
    expect(filesBlockedBy([machine(), behind, machine({ label: "LAPTOP", app_version: null })], NOW)).toBe(
      "MOMS-PC",
    );
    expect(filesBlockedBy([machine({ app_version: "0.17.3", label: "  " })], NOW)).toBe("another computer");
    expect(filesBlockedBy([machine({ is_self: true, app_version: "0.17.3" })], NOW)).toBeNull();
  });

  it("never a machine whose version is not known — unknown is not older, and no update opens a paperclip held for it", () => {
    // The server is told a version only while it keeps the update fields,
    // and a machine just signed in has not told it yet.
    expect(filesBlockedBy([machine({ label: "NEW-PC", app_version: null })], NOW)).toBeNull();
    // On a server that keeps no versions every machine reads null: the
    // paperclip must not shut on all of them for good.
    const self = machine({ is_self: true, label: "THIS-PC", app_version: null });
    const other = machine({ label: "MOMS-PC", app_version: null });
    expect(filesBlockedBy([self, other], NOW)).toBeNull();
    // A known older one among them still waits.
    expect(filesBlockedBy([self, other, machine({ label: "OLD-PC", app_version: "0.17.3" })], NOW)).toBe("OLD-PC");
  });

  it("never a machine on this computer's own version, whatever the floor says — it runs what this one runs", () => {
    const self = machine({ is_self: true, label: "THIS-PC", app_version: "0.17.3" });
    const same = machine({ label: "MOMS-PC", app_version: "0.17.3" });
    // Both under the floor, both on what this one runs: a build numbered
    // below the floor does not shut its own paperclip on the account.
    expect(filesBlockedBy([self, same], NOW)).toBeNull();
    // A machine on another, older version still waits.
    expect(filesBlockedBy([self, same, machine({ label: "LAPTOP", app_version: "0.17.2" })], NOW)).toBe("LAPTOP");
    // This computer's own version unknown: a known older one still waits.
    expect(filesBlockedBy([machine({ is_self: true, app_version: null }), same], NOW)).toBe("MOMS-PC");
  });

  it("a machine silent for as long as the account server keeps a line is not waited for", () => {
    const old = { label: "OLD-PC", app_version: "0.17.3" };
    expect(filesBlockedBy([machine({ ...old, last_seen_at_ms: NOW - MAIL_KEPT_MS + 1 })], NOW)).toBe("OLD-PC");
    expect(filesBlockedBy([machine({ ...old, last_seen_at_ms: NOW - MAIL_KEPT_MS })], NOW)).toBeNull();
    expect(filesBlockedBy([machine({ ...old, last_seen_at_ms: null })], NOW)).toBeNull();
    expect(MAIL_KEPT_MS).toBe(24 * 60 * 60_000);
  });
});

describe("a file in the pane", () => {
  const notes = () => fileLine({ data: HELLO, name: "notes.txt", mime: "text/plain", size: 5 });

  it("shows its name and its size as the Commander says it — and never its bytes as text", () => {
    render(pane(binding({ messages: [message({ body: notes() })] })));
    const chip = document.querySelector(".chat-file") as HTMLElement;
    expect(chip.textContent).toContain("notes.txt");
    expect(chip.textContent).toContain("5 B");
    expect(chip.textContent).toContain(formatBytes(5));
    expect(logText()).not.toContain(HELLO);
    // Nothing is drawn from a file's bytes.
    expect(document.querySelector(".conversation-log img")).toBeNull();
  });

  it("shows the caption its line carries", () => {
    const body = JSON.stringify({ ohfile: { d: HELLO, n: "notes.txt", m: "text/plain", s: 5 }, t: "the notes" });
    render(pane(binding({ messages: [message({ body })] })));
    expect(document.querySelector(".chat-file")?.textContent).toContain("the notes");
  });

  it("Save writes it to Downloads once: the pane says where, the path is on the word, and a second press is not taken", async () => {
    const path = "C:\\Users\\me\\Downloads\\notes.txt";
    const saveFile = vi.fn(async () => path);
    render(pane(binding({ saveFile, messages: [message({ body: notes() })] })));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    // The whole path, said — it may be another Windows account's Downloads.
    expect(await screen.findByText(`Saved to ${path}`)).toBeTruthy();
    expect(saveFile).toHaveBeenCalledTimes(1);
    expect(saveFile).toHaveBeenCalledWith("notes.txt", HELLO);
    const saved = screen.getByRole("button", { name: "Saved" }) as HTMLButtonElement;
    expect(saved.disabled).toBe(true);
    expect(saved.title).toBe(path);
    fireEvent.click(saved);
    expect(saveFile).toHaveBeenCalledTimes(1);
  });

  it("a Save that fails says why, and the Save stays to be pressed again", async () => {
    const path = "C:\\Users\\me\\Downloads\\notes.txt";
    const saveFile = vi
      .fn<() => Promise<string>>()
      .mockResolvedValue(path)
      .mockRejectedValueOnce("Downloads could not be written");
    render(pane(binding({ saveFile, messages: [message({ body: notes() })] })));
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    expect((await screen.findByRole("status")).textContent).toBe("Downloads could not be written");
    // Said by the file itself, and the Save is still there to be pressed.
    fireEvent.click(screen.getByRole("button", { name: "Save" }));
    await screen.findByText(`Saved to ${path}`);
    expect(saveFile).toHaveBeenCalledTimes(2);
  });

  it("a file this machine sent itself is shown without a Save — it is already here", () => {
    render(
      pane(
        binding({
          messages: [
            message({ mine: true, sender: hosting.my_peer ?? "", body: fileLine({ data: HELLO, name: "a.txt", mime: "", size: 5 }) }),
          ],
        }),
      ),
    );
    expect(document.querySelector(".chat-file")?.textContent).toContain("a.txt");
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  });

  it("says what would run, or open as a web page, when the saved file is opened", () => {
    render(
      pane(
        binding({
          messages: [
            message({ body: fileLine({ data: HELLO, name: "setup.exe", mime: "", size: 5 }) }),
            message({ body: fileLine({ data: HELLO, name: "page.html", mime: "text/html", size: 5 }) }),
            message({ body: fileLine({ data: HELLO, name: "photo.jpg", mime: "image/jpeg", size: 5 }) }),
          ],
        }),
      ),
    );
    const chips = [...document.querySelectorAll(".chat-file")].map((chip) => chip.textContent);
    expect(chips[0]).toContain("program");
    expect(chips[1]).toContain("web page");
    expect(chips[2]).not.toMatch(/program|web page/);
  });

  it("a name is shown as its file will be saved — a hidden direction character cannot hide what it ends in", () => {
    // As it came it would read "invoiceexe.pdf"; shown and saved, it is
    // "invoicefdp.exe" — a program, and said to be one.
    const first = render(
      pane(binding({ messages: [message({ body: fileLine({ data: HELLO, name: "invoice\u202Efdp.exe", mime: "", size: 5 }) })] })),
    );
    const chip = document.querySelector(".chat-file") as HTMLElement;
    expect(chip.textContent).toContain("invoicefdp.exe");
    expect(chip.textContent).toContain("program");
    first.unmount();

    // And a run of them cannot push the ending past the bound: the chip
    // names a program, as the saved file is one.
    const hidden = "family photo 2024" + "\u202E".repeat(63) + ".exe";
    render(pane(binding({ messages: [message({ body: fileLine({ data: HELLO, name: hidden, mime: "image/jpeg", size: 5 }) })] })));
    const shown = document.querySelector(".chat-file") as HTMLElement;
    expect(shown.textContent).toContain("family photo 2024.exe");
    expect(shown.textContent).toContain("program");
  });

  it("a picture is drawn from a data URL, at the size its bytes say — not the size its line claims — and has no Save", () => {
    const data = base64(pictureOf(webpHead(640, 480)));
    render(
      pane(binding({ messages: [message({ body: imageLine({ data, width: 12, height: 34, mime: "image/webp" }) })] })),
    );
    const img = document.querySelector("img.chat-img") as HTMLImageElement;
    expect(img.getAttribute("src")).toBe(`data:image/webp;base64,${data}`);
    expect(img.getAttribute("width")).toBe("640");
    expect(img.getAttribute("height")).toBe("480");
    expect(img.alt).toBe("A shared picture");
    expect(screen.queryByRole("button", { name: "Save" })).toBeNull();
  });

  it("a picture this window will not draw is shown as its text, like any line it cannot vouch for", () => {
    const body = imageLine({ data: base64(pictureOf(webpHead(20_000, 20_000))), width: 640, height: 480, mime: "image/webp" });
    render(pane(binding({ messages: [message({ body })] })));
    expect(document.querySelector("img")).toBeNull();
    expect(document.querySelector(".chat-file")).toBeNull();
    expect(logText()).toContain(body.slice(0, 80));
  });

  it("a line that only looks like a file is shown as its text, as before", () => {
    const body = '{"ohfile":{"d":"abcde","n":"x","m":"","s":3}}';
    render(pane(binding({ messages: [message({ body })] })));
    expect(screen.getByText(body)).toBeTruthy();
    expect(document.querySelector(".chat-file")).toBeNull();
  });
});

describe("sharing from the composer", () => {
  const notesFile = () => new File(["hello"], "notes.txt", { type: "text/plain" });

  it("a small file goes out as one line that reads back as the same file", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    const pick = pickField();
    expect(pick.hidden).toBe(true);
    fireEvent.change(pick, { target: { files: [notesFile()] } });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    const read = parseChatBody(send.mock.calls[0]![0]);
    expect(read.kind).toBe("file");
    if (read.kind !== "file") return;
    expect(read.name).toBe("notes.txt");
    expect(read.mime).toBe("text/plain");
    expect(read.size).toBe(5);
    expect(atob(read.data)).toBe("hello");
    expect(utf8Length(send.mock.calls[0]![0])).toBeLessThanOrEqual(CHAT_BODY_MAX_BYTES);
    // Emptied after the pick, so the same file can go again.
    expect(pick.value).toBe("");
  });

  it("a file over the budget is not sent — the pane says the limit, in the Commander's words, and where larger files go", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    fireEvent.change(pickField(), {
      target: { files: [new File([bytesOf(FILE_BUDGET_BYTES + 1)], "big.bin")] },
    });
    expect(await screen.findByText(TOO_BIG)).toBeTruthy();
    expect(send).not.toHaveBeenCalled();
    expect(shareButton().title).toContain(`up to ${LIMIT}`);
    // The same figure the Commander shows for a file of that size.
    expect(LIMIT).toBe("23.4 KB");
  });

  it("the budget itself is the most that goes", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    fireEvent.change(pickField(), {
      target: { files: [new File([bytesOf(FILE_BUDGET_BYTES)], "edge.bin")] },
    });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(parseChatBody(send.mock.calls[0]![0]).kind).toBe("file");
  });

  it("an empty file is not sent — the pane says it is empty", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    fireEvent.change(pickField(), { target: { files: [new File([], "nothing.txt")] } });
    expect(await screen.findByText("That file is empty — there is nothing to send.")).toBeTruthy();
    expect(send).not.toHaveBeenCalled();
  });

  it("a picture goes out shrunk, as a picture's line", async () => {
    const data = base64(pictureOf(webpHead(320, 240)));
    vi.mocked(stubbedShrink).mockResolvedValue({ data, width: 320, height: 240, mime: "image/webp", bytes: 300 });
    const send = sendOf();
    render(pane(binding({ send })));
    const picture = new File([bytesOf(500_000)], "photo.jpg", { type: "image/jpeg" });
    fireEvent.change(pickField(), { target: { files: [picture] } });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(stubbedShrink).toHaveBeenCalledWith(picture);
    expect(parseChatBody(send.mock.calls[0]![0])).toMatchObject({ kind: "img", width: 320, height: 240 });
  });

  it("a picture this window could not shrink goes as a file, and the pane says so", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    fireEvent.change(pickField(), {
      target: { files: [new File([bytesOf(2_000)], "photo.heic", { type: "image/heic" })] },
    });
    expect(await screen.findByText("That picture goes as a file — this window could not shrink it.")).toBeTruthy();
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(parseChatBody(send.mock.calls[0]![0])).toMatchObject({ kind: "file", name: "photo.heic", size: 2_000 });
  });

  it("a picture that could not be shrunk and is too big as a file is not sent", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    fireEvent.change(pickField(), {
      target: { files: [new File([bytesOf(FILE_BUDGET_BYTES + 1)], "photo.png", { type: "image/png" })] },
    });
    expect(await screen.findByText(TOO_BIG)).toBeTruthy();
    expect(send).not.toHaveBeenCalled();
  });

  it("a paste of a file shares it; a paste of words is left to the field", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    const input = screen.getByLabelText("Room message");
    expect(fireEvent.paste(input, { clipboardData: { files: [], getData: () => "words" } })).toBe(true);
    expect(send).not.toHaveBeenCalled();
    const event = fireEvent.paste(input, { clipboardData: { files: [notesFile()], getData: () => "" } });
    expect(event).toBe(false);
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(parseChatBody(send.mock.calls[0]![0])).toMatchObject({ kind: "file", name: "notes.txt" });
  });

  it("a paste of several files takes the first and says so", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    const input = screen.getByLabelText("Room message");
    fireEvent.paste(input, { clipboardData: { files: [notesFile(), notesFile(), notesFile()], getData: () => "" } });
    expect(await screen.findByText("Files go one at a time — only the first one was taken.")).toBeTruthy();
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(parseChatBody(send.mock.calls[0]![0])).toMatchObject({ kind: "file", name: "notes.txt" });
  });

  it("a paste while a file is still going is turned away, and said", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    const input = screen.getByLabelText("Room message");
    const paste = () => fireEvent.paste(input, { clipboardData: { files: [notesFile()], getData: () => "" } });
    // Two in the same moment: the first is still being read.
    paste();
    paste();
    expect(await screen.findByText("One file at a time — the first is still going.")).toBeTruthy();
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    // The pane's sentence goes by itself: no file is sent for the second.
    await act(async () => {
      await Promise.resolve();
    });
    expect(send).toHaveBeenCalledTimes(1);
  });

  it("while a machine is behind, the paperclip waits for it and says which one; a paste is told the same", async () => {
    const send = sendOf();
    render(pane(binding({ send }), "MOMS-PC"));
    expect(shareButton().disabled).toBe(true);
    expect(shareButton().title).toBe(
      "Update MOMS-PC from its page first — its Deeparzak cannot show files yet",
    );
    fireEvent.click(shareButton());
    fireEvent.change(pickField(), { target: { files: [notesFile()] } });
    expect(send).not.toHaveBeenCalled();
    const input = screen.getByLabelText("Room message");
    fireEvent.paste(input, { clipboardData: { files: [notesFile()], getData: () => "" } });
    expect(await screen.findByText("Update MOMS-PC from its page first — then files can be shared.")).toBeTruthy();
    expect(send).not.toHaveBeenCalled();
  });

  it("the pane's sentence goes by itself after a moment", async () => {
    vi.useFakeTimers({ shouldAdvanceTime: true });
    try {
      render(pane(binding()));
      fireEvent.change(pickField(), { target: { files: [new File([], "nothing.txt")] } });
      expect(await screen.findByText("That file is empty — there is nothing to send.")).toBeTruthy();
      await act(async () => {
        vi.advanceTimersByTime(6_500);
      });
      expect(screen.queryByText("That file is empty — there is nothing to send.")).toBeNull();
    } finally {
      vi.useRealTimers();
    }
  });

  it("a send Rust refuses is said, with Rust's own reason — for a file", async () => {
    const send = sendOf().mockRejectedValueOnce(REFUSED);
    render(pane(binding({ send })));
    fireEvent.change(pickField(), { target: { files: [notesFile()] } });
    expect(await screen.findByText(`It could not be sent. ${REFUSED}`)).toBeTruthy();
  });

  it("…and for words, which are kept in the field", async () => {
    const send = sendOf().mockRejectedValueOnce(REFUSED);
    render(pane(binding({ send })));
    const input = screen.getByLabelText("Room message") as HTMLInputElement;
    fireEvent.change(input, { target: { value: "  hey  " } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    expect(await screen.findByText(`It could not be sent. ${REFUSED}`)).toBeTruthy();
    expect(input.value).toBe("hey");
  });

  it("a failure that is not a command's text says its message all the same", async () => {
    const send = sendOf().mockRejectedValueOnce(new Error("the chat node stopped"));
    render(pane(binding({ send })));
    fireEvent.change(pickField(), { target: { files: [notesFile()] } });
    expect(await screen.findByText("It could not be sent. the chat node stopped")).toBeTruthy();
  });

  it("one file at a time: a second pick in the same moment is not taken — the next one after is", async () => {
    const send = sendOf();
    render(pane(binding({ send })));
    const first = new File(["hello"], "first.txt", { type: "text/plain" });
    const second = new File(["hello"], "second.txt", { type: "text/plain" });
    fireEvent.change(pickField(), { target: { files: [first] } });
    // The first is still being read.
    fireEvent.change(pickField(), { target: { files: [second] } });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(parseChatBody(send.mock.calls[0]![0])).toMatchObject({ kind: "file", name: "first.txt" });
    // Once it is out, the next is taken.
    fireEvent.change(pickField(), { target: { files: [second] } });
    await waitFor(() => expect(send).toHaveBeenCalledTimes(2));
    expect(parseChatBody(send.mock.calls[1]![0])).toMatchObject({ kind: "file", name: "second.txt" });
  });
});

describe("the picture ladder — the real one, over a stubbed decoder, canvas and encoder", () => {
  type Answer = { type: string; size: number } | null;
  type Rule = (width: number, height: number, type: string, quality: number) => Answer;

  /** What a canvas keeps of `fillStyle`: the colours it has always taken.
   *  A value it does not take leaves the last one there. */
  const CANVAS_TAKES = /^(#[0-9a-f]{6}|rgba?\([\d\s,.%]+\))$/i;

  /** Stubs the three browser calls the ladder makes; returns what it asked
   *  of the encoder, in order, and the context it drew with — whose
   *  `fillStyle` keeps only what a canvas would keep, and every value it
   *  was handed. */
  function stub(bitmap: { width: number; height: number }, rule: Rule) {
    const close = vi.fn();
    vi.stubGlobal("createImageBitmap", vi.fn(async () => ({ ...bitmap, close })));
    let fill = "#000000";
    const handed: string[] = [];
    const ctx = {
      imageSmoothingEnabled: false,
      imageSmoothingQuality: "",
      fillRect: vi.fn(),
      drawImage: vi.fn(),
      get fillStyle() {
        return fill;
      },
      set fillStyle(value: string) {
        handed.push(value);
        if (CANVAS_TAKES.test(value)) fill = value;
      },
    };
    vi.spyOn(HTMLCanvasElement.prototype, "getContext").mockReturnValue(ctx as unknown as CanvasRenderingContext2D);
    const asked: Array<[number, number, string, number]> = [];
    vi.spyOn(HTMLCanvasElement.prototype, "toBlob").mockImplementation(function (
      this: HTMLCanvasElement,
      callback: BlobCallback,
      type?: string,
      quality?: number,
    ) {
      const askedType = type ?? "";
      asked.push([this.width, this.height, askedType, quality ?? 0]);
      const answer = rule(this.width, this.height, askedType, quality ?? 0);
      callback(answer ? new Blob([bytesOf(answer.size)], { type: answer.type }) : null);
    });
    return { close, ctx, handed, asked };
  }

  /** A fresh copy of the real module: it remembers the encoder's answer. */
  async function realShrink() {
    vi.resetModules();
    const real = await vi.importActual<typeof import("../components/chatImage")>("../components/chatImage");
    return real.shrinkImage;
  }

  const blob = () => new Blob([bytesOf(500_000)], { type: "image/jpeg" });

  it("a WebP encoder: the first edge that fits wins, a side is never enlarged, and the original is let go", async () => {
    const { close, ctx, asked } = stub({ width: 4000, height: 3000 }, (_w, _h, type) => ({
      type,
      size: 100,
    }));
    const shrink = await realShrink();
    const image = await shrink(blob());
    expect(image).toMatchObject({ width: 1280, height: 960, mime: "image/webp", bytes: 100 });
    expect(atob(image!.data)).toHaveLength(100);
    // The one-by-one question, then one encode: the first quality fit.
    expect(asked).toEqual([
      [1, 1, "image/webp", 0.5],
      [1280, 960, "image/webp", 0.75],
    ]);
    expect(ctx.drawImage).toHaveBeenCalledTimes(1);
    expect(ctx.drawImage.mock.calls[0]!.slice(1)).toEqual([0, 0, 1280, 960]);
    // WebP keeps transparency: nothing is laid under the picture.
    expect(ctx.fillRect).not.toHaveBeenCalled();
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("a small picture is never made larger", async () => {
    stub({ width: 800, height: 600 }, (_w, _h, type) => ({ type, size: 100 }));
    const image = await (await realShrink())(blob());
    expect(image).toMatchObject({ width: 800, height: 600 });
  });

  /** A JPEG encoder that answers WebP requests with a PNG, and makes a
   *  JPEG of as many bytes as the test's rule says. */
  const jpegOnly = (size: (width: number, height: number, quality: number) => number): Rule => (
    width,
    height,
    type,
    quality,
  ) => ({
    type: type === "image/webp" ? "image/png" : "image/jpeg",
    size: type === "image/webp" ? 0 : size(width, height, quality),
  });

  /** What the stylesheet answered for the bubble's colour. */
  const stylesheetSays = (backgroundColor: string) =>
    vi.stubGlobal("getComputedStyle", vi.fn(() => ({ backgroundColor })));

  it("no WebP: JPEG, and the ladder walks the edges and the qualities until it fits", async () => {
    const { ctx, asked, close } = stub(
      { width: 4000, height: 3000 },
      jpegOnly((width, height, quality) => Math.round(width * height * quality * 0.07)),
    );
    const image = await (await realShrink())(blob());
    // 1280 px is over the budget at every quality; 1024 px fits at 0.4.
    expect(image).toMatchObject({ width: 1024, height: 768, mime: "image/jpeg", bytes: 22_020 });
    expect(asked.slice(1).map(([w, , , q]) => `${w}@${q}`)).toEqual([
      "1280@0.75",
      "1280@0.62",
      "1280@0.5",
      "1280@0.4",
      "1024@0.75",
      "1024@0.62",
      "1024@0.5",
      "1024@0.4",
    ]);
    // One canvas per edge, laid once before its four qualities.
    expect(ctx.fillRect).toHaveBeenCalledTimes(2);
    expect(ctx.fillRect.mock.calls[0]).toEqual([0, 0, 1280, 960]);
    expect(close).toHaveBeenCalledTimes(1);
  });

  it("a transparent picture is laid on the bubble's colour where the stylesheet resolves it", async () => {
    stylesheetSays("rgb(22, 33, 58)");
    const { ctx, handed } = stub({ width: 400, height: 300 }, jpegOnly(() => 100));
    expect(await (await realShrink())(blob())).toMatchObject({ mime: "image/jpeg" });
    // White first, the colour over it: the canvas is asked, not trusted.
    expect(handed).toEqual(["#ffffff", "rgb(22, 33, 58)"]);
    expect(ctx.fillStyle).toBe("rgb(22, 33, 58)");
  });

  it("…and on white where it does not — a colour in a syntax the canvas does not take, or none at all", async () => {
    // This page resolves nothing (jsdom hands back the rule as written).
    const unresolved = stub({ width: 400, height: 300 }, jpegOnly(() => 100));
    await (await realShrink())(blob());
    expect(unresolved.handed).toEqual(["#ffffff", "var(--panel-2)"]);
    expect(unresolved.ctx.fillStyle).toBe("#ffffff");

    // A browser may hand a mix back in a newer syntax than a canvas reads.
    stylesheetSays("color(srgb 0.16471 0.2902 0.3098)");
    const newer = stub({ width: 400, height: 300 }, jpegOnly(() => 100));
    await (await realShrink())(blob());
    expect(newer.handed).toEqual(["#ffffff", "color(srgb 0.16471 0.2902 0.3098)"]);
    expect(newer.ctx.fillStyle).toBe("#ffffff");
  });

  it("a picture that claims more pixels than this window decodes is let alone: its size is read first, and nothing decodes it", async () => {
    // Twenty thousand a side in a few kilobytes: a gigabyte to decode.
    const bomb = new Blob([pictureOf(pngHead(20_000, 20_000), 5_000)], { type: "image/png" });
    const decode = vi.fn(async () => {
      throw new Error("must not be reached");
    });
    vi.stubGlobal("createImageBitmap", decode);
    expect(await (await realShrink())(bomb)).toBeNull();
    expect(decode).not.toHaveBeenCalled();

    // A camera's photo — twelve megapixels, its size a little way in after
    // the thumbnail — is shrunk.
    const photo = new Blob([pictureOf(jpegHead(4_000, 3_000, 70_000), 500_000)], { type: "image/jpeg" });
    stub({ width: 4_000, height: 3_000 }, (_w, _h, type) => ({ type, size: 100 }));
    expect(await (await realShrink())(photo)).toMatchObject({ width: 1280, height: 960 });
  });

  it("a file that names one of these formats and will not say its size is let alone too: nothing decodes it to find out", async () => {
    const decode = vi.fn(async () => {
      throw new Error("must not be reached");
    });
    vi.stubGlobal("createImageBitmap", decode);
    const toBlob = vi.spyOn(HTMLCanvasElement.prototype, "toBlob");
    // A JPEG that is its start and nothing a decoder would read the same
    // way: bytes no marker opens, a byte its decoder throws away, and a
    // size marker cut off before the size.
    for (const junk of [
      [0xff, 0xd8, 0, 0, 1, 2, 3],
      [0xff, 0xd8, 0xff, 0x00, 0x00, 0x08],
      [0xff, 0xd8, 0xff, 0xc0, 0x00, 0x11, 0x08, 0x7f],
    ]) {
      const file = new Blob([Uint8Array.from(junk)], { type: "image/jpeg" });
      expect(await (await realShrink())(file), junk.join(" ")).toBeNull();
    }
    // An animated WebP: no still is made of it — its first frame says
    // nothing about what decoding it takes.
    const animation = webpHead(640, 480);
    animation[20] = 0x02;
    expect(await (await realShrink())(new Blob([pictureOf(animation)], { type: "image/webp" }))).toBeNull();
    // A GIF whose screen has no side.
    expect(await (await realShrink())(new Blob([pictureOf(gifHead(0, 0))], { type: "image/gif" }))).toBeNull();
    expect(decode).not.toHaveBeenCalled();
    expect(toBlob).not.toHaveBeenCalled();
  });

  it("a size is looked for in the first megabyte, and no further", async () => {
    const decode = vi.fn(async () => {
      throw new Error("must not be reached");
    });
    vi.stubGlobal("createImageBitmap", decode);
    // A JPEG that keeps its size past the megabyte: let alone, as one that
    // keeps it altogether.
    const deep = new Blob([pictureOf(jpegHead(4_000, 3_000, 1_100_000), 1_600_000)], { type: "image/jpeg" });
    expect(await (await realShrink())(deep)).toBeNull();
    // A GIF that says a screen of four hundred megapixels.
    const bomb = new Blob([pictureOf(gifHead(20_000, 20_000), 5_000)], { type: "image/gif" });
    expect(await (await realShrink())(bomb)).toBeNull();
    expect(decode).not.toHaveBeenCalled();

    // A size a million bytes in — eighteen long segments first — is read,
    // and the picture shrunk.
    const wide = new Blob([pictureOf(jpegHead(4_000, 3_000, 1_000_000), 1_600_000)], { type: "image/jpeg" });
    stub({ width: 4_000, height: 3_000 }, (_w, _h, type) => ({ type, size: 100 }));
    expect(await (await realShrink())(wide)).toMatchObject({ width: 1280, height: 960 });
    // A GIF of an ordinary size too: its screen is read, and it is shrunk.
    const gif = new Blob([pictureOf(gifHead(800, 600), 5_000)], { type: "image/gif" });
    stub({ width: 800, height: 600 }, (_w, _h, type) => ({ type, size: 100 }));
    expect(await (await realShrink())(gif)).toMatchObject({ width: 800, height: 600 });
  });

  it("an encode too small for a reader of the line to draw is no fit", async () => {
    // 40 bytes are 56 characters: under the 100 every reader asks.
    const tiny = stub({ width: 2, height: 2 }, (_w, _h, type) => ({ type, size: 40 }));
    expect(await (await realShrink())(blob())).toBeNull();
    // Every edge by every quality was passed over, and the original let go.
    expect(tiny.asked).toHaveLength(1 + 7 * 4);
    expect(tiny.close).toHaveBeenCalledTimes(1);

    // Big enough at a later quality: taken there.
    stub({ width: 2, height: 2 }, (_w, _h, type, quality) => ({ type, size: quality < 0.6 ? 40 : 120 }));
    expect(await (await realShrink())(blob())).toMatchObject({ bytes: 120 });
  });

  it("a file that is no picture this window can decode makes nothing, and nothing is drawn", async () => {
    vi.stubGlobal("createImageBitmap", vi.fn(async () => Promise.reject(new Error("bad image"))));
    const toBlob = vi.spyOn(HTMLCanvasElement.prototype, "toBlob");
    expect(await (await realShrink())(blob())).toBeNull();
    expect(toBlob).not.toHaveBeenCalled();
  });

  it("a picture that fits nowhere on the ladder makes nothing — and the original is let go all the same", async () => {
    const { close, asked } = stub({ width: 100, height: 100 }, (_w, _h, type) => ({ type, size: 30_000 }));
    expect(await (await realShrink())(blob())).toBeNull();
    // Every edge by every quality: seven by four.
    expect(asked).toHaveLength(1 + 7 * 4);
    expect(close).toHaveBeenCalledTimes(1);
  });
});

describe("the hook's Save", () => {
  it("goes to Rust as it is, under the two names — and a refusal comes back as it was said", async () => {
    vi.mocked(api.roomsFileSave).mockRejectedValueOnce("Downloads could not be written");
    const { result } = renderHook(() => useHumanRooms());
    await expect(result.current.saveFile("notes.txt", HELLO)).rejects.toBe("Downloads could not be written");
    expect(api.roomsFileSave).toHaveBeenCalledWith("notes.txt", HELLO);
  });
});
