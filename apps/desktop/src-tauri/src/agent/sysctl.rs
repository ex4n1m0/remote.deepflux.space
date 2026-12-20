//! Machine status and system control — Windows services, Wi-Fi and
//! Bluetooth — as agent tools. Every entry point answers with compact JSON
//! for the model, or one plain sentence that says what to do instead.
//! Nothing here is logged.
//!
//! Sources, chosen so that nothing needs a package identity or another
//! service:
//! * **Status** — the Windows version from the registry, uptime from
//!   `GetTickCount64`, power from `GetSystemPowerStatus`, memory from
//!   `GlobalMemoryStatusEx`, drives from the file-system APIs. A field that
//!   cannot be read is `null`; the reading still succeeds.
//! * **Services** — the Service Control Manager (`EnumServicesStatusW`);
//!   the control verb starts and stops.
//! * **Wi-Fi** — `netsh.exe`, started by its full path from the Windows
//!   system directory with one argument per vector element: no shell and no
//!   command string. Its English output is parsed; an answer in another
//!   form is an error, never a guess.
//! * **Bluetooth** — `Windows.Devices.Radios.Radio`, on one radio thread for
//!   the whole process. Its async calls carry no timeout and a consent
//!   prompt can wait on a person, so a call that does not answer within 30
//!   seconds is cancelled.
//! * **Interfaces** — `GetIfTable2`: Windows' own mark of what is a real
//!   interface. Before a radio is switched off it decides whether another
//!   real connection would carry this machine on; `wifi off` and
//!   `bluetooth off` are refused while theirs is the machine's only
//!   connection, because nothing could turn it back on.
//!
//! Reviewed unsafe (the `apps/desktop` scope note in AGENTS.md, the
//! `agent/apps.rs` precedent): every Win32 call is checked, every handle is
//! closed where it was opened, and every buffer is owned, aligned and
//! bounded.

use std::cmp::Reverse;
use std::ffi::OsString;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Devices::Radios::Radio as RadioDevice;
use windows::Devices::Radios::{RadioAccessStatus, RadioKind, RadioState};
use windows::Win32::Foundation::{
    ERROR_ACCESS_DENIED, ERROR_DEPENDENT_SERVICES_RUNNING, ERROR_MORE_DATA,
    ERROR_SERVICE_ALREADY_RUNNING, ERROR_SERVICE_DISABLED, ERROR_SERVICE_DOES_NOT_EXIST,
    ERROR_SERVICE_NOT_ACTIVE, ERROR_SUCCESS, WIN32_ERROR,
};
use windows::Win32::NetworkManagement::IpHelper::{
    FreeMibTable, GetIfTable2, GetIpForwardTable2, GetUnicastIpAddressTable, IF_TYPE_IEEE80211,
    IF_TYPE_SOFTWARE_LOOPBACK, IF_TYPE_TUNNEL, MIB_IF_ROW2, MIB_IF_TABLE2, MIB_IPFORWARD_ROW2,
    MIB_UNICASTIPADDRESS_ROW,
};
use windows::Win32::NetworkManagement::Ndis::{
    IfOperStatusUp, NET_IF_ADMIN_STATUS_UP, NET_LUID_LH, NdisPhysicalMediumBluetooth,
    NdisPhysicalMediumNative802_11,
};
use windows::Win32::Networking::WinSock::{AF_UNSPEC, SOCKADDR_INET};
use windows::Win32::Storage::FileSystem::{
    GetDiskFreeSpaceExW, GetDriveTypeW, GetLogicalDrives, GetVolumeInformationW,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::Registry::{
    HKEY, HKEY_LOCAL_MACHINE, KEY_READ, REG_EXPAND_SZ, REG_NONE, REG_SZ, RegCloseKey,
    RegOpenKeyExW, RegQueryValueExW,
};
use windows::Win32::System::Services::{
    CloseServiceHandle, ControlService, ENUM_SERVICE_STATUSW, EnumServicesStatusW, OpenSCManagerW,
    OpenServiceW, QUERY_SERVICE_CONFIGW, QueryServiceConfigW, QueryServiceStatusEx, SC_HANDLE,
    SC_MANAGER_CONNECT, SC_MANAGER_ENUMERATE_SERVICE, SC_STATUS_PROCESS_INFO, SERVICE_AUTO_START,
    SERVICE_BOOT_START, SERVICE_CONTINUE_PENDING, SERVICE_CONTROL_STOP, SERVICE_DEMAND_START,
    SERVICE_DISABLED, SERVICE_PAUSED, SERVICE_QUERY_CONFIG, SERVICE_QUERY_STATUS, SERVICE_RUNNING,
    SERVICE_START, SERVICE_START_PENDING, SERVICE_START_TYPE, SERVICE_STATE_ALL, SERVICE_STATUS,
    SERVICE_STATUS_CURRENT_STATE, SERVICE_STATUS_PROCESS, SERVICE_STOP, SERVICE_STOP_PENDING,
    SERVICE_STOPPED, SERVICE_SYSTEM_START, SERVICE_WIN32, StartServiceW,
};
use windows::Win32::System::SystemInformation::{
    ComputerNameDnsHostname, GetComputerNameExW, GetSystemDirectoryW, GetTickCount64,
    GlobalMemoryStatusEx, MEMORYSTATUSEX,
};
use windows::Win32::System::WindowsProgramming::{
    BATTERY_FLAG_CHARGING, BATTERY_FLAG_NO_BATTERY, BATTERY_FLAG_UNKNOWN, DRIVE_FIXED,
    DRIVE_REMOVABLE,
};
use windows::core::Error as Win32Error;
use windows::core::{HRESULT, PCWSTR, PWSTR};

/// What `wifi` should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wifi {
    Status,
    List,
    Connect,
    Disconnect,
    On,
    Off,
}

/// What `bluetooth` should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Radio {
    Status,
    On,
    Off,
}

// ---------------------------------------------------------------------------
// text helpers
// ---------------------------------------------------------------------------

/// Text from netsh or a system call as the model may read it: control
/// characters become spaces, both ends are trimmed, at most `max`
/// characters.
fn clean(text: &str, max: usize) -> String {
    text.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect::<String>()
        .trim()
        .chars()
        .take(max)
        .collect::<String>()
        .trim()
        .to_owned()
}

/// A Rust string as a NUL-terminated UTF-16 vector for the wide APIs.
fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A UTF-16 buffer up to its terminator, as text.
fn wide_text(buffer: &[u16]) -> String {
    let end = buffer
        .iter()
        .position(|&unit| unit == 0)
        .unwrap_or(buffer.len());
    String::from_utf16_lossy(&buffer[..end])
}

/// A NUL-terminated UTF-16 buffer as text; `None` when it has no terminator
/// or is not UTF-16. Unlike [`wide_text`] nothing is replaced: a name that
/// cannot be read exactly is not read at all.
fn wide_strict(buffer: &[u16]) -> Option<String> {
    let end = buffer.iter().position(|&unit| unit == 0)?;
    String::from_utf16(&buffer[..end]).ok()
}

/// A NUL-terminated UTF-16 string that a system call left behind `ptr`, or
/// `None` for a null pointer. At most `max_units` units are looked at, so a
/// missing terminator cannot become an unbounded read.
///
/// # Safety
///
/// `ptr` must be null or valid for reads of `u16` units up to a NUL unit or
/// `max_units` units, whichever comes first. Every caller passes a pointer
/// into a buffer the caller owns for the whole call.
unsafe fn wide_at(ptr: PWSTR, max_units: usize) -> Option<String> {
    if ptr.is_null() {
        return None;
    }
    // SAFETY: the contract above bounds the read to memory the caller keeps
    // alive for exactly this call.
    let units = unsafe {
        let mut len = 0;
        while len < max_units && *ptr.as_ptr().add(len) != 0 {
            len += 1;
        }
        std::slice::from_raw_parts(ptr.as_ptr(), len)
    };
    Some(String::from_utf16_lossy(units))
}

/// Windows' own wording for a failed call, on one capped line; the error
/// code when it has none.
fn error_text(err: &Win32Error) -> String {
    let text = clean(&err.to_string(), 160);
    if text.is_empty() {
        format!("Windows error 0x{:08X}", err.code().0 as u32)
    } else {
        text
    }
}

/// Whether a failed call reported this Win32 error (the crate wraps
/// `GetLastError` as an HRESULT, which keeps the Win32 code).
fn win32(err: &Win32Error, code: WIN32_ERROR) -> bool {
    err.code().0 == HRESULT::from_win32(code.0).0
}

// ---------------------------------------------------------------------------
// status
// ---------------------------------------------------------------------------

const WINDOWS_NT_KEY: &str = r"SOFTWARE\Microsoft\Windows NT\CurrentVersion";
/// Longest text kept from one registry value or one system string.
const FACT_TEXT_MAX: usize = 64;
/// Longest volume label kept (the file systems' own limit is 32).
const LABEL_MAX: usize = 32;
/// Largest `REG_SZ` this module reads from the Windows version key.
const REGISTRY_VALUE_MAX: usize = 4096;

/// Everything [`status`] reads from the system, as plain values, so the
/// assembly into JSON can be tested without touching the system.
#[derive(Debug, Default, PartialEq)]
struct StatusFacts {
    windows: Option<WindowsVersion>,
    computer_name: Option<String>,
    uptime_secs: Option<u64>,
    power: Option<PowerFacts>,
    memory: Option<MemoryFacts>,
    drives: Vec<DriveFacts>,
}

#[derive(Debug, Default, PartialEq)]
struct WindowsVersion {
    display_version: Option<String>,
    build: Option<String>,
    edition: Option<String>,
}

#[derive(Debug, Default, PartialEq)]
struct PowerFacts {
    battery: bool,
    charging: Option<bool>,
    percent: Option<u8>,
}

#[derive(Debug, Default, PartialEq)]
struct MemoryFacts {
    total_mb: u64,
    available_mb: u64,
}

#[derive(Debug, Default, PartialEq)]
struct DriveFacts {
    letter: String,
    label: Option<String>,
    /// "fixed" | "removable"
    kind: &'static str,
    total_mb: Option<u64>,
    free_mb: Option<u64>,
}

/// The machine's status as compact JSON: what was read, and `null` for what
/// could not be.
pub fn status() -> Result<String, String> {
    // SAFETY: GetTickCount64 has no preconditions and only returns a value.
    let uptime_secs = unsafe { GetTickCount64() } / 1000;
    let mut memory = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: the struct is alive and carries the size the API requires.
    let memory = unsafe { GlobalMemoryStatusEx(&mut memory) }
        .ok()
        .map(|_| MemoryFacts {
            total_mb: mb(memory.ullTotalPhys),
            available_mb: mb(memory.ullAvailPhys),
        });
    let mut power = SYSTEM_POWER_STATUS::default();
    // SAFETY: the struct is alive; a machine without a power driver simply
    // fails here.
    let power = unsafe { GetSystemPowerStatus(&mut power) }
        .ok()
        .map(|_| power_facts(&power));
    let facts = StatusFacts {
        windows: windows_version(),
        computer_name: computer_name(),
        uptime_secs: Some(uptime_secs),
        power,
        memory,
        drives: drive_facts(),
    };
    Ok(status_json(&facts))
}

/// Bytes as whole mebibytes.
fn mb(bytes: u64) -> u64 {
    bytes / (1024 * 1024)
}

/// [`StatusFacts`] as the JSON object the model reads.
fn status_json(facts: &StatusFacts) -> String {
    let windows = facts
        .windows
        .as_ref()
        .map(|w| {
            json!({
                "display_version": w.display_version,
                "build": w.build,
                "edition": w.edition,
            })
        })
        .unwrap_or(Value::Null);
    let power = facts
        .power
        .as_ref()
        .map(|p| json!({ "battery": p.battery, "charging": p.charging, "percent": p.percent }))
        .unwrap_or(Value::Null);
    let memory = facts
        .memory
        .as_ref()
        .map(|m| json!({ "total_mb": m.total_mb, "available_mb": m.available_mb }))
        .unwrap_or(Value::Null);
    let drives: Vec<Value> = facts
        .drives
        .iter()
        .map(|d| {
            json!({
                "letter": d.letter,
                "label": d.label,
                "kind": d.kind,
                "total_mb": d.total_mb,
                "free_mb": d.free_mb,
            })
        })
        .collect();
    json!({
        "windows": windows,
        "computer_name": facts.computer_name,
        "uptime_secs": facts.uptime_secs,
        "power": power,
        "memory": memory,
        "drives": drives,
    })
    .to_string()
}

/// The power reading as the status reports it. A battery is present unless
/// the flag says there is none; a flag of "unknown" reports no battery, and
/// then neither charging nor charge.
fn power_facts(power: &SYSTEM_POWER_STATUS) -> PowerFacts {
    let flag = u32::from(power.BatteryFlag);
    let battery = flag != BATTERY_FLAG_UNKNOWN && flag & BATTERY_FLAG_NO_BATTERY == 0;
    PowerFacts {
        battery,
        charging: battery.then_some(flag & BATTERY_FLAG_CHARGING != 0),
        percent: if battery && power.BatteryLifePercent <= 100 {
            Some(power.BatteryLifePercent)
        } else {
            None
        },
    }
}

/// The Windows version from the registry, or `None` per value that is
/// missing — never a guess.
fn windows_version() -> Option<WindowsVersion> {
    let path = wide(WINDOWS_NT_KEY);
    let mut key = HKEY::default();
    // SAFETY: the key path is a valid NUL-terminated string and `key` a valid
    // out-pointer; a failed call opens nothing.
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(path.as_ptr()),
            None,
            KEY_READ,
            &mut key,
        )
    };
    if opened.is_err() {
        return None;
    }
    let version = WindowsVersion {
        display_version: registry_string(key, "DisplayVersion"),
        build: registry_string(key, "CurrentBuildNumber"),
        edition: registry_string(key, "EditionID"),
    };
    // SAFETY: the key was opened above and is closed exactly once here.
    unsafe {
        let _ = RegCloseKey(key);
    }
    Some(version)
}

/// A `REG_SZ` / `REG_EXPAND_SZ` value of an open key as text, or `None`
/// when it is absent, of another type, empty or too large.
fn registry_string(key: HKEY, value: &str) -> Option<String> {
    let name = wide(value);
    let mut kind = REG_NONE;
    let mut size = 0u32;
    // SAFETY: the value name is a valid NUL-terminated string; this first
    // call only writes the type and the size through valid out-pointers.
    let probed = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            Some(&mut kind),
            None,
            Some(&mut size),
        )
    };
    if probed.is_err()
        || (kind != REG_SZ && kind != REG_EXPAND_SZ)
        || size == 0
        || size as usize > REGISTRY_VALUE_MAX
    {
        return None;
    }
    let mut buffer = vec![0u8; size as usize];
    // SAFETY: the buffer is owned and alive for the call and exactly as large
    // as the probe asked for; this second call writes at most that much.
    let read = unsafe {
        RegQueryValueExW(
            key,
            PCWSTR(name.as_ptr()),
            None,
            None,
            Some(buffer.as_mut_ptr()),
            Some(&mut size),
        )
    };
    if read.is_err() {
        return None;
    }
    let units: Vec<u16> = buffer[..(size as usize).min(buffer.len())]
        .as_chunks::<2>()
        .0
        .iter()
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some(clean(&String::from_utf16_lossy(&units), FACT_TEXT_MAX))
}

/// The computer's DNS host name, as `GetComputerNameExW` reports it.
fn computer_name() -> Option<String> {
    let mut buffer = [0u16; 256];
    let mut len = buffer.len() as u32;
    // SAFETY: the buffer and its length are valid and alive; the call writes
    // no more than the length it is given.
    let read = unsafe {
        GetComputerNameExW(
            ComputerNameDnsHostname,
            Some(PWSTR(buffer.as_mut_ptr())),
            &mut len,
        )
    };
    read.ok()?;
    Some(clean(
        &wide_text(&buffer[..(len as usize).min(buffer.len())]),
        FACT_TEXT_MAX,
    ))
}

fn drive_facts() -> Vec<DriveFacts> {
    // SAFETY: GetLogicalDrives has no preconditions and only returns a mask.
    let mask = unsafe { GetLogicalDrives() };
    (0..26u32).filter_map(|bit| drive_fact(mask, bit)).collect()
}

fn drive_fact(mask: u32, bit: u32) -> Option<DriveFacts> {
    if mask & (1 << bit) == 0 {
        return None;
    }
    let letter = char::from(b'A' + bit as u8);
    let root = wide(&format!("{letter}:\\"));
    let root = PCWSTR(root.as_ptr());
    // SAFETY: `root` is a valid NUL-terminated string that outlives every
    // call below; the calls read it and write only through the buffers given.
    unsafe {
        let kind = match GetDriveTypeW(root) {
            DRIVE_FIXED => "fixed",
            DRIVE_REMOVABLE => "removable",
            // Optical, network, a RAM disk, or a letter with nothing mounted.
            _ => return None,
        };
        let mut name = [0u16; 261];
        let label = GetVolumeInformationW(root, Some(&mut name), None, None, None, None)
            .is_ok()
            .then(|| clean(&wide_text(&name), LABEL_MAX));
        let (mut total, mut free) = (0u64, 0u64);
        let sized = GetDiskFreeSpaceExW(root, None, Some(&mut total), Some(&mut free)).is_ok();
        Some(DriveFacts {
            letter: letter.to_string(),
            label,
            kind,
            total_mb: sized.then(|| mb(total)),
            free_mb: sized.then(|| mb(free)),
        })
    }
}

// ---------------------------------------------------------------------------
// services
// ---------------------------------------------------------------------------

/// Most rows one service listing returns — after the filter, by name.
const SERVICE_CAP: usize = 400;
/// Longest filter one service listing accepts (it is compared with every
/// service's two names).
const SERVICE_FILTER_MAX: usize = 64;
/// Longest service name the control verb accepts (the service manager's own
/// limit).
const SERVICE_NAME_MAX: usize = 256;
/// Longest service name or display name kept in a row.
const SERVICE_TEXT_MAX: usize = 256;
/// The enumeration buffer starts here and doubles, at most to
/// [`SERVICE_BUFFER_MAX`].
const SERVICE_BUFFER_START: usize = 256 * 1024;
const SERVICE_BUFFER_MAX: usize = 16 * 1024 * 1024;
/// Calls `EnumServicesStatusW` may take in one listing before it is given up.
const SERVICE_ENUM_CALLS: usize = 1024;
/// Largest `QueryServiceConfigW` buffer this module allocates.
const SERVICE_CONFIG_MAX: usize = 64 * 1024;
/// How long a start or a stop waits for the service to leave a pending state.
const SERVICE_SETTLE: Duration = Duration::from_secs(5);
const SERVICE_POLL: Duration = Duration::from_millis(250);

/// One service as the listing reports it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ServiceRow {
    name: String,
    display_name: String,
    state: &'static str,
    start: &'static str,
    pid: Option<u32>,
}

/// An open service manager or service handle, closed where it goes out of
/// scope.
struct ServiceHandle(SC_HANDLE);

impl Drop for ServiceHandle {
    fn drop(&mut self) {
        // SAFETY: the handle came from OpenSCManagerW or OpenServiceW and is
        // closed exactly once, here.
        unsafe {
            let _ = CloseServiceHandle(self.0);
        }
    }
}

/// Every Win32 service whose name or display name contains `filter` (case-
/// -insensitive; empty is all of them) as a JSON array — at most
/// [`SERVICE_CAP`] rows, by name: `{ name, display_name, state, start, pid }`.
/// When more services matched than that, one last string says so, so that a
/// service missing from the list is never read as absent.
pub fn services(filter: &str) -> Result<String, String> {
    validate_service_filter(filter)?;
    let scm = open_scm(SC_MANAGER_CONNECT | SC_MANAGER_ENUMERATE_SERVICE)?;
    let (rows, matched) = select_services(enumerate_services(scm.0)?, filter);
    let rows: Vec<ServiceRow> = rows
        .into_iter()
        .map(|row| describe_service(scm.0, row))
        .collect();
    Ok(services_json(&rows, matched))
}

/// The listing as the model reads it: the rows, and — when the cap cut the
/// list — one last string that says how many matched, so that the cut is
/// never read as "there is no such service".
fn services_json(rows: &[ServiceRow], matched: usize) -> String {
    let mut list: Vec<Value> = rows.iter().map(service_json).collect();
    if matched > rows.len() {
        list.push(Value::String(format!(
            "[list cut at {SERVICE_CAP} of {matched} services — narrow it with filter]"
        )));
    }
    Value::Array(list).to_string()
}

/// A filter the listing may use: at most [`SERVICE_FILTER_MAX`] characters.
fn validate_service_filter(filter: &str) -> Result<(), String> {
    if filter.chars().count() > SERVICE_FILTER_MAX {
        return Err(
            "that filter cannot be used: the filter is longer than 64 characters — give a shorter piece of the service's name (an empty filter lists every service)".to_owned(),
        );
    }
    Ok(())
}

/// The service manager, with exactly the access asked for.
fn open_scm(access: u32) -> Result<ServiceHandle, String> {
    // SAFETY: this machine, default database, and a valid out-pointer; a
    // failed call leaves nothing open.
    unsafe { OpenSCManagerW(PCWSTR::null(), PCWSTR::null(), access) }
        .map(ServiceHandle)
        .map_err(|err| {
            format!(
                "the Windows service manager could not be reached: {}",
                error_text(&err)
            )
        })
}

