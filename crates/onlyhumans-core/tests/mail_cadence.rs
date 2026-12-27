//! The node's hub traffic, timed against a stub of the hub on a loopback
//! port (`common::stub_hub`): what it asks for, how often, and what it does
//! when the hub says no. Pin deviation #12 (DeepMulti, the browser client)
//! — the hub bills every request, and its store ran out of a month's
//! allowance on exactly this traffic.
//!
//! These tests wait on real clocks (a tick is five seconds, a minute is
//! sixty), and a paused clock cannot stand in for them: the node reaches the
//! stub over a real socket. The two short ones run with the suite; the
//! minute-long ones are out of the default set — each says so, with the
//! command that runs it by name — and all of those together with
//!
//!   cargo test -p onlyhumans_core --test mail_cadence -- --ignored --nocapture
//!
//! What each boundary is exactly is the unit tests' to say (net.rs); what
//! the run loop DOES at those boundaries is these tests' to say.

mod common;

use common::stub_hub::{
    Call, StubHub, is_drain, is_drain_of, is_lookup_of, is_push, is_push_of, is_register,
    is_room_read, is_room_write, take_calls, wait_for_call,
};
use onlyhumans_core::hub::{HubClient, PushOutcome};
use onlyhumans_core::identity::Identity;
use onlyhumans_core::net::{BrowserAround, MAIL_FAST, MAIL_SLOW, NodeConfig, NodeEvent, spawn};
use onlyhumans_core::rooms::{self, Envelope};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

fn secs(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// A browser always around.
fn around() -> BrowserAround {
    Arc::new(|| true)
}

fn temp_dir(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("oh-hubtraffic-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    d
}

/// A word room of this run's own — never the public one.
fn word() -> String {
    format!("traffic-{}", std::process::id())
}

fn room_hex(word: &str) -> String {
    rooms::global_room_hex(&rooms::effective_gk(&[12u8; 32], Some(word)))
}

/// A node with no listener of its own, registered with no addresses: it can
/// never be dialled, so nothing it sends can bypass the stub's mailbox.
/// `founds` says whether it founds the room at once or waits for a record.
fn listenerless(name: &str, base: &str, founds: bool) -> NodeConfig {
    NodeConfig {
        data_dir: temp_dir(name),
        hub_base: Some(base.to_owned()),
        listen_quic: None,
        listen_tcp: None,
        mailbox_only: true,
        assume_host: founds,
        username: Some(name.to_owned()),
        passcode: Some(word()),
        gk: Some([12u8; 32]),
        ..Default::default()
    }
}

/// The next event `is` accepts, or None when none comes within `within`.
async fn maybe_event(
    rx: &mut mpsc::UnboundedReceiver<NodeEvent>,
    within: Duration,
    is: impl Fn(&NodeEvent) -> bool,
) -> Option<NodeEvent> {
    let deadline = Instant::now() + within;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return None;
        }
        match tokio::time::timeout(left, rx.recv()).await {
            Ok(Some(event)) => {
                if is(&event) {
                    return Some(event);
                }
            }
            _ => return None,
        }
    }
}

/// How many of `seen` are `is` and came after `since`.
fn count_since(seen: &[Call], since: Instant, is: impl Fn(&Call) -> bool) -> usize {
    seen.iter()
        .filter(|call| call.at > since && is(call))
        .count()
}

/// What the stub took since `since`: one line a call, for a failure to show.
/// These tests wait on real clocks, so a failure without it costs minutes.
fn timeline(seen: &[Call], since: Instant) -> Vec<String> {
    seen.iter()
        .filter(|call| call.at > since)
        .map(|call| {
            let path = call.path.split('?').next().unwrap_or(&call.path);
            let body: String = call.body.chars().take(160).collect();
            format!(
                "{:?} {} {path} {body}",
                call.at.duration_since(since),
                call.method
            )
        })
        .collect()
}

/// The answer a host mails to a Join: a push carrying a key delivery.
fn is_key_delivery_push(call: &Call) -> bool {
    is_push_of(call, "KeyDelivery")
}

