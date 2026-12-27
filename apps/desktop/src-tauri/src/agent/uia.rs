//! Reading and operating a window's controls through UI Automation: the
//! agent sees buttons, fields and menu items as objects — with names,
//! rectangles and what they can do — instead of guessing pixels in a
//! screenshot, and presses or fills them without one key or click.
//!
//! Input-free (invariant 7 is not touched: nothing here calls SendInput).
//! Everything another program named — control names, window titles — is
//! untrusted text: cleaned like `plain_text` in `agent/mod.rs` and capped,
//! so a name cannot impersonate the prompt or forge an id line.
//!
//! Reviewed unsafe: every UI Automation call is checked; a control that
//! vanished mid-call is an answer, never a panic.

use std::cell::Cell;
use std::sync::{Mutex, MutexGuard};
use std::thread::{self, ThreadId};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{HWND, LPARAM, RPC_E_CHANGED_MODE, WPARAM};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest,
    IUIAutomationElement, IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern,
    IUIAutomationScrollItemPattern, IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern,
    IUIAutomationTreeWalker, IUIAutomationValuePattern, UIA_BoundingRectanglePropertyId,
    UIA_CONTROLTYPE_ID, UIA_ControlTypePropertyId, UIA_E_ELEMENTNOTAVAILABLE,
    UIA_ExpandCollapsePatternId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsOffscreenPropertyId, UIA_IsPasswordPropertyId, UIA_NamePropertyId,
    UIA_ScrollItemPatternId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MAPVK_VK_TO_VSC, MapVirtualKeyW, VIRTUAL_KEY, VK_BACK, VK_SPACE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetClassNameW, GetForegroundWindow, GetWindowThreadProcessId, IsHungAppWindow, IsIconic,
    SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_CHAR, WM_KEYDOWN, WM_KEYUP,
};
use windows::core::{BSTR, Error, HRESULT};

use super::winctl::{self, clean_text};

/// Elements one listing returns at most (what `max` is clamped to, from 1).
const MAX_ELEMENTS: usize = 600;
/// Elements one walk visits at most, listed or not: a browser's tree is
/// thousands wide, and every visit is a call into the other process.
const MAX_VISITS: usize = 3000;
/// How long one listing may take, counted from the moment its window is
/// resolved. Every visit is a call into another process, and a program can
/// take its time answering: without a bound, a walk of [`MAX_VISITS`]
/// visits holds the agent's one worker thread for as long as the window is
/// slow. The budget is looked at between two visits, so one slow call can
/// run past it — by no more than UI Automation's own timeouts.
const WALK_BUDGET: Duration = Duration::from_secs(15);
/// Every so many visits a walk asks whether the person braked the turn —
/// and before the first. A brake is then seen within sixteen visits, which
/// a window that answers takes in a fraction of a second.
const BRAKE_EVERY: usize = 16;
/// Levels one walk descends at most.
const MAX_DEPTH: usize = 80;
/// A control's name at most this long (it is another program's text).
const NAME_CAP: usize = 120;
/// Characters one `set_text` sets at most — the same bound as typing has.
const TEXT_MAX_CHARS: usize = 4000;

/// Said when the element an id meant no longer exists.
const GONE: &str = "that control is gone (its window closed or was rebuilt) — list again";
/// The last line of an empty listing that should not be empty.
const HINT_NOTHING: &str = "\n[no element listed: the window may run elevated above this app, or show nothing to UI Automation]";
/// Said when a `find` text is not empty, yet has nothing left once cleaned.
const NOTHING_TO_FIND: &str = "the text to find has nothing in it once invisible characters are \
                               removed — give a name, or no text at all for the window's \
                               top-level controls";
/// Said when the window a listing is about is not answering.
const HUNG: &str = "that window is not answering (its program is hung) — nothing can be read \
                    from it yet; wait for it to answer, then list again";
/// Said when the window a listing is about is minimized: nothing of it is
/// on screen, so its listing would be empty for no visible reason.
const MINIMIZED: &str = "that window is minimized, so none of it is on screen — restore it \
                         first (window_arrange with action restore, or window_focus), then \
                         list again";

/// (left, top, right, bottom) in screen pixels.
type Rect = (i32, i32, i32, i32);

thread_local! {
    /// Whether COM is initialised on this thread.
    static COM_READY: Cell<bool> = const { Cell::new(false) };
}

/// COM initialised on this thread, once. UI Automation and the shell
/// namespace are COM objects, and the agent calls from a worker thread
/// that has none of it yet. The multithreaded apartment is asked for —
/// UI Automation's calls then never need this thread to pump messages,
/// and it has no message loop. A thread that already has an apartment of
/// its own keeps it (`RPC_E_CHANGED_MODE`): UI Automation works from either.
pub(crate) fn ensure_com() -> Result<(), String> {
    if COM_READY.with(|ready| ready.replace(true)) {
        return Ok(());
    }
    // SAFETY: no pointer is passed. The initialisation is left in force
    // for the thread's life (the agent's worker never leaves), so there is
    // no CoUninitialize to pair it with.
    let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
    if hr.is_ok() || hr == RPC_E_CHANGED_MODE {
        return Ok(());
    }
    COM_READY.with(|ready| ready.set(false));
    Err(format!(
        "COM could not be started on this thread (0x{:08X})",
        hr.0 as u32
    ))
}

/// A control type as a line names it: UI Automation's own names, lowercase.
/// A table, keyed by the crate's own ids (a match on them is refused —
/// their names are not upper case, as patterns require).
fn control_type_name(id: UIA_CONTROLTYPE_ID) -> &'static str {
    use windows::Win32::UI::Accessibility::{
        UIA_AppBarControlTypeId, UIA_ButtonControlTypeId, UIA_CalendarControlTypeId,
        UIA_CheckBoxControlTypeId, UIA_ComboBoxControlTypeId, UIA_CustomControlTypeId,
        UIA_DataGridControlTypeId, UIA_DataItemControlTypeId, UIA_DocumentControlTypeId,
        UIA_EditControlTypeId, UIA_GroupControlTypeId, UIA_HeaderControlTypeId,
        UIA_HeaderItemControlTypeId, UIA_HyperlinkControlTypeId, UIA_ImageControlTypeId,
        UIA_ListControlTypeId, UIA_ListItemControlTypeId, UIA_MenuBarControlTypeId,
        UIA_MenuControlTypeId, UIA_MenuItemControlTypeId, UIA_PaneControlTypeId,
        UIA_ProgressBarControlTypeId, UIA_RadioButtonControlTypeId, UIA_ScrollBarControlTypeId,
        UIA_SemanticZoomControlTypeId, UIA_SeparatorControlTypeId, UIA_SliderControlTypeId,
        UIA_SpinnerControlTypeId, UIA_SplitButtonControlTypeId, UIA_StatusBarControlTypeId,
        UIA_TabControlTypeId, UIA_TabItemControlTypeId, UIA_TableControlTypeId,
        UIA_TextControlTypeId, UIA_ThumbControlTypeId, UIA_TitleBarControlTypeId,
        UIA_ToolBarControlTypeId, UIA_ToolTipControlTypeId, UIA_TreeControlTypeId,
        UIA_TreeItemControlTypeId, UIA_WindowControlTypeId,
    };
    const KINDS: &[(i32, &str)] = &[
        (UIA_ButtonControlTypeId.0, "button"),
        (UIA_CalendarControlTypeId.0, "calendar"),
        (UIA_CheckBoxControlTypeId.0, "checkbox"),
        (UIA_ComboBoxControlTypeId.0, "combobox"),
        (UIA_CustomControlTypeId.0, "custom"),
        (UIA_DataGridControlTypeId.0, "datagrid"),
        (UIA_DataItemControlTypeId.0, "dataitem"),
        (UIA_DocumentControlTypeId.0, "document"),
        (UIA_EditControlTypeId.0, "edit"),
        (UIA_GroupControlTypeId.0, "group"),
        (UIA_HeaderControlTypeId.0, "header"),
        (UIA_HeaderItemControlTypeId.0, "headeritem"),
        (UIA_HyperlinkControlTypeId.0, "hyperlink"),
        (UIA_ImageControlTypeId.0, "image"),
        (UIA_ListControlTypeId.0, "list"),
        (UIA_ListItemControlTypeId.0, "listitem"),
        (UIA_MenuBarControlTypeId.0, "menubar"),
        (UIA_MenuControlTypeId.0, "menu"),
        (UIA_MenuItemControlTypeId.0, "menuitem"),
        (UIA_PaneControlTypeId.0, "pane"),
        (UIA_ProgressBarControlTypeId.0, "progressbar"),
        (UIA_RadioButtonControlTypeId.0, "radiobutton"),
        (UIA_ScrollBarControlTypeId.0, "scrollbar"),
        (UIA_SemanticZoomControlTypeId.0, "semanticzoom"),
        (UIA_SeparatorControlTypeId.0, "separator"),
        (UIA_SliderControlTypeId.0, "slider"),
        (UIA_SpinnerControlTypeId.0, "spinner"),
        (UIA_SplitButtonControlTypeId.0, "splitbutton"),
        (UIA_StatusBarControlTypeId.0, "statusbar"),
        (UIA_TabControlTypeId.0, "tab"),
        (UIA_TabItemControlTypeId.0, "tabitem"),
        (UIA_TableControlTypeId.0, "table"),
        (UIA_TextControlTypeId.0, "text"),
        (UIA_ThumbControlTypeId.0, "thumb"),
        (UIA_TitleBarControlTypeId.0, "titlebar"),
        (UIA_ToolBarControlTypeId.0, "toolbar"),
        (UIA_ToolTipControlTypeId.0, "tooltip"),
        (UIA_TreeControlTypeId.0, "tree"),
        (UIA_TreeItemControlTypeId.0, "treeitem"),
        (UIA_WindowControlTypeId.0, "window"),
        (UIA_AppBarControlTypeId.0, "appbar"),
    ];
    KINDS
        .iter()
        .find(|(raw, _)| *raw == id.0)
        .map_or("control", |(_, name)| *name)
}

/// The patterns a line names — and `press` tries, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
struct Patterns {
    invoke: bool,
    toggle: bool,
    select: bool,
    value: bool,
    expand: bool,
}

