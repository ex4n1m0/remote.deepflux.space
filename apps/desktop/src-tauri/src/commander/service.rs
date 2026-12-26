//! The file service (ADR-025): what another computer's Commander talks to
//! on this one. It answers only over a sealed channel whose peer proved
//! the key the account server signed for it ([`crate::commander::relay`]
//! starts one per connection). Every answer is this computer's own files
//! through [`super::local`].
//!
//! The other side of the same coin — the endpoint a job uses for another
//! machine — is [`RemoteEndpoint`].
//!
//! What the service tells the app is names of operations and how they
//! went, never a path: that is what the audit line is allowed to hold.

use super::engine::{Endpoint, is_link, link_error};
use super::journal::{self, chunk_len};
use super::local;
use super::transfer::{CHUNK, ChunkReader, LocalReader, OpenedRead, Receive, Sink};
use super::wire::{Handler, Rpc, arg_bool, arg_str, arg_u64};
use super::{Listing, Stat};
use serde::Serialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

/// An open file, or a file being received: by handle, for one connection.
enum Open {
    Read(Arc<LocalReader>),
    Write(Arc<Receive>),
}

struct Held {
    open: Open,
    used: Instant,
}

/// The most files one connection holds open at once.
const HELD_MAX: usize = 64;
/// A file nobody has asked about for this long is let go of.
const HELD_IDLE: Duration = Duration::from_secs(600);
/// The most paths one Recycle Bin call names.
const TRASH_MAX: usize = 1_000;
/// What one entry of a missing-parts list costs at worst in its JSON
/// (a number of up to eight digits, with its comma).
const MISSING_EACH: usize = 11;

/// What the service tells the app: an operation's name, and how it went.
pub type Notice = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// This machine's screen, as `(width, height, jpeg)` — the screenshot
/// button on another computer's page.
pub type Capture = Arc<dyn Fn() -> Result<(u32, u32, Vec<u8>), String> + Send + Sync>;

/// This machine's direct-path candidates, as the direct endpoint lists
/// them ([`super::direct::Direct::addresses`]) — the answer to another
/// computer's proposal (ADR-027).
pub type Addresses = Arc<dyn Fn() -> Vec<SocketAddr> + Send + Sync>;

pub struct FileService {
    held: Mutex<HashMap<u64, Held>>,
    next: AtomicU64,
    notice: Notice,
    /// The Settings switch, asked at every call: a session that was open
    /// when file access went off stops serving at that moment, not at the
    /// next sign-out. `None` in the tests (always on).
    allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    /// This machine's screen, as `(width, height, jpeg)` — the screenshot
    /// button on another computer's page. `None` in the tests.
    capture: Option<Capture>,
    /// This machine's direct-path candidates, behind the direct proposal
    /// (ADR-027). `None` in the tests, or where the service is built
    /// without the direct endpoint: the proposal is answered with "the
    /// direct path is not available here".
    addresses: Option<Addresses>,
    /// The session's tally: files read, files received, changes made.
    read: AtomicU64,
    received: AtomicU64,
    changed: AtomicU64,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn reply<T: Serialize>(value: T) -> Result<(Value, Vec<u8>), String> {
    serde_json::to_value(value)
        .map(|value| (value, Vec::new()))
        .map_err(|e| e.to_string())
}

fn nothing() -> Result<(Value, Vec<u8>), String> {
    Ok((json!({}), Vec::new()))
}

fn got<T: serde::de::DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value)
        .map_err(|_| "The other computer's answer was not understood".to_owned())
}

/// A job's id, as a name's part: letters, digits and dashes, 64 at most.
fn safe_job_id(job: &str) -> Result<(), String> {
    if job.is_empty()
        || job.len() > 64
        || !job.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err("The copy's id is not one this app gives".to_owned());
    }
    Ok(())
}

impl FileService {
    pub fn new(notice: Notice) -> Arc<Self> {
        Self::with_switch(notice, None)
    }

    /// The Settings switch in front of every call (the app passes
    /// [`crate::commander::host`]'s reading of the setting).
    pub fn with_switch(
        notice: Notice,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    ) -> Arc<Self> {
        Self::with_camera(notice, allowed, None)
    }

    /// The app's service: the switch in front of every call, and this
    /// machine's screen behind the screenshot call.
    pub fn with_camera(
        notice: Notice,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        capture: Option<Capture>,
    ) -> Arc<Self> {
        Self::with_addresses(notice, allowed, capture, None)
    }

    /// The app's service with the direct path behind it: the switch, the
    /// screen, and this machine's direct-path candidates for the direct
    /// proposal's answer (ADR-027).
    pub fn with_addresses(
        notice: Notice,
        allowed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        capture: Option<Capture>,
        addresses: Option<Addresses>,
    ) -> Arc<Self> {
        Arc::new(Self {
            held: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            notice,
            allowed,
            capture,
            addresses,
            read: AtomicU64::new(0),
            received: AtomicU64::new(0),
            changed: AtomicU64::new(0),
        })
    }

    /// The session's tally: files read, files received, changes made.
    pub fn tally(&self) -> (u64, u64, u64) {
        (
            self.read.load(Ordering::Relaxed),
            self.received.load(Ordering::Relaxed),
            self.changed.load(Ordering::Relaxed),
        )
    }

