/**
 * useApp: what the window keeps for itself — identity and settings loading,
 * the command-error banner, and the one line Rust sends as a notice
 * (`engine://info`). ADR-020: the remote-control engine is gone, and with
 * it its reducer, its events and the 1 Hz status poll.
 */

import { useCallback, useEffect, useState } from "react";
import { EVENT, api } from "../ipc";
import type { Identity, InfoEvent, Settings } from "../types";

export interface AppBinding {
  identity: Identity | null;
  settings: Settings | null;
  saveSettings: (patch: Settings) => Promise<Settings | null>;
  /** Read identity and settings again (2026-12-20: as the Config dialog
   * opens — the agent may have changed a setting since the first read, and
   * the dialog's form is seeded from this copy). */
  reload: () => Promise<void>;
  commandError: string | null;
  clearCommandError: () => void;
  /** Run a command, surfacing its error string in the UI. */
  run: (fn: () => Promise<unknown>) => Promise<void>;
  /** The last notice Rust sent (`engine://info`): the app's info line, and
   * the way to clear it. */
  lastInfo: string | null;
  clearInfo: () => void;
}

export function useApp(): AppBinding {
  const [identity, setIdentity] = useState<Identity | null>(null);
  const [settings, setSettings] = useState<Settings | null>(null);
  const [commandError, setCommandError] = useState<string | null>(null);
  const [lastInfo, setLastInfo] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    (async () => {
      try {
        const [identity, settings] = await Promise.all([api.getIdentity(), api.getSettings()]);
        if (!cancelled) {
          setIdentity(identity);
          setSettings(settings);
        }
      } catch (err) {
        if (!cancelled) {
          setCommandError(String(err));
        }
      }
    })();
    return () => {
      cancelled = true;
    };
  }, []);

  const reload = useCallback(async () => {
    try {
      const [identity, settings] = await Promise.all([api.getIdentity(), api.getSettings()]);
      setIdentity(identity);
      setSettings(settings);
    } catch (err) {
      setCommandError(String(err));
    }
  }, []);

  const saveSettings = useCallback(async (patch: Settings) => {
    try {
      const next = await api.setSettings(patch);
      setSettings(next);
      return next;
    } catch (err) {
      setCommandError(String(err));
      return null;
    }
  }, []);

  const run = useCallback(async (fn: () => Promise<unknown>) => {
    try {
      await fn();
      setCommandError(null);
    } catch (err) {
      setCommandError(String(err));
    }
  }, []);

  // Stable, like a state setter: an effect that resets the app calls it.
  const clearInfo = useCallback(() => setLastInfo(null), []);

  // The notice line. A listener that settles after the app went away is
  // stopped at once; the unlisten is ref-stable.
  useEffect(() => {
    let cancelled = false;
    let stop: (() => void) | null = null;
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        const unlisten = await listen<InfoEvent>(EVENT.info, (event) => {
          setLastInfo(event.payload.message);
        });
        if (cancelled) {
          unlisten();
        } else {
          stop = unlisten;
        }
      } catch {
        /* jsdom/tests: no Tauri bridge — there is no notice to show */
      }
    })();
    return () => {
      cancelled = true;
      stop?.();
    };
  }, []);

  return {
    identity,
    settings,
    saveSettings,
    reload,
    commandError,
    clearCommandError: () => setCommandError(null),
    run,
    lastInfo,
    clearInfo,
  };
}
