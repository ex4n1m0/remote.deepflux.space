//! Text clipboard (the system tools): read and write CF_UNICODETEXT for the
//! assistant — "what did I just copy", "put this on the clipboard".
//!
//! Reviewed unsafe, the `agent/winctl.rs` precedent: every call is checked
//! and the clipboard is closed again on every path. Invariant 6: what the
//! clipboard holds never reaches a log line or an error message — the
//! outcomes carry counts only.

use std::thread::sleep;
use std::time::Duration;

use windows::Win32::Foundation::{GlobalFree, HANDLE, HGLOBAL};
use windows::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, GetClipboardData, IsClipboardFormatAvailable, OpenClipboard,
    SetClipboardData,
};
use windows::Win32::System::Memory::{
    GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
};
use windows::Win32::System::Ole::CF_UNICODETEXT;

/// Characters one read returns; a longer text is cut and the outcome says so.
const GET_MAX_CHARS: usize = 64 * 1024;
/// UTF-16 code units one write takes — a 1 MiB CF_UNICODETEXT payload.
const SET_MAX_UNITS: usize = 512 * 1024;
/// Another program usually keeps the clipboard for a few milliseconds only.
const OPEN_TRIES: u32 = 10;
const OPEN_WAIT: Duration = Duration::from_millis(15);
const NO_TEXT: &str = "the clipboard holds no text (a picture, files, or nothing)";

/// The clipboard's text. Longer than [`GET_MAX_CHARS`] characters, the first
/// of them come back with a line at the end that says the text was cut.
pub fn get() -> Result<String, String> {
    let _open = open()?;
    let format = u32::from(CF_UNICODETEXT.0);
    // SAFETY: each call needs only that this thread has the clipboard open,
    // which `open` saw to. The block is the clipboard's: it is locked for the
    // copy and unlocked again, never freed, and its size bounds the slice.
    unsafe {
        if IsClipboardFormatAvailable(format).is_err() {
            return Err(NO_TEXT.to_owned());
        }
        let handle = GetClipboardData(format)
            .map_err(|_| "the clipboard's text could not be read".to_owned())?;
        let block = HGLOBAL(handle.0);
        let size = GlobalSize(block);
        let pointer = if size >= 2 {
            GlobalLock(block)
        } else {
            std::ptr::null_mut()
        };
        if pointer.is_null() {
            return Err("the clipboard's text could not be read".to_owned());
        }
        let (text, truncated) = cut_text(std::slice::from_raw_parts(
            pointer.cast::<u16>(),
            (size / 2) as usize,
        ));
        unlock(block)
            .map_err(|err| format!("the clipboard's text could not be released: {err}"))?;
        Ok(if truncated {
            format!(
                "{text}\n[... truncated: the clipboard text is longer than {GET_MAX_CHARS} \
                 characters — only the first {GET_MAX_CHARS} are shown]"
            )
        } else {
            text
        })
    }
}

/// Puts `text` on the clipboard as CF_UNICODETEXT, replacing what it held.
/// Empty text empties it. More than [`SET_MAX_UNITS`] code units is refused,
/// not cut: half of what was meant to be pasted is worse than none.
pub fn set(text: &str) -> Result<String, String> {
    if text.encode_utf16().count() > SET_MAX_UNITS {
        return Err(format!(
            "refused: that text is longer than {SET_MAX_UNITS} UTF-16 code units (1 MiB) — \
             copy it in parts"
        ));
    }
    // The clipboard's text ends at its first NUL: text with one in it would
    // be pasted cut short, and the outcome would count every character.
    if text.contains('\0') {
        return Err(
            "refused: that text has a NUL character in it, which the clipboard cannot hold — it \
             would be cut short there"
                .to_owned(),
        );
    }
    let characters = text.chars().count();
    let units: Vec<u16> = text.encode_utf16().collect();
    // The block is made before the clipboard is opened, so other programs
    // wait only for the copy itself. Empty text puts nothing on it: the
    // emptied clipboard stays empty.
    let block = if characters == 0 {
        None
    } else {
        Some(allocate(&units)?)
    };
    // The clipboard being another program's for a moment is the common
    // failure here: then the block is nobody's yet, and is given back (a
    // review finding, 2026-12-20: it used to be left allocated, up to
    // 1 MiB a call).
    let _open = match open() {
        Ok(open) => open,
        Err(err) => {
            if let Some(block) = block {
                release(block);
            }
            return Err(err);
        }
    };
    // SAFETY: the clipboard is open for this thread (`open`).
    if let Err(err) = unsafe { EmptyClipboard() } {
        if let Some(block) = block {
            release(block);
        }
        return Err(format!(
            "the clipboard could not be emptied: {}",
            super::plain_text(&err.message(), 160)
        ));
    }
    if let Some(block) = block {
        // SAFETY: the clipboard is open for this thread (`open`). The block
        // was filled and unlocked by `allocate`; once SetClipboardData takes
        // it the system owns it.
        let taken = unsafe { SetClipboardData(u32::from(CF_UNICODETEXT.0), Some(HANDLE(block.0))) };
        if taken.is_err() {
            release(block);
            return Err(
                "the text could not be put on the clipboard, which is empty now".to_owned(),
            );
        }
    }
    Ok(if characters == 0 {
        "copied 0 characters to the clipboard — it is empty now".to_owned()
    } else {
        format!("copied {characters} character(s) to the clipboard")
    })
}

