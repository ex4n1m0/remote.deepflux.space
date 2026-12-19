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
  const [domains, setDomains] = useState("");
  const [saving, setSaving] = useState(false);
  const [loadedFor, setLoadedFor] = useState<string | null>(null);

  if (settings && loadedFor !== settings.device_id) {
    setLoadedFor(settings.device_id);
    setName(settings.device_name);
    setLaunchAtLogin(settings.launch_at_login);
    setAgentAdmin(settings.agent_admin);
    setAutoUpdate(settings.auto_update);
    setDomains((settings.agent_download_domains ?? []).join(", "));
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
              agent_download_domains: domains
                .split(",")
                .map((d) => d.trim().toLowerCase())
                .filter((d) => d.length > 0),
            });
            setSaving(false);
          }}
        >
          <label>
            This machine's display name
            <input value={name} onChange={(event) => setName(event.target.value)} placeholder="Office PC" maxLength={64} />
            <span className="hint">the name the others in this account see for this machine — e.g. "Mom's laptop"</span>
          </label>
          <label>
            Assistant download sites
            <input
              value={domains}
              onChange={(event) => setDomains(event.target.value)}
              placeholder="example.com, cdn.example.com"
              spellCheck={false}
              autoComplete="off"
            />
          </label>
          <p className="muted">
            Sites the assistant may download from without asking. The first
            download from any other site asks you once (Allow once / Always
            allow / Deny).
          </p>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={launchAtLogin}
              onChange={(event) => setLaunchAtLogin(event.target.checked)}
            />
            Launch at Windows login (stay reachable in the tray)
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={agentAdmin}
              onChange={(event) => setAgentAdmin(event.target.checked)}
            />
            Run with administrator rights — the assistant can manage
            anything on this computer (shell, files, programs). Takes
            effect the next time Deeparzak starts; Windows may ask once.
          </label>
          <label className="settings-check">
            <input
              type="checkbox"
              checked={autoUpdate}
              onChange={(event) => setAutoUpdate(event.target.checked)}
            />
            Check for updates automatically (Help menu works either way;
            installing is always your press)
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
