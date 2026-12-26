/** One Commander file pane (ADR-025) — the surface mounts it twice.
 * `machine` null browses this computer; a key browses another machine of
 * the account (roots, listing and the write verbs go to it over the sealed
 * channel; `commanderOpen` is this computer's only, so a file on another
 * computer does not open from here). The pane owns its own history, path,
 * listing, selection and sort; the surface reaches in through the `ref`
 * (path, selection, refresh, rename) to run the cross-pane verbs — F5/F6
 * go FROM the active pane TO the other, so the surface needs the panes'
 * state, and the panes keep none of each other's. */
import {
  useEffect,
  useImperativeHandle,
  useMemo,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
  type MouseEvent as ReactMouseEvent,
  type Ref,
} from "react";
import { api } from "../ipc";
import { Icon } from "./Icon";
import { baseName, formatBytes, formatMs, readableError, shownName } from "./commanderFormat";
import type { CommanderEntry, CommanderListing, CommanderPeer, CommanderRoot } from "../types";

/** What the surface may ask of a pane it drives (the active pane's side of
 * F5/F6/F7/F8/F2 and the post-job refresh). */
export interface FilePaneHandle {
  /** The machine this pane browses — null for this computer. */
  machine: string | null;
  /** The folder shown now (null until the first listing answers). */
  path: () => string | null;
  /** The selected entries' paths, in list order. */
  selectedPaths: () => string[];
  /** List the current folder again. */
  refresh: () => void;
  /** Start renaming the one selected row; false when that is not possible. */
  beginRename: () => boolean;
}

type SortKey = "name" | "size" | "modified";

type Sort = { key: SortKey; down: boolean };

export interface FilePaneProps {
  machine: string | null;
  /** The pane's title: this computer's name, or the other machine's. */
  label: string;
  /** The pane the last click or focus landed in — the one F5/F6 act from. */
  active: boolean;
  onActivate: () => void;
  /** The right-click menu asks the surface (it owns the verbs). */
  onContext: (x: number, y: number) => void;
  /** The sealed channel's last word about the other machine; null on a
   * local pane (this computer needs no channel). */
  peer: CommanderPeer | null;
  ref?: Ref<FilePaneHandle>;
}

/** A channel state as the pane's chip words it (ADR-025): a computer
 * nothing was asked of yet is said so, gone is offline, one that cannot
 * serve files at all — it refused the offer, or is a Deeparzak from before
 * the Commander — says so plainly, and one whose files travel over a live
 * direct connection (ADR-027) says that. Every state Rust reports has its
 * word here, and Rust reports no other. */
export function peerWord(state: CommanderPeer["state"]): string {
  switch (state) {
    case "ready":
      return "Ready";
    case "direct":
      return "Direct";
    case "offline":
      return "Offline";
    case "idle":
      return "Not connected yet";
    case "refused":
    case "old-app":
      return "Not available on that computer";
  }
}

export function peerChipClass(state: CommanderPeer["state"]): string {
  switch (state) {
    case "ready":
    case "direct":
      return "chip-good";
    case "offline":
      return "chip-warn";
    case "idle":
      return "chip-progress";
    case "refused":
    case "old-app":
      return "chip-bad";
  }
}

/** The rows a listing shows: hidden and system rows only with the switch
 * on, names through the filter, folders always first, then by the sorted
 * column. A plain function of its four inputs, so a listing that lands can
 * be laid out exactly as the render will lay it out. */
function rowsOf(
  listing: CommanderListing | null,
  showHidden: boolean,
  filter: string,
  sort: Sort,
): CommanderEntry[] {
  const all = listing?.entries ?? [];
  const needle = filter.trim().toLowerCase();
  const shown = all.filter(
    (entry) =>
      (showHidden || !(entry.hidden || entry.system)) &&
      (needle === "" || entry.name.toLowerCase().includes(needle)),
  );
  const byKey = (a: CommanderEntry, b: CommanderEntry): number => {
    let order: number;
    if (sort.key === "size") order = (a.sizeBytes ?? -1) - (b.sizeBytes ?? -1);
    else if (sort.key === "modified") order = (a.modifiedMs ?? -1) - (b.modifiedMs ?? -1);
    else order = a.name.localeCompare(b.name, undefined, { sensitivity: "base", numeric: true });
    return sort.down ? -order : order;
  };
  const dirs = shown.filter((e) => e.kind === "dir").sort(byKey);
  const rest = shown.filter((e) => e.kind !== "dir").sort(byKey);
  return [...dirs, ...rest];
}