/// Frees a block the system did not take.
fn release(block: HGLOBAL) {
    // SAFETY: the block is the caller's, unlocked. The crate reports the NULL
    // handle a successful free returns as an error, so there is nothing here
    // to check.
    unsafe {
        let _ = GlobalFree(Some(block));
    }
}

/// The text of one CF_UNICODETEXT block, and whether it was cut to the cap.
/// `units` is the whole block; the text ends at its first NUL. Every
/// character is at most two code units, so no more than two units per
/// character are ever looked at.
fn cut_text(units: &[u16]) -> (String, bool) {
    let scan = units.len().min(2 * GET_MAX_CHARS + 1);
    let end = units[..scan]
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(scan);
    let taken = end.min(2 * GET_MAX_CHARS);
    let decoded = String::from_utf16_lossy(&units[..taken]);
    let characters = decoded.chars().count();
    let text = decoded.chars().take(GET_MAX_CHARS).collect();
    // Units were passed over, or the ones decoded held more than the cap.
    (text, end > 2 * GET_MAX_CHARS || characters > GET_MAX_CHARS)
}

/// A global block holding `units` and a terminating NUL, unlocked.
fn allocate(units: &[u16]) -> Result<HGLOBAL, String> {
    let bytes = (units.len() + 1) * 2;
    // SAFETY: plain memory calls on a block this function made. The write
    // stays inside the `bytes` asked for, and the block is freed whenever it
    // is not returned.
    unsafe {
        let block = GlobalAlloc(GMEM_MOVEABLE, bytes)
            .map_err(|err| format!("could not make room for {bytes} bytes: {err}"))?;
        let pointer = GlobalLock(block);
        if !pointer.is_null() {
            std::ptr::copy_nonoverlapping(units.as_ptr(), pointer.cast::<u16>(), units.len());
            *pointer.cast::<u16>().add(units.len()) = 0;
        }
        if pointer.is_null() || unlock(block).is_err() {
            release(block);
            return Err("could not fill the clipboard's memory".to_owned());
        }
        Ok(block)
    }
}

/// Unlocks a block locked once. The last unlock returns FALSE with no error;
/// the crate hands that on as an error whose code is a success code.
fn unlock(block: HGLOBAL) -> Result<(), String> {
    // SAFETY: the caller holds the block locked exactly once.
    match unsafe { GlobalUnlock(block) } {
        Ok(()) => Ok(()),
        Err(err) if err.code().is_ok() => Ok(()),
        Err(err) => Err(err.to_string()),
    }
}

/// The clipboard, opened: closed again when this goes out of scope, however
/// the scope ends.
struct ClipboardOpen;

impl Drop for ClipboardOpen {
    fn drop(&mut self) {
        // SAFETY: `open` hands this out only after OpenClipboard succeeded
        // for this thread, and the clipboard is closed nowhere else.
        unsafe {
            let _ = CloseClipboard();
        }
    }
}

