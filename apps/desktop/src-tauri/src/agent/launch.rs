//! Opening things the way the Start menu does (ADR-020 tools): an
//! installed app by its name, a file or folder by its path, a link — each
//! with whatever Windows opens it with. No Win-key fakes, no keystroke
//! scripts.
//!
//! Two sources stand behind a name: the Start menu's shortcuts (`.lnk`
//! files) and `shell:AppsFolder` — the installed Store apps, which have no
//! shortcut (Windows 11's Notepad and Calculator among them). A shortcut
//! is never parsed, and nothing but a matched name's shortcut, its
//! apps-folder item, the path or the URL goes through ShellExecuteW.
//!
//! Reviewed unsafe: every shell / COM call is checked; a folder that
//! cannot be read is skipped, so a search never fails whole. Names and
//! paths are this program's own text or other programs' — the latter are
//! `winctl::clean_text`ed before the model sees them.

use std::cmp::Reverse;
use std::path::{Path, PathBuf};

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    BHID_EnumItems, FOLDERID_AppsFolder, FOLDERID_CommonPrograms, FOLDERID_Programs,
    IEnumShellItems, IShellItem, KF_FLAG_DEFAULT, SHGetKnownFolderItem, SHGetKnownFolderPath,
    SIGDN, SIGDN_NORMALDISPLAY, SIGDN_PARENTRELATIVEPARSING, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{GUID, PCWSTR};

use super::{uia, winctl::clean_text};

/// A target (a name, a path, a URL) at most this long.
const TARGET_MAX: usize = 500;
/// Entries one shortcut search looks at at most, in EACH Start menu (the
/// user's and the common one).
const SHORTCUT_VISITS: usize = 3000;
/// Folder levels one shortcut search descends at most.
const SHORTCUT_DEPTH: usize = 8;
/// Apps one look at `shell:AppsFolder` reads at most.
const APPS_MAX: usize = 2000;
/// Names a "nothing matches" answer offers.
const CLOSEST: usize = 8;
/// An app's name at most this long (it is another program's text).
const NAME_CAP: usize = 120;
/// How an apps-folder item is addressed: its parsing name under the apps folder.
const APPS_FOLDER: &str = "shell:AppsFolder\\";

/// Open a target with what Windows opens it with: a link (`…://…`), a file
/// or folder that exists (`%VAR%` and a leading `~` expanded), or — anything
/// else — an installed app by its name. The outcome says what was opened,
/// never a command line or a whole URL.
pub fn open(target: &str) -> Result<String, String> {
    let target = target.trim();
    if target.is_empty() {
        return Err("the target is empty".to_owned());
    }
    if target.contains('\0') {
        return Err("the target contains a NUL character".to_owned());
    }
    if target.chars().count() > TARGET_MAX {
        return Err(format!("the target is longer than {TARGET_MAX} characters"));
    }
    uia::ensure_com()?;

    if target.contains("://") {
        shell_open("the link", target)?;
        let host = clean_text(&link_host(target), NAME_CAP);
        return Ok(if host.is_empty() {
            "opened the link".to_owned()
        } else {
            format!("opened the link to {host}")
        });
    }
    let expanded = expand_target(target, |name| std::env::var(name).ok());
    let path = Path::new(&expanded);
    if path.is_absolute() && path.exists() {
        shell_open("the file or folder", &expanded)?;
        let what = if path.is_dir() { "folder" } else { "file" };
        let name = clean_text(&path_label(path), NAME_CAP);
        return Ok(if name.is_empty() {
            format!("opened the {what}")
        } else {
            format!("opened the {what} \"{name}\"")
        });
    }
    // A relative path that is there is not opened: where it leads hangs on
    // this app's working folder, which is not one fixed place (a
    // correctness review finding, 2026-12-20) — so the full path it would
    // have meant is said instead.
    if !path.is_absolute() && is_relative_path(&expanded) && path.exists() {
        return Err(relative_path_refusal(
            &expanded,
            std::env::current_dir().ok().map(|folder| folder.join(path)),
        ));
    }
    open_app(target)
}

/// Whether a target is a path given relatively — a separator in it, or a
/// drive without its root (`C:notes`) — rather than a name.
fn is_relative_path(target: &str) -> bool {
    target.contains(['\\', '/'])
        || target
            .strip_prefix(|c: char| c.is_ascii_alphabetic())
            .is_some_and(|rest| rest.starts_with(':'))
}

/// What is said for a relative path that exists: to give the full path, and
/// the one it would have meant, when the working folder could be read.
fn relative_path_refusal(given: &str, full: Option<PathBuf>) -> String {
    let given = clean_text(given, NAME_CAP);
    let full = full
        .map(|full| clean_text(&full.to_string_lossy(), TARGET_MAX))
        .filter(|full| !full.is_empty());
    match full {
        Some(full) => format!(
            "\"{given}\" is a relative path, and this app's working folder is not a fixed one — \
             give the full path (it may be \"{full}\")"
        ),
        None => format!(
            "\"{given}\" is a relative path, and this app's working folder is not a fixed one — \
             give the full path"
        ),
    }
}

