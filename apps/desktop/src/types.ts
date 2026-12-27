/**
 * Shared TS types mirroring the Rust IPC DTOs (`src-tauri/src/ipc.rs`).
 * Field names are snake_case on purpose — they match the Rust serde output
 * exactly (the same convention as the signaling schema). These are METADATA
 * types: none of them can carry frame bytes or input payloads (AGENTS.md
 * invariant 1).
 */

export interface Identity {
  device_id: string;
  device_name: string;
  connection_code: string;
}

export interface Settings {
  device_id: string;
  device_name: string;
  /** ADR-006 always-ready: launch at Windows login (tray keeps it alive). */
  launch_at_login: boolean;
  /** ADR-009: answer connection requests (host presence at launch). Was
   * the circle visibility toggle; default on. ADR-020: no screen is shared
   * any more, so the Config form does not show it — it stays here because
   * the window sends the whole settings object back, and Rust still has it. */
  host_sharing: boolean;
  /** ADR-011: run elevated — the agent has admin rights. */
  agent_admin: boolean;
  /** ADR-013 P3: the old remote-instructions opt-in (inbox messages from
   * paired machines). ADR-020: the inbox went with the engine; the field
   * stays because Rust still has it — never shown, sent back untouched. */
  allow_remote_agent_instructions: boolean;
  /** ADR-019 step 4: whether another machine's ask may wake this assistant
   * to act on it. On by default. ADR-020: the hidden safety — its visible
   * face was the rail's "Agent Listens" switch, until 0.21.0 took that out
   * (the owner, 2026-12-26); this one is not in the Config form either,
   * and the form sends it back untouched. */
  room_agent_instructions: boolean;
  /** ADR-008: automatic update checks (download/install stay explicit
   * presses). Settings toggle, default on. */
  auto_update: boolean;
  /** ADR-025: whether other computers of this account may browse and
   * change this machine's files with the Commander (the file service's
   * switch). On by default — the account is the trust. snake_case like the
   * rest of the settings: it is Rust's `file_service`, as serde names it
   * (the Commander's own DTOs below are camelCase; this one is a setting).
   * Optional: a Rust from before the field sends none, and then it is
   * undefined here — which means on. */
  file_service?: boolean;
}

// ---- the Commander (ADR-025) ----
// The wire sends camelCase here (the one exception to the snake_case rule
// above): these mirror the Rust Commander DTOs field for field. All
// metadata — no path bytes, no file contents (invariant 1).

/** One row of a file pane's list. */
export interface CommanderEntry {
  name: string;
  path: string;
  kind: "dir" | "file" | "other";
  sizeBytes: number | null;
  modifiedMs: number | null;
  hidden: boolean;
  system: boolean;
}

/** A place a pane can start from — a drive, or the account's own folder. */
export interface CommanderRoot {
  path: string;
  label: string;
  freeBytes: number | null;
  totalBytes: number | null;
}

/** A listing answer: the folder (as Rust resolved it), its rows, and
 * whether a folder with more rows than one listing carries was cut. */
export interface CommanderListing {
  path: string;
  entries: CommanderEntry[];
  truncated: boolean;
}

/** One name collision of a transfer that stopped to ask. */
export interface CommanderConflict {
  id: string;
  relPath: string;
  /** The size of the copy that is coming — the source's. */
  sizeBytes: number;
  /** The size of the file ALREADY at the destination, the one that would
   * be overwritten. Null when Rust could not learn it; absent from a Rust
   * before the field. It is this one — never `sizeBytes` — that is the
   * destination's size, and no size is shown when it is not known. */
  existingBytes?: number | null;
  srcModifiedMs: number;
  dstModifiedMs: number;
}

/** What `commander_trash` answers: how many were recycled, how many
 * Windows deleted for good (their drive's Recycle Bin is turned off — the
 * owner, 2026-12-22: delete anyway, and say so), and the names that did
 * not go. */
