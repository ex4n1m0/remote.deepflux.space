//! Small files in the account's chat (the owner, 2026-12-22: "we can just
//! bring the small file sharing and emojis"). A file rides ONE ordinary
//! sealed chat line as a text convention — Only Humans' own shapes
//! (`{"ohfile":{d,n,m,s},"t":caption}` for a file and
//! `{"ohimg":{d,w,h,m},"t":caption}` for a picture) — so the protocol
//! crate is untouched and the humans-only wall stands (ADR-013 D4): a file
//! a PERSON shares is a person's line, and no agent tool can reach the
//! room (`tests/agent_room_isolation.rs`). The wire shapes, the reading of
//! a picked file and the shrinking of a picture are the window's
//! (`apps/desktop/src/components/chatShare.ts`); this module is Rust's two
//! parts — the size guard before a line is sealed, and saving a line that
//! arrived.
//!
//! # The line
//!
//! Across the internet a chat line rides the account server's sealed
//! mailbox, which takes at most 65,536 characters per item
//! (`apps/tracker/lib/hub-schemas.ts`, `env_json`). The core pads every
//! line to the next 16 KiB step before sealing it (`onlyhumans_core::crypto`,
//! `pad`), so a body of about 41 KB — Only Humans' 30 KB file — pads to
//! 49,152 bytes, and its base64 ciphertext alone is 65,560 characters:
//! over the line. The largest body that fits is 32,764 bytes (with its
//! four-byte length it fills one 32 KiB step exactly); a file of
//! 24,000 bytes, with its base64 and its JSON wrapper, stays under it with
//! room for a long name. (The Only Humans website reaches 30 KB by padding
//! exactly; the Rust core does not. Reaching it here would be one small
//! change in the pinned crate, which this does not make.)
//!
//! # Why the guard is not optional
//!
//! When the hub refuses a mailbox push, the core puts the envelopes back in
//! the outbox and tries again every tick, for good. A line too large for
//! the mailbox would be retried forever, and the lines batched with it
//! would wait behind it. So a line is refused here, before anything is
//! sealed ([`body_fits`], asked by `rooms_send`).
//!
//! # Saving
//!
//! The window hands back the base64 a line carried and a name; the file is
//! written to the Downloads folder of the Windows account this process
//! runs as (started with another account's administrator credentials, that
//! is the administrator's — the pane shows the whole path it was saved
//! to), never over an existing file, and nothing is ever opened by it —
//! whatever this app opens runs with its rights, administrator where it is
//! an administrator (ADR-025, "Opening with the app's rights"). The name
//! is treated as text a stranger chose: one path segment, no character
//! that draws nothing or turns the text after it, no character Windows
//! refuses in a name (dropped, so the rest of the name — its ending above
//! all — stays), at most 80 units, and a name Windows keeps for a device
//! becomes `shared file`, under the ending it had.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD as BASE64;

use crate::commander::local::check_name;

/// The most the account server's mailbox takes for one sealed envelope, in
/// characters. The hub's own rule is 65,536 (`HUB_INBOX_ENV_JSON_MAX`);
/// Only Humans' portal keeps 65,500 (`mailFits`) and so does this.
const MAIL_ENV_MAX_CHARS: usize = 65_500;

/// What an envelope says around its ciphertext: the room's id, the sender,
/// a sequence number, the nonce and the field names. A test holds the
/// real figure under this.
const ENVELOPE_OVERHEAD: usize = 256;

/// The tag every sealed frame carries (XChaCha20-Poly1305).
const TAG: usize = 16;

/// The core's padding steps: a frame is `[len:4][body][zeros]` grown to
/// the first of these that holds it, and to a multiple of 16 KiB above the
/// last (`onlyhumans_core::crypto::pad`).
const PAD_BUCKETS: [usize; 8] = [128, 256, 512, 1024, 2048, 4096, 8192, 16384];

