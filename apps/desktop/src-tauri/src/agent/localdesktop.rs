//! Native computer use on THIS machine (ADR-015): the assistant looks at
//! its own screen and acts on it directly — no remote session, and no
//! keystroke scripts pushed through the shell. (Owner direction
//! 2026-11-25: the first live agent-to-agent desktop task failed because
//! the instructed machine's assistant could not operate its own desktop.)
//!
//! What lives here:
//! * **See** — a GDI copy of a piece of this machine's screen into a
//!   top-down DIB, turned into a JPEG by the pure helpers in
//!   [`crate::image`]: the primary monitor ([`screenshot`]), any one
//!   monitor, a region, or one window ([`capture`]). Native pixels up to
//!   a 1600 px long edge, scaled down beyond it; quality 80.
//! * **Act** — `input_windows::SendInputSink` (invariant 7: injection stays
//!   behind the narrow trait; coordinate mapping, held-state tracking and
//!   release-all are the product's, not a second implementation). The sink
//!   is confined to the area the LATEST capture was taken from, so the
//!   picture's pixels land on the screen they show — whichever monitor, or
//!   part of one, that is. A fresh sink per tool call,
//!   wrapped in a drop guard that releases anything still held, so a step
//!   that fails half-way cannot leave a modifier or a button down. A pause
//!   before another step is slept in short slices with the guard asked
//!   between them, so what is held is let go within a slice of the brake; a
//!   drag stopped with its button down is carried back to its start before
//!   it is let go.
//! * **Stay out of its own app** — the guards in [`mouse_refusal`],
//!   [`key_refusal`] and [`wheel_guard`]: no click inside a window of this
//!   process, no typing while this app is in front (Win shortcuts excepted
//!   — they hand control to the shell), no wheel turn while the pointer is
//!   over one, and nothing at all once the person has braked the turn
//!   (ADR-021).
//!
//! Screen pixels are this process's own screen space — the one
//! `GetSystemMetrics`, the cursor, window rectangles and `SendInput` all
//! share — so a capture and the input aimed at it agree, whatever the
//! process's DPI awareness.
//!
//! The Win32 touches follow the `agent/winctl.rs` precedent (the
//! `apps/desktop` scope note in AGENTS.md): every call is checked. Typed
//! text, coordinates and key names never reach a log line (invariant 6):
//! results carry counts and labels only.

use std::ffi::c_void;
use std::fmt;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use crate::image::{bgra_to_rgb, encode_jpeg, resize_rgb_bilinear, scale_dims};
use input_windows::{
    AllKeysUpTrigger, ButtonState, InputError, InputEvent, InputSink, MonitorRect, MouseButton,
    SendInputSink, normalized_to_px,
};
use windows::Win32::Foundation::{HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, EnumDisplayMonitors, GdiFlush, GetDC, GetMonitorInfoW,
    HDC, HGDIOBJ, HMONITOR, MONITORINFO, ReleaseDC, SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GA_ROOT, GA_ROOTOWNER, GetAncestor, GetCursorPos, GetForegroundWindow,
    GetSystemMetrics, GetWindowRect, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsHungAppWindow, IsIconic, IsWindowVisible, MONITORINFOF_PRIMARY,
    PW_RENDERFULLCONTENT, SM_CXSCREEN, SM_CXVIRTUALSCREEN, SM_CYSCREEN, SM_CYVIRTUALSCREEN,
    SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};
use windows::core::BOOL;

/// Long edge of a local screenshot — the same limit as the remote one.
const MAX_EDGE: u32 = 1600;
const JPEG_QUALITY: u8 = 80;
/// A corrupt screen metric must not make a capture allocate without
/// bound. Room for an 8K monitor (7680 × 4320), no more.
const MAX_SCREEN_PIXELS: u64 = 4096 * 4096 * 4;
/// `Text` events go out in chunks of at most this many UTF-16 code units
/// (the sink's own cap is higher; small batches keep each call light).
const TEXT_CHUNK_UNITS: usize = 400;
/// One `local_type_text` call types at most this much; the model sends
/// longer text in parts, and a text full of newlines cannot keep pressing
/// Enter for minutes.
const TEXT_MAX_UNITS: usize = 4000;
const TEXT_MAX_LINES: usize = 100;
/// Window titles are read up to this many UTF-16 code units, and this many
/// characters of one reach the model.
const TITLE_MAX_UNITS: usize = 1024;
const TITLE_SHOWN_CHARS: usize = 64;
/// One wheel notch (Windows' fixed `WHEEL_DELTA`).
const WHEEL_NOTCH: i32 = 120;
/// Wheel notches per call, either way and on either axis.
pub(crate) const WHEEL_MAX_NOTCHES: i64 = 10;
/// Clicks per call (1 = single, 2 = double, 3 = triple).
pub(crate) const CLICKS_MAX: u64 = 3;
/// Taps per `local_press_key` call.
pub(crate) const KEYS_MAX: u64 = 3;
/// How long PrintWindow gets to answer before the screen is copied in its
/// place. It is a synchronous send to the window's own thread, and a
/// window that has stopped answering holds its caller until it answers or
/// its process goes — measured here (2026-12-20): 18 s, released only by
/// the owner's exit.
const PRINT_WINDOW_MAX_MS: u64 = 2000;
/// Seconds per `local_wait` call.
pub(crate) const WAIT_MAX_SECS: u64 = 30;
/// The longest one `local_press_key` call holds a key down; a longer ask
/// is cut to it, and the model is told.
pub(crate) const HOLD_MAX_MS: u64 = 3000;
/// A drag travels in this many moves, so windows see motion, not a jump.
const DRAG_STEPS: usize = 14;
/// No pause that has a step after it is slept in one go for longer than
/// this. The plan's guard is asked between the slices, so a key or a button
/// held through one is let go within this much of the person braking the
/// turn (ADR-021) — not when the hold would have ended, which is up to
/// [`HOLD_MAX_MS`] later.
const PAUSE_SLICE_MS: u64 = 50;
/// Enter (set-1 scan code) — pressed between the lines of a typed text.
const ENTER_SCAN_CODE: (u16, bool) = (0x1C, false);

// ---------------------------------------------------------------------------
// Seeing
// ---------------------------------------------------------------------------

/// The pixel space of a capture of this machine's screen: what the model
/// addresses (`width` / `height`, the JPEG's pixels), where that picture
/// sits on the screen (`origin_x` / `origin_y`: the screen pixel of its
/// top-left corner — negative is left of or above the primary monitor) and
/// how large the captured area is on the screen (`screen_width` /
/// `screen_height`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalSpace {
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
    pub screen_width: u32,
    pub screen_height: u32,
}

/// One pixel of a capture, resolved for acting. `wire` is the input-wire
/// coordinate the sink maps onto that capture; `screen` the pixel the
/// sink lands it on, which is what the own-window guard tests; `space` the
/// capture both belong to, which confines the sink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LocalPoint {
    pub(crate) space: LocalSpace,
    pub(crate) wire: (u16, u16),
    pub(crate) screen: (i32, i32),
}

impl LocalSpace {
    /// Resolve a pixel of this capture for acting. `wire` runs 0..=65535
    /// across the capture's width and height. `screen` is the sink's own
    /// wire-to-pixel decode of it plus this capture's origin — the pixel
    /// the click lands on, which is what the own-window guard tests.
    pub(crate) fn aim(&self, wire: (u16, u16)) -> LocalPoint {
        LocalPoint {
            space: *self,
            wire,
            screen: (
                self.origin_x
                    .saturating_add(normalized_to_px(wire.0, self.screen_width)),
                self.origin_y
                    .saturating_add(normalized_to_px(wire.1, self.screen_height)),
            ),
        }
    }

    /// The captured area as the rectangle the sink confines its
    /// coordinates to.
    fn monitor_rect(&self) -> Result<MonitorRect, String> {
        MonitorRect::new(
            self.origin_x,
            self.origin_y,
            self.screen_width as i32,
            self.screen_height as i32,
        )
        .map_err(|err| err.to_string())
    }
}

/// One fresh picture of a piece of this machine's screen.
pub struct LocalShot {
    pub space: LocalSpace,
    /// JPEG bytes (quality 80, long edge ≤ 1600).
    pub jpeg: Vec<u8>,
    /// Pointer position in the picture's pixels, when it lies inside the
    /// captured area.
    pub cursor: Option<(u32, u32)>,
    /// A line for the model: what was captured and at what size — and
    /// whatever was cut or fell back to get it.
    pub note: String,
}

/// What to capture on this machine's screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Capture {
    /// The primary monitor — what [`screenshot`] takes.
    Primary,
    /// One monitor, by its [`monitors`] index.
    Monitor(u32),
    /// A rectangle in screen pixels; whatever lies outside the screens is
    /// cut off.
    Region { x: i32, y: i32, w: u32, h: u32 },
    /// The frontmost visible window whose title contains the text
    /// (case-insensitive). Never a window of this app.
    Window { title: String },
}

/// Capture a piece of this machine's screen. Every call takes a fresh
/// picture, and [`LocalShot::note`] says what it shows.
pub fn capture(what: Capture) -> Result<LocalShot, String> {
    match what {
        Capture::Primary => capture_primary(),
        Capture::Monitor(index) => capture_monitor(index),
        Capture::Region { x, y, w, h } => capture_region(x, y, w, h),
        // This app's own windows are never the picture (ADR-015).
        Capture::Window { title } => capture_window(&title, std::process::id()),
    }
}

/// Capture this machine's primary monitor: GDI copy → RGB → downscale →
/// JPEG. Every call takes a fresh picture.
pub fn screenshot() -> Result<LocalShot, String> {
    capture(Capture::Primary)
}

/// Screen pixel → pixel of the capture's picture; `None` when the point is
/// outside the captured area.
pub(crate) fn fit_to_shot(x: i32, y: i32, space: &LocalSpace) -> Option<(u32, u32)> {
    // The offset from the capture's corner, checked against its size
    // before anything is scaled.
    let offset = |point: i32, origin: i32, extent: u32| {
        let offset = i64::from(point) - i64::from(origin);
        (offset >= 0 && offset < i64::from(extent)).then_some(offset as u64)
    };
    let x = offset(x, space.origin_x, space.screen_width)?;
    let y = offset(y, space.origin_y, space.screen_height)?;
    Some((
        (x * u64::from(space.width) / u64::from(space.screen_width)) as u32,
        (y * u64::from(space.height) / u64::from(space.screen_height)) as u32,
    ))
}

/// A rectangle of the screen in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ScreenRect {
    left: i32,
    top: i32,
    width: i32,
    height: i32,
}

/// The rectangle between two corners, when it has an area.
fn rect_between(left: i64, top: i64, right: i64, bottom: i64) -> Option<ScreenRect> {
    if right <= left || bottom <= top {
        return None;
    }
    Some(ScreenRect {
        left: i32::try_from(left).ok()?,
        top: i32::try_from(top).ok()?,
        width: i32::try_from(right - left).ok()?,
        height: i32::try_from(bottom - top).ok()?,
    })
}

/// The part of the rectangle (`x`, `y`, `w`, `h`) that lies on `screen`;
/// `None` when none of it does. The four numbers come from the model, so
/// the arithmetic is in i64: no overflow, whatever it sends.
fn clamp_region(x: i32, y: i32, w: u32, h: u32, screen: ScreenRect) -> Option<ScreenRect> {
    let far_x = i64::from(screen.left) + i64::from(screen.width);
    let far_y = i64::from(screen.top) + i64::from(screen.height);
    rect_between(
        i64::from(x).max(i64::from(screen.left)),
        i64::from(y).max(i64::from(screen.top)),
        (i64::from(x) + i64::from(w)).min(far_x),
        (i64::from(y) + i64::from(h)).min(far_y),
    )
}

/// The part of this rectangle that lies on `bounds`; `None` when none of
/// it does.
fn clamped_to(rect: ScreenRect, bounds: ScreenRect) -> Option<ScreenRect> {
    rect_between(
        i64::from(rect.left).max(i64::from(bounds.left)),
        i64::from(rect.top).max(i64::from(bounds.top)),
        (i64::from(rect.left) + i64::from(rect.width))
            .min(i64::from(bounds.left) + i64::from(bounds.width)),
        (i64::from(rect.top) + i64::from(rect.height))
            .min(i64::from(bounds.top) + i64::from(bounds.height)),
    )
}

/// Every screen of this machine as one rectangle, as `GetSystemMetrics`
/// reports it (the primary monitor always sits at (0, 0)).
fn virtual_screen() -> Result<ScreenRect, String> {
    // SAFETY: constant metric indices; GetSystemMetrics has no preconditions.
    let (left, top, width, height) = unsafe {
        (
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        )
    };
    if width <= 0 || height <= 0 {
        return Err("Windows reports no screens on this machine".to_owned());
    }
    Ok(ScreenRect {
        left,
        top,
        width,
        height,
    })
}

fn capture_primary() -> Result<LocalShot, String> {
    // SAFETY: constant metric indices; GetSystemMetrics has no preconditions.
    let (metric_width, metric_height) =
        unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
    if metric_width <= 0 || metric_height <= 0 {
        return Err("Windows reports no primary monitor".to_owned());
    }
    if u64::from(metric_width as u32) * u64::from(metric_height as u32) > MAX_SCREEN_PIXELS {
        return Err(format!(
            "primary monitor {metric_width}x{metric_height} is too large to capture"
        ));
    }
    // The primary monitor is the origin of screen coordinates.
    let rect = ScreenRect {
        left: 0,
        top: 0,
        width: metric_width,
        height: metric_height,
    };
    shot_of(rect, copy_screen(rect)?, "the primary monitor", "")
}

fn capture_monitor(index: u32) -> Result<LocalShot, String> {
    let monitors = monitors()?;
    let count = u32::try_from(monitors.len()).unwrap_or(u32::MAX);
    let Some(position) = usize::try_from(index)
        .ok()
        .filter(|&at| at < monitors.len())
    else {
        return Err(format!(
            "this machine has {count} monitor(s): the index runs from 0 (the primary) to {} — \
             the others left-to-right, then top-to-bottom",
            count - 1
        ));
    };
    let monitor = &monitors[position];
    let rect = ScreenRect {
        left: monitor.origin_x,
        top: monitor.origin_y,
        width: monitor.width as i32,
        height: monitor.height as i32,
    };
    let what = if monitor.primary {
        format!("monitor {} (the primary monitor)", monitor.index)
    } else {
        format!(
            "monitor {} at screen ({}, {})",
            monitor.index, rect.left, rect.top
        )
    };
    shot_of(rect, copy_screen(rect)?, &what, "")
}

fn capture_region(x: i32, y: i32, w: u32, h: u32) -> Result<LocalShot, String> {
    let rect = clamp_region(x, y, w, h, virtual_screen()?)
        .ok_or_else(|| "none of that region is on this machine's screens".to_owned())?;
    // A region cut to fit the screens says so: the picture is smaller, or
    // elsewhere, than what was asked for.
    let intact = i64::from(rect.left) == i64::from(x)
        && i64::from(rect.top) == i64::from(y)
        && i64::from(rect.width) == i64::from(w)
        && i64::from(rect.height) == i64::from(h);
    let remark = if intact {
        String::new()
    } else {
        format!(" — cut to the screens (asked {w}x{h} at screen ({x}, {y}))")
    };
    let what = format!("region at screen ({}, {})", rect.left, rect.top);
    shot_of(rect, copy_screen(rect)?, &what, &remark)
}

