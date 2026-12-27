//! Tauri 2 product shell (ADR-020, Deeparzak): the account system, the
//! agent and its LOCAL tools, the OnlyHumans human chat + agent direct
//! messages, the updater and the MCP prompt bridge. The remote-desktop
//! control engine (sessions, viewer, pairing ceremony, LAN presence, the
//! sealed circle directory) was removed; the webview window is the whole
//! control surface.

pub mod account_directory;
pub mod agent;
pub mod agent_dm;
pub mod chat;
pub mod chat_files;
pub mod commander;
pub mod commands;
pub mod credstore;
pub mod dl;
pub mod elevate;
pub mod http;
pub mod human_chat;
pub mod human_dm;
pub mod image;
pub mod ipc;
pub mod mcp;
pub mod store;
pub mod swarm;
pub mod updater;

use std::sync::Mutex;

use tauri::Manager;

use commands::AppServices;

// Found 2026-12-12: this crate's own unit tests link Tauri's real window
// runtime (its functions are generic over it), and with it the menu
// library's About dialog — which needs common controls v6. The app's exe
// has v6 through the manifest `tauri_build` embeds, for the binaries only;
// the unit-test binary had none, loaded v5, and did not start on Windows
// (STATUS_ENTRYPOINT_NOT_FOUND). Cargo passes no link argument to a lib's
// unit tests, so the binary takes the same resource file through this
// block. Nothing here is declared or called: the link is the whole effect.
#[cfg(all(test, windows))]
#[link(name = "resource", kind = "static")]
unsafe extern "C" {}

