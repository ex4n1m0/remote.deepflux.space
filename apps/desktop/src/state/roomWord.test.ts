/** Pure-helper tests for the room-word rule (ADR-013 D4/P3, shared since
 * ADR-019): the two places a word is typed — the room gate and the rail's
 * join modal — agree on what a word is and what reaches the join verb. */

import { describe, expect, it } from "vitest";
import { normalizeRoomWord } from "./roomWord";

describe("normalizeRoomWord", () => {
  it("takes the typed word trimmed — the text the join verb sends", () => {
    expect(normalizeRoomWord("  studio ")).toBe("studio");
    expect(normalizeRoomWord("purple otter")).toBe("purple otter");
  });

  it("leaves the case alone — the Rust side lower-cases the word", () => {
    expect(normalizeRoomWord("Studio")).toBe("Studio");
  });

  it("is empty for nothing but space — no join is attempted", () => {
    expect(normalizeRoomWord("")).toBe("");
    expect(normalizeRoomWord("   ")).toBe("");
    expect(normalizeRoomWord("\t\n ")).toBe("");
  });
});
