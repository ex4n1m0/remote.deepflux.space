//! Typed Tauri commands (ADR-020, Deeparzak): the account system, the
//! agent, the conversation storage, the account directory and the
//! updater. Every payload is metadata (strings/numbers) — the IPC surface
//! test walks them. The remote-desktop engine commands (connect, consent,
//! viewer, quality, monitors) and the pairing/circle-directory commands
//! were removed with the engine.

use std::sync::Mutex;

use tauri::{AppHandle, Manager};

use crate::ipc::{Identity, SettingsDto, SettingsPatch};
use crate::store::{AppSettings, LocalStore};

/// Event channel names (app → UI).
pub mod events {
    /// ADR-008 updater / account notices: a plain information line.
    pub const INFO: &str = "engine://info";
    /// ADR-019: a pairing row changed (the account lifecycle forgets
    /// pairings on sign-out / membership end).
    pub const PAIRING: &str = "engine://pairing";
    /// ADR-013 swarm enrollment state (app-layer); payload =
    /// `swarm::SwarmState` — metadata only.
    pub const SWARM: &str = "swarm://state";
    /// ADR-013 P2 account directory snapshot; payload =
    /// `[account_directory::AccountMachineDto]` — metadata only.
    pub const ACCOUNT_DIRECTORY: &str = "app://account-directory";
    /// ADR-013 D4/P3 human chat (humans-only E2E rooms): the room state
    /// snapshot; payload = `human_chat::HumanRoomState` — metadata only
    /// (ADR-020: there is no room word at all).
    pub const HUMAN_ROOM_STATE: &str = "human-chat://state";
    /// ADR-013 D4/P3 human chat: one decrypted room message; payload =
    /// `human_chat::HumanRoomMessage`.
    pub const HUMAN_ROOM_MESSAGE: &str = "human-chat://message";
    /// ADR-013 D4/P3 human chat: a non-fatal node log line (join progress,
    /// hub/mailbox notes); payload = `human_chat::HumanRoomLog`.
    pub const HUMAN_ROOM_LOG: &str = "human-chat://log";
}

pub struct AppServices {
    pub store: Mutex<LocalStore>,
    /// In-app assistant (ADR-005): worker thread + busy flag.
    pub assistant: crate::agent::AssistantState,
    /// ADR-013 swarm enrollment: membership state + the join/heartbeat
    /// thread lifecycle (secrets stay in Rust state + credstore).
    pub swarm: crate::swarm::SwarmService,
    /// ADR-013 D4/P3 human chat: the humans-only E2E room service — the
    /// control channel to the dedicated node thread + the mirrored room
    /// state (metadata only, never anything secret over IPC).
    pub human_chat: crate::human_chat::HumanChatService,
    /// ADR-013 P2 account directory: the account's machines, polled by
    /// the swarm heartbeat thread (latest-wins snapshot, no secrets).
    pub account_directory: std::sync::Arc<crate::account_directory::AccountDirectory>,
    /// ADR-025 (the Commander): the jobs, the link to the relay and this
    /// computer's file service (host.rs).
    pub commander: std::sync::Arc<crate::commander::host::Host>,
    /// ADR-008 automatic updates: the UI state machine plus the last
    /// fetched manifest (input for the download step).
    pub update: crate::updater::UpdateEngine,
    pub update_manifest: Mutex<Option<crate::updater::UpdateManifest>>,
}

type CmdResult<T> = Result<T, String>;

// ---------------------------------------------------------------------------
// Identity / settings (local persistence)
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn get_identity(app: AppHandle) -> CmdResult<Identity> {
    let services = app.state::<AppServices>();
    let store = services.store.lock().expect("store");
    Ok(Identity {
        connection_code: store.settings().device_id.clone(),
        device_id: store.settings().device_id.clone(),
        device_name: display_name(store.settings()),
    })
}

pub(crate) fn display_name(settings: &AppSettings) -> String {
    if settings.device_name.trim().is_empty() {
        return hostname();
    }
    // 0.10.2 (security review): the name rides signaling envelopes that
    // the service validates (1-64 chars, no control characters) — a
    // nonconforming local name would get every outbound connect/accept
    // REJECTED. Clamp to the wire rule instead of failing later.
    wire_safe_name(&settings.device_name).unwrap_or_else(hostname)
}

