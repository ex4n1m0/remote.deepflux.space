/** Account-membership bindings (ADR-013 / ADR-019): the `swarm://state`
 * events + an initial snapshot, with the user verbs (sign in, create an
 * account, sign out). The Rust side owns the state machine — these hooks
 * only mirror it and forward presses. In jsdom/tests there is no bridge:
 * state stays null, signOut is inert, and signIn/signUp reject. */

import { useEffect, useReducer } from "react";
import { api, SWARM_EVENT } from "../ipc";
import type { SwarmState } from "../types";

export interface SwarmBinding {
  state: SwarmState | null;
  /** Sign in to an account — this machine joins it by itself. The Rust
   * command returns once the sign-in thread is spawned; the outcome
   * arrives as a state event (joined / failed / confirm_move). A rejection
   * here means an invalid field — the sign-in card shows the message.
   * `moveOther` is the user's confirmed answer to a `confirm_move` state. */
  signIn: (userName: string, password: string, moveOther?: boolean) => Promise<void>;
  /** Create the account, then sign in to it. Rejects on an invalid field. */
  signUp: (userName: string, password: string, displayName: string) => Promise<void>;
  /** Sign out: this computer leaves its account (the next state is
   * not_joined). Rejections are swallowed — the state event decides. */
  signOut: () => void;
}

export function useSwarm(): SwarmBinding {
  const [ui, dispatch] = useReducer(swarmReducer, { state: null });

  useEffect(() => {
    let stop: (() => void) | null = null;
    void (async () => {
      try {
        dispatch({ type: "state", state: await api.swarmStatus() });
        const { listen } = await import("@tauri-apps/api/event");
        stop = await listen<SwarmState>(SWARM_EVENT, (event) =>
          dispatch({ type: "state", state: event.payload }),
        );
        // Startup-race cover (security review): an emit during the
        // dynamic-import window above was missed by the just-installed
        // listener — re-pull once now that it is armed, so a restored
        // session (Rust already Joined) never shows as NotJoined for the
        // next 24 h. Pull stays authoritative.
        dispatch({ type: "state", state: await api.swarmStatus() });
      } catch {
        /* jsdom/tests: no Tauri bridge */
      }
    })();
    return () => stop?.();
  }, []);

  const run = (action: () => Promise<void>) => {
    void action().catch(() => {
      /* membership changes land as swarm://state events */
    });
  };

  return {
    state: ui.state,
    signIn: (userName, password, moveOther = false) => api.accountLogin(userName, password, moveOther),
    signUp: (userName, password, displayName) => api.accountSignup(userName, password, displayName),
    signOut: () => run(api.accountLogout),
  };
}

interface SwarmUiState {
  state: SwarmState | null;
}

type SwarmAction = { type: "state"; state: SwarmState };

function swarmReducer(_current: SwarmUiState, action: SwarmAction): SwarmUiState {
  return { state: action.state };
}
