/**
 * State-mapping: the ONE place UI state is derived from the session state
 * machines. The UI never invents states (RD-011): every view is a pure
 * function of the machine-state names surfaced by the engine (which takes
 * them verbatim from `session::HostState/ControllerState::name()`).
 *
 * The mapping is exhaustive over the legal state names — the component
 * tests assert every state and transition trigger.
 */

import type {
  ControllerStateName,
  HostStateName,
  QualityPresetName,
  ScaleModeName,
} from "../types";

export type Tone = "neutral" | "progress" | "good" | "warn" | "bad";

export interface HostView {
  /** Which host panel to render. */
  view: "idle" | "registering" | "online" | "incoming" | "sharing" | "ended";
  tone: Tone;
  /** Short status label. */
  status: string;
  /** Longer explanation shown under the status. */
  detail: string;
  can: { start: boolean; stop: boolean; accept: boolean; reject: boolean };
}

export interface ControllerView {
  view:
    | "idle"
    | "registering"
    | "online"
    | "connecting"
    | "session"
    | "ended";
  tone: Tone;
  status: string;
  detail: string;
  can: {
    start: boolean;
    stop: boolean;
    connect: boolean;
    cancel: boolean;
    disconnect: boolean;
    /** Session controls (monitor/quality/scale/fullscreen). */
    controls: boolean;
  };
}

const HOST_VIEWS: Record<HostStateName, HostView> = {
  Idle: {
    view: "idle",
    tone: "neutral",
    status: "Sharing off",
    detail: "This machine is not accepting remote control.",
    can: { start: true, stop: false, accept: false, reject: false },
  },
  Registering: {
    view: "registering",
    tone: "progress",
    status: "Going online…",
    detail: "Registering with the signaling service.",
    can: { start: false, stop: false, accept: false, reject: false },
  },
  Online: {
    view: "online",
    tone: "good",
    status: "Waiting for a controller",
    detail: "This machine is online and can be controlled with your code.",
    can: { start: false, stop: true, accept: false, reject: false },
  },
  ConsentPrompted: {
    view: "incoming",
    tone: "warn",
    status: "Connection request",
    detail: "A controller asks to control this machine. Accept once to share.",
    can: { start: false, stop: true, accept: true, reject: true },
  },
  Exchanging: {
    view: "sharing",
    tone: "progress",
    status: "Exchanging connection details…",
    detail: "Accepted. Setting up the direct connection (offer/answer).",
    can: { start: false, stop: true, accept: false, reject: false },
  },
  Connecting: {
    view: "sharing",
    tone: "progress",
    status: "Connecting…",
    detail: "Opening the direct peer connection.",
    can: { start: false, stop: true, accept: false, reject: false },
  },
  Connected: {
    view: "sharing",
    tone: "good",
    status: "Sharing this machine",
    detail: "A controller is viewing this desktop. Stop to end the session.",
    can: { start: false, stop: true, accept: false, reject: false },
  },
  Disconnected: {
    view: "ended",
    tone: "bad",
    status: "Session ended",
    detail: "The sharing session ended. Press Share again to re-enable.",
    can: { start: true, stop: false, accept: false, reject: false },
  },
};

