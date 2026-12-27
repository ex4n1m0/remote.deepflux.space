//! The person's brake, and the light that says the agent is working.
//!
//! An agent that can drive the whole computer needs one visible sign, and
//! one way to stop it that does not depend on the app's own window.
//!
//! * **The light** — a small always-on-top, click-through strip at the top
//!   of the primary monitor, shown while a turn runs ("Deeparzak's agent is
//!   working on this computer"). It never takes focus, and the pointer goes
//!   straight through it. It counts the stop key's presses down as they
//!   come, one and two (0.21.0: before, only the third changed it), and it
//!   says when the key is not there.
//! * **The brake** — one brake, with a reason (the owner, 2026-12-26: "the
//!   3x ESC key didn't work to make the agent stop"). The person presses
//!   the Escape key three times within two seconds, presses Stop in the app,
//!   or presses Clear while a turn runs; a machine of the account stops,
//!   from another computer, the turn its ask started here. Every input plan
//!   stops before its next group, and the turn ends at its next step, saying
//!   what stopped it ([`StopReason`]). Only PHYSICAL presses count: an
//!   injected Escape (`LLKHF_INJECTED`) is the agent's own input and must
//!   not trip its own brake — so keys sent by a macro or a remote-control
//!   tool do not count either.
//!
//! One thread owns the keyboard hook and the window (a low-level hook needs
//! a message loop on the thread that installed it). Both are best-effort:
//! if either cannot be made, the agent works as before — without a light,
//! and without the key (the strip then says so; the Stop button works all
//! the same). Nothing here logs keys (invariant 6): the hook counts one
//! key's press times and passes everything on untouched.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_END_ELLIPSIS, DT_SINGLELINE, DT_VCENTER,
    DrawTextW, EndPaint, FF_DONTCARE, FillRect, GetDC, GetDeviceCaps, HBRUSH, HFONT,
    InvalidateRect, LOGPIXELSX, OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, SetBkMode,
    SetTextColor, TRANSPARENT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, CreateWindowExW, DefWindowProcW, DispatchMessageW, GetClientRect, GetMessageW,
    GetSystemMetrics, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED, LWA_ALPHA, MSG,
    PostMessageW, RegisterClassW, SM_CXSCREEN, SW_HIDE, SW_SHOWNOACTIVATE,
    SetLayeredWindowAttributes, SetTimer, SetWindowDisplayAffinity, SetWindowsHookExW, ShowWindow,
    TranslateMessage, UnhookWindowsHookEx, WDA_EXCLUDEFROMCAPTURE, WH_KEYBOARD_LL, WM_APP,
    WM_ERASEBKGND, WM_KEYDOWN, WM_KEYUP, WM_PAINT, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER, WNDCLASSW,
    WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// For the live tests that picture the light's band ([`light_rect`]) and
/// measure its sentences.
#[cfg(test)]
use windows::Win32::Foundation::SIZE;
#[cfg(test)]
use windows::Win32::Graphics::Gdi::{CreateCompatibleDC, DeleteDC, GetTextExtentPoint32W};
#[cfg(test)]
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};

/// Set while a turn runs: the brake counts only then (Esc three times in
/// two seconds also happens in ordinary use, and would read as a stop it is
/// not).
static WORKING: AtomicBool = AtomicBool::new(false);
/// The light's window handle (0 until it exists).
static LIGHT: AtomicUsize = AtomicUsize::new(0);
/// Set once the keyboard hook is installed: the stop key works in this run.
/// Without it the light still shows that the agent works, but neither its
/// text nor the model's instructions promise a key that is not there (a
/// correctness review finding, 2026-12-20).
static KEY_ARMED: AtomicBool = AtomicBool::new(false);

/// Whether the stop key works in this run.
pub(crate) fn key_armed() -> bool {
    KEY_ARMED.load(Ordering::SeqCst)
}

/// GDI handles live for the process; they are kept as integers because the
/// handle types are not `Send` and so cannot sit in a static themselves.
static BRUSH_WORKING: AtomicUsize = AtomicUsize::new(0);
static BRUSH_STOPPED: AtomicUsize = AtomicUsize::new(0);
static FONT: AtomicUsize = AtomicUsize::new(0);
/// Percent of 96 dpi on the primary monitor (100 until measured).
static SCALE_PCT: AtomicUsize = AtomicUsize::new(100);

