//! The Commander inside the app (ADR-025): what the window's commands
//! reach — the engine, the link to the relay, this computer's file
//! service — and what the app is told: events for the window, and audit
//! lines that carry names of operations and counts, never a path.
//!
//! A command's work is disks and the network, so it runs off the window's
//! own thread; what crosses the IPC is names, sizes and progress.

use super::direct::{Direct, DirectOptions};
use super::engine::{self, CopyArgs, Endpoint, Engine, Job, JobAction, LocalEndpoint};
use super::relay::{Link, LinkOptions, PeerEndpoint};
use super::service::FileService;
use super::{Listing, Resolution, Root, TrashOutcome, TrashPlan, local, now_ms};
use crate::agent::audit::{AuditEntry, AuditLog};
use crate::commands::AppServices;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager};

/// How another computer looks to the window right now.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerView {
    pub machine: String,
    pub state: String,
    pub detail: Option<String>,
}

/// What `commander_copy` and `commander_move` are asked (`args`).
#[derive(Clone, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyRequest {
    pub src_machine: Option<String>,
    pub src_paths: Vec<String>,
    pub dst_machine: Option<String>,
    pub dst_dir: String,
}

/// A computer counts as online in the account directory for this long
/// after its last heartbeat.
const SEEN_RECENTLY_MS: u64 = 10 * 60 * 1000;
const NOT_LINKED: &str =
    "The connection that reaches the other computers is not up yet (it follows the sign-in)";

