/** The Commander surface (ADR-025): two file panes side by side, the
 * function keys between them — F5 copy and F6 move FROM the active pane TO
 * the other, F7 new folder, F8 to the Recycle Bin, F2 rename — the
 * transfers panel, and the dialogs the verbs need. On the local tab both
 * panes are this computer; on a machine tab the right pane is that machine
 * (`machine` = its key). Copy and move are jobs: the window starts one and
 * mirrors it from the commander://jobs push — nothing here tracks bytes.
 * Nothing overwrites silently: a `waiting` job opens the conflict dialog.
 *
 * When a job's doneFiles moves, the pane showing its destination is
 * refreshed (debounced half a second — a job ticks several times a
 * second; the pane keeps what the person is doing in that folder across
 * it). The destination is what the job itself says (`dstDir`,
 * `dstMachine`), so a job taken up again after a restart refreshes too. */
import { useEffect, useMemo, useRef, useState, type KeyboardEvent as ReactKeyboardEvent } from "react";
import { api } from "../ipc";
import { FilePane, type FilePaneHandle } from "./FilePane";
import {
  baseName,
  formatBytes,
  formatMs,
  formatRate,
  joinPath,
  jobStateWord,
  machineWord,
  readableError,
  shownName,
} from "./commanderFormat";
import type {
  CommanderConflict,
  CommanderJob,
  CommanderPeer,
  CommanderTrashPlan,
} from "../types";

export interface CommanderProps {
  /** The right pane's machine — null on the local tab (both panes here). */
  machine: string | null;
  /** The right pane's title (this computer's name, or the machine's). */
  label: string;
  /** The left pane's title: this machine, as the account names it. */
  localLabel: string;
  /** A machine key as words for the transfer lines ("This computer" / the
   * account's name for it). */
  nameOf: (key: string) => string;
  /** The pushes, from the App-level hook (ADR-025). */
  jobs: CommanderJob[];
  peers: CommanderPeer[];
}

type Side = "left" | "right";
const OTHER: Record<Side, Side> = { left: "right", right: "left" };

/** States a job is out of — the terminal ones (Remove, Clear finished). */
const TERMINAL: CommanderJob["state"][] = ["done", "failed", "cancelled"];
/** States while the job is working or waiting to. */
const ACTIVE: CommanderJob["state"][] = ["queued", "connecting", "scanning", "transferring", "verifying"];

/** What is to go to the Recycle Bin, and the pane it was asked of.
 * `plan` says what Windows would really do (null while it is being
 * asked, or when that computer's app is too old to say) — where a
 * drive's Recycle Bin is turned off, its items are deleted for good,
 * and the question says so before anything is asked of Windows. */
interface TrashAsk {
  paths: string[];
  machine: string | null;
  side: Side;
  plan: CommanderTrashPlan | null;
}

/** The delete question in true words (the owner, 2026-12-22: a computer
 * deletes anyway where a drive's Recycle Bin is off — and says so). */
const items = (n: number) => (n === 1 ? "1 item" : `${n} items`);

export const trashTitle = (ask: TrashAsk): string => {
  const destroy = ask.plan?.destroy ?? 0;
  const recycle = ask.plan?.recycle ?? ask.paths.length - destroy;
  if (destroy === 0) {
    return `Move ${items(ask.paths.length)} to the Recycle Bin?`;
  }
  if (recycle === 0) {
    return `Delete ${items(destroy)} for good?`;
  }
  return `Move ${items(recycle)} to the Recycle Bin and delete ${items(destroy)} for good?`;
};

export const trashBody = (ask: TrashAsk): string => {
  if ((ask.plan?.destroy ?? 0) > 0) {
    const which =
      ask.plan!.recycle > 0 ? ` for ${items(ask.plan!.destroy)} of them` : "";
    return (
      `${ask.machine === null ? "This" : "That"} computer's drive has its Recycle ` +
      `Bin turned off${which}, so they are deleted for good — nothing brings them back.`
    );
  }
  return ask.machine === null
    ? "They stay recoverable there."
    : "They go to that computer's Recycle Bin, and stay recoverable there.";
};

export const trashVerb = (ask: TrashAsk): string => {
  const destroy = ask.plan?.destroy ?? 0;
  const recycle = ask.plan?.recycle ?? ask.paths.length - destroy;
  if (destroy === 0) {
    return "Move to the Recycle Bin";
  }
  return recycle === 0 ? "Delete for good" : "Move and delete";
};

