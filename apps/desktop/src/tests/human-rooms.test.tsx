/** Human-chat tests (ADR-013 D4/P3, jsdom + testing-library): the join modal
 * (word entry, cancel, inline rejection), the rail card (join/open verbs,
 * epoch chip), the room conversation (epoch indicator updates on rotation,
 * message rendering, send/rotate, the two-step leave, the verb that moves
 * the machine to another room, and the ADR-019 lines — for a chat node that
 * could not start on this machine, for a server without the chat hub, and
 * for a room that stays not ready), and the useHumanRooms hook (state
 * mirror, message tail, room-change clear, verb forwarding, bridge-less
 * fallback).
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
import { HumanRoomJoinModal } from "../components/HumanRoomJoinModal";
import { HumanChatCard } from "../components/HumanChatCard";
import { HumanRoomConversation } from "../components/HumanRoomConversation";
import { MachinesRail } from "../components/MachinesRail";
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
    roomsJoin: vi.fn(async () => {}),
    roomsSend: vi.fn(async () => {}),
    roomsRotate: vi.fn(async () => {}),
    roomsLeave: vi.fn(async () => {}),
    pairingsList: vi.fn(),
  },
  EVENT: {},
  ASSISTANT_EVENT: "assistant://log",
  CHAT_EVENT: "engine://chat",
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
  vi.mocked(api.roomsJoin).mockReset();
  vi.mocked(api.roomsJoin).mockImplementation(async () => {});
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
  // ADR-019: no room word is saved on this machine.
  room_set: false,
  room_id: null,
};

const hosting: HumanRoomState = {
  ...idle,
  joined: true,
  room: "ab".repeat(32),
  // ADR-019: a joined room has its word saved (the gate signal) and, from
  // the word alone, its id.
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
  join: vi.fn(async () => {}),
  send: vi.fn(async () => {}),
  rotate: vi.fn(),
  leave: vi.fn(),
  ...over,
});

/** The one sentence for a chat node that could not be started here. */
const NODE_FAILED = "Room chat couldn't start on this machine.";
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
  "The app looks again on its own; your machines are still grouped by the word.";
/** The sentence such a room gets once the wait is long — and how long. */
const SLOW_SENTENCE =
  "Still not connected. A new room takes about a minute; if this stays, the chat service is not answering — your machines are still grouped by the word.";
const NINETY_SECONDS = 90_000;

describe("HumanRoomJoinModal", () => {
  it("joins with the trimmed word", async () => {
    const onJoin = vi.fn(async () => {});
    render(<HumanRoomJoinModal onJoin={onJoin} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("Room word"), { target: { value: "  purple-otter  " } });
    fireEvent.click(screen.getByRole("button", { name: /Join room/i }));
    await waitFor(() => expect(onJoin).toHaveBeenCalledWith("purple-otter"));
  });

  it("disables Join until a word is entered", () => {
    render(<HumanRoomJoinModal onJoin={vi.fn(async () => {})} onCancel={() => {}} />);
    expect(screen.getByRole("button", { name: /Join room/i })).toHaveProperty("disabled", true);
  });

  it("nothing but space is no word — the rule the room gate shares (ADR-019)", () => {
    const onJoin = vi.fn(async () => {});
    render(<HumanRoomJoinModal onJoin={onJoin} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("Room word"), { target: { value: "  \t " } });
    expect(screen.getByRole("button", { name: /Join room/i })).toHaveProperty("disabled", true);
    fireEvent.keyDown(screen.getByLabelText("Room word"), { key: "Enter" });
    expect(onJoin).not.toHaveBeenCalled();
  });

  it("cancel fires the callback", () => {
    const onCancel = vi.fn();
    render(<HumanRoomJoinModal onJoin={vi.fn(async () => {})} onCancel={onCancel} />);
    fireEvent.click(screen.getByRole("button", { name: "Cancel" }));
    expect(onCancel).toHaveBeenCalledTimes(1);
  });

  it("surfaces an invoke-level rejection inline", async () => {
    const onJoin = vi.fn(async () => {
      throw new Error("human chat is not running yet");
    });
    render(<HumanRoomJoinModal onJoin={onJoin} onCancel={() => {}} />);
    fireEvent.change(screen.getByLabelText("Room word"), { target: { value: "otter" } });
    fireEvent.click(screen.getByRole("button", { name: /Join room/i }));
    await waitFor(() => expect(screen.getByRole("alert").textContent).toMatch(/not running yet/i));
  });
});

