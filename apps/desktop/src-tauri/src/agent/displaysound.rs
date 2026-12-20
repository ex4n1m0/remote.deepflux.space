//! Sound and display (the system tools): the volume of the default playback
//! device, the brightness of the monitors, the modes of the primary display,
//! and a warm tint.
//!
//! Reviewed unsafe, the `agent/winctl.rs` precedent: every call is checked,
//! each handle and interface is released on every path, and a name that
//! comes from the system is cut to one line and a fixed length before it is
//! shown.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::Mutex;

use windows::Win32::Devices::Display::{
    DestroyPhysicalMonitors, GetMonitorBrightness, GetNumberOfPhysicalMonitorsFromHMONITOR,
    GetPhysicalMonitorsFromHMONITOR, PHYSICAL_MONITOR, SetMonitorBrightness,
};
use windows::Win32::Foundation::{ERROR_NOT_FOUND, HANDLE, LPARAM, RECT, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::Gdi::{
    CDS_FULLSCREEN, CDS_TEST, ChangeDisplaySettingsExW, CreateDCW, DEVMODEW, DISP_CHANGE,
    DISP_CHANGE_BADDUALVIEW, DISP_CHANGE_BADFLAGS, DISP_CHANGE_BADMODE, DISP_CHANGE_BADPARAM,
    DISP_CHANGE_FAILED, DISP_CHANGE_NOTUPDATED, DISP_CHANGE_RESTART, DISP_CHANGE_SUCCESSFUL,
    DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICE_MIRRORING_DRIVER,
    DISPLAY_DEVICE_PRIMARY_DEVICE, DISPLAY_DEVICEW, DM_INTERLACED, DeleteDC, ENUM_CURRENT_SETTINGS,
    ENUM_DISPLAY_SETTINGS_MODE, EnumDisplayDevicesW, EnumDisplayMonitors, EnumDisplaySettingsW,
    GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::Media::Audio::Endpoints::IAudioEndpointVolume;
use windows::Win32::Media::Audio::{IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::ColorSystem::{GetDeviceGammaRamp, SetDeviceGammaRamp};
use windows::core::{BOOL, HRESULT, PCWSTR};

/// Mode lines one listing shows; the rest is only counted.
const MODE_LIST_CAP: usize = 40;
/// Modes read from a display at most: a list that never ends must not go on.
const MODE_ENUM_CAP: u32 = 4096;
/// Physical monitors taken from one display at most.
const PHYSICAL_CAP: usize = 16;
/// Characters of a monitor's name that are shown.
const NAME_CAP: usize = 64;
/// Characters of a Windows error message that are shown.
const MESSAGE_CAP: usize = 160;

thread_local! {
    /// Whether COM is already initialised on this thread. It is done once
    /// per thread and never undone, so the flag saves every later call.
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// COM on this thread, multi-threaded — what the sound API is called on. A
/// thread that was made single-threaded somewhere else is left as it is: COM
/// is initialised there too, which is all that is needed.
fn com_init() -> Result<(), String> {
    if COM_READY.with(|ready| ready.get()) {
        return Ok(());
    }
    // SAFETY: no preconditions; the call only marks this thread.
    let started = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if started.is_ok() || started == RPC_E_CHANGED_MODE {
        COM_READY.with(|ready| ready.set(true));
        Ok(())
    } else {
        Err(format!(
            "COM could not be started on this thread: {}",
            system_message(&windows::core::Error::from_hresult(started))
        ))
    }
}

/// The Win32 error an HRESULT carries, when it carries one.
fn win32_code(code: HRESULT) -> Option<u32> {
    let raw = code.0 as u32;
    (raw & 0xFFFF_0000 == 0x8007_0000).then_some(raw & 0xFFFF)
}

/// An error in Windows' own words, on one line and cut.
fn system_message(err: &windows::core::Error) -> String {
    let code = err.code();
    let code = match win32_code(code) {
        Some(code) => format!("Windows error {code}"),
        None => format!("Windows error {:#010x}", code.0 as u32),
    };
    let text = super::plain_text(&err.message(), MESSAGE_CAP);
    if text.is_empty() {
        code
    } else {
        format!("{text} ({code})")
    }
}

// ---------------------------------------------------------------------------
// Volume
// ---------------------------------------------------------------------------

/// What to do with the volume of the default playback device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Volume {
    Get,
    Set,
    Mute,
    Unmute,
}

/// A level as it comes in: 0 to 100, whatever came above.
fn percent(level: u32) -> u32 {
    level.min(100)
}

/// A device's 0.0..1.0 level as 0 to 100.
fn scalar_percent(scalar: f32) -> u32 {
    (scalar * 100.0).round().clamp(0.0, 100.0) as u32
}

/// `action`'s outcome for the level and mute state the device reports after
/// it — so a device that did not follow says so itself.
fn describe_volume(action: Volume, percent: u32, muted: bool) -> String {
    match (action, muted) {
        (Volume::Get, true) => format!("volume {percent}%, muted"),
        (Volume::Get, false) => format!("volume {percent}%, not muted"),
        (Volume::Set, true) => format!("volume set to {percent}%, muted"),
        (Volume::Set, false) => format!("volume set to {percent}%, not muted"),
        (Volume::Mute, true) => format!("muted — volume {percent}%"),
        (Volume::Unmute, false) => format!("unmuted — volume {percent}%"),
        (Volume::Mute, false) => {
            format!("mute was asked for, but the device still says not muted (volume {percent}%)")
        }
        (Volume::Unmute, true) => {
            format!("unmute was asked for, but the device still says muted (volume {percent}%)")
        }
    }
}

/// The volume of the default playback device: read it, set it (`level` 0 to
/// 100), or mute / unmute. The outcome is what the device reports afterwards.
pub fn volume(action: Volume, level: Option<u32>) -> Result<String, String> {
    let set_to = match (action, level) {
        (Volume::Set, None) => {
            return Err("setting the volume needs a level from 0 to 100".to_owned());
        }
        (Volume::Set, Some(level)) => Some(percent(level)),
        _ => None,
    };
    let endpoint = endpoint_volume()?;
    let failed = |what: &'static str| {
        move |err: windows::core::Error| {
            format!("the volume could not be {what}: {}", system_message(&err))
        }
    };
    // SAFETY: `endpoint` is a live interface pointer. Each call only reads or
    // sets its master volume, and its result is checked.
    unsafe {
        if let Some(level) = set_to {
            endpoint
                .SetMasterVolumeLevelScalar(level as f32 / 100.0, std::ptr::null())
                .map_err(failed("set"))?;
        }
        match action {
            Volume::Mute => endpoint
                .SetMute(true, std::ptr::null())
                .map_err(failed("muted"))?,
            Volume::Unmute => endpoint
                .SetMute(false, std::ptr::null())
                .map_err(failed("unmuted"))?,
            Volume::Get | Volume::Set => {}
        }
        let scalar = endpoint
            .GetMasterVolumeLevelScalar()
            .map_err(failed("read"))?;
        let muted = endpoint.GetMute().map_err(failed("read"))?.as_bool();
        Ok(describe_volume(action, scalar_percent(scalar), muted))
    }
}

/// The volume control of the default device Windows plays sound on.
fn endpoint_volume() -> Result<IAudioEndpointVolume, String> {
    com_init()?;
    // SAFETY: COM is initialised on this thread (`com_init`); the enumerator
    // is an in-proc class that needs no outer object; every call is checked.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|err| {
                format!(
                    "the sound devices could not be listed: {}",
                    system_message(&err)
                )
            })?;
        let device = enumerator
            .GetDefaultAudioEndpoint(eRender, eConsole)
            .map_err(|err| {
                if win32_code(err.code()) == Some(ERROR_NOT_FOUND.0) {
                    "this machine has no playback device right now (no speakers or headphones \
                 connected)"
                        .to_owned()
                } else {
                    format!(
                        "the default playback device could not be opened: {}",
                        system_message(&err)
                    )
                }
            })?;
        device
            .Activate(CLSCTX_ALL, None)
            .map_err(|err| format!("its volume could not be opened: {}", system_message(&err)))
    }
}

