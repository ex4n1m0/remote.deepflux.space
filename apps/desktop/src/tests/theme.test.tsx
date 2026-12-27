/** The two looks of the window (the owner, 2026-12-20): which one a machine
 *  starts with, how the choice is kept and put on the root, the Config
 *  menu's two theme items, and the stylesheet's contract — the two themes
 *  define the same tokens, every value of both is pinned (the dark ones are
 *  the window's own colors), and no color lives outside the two blocks.
 *  jsdom here has no storage (no origin): the tests give it an in-memory
 *  one, and one takes it away. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, within } from "@testing-library/react";
import {
  DEFAULT_THEME,
  THEMES,
  THEME_STORAGE_KEY,
  applyTheme,
  isTheme,
  readTheme,
  writeTheme,
  type Theme,
} from "../theme";
import { useTheme } from "../hooks/useTheme";
import { MenuBar } from "../components/MenuBar";
import css from "../styles.css?raw";

function memoryStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (key: string) => map.get(key) ?? null,
    key: (index: number) => [...map.keys()][index] ?? null,
    removeItem: (key: string) => {
      map.delete(key);
    },
    setItem: (key: string, value: string) => {
      map.set(key, String(value));
    },
  } satisfies Storage;
}

const giveStorage = (storage: Storage | undefined) =>
  Object.defineProperty(window, "localStorage", { value: storage, configurable: true, writable: true });
const store = () => window.localStorage as unknown as Storage;
const rootTheme = () => document.documentElement.dataset.theme;

beforeEach(() => {
  giveStorage(memoryStorage());
  delete document.documentElement.dataset.theme;
});

afterEach(() => {
  cleanup();
  delete document.documentElement.dataset.theme;
});

describe("the choice", () => {
  it("a machine that has not chosen starts with the light theme (the owner, 2026-12-20)", () => {
    expect(DEFAULT_THEME).toBe("light");
    expect(readTheme()).toBe("light");
  });

  it("two themes, no more: dark and light", () => {
    expect([...THEMES]).toEqual(["dark", "light"]);
    expect(isTheme("dark")).toBe(true);
    expect(isTheme("light")).toBe(true);
    for (const notOne of ["Dark", "blue", "", "1"]) expect(isTheme(notOne)).toBe(false);
  });

  it("the theme it kept is the one it starts with — the dark one too, now that light is the default", () => {
    writeTheme("dark");
    expect(store().getItem(THEME_STORAGE_KEY)).toBe("dark");
    expect(readTheme()).toBe("dark");
  });

  it("a kept value that is no theme starts nothing", () => {
    for (const junk of ["blue", "", "LIGHT", "1"]) {
      store().setItem(THEME_STORAGE_KEY, junk);
      expect(readTheme()).toBe("light");
    }
  });

  it("no storage to be had: the light theme, and keeping a choice is no error", () => {
    giveStorage(undefined);
    expect(readTheme()).toBe("light");
    expect(() => writeTheme("dark")).not.toThrow();
  });

  it("a storage that cannot be had, or refuses: the light theme, and keeping a choice is no error", () => {
    Object.defineProperty(window, "localStorage", {
      configurable: true,
      get: () => {
        throw new DOMException("The operation is insecure.", "SecurityError");
      },
    });
    expect(readTheme()).toBe("light");
    expect(() => writeTheme("dark")).not.toThrow();
    const refuse = () => {
      throw new DOMException("The quota was exceeded.", "QuotaExceededError");
    };
    giveStorage({ getItem: refuse, setItem: refuse } as unknown as Storage);
    expect(readTheme()).toBe("light");
    expect(() => writeTheme("dark")).not.toThrow();
  });

  it("showing a theme is the root element's data-theme", () => {
    applyTheme("light");
    expect(rootTheme()).toBe("light");
    applyTheme("dark");
    expect(rootTheme()).toBe("dark");
  });
});

function ThemeReader({ onTheme }: { onTheme: (theme: Theme) => void }) {
  const [theme, setTheme] = useTheme();
  onTheme(theme);
  return <button onClick={() => setTheme("dark")}>dark</button>;
}

describe("useTheme", () => {
  it("starts from the theme that was kept, with it on the root", () => {
    writeTheme("dark");
    const seen: Theme[] = [];
    render(<ThemeReader onTheme={(theme) => seen.push(theme)} />);
    expect(seen[0]).toBe("dark");
    expect(rootTheme()).toBe("dark");
  });

  it("nothing kept: the light theme; a change goes on the root and into the storage", () => {
    const seen: Theme[] = [];
    render(<ThemeReader onTheme={(theme) => seen.push(theme)} />);
    expect(seen[0]).toBe("light");
    expect(rootTheme()).toBe("light");
    expect(store().getItem(THEME_STORAGE_KEY)).toBe("light");
    fireEvent.click(screen.getByRole("button", { name: "dark" }));
    expect(seen.at(-1)).toBe("dark");
    expect(rootTheme()).toBe("dark");
    expect(store().getItem(THEME_STORAGE_KEY)).toBe("dark");
  });
});

describe("the Config menu's two themes", () => {
  const noop = () => {};

  function openConfig(theme: Theme, onSetTheme = vi.fn()) {
    render(<MenuBar version="0.16.1" onOpenConfig={noop} onAbout={noop} onCheckForUpdates={noop} onQuit={noop} theme={theme} onSetTheme={onSetTheme} />);
    fireEvent.click(screen.getByRole("button", { name: "Config" }));
    return { menu: within(screen.getByRole("menu")), onSetTheme };
  }

  const checked = (item: HTMLElement) => item.getAttribute("aria-checked");
  const hasCheck = (item: HTMLElement) => item.querySelector(".menu-check svg") !== null;

  it("two items of one group, below a line: the current theme is the checked one", () => {
    const { menu } = openConfig("dark");
    const dark = menu.getByRole("menuitemradio", { name: "Dark theme" });
    const light = menu.getByRole("menuitemradio", { name: "Light theme" });
    expect(checked(dark)).toBe("true");
    expect(checked(light)).toBe("false");
    expect(hasCheck(dark)).toBe(true);
    expect(hasCheck(light)).toBe(false);
    expect(menu.getByRole("separator")).toBeTruthy();
    // The rest of the menu is as it was, minus the folded-away Advanced
    // (2026-12-20): one entry to configuration.
    expect(menu.getByRole("menuitem", { name: "Settings…" })).toBeTruthy();
    expect(menu.queryByRole("menuitem", { name: "Advanced…" })).toBeNull();
  });

  it("with the light theme showing, the check is on the other one", () => {
    const { menu } = openConfig("light");
    expect(checked(menu.getByRole("menuitemradio", { name: "Dark theme" }))).toBe("false");
    expect(checked(menu.getByRole("menuitemradio", { name: "Light theme" }))).toBe("true");
  });

  it("picking one names it, and closes the menu", () => {
    const { menu, onSetTheme } = openConfig("dark");
    fireEvent.click(menu.getByRole("menuitemradio", { name: "Light theme" }));
    expect(onSetTheme).toHaveBeenCalledTimes(1);
    expect(onSetTheme).toHaveBeenCalledWith("light");
    expect(screen.queryByRole("menu")).toBeNull();
  });
});

describe("the stylesheet's two themes", () => {
  /** The text of a rule block that starts with `selector {`. */
  function block(selector: string): string {
    const start = css.indexOf(`${selector} {`);
    expect(start, `${selector} is in the stylesheet`).toBeGreaterThanOrEqual(0);
    const open = css.indexOf("{", start);
    const end = css.indexOf("\n}\n", open);
    return css.slice(open + 1, end);
  }
  const tokensOf = (text: string) => [...text.matchAll(/(--[a-z0-9-]+)\s*:/g)].map((m) => m[1]!);
  /** Every token of a block with its value, as it is written. */
  const valuesOf = (text: string) =>
    Object.fromEntries([...text.matchAll(/(--[a-z0-9-]+)\s*:\s*([^;]+);/g)].map((m) => [m[1]!, m[2]!.trim()]));
  const sorted = (names: string[]) => [...names].sort();
  const valueOf = (text: string, token: string) =>
    text.match(new RegExp(`${token}:\\s*([^;]+);`))?.[1]?.trim();

  const dark = block(":root");
  const light = block(':root[data-theme="light"]');
  const rules = css.replace(block(":root"), "").replace(block(':root[data-theme="light"]'), "");

  /** The dark theme, every value: the colors the window always had. Held
   *  on 2026-12-20 against the stylesheet from before the themes existed,
   *  token by token and declaration by declaration. (0.21.0: the four
   *  switch-pill tokens went with the rail's "on"/"off" switch — nothing
   *  reads them any more.) */
  const DARK = {
    "--bg": "#0b1120",
    "--panel": "#111a2e",
    "--panel-2": "#16213a",
    "--line": "#24334f",
    "--text": "#e2e8f0",
    "--muted": "#8fa1bd",
    "--accent": "#38bdf8",
    "--good": "#34d399",
    "--warn": "#fbbf24",
    "--bad": "#f87171",
    "--progress": "#818cf8",
    "--primary": "#38bdf8",
    "--on-primary": "#06283a",
    "--own-bg": "#1d4ed833",
    "--own-line": "#1d4ed866",
    "--error-bg": "#7f1d1d80",
    "--error-line": "#ef4444b3",
    "--error-text": "#fecaca",
    "--error-strong": "#fca5a5",
    "--unsent-bg": "#b91c1c0f",
    "--unsent-line": "#b91c1c66",
    "--scrim": "rgba(4, 8, 18, 0.66)",
    "--shadow-pop": "0 12px 32px rgba(0, 0, 0, 0.45)",
    "--shadow-modal": "0 24px 64px rgba(0, 0, 0, 0.5)",
  };

  /** The light theme, every value: the website's paper, ink and brown. */
  const LIGHT = {
    "--bg": "#eae2d4",
    "--panel": "var(--bg)",
    "--panel-2": "color-mix(in srgb, var(--text) 7%, var(--bg))",
    "--line": "rgba(150, 92, 24, 0.42)",
    "--text": "#1a292e",
    "--muted": "#965c18",
    "--accent": "var(--muted)",
    "--good": "#15803d",
    "--warn": "#a16207",
    "--bad": "#b91c1c",
    "--progress": "var(--text)",
    "--primary": "var(--text)",
    "--on-primary": "var(--bg)",
    "--own-bg": "color-mix(in srgb, var(--muted) 14%, var(--bg))",
    "--own-line": "var(--line)",
    "--error-bg": "color-mix(in srgb, var(--bad) 8%, var(--bg))",
    "--error-line": "color-mix(in srgb, var(--bad) 45%, transparent)",
    "--error-text": "#7f1d1d",
    "--error-strong": "#991b1b",
    "--unsent-bg": "color-mix(in srgb, var(--bad) 6%, var(--bg))",
    "--unsent-line": "color-mix(in srgb, var(--bad) 40%, transparent)",
    "--scrim": "color-mix(in srgb, var(--text) 45%, transparent)",
    "--shadow-pop": "0 12px 32px color-mix(in srgb, var(--text) 20%, transparent)",
    "--shadow-modal": "0 24px 64px color-mix(in srgb, var(--text) 24%, transparent)",
  };

  /** Colors CSS has names for, that a rule might say instead of a token. */
  const NAMED = [
    "white",
    "black",
    "red",
    "green",
    "blue",
    "yellow",
    "orange",
    "purple",
    "pink",
    "brown",
    "gray",
    "grey",
    "cyan",
    "magenta",
    "silver",
    "gold",
    "ivory",
  ];

  it("the two themes define the same tokens, none missing on either side", () => {
    expect(tokensOf(dark).length).toBeGreaterThan(20);
    expect(sorted(tokensOf(light))).toEqual(sorted(tokensOf(dark)));
    // Each once.
    expect(new Set(tokensOf(dark)).size).toBe(tokensOf(dark).length);
  });

  it("the dark theme, every value of it: the ones the window always had", () => {
    expect(valuesOf(dark)).toEqual(DARK);
  });

  it("the light theme, every value of it", () => {
    expect(valuesOf(light)).toEqual(LIGHT);
  });

  it("every token a rule reads is defined, and no color is written outside the two blocks", () => {
    const defined = new Set(tokensOf(css));
    for (const [, name] of css.matchAll(/var\((--[a-z0-9-]+)/g)) {
      expect(defined.has(name!), `${name} is defined`).toBe(true);
    }
    // What the rules say, without their comments (a comment may name a color).
    const said = rules.replace(/\/\*[\s\S]*?\*\//g, "");
    expect(said).not.toMatch(/#[0-9a-fA-F]{3,8}\b/);
    expect(said).not.toMatch(/rgba?\(/);
    expect(said).not.toMatch(/hsla?\(/);
    // The newer ways of writing a color, and the colors CSS has names for.
    expect(said).not.toMatch(/\b(?:oklch|oklab|lab|lch|hwb|color)\(/);
    for (const named of NAMED) {
      expect(said, named).not.toMatch(new RegExp(`(?<![a-zA-Z-])${named}(?![a-zA-Z-])`));
    }
  });

  it("the dark theme is the window's own colors, the ones it always had", () => {
    expect(valueOf(dark, "--bg")).toBe("#0b1120");
    expect(valueOf(dark, "--panel")).toBe("#111a2e");
    expect(valueOf(dark, "--panel-2")).toBe("#16213a");
    expect(valueOf(dark, "--line")).toBe("#24334f");
    expect(valueOf(dark, "--text")).toBe("#e2e8f0");
    expect(valueOf(dark, "--muted")).toBe("#8fa1bd");
    expect(valueOf(dark, "--accent")).toBe("#38bdf8");
    expect(valueOf(dark, "--primary")).toBe("#38bdf8");
    expect(valueOf(dark, "--on-primary")).toBe("#06283a");
    expect(valueOf(dark, "--own-bg")).toBe("#1d4ed833");
    expect(valueOf(dark, "--error-text")).toBe("#fecaca");
    expect(dark).toMatch(/color-scheme:\s*dark/);
  });

  it("the light theme is the website's: the paper behind, the ink and the brown", () => {
    expect(valueOf(light, "--bg")).toBe("#eae2d4");
    expect(valueOf(light, "--text")).toBe("#1a292e");
    expect(valueOf(light, "--muted")).toBe("#965c18");
    expect(valueOf(light, "--accent")).toBe("var(--muted)");
    // The panes are the paper itself; the primary button the ink, as on the
    // website, with the paper written on it.
    expect(valueOf(light, "--panel")).toBe("var(--bg)");
    expect(valueOf(light, "--primary")).toBe("var(--text)");
    expect(valueOf(light, "--on-primary")).toBe("var(--bg)");
    expect(light).toMatch(/color-scheme:\s*light/);
  });

  it("the rail's online sign is the status color, and the switch's rules are gone with the switch (0.21.0)", () => {
    // Green while the account saw the computer inside the window; outside
    // it the dot keeps its own grey (`.dot` reads --muted) — no second color.
    expect(rules).toMatch(/\.rail-box \.dot\.on \{\s*background: var\(--good\);\s*\}/);
    expect(rules).not.toMatch(/\.rail-box \.dot\.off/);
    expect(rules).not.toMatch(/\.rail-switch/);
    expect(rules).not.toMatch(/--pill-/);
  });

  it("what only the light theme needs is keyed to it — the dark theme's rules are untouched", () => {
    expect(rules).toMatch(/:root\[data-theme="light"\] textarea\s*\{/);
    expect(rules).toMatch(/:root\[data-theme="light"\] button\.primary:hover/);
    expect(rules).not.toMatch(/\ntextarea\s*\{/);
    // And nothing else is keyed to a theme: every other rule is the dark
    // theme's, as it was.
    const keyed = [...rules.matchAll(/:root\[data-theme="light"\][^{]*/g)]
      .map((match) => match[0].trim())
      // (the light block's own head line is still in `rules`)
      .filter((selector) => selector !== ':root[data-theme="light"]');
    expect(keyed.sort()).toEqual([
      ':root[data-theme="light"] button.primary:hover:not(:disabled)',
      ':root[data-theme="light"] input',
      ':root[data-theme="light"] textarea',
    ]);
  });
});