pub fn run() {
    // ADR-004 (RD-018) / ADR-016: `--mcp` runs the stdio MCP bridge
    // alongside the shell (the in-app assistant's prompt/readback tools).
    let mcp_mode = std::env::args().any(|arg| arg == "--mcp");
    // Start-minimized (0.15.3): both logon autostart command lines (the
    // HIGHEST task in elevate.rs and the Run-key fallback below) append
    // `--minimized`, so a logon boot lands in the tray instead of
    // popping the window. Manual launches carry no flag and show.
    let minimized_start = std::env::args().any(|arg| arg == "--minimized");
    // ADR-006: single instance (login autostart + manual launch must not
    // double-run), then the tray (close-to-tray keeps always-ready hosts
    // reachable), then login autostart.
    tauri::Builder::default()
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            // A second launch focuses the existing window instead.
            if let Some(window) = app.get_webview_window("shell") {
                let _ = window.show();
                let _ = window.set_focus();
            }
        }))
        .plugin(tauri_plugin_autostart::init(
            tauri_plugin_autostart::MacosLauncher::LaunchAgent,
            // Run-key logon starts are tray-only too — the same flag the
            // elevated task's action carries (elevate.rs).
            Some(vec!["--minimized"]),
        ))
        .setup(move |app| {
            // The update log's first line of every launch (2026-12-22):
            // how this process was started. Between "the install is
            // scheduled" and the confirmation after it, a machine where
            // the app does not come back after an update then says where
            // it stopped — the owner's report of that night could not be
            // read from any log.
            updater::log_update(
                app.handle(),
                &format!(
                    "start {}: minimized={}, administrator={}",
                    env!("CARGO_PKG_VERSION"),
                    minimized_start,
                    elevate::is_elevated()
                ),
            );
            // Persisted panic log (2026-10-28 "engine stopped" incident):
            // a GUI-subsystem process has no stderr, so a thread panic
            // vanished without a trace. Every panic now lands in the log
            // dir with a timestamp, thread name and backtrace; write
            // failures are swallowed (the hook must never panic itself).
            {
                let panic_dir = app
                    .path()
                    .app_log_dir()
                    .unwrap_or_else(|_| std::env::temp_dir());
                let _ = std::fs::create_dir_all(&panic_dir);
                let default_hook = std::panic::take_hook();
                std::panic::set_hook(Box::new(move |info| {
                    let thread = std::thread::current();
                    let thread_name = thread.name().unwrap_or("<unnamed>").to_owned();
                    let backtrace = std::backtrace::Backtrace::force_capture().to_string();
                    let mut entry = format!(
                        "[{} ms] thread {thread_name} panicked at {info}\n",
                        std::time::SystemTime::now()
                            .duration_since(std::time::UNIX_EPOCH)
                            .map(|d| d.as_millis())
                            .unwrap_or(0)
                    );
                    // Backtraces in release builds are long address walls;
                    // keep the file bounded (8 KiB per entry). Cut where a
                    // character begins: a cut inside one would itself panic
                    // — inside the panic hook (a final security review note,
                    // 2026-12-20).
                    let cut = backtrace
                        .char_indices()
                        .find(|&(at, _)| at >= 8192)
                        .map_or(backtrace.len(), |(at, _)| at);
                    entry.push_str(&backtrace[..cut]);
                    if cut < backtrace.len() {
                        entry.push_str("…\n");
                    }
                    entry.push('\n');
                    let path = panic_dir.join("panics.log");
                    use std::io::Write;
                    if let Ok(mut file) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&path)
                    {
                        let _ = file.write_all(entry.as_bytes());
                    }
                    default_hook(info);
                }));
            }
            let dir = app.path().app_data_dir().map_err(|e| e.to_string())?;
            let mut store = store::LocalStore::load(&dir).map_err(|e| e.to_string())?;
            // Durable identity anchor: mirror/restore this machine's
            // identity via the Credential Manager so a reinstall (wiped
            // appdata) keeps the same device id.
            store
                .adopt_identity_anchor(&crate::credstore::WindowsCredStore)
                .map_err(|e| e.to_string())?;
            let launch_at_login = store.settings().launch_at_login;
            let agent_admin = store.settings().agent_admin;
            // manage() MUST precede the elevated relaunch below. The UAC
            // prompt (ShellExecuteW "runas") runs a modal message pump on
            // this thread, and that pump services the webview's IPC: the
            // first sync command arrives re-entrantly here, before setup
            // finishes. With manage() still pending its handler's
            // `state::<AppServices>()` panicked ("state() called before
            // manage()") inside the WndProc — which cannot unwind — and
            // the process aborted 3 s after the 0.15.0 auto-update
            // (2026-10-30 incident, panics.log). Commands that land in
            // this window now see the loaded store — exactly the state
            // the frontend already handles at cold start.
            app.manage(AppServices {
                store: Mutex::new(store),
                assistant: agent::AssistantState::new(),
                swarm: swarm::SwarmService::default(),
                human_chat: human_chat::HumanChatService::default(),
                account_directory: std::sync::Arc::new(
                    account_directory::AccountDirectory::default(),
                ),
                update: updater::UpdateEngine::default(),
                update_manifest: Mutex::new(None),
                // ADR-025 (the Commander): the jobs, the relay link, the file service.
                commander: crate::commander::host::Host::start(app.handle().clone())?,
            });
            // ADR-011 admin posture: relaunch elevated when the setting
            // is on and this process is not (release builds only — dev
            // and test runs stay put; DEEPFLUX_NO_ELEVATE=1 is the
            // escape hatch). A declined UAC prompt or a failed spawn
            // just continues unelevated — never a dead app.
            if !cfg!(debug_assertions)
                && agent_admin
                && !elevate::is_elevated()
                && std::env::var("DEEPFLUX_NO_ELEVATE").as_deref() != Ok("1")
            {
                // Said in the update log (2026-12-22): a prompt nobody
                // answers holds this launch for as long as it waits, and
                // the app then goes on without administrator rights.
                let asked_at = std::time::Instant::now();
                let granted = elevate::relaunch_elevated();
                updater::log_update(
                    app.handle(),
                    &format!(
                        "administrator rights asked for: {} after {} s",
                        if granted { "given" } else { "not given" },
                        asked_at.elapsed().as_secs()
                    ),
                );
                if granted {
                    std::process::exit(0);
                }
            }
            // Always-ready first-run default: login autostart on once
            // (idempotent — the flag persists; reversible in Settings).
            commands::enable_autostart_default(app.handle());
            // ADR-011: while running elevated with login autostart on,
            // keep the HIGHEST scheduled task in place (idempotent) so
            // logon starts the admin app with no UAC prompt. The refresh
            // also rewrites pre-0.15.3 task actions to carry
            // `--minimized` on the fleet's first post-update boot, and
            // completes the swap by dropping a stale Run key — the two
            // would double-start at logon (and the second instance's
            // single-instance handoff pops the window, defeating
            // start-minimized).
            if elevate::is_elevated() && launch_at_login {
                let exe = std::env::current_exe().unwrap_or_default();
                if !exe.as_os_str().is_empty() && elevate::ensure_admin_autostart(&exe) {
                    let _ = commands::plugin_autostart(app.handle(), false);
                } else {
                    eprintln!("[autostart] elevated task refresh failed (non-fatal)");
                }
            } else if launch_at_login && !agent_admin {
                // Admin-off posture (the Run key IS the autostart
                // mechanism): rewrite it so pre-0.15.3 entries gain
                // `--minimized` as well; new entries already carry it.
                let _ = commands::plugin_autostart(app.handle(), true);
            }
            // ADR-013 swarm enrollment: restore a surviving tracker session
            // (Joined + heartbeat) or surface NeedsRejoin; a no-op when this
            // machine never joined.
            swarm::spawn_startup(app.handle().clone());
            // ADR-013 D4/P3 human chat: start the humans-only E2E chat node
            // thread — and, for a machine that is signed in, the account's
            // chat (ADR-020: there is no room word to restore).
            human_chat::spawn(app.handle().clone());
            // The assistant is live from app start (ADR-005): its worker
            // only calls the provider once a key is configured.
            app.state::<AppServices>()
                .assistant
                .spawn(app.handle().clone());
            // ADR-012 release B: the scheduled-task scheduler (fires due
            // tasks as assistant turns).
            agent::spawn_scheduler(app.handle().clone());
            // ADR-021: the working light and the stop key (Esc 3 times) —
            // one thread, best-effort; started here, after the event loop
            // has set the process's DPI awareness (the light is sized in
            // real pixels).
            agent::stop::start();
            // Startup sweep: dead chat threads (`chat/<key>.json` for a key
            // that names no machine) and dead pairing rows left by older
            // builds — one sweep per launch.
            chat::purge_dead_data(app.handle());
            // 0.15.0: one-shot post-update confirmation ("Updated to X"
            // or the restart-to-finish race note) — before the poller.
            // It returns false while a scheduled install sequence may
            // still be pending (a manual relaunch inside the +20 s
            // install window) — then its one-shot tasks must survive.
            if updater::note_post_update(app.handle()) {
                // Sweep the one-shot update tasks from a previous
                // scheduler-path install (0.15.3): they fired long ago.
                updater::cleanup_update_tasks();
            }
            // ADR-008 update poller: first check ~20 s after launch, then
            // daily; Help → Check for updates forces one anytime.
            updater::spawn_poller(app.handle().clone());

            // Tray icon with open/quit — close-to-tray keeps the
            // app running (and reachable) when the window closes.
            setup_tray(app.handle().clone())?;

            // Start-minimized (0.15.3): with the tray in place as the
            // front door, a `--minimized` logon start keeps the shell
            // hidden; every other launch shows the window (the config
            // creates it hidden so nothing ever flashes first).
            if !minimized_start && let Some(window) = app.get_webview_window("shell") {
                let _ = window.show();
                let _ = window.set_focus();
            }

            if mcp_mode {
                // The bridge is the front door in this mode: serve stdio
                // (the assistant it drives is live from app start).
                mcp::spawn(app.handle().clone());
            }
            Ok(())
        })
        .on_window_event(|window, event| {
            // Close-to-tray (ADR-006): hide instead of exit while the tray
            // exists; quitting happens from the tray menu.
            if let tauri::WindowEvent::CloseRequested { api, .. } = event {
                api.prevent_close();
                let _ = window.hide();
            }
        })
        .invoke_handler(tauri::generate_handler![
            commander::host::commander_roots,
            commander::host::commander_list,
            commander::host::commander_mkdir,
            commander::host::commander_rename,
            commander::host::commander_trash,
            commander::host::commander_trash_plan,
            commander::host::commander_open,
            commander::host::commander_screenshot,
            commander::host::commander_copy,
            commander::host::commander_move,
            commander::host::commander_jobs,
            commander::host::commander_resolve,
            commander::host::commander_job_action,
            commander::host::commander_peers,
            commands::get_identity,
            commands::get_settings,
            commands::set_settings,
            commands::quit_app,
            agent::agent_status,
            agent::agent_send,
            agent::agent_confirm,
            agent::agent_reset,
            // 0.21.0 (the owner): the Stop button of every chat window.
            agent::agent_stop,
            commands::chat_send,
            commands::chat_history,
            // 0.21.0: the person here stops what this machine's agent asked
            // of another computer.
            commands::agent_remote_stop,
            commands::account_directory_machines,
            // 0.22.0 (the website client): the account's browsers — a list
            // of their own beside the machines'.
            commands::account_directory_browsers,
            swarm::swarm_status,
            // ADR-019: the account sign-in, sign-up and sign-out.
            swarm::account_login,
            swarm::account_signup,
            swarm::account_logout,
            // ADR-026: an update order for another machine of the account.
            swarm::account_order_update,
            // 0.21.0: take another computer off the account.
            swarm::account_remove_machine,
            // ADR-019, ADR-020: the account's chat — its room is the
            // account's own, started by the sign-in; there is no join by
            // hand and nothing to leave.
            human_chat::rooms_state,
            human_chat::rooms_send,
            human_chat::rooms_rotate,
            // A small file that arrived in the account's chat, saved to
            // Downloads on the person's press (2026-12-22).
            chat_files::rooms_file_save,
            commands::update_state,
            commands::update_check,
            commands::update_download,
            commands::update_install,
            commands::update_dismiss,
        ])
        .run(tauri::generate_context!())
        .expect("tauri shell run");
}

// ---------------------------------------------------------------------------
// Tray (ADR-006 always-ready)
// ---------------------------------------------------------------------------

fn setup_tray(app: tauri::AppHandle) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem};
    let open = MenuItem::with_id(&app, "open", "Open Deeparzak", true, None::<&str>)?;
    let quit = MenuItem::with_id(&app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(&app, &[&open, &quit])?;
    let tray = tauri::tray::TrayIconBuilder::with_id("main")
        .icon(app.default_window_icon().cloned().expect("app icon"))
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => {
                if let Some(window) = app.get_webview_window("shell") {
                    let _ = window.show();
                    let _ = window.set_focus();
                }
            }
            "quit" => {
                app.exit(0);
            }
            _ => {}
        })
        .build(&app)?;
    tray.set_tooltip(Some("Deeparzak — your agent on this machine"))?;
    Ok(())
}
