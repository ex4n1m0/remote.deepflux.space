//! Engine state-flow tests: two engines over the in-memory signaling hub,
//! real transports (loopback ICE), no GPU pipelines (`real_pipelines:
//! false`) — the full connect → consent → accept → Connected →
//! quality/monitor on the wire → disconnect → auto-re-online chain,
//! asserted through the exact events/commands the Tauri layer uses.
//!
//! This pins the UI-facing state machine mapping to the `crates/session`
//! contract (the UI derives its views from these names and nothing else).

use std::time::{Duration, Instant};

use node_runtime::signaling::SignalingHub;
use remote_desktop_app_lib::engine::{self, EngineCmd, EngineConfig, EngineEvent};

const HOST_DEVICE: &str = "m4-test-host";
const CTRL_DEVICE: &str = "m4-test-ctrl";

fn spawn_engine(
    hub: &SignalingHub,
    device: &str,
) -> (engine::EngineHandle, std::sync::mpsc::Receiver<EngineEvent>) {
    let cfg = EngineConfig {
        device_id: device.to_owned(),
        signaling: Box::new(hub.clone().attach(device)),
        real_pipelines: false,
        real_input: false,
        auto_reonline: true,
        metrics_dir: None,
        status_file: None,
        viewer_title: "test".to_owned(),
        initial_quality: protocol::wire::QualityPreset::Low,
        initial_scale: render_windows::ScaleMode::Fit,
        blackhole_remote_candidates: false,
        host_display_name: format!("{device}-name"),
    };
    engine::spawn(cfg)
}

fn wait_for(what: &str, deadline: Instant, mut f: impl FnMut() -> bool) {
    while Instant::now() < deadline {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timeout waiting for {what}");
}

fn collect(events: &std::sync::mpsc::Receiver<EngineEvent>, sink: &mut Vec<EngineEvent>) {
    while let Ok(event) = events.try_recv() {
        sink.push(event);
    }
}

fn has_state(events: &[EngineEvent], machine: &str, state: &str) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            EngineEvent::StateChanged { machine: m, state: s, .. } if m == machine && s == state
        )
    })
}