export function Commander({ machine, label, localLabel, nameOf, jobs, peers }: CommanderProps) {
  const [active, setActive] = useState<Side>("left");
  // The transfers panel starts folded on a small window (760×540 is the
  // least the window may be): the panes need the room more. Unfolding is
  // one press; the count on it says whether it is worth one.
  const [transfersOpen, setTransfersOpen] = useState(() => window.innerWidth > 900);
  const [actionError, setActionError] = useState<string | null>(null);
  // The right-click menu's place on the window.
  const [menu, setMenu] = useState<{ x: number; y: number } | null>(null);
  // The dialogs: a new folder goes in the active pane; the Recycle Bin
  // confirm holds the paths it was asked for.
  const [mkdirFor, setMkdirFor] = useState<Side | null>(null);
  const [trashAsk, setTrashAsk] = useState<TrashAsk | null>(null);
  // The job whose conflict question was put aside: it keeps waiting (its
  // row says so, and offers the question again).
  const [setAside, setSetAside] = useState<string | null>(null);

  const leftRef = useRef<FilePaneHandle>(null);
  const rightRef = useRef<FilePaneHandle>(null);
  const pane = (side: Side): FilePaneHandle | null => (side === "left" ? leftRef.current : rightRef.current);
  // Each job's doneFiles as last seen.
  const seenDone = useRef(new Map<string, number>());
  const refreshTimer = useRef<number | null>(null);
  const pendingSides = useRef(new Set<Side>());

  const peer = machine === null ? null : peers.find((p) => p.machine === machine) ?? null;

  // A `waiting` job is the one asking; its first conflict is the dialog.
  const conflictJob = useMemo(
    () => jobs.find((j) => j.state === "waiting" && j.conflicts.length > 0 && j.id !== setAside) ?? null,
    [jobs, setAside],
  );

  const run = (work: () => Promise<unknown>) => {
    setActionError(null);
    work().catch((err) => setActionError(readableError(err)));
  };

  /** F5/F6: from the active pane to the other. Nothing selected, or the
   * other pane on no folder yet, is no verb at all. */
  const doTransfer = (kind: "copy" | "move") => {
    const src = pane(active);
    const dst = pane(OTHER[active]);
    if (!src || !dst) return;
    const srcPaths = src.selectedPaths();
    const dstDir = dst.path();
    if (srcPaths.length === 0 || dstDir === null) return;
    const args = {
      srcMachine: src.machine ?? undefined,
      srcPaths,
      dstMachine: dst.machine ?? undefined,
      dstDir,
    };
    run(() => (kind === "copy" ? api.commanderCopy(args) : api.commanderMove(args)));
  };

  const startTrash = () => {
    const src = pane(active);
    const paths = src?.selectedPaths() ?? [];
    if (paths.length === 0) return;
    const machine = src?.machine ?? null;
    run(() =>
      api
        .commanderTrashPlan(paths, machine ?? undefined)
        // A computer whose app is too old to say gets the old question;
        // its app refuses a delete Windows would not recycle.
        .catch(() => null)
        .then((plan) => setTrashAsk({ paths, machine, side: active, plan })),
    );
  };

  const doTrash = (ask: TrashAsk) => {
    setTrashAsk(null);
    const side = ask.side;
    run(() =>
      api.commanderTrash(ask.paths, ask.machine ?? undefined).then((answer) => {
        const notes: string[] = [];
        if (answer.failed.length > 0) {
          notes.push(
            "Not deleted: " +
              answer.failed.slice(0, 3).join(", ") +
              (answer.failed.length > 3 ? "…" : ""),
          );
        }
        // The question already said "deleted for good" where the plan
        // did — this line is only for what Windows did beyond it (its
        // Bin turned off or full when it was asked to recycle).
        const beyond = answer.destroyed - (ask.plan?.destroy ?? 0);
        if (beyond > 0) {
          notes.push(
            beyond === 1
              ? "Windows deleted 1 item for good instead of recycling it (that drive's Recycle Bin is turned off, or had no room)"
              : `Windows deleted ${beyond} items for good instead of recycling them (that drive's Recycle Bin is turned off, or had no room)`,
          );
        }
        if (notes.length > 0) {
          setActionError(shownName(notes.join(" — ")));
        }
        pane(side)?.refresh();
      }),
    );
  };

  const doMkdir = (side: Side, name: string) => {
    setMkdirFor(null);
    const pane0 = pane(side);
    const dir = pane0?.path();
    const clean = name.trim();
    if (!pane0 || dir === null || dir === undefined || clean === "") return;
    run(() =>
      api.commanderMkdir(joinPath(dir, clean), pane0.machine ?? undefined).then(() => pane0.refresh()),
    );
  };

  const copyPath = () => {
    const paths = pane(active)?.selectedPaths() ?? [];
    if (paths.length !== 1) return;
    // No clipboard in jsdom/tests — a path that cannot be copied is not an
    // error the person needs to hear about.
    void navigator.clipboard?.writeText(paths[0]).catch(() => {});
  };

  // The function keys, when the Commander is where the keys land. A dialog
  // or the menu being open leaves the keys alone (Esc answers those).
  const onKey = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    if (mkdirFor !== null || trashAsk !== null || conflictJob !== null || menu !== null) return;
    if (event.key === "F5") {
      event.preventDefault();
      doTransfer("copy");
    } else if (event.key === "F6") {
      event.preventDefault();
      doTransfer("move");
    } else if (event.key === "F7") {
      event.preventDefault();
      if (pane(active)?.path() !== null && pane(active) !== null) setMkdirFor(active);
    } else if (event.key === "F8") {
      event.preventDefault();
      startTrash();
    } else if (event.key === "F2") {
      event.preventDefault();
      pane(active)?.beginRename();
    }
  };

  // ADR-025: a job's doneFiles moving means bytes landed in its
  // destination — refresh a pane that is showing that folder, at most
  // every half a second.
  useEffect(() => {
    const live = new Set(jobs.map((j) => j.id));
    for (const id of [...seenDone.current.keys()]) {
      if (!live.has(id)) seenDone.current.delete(id);
    }
    for (const job of jobs) {
      if (job.state === "waiting") continue;
      const seen = seenDone.current.get(job.id);
      seenDone.current.set(job.id, job.doneFiles);
      if (seen === undefined || seen === job.doneFiles) continue;
      for (const side of ["left", "right"] as const) {
        const held = pane(side);
        if (!held) continue;
        if (held.machine === job.dstMachine && held.path() === job.dstDir) {
          pendingSides.current.add(side);
        }
        // A move also empties the folder it came from (found in review:
        // the source pane kept rows that were gone until it was refreshed
        // by hand).
        if (job.kind === "move" && job.items.length > 0) {
          const first = job.items[0];
          const cut = first.length - baseName(first).length - 1;
          const from = cut > 0 ? first.slice(0, cut) : null;
          if (from !== null && held.machine === job.srcMachine && held.path() === from) {
            pendingSides.current.add(side);
          }
        }
      }
    }
    if (pendingSides.current.size > 0 && refreshTimer.current === null) {
      refreshTimer.current = window.setTimeout(() => {
        refreshTimer.current = null;
        for (const side of pendingSides.current) pane(side)?.refresh();
        pendingSides.current.clear();
      }, 500);
    }
  }, [jobs]);

  useEffect(
    () => () => {
      if (refreshTimer.current !== null) clearTimeout(refreshTimer.current);
    },
    [],
  );

  const finished = jobs.some((j) => TERMINAL.includes(j.state));

  const clearFinished = () => {
    const ids = jobs.filter((j) => TERMINAL.includes(j.state)).map((j) => j.id);
    run(() => Promise.all(ids.map((id) => api.commanderJobAction(id, "remove"))));
  };

  return (
    <div className="commander" onKeyDown={onKey}>
      {actionError ? (
        // One line for a verb that did not start (the contract: the text
        // is fit to show); the next verb clears it. A name inside it is
        // drawn with its bidi control characters replaced, like everywhere
        // else a name is shown.
        <p className="form-error commander-error" role="alert">
          {shownName(actionError)}
        </p>
      ) : null}

      <div className="commander-panes">
        <FilePane
          ref={leftRef}
          machine={null}
          label={localLabel}
          active={active === "left"}
          onActivate={() => setActive("left")}
          onContext={(x, y) => {
            setActive("left");
            setMenu({ x, y });
          }}
          peer={null}
        />
        <FilePane
          ref={rightRef}
          machine={machine}
          label={label}
          active={active === "right"}
          onActivate={() => setActive("right")}
          onContext={(x, y) => {
            setActive("right");
            setMenu({ x, y });
          }}
          peer={peer}
        />
      </div>

      {transfersOpen ? (
        <div className="commander-transfers">
          {jobs.length === 0 ? (
            <p className="fpane-note">No transfers.</p>
          ) : (
            <ul className="transfer-list">
              {jobs.map((job) => (
                <TransferRow
                  key={job.id}
                  job={job}
                  nameOf={nameOf}
                  aside={job.id === setAside}
                  onDecide={() => setSetAside((current) => (current === job.id ? null : current))}
                  onAction={(action) =>
                    run(() => api.commanderJobAction(job.id, action))
                  }
                />
              ))}
            </ul>
          )}
          {finished ? (
            <div className="row transfer-clear">
              <button type="button" className="ghost small" onClick={clearFinished}>
                Clear finished
              </button>
            </div>
          ) : null}
        </div>
      ) : null}

      <div className="commander-fkeys">
        <button type="button" onClick={() => doTransfer("copy")} title="Copy the selection to the other pane">
          F5 Copy {active === "left" ? "→" : "←"}
        </button>
        <button type="button" onClick={() => doTransfer("move")} title="Move the selection to the other pane">
          F6 Move {active === "left" ? "→" : "←"}
        </button>
        <button type="button" onClick={() => setMkdirFor(active)} title="A new folder in the active pane">
          F7 New folder
        </button>
        <button type="button" onClick={startTrash} title="Move the selection to the Recycle Bin">
          F8 Recycle
        </button>
        <button
          type="button"
          onClick={() => pane(active)?.beginRename()}
          title="Rename the one selected item"
        >
          F2 Rename
        </button>
        <span className="fkeys-spring" aria-hidden="true" />
        <button
          type="button"
          onClick={() => setActive((current) => OTHER[current])}
          title="Make the other pane the active one"
        >
          Swap sides
        </button>
        <button
          type="button"
          aria-expanded={transfersOpen}
          onClick={() => setTransfersOpen((open) => !open)}
          title="Show or hide the transfers"
        >
          Transfers ({jobs.length})
        </button>
      </div>

      {menu ? (
        <>
          <div className="commander-ctx-backdrop" onClick={() => setMenu(null)} />
          <div className="menu-dropdown commander-ctx" role="menu" aria-label="File actions" style={{ left: menu.x, top: menu.y }}>
            {(
              [
                ["Copy to the other pane (F5)", () => doTransfer("copy")],
                ["Move to the other pane (F6)", () => doTransfer("move")],
                ["New folder (F7)", () => setMkdirFor(active)],
                ["To the Recycle Bin (F8)", () => startTrash()],
                ["Rename (F2)", () => pane(active)?.beginRename()],
                ["Copy path", () => copyPath()],
              ] as Array<[string, () => void]>
            ).map(([text, act]) => (
              <button
                key={text}
                type="button"
                role="menuitem"
                onClick={() => {
                  setMenu(null);
                  act();
                }}
              >
                {text}
              </button>
            ))}
          </div>
        </>
      ) : null}

      {mkdirFor !== null ? (
        <MkdirDialog
          onCancel={() => setMkdirFor(null)}
          onCreate={(name) => doMkdir(mkdirFor, name)}
        />
      ) : null}

      {trashAsk !== null ? (
        <div className="modal-backdrop">
          <div
            className="modal commander-modal"
            role="dialog"
            aria-modal="true"
            aria-label={
              (trashAsk.plan?.destroy ?? 0) > 0 ? "Delete items" : "Move to the Recycle Bin"
            }
            onKeyDown={(event) => {
              if (event.key === "Escape") {
                event.preventDefault();
                event.stopPropagation();
                setTrashAsk(null);
              } else {
                trapTab(event);
              }
            }}
          >
            <header className="modal-head">
              <h2>{trashTitle(trashAsk)}</h2>
              <button
                type="button"
                className="ghost small"
                onClick={() => setTrashAsk(null)}
                aria-label="Cancel"
                autoFocus
              >
                Cancel
              </button>
            </header>
            <div className="commander-modal-body">
              <p className="muted">{trashBody(trashAsk)}</p>
              <div className="row">
                <button type="button" className="primary" onClick={() => doTrash(trashAsk)}>
                  {trashVerb(trashAsk)}
                </button>
                <button type="button" className="ghost" onClick={() => setTrashAsk(null)}>
                  Cancel
                </button>
              </div>
            </div>
          </div>
        </div>
      ) : null}

      {conflictJob !== null ? (
        <ConflictDialog
          job={conflictJob}
          nameOf={nameOf}
          onResolve={(resolution, applyToAll) =>
            run(() => api.commanderResolve(conflictJob.id, resolution, applyToAll))
          }
          onSetAside={() => setSetAside(conflictJob.id)}
          onCancelJob={() => run(() => api.commanderJobAction(conflictJob.id, "cancel"))}
        />
      ) : null}
    </div>
  );
}

