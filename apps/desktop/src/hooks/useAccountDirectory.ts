/** Account directory hook (ADR-013 P2): pulls `account_directory_machines`,
 * refreshes on the `app://account-directory` push (the swarm heartbeat
 * thread's 60 s tracker poll — 0.22.0; thirty seconds before). Pull is
 * authoritative, push is convenience.
 * Empty until the machine joins an account — and so is the rail.
 *
 * 2026-12-27 (the website client): the account's browsers beside the
 * machines — `account_directory_browsers` pulled at mount, replaced by the
 * `app://account-browsers` push. A list of their own, read and heard on
 * their own: a browser is a private-chat partner, never a machine. */

import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { api, ACCOUNT_BROWSERS_EVENT, ACCOUNT_DIRECTORY_EVENT } from "../ipc";
import type { AccountBrowser, AccountMachine } from "../types";

export interface AccountDirectoryBinding {
  machines: AccountMachine[];
  /** 2026-12-27: the account's browsers — the owner's tabs on the website.
   * Empty until the first read lands (and so is nothing to pick). */
  browsers: AccountBrowser[];
  loaded: boolean;
}

export function useAccountDirectory(): AccountDirectoryBinding {
  const [machines, setMachines] = useState<AccountMachine[]>([]);
  const [browsers, setBrowsers] = useState<AccountBrowser[]>([]);
  const [loaded, setLoaded] = useState(false);

  useEffect(() => {
    let unlistenMachines: (() => void) | null = null;
    let unlistenBrowsers: (() => void) | null = null;
    void (async () => {
      // The ear first, then the pull (0.22.0, a review's finding): a push
      // that lands between the two was missed, and the list stood as the
      // pull read it until the next one — up to a minute.
      try {
        unlistenMachines = await listen<AccountMachine[]>(ACCOUNT_DIRECTORY_EVENT, (event) => {
          setMachines(event.payload);
          setLoaded(true);
        });
      } catch {
        /* jsdom/tests: no Tauri bridge — the pull below still runs where it can */
      }
      try {
        setMachines(await api.accountDirectoryMachines());
        setLoaded(true);
      } catch {
        /* jsdom/tests: no Tauri bridge — the poller push still feeds us */
      }
      // The browsers, after the machines: their pull and their ear are each
      // their own, so where there is no bridge (jsdom/tests) the machines'
      // path runs exactly as it did.
      try {
        unlistenBrowsers = await listen<AccountBrowser[]>(ACCOUNT_BROWSERS_EVENT, (event) => {
          setBrowsers(event.payload);
        });
      } catch {
        /* jsdom/tests: no Tauri bridge — the pull below still runs where it can */
      }
      try {
        setBrowsers(await api.accountDirectoryBrowsers());
      } catch {
        /* jsdom/tests: no Tauri bridge — the poller push still feeds us */
      }
    })();
    return () => {
      unlistenMachines?.();
      unlistenBrowsers?.();
    };
  }, []);

  return { machines, browsers, loaded };
}