fn open() -> Result<ClipboardOpen, String> {
    let waited = OPEN_TRIES.saturating_sub(1) * OPEN_WAIT.as_millis() as u32;
    for attempt in 0..OPEN_TRIES {
        if attempt > 0 {
            sleep(OPEN_WAIT);
        }
        // SAFETY: no window is passed, so nothing is painted and no handle
        // is kept; the call only says whether the clipboard could be opened.
        if unsafe { OpenClipboard(None) }.is_ok() {
            return Ok(ClipboardOpen);
        }
    }
    Err(format!(
        "the clipboard is in use by another program (tried for {waited} ms)"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn units(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }

    #[test]
    fn text_with_a_nul_in_it_is_refused_before_the_clipboard_is_opened() {
        // Refused by what the text is: the answer comes before any call to
        // the clipboard, so this is a unit test.
        let refused = set("before\u{0}after").unwrap_err();
        assert!(refused.starts_with("refused:"), "{refused}");
        assert!(refused.contains("NUL"), "{refused}");
        assert!(!refused.contains("before"), "the text itself is not in it");
    }

    #[test]
    fn a_short_text_comes_back_whole_and_uncut() {
        let (text, truncated) = cut_text(&units("hello\r\nworld"));
        assert_eq!(text, "hello\r\nworld");
        assert!(!truncated);
        // No terminator at all is still the whole text.
        let (text, truncated) = cut_text(&"ab".encode_utf16().collect::<Vec<u16>>());
        assert_eq!((text.as_str(), truncated), ("ab", false));
        assert_eq!(cut_text(&[0]), (String::new(), false));
    }

    #[test]
    fn a_long_text_is_cut_at_the_cap_and_says_so() {
        let long = "x".repeat(GET_MAX_CHARS * 3);
        let (text, truncated) = cut_text(&units(&long));
        assert_eq!(text.chars().count(), GET_MAX_CHARS);
        assert!(truncated);
        // Exactly the cap is not a cut.
        let edge = "x".repeat(GET_MAX_CHARS);
        assert_eq!(cut_text(&units(&edge)), (edge.clone(), false));
        let (text, truncated) = cut_text(&units(&format!("{edge}y")));
        assert_eq!(text, edge);
        assert!(truncated);
    }

    #[test]
    fn the_cap_counts_characters_not_code_units() {
        // One emoji is two UTF-16 units; none is split at the cap.
        let emoji: Vec<u16> = "😀".encode_utf16().collect();
        let mut long: Vec<u16> = Vec::new();
        for _ in 0..(GET_MAX_CHARS + 5) {
            long.extend_from_slice(&emoji);
        }
        long.push(0);
        let (text, truncated) = cut_text(&long);
        assert_eq!(text.chars().count(), GET_MAX_CHARS);
        assert!(text.chars().all(|c| c == '😀'));
        assert!(truncated);
    }

    /// Gives back what was on the clipboard before, even when an assertion
    /// fails: the person's own text must not stay replaced.
    struct Restore(Option<String>);

    impl Drop for Restore {
        fn drop(&mut self) {
            if let Some(text) = &self.0 {
                match set(text) {
                    Ok(outcome) => eprintln!("clipboard restored: {outcome}"),
                    Err(err) => eprintln!("THE CLIPBOARD WAS NOT RESTORED: {err}"),
                }
            }
        }
    }

    /// Whether nothing at all is on the clipboard.
    fn clipboard_is_empty() -> bool {
        use windows::Win32::System::DataExchange::CountClipboardFormats;
        let Ok(_open) = open() else {
            return false;
        };
        // SAFETY: needs only that this thread has the clipboard open.
        let formats = unsafe { CountClipboardFormats() };
        formats == 0
    }

    /// The helper's mark: that process has a window station — and so a
    /// clipboard — of its own.
    const PRIVATE_HOST: &str = "DEEPZAK_PRIVATE_CLIPBOARD_HOST";
    const THIS_TEST: &str =
        "agent::clipboard::tests::a_written_text_reads_back_and_the_old_one_is_restored";

    /// WinUser.h, for a window station of the helper's own: the clipboard may
    /// be opened (`WINSTA_ACCESSCLIPBOARD`), and global atoms looked up
    /// (`WINSTA_ACCESSGLOBALATOMS`), as a clipboard format's name is.
    const WINSTA_CLIPBOARD_ACCESS: u32 = 0x0004 | 0x0002;

    /// A window station of this process's own, which makes its clipboard
    /// nobody's: what is written there replaces nothing of the person's.
    fn own_window_station() -> Result<(), String> {
        use windows::Win32::System::StationsAndDesktops::{
            CreateWindowStationW, SetProcessWindowStation,
        };
        // SAFETY: no preconditions: an unnamed window station with no
        // security attributes is this process's own, private to it.
        let station = unsafe {
            CreateWindowStationW(
                windows::core::PCWSTR::null(),
                0,
                WINSTA_CLIPBOARD_ACCESS,
                None,
            )
        }
        .map_err(|err| {
            format!(
                "a window station of the helper's own could not be made: {}",
                super::super::plain_text(&err.message(), 160)
            )
        })?;
        // SAFETY: the station was made above and belongs to this process.
        unsafe { SetProcessWindowStation(station) }.map_err(|err| {
            format!(
                "the helper could not move to its own window station: {}",
                super::super::plain_text(&err.message(), 160)
            )
        })
    }

    /// This test again, in a process with a clipboard of its own. Its
    /// output is lengths only, like this test's.
    fn run_in_private_host() {
        let mut child =
            std::process::Command::new(std::env::current_exe().expect("this test program"))
                .args([
                    THIS_TEST,
                    "--exact",
                    "--ignored",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .env(PRIVATE_HOST, "1")
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .expect("the helper starts");
        // Bounded: a helper that does not answer is ended (it is this
        // test's own process), so the run does not hang.
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if std::time::Instant::now() < deadline => {
                    sleep(Duration::from_millis(50))
                }
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    panic!("the helper did not answer within 60 s");
                }
                Err(err) => panic!("the helper could not be asked for its status: {err}"),
            }
        };
        let mut output = String::new();
        if let Some(mut stream) = child.stdout.take() {
            use std::io::Read;
            let _ = stream.read_to_string(&mut output);
        }
        if let Some(mut stream) = child.stderr.take() {
            use std::io::Read;
            let _ = stream.read_to_string(&mut output);
        }
        assert!(
            status.success(),
            "the helper on its own clipboard did not pass:\n{output}"
        );
        eprintln!("{output}");
    }

    /// The steps themselves, on whichever clipboard this process has:
    /// write, read back, and see `previous` put back when there was one.
    fn write_and_read_back(previous: Option<String>) {
        let _restore = Restore(previous.clone());
        if previous
            .as_ref()
            .is_some_and(|text| text.chars().count() >= GET_MAX_CHARS)
        {
            eprintln!(
                "note: the previous text was at or past the cap, so the restore keeps only its first part"
            );
        }
        eprintln!(
            "before: {} characters",
            previous.as_ref().map_or(0, |text| text.chars().count())
        );

        let written = "deeparzak test 123";
        assert_eq!(
            set(written).unwrap(),
            format!(
                "copied {} character(s) to the clipboard",
                written.chars().count()
            )
        );
        let read = get().expect("the text just written reads back");
        assert!(
            read == written,
            "lengths {} and {}",
            read.chars().count(),
            written.chars().count()
        );

        set("").unwrap();
        assert_eq!(get(), Err(NO_TEXT.to_owned()));
    }

    // live: writes a text, reads it back and empties the clipboard again.
    // On the person's clipboard when it holds text or nothing (the text is
    // put back); when it holds something that could not be put back — a
    // picture, files — the same steps run in a helper process with a window
    // station, and so a clipboard, of its own, and the person's is not
    // touched. Only lengths are ever printed.
    #[test]
    #[ignore]
    fn a_written_text_reads_back_and_the_old_one_is_restored() {
        if std::env::var_os(PRIVATE_HOST).is_some() {
            own_window_station().expect("the helper's own window station");
            // Seen before anything is written that this is nobody's
            // clipboard: a helper that is still on the person's stops here.
            assert!(
                get().is_err() && clipboard_is_empty(),
                "the helper is not on a clipboard of its own"
            );
            write_and_read_back(None);
            return;
        }
        match get() {
            Ok(text) => write_and_read_back(Some(text)),
            Err(_) if clipboard_is_empty() => write_and_read_back(None),
            Err(reason) => {
                eprintln!(
                    "the clipboard holds something this test could not put back ({reason}): the \
                     same steps run in a helper, on a clipboard of its own"
                );
                run_in_private_host();
            }
        }
    }

    // live: a text past the cap is refused before the clipboard is touched,
    // so nothing has to be restored.
    #[test]
    #[ignore]
    fn an_oversized_text_is_refused_without_touching_the_clipboard() {
        let before = get().map(|text| text.chars().count());
        let too_long = "y".repeat(SET_MAX_UNITS + 1);
        let refused = set(&too_long).unwrap_err();
        assert!(refused.contains("refused"), "{refused}");
        assert_eq!(get().map(|text| text.chars().count()), before, "unchanged");
    }
}
