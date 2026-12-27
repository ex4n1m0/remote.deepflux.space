/** The shell (ADR-020): a simple agent app — one window, three panes. The
 * rail (left) lists the account's machines — this computer first, then the
 * online ones by name, then the offline ones (0.21.0, the owner) — each a
 * name and an online/offline sign; the center column is the account's human
 * chat, or — when a machine is picked in the rail — that machine's view:
 * its head (name, online state, Screenshot, Update, Remove) and the private
 * chat with the person at it (the owner's design of 2026-12-26: a machine
 * pressed in the rail talks to its PERSON in the middle, and its Arzak is
 * the right pane — the local Arzak shows while the group chat does).
 * Everything configurable lives in the top menu bar (File / Config / Help).
 *
 * ADR-019: the window opens on the account sign-in card and nothing else
 * until the sign-in succeeds (`AccountGate`) — the machine joins the
 * account by itself. ADR-020: there is no second gate — a room is the
 * account's own, so the app opens on the account's chat as soon as the
 * sign-in is through. The panes stay MOUNTED while hidden (the Commander
 * tab precedent): a switch of view never resets the group chat, its
 * draft, or the local Arzak.
 *
 * 2026-12-27 (the website client): after the machines the rail lists the
 * account's browsers — the owner on the website, "‹name› · website". A
 * pressed browser makes the middle its private pane, under a head of the
 * name and the online sign only; the right stays the local Arzak, as in the
 * group view. A browser is no computer and runs no agent here: it is in
 * none of the machines' lists — no Commander tab, no Screenshot, Update or
 * Remove — and no ask or stop goes to it. */
import { useEffect, useMemo, useRef, useState, type CSSProperties } from "react";
import { getVersion } from "@tauri-apps/api/app";
import { useApp } from "./hooks/useApp";
import { useAssistant } from "./hooks/useAssistant";
import { useChat } from "./hooks/useChat";
import { useAccountDirectory } from "./hooks/useAccountDirectory";
import { useSwarm } from "./hooks/useSwarm";
import { useHumanRooms } from "./hooks/useHumanRooms";
import { MachinesRail, browserRows, machinesFromAccount, type MachineRow } from "./components/MachinesRail";
import { HumanRoomConversation } from "./components/HumanRoomConversation";
import { PrivateChat } from "./components/PrivateChat";
import { filesBlockedBy as machinesBehindFiles } from "./components/chatShare";
import { MenuBar } from "./components/MenuBar";
import { ConfigDialog } from "./components/ConfigDialog";
import { AccountGate } from "./components/AccountGate";
import { AssistantPanel } from "./components/AssistantPanel";
import { AgentChat } from "./components/AgentChat";
import { PaneDivider, readAgentWidth, writeAgentWidth } from "./components/PaneDivider";
import { machineTalk, TALK_WAITING } from "./components/machineTalk";
import { ErrorBanner } from "./components/Common";
import { UpdateBanner } from "./components/UpdateBanner";
import { ViewTabs, type TabDesc } from "./components/ViewTabs";
import { Commander } from "./components/Commander";
import { useUpdate } from "./hooks/useUpdate";
import { useTheme } from "./hooks/useTheme";
import { useCommander } from "./hooks/useCommander";
import { useMachineUpdate } from "./hooks/useMachineUpdate";
import { useMachineRemove } from "./hooks/useMachineRemove";
import { api } from "./ipc";
import { ARZAK, readViewTab, THIS_PC, writeViewTab, type ViewTab } from "./viewTab";
import { signInGate } from "./state/swarm";
import mark from "./assets/mark.png";