/// Clamp a display name to the signaling wire rule: trimmed, control
/// characters stripped, at most 64 chars. `None` when nothing usable
/// remains (caller falls back).
pub(crate) fn wire_safe_name(raw: &str) -> Option<String> {
    let cleaned: String = raw
        .chars()
        .filter(|c| !crate::chat::is_invisible_char(*c))
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.chars().take(64).collect())
}

fn hostname() -> String {
    std::env::var("COMPUTERNAME").unwrap_or_else(|_| "this-pc".into())
}

#[tauri::command]
pub fn get_settings(app: AppHandle) -> CmdResult<SettingsDto> {
    let services = app.state::<AppServices>();
    let store = services.store.lock().expect("store");
    let s = store.settings();
    Ok(SettingsDto {
        device_id: s.device_id.clone(),
        device_name: s.device_name.clone(),
        launch_at_login: s.launch_at_login,
        host_sharing: s.host_sharing,
        agent_admin: s.agent_admin,
        allow_remote_agent_instructions: s.allow_remote_agent_instructions,
        room_agent_instructions: s.room_agent_instructions,
        auto_update: s.auto_update,
        file_service: s.file_service,
    })
}

#[tauri::command]
pub fn set_settings(app: AppHandle, patch: SettingsPatch) -> CmdResult<SettingsDto> {
    // ADR-006: the login-autostart toggle drives the plugin immediately.
    set_launch_at_login(&app, patch.launch_at_login)?;
    let services = app.state::<AppServices>();
    let mut store = services.store.lock().expect("store");
    let mut next = AppSettings {
        // ADR-019 step 3: not the window's to set — carried over.
        chat_peer_id: store.settings().chat_peer_id.clone(),
        chat_peer_proof: store.settings().chat_peer_proof.clone(),
        // ADR-020 "Agent Listens": its own command's to set — carried over.
        agent_listens: store.settings().agent_listens.clone(),
        device_id: store.settings().device_id.clone(),
        device_name: patch.device_name,
        launch_at_login: patch.launch_at_login,
        // ADR-019: the account heartbeat reports this machine's contact
        // code only while sharing is on (read live on every tick).
        host_sharing: patch.host_sharing,
        // ADR-011: applies on the next launch (the elevation gate in
        // lib.rs reads it at startup).
        agent_admin: patch.agent_admin,
        autostart_default_applied: store.settings().autostart_default_applied,
        // 2026-12-20: not the window's to set — carried over, and set back
        // below by a rename.
        name_told: store.settings().name_told,
        allow_remote_agent_instructions: patch.allow_remote_agent_instructions,
        // ADR-019 step 4: applies at once — read before every wake. A patch
        // that does not name the switch leaves it as it is.
        room_agent_instructions: patch
            .room_agent_instructions
            .unwrap_or(store.settings().room_agent_instructions),
        auto_update: patch.auto_update,
        // ADR-025 (the Commander): read before every offer from another
        // computer. A patch that does not name the switch leaves it as it is.
        file_service: patch.file_service.unwrap_or(store.settings().file_service),
    };
    let admin_flipped = store.settings().agent_admin != patch.agent_admin;
    // 2026-12-20: by the name this machine goes by (a blank one is the
    // computer's own), not by what was typed — the same name saved again
    // restarts nothing.
    let renamed = display_name(store.settings()) != display_name(&next);
    if renamed {
        next.name_told = false;
    }
    store.update_settings(next)?;
    drop(store);
    if admin_flipped {
        // ADR-011: swap the autostart mechanism to match the posture
        // (scheduled task vs Run key). When turning admin ON from an
        // unelevated app the swap completes on the next (elevated)
        // launch — the startup gate in lib.rs handles the relaunch.
        let _ = set_launch_at_login(&app, patch.launch_at_login);
    }
    if renamed {
        machine_renamed(&app);
    }
    let s = app
        .state::<AppServices>()
        .store
        .lock()
        .expect("store")
        .settings()
        .clone();
    Ok(SettingsDto {
        device_id: s.device_id,
        device_name: s.device_name,
        launch_at_login: s.launch_at_login,
        host_sharing: s.host_sharing,
        agent_admin: s.agent_admin,
        allow_remote_agent_instructions: s.allow_remote_agent_instructions,
        room_agent_instructions: s.room_agent_instructions,
        auto_update: s.auto_update,
        file_service: s.file_service,
    })
}

