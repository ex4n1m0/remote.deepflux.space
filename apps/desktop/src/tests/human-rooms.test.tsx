/** Human-chat tests (ADR-013 D4/P3, jsdom + testing-library): the rail card
 * (the chat's status, the open verb — there is nothing to join, ADR-020),
 * the chat conversation (epoch indicator updates on rotation, message
 * rendering, send/rotate, no verb that asks for a room word or leaves, and
 * the ADR-019 lines — for a chat node that could not start on this machine,
 * for a server without the chat hub, and for a chat that stays not ready),
 * and the useHumanRooms hook (state mirror, message tail, the clear when
 * the room goes, verb forwarding, bridge-less fallback).
 * Components receive state via props and report via callbacks; the ipc
 * module is mocked where a tree pulls it in (the swarm.test doctrine). */
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  act,
  cleanup,
  fireEvent,
  render,
  renderHook,
  screen,
  waitFor,
  within,
} from "@testing-library/react";
import { HumanRoomConversation } from "../components/HumanRoomConversation";
import { MachinesRail } from "../components/MachinesRail";
import type { AssistantBinding } from "../hooks/useAssistant";
import { useHumanRooms, type HumanRoomsBinding } from "../hooks/useHumanRooms";
import { api } from "../ipc";
import type { HumanRoomMessage, HumanRoomState } from "../types";

// A controllable event bus: the hook's listen() installs handlers here so a
// test can push state/message/log events the way the Rust node thread does.
const { listeners, emit } = vi.hoisted(() => {
  const listeners = new Map<string, (event: { payload: unknown }) => void>();
  return {
    listeners,
    emit: (name: string, payload: unknown) => listeners.get(name)?.({ payload }),
  };
});

vi.mock("../ipc", () => ({
  api: {
    roomsState: vi.fn(),
    roomsSend: vi.fn(async () => {}),
    roomsFileSave: vi.fn(async () => ""),
    roomsRotate: vi.fn(async () => {}),
  },
  EVENT: { info: "engine://info" },
  ASSISTANT_EVENT: "assistant://log",
  CHAT_EVENT: "engine://chat",
  AGENT_PROGRESS_EVENT: "engine://agent-progress",
  UPDATE_EVENT: "update://state",
  SWARM_EVENT: "swarm://state",
  ACCOUNT_DIRECTORY_EVENT: "app://account-directory",
  HUMAN_ROOM_STATE_EVENT: "human-chat://state",
  HUMAN_ROOM_MESSAGE_EVENT: "human-chat://message",
  HUMAN_ROOM_LOG_EVENT: "human-chat://log",
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: vi.fn(async (name: string, cb: (event: { payload: unknown }) => void) => {
    listeners.set(name, cb);
    return () => {
      listeners.delete(name);
    };
  }),
}));

afterEach(() => {
  // Cleanup first: an effect's clearTimeout must meet the timers it armed.
  cleanup();
  vi.useRealTimers();
  listeners.clear();
  vi.mocked(api.roomsState).mockReset();
  vi.mocked(api.roomsSend).mockReset();
  vi.mocked(api.roomsSend).mockImplementation(async () => {});
});

const idle: HumanRoomState = {
  joined: false,
  room: null,
  epoch: 0,
  we_are_host: false,
  status: "idle",
  peers: [],
  my_peer: null,
  presence_linked: false,
  online: 0,
  error: null,
  // Signed out: no account, so no room (ADR-020).
  room_set: false,
  room_id: null,
};

const hosting: HumanRoomState = {
  ...idle,
  joined: true,
  room: "ab".repeat(32),
  // ADR-020: the room is the account's own — set from the sign-in on, with
  // its id derived from the account key alone.
  room_set: true,
  room_id: "ab".repeat(32),
  epoch: 1,
  we_are_host: true,
  status: "hosting",
  my_peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS",
  peers: [
    { peer: "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS", name: "This PC" },
    { peer: "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP", name: "MOMS-PC" },
  ],
};

