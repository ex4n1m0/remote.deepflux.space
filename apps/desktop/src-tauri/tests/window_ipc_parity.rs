//! Window ↔ Rust IPC parity (ADR-020). The remote-control engine's deletion
//! took its commands out of Rust while the window kept wrapping them, so for
//! a while the real app called commands that could only answer "not found"
//! — invisible to the window's own tests, which mock the bridge. This walks
//! the window's source and the ONE place Rust registers commands
//! (`invoke_handler(tauri::generate_handler![...])` in `src/lib.rs`) and
//! holds the two to each other, both ways:
//!
//! * every command the window invokes is registered — a call can never be
//!   dead on arrival;
//! * every registered command is invoked by the window — nothing is
//!   registered that nobody can reach (an allow-list names the exceptions,
//!   each with its reason).
//!
//! Std-only source walk (the agent_room_isolation.rs mechanics); the window
//! path is anchored at `CARGO_MANIFEST_DIR` (= apps/desktop/src-tauri), so
//! the window is `../src`.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

/// Registered commands the window does not invoke — `(command, why)`.
/// Empty today: the window reaches every command Rust registers.
const NOT_INVOKED_BY_DESIGN: &[(&str, &str)] = &[];

/// A floor on both sides, so a walk that silently finds nothing cannot pass.
const MINIMUM_COMMANDS: usize = 20;

const HANDLER_OPEN: &str = "invoke_handler(tauri::generate_handler![";

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

/// The commands Rust registers, read out of the handler block. Line
/// comments are dropped first (they carry commas of their own); an entry the
/// walker cannot read as a plain command name is a failure of this test, not
/// a skip.
fn registered_commands() -> BTreeSet<String> {
    let lib_path = manifest_dir().join("src").join("lib.rs");
    let lib = std::fs::read_to_string(&lib_path)
        .unwrap_or_else(|e| panic!("{}: {e}", lib_path.display()));
    let start = lib.find(HANDLER_OPEN).unwrap_or_else(|| {
        panic!(
            "{} no longer registers its commands with {HANDLER_OPEN}...])",
            lib_path.display()
        )
    });
    let rest = &lib[start + HANDLER_OPEN.len()..];
    let end = rest.find("])").unwrap_or_else(|| {
        panic!(
            "the generate_handler! block in {} does not close",
            lib_path.display()
        )
    });
    let mut names = BTreeSet::new();
    for line in rest[..end].lines() {
        let line = line.split("//").next().unwrap_or("").trim();
        for item in line.split(',') {
            let item = item.trim();
            if item.is_empty() {
                continue;
            }
            let name = item.rsplit("::").next().unwrap_or(item);
            assert!(
                name.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_'),
                "cannot read a command name out of the handler block: {item:?}"
            );
            assert!(names.insert(name.to_owned()), "{name} is registered twice");
        }
    }
    names
}

/// Every `.ts`/`.tsx` file of the window that is not a test (std-only walk).
fn window_source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            if path.file_name().and_then(|n| n.to_str()) == Some("tests") {
                continue;
            }
            window_source_files(&path, out);
        } else if matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("ts") | Some("tsx")
        ) {
            let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if !name.ends_with(".test.ts") && !name.ends_with(".test.tsx") {
                out.push(path);
            }
        }
    }
}

/// Every `invoke("<command>"` the window's own source makes, with its file.
/// An `invoke(` that does not name its command in a string literal fails
/// the walk: a computed command name could not be checked.
fn window_invokes() -> BTreeSet<(PathBuf, String)> {
    let src = manifest_dir().join("..").join("src");
    let mut files = Vec::new();
    window_source_files(&src, &mut files);
    assert!(
        !files.is_empty(),
        "the window's sources are not where this test looks ({})",
        src.display()
    );
    let mut invokes = BTreeSet::new();
    for path in &files {
        let text =
            std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let bytes = text.as_bytes();
        let mut from = 0;
        while let Some(pos) = text[from..].find("invoke(") {
            let found = from + pos;
            let open = found + "invoke(".len();
            let mut at = open;
            while at < bytes.len() && bytes[at].is_ascii_whitespace() {
                at += 1;
            }
            assert!(
                at < bytes.len() && bytes[at] == b'"',
                "{}: `invoke(` at byte {found} does not name its command in a string literal",
                path.display()
            );
            let close = text[at + 1..].find('"').unwrap_or_else(|| {
                panic!("{}: unterminated command name at byte {at}", path.display())
            });
            invokes.insert((path.clone(), text[at + 1..at + 1 + close].to_owned()));
            from = at + 1 + close;
        }
    }
    invokes
}

#[test]
fn every_command_the_window_invokes_is_registered() {
    let registered = registered_commands();
    let invokes = window_invokes();
    assert!(
        registered.len() >= MINIMUM_COMMANDS,
        "only {} commands registered — did the walk lose the handler block?",
        registered.len()
    );
    assert!(
        invokes.len() >= MINIMUM_COMMANDS,
        "only {} invokes found in the window — did the walk lose its sources?",
        invokes.len()
    );
    let dead: Vec<String> = invokes
        .iter()
        .filter(|(_, command)| !registered.contains(command))
        .map(|(path, command)| format!("{}: {command}", path.display()))
        .collect();
    assert!(
        dead.is_empty(),
        "the window invokes commands Rust does not register — every one of these calls can \
         only fail at runtime:\n{}",
        dead.join("\n")
    );
}

#[test]
fn every_registered_command_is_reached_from_the_window() {
    let registered = registered_commands();
    let invoked: BTreeSet<String> = window_invokes()
        .into_iter()
        .map(|(_, command)| command)
        .collect();
    let by_design: BTreeSet<&str> = NOT_INVOKED_BY_DESIGN
        .iter()
        .map(|(command, _)| *command)
        .collect();
    let stale: Vec<&str> = by_design
        .iter()
        .copied()
        .filter(|command| !registered.contains(*command))
        .collect();
    assert!(
        stale.is_empty(),
        "NOT_INVOKED_BY_DESIGN names commands that are not registered any more: {stale:?}"
    );
    let unreachable: Vec<String> = registered
        .iter()
        .filter(|command| !invoked.contains(*command) && !by_design.contains(command.as_str()))
        .cloned()
        .collect();
    assert!(
        unreachable.is_empty(),
        "Rust registers commands the window never invokes — register them for a reason and \
         name it in NOT_INVOKED_BY_DESIGN, or remove them:\n{}",
        unreachable.join(", ")
    );
}
