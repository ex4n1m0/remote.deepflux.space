//! Agent↔human-room structural isolation (ADR-013 D4 / P3 slice 7).
//!
//! D4 freezes the separation: "The agent tool layer gains NO tools that read
//! or post into rooms — structural separation, the same way MSP walls its
//! advisory plane off swarm transcripts." Human chat (slice 6: `human_chat.rs`,
//! the pinned `onlyhumans_core` crate, the `rooms_*` Tauri commands) is a
//! humans-only surface; remote-control and fleet authority must never leak
//! through it, and the agent must never be able to drive it.
//!
//! This test makes that invariant executable — it FAILS the build if the agent
//! layer ever couples to human chat:
//!
//! * a source walk of `src/agent/**` and `src/mcp.rs` (the TWO agent tool
//!   surfaces) rejects any reference to the human-chat surface;
//! * the live `tool_specs()` name universe is enumerated and rejected against
//!   a room denylist (a new room-named tool cannot slip in);
//! * the MCP bridge's tool method names are scanned the same way.
//!
//! Source-walk mechanics are std-only (no walkdir dep); the path anchor is
//! `CARGO_MANIFEST_DIR` (= apps/desktop/src-tauri), the same crate root the
//! other integration tests compile against.

use std::path::{Path, PathBuf};

/// Tokens that must never appear in the agent tool layer. Naming the human-chat
/// surface at all (import, invoke string, event name, comment) is treated as
/// coupling — the separation is structural, so the agent code simply never
/// names it. `onlyhumans` covers the pinned crate; `rooms_*`/`human-chat://`
/// cover the Tauri command/event surface; `HumanRoom` covers the UI/DTO types.
/// 2026-12-26 (the private chat): `human_dm`/`DeepMulti-human` cover the
/// person's direct lines the same way — no agent tool may read or post one.
const FORBIDDEN_TOKENS: &[&str] = &[
    "human_chat",
    "human_dm",
    "DeepMulti-human",
    "onlyhumans",
    "rooms_join",
    "rooms_send",
    "rooms_rotate",
    "rooms_leave",
    "rooms_state",
    "human-chat://",
    "useHumanRooms",
    "HumanRoom",
];

/// Substrings that disqualify an agent TOOL NAME (a tool whose name targets a
/// room is suspect regardless of its implementation).
const ROOM_NAME_TOKENS: &[&str] = &["room", "human_chat", "onlyhumans", "passcode"];

fn manifest_src() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("src")
}

/// Recursively collect every `.rs` file under `dir` (std-only walk).
fn collect_rs_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_dir() {
            collect_rs_files(&path, out);
        } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
            out.push(path);
        }
    }
}

/// The agent tool layer's source files: everything under src/agent plus the
/// MCP bridge (the second, external-agent tool surface).
fn agent_layer_files() -> Vec<PathBuf> {
    let src = manifest_src();
    let mut files = Vec::new();
    collect_rs_files(&src.join("agent"), &mut files);
    files.push(src.join("mcp.rs"));
    files
}

