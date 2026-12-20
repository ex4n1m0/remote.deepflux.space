/** The window's two looks (the owner, 2026-12-20): the dark one it always
 *  had, and a light one in the website's colors — the paper that is the
 *  logo's own background, the black ink and the brown. Which one shows is
 *  the person's choice, kept on this machine; a machine that has not chosen
 *  starts with the light one (the owner's ruling the same day: it was the
 *  dark one until then). The choice is the root element's `data-theme`,
 *  which the stylesheet's light block keys on — put there before the window
 *  first draws (main.tsx), so it never flashes the other theme. */
import { machineStore } from "./state/machineStore";

export type Theme = "dark" | "light";

export const THEMES: readonly Theme[] = ["dark", "light"];

/** What a machine starts with when it has kept no choice. */
export const DEFAULT_THEME: Theme = "light";

/** Where this machine keeps the choice. */
export const THEME_STORAGE_KEY = "deeparzak.theme";

export function isTheme(value: unknown): value is Theme {
  return value === "dark" || value === "light";
}

/** The theme this machine starts with: the one it kept, else the default.
 *  A kept value that is no theme starts nothing. */
export function readTheme(): Theme {
  let raw: string | null = null;
  try {
    raw = machineStore()?.getItem(THEME_STORAGE_KEY) ?? null;
  } catch {
    raw = null;
  }
  return isTheme(raw) ? raw : DEFAULT_THEME;
}

/** Keep the choice on this machine. A storage that refuses it is not an
 *  error the person needs to hear: the choice simply is not kept. */
export function writeTheme(theme: Theme): void {
  try {
    machineStore()?.setItem(THEME_STORAGE_KEY, theme);
  } catch {
    // Not kept.
  }
}

/** Show a theme: the root element's `data-theme`. */
export function applyTheme(theme: Theme): void {
  document.documentElement.dataset.theme = theme;
}