/// The Commander, as the app holds it.
pub struct Host {
    app: AppHandle,
    engine: Arc<Engine>,
    /// The relay session, once a ticket could be had (it needs a sign-in).
    link: Mutex<Option<Arc<Link>>>,
    /// The direct endpoint (ADR-027), held beside the link and started
    /// with it: same tickets, same switch, same file service — the relay
    /// stays the always-works path; this is the fast one.
    direct: Mutex<Option<Arc<Direct>>>,
    /// The other computers' files: one endpoint each, kept while the link
    /// lives and used by every listing, verb and job to it.
    endpoints: Mutex<HashMap<String, Arc<PeerEndpoint>>>,
    /// What the link last said of a computer: a state and a line, by key.
    peers: Mutex<HashMap<String, (String, String)>>,
    /// The computers using this one's files right now (their keys).
    active: Mutex<Vec<String>>,
    /// Whether a thread is asking for the relay session (one at a time:
    /// two would end with two sessions for one computer).
    linking: AtomicBool,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn shown(why: String) -> String {
    match why.strip_prefix(engine::LINK) {
        Some(rest) => format!("The other computer is not answering ({rest})"),
        None => why,
    }
}

fn publish_jobs(app: &AppHandle) {
    if let Some(services) = app.try_state::<AppServices>() {
        let jobs = services.commander.engine.jobs();
        let _ = app.emit(super::COMMANDER_JOBS, jobs);
    }
}

/// The Commander as the app holds it, for the link's callbacks (they
/// outlive the call that made them, so they find it through the app).
fn with_host(app: &AppHandle, work: impl FnOnce(&Host)) {
    if let Some(services) = app.try_state::<AppServices>() {
        work(&services.commander);
    }
}

/// The bytes the relay knows a computer by: its installation id.
fn install_id_of(services: &AppServices, machine: &str) -> Result<[u8; 32], String> {
    let row = services
        .account_directory
        .machine_by_key(machine)
        .ok_or_else(|| "That computer is not in the account's list any more".to_owned())?;
    let id = super::relay::b58_decode(&row.installation_id)
        .ok_or_else(|| "That computer's id is not one this app can read".to_owned())?;
    id.try_into()
        .map_err(|_| "That computer's id is not one this app can read".to_owned())
}

/// Names a computer the relay introduced, from the account directory.
fn resolve(app: &AppHandle, install_id: &str) -> Option<(String, Option<String>)> {
    let services = app.try_state::<AppServices>()?;
    let row = services
        .account_directory
        .machines()
        .into_iter()
        .find(|row| row.installation_id == install_id)?;
    Some((row.key(), row.label))
}

/// Whether other computers may use this one's files (the Settings switch).
fn file_service_on(app: &AppHandle) -> bool {
    app.try_state::<AppServices>().is_some_and(|services| {
        // A lock that cannot be had says no: the switch is the one thing
        // between another computer and this one's files.
        services
            .store
            .lock()
            .map(|store| store.settings().file_service)
            .unwrap_or(false)
    })
}

/// Another computer's files: the one endpoint this app keeps to it, over
/// a direct connection where one serves and the relay's otherwise
/// (ADR-027). (A connection per call was what review found here once: a
/// handshake each time, and a pair left open at the relay each time.)
fn far(app: &AppHandle, machine: &str) -> Result<Arc<PeerEndpoint>, String> {
    let services = app
        .try_state::<AppServices>()
        .ok_or_else(|| "The app is not ready yet".to_owned())?;
    let target = install_id_of(&services, machine)?;
    let link = lock(&services.commander.link)
        .clone()
        .filter(|link| link.is_live())
        .ok_or_else(|| NOT_LINKED.to_owned())?;
    let direct = lock(&services.commander.direct)
        .clone()
        .ok_or_else(|| NOT_LINKED.to_owned())?;
    let mut kept = lock(&services.commander.endpoints);
    let stands = kept.get(machine).filter(|kept| {
        Arc::ptr_eq(&kept.link, &link)
            && Arc::ptr_eq(&kept.direct, &direct)
            && kept.target == target
    });
    if let Some(kept) = stands {
        return Ok(Arc::clone(kept));
    }
    // A connection to what is no longer that computer (or over a link that
    // was replaced) is let go by the exchange itself.
    let made = PeerEndpoint::new(link, direct, target);
    kept.insert(machine.to_owned(), Arc::clone(&made));
    Ok(made)
}

fn call(app: &AppHandle, machine: &str, op: &str, args: Value) -> Result<Value, String> {
    far(app, machine)?.rpc()?.call(op, args).map_err(shown)
}

/// Answers the endpoints a job works with: this computer's, or another's
/// through the relay.
fn endpoint_for(app: AppHandle) -> engine::EndpointFor {
    Arc::new(move |machine: Option<&str>| match machine {
        None => Ok(Arc::new(LocalEndpoint) as Arc<dyn Endpoint>),
        Some(key) => {
            // Only "not linked yet" is worth a job's waiting. Anything else
            // (a computer no longer in the account) is said as it is.
            let endpoint = match far(&app, key) {
                Ok(endpoint) => endpoint,
                Err(why) if why == NOT_LINKED => return Err(engine::link_error(&why)),
                Err(why) => return Err(why),
            };
            Ok(endpoint as Arc<dyn Endpoint>)
        }
    })
}

/// One round of asking for both paths (ADR-027): the direct endpoint
/// first — its candidates into `direct_made` before the link is started,
/// so the service the session's first connection builds finds them —
/// then the relay link REGARDLESS, the always-works path: neither waits
/// for the other. A direct endpoint that cannot be paired with a link is
/// stopped again and the holder emptied (nothing of the fast path
/// outlives its relay session, and no socket or thread of it leaks
/// through an outage); a link that comes up without a direct endpoint
/// leaves the asking to the next round. Answers what is up now.
fn ask_for_both<T>(
    direct_made: &Arc<Mutex<Option<Arc<Direct>>>>,
    held: Option<Arc<Direct>>,
    make_direct: impl FnOnce() -> Result<Arc<Direct>, String>,
    make_link: impl FnOnce() -> Result<T, String>,
) -> (Option<Arc<Direct>>, Result<T, String>) {
    let mut held = held;
    if held.is_none()
        && let Ok(made) = make_direct()
    {
        *lock(direct_made) = Some(Arc::clone(&made));
        held = Some(made);
    }
    match make_link() {
        Ok(link) => (held, Ok(link)),
        Err(why) => {
            if let Some(direct) = held.take() {
                direct.stop();
            }
            *lock(direct_made) = None;
            (None, Err(why))
        }
    }
}

impl Host {
    pub fn start(app: AppHandle) -> Result<Arc<Self>, String> {
        let dir = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("The app's data folder: {e}"))?
            .join("commander")
            .join("jobs");
        // The Commander's folder must not keep the whole app from starting
        // (the sign-in and the agent do not need it): where it cannot be,
        // the jobs live in a temporary folder for this run — they resume
        // after a lost connection as ever, only not after a restart.
        let on_change = || {
            let notifier = Arc::new(app.clone());
            let on_change: Arc<dyn Fn() + Send + Sync> = Arc::new(move || publish_jobs(&notifier));
            on_change
        };
        let engine = Engine::new(dir, endpoint_for(app.clone()), on_change()).or_else(|first| {
            let spare =
                std::env::temp_dir().join(format!("deeparzak-commander-{}", std::process::id()));
            eprintln!(
                "[commander] its own folder could not be used ({first}); this run keeps its jobs in a temporary folder"
            );
            Engine::new(spare, endpoint_for(app.clone()), on_change())
        })?;
        let host = Arc::new(Self {
            app,
            engine,
            link: Mutex::new(None),
            direct: Mutex::new(None),
            endpoints: Mutex::new(HashMap::new()),
            peers: Mutex::new(HashMap::new()),
            active: Mutex::new(Vec::new()),
            linking: AtomicBool::new(false),
        });
        let starter = Arc::clone(&host);
        std::thread::spawn(move || starter.keep_linked());
        Ok(host)
    }

