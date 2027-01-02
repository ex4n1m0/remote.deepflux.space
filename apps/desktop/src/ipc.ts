/**
 * IPC wrappers: typed Tauri `invoke` calls. The ONLY bridge between the
 * React tree and the Rust app. Commands and payloads are metadata
 * (strings/numbers) — frames never cross here (invariant 1).
 */
import { invoke } from "@tauri-apps/api/core";
import type {
  AccountBrowser,
  AccountMachine,
  CommanderJob,
  CommanderListing,
  CommanderPeer,
  CommanderRoot,
  CommanderTrashResult,
  CommanderTrashPlan,
  HumanRoomState,
  Identity,
  Settings,
  SwarmState,
} from "./types";

/** ADR-020: the remote-control engine is gone — with it every engine event
 * but the notice line, a plain information line (`{ message }`). */
export const EVENT = {
  info: "engine://info",
} as const;

/** Assistant worker events (ADR-005): text + metadata only. ADR-030:
 * `thinking` carries the model's own chain of thought; the tool channel
 * carries a call's two moments (`tool_start`, `tool_call`) that share a
 * call number. */
export const ASSISTANT_EVENT = {
  message: "assistant://message",
  thinking: "assistant://thinking",
  tool: "assistant://tool",
  busy: "assistant://busy",
  done: "assistant://done",
  error: "assistant://error",
  confirm: "assistant://confirm",
  confirmDone: "assistant://confirm-done",
} as const;

/** Machine chat (RD-022): the engine://chat event payload + APIs. */
export const CHAT_EVENT = "engine://chat";

/** 0.23.0: what happened so far in a task this window handed another
 *  computer's agent — its thinking, its words, each tool call's start and
 *  result, as that machine posts them to its own pane (ADR-030) and sends
 *  them on while its turn runs, in batches. The backend holds nothing of it
 *  and writes none of it to a conversation: the window keeps it in memory
 *  under the ask it belongs to (`components/agentProgress`). Payload:
 *  `AgentProgressEventPayload`. */
export const AGENT_PROGRESS_EVENT = "engine://agent-progress";

/** Automatic updates (ADR-008): updater → UI event. */
export const UPDATE_EVENT = "update://state";

/** Swarm enrollment (ADR-013): membership state push. */
export const SWARM_EVENT = "swarm://state";
/** ADR-013 P2 account directory snapshot push (payload: AccountMachine[]). */
export const ACCOUNT_DIRECTORY_EVENT = "app://account-directory";
/** 2026-12-27 (the website client): the account's browsers push (payload:
 * AccountBrowser[]) — the owner's tabs, private-chat partners and never
 * machines, whenever the list changes. */
export const ACCOUNT_BROWSERS_EVENT = "app://account-browsers";

/** ADR-013 D4/P3 human chat (humans-only E2E rooms): state snapshot push. */
export const HUMAN_ROOM_STATE_EVENT = "human-chat://state";
/** ADR-013 D4/P3 human chat: one decrypted room message. */
export const HUMAN_ROOM_MESSAGE_EVENT = "human-chat://message";
/** ADR-013 D4/P3 human chat: a non-fatal node log line. */
export const HUMAN_ROOM_LOG_EVENT = "human-chat://log";

/** The Commander (ADR-025): the jobs snapshot (a few times a second at
 * most), one machine's sealed-channel state, and the sign shown on the
 * computer being browsed by another of the account. */
export const COMMANDER_EVENT = {
  jobs: "commander://jobs",
  peer: "commander://peer",
  remoteActive: "commander://remote-active",
} as const;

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
   * lines that carried one (slice 3 reply routing). Absent otherwise. On an
   * ask to a machine's agent ("to-agent") and on that machine's answer it
   * is the ask's id — what a trail of progress is kept under (0.23.0). */
  fleet_call_id?: string;
}

/** 0.23.0: one thing that happened in a task given to another computer's
 *  agent, as that machine's pane is shown it. The same shape on the wire
 *  (`agent::ProgressEvent` in the app's Rust). */
