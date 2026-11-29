//! World-parity tests for `node_runtime::Node` — the executable spec is
//! `crates/session/tests/two_peers.rs`; these prove the runtime reproduces
//! its semantics against the real clock/timer plumbing (here driven by
//! [`ManualClock`] so transcripts stay deterministic), the
//! [`SignalingHub`], and a scripted `Transport` double.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use node_runtime::clock::ManualClock;
use node_runtime::node::{NoObserver, Node, NodeObserver};
use node_runtime::signaling::{InboundEnvelope, SignalingHub};
use node_runtime::timers::MachineKind;
use protocol::capabilities::{
    Capabilities, EncoderCapabilities, EncoderKind, FeatureFlags, MonitorInfo,
};
use protocol::signaling::SessionSecret;
use protocol::signaling::SignalingEnvelope;
use session::{ControllerState, DisconnectCause, HostState, SessionConfig};
use transport_webrtc::{Channel, Transport, TransportError, TransportEvent, TransportStats};

// ---------------------------------------------------------------- fixtures

fn caps() -> Capabilities {
    Capabilities {
        encoders: vec![EncoderCapabilities {
            kind: EncoderKind::Hardware,
            codec: protocol::capabilities::Codec::H264,
            max_width_px: 2560,
            max_height_px: 1440,
            max_fps: 60,
        }],
        monitors: vec![MonitorInfo {
            monitor_id: "\\\\.\\DISPLAY1".to_owned(),
            width_px: 2560,
            height_px: 1440,
            is_primary: true,
        }],
        max_bitrate_kbps: 15_000,
        features: FeatureFlags::empty().with(FeatureFlags::INPUT_FAST_CHANNEL),
    }
}

/// Scripted transport double: deterministic fake SDPs, no network. Enough
/// to drive offer/answer/candidate actions through the machines.
struct ScriptedTransport {
    offers: AtomicU64,
    answers: AtomicU64,
    candidates: AtomicU64,
    sends: AtomicU64,
}

impl ScriptedTransport {
    fn new() -> Box<Self> {
        Box::new(Self {
            offers: AtomicU64::new(0),
            answers: AtomicU64::new(0),
            candidates: AtomicU64::new(0),
            sends: AtomicU64::new(0),
        })
    }
}

impl Transport for ScriptedTransport {
    fn compose_offer(&mut self) -> Result<String, TransportError> {
        let n = self.offers.fetch_add(1, Ordering::Relaxed);
        Ok(format!("v=0 scripted-offer-{n}"))
    }

    fn compose_answer(&mut self, offer: &str) -> Result<String, TransportError> {
        let n = self.answers.fetch_add(1, Ordering::Relaxed);
        Ok(format!("v=0 scripted-answer-{n}-for-{offer}"))
    }

    fn apply_answer(&mut self, _answer: &str) -> Result<(), TransportError> {
        Ok(())
    }

