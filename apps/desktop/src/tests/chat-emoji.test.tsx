/** Emoji in the Only Humans Chat (2026-12-22, the owner: "we can just bring
 * the small file sharing and emojis"). The set is Only Humans' own and
 * every glyph of it is one emoji; the picker opens from the composer's
 * button, puts a glyph where the caret is, keeps the last few picked, and
 * closes on Escape, on a press outside, or on its own button. An emoji
 * rides an ordinary line: nothing new crosses to Rust for it. */

import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { HumanRoomConversation } from "../components/HumanRoomConversation";
import { EMOJI_CATEGORIES } from "../components/emojiCategories";
import { RECENT_MAX, rememberRecent, validEmoji } from "../components/chatEmoji";
import type { HumanRoomState } from "../types";
import type { AssistantBinding } from "../hooks/useAssistant";
import type { HumanRoomsBinding } from "../hooks/useHumanRooms";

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

afterEach(cleanup);

// The panel holds hundreds of buttons, every one named for its glyph: they
// are looked up by reading that attribute — not by asking each button its
// name (slow), and not through a selector (this test DOM's selectors do
// not match a value that holds an emoji).
const named = (label: string): HTMLButtonElement[] => {
  const found: HTMLButtonElement[] = [];
  for (const button of document.querySelectorAll<HTMLButtonElement>("button[aria-label]")) {
    if (button.getAttribute("aria-label") === label) found.push(button);
  }
  return found;
};
const emojiButton = () => named("Emoji")[0]!;
const glyph = (label: string) => named(label)[0]!;
const message = () => screen.getByLabelText("Room message") as HTMLInputElement;
const sendButton = () => document.querySelector(".conversation-compose button.primary") as HTMLButtonElement;
const panel = () => document.querySelector(".emoji-pop");
const EVERY = EMOJI_CATEGORIES.reduce((count, [, glyphs]) => count + glyphs.length, 0);

/** The labels of a grid's buttons, in order. */
const labels = (grid: Element) => [...grid.querySelectorAll("button")].map((b) => b.getAttribute("aria-label"));

/** What the panel's headings say. */
const headings = () => [...panel()!.querySelectorAll("h3")].map((heading) => heading.textContent);

/** The recents row: the panel's first grid, there only once something was picked. */
const recents = () => labels(panel()!.querySelector(".emoji-grid")!);

describe("the set (Only Humans' own list)", () => {
  it("is ten named groups, and no glyph repeats inside one", () => {
    expect(EMOJI_CATEGORIES.map(([name]) => name)).toEqual([
      "faces",
      "hands",
      "hearts",
      "nature",
      "animals",
      "food",
      "play",
      "travel",
      "things",
      "signs",
    ]);
    expect(EVERY).toBeGreaterThan(600);
    for (const [, glyphs] of EMOJI_CATEGORIES) {
      expect(new Set(glyphs).size, "no glyph twice in one grid").toBe(glyphs.length);
    }
  });

  it("every glyph is one emoji by the shape rule, and none is a country flag", () => {
    for (const [, glyphs] of EMOJI_CATEGORIES) {
      for (const emoji of glyphs) {
        expect(validEmoji(emoji), emoji).toBe(true);
        expect(emoji, emoji).not.toMatch(/[\u{1F1E6}-\u{1F1FF}]/u);
      }
    }
  });
});

describe("the shape rule", () => {
  it("takes an emoji, with its tone, its mark, and its joins", () => {
    for (const good of ["😀", "👍🏽", "❤️", "❤", "👨‍👩‍👧", "🇫🇷", "1️⃣", "🧑‍🚀"]) {
      expect(validEmoji(good), good).toBe(true);
    }
  });

  it("takes nothing else — the rule a reaction from another machine is read under", () => {
    // Words, a mark that is no emoji's, one pictographic right after
    // another (a join needs its character), more than eight.
    for (const bad of ["", "ab", "a", " ", "😀a", "a😀", "😀👍", "😀\n", "😀".repeat(9)]) {
      expect(validEmoji(bad), JSON.stringify(bad)).toBe(false);
    }
    for (const bad of [null, undefined, 42, {}, ["😀"]]) {
      expect(validEmoji(bad)).toBe(false);
    }
    // A join that ends in the join character, or in nothing, is no emoji.
    expect(validEmoji("👨‍👩‍")).toBe(false);
  });
});

describe("the recents", () => {
  it("the new glyph first, once; the rest keep their order; at most eight; the list given is not touched", () => {
    const before = ["😀", "🎉", "❤️"];
    expect(rememberRecent(before, "🎉")).toEqual(["🎉", "😀", "❤️"]);
    expect(before).toEqual(["😀", "🎉", "❤️"]);
    let kept: string[] = [];
    const picked = EMOJI_CATEGORIES[0][1].slice(0, RECENT_MAX + 3);
    for (const emoji of picked) kept = rememberRecent(kept, emoji);
    expect(kept).toHaveLength(RECENT_MAX);
    // The newest first: the last picked is the first of them.
    expect(kept[0]).toBe(picked[picked.length - 1]);
    expect(kept).not.toContain(picked[0]);
  });
});