const CONTROLLER_VIEWS: Record<ControllerStateName, ControllerView> = {
  Idle: {
    view: "idle",
    tone: "neutral",
    status: "Controller off",
    detail: "Enter a connection code (or pick a trusted machine) to control it.",
    can: { start: true, stop: false, connect: false, cancel: false, disconnect: false, controls: false },
  },
  Registering: {
    view: "registering",
    tone: "progress",
    status: "Going online…",
    detail: "Registering with the signaling service.",
    can: { start: false, stop: false, connect: false, cancel: false, disconnect: false, controls: false },
  },
  Online: {
    view: "online",
    tone: "good",
    status: "Ready to connect",
    detail: "Enter the host machine's connection code.",
    can: { start: false, stop: true, connect: true, cancel: false, disconnect: false, controls: false },
  },
  Requesting: {
    view: "connecting",
    tone: "progress",
    status: "Requesting…",
    detail: "Waiting for the host user to accept.",
    can: { start: false, stop: false, connect: false, cancel: true, disconnect: false, controls: false },
  },
  Offering: {
    view: "connecting",
    tone: "progress",
    status: "Exchanging connection details…",
    detail: "Accepted. Setting up the direct connection.",
    can: { start: false, stop: false, connect: false, cancel: true, disconnect: false, controls: false },
  },
  Connecting: {
    view: "connecting",
    tone: "progress",
    status: "Connecting…",
    detail: "Opening the direct peer connection.",
    can: { start: false, stop: false, connect: false, cancel: true, disconnect: false, controls: false },
  },
  Connected: {
    view: "session",
    tone: "good",
    status: "Session live",
    detail: "The viewer window shows the remote desktop.",
    can: { start: false, stop: false, connect: false, cancel: false, disconnect: true, controls: true },
  },
  Disconnected: {
    view: "ended",
    tone: "bad",
    status: "Session ended",
    detail: "The control session ended.",
    can: { start: true, stop: false, connect: false, cancel: false, disconnect: false, controls: false },
  },
};

export function hostView(state: HostStateName): HostView {
  const view = HOST_VIEWS[state];
  if (view) {
    return view;
  }
  // Defensive: the machine contract is closed, but a future state name
  // must degrade to "unknown" rather than crash the shell.
  return {
    view: "idle",
    tone: "neutral",
    status: "Unknown host state",
    detail: `The engine reported an unmapped state (${String(state)}).`,
    can: { start: false, stop: false, accept: false, reject: false },
  };
}

export function controllerView(state: ControllerStateName): ControllerView {
  const view = CONTROLLER_VIEWS[state];
  if (view) {
    return view;
  }
  return {
    view: "idle",
    tone: "neutral",
    status: "Unknown controller state",
    detail: `The engine reported an unmapped state (${String(state)}).`,
    can: { start: false, stop: false, connect: false, cancel: false, disconnect: false, controls: false },
  };
}

/**
 * User-facing copy for disconnect causes. Codes come from the engine's
 * `disconnect_copy`; `cause` is the `DisconnectCause` Debug string
 * (`"Rejected(Declined)"`, ...) which distinguishes reject reasons the
 * code alone collapses into `"rejected"`.
 */
export function disconnectCopy(
  code: string,
  cause?: string | null,
): { title: string; hint: string | null } {
  // The signaling service's "not registered / presence expired" answer:
  // the peer machine is simply off — never a NAT/relay problem.
  if (`${code} ${cause ?? ""}`.includes("unknown_target")) {
    return { title: OFFLINE_PEER_TITLE, hint: OFFLINE_PEER_DETAIL };
  }
  switch (code) {
    case "user_disconnect":
      return { title: "You ended the session.", hint: null };
    case "peer_disconnect":
      return { title: "The other machine ended the session.", hint: null };
    case "timeout":
      return {
        title: "The session timed out before the direct connection opened.",
        hint: DIRECT_ONLY_HINT,
      };
    case "rejected":
      return { title: rejectCopy(cause), hint: null };
    case "canceled":
      return { title: "The connection attempt was canceled.", hint: null };
    case "collision":
      return {
        title: "Both machines tried to connect at once; the tie-break canceled this side.",
        hint: null,
      };
    case "transport_error":
      return {
        title: "The direct connection failed or dropped.",
        hint: DIRECT_ONLY_HINT,
      };
    default:
      return { title: "The session ended.", hint: null };
  }
}

/** RejectReason split (session's `RejectReason`; the cause Debug string
 * carries it, the code does not). Without a cause we can only say
 * "declined" — the pre-split behavior. */
function rejectCopy(cause?: string | null): string {
  if (cause?.includes("Timeout")) {
    return "No one answered on the other machine — try calling them first.";
  }
  if (cause?.includes("Busy")) {
    return "That machine is already in a session — try again in a few minutes.";
  }
  if (cause?.includes("Unavailable")) {
    return "That machine isn't accepting connections right now.";
  }
  // 0.10.2 UX review: this cause ALSO fires for the prompt-flood
  // auto-reject (an unanswered prompt + 60 s cooldown) — nobody clicked
  // anything. Never accuse a human of a click that didn't happen.
  return "The other machine declined or isn't answering right now — wait a minute and try again.";
}

