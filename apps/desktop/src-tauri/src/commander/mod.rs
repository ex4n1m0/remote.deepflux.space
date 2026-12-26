//! The Commander (ADR-025): a dual-pane file manager for the account's
//! computers, with sealed, resumable transfers between them.
//!
//! Layers, each with its own tests:
//!
//! * [`local`] — this computer's files: the drives, a directory's rows, a
//!   new folder, a rename, the Recycle Bin — and the path handling every
//!   layer shares.
//! * [`journal`] + [`transfer`] — a file received in chunks with a journal
//!   on the receiving side, so a copy resumes where it stopped.
//! * [`engine`] — the jobs: copy and move between two endpoints (this
//!   computer, or another computer's file service), conflicts, resume.
//! * [`seal`], [`wire`] — the sealed channel (Noise) and the messages
//!   that travel over it.
//! * [`service`] — the file service another computer's Commander talks to.
//! * [`relay`] — the path between two computers: the account server's
//!   ticket, and the relay's streams.
//! * [`direct`] — the fast path between two computers of one account
//!   (ADR-027): QUIC over the same network or IPv6, negotiated over the
//!   relay, the relay kept as the always-works fallback.
//!
//! File bytes, tickets and keys never cross the IPC: the window sees
//! names, sizes and progress.

pub mod direct;
pub mod engine;
pub mod host;
pub mod journal;

/// What the Commander sends the window (ADR-025): the jobs, a few
/// times a second at the most; how another computer looks; whether
/// another computer is using this one's files now.
pub const COMMANDER_JOBS: &str = "commander://jobs";
pub const COMMANDER_PEER: &str = "commander://peer";
pub const COMMANDER_REMOTE_ACTIVE: &str = "commander://remote-active";
pub mod local;
pub mod relay;
pub mod seal;
pub mod service;
pub mod transfer;
pub mod wire;

use serde::{Deserialize, Serialize};

/// What a row is. `Other` is a link to somewhere else (a symbolic link or
/// a junction): shown, but neither entered nor copied.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    Dir,
    File,
    Other,
}

/// One row of a pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    pub name: String,
    pub path: String,
    pub kind: Kind,
    pub size_bytes: u64,
    /// Unix time in milliseconds; 0 when Windows did not tell.
    pub modified_ms: u64,
    pub hidden: bool,
    pub system: bool,
}

/// A drive (or a network share) a pane can start from. A size Windows
/// would not tell is `None`, and stays `null` on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Root {
    pub path: String,
    /// The volume's own name; empty when it has none.
    pub label: String,
    pub free_bytes: Option<u64>,
    pub total_bytes: Option<u64>,
}

/// A directory's rows, sorted: folders first, then case-insensitive by
/// name. `truncated` is set when the folder held more rows than one
/// listing carries ([`local::LIST_CAP`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Listing {
    pub path: String,
    pub entries: Vec<Entry>,
    pub truncated: bool,
}

/// What is at a path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Stat {
    pub kind: Kind,
    pub size_bytes: u64,
    pub modified_ms: u64,
}

/// The outcome of one Recycle Bin request.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashOutcome {
    /// How many were recycled.
    pub trashed: usize,
    /// How many Windows destroyed for good — their drive's Recycle Bin is
    /// turned off, or had no room for them. The owner ruled (2026-12-22)
    /// that a computer may delete anyway where its Bin is off; the
    /// question said so before, and this says it after.
    pub destroyed: usize,
    pub failed: Vec<String>,
}

/// What a Recycle Bin call WOULD do, asked before anything is: how many
/// would be recycled, how many destroyed for good (their drive's Bin is
/// turned off).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TrashPlan {
    pub recycle: usize,
    pub destroy: usize,
}

/// What to do with a name that already exists at the destination. Nothing
/// overwrites silently (ADR-025).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Resolution {
    Overwrite,
    KeepBoth,
    Skip,
}