const message = (over: Partial<HumanRoomMessage> = {}): HumanRoomMessage => ({
  room: "ab".repeat(32),
  sender: "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP",
  body: "hello room",
  epoch: 1,
  mine: false,
  via_site: false,
  ...over,
});

/** A binding backed by spies (component tests drive it via props). */
const binding = (over: Partial<HumanRoomsBinding> = {}): HumanRoomsBinding => ({
  state: hosting,
  messages: [],
  logs: [],
  send: vi.fn(async () => {}),
  saveFile: vi.fn(async () => ""),
  rotate: vi.fn(),
  clearMessages: vi.fn(),
  ...over,
});

/** 0.21.0 (the owner: every chat window has a Stop): this machine's own
 *  Arzak, as the pane takes it for its head's Stop — idle unless a test
 *  says otherwise. */
const agent = (over: Partial<AssistantBinding> = {}): AssistantBinding => ({
  messages: [],
  status: { configured: true, busy: false },
  busy: false,
  stopping: false,
  confirm: null,
  answerConfirm: vi.fn(async () => {}),
  send: vi.fn(async () => {}),
  stop: vi.fn(async () => {}),
  reset: vi.fn(async () => {}),
  ...over,
});

/** The one sentence for a chat node that could not be started here. */
const NODE_FAILED = "Room chat couldn't start on this machine.";
/** ADR-020: nobody can join by hand — a start that failed is tried again
 * by the node thread itself. */
const RETRY_HINT = "The app tries again by itself.";
/** ADR-019: a room that is joined and not ready yet — the node has not
 * reported the room. It says "connecting" first, then searching / founding;
 * a room that stays here long is the slow case. (A server without the chat
 * hub is not this: it says so at once — `noHubRoom`.) */
const slowRoom: HumanRoomState = { ...hosting, room: null, status: "connecting" };
/** ADR-019: the account server has no chat hub. The Rust side finds that
 * out before it would start a node, says so at once, and looks again on its
 * own — joined, the room never reported, no node running. */
const noHubRoom: HumanRoomState = { ...hosting, room: null, status: "unavailable" };
/** ADR-019: the account server left this room move for later (ten an
 * hour) — joined, the room never reported, no node running until it is
 * taken. */
const deferredRoom: HumanRoomState = { ...hosting, room: null, status: "deferred" };
const DEFERRED_SENTENCE =
  "The account server takes this room change a little later — room changes are limited to ten an hour. The chat starts by itself once it is taken; until then this machine stays where it was (its previous room, or none).";
/** The server sentence — said at once — and the smaller line under it. */
const SERVER_SENTENCE = "Room chat is not available on this server yet.";
const SERVER_HINT =
  "The app looks again on its own; your machines are still grouped by your account.";
/** The sentence such a room gets once the wait is long — and how long. */
const SLOW_SENTENCE =
  "Still not connected. A new room takes about a minute; if this stays, the chat service is not answering — your machines are still grouped by your account.";
const SLOW_AFTER_MS = 150_000;

describe("the rail's chat entry", () => {
  it("is one icon — pressed while the chat is the main view — and it fires the verb; the rail says nothing about the chat's state (the owner's design, 2026-12-19)", () => {
    const onOpen = vi.fn();
    const { rerender } = render(
      <MachinesRail machines={[]} humanRoomActive={false} onOpenHumanRoom={onOpen} onPick={() => {}} />,
    );
    const entry = screen.getByRole("button", { name: "Only Humans Chat" });
    expect(entry.getAttribute("aria-pressed")).toBe("false");
    // No status word, no epoch, no member count: no text at all.
    expect(entry.textContent).toBe("");
    expect(document.querySelector(".rail")?.textContent).toBe("");
    fireEvent.click(entry);
    expect(onOpen).toHaveBeenCalledTimes(1);
    // No verb ever asks for a room word or a join (ADR-020).
    expect(screen.queryByRole("button", { name: /join|word|leave/i })).toBeNull();
    rerender(
      <MachinesRail machines={[]} humanRoomActive onOpenHumanRoom={onOpen} onPick={() => {}} />,
    );
    expect(screen.getByRole("button", { name: "Only Humans Chat" }).getAttribute("aria-pressed")).toBe("true");
  });
});

