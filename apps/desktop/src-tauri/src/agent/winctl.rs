//! Window management (ADR-012 release B): enumerate, focus, minimize,
//! and gracefully close top-level windows — sharper than screenshot
//! clicking for "close that error dialog" / "bring the browser front" —
//! and place one: move, resize, maximise, restore, or snap it to half of
//! a monitor.
//!
//! Reviewed unsafe (the `apps/desktop` scope note): EnumWindows and
//! EnumDisplayMonitors with boxed Vec receivers in LPARAM; every call
//! checked; titles capped.

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindowPlacement, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, IsWindowVisible, IsZoomed, PostMessageW,
    SHOW_WINDOW_CMD, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowPos, ShowWindowAsync, WINDOWPLACEMENT, WM_CLOSE,
};
use windows::core::{BOOL, PWSTR};

/// One visible top-level window. `handle` is the HWND as usize (the tool
/// surface stays plain numbers/strings).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WindowInfo {
    pub handle: usize,
    pub title: String,
    pub minimized: bool,
    pub pid: u32,
    /// (left, top, right, bottom) in screen pixels. A minimised window's is
    /// where it comes back when restored — its own rect is then the
    /// off-screen icon position.
    pub rect: (i32, i32, i32, i32),
    pub maximized: bool,
    /// The executable's file name (`notepad.exe`); "unknown" when the
    /// process cannot be asked.
    pub process: String,
}

/// What [`arrange`] does with a window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Arrange {
    /// Move to (x, y) and/or resize to w × h: what is `Some` changes, the
    /// rest stays as it is.
    MoveResize {
        x: Option<i32>,
        y: Option<i32>,
        w: Option<i32>,
        h: Option<i32>,
    },
    Maximize,
    Restore,
    /// The left / right half of the work area of the monitor that holds
    /// most of the window.
    SnapLeft,
    SnapRight,
}

/// Row cap for the listing (plenty for a human desktop).
const LIST_CAP: usize = 100;
/// Window classes the shell owns, which a person would not call windows:
/// the desktop, the bars behind the taskbar, the taskbar. Upper case.
const SHELL_CLASSES: [&str; 4] = [
    "PROGMAN",
    "WORKERW",
    "SHELL_TRAYWND",
    "SHELL_SECONDARYTRAYWND",
];
/// How long a window is given to have moved once it was asked: its own
/// thread does the moving.
const PLACE_WAIT: Duration = Duration::from_secs(2);
const TITLE_CAP: usize = 120;
/// A process name at most this long (it is another program's text).
const PROCESS_CAP: usize = 64;

/// (left, top, right, bottom) in screen pixels.
type Rect = (i32, i32, i32, i32);

/// One display monitor: all of it, and the work area the taskbar leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Monitor {
    screen: Rect,
    work: Rect,
}

/// Text another program chose — a window title, a process or a control
/// name — as the model may see it: the rule of `plain_text` in
/// `agent/mod.rs` (each control, invisible or bracket character is one
/// space, so no name can forge an id or an instruction), trimmed, at most
/// `most` characters.
pub(crate) fn clean_text(raw: &str, most: usize) -> String {
    raw.chars()
        .map(|c| {
            if crate::chat::is_invisible_char(c) || matches!(c, '[' | ']') {
                ' '
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .chars()
        .take(most)
        .collect::<String>()
        .trim()
        .to_owned()
}

pub fn list_windows() -> Vec<WindowInfo> {
    let mut out: Vec<WindowInfo> = Vec::new();
    let boxed = &mut out as *mut Vec<WindowInfo>;
    unsafe {
        let _ = EnumWindows(Some(enum_proc), LPARAM(boxed as isize));
    }
    out.sort_by_key(|w| w.title.to_lowercase());
    out
}

unsafe extern "system" fn enum_proc(hwnd: HWND, lparam: LPARAM) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<WindowInfo>) };
    // The cap counts what is listed: every filter below comes first.
    if out.len() >= LIST_CAP {
        return BOOL(0); // stop enumerating
    }
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || shell_window(hwnd) {
            return BOOL(1);
        }
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(hwnd, Some(&mut pid));
        // The assistant never operates its own app (ADR-015): its windows
        // are not listed, so the focus / minimize / close verbs cannot
        // target them. Asked before the title: a window of this app's own
        // is not even read.
        if pid == std::process::id() {
            return BOOL(1);
        }
        let len = GetWindowTextLengthW(hwnd);
        if len <= 0 {
            return BOOL(1); // no title — not a user window
        }
        let take = len.min(TITLE_CAP as i32) as usize;
        let mut buf = vec![0u16; take + 1];
        let copied = GetWindowTextW(hwnd, &mut buf);
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buf[..copied as usize]);
        if title.trim().is_empty() {
            return BOOL(1);
        }
        let (minimized, maximized) = (IsIconic(hwnd).as_bool(), IsZoomed(hwnd).as_bool());
        out.push(WindowInfo {
            handle: hwnd.0 as usize,
            title,
            minimized,
            pid,
            rect: listed_rect(hwnd, minimized),
            maximized,
            process: process_name(pid),
        });
    }
    BOOL(1)
}

