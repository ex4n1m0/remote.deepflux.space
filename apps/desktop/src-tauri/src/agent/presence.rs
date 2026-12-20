//! Is someone at this PC (the system tools): is the session locked, how long
//! ago was the last keyboard or mouse input, is a screen saver running.
//!
//! Reviewed unsafe, the `agent/winctl.rs` precedent: every call is checked,
//! and what Windows gives back is freed on every path.

use std::ffi::c_void;

use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTS_SESSIONSTATE_LOCK, WTS_SESSIONSTATE_UNLOCK, WTSFreeMemory,
    WTSINFOEXW, WTSQuerySessionInformationW, WTSSessionInfoEx,
};
use windows::Win32::System::SystemInformation::GetTickCount;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO};
use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETSCREENSAVERRUNNING, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::PWSTR;

/// Whether someone is at this PC.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub struct Session {
    /// Windows says the session is locked.
    pub locked: bool,
    /// Milliseconds since the last keyboard or mouse input of this session.
    /// The assistant's own clicks and keystrokes count as input too.
    pub idle_ms: u64,
    /// Whether a screen saver is running; `None` when Windows did not say.
    pub screensaver: Option<bool>,
    /// Windows could not say whether the session is locked. `locked` is then
    /// `false` because it is unknown, not because someone unlocked it.
    pub uncertain: bool,
}

/// This session, as Windows sees it right now. Reading it is all the call
/// does: it makes no input of its own.
pub fn session() -> Result<Session, String> {
    let idle_ms = idle_ms()?;
    let (locked, lock_unknown) = locked();
    Ok(Session {
        locked,
        idle_ms,
        // An unknown is an unknown: it never reads as "no screen saver".
        screensaver: screensaver_running().ok(),
        uncertain: lock_unknown,
    })
}

/// Milliseconds since the last keyboard or mouse input of this session.
fn idle_ms() -> Result<u64, String> {
    let mut info = LASTINPUTINFO {
        cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
        dwTime: 0,
    };
    // SAFETY: `info` is a zeroed LASTINPUTINFO with its size set, as the
    // call requires.
    if !unsafe { GetLastInputInfo(&mut info) }.as_bool() {
        return Err("Windows would not say when the last keyboard or mouse input was".to_owned());
    }
    // SAFETY: GetTickCount has no preconditions. It is the same 32-bit tick
    // count the input time is in, so the subtraction is right across a wrap.
    let now = unsafe { GetTickCount() };
    Ok(u64::from(now.wrapping_sub(info.dwTime)))
}

/// The lock state, and whether Windows did not say. Not knowing is said out
/// loud here, and comes back as `uncertain` — never as "unlocked".
fn locked() -> (bool, bool) {
    let why_not = match session_flags() {
        Err(reason) => reason,
        Ok(flags) => match lock_state(flags) {
            Some(locked) => return (locked, false),
            None => format!("Windows gave session flags {flags}, which say neither"),
        },
    };
    eprintln!("[agent] the lock state is not known: {why_not}");
    (false, true)
}

/// The lock state of this process's own session, in the flags of
/// `WTSQuerySessionInformationW`.
fn session_flags() -> Result<i32, String> {
    let mut session_id = 0u32;
    // SAFETY: the out-pointer is valid; the call only says which session
    // this process belongs to.
    unsafe { ProcessIdToSessionId(std::process::id(), &mut session_id) }
        .map_err(|_| "Windows would not say which session this app runs in".to_owned())?;
    let mut buffer: PWSTR = PWSTR::null();
    let mut bytes = 0u32;
    // SAFETY: the current server is asked about this process's own session;
    // the two out-pointers are valid. The buffer is Windows' own and is
    // given back below.
    unsafe {
        WTSQuerySessionInformationW(None, session_id, WTSSessionInfoEx, &mut buffer, &mut bytes)
    }
    .map_err(|_| "Windows would not say whether the session is locked".to_owned())?;
    // SAFETY: `buffer` is read only when it holds at least a whole
    // WTSINFOEXW, and is freed on every path.
    let flags = unsafe {
        let whole = !buffer.is_null() && bytes as usize >= std::mem::size_of::<WTSINFOEXW>();
        let info = buffer.0 as *const WTSINFOEXW;
        let flags = if whole && (*info).Level == 1 {
            Some((*info).Data.WTSInfoExLevel1.SessionFlags)
        } else {
            None
        };
        if !buffer.is_null() {
            WTSFreeMemory(buffer.0.cast());
        }
        flags
    };
    flags.ok_or_else(|| "Windows gave no lock state for this session".to_owned())
}