describe("HumanRoomConversation", () => {
  it("the header is the title alone — no epoch, no stage word, no member count (the owner's design, 2026-12-19)", () => {
    const { rerender } = render(<HumanRoomConversation assistant={agent()} rooms={binding()} onClose={() => {}} />);
    const head = document.querySelector(".human-room-head") as HTMLElement;
    // 0.21.0: Stop, for this machine's own Arzak, sits between Clear and Close.
    expect(head.textContent).toBe("Only Humans ChatRotate keyClearStopClose");
    expect(screen.queryByText(/epoch/)).toBeNull();
    expect(screen.queryByText("hosting")).toBeNull();
    // The count read "3 members" for an account with one machine: it
    // counted the chat layer's peers.
    expect(screen.queryByText(/member/)).toBeNull();
    // A rotation changes nothing a person reads here.
    rerender(
      <HumanRoomConversation assistant={agent()} rooms={binding({ state: { ...hosting, epoch: 2 } })} onClose={() => {}} />,
    );
    expect(document.querySelector(".human-room-head")?.textContent).toBe(
      "Only Humans ChatRotate keyClearStopClose",
    );
  });

  it("renders incoming lines with the member name and own lines as you", () => {
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({ messages: [message(), message({ mine: true, sender: hosting.my_peer ?? "", body: "hi back" })] })}
        onClose={() => {}}
      />,
    );
    expect(screen.getByText("hello room")).toBeTruthy();
    expect(screen.getByText("MOMS-PC")).toBeTruthy();
    expect(screen.getByText("hi back")).toBeTruthy();
    expect(screen.getByText("you")).toBeTruthy();
  });

  it("send forwards the trimmed line to the room", async () => {
    const send = vi.fn(async () => {});
    render(<HumanRoomConversation assistant={agent()} rooms={binding({ send })} onClose={() => {}} />);
    fireEvent.change(screen.getByLabelText("Room message"), { target: { value: "  hey  " } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(send).toHaveBeenCalledWith("hey"));
  });

  it("host sees Rotate key; a guest does not", () => {
    const rotate = vi.fn();
    const { rerender } = render(
      <HumanRoomConversation assistant={agent()} rooms={binding({ rotate })} onClose={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: /Rotate key/i }));
    expect(rotate).toHaveBeenCalledTimes(1);
    rerender(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({ state: { ...hosting, we_are_host: false, status: "connected" } })}
        onClose={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: /Rotate key/i })).toBeNull();
  });

  it("Clear empties the lines this window shows — disabled with nothing to clear (2026-12-20, the owner)", () => {
    const clear = vi.fn();
    const lines = [message(), message({ mine: true, sender: hosting.my_peer ?? "", body: "hi back" })];
    const { rerender } = render(
      <HumanRoomConversation assistant={agent()} rooms={binding({ messages: lines, clearMessages: clear })} onClose={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Clear" }));
    expect(clear).toHaveBeenCalledTimes(1);
    // Nothing shown: nothing to press.
    rerender(<HumanRoomConversation assistant={agent()} rooms={binding({ clearMessages: clear })} onClose={() => {}} />);
    expect((screen.getByRole("button", { name: "Clear" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("Stop is pressed only while this machine's own Arzak works, and calls ITS stop — the same press its pane's Stop is (0.21.0, the owner)", () => {
    const stop = vi.fn(async () => {});
    const show = (assistant: AssistantBinding) => (
      <HumanRoomConversation assistant={assistant} rooms={binding()} onClose={() => {}} />
    );
    const { rerender } = render(show(agent({ stop })));
    const button = () => screen.getByRole("button", { name: /^Stop|stopping/ }) as HTMLButtonElement;
    // Idle: Arzak is not working, so there is nothing to stop.
    expect(button().textContent).toBe("Stop");
    expect(button().disabled).toBe(true);
    fireEvent.click(button());
    expect(stop).not.toHaveBeenCalled();
    // At work: the button can be pressed, and it is Arzak's own stop.
    rerender(show(agent({ busy: true, stop })));
    expect(button().disabled).toBe(false);
    fireEvent.click(button());
    expect(stop).toHaveBeenCalledTimes(1);
  });

  it("from the press the head says \"stopping…\" — until the turn ends", () => {
    const stop = vi.fn(async () => {});
    const show = (over: Partial<AssistantBinding>) => (
      <HumanRoomConversation assistant={agent(over)} rooms={binding()} onClose={() => {}} />
    );
    const { rerender } = render(show({ busy: true, stopping: true, stop }));
    const stopping = screen.getByRole("button", { name: "stopping…" }) as HTMLButtonElement;
    expect(stopping.textContent).toBe("stopping…");
    // It cannot be pressed again, and no second Stop is on offer.
    expect(stopping.disabled).toBe(true);
    expect(screen.queryByRole("button", { name: "Stop" })).toBeNull();
    fireEvent.click(stopping);
    expect(stop).not.toHaveBeenCalled();
    // The turn ended: the word goes, and Stop is idle again.
    rerender(show({ stop }));
    expect(screen.queryByRole("button", { name: "stopping…" })).toBeNull();
    expect((screen.getByRole("button", { name: "Stop" }) as HTMLButtonElement).disabled).toBe(true);
  });

  it("the chat is the account's own: the header offers no room word and no leave (ADR-020)", () => {
    render(<HumanRoomConversation assistant={agent()} rooms={binding()} onClose={() => {}} />);
    const head = document.querySelector(".human-room-head") as HTMLElement;
    expect(within(head).getAllByRole("button").map((button) => button.textContent)).toEqual([
      "Rotate key",
      "Clear",
      "Stop",
      "Close",
    ]);
    expect(screen.queryByText(/room word/i)).toBeNull();
    expect(screen.queryByRole("button", { name: "Leave" })).toBeNull();
    expect(screen.queryByRole("alertdialog")).toBeNull();
  });

  it("compose is disabled until the room is ready", () => {
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({ state: { ...hosting, room: null, status: "searching" } })}
        onClose={() => {}}
      />,
    );
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", true);
  });

  it("a room whose chat node could not start on this machine says so in one sentence, the node's reason kept under it (ADR-019)", () => {
    // The shape the Rust side sends when the node fails to spawn — here its
    // listen port is taken: the room is not counted as joined, but the
    // machine IS in its account's room.
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({
          state: {
            ...idle,
            status: "failed",
            error: "listen: address in use",
            room_set: true,
            room_id: "ab".repeat(32),
          },
        })}
        onClose={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("listen: address in use")).toBeTruthy();
    // Nobody can join by hand (ADR-020): the pane says it is seen to.
    expect(screen.getByText(RETRY_HINT)).toBeTruthy();
    // Not the not-in-a-room text: the machine is in a room. And neither
    // server sentence: a missing hub is never a failure.
    expect(screen.queryByText(/not in a room/i)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", true);
  });

  it("a node that cannot create its data dir is the same local sentence, with the io error under it", () => {
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({
          state: { ...idle, status: "failed", error: "Access is denied. (os error 5)", room_set: true },
        })}
        onClose={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("Access is denied. (os error 5)")).toBeTruthy();
    expect(screen.queryByText(/not in a room/i)).toBeNull();
  });

  it("a failed room without a reason from the node keeps the fallback line", () => {
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({ state: { ...idle, status: "failed", room_set: true } })}
        onClose={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("Couldn't start the room node.")).toBeTruthy();
  });

  it("a room that is still connecting keeps its progress line — none of the three sentences", () => {
    render(
      <HumanRoomConversation
        assistant={agent()}
        rooms={binding({ state: { ...hosting, room: null, status: "searching" } })}
        onClose={() => {}}
      />,
    );
    // One plain sentence: the node's stage word stays on its tooltip.
    const line = screen.getByText(/The chat is connecting… messages can be sent once it's ready/);
    expect(line.getAttribute("title")).toBe("searching");
    // The retry line is a failure's alone.
    expect(screen.queryByText(RETRY_HINT)).toBeNull();
    expect(screen.queryByText(NODE_FAILED)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
  });

  it("before the chat's first state the pane says it is starting — nothing asks for a word", () => {
    render(<HumanRoomConversation assistant={agent()} rooms={binding({ state: idle })} onClose={() => {}} />);
    expect(screen.getByText(/chat is starting/i)).toBeTruthy();
    expect(screen.queryByText(/join a room/i)).toBeNull();
    expect(screen.queryByText(NODE_FAILED)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
  });

  it("a room that stays not ready gets the 90 s sentence — not one tick before", () => {
    vi.useFakeTimers();
    render(<HumanRoomConversation assistant={agent()} rooms={binding({ state: slowRoom })} onClose={() => {}} />);
    // Until then only the progress line.
    expect(screen.getByText(/The chat is connecting…/)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS - 1);
    });
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    // ONE extra sentence, under the progress line — which stays.
    expect(screen.getAllByText(SLOW_SENTENCE)).toHaveLength(1);
    expect(screen.getByText(/The chat is connecting…/)).toBeTruthy();
  });

  it("the 90 s sentence goes once the room is ready", () => {
    vi.useFakeTimers();
    const { rerender } = render(
      <HumanRoomConversation assistant={agent()} rooms={binding({ state: slowRoom })} onClose={() => {}} />,
    );
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // The node reported the room.
    rerender(<HumanRoomConversation assistant={agent()} rooms={binding()} onClose={() => {}} />);
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(/The chat is connecting…/)).toBeNull();
  });

  it("the 90 s sentence goes once the node fails", () => {
    vi.useFakeTimers();
    const show = (state: HumanRoomState) => (
      <HumanRoomConversation assistant={agent()} rooms={binding({ state })} onClose={() => {}} />
    );
    const { rerender } = render(show(slowRoom));
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // Only the failure's own sentence is left.
    rerender(
      show({ ...idle, status: "failed", error: "listen: address in use", room_set: true }),
    );
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
  });

  it("a new wait starts the 90 s over — a status change alone does not", () => {
    vi.useFakeTimers();
    const show = (state: HumanRoomState) => (
      <HumanRoomConversation assistant={agent()} rooms={binding({ state })} onClose={() => {}} />
    );
    const { rerender } = render(show(slowRoom));
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // The node moves on (searching, founding…): the same wait.
    rerender(show({ ...slowRoom, status: "searching" }));
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // Ready, then waiting again (the node lost the room, or the machine
    // re-joined): the wait is a new one.
    rerender(show(hosting));
    rerender(show(slowRoom));
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS - 1);
    });
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // Another word, while the room is still unknown: Rust says "connecting"
    // again, with that word's room id — the one sign of it.
    rerender(show({ ...slowRoom, room_id: "cd".repeat(32) }));
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS - 1);
    });
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
  });
});