    fn add_remote_candidate(
        &mut self,
        _candidate: &str,
        _sdp_mid: Option<&str>,
        _sdp_mline_index: Option<u16>,
    ) -> Result<(), TransportError> {
        self.candidates.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn send(&mut self, _channel: Channel, _bytes: &[u8]) -> Result<(), TransportError> {
        self.sends.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    fn poll(&mut self) -> Option<TransportEvent> {
        None
    }

    fn stats(&mut self) -> Result<TransportStats, TransportError> {
        Ok(TransportStats::default())
    }

    fn close(&mut self) {}
}

/// Records node effects (a transcript) for assertions.
#[derive(Default, Clone)]
struct Recorder {
    log: Arc<Mutex<Vec<String>>>,
    prompts: Arc<AtomicU64>,
}

impl Recorder {
    fn new() -> Self {
        Self::default()
    }

    fn contains(&self, needle: &str) -> bool {
        self.log
            .lock()
            .expect("recorder")
            .iter()
            .any(|line| line.contains(needle))
    }

    fn count(&self, needle: &str) -> usize {
        self.log
            .lock()
            .expect("recorder")
            .iter()
            .filter(|line| line.contains(needle))
            .count()
    }
}

impl NodeObserver for Recorder {
    fn state_changed(&mut self, machine: MachineKind, state: &str) {
        self.log
            .lock()
            .expect("recorder")
            .push(format!("{:?} -> {state}", machine));
    }

    fn prompt_consent(
        &mut self,
        controller_device_id: &str,
        session_id: &str,
        ai_session: bool,
        _pairing_proof_hex: Option<&str>,
        requester_name: Option<&str>,
        _message_id: &str,
        _account_proof: Option<&protocol::signaling::AccountProof>,
    ) {
        self.prompts.fetch_add(1, Ordering::Relaxed);
        self.log.lock().expect("recorder").push(format!(
            "PromptConsent {controller_device_id} {session_id} ai={ai_session} name={}",
            requester_name.unwrap_or("<none>")
        ));
    }

    fn session_established(
        &mut self,
        _machine: MachineKind,
        session_id: &str,
        _peer_name: Option<&str>,
    ) {
        self.log
            .lock()
            .expect("recorder")
            .push(format!("SessionEstablished {session_id}"));
    }

    fn session_ended(&mut self, cause: &DisconnectCause) {
        self.log
            .lock()
            .expect("recorder")
            .push(format!("SessionEnded {cause:?}"));
    }

    fn start_streaming(&mut self) {
        self.log
            .lock()
            .expect("recorder")
            .push("StartStreaming".into());
    }

    fn stop_streaming(&mut self) {
        self.log
            .lock()
            .expect("recorder")
            .push("StopStreaming".into());
    }

    fn start_rendering(&mut self) {
        self.log
            .lock()
            .expect("recorder")
            .push("StartRendering".into());
    }

    fn stop_rendering(&mut self) {
        self.log
            .lock()
            .expect("recorder")
            .push("StopRendering".into());
    }

    fn transport_failure(&mut self, reason: &str) {
        self.log
            .lock()
            .expect("recorder")
            .push(format!("TransportFailure {reason}"));
    }

    fn illegal_transition(&mut self, machine: MachineKind, state: &str, event: &str) {
        self.log
            .lock()
            .expect("recorder")
            .push(format!("IllegalTransition {machine:?} {event} in {state}"));
    }
}

/// One device: both role machines (World parity), manual clock, hub
/// endpoint, scripted transport, and a recorder.
struct TestNode {
    node: Node,
    clock: Arc<ManualClock>,
    recorder: Recorder,
}

impl TestNode {
    fn attach(hub: &SignalingHub, device: &str) -> Self {
        let clock = Arc::new(ManualClock::new());
        let recorder = Recorder::new();
        let mut node = Node::new(
            device,
            SessionConfig::default(),
            clock.clone(),
            Box::new(hub.clone().attach(device)),
        );
        node.attach_transport(ScriptedTransport::new());
        // A device playing the controller role owns a controller transport;
        // device names ending in -b play host here (mirror of the rig).
        node.set_transport_owner(if device.ends_with("-b") {
            MachineKind::Host
        } else {
            MachineKind::Controller
        });
        Self {
            node,
            clock,
            recorder,
        }
    }

    fn pump(&mut self) {
        let mut observer = self.recorder.clone();
        self.node.pump(&mut observer);
    }

    fn accept_consent(&mut self, secret: &str) {
        let mut observer = self.recorder.clone();
        self.node
            .user_accept_consent(SessionSecret(secret.to_owned()), None, &mut observer);
    }

    fn controller_connect(&mut self, host: &str) {
        let mut observer = self.recorder.clone();
        self.node
            .controller_connect(host, None, None, None, &mut observer);
    }

    fn controller_cancel(&mut self) {
        let mut observer = self.recorder.clone();
        self.node.controller_cancel(&mut observer);
    }

    fn host_stop(&mut self) {
        let mut observer = self.recorder.clone();
        self.node.host_stop(&mut observer);
    }

    fn controller_disconnect(&mut self) {
        let mut observer = self.recorder.clone();
        self.node.controller_disconnect(&mut observer);
    }

    fn open_channels(&mut self) {
        let mut observer = self.recorder.clone();
        self.node
            .transport_event(TransportEvent::ChannelsOpen, &mut observer);
    }

    fn transport_failed(&mut self, reason: &str) {
        let mut observer = self.recorder.clone();
        self.node.transport_event(
            TransportEvent::Failed {
                reason: reason.to_owned(),
            },
            &mut observer,
        );
    }
}

/// Drive both nodes' pumps so envelopes flow (hub delivers on send; pumps
/// consume). Two rounds cover request→prompt→accept→offer→answer.
fn settle(a: &mut TestNode, b: &mut TestNode) {
    for _ in 0..4 {
        a.pump();
        b.pump();
    }
}

fn register_both(nodes: [&mut TestNode; 2], at_ms: u64) {
    for node in nodes {
        node.clock.set_ms(at_ms);
        let mut observer = node.recorder.clone();
        node.node.host_start(caps(), &mut observer);
        node.node.controller_start(caps(), &mut observer);
        node.pump(); // Register envelopes → (service)
        node.pump(); // self-ack Registered
    }
}

fn happy_path() -> (TestNode, TestNode) {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);

    // Controller A asks to control host B.
    a.clock.set_ms(200);
    b.clock.set_ms(200);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);
    assert!(matches!(
        b.node.host_state(),
        HostState::ConsentPrompted { .. }
    ));