/// D1: while a listed browser is AROUND the mailbox is drained every five
/// seconds — and with nobody around, not in the thirteen seconds after the
/// last one (the source's minute).
#[tokio::test]
async fn the_mailbox_is_drained_every_five_seconds_while_a_browser_is_around() {
    let mut hub = StubHub::start().await.unwrap();
    let around = Arc::new(AtomicBool::new(true));
    let hook = around.clone();
    let (tx, _rx) = mpsc::unbounded_channel();
    let _node = spawn(
        NodeConfig {
            browser_around: Some(Arc::new(move || hook.load(Ordering::SeqCst))),
            ..listenerless("drain", &hub.base, true)
        },
        tx,
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    // The first drain comes with the registration ("fresh start").
    wait_for_call(&mut hub.calls, &mut seen, secs(30), is_drain)
        .await
        .expect("the node registers, and drains at once");
    // While a browser is around, the next ones come a tick — five seconds — apart.
    for _ in 0..2 {
        wait_for_call(&mut hub.calls, &mut seen, secs(25), is_drain)
            .await
            .expect("a drain while a browser is around");
    }
    let drains: Vec<Instant> = seen
        .iter()
        .filter(|call| is_drain(call))
        .map(|call| call.at)
        .collect();
    let gap = drains[2].duration_since(drains[1]);
    assert!(
        gap >= MAIL_FAST - secs(1) && gap < MAIL_FAST + secs(10),
        "five seconds apart once under way: {gap:?}"
    );
    assert!(
        drains[1].duration_since(drains[0]) < secs(20),
        "the first fast drain follows the registration's promptly"
    );
    assert_eq!(MAIL_FAST, secs(5));

    // Nobody around any more: nothing before the minute — which is to say,
    // nothing in the thirteen seconds after the last one, where two fast
    // drains would have come.
    around.store(false, Ordering::SeqCst);
    let last = *drains.last().expect("drained");
    take_calls(&mut hub.calls, &mut seen, secs(14)).await;
    assert_eq!(
        count_since(&seen, last, is_drain),
        0,
        "no drain at the fast pace with no browser around"
    );
    assert_eq!(MAIL_SLOW, secs(60));
}

/// D1: a drain that FAILED holds the minute — with a browser around, which
/// would otherwise have it every five seconds — until one succeeds; then
/// five seconds are enough again.
///
/// Out of the default set — real-time by design (~72 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_failed_drain -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~72 s): by name, with --ignored --nocapture"]
async fn a_failed_drain_holds_the_minute_until_one_succeeds() {
    let mut hub = StubHub::start().await.unwrap();
    // The hub's drains fail from the start.
    hub.state.lock().unwrap().drain_fails = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let _node = spawn(
        NodeConfig {
            browser_around: Some(around()),
            ..listenerless("drain-failed", &hub.base, true)
        },
        tx,
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    let failed = wait_for_call(&mut hub.calls, &mut seen, secs(30), is_drain)
        .await
        .expect("the registration's drain");
    assert!(
        failed.answer.contains("error"),
        "it failed: {}",
        failed.answer
    );
    // Around or not, a failed drain is not tried again soon.
    take_calls(&mut hub.calls, &mut seen, secs(14)).await;
    assert_eq!(
        count_since(&seen, failed.at, is_drain),
        0,
        "a failed drain is not tried again at the fast pace, browser around or not"
    );

    // The hub heals: the next drain is the minute's, and it succeeds.
    hub.state.lock().unwrap().drain_fails = false;
    let healed = wait_for_call(&mut hub.calls, &mut seen, secs(55), is_drain)
        .await
        .expect("the minute's drain");
    assert!(
        !healed.answer.contains("error"),
        "through: {}",
        healed.answer
    );
    assert!(
        healed.at.duration_since(failed.at) >= MAIL_SLOW - secs(1),
        "no sooner than the minute"
    );
    // … and once one succeeded, five seconds are enough again.
    let fast = wait_for_call(&mut hub.calls, &mut seen, secs(25), is_drain)
        .await
        .expect("fast again once one succeeded");
    let gap = fast.at.duration_since(healed.at);
    assert!(
        gap >= MAIL_FAST - secs(1) && gap < MAIL_FAST + secs(10),
        "the fast cadence is back: {gap:?}"
    );
}

/// D6 and D5, end to end through the mailbox. A peer the computer knows
/// to answer only by mail is never looked up on the hub, and its mail is
/// pushed in the very tick it was queued in — the answer to a Join the
/// computer has just drained included. Any other peer is looked up ONCE a
/// tick while something is queued for it (the source's two), and once a
/// minute when nothing is.
///
/// Out of the default set — real-time by design (~68 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_mail_only_peer -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~68 s): by name, with --ignored --nocapture"]
async fn a_mail_only_peer_is_mailed_at_once_and_never_looked_up() {
    let mut hub = StubHub::start().await.unwrap();
    // The hooks go by ids known only once the nodes exist.
    let computer_id = Arc::new(Mutex::new(String::new()));
    let browser_id = Arc::new(Mutex::new(String::new()));
    // C: the computer, founding the room.
    let (c_tx, _c_rx) = mpsc::unbounded_channel();
    let c_mail_only_for = browser_id.clone();
    let c = spawn(
        NodeConfig {
            browser_around: Some(around()),
            mail_only_peer: Some(Arc::new(move |peer: &str| {
                *c_mail_only_for.lock().unwrap() == peer
            })),
            ..listenerless("computer", &hub.base, true)
        },
        c_tx,
    )
    .await
    .unwrap();
    *computer_id.lock().unwrap() = c.peer_id.to_string();
    let mut seen = Vec::new();
    wait_for_call(&mut hub.calls, &mut seen, secs(20), is_room_write)
        .await
        .expect("C founds the room");

    // B: stands in for a listed browser. (To C it is one by the hook; the
    // hook C is given by here is mirrored on B so that B's Join, too, is
    // mailed at once.)
    let (b_tx, mut b_rx) = mpsc::unbounded_channel();
    let b_mail_only_for = computer_id.clone();
    let b = spawn(
        NodeConfig {
            browser_around: Some(around()),
            mail_only_peer: Some(Arc::new(move |peer: &str| {
                *b_mail_only_for.lock().unwrap() == peer
            })),
            // B is told every peer is off, so B itself looks nobody up
            // while nothing is queued for them (D5b): the lookups counted
            // below are C's and D's, and the stub cannot tell callers apart.
            peer_online: Some(Arc::new(|_: &str| false)),
            ..listenerless("browser", &hub.base, false)
        },
        b_tx,
    )
    .await
    .unwrap();
    *browser_id.lock().unwrap() = b.peer_id.to_string();
    let browser = b.peer_id.to_string();
    let computer = c.peer_id.to_string();

    // B's Join goes to the site at once; C drains it; and the key for B is
    // pushed within the SAME tick as that drain. (An envelope travels
    // inside the hub's JSON as an escaped string, so a variant is looked
    // for by its bare name.)
    wait_for_call(&mut hub.calls, &mut seen, secs(25), |call: &Call| {
        is_push_of(call, "Join")
    })
    .await
    .expect("B's Join is pushed");
    wait_for_call(&mut hub.calls, &mut seen, secs(25), |call: &Call| {
        is_push_of(call, "KeyDelivery")
    })
    .await
    .expect("C answers B's Join by mail");
    let join_drain = seen
        .iter()
        .rev()
        .find(|call| is_drain_of(call, &computer) && call.answer.contains("Join"))
        .expect("the drain that took B's Join");
    let key_push = seen
        .iter()
        .rev()
        .find(|call| is_push_of(call, "KeyDelivery"))
        .expect("the push of the key");
    let same_tick = key_push.at.duration_since(join_drain.at);
    assert!(
        same_tick < secs(4),
        "the answer to a drained envelope is pushed in the same tick (a tick is five seconds): {same_tick:?}"
    );
    maybe_event(&mut b_rx, secs(25), |event| {
        matches!(
            event,
            NodeEvent::RoomReady {
                we_are_host: false,
                ..
            }
        )
    })
    .await
    .expect("B is seated through the mailbox");

    // Two more ticks with B a seated, unreachable member: never a lookup.
    take_calls(&mut hub.calls, &mut seen, secs(11)).await;
    assert!(
        seen.iter().all(|call| !is_lookup_of(call, &browser)),
        "a mail-only peer is never looked up on the hub"
    );

    // A line for B is pushed in the tick it was queued in, and reaches B.
    let room = room_hex(&word());
    let sent = Instant::now();
    c.cmd_tx
        .send(onlyhumans_core::net::Command::SendMessage {
            room: room.clone(),
            text: "hello by mail".into(),
        })
        .await
        .unwrap();
    let line = wait_for_call(&mut hub.calls, &mut seen, secs(20), |call: &Call| {
        is_push_of(call, "Chat")
    })
    .await
    .expect("the room's line is pushed");
    assert!(
        line.at.duration_since(sent) < MAIL_FAST + secs(4),
        "in the tick it was queued in: {:?}",
        line.at.duration_since(sent)
    );
    match maybe_event(&mut b_rx, secs(25), |event| {
        matches!(event, NodeEvent::Message { .. })
    })
    .await
    {
        Some(NodeEvent::Message {
            body,
            sender,
            via_site,
            room: in_room,
            ..
        }) => {
            assert_eq!(body, "hello by mail");
            assert_eq!(sender, computer);
            assert!(via_site, "it came through the site");
            assert_eq!(in_room, room);
        }
        _ => panic!("B never got the room's line"),
    }

    // D: joins the same way, but to a computer that does NOT know it
    // answers only by mail — so C dials it, as the source dials everyone.
    let d_spawned = Instant::now();
    let (d_tx, _d_rx) = mpsc::unbounded_channel();
    let d = spawn(
        NodeConfig {
            // It drains every five seconds here only to keep the test short.
            browser_around: Some(around()),
            ..listenerless("machine", &hub.base, false)
        },
        d_tx,
    )
    .await
    .unwrap();
    let machine = d.peer_id.to_string();
    // D's Join is queued for C for two ticks, and dialed each: two lookups
    // of C — one a tick, where the source made two — then the Join is pushed.
    wait_for_call(&mut hub.calls, &mut seen, secs(30), |call| {
        call.at > d_spawned && is_push_of(call, &machine)
    })
    .await
    .expect("D's Join is pushed");
    assert_eq!(
        seen.iter()
            .filter(|call| call.at > d_spawned && is_lookup_of(call, &computer))
            .count(),
        2,
        "one lookup a tick while the Join was queued: two ticks, two"
    );
    // C's answer to D is queued for two ticks as well: two lookups of D.
    wait_for_call(&mut hub.calls, &mut seen, secs(30), |call| {
        call.at > d_spawned && is_push_of(call, "KeyDelivery")
    })
    .await
    .expect("C answers D's Join by mail");
    let lookups_of_d = seen
        .iter()
        .filter(|call| is_lookup_of(call, &machine))
        .count();
    assert_eq!(
        lookups_of_d, 2,
        "one lookup a tick while the answer was queued"
    );
    // A guest just seated sends its Join once more (the source's rule for a
    // RESTORED guest, which nothing tells from a fresh one): the round trip
    // comes twice over the mailbox, and the second ends the joining.
    let second = wait_for_call(&mut hub.calls, &mut seen, secs(40), |call: &Call| {
        call.at > d_spawned && is_push_of(call, "KeyDelivery")
    })
    .await
    .expect("C answers D's Join again");
    // Nothing queued for D any more, on either side: no lookup in the time
    // two ticks would have made four of.
    take_calls(&mut hub.calls, &mut seen, secs(11)).await;
    let since = timeline(&seen, second.at);
    assert_eq!(
        count_since(&seen, second.at, |call: &Call| is_lookup_of(call, &machine)),
        0,
        "an idle member is not looked up on every tick; the stub took since the joining ended:\n{}",
        since.join("\n")
    );
    assert_eq!(
        count_since(&seen, second.at, |call: &Call| is_lookup_of(
            call, &computer
        )),
        0,
        "nor is an idle host, by a joiner whose Join went by mail"
    );
}

/// D5b, end to end: a member the computer is told is OFF is not looked up
/// on the hub while nothing is queued for it — neither at the tick's pace
/// nor at the minute's — while one it is told nothing against keeps the
/// minute's pace; with envelopes queued the off member is dialled like
/// anyone else; and once it is on again it is looked up at once, then at
/// the minute's pace.
///
/// Out of the default set — real-time by design (~108 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_member_known_to_be_off -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~108 s): by name, with --ignored --nocapture"]
async fn a_member_known_to_be_off_is_not_looked_up_until_it_is_on_again() {
    let mut hub = StubHub::start().await.unwrap();
    // The ids C is told are off — empty until D exists.
    let off = Arc::new(Mutex::new(Vec::<String>::new()));
    let known_off = off.clone();
    // C: the computer, founding the room.
    let (c_tx, _c_rx) = mpsc::unbounded_channel();
    let c = spawn(
        NodeConfig {
            browser_around: Some(around()),
            peer_online: Some(Arc::new(move |peer: &str| {
                !known_off.lock().unwrap().iter().any(|id| id == peer)
            })),
            ..listenerless("computer", &hub.base, true)
        },
        c_tx,
    )
    .await
    .unwrap();
    let computer = c.peer_id.to_string();
    let mut seen = Vec::new();
    wait_for_call(&mut hub.calls, &mut seen, secs(20), is_room_write)
        .await
        .expect("C founds the room");

    // D: a member, off as far as C knows from before it joins — and a node
    // that knows nothing against anyone, so it warms its mesh as before. (It
    // drains every five seconds here only to keep the test short.)
    let (d_tx, _d_rx) = mpsc::unbounded_channel();
    let d_spawned = Instant::now();
    let d = spawn(
        NodeConfig {
            browser_around: Some(around()),
            peer_online: Some(Arc::new(|_: &str| true)),
            ..listenerless("machine", &hub.base, false)
        },
        d_tx,
    )
    .await
    .unwrap();
    let machine = d.peer_id.to_string();
    off.lock().unwrap().push(machine.clone());

    // D joins through the mailbox, and C's answer is queued for D for two
    // ticks: D is dialled each — known off or not. (A guest just seated
    // sends its Join once more at its first announce: the source's rule for
    // a RESTORED guest, which nothing tells from a fresh one. By mail that
    // is a second round trip, and its end is the end of the joining.)
    for round in 1..=2 {
        wait_for_call(&mut hub.calls, &mut seen, secs(40), is_key_delivery_push)
            .await
            .unwrap_or_else(|| panic!("C answers D's Join by mail (round {round})"));
    }
    let rounds_over = Instant::now();
    let lookups_while_queued =
        count_since(&seen, d_spawned, |call: &Call| is_lookup_of(call, &machine));
    assert_eq!(
        lookups_while_queued, 4,
        "two ticks a round, ONE lookup a tick: dialled while envelopes were queued, known off or not"
    );

    // Nothing queued for D any more: C never looks it up — for longer than
    // the minute an idle member would have been looked up in. D, which
    // knows nothing against C, looks C up about once in that time.
    take_calls(&mut hub.calls, &mut seen, secs(62)).await;
    let lookups_of_d = count_since(&seen, rounds_over, |call: &Call| {
        is_lookup_of(call, &machine)
    });
    let lookups_of_c = count_since(&seen, rounds_over, |call: &Call| {
        is_lookup_of(call, &computer)
    });
    let since = timeline(&seen, rounds_over);
    assert_eq!(
        lookups_of_d,
        0,
        "a member known to be off, with nothing queued for it, is never looked up; the stub took since the joining ended:\n{}",
        since.join("\n")
    );
    assert!(
        (1..=2).contains(&lookups_of_c),
        "one that is not known off keeps the minute's pace: {lookups_of_c} in {:?}",
        rounds_over.elapsed()
    );

    // D is on again: looked up at once — and then not again on every tick.
    off.lock().unwrap().clear();
    let back = wait_for_call(&mut hub.calls, &mut seen, secs(15), |call: &Call| {
        is_lookup_of(call, &machine)
    })
    .await
    .expect("looked up at once, once it is on again");
    take_calls(&mut hub.calls, &mut seen, secs(11)).await;
    assert_eq!(
        count_since(&seen, back.at, |call| is_lookup_of(call, &machine)),
        0,
        "and then at the minute's pace, not the tick's"
    );
}

/// D13: a registration that keeps failing asks at the tick's pace five
/// times, then at most every thirty seconds — and goes on at once when the
/// hub answers.
///
/// Out of the default set — real-time by design (~70 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_registration_that_keeps_failing -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~70 s): by name, with --ignored --nocapture"]
async fn a_registration_that_keeps_failing_asks_fast_five_times_then_waits() {
    let mut hub = StubHub::start().await.unwrap();
    hub.state.lock().unwrap().register_fails = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let _node = spawn(listenerless("register", &hub.base, true), tx)
        .await
        .unwrap();
    let mut seen = Vec::new();
    // Five attempts, two seconds apart.
    for attempt in 1..=5 {
        wait_for_call(&mut hub.calls, &mut seen, secs(20), is_register)
            .await
            .unwrap_or_else(|| panic!("registration attempt {attempt}"));
    }
    let tries: Vec<Instant> = seen
        .iter()
        .filter(|call| is_register(call))
        .map(|call| call.at)
        .collect();
    assert_eq!(tries.len(), 5);
    for pair in tries.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(gap < secs(4), "the fast pace, two seconds a tick: {gap:?}");
    }
    // The sixth: no sooner than thirty seconds after the fifth.
    let sixth = wait_for_call(&mut hub.calls, &mut seen, secs(45), is_register)
        .await
        .expect("a sixth attempt, after the wait");
    let waited = sixth.at.duration_since(tries[4]);
    assert!(
        waited >= secs(30) - secs(1),
        "no sooner than thirty seconds: {waited:?}"
    );
    // The hub heals: the next attempt goes through, and the node goes on.
    hub.state.lock().unwrap().register_fails = false;
    wait_for_call(&mut hub.calls, &mut seen, secs(40), is_drain)
        .await
        .expect("registered at last — and drained");
}

/// D13: a read of the room record that FAILED is not repeated before
/// thirty seconds — this flow runs on every tick, and an unseated node
/// behind a dead hub would otherwise be a request every five seconds.
///
/// Out of the default set — real-time by design (~67 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_room_record_that_cannot_be_read -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~67 s): by name, with --ignored --nocapture"]
async fn a_room_record_that_cannot_be_read_is_not_asked_for_again_soon() {
    let mut hub = StubHub::start().await.unwrap();
    hub.state.lock().unwrap().room_read_fails = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let _node = spawn(listenerless("room-read", &hub.base, true), tx)
        .await
        .unwrap();
    let mut seen = Vec::new();
    wait_for_call(&mut hub.calls, &mut seen, secs(20), is_room_read)
        .await
        .expect("the first read");
    take_calls(&mut hub.calls, &mut seen, secs(65)).await;
    let reads: Vec<Instant> = seen
        .iter()
        .filter(|call| is_room_read(call))
        .map(|call| call.at)
        .collect();
    assert!(
        (2..=3).contains(&reads.len()),
        "a read every thirty seconds over a minute and a bit: {} reads",
        reads.len()
    );
    for pair in reads.windows(2) {
        let gap = pair[1].duration_since(pair[0]);
        assert!(
            gap >= secs(30) - secs(1),
            "thirty seconds between reads: {gap:?}"
        );
    }
    assert!(
        seen.iter().all(|call| !is_room_write(call)),
        "nothing is founded on a record that cannot be read"
    );
}

/// D13: the founding write of the room record that FAILED is not repeated
/// before sixty seconds — the source retried it by the very next tick.
///
/// Out of the default set — real-time by design (~62 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_room_record_that_cannot_be_written -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~62 s): by name, with --ignored --nocapture"]
async fn a_room_record_that_cannot_be_written_is_not_tried_again_for_a_minute() {
    let mut hub = StubHub::start().await.unwrap();
    hub.state.lock().unwrap().room_write_fails = true;
    let (tx, _rx) = mpsc::unbounded_channel();
    let _node = spawn(listenerless("room-write", &hub.base, true), tx)
        .await
        .unwrap();
    let mut seen = Vec::new();
    let first = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_room_write)
        .await
        .expect("the founding write");
    // Neither the write nor the read before it: fifty seconds of nothing
    // (the source: ten of each).
    take_calls(&mut hub.calls, &mut seen, secs(50)).await;
    assert_eq!(
        count_since(&seen, first.at, |call| is_room_write(call)
            || is_room_read(call)),
        0,
        "nothing until the minute is up"
    );
    let second = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_room_write)
        .await
        .expect("tried again");
    assert!(
        second.at.duration_since(first.at) >= secs(60) - secs(1),
        "no sooner than a minute"
    );
}

