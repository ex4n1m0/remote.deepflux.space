//! This computer's files for the Commander (ADR-025): the drives, a
//! directory's rows, a new folder, a rename, the Recycle Bin — and the path
//! handling every layer shares.
//!
//! A path the window sees is absolute, uses the Windows separator, and has
//! no `.`, `..`, repeated separator or forward slash: [`normalize`] makes
//! one from anything typed. Windows itself is given the [`fs_path`] of such
//! a path — its verbatim long form, with which a path may exceed the old
//! 260-character limit. The shell is the one exception, and gets the
//! display path itself: it refuses the long form (see `trash_with_shell`).
//!
//! This file is written without a single backslash: the separator is
//! [`SEP`], a value.

use super::{Entry, Kind, Listing, Root, Stat, TrashOutcome, TrashPlan};
use std::ffi::OsStr;
use std::fs::{self, Metadata};
use std::io;
use std::iter::once;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::UNIX_EPOCH;
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
    GetVolumeNameForVolumeMountPointW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH,
    MoveFileExW,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_DWORD, RegGetValueW};
use windows::Win32::System::WindowsProgramming::{DRIVE_FIXED, DRIVE_REMOTE, DRIVE_REMOVABLE};
use windows::Win32::UI::Shell::{
    FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, FOFX_EARLYFAILURE,
    FOFX_RECYCLEONDELETE, FileOperation, IFileOperation, IFileOperationProgressSink,
    IFileOperationProgressSink_Impl, IShellItem, SHCreateItemFromParsingName, ShellExecuteW,
    TSF_DELETE_RECYCLE_IF_POSSIBLE,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{PCWSTR, implement};

/// The Windows path separator, as a value.
pub const SEP: char = 92u8 as char;

const SLASH: char = 47u8 as char;
const DOT: char = 46u8 as char;
const QUESTION: char = 63u8 as char;
const COLON: char = 58u8 as char;
/// The most rows one listing carries.
pub const LIST_CAP: usize = 10_000;
/// What one listing may come to on the wire: well under what one message
/// carries (the channel would refuse more, and end the connection).
const LISTING_BYTES: usize = 4 * 1024 * 1024;
/// A row's own words, without its name and path.
const LISTING_ROW: usize = 192;
/// A Windows file time counts 100 ns from the year 1601.
const FILETIME_OFFSET: u64 = 116_444_736_000_000_000;
const FILE_ATTRIBUTE_HIDDEN: u32 = 0x2;
const FILE_ATTRIBUTE_SYSTEM: u32 = 0x4;
const FILE_ATTRIBUTE_DIRECTORY: u32 = 0x10;
/// Names Windows gives to devices, in every folder.
const RESERVED: [&str; 22] = [
    "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8",
    "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
];

/// A NUL-terminated copy of a path, for one Windows call.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(once(0)).collect()
}

/// Why Windows refused, in its own words.
fn os_word(what: &str, error: &windows::core::Error) -> String {
    let why = error.message();
    if why.trim().is_empty() {
        format!("{what} (Windows error {})", error.code().0)
    } else {
        format!("{what}: {}", why.trim())
    }
}

fn io_word(what: &str, error: &io::Error) -> String {
    format!("{what}: {}", error)
}

/// A path that could not be read, said in words the window can show.
fn unreadable(path: &str, error: &io::Error) -> String {
    match error.kind() {
        io::ErrorKind::NotFound => format!("There is nothing at {path}"),
        io::ErrorKind::PermissionDenied => {
            format!("Windows will not let Deeparzak read {path} (access is denied)")
        }
        _ => io_word(&format!("{path} could not be read"), error),
    }
}

// ---------------------------------------------------------------------------
// paths
// ---------------------------------------------------------------------------

/// The display path for what was typed or sent: absolute, Windows
/// separators, no `.` or `..`. A refusal says why.
pub fn normalize(sent: &str) -> Result<String, String> {
    let trimmed = sent.trim();
    if trimmed.is_empty() {
        return Err("The path is empty".to_owned());
    }
    // The long form Windows is given (`fs_path`) is accepted back.
    let chars: Vec<char> = trimmed.chars().collect();
    let mut start = 0;
    let mut verbatim = false;
    if chars.len() >= 4 && chars[0] == SEP && chars[1] == SEP && chars[2] == QUESTION {
        if chars[3] != SEP {
            return Err("The path is not one Windows knows".to_owned());
        }
        start = 4;
        verbatim = true;
    }
    let body = &trimmed[start..];
    let unc_typed = !verbatim && body.starts_with(SEP) && body[1..].starts_with(SEP);
    let mut pieces: Vec<String> = Vec::new();
    let mut root = String::new();
    let mut unc = unc_typed;
    for (i, piece) in body.split([SEP, SLASH]).enumerate() {
        if piece.is_empty() || piece == "." {
            continue;
        }
        if piece == ".." {
            // A share's computer is not a folder one can go above.
            if pieces.len() <= usize::from(unc) {
                return Err("The path goes above its root".to_owned());
            }
            pieces.pop();
            continue;
        }
        let first = i == 0 && pieces.is_empty() && root.is_empty();
        if first {
            let bytes = piece.as_bytes();
            if unc_typed {
                pieces.push(piece.to_owned());
                continue;
            }
            if bytes.len() == 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
                root = format!("{}{COLON}", (bytes[0] | 0x20).to_ascii_uppercase() as char);
                continue;
            }
            if verbatim && piece.eq_ignore_ascii_case("UNC") {
                unc = true;
                continue;
            }
        }
        check_name(piece)?;
        pieces.push(piece.to_owned());
    }
    let sep = SEP.to_string();
    if unc {
        if pieces.len() < 2 {
            return Err("A network path needs a computer and a share".to_owned());
        }
        return Ok(format!("{SEP}{SEP}{}", pieces.join(&sep)));
    }
    if root.is_empty() {
        return Err("The path has to be absolute: it starts with a drive letter".to_owned());
    }
    Ok(format!("{root}{SEP}{}", pieces.join(&sep)))
}

/// What Windows is given for a display path — one that came out of
/// [`normalize`], or was built from one by [`join_child`].
pub fn fs_path(display: &str) -> PathBuf {
    let chars: Vec<char> = display.chars().collect();
    let mut out = String::new();
    for c in [SEP, SEP, QUESTION, SEP] {
        out.push(c);
    }
    // A share keeps its own name space (`UNC` takes the two separators' place).
    if chars.len() >= 2 && chars[0] == SEP && chars[1] == SEP {
        out.push_str("UNC");
        out.push(SEP);
        out.push_str(&chars[2..].iter().collect::<String>());
    } else {
        out.push_str(display);
    }
    PathBuf::from(out)
}