    /// Asks for the relay session and the direct endpoint until both are
    /// up (both need a ticket, so both need a sign-in). The two askings
    /// are independent — the relay is the always-works path and never
    /// waits for the fast one, which is asked for again on its own while
    /// the relay's asking goes on. From there the link keeps itself up,
    /// and the direct endpoint listens for as long as the app runs — the
    /// account session guards its door, exactly as it guards the relay's.
    /// One thread asks at a time.
    fn keep_linked(self: Arc<Self>) {
        if self.linking.swap(true, Ordering::SeqCst) {
            return;
        }
        // The file service the handler builds answers the direct path's
        // candidates, and the endpoint that lists them is made only after
        // the options are: this holder joins them — filled the moment an
        // endpoint starts, emptied when its round ends without a link.
        let direct_made = Arc::new(Mutex::new(None::<Arc<Direct>>));
        let mut direct: Option<Arc<Direct>> = None;
        loop {
            // Both up: the host holds them, and the asking ends (the link
            // keeps itself up from here).
            let link_live = || lock(&self.link).as_ref().is_some_and(|link| link.is_live());
            if let Some(direct) = direct.as_ref()
                && link_live()
            {
                *lock(&self.direct) = Some(Arc::clone(direct));
                break;
            }
            let Ok((link_options, direct_options)) = self.options(&direct_made) else {
                std::thread::sleep(Duration::from_secs(10));
                continue;
            };
            let live = lock(&self.link).clone().filter(|link| link.is_live());
            let (made, link) = ask_for_both(
                &direct_made,
                direct.take(),
                || Direct::start(direct_options),
                || match live {
                    // A live session is the link's answer for this round:
                    // asking again would start a second one.
                    Some(link) => Ok(link),
                    None => Link::start(link_options),
                },
            );
            direct = made;
            if let Ok(link) = link {
                *lock(&self.link) = Some(Arc::clone(&link));
                if direct.is_some() {
                    // Both came up: the loop's next look breaks.
                    continue;
                }
            }
            std::thread::sleep(Duration::from_secs(10));
        }
        self.linking.store(false, Ordering::SeqCst);
    }