/// The brake, with its reason: `Some` from the moment it is taken until the
/// next turn begins — and the ONE place a stop is kept, so that there is
/// never a stop without its reason (0.21.0; it was a bare flag, and every
/// word about it said "Esc 3 times", whoever stopped the turn).
static BRAKE: Mutex<Option<Braked>> = Mutex::new(None);
/// Presses of the stop key in the chord under way, fewer than three — what
/// the strip counts down from (0.21.0). Nought until the first press, and
/// again when the chord's window closes or a turn begins.
static PENDING: AtomicUsize = AtomicUsize::new(0);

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
    // Said before the lock is let go — and so, always, before the worker
    // can see the stop: a request queued ahead of it is ordered before
    // whatever that worker asks of the light next.
    show(Light::Stopped);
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
    PENDING.store(0, Ordering::SeqCst);
    CHORD
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .times
        .clear();
}

/// Show or hide the working light. Nothing until the window exists.
pub(crate) fn working_light(on: bool) {
    WORKING.store(on, Ordering::SeqCst);
    if !on && stopped() {
        // The red "stopped" light stays up until its timer hides it, so the
        // person sees that the brake was taken. It is shown once more here:
        // its four seconds may have run out while the turn was still
        // ending, and a timer that hid nothing then would leave the light
        // up until the next turn.
        show(Light::Stopped);
        return;
    }
    show(if on { Light::Working } else { Light::Off });
}

fn show(light: Light) {
    let window = LIGHT.load(Ordering::SeqCst);
    if window == 0 {
        return;
    }
    // SAFETY: the handle is a window this module created and owns; it may
    // be gone already, which PostMessageW simply reports as failure.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(window as _)),
            WM_APP_SHOW,
            WPARAM(light as usize),
            LPARAM(0),
        );
    }
}

/// What the light shows. Its values travel as `WM_APP_SHOW`'s parameter.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Light {
    Off = 0,
    Working = 1,
    Stopped = 2,
}

const WM_APP_SHOW: u32 = WM_APP + 1;
/// The timer that hides the stopped light again.
const STOPPED_TIMER: usize = 1;
/// 0.21.0: the timer that ends a count the strip is showing — the chord's
/// window closed on fewer than three presses, and the next press starts
/// three over.
const CHORD_TIMER: usize = 2;
const STOPPED_LINGER: Duration = Duration::from_secs(4);

/// Three Escape presses this close together are a stop. Two seconds, not
/// the one it was (the owner, 2026-12-26: "the 3x ESC key didn't work to
/// make the agent stop" — three presses inside a single second is quicker
/// than a hand at a keyboard manages). A held key is still one press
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
    /// [`completes_stop`]'s rule, so the count the strip shows and the
    /// stop can never disagree. Presses from before the window are not of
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

/// Start the hook + window thread. Call once, at app start — and a second
/// call does nothing: a second thread would install a second hook, and one
/// key press would count twice.
pub(crate) fn start() {
    if STARTED.swap(true, Ordering::SeqCst) {
        return;
    }
    // Said on the standard error, as every other non-fatal failure of the
    // agent is: without this thread there is no light and no stop key, and
    // the person should be able to find out why from the log.
    if let Err(err) = std::thread::Builder::new()
        .name("agent-brake".to_owned())
        .spawn(run)
    {
        eprintln!(
            "[brake] the stop key's thread could not be started — no working light and no stop key: {err}"
        );
    }
}

/// Set by the first [`start`].
static STARTED: AtomicBool = AtomicBool::new(false);

const CLASS_NAME: PCWSTR = w!("DeeparzakAgentLight");
/// How the strip opens while a turn runs.
const WORKING_OPEN: &str = "Deeparzak's agent is working on this computer  \u{2014}  ";
/// How it opens after a stop; what follows is the stop's own words.
const STOPPED_OPEN: &str = "Deeparzak's agent stopped  \u{2014}  ";
/// While a turn runs in a run whose keyboard hook could not be made: it
/// promises nothing that does not work, and says what does (0.21.0 — it
/// used to leave the key out and say nothing of it).
const WORKING_TEXT_NO_KEY: &str =
    "Deeparzak's agent is working  \u{2014}  Esc is unavailable here: use the app's Stop button";