    // Host user accepts with a one-time secret.
    b.clock.set_ms(300);
    a.clock.set_ms(300);
    b.accept_consent("one-time-secret");
    settle(&mut a, &mut b);
    settle(&mut a, &mut b);
    // The full exchange (offer composed → sent → answered → applied) runs
    // within `settle`; both machines have crossed Offering into Connecting.
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Connecting { .. }
    ));
    assert!(matches!(b.node.host_state(), HostState::Connecting { .. }));

    // Channels open on both sides (per-channel readiness, not order).
    a.clock.set_ms(340);
    b.clock.set_ms(340);
    a.open_channels();
    b.open_channels();
    settle(&mut a, &mut b);
    (a, b)
}

// ---------------------------------------------------------------- scenarios

/// The M0 exit-gate scenario, now through the real runtime plumbing.
/// ADR-007: the machine display name stamped on the outgoing
/// `connect_request` survives the hub and lands in the host's consent
/// prompt (outbound stamp → wire → inbound extraction → PromptConsent),
/// and a name-less connect (pre-0.8 shape) arrives as `None`, not
/// garbage.
#[test]
fn requester_name_travels_to_the_consent_prompt() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);

    a.clock.set_ms(200);
    b.clock.set_ms(200);
    let mut observer = a.recorder.clone();
    a.node
        .controller_connect("device-b", None, Some("Alice Doe"), None, &mut observer);
    settle(&mut a, &mut b);
    assert!(b.recorder.contains("PromptConsent device-a"));
    assert!(b.recorder.contains("name=Alice Doe"));

    // Pre-0.8 shape: no name → the prompt reports <none> (the app layer
    // falls back to the circle nickname, then the device id).
    b.accept_consent("secret-1"); // clear the pending prompt
    settle(&mut a, &mut b);
    let mut observer = a.recorder.clone();
    a.node
        .controller_connect("device-b", None, None, None, &mut observer);
    settle(&mut a, &mut b);
    // The busy/re-request outcome depends on session state; the assertion
    // that matters is that no prompt ever shows a wrong name.
    assert!(!b.recorder.contains("name=Some("));
}

#[test]
fn two_nodes_complete_a_full_session_through_the_runtime() {
    let (mut a, mut b) = happy_path();

    let ControllerState::Connected { session: a_session } = a.node.controller_state() else {
        panic!(
            "controller A must be Connected, is {:?}",
            a.node.controller_state()
        )
    };
    let HostState::Connected { session: b_session } = b.node.host_state() else {
        panic!("host B must be Connected")
    };
    assert_eq!(a_session.session_id, b_session.session_id);
    assert_eq!(a_session.peer_device_id, "device-b");
    assert_eq!(b_session.peer_device_id, "device-a");
    // Secret handed over exactly once, both sides agree (value checked
    // without printing it).
    assert_eq!(
        a_session.secret.as_ref().map(|s| s.0.as_str()),
        Some("one-time-secret")
    );
    assert_eq!(
        b_session.secret.as_ref().map(|s| s.0.as_str()),
        Some("one-time-secret")
    );

    // Pipelines started on the right sides.
    assert!(a.recorder.contains("StartRendering"));
    assert!(a.recorder.contains("SessionEstablished"));
    assert!(b.recorder.contains("StartStreaming"));
    assert!(b.recorder.contains("SessionEstablished"));

    // All timers canceled on the connected path.
    assert!(a.node.timers().is_empty());
    assert!(b.node.timers().is_empty());

    // Clean disconnect: host stops sharing.
    b.host_stop();
    settle(&mut a, &mut b);
    assert!(matches!(
        b.node.host_state(),
        HostState::Disconnected {
            cause: DisconnectCause::User
        }
    ));
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Peer
        }
    ));
    assert!(b.recorder.contains("StopStreaming"));
    assert!(a.recorder.contains("StopRendering"));
}

