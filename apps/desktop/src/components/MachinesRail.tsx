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
 * offline ones by name. The sign says only what the account's list says.
 *
 * 2026-12-27 (the website client): after the computers come the account's
 * browsers — the owner signed in on the website, one tile each,
 * "‹name› · website" (`browserRows`, a list of their own). A tile opens the
 * private chat with them. A browser is a private-chat partner and never a
 * machine: it is in none of the machines' lists, and no ask or stop goes to
 * it. */
import { Icon } from "./Icon";
import { ACCOUNT_ONLINE_WINDOW_MS } from "../types";
import type { AccountBrowser, AccountMachine } from "../types";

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
 * Presence: the list's last-seen (refreshed every 60 s) — online inside
 * the window the website dashboard's Seen column uses, offline outside it.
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

/** A browser of the account as the rail shows it (2026-12-27, the website
 *  client). It is no `MachineRow`: it names no installation of the account,
 *  so nothing that works by one — an update order, a removal — can take
 *  it; it only looks the same in the rail (the sign, the name, the key the
 *  name opens). */
export interface BrowserRow {
  /** The browser's chat peer id — what addresses it everywhere in the app,
   *  as a machine's key does it: its lines are kept under it, and a line to
   *  it goes by it unchanged. */
  key: string;
  /** "‹name› · website" — the tile's one label, its head's, and its
   *  private pane's title (`browserRows`). */
  name: string;
  /** Online while the website saw it inside the heartbeat window — the
   *  machines' own rule (`seenLately`). */
  online: boolean;
  active: boolean;
}

/** What the directory calls a browser of the account: "<user> (browser)". */
const BROWSER_SUFFIX = " (browser)";

/** The directory's name without its " (browser)" — exactly that suffix, and
 *  only at the end: a name that merely carries the word keeps it. */
function withoutBrowserSuffix(name: string): string {
  return name.endsWith(BROWSER_SUFFIX) ? name.slice(0, -BROWSER_SUFFIX.length) : name;
}

/** The account's browsers as rail rows (2026-12-27, the website client): a
 *  list of their own, drawn after the machines' boxes and never among them.
 *  Each is called "‹name› · website" — the directory's own name with its
 *  " (browser)" taken off. Two browsers of one account share that name (two
 *  tabs, two browsers): each then says the LAST six characters of its peer
 *  id, which are its own — the first six would not do, being "12D3Ko" on
 *  every peer id there is (every id of an Ed25519 key begins "12D3KooW").
 *  Online by the rail's one rule (`seenLately`), read off the website's own
 *  sighting of the tab; in the directory's own order. Nothing is kept: read
 *  again, a tab that closed is offline by itself. */
export function browserRows(
  browsers: AccountBrowser[],
  selectedKey: string | null,
  nowMs: number = Date.now(),
): BrowserRow[] {
  const shown = browsers.map((b) => withoutBrowserSuffix(b.name));
  const shared = new Set(shown.filter((name, at) => shown.indexOf(name) !== at));
  return browsers.map((b, at) => {
    const name = shown[at];
    return {
      key: b.peer,
      name: `${shared.has(name) ? `${name} ${b.peer.slice(-6)}` : name} · website`,
      online: seenLately(b.seen_at_ms, nowMs),
      active: selectedKey === b.peer,
    };
  });
}

export function MachinesRail({
  machines,
  browsers = [],
  thisMachine,
  humanRoomActive,
  onOpenHumanRoom,
  onPick,
}: {
  machines: MachineRow[];
  /** 2026-12-27 (the website client): the account's browsers (`browserRows`),
   *  one tile each after the machines' boxes — a list of their own: none of
   *  them is a machine. Optional: nothing is drawn where none are listed. */
  browsers?: BrowserRow[];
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
        {/* The browsers AFTER the machines (2026-12-27): another list, never
            among them — the same box, its name opening the private chat
            with the owner at the website. */}
        {browsers.map((b) => (
          <MachineBox key={b.key} row={b} website onPick={onPick} />
        ))}
      </ul>
    </nav>
  );
}

/** What a rail box shows — a machine's row or a browser's, alike: the sign,
 *  the name, and the key the name opens. */
type BoxRow = Pick<MachineRow, "key" | "name" | "online" | "active">;

function MachineBox({
  row,
  thisMachine,
  website,
  onPick,
}: {
  row: BoxRow;
  /** This machine's own box: its name is a label (it has no page — its
   *  agent is the panel on the right). */
  thisMachine?: boolean;
  /** A browser's tile (2026-12-27): the same box, its name opening the
   *  private chat with the owner at the website — and no machine's word on
   *  it: the label alone says what it is. */
  website?: boolean;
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
          title={website ? undefined : "Open this machine"}
        >
          {row.name}
        </button>
      )}
    </li>
  );
}