/// 2026-12-20: this machine's name changed. Every machine's list, and the
/// chat, read the name the account server holds for this machine — so the
/// name is owed again ([`AppSettings::name_told`]) and the heartbeat is
/// woken to say it in its next beat; the lists take it from the directory
/// read that follows, and the chat node starts again under it. A no-op for
/// a machine that is not signed in: its name is told when it next is.
pub(crate) fn machine_renamed(app: &AppHandle) {
    crate::swarm::wake_heartbeat(app);
}

/// Shut the app down cleanly, then exit. The File → Quit command and the
/// updater's install step share this path.
pub fn shutdown_and_exit(app: &AppHandle) {
    app.exit(0);
}

/// File → Quit: the same shutdown path as the tray's Quit item.
#[tauri::command]
pub fn quit_app(app: AppHandle) {
    shutdown_and_exit(&app);
}

/// The account directory (ADR-013 P2): this account's machines as the
/// heartbeat thread's poller last saw them (latest-wins snapshot; the
/// `app://account-directory` event mirrors every refresh).
#[tauri::command]
pub fn account_directory_machines(
    app: AppHandle,
) -> CmdResult<Vec<crate::account_directory::AccountMachineDto>> {
    Ok(app.state::<AppServices>().account_directory.machines())
}

// -- Agent Listens (ADR-020) ------------------------------------------------

/// The machines (by installation id) whose switch is on here, sorted: the
/// other machines the person turned on, and this machine itself from the
/// first run until they turn it off (the owner's request of 2026-12-19).
fn listening_now(app: &AppHandle) -> Vec<String> {
    let services = app.state::<AppServices>();
    let own = match services.swarm.current() {
        crate::swarm::SwarmState::Joined {
            installation_id, ..
        } => Some(installation_id),
        _ => None,
    };
    let store = services
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut saved: Vec<String> = store
        .settings()
        .agent_listens
        .iter()
        .filter(|(_, on)| **on)
        .map(|(installation, _)| installation.clone())
        .collect();
    if let Some(installation) = own
        && crate::agent::tools::this_machine_on(&store.settings().agent_listens, &installation)
    {
        saved.push(installation);
    }
    saved.sort();
    saved.dedup();
    saved
}

/// ADR-020 "Agent Listens": the machines of this account (by installation
/// id) this machine's agent may hand tasks to — and this machine itself
/// while the person has not turned it off.
#[tauri::command]
pub fn agent_listen_list(app: AppHandle) -> CmdResult<Vec<String>> {
    Ok(listening_now(&app))
}

/// ADR-020 "Agent Listens": turn the person's per-machine switch on or off.
/// `key` is the machine's own key as the machine list shows it (the same the
/// tools take as `code`), or — for THIS machine's own switch — its
/// installation id. On: the machine is remembered as listening. Off: its
/// entry is removed — off is the absence, so a machine nobody turned on is
/// never asked (this machine's off is kept as an entry: for it, absence
/// means on). An unknown key is refused and changes nothing. The switch is
/// this machine's alone: it says what THIS machine's agent does, and binds
/// no other machine. Returns the list as it is now, so the window needs no
/// event to show it.
#[tauri::command]
pub fn agent_listen_set(app: AppHandle, key: String, on: bool) -> CmdResult<Vec<String>> {
    let services = app.state::<AppServices>();
    let key = key.trim();
    // This machine's own switch is by its installation id — `machine_by_key`
    // answers another machine of this account only.
    let this = match services.swarm.current() {
        crate::swarm::SwarmState::Joined {
            installation_id, ..
        } if !installation_id.is_empty() && installation_id.eq_ignore_ascii_case(key) => {
            Some(installation_id)
        }
        _ => None,
    };
    let this_machine = this.is_some();
    let installation = match this {
        Some(installation) => installation,
        None => {
            services
                .account_directory
                .machine_by_key(key)
                .ok_or_else(|| "that is not a machine of this account".to_owned())?
                .installation_id
        }
    };
    let mut store = services
        .store
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut next = store.settings().clone();
    if !crate::agent::tools::set_switch(&mut next.agent_listens, &installation, on, this_machine) {
        return Err("too many machines listen already — turn one off first".to_owned());
    }
    store.update_settings(next).map_err(|e| e.to_string())?;
    drop(store);
    Ok(listening_now(&app))
}