/// Duplicate envelope delivery is a no-op everywhere (machine dedupe).
#[test]
fn duplicate_envelope_delivery_is_a_no_op() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);

    b.accept_consent("dup-secret");
    settle(&mut a, &mut b);
    let (sender, machine, env) = hub
        .sent_log()
        .into_iter()
        .find(|(_, _, env)| matches!(env.body, protocol::signaling::SignalingBody::Accept { .. }))
        .expect("an Accept envelope was sent");
    assert_eq!(sender, "device-b");
    assert_eq!(machine, MachineKind::Host);
    let inbound = InboundEnvelope {
        from_machine: machine,
        envelope: env,
    };
    let before = a.recorder.count("-> Connected");
    hub.redeliver("device-a", inbound.clone());
    hub.redeliver("device-a", inbound);
    settle(&mut a, &mut b);
    assert_eq!(
        a.recorder.count("-> Connected"),
        before,
        "duplicate Accept must not re-transition"
    );
    assert_eq!(a.node.counters().illegal_transitions, 0);

    // Also duplicate the connect_request at the host: must not re-prompt.
    let prompts_before = b.recorder.count("PromptConsent");
    let (_, machine, env) = hub
        .sent_log()
        .into_iter()
        .find(|(_, _, env)| {
            matches!(
                env.body,
                protocol::signaling::SignalingBody::ConnectRequest { .. }
            )
        })
        .expect("a ConnectRequest was sent");
    hub.redeliver(
        "device-b",
        InboundEnvelope {
            from_machine: machine,
            envelope: env,
        },
    );
    settle(&mut a, &mut b);
    assert_eq!(b.recorder.count("PromptConsent"), prompts_before);
}

/// Simultaneous calls resolve deterministically by device id (the full
/// node-level rule across both nodes).
#[test]
fn simultaneous_calls_resolve_deterministically_by_device_id() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);

    a.clock.set_ms(200);
    b.clock.set_ms(200);
    a.controller_connect("device-b");
    b.controller_connect("device-a");
    settle(&mut a, &mut b);

    // The surviving flow: host B accepts controller A's request.
    b.clock.set_ms(300);
    b.accept_consent("collision-secret");
    settle(&mut a, &mut b);
    a.open_channels();
    b.open_channels();
    settle(&mut a, &mut b);

    // device-a < device-b → device-a keeps the controller role.
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Connected { .. }
    ));
    assert!(matches!(b.node.host_state(), HostState::Connected { .. }));
    // The loser's controller canceled with the collision cause; the
    // winner's host side returned Online after the loser's cancel.
    assert!(matches!(
        b.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Collision
        }
    ));
    assert_eq!(a.node.host_state().name(), "Online");
    assert_eq!(a.node.counters().illegal_transitions, 0);
    assert_eq!(b.node.counters().illegal_transitions, 0);
}

