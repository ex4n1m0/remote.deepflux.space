/** Component tests (jsdom + testing-library). No Tauri imports here —
 * components receive data via props and report via callbacks. ADR-020:
 * the session card, the diagnostics overlay and the trusted-machines
 * section went with the remote-control engine — with them the one piece
 * that read the bridge, so the ipc module is not mocked here any more. */
import { afterEach, describe, expect, it, vi } from "vitest";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { ErrorBanner } from "../components/Common";
import { SettingsPanel } from "../components/SettingsPanel";
import type { Settings } from "../types";

afterEach(cleanup);

describe("ErrorBanner", () => {
  it("shows the direct-connection hint when present", () => {
    const onDismiss = vi.fn();
    render(
      <ErrorBanner
        message="The direct connection failed or dropped."
        hint="This build supports direct connections only (no relay)."
        onDismiss={onDismiss}
      />,
    );
    expect(screen.getByRole("alert")).toBeTruthy();
    expect(screen.getByText(/direct connections only/)).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Dismiss error" }));
    expect(onDismiss).toHaveBeenCalledTimes(1);
  });

  it("defaults to a neutral title for non-connection errors", () => {
    render(<ErrorBanner message="favorite rename failed" hint={null} onDismiss={() => {}} />);
    expect(screen.getByRole("alert").textContent).toContain("Something went wrong");
    expect(screen.queryByText("Connection problem")).toBeNull();
  });
});

