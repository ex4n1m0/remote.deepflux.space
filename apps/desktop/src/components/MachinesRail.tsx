/** Machines rail (ADR-005, simplified by ADR-009, re-sourced by ADR-013
 * P2): the IM-style left column and THE machine list — the account's
 * machines (the website account's), one box each, with the person's
 * per-machine "Agent Listens" switch. ADR-020: the remote-control engine
 * is gone, and with it the pairing list, the connection-code box and the
 * Control verbs — every box is a machine of the account, and its agent is
 * the way to it.
 *
 * The owner's design (2026-12-19): every machine of the account, top to
 * bottom, and nothing else. A machine is a box holding its name and one
 * small switch that reads "on" (green) or "off" (red). No search, no
 * header, no caption; the only other thing in the rail is the account's
 * chat — one tile above the list. This machine itself is the first box
 * (the owner's review the same day: an account with no other machine made
 * the rail an empty box), with a switch of its own: off leaves this
 * machine out of what the person asks from here — their agent then only
 * reaches the other machines. Every switch in this list is this window's
 * alone: it says what THIS machine's agent does, and binds no other
 * machine of the account, which decides for itself. A machine last seen
 * outside the heartbeat window has a dimmed name: the one sign of it
 * here. */
import { Icon } from "./Icon";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountMachine } from "../types";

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
 * a contact: it is the machine the person is at (the `is_self` flag is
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

export function MachinesRail({
  machines,
  thisMachine,
  humanRoomActive,
  onOpenHumanRoom,
  onPick,
  listening,
  onToggleListen,
}: {
  machines: MachineRow[];
  /** This machine itself — the first box of the list, so the rail is never
   * empty for a signed-in account. Its `key` and `installation` are this
   * machine's installation id, the one its switch goes by. Null until the
   * directory (or the local device name) has its name. */
  thisMachine?: MachineRow | null;
  /** ADR-013 D4/P3 human chat: the center pane is currently showing the
   * account's chat. Optional — the chat's entry renders only where the
   * handler is wired (App), so the machine-list-only callers are
   * unchanged. */
  humanRoomActive?: boolean;
  onOpenHumanRoom?: () => void;
  onPick: (key: string) => void;
  /** ADR-020 "Agent Listens": the account installations whose agent this
   * machine's agent may hand tasks to (by installation id) — and this
   * machine itself while the person has not turned it off — and the verb
   * that turns one on (`on`) or off. Optional: the switch renders only
   * where it is wired, so other callers of the rail are unchanged. */
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  return (
    <nav className="rail" aria-label="Machines">
      {onOpenHumanRoom ? (
        // The account's chat: the one tile above the list. Pressed while the
        // center pane shows the conversation.
        <button
          type="button"
          className="ghost icon-btn rail-chat"
          aria-label="Only Humans Chat"
          aria-pressed={humanRoomActive ?? false}
          onClick={onOpenHumanRoom}
          title="The account's chat — the people signed in to this account talk here"
        >
          <Icon name="message" />
        </button>
      ) : null}

      <ul className="rail-list">
        {thisMachine ? (
          <MachineBox
            row={thisMachine}
            thisMachine
            onPick={onPick}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ) : null}
        {machines.map((m) => (
          <MachineBox
            key={m.key}
            row={m}
            onPick={onPick}
            listening={listening}
            onToggleListen={onToggleListen}
          />
        ))}
      </ul>
    </nav>
  );
}

function MachineBox({
  row,
  thisMachine,
  onPick,
  listening,
  onToggleListen,
}: {
  row: MachineRow;
  /** This machine's own box: its name is a label (it has no page — its
   * agent is the panel on the right), and its switch is the person's own. */
  thisMachine?: boolean;
  onPick: (key: string) => void;
  listening?: ReadonlySet<string>;
  onToggleListen?: (key: string, on: boolean) => void;
}) {
  // ADR-020 "Agent Listens": the person's switch for a machine of the
  // account — on: this machine's agent may hand it tasks. Off, and so
  // never asked, until they turn it on here. For THIS machine: on from the
  // first run; off, the person's own agent leaves it out of what they ask.
  const listens = listening?.has(row.installation) ?? false;
  return (
    <li className={`rail-box${row.active ? " active" : ""}`}>
      {thisMachine ? (
        <span className="rail-name" title="This machine — you are here">
          {row.name}
        </span>
      ) : (
        <button
          type="button"
          className={`rail-name${row.online ? "" : " offline"}`}
          onClick={() => onPick(row.key)}
          title="Open this machine"
        >
          {row.name}
        </button>
      )}
      {onToggleListen ? (
        // A toggle in the plain sense: the word is its state, pressed =
        // on. The name carries the machine, so the switch is told apart
        // from its neighbours' by assistive technology.
        <button
          type="button"
          className={`rail-switch ${listens ? "on" : "off"}`}
          aria-pressed={listens}
          aria-label={
            thisMachine
              ? `${row.name}: this machine's agent ${listens ? "on" : "off"}`
              : `${row.name}: agent listens ${listens ? "on" : "off"}`
          }
          onClick={() => onToggleListen(row.key, !listens)}
          title={
            thisMachine
              ? listens
                ? "On: your agent acts on this machine too when you ask for every machine — click to leave this machine out"
                : "Off: your agent leaves this machine out of what you ask from here — click to include it again"
              : listens
                ? "On: your agent may hand tasks to this machine — click to turn off"
                : "Off: your agent hands this machine nothing — click to let it"
          }
        >
          {listens ? "on" : "off"}
        </button>
      ) : null}
    </li>
  );
}