export interface CommanderTrashResult {
  trashed: number;
  destroyed: number;
  failed: string[];
}

/** What `commander_trash_plan` answers before anything is asked of
 * Windows: how many would be recycled, how many deleted for good — so
 * the question can say it in true words. */
export interface CommanderTrashPlan {
  recycle: number;
  destroy: number;
}

/** One queued copy or move — Rust owns it; the window only shows it. */
export interface CommanderJob {
  id: string;
  kind: "copy" | "move";
  srcMachine: string | null;
  dstMachine: string | null;
  state:
    | "queued"
    | "connecting"
    | "scanning"
    | "transferring"
    | "verifying"
    | "waiting"
    | "paused"
    | "done"
    | "failed"
    | "cancelled";
  /** What the job was given, and where it goes (a pane showing that folder
   * refreshes as bytes land — after a restart too, since the job says so). */
  items: string[];
  dstDir: string;
  totalFiles: number;
  doneFiles: number;
  totalBytes: number;
  doneBytes: number;
  rateBytesPerSec: number | null;
  current: string | null;
  /** Which way a copy to or from another computer travels (ADR-027):
   * "direct" or "relay", said per file — null while it is this computer
   * only, and for a job list from a Rust before the field. */
  via: "direct" | "relay" | null;
  /** Why a job failed or was cancelled. While `connecting`, why it waits. */
  error: string | null;
  createdMs: number;
  conflicts: CommanderConflict[];
}

/** The sealed channel to one other machine, as the last word said it is. */
export interface CommanderPeer {
  machine: string;
  /** Every state Rust reports, and only those: `old-app` is a computer
   * signed in to the account but not on the relay — a Deeparzak from before
   * the Commander, most likely; `direct` is a live direct connection
   * serving that machine's files (ADR-027) where the relay's did. (An
   * earlier list here had `connecting` and `error` too: Rust reports
   * neither.) */
  state: "idle" | "ready" | "direct" | "offline" | "old-app" | "refused";
  detail: string | null;
}

// ---- the notice line (the `engine://info` payload) ----

export interface InfoEvent {
  message: string;
}

// ---- swarm enrollment (ADR-013: the tracker's device binding) ----

/** The account this machine is signed into (ADR-019) — mirrors the Rust
 * `AccountDto`: user name + display name as the tracker reported them at
 * sign-in. */
export type AccountInfo = { user_name: string; display_name: string };

/** Swarm membership state — mirrors the Rust `SwarmState` DTO (internally
 * tagged, snake_case). Metadata only: the pairing `deviceCode` and the
 * session bearer never cross IPC (Rust state + Credential Manager). */
export type SwarmState =
  | { status: "not_joined" }
  /** A sign-in (or account creation + sign-in) request is in flight. */
  | { status: "signing_in" }
  | { status: "joining"; user_code: string; expires_at_ms: number }
  | { status: "confirm_claim"; claimed_by: string; expires_at_ms: number }
  /** This computer is in ANOTHER account; `owner` is its masked user name.
   * Signing in again with moveOther is the user's answer. */
  | { status: "confirm_move"; owner: string }
  | {
      status: "joined";
      installation_id: string;
      session_expires_at_ms: number;
      /** Null only for a session made by the pairing-code flow. */
      account: AccountInfo | null;
    }
  | { status: "needs_rejoin"; reason: string }
  | { status: "failed"; reason: string };

export type SwarmStatusName = SwarmState["status"];

// ---- human chat (ADR-013 D4/P3: humans-only E2E word rooms) ----

/** One room member (peer id + shared display name) — mirrors the Rust
 * `human_chat::HumanMember`. */
export interface HumanMember {
  peer: string;
  name: string;
}

/** Human-chat room state — mirrors the Rust `human_chat::HumanRoomState`
 * (snake_case). Metadata only: the room WORD never crosses IPC (it lives in
 * Rust state + settings); `room` is the room id hex the chat node reports
 * once it is ready, `room_id` the one derived from the saved word. */