    /// The options of both paths, from the same sources (ADR-027): the
    /// relay's link and the direct endpoint answer the same tickets, the
    /// same Settings switch and the same file service. `direct_made` is
    /// where the handler finds the direct endpoint once it exists, for
    /// the candidates its proposals answer with.
    fn options(
        &self,
        direct_made: &Arc<Mutex<Option<Arc<Direct>>>>,
    ) -> Result<(Arc<LinkOptions>, DirectOptions), String> {
        let (app, audited) = (self.app.clone(), self.app.clone());
        let identity = crate::swarm::commander_identity()?;
        let keys = super::relay::TICKET_KEYS.to_vec();
        let ticket: Arc<dyn Fn() -> Result<(String, super::relay::Ticket), String> + Send + Sync> =
            Arc::new(crate::swarm::relay_ticket);
        let resolve: super::relay::Resolve = Arc::new(move |id: &str| resolve(&app, id));
        let accepts: Arc<dyn Fn(&super::relay::Peer) -> bool + Send + Sync> = {
            let app = self.app.clone();
            Arc::new(move |_| file_service_on(&app))
        };
        // What this computer does for another is audited as it happens,
        // under that computer: the operation's name and how it went,
        // nothing more.
        let handler: super::relay::ServiceFor = {
            let (audited, switch, direct_made) =
                (audited.clone(), self.app.clone(), Arc::clone(direct_made));
            Arc::new(move |peer: &super::relay::Peer| {
                let who = peer.machine.clone().unwrap_or_else(|| "unknown".to_owned());
                let (audited, switch, direct_made) =
                    (audited.clone(), switch.clone(), Arc::clone(&direct_made));
                FileService::with_addresses(
                    Arc::new(move |action: &str, outcome: &str| {
                        AuditLog::shared(&audited).record(AuditEntry::new(
                            &format!("peer-commander:{who}"),
                            "commander",
                            action,
                            outcome,
                        ));
                    }),
                    // Asked at every call, not only when a connection
                    // is offered: one that was open when the switch
                    // went off stops serving at that moment — and so
                    // does one that was open when the account session
                    // ended (the direct path is cut with the relay's,
                    // ADR-027).
                    Some(Arc::new(move || {
                        file_service_on(&switch) && crate::swarm::commander_signed_in()
                    })),
                    // The picture the screenshot button asks for: the
                    // same one this machine's own agent takes.
                    Some(Arc::new(|| {
                        crate::agent::localdesktop::screenshot()
                            .map(|shot| (shot.space.width, shot.space.height, shot.jpeg))
                    })),
                    // The direct path's candidates (ADR-027), once the
                    // endpoint that lists them exists.
                    lock(&direct_made).clone().map(|direct| {
                        Arc::new(move || direct.addresses())
                            as Arc<dyn Fn() -> Vec<std::net::SocketAddr> + Send + Sync>
                    }),
                )
            })
        };
        let signed_in: Arc<dyn Fn() -> bool + Send + Sync> =
            Arc::new(crate::swarm::commander_signed_in);
        // The same sign and the same audit line on both paths (ADR-025,
        // ADR-027): a direct session shows and is said exactly as a
        // relayed one is.
        let remote_active: super::relay::RemoteActive = {
            let app = self.app.clone();
            Arc::new(move |peer| with_host(&app, |host| host.remote_active(peer)))
        };
        let session_ended: super::relay::SessionEnded = {
            let app = self.app.clone();
            Arc::new(move |peer, tally| {
                let who = peer.machine.as_deref().unwrap_or("unknown");
                AuditLog::shared(&app).record(AuditEntry::new(
                    &format!("peer-commander:{who}"),
                    "commander",
                    "session-ended",
                    tally,
                ));
            })
        };
        let link = Arc::new(LinkOptions {
            keys: keys.clone(),
            identity: identity.clone(),
            ticket: Arc::clone(&ticket),
            resolve: Arc::clone(&resolve),
            accepts: Arc::clone(&accepts),
            handler: Arc::clone(&handler),
            remote_active: Arc::clone(&remote_active),
            session_ended: Arc::clone(&session_ended),
            peer_state: Arc::new({
                let app = self.app.clone();
                move |machine, state, detail| {
                    with_host(&app, |host| host.peer_state(machine, state, detail))
                }
            }),
            // The relay session follows the account session: signed out,
            // it ends, with every connection through it.
            signed_in: Arc::clone(&signed_in),
            patience: super::relay::Patience::default(),
        });
        let direct = DirectOptions {
            keys,
            identity,
            ticket,
            resolve,
            accepts,
            handler,
            remote_active,
            session_ended,
            // And the direct endpoint follows the account session the same
            // way: signed out, no ticket can be had, so no caller is taken.
            signed_in,
        };
        Ok((link, direct))
    }

