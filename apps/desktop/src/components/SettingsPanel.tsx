/** This machine's local settings: the live settings form of the Config
 * modal. ADR-020: the viewer/quality/scale settings and the signaling URL
 * are gone — there is no screen and no connection service — and so are the
 * host-sharing switch and the two receiver-side task switches (the
 * room-tasks one stays as the ADR's hidden safety); every hidden field
 * stays in the settings object the form sends back, untouched, because
 * Rust still has it. */
import { useState } from "react";
import { Section } from "./Common";
import type { Settings } from "../types";

export function SettingsPanel({
  settings,
  onSave,
  version,
  initiallyOpen = false,
}: {
  settings: Settings | null;
  onSave: (patch: Settings) => Promise<Settings | null>;
  /** Shell version (from tauri.conf via getVersion); null in tests/jsdom. */
  version?: string | null;
  /** Inside the Config modal the user already chose this section — skip
   * the extra Open disclosure. */
  initiallyOpen?: boolean;
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const [name, setName] = useState("");
  const [launchAtLogin, setLaunchAtLogin] = useState(false);
  const [agentAdmin, setAgentAdmin] = useState(true);
  const [autoUpdate, setAutoUpdate] = useState(true);
  // ADR-025: the Commander's file service. The field may be absent in a
  // settings object from before it existed — absent means on (the ADR's
  // default: the account is the trust).
  const [fileService, setFileService] = useState(true);
  const [saving, setSaving] = useState(false);
  // The settings object the form was seeded from. Each NEW one seeds it
  // again — the first, the one a save returns, the one read when the dialog
  // opens — and nothing seeds it while the person is typing.
  const [seededFrom, setSeededFrom] = useState<Settings | null>(null);

  if (settings && seededFrom !== settings) {
    setSeededFrom(settings);
    setName(settings.device_name);
    setLaunchAtLogin(settings.launch_at_login);
    setAgentAdmin(settings.agent_admin);
    setAutoUpdate(settings.auto_update);
    setFileService(settings.file_service ?? true);
  }

  return (
    <Section
      title="Settings"
      actions={
        <button type="button" className="ghost" onClick={() => setOpen((v) => !v)} aria-expanded={open}>
          {open ? "Close" : "Open"}
        </button>
      }
    >
      {!open ? (
        version ? (
          <p className="muted">
            App version: <code className="code">{version}</code>
          </p>
        ) : null
      ) : (
        <form
          className="settings-form"
          onSubmit={async (event) => {
            event.preventDefault();
            if (!settings) {
              return;
            }
            setSaving(true);
            await onSave({
              ...settings,
              device_name: name,
              launch_at_login: launchAtLogin,
              agent_admin: agentAdmin,
              auto_update: autoUpdate,
              file_service: fileService,
            });
            setSaving(false);
          }}
        >
          <label>
            This machine's display name
            <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Office PC" maxLength={64} />
            <span className="hint">the name the others in this account see for this machine — e.g. "Mom's laptop"</span>
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={launchAtLogin}
              onChange={(event) => setLaunchAtLogin(event.target.checked)}
            />
            <span className="check-text">Launch at Windows login (stay reachable in the tray)</span>
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={agentAdmin}
              onChange={(event) => setAgentAdmin(event.target.checked)}
            />
            <span className="check-text">
              Run with administrator rights — the agent can manage
              anything on this computer (shell, files, programs). Takes
              effect the next time Deeparzak starts; Windows may ask once.
            </span>
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={autoUpdate}
              onChange={(event) => setAutoUpdate(event.target.checked)}
            />
            <span className="check-text">
              Check for updates automatically (Help menu works either way;
              installing is always your press)
            </span>
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={fileService}
              onChange={(event) => setFileService(event.target.checked)}
            />
            <span className="check-text">
              File access from other computers
              <span className="hint">
                Other computers signed in to this account can browse and change
                files here with the Commander.
              </span>
            </span>
          </label>
          <button type="submit" disabled={saving}>
            {saving ? "Saving…" : "Save settings"}
          </button>
          {version ? (
            <p className="muted">
              App version: <code className="code">{version}</code>
            </p>
          ) : null}
        </form>
      )}
    </Section>
  );
}
