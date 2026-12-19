/**
 * IPC wrappers: typed Tauri `invoke` calls. The ONLY bridge between the
 * React tree and the Rust engine. Commands and payloads are metadata
 * (strings/numbers) — frames never cross here (invariant 1).
 */
import { invoke } from "@tauri-apps/api/core";
import type {
  AccountMachine,
  DirectoryMachine,
  EngineStatus,
  HumanRoomState,
  Identity,
  MonitorInfo,
  PairingInfo,
  Settings,
  SwarmState,
} from "./types";

export const EVENT = {
  state: "engine://state",
  consent: "engine://consent",
  sessionEstablished: "engine://session-established",
  sessionEnded: "engine://session-ended",
  peer: "engine://peer",
  caps: "engine://caps",
  diagnostics: "engine://diagnostics",
  error: "engine://error",
  info: "engine://info",
} as const;

/** Assistant worker events (ADR-005): text + metadata only. */
export const ASSISTANT_EVENT = {
  message: "assistant://message",
  tool: "assistant://tool",
  busy: "assistant://busy",
  done: "assistant://done",
  error: "assistant://error",
  confirm: "assistant://confirm",
  confirmDone: "assistant://confirm-done",
} as const;

/** Machine chat (RD-022): the engine://chat event payload + APIs. */
export const CHAT_EVENT = "engine://chat";

/** Automatic updates (ADR-008): updater → UI event. */
export const UPDATE_EVENT = "update://state";

/** Swarm enrollment (ADR-013): membership state push. */
export const SWARM_EVENT = "swarm://state";
/** ADR-013 P2 account directory snapshot push (payload: AccountMachine[]). */
export const ACCOUNT_DIRECTORY_EVENT = "app://account-directory";

/** ADR-013 D4/P3 human chat (humans-only E2E rooms): state snapshot push. */
export const HUMAN_ROOM_STATE_EVENT = "human-chat://state";
/** ADR-013 D4/P3 human chat: one decrypted room message. */
export const HUMAN_ROOM_MESSAGE_EVENT = "human-chat://message";
/** ADR-013 D4/P3 human chat: a non-fatal node log line. */
export const HUMAN_ROOM_LOG_EVENT = "human-chat://log";

export interface UpdateState {
  status:
    | "idle"
    | "checking"
    | "available"
    | "none"
    | "downloading"
    | "ready"
    | "installing"
    | "error"
    /** 0.15.0: one-shot post-update states (see updater.rs). */
    | "updated"
    | "pending-restart";
  /** Which step an error belongs to: check | download | install (empty
   * outside errors) — words the failure for the banner. */
  stage: "check" | "download" | "install" | "";
  current_version: string;
  latest_version: string;
  notes: string;
  size_text: string;
  progress_percent: number;
  error: string;
}

export interface ChatLine {
  id: number;
  ts_ms: number;
  /** user | peer-user | to-agent | agent | peer-agent — and the words of
   * ADR-019 step 4's talk with a machine's agent: peer-agent-ask (their
   * assistant's ask to yours), agent-answer (your assistant's answer to it)
   * and agent-unsent (your own ask, closed because it never went out). An
   * arrival always carries `peer-`; a line of this machine's never does. */
  sender: string;
  body: string;
  /** ADR-013 P3 slice 2 (additive): fleet call correlation id on inbox
   * lines that carried one (slice 3 reply routing). Absent otherwise. */
  fleet_call_id?: string;
}

/** ADR-020: `configured` means "signed in to an account" — the one model
 * key lives on the account server and never reaches the app, so there is
 * no provider URL or model name to report. */
export interface AssistantStatus {
  configured: boolean;
  busy: boolean;
}