/// Whether a window is the shell's own, which a person would not call a
/// window: the desktop ("Program Manager"), the bars behind the taskbar,
/// the taskbar — or one Windows counts as visible and a person never sees,
/// a cloaked one (a suspended Store app's, a shell host that is off
/// screen). Measured 2026-12-20: the desktop was listed, and a needle such
/// as "program" or "manager" took it — for a close, a move.
fn shell_window(hwnd: HWND) -> bool {
    let mut name = [0u16; 64];
    // SAFETY: the buffer is this call's and outlives the call; the handle
    // is the enumeration's.
    let length = unsafe { GetClassNameW(hwnd, &mut name) }.clamp(0, name.len() as i32) as usize;
    if is_shell_class(&String::from_utf16_lossy(&name[..length])) {
        return true;
    }
    let mut cloaked: i32 = 0;
    // SAFETY: dwmapi.dll is part of Windows 8 and later; the pointer and
    // its size are this call's.
    unsafe {
        DwmGetWindowAttribute(
            hwnd,
            DWMWA_CLOAKED,
            (&mut cloaked as *mut i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    }
    .is_ok()
        && cloaked != 0
}

/// Whether a window class is one the shell owns ([`SHELL_CLASSES`]).
fn is_shell_class(class: &str) -> bool {
    let upper = class.to_ascii_uppercase();
    SHELL_CLASSES.contains(&upper.as_str())
}

/// The rect a window is listed with. Not minimised: its own. Minimised:
/// where it comes back when restored — its own rect is then the off-screen
/// icon position (-32000, -32000), no use to click or snap with.
fn listed_rect(hwnd: HWND, minimized: bool) -> Rect {
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is a handle the enumeration just handed over; `rect` outlives the call.
    let own = unsafe { GetWindowRect(hwnd, &mut rect) }
        .is_ok()
        .then(|| tuple(rect));
    if !minimized {
        return own.unwrap_or((0, 0, 0, 0));
    }
    restore_rect(hwnd).unwrap_or_else(|| own.unwrap_or((0, 0, 0, 0)))
}

/// Where a window comes back to when it is restored from maximised or
/// minimised — its normal position, in screen pixels; `None` when Windows
/// does not say.
fn restore_rect(hwnd: HWND) -> Option<Rect> {
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle is one a listing just read; `placement` is
    // initialised to its own size, as the call requires.
    unsafe { GetWindowPlacement(hwnd, &mut placement) }.ok()?;
    Some(work_to_screen(
        tuple(placement.rcNormalPosition),
        &list_monitors(),
    ))
}

/// A rect in window-placement (work-area) coordinates as screen pixels:
/// the taskbar strip is added back on the monitor that holds most of it.
fn work_to_screen(rect: Rect, monitors: &[Monitor]) -> Rect {
    let Some(monitor) = main_monitor(rect, monitors) else {
        return rect;
    };
    let (dx, dy) = (
        monitor.work.0 - monitor.screen.0,
        monitor.work.1 - monitor.screen.1,
    );
    (rect.0 + dx, rect.1 + dy, rect.2 + dx, rect.3 + dy)
}

/// The executable's file name of a process (`notepad.exe`); "unknown"
/// when it cannot be asked — a protected or already-finished process.
fn process_name(pid: u32) -> String {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is asked for with the least right that reads a
    // name and closed on every path; the buffer is `buf`, of the length
    // passed alongside.
    let full = unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return "unknown".to_owned();
        };
        let asked = QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        );
        let _ = CloseHandle(process);
        asked
            .is_ok()
            .then(|| String::from_utf16_lossy(&buf[..len as usize]))
    };
    full.and_then(|full| {
        Path::new(&full)
            .file_name()
            .map(|name| clean_text(&name.to_string_lossy(), PROCESS_CAP))
    })
    .filter(|name| !name.is_empty())
    .unwrap_or_else(|| "unknown".to_owned())
}

fn tuple(rect: RECT) -> Rect {
    (rect.left, rect.top, rect.right, rect.bottom)
}

/// Every display monitor, with the area left when the taskbar is cut out.
fn list_monitors() -> Vec<Monitor> {
    let mut out: Vec<Monitor> = Vec::new();
    let boxed = &mut out as *mut Vec<Monitor>;
    unsafe {
        // SAFETY: `boxed` is `out`, alive for the whole call; no device context or clip rect is passed.
        let _ = EnumDisplayMonitors(None, None, Some(monitor_proc), LPARAM(boxed as isize));
    }
    out
}