describe("HumanRoomConversation on a server without the chat hub (ADR-019)", () => {
  const show = (state: HumanRoomState) => (
    <HumanRoomConversation assistant={agent()} rooms={binding({ state })} onClose={() => {}} />
  );

  it("the server sentence is there at once, with its one smaller line — and nothing else", () => {
    vi.useFakeTimers();
    render(show(noHubRoom));
    // No time has passed: the state alone says it.
    expect(screen.getByText(SERVER_SENTENCE)).toBeTruthy();
    expect(screen.getByText(SERVER_HINT)).toBeTruthy();
    // In the log area, where the local failure's sentence sits.
    const log = document.querySelector(".conversation-log") as HTMLElement;
    expect(within(log).getByText(SERVER_SENTENCE).className).toBe("muted");
    expect(within(log).queryByText(/not in a room/i)).toBeNull();
    // Not the generic progress line the pane prints for a not-ready room,
    // nor the slow sentence, nor the local one.
    expect(screen.queryByText(/The chat is connecting…/)).toBeNull();
    expect(screen.queryByText(/messages can be sent once it's ready/)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(NODE_FAILED)).toBeNull();
    // The pane says exactly the two.
    const pane = document.querySelector(".human-conversation") as HTMLElement;
    const said = [...pane.querySelectorAll("p")].map((p) => p.textContent);
    expect(said).toEqual([SERVER_SENTENCE, SERVER_HINT]);
    // Not ready, like any room whose node has not reported it.
    const input = screen.getByLabelText("Room message");
    expect(input).toHaveProperty("disabled", true);
    expect(input).toHaveProperty("placeholder", "the chat is connecting…");
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", true);
    // The header shows no stage word (the owner's design of 2026-12-19):
    // the sentence in the log is the whole of it.
    expect(screen.queryByText("unavailable")).toBeNull();
  });

  it("the slow sentence never joins it: two and a half minutes on, the server sentence stands alone", () => {
    vi.useFakeTimers();
    render(show(noHubRoom));
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(screen.getByText(SERVER_SENTENCE)).toBeTruthy();
    expect(screen.getByText(SERVER_HINT)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(/The chat is connecting…/)).toBeNull();
  });

  it("once the app looked again and the room is ready, the sentence goes and the composer opens", () => {
    vi.useFakeTimers();
    const { rerender } = render(show(noHubRoom));
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(screen.getByText(SERVER_SENTENCE)).toBeTruthy();
    // The node reported the room (this machine hosts it).
    rerender(show(hosting));
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_HINT)).toBeNull();
    const input = screen.getByLabelText("Room message");
    expect(input).toHaveProperty("disabled", false);
    expect(input).toHaveProperty("placeholder", "message the room…");
    // A draft can go out.
    fireEvent.change(input, { target: { value: "hello" } });
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", false);
  });

  it("looking again is a new wait: \"connecting\" after the server sentence starts the 90 s over", () => {
    // The look-again says "connecting" while the server is asked once more;
    // then either "unavailable" again, or the node starts and the room has
    // its minute. The count begins with that wait, not before it.
    vi.useFakeTimers();
    const { rerender } = render(show(noHubRoom));
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    rerender(show(slowRoom));
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
    expect(screen.getByText(/The chat is connecting…/)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(SLOW_AFTER_MS - 1);
    });
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
  });
});