/// Control types that take input even when their provider names no pattern.
const INPUT_KINDS: [&str; 16] = [
    "button",
    "checkbox",
    "radiobutton",
    "edit",
    "combobox",
    "slider",
    "spinner",
    "listitem",
    "menuitem",
    "tabitem",
    "treeitem",
    "hyperlink",
    "splitbutton",
    "dataitem",
    "calendar",
    "thumb",
];

/// One element as plain data: what a line is written from, and what the id
/// cache keeps beside the element.
#[derive(Debug, Clone, PartialEq, Eq)]
struct ElementInfo {
    kind: &'static str,
    /// Cleaned, at most `NAME_CAP` characters.
    name: String,
    rect: Rect,
    enabled: bool,
    offscreen: bool,
    password: bool,
    patterns: Patterns,
}

impl ElementInfo {
    /// Whether the element is there to be operated: by a pattern it takes,
    /// or by what it is.
    fn interactive(&self) -> bool {
        let Patterns {
            invoke,
            toggle,
            select,
            value,
            expand,
        } = self.patterns;
        invoke || toggle || select || value || expand || INPUT_KINDS.contains(&self.kind)
    }

    /// Whether the element earns a line in `tree`: it is on screen, and has
    /// a name or is there to be operated.
    fn listed(&self) -> bool {
        !self.offscreen && (!self.name.is_empty() || self.interactive())
    }
}

/// A control as text names it: its type, and its name in quotes when it has one.
fn label(info: &ElementInfo) -> String {
    if info.name.is_empty() {
        info.kind.to_owned()
    } else {
        format!("{} \"{}\"", info.kind, info.name)
    }
}

/// One listing line:
/// `[17] button "Save" rect=(412,88,468,112) enabled | invoke`
/// — the name only when there is one; after `|`, the patterns it takes.
fn line(id: u32, info: &ElementInfo) -> String {
    let mut out = format!("[{id}] {}", label(info));
    let (left, top, right, bottom) = info.rect;
    out.push_str(&format!(" rect=({left},{top},{right},{bottom})"));
    out.push_str(if info.enabled {
        " enabled"
    } else {
        " disabled"
    });
    if info.offscreen {
        out.push_str(" offscreen");
    }
    if info.password {
        out.push_str(" password");
    }
    let Patterns {
        invoke,
        toggle,
        select,
        value,
        expand,
    } = info.patterns;
    let mut names: Vec<&str> = Vec::new();
    if invoke {
        names.push("invoke");
    }
    if toggle {
        names.push("toggle");
    }
    if select {
        names.push("select");
    }
    if value {
        names.push("value");
    }
    if expand {
        names.push("expandcollapse");
    }
    if !names.is_empty() {
        out.push_str(" | ");
        out.push_str(&names.join(", "));
    }
    out
}

/// Why a listing ended before the window's tree did.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Stopped {
    /// `max` elements are listed; whether more exist was not looked at.
    Full,
    /// More elements exist than one walk visits.
    Walk,
    /// Elements deeper than the walk goes exist.
    Depth,
    /// The listing's time ([`WALK_BUDGET`]) ran out: the window was slow
    /// to answer, and what was read is a part of the tree.
    Timed,
    /// The person braked the turn while the window was read.
    Braked,
    /// A control went away mid-walk: the window changed while it was read.
    Vanished,
    /// Another call failed; the text carries UI Automation's code.
    Failed(String),
}

impl Stopped {
    /// The listing's last line when it stopped — in brackets, which no
    /// control name can forge (cleaning turns its brackets into spaces).
    fn note(&self) -> String {
        match self {
            Self::Full => {
                "[stopped at the element limit — there may be more: raise max (at most 600), or \
                 look for one control by its name]"
                    .to_owned()
            }
            // One wording for a tree and for a find: a find by name walks
            // the same elements in the same order, so it reads no further
            // than the listing that stopped here did.
            Self::Walk => {
                "[stopped early — the window has more controls than one walk reads, so the \
                 listing is partial; a find by name reads no further: work from the elements \
                 listed, or take a screenshot]"
                    .to_owned()
            }
            Self::Depth => {
                format!("[stopped early — controls deeper than {MAX_DEPTH} levels were not read]")
            }
            Self::Timed => {
                format!(
                    "[stopped early — the window is slow to answer and the listing's {} s ran \
                     out, so it is partial; list again, or take a screenshot]",
                    WALK_BUDGET.as_secs()
                )
            }
            // The stop's own words (0.21.0): the key, the Stop button, Clear,
            // or a machine of the account — read from the brake, as every
            // other word about a stop is.
            Self::Braked => {
                format!(
                    "[stopped early — the person stopped the turn ({}) while the window was \
                     read, so the listing is partial; list again in a later turn]",
                    super::stop::brake_words()
                )
            }
            Self::Vanished => {
                "[stopped early — the window changed while it was read; list again]".to_owned()
            }
            Self::Failed(code) => {
                format!("[stopped early — UI Automation error {code}; list again]")
            }
        }
    }
}

/// What a listing takes.
#[derive(Debug, Clone, Copy)]
enum Selection<'a> {
    /// `tree`: what is on screen, and named or there to be operated.
    Everything,
    /// `find`: the elements whose name contains the (lowercase) text.
    Named(&'a str),
    /// `find` with no text: a window's top-level controls — on each branch
    /// the first element there to be operated, and nothing inside it.
    TopLevel,
}

impl Selection<'_> {
    /// How the head line counts what was taken.
    fn counted_as(self) -> &'static str {
        match self {
            Self::Everything => "elements",
            Self::Named(_) => "elements match",
            Self::TopLevel => "top-level controls",
        }
    }

    /// Whether an element is taken.
    fn takes(self, info: &ElementInfo) -> bool {
        match self {
            Self::Everything => info.listed(),
            Self::Named(text) => !info.offscreen && info.name.to_lowercase().contains(text),
            Self::TopLevel => !info.offscreen && info.interactive(),
        }
    }
}

/// The text of a listing: the head line, one line per element, and — when
/// it stopped early, or came back empty for no visible reason — a note.
fn render(
    title: &str,
    selection: Selection<'_>,
    lines: &[String],
    stopped: Option<&Stopped>,
) -> String {
    let title = if title.is_empty() {
        "(no title)"
    } else {
        title
    };
    let mut out = format!(
        "window \"{title}\" — {} {} (ids last until the next listing)",
        lines.len(),
        selection.counted_as()
    );
    for line in lines {
        out.push('\n');
        out.push_str(line);
    }
    match stopped {
        Some(stopped) => {
            out.push('\n');
            out.push_str(&stopped.note());
        }
        None if lines.is_empty() && !matches!(selection, Selection::Named(_)) => {
            out.push_str(HINT_NOTHING);
        }
        None => {}
    }
    out
}

/// The ids of one listing. Every listing replaces the cache whole, so an
/// id means "this element, until the next listing" — an older listing's
/// id is unknown here, or means the new element at that number.
#[derive(Debug, Default)]
struct IdCache<T> {
    /// The thread the elements were fetched on: the only one that may use them.
    thread: Option<ThreadId>,
    /// The process of the window that was listed, as WINDOWS says of its
    /// handle — not as any element's provider says of itself (0: not read).
    /// An element is acted on as a window of that process only when its
    /// provider names this process too.
    owner: u32,
    /// Id `n` is `entries[n - 1]`.
    entries: Vec<T>,
}

impl<T> IdCache<T> {
    const fn new() -> Self {
        Self {
            thread: None,
            owner: 0,
            entries: Vec::new(),
        }
    }

    /// A new listing of a window of process `owner`: every id of the
    /// previous one is gone.
    fn replace(&mut self, entries: Vec<T>, owner: u32) {
        self.thread = Some(thread::current().id());
        self.owner = owner;
        self.entries = entries;
    }

    /// The element of `id`, on the thread that listed it: `None` for an
    /// id this listing does not have, and on any other thread.
    fn get(&self, id: u32) -> Option<&T> {
        if self.thread != Some(thread::current().id()) {
            return None;
        }
        self.entries.get(usize::try_from(id).ok()?.checked_sub(1)?)
    }
}

/// A UI Automation element behind the id cache's lock.
#[repr(transparent)]
struct Element(IUIAutomationElement);

// SAFETY: an element is only ever *called* on the thread that fetched it —
// `IdCache::get` refuses every other — and it is released wherever the
// cache is next replaced, under the cache's lock. Releasing is all that
// crosses threads; UI Automation's client objects are in-process objects
// of classes registered free-threaded (`CUIAutomation8` and `CUIAutomation`:
// ThreadingModel "Both" in this machine's registry).
unsafe impl Send for Element {}

/// One cached element: the data its line was written from, and the element.
struct Cached {
    info: ElementInfo,
    element: Element,
}

/// The latest listing of the process. Every `tree` / `find` replaces it.
static SNAPSHOT: Mutex<IdCache<Cached>> = Mutex::new(IdCache::new());

/// The id cache, poison-tolerant: a panic in one call must not close UI
/// Automation for good.
fn snapshot() -> MutexGuard<'static, IdCache<Cached>> {
    SNAPSHOT
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One element's cached data as plain data. Every property was asked for
/// in the cache request, so each read is local — no call into the other
/// process.
fn describe(element: &IUIAutomationElement) -> Result<ElementInfo, Error> {
    // SAFETY: `element` is a live interface pointer; each call only reads
    // a value that was cached when the element was fetched.
    unsafe {
        let name = String::from_utf16_lossy(&element.CachedName()?);
        let rect = element.CachedBoundingRectangle()?;
        let rect: Rect = (rect.left, rect.top, rect.right, rect.bottom);
        Ok(ElementInfo {
            kind: control_type_name(element.CachedControlType()?),
            name: clean_text(&name, NAME_CAP),
            rect,
            // A rect with no area is nothing to click: it counts as off the screen.
            offscreen: element.CachedIsOffscreen()?.as_bool()
                || rect.2 <= rect.0
                || rect.3 <= rect.1,
            enabled: element.CachedIsEnabled()?.as_bool(),
            password: element.CachedIsPassword()?.as_bool(),
            patterns: Patterns {
                invoke: element
                    .GetCachedPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: element
                    .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                select: element
                    .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(
                        UIA_SelectionItemPatternId,
                    )
                    .is_ok(),
                value: element
                    .GetCachedPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                expand: element
                    .GetCachedPatternAs::<IUIAutomationExpandCollapsePattern>(
                        UIA_ExpandCollapsePatternId,
                    )
                    .is_ok(),
            },
        })
    }
}