/** The folder above `p`, or null when p is a root (drives keep their
 * backslash: `C:` -> `C:\`; `C:\` itself has none above it). */
function parentPath(p: string): string | null {
  const cut = Math.max(p.lastIndexOf("\\"), p.lastIndexOf("/"));
  if (cut === -1) return null;
  const parent = p.slice(0, cut);
  const up = parent.endsWith(":") ? parent + "\\" : parent;
  return up === p ? null : up;
}

export function FilePane({ machine, label, active, onActivate, onContext, peer, ref }: FilePaneProps) {
  const [roots, setRoots] = useState<CommanderRoot[] | null>(null);
  const [rootsError, setRootsError] = useState<string | null>(null);
  const [dir, setDir] = useState<string | null>(null);
  const [listing, setListing] = useState<CommanderListing | null>(null);
  const [loading, setLoading] = useState(false);
  const [listError, setListError] = useState<string | null>(null);
  const [openError, setOpenError] = useState<string | null>(null);
  const [filter, setFilter] = useState("");
  const [showHidden, setShowHidden] = useState(false);
  const [sort, setSort] = useState<Sort>({ key: "name", down: false });
  const [sel, setSel] = useState<ReadonlySet<string>>(new Set());
  const [cursor, setCursor] = useState<number | null>(null);
  const [renaming, setRenaming] = useState<{ path: string; name: string } | null>(null);
  const [hist, setHist] = useState<string[]>([]);
  const [fut, setFut] = useState<string[]>([]);
  // The path box's text while it is being edited; null shows the folder.
  const [pathDraft, setPathDraft] = useState<string | null>(null);
  // Where a Shift+click ranges from.
  const anchorRef = useRef<number | null>(null);
  // Type-to-search: the letters so far, forgotten 1.5 s after the last one.
  const typeBuf = useRef("");
  /** The folder shown on the last render — a verb's late answer refreshes
   * this, never the folder it was submitted under. */
  const shownDir = useRef(dir);
  shownDir.current = dir;
  const typeTimer = useRef<number | null>(null);

  // The listing asked for last is the one shown: a slower answer to an
  // earlier folder (or to this pane's earlier machine) is dropped.
  const asked = useRef(0);
  // The folder whose listing is on screen — null until the first answer,
  // and again from a machine change until that machine's first one.
  const folder = useRef<string | null>(null);
  const load = (which: string) => {
    const mine = ++asked.current;
    setLoading(true);
    setListError(null);
    setOpenError(null);
    api
      .commanderList(which, machine ?? undefined)
      .then((answer) => {
        if (mine !== asked.current) return;
        // The same folder listed again — the Refresh button, a verb that
        // just changed it, a job landing bytes in it (at most twice a
        // second) — keeps what the person is doing in it (found in review,
        // 2026-12-21: a transfer into the folder on screen erased the
        // selection, the cursor, an open rename box and a half-typed path,
        // twice a second). Another folder starts clean.
        const again = folder.current === which;
        folder.current = answer.path;
        setDir(answer.path);
        setListing(answer);
        if (!again) {
          setPathDraft(null);
          setSel(new Set());
          setCursor(null);
          anchorRef.current = null;
          setRenaming(null);
          return;
        }
        // The path box is left alone: a half-typed path is the person's.
        // What refers to a row keeps it only while the listing still has it.
        const listed = new Set(answer.entries.map((entry) => entry.path));
        setSel((current) => new Set([...current].filter((path) => listed.has(path))));
        setRenaming((current) => (current !== null && listed.has(current.path) ? current : null));
        // The cursor and the Shift+click anchor are places in the list, not
        // rows: each follows its row to where this listing put it — or goes,
        // with a row that is no longer listed or no longer shown.
        const now = doing.current;
        const rows = rowsOf(answer, now.showHidden, now.filter, now.sort);
        const follows = (index: number | null): number | null => {
          const row = index === null ? undefined : now.rows[index];
          if (row === undefined || !listed.has(row.path)) return null;
          const at = rows.findIndex((candidate) => candidate.path === row.path);
          return at === -1 ? null : at;
        };
        setCursor(follows(now.cursor));
        anchorRef.current = follows(anchorRef.current);
      })
      .catch((err) => {
        if (mine === asked.current) setListError(readableError(err));
      })
      .finally(() => {
        if (mine === asked.current) setLoading(false);
      });
  };

  const navigate = (next: string) => {
    const target = next.trim();
    if (target === "") return;
    const from = dir;
    if (from && from !== target) {
      setHist((current) => [...current, from]);
      setFut([]);
    }
    load(target);
  };

  const back = () => {
    if (hist.length === 0 || !dir) return;
    const target = hist[hist.length - 1];
    setHist((current) => current.slice(0, -1));
    setFut((current) => [dir, ...current]);
    load(target);
  };

  const forward = () => {
    if (fut.length === 0 || !dir) return;
    const target = fut[0];
    setFut((current) => current.slice(1));
    setHist((current) => [...current, dir]);
    load(target);
  };

  const up = () => {
    if (!dir) return;
    const parent = parentPath(dir);
    if (parent) navigate(parent);
  };

  // First word: the machine's roots, then its first one listed.
  useEffect(() => {
    let cancelled = false;
    // Whatever was asked of the pane's earlier machine is not the answer now.
    asked.current += 1;
    // Nor is its folder: the same path on the new machine is another
    // folder's listing, and nothing of the old one is kept for it.
    folder.current = null;
    setRoots(null);
    setRootsError(null);
    api
      .commanderRoots(machine ?? undefined)
      .then((rs) => {
        if (cancelled) return;
        setRoots(rs);
        if (rs.length > 0) load(rs[0].path);
        else setListError("There is no location to list here.");
      })
      .catch((err) => {
        if (!cancelled) setRootsError(readableError(err));
      });
    return () => {
      cancelled = true;
    };
    // One pull per pane — one machine, one pull (the verb follows `machine`).
  }, [machine]);

  useEffect(
    () => () => {
      if (typeTimer.current !== null) clearTimeout(typeTimer.current);
    },
    [],
  );

  // Rows shown, laid out by `rowsOf`.
  const visible = useMemo(() => rowsOf(listing, showHidden, filter, sort), [listing, showHidden, filter, sort]);

  // The list as last drawn, and where the person is in it. `load` reads it
  // when a listing lands — outside any render, when its own closure's
  // copies of these may be old (the person may have moved on since the
  // listing was asked for; a refresh to a remote computer takes seconds).
  const doing = useRef({ rows: visible, cursor, showHidden, filter, sort });
  doing.current = { rows: visible, cursor, showHidden, filter, sort };

  const chosen = useMemo(() => visible.filter((entry) => sel.has(entry.path)), [visible, sel]);

  const root = useMemo(
    () => roots?.find((r) => dir !== null && dir.toLowerCase().startsWith(r.path.toLowerCase())) ?? null,
    [roots, dir],
  );
  const atRoot = dir !== null && parentPath(dir) === null;

  const sortBy = (key: SortKey) =>
    setSort((current) =>
      current.key === key ? { key, down: !current.down } : { key, down: false },
    );

  const selectOnly = (index: number) => {
    const entry = visible[index];
    if (!entry) return;
    setSel(new Set([entry.path]));
    setCursor(index);
    anchorRef.current = index;
  };

  const onRowClick = (event: ReactMouseEvent<HTMLDivElement>, index: number) => {
    const entry = visible[index];
    if (!entry) return;
    if (event.shiftKey && anchorRef.current !== null) {
      const low = Math.min(anchorRef.current, index);
      const high = Math.max(anchorRef.current, index);
      setSel(new Set(visible.slice(low, high + 1).map((e) => e.path)));
      setCursor(index);
    } else if (event.ctrlKey || event.metaKey) {
      const next = new Set(sel);
      if (next.has(entry.path)) next.delete(entry.path);
      else next.add(entry.path);
      setSel(next);
      setCursor(index);
      anchorRef.current = index;
    } else {
      selectOnly(index);
    }
  };

  /** A folder opens; a file opens with the shell on this computer only —
   * on another computer it is said, not left as a silence. */
  const openEntry = (entry: CommanderEntry | undefined) => {
    if (!entry) return;
    if (entry.kind === "dir") {
      navigate(entry.path);
      return;
    }
    if (machine !== null) {
      setOpenError("This file is on another computer: it opens there. Copy it here to open it.");
      return;
    }
    setOpenError(null);
    api.commanderOpen(entry.path).catch((err) => setOpenError(readableError(err)));
  };

  const moveCursor = (delta: number) => {
    if (visible.length === 0) return;
    const next =
      cursor === null
        ? delta > 0
          ? 0
          : visible.length - 1
        : Math.min(Math.max(cursor + delta, 0), visible.length - 1);
    selectOnly(next);
  };

  const jumpCursor = (index: number) => {
    if (visible.length === 0) return;
    selectOnly(Math.min(Math.max(index, 0), visible.length - 1));
  };

  /** Insert: toggle the row at the cursor and step down. */
  const toggleAtCursor = () => {
    if (visible.length === 0) return;
    const at = cursor === null ? 0 : cursor;
    const entry = visible[at];
    if (entry) {
      const next = new Set(sel);
      if (next.has(entry.path)) next.delete(entry.path);
      else next.add(entry.path);
      setSel(next);
    }
    const nextCursor = Math.min(at + 1, visible.length - 1);
    setCursor(nextCursor);
    anchorRef.current = nextCursor;
  };

  const typeSearch = (ch: string) => {
    typeBuf.current += ch.toLowerCase();
    if (typeTimer.current !== null) clearTimeout(typeTimer.current);
    typeTimer.current = window.setTimeout(() => {
      typeBuf.current = "";
    }, 1500);
    const start = cursor === null ? 0 : cursor + 1;
    for (let i = 0; i < visible.length; i += 1) {
      const at = (start + i) % visible.length;
      if (visible[at].name.toLowerCase().startsWith(typeBuf.current)) {
        selectOnly(at);
        return;
      }
    }
  };

  const onKeyDown = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (renaming) return; // the rename input answers for itself
    if (event.key === "ArrowDown") {
      event.preventDefault();
      moveCursor(1);
    } else if (event.key === "ArrowUp") {
      event.preventDefault();
      moveCursor(-1);
    } else if (event.key === "Home") {
      event.preventDefault();
      jumpCursor(0);
    } else if (event.key === "End") {
      event.preventDefault();
      jumpCursor(visible.length - 1);
    } else if (event.key === "Insert") {
      event.preventDefault();
      toggleAtCursor();
    } else if (event.key === "Enter") {
      event.preventDefault();
      openEntry(cursor !== null ? visible[cursor] : undefined);
    } else if (event.key === "Backspace") {
      event.preventDefault();
      up();
    } else if ((event.ctrlKey || event.metaKey) && event.key.toLowerCase() === "a") {
      event.preventDefault();
      setSel(new Set(visible.map((e) => e.path)));
    } else if (event.key === "Escape") {
      event.preventDefault();
      setSel(new Set());
      typeBuf.current = "";
    } else if (event.key.length === 1 && !event.ctrlKey && !event.metaKey && !event.altKey) {
      typeSearch(event.key);
    }
  };

  const submitRename = () => {
    const held = renaming;
    if (!held) return;
    setRenaming(null);
    const name = held.name.trim();
    if (name === "" || name === baseName(held.path)) return;
    api
      .commanderRename(held.path, name, machine ?? undefined)
      .then(() => {
        // The folder shown NOW, not the one at submit time: a rename that
        // answered after the person navigated away must not pull the pane
        // back (found in review — the late reload was winning over the
        // navigation).
        const now = shownDir.current;
        if (now) load(now);
      })
      .catch((err) => setListError(readableError(err)));
  };

  /** The pane's own retry: the roots again, and this folder again. */
  const retry = () => {
    setRootsError(null);
    setListError(null);
    api
      .commanderRoots(machine ?? undefined)
      .then((rs) => {
        setRoots(rs);
        if (rs.length === 0) setListError("There is no location to list here.");
      })
      .catch((err) => setRootsError(readableError(err)));
    if (dir) load(dir);
  };

  useImperativeHandle(ref, () => ({
    machine,
    path: () => dir,
    selectedPaths: () => chosen.map((entry) => entry.path),
    refresh: () => {
      if (dir) load(dir);
    },
    beginRename: () => {
      if (renaming || chosen.length !== 1) return false;
      setRenaming({ path: chosen[0].path, name: chosen[0].name });
      return true;
    },
  }));

  const crumbs = useMemo(() => {
    if (!dir) return [];
    const parts = dir.split(/[\\/]/).filter((part) => part !== "");
    return parts.map((part, i) => ({
      name: part,
      path:
        i === 0 && part.endsWith(":")
          ? part + "\\"
          : parts.slice(0, i + 1).join("\\") + (i === parts.length - 1 && dir.endsWith("\\") ? "\\" : ""),
    }));
  }, [dir]);

  const sortMark = (key: SortKey): "ascending" | "descending" | undefined =>
    sort.key === key ? (sort.down ? "descending" : "ascending") : undefined;

  return (
    <div
      className={active ? "fpane active" : "fpane"}
      onPointerDown={onActivate}
      onFocusCapture={onActivate}
    >
      <div className="fpane-title">
        <span className="fpane-name">{label}</span>
        {peer ? (
          <span className={"chip " + peerChipClass(peer.state)} title={peer.detail ?? undefined}>
            <span className="chip-dot" aria-hidden="true" />
            {peerWord(peer.state)}
          </span>
        ) : null}
        {peer ? (
          <button type="button" className="ghost small" onClick={retry} title="Ask that machine again">
            Retry
          </button>
        ) : null}
      </div>

      <div className="fpane-toolbar">
        <select
          aria-label="Locations"
          value={root?.path ?? roots?.[0]?.path ?? ""}
          onChange={(event) => navigate(event.target.value)}
        >
          {(roots ?? []).map((r) => (
            <option key={r.path} value={r.path}>
              {r.label}
            </option>
          ))}
        </select>
        <button type="button" className="ghost icon-btn" aria-label="Back" onClick={back} disabled={hist.length === 0} title="Back">
          ←
        </button>
        <button type="button" className="ghost icon-btn" aria-label="Forward" onClick={forward} disabled={fut.length === 0} title="Forward">
          →
        </button>
        <button type="button" className="ghost icon-btn" aria-label="Up" onClick={up} disabled={atRoot} title="One folder up">
          ↑
        </button>
        <button type="button" className="ghost icon-btn" aria-label="Refresh" onClick={retry} title="List this folder again">
          <Icon name="refresh" />
        </button>
        <input
          className="fpane-path"
          aria-label="Path"
          value={pathDraft ?? dir ?? ""}
          onChange={(event) => setPathDraft(event.target.value)}
          onKeyDown={(event) => {
            if (event.key === "Enter") {
              event.preventDefault();
              navigate(pathDraft ?? "");
            }
          }}
          placeholder={dir === null ? "…" : undefined}
        />
        <input
          className="fpane-filter"
          aria-label="Name filter"
          placeholder="Filter"
          value={filter}
          onChange={(event) => setFilter(event.target.value)}
        />
        <label className="fpane-hidden">
          <input
            type="checkbox"
            checked={showHidden}
            onChange={(event) => setShowHidden(event.target.checked)}
          />
          Hidden files
        </label>
      </div>

      <div className="fpane-crumbs" aria-label="Path parts">
        {crumbs.map((crumb, i) => (
          <span key={crumb.path} className="fpane-crumbrun">
            {i > 0 ? <span className="fpane-sep">\</span> : null}
            <button type="button" onClick={() => navigate(crumb.path)} title={shownName(crumb.path)}>
              {shownName(crumb.name)}
            </button>
          </span>
        ))}
      </div>

      <div className="fpane-head">
        <button type="button" onClick={() => sortBy("name")} aria-sort={sortMark("name")}>
          Name {sort.key === "name" ? (sort.down ? "↓" : "↑") : ""}
        </button>
        <button type="button" onClick={() => sortBy("size")} aria-sort={sortMark("size")}>
          Size {sort.key === "size" ? (sort.down ? "↓" : "↑") : ""}
        </button>
        <button
          type="button"
          className="fpane-col-mod"
          onClick={() => sortBy("modified")}
          aria-sort={sortMark("modified")}
        >
          Modified {sort.key === "modified" ? (sort.down ? "↓" : "↑") : ""}
        </button>
      </div>

      <div className="fpane-listwrap">
        {!atRoot && dir ? (
          <button type="button" className="fpane-uprow" onClick={up} title="One folder up">
            ..
          </button>
        ) : null}
        <div
          className="fpane-list"
          role="listbox"
          aria-label={"Files — " + label}
          tabIndex={0}
          onKeyDown={onKeyDown}
          onContextMenu={(event) => {
            event.preventDefault();
            onContext(event.clientX, event.clientY);
          }}
        >
          {visible.map((entry, index) => (
            <div
              key={entry.path}
              role="option"
              aria-selected={sel.has(entry.path)}
              className={
                "fpane-row" +
                (cursor === index ? " cursor" : "") +
                (entry.hidden || entry.system ? " dim" : "")
              }
              onClick={(event) => onRowClick(event, index)}
              onDoubleClick={() => openEntry(entry)}
            >
              <span className="fpane-name-cell">
                {renaming?.path === entry.path ? (
                  <input
                    className="rename-input"
                    aria-label="New name"
                    value={renaming.name}
                    autoFocus
                    onChange={(event) =>
                      setRenaming({ path: renaming.path, name: event.target.value })
                    }
                    onKeyDown={(event) => {
                      event.stopPropagation();
                      if (event.key === "Enter") {
                        event.preventDefault();
                        submitRename();
                      } else if (event.key === "Escape") {
                        event.preventDefault();
                        setRenaming(null);
                      }
                    }}
                    onBlur={() => setRenaming(null)}
                  />
                ) : (
                  // Drawn as text, so shown as it is read (`shownName`); the
                  // box above holds the real characters, to save unchanged.
                  shownName(entry.name)
                )}
              </span>
              <span className="fpane-cell-size">
                {entry.kind === "dir" ? "" : formatBytes(entry.sizeBytes)}
              </span>
              <span className="fpane-cell-mod">{formatMs(entry.modifiedMs)}</span>
            </div>
          ))}
        </div>
      </div>

      {loading ? (
        <p className="fpane-note" role="status">
          Listing…
        </p>
      ) : null}
      {listError ? (
        <p className="form-error" role="alert">
          {shownName(listError)}
        </p>
      ) : null}
      {openError ? (
        <p className="form-error" role="alert">
          {shownName(openError)}
        </p>
      ) : null}
      {rootsError ? (
        <p className="form-error" role="alert">
          {shownName(rootsError)}{" "}
          <button type="button" className="ghost small" onClick={retry}>
            Retry
          </button>
        </p>
      ) : null}
      {!loading && !listError && !rootsError && visible.length === 0 ? (
        <p className="fpane-note">{filter.trim() === "" ? "This folder is empty" : "No matches"}</p>
      ) : null}
      {listing?.truncated ? <p className="fpane-note">This folder has more items than one listing shows; the rest are not listed.</p> : null}

      <p className="fpane-status">
        {chosen.length} selected
        {root && root.freeBytes !== null && root.totalBytes !== null
          ? " · " + formatBytes(root.freeBytes) + " free of " + formatBytes(root.totalBytes)
          : ""}
      </p>
    </div>
  );
}