/// The folder a path is in; `None` for a drive's root or a share's.
pub fn parent_of(display: &str) -> Option<String> {
    let chars: Vec<char> = display.chars().collect();
    if chars.starts_with(&[SEP, SEP]) {
        let mut separators = 0;
        for i in 2..chars.len() {
            if chars[i] == SEP {
                separators += 1;
                if separators == 2 {
                    return Some(chars[..i].iter().collect());
                }
            }
        }
        return None;
    }
    let trimmed = display.trim_end_matches(SEP);
    let cut = trimmed.rfind(SEP)?;
    let head = trimmed[..cut].to_owned();
    // A drive's root lost its one separator to the trim: give it back.
    Some(if head.ends_with(COLON) {
        format!("{head}{SEP}")
    } else {
        head
    })
}

/// The last part of a path; `None` for a root.
pub fn file_name_of(display: &str) -> Option<String> {
    let trimmed = display.trim_end_matches(SEP);
    let cut = trimmed.rfind(SEP)?;
    let name = &trimmed[cut + 1..];
    (name != "..").then(|| name.to_owned())
}

/// A folder plus a name that passed [`check_name`].
pub fn join_child(dir: &str, name: &str) -> String {
    let mut out = dir.trim_end_matches(SEP).to_owned();
    out.push(SEP);
    out.push_str(name);
    out
}

/// A file name and its extension split for "name (copy 2).ext": the dot of
/// a leading one (`.gitignore`) and a name without one stay whole.
pub fn split_extension(name: &str) -> (String, Option<String>) {
    let dot = name.rfind(DOT).filter(|at| *at > 0);
    match dot {
        Some(at) => (name[..at].to_owned(), Some(name[at..].to_owned())),
        None => (name.to_owned(), None),
    }
}

/// Whether `name` can be a file's or a folder's name under Windows. A
/// refusal says why.
pub fn check_name(name: &str) -> Result<(), String> {
    if name.is_empty() || name == "." || name == ".." {
        return Err("That is not a name Windows accepts".to_owned());
    }
    let bad = [
        char::from(60),
        char::from(62),
        COLON,
        char::from(34),
        SLASH,
        SEP,
        char::from(124),
        QUESTION,
        char::from(42),
    ];
    if name.chars().any(|c| c.is_control() || bad.contains(&c)) {
        let listed: String = bad.iter().map(|c| format!("{c} ")).collect();
        return Err(format!(
            "A name cannot contain any of these ({listed})or a control character"
        ));
    }
    if name.ends_with(DOT) || name.ends_with(' ') {
        return Err("A name cannot end with a dot or a space".to_owned());
    }
    if name.encode_utf16().count() > 255 {
        return Err("A name has 255 characters at most".to_owned());
    }
    let stem = name.split(DOT).next().unwrap_or(name);
    if RESERVED.iter().any(|kept| kept.eq_ignore_ascii_case(stem)) {
        return Err("Windows keeps that name for a device".to_owned());
    }
    Ok(())
}

/// A drive's root, or the signed-in person's own folder: neither goes to
/// the Recycle Bin from here.
fn is_protected(display: &str) -> bool {
    if parent_of(display).is_none() {
        return true;
    }
    std::env::var_os("USERPROFILE")
        .and_then(|p| p.into_string().ok())
        .and_then(|p| normalize(&p).ok())
        .is_some_and(|home| home.eq_ignore_ascii_case(display))
}

// ---------------------------------------------------------------------------
// rows
// ---------------------------------------------------------------------------

/// A file's modification time as unix milliseconds.
pub(crate) fn modified_of(meta: &Metadata) -> u64 {
    meta.last_write_time().saturating_sub(FILETIME_OFFSET) / 10_000
}

fn kind_of(is_link: bool, meta: Option<&Metadata>) -> Kind {
    if is_link {
        return Kind::Other;
    }
    match meta {
        Some(m) if m.file_attributes() & FILE_ATTRIBUTE_DIRECTORY != 0 => Kind::Dir,
        Some(m) if m.is_file() => Kind::File,
        _ => Kind::Other,
    }
}

fn rank(kind: Kind) -> u8 {
    match kind {
        Kind::Dir => 0,
        Kind::File => 1,
        Kind::Other => 2,
    }
}

/// A folder's rows: sorted, folders first. A folder that cannot be read is
/// a refusal in words.
pub fn list(dir: &str) -> Result<Listing, String> {
    let path = normalize(dir)?;
    let at = fs_path(&path);
    let meta = fs::metadata(&at).map_err(|e| unreadable(&path, &e))?;
    if !meta.is_dir() {
        return Err(format!("{path} is not a folder"));
    }
    let read = fs::read_dir(&at).map_err(|e| unreadable(&path, &e))?;
    let mut entries = Vec::new();
    for entry in read.flatten() {
        entries.push(row(&path, &entry));
    }
    entries.sort_by(|a, b| {
        rank(a.kind)
            .cmp(&rank(b.kind))
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
            .then_with(|| a.name.cmp(&b.name))
    });
    // One listing travels as one message, and a message has a size: a
    // folder of long names is cut to what fits in it — and says so —
    // whatever how many they are.
    let mut carried = 0usize;
    let fits = entries
        .iter()
        .position(|entry| {
            carried += LISTING_ROW + 6 * (entry.name.len() + entry.path.len());
            carried > LISTING_BYTES
        })
        .unwrap_or(entries.len())
        .min(LIST_CAP);
    let truncated = entries.len() > fits;
    entries.truncate(fits);
    Ok(Listing {
        path,
        entries,
        truncated,
    })
}

fn row(parent: &str, entry: &fs::DirEntry) -> Entry {
    let name = entry.file_name().to_string_lossy().into_owned();
    let file_type = entry.file_type().ok();
    let meta = entry.metadata().ok();
    let kind = kind_of(
        file_type.as_ref().is_some_and(|t| t.is_symlink()),
        meta.as_ref(),
    );
    let attrs = meta.as_ref().map(|m| m.file_attributes()).unwrap_or(0);
    Entry {
        path: join_child(parent, &name),
        size_bytes: if kind == Kind::File {
            meta.as_ref().map(Metadata::len).unwrap_or(0)
        } else {
            0
        },
        modified_ms: meta.as_ref().map(modified_of).unwrap_or(0),
        hidden: attrs & FILE_ATTRIBUTE_HIDDEN != 0,
        system: attrs & FILE_ATTRIBUTE_SYSTEM != 0,
        kind,
        name,
    }
}