describe("HumanChatCard (rail entry)", () => {
  it("not joined: the Join a room verb fires", () => {
    const onJoin = vi.fn();
    render(<HumanChatCard room={idle} active={false} onJoin={onJoin} onOpen={() => {}} />);
    fireEvent.click(screen.getByRole("button", { name: /Join a room/i }));
    expect(onJoin).toHaveBeenCalledTimes(1);
    expect(screen.queryByRole("button", { name: /Open room/i })).toBeNull();
  });

  it("joined: shows the epoch + status and the Open verb fires", () => {
    const onOpen = vi.fn();
    render(<HumanChatCard room={hosting} active={false} onJoin={() => {}} onOpen={onOpen} />);
    expect(screen.getByText("epoch 1")).toBeTruthy();
    expect(screen.getByText("hosting")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: /Open room/i }));
    expect(onOpen).toHaveBeenCalledTimes(1);
  });
});

describe("HumanRoomConversation", () => {
  it("shows the epoch indicator and bumps it on a rotation", () => {
    const { rerender } = render(<HumanRoomConversation rooms={binding()} onClose={() => {}} onChangeRoom={() => {}} />);
    expect(screen.getByText("epoch 1")).toBeTruthy();
    rerender(
      <HumanRoomConversation rooms={binding({ state: { ...hosting, epoch: 2 } })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    expect(screen.getByText("epoch 2")).toBeTruthy();
  });

  it("renders incoming lines with the member name and own lines as you", () => {
    render(
      <HumanRoomConversation
        rooms={binding({ messages: [message(), message({ mine: true, sender: hosting.my_peer ?? "", body: "hi back" })] })}
        onClose={() => {}} onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByText("hello room")).toBeTruthy();
    expect(screen.getByText("MOMS-PC")).toBeTruthy();
    expect(screen.getByText("hi back")).toBeTruthy();
    expect(screen.getByText("you")).toBeTruthy();
  });

  it("send forwards the trimmed line to the room", async () => {
    const send = vi.fn(async () => {});
    render(<HumanRoomConversation rooms={binding({ send })} onClose={() => {}} onChangeRoom={() => {}} />);
    fireEvent.change(screen.getByLabelText("Room message"), { target: { value: "  hey  " } });
    fireEvent.click(screen.getByRole("button", { name: "Send" }));
    await waitFor(() => expect(send).toHaveBeenCalledWith("hey"));
  });

  it("host sees Rotate key; a guest does not", () => {
    const rotate = vi.fn();
    const { rerender } = render(
      <HumanRoomConversation rooms={binding({ rotate })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: /Rotate key/i }));
    expect(rotate).toHaveBeenCalledTimes(1);
    rerender(
      <HumanRoomConversation
        rooms={binding({ state: { ...hosting, we_are_host: false, status: "connected" } })}
        onClose={() => {}} onChangeRoom={() => {}}
      />,
    );
    expect(screen.queryByRole("button", { name: /Rotate key/i })).toBeNull();
  });

  it("in a room, Change room word… asks for the word modal; with no room there is nothing to change", () => {
    const onChangeRoom = vi.fn();
    const { rerender } = render(
      <HumanRoomConversation rooms={binding()} onClose={() => {}} onChangeRoom={onChangeRoom} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Change room word…" }));
    expect(onChangeRoom).toHaveBeenCalledTimes(1);
    rerender(
      <HumanRoomConversation
        rooms={binding({ state: idle })}
        onClose={() => {}}
        onChangeRoom={onChangeRoom}
      />,
    );
    expect(screen.queryByRole("button", { name: /Change room word/i })).toBeNull();
  });

  it("Leave asks first: the first press does not leave — the question replaces the header's verbs", () => {
    const leave = vi.fn();
    render(
      <HumanRoomConversation rooms={binding({ leave })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    expect(leave).not.toHaveBeenCalled();
    const asked = screen.getByRole("alertdialog", { name: "Leave the room" });
    expect(within(asked).getByText("Leave the room? You'll need the word to come back.")).toBeTruthy();
    // Two answers, Stay first — and nothing else to press while it is up:
    // Rotate key, Change room word… and Close are all gone.
    expect(within(asked).getAllByRole("button").map((button) => button.textContent)).toEqual([
      "Stay",
      "Leave",
    ]);
    const head = document.querySelector(".human-room-head") as HTMLElement;
    expect(within(head).getAllByRole("button")).toHaveLength(2);
    // The question takes focus, on the way out.
    expect(document.activeElement).toBe(within(asked).getByRole("button", { name: "Stay" }));
  });

  it("Stay puts the header back, and nothing was left", () => {
    const leave = vi.fn();
    render(
      <HumanRoomConversation rooms={binding({ leave })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    fireEvent.click(screen.getByRole("button", { name: "Stay" }));
    expect(leave).not.toHaveBeenCalled();
    expect(screen.queryByRole("alertdialog")).toBeNull();
    // The first step, whole again.
    expect(screen.getByRole("button", { name: /Rotate key/i })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Change room word…" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Leave" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Close human chat" })).toBeTruthy();
  });

  it("the confirming Leave fires the leave verb once", () => {
    const leave = vi.fn();
    render(
      <HumanRoomConversation rooms={binding({ leave })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    expect(leave).toHaveBeenCalledTimes(1);
  });

  it("the question does not outlive the room: not in one anymore, the header is back on its first step", () => {
    const leave = vi.fn();
    const show = (state: HumanRoomState) => (
      <HumanRoomConversation
        rooms={binding({ state, leave })}
        onClose={() => {}}
        onChangeRoom={() => {}}
      />
    );
    const { rerender } = render(show(hosting));
    fireEvent.click(screen.getByRole("button", { name: "Leave" }));
    expect(screen.getByRole("alertdialog", { name: "Leave the room" })).toBeTruthy();
    // The word is gone another way (Rust says so): nothing was pressed.
    rerender(show(idle));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(leave).not.toHaveBeenCalled();
    expect(screen.getByRole("button", { name: "Close human chat" })).toBeTruthy();
    // In a room again later: the header is not still asking.
    rerender(show(hosting));
    expect(screen.queryByRole("alertdialog")).toBeNull();
    expect(screen.getByRole("button", { name: "Leave" })).toBeTruthy();
    expect(screen.getByRole("button", { name: "Change room word…" })).toBeTruthy();
  });

  it("compose is disabled until the room is ready", () => {
    render(
      <HumanRoomConversation
        rooms={binding({ state: { ...hosting, room: null, status: "searching" } })}
        onClose={() => {}} onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", true);
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", true);
  });

  it("a room whose chat node could not start on this machine says so in one sentence, the node's reason kept under it (ADR-019)", () => {
    // The shape the Rust side sends when the node fails to spawn — here its
    // listen port is taken: the room is not counted as joined, but the word
    // is saved — the machine IS in a room.
    render(
      <HumanRoomConversation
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
        onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("listen: address in use")).toBeTruthy();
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
        rooms={binding({
          state: { ...idle, status: "failed", error: "Access is denied. (os error 5)", room_set: true },
        })}
        onClose={() => {}}
        onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("Access is denied. (os error 5)")).toBeTruthy();
    expect(screen.queryByText(/not in a room/i)).toBeNull();
  });

  it("a failed room without a reason from the node keeps the fallback line", () => {
    render(
      <HumanRoomConversation
        rooms={binding({ state: { ...idle, status: "failed", room_set: true } })}
        onClose={() => {}}
        onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByText(NODE_FAILED)).toBeTruthy();
    expect(screen.getByText("Couldn't start the room node.")).toBeTruthy();
  });

  it("a room that is still connecting keeps its progress line — none of the three sentences", () => {
    render(
      <HumanRoomConversation
        rooms={binding({ state: { ...hosting, room: null, status: "searching" } })}
        onClose={() => {}}
        onChangeRoom={() => {}}
      />,
    );
    expect(screen.getByText(/Room is searching…/)).toBeTruthy();
    expect(screen.queryByText(NODE_FAILED)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
  });

  it("with no room at all the pane still says so", () => {
    render(<HumanRoomConversation rooms={binding({ state: idle })} onClose={() => {}} onChangeRoom={() => {}} />);
    expect(screen.getByText(/not in a room/i)).toBeTruthy();
    expect(screen.queryByText(NODE_FAILED)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
  });

  it("a room that stays not ready gets the 90 s sentence — not one tick before", () => {
    vi.useFakeTimers();
    render(<HumanRoomConversation rooms={binding({ state: slowRoom })} onClose={() => {}} onChangeRoom={() => {}} />);
    // Until then only the progress line.
    expect(screen.getByText(/Room is connecting…/)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(NINETY_SECONDS - 1);
    });
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(1);
    });
    // ONE extra sentence, under the progress line — which stays.
    expect(screen.getAllByText(SLOW_SENTENCE)).toHaveLength(1);
    expect(screen.getByText(/Room is connecting…/)).toBeTruthy();
  });

  it("the 90 s sentence goes once the room is ready", () => {
    vi.useFakeTimers();
    const { rerender } = render(
      <HumanRoomConversation rooms={binding({ state: slowRoom })} onClose={() => {}} onChangeRoom={() => {}} />,
    );
    act(() => {
      vi.advanceTimersByTime(NINETY_SECONDS);
    });
    expect(screen.getByText(SLOW_SENTENCE)).toBeTruthy();
    // The node reported the room.
    rerender(<HumanRoomConversation rooms={binding()} onClose={() => {}} onChangeRoom={() => {}} />);
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(/Room is connecting…/)).toBeNull();
  });

  it("the 90 s sentence goes once the node fails", () => {
    vi.useFakeTimers();
    const show = (state: HumanRoomState) => (
      <HumanRoomConversation rooms={binding({ state })} onClose={() => {}} onChangeRoom={() => {}} />
    );
    const { rerender } = render(show(slowRoom));
    act(() => {
      vi.advanceTimersByTime(NINETY_SECONDS);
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
      <HumanRoomConversation rooms={binding({ state })} onClose={() => {}} onChangeRoom={() => {}} />
    );
    const { rerender } = render(show(slowRoom));
    act(() => {
      vi.advanceTimersByTime(NINETY_SECONDS);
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
      vi.advanceTimersByTime(NINETY_SECONDS - 1);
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
      vi.advanceTimersByTime(NINETY_SECONDS - 1);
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
    <HumanRoomConversation rooms={binding({ state })} onClose={() => {}} onChangeRoom={() => {}} />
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
    expect(screen.queryByText(/Room is unavailable…/)).toBeNull();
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
    expect(input).toHaveProperty("placeholder", "join a room first");
    expect(screen.getByRole("button", { name: "Send" })).toHaveProperty("disabled", true);
    // The header's chip says the status as it is.
    expect(screen.getByText("unavailable")).toBeTruthy();
  });

  it("the 90 s sentence never joins it: two minutes on, the server sentence stands alone", () => {
    vi.useFakeTimers();
    render(show(noHubRoom));
    act(() => {
      vi.advanceTimersByTime(120_000);
    });
    expect(screen.getByText(SERVER_SENTENCE)).toBeTruthy();
    expect(screen.getByText(SERVER_HINT)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(/Room is unavailable…/)).toBeNull();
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
    expect(screen.getByText(/Room is connecting…/)).toBeTruthy();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    act(() => {
      vi.advanceTimersByTime(NINETY_SECONDS - 1);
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
    <HumanRoomConversation rooms={binding({ state })} onClose={() => {}} onChangeRoom={() => {}} />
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
    expect(screen.queryByText(/Room is deferred…/)).toBeNull();
    expect(screen.queryByText(/messages can be sent once it's ready/)).toBeNull();
    expect(screen.queryByText(SLOW_SENTENCE)).toBeNull();
    expect(screen.queryByText(SERVER_SENTENCE)).toBeNull();
    expect(screen.getByLabelText("Room message")).toHaveProperty("disabled", true);
    expect(screen.getByText("deferred")).toBeTruthy();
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
        thisCode="0123456789abcdef"
        thisName={null}
        hostState="Online"
        sharing={false}
        onPick={() => {}}
        onConnect={() => {}}
        onShare={() => {}}
        onStopShare={() => {}}
        {...over}
      />,
    );

  it("offers Join a room when the human-chat handlers are wired", () => {
    const onJoinHumanRoom = vi.fn();
    rail({ humanRoom: idle, onJoinHumanRoom, onOpenHumanRoom: () => {} });
    fireEvent.click(screen.getByRole("button", { name: /Join a room/i }));
    expect(onJoinHumanRoom).toHaveBeenCalledTimes(1);
  });

  it("renders no human-chat card without the handlers (machine-list-only callers)", () => {
    rail();
    expect(screen.queryByRole("button", { name: /Join a room/i })).toBeNull();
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

  it("clears the message tail when the room changes (leave)", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(hosting);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state?.joined).toBe(true));
    act(() => emit("human-chat://message", message()));
    await waitFor(() => expect(result.current.messages).toHaveLength(1));
    act(() => emit("human-chat://state", idle));
    await waitFor(() => expect(result.current.state?.joined).toBe(false));
    expect(result.current.messages).toHaveLength(0);
  });

  it("forwards join/send/rotate/leave to the ipc verbs", async () => {
    vi.mocked(api.roomsState).mockResolvedValue(idle);
    const { result } = renderHook(() => useHumanRooms());
    await waitFor(() => expect(result.current.state).not.toBeNull());
    await act(async () => {
      await result.current.join("otter");
    });
    expect(api.roomsJoin).toHaveBeenCalledWith("otter");
    await act(async () => {
      await result.current.send("hi");
    });
    expect(api.roomsSend).toHaveBeenCalledWith("hi");
    act(() => result.current.rotate());
    expect(api.roomsRotate).toHaveBeenCalledTimes(1);
    act(() => result.current.leave());
    expect(api.roomsLeave).toHaveBeenCalledTimes(1);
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