#[test]
fn full_session_state_flow_through_the_command_layer() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    // 1. Host start → Online.
    host.send(EngineCmd::HostStart).expect("host start");
    wait_for("host Online", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "Online"
    });
    assert!(has_state(&host_log, "host", "Registering"));
    assert!(has_state(&host_log, "host", "Online"));

    // 2. Controller start → Online.
    ctrl.send(EngineCmd::ControllerStart)
        .expect("controller start");
    wait_for("controller Online", deadline, || {
        collect(&ctrl_events, &mut ctrl_log);
        ctrl.status().controller_state == "Online"
    });

    // 3. Connect → host ConsentPrompted + ConsentRequested event.
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    let consent = host_log.iter().find_map(|event| match event {
        EngineEvent::ConsentRequested {
            controller_device_id,
            session_id,
            ..
        } => Some((controller_device_id.clone(), session_id.clone())),
        _ => None,
    });
    let (consent_controller, consent_session) = consent.expect("ConsentRequested event");
    assert_eq!(consent_controller, CTRL_DEVICE);
    assert!(!consent_session.is_empty());
    // Peer-online surfaced for the favorites indicator.
    assert!(host_log.iter().any(|event| matches!(
        event,
        EngineEvent::PeerOnline { device_id } if device_id == CTRL_DEVICE
    )));

    // 4. Accept → both Connected (real loopback transport).
    host.send(EngineCmd::ConsentAccept { remember: true })
        .expect("accept");
    wait_for("both Connected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Connected" && ctrl.status().controller_state == "Connected"
    });
    // Wait for the ESTABLISHED EVENTS, not just the status: the shared
    // state flips a beat before the event is forwarded under load, and a
    // bare assert after the status wait raced that gap (flaked twice
    // under parallel-suite load — fixed 0.15.0).
    wait_for("host SessionEstablished", deadline, || {
        collect(&host_events, &mut host_log);
        host_log.iter().any(|event| {
            matches!(
                event,
                EngineEvent::SessionEstablished { session_id, .. } if *session_id == consent_session
            )
        })
    });
    wait_for("ctrl SessionEstablished", deadline, || {
        collect(&ctrl_events, &mut ctrl_log);
        ctrl_log.iter().any(|event| {
            matches!(
                event,
                EngineEvent::SessionEstablished { session_id, .. } if *session_id == consent_session
            )
        })
    });
    // ADR-009: the accept carried the host's display name — the
    // controller's SessionEstablished reports it as peer_name (the app
    // layer caches it into the trusted-host row); the host side learned
    // no name this way (the controller's name rides connect_request).
    assert!(ctrl_log.iter().any(|event| matches!(
        event,
        EngineEvent::SessionEstablished { peer_name: Some(name), .. }
            if name == &format!("{HOST_DEVICE}-name")
    )));
    assert!(host_log.iter().any(|event| matches!(
        event,
        EngineEvent::SessionEstablished {
            peer_name: None,
            ..
        }
    )));

    // 4b. Visual connect: no video suppression anywhere (the Hello
    //     carries no VIDEO_SUPPRESSED bit).
    assert!(!ctrl.status().viewer_suppressed);
    wait_for("host streaming not suppressed", deadline, || {
        !host.status().streaming_suppressed
    });

    // 5. Quality preset over the wire: the host records the preset and the
    //    rebuild counter (no pipeline to rebuild in this mode).
    ctrl.send(EngineCmd::SetQuality(
        protocol::wire::QualityPreset::Balanced,
    ))
    .expect("quality");
    wait_for("host applied quality", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().quality == "balanced"
    });

    // 6. Monitor select over the wire.
    ctrl.send(EngineCmd::SelectMonitor {
        monitor_id: "\\\\.\\DISPLAY2".to_owned(),
    })
    .expect("monitor");
    wait_for("host applied monitor", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().active_monitor.as_deref() == Some("\\\\.\\DISPLAY2")
    });

    // 7. Diagnostics events flow (1 Hz; numbers only).
    wait_for("controller diagnostics event", deadline, || {
        collect(&ctrl_events, &mut ctrl_log);
        ctrl_log
            .iter()
            .any(|event| matches!(event, EngineEvent::Diagnostics { .. }))
    });

    // 8. Disconnect → both Disconnected with the user-cause copy.
    ctrl.send(EngineCmd::Disconnect).expect("disconnect");
    wait_for("both Disconnected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Disconnected"
            && ctrl.status().controller_state == "Disconnected"
    });
    let ended = ctrl_log.iter().find_map(|event| match event {
        EngineEvent::SessionEnded {
            code,
            message,
            hint,
            ..
        } => Some((code.clone(), message.clone(), hint.clone())),
        _ => None,
    });
    let (code, message, hint) = ended.expect("SessionEnded event on controller");
    assert_eq!(code, "user_disconnect");
    assert!(message.contains("You ended"));
    assert!(hint.is_none());
    // Peer-offline surfaced.
    assert!(host_log.iter().any(|event| matches!(
        event,
        EngineEvent::PeerOffline { device_id } if device_id == CTRL_DEVICE
    )));

    // 9. Auto re-online: the host returns Online (composition-driven
    //    `Start`, the rig's scripted recovery).
    wait_for("host back Online", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "Online"
    });
    assert!(has_state(&host_log, "host", "Disconnected"));
    assert!(has_state(&host_log, "host", "Registering"));

    host.shutdown();
    ctrl.shutdown();
}

#[test]
fn reject_leaves_host_online_and_controller_disconnected() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    host.send(EngineCmd::HostStart).expect("host start");
    ctrl.send(EngineCmd::ControllerStart)
        .expect("controller start");
    wait_for("both Online", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Online" && ctrl.status().controller_state == "Online"
    });
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    host.send(EngineCmd::ConsentReject).expect("reject");
    wait_for("reject resolved", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Online" && ctrl.status().controller_state == "Disconnected"
    });
    let ended = ctrl_log.iter().find_map(|event| match event {
        EngineEvent::SessionEnded { code, .. } => Some(code.clone()),
        _ => None,
    });
    assert_eq!(ended.as_deref(), Some("rejected"));

    host.shutdown();
    ctrl.shutdown();
}