    /// Another computer started (or stopped) using this one's files.
    fn remote_active(&self, peer: Option<&super::relay::Peer>) {
        let key = peer
            .and_then(|peer| peer.machine.clone())
            .unwrap_or_else(|| "unknown".to_owned());
        if peer.is_some() {
            lock(&self.active).push(key.clone());
            AuditLog::shared(&self.app).record(AuditEntry::new(
                &format!("peer-commander:{key}"),
                "commander",
                "session-started",
                "ok",
            ));
        } else {
            // One session of that computer ended: another still open keeps
            // the sign on.
            let mut active = lock(&self.active);
            if let Some(one) = active.iter().position(|held| *held == key) {
                active.remove(one);
            }
        }
        let active = lock(&self.active).last().cloned();
        let _ = self.app.emit(
            super::COMMANDER_REMOTE_ACTIVE,
            json!({ "active": active.is_some(), "from": active }),
        );
    }

    fn peer_state(&self, machine: &str, state: &str, detail: &str) {
        lock(&self.peers).insert(machine.to_owned(), (state.to_owned(), detail.to_owned()));
        let _ = self.app.emit(
            super::COMMANDER_PEER,
            PeerView {
                machine: machine.to_owned(),
                state: state.to_owned(),
                detail: (!detail.is_empty()).then(|| detail.to_owned()),
            },
        );
    }

    /// Every other computer of the account, as far as the link knows.
    fn peers(&self) -> Vec<PeerView> {
        let Some(services) = self.app.try_state::<AppServices>() else {
            return Vec::new();
        };
        let known = lock(&self.peers).clone();
        let now = now_ms();
        services
            .account_directory
            .machines()
            .iter()
            .filter(|row| !row.is_self && row.addressable())
            .map(|row| {
                let key = row.key();
                let (state, detail) = known
                    .get(&key)
                    .cloned()
                    .unwrap_or_else(|| ("idle".to_owned(), String::new()));
                // Signed in to the account, not on the relay: most likely a
                // Deeparzak from before the Commander (said as a likelihood,
                // not a fact — one that has not reached the relay yet looks
                // the same).
                let seen = row
                    .last_seen_at_ms
                    .is_some_and(|seen| now.saturating_sub(seen) < SEEN_RECENTLY_MS);
                let (state, detail) = if state == "offline" && seen {
                    (
                        "old-app".to_owned(),
                        "It is signed in to this account, but not reachable through the relay: its Deeparzak may be from before the Commander".to_owned(),
                    )
                } else {
                    (state, detail)
                };
                PeerView {
                    machine: key,
                    state,
                    detail: (!detail.is_empty()).then_some(detail),
                }
            })
            .collect()
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| format!("The work did not finish: {e}"))?
}

fn from<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|_| "The other computer's answer was not understood".to_owned())
}

#[tauri::command]
pub async fn commander_roots(machine: Option<String>, app: AppHandle) -> Result<Vec<Root>, String> {
    blocking(move || match machine.as_deref() {
        None => Ok(local::roots()),
        Some(key) => call(&app, key, "roots", json!({})).and_then(from),
    })
    .await
}

#[tauri::command]
pub async fn commander_list(
    path: String,
    machine: Option<String>,
    app: AppHandle,
) -> Result<Listing, String> {
    blocking(move || match machine.as_deref() {
        None => local::list(&path),
        Some(key) => call(&app, key, "list", json!({ "path": path })).and_then(from),
    })
    .await
}