/// A copy of one rectangle of the screen: BGRA pixels (top-down, 32 bpp).
fn copy_screen(rect: ScreenRect) -> Result<Vec<u8>, String> {
    let Some(bgra) = dib_pixels(rect.width, rect.height, |memory_dc, screen_dc| {
        // SAFETY: both DCs are live and the DIB is selected into
        // `memory_dc`. A source rectangle reaching past the screens is
        // allowed: what lies off them copies as black.
        unsafe {
            BitBlt(
                memory_dc,
                0,
                0,
                rect.width,
                rect.height,
                Some(screen_dc),
                rect.left,
                rect.top,
                SRCCOPY | CAPTUREBLT,
            )
        }
        .map(|()| true)
        .map_err(|err| format!("could not copy the screen: {err}"))
    })?
    else {
        return Err("could not copy the screen".to_owned());
    };
    Ok(bgra)
}

/// BGRA pixels (top-down, 32 bpp) of a `width` × `height` DIB, painted by
/// `draw` — which receives the DIB's memory DC and the screen DC it is
/// compatible with. `None` when `draw` reports that it could not paint;
/// `draw`'s own `Err` comes back unchanged.
fn dib_pixels(
    width: i32,
    height: i32,
    draw: impl FnOnce(HDC, HDC) -> Result<bool, String>,
) -> Result<Option<Vec<u8>>, String> {
    let (Ok(width), Ok(height)) = (u32::try_from(width), u32::try_from(height)) else {
        return Err("nothing to capture: the area is empty".to_owned());
    };
    if u64::from(width) * u64::from(height) > MAX_SCREEN_PIXELS {
        return Err(format!(
            "an area of {width}x{height} pixels is too large to capture"
        ));
    }
    // SAFETY: plain GDI calls. Every handle is checked before use, the DIB
    // bits pointer is read only while its bitmap is alive and selected,
    // and each handle is released on every path, success or failure.
    unsafe {
        let screen_dc = GetDC(None);
        if screen_dc.is_invalid() {
            return Err("could not open the screen for copying".to_owned());
        }
        let memory_dc = CreateCompatibleDC(Some(screen_dc));
        if memory_dc.is_invalid() {
            ReleaseDC(None, screen_dc);
            return Err("could not create a drawing surface".to_owned());
        }
        let mut info = BITMAPINFO::default();
        info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
        info.bmiHeader.biWidth = width as i32;
        // A negative height asks for top-down rows: no flip before encoding.
        info.bmiHeader.biHeight = -(height as i32);
        info.bmiHeader.biPlanes = 1;
        info.bmiHeader.biBitCount = 32;
        info.bmiHeader.biCompression = BI_RGB.0;
        let mut bits: *mut c_void = std::ptr::null_mut();
        let bitmap =
            match CreateDIBSection(Some(memory_dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
                Ok(bitmap) => bitmap,
                Err(err) => {
                    let _ = DeleteDC(memory_dc);
                    ReleaseDC(None, screen_dc);
                    return Err(format!("could not create a capture bitmap: {err}"));
                }
            };
        let previous = SelectObject(memory_dc, HGDIOBJ(bitmap.0));
        let drawn = draw(memory_dc, screen_dc);
        // GDI batches calls; the DIB is only complete once they are flushed.
        let _ = GdiFlush();
        // 32 bpp rows are already a multiple of four bytes: no padding.
        let stride = width as usize * 4;
        let pixels = if matches!(drawn, Ok(true)) && !bits.is_null() {
            Some(std::slice::from_raw_parts(bits.cast::<u8>(), stride * height as usize).to_vec())
        } else {
            None
        };
        // Restore before deleting: a bitmap still selected into a DC
        // cannot be deleted.
        SelectObject(memory_dc, previous);
        let _ = DeleteObject(HGDIOBJ(bitmap.0));
        let _ = DeleteDC(memory_dc);
        ReleaseDC(None, screen_dc);
        match (drawn, pixels) {
            (Ok(true), Some(pixels)) => Ok(Some(pixels)),
            (Ok(false), _) => Ok(None),
            (Err(err), _) => Err(err),
            (Ok(true), None) => Err("the screen copy returned no pixels".to_owned()),
        }
    }
}

/// The tail every capture shares: pixels → RGB → (downscale) → JPEG, the
/// space they describe and the note for the model. `what` names the
/// capture; `remark` is what the model must know about how it was taken
/// (empty when nothing was cut or fell back).
fn shot_of(rect: ScreenRect, bgra: Vec<u8>, what: &str, remark: &str) -> Result<LocalShot, String> {
    let (screen_width, screen_height) = (rect.width as u32, rect.height as u32);
    let rgb = bgra_to_rgb(&bgra);
    let (width, height) = scale_dims(screen_width, screen_height, MAX_EDGE);
    let resized = if (width, height) == (screen_width, screen_height) {
        rgb
    } else {
        resize_rgb_bilinear(&rgb, screen_width, screen_height, width, height)
    };
    let jpeg = encode_jpeg(&resized, width, height, JPEG_QUALITY)?;
    let space = LocalSpace {
        origin_x: rect.left,
        origin_y: rect.top,
        width,
        height,
        screen_width,
        screen_height,
    };
    Ok(LocalShot {
        cursor: cursor_position().and_then(|(x, y)| fit_to_shot(x, y, &space)),
        note: format!(
            "{what} — {}{remark}",
            size_note(screen_width, screen_height, width, height)
        ),
        space,
        jpeg,
    })
}

/// How a capture's pixels reached the model: as they were, or scaled down
/// to the long-edge limit.
fn size_note(screen_width: u32, screen_height: u32, width: u32, height: u32) -> String {
    if (width, height) == (screen_width, screen_height) {
        format!("{screen_width}x{screen_height} px, captured at native resolution")
    } else {
        format!("{screen_width}x{screen_height} screen px, scaled to {width}x{height}")
    }
}

/// One of this machine's monitors, in the order the model addresses them
/// (see [`monitors`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorInfo {
    pub index: u32,
    pub primary: bool,
    pub origin_x: i32,
    pub origin_y: i32,
    pub width: u32,
    pub height: u32,
}

/// This machine's monitors: index 0 is the primary, the rest run
/// left-to-right then top-to-bottom — the order [`Capture::Monitor`]
/// takes.
pub fn monitors() -> Result<Vec<MonitorInfo>, String> {
    let mut found: Vec<RawMonitor> = Vec::new();
    // SAFETY: EnumDisplayMonitors with a boxed Vec receiver in LPARAM (the
    // `agent/winctl.rs` precedent): the pointer is valid for the whole
    // call. The callback always goes on, so a FALSE here is Windows
    // failing, not the enumeration ending early.
    let listed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(monitor_proc),
            LPARAM((&mut found as *mut Vec<RawMonitor>) as isize),
        )
    };
    if !listed.as_bool() {
        return Err("could not list this machine's monitors".to_owned());
    }
    if found.is_empty() {
        return Err("Windows reports no monitors on this machine".to_owned());
    }
    Ok(in_capture_order(found))
}

/// A monitor as Windows lists it, before the order is fixed.
struct RawMonitor {
    rect: ScreenRect,
    primary: bool,
}

unsafe extern "system" fn monitor_proc(
    monitor: HMONITOR,
    _dc: HDC,
    _bounds: *mut RECT,
    lparam: LPARAM,
) -> BOOL {
    // SAFETY: `lparam` is the `&mut Vec<RawMonitor>` that `monitors`
    // passed, alive for the whole enumeration.
    let found = unsafe { &mut *(lparam.0 as *mut Vec<RawMonitor>) };
    // SAFETY: `monitor` is the handle EnumDisplayMonitors just handed over;
    // `info` carries its own size, as GetMonitorInfoW requires.
    unsafe {
        // `cbSize` first: GetMonitorInfoW reads it before it writes.
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(monitor, &mut info).as_bool() {
            return BOOL(1); // one that cannot be read is not one to aim at
        }
        let bounds = info.rcMonitor;
        let Some(rect) = rect_between(
            i64::from(bounds.left),
            i64::from(bounds.top),
            i64::from(bounds.right),
            i64::from(bounds.bottom),
        ) else {
            return BOOL(1);
        };
        found.push(RawMonitor {
            rect,
            primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
        });
    }
    BOOL(1)
}

/// The order the model addresses monitors by: the primary first, the rest
/// left-to-right then top-to-bottom. Ties go by size, so the order never
/// depends on what Windows happened to list first.
fn in_capture_order(mut list: Vec<RawMonitor>) -> Vec<MonitorInfo> {
    list.sort_by_key(|monitor| {
        (
            !monitor.primary,
            monitor.rect.left,
            monitor.rect.top,
            monitor.rect.width,
            monitor.rect.height,
        )
    });
    list.into_iter()
        .enumerate()
        .map(|(index, monitor)| MonitorInfo {
            index: index as u32,
            primary: monitor.primary,
            origin_x: monitor.rect.left,
            origin_y: monitor.rect.top,
            width: monitor.rect.width as u32,
            height: monitor.rect.height as u32,
        })
        .collect()
}

/// A top-level window as the capture needs it. `handle` is the HWND as an
/// isize.
struct FoundWindow {
    handle: isize,
    title: String,
    minimized: bool,
}

/// What [`find_window`] looks for, and what it found.
struct WindowSearch<'a> {
    needle: &'a str,
    skip_pid: u32,
    found: Option<FoundWindow>,
}