/// What is at a path; `None` when there is nothing there.
pub fn stat(sent: &str) -> Result<Option<Stat>, String> {
    let path = normalize(sent)?;
    let meta = match fs::symlink_metadata(fs_path(&path)) {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(unreadable(&path, &e)),
    };
    let kind = kind_of(meta.file_type().is_symlink(), Some(&meta));
    Ok(Some(Stat {
        kind,
        size_bytes: if kind == Kind::File { meta.len() } else { 0 },
        modified_ms: modified_of(&meta),
    }))
}

/// The drives a pane can start from: fixed, removable with media in it,
/// and mapped network drives.
pub fn roots() -> Vec<Root> {
    // SAFETY: GetLogicalDrives has no preconditions and only returns a mask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32).filter_map(|bit| root_of(mask, bit)).collect()
}

fn root_of(mask: u32, bit: u32) -> Option<Root> {
    if mask & (1u32 << bit) == 0 {
        return None;
    }
    let root = format!("{}{COLON}{SEP}", char::from(b'A' + bit as u8));
    let root_wide = wide(&root);
    let at = PCWSTR(root_wide.as_ptr());
    // SAFETY: `at` is a NUL-terminated root path that outlives the calls;
    // they read it and write only through the buffers given.
    unsafe {
        match GetDriveTypeW(at) {
            DRIVE_FIXED | DRIVE_REMOVABLE | DRIVE_REMOTE => {}
            // Optical, a RAM disk, or a letter with nothing mounted.
            _ => return None,
        }
        let (mut total, mut free) = (0u64, 0u64);
        if GetDiskFreeSpaceExW(at, None, Some(&mut total), Some(&mut free)).is_err() {
            return None;
        }
        let mut name = [0u16; 261];
        let label = if GetVolumeInformationW(at, Some(&mut name), None, None, None, None).is_ok() {
            let end = name.iter().position(|u| *u == 0).unwrap_or(name.len());
            String::from_utf16_lossy(&name[..end]).trim().to_owned()
        } else {
            String::new()
        };
        Some(Root {
            path: root,
            label,
            free_bytes: Some(free),
            total_bytes: Some(total),
        })
    }
}

// ---------------------------------------------------------------------------
// changes
// ---------------------------------------------------------------------------