/// What the strip says — the rule of its paint, tried without a window.
/// After a stop, who stopped it ([`StopReason::words`]). While a turn runs,
/// the stop key's count: three to begin with, then two more, then one more
/// (`pending`) — and in a run whose keyboard hook could not be made, that
/// the key is not there: no count is shown for a key that cannot be
/// pressed.
fn strip_text(reason: Option<&StopReason>, key_armed: bool, pending: usize) -> String {
    if let Some(reason) = reason {
        return format!("{STOPPED_OPEN}{}", reason.words());
    }
    if !key_armed {
        return WORKING_TEXT_NO_KEY.to_owned();
    }
    let presses = match pending {
        0 => "press Esc 3 times to stop it",
        1 => "press Esc 2 more times to stop it",
        _ => "press Esc 1 more time to stop it",
    };
    format!("{WORKING_OPEN}{presses}")
}

/// The sizes at 96 dpi; scaled by [`SCALE_PCT`]. The width was 640 until
/// 0.21.0: the count-down sentences and the key-less one need 664 px by the
/// light's own font (`live_every_strip_text_fits_the_light` measured them),
/// so the light grew to hold every sentence it can say — a machine's name
/// long enough to run past it still ends in an ellipsis.
const LIGHT_WIDTH: i32 = 720;
const LIGHT_HEIGHT: i32 = 34;
const LIGHT_TOP: i32 = 8;
const LIGHT_FONT_HEIGHT: i32 = 16;
/// The app's own amber and red (styles.css `--warn`, `--bad`) over its dark
/// background (`--bg`), as COLORREF (0x00BBGGRR): flat, two colours.
const LIGHT_WORKING_BACK: u32 = 0x0024_BFFB;
const LIGHT_STOPPED_BACK: u32 = 0x0071_71F8;
const LIGHT_TEXT: u32 = 0x0020_110B;

/// `value` scaled by [`SCALE_PCT`], never below it.
fn scaled(value: i32) -> i32 {
    value * SCALE_PCT.load(Ordering::SeqCst).max(100) as i32 / 100
}

/// Percent of 96 dpi on the primary monitor (100 when it cannot be read).
fn screen_scale() -> usize {
    // SAFETY: the screen DC needs no window and is released right after;
    // GetDeviceCaps only reads.
    let dpi = unsafe {
        let dc = GetDC(None);
        if dc.0.is_null() {
            return 100;
        }
        let dpi = GetDeviceCaps(Some(dc), LOGPIXELSX);
        ReleaseDC(None, dc);
        dpi
    };
    if dpi <= 0 {
        return 100;
    }
    (dpi as usize * 100 + 48) / 96
}

fn run() {
    // SAFETY: no preconditions; the module is this process's own.
    let instance = unsafe { GetModuleHandleW(None) }.unwrap_or_default();
    if instance.is_invalid() {
        eprintln!(
            "[brake] the app's own module handle could not be read — no working light and no stop key"
        );
        return;
    }
    let scale = screen_scale();
    SCALE_PCT.store(scale, Ordering::SeqCst);
    // Two brushes and one font, made once and kept for the process.
    // SAFETY: creating GDI objects has no preconditions.
    unsafe {
        BRUSH_WORKING.store(
            CreateSolidBrush(COLORREF(LIGHT_WORKING_BACK)).0 as usize,
            Ordering::SeqCst,
        );
        BRUSH_STOPPED.store(
            CreateSolidBrush(COLORREF(LIGHT_STOPPED_BACK)).0 as usize,
            Ordering::SeqCst,
        );
        FONT.store(
            CreateFontW(
                -scaled(LIGHT_FONT_HEIGHT),
                0,
                0,
                0,
                600,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                CLEARTYPE_QUALITY,
                (DEFAULT_PITCH.0 | FF_DONTCARE.0) as u32,
                w!("Segoe UI"),
            )
            .0 as usize,
            Ordering::SeqCst,
        );
    }
    // SAFETY: the class procedure lives for the process's lifetime, the
    // name strings are static and the instance is valid.
    let registered = unsafe {
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(light_proc),
            hInstance: instance.into(),
            lpszClassName: CLASS_NAME,
            ..Default::default()
        })
    };
    if registered == 0 {
        eprintln!(
            "[brake] the working light's window class could not be registered — no working light"
        );
    }
    let mut made = HWND::default();
    if registered != 0 {
        // Top-centre of the primary monitor, hidden until a turn asks for
        // it. SAFETY: the class is registered and the instance is valid.
        let window = unsafe {
            CreateWindowExW(
                WS_EX_TOPMOST
                    | WS_EX_TOOLWINDOW
                    | WS_EX_NOACTIVATE
                    | WS_EX_TRANSPARENT
                    | WS_EX_LAYERED,
                CLASS_NAME,
                w!("Deeparzak agent"),
                WS_POPUP,
                (GetSystemMetrics(SM_CXSCREEN) - scaled(LIGHT_WIDTH)) / 2,
                scaled(LIGHT_TOP),
                scaled(LIGHT_WIDTH),
                scaled(LIGHT_HEIGHT),
                None,
                None,
                Some(instance.into()),
                None,
            )
        }
        .unwrap_or_default();
        if window.is_invalid() {
            eprintln!("[brake] the working light's window could not be made — no working light");
        }
        if !window.is_invalid() {
            // A layered window paints nothing until its opacity is set.
            // SAFETY: `window` is the window created above.
            unsafe {
                let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
                // In no picture of the screen: the agent's own screenshots
                // show what is under the light, not the light (Windows 10
                // 2004 and later; before that it is simply pictured).
                let _ = SetWindowDisplayAffinity(window, WDA_EXCLUDEFROMCAPTURE);
            }
            made = window;
        }
    }
    // The hook does not depend on the window: it is installed either way.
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
    }
    if hook.is_ok() {
        // Said before the light can be shown: the light's text, and what
        // the model is told of the stop key, go by it. Without the hook the
        // light still says that the agent works — and, since 0.21.0, says
        // that the key is not there.
        KEY_ARMED.store(true, Ordering::SeqCst);
    }
    if !made.is_invalid() {
        LIGHT.store(made.0 as usize, Ordering::SeqCst);
    }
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
    // one. Were it ever to, this thread would be gone with the key and the
    // light while the app went on promising both (a final security review
    // note): from here it promises neither.
    KEY_ARMED.store(false, Ordering::SeqCst);
    LIGHT.store(0, Ordering::SeqCst);
}