/// The frontmost visible top-level window whose title contains `needle`
/// (case-insensitive), in Z order. Windows of process `skip_pid` are
/// passed over — the public entry passes this app's own, which the
/// assistant never operates (ADR-015). So is one shown to nobody though
/// Windows counts it visible (a cloaked one, see [`cloaked`]): it would be
/// the "frontmost" match, ahead of the live window with the same text in
/// its title. Empty text matches nothing.
fn find_window(needle: &str, skip_pid: u32) -> Option<FoundWindow> {
    let needle = needle.trim().to_lowercase();
    if needle.is_empty() {
        return None;
    }
    let mut search = WindowSearch {
        needle: &needle,
        skip_pid,
        found: None,
    };
    // SAFETY: EnumWindows with a boxed receiver in LPARAM (the
    // `agent/winctl.rs` precedent): the pointer is valid for the whole
    // call. A FALSE from the callback only ends the enumeration, so its
    // Result says nothing here and is dropped.
    unsafe {
        let _ = EnumWindows(
            Some(window_proc),
            LPARAM((&mut search as *mut WindowSearch<'_>) as isize),
        );
    }
    search.found
}

/// True when Windows keeps `window` out of sight though it counts the
/// window visible: it is cloaked (DWMWA_CLOAKED ≠ 0). A suspended Store
/// app's window is — `IsWindowVisible` says true of it, and it is shown to
/// nobody. A window DWM cannot answer for is taken as it is: nothing is
/// passed over that the lookup found before this check.
fn cloaked(window: HWND) -> bool {
    let mut state: i32 = 0;
    // SAFETY: dwmapi.dll is part of Windows 8 and later; the pointer and
    // its size are this call's. The handle is whatever the enumeration
    // handed over — one that is no window makes the call fail, that is all.
    unsafe {
        DwmGetWindowAttribute(
            window,
            DWMWA_CLOAKED,
            (&mut state as *mut i32).cast(),
            std::mem::size_of::<i32>() as u32,
        )
    }
    .is_ok()
        && state != 0
}

unsafe extern "system" fn window_proc(window: HWND, lparam: LPARAM) -> BOOL {
    // SAFETY: `lparam` is the `&mut WindowSearch` that `find_window`
    // passed, alive for the whole enumeration.
    let search = unsafe { &mut *(lparam.0 as *mut WindowSearch<'_>) };
    // SAFETY: `window` is a live handle EnumWindows just handed over. The
    // calls below only read from it, into a buffer sized beforehand.
    unsafe {
        // Cloaked is passed over like invisible. A minimized window is not
        // cloaked (measured here, 2026-12-20: none of the minimized windows
        // listed was), so it is still found — and its capture still says it
        // is minimized and how to get it back.
        if !IsWindowVisible(window).as_bool() || cloaked(window) {
            return BOOL(1);
        }
        let mut pid = 0u32;
        let _ = GetWindowThreadProcessId(window, Some(&mut pid));
        if pid == search.skip_pid {
            return BOOL(1);
        }
        let length = GetWindowTextLengthW(window);
        if length <= 0 {
            return BOOL(1); // no title — not a window the model can name
        }
        let mut buffer = vec![0u16; (length as usize).min(TITLE_MAX_UNITS) + 1];
        let copied = GetWindowTextW(window, &mut buffer);
        if copied <= 0 {
            return BOOL(1);
        }
        let title = String::from_utf16_lossy(&buffer[..copied as usize]);
        if !title.to_lowercase().contains(search.needle) {
            return BOOL(1);
        }
        search.found = Some(FoundWindow {
            handle: window.0 as isize,
            title,
            minimized: IsIconic(window).as_bool(),
        });
    }
    BOOL(0) // the first hit in Z order is the frontmost one: stop here
}

/// The window's rectangle on the screen, frame included.
fn window_rect(window: HWND) -> Result<ScreenRect, String> {
    let mut rect = RECT::default();
    // SAFETY: `window` was a live top-level window a moment ago; the
    // out-pointer is valid. One destroyed since fails here, cleanly.
    unsafe { GetWindowRect(window, &mut rect) }
        .map_err(|_| "the window closed before it could be captured".to_owned())?;
    rect_between(
        i64::from(rect.left),
        i64::from(rect.top),
        i64::from(rect.right),
        i64::from(rect.bottom),
    )
    .ok_or_else(|| "that window has no area to capture".to_owned())
}

/// Set while a capture's spare thread is parked on a window that has not
/// answered. One at a time: while it is set the next capture does not park
/// another thread — with another DIB — on a window too.
static PARKED_CAPTURE_THREAD: AtomicBool = AtomicBool::new(false);

/// What a call on a spare thread came to.
#[derive(Debug, PartialEq)]
enum Answered<T> {
    /// `work` answered within its limit.
    Done(T),
    /// It did not: its thread stays parked on it until it ends.
    Silent,
    /// Not started — a thread is parked already.
    Occupied,
}

/// `work` on a thread of its own, with `limit` to answer — and at most one
/// thread parked past its limit at a time. `work` that may never end must
/// not hold the call that asked for it, but neither may it pile up.
fn on_a_spare_thread<T: Send + 'static>(
    limit: Duration,
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<Answered<T>, String> {
    use std::sync::mpsc::RecvTimeoutError;

    if PARKED_CAPTURE_THREAD.load(Ordering::Acquire) {
        return Ok(Answered::Occupied);
    }
    PARKED_CAPTURE_THREAD.store(true, Ordering::Release);
    let (done, answered) = std::sync::mpsc::channel();
    let started = std::thread::Builder::new()
        .name("window-capture".to_owned())
        .spawn(move || {
            // Clears the flag on every way out, a panic included.
            struct Unpark;
            impl Drop for Unpark {
                fn drop(&mut self) {
                    PARKED_CAPTURE_THREAD.store(false, Ordering::Release);
                }
            }
            let unpark = Unpark;
            let answer = work();
            // Before the answer goes out, so that a caller who has it never
            // finds the flag still set.
            drop(unpark);
            let _ = done.send(answer);
        });
    if let Err(err) = started {
        PARKED_CAPTURE_THREAD.store(false, Ordering::Release);
        return Err(format!("could not start the window's capture: {err}"));
    }
    // Not joined: `work` may never end, and this call must.
    drop(started);
    Ok(match answered.recv_timeout(limit) {
        Ok(answered) => Answered::Done(answered),
        Err(RecvTimeoutError::Timeout) => Answered::Silent,
        Err(RecvTimeoutError::Disconnected) => {
            return Err("the window's capture ended without an answer".to_owned());
        }
    })
}

/// What asking a window to paint itself comes back with: its pixels, none
/// (it answered with nothing), or why the DIB could not be made.
type Painted = Result<Option<Vec<u8>>, String>;

/// Ask the window to paint itself into a DIB of its size. The ask is a
/// synchronous send to the window's own thread, so it gets
/// [`PRINT_WINDOW_MAX_MS`] on a spare thread; [`Answered::Silent`] leaves
/// that thread parked on the window — with its DIB — until the window
/// answers or its process exits.
fn print_window(handle: isize, width: i32, height: i32) -> Result<Answered<Painted>, String> {
    on_a_spare_thread(Duration::from_millis(PRINT_WINDOW_MAX_MS), move || {
        let handle = HWND(handle as _);
        dib_pixels(width, height, |memory_dc, _screen_dc| {
            // SAFETY: `handle` is the live window `find_window` named;
            // `memory_dc` is live with the DIB selected into it; PrintWindow
            // has no other precondition. The flag (0x2) asks for the
            // window's whole content.
            Ok(
                unsafe { PrintWindow(handle, memory_dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)) }
                    .as_bool(),
            )
        })
    })
}

/// Capture the window `needle` names (see [`find_window`]). `skip_pid` is
/// the process whose windows are passed over.
///
/// The window is asked to paint itself ([`print_window`]): what it shows,
/// even where other windows cover it. When it cannot — it is not
/// responding, it answers with nothing, it does not answer in time, or a
/// thread is parked already — what is on screen over its rectangle is the
/// honest picture, and the note says which of these this is.
fn capture_window(needle: &str, skip_pid: u32) -> Result<LocalShot, String> {
    let Some(window) = find_window(needle, skip_pid) else {
        return Err("no window on this machine has that text in its title".to_owned());
    };
    // The title is another program's text, on its way into the model's
    // context: one line, nothing invisible, short.
    let shown = super::plain_text(&window.title, TITLE_SHOWN_CHARS);
    if window.minimized {
        // Nothing of a minimized window is on screen, and it is not this
        // call's to restore.
        return Err(format!(
            "window \"{shown}\" is minimized, so none of it is on screen — bring it back \
             first (window_focus), then capture it again"
        ));
    }
    let handle = HWND(window.handle as _);
    let rect = window_rect(handle)?;
    if clamped_to(rect, virtual_screen()?).is_none() {
        return Err(format!(
            "window \"{shown}\" is off every screen — bring it back first (window_focus), \
             then capture it again"
        ));
    }
    let what = format!("window \"{shown}\" at screen ({}, {})", rect.left, rect.top);
    // Windows' own line: a thread that has not pumped messages for five
    // seconds. Past it the window is not asked at all — the ask would sit
    // there until it answers.
    // SAFETY: `handle` was a live top-level window a moment ago;
    // IsHungAppWindow only reads what Windows already keeps about its
    // thread.
    let not_responding = unsafe { IsHungAppWindow(handle) }.as_bool();
    let from_screen = |why: &str| copy_screen(rect).map(|bgra| (bgra, format!(" — {why}")));
    let (bgra, remark) = if not_responding {
        from_screen(
            "the window is not responding, so this was captured from the screen instead \
             (whatever covers it shows)",
        )?
    } else {
        match print_window(window.handle, rect.width, rect.height)? {
            Answered::Done(Ok(Some(bgra))) => (bgra, String::new()),
            Answered::Done(Ok(None)) => from_screen(
                "PrintWindow failed, so this was captured from the screen instead (whatever \
                 covers the window shows)",
            )?,
            Answered::Done(Err(err)) => return Err(err),
            Answered::Silent => from_screen(
                "PrintWindow did not answer in time, so this was captured from the screen \
                 instead (whatever covers the window shows)",
            )?,
            Answered::Occupied => from_screen(
                "an earlier window capture is still waiting on a window that does not \
                 answer, so this was captured from the screen instead (whatever covers the \
                 window shows)",
            )?,
        }
    };
    shot_of(rect, bgra, &what, &remark)
}

fn cursor_position() -> Option<(i32, i32)> {
    // SAFETY: GetCursorPos only writes through the valid out-pointer.
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point) }.ok()?;
    Some((point.x, point.y))
}

// ---------------------------------------------------------------------------
// Staying out of this app's own windows
// ---------------------------------------------------------------------------

/// Why an action on this machine's own desktop is refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Refusal {
    /// The person braked this turn — by the stop key, the Stop button,
    /// Clear, or a machine of the account (ADR-021; 0.21.0).
    Stopped,
    /// The point lies inside a window of this app.
    OwnWindow,
    /// This app is in front, so keystrokes would land in it.
    OwnForeground,
    /// A wheel turn with no point given, and the pointer inside a window of
    /// this app: it is the one that acts where the pointer is, and a wheel
    /// turned there would scroll this app.
    PointerInOwnWindow,
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let text = match self {
            // The brake's own note, read from the brake — never a copy of
            // it — so it says what stopped the turn (0.21.0).
            Self::Stopped => return f.write_str(&super::stop::brake_note_text()),
            Self::OwnWindow => {
                "not done: that point is inside this app's own window — the assistant never \
                 operates its own app. Aim at the window you want to operate"
            }
            Self::OwnForeground => {
                "not done: this app's own window is in front, so the keystrokes would land \
                 in it. Click the window you want (local_click) or focus it (window_focus); \
                 Win shortcuts are allowed"
            }
            Self::PointerInOwnWindow => {
                "not done: the pointer is over this app's own window, so the wheel would \
                 scroll this app — the assistant never operates its own app. Take a local \
                 screenshot and give the x, y of the pixel to scroll"
            }
        };
        f.write_str(text)
    }
}

/// True when the window under a screen pixel belongs to this app's
/// process — its top-level window, or a popup owned by one (menus and
/// dialogs the webview pops up can be separate top-level windows).
fn point_is_own_window(x: i32, y: i32) -> bool {
    // SAFETY: WindowFromPoint has no preconditions; GetAncestor returns a
    // null handle for a window with no such ancestor (checked).
    unsafe {
        let hit = WindowFromPoint(POINT { x, y });
        if hit.is_invalid() {
            return false;
        }
        [
            hit,
            GetAncestor(hit, GA_ROOT),
            GetAncestor(hit, GA_ROOTOWNER),
        ]
        .into_iter()
        .filter(|window| !window.is_invalid())
        .any(window_belongs_to_this_process)
    }
}

/// True when `window` was created by this app's process.
fn window_belongs_to_this_process(window: windows::Win32::Foundation::HWND) -> bool {
    // SAFETY: no preconditions; the out-pointer is valid.
    unsafe {
        let mut pid: u32 = 0;
        let _ = GetWindowThreadProcessId(window, Some(&mut pid));
        pid == std::process::id()
    }
}

/// True when the foreground window belongs to this app's process.
fn foreground_is_own_process() -> bool {
    // SAFETY: GetForegroundWindow has no preconditions.
    let window = unsafe { GetForegroundWindow() };
    !window.is_invalid() && window_belongs_to_this_process(window)
}

/// Mouse guard. `point` is the target in screen pixels (`None` = no target,
/// so only the brake is looked at; the wheel, which turns at the pointer
/// when no point is given, has a guard of its own in [`wheel_guard`]);
/// `braked` is the person's brake.
pub(crate) fn mouse_refusal(point: Option<(i32, i32)>, braked: bool) -> Option<Refusal> {
    if braked {
        return Some(Refusal::Stopped);
    }
    if point.is_some_and(|(x, y)| point_is_own_window(x, y)) {
        return Some(Refusal::OwnWindow);
    }
    None
}

/// The wheel guard's decision, from what was measured: `braked`; `own`,
/// that the point the turn is aimed at — or, with none given, the pointer —
/// lies inside this app's own window; and `aimed`, whether a point was
/// given. The brake comes first. With a point given, the refusal is the one
/// every mouse action gets; with none it is [`Refusal::PointerInOwnWindow`],
/// which says to give one.
fn wheel_refusal(braked: bool, own: bool, aimed: bool) -> Option<Refusal> {
    if braked {
        return Some(Refusal::Stopped);
    }
    if !own {
        return None;
    }
    Some(if aimed {
        Refusal::OwnWindow
    } else {
        Refusal::PointerInOwnWindow
    })
}

/// Keyboard guard. `key` is `None` for typed text. A chord that hands
/// control to Windows (Start, Run, the task switcher) is allowed even
/// while this app is in front: it never lands in the app. `braked` is the
/// person's brake.
pub(crate) fn key_refusal(
    key: Option<(u16, bool)>,
    modifiers: &[Modifier],
    braked: bool,
) -> Option<Refusal> {
    if braked {
        return Some(Refusal::Stopped);
    }
    let hands_off = key.is_some_and(|key| hands_off_to_windows(key, modifiers));
    if foreground_is_own_process() && !hands_off {
        return Some(Refusal::OwnForeground);
    }
    None
}

/// Esc = 0x01 and Tab = 0x0F (set-1 scan codes, not extended); the left
/// Windows key = 0x5B, extended.
const ESC_SCAN_CODE: (u16, bool) = (0x01, false);
const TAB_SCAN_CODE: (u16, bool) = (0x0F, false);
const WIN_SCAN_CODE: (u16, bool) = (0x5B, true);

/// The bare Windows key (Start), any Win chord, `ctrl+escape` (Start) and
/// `alt+tab` (switcher). The bare key matters most: it is how a task starts
/// the moment after the human typed it into this app.
fn hands_off_to_windows(key: (u16, bool), modifiers: &[Modifier]) -> bool {
    let only = |wanted: Modifier| modifiers.len() == 1 && modifiers[0] == wanted;
    key == WIN_SCAN_CODE
        || modifiers.contains(&Modifier::Win)
        || (key == ESC_SCAN_CODE && only(Modifier::Ctrl))
        || (key == TAB_SCAN_CODE && only(Modifier::Alt))
}

// ---------------------------------------------------------------------------
// Acting
// ---------------------------------------------------------------------------

/// One wire key with a modifier held for the chord.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Modifier {
    Ctrl,
    Shift,
    Alt,
    Win,
}

impl Modifier {
    pub(crate) fn parse(name: &str) -> Option<Self> {
        match name.trim().to_ascii_lowercase().as_str() {
            "ctrl" | "control" => Some(Self::Ctrl),
            "shift" => Some(Self::Shift),
            "alt" => Some(Self::Alt),
            "win" | "windows" => Some(Self::Win),
            _ => None,
        }
    }

    fn scan_code(self) -> (u16, bool) {
        match self {
            Self::Ctrl => (0x1D, false),
            Self::Shift => (0x2A, false),
            Self::Alt => (0x38, false),
            Self::Win => (0x5B, true),
        }
    }
}

/// A fresh sink per tool call. Every call is self-contained (press AND
/// release inside it); the drop guard releases anything still held when a
/// step fails half-way, so no modifier or button can stay down.
struct LocalInput(SendInputSink);

impl LocalInput {
    /// A sink over the primary monitor: for the actions that plan no
    /// pointer motion of their own — typing, key presses, a wheel turn at
    /// the pointer — so they work before any capture was taken, as before.
    fn open() -> Result<Self, String> {
        Self::on(MonitorRect::primary().map_err(|err| err.to_string())?)
    }

    /// A sink confined to the area `space` was captured from: its wire
    /// coordinates land on the screen the model is looking at.
    fn over(space: &LocalSpace) -> Result<Self, String> {
        Self::on(space.monitor_rect()?)
    }

    fn on(monitor: MonitorRect) -> Result<Self, String> {
        SendInputSink::new(monitor)
            .map(Self)
            .map_err(|err| match err {
                // The typed error carries the rectangle; the message that
                // reaches the model does not (invariant 6).
                InputError::MonitorOutsideDesktop { .. } => {
                    "that part of the screen is no longer there — take a new local \
                     screenshot and aim again"
                        .to_owned()
                }
                other => other.to_string(),
            })
    }

    fn send(&mut self, events: &[InputEvent]) -> Result<(), String> {
        for event in events {
            self.0
                .inject(event)
                .map_err(|err| format!("could not inject input: {err}"))?;
        }
        Ok(())
    }
}

impl Drop for LocalInput {
    fn drop(&mut self) {
        // The release path reports, it never panics (the sink's contract).
        // A release Windows refuses is retried a few times: a key left
        // down outlives this sink, and nothing else would know about it.
        for attempt in 0..3 {
            let _ = InputSink::release_all(&mut self.0, AllKeysUpTrigger::Disconnect);
            if InputSink::held_count(&self.0) == 0 {
                return;
            }
            std::thread::sleep(Duration::from_millis(40 * (attempt + 1)));
        }
    }
}

/// What a running plan asks before every group of events and between the
/// slices of every pause before another step. The desktop can change under
/// a plan (the person brakes it, or alt-tabs back into this app) between
/// the first check and a later step, so the guards are live, not once.
type LiveGuard<'a> = &'a dyn Fn() -> Result<(), String>;

fn refuse(refusal: Option<Refusal>) -> Result<(), String> {
    match refusal {
        Some(refusal) => Err(refusal.to_string()),
        None => Ok(()),
    }
}

fn mouse_guard<'a>(
    point: Option<(i32, i32)>,
    brake: &'a dyn Fn() -> bool,
) -> impl Fn() -> Result<(), String> + 'a {
    move || refuse(mouse_refusal(point, brake()))
}

/// Wheel guard. `point` is where the turn is aimed, in screen pixels. With
/// none it turns wherever the pointer is, so the pointer is read — each
/// time the guard is asked, since it may have moved — and its own window is
/// checked too. A pointer that cannot be read is no point to check.
fn wheel_guard<'a>(
    point: Option<(i32, i32)>,
    brake: &'a dyn Fn() -> bool,
) -> impl Fn() -> Result<(), String> + 'a {
    move || {
        let own = point
            .or_else(cursor_position)
            .is_some_and(|(x, y)| point_is_own_window(x, y));
        refuse(wheel_refusal(brake(), own, point.is_some()))
    }
}

fn key_guard<'a>(
    key: Option<(u16, bool)>,
    modifiers: &'a [Modifier],
    brake: &'a dyn Fn() -> bool,
) -> impl Fn() -> Result<(), String> + 'a {
    move || refuse(key_refusal(key, modifiers, brake()))
}

/// The guards of a click: its point's and — only while a modifier is
/// held — the keyboard's. A plain click is how the model leaves this app's
/// window (the refusal's own advice), so the key guard stays out of it.
fn click_guard<'a>(
    at: &'a LocalPoint,
    modifiers: &'a [Modifier],
    brake: &'a dyn Fn() -> bool,
) -> impl Fn() -> Result<(), String> + 'a {
    move || {
        mouse_guard(Some(at.screen), brake)()?;
        if modifiers.is_empty() {
            Ok(())
        } else {
            key_guard(None, modifiers, brake)()
        }
    }
}

