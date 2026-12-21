/** The tab strip (ADR-025 "What it is"): Arzak first, then one Commander
 *  tab per computer of the account — `Commander · This PC` always first
 *  among those, then the account's machines in the rail's order and names.
 *  role=tablist/tab with aria-selected; Left and Right move between tabs
 *  (focus follows), Ctrl+1…Ctrl+9 pick the nth tab of the strip. */
import { useEffect, useRef, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { sameTab, type ViewTab } from "../viewTab";

export interface TabDesc {
  /** The tab's stable id — its form in storage (`arzak`, `commander:`,
   * `commander:<machine key>`), and its key in the strip. */
  id: string;
  label: string;
  tab: ViewTab;
}

export function ViewTabs({ tabs, selected, onSelect }: {
  tabs: TabDesc[];
  selected: ViewTab;
  onSelect: (tab: ViewTab) => void;
}) {
  const listRef = useRef<HTMLDivElement | null>(null);

  // Ctrl+1…Ctrl+9: the nth tab of the strip, wherever focus is.
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (!event.ctrlKey || event.altKey || event.metaKey) return;
      const nth = Number(event.key);
      if (!Number.isInteger(nth) || nth < 1 || nth > 9) return;
      const picked = tabs[nth - 1];
      if (picked) {
        event.preventDefault();
        onSelect(picked.tab);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [tabs, onSelect]);

  const onListKey = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (event.key !== "ArrowLeft" && event.key !== "ArrowRight") return;
    event.preventDefault();
    const at = tabs.findIndex((t) => sameTab(t.tab, selected));
    if (at === -1) return;
    const next =
      event.key === "ArrowLeft" ? Math.max(0, at - 1) : Math.min(tabs.length - 1, at + 1);
    if (next === at) return;
    onSelect(tabs[next].tab);
    // Focus goes with the selection (roving tabindex).
    const buttons = listRef.current?.querySelectorAll<HTMLButtonElement>("[role='tab']");
    buttons?.[next]?.focus();
  };

  return (
    <div className="view-tabs" role="tablist" aria-label="Views" ref={listRef} onKeyDown={onListKey}>
      {tabs.map((t) => (
        <button
          key={t.id}
          type="button"
          role="tab"
          className="view-tab"
          aria-selected={sameTab(t.tab, selected)}
          tabIndex={sameTab(t.tab, selected) ? 0 : -1}
          onClick={() => onSelect(t.tab)}
          title={t.label}
        >
          {t.label}
        </button>
      ))}
    </div>
  );
}