/// Every Win32 service in every state: name, display name and state only —
/// the start type and the process id need a handle per service and are read
/// after the filter, for the rows that stay.
fn enumerate_services(scm: SC_HANDLE) -> Result<Vec<ServiceRow>, String> {
    let unit = size_of::<usize>();
    let mut buffer = vec![0usize; SERVICE_BUFFER_START / unit];
    let mut resume = 0u32;
    let mut rows: Vec<ServiceRow> = Vec::new();
    for _ in 0..SERVICE_ENUM_CALLS {
        let mut needed = 0u32;
        let mut returned = 0u32;
        // SAFETY: the buffer is owned and alive, aligned for
        // ENUM_SERVICE_STATUSW (pointer-sized units), and its length in bytes
        // is passed with it; the out-pointers are valid.
        let outcome = unsafe {
            EnumServicesStatusW(
                scm,
                SERVICE_WIN32,
                SERVICE_STATE_ALL,
                Some(buffer.as_mut_ptr().cast::<ENUM_SERVICE_STATUSW>()),
                (buffer.len() * unit) as u32,
                &mut needed,
                &mut returned,
                Some(&mut resume),
            )
        };
        let more = match &outcome {
            Ok(()) => false,
            Err(err) if win32(err, ERROR_MORE_DATA) => true,
            Err(err) => {
                return Err(format!(
                    "the service list could not be read: {}",
                    error_text(err)
                ));
            }
        };
        // SAFETY: after the call — failed with ERROR_MORE_DATA included — the
        // first `returned` entries sit at the start of the buffer, and each
        // entry's two string pointers lead into the same buffer, which is
        // alive and unchanged for this loop body.
        let entries = unsafe {
            std::slice::from_raw_parts(
                buffer.as_ptr().cast::<ENUM_SERVICE_STATUSW>(),
                (returned as usize).min(buffer.len() * unit / size_of::<ENUM_SERVICE_STATUSW>()),
            )
        };
        for entry in entries {
            // SAFETY: both pointers lead into `buffer` (see above) and are
            // read with a bound.
            let (name, display_name) = unsafe {
                (
                    wide_at(entry.lpServiceName, SERVICE_TEXT_MAX),
                    wide_at(entry.lpDisplayName, SERVICE_TEXT_MAX),
                )
            };
            if let (Some(name), Some(display_name)) = (name, display_name) {
                rows.push(ServiceRow {
                    name,
                    display_name,
                    state: state_name(entry.ServiceStatus.dwCurrentState),
                    start: "other",
                    pid: None,
                });
            }
        }
        if !more {
            return Ok(rows);
        }
        if returned == 0 {
            // Nothing fit: the next call needs a larger buffer (the resume
            // point stays where it is).
            if buffer.len() * unit >= SERVICE_BUFFER_MAX {
                return Err("the service list is longer than this build reads".to_owned());
            }
            buffer.resize((buffer.len() * 2).min(SERVICE_BUFFER_MAX / unit), 0);
        }
    }
    Err("the service list could not be read to its end".to_owned())
}

/// The rows that pass `filter`, by name (case-insensitive), without repeats,
/// at most [`SERVICE_CAP`] — and how many matched before the cap. The filter
/// is trimmed and lowercased once here, not once per row: a listing holds
/// several hundred rows.
fn select_services(mut rows: Vec<ServiceRow>, filter: &str) -> (Vec<ServiceRow>, usize) {
    let filter = filter.trim().to_lowercase();
    rows.retain(|row| service_matches(&filter, &row.name, &row.display_name));
    rows.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.name.cmp(&b.name))
    });
    rows.dedup_by(|a, b| a.name == b.name);
    let matched = rows.len();
    rows.truncate(SERVICE_CAP);
    (rows, matched)
}

/// Whether `filter` — trimmed and lowercased already, as [`select_services`]
/// prepares it — is a substring of the name or of the display name, each
/// lowercased; an empty filter matches everything.
fn service_matches(filter: &str, name: &str, display_name: &str) -> bool {
    filter.is_empty()
        || name.to_lowercase().contains(filter)
        || display_name.to_lowercase().contains(filter)
}

/// One row completed with what needs a service handle. A service this
/// account cannot open stays listed as it was enumerated, with its start
/// type unknown (`"other"`) and no process id.
fn describe_service(scm: SC_HANDLE, mut row: ServiceRow) -> ServiceRow {
    // SAFETY: the service name is a valid NUL-terminated string; a failed
    // call leaves nothing to close.
    let opened = unsafe {
        OpenServiceW(
            scm,
            PCWSTR(wide(&row.name).as_ptr()),
            SERVICE_QUERY_STATUS | SERVICE_QUERY_CONFIG,
        )
    };
    let Ok(handle) = opened else {
        return row;
    };
    let handle = ServiceHandle(handle);
    row.start = service_start_type(handle.0).unwrap_or("other");
    row.pid = service_status(handle.0).map(|status| status.dwProcessId);
    row
}

/// The start type as the listing names it, or `None` when the configuration
/// cannot be read.
fn service_start_type(service: SC_HANDLE) -> Option<&'static str> {
    let mut needed = 0u32;
    // SAFETY: a size query: nothing is written through the null buffer of
    // length zero, only `needed` is set.
    let probe = unsafe { QueryServiceConfigW(service, None, 0, &mut needed) };
    if probe.is_ok() || needed == 0 || needed as usize > SERVICE_CONFIG_MAX {
        return None;
    }
    // Pointer-sized units: the struct holds pointers, so its alignment is the
    // pointer's.
    let mut buffer = vec![0usize; (needed as usize).div_ceil(size_of::<usize>())];
    // SAFETY: the buffer is owned and alive, aligned for QUERY_SERVICE_CONFIGW,
    // and no smaller than the size the probe asked for.
    let read = unsafe {
        QueryServiceConfigW(
            service,
            Some(buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>()),
            (buffer.len() * size_of::<usize>()) as u32,
            &mut needed,
        )
    };
    read.ok()?;
    // SAFETY: on success the struct sits at the start of the buffer, which is
    // still alive.
    let start = unsafe { (*buffer.as_ptr().cast::<QUERY_SERVICE_CONFIGW>()).dwStartType };
    Some(start_name(start))
}

/// The service's current status, or `None` when it cannot be queried.
fn service_status(service: SC_HANDLE) -> Option<SERVICE_STATUS_PROCESS> {
    let mut current = SERVICE_STATUS_PROCESS::default();
    let bytes = size_of::<SERVICE_STATUS_PROCESS>();
    let mut needed = 0u32;
    // SAFETY: the byte slice covers exactly the `current` struct, which is
    // alive for the call, and the size pointer is valid.
    unsafe {
        let slice = std::slice::from_raw_parts_mut(
            (&mut current as *mut SERVICE_STATUS_PROCESS).cast::<u8>(),
            bytes,
        );
        QueryServiceStatusEx(service, SC_STATUS_PROCESS_INFO, Some(slice), &mut needed).ok()?;
    }
    Some(current)
}

/// The service's status once it has left a pending state, or after
/// [`SERVICE_SETTLE`] — whichever comes first; `None` when it cannot be
/// queried.
fn settled_status(service: SC_HANDLE) -> Option<SERVICE_STATUS_PROCESS> {
    let deadline = Instant::now() + SERVICE_SETTLE;
    loop {
        let current = service_status(service)?;
        if !pending_state(current.dwCurrentState) || Instant::now() >= deadline {
            return Some(current);
        }
        std::thread::sleep(SERVICE_POLL);
    }
}

fn state_name(state: SERVICE_STATUS_CURRENT_STATE) -> &'static str {
    let code = state.0;
    if code == SERVICE_STOPPED.0 {
        "stopped"
    } else if code == SERVICE_START_PENDING.0 {
        "start_pending"
    } else if code == SERVICE_STOP_PENDING.0 {
        "stop_pending"
    } else if code == SERVICE_RUNNING.0 {
        "running"
    } else if code == SERVICE_PAUSED.0 {
        "paused"
    } else {
        "other"
    }
}

fn start_name(start: SERVICE_START_TYPE) -> &'static str {
    let code = start.0;
    if code == SERVICE_BOOT_START.0 {
        "boot"
    } else if code == SERVICE_SYSTEM_START.0 {
        "system"
    } else if code == SERVICE_AUTO_START.0 {
        "auto"
    } else if code == SERVICE_DEMAND_START.0 {
        "manual"
    } else if code == SERVICE_DISABLED.0 {
        "disabled"
    } else {
        "other"
    }
}

/// Whether the service is on its way from one state to another.
fn pending_state(state: SERVICE_STATUS_CURRENT_STATE) -> bool {
    state.0 == SERVICE_START_PENDING.0
        || state.0 == SERVICE_STOP_PENDING.0
        || state.0 == SERVICE_CONTINUE_PENDING.0
}

fn service_json(row: &ServiceRow) -> Value {
    json!({
        "name": row.name,
        "display_name": row.display_name,
        "state": row.state,
        "start": row.start,
        "pid": row.pid,
    })
}

/// A service name the control verb may use: 1 to [`SERVICE_NAME_MAX`]
/// characters, none of them a control character.
fn validate_service_name(name: &str) -> Result<(), String> {
    let reason = if name.is_empty() {
        "it is empty"
    } else if name.chars().count() > SERVICE_NAME_MAX {
        "it is longer than 256 characters"
    } else if name.chars().any(char::is_control) {
        "it contains a control character"
    } else {
        return Ok(());
    };
    Err(format!(
        "that service name cannot be used: {reason} — give the service's name as service_list shows it"
    ))
}

/// How a refusal for lack of rights is worded, by whether the app runs with
/// administrator rights (`crate::elevate::is_elevated`). Without them the
/// sentence says what is missing, and `to` says for which act ("to start a
/// service"). With them the rights were there and Windows refused anyway:
/// then it is the service's own permissions, and the sentence says so —
/// relaunching the app as administrator would not help. (Windows itself
/// says no more than "refused": a service whose permissions withhold the
/// right from administrators too is told apart only by the elevated run.)
fn service_rights_refusal(elevated: bool, to: &str) -> String {
    if elevated {
        "Windows refused even with administrator rights (the service's own permissions do not allow it)".to_owned()
    } else {
        format!("the app needs administrator rights to {to}")
    }
}

/// The note for a start that did not hold: Windows accepted it, and the
/// service is stopped again by the time its state is read back — without the
/// note the result reads like an ordinary one. `exit_code` is the code the
/// service left with (`dwWin32ExitCode`); Windows leaves it at zero when the
/// service gave none, and then none is reported.
fn stopped_again_note(exit_code: u32) -> String {
    if exit_code == 0 {
        "it started and stopped again — it did not keep running, and Windows gave no exit code; the Windows event log may say why".to_owned()
    } else {
        format!(
            "it started and stopped again (Windows exit code {exit_code}) — it did not keep running; the Windows event log may say why"
        )
    }
}

/// Start or stop one Windows service, then report it as JSON
/// `{ name, state, start }` (and a `note` when nothing needed doing, or when
/// a start that was accepted did not hold).
pub fn service_control(name: &str, start: bool) -> Result<String, String> {
    validate_service_name(name)?;
    let verb = if start { "start" } else { "stop" };
    let scm = open_scm(SC_MANAGER_CONNECT)?;
    let access = SERVICE_QUERY_STATUS
        | SERVICE_QUERY_CONFIG
        | if start { SERVICE_START } else { SERVICE_STOP };
    // SAFETY: the validated service name is a valid NUL-terminated string; a
    // failed call leaves nothing to close.
    let opened = unsafe { OpenServiceW(scm.0, PCWSTR(wide(name).as_ptr()), access) };
    let service = match opened {
        Ok(handle) => ServiceHandle(handle),
        Err(err) if win32(&err, ERROR_SERVICE_DOES_NOT_EXIST) => {
            return Err("no service with that name on this machine (see service_list)".to_owned());
        }
        Err(err) if win32(&err, ERROR_ACCESS_DENIED) => {
            return Err(format!(
                "opening the service {name} was refused: {}",
                service_rights_refusal(crate::elevate::is_elevated(), &format!("{verb} it"))
            ));
        }
        Err(err) => {
            return Err(format!(
                "the service {name} could not be opened: {}",
                error_text(&err)
            ));
        }
    };
    let mut note: Option<String> = None;
    if start {
        // SAFETY: StartServiceW takes no arguments here and acts only on the
        // open handle.
        if let Err(err) = unsafe { StartServiceW(service.0, None) } {
            if win32(&err, ERROR_SERVICE_ALREADY_RUNNING) {
                note = Some("it was already running".to_owned());
            } else if win32(&err, ERROR_ACCESS_DENIED) {
                return Err(format!(
                    "starting the service {name} was refused: {}",
                    service_rights_refusal(crate::elevate::is_elevated(), "start a service")
                ));
            } else if win32(&err, ERROR_SERVICE_DISABLED) {
                return Err(format!(
                    "the service {name} is disabled (its start type is disabled) — set its start type to manual first, then start it"
                ));
            } else {
                return Err(format!(
                    "starting the service {name} was refused: {}",
                    error_text(&err)
                ));
            }
        }
    } else {
        // SAFETY: ControlService writes the service's status through the
        // valid out-pointer and acts only on the open handle.
        let mut reported = SERVICE_STATUS::default();
        if let Err(err) = unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut reported) }
        {
            if win32(&err, ERROR_SERVICE_NOT_ACTIVE) {
                note = Some("it was already stopped".to_owned());
            } else if win32(&err, ERROR_ACCESS_DENIED) {
                return Err(format!(
                    "stopping the service {name} was refused: {}",
                    service_rights_refusal(crate::elevate::is_elevated(), "stop a service")
                ));
            } else if win32(&err, ERROR_DEPENDENT_SERVICES_RUNNING) {
                return Err(format!(
                    "the service {name} cannot be stopped yet: other services that depend on it are still running — stop those first (service_list shows their names)"
                ));
            } else {
                return Err(format!(
                    "stopping the service {name} was refused: {}",
                    error_text(&err)
                ));
            }
        }
    }
    let current = settled_status(service.0);
    // A start Windows accepted, and the service is stopped again by the time
    // its state is read back: the result must not read like an ordinary one.
    if start
        && note.is_none()
        && let Some(status) = current
            .as_ref()
            .filter(|status| status.dwCurrentState == SERVICE_STOPPED)
    {
        note = Some(stopped_again_note(status.dwWin32ExitCode));
    }
    if note.is_none()
        && current
            .as_ref()
            .is_some_and(|status| pending_state(status.dwCurrentState))
    {
        note = Some("it is still changing state — look again with service_list".to_owned());
    }
    let mut value = json!({
        "name": name,
        "state": current.as_ref().map(|status| state_name(status.dwCurrentState)).unwrap_or("other"),
        "start": service_start_type(service.0).unwrap_or("other"),
    });
    if let Some(note) = note {
        value["note"] = json!(note);
    }
    Ok(value.to_string())
}

// ---------------------------------------------------------------------------
// Wi-Fi (netsh)
// ---------------------------------------------------------------------------

/// `netsh.exe` never gets a console window of its own.
const CREATE_NO_WINDOW: u32 = 0x0800_0000;
/// netsh output kept per stream; the rest is drained and dropped.
const NETSH_OUT_CAP: usize = 64 * 1024;
/// How long one netsh run may take before it is stopped.
const NETSH_WAIT: Duration = Duration::from_secs(20);
/// How often a netsh that closed its output is asked whether it has exited.
const NETSH_EXIT_POLL: Duration = Duration::from_millis(20);
/// How long a connect, a disconnect or an interface switch may take to show
/// in the interface list.
const WLAN_SETTLE: Duration = Duration::from_secs(8);
const WLAN_POLL: Duration = Duration::from_millis(700);
/// Longest interface name, state or message kept from netsh output.
const NETSH_TEXT_MAX: usize = 160;
/// Longest network name kept.
const WLAN_SSID_TEXT_MAX: usize = 64;
/// Longest interface name kept in a result.
const WLAN_IFACE_TEXT_MAX: usize = 120;
/// Most networks one listing returns.
const WLAN_LIST_CAP: usize = 50;
/// A network name is at most 32 bytes (802.11's own limit).
const SSID_MAX_BYTES: usize = 32;
/// Wireless interface names remembered for `wifi on`, at most this many.
const WLAN_SEEN_MAX: usize = 16;

/// No wireless interface is listed at all.
const NO_WLAN: &str = "no wireless interface is listed on this machine — the Wi-Fi adapter is disabled or absent, or its Windows service is not running";
const WLAN_NONE_KNOWN: &str = "no wireless interface is listed and none that this app disabled is remembered (that memory lasts only while the app runs) — a disabled Wi-Fi adapter is invisible to the Wi-Fi tools: find its name with run_shell `netsh interface show interface`, then run `netsh interface set interface name=<name> admin=ENABLED` as administrator, or turn Wi-Fi on in Windows Settings";
const WLAN_ALREADY_ENABLED: &str = "every wireless interface is already enabled, so there was nothing to turn on — if Wi-Fi is still off it is switched off in Windows (the Wi-Fi toggle or airplane mode) or by a hardware switch, which this tool cannot change: ask the person";
const WLAN_OFF_NOTE: &str = "a disabled adapter is no longer listed by netsh, so wifi on finds it again only while this app keeps running — after a restart turn Wi-Fi on in Windows Settings or as administrator with netsh";
/// `wifi off` while Wi-Fi is this machine's only connection. It starts with
/// "not done:", the guard's word: nothing was done, and the audit rail reads
/// it as a refusal rather than as a failure. The last sentence keeps the
/// model from reaching the same end another way.
const WLAN_ONLY_CONNECTION: &str = "not done: Wi-Fi is this machine's only way onto the network; turning it off would cut this machine off from the person and from the account's other machines, and only someone at the machine could turn it back on — do not switch the adapter off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine";

/// What one netsh run produced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct NetshRun {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

impl NetshRun {
    fn succeeded(&self) -> bool {
        self.code == Some(0)
    }

    /// What netsh printed, for reading: its output, or its error output when
    /// it printed nothing else.
    fn printed(&self) -> &str {
        if self.stdout.trim().is_empty() {
            &self.stderr
        } else {
            &self.stdout
        }
    }

    /// netsh's first line, as one capped line of text.
    fn first_line(&self) -> Option<String> {
        self.printed()
            .lines()
            .map(|line| clean(line, NETSH_TEXT_MAX))
            .find(|line| !line.is_empty())
    }
}

/// One wireless interface as `netsh wlan show interfaces` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WlanInterface {
    name: String,
    /// netsh's own word, lowercased: "connected", "disconnected", ...
    state: String,
    /// Only a connected interface carries a network.
    ssid: Option<String>,
}

/// One network as `netsh wlan show networks mode=Bssid` lists it.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct WlanNetwork {
    ssid: String,
    /// The strongest of the network's access points.
    signal_percent: Option<u8>,
    /// netsh's own word: "Open", "WPA2-Personal", ...
    auth: Option<String>,
}

/// `netsh.exe` from the Windows system directory, by its full path — never a
/// bare name: the app's own folder is on the search path ahead of System32.
fn netsh_path() -> Result<PathBuf, String> {
    let mut buffer = [0u16; 260];
    // SAFETY: GetSystemDirectoryW only writes through the valid buffer it is
    // given; it returns zero when it could not.
    let len = unsafe { GetSystemDirectoryW(Some(&mut buffer)) } as usize;
    if len == 0 || len > buffer.len() {
        return Err(
            "the Windows system directory could not be found, so netsh.exe cannot be started by its full path"
                .to_owned(),
        );
    }
    let directory = String::from_utf16_lossy(&buffer[..len]);
    Ok(Path::new(directory.trim_end_matches('\\')).join("netsh.exe"))
}

/// Run netsh once: every element of `args` is one argument (a name with
/// spaces stays one value, and no shell ever sees it), without a window, and
/// no longer than [`NETSH_WAIT`] — for its exit too, since a program can
/// close its output without exiting. Each stream keeps at most
/// [`NETSH_OUT_CAP`] bytes.
fn run_netsh(args: &[OsString]) -> Result<NetshRun, String> {
    use std::os::windows::process::CommandExt;

    let mut command = std::process::Command::new(netsh_path()?);
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .creation_flags(CREATE_NO_WINDOW);
    let mut child = command.spawn().map_err(|_| {
        "netsh.exe could not be started from the Windows system directory".to_owned()
    })?;
    let stdout = child.stdout.take().ok_or("no stdout pipe")?;
    let stderr = child.stderr.take().ok_or("no stderr pipe")?;
    // Reading and waiting cannot share the child: a thread pumps each pipe
    // while this one keeps the deadline.
    let (tx, rx) = mpsc::channel();
    pump(stdout, true, tx.clone());
    pump(stderr, false, tx);
    let deadline = Instant::now() + NETSH_WAIT;
    let (mut out, mut err) = (None, None);
    let mut open = 2;
    while open > 0 {
        let remaining = deadline.saturating_duration_since(Instant::now());
        match rx.recv_timeout(remaining) {
            Ok((is_stdout, text)) => {
                open -= 1;
                if is_stdout {
                    out = Some(text);
                } else {
                    err = Some(text);
                }
            }
            Err(_) => break,
        }
    }
    if open > 0 {
        // This process started netsh, and it is stopped here and only here.
        let _ = child.kill();
        return Err(
            "netsh did not answer within 20 seconds and was stopped — try again".to_owned(),
        );
    }
    // Both pipes are closed, so the output is complete — but a program can
    // close its standard handles and keep running: the exit is waited for
    // under the same deadline, never without a bound.
    let code = loop {
        let exited = child.try_wait().ok().flatten();
        let remaining = deadline.saturating_duration_since(Instant::now());
        match child_step(exited.is_some(), remaining) {
            ChildStep::Exited => break exited.and_then(|status| status.code()),
            ChildStep::Wait => std::thread::sleep(remaining.min(NETSH_EXIT_POLL)),
            ChildStep::Stop => {
                // This process started netsh, and it is stopped here and only
                // here.
                let _ = child.kill();
                return Err(
                    "netsh closed its output but did not exit within 20 seconds and was stopped — try again".to_owned(),
                );
            }
        }
    };
    Ok(NetshRun {
        code,
        stdout: out.unwrap_or_default(),
        stderr: err.unwrap_or_default(),
    })
}