/// Why a window cannot be read — `None` when it can. A program that is
/// not answering is said first: restoring it would not make it answer.
fn unreadable(hung: bool, minimized: bool) -> Option<&'static str> {
    if hung {
        return Some(HUNG);
    }
    minimized.then_some(MINIMIZED)
}

/// The window a listing is about: the first whose title contains the given
/// text (`winctl::find_by_title`'s rule — never one of this app's), or,
/// with none given, the one in front — unless that is this app's own. A
/// window whose program is not answering, or that is minimized, is refused
/// here: nothing could be read from the one, and the other has nothing on
/// screen to list.
fn target(window: Option<&str>) -> Result<usize, String> {
    let hwnd = if let Some(title) = window {
        let found = winctl::find_by_title(title)
            .ok_or_else(|| format!("no window title contains {title:?}"))?;
        HWND(found.handle as _)
    } else {
        // SAFETY: GetForegroundWindow takes nothing and only answers a handle.
        let foreground = unsafe { GetForegroundWindow() };
        if foreground.is_invalid() {
            return Err("no window is in front right now — name a window's title".to_owned());
        }
        let mut pid: u32 = 0;
        // SAFETY: `pid` is live for the call; a stale handle only leaves it 0.
        unsafe {
            let _ = GetWindowThreadProcessId(foreground, Some(&mut pid));
        }
        if pid == std::process::id() {
            return Err(
                "not done: the window in front is this app's own — name another window's title"
                    .to_owned(),
            );
        }
        foreground
    };
    // Windows' own word on the window, before anything is asked of its
    // program: a thread that has not pumped messages for five seconds is
    // hung, and a call into it would sit there until it answers.
    // SAFETY: `hwnd` was a live top-level window a moment ago — one that is
    // gone since answers false to both; IsHungAppWindow and IsIconic only
    // read what Windows already keeps about it.
    let refusal = unsafe { unreadable(IsHungAppWindow(hwnd).as_bool(), IsIconic(hwnd).as_bool()) };
    refusal.map_or(Ok(hwnd.0 as usize), |said| Err(said.to_owned()))
}

/// How long UI Automation waits for the window's program before it gives up
/// on a call: this long to connect to it, and this long for one call in all
/// (milliseconds). The connect time is Windows' own default; the call time
/// is tighter, so a program that stopped answering holds the agent's one
/// worker thread for seconds, not for the default 20 s per call.
const CONNECT_TIMEOUT_MS: u32 = 2000;
const TRANSACTION_TIMEOUT_MS: u32 = 10_000;

/// UI Automation's client object. A fresh one per call: it is cheap, and
/// nothing of it is kept past the call. Its timeouts are set first, before
/// it is used. They belong to the Windows 8 class (`CUIAutomation8`): the
/// object of the older class has no interface to set them on (measured
/// 2026-12-20 — a query for it is refused), so that one is asked for only
/// when the newer class cannot be made, and its calls then run under
/// Windows' own defaults. The walk's own time budget holds either way.
fn automation() -> Result<IUIAutomation, String> {
    ensure_com()?;
    // SAFETY: the class is UI Automation's own; no outer object is passed.
    let timed: Result<IUIAutomation2, _> =
        unsafe { CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) };
    if let Ok(timed) = timed {
        // SAFETY: `timed` is live; each call only sets a number on it.
        unsafe {
            // Both are set even when the first is refused: one bound is
            // better than none.
            let _ = timed.SetConnectionTimeout(CONNECT_TIMEOUT_MS);
            let _ = timed.SetTransactionTimeout(TRANSACTION_TIMEOUT_MS);
        }
        // The same object, as the interface every call takes.
        return Ok((*timed).clone());
    }
    // SAFETY: the class is UI Automation's own; no outer object is passed.
    unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }
        .map_err(|err| failed("UI Automation could not be started", &err))
}

/// What every visited element is read with: its properties and patterns
/// come in the same call that fetches the element — one call into the
/// other process per element, which is the walk's speed.
fn cache_request(uia: &IUIAutomation) -> Result<IUIAutomationCacheRequest, String> {
    let properties = [
        UIA_NamePropertyId,
        UIA_ControlTypePropertyId,
        UIA_BoundingRectanglePropertyId,
        UIA_IsEnabledPropertyId,
        UIA_IsOffscreenPropertyId,
        UIA_IsPasswordPropertyId,
    ];
    let patterns = [
        UIA_InvokePatternId,
        UIA_TogglePatternId,
        UIA_SelectionItemPatternId,
        UIA_ValuePatternId,
        UIA_ExpandCollapsePatternId,
    ];
    // SAFETY: `uia` is live; each call only adds an id to the request it made.
    unsafe {
        let cache = uia
            .CreateCacheRequest()
            .map_err(|err| failed("a cache request could not be made", &err))?;
        for property in properties {
            cache
                .AddProperty(property)
                .map_err(|err| failed("the cache request was refused", &err))?;
        }
        for pattern in patterns {
            cache
                .AddPattern(pattern)
                .map_err(|err| failed("the cache request was refused", &err))?;
        }
        Ok(cache)
    }
}

/// Whether a listing that began `elapsed` ago has used up its time.
fn out_of_time(elapsed: Duration) -> bool {
    elapsed >= WALK_BUDGET
}

/// Whether visit number `visits` — the window itself is 0 — is one a walk
/// asks for the brake on: before the first, and then every
/// [`BRAKE_EVERY`]-th.
fn brake_due(visits: usize) -> bool {
    visits.is_multiple_of(BRAKE_EVERY)
}

/// [`Walk::ended`]'s rule: why a walk ends before an element is read —
/// `None` while it may go on. The brake is said first: when both end the
/// walk, what the person did is the thing to know.
fn halt(elapsed: Duration, braked: bool) -> Option<Stopped> {
    if braked {
        return Some(Stopped::Braked);
    }
    out_of_time(elapsed).then_some(Stopped::Timed)
}

/// One depth-first walk with a budget. It goes through the CONTROL view —
/// the tree a screen reader walks: every control and every named label,
/// without the layout-only panes, scrollbar parts and grid cells the raw
/// view carries, which would spend the element budget on what the model
/// cannot act on.
struct Walk<'a> {
    walker: &'a IUIAutomationTreeWalker,
    cache: &'a IUIAutomationCacheRequest,
    selection: Selection<'a>,
    /// How many elements the listing may have.
    limit: usize,
    found: Vec<Cached>,
    visits_left: usize,
    /// When the listing began: the walk ends when [`WALK_BUDGET`] is used up.
    started: Instant,
    stopped: Option<Stopped>,
}

impl Walk<'_> {
    /// Read `element` (depth 0 is the window), then its children, then the
    /// next branch. Before an element is read, the walk asks whether its
    /// time is used up, or the person braked the turn — and ends there.
    fn visit(&mut self, element: &IUIAutomationElement, depth: usize) {
        if self.stopped.is_some() {
            return;
        }
        // The window itself is visit 0; the visits made are what is gone
        // from `visits_left`.
        if let Some(why) = self.ended(MAX_VISITS - self.visits_left) {
            self.stopped = Some(why);
            return;
        }
        let info = match describe(element) {
            Ok(info) => info,
            // A read from the cache is local: failing means the element went away.
            Err(_) => {
                self.stopped = Some(Stopped::Vanished);
                return;
            }
        };
        // Asked before the data is moved into the listing.
        let operated = info.interactive();
        if self.selection.takes(&info) {
            self.found.push(Cached {
                info,
                element: Element(element.clone()),
            });
            if self.found.len() >= self.limit {
                self.stopped = Some(Stopped::Full);
                return;
            }
        }
        // A top-level listing stops at an element there to be operated:
        // what it holds is inside it, not beside it.
        if matches!(self.selection, Selection::TopLevel) && operated {
            return;
        }
        if depth >= MAX_DEPTH {
            // Said only when something really was left out below.
            let had_children = self.child(element).is_some();
            if self.stopped.is_none() && had_children {
                self.stopped = Some(Stopped::Depth);
            }
            return;
        }
        let mut child = self.child(element);
        while let Some(current) = child {
            if self.visits_left == 0 {
                self.stopped = Some(Stopped::Walk);
                return;
            }
            self.visits_left -= 1;
            self.visit(&current, depth + 1);
            if self.stopped.is_some() {
                return;
            }
            child = self.sibling(&current);
        }
    }

    /// Why the walk ends before the element of visit number `visits` is
    /// read — `None` while it may go on. The clock is asked on every visit;
    /// the brake before the first one and then every [`BRAKE_EVERY`]-th.
    fn ended(&self, visits: usize) -> Option<Stopped> {
        halt(
            self.started.elapsed(),
            brake_due(visits) && super::stop::stopped(),
        )
    }

    /// The element's first child in the control view, read with the cache.
    fn child(&mut self, element: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        let cache = self.cache;
        self.neighbour(|walker| unsafe { walker.GetFirstChildElementBuildCache(element, cache) })
    }

    /// The element's next sibling, read with the cache.
    fn sibling(&mut self, element: &IUIAutomationElement) -> Option<IUIAutomationElement> {
        let cache = self.cache;
        self.neighbour(|walker| unsafe { walker.GetNextSiblingElementBuildCache(element, cache) })
    }

    /// What a call for a relation answered: the element, `None` when there
    /// is none, and — for any other failure — a stop.
    fn neighbour(
        &mut self,
        fetch: impl FnOnce(&IUIAutomationTreeWalker) -> Result<IUIAutomationElement, Error>,
    ) -> Option<IUIAutomationElement> {
        match fetch(self.walker) {
            Ok(element) => Some(element),
            // There is no such element: UI Automation answers an empty
            // interface, which windows-rs hands back as this error.
            Err(err) if err.code() == Error::empty().code() => None,
            Err(err) => {
                self.stopped = Some(if gone(&err) {
                    Stopped::Vanished
                } else {
                    Stopped::Failed(code(&err))
                });
                None
            }
        }
    }
}

/// A listing as taken: the window's title, a line per element, and why it
/// stopped if it did.
struct Taken {
    title: String,
    lines: Vec<String>,
    stopped: Option<Stopped>,
}

