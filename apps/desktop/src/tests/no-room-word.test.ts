/** ADR-020: the room word is gone from the window — structurally and on the
 * wire. The ipc module is the ONLY bridge to Rust: the chat's surface is
 * the state, send and rotate, none of which carries a word, so no code in
 * the window can send one. The account's chat starts with the sign-in and
 * ends with the account. (2026-12-22: one verb more, the save of a file
 * shared in the chat — a name and the line's own text, no word of any
 * room.) */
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
  it("the chat's ipc surface is the state, send, rotate and a file's save — no join, no leave", () => {
    const verbs = Object.keys(api)
      .filter((name) => name.startsWith("rooms"))
      .sort();
    expect(verbs).toEqual(["roomsFileSave", "roomsRotate", "roomsSend", "roomsState"]);
    expect("roomsJoin" in api).toBe(false);
    expect("roomsLeave" in api).toBe(false);
  });

  it("no call of that surface carries a word — only the text of a message, or a shared file's name and bytes", async () => {
    await api.roomsState();
    expect(invoke).toHaveBeenLastCalledWith("rooms_state");
    await api.roomsSend("hello");
    expect(invoke).toHaveBeenLastCalledWith("rooms_send", { text: "hello" });
    await api.roomsRotate();
    expect(invoke).toHaveBeenLastCalledWith("rooms_rotate");
    await api.roomsFileSave("notes.txt", "aGVsbG8=");
    expect(invoke).toHaveBeenLastCalledWith("rooms_file_save", { name: "notes.txt", data: "aGVsbG8=" });
    expect(vi.mocked(invoke).mock.calls.some(([command]) => /join|leave|word/i.test(command))).toBe(
      false,
    );
  });
});
