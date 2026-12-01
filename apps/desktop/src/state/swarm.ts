/** Account-membership UI state helpers (ADR-013 / ADR-019): pure functions
 * over the `SwarmState` DTO — the sign-in gate decision, the sign-in
 * card's problem line, and display copy — and the room gate decision over
 * the `HumanRoomState` DTO. Transport lives in `useSwarm` / `useHumanRooms`;
 * this module stays testable with plain values. */

import type { HumanRoomState, SwarmState } from "../types";

/** The tracker's account dashboard (the Config → Advanced section's link).
 * Production constant (the Rust side's DEEPFLUX_TRACKER_URL env override
 * exists for dev/test loops, not for the shipped UI). */
export const SWARM_DASHBOARD_URL = "https://modelswarm.deepflux.space/account";

/** What the window shows: the app (`open`), the sign-in card and nothing
 * else (`closed` — ADR-019: nothing can be used before the sign-in), or
 * the wait for the first state (`checking`). */
export type SignInGate = "open" | "closed" | "checking";

/** The gate decision. With no state yet, a present bridge means the first
 * `swarm_status` pull is on its way; without a bridge (jsdom/tests, a
 * plain browser) no state ever arrives, so the app renders. `joining` and
 * `confirm_claim` are the retired pairing-code flow, which this window no
 * longer starts. */
export function signInGate(state: SwarmState | null, bridgePresent: boolean): SignInGate {
  switch (state?.status) {
    case undefined:
      return bridgePresent ? "checking" : "open";
    case "not_joined":
    case "needs_rejoin":
    case "failed":
    case "signing_in":
    case "confirm_move":
      return "closed";
    case "joined":
    case "joining":
    case "confirm_claim":
      return "open";
  }
}

/** What the window shows once the sign-in gate is open: the app (`open`),
 * the room-word card and nothing else (`closed` — ADR-019: the app opens
 * only after a room word is saved on this machine), or the wait for the
 * first room state (`checking`). */
export type RoomGate = "open" | "closed" | "checking";

/** The room gate decision. `room_set` alone decides: it turns true as soon
 * as the word is saved, whatever the chat node is doing — a room whose
 * chat cannot connect on this server is still a room (the machines are
 * grouped by the word in the background). With no state yet, a present
 * bridge means the first `rooms_state` pull is on its way; without a
 * bridge (jsdom/tests, a plain browser) no state ever arrives, so the app
 * renders. */
export function roomGate(state: HumanRoomState | null, bridgePresent: boolean): RoomGate {
  if (state === null) return bridgePresent ? "checking" : "open";
  return state.room_set ? "open" : "closed";
}

/** The sentence the sign-in card shows under its fields: why the last
 * attempt failed, or why the machine has to sign in again. Null when
 * there is nothing to say. */
export function signInProblem(state: SwarmState | null): string | null {
  if (state?.status === "failed" || state?.status === "needs_rejoin") {
    return state.reason;
  }
  return null;
}

/** One-line status copy for the Config → Advanced section. */
export function swarmStatusLine(state: SwarmState | null): string {
  switch (state?.status) {
    case undefined:
      return "Checking this machine's account link…";
    case "not_joined":
      return "Not linked to an account.";
    case "signing_in":
      return "Signing in…";
    case "joining":
      return `Waiting for approval — enter ${state.user_code} on the website.`;
    case "confirm_claim":
      return `Account ${state.claimed_by} wants to add this machine — confirm here.`;
    case "confirm_move":
      return `This machine is in the account ${state.owner}.`;
    case "joined":
      return state.account
        ? `Signed in as ${state.account.user_name}`
        : `Linked to an account as ${state.installation_id.slice(0, 8)}…`;
    case "needs_rejoin":
      return state.reason;
    case "failed":
      return state.reason;
  }
}