/// Take a new listing of a window's controls — the walk, and the id cache
/// it replaces. `max` is clamped to 1..=[`MAX_ELEMENTS`]. A walk that runs
/// out of its [`WALK_BUDGET`], or that the person's brake ends, is still a
/// listing: what was read is listed, and the last line says why it is
/// partial.
fn take(window: Option<&str>, selection: Selection<'_>, max: usize) -> Result<Taken, String> {
    let hwnd = target(window)?;
    // The listed window's process, from Windows: what an element's own
    // claim of its process is held against before anything is sent to a
    // window the element names.
    let mut owner = 0u32;
    // SAFETY: `hwnd` was a live top-level window a moment ago; `owner` is
    // live for the call, and a handle gone since only leaves it 0.
    unsafe {
        let _ = GetWindowThreadProcessId(HWND(hwnd as _), Some(&mut owner));
    }
    // The listing's time runs from here: the window's own element, and
    // every visit after it, is a call into a program that may be slow.
    let started = Instant::now();
    let uia = automation()?;
    let cache = cache_request(&uia)?;
    // SAFETY: `uia` is live and takes no pointer.
    let walker = unsafe { uia.ControlViewWalker() }
        .map_err(|err| failed("UI Automation's control view could not be opened", &err))?;
    // SAFETY: `hwnd` was just read from the system — a window that is gone
    // fails the call; `cache` is live.
    let root = unsafe { uia.ElementFromHandleBuildCache(HWND(hwnd as _), &cache) }
        .map_err(|err| failed("the window could not be read", &err))?;
    // The window element's name is the window's title.
    let title = describe(&root).map(|info| info.name).unwrap_or_default();
    let mut walk = Walk {
        walker: &walker,
        cache: &cache,
        selection,
        limit: max.clamp(1, MAX_ELEMENTS),
        found: Vec::new(),
        visits_left: MAX_VISITS,
        started,
        stopped: None,
    };
    walk.visit(&root, 0);
    let lines: Vec<String> = walk
        .found
        .iter()
        .enumerate()
        .map(|(index, cached)| line(index as u32 + 1, &cached.info))
        .collect();
    let taken = Taken {
        title,
        lines,
        stopped: walk.stopped,
    };
    snapshot().replace(walk.found, owner);
    Ok(taken)
}

/// List a window's controls, depth-first: every element that is on screen
/// and named, or there to be operated — at most `max` of them (clamped to
/// 1..=600). The first line names the window and counts the elements; the
/// last says when the walk stopped early. `window` is a title substring
/// (`None`: the window in front). Every call is a new listing: the ids it
/// gives are good until the next `tree` / `find`.
pub fn tree(window: Option<&str>, max: usize) -> Result<String, String> {
    let taken = take(window, Selection::Everything, max)?;
    Ok(render(
        &taken.title,
        Selection::Everything,
        &taken.lines,
        taken.stopped.as_ref(),
    ))
}

/// What a `find` asks for: `raw` is the text as it was given, `cleaned`
/// what is left of it once each control, invisible or bracket character is
/// a space (`clean_text`) and it is lower case. No text at all asks for the
/// window's top-level controls. A text that is not empty yet has nothing
/// left is refused: it can match no name as a listing writes them, and
/// answered with the top-level controls it would read as a find that found
/// them. The selection borrows `cleaned` alone.
fn selection_for<'a>(raw: &str, cleaned: &'a str) -> Result<Selection<'a>, String> {
    if raw.is_empty() {
        return Ok(Selection::TopLevel);
    }
    if cleaned.is_empty() {
        return Err(NOTHING_TO_FIND.to_owned());
    }
    Ok(Selection::Named(cleaned))
}

/// Find a window's controls by name: those whose name contains `text`,
/// case-insensitively — and with no text, the window's top-level controls
/// only (on each branch the first element there to be operated). A text
/// that is not empty yet has nothing in it once invisible characters are
/// removed is refused, before any window is looked at. Same lines, and the
/// same rule for ids, as [`tree`].
pub fn find(window: Option<&str>, text: &str, max: usize) -> Result<String, String> {
    let cleaned = clean_text(text, NAME_CAP).to_lowercase();
    let selection = selection_for(text, &cleaned)?;
    let taken = take(window, selection, max)?;
    Ok(render(
        &taken.title,
        selection,
        &taken.lines,
        taken.stopped.as_ref(),
    ))
}

/// Whether the control type an element has NOW is another than the one its
/// line named. A type no line knows is "control" either way: never a change.
fn type_changed(listed: &'static str, current: UIA_CONTROLTYPE_ID) -> bool {
    control_type_name(current) != listed
}

/// That the element behind an id is still the control its line named — or
/// the answer instead. An id is good until the next listing, but a window
/// that closed, and a handle Windows gave to a new one, can leave the
/// cached element answering for a different control: its type is asked once
/// more before anything is done to it, and a control of another type is not
/// acted on. A read that failed for another reason is no difference — the
/// calls that follow say whether the control is still there.
fn still_listed_control(found: &Cached) -> Result<(), String> {
    // SAFETY: the element of `found` is the cached element of a listing on
    // this thread, kept alive by the cache for as long as its lock is held;
    // the call only reads one property of it.
    match unsafe { found.element.0.CurrentControlType() } {
        Ok(current) if type_changed(found.info.kind, current) => Err(GONE.to_owned()),
        Ok(_) => Ok(()),
        Err(ref err) if gone(err) => Err(GONE.to_owned()),
        Err(_) => Ok(()),
    }
}

/// Press the control a listing gave the id of: invoke it, toggle it,
/// select it, or expand it — whichever it takes, in that order. A control
/// that went off the screen since the listing is scrolled back first. The
/// outcome names the control; a control none of this applies to says where
/// to click instead. A control of another type answering for the id now is
/// not pressed: it is `GONE`.
pub fn press(id: u32) -> Result<String, String> {
    ensure_com()?;
    let snapshot = snapshot();
    let Some(found) = snapshot.get(id) else {
        return Err(unknown_id(id));
    };
    let element = &found.element.0;
    let label = label(&found.info);
    // Asked first: the element is still the control its line named.
    still_listed_control(found)?;
    // SAFETY: `element` is the cached element of a listing on this thread,
    // held alive by the cache for as long as the lock is; every call only
    // reads it or acts on it, and each answer is checked.
    unsafe {
        match element.CurrentIsOffscreen() {
            // Off the screen since the listing (scrolled away, window moved): bring it back first.
            Ok(offscreen) if offscreen.as_bool() => {
                // Best-effort: a control that cannot scroll into view is pressed where it is.
                if let Ok(scroll) = element
                    .GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId)
                {
                    let _ = scroll.ScrollIntoView();
                }
            }
            Ok(_) => {}
            Err(ref err) if gone(err) => return Err(GONE.to_owned()),
            // The flag could not be read: the action below says whether the control is still there.
            Err(_) => {}
        }
        if let Ok(invoke) =
            element.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
        {
            return invoke
                .Invoke()
                .map(|()| format!("pressed {label}"))
                .map_err(|err| failed("the control could not be pressed", &err));
        }
        if let Ok(toggle) =
            element.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
        {
            return toggle
                .Toggle()
                .map(|()| format!("pressed {label}"))
                .map_err(|err| failed("the control could not be pressed", &err));
        }
        if let Ok(select) = element
            .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
        {
            return select
                .Select()
                .map(|()| format!("pressed {label}"))
                .map_err(|err| failed("the control could not be pressed", &err));
        }
        if let Ok(expand) = element
            .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
        {
            return expand
                .Expand()
                .map(|()| format!("pressed {label}"))
                .map_err(|err| failed("the control could not be pressed", &err));
        }
    }
    Err(format!(
        "{label} takes none of the press actions — {}",
        click_advice(&found.info)
    ))
}

/// How long a classic field gets to take one key of the notice below.
const NOTICE_WAIT_MS: u32 = 1000;

/// Set the text of the control a listing gave the id of, through its value
/// pattern — a field is replaced whole, no key is sent. The outcome counts
/// the characters; the text itself is never in it, nor in any error. A
/// control of another type answering for the id now is not written to: it
/// is `GONE`.
///
/// A field of a classic program (an Edit or RichEdit window) is then told
/// of its new text the way a typed key tells it, and asked what it holds
/// now ([`noticed`]): set by value alone, such a program is never told —
/// measured 2026-12-20 on Character Map, whose Copy button waited on.
pub fn set_text(id: u32, text: &str) -> Result<String, String> {
    let count = text.chars().count();
    if count > TEXT_MAX_CHARS {
        return Err(format!(
            "the text is longer than {TEXT_MAX_CHARS} characters — set it in parts"
        ));
    }
    ensure_com()?;
    let snapshot = snapshot();
    let Some(found) = snapshot.get(id) else {
        return Err(unknown_id(id));
    };
    let label = label(&found.info);
    // The process of the window that was listed, from Windows — what the
    // element's own claim is held against before a key goes anywhere.
    let owner = snapshot.owner;
    // Asked first: the element is still the control its line named.
    still_listed_control(found)?;
    // SAFETY: `element` is the cached element of a listing on this thread,
    // held alive by the cache for as long as the lock is; the value pattern
    // is got from it and every answer is checked.
    let pattern = unsafe {
        found
            .element
            .0
            .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
    };
    match pattern {
        Ok(pattern) => {
            // SAFETY: the pattern was just obtained from that element; the
            // BSTR is alive for the call.
            match unsafe { pattern.SetValue(&BSTR::from(text)) } {
                Ok(()) => {
                    match noticed(&found.element.0, &pattern, text, found.info.password, owner) {
                        Ok(true) => Ok(format!("set the value of {label} ({count} characters)")),
                        Ok(false) => Err(format!(
                            "{label} took the value but did not keep it once it was typed into — {} \
                         and type instead",
                            click_advice(&found.info)
                        )),
                        Err(ref err) if gone(err) => Err(GONE.to_owned()),
                        // The value is set; only the asking back failed.
                        Err(_) => Ok(format!("set the value of {label} ({count} characters)")),
                    }
                }
                Err(ref err) if gone(err) => Err(GONE.to_owned()),
                Err(_) => Err(format!(
                    "{label} refused the value (it may be read-only) — {} and type instead",
                    click_advice(&found.info)
                )),
            }
        }
        Err(ref err) if gone(err) => Err(GONE.to_owned()),
        // It has no value to set.
        Err(_) => Err(format!(
            "{label} cannot be set by value — {} and type instead",
            click_advice(&found.info)
        )),
    }
}

