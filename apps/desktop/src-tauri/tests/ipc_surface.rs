//! IPC-surface proof (AGENTS.md invariant 1, gate item: "no frames through
//! IPC (asserted by review + QA audit)"). M4 QA F52 hardened this from a
//! sample-based tripwire to an exhaustive walk; ADR-020 removed the engine
//! event/status walks with the engine. What remains:
//!
//! * every command-argument DTO is constructed and walked;
//! * the settings, updater, swarm and human-room result/event payloads are
//!   walked;
//! * the walker's own bounds and key lists are guarded (guards for the
//!   guard).

use remote_desktop_app_lib::ipc::SettingsPatch;

/// Field names that must never appear in an IPC payload (byte/secret/
/// input carriage by construction — this test makes it executable).
/// Counters like `frames_captured` are explicitly allowed (perf schema:
/// "counters are fine over IPC").
const FORBIDDEN_KEYS: &[&str] = &[
    "bytes",
    "pixel",
    "pixels",
    "surface",
    "texture",
    "sdp",
    "secret",
    "session_secret",
    // ADR-019: the account's key never crosses IPC.
    "account_key",
    "candidate",
    "input_event",
    "payload",
    "buffer",
];

/// Byte blobs serialize as arrays of NUMBERS; legitimate lists (monitors,
/// causes, log lines) serialize as arrays of objects/strings. Bound only
/// the number-array form (F52c: no false positive on >32-monitor hosts).
fn walk(value: &serde_json::Value, path: &str, violations: &mut Vec<String>) {
    match value {
        serde_json::Value::Object(map) => {
            for (key, child) in map {
                if FORBIDDEN_KEYS.iter().any(|bad| key.contains(bad)) {
                    violations.push(format!("{path}.{key}"));
                }
                walk(child, &format!("{path}.{key}"), violations);
            }
        }
        serde_json::Value::Array(items) => {
            let all_numbers = items
                .iter()
                .all(|item| matches!(item, serde_json::Value::Number(_)));
            if all_numbers && items.len() > 32 {
                violations.push(format!("{path}[] number-array len={}", items.len()));
            }
            for (index, child) in items.iter().enumerate() {
                walk(child, &format!("{path}[{index}]"), violations);
            }
        }
        _ => {}
    }
}

fn assert_clean(value: &serde_json::Value, name: &str) {
    let mut violations = Vec::new();
    walk(value, name, &mut violations);
    assert!(
        violations.is_empty(),
        "IPC payload {name} carries forbidden data: {violations:?}"
    );
}

/// Credential-shaped keys that are LEGAL in command ARGUMENTS (a password
/// must cross IPC to be checked) but must NEVER appear in a RESULT or
/// EVENT payload — results reach every JS client and devtools (security
/// review P2: the shared FORBIDDEN_KEYS list cannot enforce this). The
/// swarm deviceCode is in both spellings (ADR-013 review: a benignly
/// named future leak must still trip the walk).
const RESULT_FORBIDDEN_KEYS: &[&str] = &[
    "password",
    "token",
    "auth_key",
    "dek",
    "ciphertext",
    "device_code",
    "deviceCode",
];

/// Result/event payloads must additionally pass the stricter credential
/// key list (args walk uses only FORBIDDEN_KEYS).
fn assert_result_clean(value: &serde_json::Value, name: &str) {
    assert_clean(value, name);
    let mut hits = Vec::new();
    fn find_keys(value: &serde_json::Value, path: &str, hits: &mut Vec<String>) {
        if let serde_json::Value::Object(map) = value {
            for (key, child) in map {
                if RESULT_FORBIDDEN_KEYS.iter().any(|bad| key.contains(bad)) {
                    hits.push(format!("{path}.{key}"));
                }
                find_keys(child, &format!("{path}.{key}"), hits);
            }
        }
    }
    find_keys(value, name, &mut hits);
    assert!(
        hits.is_empty(),
        "IPC RESULT/EVENT payload {name} carries credential-shaped keys: {hits:?}"
    );
}