#[test]
fn agent_layer_source_never_names_human_chat() {
    let mut violations = Vec::new();
    for path in agent_layer_files() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (lineno, line) in text.lines().enumerate() {
            for token in FORBIDDEN_TOKENS {
                if line.contains(token) {
                    violations.push(format!("{}:{}: {token}", path.display(), lineno + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "the agent tool layer must not reference the humans-only chat surface \
         (ADR-013 D4 structural separation); found:\n{violations:#?}"
    );
}

/// 0.21.0 (the owner, 2026-12-26, revising their 2026-12-19 list): the
/// per-machine switch of ADR-020 is gone. Every computer of the account
/// takes the other computers' agents (the owner's ruling of 2026-12-22: all
/// machines of an account are one owner's), so nothing in the app may keep
/// a per-machine switch, a command to set one, or a `listens` field on a
/// machine's row. The compiler already refuses a read of the retired
/// settings field; this catches the rest — a command re-registered, a row
/// that still says it, a helper kept — wherever it is in `src`.
#[test]
fn no_per_machine_switch_is_left_anywhere() {
    /// What must not be named above the tests of any file. (A test may
    /// still name the retired settings key: one proves that a settings file
    /// which carries it loads as ever.)
    const GONE: [&str; 4] = [
        "agent_listens",
        "agent_listen_set",
        "agent_listen_list",
        "\"listens\"",
    ];
    let mut violations = Vec::new();
    let mut files = Vec::new();
    collect_rs_files(&manifest_src(), &mut files);
    assert!(files.len() > 10, "did the walk lose the sources?");
    for path in files {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or("");
        for (lineno, line) in code.lines().enumerate() {
            for gone in GONE {
                if line.contains(gone) {
                    violations.push(format!("{}:{}: {gone}", path.display(), lineno + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "no per-machine switch is left in the app (0.21.0); found:\n{violations:#?}"
    );
}

/// 0.21.0: the ROOM's switch went with the per-machine one — every computer
/// of an account takes the others' tasks, which is what the website says.
/// The setting still lives in the store and travels to the window (files
/// that carry it load as ever, and the window's shape names it), so its
/// three homes may name it; no gate and no other reader anywhere in `src`.
#[test]
fn no_gate_reads_the_room_switch_any_more() {
    const GONE: [&str; 2] = ["room_agent_instructions", "takes_remote_instructions"];
    /// Where the setting still lives: the store, the commands that carry it
    /// to and from the window, and the shape it travels in.
    const ITS_HOME: [&str; 3] = ["store.rs", "commands.rs", "ipc.rs"];
    let mut violations = Vec::new();
    let mut files = Vec::new();
    collect_rs_files(&manifest_src(), &mut files);
    assert!(files.len() > 10, "did the walk lose the sources?");
    for path in files {
        if ITS_HOME.iter().any(|home| path.ends_with(home)) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        let code = text.split("#[cfg(test)]\nmod tests {").next().unwrap_or("");
        for (lineno, line) in code.lines().enumerate() {
            for gone in GONE {
                if line.contains(gone) {
                    violations.push(format!("{}:{}: {gone}", path.display(), lineno + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "no gate reads the room's switch any more (0.21.0); found:\n{violations:#?}"
    );
}

#[test]
fn agent_tool_names_never_target_rooms() {
    // tool_specs() is the live name universe the assistant advertises; calling
    // it (rather than grepping literals) means a newly added tool is covered
    // automatically.
    let specs = remote_desktop_app_lib::agent::tools::tool_specs();
    assert!(!specs.is_empty(), "tool_specs() must advertise tools");
    let mut violations = Vec::new();
    for spec in &specs {
        let Some(name) = spec["function"]["name"].as_str() else {
            continue;
        };
        let lower = name.to_lowercase();
        if ROOM_NAME_TOKENS.iter().any(|t| lower.contains(t)) {
            violations.push(name.to_string());
        }
    }
    assert!(
        violations.is_empty(),
        "no agent tool may target a human room (ADR-013 D4); offending tool \
         names: {violations:?}"
    );
}

#[test]
fn mcp_tool_names_never_target_rooms() {
    // The MCP bridge is the external-agent surface; scan its method names the
    // same way. rmcp exposes `#[tool]` methods — any fn identifier carrying a
    // room token is a violation (the source-coupling walk above already rejects
    // naming the human-chat module itself).
    let path = manifest_src().join("mcp.rs");
    let text = std::fs::read_to_string(&path).expect("mcp.rs must exist");
    let mut violations = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        // Method declarations look like `fn name(` / `async fn name(`.
        let Some(rest) = trimmed.strip_prefix("fn ").or_else(|| {
            trimmed
                .strip_prefix("async fn ")
                .or_else(|| trimmed.strip_prefix("pub fn "))
                .or_else(|| trimmed.strip_prefix("pub async fn "))
        }) else {
            continue;
        };
        let name: String = rest
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_')
            .collect();
        let lower = name.to_lowercase();
        if ROOM_NAME_TOKENS.iter().any(|t| lower.contains(t)) {
            violations.push(name);
        }
    }
    assert!(
        violations.is_empty(),
        "no MCP bridge tool may target a human room (ADR-013 D4); offending \
         method names: {violations:?}"
    );
}

/// ADR-019 step 3 — what the agent layer may do with a direct message to an
/// agent: hand back the ANSWER to an ask it was given, and — step 4 — carry
/// its own asks and read who may be asked, all through the module's own
/// functions and nothing else. It never carries one itself, and never talks
/// to the chat node.
#[test]
fn the_agent_layer_reaches_a_direct_message_only_through_its_module() {
    let mut violations = Vec::new();
    for path in agent_layer_files() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (lineno, line) in text.lines().enumerate() {
            let code = line.trim_start();
            if code.starts_with("//") {
                continue; // a comment may explain
            }
            for token in ["Ctrl::", "Command::OpenDm", "Command::SendMessage"] {
                if line.contains(token) {
                    violations.push(format!("{}:{}: {token}", path.display(), lineno + 1));
                }
            }
            // Of the direct-message module itself, the agent layer uses
            // seven things and no others (found by review: a list of
            // forbidden names misses the next one added): `send_reply`, the
            // answer; `is_dm_call`, which tells that answer's call id apart;
            // `ask`, its own ask (step 4: the fleet and chat_send);
            // `address_book`, who may be asked; `is_room_machine`, which
            // gives a machine of the room the powers of a room ask on every
            // channel; `still_fresh`, asked again when an admitted ask's
            // turn comes (a security review of step 4); and `by_the_chat`,
            // which says whether its ask goes over the room's chat or over
            // the session the tool cannot otherwise reach a machine by.
            // `Address`, the plain row `address_book` already returns (a
            // helper's signature names it), carries nothing. 0.21.0 adds
            // `send_stop` (the owner: the Stop button and the stop key):
            // the stop a turn stopped here sends to the machines it handed
            // work to — it carries a stop and draws no reply, and who may
            // be sent one is read inside `agent_dm` (`send_stop` refuses
            // there, whoever calls it). And `GOOD_FOR_ASK`, a plain Duration
            // and nothing more: how long an ask may be good for, which is how
            // long the agent layer remembers a stop that came before its
            // ask's turn (`STOP_REMEMBERED_MS`), so the two cannot drift.
            // 0.22.0 (the website client) adds `asker_stands`: whether the
            // one who asked — a machine of the room, or by now a browser of
            // the account — still stands to be answered, asked again when an
            // admitted ask's turn comes (`still_stands`). It answers yes or
            // no and carries nothing; the browsers are `agent_dm`'s to know
            // (the test below keeps it that way). 0.23.0 adds
            // `send_progress`: what a turn that a direct ask started has
            // posted so far, for the machine that asked — it carries a batch
            // of the layer's own events, draws no reply and wakes nothing,
            // and who may be sent one is read inside `agent_dm`, as
            // `send_reply` does.
            // Every spelling counts, an import's among them (a security
            // review of step 4): `use crate::agent_dm` or an alias would hide
            // what follows from a search for the path.
            for (at, _) in line.match_indices("agent_dm") {
                let after = &line[at + "agent_dm".len()..];
                if !after.starts_with("::") {
                    violations.push(format!(
                        "{}:{}: agent_dm, not through the module's own path",
                        path.display(),
                        lineno + 1
                    ));
                    continue;
                }
                let after = &after["::".len()..];
                let name: String = after
                    .chars()
                    .take_while(|c| c.is_alphanumeric() || *c == '_')
                    .collect();
                if !matches!(
                    name.as_str(),
                    "send_reply"
                        | "is_dm_call"
                        | "ask"
                        | "address_book"
                        | "is_room_machine"
                        | "still_fresh"
                        | "by_the_chat"
                        | "Address"
                        | "send_stop"
                        | "GOOD_FOR_ASK"
                        | "asker_stands"
                        | "send_progress"
                ) {
                    violations.push(format!(
                        "{}:{}: agent_dm::{name}",
                        path.display(),
                        lineno + 1
                    ));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "the agent layer carries no direct message and drives no chat node; its answer \
         and its asks go through `agent_dm`; found:\n{violations:#?}"
    );
}

/// ADR-019 step 3 — the direct-message module talks to no room: it sends the
/// chat node nothing but a direct message (`Ctrl::AgentDm`), and never a
/// room's control or event.
#[test]
fn the_direct_message_module_never_touches_the_room() {
    let path = manifest_src().join("agent_dm.rs");
    let text = std::fs::read_to_string(&path).expect("agent_dm.rs");
    let mut violations = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        if line.trim_start().starts_with("//") {
            continue;
        }
        for token in [
            "Ctrl::Send",
            "Ctrl::Join",
            "Ctrl::Rotate",
            "Ctrl::Leave",
            "Ctrl::Rename",
            "Command::",
            "HUMAN_ROOM",
            "rooms_join",
            "rooms_send",
        ] {
            if line.contains(token) {
                violations.push(format!("{}:{}: {token}", path.display(), lineno + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "a direct message to an agent is never carried into or out of a room; found:\n{violations:#?}"
    );
}

/// 2026-12-26 (the private chat) — the person's direct lines are walled off
/// from the agent layer the other way around too: the module that carries
/// them talks to no room (its own `Ctrl::HumanDm` is its only way out) and
/// never names the agent layer at all — no wake, no refusal, no tool of
/// its own. A comment may explain; the module's tests may pin the
/// mutual drop against the ask path's reader, so the walk ends at the
/// test module.
#[test]
fn the_person_direct_message_module_wakes_no_agent_and_touches_no_room() {
    let path = manifest_src().join("human_dm.rs");
    let text = std::fs::read_to_string(&path).expect("human_dm.rs");
    let mut violations = Vec::new();
    for (lineno, line) in text.lines().enumerate() {
        let code = line.trim_start();
        if code.starts_with("//") {
            continue; // a comment may explain
        }
        if code == "#[cfg(test)]" {
            break; // the pins against the ask path's reader live below it
        }
        for token in [
            "Ctrl::Send",
            "Ctrl::Join",
            "Ctrl::Rotate",
            "Ctrl::Leave",
            "Ctrl::Rename",
            "Command::",
            "HUMAN_ROOM",
            "rooms_join",
            "rooms_send",
            "crate::agent",
            "agent_dm",
        ] {
            if line.contains(token) {
                violations.push(format!("{}:{}: {token}", path.display(), lineno + 1));
            }
        }
    }
    assert!(
        violations.is_empty(),
        "a person's direct line wakes no agent and is never carried into or out of a \
         room; found:\n{violations:#?}"
    );
}

/// 0.22.0 (the website client) — a BROWSER of the account is never the
/// agent layer's to address: it is a private-chat partner of the person,
/// never a computer, so no tool may ask one, stop one, or read the list of
/// them. The layer reaches the account's browsers through ONE name,
/// `agent_dm::asker_stands` (the allowlist above), and by nothing else:
/// here no tool, no prompt path and no helper of the layer's own may name
/// the browsers' list, a browser's key, or the one rule for who talks. A
/// comment may explain. (`address_book` is `agent_dm`'s and stays the
/// machines' alone — the direct-message module's own test reads it.)
#[test]
fn the_agent_layer_never_names_a_browser_of_the_account() {
    const OF_THE_BROWSERS: &[&str] = &[
        "AccountBrowser",
        "browser_by_key",
        "browser_of_chat",
        "browser_listed",
        "talker_of_chat",
        "talker_of_key",
        "any_browser_around",
        "browsers()",
    ];
    let mut violations = Vec::new();
    for path in agent_layer_files() {
        let Ok(text) = std::fs::read_to_string(&path) else {
            continue;
        };
        for (lineno, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue; // a comment may explain
            }
            for token in OF_THE_BROWSERS {
                if line.contains(token) {
                    violations.push(format!("{}:{}: {token}", path.display(), lineno + 1));
                }
            }
        }
    }
    assert!(
        violations.is_empty(),
        "a browser of the account is never the agent layer's to address; found:\n{violations:#?}"
    );
}