unsafe extern "system" fn monitor_proc(
    hmonitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    let out = unsafe { &mut *(lparam.0 as *mut Vec<Monitor>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: the handle is the enumeration's own; `info` is initialised
    // to its size and outlives the call.
    if unsafe { GetMonitorInfoW(hmonitor, &mut info) }.as_bool() {
        out.push(Monitor {
            screen: tuple(info.rcMonitor),
            work: tuple(info.rcWork),
        });
    }
    BOOL(1)
}

/// The area two rects share; 0 when they do not meet.
fn overlap_area(a: Rect, b: Rect) -> i64 {
    let width = (i64::from(a.2.min(b.2)) - i64::from(a.0.max(b.0))).max(0);
    let height = (i64::from(a.3.min(b.3)) - i64::from(a.1.max(b.1))).max(0);
    width * height
}

/// The monitor that holds most of `rect`: the one it shares the most area
/// with (the first of equals). `None` when it lies on none — a window off
/// every screen, or no monitor listed.
fn main_monitor(rect: Rect, monitors: &[Monitor]) -> Option<&Monitor> {
    let mut best: Option<(&Monitor, i64)> = None;
    for monitor in monitors {
        let shared = overlap_area(rect, monitor.screen);
        if shared > best.map_or(0, |(_, area)| area) {
            best = Some((monitor, shared));
        }
    }
    best.map(|(monitor, _)| monitor)
}

/// The work area a window is snapped to: that of the monitor holding most
/// of it, else the primary monitor's (its top-left corner is the origin of
/// the screen). `None` when no monitor is known — then nothing is sized.
fn snap_work_area(rect: Rect, monitors: &[Monitor]) -> Option<Rect> {
    main_monitor(rect, monitors)
        .or_else(|| {
            monitors
                .iter()
                .find(|monitor| monitor.screen.0 == 0 && monitor.screen.1 == 0)
        })
        .map(|monitor| monitor.work)
}

/// Where a snapped window goes: the left or right half of a work area,
/// its full height.
fn snap_rect(work: Rect, right: bool) -> Rect {
    let half = work.0 + (work.2 - work.0) / 2;
    if right {
        (half, work.1, work.2, work.3)
    } else {
        (work.0, work.1, half, work.3)
    }
}

/// Said for a move/resize whose far edge would run past the last pixel
/// Windows can place.
const TOO_FAR: &str = "that is too far out or too large: the window's far edge must stay within \
                       about 2 billion pixels of its near one";

/// What a move/resize asks for, worked out from the window's current rect:
/// where the window goes, and what to say was done.
fn move_resize_plan(
    x: Option<i32>,
    y: Option<i32>,
    w: Option<i32>,
    h: Option<i32>,
    current: Rect,
) -> Result<(Rect, String), String> {
    if x.is_none() && y.is_none() && w.is_none() && h.is_none() {
        return Err("nothing to move or resize: give x, y, w or h".to_owned());
    }
    if w.is_some_and(|size| size <= 0) || h.is_some_and(|size| size <= 0) {
        return Err("a size must be positive".to_owned());
    }
    // In 64 bits: two edges given to the last of the 32-bit range must
    // meet with an answer, not wrap around to the other end of the screen.
    let wide = |value: i32| i64::from(value);
    let (left, top) = (
        x.map_or_else(|| wide(current.0), wide),
        y.map_or_else(|| wide(current.1), wide),
    );
    let (width, height) = (
        w.map_or_else(|| wide(current.2) - wide(current.0), wide),
        h.map_or_else(|| wide(current.3) - wide(current.1), wide),
    );
    let fits = |value: i64| i32::try_from(value).ok();
    let (Some(right), Some(bottom)) = (fits(left + width), fits(top + height)) else {
        return Err(TOO_FAR.to_owned());
    };
    let (left, top) = (left as i32, top as i32);
    let (width, height) = (
        width.clamp(0, i64::from(i32::MAX)) as i32,
        height.clamp(0, i64::from(i32::MAX)) as i32,
    );
    let mut done = Vec::new();
    if x.is_some() || y.is_some() {
        done.push(format!("moved to ({left}, {top})"));
    }
    if w.is_some() || h.is_some() {
        done.push(format!("resized to {width} x {height}"));
    }
    Ok(((left, top, right, bottom), done.join(", ")))
}

/// Case-insensitive substring match; first hit wins.
pub(crate) fn find_by_title(needle: &str) -> Option<WindowInfo> {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    list_windows()
        .into_iter()
        .find(|w| w.title.to_lowercase().contains(&needle))
}

/// Ask a window to show itself another way — restored, maximised, minimised
/// — and wait up to [`PLACE_WAIT`] for it to have done so. The request is
/// posted to the window's own thread and never waited on there: `ShowWindow`
/// holds the caller until that thread takes it, and the thread of a window
/// that is not responding never does (a correctness review finding,
/// 2026-12-20 — `window_arrange` on such a window would have parked the
/// agent's only worker for good). `false` when the window had not changed
/// by then.
fn show(hwnd: HWND, how: SHOW_WINDOW_CMD, changed: impl Fn() -> bool) -> bool {
    // SAFETY: `hwnd` is a handle list_windows just read; the request is
    // posted, and a stale handle only makes the call fail.
    let posted = unsafe { ShowWindowAsync(hwnd, how) }.as_bool();
    let deadline = Instant::now() + PLACE_WAIT;
    while posted && Instant::now() < deadline {
        if changed() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    posted && changed()
}

/// Whether the window is neither minimised nor maximised.
fn is_normal(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a handle list_windows just read; each call only reads
    // what Windows keeps about the window.
    unsafe { !IsIconic(hwnd).as_bool() && !IsZoomed(hwnd).as_bool() }
}

/// Bring the first window whose title contains `needle` to the front
/// (restoring it first when minimized). Best-effort — Windows may refuse
/// foreground changes from non-foreground processes (elevated app helps).
pub fn focus_window(needle: &str) -> Result<String, String> {
    let Some(win) = find_by_title(needle) else {
        return Err(format!("no window title contains {needle:?}"));
    };
    let hwnd = HWND(win.handle as _);
    // Restored, or given the time to be, before it is asked for: a window
    // still minimised takes no focus. What became of that is said as it is
    // — a window still minimised was not restored (a final review finding,
    // 2026-12-20: the answer said "it was restored", hung or not).
    let restored = !win.minimized || show(hwnd, SW_RESTORE, || !minimized(hwnd));
    // Honest actuator state (review should-fix 4): Windows routinely
    // refuses foreground activation from background processes; a
    // false 'focused' makes the agent type into the wrong window.
    // SAFETY: `hwnd` is a handle list_windows just read.
    if unsafe { SetForegroundWindow(hwnd) }.as_bool() {
        Ok(format!("focused: {}", clean_text(&win.title, TITLE_CAP)))
    } else {
        Ok(format!(
            "could NOT force-focus {:?} (Windows refused — common for a background app); {} — \
             verify with a screenshot before typing",
            clean_text(&win.title, TITLE_CAP),
            restore_word(win.minimized, restored)
        ))
    }
}

/// What is said of a window that was not brought to the front: what became
/// of restoring it, as it is. `minimized` is what it was when it was listed,
/// `restored` whether it had come back by the time it was asked for.
fn restore_word(minimized: bool, restored: bool) -> &'static str {
    if !minimized {
        "it was not minimised"
    } else if restored {
        "it was restored"
    } else {
        "it was NOT restored — it is still minimised (the program may be hung)"
    }
}

/// Whether the window is maximised.
fn maximized(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a handle list_windows just read; the call only reads
    // what Windows keeps about the window.
    unsafe { IsZoomed(hwnd).as_bool() }
}

/// Whether the window is minimised.
fn minimized(hwnd: HWND) -> bool {
    // SAFETY: `hwnd` is a handle list_windows just read; the call only reads
    // what Windows keeps about the window.
    unsafe { IsIconic(hwnd).as_bool() }
}

pub fn minimize_window(needle: &str) -> Result<String, String> {
    let Some(win) = find_by_title(needle) else {
        return Err(format!("no window title contains {needle:?}"));
    };
    let hwnd = HWND(win.handle as _);
    if show(hwnd, SW_MINIMIZE, || minimized(hwnd)) {
        Ok(format!("minimized: {}", clean_text(&win.title, TITLE_CAP)))
    } else {
        Ok(format!(
            "asked to minimize {:?}, but it was not 2 s later (the program may be hung)",
            clean_text(&win.title, TITLE_CAP)
        ))
    }
}

/// Graceful close (WM_CLOSE): the app decides — unsaved-work prompts
/// appear, nothing is killed.
pub fn close_window(needle: &str) -> Result<String, String> {
    let Some(win) = find_by_title(needle) else {
        return Err(format!("no window title contains {needle:?}"));
    };
    close_by_handle(win.handle);
    Ok(format!(
        "close requested: {} (graceful — the app may still ask about unsaved work)",
        clean_text(&win.title, TITLE_CAP)
    ))
}

/// [`close_window`] for ONE window by handle — that window and no other
/// with a like title. Says whether the request was posted.
pub fn close_by_handle(handle: usize) -> bool {
    // SAFETY: one message to one handle; a stale handle only makes the call fail.
    unsafe { PostMessageW(Some(HWND(handle as _)), WM_CLOSE, WPARAM(0), LPARAM(0)) }.is_ok()
}

/// A minimised or maximised window is brought back to its normal state
/// before it is placed — as dragging a maximized window's title bar does —
/// so that the place asked for is where it shows up. Says so for the
/// outcome; "" when nothing was needed. The request is only posted: the
/// window's thread takes it before the placing that follows, and [`place`]
/// is what waits.
fn bring_to_normal(hwnd: HWND, win: &WindowInfo) -> &'static str {
    if !win.minimized && !win.maximized {
        return "";
    }
    // SAFETY: `hwnd` is a handle list_windows just read; the request is
    // posted, and a stale handle only makes the call fail.
    unsafe {
        let _ = ShowWindowAsync(hwnd, SW_RESTORE);
    }
    " (restored first)"
}

/// Put a window at a rect in screen pixels: no z-order change, no focus
/// stolen. The window's own thread does the moving — SWP_ASYNCWINDOWPOS
/// keeps a hung window's thread from holding this one — and is given a
/// moment to have done it, so that what is read of the window right after
/// is where it was put (measured 2026-12-20: read at once, it was still
/// where it had been). `false` when it had not moved by then: it is left
/// as it is, and the caller says so.
fn place(hwnd: HWND, rect: Rect) -> Result<bool, String> {
    let mut before = RECT::default();
    // SAFETY: `hwnd` is a handle list_windows just read; `before` outlives the call.
    let was = unsafe { GetWindowRect(hwnd, &mut before) }
        .is_ok()
        .then(|| tuple(before));
    let (width, height) = (
        (i64::from(rect.2) - i64::from(rect.0)).clamp(0, i64::from(i32::MAX)) as i32,
        (i64::from(rect.3) - i64::from(rect.1)).clamp(0, i64::from(i32::MAX)) as i32,
    );
    // SAFETY: `hwnd` is a handle list_windows just read; no pointer is
    // passed.
    unsafe {
        SetWindowPos(
            hwnd,
            None,
            rect.0,
            rect.1,
            width,
            height,
            SWP_NOZORDER | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
        )
    }
    .map_err(|_| "Windows refused to place the window".to_owned())?;
    if was.is_none_or(|was| was == rect) {
        return Ok(true);
    }
    let deadline = Instant::now() + PLACE_WAIT;
    while Instant::now() < deadline {
        let mut now = RECT::default();
        // SAFETY: as for `before`.
        let placed = unsafe { GetWindowRect(hwnd, &mut now) }
            .is_ok()
            .then(|| tuple(now))
            .is_some_and(|now| now != was.unwrap_or(rect));
        if placed {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    Ok(false)
}

/// What [`arrange`] adds when the window did not move in time.
fn not_moved(moved: bool) -> &'static str {
    if moved {
        ""
    } else {
        " — it had not moved 2 s after being asked (the program may place its own window)"
    }
}

/// Move, resize, maximise, restore or snap the first window whose title
/// contains `needle`. This app's own windows are never listed, so they
/// cannot be the one.
pub fn arrange(needle: &str, spec: Arrange) -> Result<String, String> {
    let Some(win) = find_by_title(needle) else {
        return Err(format!("no window title contains {needle:?}"));
    };
    let hwnd = HWND(win.handle as _);
    let title = clean_text(&win.title, TITLE_CAP);
    match spec {
        Arrange::Maximize => {
            if show(hwnd, SW_MAXIMIZE, || maximized(hwnd)) {
                Ok(format!("maximized \"{title}\""))
            } else {
                Ok(format!(
                    "asked to maximize \"{title}\", but it was not 2 s later (the program may \
                     be hung)"
                ))
            }
        }
        Arrange::Restore => {
            if show(hwnd, SW_RESTORE, || is_normal(hwnd)) {
                Ok(format!("restored \"{title}\""))
            } else {
                Ok(format!(
                    "asked to restore \"{title}\", but it was not 2 s later (the program may \
                     be hung)"
                ))
            }
        }
        Arrange::MoveResize { x, y, w, h } => {
            // What a maximised window keeps of its size and place is what
            // it had before — its restore position — not the rect that
            // covers the screen: it is restored first. (A review finding,
            // 2026-12-20: moving a maximised window by x and y alone made
            // it as large as the screen.) A minimised window is already
            // listed with where it comes back.
            let base = if win.maximized {
                restore_rect(hwnd).unwrap_or(win.rect)
            } else {
                win.rect
            };
            let (rect, done) = move_resize_plan(x, y, w, h, base)?;
            let restored = bring_to_normal(hwnd, &win);
            let moved = place(hwnd, rect)?;
            Ok(format!(
                "arranged \"{title}\": {done}{restored}{}",
                not_moved(moved)
            ))
        }
        Arrange::SnapLeft | Arrange::SnapRight => {
            let monitors = list_monitors();
            let work = snap_work_area(win.rect, &monitors)
                .ok_or_else(|| "no monitor was found to snap the window to".to_owned())?;
            let restored = bring_to_normal(hwnd, &win);
            let moved = place(hwnd, snap_rect(work, matches!(spec, Arrange::SnapRight)))?;
            Ok(format!(
                "snapped \"{title}\" to the {} half of its monitor{restored}{}",
                if matches!(spec, Arrange::SnapRight) {
                    "right"
                } else {
                    "left"
                },
                not_moved(moved)
            ))
        }
    }
}

/// The live tests of this module and of `uia` / `launch` all open Notepad
/// the same careful way: only when no Notepad window is open yet, and
/// never leaving it behind.
#[cfg(test)]
pub(crate) mod test_support {
    use super::{WindowInfo, close_by_handle, list_windows};

    /// Refuse to run beside a window with `needle` in its title: the tests
    /// find their own window by that title, and would act on the other one.
    pub(crate) fn refuse_if_open(needle: &str) {
        let needle = needle.to_lowercase();
        if list_windows()
            .iter()
            .any(|window| window.title.to_lowercase().contains(&needle))
        {
            panic!(
                "live test refused: a window with \"{needle}\" in its title is already open — \
                 this test opens, edits and closes a window of its own; close the other one first"
            );
        }
    }

    /// The first window titled with `needle` that is not one of `before`:
    /// polled for `secs`, `None` when none came.
    pub(crate) fn wait_for_new_window(
        needle: &str,
        before: &[usize],
        secs: u64,
    ) -> Option<WindowInfo> {
        let needle = needle.to_lowercase();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
        loop {
            let found = list_windows().into_iter().find(|window| {
                window.title.to_lowercase().contains(&needle) && !before.contains(&window.handle)
            });
            if found.is_some() || std::time::Instant::now() >= deadline {
                return found;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }

    /// A window a test opened: closed (gracefully) when dropped — on a
    /// failing assertion too — by handle, so no other window gets it.
    pub(crate) struct OpenedWindow(pub usize);

    impl OpenedWindow {
        /// True once the window is gone; polled for `secs`.
        pub(crate) fn closed(&self, secs: u64) -> bool {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(secs);
            loop {
                if !list_windows().iter().any(|window| window.handle == self.0) {
                    return true;
                }
                if std::time::Instant::now() >= deadline {
                    return false;
                }
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
        }
    }

    impl Drop for OpenedWindow {
        fn drop(&mut self) {
            if close_by_handle(self.0) {
                let _ = self.closed(3);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn listing_finds_real_windows_capped_and_sorted() {
        let windows = list_windows();
        // This test runs inside a test binary — no windows of its own
        // may exist, so only assert SHAPE and invariants, not presence.
        assert!(windows.len() <= LIST_CAP);
        assert!(windows.iter().all(|w| !w.title.trim().is_empty()));
        let titles: Vec<&str> = windows.iter().map(|w| w.title.as_str()).collect();
        let mut sorted = titles.clone();
        sorted.sort_by_key(|t| t.to_lowercase());
        assert_eq!(titles, sorted);
    }

    #[test]
    fn listing_fields_hold_their_invariants() {
        // A rect is well-formed whatever state its window is in (a
        // minimised one's restored rect included); a process name is
        // always said — "unknown" when the process cannot be asked.
        for window in list_windows() {
            let (left, top, right, bottom) = window.rect;
            assert!(
                right >= left,
                "rect {:?} of {:?}",
                window.rect,
                window.handle
            );
            assert!(
                bottom >= top,
                "rect {:?} of {:?}",
                window.rect,
                window.handle
            );
            assert!(!window.process.is_empty());
            assert!(window.process.chars().count() <= PROCESS_CAP);
        }
    }

    #[test]
    fn match_errors_are_typed() {
        assert!(focus_window("definitely-no-such-window-zz").is_err());
        assert!(minimize_window("").is_err(), "empty needle rejected");
        assert!(close_window("definitely-no-such-window-zz").is_err());
        assert!(arrange("definitely-no-such-window-zz", Arrange::Maximize).is_err());
        assert!(arrange("", Arrange::Restore).is_err());
    }

    /// A final review finding (2026-12-20): a window that could not be
    /// brought to the front was said to have been restored whether or not
    /// it had been — a hung one still minimised included.
    #[test]
    fn what_is_said_of_a_window_not_brought_to_the_front_is_what_became_of_restoring_it() {
        assert_eq!(restore_word(false, false), "it was not minimised");
        assert_eq!(restore_word(true, true), "it was restored");
        let hung = restore_word(true, false);
        assert!(
            hung.contains("NOT restored") && hung.contains("still minimised"),
            "{hung}"
        );
    }

    #[test]
    fn move_resize_plan_changes_what_is_given_and_keeps_the_rest() {
        let current = (100, 200, 500, 700);
        let plan = |x, y, w, h| move_resize_plan(x, y, w, h, current);
        // Move only: the size stays.
        assert_eq!(
            plan(Some(10), Some(20), None, None),
            Ok(((10, 20, 410, 520), "moved to (10, 20)".to_owned()))
        );
        // Resize only: the place stays.
        assert_eq!(
            plan(None, None, Some(800), Some(600)),
            Ok(((100, 200, 900, 800), "resized to 800 x 600".to_owned()))
        );
        // One edge each: the other comes from the current rect.
        assert_eq!(
            plan(None, Some(0), None, Some(50)),
            Ok((
                (100, 0, 500, 50),
                "moved to (100, 0), resized to 400 x 50".to_owned()
            ))
        );
        assert_eq!(
            plan(Some(-300), None, None, None),
            Ok(((-300, 200, 100, 700), "moved to (-300, 200)".to_owned())),
            "a monitor left of the primary has negative coordinates"
        );
        // Nothing asked, or a size that is not a size.
        assert_eq!(
            plan(None, None, None, None).unwrap_err(),
            "nothing to move or resize: give x, y, w or h"
        );
        assert_eq!(
            plan(None, None, Some(0), None).unwrap_err(),
            "a size must be positive"
        );
        assert_eq!(
            plan(Some(1), None, None, Some(-5)).unwrap_err(),
            "a size must be positive"
        );
        // Edges that would run past the last pixel Windows can place are
        // refused — a security review finding (2026-12-20): two such values
        // added used to wrap around to the other end of the screen.
        assert_eq!(
            plan(Some(i32::MAX), None, Some(10), None).unwrap_err(),
            TOO_FAR
        );
        assert_eq!(
            plan(None, Some(i32::MAX - 5), None, Some(i32::MAX)).unwrap_err(),
            TOO_FAR
        );
        // The far edge itself, on the last pixel: it fits.
        assert_eq!(
            plan(Some(i32::MAX - 10), Some(i32::MIN + 1), Some(10), Some(1)),
            Ok((
                (i32::MAX - 10, i32::MIN + 1, i32::MAX, i32::MIN + 2),
                format!(
                    "moved to ({}, {}), resized to 10 x 1",
                    i32::MAX - 10,
                    i32::MIN + 1
                )
            ))
        );
    }

    #[test]
    fn the_shells_own_windows_are_not_windows_to_the_agent() {
        for class in [
            "Progman",
            "PROGMAN",
            "WorkerW",
            "Shell_TrayWnd",
            "Shell_SecondaryTrayWnd",
        ] {
            assert!(is_shell_class(class), "{class} is the shell's");
        }
        for class in [
            "Notepad",
            "Chrome_WidgetWin_1",
            "#32770",
            "Edit",
            "progman2",
        ] {
            assert!(!is_shell_class(class), "{class} is a program's");
        }
    }

    #[test]
    fn snap_rect_is_half_of_the_work_area_full_height() {
        let work = (0, 0, 1920, 1040);
        assert_eq!(snap_rect(work, false), (0, 0, 960, 1040));
        assert_eq!(snap_rect(work, true), (960, 0, 1920, 1040));
        // A taskbar on top: the window starts under it.
        let top_bar = (0, 40, 1920, 1080);
        assert_eq!(snap_rect(top_bar, false), (0, 40, 960, 1080));
        assert_eq!(snap_rect(top_bar, true), (960, 40, 1920, 1080));
        // A second monitor with negative coordinates, an odd width: the
        // halves still add up to the whole.
        let odd = (-1919, 200, 0, 1240);
        let (left, right) = (snap_rect(odd, false), snap_rect(odd, true));
        assert_eq!(left, (-1919, 200, -960, 1240));
        assert_eq!(right, (-960, 200, 0, 1240));
        assert_eq!((left.2 - left.0) + (right.2 - right.0), odd.2 - odd.0);
        assert_eq!(left.1, odd.1);
        assert_eq!(left.3, odd.3);
    }

    fn three_monitors() -> [Monitor; 3] {
        [
            Monitor {
                screen: (0, 0, 1920, 1080),
                work: (0, 40, 1920, 1080),
            },
            Monitor {
                screen: (1920, 0, 3840, 1080),
                work: (1920, 0, 3840, 1040),
            },
            Monitor {
                screen: (-1280, 0, 0, 1024),
                work: (-1280, 0, 0, 984),
            },
        ]
    }

    #[test]
    fn main_monitor_is_the_one_holding_most_of_the_window() {
        let monitors = three_monitors();
        // More of it on the second monitor: 580 px wide there against 420 on the primary.
        let straddling = (1500, 0, 2500, 500);
        assert_eq!(main_monitor(straddling, &monitors), Some(&monitors[1]));
        // Wholly on the left monitor.
        assert_eq!(
            main_monitor((-1200, 10, -400, 500), &monitors),
            Some(&monitors[2])
        );
        // Wholly on the primary.
        assert_eq!(
            main_monitor((0, 0, 1919, 500), &monitors),
            Some(&monitors[0])
        );
        // Off every screen — a minimised window's own rect — or no monitor at all.
        assert_eq!(
            main_monitor((-32000, -32000, -31840, -31952), &monitors),
            None
        );
        assert_eq!(main_monitor((0, 0, 100, 100), &[]), None);
    }

    #[test]
    fn snap_work_area_falls_back_to_the_primary_monitor() {
        let monitors = three_monitors();
        // The window's own monitor, each with its own taskbar strip.
        assert_eq!(
            snap_work_area((2000, 0, 2100, 50), &monitors),
            Some((1920, 0, 3840, 1040))
        );
        assert_eq!(
            snap_work_area((-900, 0, -100, 50), &monitors),
            Some((-1280, 0, 0, 984))
        );
        // On none: the primary monitor's work area, whatever monitor is listed first.
        let reordered = [monitors[1], monitors[0], monitors[2]];
        assert_eq!(
            snap_work_area((-32000, -32000, -31840, -31952), &reordered),
            Some((0, 40, 1920, 1080))
        );
        // No monitor at all: nothing to snap to.
        assert_eq!(snap_work_area((0, 0, 100, 100), &[]), None);
    }

    #[test]
    fn overlap_area_counts_shared_pixels_only() {
        assert_eq!(overlap_area((0, 0, 10, 10), (5, 5, 15, 15)), 25);
        assert_eq!(overlap_area((0, 0, 10, 10), (10, 0, 20, 10)), 0);
        assert_eq!(overlap_area((0, 0, 10, 10), (100, 100, 110, 110)), 0);
        // Beyond 16-bit ranges the product must not wrap.
        assert_eq!(
            overlap_area((0, 0, 60_000, 60_000), (0, 0, 60_000, 60_000)),
            3_600_000_000
        );
    }

    #[test]
    fn work_area_rects_become_screen_rects() {
        let monitors = [
            Monitor {
                screen: (0, 0, 1920, 1080),
                work: (0, 40, 1920, 1040),
            },
            Monitor {
                screen: (1920, 0, 3840, 1080),
                work: (1920, 0, 3840, 1040),
            },
        ];
        // A restored rect on the primary monitor: the 40 px taskbar strip comes back on top.
        assert_eq!(
            work_to_screen((10, 0, 110, 50), &monitors),
            (10, 40, 110, 90)
        );
        // On the second monitor its own strip (at the bottom) moves nothing.
        assert_eq!(
            work_to_screen((2000, 10, 2100, 60), &monitors),
            (2000, 10, 2100, 60)
        );
        // On no monitor, or with none listed: the rect is passed on as it is.
        assert_eq!(
            work_to_screen((-32000, 0, -31900, 50), &monitors),
            (-32000, 0, -31900, 50)
        );
        assert_eq!(work_to_screen((10, 0, 110, 50), &[]), (10, 0, 110, 50));
    }

    #[test]
    fn clean_text_is_the_plain_text_rule() {
        assert_eq!(clean_text("  Save  ", 120), "Save");
        assert_eq!(clean_text("Save [17] button", 120), "Save  17  button");
        assert_eq!(clean_text("a\u{200B}b\u{202E}c\nd", 120), "a b c d");
        assert_eq!(clean_text("abcdef", 3), "abc");
        assert_eq!(clean_text("[ab", 3), "ab");
        assert_eq!(clean_text("]", 3), "");
    }

    // live: reads the real desktop's windows (nothing is changed).
    #[test]
    #[ignore = "live: reads the windows of the interactive desktop"]
    fn live_listing_fields_are_sound() {
        let windows = list_windows();
        assert!(!windows.is_empty(), "a desktop has titled windows");
        for window in &windows {
            let (left, top, right, bottom) = window.rect;
            assert!(
                right >= left,
                "rect {:?} of {:?}",
                window.rect,
                window.title
            );
            assert!(
                bottom >= top,
                "rect {:?} of {:?}",
                window.rect,
                window.title
            );
            assert!(!window.process.is_empty(), "process of {:?}", window.title);
        }
        // The desktop is not a window to the agent (measured 2026-12-20:
        // "Program Manager" was listed and a needle such as "program" took
        // it), and no window that a person cannot see is.
        assert!(
            !windows
                .iter()
                .any(|window| window.title.eq_ignore_ascii_case("Program Manager")),
            "{:?}",
            windows
                .iter()
                .map(|window| window.title.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            windows
                .iter()
                .all(|window| window.pid != std::process::id()),
            "this app's own windows are not listed"
        );
    }

    // live: opens Notepad on the interactive desktop, snaps it right, and closes it.
    #[test]
    #[ignore = "live: opens and closes Notepad on the interactive desktop"]
    fn live_arrange_snaps_the_notepad_it_opens_to_the_right_and_closes_it() {
        use super::test_support as support;
        support::refuse_if_open("Notepad");
        let before: Vec<usize> = list_windows().iter().map(|window| window.handle).collect();
        let opened = crate::agent::launch::open("notepad.exe").expect("notepad.exe opens");
        let window = support::wait_for_new_window("Notepad", &before, 10).unwrap_or_else(|| {
            panic!("no new window with \"Notepad\" in its title appeared within 10 s ({opened})")
        });
        let guard = support::OpenedWindow(window.handle);
        assert_eq!(
            find_by_title("Notepad").map(|found| found.handle),
            Some(window.handle),
            "the by-title lookup must find this test's window, not another one"
        );

        let monitors = list_monitors();
        let work = snap_work_area(window.rect, &monitors).expect("a monitor holds the new window");
        let outcome = arrange("Notepad", Arrange::SnapRight).expect("SnapRight");

        // The request is posted to the window's own thread: give it a moment to land.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        let (mut left, mut right) = (window.rect.0, window.rect.2);
        while std::time::Instant::now() < deadline {
            let found = find_by_title("Notepad").expect("the Notepad window is still listed");
            (left, right) = (found.rect.0, found.rect.2);
            if left >= work.0 + (work.2 - work.0) / 2 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        let half = work.0 + (work.2 - work.0) / 2;
        assert!(
            left >= half,
            "after SnapRight the left edge {left} is in the right half of {work:?} \
             (outcome: {outcome}; rect now {left}..{right})"
        );
        assert!(
            right <= work.2,
            "the right edge {right} stays on the monitor (work area {work:?})"
        );

        let _ = close_window("Notepad");
        assert!(
            guard.closed(5),
            "Notepad did not close within 5 s — close it by hand"
        );
    }
}
