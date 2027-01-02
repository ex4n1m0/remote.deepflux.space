//! The person's brake on the agent.
//!
//! An agent that can drive the whole computer needs one way to stop it that
//! does not depend on the app's own window.
//!
//! * **The brake** — one brake, with a reason (the owner, 2026-12-26: "the
//!   3x ESC key didn't work to make the agent stop"). The person presses the
//!   Escape key three times within two seconds, presses Stop in the app, or
//!   presses Clear while a turn runs; a machine of the account stops, from
//!   another computer, the turn its ask started here. Every input plan stops
//!   before its next group, and the turn ends at its next step, saying what
//!   stopped it ([`StopReason`]). Only PHYSICAL presses count: an injected
//!   Escape (`LLKHF_INJECTED`) is the agent's own input and must not trip
//!   its own brake — so keys sent by a macro or a remote-control tool do not
//!   count either.
//!
//! * **In silence** (0.23.0; the owner, 2027-01-02: "remove the yellow bar
//!   at the remote desktops, this is not needed, work silently is better").
//!   From ADR-021 to 0.22.1 a small always-on-top amber strip at the top of
//!   the primary monitor said "Deeparzak's agent is working on this
//!   computer" while a turn ran, counted the key's presses down, and turned
//!   red for four seconds after a stop. It is gone: nothing is drawn on the
//!   screen while the agent works. What a stop did is said where the turn
//!   ends — the app's own pane here, and the machine that asked — and the
//!   key, the button and Clear brake exactly as before.
//!
//! One thread owns the keyboard hook (a low-level hook needs a message loop
//! on the thread that installed it). It is best-effort: if the hook cannot
//! be made, the agent works as before, without the key — and nothing
//! promises a key that is not there (a correctness review finding,
//! 2026-12-20): the model's instructions name it only while it is armed.
//! The Stop button works all the same. Nothing here logs keys (invariant 6):
//! the hook counts one key's press times and passes everything on untouched.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_SYSKEYDOWN, WM_SYSKEYUP,
};

/// Set while a turn runs: the brake counts only then (Esc three times in
/// two seconds also happens in ordinary use, and would read as a stop it is
/// not).
static WORKING: AtomicBool = AtomicBool::new(false);
/// Set once the keyboard hook is installed: the stop key works in this run.
/// Without it neither the model's instructions nor anything the window says
/// promise a key that is not there (a correctness review finding,
/// 2026-12-20).
static KEY_ARMED: AtomicBool = AtomicBool::new(false);

/// Whether the stop key works in this run.
pub(crate) fn key_armed() -> bool {
    KEY_ARMED.load(Ordering::SeqCst)
}

/// The brake, with its reason: `Some` from the moment it is taken until the
/// next turn begins — and the ONE place a stop is kept, so that there is
/// never a stop without its reason (0.21.0; it was a bare flag, and every
/// word about it said "Esc 3 times", whoever stopped the turn).
static BRAKE: Mutex<Option<Braked>> = Mutex::new(None);

/// Why the brake was taken (the owner, 2026-12-26: "the 3x ESC key didn't
/// work to make the agent stop" — so a turn says what stopped it, and the
/// Stop button is a reason of its own).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StopReason {
    /// The person pressed the stop key three times.
    Key,
    /// The person pressed Stop in the app.
    Button,
    /// The person pressed Clear while a turn ran.
    Clear,
    /// A machine of the account stopped, from another computer, the turn
    /// its ask started here — by its label, short and on one line, or its
    /// key with none.
    Remote(String),
    /// The account ended for this computer while a turn ran — it was
    /// removed, or its session ran out — and the window's gate cleared the
    /// assistant for it. Nobody pressed anything here (a review finding of
    /// 0.21.0: that read "you pressed Clear").
    Account,
}

impl StopReason {
    /// The clause a stop is told by, to the person at THIS machine: "you
    /// pressed Esc 3 times", "you pressed Stop", "you pressed Clear",
    /// "‹name› stopped it from another computer", or "this computer left its
    /// account".
    pub(crate) fn words(&self) -> String {
        match self {
            Self::Key => "you pressed Esc 3 times".to_owned(),
            Self::Button => "you pressed Stop".to_owned(),
            Self::Clear => "you pressed Clear".to_owned(),
            Self::Remote(name) => format!("{name} stopped it from another computer"),
            Self::Account => "this computer left its account".to_owned(),
        }
    }
}

