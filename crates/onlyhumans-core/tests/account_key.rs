//! Pin deviation #7 (DeepMulti, ADR-019): a base key of the caller's own
//! (`NodeConfig.gk`) makes a room universe of that key. The same word under
//! another key is another room; a word under our key is not that word under
//! the public key; two nodes with the same key and the same word meet, join
//! and chat. With no key given, everything is as before (`passcode.rs`).

use onlyhumans_core::net::{Command, NodeConfig, NodeEvent, spawn};
use onlyhumans_core::rooms::{effective_gk, global_room_hex};
use std::time::Duration;
use tokio::sync::mpsc;

async fn next_event(rx: &mut mpsc::UnboundedReceiver<NodeEvent>, want: &str) -> NodeEvent {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let ev = tokio::time::timeout_at(deadline, rx.recv())
            .await
            .expect("timed out waiting for event")
            .expect("node task died");
        let kind = match &ev {
            NodeEvent::Listening { .. } => "listening",
            NodeEvent::JoinStatus { .. } => "join_status",
            NodeEvent::RoomReady { .. } => "room_ready",
            NodeEvent::Message { .. } => "message",
            NodeEvent::MembersChanged { .. } => "members",
            NodeEvent::MessagesCleared { .. } => "messages_cleared",
            NodeEvent::Rotated { .. } => "rotated",
            NodeEvent::ConnectionStateChanged { .. } => "conn",
            NodeEvent::Log { .. } => "log",
            NodeEvent::Presence { .. } => "presence",
        };
        if kind == want {
            return ev;
        }
    }
}