/// F55: quitting mid-session must not leave the peer waiting on
/// transport-failure detection — the engine's graceful shutdown sends the
/// wire goodbye (+ `AllKeysUp`) before closing the transport, so the host
/// observes a prompt `Peer` disconnect, not a timeout.
#[test]
fn graceful_shutdown_mid_session_sends_the_peer_goodbye() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    host.send(EngineCmd::HostStart).expect("host start");
    ctrl.send(EngineCmd::ControllerStart)
        .expect("controller start");
    wait_for("both Online", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Online" && ctrl.status().controller_state == "Online"
    });
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    host.send(EngineCmd::ConsentAccept { remember: true })
        .expect("accept");
    wait_for("both Connected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Connected" && ctrl.status().controller_state == "Connected"
    });

    // Quit the controller "app" mid-session (the shell-window close path:
    // engine shutdown, not the Disconnect command).
    let started = Instant::now();
    ctrl.shutdown();
    // The host must learn about it promptly via the goodbye — well before
    // any ICE-failure or timeout path (connect timeout is 10 s).
    wait_for("host Disconnected after controller quit", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "Disconnected"
    });
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_secs(5),
        "peer goodbye must beat failure detection, took {elapsed:?}"
    );
    let host_cause = host_log.iter().find_map(|event| match event {
        EngineEvent::SessionEnded { cause, .. } => Some(cause.clone()),
        _ => None,
    });
    assert!(
        host_cause.as_deref().is_some_and(|c| c.contains("Peer")),
        "host ended via the peer goodbye, got {host_cause:?}"
    );
    host.shutdown();
}

/// One-press Control (0.6.3): `Connect` with the controller role down
/// starts the role and defers the connect to the Online edge — no
/// "enable it first" step, no error. The host sees the consent prompt.
#[test]
fn connect_from_idle_is_one_press() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    host.send(EngineCmd::HostStart).expect("host start");
    wait_for("host Online", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "Online"
    });

    // No ControllerStart first — the connect alone must carry the flow.
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "ConsentPrompted"
            && ctrl.status().controller_state == "Requesting"
    });
    assert!(
        !ctrl_log
            .iter()
            .any(|event| matches!(event, EngineEvent::Error { .. })),
        "one-press connect must not error, got {ctrl_log:?}"
    );

    host.shutdown();
    ctrl.shutdown();
}

/// Always-ready (0.6.3): starting an already-online controller role is
/// an idempotent no-op, not an illegal-transition error — the app sends
/// ControllerStart unconditionally at launch.
#[test]
fn controller_start_while_online_is_a_noop() {
    let hub = SignalingHub::new();
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut log = Vec::new();

    ctrl.send(EngineCmd::ControllerStart).expect("start");
    wait_for("controller Online", deadline, || {
        collect(&ctrl_events, &mut log);
        ctrl.status().controller_state == "Online"
    });
    ctrl.send(EngineCmd::ControllerStart).expect("re-start");
    wait_for("noop info", deadline, || {
        collect(&ctrl_events, &mut log);
        log.iter()
            .any(|event| matches!(event, EngineEvent::Info { message } if message.contains("already online")))
    });
    assert!(
        !log.iter()
            .any(|event| matches!(event, EngineEvent::Error { .. })),
        "re-start must not error, got {log:?}"
    );
    assert_eq!(ctrl.status().controller_state, "Online");
    ctrl.shutdown();
}