#[tauri::command]
pub async fn commander_mkdir(
    path: String,
    machine: Option<String>,
    app: AppHandle,
) -> Result<String, String> {
    blocking(move || match machine.as_deref() {
        None => local::mkdir_p(&path),
        Some(key) => call(&app, key, "mkdir", json!({ "path": path })).and_then(from),
    })
    .await
}

#[tauri::command]
pub async fn commander_rename(
    path: String,
    new_name: String,
    machine: Option<String>,
    app: AppHandle,
) -> Result<String, String> {
    blocking(move || match machine.as_deref() {
        None => local::rename(&path, &new_name),
        Some(key) => call(
            &app,
            key,
            "rename",
            json!({ "path": path, "newName": new_name }),
        )
        .and_then(from),
    })
    .await
}

#[tauri::command]
pub async fn commander_trash(
    paths: Vec<String>,
    machine: Option<String>,
    app: AppHandle,
) -> Result<TrashOutcome, String> {
    blocking(move || match machine.as_deref() {
        None => local::trash(&paths),
        Some(key) => call(&app, key, "trash", json!({ "paths": paths })).and_then(from),
    })
    .await
}

/// What a Recycle Bin call WOULD do: how many would be recycled, how many
/// deleted for good (their drive's Recycle Bin is turned off) — asked
/// before anything is, so the question can say it in true words (the
/// owner, 2026-12-22: delete anyway where the Bin is off — said so).
#[tauri::command]
pub async fn commander_trash_plan(
    paths: Vec<String>,
    machine: Option<String>,
    app: AppHandle,
) -> Result<TrashPlan, String> {
    blocking(move || match machine.as_deref() {
        None => local::trash_plan(&paths),
        Some(key) => call(&app, key, "trashPlan", json!({ "paths": paths })).and_then(from),
    })
    .await
}

/// This computer only: opens what the pane shows with whatever Windows
/// opens it with — that path exactly.
#[tauri::command]
pub async fn commander_open(path: String) -> Result<(), String> {
    blocking(move || local::open(&path)).await
}

/// The screenshot button (the owner, 2026-12-21): a picture of the
/// selected computer — this one's taken here, another one's over the
/// sealed channel, the same connection the Commander's files travel —
/// kept under the temp folder and opened with whatever Windows opens
/// pictures with, the moment it arrives.
#[tauri::command]
pub async fn commander_screenshot(machine: Option<String>, app: AppHandle) -> Result<(), String> {
    blocking(move || {
        let jpeg = match machine.as_deref() {
            None => crate::agent::localdesktop::screenshot().map(|shot| shot.jpeg),
            Some(key) => far(&app, key)?
                .rpc()?
                .call_with("screenshot", json!({}), Vec::new())
                .map(|(_, data)| data)
                .map_err(shown),
        }?;
        let folder = std::env::temp_dir().join("deeparzak-shots");
        std::fs::create_dir_all(&folder)
            .map_err(|e| format!("The picture could not be kept: {e}"))?;
        let at = folder.join(format!("deeparzak-screenshot-{}.jpg", super::now_ms()));
        std::fs::write(&at, &jpeg).map_err(|e| format!("The picture could not be kept: {e}"))?;
        local::open(&at.to_string_lossy())
    })
    .await
}

fn start_job(
    app: AppHandle,
    kind: engine::JobKind,
    request: CopyRequest,
) -> Result<String, String> {
    let services = app
        .try_state::<AppServices>()
        .ok_or_else(|| "The app is not ready yet".to_owned())?;
    services
        .commander
        .engine
        .copy(CopyArgs {
            kind,
            src_machine: request.src_machine,
            src_paths: request.src_paths,
            dst_machine: request.dst_machine,
            dst_dir: request.dst_dir,
        })
        .map_err(|why| {
            if why.starts_with(engine::LINK) {
                NOT_LINKED.to_owned()
            } else {
                shown(why)
            }
        })
}

#[tauri::command]
pub async fn commander_copy(args: CopyRequest, app: AppHandle) -> Result<String, String> {
    blocking(move || start_job(app, engine::JobKind::Copy, args)).await
}