fn temp_dir(name: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("oh-key-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// The next `RoomReady` that is NOT the main room's — a direct conversation's
/// — or None when none comes within `within`. A guest is told twice that the
/// room is ready: once when the host seats it, once by the node's own announce
/// tick; that second one can land between two steps of a test (it did, in CI
/// on 2026-12-01), so the main room's events are stepped over, as the app
/// steps over them.
async fn next_dm_ready(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    main: &str,
    within: Duration,
) -> Option<NodeEvent> {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        // None when the time is up, and None when the node is gone.
        let ev = tokio::time::timeout_at(deadline, rx.recv()).await.ok()??;
        if matches!(&ev, NodeEvent::RoomReady { room, .. } if room != main) {
            return Some(ev);
        }
    }
}

#[tokio::test]
async fn a_base_key_of_our_own_makes_a_room_universe_of_that_key() {
    let account = [7u8; 32];
    let another_account = [8u8; 32];

    // A founds "studio" under the account's key.
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let a = spawn(
        NodeConfig {
            data_dir: temp_dir("a"),
            offline: true,
            assume_host: true,
            username: Some("alice".into()),
            passcode: Some("Studio".into()),
            gk: Some(account),
            ..Default::default()
        },
        a_tx,
    )
    .await
    .unwrap();
    let a_addr = loop {
        match next_event(&mut a_rx, "listening").await {
            NodeEvent::Listening { addr } if addr.contains("quic") => break addr,
            _ => continue,
        }
    };
    let room = match next_event(&mut a_rx, "room_ready").await {
        NodeEvent::RoomReady {
            room,
            we_are_host: true,
            ..
        } => room,
        other => panic!("A should found the studio, got {other:?}"),
    };
    assert_eq!(
        room,
        global_room_hex(&effective_gk(&account, Some("studio")))
    );
    // Not that word under the public key, and not under another account's.
    assert_ne!(
        room,
        global_room_hex(&effective_gk(
            &onlyhumans_core::global_key(),
            Some("studio")
        ))
    );
    assert_ne!(
        room,
        global_room_hex(&effective_gk(&another_account, Some("studio")))
    );

    // C types the same word in another account: another room.
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let _c = spawn(
        NodeConfig {
            data_dir: temp_dir("c"),
            offline: true,
            assume_host: true,
            username: Some("carol".into()),
            passcode: Some("studio".into()),
            gk: Some(another_account),
            ..Default::default()
        },
        c_tx,
    )
    .await
    .unwrap();
    let _ = next_event(&mut c_rx, "listening").await;
    match next_event(&mut c_rx, "room_ready").await {
        NodeEvent::RoomReady { room: other, .. } => assert_ne!(other, room),
        other => panic!("C should found its own studio, got {other:?}"),
    }

    // B joins A: the same account, the same word typed differently.
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let b = spawn(
        NodeConfig {
            data_dir: temp_dir("b"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("bob".into()),
            passcode: Some("  studio ".into()),
            gk: Some(account),
            ..Default::default()
        },
        b_tx,
    )
    .await
    .unwrap();
    // Offline mode has no hub: B learns A through an explicit dial.
    b.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    match next_event(&mut b_rx, "room_ready").await {
        NodeEvent::RoomReady {
            room: joined,
            we_are_host: false,
            ..
        } => assert_eq!(joined, room, "same key and word must address one room"),
        other => panic!("B should join the studio, got {other:?}"),
    }

    // Chat inside the room reaches the host.
    b.cmd_tx
        .send(Command::SendMessage {
            room: room.clone(),
            text: "who's there".into(),
        })
        .await
        .unwrap();
    match next_event(&mut a_rx, "message").await {
        NodeEvent::Message {
            room: in_room,
            sender,
            body,
            ..
        } => {
            assert_eq!(in_room, room);
            assert_eq!(sender, b.peer_id.to_string());
            assert_eq!(body, "who's there");
        }
        other => panic!("A should receive the room's chat, got {other:?}"),
    }
}

/// Wait for one event of a kind, or give up after `within` (None then).
async fn maybe_event(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    want: &str,
    within: Duration,
) -> Option<NodeEvent> {
    tokio::time::timeout(within, async {
        loop {
            let ev = rx.recv().await?;
            let kind = match &ev {
                NodeEvent::Listening { .. } => "listening",
                NodeEvent::JoinStatus { .. } => "join_status",
                NodeEvent::RoomReady { .. } => "room_ready",
                NodeEvent::Message { .. } => "message",
                NodeEvent::MembersChanged { .. } => "members",
                NodeEvent::MessagesCleared { .. } => "messages_cleared",
                NodeEvent::Rotated { .. } => "rotated",
                NodeEvent::ConnectionStateChanged { .. } => "conn",
                NodeEvent::Log { .. } => "log",
                NodeEvent::Presence { .. } => "presence",
            };
            if kind == want {
                return Some(ev);
            }
        }
    })
    .await
    .ok()
    .flatten()
}

/// Pin deviation #9 (DeepMulti, ADR-019): with a join gate, only a Join
/// vouched by a device the shell allows gets in. The same node, vouched by a
/// device that is not allowed — or not vouched at all — never joins.
#[tokio::test]
async fn a_join_the_shell_does_not_vouch_never_gets_in() {
    use libp2p::identity::ed25519::Keypair;
    let account = [7u8; 32];
    let allowed = Keypair::generate();
    let allowed_key = allowed.public().to_bytes();
    let gate: onlyhumans_core::rooms::JoinGate =
        std::sync::Arc::new(move |key: &[u8; 32], _guest_id: &str| key == &allowed_key);
    let voucher_signer = |device: Keypair| -> onlyhumans_core::rooms::VoucherSigner {
        let public = device.public();
        std::sync::Arc::new(move |room, guest, nonce| {
            let message = onlyhumans_core::rooms::join_voucher_message(
                room,
                guest,
                &onlyhumans_core::crypto::base64_encode(nonce),
            );
            Some(onlyhumans_core::rooms::JoinVoucher {
                device_pub_key_b64: onlyhumans_core::crypto::base64_encode(&public.to_bytes()),
                sig_b64: onlyhumans_core::crypto::base64_encode(&device.sign(&message)),
            })
        })
    };

    // The host asks the shell about every joiner.
    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let a = spawn(
        NodeConfig {
            data_dir: temp_dir("host"),
            offline: true,
            assume_host: true,
            username: Some("alice".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            join_gate: Some(gate),
            ..Default::default()
        },
        a_tx,
    )
    .await
    .unwrap();
    let a_addr = loop {
        match next_event(&mut a_rx, "listening").await {
            NodeEvent::Listening { addr } if addr.contains("quic") => break addr,
            _ => continue,
        }
    };
    let _ = next_event(&mut a_rx, "room_ready").await;

    // A joiner the shell allows gets in.
    let (ok_tx, mut ok_rx) = mpsc::unbounded_channel();
    let ok = spawn(
        NodeConfig {
            data_dir: temp_dir("ok"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("bob".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            voucher_signer: Some(voucher_signer(allowed)),
            ..Default::default()
        },
        ok_tx,
    )
    .await
    .unwrap();
    ok.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    let _ = next_event(&mut ok_rx, "room_ready").await;
    let _ = next_event(&mut a_rx, "members").await;

    // A joiner vouched by a device the shell does not allow never gets in …
    let (no_tx, mut no_rx) = mpsc::unbounded_channel();
    let no = spawn(
        NodeConfig {
            data_dir: temp_dir("no"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("mallory".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            voucher_signer: Some(voucher_signer(Keypair::generate())),
            ..Default::default()
        },
        no_tx,
    )
    .await
    .unwrap();
    no.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    assert!(
        maybe_event(&mut no_rx, "room_ready", Duration::from_secs(12))
            .await
            .is_none(),
        "a join from a device the shell does not allow must be refused"
    );

    // … and neither does one that carries no voucher at all.
    let (bare_tx, mut bare_rx) = mpsc::unbounded_channel();
    let bare = spawn(
        NodeConfig {
            data_dir: temp_dir("bare"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("eve".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            ..Default::default()
        },
        bare_tx,
    )
    .await
    .unwrap();
    bare.cmd_tx
        .send(Command::Dial {
            addr: a_addr.parse().unwrap(),
        })
        .await
        .unwrap();
    assert!(
        maybe_event(&mut bare_rx, "room_ready", Duration::from_secs(12))
            .await
            .is_none(),
        "an unvouched join must be refused"
    );

    // The room still works for its members.
    ok.cmd_tx
        .send(Command::SendMessage {
            room: global_room_hex(&effective_gk(&account, Some("studio"))),
            text: "still here".into(),
        })
        .await
        .unwrap();
    match next_event(&mut a_rx, "message").await {
        NodeEvent::Message { body, .. } => assert_eq!(body, "still here"),
        other => panic!("A should receive the room's chat, got {other:?}"),
    }
}

/// A voucher signer for `device` — the same for every node of the account.
fn vouching(device: libp2p::identity::ed25519::Keypair) -> onlyhumans_core::rooms::VoucherSigner {
    let public = device.public();
    std::sync::Arc::new(move |room, guest, nonce| {
        let message = onlyhumans_core::rooms::join_voucher_message(
            room,
            guest,
            &onlyhumans_core::crypto::base64_encode(nonce),
        );
        Some(onlyhumans_core::rooms::JoinVoucher {
            device_pub_key_b64: onlyhumans_core::crypto::base64_encode(&public.to_bytes()),
            sig_b64: onlyhumans_core::crypto::base64_encode(&device.sign(&message)),
        })
    })
}

/// Pin deviation #11 (DeepMulti, ADR-019 step 3): a direct message goes
/// through end to end between two nodes the shell allows — invite, frame
/// there, frame back — and a third node of the SAME room key, which the
/// shell does not allow, gets nothing in: its invite is not taken and its
/// message is not delivered.
#[tokio::test]
async fn a_direct_message_reaches_only_the_two_the_shell_allows() {
    use libp2p::identity::ed25519::Keypair;
    use std::collections::HashSet;
    use std::sync::{Arc, Mutex};
    type Allowed = Arc<Mutex<HashSet<String>>>;
    let gate_of = |allowed: Allowed| -> onlyhumans_core::rooms::DmGate {
        Arc::new(move |peer: &str| allowed.lock().unwrap().contains(peer))
    };
    let account = [7u8; 32];
    let device = Keypair::generate();
    let device_key = device.public().to_bytes();
    let gate: onlyhumans_core::rooms::JoinGate =
        Arc::new(move |key: &[u8; 32], _guest_id: &str| key == &device_key);

    let (a_tx, mut a_rx) = mpsc::unbounded_channel();
    let a_allowed: Allowed = Arc::default();
    let a = spawn(
        NodeConfig {
            data_dir: temp_dir("dm-host"),
            offline: true,
            assume_host: true,
            username: Some("alice".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            join_gate: Some(gate),
            voucher_signer: Some(vouching(device.clone())),
            dm_gate: Some(gate_of(a_allowed.clone())),
            ..Default::default()
        },
        a_tx,
    )
    .await
    .unwrap();
    let a_addr = loop {
        match next_event(&mut a_rx, "listening").await {
            NodeEvent::Listening { addr } if addr.contains("quic") => break addr,
            _ => continue,
        }
    };
    let _ = next_event(&mut a_rx, "room_ready").await;

    // Two more machines of the same room; the shell allows only `b` to talk
    // to `a` in a direct message (it is told so after the nodes exist).
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let b_allowed: Allowed = Arc::default();
    let b = spawn(
        NodeConfig {
            data_dir: temp_dir("dm-pal"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("bob".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            voucher_signer: Some(vouching(device.clone())),
            dm_gate: Some(gate_of(b_allowed.clone())),
            ..Default::default()
        },
        b_tx,
    )
    .await
    .unwrap();
    let (c_tx, mut c_rx) = mpsc::unbounded_channel();
    let c = spawn(
        NodeConfig {
            data_dir: temp_dir("dm-other"),
            offline: true,
            room_host: Some(a.peer_id.to_string()),
            username: Some("mallory".into()),
            passcode: Some("studio".into()),
            gk: Some(account),
            voucher_signer: Some(vouching(device.clone())),
            ..Default::default()
        },
        c_tx,
    )
    .await
    .unwrap();
    a_allowed.lock().unwrap().insert(b.peer_id.to_string());
    b_allowed.lock().unwrap().insert(a.peer_id.to_string());
    for node in [&b, &c] {
        node.cmd_tx
            .send(Command::Dial {
                addr: a_addr.parse().unwrap(),
            })
            .await
            .unwrap();
    }
    let _ = next_event(&mut b_rx, "room_ready").await;
    let _ = next_event(&mut c_rx, "room_ready").await;
    let main = global_room_hex(&effective_gk(&account, Some("studio")));

    // a opens the conversation: b is told, under the pair's own id.
    a.cmd_tx
        .send(Command::OpenDm {
            peer: b.peer_id.to_string(),
        })
        .await
        .unwrap();
    let dm_hex = match next_dm_ready(&mut b_rx, &main, Duration::from_secs(30)).await {
        Some(NodeEvent::RoomReady { room, peer, .. }) => {
            assert_eq!(peer, a.peer_id.to_string());
            room
        }
        Some(other) => panic!("b should get the conversation's RoomReady, got {other:?}"),
        None => panic!("b never got the conversation with a"),
    };
    match next_dm_ready(&mut a_rx, &main, Duration::from_secs(30)).await {
        Some(NodeEvent::RoomReady { room, peer, .. }) => {
            assert_eq!(room, dm_hex, "one conversation for the pair");
            assert_eq!(peer, b.peer_id.to_string());
        }
        _ => panic!("a never got its conversation with b"),
    }
    a.cmd_tx
        .send(Command::SendMessage {
            room: dm_hex.clone(),
            text: "private hello".into(),
        })
        .await
        .unwrap();
    match next_event(&mut b_rx, "message").await {
        NodeEvent::Message {
            room, sender, body, ..
        } => {
            assert_eq!(room, dm_hex);
            assert_eq!(sender, a.peer_id.to_string());
            assert_eq!(body, "private hello");
        }
        other => panic!("expected the direct message at b, got {other:?}"),
    }
    b.cmd_tx
        .send(Command::SendMessage {
            room: dm_hex.clone(),
            text: "private back".into(),
        })
        .await
        .unwrap();
    match next_event(&mut a_rx, "message").await {
        NodeEvent::Message {
            room, sender, body, ..
        } => {
            assert_eq!(room, dm_hex);
            assert_eq!(sender, b.peer_id.to_string());
            assert_eq!(body, "private back");
        }
        other => panic!("expected the answer at a, got {other:?}"),
    }

    // c — the same room key, not allowed — starts "its" conversation with a
    // and sends. Only the lower peer id mints (pin deviation #11): when c is
    // the lower it minted a key and is "ready"; when it is the higher it
    // asked a for the conversation instead and is not. Either way a takes
    // nothing of it — neither an invite, nor a request, nor a frame.
    c.cmd_tx
        .send(Command::OpenDm {
            peer: a.peer_id.to_string(),
        })
        .await
        .unwrap();
    let c_hex = match next_dm_ready(&mut c_rx, &main, Duration::from_secs(5)).await {
        Some(NodeEvent::RoomReady { room, peer, .. }) => {
            assert_eq!(peer, a.peer_id.to_string());
            Some(room)
        }
        Some(other) => panic!("c's own RoomReady, got {other:?}"),
        None => None, // c is the higher peer id: it asked a, and waits
    };
    if let Some(c_hex) = &c_hex {
        assert_ne!(*c_hex, dm_hex, "each pair has its own room");
        c.cmd_tx
            .send(Command::SendMessage {
                room: c_hex.clone(),
                text: "let me in".into(),
            })
            .await
            .unwrap();
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(4);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, a_rx.recv()).await {
        assert!(
            !matches!(
                &ev,
                NodeEvent::RoomReady { room, .. } if *room != main
            ) && !matches!(&ev, NodeEvent::Message { room, .. } if *room != main),
            "a must take nothing of any conversation but its pair with b and the room: {ev:?}"
        );
    }
    // c never receives a frame of a's and b's conversation either.
    let mut leaked = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(2);
    while let Ok(Some(ev)) = tokio::time::timeout_at(deadline, c_rx.recv()).await {
        if let NodeEvent::Message { room, .. } = ev
            && room == dm_hex
        {
            leaked = true;
        }
    }
    assert!(!leaked, "c must not receive their frames");
}
