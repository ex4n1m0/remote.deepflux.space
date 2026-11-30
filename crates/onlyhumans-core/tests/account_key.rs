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