describe("HumanRoomConversation on a room move the account server left for later (ADR-019)", () => {
  const show = (state: HumanRoomState) => (
    <HumanRoomConversation assistant={agent()} rooms={binding({ state })} onClose={() => {}} />
  );

  it("says so at once, alone: the pane's one sentence, no progress line, composer closed", () => {
    vi.useFakeTimers();
    render(show(deferredRoom));
    const log = document.querySelector(".conversation-log") as HTMLElement;
    expect(within(log).getByText(DEFERRED_SENTENCE).className).toBe("muted");
    const pane = document.querySelector(".human-conversation") as HTMLElement;
    expect([...pane.querySelectorAll("p")].map((p) => p.textContent)).toEqual([
      DEFERRED_SENTENCE,
    ]);
    expect(screen.queryByText(/The chat is connecting…/)).toBeNull();
    expect(screen.queryByText(/messages can be sent once it's ready/)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", true);
    // No stage word in the header either: the sentence in the log is all.
    expect(screen.queryByText("deferred")).toBeNull();
  });

  it("the 90 s sentence never joins it, and once the move is taken and the room ready, the sentence goes", () => {
    vi.useFakeTimers();
    const { rerender } = render(show(deferredRoom));
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(screen.getByText(DEFERRED_SENTENCE)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    rerender(show(hosting));
    expect(screen.queryByText(DEFERRED_SENTENCE)).toBeNull();
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", false);
  });
});

describe("MachinesRail human-chat entry (ADR-013 D4/P3)", () => {
  const rail = (over: Partial<Parameters<typeof MachinesRail>[0]> = {}) =>
    render(
      <MachinesRail
        machines={[]}
        onPick={() => {}}
        {...over}
      />,
    );

  it("carries the chat icon when the handler is wired — no join verb (ADR-020)", () => {
    const onOpenHumanRoom = vi.fn();
    rail({ humanRoomActive: false, onOpenHumanRoom });
    fireEvent.click(screen.getByRole("button", { name: "Only Humans Chat" }));
    expect(onOpenHumanRoom).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: /join/i })).toBeNull();
  });

  it("renders no chat entry without the handler (machine-list-only callers)", () => {
    rail();
    expect(screen.queryByRole("button", { name: "Only Humans Chat" })).toBeNull();
  });
});

