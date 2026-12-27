//! The Commander's jobs (ADR-025): a copy or a move of files and folders
//! from one machine's files to another's — this computer's disk both
//! times, or another computer's file service behind the same traits.
//!
//! Completing matters more than speed (the owner's words), so a job:
//!
//! * notes every file it finishes, and resumes after a pause, a lost
//!   connection, a closed app or a restart — a file half received is
//!   finished from its journal, and begun again only when its source
//!   changed meanwhile;
//! * overwrites nothing it was not told to: a name already at the
//!   destination waits for a decision (overwrite, keep both, skip — once,
//!   or for the rest of the job);
//! * moves a file's source only after its copy is verified and under its
//!   final name;
//! * goes on past a file that fails, and says which at the end (it stops
//!   after twenty in a row: something is wrong with the disk or the
//!   network then, not with one file).

use super::local::{self, SEP};
use super::transfer::{
    self, ChunkReader, LocalReader, OpenedRead, READERS, Receive, Sink, WRITERS,
};
use super::{Kind, Listing, Resolution, Stat, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, Weak, mpsc};
use std::time::{Duration, Instant};

/// How every error of the link to another machine starts: the job waits
/// for the machine and carries on, instead of failing the file.
pub const LINK: &str = "connection: ";

/// The error of a machine that is not answering now.
pub fn link_error(what: &str) -> String {
    format!("{LINK}{what}")
}

pub fn is_link(what: &str) -> bool {
    what.starts_with(LINK)
}

/// A machine's files, as a job needs them. Every refusal is in words.
pub trait Endpoint: Send + Sync {
    fn stat(&self, path: &str) -> Result<Option<Stat>, String>;
    fn list(&self, dir: &str) -> Result<Listing, String>;
    fn ensure_dir(&self, path: &str) -> Result<(), String>;
    fn remove_file(&self, path: &str) -> Result<(), String>;
    fn remove_dir_if_empty(&self, path: &str) -> Result<(), String>;
    fn open_read(&self, path: &str) -> Result<(Arc<dyn ChunkReader>, OpenedRead), String>;
    /// Prepares to receive a file of `size` bytes (its source last
    /// modified at `mtime_ms`) under the name `path`; answers the chunks
    /// still needed.
    fn open_write(
        &self,
        path: &str,
        size: u64,
        mtime_ms: u64,
        job: &str,
    ) -> Result<(Arc<dyn Sink>, Vec<usize>), String>;
    /// Removes what a cancelled job left of a file it was receiving.
    fn discard(&self, path: &str, job: &str) -> Result<(), String>;
    /// Whether the machine answers now (a refusal starts with [`LINK`]).
    fn ping(&self) -> Result<(), String>;
    /// Which path a connection freshly made to this machine would use
    /// (ADR-027): `None` for this computer, `"relay"` or `"direct"` for
    /// another. A job says the word of the endpoint it opens a file
    /// through, so the row can say which way a copy goes.
    fn via(&self) -> Option<&'static str>;
}

/// This computer.
pub struct LocalEndpoint;

impl Endpoint for LocalEndpoint {
    fn stat(&self, path: &str) -> Result<Option<Stat>, String> {
        local::stat(path)
    }

    fn list(&self, dir: &str) -> Result<Listing, String> {
        local::list(dir)
    }

    fn ensure_dir(&self, path: &str) -> Result<(), String> {
        local::ensure_dir(path)
    }

    fn remove_file(&self, path: &str) -> Result<(), String> {
        local::remove_file(path)
    }

    fn remove_dir_if_empty(&self, path: &str) -> Result<(), String> {
        local::remove_dir_if_empty(path)
    }

    fn open_read(&self, path: &str) -> Result<(Arc<dyn ChunkReader>, OpenedRead), String> {
        let (reader, opened) = LocalReader::open(path)?;
        Ok((reader, opened))
    }

    fn open_write(
        &self,
        path: &str,
        size: u64,
        mtime_ms: u64,
        job: &str,
    ) -> Result<(Arc<dyn Sink>, Vec<usize>), String> {
        let (sink, missing) = Receive::open(path, size, mtime_ms, job)?;
        Ok((Arc::new(sink), missing))
    }

    fn discard(&self, path: &str, job: &str) -> Result<(), String> {
        transfer::discard_partial(path, job)
    }

    fn ping(&self) -> Result<(), String> {
        Ok(())
    }

    fn via(&self) -> Option<&'static str> {
        None
    }
}

// ---------------------------------------------------------------------------
// what the window sees
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobKind {
    Copy,
    Move,
}