// ---------------------------------------------------------------------------
// Brightness
// ---------------------------------------------------------------------------

/// One monitor's brightness control, on the monitor's own scale.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Control {
    name: String,
    min: u32,
    current: u32,
    max: u32,
}

impl Control {
    /// Where the current level sits on the monitor's own scale, 0 to 100.
    fn percent(&self) -> u32 {
        percent_of(self.current, self.min, self.max)
    }
}

/// A control with the handle that sets it.
struct BrightnessControl {
    control: Control,
    handle: HANDLE,
}

/// Where `percent` (0 to 100) sits on a monitor's own scale.
fn level_for(percent: u32, min: u32, max: u32) -> u32 {
    if max <= min {
        return min;
    }
    min + (max - min) * percent.min(100) / 100
}

/// Where `level` sits on a monitor's own scale, as 0 to 100.
fn percent_of(level: u32, min: u32, max: u32) -> u32 {
    if max <= min {
        return 0;
    }
    (level.saturating_sub(min) * 100 / (max - min)).min(100)
}

/// The brightness of every monitor that has a brightness control — DDC/CI,
/// which external monitors answer. Read it; or with `level` (0 to 100) set it
/// on each of them, on its own scale, and list what each was set to. A
/// built-in laptop panel takes no such command yet.
pub fn brightness(level: Option<u32>) -> Result<String, String> {
    if level.is_some_and(|percent| percent > 100) {
        return Err("brightness needs a level from 0 to 100".to_owned());
    }
    // The monitors stay open for as long as their handles are used.
    let (_monitors, controls, unsupported) = read_controls()?;
    let Some(percent) = level else {
        let rows: Vec<String> = controls
            .iter()
            .map(|entry| {
                let control = &entry.control;
                format!(
                    "{}: brightness {}% (level {} of {}..{})",
                    control.name,
                    control.percent(),
                    control.current,
                    control.min,
                    control.max
                )
            })
            .collect();
        return Ok(with_unsupported(&rows, &unsupported));
    };
    let mut rows = Vec::new();
    let mut refused = Vec::new();
    for entry in &controls {
        let (control, handle) = (&entry.control, entry.handle);
        let wanted = level_for(percent, control.min, control.max);
        // SAFETY: `handle` is that monitor's, and open while `_monitors`
        // lives. The call sends one brightness value and says whether the
        // monitor took it.
        if unsafe { SetMonitorBrightness(handle, wanted) } == 0 {
            refused.push(format!("{}: {}", control.name, last_error()));
            continue;
        }
        // Read back through the same handle, still open.
        let row = match read_brightness(handle) {
            Ok((_, now, _)) => format!(
                "{}: set to {wanted} of {}..{} ({percent}%) — it now reads {now}",
                control.name, control.min, control.max
            ),
            Err(reason) => format!(
                "{}: set to {wanted} of {}..{} ({percent}%), but the new value could not be \
                 read back: {reason}",
                control.name, control.min, control.max
            ),
        };
        rows.push(row);
    }
    if rows.is_empty() {
        return Err(format!(
            "no display took the brightness command: {}",
            refused.join("; ")
        ));
    }
    let mut outcome = rows.join("\n");
    if !refused.is_empty() {
        outcome.push_str("\ncould NOT be set: ");
        outcome.push_str(&refused.join("; "));
    }
    Ok(with_unsupported(&[outcome], &unsupported))
}

/// The rows, then how many other displays take no brightness command.
fn with_unsupported(rows: &[String], unsupported: &[String]) -> String {
    let mut lines = rows.to_vec();
    if !unsupported.is_empty() {
        lines.push(format!(
            "{} other display(s) take no brightness command",
            unsupported.len()
        ));
    }
    lines.join("\n")
}

/// What `GetMonitorBrightness` says: minimum, current and maximum.
fn read_brightness(handle: HANDLE) -> Result<(u32, u32, u32), String> {
    let mut minimum = 0u32;
    let mut current = 0u32;
    let mut maximum = 0u32;
    // SAFETY: `handle` is a physical monitor's, open while its guard lives;
    // the out-pointers are valid for the call.
    let taken = unsafe { GetMonitorBrightness(handle, &mut minimum, &mut current, &mut maximum) };
    if taken == 0 {
        return Err(last_error());
    }
    Ok((minimum, current, maximum))
}

/// Every monitor that reports a brightness range, and why each other display
/// reports none. `GetMonitorBrightness` talks to the monitor over its cable:
/// about a tenth of a second each, and over a second when it is refused.
fn read_controls() -> Result<(PhysicalMonitors, Vec<BrightnessControl>, Vec<String>), String> {
    let monitors = PhysicalMonitors::open()?;
    let mut controls = Vec::new();
    let mut unsupported = Vec::new();
    for (index, monitor) in monitors.0.iter().enumerate() {
        let (handle, description) = (
            monitor.hPhysicalMonitor,
            monitor.szPhysicalMonitorDescription,
        );
        match read_brightness(handle) {
            Ok((min, current, max)) => controls.push(BrightnessControl {
                control: Control {
                    name: monitor_name(&description, index),
                    min,
                    current,
                    max,
                },
                handle,
            }),
            Err(reason) => unsupported.push(reason),
        }
    }
    if controls.is_empty() {
        let reason = match unsupported.first() {
            Some(reason) => format!(" — the monitor answered: {reason}"),
            None => String::new(),
        };
        return Err(format!(
            "no display on this computer takes a brightness command (built-in laptop panels \
             are not supported yet){reason}"
        ));
    }
    Ok((monitors, controls, unsupported))
}

/// Why the call just made failed, in Windows' own words.
fn last_error() -> String {
    system_message(&windows::core::Error::from_thread())
}

/// A monitor's description as it is shown: one line, cut, never empty.
fn monitor_name(description: &[u16], index: usize) -> String {
    let name = super::plain_text(&from_wide(description), NAME_CAP);
    if name.is_empty() {
        format!("monitor {}", index + 1)
    } else {
        name
    }
}

/// The physical monitors behind every attached display, opened; each handle
/// is closed when this goes out of scope, however the scope ends.
struct PhysicalMonitors(Vec<PHYSICAL_MONITOR>);

impl PhysicalMonitors {
    /// A display without a DDC/CI side — a laptop panel, a virtual display —
    /// is passed over: it is no brightness control, which is no error.
    fn open() -> Result<Self, String> {
        let mut opened = Vec::new();
        for monitor in monitor_handles()? {
            // SAFETY: `monitor` is a live monitor handle from
            // EnumDisplayMonitors, which outlives both calls. The array has
            // exactly the count the first call asked for, and the second
            // fills it.
            unsafe {
                let mut count = 0u32;
                if GetNumberOfPhysicalMonitorsFromHMONITOR(monitor, &mut count).is_err()
                    || count == 0
                    || count as usize > PHYSICAL_CAP
                {
                    continue;
                }
                let mut physical = vec![PHYSICAL_MONITOR::default(); count as usize];
                if GetPhysicalMonitorsFromHMONITOR(monitor, &mut physical).is_ok() {
                    opened.extend(physical);
                }
            }
        }
        Ok(Self(opened))
    }
}

