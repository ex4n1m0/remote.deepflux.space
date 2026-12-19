/** ADR-020: the room word is gone from the window — structurally and on the
 * wire. The ipc module is the ONLY bridge to Rust: the chat's surface is
 * the state, send and rotate, none of which carries a word, so no code in
 * the window can send one. The account's chat starts with the sign-in and
 * ends with the account. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { invoke } from "@tauri-apps/api/core";
import { api } from "../ipc";

vi.mock("@tauri-apps/api/core", () => ({
  invoke: vi.fn(async () => undefined),
}));

afterEach(() => {
  vi.mocked(invoke).mockClear();
});

describe("no room word in the window (ADR-020)", () => {
  it("the chat's ipc surface is the state, send and rotate — no join, no leave", () => {
    const verbs = Object.keys(api)
      .filter((name) => name.startsWith("rooms"))
      .sort();
    expect(verbs).toEqual(["roomsRotate", "roomsSend", "roomsState"]);
    expect("roomsJoin" in api).toBe(false);
    expect("roomsLeave" in api).toBe(false);
  });

  it("no call of that surface carries a word — only the text of a message", async () => {
    await api.roomsState();
    expect(invoke).toHaveBeenLastCalledWith("rooms_state");
    await api.roomsSend("hello");
    expect(invoke).toHaveBeenLastCalledWith("rooms_send", { text: "hello" });
    await api.roomsRotate();
    expect(invoke).toHaveBeenLastCalledWith("rooms_rotate");
    expect(vi.mocked(invoke).mock.calls.some(([command]) => /join|leave|word/i.test(command))).toBe(
      false,
    );
  });
});