/// What the run does next while it waits for a netsh that closed its output
/// to exit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ChildStep {
    /// netsh has exited: its exit code is read.
    Exited,
    /// The deadline is not reached: netsh is asked again.
    Wait,
    /// The deadline is over and netsh has not exited: it is stopped.
    Stop,
}

/// One poll's decision, made over a boolean and the time left rather than
/// over the child itself — so that the bound can be tested without a program
/// that never exits. A netsh that has exited ends the wait; past the deadline
/// (`remaining` is nothing) one that has not is stopped; otherwise the run
/// waits on.
fn child_step(exited: bool, remaining: Duration) -> ChildStep {
    if exited {
        ChildStep::Exited
    } else if remaining.is_zero() {
        ChildStep::Stop
    } else {
        ChildStep::Wait
    }
}

/// One reader thread: keep draining so netsh can never block on a full pipe,
/// but keep at most [`NETSH_OUT_CAP`] bytes. The text travels with the
/// stream it came from.
fn pump<R: Read + Send + 'static>(
    mut reader: R,
    is_stdout: bool,
    tx: mpsc::Sender<(bool, String)>,
) {
    std::thread::spawn(move || {
        let mut kept = Vec::new();
        let mut chunk = [0u8; 8 * 1024];
        loop {
            match reader.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => {
                    let room = NETSH_OUT_CAP.saturating_sub(kept.len());
                    kept.extend_from_slice(&chunk[..n.min(room)]);
                }
            }
        }
        let _ = tx.send((is_stdout, String::from_utf8_lossy(&kept).into_owned()));
    });
}

/// Why a netsh run failed, in one sentence: what was run, its exit code, and
/// the first line netsh itself printed (Windows' own wording, capped).
fn netsh_error(command: &str, run: &NetshRun) -> String {
    let code = run
        .code
        .map_or_else(|| "none".to_owned(), |code| code.to_string());
    let mut text = format!("netsh {command} failed (exit code {code})");
    if let Some(line) = run.first_line() {
        if line.to_ascii_lowercase().contains("requires elevation") {
            text.push_str(": the app needs administrator rights for this");
        }
        text.push_str(&format!(" — netsh said: {line}"));
    }
    text
}

/// Why a netsh reading cannot be used: the error netsh itself reported, or —
/// when it ended well but in a form this build does not read — a plain
/// sentence that sends the model to read it itself.
fn unreadable(command: &str, run: &NetshRun) -> String {
    if !run.succeeded() {
        return netsh_error(command, run);
    }
    match run.first_line() {
        Some(line) => format!(
            "netsh {command} answered in a form this build does not read (it reads the English wording of Windows; netsh printed: {line}) — read it yourself with run_shell: netsh {command}"
        ),
        None => format!(
            "netsh {command} printed nothing this build can read — read it yourself with run_shell: netsh {command}"
        ),
    }
}

/// `Key : value` from one netsh line (at any indentation), both sides
/// trimmed.
fn key_value(line: &str) -> Option<(&str, &str)> {
    let (key, value) = line.trim().split_once(':')?;
    Some((key.trim(), value.trim()))
}

/// A network name, or an interface name, on its way into a result. A name in
/// radio range is anyone's text, and an interface can be renamed: so every
/// character that shows nothing or orders what is shown — a zero-width space,
/// a bidi override — and both brackets become one space each, both ends are
/// trimmed, and at most `most` characters remain
/// ([`WLAN_SSID_TEXT_MAX`] for a network, [`WLAN_IFACE_TEXT_MAX`] for an
/// interface). A name is cleaned here, where a result is made, and not where
/// it is parsed: netsh must be given the name as it is, and so must the
/// check that a connect has reached its network.
fn wlan_name_text(name: &str, most: usize) -> String {
    super::plain_text(name, most)
}

/// The interface blocks of `netsh wlan show interfaces`. No block at all is
/// fine when netsh says so itself ("There are 0 interfaces on the system");
/// any other answer is `Err` — a Windows in another language is not a
/// machine without Wi-Fi.
fn parse_interfaces(text: &str) -> Result<Vec<WlanInterface>, ()> {
    let mut list: Vec<WlanInterface> = Vec::new();
    for line in text.lines() {
        let Some((key, value)) = key_value(line) else {
            continue;
        };
        match key {
            "Name" if !value.is_empty() => list.push(WlanInterface {
                name: clean(value, NETSH_TEXT_MAX),
                ..Default::default()
            }),
            "State" => {
                if let Some(interface) = list.last_mut() {
                    interface.state = clean(value, NETSH_TEXT_MAX).to_lowercase();
                }
            }
            "SSID" => {
                if let Some(interface) = list.last_mut() {
                    interface.ssid = (!value.is_empty()).then(|| clean(value, WLAN_SSID_TEXT_MAX));
                }
            }
            _ => {}
        }
    }
    // Only a connected interface carries a network.
    for interface in &mut list {
        if interface.state != "connected" {
            interface.ssid = None;
        }
    }
    if list.is_empty() && !understood(text, &["interfaces on the system", "no wireless interface"])
    {
        return Err(());
    }
    Ok(list)
}

/// The networks of `netsh wlan show networks mode=Bssid`: one entry per
/// name (the strongest signal of its access points, the first authentication
/// line), at most [`WLAN_LIST_CAP`]; networks without a name are skipped.
fn parse_networks(text: &str) -> Result<Vec<WlanNetwork>, ()> {
    let mut networks: Vec<WlanNetwork> = Vec::new();
    let mut current: Option<usize> = None;
    for line in text.lines() {
        if let Some(raw) = ssid_line(line) {
            current = None;
            let raw = clean(raw, NETSH_TEXT_MAX);
            if raw.is_empty() {
                continue;
            }
            let ssid = clean(&decode_hex_ssid(&raw), WLAN_SSID_TEXT_MAX);
            if let Some(at) = networks.iter().position(|network| network.ssid == ssid) {
                current = Some(at);
            } else if networks.len() < WLAN_LIST_CAP {
                networks.push(WlanNetwork {
                    ssid,
                    ..Default::default()
                });
                current = Some(networks.len() - 1);
            }
        } else if let (Some(at), Some((key, value))) = (current, key_value(line)) {
            match key {
                "Authentication" => {
                    if networks[at].auth.is_none() {
                        networks[at].auth = Some(clean(value, NETSH_TEXT_MAX));
                    }
                }
                "Signal" => {
                    if let Some(percent) = percent(value) {
                        networks[at].signal_percent = Some(
                            networks[at]
                                .signal_percent
                                .map_or(percent, |old| old.max(percent)),
                        );
                    }
                }
                _ => {}
            }
        }
    }
    if networks.is_empty() && !understood(text, &["networks currently visible"]) {
        return Err(());
    }
    Ok(networks)
}

/// The name of a `SSID <number> : <name>` line, if the line is one.
fn ssid_line(line: &str) -> Option<&str> {
    let rest = line.trim_start().strip_prefix("SSID ")?;
    let (index, name) = rest.split_once(':')?;
    let index = index.trim_end();
    if index.is_empty() || !index.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(name)
}

/// `43%` as 43.
fn percent(value: &str) -> Option<u8> {
    value
        .trim()
        .strip_suffix('%')?
        .trim()
        .parse::<u8>()
        .ok()
        .filter(|percent| *percent <= 100)
}

/// Whether netsh itself said that there is nothing to list.
fn understood(text: &str, phrases: &[&str]) -> bool {
    let lower = text.to_lowercase();
    phrases.iter().any(|phrase| lower.contains(phrase))
}

/// A network name netsh printed as hex — it does that for names with
/// characters it cannot print — back to text. Three writings are tried: the
/// name's UTF-8 bytes, its UTF-16 code units, and those units as little-endian
/// bytes. A reading counts only when it is text with a non-ASCII character
/// and no control character, and only ONE reading may have more ASCII
/// characters in it than the rest: that reading is the real name whenever
/// the name has ASCII in it (as nearly every name has). A name that merely
/// looks like hex, or a name that is anyone's guess, stays as it was printed.
fn decode_hex_ssid(name: &str) -> String {
    let Some(bytes) = hex_bytes(name) else {
        return name.to_owned();
    };
    let mut readings: Vec<(usize, String)> = Vec::new();
    if let Ok(text) = String::from_utf8(bytes.clone())
        && readable(&text)
    {
        readings.push((ascii_in(&text), text));
    }
    let pairs = bytes.as_chunks::<2>().0;
    let units: Vec<u16> = pairs.iter().map(|pair| u16::from_be_bytes(*pair)).collect();
    let little: Vec<u16> = pairs.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    for text in [
        String::from_utf16(&units).ok(),
        String::from_utf16(&little).ok(),
    ]
    .into_iter()
    .flatten()
    {
        if readable(&text) {
            readings.push((ascii_in(&text), text));
        }
    }
    readings.sort_by_key(|(ascii, _)| Reverse(*ascii));
    let tied = readings.len() > 1 && readings[0].0 == readings[1].0;
    if readings.is_empty() || tied {
        name.to_owned()
    } else {
        readings.remove(0).1
    }
}

/// A token of hex digits, at least two bytes' worth, as those bytes.
fn hex_bytes(name: &str) -> Option<Vec<u8>> {
    let hex = name.as_bytes();
    if hex.len() < 4 || !hex.len().is_multiple_of(2) || !hex.iter().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    hex.as_chunks::<2>()
        .0
        .iter()
        .map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok())
        .collect()
}

/// A reading is taken only when it is text that is not plain printable ASCII
/// and holds no control character: netsh prints such names as they are, so
/// one that decodes to ASCII is a name that merely looks like hex.
fn readable(text: &str) -> bool {
    !text.is_empty() && !text.is_ascii() && !text.chars().any(char::is_control)
}

fn ascii_in(text: &str) -> usize {
    text.chars().filter(|c| c.is_ascii()).count()
}

/// Wireless interface names this process has seen listed by `netsh wlan show
/// interfaces`. A disabled adapter is not listed there any more, so this is
/// what `wifi on` has left to name it — until the app restarts.
static WLAN_SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// `seen` and `names` as one list without repeats, the latest names last, at
/// most [`WLAN_SEEN_MAX`].
fn merge_known(mut seen: Vec<String>, names: impl Iterator<Item = String>) -> Vec<String> {
    for name in names {
        if !seen.contains(&name) {
            seen.push(name);
        }
    }
    if seen.len() > WLAN_SEEN_MAX {
        seen.drain(..seen.len() - WLAN_SEEN_MAX);
    }
    seen
}

fn remember_wireless(list: &[WlanInterface]) {
    let mut seen = WLAN_SEEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let merged = merge_known(
        seen.clone(),
        list.iter().map(|interface| interface.name.clone()),
    );
    *seen = merged;
}

/// Every wireless interface name this process can vouch for: the ones listed
/// now and the ones remembered.
fn known_wireless_names(listed: &[WlanInterface]) -> Vec<String> {
    let seen = WLAN_SEEN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    merge_known(seen, listed.iter().map(|interface| interface.name.clone()))
}

/// The interface list, read and remembered.
fn wlan_interfaces() -> Result<Vec<WlanInterface>, String> {
    let run = run_netsh(&args_interfaces())?;
    let list =
        parse_interfaces(run.printed()).map_err(|()| unreadable("wlan show interfaces", &run))?;
    remember_wireless(&list);
    Ok(list)
}

/// The interface the status speaks for: the first that is connected,
/// otherwise the first listed.
fn primary_interface(list: &[WlanInterface]) -> Option<&WlanInterface> {
    let first = list.first()?;
    Some(
        list.iter()
            .find(|interface| interface.state == "connected")
            .unwrap_or(first),
    )
}

/// The interface a connect or a disconnect has to name: netsh requires it
/// when two or more wireless interfaces exist (its own usage text says so).
/// The one that is connected comes first, otherwise the first listed;
/// `None` when there is only one interface.
fn interface_arg(list: &[WlanInterface]) -> Option<String> {
    if list.len() < 2 {
        return None;
    }
    Some(
        primary_interface(list)
            .map(|interface| interface.name.clone())
            .unwrap_or_default(),
    )
}

/// `{ on, ssid, state, interface }` for an interface list, both names as the
/// model may read them ([`wlan_name_text`]).
fn wlan_status_json(list: &[WlanInterface]) -> Value {
    let primary = primary_interface(list);
    json!({
        "on": !list.is_empty(),
        "ssid": primary
            .and_then(|interface| interface.ssid.as_deref())
            .map(|ssid| wlan_name_text(ssid, WLAN_SSID_TEXT_MAX)),
        "state": primary.map(|interface| interface.state.as_str()).unwrap_or("none"),
        "interface": primary
            .map(|interface| wlan_name_text(&interface.name, WLAN_IFACE_TEXT_MAX)),
    })
}

/// What a connect or a disconnect reports next to the status: the network
/// asked for (`requested`, a connect only), the interface it named
/// (`target`) — both as the model may read them — and netsh's own line.
fn wlan_action_extra(
    requested: Option<&str>,
    target: Option<&str>,
    message: Option<String>,
) -> Value {
    let mut extra = json!({
        "target": target.map(|name| wlan_name_text(name, WLAN_IFACE_TEXT_MAX)),
        "message": message,
    });
    if let Some(ssid) = requested {
        extra["requested"] = json!(wlan_name_text(ssid, WLAN_SSID_TEXT_MAX));
    }
    extra
}

/// The status object of an interface list, with what was done to it.
fn wlan_action_json(action: &str, list: &[WlanInterface], extra: Value) -> String {
    let mut value = wlan_status_json(list);
    if let Some(items) = extra.as_object() {
        for (key, item) in items {
            value[key] = item.clone();
        }
    }
    value["action"] = json!(action);
    value.to_string()
}

/// Re-read the interface list until `done` holds or [`WLAN_SETTLE`] is over
/// — a connect, a disconnect or an interface switch takes a moment to show.
/// The last reading is returned.
fn wlan_settle(done: impl Fn(&[WlanInterface]) -> bool) -> Result<Vec<WlanInterface>, String> {
    let deadline = Instant::now() + WLAN_SETTLE;
    let mut list = wlan_interfaces()?;
    while !done(&list) && Instant::now() < deadline {
        std::thread::sleep(WLAN_POLL);
        list = wlan_interfaces()?;
    }
    Ok(list)
}

fn connected_to(list: &[WlanInterface], ssid: &str) -> bool {
    list.iter()
        .any(|interface| interface.state == "connected" && interface.ssid.as_deref() == Some(ssid))
}

fn args_interfaces() -> Vec<OsString> {
    words(&["wlan", "show", "interfaces"])
}

fn args_networks() -> Vec<OsString> {
    words(&["wlan", "show", "networks", "mode=Bssid"])
}

/// `name=<ssid>` is ONE argument (netsh reads a quoted token whole — a name
/// with spaces stays one value), followed by `interface=` only when one is
/// given.
fn args_connect(ssid: &str, interface: Option<&str>) -> Vec<OsString> {
    let mut args = words(&["wlan", "connect"]);
    args.push(OsString::from(format!("name={ssid}")));
    if let Some(interface) = interface {
        args.push(OsString::from(format!("interface={interface}")));
    }
    args
}

fn args_disconnect(interface: Option<&str>) -> Vec<OsString> {
    let mut args = words(&["wlan", "disconnect"]);
    if let Some(interface) = interface {
        args.push(OsString::from(format!("interface={interface}")));
    }
    args
}

fn args_admin_states() -> Vec<OsString> {
    words(&["interface", "show", "interface"])
}

/// `netsh interface set interface name=<name> admin=ENABLED|DISABLED`.
fn args_set_admin(interface: &str, enable: bool) -> Vec<OsString> {
    let mut args = words(&["interface", "set", "interface"]);
    args.push(OsString::from(format!("name={interface}")));
    args.push(OsString::from(if enable {
        "admin=ENABLED"
    } else {
        "admin=DISABLED"
    }));
    args
}

fn words(items: &[&str]) -> Vec<OsString> {
    items.iter().map(OsString::from).collect()
}

/// A network name as `netsh wlan connect name=` may carry it: 1 to
/// [`SSID_MAX_BYTES`] of UTF-8, no control character and no quote (netsh
/// ends a value at a quote).
fn validate_ssid(ssid: &str) -> Result<String, String> {
    let reason = if ssid.is_empty() {
        "it is empty"
    } else if ssid.len() > SSID_MAX_BYTES {
        "it is longer than 32 bytes"
    } else if ssid.chars().any(char::is_control) {
        "it contains a control character"
    } else if ssid.contains('"') {
        "it contains a quote"
    } else {
        return Ok(ssid.to_owned());
    };
    Err(format!(
        "that network name cannot be used: {reason} — give the network's name as the wifi list shows it, 1 to 32 characters, without quotes"
    ))
}

/// One row of `netsh interface show interface`
/// (`Admin State  State  Type  Interface Name`): whether the interface is
/// disabled, and its name (which may hold spaces).
fn admin_row(line: &str) -> Option<(bool, String)> {
    let line = line.trim();
    let (admin, rest) = line.split_once(char::is_whitespace)?;
    let disabled = match admin.to_ascii_lowercase().as_str() {
        "enabled" => false,
        "disabled" => true,
        // The header, or the rule under it.
        _ => return None,
    };
    let (_state, rest) = rest.trim_start().split_once(char::is_whitespace)?;
    let (_kind, name) = rest.trim_start().split_once(char::is_whitespace)?;
    Some((disabled, clean(name, NETSH_TEXT_MAX)))
}

/// Every interface `netsh interface show interface` lists: whether it is
/// disabled, and its name.
fn interface_admin_states() -> Result<Vec<(bool, String)>, String> {
    let run = run_netsh(&args_admin_states())?;
    if !run.succeeded() {
        return Err(netsh_error("interface show interface", &run));
    }
    let rows: Vec<(bool, String)> = run.printed().lines().filter_map(admin_row).collect();
    if rows.is_empty() {
        return Err(unreadable("interface show interface", &run));
    }
    Ok(rows)
}

fn wlan_networks() -> Result<String, String> {
    let run = run_netsh(&args_networks())?;
    let networks =
        parse_networks(run.printed()).map_err(|()| unreadable("wlan show networks", &run))?;
    Ok(wlan_networks_json(&networks))
}

/// The network list as the model reads it: one `{ ssid, signal_percent, auth }`
/// per network, every name as [`wlan_name_text`] makes it.
fn wlan_networks_json(networks: &[WlanNetwork]) -> String {
    let rows: Vec<Value> = networks
        .iter()
        .map(|network| {
            json!({
                "ssid": wlan_name_text(&network.ssid, WLAN_SSID_TEXT_MAX),
                "signal_percent": network.signal_percent,
                "auth": network.auth,
            })
        })
        .collect();
    Value::Array(rows).to_string()
}

fn wlan_connect(ssid: Option<&str>) -> Result<String, String> {
    let Some(ssid) = ssid else {
        return Err(
            "wifi connect needs the network's name — take it from the wifi list".to_owned(),
        );
    };
    let ssid = validate_ssid(ssid)?;
    let before = wlan_interfaces()?;
    if before.is_empty() {
        return Err(NO_WLAN.to_owned());
    }
    let target = interface_arg(&before);
    let run = run_netsh(&args_connect(&ssid, target.as_deref()))?;
    if !run.succeeded() {
        let mut reason = netsh_error("wlan connect", &run);
        if reason.to_ascii_lowercase().contains("profile") {
            reason.push_str(
                " — the network must have been joined on this machine before (a saved profile is required); this tool cannot join a new network or enter its password",
            );
        }
        return Err(reason);
    }
    let after = wlan_settle(|list| connected_to(list, &ssid))?;
    Ok(wlan_action_json(
        "connect",
        &after,
        wlan_action_extra(Some(&ssid), target.as_deref(), run.first_line()),
    ))
}

fn wlan_disconnect() -> Result<String, String> {
    let before = wlan_interfaces()?;
    if before.is_empty() {
        return Err(NO_WLAN.to_owned());
    }
    // The same guard as for switching the adapter off (a final security
    // review note, 2026-12-20: leaving the network was not guarded): on a
    // machine whose only way onto the network is Wi-Fi, leaving the network
    // cuts it off just the same. Nothing joined: there is nothing to leave.
    if before
        .iter()
        .any(|interface| interface.state == "connected")
    {
        radio_may_go_off(link_rows(), RadioLink::Wireless).map_err(|reason| {
            if reason == WLAN_ONLY_CONNECTION {
                WLAN_ONLY_NETWORK.to_owned()
            } else {
                reason
            }
        })?;
    }
    let target = interface_arg(&before);
    let run = run_netsh(&args_disconnect(target.as_deref()))?;
    if !run.succeeded() {
        return Err(netsh_error("wlan disconnect", &run));
    }
    let after = wlan_settle(|list| list.iter().all(|interface| interface.state != "connected"))?;
    Ok(wlan_action_json(
        "disconnect",
        &after,
        wlan_action_extra(None, target.as_deref(), run.first_line()),
    ))
}