/// Whether a classic program's field still holds `text` after it was told
/// of it. A classic field (an Edit or RichEdit window) sends its parent an
/// EN_CHANGE for what a person types, not for text set on it (documented
/// for multi-line Edit and RichEdit) — so the program's own logic, enabled
/// buttons and validation included, never runs. Two keys, a space and
/// Backspace, each as a whole press, go to the field's window — a window of
/// the control's own program, checked ([`classic_field`]): not through
/// the keyboard, so no focus is taken and no other window gets a key, and
/// the text is what it was. Then the value is read back: a field that made
/// something else of the two keys (a mask, a number-only field) gets
/// `text` set once more and answers `false`. A password field is not asked
/// (its value is masked when read), a field that is not a window of a
/// classic program is told by the value pattern itself: both answer `true`.
/// `Err` when the element is gone.
fn noticed(
    element: &IUIAutomationElement,
    pattern: &IUIAutomationValuePattern,
    text: &str,
    password: bool,
    owner: u32,
) -> Result<bool, Error> {
    let Some(field) = classic_field(element, owner) else {
        return Ok(true);
    };
    // A lone Backspace character took nothing back (measured 2026-12-20 on
    // Character Map's RichEdit); the whole press does.
    let told = tap(field, VK_SPACE, u16::from(b' ')) & tap(field, VK_BACK, 0x08);
    if !told {
        // A key the field did not take could have left the space in it: the
        // text is set once more, so what the field holds is what was asked
        // for — whether or not the program was told (a password field
        // cannot be asked, so this is its only safeguard).
        // SAFETY: as for the first SetValue: the BSTR is alive for the call.
        unsafe { pattern.SetValue(&BSTR::from(text))? };
    }
    if password {
        return Ok(true);
    }
    // SAFETY: the pattern belongs to `element`, which the caller keeps
    // alive; the BSTR is the call's to read.
    let value = unsafe { pattern.CurrentValue()? };
    if holds(&value.to_string(), text) {
        return Ok(true);
    }
    // SAFETY: as for the first SetValue: the BSTR is alive for the call.
    unsafe { pattern.SetValue(&BSTR::from(text))? };
    Ok(false)
}

/// One key as a person pressing it makes it — down, the character, up — to
/// the field's window alone. A field whose program does not answer in time
/// is left alone, not waited for. `false` when any of the three messages
/// was not delivered.
fn tap(field: HWND, key: VIRTUAL_KEY, character: u16) -> bool {
    // SAFETY: MapVirtualKeyW reads Windows' own key table and nothing else.
    let mapped = unsafe { MapVirtualKeyW(u32::from(key.0), MAPVK_VK_TO_VSC) } & 0xFF;
    let scan = match mapped {
        0 if key == VK_SPACE => 0x39,
        0 if key == VK_BACK => 0x0E,
        _ => mapped,
    };
    [(WM_KEYDOWN, false), (WM_CHAR, false), (WM_KEYUP, true)]
        .into_iter()
        .fold(true, |told, (message, up)| {
            // The low word is the repeat count (one); bits 16-23 the scan
            // code; bits 30 and 31 say the key was up and is changing — on
            // the up.
            let bits = 1 | (scan << 16) | if up { 0xC000_0000 } else { 0 };
            let carried = if message == WM_CHAR {
                usize::from(character)
            } else {
                usize::from(key.0)
            };
            // SAFETY: WM_KEYDOWN, WM_CHAR and WM_KEYUP carry a key code and
            // no pointer; the field is the window of a live element. The
            // call's own answer says whether the message was delivered (the
            // message's result goes elsewhere).
            let delivered = unsafe {
                SendMessageTimeoutW(
                    field,
                    message,
                    WPARAM(carried),
                    LPARAM(bits as isize),
                    SMTO_ABORTIFHUNG,
                    NOTICE_WAIT_MS,
                    None,
                )
                .0
            } != 0;
            told && delivered
        })
}

/// Whether a field's value, as UI Automation reads it back, is `text`.
/// RichEdit's provider ends a value with a line break the text never had
/// (measured 2026-12-20: "ab" reads back "ab\r"), so one final line break
/// weighs nothing — and nothing else does.
fn holds(value: &str, text: &str) -> bool {
    value
        .strip_prefix(text)
        .is_some_and(|after| matches!(after, "" | "\r" | "\n" | "\r\n"))
}

/// The window of a classic program's text field, when the element is one —
/// and only when that window belongs to the listed window's own process.
/// The handle is whatever the element's provider names, and the two notice
/// keys go to the window it names: a provider naming another program's field
/// would have them sent there (a security review finding, 2026-12-20), with
/// this app's rights when it runs elevated. So the window's process — as
/// WINDOWS says of the handle — must be the process of the window that was
/// listed, and the element must claim that same process: a provider can say
/// what it likes of its own process, but not of the window that was asked
/// for (a final security review note, 2026-12-20). Anything else is no
/// classic field, and is told by the value alone.
fn classic_field(element: &IUIAutomationElement, listed: u32) -> Option<HWND> {
    // SAFETY: reads one property of an element the caller keeps alive.
    let field = unsafe { element.CurrentNativeWindowHandle() }.ok()?;
    if field.is_invalid() {
        return None;
    }
    // SAFETY: reads one property of an element the caller keeps alive.
    let claimed = unsafe { element.CurrentProcessId() }.ok()?;
    let mut window_owner = 0u32;
    // SAFETY: the handle is any value a provider gave; this only reads what
    // Windows keeps about it, and answers 0 for no window of any process.
    let _ = unsafe { GetWindowThreadProcessId(field, Some(&mut window_owner)) };
    if !same_process(window_owner, claimed, listed) {
        return None;
    }
    is_classic_window(field).then_some(field)
}

/// Whether a window an element named is the listed window's process's own:
/// the window's process and the element's claim are both the process of the
/// window that was listed — and one was read (a listing whose window's
/// process could not be read matches nothing).
fn same_process(window_owner: u32, claimed: i32, listed: u32) -> bool {
    listed != 0 && window_owner == listed && claimed >= 0 && claimed as u32 == listed
}

/// Whether the field window `field` is of the classic kind (Edit or
/// RichEdit) — the class half of [`classic_field`].
fn is_classic_window(field: HWND) -> bool {
    let mut name = [0u16; 40];
    // SAFETY: the buffer is this call's, and as long as the call.
    let length = unsafe { GetClassNameW(field, &mut name) }.clamp(0, name.len() as i32) as usize;
    let name = String::from_utf16_lossy(&name[..length]).to_ascii_uppercase();
    is_classic_field(&name)
}

/// Whether a window class is a classic program's text field: Edit, or a
/// RichEdit (RICHEDIT50W, RICHEDIT20A, RICHEDITD2D…). `class` in upper
/// case.
fn is_classic_field(class: &str) -> bool {
    class == "EDIT" || class.starts_with("RICHEDIT")
}

/// The middle of a rect — where a click lands.
fn centre(rect: Rect) -> (i32, i32) {
    (
        ((i64::from(rect.0) + i64::from(rect.2)) / 2) as i32,
        ((i64::from(rect.1) + i64::from(rect.3)) / 2) as i32,
    )
}

/// What to do instead, when a control cannot be pressed or filled from
/// here: click where the listing says it is. The point is data the model
/// needs in the tool's result (invariant 6 keeps it out of logs, not out
/// of this answer).
fn click_advice(info: &ElementInfo) -> String {
    let (left, top, right, bottom) = info.rect;
    if right > left && bottom > top {
        let (x, y) = centre(info.rect);
        format!("click its centre ({x}, {y}) instead")
    } else {
        "it has no rectangle on screen — take a screenshot and click it there instead".to_owned()
    }
}

/// The error UI Automation answers for an element that no longer exists.
fn gone(err: &Error) -> bool {
    err.code() == HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32)
}

/// An error's code as text.
fn code(err: &Error) -> String {
    format!("0x{:08X}", err.code().0 as u32)
}

/// A failed UI Automation call as tool text — `what` was being done. The
/// system's own message is not used (it is localised, and long): only the
/// code; an element that is gone says so, since that is the one to act on.
fn failed(what: &str, err: &Error) -> String {
    if gone(err) {
        format!("{what}: {GONE}")
    } else {
        format!("{what} (UI Automation error {})", code(err))
    }
}

