/** The emoji picker of the Only Humans Chat (the owner, 2026-12-22: "we
 *  can just bring the small file sharing and emojis"): a small panel over
 *  the composer — the last few picked, then Only Humans' ten groups. A
 *  glyph is only ever text put where the caret is. A press outside the
 *  panel, a press on its own button, or Escape closes it; a pick does not,
 *  as in Only Humans, so a few go in one after another. */

import { useEffect, useRef, type RefObject } from "react";
import { EMOJI_CATEGORIES } from "./emojiCategories";

export function EmojiPicker({
  recents,
  anchor,
  onPick,
  onClose,
}: {
  recents: readonly string[];
  /** The button that opens the panel: a press on it is that button's
   *  own toggle, not a press outside. */
  anchor: RefObject<HTMLElement | null>;
  onPick: (glyph: string) => void;
  onClose: () => void;
}) {
  const panel = useRef<HTMLDivElement | null>(null);

  useEffect(() => {
    const down = (event: MouseEvent) => {
      const target = event.target;
      if (!(target instanceof Node)) return;
      if (panel.current?.contains(target) || anchor.current?.contains(target)) return;
      onClose();
    };
    const key = (event: KeyboardEvent) => {
      if (event.key !== "Escape") return;
      onClose();
    };
    document.addEventListener("mousedown", down);
    document.addEventListener("keydown", key);
    return () => {
      document.removeEventListener("mousedown", down);
      document.removeEventListener("keydown", key);
    };
  }, [anchor, onClose]);

  const glyph = (emoji: string) => (
    <button
      key={emoji}
      type="button"
      className="ghost emoji-glyph"
      aria-label={emoji}
      // The press must not take the caret out of the message.
      onMouseDown={(event) => event.preventDefault()}
      onClick={() => onPick(emoji)}
    >
      {emoji}
    </button>
  );

  return (
    <div className="emoji-pop" role="dialog" aria-label="Emoji" ref={panel}>
      {recents.length > 0 ? (
        <section>
          <h3>Recent</h3>
          <div className="emoji-grid">{recents.map(glyph)}</div>
        </section>
      ) : null}
      {EMOJI_CATEGORIES.map(([name, glyphs]) => (
        <section key={name}>
          <h3>{name}</h3>
          <div className="emoji-grid">{glyphs.map(glyph)}</div>
        </section>
      ))}
    </div>
  );
}
