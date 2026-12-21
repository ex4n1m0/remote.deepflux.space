//! A file on its way (ADR-025): read in chunks on one side, received in
//! chunks with a journal on the other. Both halves sit behind small traits,
//! so the engine copies the same way whether a side is this computer's
//! disk or another computer's file service.
//!
//! Nothing a file's bytes travel through reaches the window: the engine
//! reports names, sizes and progress.

use super::journal::{self, Journal, chunk_len, chunk_offset, digest};
use super::local;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::os::windows::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// A chunk of a file: the unit asked for, sent, checked and noted.
pub const CHUNK: usize = 512 * 1024;
/// The largest file one job carries: four terabytes. Its record on the
/// receiving computer is a hash per chunk, so it grows with the file — a
/// size made up by the other side is refused here, before anything is
/// made for it.
pub const MAX_FILE_BYTES: u64 = 4 * 1024 * 1024 * 1024 * 1024u64;
/// The chunks read at once.
pub const READERS: usize = 4;
/// The chunks in flight to the receiving side at once (over a connection
/// each waits for the network).
pub const WRITERS: usize = 8;
/// Chunks between two flushes of what was received to the disk.
const SYNC_EVERY: usize = 128;

fn disk_word(what: &str, error: &io::Error) -> String {
    format!("{what}: {error}")
}

/// Reads `len` bytes at `offset`, whole, into `out`.
fn read_at(file: &File, out: &mut Vec<u8>, offset: u64, len: usize) -> io::Result<()> {
    out.clear();
    out.resize(len, 0);
    let mut filled = 0;
    while filled < len {
        // seek_read takes the offset itself, so threads share one handle.
        let got = file.seek_read(&mut out[filled..], offset + filled as u64)?;
        if got == 0 {
            return Err(io::Error::other("the file is shorter than it was"));
        }
        filled += got;
    }
    Ok(())
}

fn write_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    let mut put = 0;
    while put < data.len() {
        let wrote = file.seek_write(&data[put..], offset + put as u64)?;
        if wrote == 0 {
            return Err(io::Error::other("the disk took no more"));
        }
        put += wrote;
    }
    Ok(())
}

/// What a file opened for reading is: its size, and when its source was
/// last modified.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OpenedRead {
    pub size: u64,
    pub mtime_ms: u64,
}

/// A file open for reading, any chunk on demand. Called from several
/// threads at once: the engine reads four chunks at a time.
pub trait ChunkReader: Send + Sync {
    /// Chunk `index` of the file, whole (the last one shorter); a refusal
    /// in words otherwise. `out` is cleared first.
    fn read_chunk(&self, index: usize, out: &mut Vec<u8>) -> Result<(), String>;
}

/// The receiving end of one file. The chunks may come in any order.
pub trait Sink: Send + Sync {
    /// Writes one chunk where it belongs and notes it in the journal.
    fn write_chunk(&self, index: usize, data: &[u8]) -> Result<(), String>;
    /// Puts the finished file under its final name — only once every
    /// chunk is on disk and matches; over a file of that name only when
    /// `overwrite` says so.
    fn finish(&self, overwrite: bool) -> Result<(), String>;
    /// Stops here. What was received stays, for a resume.
    fn abort(&self);
}

// ---------------------------------------------------------------------------
// this computer: reading
// ---------------------------------------------------------------------------

pub struct LocalReader {
    file: File,
    size: u64,
}

impl LocalReader {
    /// Opens a file of this computer.
    pub fn open(display: &str) -> Result<(Arc<Self>, OpenedRead), String> {
        let file = File::open(local::fs_path(display))
            .map_err(|e| disk_word(&format!("{display} could not be opened"), &e))?;
        let meta = file
            .metadata()
            .map_err(|e| disk_word(&format!("{display} could not be read"), &e))?;
        if !meta.is_file() {
            return Err(format!("{display} is not a file"));
        }
        let opened = OpenedRead {
            size: meta.len(),
            mtime_ms: local::modified_of(&meta),
        };
        Ok((
            Arc::new(Self {
                file,
                size: opened.size,
            }),
            opened,
        ))
    }
}