/// Said for an id the latest listing does not have.
fn unknown_id(id: u32) -> String {
    format!(
        "no control has the id {id} — ids are only those of the latest listing; \
         list the window's controls again"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    // The live test asks the client object for its timeout interface.
    use windows::core::Interface;

    /// An element as the tests write it: on screen, enabled, taking no pattern.
    fn control(kind: &'static str, name: &str, rect: Rect) -> ElementInfo {
        ElementInfo {
            kind,
            name: name.to_owned(),
            rect,
            enabled: true,
            offscreen: false,
            password: false,
            patterns: Patterns::default(),
        }
    }

    fn button(name: &str) -> ElementInfo {
        control("button", name, (412, 88, 468, 112))
    }

    #[test]
    fn line_shows_id_type_name_rect_flags_and_patterns() {
        let mut save = button("Save");
        save.patterns.invoke = true;
        assert_eq!(
            line(17, &save),
            "[17] button \"Save\" rect=(412,88,468,112) enabled | invoke"
        );
        // Every pattern, always in the same order.
        let mut all = control("checkbox", "Wrap around", (0, 0, 10, 10));
        all.patterns = Patterns {
            invoke: true,
            toggle: true,
            select: true,
            value: true,
            expand: true,
        };
        assert_eq!(
            line(1, &all),
            "[1] checkbox \"Wrap around\" rect=(0,0,10,10) enabled | invoke, toggle, select, value, \
             expandcollapse"
        );
        // The flags that are set, and nothing for those that are not.
        let mut field = control("edit", "Password", (-5, 20, 95, 40));
        field.enabled = false;
        field.password = true;
        field.patterns.value = true;
        assert_eq!(
            line(2, &field),
            "[2] edit \"Password\" rect=(-5,20,95,40) disabled password | value"
        );
        // No name: none is invented; no pattern: nothing follows the rect.
        assert_eq!(
            line(3, &control("text", "", (1, 2, 3, 4))),
            "[3] text rect=(1,2,3,4) enabled"
        );
        // The formatter knows the off-screen flag, for data that carries it.
        let mut away = button("Later");
        away.offscreen = true;
        assert_eq!(
            line(4, &away),
            "[4] button \"Later\" rect=(412,88,468,112) enabled offscreen"
        );
    }

    #[test]
    fn a_tree_line_needs_the_screen_and_a_name_or_a_use() {
        let mut info = control("text", "Total: 12", (0, 0, 50, 12));
        assert!(info.listed(), "a named label on screen");
        info.name.clear();
        assert!(!info.listed(), "a nameless label is nothing to the model");
        info.kind = "button";
        assert!(info.listed(), "a nameless control can still be pressed");
        info.offscreen = true;
        assert!(
            !info.listed(),
            "what is off the screen is not operated blind"
        );
    }

    #[test]
    fn a_control_is_interactive_by_pattern_or_by_what_it_is() {
        let mut info = control("image", "Logo", (0, 0, 9, 9));
        assert!(!info.interactive());
        info.patterns.invoke = true;
        assert!(info.interactive(), "an image that can be clicked");
        assert!(control("edit", "", (0, 0, 9, 9)).interactive());
        assert!(control("listitem", "", (0, 0, 9, 9)).interactive());
        // Containers hold controls; they are none themselves.
        assert!(!control("pane", "", (0, 0, 9, 9)).interactive());
        assert!(!control("menubar", "", (0, 0, 9, 9)).interactive());
        assert!(!control("window", "Untitled", (0, 0, 9, 9)).interactive());
    }

    #[test]
    fn control_types_are_named_as_lines_show_them() {
        use windows::Win32::UI::Accessibility::{
            UIA_ButtonControlTypeId, UIA_CheckBoxControlTypeId, UIA_DocumentControlTypeId,
            UIA_EditControlTypeId, UIA_MenuItemControlTypeId, UIA_TextControlTypeId,
        };

        assert_eq!(control_type_name(UIA_ButtonControlTypeId), "button");
        assert_eq!(control_type_name(UIA_EditControlTypeId), "edit");
        assert_eq!(control_type_name(UIA_TextControlTypeId), "text");
        assert_eq!(control_type_name(UIA_CheckBoxControlTypeId), "checkbox");
        assert_eq!(control_type_name(UIA_MenuItemControlTypeId), "menuitem");
        assert_eq!(control_type_name(UIA_DocumentControlTypeId), "document");
        assert_eq!(control_type_name(UIA_CONTROLTYPE_ID(49_999)), "control");
    }

    #[test]
    fn selection_takes_by_rule() {
        let mut save = button("Save as…");
        assert!(Selection::Everything.takes(&save));
        assert!(
            Selection::Named("save a").takes(&save),
            "case does not count"
        );
        assert!(!Selection::Named("zzz").takes(&save));
        assert!(Selection::TopLevel.takes(&save));
        // An unnamed label: in the tree, not in a top-level listing, and never found by name.
        let label = control("text", "", (0, 0, 9, 9));
        assert!(!Selection::Everything.takes(&label));
        assert!(!Selection::TopLevel.takes(&label));
        // Off the screen: nothing takes it.
        save.offscreen = true;
        assert!(!Selection::Everything.takes(&save));
        assert!(!Selection::Named("save").takes(&save));
        assert!(!Selection::TopLevel.takes(&save));
    }

    #[test]
    fn render_writes_the_head_line_the_elements_and_the_last_word() {
        let lines = vec!["[1] window \"Untitled - Notepad\" rect=(0,0,800,600) enabled".to_owned()];
        let text = render("Untitled - Notepad", Selection::Everything, &lines, None);
        assert_eq!(
            text,
            "window \"Untitled - Notepad\" — 1 elements (ids last until the next listing)\n\
             [1] window \"Untitled - Notepad\" rect=(0,0,800,600) enabled"
        );
        // How the count is said depends on what was asked.
        assert!(
            render("", Selection::Named("a"), &[], None)
                .starts_with("window \"(no title)\" — 0 elements match (")
        );
        assert!(
            render("W", Selection::TopLevel, &[], None)
                .starts_with("window \"W\" — 0 top-level controls (")
        );
        // An empty listing that should not be empty says why it might be; an empty find does not.
        assert!(render("W", Selection::Everything, &[], None).ends_with(HINT_NOTHING));
        assert!(render("W", Selection::TopLevel, &[], None).ends_with(HINT_NOTHING));
        assert!(!render("W", Selection::Named("a"), &[], None).contains("no element listed"));
        // Stopping early is the last line, in brackets, and it is said instead of the hint.
        let text = render("W", Selection::Everything, &[], Some(&Stopped::Full));
        assert_eq!(text.lines().last(), Some(Stopped::Full.note().as_str()));
        assert!(text.lines().count() == 2);
        assert_eq!(
            Stopped::Depth.note(),
            format!("[stopped early — controls deeper than {MAX_DEPTH} levels were not read]")
        );
        assert_eq!(
            Stopped::Failed("0x80004005".to_owned()).note(),
            "[stopped early — UI Automation error 0x80004005; list again]"
        );
        for stopped in [
            Stopped::Full,
            Stopped::Walk,
            Stopped::Depth,
            Stopped::Timed,
            Stopped::Braked,
            Stopped::Vanished,
        ] {
            assert!(stopped.note().starts_with("[stopped"), "{}", stopped.note());
        }
    }

    #[test]
    fn a_listing_ends_when_its_time_is_used_up() {
        assert!(!out_of_time(Duration::ZERO), "a listing that just began");
        assert!(
            !out_of_time(WALK_BUDGET - Duration::from_millis(1)),
            "the last moment inside the budget"
        );
        assert!(out_of_time(WALK_BUDGET), "the budget's edge");
        assert!(
            out_of_time(WALK_BUDGET + Duration::from_secs(3_600)),
            "long past it"
        );
        // Nothing else ending the walk, the time ends it — and only then.
        assert_eq!(halt(Duration::ZERO, false), None);
        assert_eq!(halt(WALK_BUDGET - Duration::from_nanos(1), false), None);
        assert_eq!(halt(WALK_BUDGET, false), Some(Stopped::Timed));
        // The last line says the time ran out, that the listing is partial,
        // what to do instead — and the budget's own number.
        assert_eq!(WALK_BUDGET, Duration::from_secs(15), "the reviewed budget");
        assert_eq!(
            Stopped::Timed.note(),
            "[stopped early — the window is slow to answer and the listing's 15 s ran out, so \
             it is partial; list again, or take a screenshot]"
        );
    }

    #[test]
    fn the_brake_ends_a_listing_and_is_asked_for_before_the_first_visit_and_every_sixteenth() {
        // Visit 0 is the window itself: the brake is asked for before
        // anything is read, and then on every sixteenth visit.
        let asked: Vec<usize> = (0..BRAKE_EVERY * 3 + 1)
            .filter(|&visits| brake_due(visits))
            .collect();
        assert_eq!(asked, vec![0, 16, 32, 48]);
        assert!(
            !brake_due(usize::MAX),
            "no visit is special beyond the step"
        );
        // A brake ends the walk at once, whatever the clock says — and when
        // both end it, what the person did is the thing said.
        assert_eq!(halt(Duration::ZERO, true), Some(Stopped::Braked));
        assert_eq!(halt(WALK_BUDGET, true), Some(Stopped::Braked));
        // The note says what stopped the turn — the brake's own words for
        // it, by its reason (0.21.0). The brake is process-wide: the tests
        // that set it run one at a time.
        let _one_at_a_time = super::super::stop::BRAKE_TESTS
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        use super::super::stop::{StopReason, begin_turn, brake};
        for (reason, words) in [
            (StopReason::Key, "you pressed Esc 3 times"),
            (StopReason::Button, "you pressed Stop"),
        ] {
            begin_turn();
            brake(reason);
            assert_eq!(
                Stopped::Braked.note(),
                format!(
                    "[stopped early — the person stopped the turn ({words}) while the window was \
                     read, so the listing is partial; list again in a later turn]"
                )
            );
        }
        begin_turn();
    }

    #[test]
    fn the_note_of_a_walk_that_stopped_is_true_for_a_tree_and_for_a_find() {
        // A find by name walks the same elements in the same order: for
        // neither caller is it a way further into the window, so it is no
        // longer given as the thing to do.
        let note = Stopped::Walk.note();
        assert!(!note.ends_with("find by name]"), "{note}");
        assert!(note.contains("a find by name reads no further"), "{note}");
        assert!(note.contains("partial"), "{note}");
        // It is the last line of whichever listing stopped on it.
        for selection in [
            Selection::Everything,
            Selection::Named("save"),
            Selection::TopLevel,
        ] {
            let text = render("W", selection, &[], Some(&Stopped::Walk));
            assert_eq!(text.lines().last(), Some(note.as_str()));
        }
    }

    #[test]
    fn a_window_that_is_hung_or_minimized_is_not_read() {
        assert_eq!(
            unreadable(false, false),
            None,
            "a window that answers and is on screen is read"
        );
        assert_eq!(unreadable(true, false), Some(HUNG));
        assert_eq!(unreadable(false, true), Some(MINIMIZED));
        // Both at once: the program that is not answering is what is said —
        // restoring it would not make it answer.
        assert_eq!(unreadable(true, true), Some(HUNG));
        // Each says what to do instead, and names no text anyone typed.
        assert_eq!(
            HUNG,
            "that window is not answering (its program is hung) — nothing can be read from it \
             yet; wait for it to answer, then list again"
        );
        assert_eq!(
            MINIMIZED,
            "that window is minimized, so none of it is on screen — restore it first \
             (window_arrange with action restore, or window_focus), then list again"
        );
    }

    #[test]
    fn a_find_text_that_cleans_to_nothing_is_refused_and_no_text_is_the_top_level() {
        // No text at all is the top-level listing; a name is that name.
        assert!(matches!(selection_for("", ""), Ok(Selection::TopLevel)));
        assert!(matches!(
            selection_for("Save", "save"),
            Ok(Selection::Named("save"))
        ));
        // Not empty as given, and nothing left once cleaned: an error — not
        // the top-level controls, which would read as a find that found them.
        for raw in ["[", "] [", "\u{200B}", "[\u{200B}]", "   "] {
            let cleaned = clean_text(raw, NAME_CAP).to_lowercase();
            assert!(cleaned.is_empty(), "{raw:?} cleans to nothing");
            assert_eq!(
                selection_for(raw, &cleaned).unwrap_err(),
                NOTHING_TO_FIND,
                "{raw:?}"
            );
        }
        // Through the public function, and before any window is looked at:
        // a window that is not there is not even looked for.
        let err = find(Some("definitely-no-such-window-zz"), "[", 10).unwrap_err();
        assert_eq!(err, NOTHING_TO_FIND);
        let err = find(Some("definitely-no-such-window-zz"), "\u{200B}", 10).unwrap_err();
        assert_eq!(err, NOTHING_TO_FIND);
    }

    #[test]
    fn a_control_of_another_type_is_another_control() {
        use windows::Win32::UI::Accessibility::{UIA_ButtonControlTypeId, UIA_EditControlTypeId};

        assert!(
            !type_changed("button", UIA_ButtonControlTypeId),
            "still the control its line named"
        );
        assert!(
            type_changed("button", UIA_EditControlTypeId),
            "a field answering for a button's id now"
        );
        // A type no line knows is "control" both times: no change is claimed.
        assert!(!type_changed("control", UIA_CONTROLTYPE_ID(49_999)));
        assert!(!type_changed("control", UIA_CONTROLTYPE_ID(59_999)));
    }

    #[test]
    fn the_time_bounds_are_the_reviewed_ones() {
        assert_eq!(
            (CONNECT_TIMEOUT_MS, TRANSACTION_TIMEOUT_MS),
            (2_000, 10_000)
        );
    }

    #[test]
    fn id_cache_is_replaced_whole_by_the_next_listing() {
        let mut cache: IdCache<&str> = IdCache::new();
        assert_eq!(cache.get(1), None, "nothing was listed yet");
        cache.replace(vec!["Save", "Cancel"], 4242);
        assert_eq!(
            cache.owner, 4242,
            "the listed window's process is kept with the ids"
        );
        assert_eq!(cache.entries.len(), 2);
        assert_eq!(cache.get(1), Some(&"Save"));
        assert_eq!(cache.get(2), Some(&"Cancel"));
        assert_eq!(cache.get(0), None, "ids count from 1");
        assert_eq!(cache.get(3), None, "beyond the listing");
        assert_eq!(cache.get(u32::MAX), None);
        // The next listing: the first one's ids are gone for good — an id
        // it does not reuse is unknown, and one it does reuse is the new
        // element at that number.
        cache.replace(vec!["Delete"], 7);
        assert_eq!(cache.get(1), Some(&"Delete"));
        assert_eq!(cache.get(2), None);
    }

    #[test]
    fn id_cache_refuses_another_thread() {
        let mut cache: IdCache<&str> = IdCache::new();
        cache.replace(vec!["Save"], 4242);
        thread::scope(|scope| {
            let elsewhere = scope.spawn(|| cache.get(1)).join().unwrap();
            assert_eq!(
                elsewhere, None,
                "an element is only used on the thread that fetched it"
            );
        });
        assert_eq!(cache.get(1), Some(&"Save"), "and again on its own thread");
    }

    #[test]
    fn click_advice_gives_the_centre_in_screen_pixels() {
        assert_eq!(centre((412, 88, 468, 112)), (440, 100));
        // An odd width: the middle is cut towards zero, never off the control.
        assert_eq!(centre((-1919, 200, -960, 1240)), (-1439, 720));
        assert_eq!(
            click_advice(&button("Save")),
            "click its centre (440, 100) instead"
        );
        // Nothing on screen to click: said so, with no invented point.
        assert_eq!(
            click_advice(&control("button", "", (0, 0, 0, 0))),
            "it has no rectangle on screen — take a screenshot and click it there instead"
        );
    }

    #[test]
    fn errors_say_what_to_do_and_nothing_of_a_text() {
        assert!(unknown_id(999_999).contains("no control has the id 999999"));
        assert!(unknown_id(999_999).contains("list the window's controls again"));
        assert_eq!(
            GONE,
            "that control is gone (its window closed or was rebuilt) — list again"
        );
        // A vanished element and another failure are told apart by text.
        let vanished = Error::from_hresult(HRESULT(UIA_E_ELEMENTNOTAVAILABLE as i32));
        let other = Error::from_hresult(HRESULT(0x80004005_u32 as i32));
        assert!(gone(&vanished) && !gone(&other));
        assert_eq!(
            failed("the window could not be read", &vanished),
            format!("the window could not be read: {GONE}")
        );
        assert_eq!(
            failed("the window could not be read", &other),
            "the window could not be read (UI Automation error 0x80004005)"
        );
        // Too long a text is refused before anything is touched — and the text is not repeated.
        let long = "x".repeat(TEXT_MAX_CHARS + 1);
        let err = set_text(1, &long).unwrap_err();
        assert!(err.contains("4000") && !err.contains("xxxx"), "{err}");
    }

    #[test]
    fn a_value_read_back_is_the_text_with_at_most_one_final_line_break() {
        assert!(holds("ab", "ab"));
        assert!(holds("ab\r", "ab"), "RichEdit's final line break");
        assert!(holds("ab\n", "ab"));
        assert!(holds("ab\r\n", "ab"));
        assert!(holds("ab\r", "ab\r"), "the text's own ending is part of it");
        assert!(!holds("ab\r\r", "ab"));
        assert!(
            !holds("abx", "ab"),
            "a character the field added is not the text"
        );
        // Not the text: a key the field did not take as asked.
        for (value, text) in [("a", "ab"), ("ab ", "ab"), ("", "ab"), ("abc", "ab")] {
            assert!(!holds(value, text), "{value:?} is not {text:?}");
        }
        // Empty text: an empty field, or one final line break.
        assert!(holds("", ""));
        assert!(holds("\r", ""));
        assert!(!holds(" ", ""));
    }

    #[test]
    fn a_classic_field_is_an_edit_or_a_richedit_and_nothing_else() {
        for class in [
            "EDIT",
            "RICHEDIT50W",
            "RICHEDIT60W",
            "RICHEDIT20A",
            "RICHEDITD2D",
        ] {
            assert!(is_classic_field(class), "{class}");
        }
        // A button, a combo box, a dialog, a label: no key goes to these.
        for class in ["BUTTON", "COMBOBOX", "#32770", "STATIC", "LISTBOX", "edit"] {
            assert!(!is_classic_field(class), "{class}");
        }
    }

    /// The process rule of a classic field (a final review note, 2026-12-20:
    /// it compared the window's process with the element's OWN claim alone,
    /// so a provider naming another program's field and claiming that
    /// program passed): the window's process, as Windows says of the
    /// handle, and the element's claim must both be the process of the
    /// window that was listed.
    #[test]
    fn a_field_is_a_window_of_the_listed_window_s_process_only_when_windows_and_the_element_agree()
    {
        assert!(same_process(4242, 4242, 4242));
        // The window is another process's, whatever the element claims.
        assert!(!same_process(7, 4242, 4242));
        assert!(!same_process(0, 4242, 4242));
        // The element claims a process that is neither the window's nor… a
        // process at all.
        assert!(!same_process(4242, 7, 4242));
        assert!(!same_process(4242, -1, 4242));
        // Both agree with each other, but not with the window that was
        // listed: a provider in the listed window's process, naming and
        // claiming another program's field.
        assert!(!same_process(7, 7, 4242));
        // A listing whose own window's process was not read matches nothing.
        assert!(!same_process(0, 0, 0));
        assert!(!same_process(4242, 4242, 0));
    }

    /// The id of the first element line that has `what` right after its id
    /// — a control's kind, or its kind and name.
    fn first_id_where(listing: &str, what: &str) -> Option<u32> {
        let wanted = format!("] {what} ");
        listing
            .lines()
            .filter(|line| line.starts_with('[') && line.contains(&wanted))
            .find_map(|line| line[1..].split_once(']')?.0.parse().ok())
    }

    /// The id of the first element line whose control is of `kind`.
    fn first_id(listing: &str, kind: &str) -> Option<u32> {
        first_id_where(listing, kind)
    }

    /// The id of the first element line whose control is of `kind` AND is
    /// named `name`. By kind alone the first control in tree order is
    /// taken, which is not the control a test means.
    fn first_named_id(listing: &str, kind: &str, name: &str) -> Option<u32> {
        first_id_where(listing, &format!("{kind} \"{name}\""))
    }

    #[test]
    fn a_control_is_found_by_its_kind_and_its_name_not_by_tree_order() {
        // Copy is first in the tree; a test that means Select must say so.
        let listing = render(
            "Character Map",
            Selection::Everything,
            &[
                line(1, &button("Copy")),
                line(2, &control("group", "", (0, 0, 9, 9))),
                line(3, &button("Select")),
            ],
            None,
        );
        assert_eq!(
            first_id(&listing, "button"),
            Some(1),
            "by kind alone: the first in tree order, which is not Select"
        );
        assert_eq!(first_named_id(&listing, "button", "Select"), Some(3));
        assert_eq!(first_named_id(&listing, "button", "Copy"), Some(1));
        // Another kind with that name, or a name that only starts the same,
        // is not it.
        let other = render(
            "W",
            Selection::Everything,
            &[
                line(1, &control("menuitem", "Select", (0, 0, 9, 9))),
                line(2, &control("button", "Selection", (0, 0, 9, 9))),
                line(3, &control("button", "Select all", (0, 0, 9, 9))),
            ],
            None,
        );
        assert_eq!(first_named_id(&other, "button", "Select"), None);
        assert_eq!(first_named_id(&other, "menuitem", "Select"), Some(1));
    }

    // live: starts UI Automation on this machine, and reads nothing else —
    // no window is looked at or touched. It is the one check that the
    // timeouts [`automation`] sets are the ones in force.
    #[test]
    #[ignore = "live: starts UI Automation on this machine"]
    fn live_automation_gets_its_timeouts() {
        let uia = automation().expect("UI Automation starts");
        let timed = uia
            .cast::<IUIAutomation2>()
            .expect("the client object is of the class that has the timeouts (CUIAutomation8)");
        // SAFETY: `timed` is live; each call only reads a number from it.
        let (connection, transaction) = unsafe {
            (
                timed
                    .ConnectionTimeout()
                    .expect("the connection timeout is read"),
                timed
                    .TransactionTimeout()
                    .expect("the transaction timeout is read"),
            )
        };
        assert_eq!(connection, CONNECT_TIMEOUT_MS, "connection timeout");
        assert_eq!(transaction, TRANSACTION_TIMEOUT_MS, "transaction timeout");
    }

    // live: reads nothing but this process — no window is looked at or touched.
    #[test]
    #[ignore = "live: starts UI Automation on this machine"]
    fn live_press_and_set_text_with_an_unknown_id_say_list_again() {
        let err = press(999_999).expect_err("no listing gave that id");
        assert!(err.contains("list the window's controls again"), "{err}");
        let err = set_text(999_999, "never echoed").expect_err("no listing gave that id");
        assert!(err.contains("list the window's controls again"), "{err}");
        assert!(!err.contains("never echoed"), "{err}");
        // A window that is not there is an answer, on either path.
        let err = tree(Some("definitely-no-such-window-zz"), 10).unwrap_err();
        assert!(err.contains("no window title contains"), "{err}");
        let err = find(Some("definitely-no-such-window-zz"), "", 10).unwrap_err();
        assert!(err.contains("no window title contains"), "{err}");
    }

    // live: opens Notepad on the interactive desktop, edits its fresh document, and closes it.
    #[test]
    #[ignore = "live: opens, edits and closes Notepad on the interactive desktop"]
    fn live_notepad_is_listed_found_edited_and_closed() {
        use crate::agent::winctl::{self, test_support as support};

        support::refuse_if_open("Notepad");
        let before: Vec<usize> = winctl::list_windows()
            .iter()
            .map(|window| window.handle)
            .collect();
        let opened = crate::agent::launch::open("notepad.exe").expect("notepad.exe opens");
        let window = support::wait_for_new_window("Notepad", &before, 10).unwrap_or_else(|| {
            panic!("no new window with \"Notepad\" in its title appeared within 10 s ({opened})")
        });
        let guard = support::OpenedWindow(window.handle);
        let is_this_window =
            || winctl::find_by_title("Notepad").map(|found| found.handle) == Some(window.handle);
        assert!(
            is_this_window(),
            "the by-title lookup must find this test's window, not another one"
        );

        // The tree: the window's controls as lines, an editable or document control among them.
        let whole = tree(Some("Notepad"), 80).expect("the Notepad window is read");
        assert!(
            whole.lines().count() >= 3,
            "a head line and at least two controls:\n{whole}"
        );
        assert!(
            [" edit ", " document "]
                .iter()
                .any(|kind| whole.contains(kind)),
            "an editable or document control is listed:\n{whole}"
        );
        // find by name: the window itself, named in its own title.
        let by_name = find(Some("Notepad"), "notepad", 10).expect("a find by name runs");
        assert!(
            by_name.lines().count() >= 2,
            "the window is named in its own title:\n{by_name}"
        );
        // find with no text: the window's top-level controls. It is the
        // LATEST listing, so its ids are the ones the next calls go by.
        let mut top = find(Some("Notepad"), "", 40).expect("the top-level controls are listed");
        assert!(
            top.lines().count() >= 2,
            "a head line and at least one control:\n{top}"
        );
        let first_field =
            |listing: &str| first_id(listing, "edit").or_else(|| first_id(listing, "document"));
        let id = match first_field(&top) {
            Some(id) => id,
            None => {
                // Not at the top level on this Notepad: then the whole tree is the latest listing.
                top = tree(Some("Notepad"), 300).expect("the Notepad window is read");
                first_field(&top)
                    .unwrap_or_else(|| panic!("no editable or document control is listed:\n{top}"))
            }
        };
        // Only a fresh, empty document is written to: a Notepad that came back on someone's tab is left as it is.
        let fresh = window
            .title
            .trim_start_matches('*')
            .eq_ignore_ascii_case("Untitled - Notepad");
        assert!(
            fresh,
            "Notepad opened on an existing document or tab — the text step is not run there"
        );
        match set_text(id, "deeparzak ui test") {
            Ok(done) => {
                assert!(
                    done.contains("17 characters") && !done.contains("deeparzak"),
                    "{done}"
                );
                // Leave nothing behind in a document Notepad may bring back.
                set_text(id, "").expect("the test text is cleared again");
            }
            // Not every field takes a value: then the answer is where to click instead.
            Err(err) => assert!(err.contains("click"), "{err}"),
        }
        let err = press(999_999).expect_err("no listing gave that id");
        assert!(err.contains("list the window's controls again"), "{err}");

        assert!(is_this_window(), "no other Notepad window came in between");
        let _ = winctl::close_window("Notepad");
        assert!(
            guard.closed(5),
            "Notepad did not close within 5 s — close it by hand"
        );
    }

    // live: opens Character Map on the interactive desktop, reads its
    // controls, writes into its "Characters to copy" field, snaps the window
    // to the right and closes it. A second, classic program beside Notepad:
    // its window is this test's own, whatever else the person has open.
    #[test]
    #[ignore = "live: opens, edits, arranges and closes Character Map"]
    fn live_character_map_is_read_edited_arranged_and_closed() {
        use crate::agent::winctl::{self, Arrange, test_support as support};

        support::refuse_if_open("Character Map");
        let before: Vec<usize> = winctl::list_windows()
            .iter()
            .map(|window| window.handle)
            .collect();
        let program = std::env::var("WINDIR")
            .map(|windir| format!(r"{windir}\System32\charmap.exe"))
            .expect("WINDIR is set");
        let opened = crate::agent::launch::open(&program).expect("charmap.exe opens");
        let window = support::wait_for_new_window("Character Map", &before, 10).unwrap_or_else(|| {
            panic!("no new window with \"Character Map\" in its title appeared within 10 s ({opened})")
        });
        let guard = support::OpenedWindow(window.handle);
        let is_this_window = || {
            winctl::find_by_title("Character Map").map(|found| found.handle) == Some(window.handle)
        };
        assert!(
            is_this_window(),
            "the by-title lookup must find this test's window, not another one"
        );

        // The tree: the window's controls, each a line with its kind, its
        // name and what can be done with it.
        let whole = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        assert!(
            whole.contains("] edit \"Characters to copy :\""),
            "the field to write to is listed:\n{whole}"
        );
        assert!(
            whole.contains("] button \"Select\"") && whole.contains("| invoke"),
            "the button beside it is listed, with what can be done:\n{whole}"
        );
        let copy_line = |listing: &str| {
            listing
                .lines()
                .find(|line| line.contains("] button \"Copy\" "))
                .unwrap_or("")
                .to_owned()
        };
        assert!(
            copy_line(&whole).contains("disabled"),
            "Copy waits until there is something to copy:\n{whole}"
        );
        // find by name, whatever the case.
        let select = find(Some("Character Map"), "select", 10).expect("a find by name runs");
        assert!(select.contains("button \"Select\""), "{select}");

        // The field is written to through its id from the LATEST listing.
        let whole = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        let field =
            first_named_id(&whole, "edit", "Characters to copy :").expect("the field is listed");
        let done = set_text(field, "deeparzak ui test").expect("the field takes a value");
        assert!(
            done.contains("17 characters") && !done.contains("deeparzak"),
            "{done}"
        );
        // Seen through the program, not through the call's own word: Copy
        // is enabled now (the field is a RichEdit, which is told of a set
        // value only by [`noticed`]).
        let after = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        assert!(
            !copy_line(&after).contains("disabled"),
            "Copy is enabled once there is something to copy:\n{after}"
        );
        // Nothing is left in the field — and the program sees that too.
        let field =
            first_named_id(&after, "edit", "Characters to copy :").expect("the field is listed");
        set_text(field, "").expect("the field is cleared again");
        let cleared = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        assert!(
            copy_line(&cleared).contains("disabled"),
            "Copy waits again once the field is empty:\n{cleared}"
        );
        let whole = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        let field =
            first_named_id(&whole, "edit", "Characters to copy :").expect("the field is listed");
        let err = press(field).unwrap_err();
        assert!(err.contains("takes none of the press actions"), "{err}");
        let err = press(999_999).expect_err("no listing gave that id");
        assert!(err.contains("list the window's controls again"), "{err}");
        // press, seen through the program: its Select button puts the
        // selected character in the field, so Copy is enabled again. By
        // kind AND name: the first button in tree order is not that button.
        let whole = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        let select =
            first_named_id(&whole, "button", "Select").expect("the Select button is listed");
        let pressed = press(select).expect("the button is pressed");
        assert!(pressed.contains("pressed"), "{pressed}");
        let filled = tree(Some("Character Map"), 120).expect("the Character Map window is read");
        assert!(
            !copy_line(&filled).contains("disabled"),
            "Copy is enabled again once Select put a character in the field:\n{filled}"
        );
        let field =
            first_named_id(&filled, "edit", "Characters to copy :").expect("the field is listed");
        set_text(field, "").expect("the field is emptied again");
        assert!(
            is_this_window(),
            "no other Character Map window came in between"
        );

        // Snapped to the right half of its monitor: wider, and to the right.
        let snapped = winctl::arrange("Character Map", Arrange::SnapRight).expect("SnapRight");
        assert!(
            snapped.starts_with("snapped \"Character Map\" to the right half"),
            "{snapped}"
        );
        let now = winctl::find_by_title("Character Map")
            .expect("the window is still listed")
            .rect;
        assert!(
            now.0 > window.rect.0 && now.2 - now.0 > window.rect.2 - window.rect.0,
            "before {:?}, after {now:?}",
            window.rect
        );
        // Maximized, then restored: each answer is what the window is, read
        // back from Windows (a final review finding, 2026-12-20: only the
        // snap was tried live).
        let state = |what: &str| {
            winctl::find_by_title("Character Map")
                .unwrap_or_else(|| panic!("the window is not listed after {what}"))
        };
        let maximized = winctl::arrange("Character Map", Arrange::Maximize).expect("Maximize");
        assert!(
            maximized.starts_with("maximized \"Character Map\""),
            "{maximized}"
        );
        assert!(state("Maximize").maximized, "{maximized}");
        let restored = winctl::arrange("Character Map", Arrange::Restore).expect("Restore");
        assert!(
            restored.starts_with("restored \"Character Map\""),
            "{restored}"
        );
        let after = state("Restore");
        assert!(
            !after.maximized && !after.minimized,
            "restored: maximized {}, minimized {}",
            after.maximized,
            after.minimized
        );
        // The program remembers where its window was: put it back.
        let (left, top, right, bottom) = window.rect;
        winctl::arrange(
            "Character Map",
            Arrange::MoveResize {
                x: Some(left),
                y: Some(top),
                w: Some(right - left),
                h: Some(bottom - top),
            },
        )
        .expect("the window is put back where it was");

        let _ = winctl::close_window("Character Map");
        assert!(
            guard.closed(5),
            "Character Map did not close within 5 s — close it by hand"
        );
    }
}
