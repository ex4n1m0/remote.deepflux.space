/** What a tool call reads as in the Agent panel. The tools of ADR-021 each
 * have a line of their own — a person's words, not the raw name — and a tool
 * the panel does not know still shows, by that name. (The Rust side holds
 * its own list to the dispatcher; this holds the panel to the tools that
 * were added with their lines.) */
import { describe, expect, it } from "vitest";
import { toolLine } from "../components/AssistantPanel";

describe("toolLine", () => {
  it("says what each tool added in ADR-021 does, in a person's words", () => {
    const table: Array<[string, RegExp]> = [
      ["local_screenshot", /looks at/i],
      ["local_click", /clicks/i],
      ["local_drag", /drags/i],
      ["local_scroll", /scrolls/i],
      ["local_type_text", /types/i],
      ["local_press_key", /presses a key/i],
      ["local_move", /pointer/i],
      ["monitors_list", /displays/i],
      ["ui_tree", /controls/i],
      ["ui_find", /control/i],
      ["ui_press", /press/i],
      ["ui_set_text", /types/i],
      ["window_arrange", /window/i],
      ["open", /opens/i],
      ["clipboard_get", /clipboard/i],
      ["clipboard_set", /clipboard/i],
      ["volume", /volume/i],
      ["brightness", /brightness/i],
      ["display_mode", /display/i],
      ["screen_warmth", /warmth/i],
      ["session_state", /machine/i],
      ["system_status", /status/i],
      ["service_list", /services/i],
      ["service_start", /starts a service/i],
      ["service_stop", /stops a service/i],
      ["wifi", /wi-fi/i],
      ["bluetooth", /bluetooth/i],
      ["web_read", /web page/i],
      ["web_search", /searches the web/i],
      // Older tools that showed as their raw names until 2026-12-20.
      ["machines_list", /machines/i],
      ["settings_get", /settings/i],
      ["settings_set", /settings/i],
      ["windows_update_check", /windows updates/i],
      ["windows_update_install", /windows updates/i],
      ["local_task", /maintenance/i],
      ["schedule_list", /scheduled/i],
      ["schedule_remove", /scheduled/i],
      ["startup_list", /startup/i],
      ["startup_toggle", /startup/i],
      ["download_cancel", /download/i],
    ];
    for (const [name, words] of table) {
      const line = toolLine(name);
      expect(line.label, name).toMatch(words);
      // Never the fallback: the raw name with underscores as spaces.
      expect(line.label, name).not.toBe(name.replaceAll("_", " "));
      expect(line.icon, name).not.toBe("tool");
    }
  });

  it("still shows a tool it does not know, by its own name", () => {
    expect(toolLine("something_new").label).toBe("something new");
    expect(toolLine("something_new").icon).toBe("tool");
  });
});