impl Drop for PhysicalMonitors {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        // SAFETY: every handle in the array is open until this closes it, and
        // the array is not used after.
        unsafe {
            let _ = DestroyPhysicalMonitors(&self.0);
        }
    }
}

// ---------------------------------------------------------------------------
// Display modes
// ---------------------------------------------------------------------------

/// One mode of the primary display, as the tool lists it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Mode {
    width: u32,
    height: u32,
    refresh: u32,
    current: bool,
}

impl Mode {
    fn same_mode(&self, other: &Mode) -> bool {
        (self.width, self.height, self.refresh) == (other.width, other.height, other.refresh)
    }
}

/// What to do with the primary display's mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ModeAction {
    /// List its modes.
    List,
    /// Switch to the first mode with that size and, when given, refresh rate.
    Set {
        width: u32,
        height: u32,
        refresh_hz: Option<u32>,
    },
}

/// The listing: what EnumDisplaySettingsW gave, one line per distinct mode,
/// largest resolution first and highest refresh first. Windows enumerates
/// smallest first and lists every mode about three times over, so the cap
/// then leaves out the legacy modes and not the display's own. The current
/// mode is marked, and is in the list even if the enumeration misses it.
fn order_modes(mut modes: Vec<Mode>, current: Mode) -> Vec<Mode> {
    for mode in &mut modes {
        mode.current = mode.same_mode(&current);
    }
    if !modes.iter().any(|mode| mode.current) {
        modes.push(current);
    }
    let area = |mode: &Mode| u64::from(mode.width) * u64::from(mode.height);
    modes.sort_by(|a, b| {
        area(b)
            .cmp(&area(a))
            .then(b.width.cmp(&a.width))
            .then(b.refresh.cmp(&a.refresh))
    });
    modes.dedup_by(|kept, duplicate| kept.same_mode(duplicate));
    modes
}

/// The listing's lines.
fn mode_text(modes: &[Mode]) -> String {
    let mut lines = vec![format!(
        "primary display: {} modes, largest resolution and highest refresh first",
        modes.len()
    )];
    lines.extend(modes.iter().take(MODE_LIST_CAP).map(|mode| {
        format!(
            "{}x{} @ {}{}",
            mode.width,
            mode.height,
            mode.refresh,
            if mode.current { "   (current)" } else { "" }
        )
    }));
    if modes.len() > MODE_LIST_CAP {
        lines.push(format!(
            "[... capped at {MODE_LIST_CAP} lines: {MODE_LIST_CAP} of {} modes shown — the \
             smallest resolutions are left out]",
            modes.len()
        ));
    }
    lines.join("\n")
}

/// The first of `modes` that runs at `refresh` Hz, or one off: Windows
/// reports 59.94 Hz as 59 or as 60.
fn at_rate<'a>(modes: &[&'a Mode], refresh: u32) -> Option<&'a Mode> {
    modes
        .iter()
        .copied()
        .find(|mode| mode.refresh == refresh)
        .or_else(|| {
            modes
                .iter()
                .copied()
                .find(|mode| mode.refresh.abs_diff(refresh) == 1)
        })
}

/// The mode of the listing that has the size asked for. With a rate given,
/// the one at that rate, or one off — and none when the size has neither.
/// Without a rate the display keeps the rate it runs at now, as far as the
/// listing allows: the mode at that rate, or one off; and when the size
/// asked for has no such mode, the listing's first, which is the highest.
/// So at the display's own size nothing changes, while a size that is made
/// only at other rates does change the rate — a display on 60 Hz that is
/// asked for a size coming only at 144 Hz goes to 144 Hz.
fn pick_mode(modes: &[Mode], width: u32, height: u32, refresh_hz: Option<u32>) -> Option<&Mode> {
    let sized: Vec<&Mode> = modes
        .iter()
        .filter(|mode| mode.width == width && mode.height == height)
        .collect();
    match refresh_hz {
        // A rate given must be met: there is no falling back to the highest.
        Some(refresh) => at_rate(&sized, refresh),
        // The listing holds the current mode, marked, even when the
        // enumeration missed it.
        None => modes
            .iter()
            .find(|mode| mode.current)
            .and_then(|current| at_rate(&sized, current.refresh))
            .or_else(|| sized.first().copied()),
    }
}

/// What Windows means by a display-mode result code.
fn change_meaning(code: DISP_CHANGE) -> &'static str {
    match code {
        DISP_CHANGE_SUCCESSFUL => "the change was accepted",
        DISP_CHANGE_RESTART => "the computer must be restarted for the graphics mode to work",
        DISP_CHANGE_FAILED => "the display driver failed the specified graphics mode",
        DISP_CHANGE_BADMODE => "the specified graphics mode is not supported (bad mode)",
        DISP_CHANGE_NOTUPDATED => "the settings could not be saved",
        DISP_CHANGE_BADFLAGS => "an invalid set of flags was passed in",
        DISP_CHANGE_BADPARAM => "an invalid parameter was passed in",
        DISP_CHANGE_BADDUALVIEW => "the change failed because the system is DualView capable",
        _ => "Windows returned a result code it does not document",
    }
}

/// A DEVMODEW as EnumDisplaySettingsW needs it given: zeroed, with its size.
fn devmode() -> DEVMODEW {
    DEVMODEW {
        dmSize: std::mem::size_of::<DEVMODEW>() as u16,
        ..DEVMODEW::default()
    }
}

/// Whether a DEVMODEW describes an interlaced mode.
fn interlaced(mode: &DEVMODEW) -> bool {
    // SAFETY: both fields of this union are a u32, so the read is sound
    // however the memory was written.
    let flags = unsafe { mode.Anonymous2.dmDisplayFlags };
    flags & DM_INTERLACED.0 != 0
}

/// The primary display's modes as Windows enumerates them (each with its
/// DEVMODEW), and the mode it is in now.
struct ModeList {
    modes: Vec<Mode>,
    devmodes: Vec<DEVMODEW>,
    current: Mode,
    current_devmode: DEVMODEW,
}

fn enumerated_modes(device: PCWSTR) -> Result<ModeList, String> {
    // SAFETY: `device` is the primary display's own name. Every DEVMODEW is
    // zeroed with its size set, as the call requires, and is only read.
    unsafe {
        let mut current_devmode = devmode();
        if !EnumDisplaySettingsW(device, ENUM_CURRENT_SETTINGS, &mut current_devmode).as_bool() {
            return Err("the primary display's current mode could not be read".to_owned());
        }
        let current = Mode {
            width: current_devmode.dmPelsWidth,
            height: current_devmode.dmPelsHeight,
            refresh: current_devmode.dmDisplayFrequency,
            current: true,
        };
        let mut modes = Vec::new();
        let mut devmodes = Vec::new();
        for index in 0..MODE_ENUM_CAP {
            let mut found = devmode();
            if !EnumDisplaySettingsW(device, ENUM_DISPLAY_SETTINGS_MODE(index), &mut found)
                .as_bool()
            {
                break;
            }
            modes.push(Mode {
                width: found.dmPelsWidth,
                height: found.dmPelsHeight,
                refresh: found.dmDisplayFrequency,
                current: false,
            });
            devmodes.push(found);
        }
        Ok(ModeList {
            modes,
            devmodes,
            current,
            current_devmode,
        })
    }
}

/// The mode as the outcomes name it: `2560x1440 @ 60 Hz`.
fn mode_label(mode: &Mode) -> String {
    format!("{}x{} @ {} Hz", mode.width, mode.height, mode.refresh)
}