/// The largest chat line — in bytes of UTF-8 — whose sealed envelope still
/// fits the account server's mailbox. `body_fits` holds it true and the
/// next size false.
pub const ROOM_BODY_MAX_BYTES: usize = 32_764;

/// The most base64 the window may hand back for one file: the wire
/// convention's own bound on `d` (Only Humans' parser takes 48,000
/// characters, which is 36,000 bytes).
const DATA_MAX_CHARS: usize = 48_000;

/// The name a file gets when the one it arrived with cannot be a name.
const FALLBACK_NAME: &str = "shared file";

/// How long a shared file's name may be, in UTF-16 units (Only Humans'
/// `safeFileName`).
const NAME_MAX_UNITS: usize = 80;

/// The most ` (n)` suffixes one save looks past before it says so.
const FREE_NAME_TRIES: u32 = 1000;

/// The length a chat line is padded to before it is sealed — the core's
/// own arithmetic (`onlyhumans_core::crypto::pad`), here so a line can be
/// judged before anything is made of it.
fn padded_len(body: usize) -> usize {
    let real = 4 + body;
    PAD_BUCKETS
        .iter()
        .copied()
        .find(|&bucket| bucket >= real)
        .unwrap_or_else(|| real.div_ceil(16384) * 16384)
}

/// The characters of a sealed chat envelope around a body of `body` bytes:
/// its base64 ciphertext and the most the rest of the envelope can say.
fn envelope_chars(body: usize) -> usize {
    let ciphertext = padded_len(body) + TAG;
    4 * ciphertext.div_ceil(3) + ENVELOPE_OVERHEAD
}

/// Whether a chat line of `body` bytes can travel the account server's
/// mailbox — the one path every line must be able to take, since a machine
/// that cannot be reached directly gets its lines that way.
pub fn body_fits(body: usize) -> bool {
    envelope_chars(body) <= MAIL_ENV_MAX_CHARS
}

/// The sentence a line over the limit is refused with (shown to the person).
pub const TOO_LARGE: &str = "That message is too large for the chat";

/// The Downloads folder of the account this process runs as — the same
/// rule every other folder of this app follows (`KF_FLAG_DEFAULT`, no
/// token). `None` when Windows has no such folder or cannot reach it.
fn downloads_dir() -> Option<PathBuf> {
    use windows::Win32::System::Com::CoTaskMemFree;
    use windows::Win32::UI::Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath};

    // SAFETY: a static folder id, no token, and the path Windows hands out
    // is copied out before it is freed (the agent's own `known_folder`).
    unsafe {
        let path = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0 as *mut core::ffi::c_void));
        text
    }
}

/// A character no saved name keeps: a control character; the zero-width
/// no-break space (U+FEFF), which draws nothing and which the window's
/// `trim` would take off a name's ends where this one leaves it — so the
/// two would show one name and save another; and the ones that draw nothing
/// and turn the text after them — the embeddings and overrides
/// (U+202A–U+202E), the isolates (U+2066–U+2069), the two direction marks
/// (U+200E, U+200F) and the Arabic letter mark (U+061C).
/// "invoice\u{202E}fdp.exe" would read on screen "invoiceexe.pdf"; the
/// window shows a shared name as it will be saved, without them
/// (`safeFileName`), and so it is saved.
fn is_invisible(c: char) -> bool {
    c.is_control()
        || matches!(
            c,
            '\u{FEFF}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}' | '\u{200E}' | '\u{200F}' | '\u{061C}'
        )
}

/// A character Windows refuses in a name — the nine `commander::local`'s
/// `check_name` lists. Dropped here rather than letting the whole name go:
/// the rest of it stays, its ending above all.
fn is_refused(c: char) -> bool {
    matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*' | '/' | '\\')
}