impl JobKind {
    fn verb(self) -> &'static str {
        match self {
            JobKind::Copy => "copied",
            JobKind::Move => "moved",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobState {
    Queued,
    Connecting,
    Scanning,
    Transferring,
    Verifying,
    Waiting,
    Paused,
    Done,
    Failed,
    Cancelled,
}

impl JobState {
    pub fn is_running(self) -> bool {
        matches!(
            self,
            JobState::Queued
                | JobState::Connecting
                | JobState::Scanning
                | JobState::Transferring
                | JobState::Verifying
                | JobState::Waiting
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum JobAction {
    Pause,
    Resume,
    Cancel,
    Retry,
    Remove,
}

/// A name that is already at the destination, waiting for a decision.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    pub id: String,
    pub rel_path: String,
    pub size_bytes: u64,
    /// The file already at the destination: its size (the one fact about
    /// what would be overwritten).
    #[serde(default)]
    pub existing_bytes: Option<u64>,
    pub src_modified_ms: u64,
    pub dst_modified_ms: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Job {
    pub id: String,
    pub kind: JobKind,
    pub src_machine: Option<String>,
    pub dst_machine: Option<String>,
    pub state: JobState,
    /// The paths the job was given (shown in the list of transfers).
    pub items: Vec<String>,
    pub dst_dir: String,
    /// Files found so far (a job counts while it goes).
    pub total_files: u64,
    pub done_files: u64,
    pub total_bytes: u64,
    pub done_bytes: u64,
    pub rate_bytes_per_sec: u64,
    /// The file being copied, relative to what the job was given.
    pub current: Option<String>,
    /// Which way a copy to or from another computer travels (ADR-027):
    /// `direct` or `relay`, said per file — a file in flight finishes on
    /// the path it began on. `None` for this computer, for a record made
    /// before the field was, and for a word a record of another time
    /// carries ([`path_word`]).
    #[serde(default, deserialize_with = "path_word")]
    pub via: Option<Via>,
    pub error: Option<String>,
    pub created_ms: u64,
    pub conflicts: Vec<Conflict>,
}

/// What a new job is asked to do. `machine` is a machine key of the
/// account directory; `None` is this computer.
#[derive(Clone, Debug)]
pub struct CopyArgs {
    pub kind: JobKind,
    pub src_machine: Option<String>,
    pub src_paths: Vec<String>,
    pub dst_machine: Option<String>,
    pub dst_dir: String,
}

/// Which way a copy to another computer travels (ADR-027): one of the two
/// words, held as the literal it is. The wire and the record carry it as
/// plain text; a word this app does not know — a record from another
/// time — reads back as none at all. (A bare `&'static str` field cannot
/// be derived back, so the word is its own small type.)
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct Via(pub &'static str);

/// The job's path word as the record carries it (plain text) back into
/// the job: the words this app knows read as themselves, and anything
/// else — null, a missing field, a word from a record of another time —
/// reads as no word at all, as the field's doc promises.
fn path_word<'de, D>(asked: D) -> Result<Option<Via>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Ok(match Option::<String>::deserialize(asked)?.as_deref() {
        Some("direct") => Some(Via("direct")),
        Some("relay") => Some(Via("relay")),
        _ => None,
    })
}

/// A job as it is kept on disk between runs.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Record {
    info: Job,
    src_paths: Vec<String>,
    /// The files finished, by path relative to what the job was given.
    done: Vec<String>,
    /// The files met so far, and the bytes of each (none until opened): the
    /// job's totals come from it, so a turn taken again counts nothing twice.
    #[serde(default)]
    counted: BTreeMap<String, u64>,
    /// The decision given "for all the rest".
    policy: Option<Resolution>,
    /// The destination paths whose partial copy may be on disk.
    partials: Vec<String>,
}

// ---------------------------------------------------------------------------
// the engine
// ---------------------------------------------------------------------------

/// Answers the endpoint of a machine (`None`: this computer). A machine
/// that is not in the account any more is a refusal; one that is not
/// answering yet answers an endpoint whose calls refuse with [`LINK`].
pub type EndpointFor = Arc<dyn Fn(Option<&str>) -> Result<Arc<dyn Endpoint>, String> + Send + Sync>;

struct Control {
    /// Pause or cancel was asked: the job's thread ends its turn.
    stopping: AtomicBool,
    /// What `stopping` means: cancelled (`false`: paused).
    cancelled: AtomicBool,
    running: AtomicBool,
    /// The job stopped itself (too many files failed in a row).
    abort: Mutex<Option<String>>,
}

impl Control {
    fn stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

struct SlotState {
    info: Job,
    src_paths: Vec<String>,
    done: HashSet<String>,
    /// The files met, and the bytes of each that are in the total.
    counted: BTreeMap<String, u64>,
    policy: Option<Resolution>,
    partials: Vec<String>,
    /// The answer to a waiting conflict.
    resolution: Option<(Resolution, bool)>,
    conflict_seq: u32,
    /// Finished files' bytes; the file being received adds its own.
    done_bytes: u64,
    file_bytes: AtomicU64,
    failures: Vec<(String, String)>,
    streak: usize,
    last_publish: Instant,
    /// When the record was last written by a walk (one that ends a turn
    /// is written at once, whatever this says).
    last_persist: Option<Instant>,
    /// When the rate was last measured, the bytes then, the rate.
    rate: (Instant, u64, u64),
}

struct JobSlot {
    state: Mutex<SlotState>,
    ctl: Arc<Control>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl JobSlot {
    fn with<R>(&self, f: impl FnOnce(&mut SlotState) -> R) -> R {
        f(&mut lock(&self.state))
    }

    fn job(&self) -> Job {
        let mut state = lock(&self.state);
        let now = Instant::now();
        let done_bytes = state
            .done_bytes
            .saturating_add(state.file_bytes.load(Ordering::Relaxed));
        let rate = if now.duration_since(state.rate.0).as_secs_f64() >= 1.0 {
            let fresh = ((done_bytes.saturating_sub(state.rate.1)) as f64
                / now.duration_since(state.rate.0).as_secs_f64()) as u64;
            state.rate = (now, done_bytes, fresh);
            fresh
        } else {
            state.rate.2
        };
        let mut info = state.info.clone();
        info.done_bytes = done_bytes;
        info.rate_bytes_per_sec = rate;
        info
    }
}

/// Ends a job's turn as its thread ends — by a panic too — so that a job
/// is never left "running" with no thread behind it (it could then be
/// neither paused nor removed).
struct Tidy {
    engine: Arc<Engine>,
    slot: Arc<JobSlot>,
}

impl Drop for Tidy {
    fn drop(&mut self) {
        let panicked = std::thread::panicking();
        self.slot.ctl.running.store(false, Ordering::SeqCst);
        self.slot.ctl.stopping.store(false, Ordering::SeqCst);
        if panicked && self.slot.with(|s| s.info.state.is_running()) {
            self.slot.with(|s| {
                s.info.state = JobState::Paused;
                s.info.error =
                    Some("The transfer stopped unexpectedly; it can be resumed".to_owned());
                s.info.current = None;
                s.file_bytes.store(0, Ordering::Relaxed);
            });
            self.engine.persist(&self.slot);
        }
        self.engine.publish();
    }
}

/// An id this engine makes: `j` and the time in milliseconds, a dash, and
/// a number. It is a file's name of its own, so one that is anything else
/// is never used as such.
fn safe_id(id: &str) -> bool {
    let digits = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
    let mut parts = id.splitn(2, '-');
    parts
        .next()
        .is_some_and(|head| head.strip_prefix('j').is_some_and(digits))
        && parts.next().is_some_and(digits)
}

/// How one step of a job ended.
/// A file opened both ways: its reader, its sink, the chunks still needed.
type Opened = (
    (Arc<dyn ChunkReader>, OpenedRead),
    Arc<dyn Sink>,
    Vec<usize>,
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Flow {
    /// On to the next.
    Next,
    /// The other machine stopped answering: wait for it, then start the
    /// turn again from what is not done.
    Link,
    /// Pause or cancel was asked, or the job stopped itself.
    Stop,
}

/// The jobs: one thread per running job, kept on disk between runs.
pub struct Engine {
    dir: PathBuf,
    endpoint_for: EndpointFor,
    on_change: Arc<dyn Fn() + Send + Sync>,
    slots: Mutex<Vec<Arc<JobSlot>>>,
    seq: AtomicU64,
    me: Weak<Engine>,
}

const POLL: Duration = Duration::from_millis(100);
const RECONNECT_POLL: Duration = Duration::from_millis(500);
/// Files failing in a row before a job gives up.
const STREAK: usize = 20;
const DEPTH: usize = 500;

/// Says why one file could not be done, shortly.
fn short(why: &str) -> String {
    let first = why.lines().next().unwrap_or(why);
    if first.chars().count() > 160 {
        first.chars().take(160).collect::<String>() + "…"
    } else {
        first.to_owned()
    }
}

impl Engine {
    /// The jobs on disk (`dir`), with the endpoints and the change
    /// notice. A job that was running when the app last closed is paused:
    /// resumable, never resumed on its own.
    pub fn new(
        dir: PathBuf,
        endpoint_for: EndpointFor,
        on_change: Arc<dyn Fn() + Send + Sync>,
    ) -> Result<Arc<Self>, String> {
        std::fs::create_dir_all(&dir)
            .map_err(|e| format!("The transfers' folder could not be made: {e}"))?;
        let mut slots = Vec::new();
        for entry in std::fs::read_dir(&dir)
            .map_err(|e| format!("The transfers' folder could not be read: {e}"))?
            .flatten()
        {
            let path = entry.path();
            // A record is `<id>.json`. What was still being written
            // (`…json.tmp`, left by a crash) is let go — a whole one read
            // as a record had a job listed twice.
            if path.extension().is_some_and(|ext| ext == "tmp") {
                let _ = std::fs::remove_file(&path);
                continue;
            }
            let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
                continue;
            };
            if !path.extension().is_some_and(|ext| ext == "json") {
                continue;
            }
            // Not a record anyone can use is left alone, and never shown.
            let Ok(mut record) = std::fs::read(&path)
                .map_err(|_| ())
                .and_then(|bytes| serde_json::from_slice::<Record>(&bytes).map_err(|_| ()))
            else {
                continue;
            };
            // The id becomes a file's name of its own: only one this
            // engine makes, under the name it was written, is used.
            if !safe_id(&record.info.id) || record.info.id != stem {
                continue;
            }
            if record.info.state.is_running() {
                record.info.state = JobState::Paused;
            }
            record.info.current = None;
            record.info.conflicts.clear();
            // The bar starts where the job really is: what was finished
            // before is not copied again, and is not shown as still to do.
            let done_bytes = record
                .done
                .iter()
                .filter_map(|rel| record.counted.get(rel).copied())
                .fold(0, u64::saturating_add);
            let done = std::mem::take(&mut record.done).into_iter().collect();
            let counted = std::mem::take(&mut record.counted);
            // The totals are what was met: a turn taken again adds nothing.
            record.info.total_files = counted.len() as u64;
            record.info.total_bytes = counted
                .values()
                .fold(0, |sum, bytes| sum.saturating_add(*bytes));
            slots.push(Arc::new(JobSlot {
                state: Mutex::new(SlotState {
                    info: record.info,
                    src_paths: record.src_paths,
                    done,
                    counted,
                    policy: record.policy,
                    partials: record.partials,
                    resolution: None,
                    conflict_seq: 0,
                    done_bytes,
                    file_bytes: AtomicU64::new(0),
                    failures: Vec::new(),
                    streak: 0,
                    last_publish: Instant::now(),
                    last_persist: None,
                    rate: (Instant::now(), 0, 0),
                }),
                ctl: Arc::new(Control {
                    stopping: AtomicBool::new(false),
                    cancelled: AtomicBool::new(false),
                    running: AtomicBool::new(false),
                    abort: Mutex::new(None),
                }),
            }));
        }
        Ok(Arc::new_cyclic(|me| Self {
            dir,
            endpoint_for,
            on_change,
            slots: Mutex::new(slots),
            seq: AtomicU64::new(0),
            me: me.clone(),
        }))
    }

    pub fn jobs(&self) -> Vec<Job> {
        lock(&self.slots).iter().map(|slot| slot.job()).collect()
    }

    pub fn job(&self, id: &str) -> Option<Job> {
        self.slot(id).map(|slot| slot.job())
    }

    fn slot(&self, id: &str) -> Option<Arc<JobSlot>> {
        lock(&self.slots)
            .iter()
            .find(|slot| slot.with(|s| s.info.id == id))
            .cloned()
    }

    /// Starts a copy or a move; answers the job's id.
    pub fn copy(&self, args: CopyArgs) -> Result<String, String> {
        let src_paths: Vec<String> = args
            .src_paths
            .iter()
            .map(|p| local::normalize(p))
            .collect::<Result<_, _>>()?;
        let dst_dir = local::normalize(&args.dst_dir)?;
        if src_paths.is_empty() {
            return Err("Nothing was selected".to_owned());
        }
        // Both machines now, so one that is not in the account is refused
        // before a job exists.
        (self.endpoint_for)(args.src_machine.as_deref())?;
        (self.endpoint_for)(args.dst_machine.as_deref())?;
        if args.src_machine == args.dst_machine {
            let machine = (self.endpoint_for)(args.src_machine.as_deref())?;
            // As the disk sees them — in another letter case is still
            // inside: a destination inside the folder being copied has the
            // job copy the copy into itself, until the disk is full.
            let fold = |path: &str| path.to_lowercase();
            let folded_dst = fold(&dst_dir);
            for src in &src_paths {
                let folded_src = fold(src);
                let inside = folded_dst
                    .starts_with(&format!("{}{SEP}", folded_src.trim_end_matches(SEP)))
                    || folded_dst == folded_src;
                // Through a link (a junction, a symbolic link) too, on
                // this computer, where the disk can be asked.
                let through_link = args.src_machine.is_none() && local::inside(&dst_dir, src)?;
                if inside || through_link {
                    return Err(
                        "The destination is inside the folder being copied. Choose another folder"
                            .to_owned(),
                    );
                }
            }
            match machine.stat(&dst_dir)? {
                Some(stat) if stat.kind == Kind::Dir => {}
                Some(_) => return Err(format!("{dst_dir} is not a folder")),
                None => return Err(format!("There is no folder {dst_dir}")),
            }
        }
        if args.src_machine.is_none() {
            for src in &src_paths {
                if local::stat(src)?.is_none() {
                    return Err(format!("There is nothing at {src}"));
                }
            }
        }
        let id = format!("j{}-{}", now_ms(), self.seq.fetch_add(1, Ordering::SeqCst));
        let (kind, src_machine, dst_machine) = (
            args.kind,
            args.src_machine.clone(),
            args.dst_machine.clone(),
        );
        let slot = Arc::new(JobSlot {
            state: Mutex::new(SlotState {
                info: Job {
                    id: id.clone(),
                    kind,
                    src_machine: src_machine.clone(),
                    dst_machine: dst_machine.clone(),
                    state: JobState::Queued,
                    items: src_paths.clone(),
                    dst_dir,
                    total_files: 0,
                    done_files: 0,
                    total_bytes: 0,
                    done_bytes: 0,
                    rate_bytes_per_sec: 0,
                    current: None,
                    via: None,
                    error: None,
                    created_ms: now_ms(),
                    conflicts: Vec::new(),
                },
                src_paths,
                done: HashSet::new(),
                counted: BTreeMap::new(),
                policy: None,
                partials: Vec::new(),
                resolution: None,
                conflict_seq: 0,
                done_bytes: 0,
                file_bytes: AtomicU64::new(0),
                failures: Vec::new(),
                streak: 0,
                last_publish: Instant::now(),
                last_persist: None,
                rate: (Instant::now(), 0, 0),
            }),
            ctl: Arc::new(Control {
                stopping: AtomicBool::new(false),
                cancelled: AtomicBool::new(false),
                running: AtomicBool::new(false),
                abort: Mutex::new(None),
            }),
        });
        lock(&self.slots).push(slot.clone());
        self.persist(&slot);
        self.spawn(&slot);
        self.publish();
        Ok(id)
    }

    /// The decision for a waiting conflict. `apply_to_all` makes it the
    /// job's answer to every name already there from here on.
    pub fn resolve(
        &self,
        job_id: &str,
        resolution: Resolution,
        apply_to_all: bool,
    ) -> Result<(), String> {
        let slot = self
            .slot(job_id)
            .ok_or_else(|| "There is no such transfer".to_owned())?;
        slot.with(|s| {
            if s.info.state != JobState::Waiting {
                return Err("This transfer is not waiting for a decision".to_owned());
            }
            s.resolution = Some((resolution, apply_to_all));
            Ok(())
        })
    }

    pub fn action(&self, job_id: &str, action: JobAction) -> Result<(), String> {
        let slot = self
            .slot(job_id)
            .ok_or_else(|| "There is no such transfer".to_owned())?;
        let running = slot.ctl.running.load(Ordering::SeqCst);
        let state = slot.with(|s| s.info.state);
        match action {
            JobAction::Pause if running => {
                slot.ctl.cancelled.store(false, Ordering::SeqCst);
                slot.ctl.stopping.store(true, Ordering::SeqCst);
                Ok(())
            }
            JobAction::Pause => Err("It is not running".to_owned()),
            JobAction::Resume | JobAction::Retry => {
                if running {
                    return Ok(());
                }
                if state == JobState::Done {
                    return Err("It is finished".to_owned());
                }
                slot.ctl.stopping.store(false, Ordering::SeqCst);
                slot.ctl.cancelled.store(false, Ordering::SeqCst);
                *lock(&slot.ctl.abort) = None;
                slot.with(|s| {
                    s.info.state = JobState::Queued;
                    s.info.error = None;
                    s.info.conflicts.clear();
                    s.failures.clear();
                    s.resolution = None;
                });
                self.persist(&slot);
                self.spawn(&slot);
                self.publish();
                Ok(())
            }
            JobAction::Cancel if state != JobState::Done => {
                slot.ctl.cancelled.store(true, Ordering::SeqCst);
                if running {
                    // Its thread cleans up, and reports it cancelled.
                    slot.ctl.stopping.store(true, Ordering::SeqCst);
                } else {
                    self.cancelled(&slot);
                    self.publish();
                }
                Ok(())
            }
            JobAction::Cancel => Err("It is finished".to_owned()),
            // A terminal state may be removed even if its thread is a few
            // instructions from done: the thread publishes the terminal
            // state BEFORE its Tidy clears `running` (the flake of
            // 2026-12-22: a Remove in that window was refused with "Pause
            // or cancel it first" for a job already showing Cancelled).
            // Safe: the thread holds its own Arc to the slot, and its own
            // cleanup has already run by the time the state is terminal.
            JobAction::Remove if !running || !state.is_running() => {
                // The id is a file's name here, as everywhere.
                if !safe_id(job_id) {
                    return Err("There is no such transfer".to_owned());
                }
                // Its partial copies go with it, as far as the destination
                // can be reached now: left, they would stay on that disk
                // for good.
                let left = self.discard_partials(&slot);
                lock(&self.slots).retain(|other| !Arc::ptr_eq(other, &slot));
                let _ = std::fs::remove_file(self.dir.join(format!("{job_id}.json")));
                self.publish();
                if left {
                    return Err(
                        "The transfer was removed, but a partial copy of it stayed at its destination, named with .deeparzak-<its id>.part — remove it there"
                            .to_owned(),
                    );
                }
                Ok(())
            }
            JobAction::Remove => Err("Pause or cancel it first".to_owned()),
        }
    }

    /// A cancelled job's partial copies go; what was finished stays.
    fn cancelled(&self, slot: &Arc<JobSlot>) {
        let id = slot.with(|s| s.info.id.clone());
        let left = self.discard_partials(slot);
        let error = left.then(|| {
            format!("Cancelled. A partial copy stayed where the other computer is, named with .deeparzak-{id}.part")
        });
        slot.with(|s| {
            s.info.state = JobState::Cancelled;
            s.info.current = None;
            s.info.conflicts.clear();
            s.file_bytes.store(0, Ordering::Relaxed);
            s.info.error = error;
        });
        self.persist(slot);
    }

    /// The partial copies a job has at its destination are removed, as far
    /// as that computer can be reached now. What stayed stays listed, and
    /// is said by answering `true`.
    fn discard_partials(&self, slot: &Arc<JobSlot>) -> bool {
        let (id, machine, mut partials) = slot.with(|s| {
            (
                s.info.id.clone(),
                s.info.dst_machine.clone(),
                std::mem::take(&mut s.partials),
            )
        });
        let mut left = false;
        if !partials.is_empty() {
            if let Ok(dst) = (self.endpoint_for)(machine.as_deref()) {
                partials.retain(|path| {
                    let stays = dst.discard(path, &id).is_err();
                    left |= stays;
                    stays
                });
            } else {
                left = true;
            }
        }
        slot.with(|s| s.partials = partials);
        left
    }

    fn spawn(&self, slot: &Arc<JobSlot>) {
        let Some(engine) = self.me.upgrade() else {
            return;
        };
        if slot.ctl.running.swap(true, Ordering::SeqCst) {
            return;
        }
        let slot = Arc::clone(slot);
        let back = Arc::clone(&slot);
        // A thread that could not be made leaves the job wedged "running"
        // for good — spawn itself panics when the OS refuses — so the flag
        // goes back if that happened.
        let spawned = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            std::thread::spawn(move || {
                // However the turn ends, the job is not left "running" with no
                // thread behind it (a panic included).
                let _tidy = Tidy {
                    engine: Arc::clone(&engine),
                    slot: Arc::clone(&slot),
                };
                engine.run(&slot);
            })
        }));
        if spawned.is_err() {
            back.ctl.running.store(false, Ordering::SeqCst);
        }
    }

    /// The job's thread: one turn per connection, each from what is not done.
    fn run(&self, slot: &Arc<JobSlot>) {
        loop {
            if slot.ctl.stopping() {
                return self.stopped(slot);
            }
            self.set_state(slot, JobState::Connecting);
            let machines = slot.with(|s| (s.info.src_machine.clone(), s.info.dst_machine.clone()));
            let endpoints = (self.endpoint_for)(machines.0.as_deref())
                .and_then(|src| (self.endpoint_for)(machines.1.as_deref()).map(|dst| (src, dst)));
            let (src, dst) = match endpoints {
                Ok(pair) => pair,
                Err(why) => return self.fail(slot, &why),
            };
            if self.wait_for(slot, || src.ping().and_then(|_| dst.ping())) != Flow::Next {
                return self.stopped(slot);
            }
            match self.walk(slot, &*src, &*dst) {
                Flow::Next => return,
                // The machine went away meanwhile: wait for it, then start
                // the turn again from what is not done.
                Flow::Link => {
                    self.set_state(slot, JobState::Connecting);
                    if self.wait_for(slot, || src.ping().and_then(|_| dst.ping())) != Flow::Next {
                        return self.stopped(slot);
                    }
                }
                Flow::Stop => return self.stopped(slot),
            }
        }
    }

    /// The turn ended early: cancelled, stopped itself, or paused.
    fn stopped(&self, slot: &Arc<JobSlot>) {
        if let Some(why) = lock(&slot.ctl.abort).take() {
            return self.fail(slot, &why);
        }
        slot.with(|s| {
            s.file_bytes.store(0, Ordering::Relaxed);
            s.info.current = None;
            s.info.conflicts.clear();
            // Why it was waiting is not a fault of a job that was paused.
            s.info.error = None;
            s.resolution = None;
        });
        if slot.ctl.cancelled.load(Ordering::SeqCst) {
            self.cancelled(slot);
            self.publish();
        } else {
            self.set_state(slot, JobState::Paused);
            self.persist(slot);
        }
    }

    fn fail(&self, slot: &Arc<JobSlot>, why: &str) {
        slot.with(|s| {
            s.info.error = Some(short(why));
            s.file_bytes.store(0, Ordering::Relaxed);
            s.info.current = None;
        });
        self.set_state(slot, JobState::Failed);
        self.persist(slot);
    }

    /// Waits until `probe` is fine, while pause and cancel still work. Why
    /// it waits is the job's `error` meanwhile, for the window to say.
    fn wait_for(&self, slot: &Arc<JobSlot>, probe: impl Fn() -> Result<(), String>) -> Flow {
        loop {
            if self.check(slot) != Flow::Next {
                return Flow::Stop;
            }
            match probe() {
                Ok(()) => {
                    let waiting = slot.with(|s| s.info.error.take()).is_some();
                    if waiting {
                        self.publish();
                    }
                    return Flow::Next;
                }
                Err(why) => self.waiting(slot, &why),
            }
            std::thread::sleep(RECONNECT_POLL);
        }
    }

    /// The job waits for a machine: the reason, in words, where the window
    /// shows a job's `error`.
    fn waiting(&self, slot: &Arc<JobSlot>, why: &str) {
        let said = short(&format!(
            "Waiting for the other computer: {}",
            why.trim_start_matches(LINK)
        ));
        if slot.with(|s| s.info.error.as_deref() != Some(said.as_str())) {
            slot.with(|s| s.info.error = Some(said));
            self.publish();
        }
    }

    fn check(&self, slot: &Arc<JobSlot>) -> Flow {
        if slot.ctl.stopping() || lock(&slot.ctl.abort).is_some() {
            Flow::Stop
        } else {
            Flow::Next
        }
    }

    fn set_state(&self, slot: &Arc<JobSlot>, state: JobState) {
        if slot.with(|s| std::mem::replace(&mut s.info.state, state)) != state {
            self.publish();
        }
    }

    fn publish(&self) {
        (self.on_change)();
    }

    /// Says the bytes moved: a few times a second at the most.
    fn note_progress(&self, slot: &Arc<JobSlot>) {
        let due = slot.with(|s| {
            let now = Instant::now();
            if now.duration_since(s.last_publish) >= Duration::from_millis(300) {
                s.last_publish = now;
                true
            } else {
                false
            }
        });
        if due {
            self.publish();
        }
    }

    fn persist(&self, slot: &Arc<JobSlot>) {
        let record = slot.with(|s| {
            s.last_persist = Some(Instant::now());
            Record {
                info: s.info.clone(),
                src_paths: s.src_paths.clone(),
                done: s.done.iter().cloned().collect(),
                counted: s.counted.clone(),
                policy: s.policy,
                partials: s.partials.clone(),
            }
        });
        let final_path = self.dir.join(format!("{}.json", record.info.id));
        let temporary = self.dir.join(format!("{}.json.tmp", record.info.id));
        if let Ok(bytes) = serde_json::to_vec_pretty(&record)
            && std::fs::write(&temporary, bytes).is_ok()
        {
            let _ = std::fs::rename(&temporary, &final_path);
        }
    }

    /// The record while a job walks: at most every couple of seconds.
    /// Written twice per file, each time whole, it cost a job of many files
    /// more writing than the copying itself (ten thousand files came to
    /// gigabytes). A turn that stops, waits or ends is written at once,
    /// whatever this says; and what a crash loses is at most two seconds of
    /// bookkeeping, whose files are recognized as done when met again.
    fn persist_soon(&self, slot: &Arc<JobSlot>) {
        let due = slot.with(|s| {
            s.last_persist
                .is_none_or(|at| at.elapsed() >= Duration::from_secs(2))
        });
        if due {
            self.persist(slot);
        }
    }

    // the walk -------------------------------------------------------------

    fn walk(&self, slot: &Arc<JobSlot>, src: &dyn Endpoint, dst: &dyn Endpoint) -> Flow {
        self.set_state(slot, JobState::Scanning);
        let (src_paths, dst_dir) = slot.with(|s| (s.src_paths.clone(), s.info.dst_dir.clone()));
        for src_path in &src_paths {
            if self.check(slot) != Flow::Next {
                return Flow::Stop;
            }
            let name = local::file_name_of(src_path).unwrap_or_else(|| src_path.clone());
            let dst_path = local::join_child(&dst_dir, &name);
            let flow = match src.stat(src_path) {
                Err(why) => self.link_or_failure(slot, &name, why),
                // A move whose item is gone and whose file stands at the
                // destination had already arrived — an interrupted move,
                // recognized when it is met again, the way a copy is.
                // Anything else that is gone is said.
                Ok(None) => {
                    let arrived = if slot.with(|s| s.info.kind == JobKind::Move) {
                        dst.stat(&dst_path)
                            .ok()
                            .flatten()
                            .filter(|at| at.kind == Kind::File)
                    } else {
                        None
                    };
                    match arrived {
                        Some(at) => {
                            slot.with(|s| s.info.total_files += 1);
                            self.file_done(slot, &name, at.size_bytes, true)
                        }
                        None => self.push_failure(slot, &name, "it is no longer there".to_owned()),
                    }
                }
                Ok(Some(facts)) if facts.kind == Kind::Dir => {
                    self.folder(slot, src, dst, src_path, &dst_path, &name, 0)
                }
                Ok(Some(facts)) if facts.kind == Kind::File => {
                    self.file(slot, src, dst, src_path, &dst_path, &name)
                }
                Ok(Some(_)) => {
                    self.push_note(slot, &name, "it is a link; links are not copied".to_owned())
                }
            };
            match flow {
                Flow::Next => {}
                other => return other,
            }
        }
        self.finish(slot)
    }

    /// A folder: made at the destination when missing, used when there (a
    /// folder copied into a folder merges, as the Explorer does).
    #[allow(clippy::too_many_arguments)]
    fn folder(
        &self,
        slot: &Arc<JobSlot>,
        src: &dyn Endpoint,
        dst: &dyn Endpoint,
        src_dir: &str,
        dst_dir: &str,
        rel: &str,
        depth: usize,
    ) -> Flow {
        if self.check(slot) != Flow::Next {
            return Flow::Stop;
        }
        if depth > DEPTH {
            return self.push_note(slot, rel, "the folders are nested too deep".to_owned());
        }
        if let Err(why) = dst.ensure_dir(dst_dir) {
            return self.link_or_failure(slot, rel, why);
        }
        let listed = match src.list(src_dir) {
            Ok(listed) => listed,
            Err(why) => return self.link_or_failure(slot, rel, why),
        };
        if listed.truncated {
            self.push_note(
                slot,
                rel,
                "the folder has more items than one listing carries; some were not copied"
                    .to_owned(),
            );
        }
        for entry in &listed.entries {
            if self.check(slot) != Flow::Next {
                return Flow::Stop;
            }
            let child_rel = format!("{rel}{SEP}{}", entry.name);
            // A name this computer would not accept is never joined into a
            // path: said with the notes, like a link, and not copied. A
            // well-behaved listing never carries one.
            if local::check_name(&entry.name).is_err() {
                self.push_note(
                    slot,
                    &child_rel,
                    "it is not a name this computer takes".to_owned(),
                );
                continue;
            }
            let src_child = local::join_child(src_dir, &entry.name);
            let dst_child = local::join_child(dst_dir, &entry.name);
            let flow = match entry.kind {
                Kind::Other => self.push_note(
                    slot,
                    &child_rel,
                    "it is a link; links are not copied".to_owned(),
                ),
                Kind::Dir => self.folder(
                    slot,
                    src,
                    dst,
                    &src_child,
                    &dst_child,
                    &child_rel,
                    depth + 1,
                ),
                Kind::File => self.file(slot, src, dst, &src_child, &dst_child, &child_rel),
            };
            match flow {
                Flow::Next => {}
                other => return other,
            }
        }
        // A move empties the source folder once everything in it is done;
        // one with something left in it (a file that failed) stays.
        let why = if slot.with(|s| s.info.kind == JobKind::Move) {
            src.remove_dir_if_empty(src_dir).err()
        } else {
            None
        };
        match why {
            Some(why) => self.link_or_failure_quiet(slot, &why),
            None => Flow::Next,
        }
    }

    fn file(
        &self,
        slot: &Arc<JobSlot>,
        src: &dyn Endpoint,
        dst: &dyn Endpoint,
        src_file: &str,
        dst_file: &str,
        rel: &str,
    ) -> Flow {
        // Met once: however many turns the job takes over this file, it is
        // one file in the total, and its bytes are counted in `open` alone.
        slot.with(|s| {
            if let std::collections::btree_map::Entry::Vacant(met) = s.counted.entry(rel.to_owned())
            {
                met.insert(0);
                s.info.total_files += 1;
            }
        });
        if slot.with(|s| s.done.contains(rel)) {
            return Flow::Next;
        }
        let (is_move, same_machine, here) = slot.with(|s| {
            (
                s.info.kind == JobKind::Move,
                s.info.src_machine == s.info.dst_machine,
                // This computer's disk on both sides of the job — the one
                // disk the engine can ask what a path really is. A path
                // here and a path on another computer are never one file,
                // however alike they look; comparing them would ask this
                // disk about a file that is not on it.
                s.info.src_machine.is_none() && s.info.dst_machine.is_none(),
            )
        });
        // A file onto itself: there is nothing to do — and, in a move,
        // nothing to remove.
        if same_machine && src_file.eq_ignore_ascii_case(dst_file) {
            return self.file_done(slot, rel, 0, false);
        }
        let facts = match src.stat(src_file) {
            Ok(Some(facts)) if facts.kind == Kind::File => facts,
            Ok(Some(_)) => {
                return self.push_failure(slot, rel, "it is not a file any more".to_owned());
            }
            // A move whose source is gone and whose file stands at the
            // destination had already arrived — an interrupted move,
            // recognized when it is met again the way a copy is. Anything
            // else that is gone is said.
            Ok(None) if is_move => {
                return match dst.stat(dst_file) {
                    Ok(Some(at)) if at.kind == Kind::File => {
                        self.file_done(slot, rel, at.size_bytes, true)
                    }
                    _ => self.push_failure(slot, rel, "it is no longer there".to_owned()),
                };
            }
            Ok(None) => return self.push_failure(slot, rel, "it is no longer there".to_owned()),
            Err(why) => return self.link_or_failure(slot, rel, why),
        };
        // What to do with a name that is already there.
        let (target, overwrite, already) = match dst.stat(dst_file) {
            Ok(None) => (dst_file.to_owned(), false, false),
            Ok(Some(existing)) if existing.kind != Kind::File => {
                return self.push_failure(
                    slot,
                    rel,
                    "a folder has that name at the destination".to_owned(),
                );
            }
            Ok(Some(existing)) => {
                // Two names for one file — a junction, a symbolic link, on
                // the way — are not copied one over the other, whatever is
                // answered: the copy would read and overwrite the same
                // file, and a move would then remove it.
                if here {
                    match local::same_place(src_file, dst_file) {
                        Ok(true) => return self.file_done(slot, rel, 0, false),
                        Ok(false) => {}
                        Err(why) => return self.push_failure(slot, rel, why),
                    }
                }
                // A copy of this very file from an earlier turn — same
                // size, same date — is neither asked about nor sent again.
                // Only in a copy: a move never removes a source on a
                // resemblance; there the name waits for a decision.
                if !is_move
                    && existing.size_bytes == facts.size_bytes
                    && existing.modified_ms == facts.modified_ms
                    && facts.modified_ms != 0
                {
                    (dst_file.to_owned(), false, true)
                } else {
                    match self.decide(slot, rel, &facts, &existing) {
                        Err(flow) => return flow,
                        Ok((Resolution::Skip, _)) => return self.file_done(slot, rel, 0, false),
                        Ok((Resolution::Overwrite, _)) => (dst_file.to_owned(), true, false),
                        Ok((Resolution::KeepBoth, _)) => {
                            let parent = local::parent_of(dst_file).unwrap_or_default();
                            (
                                local::join_child(&parent, &free_name(dst, dst_file)),
                                false,
                                false,
                            )
                        }
                    }
                }
            }
            Err(why) => return self.link_or_failure(slot, rel, why),
        };
        if already {
            return self.file_done(slot, rel, 0, false);
        }
        // The copy.
        let ((reader, opened), sink, missing) =
            match self.open(slot, src, dst, src_file, &target, rel) {
                Err(flow) => return flow,
                Ok(opened) => opened,
            };
        let engine = self.me.upgrade();
        let counted = Arc::clone(slot);
        let on_chunk: Arc<dyn Fn(usize) + Send + Sync> = Arc::new(move |len: usize| {
            counted.with(|s| s.file_bytes.fetch_add(len as u64, Ordering::Relaxed));
            if let Some(engine) = &engine {
                engine.note_progress(&counted);
            }
        });
        let pumped = pump(
            Arc::clone(&reader),
            Arc::clone(&sink),
            missing,
            Arc::clone(&slot.ctl),
            on_chunk,
        );
        let failed = match pumped {
            Ok(()) => None,
            Err(Pump::Stopped) => Some(Flow::Stop),
            Err(Pump::Failed(why)) => Some(self.link_or_failure(slot, rel, why)),
        };
        if let Some(flow) = failed {
            // What was received stays, for a resume.
            sink.abort();
            return flow;
        }
        self.set_state(slot, JobState::Verifying);
        if is_move {
            // The copy is only as good as its source was while it was
            // read. One that changed under the reading (a log being written
            // to, a file being saved) is left where it is: the copy is not
            // put under its name, and nothing is removed.
            let unchanged = match src.stat(src_file) {
                Ok(Some(now)) => {
                    now.size_bytes == facts.size_bytes && now.modified_ms == facts.modified_ms
                }
                Ok(None) => false,
                Err(why) => {
                    sink.abort();
                    return self.link_or_failure(slot, rel, why);
                }
            };
            if !unchanged {
                sink.abort();
                return self.push_failure(
                    slot,
                    rel,
                    "it changed while it was being moved, and was left where it is".to_owned(),
                );
            }
        }
        let finished = sink.finish(overwrite);
        if let Err(why) = finished {
            return self.link_or_failure(slot, rel, why);
        }
        if is_move {
            // The copy is whole and under its name: the source goes now —
            // unless that name and this one are one file, as the disk sees
            // it (then there is nothing to remove, and removing would take
            // the copy too). Where that cannot be told, nothing is removed.
            if here && local::same_place(src_file, &target).unwrap_or(true) {
                return self.push_failure(
                    slot,
                    rel,
                    "the copy landed on the source itself, so nothing was removed".to_owned(),
                );
            }
            if let Err(why) = src.remove_file(src_file) {
                return self.link_or_failure(slot, rel, why);
            }
        }
        slot.with(|s| s.partials.retain(|at| at != &target));
        self.file_done(slot, rel, opened.size, true)
    }

    /// Opens both ends of a file: the source for reading, the destination
    /// for receiving (which answers what is still missing).
    fn open(
        &self,
        slot: &Arc<JobSlot>,
        src: &dyn Endpoint,
        dst: &dyn Endpoint,
        src_file: &str,
        target: &str,
        rel: &str,
    ) -> Result<Opened, Flow> {
        self.set_state(slot, JobState::Transferring);
        slot.with(|s| s.info.current = Some(local::file_name_of(target).unwrap_or_default()));
        let (reader, opened) = match src.open_read(src_file) {
            Ok(opened) => opened,
            Err(why) => return Err(self.link_or_failure(slot, target, why)),
        };
        let id = slot.with(|s| s.info.id.clone());
        let (sink, missing) = match dst.open_write(target, opened.size, opened.mtime_ms, &id) {
            Ok(opened) => opened,
            Err(why) => return Err(self.link_or_failure(slot, target, why)),
        };
        // Which way this file travels (ADR-027): the source's word first,
        // else the destination's — a copy touching another computer is
        // worded by that computer's path; a local one says nothing.
        let via = src.via().or(dst.via()).map(Via);
        slot.with(|s| {
            s.info.via = via;
            if !s.partials.iter().any(|at| at == target) {
                s.partials.push(target.to_owned());
            }
            // Its bytes are in the total once: opened again after a lost
            // connection, a file adds what it has beyond what was counted.
            let counted = s.counted.entry(rel.to_owned()).or_insert(0);
            s.info.total_bytes = s
                .info
                .total_bytes
                .saturating_sub(*counted)
                .saturating_add(opened.size);
            *counted = opened.size;
            // The bar starts at what the earlier chunks already put there.
            let before = opened
                .size
                .saturating_sub((missing.len() as u64).saturating_mul(transfer::CHUNK as u64));
            s.file_bytes.store(before, Ordering::Relaxed);
        });
        self.persist_soon(slot);
        Ok(((reader, opened), sink, missing))
    }

    /// Something left out on purpose — a link, a folder too deep — is said
    /// with what could not be done, and is not one of the files "in a row"
    /// that stop a job: a folder of links is no reason to give up.
    fn push_note(&self, slot: &Arc<JobSlot>, rel: &str, why: String) -> Flow {
        slot.with(|s| {
            s.failures.push((rel.to_owned(), why));
            s.info.current = None;
        });
        self.note_progress(slot);
        Flow::Next
    }

    /// A refusal: the link's (wait for the machine), or a file's (go on).
    fn link_or_failure(&self, slot: &Arc<JobSlot>, rel: &str, why: String) -> Flow {
        if is_link(&why) {
            Flow::Link
        } else {
            self.push_failure(slot, rel, why)
        }
    }

    /// A folder that would not go because something is left in it is not
    /// a failure of its own (its files' are); the link's error still is.
    fn link_or_failure_quiet(&self, slot: &Arc<JobSlot>, why: &str) -> Flow {
        let _ = slot;
        if is_link(why) { Flow::Link } else { Flow::Next }
    }

    fn push_failure(&self, slot: &Arc<JobSlot>, rel: &str, why: String) -> Flow {
        let streak = slot.with(|s| {
            s.failures.push((rel.to_owned(), why.clone()));
            s.streak += 1;
            s.file_bytes.store(0, Ordering::Relaxed);
            s.info.current = None;
            s.streak
        });
        if streak >= STREAK {
            let mut abort = lock(&slot.ctl.abort);
            if abort.is_none() {
                *abort = Some(format!(
                    "Stopped: {STREAK} files in a row could not be done. The last was {rel}: {}",
                    short(&why)
                ));
            }
        }
        self.set_state(slot, JobState::Scanning);
        // Said a few times a second at the most: a job of many small files
        // finished one at every few milliseconds.
        self.note_progress(slot);
        Flow::Next
    }

    fn file_done(&self, slot: &Arc<JobSlot>, rel: &str, size: u64, count_bytes: bool) -> Flow {
        slot.with(|s| {
            s.done.insert(rel.to_owned());
            s.info.done_files += 1;
            s.file_bytes.store(0, Ordering::Relaxed);
            if count_bytes {
                s.done_bytes = s.done_bytes.saturating_add(size);
            }
            s.streak = 0;
            s.info.current = None;
        });
        self.set_state(slot, JobState::Scanning);
        self.persist_soon(slot);
        self.note_progress(slot);
        Flow::Next
    }

    /// Asks — or applies the job's answer — for a name that is there.
    fn decide(
        &self,
        slot: &Arc<JobSlot>,
        rel: &str,
        facts: &Stat,
        existing: &Stat,
    ) -> Result<(Resolution, bool), Flow> {
        if let Some(policy) = slot.with(|s| s.policy) {
            return Ok((policy, true));
        }
        let id = slot.with(|s| {
            let id = s.conflict_seq;
            s.conflict_seq += 1;
            let id = format!("c{id}");
            s.info.conflicts = vec![Conflict {
                id: id.clone(),
                rel_path: rel.to_owned(),
                size_bytes: facts.size_bytes,
                existing_bytes: Some(existing.size_bytes),
                src_modified_ms: facts.modified_ms,
                dst_modified_ms: existing.modified_ms,
            }];
            id
        });
        self.set_state(slot, JobState::Waiting);
        self.publish();
        loop {
            if self.check(slot) != Flow::Next {
                return Err(Flow::Stop);
            }
            let answered = slot.with(|s| s.resolution.take());
            if let Some((resolution, all)) = answered {
                slot.with(|s| {
                    if all {
                        s.policy = Some(resolution);
                    }
                    s.info.conflicts.retain(|conflict| conflict.id != id);
                });
                self.persist(slot);
                return Ok((resolution, all));
            }
            std::thread::sleep(POLL);
        }
    }

    fn finish(&self, slot: &Arc<JobSlot>) -> Flow {
        let (failures, verb, total_files) = slot.with(|s| {
            (
                std::mem::take(&mut s.failures),
                s.info.kind.verb(),
                s.info.total_files,
            )
        });
        slot.with(|s| {
            s.info.current = None;
            s.file_bytes.store(0, Ordering::Relaxed);
        });
        if failures.is_empty() {
            slot.with(|s| s.info.error = None);
            self.set_state(slot, JobState::Done);
        } else {
            let mut listed: Vec<String> = failures
                .iter()
                .take(3)
                .map(|(rel, why)| format!("{rel} ({})", short(why)))
                .collect();
            if failures.len() > 3 {
                listed.push(format!("and {} more", failures.len() - 3));
            }
            let text = format!(
                "{} of {total_files} files could not be {verb}: {}",
                failures.len(),
                listed.join("; ")
            );
            slot.with(|s| s.info.error = Some(text));
            self.set_state(slot, JobState::Failed);
        }
        self.persist(slot);
        Flow::Next
    }
}

/// The first name like `name (copy 2).ext` that is free in the folder.
fn free_name(dst: &dyn Endpoint, dst_file: &str) -> String {
    let (stem, tail) = local::split_extension(
        &local::file_name_of(dst_file).unwrap_or_else(|| dst_file.to_owned()),
    );
    let tail = tail.unwrap_or_default();
    let parent = local::parent_of(dst_file).unwrap_or_default();
    for n in 2..10_000 {
        let name = format!("{stem} (copy {n}){tail}");
        if !matches!(dst.stat(&local::join_child(&parent, &name)), Ok(Some(_))) {
            return name;
        }
    }
    format!("{stem} (copy){tail}")
}

enum Pump {
    Stopped,
    Failed(String),
}

/// Moves the missing chunks of a file from its reader to its sink: four
/// read at once, eight in flight to the sink, in any order.
fn pump(
    reader: Arc<dyn ChunkReader>,
    sink: Arc<dyn Sink>,
    missing: Vec<usize>,
    ctl: Arc<Control>,
    on_chunk: Arc<dyn Fn(usize) + Send + Sync>,
) -> Result<(), Pump> {
    let queue = Arc::new(Mutex::new(missing));
    let (tx, rx) = mpsc::sync_channel::<(usize, Vec<u8>)>(WRITERS);
    let rx = Arc::new(Mutex::new(rx));
    let first_error: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    let failed = |first_error: &Arc<Mutex<Option<String>>>| lock(first_error).is_some();
    let wanted = lock(&queue).len().max(1);
    let mut threads = Vec::new();
    for _ in 0..READERS.min(wanted) {
        let (queue, tx, first_error, reader, ctl) = (
            Arc::clone(&queue),
            tx.clone(),
            Arc::clone(&first_error),
            Arc::clone(&reader),
            Arc::clone(&ctl),
        );
        threads.push(std::thread::spawn(move || {
            loop {
                let Some(index) = lock(&queue).pop() else {
                    break;
                };
                if ctl.stopping() || failed(&first_error) {
                    break;
                }
                let mut buf = Vec::with_capacity(transfer::CHUNK);
                match reader.read_chunk(index, &mut buf) {
                    Ok(()) => {
                        if tx.send((index, buf)).is_err() {
                            break;
                        }
                    }
                    Err(why) => {
                        *lock(&first_error) = Some(why);
                        break;
                    }
                }
            }
        }));
    }
    for _ in 0..WRITERS.min(wanted) {
        let (rx, first_error, sink, ctl, on_chunk) = (
            Arc::clone(&rx),
            Arc::clone(&first_error),
            Arc::clone(&sink),
            Arc::clone(&ctl),
            Arc::clone(&on_chunk),
        );
        threads.push(std::thread::spawn(move || {
            loop {
                // Drained to the end even once stopped, so no reader waits on
                // a full pipe.
                let Ok((index, buf)) = lock(&rx).recv() else {
                    break;
                };
                if ctl.stopping() || failed(&first_error) {
                    continue;
                }
                match sink.write_chunk(index, &buf) {
                    Ok(()) => on_chunk(buf.len()),
                    Err(why) => *lock(&first_error) = Some(why),
                }
            }
        }));
    }
    drop(tx);
    drop(rx);
    for thread in threads {
        let _ = thread.join();
    }
    if ctl.stopping() {
        return Err(Pump::Stopped);
    }
    match lock(&first_error).take() {
        Some(why) => Err(Pump::Failed(why)),
        None => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::testkit::{Scratch, first_difference, pattern};
    use serde_json::{Value, json};
    use std::fs::File;
    use std::time::UNIX_EPOCH;

    /// An engine whose machines are the endpoints given (`None`: this
    /// computer). Machine keys are `s` and `d`.
    fn make_engine(
        dir: PathBuf,
        src: Option<Arc<dyn Endpoint>>,
        dst: Option<Arc<dyn Endpoint>>,
    ) -> Arc<Engine> {
        let make =
            |given: Option<Arc<dyn Endpoint>>| given.unwrap_or_else(|| Arc::new(LocalEndpoint));
        let (src, dst) = (make(src), make(dst));
        Engine::new(
            dir,
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn Endpoint>),
                Some("s") => Ok(Arc::clone(&src) as Arc<dyn Endpoint>),
                Some("d") => Ok(Arc::clone(&dst) as Arc<dyn Endpoint>),
                _ => Err("That computer is not in the account".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine")
    }

    fn wait_for(engine: &Engine, id: &str, ready: impl Fn(&Job) -> bool) -> Job {
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let job = engine.job(id).expect("the job");
            if ready(&job) {
                return job;
            }
            assert!(
                Instant::now() < deadline,
                "the job never got further than {job:?}"
            );
            std::thread::sleep(Duration::from_millis(15));
        }
    }

    fn settled(job: &Job) -> bool {
        matches!(
            job.state,
            JobState::Done | JobState::Failed | JobState::Paused | JobState::Cancelled
        )
    }

    /// A settled job whose thread is gone too. A job's state is set a
    /// moment before its thread writes the last record and exits, and
    /// `Resume` does nothing while the thread is still there: a test that
    /// acted in that moment resumed nothing, or read the record before its
    /// last write (two races that showed in full runs on 2026-12-27, each
    /// passing alone). A test that acts on a settled job — resumes it,
    /// drops the engine, reads its record, removes it — waits here first.
    fn settled_and_gone(engine: &Engine, id: &str) -> Job {
        let job = wait_for(engine, id, settled);
        let ctl = Arc::clone(&engine.slot(id).expect("the slot").ctl);
        let deadline = Instant::now() + Duration::from_secs(30);
        while ctl.running.load(Ordering::SeqCst) {
            assert!(
                Instant::now() < deadline,
                "the thread did not stop: {job:?}"
            );
            std::thread::sleep(Duration::from_millis(10));
        }
        engine.job(id).expect("the job")
    }

    /// The record's path word (ADR-027): the words this app knows read
    /// back as themselves, a record from before the field reads as none,
    /// and a word from a record of another time — "tunnel" — reads as
    /// none too, as the field's doc promises.
    #[test]
    fn a_record_s_path_word_reads_back_leniently() {
        let record = |via: Option<Value>| {
            let mut job = json!({
                "id": "j1", "kind": "copy", "srcMachine": null, "dstMachine": "m",
                "state": "done", "items": [], "dstDir": "C:\\to",
                "totalFiles": 0, "doneFiles": 0, "totalBytes": 0, "doneBytes": 0,
                "rateBytesPerSec": 0, "current": null, "error": null,
                "createdMs": 1, "conflicts": []
            });
            if let Some(via) = via {
                job["via"] = via;
            }
            serde_json::from_value::<Job>(job).expect("the record")
        };
        assert_eq!(record(Some(json!("direct"))).via, Some(Via("direct")));
        assert_eq!(record(Some(json!("relay"))).via, Some(Via("relay")));
        assert_eq!(
            record(Some(json!("tunnel"))).via,
            None,
            "a word this app does not know reads as no word at all"
        );
        assert_eq!(
            record(Some(json!(null))).via,
            None,
            "an explicit null reads as no word"
        );
        assert_eq!(
            record(None).via,
            None,
            "a record from before the field reads as no word"
        );
    }

    fn tree(scratch: &Scratch, top: &str, big: usize, salt: u8) {
        scratch.write(&format!("{top}{SEP}a.bin"), &pattern(big, salt));
        scratch.write(&format!("{top}{SEP}sub{SEP}b.txt"), b"the small one");
        scratch.write(&format!("{top}{SEP}sub{SEP}empty.txt"), b"");
    }

    fn args(
        kind: JobKind,
        src: Option<&str>,
        paths: Vec<String>,
        dst: Option<&str>,
        dst_dir: String,
    ) -> CopyArgs {
        CopyArgs {
            kind,
            src_machine: src.map(str::to_owned),
            src_paths: paths,
            dst_machine: dst.map(str::to_owned),
            dst_dir,
        }
    }

    #[test]
    fn a_tree_is_copied_whole_with_its_dates() {
        let dir = Scratch::new("tree");
        dir.folder("to");
        tree(&dir, "from", 2 * transfer::CHUNK + 9, 1);
        std::fs::create_dir_all(dir.at(&format!("from{SEP}emptydir"))).expect("the empty folder");
        let jobs = Scratch::new("tree-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path("from")],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!((job.total_files, job.done_files), (3, 3));
        assert_eq!(job.error, None);
        assert!(dir.exists(&format!("to{SEP}from{SEP}emptydir")));
        for rel in [
            "a.bin".to_owned(),
            format!("sub{SEP}b.txt"),
            format!("sub{SEP}empty.txt"),
        ] {
            let (from, to) = (
                dir.path(&format!("from{SEP}{rel}")),
                dir.path(&format!("to{SEP}from{SEP}{rel}")),
            );
            assert!(transfer::same_bytes(&from, &to), "{rel}");
            assert_eq!(
                local::stat(&from).expect("stat").map(|s| s.modified_ms),
                local::stat(&to).expect("stat").map(|s| s.modified_ms),
                "{rel} keeps its date"
            );
        }
        assert!(
            dir.exists(&format!("from{SEP}a.bin")),
            "a copy leaves its source"
        );
    }

    /// A machine whose state the test controls (behind an `Arc`, so its
    /// readers on other threads see it too).
    struct FlakyInner {
        reads: AtomicU64,
        /// The connection drops once this many chunks were read (0: never).
        drop_after: u64,
        /// The connection dropped (it drops once).
        dropped: AtomicBool,
        down: AtomicBool,
        sleep_ms: u64,
        /// A file name whose receiving fails (not for the link's sake).
        refuse_write: Mutex<Option<String>>,
        /// The test's doing: once this many chunks were read, three bytes
        /// are appended to that file — a source changing under the reading.
        grow: Mutex<Option<(u64, String)>>,
    }

    struct Flaky(Arc<FlakyInner>);

    impl Flaky {
        fn endpoint(drop_after: u64, sleep_ms: u64) -> Arc<Self> {
            Arc::new(Self(Arc::new(FlakyInner {
                reads: AtomicU64::new(0),
                drop_after,
                dropped: AtomicBool::new(false),
                down: AtomicBool::new(false),
                sleep_ms,
                refuse_write: Mutex::new(None),
                grow: Mutex::new(None),
            })))
        }

        fn guard(&self) -> Result<(), String> {
            if self.0.down.load(Ordering::SeqCst) {
                Err(link_error("the other computer is not answering"))
            } else {
                Ok(())
            }
        }
    }

    struct SlowReader {
        inner: Arc<LocalReader>,
        flaky: Arc<FlakyInner>,
    }

    impl ChunkReader for SlowReader {
        fn read_chunk(&self, index: usize, out: &mut Vec<u8>) -> Result<(), String> {
            if self.flaky.down.load(Ordering::SeqCst) {
                return Err(link_error("the other computer is not answering"));
            }
            let reads = self.flaky.reads.fetch_add(1, Ordering::SeqCst) + 1;
            // Once: the test brings the connection back, and it stays.
            if self.flaky.drop_after != 0
                && reads > self.flaky.drop_after
                && !self.flaky.dropped.swap(true, Ordering::SeqCst)
            {
                self.flaky.down.store(true, Ordering::SeqCst);
                return Err(link_error("the connection was lost"));
            }
            std::thread::sleep(Duration::from_millis(self.flaky.sleep_ms));
            // The test's doing: the source changes under the reading.
            if let Some((at, path)) = lock(&self.flaky.grow).as_ref()
                && *at == reads
            {
                use std::io::Write;
                let mut source = std::fs::OpenOptions::new()
                    .append(true)
                    .open(local::fs_path(path))
                    .expect("the source, to change");
                source.write_all(b"new").expect("the change");
            }
            self.inner.read_chunk(index, out)
        }
    }

    impl Endpoint for Flaky {
        fn stat(&self, path: &str) -> Result<Option<Stat>, String> {
            self.guard()?;
            LocalEndpoint.stat(path)
        }

        fn list(&self, dir: &str) -> Result<Listing, String> {
            self.guard()?;
            LocalEndpoint.list(dir)
        }

        fn ensure_dir(&self, path: &str) -> Result<(), String> {
            self.guard()?;
            LocalEndpoint.ensure_dir(path)
        }

        fn remove_file(&self, path: &str) -> Result<(), String> {
            self.guard()?;
            LocalEndpoint.remove_file(path)
        }

        fn remove_dir_if_empty(&self, path: &str) -> Result<(), String> {
            self.guard()?;
            LocalEndpoint.remove_dir_if_empty(path)
        }

        fn open_read(&self, path: &str) -> Result<(Arc<dyn ChunkReader>, OpenedRead), String> {
            self.guard()?;
            let (reader, opened) = LocalReader::open(path)?;
            Ok((
                Arc::new(SlowReader {
                    inner: reader,
                    flaky: Arc::clone(&self.0),
                }),
                opened,
            ))
        }

        fn open_write(
            &self,
            path: &str,
            size: u64,
            mtime_ms: u64,
            job: &str,
        ) -> Result<(Arc<dyn Sink>, Vec<usize>), String> {
            self.guard()?;
            if lock(&self.0.refuse_write).as_deref() == local::file_name_of(path).as_deref() {
                return Err(format!("{path} could not be written (the test says so)"));
            }
            LocalEndpoint.open_write(path, size, mtime_ms, job)
        }

        fn discard(&self, path: &str, job: &str) -> Result<(), String> {
            LocalEndpoint.discard(path, job)
        }

        fn ping(&self) -> Result<(), String> {
            self.guard()
        }

        fn via(&self) -> Option<&'static str> {
            None
        }
    }

    fn flaky(drop_after: u64, sleep_ms: u64) -> Arc<Flaky> {
        Flaky::endpoint(drop_after, sleep_ms)
    }

    #[test]
    fn a_lost_connection_is_waited_for_and_the_file_goes_on_from_its_journal() {
        let dir = Scratch::new("reconnect");
        dir.folder("to");
        let (from, to) = (
            dir.path(&format!("src{SEP}big.bin")),
            dir.path(&format!("to{SEP}big.bin")),
        );
        const CHUNKS: u64 = 21;
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(CHUNKS as usize * transfer::CHUNK + 5, 2),
        );
        // The connection drops once twelve chunks were read: the four
        // readers then fail together, well after the first ones were written.
        let src = flaky(12, 0);
        let jobs = Scratch::new("reconnect-jobs");
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![from.clone()],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let waiting = wait_for(&engine, &id, |job| {
            matches!(job.state, JobState::Connecting) || settled(job)
        });
        assert_eq!(waiting.state, JobState::Connecting, "{waiting:?}");
        assert!(
            waiting
                .error
                .as_deref()
                .is_some_and(|said| said.contains("Waiting for the other computer")),
            "{waiting:?}"
        );
        let part = format!("to{SEP}big.bin.deeparzak-{id}.part");
        assert!(dir.exists(&part), "what was received stayed");
        assert!(
            !dir.exists(&format!("to{SEP}big.bin")),
            "nothing landed under its name yet"
        );
        let read_before = src.0.reads.load(Ordering::SeqCst);
        src.0.down.store(false, Ordering::SeqCst);
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(job.error.is_none(), "{job:?}");
        assert!(
            transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
        assert!(!dir.exists(&part));
        assert_eq!(job.done_files, 1);
        // A turn taken again counts nothing twice.
        assert_eq!(
            (job.total_files, job.total_bytes),
            (1, CHUNKS * transfer::CHUNK as u64 + 5),
            "{job:?}"
        );
        // Only what had not arrived was asked for again: the nine never read
        // at least, and not all twenty-one — what the writers had taken
        // before the readers failed stayed.
        let asked_again = src.0.reads.load(Ordering::SeqCst) - read_before;
        assert!(
            (CHUNKS - 12..CHUNKS).contains(&asked_again),
            "asked {asked_again} chunks again"
        );
    }
    #[test]
    fn a_pause_keeps_what_arrived_and_a_restart_resumes() {
        let dir = Scratch::new("pause");
        dir.folder("to");
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(150 * transfer::CHUNK, 3),
        );
        let jobs = Scratch::new("pause-jobs");
        let src = flaky(0, 25);
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![dir.path(&format!("src{SEP}big.bin"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| job.done_bytes > 0);
        engine.action(&id, JobAction::Pause).expect("pause");
        let paused = settled_and_gone(&engine, &id);
        assert_eq!(paused.state, JobState::Paused, "{paused:?}");
        assert!(dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.part")));
        // The app was closed and opened: a new engine, the same folder.
        drop(engine);
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let loaded = engine.job(&id).expect("the job is still there");
        assert_eq!(loaded.state, JobState::Paused);
        engine.action(&id, JobAction::Resume).expect("resume");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        let (from, to) = (
            dir.path(&format!("src{SEP}big.bin")),
            dir.path(&format!("to{SEP}big.bin")),
        );
        assert!(
            transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
        assert_eq!(engine.jobs().len(), 1);
    }

    #[test]
    fn a_job_that_was_running_when_the_app_closed_is_paused_after_a_restart() {
        let dir = Scratch::new("restart");
        dir.folder("to");
        let (from, to) = (
            dir.path(&format!("src{SEP}big.bin")),
            dir.path(&format!("to{SEP}big.bin")),
        );
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(150 * transfer::CHUNK, 4),
        );
        let jobs = Scratch::new("restart-jobs");
        let src = flaky(0, 25);
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![from.clone()],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| job.done_bytes > 0);
        // The thread ends (as when the app is closed), and the record on
        // disk is put back as a crash leaves it: still running.
        let ctl = Arc::clone(&engine.slot(&id).expect("the slot").ctl);
        ctl.stopping.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + Duration::from_secs(30);
        while ctl.running.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "the thread did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
        drop(engine);
        let record_path = jobs.dir.join(format!("{id}.json"));
        let mut record: serde_json::Value =
            serde_json::from_slice(&std::fs::read(&record_path).expect("the record"))
                .expect("JSON");
        record["info"]["state"] = serde_json::json!("transferring");
        std::fs::write(&record_path, serde_json::to_vec(&record).expect("JSON"))
            .expect("the record, back");
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        assert_eq!(
            engine.job(&id).expect("still listed").state,
            JobState::Paused
        );
        engine.action(&id, JobAction::Resume).expect("resume");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(
            transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
    }

    #[test]
    fn a_move_removes_its_sources_only_once_their_copies_are_whole() {
        let dir = Scratch::new("move");
        dir.folder("to");
        tree(&dir, "from", transfer::CHUNK + 3, 5);
        let jobs = Scratch::new("move-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![dir.path("from")],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(!dir.exists("from"), "the source folder is gone");
        assert_eq!(
            dir.read(&format!("to{SEP}from{SEP}a.bin")),
            pattern(transfer::CHUNK + 3, 5)
        );
        assert_eq!(
            dir.read(&format!("to{SEP}from{SEP}sub{SEP}b.txt")),
            b"the small one"
        );
    }

    #[test]
    fn a_file_whose_copy_cannot_be_made_stays_where_it_was() {
        let dir = Scratch::new("keep");
        dir.folder("to");
        dir.write(&format!("src{SEP}keep.bin"), b"keep me");
        dir.write(&format!("src{SEP}gone.bin"), b"take me");
        let dst = flaky(0, 0);
        *lock(&dst.0.refuse_write) = Some("keep.bin".to_owned());
        let jobs = Scratch::new("keep-jobs");
        let engine = make_engine(jobs.dir.clone(), None, Some(dst as Arc<dyn Endpoint>));
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![
                    dir.path(&format!("src{SEP}keep.bin")),
                    dir.path(&format!("src{SEP}gone.bin")),
                ],
                Some("d"),
                dir.path("to"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Failed, "{job:?}");
        assert!(job.error.as_deref().unwrap().contains("keep.bin"));
        assert_eq!(
            dir.read(&format!("src{SEP}keep.bin")),
            b"keep me",
            "a file whose copy failed is not removed"
        );
        assert!(!dir.exists(&format!("src{SEP}gone.bin")));
        assert_eq!(dir.read(&format!("to{SEP}gone.bin")), b"take me");
    }

    #[test]
    fn a_name_already_there_waits_for_a_decision() {
        let dir = Scratch::new("conflict");
        dir.folder("to");
        dir.write(
            &format!("src{SEP}a.txt"),
            b"the newer content, a little longer",
        );
        dir.write(&format!("to{SEP}a.txt"), b"the old content");
        let jobs = Scratch::new("conflict-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path(&format!("src{SEP}a.txt"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let waiting = wait_for(&engine, &id, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        assert_eq!(waiting.state, JobState::Waiting, "{waiting:?}");
        assert_eq!(waiting.conflicts.len(), 1);
        assert_eq!(waiting.conflicts[0].rel_path, "a.txt");
        assert_eq!(
            dir.read(&format!("to{SEP}a.txt")),
            b"the old content",
            "nothing was written while waiting"
        );
        engine
            .resolve(&id, Resolution::Overwrite, false)
            .expect("the decision");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(
            dir.read(&format!("to{SEP}a.txt")),
            b"the newer content, a little longer"
        );
        assert!(
            engine.resolve(&id, Resolution::Skip, false).is_err(),
            "nothing waits any more"
        );
    }

    /// Found in review: `here` looked at the source machine only, so a
    /// copy from this computer onto another computer compared the two
    /// paths on THIS disk — and two machines that both have
    /// `C:\Users\name\Documents\notes.txt` made the job "finish" without
    /// sending a byte. Paths are compared only when both sides of the job
    /// are this computer's disk.
    #[test]
    fn a_copy_to_another_computer_onto_the_same_named_file_asks() {
        // The other computer's disk: the same paths, another root — the
        // way two machines both have `C:\Users\name\Documents`.
        struct FarDisk {
            from: String,
            to: String,
        }
        impl Endpoint for FarDisk {
            fn stat(&self, path: &str) -> Result<Option<Stat>, String> {
                LocalEndpoint.stat(&path.replacen(&self.from, &self.to, 1))
            }
            fn list(&self, dir: &str) -> Result<Listing, String> {
                LocalEndpoint.list(&dir.replacen(&self.from, &self.to, 1))
            }
            fn ensure_dir(&self, path: &str) -> Result<(), String> {
                LocalEndpoint.ensure_dir(&path.replacen(&self.from, &self.to, 1))
            }
            fn remove_file(&self, path: &str) -> Result<(), String> {
                LocalEndpoint.remove_file(&path.replacen(&self.from, &self.to, 1))
            }
            fn remove_dir_if_empty(&self, path: &str) -> Result<(), String> {
                LocalEndpoint.remove_dir_if_empty(&path.replacen(&self.from, &self.to, 1))
            }
            fn open_read(&self, path: &str) -> Result<(Arc<dyn ChunkReader>, OpenedRead), String> {
                LocalEndpoint.open_read(&path.replacen(&self.from, &self.to, 1))
            }
            fn open_write(
                &self,
                path: &str,
                size: u64,
                mtime_ms: u64,
                job: &str,
            ) -> Result<(Arc<dyn Sink>, Vec<usize>), String> {
                LocalEndpoint.open_write(
                    &path.replacen(&self.from, &self.to, 1),
                    size,
                    mtime_ms,
                    job,
                )
            }
            fn discard(&self, path: &str, job: &str) -> Result<(), String> {
                LocalEndpoint.discard(&path.replacen(&self.from, &self.to, 1), job)
            }
            fn ping(&self) -> Result<(), String> {
                Ok(())
            }
            fn via(&self) -> Option<&'static str> {
                None
            }
        }
        let near = Scratch::new("far-same-name-near");
        let far = Scratch::new("far-same-name-far");
        near.write(
            &format!("docs{SEP}notes.txt"),
            b"the newer one, a little longer",
        );
        far.write(&format!("docs{SEP}notes.txt"), b"old");
        let jobs = Scratch::new("far-same-name-jobs");
        let engine = make_engine(
            jobs.dir.clone(),
            None,
            Some(Arc::new(FarDisk {
                from: near.root.clone(),
                to: far.root.clone(),
            })),
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![near.path(&format!("docs{SEP}notes.txt"))],
                Some("d"),
                near.path("docs"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        assert_eq!(job.state, JobState::Waiting, "{job:?}");
        assert_eq!(job.conflicts.len(), 1, "{job:?}");
        assert_eq!(job.conflicts[0].rel_path, "notes.txt");
        // The far side keeps its old file until the question is answered.
        assert_eq!(far.read(&format!("docs{SEP}notes.txt")), b"old");
    }

    /// A move whose source is gone and whose file stands at the
    /// destination had already arrived (an interrupted move, its record
    /// lost): it is recognized when it is met again, the way a copy is —
    /// not named a failure.
    #[test]
    fn an_interrupted_move_whose_file_arrived_is_done_not_failed() {
        let dir = Scratch::new("move-arrived");
        dir.write(&format!("src{SEP}a-waits.txt"), b"one");
        dir.write(&format!("src{SEP}z-gone.txt"), b"two");
        dir.write(&format!("to{SEP}a-waits.txt"), b"the old one");
        let jobs = Scratch::new("move-arrived-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![
                    dir.path(&format!("src{SEP}a-waits.txt")),
                    dir.path(&format!("src{SEP}z-gone.txt")),
                ],
                Some("d"),
                dir.path("to"),
            ))
            .expect("the job");
        let waiting = wait_for(&engine, &id, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        assert_eq!(waiting.state, JobState::Waiting, "{waiting:?}");
        // While the question waits (the walk holds its listing), the second
        // file "arrives": gone from the source, standing at the
        // destination — as an earlier run of the job would have left it.
        std::fs::remove_file(local::fs_path(&dir.path(&format!("src{SEP}z-gone.txt"))))
            .expect("the source, to be gone");
        dir.write(&format!("to{SEP}z-gone.txt"), b"two");
        engine
            .resolve(&id, Resolution::Skip, false)
            .expect("the decision");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(job.error.is_none(), "{job:?}");
    }

    #[test]
    fn keep_both_and_skip_and_apply_to_all() {
        let dir = Scratch::new("conflict2");
        dir.folder("to");
        for name in ["a.txt", "b.txt", "c.txt"] {
            dir.write(
                &format!("src{SEP}{name}"),
                format!("new {name}, a little longer").as_bytes(),
            );
            dir.write(&format!("to{SEP}{name}"), format!("old {name}").as_bytes());
        }
        dir.write(&format!("to{SEP}a (copy 2).txt"), b"an owner's file");
        dir.write(&format!("to{SEP}a (copy 3).txt"), b"an owner's file");
        let jobs = Scratch::new("conflict2-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let files = || {
            ["a.txt", "b.txt", "c.txt"]
                .map(|name| dir.path(&format!("src{SEP}{name}")))
                .to_vec()
        };
        let id = engine
            .copy(args(JobKind::Copy, None, files(), None, dir.path("to")))
            .expect("the job");
        // The listing is sorted: a.txt comes first.
        let waiting = wait_for(&engine, &id, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        assert_eq!(waiting.state, JobState::Waiting, "{waiting:?}");
        assert_eq!(waiting.conflicts[0].rel_path, "a.txt");
        // Keep both, for everything that follows.
        engine
            .resolve(&id, Resolution::KeepBoth, true)
            .expect("the decision");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(
            dir.read(&format!("to{SEP}a (copy 4).txt")),
            b"new a.txt, a little longer",
            "the free name is taken, not the first one tried"
        );
        assert_eq!(
            dir.read(&format!("to{SEP}b (copy 2).txt")),
            b"new b.txt, a little longer"
        );
        assert_eq!(
            dir.read(&format!("to{SEP}c (copy 2).txt")),
            b"new c.txt, a little longer"
        );
        for kept in [
            "a.txt",
            "b.txt",
            "c.txt",
            "a (copy 2).txt",
            "a (copy 3).txt",
        ] {
            assert!(dir.exists(&format!("to{SEP}{kept}")), "{kept} stays");
        }
        assert_eq!(dir.read(&format!("to{SEP}a.txt")), b"old a.txt");
        // Once more, skipping: nothing changes, and nothing waits twice.
        let again = engine
            .copy(args(JobKind::Copy, None, files(), None, dir.path("to")))
            .expect("the job");
        wait_for(&engine, &again, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        engine
            .resolve(&again, Resolution::Skip, true)
            .expect("the decision");
        let job = wait_for(&engine, &again, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(dir.read(&format!("to{SEP}a.txt")), b"old a.txt");
        assert_eq!(dir.read(&format!("to{SEP}b.txt")), b"old b.txt");
        assert_eq!(
            dir.read(&format!("to{SEP}a (copy 2).txt")),
            b"an owner's file"
        );
    }

    #[test]
    fn a_paused_job_waiting_for_a_decision_asks_again_when_resumed() {
        let dir = Scratch::new("conflict3");
        dir.folder("to");
        dir.write(
            &format!("src{SEP}a.txt"),
            b"the newer content, a little longer",
        );
        dir.write(&format!("to{SEP}a.txt"), b"the old content");
        let jobs = Scratch::new("conflict3-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path(&format!("src{SEP}a.txt"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| job.state == JobState::Waiting);
        engine.action(&id, JobAction::Pause).expect("pause");
        assert_eq!(settled_and_gone(&engine, &id).state, JobState::Paused);
        engine.action(&id, JobAction::Resume).expect("resume");
        let again = wait_for(&engine, &id, |job| {
            job.state == JobState::Waiting || settled(job)
        });
        assert_eq!(again.state, JobState::Waiting, "{again:?}");
        engine
            .resolve(&id, Resolution::Skip, false)
            .expect("the decision");
        assert_eq!(wait_for(&engine, &id, settled).state, JobState::Done);
        assert_eq!(dir.read(&format!("to{SEP}a.txt")), b"the old content");
    }

    #[test]
    fn a_copy_of_the_same_file_is_not_asked_about_but_a_move_onto_a_namesake_is() {
        let dir = Scratch::new("samefile");
        dir.folder("to");
        dir.write(&format!("src{SEP}a.txt"), &pattern(7, 1));
        // A copy from an earlier day: same bytes, same date.
        dir.write(&format!("to{SEP}a.txt"), &pattern(7, 1));
        let at = dir.path(&format!("to{SEP}a.txt"));
        let when = UNIX_EPOCH + Duration::from_millis(1_500_000_000_000);
        for path in [dir.path(&format!("src{SEP}a.txt")), at.clone()] {
            File::options()
                .write(true)
                .open(local::fs_path(&path))
                .expect("open")
                .set_times(std::fs::FileTimes::new().set_modified(when))
                .expect("date");
        }
        let jobs = Scratch::new("samefile-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path(&format!("src{SEP}a.txt"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        assert_eq!(
            wait_for(&engine, &id, settled).state,
            JobState::Done,
            "copied again: nothing to ask, nothing to send"
        );
        // A move: the same namesake waits for a decision, and the source
        // stays until it is given.
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![dir.path(&format!("src{SEP}a.txt"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        assert_eq!(
            wait_for(&engine, &id, |job| job.state == JobState::Waiting
                || settled(job))
            .state,
            JobState::Waiting
        );
        assert!(dir.exists(&format!("src{SEP}a.txt")));
        engine
            .resolve(&id, Resolution::Overwrite, false)
            .expect("the decision");
        assert_eq!(wait_for(&engine, &id, settled).state, JobState::Done);
        assert!(!dir.exists(&format!("src{SEP}a.txt")));
        assert_eq!(dir.read(&format!("to{SEP}a.txt")), pattern(7, 1));
    }

    #[test]
    fn a_file_moved_onto_itself_stays() {
        let dir = Scratch::new("selfmove");
        dir.write(&format!("box{SEP}x.txt"), b"stays");
        let jobs = Scratch::new("selfmove-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![dir.path(&format!("box{SEP}x.txt"))],
                None,
                dir.path("box"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(dir.read(&format!("box{SEP}x.txt")), b"stays");
    }

    #[test]
    fn the_destination_inside_the_source_is_refused() {
        let dir = Scratch::new("inside");
        dir.write(&format!("from{SEP}a.txt"), b"a");
        let jobs = Scratch::new("inside-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let why = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path("from")],
                None,
                dir.path(&format!("from{SEP}sub")),
            ))
            .unwrap_err();
        assert!(why.starts_with("The destination is inside"), "{why}");
        assert!(
            engine
                .copy(args(
                    JobKind::Copy,
                    None,
                    vec![dir.path("from")],
                    None,
                    dir.path("nowhere")
                ))
                .unwrap_err()
                .starts_with("There is no folder")
        );
        assert!(
            engine
                .copy(args(
                    JobKind::Copy,
                    None,
                    vec![dir.path("nowhere")],
                    None,
                    dir.path("from")
                ))
                .unwrap_err()
                .starts_with("There is nothing at")
        );
        assert!(
            engine
                .copy(args(JobKind::Copy, None, vec![], None, dir.path("from")))
                .unwrap_err()
                .contains("Nothing was selected")
        );
        assert!(engine.jobs().is_empty(), "no job was made");
    }

    #[test]
    fn a_cancel_removes_the_partial_copy() {
        let dir = Scratch::new("cancel");
        dir.folder("to");
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(150 * transfer::CHUNK, 6),
        );
        let src = flaky(0, 25);
        let jobs = Scratch::new("cancel-jobs");
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![dir.path(&format!("src{SEP}big.bin"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| job.done_bytes > 0);
        engine.action(&id, JobAction::Cancel).expect("cancel");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Cancelled, "{job:?}");
        assert!(!dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.part")));
        assert!(!dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.journal")));
        assert!(!dir.exists(&format!("to{SEP}big.bin")));
        engine.action(&id, JobAction::Remove).expect("remove");
        assert!(engine.jobs().is_empty());
        assert!(!jobs.dir.join(format!("{id}.json")).exists());
    }

    #[test]
    fn actions_on_what_is_not_there_are_refused() {
        let jobs = Scratch::new("none-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        for action in [JobAction::Pause, JobAction::Cancel, JobAction::Remove] {
            assert!(engine.action("nope", action).is_err());
        }
        assert!(engine.resolve("nope", Resolution::Skip, true).is_err());
    }

    /// Another letter case is still inside: a destination typed in lower
    /// case is not a way round the guard.
    #[test]
    fn a_destination_inside_the_source_in_another_case_is_refused() {
        let dir = Scratch::new("inside-case");
        dir.folder("from");
        dir.write(&format!("from{SEP}a.txt"), b"x");
        let jobs = Scratch::new("inside-case-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let source = dir.path("from");
        let typed = format!("{}{SEP}backup", source.to_lowercase());
        let why = engine
            .copy(args(JobKind::Copy, None, vec![source.clone()], None, typed))
            .expect_err("inside, whatever the case");
        assert!(why.contains("inside the folder"), "{why}");
        let why = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![source.to_uppercase()],
                None,
                format!("{source}{SEP}backup"),
            ))
            .expect_err("inside, the source in another case");
        assert!(why.contains("inside the folder"), "{why}");
    }

    /// A junction is the folder it leads to. Copying that folder into
    /// itself through one had the job copy the copy into itself, down five
    /// hundred levels; and a file moved onto itself through one, answered
    /// "overwrite", was overwritten by itself and then removed.
    #[test]
    fn a_junction_is_the_folder_it_leads_to() {
        let dir = Scratch::new("junction");
        dir.folder("real");
        dir.write(&format!("real{SEP}a.txt"), b"the one file");
        let link = dir.path("link");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&link)
            .arg(dir.path("real"))
            .output()
            .expect("cmd, for the junction");
        assert!(
            made.status.success(),
            "mklink: {}",
            String::from_utf8_lossy(&made.stderr)
        );
        assert!(local::inside(&format!("{link}{SEP}anywhere"), &dir.path("real")).expect("asked"));
        let jobs = Scratch::new("junction-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let why = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path("real")],
                None,
                format!("{link}{SEP}backup"),
            ))
            .expect_err("inside, through the junction");
        assert!(why.contains("inside the folder"), "{why}");
        // One file, two names: a move from one to the other is nothing to
        // do — asked about nothing, removed nothing.
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![format!("{link}{SEP}a.txt")],
                None,
                dir.path("real"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert_eq!(dir.read(&format!("real{SEP}a.txt")), b"the one file");
    }

    /// A move's copy is only as good as its source was while it was read:
    /// one that changed under the reading is left where it is.
    #[test]
    fn a_source_that_changes_under_a_move_is_left_where_it_is() {
        let dir = Scratch::new("grow");
        dir.folder("to");
        let big = 6 * transfer::CHUNK + 5;
        let source = dir.path(&format!("from{SEP}big.bin"));
        dir.write(&format!("from{SEP}big.bin"), &pattern(big, 9));
        let src = Flaky::endpoint(0, 1);
        *lock(&src.0.grow) = Some((6, source.clone()));
        let jobs = Scratch::new("grow-jobs");
        let engine = make_engine(jobs.dir.clone(), Some(src as Arc<dyn Endpoint>), None);
        let id = engine
            .copy(args(
                JobKind::Move,
                Some("s"),
                vec![source.clone()],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Failed, "{job:?}");
        assert!(
            job.error
                .as_deref()
                .is_some_and(|why| why.contains("changed while it was being moved")),
            "{job:?}"
        );
        let kept = local::stat(&source).expect("stat").expect("still there");
        assert_eq!(
            kept.size_bytes,
            big as u64 + 3,
            "the source grew, and stayed"
        );
        assert!(
            !dir.exists(&format!("to{SEP}big.bin")),
            "nothing was put under its name"
        );
    }

    /// Links left out are said with what could not be done — and are not
    /// files failing in a row: a folder of links is no reason to stop.
    #[test]
    fn links_left_out_do_not_stop_a_job_but_failures_do() {
        let dir = Scratch::new("notes");
        dir.folder("to");
        dir.write(&format!("from{SEP}a.txt"), b"x");
        let jobs = Scratch::new("notes-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path("from")],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        assert_eq!(wait_for(&engine, &id, settled).state, JobState::Done);
        let slot = engine.slot(&id).expect("the slot");
        for n in 0..STREAK + 5 {
            assert_eq!(
                engine.push_note(
                    &slot,
                    &format!("link{n}"),
                    "it is a link; links are not copied".to_owned()
                ),
                Flow::Next
            );
        }
        assert!(lock(&slot.ctl.abort).is_none(), "links stopped the job");
        assert_eq!(
            slot.with(|s| s.failures.len()),
            STREAK + 5,
            "and they are said"
        );
        for _ in 0..STREAK {
            engine.push_failure(&slot, "a.bin", "would not go".to_owned());
        }
        assert!(
            lock(&slot.ctl.abort).is_some(),
            "{STREAK} files failing in a row stop the job"
        );
    }

    /// A crash leaves a whole temporary beside a record: it is let go, not
    /// read as a second job. A file that claims an id of its own making is
    /// no job of this engine's.
    #[test]
    fn a_half_written_record_and_a_foreign_one_are_not_jobs() {
        let dir = Scratch::new("records");
        dir.folder("to");
        dir.write(&format!("from{SEP}a.txt"), b"x");
        let jobs = Scratch::new("records-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Copy,
                None,
                vec![dir.path("from")],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        settled_and_gone(&engine, &id);
        let record = std::fs::read(jobs.dir.join(format!("{id}.json"))).expect("the record");
        std::fs::write(jobs.dir.join(format!("{id}.json.tmp")), &record).expect("the temporary");
        let foreign = String::from_utf8(record.clone())
            .expect("text")
            .replace(&id, "../escape");
        std::fs::write(jobs.dir.join("j1-1.json"), foreign).expect("the foreign record");
        drop(engine);
        let engine = make_engine(jobs.dir.clone(), None, None);
        let listed = engine.jobs();
        assert_eq!(listed.len(), 1, "{listed:?}");
        assert_eq!(listed[0].id, id);
        assert!(
            !jobs.dir.join(format!("{id}.json.tmp")).exists(),
            "the leftover temporary is let go"
        );
    }

    /// A job removed takes its partial copy with it: left, it would stay
    /// on the destination's disk for good.
    #[test]
    fn a_removed_job_takes_its_partial_copy_with_it() {
        let dir = Scratch::new("remove");
        dir.folder("to");
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(150 * transfer::CHUNK, 3),
        );
        let src = flaky(0, 25);
        let jobs = Scratch::new("remove-jobs");
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![dir.path(&format!("src{SEP}big.bin"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| job.done_bytes > 0);
        engine.action(&id, JobAction::Pause).expect("pause");
        settled_and_gone(&engine, &id);
        assert!(dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.part")));
        engine.action(&id, JobAction::Remove).expect("remove");
        assert!(engine.jobs().is_empty());
        assert!(!dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.part")));
        assert!(!dir.exists(&format!("to{SEP}big.bin.deeparzak-{id}.journal")));
    }

    /// After a restart the bar is where the job is: what was finished
    /// before is not shown as still to do.
    #[test]
    fn after_a_restart_the_bar_is_where_the_job_is() {
        let dir = Scratch::new("bar");
        dir.folder("to");
        dir.write(&format!("src{SEP}0small.txt"), b"small");
        dir.write(
            &format!("src{SEP}big.bin"),
            &pattern(150 * transfer::CHUNK, 3),
        );
        let jobs = Scratch::new("bar-jobs");
        let src = flaky(0, 25);
        let engine = make_engine(
            jobs.dir.clone(),
            Some(src.clone() as Arc<dyn Endpoint>),
            None,
        );
        let id = engine
            .copy(args(
                JobKind::Copy,
                Some("s"),
                vec![dir.path("src")],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        wait_for(&engine, &id, |job| {
            job.done_files == 1 && job.done_bytes > 5
        });
        engine.action(&id, JobAction::Pause).expect("pause");
        settled_and_gone(&engine, &id);
        drop(engine);
        let engine = make_engine(jobs.dir.clone(), Some(src as Arc<dyn Endpoint>), None);
        let loaded = engine.job(&id).expect("still there");
        assert_eq!(loaded.state, JobState::Paused);
        assert_eq!(loaded.done_files, 1);
        assert_eq!(loaded.done_bytes, 5, "the small file's bytes, not zero");
    }

    /// The one fact about what would be overwritten: its size.
    #[test]
    fn a_conflict_says_how_large_the_file_at_the_destination_is() {
        let dir = Scratch::new("conflict-size");
        dir.folder("to");
        dir.write(&format!("from{SEP}a.txt"), b"source");
        dir.write(&format!("to{SEP}a.txt"), b"destination, longer");
        let jobs = Scratch::new("conflict-size-jobs");
        let engine = make_engine(jobs.dir.clone(), None, None);
        let id = engine
            .copy(args(
                JobKind::Move,
                None,
                vec![dir.path(&format!("from{SEP}a.txt"))],
                None,
                dir.path("to"),
            ))
            .expect("the job");
        let job = wait_for(&engine, &id, |job| job.state == JobState::Waiting);
        let conflict = &job.conflicts[0];
        assert_eq!(
            (conflict.size_bytes, conflict.existing_bytes),
            (6, Some(19)),
            "{conflict:?}"
        );
        engine.action(&id, JobAction::Cancel).expect("cancel");
    }
}