/// Enable or disable the wireless interface(s) through their adapter
/// (`netsh interface set interface`), then report the interface list as it
/// is afterwards. `Off` acts on every listed interface — and only when
/// [`radio_off_allowed`] says so, which is never while Wi-Fi is the machine's
/// only connection. A disabled adapter is no longer listed, so `On` acts on
/// the interfaces this process remembers that `netsh interface show
/// interface` now shows as disabled.
fn wlan_radio(on: bool) -> Result<String, String> {
    let listed = wlan_interfaces()?;
    let targets: Vec<String> = if on {
        let disabled: Vec<String> = interface_admin_states()?
            .into_iter()
            .filter(|(disabled, _)| *disabled)
            .map(|(_, name)| name)
            .collect();
        let mut known = known_wireless_names(&listed);
        known.retain(|name| disabled.contains(name));
        if known.is_empty() {
            return Err(if listed.is_empty() {
                WLAN_NONE_KNOWN
            } else {
                WLAN_ALREADY_ENABLED
            }
            .to_owned());
        }
        known
    } else {
        if listed.is_empty() {
            return Err(NO_WLAN.to_owned());
        }
        // Before anything is disabled: unless another real connection would
        // carry this machine on, Wi-Fi stays on — nobody could turn it back
        // on from here. A table that could not be read refuses as well.
        radio_may_go_off(link_rows(), RadioLink::Wireless)?;
        listed
            .iter()
            .map(|interface| interface.name.clone())
            .collect()
    };
    let mut outcomes: Vec<Value> = Vec::new();
    for name in &targets {
        let run = run_netsh(&args_set_admin(name, on));
        // The interface goes into the result under its name, as the model may
        // read it.
        let name = wlan_name_text(name, WLAN_IFACE_TEXT_MAX);
        let outcome = match run {
            Ok(run) if run.succeeded() => json!({ "name": name, "ok": true }),
            Ok(run) => json!({
                "name": name,
                "ok": false,
                "error": netsh_error("interface set interface", &run),
            }),
            Err(reason) => json!({ "name": name, "ok": false, "error": reason }),
        };
        outcomes.push(outcome);
    }
    if outcomes
        .iter()
        .all(|outcome| outcome["ok"] == Value::Bool(false))
    {
        return Err(format!(
            "the wireless interface(s) could not be {}: {}",
            if on { "enabled" } else { "disabled" },
            outcomes[0]["error"].as_str().unwrap_or("Windows refused")
        ));
    }
    let after = wlan_settle(|list| {
        if on {
            !list.is_empty()
        } else {
            list.is_empty()
        }
    })?;
    let mut extra = json!({ "interfaces": outcomes });
    if !on {
        extra["note"] = json!(WLAN_OFF_NOTE);
    }
    Ok(wlan_action_json(
        if on { "on" } else { "off" },
        &after,
        extra,
    ))
}

/// The Wi-Fi tool. `Ok` is compact JSON: the interface status for `Status`,
/// the network list for `List`, and for every action what was done and the
/// status as it is afterwards.
pub fn wifi(action: Wifi, ssid: Option<&str>) -> Result<String, String> {
    match action {
        Wifi::Status => {
            let list = wlan_interfaces()?;
            Ok(wlan_status_json(&list).to_string())
        }
        Wifi::List => wlan_networks(),
        Wifi::Connect => wlan_connect(ssid),
        Wifi::Disconnect => wlan_disconnect(),
        Wifi::On | Wifi::Off => wlan_radio(action == Wifi::On),
    }
}

// ---------------------------------------------------------------------------
// interfaces (Windows' own table)
// ---------------------------------------------------------------------------
//
// Whether a radio may be switched off is decided over this table, not over
// netsh's: netsh's `Type` column says "Dedicated" for a virtual adapter as
// well as for an Ethernet port, and a virtual adapter is "connected" to a
// switch of this machine that leads nowhere. Windows' own table says which
// interface is hardware.

/// Most rows this module reads from Windows' interface table. A count
/// beyond it is not a table to read but a damaged one.
const IF_ROWS_MAX: usize = 4096;
/// The one bit of a row's flags that marks a hardware interface — an adapter
/// that exists in hardware, not a virtual one. Windows packs eight one-bit
/// flags into that byte, in the order of its header (`netioapi.h`):
/// `HardwareInterface, FilterInterface, ConnectorPresent, NotAuthenticated,
/// NotMediaConnected, Paused, LowPower, EndPointInterface`; MSVC allocates
/// one-bit fields from the lowest bit up, so this is bit 0. Measured on this
/// machine (`live_interface_table`): the adapters that exist in hardware
/// are exactly the rows with this bit, and the filter interfaces carry the
/// next one, `FilterInterface`.
const HARDWARE_INTERFACE_BIT: u8 = 1;
/// An interface of the Bluetooth kind by the number IANA's ifType registry
/// gives it. Neither the Windows SDK's `ipifcons.h` nor the `windows` crate
/// has a constant for it. Measured on this machine, its Bluetooth network
/// adapters do not carry that number: they are of type Ethernet (6) and are
/// told apart by their physical medium, `NdisPhysicalMediumBluetooth`. A row
/// is therefore of the Bluetooth kind on either mark. Neither was verified
/// on a machine whose Bluetooth carries a connection.
const IF_TYPE_BLUETOOTH: u32 = 289;

/// One interface as the guards see it: plain marks, read once from the
/// interface's values, so that the decision over the rows can be tested
/// without reading the system. It carries no name: no guard looks at one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct LinkRow {
    /// Windows marks it a hardware interface, not a virtual one.
    hardware: bool,
    /// An 802.11 interface, or one on a native 802.11 medium.
    wireless: bool,
    /// A Bluetooth network interface.
    bluetooth: bool,
    /// A software loopback, or a tunnel.
    loopback_or_tunnel: bool,
    /// Enabled, and Windows says it is up.
    up: bool,
    /// Traffic for anywhere would go through it: it has an address that can
    /// reach past its own link, and a default route — as Windows' address
    /// and route tables say, not the interface's own values. Set by
    /// [`link_rows`]; `link_row` alone leaves it unset.
    routed: bool,
}

/// The plain row the guards decide over, from one interface's values:
/// `kind` is its IANA ifType, `flags` its eight one-bit flags, `oper_status`
/// and `admin_status` its two states, `medium` its physical medium. Whether
/// it carries a route is read from other tables ([`link_rows`]).
fn link_row(kind: u32, flags: u8, oper_status: i32, admin_status: i32, medium: i32) -> LinkRow {
    LinkRow {
        hardware: flags & HARDWARE_INTERFACE_BIT != 0,
        wireless: kind == IF_TYPE_IEEE80211 || medium == NdisPhysicalMediumNative802_11.0,
        bluetooth: kind == IF_TYPE_BLUETOOTH || medium == NdisPhysicalMediumBluetooth.0,
        loopback_or_tunnel: kind == IF_TYPE_SOFTWARE_LOOPBACK || kind == IF_TYPE_TUNNEL,
        // "Up" is the interface's own operational state (RFC 2863's
        // ifOperStatus), the one the IP stack goes by: "down" for an adapter
        // with its cable out, "not present" for a disabled one, and "up"
        // only for an interface that passes packets. The media state says as
        // much for an Ethernet port, but is "unknown" for an interface that
        // has no medium to connect.
        up: admin_status == NET_IF_ADMIN_STATUS_UP.0 && oper_status == IfOperStatusUp.0,
        routed: false,
    }
}

/// One interface of Windows' table as the guards see it — or an error when
/// its name cannot be read exactly (it is not a NUL-terminated UTF-16
/// string): a row that cannot be read is not trusted, and the table is
/// refused with it.
fn link_row_of(row: &MIB_IF_ROW2) -> Result<LinkRow, String> {
    wide_strict(&row.Alias)
        .ok_or_else(|| "a name in Windows' interface table could not be read".to_owned())?;
    Ok(link_row(
        row.Type,
        row.InterfaceAndOperStatusFlags._bitfield,
        row.OperStatus.0,
        row.AdminStatus.0,
        row.PhysicalMediumType.0,
    ))
}

/// Windows' interface table, released where it goes out of scope. It is made
/// only after `GetIfTable2` handed the table out, so every path away from a
/// successful read frees the table exactly once.
struct InterfaceTable(*mut MIB_IF_TABLE2);

impl Drop for InterfaceTable {
    fn drop(&mut self) {
        // SAFETY: the pointer is the table `GetIfTable2` allocated and set
        // on success; `FreeMibTable` is the call that releases such a table,
        // and this is the only place it is made.
        unsafe { FreeMibTable(self.0.cast()) }
    }
}

/// Windows' interface table read once: `row` is made for every interface in
/// it, in Windows' order. An error says the table could not be read — the
/// call failed, its count is not one to read, or `row` refused an interface
/// — and whatever needed the table is refused then.
fn read_interfaces<T>(row: impl Fn(&MIB_IF_ROW2) -> Result<T, String>) -> Result<Vec<T>, String> {
    let mut table: *mut MIB_IF_TABLE2 = std::ptr::null_mut();
    // SAFETY: a valid out-pointer; a failed call allocates nothing, and
    // `table` is not read after one.
    let code = unsafe { GetIfTable2(&mut table) };
    if code != ERROR_SUCCESS {
        return Err(format!(
            "Windows' interface table could not be read (Windows error {})",
            code.0
        ));
    }
    if table.is_null() {
        return Err("Windows' interface table came back without a table".to_owned());
    }
    let table = InterfaceTable(table);
    // SAFETY: the pointer was set by the call that succeeded above and
    // stays allocated until the guard frees it — after this function's last
    // read of it. Only the count is read here, through the pointer: no
    // reference to the whole table is formed, for a table of no rows may be
    // allocated as its count alone (a final review note, 2026-12-20).
    let count = unsafe { std::ptr::addr_of!((*table.0).NumEntries).read() } as usize;
    if count > IF_ROWS_MAX {
        return Err("Windows' interface table has more rows than this build reads".to_owned());
    }
    if count == 0 {
        return Ok(Vec::new());
    }
    // SAFETY: the table has `count` rows of at least one from its first —
    // `NumEntries` says so, and the allocation holds them — and it is still
    // allocated. The address of the first row is read through the pointer
    // for the same reason as the count.
    let entries: &[MIB_IF_ROW2] = unsafe {
        std::slice::from_raw_parts(
            std::ptr::addr_of!((*table.0).Table).cast::<MIB_IF_ROW2>(),
            count,
        )
    };
    entries.iter().map(row).collect()
}

/// An interface's LUID: the number Windows knows an interface instance by,
/// the same in the interface table, the address table and the route table.
fn luid_of(luid: &NET_LUID_LH) -> u64 {
    // SAFETY: the union holds one 64-bit number, laid out the same in both
    // of its arms; the number is read whole.
    unsafe { luid.Value }
}

/// A table Windows' helper library allocated — the addresses, the routes —
/// released where it goes out of scope, as `InterfaceTable`. It is made only
/// after the call that hands the table out succeeded.
struct HelperTable<T>(*mut T);

impl<T> Drop for HelperTable<T> {
    fn drop(&mut self) {
        // SAFETY: the pointer is a table a `Get…Table` call allocated and
        // set on success — the only case in which this is made — and
        // `FreeMibTable` is the call that releases such a table.
        unsafe { FreeMibTable(self.0.cast()) }
    }
}

/// Most rows read from the address table and from the route table. A machine
/// has a few dozen of each; far beyond that is not a table to read but a
/// damaged one.
const HELPER_ROWS_MAX: usize = 16_384;

/// One of those two tables, read once: `fetch` is the call that hands the
/// table out, `rows` reads its count and its first row's address through the
/// pointer, and `use_rows` sees the rows while the table is still allocated.
/// An error — the call failed, or the count is not one to read — says so in
/// the words of `unreadable`, and whatever needed the table is refused then.
fn with_helper_table<T, R, Out>(
    fetch: impl FnOnce(*mut *mut T) -> WIN32_ERROR,
    rows: impl FnOnce(*const T) -> (usize, *const R),
    unreadable: &str,
    use_rows: impl FnOnce(&[R]) -> Out,
) -> Result<Out, String> {
    let mut table: *mut T = std::ptr::null_mut();
    // The call fills `table` only when it succeeds (a failed one allocates
    // nothing); it is not read after a failure.
    let code = fetch(&mut table);
    if code != ERROR_SUCCESS {
        return Err(format!("{unreadable} (Windows error {})", code.0));
    }
    if table.is_null() {
        return Err(format!("{unreadable}: Windows gave no table"));
    }
    let table = HelperTable(table);
    // The pointer was set by the call that succeeded, and the table stays
    // allocated until the guard frees it — after `use_rows` has returned.
    // `rows` reads the count and the first row's address through the
    // pointer, as in `read_interfaces`: no reference to the whole table is
    // formed.
    let (count, first) = rows(table.0);
    if count > HELPER_ROWS_MAX {
        return Err(format!("{unreadable}: more rows than this build reads"));
    }
    let entries: &[R] = if count == 0 {
        &[]
    } else {
        // SAFETY: the table holds `count` rows of at least one from `first`
        // — its count says so — and is still allocated.
        unsafe { std::slice::from_raw_parts(first, count) }
    };
    Ok(use_rows(entries))
}

/// An address as Windows keeps it in those tables: how many bytes it has —
/// 4, 16, or 0 for a family this build does not read — and the bytes, in
/// network order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Address {
    len: usize,
    bytes: [u8; 16],
}

/// Windows' address-family numbers, the first two bytes of every one of its
/// address structures: `AF_INET` and `AF_INET6`.
const FAMILY_IPV4: u16 = 2;
const FAMILY_IPV6: u16 = 23;

// The address of a row of either table is read as 28 bytes: the union is as
// long as its IPv6 side (family, port, flow label, 16 address bytes, scope).
const _: () = assert!(std::mem::size_of::<SOCKADDR_INET>() == 28);

/// The address a row holds, read as bytes: the family comes first; the IPv4
/// address is at byte 4 (after the port), the IPv6 one at byte 8 (after the
/// port and the flow label).
fn address_of(held: *const SOCKADDR_INET) -> Address {
    // SAFETY: `held` is the address field of a row in a table that is still
    // allocated (the caller is inside `with_helper_table`), and it is read
    // as its bytes — nothing but bytes.
    let raw = unsafe { std::ptr::read_unaligned(held.cast::<[u8; 28]>()) };
    let mut bytes = [0u8; 16];
    let len = match u16::from_le_bytes([raw[0], raw[1]]) {
        FAMILY_IPV4 => {
            bytes[..4].copy_from_slice(&raw[4..8]);
            4
        }
        FAMILY_IPV6 => {
            bytes.copy_from_slice(&raw[8..24]);
            16
        }
        _ => 0,
    };
    Address { len, bytes }
}

/// The states Windows leaves an address in while it is still finding out
/// whether another machine has it, or has found one that has (`NL_DAD_STATE`:
/// 0 invalid, 1 tentative, 2 duplicate).
const DAD_STATE_UNUSABLE: [i32; 3] = [0, 1, 2];

/// Whether a unicast address can carry traffic past its own link: one
/// Windows has finished checking (`dad_state`), that is not the unspecified
/// address, not loopback, and not link-local — the address Windows makes up
/// for itself (169.254.x.x, fe80::) when nobody answers, which reaches the
/// cable and no further. An IPv6 unique-local address counts here: whether
/// it leads anywhere is the route table's to say.
fn is_usable_address(address: Address, dad_state: i32) -> bool {
    if DAD_STATE_UNUSABLE.contains(&dad_state) {
        return false;
    }
    let bytes = &address.bytes[..address.len];
    match address.len {
        4 => {
            let (first, second) = (bytes[0], bytes[1]);
            !(bytes == [0, 0, 0, 0]) && first != 127 && !(first == 169 && second == 254)
        }
        16 => {
            let loopback = bytes[..15].iter().all(|&byte| byte == 0) && bytes[15] == 1;
            let link_local = bytes[0] == 0xfe && bytes[1] & 0xc0 == 0x80;
            !bytes.iter().all(|&byte| byte == 0) && !loopback && !link_local
        }
        _ => false,
    }
}

/// Whether a route's destination is "everywhere" — the default route,
/// `0.0.0.0/0` or `::/0`, the one traffic to the internet goes by.
fn is_default_prefix(destination: Address, prefix_length: u8) -> bool {
    prefix_length == 0
        && destination.len > 0
        && destination.bytes[..destination.len]
            .iter()
            .all(|&byte| byte == 0)
}

/// The interfaces that have an address able to carry traffic past their own
/// link, by LUID.
fn interfaces_with_an_address() -> Result<Vec<u64>, String> {
    with_helper_table(
        |table| unsafe { GetUnicastIpAddressTable(AF_UNSPEC, table) },
        |table| unsafe {
            (
                std::ptr::addr_of!((*table).NumEntries).read() as usize,
                std::ptr::addr_of!((*table).Table).cast::<MIB_UNICASTIPADDRESS_ROW>(),
            )
        },
        "Windows' table of interface addresses could not be read",
        |rows| {
            rows.iter()
                .filter(|row| {
                    // The row is in the table `with_helper_table` keeps
                    // allocated for as long as this runs.
                    let address = address_of(std::ptr::addr_of!(row.Address));
                    is_usable_address(address, row.DadState.0)
                })
                .map(|row| luid_of(&row.InterfaceLuid))
                .collect()
        },
    )
}

/// The interfaces a default route goes through, by LUID: the ones traffic to
/// anywhere is sent by.
fn interfaces_with_a_default_route() -> Result<Vec<u64>, String> {
    with_helper_table(
        |table| unsafe { GetIpForwardTable2(AF_UNSPEC, table) },
        |table| unsafe {
            (
                std::ptr::addr_of!((*table).NumEntries).read() as usize,
                std::ptr::addr_of!((*table).Table).cast::<MIB_IPFORWARD_ROW2>(),
            )
        },
        "Windows' table of routes could not be read",
        |rows| {
            rows.iter()
                .filter(|row| {
                    let destination = address_of(std::ptr::addr_of!(row.DestinationPrefix.Prefix));
                    is_default_prefix(destination, row.DestinationPrefix.PrefixLength)
                })
                .map(|row| luid_of(&row.InterfaceLuid))
                .collect()
        },
    )
}

/// Every interface as the guards see them, each with whether traffic for
/// anywhere would go through it. All three tables are read before any row is
/// answered, and one that cannot be read refuses the whole thing: an
/// interface whose routing is unknown is no connection.
fn link_rows() -> Result<Vec<LinkRow>, String> {
    let rows =
        read_interfaces(|row| link_row_of(row).map(|link| (luid_of(&row.InterfaceLuid), link)))?;
    let addressed = interfaces_with_an_address()?;
    let default_routed = interfaces_with_a_default_route()?;
    Ok(rows
        .into_iter()
        .map(|(luid, mut link)| {
            link.routed = addressed.contains(&luid) && default_routed.contains(&luid);
            link
        })
        .collect())
}

/// The kind of interface a guard leaves out of the count: the one the radio
/// about to be switched off provides.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RadioLink {
    /// Wi-Fi.
    Wireless,
    /// Bluetooth.
    Bluetooth,
}

impl RadioLink {
    /// How a refusal names the radio.
    fn name(self) -> &'static str {
        match self {
            Self::Wireless => "Wi-Fi",
            Self::Bluetooth => "Bluetooth",
        }
    }

    /// What is switched off.
    fn thing(self) -> &'static str {
        match self {
            Self::Wireless => "adapter",
            Self::Bluetooth => "radio",
        }
    }
}

/// Whether a radio of kind `switched_off` may be switched off, decided over
/// the interfaces Windows lists: only when another real connection would
/// carry this machine on. A row is such a connection when it is hardware,
/// is not of the kind being switched off, is neither a loopback nor a
/// tunnel, is up — and has a route to everywhere: an address that reaches
/// past its own link and a default route ([`LinkRow::routed`]). "Up" alone
/// is link state: a cable to a switch or a VLAN that leads nowhere is up
/// (the owner asked for the route to be checked, 2026-12-20). Nothing else
/// counts — no name, no type word: a virtual adapter is "up" to a switch of
/// this machine and leads nowhere. No rows means nothing is known, so it is
/// refused.
fn radio_off_allowed(rows: &[LinkRow], switched_off: RadioLink) -> bool {
    // Both closures capture nothing, so the match is one function either
    // way (said so: it reads as if each arm were its own type).
    let of_the_kind: fn(&LinkRow) -> bool = match switched_off {
        RadioLink::Wireless => |row: &LinkRow| row.wireless,
        RadioLink::Bluetooth => |row: &LinkRow| row.bluetooth,
    };
    rows.iter().any(|row| {
        row.hardware && !of_the_kind(row) && !row.loopback_or_tunnel && row.up && row.routed
    })
}

/// The guard itself, as both radio tools ask it before anything is switched
/// off or left: `Ok(())` when the radio may go off, `Err` with the refusal
/// when it may not. A table that could not be read, or that came back with
/// no row at all (no Windows has none — so nothing is known), refuses: it
/// could not be checked. For Bluetooth there is one more way to be let
/// through: a table with no Bluetooth interface says the machine cannot be
/// reached over Bluetooth, so there is nothing to guard — but only when the
/// table has rows to say so.
fn radio_may_go_off(
    rows: Result<Vec<LinkRow>, String>,
    switched_off: RadioLink,
) -> Result<(), String> {
    let rows = rows.map_err(|reason| radio_off_unchecked(switched_off, &reason))?;
    if rows.is_empty() {
        return Err(radio_off_unchecked(
            switched_off,
            "Windows' table of network interfaces came back with none",
        ));
    }
    let guarded = match switched_off {
        RadioLink::Wireless => true,
        RadioLink::Bluetooth => rows.iter().any(|row| row.bluetooth),
    };
    if guarded && !radio_off_allowed(&rows, switched_off) {
        return Err(match switched_off {
            RadioLink::Wireless => WLAN_ONLY_CONNECTION,
            RadioLink::Bluetooth => BLUETOOTH_ONLY_CONNECTION,
        }
        .to_owned());
    }
    Ok(())
}