unsafe extern "system" fn light_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_APP_SHOW => {
            let light = match wparam.0 {
                1 => Light::Working,
                2 => Light::Stopped,
                _ => Light::Off,
            };
            // SAFETY: `window` is this module's own window, and only its
            // own two timers are ever set on it.
            unsafe {
                let _ = KillTimer(Some(window), STOPPED_TIMER);
                let _ = KillTimer(Some(window), CHORD_TIMER);
                match light {
                    Light::Off => {
                        PENDING.store(0, Ordering::SeqCst);
                        let _ = ShowWindow(window, SW_HIDE);
                    }
                    Light::Working => {
                        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                        if PENDING.load(Ordering::SeqCst) > 0 {
                            // A count is good only as long as the chord's
                            // window: then it starts over, and the strip
                            // says so by itself. Re-armed at every press.
                            SetTimer(
                                Some(window),
                                CHORD_TIMER,
                                STOP_WINDOW.as_millis() as u32,
                                None,
                            );
                        }
                    }
                    Light::Stopped => {
                        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
                        SetTimer(
                            Some(window),
                            STOPPED_TIMER,
                            STOPPED_LINGER.as_millis() as u32,
                            None,
                        );
                    }
                }
                let _ = InvalidateRect(Some(window), None, false);
            }
            LRESULT(0)
        }
        WM_TIMER => {
            // Only this module's own two timers are ever set on the window,
            // and the message says which one fired. A turn that began
            // inside the stopped light's linger keeps its light: a timer
            // left over from the stop hides nothing while one runs, and
            // never fires twice.
            // SAFETY: `window` is this module's own window.
            unsafe {
                if wparam.0 == CHORD_TIMER {
                    // The chord's window closed on fewer than three presses:
                    // the count is over.
                    PENDING.store(0, Ordering::SeqCst);
                    let _ = InvalidateRect(Some(window), None, false);
                    return LRESULT(0);
                }
                let _ = KillTimer(Some(window), STOPPED_TIMER);
                if !WORKING.load(Ordering::SeqCst) {
                    let _ = ShowWindow(window, SW_HIDE);
                }
            }
            LRESULT(0)
        }
        WM_ERASEBKGND => LRESULT(1),
        WM_PAINT => {
            let mut paint = Default::default();
            // SAFETY: BeginPaint is paired with EndPaint on the same window
            // inside WM_PAINT, and every call takes that window or its DC.
            unsafe {
                let dc = BeginPaint(window, &mut paint);
                let stop = reason();
                let stopped_now = stop.is_some();
                let brush = if stopped_now {
                    BRUSH_STOPPED.load(Ordering::SeqCst)
                } else {
                    BRUSH_WORKING.load(Ordering::SeqCst)
                };
                let font = FONT.load(Ordering::SeqCst);
                let mut client = RECT::default();
                let _ = GetClientRect(window, &mut client);
                if brush != 0 {
                    FillRect(dc, &client, HBRUSH(brush as *mut c_void));
                }
                // The font is put back when the paint is over: a DC's
                // objects belong to whoever owned it first.
                let previous =
                    (font != 0).then(|| SelectObject(dc, HFONT(font as *mut c_void).into()));
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, COLORREF(LIGHT_TEXT));
                let text = strip_text(
                    stop.as_ref(),
                    KEY_ARMED.load(Ordering::SeqCst),
                    PENDING.load(Ordering::SeqCst),
                );
                let mut units: Vec<u16> = text.encode_utf16().collect();
                // A name long enough to run past the light ends in an
                // ellipsis, not off its edge.
                DrawTextW(
                    dc,
                    &mut units,
                    &mut client,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_END_ELLIPSIS,
                );
                if let Some(previous) = previous {
                    SelectObject(dc, previous);
                }
                let _ = EndPaint(window, &paint);
            }
            LRESULT(0)
        }
        // SAFETY: the default procedure is the right handler for the rest.
        _ => unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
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
                // The chord's lock is let go before the brake's is taken:
                // `begin_turn` takes them both, the other way round.
                let counted = CHORD
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .press(Instant::now());
                PENDING.store(counted, Ordering::SeqCst);
                if counted == STOP_PRESSES {
                    brake(StopReason::Key);
                } else {
                    // One press, or two: shown at once, so the person sees
                    // the count go down — and sees it start over when the
                    // window closes (the chord's own timer).
                    show(Light::Working);
                }
            }
        }
    }
    // Never swallow a key.
    // SAFETY: no preconditions.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