/** Tab stays in the dialog (focus trapped); the dialogs call it. */
function trapTab(event: ReactKeyboardEvent) {
  if (event.key !== "Tab") return;
  const box = event.currentTarget;
  const focusable = Array.from(
    box.querySelectorAll<HTMLElement>("button, input, select, textarea, [tabindex]:not([tabindex='-1'])"),
  ).filter((el) => !el.hasAttribute("disabled"));
  if (focusable.length === 0) return;
  const first = focusable[0];
  const last = focusable[focusable.length - 1];
  const now = document.activeElement;
  if (event.shiftKey && (now === first || now === box)) {
    event.preventDefault();
    last.focus();
  } else if (!event.shiftKey && now === last) {
    event.preventDefault();
    first.focus();
  }
}

/** The new-folder dialog: one name, the active pane's folder. */
function MkdirDialog({ onCancel, onCreate }: { onCancel: () => void; onCreate: (name: string) => void }) {
  const [name, setName] = useState("");
  return (
    <div className="modal-backdrop">
      <div
        className="modal commander-modal"
        role="dialog"
        aria-modal="true"
        aria-label="New folder"
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onCancel();
          } else {
            trapTab(event);
          }
        }}
      >
        <header className="modal-head">
          <h2>New folder</h2>
          <button type="button" className="ghost small" onClick={onCancel} aria-label="Close">
            Close
          </button>
        </header>
        <div className="commander-modal-body">
          <label>
            Name
            <input
              value={name}
              onChange={(event) => setName(event.target.value)}
              placeholder="New folder"
              maxLength={255}
              autoFocus
            />
          </label>
          <div className="row">
            <button type="button" className="primary" onClick={() => onCreate(name)}>
              Create
            </button>
            <button type="button" className="ghost" onClick={onCancel}>
              Cancel
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