/// ADR-019 step 4: a settings patch that does not name the room switch
/// leaves it alone — the field reads as absent, never as its default (which
/// would turn the switch back on for a caller that never mentioned it).
#[test]
fn a_settings_patch_that_omits_the_room_switch_leaves_it_alone() {
    let inside = "\"device_name\":\"n\"";
    let absent: SettingsPatch =
        serde_json::from_str(&format!("{{{inside}}}")).expect("a patch without the field");
    assert_eq!(absent.room_agent_instructions, None);
    assert!(
        !absent.allow_remote_agent_instructions,
        "the old opt-in still defaults off"
    );
    for (word, expected) in [("false", Some(false)), ("true", Some(true))] {
        let named = format!("{{{inside},\"room_agent_instructions\":{word}}}");
        let patch: SettingsPatch = serde_json::from_str(&named).expect("a patch naming the field");
        assert_eq!(patch.room_agent_instructions, expected, "{word}");
    }
}

#[test]
fn command_argument_dtos_carry_metadata_only() {
    let dtos: Vec<(&str, serde_json::Value)> = vec![(
        "SettingsPatch",
        serde_json::to_value(SettingsPatch {
            device_name: "Office PC".into(),
            launch_at_login: false,
            host_sharing: true,
            agent_admin: true,
            auto_update: true,
            file_service: None,
            allow_remote_agent_instructions: false,
            room_agent_instructions: Some(true),
        })
        .unwrap(),
    )];
    for (name, value) in &dtos {
        assert_clean(value, name);
    }
}

/// The stricter results list actually fires (guard for the guard).
#[test]
fn result_forbidden_list_fires_as_intended() {
    let mut violations = Vec::new();
    fn find_keys(value: &serde_json::Value, path: &str, hits: &mut Vec<String>) {
        if let serde_json::Value::Object(map) = value {
            for (key, child) in map {
                if RESULT_FORBIDDEN_KEYS.iter().any(|bad| key.contains(bad)) {
                    hits.push(format!("{path}.{key}"));
                }
                find_keys(child, &format!("{path}.{key}"), hits);
            }
        }
    }
    let probe = serde_json::json!({ "ok": true, "session_token": "ab".repeat(32) });
    find_keys(&probe, "probe", &mut violations);
    assert_eq!(violations, vec!["probe.session_token".to_string()]);
}

/// Updater state (ADR-008): the only updater payload that crosses IPC —
/// version strings, a percent, a human size, an error line. Walked here
/// so a future field name (e.g. a byte count) fails this gate.
#[test]
fn update_state_carries_metadata_only() {
    let state = remote_desktop_app_lib::updater::UpdateUiState {
        status: "available".into(),
        stage: "check".into(),
        current_version: "0.8.1".into(),
        latest_version: "0.9.0".into(),
        notes: "what's new".into(),
        size_text: "7.3 MB".into(),
        progress_percent: 42,
        error: String::new(),
    };
    assert_result_clean(&serde_json::to_value(&state).unwrap(), "UpdateUiState");
}

/// ADR-026: the account's machines list — the payload that gained each
/// machine's app version and update order — carries ids, names, versions
/// and words: never a ticket, a key, or anything to run. Built as the
/// window really receives it (the type's serialization), so a field added
/// later is walked too.
#[test]
fn account_machines_carry_metadata_only() {
    use remote_desktop_app_lib::account_directory::{AccountMachineDto, MachineUpdateOrderDto};
    let machine = AccountMachineDto {
        installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".into(),
        label: Some("Studio PC".into()),
        last_seen_at_ms: Some(1),
        signaling_device_id: Some("0123456789abcdef".into()),
        is_self: false,
        room_id: Some("ab".repeat(16)),
        chat_peer_id: Some(format!("12D3KooW{}", "a".repeat(44))),
        chat_peer_proof: Some(format!("{}==", "A".repeat(86))),
        app_version: Some("0.17.1".into()),
        update_order: Some(MachineUpdateOrderDto {
            ordered_at_ms: 1,
            ordered_by: "b".repeat(16),
            version: Some("0.17.2".into()),
            taken_at_ms: Some(2),
            state: Some("failed".into()),
            note: Some("the network is down".into()),
            reported_at_ms: Some(3),
        }),
    };
    let sent = serde_json::to_value(&machine).expect("serialize account machine");
    assert_result_clean(&sent, "AccountMachineDto");
    // The two new fields cross under the names the window reads them by.
    assert_eq!(sent["app_version"], "0.17.1");
    assert_eq!(sent["update_order"]["state"], "failed");
    assert_eq!(sent["update_order"]["ordered_by"], "b".repeat(16));
    assert_eq!(sent["update_order"]["note"], "the network is down");
}

