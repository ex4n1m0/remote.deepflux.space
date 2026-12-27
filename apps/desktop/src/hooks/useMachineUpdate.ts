/** ADR-026: the Update press for one other machine of the account, and
 * what its page says of the order (`updateView`). The word itself arrives
 * with the machines list; until the list shows the order a press made, the
 * press says so itself. Nothing is kept past the machine the page shows:
 * another machine picked, and the last press is not theirs. */
import { useCallback, useEffect, useRef, useState } from "react";
import { api } from "../ipc";
import { updateView, type UpdateView } from "../machineUpdate";
import type { MachineUpdateOrder } from "../types";

const NOTHING: UpdateView = { press: false, line: null, tone: null };

/** How long a press that was taken stands in for the list, whatever the
 * list says. The list refreshes every 60 s (0.22.0; thirty seconds
 * before), so the stand-in outlasts one whole refresh: past this, the
 * list's word is believed over the press. */
export const PRESS_STAND_IN_MS = 120_000;

export interface UpdatableMachine {
  installation_id: string;
  app_version: string | null;
  update_order: MachineUpdateOrder | null;
}

/** The press, right after the account server took it: an order with no word
 * yet, from this moment. */
const justOrdered = (nowMs: number): MachineUpdateOrder => ({
  ordered_at_ms: nowMs,
  ordered_by: "",
  version: null,
  taken_at_ms: null,
  state: null,
  note: null,
  reported_at_ms: null,
});

/** Whether the list shows the same order it showed before the press — by
 * the server's own stamp of it, never by this machine's clock (which may
 * run ahead of the server's, or behind). */
export function sameOrder(
  listed: MachineUpdateOrder | null,
  before: MachineUpdateOrder | null,
): boolean {
  if (listed === null || before === null) return listed === before;
  return listed.ordered_at_ms === before.ordered_at_ms;
}

export function useMachineUpdate(
  machine: UpdatableMachine | null,
): { view: UpdateView; order: () => void; error: string | null } {
  const installation = machine?.installation_id ?? null;
  const [now, setNow] = useState(Date.now());
  /** The machine whose press is on its way, if any. */
  const [orderingFor, setOrderingFor] = useState<string | null>(null);
  /** The press the account server took, waiting for the list to show the
   * order it made: which machine, and what the list showed of it before. */
  const [awaited, setAwaited] = useState<{
    installation: string;
    before: MachineUpdateOrder | null;
    at: number;
  } | null>(null);
  const [error, setError] = useState<{ installation: string; text: string } | null>(null);
  /** The machine the page shows right now — what an answer that lands
   * late is read against. */
  const picked = useRef(installation);

  // What the page says of an order depends on how long ago it stood: look
  // again while there is one, or a press waiting — and only then.
  const timeDependent = machine?.update_order != null || awaited != null;
  useEffect(() => {
    if (!timeDependent) return;
    const timer = setInterval(() => setNow(Date.now()), 10_000);
    return () => clearInterval(timer);
  }, [timeDependent]);
  useEffect(() => {
    picked.current = installation;
    setAwaited(null);
    setError(null);
  }, [installation]);

  const listedBefore = machine?.update_order ?? null;
  const order = useCallback(() => {
    const target = installation;
    if (target === null || orderingFor !== null) return;
    setOrderingFor(target);
    setError(null);
    api
      .accountOrderUpdate(target)
      .then(() => {
        if (picked.current !== target) return;
        setAwaited({ installation: target, before: listedBefore, at: Date.now() });
      })
      .catch((e: unknown) => {
        if (picked.current !== target) return;
        setError({ installation: target, text: e instanceof Error ? e.message : String(e) });
      })
      .finally(() => setOrderingFor(null));
  }, [installation, orderingFor, listedBefore]);

  if (machine === null) return { view: NOTHING, order, error: null };
  const shownError = error !== null && error.installation === installation ? error.text : null;
  if (orderingFor === installation) {
    return { view: { press: false, line: "Ordering…", tone: "info" }, order, error: shownError };
  }
  // The list's word wins — unless it still shows what it showed before the
  // press was taken: then the press stands in (for a minute at most).
  const listed = machine.update_order;
  const standingIn =
    awaited !== null &&
    awaited.installation === installation &&
    now - awaited.at < PRESS_STAND_IN_MS &&
    sameOrder(listed, awaited.before);
  return {
    view: updateView(standingIn ? justOrdered(awaited.at) : listed, machine.app_version, now),
    order,
    error: shownError,
  };
}