/** The conflict dialog (ADR-025): a `waiting` job, one name that exists on
 * the destination. Focus lands on "Keep both", the way that loses nothing;
 * Enter alone never overwrites. Focus trapped. Esc puts the question aside
 * — the job keeps waiting, and its row offers the question again. Only
 * "Cancel job" ends the transfer. */
function ConflictDialog({
  job,
  nameOf,
  onResolve,
  onSetAside,
  onCancelJob,
}: {
  job: CommanderJob;
  nameOf: (key: string) => string;
  onResolve: (resolution: string, applyToAll: boolean) => void;
  onSetAside: () => void;
  onCancelJob: () => void;
}) {
  const conflict: CommanderConflict = job.conflicts[0];
  const [applyToAll, setApplyToAll] = useState(false);
  // A double-click's second press lands on the NEXT question's dialog (the
  // job already waits on it by then, and this one re-mounts): a press in
  // the first moment after the dialog appears answers nothing.
  const born = useRef(Date.now());
  const decide = (resolution: string) => {
    if (Date.now() - born.current < 250) return;
    onResolve(resolution, applyToAll);
  };
  const destination = machineWord(job.dstMachine, nameOf);
  const shown = shownName(baseName(conflict.relPath));
  // The size of the file already at the destination — the one that would be
  // overwritten — when Rust learned it (`existingBytes`). Not known, or a
  // Rust before the field: no size is said of it. `sizeBytes` is the copy's.
  const there =
    conflict.existingBytes === undefined || conflict.existingBytes === null
      ? ""
      : formatBytes(conflict.existingBytes) + " · ";
  return (
    <div className="modal-backdrop">
      <div
        className="modal commander-modal"
        role="dialog"
        aria-modal="true"
        aria-label={"A file of that name is already there: " + shown}
        onKeyDown={(event) => {
          if (event.key === "Escape") {
            event.preventDefault();
            event.stopPropagation();
            onSetAside();
          } else {
            trapTab(event);
          }
        }}
      >
        <header className="modal-head">
          <h2>
            «{shown}» already exists on {destination}
          </h2>
        </header>
        <div className="commander-modal-body">
          <dl className="conflict-facts">
            <dt>The transfer's copy</dt>
            <dd>
              {formatBytes(conflict.sizeBytes)} · changed {formatMs(conflict.srcModifiedMs)}
            </dd>
            <dt>On {destination}</dt>
            <dd>
              {there}changed {formatMs(conflict.dstModifiedMs)}
            </dd>
          </dl>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={applyToAll}
              onChange={(event) => setApplyToAll(event.target.checked)}
            />
            <span className="check-text">Do this for all remaining items</span>
          </label>
          <div className="row">
            <button type="button" className="primary" autoFocus onClick={() => decide("keepBoth")}>
              Keep both
            </button>
            <button type="button" className="danger" onClick={() => decide("overwrite")}>
              Overwrite
            </button>
            <button type="button" onClick={() => decide("skip")}>
              Skip
            </button>
            <button type="button" className="ghost" onClick={onSetAside}>
              Decide later
            </button>
            <button type="button" className="ghost" onClick={onCancelJob}>
              Cancel job
            </button>
          </div>
        </div>
      </div>
    </div>
  );
}