/// [`WLAN_ONLY_CONNECTION`] for leaving the network rather than switching
/// the adapter off: the machine would be just as cut off.
const WLAN_ONLY_NETWORK: &str = "not done: Wi-Fi is this machine's only way onto the network; leaving the network would cut this machine off from the person and from the account's other machines, and only someone at the machine could join it again — do not leave the network by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine. To change networks, use connect — it needs no disconnect first";

/// The refusal when Windows' interface table could not be read, so it could
/// not be checked whether a radio carries this machine's only connection.
/// A refusal too, for the same reason — and in the guard's word, so that the
/// model is not sent looking for another way to switch it off. It says what
/// is known: not that the radio is the only connection, but that nobody
/// checked.
fn radio_off_unchecked(kind: RadioLink, reason: &str) -> String {
    format!(
        "not done: it could not be checked whether {} carries this machine's only connection ({reason}); turning it off could cut this machine off from the person and from the account's other machines, and only someone at the machine could turn it back on — do not switch the {} off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine",
        kind.name(),
        kind.thing()
    )
}

// ---------------------------------------------------------------------------
// Bluetooth (Windows.Devices.Radios)
// ---------------------------------------------------------------------------

/// How long the agent thread waits for the radio API before it cancels the
/// call: the API has no timeout of its own, and a consent prompt can wait on
/// a person.
const RADIO_WAIT: Duration = Duration::from_secs(30);
/// How long a timed-out call gives its own cancel thread to be done before
/// it returns.
const RADIO_CANCEL_WAIT: Duration = Duration::from_secs(2);
const RADIO_CANCEL_POLL: Duration = Duration::from_millis(1);
/// Most radios read from the system's list.
const RADIO_LIST_CAP: u32 = 32;
/// `bluetooth off` while Bluetooth is this machine's only connection, in the
/// words of [`WLAN_ONLY_CONNECTION`].
const BLUETOOTH_ONLY_CONNECTION: &str = "not done: Bluetooth is this machine's only way onto the network; turning it off would cut this machine off from the person and from the account's other machines, and only someone at the machine could turn it back on — do not switch the radio off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine";

/// The means to cancel one pending radio operation. It holds a COM
/// reference, so it exists only on threads with COM initialized, in the
/// apartment the radio thread keeps alive (see [`radio_thread`]).
type Cancel = Box<dyn FnOnce() + Send>;

/// The operation the radio thread is blocked on, if any: which job it
/// belongs to, and how to cancel it.
type Pending = Arc<Mutex<(u64, Option<Cancel>)>>;

/// One request to the radio thread.
struct RadioRequest {
    job: u64,
    wanted: Option<RadioState>,
    /// Set by the caller on its way out of a timed-out wait. A request that
    /// is still queued then is never run: one the model was told was
    /// cancelled must not switch the radio later.
    withdrawn: Arc<AtomicBool>,
    reply: mpsc::Sender<Result<RadioOutcome, String>>,
}

/// The machine's radios, read and switched by one thread for the whole
/// process, made on first use.
struct RadioService {
    requests: mpsc::Sender<RadioRequest>,
    pending: Pending,
    next_job: AtomicU64,
}

static RADIO_SERVICE: OnceLock<RadioService> = OnceLock::new();

/// What the radio thread read, as plain values: the agent thread never
/// holds a radio object.
#[derive(Debug, Clone, PartialEq, Eq)]
struct RadioOutcome {
    /// Each Bluetooth radio's state before, and after, the change.
    before: Vec<RadioState>,
    after: Vec<RadioState>,
    /// What `SetStateAsync` answered per radio (`None`: the call failed).
    access: Vec<Option<RadioAccessStatus>>,
    /// Why a `SetStateAsync` call failed, per failing radio.
    errors: Vec<String>,
}

/// COM initialized on the calling thread (the multithreaded apartment, which
/// the radio calls need) for as long as this lives. The radio thread keeps
/// it for the life of the process.
struct ComApartment;

impl ComApartment {
    fn enter() -> Result<Self, String> {
        // SAFETY: no reserved parameter; the call initializes COM for the
        // calling thread only.
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result.is_err() {
            return Err("the Windows radio API could not be initialized on its thread".to_owned());
        }
        Ok(Self)
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        // SAFETY: balances the CoInitializeEx that succeeded above, on the
        // same thread.
        unsafe { CoUninitialize() }
    }
}

/// The Bluetooth tool. `Status` answers `{ present, state }`; `On` and `Off`
/// ask the Bluetooth radio to switch (no `RequestAccessAsync`: that needs a
/// package identity this app does not have) and report the state as it is
/// afterwards. `Off` passes the guard first that refuses while Bluetooth is
/// this machine's only connection ([`radio_off_allowed`]); `On` needs none.
pub fn bluetooth(action: Radio) -> Result<String, String> {
    let wanted = match action {
        Radio::Status => None,
        Radio::On => Some(RadioState::On),
        Radio::Off => Some(RadioState::Off),
    };
    if action == Radio::Off {
        // Before anything is asked of the radio: unless another real
        // connection would carry this machine on, Bluetooth stays on — a
        // consent prompt may be waiting on the person, and nobody could
        // turn it back on from here. A table that could not be read, or
        // came back empty, refuses as well.
        radio_may_go_off(link_rows(), RadioLink::Bluetooth)?;
    }
    let outcome = radios_with_timeout(wanted)?;
    if action != Radio::Status && outcome.after.is_empty() {
        return Err(
            "there is no Bluetooth radio on this machine — nothing to turn on or off".to_owned(),
        );
    }
    Ok(match action {
        Radio::Status => bluetooth_status_json(&outcome.after),
        Radio::On | Radio::Off => bluetooth_set_json(&outcome),
    })
}

/// "on" when every Bluetooth radio is on, "off" when every one is off or
/// disabled, and "unknown" when there is none, when one is unknown, or when
/// they disagree.
fn bluetooth_state(states: &[RadioState]) -> &'static str {
    let off = |state: &RadioState| *state == RadioState::Off || *state == RadioState::Disabled;
    if states.is_empty() || states.contains(&RadioState::Unknown) {
        "unknown"
    } else if states.iter().all(|state| *state == RadioState::On) {
        "on"
    } else if states.iter().all(off) {
        "off"
    } else {
        "unknown"
    }
}

fn bluetooth_status_json(states: &[RadioState]) -> String {
    json!({ "present": !states.is_empty(), "state": bluetooth_state(states) }).to_string()
}

fn bluetooth_set_json(outcome: &RadioOutcome) -> String {
    json!({
        "present": !outcome.after.is_empty(),
        "state": bluetooth_state(&outcome.after),
        "access": outcome.access.iter().map(|access| access_name(*access)).collect::<Vec<Value>>(),
        "changed": outcome.before != outcome.after,
        "errors": outcome.errors,
    })
    .to_string()
}

fn access_name(access: Option<RadioAccessStatus>) -> Value {
    let name = match access {
        Some(status) if status == RadioAccessStatus::Allowed => "allowed",
        Some(status) if status == RadioAccessStatus::DeniedByUser => "denied_by_user",
        Some(status) if status == RadioAccessStatus::DeniedBySystem => "denied_by_system",
        Some(status) if status == RadioAccessStatus::Unspecified => "unspecified",
        Some(_) => "other",
        None => return Value::Null,
    };
    json!(name)
}

/// The process's radio thread, started on first use.
fn radio_service() -> Result<&'static RadioService, String> {
    if let Some(service) = RADIO_SERVICE.get() {
        return Ok(service);
    }
    let (requests, incoming) = mpsc::channel::<RadioRequest>();
    let pending: Pending = Arc::new(Mutex::new((0, None)));
    std::thread::Builder::new()
        .name("agent-bluetooth-radio".into())
        .spawn({
            let pending = Arc::clone(&pending);
            move || radio_thread(incoming, pending)
        })
        .map_err(|_| "the Bluetooth radio thread could not be started".to_owned())?;
    // A thread that could not be started is not remembered: the next call
    // tries again.
    let _ = RADIO_SERVICE.set(RadioService {
        requests,
        pending,
        next_job: AtomicU64::new(1),
    });
    // Callers racing to be first all end up with the service that was stored.
    RADIO_SERVICE
        .get()
        .ok_or_else(|| "the Bluetooth radio thread could not be started".to_owned())
}

/// The radio thread: COM initialized once, for the life of the process, and
/// never released. Every radio object is made and released here, and this
/// thread keeps the apartment they live in alive. A COM object released on a
/// thread without COM, or after the last thread of its apartment has left,
/// is an access violation — both were met live by earlier versions of this
/// call.
fn radio_thread(incoming: mpsc::Receiver<RadioRequest>, pending: Pending) {
    let Ok(_apartment) = ComApartment::enter() else {
        // Nothing can be served then: every request fails to send, and the
        // caller says so.
        return;
    };
    answer_requests(&pending, incoming, |request| {
        read_or_set_radios(request.wanted, request.job, &pending, &request.withdrawn)
    })
}

/// The radio thread's work: every request answered in turn, on the calling
/// thread. The job is a parameter so that the queue can be tested without a
/// radio. A request whose caller stopped waiting is skipped before it
/// starts — it is not run later, when nobody is left to read the answer. A
/// panicking job costs that request, not the thread.
fn answer_requests(
    pending: &Pending,
    incoming: mpsc::Receiver<RadioRequest>,
    mut job: impl FnMut(&RadioRequest) -> Result<RadioOutcome, String>,
) {
    for request in incoming {
        if !request_stands(&request.withdrawn) {
            continue;
        }
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(&request)))
            .unwrap_or_else(|_| {
                Err("internal error: the Bluetooth radio thread panicked".to_owned())
            });
        // Before the answer leaves: this job's cancel reference is released
        // here, in the apartment that keeps it valid.
        release_pending(pending, request.job);
        let _ = request.reply.send(outcome);
    }
}

/// Whether the radio thread runs a request: not when its caller set the
/// request's flag on the way out of its wait.
fn request_stands(withdrawn: &AtomicBool) -> bool {
    !withdrawn.load(Ordering::Acquire)
}

/// What a job answers that found its request withdrawn on the way: nobody
/// is waiting for it — the caller said "cancelled" — so it says why it
/// stopped, and switched nothing.
const WITHDRAWN: &str = "not done: the request was cancelled before the radio was asked to switch";

/// [`read_or_set_radios`], waited for at most [`RADIO_WAIT`]. On a timeout
/// the request is withdrawn — so that it is never run if it is still queued —
/// and the running job's pending operation is cancelled from a short-lived
/// thread with COM initialized: the radio thread is blocked on that
/// operation and cannot do it itself.
fn radios_with_timeout(wanted: Option<RadioState>) -> Result<RadioOutcome, String> {
    let service = radio_service()?;
    let job = service.next_job.fetch_add(1, Ordering::Relaxed);
    let withdrawn = Arc::new(AtomicBool::new(false));
    let (reply, answer) = mpsc::channel();
    service
        .requests
        .send(RadioRequest {
            job,
            wanted,
            withdrawn: Arc::clone(&withdrawn),
            reply,
        })
        .map_err(|_| "the Bluetooth radio thread is not running".to_owned())?;
    match answer.recv_timeout(RADIO_WAIT) {
        Ok(outcome) => outcome,
        Err(mpsc::RecvTimeoutError::Timeout) => {
            // First the request is withdrawn. It may still be queued behind
            // another job; that one would run it minutes later, after this
            // answer said it was cancelled.
            withdrawn.store(true, Ordering::Release);
            // The apartment stays alive whoever waits; the call gives its
            // cancel thread a moment anyway, so that no release is still in
            // flight once it returns.
            wait_finished(cancel_radio_job(&service.pending, job));
            // The job may have finished right at the deadline, before there
            // was anything left to cancel: what it did stands.
            if let Ok(Ok(outcome)) = answer.try_recv() {
                return Ok(outcome);
            }
            Err(format!(
                "the Bluetooth radio did not answer within {} seconds and the request was cancelled — a Windows consent prompt may be waiting for the person; answer it and try again",
                RADIO_WAIT.as_secs()
            ))
        }
        Err(mpsc::RecvTimeoutError::Disconnected) => {
            Err("the Bluetooth radio thread ended without an answer".to_owned())
        }
    }
}

/// Cancel the job's pending operation, if it is still pending. The thread
/// started here takes the reference over and releases it itself; should COM
/// not start there, the reference stays with the radio thread.
fn cancel_radio_job(pending: &Pending, job: u64) -> Option<std::thread::JoinHandle<()>> {
    let pending = Arc::clone(pending);
    // Only an Arc handle moves into the new thread: if it cannot start,
    // nothing COM-owned is dropped here.
    std::thread::Builder::new()
        .name("agent-bluetooth-cancel".into())
        .spawn(move || {
            let Ok(_apartment) = ComApartment::enter() else {
                return;
            };
            let cancel = {
                let mut slot = lock_pending(&pending);
                if slot.0 == job { slot.1.take() } else { None }
            };
            // Called — and so released — on this thread, which is in the
            // apartment the radio thread keeps alive.
            if let Some(cancel) = cancel {
                cancel();
            }
        })
        .ok()
}

/// Wait, at most [`RADIO_CANCEL_WAIT`], for a thread this call started
/// (never `join()` without a bound).
fn wait_finished(thread: Option<std::thread::JoinHandle<()>>) {
    if let Some(thread) = thread {
        let until = Instant::now() + RADIO_CANCEL_WAIT;
        while !thread.is_finished() && Instant::now() < until {
            std::thread::sleep(RADIO_CANCEL_POLL);
        }
        if thread.is_finished() {
            let _ = thread.join();
        }
    }
}

/// Make `cancel` the operation to cancel for `job`. A reference still held
/// from an operation before is released here, on the radio thread.
fn publish(pending: &Pending, job: u64, cancel: impl FnOnce() -> Cancel) {
    *lock_pending(pending) = (job, Some(cancel()));
}

/// Forget the cancel of `job`, releasing its reference on the radio thread.
fn release_pending(pending: &Pending, job: u64) {
    let mut slot = lock_pending(pending);
    if slot.0 == job {
        slot.1 = None;
    }
}

fn lock_pending(pending: &Pending) -> MutexGuard<'_, (u64, Option<Cancel>)> {
    pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Every Bluetooth radio's state, with `wanted` set first when one is given.
/// Runs on the radio thread only. Before it blocks on an operation it
/// publishes, for `job`, the means to cancel that operation.
///
/// The request's flag is asked again between the operation that cannot be
/// cancelled and the ones that can — after the list arrived, and before each
/// radio is asked to switch — and between an ask and its publication. Until
/// then only a published operation could be cancelled, and a caller whose
/// wait ended in one of those gaps was answered "cancelled" while the
/// switch still ran (a final review finding, 2026-12-20). Cancelled means
/// not done.
fn read_or_set_radios(
    wanted: Option<RadioState>,
    job: u64,
    pending: &Pending,
    withdrawn: &AtomicBool,
) -> Result<RadioOutcome, String> {
    let listed = RadioDevice::GetRadiosAsync().map_err(|err| {
        format!(
            "the Windows radio list could not be requested: {}",
            error_text(&err)
        )
    })?;
    publish(pending, job, || {
        Box::new({
            let operation = listed.clone();
            move || {
                let _ = operation.Cancel();
            }
        })
    });
    let radios = listed.join().map_err(|err| {
        format!(
            "the Windows radio list did not arrive: {}",
            error_text(&err)
        )
    })?;
    if !request_stands(withdrawn) {
        return Err(WITHDRAWN.to_owned());
    }
    let count = radios.Size().unwrap_or(0);
    let mut bluetooth = Vec::new();
    for at in 0..count.min(RADIO_LIST_CAP) {
        let radio = radios
            .GetAt(at)
            .map_err(|err| format!("a Windows radio could not be read: {}", error_text(&err)))?;
        if radio
            .Kind()
            .map(|kind| kind == RadioKind::Bluetooth)
            .unwrap_or(false)
        {
            bluetooth.push(radio);
        }
    }
    let before = read_states(&bluetooth)?;
    let mut access = Vec::new();
    let mut errors = Vec::new();
    if let Some(wanted) = wanted {
        for radio in &bluetooth {
            if !request_stands(withdrawn) {
                return Err(WITHDRAWN.to_owned());
            }
            let outcome = radio
                .SetStateAsync(wanted)
                .map_err(|err| {
                    format!(
                        "the Bluetooth radio could not be asked to switch: {}",
                        error_text(&err)
                    )
                })
                .and_then(|operation| {
                    publish(pending, job, || {
                        Box::new({
                            let operation = operation.clone();
                            move || {
                                let _ = operation.Cancel();
                            }
                        })
                    });
                    // Withdrawn between the ask and its publication, when
                    // there was nothing to cancel: cancelled here, by the
                    // thread that asked, and not waited for.
                    if !request_stands(withdrawn) {
                        let _ = operation.Cancel();
                        return Err(WITHDRAWN.to_owned());
                    }
                    operation.join().map_err(|err| error_text(&err))
                });
            match outcome {
                Ok(status) => access.push(Some(status)),
                Err(reason) => {
                    access.push(None);
                    errors.push(reason);
                }
            }
        }
    }
    let after = read_states(&bluetooth)?;
    Ok(RadioOutcome {
        before,
        after,
        access,
        errors,
    })
}

