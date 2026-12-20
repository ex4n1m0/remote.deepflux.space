/** The divider between the human chat and the agent (the owner's request of
 *  2026-12-20): the maths of where it may go, the width this machine keeps,
 *  and the divider itself — a drag, the keys. jsdom lays nothing out, so the
 *  chat pane's width is given (544 px: what it has beside a 340 px agent at
 *  the window's default size), and pointer capture is a no-op there. */
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { useRef, type CSSProperties } from "react";
import {
  AGENT_WIDTH_DEFAULT,
  AGENT_WIDTH_MIN,
  AGENT_WIDTH_STORAGE_KEY,
  CHAT_WIDTH_MIN,
  DIVIDER_KEY_STEP,
  PaneDivider,
  agentWidthAfterMove,
  agentWidthMost,
  readAgentWidth,
  writeAgentWidth,
} from "../components/PaneDivider";

/** The chat pane beside a 340 px agent at the window's default size. */
const CHAT_WIDTH = 544;
/** What the two panes have together, less the chat's least width. */
const MOST = 340 + CHAT_WIDTH - CHAT_WIDTH_MIN;

/** The window's storage is this machine's own; jsdom here has none (no
 *  origin gives `window.localStorage` no value), so the tests give it an
 *  in-memory one — and one test takes it away again. */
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

beforeEach(() => {
  giveStorage(memoryStorage());
  Element.prototype.setPointerCapture = () => {};
  Element.prototype.hasPointerCapture = () => false;
  Element.prototype.releasePointerCapture = () => {};
  vi.spyOn(HTMLElement.prototype, "getBoundingClientRect").mockReturnValue({ width: CHAT_WIDTH } as DOMRect);
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
});

/** The storage the tests have, as the divider sees it. */
const store = () => window.localStorage as unknown as Storage;

/** The two panes and the divider, as App places them: the grid carries the
 *  width, the divider reports to `onChange` and nothing changes it here. */
function Stand({ width, onChange }: { width: number; onChange: (width: number) => void }) {
  const gridRef = useRef<HTMLElement>(null);
  const chatRef = useRef<HTMLElement>(null);
  return (
    <main className="workspace" ref={gridRef} style={{ "--agent-w": `${width}px` } as CSSProperties}>
      <section className="center" ref={chatRef} />
      <aside className="assistant" />
      <PaneDivider width={width} onChange={onChange} gridRef={gridRef} chatRef={chatRef} />
    </main>
  );
}

const divider = () => screen.getByRole("separator", { name: "Resize chat and agent" }) as HTMLDivElement;
/** The width as the grid carries it: 340px from the harness here — a drag
 *  overwrites it where the pointer has put the boundary. */
const gridWidth = () => (document.querySelector(".workspace") as HTMLElement).style.getPropertyValue("--agent-w");
const dragging = () => document.documentElement.classList.contains("pane-dragging");

describe("the width this machine keeps", () => {
  it("nothing kept: the width the window always had", () => {
    expect(AGENT_WIDTH_DEFAULT).toBe(340);
    expect(readAgentWidth()).toBe(340);
  });

  it("what was dragged is kept, in whole pixels, and is where the next start is", () => {
    writeAgentWidth(417.6);
    expect(store().getItem(AGENT_WIDTH_STORAGE_KEY)).toBe("418");
    expect(readAgentWidth()).toBe(418);
  });

  it("a kept value that is no number starts at the default; one too small for the pane, at its least", () => {
    store().setItem(AGENT_WIDTH_STORAGE_KEY, "wide");
    expect(readAgentWidth()).toBe(AGENT_WIDTH_DEFAULT);
    store().setItem(AGENT_WIDTH_STORAGE_KEY, "120");
    expect(readAgentWidth()).toBe(AGENT_WIDTH_MIN);
    store().setItem(AGENT_WIDTH_STORAGE_KEY, "");
    expect(readAgentWidth()).toBe(AGENT_WIDTH_DEFAULT);
  });

  it("no storage to be had: the default, and keeping a width is no error", () => {
    giveStorage(undefined);
    expect(readAgentWidth()).toBe(AGENT_WIDTH_DEFAULT);
    expect(() => writeAgentWidth(400)).not.toThrow();
  });
});

describe("where the boundary may go", () => {
  it("the agent may take what the two panes have, less the chat's least width", () => {
    expect(MOST).toBe(564);
    expect(agentWidthMost(340, CHAT_WIDTH)).toBe(MOST);
    // Both at their least: nowhere to go.
    expect(agentWidthMost(AGENT_WIDTH_MIN, CHAT_WIDTH_MIN)).toBe(AGENT_WIDTH_MIN);
    // Nothing measured: never less than the agent's least.
    expect(agentWidthMost(340, 0)).toBe(AGENT_WIDTH_MIN);
  });

  it("the boundary follows the pointer: left widens the agent, right narrows it", () => {
    expect(agentWidthAfterMove(340, MOST, -40)).toBe(380);
    expect(agentWidthAfterMove(340, MOST, 40)).toBe(300);
  });

  it("and stops where either pane reaches its least width", () => {
    expect(agentWidthAfterMove(340, MOST, -400)).toBe(MOST);
    expect(agentWidthAfterMove(340, MOST, 400)).toBe(AGENT_WIDTH_MIN);
  });
});

