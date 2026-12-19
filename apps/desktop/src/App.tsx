/** The shell: webview control surface only — video lives in the native
 * viewer window owned by the engine (invariant 1). Agent-first layout
 * (ADR-005), simplified 2026-10-26 per user feedback: ONE machine list
 * (rail, left) where every row is both a chat and a remote-control
 * target; the center column is the selected machine's page (header +
 * one Control action + conversation); a connect/session card pins above
 * it while in flight; the assistant panel stays on the right.
 *
 * 0.10.0 (ADR-009): no accounts, no onboarding gate — the machine's
 * display name is the only identity and it travels on the connect
 * request; the host's prompt shows it beside the device id. Everything
 * configurable lives in the top menu bar (File / Config / Help).
 *
 * 0.11.0 (ADR-010): the discovery list is back — machines running the
 * app appear in the rail on their own, merged one-row-per-machine with
 * the trusted list; pairing ("Always allow" once) stays the only trust.
 *
 * P2 (ADR-013): the discovery source is the ACCOUNT directory — the
 * website account's machines (account-proof connect, consent once per
 * installation). The sealed circle directory is retired from the rail;
 * sealed machine-chat and pairings stay.
 *
 * ADR-019: the window opens on the account sign-in card and nothing else
 * until the sign-in succeeds (`AccountGate`) — the machine joins the
 * account by itself. The pairing-code join modal is gone. Behind that gate
 * stands the room gate (`RoomGate`): the app opens only once a room word
 * is saved on this machine, and it opens on the room's conversation. */
import { useEffect, useRef, useState } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { useEngine } from "./hooks/useEngine";
import { useAssistant } from "./hooks/useAssistant";
import { useChat } from "./hooks/useChat";
import { useAccountDirectory } from "./hooks/useAccountDirectory";
import { useSwarm } from "./hooks/useSwarm";
import { useHumanRooms } from "./hooks/useHumanRooms";
import {
  MachinesRail,
  RemoveMachineButton,
  excludeSelfAccount,
  identityAfter,
  selectedRow,
  unifiedMachines,
} from "./components/MachinesRail";
import type { MachineIdentity } from "./components/MachinesRail";
import { HumanRoomConversation } from "./components/HumanRoomConversation";
import { HumanRoomJoinModal } from "./components/HumanRoomJoinModal";
import { ConsentDialog, TrustedConnectCard } from "./components/ConsentDialog";
import { MenuBar } from "./components/MenuBar";
import { ConfigDialog, type ConfigSection } from "./components/ConfigDialog";
import { AccountGate } from "./components/AccountGate";
import { RoomGate } from "./components/RoomGate";
import { AssistantPanel } from "./components/AssistantPanel";
import { AgentChat } from "./components/AgentChat";
import { machineTalk, TALK_WAITING } from "./components/machineTalk";
import { Conversation } from "./components/Conversation";
import { SessionCard } from "./components/ControllerPanel";
import { DiagnosticsOverlay } from "./components/DiagnosticsOverlay";
import { CopyButton, ErrorBanner } from "./components/Common";
import { Icon } from "./components/Icon";
import { UpdateBanner } from "./components/UpdateBanner";
import { useUpdate } from "./hooks/useUpdate";
import { api, normalizeCode } from "./ipc";
import { controllerView, disconnectCopy, engineErrorCopy, hostView } from "./state/mapping";
import { roomGate, signInGate } from "./state/swarm";
import mark from "./assets/mark.png";

