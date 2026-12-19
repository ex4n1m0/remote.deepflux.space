/** Machines rail (ADR-005, simplified by ADR-009, discovery restored by
 * ADR-010, re-sourced by ADR-013 P2): the IM-style left column and THE
 * machine list — the trusted-host list (pairings) plus the account
 * directory (the website account's machines), merged one-row-per-machine.
 * Every row is both a chat and a remote-control target; paired machines
 * connect silently, account machines connect through the account-proof
 * path (asked once — "Always allow" makes it permanent; the controller
 * proves its installation, the host checks its account). The connect box
 * under the header still reaches any machine by code. A machine of this
 * room that shares no screen has a row too — no Control, but its assistant
 * (ADR-019 step 4). Also home to the pinned "This machine" card (host
 * role). */
import { useState } from "react";
import { hostView } from "../state/mapping";
import { CopyButton } from "./Common";
import { HumanChatCard } from "./HumanChatCard";
import { Icon } from "./Icon";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountMachine, HostStateName, HumanRoomState, PairingInfo } from "../types";

/** A connection code is exactly 16 hex characters (the peer's device id). */
export function looksLikeCode(value: string): boolean {
  return /^[0-9a-f]{16}$/.test(value.trim().toLowerCase());
}

export const BAD_CODE_HINT =
  "That is not a connection code — it is 16 letters and digits, shown on the other machine.";

/** ADR-019 step 4: a machine of this room is addressed by its key — its
 * connection code, or, while it shares no screen, its installation id. The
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
   * code, or — a machine of this room that shares no screen — its
   * installation id (ADR-019 step 4). */
  key: string;
  name: string;
  /** Its connection code; null while it shares no screen — no Control button
   * then, and its assistant still answers in its box. */
  code: string | null;
  online: boolean | null;
  active: boolean;
  /** Established pairing — connects without asking again. */
  trusted: boolean;
  /** Controller-side offer sent, host has not acked yet. */
  pending: boolean;
  /** ADR-010: surfaced by the discovery list (not paired yet). */
  fromDirectory: boolean;
  /** ADR-019 step 3: the machine is in THIS machine's room — it is in the
   * account's room-scoped list, paired or not. Its agent answers its box
   * with no screen session (a direct message over the room's chat). */
  inRoom: boolean;
  /** The code this machine is PAIRED by, when it is (ADR-019 step 4): a
   * machine that stopped sharing its screen keeps its pairing under the
   * code it had — "Forget" forgets that. Null for a row only the
   * account's list shows. */
  pairingCode: string | null;
  /** The account installation this machine is, when the account's list
   * shows it: what stays the same when its key changes with its sharing
   * (ADR-019 step 4). Null for a pairing made outside the account. */
  installation: string | null;
}

/** The trusted-host list as rail rows: name cached from the wire (or the
 * bare code); online while a session with the machine is live or while its
 * sealed LAN beacons arrive (ADR-017), and no state when nothing was heard
 * (ADR-009: no roster/directory presence — honest and minimal). */
export function machinesFromPairings(
  pairings: PairingInfo[],
  peerOnline: Record<string, boolean>,
  selectedKey: string | null,
): MachineRow[] {
  return pairings.map((p) => ({
    key: p.code,
    name: p.name ?? p.code,
    code: p.code,
    online: peerOnline[p.code] ?? null,
    active: selectedKey === p.code,
    trusted: !p.pending_ack,
    pending: p.pending_ack,
    fromDirectory: false,
    inRoom: false,
    pairingCode: p.code,
    installation: null,
  }));
}

/** ADR-013 P2: trusted list + account directory, ONE row per machine — the
 * merge is keyed by signaling device code, so a machine can never appear
 * twice. Pairings win: a paired row keeps its cached name (a placeholder
 * name that is just the bare code adopts the account label instead).
 * Presence: a `true` from either source wins — a live session shows online
 * even before the poll catches up, and the directory's last-seen flag
 * (refreshed every 30 s) clears the session-scoped `false` that a past
 * disconnect left behind.
 *
 * ADR-019 step 4 (the owner's ruling of 2026-12-12: sharing is about the
 * screen only): a row with no shared signaling id is no longer left out. It
 * is a machine of this room like any other — one row, under its
 * installation id, with no code and so no Control. When it is also paired
 * (it shared its screen once, and the account's list names the pairing's
 * installation) that pairing's row is the one: no second row, its name and
 * trust kept. */