/// D13c at its boundary: `HubClient::mail_push_many` says by KIND how the
/// hub took a push — a success, the hub's throttle with and without a
/// Retry-After, the hub's own error, and no answer at all — and nothing but
/// the success is stored.
#[tokio::test]
async fn the_outcome_of_a_push_is_said_by_its_kind() {
    let hub = StubHub::start().await.unwrap();
    let id = Identity::load_or_create(&temp_dir("push-kind")).unwrap();
    let client = HubClient::new(hub.base.clone());
    let to = "12D3KooWTrafficTestPeerTrafficTestPeerTra";
    let items = [(to.to_owned(), Envelope::Ack)];

    // Stored.
    assert!(matches!(
        client.mail_push_many(&id, &items).await,
        PushOutcome::Pushed
    ));
    assert_eq!(hub.mail_for(to).len(), 1);

    // The hub's throttle, saying nothing of when to come back.
    hub.state.lock().unwrap().push_status = Some(429);
    assert!(matches!(
        client.mail_push_many(&id, &items).await,
        PushOutcome::Throttled {
            retry_after_ms: None
        }
    ));
    // … and saying four seconds.
    hub.state.lock().unwrap().retry_after = Some("4".into());
    assert!(matches!(
        client.mail_push_many(&id, &items).await,
        PushOutcome::Throttled {
            retry_after_ms: Some(4_000)
        }
    ));
    // An hour is cut to the bound the browser client keeps to.
    hub.state.lock().unwrap().retry_after = Some("3600".into());
    assert!(matches!(
        client.mail_push_many(&id, &items).await,
        PushOutcome::Throttled {
            retry_after_ms: Some(300_000)
        }
    ));

    // The hub's own error.
    hub.state.lock().unwrap().push_status = Some(503);
    match client.mail_push_many(&id, &items).await {
        PushOutcome::Failed { error } => {
            let said = format!("{error:#}");
            assert!(said.starts_with("mail push failed: 503"), "{said}");
        }
        other => panic!("a 503 is a failure, got {other:?}"),
    }

    // No answer at all.
    hub.state.lock().unwrap().push_status = None;
    hub.state.lock().unwrap().push_hangs_up = true;
    assert!(matches!(
        client.mail_push_many(&id, &items).await,
        PushOutcome::Failed { .. }
    ));

    // Only the success was stored.
    assert_eq!(hub.mail_for(to).len(), 1);
}