/// What a switch to `target` comes to, the display being in `current`. The
/// text is the outcome to answer with.
#[derive(Debug, PartialEq, Eq)]
enum Switch {
    /// Nothing is applied: the display is already in that mode. Applying it
    /// again would only make the screen flicker, and makes Windows drop the
    /// gamma ramps — a warm tint goes with them.
    AlreadyThere(String),
    /// The mode is applied. The text names the mode the display leaves, so
    /// that it can be asked for again.
    Change(String),
}

/// The switch to `target` that the display, in `current`, needs.
fn plan_switch(current: &Mode, target: &Mode) -> Switch {
    let described = mode_label(target);
    if current.same_mode(target) {
        Switch::AlreadyThere(format!(
            "the primary display is already in {described} — nothing changed"
        ))
    } else {
        Switch::Change(format!(
            "display mode set to {described} (was {}) — not saved, so a reboot brings the old mode \
             back",
            mode_label(current)
        ))
    }
}

/// The primary display's modes, or a switch to one of them: tested first,
/// then applied for this session only — nothing is saved, so a reboot brings
/// the old mode back. A switch to the mode the display is already in is not
/// applied at all.
pub fn display_mode(action: ModeAction) -> Result<String, String> {
    let name = wide_z(&primary_display()?);
    let found = enumerated_modes(PCWSTR(name.as_ptr()))?;
    let modes = order_modes(found.modes, found.current);
    let ModeAction::Set {
        width,
        height,
        refresh_hz,
    } = action
    else {
        return Ok(mode_text(&modes));
    };
    let target = pick_mode(&modes, width, height, refresh_hz).ok_or_else(|| match refresh_hz {
        Some(refresh) => {
            format!("the primary display has no {width}x{height} mode at {refresh} Hz")
        }
        None => format!("the primary display has no {width}x{height} mode"),
    })?;
    let described = mode_label(target);
    let outcome = match plan_switch(&found.current, target) {
        // The mode the display is already in is not applied again: nothing
        // that follows runs for it.
        Switch::AlreadyThere(outcome) => return Ok(outcome),
        Switch::Change(outcome) => outcome,
    };
    let matches = |mode: &DEVMODEW| {
        (mode.dmPelsWidth, mode.dmPelsHeight, mode.dmDisplayFrequency)
            == (target.width, target.height, target.refresh)
    };
    // A progressive mode goes before an interlaced one with the same numbers.
    let chosen = found
        .devmodes
        .iter()
        .find(|mode| matches(mode) && !interlaced(mode))
        .or_else(|| found.devmodes.iter().find(|mode| matches(mode)))
        .unwrap_or(&found.current_devmode);
    let device = PCWSTR(name.as_ptr());
    // SAFETY: `device` is the primary display's own name and `chosen` is a
    // DEVMODEW Windows itself gave for it. No window is passed, and CDS_TEST
    // changes nothing.
    let tested = unsafe { ChangeDisplaySettingsExW(device, Some(chosen), None, CDS_TEST, None) };
    if tested != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "the display did not take {described}: {}",
            change_meaning(tested)
        ));
    }
    // SAFETY: as above. CDS_FULLSCREEN keeps the mode out of the registry, so
    // it lasts only until the next change or a reboot.
    let applied =
        unsafe { ChangeDisplaySettingsExW(device, Some(chosen), None, CDS_FULLSCREEN, None) };
    if applied != DISP_CHANGE_SUCCESSFUL {
        return Err(format!(
            "the display mode change failed although its test passed: {}",
            change_meaning(applied)
        ));
    }
    Ok(outcome)
}

/// The primary display as Windows names it (`\\.\DISPLAY1`).
fn primary_display() -> Result<String, String> {
    // SAFETY: each DISPLAY_DEVICEW is zeroed with its size set, as the call
    // requires; it is only read after.
    unsafe {
        for index in 0..16u32 {
            let mut device = DISPLAY_DEVICEW {
                cb: std::mem::size_of::<DISPLAY_DEVICEW>() as u32,
                ..DISPLAY_DEVICEW::default()
            };
            if !EnumDisplayDevicesW(None, index, &mut device, 0).as_bool() {
                break;
            }
            let flags = device.StateFlags;
            if flags.contains(DISPLAY_DEVICE_ATTACHED_TO_DESKTOP)
                && flags.contains(DISPLAY_DEVICE_PRIMARY_DEVICE)
                && !flags.contains(DISPLAY_DEVICE_MIRRORING_DRIVER)
            {
                return Ok(from_wide(&device.DeviceName));
            }
        }
    }
    Err("Windows reports no primary display".to_owned())
}

// ---------------------------------------------------------------------------
// Warm tint
// ---------------------------------------------------------------------------

/// One gamma-ramp table: the identity ramp (entry `i` is `i` of 255, as 0 to
/// 65535) taken down to `percent` — a straight line from black to `percent`
/// of full.
fn table(percent: u32) -> [u16; 256] {
    let mut entries = [0u16; 256];
    for (index, entry) in entries.iter_mut().enumerate() {
        *entry = ((index as u32 * 257) * percent / 100) as u16;
    }
    entries
}

/// The ramp a monitor takes: the red, green and blue tables one after the
/// other. Warm leaves red alone and takes green to 92% and blue to 78%; off
/// is the identity ramp, which is what a display gets back when no ramp of
/// its own was saved.
fn gamma_ramp(warm: bool) -> Vec<u16> {
    let (red, green, blue) = if warm { (100, 92, 78) } else { (100, 100, 100) };
    let mut ramp = Vec::with_capacity(3 * 256);
    ramp.extend(table(red));
    ramp.extend(table(green));
    ramp.extend(table(blue));
    ramp
}

/// What a display's ramp was before this app's tint was put on it.
#[derive(Debug, PartialEq, Eq)]
enum OriginalRamp {
    /// As the display gave it.
    Read(Vec<u16>),
    /// The display's own ramp is not known: the read failed, or gave the
    /// tint itself — what a display runs when a tint of this app was left on
    /// it. Saved, that would put the tint back on every time it is taken
    /// off.
    Unreadable,
}

/// `(display device, the ramp it had before the tint now on it)` — a
/// machine has a handful of displays, so a list is enough — kept from the
/// moment the tint is put on a display until it is taken off again.
static SAVED_RAMPS: Mutex<Vec<(String, OriginalRamp)>> = Mutex::new(Vec::new());

/// The ramp display `device` had before this app's tint, when it was saved.
fn saved_ramp<'a>(saved: &'a [(String, OriginalRamp)], device: &str) -> Option<&'a [u16]> {
    match saved
        .iter()
        .find(|(name, _)| name == device)
        .map(|(_, ramp)| ramp)
    {
        Some(OriginalRamp::Read(ramp)) => Some(ramp.as_slice()),
        Some(OriginalRamp::Unreadable) | None => None,
    }
}

/// Saves in `saved` the ramp `read` gives for display `device`: the first
/// time the tint is put on it since the last time it was taken off, and
/// never while the entry is there — a later read would give the tint itself.
/// A read that fails, or gives the tint itself (a tint of this app left on
/// the display by an earlier run of it), saves that fact instead: the
/// display's own ramp is not known, and the display is not asked again while
/// the tint may be on.
fn save_ramp(
    saved: &mut Vec<(String, OriginalRamp)>,
    device: &str,
    read: impl FnOnce() -> Option<Vec<u16>>,
) {
    if saved.iter().any(|(name, _)| name == device) {
        return;
    }
    let own = read().filter(|ramp| ramp.as_slice() != gamma_ramp(true).as_slice());
    let ramp = own.map_or(OriginalRamp::Unreadable, OriginalRamp::Read);
    saved.push((device.to_owned(), ramp));
}

