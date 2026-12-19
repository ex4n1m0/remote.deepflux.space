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
  /** Domains the local user allowed the assistant to download from
   * without asking again ("always allow" on the confirm card). */
  agent_download_domains: string[];
  /** ADR-013 P3: the old remote-instructions opt-in (inbox messages from
   * paired machines). ADR-020: the inbox went with the engine; the field
   * stays because Rust still has it — never shown, sent back untouched. */
  allow_remote_agent_instructions: boolean;
  /** ADR-019 step 4: whether another machine's ask may wake this assistant
   * to act on it. On by default. ADR-020: the hidden safety — the visible
   * switch is the sender-side "Agent Listens"; this one is not in the
   * Config form, and the form sends it back untouched. */
  room_agent_instructions: boolean;
  /** ADR-008: automatic update checks (download/install stay explicit
   * presses). Settings toggle, default on. */
  auto_update: boolean;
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

/** ADR-013 P2: one machine of the website account, as the heartbeat
 * thread's tracker poll reports it. `signaling_device_id` is the key its
 * talk goes by while the account's list names one (null = none: ADR-019
 * step 4 keeps the row, under its `installation_id`, for its assistant);
 * `is_self` keeps this machine's own row out of the rail's list. */
export interface AccountMachine {
  installation_id: string;
  label: string | null;
  last_seen_at_ms: number | null;
  signaling_device_id: string | null;
  is_self: boolean;
}

/** Online window for the account directory's last-seen (mirrors the
 * website dashboard's Seen column: the heartbeat cadence is 60 s, so
 * anything older than two ticks is offline). */
export const ACCOUNT_ONLINE_WINDOW_MS = 120_000;
