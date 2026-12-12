/** Pure-helper tests for the account sign-in gate, the room gate, and the
 * Config → Advanced status line (ADR-013 / ADR-019): each gate's decision
 * for every state with and without the bridge, the sign-in card's problem
 * line, and the status copy. */

import { describe, expect, it } from "vitest";
import { roomGate, signInGate, signInProblem, swarmStatusLine } from "./swarm";
import type { HumanRoomState, SwarmState } from "../types";

const joined: SwarmState = {
  status: "joined",
  installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2",
  session_expires_at_ms: Date.now() + 12 * 60 * 60 * 1000,
  account: { user_name: "someone", display_name: "Someone" },
};

/** Every state the Rust side can report. */
const everyState: SwarmState[] = [
  { status: "not_joined" },
  { status: "signing_in" },
  { status: "joining", user_code: "AB2CDEFG", expires_at_ms: 1 },
  { status: "confirm_claim", claimed_by: "i***@example.com", expires_at_ms: 1 },
  { status: "confirm_move", owner: "a***@example.com" },
  joined,
  { status: "needs_rejoin", reason: "removed on the website" },
  { status: "failed", reason: "Wrong user name or password." },
];

describe("signInGate", () => {
  const signedOut = new Set<SwarmState["status"]>([
    "not_joined",
    "needs_rejoin",
    "failed",
    "signing_in",
    "confirm_move",
  ]);

  it("closes the app on every signed-out state, with and without the bridge", () => {
    for (const bridgePresent of [true, false]) {
      for (const state of everyState.filter((s) => signedOut.has(s.status))) {
        expect(signInGate(state, bridgePresent)).toBe("closed");
      }
    }
  });

  it("opens the app once the machine is in its account, with and without the bridge", () => {
    // joined (both session kinds) + the retired pairing-code handshake.
    const open: SwarmState[] = [
      joined,
      { ...joined, account: null },
      { status: "joining", user_code: "AB2CDEFG", expires_at_ms: 1 },
      { status: "confirm_claim", claimed_by: "i***@example.com", expires_at_ms: 1 },
    ];
    for (const bridgePresent of [true, false]) {
      for (const state of open) {
        expect(signInGate(state, bridgePresent)).toBe("open");
      }
    }
  });

  it("covers every status exactly once", () => {
    const decided = new Set(everyState.map((s) => s.status));
    expect(decided.size).toBe(everyState.length);
    expect([...decided].sort()).toEqual(
      [...signedOut, "joined", "joining", "confirm_claim"].sort(),
    );
  });

  it("waits for the first state under the bridge", () => {
    expect(signInGate(null, true)).toBe("checking");
  });

  it("renders the app with no bridge and no state (jsdom/tests)", () => {
    expect(signInGate(null, false)).toBe("open");
  });
});

/** A room state as the Rust side reports it; ADR-019's two fields say
 * whether a word is saved (`room_set`, the gate signal) and which room it
 * addresses (`room_id`). */
const room = (over: Partial<HumanRoomState> = {}): HumanRoomState => ({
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
  room_set: false,
  room_id: null,
  ...over,
});

const saved = { room_set: true, room_id: "ab".repeat(32) };

describe("roomGate", () => {
  it("opens the app once a word is saved, whatever the chat node is doing", () => {
    const wordSaved: HumanRoomState[] = [
      // Saved, the node has not started (or is not running).
      room(saved),
      // Saved, the node is connecting — no room id from the node yet.
      room({ ...saved, joined: true, status: "connecting" }),
      // Saved, hosting the room.
      room({
        ...saved,
        joined: true,
        status: "hosting",
        room: "ab".repeat(32),
        epoch: 1,
        we_are_host: true,
      }),
      // Saved, the chat node could not start on this machine (the Rust side
      // does not count the room as joined): still a room — machines are
      // grouped by the word in the background.
      room({ ...saved, status: "failed", error: "listen: address in use" }),
      room({ ...saved, joined: true, status: "failed", error: "Access is denied. (os error 5)" }),
      // The id is not the gate signal: the word alone opens.
      room({ room_set: true }),
    ];
    for (const bridgePresent of [true, false]) {
      for (const state of wordSaved) {
        expect(roomGate(state, bridgePresent)).toBe("open");
      }
    }
  });

  it("closes the app on every state without a saved word, with and without the bridge", () => {
    const noWord: HumanRoomState[] = [
      room(),
      // An id without a word is not a room.
      room({ room_id: "ab".repeat(32) }),
      // A failure that saved no word.
      room({ status: "failed", error: "settings: write refused" }),
      // Joined flags from a node carry no weight against a missing word.
      room({ joined: true, status: "hosting", room: "ab".repeat(32) }),
    ];
    for (const bridgePresent of [true, false]) {
      for (const state of noWord) {
        expect(roomGate(state, bridgePresent)).toBe("closed");
      }
    }
  });

  it("follows room_set alone — every other field equal", () => {
    const state = room({
      ...saved,
      joined: true,
      status: "failed",
      error: "Access is denied. (os error 5)",
    });
    expect(roomGate(state, true)).toBe("open");
    expect(roomGate({ ...state, room_set: false }, true)).toBe("closed");
  });

  it("waits for the first state under the bridge", () => {
    expect(roomGate(null, true)).toBe("checking");
  });

  it("renders the app with no bridge and no state (jsdom/tests)", () => {
    expect(roomGate(null, false)).toBe("open");
  });
});

describe("signInProblem", () => {
  it("carries the backend's sentence for a failed attempt and for a session that ended", () => {
    expect(signInProblem({ status: "failed", reason: "Wrong user name or password." })).toBe(
      "Wrong user name or password.",
    );
    expect(signInProblem({ status: "needs_rejoin", reason: "removed on the website" })).toBe(
      "removed on the website",
    );
  });

  it("says nothing in every other state, and before the first state", () => {
    expect(signInProblem(null)).toBeNull();
    for (const state of everyState) {
      if (state.status === "failed" || state.status === "needs_rejoin") continue;
      expect(signInProblem(state)).toBeNull();
    }
  });
});

describe("swarmStatusLine", () => {
  it("words each state for the Config section", () => {
    expect(swarmStatusLine(null)).toMatch(/Checking/i);
    expect(swarmStatusLine({ status: "not_joined" })).toMatch(/Not linked to an account/);
    expect(swarmStatusLine({ status: "signing_in" })).toMatch(/Signing in/i);
    expect(
      swarmStatusLine({ status: "joining", user_code: "AB2CDEFG", expires_at_ms: 1 }),
    ).toContain("AB2CDEFG");
    expect(
      swarmStatusLine({ status: "confirm_claim", claimed_by: "i***@example.com", expires_at_ms: 1 }),
    ).toContain("i***@example.com");
    expect(swarmStatusLine({ status: "confirm_move", owner: "a***@example.com" })).toContain(
      "a***@example.com",
    );
    // needs_rejoin/failed surface the backend's reason verbatim.
    expect(swarmStatusLine({ status: "needs_rejoin", reason: "revoked on the website" })).toBe(
      "revoked on the website",
    );
    expect(swarmStatusLine({ status: "failed", reason: "swarm enroll: HTTP 502" })).toBe(
      "swarm enroll: HTTP 502",
    );
  });

  it("names who is signed in", () => {
    expect(swarmStatusLine(joined)).toBe("Signed in as someone");
  });

  it("keeps the installation text for a pairing-code session (no account)", () => {
    expect(swarmStatusLine({ ...joined, account: null })).toBe(
      "Linked to an account as 9ZkdqFPe…",
    );
  });
});
