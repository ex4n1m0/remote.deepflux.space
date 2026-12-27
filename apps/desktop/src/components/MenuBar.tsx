/** Top menu bar (0.8.0 GUI restructure): File / Config / Help. Everything
 *  configurable moves off the main surface into these menus — the workspace
 *  keeps only machines, chat, and the assistant. In-app HTML (not a native
 *  OS menu) so it matches the shell's styling; no extra Tauri permissions.
 *  Click-outside and Esc close; items are real buttons. The Config menu
 *  also carries the two looks of the window (2026-12-20): the dark theme
 *  and the light one, the current one checked. The same day: "Open website"
 *  went (window.open opens nothing inside the app's WebView — the owner
 *  met it dead), and with the one-item Advanced category folded into
 *  Settings the Config menu carries Settings… and the two looks. 0.21.0
 *  (the owner): Sign out ‹user name› joined them, last under a line —
 *  it was three levels deep (Config → Settings… → Account → Sign out). */
import { useEffect, useRef, useState } from "react";
import { Icon } from "./Icon";
import type { Theme } from "../theme";

export type MenuId = "file" | "config" | "help";

export interface MenuItemDef {
  id: string;
  label: string;
  /** Right-aligned hint (shortcut). */
  hint?: string;
  onPick: () => void;
  /** One of a group of items (the theme): true while it is the current
   *  one. Such an item reads as chosen, with the check before its label. */
  checked?: boolean;
}

/** A line between groups of items. */
export interface MenuSeparatorDef {
  id: string;
  separator: true;
}

export type MenuEntry = MenuItemDef | MenuSeparatorDef;

export interface MenuBarProps {
  version: string | null;
  onOpenConfig: () => void;
  onAbout: () => void;
  /** ADR-008: force an update check now (Help menu). */
  onCheckForUpdates: () => void;
  onQuit: () => void;
  /** The theme showing, and the way to change it (Config menu). */
  theme: Theme;
  onSetTheme: (theme: Theme) => void;
  /** 0.21.0 (the owner: "add the ability to log off and login with
   *  different user name and passwords"): who is signed in, and the
   *  sign-out verb — the Config menu's "Sign out ‹user name›", with no
   *  confirmation. It is the same sign-out the Settings dialog's button
   *  makes. Both optional: the item renders only where both are wired
   *  (App) — signed out, there is nobody to name. An empty name (a session
   *  from before the account) draws the verb alone. */
  userName?: string | null;
  onSignOut?: () => void;
}

export function MenuBar({
  version,
  onOpenConfig,
  onAbout,
  onCheckForUpdates,
  onQuit,
  theme,
  onSetTheme,
  userName,
  onSignOut,
}: MenuBarProps) {
  const [open, setOpen] = useState<MenuId | null>(null);
  const barRef = useRef<HTMLDivElement | null>(null);
  // 0.21.0: under a line of its own, last in the menu.
  const signOut: MenuEntry[] =
    onSignOut && userName != null
      ? [
          { id: "sign-out-sep", separator: true },
          { id: "sign-out", label: userName ? `Sign out ${userName}` : "Sign out", onPick: onSignOut },
        ]
      : [];

  useEffect(() => {
    if (!open) return;
    const onDown = (event: MouseEvent) => {
      if (barRef.current && !barRef.current.contains(event.target as Node)) {
        setOpen(null);
      }
    };
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") setOpen(null);
    };
    window.addEventListener("mousedown", onDown);
    window.addEventListener("keydown", onKey);
    return () => {
      window.removeEventListener("mousedown", onDown);
      window.removeEventListener("keydown", onKey);
    };
  }, [open]);

  const menu = (id: MenuId, label: string, entries: MenuEntry[]) => (
    <div className="menu" key={id}>
      <button
        type="button"
        className={`menu-button${open === id ? " menu-open" : ""}`}
        aria-haspopup="menu"
        aria-expanded={open === id}
        onClick={() => setOpen((current) => (current === id ? null : id))}
      >
        {label}
      </button>
      {open === id ? (
        <div className="menu-dropdown" role="menu">
          {entries.map((entry) =>
            "separator" in entry ? (
              <div key={entry.id} className="menu-sep" role="separator" />
            ) : (
              <button
                key={entry.id}
                type="button"
                role={entry.checked === undefined ? "menuitem" : "menuitemradio"}
                aria-checked={entry.checked}
                className="menu-item"
                onClick={() => {
                  setOpen(null);
                  entry.onPick();
                }}
              >
                <span className="menu-item-main">
                  {entry.checked === undefined ? null : (
                    <span className="menu-check" aria-hidden="true">
                      {entry.checked ? <Icon name="check" size={14} /> : null}
                    </span>
                  )}
                  {entry.label}
                </span>
                {entry.hint ? <span className="menu-hint">{entry.hint}</span> : null}
              </button>
            ),
          )}
        </div>
      ) : null}
    </div>
  );

  return (
    <div className="menu-bar" ref={barRef} role="menubar" aria-label="Application menu">
      {menu("file", "File", [{ id: "quit", label: "Quit Deeparzak", onPick: onQuit }])}
      {menu("config", "Config", [
        // ADR-020: the pairing list is gone — with it "Trusted machines…".
        // 2026-12-20: the one-item Advanced category folded into Settings.
        { id: "settings", label: "Settings…", onPick: onOpenConfig },
        { id: "theme-sep", separator: true },
        // The two looks: the current one is the checked one.
        {
          id: "theme-dark",
          label: "Dark theme",
          checked: theme === "dark",
          onPick: () => onSetTheme("dark"),
        },
        {
          id: "theme-light",
          label: "Light theme",
          checked: theme === "light",
          onPick: () => onSetTheme("light"),
        },
        ...signOut,
      ])}
      {menu("help", "Help", [
        // ADR-020: the remote-control engine is gone — with it Diagnostics.
        // 2026-12-20: "Open website" is gone too — window.open opens
        // nothing inside the app's WebView, so the item never worked.
        {
          id: "about",
          label: "About Deeparzak",
          hint: version ? `v${version}` : undefined,
          onPick: onAbout,
        },
        {
          id: "check-updates",
          label: "Check for updates…",
          onPick: onCheckForUpdates,
        },
      ])}
    </div>
  );
}