/// Whether the stop was taken AT this computer, by the person here — the
/// key, the Stop button, Clear. One that came from another computer was
/// not, nor one the account ended.
pub(crate) fn taken_here(reason: &StopReason) -> bool {
    matches!(
        reason,
        StopReason::Key | StopReason::Button | StopReason::Clear
    )
}

/// The brake as it stands: why, and when.
struct Braked {
    reason: StopReason,
    at: Instant,
}

/// Whether the person braked since this turn began.
pub(crate) fn stopped() -> bool {
    BRAKE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .is_some()
}

/// The stop that is on, with its reason.
pub(crate) fn reason() -> Option<StopReason> {
    BRAKE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|braked| braked.reason.clone())
}

/// When the stop that is on was taken at THIS computer ([`taken_here`]), for
/// as long as its brake is on. `None` for a stop that came from another
/// computer, one the account ended, and no stop. Read against the moment
/// each queued input was sent: what waited in the queue before the stop is
/// not run after it (`agent`'s worker), what came later is.
pub(crate) fn local_stop_at() -> Option<Instant> {
    BRAKE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .filter(|braked| taken_here(&braked.reason))
        .map(|braked| braked.at)
}

/// The words of the stop that is on ([`StopReason::words`]) — of the key's
/// when a brake is asked for with none on (a runner tried with a brake of
/// its own, as the tests do): it is spoken of as the key, never as nothing.
pub(crate) fn brake_words() -> String {
    reason().unwrap_or(StopReason::Key).words()
}

/// The first words of what the brake says when it stopped something
/// (ADR-021): what follows is the stop's own clause.
pub(crate) const BRAKE_OPEN: &str = "not done: the person stopped this turn (";
/// …and its last: what the model is to do about it.
pub(crate) const BRAKE_CLOSE: &str =
    ") — do nothing more on this machine; answer with what was done so far";

/// What the brake says when it stopped a tool's work — the ONE text of it.
/// The tools, the desktop's refusals and the window listings all read it
/// here (0.21.0: each held a copy that said "Esc pressed 3 times", whoever
/// stopped the turn), and it carries the stop's own reason.
pub(crate) fn brake_note_text() -> String {
    format!("{BRAKE_OPEN}{}{BRAKE_CLOSE}", brake_words())
}

/// Apply the brake, with the reason it was taken — the one setter every
/// stop goes through: the key, the Stop button, Clear, a machine of the
/// account (the owner, 2026-12-26). The first stop of a turn is the one
/// told of; a second changes nothing. Returns at once: the turn ends at its
/// next step, as every input plan and every wait looks for the brake.
pub(crate) fn brake(reason: StopReason) {
    let mut brake = BRAKE
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if brake.is_some() {
        return;
    }
    *brake = Some(Braked {
        reason,
        at: Instant::now(),
    });
}

/// A turn begins: a brake belongs to the turn it stopped, not the next, and
/// neither do presses from before it.
pub(crate) fn begin_turn() {
    {
        let mut brake = BRAKE
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *brake = None;
    }
    CHORD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .times
        .clear();
}

/// A turn runs — or it does not any more. The brake counts presses only
/// while one does (see [`WORKING`]).
pub(crate) fn working(on: bool) {
    WORKING.store(on, Ordering::SeqCst);
}

/// Three Escape presses this close together are a stop. Two seconds, not the
/// one it was (the owner, 2026-12-26: "the 3x ESC key didn't work to make
/// the agent stop" — three presses inside a single second is quicker than a
/// hand at a keyboard manages). A held key is still one press
/// ([`new_press`]), so widening the window opens no way to stop a turn by
/// leaning on Esc.
const STOP_WINDOW: Duration = Duration::from_millis(2000);
const STOP_PRESSES: usize = 3;

/// The last presses, newest last.
#[derive(Default)]
struct Chord {
    times: Vec<Instant>,
}