#[tauri::command]
pub async fn commander_move(args: CopyRequest, app: AppHandle) -> Result<String, String> {
    blocking(move || start_job(app, engine::JobKind::Move, args)).await
}

#[tauri::command]
pub async fn commander_jobs(app: AppHandle) -> Result<Vec<Job>, String> {
    blocking(move || {
        app.try_state::<AppServices>()
            .map(|services| services.commander.engine.jobs())
            .ok_or_else(|| "The app is not ready yet".to_owned())
    })
    .await
}

#[tauri::command]
pub async fn commander_resolve(
    job_id: String,
    resolution: Resolution,
    apply_to_all: bool,
    app: AppHandle,
) -> Result<(), String> {
    blocking(move || {
        app.try_state::<AppServices>()
            .ok_or_else(|| "The app is not ready yet".to_owned())?
            .commander
            .engine
            .resolve(&job_id, resolution, apply_to_all)
    })
    .await
}

#[tauri::command]
pub async fn commander_job_action(
    job_id: String,
    action: JobAction,
    app: AppHandle,
) -> Result<(), String> {
    blocking(move || {
        app.try_state::<AppServices>()
            .ok_or_else(|| "The app is not ready yet".to_owned())?
            .commander
            .engine
            .action(&job_id, action)
    })
    .await
}

