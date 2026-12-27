/** Machines rail (ADR-005, simplified by ADR-009, re-sourced by ADR-013
 * P2): the IM-style left column and THE machine list — the account's
 * machines (the website account's), one box each. ADR-020: the remote-
 * control engine is gone, and with it the pairing list, the connection-code
 * box and the Control verbs — every box is a machine of the account, and
 * its agent is the way to it.
 *
 * The owner's design (2026-12-19): every machine of the account, top to
 * bottom, and nothing else. A machine is a box holding its name. No search,
 * no header, no caption; the only other thing in the rail is the account's
 * chat — one tile above the list. This machine itself is the first box (the
 * owner's review the same day: with no other machine in the account the
 * rail was an empty box). Its box is a name and never a press: it has no
 * page — the person is at it, and its agent is the pane on the right.
 *
 * 0.21.0 (the owner, 2026-12-26): the "on"/"off" switch each box carried is
 * gone — "make it be an online / offline indicator": a small dot by the
 * name, green while the account's list saw the computer inside the
 * heartbeat window, grey outside it. And "sort machines by online / offline
 * status": this computer first, then the online computers by name, then the
 * offline ones by name. The sign says only what the account's list says. */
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
  /** 0.21.0: when the account's list last saw the machine (Unix
   * milliseconds) — what `online` is read off. Null until it ever did. */
  lastSeenAtMs: number | null;
  /** Online while the account's list saw it within the heartbeat window —
   * read in ONE place, `seenLately`. This computer's own row is online by
   * being here (App sets it), whatever its list says. */
  online: boolean;
  active: boolean;
  /** The account installation this machine is. */
  installation: string;
}

/** Online while the account's list saw the machine within the heartbeat
 * window — the one place the sign is read (0.21.0: the indicator and the
 * order of the rail both say it). */
export function seenLately(lastSeenAtMs: number | null, nowMs: number = Date.now()): boolean {
  return lastSeenAtMs !== null && nowMs - lastSeenAtMs < ACCOUNT_ONLINE_WINDOW_MS;
}

/** The rail's order (the owner, 2026-12-26): the online computers first,
 *  then the offline ones — each by name, as the Commander sorts its files
 *  (the case of a name does not count). A stable sort: names that tie keep
 *  the account's own order. This computer is not among these rows — the
 *  rail draws its box first, on its own. */
function byOnlineThenName(a: MachineRow, b: MachineRow): number {
  return (
    Number(b.online) - Number(a.online) ||
    a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true })
  );
}

/** The account's machines as rail rows — the one machine list. Self is not
 * a contact: it is the machine the person is at (the `is_self` flag is
 * authoritative; the installation id is the belt-and-braces filter for
 * older payloads). A machine the list names no code for is addressed by its
 * installation id — only while that is usable as one (the backend's own
 * rule): otherwise nothing here can address it, not even its assistant.
 * Presence: the list's last-seen (refreshed every 30 s) — online inside the
 * window the website dashboard's Seen column uses, offline outside it.
 * 0.21.0: the rows come out in the rail's order (`byOnlineThenName`) — one
 * list, so the Commander tabs take the same. */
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
      lastSeenAtMs: m.last_seen_at_ms,
      online: seenLately(m.last_seen_at_ms, nowMs),
      active: selectedKey === key,
      installation: m.installation_id,
    });
  }
  return rows.sort(byOnlineThenName);
}

export function MachinesRail({
  machines,
  thisMachine,
  humanRoomActive,
  onOpenHumanRoom,
  onPick,
}: {
  machines: MachineRow[];
  /** This machine itself — the first box of the list, so the rail is never
   * empty for a signed-in account. Its `key` and `installation` are this
   * machine's installation id. Null until the directory (or the local
   * device name) has its name. */
  thisMachine?: MachineRow | null;
  /** ADR-013 D4/P3 human chat: the center pane is currently showing the
   * account's chat. Optional — the chat's entry renders only where the
   * handler is wired (App), so the machine-list-only callers are
   * unchanged. */
  humanRoomActive?: boolean;
  onOpenHumanRoom?: () => void;
  onPick: (key: string) => void;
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
        {thisMachine ? <MachineBox row={thisMachine} thisMachine onPick={onPick} /> : null}
        {machines.map((m) => (
          <MachineBox key={m.key} row={m} onPick={onPick} />
        ))}
      </ul>
    </nav>
  );
}

function MachineBox({
  row,
  thisMachine,
  onPick,
}: {
  row: MachineRow;
  /** This machine's own box: its name is a label (it has no page — its
   * agent is the panel on the right). */
  thisMachine?: boolean;
  onPick: (key: string) => void;
}) {
  return (
    <li className={`rail-box${row.active ? " active" : ""}`}>
      {/* 0.21.0: the online/offline indicator, in the switch's place. It
          says nothing to assistive technology: the machine's page says the
          state in words, and the name stays the box's one name. */}
      <span className={`dot ${row.online ? "on" : "off"}`} aria-hidden="true" />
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
    </li>
  );
}