impl Chord {
    /// One more press at `now`: how many presses the chord under way counts
    /// — [`STOP_PRESSES`] when it completes the chord, by
    /// [`completes_stop`]'s rule. Presses from before the window are not of
    /// it.
    fn press(&mut self, now: Instant) -> usize {
        self.times.push(now);
        while self.times.len() > STOP_PRESSES
            || self
                .times
                .first()
                .is_some_and(|first| now.duration_since(*first) > STOP_WINDOW)
        {
            self.times.remove(0);
        }
        if completes_stop(&self.times) {
            STOP_PRESSES
        } else {
            self.times.len()
        }
    }
}

/// [`Chord::press`]'s rule: the three newest presses lie inside the window.
fn completes_stop(times: &[Instant]) -> bool {
    if times.len() < STOP_PRESSES {
        return false;
    }
    let newest = times[times.len() - 1];
    // `Instant` never goes backwards; a zero difference would complete the
    // chord like three presses at once — which, to a clock, they were.
    newest.duration_since(times[times.len() - STOP_PRESSES]) <= STOP_WINDOW
}

static CHORD: Mutex<Chord> = Mutex::new(Chord { times: Vec::new() });

/// The brake key as the hook last saw it, for [`new_press`].
static ESCAPE: Mutex<Key> = Mutex::new(Key {
    down: false,
    since: None,
});

/// The brake key's state, as the hook last saw it.
struct Key {
    /// Down at this moment.
    down: bool,
    /// When it last went down.
    since: Option<Instant>,
}

/// Longer than the slowest a held key repeats its down message (about 2.5
/// a second), shorter than anyone takes between two presses of a chord.
const HELD_GAP: Duration = Duration::from_millis(1500);

/// Whether a key event is a NEW press of the brake key: the first down
/// after the key was up. A held key repeats its down message (30 or so a
/// second, once the keyboard's own delay is over), and those are not
/// presses — or holding Esc for half a second, to close a dialog, would
/// stop a turn. A down that comes [`HELD_GAP`] after the last one with no
/// up in between cannot be that repeat: it counts, so an up the hook never
/// saw cannot close the brake for good.
fn new_press(key: &mut Key, key_down: bool, now: Instant) -> bool {
    if !key_down {
        key.down = false;
        return false;
    }
    let held = key.down
        && key.since.is_some_and(|at| {
            now.checked_duration_since(at)
                .is_some_and(|gap| gap < HELD_GAP)
        });
    key.down = true;
    key.since = Some(now);
    !held
}

/// Start the hook's thread. Call once, at app start — and a second call
/// does nothing: a second thread would install a second hook, and one key
/// press would count twice.
pub(crate) fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Said on the standard error, as every other non-fatal failure of the
    // agent is: without this thread there is no stop key, and the person
    // should be able to find out why from the log.
    if let Err(err) = std::thread::Builder::new()
        .name("agent-brake".to_owned())
        .spawn(run)
    {
        eprintln!(
            "[brake] the stop key's thread could not be started — no stop key in this run: {err}"
        );
    }
}

/// Set by the first [`start`].
static STARTED: AtomicBool = AtomicBool::new(false);

/// The hook's thread: the keyboard hook, and the message loop it needs.
/// Nothing else — no window is made and nothing is painted (0.23.0).
fn run() {
    // SAFETY: no preconditions; the module is this process's own.
    let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    if instance.is_invalid() {
        eprintln!(
            "[brake] the app's own module handle could not be read — no stop key in this run"
        );
        return;
    }
    // SAFETY: this thread's message loop below serves the hook; the module
    // is this process's own.
    let hook = unsafe {
        SetWindowsHookExW(
            WH_KEYBOARD_LL,
            Some(escape_counter),
            Some(instance.into()),
            0,
        )
    };
    if let Err(err) = &hook {
        eprintln!(
            "[brake] the stop key's keyboard hook could not be installed — Esc 3 times stops nothing in this run: {err}"
        );
        // With no hook there is nothing for the loop to serve.
        return;
    }
    // Said from here on: what the model is told of the stop key goes by it,
    // so no run promises a key that is not there.
    KEY_ARMED.store(true, Ordering::SeqCst);
    let hook = hook.ok();
    let mut message = MSG::default();
    // SAFETY: `message` is a valid out-pointer; GetMessageW answers 0 when
    // the thread is told to quit and -1 on an error, which both end the
    // loop.
    while unsafe { GetMessageW(&mut message, None, 0, 0) }.0 > 0 {
        // SAFETY: plain message plumbing.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    if let Some(hook) = hook {
        // SAFETY: `hook` was installed above.
        unsafe {
            let _ = UnhookWindowsHookEx(hook);
        }
    }
    // The loop ended — by a quit message or an error, and no code posts
    // one. From here this run promises no key.
    KEY_ARMED.store(false, Ordering::SeqCst);
}

