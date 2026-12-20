//! The person's brake, and the light that says the agent is working.
//!
//! An agent that can drive the whole computer needs one visible sign, and
//! one way to stop it that does not depend on the app's own window.
//!
//! * **The light** — a small always-on-top, click-through strip at the top
//!   of the primary monitor, shown while a turn runs ("Deeparzak's agent is
//!   working on this computer"). It never takes focus, and the pointer goes
//!   straight through it.
//! * **The brake** — the person presses the Escape key three times within a
//!   second: every input plan stops before its next group, and the turn
//!   ends at its next step. Only PHYSICAL presses count: an injected Escape
//!   (`LLKHF_INJECTED`) is the agent's own input and must not trip its own
//!   brake — so keys sent by a macro or a remote-control tool do not count
//!   either.
//!
//! One thread owns the keyboard hook and the window (a low-level hook needs
//! a message loop on the thread that installed it). Both are best-effort:
//! if either cannot be made, the agent works as before, without a light.
//! Nothing here logs keys (invariant 6): the hook counts one key's press
//! times and passes everything on untouched.

use std::ffi::c_void;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CLEARTYPE_QUALITY, CLIP_DEFAULT_PRECIS, CreateFontW, CreateSolidBrush,
    DEFAULT_CHARSET, DEFAULT_PITCH, DT_CENTER, DT_SINGLELINE, DT_VCENTER, DrawTextW, EndPaint,
    FF_DONTCARE, FillRect, GetDC, GetDeviceCaps, HBRUSH, HFONT, InvalidateRect, LOGPIXELSX,
    OUT_DEFAULT_PRECIS, ReleaseDC, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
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

/// For the live test that pictures the light's band ([`light_rect`]).
#[cfg(test)]
use windows::Win32::UI::WindowsAndMessaging::{GetWindowRect, IsWindowVisible};

/// Set while a turn runs: the brake counts only then (Esc three times in a
/// second also happens in ordinary use, and would read as a stop it is not).
static WORKING: AtomicBool = AtomicBool::new(false);
/// Set while the person has braked; cleared when the next turn begins.
static STOPPED: AtomicBool = AtomicBool::new(false);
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

/// Whether the person braked since this turn began.
pub(crate) fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