export interface HumanRoomState {
  joined: boolean;
  room: string | null;
  epoch: number;
  we_are_host: boolean;
  /** idle | connecting | searching | joining | founding | hosting |
   * connected | sealed | failed | unavailable. `failed`: the node could
   * not start on this machine. `unavailable` (ADR-019): the account server
   * has no chat hub — said at once, no node started, looked at again later.
   * `deferred` (ADR-019): the account server left this room move for
   * later (ten an hour); the chat starts by itself once it is taken. */
  status: string;
  peers: HumanMember[];
  my_peer: string | null;
  presence_linked: boolean;
  online: number;
  error: string | null;
  /** ADR-019, ADR-020: this machine has an account, so it has a room — the
   * account's own (there is no room word any more). True from the sign-in
   * on, before the chat node is up. */
  room_set: boolean;
  /** ADR-019: the id of the account's room (32 hex chars) — a fixed word
   * stretched with the account's key. Known once this machine is signed in
   * (one slow derivation), before the chat node is up, and where the server
   * has no chat hub. Null while nobody is signed in. */
  room_id: string | null;
}

/** One decrypted room message — the `human-chat://message` payload. */
export interface HumanRoomMessage {
  room: string;
  sender: string;
  body: string;
  epoch: number;
  mine: boolean;
  via_site: boolean;
}

/** A non-fatal node log line — the `human-chat://log` payload. */
export interface HumanRoomLog {
  message: string;
}

/** ADR-026: the last update order for a machine, as the account server
 * keeps it — who made it and when, the version they had seen (shown, never
 * used), and the machine's own last word on it. Times are Unix
 * milliseconds; null until there is one. `state` is null until the machine
 * said something. */
export interface MachineUpdateOrder {
  ordered_at_ms: number;
  ordered_by: string;
  version: string | null;
  taken_at_ms: number | null;
  state: "taken" | "downloading" | "installing" | "done" | "failed" | "current" | null;
  /** The version it reached, or why it stopped: that machine's own text. */
  note: string | null;
  reported_at_ms: number | null;
}

/** ADR-013 P2: one machine of the website account, as the heartbeat
 * thread's tracker poll reports it. `signaling_device_id` is the key its
 * talk goes by while the account's list names one (null = none: ADR-019
 * step 4 keeps the row, under its `installation_id`, for its assistant);
 * `is_self` keeps this machine's own row out of the rail's list. ADR-026:
 * `app_version` is what that machine's heartbeat last named (null from a
 * Deeparzak from before the orders), and `update_order` its last order. */
export interface AccountMachine {
  installation_id: string;
  label: string | null;
  last_seen_at_ms: number | null;
  signaling_device_id: string | null;
  is_self: boolean;
  app_version: string | null;
  update_order: MachineUpdateOrder | null;
}

/** 2026-12-27 (the website client): the owner signed in on the website —
 * one browser of the account, as the heartbeat's tracker poll lists it. It
 * is a private-chat partner of this computer and never a machine: in no
 * machines list, Commander tab, update or removal, and never the target of
 * an ask or a stop. `peer` is its chat peer id — what addresses it, as a
 * machine's key does it, and its lines are kept under it; `name` is the
 * directory's ("<user> (browser)"); `seen_at_ms` is when the website last
 * saw the tab (Unix milliseconds), null until it ever did. */
export interface AccountBrowser {
  peer: string;
  name: string;
  seen_at_ms: number | null;
}

/** Online window for the account directory's last-seen (mirrors the
 * website dashboard's Seen column: the heartbeat cadence is 60 s). 0.22.0:
 * the list that carries the stamp is read every 60 s too, so a healthy
 * computer's stamp can be two minutes old — anything older than two and a
 * half heartbeats is offline. The agent's figure is the same (tools.rs). */
export const ACCOUNT_ONLINE_WINDOW_MS = 150_000;