// -- machine chat (ADR-005, RD-022; ADR-019 steps 3–4) --------------------

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ChatSendArgs {
    /// What addresses the machine: its device code — or, for a machine of
    /// this room that shares no screen, its installation id (ADR-019 step 4).
    pub code: String,
    pub text: String,
    /// True when the message addresses the peer machine's assistant (the
    /// Conversation pane's "their assistant" toggle): a machine of this
    /// room gets it as an ask over the room's chat (ADR-019 step 3). The
    /// local assistant has its own path (`agent::tools`) and never calls
    /// this command.
    #[serde(default)]
    pub agent: bool,
}

/// Send one chat message to a machine: to its assistant, over the room's
/// chat (ADR-019 steps 3 and 4), or — 2026-12-26, the owner's private
/// chat — a plain line to the PERSON at it, over the same direct channel
/// under a kind of its own (`human_dm`). ADR-020: the live-session wire
/// and the sealed inbox were removed with the engine; an assistant ask
/// and a person's line both reach only a machine of this room whose chat
/// is up — one that cannot land is closed honestly, never queued.
#[tauri::command]
pub fn chat_send(app: AppHandle, args: ChatSendArgs) -> CmdResult<()> {
    let text = args.text.trim();
    if text.is_empty() {
        return Err("empty message".to_owned());
    }
    // Addressed to the peer's assistant: text that looks like a machine's
    // own refusal would be shown there without waking one (2026-11-29).
    if args.agent && crate::chat::imitates_a_refusal(text) {
        return Err(format!(
            "chat_send refused: {}",
            crate::chat::REFUSAL_LOOKALIKE
        ));
    }
    // The machine, by the key that addresses it: its device code, or — a
    // machine of this room that shares no screen — its installation id
    // (ADR-019 step 4). An empty one names nobody.
    let key = crate::agent_dm::canonical_key(&app, &args.code);
    if key.is_empty() {
        return Err("no machine is named".to_owned());
    }
    if args.agent {
        // ADR-019 step 3: a machine of this room answers its agent box over
        // the room's chat — a direct message between the two chat nodes.
        // The conversation's line is kept BEFORE the ask goes out, carrying
        // its call id. No session exists any more (ADR-020), so the chat is
        // the only way: `by_the_chat` is asked with no session.
        if crate::agent_dm::is_room_machine(&app, &key)
            && crate::agent_dm::by_the_chat(&app, &key, false)
        {
            return crate::agent_dm::ask_person(&app, &key, text);
        }
        return Err(
            "their assistant is reached over the room's chat — that machine is not in it"
                .to_owned(),
        );
    }
    // A plain line to the PERSON at one machine: the private chat (the
    // owner's design of 2026-12-26) — the same direct channel an ask
    // travels, under a kind of its own, a person-to-person line that wakes
    // nothing. Live delivery only: it goes once both machines' chats are
    // up, and one that cannot land is closed in the conversation by the
    // honest "was not sent" line — nothing is queued for later.
    crate::human_dm::send_person(&app, &key, text)
}

/// Chat history with one machine, by the key that addresses it.
#[tauri::command]
pub fn chat_history(app: AppHandle, code: String) -> CmdResult<Vec<crate::chat::ChatLine>> {
    Ok(crate::chat::history(
        &app,
        &crate::agent_dm::canonical_key(&app, &code),
    ))
}