/// 0.22.0 (the website client): the account's browsers — a list of their
/// own beside the machines' — carry an identity, a name and a moment:
/// never the proof a row KEEPS for the gates, never the room, never
/// anything to run. Built as the window really receives it (the type's
/// serialization), so a field added later is walked too — and the shape is
/// the machines' own: a BARE array, both for the command's answer and for
/// the event's payload, with no wrapper object around it.
#[test]
fn account_browsers_carry_metadata_only() {
    use remote_desktop_app_lib::account_directory::AccountBrowserDto;
    let browser = AccountBrowserDto {
        peer: "12D3KooWA4Xop1JaT3MHxwYMkCepYsv4iPVopMXwCz5iHYdBfeSB".into(),
        name: "alice (browser)".into(),
        seen_at_ms: Some(1_800_000_000_000),
        room_id: Some("ad5e4088e5e287fafde30a58e9515097".into()),
        proof_ts_ms: Some(1_800_000_000_000),
        proof_sig_b64: Some(
            "cOnKe6Axjxa_wMfmcbN6te3hbl_w5u4DRhQX7K3CKDgWWL0lnmzoy3sl_ORqiv2uAn-TQmKJDeSLS_Ff6gRFBA".into(),
        ),
    };
    let sent = serde_json::to_value(&browser).expect("serialize account browser");
    assert_result_clean(&sent, "AccountBrowserDto");
    // A row of exactly three words, as the window's `AccountBrowser` reads
    // it; the proof and the room never cross.
    let mut words: Vec<&str> = sent
        .as_object()
        .expect("a row")
        .keys()
        .map(String::as_str)
        .collect();
    words.sort_unstable();
    assert_eq!(words, ["name", "peer", "seen_at_ms"], "{sent}");
    assert_eq!(
        sent["peer"],
        "12D3KooWA4Xop1JaT3MHxwYMkCepYsv4iPVopMXwCz5iHYdBfeSB"
    );
    assert_eq!(sent["name"], "alice (browser)");
    assert_eq!(sent["seen_at_ms"], 1_800_000_000_000u64);
    // The list, as the command answers it and the event carries it: the bare
    // array — for a row never seen as for one that was.
    let never_seen = AccountBrowserDto {
        seen_at_ms: None,
        ..browser.clone()
    };
    let list = serde_json::to_value(vec![browser, never_seen]).expect("serialize the list");
    assert!(list.is_array(), "a bare array, no wrapper: {list}");
    assert_result_clean(&list, "[AccountBrowserDto]");
    assert_eq!(list.as_array().expect("the list").len(), 2);
    assert_eq!(list[1]["seen_at_ms"], serde_json::Value::Null);
    // The event's shape as the shell emits it (`Some(list)`), the same array.
    let event = serde_json::to_value(Some(list.clone())).expect("the event's payload");
    assert_eq!(event, list);
}

