/** The Commander's pushes (ADR-025): the jobs snapshot (`commander://jobs`,
 * a few times a second at most), the sealed channel's per-machine state
 * (`commander://peer`) and the remote-active sign (`commander://remote-active`).
 * The sign shows on the Arzak page too, so the hook is the App's — mounted
 * whenever the sign-in gate is open, whichever view is up. In jsdom/tests
 * there is no bridge: the pulls reject and the state stays empty. */
import { useEffect, useRef, useState } from "react";
import { api, COMMANDER_EVENT } from "../ipc";
import type { CommanderJob, CommanderPeer } from "../types";

export interface RemoteActive {
  active: boolean;
  from: string;
}

export interface CommanderBinding {
  jobs: CommanderJob[];
  /** The last word about each machine's channel (upserted by the push). */
  peers: CommanderPeer[];
  remoteActive: RemoteActive;
}

export function useCommander(): CommanderBinding {
  const [jobs, setJobs] = useState<CommanderJob[]>([]);
  const [peers, setPeers] = useState<CommanderPeer[]>([]);
  const [remoteActive, setRemoteActive] = useState<RemoteActive>({ active: false, from: "" });
  const pullPeersAt = useRef<number | null>(null);

  useEffect(() => {
    const stop: Array<() => void> = [];
    void (async () => {
      // Pull is authoritative (the window may have missed pushes), the
      // event is convenience — the account directory's rule.
      try {
        setJobs(await api.commanderJobs());
      } catch {
        /* jsdom/tests: no bridge */
      }
      try {
        setPeers(await api.commanderPeers());
      } catch {
        /* same */
      }
      try {
        const { listen } = await import("@tauri-apps/api/event");
        stop.push(
          await listen<CommanderJob[]>(COMMANDER_EVENT.jobs, (event) => setJobs(event.payload)),
        );
        stop.push(
          await listen<CommanderPeer>(COMMANDER_EVENT.peer, () => {
            // Pull instead of applying the payload: the pull also derives
            // what a push cannot say (a machine on the account, seen
            // recently, but not on the relay — an app from before the
            // Commander), and it is authoritative anyway. Debounced, so a
            // run of states is one pull.
            if (pullPeersAt.current !== null) clearTimeout(pullPeersAt.current);
            pullPeersAt.current = window.setTimeout(() => {
              pullPeersAt.current = null;
              void (async () => {
                try {
                  setPeers(await api.commanderPeers());
                } catch {
                  /* jsdom/tests */
                }
              })();
            }, 150);
          }),
        );
        stop.push(
          await listen<RemoteActive>(COMMANDER_EVENT.remoteActive, (event) =>
            setRemoteActive(event.payload),
          ),
        );
      } catch {
        /* jsdom/tests: no bridge — the pulls above already ran where they could */
      }
    })();
    return () => {
      for (const off of stop) off();
      if (pullPeersAt.current !== null) clearTimeout(pullPeersAt.current);
    };
  }, []);

  return { jobs, peers, remoteActive };
}
