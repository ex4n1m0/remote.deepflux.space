/** The divider between the human chat and the agent (the owner's request of
 *  2026-12-20): the person drags it, and the two panes share the width by
 *  where it is left. The sizes it starts from are the fixed ones the window
 *  always had — the agent 340 px, the chat the rest.
 *
 *  What is kept is the AGENT pane's width: one number, on this machine (a
 *  view preference, not an account setting). The chat takes what is left.
 *  Each pane has a least width, so neither can be dragged shut; when the
 *  window is narrower than the kept width leaves room for, the agent gives
 *  way (the stylesheet), and has its width back when the window grows.
 *
 *  A drag moves the panes with no render per pointer event: the width is
 *  written straight to the grid while the pointer moves, and the state and
 *  the storage get it once, where the drag ends. The keys move it too
 *  (left and right by a step, Home and End to the two ends).
 *
 *  A drag and the keys start from the width the agent pane is DRAWN at, not
 *  the kept one: where the window is too narrow for the kept width, the
 *  stylesheet draws the agent narrower, and the boundary follows the pointer
 *  from its first pixel. What is kept changes only when the boundary moved. */
import {
  useCallback,
  useEffect,
  useRef,
  useState,
  type KeyboardEvent,
  type PointerEvent,
  type RefObject,
} from "react";
import { machineStore } from "../state/machineStore";

/** The agent pane's width until the divider is dragged. It was the fixed
 *  340 px the window had before there was a divider; raised to 460 on
 *  2026-12-26 (the owner, on 0.19.0's first look: "the arzak text window
 *  on the local arzak is smaller by default") — the right column now
 *  carries whole Arzak conversations, and 340 asked the person to drag
 *  before it was usable. A machine that HAS a dragged width keeps it. */
export const AGENT_WIDTH_DEFAULT = 460;
/** The least width of each pane: the agent below this is not a panel, and
 *  the chat below this is not a conversation. */
export const AGENT_WIDTH_MIN = 280;
export const CHAT_WIDTH_MIN = 320;
/** How far one press of left or right moves the boundary. */
export const DIVIDER_KEY_STEP = 16;

/** Where this machine keeps the width. */
export const AGENT_WIDTH_STORAGE_KEY = "deeparzak.agent-pane-width";

const clamp = (value: number, least: number, most: number) =>
  Math.min(Math.max(value, least), Math.max(least, most));

/** The width the agent pane keeps to start from: the one this machine kept,
 *  else the default. A kept value that is no number, or too small for the
 *  pane, does not start anything: unusable is the default, small is the
 *  least. */
export function readAgentWidth(): number {
  let raw: string | null = null;
  try {
    raw = machineStore()?.getItem(AGENT_WIDTH_STORAGE_KEY) ?? null;
  } catch {
    raw = null;
  }
  if (raw === null || raw.trim() === "") return AGENT_WIDTH_DEFAULT;
  const value = Number(raw);
  if (!Number.isFinite(value)) return AGENT_WIDTH_DEFAULT;
  return Math.max(AGENT_WIDTH_MIN, Math.round(value));
}

/** Keep the width on this machine. A storage that refuses to take it is not
 *  an error the person needs to hear: the width simply is not kept. */
export function writeAgentWidth(width: number): void {
  try {
    machineStore()?.setItem(AGENT_WIDTH_STORAGE_KEY, String(Math.round(width)));
  } catch {
    // Not kept.
  }
}

/** The most the agent pane may take: what the two panes have together now,
 *  less the chat's least width — and never less than the agent's own. */
export function agentWidthMost(agentWidth: number, chatWidth: number): number {
  return Math.max(AGENT_WIDTH_MIN, agentWidth + chatWidth - CHAT_WIDTH_MIN);
}

/** The agent width after the boundary is moved `dx` pixels to the right (to
 *  the left is negative): the boundary follows the pointer, and stops where
 *  either pane reaches its least width. */
export function agentWidthAfterMove(startWidth: number, most: number, dx: number): number {
  return clamp(startWidth - dx, AGENT_WIDTH_MIN, most);
}

/** What a drag or a key starts from: the two panes as the window draws them. */
export interface PaneRoom {
  /** The agent pane's width as drawn. */
  shown: number;
  /** The most it may take. */
  most: number;
}

/** The room on the window, from the two panes as laid out. `agentDrawn` is
 *  the agent pane's width as drawn — the kept one, or less where the window
 *  is too narrow for it; a pane nothing was measured of (none laid out) is
 *  at its kept width. A fraction of a pixel is no place to start from. */
export function paneRoom(keptWidth: number, agentDrawn: number, chatDrawn: number): PaneRoom {
  const shown = agentDrawn > 0 ? Math.round(agentDrawn) : keptWidth;
  return { shown, most: agentWidthMost(shown, chatDrawn) };
}

export interface PaneDividerProps {
  /** The agent pane's width as the window has it now. */
  width: number;
  /** The width the panes are left at: once, where a drag ends; at once, for
   *  a key press. */
  onChange: (width: number) => void;
  /** The grid both panes sit in: while a drag lasts its `--agent-w` is
   *  written directly, so the panes follow the pointer without a render. */
  gridRef: RefObject<HTMLElement | null>;
  /** The chat pane: measured for the most the agent may take. */
  chatRef: RefObject<HTMLElement | null>;
  /** The agent pane: measured for the width it is drawn at — the kept one,
   *  or less where the window is too narrow for it. */
  agentRef: RefObject<HTMLElement | null>;
}