export function unifiedMachines(
  pairings: PairingInfo[],
  peerOnline: Record<string, boolean>,
  selectedKey: string | null,
  account: AccountMachine[] | null,
  nowMs: number = Date.now(),
): MachineRow[] {
  const rows = machinesFromPairings(pairings, peerOnline, selectedKey);
  if (!account) return rows;
  const byKey = new Map(rows.map((r) => [r.key, r]));
  for (const m of account) {
    if (m.is_self) continue;
    const device = m.signaling_device_id;
    // Sharing no screen, it is addressed by its installation id — only
    // while that is usable as one (the backend's own rule): otherwise
    // nothing here can address it, not even its assistant.
    if (!device && !usableKey(m.installation_id)) continue;
    const online =
      m.last_seen_at_ms !== null && nowMs - m.last_seen_at_ms < ACCOUNT_ONLINE_WINDOW_MS;
    const name = m.label || `${m.installation_id.slice(0, 8)}…`;
    // The code its pairing is kept under: its own, or — it shares none —
    // the one of the pairing the account's list names by this installation.
    const pairedAs =
      device ??
      (pairings.find((p) => p.account_installation === m.installation_id)?.code ?? null);
    const existing = pairedAs === null ? null : (byKey.get(pairedAs) ?? null);
    if (existing) {
      if (existing.name === existing.code && m.label) {
        existing.name = m.label; // placeholder name — the account's label is real
      }
      existing.online = existing.online === true || online;
      // ADR-019 step 3: paired AND of this room — the usual case after one
      // Control (the accept completes the pairing).
      existing.inRoom = true;
      existing.installation = m.installation_id;
      if (!device) {
        // It stopped sharing its screen: the same row, now under its id.
        byKey.delete(existing.key);
        existing.key = m.installation_id;
        existing.code = null;
        existing.active = selectedKey === m.installation_id;
        byKey.set(existing.key, existing);
      }
      continue;
    }
    const key = device ?? m.installation_id;
    const row: MachineRow = {
      key,
      name,
      code: device,
      online,
      active: selectedKey === key,
      trusted: false,
      pending: false,
      fromDirectory: true,
      inRoom: true,
      pairingCode: null,
      installation: m.installation_id,
    };
    byKey.set(key, row);
    rows.push(row);
  }
  return rows;
}

/** A machine as it was selected: its key, and — when the account's list
 * showed it — its installation. */
export interface MachineIdentity {
  key: string;
  installation: string | null;
}

/** The row of the machine that is selected (pure). ADR-019 step 4 (a
 * review finding): a machine's key CHANGES when it starts or stops sharing
 * its screen — its connection code, or its installation id. The page must
 * stay open on the same machine: `was` is the selected machine as it was
 * last seen, and a row is the same machine by that installation, or by the
 * code it is paired under. Gone is gone. */
export function selectedRow(
  rows: MachineRow[],
  key: string | null,
  was: MachineIdentity | null,
): MachineRow | null {
  if (key === null) return null;
  const exact = rows.find((m) => m.key === key);
  if (exact) return exact;
  if (was === null || was.key !== key) return null;
  return (
    rows.find(
      (m) =>
        (was.installation !== null && m.installation === was.installation) ||
        m.pairingCode === key,
    ) ?? null
  );
}

/** What the selected machine is, as of this render (pure). ADR-019 step 4
 * (a review of the fixes): the installation is carried over only from what
 * the SAME machine was — under the same key. A row that lost it (the
 * account's list no longer shows it) keeps its identity while its page is
 * open; another machine's row never takes it with it. */
export function identityAfter(row: MachineRow, was: MachineIdentity | null): MachineIdentity {
  return {
    key: row.key,
    installation:
      row.installation ?? (was !== null && was.key === row.key ? was.installation : null),
  };
}

/** Self is not a contact: the account row for THIS machine never reaches
 * the merged list (the pinned "This machine" card represents self). The
 * `is_self` flag is authoritative; the caller keeps this belt-and-braces
 * filter for older payloads. */
export function excludeSelfAccount(
  machines: AccountMachine[],
  thisInstallationId: string | null,
): AccountMachine[] {
  return machines.filter((m) => !m.is_self && m.installation_id !== thisInstallationId);
}

/** Machine-page removal (ADR-009): two-step confirm — forgetting a
 * machine brings back its approval request. */