/// `ShellExecuteW("open", …)`: Windows picks the program, as a double-click
/// does. `what` names the thing in a failure's text.
fn shell_open(what: &str, target: &str) -> Result<(), String> {
    if target.contains('\0') {
        return Err("the target contains a NUL character".to_owned());
    }
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (verb, file) = (wide("open"), wide(target));
    // SAFETY: both strings are NUL-terminated and alive for the call; no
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
    // ShellExecuteW answers above 32 on success (the HINSTANCE-as-int
    // legacy contract, not an HRESULT).
    if code.0 as usize > 32 {
        Ok(())
    } else {
        Err(format!(
            "Windows could not open {what} (ShellExecute code {})",
            code.0 as i32
        ))
    }
}

/// The host a link leads to, when it is a web address — all of a link the
/// outcome ever shows. Only `http` and `https` have one to name: another
/// scheme opens its own program, and what follows the first `://` in it is
/// that program's business, not a site that was opened (`mailto:a@b?body=
/// https://x.test` opens the mail program — a final security review note,
/// 2026-12-20).
fn link_host(target: &str) -> String {
    match target.split_once("://") {
        Some((scheme, _))
            if scheme.eq_ignore_ascii_case("http") || scheme.eq_ignore_ascii_case("https") =>
        {
            url_host(target)
        }
        _ => String::new(),
    }
}

/// The host a URL leads to — all of a link the outcome ever shows (a URL
/// can carry a token in its query, or a password in its user info). A
/// backslash ends the address as a slash does: a browser reads it as one,
/// so the host of `https://evil.test\@good.test` is evil.test.
fn url_host(url: &str) -> String {
    let after_scheme = url.split_once("://").map_or("", |(_, rest)| rest);
    let authority = after_scheme
        .split(['/', '\\', '?', '#'])
        .next()
        .unwrap_or("");
    let host = authority.rsplit('@').next().unwrap_or("");
    match host.strip_prefix('[') {
        // An IPv6 literal keeps its brackets around the address only.
        Some(bracketed) => bracketed
            .split_once(']')
            .map_or("", |(host, _)| host)
            .to_owned(),
        None => host.split(':').next().unwrap_or("").to_owned(),
    }
}

/// `%VAR%` and a leading `~` (the user's profile folder) in a target, as
/// Windows expands them; a variable that is not set stays as written.
fn expand_target<F>(target: &str, variable: F) -> String
where
    F: Fn(&str) -> Option<String>,
{
    let mut out = String::new();
    let mut rest = target;
    // `~` means the profile folder only at the very start, before a separator or the end.
    if let Some(tail) = rest
        .strip_prefix('~')
        .filter(|tail| tail.is_empty() || tail.starts_with(['\\', '/']))
    {
        out.push_str(&variable("USERPROFILE").unwrap_or_else(|| "~".to_owned()));
        rest = tail;
    }
    while let Some((head, after)) = rest.split_once('%') {
        out.push_str(head);
        match after.split_once('%') {
            Some((name, tail)) => {
                match variable(name) {
                    Some(value) if !name.is_empty() => out.push_str(&value),
                    _ => {
                        out.push('%');
                        out.push_str(name);
                        out.push('%');
                    }
                }
                rest = tail;
            }
            None => {
                out.push('%');
                out.push_str(after);
                rest = "";
            }
        }
    }
    out.push_str(rest);
    out
}

/// What to call an opened path: its own name (its last part), or the whole
/// of it when it has none (a drive root, a share).
fn path_label(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

/// What a name opens.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Launch {
    /// A Start menu shortcut: its path opens, and Windows resolves it.
    Shortcut(PathBuf),
    /// An app the apps folder lists (a Store app, or a desktop app listed
    /// there): the parsing name Windows gave it, launched under the apps folder.
    StoreApp(String),
}

/// One thing a name can open.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Candidate {
    /// Its name, as the Start menu shows it.
    name: String,
    launch: Launch,
}

/// How well a name fits what was asked for; a better fit is the greater.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Fit {
    None,
    Contains,
    Prefix,
    Exact,
}

/// A name as names are compared: trimmed, lowercase, without a `.exe` or
/// `.lnk` the ask may end with.
fn name_key(name: &str) -> String {
    const EXTENSIONS: [&str; 2] = [".exe", ".lnk"];
    let name = name.trim().to_lowercase();
    match EXTENSIONS
        .iter()
        .find(|extension| name.ends_with(*extension) && name.len() > extension.len())
    {
        // The cut is on a character boundary: the name ends with the ASCII extension.
        Some(extension) => name[..name.len() - extension.len()].trim_end().to_owned(),
        None => name,
    }
}