/// Whether `stem` is a device Windows makes of a serial or printer port
/// with a superscript digit (`COM¹`, `LPT²`), which `check_name`'s list
/// does not know. Any ending may follow it, as with the other device names.
fn is_odd_device(stem: &str) -> bool {
    let lower = stem.to_lowercase();
    ["com", "lpt"].iter().any(|kind| {
        lower.strip_prefix(kind).is_some_and(|digit| {
            digit.chars().count() == 1
                && digit
                    .chars()
                    .all(|c| matches!(c, '1'..='9' | '\u{00B9}' | '\u{00B2}' | '\u{00B3}'))
        })
    })
}

/// `base` under the ending `name` had, when it is a simple one (letters or
/// digits, at most twelve): a file the name of which was refused still
/// opens with the right program.
fn with_ending(base: &str, name: &str) -> String {
    let ending = name.rsplit_once('.').map(|(_, ext)| ext).unwrap_or("");
    let simple = !ending.is_empty()
        && ending.len() <= 12
        && ending.chars().all(|c| c.is_ascii_alphanumeric());
    if simple {
        format!("{base}.{ending}")
    } else {
        base.to_owned()
    }
}

/// The name a shared file is saved under: the last path segment of what
/// arrived, no invisible character ([`is_invisible`]) and none Windows
/// refuses ([`is_refused`]), no leading dots and no trailing dot or space,
/// at most [`NAME_MAX_UNITS`] units — and, where Windows still keeps the
/// name for a device (an ASCII one through `check_name`, a superscript one
/// through [`is_odd_device`]), [`FALLBACK_NAME`] under the ending it had.
fn save_name(raw: &str) -> String {
    let last = raw.rsplit(['/', '\\']).next().unwrap_or("");
    let cleaned: String = last
        .chars()
        .filter(|c| !is_invisible(*c) && !is_refused(*c))
        .collect::<String>();
    // Space off the ends first, then the leading dots, then space again:
    // " .hidden" comes out "hidden". The window's `safeFileName` reads a
    // name in this same order, so what a line shows is what is saved.
    let cleaned = cleaned.trim().trim_start_matches('.').trim();
    let cut: String = cleaned
        .chars()
        .scan(0usize, |units, c| {
            *units += c.len_utf16();
            (*units <= NAME_MAX_UNITS).then_some(c)
        })
        .collect();
    // A cut can leave a dot or a space last; Windows takes neither.
    let cut = cut.trim_end_matches(['.', ' ']);
    let stem = cut.split('.').next().unwrap_or("");
    if cut.is_empty() || is_odd_device(stem) || check_name(cut).is_err() {
        return with_ending(FALLBACK_NAME, cut);
    }
    cut.to_owned()
}

/// `name` in `dir`, as a name nothing else there has: itself, else
/// `name (2)`, `name (3)`, … — nothing is ever overwritten.
fn free_name(dir: &Path, name: &str) -> String {
    if !dir.join(name).exists() {
        return name.to_owned();
    }
    let (stem, ext) = match name.rfind('.') {
        Some(at) if at > 0 => (&name[..at], &name[at..]),
        _ => (name, ""),
    };
    (2..=FREE_NAME_TRIES)
        .map(|n| format!("{stem} ({n}){ext}"))
        .find(|candidate| !dir.join(candidate).exists())
        .unwrap_or_else(|| FALLBACK_NAME.to_owned())
}

/// Writes `bytes` to `dir` under a free form of `raw`'s name, and says
/// where. A write that fails leaves no half file behind.
fn save_bytes(dir: &Path, raw: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir)
        .map_err(|why| format!("The Downloads folder could not be reached: {why}"))?;
    let name = save_name(raw);
    let free = free_name(dir, &name);
    let path = dir.join(&free);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    let mut file = match options.open(&path) {
        Ok(file) => file,
        Err(why) => return Err(format!("The file could not be written: {why}")),
    };
    if let Err(why) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(format!("The file could not be written: {why}"));
    }
    Ok(path)
}

/// What the window sends to save a file that arrived in the chat: the
/// name the line carried and the base64 it carried (`d`, standard
/// alphabet). Both are read as a stranger chose them.
pub struct SaveRequest {
    pub name: String,
    pub bytes: Vec<u8>,
}