export function RemoveMachineButton({
  name,
  onRemove,
}: {
  name: string;
  onRemove: () => void;
}) {
  const [confirming, setConfirming] = useState(false);
  if (!confirming) {
    return (
      <button
        type="button"
        className="ghost small machine-remove"
        onClick={() => setConfirming(true)}
        title={`Forget ${name} — it will have to be approved again`}
        aria-label={`Forget ${name}`}
      >
        <Icon name="trash" />
        Forget
      </button>
    );
  }
  return (
    <span className="machine-remove-confirm" role="alertdialog" aria-label="Forget machine">
      <span className="hint">
        Forget {name}? It asks for approval again next time.
      </span>
      <button
        type="button"
        className="danger small"
        onClick={() => {
          setConfirming(false);
          onRemove();
        }}
      >
        Forget
      </button>
      <button type="button" className="ghost small" onClick={() => setConfirming(false)}>
        Cancel
      </button>
    </span>
  );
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
  thisCode,
  thisName,
  hostState,
  sharing,
  humanRoom,
  humanRoomActive,
  onJoinHumanRoom,
  onOpenHumanRoom,
  onPick,
  onConnect,
  onShare,
  onStopShare,
  listening,
  onToggleListen,
}: {
  machines: MachineRow[];
  thisCode: string;
  /** ADR-009: this machine's display name — the identity family sees. */
  thisName: string | null;
  hostState: HostStateName;
  sharing: boolean;
  /** ADR-013 D4/P3 human chat: the room state for the rail card (null
   * before join). Optional — the card renders only when the handlers are
   * wired (App), so the machine-list-only callers are unchanged. */
  humanRoom?: HumanRoomState | null;
  humanRoomActive?: boolean;
  onJoinHumanRoom?: () => void;
  onOpenHumanRoom?: () => void;
  onPick: (key: string) => void;
  onConnect: (code: string, agent: boolean) => void;
  onShare: () => void;
  onStopShare: () => void;
  /** ADR-020 "Agent Listens": the account installations whose agent prompts
   * to this machine's assistant may reach (by installation id), and the verb
   * that turns one on (`on`) or off. Optional: the toggle renders only where
   * both are wired, so other callers of the rail are unchanged. */
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  const [code, setCode] = useState("");
  const [codeError, setCodeError] = useState<string | null>(null);
  const [query, setQuery] = useState("");
  const host = hostView(hostState);

  const dial = (agent: boolean) => {
    const c = code.trim().toLowerCase();
    if (!c) return;
    // 0.10.2 UX review: catch typos HERE — a bad shape used to reach the
    // service and come back as a wrong "machine isn't online" diagnosis.
    if (!looksLikeCode(c)) {
      setCodeError(BAD_CODE_HINT);
      return;
    }
    setCodeError(null);
    setCode("");
    onConnect(c, agent);
  };

  const visible = filterMachines(machines, query);
  const filtering = query.trim().length > 0;
  const trusted = visible.filter((m) => m.trusted);
  const pending = visible.filter((m) => !m.trusted && m.pending);
  const discovered = visible.filter((m) => !m.trusted && !m.pending);

  return (
    <nav className="rail" aria-label="Machines">
      <div className="rail-head">
        <span>Machines</span>
      </div>

      <div className="rail-add">
        <input
          value={code}
          placeholder="Connection code"
          aria-label="Connection code"
          title="The code is on the other machine's “This machine” card"
          aria-invalid={codeError ? true : undefined}
          onChange={(e) => {
            setCode(e.target.value);
            setCodeError(null);
          }}
          onKeyDown={(e) => {
            if (e.key === "Enter") dial(false);
          }}
        />
        <div className="row">
          <button
            type="button"
            className="primary small"
            disabled={!code.trim()}
            onClick={() => dial(false)}
            title="Open the other machine's screen and control it"
          >
            <Icon name="monitor" />
            Control
          </button>
          <button
            type="button"
            className="ghost small"
            disabled={!code.trim()}
            onClick={() => dial(true)}
            title="Give the other machine's assistant a task — no screen"
          >
            <Icon name="bot" />
            Agent
          </button>
        </div>
        {codeError ? (
          <p className="form-error" role="alert">
            {codeError}
          </p>
        ) : null}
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
        {trusted.map((m) => (
          <MachineRowView
            key={m.key}
            row={m}
            onPick={onPick}
            onConnect={onConnect}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ))}
        {pending.length > 0 ? (
          <li className="rail-group-hint">Waiting for their approval</li>
        ) : null}
        {pending.map((m) => (
          <MachineRowView
            key={m.key}
            row={m}
            onPick={onPick}
            onConnect={onConnect}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ))}
        {discovered.length > 0 ? (
          <li className="rail-group-hint">Not paired yet</li>
        ) : null}
        {discovered.map((m) => (
          <MachineRowView
            key={m.key}
            row={m}
            onPick={onPick}
            onConnect={onConnect}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ))}
      </ul>
      {machines.length === 0 ? (
        <p className="rail-empty muted">No machines yet — enter a code above.</p>
      ) : null}

      <div className="rail-this">
        <div className="rail-head">
          <span>This machine</span>
          <span className={`dot ${sharing ? "on" : "off"}`} aria-hidden="true" />
        </div>
        {thisName ? <strong>{thisName}</strong> : null}{" "}
        <span className="chip chip-neutral">{host.status}</span>
        <div className="row">
          <CopyButton value={thisCode} label="code" chip />
        </div>
        {host.can.start ? (
          <button
            type="button"
            className="primary small"
            onClick={onShare}
            title="Let others connect to this screen — they ask once"
          >
            <Icon name="share" />
            Share this machine
          </button>
        ) : null}
        {host.can.stop ? (
          <button
            type="button"
            className="small"
            onClick={onStopShare}
            title="Stop letting others connect"
          >
            <Icon name="stop" />
            Stop sharing
          </button>
        ) : null}
      </div>

      {/* ADR-013 D4/P3: the humans-only E2E chat entry — a separate user
       * surface below the machine list (no agent tool reads/posts rooms). */}
      {onJoinHumanRoom && onOpenHumanRoom ? (
        <HumanChatCard
          room={humanRoom ?? null}
          active={humanRoomActive ?? false}
          onJoin={onJoinHumanRoom}
          onOpen={onOpenHumanRoom}
        />
      ) : null}
    </nav>
  );
}

