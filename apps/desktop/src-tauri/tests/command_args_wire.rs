//! Command-argument wire shapes — the regression test for the save-key bug
//! found live on 2026-11-25.
//!
//! The frontend (`src/ipc.ts`) passes Tauri command arguments as a typed
//! `args:` object (`{ args: { code, text, agent } }`). Tauri converts only
//! the TOP-LEVEL argument names; the fields of a typed `args:` struct are
//! deserialized by serde under their Rust names, and an unknown key is
//! dropped silently. (The save-key bug of 2026-11-25 was exactly this: a
//! camelCase dialog payload whose keys never reached the Rust struct. The
//! assistant key dialog itself went with ADR-020 — the server holds the one
//! model key now — but the key-agreement guard stays for every typed command.)
//!
//! The contract is checked in ONE direction here: this test READS `ipc.ts`,
//! extracts the keys every `invoke("<cmd>", { args: … })` passes, and
//! requires each typed argument struct to serialize to exactly that key
//! set. A new typed command, or a renamed key on either side, fails here.
//! (An earlier draft asserted a hand-written shape instead and "found" a
//! bug in monitor selection that did not exist: read the caller, do not
//! restate it.)

use std::path::{Path, PathBuf};

use remote_desktop_app_lib::agent::AgentSendArgs;
use remote_desktop_app_lib::commands::ChatSendArgs;
use serde::Serialize;
use serde_json::Value;

/// Every Tauri command that takes a typed `args:` struct. A new one fails
/// the test until it is listed here — the list cannot drift silently.
/// ADR-020: connect/select_monitor/set_quality went with the engine; the
/// window still sends them until its own pass removes the calls, so the
/// scan below skips commands that are no longer on the Rust surface.
const TYPED_ARGUMENT_COMMANDS: [&str; 2] = ["agent_send", "chat_send"];

/// 0.21.0: commands whose arguments are plain named parameters —
/// `invoke("<cmd>", { name })`, or nothing at all — and not a typed `args:`
/// struct. Tauri hands a command its arguments under the names it declares,
/// so a name that differs on either side arrives as nothing (the save-key
/// bug's shape, one level up). `(command, the file it is declared in, the
/// names it takes — beyond the `app` handle Tauri injects)`. A new one
/// fails the tests below until it is listed here. 0.22.0 (the website
/// client): the account's browsers joined — nothing at all, like the Stop.
const NAMED_ARGUMENT_COMMANDS: [(&str, &str, &[&str]); 4] = [
    ("agent_stop", "src/agent/mod.rs", &[]),
    ("agent_remote_stop", "src/commands.rs", &["peer"]),
    ("account_remove_machine", "src/swarm.rs", &["target"]),
    ("account_directory_browsers", "src/commands.rs", &[]),
];

fn manifest_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).to_path_buf()
}

fn desktop_root() -> PathBuf {
    manifest_dir()
        .parent()
        .expect("apps/desktop/src-tauri has a parent")
        .to_path_buf()
}