/// Liveness flag (2026-10-28 "engine stopped" incident): the handle
/// reports alive while the engine thread runs and dead after a clean
/// shutdown — the app layer respawns on this instead of erroring forever.
#[test]
fn engine_handle_reports_liveness_across_shutdown() {
    let hub = SignalingHub::new();
    let (mut host, _events) = spawn_engine(&hub, HOST_DEVICE);
    assert!(host.is_alive(), "fresh engine must report alive");
    host.send(EngineCmd::HostStart).expect("host start");
    let deadline = Instant::now() + Duration::from_secs(30);
    wait_for("host Online", deadline, || {
        host.status().host_state == "Online"
    });
    assert!(host.is_alive(), "running engine must report alive");
    // Shutdown consumes the handle; drive it through the send-failure
    // path the app layer sees afterwards: spawn a second engine, shut it
    // down, and confirm the flag flips within the join window.
    let (mut other, _other_events) = spawn_engine(&hub, CTRL_DEVICE);
    assert!(other.is_alive());
    other.shutdown();
    assert!(!other.is_alive(), "shutdown must clear liveness");
    host.shutdown();
}

/// Chat over the wire (2026-10-28 crash fix regression pin): the very
/// first in-session chat message used to PANIC the engine thread — the
/// `chat` data channel was never part of the negotiated channel set, so
/// sending on `Channel::Chat` indexed a nonexistent transport slot
/// (index 4 into 4). Chat now rides the control channel; this test is
/// the two-engine proof it flows.
#[test]
fn chat_message_flows_over_the_wire_without_killing_the_engine() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    host.send(EngineCmd::HostStart).expect("host start");
    ctrl.send(EngineCmd::ControllerStart).expect("ctrl start");
    wait_for("both Online", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Online" && ctrl.status().controller_state == "Online"
    });

    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    host.send(EngineCmd::ConsentAccept { remember: false })
        .expect("accept");
    wait_for("both Connected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Connected" && ctrl.status().controller_state == "Connected"
    });

    // THE regression: this exact command killed the engine pre-fix.
    ctrl.send(EngineCmd::ChatSend {
        body: "hello over the wire".to_owned(),
        agent: false,
    })
    .expect("chat send");
    wait_for("host received chat", deadline, || {
        collect(&host_events, &mut host_log);
        host_log.iter().any(|event| {
            matches!(
                event,
                EngineEvent::ChatReceived { body, .. } if body == "hello over the wire"
            )
        })
    });
    // The controller engine must still be alive and responsive — the
    // pre-fix panic killed the thread right here.
    assert!(ctrl.is_alive(), "chat send must not kill the engine");
    ctrl.send(EngineCmd::Disconnect).expect("disconnect");
    wait_for("both Disconnected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Disconnected"
            && ctrl.status().controller_state == "Disconnected"
    });
    host.shutdown();
    ctrl.shutdown();
}