function MachineRowView({
  row,
  onPick,
  onConnect,
  listening,
  onToggleListen,
}: {
  row: MachineRow;
  onPick: (key: string) => void;
  onConnect: (code: string, agent: boolean) => void;
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  // ADR-019 step 4: a machine that shares no screen has no Control — its
  // page is its assistant's box.
  const code = row.code;
  // ADR-020 "Agent Listens": the person's switch for a machine of the
  // account (a row the account's list shows). Off — and so not asked —
  // until they turn it on here.
  const listens = row.installation !== null && (listening?.has(row.installation) ?? false);
  return (
    <li className={`rail-row-wrap${row.pending ? " pending" : ""}`}>
      <button
        type="button"
        className={`rail-row${row.active ? " active" : ""}`}
        onClick={() => onPick(row.key)}
        title={
          row.pending
            ? "Waiting for their approval"
            : code === null
              ? "Shares no screen — give its assistant a task instead"
              : row.fromDirectory
                ? "Found via the discovery list — Control asks their user once"
                : "Open this machine"
        }
      >
        <span
          className={`dot ${row.online === true ? "on" : row.online === false ? "off" : "unknown"}`}
          aria-hidden="true"
        />
        <span className="rail-name">{row.name}</span>
        {row.trusted ? (
          <span className="trusted-shield" title="Trusted — connects without asking again">
            <Icon name="check" size={12} />
          </span>
        ) : null}
        {code === null ? (
          // It shares no screen: not "paired" and not "discovered" — its
          // assistant is the way to it. (Still trusted, if it was: above.)
          <span
            className="dir-tag"
            title="Shares no screen — its assistant still answers"
            aria-hidden="true"
          >
            <Icon name="bot" size={12} />
          </span>
        ) : row.trusted ? null : row.fromDirectory ? (
          <span
            className="dir-tag"
            title="Discovered — pair it once and it stays"
            aria-hidden="true"
          >
            <Icon name="link" size={12} />
          </span>
        ) : null}
      </button>
      {row.installation !== null && onToggleListen ? (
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
      {code === null ? null : (
        <button
          type="button"
          className="ghost small rail-connect"
          onClick={() => onConnect(code, false)}
          title={
            row.trusted
              ? "Trusted machine — connects without asking again"
              : row.fromDirectory
                ? "They'll be asked to allow it — once, then it's saved"
                : "They'll be asked to allow it"
          }
          aria-label={`Control ${row.name}${row.online === false ? " (offline)" : ""}`}
        >
          <Icon name="monitor" />
        </button>
      )}
    </li>
  );
}