/// Swarm membership state (ADR-013): every variant of the `swarm://state`
/// payload — the installation id and human-readable reasons are metadata;
/// the session bearer is structurally absent (Rust state + credstore only),
/// and a future key-shaped field name must fail this gate. ADR-020: the
/// pairing-code Joining/ConfirmClaim variants went with the join flow.
#[test]
fn swarm_state_carries_metadata_only() {
    use remote_desktop_app_lib::swarm::{AccountDto, SwarmState};
    let states = vec![
        SwarmState::NotJoined,
        SwarmState::SigningIn,
        SwarmState::ConfirmMove {
            owner: "i***@example.com".into(),
        },
        SwarmState::Joined {
            installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".into(),
            session_expires_at_ms: 2,
            account: None,
        },
        // ADR-019: signed in — the account's user name and display name are
        // metadata; the password never has a field to appear in.
        SwarmState::Joined {
            installation_id: "9ZkdqFPeqQFMbAtgS2M8b1aVvzGk4TQsN1WjnUpeTXW2".into(),
            session_expires_at_ms: 3,
            account: Some(AccountDto {
                user_name: "someone".into(),
                display_name: "Someone".into(),
            }),
        },
        SwarmState::NeedsRejoin {
            reason: "session expired (24 h)".into(),
        },
        SwarmState::Failed {
            reason: "swarm enroll: HTTP 502".into(),
        },
    ];
    for state in &states {
        let value = serde_json::to_value(state).expect("serialize swarm state");
        assert_result_clean(&value, "SwarmState");
        // Internally-tagged shape: {"status": "<variant>", ...}.
        assert!(
            value.get("status").and_then(|s| s.as_str()).is_some(),
            "SwarmState must serialize with a status tag: {value}"
        );
    }
    // Guard for the guard: the deviceCode / bearer must not sneak in under
    // any variant (the strict list fires on key names like "token").
    let probe = serde_json::json!({ "status": "joined", "device_token": "x".repeat(32) });
    let mut hits = Vec::new();
    fn find_keys(value: &serde_json::Value, path: &str, hits: &mut Vec<String>) {
        if let serde_json::Value::Object(map) = value {
            for (key, child) in map {
                if RESULT_FORBIDDEN_KEYS.iter().any(|bad| key.contains(bad)) {
                    hits.push(format!("{path}.{key}"));
                }
                find_keys(child, &format!("{path}.{key}"), hits);
            }
        }
    }
    find_keys(&probe, "probe", &mut hits);
    assert_eq!(hits, vec!["probe.device_token".to_string()]);
}

/// Human-chat room payloads (ADR-013 D4/P3): the state snapshot, a message,
/// and a log line are metadata only. The room WORD (admission material) is
/// structurally absent — it lives in Rust state + settings, never IPC — and
/// a future word-shaped field must fail this gate.
#[test]
fn human_room_payloads_carry_metadata_only() {
    use remote_desktop_app_lib::human_chat::{
        HumanMember, HumanRoomLog, HumanRoomMessage, HumanRoomState,
    };
    let state = HumanRoomState {
        joined: true,
        room: Some("ab".repeat(32)),
        epoch: 3,
        we_are_host: true,
        status: "hosting".into(),
        peers: vec![HumanMember {
            peer: "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP".into(),
            name: "MOMS-PC".into(),
        }],
        my_peer: Some("12D3KooWSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfSelfS".into()),
        presence_linked: true,
        online: 2,
        room_set: true,
        room_id: Some("cd".repeat(32)),
        error: None,
    };
    let value = serde_json::to_value(&state).expect("serialize human room state");
    assert_result_clean(&value, "HumanRoomState");
    // The room word must never ride the state payload under any spelling.
    let obj = value.as_object().expect("state is an object");
    for forbidden in ["word", "passcode", "room_word"] {
        assert!(!obj.contains_key(forbidden), "state leaks {forbidden}");
    }

    let message = HumanRoomMessage {
        room: "ab".repeat(32),
        sender: "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP".into(),
        body: "hello room".into(),
        epoch: 3,
        mine: false,
        via_site: true,
    };
    assert_result_clean(&serde_json::to_value(&message).unwrap(), "HumanRoomMessage");

    let log = HumanRoomLog {
        message: "mailbox: drained 1 item(s) from the site".into(),
    };
    assert_result_clean(&serde_json::to_value(&log).unwrap(), "HumanRoomLog");
}