/// `want` against one name, both taken as app names: case does not count,
/// nor a `.exe` / `.lnk`. Exact first, then a name that starts with the
/// ask, then one that contains it.
fn name_fit(want: &str, candidate: &str) -> Fit {
    let (want, candidate) = (name_key(want), name_key(candidate));
    if want.is_empty() {
        Fit::None
    } else if candidate == want {
        Fit::Exact
    } else if candidate.starts_with(&want) {
        Fit::Prefix
    } else if candidate.contains(&want) {
        Fit::Contains
    } else {
        Fit::None
    }
}

/// How well one candidate fits an ask: the fit, then the shorter name,
/// then the shortcut — greater is better.
type Rank = (Fit, Reverse<usize>, bool);

/// The one candidate `want` names — `None` when none fits. The best fit
/// wins; of equals the shorter name (the nearer to what was asked), then a
/// shortcut before a Store app of the very same name (a shortcut opens the
/// way every Windows opens it), then the first by name.
// Two reference inputs: the answer's lifetime must be said (`want` is not it).
fn choose<'a>(want: &str, candidates: &'a [Candidate]) -> Option<&'a Candidate> {
    let key = |candidate: &Candidate| -> Rank {
        (
            name_fit(want, &candidate.name),
            Reverse(candidate.name.chars().count()),
            matches!(candidate.launch, Launch::Shortcut(_)),
        )
    };
    // The best so far by its place in `candidates` (which come sorted by name).
    let mut best: Option<(usize, Rank)> = None;
    for (index, candidate) in candidates.iter().enumerate() {
        let candidate_key = key(candidate);
        if best.is_none_or(|(_, best_key)| candidate_key > best_key) {
            best = Some((index, candidate_key));
        }
    }
    best.filter(|(_, (fit, _, _))| *fit != Fit::None)
        .map(|(index, _)| &candidates[index])
}

/// How near a name is to an ask: the longest run of characters they share,
/// anywhere, both as app names (lowercase, extensions off).
fn closeness(want: &str, candidate: &str) -> usize {
    let want: Vec<char> = name_key(want).chars().collect();
    let candidate: Vec<char> = name_key(candidate).chars().collect();
    let mut best = 0;
    let mut previous = vec![0usize; candidate.len() + 1];
    for &want_char in &want {
        let mut current = vec![0usize; candidate.len() + 1];
        for (index, &candidate_char) in candidate.iter().enumerate() {
            current[index + 1] = if want_char == candidate_char {
                previous[index] + 1
            } else {
                0
            };
            best = best.max(current[index + 1]);
        }
        previous = current;
    }
    best
}

/// The names nearest to an ask, nearest first, each once, at most
/// [`CLOSEST`] — what the model picks again from.
fn closest(want: &str, candidates: &[Candidate]) -> Vec<String> {
    let mut names: Vec<(usize, String)> = Vec::new();
    for candidate in candidates {
        let name = clean_text(&candidate.name, NAME_CAP);
        if name.is_empty() || names.iter().any(|(_, seen)| *seen == name) {
            continue;
        }
        names.push((closeness(want, &name), name));
    }
    names.sort_by(|a, b| {
        b.0.cmp(&a.0)
            .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
    });
    names
        .into_iter()
        .take(CLOSEST)
        .map(|(_, name)| name)
        .collect()
}

/// Open the installed app `want` names.
fn open_app(want: &str) -> Result<String, String> {
    let mut candidates = shortcuts();
    // A Start menu that cannot be read is skipped; the apps folder's
    // failure is only worth saying when nothing is found.
    let apps_failed = match store_apps() {
        Ok(apps) => {
            candidates.extend(apps);
            None
        }
        Err(err) => Some(err),
    };
    candidates.sort_by_key(|candidate| candidate.name.to_lowercase());
    let Some(found) = choose(want, &candidates) else {
        return Err(no_match(want, &candidates, apps_failed.as_deref()));
    };
    shell_open("the app", &launch_target(found))?;
    Ok(format!(
        "opened the app \"{}\"",
        clean_text(&found.name, NAME_CAP)
    ))
}

/// What of a chosen candidate goes through ShellExecuteW — and nothing
/// else does: the shortcut's own path, or the apps-folder item under the
/// apps folder by its parsing name (once: [`under_apps_folder`]).
fn launch_target(candidate: &Candidate) -> String {
    match &candidate.launch {
        Launch::Shortcut(path) => path.to_string_lossy().into_owned(),
        Launch::StoreApp(parsing) => under_apps_folder(parsing),
    }
}

/// What is said when no installed app is the name: the nearest names, one
/// per line.
fn no_match(want: &str, candidates: &[Candidate], apps_failed: Option<&str>) -> String {
    let want = clean_text(want, NAME_CAP);
    let mut text = format!("no installed app or shortcut is named \"{want}\"");
    if want.contains(['\\', '/']) || want.contains(':') {
        text.push_str(" (and no file or folder is there)");
    }
    text.push_str(" — the closest names are:\n");
    text.push_str(&closest(&want, candidates).join("\n"));
    if let Some(err) = apps_failed {
        text.push_str(&format!("\n(the Store apps could not be listed: {err})"));
    }
    text
}