export const OFFLINE_PEER_TITLE = "That machine isn't online";
export const OFFLINE_PEER_DETAIL =
  "That PC isn't running the app right now. Ask whoever uses it to open " +
  "DeepFlux (it starts automatically when their PC is on), then try again.";

/** True for engine errors that mean "the connection service is
 * unreachable right now" — the class that recovers on its own (the
 * engine retries registration and heartbeats until the app closes), so
 * its banner must never ask for a restart and clears itself when the
 * service answers again (`EngineStatus.signaling_online`). */
export function isSignalingError(event: { code: string; message: string }): boolean {
  const raw = `${event.code} ${event.message}`;
  // unknown_target rides the word "signaling" but classifies as
  // "machine off" (see engineErrorCopy) — it describes the peer, never
  // the service, and must not self-clear.
  if (raw.includes("unknown_target")) {
    return false;
  }
  return raw.includes("No signaling server configured") || raw.includes("signaling");
}

/**
 * User-facing copy for engine ErrorEvents (the ErrorBanner path). The
 * raw engine reason reaches the UI verbatim (`signaling: ...`); the
 * offline-peer classification must read as "machine off", not as a
 * connection/NAT problem.
 */
export function engineErrorCopy(event: {
  code: string;
  message: string;
  hint: string | null;
}): { title: string; message: string; hint: string | null } {
  if (`${event.code} ${event.message}`.includes("unknown_target")) {
    return { title: OFFLINE_PEER_TITLE, message: OFFLINE_PEER_DETAIL, hint: null };
  }
  // 0.10.2 UX review: never show dev-voiced engine strings as the fix.
  const raw = `${event.code} ${event.message}`;
  if (raw.includes("engine not started")) {
    return {
      title: "DeepFlux is still starting up",
      message: "Wait a few seconds and try again — it restarts itself automatically.",
      hint: null,
    };
  }
  if (event.code === "viewer_failed") {
    return { title: "This computer cannot show the remote screen", message: event.message, hint: null };
  }
  if (isSignalingError(event)) {
    return {
      title: "DeepFlux lost its connection service",
      message:
        "It keeps retrying on its own — this message clears when the connection is back, no restart needed. If it keeps happening, the service address is in Settings.",
      hint: null,
    };
  }
  return { title: "Something went wrong", message: event.message, hint: event.hint };
}

export const DIRECT_ONLY_HINT =
  "The two computers couldn't reach each other directly — this can happen on hotel, " +
  "workplace, or school networks. Try again from a home network, or have the other " +
  "side connect to you instead.";

/** Which machine-state transition triggers correspond to which UI action. */
export const TRANSITION_TRIGGERS = {
  host: {
    start: "Start", // Idle/Disconnected → Registering
    stop: "Stop", // Online..Connected → Disconnected
    accept: "ConsentAccepted", // ConsentPrompted → Exchanging
    reject: "ConsentRejected", // ConsentPrompted → Online
  },
  controller: {
    start: "Start", // Idle/Disconnected → Registering
    stop: "Stop (no re-register)",
    connect: "Connect", // Online → Requesting
    cancel: "Cancel", // Requesting/Offering/Connecting → Disconnected
    disconnect: "Disconnect", // Connected → Disconnected
  },
} as const;

export const QUALITY_LABELS: Record<QualityPresetName, string> = {
  auto: "Auto",
  low: "Low (720p30, 2 Mbps)",
  balanced: "Balanced (1080p60, 6 Mbps)",
  high: "High (1440p60, 12 Mbps)",
};

export const SCALE_LABELS: Record<ScaleModeName, string> = {
  fit: "Fit to window",
  one_to_one: "1:1 pixels",
};

export function formatMonitorLabel(
  monitor: { monitor_id: string; label: string; is_primary: boolean },
  index: number,
): string {
  const primary = monitor.is_primary ? " (primary)" : "";
  const fallback = `${monitor.monitor_id} — display ${index + 1}`;
  return `${monitor.label || fallback}${primary}`;
}