/// Reads what the window hands back for one file. The base64 is strict —
/// the standard alphabet, padded, nothing else — and bounded, so nothing
/// larger than a line could carry is ever written. The name is taken as it
/// came: [`save_bytes`] names the file, once, on the same rule every time.
fn decode_save(name: &str, data: &str) -> Result<SaveRequest, String> {
    if data.is_empty() || data.len() > DATA_MAX_CHARS {
        return Err("That file is not one the chat carried".to_owned());
    }
    let bytes = BASE64
        .decode(data)
        .map_err(|_| "That file did not arrive whole".to_owned())?;
    Ok(SaveRequest {
        name: name.to_owned(),
        bytes,
    })
}

/// Save a file that arrived in the Only Humans Chat (the person's press
/// on its line): `name` and the standard base64 `d` of its line, and the
/// answer is where it was written — the Downloads folder, under a name
/// nothing else there has. Nothing is opened; nothing is overwritten.
/// The write, and its sync, run off the window's thread: a slow or
/// redirected Downloads folder is not the interface's to wait for.
#[tauri::command]
pub async fn rooms_file_save(name: String, data: String) -> Result<String, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let request = decode_save(&name, &data)?;
        let dir = downloads_dir()
            .ok_or_else(|| "Windows did not say where the Downloads folder is".to_owned())?;
        let saved = save_bytes(&dir, &request.name, &request.bytes)?;
        Ok(saved.to_string_lossy().into_owned())
    })
    .await
    .map_err(|_| "The save did not finish".to_owned())?
}

#[cfg(test)]
mod tests {
    use super::*;
    use onlyhumans_core::crypto::{RoomCrypto, kinds};
    use onlyhumans_core::rooms::Envelope;