export default function App() {
  const engine = useEngine();
  const [ui, uiDispatch] = engine.ui;
  const assistant = useAssistant();
  // ADR-013 P2: the account directory (the website account's machines) —
  // pulled at mount, pushed by the swarm heartbeat thread's 30 s poll.
  const accountDirectory = useAccountDirectory();
  // ADR-008 update flow: banner states + the user verbs. Declared with
  // the other hooks (never conditional); jsdom keeps state null.
  const update = useUpdate();
  // ADR-019: account membership state + the sign-in / sign-out verbs. The
  // state decides what the window shows — signed out, the sign-in card
  // replaces the app (the gate at the bottom of this component).
  const swarm = useSwarm();
  // ADR-013 D4/P3 human chat: the humans-only E2E room surface (a separate
  // user surface from the machine list — no agent tool reads/posts rooms).
  const humanRooms = useHumanRooms();
  // ADR-019: the room is the main view. `humanRoomOpen` is the choice to
  // show its conversation: it starts open, and every gate that closes the
  // app puts it back (the reset below), so the app opens ON the room each
  // time; Close and a rail pick turn it off until then.
  const [humanRoomOpen, setHumanRoomOpen] = useState(true);
  const [humanJoinOpen, setHumanJoinOpen] = useState(false);
  // The modal's join. A successful one opens the room's conversation and
  // closes the modal — the command's own promise says so, never "joined":
  // the modal may stand over a room already joined ("Change room word…"
  // moves the machine), and there it stays until the user submits or
  // cancels. A rejected join leaves it open with its error.
  const joinHumanRoom = async (word: string) => {
    await humanRooms.join(word);
    setHumanJoinOpen(false);
    setHumanRoomOpen(true);
  };
  // ADR-009: the trusted-host list (pairings) is the trust leg of the
  // machine list — pulled at mount, after consent decisions, and
  // whenever a pairing event lands (offer minted / acked / removed).
  const [pairings, setPairings] = useState<import("./types").PairingInfo[] | null>(null);
  const refreshMachines = async () => {
    try {
      setPairings(await api.pairingsList());
    } catch {
      /* engine-independent; the next event retries */
    }
  };
  const [showDiag, setShowDiag] = useState(false);
  // 0.8.0 GUI restructure: configuration lives in the Config modal behind
  // the top menu bar; About is its own small modal.
  const [configSection, setConfigSection] = useState<ConfigSection | null>(null);
  const [aboutOpen, setAboutOpen] = useState(false);
  // ADR-019 step 4: a machine is selected by its KEY — its connection
  // code, or the installation id of one that shares no screen.
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  // The machine the current connect/session belongs to — the session card
  // stays labeled with it even when the user browses another machine.
  const [sessionCode, setSessionCode] = useState<string | null>(null);
  const chat = useChat(selectedKey);
  useEffect(() => {
    void refreshMachines();
  }, []);
  // ADR-020 "Agent Listens": the account machines whose agent prompts to this
  // machine's assistant may reach (by installation id). Read once at start;
  // every toggle returns the list as it is then, so it is never out of step
  // with what the assistant will be allowed to do.
  const [listening, setListening] = useState<ReadonlySet<string>>(() => new Set());
  const [listenError, setListenError] = useState<string | null>(null);
  useEffect(() => {
    api
      .agentListenList()
      .then((ids) => setListening(new Set(ids)))
      .catch((e) => setListenError(e instanceof Error ? e.message : String(e)));
  }, []);
  const toggleListen = (key: string, on: boolean) => {
    setListenError(null);
    api
      .agentListenSet(key, on)
      .then((ids) => setListening(new Set(ids)))
      .catch((e) => setListenError(e instanceof Error ? e.message : String(e)));
  };
  useEffect(() => {
    // engine://pairing — a pairing was minted, acked, or removed; the
    // trusted-host list re-reads without a restart.
    const stops: Array<() => void> = [];
    void (async () => {
      try {
        const { listen } = await import("@tauri-apps/api/event");
        stops.push(await listen("engine://pairing", () => void refreshMachines()));
      } catch {
        /* jsdom/tests */
      }
    })();
    return () => {
      for (const stop of stops) stop();
    };
  }, []);

  // Shell version for the Settings label; tauri.conf is the single source
  // of truth. jsdom/tests have no Tauri bridge — stays null there.
  const [appVersion, setAppVersion] = useState<string | null>(null);
  useEffect(() => {
    getVersion()
      .then((v) => setAppVersion(v))
      .catch(() => setAppVersion(null));
  }, []);

  // Ctrl+Shift+D toggles the diagnostics overlay (keyboard accessibility).
  useEffect(() => {
    const onKey = (event: KeyboardEvent) => {
      if (event.ctrlKey && event.shiftKey && event.key.toLowerCase() === "d") {
        event.preventDefault();
        setShowDiag((v) => !v);
      }
    };
    window.addEventListener("keydown", onKey);
    return () => window.removeEventListener("keydown", onKey);
  }, []);

  const host = hostView(ui.hostState);
  const controller = controllerView(ui.controllerState);
  const endCopy = ui.lastEnd ? disconnectCopy(ui.lastEnd.code, ui.lastEnd.cause) : null;
  const errCopy = ui.lastError ? engineErrorCopy(ui.lastError) : null;
  // ADR-008: installing restarts the app — the install button disables
  // while any session machinery is live (connected, consent prompt, or
  // handshake), matching the Rust-side refusal set.
  const quietRoleStates: ReadonlySet<string> = new Set([
    "Idle",
    "Registering",
    "Online",
    "Disconnected",
  ]);
  const updateSessionLive =
    !quietRoleStates.has(ui.hostState) || !quietRoleStates.has(ui.controllerState);
  // The up-to-date answer to an explicit check self-dismisses (it rides
  // on the updater's status, so the timer only arms on the transition —
  // poll re-renders don't restart it; the CircleNoticeToast lesson).
  useEffect(() => {
    if (update.state?.status !== "none") return;
    const timer = setTimeout(() => update.dismiss(), 8_000);
    return () => clearTimeout(timer);
  }, [update.state?.status]);

  // Machine list + selection. This machine's own account row never
  // becomes a connectable contact — the pinned "This machine" card
  // already represents self. One row per machine: the merge is keyed by
  // device code (a paired machine never duplicates its account row), and —
  // ADR-019 step 4 — a machine of this room that shares no screen is one
  // row too, under its installation id.
  const accountRows = accountDirectory.loaded
    ? excludeSelfAccount(
        accountDirectory.machines,
        swarm.state?.status === "joined" ? swarm.state.installation_id : null,
      )
    : null;
  const machines = unifiedMachines(
    pairings ?? [],
    ui.peerOnline,
    selectedKey,
    accountRows,
  );
  // ADR-019 step 4 (a review finding): a machine's key changes when it
  // starts or stops sharing its screen — its page stays open on the same
  // machine (`selectedRow`). What it was is kept beside the key.
  const selectedWas = useRef<MachineIdentity | null>(null);
  const selected = selectedRow(machines, selectedKey, selectedWas.current);
  useEffect(() => {
    if (!selected) return;
    selectedWas.current = identityAfter(selected, selectedWas.current);
    if (selected.key !== selectedKey) setSelectedKey(selected.key);
  });
  // Landing with machines but no selection: open the first one — the
  // center column should never be an empty "pick something" screen when
  // there is an obvious page to show.
  useEffect(() => {
    if (selectedKey === null && machines.length > 0) {
      setSelectedKey(machines[0].key);
    }
  });

  const ensureEngine = async (): Promise<boolean> => {
    if (ui.engineStarted) {
      return true;
    }
    try {
      await api.engineStart();
      return true;
    } catch (err) {
      engine.clearCommandError();
      engine.run(async () => {
        throw err;
      });
      return false;
    }
  };

  // One-step remote control: the ONLY connect path (rail Control button,
  // machine-page Control button, add-machine "Save & control" — all end
  // up here). Starts the engine if needed and asks to control; the
  // engine brings the controller role online itself when it isn't yet
  // (always-ready, 0.6.3) — there is no enable step anywhere. The
  // connect request carries this machine's display name (ADR-009).
  const controlMachine = async (code: string, agent = false) => {
    const normalized = normalizeCode(code);
    setSelectedKey(normalized);
    setSessionCode(normalized);
    if (await ensureEngine()) {
      await engine.run(() => api.connect(normalized, agent));
    }
  };

  // Forget a trusted machine: the pairing (established or pending) goes,
  // so its next connect asks for approval again (ADR-009 — this list is
  // the machine list; there is no separate saved entry anymore).
  const removeMachine = async (code: string) => {
    await engine.run(() => api.pairingRemove(code));
    await refreshMachines();
    setSelectedKey((current) => (current === code ? null : current));
  };

  const sharing = ui.hostState !== "Idle" && ui.hostState !== "Registering";
  // The session card pins while a connect is in flight or a session is
  // live; afterwards its label is not needed (the end banner names it).
  const sessionRow = sessionCode ? machines.find((m) => m.code === sessionCode) ?? null : null;
  // Live session with the SELECTED machine (either verb): the agent chat
  // box is up, and Control turns into "Show screen" while the viewer is
  // suppressed (agent session without the visual attached).
  const connectedToSelected =
    ui.controllerState === "Connected" &&
    sessionCode !== null &&
    sessionCode === selected?.code;
  // ADR-019 step 3: what the selected machine's page carries. A machine of
  // this room answers its agent box with no screen session — a direct
  // message over the room's chat — once this machine's room chat is up.
  // (Step 4: one that shares no screen has no session, and no Control.)
  const selectedCode = selected?.code ?? null;
  // The code its pairing is kept under (to forget it by) — a machine that
  // stopped sharing its screen is paired still.
  const pairedCode = selected?.pairingCode ?? null;
  const sessionWithSelected =
    selectedCode !== null &&
    ((ui.controllerState === "Connected" && sessionCode === selectedCode) ||
      (ui.hostState === "Connected" && ui.sessionPeer === selectedCode));
  const roomChatUp =
    !!humanRooms.state?.joined &&
    !!humanRooms.state.room &&
    (humanRooms.state.status === "hosting" || humanRooms.state.status === "connected");
  const talk = selected
    ? machineTalk({
        inRoom: selected.inRoom,
        sessionLive: sessionWithSelected,
        roomChatUp,
      })
    : null;

  const share = async () => {
    if (await ensureEngine()) {
      await engine.run(() => api.hostStart());
    }
  };

  // ADR-019 gates: nothing can be used before the sign-in, and nothing
  // before a room word is saved on this machine. Signed out, the sign-in
  // card replaces the app; with no room word, the room card does; while a
  // state is unknown under the bridge its card says "Checking…". The hooks
  // above stay mounted, so their mirrors are current when the app opens.
  const bridgePresent = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
  const gate = signInGate(swarm.state, bridgePresent);
  const roomGateState = roomGate(humanRooms.state, bridgePresent);
  const appOpen = gate === "open" && roomGateState === "open";
  // The gates replace the whole app: overlays that were open when they
  // closed must not come back with the next sign-in — and the app opens on
  // the room again.
  useEffect(() => {
    if (appOpen) return;
    setConfigSection(null);
    setAboutOpen(false);
    setHumanJoinOpen(false);
    setHumanRoomOpen(true);
    setShowDiag(false);
  }, [appOpen]);
  if (gate !== "open") {
    return <AccountGate state={swarm.state} onSignIn={swarm.signIn} onSignUp={swarm.signUp} />;
  }
  if (roomGateState !== "open") {
    return <RoomGate state={humanRooms.state} onJoin={humanRooms.join} />;
  }
  // The room view needs a room: with no room state at all (no bridge —
  // jsdom/tests, a plain browser) the machine page shows, as before.
  const roomViewOpen = humanRoomOpen && humanRooms.state?.room_set === true;

  return (
    <div className="app agent-first">
      <header className="app-head">
        <MenuBar
          version={appVersion}
          onOpenConfig={(section) => setConfigSection(section)}
          onAbout={() => setAboutOpen(true)}
          onDiagnostics={() => setShowDiag((v) => !v)}
          onCheckForUpdates={() => update.check()}
          onQuit={() => void api.quitApp()}
        />
        <div className="brand">
          <img className="brand-mark" src={mark} alt="" width="28" height="28" />
          <h1>DeepFlux</h1>
          {/* Build label (0.5.3): visible version so family support never
              guesses — includes the family-build marker when applicable. */}
          {appVersion ? (
            <span className="brand-version" title="App version">
              v{appVersion}
            </span>
          ) : null}
        </div>
      </header>

      {engine.commandError ? (
        <ErrorBanner
          message={engine.commandError}
          hint={null}
          onDismiss={engine.clearCommandError}
        />
      ) : null}
      {ui.lastError && errCopy ? (
        <ErrorBanner
          title={errCopy.title}
          message={errCopy.message}
          hint={errCopy.hint}
          onDismiss={() => uiDispatch({ type: "clear-error" })}
        />
      ) : null}
      {listenError ? (
        // ADR-020: a switch that did not turn is said, never silent.
        <ErrorBanner
          title="Agent listens"
          message={listenError}
          hint="Try again — the machine has to be in this account's list."
          onDismiss={() => setListenError(null)}
        />
      ) : null}
      {ui.lastInfo ? <p className="info-line">{ui.lastInfo}</p> : null}


      {/* ADR-008 update flow: available / downloading / ready / installing
       * / error, plus the quiet "checking" and up-to-date answers to an
       * explicit Check (Help). Idle renders nothing; the up-to-date line
       * self-dismissed via the effect below. */}
      {update.state ? (
        <UpdateBanner
          state={update.state}
          sessionLive={updateSessionLive}
          onUpdate={update.download}
          onInstall={update.install}
          onRetry={() =>
            update.state?.stage === "check" ? update.check() : update.download()
          }
          onDismiss={update.dismiss}
        />
      ) : null}

      <main className="workspace">
        <MachinesRail
          machines={machines}
          thisCode={engine.identity?.connection_code ?? "…"}
          thisName={engine.identity?.device_name ?? null}
          hostState={ui.hostState}
          sharing={sharing}
          humanRoom={humanRooms.state}
          humanRoomActive={roomViewOpen}
          onJoinHumanRoom={() => setHumanJoinOpen(true)}
          onOpenHumanRoom={() => setHumanRoomOpen(true)}
          onPick={(key) => {
            setSelectedKey(key);
            setHumanRoomOpen(false);
          }}
          onConnect={(code, agent) => void controlMachine(code, agent)}
          onShare={() => void share()}
          onStopShare={() => engine.run(() => api.hostStop())}
          listening={listening}
          onToggleListen={toggleListen}
        />

        <section className="center" aria-label="Selected machine">
          {/* Host-side consent prompt: the one modal-ish interruption.
           * ADR-006: paired-and-PROVEN reconnects render a passive status
           * card (the app layer already auto-accepted); everything else
           * gets the one-request dialog with the explicit remember verb. */}
          {host.can.accept && ui.consent ? (
            ui.consent.pairing_proof_ok ? (
              <TrustedConnectCard consent={ui.consent} />
            ) : (
              <ConsentDialog
                consent={ui.consent}
                onAccept={(remember) =>
                  engine.run(() => api.consentAccept(remember)).then(() => void refreshMachines())
                }
                onReject={() => engine.run(() => api.consentReject())}
              />
            )
          ) : null}

          {/* Controller session card: pinned while asking/connecting/
           * controlling, whatever machine is selected below it. */}
          {controller.view === "connecting" || controller.view === "session" ? (
            <SessionCard
              controllerState={ui.controllerState}
              machineName={sessionRow?.name ?? null}
              monitors={ui.peerMonitors}
              activeMonitor={ui.activeMonitor}
              quality={ui.quality}
              scale={
                (ui.viewer.scale as "fit" | "one_to_one") ??
                (engine.settings?.default_viewer_scale as "fit" | "one_to_one") ??
                "fit"
              }
              viewerCreated={ui.viewer.created}
              viewerFailed={ui.viewerFailed}
              agentSession={ui.viewerSuppressed}
              agentOrigin={ui.sessionAgent}
              onCancel={() => engine.run(() => api.cancelConnect())}
              onQuality={(preset) => engine.run(() => api.setQuality(preset))}
              onMonitor={(monitorId) => engine.run(() => api.selectMonitor(monitorId))}
              onScale={(mode) => engine.run(() => api.viewerSetScale(mode))}
              onFullscreen={() => engine.run(() => api.viewerToggleFullscreen())}
              onShowViewer={() => engine.run(() => api.viewerShow())}
              onHideViewer={() => engine.run(() => api.viewerHide())}
              onDisconnect={() => engine.run(() => api.disconnect())}
            />
          ) : null}

          {/* ADR-013 D4/P3: the humans-only E2E room conversation replaces
           * the machine page while the user is viewing the room (ADR-019:
           * open by default — the room is the main view; the rail card's
           * Open verb brings it back). Picking a machine switches back.
           * Consent and session cards above stay live — they are global
           * interruptions. */}
          {roomViewOpen ? (
            <HumanRoomConversation
              rooms={humanRooms}
              onClose={() => setHumanRoomOpen(false)}
              onChangeRoom={() => setHumanJoinOpen(true)}
            />
          ) : (
            <>
          {/* The selected machine's page: one primary action (remote
           * control) + the conversation. Same list, same verbs. */}
          {selected ? (
            <div className="machine-head">
              <div className="machine-title">
                <h2>{selected.name}</h2>
                <p className="muted machine-meta">
                  <span
                    className={`dot ${selected.online === true ? "on" : selected.online === false ? "off" : "unknown"}`}
                    aria-hidden="true"
                  />
                  {selected.online === true || selected.online === false ? (
                    <span>{selected.online ? "online" : "offline"}</span>
                  ) : null}
                  {/* ADR-019 step 4: a machine that shares no screen has no
                    * code to show — its assistant is the way to it. */}
                  {selectedCode ? (
                    <CopyButton value={selectedCode} label="machine code" chip />
                  ) : (
                    <span
                      className="chip chip-neutral"
                      title="This machine shares no screen — its assistant still takes tasks below"
                    >
                      no screen
                    </span>
                  )}
                </p>
              </div>
              <div className="machine-actions">
                {selectedCode === null ? null : connectedToSelected && ui.viewerSuppressed ? (
                  <button
                    type="button"
                    className="primary machine-control"
                    onClick={() => engine.run(() => api.viewerShow())}
                    title="Show the remote screen and control it — your mouse and keyboard go to it; closing the window keeps the chat session"
                  >
                    <Icon name="monitor" />
                    Show screen
                  </button>
                ) : (
                  <button
                    type="button"
                    className="primary machine-control"
                    onClick={() => void controlMachine(selectedCode)}
                    title={
                      selected.trusted
                        ? "Trusted machine — connects without asking again"
                        : "They'll be asked to allow it — once per machine"
                    }
                  >
                    <Icon name="monitor" />
                    Control
                  </button>
                )}
                {/* A machine of this room (paired or not) needs no session for
                  * its assistant — its box is on the page (ADR-019 step 3). */}
                {!selected.inRoom && selectedCode !== null ? (
                  <button
                    type="button"
                    className="machine-agent"
                    disabled={connectedToSelected}
                    onClick={() => void controlMachine(selectedCode, true)}
                    title={
                      connectedToSelected
                        ? "This machine's assistant is already reachable — its chat box is below"
                        : "Give this machine's assistant a task — no screen"
                    }
                  >
                    <Icon name="bot" />
                    Agent
                  </button>
                ) : null}
                {/* Only paired machines have a stored row to forget — a
                 * discovered row just reappears on the next refresh. (Step 4:
                 * one that stopped sharing its screen is still paired, under
                 * the code it had.) */}
                {pairedCode !== null ? (
                  <RemoveMachineButton
                    name={selected.name}
                    onRemove={() => void removeMachine(pairedCode)}
                  />
                ) : null}
              </div>
            </div>
          ) : (
            <div className="machine-head">
              <h2>Pick a machine</h2>
            </div>
          )}

          {/* Agent box (its own surface). With a live session with the
           * machine — controller side or host side — it rides the
           * session. A machine of THIS room answers it with no session
           * too, over the room's chat (ADR-019 step 3); until this
           * machine's room chat is up, one line says so. */}
          {selected && talk?.kind === "agent" ? (
            <AgentChat name={selected.name} chat={chat} />
          ) : null}
          {selected && talk?.kind === "waiting" ? (
            <p className="muted machine-meta" role="status">
              {selected.name} {TALK_WAITING}
            </p>
          ) : null}
          {/* The human conversation. A machine of this room has none here:
           * people in a room talk in the room. */}
          {talk?.kind === "conversation" ? (
            <Conversation name={selected?.name ?? null} chat={chat} />
          ) : null}

          {endCopy && ui.controllerState === "Disconnected" ? (
            <div className="banner banner-info" role="status">
              <p>{endCopy.title}</p>
              {endCopy.hint ? <p className="hint">{endCopy.hint}</p> : null}
            </div>
          ) : null}
            </>
          )}
        </section>

        <AssistantPanel assistant={assistant} />
      </main>

      {configSection ? (
        <ConfigDialog
          open
          section={configSection}
          settings={engine.settings}
          onSaveSettings={engine.saveSettings}
          version={appVersion}
          onRevokedTrusted={() => void refreshMachines()}
          swarm={swarm.state}
          onSignOut={swarm.signOut}
          onClose={() => setConfigSection(null)}
        />
      ) : null}

      {humanJoinOpen ? (
        <HumanRoomJoinModal
          onJoin={joinHumanRoom}
          onCancel={() => setHumanJoinOpen(false)}
        />
      ) : null}

      {aboutOpen ? (
        <div className="modal-backdrop" onClick={() => setAboutOpen(false)}>
          <div className="modal about-modal" role="dialog" aria-modal="true" aria-label="About">
            <header className="modal-head">
              <h2>DeepFlux</h2>
              <button
                type="button"
                className="ghost small"
                onClick={() => setAboutOpen(false)}
                aria-label="Close"
                autoFocus
              >
                Close
              </button>
            </header>
            <p>
              Peer-to-peer remote desktop for the family — direct connection, no relay, video
              never leaves the two machines.
            </p>
            <p className="muted">Version {appVersion ?? "—"}</p>
            <p className="muted small">
              Diagnostics: Ctrl+Shift+D · Website: remote.deepflux.space
            </p>
          </div>
        </div>
      ) : null}

      {showDiag ? <DiagnosticsOverlay snapshot={ui.diagnostics} /> : null}
    </div>
  );
}