/// One thing to do on the input stream: hand off a group of events, or
/// wait so the previous group lands before the next starts.
enum Step {
    Events(Vec<InputEvent>),
    Pause(Duration),
}

/// Builds a sequence of [`Step`]s. Consecutive events without a pause
/// between them share one group; `seq` only orders events inside a group.
#[derive(Default)]
struct Plan {
    seq: u64,
    steps: Vec<Step>,
}

impl Plan {
    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    fn pause(&mut self, millis: u64) {
        self.steps.push(Step::Pause(Duration::from_millis(millis)));
    }

    fn push(&mut self, event: InputEvent) {
        match self.steps.last_mut() {
            Some(Step::Events(events)) => events.push(event),
            _ => self.steps.push(Step::Events(vec![event])),
        }
    }

    fn move_to(&mut self, x: u16, y: u16) {
        let seq = self.next_seq();
        self.push(InputEvent::MouseMove { seq, x, y });
    }

    fn button(&mut self, button: MouseButton, state: ButtonState) {
        let seq = self.next_seq();
        self.push(InputEvent::MouseButton { seq, button, state });
    }

    fn key(&mut self, scan_code: u16, extended: bool, state: ButtonState) {
        let seq = self.next_seq();
        self.push(InputEvent::Key {
            seq,
            scan_code,
            extended,
            state,
        });
    }

    fn text(&mut self, chunk: &str) {
        let seq = self.next_seq();
        self.push(InputEvent::Text {
            seq,
            code_points: chunk.to_owned(),
        });
    }

    fn wheel(&mut self, delta_v: i32, delta_h: i32) {
        let seq = self.next_seq();
        self.push(InputEvent::Wheel {
            seq,
            delta_v,
            delta_h,
        });
    }

    /// Press, let it land, release.
    fn tap(&mut self, key: (u16, bool)) {
        self.key(key.0, key.1, ButtonState::Pressed);
        self.pause(30);
        self.key(key.0, key.1, ButtonState::Released);
    }

    /// Press, keep down for `millis`, release. The wait is one pause here
    /// in the plan; [`play`] sleeps it in slices and asks the guard between
    /// them, so the brake is honoured while the key is down.
    fn hold(&mut self, key: (u16, bool), millis: u64) {
        self.key(key.0, key.1, ButtonState::Pressed);
        self.pause(millis);
        self.key(key.0, key.1, ButtonState::Released);
    }
}

/// `body` with `modifiers` held: down in the order given, a moment to
/// land, and up in REVERSE order after.
fn with_modifiers(plan: &mut Plan, modifiers: &[Modifier], body: impl FnOnce(&mut Plan)) {
    for modifier in modifiers {
        let (scan_code, extended) = modifier.scan_code();
        plan.key(scan_code, extended, ButtonState::Pressed);
    }
    if !modifiers.is_empty() {
        plan.pause(40);
    }
    body(plan);
    for modifier in modifiers.iter().rev() {
        let (scan_code, extended) = modifier.scan_code();
        plan.key(scan_code, extended, ButtonState::Released);
    }
}

/// How a pause of `total_ms` is cut into slices of at most `slice_ms`: how
/// many slices, and how long the last one is — shorter when the total does
/// not divide evenly; every other slice is `slice_ms`. The slices are the
/// whole pause, so a plan nobody brakes keeps the timing it had. Nothing to
/// wait is no slices; a zero-length slice cuts nothing.
fn sliced(total_ms: u64, slice_ms: u64) -> (u64, u64) {
    if total_ms == 0 {
        return (0, 0);
    }
    if slice_ms == 0 {
        return (1, total_ms);
    }
    (
        total_ms.div_ceil(slice_ms),
        match total_ms % slice_ms {
            0 => slice_ms,
            rest => rest,
        },
    )
}

/// Wait out `delay` in slices of at most [`PAUSE_SLICE_MS`] ([`sliced`]),
/// asking `guard` between them: the slice after a refused ask is never
/// slept. The first slice is not asked for — the guard allowed the group
/// before it a moment ago — and what follows the pause asks again. The
/// slices are the whole delay; what slicing costs is each sleep's own
/// overshoot — measured here, 2026-12-20: ten 50 ms sleeps outlast one
/// 500 ms sleep by about 3 ms.
fn wait(delay: Duration, guard: LiveGuard<'_>) -> Result<(), String> {
    let (slices, last_ms) = sliced(
        u64::try_from(delay.as_millis()).unwrap_or(u64::MAX),
        PAUSE_SLICE_MS,
    );
    for slice in 1..=slices {
        if slice > 1 {
            guard()?;
        }
        let length = if slice == slices {
            last_ms
        } else {
            PAUSE_SLICE_MS
        };
        std::thread::sleep(Duration::from_millis(length));
    }
    Ok(())
}

fn play(sink: &mut LocalInput, steps: &[Step], guard: LiveGuard<'_>) -> Result<(), String> {
    play_with_way_back(sink, steps, guard, None)
}

/// Play `steps` on `sink`: each group of events goes after the guard allows
/// it, and each pause before another step is waited out in slices with the
/// guard asked between them ([`wait`]). A refusal ends the plan where it
/// is, and the sink's drop guard releases whatever it holds — within a
/// slice of the brake, for a key or a button held through a pause.
///
/// `way_back` is what a plan does before that release when it is stopped
/// with a button still down ([`WayBack`]); `None` leaves it to the drop
/// guard, which is every plan's but a drag's.
fn play_with_way_back(
    sink: &mut LocalInput,
    steps: &[Step],
    guard: LiveGuard<'_>,
    way_back: Option<WayBack>,
) -> Result<(), String> {
    // Where the plan last moved the pointer to.
    let mut at = None;
    let last = steps.len().saturating_sub(1);
    for (index, step) in steps.iter().enumerate() {
        let done = match step {
            Step::Events(events) => guard().and_then(|()| sink.send(events)),
            // The pause that ends a plan only lets what was done settle:
            // nothing is held any more, and the work is over whatever the
            // guard would say now. Slept whole, asked nothing.
            Step::Pause(delay) if index == last => {
                std::thread::sleep(*delay);
                Ok(())
            }
            Step::Pause(delay) => wait(*delay, guard),
        };
        if let Err(why) = done {
            if let Some(back) = way_back_plan(way_back, at, InputSink::held_count(&sink.0)) {
                // Not guarded: whatever stopped the plan is still true, and
                // this is the way out of it. A way back that fails is not
                // told over the refusal that stopped the plan — the sink's
                // drop guard then releases what is still held, as after any
                // failed plan.
                let _ = play(sink, &back, &|| Ok(()));
            }
            return Err(why);
        }
        if let Step::Events(events) = step {
            at = leaves_pointer_at(events).or(at);
        }
    }
    Ok(())
}

/// A plan's way back: what it does when it is stopped with a button still
/// down. A drag let go wherever the pointer has got to drops its item
/// there; so the pointer carries it back to `start` — where the button went
/// down — the way a drag travels, and only then is `button` let go. The
/// drop lands where the pick-up was, which to most programs is no drop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct WayBack {
    start: (u16, u16),
    button: MouseButton,
}

/// The steps that carry a stopped plan back and let it go — or `None`, when
/// nothing is to be carried. `held` is what the sink still holds, `at`
/// where the plan last moved the pointer to: a plan with no way back, one
/// stopped before anything went down (nothing happens then, as before), or
/// one that never moved the pointer has none.
fn way_back_plan(
    way_back: Option<WayBack>,
    at: Option<(u16, u16)>,
    held: usize,
) -> Option<Vec<Step>> {
    let way_back = way_back?;
    if held == 0 {
        return None;
    }
    let mut plan = Plan::default();
    travel(&mut plan, at?, way_back.start);
    plan.pause(80);
    plan.button(way_back.button, ButtonState::Released);
    Some(plan.steps)
}

/// Where a group of events leaves the pointer, when it moves it: at its
/// last move.
fn leaves_pointer_at(events: &[InputEvent]) -> Option<(u16, u16)> {
    events.iter().rev().find_map(|event| match event {
        InputEvent::MouseMove { x, y, .. } => Some((*x, *y)),
        _ => None,
    })
}

/// The pointer moved onto (`x`, `y`) and left to settle.
fn move_plan(at: (u16, u16)) -> Vec<Step> {
    let mut plan = Plan::default();
    plan.move_to(at.0, at.1);
    plan.pause(80);
    plan.steps
}

/// Hover: move the pointer to one pixel of the latest capture and let it
/// settle, so what appears on hover (a highlight, a menu) is there by the
/// next screenshot.
pub fn move_pointer(at: LocalPoint, brake: &dyn Fn() -> bool) -> Result<String, String> {
    mouse_guard(Some(at.screen), brake)()?;
    let mut sink = LocalInput::over(&at.space)?;
    let steps = move_plan(at.wire);
    play(&mut sink, &steps, &mouse_guard(Some(at.screen), brake))?;
    Ok("moved the pointer on this machine".to_owned())
}

/// Click `clicks` times at `at` — one pixel of the latest capture — with
/// `button`. `modifiers` are pressed in the order given before the clicks
/// and released in REVERSE order after; none gives the plan a plain click
/// always had. A modifier held for a click is a key held: the keyboard
/// guard applies to it, and both guards are asked before anything is down.
pub(crate) fn click(
    at: LocalPoint,
    button: MouseButton,
    modifiers: &[Modifier],
    clicks: u64,
    brake: &dyn Fn() -> bool,
) -> Result<String, String> {
    let guard = click_guard(&at, modifiers, brake);
    guard()?;
    let mut sink = LocalInput::over(&at.space)?;
    let steps = click_plan(at.wire, button, modifiers, clicks);
    play(&mut sink, &steps, &guard)?;
    let held = if modifiers.is_empty() {
        String::new()
    } else {
        format!(" and {} modifier(s) held", modifiers.len())
    };
    Ok(format!(
        "clicked {} time(s) with the {button:?} button{held} on this machine",
        clicks.max(1)
    ))
}

/// Drag with `button` from `from` to `to`, both pixels of the SAME
/// capture: press, travel in steps so windows see motion, release. Neither
/// end of the drag may be inside this app's window.
///
/// Stopped after the button went down — the person brakes the turn, or an
/// end of the drag comes to lie in this app's window — the pointer carries
/// the item back to `from`, in the same steps, before the button is let
/// go: it is dropped where it was picked up, which to most programs is no
/// drop at all.
///
/// The way back asks no guard — whatever stopped the plan is still true —
/// and so can end inside this app's own window, if that came to cover the
/// pick-up point meanwhile. The item is let go there, where this app takes
/// no drop, rather than wherever the pointer had got to in some other
/// program (a final review note, 2026-12-20; left as it is for that
/// reason). Stopped before the button went down, nothing happens.
pub(crate) fn drag(
    from: LocalPoint,
    to: LocalPoint,
    button: MouseButton,
    brake: &dyn Fn() -> bool,
) -> Result<String, String> {
    if from.space != to.space {
        return Err(
            "the two ends of the drag come from different captures — take one local \
             screenshot and give both ends in its pixels"
                .to_owned(),
        );
    }
    mouse_guard(Some(from.screen), brake)()?;
    mouse_guard(Some(to.screen), brake)()?;
    let mut sink = LocalInput::over(&from.space)?;
    let steps = drag_plan(from.wire, to.wire, button);
    // The drop is what could land on this app: asked at the very end too.
    let live = move || {
        mouse_guard(Some(to.screen), brake)().and_then(|()| mouse_guard(Some(from.screen), brake)())
    };
    // Stopped with the button down, the item is carried back to where the
    // drag began before it is let go.
    play_with_way_back(
        &mut sink,
        &steps,
        &live,
        Some(WayBack {
            start: from.wire,
            button,
        }),
    )?;
    Ok(format!(
        "dragged with the {} button on this machine",
        button_name(button)
    ))
}

/// The keystrokes of a click: onto the point, then the button `clicks`
/// times, the modifiers held around them.
fn click_plan(
    at: (u16, u16),
    button: MouseButton,
    modifiers: &[Modifier],
    clicks: u64,
) -> Vec<Step> {
    let mut plan = Plan::default();
    plan.move_to(at.0, at.1);
    plan.pause(60);
    with_modifiers(&mut plan, modifiers, |plan| {
        for _ in 0..clicks {
            plan.button(button, ButtonState::Pressed);
            plan.pause(35);
            plan.button(button, ButtonState::Released);
            plan.pause(70);
        }
    });
    plan.steps
}

/// The keystrokes of a drag: onto the start, `button` down, the travel,
/// `button` up.
fn drag_plan(from: (u16, u16), to: (u16, u16), button: MouseButton) -> Vec<Step> {
    let mut plan = Plan::default();
    plan.move_to(from.0, from.1);
    plan.pause(60);
    plan.button(button, ButtonState::Pressed);
    plan.pause(80);
    travel(&mut plan, from, to);
    plan.pause(80);
    plan.button(button, ButtonState::Released);
    plan.steps
}

/// The travel from `from` to `to`: [`drag_path`]'s points one after
/// another, a moment apart, so windows see motion, not a jump.
fn travel(plan: &mut Plan, from: (u16, u16), to: (u16, u16)) {
    for (x, y) in drag_path(from, to) {
        plan.move_to(x, y);
        plan.pause(15);
    }
}

/// The points a drag steps through from `from` to `to`: [`DRAG_STEPS`] of
/// them, evenly spaced, the last exactly on `to`.
fn drag_path(from: (u16, u16), to: (u16, u16)) -> Vec<(u16, u16)> {
    (1..=DRAG_STEPS)
        .map(|step| {
            let t = step as f64 / DRAG_STEPS as f64;
            let mix = |a: u16, b: u16| {
                (f64::from(a) + (f64::from(b) - f64::from(a)) * t)
                    .round()
                    .clamp(0.0, 65_535.0) as u16
            };
            (mix(from.0, to.0), mix(from.1, to.1))
        })
        .collect()
}

/// A mouse button as the drag report names it (the model's own spelling).
fn button_name(button: MouseButton) -> &'static str {
    match button {
        MouseButton::Left => "left",
        MouseButton::Right => "right",
        MouseButton::Middle => "middle",
        MouseButton::X1 => "x1",
        MouseButton::X2 => "x2",
    }
}

/// How long a key is held: a tap (`None`) for nothing or a zero, and never
/// more than [`HOLD_MAX_MS`].
fn held_for(hold_ms: Option<u64>) -> Option<u64> {
    hold_ms
        .map(|millis| millis.min(HOLD_MAX_MS))
        .filter(|millis| *millis > 0)
}