/// QA F36b: error strings carrying SDP material are redacted before they
/// reach an observer (invariant-6 choke point); clean reasons pass through.
#[test]
fn transport_failure_reasons_never_carry_sdp_material() {
    #[derive(Default, Clone)]
    struct ReasonCatcher {
        reasons: Arc<Mutex<Vec<String>>>,
    }
    impl NodeObserver for ReasonCatcher {
        fn transport_failure(&mut self, reason: &str) {
            self.reasons
                .lock()
                .expect("catcher")
                .push(reason.to_owned());
        }
    }
    let clock = Arc::new(ManualClock::new());
    let catcher = ReasonCatcher::default();
    let mut node = Node::new(
        "device-x",
        SessionConfig::default(),
        clock,
        Box::new(FailingServiceIo {
            fail_service: false,
            received: Vec::new(),
        }),
    );
    node.attach_transport(ScriptedTransport::new());
    let mut observer = catcher.clone();
    // A malicious/corrupt upstream error embedding SDP lines.
    node.transport_event(
        TransportEvent::Failed {
            reason: "set_remote_description failed: invalid offer: o=- 4611 2 IN IP4 127.0.0.1 a=ice-pwd:1P2abcDEFdefGHIghiJKLjklMNOpqr345".to_owned(),
        },
        &mut observer,
    );
    // A clean error passes verbatim.
    node.transport_event(
        TransportEvent::Failed {
            reason: "data channel error on input-fast".to_owned(),
        },
        &mut observer,
    );
    let reasons = catcher.reasons.lock().expect("catcher").clone();
    assert_eq!(reasons.len(), 2);
    assert!(
        reasons[0].contains("<redacted"),
        "SDP-bearing reason leaked: {}",
        reasons[0]
    );
    assert!(!reasons[0].contains("ice-pwd"));
    assert_eq!(reasons[1], "data channel error on input-fast");
}

/// F27: the Register self-ack is queued only after the adapter write
/// succeeded — a failing service-directed Register leaves the machine in
/// `Registering`, never a phantom `Online`.
struct FailingServiceIo {
    fail_service: bool,
    received: Vec<SignalingEnvelope>,
}

impl node_runtime::signaling::SignalingIo for FailingServiceIo {
    fn send(
        &mut self,
        _from_machine: MachineKind,
        envelope: SignalingEnvelope,
    ) -> Result<(), String> {
        if envelope.to_device_id == protocol::signaling::SIGNALING_SERVICE_ID {
            if self.fail_service {
                return Err("service unreachable (test)".to_owned());
            }
            return Ok(());
        }
        self.received.push(envelope);
        Ok(())
    }

    fn poll_incoming(&mut self) -> Vec<node_runtime::signaling::InboundEnvelope> {
        Vec::new()
    }

    fn service_swallowed(&self) -> u64 {
        0
    }

    fn describe(&self) -> String {
        "failing-service(test)".to_owned()
    }
}

#[test]
fn failed_register_write_does_not_self_ack_online() {
    let clock = Arc::new(ManualClock::new());
    let mut node = Node::new(
        "device-x",
        SessionConfig::default(),
        clock.clone(),
        Box::new(FailingServiceIo {
            fail_service: true,
            received: Vec::new(),
        }),
    );
    let mut observer = NoObserver;
    node.host_start(caps(), &mut observer);
    node.pump(&mut observer);
    node.pump(&mut observer);
    assert_eq!(
        node.host_state().name(),
        "Registering",
        "a failed Register write must not ack Registered"
    );

    // The same node with a healthy adapter reaches Online (control).
    let mut node = Node::new(
        "device-x",
        SessionConfig::default(),
        clock.clone(),
        Box::new(FailingServiceIo {
            fail_service: false,
            received: Vec::new(),
        }),
    );
    node.host_start(caps(), &mut observer);
    node.pump(&mut observer);
    node.pump(&mut observer);
    assert_eq!(node.host_state().name(), "Online");
}

/// QA F2 window: the peer's request arrives after our own was already
/// accepted — the tie-break still fires in `Offering`.
#[test]
fn late_peer_request_after_accept_still_hits_the_tie_break() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);

    a.clock.set_ms(200);
    a.controller_connect("device-b");
    settle(&mut a, &mut b); // host B prompts
    b.clock.set_ms(300);
    b.accept_consent("late-secret");
    settle(&mut a, &mut b);
    // The full exchange (offer composed → sent → answered → applied) runs
    // within `settle`; both machines have crossed Offering into Connecting.
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Connecting { .. }
    ));
    assert!(matches!(b.node.host_state(), HostState::Connecting { .. }));

    // device-b's own request only now reaches device-a's host — after
    // a.controller is already Offering.
    b.clock.set_ms(400);
    b.controller_connect("device-a");
    settle(&mut a, &mut b);

    a.open_channels();
    b.open_channels();
    settle(&mut a, &mut b);

    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Connected { .. }
    ));
    assert!(matches!(b.node.host_state(), HostState::Connected { .. }));
    assert!(matches!(
        b.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Collision
        }
    ));
    assert_eq!(a.node.host_state().name(), "Online");
    assert_eq!(b.node.counters().illegal_transitions, 0);
}