impl ChunkReader for LocalReader {
    fn read_chunk(&self, index: usize, out: &mut Vec<u8>) -> Result<(), String> {
        let want = chunk_len(self.size, index);
        if want == 0 {
            return Err("The file is smaller than it was".to_owned());
        }
        read_at(&self.file, out, chunk_offset(index), want)
            .map_err(|e| disk_word("The file could not be read (it may have changed)", &e))
    }
}

// ---------------------------------------------------------------------------
// this computer: receiving
// ---------------------------------------------------------------------------

pub struct Receive {
    part: File,
    /// The journal as it is on disk: marked as chunks arrive.
    journal: Mutex<Journal>,
    journal_file: File,
    final_path: String,
    part_path: PathBuf,
    journal_path: PathBuf,
    received: AtomicUsize,
}

/// The two names a file being received has beside its final one. A name
/// too long to take the tag and still be a name Windows accepts is
/// shortened for them, with a mark of its own: two such names in one
/// folder never share their side files.
pub fn side_names(display: &str, job: &str) -> (PathBuf, PathBuf) {
    let name = local::file_name_of(display).unwrap_or_default();
    let tag = format!(".deeparzak-{job}");
    // `.part` or `.journal` is appended too: the longer one's room is left.
    let room = NAME_MAX.saturating_sub(tag.chars().count() + ".journal".chars().count());
    let kept = if name.chars().count() > room {
        shortened(&name, room)
    } else {
        name
    };
    let base = local::join_child(
        &local::parent_of(display).unwrap_or_default(),
        &format!("{kept}{tag}"),
    );
    let base = local::fs_path(&base).to_string_lossy().into_owned();
    (
        PathBuf::from(format!("{base}.part")),
        PathBuf::from(format!("{base}.journal")),
    )
}

/// The most characters one name may have on Windows.
const NAME_MAX: usize = 255;
/// What a shortened name ends with: `~` and eight hex digits of its own.
const MARK_ROOM: usize = 9;

fn shortened(name: &str, room: usize) -> String {
    let mark = digest(name.as_bytes());
    let mark: String = mark[..4].iter().map(|byte| format!("{byte:02x}")).collect();
    let mut stem: String = name.chars().take(room.saturating_sub(MARK_ROOM)).collect();
    stem.push('~');
    stem.push_str(&mark);
    stem
}