/// The shortcuts of both Start menus: the user's and the common one.
fn shortcuts() -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    for folder in [&FOLDERID_Programs, &FOLDERID_CommonPrograms] {
        if let Some(path) = known_folder(folder) {
            let mut visits_left = SHORTCUT_VISITS;
            collect_shortcuts(&path, SHORTCUT_DEPTH, &mut visits_left, &mut out);
        }
    }
    out
}

/// A known folder's path; `None` when Windows does not have it.
fn known_folder(folder: &GUID) -> Option<PathBuf> {
    // SAFETY: `folder` is a static folder id, no token is passed, and the
    // path Windows hands out is copied out before it is freed.
    unsafe {
        let path = SHGetKnownFolderPath(folder, KF_FLAG_DEFAULT, None).ok()?;
        let text = path.to_string().ok().map(PathBuf::from);
        CoTaskMemFree(Some(path.0 as *const core::ffi::c_void));
        text
    }
}

/// The `.lnk` files under `dir`, whatever folder they sit in — as
/// candidates named by the file's name without the extension.
fn collect_shortcuts(
    dir: &Path,
    depth_left: usize,
    visits_left: &mut usize,
    out: &mut Vec<Candidate>,
) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return; // not there, or not readable: the other menu still counts
    };
    for entry in entries.flatten() {
        if *visits_left == 0 {
            return;
        }
        *visits_left -= 1;
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        let path = entry.path();
        // A link to a folder is not followed (file_type does not traverse it).
        if kind.is_dir() {
            if depth_left > 1 {
                collect_shortcuts(&path, depth_left - 1, visits_left, out);
            }
        } else if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
            && let Some(name) = path.file_stem().and_then(|stem| stem.to_str())
        {
            out.push(Candidate {
                name: name.to_owned(),
                launch: Launch::Shortcut(path.clone()),
            });
        }
    }
}

/// The apps `shell:AppsFolder` lists — the Store apps, and the desktop apps
/// registered there — each with the name the Start menu shows and the
/// parsing name it is launched by ([`under_apps_folder`]).
fn store_apps() -> Result<Vec<Candidate>, String> {
    // SAFETY: a static folder id, no token, and a type-known interface
    // pointer come out of the call.
    let folder: IShellItem =
        unsafe { SHGetKnownFolderItem(&FOLDERID_AppsFolder, KF_FLAG_DEFAULT, None) }
            .map_err(|err| shell_failed("the apps folder could not be opened", &err))?;
    // SAFETY: `folder` is live; no bind context is needed to enumerate.
    let items: IEnumShellItems = unsafe { folder.BindToHandler(None, &BHID_EnumItems) }
        .map_err(|err| shell_failed("the apps folder could not be listed", &err))?;
    let mut out: Vec<Candidate> = Vec::new();
    while out.len() < APPS_MAX {
        let mut slot: [Option<IShellItem>; 1] = [None];
        let mut fetched: u32 = 0;
        // SAFETY: `slot` and `fetched` are live for the call, of the length passed alongside.
        // The end of the list is a short fetch, not an error.
        let step = unsafe { items.Next(&mut slot, Some(&mut fetched)) };
        let Some(item) = slot[0].take() else {
            break;
        };
        if step.is_err() || fetched == 0 {
            break;
        }
        let (Some(name), Some(parsing)) = (
            shell_name(&item, SIGDN_NORMALDISPLAY),
            shell_name(&item, SIGDN_PARENTRELATIVEPARSING),
        ) else {
            continue;
        };
        out.push(Candidate {
            name,
            launch: Launch::StoreApp(parsing),
        });
    }
    Ok(out)
}

/// A shell item's name as Windows hands it out: copied, then freed where
/// Windows allocated it.
fn shell_name(item: &IShellItem, kind: SIGDN) -> Option<String> {
    // SAFETY: `item` is live; `kind` says which of the item's names is asked for.
    let name = unsafe { item.GetDisplayName(kind) }.ok()?;
    // SAFETY: the pointer is Windows' own NUL-terminated string, read before it is freed.
    let text = unsafe { name.to_string() }.ok();
    // SAFETY: the same pointer, once, as GetDisplayName allocated it for CoTaskMemFree.
    unsafe { CoTaskMemFree(Some(name.0 as *const core::ffi::c_void)) };
    text
}

/// What launches an apps-folder item, given its parsing name. That name is
/// an AppUserModelID for a packaged app — and, for a desktop app the folder
/// lists, can be the executable's path (seen on a real machine: "Jackett").
/// Either is the item's own name under the apps folder. A name that is a
/// full shell path already is taken as it is.
fn under_apps_folder(parsing: &str) -> String {
    let parsing = parsing.trim();
    if parsing.starts_with(APPS_FOLDER) || parsing.starts_with("::") {
        parsing.to_owned()
    } else {
        format!("{APPS_FOLDER}{parsing}")
    }
}