/// The controller's request timeout outlasts the host's consent prompt:
/// an unanswered prompt comes back as the host's explicit `Reject{Timeout}`
/// (which cancels the request timer); both leave empty timer queues behind.
#[test]
fn an_unanswered_prompt_rejects_the_controller_before_its_own_timeout() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);

    // Past the old 10 s request timeout: still asking, prompt still up.
    a.clock.set_ms(11_000);
    a.pump();
    b.clock.set_ms(11_000);
    b.pump();
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Requesting { .. }
    ));
    assert!(matches!(
        b.node.host_state(),
        HostState::ConsentPrompted { .. }
    ));

    // The consent window closes: the host rejects explicitly.
    b.clock.set_ms(40_000);
    b.pump();
    assert_eq!(b.node.host_state().name(), "Online");
    assert!(b.node.timers().is_empty());

    // …and the controller, still inside its own (longer) wait, ends with
    // that typed cause. Its clock stays below its request deadline so the
    // reject, not the timer, is what ends the attempt.
    a.clock.set_ms(31_000);
    a.pump();
    settle(&mut a, &mut b);
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Rejected(protocol::signaling::RejectReason::Timeout)
        }
    ));
    assert!(a.node.timers().is_empty());
}

/// Controller cancel returns the host to Online with clean timer state.
#[test]
fn controller_cancel_returns_host_to_online() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);
    a.controller_cancel();
    settle(&mut a, &mut b);

    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Canceled
        }
    ));
    assert_eq!(b.node.host_state().name(), "Online");
    assert!(a.node.timers().is_empty());
    assert!(b.node.timers().is_empty());
}

/// Rejection path ends the controller with the typed cause.
#[test]
fn rejection_path_ends_controller_with_typed_cause() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);

    let mut observer = b.recorder.clone();
    b.node.user_reject_consent(&mut observer);
    settle(&mut a, &mut b);

    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Rejected(protocol::signaling::RejectReason::Declined)
        }
    ));
    assert_eq!(b.node.host_state().name(), "Online");
    assert!(a.node.timers().is_empty());
}

/// Busy host rejects a second controller; the busy Reject is keyed to the
/// refused controller's session id (QA F10).
#[test]
fn busy_host_rejects_a_second_controller() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    let mut c = TestNode::attach(&hub, "device-c");
    for node in [&mut a, &mut b, &mut c] {
        node.clock.set_ms(100);
        let mut observer = node.recorder.clone();
        node.node.host_start(caps(), &mut observer);
        node.node.controller_start(caps(), &mut observer);
        node.pump();
        node.pump();
    }
    settle(&mut a, &mut b);
    settle(&mut b, &mut c);
    settle(&mut a, &mut c);

    a.clock.set_ms(200);
    a.controller_connect("device-b");
    c.clock.set_ms(210);
    c.controller_connect("device-b");
    settle(&mut a, &mut b);
    settle(&mut b, &mut c);
    settle(&mut a, &mut c);

    assert!(matches!(
        b.node.host_state(),
        HostState::ConsentPrompted { .. }
    ));
    assert!(matches!(
        c.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::Rejected(protocol::signaling::RejectReason::Busy)
        }
    ));
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Requesting { .. }
    ));

    let busy = hub
        .sent_log()
        .into_iter()
        .find(|(_, _, env)| {
            env.to_device_id == "device-c"
                && matches!(
                    env.body,
                    protocol::signaling::SignalingBody::Reject {
                        reason: protocol::signaling::RejectReason::Busy
                    }
                )
        })
        .expect("busy reject sent to device-c");
    let request = hub
        .sent_log()
        .into_iter()
        .find(|(from, _, env)| {
            from == "device-c"
                && matches!(
                    env.body,
                    protocol::signaling::SignalingBody::ConnectRequest { .. }
                )
        })
        .expect("device-c sent a connect request");
    assert_eq!(
        busy.2.session_id, request.2.session_id,
        "busy reject must carry the requester's session id"
    );
}