export type AgentProgressEvent =
  /** The machine took the ask up: its turn began. */
  | { kind: "started" }
  /** The model's own chain of thought for one step, when the upstream
   *  returns it. */
  | { kind: "thinking"; text: string }
  /** The model's words written while it works. */
  | { kind: "words"; text: string }
  /** A tool call begins: its number in the turn, its name and the model's
   *  real input. */
  | { kind: "tool_start"; call: number; name: string; args: string }
  /** That tool call's real output, bounded; `call` is the start's. */
  | { kind: "tool_done"; call: number; name: string; summary: string };

/** What the backend sends with `engine://agent-progress`. */
export interface AgentProgressEventPayload {
  /** The machine's key, lower-cased — as `engine://chat` names a peer. */
  peer: string;
  /** The ask's id: the trail hangs under the line that carries it. */
  call: string;
  events: AgentProgressEvent[];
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

  // ADR-013 P2 account directory: the website account's machines — the
  // rail's machine list (ADR-020: the pairing list is gone).
  accountDirectoryMachines: (): Promise<AccountMachine[]> => invoke("account_directory_machines"),
  // 2026-12-27 (the website client): the account's browsers — the same bare
  // list the machines command answers, and a list of their own: a browser
  // is a private-chat partner, never a machine.
  accountDirectoryBrowsers: (): Promise<AccountBrowser[]> => invoke("account_directory_browsers"),
  // 0.21.0 (the owner, 2026-12-26): take a computer out of the account from
  // its own page — and it can be added again as soon as someone signs in on
  // it. `target` is its installation id, as the update order's is. It
  // resolves once the account server took it, or rejects with the server's
  // sentence, which the page shows.
  accountRemoveMachine: (target: string): Promise<void> => invoke("account_remove_machine", { target }),

  // In-app assistant (ADR-005). ADR-020: no configure call — the model key
  // and the model are the account server's, and the app never sees them.
  // 0.21.0 (the owner: every chat window has a Stop): `agentStop` ends the
  // turn that is running on THIS machine; `agentRemoteStop` ends the task
  // this window handed ANOTHER computer — `peer` is that machine's key, the
  // one its chat goes by.
  agentStatus: (): Promise<AssistantStatus> => invoke("agent_status"),
  agentSend: (text: string): Promise<void> => invoke("agent_send", { args: { text } }),
  agentStop: (): Promise<void> => invoke("agent_stop"),
  agentRemoteStop: (peer: string): Promise<void> => invoke("agent_remote_stop", { peer }),
  agentReset: (): Promise<void> => invoke("agent_reset"),
  agentConfirm: (id: number, allow: boolean): Promise<void> =>
    invoke("agent_confirm", { id, allow }),

  // File → Quit: same shutdown path as the tray's Quit.
  quitApp: (): Promise<void> => invoke("quit_app"),

  // Automatic updates (ADR-008). Check is the Help-menu verb; download
  // and install are the banner's explicit presses.
  updateState: (): Promise<UpdateState> => invoke("update_state"),
  updateCheck: (): Promise<void> => invoke("update_check"),
  updateDownload: (): Promise<void> => invoke("update_download"),
  updateInstall: (): Promise<void> => invoke("update_install"),
  updateDismiss: (): Promise<void> => invoke("update_dismiss"),

  // Machine chat (RD-022).
  chatSend: (code: string, text: string, agent: boolean): Promise<void> =>
    invoke("chat_send", { args: { code, text, agent } }),
  chatHistory: (code: string): Promise<ChatLine[]> => invoke("chat_history", { code }),

  // Account sign-in (ADR-019): the window shows the sign-in card and
  // nothing else until it succeeds. login/signup return once the sign-in
  // thread is spawned — the outcome arrives as a swarm://state event
  // (joined / failed / confirm_move), and a rejection here means an invalid
  // field. The password crosses as a command argument and goes no further
  // on this side: never stored, logged, or kept in state. logout leaves the
  // account (state becomes not_joined).
  swarmStatus: (): Promise<SwarmState> => invoke("swarm_status"),
  accountLogin: (userName: string, password: string, moveOther: boolean): Promise<void> =>
    invoke("account_login", { userName, password, moveOther }),
  accountSignup: (userName: string, password: string, displayName: string): Promise<void> =>
    invoke("account_signup", { userName, password, displayName }),
  accountLogout: (): Promise<void> => invoke("account_logout"),