/// The lock state in the session flags. Windows 8 and later, as the SDK's
/// wtsapi32.h and Microsoft's page for WTSINFOEX_LEVEL1_W give them: 0 is
/// locked, 1 unlocked, anything else (the unknown flag is -1) is no answer.
/// Windows 7 had the two the other way round.
fn lock_state(flags: i32) -> Option<bool> {
    match flags as u32 {
        WTS_SESSIONSTATE_LOCK => Some(true),
        WTS_SESSIONSTATE_UNLOCK => Some(false),
        _ => None,
    }
}

/// Whether a screen saver is running.
fn screensaver_running() -> Result<bool, String> {
    let mut running = 0i32;
    // SAFETY: SPI_GETSCREENSAVERRUNNING only writes a BOOL through the valid
    // out-pointer; a get ignores the update flags.
    unsafe {
        SystemParametersInfoW(
            SPI_GETSCREENSAVERRUNNING,
            0,
            Some(&mut running as *mut i32 as *mut c_void),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    }
    .map_err(|_| "Windows would not say whether a screen saver is running".to_owned())?;
    Ok(running != 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::RemoteDesktop::WTS_SESSIONSTATE_UNKNOWN;

    #[test]
    fn the_session_flags_say_locked_unlocked_or_nothing() {
        assert_eq!(lock_state(WTS_SESSIONSTATE_LOCK as i32), Some(true));
        assert_eq!(lock_state(WTS_SESSIONSTATE_UNLOCK as i32), Some(false));
        // The unknown flag and anything not defined are no answer — never
        // a silent "unlocked".
        assert_eq!(lock_state(WTS_SESSIONSTATE_UNKNOWN as i32), None);
        assert_eq!(lock_state(2), None);
        assert_eq!(lock_state(0x7fff_ffff), None);
    }

    #[test]
    fn the_session_serialises_under_its_field_names() {
        let state = Session {
            locked: true,
            idle_ms: 1500,
            screensaver: Some(true),
            uncertain: false,
        };
        assert_eq!(
            serde_json::to_value(state).unwrap(),
            serde_json::json!({
                "locked": true,
                "idle_ms": 1500,
                "screensaver": true,
                "uncertain": false,
            })
        );
    }

    // live: reads this session twice, 1.2 s apart. It makes no input itself.
    #[test]
    #[ignore]
    fn session_is_sane_twice_over_and_serialises() {
        let first = session().expect("Windows answers for this session");
        std::thread::sleep(std::time::Duration::from_millis(1200));
        let second = session().expect("Windows answers for this session");
        eprintln!(
            "first: locked={} idle_ms={} screensaver={:?} uncertain={}",
            first.locked, first.idle_ms, first.screensaver, first.uncertain
        );
        eprintln!(
            "second: locked={} idle_ms={} screensaver={:?} uncertain={}",
            second.locked, second.idle_ms, second.screensaver, second.uncertain
        );

        // SAFETY: GetTickCount has no preconditions.
        let uptime_ms = u64::from(unsafe { GetTickCount() });
        for state in [first, second] {
            assert!(
                state.idle_ms <= uptime_ms,
                "idle for {} ms is longer than the uptime of {uptime_ms} ms",
                state.idle_ms
            );
        }
        // Nobody touched the keyboard or mouse in between: the idle time grew
        // by about the wait. If someone did, the second read is simply lower.
        if second.idle_ms >= first.idle_ms {
            let grew = second.idle_ms - first.idle_ms;
            assert!((1100..=5000).contains(&grew), "idle time grew by {grew} ms");
        }

        for state in [first, second] {
            let value = serde_json::to_value(state).unwrap();
            for field in ["locked", "idle_ms", "screensaver", "uncertain"] {
                assert!(value.get(field).is_some(), "{field} is missing");
            }
        }
    }
}