// ---------------------------------------------------------------------------
// Automatic updates (ADR-008)
// ---------------------------------------------------------------------------

#[tauri::command]
pub fn update_state(app: AppHandle) -> CmdResult<crate::updater::UpdateUiState> {
    Ok(app.state::<AppServices>().update.state())
}

/// Help → Check for updates: force a check now (the automatic-toggle off
/// only silences the scheduled checks, never an explicit one). No-op
/// while an update is already downloading/staged/installed — a re-check
/// must not clobber that.
#[tauri::command]
pub fn update_check(app: AppHandle) -> CmdResult<()> {
    let services = app.state::<AppServices>();
    services.update.force_check_now(&app);
    Ok(())
}

/// Download the offered installer and verify it (ADR-008: the user
/// pressed Update; installing stays a second, deliberate press).
#[tauri::command]
pub fn update_download(app: AppHandle) -> CmdResult<()> {
    crate::updater::start_download(app)
}

/// Run the verified installer: silent NSIS, app restarts via the
/// detached wrapper.
#[tauri::command]
pub fn update_install(app: AppHandle) -> CmdResult<()> {
    crate::updater::install(app)
}

/// "Later": quiet for this version until the app restarts.
#[tauri::command]
pub fn update_dismiss(app: AppHandle) -> CmdResult<()> {
    app.state::<AppServices>().update.dismiss(&app);
    Ok(())
}

// ---------------------------------------------------------------------------
// Login autostart (ADR-006 always-ready)
// ---------------------------------------------------------------------------

fn set_launch_at_login(app: &AppHandle, enabled: bool) -> CmdResult<()> {
    // ADR-011: in admin mode (and while actually elevated) the logon
    // autostart is a HIGHEST scheduled task — the registry Run key the
    // plugin manages would start the app unelevated and trigger a UAC
    // prompt on every boot. Otherwise (admin off, or not elevated right
    // now — e.g. the UAC was declined) the plugin path applies and any
    // stale admin task is removed so the two never double-start.
    let admin = app
        .state::<AppServices>()
        .store
        .lock()
        .map(|s| s.settings().agent_admin)
        .unwrap_or(false);
    if enabled && admin && crate::elevate::is_elevated() {
        match std::env::current_exe() {
            Ok(exe) => {
                if !crate::elevate::ensure_admin_autostart(&exe) {
                    eprintln!("[autostart] elevated scheduled task failed; falling back");
                    return plugin_autostart(app, true);
                }
                let _ = plugin_autostart(app, false);
                return Ok(());
            }
            Err(err) => {
                eprintln!("[autostart] no current exe: {err}; falling back");
                return plugin_autostart(app, true);
            }
        }
    }
    let _ = crate::elevate::remove_admin_autostart();
    plugin_autostart(app, enabled)
}

/// The registry Run-key autostart the plugin owns (unelevated starts).
pub(crate) fn plugin_autostart(app: &AppHandle, enabled: bool) -> CmdResult<()> {
    use tauri_plugin_autostart::ManagerExt;
    let autolaunch = app.autolaunch();
    let result = if enabled {
        autolaunch.enable()
    } else {
        autolaunch.disable()
    };
    // The plugin can fail on exotic setups — surface it but never block
    // saving the rest of the settings.
    if let Err(err) = result {
        eprintln!(
            "[autostart] {} failed: {err}",
            if enabled { "enable" } else { "disable" }
        );
    }
    Ok(())
}

/// One-time first-run default: login autostart on once (always-ready —
/// family machines are reachable at login; reversible in Settings).
pub fn enable_autostart_default(app: &AppHandle) {
    let services = app.state::<AppServices>();
    let (already, applied) = {
        let store = services.store.lock().expect("store");
        (
            store.settings().launch_at_login,
            store.settings().autostart_default_applied,
        )
    };
    if already || applied {
        return;
    }
    let _ = set_launch_at_login(app, true);
    if let Ok(mut store) = services.store.lock() {
        let mut next = store.settings().clone();
        next.launch_at_login = true;
        next.autostart_default_applied = true;
        let _ = store.update_settings(next);
    }
}