export const api = {
  getIdentity: (): Promise<Identity> => invoke("get_identity"),
  getSettings: (): Promise<Settings> => invoke("get_settings"),
  setSettings: (patch: Settings): Promise<Settings> => invoke("set_settings", { patch }),

  engineStart: (): Promise<EngineStatus> => invoke("engine_start"),
  engineStatus: (): Promise<EngineStatus> => invoke("engine_status"),

  hostStart: (): Promise<void> => invoke("host_start"),
  hostStop: (): Promise<void> => invoke("host_stop"),
  controllerStart: (): Promise<void> => invoke("controller_start"),
  controllerStop: (): Promise<void> => invoke("controller_stop"),

  connect: (code: string, agent = false): Promise<void> =>
    invoke("connect", { args: { code, agent } }),
  cancelConnect: (): Promise<void> => invoke("cancel_connect"),
  disconnect: (): Promise<void> => invoke("disconnect"),
  // Attach the viewer to a live agent session (monitor what the agent
  // does) — the same session, just the visual on top; the host streams
  // again. viewer_hide detaches: chat-only, host streaming back off.
  viewerShow: (): Promise<void> => invoke("viewer_show"),
  viewerHide: (): Promise<void> => invoke("viewer_hide"),

  consentAccept: (remember: boolean): Promise<void> => invoke("consent_accept", { remember }),
  consentReject: (): Promise<void> => invoke("consent_reject"),

  // Trusted machines (ADR-005 §5 revocation, wired by ADR-006; names +
  // rename per ADR-009 — this list IS the machine list).
  pairingsList: (): Promise<PairingInfo[]> => invoke("pairings_list"),
  pairingRemove: (code: string): Promise<void> => invoke("pairing_remove", { code }),
  pairingRename: (code: string, name: string): Promise<void> =>
    invoke("pairing_rename", { code, name }),

  // ADR-010 discovery list: the sealed circle directory, decrypted.
  directoryMachines: (): Promise<DirectoryMachine[]> => invoke("directory_machines"),
  directoryRefresh: (): Promise<void> => invoke("directory_refresh"),

  // ADR-013 P2 account directory: the website account's machines (the
  // connectable discovery source — replaces the circle directory rows in
  // the rail).
  accountDirectoryMachines: (): Promise<AccountMachine[]> => invoke("account_directory_machines"),

  // ADR-020 "Agent Listens": the person's per-machine switch on THIS machine
  // — whether prompts to its assistant may reach that machine's agent. Both
  // return the installations that listen now, so the window needs no event.
  agentListenList: (): Promise<string[]> => invoke("agent_listen_list"),
  agentListenSet: (key: string, on: boolean): Promise<string[]> =>
    invoke("agent_listen_set", { key, on }),

  setQuality: (preset: string): Promise<void> =>
    invoke("set_quality", { args: { preset } }),
  selectMonitor: (monitorId: string): Promise<void> =>
    invoke("select_monitor", { args: { monitor_id: monitorId } }),
  listMonitors: (): Promise<{ host: MonitorInfo[]; peer: MonitorInfo[] }> =>
    invoke("list_monitors"),

  viewerSetScale: (scale: string): Promise<void> => invoke("viewer_set_scale", { scale }),
  viewerToggleFullscreen: (): Promise<void> => invoke("viewer_toggle_fullscreen"),

  // In-app assistant (ADR-005). ADR-020: no configure call — the model key
  // and the model are the account server's, and the app never sees them.
  agentStatus: (): Promise<AssistantStatus> => invoke("agent_status"),
  agentSend: (text: string): Promise<void> => invoke("agent_send", { args: { text } }),
  agentReset: (): Promise<void> => invoke("agent_reset"),
  agentConfirm: (id: number, allow: boolean, remember: boolean): Promise<void> =>
    invoke("agent_confirm", { id, allow, remember }),

  // File → Quit: same shutdown path as the tray's Quit.
  quitApp: (): Promise<void> => invoke("quit_app"),

  // Automatic updates (ADR-008). Check is the Help-menu verb; download
  // and install are the banner's explicit presses.
  updateState: (): Promise<UpdateState> => invoke("update_state"),
  updateCheck: (): Promise<void> => invoke("update_check"),
  updateDownload: (): Promise<void> => invoke("update_download"),
  updateInstall: (): Promise<void> => invoke("update_install"),
  updateDismiss: (): Promise<void> => invoke("update_dismiss"),

  // Machine chat + pairing (RD-022/RD-023).
  chatSend: (code: string, text: string, agent: boolean): Promise<void> =>
    invoke("chat_send", { args: { code, text, agent } }),
  chatHistory: (code: string): Promise<ChatLine[]> => invoke("chat_history", { code }),

  // Swarm enrollment (ADR-013): join shows the userCode via the state
  // event; cancel abandons the poll; claimAnswer resolves the gate (a)
  // account-claim prompt (Allow binds, Deny frees the code); leave drops
  // the LOCAL membership (the website dashboard's revoke stays
  // authoritative); rekey mints a fresh device identity (gate (d)
  // recovery — new installation id, fresh enrollment).
  swarmStatus: (): Promise<SwarmState> => invoke("swarm_status"),
  swarmJoin: (): Promise<void> => invoke("swarm_join"),
  swarmCancelJoin: (): Promise<void> => invoke("swarm_cancel_join"),
  swarmClaimAnswer: (accept: boolean): Promise<void> => invoke("swarm_claim_answer", { accept }),
  swarmRekey: (): Promise<string> => invoke("swarm_rekey"),
  swarmLeave: (): Promise<void> => invoke("swarm_leave"),

  // Account sign-in (ADR-019): the window shows the sign-in card and
  // nothing else until it succeeds. The pairing-code bindings above stay
  // for the Rust side; the window no longer starts them. login/signup
  // return once the sign-in thread is spawned — the outcome arrives as a
  // swarm://state event (joined / failed / confirm_move), and a rejection
  // here means an invalid field. The password crosses as a command
  // argument and goes no further on this side: never stored, logged, or
  // kept in state. logout leaves the account (state becomes not_joined).
  accountLogin: (userName: string, password: string, moveOther: boolean): Promise<void> =>
    invoke("account_login", { userName, password, moveOther }),
  accountSignup: (userName: string, password: string, displayName: string): Promise<void> =>
    invoke("account_signup", { userName, password, displayName }),
  accountLogout: (): Promise<void> => invoke("account_logout"),

  // Human chat (ADR-013 D4/P3): humans-only E2E word rooms over the pinned
  // OnlyHumans protocol. The room word is admission material — it goes IN
  // via roomsJoin (like a password) and is persisted Rust-side; it never
  // comes back in a result or event. roomsState returns the room id/epoch/
  // peers; messages and progress ride the human-chat:// events.
  roomsState: (): Promise<HumanRoomState> => invoke("rooms_state"),
  roomsJoin: (word: string): Promise<void> => invoke("rooms_join", { word }),
  roomsSend: (text: string): Promise<void> => invoke("rooms_send", { text }),
  roomsRotate: (): Promise<void> => invoke("rooms_rotate"),
  roomsLeave: (): Promise<void> => invoke("rooms_leave"),
};

/** Normalize a pasted connection code (trim, lowercase). */
export function normalizeCode(raw: string): string {
  return raw.trim().toLowerCase();
}