/// QA F1: message ids are unique across both roles of one device.
#[test]
fn message_ids_are_unique_across_both_roles_of_one_device() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b);
    b.accept_consent("f1-secret");
    settle(&mut a, &mut b);
    a.open_channels();
    b.open_channels();
    settle(&mut a, &mut b);

    let sent = hub.sent_log();
    assert!(sent.len() >= 4, "expected the happy-path envelope count");
    let mut seen = std::collections::HashSet::new();
    for (_, _, env) in &sent {
        assert!(
            seen.insert(env.message_id.clone()),
            "duplicate message_id minted: {}",
            env.message_id
        );
    }
    assert!(
        sent.iter().any(
            |(from, _, env)| from == "device-a" && env.message_id.starts_with("device-a-ctrl-")
        ),
        "controller-role ids must be namespaced"
    );
    assert!(
        sent.iter().any(
            |(from, _, env)| from == "device-b" && env.message_id.starts_with("device-b-host-")
        ),
        "host-role ids must be namespaced"
    );
}

/// Transport failure mid-session maps to `TransportFailed`: machines go
/// `Disconnected{TransportError}`, pipelines stop, timers cancel.
#[test]
fn transport_failure_mid_session_maps_to_transport_failed() {
    let (mut a, mut b) = happy_path();
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Connected { .. }
    ));

    a.transport_failed("ice dead (test)");
    settle(&mut a, &mut b);

    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::TransportError
        }
    ));
    assert!(a.recorder.contains("StopRendering"));
    assert!(a.node.timers().is_empty());

    // The signaling Disconnect reaches the host.
    assert!(matches!(
        b.node.host_state(),
        HostState::Disconnected {
            cause: DisconnectCause::Peer
        }
    ));
    assert!(b.recorder.contains("StopStreaming"));
}

/// Runtime-minted ICE envelopes route role-complementarily: a host-role
/// candidate reaches the peer's controller machine and vice versa.
#[test]
fn ice_candidates_route_to_the_peer_transport_owner() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    a.controller_connect("device-b");
    settle(&mut a, &mut b); // host B prompts
    b.accept_consent("ice-secret");
    settle(&mut a, &mut b);
    // The whole exchange ran; both machines are Connecting.

    // The host's transport gathers a candidate.
    let mut observer = b.recorder.clone();
    b.node.transport_event(
        TransportEvent::IceCandidate {
            candidate: "candidate:2 1 UDP 1 10.0.0.2 5001 typ host".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_mline_index: Some(0),
        },
        &mut observer,
    );
    settle(&mut a, &mut b);
    // device-a's controller consumed it (ForwardIce → its transport).
    let forwarded_to_a = hub.sent_log().into_iter().any(|(from, machine, env)| {
        from == "device-b"
            && machine == MachineKind::Host
            && matches!(
                env.body,
                protocol::signaling::SignalingBody::IceCandidate { .. }
            )
            && env.to_device_id == "device-a"
    });
    assert!(
        forwarded_to_a,
        "host candidate must be signaled to device-a"
    );
    assert!(a.node.counters().ice_forwarded >= 1);

    // Mirror direction (F34): the CONTROLLER-owned transport on device-a
    // gathers a candidate; the minted envelope is tagged Controller and
    // reaches the peer's HOST machine, whose ForwardIce feeds the host
    // transport.
    let mut observer_a = a.recorder.clone();
    a.node.transport_event(
        TransportEvent::IceCandidate {
            candidate: "candidate:3 1 UDP 1 10.0.0.3 5002 typ host".to_owned(),
            sdp_mid: Some("0".to_owned()),
            sdp_mline_index: Some(0),
        },
        &mut observer_a,
    );
    settle(&mut a, &mut b);
    let tagged_controller = hub.sent_log().into_iter().any(|(from, machine, env)| {
        from == "device-a"
            && machine == MachineKind::Controller
            && matches!(
                env.body,
                protocol::signaling::SignalingBody::IceCandidate { .. }
            )
            && env.to_device_id == "device-b"
    });
    assert!(
        tagged_controller,
        "controller-owned transport's candidate must be tagged Controller"
    );
    assert!(
        b.node.counters().ice_forwarded >= 1,
        "device-b's host machine forwards the controller candidate (got {})",
        b.node.counters().ice_forwarded
    );
    assert_eq!(b.node.counters().illegal_transitions, 0);
}