/** What one drag holds between its pointer down and its end. */
interface Drag {
  pointerId: number;
  startX: number;
  startWidth: number;
  most: number;
  /** Where the boundary was last put (the start, until the pointer moved). */
  last: number;
}

export function PaneDivider({ width, onChange, gridRef, chatRef, agentRef }: PaneDividerProps) {
  const [dragging, setDragging] = useState(false);
  // The two panes as last measured (the divider mounted, the kept width
  // changed, the window was resized, a drag began, the divider took focus, a
  // key): what assistive technology reads as the divider's place and range.
  const [room, setRoom] = useState<PaneRoom>(() => ({ shown: width, most: Math.max(width, agentWidthMost(width, 0)) }));
  const drag = useRef<Drag | null>(null);

  // The room on this window, now: the two panes' widths as laid out.
  const measure = useCallback(
    () => paneRoom(width, agentRef.current?.getBoundingClientRect().width ?? 0, chatRef.current?.getBoundingClientRect().width ?? 0),
    [width, agentRef, chatRef],
  );

  // Read when there is something new to read: the panes are first laid out,
  // the kept width changes, the window is resized.
  useEffect(() => {
    const update = () => setRoom(measure());
    update();
    window.addEventListener("resize", update);
    return () => window.removeEventListener("resize", update);
  }, [measure]);

  // While a drag lasts the pointer's shape holds wherever it is over the
  // window, and no text is selected under it (the stylesheet, by this class
  // on the root — taken off again when the drag ends or the divider goes).
  useEffect(() => {
    if (!dragging) return;
    document.documentElement.classList.add("pane-dragging");
    return () => document.documentElement.classList.remove("pane-dragging");
  }, [dragging]);

  const onPointerDown = (event: PointerEvent<HTMLDivElement>) => {
    if (event.button !== 0) return;
    // From where the boundary is on screen: with the kept width more than
    // the window has room for, the drag starts at the drawn width, so the
    // boundary is under the pointer from the first pixel.
    const now = measure();
    drag.current = { pointerId: event.pointerId, startX: event.clientX, startWidth: now.shown, most: now.most, last: now.shown };
    setRoom(now);
    // Captured, the drag goes on outside the divider (and outside the
    // window's panes) until the pointer is let go. A capture the browser
    // refuses is no reason to drop the drag.
    try {
      event.currentTarget.setPointerCapture(event.pointerId);
    } catch {
      // It follows the pointer while it is over the divider, then.
    }
    setDragging(true);
    event.preventDefault();
  };

  const onPointerMove = (event: PointerEvent<HTMLDivElement>) => {
    const held = drag.current;
    if (!held || held.pointerId !== event.pointerId) return;
    // No button held any more: the pointer was let go where this divider did
    // not hear it (outside the window, its capture refused). The drag ends
    // here, with the boundary where it was last put.
    if (event.buttons === 0) return endDrag(event);
    held.last = agentWidthAfterMove(held.startWidth, held.most, event.clientX - held.startX);
    gridRef.current?.style.setProperty("--agent-w", `${held.last}px`);
  };

  const endDrag = (event: PointerEvent<HTMLDivElement>) => {
    const held = drag.current;
    if (!held || held.pointerId !== event.pointerId) return;
    drag.current = null;
    if (event.currentTarget.hasPointerCapture(event.pointerId)) {
      event.currentTarget.releasePointerCapture(event.pointerId);
    }
    setDragging(false);
    // Where the panes are left is the agent's width from here on. A drag
    // that did not move the boundary — or could not, the agent being already
    // as wide as the room leaves — keeps what was kept.
    onChange(held.last === held.startWidth ? width : held.last);
  };

  const onKeyDown = (event: KeyboardEvent<HTMLDivElement>) => {
    const now = measure();
    let next: number;
    if (event.key === "ArrowLeft") next = agentWidthAfterMove(now.shown, now.most, -DIVIDER_KEY_STEP);
    else if (event.key === "ArrowRight") next = agentWidthAfterMove(now.shown, now.most, DIVIDER_KEY_STEP);
    else if (event.key === "Home") next = AGENT_WIDTH_MIN;
    else if (event.key === "End") next = now.most;
    else return;
    // The page has nowhere to scroll to here; the boundary takes the key.
    event.preventDefault();
    setRoom(now);
    // A key that cannot move the boundary keeps what is kept.
    if (next !== now.shown) onChange(next);
  };

  return (
    <div
      className={dragging ? "pane-divider dragging" : "pane-divider"}
      role="separator"
      aria-orientation="vertical"
      aria-label="Resize chat and Arzak"
      aria-valuemin={AGENT_WIDTH_MIN}
      aria-valuemax={room.most}
      aria-valuenow={room.shown}
      tabIndex={0}
      onPointerDown={onPointerDown}
      onPointerMove={onPointerMove}
      onPointerUp={endDrag}
      onPointerCancel={endDrag}
      onLostPointerCapture={endDrag}
      onKeyDown={onKeyDown}
      onFocus={() => setRoom(measure())}
    />
  );
}