describe("useHumanRooms", () => {
  it("mirrors the pulled state and accumulates message events", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.joined).toBe(true));
    act(() => emit("human-chat://message", message()));
    await waitFor(() => expect(result.current.messages).toHaveLength(1));
    expect(result.current.messages[0].body).toBe("hello room");
  });

  it("appends the sender's own line optimistically on send (the node does not echo it)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.joined).toBe(true));
    await act(async () => {
      await result.current.send("my line");
    });
    expect(api.roomsSend).toHaveBeenCalledWith("my line");
    await waitFor(() => expect(result.current.messages).toHaveLength(1));
    expect(result.current.messages[0]).toMatchObject({ body: "my line", mine: true });
  });

  it("skips a mine echo from the message event (own lines are optimistic)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.joined).toBe(true));
    act(() => emit("human-chat://message", message({ mine: true })));
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.messages).toHaveLength(0);
  });

  it("updates the epoch on a state push (rotation)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.epoch).toBe(1));
    act(() => emit("human-chat://state", { ...hosting, epoch: 5 }));
    await waitFor(() => expect(result.current.state?.epoch).toBe(5));
  });

  it("clears the message tail when the room goes (the account ended)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.joined).toBe(true));
    act(() => emit("human-chat://message", message()));
    await waitFor(() => expect(result.current.messages).toHaveLength(1));
    act(() => emit("human-chat://state", idle));
    await waitFor(() => expect(result.current.state?.joined).toBe(false));
    expect(result.current.messages).toHaveLength(0);
  });

  it("forwards send and rotate to the ipc verbs — and has no join or leave to forward (ADR-020)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(idle);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state).not.toBeNull());
    expect("join" in result.current).toBe(false);
    expect("leave" in result.current).toBe(false);
    await act(async () => {
      await result.current.send("hi");
    });
    expect(api.roomsSend).toHaveBeenCalledWith("hi");
    act(() => result.current.rotate());
    expect(api.roomsRotate).toHaveBeenCalledTimes(1);
  });

  it("survives a bridge-less environment without state (jsdom fallback)", async () => {
    vi.mocked(api.roomsState).mockRejectedValue(new Error("no bridge"));
    const { result } = renderHook(() => useHumanRooms());
    await act(async () => {
      await Promise.resolve();
    });
    expect(result.current.state).toBeNull();
    expect(result.current.messages).toHaveLength(0);
  });
});