/// A small file in the account's chat (2026-12-22): what the window hands
/// back to save one is text both — the name the line carried and the base64
/// it carried — under names this gate accepts; what comes back is a path,
/// one string; and a line's body is still one string whether it says text
/// or a file.
#[test]
fn a_shared_file_crosses_as_text_under_its_two_names() {
    use remote_desktop_app_lib::human_chat::HumanRoomMessage;
    // The two names are the command's own parameters: Tauri hands a command
    // its arguments under the names it declares, so a parameter renamed
    // here would leave the window's call unanswered with every gate green.
    let source = include_str!("../src/chat_files.rs");
    let parameters = source
        .split("fn rooms_file_save(")
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .expect("the command is declared");
    let parameters: Vec<&str> = parameters.split(',').map(str::trim).collect();
    assert_eq!(parameters, ["name: String", "data: String"]);

    let args = serde_json::json!({ "name": "report.pdf", "data": "aGVsbG8=" });
    assert_clean(&args, "roomsFileSave");
    assert_result_clean(
        &serde_json::json!("C:\\Users\\me\\Downloads\\report.pdf"),
        "roomsFileSave(path)",
    );
    let body = serde_json::json!({
        "ohfile": { "d": "aGVsbG8=", "n": "report.pdf", "m": "text/plain", "s": 5 },
        "t": "",
    })
    .to_string();
    let message = HumanRoomMessage {
        room: "ab".repeat(32),
        sender: "12D3KooWPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerPeerP".into(),
        body,
        epoch: 3,
        mine: false,
        via_site: false,
    };
    assert_result_clean(
        &serde_json::to_value(&message).unwrap(),
        "HumanRoomMessage(file)",
    );
}

/// The number-array bound stays armed for arrays of NUMBERS (the shape
/// `Vec<u8>` serializes to) while object lists of any length pass — and
/// forbidden key names fire regardless of size (guards the guard).
#[test]
fn walk_bounds_and_keys_fire_as_intended() {
    // Object lists longer than 32 (e.g. a hypotetical 40-monitor host)
    // must NOT trip the byte-blob bound…
    let many_monitors = serde_json::json!({
        "monitors": (0..40).map(|i| serde_json::json!({ "monitor_id": i })).collect::<Vec<_>>(),
    });
    assert_clean(&many_monitors, "many-monitors");
    // …while raw number arrays do, and forbidden names always do.
    let blob = serde_json::json!({ "preview": vec![7u32; 64], "pixels": vec![1u8; 4] });
    let mut violations = Vec::new();
    walk(&blob, "synthetic", &mut violations);
    assert!(
        violations.iter().any(|v| v.contains("number-array")),
        "number-array bound must fire: {violations:?}"
    );
    assert!(
        violations.iter().any(|v| v.contains("pixels")),
        "forbidden key must fire: {violations:?}"
    );
}

/// ADR-025: the one switch between another computer and this one's files
/// crosses under one name, both ways. (It was sent as `fileService` and read
/// as `file_service`: the switch did nothing, and always showed as on.)
#[test]
fn the_file_service_switch_crosses_under_one_name() {
    use remote_desktop_app_lib::ipc::SettingsDto;
    let inside = "\"device_name\":\"n\"";
    for (word, expected) in [("false", Some(false)), ("true", Some(true))] {
        let named = format!("{{{inside},\"file_service\":{word}}}");
        let patch: SettingsPatch = serde_json::from_str(&named).expect("a patch naming the switch");
        assert_eq!(patch.file_service, expected, "{word}");
    }
    let absent: SettingsPatch =
        serde_json::from_str(&format!("{{{inside}}}")).expect("a patch without the switch");
    assert_eq!(
        absent.file_service, None,
        "absent is not the caller's to say"
    );
    let other: SettingsPatch = serde_json::from_str(&format!("{{{inside},\"fileService\":false}}"))
        .expect("a patch under another spelling");
    assert_eq!(
        other.file_service, None,
        "another spelling is not silently taken for it"
    );
    let settings = SettingsDto {
        device_id: "d".to_owned(),
        device_name: "n".to_owned(),
        launch_at_login: false,
        host_sharing: false,
        agent_admin: false,
        allow_remote_agent_instructions: false,
        room_agent_instructions: false,
        auto_update: false,
        file_service: false,
    };
    let sent = serde_json::to_value(&settings).expect("json");
    assert_eq!(sent["file_service"], serde_json::Value::Bool(false));
    assert!(sent.get("fileService").is_none(), "{sent}");
}

