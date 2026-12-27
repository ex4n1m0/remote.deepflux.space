/** 0.21.0 (the owner, 2026-12-26): remove a computer from the account's
 *  linked computers — the Remove press on that computer's page. "Once
 *  removed the computers, they can be added again as soon as the user logs
 *  in with the same user name and password." An OFFLINE computer goes at
 *  once. An ONLINE one is signed out by the removal, so the page asks
 *  first: one line, Remove or Keep. A refusal is the account server's own
 *  sentence, on that page, and the press is back.
 *
 *  On success the row leaves this window's list at once: its installation
 *  is held out of the rows here until the account's list agrees (the
 *  heartbeat's poll, every 60 s). ONE list that still names it is borne —
 *  the row does not pop back; a SECOND is believed, and the row returns
 *  (it signed in again inside the poll interval, or was never taken out);
 *  a list without it confirms the removal. Like the Update press beside it
 *  (useMachineUpdate): nothing is kept past the machine the page shows,
 *  and an answer that lands after another machine was picked is no other
 *  machine's. This computer's own box has no page, so it has no Remove. */
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../ipc";
import type { AccountMachine } from "../types";

export interface RemovableMachine {
  /** The account installation this machine is — what a removal names. */
  installation: string;
  online: boolean;
}

/** What the page says of the press: nothing; the one line (an online
 *  computer is asked first); the command on its way. */
export type RemoveAsk = "none" | "asking" | "removing";

export function useMachineRemove(
  machine: RemovableMachine | null,
  listed: readonly AccountMachine[],
): {
  ask: RemoveAsk;
  /** Why the account server refused — on the page of the machine that
   *  asked, nowhere else. */
  error: string | null;
  /** The installations taken out of the list until it agrees — each with
   *  0, or 1 once ONE list since the removal has named it still (below). */
  removed: ReadonlyMap<string, number>;
  /** The header's press: an offline computer goes at once; an online one
   *  is asked first. */
  remove: () => void;
  /** The one line's Remove. */
  confirm: () => void;
  /** The one line's Keep. */
  keep: () => void;
} {
  const installation = machine?.installation ?? null;
  const online = machine?.online ?? false;
  const [ask, setAsk] = useState<{ installation: string; state: "asking" | "removing" } | null>(null);
  const [error, setError] = useState<{ installation: string; text: string } | null>(null);
  const [removed, setRemoved] = useState<ReadonlyMap<string, number>>(() => new Map());
  /** The machine the page shows right now — what a late answer is read
   * against. */
  const picked = useRef(installation);

  useEffect(() => {
    picked.current = installation;
    setAsk(null);
    setError(null);
  }, [installation]);

  // The account's list is the truth, a moment behind: the poll can fetch
  // it before the server finished the removal. So ONE list that still
  // names the computer is borne — the row does not pop back — and a SECOND
  // is believed: the computer is back (it signed in again inside the poll
  // interval) or was never taken out, and either way it is listed again. A
  // list that no longer names it confirms the removal, and the hold-out is
  // let go with it.
  useEffect(() => {
    setRemoved((prev) => {
      let next: Map<string, number> | null = null;
      for (const [id, namedBy] of prev) {
        // Gone from the list: confirmed. Named still by a second list:
        // believed — it is back.
        if (namedBy >= 1 || !listed.some((m) => m.installation_id === id)) {
          (next ??= new Map(prev)).delete(id);
        } else {
          // Named still by the first list after the removal: borne.
          (next ??= new Map(prev)).set(id, 1);
        }
      }
      return next ?? prev;
    });
  }, [listed]);

  const take = useCallback((target: string) => {
    setAsk({ installation: target, state: "removing" });
    api
      .accountRemoveMachine(target)
      .then(() => {
        setRemoved((prev) => new Map(prev).set(target, 0));
        setAsk((current) => (current?.installation === target ? null : current));
      })
      .catch((e: unknown) => {
        setAsk((current) => (current?.installation === target ? null : current));
        if (picked.current !== target) return;
        setError({ installation: target, text: e instanceof Error ? e.message : String(e) });
      });
  }, []);

  const removing = ask !== null && ask.installation === installation && ask.state === "removing";
  const remove = useCallback(() => {
    const target = installation;
    if (target === null || removing) return;
    setError(null);
    // An online computer is signed out by the removal: one line asks first.
    if (online) {
      setAsk({ installation: target, state: "asking" });
      return;
    }
    take(target);
  }, [installation, online, removing, take]);
  const confirm = useCallback(() => {
    if (installation !== null) take(installation);
  }, [installation, take]);
  const keep = useCallback(() => setAsk(null), []);

  if (machine === null) return { ask: "none", error: null, removed, remove, confirm, keep };
  const shownAsk = ask !== null && ask.installation === installation ? ask.state : "none";
  const shownError = error !== null && error.installation === installation ? error.text : null;
  return { ask: shownAsk, error: shownError, removed, remove, confirm, keep };
}
