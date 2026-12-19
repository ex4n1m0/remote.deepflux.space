/** Machines rail (ADR-005, simplified by ADR-009, re-sourced by ADR-013
 * P2): the IM-style left column and THE machine list — the account's
 * machines (the website account's), one row each, with the person's
 * per-machine "Agent Listens" switch. ADR-020: the remote-control engine
 * is gone, and with it the pairing list, the connection-code box and the
 * Control verbs — every row is a machine of the account, and its assistant
 * is the way to it. Also home to the pinned "This machine" line and the
 * account's human-chat card. */
import { useState } from "react";
import { HumanChatCard } from "./HumanChatCard";
import { Icon } from "./Icon";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountMachine, HumanRoomState } from "../types";

/** ADR-019 step 4: a machine is addressed by its key — its connection
 * code, or, while the account's list names none, its installation id. The
 * backend keeps such a machine's talk in a file named by that id, and its
 * startup sweep keeps only ids of one shape: 40 to 48 letters and digits
 * without a zero — the ids the account server derives. The same rule here
 * (one rule, a review of step 4 found two), so the window never shows a
 * machine the backend cannot address. */
export function usableKey(value: string): boolean {
  return /^[a-z1-9]{40,48}$/i.test(value);
}

export interface MachineRow {
  /** What addresses the machine everywhere in the app: its connection
   * code, or its installation id (ADR-019 step 4) — the key its talk with
   * its assistant goes by. */
  key: string;
  name: string;
  /** Online while the account's list saw it within the heartbeat window. */
  online: boolean;
  active: boolean;
  /** The account installation this machine is: the "Agent Listens" switch
   * is by it (ADR-020). */
  installation: string;
}

/** The account's machines as rail rows — the one machine list. Self is not
 * a contact: the pinned "This machine" line is self (the `is_self` flag is
 * authoritative; the installation id is the belt-and-braces filter for
 * older payloads). A machine the list names no code for is addressed by its
 * installation id — only while that is usable as one (the backend's own
 * rule): otherwise nothing here can address it, not even its assistant.
 * Presence: the list's last-seen (refreshed every 30 s) — online inside the
 * window the website dashboard's Seen column uses, offline outside it. */
export function machinesFromAccount(
  account: AccountMachine[],
  selectedKey: string | null,
  thisInstallationId: string | null,
  nowMs: number = Date.now(),
): MachineRow[] {
  const rows: MachineRow[] = [];
  for (const m of account) {
    if (m.is_self || m.installation_id === thisInstallationId) continue;
    if (!m.signaling_device_id && !usableKey(m.installation_id)) continue;
    const key = m.signaling_device_id ?? m.installation_id;
    rows.push({
      key,
      name: m.label || `${m.installation_id.slice(0, 8)}…`,
      online: m.last_seen_at_ms !== null && nowMs - m.last_seen_at_ms < ACCOUNT_ONLINE_WINDOW_MS,
      active: selectedKey === key,
      installation: m.installation_id,
    });
  }
  return rows;
}

/** Client-side search: case-insensitive name or key (code or installation
 * id) substring. */
export function filterMachines(rows: MachineRow[], query: string): MachineRow[] {
  const q = query.trim().toLowerCase();
  if (!q) return rows;
  return rows.filter(
    (m) => m.name.toLowerCase().includes(q) || m.key.toLowerCase().includes(q),
  );
}

export function MachinesRail({
  machines,
  thisName,
  humanRoom,
  humanRoomActive,
  onOpenHumanRoom,
  onPick,
  listening,
  onToggleListen,
}: {
  machines: MachineRow[];
  /** This machine's display name. */
  thisName: string | null;
  /** ADR-013 D4/P3 human chat: the chat state for the rail card (null
   * before the first state). Optional — the card renders only when the
   * handler is wired (App), so the machine-list-only callers are
   * unchanged. */
  humanRoom?: HumanRoomState | null;
  humanRoomActive?: boolean;
  onOpenHumanRoom?: () => void;
  onPick: (key: string) => void;
  /** ADR-020 "Agent Listens": the account installations whose agent prompts
   * to this machine's assistant may reach (by installation id), and the verb
   * that turns one on (`on`) or off. Optional: the toggle renders only where
   * it is wired, so other callers of the rail are unchanged. */
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  const [query, setQuery] = useState("");

  const visible = filterMachines(machines, query);
  const filtering = query.trim().length > 0;

  return (
    <nav className="rail" aria-label="Machines">
      <div className="rail-head">
        <span>Machines</span>
      </div>

      <input
        type="search"
        className="rail-search"
        value={query}
        placeholder="Search"
        aria-label="Search machines"
        onChange={(e) => setQuery(e.target.value)}
        onKeyDown={(e) => {
          if (e.key === "Escape") setQuery("");
        }}
      />
      {filtering ? (
        <p className="hint" role="status">
          {visible.length} machine{visible.length === 1 ? "" : "s"}
        </p>
      ) : null}

      <ul className="rail-list">
        {visible.map((m) => (
          <MachineRowView
            key={m.key}
            row={m}
            onPick={onPick}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ))}
      </ul>
      {machines.length === 0 ? (
        <p className="rail-empty muted">
          No other machines yet — one appears here when it signs in to this account.
        </p>
      ) : null}

      <div className="rail-this">
        <div className="rail-head">
          <span>This machine</span>
        </div>
        {thisName ? <strong>{thisName}</strong> : null}
      </div>

      {/* ADR-013 D4/P3: the humans-only E2E chat entry — a separate user
       * surface below the machine list (no agent tool reads/posts rooms). */}
      {onOpenHumanRoom ? (
        <HumanChatCard
          room={humanRoom ?? null}
          active={humanRoomActive ?? false}
          onOpen={onOpenHumanRoom}
        />
      ) : null}
    </nav>
  );
}

function MachineRowView({
  row,
  onPick,
  listening,
  onToggleListen,
}: {
  row: MachineRow;
  onPick: (key: string) => void;
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  // ADR-020 "Agent Listens": the person's switch for a machine of the
  // account. Off — and so not asked — until they turn it on here.
  const listens = listening?.has(row.installation) ?? false;
  return (
    <li className="rail-row-wrap">
      <button
        type="button"
        className={`rail-row${row.active ? " active" : ""}`}
        onClick={() => onPick(row.key)}
        title="Open this machine"
      >
        <span className={`dot ${row.online ? "on" : "off"}`} aria-hidden="true" />
        <span className="rail-name">{row.name}</span>
      </button>
      {onToggleListen ? (
        // A toggle in the plain sense: one name, pressed = listening.
        <button
          type="button"
          className="ghost small rail-listen"
          aria-pressed={listens}
          onClick={() => onToggleListen(row.key, !listens)}
          title={
            listens
              ? "Agent listens: prompts to your assistant can reach this machine — click to stop that"
              : "Agent listens is off: prompts to your assistant do not reach this machine — click to let them"
          }
        >
          <Icon name="bot" size={12} />
          Agent listens
        </button>
      ) : null}
    </li>
  );
}