describe("SettingsPanel", () => {
  // `host_sharing` and the two hidden task switches carry off-default
  // values here on purpose: the form must send every hidden field back as
  // it found it, so a form that forced its own would fail the round trip.
  const settings: Settings = {
    device_id: "0011223344556677",
    device_name: "Office",
    launch_at_login: false,
    host_sharing: false,
    agent_admin: true,
    allow_remote_agent_instructions: false,
    room_agent_instructions: true,
    auto_update: true,
  };
  const open = async () => {
    const onSave = vi.fn(async (_patch: Settings): Promise<Settings | null> => null);
    render(<SettingsPanel settings={settings} onSave={onSave} version={null} />);
    fireEvent.click(screen.getByRole("button", { name: "Open" }));
    return onSave;
  };

  it("shows the app version label (collapsed and open) when provided", () => {
    const { rerender } = render(
      <SettingsPanel settings={settings} onSave={vi.fn(async () => null)} version="0.4.4" />,
    );
    expect(screen.getByText(/App version:/).textContent).toContain("0.4.4");
    fireEvent.click(screen.getByRole("button", { name: "Open" }));
    rerender(
      <SettingsPanel settings={settings} onSave={vi.fn(async () => null)} version="0.4.4" />,
    );
    expect(screen.getByText(/App version:/).textContent).toContain("0.4.4");
  });

  it("hides the version label when the version is unavailable (tests/jsdom)", () => {
    render(<SettingsPanel settings={settings} onSave={vi.fn(async () => null)} version={null} />);
    expect(screen.queryByText(/App version:/)).toBeNull();
  });

  it("carries only the live settings — no signaling URL, quality, viewer scale, share switch or task switches (ADR-020)", () => {
    render(<SettingsPanel settings={settings} onSave={vi.fn(async () => null)} version={null} initiallyOpen />);
    expect(screen.getByLabelText(/This machine's display name/)).toBeTruthy();
    // The agent downloads from whatever site the person asks for (2026-12-20):
    // there is no site list to keep.
    expect(screen.queryByLabelText("Agent download sites")).toBeNull();
    // The viewer's and the connection service's controls are gone.
    expect(screen.queryByLabelText(/Signaling service URL/)).toBeNull();
    expect(screen.queryByLabelText(/Signaling service:/)).toBeNull();
    expect(screen.queryByLabelText(/Default quality/)).toBeNull();
    expect(screen.queryByLabelText(/Default viewer scale/)).toBeNull();
    // No screen is shared any more, so the switch is not shown…
    expect(screen.queryByLabelText(/Let family/)).toBeNull();
  // …and the receiver-side task switches are the hidden safety (ADR-020):
  // the sender-side "Agent Listens" switch that stood for it in the rail
  // went in 0.21.0 (the owner), and nothing replaced it here.
    expect(screen.queryByLabelText(/Take tasks from the other machines/)).toBeNull();
    expect(screen.queryByLabelText(/Also take tasks left in this machine's inbox/)).toBeNull();
    // …and nothing is left to choose from a list.
    expect(document.querySelector("select")).toBeNull();
  });

  it("a save sends the whole settings object back — every hidden field rides along untouched (ADR-020)", async () => {
    const onSave = await open();
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    const saved = onSave.mock.calls[0]![0];
    // The fields the form does not show are still the ones it was given.
    expect(saved.host_sharing).toBe(false);
    expect(saved.room_agent_instructions).toBe(true);
    expect(saved.allow_remote_agent_instructions).toBe(false);
    // The settings Rust does not have are not sent.
    expect(saved).not.toHaveProperty("signaling_base_url");
    expect(saved).not.toHaveProperty("default_quality");
    expect(saved).not.toHaveProperty("default_viewer_scale");
    expect(saved).not.toHaveProperty("agent_download_domains");
    // Everything else is the form's.
    expect(saved).toMatchObject({ device_id: "0011223344556677", device_name: "Office" });
  });

  it("a new settings object seeds the form again — a name changed meanwhile is shown, not typed over (2026-12-20)", async () => {
    const onSave = vi.fn(async (_patch: Settings): Promise<Settings | null> => null);
    const { rerender } = render(
      <SettingsPanel settings={settings} onSave={onSave} version={null} initiallyOpen />,
    );
    const field = () => screen.getByLabelText(/This machine's display name/) as HTMLInputElement;
    expect(field().value).toBe("Office");
    // The dialog opens on settings read again: another object, another name
    // (the agent's settings_set may have changed it since the first read).
    rerender(
      <SettingsPanel
        settings={{ ...settings, device_name: "Studio PC" }}
        onSave={onSave}
        version={null}
        initiallyOpen
      />,
    );
    expect(field().value).toBe("Studio PC");
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    expect(onSave.mock.calls[0]![0].device_name).toBe("Studio PC");
  });

  it("the Commander's file-service switch is `file_service`: off as Rust sent it seeds the box unchecked; on, or absent, checked (2026-12-21)", () => {
    const onSave = vi.fn(async (_patch: Settings): Promise<Settings | null> => null);
    // The field is snake_case like the rest of the settings (Rust's serde
    // names). Under its old camelCase name Rust never sent it and never
    // read it: the box always seeded as checked, and could not turn the
    // service off.
    const { rerender } = render(
      <SettingsPanel settings={{ ...settings, file_service: false }} onSave={onSave} version={null} initiallyOpen />,
    );
    const box = () => screen.getByRole("checkbox", { name: /File access from other computers/ }) as HTMLInputElement;
    expect(box().checked).toBe(false);
    rerender(<SettingsPanel settings={{ ...settings, file_service: true }} onSave={onSave} version={null} initiallyOpen />);
    expect(box().checked).toBe(true);
    // A settings object from a Rust before the field: the switch's default is on.
    rerender(<SettingsPanel settings={{ ...settings }} onSave={onSave} version={null} initiallyOpen />);
    expect(box().checked).toBe(true);
  });

  it("unchecking the file-service switch and saving sends `file_service: false` — under no other name", async () => {
    const onSave = vi.fn(async (_patch: Settings): Promise<Settings | null> => null);
    render(<SettingsPanel settings={settings} onSave={onSave} version={null} initiallyOpen />);
    fireEvent.click(screen.getByRole("checkbox", { name: /File access from other computers/ }));
    fireEvent.click(screen.getByRole("button", { name: "Save settings" }));
    await waitFor(() => expect(onSave).toHaveBeenCalledTimes(1));
    const saved = onSave.mock.calls[0]![0];
    expect(saved.file_service).toBe(false);
    // The camelCase key Rust's SettingsPatch ignores.
    expect(saved).not.toHaveProperty("fileService");
  });
});