#[tauri::command]
pub async fn commander_peers(app: AppHandle) -> Result<Vec<PeerView>, String> {
    blocking(move || {
        app.try_state::<AppServices>()
            .map(|services| services.commander.peers())
            .ok_or_else(|| "The app is not ready yet".to_owned())
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::relay::Ticket;
    use ed25519_dalek::{Signer, SigningKey};

    /// The account server's signing key for the tests, and the list the
    /// apps trust.
    fn keys() -> (SigningKey, Vec<(u8, [u8; 32])>) {
        let signing = SigningKey::from_bytes(&[7u8; 32]);
        let mut public = [0u8; 32];
        public.copy_from_slice(&signing.verifying_key().to_bytes());
        (signing, vec![(1, public)])
    }

    /// A ticket the way the account server makes it, for the tests' one
    /// account.
    fn ticket_of(signing: &SigningKey, public_key: [u8; 32]) -> Ticket {
        let mut head = [0u8; 80];
        head[..4].copy_from_slice(b"DZT1");
        head[4] = 1;
        head[8..24].copy_from_slice(&[5u8; 16]);
        head[24..56].copy_from_slice(&public_key);
        head[56..64].copy_from_slice(&(now_ms() + 600_000).to_le_bytes());
        head[64..80].copy_from_slice(&[3u8; 16]);
        let mut bytes = head.to_vec();
        bytes.extend_from_slice(&signing.sign(&head).to_bytes());
        Ticket::from_bytes(&bytes).expect("a ticket")
    }

    /// One computer's direct endpoint for the wiring's tests.
    fn direct_of(
        seed: u8,
        signing: &Arc<SigningKey>,
        keys: Vec<(u8, [u8; 32])>,
    ) -> Result<Arc<Direct>, String> {
        let identity = super::super::relay::Identity::from_seed(&[seed; 32]);
        let (signing, public_key) = (Arc::clone(signing), identity.public_key);
        Direct::start(DirectOptions {
            keys,
            identity,
            ticket: Arc::new(move || {
                Ok((
                    "the origin is the relay's business".to_owned(),
                    ticket_of(&signing, public_key),
                ))
            }),
            resolve: Arc::new(|_: &str| None),
            handler: Arc::new(|_| FileService::new(Arc::new(|_, _| {}))),
            accepts: Arc::new(|_| true),
            remote_active: Arc::new(|_| {}),
            session_ended: Arc::new(|_, _| {}),
            signed_in: Arc::new(|| true),
        })
    }

    /// A candidate a computer on this same machine can dial at one
    /// endpoint: its IPv4 port on the loopback address.
    fn loopback_of(direct: &Direct) -> Option<std::net::SocketAddr> {
        let port = direct
            .addresses()
            .into_iter()
            .find(|at| at.is_ipv4())?
            .port();
        Some(std::net::SocketAddr::new(
            std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            port,
        ))
    }

    /// The wiring's partial failure (ADR-027): a relay origin that
    /// refuses must not leave the direct endpoint running — the link is
    /// the always-works path, and nothing of the fast path outlives its
    /// relay session — while the next round, with the relay answering,
    /// brings both up. And the direct endpoint's own failure blocks
    /// nothing: the link comes up regardless.
    #[test]
    fn a_direct_endpoint_without_its_link_is_stopped_and_asked_for_again() {
        let (signing, keys) = keys();
        let signing = Arc::new(signing);
        // One direct endpoint, up and answering at its port.
        let direct = direct_of(81, &signing, keys.clone()).expect("the direct endpoint");
        let Some(at) = loopback_of(&direct) else {
            eprintln!("SKIPPED: this machine offered no IPv4 candidate to dial");
            return;
        };
        let theirs = ticket_of(
            &signing,
            super::super::relay::Identity::from_seed(&[81; 32]).public_key,
        );
        let probe = direct_of(82, &signing, keys.clone()).expect("the probe");
        probe
            .connect(&theirs, &[at])
            .expect("the endpoint answers while it runs");
        // One round whose link cannot be had: the direct endpoint is
        // stopped — its port no longer answers — and the holder is
        // emptied.
        let made = Arc::new(Mutex::new(None::<Arc<Direct>>));
        let (held, link) = ask_for_both(
            &made,
            Some(Arc::clone(&direct)),
            || panic!("a held endpoint is not asked for again"),
            || Err::<Arc<Direct>, _>("the relay origin refused the session".to_owned()),
        );
        assert!(held.is_none(), "the direct endpoint was stopped, not kept");
        assert!(link.is_err());
        assert!(lock(&made).is_none(), "the holder was emptied");
        let why = match probe.connect(&theirs, &[at]) {
            Err(why) => why,
            Ok(_) => panic!("the stopped endpoint's port no longer answers"),
        };
        assert!(why.contains("No direct connection"), "{why}");
        // The next round, with the relay answering: both are up and the
        // holder is filled.
        let (held, link) = ask_for_both(
            &made,
            None,
            || direct_of(83, &signing, keys.clone()),
            || Ok("the relay session"),
        );
        assert!(held.is_some(), "the direct endpoint came up");
        assert_eq!(link.expect("the link came up"), "the relay session");
        assert!(lock(&made).is_some());
        // And a round whose direct endpoint fails blocks nothing: the
        // link is the always-works path, whatever the fast one does.
        let (held, link) = ask_for_both(
            &Arc::new(Mutex::new(None)),
            None,
            || Err("no socket could be bound".to_owned()),
            || Ok("the relay session"),
        );
        assert!(held.is_none());
        assert_eq!(
            link.expect("the link came up regardless"),
            "the relay session"
        );
    }

    #[test]
    fn the_commander_s_settings_patch_and_request_are_camel_case_on_the_wire() {
        let request: CopyRequest = serde_json::from_value(json!({
            "srcMachine": "a", "srcPaths": ["C:/one"], "dstMachine": null, "dstDir": "C:/two"
        }))
        .expect("the request");
        assert_eq!(request.src_machine.as_deref(), Some("a"));
        assert!(request.dst_machine.is_none());
        let wire = serde_json::to_value(&request).expect("serialized");
        assert_eq!(wire["srcPaths"], json!(["C:/one"]));
        assert_eq!(wire["dstDir"], json!("C:/two"));
        let view = PeerView {
            machine: "m".to_owned(),
            state: "old-app".to_owned(),
            detail: None,
        };
        assert_eq!(
            serde_json::to_value(&view).expect("serialized"),
            json!({ "machine": "m", "state": "old-app", "detail": null })
        );
    }

    #[test]
    fn the_link_s_error_is_said_in_words() {
        assert_eq!(
            shown(engine::link_error("not now")),
            "The other computer is not answering (not now)"
        );
        assert_eq!(shown("access is denied".to_owned()), "access is denied");
    }
}