/// ADR-025: every kind of answer the Commander's commands give carries
/// names, sizes and states — never a ticket, a key or a file's bytes. The
/// values are built as the window really receives them (the types'
/// serialization), so a field added later is walked too.
#[test]
fn commander_results_carry_metadata_only() {
    use remote_desktop_app_lib::commander::engine::{Conflict, Job, JobKind, JobState};
    use remote_desktop_app_lib::commander::host::{CopyRequest, PeerView};
    use remote_desktop_app_lib::commander::{
        Entry, Kind, Listing, Resolution, Root, Stat, TrashOutcome, TrashPlan,
    };
    let entry = |name: &str| Entry {
        name: name.to_owned(),
        path: format!("C:\\Users\\someone\\{name}"),
        kind: Kind::File,
        size_bytes: 1234,
        modified_ms: 1_700_000_000_000,
        hidden: false,
        system: false,
    };
    let job = Job {
        id: "j1700000000000-1".to_owned(),
        kind: JobKind::Move,
        src_machine: Some("machine-key".to_owned()),
        dst_machine: None,
        state: JobState::Waiting,
        items: vec!["C:\\Users\\someone\\notes.txt".to_owned()],
        dst_dir: "D:\\backup".to_owned(),
        total_files: 10,
        done_files: 3,
        total_bytes: 9999,
        done_bytes: 4444,
        rate_bytes_per_sec: 1024,
        current: Some("notes.txt".to_owned()),
        via: None,
        error: None,
        created_ms: 1_700_000_000_000,
        conflicts: vec![Conflict {
            id: "c0".to_owned(),
            rel_path: "notes.txt".to_owned(),
            size_bytes: 100,
            existing_bytes: Some(120),
            src_modified_ms: 1,
            dst_modified_ms: 2,
        }],
    };
    let dtos: Vec<(&str, serde_json::Value)> = vec![
        (
            "CopyRequest",
            serde_json::to_value(CopyRequest {
                src_machine: None,
                src_paths: vec!["C:\\a.txt".to_owned()],
                dst_machine: Some("machine-key".to_owned()),
                dst_dir: "D:\\backup".to_owned(),
            })
            .unwrap(),
        ),
        (
            "PeerView",
            serde_json::to_value(PeerView {
                machine: "machine-key".to_owned(),
                state: "ready".to_owned(),
                detail: None,
            })
            .unwrap(),
        ),
        (
            "Root",
            serde_json::to_value(Root {
                path: "C:\\".to_owned(),
                label: "System".to_owned(),
                free_bytes: Some(1),
                total_bytes: Some(2),
            })
            .unwrap(),
        ),
        (
            "Listing",
            serde_json::to_value(Listing {
                path: "C:\\Users\\someone".to_owned(),
                entries: vec![entry("a.txt"), entry("b.jpg")],
                truncated: false,
            })
            .unwrap(),
        ),
        (
            "Stat",
            serde_json::to_value(Stat {
                kind: Kind::Dir,
                size_bytes: 0,
                modified_ms: 7,
            })
            .unwrap(),
        ),
        (
            "TrashOutcome",
            serde_json::to_value(TrashOutcome {
                trashed: 2,
                destroyed: 1,
                failed: vec!["C:\\locked.txt".to_owned()],
            })
            .unwrap(),
        ),
        (
            "TrashPlan",
            serde_json::to_value(TrashPlan {
                recycle: 1,
                destroy: 1,
            })
            .unwrap(),
        ),
        ("Job", serde_json::to_value(&job).unwrap()),
        (
            "[Job]",
            serde_json::to_value(vec![job.clone(), job]).unwrap(),
        ),
        (
            "Resolution",
            serde_json::to_value([
                Resolution::Overwrite,
                Resolution::KeepBoth,
                Resolution::Skip,
            ])
            .unwrap(),
        ),
        (
            "JobAction",
            serde_json::to_value([
                remote_desktop_app_lib::commander::engine::JobAction::Pause,
                remote_desktop_app_lib::commander::engine::JobAction::Resume,
                remote_desktop_app_lib::commander::engine::JobAction::Retry,
                remote_desktop_app_lib::commander::engine::JobAction::Cancel,
                remote_desktop_app_lib::commander::engine::JobAction::Remove,
            ])
            .unwrap(),
        ),
    ];
    for (name, value) in &dtos {
        assert_result_clean(value, name);
        assert_clean(value, name);
    }
    // What the walk is for, said once: the answers do carry what a
    // transfer is about (its paths) — and that is all.
    let sent = serde_json::to_value(&dtos).unwrap();
    assert!(sent.to_string().contains("notes.txt"));
}