/// Agent session (chat-only connect): `Connect { agent: true }`
/// establishes the same session, but the controller runs viewer-less —
/// `viewer_suppressed` is armed from establishment, agent-flagged chat
/// still rides the wire (host sees sender "agent"), `ViewerShow`
/// attaches the visual to the SAME session, and session end resets the
/// suppression so the next visual connect starts clean.
#[test]
fn agent_session_runs_chat_only_and_attaches_the_viewer_on_demand() {
    let hub = SignalingHub::new();
    let (mut host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (mut ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();

    host.send(EngineCmd::HostStart).expect("host start");
    ctrl.send(EngineCmd::ControllerStart).expect("ctrl start");
    wait_for("both Online", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Online" && ctrl.status().controller_state == "Online"
    });

    // 1. Agent connect → normal consent chain → Connected.
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: true,
        account_prover: None,
    })
    .expect("agent connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    host.send(EngineCmd::ConsentAccept { remember: false })
        .expect("accept");
    wait_for("both Connected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Connected" && ctrl.status().controller_state == "Connected"
    });

    // 2. Chat-only: suppression armed from establishment (no viewer
    //    pipeline even attempted — this test mode has none anyway, the
    //    flag is the contract).
    wait_for("viewer suppressed", deadline, || {
        ctrl.status().viewer_suppressed
    });
    assert!(ctrl.status().session_agent);

    // 2b. The establishment `Hello` carried VIDEO_SUPPRESSED: the host
    //     sees the chat-only request and keeps streaming off.
    wait_for("host streaming suppressed", deadline, || {
        host.status().streaming_suppressed
    });

    // 3. Agent-flagged chat rides the same session: the host receives
    //    it with the wire sender "agent" (its assistant's wake turn).
    ctrl.send(EngineCmd::ChatSend {
        body: "clean temp files".to_owned(),
        agent: true,
    })
    .expect("agent chat send");
    wait_for("host received agent chat", deadline, || {
        collect(&host_events, &mut host_log);
        host_log.iter().any(|event| {
            matches!(
                event,
                EngineEvent::ChatReceived { sender, body, .. }
                    if sender == "agent" && body == "clean temp files"
            )
        })
    });
    assert!(ctrl.is_alive(), "agent chat must not kill the engine");

    // 4. Show the screen: same session stays Connected, suppression
    //    clears (the reconcile starts the pipeline when there is one),
    //    and the refreshed `Hello` flips the host back to streaming.
    ctrl.send(EngineCmd::ViewerShow).expect("viewer show");
    wait_for("viewer attached", deadline, || {
        !ctrl.status().viewer_suppressed
    });
    assert_eq!(ctrl.status().controller_state, "Connected");
    wait_for("host streaming resumed", deadline, || {
        !host.status().streaming_suppressed
    });

    // 4b. Hide the screen: chat-only again, session stays, host stops
    //     streaming (the bit goes back out in another `Hello`).
    ctrl.send(EngineCmd::ViewerHide).expect("viewer hide");
    wait_for("viewer detached", deadline, || {
        ctrl.status().viewer_suppressed
    });
    assert_eq!(ctrl.status().controller_state, "Connected");
    wait_for("host streaming suppressed again", deadline, || {
        host.status().streaming_suppressed
    });

    // 5. ViewerShow with no live session is a typed error, not a crash.
    ctrl.send(EngineCmd::Disconnect).expect("disconnect");
    wait_for("both Disconnected", deadline, || {
        collect(&host_events, &mut host_log);
        collect(&ctrl_events, &mut ctrl_log);
        host.status().host_state == "Disconnected"
            && ctrl.status().controller_state == "Disconnected"
    });
    // Session end resets the mode so the next visual connect is visual.
    assert!(!ctrl.status().viewer_suppressed);
    assert!(!ctrl.status().session_agent);
    assert!(!host.status().streaming_suppressed);

    host.shutdown();
    ctrl.shutdown();
}

/// Wall-clock milliseconds (Unix epoch), as the app layer reads it.
fn wall_now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Start both engines and wait until each role is Online.
fn online_pair() -> (
    engine::EngineHandle,
    std::sync::mpsc::Receiver<EngineEvent>,
    engine::EngineHandle,
    std::sync::mpsc::Receiver<EngineEvent>,
    Instant,
) {
    let hub = SignalingHub::new();
    let (host, host_events) = spawn_engine(&hub, HOST_DEVICE);
    let (ctrl, ctrl_events) = spawn_engine(&hub, CTRL_DEVICE);
    let deadline = Instant::now() + Duration::from_secs(60);
    let mut host_log = Vec::new();
    let mut ctrl_log = Vec::new();
    host.send(EngineCmd::HostStart).expect("host start");
    wait_for("host Online", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "Online"
    });
    ctrl.send(EngineCmd::ControllerStart)
        .expect("controller start");
    wait_for("controller Online", deadline, || {
        collect(&ctrl_events, &mut ctrl_log);
        ctrl.status().controller_state == "Online"
    });
    (host, host_events, ctrl, ctrl_events, deadline)
}

/// Everything the host's consent handler receives for the one request.
type ConsentFields = (
    String,
    String,
    String,
    Option<String>,
    Option<protocol::signaling::AccountProof>,
);

fn consent_fields(sink: &[EngineEvent]) -> ConsentFields {
    sink.iter()
        .rev()
        .find_map(|event| match event {
            EngineEvent::ConsentRequested {
                controller_device_id,
                session_id,
                message_id,
                pairing_proof_hex,
                account_proof,
                ..
            } => Some((
                controller_device_id.clone(),
                session_id.clone(),
                message_id.clone(),
                pairing_proof_hex.clone(),
                account_proof.clone(),
            )),
            _ => None,
        })
        .expect("a consent request")
}

