/** Config modal (0.8.0 GUI restructure): everything configurable, one
 *  place, opened from the Config menu. ADR-020 kept two sections — the
 *  settings form (SettingsPanel) and the account section (ADR-013); the
 *  trusted machines section went with the pairing list. 2026-12-20, the
 *  owner: the Advanced category held one item ("this is ridiculous") —
 *  the account block now sits under Settings in this one dialog, and the
 *  dashboard button went with "Open website" (both opened the browser via
 *  window.open, which opens nothing inside the app's WebView). Esc and
 *  the backdrop close it. */
import { useEffect, useRef } from "react";
import { SettingsPanel } from "./SettingsPanel";
import { swarmStatusLine } from "../state/swarm";
import type { Settings, SwarmState } from "../types";

export interface ConfigDialogProps {
  open: boolean;
  settings: Settings | null;
  onSaveSettings: (patch: Settings) => Promise<Settings | null>;
  version: string | null;
  /** ADR-013 / ADR-019: account membership state + the sign-out verb. */
  swarm: SwarmState | null;
  onSignOut: () => void;
  onClose: () => void;
}

export function ConfigDialog({
  open,
  settings,
  onSaveSettings,
  version,
  swarm,
  onSignOut,
  onClose,
}: ConfigDialogProps) {
  const dialogRef = useRef<HTMLDivElement | null>(null);
  const closeRef = useRef<HTMLButtonElement | null>(null);

  useEffect(() => {
    if (!open) return;
    const onKey = (event: KeyboardEvent) => {
      if (event.key === "Escape") onClose();
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, [open, onClose]);

  useEffect(() => {
    if (open) {
      // Put focus inside the dialog (keyboard users start at Close).
      closeRef.current?.focus();
    }
  }, [open]);

  if (!open) return null;

  return (
    <div className="modal-backdrop" onClick={onClose}>
      <div
        className="modal config-modal"
        role="dialog"
        aria-modal="true"
        aria-label="Configuration"
        ref={dialogRef}
        onClick={(event) => event.stopPropagation()}
      >
        <header className="modal-head">
          <h2>Configuration</h2>
          <button
            type="button"
            className="ghost small"
            onClick={onClose}
            aria-label="Close"
            ref={closeRef}
          >
            Close
          </button>
        </header>
        <div className="config-body">
          <section>
            {/* Opened from the menu = explicit intent; no double
             * disclosure inside the modal. */}
            <SettingsPanel
              settings={settings}
              onSave={onSaveSettings}
              version={version}
              initiallyOpen
            />
          </section>
          <section>
            <SwarmSection state={swarm} onSignOut={onSignOut} />
          </section>
        </div>
      </div>
    </div>
  );
}

/** Account membership (ADR-013 / ADR-019): the status line and the
 * sign-out verb, in Settings since 2026-12-20 (the one-item Advanced
 * category folded in). Sign out ends the account on this computer (the
 * window returns to the sign-in card) and asks the tracker to revoke the
 * binding; if that request is lost, the website's own account page is the
 * fallback. The pairing-code join and the identity reset are no longer
 * offered here: joining is the sign-in card's job. */
export function SwarmSection({
  state,
  onSignOut,
}: {
  state: SwarmState | null;
  onSignOut: () => void;
}) {
  const joined = state?.status === "joined" ? state : null;
  return (
    <div className="settings-section">
      <h3>Account</h3>
      <p className="muted">{swarmStatusLine(state)}</p>
      {joined ? (
        <button
          type="button"
          className="danger"
          onClick={onSignOut}
          title="Signs this computer out of the account and forgets the machines paired through it"
        >
          Sign out
        </button>
      ) : null}
    </div>
  );
}