describe("the divider", () => {
  it("is a vertical separator named for its job, reading the width it is at", () => {
    render(<Stand width={340} onChange={() => {}} />);
    const d = divider();
    expect(d.getAttribute("aria-orientation")).toBe("vertical");
    expect(d.getAttribute("aria-valuenow")).toBe("340");
    expect(d.getAttribute("aria-valuemin")).toBe(String(AGENT_WIDTH_MIN));
    expect(d.tabIndex).toBe(0);
    expect(gridWidth()).toBe("340px");
    expect(dragging()).toBe(false);
  });

  it("with focus it reads the most it may take, as measured", () => {
    render(<Stand width={340} onChange={() => {}} />);
    fireEvent.focus(divider());
    expect(divider().getAttribute("aria-valuemax")).toBe(String(MOST));
  });

  it("a drag moves the panes as the pointer moves — written to the grid, reported once at the end", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 0, pointerId: 7, clientX: 600 });
    expect(dragging()).toBe(true);
    fireEvent.pointerMove(d, { pointerId: 7, clientX: 560, buttons: 1 });
    expect(gridWidth()).toBe("380px");
    expect(onChange).not.toHaveBeenCalled();
    // Far to the left: the boundary stops where the chat keeps its least.
    fireEvent.pointerMove(d, { pointerId: 7, clientX: 180, buttons: 1 });
    expect(gridWidth()).toBe("564px");
    fireEvent.pointerUp(d, { pointerId: 7, clientX: 180 });
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(MOST);
    expect(dragging()).toBe(false);
    // After the end a stray move is nothing — and the capture going, which
    // the browser reports right after the pointer is let go, reports nothing
    // more.
    fireEvent.pointerMove(d, { pointerId: 7, clientX: 700 });
    fireEvent.lostPointerCapture(d, { pointerId: 7 });
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(gridWidth()).toBe("564px");
  });

  it("a drag to the right stops at the agent's least width; a cancelled drag keeps where it was", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 0, pointerId: 1, clientX: 600 });
    fireEvent.pointerMove(d, { pointerId: 1, clientX: 1000, buttons: 1 });
    expect(gridWidth()).toBe("280px");
    fireEvent.pointerCancel(d, { pointerId: 1, clientX: 1000 });
    expect(onChange).toHaveBeenCalledWith(AGENT_WIDTH_MIN);
    expect(dragging()).toBe(false);
  });

  it("a pointer let go where the divider did not hear it ends the drag where the boundary was put", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 0, pointerId: 5, clientX: 600 });
    fireEvent.pointerMove(d, { pointerId: 5, clientX: 580, buttons: 1 });
    expect(onChange).not.toHaveBeenCalled();
    // Back over the divider with no button held — where it went after that
    // is not where the person left the boundary.
    fireEvent.pointerMove(d, { pointerId: 5, clientX: 520, buttons: 0 });
    expect(onChange).toHaveBeenCalledTimes(1);
    expect(onChange).toHaveBeenCalledWith(360);
    expect(dragging()).toBe(false);
    expect(gridWidth()).toBe("360px");
  });

  it("losing the capture ends the drag with the boundary where it was put", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 0, pointerId: 6, clientX: 600 });
    fireEvent.pointerMove(d, { pointerId: 6, clientX: 590, buttons: 1 });
    fireEvent.lostPointerCapture(d, { pointerId: 6 });
    expect(onChange).toHaveBeenCalledWith(350);
    expect(dragging()).toBe(false);
  });

  it("a drag that does not move reports the width it started at", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 0, pointerId: 2, clientX: 600 });
    fireEvent.pointerUp(d, { pointerId: 2, clientX: 600 });
    expect(onChange).toHaveBeenCalledWith(340);
  });

  it("another pointer ends nothing, and only the main button starts a drag", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.pointerDown(d, { button: 2, pointerId: 3, clientX: 600 });
    expect(dragging()).toBe(false);
    fireEvent.pointerMove(d, { pointerId: 3, clientX: 500 });
    fireEvent.pointerUp(d, { pointerId: 3, clientX: 500 });
    expect(onChange).not.toHaveBeenCalled();
    expect(gridWidth()).toBe("340px");

    fireEvent.pointerDown(d, { button: 0, pointerId: 4, clientX: 600 });
    fireEvent.pointerMove(d, { pointerId: 9, clientX: 500, buttons: 1 });
    expect(gridWidth()).toBe("340px");
    fireEvent.pointerUp(d, { pointerId: 9, clientX: 500 });
    expect(onChange).not.toHaveBeenCalled();
    expect(dragging()).toBe(true);
    fireEvent.pointerUp(d, { pointerId: 4, clientX: 600 });
    expect(dragging()).toBe(false);
  });

  it("left and right move it by a step; Home and End, to the two ends; any other key is not its", () => {
    const onChange = vi.fn();
    render(<Stand width={340} onChange={onChange} />);
    const d = divider();
    fireEvent.keyDown(d, { key: "ArrowLeft" });
    expect(onChange).toHaveBeenLastCalledWith(340 + DIVIDER_KEY_STEP);
    fireEvent.keyDown(d, { key: "ArrowRight" });
    expect(onChange).toHaveBeenLastCalledWith(340 - DIVIDER_KEY_STEP);
    fireEvent.keyDown(d, { key: "Home" });
    expect(onChange).toHaveBeenLastCalledWith(AGENT_WIDTH_MIN);
    fireEvent.keyDown(d, { key: "End" });
    expect(onChange).toHaveBeenLastCalledWith(MOST);
    fireEvent.keyDown(d, { key: "Enter" });
    expect(onChange).toHaveBeenCalledTimes(4);
    expect(dragging()).toBe(false);
  });
});