/// A turn begins: a brake belongs to the turn it stopped, not the next, and
/// neither do presses from before it.
pub(crate) fn begin_turn() {
    STOPPED.store(false, Ordering::SeqCst);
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
const STOPPED_LINGER: Duration = Duration::from_secs(4);

/// Three Escape presses this close together are a stop.
const STOP_WINDOW: Duration = Duration::from_millis(1000);
const STOP_PRESSES: usize = 3;

/// The last presses, newest last.
#[derive(Default)]
struct Chord {
    times: Vec<Instant>,
}

impl Chord {
    /// One more press at `now`; true when it completes the chord.
    fn press(&mut self, now: Instant) -> bool {
        self.times.push(now);
        if self.times.len() > STOP_PRESSES {
            self.times.remove(0);
        }
        completes_stop(&self.times)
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
const WORKING_TEXT: &str =
    "Deeparzak's agent is working on this computer  \u{2014}  press Esc 3 times to stop it";
/// The same, for a run in which the stop key's hook could not be made: it
/// promises nothing that does not work.
const WORKING_TEXT_NO_KEY: &str = "Deeparzak's agent is working on this computer";
const STOPPED_TEXT: &str = "Deeparzak's agent stopped  \u{2014}  you pressed Esc 3 times";
/// The sizes at 96 dpi; scaled by [`SCALE_PCT`].
const LIGHT_WIDTH: i32 = 640;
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
        // light still says that the agent works — and promises no key.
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
            // SAFETY: `window` is this module's own window.
            unsafe {
                let _ = KillTimer(Some(window), STOPPED_TIMER);
                match light {
                    Light::Off => {
                        let _ = ShowWindow(window, SW_HIDE);
                    }
                    Light::Working => {
                        let _ = ShowWindow(window, SW_SHOWNOACTIVATE);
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
            // Only this module's own timer is ever set on the window. A
            // turn that began inside the linger keeps its light: a timer
            // left over from the stop hides nothing while one runs, and
            // never fires twice.
            // SAFETY: `window` is this module's own window.
            unsafe {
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
                let stopped_now = stopped();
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
                let working = if KEY_ARMED.load(Ordering::SeqCst) {
                    WORKING_TEXT
                } else {
                    WORKING_TEXT_NO_KEY
                };
                let mut text: Vec<u16> = if stopped_now {
                    STOPPED_TEXT.encode_utf16().collect()
                } else {
                    working.encode_utf16().collect()
                };
                DrawTextW(
                    dc,
                    &mut text,
                    &mut client,
                    DT_CENTER | DT_VCENTER | DT_SINGLELINE,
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
                let braked = CHORD
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .press(Instant::now());
                if braked {
                    // Said first and remembered after: a request queued
                    // before the worker can see the stop is always ordered
                    // before whatever that worker asks of the light next.
                    show(Light::Stopped);
                    STOPPED.store(true, Ordering::SeqCst);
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

    #[test]
    fn three_presses_inside_the_window_stop_and_otherwise_not() {
        assert!(!completes_stop(&times(&[0])), "one press");
        assert!(!completes_stop(&times(&[0, 400])), "two presses");
        assert!(completes_stop(&times(&[0, 400, 800])), "three, quick");
        assert!(completes_stop(&times(&[0, 0, 0])), "three at once");
        assert!(completes_stop(&times(&[0, 500, 1000])), "the window's edge");
        assert!(!completes_stop(&times(&[0, 500, 1001])), "just outside");
        assert!(!completes_stop(&times(&[0, 1000, 2000])), "slow");
    }

    #[test]
    fn only_the_three_newest_presses_count() {
        let base = Instant::now();
        let mut chord = Chord::default();
        assert!(!chord.press(base));
        assert!(!chord.press(base + Duration::from_millis(100)));
        assert!(chord.press(base + Duration::from_millis(200)), "completes");
        // Presses from long before do not help two new ones: not a chord.
        let mut chord = Chord::default();
        assert!(!chord.press(base));
        assert!(!chord.press(base + Duration::from_millis(100)));
        assert!(!chord.press(base + Duration::from_millis(5_000)));
        assert!(
            !chord.press(base + Duration::from_millis(5_100)),
            "the old two do not count"
        );
        // A third quick one does: the three newest are inside the window.
        assert!(chord.press(base + Duration::from_millis(5_200)));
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

    /// One test for the shared statics: they are process-wide, so their
    /// story is told here in one sequence rather than across tests that run
    /// in parallel.
    #[test]
    fn the_brake_is_armed_for_a_turn_and_ends_with_it() {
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
            assert!(!chord.press(base));
            assert!(!chord.press(base + Duration::from_millis(100)));
        }
        working_light(false);
        STOPPED.store(true, Ordering::SeqCst);
        working_light(false);
        assert!(stopped(), "the brake outlives the turn it stopped");
        assert!(
            !WORKING.load(Ordering::SeqCst),
            "and counts for nothing while idle"
        );
        begin_turn();
        assert!(!stopped(), "a brake ends when the next turn begins");
        // `begin_turn` takes the same lock: never held across it.
        {
            let mut chord = CHORD.lock().unwrap_or_else(|p| p.into_inner());
            assert!(
                !chord.press(base + Duration::from_millis(200)),
                "a press from before the turn does not complete a chord"
            );
            assert!(
                !chord.press(base + Duration::from_millis(300)),
                "the second of three"
            );
            assert!(
                chord.press(base + Duration::from_millis(400)),
                "the third completes it"
            );
        }
        begin_turn();
        assert!(
            !CHORD
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .press(base + Duration::from_millis(500)),
            "the new turn starts with no presses"
        );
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

    /// live: shows the light on this desktop, hides it, and shows the red
    /// stopped light. The unit tests above touch the same statics, and this
    /// one waits on real windows: run it on its own (`--ignored`).
    #[test]
    #[ignore]
    fn the_light_appears_and_disappears_on_request() {
        start();
        let mut handle = 0;
        for _ in 0..40 {
            handle = LIGHT.load(Ordering::SeqCst);
            if handle != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_ne!(handle, 0, "the light's window was never created");
        let window = HWND(handle as _);
        let visible = || unsafe { IsWindowVisible(window).as_bool() };
        let settle = |want: bool| {
            for _ in 0..20 {
                if visible() == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        working_light(true);
        settle(true);
        assert!(visible(), "the light did not show");
        working_light(false);
        settle(false);
        assert!(!visible(), "the light did not hide");
        show(Light::Stopped);
        settle(true);
        assert!(visible(), "the stopped light did not show");
        // Its timer hides it again.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        settle(false);
        assert!(!visible(), "the stopped light did not hide by its timer");
    }

    /// live: the stop lands while a request is in flight, and the red light's
    /// four seconds run out before the turn ends. The security review of the
    /// stop key found the light then staying up until the next turn. Run on
    /// its own (`--ignored`): the unit tests above touch the same statics.
    #[test]
    #[ignore]
    fn live_the_stopped_light_goes_out_after_a_turn_that_outlasted_its_timer() {
        start();
        let mut handle = 0;
        for _ in 0..40 {
            handle = LIGHT.load(Ordering::SeqCst);
            if handle != 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        assert_ne!(handle, 0, "the light's window was never created");
        let window = HWND(handle as _);
        let visible = || unsafe { IsWindowVisible(window).as_bool() };
        let settle = |want: bool| {
            for _ in 0..20 {
                if visible() == want {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        };
        begin_turn();
        working_light(true);
        settle(true);
        assert!(visible(), "the working light did not show");
        // The brake, as the hook leaves it behind: the red light shown, and
        // then the stop remembered.
        show(Light::Stopped);
        STOPPED.store(true, Ordering::SeqCst);
        // The turn runs on past the red light's four seconds: its timer
        // fires, and hides nothing while a turn is on.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        assert!(visible(), "a turn that still runs keeps its light");
        // The turn ends: the red light stays up, to be seen …
        working_light(false);
        settle(true);
        assert!(visible(), "the stopped light did not stay to be seen");
        // … and goes out by itself.
        std::thread::sleep(STOPPED_LINGER + Duration::from_millis(500));
        settle(false);
        assert!(!visible(), "the stopped light stayed up after the turn");
        begin_turn();
    }
}