/// The band the light covers on screen — (left, top, right, bottom) — while
/// it is shown. For the live test that pictures the band and looks under it.
#[cfg(test)]
pub(crate) fn light_ready() -> bool {
    LIGHT.load(Ordering::SeqCst) != 0
}

#[cfg(test)]
pub(crate) fn light_rect() -> Option<(i32, i32, i32, i32)> {
    let window = HWND(LIGHT.load(Ordering::SeqCst) as _);
    let mut rect = RECT::default();
    // SAFETY: the handle is a window this module created and owns, or null
    // before that — both calls simply fail; `rect` outlives the call.
    let shown = unsafe { IsWindowVisible(window) }.as_bool()
        && unsafe { GetWindowRect(window, &mut rect) }.is_ok();
    shown.then_some((rect.left, rect.top, rect.right, rect.bottom))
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

    /// The strip's count is the chord's: one press, then two, then the
    /// third that stops; presses from before the window are not of it.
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

    /// What the person sees, in every state (0.21.0): after a stop, its own
    /// words; while a turn runs, the count going down — and with no key in
    /// the run, that the key is not there, never a count nobody can press.
    #[test]
    fn the_strip_says_what_stopped_the_turn_and_counts_the_key_down() {
        // While a turn runs, the key armed: three, then two more, then one.
        assert_eq!(
            strip_text(None, true, 0),
            "Deeparzak's agent is working on this computer  \u{2014}  press Esc 3 times to stop it"
        );
        assert_eq!(
            strip_text(None, true, 1),
            "Deeparzak's agent is working on this computer  \u{2014}  press Esc 2 more times to stop it",
            "the first press is seen at once"
        );
        assert_eq!(
            strip_text(None, true, 2),
            "Deeparzak's agent is working on this computer  \u{2014}  press Esc 1 more time to stop it",
            "and the second"
        );
        // The hook could not be made: the strip says the key is not there
        // and what to use instead — whatever a count would say.
        assert_eq!(
            strip_text(None, false, 0),
            "Deeparzak's agent is working  \u{2014}  Esc is unavailable here: use the app's Stop button"
        );
        assert_eq!(strip_text(None, false, 2), strip_text(None, false, 0));
        // After a stop, whoever stopped it — and the words are the reason's
        // own, the same ones the turn's error and the tools carry.
        for (reason, words) in [
            (StopReason::Key, "you pressed Esc 3 times"),
            (StopReason::Button, "you pressed Stop"),
            (StopReason::Clear, "you pressed Clear"),
            (StopReason::Account, "this computer left its account"),
        ] {
            assert_eq!(
                strip_text(Some(&reason), true, 0),
                format!("Deeparzak's agent stopped  \u{2014}  {words}")
            );
            assert_eq!(
                strip_text(Some(&reason), false, 2),
                strip_text(Some(&reason), true, 0),
                "a stop is said the same with or without the key"
            );
        }
        let remote = StopReason::Remote("Laptop".to_owned());
        assert_eq!(
            strip_text(Some(&remote), true, 0),
            "Deeparzak's agent stopped  \u{2014}  Laptop stopped it from another computer"
        );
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
        // No window in a unit test: these must simply do nothing.
        assert_eq!(LIGHT.load(Ordering::SeqCst), 0);
        assert!(!WORKING.load(Ordering::SeqCst), "idle to begin with");
        working_light(true);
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
        working_light(false);
        brake(StopReason::Key);
        brake(StopReason::Button);
        working_light(false);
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
        assert_eq!(PENDING.load(Ordering::SeqCst), 0, "and so does the count");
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

    #[test]
    fn scale_is_never_below_one_hundred_percent() {
        SCALE_PCT.store(100, Ordering::SeqCst);
        assert_eq!(scaled(LIGHT_WIDTH), LIGHT_WIDTH);
        SCALE_PCT.store(150, Ordering::SeqCst);
        assert_eq!(scaled(LIGHT_WIDTH), LIGHT_WIDTH * 150 / 100);
        SCALE_PCT.store(0, Ordering::SeqCst);
        assert_eq!(scaled(LIGHT_WIDTH), LIGHT_WIDTH, "an unread scale is 100%");
        SCALE_PCT.store(100, Ordering::SeqCst);
    }

    /// What the live tests wait for: the light's window, or nothing.
    fn wait_for_the_light() -> usize {
        let mut handle = 0;
        for _ in 0..40 {
            handle = LIGHT.load(Ordering::SeqCst);
            if handle != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_ne!(handle, 0, "the light's window was never created");
        handle
    }

    /// Whether the light is on screen just now.
    fn light_is_visible(handle: usize) -> bool {
        // SAFETY: the handle is a window this module created and owns.
        unsafe { IsWindowVisible(HWND(handle as _)).as_bool() }
    }

    /// live: shows the light on this desktop, hides it, and shows the red
    /// stopped light. The unit tests above touch the same statics, and this
    /// one waits on real windows: run it on its own (`--ignored`).
    #[test]
    #[ignore]
    fn the_light_appears_and_disappears_on_request() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        start();
        let handle = wait_for_the_light();
        let settle = |want: bool| {
            for _ in 0..20 {
                if light_is_visible(handle) == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        working_light(true);
        settle(true);
        assert!(light_is_visible(handle), "the light did not show");
        working_light(false);
        settle(false);
        assert!(!light_is_visible(handle), "the light did not hide");
        brake(StopReason::Key);
        settle(true);
        assert!(light_is_visible(handle), "the stopped light did not show");
        // Its timer hides it again.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        settle(false);
        assert!(
            !light_is_visible(handle),
            "the stopped light did not hide by its timer"
        );
        begin_turn();
    }

    /// live: the stop lands while a request is in flight, and the red light's
    /// four seconds run out before the turn ends. The security review of the
    /// stop key found the light then staying up until the next turn. Run on
    /// its own (`--ignored`): the unit tests above touch the same statics.
    #[test]
    #[ignore]
    fn live_the_stopped_light_goes_out_after_a_turn_that_outlasted_its_timer() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        start();
        let handle = wait_for_the_light();
        let settle = |want: bool| {
            for _ in 0..20 {
                if light_is_visible(handle) == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        begin_turn();
        working_light(true);
        settle(true);
        assert!(light_is_visible(handle), "the working light did not show");
        // The turn runs on past the red light's four seconds: its timer
        // fires, and hides nothing while a turn is on.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        assert!(
            light_is_visible(handle),
            "a turn that still runs keeps its light"
        );
        // The turn ends: the red light stays up, to be seen …
        working_light(false);
        settle(true);
        assert!(
            light_is_visible(handle),
            "the stopped light did not stay to be seen"
        );
        // … and goes out by itself.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        settle(false);
        assert!(
            !light_is_visible(handle),
            "the stopped light stayed up after the turn"
        );
        begin_turn();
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
    /// of the stop key but Windows delivering it. The strip counts two, then
    /// one to go; the third takes the brake with the key's own reason, and
    /// the stopped light shows. An injected press counts for nothing, and a
    /// count left alone ends with its window. Run on its own (`--ignored`).
    #[test]
    #[ignore]
    fn live_three_presses_through_the_hook_procedure_count_down_and_stop_the_turn() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        start();
        let handle = wait_for_the_light();
        let settle = |want: bool| {
            for _ in 0..20 {
                if light_is_visible(handle) == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        begin_turn();
        working_light(true);
        let press = || {
            press_escape(true, false);
            press_escape(false, false);
        };
        press();
        assert_eq!(reason(), None);
        assert_eq!(
            PENDING.load(Ordering::SeqCst),
            1,
            "the first press is counted"
        );
        press();
        assert_eq!(reason(), None, "two presses stop nothing");
        assert_eq!(PENDING.load(Ordering::SeqCst), 2);
        // The agent's own keystrokes are not the person's.
        press_escape(true, true);
        press_escape(false, true);
        assert_eq!(
            PENDING.load(Ordering::SeqCst),
            2,
            "an injected press is not counted"
        );
        // A count left alone ends with its window — the strip's own timer.
        std::thread::sleep(STOP_WINDOW + Duration::from_millis(600));
        assert_eq!(
            PENDING.load(Ordering::SeqCst),
            0,
            "the count outlived its window"
        );
        // Three inside the window: the brake, by the key.
        press();
        press();
        press();
        assert_eq!(reason(), Some(StopReason::Key));
        assert_eq!(PENDING.load(Ordering::SeqCst), STOP_PRESSES);
        settle(true);
        assert!(light_is_visible(handle), "the stopped light did not show");
        working_light(false);
        begin_turn();
    }

    /// live: every sentence the strip says is no wider than the light, as
    /// the light's own font measures it on this desktop — the count, the
    /// key-less line, and a stop by each reason with a name of the most
    /// characters a label may have. Run on its own (`--ignored`).
    #[test]
    #[ignore]
    fn live_every_strip_text_fits_the_light() {
        let _one_at_a_time = BRAKE_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        start();
        let _ = wait_for_the_light();
        let font = FONT.load(Ordering::SeqCst);
        assert_ne!(font, 0, "the light's font was never made");
        // SAFETY: a memory DC needs no window and is deleted right after;
        // the font is the light's own, put back before that.
        unsafe {
            let dc = CreateCompatibleDC(None);
            assert!(!dc.is_invalid(), "no memory DC to measure with");
            let previous = SelectObject(dc, HFONT(font as *mut c_void).into());
            let width = |text: &str| {
                let units: Vec<u16> = text.encode_utf16().collect();
                let mut size = SIZE::default();
                assert!(
                    GetTextExtentPoint32W(dc, &units, &mut size).as_bool(),
                    "the light's own font could not measure its sentence"
                );
                size.cx
            };
            let room = scaled(LIGHT_WIDTH) - 16;
            let longest_name = "x".repeat(32);
            let sentences = [
                strip_text(None, true, 0),
                strip_text(None, true, 1),
                strip_text(None, true, 2),
                strip_text(None, false, 0),
                strip_text(Some(&StopReason::Key), true, 0),
                strip_text(Some(&StopReason::Button), true, 0),
                strip_text(Some(&StopReason::Account), true, 0),
                strip_text(Some(&StopReason::Remote("Laptop".to_owned())), true, 0),
                strip_text(Some(&StopReason::Remote("Studio PC".to_owned())), true, 0),
                strip_text(Some(&StopReason::Remote(longest_name)), true, 0),
            ];
            let mut measured = Vec::new();
            for text in &sentences {
                let wide = width(text);
                eprintln!("[brake] {wide} of {room} px: {text}");
                measured.push((text.clone(), wide));
            }
            SelectObject(dc, previous);
            let _ = DeleteDC(dc);
            // A name may be as long as a label and run past the light: that
            // sentence ends in an ellipsis, and is not held to the room.
            for (text, wide) in &measured[..measured.len() - 1] {
                assert!(
                    wide <= &room,
                    "wider than the light by the light's own font: {text}"
                );
            }
        }
    }
}