/// The ramp to write to display `device` for a tint going on or off. On, the
/// display's own ramp is saved first — through `read` — because the tint
/// writes over it, and the tint is what goes on. Off, the saved ramp goes
/// back — a display calibrated by another tool keeps its calibration — or,
/// where nothing was saved, the identity ramp, which is what taking the tint
/// off has always written.
fn ramp_for(
    saved: &mut Vec<(String, OriginalRamp)>,
    device: &str,
    on: bool,
    read: impl FnOnce() -> Option<Vec<u16>>,
) -> Vec<u16> {
    if on {
        save_ramp(saved, device, read);
        gamma_ramp(true)
    } else {
        saved_ramp(saved, device).map_or_else(|| gamma_ramp(false), <[u16]>::to_vec)
    }
}

/// What is kept once display `device`'s ramp was written (`took`) or
/// refused. A tint taken off frees the display's entry, saved or not: the
/// ramp just put back is what the display runs now, and whatever is put
/// there from here on — a calibration program, a monitor's own utility,
/// Windows reloading a colour profile — is what the next tint has to save,
/// not this one. A tint put on, or a write the display did not take, leaves
/// the entry: the tint may still be on, and a later off must still be able
/// to put the display's ramp back.
fn after_write(saved: &mut Vec<(String, OriginalRamp)>, device: &str, on: bool, took: bool) {
    if on || !took {
        return;
    }
    // By position, so the list is not borrowed while it may shrink.
    if let Some(at) = saved.iter().position(|(name, _)| name == device) {
        saved.remove(at);
    }
}

/// Whether a ramp read from a display is one it can be showing: every table
/// must let full input through, or its colour shows as black. The buffer a
/// read fills starts at zero, and that saved and put back would black the
/// screen out.
fn shows_white(ramp: &[u16]) -> bool {
    ramp.len() == 3 * 256 && [255, 511, 767].iter().all(|&at| ramp[at] != 0)
}

/// The ramp a display's DC runs now: 3 × 256 entries. `None` when Windows
/// does not give it, or gives one no display can be showing.
fn read_ramp(dc: HDC) -> Option<Vec<u16>> {
    let mut ramp = vec![0u16; 3 * 256];
    // SAFETY: `dc` is a live DC made for that display, and `ramp` has the
    // 3 × 256 entries the call fills.
    let read = unsafe { GetDeviceGammaRamp(dc, ramp.as_mut_ptr().cast::<c_void>()) };
    (read.as_bool() && shows_white(&ramp)).then_some(ramp)
}

/// A warm tint on every monitor — a gamma-ramp tint, NOT Windows' Night
/// light, which has no supported interface. `false` puts back the ramps the
/// monitors had before the tint was put on — a display calibrated by another
/// tool keeps its calibration — or the normal ramps where those were not
/// read. A display's ramp is kept only while its tint is on: once the tint
/// is off, the next tint saves what the display runs then.
///
/// What this does NOT keep track of: a ramp Windows dropped in between,
/// while the entry still stands. Windows drops a ramp on a display mode
/// change, sleep or lock — the tint goes with it — and if another tool then
/// puts its own calibration on the display, a later `false` writes the saved
/// ramp over that. A second `true` finds the entry and does not read again.
/// Writing back unconditionally is what makes "off" work on a display whose
/// driver does not return exactly what was written, which could not be
/// ruled out by reading; the calibration case needs a calibration tool that
/// runs between two calls of this one (a final review note, 2026-12-20,
/// left as it is for that reason).
pub fn warmth(on: bool) -> Result<String, String> {
    let monitors = monitor_handles()?;
    let total = monitors.len();
    let mut tinted = 0usize;
    for monitor in monitors {
        let Some(name) = monitor_device(monitor) else {
            continue;
        };
        let device = wide_z(&name);
        // SAFETY: the DC is made for that monitor's own name, or comes back
        // null, which is checked before it is used. The ramp written has the
        // 3 × 256 entries the call reads, the ramp read goes into a buffer
        // of just that size, and the DC is deleted on every path.
        unsafe {
            let dc: HDC = CreateDCW(
                PCWSTR::null(),
                PCWSTR(device.as_ptr()),
                PCWSTR::null(),
                None,
            );
            if dc.is_invalid() {
                continue;
            }
            // One display's whole step, under one lock. What goes on it
            // starts, the first time the tint is put on, with the display's
            // own ramp: it is read before the tint writes over it, and
            // saved. It ends with what is kept now that the display has
            // taken the write or not.
            let took = {
                let mut saved = SAVED_RAMPS
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                let ramp = ramp_for(&mut saved, &name, on, || read_ramp(dc));
                let took = SetDeviceGammaRamp(dc, ramp.as_ptr().cast::<c_void>()).as_bool();
                after_write(&mut saved, &name, on, took);
                took
            };
            let _ = DeleteDC(dc);
            tinted += usize::from(took);
        }
    }
    if tinted == 0 {
        // Said as it was asked: a tint that could not be taken off was not
        // one that could not be "put on" (a final review note, 2026-12-20).
        return Err(format!(
            "the tint could not be {} any of the {total} monitor(s)",
            if on { "put on" } else { "taken off" }
        ));
    }
    let count = if tinted == total {
        format!("{tinted} monitor(s)")
    } else {
        format!("{tinted} of {total} monitor(s)")
    };
    Ok(if on {
        format!(
            "warm tint applied to {count} — a gamma tint, not Windows' Night light; Windows \
             drops it on a display mode change, sleep or lock"
        )
    } else {
        format!(
            "warm tint removed from {count} — the ramps each display had before the tint are back \
             (the normal ramp where that was not read)"
        )
    })
}

// ---------------------------------------------------------------------------
// Monitors and text
// ---------------------------------------------------------------------------

/// Every attached monitor's handle.
fn monitor_handles() -> Result<Vec<HMONITOR>, String> {
    unsafe extern "system" fn collect(
        monitor: HMONITOR,
        _dc: HDC,
        _bounds: *mut RECT,
        data: LPARAM,
    ) -> BOOL {
        // SAFETY: `data` is the pointer to the caller's Vec, which outlives
        // the whole enumeration.
        unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) }.push(monitor);
        BOOL(1)
    }
    let mut monitors: Vec<HMONITOR> = Vec::new();
    // SAFETY: no DC is passed, so every monitor is enumerated, and the
    // callback only pushes into the Vec behind `data`.
    let listed = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect),
            LPARAM(&mut monitors as *mut _ as isize),
        )
    };
    if !listed.as_bool() {
        return Err("the monitors could not be listed".to_owned());
    }
    if monitors.is_empty() {
        return Err("Windows reports no monitor".to_owned());
    }
    Ok(monitors)
}

/// A monitor's device name, the name its DC is made with.
fn monitor_device(monitor: HMONITOR) -> Option<String> {
    let mut info = MONITORINFOEXW {
        monitorInfo: MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFOEXW>() as u32,
            ..Default::default()
        },
        szDevice: [0; 32],
    };
    // SAFETY: `monitor` is a live handle from EnumDisplayMonitors and `info`
    // is a zeroed MONITORINFOEXW with its size set, as the call requires.
    let read = unsafe { GetMonitorInfoW(monitor, &mut info.monitorInfo) };
    (read.as_bool() && info.szDevice[0] != 0).then(|| from_wide(&info.szDevice))
}