  // ADR-026: order an update for another machine of the account — the
  // machine page's Update press. It returns once the account server took
  // the order (or says why it did not); what that machine then says of it
  // arrives with the machines list. `target` is its installation id.
  accountOrderUpdate: (target: string): Promise<void> => invoke("account_order_update", { target }),

  // Human chat (ADR-013 D4/P3): humans-only E2E chat over the pinned
  // OnlyHumans protocol. ADR-020: the room is the account's own and starts
  // with the sign-in — there is no join or leave verb and no room word
  // anywhere in the window. roomsState returns the room id/epoch/peers;
  // messages and progress ride the human-chat:// events.
  roomsState: (): Promise<HumanRoomState> => invoke("rooms_state"),
  roomsSend: (text: string): Promise<void> => invoke("rooms_send", { text }),
  roomsRotate: (): Promise<void> => invoke("rooms_rotate"),
  // A file shared in the chat (2026-12-22): written to this machine's
  // Downloads and never opened. `data` is the line's own base64 text —
  // already in the window as part of the line — going back as text, not a
  // frame; Rust names the file itself and never writes over another.
  // Resolves to the saved file's path, or rejects with the reason.
  roomsFileSave: (name: string, data: string): Promise<string> =>
    invoke("rooms_file_save", { name, data }),

  // The Commander (ADR-025): browse, and copy/move between machines of the
  // account over the sealed channel. `machine` absent means this computer.
  // Copy/move return the job id — the rest of the job's life rides the
  // commander://jobs push; a failed command is a rejected promise whose
  // text is fit to show.
  commanderRoots: (machine?: string): Promise<CommanderRoot[]> =>
    invoke("commander_roots", { machine }),
  commanderList: (path: string, machine?: string): Promise<CommanderListing> =>
    invoke("commander_list", { path, machine }),
  commanderMkdir: (path: string, machine?: string): Promise<string> =>
    invoke("commander_mkdir", { path, machine }),
  commanderRename: (path: string, newName: string, machine?: string): Promise<string> =>
    invoke("commander_rename", { path, newName, machine }),
  commanderTrash: (paths: string[], machine?: string): Promise<CommanderTrashResult> =>
    invoke("commander_trash", { paths, machine }),
  /** What a Recycle Bin call WOULD do — asked before the question is put,
   * so it can say "deleted for good" where the drive's Bin is off. */
  commanderTrashPlan: (paths: string[], machine?: string): Promise<CommanderTrashPlan> =>
    invoke("commander_trash_plan", { paths, machine }),
  commanderOpen: (path: string): Promise<void> => invoke("commander_open", { path }),
  /** The screenshot button: a picture of that computer (null = this one),
   * opened with the default image viewer when it arrives. */
  commanderScreenshot: (machine: string | null): Promise<void> =>
    invoke("commander_screenshot", { machine }),
  commanderCopy: (args: { srcMachine?: string; srcPaths: string[]; dstMachine?: string; dstDir: string }): Promise<string> =>
    invoke("commander_copy", { args }),
  commanderMove: (args: { srcMachine?: string; srcPaths: string[]; dstMachine?: string; dstDir: string }): Promise<string> =>
    invoke("commander_move", { args }),
  commanderJobs: (): Promise<CommanderJob[]> => invoke("commander_jobs"),
  commanderResolve: (jobId: string, resolution: string, applyToAll: boolean): Promise<void> =>
    invoke("commander_resolve", { jobId, resolution, applyToAll }),
  commanderJobAction: (jobId: string, action: "pause" | "resume" | "cancel" | "retry" | "remove"): Promise<void> =>
    invoke("commander_job_action", { jobId, action }),
  commanderPeers: (): Promise<CommanderPeer[]> => invoke("commander_peers"),
};