/// Unix time in milliseconds.
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Folders for the tests, under the system's temp: removed when dropped.
#[cfg(test)]
pub mod testkit {
    use super::local::SEP;
    use super::seal::Sealed;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Condvar, Mutex};

    static SEQ: AtomicU32 = AtomicU32::new(0);

    pub struct Scratch {
        pub dir: PathBuf,
        /// The folder's display path.
        pub root: String,
    }

    impl Scratch {
        pub fn new(tag: &str) -> Self {
            let n = SEQ.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "deeparzak-commander-{}-{tag}-{n}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("the scratch folder");
            // Temp can be spelled with a short name: Windows is asked for the long one.
            let long = std::fs::canonicalize(&dir).expect("the scratch folder, resolved");
            let root = super::local::normalize(&long.to_string_lossy()).expect("a display path");
            Self { dir, root }
        }

        /// The path of `rest` under the folder (`rest` is written with [`SEP`]).
        pub fn path(&self, rest: &str) -> String {
            format!("{}{SEP}{rest}", self.root.trim_end_matches(SEP))
        }

        /// A path to read or write with.
        pub fn at(&self, rest: &str) -> PathBuf {
            super::local::fs_path(&self.path(rest))
        }

        pub fn write(&self, rest: &str, bytes: &[u8]) {
            let at = self.at(rest);
            if let Some(parent) = at.parent() {
                std::fs::create_dir_all(parent).expect("the parent folders");
            }
            std::fs::write(at, bytes).expect("the test file");
        }

        /// An empty folder (and the folders on the way to it).
        pub fn folder(&self, rest: &str) {
            std::fs::create_dir_all(self.at(rest)).expect("the test folder");
        }

        pub fn read(&self, rest: &str) -> Vec<u8> {
            std::fs::read(self.at(rest)).expect("the test file")
        }

        pub fn exists(&self, rest: &str) -> bool {
            self.at(rest).exists()
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    /// Where two files' bytes first differ: `None` when they are equal.
    pub fn first_difference(left: &str, right: &str) -> Option<String> {
        let (a, b) = (
            std::fs::read(super::local::fs_path(left)).ok()?,
            std::fs::read(super::local::fs_path(right)).ok()?,
        );
        if a.len() != b.len() {
            return Some(format!("lengths {} and {}", a.len(), b.len()));
        }
        a.iter()
            .zip(&b)
            .position(|(x, y)| x != y)
            .map(|at| format!("byte {at} (chunk {})", at / super::transfer::CHUNK))
    }

    /// One side of an in-memory byte stream: what was written and not yet
    /// read, and whether the writer ended.
    pub struct Stream {
        pub queue: Mutex<std::collections::VecDeque<u8>>,
        closed: Mutex<bool>,
        wake: Condvar,
    }

    /// One end of a pair of streams ([`pair`]): a read waits for the other
    /// end's writes, and says the stream ended once the other end closed
    /// and everything was read.
    #[derive(Clone)]
    pub struct End {
        pub incoming: Arc<Stream>,
        outgoing: Arc<Stream>,
    }

    impl Stream {
        fn new() -> Self {
            Self {
                queue: Mutex::new(std::collections::VecDeque::new()),
                closed: Mutex::new(false),
                wake: Condvar::new(),
            }
        }
    }

    impl End {
        /// An end that only collects what is written to it.
        pub fn sink() -> Self {
            Self {
                incoming: Arc::new(Stream::new()),
                outgoing: Arc::new(Stream::new()),
            }
        }

        /// How much a sink holds.
        pub fn len(&self) -> usize {
            self.outgoing
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .len()
        }

        pub fn is_empty(&self) -> bool {
            self.len() == 0
        }

        /// Ends this end's writing.
        pub fn close(&self) {
            *self
                .outgoing
                .closed
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
            self.outgoing.wake.notify_all();
        }
    }

    impl std::io::Read for End {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if out.is_empty() {
                return Ok(0);
            }
            let stream = &*self.incoming;
            let mut queue = stream
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            while queue.is_empty() {
                if *stream
                    .closed
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                {
                    return Ok(0);
                }
                queue = stream
                    .wake
                    .wait(queue)
                    .map_err(|_| std::io::Error::other("the stream's lock broke"))?;
            }
            let n = out.len().min(queue.len());
            for slot in out.iter_mut().take(n) {
                *slot = queue.pop_front().unwrap_or_default();
            }
            Ok(n)
        }
    }

    impl std::io::Write for End {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            let stream = &*self.outgoing;
            stream
                .queue
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend(bytes);
            stream.wake.notify_all();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// Two ends of one in-memory stream.
    pub fn pair() -> (End, End) {
        let (left, right) = (Arc::new(Stream::new()), Arc::new(Stream::new()));
        (
            End {
                incoming: Arc::clone(&left),
                outgoing: Arc::clone(&right),
            },
            End {
                incoming: right,
                outgoing: left,
            },
        )
    }

    /// Starts the answering side of a sealed handshake over a fresh pair,
    /// with the responder's static key and the key it expects. Answers the
    /// initiator's end, a second end of the same stream (to close it
    /// with), and the thread that answers. A responder that refuses ends
    /// its side of the stream; an initiator that gives up must end its own
    /// ([`End::close`]), as a transport does — the handshake's first
    /// message carries no seal, so the answering side may be waiting for
    /// a third one.
    pub fn shake_parts(
        responder_key: [u8; 32],
        responder_expects: [u8; 32],
        prologue: &'static [u8],
    ) -> (End, End, std::thread::JoinHandle<Result<Sealed, String>>) {
        let (left, right) = pair();
        let (mut reader, mut writer) = (right.clone(), right);
        let other = std::thread::spawn(move || {
            let answer = Sealed::responder(
                &mut reader,
                &mut writer,
                &responder_key,
                &responder_expects,
                prologue,
            );
            if answer.is_err() {
                writer.close();
            }
            answer
        });
        (left.clone(), left, other)
    }

    /// Bytes with a pattern in them, so two files never share content by accident.
    pub fn pattern(len: usize, salt: u8) -> Vec<u8> {
        (0..len)
            .map(|i| ((i % 251) as u8).wrapping_mul(7).wrapping_add(salt))
            .collect()
    }
}