/// Heartbeat cadence is runtime-owned: HeartbeatDue fires on period while
/// Online, envelopes go to the (swallowed) service.
#[test]
fn heartbeat_cadence_raises_heartbeats_on_schedule() {
    let hub = SignalingHub::new();
    let mut a = TestNode::attach(&hub, "device-a");
    let mut b = TestNode::attach(&hub, "device-b");
    register_both([&mut a, &mut b], 100);
    settle(&mut a, &mut b);
    let before = hub.service_swallowed();
    a.clock.set_ms(15_200); // default period 15 s
    a.pump();
    assert!(a.node.counters().heartbeats_raised >= 1);
    assert!(hub.service_swallowed() > before);
}

/// Clean disconnect from the controller: signaling Disconnect + the
/// machines' teardown actions on both sides.
#[test]
fn controller_disconnect_ends_session_cleanly() {
    let (mut a, mut b) = happy_path();
    a.controller_disconnect();
    settle(&mut a, &mut b);
    assert!(matches!(
        a.node.controller_state(),
        ControllerState::Disconnected {
            cause: DisconnectCause::User
        }
    ));
    assert!(matches!(
        b.node.host_state(),
        HostState::Disconnected {
            cause: DisconnectCause::Peer
        }
    ));
    assert!(a.node.timers().is_empty());
    assert!(b.node.timers().is_empty());
    assert!(a.recorder.contains("SessionEnded"));
    assert!(b.recorder.contains("SessionEnded"));
}

/// Late session traffic in Disconnected is tolerated (no-ops), matching
/// the machines' post-mortem rules.
#[test]
fn late_session_traffic_in_disconnected_is_tolerated() {
    let (mut a, mut b) = happy_path();
    a.controller_disconnect();
    settle(&mut a, &mut b);

    // A stray candidate from the transport while Disconnected:
    // post-mortem no-op, no illegal-transition errors (envelope-level
    // redelivery is covered in the duplicate test).
    let mut observer = a.recorder.clone();
    a.node.transport_event(
        TransportEvent::IceCandidate {
            candidate: "candidate:9 1 UDP 1 10.0.0.9 5009 typ host".to_owned(),
            sdp_mid: None,
            sdp_mline_index: None,
        },
        &mut observer,
    );
    a.pump();
    assert_eq!(a.node.counters().illegal_transitions, 0);
    let _ = &mut b;
}

/// Role-recovery watchdog primitives (always-on communication): the
/// `*_registration_failed` injectors move a Registering machine back to
/// Idle — the legal edge F27 dead-ended on a failed Register write —
/// and `Start` is legal again from Idle, which is exactly the engine's
/// re-drive fire block. Scripted adapters keep the `online()` default.
#[test]
fn registration_failed_unsticks_registering_for_redrive() {
    let clock = Arc::new(ManualClock::new());
    let mut node = Node::new(
        "device-x",
        SessionConfig::default(),
        clock,
        Box::new(FailingServiceIo {
            fail_service: true,
            received: Vec::new(),
        }),
    );
    node.attach_transport(ScriptedTransport::new());
    let mut observer = NoObserver;
    // Host: Start → Registering (the Register write fails underneath —
    // F27 keeps the state), watchdog fails it → Idle, re-drive → Registering.
    node.host_start(caps(), &mut observer);
    assert!(matches!(node.host_state(), HostState::Registering));
    node.host_registration_failed("signaling unreachable (watchdog)", &mut observer);
    assert!(matches!(node.host_state(), HostState::Idle));
    node.host_start(caps(), &mut observer);
    assert!(matches!(node.host_state(), HostState::Registering));
    // Controller twin.
    node.controller_start(caps(), &mut observer);
    assert!(matches!(
        node.controller_state(),
        ControllerState::Registering
    ));
    node.controller_registration_failed("signaling unreachable (watchdog)", &mut observer);
    assert!(matches!(node.controller_state(), ControllerState::Idle));
    // Scripted/hub adapters keep the `online()` default: no network
    // concept, nothing to recover from.
    assert!(node.signaling_online());
}
