/** Emoji for the Only Humans Chat (the owner, 2026-12-22: "we can just
 *  bring the small file sharing and emojis"). An emoji is text: it rides
 *  the chat's ordinary UTF-8 line, sealed like any other, and needs nothing
 *  from the protocol — so it shows on every machine whatever Deeparzak it
 *  runs. This module holds the one shape rule and the recents; the set is
 *  emojiCategories.ts and the picker is EmojiPicker.tsx. */

/** The emoji of this session the person picked last, at most this many
 *  (Only Humans keeps eight, and nothing on disk). */
export const RECENT_MAX = 8;

/** Structurally an emoji: 1–8 code points — a pictographic (or a flag
 *  half, a keycap digit), then only modifiers (a variation selector, a
 *  skin tone, a keycap combiner) and joins between further pictographs.
 *  The set is the app's own, so the rule is not a defence here today; it
 *  holds the set to emoji and nothing else, and it is the rule a reaction
 *  from another machine would be read under. */
export function validEmoji(s: unknown): s is string {
  if (typeof s !== "string" || !s.length || s.length > 24) return false;
  const cps = [...s];
  if (cps.length > 8) return false;
  const base = (cp: string) =>
    /\p{Extended_Pictographic}/u.test(cp) || /^[\u{1F1E6}-\u{1F1FF}0-9#*]$/u.test(cp);
  const mod = (cp: string) =>
    cp === "\u200D" ||
    cp === "\uFE0F" ||
    cp === "\u20E3" ||
    /^[\u{1F3FB}-\u{1F3FF}\u{1F1E6}-\u{1F1FF}]$/u.test(cp);
  if (!base(cps[0]!)) return false;
  for (let i = 1; i < cps.length; i++) {
    const cp = cps[i]!;
    if (cp === "\u200D") {
      if (i + 1 >= cps.length || !base(cps[i + 1]!)) return false;
      i++;
    } else if (!mod(cp)) return false;
  }
  return true;
}

/** `glyph` first in the recents, once, the rest after it, at most
 *  `RECENT_MAX` — a new list; the one given is not touched. */
export function rememberRecent(recents: readonly string[], glyph: string): string[] {
  return [glyph, ...recents.filter((seen) => seen !== glyph)].slice(0, RECENT_MAX);
}