/// D13c in the run loop: a push the hub REFUSED (429) goes again on the
/// next tick — or when the hub said — and a push that FAILED waits half a
/// minute; a push that goes through leaves nothing to wait for.
///
/// Out of the default set — real-time by design (~82 s), too long and too load-sensitive for every gate run: `cargo test -p onlyhumans_core --test mail_cadence a_refused_push -- --ignored --nocapture`
#[tokio::test]
#[ignore = "real-time by design (~82 s): by name, with --ignored --nocapture"]
async fn a_refused_push_goes_again_next_tick_and_a_failed_one_waits() {
    let mut hub = StubHub::start().await.unwrap();
    let (tx, _rx) = mpsc::unbounded_channel();
    let node = spawn(
        NodeConfig {
            // Every peer answers by mail here: what is queued goes to the
            // stub on the next tick, with nothing else in the way.
            mail_only_peer: Some(Arc::new(|_: &str| true)),
            ..listenerless("push-wait", &hub.base, true)
        },
        tx,
    )
    .await
    .unwrap();
    let mut seen = Vec::new();
    wait_for_call(&mut hub.calls, &mut seen, secs(30), is_register)
        .await
        .expect("the node registers");

    // A refusal that says nothing of when to return: the very next tick.
    hub.state.lock().unwrap().push_status = Some(429);
    let one = libp2p::PeerId::random().to_string();
    node.cmd_tx
        .send(onlyhumans_core::net::Command::OpenDm { peer: one.clone() })
        .await
        .unwrap();
    let first = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_push)
        .await
        .expect("queued, and pushed on the next tick");
    let second = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_push)
        .await
        .expect("a refusal is retried on the next tick");
    let soon = second.at.duration_since(first.at);
    assert!(
        soon >= MAIL_FAST - secs(1) && soon < MAIL_FAST + secs(4),
        "one tick later, no sooner and no backoff: {soon:?}"
    );

    // A refusal that says twelve seconds: honoured — no sooner.
    hub.state.lock().unwrap().retry_after = Some("12".into());
    let third = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_push)
        .await
        .expect("the push after the plain refusal");
    take_calls(&mut hub.calls, &mut seen, secs(9)).await;
    assert_eq!(
        count_since(&seen, third.at, is_push),
        0,
        "not before the twelve seconds the hub asked for"
    );
    let fourth = wait_for_call(&mut hub.calls, &mut seen, secs(10), is_push)
        .await
        .expect("once the hub's wait is over");
    assert!(fourth.at.duration_since(third.at) >= secs(12) - secs(1));

    // A failure — the hub's own error — waits half a minute, no less.
    hub.state.lock().unwrap().push_status = Some(500);
    let fifth = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_push)
        .await
        .expect("the push that fails");
    take_calls(&mut hub.calls, &mut seen, secs(24)).await;
    assert_eq!(
        count_since(&seen, fifth.at, is_push),
        0,
        "a failed push is not retried soon"
    );
    // The hub heals; the retry, when the half minute is up, goes through.
    hub.state.lock().unwrap().push_status = None;
    let sixth = wait_for_call(&mut hub.calls, &mut seen, secs(12), is_push)
        .await
        .expect("but after half a minute");
    assert!(sixth.at.duration_since(fifth.at) >= secs(30) - secs(1));
    assert_eq!(hub.mail_for(&one).len(), 1, "stored at last");

    // A success leaves nothing to wait for: the next envelope queued goes
    // on the very next tick.
    let two = libp2p::PeerId::random().to_string();
    let queued = Instant::now();
    node.cmd_tx
        .send(onlyhumans_core::net::Command::OpenDm { peer: two.clone() })
        .await
        .unwrap();
    let seventh = wait_for_call(&mut hub.calls, &mut seen, secs(20), is_push)
        .await
        .expect("a success clears the wait");
    assert!(
        seventh.at.duration_since(queued) < MAIL_FAST + secs(4),
        "on the next tick: {:?}",
        seventh.at.duration_since(queued)
    );
    assert_eq!(hub.mail_for(&two).len(), 1);
}