export default function App() {
  const app = useApp();
  // Stable (a plain state reset): the gate-close effect below calls it.
  const { clearInfo, reload: reloadApp } = app;
  const assistant = useAssistant();
  // Stable (useCallback on a stable push): the gate-close effect below
  // calls it.
  const { reset: resetAssistant } = assistant;
  // ADR-013 P2: the account directory (the website account's machines) —
  // pulled at mount, pushed by the swarm heartbeat thread's 60 s poll.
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
  // ADR-025: the Commander's pushes (jobs, peer states, the remote-active
  // sign). The sign shows on the Arzak page too, so the hook is mounted
  // here, above the views.
  const commander = useCommander();
  // ADR-025: which view is showing — Arzak, or one of the Commander tabs.
  // Kept on this machine like the theme; an unknown kept value starts
  // Arzak (readViewTab), and a kept machine that has left the account
  // falls back once the directory is in.
  const [view, setView] = useState<ViewTab>(readViewTab);
  useEffect(() => {
    writeViewTab(view);
  }, [view]);
  // ADR-019, ADR-020: the account's chat is the main view. `humanRoomOpen`
  // is the choice to show its conversation: it starts open, and the sign-in
  // gate closing the app puts it back (the reset below), so the app opens
  // ON the chat each time; Close and a rail pick turn it off until then.
  // There is no room word (ADR-020): the chat starts by itself with the
  // sign-in, so nothing here joins.
  const [humanRoomOpen, setHumanRoomOpen] = useState(true);
  // 0.8.0 GUI restructure: configuration lives in the Config modal behind
  // the top menu bar; About is its own small modal. 2026-12-20: one dialog,
  // no sections — the one-item Advanced category folded into Settings.
  const [configOpen, setConfigOpen] = useState(false);
  // 2026-12-20: the Config dialog's form is seeded from the settings the
  // hook holds; they are read again as the dialog opens, so a name the agent
  // changed meanwhile is shown as it is — and not sent back as the old one
  // by a later Save.
  useEffect(() => {
    if (configOpen) void reloadApp();
  }, [configOpen, reloadApp]);
  const [aboutOpen, setAboutOpen] = useState(false);
  // The machine that is picked, by its key — what addresses it everywhere
  // in the app (ADR-019 step 4).
  const [selectedKey, setSelectedKey] = useState<string | null>(null);
  // 2026-12-20 (the owner): the width between the human chat and the agent
  // is the person's to drag. What is kept is the agent pane's width, on this
  // machine; the chat takes the rest. It starts at the fixed width the
  // window always had, so nothing moves until the divider is dragged.
  const [agentWidth, setAgentWidth] = useState(() => readAgentWidth());
  useEffect(() => {
    writeAgentWidth(agentWidth);
  }, [agentWidth]);
  const workspaceRef = useRef<HTMLElement>(null);
  const chatRef = useRef<HTMLElement>(null);
  const agentRef = useRef<HTMLElement>(null);
  // 2026-12-20 (the owner): two looks — the dark one the window always had,
  // and a light one in the website's colors. The Config menu switches; the
  // choice is this machine's (useTheme).
  const [theme, setTheme] = useTheme();
  const chat = useChat(selectedKey);
  // The screenshot button (the owner, 2026-12-21): one press on a
  // computer's page, the picture opens with the default image viewer when
  // it arrives — this computer's at once, another's over the sealed
  // channel the Commander's files travel.
  const [shotBusy, setShotBusy] = useState(false);
  const [shotError, setShotError] = useState<string | null>(null);

  // Shell version for the Settings label; tauri.conf is the single source
  // of truth. jsdom/tests have no Tauri bridge — stays null there.
  const [appVersion, setAppVersion] = useState<string | null>(null);
  useEffect(() => {
    getVersion()
      .then((v) => setAppVersion(v))
      .catch(() => setAppVersion(null));
  }, []);

  // The up-to-date answer to an explicit check self-dismisses (it rides
  // on the updater's status, so the timer only arms on the transition —
  // poll re-renders don't restart it; the CircleNoticeToast lesson).
  useEffect(() => {
    if (update.state?.status !== "none") return;
    const timer = setTimeout(() => update.dismiss(), 8_000);
    return () => clearTimeout(timer);
  }, [update.state?.status]);

  // The machine list: the account's machines, one box each, in the rail's
  // order (0.21.0, the owner: online first, each group by name — one list,
  // so the Commander tabs below take the same). This machine's own row
  // never becomes a contact — it is the machine the person is at.
  const selfInstallationId = swarm.state?.status === "joined" ? swarm.state.installation_id : null;
  const listed = accountDirectory.loaded
    ? machinesFromAccount(accountDirectory.machines, selectedKey, selfInstallationId)
    : [];
  // 0.21.0 (the owner, 2026-12-26): the picked computer's Remove — its
  // press, the line it asks first for an online computer, and the installs
  // it took out. A computer just removed leaves the list at once: its row
  // is held out here until the account's list agrees with the removal.
  const removal = useMachineRemove(
    listed.find((m) => m.key === selectedKey) ?? null,
    accountDirectory.machines,
  );
  const machines = listed.filter((m) => !removal.removed.has(m.installation));
  // 2026-12-27 (the website client): the account's browsers — the owner on
  // the website — from a list of THEIR OWN, drawn after the machines. Never
  // among them: nothing below that works by a machine is given these.
  const browsers = browserRows(accountDirectory.browsers, selectedKey);
  // …and it is the rail's FIRST box (the owner's review of 2026-12-19: with
  // no other machine in the account the rail was an empty box). Its own row
  // of the directory by the same two signs, else the local device name; its
  // key is its installation id. Online by being here: the person is at it,
  // so the sign is not read off the list's last-seen for this one.
  const selfRow =
    accountDirectory.machines.find(
      (m) => m.is_self || (selfInstallationId !== null && m.installation_id === selfInstallationId),
    ) ?? null;
  const thisMachineName = selfRow?.label || app.identity?.device_name || null;
  const thisMachine: MachineRow | null =
    thisMachineName && selfInstallationId
      ? {
          key: selfInstallationId,
          name: thisMachineName,
          lastSeenAtMs: selfRow?.last_seen_at_ms ?? null,
          online: true,
          active: false,
          installation: selfInstallationId,
        }
      : null;
  const selected = machines.find((m) => m.key === selectedKey) ?? null;
  // The picked browser, when the picked key is one — a peer id, which no
  // machine's row carries (2026-12-27).
  const selectedBrowser = browsers.find((b) => b.key === selectedKey) ?? null;
  // ADR-026: the picked machine's own row of the account's list — its
  // version and its update order are there (a rail row keeps only what
  // addresses a machine) — and, from them, its Update press and the word
  // on its order. Never this machine: its own banner has the press.
  const selectedAccount = selected
    ? (accountDirectory.machines.find(
        (m) => !m.is_self && m.installation_id === selected.installation,
      ) ?? null)
    : null;
  const machineUpdate = useMachineUpdate(selectedAccount);
  // ADR-025: the Commander tabs' names are the rail's names (same
  // derivation); a machine key as words elsewhere ("This computer" when
  // none — the transfer lines say it that way).
  const machineName = (key: string) => machines.find((m) => m.key === key)?.name ?? key;
  // A machine of the account seen lately whose Deeparzak is from before
  // file lines would show a shared file as its raw text: the chat's
  // paperclip waits for its update (chatShare.ts). Before the list is in —
  // and until a fresh sign-in's machines are first listed — nothing is
  // known, and nothing is held back then. It is read again with every
  // push of the list, so a machine going quiet loosens it by itself.
  const filesBlockedBy = useMemo(
    () => (accountDirectory.loaded ? machinesBehindFiles(accountDirectory.machines, Date.now()) : null),
    [accountDirectory.loaded, accountDirectory.machines],
  );
  // A kept view naming a machine that is no longer in the account is Arzak
  // again — only once the directory has loaded (before that the list is
  // simply not in yet, not empty).
  useEffect(() => {
    if (!accountDirectory.loaded) return;
    if (view.view === "commander" && view.machine !== null && !machines.some((m) => m.key === view.machine)) {
      setView(ARZAK);
    }
  }, [accountDirectory.loaded, machines, view]);
  // The owner's design of 2026-12-26: no machine is picked by landing —
  // the app opens on the group chat, and a machine's view is entered only
  // by a press. A picked machine that leaves the account is nobody's to
  // show: back to the group view, once the directory is in (before that
  // the list is simply not in yet, not empty). A picked BROWSER that goes
  // off its own list goes the same way (2026-12-27).
  useEffect(() => {
    if (!accountDirectory.loaded) return;
    if (
      selectedKey !== null &&
      !machines.some((m) => m.key === selectedKey) &&
      !browsers.some((b) => b.key === selectedKey)
    ) {
      setSelectedKey(null);
      setHumanRoomOpen(true);
    }
  }, [accountDirectory.loaded, machines, browsers, selectedKey]);

  // ADR-019 step 3: what the picked machine's page carries. A machine of
  // this account answers its agent box — a direct message over the
  // account's chat — once this machine's chat is up.
  const roomChatUp =
    !!humanRooms.state?.joined &&
    !!humanRooms.state.room &&
    (humanRooms.state.status === "hosting" || humanRooms.state.status === "connected");
  const talk = selected ? machineTalk({ roomChatUp }) : null;

  // ADR-019 gate: nothing can be used before the sign-in. Signed out, the
  // sign-in card replaces the app; while the sign-in state is unknown
  // under the bridge its card says "Checking…". The hooks above stay
  // mounted, so their mirrors are current when the app opens. ADR-020:
  // no room gate — the account's chat is this machine's from the sign-in.
  const bridgePresent = typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
  const gate = signInGate(swarm.state, bridgePresent);
  const appOpen = gate === "open";
  // The gate replaces the whole app: overlays that were open when it
  // closed must not come back with the next sign-in — the app opens on
  // the chat again, on the Arzak view, and without the last account's
  // notice line. Only a CLOSE resets (the window mounts on the gate, with
  // nothing to reset — and the view the machine kept must survive until
  // the sign-in opens the app).
  // 0.21.0 (the owner: "log off and login with different user name and
  // passwords"): the last account's Arzak conversation goes the same way —
  // a sign-out is followed by its reset, which on the Rust side stops a
  // running turn first, so the next user starts empty. It hangs on the
  // gate CLOSING, not on the logout command's answer: Rust settles a
  // sign-out before that command's fallible tail, so a rejected promise
  // can still be a sign-out that happened.
  const wasOpenRef = useRef(false);
  useEffect(() => {
    if (appOpen) {
      wasOpenRef.current = true;
      return;
    }
    if (!wasOpenRef.current) return;
    setConfigOpen(false);
    setAboutOpen(false);
    setHumanRoomOpen(true);
    setView(ARZAK);
    clearInfo();
    void resetAssistant();
  }, [appOpen]);
  if (gate !== "open") {
    return <AccountGate state={swarm.state} onSignIn={swarm.signIn} onSignUp={swarm.signUp} />;
  }
  // The chat view is the account's, so it is open whenever the person has
  // not closed it and this machine is signed in to an account — taken from
  // the sign-in state itself, not from the chat's own state: that arrives a
  // moment later (the node's first push), and the machine page must not
  // flash in between. Without a sign-in state (no bridge — jsdom/tests, a
  // plain browser) the chat's own state decides, as before; with neither,
  // the machine page shows.
  const accountSignedIn = swarm.state?.status === "joined" && swarm.state.account !== null;
  // 0.21.0: the Config menu's "Sign out ‹user name›" names who is signed
  // in. Nobody is: the item is not drawn. A session from before the account
  // has no name to show: the verb alone.
  const userName = swarm.state?.status === "joined" ? (swarm.state.account?.user_name ?? "") : null;
  const roomViewOpen =
    humanRoomOpen &&
    (accountSignedIn ||
      (humanRooms.state === null ? bridgePresent : humanRooms.state.room_set));
  // The owner's design of 2026-12-26: a machine's view is a machine picked
  // AND the group chat not showing; the group view is everything else. It
  // decides which pane each column shows — the other stays mounted.
  const machineView = !roomViewOpen && selected !== null;

  // ADR-025: the strip — Arzak, then this computer's Commander tab, then
  // one per other machine of the account (the rail's rows: same names,
  // the unusable ones already out).
  const tabs: TabDesc[] = [
    { id: "arzak", label: "Arzak", tab: ARZAK },
    { id: "commander:", label: "Commander · This PC", tab: THIS_PC },
    ...machines.map((m) => ({
      id: "commander:" + m.key,
      label: "Commander · " + m.name,
      tab: { view: "commander" as const, machine: m.key },
    })),
  ];
  const commanderView = view.view === "commander" ? view : null;

  return (
    <div className="app agent-first">
      <header className="app-head">
        <MenuBar
          version={appVersion}
          onOpenConfig={() => setConfigOpen(true)}
          onAbout={() => setAboutOpen(true)}
          onCheckForUpdates={() => update.check()}
          onQuit={() => void api.quitApp()}
          theme={theme}
          onSetTheme={setTheme}
          userName={userName}
          // The same sign-out the Settings dialog's button makes — there is
          // no confirmation on either; the reset that follows a sign-out
          // is the gate-close effect's (above).
          onSignOut={swarm.signOut}
        />
        <div className="brand">
          <img className="brand-mark" src={mark} alt="" width="50" height="28" />
          <h1>Deeparzak</h1>
          {/* Build label (0.5.3): visible version so family support never
              guesses — includes the family-build marker when applicable. */}
          {appVersion ? (
            <span className="brand-version" title="App version">
              v{appVersion}
            </span>
          ) : null}
        </div>
      </header>

      {/* ADR-025: the tab strip sits directly under the app header, on
       * every view; the choice is this machine's (viewTab). */}
      <ViewTabs tabs={tabs} selected={view} onSelect={setView} />

      {/* ADR-025 Trust: the visible sign while another machine of the
       * account is browsing this one's files — on the Arzak page and on
       * the Commander alike, so it stands above both views. */}
      {commander.remoteActive.active ? (
        <div className="banner banner-info remote-active" role="status">
          <p>
            <strong>Another computer of this account is browsing this computer's files:</strong>{" "}
            {machineName(commander.remoteActive.from)}
          </p>
        </div>
      ) : null}

      {app.commandError ? (
        <ErrorBanner
          message={app.commandError}
          hint={null}
          onDismiss={app.clearCommandError}
        />
      ) : null}
      {app.lastInfo ? <p className="info-line">{app.lastInfo}</p> : null}

      {/* ADR-008 update flow: available / downloading / ready / installing
       * / error, plus the quiet "checking" and up-to-date answers to an
       * explicit Check (Help). Idle renders nothing; the up-to-date line
       * self-dismissed via the effect below. */}
      {update.state ? (
        <UpdateBanner
          state={update.state}
          onUpdate={update.download}
          onInstall={update.install}
          onRetry={() =>
            update.state?.stage === "check" ? update.check() : update.download()
          }
          onDismiss={update.dismiss}
        />
      ) : null}

      {/* ADR-025: a Commander tab takes the whole content area. The Arzak
       * page stays mounted but hidden (`hidden` on the workspace), so the
       * assistant and the chats keep their state while it is away. Keyed
       * by the tab, so each Commander tab starts its panes at their own
       * first folder. */}
      {commanderView ? (
        <Commander
          key={"commander:" + (commanderView.machine ?? "")}
          machine={commanderView.machine}
          localLabel={commanderView.machine === null ? "This computer" : thisMachine?.name ?? "This computer"}
          label={commanderView.machine === null ? "This computer" : machineName(commanderView.machine)}
          nameOf={machineName}
          jobs={commander.jobs}
          peers={commander.peers}
        />
      ) : null}

      <main
        className="workspace"
        ref={workspaceRef}
        hidden={commanderView !== null}
        style={{ "--agent-w": `${agentWidth}px` } as CSSProperties}
      >
        <MachinesRail
          machines={machines}
          browsers={browsers}
          thisMachine={thisMachine}
          humanRoomActive={roomViewOpen}
          onOpenHumanRoom={() => setHumanRoomOpen(true)}
          onPick={(key) => {
            setSelectedKey(key);
            setHumanRoomOpen(false);
          }}
        />

        <section className="center" aria-label="Selected machine" ref={chatRef}>
          {/* ADR-013 D4/P3, the owner's design of 2026-12-26: the group
           * chat is mounted from the sign-in on and STAYS mounted while a
           * machine's view shows — hidden, not unmounted, so a switch of
           * view never resets its lines or its draft. The rail's top tile
           * brings it back; Close puts it away until then. Its Stop is the
           * local Arzak's (0.21.0). */}
          <div className="pane-slot" hidden={!roomViewOpen}>
            <HumanRoomConversation
              rooms={humanRooms}
              assistant={assistant}
              onClose={() => setHumanRoomOpen(false)}
              filesBlockedBy={filesBlockedBy}
            />
          </div>
          {/* The machine view: the picked machine's head (exactly as it
           * always was) and the private chat with the person at it — or a
           * picked browser's (2026-12-27): its head, the name and the sign
           * only, and the private chat with the owner at the website — or,
           * with nothing picked, the one line that says to pick (the app
           * opens on the group chat; Close with nothing picked lands
           * here). */}
          <div className="pane-slot" hidden={roomViewOpen}>
            {selectedBrowser ? (
              <>
                {/* A browser's head: the name and the online mark, and not
                 * one press — it is no computer, so there is nothing here
                 * to screenshot, update or remove. */}
                <div className="machine-head">
                  <div className="machine-title">
                    <h2>{selectedBrowser.name}</h2>
                    <p className="muted machine-meta">
                      <span className={`dot ${selectedBrowser.online ? "on" : "off"}`} aria-hidden="true" />
                      <span>{selectedBrowser.online ? "online" : "offline"}</span>
                    </p>
                  </div>
                </div>
                {/* Its private pane — the same pane as a machine's person's,
                 * keyed by the browser. */}
                <PrivateChat
                  key={selectedBrowser.key}
                  name={selectedBrowser.name}
                  website
                  chat={chat}
                  roomChatUp={roomChatUp}
                />
              </>
            ) : selected ? (
              <>
                <div className="machine-head">
                  <div className="machine-title">
                    <h2>{selected.name}</h2>
                    <p className="muted machine-meta">
                      <span className={`dot ${selected.online ? "on" : "off"}`} aria-hidden="true" />
                      <span>{selected.online ? "online" : "offline"}</span>
                      {selectedAccount?.app_version ? (
                        <span>v{selectedAccount.app_version}</span>
                      ) : null}
                    </p>
                  </div>
                  <div className="machine-presses">
                    <button
                      type="button"
                      className="ghost small"
                      disabled={shotBusy}
                      onClick={() => {
                        if (shotBusy) return;
                        setShotBusy(true);
                        setShotError(null);
                        api
                          .commanderScreenshot(selected.key === selfInstallationId ? null : selected.key)
                          .catch((e) => setShotError(e instanceof Error ? e.message : String(e)))
                          .finally(() => setShotBusy(false));
                      }}
                    >
                      {shotBusy ? "Taking…" : "Screenshot"}
                    </button>
                    {/* ADR-026: order an update for this machine — it
                     * updates at once, with nobody at it. */}
                    {selectedAccount && machineUpdate.view.press ? (
                      <button type="button" className="ghost small" onClick={machineUpdate.order}>
                        Update
                      </button>
                    ) : null}
                    {/* 0.21.0 (the owner, 2026-12-26): take this computer out
                     * of the account — and it can be added again as soon as
                     * someone signs in on it. An offline computer goes at
                     * once; an online one is signed out by it, so one line
                     * under the head asks first. While that line is up, or
                     * the command on its way, there is nothing to press. */}
                    <button
                      type="button"
                      className="ghost small danger"
                      disabled={removal.ask !== "none"}
                      onClick={removal.remove}
                      title="Remove this computer from the account — it comes back when someone signs in on it"
                    >
                      {removal.ask === "removing" ? "Removing…" : "Remove"}
                    </button>
                  </div>
                </div>
                {shotError ? (
                  <p className="form-error" role="alert">
                    {shotError}
                  </p>
                ) : null}
                {/* 0.21.0: the one line an online computer is asked on its
                 * way out — Remove, or Keep. */}
                {removal.ask === "asking" ? (
                  <div className="machine-remove">
                    <span role="status">
                      {`Remove ${selected.name}? It is on, so it signs out. It comes back when someone signs in on it.`}
                    </span>
                    <button type="button" className="danger small" onClick={removal.confirm}>
                      Remove
                    </button>
                    <button type="button" className="ghost small" onClick={removal.keep}>
                      Keep
                    </button>
                  </div>
                ) : null}
                {/* …and, refused, the account server's own sentence. */}
                {removal.error ? (
                  <p className="form-error" role="alert">
                    {removal.error}
                  </p>
                ) : null}
                {/* ADR-026: what the picked machine's order stands at — its own
                 * word, or why the press was refused. */}
                {machineUpdate.error ? (
                  <p className="form-error" role="alert">
                    {machineUpdate.error}
                  </p>
                ) : machineUpdate.view.line ? (
                  <p
                    className={machineUpdate.view.tone === "error" ? "form-error" : "muted machine-meta"}
                    role={machineUpdate.view.tone === "error" ? "alert" : "status"}
                  >
                    {machineUpdate.view.line}
                  </p>
                ) : null}
                {/* The private chat with that machine's person (the owner's
                 * design of 2026-12-26): text and emoji only, live delivery
                 * only — the pane says what it waits for while this
                 * machine's room chat cannot carry a line. */}
                {/* Keyed by the machine: a draft is one person's words to
                 * one machine's person, never carried into another's pane
                 * (a review finding of 2026-12-26 — the Arzak pane in the
                 * right column is keyed the same). */}
                <PrivateChat
                  key={selected.key}
                  name={selected.name}
                  chat={chat}
                  roomChatUp={roomChatUp}
                />
              </>
            ) : (
              <div className="machine-head">
                <h2>Pick a machine</h2>
              </div>
            )}
          </div>
        </section>

        {/* The right column holds one of two panes (the owner's design of
         * 2026-12-26): the group view's is THIS machine's Arzak; a machine
         * view's is THAT machine's Arzak — the same agent box the machine
         * page carried, moved over. The other stays mounted, hidden, so a
         * switch of view never resets either; the divider sizes the column
         * whatever pane it holds. */}
        <div
          className="agent-column"
          // The divider measures this column whatever pane it holds; the
          // callback keeps the ref's wide type (HTMLElement, as the
          // AssistantPanel's own ref was).
          ref={(el) => {
            agentRef.current = el;
          }}
        >
          <div className="pane-slot" hidden={machineView}>
            <AssistantPanel assistant={assistant} />
          </div>
          {selected && talk?.kind === "agent" ? (
            <div className="pane-slot" hidden={!machineView}>
              <AgentChat key={selected.key} name={selected.name} chat={chat} />
            </div>
          ) : null}
          {/* A machine of this account answers its agent box over the
           * account's chat (ADR-019 step 3); until this machine's chat is
           * up, one line says so in the column's place. */}
          {selected && talk?.kind === "waiting" && machineView ? (
            <p className="muted machine-meta" role="status">
              {selected.name} {TALK_WAITING}
            </p>
          ) : null}
        </div>
        {/* In the gap between the two panes (it takes no column of its own,
            so the panes sit exactly where they did). */}
        <PaneDivider
          width={agentWidth}
          onChange={setAgentWidth}
          gridRef={workspaceRef}
          chatRef={chatRef}
          agentRef={agentRef}
        />
      </main>

      {configOpen ? (
        <ConfigDialog
          open
          settings={app.settings}
          onSaveSettings={app.saveSettings}
          version={appVersion}
          swarm={swarm.state}
          onSignOut={swarm.signOut}
          onClose={() => setConfigOpen(false)}
        />
      ) : null}

      {aboutOpen ? (
        <div className="modal-backdrop" onClick={() => setAboutOpen(false)}>
          <div className="modal about-modal" role="dialog" aria-modal="true" aria-label="About">
            <header className="modal-head">
              <h2>Deeparzak</h2>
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
              Your agent on every machine of your account — it runs this one, and hands tasks
              to the others' agents.
            </p>
            <p className="muted">Version {appVersion ?? "—"}</p>
            <p className="muted small">Website: remote.deepflux.space</p>
          </div>
        </div>
      ) : null}
    </div>
  );
}