    fn said(&self, action: &str, outcome: &str) {
        (self.notice)(action, outcome);
    }

    /// Keeps an open file and answers its handle; files idle for long, or
    /// too many at once, are let go of first.
    fn hold(&self, open: Open) -> u64 {
        let mut held = lock(&self.held);
        let now = Instant::now();
        if held.len() >= HELD_MAX {
            held.retain(|_, file| now.duration_since(file.used) < HELD_IDLE);
            while held.len() >= HELD_MAX {
                if let Some(oldest) = held
                    .iter()
                    .min_by_key(|(_, file)| file.used)
                    .map(|(id, _)| *id)
                {
                    held.remove(&oldest);
                }
            }
        }
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        held.insert(id, Held { open, used: now });
        id
    }

    fn with_read<T>(
        &self,
        handle: u64,
        f: impl FnOnce(&Arc<LocalReader>) -> Result<T, String>,
    ) -> Result<T, String> {
        let reader = match lock(&self.held).get_mut(&handle) {
            Some(Held {
                open: Open::Read(reader),
                used,
            }) => {
                *used = Instant::now();
                Arc::clone(reader)
            }
            _ => return Err("The file is not open on this computer any more".to_owned()),
        };
        f(&reader)
    }

    fn with_write<T>(
        &self,
        handle: u64,
        f: impl FnOnce(&Arc<Receive>) -> Result<T, String>,
    ) -> Result<T, String> {
        let sink = match lock(&self.held).get_mut(&handle) {
            Some(Held {
                open: Open::Write(sink),
                used,
            }) => {
                *used = Instant::now();
                Arc::clone(sink)
            }
            _ => return Err("The file is not being received on this computer any more".to_owned()),
        };
        f(&sink)
    }

    /// A change on this computer, told to the app by its name.
    fn change<T: Serialize>(
        &self,
        action: &'static str,
        work: impl FnOnce() -> Result<T, String>,
    ) -> Result<(Value, Vec<u8>), String> {
        match work() {
            Ok(made) => {
                self.changed.fetch_add(1, Ordering::Relaxed);
                self.said(action, "ok");
                reply(made)
            }
            Err(why) => {
                self.said(action, "refused");
                Err(why)
            }
        }
    }
}

