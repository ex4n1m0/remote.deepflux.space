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
            agent_download_domains: vec!["example.com".to_owned()],
            device_name: "Office PC".into(),
            launch_at_login: false,
            host_sharing: true,
            agent_admin: true,
            auto_update: true,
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