/// Split `text` into chunks of at most `limit` UTF-16 code units without
/// ever cutting a surrogate pair (emoji and other astral characters).
pub(crate) fn split_utf16(text: &str, limit: usize) -> Vec<String> {
    let mut chunks = Vec::new();
    let mut current = String::new();
    let mut units = 0usize;
    for ch in text.chars() {
        let needed = ch.len_utf16();
        if units + needed > limit && !current.is_empty() {
            chunks.push(std::mem::take(&mut current));
            units = 0;
        }
        current.push(ch);
        units += needed;
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

/// The keystrokes for `text`: each line as Unicode `Text` events (chunked,
/// surrogate pairs kept whole) and an Enter press between lines.
fn text_plan(text: &str) -> Vec<Step> {
    let mut plan = Plan::default();
    for (index, line) in text.split('\n').enumerate() {
        if index > 0 {
            plan.tap(ENTER_SCAN_CODE);
            plan.pause(20);
        }
        let line = line.strip_suffix('\r').unwrap_or(line);
        for chunk in split_utf16(line, TEXT_CHUNK_UNITS) {
            plan.text(&chunk);
            plan.pause(15);
        }
    }
    plan.steps
}

/// Type `text` into whatever is focused on this machine. Too long a text
/// is refused before anything is typed: its length is counted in UTF-16
/// code units (one per character, two for one above U+FFFF), its lines
/// separately.
pub(crate) fn type_text(text: &str, brake: &dyn Fn() -> bool) -> Result<String, String> {
    if text.encode_utf16().count() > TEXT_MAX_UNITS || text.lines().count() > TEXT_MAX_LINES {
        return Err(format!(
            "text is too long for one call (at most {TEXT_MAX_LINES} lines and \
             {TEXT_MAX_UNITS} UTF-16 code units — one per character, two for one \
             above U+FFFF) — send it in parts"
        ));
    }
    key_guard(None, &[], brake)()?;
    let mut sink = LocalInput::open()?;
    let steps = text_plan(text);
    play(&mut sink, &steps, &key_guard(None, &[], brake))?;
    let chars = text.chars().filter(|ch| *ch != '\r').count();
    Ok(format!("typed {chars} character(s) on this machine"))
}

/// The keystrokes for one chord: modifiers down (as given), the key
/// `count` times — tapped, or held down for `hold` — modifiers up in
/// REVERSE order.
fn key_plan(key: (u16, bool), modifiers: &[Modifier], count: u64, hold: Option<u64>) -> Vec<Step> {
    let mut plan = Plan::default();
    with_modifiers(&mut plan, modifiers, |plan| {
        for _ in 0..count {
            match hold {
                Some(millis) => plan.hold(key, millis),
                None => plan.tap(key),
            }
            plan.pause(40);
        }
    });
    plan.steps
}

/// Press a key `count` times on this machine, with `modifiers` held. A
/// `hold_ms` holds the key (and its modifiers) down that long instead of
/// tapping — at most [`HOLD_MAX_MS`]; `None` or a zero is the tap.
///
/// The plan always ends with the release. When a guard stops it before it
/// gets there — the person brakes the turn while the key is down, or
/// alt-tabs back into this app — the sink's drop guard releases whatever is
/// still held as the call unwinds, so a held key never outlives it. The
/// guard is asked between the slices of the hold ([`PAUSE_SLICE_MS`]), so
/// that is how soon after the brake the key comes up — not when the hold
/// would have ended.
pub(crate) fn press_key(
    key: (u16, bool),
    modifiers: &[Modifier],
    count: u64,
    hold_ms: Option<u64>,
    brake: &dyn Fn() -> bool,
) -> Result<String, String> {
    key_guard(Some(key), modifiers, brake)()?;
    let held = held_for(hold_ms);
    let mut sink = LocalInput::open()?;
    let steps = key_plan(key, modifiers, count, held);
    play(&mut sink, &steps, &key_guard(Some(key), modifiers, brake))?;
    let times = count.max(1);
    Ok(match held {
        Some(millis) => {
            let often = if times > 1 {
                format!(" {times} time(s)")
            } else {
                String::new()
            };
            let cut = if hold_ms.is_some_and(|asked| asked > millis) {
                format!(" ({HOLD_MAX_MS} ms is the longest one call holds)")
            } else {
                String::new()
            };
            format!("held the key down{often} for {millis} ms{cut} on this machine")
        }
        None => format!("pressed the key {} time(s) on this machine", times),
    })
}

/// The wheel turned at `at` (when a point is given): `y_notches` up
/// (positive) or down, then `x_notches` right (positive) or left — one
/// event per notch, a moment apart.
fn scroll_plan(at: Option<(u16, u16)>, y_notches: i64, x_notches: i64) -> Vec<Step> {
    let mut plan = Plan::default();
    if let Some((x, y)) = at {
        plan.move_to(x, y);
        plan.pause(60);
    }
    let signed = |notches: i64| {
        if notches > 0 {
            WHEEL_NOTCH
        } else {
            -WHEEL_NOTCH
        }
    };
    for _ in 0..y_notches.unsigned_abs() {
        plan.wheel(signed(y_notches), 0);
        plan.pause(30);
    }
    for _ in 0..x_notches.unsigned_abs() {
        plan.wheel(0, signed(x_notches));
        plan.pause(30);
    }
    plan.steps
}

/// What a wheel turn did, in the order it happened.
fn scroll_outcome(y_notches: i64, x_notches: i64, capped: bool) -> String {
    let mut turns: Vec<String> = Vec::new();
    for (notches, positive, negative) in [(y_notches, "up", "down"), (x_notches, "right", "left")] {
        if notches != 0 {
            turns.push(format!(
                "{} notch(es) {}",
                notches.unsigned_abs(),
                if notches > 0 { positive } else { negative }
            ));
        }
    }
    if turns.is_empty() {
        turns.push("0 notch(es) down".to_owned());
    }
    let cut = if capped {
        format!(" — {WHEEL_MAX_NOTCHES} is the most one call turns")
    } else {
        String::new()
    };
    format!("scrolled {} on this machine{cut}", turns.join(" and "))
}

/// Turn the wheel `y_notches` up (positive) or down, then `x_notches`
/// right (positive) or left — at most [`WHEEL_MAX_NOTCHES`] each way. At
/// the capture pixel `at` when one is given, else at the pointer — and
/// never over this app's own window, which a wheel turned there would
/// scroll.
pub(crate) fn scroll(
    y_notches: i64,
    x_notches: i64,
    at: Option<LocalPoint>,
    brake: &dyn Fn() -> bool,
) -> Result<String, String> {
    let most = WHEEL_MAX_NOTCHES.unsigned_abs();
    let capped = y_notches.unsigned_abs() > most || x_notches.unsigned_abs() > most;
    let (y_notches, x_notches) = (
        y_notches.clamp(-WHEEL_MAX_NOTCHES, WHEEL_MAX_NOTCHES),
        x_notches.clamp(-WHEEL_MAX_NOTCHES, WHEEL_MAX_NOTCHES),
    );
    // Aiming at a point runs the own-window guard on it too. With none the
    // wheel turns wherever the pointer is — over this app's own window too,
    // unless looked for — so that is where the guard looks instead.
    let guard = wheel_guard(at.map(|at| at.screen), brake);
    guard()?;
    // A wheel turned at the pointer moves nothing: the primary sink
    // serves, as before, and no capture is needed first.
    let mut sink = match &at {
        Some(at) => LocalInput::over(&at.space)?,
        None => LocalInput::open()?,
    };
    let steps = scroll_plan(at.map(|at| at.wire), y_notches, x_notches);
    play(&mut sink, &steps, &guard)?;
    Ok(scroll_outcome(y_notches, x_notches, capped))
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DestroyWindow, HWND_BOTTOM, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOOWNERZORDER,
        SWP_NOSIZE, SetCursorPos, SetWindowPos, WS_CAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
        WS_OVERLAPPED, WS_VISIBLE,
    };
    use windows::core::PCWSTR;

    /// A plan as labels, pauses dropped (the order of input is what the
    /// tests pin). Test-only: never used for logging.
    fn outline(steps: &[Step]) -> Vec<String> {
        let mut out = Vec::new();
        for step in steps {
            if let Step::Events(events) = step {
                out.extend(events.iter().map(label));
            }
        }
        out
    }

    /// A plan as labels with every pause a "wait" line — for the tests
    /// that pin how long something is held.
    fn paced(steps: &[Step]) -> Vec<String> {
        let mut out = Vec::new();
        for step in steps {
            match step {
                Step::Events(events) => out.extend(events.iter().map(label)),
                Step::Pause(delay) => out.push(format!("wait {}", delay.as_millis())),
            }
        }
        out
    }

    fn label(event: &InputEvent) -> String {
        match event {
            InputEvent::Key {
                scan_code, state, ..
            } => format!("{state:?} {scan_code:#04x}"),
            InputEvent::Text { code_points, .. } => format!("text {code_points:?}"),
            InputEvent::MouseMove { x, y, .. } => format!("move {x} {y}"),
            InputEvent::MouseButton { button, state, .. } => format!("{state:?} {button:?}"),
            InputEvent::Wheel {
                delta_v, delta_h, ..
            } => format!("wheel v{delta_v} h{delta_h}"),
            InputEvent::AllKeysUp { .. } => "all up".to_owned(),
        }
    }

    /// A capture's space: where its corner is on the screen, the picture's
    /// size, and the captured area's.
    fn space(origin: (i32, i32), shot: (u32, u32), screen: (u32, u32)) -> LocalSpace {
        LocalSpace {
            origin_x: origin.0,
            origin_y: origin.1,
            width: shot.0,
            height: shot.1,
            screen_width: screen.0,
            screen_height: screen.1,
        }
    }

    /// The wire coordinate the sink's own wire-to-pixel decode
    /// (`normalized_to_px`) turns into pixel `px` of an `extent`-wide
    /// capture: its exact inverse.
    fn wire_of(px: i32, extent: u32) -> u16 {
        u16::try_from((i64::from(px) * 65_536 / i64::from(extent)).min(65_535)).unwrap()
    }

    /// A plan with every group of events replaced by the sink's documented
    /// no-op — `AllKeysUp` with nothing held — and its pauses kept: the
    /// plan's timing and its asks can be played on a real desktop, and
    /// nothing reaches a window.
    fn hushed(steps: &[Step]) -> Vec<Step> {
        steps
            .iter()
            .map(|step| match step {
                Step::Events(_) => Step::Events(vec![InputEvent::AllKeysUp {
                    trigger: AllKeysUpTrigger::Disconnect,
                }]),
                Step::Pause(delay) => Step::Pause(*delay),
            })
            .collect()
    }

    /// A sink over the primary monitor for a test that sends nothing a
    /// window would see — `None` where there is no desktop to inject on.
    fn quiet_sink() -> Option<LocalInput> {
        match LocalInput::open() {
            Ok(sink) => Some(sink),
            Err(err) => {
                eprintln!("no desktop to inject on here: {err}");
                None
            }
        }
    }

    #[test]
    fn utf16_chunks_keep_surrogate_pairs_whole() {
        assert_eq!(split_utf16("hello", 5), vec!["hello"]);
        assert_eq!(split_utf16("hello", 2), vec!["he", "ll", "o"]);
        assert!(split_utf16("", 4).is_empty());
        // 'a' (1 unit), the emoji (2 units), 'b' (1 unit).
        assert_eq!(split_utf16("a😀b", 2), vec!["a", "😀", "b"]);
        assert_eq!(split_utf16("a😀b", 3), vec!["a😀", "b"]);
        assert_eq!(
            split_utf16("a😀b", 1),
            vec!["a", "😀", "b"],
            "a limit below one pair still never splits it"
        );
        let long = "x".repeat(1000);
        let chunks = split_utf16(&long, TEXT_CHUNK_UNITS);
        assert_eq!(
            chunks.iter().map(String::len).collect::<Vec<_>>(),
            vec![400, 400, 200]
        );
    }

    #[test]
    fn typed_text_presses_enter_between_lines() {
        assert_eq!(
            outline(&text_plan("ab\ncd")),
            vec![
                "text \"ab\"",
                "Pressed 0x1c",
                "Released 0x1c",
                "text \"cd\""
            ]
        );
        // Windows line endings and empty lines.
        assert_eq!(
            outline(&text_plan("a\r\n\r\nb")),
            vec![
                "text \"a\"",
                "Pressed 0x1c",
                "Released 0x1c",
                "Pressed 0x1c",
                "Released 0x1c",
                "text \"b\"",
            ]
        );
        let long = "y".repeat(900);
        let typed = outline(&text_plan(&long))
            .into_iter()
            .filter(|line| line.starts_with("text"))
            .count();
        assert_eq!(typed, 3, "900 characters arrive as three chunks");
    }

    #[test]
    fn a_chord_holds_modifiers_around_the_key_and_releases_in_reverse() {
        let key = (0x2Eu16, false); // 'c'
        assert_eq!(
            outline(&key_plan(key, &[Modifier::Ctrl], 1, None)),
            vec![
                "Pressed 0x1d",
                "Pressed 0x2e",
                "Released 0x2e",
                "Released 0x1d"
            ]
        );
        assert_eq!(
            outline(&key_plan(key, &[Modifier::Ctrl, Modifier::Shift], 2, None)),
            vec![
                "Pressed 0x1d",
                "Pressed 0x2a",
                "Pressed 0x2e",
                "Released 0x2e",
                "Pressed 0x2e",
                "Released 0x2e",
                "Released 0x2a",
                "Released 0x1d",
            ]
        );
        assert_eq!(
            outline(&key_plan((0x5Bu16, true), &[], 1, None)),
            vec!["Pressed 0x5b", "Released 0x5b"]
        );
    }

    #[test]
    fn modifiers_parse_case_insensitively_and_nothing_else() {
        assert_eq!(Modifier::parse("CTRL"), Some(Modifier::Ctrl));
        assert_eq!(Modifier::parse(" Shift "), Some(Modifier::Shift));
        assert_eq!(Modifier::parse("alt"), Some(Modifier::Alt));
        assert_eq!(Modifier::parse("Windows"), Some(Modifier::Win));
        assert_eq!(Modifier::parse("x"), None);
        assert_eq!(Modifier::parse(""), None);
        assert_eq!(Modifier::Win.scan_code(), (0x5B, true));
    }

    #[test]
    fn only_shell_shortcuts_hand_control_to_windows() {
        let esc = (0x01u16, false);
        let tab = (0x0Fu16, false);
        let r = (0x13u16, false);
        assert!(hands_off_to_windows((0x5Bu16, true), &[]), "bare Win");
        assert!(hands_off_to_windows(r, &[Modifier::Win]), "win+r");
        assert!(hands_off_to_windows(esc, &[Modifier::Ctrl]), "ctrl+esc");
        assert!(hands_off_to_windows(tab, &[Modifier::Alt]), "alt+tab");
        assert!(!hands_off_to_windows(r, &[]), "plain r types into the app");
        assert!(
            !hands_off_to_windows(r, &[Modifier::Ctrl]),
            "ctrl+r stays in it"
        );
        assert!(!hands_off_to_windows(tab, &[]));
    }

    #[test]
    fn monitor_pixels_map_into_the_screenshot_and_off_it() {
        let space = space((0, 0), (1600, 900), (1920, 1080));
        assert_eq!(fit_to_shot(960, 540, &space), Some((800, 450)));
        assert_eq!(fit_to_shot(1919, 1079, &space), Some((1599, 899)));
        assert_eq!(fit_to_shot(-1, 5, &space), None);
        assert_eq!(fit_to_shot(1920, 0, &space), None);
        assert_eq!(fit_to_shot(5, 1080, &space), None);
    }

    #[test]
    fn a_plain_click_a_tap_and_a_left_drag_are_what_they_were() {
        assert_eq!(
            paced(&click_plan((10, 20), MouseButton::Left, &[], 2)),
            vec![
                "move 10 20",
                "wait 60",
                "Pressed Left",
                "wait 35",
                "Released Left",
                "wait 70",
                "Pressed Left",
                "wait 35",
                "Released Left",
                "wait 70",
            ]
        );
        assert_eq!(
            paced(&key_plan((0x2Eu16, false), &[], 1, None)),
            vec!["Pressed 0x2e", "wait 30", "Released 0x2e", "wait 40"]
        );
        let drag = outline(&drag_plan((0, 0), (65_535, 65_535), MouseButton::Left));
        assert_eq!(drag.len(), 2 + DRAG_STEPS + 1);
        assert_eq!(drag[..3], ["move 0 0", "Pressed Left", "move 4681 4681"]);
        assert_eq!(
            drag[drag.len() - 2..],
            ["move 65535 65535", "Released Left"]
        );
    }

    #[test]
    fn a_click_holds_its_modifiers_in_order_and_lets_go_in_reverse() {
        assert_eq!(
            paced(&click_plan(
                (10, 20),
                MouseButton::Left,
                &[Modifier::Ctrl, Modifier::Shift],
                2
            )),
            vec![
                "move 10 20",
                "wait 60",
                "Pressed 0x1d",
                "Pressed 0x2a",
                "wait 40",
                "Pressed Left",
                "wait 35",
                "Released Left",
                "wait 70",
                "Pressed Left",
                "wait 35",
                "Released Left",
                "wait 70",
                "Released 0x2a",
                "Released 0x1d",
            ]
        );
        // One modifier, a double click with the right button.
        assert_eq!(
            outline(&click_plan(
                (0, 0),
                MouseButton::Right,
                &[Modifier::Ctrl],
                2
            )),
            vec![
                "move 0 0",
                "Pressed 0x1d",
                "Pressed Right",
                "Released Right",
                "Pressed Right",
                "Released Right",
                "Released 0x1d",
            ]
        );
    }

    // One pause in the plan, the shape pinned here. `play` sleeps it in
    // slices and asks the guard between them: see
    // `a_hold_asks_its_guard_the_whole_way_and_ends_at_the_first_no`.
    #[test]
    fn a_held_key_goes_down_waits_once_and_comes_up() {
        let key = (0x2Eu16, false); // 'c'
        assert_eq!(
            paced(&key_plan(key, &[], 1, held_for(Some(500)))),
            vec!["Pressed 0x2e", "wait 500", "Released 0x2e", "wait 40"]
        );
        // The modifiers stay down around every hold.
        assert_eq!(
            paced(&key_plan(key, &[Modifier::Ctrl], 2, held_for(Some(500)))),
            vec![
                "Pressed 0x1d",
                "wait 40",
                "Pressed 0x2e",
                "wait 500",
                "Released 0x2e",
                "wait 40",
                "Pressed 0x2e",
                "wait 500",
                "Released 0x2e",
                "wait 40",
                "Released 0x1d",
            ]
        );
        // No hold, or a zero one, is the tap it always was.
        for hold in [None, Some(0)] {
            assert_eq!(
                paced(&key_plan(key, &[], 1, held_for(hold))),
                vec!["Pressed 0x2e", "wait 30", "Released 0x2e", "wait 40"]
            );
        }
    }

    #[test]
    fn a_hold_is_cut_at_its_limit_and_no_hold_is_a_tap() {
        assert_eq!(held_for(None), None);
        assert_eq!(held_for(Some(0)), None);
        assert_eq!(held_for(Some(1_500)), Some(1_500));
        assert_eq!(held_for(Some(HOLD_MAX_MS)), Some(HOLD_MAX_MS));
        assert_eq!(held_for(Some(u64::MAX)), Some(HOLD_MAX_MS));
    }

    /// A pause is cut into slices that are the whole of it — so an unbraked
    /// plan keeps the timing it had — and none of them longer than the
    /// limit.
    #[test]
    fn a_pause_is_cut_into_slices_that_are_the_whole_of_it() {
        // (total, slice) → (how many slices, how long the last one is).
        assert_eq!(sliced(0, 50), (0, 0), "nothing to wait is not waited");
        assert_eq!(sliced(1, 50), (1, 1));
        assert_eq!(sliced(49, 50), (1, 49));
        assert_eq!(sliced(50, 50), (1, 50), "one slice: the guard is not asked");
        assert_eq!(sliced(51, 50), (2, 1), "just over: asked once");
        assert_eq!(sliced(99, 50), (2, 49));
        assert_eq!(sliced(100, 50), (2, 50));
        assert_eq!(sliced(500, 50), (10, 50));
        assert_eq!(sliced(HOLD_MAX_MS, PAUSE_SLICE_MS), (60, PAUSE_SLICE_MS));
        assert_eq!(sliced(500, 0), (1, 500), "a zero-length slice cuts nothing");
        // Whatever is asked for, with a real slice length: the last slice
        // is within the limit, and the slices add up to the pause exactly.
        for (total, slice) in [
            (1u64, 1u64),
            (2, 1),
            (49, 50),
            (50, 50),
            (51, 50),
            (149, 50),
            (150, 50),
            (151, 50),
            (499, 50),
            (500, 50),
            (501, 50),
            (1_000, 7),
            (HOLD_MAX_MS, PAUSE_SLICE_MS),
            (u64::MAX, 1),
            (u64::MAX, 7),
            (u64::MAX, 50),
        ] {
            let (slices, last) = sliced(total, slice);
            assert!(last <= slice, "total {total}, slice {slice}");
            assert_eq!(
                slices.saturating_sub(1) * slice + last,
                total,
                "total {total}, slice {slice}"
            );
        }
    }

    /// A hold asks its guard the whole way — before each group and between
    /// every slice of its pause — and ends at the first no, not when the
    /// hold would have: a key held comes up within a slice of the brake.
    /// Played on the hold's own plan with no real event in it (`hushed`).
    #[test]
    fn a_hold_asks_its_guard_the_whole_way_and_ends_at_the_first_no() {
        let Some(mut sink) = quiet_sink() else {
            return;
        };
        let key = (0x2Eu16, false); // 'c'
        let steps = hushed(&key_plan(key, &[], 1, held_for(Some(500))));
        // Before each of the two groups, and between the ten slices of the
        // hold: nine times. The pause after the release ends the plan and
        // is not asked.
        let asked = std::cell::Cell::new(0u32);
        let started = std::time::Instant::now();
        play(&mut sink, &steps, &|| {
            asked.set(asked.get() + 1);
            Ok(())
        })
        .unwrap();
        assert_eq!(
            asked.get(),
            2 + 9,
            "asked before both groups and between every slice"
        );
        let taken = started.elapsed();
        assert!(
            Duration::from_millis(490) <= taken && taken < Duration::from_secs(5),
            "the slices are one 500 ms hold — not a slice of it, not ten of them: {taken:?}"
        );

        // The third ask says no — two slices, 100 ms, into the hold. The
        // plan ends there and nothing waits the hold out; what releases the
        // key is the caller's drop guard, as after any refused plan.
        let asked = std::cell::Cell::new(0u32);
        let started = std::time::Instant::now();
        let stopped = play(&mut sink, &steps, &|| {
            asked.set(asked.get() + 1);
            if asked.get() < 3 {
                Ok(())
            } else {
                Err("stopped".to_owned())
            }
        });
        assert_eq!(stopped, Err("stopped".to_owned()));
        assert_eq!(asked.get(), 3, "nothing is asked after the no");
        let taken = started.elapsed();
        assert!(
            taken < Duration::from_millis(450),
            "ended at the first no, 100 ms in — the hold was waited out: {taken:?}"
        );
    }

    /// The pause that ends a plan only lets what was done settle, so it is
    /// not asked: a click that was made is still reported made when the
    /// brake lands right after it.
    #[test]
    fn the_pause_that_ends_a_plan_is_asked_nothing() {
        let Some(mut sink) = quiet_sink() else {
            return;
        };
        // Onto the point, wait 60, down, wait 35, up, wait 70: asked before
        // the move, between the two slices of the 60, before the down and
        // before the up — four times. The 35 is one slice and the 70 ends
        // the plan: neither is asked.
        let steps = hushed(&click_plan((10, 20), MouseButton::Left, &[], 1));
        let asked = std::cell::Cell::new(0u32);
        play(&mut sink, &steps, &|| {
            asked.set(asked.get() + 1);
            if asked.get() <= 4 {
                Ok(())
            } else {
                Err("stopped".to_owned())
            }
        })
        .unwrap();
        assert_eq!(
            asked.get(),
            4,
            "never asked during the pause that ends the plan"
        );
    }

    #[test]
    fn the_wheel_turns_vertically_first_then_horizontally() {
        assert_eq!(
            paced(&scroll_plan(Some((10, 20)), 2, -3)),
            vec![
                "move 10 20",
                "wait 60",
                "wheel v120 h0",
                "wait 30",
                "wheel v120 h0",
                "wait 30",
                "wheel v0 h-120",
                "wait 30",
                "wheel v0 h-120",
                "wait 30",
                "wheel v0 h-120",
                "wait 30",
            ]
        );
        assert_eq!(
            outline(&scroll_plan(None, 0, 2)),
            vec!["wheel v0 h120", "wheel v0 h120"]
        );
        // Vertical alone, the way it was.
        assert_eq!(
            outline(&scroll_plan(None, -2, 0)),
            vec!["wheel v-120 h0", "wheel v-120 h0"]
        );
        assert!(outline(&scroll_plan(None, 0, 0)).is_empty());
    }

    #[test]
    fn a_wheel_report_names_each_axis_in_turn() {
        assert_eq!(
            scroll_outcome(2, 0, false),
            "scrolled 2 notch(es) up on this machine"
        );
        assert_eq!(
            scroll_outcome(0, -3, false),
            "scrolled 3 notch(es) left on this machine"
        );
        assert_eq!(
            scroll_outcome(-2, 3, false),
            "scrolled 2 notch(es) down and 3 notch(es) right on this machine"
        );
        assert_eq!(
            scroll_outcome(0, 0, false),
            "scrolled 0 notch(es) down on this machine"
        );
        assert_eq!(
            scroll_outcome(0, 10, true),
            "scrolled 10 notch(es) right on this machine — 10 is the most one call turns"
        );
    }

    /// A wheel turned at the pointer — no point given — is refused while
    /// the pointer is over this app's own window, and told to give a point.
    /// Aimed at a point, its refusals are every mouse action's, and the
    /// brake comes before either.
    #[test]
    fn a_wheel_at_the_pointer_over_this_app_is_refused_and_asked_for_a_point() {
        // (braked, own window, aimed at a point)
        assert_eq!(wheel_refusal(false, false, false), None);
        assert_eq!(wheel_refusal(false, false, true), None);
        assert_eq!(
            wheel_refusal(false, true, true),
            Some(Refusal::OwnWindow),
            "an aimed point in this app's window: as any click's"
        );
        assert_eq!(
            wheel_refusal(false, true, false),
            Some(Refusal::PointerInOwnWindow)
        );
        assert_eq!(
            wheel_refusal(true, true, false),
            Some(Refusal::Stopped),
            "the brake comes first"
        );
        assert_eq!(wheel_refusal(true, false, true), Some(Refusal::Stopped));
        // What the model is told, whole: that it was not done, and to give
        // a point off a screenshot.
        assert_eq!(
            Refusal::PointerInOwnWindow.to_string(),
            "not done: the pointer is over this app's own window, so the wheel would scroll \
             this app — the assistant never operates its own app. Take a local screenshot \
             and give the x, y of the pixel to scroll"
        );
    }

    /// 0.21.0 (the owner): a stopped action's refusal is the brake's own
    /// note — read from the brake, never a copy — so it says what stopped
    /// the turn. (The brake is process-wide: the tests that set it run one
    /// at a time.)
    #[test]
    fn a_stopped_action_says_the_brake_s_own_words() {
        let _one_at_a_time = super::super::stop::BRAKE_TESTS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        use super::super::stop::{StopReason, begin_turn, brake};
        for (reason, words) in [
            (StopReason::Key, "you pressed Esc 3 times"),
            (StopReason::Button, "you pressed Stop"),
            (
                StopReason::Remote("Laptop".to_owned()),
                "Laptop stopped it from another computer",
            ),
        ] {
            begin_turn();
            brake(reason);
            assert_eq!(
                Refusal::Stopped.to_string(),
                format!(
                    "not done: the person stopped this turn ({words}) — do nothing more on this \
                     machine; answer with what was done so far"
                )
            );
        }
        begin_turn();
    }

    #[test]
    fn a_drag_uses_the_button_it_is_given() {
        let drag = outline(&drag_plan((100, 200), (300, 400), MouseButton::Right));
        assert_eq!(drag.len(), 2 + DRAG_STEPS + 1);
        assert_eq!(drag[0], "move 100 200");
        assert_eq!(drag[1], "Pressed Right");
        assert_eq!(drag[drag.len() - 2], "move 300 400");
        assert_eq!(drag[drag.len() - 1], "Released Right");
        assert_eq!(button_name(MouseButton::Left), "left");
        assert_eq!(button_name(MouseButton::Right), "right");
    }

    /// A drag stopped with its button down is carried back to where the
    /// button went down — in the drag's own steps — and let go only there.
    /// Stopped before the button went down, nothing is carried.
    #[test]
    fn a_stopped_drag_is_carried_back_to_its_start_and_let_go_there() {
        let start = (1_000u16, 2_000u16);
        let end = (61_000u16, 52_000u16);
        let way_back = Some(WayBack {
            start,
            button: MouseButton::Left,
        });
        // Stopped half-way along the travel.
        let midway = drag_path(start, end)[DRAG_STEPS / 2 - 1];
        assert_ne!(midway, start);
        let back = paced(&way_back_plan(way_back, Some(midway), 1).unwrap());
        let mut expected: Vec<String> = drag_path(midway, start)
            .iter()
            .map(|(x, y)| format!("move {x} {y}"))
            .flat_map(|place| [place, "wait 15".to_owned()])
            .collect();
        expected.extend(["wait 80".to_owned(), "Released Left".to_owned()]);
        assert_eq!(back, expected);
        // Every step of the way back lies between where it was stopped and
        // the start, and the last is exactly the start: the drop lands
        // where the pick-up was.
        let returns = drag_path(midway, start);
        assert_eq!(returns.len(), DRAG_STEPS);
        assert_eq!(returns.last(), Some(&start));
        assert!(
            returns
                .iter()
                .all(|(x, y)| start.0 <= *x && *x <= midway.0 && start.1 <= *y && *y <= midway.1)
        );
        // Stopped right after the button went down, before it travelled:
        // carried back from the start to the start — every move onto it —
        // and let go there.
        let at_once = outline(&way_back_plan(way_back, Some(start), 1).unwrap());
        assert_eq!(at_once.len(), DRAG_STEPS + 1);
        assert!(
            at_once[..DRAG_STEPS]
                .iter()
                .all(|place| place == &format!("move {} {}", start.0, start.1))
        );
        assert_eq!(at_once.last(), Some(&"Released Left".to_owned()));

        // Stopped before the button went down — nothing held — nothing is
        // carried: the plan ends where it is, as before.
        assert!(way_back_plan(way_back, Some(start), 0).is_none());
        // A plan with no way back is never carried back, whatever it holds:
        // its drop guard releases it where it is.
        assert!(way_back_plan(None, Some(midway), 1).is_none());
    }

    /// What a plan carries back from is where its last group left the
    /// pointer: the last move in it.
    #[test]
    fn a_group_leaves_the_pointer_at_its_last_move() {
        let moved = |x: u16, y: u16| InputEvent::MouseMove { seq: 0, x, y };
        let key = InputEvent::Key {
            seq: 0,
            scan_code: 0x1D,
            extended: false,
            state: ButtonState::Pressed,
        };
        assert_eq!(leaves_pointer_at(&[moved(1, 2), key.clone()]), Some((1, 2)));
        assert_eq!(
            leaves_pointer_at(&[key.clone(), moved(3, 4), moved(5, 6)]),
            Some((5, 6)),
            "the last move of the group, not the first"
        );
        assert_eq!(leaves_pointer_at(&[key]), None);
        assert_eq!(leaves_pointer_at(&[]), None);
    }

    #[test]
    fn a_region_with_an_origin_maps_both_ways() {
        // A region at (120, 80), 800x600 on the screen, sent as 400x300.
        let space = space((120, 80), (400, 300), (800, 600));
        assert_eq!(fit_to_shot(120, 80, &space), Some((0, 0)));
        assert_eq!(fit_to_shot(520, 380, &space), Some((200, 150)));
        assert_eq!(fit_to_shot(919, 679, &space), Some((399, 299)));
        // Outside: the pixel before its corner, the one past its far edge.
        assert_eq!(fit_to_shot(119, 80, &space), None);
        assert_eq!(fit_to_shot(120, 79, &space), None);
        assert_eq!(fit_to_shot(920, 80, &space), None);
        assert_eq!(fit_to_shot(120, 680, &space), None);
        // The other way: a wire coordinate lands on the screen, origin
        // included.
        let corner = space.aim((0, 0));
        assert_eq!((corner.wire, corner.screen), ((0, 0), (120, 80)));
        assert_eq!(corner.space, space);
        let middle = space.aim((32_767, 32_767));
        assert_eq!(middle.screen, (520, 380));
        let far = space.aim((65_535, 65_535));
        assert_eq!(far.screen, (919, 679));
        assert_eq!(
            fit_to_shot(far.screen.0, far.screen.1, &space),
            Some((399, 299))
        );
    }

    #[test]
    fn a_monitor_left_of_the_primary_maps_both_ways() {
        // A 1920x1080 monitor to the left of and above the primary one.
        let space = space((-1920, -1080), (1600, 900), (1920, 1080));
        assert_eq!(fit_to_shot(-1920, -1080, &space), Some((0, 0)));
        assert_eq!(fit_to_shot(-1, -1, &space), Some((1599, 899)));
        // The primary monitor's corner is not on this one.
        assert_eq!(fit_to_shot(0, 0, &space), None);
        assert_eq!(fit_to_shot(-1921, 0, &space), None);
        assert_eq!(space.aim((0, 0)).screen, (-1920, -1080));
        assert_eq!(space.aim((65_535, 65_535)).screen, (-1, -1));
    }

    #[test]
    fn a_small_region_is_one_to_one() {
        // 200x200 is under the long edge: the picture is the screen.
        let space = space((300, 200), (200, 200), (200, 200));
        assert_eq!(fit_to_shot(300, 200, &space), Some((0, 0)));
        assert_eq!(fit_to_shot(399, 299, &space), Some((99, 99)));
        assert_eq!(fit_to_shot(499, 399, &space), Some((199, 199)));
        assert_eq!(fit_to_shot(500, 399, &space), None);
        assert_eq!(fit_to_shot(499, 400, &space), None);
        for px in [0, 1, 57, 150, 199] {
            let at = space.aim((wire_of(px, 200), wire_of(px, 200)));
            assert_eq!(at.screen, (300 + px, 200 + px), "pixel {px}");
        }
        assert_eq!(
            size_note(200, 200, 200, 200),
            "200x200 px, captured at native resolution"
        );
        assert_eq!(
            size_note(1920, 1080, 1600, 900),
            "1920x1080 screen px, scaled to 1600x900"
        );
    }

    #[test]
    fn a_region_is_cut_to_the_screens_or_refused() {
        // Three 1920x1080 monitors side by side, one row of them above.
        let screen = ScreenRect {
            left: -1920,
            top: -200,
            width: 5760,
            height: 2240,
        };
        let inside = ScreenRect {
            left: -100,
            top: 50,
            width: 400,
            height: 300,
        };
        assert_eq!(clamp_region(-100, 50, 400, 300, screen), Some(inside));
        // Hanging over the left edge: 80 px are off the screens, from
        // -2000 to -1920; the 320 that remain run to the region's far edge.
        assert_eq!(
            clamp_region(-2000, 0, 400, 300, screen),
            Some(ScreenRect {
                left: -1920,
                top: 0,
                width: 320,
                height: 300
            })
        );
        // Over the right edge (the screens end at 3840), and over the top.
        assert_eq!(
            clamp_region(3740, 0, 400, 300, screen),
            Some(ScreenRect {
                left: 3740,
                top: 0,
                width: 100,
                height: 300
            })
        );
        assert_eq!(
            clamp_region(0, -300, 100, 200, screen),
            Some(ScreenRect {
                left: 0,
                top: -200,
                width: 100,
                height: 100
            })
        );
        // None of it on a screen, or nothing asked for.
        assert_eq!(clamp_region(3840, 0, 10, 10, screen), None);
        assert_eq!(clamp_region(-3000, 0, 100, 100, screen), None);
        assert_eq!(clamp_region(0, 0, 0, 100, screen), None);
        // Whatever the model sends, nothing overflows: the whole screen
        // asked for with extremes comes back whole, and far past it is
        // still nothing.
        assert_eq!(
            clamp_region(i32::MIN, i32::MIN, u32::MAX, u32::MAX, screen),
            Some(screen)
        );
        assert_eq!(clamp_region(i32::MAX, 0, u32::MAX, 5, screen), None);
        // Starting far off to one side, but wide enough to reach: the
        // screens' whole width, nothing lost to the overflow.
        assert_eq!(
            clamp_region(i32::MIN, 50, u32::MAX, 10, screen),
            Some(ScreenRect {
                left: -1920,
                top: 50,
                width: 5760,
                height: 10
            })
        );
        // A pixel far off every screen is still nothing.
        assert_eq!(clamp_region(i32::MIN, i32::MIN, 1, 1, screen), None);
    }

    #[test]
    fn monitors_are_listed_primary_first_then_left_to_right_then_top_to_bottom() {
        let raw = |left: i32, top: i32, primary: bool| RawMonitor {
            rect: ScreenRect {
                left,
                top,
                width: 1920,
                height: 1080,
            },
            primary,
        };
        // Listed in no particular order, as Windows may.
        let list = in_capture_order(vec![
            raw(1920, 0, false),
            raw(0, 0, true),
            raw(0, 1080, false),
            raw(-1920, 0, false),
        ]);
        let described: Vec<(u32, bool, i32, i32)> = list
            .iter()
            .map(|monitor| {
                (
                    monitor.index,
                    monitor.primary,
                    monitor.origin_x,
                    monitor.origin_y,
                )
            })
            .collect();
        assert_eq!(
            described,
            vec![
                (0, true, 0, 0),
                (1, false, -1920, 0),
                (2, false, 0, 1080),
                (3, false, 1920, 0)
            ],
            "left-to-right comes first: the one under the primary is still left of the one \
             to the primary's right"
        );
        assert!(
            list.iter()
                .all(|monitor| monitor.width == 1920 && monitor.height == 1080)
        );
        // Same corner (mirrored clones): the order is still fixed.
        let twins = in_capture_order(vec![raw(0, 0, true), raw(-1920, 0, false)]);
        assert_eq!(
            twins
                .iter()
                .map(|monitor| monitor.index)
                .collect::<Vec<_>>(),
            vec![0, 1]
        );
    }

    #[test]
    fn the_captured_area_is_the_sinks_rectangle() {
        // A monitor to the left of the primary, sent as half its size.
        let wide = space((-1920, 100), (800, 600), (1600, 1200));
        assert_eq!(
            wide.monitor_rect().unwrap(),
            MonitorRect::new(-1920, 100, 1600, 1200).unwrap()
        );
        let native = space((300, 200), (200, 200), (200, 200));
        assert_eq!(
            native.monitor_rect().unwrap(),
            MonitorRect::new(300, 200, 200, 200).unwrap()
        );
    }

    /// A sink is never built for a capture that lies off every screen —
    /// and the refusal names no coordinates. Asks Windows for the desktop,
    /// so it holds on a real one and where there is none alike.
    #[test]
    fn a_sink_is_never_built_for_a_capture_off_every_screen() {
        let far = space((1_000_000, 1_000_000), (10, 10), (10, 10));
        let err = match LocalInput::over(&far) {
            Ok(_) => panic!("a capture off every screen got a sink"),
            Err(err) => err,
        };
        assert!(
            !err.contains("monitor rectangle at"),
            "no coordinates in the message: {err}"
        );
    }

    /// Runs on a real desktop (the developer machine) and on CI, where
    /// there may be none to copy from: it must never panic either way and,
    /// when a picture comes back, it must be a well-formed downscaled JPEG.
    #[test]
    fn a_capture_is_a_well_formed_jpeg_or_a_typed_error() {
        match screenshot() {
            Ok(shot) => {
                assert!(shot.space.width > 0 && shot.space.height > 0);
                assert!(shot.space.width.max(shot.space.height) <= MAX_EDGE);
                assert!(shot.space.screen_width >= shot.space.width);
                assert_eq!(&shot.jpeg[..2], &[0xFF, 0xD8], "JPEG magic");
                if let Some((x, y)) = shot.cursor {
                    assert!(x < shot.space.width && y < shot.space.height);
                }
                // The primary monitor is where screen coordinates start.
                assert_eq!((shot.space.origin_x, shot.space.origin_y), (0, 0));
                assert!(
                    shot.note.starts_with("the primary monitor — "),
                    "{}",
                    shot.note
                );
            }
            Err(err) => eprintln!("no desktop to capture here: {err}"),
        }
    }

    #[test]
    fn oversized_text_is_refused_before_anything_is_typed() {
        let never = || false;
        let too_many_lines = "a\n".repeat(TEXT_MAX_LINES + 1);
        assert!(
            type_text(&too_many_lines, &never)
                .unwrap_err()
                .contains("too long")
        );
        let too_long = "x".repeat(TEXT_MAX_UNITS + 1);
        let err = type_text(&too_long, &never).unwrap_err();
        assert!(err.contains("too long"));
        // The limit is in UTF-16 code units, not characters, and the
        // refusal says so: 2001 characters of two units each are over it —
        // under it, were it counted in characters.
        assert!(err.contains("UTF-16 code units"), "{err}");
        let wide = "\u{1F600}".repeat(TEXT_MAX_UNITS / 2 + 1);
        assert_eq!(wide.chars().count(), TEXT_MAX_UNITS / 2 + 1);
        assert!(
            wide.encode_utf16().count() > TEXT_MAX_UNITS,
            "over the limit, so refused before anything is typed"
        );
        assert!(type_text(&wide, &never).unwrap_err().contains("too long"));
    }

    /// A plan stops at the first group its live guard refuses — the desktop
    /// can change between one group and the next (the person brakes the
    /// turn, or alt-tabs back into this app).
    #[test]
    fn a_plan_stops_at_the_first_refused_group() {
        let mut sink = match LocalInput::open() {
            Ok(sink) => sink,
            Err(err) => return eprintln!("no desktop to inject on here: {err}"),
        };
        // `AllKeysUp` with nothing held is the sink's documented no-op, so
        // this plan touches no window.
        let nothing = InputEvent::AllKeysUp {
            trigger: AllKeysUpTrigger::Disconnect,
        };
        let steps = vec![
            Step::Events(vec![nothing.clone()]),
            Step::Events(vec![nothing.clone()]),
            Step::Events(vec![nothing]),
        ];
        let groups = std::cell::Cell::new(0u32);
        let guard = || {
            groups.set(groups.get() + 1);
            if groups.get() < 3 {
                Ok(())
            } else {
                Err("refused".to_owned())
            }
        };
        assert_eq!(
            play(&mut sink, &steps, &guard),
            Err("refused".to_owned()),
            "the third group is where the guard says no"
        );
        assert_eq!(groups.get(), 3, "asked before every group");
    }

    /// A call on a spare thread is not held past its limit — and only one
    /// thread is ever left parked on work that does not end.
    #[test]
    fn a_spare_thread_is_not_waited_for_and_only_one_is_ever_parked() {
        let limit = Duration::from_millis(200);
        let parked = || PARKED_CAPTURE_THREAD.load(Ordering::Acquire);
        assert!(!parked(), "no capture left a thread behind");

        assert_eq!(on_a_spare_thread(limit, || 7).unwrap(), Answered::Done(7));

        // Work that outlasts its limit: given up at the limit, not waited
        // out — and its thread is the one parked.
        let started = std::time::Instant::now();
        let slow = on_a_spare_thread(limit, || std::thread::sleep(Duration::from_millis(1_500)));
        assert_eq!(slow.unwrap(), Answered::Silent);
        assert!(
            started.elapsed() < Duration::from_millis(1_000),
            "gave up at the limit: {:?}",
            started.elapsed()
        );
        assert!(parked());

        // While it is: the next call is not started, and does not wait.
        let started = std::time::Instant::now();
        assert_eq!(on_a_spare_thread(limit, || 9).unwrap(), Answered::Occupied);
        assert!(started.elapsed() < Duration::from_millis(100));

        // Once the parked work ends, a call runs on a thread of its own
        // again.
        while parked() && started.elapsed() < Duration::from_secs(5) {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(!parked(), "the parked thread came back");
        assert_eq!(on_a_spare_thread(limit, || 11).unwrap(), Answered::Done(11));
    }

    /// A window DWM cannot answer for is not cloaked: the lookup passes
    /// over nothing that it found before the cloak check. A handle that is
    /// no window is the plainest case — DwmGetWindowAttribute fails on it.
    #[test]
    fn a_window_dwm_cannot_answer_for_is_not_cloaked() {
        assert!(!cloaked(HWND::default()));
    }

    /// The lookup runs over whatever windows this desktop has — the cloak
    /// check on every visible one included — and comes back cleanly.
    /// Read-only: it shows nothing and names nothing; it looks for a text
    /// no title holds.
    #[test]
    fn no_window_is_found_for_a_text_no_title_holds() {
        assert!(
            find_window(
                "zz — no window on this machine has 5c1d7e9a in its title",
                0
            )
            .is_none()
        );
    }

    // --- live ----------------------------------------------------------------
    //
    // The tests below touch the desktop the person is working on. Each says
    // what it does; none presses a key or a button, and everything is put
    // back. Run them by hand: `cargo test --lib -- --ignored localdesktop`.

    /// The live tests that show or move something take turns: the test
    /// window is never under the pointer the other test moves.
    fn desktop_turn() -> std::sync::MutexGuard<'static, ()> {
        static DESKTOP: std::sync::Mutex<()> = std::sync::Mutex::new(());
        DESKTOP
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    // live: the working light (agent/stop.rs) is shown while its band is
    // pictured and the guard looks under it. The agent's pictures show what
    // is UNDER the light — not the light, which would hide the centre of a
    // tab strip — and the band stays clickable: a point under it is not
    // this app's own window. Shows the light for a moment, then hides it.
    #[test]
    #[ignore = "live: shows the working light for a moment"]
    fn live_the_working_light_is_in_no_picture_and_blocks_no_click() {
        let _turn = desktop_turn();
        // Its own thread, hook and window: as at app start. Run this
        // test on its own, as the module's own live test says.
        super::super::stop::start();
        struct Hide;
        impl Drop for Hide {
            fn drop(&mut self) {
                super::super::stop::working_light(false);
            }
        }
        let _hide = Hide;
        // Its own thread makes the window, then shows it: wait for both.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !super::super::stop::light_ready() {
            assert!(
                std::time::Instant::now() < deadline,
                "the light's window was never made"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        super::super::stop::working_light(true);
        let (left, top, right, bottom) = loop {
            if let Some(rect) = super::super::stop::light_rect() {
                break rect;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "the light did not show within 3 s"
            );
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        assert!(right > left && bottom > top, "the light has a size");

        // Not in the picture (the light asks Windows to be left out of
        // captures; on a Windows older than 10 2004 it would be).
        let shot = capture(Capture::Region {
            x: left,
            y: top,
            w: u32::try_from(right - left).unwrap_or(1),
            h: u32::try_from(bottom - top).unwrap_or(1),
        })
        .expect("the band is captured");
        let pixels = image::load_from_memory(&shot.jpeg)
            .expect("the capture is a JPEG")
            .to_rgb8();
        let amber = |r: i32, g: i32, b: i32| {
            (r - 251).abs() <= 14 && (g - 191).abs() <= 14 && (b - 36).abs() <= 14
        };
        let lit = pixels
            .pixels()
            .filter(|pixel| {
                let [r, g, b] = pixel.0;
                amber(i32::from(r), i32::from(g), i32::from(b))
            })
            .count();
        assert!(
            lit * 20 < pixels.pixels().count(),
            "the light is in the picture: {lit} of {} pixels are its amber",
            pixels.pixels().count()
        );

        // Click-through: under the light is another program's window, or
        // nothing — never this app's.
        assert!(
            !point_is_own_window((left + right) / 2, (top + bottom) / 2),
            "the band the light covers reads as this app's own window: \
             every click there would be refused during a turn"
        );
    }

    const LIVE_TITLE: &str = "Deeparzak localdesktop live capture test 6d1f4a";

    /// A small top-level window of this test process. Shown behind
    /// whatever the person has open, never taking the focus and never on
    /// the taskbar; destroyed when dropped — on a panic too.
    struct TestWindow {
        handle: HWND,
    }

    impl TestWindow {
        fn show(title: &str, rect: ScreenRect) -> Self {
            let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
            let class = wide("STATIC");
            let name = wide(title);
            // SAFETY: CreateWindowExW on a system class, with two
            // NUL-terminated strings that outlive the call. The extended
            // styles are what keep it out of the person's way.
            let window = unsafe {
                CreateWindowExW(
                    WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                    PCWSTR(class.as_ptr()),
                    PCWSTR(name.as_ptr()),
                    WS_OVERLAPPED | WS_CAPTION | WS_VISIBLE,
                    rect.left,
                    rect.top,
                    rect.width,
                    rect.height,
                    None,
                    None,
                    None,
                    None,
                )
            }
            .expect("the test window is created");
            // SAFETY: a live handle from the line above; every flag says
            // "change nothing but the Z order".
            unsafe {
                SetWindowPos(
                    window,
                    Some(HWND_BOTTOM),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                )
            }
            .expect("the test window goes to the back");
            Self { handle: window }
        }
    }

    impl Drop for TestWindow {
        fn drop(&mut self) {
            // SAFETY: created by this thread a moment ago, destroyed here once.
            let _ = unsafe { DestroyWindow(self.handle) };
        }
    }

    /// Puts the pointer back where it was when dropped, so a failed
    /// assertion cannot leave it displaced. Through SetCursorPos rather
    /// than the sink: exact, wherever on the screens the pointer was.
    struct RestorePointer((i32, i32));

    impl Drop for RestorePointer {
        fn drop(&mut self) {
            // SAFETY: SetCursorPos has no preconditions.
            let _ = unsafe { SetCursorPos(self.0.0, self.0.1) };
        }
    }

    // live: reads this machine's display configuration. Shows nothing,
    // injects nothing.
    #[test]
    #[ignore = "live: needs an interactive desktop session"]
    fn live_monitors_start_with_the_primary_and_run_in_order() {
        let list = monitors().expect("monitors");
        assert!(!list.is_empty());
        assert!(list[0].primary, "index 0 is the primary");
        assert_eq!(
            list.iter().filter(|monitor| monitor.primary).count(),
            1,
            "exactly one monitor is the primary"
        );
        assert_eq!(
            (list[0].origin_x, list[0].origin_y),
            (0, 0),
            "the primary monitor is where screen coordinates start"
        );
        let origins: Vec<(i32, i32)> = list[1..]
            .iter()
            .map(|monitor| (monitor.origin_x, monitor.origin_y))
            .collect();
        let mut sorted = origins.clone();
        sorted.sort();
        assert_eq!(
            origins, sorted,
            "the rest left-to-right, then top-to-bottom"
        );
        // Every one has a size, carries its own index, and lies on the
        // screens as a whole.
        let screen = virtual_screen().expect("the virtual screen");
        for (position, monitor) in list.iter().enumerate() {
            assert_eq!(usize::try_from(monitor.index).unwrap(), position);
            assert!(monitor.width > 0 && monitor.height > 0);
            let rect = ScreenRect {
                left: monitor.origin_x,
                top: monitor.origin_y,
                width: monitor.width as i32,
                height: monitor.height as i32,
            };
            assert_eq!(clamped_to(rect, screen), Some(rect));
        }
        // The primary monitor as `screenshot()` sees it is the same one.
        let shot = screenshot().expect("the primary monitor is captured");
        assert_eq!(
            (shot.space.screen_width, shot.space.screen_height),
            (list[0].width, list[0].height)
        );
    }

    // live: copies a 200x200 px corner of the primary monitor. Shows
    // nothing, injects nothing.
    #[test]
    #[ignore = "live: needs an interactive desktop session"]
    fn live_a_small_region_is_captured_at_native_size() {
        let primary = monitors().expect("monitors").remove(0);
        let shot = capture(Capture::Region {
            x: primary.origin_x,
            y: primary.origin_y,
            w: 200,
            h: 200,
        })
        .expect("the region is captured");
        assert_eq!(
            shot.space,
            space((primary.origin_x, primary.origin_y), (200, 200), (200, 200)),
            "exactly the region, at native resolution"
        );
        assert_eq!(&shot.jpeg[..2], &[0xFF, 0xD8], "JPEG magic");
        assert!(
            shot.note
                .contains("200x200 px, captured at native resolution"),
            "note: {}",
            shot.note
        );
        if let Some((x, y)) = shot.cursor {
            assert!(x < 200 && y < 200);
        }
    }

    // live: shows a small window of this test process behind the person's
    // windows for an instant, and destroys it. Injects nothing.
    #[test]
    #[ignore = "live: creates and destroys a window on the interactive desktop"]
    fn live_a_window_is_captured_printwindow_or_from_the_screen() {
        let _turn = desktop_turn();
        let window = TestWindow::show(
            LIVE_TITLE,
            ScreenRect {
                left: 40,
                top: 40,
                width: 200,
                height: 150,
            },
        );
        // Found by its title, case-insensitively; never when this process's
        // own windows are the ones to skip, which is what `capture` passes.
        assert!(find_window(LIVE_TITLE, 0).is_some());
        assert!(find_window(" capture TEST ", 0).is_some());
        assert!(find_window(LIVE_TITLE, std::process::id()).is_none());
        assert!(find_window("", 0).is_none());
        let found = find_window(LIVE_TITLE, 0).expect("the test window");
        assert!(!found.minimized);
        let actual = window_rect(HWND(found.handle as _)).expect("its rectangle");
        assert!(actual.width > 0 && actual.height > 0);

        let shot = capture_window(LIVE_TITLE, 0).expect("the window is captured");
        let (width, height) = (actual.width as u32, actual.height as u32);
        assert_eq!(
            shot.space,
            space((actual.left, actual.top), (width, height), (width, height)),
            "the capture sits where the window sits, at native size"
        );
        assert_eq!(&shot.jpeg[..2], &[0xFF, 0xD8], "JPEG magic");
        assert!(
            shot.note.starts_with(&format!(
                "window \"{LIVE_TITLE}\" at screen ({}, {})",
                actual.left, actual.top
            )),
            "note: {}",
            shot.note
        );
        // Which way Windows gave the pixels is its call: the note says.
        assert!(
            shot.note.ends_with("captured at native resolution")
                || shot.note.contains("captured from the screen instead"),
            "note: {}",
            shot.note
        );
        // And the public rule holds: a window of this process is refused.
        assert!(capture_window(LIVE_TITLE, std::process::id()).is_err());
        drop(window);
    }

    // live: moves the pointer 40 px and puts it back — on a panic too.
    // Presses nothing.
    #[test]
    #[ignore = "live: moves the mouse pointer on the interactive desktop"]
    fn live_move_pointer_moves_the_pointer_and_it_is_put_back() {
        let _turn = desktop_turn();
        let saved = cursor_position().expect("the pointer position");
        let _restore = RestorePointer(saved);
        // A 128 px square around the pointer, one picture pixel to one
        // screen pixel. 128 divides 65536, so the wire coordinate decodes
        // to a whole pixel inside the square.
        const SIZE: i32 = 128;
        let screen = virtual_screen().expect("the virtual screen");
        let left = (saved.0 - 64)
            .max(screen.left)
            .min(screen.left + screen.width - SIZE);
        let top = (saved.1 - 64)
            .max(screen.top)
            .min(screen.top + screen.height - SIZE);
        let space = space(
            (left, top),
            (SIZE as u32, SIZE as u32),
            (SIZE as u32, SIZE as u32),
        );
        let here = (saved.0 - left, saved.1 - top);
        let step = if here.0 + 40 < SIZE { 40 } else { -40 };
        move_pointer(
            space.aim((
                wire_of(here.0 + step, SIZE as u32),
                wire_of(here.1, SIZE as u32),
            )),
            &|| false,
        )
        .expect("the pointer moves");
        let moved = cursor_position().expect("the pointer position");
        // Exactly the pixel asked for. (This assertion is what caught the
        // sink landing one pixel up-left of every position, 2026-12-20.)
        assert_eq!(
            (moved.0 - saved.0, moved.1 - saved.1),
            (step, 0),
            "40 px sideways, and nothing else (from {saved:?} to {moved:?})"
        );
        drop(_restore);
        assert_eq!(cursor_position(), Some(saved), "the pointer is back");
    }

    /// The title of the window [`live_hung_window_host`] shows.
    fn hung_title() -> String {
        format!("{LIVE_TITLE} not answering")
    }

    /// The helper process of
    /// `live_a_window_that_stops_answering_does_not_hold_the_capture`:
    /// killed and reaped when dropped, on a panic too. The test program's
    /// exe is one file for every build of this workspace, so a helper left
    /// running would hold it.
    struct Helper(std::process::Child);

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    // live: the second process of
    // `live_a_window_that_stops_answering_does_not_hold_the_capture`, which
    // starts this test program again with `DEEPZAK_HUNG_WINDOW_HOST` set.
    // Shows one small window at the back and then stops answering — no
    // message pump — until it is killed. Run on its own, it does nothing.
    #[test]
    #[ignore = "live: the host of the hung-window capture test, started by it"]
    fn live_hung_window_host() {
        let Some(ready) = std::env::var_os("DEEPZAK_HUNG_WINDOW_HOST") else {
            return;
        };
        let _window = TestWindow::show(
            &hung_title(),
            ScreenRect {
                left: 60,
                top: 60,
                width: 120,
                height: 90,
            },
        );
        std::fs::write(ready, b"ready").expect("the ready signal");
        std::thread::sleep(Duration::from_secs(30));
    }

    // live: starts a second copy of this test program, which shows one small
    // window at the back and stops answering. The window is captured — at
    // once, again while a thread is parked on it, and once Windows has
    // flagged it — and the copy is killed. Nothing is pressed; the person
    // sees nothing but that window, behind their own, for a few seconds.
    #[test]
    #[ignore = "live: needs an interactive desktop session; starts a helper process"]
    fn live_a_window_that_stops_answering_does_not_hold_the_capture() {
        let _turn = desktop_turn();
        let ready = std::env::temp_dir().join("deepzak-localdesktop-hung-window.ready");
        let _ = std::fs::remove_file(&ready);
        let helper = Helper(
            std::process::Command::new(std::env::current_exe().expect("this test program"))
                .args([
                    "--exact",
                    "agent::localdesktop::tests::live_hung_window_host",
                    "--ignored",
                    "--nocapture",
                ])
                .env("DEEPZAK_HUNG_WINDOW_HOST", &ready)
                .spawn()
                .expect("the helper process is started"),
        );
        let waited = std::time::Instant::now();
        while !ready.exists() && waited.elapsed() < Duration::from_secs(15) {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(ready.exists(), "the helper showed its window");
        let capture = |when: &str| {
            let started = std::time::Instant::now();
            let shot = capture_window(&hung_title(), 0).expect("the window is captured");
            let took = started.elapsed();
            assert!(
                shot.note.contains("captured from the screen instead"),
                "{when}: {}",
                shot.note
            );
            // Which way it went, for whoever runs this by hand.
            eprintln!("{when}: {took:?} — {}", shot.note);
            (took, shot.note)
        };

        // At once, before Windows flags it: PrintWindow is asked on its
        // spare thread, and not waited for beyond its limit. (Before the
        // limit, this very capture sat in PrintWindow for 18 s, until the
        // helper's process went.)
        let (took, note) = capture("at once");
        assert!(
            took < Duration::from_millis(PRINT_WINDOW_MAX_MS + 1_500),
            "{note} after {took:?}"
        );
        if note.contains("did not answer in time") {
            // Its thread is parked on the silent window: a second capture
            // parks no second thread, and does not wait.
            let (took, note) = capture("while one thread is parked");
            assert!(note.contains("still waiting"), "{note}");
            assert!(took < Duration::from_millis(1_000), "{note} after {took:?}");
        }

        // Five seconds without a message pump is Windows' own line: past
        // it the window is not asked at all.
        while waited.elapsed() < Duration::from_secs(7) {
            std::thread::sleep(Duration::from_millis(50));
        }
        let (took, note) = capture("once flagged");
        assert!(note.contains("not responding"), "{note}");
        assert!(took < Duration::from_millis(1_500), "{note} after {took:?}");

        // The helper's exit lets go of whatever thread is parked on its
        // window: nothing is left behind.
        drop(helper);
        let gone = std::time::Instant::now();
        while PARKED_CAPTURE_THREAD.load(Ordering::Acquire)
            && gone.elapsed() < Duration::from_secs(5)
        {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert!(
            !PARKED_CAPTURE_THREAD.load(Ordering::Acquire),
            "the parked thread came back when its window's process went"
        );
        eprintln!(
            "the parked thread came back {:?} after the helper was killed",
            gone.elapsed()
        );
        let _ = std::fs::remove_file(&ready);
    }
}