impl Handler for FileService {
    fn handle(&self, op: &str, args: &Value, data: Vec<u8>) -> Result<(Value, Vec<u8>), String> {
        // The Settings switch is asked at every call, not only when a
        // connection is offered: one that was open when file access went
        // off stops serving now. A ping is connection housekeeping — it
        // passes, so the other side hears the refusal in words instead of
        // a dropped line.
        if op != "ping" && self.allowed.as_ref().is_some_and(|allowed| !allowed()) {
            return Err(
                "File access from other computers is switched off on this machine".to_owned(),
            );
        }
        // Nothing on a network place is reached for another computer: this
        // one would sign in to a host of that computer's choosing. A path
        // Windows would not take is refused here, not passed on for an
        // operation to be lax about (the read of a file never looked at it
        // again); and so is one whose own links lead to a share.
        let named = args.get("path").into_iter().chain(
            args.get("paths")
                .and_then(Value::as_array)
                .into_iter()
                .flatten(),
        );
        for path in named.filter_map(Value::as_str) {
            let clean = local::normalize(path)?;
            if local::is_network(&clean) || local::leads_to_network(&clean) {
                return Err("A network folder is not reached from another computer".to_owned());
            }
        }
        match op {
            "ping" => nothing(),
            "roots" => reply(local::roots()),
            "stat" => reply(local::stat(arg_str(args, "path")?)?),
            "list" => reply(local::list(arg_str(args, "path")?)?),
            "mkdir" => self.change("new folder", || local::mkdir_p(arg_str(args, "path")?)),
            "rename" => self.change("rename", || {
                local::rename(arg_str(args, "path")?, arg_str(args, "newName")?)
            }),
            "ensureDir" => self.change("new folder", || {
                local::ensure_dir(arg_str(args, "path")?).map(|_| json!({}))
            }),
            "removeFile" => self.change("remove file", || {
                local::remove_file(arg_str(args, "path")?).map(|_| json!({}))
            }),
            "removeDir" => self.change("remove folder", || {
                local::remove_dir_if_empty(arg_str(args, "path")?).map(|_| json!({}))
            }),
            // What a Recycle Bin call WOULD do to these paths, so the
            // other computer can ask its person in true words before
            // anything is asked of Windows: how many would be recycled,
            // how many deleted for good (their drive's Bin is off).
            "trashPlan" => reply(local::trash_plan(&arg_str_list(args, "paths")?)?),
            "trash" => {
                let paths = arg_str_list(args, "paths")?;
                let outcome = match local::trash(&paths) {
                    Ok(outcome) => outcome,
                    Err(why) => {
                        self.said("recycle bin", "refused");
                        return Err(why);
                    }
                };
                self.changed.fetch_add(1, Ordering::Relaxed);
                self.said(
                    "recycle bin",
                    &format!(
                        "{} recycled, {} deleted for good, {} left",
                        outcome.trashed,
                        outcome.destroyed,
                        outcome.failed.len()
                    ),
                );
                reply(outcome)
            }
            // The direct path's negotiation (ADR-027, Phase 1): another
            // computer of this account offers its candidate addresses;
            // this one answers its own, so the side that dials knows
            // where to try. The caller's list is held to the same bound
            // this machine offers at (eight), and every entry has to be
            // an address. A service without the direct endpoint behind it
            // answers an error — and so does an app from before this op,
            // its unknown-op one — which the caller reads as "stay on the
            // relay".
            "direct_proposal" => {
                let offered = super::wire::arg(args, "addrs")?
                    .as_array()
                    .filter(|list| list.len() <= super::direct::DIRECT_ADDR_CAP)
                    .ok_or("The call's addrs are not a short list of addresses")?;
                for one in offered {
                    one.as_str()
                        .and_then(|text| text.parse::<SocketAddr>().ok())
                        .ok_or("The call's addrs hold something that is not an address")?;
                }
                let mine = self
                    .addresses
                    .as_ref()
                    .ok_or("The direct path is not available here")?;
                reply(
                    json!({ "addrs": mine().iter().map(|at| at.to_string()).collect::<Vec<_>>() }),
                )
            }
            // The screenshot button on another computer's page: this
            // machine's picture as it is now — the same one its own agent
            // takes (JPEG, long edge ≤ 1600 px, well under one message).
            // Behind the same switch as everything else.
            "screenshot" => {
                let take = self
                    .capture
                    .as_ref()
                    .ok_or_else(|| "That computer cannot take a screenshot here".to_owned())?;
                let (width, height, jpeg) = match take() {
                    Ok(shot) => shot,
                    Err(why) => {
                        self.said("screenshot", "refused");
                        return Err(why);
                    }
                };
                self.said("screenshot", "ok");
                Ok((json!({ "width": width, "height": height }), jpeg))
            }
            "openRead" => {
                let path = arg_str(args, "path")?;
                let opened = LocalReader::open(path);
                let (reader, opened) = match opened {
                    Ok(opened) => opened,
                    Err(why) => {
                        self.said("read a file", "refused");
                        return Err(why);
                    }
                };
                self.read.fetch_add(1, Ordering::Relaxed);
                self.said("read a file", "ok");
                let handle = self.hold(Open::Read(reader));
                Ok((
                    json!({ "handle": handle, "size": opened.size, "mtimeMs": opened.mtime_ms }),
                    Vec::new(),
                ))
            }
            "read" => {
                let (handle, index) = (arg_u64(args, "handle")?, arg_u64(args, "index")? as usize);
                let mut out = Vec::with_capacity(CHUNK);
                self.with_read(handle, |reader| reader.read_chunk(index, &mut out))?;
                if out.len() > super::wire::DATA_CAP {
                    return Err("A part of the file is longer than the channel carries".to_owned());
                }
                Ok((json!({}), out))
            }
            "closeRead" => {
                lock(&self.held).remove(&arg_u64(args, "handle")?);
                nothing()
            }
            "begin" => {
                let (path, job) = (arg_str(args, "path")?, arg_str(args, "job")?);
                safe_job_id(job)?;
                let (size, mtime_ms) = (arg_u64(args, "size")?, arg_u64(args, "mtimeMs")?);
                // A file whose missing-parts list cannot fit one message
                // would end the connection at the seal instead of being
                // said: refused here, in words, before anything is made.
                if journal::chunk_count(size)
                    .saturating_mul(MISSING_EACH)
                    .saturating_add(1024)
                    > super::wire::HEAD_CAP
                {
                    return Err(
                        "That file is too large to copy today — the list of its missing parts does not fit one message"
                            .to_owned(),
                    );
                }
                let (sink, missing) = Receive::open(path, size, mtime_ms, job)?;
                let handle = self.hold(Open::Write(Arc::new(sink)));
                Ok((json!({ "handle": handle, "missing": missing }), Vec::new()))
            }
            "write" => {
                let (handle, index) = (arg_u64(args, "handle")?, arg_u64(args, "index")? as usize);
                if data.len() > CHUNK {
                    return Err("A part of the file is longer than the channel carries".to_owned());
                }
                self.with_write(handle, |sink| sink.write_chunk(index, &data))?;
                nothing()
            }
            "finish" => {
                let (handle, overwrite) = (arg_u64(args, "handle")?, arg_bool(args, "overwrite")?);
                self.with_write(handle, |sink| sink.finish(overwrite))?;
                lock(&self.held).remove(&handle);
                self.received.fetch_add(1, Ordering::Relaxed);
                self.changed.fetch_add(1, Ordering::Relaxed);
                self.said("receive a file", "ok");
                nothing()
            }
            "abort" => {
                lock(&self.held).remove(&arg_u64(args, "handle")?);
                nothing()
            }
            "discard" => {
                let (path, job) = (arg_str(args, "path")?, arg_str(args, "job")?);
                safe_job_id(job)?;
                let gone = super::transfer::discard_partial(path, job);
                self.said(
                    "discard a partial",
                    if gone.is_ok() { "ok" } else { "refused" },
                );
                gone.map(|_| (json!({}), Vec::new()))
            }
            _ => Err("The other computer asked for something this app does not have".to_owned()),
        }
    }
}

/// The paths of a Recycle Bin call: text, not too many.
fn arg_str_list(args: &Value, name: &str) -> Result<Vec<String>, String> {
    let list = super::wire::arg(args, name)?
        .as_array()
        .filter(|list| list.len() <= TRASH_MAX)
        .ok_or_else(|| format!("The call's {name} is not a short list of paths"))?;
    list.iter()
        .map(|one| {
            one.as_str()
                .map(str::to_owned)
                .ok_or_else(|| format!("The call's {name} has something that is not a path"))
        })
        .collect()
}