/// Keys of the object literal that follows `marker` in `text`, up to the
/// first `}`: `{ code, agent }`, `{ monitor_id: monitorId }`, or a
/// parameter type `{ apiKey?: string; baseUrl?: string }`.
fn object_keys_after(marker: &str, text: &str) -> Option<Vec<String>> {
    let at = text.find(marker)?;
    let body = &text[at + marker.len()..];
    let close = body.find('}')?;
    Some(
        body[..close]
            .split([',', ';'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .map(|part| {
                part.split([':', '?'])
                    .next()
                    .unwrap_or(part)
                    .trim()
                    .to_owned()
            })
            .collect(),
    )
}

/// For every `invoke("<cmd>", …)` call in `ipc_ts` that passes a typed
/// argument object: the command and the keys it sends.
fn frontend_args(ipc_ts: &str) -> Vec<(String, Vec<String>)> {
    let mut calls = Vec::new();
    let mut cursor = 0usize;
    while let Some(at) = ipc_ts[cursor..].find("invoke(\"") {
        let start = cursor + at + "invoke(\"".len();
        let Some(len) = ipc_ts[start..].find('"') else {
            break;
        };
        let cmd = ipc_ts[start..start + len].to_owned();
        cursor = start + len;
        let line_end = ipc_ts[cursor..]
            .find('\n')
            .map_or(ipc_ts.len(), |offset| cursor + offset);
        let call = &ipc_ts[cursor..line_end];
        if let Some(keys) = object_keys_after("args: {", call) {
            calls.push((cmd, keys));
        } else if call.contains("{ args }") {
            // `invoke("<cmd>", { args })`, with `args` declared in the
            // enclosing arrow function: `…: (args: { a?: T; b?: U }): …`.
            let Some(declaration) = ipc_ts[..start].rfind("args: {") else {
                continue;
            };
            if let Some(keys) = object_keys_after("args: {", &ipc_ts[declaration..line_end]) {
                calls.push((cmd, keys));
            }
        }
    }
    calls
}

fn to_value<T: Serialize>(args: T) -> Value {
    serde_json::to_value(args).expect("argument struct serializes")
}

/// The keys the window sends a command whose arguments are a plain object
/// — none when it sends nothing at all. `None`: the window does not call
/// the command.
fn plain_keys(ipc_ts: &str, cmd: &str) -> Option<Vec<String>> {
    let marker = format!("invoke(\"{cmd}\"");
    let at = ipc_ts.find(&marker)?;
    let rest = ipc_ts[at + marker.len()..].trim_start();
    if rest.starts_with(')') {
        return Some(Vec::new());
    }
    object_keys_after("{", rest)
}

/// The parameter names a command declares where it is defined, beyond the
/// `app` handle Tauri injects: from `fn <command>(` to the parenthesis that
/// closes its parameters, each one's name.
fn declared_names(source: &str, command: &str) -> Vec<String> {
    let marker = format!("fn {command}(");
    let start = source
        .find(&marker)
        .unwrap_or_else(|| panic!("{command} is not declared where this test looks"));
    let rest = &source[start + marker.len()..];
    let end = rest.find(')').expect("the parameter list closes");
    rest[..end]
        .split(',')
        .map(str::trim)
        .filter(|parameter| !parameter.is_empty())
        .map(|parameter| {
            parameter
                .split(':')
                .next()
                .unwrap_or(parameter)
                .trim()
                .to_owned()
        })
        .filter(|name| name != "app")
        .collect()
}

/// The keys a typed argument puts on the wire (every field set).
fn wire_keys(cmd: &str) -> Vec<String> {
    let value = match cmd {
        "agent_send" => to_value(AgentSendArgs {
            text: String::new(),
        }),
        "chat_send" => to_value(ChatSendArgs {
            code: String::new(),
            text: String::new(),
            agent: false,
        }),
        other => panic!("new typed command argument `{other}` — add it to this test"),
    };
    let mut keys: Vec<String> = value
        .as_object()
        .expect("an argument serializes to an object")
        .keys()
        .cloned()
        .collect();
    keys.sort();
    keys
}

#[test]
fn every_typed_command_argument_is_exactly_what_the_frontend_sends() {
    let ipc_ts = std::fs::read_to_string(desktop_root().join("src").join("ipc.ts"))
        .expect("apps/desktop/src/ipc.ts sits beside the Rust crate");
    let calls = frontend_args(&ipc_ts);
    let seen: Vec<&str> = calls.iter().map(|(cmd, _)| cmd.as_str()).collect();
    for expected in TYPED_ARGUMENT_COMMANDS {
        assert!(
            seen.contains(&expected),
            "the scan of ipc.ts must find the `{expected}` call; it found {seen:?}"
        );
    }
    for (cmd, keys) in &calls {
        // ADR-020: the window's calls for removed engine commands stay in
        // ipc.ts until the window pass; they are not on the Rust surface.
        if !TYPED_ARGUMENT_COMMANDS.contains(&cmd.as_str()) {
            continue;
        }
        let mut frontend = keys.clone();
        frontend.sort();
        assert_eq!(
            frontend,
            wire_keys(cmd),
            "`{cmd}`: ipc.ts and the Rust argument disagree on the keys they exchange"
        );
    }
}

#[test]
fn the_scan_reads_both_call_styles() {
    let ipc_ts = r#"
  agentSend: (text: string): Promise<void> =>
    invoke("agent_send", { args: { text } }),
  chatSend: (code: string, text: string, agent = false): Promise<void> =>
    invoke("chat_send", { args: { code, text, agent } }),
  engineStart: (): Promise<void> => invoke("engine_start"),
  pairingRemove: (code: string): Promise<void> => invoke("pairing_remove", { code }),
"#;
    assert_eq!(
        frontend_args(ipc_ts),
        vec![
            ("agent_send".to_owned(), vec!["text".to_owned()]),
            (
                "chat_send".to_owned(),
                vec!["code".to_owned(), "text".to_owned(), "agent".to_owned()]
            ),
        ]
    );
}

#[test]
fn the_plain_scan_reads_an_object_and_nothing() {
    let ipc_ts = r#"
  agentStop: (): Promise<void> => invoke("agent_stop"),
  agentRemoteStop: (peer: string): Promise<void> =>
    invoke("agent_remote_stop", { peer }),
  accountRemoveMachine: (target: string): Promise<void> => invoke("account_remove_machine", {target}),
  gone: (): Promise<void> => invoke("nothing_here"),
"#;
    assert_eq!(plain_keys(ipc_ts, "agent_stop"), Some(vec![]));
    assert_eq!(
        plain_keys(ipc_ts, "agent_remote_stop"),
        Some(vec!["peer".to_owned()])
    );
    assert_eq!(
        plain_keys(ipc_ts, "account_remove_machine"),
        Some(vec!["target".to_owned()])
    );
    assert_eq!(plain_keys(ipc_ts, "not_called"), None);
}

/// 0.21.0 (Rust's side alone): each new command takes exactly the names
/// the window was promised — the Stop button nothing, a remote stop one
/// machine, a removal one computer — read from where each is declared.
#[test]
fn the_new_commands_take_exactly_the_names_they_declare() {
    for (command, file, names) in NAMED_ARGUMENT_COMMANDS {
        let source = std::fs::read_to_string(manifest_dir().join(file))
            .unwrap_or_else(|e| panic!("{file}: {e}"));
        assert_eq!(
            declared_names(&source, command),
            names,
            "`{command}` declares these names"
        );
        assert!(
            !TYPED_ARGUMENT_COMMANDS.contains(&command),
            "`{command}` takes plain parameters, not a typed `args:` struct"
        );
    }
}

/// 0.21.0: the window sends each new command exactly the names it takes.
/// Both directions are read, neither restated: the names from the command's
/// own declaration, the keys from the window's own call.
#[test]
fn the_window_sends_the_new_commands_the_names_they_take() {
    let ipc_ts = std::fs::read_to_string(desktop_root().join("src").join("ipc.ts"))
        .expect("apps/desktop/src/ipc.ts sits beside the Rust crate");
    for (command, _, names) in NAMED_ARGUMENT_COMMANDS {
        let sent = plain_keys(&ipc_ts, command).unwrap_or_else(|| {
            panic!("the scan of ipc.ts must find the `{command}` call; it found none")
        });
        let (mut sent, mut names) = (sent, names.to_vec());
        sent.sort();
        names.sort();
        assert_eq!(
            sent, names,
            "`{command}`: ipc.ts and the Rust command disagree on the names they exchange"
        );
    }
}