impl Receive {
    /// Prepares to receive a file of `size` bytes whose source was last
    /// modified at `mtime_ms`, under the name `display`. A journal of the
    /// same size and time already there is honored: what is on disk is
    /// hashed again, and kept where it matches. Answers the chunks still
    /// needed.
    pub fn open(
        display: &str,
        size: u64,
        mtime_ms: u64,
        job: &str,
    ) -> Result<(Self, Vec<usize>), String> {
        let final_path = local::normalize(display)?;
        // The size is the other computer's to say. Past this it is not a
        // file but an attempt to have this one make room — on the disk,
        // and in memory, where its record is held.
        if size > MAX_FILE_BYTES {
            return Err(format!("{final_path} is too large to copy"));
        }
        let (part_path, journal_path) = side_names(&final_path, job);
        let journal = Self::resume(&part_path, &journal_path, size, mtime_ms)?;
        let missing = journal.missing();
        let part = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&part_path)
            .map_err(|e| {
                disk_word(
                    &format!("The partial copy of {final_path} could not be made"),
                    &e,
                )
            })?;
        // Made its full length at once: a disk without the room says so
        // here, not half-way through.
        part.set_len(size).map_err(|e| {
            disk_word(
                &format!("The disk could not make room for {final_path}"),
                &e,
            )
        })?;
        // The journal as verified above replaces what was there.
        let mut journal_file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&journal_path)
            .map_err(|e| {
                disk_word(
                    &format!("The record of {final_path}'s copy could not be made"),
                    &e,
                )
            })?;
        journal_file.write_all(&journal.encode()).map_err(|e| {
            disk_word(
                &format!("The record of {final_path}'s copy could not be made"),
                &e,
            )
        })?;
        Ok((
            Self {
                part,
                journal: Mutex::new(journal),
                journal_file,
                final_path,
                part_path,
                journal_path,
                received: AtomicUsize::new(0),
            },
            missing,
        ))
    }

    /// The journal to start from: the one there, when it is of this same
    /// file and its chunks still hash to what they did; a fresh one
    /// otherwise. A chunk the journal calls present that no longer matches
    /// — a power loss, an interrupted write, a damaged disk — is asked for
    /// again.
    fn resume(
        part_path: &Path,
        journal_path: &Path,
        size: u64,
        mtime_ms: u64,
    ) -> Result<Journal, String> {
        let fresh = Journal::new(size, mtime_ms);
        let bytes = fs::read(journal_path).unwrap_or_default();
        let Some(mut journal) =
            Journal::decode(&bytes).filter(|found| found.matches(size, mtime_ms))
        else {
            return Ok(fresh);
        };
        let Ok(part) = File::open(part_path) else {
            return Ok(fresh);
        };
        let on_disk = part.metadata().map(|meta| meta.len()).unwrap_or(0);
        let mut buf = Vec::new();
        for index in 0..journal.hashes.len() {
            if !journal.has(index) {
                continue;
            }
            let at = chunk_offset(index);
            let want = chunk_len(size, index);
            let matches = at + want as u64 <= on_disk
                && read_at(&part, &mut buf, at, want).is_ok()
                && digest(&buf) == journal.hashes[index];
            if !matches {
                journal.clear(index);
            }
        }
        Ok(journal)
    }

    /// The chunks still needed (the engine asks again after a pause).
    pub fn missing(&self) -> Vec<usize> {
        self.journal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .missing()
    }

    fn receive(&self, index: usize, data: &[u8]) -> Result<(), String> {
        let (want, there) = {
            let journal = self
                .journal
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (chunk_len(journal.size, index), journal.has(index))
        };
        if want == 0 {
            return Err("A part of the file arrived past its end".to_owned());
        }
        // A chunk that is there already (asked for twice after a pause)
        // changes nothing.
        if there {
            return Ok(());
        }
        if data.len() != want {
            return Err(format!(
                "A part of the file came {} bytes long where {want} were expected",
                data.len()
            ));
        }
        write_at(&self.part, data, chunk_offset(index)).map_err(|e| {
            disk_word(
                &format!(
                    "{} could not be written (the disk may be full)",
                    self.final_path
                ),
                &e,
            )
        })?;
        // The journal slot follows the bytes. The worst a power loss can do
        // is have this chunk asked for again: the hash check on return
        // catches a slot that reached the disk before its bytes did.
        let hash = digest(data);
        write_at(
            &self.journal_file,
            &hash,
            (journal::HASHES_AT + 32 * index) as u64,
        )
        .map_err(|e| disk_word("The copy's record could not be written", &e))?;
        self.journal
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .mark(index, hash);
        if self.received.fetch_add(1, Ordering::Relaxed) % SYNC_EVERY == SYNC_EVERY - 1 {
            let _ = self.part.sync_data();
            let _ = self.journal_file.sync_data();
        }
        Ok(())
    }

    /// The last step: every chunk noted, the size and the source's date
    /// kept, then the name. A failure leaves the partial file and its
    /// journal as they are.
    pub fn finish(&self, overwrite: bool) -> Result<(), String> {
        let (size, mtime_ms, missing) = {
            let journal = self
                .journal
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            (journal.size, journal.mtime_ms, journal.missing().len())
        };
        if missing != 0 {
            return Err(format!(
                "The file is not complete ({missing} parts still missing)"
            ));
        }
        let what = format!("{} could not be finished", self.final_path);
        self.part.set_len(size).map_err(|e| disk_word(&what, &e))?;
        self.part.sync_all().map_err(|e| disk_word(&what, &e))?;
        if mtime_ms > 0 {
            local::set_modified(&self.part, mtime_ms)?;
        }
        self.journal_file
            .sync_all()
            .map_err(|e| disk_word(&what, &e))?;
        local::commit(self.part_path.as_os_str(), &self.final_path, overwrite)?;
        let _ = fs::remove_file(&self.journal_path);
        Ok(())
    }

    /// The path the file will have.
    pub fn final_path(&self) -> &str {
        &self.final_path
    }

    /// Stops here; the partial file and its journal stay for a resume.
    pub fn abort(&self) {}
}