// ---------------------------------------------------------------------------
// the other side: another computer's files, for a job
// ---------------------------------------------------------------------------

/// Another computer's files, over one sealed connection to its file
/// service. A call that fails because the connection is gone refuses with
/// the link's error ([`super::engine::LINK`]), so a job waits for the
/// computer instead of failing the file.
pub struct RemoteEndpoint {
    pub rpc: Arc<Rpc>,
}

struct RemoteReader {
    rpc: Arc<Rpc>,
    handle: u64,
    size: u64,
}

impl ChunkReader for RemoteReader {
    fn read_chunk(&self, index: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let (_, data) = self.rpc.call_with(
            "read",
            json!({ "handle": self.handle, "index": index }),
            Vec::new(),
        )?;
        let want = chunk_len(self.size, index);
        if want == 0 || data.len() != want {
            return Err(format!(
                "A part of the file came {} bytes long where {want} were expected",
                data.len()
            ));
        }
        *out = data;
        Ok(())
    }
}

impl Drop for RemoteReader {
    fn drop(&mut self) {
        let _ = self.rpc.call("closeRead", json!({ "handle": self.handle }));
    }
}

struct RemoteSink {
    rpc: Arc<Rpc>,
    handle: u64,
}

impl Sink for RemoteSink {
    fn write_chunk(&self, index: usize, data: &[u8]) -> Result<(), String> {
        self.rpc.call_with(
            "write",
            json!({ "handle": self.handle, "index": index }),
            data.to_vec(),
        )?;
        Ok(())
    }

    fn finish(&self, overwrite: bool) -> Result<(), String> {
        self.rpc.call(
            "finish",
            json!({ "handle": self.handle, "overwrite": overwrite }),
        )?;
        Ok(())
    }

    fn abort(&self) {
        // Briefly: this is sent while the job is being stopped, and a
        // connection that answers nothing is not worth waiting on.
        let _ = self
            .rpc
            .call_briefly("abort", json!({ "handle": self.handle }));
    }
}

impl Endpoint for RemoteEndpoint {
    fn stat(&self, path: &str) -> Result<Option<Stat>, String> {
        got(self.rpc.call("stat", json!({ "path": path }))?)
    }

    fn list(&self, dir: &str) -> Result<Listing, String> {
        got(self.rpc.call("list", json!({ "path": dir }))?)
    }

    fn ensure_dir(&self, path: &str) -> Result<(), String> {
        self.rpc.call("ensureDir", json!({ "path": path }))?;
        Ok(())
    }

    fn remove_file(&self, path: &str) -> Result<(), String> {
        self.rpc.call("removeFile", json!({ "path": path }))?;
        Ok(())
    }

    fn remove_dir_if_empty(&self, path: &str) -> Result<(), String> {
        self.rpc.call("removeDir", json!({ "path": path }))?;
        Ok(())
    }

    fn open_read(&self, path: &str) -> Result<(Arc<dyn ChunkReader>, OpenedRead), String> {
        let value = self.rpc.call("openRead", json!({ "path": path }))?;
        let (size, mtime_ms, handle) = (
            value["size"]
                .as_u64()
                .ok_or("The other computer did not say how long the file is")?,
            value["mtimeMs"]
                .as_u64()
                .ok_or("The other computer did not say the file's date")?,
            value["handle"]
                .as_u64()
                .ok_or("The other computer did not hand the file over")?,
        );
        Ok((
            Arc::new(RemoteReader {
                rpc: Arc::clone(&self.rpc),
                handle,
                size,
            }),
            OpenedRead { size, mtime_ms },
        ))
    }

    fn open_write(
        &self,
        path: &str,
        size: u64,
        mtime_ms: u64,
        job: &str,
    ) -> Result<(Arc<dyn Sink>, Vec<usize>), String> {
        let value = self.rpc.call(
            "begin",
            json!({ "path": path, "size": size, "mtimeMs": mtime_ms, "job": job }),
        )?;
        let handle = value["handle"]
            .as_u64()
            .ok_or("The other computer did not take the file")?;
        let missing: Vec<usize> = value["missing"]
            .as_array()
            .ok_or("The other computer did not say what the file still needs")?
            .iter()
            .map(|index| index.as_u64().unwrap_or(0) as usize)
            .collect();
        Ok((
            Arc::new(RemoteSink {
                rpc: Arc::clone(&self.rpc),
                handle,
            }),
            missing,
        ))
    }

    fn discard(&self, path: &str, job: &str) -> Result<(), String> {
        // Briefly: sent while a job is being stopped or removed.
        self.rpc
            .call_briefly("discard", json!({ "path": path, "job": job }))?;
        Ok(())
    }

    fn ping(&self) -> Result<(), String> {
        self.rpc.call("ping", json!({})).map(|_| ())
    }

    /// The path is the wrapping endpoint's to know (a direct one or the
    /// relay's, ADR-027); over the one connection this holds it is simply
    /// whatever made it.
    fn via(&self) -> Option<&'static str> {
        None
    }
}

/// Whether an endpoint's refusal means the connection is gone.
pub fn connection_is_gone(why: &str) -> bool {
    is_link(why)
}