/// A failed shell call as tool text: what was being done, and the code.
fn shell_failed(what: &str, err: &windows::core::Error) -> String {
    format!("{what} (0x{:08X})", err.code().0 as u32)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn shortcut(name: &str) -> Candidate {
        Candidate {
            name: name.to_owned(),
            launch: Launch::Shortcut(PathBuf::from(format!(r"C:\Menu\{name}.lnk"))),
        }
    }

    fn store_app(name: &str, parsing: &str) -> Candidate {
        Candidate {
            name: name.to_owned(),
            launch: Launch::StoreApp(parsing.to_owned()),
        }
    }

    #[test]
    fn launch_target_is_the_shortcuts_path_or_the_item_under_the_apps_folder_once() {
        assert_eq!(launch_target(&shortcut("Paint")), r"C:\Menu\Paint.lnk");
        // The whole point of the apps folder on Windows 11: a Store app that
        // has no shortcut, launched by its parsing name — prefixed ONCE.
        let notepad = store_app("Notepad", "Microsoft.WindowsNotepad_8wekyb3d8bbwe!App");
        assert_eq!(
            launch_target(&notepad),
            "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );
        assert_eq!(
            launch_target(&notepad).matches("shell:AppsFolder").count(),
            1,
            "a second prefix would name an item that does not exist"
        );
        // A desktop app the folder lists by its executable's path: the same rule.
        let jackett = store_app("Jackett", r"C:\ProgramData\Jackett\JackettTray.exe");
        assert_eq!(
            launch_target(&jackett),
            "shell:AppsFolder\\C:\\ProgramData\\Jackett\\JackettTray.exe"
        );
    }

    #[test]
    fn name_fit_is_exact_then_prefix_then_contains_ignoring_case() {
        assert_eq!(name_fit("notepad", "Notepad"), Fit::Exact);
        assert_eq!(name_fit("CALC", "Calculator"), Fit::Prefix);
        assert_eq!(name_fit("calc", "Microsoft Calculator"), Fit::Contains);
        assert_eq!(name_fit("code", "Calculator"), Fit::None);
        assert_eq!(name_fit("", "Calculator"), Fit::None);
        // The other way round is not a fit: a longer ask than the name.
        assert_eq!(name_fit("calculator plus", "Calculator"), Fit::None);
        // An `.exe` / `.lnk` the ask ends with is not part of the name.
        assert_eq!(name_fit("notepad.exe", "Notepad"), Fit::Exact);
        assert_eq!(name_fit("NOTEPAD.EXE", "notepad.lnk"), Fit::Exact);
        assert_eq!(
            name_fit("  VLC media player.exe ", "VLC media player"),
            Fit::Exact
        );
        // A name that is nothing but the extension keeps it.
        assert_eq!(name_fit(".exe", ".exe"), Fit::Exact);
    }

    #[test]
    fn choose_takes_the_best_fit_whatever_source_it_has() {
        // An exact Store app beats a shortcut that merely starts with the ask.
        let candidates = [
            shortcut("Calculator Plus"),
            store_app("Calculator", "calc!App"),
        ];
        assert_eq!(choose("calculator", &candidates), Some(&candidates[1]));
        // Both merely start with "calc": the shorter name is the nearer one.
        assert_eq!(
            choose("calc", &candidates),
            Some(&store_app("Calculator", "calc!App"))
        );
        // An exact shortcut beats a Store app the ask is only contained in.
        let candidates = [
            store_app("Microsoft Calculator", "mcalc!App"),
            shortcut("Calc"),
        ];
        assert_eq!(choose("calc", &candidates), Some(&candidates[1]));
    }

    #[test]
    fn choose_prefers_a_shortcut_before_a_store_app_of_the_same_name() {
        let candidates = [store_app("Notepad", "notepad!App"), shortcut("Notepad")];
        assert_eq!(choose("notepad.exe", &candidates), Some(&candidates[1]));
        // Of two names that fit alike, the shorter one: whichever comes first.
        let candidates = [shortcut("Word"), shortcut("Word Pad")];
        assert_eq!(choose("word", &candidates), Some(&candidates[0]));
        let candidates = [shortcut("Word Pad"), shortcut("Word")];
        assert_eq!(choose("word", &candidates), Some(&candidates[1]));
        // Fit and length equal: the first by name — the caller hands them over sorted.
        let candidates = [shortcut("Word Pro"), shortcut("Word Pad")];
        assert_eq!(choose("word", &candidates), Some(&candidates[0]));
        let candidates = [shortcut("Word Pad"), shortcut("Word Pro")];
        assert_eq!(choose("word", &candidates), Some(&candidates[0]));
        // Nothing fits.
        assert_eq!(choose("zzz", &[shortcut("Word")]), None);
        assert_eq!(choose("word", &[]), None);
    }

    #[test]
    fn expand_target_expands_variables_and_a_leading_tilde() {
        let variables = |name: &str| match name {
            "USERPROFILE" => Some(r"C:\Users\Fam".to_owned()),
            "WINDIR" => Some(r"C:\Windows".to_owned()),
            "lower" => Some("found anyway".to_owned()),
            _ => None,
        };
        assert_eq!(
            expand_target(r"%WINDIR%\notepad.exe", variables),
            r"C:\Windows\notepad.exe"
        );
        assert_eq!(
            expand_target(r"~\Documents\plan.txt", variables),
            r"C:\Users\Fam\Documents\plan.txt"
        );
        assert_eq!(expand_target("~", variables), r"C:\Users\Fam");
        assert_eq!(
            expand_target("~/Documents", variables),
            r"C:\Users\Fam/Documents"
        );
        // A variable that is not set, an empty pair, an unclosed percent: as written.
        assert_eq!(expand_target(r"%NOPE%\x", variables), r"%NOPE%\x");
        assert_eq!(expand_target("a%%b", variables), "a%%b");
        assert_eq!(expand_target("100% sure", variables), "100% sure");
        // A `~` that is not a path's start is part of the name.
        assert_eq!(expand_target("notes~1.txt", variables), "notes~1.txt");
        assert_eq!(expand_target(r"dir\~x", variables), r"dir\~x");
    }

    #[test]
    fn url_host_is_the_host_and_nothing_else() {
        assert_eq!(
            url_host("https://example.com/path?token=secret#top"),
            "example.com"
        );
        assert_eq!(
            url_host("http://user:pw@mail.example.com:8080/"),
            "mail.example.com"
        );
        assert_eq!(url_host("https://[::1]:8443/x"), "::1");
        assert_eq!(url_host("file:///C:/Users/Fam/a.txt"), "");
        assert_eq!(url_host("https://"), "");
        // A backslash ends the address, as it does for a browser.
        assert_eq!(url_host("https://evil.test\\@good.test/"), "evil.test");
    }

    /// A final security review note (2026-12-20): a link of another scheme
    /// named a site after the first `://` in it — a mail link whose body
    /// held a web address read as "opened the link to" that site.
    #[test]
    fn only_a_web_address_has_a_host_to_name() {
        assert_eq!(link_host("https://example.com/path?token=x"), "example.com");
        assert_eq!(link_host("HTTP://example.com"), "example.com");
        assert_eq!(link_host("mailto:a@b.example?body=https://x.test/ok"), "");
        assert_eq!(link_host("ftp://files.example/pub"), "");
        assert_eq!(link_host("shell:AppsFolder\\calc"), "");
    }

    #[test]
    fn a_relative_path_is_named_and_never_opened_from_an_unfixed_folder() {
        assert!(is_relative_path(r"notes\a.txt"));
        assert!(is_relative_path("docs/report.pdf"));
        assert!(is_relative_path(r"\rooted\without\a\drive.txt"));
        assert!(is_relative_path("C:drive-relative.txt"));
        assert!(!is_relative_path("notepad.exe"));
        assert!(!is_relative_path("VLC media player"));
        let said = relative_path_refusal(
            r"notes\a.txt",
            Some(PathBuf::from(r"C:\Users\Fam\Work\notes\a.txt")),
        );
        assert_eq!(
            said,
            "\"notes\\a.txt\" is a relative path, and this app's working folder is not a fixed \
             one — give the full path (it may be \"C:\\Users\\Fam\\Work\\notes\\a.txt\")"
        );
        let said = relative_path_refusal(r"docs\a[1].txt", None);
        assert!(said.ends_with("give the full path"), "{said}");
        assert!(!said.contains('['), "cleaned: {said}");
    }

    #[test]
    fn path_label_is_the_last_part_or_the_whole() {
        assert_eq!(path_label(Path::new(r"C:\Users\Fam\plan.txt")), "plan.txt");
        assert_eq!(
            path_label(Path::new(r"C:\Users\Fam\Documents")),
            "Documents"
        );
        assert_eq!(path_label(Path::new(r"C:\")), "C:\\");
        // A share's root is a root to Windows, as a drive's is: it has no last part.
        assert_eq!(path_label(Path::new(r"\\server\share")), r"\\server\share");
        assert_eq!(
            path_label(Path::new(r"\\server\share\")),
            r"\\server\share\"
        );
        assert_eq!(path_label(Path::new(r"\\server\share\docs")), "docs");
    }

    #[test]
    fn closest_are_the_nearest_names_once_capped_and_cleaned() {
        let candidates = [
            shortcut("Notepad"),
            store_app("Notepad", "notepad!App"),
            shortcut("Notepad++"),
            shortcut("Paint"),
            shortcut("Zebra [Studio]\u{200B}"),
            shortcut("Terminal"),
        ];
        let names = closest("noteapd", &candidates);
        // "Notepad" and "Notepad++" share the longest run with the typo'd ask ("not"/"epad…"), then the rest by name.
        assert_eq!(
            names.len(),
            CLOSEST.min(5),
            "Notepad is one name twice, so five names remain"
        );
        assert!(
            names.iter().take(2).all(|name| name.starts_with("Notepad")),
            "{names:?}"
        );
        assert_eq!(names.iter().filter(|name| *name == "Notepad").count(), 1);
        // Untrusted text is cleaned before the model sees it.
        assert!(names.contains(&"Zebra  Studio".to_owned()), "{names:?}");
    }

    #[test]
    fn closest_are_capped_at_eight() {
        let candidates: Vec<Candidate> = (0..20)
            .map(|index| shortcut(&format!("App {index:02} Thing")))
            .collect();
        assert_eq!(closest("app thing", &candidates).len(), CLOSEST);
    }

    #[test]
    fn no_match_names_the_ask_and_offers_names_one_per_line() {
        let candidates = [shortcut("Notepad"), shortcut("Calculator")];
        let text = no_match("noteapd", &candidates, None);
        assert!(
            text.starts_with("no installed app or shortcut is named \"noteapd\""),
            "{text}"
        );
        assert_eq!(
            text.lines().count(),
            3,
            "one line of text, then one per name: {text}"
        );
        assert_eq!(
            text.lines().nth(1),
            Some("Notepad"),
            "the nearest name comes first: {text}"
        );

        // Brackets in the ask are cleaned to one space each before the model sees it.
        let text = no_match(r"C:\nowhe[re]\x.txt", &candidates, None);
        assert!(
            text.contains("named \"C:\\nowhe re \\x.txt\" (and no file or folder is there)"),
            "{text}"
        );

        let text = no_match(
            "zzz",
            &candidates,
            Some("the apps folder could not be listed (0x80004005)"),
        );
        assert!(text.ends_with(
            "(the Store apps could not be listed: the apps folder could not be listed (0x80004005))"
        ));
    }

    #[test]
    fn a_parsing_name_goes_under_the_apps_folder_unless_it_is_a_shell_path_already() {
        let under = under_apps_folder;
        // A packaged app: its AppUserModelID.
        assert_eq!(
            under("Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );
        // A desktop app the folder lists: the same rule, though its name is a path.
        assert_eq!(
            under(r"C:\ProgramData\Jackett\JackettTray.exe"),
            "shell:AppsFolder\\C:\\ProgramData\\Jackett\\JackettTray.exe"
        );
        // A name that is a full shell path already is taken as it is.
        assert_eq!(
            under("shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"),
            "shell:AppsFolder\\Microsoft.WindowsNotepad_8wekyb3d8bbwe!App"
        );
        assert_eq!(
            under(
                "::{1e87508d-89c2-42f0-8a7e-645a0f50ca58}\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
            ),
            "::{1e87508d-89c2-42f0-8a7e-645a0f50ca58}\\Microsoft.WindowsCalculator_8wekyb3d8bbwe!App"
        );
    }

    #[test]
    fn open_refuses_what_it_must_not_pass_on() {
        assert!(open("").unwrap_err().contains("empty"));
        assert!(open("   ").unwrap_err().contains("empty"));
        assert!(open("notepad\0.exe").unwrap_err().contains("NUL"));
        let long = "a".repeat(TARGET_MAX + 1);
        assert!(open(&long).unwrap_err().contains("500"));
        // At the limit a target is not refused for its length: it is looked
        // for like any name (and a name of 500 a's is installed nowhere).
        let err = open(&"a".repeat(TARGET_MAX)).unwrap_err();
        assert!(
            err.starts_with("no installed app or shortcut is named"),
            "{err}"
        );
        assert!(
            err.lines().count() <= CLOSEST + 2,
            "one line of text and at most the closest names: {err}"
        );
    }

    /// A folder of the test's own under the temp dir, removed when dropped.
    struct Scratch(PathBuf);

    impl Scratch {
        fn new() -> Self {
            let path =
                std::env::temp_dir().join(format!("deeparzak-launch-test-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("a scratch folder in the temp dir");
            Self(path)
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn shortcut_search_descends_takes_only_lnk_and_stops_at_its_budget() {
        let scratch = Scratch::new();
        let (root, nested, deeper) = (
            scratch.0.clone(),
            scratch.0.join("Accessories"),
            scratch.0.join("Accessories\\More"),
        );
        std::fs::create_dir_all(&deeper).unwrap();
        std::fs::write(root.join("readme.txt"), "").unwrap();
        for (dir, name) in [
            (&root, "Paint.lnk"),
            (&root, "LOWER.LNK"),
            (&nested, "Explorer.lnk"),
            (&deeper, "Deep.lnk"),
        ] {
            std::fs::write(dir.join(name), "").unwrap();
        }

        let mut found: Vec<Candidate> = Vec::new();
        let mut visits_left = SHORTCUT_VISITS;
        collect_shortcuts(&root, SHORTCUT_DEPTH, &mut visits_left, &mut found);
        let mut names: Vec<&str> = found
            .iter()
            .map(|candidate| candidate.name.as_str())
            .collect();
        names.sort();
        // Every shortcut is found at any depth, by its name without the extension; nothing else is taken.
        assert_eq!(names, ["Deep", "Explorer", "LOWER", "Paint"]);
        assert!(
            found
                .iter()
                .all(|candidate| matches!(candidate.launch, Launch::Shortcut(_)))
        );
        // The budget bounds the look: two entries in, it stops.
        let mut found: Vec<Candidate> = Vec::new();
        let mut visits_left = 2;
        collect_shortcuts(&root, SHORTCUT_DEPTH, &mut visits_left, &mut found);
        assert!(found.len() <= 2);
        // A depth of one reads the top folder only.
        let mut found: Vec<Candidate> = Vec::new();
        let mut visits_left = SHORTCUT_VISITS;
        collect_shortcuts(&root, 1, &mut visits_left, &mut found);
        assert_eq!(found.len(), 2, "Paint and LOWER are in the top folder");
        // A folder that is not there costs nothing.
        collect_shortcuts(
            &root.join("nope"),
            SHORTCUT_DEPTH,
            &mut visits_left,
            &mut found,
        );
        assert_eq!(found.len(), 2);
    }

    #[test]
    fn both_start_menus_list_shortcuts() {
        // Read-only, like the apps inventory: any Windows install has
        // shortcuts in the common Start menu.
        let found = shortcuts();
        assert!(!found.is_empty(), "the Start menu has shortcuts");
        assert!(found.iter().all(|candidate| matches!(
            &candidate.launch,
            Launch::Shortcut(path) if path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("lnk"))
        )));
        assert!(
            found
                .iter()
                .all(|candidate| !candidate.name.trim().is_empty())
        );
    }

    // live: opens Notepad on the interactive desktop and closes it again.
    #[test]
    #[ignore = "live: opens and closes Notepad on the interactive desktop"]
    fn live_open_notepad_opens_a_window_and_it_closes() {
        use crate::agent::winctl::{self, test_support as support};

        support::refuse_if_open("Notepad");
        let before: Vec<usize> = winctl::list_windows()
            .iter()
            .map(|window| window.handle)
            .collect();
        let outcome = open("notepad.exe").expect("notepad.exe opens");
        assert!(outcome.starts_with("opened the app \""), "{outcome}");
        assert!(
            outcome.to_lowercase().contains("notepad"),
            "the outcome names what was opened: {outcome}"
        );
        // Never a command line: no path separator, no AppUserModelID.
        assert!(
            !outcome.contains('\\') && !outcome.contains('!'),
            "{outcome}"
        );

        let window = support::wait_for_new_window("Notepad", &before, 10).unwrap_or_else(|| {
            panic!("no new window with \"Notepad\" in its title appeared within 10 s ({outcome})")
        });
        let guard = support::OpenedWindow(window.handle);
        assert_eq!(
            winctl::find_by_title("Notepad").map(|found| found.handle),
            Some(window.handle),
            "the by-title lookup must find this test's window, not another one"
        );

        let closed = winctl::close_window("Notepad").expect("the window is listed");
        assert!(closed.starts_with("close requested:"), "{closed}");
        assert!(
            guard.closed(5),
            "Notepad did not close within 5 s — close it by hand"
        );
    }

    // live: reads the installed Store apps through the shell (nothing is changed).
    #[test]
    #[ignore = "live: reads the shell's apps folder of this machine"]
    fn live_apps_folder_lists_the_store_apps() {
        uia::ensure_com().expect("COM on this thread");
        let apps = store_apps().expect("the apps folder lists");
        assert!(
            apps.len() >= 5,
            "a Windows install lists Store apps ({} read)",
            apps.len()
        );
        // Each is launched under the apps folder, by a parsing name that is
        // its own: an AppUserModelID for a packaged app, and — for a desktop
        // app the folder lists — that app's executable path.
        for candidate in &apps {
            let Launch::StoreApp(parsing) = &candidate.launch else {
                panic!(
                    "an apps-folder entry is launched as one: {:?}",
                    candidate.name
                )
            };
            assert!(
                !parsing.trim().is_empty(),
                "every app has the name it is launched by ({:?})",
                candidate.name
            );
            let target = launch_target(candidate);
            assert!(
                (target.starts_with(APPS_FOLDER) && target.len() > APPS_FOLDER.len())
                    || target.starts_with("::"),
                "under the apps folder, by a name, once: {target:?} ({:?})",
                candidate.name
            );
        }
    }
}
