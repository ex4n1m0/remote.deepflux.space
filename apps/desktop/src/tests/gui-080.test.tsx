/** 0.8.0 GUI tests: the top menu bar's open/pick behavior (the circle
 * toast and Add-machine item died with ADR-009; Diagnostics and "Trusted
 * machines…" with ADR-020). */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import { MenuBar } from "../components/MenuBar";

afterEach(cleanup);

describe("MenuBar (File / Config / Help)", () => {
  const noop = () => {};

  function renderBar(
    picks: {
      quit?: () => void;
      config?: () => void;
      about?: () => void;
      checkUpdates?: () => void;
      theme?: "dark" | "light";
    } = {},
  ) {
    return render(
      <MenuBar
        version="0.10.0"
        onOpenConfig={() => picks.config?.()}
        onAbout={picks.about ?? noop}
        onCheckForUpdates={picks.checkUpdates ?? noop}
        onQuit={picks.quit ?? noop}
        theme={picks.theme ?? "dark"}
        onSetTheme={noop}
      />,
    );
  }

  it("fires Check for updates from the Help menu (ADR-008)", () => {
    const checkUpdates = vi.fn();
    renderBar({ checkUpdates });
    fireEvent.click(screen.getByRole("button", { name: "Help" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Check for updates…" }));
    expect(checkUpdates).toHaveBeenCalled();
  });

  it("opens a menu on click and closes on Escape", () => {
    renderBar();
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    expect(screen.getByRole("menu")).toBeTruthy();
    fireEvent.keyDown(window, { key: "Escape" });
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("closes on click-outside", () => {
    renderBar();
    fireEvent.click(screen.getByRole("button", { name: "File" }));
    expect(screen.getByRole("menuitem", { name: "Quit Deeparzak" })).toBeTruthy();
    fireEvent.mouseDown(document.body);
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("fires the picked item (Config → Settings…)", () => {
    const config = vi.fn();
    renderBar({ config });
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Settings…" }));
    expect(config).toHaveBeenCalled();
    expect(screen.queryByRole("menu")).toBeNull();
  });

  it("fires Quit from the File menu", () => {
    const quit = vi.fn();
    renderBar({ quit });
    fireEvent.click(screen.getByRole("button", { name: "File" }));
    fireEvent.click(screen.getByRole("menuitem", { name: "Quit Deeparzak" }));
    expect(quit).toHaveBeenCalled();
  });

  it("offers no Diagnostics, no Trusted machines, no Open website, no Advanced (ADR-020; 2026-12-20: the last two went)", () => {
    // Each item's label (the first span — the second, when there is one,
    // is the right-aligned hint).
    const labels = (menu: HTMLElement) =>
      within(menu).getAllByRole("menuitem").map((item) => item.querySelector("span")?.textContent);
    renderBar();
    fireEvent.click(screen.getByRole("button", { name: "Help" }));
    expect(labels(screen.getByRole("menu"))).toEqual([
      "About Deeparzak",
      "Check for updates…",
    ]);
    // window.open opens nothing inside the app's WebView: the item was
    // dead in the real window — gone.
    expect(screen.queryByRole("menuitem", { name: /Open website/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Diagnostics/ })).toBeNull();
    fireEvent.keyDown(window, { key: "Escape" });
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    // One entry point to configuration: the one-item Advanced category
    // folded into Settings.
    expect(labels(screen.getByRole("menu"))).toEqual(["Settings…"]);
    expect(screen.queryByRole("menuitem", { name: /Advanced/ })).toBeNull();
    expect(screen.queryByRole("menuitem", { name: /Trusted machines/ })).toBeNull();
  });
});