/// A new folder, and the folders on the way to it: the path it got. A
/// folder that is already there is not an error.
pub fn mkdir_p(sent: &str) -> Result<String, String> {
    let path = normalize(sent)?;
    let at = fs_path(&path);
    match fs::metadata(&at) {
        Ok(meta) if meta.is_dir() => return Ok(path),
        Ok(_) => return Err(format!("There is already a file named that: {path}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(unreadable(&path, &e)),
    }
    fs::create_dir_all(&at).map_err(|e| io_word("The folder could not be created", &e))?;
    Ok(path)
}

/// A folder that has to exist for a copy to land in it (the same as
/// [`mkdir_p`], for the engine).
pub fn ensure_dir(sent: &str) -> Result<(), String> {
    mkdir_p(sent).map(|_| ())
}

/// A new name, in the same folder. Never over a name that is already
/// there. Answers the new path.
pub fn rename(sent: &str, new_name: &str) -> Result<String, String> {
    let path = normalize(sent)?;
    let Some(parent) = parent_of(&path) else {
        return Err("A drive cannot be renamed here".to_owned());
    };
    check_name(new_name)?;
    let target = join_child(&parent, new_name);
    if target == path {
        return Ok(path);
    }
    // A name that is only the letter case of the present one is the same
    // entry, not another one in its way.
    if stat(&target)?.is_some() && !same_place(&path, &target)? {
        return Err(format!("There is already something named {new_name} there"));
    }
    let (from, to) = (
        wide(&fs_path(&path).to_string_lossy()),
        wide(&fs_path(&target).to_string_lossy()),
    );
    // SAFETY: two NUL-terminated paths that outlive the call; nothing else
    // is read, and no flag says a target may be replaced.
    unsafe {
        MoveFileExW(
            PCWSTR(from.as_ptr()),
            PCWSTR(to.as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )
    }
    .map_err(|e| os_word("Windows would not rename it", &e))?;
    Ok(target)
}

/// One file, gone (a move's source, once its copy is verified).
pub fn remove_file(sent: &str) -> Result<(), String> {
    let path = normalize(sent)?;
    fs::remove_file(fs_path(&path))
        .map_err(|e| io_word(&format!("{path} could not be removed"), &e))
}

/// A folder, gone — only while it is empty.
pub fn remove_dir_if_empty(sent: &str) -> Result<(), String> {
    let path = normalize(sent)?;
    fs::remove_dir(fs_path(&path)).map_err(|e| {
        io_word(
            &format!("{path} could not be removed (it is not empty, or Windows refused)"),
            &e,
        )
    })
}

/// Puts a finished copy under its final name: over the old one only when
/// `overwrite` says so.
pub(crate) fn commit(from: &OsStr, to: &str, overwrite: bool) -> Result<(), String> {
    let source = wide(&from.to_string_lossy());
    let target = wide(&fs_path(to).to_string_lossy());
    let flags = if overwrite {
        MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH
    } else {
        MOVEFILE_WRITE_THROUGH
    };
    // SAFETY: two NUL-terminated paths that outlive the call.
    unsafe { MoveFileExW(PCWSTR(source.as_ptr()), PCWSTR(target.as_ptr()), flags) }
        .map_err(|e| os_word("The finished copy could not be put under its name", &e))
}

/// A copy's modification time, kept from its source.
pub(crate) fn set_modified(file: &fs::File, modified_ms: u64) -> Result<(), String> {
    // The date may be the other computer's to send: one past what a clock
    // can count is refused here, not let overflow the sum.
    let when = UNIX_EPOCH
        .checked_add(std::time::Duration::from_millis(modified_ms))
        .ok_or_else(|| "The file's date is not one this computer can keep".to_owned())?;
    file.set_times(fs::FileTimes::new().set_modified(when))
        .map_err(|e| io_word("The copy's date could not be kept", &e))
}

/// To the Recycle Bin where the drive has one; for good where it does not
/// (the owner, 2026-12-22: "if recycle is off, computer can delete
/// anyway") — said plainly before the question and again in the outcome.
/// A drive's root and the signed-in person's own folder are refused
/// outright, and so is a network folder, which has no Recycle Bin to go
/// to. What happens to each file is watched per file (see
/// [`WatchingEachDelete`]) and the outcome says how many were recycled
/// and how many were destroyed.
pub fn trash(sent: &[String]) -> Result<TrashOutcome, String> {
    let mut paths = Vec::with_capacity(sent.len());
    for one in sent {
        let path = normalize(one)?;
        if is_protected(&path) {
            return Err(format!("{path} cannot be deleted"));
        }
        if is_network(&path) {
            return Err(
                "A network folder has no Recycle Bin, so nothing there is deleted".to_owned(),
            );
        }
        paths.push(path);
    }
    if paths.is_empty() {
        return Ok(TrashOutcome::default());
    }
    // The shell wants a thread of its own, in the single-threaded
    // apartment: the thread pool's threads stay as they are.
    let (tx, rx) = std::sync::mpsc::channel();
    let work = paths.clone();
    std::thread::spawn(move || {
        let outcome = trash_on_shell_thread(&work);
        let _ = tx.send(outcome);
    });
    rx.recv()
        .map_err(|_| "The Recycle Bin did not answer".to_owned())?
}

/// What a Recycle Bin call would do to these paths: how many would be
/// recycled, how many destroyed for good — their drive's Recycle Bin is
/// turned off. The window asks its question in these words before
/// anything is asked of Windows. The same refusals as the delete itself
/// (a drive's root, the person's own folder, a network folder).
pub fn trash_plan(sent: &[String]) -> Result<TrashPlan, String> {
    let mut plan = TrashPlan::default();
    for one in sent {
        let path = normalize(one)?;
        if is_protected(&path) {
            return Err(format!("{path} cannot be deleted"));
        }
        if is_network(&path) {
            return Err(
                "A network folder has no Recycle Bin, so nothing there is deleted".to_owned(),
            );
        }
        if bin_turned_off(&path) {
            plan.destroy += 1;
        } else {
            plan.recycle += 1;
        }
    }
    Ok(plan)
}

/// Whether the drive of this path has its Recycle Bin turned off
/// (`NukeOnDelete` in the per-volume BitBucket key — the same setting
/// Windows' own Bin page writes). Unknown says on: the delete is asked to
/// recycle, and what actually happens is watched per file and said in the
/// outcome.
fn bin_turned_off(display: &str) -> bool {
    let root: String = display.chars().take(3).collect();
    let root_wide = wide(&root);
    let mut volume = [0u16; 50];
    // SAFETY: `root_wide` is a NUL-terminated root path that outlives the
    // call; `volume` is the declared 50-character buffer the call wants.
    let named =
        unsafe { GetVolumeNameForVolumeMountPointW(PCWSTR(root_wide.as_ptr()), &mut volume) };
    if named.is_err() {
        return false;
    }
    let volume = String::from_utf16_lossy(&volume);
    let Some(guid) = volume
        .trim_end_matches(['\\', '\0'])
        .strip_prefix(r"\\?\Volume")
    else {
        return false;
    };
    let subkey = format!(
        "Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\BitBucket\\Volume\\{guid}"
    );
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: two NUL-terminated names that outlive the call, and a
    // DWORD-sized buffer of exactly the size said.
    let read = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            PCWSTR(wide(&subkey).as_ptr()),
            PCWSTR(wide("NukeOnDelete").as_ptr()),
            RRF_RT_REG_DWORD,
            None,
            Some(&mut value as *mut u32 as _),
            Some(&mut size),
        )
    };
    read.is_ok() && value == 1
}

/// Whether two paths of this computer lead to one and the same file or
/// folder — as the disk sees them: through every link (a junction, a
/// symbolic link), and whatever the letter case. Two names that look
/// different and are one file must never be copied one over the other.
pub fn same_place(a: &str, b: &str) -> Result<bool, String> {
    Ok(real_of(a)? == real_of(b)?)
}

/// Whether `inner` is `outer` itself or lies inside it, as the disk sees
/// them (as [`same_place`] does).
pub fn inside(inner: &str, outer: &str) -> Result<bool, String> {
    let (inner, outer) = (real_of(inner)?, real_of(outer)?);
    let under = if outer.ends_with(SEP) {
        inner.starts_with(&outer)
    } else {
        inner.starts_with(&format!("{outer}{SEP}"))
    };
    Ok(inner == outer || under)
}

/// The path as the disk has it: every link followed, in the disk's own
/// letter case (lower-cased here for comparing). A path that is not there
/// yet is its nearest folder that is, with the rest as typed.
fn real_of(display: &str) -> Result<String, String> {
    if let Ok(real) = fs::canonicalize(fs_path(display)) {
        // Windows answers in its long form; a share's keeps its own shape.
        let real = real.to_string_lossy().into_owned();
        let real = real
            .strip_prefix("\\\\?\\UNC\\")
            .map(|rest| format!("{SEP}{SEP}{rest}"))
            .unwrap_or_else(|| real.strip_prefix("\\\\?\\").unwrap_or(&real).to_owned());
        return Ok(real.to_lowercase());
    }
    match (parent_of(display), file_name_of(display)) {
        (Some(parent), Some(name)) => {
            Ok(format!("{}{SEP}{}", real_of(&parent)?, name.to_lowercase()))
        }
        _ => Err(format!("{display} cannot be found")),
    }
}

/// A share (`\\computer\share\…`), or a folder on a mapped network drive:
/// Windows has no Recycle Bin for either.
pub(crate) fn is_network(display: &str) -> bool {
    if display.starts_with(&[SEP, SEP][..]) {
        return true;
    }
    // `X:\…`: the letter's root is what Windows is asked about.
    let root: String = display.chars().take(3).collect();
    let root_wide = wide(&root);
    // SAFETY: `root_wide` is a NUL-terminated root path that outlives the
    // call, and GetDriveTypeW only reads it.
    unsafe { GetDriveTypeW(PCWSTR(root_wide.as_ptr())) == DRIVE_REMOTE }
}

/// Whether the path's own links lead to a network place: a link under a
/// local drive letter can point at a share, and the letter says nothing
/// about it. (Windows resolves a path through its links to a verbatim
/// one, and a share's verbatim form is `\\?\UNC\…` — every local path's
/// is `\\?\C:\…`, so the prefix tells them apart.) A path that cannot be
/// resolved (nothing is there) leads nowhere — the operation itself will
/// say what it does not find.
pub(crate) fn leads_to_network(display: &str) -> bool {
    fs::canonicalize(fs_path(display))
        .map(|real| real.to_string_lossy().starts_with(r"\\?\UNC\"))
        .unwrap_or(false)
}

fn trash_on_shell_thread(paths: &[String]) -> Result<TrashOutcome, String> {
    // SAFETY: no reserved parameter; this thread is new, and is left to
    // COM only for the calls below.
    let started =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if started.is_err() {
        return Err("The Windows shell did not start on its thread".to_owned());
    }
    let outcome = trash_with_shell(paths);
    // SAFETY: balances the CoInitializeEx that succeeded above, on this
    // thread.
    unsafe { CoUninitialize() };
    outcome
}

/// What the Windows shell is asked before it deletes each file. It says,
/// for that one, whether it is on its way to the Recycle Bin; one that is
/// not — the Bin is turned off for the drive, has no room for it, the
/// drive has none — is counted here as going for good, and allowed: the
/// owner ruled (2026-12-22) that a computer may delete anyway where its
/// Bin is off. The outcome names how many were destroyed, and the
/// question before it said so. (Asked merely to recycle, the shell
/// destroys such a file and reports success — measured on a drive whose
/// Bin is turned off, 2026-12-21.)
#[implement(IFileOperationProgressSink)]
struct WatchingEachDelete {
    /// How many files the shell said are NOT on their way to the Bin.
    destroyed: Arc<AtomicUsize>,
}

#[allow(clippy::too_many_arguments)]
impl IFileOperationProgressSink_Impl for WatchingEachDelete_Impl {
    fn StartOperations(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn FinishOperations(&self, _hrresult: windows_core::HRESULT) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostRenameItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrrename: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostMoveItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrmove: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostCopyItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _hrcopy: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreDeleteItem(
        &self,
        dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        let recycles = dwflags & TSF_DELETE_RECYCLE_IF_POSSIBLE.0 as u32 != 0;
        if !recycles {
            self.destroyed.fetch_add(1, Ordering::Relaxed);
        }
        Ok(())
    }
    fn PostDeleteItem(
        &self,
        _dwflags: u32,
        _psiitem: windows_core::Ref<'_, IShellItem>,
        _hrdelete: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PreNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn PostNewItem(
        &self,
        _dwflags: u32,
        _psidestinationfolder: windows_core::Ref<'_, IShellItem>,
        _psznewname: &windows_core::PCWSTR,
        _psztemplatename: &windows_core::PCWSTR,
        _dwfileattributes: u32,
        _hrnew: windows_core::HRESULT,
        _psinewlycreated: windows_core::Ref<'_, IShellItem>,
    ) -> windows_core::Result<()> {
        Ok(())
    }
    fn UpdateProgress(&self, _iworktotal: u32, _iworksofar: u32) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResetTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn PauseTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
    fn ResumeTimer(&self) -> windows_core::Result<()> {
        Ok(())
    }
}

fn trash_with_shell(paths: &[String]) -> Result<TrashOutcome, String> {
    let destroyed_will = Arc::new(AtomicUsize::new(0));
    // SAFETY: the FileOperation class is in-process; the calls below pass
    // a flag word, a number and shell items, and the flags say no window
    // is shown.
    unsafe {
        let op: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER)
            .map_err(|e| os_word("The Windows file operation did not start", &e))?;
        // Recycle where the Bin can take the file; where it cannot, the
        // owner has ruled that the delete goes ahead — watched per file,
        // and said in the outcome.
        op.SetOperationFlags(
            FOF_ALLOWUNDO
                | FOF_NOCONFIRMATION
                | FOF_SILENT
                | FOF_NOERRORUI
                | FOFX_RECYCLEONDELETE
                | FOFX_EARLYFAILURE,
        )
        .map_err(|e| os_word("The Windows file operation did not start", &e))?;
        let sink: IFileOperationProgressSink = WatchingEachDelete {
            destroyed: Arc::clone(&destroyed_will),
        }
        .into();
        let guard = op
            .Advise(&sink)
            .map_err(|e| os_word("The Windows file operation did not start", &e))?;
        let there = |path: &String| fs::symlink_metadata(fs_path(path)).is_ok();
        let mut outcome = TrashOutcome::default();
        let mut queued: Vec<&String> = Vec::with_capacity(paths.len());
        for path in paths {
            // The display path itself: the shell refuses its long form
            // (`\\?\…`) outright.
            let at = wide(path);
            let item: Result<IShellItem, _> =
                SHCreateItemFromParsingName(PCWSTR(at.as_ptr()), None);
            // What the shell will not even take is left to the counting
            // below: it is still there, so it is said.
            if item.and_then(|item| op.DeleteItem(&item, None)).is_ok() {
                queued.push(path);
            }
        }
        let went_wrong = op.PerformOperations().is_err();
        let _ = op.GetAnyOperationsAborted();
        let _ = op.Unadvise(guard);
        // What the operation did is found by looking at the disk, never by
        // what the shell accepted: a file counts as dealt with only when
        // the shell had it and it is gone. Of those, the shell's own
        // per-file word says how many it destroyed rather than recycled;
        // everything still there — or never there — is named.
        let gone = queued.iter().filter(|path| !there(path)).count();
        outcome.destroyed = destroyed_will.load(Ordering::Relaxed).min(gone);
        outcome.trashed = gone - outcome.destroyed;
        outcome.failed = paths
            .iter()
            .filter(|path| !queued.contains(path) || there(path))
            .cloned()
            .collect();
        // (Nothing queued is no failure of the shell's: it was not asked.)
        if went_wrong && !queued.is_empty() && gone == 0 {
            return Err("Windows did not delete it. Nothing was deleted".to_owned());
        }
        Ok(outcome)
    }
}

/// Opens a file or folder of this computer with whatever Windows opens it
/// with, as a double-click does — the exact path and nothing made of it (no
/// variable of its name expanded, no application looked up because its
/// name resembles it).
pub fn open(sent: &str) -> Result<(), String> {
    let path = normalize(sent)?;
    if stat(&path)?.is_none() {
        return Err(format!("There is nothing at {path}"));
    }
    // The shell wants a thread of its own, in the single-threaded
    // apartment, like the Recycle Bin call: the pool's threads stay as
    // they are.
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(open_on_shell_thread(&path));
    });
    rx.recv().map_err(|_| "Windows did not answer".to_owned())?
}

/// The shell call itself, on a thread that is COM's for the moment.
fn open_on_shell_thread(path: &str) -> Result<(), String> {
    // SAFETY: no reserved parameter; this thread is new, and is left to
    // COM only for the calls below.
    let started =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    if started.is_err() {
        return Err("The Windows shell did not start on its thread".to_owned());
    }
    let (verb, file) = (wide("open"), wide(path));
    // SAFETY: two NUL-terminated strings that outlive the call; no
    // parameter, directory or window is passed.
    let code = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // SAFETY: balances the CoInitializeEx that succeeded above, on this
    // thread.
    unsafe { CoUninitialize() };
    // The shell answers above 32 when it opened something.
    if code.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not open it (its answer was {})",
            code.0 as i32
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::commander::testkit::Scratch;

    fn scratch(tag: &str) -> Scratch {
        Scratch::new(tag)
    }

    fn write(path: &str, bytes: &[u8]) {
        let at = fs_path(path);
        if let Some(parent) = at.parent() {
            fs::create_dir_all(parent).expect("parent folders");
        }
        fs::write(at, bytes).expect("write");
    }

    #[test]
    fn normalize_makes_one_display_path() {
        assert_eq!(normalize("C:"), Ok(format!("C:{SEP}")));
        assert_eq!(normalize("c:\\a"), Ok(format!("C:{SEP}a")));
        assert_eq!(normalize("C:/a//b/./"), Ok(format!("C:{SEP}a{SEP}b")));
        assert_eq!(normalize("C:\\a\\b\\..\\c"), Ok(format!("C:{SEP}a{SEP}c")));
        assert_eq!(normalize("  C:\\a  "), Ok(format!("C:{SEP}a")));
        assert_eq!(
            normalize("\\\\server\\share\\dir"),
            Ok(format!("{SEP}{SEP}server{SEP}share{SEP}dir"))
        );
        // The long form Windows is given comes back as it was sent.
        assert_eq!(
            normalize(&fs_path(&format!("C:{SEP}a{SEP}b")).to_string_lossy()),
            Ok(format!("C:{SEP}a{SEP}b"))
        );
        assert_eq!(
            normalize(&fs_path(&format!("{SEP}{SEP}server{SEP}share{SEP}b")).to_string_lossy()),
            Ok(format!("{SEP}{SEP}server{SEP}share{SEP}b"))
        );
        assert!(
            fs_path(&format!("{SEP}{SEP}server{SEP}share{SEP}b"))
                .to_string_lossy()
                .starts_with(&format!("{SEP}{SEP}{QUESTION}{SEP}UNC{SEP}server"))
        );
    }

    #[test]
    fn normalize_refuses_what_is_not_an_absolute_clean_path() {
        assert_eq!(normalize(""), Err("The path is empty".to_owned()));
        assert_eq!(
            normalize("a\\b"),
            Err("The path has to be absolute: it starts with a drive letter".to_owned())
        );
        assert_eq!(
            normalize("C:\\..\\a"),
            Err("The path goes above its root".to_owned())
        );
        assert_eq!(
            normalize("\\\\server"),
            Err("A network path needs a computer and a share".to_owned())
        );
        assert_eq!(normalize("C:\\a<b>"), Err(normalize("C:\\<").unwrap_err()));
        assert_eq!(
            normalize("C:\\CON"),
            Err("Windows keeps that name for a device".to_owned())
        );
        assert_eq!(
            normalize("C:\\a."),
            Err("A name cannot end with a dot or a space".to_owned())
        );
    }

    #[test]
    fn paths_split_and_join() {
        assert_eq!(
            parent_of(&format!("C:{SEP}a{SEP}b")),
            Some(format!("C:{SEP}a"))
        );
        assert_eq!(parent_of(&format!("C:{SEP}a")), Some(format!("C:{SEP}")));
        assert_eq!(parent_of(&format!("C:{SEP}")), None);
        assert_eq!(
            parent_of(&format!("{SEP}{SEP}s{SEP}share{SEP}a")),
            Some(format!("{SEP}{SEP}s{SEP}share"))
        );
        assert_eq!(parent_of(&format!("{SEP}{SEP}s{SEP}share")), None);
        assert_eq!(
            file_name_of(&format!("C:{SEP}a{SEP}b")),
            Some("b".to_owned())
        );
        assert_eq!(file_name_of(&format!("C:{SEP}")), None);
        assert_eq!(join_child(&format!("C:{SEP}"), "x"), format!("C:{SEP}x"));
        assert_eq!(
            join_child(&format!("C:{SEP}a"), "x"),
            format!("C:{SEP}a{SEP}x")
        );
        assert_eq!(
            split_extension("b.txt"),
            ("b".to_owned(), Some(".txt".to_owned()))
        );
        assert_eq!(split_extension("b"), ("b".to_owned(), None));
        assert_eq!(
            split_extension(".gitignore"),
            (".gitignore".to_owned(), None)
        );
        assert_eq!(
            split_extension("a.b.c"),
            ("a.b".to_owned(), Some(".c".to_owned()))
        );
    }

    #[test]
    fn check_name_says_why() {
        assert_eq!(check_name("a b.txt"), Ok(()));
        for bad in [
            "", ".", "..", "a/b", "a\\b", "a:b", "a?b", "a*b", "a\"b", "a<b", "a|b", "nul",
            "Com1.txt", "x.", "x ",
        ] {
            assert!(check_name(bad).is_err(), "{bad} must be refused");
        }
        let long: String = std::iter::repeat_n('x', 256).collect();
        assert!(check_name(&long).is_err());
    }

    #[test]
    fn list_reads_rows_sorted_and_stat_tells_what_is_there() {
        let dir = scratch("list");
        write(&dir.path("z.txt"), b"zz");
        write(&dir.path("Alpha.md"), b"a");
        write(&dir.path(&format!("Sub{SEP}inner.txt")), b"i");
        write(&dir.path("empty"), b"");
        let listed = list(&dir.root).expect("list");
        assert_eq!(listed.path, dir.root);
        assert!(!listed.truncated);
        let names: Vec<(String, Kind)> = listed
            .entries
            .iter()
            .map(|e| (e.name.clone(), e.kind))
            .collect();
        assert_eq!(
            names,
            vec![
                ("Sub".to_owned(), Kind::Dir),
                ("Alpha.md".to_owned(), Kind::File),
                ("empty".to_owned(), Kind::File),
                ("z.txt".to_owned(), Kind::File)
            ]
        );
        let alpha = &listed.entries[1];
        assert_eq!((alpha.size_bytes, &alpha.path), (1, &dir.path("Alpha.md")));
        assert_eq!(listed.entries[2].size_bytes, 0);
        assert!(alpha.modified_ms > 1_500_000_000_000);
        assert_eq!(
            stat(&dir.path("z.txt"))
                .expect("stat")
                .map(|s| (s.kind, s.size_bytes)),
            Some((Kind::File, 2))
        );
        assert_eq!(stat(&dir.path("nowhere")).expect("stat"), None);
        assert_eq!(
            stat(&dir.path("Sub")).expect("stat").map(|s| s.kind),
            Some(Kind::Dir)
        );
        assert_eq!(
            list(&dir.path("z.txt")).unwrap_err(),
            format!("{} is not a folder", dir.path("z.txt"))
        );
        assert!(
            list(&dir.path("nowhere"))
                .unwrap_err()
                .starts_with("There is nothing at")
        );
    }

    #[test]
    fn new_folder_rename_and_removals() {
        let dir = scratch("changes");
        let made = mkdir_p(&dir.path(&format!("a{SEP}b"))).expect("mkdir");
        assert_eq!(made, dir.path(&format!("a{SEP}b")));
        assert_eq!(mkdir_p(&made).expect("again"), made);
        write(&dir.path("a.txt"), b"x");
        assert!(
            mkdir_p(&dir.path("a.txt"))
                .unwrap_err()
                .starts_with("There is already a file")
        );
        let renamed = rename(&dir.path("a.txt"), "b.txt").expect("rename");
        assert_eq!(renamed, dir.path("b.txt"));
        assert_eq!(stat(&dir.path("a.txt")).expect("gone"), None);
        assert!(rename(&dir.path("b.txt"), "c:d").is_err());
        assert!(
            rename(&format!("C:{SEP}"), "x")
                .unwrap_err()
                .starts_with("A drive")
        );
        write(&dir.path("taken.txt"), b"t");
        assert!(
            rename(&dir.path("b.txt"), "taken.txt")
                .unwrap_err()
                .starts_with("There is already something")
        );
        assert_eq!(fs::read(fs_path(&renamed)).expect("bytes"), b"x");
        remove_file(&renamed).expect("remove file");
        assert_eq!(stat(&renamed).expect("gone"), None);
        remove_dir_if_empty(&made).expect("remove empty dir");
        assert!(
            remove_dir_if_empty(&dir.root).is_err(),
            "a folder with a file stays"
        );
    }

    #[test]
    fn a_link_is_shown_and_not_followed() {
        let dir = Scratch::new("link");
        dir.write(&format!("real{SEP}inside.txt"), b"real");
        // A junction needs no privilege to make (a symbolic link does).
        let junction = dir.path("junction");
        let made = std::process::Command::new("cmd")
            .args(["/c", "mklink", "/J"])
            .arg(&junction)
            .arg(dir.path("real"))
            .output()
            .expect("cmd");
        assert!(
            made.status.success(),
            "mklink /J: {}",
            String::from_utf8_lossy(&made.stderr)
        );
        let listed = list(&dir.root).expect("list");
        assert_eq!(
            listed
                .entries
                .iter()
                .map(|e| (e.name.as_str(), e.kind))
                .collect::<Vec<_>>(),
            vec![("real", Kind::Dir), ("junction", Kind::Other)]
        );
        assert_eq!(
            stat(&junction).expect("stat").map(|s| s.kind),
            Some(Kind::Other)
        );
        // The link goes, not what it points to.
        fs::remove_dir(fs_path(&junction)).expect("remove the junction");
        assert!(dir.exists(&format!("real{SEP}inside.txt")));
    }

    #[test]
    fn roots_name_the_fixed_drive() {
        let all = roots();
        let c = all
            .iter()
            .find(|r| r.path == format!("C:{SEP}"))
            .expect("the C drive");
        assert!(c.free_bytes.unwrap() < c.total_bytes.unwrap());
        assert!(all.iter().all(|r| r.path.len() == 3));
    }

    #[test]
    fn trash_refuses_roots_and_the_own_folder() {
        assert!(
            trash(&[format!("C:{SEP}")])
                .unwrap_err()
                .contains("cannot be deleted")
        );
        let home = std::env::var("USERPROFILE").expect("USERPROFILE");
        assert!(trash(&[home]).is_err());
        assert_eq!(trash(&[]).expect("nothing asked"), TrashOutcome::default());
    }

    /// Runs by hand only (`cargo test -- --ignored`): it puts ONE small
    /// file into this user's Recycle Bin, where it stays until the Bin is
    /// emptied.
    #[test]
    #[ignore = "puts a small test file into the user's Recycle Bin"]
    fn trash_puts_a_file_in_the_recycle_bin() {
        let dir = scratch("recycle");
        let file = dir.path("deeparzak-commander-test.txt");
        write(&file, b"recycled by the Deeparzak Commander test");
        let outcome = trash(std::slice::from_ref(&file)).expect("trash");
        assert_eq!(outcome.trashed, 1);
        assert_eq!(outcome.failed, Vec::<String>::new());
        assert_eq!(stat(&file).expect("stat"), None);
    }

    /// The sink no longer refuses a file the shell would destroy (the
    /// owner, 2026-12-22: delete anyway where the Bin is off) — it counts
    /// it, so the outcome can say how many went for good. The flag word
    /// is the shell's own per-file answer. (The real shell asking is the
    /// test run by hand below.)
    #[test]
    fn the_sink_counts_what_would_be_destroyed_and_stays_out_of_the_way() {
        use windows::Win32::UI::Shell::IFileOperationProgressSink as Asked;
        let destroyed = Arc::new(AtomicUsize::new(0));
        let sink: Asked = WatchingEachDelete {
            destroyed: Arc::clone(&destroyed),
        }
        .into();
        // SAFETY: a plain callback on this thread; the item is not looked at.
        // 0x202: no TSF_DELETE_RECYCLE_IF_POSSIBLE — for good.
        let answer = unsafe { sink.PreDeleteItem(0x202, None::<&IShellItem>) };
        assert!(answer.is_ok(), "nothing is refused any more");
        assert_eq!(destroyed.load(Ordering::Relaxed), 1);
        // SAFETY: as above. 0x282: on its way to the Bin.
        let answer = unsafe { sink.PreDeleteItem(0x282, None::<&IShellItem>) };
        assert!(answer.is_ok());
        assert_eq!(destroyed.load(Ordering::Relaxed), 1, "not counted twice");
    }

    /// The plan reads the drive's own Bin setting: with the Bin on (this
    /// machine, the owner switched it on), everything is said to recycle.
    /// The refusals of the delete itself are the plan's too.
    #[test]
    fn the_plan_says_what_the_delete_would_do() {
        let dir = scratch("plan");
        dir.write("a.txt", b"x");
        dir.write("b.txt", b"y");
        let plan = trash_plan(&[dir.path("a.txt"), dir.path("b.txt")]).expect("the plan");
        assert_eq!(plan.recycle, 2, "{plan:?}");
        assert_eq!(plan.destroy, 0, "{plan:?}");
        let why = trash_plan(&[format!("C:{SEP}")]).unwrap_err();
        assert!(why.contains("cannot be deleted"), "{why}");
        let why = trash_plan(&[format!("{SEP}{SEP}box{SEP}share{SEP}n")]).unwrap_err();
        assert!(why.contains("no Recycle Bin"), "{why}");
    }

    #[test]
    fn trash_refuses_a_network_folder_before_anything_is_asked() {
        let why = trash(&[format!("{SEP}{SEP}box{SEP}share{SEP}note.txt")]).unwrap_err();
        assert!(why.contains("no Recycle Bin"), "{why}");
        assert!(!is_network(&format!("C:{SEP}Users")));
        assert!(is_network(&format!("{SEP}{SEP}box{SEP}share{SEP}note.txt")));
    }

    /// What was never there is named and not counted — on any machine, the
    /// shell having nothing to do.
    #[test]
    fn trash_names_what_was_never_there_and_claims_nothing() {
        let dir = scratch("trash-missing");
        let missing = dir.path("never-written.txt");
        let outcome = trash(std::slice::from_ref(&missing)).expect("trash");
        assert_eq!(outcome.trashed, 0, "{outcome:?}");
        assert_eq!(outcome.failed, vec![missing.clone()]);
    }

    #[test]
    fn a_date_past_every_clock_is_refused_not_a_panic() {
        let dir = scratch("set-modified");
        let file = fs::File::create(fs_path(&dir.path("kept.txt"))).expect("the file");
        assert!(set_modified(&file, u64::MAX).is_err());
    }

    /// What is not there is not opened — and the shell is not asked (these
    /// three never reach it).
    #[test]
    fn opening_asks_for_something_that_is_there() {
        let dir = scratch("open");
        let why = open(&dir.path("never-written.txt")).unwrap_err();
        assert!(why.contains("nothing at"), "{why}");
        assert!(open("notes.txt").is_err());
        assert!(open("").is_err());
    }

    /// Runs by hand only (`cargo test -- --ignored`), with the Bin on: a
    /// junction in the selection must go to the Bin as the LINK it is —
    /// whatever it points to stays exactly where it was. (Found in review:
    /// nothing here had ever watched the shell meet a link.)
    #[test]
    #[ignore = "puts two small items into the user's Recycle Bin"]
    fn trash_of_a_junction_takes_the_link_not_what_it_points_to() {
        let dir = scratch("junction-trash");
        dir.write(&format!("folder{SEP}inside.txt"), b"the target stays");
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J", &dir.path("link"), &dir.path("folder")])
            .output()
            .expect("mklink");
        assert!(
            made.status.success(),
            "mklink: {}{}",
            String::from_utf8_lossy(&made.stdout),
            String::from_utf8_lossy(&made.stderr)
        );
        dir.write("plain.txt", b"gone");
        let outcome = trash(&[dir.path("link"), dir.path("plain.txt")]).expect("trash");
        assert_eq!(outcome.trashed, 2, "{outcome:?}");
        assert!(outcome.failed.is_empty(), "{outcome:?}");
        // The link's target was not followed into: the folder and its file
        // are still on the disk, byte for byte.
        assert_eq!(
            dir.read(&format!("folder{SEP}inside.txt")),
            b"the target stays"
        );
    }

    /// Runs by hand only (`cargo test -- --ignored`): where this drive's
    /// Bin is on it puts ONE small file into it, where it stays until the
    /// Bin is emptied; where the Bin is off the file is deleted for good
    /// (the owner, 2026-12-22). The run says which one this machine did,
    /// and the outcome must match the truth either way.
    #[test]
    #[ignore = "puts one small test file into the user's Recycle Bin, or deletes it for good where its Bin is off"]
    fn trash_is_recycled_or_deleted_for_good_and_says_which() {
        let dir = scratch("recycle");
        let file = dir.path("deeparzak-commander-test.txt");
        write(&file, b"recycled by the Deeparzak Commander test");
        let outcome = trash(std::slice::from_ref(&file)).expect("the delete");
        assert!(outcome.failed.is_empty(), "{outcome:?}");
        assert_eq!(stat(&file).expect("stat"), None, "still there, yet counted");
        if outcome.destroyed == 0 {
            assert_eq!(outcome.trashed, 1, "{outcome:?}");
            eprintln!("BY HAND: the Recycle Bin took the file");
        } else {
            // The owner, 2026-12-22: where the drive's Bin is off, the
            // delete goes ahead — for good, and said so.
            assert_eq!(outcome.destroyed, 1, "{outcome:?}");
            assert_eq!(outcome.trashed, 0, "{outcome:?}");
            eprintln!("BY HAND: deleted for good (this drive's Bin is off), and said so");
        }
    }

    /// One listing is one message: a folder of long names is cut to what
    /// fits — and says so — while what it sends stays well under the limit.
    #[test]
    fn a_listing_fits_one_message_however_long_the_names() {
        let dir = scratch("long-listing");
        let name = "n".repeat(200);
        for n in 0..1400 {
            write(&dir.path(&format!("{name}-{n:04}.txt")), b"x");
        }
        let listed = list(&dir.root).expect("listed");
        assert!(
            listed.truncated,
            "{} rows and not cut",
            listed.entries.len()
        );
        let sent = serde_json::to_vec(&listed).expect("json").len();
        assert!(sent < 4 * 1024 * 1024, "{sent} bytes sent");
    }

    /// A name that is only the letter case of the present one is the same
    /// entry: renamed, not refused as "already there".
    #[test]
    fn a_name_renamed_to_its_own_other_case_is_renamed() {
        let dir = scratch("case-rename");
        let file = dir.path("notes.txt");
        write(&file, b"x");
        let renamed = rename(&file, "Notes.TXT").expect("renamed");
        assert!(renamed.ends_with("Notes.TXT"), "{renamed}");
        let names: Vec<String> = list(&dir.root)
            .expect("listed")
            .entries
            .into_iter()
            .map(|entry| entry.name)
            .collect();
        assert_eq!(names, vec!["Notes.TXT".to_owned()]);
        // Another file under that name, in any case, is still in the way.
        write(&dir.path("other.txt"), b"y");
        assert!(rename(&dir.path("other.txt"), "notes.txt").is_err());
    }

    /// Two names for one file are one place, as the disk sees them; and
    /// "inside" follows a link.
    #[test]
    fn two_names_for_one_file_are_one_place() {
        let dir = scratch("same-place");
        dir.folder(&format!("real{SEP}new"));
        let file = dir.path(&format!("real{SEP}a.txt"));
        write(&file, b"x");
        assert!(same_place(&file, &file.to_uppercase()).expect("asked"));
        assert!(!same_place(&file, &dir.path(&format!("real{SEP}b.txt"))).expect("asked"));
        assert!(
            inside(
                &dir.path(&format!("real{SEP}new{SEP}deeper")),
                &dir.path("real")
            )
            .expect("asked")
        );
        assert!(inside(&dir.path("real"), &dir.path("real")).expect("asked"));
        assert!(!inside(&dir.path("real"), &dir.path(&format!("real{SEP}new"))).expect("asked"));
    }
}
