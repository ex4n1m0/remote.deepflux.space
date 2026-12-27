/** 0.8.0 GUI tests: the top menu bar's open/pick behavior (the circle
 * toast and Add-machine item died with ADR-009; Diagnostics and "Trusted
 * machines…" with ADR-020). 0.21.0: the Config menu's "Sign out ‹user
 * name›" (the owner: "add the ability to log off and login with different
 * user name and passwords"). */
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

  /** The bar with somebody signed in — 0.21.0: the Config menu's sign-out.
   *  (No default for the verb: a test passes none on purpose.) */
  const barSignedInAs = (userName: string | null | undefined, onSignOut: (() => void) | undefined) =>
    render(
      <MenuBar
        version="0.21.0"
        onOpenConfig={noop}
        onAbout={noop}
        onCheckForUpdates={noop}
        onQuit={noop}
        theme="light"
        onSetTheme={noop}
        userName={userName}
        onSignOut={onSignOut}
      />,
    );

  it("Config → \"Sign out ‹user name›\" names who is signed in and fires the verb — nothing asks, and the menu closes (0.21.0, the owner)", () => {
    const onSignOut = vi.fn();
    barSignedInAs("someone", onSignOut);
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    const menu = screen.getByRole("menu");
    // Last, under a line of its own: Settings… | a line | the two looks | a line | Sign out.
    expect(within(menu).getByRole("menuitem", { name: "Sign out someone" })).toBeTruthy();
    expect(within(menu).getAllByRole("menuitem").map((item) => item.textContent)).toEqual(["Settings…", "Sign out someone"]);
    expect(within(menu).getAllByRole("menuitemradio").map((item) => item.textContent)).toEqual(["Dark theme", "Light theme"]);
    expect(within(menu).getAllByRole("separator")).toHaveLength(2);
    // The press itself is the whole of it: no question comes up.
    fireEvent.click(within(menu).getByRole("menuitem", { name: "Sign out someone" }));
    expect(onSignOut).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("menu")).toBeNull();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.queryByRole("dialog")).toBeNull();
  });

  it("nobody signed in — no name wired — the Config menu carries no sign-out, and no second line", () => {
    barSignedInAs(null, noop);
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    const menu = screen.getByRole("menu");
    expect(within(menu).queryByRole("menuitem", { name: /Sign out/ })).toBeNull();
    expect(within(menu).getAllByRole("separator")).toHaveLength(1);
  });

  it("a name with no verb wired draws nothing either — the item is where both are", () => {
    barSignedInAs("someone", undefined);
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    expect(screen.queryByRole("menuitem", { name: /Sign out/ })).toBeNull();
  });

  it("a session with no name to show (from before the account) draws the verb alone", () => {
    const onSignOut = vi.fn();
    barSignedInAs("", onSignOut);
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    fireEvent.click(within(screen.getByRole("menu")).getByRole("menuitem", { name: "Sign out" }));
    expect(onSignOut).toHaveBeenCalledTimes(1);
  });
});