describe("the picker in the composer", () => {
  it("opens from its button over the log, by groups, a button for every glyph; its button is marked open", () => {
    render(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    expect(emojiButton().getAttribute("aria-expanded")).toBe("false");
    expect(panel()).toBeNull();
    fireEvent.click(emojiButton());
    expect(emojiButton().getAttribute("aria-expanded")).toBe("true");
    expect(panel()!.getAttribute("role")).toBe("dialog");
    expect(panel()!.getAttribute("aria-label")).toBe("Emoji");
    expect(headings()).toEqual(EMOJI_CATEGORIES.map(([name]) => name));
    expect(panel()!.querySelectorAll("button")).toHaveLength(EVERY);
    expect(panel()!.querySelectorAll("button.emoji-glyph")).toHaveLength(EVERY);
  });

  it("puts the glyph where the caret is, over a selection too, and stays open for the next one", () => {
    render(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    const input = message();
    fireEvent.change(input, { target: { value: "abcd" } });
    input.setSelectionRange(1, 3);
    fireEvent.click(emojiButton());
    // A glyph's press does not take the caret out of the message.
    expect(fireEvent.mouseDown(glyph("😀"))).toBe(false);
    fireEvent.click(glyph("😀"));
    expect(input.value).toBe("a😀d");
    expect(input.selectionStart).toBe(3);
    // Still open, and the glyph is in the recents now, alone until a second.
    expect(panel()).not.toBeNull();
    expect(recents()).toEqual(["😀"]);
    // A picked glyph has two buttons now, its group's and the recents':
    // either puts it in.
    expect(named("😀")).toHaveLength(2);
    fireEvent.click(named("🎉")[0]!);
    // The caret stays after what was put in: the next one follows it.
    expect(input.value).toBe("a😀🎉d");
    expect(input.selectionStart).toBe(5);
    expect(recents()).toEqual(["🎉", "😀"]);
  });

  it("closes on Escape, on a press outside, and on its own button — which is not a press outside", () => {
    render(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    fireEvent.click(emojiButton());
    fireEvent.keyDown(document, { key: "Escape" });
    expect(panel()).toBeNull();

    fireEvent.click(emojiButton());
    fireEvent.mouseDown(document.body);
    expect(panel()).toBeNull();

    fireEvent.click(emojiButton());
    // A real press on the button is a mousedown, then a click: one toggle.
    fireEvent.mouseDown(emojiButton());
    expect(panel()).not.toBeNull();
    fireEvent.click(emojiButton());
    expect(panel()).toBeNull();
  });

  it("its listeners come off the document with the pane", () => {
    const removed = vi.spyOn(document, "removeEventListener");
    const { unmount } = render(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    fireEvent.click(emojiButton());
    unmount();
    const types = removed.mock.calls.map(([type]) => type);
    expect(types).toContain("mousedown");
    expect(types).toContain("keydown");
  });

  it("goes with the composer when the chat is no longer ready — nothing can be put in a field that cannot send", () => {
    const dropped = { ...hosting, room: null, status: "searching" };
    const { rerender } = render(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    fireEvent.click(emojiButton());
    expect(panel()).not.toBeNull();
    rerender(<HumanRoomConversation assistant={assistant} rooms={binding({ state: dropped })} onClose={() => {}} />);
    expect(panel()).toBeNull();
    expect(emojiButton().getAttribute("aria-expanded")).toBe("false");
    expect(message()).toHaveProperty("disabled", true);
    // Ready again: closed, until asked for.
    rerender(<HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />);
    expect(panel()).toBeNull();
    expect(emojiButton()).toHaveProperty("disabled", false);
  });

  it("an emoji rides an ordinary line: Send hands the words and the glyph to the room, nothing else", async () => {
    const send = vi.fn(async (_text: string) => {});
    render(<HumanRoomConversation assistant={assistant} rooms={binding({ send })} onClose={() => {}} />);
    const input = message();
    fireEvent.change(input, { target: { value: "hi " } });
    input.setSelectionRange(3, 3);
    fireEvent.click(emojiButton());
    fireEvent.click(glyph("😀"));
    fireEvent.click(sendButton());
    await waitFor(() => expect(send).toHaveBeenCalledTimes(1));
    expect(send).toHaveBeenCalledWith("hi 😀");
  });

  it("waits with the composer until the room is ready", () => {
    render(
      <HumanRoomConversation assistant={assistant} rooms={binding({ state: { ...hosting, room: null, status: "searching" } })} onClose={() => {}} />,
    );
    expect(emojiButton()).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: "Share a file" })).toHaveProperty("disabled", true);
  });
});