/// `text` as a NUL-terminated UTF-16 string.
fn wide_z(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A NUL-terminated UTF-16 field as text.
fn from_wide(field: &[u16]) -> String {
    let end = field
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(field.len());
    String::from_utf16_lossy(&field[..end])
}

/// A read that cannot be made on this machine must still say why, in words —
/// never a bare code or an empty line.
#[cfg(test)]
pub(super) fn assert_honest(result: &Result<String, String>) {
    if let Err(err) = result {
        assert!(
            err.len() >= 20 && !err.trim_start().starts_with("0x"),
            "a vague failure: {err}"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(width: u32, height: u32, refresh: u32) -> Mode {
        Mode {
            width,
            height,
            refresh,
            current: false,
        }
    }

    fn shown(outcome: &Result<String, String>) -> String {
        outcome.clone().unwrap_or_default()
    }

    #[test]
    fn a_volume_level_is_kept_to_0_to_100() {
        assert_eq!(
            (
                percent(0),
                percent(57),
                percent(100),
                percent(101),
                percent(u32::MAX)
            ),
            (0, 57, 100, 100, 100)
        );
        assert_eq!(
            (
                scalar_percent(0.0),
                scalar_percent(0.42),
                scalar_percent(1.0),
                scalar_percent(1.4),
                scalar_percent(-0.2)
            ),
            (0, 42, 100, 100, 0)
        );
        // The endpoint answers 5% as 0.049999995.
        assert_eq!(scalar_percent(0.049_999_995), 5);
    }

    #[test]
    fn the_volume_outcome_is_what_the_device_reports() {
        assert_eq!(
            describe_volume(Volume::Get, 42, false),
            "volume 42%, not muted"
        );
        assert_eq!(describe_volume(Volume::Get, 42, true), "volume 42%, muted");
        assert_eq!(
            describe_volume(Volume::Set, 0, true),
            "volume set to 0%, muted"
        );
        assert_eq!(
            describe_volume(Volume::Mute, 42, true),
            "muted — volume 42%"
        );
        assert_eq!(
            describe_volume(Volume::Unmute, 42, false),
            "unmuted — volume 42%"
        );
        assert!(describe_volume(Volume::Mute, 42, false).contains("still says not muted"));
        assert!(describe_volume(Volume::Unmute, 42, true).contains("still says muted"));
    }

    #[test]
    fn a_set_without_a_level_or_out_of_range_is_refused_before_anything_is_touched() {
        assert_eq!(
            volume(Volume::Set, None).unwrap_err(),
            "setting the volume needs a level from 0 to 100"
        );
        assert_eq!(
            brightness(Some(101)).unwrap_err(),
            "brightness needs a level from 0 to 100"
        );
    }

    #[test]
    fn brightness_percent_maps_onto_each_monitors_own_scale() {
        assert_eq!(
            (
                level_for(50, 0, 100),
                level_for(0, 0, 100),
                level_for(100, 0, 100)
            ),
            (50, 0, 100)
        );
        assert_eq!(
            (
                level_for(50, 10, 20),
                level_for(0, 10, 20),
                level_for(100, 10, 20)
            ),
            (15, 10, 20)
        );
        assert_eq!(
            (
                percent_of(15, 10, 20),
                percent_of(10, 10, 20),
                percent_of(20, 10, 20)
            ),
            (50, 0, 100)
        );
        // Out of the scale stays inside 0 to 100.
        assert_eq!(percent_of(25, 10, 20), 100);
        // A scale that is no scale divides by nothing.
        assert_eq!((level_for(70, 30, 30), percent_of(99, 30, 30)), (30, 0));
    }

    #[test]
    fn the_unsupported_count_is_shown_only_when_a_display_has_no_control() {
        assert_eq!(with_unsupported(&["a".to_owned()], &[]), "a");
        assert_eq!(
            with_unsupported(&["a".to_owned()], &["x".to_owned(), "y".to_owned()]),
            "a\n2 other display(s) take no brightness command"
        );
    }

    #[test]
    fn modes_are_deduplicated_largest_first_with_the_current_one_marked() {
        // What this machine enumerates: smallest first, every mode about
        // three times over, the mode in use at the very end.
        let raw = vec![
            mode(640, 480, 59),
            mode(640, 480, 100),
            mode(640, 480, 100),
            mode(1280, 720, 60),
            mode(1920, 1080, 60),
            mode(1920, 1080, 59),
            mode(1920, 1080, 60),
            mode(3440, 1440, 100),
            mode(3440, 1440, 60),
            mode(2560, 1440, 60),
        ];
        let current = Mode {
            width: 3440,
            height: 1440,
            refresh: 60,
            current: true,
        };
        let ordered = order_modes(raw, current);
        let listed: Vec<_> = ordered
            .iter()
            .map(|mode| (mode.width, mode.height, mode.refresh, mode.current))
            .collect();
        assert_eq!(
            listed,
            vec![
                (3440, 1440, 100, false),
                (3440, 1440, 60, true),
                (2560, 1440, 60, false),
                (1920, 1080, 60, false),
                (1920, 1080, 59, false),
                (1280, 720, 60, false),
                (640, 480, 100, false),
                (640, 480, 59, false),
            ]
        );
    }

    #[test]
    fn a_current_mode_the_enumeration_misses_is_still_listed() {
        let current = Mode {
            width: 1920,
            height: 1080,
            refresh: 144,
            current: true,
        };
        let ordered = order_modes(vec![mode(1920, 1080, 60)], current);
        assert_eq!(
            ordered,
            vec![
                Mode {
                    width: 1920,
                    height: 1080,
                    refresh: 144,
                    current: true
                },
                mode(1920, 1080, 60),
            ]
        );
    }

    #[test]
    fn the_listing_is_capped_and_says_what_is_left_out() {
        let many: Vec<Mode> = (1..=60u32).map(|width| mode(width, 1, 60)).collect();
        let current = Mode {
            width: 1,
            height: 1,
            refresh: 60,
            current: true,
        };
        let text = mode_text(&order_modes(many, current));
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 1 + MODE_LIST_CAP + 1);
        assert!(lines[1].starts_with("60x1 @ 60"), "{}", lines[1]);
        assert_eq!(lines[MODE_LIST_CAP], "21x1 @ 60");
        assert!(text.ends_with(
            "[... capped at 40 lines: 40 of 60 modes shown — the smallest resolutions are left \
             out]"
        ));
        let few = mode_text(&order_modes(vec![mode(640, 480, 60)], current));
        assert_eq!(few.lines().count(), 3);
        assert!(!few.contains("capped"));
    }

    #[test]
    fn a_refresh_rate_given_is_met_whatever_the_display_runs_at_and_may_be_one_off() {
        let modes = order_modes(
            vec![
                mode(1920, 1080, 60),
                mode(1920, 1080, 59),
                mode(1920, 1080, 144),
                mode(1280, 720, 60),
            ],
            mode(1280, 720, 60),
        );
        let picked = |width, height, refresh| {
            pick_mode(&modes, width, height, refresh)
                .map(|mode| (mode.width, mode.height, mode.refresh))
        };
        // A rate given wins over the rate the display keeps to on its own
        // (the next test): it is the one way a switch changes the rate.
        assert_eq!(picked(1920, 1080, Some(144)), Some((1920, 1080, 144)));
        assert_eq!(picked(1920, 1080, Some(60)), Some((1920, 1080, 60)));
        assert_eq!(picked(1920, 1080, Some(59)), Some((1920, 1080, 59)));
        // A rate may be one off: Windows reports 59.94 Hz as 59 or as 60.
        assert_eq!(picked(1920, 1080, Some(145)), Some((1920, 1080, 144)));
        // A rate the size does not have is none: not the nearest one.
        assert_eq!(picked(1920, 1080, Some(120)), None);
        assert_eq!(picked(1024, 768, Some(60)), None);
    }

    #[test]
    fn without_a_rate_the_display_keeps_the_rate_it_runs_at() {
        // A display on 1280x720 at 60 Hz, whose larger size comes at 144 too.
        let modes = order_modes(
            vec![
                mode(1920, 1080, 60),
                mode(1920, 1080, 59),
                mode(1920, 1080, 144),
                mode(1280, 720, 60),
            ],
            mode(1280, 720, 60),
        );
        let rate = |width, height| pick_mode(&modes, width, height, None).map(|mode| mode.refresh);
        // Another size keeps the 60 Hz the display runs at now. This used to
        // be the listing's first, the highest — so a person on 60 Hz who
        // changed the resolution landed on 144 Hz.
        assert_eq!(rate(1920, 1080), Some(60));
        // The display's own size: the mode it is in, not the 144 it could.
        assert_eq!(rate(1280, 720), Some(60));
        assert_eq!(rate(1024, 768), None);
        // On 59, a size made at 144 and at 60: one off counts, as it does
        // for a rate given.
        let on_59 = order_modes(
            vec![
                mode(1920, 1080, 144),
                mode(1920, 1080, 60),
                mode(1280, 720, 59),
            ],
            mode(1280, 720, 59),
        );
        assert_eq!(
            pick_mode(&on_59, 1920, 1080, None).map(|mode| mode.refresh),
            Some(60)
        );
        // Its own size with 59 and 60 both listed, on 59: that very mode,
        // and not the 60 next to it.
        let both = order_modes(
            vec![mode(1920, 1080, 60), mode(1920, 1080, 59)],
            mode(1920, 1080, 59),
        );
        assert_eq!(
            pick_mode(&both, 1920, 1080, None).map(|mode| mode.refresh),
            Some(59)
        );
        // A size made only at other rates: the highest, as there is nothing
        // at the rate it runs at now.
        let fast_only = order_modes(
            vec![
                mode(1920, 1080, 144),
                mode(1920, 1080, 24),
                mode(1280, 720, 60),
            ],
            mode(1280, 720, 60),
        );
        assert_eq!(
            pick_mode(&fast_only, 1920, 1080, None).map(|mode| mode.refresh),
            Some(144)
        );
    }

    #[test]
    fn every_display_mode_result_code_says_what_it_means() {
        assert_eq!(
            change_meaning(DISP_CHANGE_SUCCESSFUL),
            "the change was accepted"
        );
        assert_eq!(
            change_meaning(DISP_CHANGE_BADMODE),
            "the specified graphics mode is not supported (bad mode)"
        );
        assert!(change_meaning(DISP_CHANGE_RESTART).contains("restarted"));
        assert!(change_meaning(DISP_CHANGE_FAILED).contains("failed"));
        assert_eq!(
            change_meaning(DISP_CHANGE(7)),
            "Windows returned a result code it does not document"
        );
    }

    #[test]
    fn the_mode_the_display_is_in_is_not_applied_again_and_a_change_names_what_it_leaves() {
        let current = Mode {
            width: 2560,
            height: 1440,
            refresh: 60,
            current: true,
        };
        // Asked for the mode it is in — here by the listing's own entry —
        // nothing is applied: applying it would only make the screen flicker.
        assert_eq!(
            plan_switch(&current, &mode(2560, 1440, 60)),
            Switch::AlreadyThere(
                "the primary display is already in 2560x1440 @ 60 Hz — nothing changed".to_owned()
            )
        );
        // Another size, or another rate at the same one (one off is another
        // mode, as far as Windows is told): applied, and the outcome names
        // the mode the display leaves, so that it can be asked for again.
        for (target, described) in [
            (mode(1920, 1080, 144), "1920x1080 @ 144 Hz"),
            (mode(2560, 1440, 144), "2560x1440 @ 144 Hz"),
            (mode(2560, 1440, 59), "2560x1440 @ 59 Hz"),
        ] {
            assert_eq!(
                plan_switch(&current, &target),
                Switch::Change(format!(
                    "display mode set to {described} (was 2560x1440 @ 60 Hz) — not saved, so a \
                     reboot brings the old mode back"
                ))
            );
        }
    }

    #[test]
    fn the_normal_ramp_is_the_identity_and_the_warm_one_takes_green_and_blue_down() {
        let off = gamma_ramp(false);
        assert_eq!(off.len(), 3 * 256);
        for entry in &off[..] {
            // Every channel of the normal ramp is the identity: i * 257.
            assert_eq!(u32::from(*entry) % 257, 0, "entry {entry}");
        }
        assert_eq!((off[0], off[255], off[256], off[767]), (0, 65535, 0, 65535));
        let on = gamma_ramp(true);
        assert_eq!(&on[..256], &off[..256], "red stays as it is");
        assert_eq!((on[255], on[511], on[767]), (65535, 60292, 51117));
        assert_eq!((on[256], on[512]), (0, 0));
        for index in 0..256u32 {
            assert_eq!(u32::from(on[256 + index as usize]), index * 257 * 92 / 100);
            assert_eq!(u32::from(on[512 + index as usize]), index * 257 * 78 / 100);
        }
    }

    /// A ramp another tool may have calibrated a display with.
    fn calibrated() -> Vec<u16> {
        gamma_ramp(false).iter().map(|entry| entry / 2).collect()
    }

    /// A read that must not be made.
    fn no_read() -> Option<Vec<u16>> {
        unreachable!("nothing is read to take a tint off")
    }

    #[test]
    fn taking_the_tint_off_puts_the_saved_ramp_back_and_the_identity_ramp_when_none_is_saved() {
        assert_ne!(calibrated(), gamma_ramp(false));
        // Nothing saved — the tint was never put on in this run — and it
        // does not matter how often it is taken off: the identity ramp, as it
        // always was.
        let mut saved = Vec::new();
        for _ in 0..2 {
            assert_eq!(
                ramp_for(&mut saved, "display 1", false, no_read),
                gamma_ramp(false)
            );
        }
        // The tint goes on a display calibrated by another tool.
        assert_eq!(
            ramp_for(&mut saved, "display 1", true, || Some(calibrated())),
            gamma_ramp(true)
        );
        // Off: its own ramp again and not the identity one — and again.
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
    }

    #[test]
    fn nothing_is_saved_twice_so_a_second_tint_does_not_keep_the_tinted_ramp() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || Some(calibrated()));
        // Windows drops the ramp on a mode change, so the tint is asked for
        // again. The display's ramp is not read a second time: by now it
        // could be the tint itself.
        let reads = Cell::new(0);
        let second = ramp_for(&mut saved, "display 1", true, || {
            reads.set(reads.get() + 1);
            Some(gamma_ramp(true))
        });
        assert_eq!((second, reads.get()), (gamma_ramp(true), 0));
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
    }

    #[test]
    fn a_ramp_that_cannot_be_read_is_not_saved_and_is_not_read_off_a_tinted_display() {
        let mut saved = Vec::new();
        assert_eq!(
            ramp_for(&mut saved, "display 1", true, || None),
            gamma_ramp(true)
        );
        assert_eq!(
            saved,
            vec![("display 1".to_owned(), OriginalRamp::Unreadable)]
        );
        // The tint is on. Asked for again, the display is not read: that
        // would save the tint as the display's own, and taking the tint off
        // would put it back for good.
        let reads = Cell::new(0);
        ramp_for(&mut saved, "display 1", true, || {
            reads.set(reads.get() + 1);
            Some(gamma_ramp(true))
        });
        assert_eq!(reads.get(), 0);
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            gamma_ramp(false)
        );
    }

    #[test]
    fn each_display_keeps_its_own_ramp() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || Some(calibrated()));
        ramp_for(&mut saved, "display 2", true, || Some(gamma_ramp(false)));
        // One display's calibration does not go on the other.
        assert_eq!(
            ramp_for(&mut saved, "display 2", false, no_read),
            gamma_ramp(false)
        );
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
    }

    #[test]
    fn a_tint_taken_off_frees_the_entry_so_the_next_tint_saves_what_the_display_runs_then() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || Some(calibrated()));
        // Taken off, and the display took it: the entry goes with the tint.
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
        after_write(&mut saved, "display 1", false, true);
        assert_eq!(saved, vec![]);
        // Another tool calibrates the display anew in between. The next tint
        // reads again — the tint is off, so that is safe — and saves what is
        // there now, not the ramp from before.
        let reads = Cell::new(0);
        ramp_for(&mut saved, "display 1", true, || {
            reads.set(reads.get() + 1);
            Some(gamma_ramp(false))
        });
        assert_eq!(reads.get(), 1);
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            gamma_ramp(false)
        );
    }

    #[test]
    fn a_tint_put_on_keeps_the_entry_and_so_does_an_off_the_display_did_not_take() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || Some(calibrated()));
        let entry = vec![("display 1".to_owned(), OriginalRamp::Read(calibrated()))];
        // A tint put on, taken or not.
        after_write(&mut saved, "display 1", true, true);
        after_write(&mut saved, "display 1", true, false);
        assert_eq!(saved, entry);
        // Taken off, but the display did not take it: the tint may still be
        // on, so the entry stays.
        after_write(&mut saved, "display 1", false, false);
        assert_eq!(saved, entry);
        // A later off still puts the display's ramp back...
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
        // ...and a tint asked for in between does not read a tinted display.
        let reads = Cell::new(0);
        ramp_for(&mut saved, "display 1", true, || {
            reads.set(reads.get() + 1);
            Some(gamma_ramp(true))
        });
        assert_eq!(reads.get(), 0);
    }

    #[test]
    fn a_tint_taken_off_an_unread_display_frees_that_entry_too() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || None);
        // Off wrote the normal ramp, and the display took it.
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            gamma_ramp(false)
        );
        after_write(&mut saved, "display 1", false, true);
        assert_eq!(saved, vec![]);
        // The tint is off now, so the display can be asked again.
        let reads = Cell::new(0);
        ramp_for(&mut saved, "display 1", true, || {
            reads.set(reads.get() + 1);
            Some(calibrated())
        });
        assert_eq!(reads.get(), 1);
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            calibrated()
        );
    }

    #[test]
    fn only_the_display_that_took_the_tint_off_forgets_its_entry() {
        let mut saved = Vec::new();
        ramp_for(&mut saved, "display 1", true, || Some(calibrated()));
        ramp_for(&mut saved, "display 2", true, || Some(gamma_ramp(false)));
        after_write(&mut saved, "display 1", false, true);
        after_write(&mut saved, "display 2", false, false);
        assert_eq!(
            saved,
            vec![(
                "display 2".to_owned(),
                OriginalRamp::Read(gamma_ramp(false))
            )]
        );
    }

    #[test]
    fn the_tint_itself_is_not_saved_as_the_displays_own_ramp() {
        // A tint of this app that is still on from an earlier run of it —
        // Windows keeps a ramp until a display mode change, sleep or lock. A
        // tint asked for again reads that, and it is not the display's own
        // ramp: saved, taking the tint off would put it back on.
        let mut saved = Vec::new();
        assert_eq!(
            ramp_for(&mut saved, "display 1", true, || Some(gamma_ramp(true))),
            gamma_ramp(true)
        );
        assert_eq!(
            saved,
            vec![("display 1".to_owned(), OriginalRamp::Unreadable)]
        );
        assert_eq!(
            ramp_for(&mut saved, "display 1", false, no_read),
            gamma_ramp(false)
        );
    }

    #[test]
    fn a_ramp_that_shows_no_white_is_not_one_a_display_runs() {
        assert!(shows_white(&gamma_ramp(false)));
        assert!(shows_white(&gamma_ramp(true)));
        // What a read that fills nothing leaves behind.
        assert!(!shows_white(&[0u16; 3 * 256]));
        // One table ending at zero: that colour shows as black at full input.
        let mut no_blue = gamma_ramp(false);
        no_blue[767] = 0;
        assert!(!shows_white(&no_blue));
        assert!(!shows_white(&[1u16; 256]));
    }

    #[test]
    fn a_win32_error_is_shown_in_windows_own_words_with_its_number() {
        assert_eq!(win32_code(HRESULT(0x8007_0005u32 as i32)), Some(5));
        assert_eq!(win32_code(HRESULT(0xC026_2584u32 as i32)), None);
        // A success code carries no error.
        assert_eq!(win32_code(HRESULT(0)), None);
        let denied = windows::core::Error::from_hresult(HRESULT(0x8007_0005u32 as i32));
        let text = system_message(&denied);
        // Windows says it in the machine's own language; the number is fixed.
        assert!(text.ends_with("(Windows error 5)"), "{text}");
        assert!(text.chars().count() <= MESSAGE_CAP + 32, "{text}");
        let raw = windows::core::Error::from_hresult(HRESULT(0xC026_2584u32 as i32));
        assert!(system_message(&raw).contains("0xc0262584"));
    }

    // live: reads the default playback device's volume. Changes nothing.
    #[test]
    #[ignore]
    fn volume_get_reads_the_device_or_says_why_not() {
        let outcome = volume(Volume::Get, None);
        eprintln!("volume get: {}", shown(&outcome));
        assert_honest(&outcome);
    }

    // live: asks every monitor its brightness over DDC/CI. Reads only.
    #[test]
    #[ignore]
    fn brightness_reads_this_machines_monitors_or_says_why_not() {
        let outcome = brightness(None);
        eprintln!("brightness read: {}", shown(&outcome));
        assert_honest(&outcome);
    }

    // live: the one write to the person's monitor. Each monitor is set to the
    // level the function maps its own current percentage to, and only when
    // that is the very level it is at — so nothing visible changes.
    #[test]
    #[ignore]
    fn brightness_write_puts_the_current_value_back() {
        let (_open, before, _) = read_controls().expect("a monitor with a brightness control");
        let levels = |list: &[BrightnessControl]| {
            list.iter()
                .map(|entry| {
                    (
                        entry.control.name.clone(),
                        entry.control.min,
                        entry.control.current,
                        entry.control.max,
                    )
                })
                .collect::<Vec<_>>()
        };
        let percents: Vec<u32> = before.iter().map(|entry| entry.control.percent()).collect();
        let stays = percents.iter().all(|percent| *percent == percents[0])
            && before.iter().all(|entry| {
                let control = &entry.control;
                level_for(control.percent(), control.min, control.max) == control.current
            });
        if !stays {
            eprintln!("not run: one level cannot keep every monitor where it is");
            return;
        }
        let outcome =
            brightness(Some(percents[0])).expect("the monitors take their own value back");
        eprintln!("brightness write: {outcome}");
        let (_open, after, _) = read_controls().expect("the monitors still answer");
        assert_eq!(
            levels(&after),
            levels(&before),
            "the brightness is where it was"
        );
    }

    // live: lists the primary display's modes. Changes nothing.
    #[test]
    #[ignore]
    fn display_mode_lists_the_primary_displays_modes() {
        let outcome = display_mode(ModeAction::List);
        eprintln!("display modes: {}", shown(&outcome));
        assert_honest(&outcome);
        if let Ok(text) = &outcome {
            assert!(text.lines().count() <= 1 + MODE_LIST_CAP + 1);
            assert!(text.contains("(current)"));
        }
    }
}