fn read_states(radios: &[RadioDevice]) -> Result<Vec<RadioState>, String> {
    radios
        .iter()
        .map(|radio| {
            radio.State().map_err(|err| {
                format!(
                    "a Bluetooth radio's state could not be read: {}",
                    error_text(&err)
                )
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::Networking::WinSock::{
        ADDRESS_FAMILY, AF_INET, AF_INET6, IpDadStateDeprecated, IpDadStateDuplicate,
        IpDadStateInvalid, IpDadStatePreferred, IpDadStateTentative, SOCKADDR_IN, SOCKADDR_IN6,
    };

    fn os(items: &[&str]) -> Vec<OsString> {
        words(items)
    }

    fn iface(name: &str, state: &str, ssid: Option<&str>) -> WlanInterface {
        WlanInterface {
            name: name.to_owned(),
            state: state.to_owned(),
            ssid: ssid.map(str::to_owned),
        }
    }

    fn row(name: &str, display_name: &str) -> ServiceRow {
        ServiceRow {
            name: name.to_owned(),
            display_name: display_name.to_owned(),
            state: "running",
            start: "auto",
            pid: Some(1),
        }
    }

    // `netsh wlan show interfaces` as this Windows build prints it (made-up
    // names): CRLF lines, four-space blocks, trailing spaces on some values.
    const INTERFACES_TEXT: &str = "\r\nThere are 2 interfaces on the system: \r\n\r\n    Name                   : Wi-Fi\r\n    Description            : Example Wireless Adapter\r\n    GUID                   : 11111111-2222-3333-4444-555555555555\r\n    Physical address       : 02:00:00:00:00:01\r\n    Interface type         : Primary\r\n    State                  : disconnected\r\n\r\n    Name                   : Wi-Fi 2\r\n    Description            : Example Wi-Fi 7 Adapter\r\n    GUID                   : 11111111-2222-3333-4444-666666666666\r\n    Physical address       : 02:00:00:00:00:02\r\n    Interface type         : Primary\r\n    State                  : connected\r\n    SSID                   : Home Network\r\n    AP BSSID               : 02:00:00:00:00:03\r\n    Signal                 : 66% \r\n    Profile                : Home Network \r\n";

    // `netsh wlan show networks mode=Bssid` (made-up names).
    const NETWORKS_TEXT: &str = " \r\nInterface name : Wi-Fi \r\nThere are 4 networks currently visible. \r\n\r\nSSID 1 : Guest\r\n    Network type            : Infrastructure\r\n    Authentication          : Open\r\n    Encryption              : None \r\n    BSSID 1                 : 02:00:00:00:00:01\r\n         Signal             : 13%  \r\n         Radio type         : 802.11ac\r\n    BSSID 2                 : 02:00:00:00:00:02\r\n         Signal             : 41%  \r\n\r\nSSID 2 : Home Network\r\n    Network type            : Infrastructure\r\n    Authentication          : WPA2-Personal\r\n    Encryption              : CCMP \r\n    BSSID 1                 : 02:00:00:00:00:03\r\n         Signal             : 78%  \r\n\r\nSSID 3 : Guest\r\n    Network type            : Infrastructure\r\n    Authentication          : WPA3-SAE\r\n    BSSID 1                 : 02:00:00:00:00:04\r\n         Signal             : 5%  \r\n\r\nSSID 4 : \r\n    Network type            : Infrastructure\r\n    Authentication          : Open\r\n    BSSID 1                 : 02:00:00:00:00:05\r\n         Signal             : 20%  \r\n";

    // ---------------- status ----------------

    #[test]
    fn status_json_is_built_from_what_was_read() {
        let facts = StatusFacts {
            windows: Some(WindowsVersion {
                display_version: Some("25H2".into()),
                build: Some("26200".into()),
                edition: Some("Professional".into()),
            }),
            computer_name: Some("DESK-EXAMPLE".into()),
            uptime_secs: Some(3661),
            power: Some(PowerFacts {
                battery: true,
                charging: Some(true),
                percent: Some(47),
            }),
            memory: Some(MemoryFacts {
                total_mb: 32_768,
                available_mb: 12_000,
            }),
            drives: vec![
                DriveFacts {
                    letter: "C".into(),
                    label: Some("Windows".into()),
                    kind: "fixed",
                    total_mb: Some(476_937),
                    free_mb: Some(123_456),
                },
                DriveFacts {
                    letter: "E".into(),
                    label: None,
                    kind: "removable",
                    total_mb: None,
                    free_mb: None,
                },
            ],
        };
        let text = status_json(&facts);
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(
            value,
            json!({
                "windows": { "display_version": "25H2", "build": "26200", "edition": "Professional" },
                "computer_name": "DESK-EXAMPLE",
                "uptime_secs": 3661,
                "power": { "battery": true, "charging": true, "percent": 47 },
                "memory": { "total_mb": 32768, "available_mb": 12000 },
                "drives": [
                    { "letter": "C", "label": "Windows", "kind": "fixed", "total_mb": 476937, "free_mb": 123456 },
                    { "letter": "E", "label": null, "kind": "removable", "total_mb": null, "free_mb": null },
                ],
            })
        );
        // Compact: exactly the parsed value again, with no padding around the separators.
        assert_eq!(text, serde_json::to_string(&value).unwrap());
        assert!(!text.contains(", ") && !text.contains(": "), "{text}");
    }

    #[test]
    fn status_json_gives_null_for_what_could_not_be_read() {
        let text = status_json(&StatusFacts::default());
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(
            value,
            json!({
                "windows": null,
                "computer_name": null,
                "uptime_secs": null,
                "power": null,
                "memory": null,
                "drives": [],
            })
        );
        assert_eq!(text, serde_json::to_string(&value).unwrap());
        assert_eq!(text.matches("null").count(), 5);
        let partial = StatusFacts {
            windows: Some(WindowsVersion {
                build: Some("26300".into()),
                ..Default::default()
            }),
            uptime_secs: Some(0),
            ..Default::default()
        };
        let value: Value = serde_json::from_str(&status_json(&partial)).unwrap();
        assert_eq!(
            value["windows"],
            json!({ "display_version": null, "build": "26300", "edition": null })
        );
        assert_eq!(value["power"], Value::Null);
        assert_eq!(value["drives"], json!([]));
    }

    #[test]
    fn mebibytes_are_whole() {
        assert_eq!(mb(0), 0);
        assert_eq!(mb(1024 * 1024 - 1), 0);
        assert_eq!(mb(1024 * 1024), 1);
        assert_eq!(mb(u64::MAX), u64::MAX / (1024 * 1024));
    }

    #[test]
    fn power_reading_maps_the_battery_flags() {
        let reading = |flag: u8, percent: u8| {
            power_facts(&SYSTEM_POWER_STATUS {
                BatteryFlag: flag,
                BatteryLifePercent: percent,
                ..Default::default()
            })
        };
        // No battery (a desktop): BATTERY_FLAG_NO_BATTERY, charge "unknown" (255).
        assert_eq!(
            reading(128, 255),
            PowerFacts {
                battery: false,
                charging: None,
                percent: None
            }
        );
        // On battery, high, at 80 %.
        assert_eq!(
            reading(1, 80),
            PowerFacts {
                battery: true,
                charging: Some(false),
                percent: Some(80)
            }
        );
        // Charging (8) and high (1).
        assert_eq!(
            reading(8 | 1, 47),
            PowerFacts {
                battery: true,
                charging: Some(true),
                percent: Some(47)
            }
        );
        // A flag of "unknown" reports no battery and no charge.
        assert_eq!(
            reading(255, 255),
            PowerFacts {
                battery: false,
                charging: None,
                percent: None
            }
        );
    }

    #[test]
    fn text_from_the_system_is_one_capped_line() {
        assert_eq!(clean("  Wi-Fi\u{1}\r\n  ", 160), "Wi-Fi");
        assert_eq!(clean("abc", 2), "ab");
        assert_eq!(clean("", 160), "");
        // A cut that would end on a space ends before it.
        assert_eq!(clean("ab cd", 3), "ab");
    }

    #[test]
    fn a_strict_utf16_reading_replaces_nothing() {
        let terminated: Vec<u16> = "Wi-Fi".encode_utf16().chain([0, 0]).collect();
        assert_eq!(wide_strict(&terminated), Some("Wi-Fi".to_owned()));
        // No terminator: not read at all — unlike `wide_text`, which would
        // read to the end.
        let unterminated: Vec<u16> = "Wi-Fi".encode_utf16().collect();
        assert_eq!(wide_strict(&unterminated), None);
        assert_eq!(wide_text(&unterminated), "Wi-Fi");
        // Not UTF-16, an unpaired surrogate: not read at all, where
        // `wide_text` would put a replacement character in.
        assert_eq!(wide_strict(&[0xD800, 0]), None);
        assert_eq!(wide_strict(&[]), None);
    }

    // ---------------- services ----------------

    #[test]
    fn service_state_and_start_type_have_the_listed_names() {
        let state = |code: u32| state_name(SERVICE_STATUS_CURRENT_STATE(code));
        assert_eq!(state(SERVICE_STOPPED.0), "stopped");
        assert_eq!(state(SERVICE_START_PENDING.0), "start_pending");
        assert_eq!(state(SERVICE_STOP_PENDING.0), "stop_pending");
        assert_eq!(state(SERVICE_RUNNING.0), "running");
        assert_eq!(state(SERVICE_PAUSED.0), "paused");
        assert_eq!(state(SERVICE_CONTINUE_PENDING.0), "other");
        assert_eq!(state(99), "other");

        let start = |code: u32| start_name(SERVICE_START_TYPE(code));
        assert_eq!(start(SERVICE_BOOT_START.0), "boot");
        assert_eq!(start(SERVICE_SYSTEM_START.0), "system");
        assert_eq!(start(SERVICE_AUTO_START.0), "auto");
        assert_eq!(start(SERVICE_DEMAND_START.0), "manual");
        assert_eq!(start(SERVICE_DISABLED.0), "disabled");
        assert_eq!(start(99), "other");
    }

    #[test]
    fn service_filter_is_a_substring_of_name_or_display_name() {
        // `service_matches` takes the filter as `select_services` prepares it
        // for the whole listing — trimmed and lowercased once, not once per
        // row (a review finding) — so it is given prepared filters here. The
        // filter as the model sends it is covered by
        // `a_filter_is_trimmed_and_lowercased_for_the_whole_listing`.
        let matches = |filter: &str, name: &str, display_name: &str| {
            service_matches(&filter.trim().to_lowercase(), name, display_name)
        };
        // Empty, or blank, is everything.
        assert!(matches("", "wuauserv", "Windows Update"));
        assert!(matches("   ", "wuauserv", "Windows Update"));
        // Case-insensitive, on either field.
        assert!(matches("UAU", "wuauserv", "Windows Update"));
        assert!(matches("themes", "Themes", "Themes"));
        assert!(matches(
            "update",
            "wuauserv",
            "Windows Update Medic Service"
        ));
        assert!(matches("  Themes ", "Themes", "Themes"));
        // A non-ASCII display name matches case-insensitively too.
        assert!(matches("ÉCLAIR", "svc", "Service Éclair"));
        // No match.
        assert!(!matches("printer", "wuauserv", "Windows Update"));
        // A blank name never matches a filter, but does not match "empty" wrongly.
        assert!(!matches("w", "", ""));
    }

    #[test]
    fn a_filter_is_trimmed_and_lowercased_for_the_whole_listing() {
        // Through `select_services`, where the filter as the model sends it
        // is prepared once for every row.
        let rows = || {
            vec![
                row("wuauserv", "Windows Update"),
                row("Themes", "Themes"),
                row("Spooler", "Print Spooler"),
            ]
        };
        // Blank is everything, and the count is what matched.
        let (kept, matched) = select_services(rows(), "   ");
        assert_eq!((kept.len(), matched), (3, 3));
        // Case-insensitive, on either field, with spaces around it.
        let (kept, matched) = select_services(rows(), "  THEMES ");
        assert_eq!(matched, 1);
        assert_eq!(kept[0].name, "Themes");
        let (kept, matched) = select_services(rows(), "UAU");
        assert_eq!(matched, 1);
        assert_eq!(kept[0].name, "wuauserv");
        // A non-ASCII display name matches case-insensitively too.
        let (kept, matched) = select_services(vec![row("svc", "Service Éclair")], "ÉCLAIR");
        assert_eq!(matched, 1);
        assert_eq!(kept[0].name, "svc");
        // No match: nothing kept, and the count says none matched.
        let (kept, matched) = select_services(rows(), "printer");
        assert!(kept.is_empty());
        assert_eq!(matched, 0);
    }

    #[test]
    fn a_filter_longer_than_64_characters_is_refused() {
        assert_eq!(validate_service_filter(""), Ok(()));
        assert_eq!(
            validate_service_filter(&"a".repeat(SERVICE_FILTER_MAX)),
            Ok(())
        );
        // Characters are counted, not bytes: 64 two-byte characters are 64.
        assert_eq!(validate_service_filter(&"é".repeat(64)), Ok(()));
        let reason =
            validate_service_filter(&"a".repeat(SERVICE_FILTER_MAX + 1)).expect_err("refused");
        assert!(
            reason.contains("filter is longer than 64 characters"),
            "{reason}"
        );
    }

    #[test]
    fn service_rows_are_filtered_sorted_and_capped() {
        let mut rows: Vec<ServiceRow> = (0..450)
            .map(|at| row(&format!("svc{at:03}"), "A service"))
            .collect();
        rows.push(row("Zeta", "Last by name"));
        rows.push(row("alpha", "First by name"));
        // Everything passes an empty filter, sorted by name, at most 400 —
        // and the count is what matched before the cap, which is how
        // `services_json` knows to say that the list was cut.
        let (kept, matched) = select_services(rows.clone(), "");
        assert_eq!(kept.len(), SERVICE_CAP);
        assert_eq!(matched, 452);
        assert_eq!(kept[0].name, "alpha");
        assert_eq!(kept[1].name, "svc000");
        assert_eq!(kept.last().unwrap().name, "svc398");
        // A filter is applied before the cap, so a row far down is still found.
        let (kept, matched) = select_services(rows, "zeta");
        assert_eq!(kept.len(), 1);
        assert_eq!(matched, 1);
        assert_eq!(kept[0].name, "Zeta");
    }

    #[test]
    fn a_cut_service_list_says_so_in_its_last_element() {
        let rows: Vec<ServiceRow> = (0..SERVICE_CAP)
            .map(|at| row(&format!("svc{at:03}"), "A service"))
            .collect();
        // Up to the cap: rows only, the shape the model knows.
        let value: Value =
            serde_json::from_str(&services_json(&rows, rows.len())).expect("valid JSON");
        let list: &Vec<Value> = value.as_array().expect("an array");
        assert_eq!(list.len(), SERVICE_CAP);
        assert!(list.iter().all(Value::is_object));
        // One service more: still an array, still every row, and one last
        // string that says how many matched — so that a service missing from
        // the list is never read as absent.
        let text = services_json(&rows, SERVICE_CAP + 1);
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        let list: &Vec<Value> = value.as_array().expect("still an array");
        assert_eq!(list.len(), SERVICE_CAP + 1);
        assert!(list[..SERVICE_CAP].iter().all(Value::is_object));
        assert_eq!(
            list.last(),
            Some(&json!(
                "[list cut at 400 of 401 services — narrow it with filter]"
            ))
        );
        // Far more matched: the number says how many.
        let value: Value = serde_json::from_str(&services_json(&rows, 900)).unwrap();
        assert_eq!(
            value.as_array().unwrap().last(),
            Some(&json!(
                "[list cut at 400 of 900 services — narrow it with filter]"
            ))
        );
    }

    #[test]
    fn service_row_json_has_the_listed_shape() {
        let text = Value::Array(vec![
            service_json(&ServiceRow {
                name: "wuauserv".into(),
                display_name: "Windows Update".into(),
                state: "running",
                start: "manual",
                pid: Some(1234),
            }),
            service_json(&ServiceRow {
                name: "Themes".into(),
                display_name: "Themes".into(),
                state: "stopped",
                start: "other",
                pid: None,
            }),
        ])
        .to_string();
        let value: Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(
            value,
            json!([
                { "name": "wuauserv", "display_name": "Windows Update", "state": "running", "start": "manual", "pid": 1234 },
                { "name": "Themes", "display_name": "Themes", "state": "stopped", "start": "other", "pid": null },
            ])
        );
        // Compact.
        assert_eq!(text, serde_json::to_string(&value).unwrap());
        assert_eq!(
            value[0].as_object().map(|row| row.len()),
            Some(5),
            "a row has exactly the five listed fields"
        );
    }

    #[test]
    fn service_control_rejects_names_it_cannot_pass_on() {
        assert_eq!(validate_service_name("wuauserv"), Ok(()));
        assert_eq!(validate_service_name(&"a".repeat(256)), Ok(()));
        let reason = |name: &str| validate_service_name(name).expect_err("rejected");
        assert!(reason("").contains("it is empty"));
        assert!(reason(&"a".repeat(257)).contains("longer than 256"));
        assert!(reason("a\u{1}b").contains("control character"));
        assert!(reason("a\nb").contains("control character"));
        assert!(reason("a\u{7f}b").contains("control character"));
    }

    #[test]
    fn pending_states_are_the_transition_states() {
        assert!(pending_state(SERVICE_STATUS_CURRENT_STATE(
            SERVICE_START_PENDING.0
        )));
        assert!(pending_state(SERVICE_STATUS_CURRENT_STATE(
            SERVICE_STOP_PENDING.0
        )));
        assert!(!pending_state(SERVICE_STATUS_CURRENT_STATE(
            SERVICE_RUNNING.0
        )));
        assert!(!pending_state(SERVICE_STATUS_CURRENT_STATE(
            SERVICE_STOPPED.0
        )));
    }

    #[test]
    fn a_service_refusal_for_lack_of_rights_names_the_rights_that_were_missing() {
        // Not elevated: the sentences as they were before the app knew
        // whether it is elevated, word for word.
        assert_eq!(
            service_rights_refusal(false, "start it"),
            "the app needs administrator rights to start it"
        );
        assert_eq!(
            service_rights_refusal(false, "start a service"),
            "the app needs administrator rights to start a service"
        );
        assert_eq!(
            service_rights_refusal(false, "stop a service"),
            "the app needs administrator rights to stop a service"
        );
        // Elevated: the rights were there, so it is the service's own
        // permissions — and relaunching the app as administrator is no help.
        assert_eq!(
            service_rights_refusal(true, "start a service"),
            "Windows refused even with administrator rights (the service's own permissions do not allow it)"
        );
        assert_ne!(
            service_rights_refusal(true, "stop a service"),
            service_rights_refusal(false, "stop a service")
        );
    }

    #[test]
    fn a_start_that_stopped_again_is_said_with_the_code_windows_gave() {
        // Windows kept a code: the note carries it.
        let note = stopped_again_note(1067);
        assert!(note.starts_with("it started and stopped again"), "{note}");
        assert!(note.contains("(Windows exit code 1067)"), "{note}");
        // The service left 0: Windows gave none, and none is made up.
        let note = stopped_again_note(0);
        assert!(note.starts_with("it started and stopped again"), "{note}");
        assert!(note.contains("gave no exit code"), "{note}");
        assert!(!note.contains("exit code 0"), "{note}");
    }

    // ---------------- Wi-Fi ----------------

    #[test]
    fn netsh_is_started_by_its_full_path_from_the_system_directory() {
        let path = netsh_path().expect("the system directory is readable");
        assert!(path.is_absolute(), "{}", path.display());
        assert_eq!(
            path.file_name().and_then(|name| name.to_str()),
            Some("netsh.exe")
        );
        let parent = path
            .parent()
            .and_then(|parent| parent.file_name())
            .and_then(|name| name.to_str())
            .unwrap_or_default()
            .to_ascii_lowercase();
        assert_eq!(parent, "system32");
        // Never a bare name from the search path.
        assert_ne!(path, PathBuf::from("netsh.exe"));
        assert!(path.exists(), "{}", path.display());
    }

    #[test]
    fn netsh_arguments_are_separate_values_never_a_command_string() {
        assert_eq!(args_interfaces(), os(&["wlan", "show", "interfaces"]));
        assert_eq!(
            args_networks(),
            os(&["wlan", "show", "networks", "mode=Bssid"])
        );
        assert_eq!(args_admin_states(), os(&["interface", "show", "interface"]));
        // A name with spaces is one value: Rust quotes the whole argument and
        // netsh reads a quoted token whole.
        assert_eq!(
            args_connect("Home Network", None),
            os(&["wlan", "connect", "name=Home Network"])
        );
        assert_eq!(
            args_connect("Home Network", Some("Wi-Fi 2")),
            os(&["wlan", "connect", "name=Home Network", "interface=Wi-Fi 2"])
        );
        assert_eq!(args_disconnect(None), os(&["wlan", "disconnect"]));
        assert_eq!(
            args_disconnect(Some("Wi-Fi")),
            os(&["wlan", "disconnect", "interface=Wi-Fi"])
        );
        assert_eq!(
            args_set_admin("Wi-Fi 2", true),
            os(&[
                "interface",
                "set",
                "interface",
                "name=Wi-Fi 2",
                "admin=ENABLED"
            ])
        );
        assert_eq!(
            args_set_admin("Wi-Fi", false),
            os(&[
                "interface",
                "set",
                "interface",
                "name=Wi-Fi",
                "admin=DISABLED"
            ])
        );
        // No quotes are added (netsh rejects `name="X"`), and shell
        // metacharacters are just characters of the one value.
        let args = args_connect("a & b | c > d", None);
        assert_eq!(args.len(), 3);
        assert_eq!(args[2], OsString::from("name=a & b | c > d"));
        assert!(!args.iter().any(|arg| arg.to_string_lossy().contains('"')));
    }

    #[test]
    fn the_interface_is_named_only_when_two_or_more_exist() {
        assert_eq!(interface_arg(&[]), None);
        assert_eq!(
            interface_arg(&[iface("Wi-Fi", "connected", Some("A"))]),
            None
        );
        assert_eq!(interface_arg(&[iface("Wi-Fi", "disconnected", None)]), None);
        // Two interfaces: the connected one, whichever is listed first.
        assert_eq!(
            interface_arg(&[
                iface("Wi-Fi", "disconnected", None),
                iface("Wi-Fi 2", "connected", Some("A")),
            ]),
            Some("Wi-Fi 2".into())
        );
        assert_eq!(
            interface_arg(&[
                iface("Wi-Fi", "connected", Some("A")),
                iface("Wi-Fi 2", "connected", Some("A")),
            ]),
            Some("Wi-Fi".into())
        );
        // None connected: the first listed.
        assert_eq!(
            interface_arg(&[
                iface("Wi-Fi", "disconnected", None),
                iface("Wi-Fi 2", "disconnected", None),
            ]),
            Some("Wi-Fi".into())
        );
    }

    #[test]
    fn interface_output_is_parsed() {
        let list = parse_interfaces(INTERFACES_TEXT).expect("two interfaces");
        assert_eq!(
            list,
            vec![
                iface("Wi-Fi", "disconnected", None),
                iface("Wi-Fi 2", "connected", Some("Home Network")),
            ]
        );
        let status = wlan_status_json(&list);
        assert_eq!(
            status,
            json!({ "on": true, "ssid": "Home Network", "state": "connected", "interface": "Wi-Fi 2" })
        );
    }

    #[test]
    fn a_disconnected_interface_carries_no_network() {
        // netsh may still print an SSID line on an interface that is not connected.
        let text = "    Name                   : Wi-Fi\r\n    State                  : disconnected\r\n    SSID                   : Leftover\r\n";
        assert_eq!(
            parse_interfaces(text).unwrap(),
            vec![iface("Wi-Fi", "disconnected", None)]
        );
    }

    #[test]
    fn no_interface_is_fine_when_netsh_says_so() {
        let text = "\r\nThere are 0 interfaces on the system: \r\n";
        let list = parse_interfaces(text).expect("netsh said so");
        assert!(list.is_empty());
        assert_eq!(
            wlan_status_json(&list),
            json!({ "on": false, "ssid": null, "state": "none", "interface": null })
        );
    }

    #[test]
    fn an_output_this_build_does_not_read_is_not_a_machine_without_wifi() {
        // The WLAN service is off: netsh says so, in its own words.
        let text = "\r\nThe Wireless AutoConfig Service (wlansvc) is not running.\r\n";
        assert_eq!(parse_interfaces(text), Err(()));
        // A Windows in another language.
        let french =
            "\r\n    Nom                    : Wi-Fi\r\n    État                   : connecté\r\n";
        assert_eq!(parse_interfaces(french), Err(()));
        assert_eq!(parse_interfaces(""), Err(()));

        let run = NetshRun {
            code: Some(1),
            stdout: text.to_owned(),
            stderr: String::new(),
        };
        assert!(unreadable("wlan show interfaces", &run).contains("wlansvc) is not running"));
        let run = NetshRun {
            code: Some(0),
            stdout: french.to_owned(),
            stderr: String::new(),
        };
        let reason = unreadable("wlan show interfaces", &run);
        assert!(reason.contains("does not read"), "{reason}");
        assert!(
            reason.contains("read it yourself with run_shell: netsh wlan show interfaces"),
            "{reason}"
        );
    }

    #[test]
    fn network_output_is_parsed_deduplicated_and_capped() {
        let networks = parse_networks(NETWORKS_TEXT).expect("networks");
        assert_eq!(
            networks,
            vec![
                // The same name twice is one network: its strongest signal, its first authentication.
                WlanNetwork {
                    ssid: "Guest".into(),
                    signal_percent: Some(41),
                    auth: Some("Open".into()),
                },
                WlanNetwork {
                    ssid: "Home Network".into(),
                    signal_percent: Some(78),
                    auth: Some("WPA2-Personal".into()),
                },
            ],
            // The network without a name is skipped.
        );

        let mut text = String::from("There are 60 networks currently visible.\r\n");
        for at in 0..60 {
            text.push_str(&format!(
                "SSID {at} : Net {at}\r\n    Authentication          : Open\r\n    BSSID 1                 : 02:00:00:00:00:01\r\n         Signal             : 1%\r\n"
            ));
        }
        let networks = parse_networks(&text).expect("networks");
        assert_eq!(networks.len(), WLAN_LIST_CAP);
        assert_eq!(networks[49].ssid, "Net 49");

        assert!(
            parse_networks("There are 0 networks currently visible.\r\n")
                .unwrap()
                .is_empty()
        );
        assert_eq!(parse_networks(""), Err(()));
    }

    #[test]
    fn a_signal_that_is_not_a_percentage_is_unknown() {
        assert_eq!(percent("43%"), Some(43));
        assert_eq!(percent("43% "), Some(43));
        assert_eq!(percent("101%"), None);
        assert_eq!(percent("no signal"), None);
        assert_eq!(percent("43"), None);
        // A bad signal leaves whatever the network had.
        let text = "SSID 1 : Guest\r\n    BSSID 1 : 02:00:00:00:00:01\r\n         Signal : 50%\r\n    BSSID 2 : 02:00:00:00:00:02\r\n         Signal : n/a\r\n";
        assert_eq!(parse_networks(text).unwrap()[0].signal_percent, Some(50));
    }

    #[test]
    fn ssid_validation_follows_the_standard_and_netsh() {
        assert_eq!(validate_ssid("Home Network"), Ok("Home Network".into()));
        assert_eq!(validate_ssid(&"a".repeat(32)), Ok("a".repeat(32)));
        // 16 two-byte characters are exactly 32 bytes.
        assert_eq!(validate_ssid(&"é".repeat(16)), Ok("é".repeat(16)));
        assert_eq!(validate_ssid("Café ☕"), Ok("Café ☕".into()));

        let reason = |ssid: &str| validate_ssid(ssid).expect_err("rejected");
        assert!(reason("").contains("it is empty"));
        assert!(reason(&"a".repeat(33)).contains("longer than 32 bytes"));
        assert!(reason(&"é".repeat(17)).contains("longer than 32 bytes"));
        assert!(reason("a\nb").contains("control character"));
        assert!(reason("a\u{1}b").contains("control character"));
        assert!(reason("a\u{7f}").contains("control character"));
        assert!(reason("a\"b").contains("quote"));
        assert!(reason("\"Home\"").contains("quote"));
    }

    #[test]
    fn hex_network_names_decode_when_they_can() {
        // "Café" and "中文" as netsh may print them: the UTF-8 bytes...
        assert_eq!(decode_hex_ssid("436166C3A9"), "Café");
        assert_eq!(decode_hex_ssid("436166C3A920"), "Café ");
        // ...the UTF-16 code units...
        assert_eq!(decode_hex_ssid("00430061006600E9"), "Café");
        // ...and those units as little-endian bytes.
        assert_eq!(decode_hex_ssid("430061006600E900"), "Café");

        // Names that merely look like hex stay as they are.
        assert_eq!(decode_hex_ssid("Guest"), "Guest");
        assert_eq!(decode_hex_ssid("CAFE"), "CAFE");
        assert_eq!(decode_hex_ssid("ABCD1234"), "ABCD1234");
        assert_eq!(decode_hex_ssid("20241220"), "20241220");
        assert_eq!(decode_hex_ssid("abc"), "abc");
        // Plain ASCII in hex is a name that looks like hex: netsh prints such
        // a name as it is, so a reading of plain ASCII does not count.
        assert_eq!(decode_hex_ssid("4E4554574F524B"), "4E4554574F524B");
        // A name with no ASCII character in it has more than one reading: it
        // stays as netsh printed it rather than guessed.
        assert_eq!(decode_hex_ssid("E4B8ADE69687"), "E4B8ADE69687");
        assert_eq!(decode_hex_ssid(""), "");
    }

    #[test]
    fn a_failed_netsh_run_is_one_sentence() {
        let run = NetshRun {
            code: Some(1),
            stdout: "There is no profile \"Nope\" assigned to the specified interface.\r\n".into(),
            stderr: String::new(),
        };
        assert_eq!(
            netsh_error("wlan connect", &run),
            "netsh wlan connect failed (exit code 1) — netsh said: There is no profile \"Nope\" assigned to the specified interface."
        );
        // What needs administrator rights is said so.
        let run = NetshRun {
            code: Some(1),
            stdout: String::new(),
            stderr: "The requested operation requires elevation (Run as administrator).\r\n".into(),
        };
        let reason = netsh_error("interface set interface", &run);
        assert_eq!(
            reason,
            "netsh interface set interface failed (exit code 1): the app needs administrator rights for this — netsh said: The requested operation requires elevation (Run as administrator)."
        );
        // No message at all.
        let run = NetshRun {
            code: None,
            stdout: " \r\n".into(),
            stderr: String::new(),
        };
        assert_eq!(
            netsh_error("wlan disconnect", &run),
            "netsh wlan disconnect failed (exit code none)"
        );
    }

    #[test]
    fn admin_state_table_is_read() {
        let text = "\r\nAdmin State    State          Type             Interface Name\r\n-------------------------------------------------------------------------\r\nEnabled        Connected      Dedicated        Wi-Fi\r\nDisabled       Disconnected   Dedicated        Wi-Fi 2\r\nEnabled        Disconnected   Dedicated        Ethernet  2\r\n";
        // Back to a pair: the radio guards decide over Windows' own interface
        // table now, so netsh's table serves `wifi on` alone again.
        let rows: Vec<(bool, String)> = text.lines().filter_map(admin_row).collect();
        assert_eq!(
            rows,
            vec![
                (false, "Wi-Fi".into()),
                (true, "Wi-Fi 2".into()),
                (false, "Ethernet  2".into()),
            ]
        );
        // The header and the rule under it are not rows.
        assert_eq!(
            admin_row("Admin State    State          Type             Interface Name"),
            None
        );
        assert_eq!(
            admin_row("-------------------------------------------------------------------------"),
            None
        );
    }

    // ---------------- interfaces (Windows' own table) ----------------

    /// A hardware port that is neither wireless nor Bluetooth, nor a loopback
    /// or a tunnel: enabled, and up when `up` is set.
    fn port(up: bool) -> LinkRow {
        LinkRow {
            hardware: true,
            up,
            ..LinkRow::default()
        }
    }

    /// A hardware wireless interface: a Wi-Fi adapter, up. (Not `wifi`, the
    /// tool, which these tests call too.)
    fn wifi_adapter() -> LinkRow {
        LinkRow {
            wireless: true,
            ..port(true)
        }
    }

    /// A virtual row that is up and of no special kind: a VM host-only or a
    /// VPN adapter, a virtual switch's adapter.
    fn virtual_ethernet() -> LinkRow {
        LinkRow {
            up: true,
            ..LinkRow::default()
        }
    }

    /// A Wi-Fi Direct virtual interface: wireless and up, and not hardware.
    fn wifi_direct() -> LinkRow {
        LinkRow {
            wireless: true,
            up: true,
            ..LinkRow::default()
        }
    }

    /// The loopback interface: up, and made by software.
    fn loopback() -> LinkRow {
        LinkRow {
            loopback_or_tunnel: true,
            up: true,
            ..LinkRow::default()
        }
    }

    /// A hardware tunnel that is up: it rides on another interface.
    fn tunnel() -> LinkRow {
        LinkRow {
            loopback_or_tunnel: true,
            ..port(true)
        }
    }

    /// A Bluetooth network interface: hardware, and up.
    fn bluetooth_pan() -> LinkRow {
        LinkRow {
            bluetooth: true,
            ..port(true)
        }
    }

    /// The same interface on a network that leads somewhere: with an address
    /// that reaches past its own link and a default route, as
    /// `interfaces_with_an_address` and `interfaces_with_a_default_route`
    /// would say of it.
    fn routed(row: LinkRow) -> LinkRow {
        LinkRow {
            routed: true,
            ..row
        }
    }

    fn v4(a: u8, b: u8, c: u8, d: u8) -> Address {
        let mut bytes = [0u8; 16];
        bytes[..4].copy_from_slice(&[a, b, c, d]);
        Address { len: 4, bytes }
    }

    /// An IPv6 address of two first bytes and a last one, all zero between.
    fn v6(first: [u8; 2], last: u8) -> Address {
        let mut bytes = [0u8; 16];
        bytes[0] = first[0];
        bytes[1] = first[1];
        bytes[15] = last;
        Address { len: 16, bytes }
    }

    /// An address counts only when it can reach past its own link, and a
    /// route only when it is the default one (the owner asked for the route
    /// to be checked, 2026-12-20: before, an interface that was merely up
    /// counted as another way onto the network).
    #[test]
    fn an_address_counts_only_when_it_reaches_past_its_own_link_and_a_route_only_when_it_is_the_default_one()
     {
        let preferred = IpDadStatePreferred.0;
        // A DHCP or a static address on a real network, v4 and v6.
        assert!(is_usable_address(v4(192, 168, 1, 20), preferred));
        assert!(is_usable_address(v4(10, 0, 0, 2), IpDadStateDeprecated.0));
        assert!(is_usable_address(v6([0x20, 0x01], 1), preferred));
        assert!(
            is_usable_address(v6([0xfd, 0x12], 9), preferred),
            "unique-local counts here"
        );
        // What Windows makes up for itself when nobody answers, the
        // unspecified address, loopback.
        assert!(!is_usable_address(v4(169, 254, 4, 200), preferred));
        assert!(!is_usable_address(v4(0, 0, 0, 0), preferred));
        assert!(!is_usable_address(v4(127, 0, 0, 1), preferred));
        assert!(!is_usable_address(v6([0xfe, 0x80], 1), preferred));
        assert!(
            !is_usable_address(v6([0, 0], 1), preferred),
            "::1 is loopback"
        );
        assert!(!is_usable_address(v6([0, 0], 0), preferred));
        // An address Windows is still checking, or found on another machine.
        for state in [IpDadStateInvalid, IpDadStateTentative, IpDadStateDuplicate] {
            assert!(
                !is_usable_address(v4(192, 168, 1, 20), state.0),
                "{state:?}"
            );
        }
        // A family this build does not read is no address.
        assert!(!is_usable_address(
            Address {
                len: 0,
                bytes: [0; 16]
            },
            preferred
        ));

        // The default route is "everywhere": all zero, of length zero.
        assert!(is_default_prefix(v4(0, 0, 0, 0), 0));
        assert!(is_default_prefix(v6([0, 0], 0), 0));
        // A route to one network is not it, nor a host route, nor zero with a
        // length, nor an address of a family this build does not read.
        assert!(!is_default_prefix(v4(0, 0, 0, 0), 8));
        assert!(!is_default_prefix(v4(192, 168, 1, 0), 24));
        assert!(!is_default_prefix(v4(0, 0, 0, 0), 32));
        assert!(!is_default_prefix(v6([0x20, 0x01], 0), 0));
        assert!(!is_default_prefix(
            Address {
                len: 0,
                bytes: [0; 16]
            },
            0
        ));
    }

    /// Where the bytes of an address are in Windows' address structure, read
    /// from the structure itself.
    #[test]
    fn an_address_is_read_from_the_bytes_windows_puts_it_in() {
        // One union written and read on this thread, each time while no
        // other field is borrowed from it.
        let mut socket4 = SOCKADDR_IN {
            sin_family: AF_INET,
            sin_port: 0x1234u16.to_be(),
            ..Default::default()
        };
        socket4.sin_addr.S_un.S_addr = u32::from_be(0xC0A8_0114);
        let mut held = SOCKADDR_INET::default();
        held.Ipv4 = socket4;
        assert_eq!(address_of(&held), v4(192, 168, 1, 20));
        assert_eq!(std::mem::size_of_val(&held), 28);

        let mut socket6 = SOCKADDR_IN6 {
            sin6_family: AF_INET6,
            ..Default::default()
        };
        socket6.sin6_addr.u.Byte = [0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7];
        let mut held = SOCKADDR_INET::default();
        held.Ipv6 = socket6;
        let address = address_of(&held);
        assert_eq!(address.len, 16);
        assert_eq!(
            &address.bytes[..16],
            &[0x20, 0x01, 0x0d, 0xb8, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 7]
        );

        // A family this build does not read gives no bytes.
        let other = SOCKADDR_IN {
            sin_family: ADDRESS_FAMILY(6),
            ..Default::default()
        };
        let mut held = SOCKADDR_INET::default();
        held.Ipv4 = other;
        assert_eq!(address_of(&held).len, 0);
    }

    #[test]
    fn a_row_of_windows_interface_table_is_read_or_refused() {
        // A row as this machine's Wi-Fi adapter measured
        // (`live_interface_table`).
        let mut row = MIB_IF_ROW2::default();
        let units: Vec<u16> = "Wi-Fi".encode_utf16().chain([0]).collect();
        row.Alias[..units.len()].copy_from_slice(&units);
        row.Type = IF_TYPE_IEEE80211;
        row.InterfaceAndOperStatusFlags._bitfield = 0b0000_0101;
        row.OperStatus = IfOperStatusUp;
        row.AdminStatus = NET_IF_ADMIN_STATUS_UP;
        row.PhysicalMediumType = NdisPhysicalMediumNative802_11;
        assert_eq!(link_row_of(&row), Ok(wifi_adapter()));
        // A name without a terminator is not read: the row, and with it the
        // whole table, is refused.
        row.Alias = [u16::from(b'x'); 257];
        assert!(link_row_of(&row).is_err());
        // Nor a name that is not UTF-16: an unpaired surrogate.
        row.Alias = [0; 257];
        row.Alias[0] = 0xD800;
        assert!(link_row_of(&row).is_err());
    }

    #[test]
    fn an_interfaces_values_become_the_plain_row_the_guards_decide_over() {
        use windows::Win32::NetworkManagement::IpHelper::IF_TYPE_ETHERNET_CSMACD;
        const ETHERNET: u32 = IF_TYPE_ETHERNET_CSMACD;
        // ifOperStatus: 1 up, 2 down, 5 dormant, 6 not present.
        // ifAdminStatus: 1 up, 2 down.
        const UP: i32 = 1;
        const DOWN: i32 = 2;
        let row = link_row;

        // Hardware is the first bit of the flags, and only that bit.
        assert!(row(ETHERNET, 0b0000_0001, UP, UP, 14).hardware);
        for bit in 1..8 {
            assert!(
                !row(ETHERNET, 1 << bit, UP, UP, 14).hardware,
                "bit {bit} is not the hardware mark"
            );
        }
        // Wireless: an 802.11 interface, or one on a native 802.11 medium.
        assert!(row(IF_TYPE_IEEE80211, 1, UP, UP, 9).wireless);
        assert!(row(ETHERNET, 1, UP, UP, 9).wireless);
        assert!(!row(ETHERNET, 1, UP, UP, 14).wireless);
        // Bluetooth: IANA's number, or the physical medium Windows gives the
        // Bluetooth network adapters on this machine.
        assert!(row(IF_TYPE_BLUETOOTH, 0, 6, DOWN, 0).bluetooth);
        assert!(row(ETHERNET, 0, 6, DOWN, 10).bluetooth);
        assert!(!row(ETHERNET, 1, UP, UP, 14).bluetooth);
        // A software loopback, or a tunnel.
        assert!(row(IF_TYPE_SOFTWARE_LOOPBACK, 0, UP, UP, 0).loopback_or_tunnel);
        assert!(row(IF_TYPE_TUNNEL, 0, 6, DOWN, 0).loopback_or_tunnel);
        assert!(!row(ETHERNET, 1, UP, UP, 14).loopback_or_tunnel);
        // Up: enabled, and operationally up — a port with its cable in.
        assert!(row(ETHERNET, 0b0000_0101, UP, UP, 14).up);
        // Not with its cable out: enabled, and "down", as this machine's
        // Ethernet ports measured.
        assert!(!row(ETHERNET, 0b0001_0101, DOWN, UP, 14).up);
        // Not disabled: "down" administratively and "not present", as this
        // machine's Wi-Fi 3 to Wi-Fi 6 measured.
        assert!(!row(IF_TYPE_IEEE80211, 0b0000_0101, 6, DOWN, 9).up);
        // Not dormant, and not a state this build does not know.
        assert!(!row(ETHERNET, 0b0000_0101, 5, UP, 14).up);
        assert!(!row(ETHERNET, 0b0000_0101, 99, UP, 14).up);
    }

    #[test]
    fn wifi_off_is_allowed_only_over_another_real_connection() {
        const WIFI: RadioLink = RadioLink::Wireless;
        // Only a virtual Ethernet row, as a VM host-only or a VPN adapter
        // is: up, and leading nowhere.
        assert!(!radio_off_allowed(&[virtual_ethernet()], WIFI));
        // One hardware Ethernet port that is up, and no more — a cable to a
        // switch or a VLAN that leads nowhere. Up is link state, not a way
        // onto the network.
        assert!(!radio_off_allowed(&[port(true)], WIFI));
        // The same port on a network that leads somewhere: an address and a
        // default route. Allowed.
        assert!(radio_off_allowed(&[routed(port(true))], WIFI));
        // An address but no default route (a direct link to one machine), or
        // a route but no address of its own: neither is a way on. Both are
        // the row without `routed`, as `link_rows` leaves what the two
        // tables do not both vouch for.
        assert!(!radio_off_allowed(&[port(true)], WIFI));
        // The same port with its cable out, or disabled: enabled or not, it
        // is not up. The difference between the two is made where the row is
        // read (`an_interfaces_values_become_the_plain_row_the_guards_decide_over`).
        assert!(!radio_off_allowed(&[port(false)], WIFI));
        assert!(!radio_off_allowed(&[routed(port(false))], WIFI));
        // Only a Wi-Fi Direct virtual row: wireless, and not hardware.
        assert!(!radio_off_allowed(&[routed(wifi_direct())], WIFI));
        // Only the loopback interface.
        assert!(!radio_off_allowed(&[routed(loopback())], WIFI));
        // No rows at all.
        assert!(!radio_off_allowed(&[], WIFI));
        // A hardware Ethernet port on a working network next to hardware
        // Wi-Fi up.
        assert!(radio_off_allowed(
            &[wifi_adapter(), routed(port(true))],
            WIFI
        ));
        // What counts must be all of it: of the kind switched off, or a
        // tunnel — even a hardware one that is up and routed.
        assert!(!radio_off_allowed(
            &[wifi_adapter(), routed(tunnel())],
            WIFI
        ));
        // This machine as measured — two hardware Wi-Fi adapters up, its
        // two Ethernet ports with their cables out, and seven virtual rows
        // "up" — with a cable in on a working network: allowed, virtual rows
        // and all.
        let measured = |cable_in: bool| {
            vec![
                routed(wifi_adapter()),
                routed(wifi_adapter()),
                if cable_in {
                    routed(port(true))
                } else {
                    port(false)
                },
                if cable_in {
                    routed(port(true))
                } else {
                    port(false)
                },
                loopback(),
                virtual_ethernet(),
                virtual_ethernet(),
                virtual_ethernet(),
                wifi_direct(),
            ]
        };
        assert!(radio_off_allowed(&measured(true), WIFI));
        // As measured, the cables out: refused — the virtual rows that are
        // "up" lead nowhere.
        assert!(!radio_off_allowed(&measured(false), WIFI));
    }

    #[test]
    fn bluetooth_off_leaves_bluetooth_out_of_the_count() {
        const BT: RadioLink = RadioLink::Bluetooth;
        // Hardware Wi-Fi up on a working network: another connection, so
        // Bluetooth may go off.
        assert!(radio_off_allowed(
            &[routed(wifi_adapter()), bluetooth_pan()],
            BT
        ));
        // Only the Bluetooth network interface, up: it is the kind being
        // switched off, and does not count for itself.
        assert!(!radio_off_allowed(&[routed(bluetooth_pan())], BT));
        // The same row for wifi off is another connection.
        assert!(radio_off_allowed(
            &[routed(bluetooth_pan())],
            RadioLink::Wireless
        ));
        // A virtual wireless row is not a connection, and neither is nothing.
        assert!(!radio_off_allowed(
            &[routed(wifi_direct()), bluetooth_pan()],
            BT
        ));
        assert!(!radio_off_allowed(&[], BT));
    }

    /// The guard both radio tools ask (a final review finding, 2026-12-20:
    /// its call sites could not be tried, and the Bluetooth one let an
    /// empty table through). Decided over the table as Windows gives it —
    /// or fails to.
    #[test]
    fn a_radio_may_go_off_only_over_another_real_connection_and_never_unchecked() {
        const WIFI: RadioLink = RadioLink::Wireless;
        const BT: RadioLink = RadioLink::Bluetooth;
        // Wi-Fi alone, or Wi-Fi beside nothing that leads anywhere: refused,
        // in the guard's own word for the model.
        let refused = |rows: Vec<LinkRow>, kind: RadioLink| {
            radio_may_go_off(Ok(rows), kind).expect_err("refused")
        };
        assert_eq!(refused(vec![wifi_adapter()], WIFI), WLAN_ONLY_CONNECTION);
        assert_eq!(
            refused(vec![wifi_adapter(), virtual_ethernet()], WIFI),
            WLAN_ONLY_CONNECTION
        );
        assert_eq!(
            refused(vec![wifi_adapter(), tunnel()], WIFI),
            WLAN_ONLY_CONNECTION
        );
        // A cable in, to somewhere that leads nowhere: still refused. In on a
        // working network: allowed.
        assert_eq!(
            refused(vec![wifi_adapter(), port(true)], WIFI),
            WLAN_ONLY_CONNECTION
        );
        assert_eq!(
            radio_may_go_off(Ok(vec![wifi_adapter(), routed(port(true))]), WIFI),
            Ok(())
        );
        // Bluetooth alone: refused; beside Wi-Fi up on a working network:
        // allowed.
        assert_eq!(
            refused(vec![bluetooth_pan()], BT),
            BLUETOOTH_ONLY_CONNECTION
        );
        assert_eq!(
            refused(vec![routed(bluetooth_pan()), wifi_adapter()], BT),
            BLUETOOTH_ONLY_CONNECTION
        );
        assert_eq!(
            radio_may_go_off(
                Ok(vec![routed(bluetooth_pan()), routed(wifi_adapter())]),
                BT
            ),
            Ok(())
        );
        // A table with no Bluetooth interface: nothing to guard there.
        assert_eq!(radio_may_go_off(Ok(vec![wifi_adapter()]), BT), Ok(()));
        // A table that could not be read refuses — for want of checking,
        // and saying so, never as "the only connection".
        for kind in [WIFI, BT] {
            let unreadable = radio_may_go_off(Err("Windows error 5".to_owned()), kind)
                .expect_err("an unreadable table refuses");
            assert!(
                unreadable.starts_with("not done: it could not be checked"),
                "{unreadable}"
            );
            assert!(unreadable.contains("Windows error 5"), "{unreadable}");
            // So does one that came back with no row at all (a final
            // security review note, 2026-12-20: the Bluetooth guard let an
            // empty table through).
            let empty = radio_may_go_off(Ok(Vec::new()), kind).expect_err("no rows refuses");
            assert!(
                empty.starts_with("not done: it could not be checked"),
                "{empty}"
            );
        }
        // The two refusals of the Wi-Fi tool say different things: the
        // adapter stays on, or the network is not left.
        assert!(WLAN_ONLY_NETWORK.starts_with("not done: Wi-Fi is this machine's only way"));
        assert!(WLAN_ONLY_NETWORK.contains("leaving the network"));
        assert_ne!(WLAN_ONLY_NETWORK, WLAN_ONLY_CONNECTION);
    }

    #[test]
    fn a_radio_guard_refusal_starts_with_not_done_and_says_what_it_would_cost() {
        // Updated from its first version: each text gained its last
        // sentence, which keeps the model from reaching the same end
        // another way.
        assert_eq!(
            WLAN_ONLY_CONNECTION,
            "not done: Wi-Fi is this machine's only way onto the network; turning it off would cut this machine off from the person and from the account's other machines, and only someone at the machine could turn it back on — do not switch the adapter off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine"
        );
        assert_eq!(
            BLUETOOTH_ONLY_CONNECTION,
            "not done: Bluetooth is this machine's only way onto the network; turning it off would cut this machine off from the person and from the account's other machines, and only someone at the machine could turn it back on — do not switch the radio off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine"
        );
        // A table that could not be read refuses the same way, for either
        // radio — and says that it was not checked, never that the radio is
        // the only connection.
        for kind in [RadioLink::Wireless, RadioLink::Bluetooth] {
            let unchecked = radio_off_unchecked(
                kind,
                "Windows' interface table could not be read (Windows error 8)",
            );
            assert!(
                unchecked.starts_with("not done: it could not be checked whether "),
                "{unchecked}"
            );
            assert!(
                unchecked.contains(&format!(
                    "{} carries this machine's only connection (Windows' interface table could not be read (Windows error 8)); turning it off could cut this machine off",
                    kind.name()
                )),
                "{unchecked}"
            );
            assert!(
                unchecked.ends_with(&format!(
                    "— do not switch the {} off by another way either (a shell command, a setting); say what the person would lose and let them do it at the machine",
                    kind.thing()
                )),
                "{unchecked}"
            );
        }
    }

    #[test]
    fn wireless_names_are_remembered_for_on() {
        let mut seen = merge_known(Vec::new(), ["Wi-Fi".to_owned()].into_iter());
        seen = merge_known(seen, ["Wi-Fi".into(), "Wi-Fi 2".into()].into_iter());
        assert_eq!(seen, vec!["Wi-Fi".to_owned(), "Wi-Fi 2".into()]);
        // Bounded: the oldest go first. The two Wi-Fi names, then n0 to n19,
        // is 22: the first six (Wi-Fi, Wi-Fi 2, n0..n3) go.
        let many = (0..20).map(|at| format!("n{at}")).collect::<Vec<String>>();
        let seen = merge_known(seen, many.into_iter());
        assert_eq!(seen.len(), WLAN_SEEN_MAX);
        assert_eq!(seen.first().unwrap(), "n4");
        assert_eq!(seen.last().unwrap(), "n19");
    }

    #[test]
    fn action_results_say_what_was_done_and_the_state_after() {
        let after = vec![iface("Wi-Fi", "connected", Some("Home Network"))];
        let text = wlan_action_json(
            "connect",
            &after,
            json!({ "requested": "Home Network", "target": Value::Null, "message": "ok" }),
        );
        let value: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(
            value,
            json!({
                "on": true,
                "ssid": "Home Network",
                "state": "connected",
                "interface": "Wi-Fi",
                "action": "connect",
                "requested": "Home Network",
                "target": null,
                "message": "ok",
            })
        );
    }

    #[test]
    fn network_and_interface_names_are_plain_text_in_a_result() {
        // A name in radio range is anyone's text: a bidi override, a
        // zero-width space and both brackets are spaces before the model
        // reads it, and both ends are trimmed.
        assert_eq!(
            wlan_name_text("Free\u{202E}txt.exe\u{200B}", WLAN_SSID_TEXT_MAX),
            "Free txt.exe"
        );
        assert_eq!(wlan_name_text(" [Guest] ", WLAN_SSID_TEXT_MAX), "Guest");
        // Capped, by characters: 64 for a network, 120 for an interface.
        assert_eq!(
            wlan_name_text(&"a".repeat(70), WLAN_SSID_TEXT_MAX),
            "a".repeat(64)
        );
        assert_eq!(
            wlan_name_text(&"b".repeat(200), WLAN_IFACE_TEXT_MAX),
            "b".repeat(120)
        );
        // An ordinary name is left as it is.
        assert_eq!(wlan_name_text("Café ☕", WLAN_SSID_TEXT_MAX), "Café ☕");
        assert_eq!(wlan_name_text("Wi-Fi 2", WLAN_IFACE_TEXT_MAX), "Wi-Fi 2");
    }

    #[test]
    fn wifi_results_carry_names_as_plain_text() {
        // `wifi list`. netsh printed the names as they are, and the parse
        // keeps them, so that netsh can be given the real one...
        let text = "There are 2 networks currently visible. \r\n\r\nSSID 1 : Guest\r\n    Authentication          : Open\r\n    BSSID 1                 : 02:00:00:00:00:01\r\n         Signal             : 40% \r\n\r\nSSID 2 : \u{202E}txt.exe\u{200B}\r\n    Authentication          : Open\r\n    BSSID 1                 : 02:00:00:00:00:02\r\n         Signal             : 60% \r\n";
        let networks = parse_networks(text).expect("two networks");
        assert_eq!(networks[1].ssid, "\u{202E}txt.exe\u{200B}");
        // ...and the result carries them as the model may read them.
        let list: Value = serde_json::from_str(&wlan_networks_json(&networks)).expect("valid JSON");
        assert_eq!(list[0]["ssid"], json!("Guest"));
        assert_eq!(
            list[1],
            json!({ "ssid": "txt.exe", "signal_percent": 60, "auth": "Open" })
        );

        // The status: the network joined, and the interface.
        let status = wlan_status_json(&[iface("Wi\u{200B}-Fi", "connected", Some("[Home]"))]);
        assert_eq!(status["ssid"], json!("Home"));
        assert_eq!(status["interface"], json!("Wi -Fi"));

        // A connect's `requested` and an action's `target`.
        let extra = wlan_action_extra(
            Some("Guest\u{202E}"),
            Some("Wi\u{200B}-Fi"),
            Some("done".to_owned()),
        );
        assert_eq!(extra["requested"], json!("Guest"));
        assert_eq!(extra["target"], json!("Wi -Fi"));
        assert_eq!(extra["message"], json!("done"));
        // A disconnect names no network.
        let extra = wlan_action_extra(None, None, None);
        assert_eq!(extra, json!({ "target": null, "message": null }));
    }

    #[test]
    fn a_netsh_that_closed_its_output_is_waited_for_only_until_the_deadline() {
        // Exited, whenever: the wait ends.
        assert_eq!(child_step(true, Duration::from_secs(19)), ChildStep::Exited);
        assert_eq!(child_step(true, Duration::ZERO), ChildStep::Exited);
        // Not exited, time left: wait on.
        assert_eq!(child_step(false, Duration::from_millis(1)), ChildStep::Wait);
        // Not exited, no time left: stopped — never waited for without a bound.
        assert_eq!(child_step(false, Duration::ZERO), ChildStep::Stop);
    }

    // ---------------- Bluetooth ----------------

    #[test]
    fn bluetooth_status_json_has_the_listed_shape() {
        assert_eq!(
            bluetooth_status_json(&[]),
            r#"{"present":false,"state":"unknown"}"#
        );
        assert_eq!(
            bluetooth_status_json(&[RadioState::On]),
            r#"{"present":true,"state":"on"}"#
        );
        assert_eq!(
            bluetooth_status_json(&[RadioState::Off]),
            r#"{"present":true,"state":"off"}"#
        );
        // "Disabled" (a hardware or airplane-mode switch) is not on.
        assert_eq!(
            bluetooth_status_json(&[RadioState::Disabled]),
            r#"{"present":true,"state":"off"}"#
        );
        assert_eq!(
            bluetooth_status_json(&[RadioState::Unknown]),
            r#"{"present":true,"state":"unknown"}"#
        );
        // Two radios that disagree is not one answer.
        assert_eq!(
            bluetooth_status_json(&[RadioState::On, RadioState::Off]),
            r#"{"present":true,"state":"unknown"}"#
        );
        assert_eq!(
            bluetooth_status_json(&[RadioState::Off, RadioState::Disabled]),
            r#"{"present":true,"state":"off"}"#
        );
    }

    #[test]
    fn bluetooth_set_json_reports_the_access_answer() {
        let outcome = RadioOutcome {
            before: vec![RadioState::Off],
            after: vec![RadioState::On],
            access: vec![Some(RadioAccessStatus::Allowed)],
            errors: Vec::new(),
        };
        let value: Value = serde_json::from_str(&bluetooth_set_json(&outcome)).unwrap();
        assert_eq!(
            value,
            json!({ "present": true, "state": "on", "access": ["allowed"], "changed": true, "errors": [] })
        );
        // Refused by the person, or by Windows: the state did not move.
        let refused = RadioOutcome {
            before: vec![RadioState::Off],
            after: vec![RadioState::Off],
            access: vec![Some(RadioAccessStatus::DeniedByUser)],
            errors: Vec::new(),
        };
        let value: Value = serde_json::from_str(&bluetooth_set_json(&refused)).unwrap();
        assert_eq!(value["access"], json!(["denied_by_user"]));
        assert_eq!(value["changed"], Value::Bool(false));

        assert_eq!(
            access_name(Some(RadioAccessStatus::DeniedBySystem)),
            json!("denied_by_system")
        );
        assert_eq!(
            access_name(Some(RadioAccessStatus::Unspecified)),
            json!("unspecified")
        );
        assert_eq!(access_name(Some(RadioAccessStatus(-1))), json!("other"));
        assert_eq!(access_name(None), Value::Null);
    }

    #[test]
    fn bluetooth_without_a_radio_is_an_error_to_switch() {
        // Not exercised live: only the guard on an empty outcome is checked here.
        let outcome = RadioOutcome {
            before: Vec::new(),
            after: Vec::new(),
            access: Vec::new(),
            errors: Vec::new(),
        };
        assert!(bluetooth_set_json(&outcome).contains(r#""present":false"#));
    }

    #[test]
    fn a_request_its_caller_stopped_waiting_for_is_never_run() {
        // The radio thread's queue without a radio: the job is replaced by
        // one that notes which requests it is given.
        let (requests, incoming) = mpsc::channel::<RadioRequest>();
        let pending: Pending = Arc::new(Mutex::new((0, None)));
        let withdrawn = Arc::new(AtomicBool::new(false));
        let (reply_withdrawn, gone) = mpsc::channel();
        let (reply_kept, kept) = mpsc::channel();
        requests
            .send(RadioRequest {
                job: 1,
                wanted: Some(RadioState::Off),
                withdrawn: Arc::clone(&withdrawn),
                reply: reply_withdrawn,
            })
            .expect("queued");
        // Its caller's wait ended: the flag is set before the thread gets to
        // the request.
        withdrawn.store(true, Ordering::Release);
        requests
            .send(RadioRequest {
                job: 2,
                wanted: None,
                withdrawn: Arc::new(AtomicBool::new(false)),
                reply: reply_kept,
            })
            .expect("queued");
        // The queue is closed here: the loop ends only when no sender is
        // left. In the app the sender lives as long as the process, and the
        // radio thread never leaves the loop.
        drop(requests);
        let outcome = RadioOutcome {
            before: Vec::new(),
            after: vec![RadioState::On],
            access: Vec::new(),
            errors: Vec::new(),
        };
        let mut run: Vec<u64> = Vec::new();
        answer_requests(&pending, incoming, |request| {
            run.push(request.job);
            Ok(outcome.clone())
        });
        // The withdrawn request was not run — a switch the model was told
        // was cancelled never happens later — and nothing was answered for it.
        assert_eq!(run, vec![2]);
        assert_eq!(gone.try_recv(), Err(mpsc::TryRecvError::Disconnected));
        // The other request was answered as always, and nothing is left to
        // cancel.
        assert_eq!(
            kept.try_recv()
                .map(|answer| answer.map(|outcome| outcome.after)),
            Ok(Ok(vec![RadioState::On]))
        );
        assert!(lock_pending(&pending).1.is_none());
        // The decision on its own.
        assert!(request_stands(&AtomicBool::new(false)));
        assert!(!request_stands(&withdrawn));
    }

    // ---------------- live, read-only readings of this machine ----------------
    //
    // cargo test --release -p remote-desktop-app --lib sysctl::tests::live_ -- --ignored --nocapture
    //
    // Nothing here starts or stops a service, joins or leaves a network, or
    // switches a radio: service_control, wifi connect/disconnect/on/off and
    // bluetooth on/off are deliberately NOT run. `live_interface_table`
    // reads Windows' interface table and nothing else — no netsh, no radio.

    #[test]
    #[ignore = "reads the live machine (read-only): machine status"]
    fn live_status() {
        let text = status().expect("status");
        println!("live status(): {text}");
        let value: Value = serde_json::from_str(&text).expect("a JSON object");
        assert!(value["windows"].is_object(), "{text}");
        assert!(value["drives"].is_array(), "{text}");
    }

    #[test]
    #[ignore = "reads the live machine (read-only): services filter wuauserv"]
    fn live_services_wuauserv() {
        let text = services("wuauserv").expect("services");
        println!("live services(\"wuauserv\"): {text}");
        let rows: Vec<Value> = serde_json::from_str(&text).expect("a JSON array");
        assert!(rows.iter().any(|row| row["name"] == "wuauserv"), "{text}");
    }

    #[test]
    #[ignore = "reads the live machine (read-only): services filter themes"]
    fn live_services_themes() {
        let text = services("themes").expect("services");
        println!("live services(\"themes\"): {text}");
        let rows: Vec<Value> = serde_json::from_str(&text).expect("a JSON array");
        assert!(rows.iter().any(|row| row["name"] == "Themes"), "{text}");
    }

    #[test]
    #[ignore = "reads the live machine (read-only): the whole service list, count only"]
    fn live_services_all_count_only() {
        let started = Instant::now();
        let text = services("").expect("services");
        let value: Value = serde_json::from_str(&text).expect("a JSON array");
        let list: &Vec<Value> = value.as_array().expect("an array");
        // A list the cap cut ends with one string that says so (a review
        // finding), so the rows are the objects before it — no longer every
        // element of the array.
        let rows: Vec<&Value> = list.iter().filter(|item| item.is_object()).collect();
        println!(
            "live services(\"\"): {} rows (cap {SERVICE_CAP}) in {:?}; first {:?}, last {:?}; cut note: {:?}",
            rows.len(),
            started.elapsed(),
            rows.first().and_then(|row| row["name"].as_str()),
            rows.last().and_then(|row| row["name"].as_str()),
            list.last().filter(|item| item.is_string()),
        );
        assert!(rows.len() <= SERVICE_CAP);
        // At most one last string, and only when the list was cut.
        assert!(
            list.len() == rows.len() || (rows.len() == SERVICE_CAP && list.len() == rows.len() + 1)
        );
    }

    #[test]
    #[ignore = "reads the live machine (read-only): wifi status"]
    fn live_wifi_status() {
        let text = wifi(Wifi::Status, None).expect("wifi status");
        println!("live wifi(Status): {text}");
        let value: Value = serde_json::from_str(&text).expect("a JSON object");
        assert!(value["on"].is_boolean(), "{text}");
    }

    #[test]
    #[ignore = "reads the live machine (read-only): wifi list"]
    fn live_wifi_list() {
        let text = wifi(Wifi::List, None).expect("wifi list");
        println!("live wifi(List): {text}");
        let rows: Vec<Value> = serde_json::from_str(&text).expect("a JSON array");
        assert!(rows.len() <= WLAN_LIST_CAP);
    }

    #[test]
    #[ignore = "reads the live machine (read-only): bluetooth status"]
    fn live_bluetooth_status() {
        // Three readings in one process: the radio thread serves them all,
        // and each job's cancel reference is published and released again.
        for read in 1..=3 {
            let started = Instant::now();
            let text = bluetooth(Radio::Status).expect("bluetooth status");
            println!(
                "live bluetooth(Status), read {read}: {text} (read in {:?})",
                started.elapsed()
            );
            let value: Value = serde_json::from_str(&text).expect("a JSON object");
            assert!(value["state"].is_string(), "{text}");
        }
    }

    #[test]
    #[ignore = "reads the live machine (read-only): Windows' interface table, its rows, and the radio guards' decision"]
    fn live_interface_table() {
        // Read-only: nothing here is switched, set, or asked of a radio.
        // The reader the guards use, taking every value printed below and
        // the row as the guards see it; every interface must read, or the
        // reading is refused.
        let read = read_interfaces(|row| {
            let name = wide_strict(&row.Alias)
                .ok_or_else(|| "a name in Windows' interface table could not be read".to_owned())?;
            let printed = (
                name,
                row.Type,
                row.InterfaceAndOperStatusFlags._bitfield,
                row.OperStatus.0,
                row.AdminStatus.0,
                row.MediaConnectState.0,
                row.PhysicalMediumType.0,
            );
            Ok((printed, link_row_of(row)?))
        })
        .expect("every row decodes");
        println!("live interface table: {} rows", read.len());
        let mut rows: Vec<LinkRow> = Vec::with_capacity(read.len());
        for ((name, kind, flags, oper, admin, media, medium), link) in read {
            println!(
                "{name:<40} type {kind:>3}  flags {flags:#010b}  oper {oper}  admin {admin}  media {media}  physical medium {medium}  ->  hardware {hardware}  wireless {wireless}  bluetooth {bluetooth}  loopback-or-tunnel {tunnel}  up {up}",
                hardware = u8::from(link.hardware),
                wireless = u8::from(link.wireless),
                bluetooth = u8::from(link.bluetooth),
                tunnel = u8::from(link.loopback_or_tunnel),
                up = u8::from(link.up),
            );
            rows.push(link);
        }
        // Software makes every loopback and every tunnel: none is hardware.
        // Were the flag bits read the other way round, this would fail.
        assert!(
            rows.iter()
                .filter(|row| row.loopback_or_tunnel)
                .all(|row| !row.hardware),
            "{rows:?}"
        );
        // This machine's only link is Wi-Fi: its adapter is seen for what it
        // is, a hardware interface and a wireless one.
        assert!(
            rows.iter().any(|row| row.hardware && row.wireless),
            "no interface is seen as hardware and wireless: {rows:?}"
        );
        for kind in [RadioLink::Wireless, RadioLink::Bluetooth] {
            println!(
                "live {} off allowed on this machine: {}",
                kind.name(),
                radio_off_allowed(&rows, kind)
            );
        }

        // With the address and route tables: the three tables are read and
        // joined by LUID, on real data. This machine is on Wi-Fi, so its
        // wireless adapter has an address that reaches past its link and a
        // default route — and no other hardware interface does, so Wi-Fi is
        // still its only way onto the network. (A machine with a cable in on
        // a working network has not been seen by this test.)
        let routed = link_rows().expect("the address and route tables are read");
        assert_eq!(routed.len(), rows.len(), "one row per interface, as before");
        assert!(
            routed
                .iter()
                .any(|row| row.hardware && row.wireless && row.up && row.routed),
            "the Wi-Fi adapter carries an address and a default route: {routed:?}"
        );
        println!(
            "live interfaces with a route to everywhere: {} of {}",
            routed.iter().filter(|row| row.routed).count(),
            routed.len()
        );
        for row in routed.iter().filter(|row| row.routed) {
            println!("  routed: {row:?}");
        }
        assert!(
            !radio_off_allowed(&routed, RadioLink::Wireless),
            "Wi-Fi is still this machine's only way onto the network: {routed:?}"
        );
        for kind in [RadioLink::Wireless, RadioLink::Bluetooth] {
            println!(
                "live {} off through the guard, with routes: {:?}",
                kind.name(),
                radio_may_go_off(Ok(routed.clone()), kind)
                    .map_err(|refusal: String| refusal.chars().take(60).collect::<String>())
            );
        }
    }
}