/// ADR-013 P2 / ADR-019: an account proof stamped by a controller through
/// the REAL engine path (command → node → observer → event) verifies with
/// the exact fields the host's consent handler uses. Until 2026-11-29 no
/// test joined the two sides, and on real machines the check failed: the
/// node stamped the proof with its own start-relative time.
#[test]
fn an_account_proof_from_the_controller_verifies_at_the_host() {
    let (mut host, host_events, mut ctrl, _ctrl_events, deadline) = online_pair();
    let mut host_log = Vec::new();

    let identity = modelswarm_identity::InstallationIdentity::generate();
    let signing = identity.clone();
    let prover = std::sync::Arc::new(node_runtime::account_proof::AccountProver::new(
        identity.installation_id(),
        identity.pub_key_b58(),
        std::sync::Arc::new(move |domain: &str| {
            let mut hex = String::with_capacity(128);
            for byte in signing.sign_raw(domain.as_bytes()).to_bytes() {
                use std::fmt::Write as _;
                let _ = write!(hex, "{byte:02x}");
            }
            Ok(hex)
        }),
    ));
    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: None,
        requester_name: None,
        agent: false,
        account_prover: Some(prover),
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    let (controller, session_id, message_id, pairing_proof_hex, proof) = consent_fields(&host_log);
    assert!(pairing_proof_hex.is_none());
    let proof = proof.expect("the request carried an account proof");
    assert_eq!(
        (proof.installation_id.clone(), proof.pub_key_b58.clone()),
        (identity.installation_id(), identity.pub_key_b58())
    );
    assert!(
        node_runtime::account_proof::verify_account_proof(
            Some(&proof),
            &controller,
            HOST_DEVICE,
            &session_id,
            &message_id,
            wall_now_ms(),
        ),
        "the host must verify the proof with the fields it received"
    );
    // And nothing else: another host, another session, another message.
    assert!(!node_runtime::account_proof::verify_account_proof(
        Some(&proof),
        &controller,
        "some-other-host",
        &session_id,
        &message_id,
        wall_now_ms(),
    ));
    assert!(!node_runtime::account_proof::verify_account_proof(
        Some(&proof),
        &controller,
        HOST_DEVICE,
        &session_id,
        "another-message",
        wall_now_ms(),
    ));

    host.shutdown();
    ctrl.shutdown();
}

/// ADR-006: the pairing proof makes the same trip. It carried the same
/// clock bug (stamped with node time, checked against the wall clock), so
/// on real machines a trusted machine's proof never verified and it was
/// asked again on every connect.
#[test]
fn a_pairing_proof_from_the_controller_verifies_at_the_host() {
    let (mut host, host_events, mut ctrl, _ctrl_events, deadline) = online_pair();
    let mut host_log = Vec::new();
    let secret = "ab".repeat(32);

    ctrl.send(EngineCmd::Connect {
        code: HOST_DEVICE.to_owned(),
        pairing_secret: Some(remote_desktop_app_lib::chat::PairingSecret(secret.clone())),
        requester_name: None,
        agent: false,
        account_prover: None,
    })
    .expect("connect");
    wait_for("consent prompt", deadline, || {
        collect(&host_events, &mut host_log);
        host.status().host_state == "ConsentPrompted"
    });
    let (controller, session_id, message_id, pairing_proof_hex, account_proof) =
        consent_fields(&host_log);
    assert!(account_proof.is_none());
    let proof_hex = pairing_proof_hex.expect("the request carried a pairing proof");
    assert!(
        node_runtime::pairing_proof::verify_pairing_proof(
            &secret,
            &controller,
            HOST_DEVICE,
            &session_id,
            &message_id,
            Some(&proof_hex),
            wall_now_ms(),
        ),
        "the host must verify the proof with the fields it received"
    );
    assert!(
        !node_runtime::pairing_proof::verify_pairing_proof(
            &"cd".repeat(32),
            &controller,
            HOST_DEVICE,
            &session_id,
            &message_id,
            Some(&proof_hex),
            wall_now_ms(),
        ),
        "another secret's copy does not verify"
    );

    host.shutdown();
    ctrl.shutdown();
}