unsafe extern "system" fn escape_counter(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for a keyboard hook, lParam points to a KBDLLHOOKSTRUCT
        // valid for the call's duration; it is only read.
        let key = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        let message = wparam.0 as u32;
        if key.vkCode == u32::from(VK_ESCAPE.0)
            && matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN | WM_KEYUP | WM_SYSKEYUP)
        {
            // Only a physical press: an injected one is the agent's own input.
            let fresh = !key.flags.contains(LLKHF_INJECTED)
                && new_press(
                    &mut ESCAPE
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner()),
                    matches!(message, WM_KEYDOWN | WM_SYSKEYDOWN),
                    Instant::now(),
                );
            if fresh && WORKING.load(Ordering::SeqCst) {
                let counted = CHORD
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .press(Instant::now());
                if counted == STOP_PRESSES {
                    brake(StopReason::Key);
                }
            }
        }
    }
    // Never swallow a key.
    // SAFETY: no preconditions.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// One test for the brake itself — and for the assistant's use of it, in
/// `super`'s tests: the brake is process-wide, so everything that sets it
/// takes this lock, and the tests that take it are run one at a time.
#[cfg(test)]
pub(super) static BRAKE_TESTS: Mutex<()> = Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn times(offsets_ms: &[u64]) -> Vec<Instant> {
        let base = Instant::now();
        offsets_ms
            .iter()
            .map(|ms| base + Duration::from_millis(*ms))
            .collect()
    }

    /// The window is two seconds (the owner, 2026-12-26): three presses
    /// inside it stop, and one just outside does not.
    #[test]
    fn three_presses_inside_two_seconds_stop_and_otherwise_not() {
        assert!(!completes_stop(&times(&[0])), "one press");
        assert!(!completes_stop(&times(&[0, 900])), "two presses");
        assert!(completes_stop(&times(&[0, 700, 1400])), "three, quick");
        assert!(completes_stop(&times(&[0, 0, 0])), "three at once");
        assert!(
            completes_stop(&times(&[0, 1000, 2000])),
            "the window's edge"
        );
        assert!(!completes_stop(&times(&[0, 1000, 2001])), "just outside");
        assert!(
            !completes_stop(&times(&[0, 1000, 3000])),
            "a second's gap twice: a second would have had it"
        );
        const {
            assert!(STOP_WINDOW.as_millis() == 2000);
            assert!(STOP_PRESSES == 3);
        }
    }

    /// The chord counts its presses: one, then two, then the third that
    /// stops; presses from before the window are not of it.
    #[test]
    fn only_the_presses_inside_the_window_count_and_each_press_is_counted() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut chord = Chord::default();
        assert_eq!(chord.press(at(0)), 1, "the first press");
        assert_eq!(chord.press(at(400)), 2, "the second");
        assert_eq!(chord.press(at(800)), 3, "the third completes it");
        // Presses from long before do not help two new ones: not a chord.
        let mut chord = Chord::default();
        assert_eq!(chord.press(at(0)), 1);
        assert_eq!(chord.press(at(100)), 2);
        assert_eq!(chord.press(at(5_000)), 1, "the old two do not count");
        assert_eq!(chord.press(at(5_100)), 2, "the second of three");
        // A third quick one does: the three newest are inside the window.
        assert_eq!(chord.press(at(5_200)), 3);
        // The count starts over as the window closes, press by press.
        let mut chord = Chord::default();
        assert_eq!(chord.press(at(0)), 1);
        assert_eq!(chord.press(at(2_001)), 1, "the window closed");
        assert_eq!(chord.press(at(3_000)), 2);
        assert_eq!(chord.press(at(4_001)), 3, "inside the window of the second");
    }

    #[test]
    fn a_held_key_is_one_press_and_a_missed_release_closes_nothing_for_good() {
        let base = Instant::now();
        let at = |ms: u64| base + Duration::from_millis(ms);
        let mut key = Key {
            down: false,
            since: None,
        };
        // The first down is a press; the repeat of a held key is not.
        assert!(new_press(&mut key, true, at(0)));
        assert!(!new_press(&mut key, true, at(30)), "auto-repeat");
        assert!(!new_press(&mut key, true, at(600)), "still held");
        // Released and pressed again: three of those are a chord's worth.
        assert!(!new_press(&mut key, false, at(610)));
        assert!(new_press(&mut key, true, at(700)));
        assert!(!new_press(&mut key, false, at(710)));
        assert!(new_press(&mut key, true, at(800)));
        // A release the hook never saw: a down long after the last is a
        // press again, or the brake would stay shut until the app restarts.
        assert!(new_press(&mut key, true, at(2_400)), "beyond the held gap");
        assert!(
            !new_press(&mut key, true, at(2_430)),
            "and its repeat is not"
        );
        // An up with nothing down is nothing.
        assert!(!new_press(&mut key, false, at(2_500)));
        assert!(new_press(&mut key, true, at(2_600)));
    }

    /// The brake is armed for a turn and ends with it, and every stop keeps
    /// its own reason — the first one of a turn. Then the assistant's use
    /// of it, the same brake: the Stop button, a stop from another computer,
    /// and Clear.
    #[test]
    fn the_brake_is_armed_for_a_turn_and_ends_with_it() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        assert!(!WORKING.load(Ordering::SeqCst), "idle to begin with");
        working(true);
        assert!(
            WORKING.load(Ordering::SeqCst),
            "the brake counts while a turn runs"
        );
        // Two presses, then the turn changes: the presses stay behind.
        let base = Instant::now();
        {
            let mut chord = CHORD.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(chord.press(base), 1);
            assert_eq!(chord.press(base + Duration::from_millis(100)), 2);
        }
        assert!(!stopped(), "two presses stop nothing");
        working(false);
        brake(StopReason::Key);
        brake(StopReason::Button);
        working(false);
        assert_eq!(
            reason(),
            Some(StopReason::Key),
            "the brake outlives the turn it stopped — and the first stop is the one told of"
        );
        assert_eq!(brake_words(), "you pressed Esc 3 times");
        assert!(
            !WORKING.load(Ordering::SeqCst),
            "and counts for nothing while idle"
        );
        begin_turn();
        assert!(!stopped(), "a brake ends when the next turn begins");
        // `begin_turn` takes the same lock: never held across it.
        {
            let mut chord = CHORD.lock().unwrap_or_else(|p| p.into_inner());
            assert_eq!(
                chord.press(base + Duration::from_millis(200)),
                1,
                "a press from before the turn does not complete a chord"
            );
            assert_eq!(chord.press(base + Duration::from_millis(300)), 2);
            assert_eq!(
                chord.press(base + Duration::from_millis(400)),
                3,
                "the third completes it"
            );
        }
        begin_turn();
        assert_eq!(
            CHORD
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .press(base + Duration::from_millis(500)),
            1,
            "the new turn starts with no presses"
        );
        begin_turn();
    }

    /// 0.21.0: the brake remembers WHEN a stop was taken at this computer —
    /// the key, the Stop button, Clear — and that moment is what an input
    /// queued before it is read against. A stop that came from another
    /// computer, and one the account ended, have none: they cancel nothing
    /// here. A new turn starts with none, and the first stop's moment is the
    /// one kept.
    #[test]
    fn a_stop_taken_here_remembers_its_moment_and_no_other_stop_does() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        begin_turn();
        assert!(local_stop_at().is_none(), "no stop, no moment");
        for here in [StopReason::Key, StopReason::Button, StopReason::Clear] {
            let before = Instant::now();
            brake(here.clone());
            assert!(taken_here(&here), "{here:?}");
            let at = local_stop_at().expect("taken here");
            assert!(at >= before, "the moment it was taken");
            begin_turn();
            assert!(local_stop_at().is_none(), "a new turn starts with none");
        }
        for elsewhere in [StopReason::Remote("Laptop".to_owned()), StopReason::Account] {
            brake(elsewhere.clone());
            assert!(stopped(), "all the same a stop is on");
            assert!(!taken_here(&elsewhere), "{elsewhere:?}");
            assert!(
                local_stop_at().is_none(),
                "{elsewhere:?} was not taken here, and cancels nothing here"
            );
            begin_turn();
        }
        // The first stop of a turn is the one whose moment is kept.
        brake(StopReason::Key);
        let first = local_stop_at();
        std::thread::sleep(Duration::from_millis(2));
        brake(StopReason::Button);
        assert_eq!(local_stop_at(), first);
        begin_turn();
    }

    /// 0.23.0 (the owner: "work silently is better"): the agent draws
    /// nothing on the screen. The strip of ADR-021 — a window of this
    /// module's own, shown while a turn ran — is gone, and this pins it:
    /// the module makes no window class and no window, shows nothing and
    /// paints nothing. Read above the tests, whose own words would answer
    /// for the code.
    #[test]
    fn the_agent_works_in_silence_nothing_is_drawn() {
        let code = include_str!("stop.rs")
            .split("#[cfg(test)]\nmod tests {")
            .next()
            .expect("the tests are at the end of the file");
        for gone in [
            "Regist",
            "CreateWindow",
            "ShowWindow",
            "FillRect",
            "SetWindowDisplayAffinity",
        ] {
            assert!(
                !code.contains(gone),
                "{gone} is back — the agent is to work in silence"
            );
        }
        assert!(
            code.contains("SetWindowsHookExW") && code.contains("WH_KEYBOARD_LL"),
            "and the stop key's hook is still the module's"
        );
    }

    /// One press of the stop key as the hook sees it — `down`, or the
    /// release that ends it — fed to the hook procedure itself. What it
    /// leaves out is only Windows handing a physical key to the hook: an
    /// injected press is ignored by design, so no test can send a real one.
    fn press_escape(down: bool, injected: bool) {
        let key = KBDLLHOOKSTRUCT {
            vkCode: u32::from(VK_ESCAPE.0),
            scanCode: 0x01,
            flags: if injected {
                LLKHF_INJECTED
            } else {
                Default::default()
            },
            time: 0,
            dwExtraInfo: 0,
        };
        let message = if down { WM_KEYDOWN } else { WM_KEYUP };
        // SAFETY: `key` is a whole struct and outlives the call, which only
        // reads it; the next hook in a test thread's chain is none.
        unsafe {
            escape_counter(
                HC_ACTION as i32,
                WPARAM(message as usize),
                LPARAM(&key as *const KBDLLHOOKSTRUCT as isize),
            );
        }
    }

    /// live: three presses through the hook procedure itself — the whole way
    /// of the stop key but Windows delivering it. Two stop nothing; the
    /// agent's own keystrokes count for nothing; the third inside the window
    /// takes the brake with the key's own reason. Run on its own
    /// (`--ignored`): the unit tests above touch the same statics.
    #[test]
    #[ignore]
    fn live_three_presses_through_the_hook_procedure_stop_the_turn() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        start();
        begin_turn();
        working(true);
        let press = || {
            press_escape(true, false);
            press_escape(false, false);
        };
        press();
        assert_eq!(reason(), None, "one press stops nothing");
        press();
        assert_eq!(reason(), None, "two presses stop nothing");
        // The agent's own keystrokes are not the person's.
        press_escape(true, true);
        press_escape(false, true);
        assert_eq!(reason(), None, "an injected press is not counted");
        // A chord left alone ends with its window: two presses, a wait, and
        // two more are two — the old ones are not of it.
        std::thread::sleep(STOP_WINDOW + Duration::from_millis(600));
        press();
        press();
        assert_eq!(
            reason(),
            None,
            "the two presses from before the window do not count"
        );
        // Three inside the window: the brake, by the key.
        press();
        press();
        press();
        assert_eq!(reason(), Some(StopReason::Key));
        working(false);
        begin_turn();
    }
}
