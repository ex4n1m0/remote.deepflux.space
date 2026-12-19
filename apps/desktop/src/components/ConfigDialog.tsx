/** Config modal (0.8.0 GUI restructure): everything configurable, one
 * place, opened from the Config menu. Reuses the existing sections
 * (SettingsPanel, TrustedMachinesSection); ADR-013 adds the account
 * section. ADR-020: the Assistant section is gone — the one model key and
 * the model are the account server's and never reach the app, so there is
 * nothing for a user to configure here. Esc and the backdrop close it. */
import { useEffect, useRef } from "react";
import { SettingsPanel } from "./IdentityCard";
import { TrustedMachinesSection } from "./TrustedMachines";
import { SWARM_DASHBOARD_URL, swarmStatusLine } from "../state/swarm";
import type { Settings, SwarmState } from "../types";

export type ConfigSection = "settings" | "trusted" | "swarm";

export interface ConfigDialogProps {
  open: boolean;
  section: ConfigSection;
  settings: Settings | null;
  onSaveSettings: (patch: Settings) => Promise<Settings | null>;
  version: string | null;
  onRevokedTrusted: () => void;
  /** ADR-013 / ADR-019: account membership state + the sign-out verb. */
  swarm: SwarmState | null;
  onSignOut: () => void;
  onClose: () => void;
}

const SECTION_IDS: Array<{ id: ConfigSection; label: string }> = [
  { id: "settings", label: "Settings" },
  { id: "trusted", label: "Trusted machines" },
  { id: "swarm", label: "Advanced" },
];

export function ConfigDialog({
  open,
  section,
  settings,
  onSaveSettings,
  version,
  onRevokedTrusted,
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
      // Land on the section the menu item named (headings carry ids), and
      // put focus inside the dialog (keyboard users start at Close).
      closeRef.current?.focus();
      dialogRef.current
        ?.querySelector(`#${sectionAnchor(section)}`)
        ?.scrollIntoView({ block: "start" });
    }
  }, [open, section]);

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
        <nav className="config-nav" aria-label="Sections">
          {SECTION_IDS.map((entry) => (
            <button
              key={entry.id}
              type="button"
              className={entry.id === section ? "config-nav-active" : "ghost small"}
              onClick={() =>
                dialogRef.current
                  ?.querySelector(`#${sectionAnchor(entry.id)}`)
                  ?.scrollIntoView({ block: "start", behavior: "smooth" })
              }
            >
              {entry.label}
            </button>
          ))}
        </nav>
        <div className="config-body">
          <section id={sectionAnchor("settings")}>
            {/* Opened from the menu = explicit intent; no double
             * disclosure inside the modal. */}
            <SettingsPanel
              settings={settings}
              onSave={onSaveSettings}
              version={version}
              initiallyOpen
            />
          </section>
          <section id={sectionAnchor("trusted")}>
            <TrustedMachinesSection onRevoked={onRevokedTrusted} />
          </section>
          <section id={sectionAnchor("swarm")}>
            <SwarmSection state={swarm} onSignOut={onSignOut} />
          </section>
        </div>
      </div>
    </div>
  );
}

function sectionAnchor(section: ConfigSection): string {
  return `config-section-${section}`;
}

/** Account membership (ADR-013 / ADR-019): the status line, the sign-out
 * verb, and the dashboard link. Sign out ends the account on this computer
 * (the window returns to the sign-in card) and asks the tracker to revoke
 * the binding; if that request is lost, the dashboard's revoke is the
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
      <h3>Advanced</h3>
      <p className="muted">{swarmStatusLine(state)}</p>
      <div className="row">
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
        <button
          type="button"
          className="ghost"
          onClick={() => void openDashboard()}
          title="Open the website's account page in your browser"
        >
          Open the dashboard
        </button>
      </div>
    </div>
  );
}

async function openDashboard(): Promise<void> {
  // MenuBar precedent: no opener plugin — the site opens in the default
  // browser via target=_blank.
  window.open(SWARM_DASHBOARD_URL, "_blank", "noopener");
}