/// The refusal of a connection that is not there.
pub fn no_connection() -> String {
    link_error("The other computer is not connected")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::engine::{CopyArgs, Engine, LocalEndpoint};
    use crate::commander::engine::{Job, JobKind, JobState};
    use crate::commander::local::SEP;
    use crate::commander::seal::{Sealed, expected_static, static_key};
    use crate::commander::testkit::{End, Scratch, first_difference, pair, pattern, shake_parts};
    use crate::commander::transfer;
    use modelswarm_identity::InstallationIdentity;
    use std::sync::mpsc;

    /// A side that only calls.
    struct Mute;

    impl Handler for Mute {
        fn handle(&self, _: &str, _: &Value, _: Vec<u8>) -> Result<(Value, Vec<u8>), String> {
            Err("This side only calls".to_owned())
        }
    }

    /// (The static key an installation uses, the one others expect of it.)
    fn keys(seed: u8) -> ([u8; 32], [u8; 32]) {
        let identity = InstallationIdentity::from_bytes(&[seed; 32]);
        (
            static_key(&[seed; 32]),
            expected_static(&identity.public_key_bytes()).expect("a key"),
        )
    }

    struct Served {
        /// The caller's calls to the service.
        rpc: Arc<Rpc>,
        /// The service's end of the same connection.
        service_rpc: Arc<Rpc>,
        service: Arc<FileService>,
        said: mpsc::Receiver<(String, String)>,
        /// Closing both ends the connection, as a socket going does: what
        /// each side wrote is ended for the other.
        caller_end: End,
        service_end: End,
    }

    /// A file service behind a sealed connection, and the caller's end of it.
    /// `switch` puts the Settings switch in front of every call, `capture`
    /// puts this machine's screen behind the screenshot call, and
    /// `addresses` puts the direct path's candidates behind the direct
    /// proposal (ADR-027), as the app does (None in the tests that do not
    /// care).
    fn served_with(
        switch: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
        capture: Option<Capture>,
        addresses: Option<Addresses>,
    ) -> Served {
        let (caller_static, caller_expect) = keys(43);
        let (service_static, service_expect) = keys(44);
        let (left, _left_again, other) = shake_parts(service_static, caller_expect, b"tickets");
        let sealed = Sealed::initiator(
            &mut left.clone(),
            &mut left.clone(),
            &caller_static,
            &service_expect,
            b"tickets",
        )
        .expect("the handshake");
        let service_sealed = other
            .join()
            .expect("the responder thread")
            .expect("the responder's handshake");
        let (tx, said) = mpsc::channel();
        let service = FileService::with_addresses(
            Arc::new(move |action: &str, outcome: &str| {
                let _ = tx.send((action.to_owned(), outcome.to_owned()));
            }),
            switch,
            capture,
            addresses,
        );
        // The stream both talk over after the handshake.
        let (caller_stream, service_stream) = pair();
        let (caller_end, service_end) = (caller_stream.clone(), service_stream.clone());
        let rpc = Rpc::start(
            Arc::new(sealed),
            Box::new(caller_stream.clone()),
            Box::new(caller_stream),
            Arc::new(Mute),
        );
        let service_rpc = Rpc::start(
            Arc::new(service_sealed),
            Box::new(service_stream.clone()),
            Box::new(service_stream),
            service.clone(),
        );
        Served {
            rpc,
            service_rpc,
            service,
            said,
            caller_end,
            service_end,
        }
    }

    fn served() -> Served {
        served_with(None, None, None)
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

    #[test]
    fn the_service_answers_this_computers_files() {
        let dir = Scratch::new("served");
        dir.write(&format!("from{SEP}a.txt"), b"a");
        let served = served();
        let endpoint = RemoteEndpoint {
            rpc: Arc::clone(&served.rpc),
        };
        endpoint.ping().expect("ping");
        assert!(!endpoint.list(&dir.root).expect("list").entries.is_empty());
        assert_eq!(
            endpoint
                .stat(&dir.path(&format!("from{SEP}a.txt")))
                .expect("stat")
                .map(|s| s.size_bytes),
            Some(1)
        );
        let made = served
            .rpc
            .call("mkdir", json!({ "path": dir.path("new") }))
            .expect("mkdir");
        assert_eq!(made, json!(dir.path("new")));
        assert!(dir.exists("new"));
        let renamed = served
            .rpc
            .call(
                "rename",
                json!({ "path": dir.path(&format!("from{SEP}a.txt")), "newName": "b.txt" }),
            )
            .expect("rename");
        assert_eq!(renamed, json!(dir.path(&format!("from{SEP}b.txt"))));
        assert!(!dir.exists(&format!("from{SEP}a.txt")));
        endpoint
            .ensure_dir(&dir.path(&format!("new{SEP}deeper")))
            .expect("ensure");
        endpoint
            .remove_dir_if_empty(&dir.path(&format!("new{SEP}deeper")))
            .expect("remove");
        // What the app is told: names of operations, how they went.
        let mut heard = Vec::new();
        while let Ok(said) = served.said.try_recv() {
            heard.push(said);
        }
        assert_eq!(
            heard,
            vec![
                ("new folder".to_owned(), "ok".to_owned()),
                ("rename".to_owned(), "ok".to_owned()),
                ("new folder".to_owned(), "ok".to_owned()),
                ("remove folder".to_owned(), "ok".to_owned())
            ]
        );
        assert_eq!(served.service.tally(), (0, 0, 4));
        // A drive's root never goes to the Recycle Bin.
        assert!(
            served
                .rpc
                .call("trash", json!({ "paths": [format!("C:{SEP}")] }))
                .is_err()
        );
        assert!(endpoint.stat("relative").is_err(), "paths are absolute");
    }

    #[test]
    fn a_file_is_read_and_received_through_the_connection() {
        let dir = Scratch::new("bytes");
        let len = 3 * CHUNK + 9;
        let bytes = pattern(len, 8);
        let from = dir.path(&format!("box{SEP}in.bin"));
        dir.write(&format!("box{SEP}in.bin"), &bytes);
        let to = dir.path(&format!("box{SEP}out.bin"));
        let served = served();
        let endpoint = RemoteEndpoint {
            rpc: Arc::clone(&served.rpc),
        };
        let (reader, opened) = endpoint.open_read(&from).expect("open");
        assert_eq!(opened.size, len as u64);
        let mut out = Vec::new();
        for index in 0..4 {
            reader.read_chunk(index, &mut out).expect("read");
            let at = index * CHUNK;
            assert_eq!(
                out.as_slice(),
                &bytes[at..(at + CHUNK).min(len)],
                "chunk {index}"
            );
        }
        assert!(reader.read_chunk(4, &mut out).is_err());
        drop(reader);
        let (sink, missing) = endpoint
            .open_write(&to, opened.size, opened.mtime_ms, "jobtest1")
            .expect("begin");
        assert_eq!(missing, vec![0, 1, 2, 3]);
        for index in [1, 3, 0, 2] {
            let at = index * CHUNK;
            sink.write_chunk(index, &bytes[at..(at + CHUNK).min(len)])
                .expect("write");
        }
        sink.finish(false).expect("finish");
        assert!(
            transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
        assert_eq!(
            local::stat(&to).expect("stat").map(|s| s.modified_ms),
            local::stat(&from).expect("stat").map(|s| s.modified_ms),
            "the copy keeps its date"
        );
        // A part that did not arrive is still asked for.
        let half = dir.path(&format!("box{SEP}half.bin"));
        let (sink, _) = endpoint
            .open_write(&half, opened.size, opened.mtime_ms, "jobtest2")
            .expect("begin");
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.abort();
        let (_, missing) = endpoint
            .open_write(&half, opened.size, opened.mtime_ms, "jobtest2")
            .expect("begin again");
        assert_eq!(missing, vec![1, 2, 3]);
        endpoint.discard(&half, "jobtest2").expect("discard");
        assert!(!dir.exists(&format!("box{SEP}half.bin.deeparzak-jobtest2.part")));
        assert_eq!(served.service.tally(), (1, 1, 1));
        // Both halves of the transfer are audited: the read on this side,
        // the receive on the other (one line each, in the order they went).
        let mut said = Vec::new();
        while let Ok(line) = served.said.try_recv() {
            said.push(line);
        }
        assert!(
            said.iter()
                .any(|(what, how)| what == "read a file" && how == "ok"),
            "{said:?}"
        );
        assert!(
            said.iter()
                .any(|(what, how)| what == "receive a file" && how == "ok"),
            "{said:?}"
        );
    }

    #[test]
    fn a_job_id_that_is_not_a_name_is_refused_and_so_is_an_unknown_call() {
        let dir = Scratch::new("guards");
        let served = served();
        let endpoint = RemoteEndpoint {
            rpc: Arc::clone(&served.rpc),
        };
        for bad in ["", "../x", "a/b", "a\\b", "job with a space"] {
            assert!(
                endpoint.open_write(&dir.path("x.bin"), 1, 1, bad).is_err(),
                "{bad:?}"
            );
        }
        assert!(!dir.exists("x.bin.deeparzak-..part"));
        assert_eq!(
            served.rpc.call("format", json!({})).unwrap_err(),
            "The other computer asked for something this app does not have"
        );
        assert!(served.rpc.call("trash", json!({ "paths": "C:" })).is_err());
        assert!(
            served
                .rpc
                .call("begin", json!({ "path": dir.path("y.bin"), "size": 1 }))
                .is_err(),
            "a missing field"
        );
        assert!(!dir.exists("y.bin"));
    }

    #[test]
    fn a_lost_connection_is_the_link_s_error_and_nothing_hangs() {
        let dir = Scratch::new("lost");
        let served = served();
        let endpoint = RemoteEndpoint {
            rpc: Arc::clone(&served.rpc),
        };
        endpoint.ping().expect("ping");
        // The connection goes: each side's stream ends for the other.
        served.caller_end.close();
        served.service_end.close();
        let deadline = Instant::now() + Duration::from_secs(10);
        while served.service_rpc.is_live() || served.rpc.is_live() {
            assert!(Instant::now() < deadline, "an end never saw the stream end");
            std::thread::sleep(Duration::from_millis(10));
        }
        let why = endpoint.ping().unwrap_err();
        assert!(connection_is_gone(&why), "{why}");
        assert!(connection_is_gone(&endpoint.stat(&dir.root).unwrap_err()));
        assert!(!connection_is_gone("access is denied"));
    }

    #[test]
    fn the_engine_copies_both_ways_through_the_connection() {
        let dir = Scratch::new("engine");
        dir.folder("to");
        let len = 2 * CHUNK + 5;
        dir.write(&format!("from{SEP}big.bin"), &pattern(len, 10));
        dir.write(&format!("from{SEP}sub{SEP}small.txt"), b"small");
        let served = served();
        let jobs = Scratch::new("engine-jobs");
        let remote: Arc<dyn Endpoint> = Arc::new(RemoteEndpoint {
            rpc: Arc::clone(&served.rpc),
        });
        let engine = Engine::new(
            jobs.dir.clone(),
            Arc::new(move |machine: Option<&str>| match machine {
                None => Ok(Arc::new(LocalEndpoint) as Arc<dyn Endpoint>),
                Some("d") => Ok(Arc::clone(&remote) as Arc<dyn Endpoint>),
                _ => Err("That computer is not in the account".to_owned()),
            }),
            Arc::new(|| {}),
        )
        .expect("the engine");
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Copy,
                src_machine: None,
                src_paths: vec![dir.path("from")],
                dst_machine: Some("d".to_owned()),
                dst_dir: dir.path("to"),
            })
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        let (from, to) = (
            dir.path(&format!("from{SEP}big.bin")),
            dir.path(&format!("to{SEP}from{SEP}big.bin")),
        );
        assert!(
            transfer::same_bytes(&from, &to),
            "{}",
            first_difference(&from, &to).unwrap_or_default()
        );
        assert_eq!(
            dir.read(&format!("to{SEP}from{SEP}sub{SEP}small.txt")),
            b"small"
        );
        // And back: the other computer's folder into this one — a destination
        // folder that is not there yet is made.
        let id = engine
            .copy(CopyArgs {
                kind: JobKind::Move,
                src_machine: Some("d".to_owned()),
                src_paths: vec![dir.path(&format!("to{SEP}from"))],
                dst_machine: None,
                dst_dir: dir.path("back"),
            })
            .expect("the job");
        let job = wait_for(&engine, &id, settled);
        assert_eq!(job.state, JobState::Done, "{job:?}");
        assert!(
            !dir.exists(&format!("to{SEP}from")),
            "moved away from the other computer"
        );
        assert!(transfer::same_bytes(
            &from,
            &dir.path(&format!("back{SEP}from{SEP}big.bin"))
        ));
        assert_eq!(
            dir.read(&format!("back{SEP}from{SEP}sub{SEP}small.txt")),
            b"small"
        );
        assert_eq!(
            (job.total_files, job.total_bytes),
            (2, len as u64 + 5),
            "{job:?}"
        );
        assert!(served.service.tally().2 >= 3);
    }

    /// Nothing on a network place is reached for another computer: this
    /// one would sign in to a host of that computer's choosing.
    #[test]
    fn a_network_folder_is_not_reached_for_another_computer() {
        let served = served();
        let share = format!("{SEP}{SEP}box{SEP}share");
        let file = format!("{share}{SEP}notes.txt");
        for (op, args) in [
            ("stat", json!({ "path": file })),
            ("list", json!({ "path": share })),
            ("openRead", json!({ "path": file })),
            ("removeFile", json!({ "path": file })),
            (
                "begin",
                json!({ "path": file, "job": "j1-1", "size": 1, "mtimeMs": 0 }),
            ),
            (
                "trash",
                json!({ "paths": [file.clone(), format!("{share}{SEP}b")] }),
            ),
        ] {
            let why = served.rpc.call(op, args).expect_err(op);
            assert!(why.contains("network folder"), "{op}: {why}");
        }
    }

    /// Found in review: a path Windows would not take left the guard
    /// alone (it checked only paths that normalize), and the read of a
    /// file never normalized on its own — a share with a name like
    /// `file.` was handed to the network stack verbatim. Every path is
    /// normalized at the door now, and a name Windows refuses is refused
    /// there, before anything is reached.
    #[test]
    fn a_path_windows_would_not_take_is_refused_before_anything_is_reached() {
        let served = served();
        for name in ["file.", "NUL.txt", "weird:stream", "two*stars"] {
            let bad = format!("{SEP}{SEP}box{SEP}share{SEP}{name}");
            let why = served
                .rpc
                .call("openRead", json!({ "path": bad }))
                .expect_err(name);
            assert!(why.contains("name"), "{name}: {why}");
            assert!(!why.contains("network folder"), "{name}: {why}");
        }
    }

    /// The Settings switch is asked at every call, not only when a
    /// connection is offered: a session that was open when file access
    /// went off stops serving at that moment. A ping still passes, so the
    /// other side hears the refusal in words.
    #[test]
    fn the_switch_stops_a_session_that_is_already_open() {
        use std::sync::atomic::AtomicBool;
        let allowed = Arc::new(AtomicBool::new(true));
        let switch = {
            let allowed = Arc::clone(&allowed);
            Arc::new(move || allowed.load(Ordering::Relaxed)) as Arc<dyn Fn() -> bool + Send + Sync>
        };
        let served = served_with(Some(switch), None, None);
        served
            .rpc
            .call("list", json!({ "path": format!("C:{SEP}") }))
            .expect("on: the list is answered");
        allowed.store(false, Ordering::Relaxed);
        served.rpc.call("ping", json!({})).expect("ping passes");
        let why = served
            .rpc
            .call("list", json!({ "path": format!("C:{SEP}") }))
            .expect_err("off: refused");
        assert!(why.contains("switched off"), "{why}");
    }

    /// The direct path's negotiation op (ADR-027): a service with the
    /// endpoint's candidates behind it answers this machine's list, and
    /// the caller's list is held to the bound both ends carry. A service
    /// without the endpoint answers an error in words — as an app from
    /// before the op answers its unknown-op one — and the caller reads
    /// any error as "stay on the relay".
    #[test]
    fn a_direct_proposal_is_answered_with_this_machine_s_candidates() {
        let offered = served_with(
            None,
            None,
            Some(Arc::new(|| {
                vec![
                    "[2600:1:2:3::4]:60001".parse().expect("an address"),
                    "192.168.1.5:60002".parse().expect("an address"),
                ]
            })),
        );
        let answer = offered
            .rpc
            .call("direct_proposal", json!({ "addrs": ["192.168.1.9:7"] }))
            .expect("this machine's candidates");
        assert_eq!(
            answer["addrs"],
            json!(["[2600:1:2:3::4]:60001", "192.168.1.5:60002"])
        );
        // No endpoint behind the service (the tests' usual shape, or the
        // app's before the endpoint could start): refused, in words.
        let plain = served();
        assert_eq!(
            plain
                .rpc
                .call("direct_proposal", json!({ "addrs": [] }))
                .expect_err("nothing behind it"),
            "The direct path is not available here"
        );
        // The bounds both ends carry: more candidates than the protocol
        // allows, or an entry that is not an address, is refused.
        let nine: Vec<String> = (0..9).map(|n| format!("192.168.1.{n}:7")).collect();
        let why = offered
            .rpc
            .call("direct_proposal", json!({ "addrs": nine }))
            .expect_err("too many candidates");
        assert!(why.contains("short list"), "{why}");
        let why = offered
            .rpc
            .call("direct_proposal", json!({ "addrs": ["not an address"] }))
            .expect_err("not an address");
        assert!(why.contains("not an address"), "{why}");
    }

    /// A Recycle Bin call that is refused is audited as refused, like
    /// every other change (found in review: the refusal returned before
    /// the audit line).
    #[test]
    fn a_refused_recycle_bin_call_is_audited() {
        let served = served();
        let why = served
            .rpc
            .call("trash", json!({ "paths": [format!("C:{SEP}")] }))
            .expect_err("a drive's root is refused");
        assert!(why.contains("cannot be deleted"), "{why}");
        let mut lines = Vec::new();
        while let Ok(line) = served.said.try_recv() {
            lines.push(line);
        }
        assert!(
            lines
                .iter()
                .any(|(what, how)| what == "recycle bin" && how == "refused"),
            "{lines:?}"
        );
    }

    /// The screenshot button's other half (the owner, 2026-12-21): the
    /// picture this machine takes for another computer of the account —
    /// the same picture its own agent takes — carried as one answer, with
    /// an audit line either way.
    #[test]
    fn a_screenshot_is_answered_with_the_picture_and_audited() {
        let takes = Arc::new(Mutex::new(vec![
            Err("the screen is locked".to_owned()),
            Ok((4u32, 3u32, vec![1u8, 2, 3, 4])),
        ]));
        let capture = {
            let takes = Arc::clone(&takes);
            Arc::new(move || lock(&takes).pop().expect("the test's shots"))
                as Arc<dyn Fn() -> Result<(u32, u32, Vec<u8>), String> + Send + Sync>
        };
        let with_camera = served_with(None, Some(capture), None);
        let (answer, data) = with_camera
            .rpc
            .call_with("screenshot", json!({}), Vec::new())
            .expect("the picture");
        assert_eq!(answer["width"], 4);
        assert_eq!(answer["height"], 3);
        assert_eq!(data, vec![1, 2, 3, 4]);
        let why = with_camera
            .rpc
            .call_with("screenshot", json!({}), Vec::new())
            .expect_err("the second take fails");
        assert_eq!(why, "the screen is locked");
        let mut lines = Vec::new();
        while let Ok(line) = with_camera.said.try_recv() {
            lines.push(line);
        }
        assert!(
            lines.contains(&("screenshot".to_owned(), "ok".to_owned())),
            "{lines:?}"
        );
        assert!(
            lines.contains(&("screenshot".to_owned(), "refused".to_owned())),
            "{lines:?}"
        );
        // A service with no camera says so in words.
        let plain = served();
        assert!(plain.rpc.call("screenshot", json!({})).is_err());
    }

    /// A size past every disk is refused here too, before anything is made
    /// for it; and the job's id is a file's name of its own.
    #[test]
    fn a_made_up_size_and_a_made_up_id_are_refused() {
        let served = served();
        let dir = Scratch::new("service-limits");
        let file = dir.path(&format!("box{SEP}out.bin"));
        let why = served
            .rpc
            .call(
                "begin",
                json!({ "path": file, "job": "j1-1", "size": u64::MAX, "mtimeMs": 0 }),
            )
            .expect_err("refused");
        assert!(why.contains("too large"), "{why}");
        let why = served
            .rpc
            .call("discard", json!({ "path": file, "job": "..\\x" }))
            .expect_err("refused");
        assert!(!why.is_empty());
    }
}