/** One row of the transfers panel: what moves, where from and to, how far
 * it has gone, and the verbs the state allows. */
function TransferRow({
  job,
  nameOf,
  aside,
  onDecide,
  onAction,
}: {
  job: CommanderJob;
  nameOf: (key: string) => string;
  /** Its question was put aside: the row offers it again. */
  aside: boolean;
  onDecide: () => void;
  onAction: (action: "pause" | "resume" | "cancel" | "retry" | "remove") => void;
}) {
  const percent = job.totalBytes > 0 ? Math.round((job.doneBytes / job.totalBytes) * 100) : 0;
  const rate = formatRate(job.rateBytesPerSec);
  const parts = [
    job.doneFiles + "/" + job.totalFiles + " files",
    formatBytes(job.doneBytes) + " of " + formatBytes(job.totalBytes),
  ];
  if (rate !== "") parts.push(rate);
  if (job.current !== null && job.current !== "") parts.push(shownName(job.current));
  const from = machineWord(job.srcMachine, nameOf);
  const to = machineWord(job.dstMachine, nameOf);
  const waiting = job.state === "connecting" || job.state === "queued";
  return (
    <li className="transfer-row">
      <div className="transfer-head">
        <strong>{job.kind === "copy" ? "Copy" : "Move"}</strong>
        <span className="transfer-ways">
          {from} → {to}
        </span>
        {/* ADR-027: which way a copy goes — direct, or through the relay.
         * Plain and lowercase; a local-side copy says nothing. */}
        {job.via !== null ? <span className="transfer-via">{job.via}</span> : null}
        <span className={"transfer-state st-" + job.state}>{jobStateWord(job.state)}</span>
      </div>
      <div className="update-progress-line">
        <span className="muted small">{percent}%</span>
        <div
          className="xfer-bar"
          role="progressbar"
          aria-valuenow={percent}
          aria-valuemin={0}
          aria-valuemax={100}
          aria-label={(job.kind === "copy" ? "Copy" : "Move") + " from " + from + " to " + to}
        >
          <div className="xfer-fill" style={{ width: percent + "%" }} />
        </div>
      </div>
      <p className="transfer-line">{parts.join(" · ")}</p>
      {job.error ? (
        waiting ? (
          // Why it waits is a state, not a fault.
          <p className="transfer-waiting">{shownName(job.error)}</p>
        ) : (
          <p className="form-error" role="alert">
            {shownName(job.error)}
          </p>
        )
      ) : null}
      <div className="row transfer-actions">
        {ACTIVE.includes(job.state) ? (
          <button type="button" className="ghost small" onClick={() => onAction("pause")}>
            Pause
          </button>
        ) : null}
        {job.state === "paused" ? (
          <button type="button" className="ghost small" onClick={() => onAction("resume")}>
            Resume
          </button>
        ) : null}
        {job.state === "waiting" && aside ? (
          // Its question was put aside: here it is again.
          <button type="button" className="ghost small" onClick={onDecide}>
            Decide
          </button>
        ) : null}
        {[...ACTIVE, "waiting", "paused"].includes(job.state) ? (
          <button type="button" className="ghost small" onClick={() => onAction("cancel")}>
            Cancel
          </button>
        ) : null}
        {job.state === "failed" || job.state === "cancelled" ? (
          <button type="button" className="ghost small" onClick={() => onAction("retry")}>
            Retry
          </button>
        ) : null}
        {TERMINAL.includes(job.state) ? (
          <button type="button" className="ghost small" onClick={() => onAction("remove")}>
            Remove
          </button>
        ) : null}
      </div>
    </li>
  );
}