    /// A folder of this test run's own under the temp folder.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("df-chat-files-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn sealed_env_len(body: usize) -> (usize, usize) {
        let room = RoomCrypto::new_host();
        let sender = "12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS";
        let frame = room.seal(sender, 1, kinds::CHAT, &vec![b'x'; body]);
        let text = serde_json::to_string(&Envelope::Chat {
            frame: frame.clone(),
        })
        .expect("an envelope serializes");
        (text.chars().count(), frame.ct_b64.chars().count())
    }

    #[test]
    fn the_largest_line_that_fits_the_mailbox() {
        assert!(body_fits(0));
        assert!(body_fits(ROOM_BODY_MAX_BYTES));
        assert!(!body_fits(ROOM_BODY_MAX_BYTES + 1));
        // And nothing above it — the steps only grow.
        assert!(!body_fits(ROOM_BODY_MAX_BYTES + 16_384));
    }

    #[test]
    fn the_bound_agrees_with_the_real_sealing() {
        // One padding step at a time: 16,384 bytes of body are 16,388 with
        // their length, so they pad to 32,768; the last body that pads to
        // 32,768 is 32,764, and 32,765 is the first past it.
        assert_eq!(padded_len(0), 128);
        assert_eq!(padded_len(124), 128);
        assert_eq!(padded_len(125), 256);
        assert_eq!(padded_len(16_380), 16_384);
        assert_eq!(padded_len(16_384), 32_768);
        assert_eq!(padded_len(ROOM_BODY_MAX_BYTES), 32_768);
        assert_eq!(padded_len(ROOM_BODY_MAX_BYTES + 1), 49_152);

        // Around the line, size by size, the rule is what the real sealing
        // says — the mailbox's own figure, not the padded overhead.
        for body in ROOM_BODY_MAX_BYTES - 60..=ROOM_BODY_MAX_BYTES + 60 {
            let (real, _) = sealed_env_len(body);
            assert_eq!(
                body_fits(body),
                real <= MAIL_ENV_MAX_CHARS,
                "a body of {body} bytes: the rule and the real envelope disagree"
            );
        }

        // The window's file: 24,000 bytes are 32,000 characters of base64,
        // and its line stays under the bound with room for a long name.
        assert!(24_000_usize.div_ceil(3) * 4 <= ROOM_BODY_MAX_BYTES - 400);

        let (fits, ct) = sealed_env_len(ROOM_BODY_MAX_BYTES);
        assert!(
            fits <= MAIL_ENV_MAX_CHARS,
            "the bound's own line fits: {fits}"
        );
        assert!(
            fits - ct <= ENVELOPE_OVERHEAD,
            "the envelope says {ct} of ciphertext and {} around it — more than ENVELOPE_OVERHEAD",
            fits - ct
        );
        let (over, _) = sealed_env_len(ROOM_BODY_MAX_BYTES + 1);
        assert!(
            over > 65_536,
            "the next size is past the hub's rule: {over}"
        );
    }

    #[test]
    fn a_file_line_with_a_long_name_fits() {
        // The shape the window builds for the largest file it allows, with
        // a name of 80 three-byte characters and a long mime type.
        let data = BASE64.encode(vec![0u8; 24_000]);
        let body = format!(
            "{{\"ohfile\":{{\"d\":\"{data}\",\"n\":\"{}\",\"m\":\"application/vnd.openxmlformats-officedocument.wordprocessingml.document\",\"s\":24000}},\"t\":\"\"}}",
            "名".repeat(80)
        );
        assert!(body.len() <= ROOM_BODY_MAX_BYTES, "{} bytes", body.len());
    }

    #[test]
    fn the_base64_is_strict_and_bounded() {
        assert_eq!(decode_save("a.txt", "aGk=").unwrap().bytes, b"hi");
        for bad in ["", "aGk", "aG k", "aGk=\n", "-_", "aGk==", "a"] {
            assert!(
                decode_save("a.txt", bad).is_err(),
                "{bad:?} must be refused"
            );
        }
        let long = "AAAA".repeat(DATA_MAX_CHARS / 4 + 1);
        assert!(decode_save("a.txt", &long).is_err());
        let most = "AAAA".repeat(DATA_MAX_CHARS / 4);
        assert_eq!(
            decode_save("a.txt", &most).unwrap().bytes.len(),
            DATA_MAX_CHARS / 4 * 3
        );
    }

    #[test]
    fn a_name_is_one_segment_windows_takes() {
        assert_eq!(save_name("report.pdf"), "report.pdf");
        assert_eq!(save_name("..\\..\\x\\report.pdf"), "report.pdf");
        assert_eq!(save_name("a/b/c.txt"), "c.txt");
        assert_eq!(save_name(".hidden"), "hidden");
        assert_eq!(save_name("..."), FALLBACK_NAME);
        assert_eq!(save_name(""), FALLBACK_NAME);
        assert_eq!(save_name("  "), FALLBACK_NAME);
        assert_eq!(save_name("bad\u{7}name.txt"), "badname.txt");
        // A character Windows refuses goes; the rest of the name stays.
        assert_eq!(save_name("rep:ort.pdf"), "report.pdf");
        assert_eq!(save_name("a<b>c|d?e*.pdf"), "abcde.pdf");
        assert_eq!(save_name("9:30 notes.txt"), "930 notes.txt");
        // Neither a dot nor a space last.
        assert_eq!(save_name("trailing."), "trailing");
        assert_eq!(save_name("name.txt. "), "name.txt");
        // …and a dot that a space was hiding.
        assert_eq!(save_name(" .hidden"), "hidden");
        // A name Windows keeps for a device is no name — the file keeps
        // its ending.
        assert_eq!(save_name("NUL.txt"), "shared file.txt");
        assert_eq!(save_name("CON"), FALLBACK_NAME);
        assert_eq!(save_name("lpt1.log"), "shared file.log");
        assert_eq!(save_name("nul.tar.gz"), "shared file.gz");
        // …with a superscript digit too, which Windows treats the same way;
        // a number that is no port is a name.
        assert_eq!(save_name("COM\u{00B9}.txt"), "shared file.txt");
        assert_eq!(save_name("lpt\u{00B2}.log"), "shared file.log");
        assert_eq!(save_name("LPT\u{00B3}"), FALLBACK_NAME);
        assert_eq!(save_name("COM10.txt"), "COM10.txt");
        assert_eq!(save_name("com1x.txt"), "com1x.txt");
        assert_eq!(
            save_name("com\u{00B9}\u{00B2}.txt"),
            "com\u{00B9}\u{00B2}.txt"
        );
        assert_eq!(save_name("comfort.txt"), "comfort.txt");
        let long: String = "名".repeat(100);
        let cut = save_name(&long);
        assert_eq!(cut.encode_utf16().count(), NAME_MAX_UNITS);
        // A cut never splits a character.
        assert!(cut.chars().all(|c| c == '名'));
    }

    #[test]
    fn a_name_is_saved_as_it_reads() {
        // Each of these would read on screen as its ending were another's.
        assert_eq!(save_name("invoice\u{202E}fdp.exe"), "invoicefdp.exe");
        assert_eq!(save_name("invoice\u{202D}fdp.exe"), "invoicefdp.exe");
        assert_eq!(save_name("bill\u{2066}pdf\u{2069}.exe"), "billpdf.exe");
        assert_eq!(save_name("\u{200F}report.pdf"), "report.pdf");
        assert_eq!(save_name("\u{200E}report.pdf"), "report.pdf");
        assert_eq!(save_name("\u{061C}report.pdf"), "report.pdf");
        // A name made of nothing else is no name.
        assert_eq!(save_name("\u{202E}"), FALLBACK_NAME);
        // The zero-width no-break space goes first, everywhere: the window's
        // `trim` would take it off the ends and this one leaves it — so
        // "\u{FEFF}.exe" is "exe" in both, a name with no ending, as saved.
        assert_eq!(save_name("\u{FEFF}.exe"), "exe");
        assert_eq!(save_name("report.pdf\u{FEFF}"), "report.pdf");
        assert_eq!(save_name("a\u{FEFF}b.txt"), "ab.txt");
        assert_eq!(save_name("\u{FEFF}"), FALLBACK_NAME);
        // Letters that look alike are letters: not this function's.
        assert_eq!(save_name("repоrt.pdf"), "repоrt.pdf");
    }

    #[test]
    fn a_file_is_written_once_and_never_over_another() {
        let dir = scratch("save");
        let first = save_bytes(&dir, "note.txt", b"one").expect("written");
        assert_eq!(first, dir.join("note.txt"));
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        let second = save_bytes(&dir, "note.txt", b"two").expect("written");
        assert_eq!(second, dir.join("note (2).txt"));
        let third = save_bytes(&dir, "note.txt", b"three").expect("written");
        assert_eq!(third, dir.join("note (3).txt"));
        // The first is as it was.
        assert_eq!(std::fs::read(&first).unwrap(), b"one");
        // A name without an extension keeps its shape.
        let bare = save_bytes(&dir, "README", b"x").expect("written");
        assert_eq!(bare, dir.join("README"));
        let bare2 = save_bytes(&dir, "README", b"y").expect("written");
        assert_eq!(bare2, dir.join("README (2)"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_folder_that_cannot_be_made_says_so() {
        // The folder is where a FILE already is: nothing can be made there,
        // and the reason is said.
        let dir = scratch("nowrite");
        let _ = std::fs::create_dir_all(&dir);
        let blocker = dir.join("blocked");
        std::fs::write(&blocker, b"").expect("a file where the folder should be");
        let why = save_bytes(&blocker, "note.txt", b"x").expect_err("not written");
        assert!(why.contains("Downloads"), "{why}");
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
        // The other way a write can fail — after the file is made, in the
        // writing or the syncing — has no test: nothing here can make a
        // fresh file refuse a write. That path removes the file it made
        // (`save_bytes`); it is read, not run.
    }
}