impl Sink for Receive {
    fn write_chunk(&self, index: usize, data: &[u8]) -> Result<(), String> {
        self.receive(index, data)
    }

    fn finish(&self, overwrite: bool) -> Result<(), String> {
        Receive::finish(self, overwrite)
    }

    fn abort(&self) {}
}

/// Removes what a cancelled job left of a file it was receiving (nothing
/// when there is none).
pub fn discard_partial(display: &str, job: &str) -> Result<(), String> {
    let path = local::normalize(display)?;
    let (part_path, journal_path) = side_names(&path, job);
    for at in [journal_path, part_path] {
        match fs::remove_file(at) {
            Ok(()) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => {
                return Err(disk_word(
                    &format!("{path}'s partial copy could not be removed"),
                    &e,
                ));
            }
        }
    }
    Ok(())
}

/// Whether two files of this computer hold the same bytes (the tests).
#[cfg(test)]
pub(crate) fn same_bytes(left: &str, right: &str) -> bool {
    fs::read(local::fs_path(left)).ok() == fs::read(local::fs_path(right)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::local::SEP;
    use crate::commander::testkit::{Scratch, pattern};
    use std::time::{Duration, UNIX_EPOCH};

    const JOB: &str = "jtest1";

    fn source(scratch: &Scratch, len: usize, salt: u8, modified_ms: u64) -> String {
        let path = scratch.path(&format!("src{SEP}file.bin"));
        scratch.write(&format!("src{SEP}file.bin"), &pattern(len, salt));
        File::options()
            .write(true)
            .open(local::fs_path(&path))
            .expect("open")
            .set_times(
                fs::FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_millis(modified_ms)),
            )
            .expect("set the date");
        path
    }

    #[test]
    fn chunks_read_whole_and_the_last_one_short() {
        let dir = Scratch::new("reader");
        let len = 2 * CHUNK + 17;
        let path = source(&dir, len, 3, 1_600_000_000_000);
        let (reader, opened) = LocalReader::open(&path).expect("open");
        assert_eq!(
            opened,
            OpenedRead {
                size: len as u64,
                mtime_ms: 1_600_000_000_000
            }
        );
        let mut out = Vec::new();
        reader.read_chunk(2, &mut out).expect("the last chunk");
        assert_eq!(out.len(), 17);
        reader.read_chunk(0, &mut out).expect("the first chunk");
        assert_eq!(out.as_slice(), &pattern(len, 3)[..CHUNK]);
        reader.read_chunk(3, &mut out).expect_err("past the end");
        // A folder is not a file (Windows says so in its own words).
        assert!(LocalReader::open(&dir.path("src")).is_err());
        assert!(LocalReader::open(&dir.path("nowhere")).is_err());
    }

    #[test]
    fn a_received_file_lands_whole_with_its_date() {
        let dir = Scratch::new("receive");
        dir.folder("dst");
        let len = 2 * CHUNK + 17;
        let bytes = pattern(len, 5);
        let dst = dir.path(&format!("dst{SEP}file.bin"));
        let (sink, missing) =
            Receive::open(&dst, len as u64, 1_600_000_000_000, JOB).expect("open");
        assert_eq!(missing, vec![0, 1, 2]);
        assert!(dir.exists(&format!("dst{SEP}file.bin.deeparzak-{JOB}.journal")));
        // A chunk of the wrong length is refused before a byte is written.
        assert!(sink.write_chunk(1, &bytes[..10]).is_err());
        assert_eq!(sink.missing(), vec![0, 1, 2]);
        // Any order.
        for index in [2, 0, 1] {
            let at = index * CHUNK;
            sink.write_chunk(index, &bytes[at..(at + CHUNK).min(len)])
                .expect("write");
        }
        assert!(sink.missing().is_empty());
        // A chunk asked for twice changes nothing.
        sink.write_chunk(1, &bytes[CHUNK..2 * CHUNK])
            .expect("write again");
        sink.finish(false).expect("finish");
        assert_eq!(fs::read(local::fs_path(&dst)).expect("the file"), bytes);
        assert_eq!(
            local::stat(&dst).expect("stat").map(|s| s.modified_ms),
            Some(1_600_000_000_000)
        );
        assert!(!dir.exists(&format!("dst{SEP}file.bin.deeparzak-{JOB}.part")));
        assert!(!dir.exists(&format!("dst{SEP}file.bin.deeparzak-{JOB}.journal")));
    }

    #[test]
    fn an_empty_file_needs_no_chunk() {
        let dir = Scratch::new("empty");
        let dst = dir.path("empty.txt");
        let (sink, missing) = Receive::open(&dst, 0, 1_600_000_000_000, JOB).expect("open");
        assert!(missing.is_empty());
        sink.finish(false).expect("finish");
        assert_eq!(
            fs::read(local::fs_path(&dst)).expect("the file"),
            Vec::<u8>::new()
        );
    }

    #[test]
    fn what_was_received_before_is_kept_and_asked_for_only_where_it_fails() {
        let dir = Scratch::new("resume");
        dir.folder("dst");
        let len = 2 * CHUNK + 17;
        let bytes = pattern(len, 9);
        let dst = dir.path(&format!("dst{SEP}out.bin"));
        let (sink, missing) =
            Receive::open(&dst, len as u64, 1_600_000_000_000, JOB).expect("open");
        assert_eq!(missing, vec![0, 1, 2]);
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.write_chunk(2, &bytes[2 * CHUNK..]).expect("write");
        // The app closed here.
        sink.abort();
        let (sink, missing) =
            Receive::open(&dst, len as u64, 1_600_000_000_000, JOB).expect("open again");
        assert_eq!(missing, vec![1]);
        sink.abort();
        // One byte of a chunk that was received no longer matches.
        let part = format!("dst{SEP}out.bin.deeparzak-{JOB}.part");
        let mut damaged = dir.read(&part);
        damaged[7] ^= 0x01;
        dir.write(&part, &damaged);
        let (sink, missing) =
            Receive::open(&dst, len as u64, 1_600_000_000_000, JOB).expect("open again");
        assert_eq!(
            missing,
            vec![0, 1],
            "the damaged chunk is asked for again; the intact one is kept"
        );
        sink.write_chunk(1, &bytes[CHUNK..2 * CHUNK])
            .expect("write");
        sink.abort();
        // The damaged chunk whole again.
        let (sink, missing) =
            Receive::open(&dst, len as u64, 1_600_000_000_000, JOB).expect("open");
        assert_eq!(missing, vec![0]);
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.finish(false).expect("finish");
        assert_eq!(dir.read(&format!("dst{SEP}out.bin")), bytes);
        // A source changed meanwhile is another file: everything again.
        let other = dir.path(&format!("dst{SEP}other.bin"));
        let (_, missing) =
            Receive::open(&other, len as u64 + 1, 1_600_000_000_000, JOB).expect("open");
        assert_eq!(missing, vec![0, 1, 2]);
        let (_, missing) = Receive::open(&other, len as u64, 1_600_000_000_001, JOB).expect("open");
        assert_eq!(missing, vec![0, 1, 2]);
    }

    #[test]
    fn an_unfinished_file_is_not_committed_and_the_name_is_never_taken_unasked() {
        let dir = Scratch::new("noover");
        let bytes = pattern(CHUNK + 1, 4);
        let dst = dir.path("taken.txt");
        dir.write("taken.txt", b"the owner's own file");
        let (sink, _) =
            Receive::open(&dst, bytes.len() as u64, 1_600_000_000_000, JOB).expect("open");
        sink.write_chunk(1, &bytes[CHUNK..]).expect("write");
        assert!(
            sink.finish(false)
                .expect_err("not complete")
                .starts_with("The file is not complete")
        );
        assert_eq!(dir.read("taken.txt"), b"the owner's own file");
        assert!(dir.exists(&format!("taken.txt.deeparzak-{JOB}.part")));
        let (sink, missing) =
            Receive::open(&dst, bytes.len() as u64, 1_600_000_000_000, JOB).expect("open");
        assert_eq!(missing, vec![0]);
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.finish(false).expect_err("the name is taken");
        assert_eq!(dir.read("taken.txt"), b"the owner's own file");
        assert!(dir.exists(&format!("taken.txt.deeparzak-{JOB}.part")));
        let (sink, missing) =
            Receive::open(&dst, bytes.len() as u64, 1_600_000_000_000, JOB).expect("open");
        assert!(missing.is_empty());
        sink.finish(true).expect("finish over it");
        assert_eq!(dir.read("taken.txt"), bytes);
        assert!(!dir.exists(&format!("taken.txt.deeparzak-{JOB}.part")));
        discard_partial(&dst, JOB).expect("nothing to remove");
    }

    #[test]
    fn a_discarded_partial_is_gone_and_the_finished_file_stays() {
        let dir = Scratch::new("discard");
        let bytes = pattern(CHUNK + 1, 6);
        let dst = dir.path("gone.bin");
        let (sink, _) =
            Receive::open(&dst, bytes.len() as u64, 1_600_000_000_000, JOB).expect("open");
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.abort();
        discard_partial(&dst, JOB).expect("discard");
        assert!(!dir.exists(&format!("gone.bin.deeparzak-{JOB}.part")));
        assert!(!dir.exists(&format!("gone.bin.deeparzak-{JOB}.journal")));
        assert!(!dir.exists("gone.bin"), "the final name was never made");
        let (sink, _) =
            Receive::open(&dst, bytes.len() as u64, 1_600_000_000_000, JOB).expect("open");
        sink.write_chunk(0, &bytes[..CHUNK]).expect("write");
        sink.write_chunk(1, &bytes[CHUNK..]).expect("write");
        sink.finish(false).expect("finish");
        discard_partial(&dst, JOB).expect("nothing left to remove");
        assert_eq!(dir.read("gone.bin"), bytes);
        assert!(same_bytes(&dst, &dst));
    }

    /// A size made up by the other computer is refused before anything is
    /// made for it: a file's record is a hash per chunk, and would have
    /// been made for every chunk of the size said.
    #[test]
    fn a_size_past_every_disk_is_refused_before_anything_is_made() {
        let dir = Scratch::new("too-large");
        let said = Receive::open(
            &dir.path(&format!("out{SEP}huge.bin")),
            MAX_FILE_BYTES + 1,
            0,
            JOB,
        )
        .err()
        .expect("refused");
        assert!(said.contains("too large"), "{said}");
        assert!(!dir.exists(&format!("out{SEP}huge.bin.deeparzak-{JOB}.part")));
        assert!(!dir.exists(&format!("out{SEP}huge.bin.deeparzak-{JOB}.journal")));
        // And the limit itself is one a record can be held for: a hash per
        // chunk comes to at most 256 MiB of memory at it.
        assert!(journal::chunk_count(MAX_FILE_BYTES) * 32 <= 256 * 1024 * 1024);
    }

    /// A name too long to take the tag is shortened for its side files,
    /// with a mark of its own: two long names that begin the same never
    /// share them — and each stays a name Windows takes.
    #[test]
    fn side_files_of_a_very_long_name_stay_names_windows_takes() {
        let dir = Scratch::new("long-name");
        // 246 characters: a name Windows takes, whose side files would not be.
        let long = "n".repeat(240);
        let (a, b) = (
            format!("{}{SEP}{long}-a.txt", dir.root.trim_end_matches(SEP)),
            format!("{}{SEP}{long}-b.txt", dir.root.trim_end_matches(SEP)),
        );
        let sides = [side_names(&a, JOB), side_names(&b, JOB)];
        for (part, journal) in &sides {
            for path in [part, journal] {
                let name = path.file_name().and_then(|n| n.to_str()).expect("a name");
                assert!(
                    name.chars().count() <= 255,
                    "{} characters in {name}",
                    name.chars().count()
                );
            }
        }
        assert_ne!(sides[0].0, sides[1].0, "two files, two side files");
        // And really made on disk, under that name.
        let (sink, _) = Receive::open(&a, 10, 0, JOB).expect("opened");
        drop(sink);
        assert!(sides[0].0.exists(), "{}", sides[0].0.display());
    }
}
